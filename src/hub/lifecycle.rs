//! Per-chamber lifecycle wrappers for the hub. Core chamber operations live in
//! `crate::lifecycle`; this module keeps hub-specific cryo binary resolution.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::channel::store::MessageStore;

/// Start a daemon for the chamber at `dir`. Mirrors `cmd_start` in the CLI.
pub fn start_chamber(dir: &Path) -> Result<()> {
    let dir_pin = crate::lifecycle::ChamberDirPin::capture(dir)?;
    start_chamber_with_pin(&dir_pin)
}

/// Pin-aware variant of [`start_chamber`] carrying a previously captured
/// [`ChamberDirPin`] (e.g. from exclusive chamber creation) through lifecycle
/// lock acquisition so a replacement swapped into the pathname between
/// creation finalization and queued startup is rejected (Round 65 P2-12).
pub fn start_chamber_with_pin(dir_pin: &crate::lifecycle::ChamberDirPin) -> Result<()> {
    start_chamber_with_pin_checked(dir_pin, None, false)
}

/// Pin-, generation-, and registry-membership-verified variant of
/// [`start_chamber_with_pin`] checking generation, registry presence (when
/// registry-backed), and unarchived state under `.lifecycle.lock` before
/// launching so stale start requests can never launch an archived chamber or
/// resurrect a forgotten external chamber (Round 83 P2-11).
pub fn start_chamber_with_pin_checked(
    dir_pin: &crate::lifecycle::ChamberDirPin,
    expected_generation: Option<&str>,
    require_existing_registry: bool,
) -> Result<()> {
    dir_pin.verify("before acquiring lifecycle lock for chamber start")?;
    let dir = dir_pin.canonical_path();
    let _lifecycle_lock = crate::lifecycle::acquire_lifecycle_lock(dir)?;
    dir_pin.verify("after acquiring lifecycle lock")?;
    if let Some(exp_gen) = expected_generation {
        let live_gen = crate::lifecycle::chamber_generation_checked(dir)?;
        if live_gen != exp_gen {
            anyhow::bail!(
                "Chamber was reset since discovery; refusing stale start of {}",
                dir.display()
            );
        }
    }
    crate::registry::verify_chamber_membership_with_pin(dir_pin, require_existing_registry, true)?;
    let prepared = crate::lifecycle::prepare_start_checked(
        dir,
        crate::lifecycle::StartOptions::default(),
        expected_generation,
    )?;
    let exe = resolve_cryo_exe()?;
    validate_agent_command_in_dir(dir, &prepared.effective_agent)?;

    dir_pin.verify("before creating chamber message directories")?;
    MessageStore::new(dir.to_path_buf()).ensure_dirs()?;

    crate::lifecycle::save_state_and_launch_daemon_with_pin_checked(
        dir_pin,
        &exe,
        &prepared.state,
        expected_generation,
    )?;
    crate::lifecycle::wait_for_live_daemon_with_pin(dir_pin, prepared.state.run_id.as_deref())?;
    Ok(())
}

/// Validate an agent command against the PATH a chamber session will actually
/// get. `agent.rs` prepends the `cryo` binary's directory to that PATH so
/// `cryo-agent` resolves, which also makes a runner installed next to `cryo`
/// launchable. Every hub-side agent check — create-and-start, the chamber
/// Settings sheet, the host default, `cryohub start --default-agent` — goes
/// through here, so the Console can never refuse to save a runner that a start
/// would happily launch.
///
/// A `cryo` binary this process cannot find is not itself an invalid agent
/// command, so it only narrows the search back to the plain PATH; the lifecycle
/// action that needs the binary reports its absence in its own words.
pub fn validate_agent_command(agent_cmd: &str) -> Result<()> {
    validate_agent_command_from(agent_cmd, resolve_cryo_exe)
}

/// Like [`validate_agent_command`], resolving relative runner paths and
/// relative/empty `PATH` entries against `dir` (the chamber working directory
/// where sessions execute) (Round 60 P3-3).
pub fn validate_agent_command_in_dir(dir: &Path, agent_cmd: &str) -> Result<()> {
    let exe = resolve_cryo_exe().ok();
    crate::lifecycle::validate_agent_command_in_dir(
        dir,
        agent_cmd,
        exe.as_deref().and_then(Path::parent),
    )
}

/// Return the directory containing the `cryo` binary (if resolvable), matching
/// the prefix `agent.rs` prepends to `PATH` when spawning a chamber session.
pub(crate) fn cryo_bin_dir() -> Option<PathBuf> {
    resolve_cryo_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
}

