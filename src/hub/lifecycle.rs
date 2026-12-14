//! Per-chamber lifecycle wrappers for the hub. Core chamber operations live in
//! `crate::lifecycle`; this module keeps hub-specific cryo binary resolution.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::channel::store::MessageStore;

/// Start a daemon for the chamber at `dir`. Mirrors `cmd_start` in the CLI.
pub fn start_chamber(dir: &Path) -> Result<()> {
    let _lifecycle_lock = crate::lifecycle::acquire_lifecycle_lock(dir)?;
    if crate::registry::is_archived(dir) {
        anyhow::bail!("Unarchive the chamber before launching it");
    }
    let prepared = crate::lifecycle::prepare_start(dir, crate::lifecycle::StartOptions::default())?;
    let exe = resolve_cryo_exe()?;
    validate_agent_command(&prepared.effective_agent)?;

    MessageStore::new(dir.to_path_buf()).ensure_dirs()?;

    crate::state::save_state(&crate::state::state_path(dir), &prepared.state)?;

    crate::lifecycle::launch_daemon(dir, &exe)?;
    crate::lifecycle::wait_for_live_daemon(dir)?;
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
    crate::lifecycle::stop_chamber(dir)
}

/// Restart = stop + start. Preserves overrides and session number.
pub fn restart_chamber(dir: &Path) -> Result<()> {
    if crate::registry::is_archived(dir) {
        anyhow::bail!("Unarchive the chamber before launching it");
    }
    let exe = resolve_cryo_exe()?;
    crate::lifecycle::restart_chamber(dir, &exe)?;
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
    let _lifecycle_lock = crate::lifecycle::acquire_lifecycle_lock(dir)?;
    if crate::chamber_status::overview(dir).running || crate::lifecycle::is_daemon_lock_held(dir)? {
        anyhow::bail!("Stop the chamber before archiving it");
    }
    crate::registry::set_archived(dir, true)
}

/// Unarchive a chamber: return it to the active grid. Leaves it stopped — the
/// operator presses Launch to run it again.
pub fn unarchive_chamber(dir: &Path) -> Result<()> {
    crate::registry::set_archived(dir, false)
}

/// Reset the chamber: stop the daemon (if running) and archive runtime state
/// under `history/<timestamp>/`. Leaves the chamber stopped — the operator
/// presses Start when they want a new session. Re-creates `messages/` so
/// any still-running sync daemon (e.g. cryo-zulip) keeps delivering into the
/// live directory. Destructive; the UI must confirm before calling.
pub fn reset_chamber(dir: &Path) -> Result<PathBuf> {
    crate::lifecycle::reset_chamber(dir)
}

/// True when `chamber_dir` is a real, non-symlink chamber directory created
/// directly inside `workspace_dir` (i.e. hub-managed, safe to delete from disk).
/// External directories registered via `cryo start` outside `workspace_dir`
/// return `false` so Cryohub only unregisters them and never deletes user repos.
pub fn is_hub_managed_dir(workspace_dir: &Path, chamber_dir: &Path) -> bool {
    is_hub_managed_child_dir(workspace_dir, chamber_dir)
        && crate::config::config_path(chamber_dir).is_file()
}

fn is_hub_managed_child_dir(workspace_dir: &Path, chamber_dir: &Path) -> bool {
    let Ok(ws) = workspace_dir.canonicalize() else {
        return false;
    };
    let Ok(ch) = chamber_dir.canonicalize() else {
        return false;
    };
    if ch == ws || ch.parent() != Some(ws.as_path()) {
        return false;
    }
    std::fs::symlink_metadata(&ch)
        .map(|m| !m.file_type().is_symlink() && m.is_dir())
        .unwrap_or(false)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeleteOutcome {
    /// True when the chamber directory under `workspace_dir` was deleted from
    /// disk; false when an external chamber was only unregistered from Cryohub.
    pub deleted_files: bool,
}

/// Delete a chamber from Cryohub:
///   1. Stop the daemon (and uninstall any OS service) under the lifecycle lock.
///   2. If the chamber lives directly inside `workspace_dir`, remove `cryo.toml`
///      under the lock (preventing any racing restart or rediscovery), unregister
///      it from the registry, and recursively delete its directory.
///   3. If the chamber lives outside `workspace_dir`, never delete files on
///      disk — only unregister it from Cryohub's registry.
pub fn delete_chamber(workspace_dir: &Path, dir: &Path) -> Result<DeleteOutcome> {
    let canonical = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    let managed = {
        let _lifecycle_lock = crate::lifecycle::acquire_lifecycle_lock(&canonical)?;
        crate::lifecycle::stop_chamber_locked(&canonical)?;
        let managed = is_hub_managed_dir(workspace_dir, &canonical);
        if managed {
            // Serialize against any in-flight voice call summary write before
            // tearing down the directory.
            let _reset_lock = crate::lifecycle::chamber_reset_lock(&canonical)?;
            let config_path = crate::config::config_path(&canonical);
            if config_path.exists() {
                std::fs::remove_file(&config_path)
                    .with_context(|| format!("failed to remove {}", config_path.display()))?;
            }
        }
        managed
    };

    // Unregister after stopping the daemon (so daemon shutdown's `unregister`
    // cannot resurrect the entry) and before deleting the directory.
    crate::registry::forget_chamber(&canonical)?;

    if managed {
        anyhow::ensure!(
            is_hub_managed_child_dir(workspace_dir, &canonical),
            "refusing to delete directory outside hub chamber root: {}",
            canonical.display()
        );
        std::fs::remove_dir_all(&canonical).with_context(|| {
            format!("failed to delete chamber directory {}", canonical.display())
        })?;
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
    let me = std::env::current_exe().context("Failed to resolve current executable path")?;
    resolve_cryo_exe_from(&me, || {
        std::env::var_os("CARGO_BIN_EXE_cryo")
            .map(PathBuf::from)
            .filter(|p| p.is_file())
            .or_else(which_cryo)
    })
}

fn resolve_cryo_exe_from(me: &Path, path_lookup: impl Fn() -> Option<PathBuf>) -> Result<PathBuf> {
    if let Some(parent) = me.parent() {
        let sibling = parent.join("cryo");
        if sibling.is_file() {
            return Ok(sibling);
        }
        // Classic Cargo test layout: `target/<profile>/deps/<test-bin>`
        if parent.file_name().is_some_and(|name| name == "deps") {
            if let Some(debug_dir) = parent.parent() {
                let debug_sibling = debug_dir.join("cryo");
                if debug_sibling.is_file() {
                    return Ok(debug_sibling);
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
                        if profile_sibling.is_file() {
                            return Ok(profile_sibling);
                        }
                    }
                }
            }
        }
    }
    if let Some(path_cryo) = path_lookup() {
        return Ok(path_cryo);
    }
    anyhow::bail!(
        "Could not locate the `cryo` binary. Looked next to {} and on PATH. \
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