pub(crate) fn resolve_relative_executable_path(rel_path: &Path) -> Result<PathBuf> {
    let cwd = std::env::current_dir()
        .context("Failed to determine current working directory for relative agent path")?;
    let joined = cwd.join(rel_path);
    // Canonicalize the parent directory (resolving `.` / `..` accurately) while
    // keeping the final file name intact so symlinked wrapper names like
    // `./claude` still match Cryochamber's runner detection by basename.
    Ok(match (joined.parent(), joined.file_name()) {
        (Some(parent), Some(name)) => match std::fs::canonicalize(parent) {
            Ok(canon_parent) => canon_parent.join(name),
            Err(_) => joined,
        },
        _ => joined,
    })
}

/// Normalize a host-level `default_agent` command against an explicit session
/// search configuration (`extra_bin_dir` prepended before `path_env`) using
/// [`crate::lifecycle::resolve_agent_executable_in_path`]. Keeps portable bare
/// commands unchanged when resolution is working-directory independent, and
/// resolves cwd-dependent executables (e.g. `./worker` or bare commands found
/// via relative `PATH` entries) to absolute paths so newly created chambers
/// running in their own working directories can launch them (Round 19 P2-9,
/// Round 23 P2-5, Round 62 P2-6).
pub fn normalize_host_default_agent_command_with(
    raw: &str,
    extra_bin_dir: Option<&Path>,
    path_env: Option<&std::ffi::OsStr>,
) -> Result<String> {
    let trimmed = raw.trim();
    let parts = shell_words::split(trimmed).context("Failed to parse agent command")?;
    let program = parts.first().context("Agent command is empty")?;
    let resolved =
        crate::lifecycle::resolve_agent_executable_in_path(trimmed, extra_bin_dir, path_env)?;
    if !resolved.cwd_dependent {
        return Ok(trimmed.to_string());
    }
    let abs_path = if resolved.path.is_absolute() {
        match (resolved.path.parent(), resolved.path.file_name()) {
            (Some(parent), Some(name)) => match std::fs::canonicalize(parent) {
                Ok(canon_parent) => canon_parent.join(name),
                Err(_) => resolved.path,
            },
            _ => resolved.path,
        }
    } else {
        resolve_relative_executable_path(&resolved.path)?
    };
    let abs_str = abs_path.to_str().ok_or_else(|| {
        anyhow::anyhow!(
            "Resolved worker command path '{}' is not valid UTF-8; specify an absolute UTF-8 path",
            abs_path.display()
        )
    })?;
    let mut rebuilt = Vec::with_capacity(parts.len());
    rebuilt.push(abs_str.to_string());
    // `mock` maps to `cryo-mock` with no extra arguments in `agent::resolve_agent`.
    if program.rsplit('/').next() != Some("mock") {
        rebuilt.extend_from_slice(&parts[1..]);
    }
    let normalized = shell_words::join(rebuilt);
    crate::lifecycle::resolve_agent_executable_in_path(&normalized, extra_bin_dir, path_env)?;
    Ok(normalized)
}

/// Normalize a host-level `default_agent` command against the hub's session
/// search precedence (`cryo` sibling dir first, then `PATH`) so persisted host
/// defaults never depend on the invoking process's current working directory
/// (Round 62 P2-6).
pub fn normalize_host_default_agent_command(raw: &str) -> Result<String> {
    let extra = cryo_bin_dir();
    let path_env = std::env::var_os("PATH");
    normalize_host_default_agent_command_with(raw, extra.as_deref(), path_env.as_deref())
}

fn validate_agent_command_from(
    agent_cmd: &str,
    resolve: impl Fn() -> Result<PathBuf>,
) -> Result<()> {
    let exe = resolve().ok();
    crate::lifecycle::validate_agent_command(agent_cmd, exe.as_deref().and_then(Path::parent))
}

/// Stop the daemon for the chamber at `dir`. Mirrors `cmd_cancel`, but leaves
/// timer.json intact (stop is not the same as cancel — restart needs overrides).
pub fn stop_chamber(dir: &Path) -> Result<()> {
    let dir_pin = crate::lifecycle::ChamberDirPin::capture(dir)?;
    stop_chamber_with_pin(&dir_pin)
}

/// Pin-retaining variant of [`stop_chamber`] (Round 80 P2-2).
pub fn stop_chamber_with_pin(dir_pin: &crate::lifecycle::ChamberDirPin) -> Result<()> {
    stop_chamber_with_pin_checked(dir_pin, None, false)
}

/// Pin-, generation-, and registry-membership-verified variant of
/// [`stop_chamber_with_pin`] so a queued stop from G0 can never stop a newly
/// launched G1 daemon or a forgotten chamber (Round 83 P2-11).
pub fn stop_chamber_with_pin_checked(
    dir_pin: &crate::lifecycle::ChamberDirPin,
    expected_generation: Option<&str>,
    require_existing_registry: bool,
) -> Result<()> {
    let check_membership = || {
        crate::registry::verify_chamber_membership_with_pin(
            dir_pin,
            require_existing_registry,
            false,
        )
    };
    crate::lifecycle::stop_chamber_with_pin_checked(
        dir_pin,
        expected_generation,
        Some(&check_membership),
    )
}

/// Restart = stop + start. Preserves overrides and session number.
pub fn restart_chamber(dir: &Path) -> Result<()> {
    let dir_pin = crate::lifecycle::ChamberDirPin::capture(dir)?;
    restart_chamber_with_pin(&dir_pin)
}

/// Pin-retaining variant of [`restart_chamber`] (Round 80 P2-2).
pub fn restart_chamber_with_pin(dir_pin: &crate::lifecycle::ChamberDirPin) -> Result<()> {
    restart_chamber_with_pin_checked(dir_pin, None, false)
}

/// Pin-, generation-, and registry-membership-verified variant of
/// [`restart_chamber_with_pin`] revalidating generation, registration, and
/// unarchived state strictly under `.lifecycle.lock` (Round 83 P2-11).
pub fn restart_chamber_with_pin_checked(
    dir_pin: &crate::lifecycle::ChamberDirPin,
    expected_generation: Option<&str>,
    require_existing_registry: bool,
) -> Result<()> {
    dir_pin.verify("before restarting chamber")?;
    let exe = resolve_cryo_exe()?;
    let check_membership = || {
        crate::registry::verify_chamber_membership_with_pin(
            dir_pin,
            require_existing_registry,
            true,
        )
    };
    crate::lifecycle::restart_chamber_with_pin_checked(
        dir_pin,
        &exe,
        expected_generation,
        Some(&check_membership),
    )?;
    Ok(())
}

/// Move `cryo.log` and `cryo-agent.log` into `history/<timestamp>/` within the
/// chamber dir, returning the archive directory. Missing files are skipped.
pub fn archive_logs(dir: &Path) -> Result<PathBuf> {
    crate::lifecycle::archive_logs(dir)
}

/// Move resettable runtime state into `history/<timestamp>/`, returning the
/// archive directory. Missing files are skipped.
pub fn archive_runtime(dir: &Path) -> Result<PathBuf> {
    crate::lifecycle::archive_runtime(dir)
}

/// Archive a chamber: fold it out of the hub's active grid. The daemon must be
/// stopped first — archived chambers cannot run until unarchived. Reversible
/// via `unarchive_chamber`; no files are moved. Only touches the registry flag.
pub fn archive_chamber(dir: &Path) -> Result<()> {
    let dir_pin = crate::lifecycle::ChamberDirPin::capture(dir)?;
    archive_chamber_with_pin(&dir_pin)
}

/// Pin-retaining variant of [`archive_chamber`] revalidating `dir_pin` under
/// `.lifecycle.lock` AND `.registry.lock` (Round 80 P2-2, Round 81 P2-1).
pub fn archive_chamber_with_pin(dir_pin: &crate::lifecycle::ChamberDirPin) -> Result<()> {
    archive_chamber_with_pin_checked(dir_pin, None, false)
}

/// Pin-, generation-, and membership-verified variant of [`archive_chamber`]
/// serializing under `.lifecycle.lock` and revalidating pin, generation, and
/// registry registration under `.registry.lock` (Round 82 P2-4).
pub fn archive_chamber_with_pin_checked(
    dir_pin: &crate::lifecycle::ChamberDirPin,
    expected_generation: Option<&str>,
    require_existing_registry: bool,
) -> Result<()> {
    dir_pin.verify("before acquiring lifecycle lock for archive")?;
    let dir = dir_pin.canonical_path();
    let _lifecycle_lock = crate::lifecycle::acquire_lifecycle_lock(dir)?;
    dir_pin.verify("after acquiring lifecycle lock for archive")?;
    if let Some(exp_gen) = expected_generation {
        let live_gen = crate::lifecycle::chamber_generation_checked(dir)?;
        if live_gen != exp_gen {
            anyhow::bail!(
                "Chamber was reset since discovery; refusing stale archive of {}",
                dir.display()
            );
        }
    }
    if crate::chamber_status::overview(dir).running || crate::lifecycle::is_daemon_lock_held(dir)? {
        anyhow::bail!("Stop the chamber before archiving it");
    }
    crate::registry::set_archived_with_pin_checked(
        dir_pin,
        true,
        expected_generation,
        require_existing_registry,
    )
}

/// Unarchive a chamber: return it to the active grid. Leaves it stopped — the
/// operator presses Launch to run it again.
pub fn unarchive_chamber(dir: &Path) -> Result<()> {
    let dir_pin = crate::lifecycle::ChamberDirPin::capture(dir)?;
    unarchive_chamber_with_pin(&dir_pin)
}

/// Pin-retaining variant of [`unarchive_chamber`] revalidating `dir_pin` under
/// `.lifecycle.lock` and `.registry.lock` (Round 80 P2-2, Round 81 P2-1).
pub fn unarchive_chamber_with_pin(dir_pin: &crate::lifecycle::ChamberDirPin) -> Result<()> {
    unarchive_chamber_with_pin_checked(dir_pin, None, false)
}

/// Pin-, generation-, and membership-verified variant of [`unarchive_chamber`]
/// serializing under `.lifecycle.lock` and revalidating pin, generation, and
/// registry registration under `.registry.lock` (Round 82 P2-4).
pub fn unarchive_chamber_with_pin_checked(
    dir_pin: &crate::lifecycle::ChamberDirPin,
    expected_generation: Option<&str>,
    require_existing_registry: bool,
) -> Result<()> {
    dir_pin.verify("before acquiring lifecycle lock for unarchive")?;
    let dir = dir_pin.canonical_path();
    let _lifecycle_lock = crate::lifecycle::acquire_lifecycle_lock(dir)?;
    dir_pin.verify("after acquiring lifecycle lock for unarchive")?;
    if let Some(exp_gen) = expected_generation {
        let live_gen = crate::lifecycle::chamber_generation_checked(dir)?;
        if live_gen != exp_gen {
            anyhow::bail!(
                "Chamber was reset since discovery; refusing stale unarchive of {}",
                dir.display()
            );
        }
    }
    crate::registry::set_archived_with_pin_checked(
        dir_pin,
        false,
        expected_generation,
        require_existing_registry,
    )
}

/// Reset the chamber: stop the daemon (if running) and archive runtime state
/// under `history/<timestamp>/`. Leaves the chamber stopped — the operator
/// presses Start when they want a new session. Re-creates `messages/` for
/// the next session. Destructive; the UI must confirm before calling.
pub fn reset_chamber(dir: &Path) -> Result<PathBuf> {
    crate::lifecycle::reset_chamber(dir)
}

/// Pin-retaining variant of [`reset_chamber`] so route handlers can capture
/// directory identity BEFORE awaiting watcher quiescence (Round 78 P1-1).
pub fn reset_chamber_with_pin(dir_pin: &crate::lifecycle::ChamberDirPin) -> Result<PathBuf> {
    crate::lifecycle::reset_chamber_with_pin(dir_pin)
}

/// Pin- and generation-anchored variant of [`reset_chamber`] (Round 81 P2-1).
pub fn reset_chamber_with_pin_and_gen(
    dir_pin: &crate::lifecycle::ChamberDirPin,
    expected_generation: &str,
) -> Result<PathBuf> {
    reset_chamber_with_pin_checked(dir_pin, Some(expected_generation), false)
}

/// Pin-, generation-, and registry-membership-verified variant of
/// [`reset_chamber`] so a queued reset can never stop or archive an external
/// chamber that has already been removed from the Hub registry (Round 84 P2-11).
pub fn reset_chamber_with_pin_checked(
    dir_pin: &crate::lifecycle::ChamberDirPin,
    expected_generation: Option<&str>,
    require_existing_registry: bool,
) -> Result<PathBuf> {
    let check_membership = || {
        crate::registry::verify_chamber_membership_with_pin(
            dir_pin,
            require_existing_registry,
            false,
        )
    };
    crate::lifecycle::reset_chamber_with_pin_checked(
        dir_pin,
        expected_generation,
        Some(&check_membership),
    )
}

#[cfg(test)]
thread_local! {
    /// One-shot fault injection simulating a transient canonicalization `EIO`
    /// during `is_hub_managed_child_dir_checked` (Round 85 P2-4).
    pub(crate) static TEST_FORCE_NEXT_MANAGED_CHECK_EIO: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// True when `chamber_dir` is a real, non-symlink chamber directory created
/// directly inside `workspace_dir` (i.e. hub-managed, safe to delete from disk).
/// External directories registered via `cryo start` outside `workspace_dir`
/// return `false` so Cryohub only unregisters them and never deletes user repos.
pub fn is_hub_managed_dir(workspace_dir: &Path, chamber_dir: &Path) -> bool {
    is_hub_managed_child_dir_checked(workspace_dir, chamber_dir).unwrap_or(false)
        && crate::registry::inspect_chamber_config_presence(chamber_dir)
            != crate::registry::ConfigPresence::ConfirmedAbsent
}

/// Fallible managed-child classification: returns `Ok(true)` iff `chamber_dir`
/// is a real non-symlink directory directly inside `workspace_dir`, `Ok(false)`
/// ONLY when confirmed outside `workspace_dir` or confirmed absent/symlink/non-dir,
/// and propagates `Err` on transient canonicalization or metadata errors so
/// managed deletion can NEVER silently downgrade to external removal
/// (Round 85 P2-4).
fn is_hub_managed_child_dir_checked(workspace_dir: &Path, chamber_dir: &Path) -> Result<bool> {
    #[cfg(test)]
    if TEST_FORCE_NEXT_MANAGED_CHECK_EIO.with(|f| f.replace(false)) {
        #[cfg(unix)]
        return Err(std::io::Error::from_raw_os_error(libc::EIO))
            .context("injected managed-child directory canonicalization error");
        #[cfg(not(unix))]
        return Err(std::io::Error::other(
            "injected managed-child directory canonicalization error",
        ))
        .context("injected managed-child directory canonicalization error");
    }
    let ws = match workspace_dir.canonicalize() {
        Ok(p) => p,
        Err(e) if crate::lifecycle::is_confirmed_dir_absence_or_type_mismatch(&e) => {
            return Ok(false);
        }
        Err(e) => {
            return Err(e).with_context(|| {
                format!(
                    "failed to canonicalize hub workspace directory {}",
                    workspace_dir.display()
                )
            });
        }
    };
    let ch = match chamber_dir.canonicalize() {
        Ok(p) => p,
        Err(e) if crate::lifecycle::is_confirmed_dir_absence_or_type_mismatch(&e) => {
            return Ok(false);
        }
        Err(e) => {
            return Err(e).with_context(|| {
                format!(
                    "failed to canonicalize chamber directory {}",
                    chamber_dir.display()
                )
            });
        }
    };
    if ch == ws || ch.parent() != Some(ws.as_path()) {
        return Ok(false);
    }
    match std::fs::symlink_metadata(&ch) {
        Ok(m) => Ok(!m.file_type().is_symlink() && m.is_dir()),
        Err(e) if crate::lifecycle::is_confirmed_dir_absence_or_type_mismatch(&e) => Ok(false),
        Err(e) => Err(e).with_context(|| format!("failed to inspect {}", ch.display())),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeleteOutcome {
    /// True when the chamber directory under `workspace_dir` was deleted from
    /// disk; false when an external chamber was only unregistered from Cryohub.
    pub deleted_files: bool,
}

/// Pre-quiescence identity snapshot for [`delete_chamber_with_pin`] so a
/// directory replacement during watcher teardown can never redirect deletion
/// onto another chamber (Round 78 P1-1).
pub struct DeleteTargetPin {
    canonical: PathBuf,
    dir_pin: crate::lifecycle::ChamberDirPin,
    ws_pin: Option<crate::lifecycle::ChamberDirPin>,
    initial_managed: bool,
    expected_generation: Option<String>,
}

fn check_initial_managed_eligibility(workspace_dir: &Path, canonical: &Path) -> Result<bool> {
    if !is_hub_managed_child_dir_checked(workspace_dir, canonical)? {
        return Ok(false);
    }
    match crate::registry::inspect_chamber_config_presence(canonical) {
        crate::registry::ConfigPresence::Present => Ok(true),
        crate::registry::ConfigPresence::Uncertain => anyhow::bail!(
            "Chamber cryo.toml in {} is temporarily unavailable (config update in progress); retry deletion",
            canonical.display()
        ),
        crate::registry::ConfigPresence::ConfirmedAbsent => Ok(false),
    }
}

/// Build a [`DeleteTargetPin`] directly from the open directory descriptors
/// and generation already retained by discovery, requiring a valid workspace
/// pin whenever the chamber is hub-managed so deletion can never fall back to
/// pathname capture, adopt an inode-reused replacement, or delete across a
/// generation boundary (Round 80 P1-1, Round 81 P2-1).
pub fn delete_target_from_captured(
    workspace_dir: &Path,
    dir_pin: crate::lifecycle::ChamberDirPin,
    workspace_pin: Option<crate::lifecycle::ChamberDirPin>,
    expected_generation: Option<String>,
) -> Result<DeleteTargetPin> {
    dir_pin.verify("verifying captured chamber pin before deletion")?;
    let canonical = dir_pin.canonical_path().to_path_buf();
    if let Some(ref exp_gen) = expected_generation {
        let live_gen = crate::lifecycle::chamber_generation_checked(&canonical)?;
        if live_gen != *exp_gen {
            anyhow::bail!(
                "refusing deletion of {}: chamber generation changed since discovery",
                canonical.display()
            );
        }
    }
    let initial_managed = check_initial_managed_eligibility(workspace_dir, &canonical)?;
    let ws_pin = if initial_managed {
        let wp = workspace_pin.ok_or_else(|| {
            anyhow::anyhow!(
                "refusing managed deletion of {}: missing captured workspace pin",
                canonical.display()
            )
        })?;
        wp.verify("verifying captured workspace pin before deletion")?;
        Some(wp)
    } else {
        None
    };
    Ok(DeleteTargetPin {
        canonical,
        dir_pin,
        ws_pin,
        initial_managed,
        expected_generation,
    })
}

/// Capture the chamber directory identity, managed-deletion eligibility, and
/// workspace identity BEFORE awaiting watcher teardown or acquiring locks
/// (Round 61 P2-3, Round 78 P1-1).
pub fn capture_delete_target(workspace_dir: &Path, dir: &Path) -> Result<DeleteTargetPin> {
    let dir_pin = crate::lifecycle::ChamberDirPin::capture(dir)?;
    let canonical = dir_pin.canonical_path().to_path_buf();
    let initial_managed = check_initial_managed_eligibility(workspace_dir, &canonical)?;
    let ws_pin = if initial_managed {
        Some(crate::lifecycle::ChamberDirPin::capture(workspace_dir)?)
    } else {
        None
    };
    Ok(DeleteTargetPin {
        canonical,
        dir_pin,
        ws_pin,
        initial_managed,
        expected_generation: None,
    })
}

/// Delete a chamber from Cryohub:
///   1. Stop the daemon (and uninstall any OS service) under the lifecycle lock.
///   2. If the chamber lives directly inside `workspace_dir`, remove `cryo.toml`
///      under the lock (preventing any racing restart or rediscovery), unregister
///      it from the registry, and recursively delete its directory.
///   3. If the chamber lives outside `workspace_dir`, never delete files on
///      disk — only unregister it from Cryohub's registry.
pub fn delete_chamber(workspace_dir: &Path, dir: &Path) -> Result<DeleteOutcome> {
    let target = capture_delete_target(workspace_dir, dir)?;
    delete_chamber_with_pin(workspace_dir, &target)
}

/// Like [`delete_chamber`], validating a caller-captured [`DeleteTargetPin`]
/// obtained before watcher quiescence (Round 78 P1-1).
pub fn delete_chamber_with_pin(
    workspace_dir: &Path,
    target: &DeleteTargetPin,
) -> Result<DeleteOutcome> {
    let canonical = &target.canonical;
    let dir_pin = &target.dir_pin;
    let ws_pin = &target.ws_pin;
    let initial_managed = target.initial_managed;
    let expected_generation = target.expected_generation.as_deref();
    let verify_pins = |stage: &str| -> Result<()> {
        dir_pin.verify(stage)?;
        if let Some(ref wp) = ws_pin {
            wp.verify(stage)?;
        }
        if let Some(exp_gen) = expected_generation {
            let live_gen = crate::lifecycle::chamber_generation_checked(canonical)?;
            if live_gen != exp_gen {
                anyhow::bail!(
                    "chamber {} changed generation ({stage}); aborting stale deletion",
                    canonical.display()
                );
            }
        }
        Ok(())
    };
    verify_pins("before acquiring lifecycle lock for chamber deletion")?;

    // Hold `_lifecycle_lock`, `_daemon_lock`, and (for managed chambers)
    // `_reset_lock` continuously through unregistration and managed-directory
    // deletion so a replacement `cryo daemon` can NEVER acquire `.daemon.lock`
    // while waiting on `.reset.lock` or before deletion completes (Round 59 P2-1),
    // while re-verifying the pinned chamber & workspace directory identities
    // after every blocking operation and before destructive mutations (Round 60 P2-1,
    // Round 61 P2-3, Round 78 P1-1).
    let _lifecycle_lock = crate::lifecycle::acquire_lifecycle_lock(canonical)?;
    verify_pins("after acquiring lifecycle lock")?;
    let verify_before_stop = || verify_pins("before stopping chamber daemon");
    let _daemon_lock = crate::lifecycle::stop_chamber_locked_with_pin_and_preflight(
        dir_pin,
        Some(&verify_before_stop),
    )?;
    verify_pins("after stopping chamber daemon")?;
    // Never promote an initially external chamber to managed, and never
    // silently downgrade an initially managed chamber to external removal on a
    // transient error or concurrent move: propagate inspection errors and
    // verify `cryo.toml` strictly under `.reset.lock -> .config.lock` before
    // unregistering or mutating disk (Round 83 P2-10, Round 85 P2-4).
    let managed = if initial_managed {
        if !is_hub_managed_child_dir_checked(workspace_dir, canonical)? {
            anyhow::bail!(
                "Chamber {} is no longer inside hub chamber root {}; aborting managed deletion without unregistering",
                canonical.display(),
                workspace_dir.display()
            );
        }
        true
    } else {
        false
    };
    let _runtime_locks = if managed {
        // Serialize directory deletion with in-flight voice call writes and call
        // sweeps in consistent `.reset.lock` -> `.config.lock` /
        // `.call-requests.lock` order BEFORE touching registry or chamber files
        // (Round 77 P2-4, Round 83 P2-10, Round 84 P2-12).
        let reset_lock = crate::lifecycle::chamber_reset_lock(canonical)?;
        verify_pins("after acquiring chamber reset lock")?;
        if !crate::lifecycle::verify_chamber_config_present_under_reset_lock(dir_pin, &reset_lock)?
        {
            anyhow::bail!(
                "Chamber cryo.toml in {} is missing; refusing managed chamber deletion",
                canonical.display()
            );
        }
        let calls_lock =
            crate::call_request::lock_call_requests_after_reset(canonical, &reset_lock)
                .context("failed to acquire call-request lock for chamber deletion")?;
        verify_pins("after acquiring chamber call-request lock")?;
        anyhow::ensure!(
            is_hub_managed_child_dir_checked(workspace_dir, canonical)?,
            "refusing to modify directory outside hub chamber root: {}",
            canonical.display()
        );
        Some((calls_lock, reset_lock))
    } else {
        None
    };

    // Unregister AFTER stopping the daemon and acquiring all chamber runtime
    // locks, and BEFORE any destructive chamber draining, using 2-phase
    // registry preparation with atomic rollback on Phase-2 failure (Round 84
    // P2-12, Round 85 P2-1).
    let removed_registry_backups = crate::registry::forget_chamber_returning_backups(canonical)?;
    // Roll back registry unregistration for EVERY fallible check between
    // unregistration and positive tombstone detachment, propagating any
    // rollback error explicitly (Round 85 P2-2).
    let rollback_registry = |primary_err: anyhow::Error| -> anyhow::Error {
        match crate::registry::restore_forgotten_entries(&removed_registry_backups) {
            Ok(()) => primary_err,
            Err(rb_err) => primary_err.context(format!(
                "registry rollback after pre-detach deletion failure also failed: {rb_err:#}"
            )),
        }
    };

    if managed {
        verify_pins("before deleting chamber directory").map_err(rollback_registry)?;
        if !is_hub_managed_child_dir_checked(workspace_dir, canonical).map_err(rollback_registry)? {
            return Err(rollback_registry(anyhow::anyhow!(
                "refusing to delete directory outside hub chamber root: {}",
                canonical.display()
            )));
        }
        let drain_chamber_markers = || -> Result<()> {
            dir_pin.remove_child_file("cryo.toml")?;
            if let Some(calls_pin) = dir_pin.open_existing_child_dir_pin("calls")? {
                dir_pin.remove_owned_child_dir_all(&calls_pin, "calls")?;
            }
            Ok(())
        };
        #[cfg(unix)]
        {
            // Eliminate Unix pathname-based recursive removal fallback
            // completely: support raw `OsStr` leaf names natively and require a
            // positively verified tombstone detachment before draining any
            // chamber markers (Round 85 P1-1, P2-2, P2-3, Round 86 P1-1, P2-2).
            let (Some(wp), Some(child_name)) = (ws_pin.as_ref(), canonical.file_name()) else {
                return Err(rollback_registry(anyhow::anyhow!(
                    "cannot safely detach managed chamber {} without workspace pin and leaf name",
                    canonical.display()
                )));
            };
            let detached = wp
                .detach_owned_child_dir(dir_pin, child_name)
                .map_err(|err| {
                    rollback_registry(err.context(format!(
                        "failed to delete chamber directory {}",
                        canonical.display()
                    )))
                })?;
            let Some(detached_tombstone) = detached else {
                return Err(rollback_registry(anyhow::anyhow!(
                    "managed chamber {} disappeared before verified detachment; restored registry entries",
                    canonical.display()
                )));
            };
            // Stage 2: remove `cryo.toml` + `calls/` inside the verified
            // detached tombstone via `dir_pin` while runtime locks and the
            // tombstone transaction lock are held, then finish draining and
            // retire its `.cryo-del-*.json` transaction record. Any drain
            // failure drops the tx lock and leaves the verified tombstone
            // transaction on disk for automatic recovery on subsequent Hub
            // refreshes (Round 85 P2-3).
            let tombstone = detached_tombstone.name.as_str();
            let tombstone_path = wp.canonical_path().join(tombstone);
            drain_chamber_markers().with_context(|| {
                format!(
                    "chamber {} was unregistered and detached to {} (preserved for automatic cleanup on refresh once obstacle is resolved)",
                    canonical.display(),
                    tombstone_path.display()
                )
            })?;
            wp.finish_deletion_tombstone(dir_pin, tombstone)
                .with_context(|| {
                    format!(
                        "chamber {} was unregistered and detached to {} (preserved for automatic cleanup on refresh once obstacle is resolved)",
                        canonical.display(),
                        tombstone_path.display()
                    )
                })?;
            drop(detached_tombstone);
        }
        #[cfg(not(unix))]
        {
            drain_chamber_markers()?;
            if let (Some(wp), Some(child_name)) = (
                ws_pin.as_ref(),
                canonical.file_name().and_then(|n| n.to_str()),
            ) {
                wp.remove_owned_child_dir_all(dir_pin, child_name)
                    .with_context(|| {
                        format!("failed to delete chamber directory {}", canonical.display())
                    })?;
            } else {
                std::fs::remove_dir_all(canonical).with_context(|| {
                    format!("failed to delete chamber directory {}", canonical.display())
                })?;
            }
        }
    }

    Ok(DeleteOutcome {
        deleted_files: managed,
    })
}

#[cfg(test)]
fn wait_for_live_daemon_until(dir: &Path, deadline: std::time::Instant) -> Result<()> {
    crate::lifecycle::wait_for_live_daemon_until(dir, deadline)
}

/// Resolve the path to the `cryo` binary. The hub is `cryohub`, so
/// `current_exe()` is the wrong answer — it would install the chamber daemon
/// service to run `cryohub daemon` (which expects `--host`/`--port`).
///
/// Strategy:
///   1. Look for a `cryo` binary alongside the running `cryohub` (works in dev:
///      `target/debug/cryo` next to `target/debug/cryohub`; works post-install:
///      `~/.cargo/bin/cryo` next to `~/.cargo/bin/cryohub`).
///   2. Fall back to `which cryo` for less standard layouts.
fn resolve_cryo_exe() -> Result<PathBuf> {
    let me = match crate::process::startup_exe() {
        Some(path) => path.to_path_buf(),
        None => std::env::current_exe().context("Failed to resolve current executable path")?,
    };
    resolve_cryo_exe_from(&me, || {
        std::env::var_os("CARGO_BIN_EXE_cryo")
            .map(PathBuf::from)
            .filter(|p| crate::lifecycle::is_executable_regular_file(p))
            .or_else(which_cryo)
    })
}

fn resolve_cryo_exe_from(me: &Path, path_lookup: impl Fn() -> Option<PathBuf>) -> Result<PathBuf> {
    // Canonicalize BOTH `cryohub` AND the selected `cryo` binary so symlinked
    // `cryo` executables resolve runner sibling directories identically to the
    // running daemon's `std::env::current_exe()` (Round 68 P2-18, Round 69
    // P2-12).
    let canonicalize_exec = |p: PathBuf| std::fs::canonicalize(&p).unwrap_or(p);
    let resolved_me = std::fs::canonicalize(me).unwrap_or_else(|_| me.to_path_buf());
    if let Some(parent) = resolved_me.parent() {
        let sibling = parent.join("cryo");
        if crate::lifecycle::is_executable_regular_file(&sibling) {
            return Ok(canonicalize_exec(sibling));
        }
        // Classic Cargo test layout: `target/<profile>/deps/<test-bin>`
        if parent.file_name().is_some_and(|name| name == "deps") {
            if let Some(debug_dir) = parent.parent() {
                let debug_sibling = debug_dir.join("cryo");
                if crate::lifecycle::is_executable_regular_file(&debug_sibling) {
                    return Ok(canonicalize_exec(debug_sibling));
                }
            }
        }
        // Cargo build-dir test layout: `target/<profile>/build/<pkg>/<hash>/out/<test-bin>`
        if parent.file_name().is_some_and(|name| name == "out") {
            if let Some(build_dir) = parent
                .parent()
                .and_then(Path::parent)
                .and_then(Path::parent)
            {
                if build_dir.file_name().is_some_and(|name| name == "build") {
                    if let Some(profile_dir) = build_dir.parent() {
                        let profile_sibling = profile_dir.join("cryo");
                        if crate::lifecycle::is_executable_regular_file(&profile_sibling) {
                            return Ok(canonicalize_exec(profile_sibling));
                        }
                    }
                }
            }
        }
    }
    if let Some(path_cryo) = path_lookup() {
        if crate::lifecycle::is_executable_regular_file(&path_cryo) {
            return Ok(canonicalize_exec(path_cryo));
        }
    }
    anyhow::bail!(
        "Could not locate an executable `cryo` binary. Looked next to {} and on PATH. \
         Build with `cargo build` or install with `cargo install --path .`.",
        me.display()
    )
}

fn which_cryo() -> Option<PathBuf> {
    let output = std::process::Command::new("which").arg("cryo").output();
    if let Ok(out) = output {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !s.is_empty() {
                return Some(PathBuf::from(s));
            }
        }
    }
    None
}

#[cfg(test)]
#[path = "../unit_tests/hub/lifecycle.rs"]
mod tests;
