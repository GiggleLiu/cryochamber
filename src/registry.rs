// src/registry.rs
//! User registry for tracking cryochamber directories and their daemon PIDs.
//!
//! Each chamber gets a persistent entry in the user state directory. Daemon
//! startup fills in `pid`/`socket_path`; clean shutdown clears those runtime
//! fields but keeps the chamber entry so Cryohub can still surface stopped
//! chambers. Stale PIDs and entries whose chamber directory disappeared are
//! repaired when the registry is read.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Serialize, Deserialize)]
pub struct DaemonEntry {
    #[serde(default)]
    pub pid: Option<u32>,
    pub dir: String,
    #[serde(default)]
    pub socket_path: Option<String>,
    /// Hub display state: archived chambers are folded away in the dashboard
    /// and cannot be started until unarchived. Purely a Cryohub concern — the
    /// CLI ignores it. Only `set_archived` mutates this; `register`,
    /// `unregister`, and `remember_chamber` preserve whatever is on disk so a
    /// daemon start/stop cycle never clears the flag.
    #[serde(default)]
    pub archived: bool,
}

/// Return the resolved registry directory path WITHOUT creating it so
/// registry-domain coordination (such as the global hub serve lock) always
/// resolves to the exact same directory whether `XDG_STATE_HOME` is explicit
/// or falls back to `~/.cryo/chambers/` (Round 80 P2-6).
pub fn registry_dir_path() -> Result<PathBuf> {
    match std::env::var_os("XDG_STATE_HOME") {
        Some(raw) if !raw.is_empty() => {
            let state_home = raw.into_string().map_err(|_| {
                anyhow::anyhow!(
                    "XDG_STATE_HOME contains non-UTF-8 bytes; set a valid UTF-8 absolute path"
                )
            })?;
            let path = PathBuf::from(&state_home);
            anyhow::ensure!(
                path.is_absolute(),
                "XDG_STATE_HOME must be an absolute path (got '{state_home}')"
            );
            Ok(path.join("cryo").join("chambers"))
        }
        _ => {
            let home = std::env::var("HOME").context("HOME not set")?;
            Ok(PathBuf::from(home).join(".cryo").join("chambers"))
        }
    }
}

/// Return the registry directory, creating it if needed.
///
/// Prefers `$XDG_STATE_HOME/cryo/chambers/` so stopped chambers survive
/// daemon exit and reboot, falls back to `~/.cryo/chambers/`.
fn registry_dir() -> Result<PathBuf> {
    let dir = registry_dir_path()?;
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Canonicalize a chamber directory so symlinked path forms (e.g. macOS
/// `/var` → `/private/var`) resolve to a single registry entry. Discovery keys
/// chambers by their canonical path, so registry writes must agree or the same
/// chamber ends up with two entries. Falls back to the raw path when the
/// directory does not exist yet (e.g. pruning tests).
fn canonical_dir(dir: &Path) -> PathBuf {
    dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf())
}

/// Stable filename for a given working directory. The directory is
/// canonicalized first so every path form of the same chamber hashes alike.
fn entry_filename(dir: &Path) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    canonical_dir(dir).hash(&mut hasher);
    format!("{:016x}.json", hasher.finish())
}

fn registry_lock(reg: &Path) -> Result<crate::persistence::FileLock> {
    crate::persistence::FileLock::lock_exclusive(&reg.join(".registry.lock"))
        .context("failed to acquire chamber registry lock")
}

/// Remember a chamber in the user registry without marking it running.
pub fn remember_chamber(dir: &Path) -> Result<()> {
    let reg = registry_dir()?;
    let _lock = registry_lock(&reg)?;
    let existing = read_entry_in(&reg, dir);
    let entry = DaemonEntry {
        pid: existing.as_ref().and_then(|e| e.pid),
        dir: dir.to_string_lossy().to_string(),
        socket_path: existing.as_ref().and_then(|e| e.socket_path.clone()),
        archived: existing.map(|e| e.archived).unwrap_or(false),
    };
    write_entry_in(&reg, dir, &entry)
}

/// Register this daemon in the user registry.
pub fn register(dir: &Path, socket_path: Option<&Path>) -> Result<()> {
    let reg = registry_dir()?;
    let _lock = registry_lock(&reg)?;
    let archived = read_entry_in(&reg, dir)
        .map(|e| e.archived)
        .unwrap_or(false);
    write_entry_in(
        &reg,
        dir,
        &DaemonEntry {
            pid: Some(std::process::id()),
            dir: dir.to_string_lossy().to_string(),
            socket_path: socket_path.map(|p| p.to_string_lossy().to_string()),
            archived,
        },
    )
}

/// Return whether a chamber is archived in the hub registry.
pub fn is_archived(dir: &Path) -> bool {
    let Ok(reg) = registry_dir() else {
        return false;
    };
    read_entry_in(&reg, dir)
        .map(|e| e.archived)
        .unwrap_or(false)
}

/// Read the current on-disk entry for a chamber, propagating I/O and JSON
/// parse errors while returning `Ok(None)` strictly on `NotFound` (Round 82 P2-4).
fn read_entry_checked_in(reg: &Path, dir: &Path) -> Result<Option<DaemonEntry>> {
    let path = reg.join(entry_filename(dir));
    match std::fs::read_to_string(&path) {
        Ok(content) => {
            let entry: DaemonEntry = serde_json::from_str(&content)
                .with_context(|| format!("failed to parse registry entry {}", path.display()))?;
            Ok(Some(entry))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => {
            Err(e).with_context(|| format!("failed to read registry entry {}", path.display()))
        }
    }
}

/// Read the current on-disk entry for a chamber, if any.
fn read_entry_in(reg: &Path, dir: &Path) -> Option<DaemonEntry> {
    read_entry_checked_in(reg, dir).ok().flatten()
}

/// Set the hub `archived` flag for a chamber, preserving all other fields.
/// Creates a minimal entry if none exists yet.
pub fn set_archived(dir: &Path, archived: bool) -> Result<()> {
    let reg = registry_dir()?;
    let _lock = registry_lock(&reg)?;
    let mut entry = read_entry_in(&reg, dir).unwrap_or_else(|| DaemonEntry {
        pid: None,
        dir: dir.to_string_lossy().to_string(),
        socket_path: None,
        archived: false,
    });
    entry.archived = archived;
    write_entry_in(&reg, dir, &entry)
}

/// Pin-verified variant of [`set_archived`] that acquires `.registry.lock` and
/// revalidates `dir_pin` UNDER the final registry lock before persisting so a
/// directory replacement during lock contention can never flip the replacement
/// chamber's archived state (Round 81 P2-1).
pub fn set_archived_with_pin(
    dir_pin: &crate::lifecycle::ChamberDirPin,
    archived: bool,
) -> Result<()> {
    set_archived_with_pin_checked(dir_pin, archived, None, false)
}

/// Pin-, generation-, and membership-verified variant of [`set_archived`].
/// Revalidates `dir_pin`, `expected_generation`, and existing registry
/// membership under `.registry.lock` and propagates registry read/parse errors
/// so delayed archive/unarchive calls can never mutate a post-reset generation
/// or resurrect a forgotten external chamber (Round 82 P2-4).
pub fn set_archived_with_pin_checked(
    dir_pin: &crate::lifecycle::ChamberDirPin,
    archived: bool,
    expected_generation: Option<&str>,
    require_existing: bool,
) -> Result<()> {
    let reg = registry_dir()?;
    let _lock = registry_lock(&reg)?;
    dir_pin.verify("under registry lock updating archived state")?;
    let dir = dir_pin.canonical_path();
    if let Some(exp_gen) = expected_generation {
        let live_gen = crate::lifecycle::chamber_generation_checked(dir)?;
        if live_gen != exp_gen {
            anyhow::bail!(
                "Chamber generation changed since discovery; refusing stale archive state update for {}",
                dir.display()
            );
        }
    }
    let mut entry = match read_entry_checked_in(&reg, dir)? {
        Some(existing) => existing,
        None if require_existing => {
            anyhow::bail!(
                "Chamber {} is no longer registered in the hub registry; refusing to resurrect forgotten chamber",
                dir.display()
            );
        }
        None => DaemonEntry {
            pid: None,
            dir: dir.to_string_lossy().to_string(),
            socket_path: None,
            archived: false,
        },
    };
    entry.archived = archived;
    write_entry_in(&reg, dir, &entry)
}

fn write_entry_in(reg: &Path, dir: &Path, entry: &DaemonEntry) -> Result<()> {
    let path = reg.join(entry_filename(dir));
    crate::persistence::write_atomic(&path, serde_json::to_string(entry)?)?;
    Ok(())
}

fn fingerprint_dir_unlocked(reg: &Path) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let mut entries: Vec<(String, String)> = Vec::new();
    let rd = std::fs::read_dir(reg).ok()?;
    for file in rd {
        let file = file.ok()?;
        let path = file.path();
        if path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        let name = file.file_name().to_string_lossy().into_owned();
        let content = match std::fs::read_to_string(&path) {
            Ok(c) => c,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return None,
        };
        entries.push((name, content));
    }
    entries.sort();
    entries.hash(&mut hasher);
    Some(hasher.finish())
}

/// Fallible variant of [`fingerprint`] returning `None` if the registry
/// directory or any entry could not be read so callers do not advance their
/// staleness cursor across transient errors (Round 80 P2-5).
pub fn fingerprint_checked() -> Option<u64> {
    let reg = registry_dir().ok()?;
    fingerprint_dir_unlocked(&reg)
}

/// Read-only content fingerprint of the whole registry: every entry file's
/// name and bytes folded into one hash. Unlike [`list`], which repairs the
/// store as it reads (rewriting entries, pruning dead ones), this changes
/// nothing on disk — so the hub's registry watch can poll it and have its own
/// refresh's repair writes compare equal instead of retriggering forever.
pub fn fingerprint() -> u64 {
    fingerprint_checked().unwrap_or(0)
}

/// Mark this daemon as stopped while preserving the chamber entry.
pub fn unregister(dir: &Path) {
    let Ok(reg) = registry_dir() else {
        return;
    };
    let Ok(_lock) = registry_lock(&reg) else {
        return;
    };
    let archived = read_entry_in(&reg, dir)
        .map(|e| e.archived)
        .unwrap_or(false);
    let entry = DaemonEntry {
        pid: None,
        dir: dir.to_string_lossy().to_string(),
        socket_path: None,
        archived,
    };
    let _ = write_entry_in(&reg, dir, &entry);
}

/// Fallible chamber membership check under `.registry.lock` returning:
/// - `Ok(true)` when registered (or registry not required) and unarchived (if
///   `require_unarchived`)
/// - `Ok(false)` when positively ineligible (archived, missing from registry
///   when `require_existing`, or `dir_pin` confirmed missing/replaced)
/// - `Err(e)` on transient filesystem/registry inspection errors so callers
///   retry instead of treating uncertainty as confirmed ineligibility
///   (Round 84 P2-15).
pub(crate) fn check_chamber_membership_with_pin(
    dir_pin: &crate::lifecycle::ChamberDirPin,
    require_existing: bool,
    require_unarchived: bool,
) -> Result<bool> {
    let reg = registry_dir()?;
    let _lock = registry_lock(&reg)?;
    if !dir_pin.verify_checked("under registry lock verifying chamber membership")? {
        return Ok(false);
    }
    let dir = dir_pin.canonical_path();
    match read_entry_checked_in(&reg, dir)? {
        Some(entry) => Ok(!(require_unarchived && entry.archived)),
        None => Ok(!require_existing),
    }
}

/// Verify chamber registry membership and (optionally) unarchived state under
/// `.registry.lock` while revalidating `dir_pin`, propagating registry read or
/// parse errors so queued start/stop/restart operations can never launch an
/// archived chamber or resurrect a forgotten external chamber (Round 83 P2-11).
pub(crate) fn verify_chamber_membership_with_pin(
    dir_pin: &crate::lifecycle::ChamberDirPin,
    require_existing: bool,
    require_unarchived: bool,
) -> Result<()> {
    let reg = registry_dir()?;
    let _lock = registry_lock(&reg)?;
    dir_pin.verify("under registry lock verifying chamber membership")?;
    let dir = dir_pin.canonical_path();
    match read_entry_checked_in(&reg, dir)? {
        Some(entry) => {
            if require_unarchived && entry.archived {
                anyhow::bail!("Unarchive the chamber before launching it");
            }
            Ok(())
        }
        None if require_existing => {
            anyhow::bail!(
                "Chamber {} is no longer registered in the hub registry",
                dir.display()
            );
        }
        None => Ok(()),
    }
}

/// Fallible canonicalization used during destructive registry reconciliation:
/// returns `Ok(Some(canon))` on success, `Ok(None)` ONLY when absence or a
/// non-directory path component is positively established, and propagates
/// `Err` on uncertain errors like `EACCES`/`EIO` so historical aliases can
/// never silently survive and resurrect a forgotten chamber (Round 84 P2-13).
fn canonicalize_checked_for_forget(path: &Path) -> Result<Option<PathBuf>> {
    match std::fs::canonicalize(path) {
        Ok(canon) => Ok(Some(canon)),
        Err(e) if crate::lifecycle::is_confirmed_dir_absence_or_type_mismatch(&e) => Ok(None),
        Err(e) => Err(e).with_context(|| {
            format!(
                "failed to resolve registry alias path {} while forgetting chamber",
                path.display()
            )
        }),
    }
}

#[cfg(test)]
thread_local! {
    /// Injects an `EIO` failure on the N-th (0-indexed) unlink inside
    /// `forget_chamber_returning_backups` Phase 2 so tests can deterministically
    /// verify atomic rollback of earlier unlinks under `.registry.lock`
    /// (Round 85 P2-1).
    pub(crate) static TEST_FAIL_FORGET_UNLINK_INDEX: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
}

/// Remove a chamber from the user registry permanently so Cryohub stops
/// surfacing it. Enumerates and validates ALL direct and alias removal
/// candidates BEFORE unlinking a single file, propagates fallible alias
/// canonicalization and directory-iteration errors, and returns raw backups of
/// the removed registry entries so managed deletion can roll back if directory
/// detach fails before touching chamber files (Round 83 P2-12, Round 84 P2-12,
/// P2-13).
pub(crate) fn forget_chamber_returning_backups(dir: &Path) -> Result<Vec<(PathBuf, Vec<u8>)>> {
    let reg = registry_dir()?;
    let _lock = registry_lock(&reg)?;
    let raw = dir.to_path_buf();
    let target = canonicalize_checked_for_forget(dir)?.unwrap_or_else(|| raw.clone());
    let direct_path = reg.join(entry_filename(&target));
    let raw_path = (raw != target).then(|| reg.join(entry_filename(&raw)));

    // Phase 1: Enumerate and validate ALL candidate entries BEFORE unlinking
    // anything so a directory/permission/alias error never leaves a partially
    // removed registry.
    let mut candidates: std::collections::BTreeMap<PathBuf, Vec<u8>> =
        std::collections::BTreeMap::new();
    let rd = std::fs::read_dir(&reg)
        .with_context(|| format!("failed to read registry directory {}", reg.display()))?;
    for file_res in rd {
        let file = file_res
            .with_context(|| format!("failed to enumerate registry directory {}", reg.display()))?;
        let file_path = file.path();
        if file_path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        let bytes = match std::fs::read(&file_path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                return Err(e).with_context(|| {
                    format!(
                        "failed to inspect registry entry {} while forgetting chamber",
                        file_path.display()
                    )
                });
            }
        };
        let is_direct =
            file_path == direct_path || raw_path.as_ref().is_some_and(|p| *p == file_path);
        if is_direct {
            candidates.insert(file_path, bytes);
            continue;
        }
        let Ok(content) = std::str::from_utf8(&bytes) else {
            continue;
        };
        let Ok(entry) = serde_json::from_str::<DaemonEntry>(content) else {
            continue;
        };
        let entry_path = PathBuf::from(&entry.dir);
        let matches = if entry_path == raw || entry_path == target {
            true
        } else {
            canonicalize_checked_for_forget(&entry_path)?.is_some_and(|canon| canon == target)
        };
        if matches {
            candidates.insert(file_path, bytes);
        }
    }

    // Phase 2: Unlink all validated candidate files, rolling back any earlier
    // removals under the still-held `.registry.lock` if a later unlink fails
    // (Round 85 P2-1).
    let mut removed: Vec<(PathBuf, Vec<u8>)> = Vec::with_capacity(candidates.len());
    for (idx, (path, bytes)) in candidates.into_iter().enumerate() {
        #[cfg(test)]
        let injected_err: Option<std::io::Error> = TEST_FAIL_FORGET_UNLINK_INDEX.with(|slot| {
            if slot.get() == Some(idx) {
                slot.set(None);
                #[cfg(unix)]
                return Some(std::io::Error::from_raw_os_error(libc::EIO));
                #[cfg(not(unix))]
                return Some(std::io::Error::other("injected forget unlink EIO"));
            }
            None
        });
        #[cfg(not(test))]
        let (injected_err, _idx): (Option<std::io::Error>, usize) = (None, idx);

        let unlink_res = match injected_err {
            Some(e) => Err(e),
            None => std::fs::remove_file(&path),
        };
        match unlink_res {
            Ok(()) => removed.push((path, bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                let mut rollback_errs = Vec::new();
                for (rb_path, rb_bytes) in &removed {
                    if let Err(rb_err) = crate::persistence::write_atomic(rb_path, rb_bytes) {
                        rollback_errs.push(format!("{}: {rb_err:#}", rb_path.display()));
                    }
                }
                if rollback_errs.is_empty() {
                    return Err(e).with_context(|| {
                        format!(
                            "failed to remove registry entry {} (rolled back {} earlier removals)",
                            path.display(),
                            removed.len()
                        )
                    });
                }
                return Err(e).with_context(|| {
                    format!(
                        "failed to remove registry entry {} AND registry rollback failed for [{}]",
                        path.display(),
                        rollback_errs.join("; ")
                    )
                });
            }
        }
    }
    Ok(removed)
}

/// Restore registry entries previously removed by
/// [`forget_chamber_returning_backups`] when a subsequent pre-drain managed
/// detach fails before touching chamber files (Round 84 P2-12).
pub(crate) fn restore_forgotten_entries(backups: &[(PathBuf, Vec<u8>)]) -> Result<()> {
    if backups.is_empty() {
        return Ok(());
    }
    let reg = registry_dir()?;
    let _lock = registry_lock(&reg)?;
    for (path, bytes) in backups {
        if !path.exists() {
            crate::persistence::write_atomic(path, bytes)?;
        }
    }
    Ok(())
}

/// Remove a chamber from the user registry permanently so Cryohub stops
/// surfacing it. Removes both direct hash matches and any alias entries whose
/// stored path resolves to the same directory, propagating non-`NotFound`
/// unlink, alias-resolution, or directory-iteration errors (Round 83 P2-12,
/// Round 84 P2-12, P2-13).
pub fn forget_chamber(dir: &Path) -> Result<()> {
    forget_chamber_returning_backups(dir).map(|_| ())
}

/// Detailed result of [`list_checked`] capturing per-chamber inspection
/// uncertainty and the exact post-repair registry fingerprint computed while
/// still holding `.registry.lock` (Round 81 P2-5, P2-6, P2-7).
pub struct RegistryListing {
    pub entries: Vec<DaemonEntry>,
    pub had_error: bool,
    /// True when directory iteration or reading an unidentified `.json` file
    /// failed so callers cannot enumerate which specific chamber(s) were missed.
    pub unknown_missing: bool,
    /// Specific chamber paths whose config/metadata inspection failed
    /// transiently (preserved during partial refresh without resurrecting
    /// deliberately forgotten chambers).
    pub uncertain_paths: std::collections::HashSet<PathBuf>,
    /// Content fingerprint computed AFTER registry repairs while still holding
    /// `.registry.lock` so polling advances strictly to the consumed snapshot.
    pub post_repair_fingerprint: Option<u64>,
}

/// Confirm whether `chamber_dir`'s `cryo.toml` is genuinely absent (safe to
/// prune), live (present), or uncertain (transient error / active config CAS
/// writer / interrupted isolation) without ever racing a concurrent
/// `ENOSYS` CAS publication (Round 80 P2-4, P2-5, Round 81 P2-5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConfigPresence {
    Present,
    ConfirmedAbsent,
    Uncertain,
}

pub(crate) fn inspect_chamber_config_presence(chamber_dir: &Path) -> ConfigPresence {
    let cfg_path = crate::config::config_path(chamber_dir);
    let iso_path = chamber_dir.join(crate::lifecycle::cas_isolation_dir_name("cryo.toml"));
    let check_pair = || -> ConfigPresence {
        match std::fs::symlink_metadata(&cfg_path) {
            Ok(_) => ConfigPresence::Present,
            Err(e) if crate::lifecycle::is_confirmed_dir_absence_or_type_mismatch(&e) => {
                match std::fs::symlink_metadata(&iso_path) {
                    Ok(_) => ConfigPresence::Uncertain,
                    Err(ie) if crate::lifecycle::is_confirmed_dir_absence_or_type_mismatch(&ie) => {
                        ConfigPresence::ConfirmedAbsent
                    }
                    Err(_) => ConfigPresence::Uncertain,
                }
            }
            Err(_) => ConfigPresence::Uncertain,
        }
    };

    match check_pair() {
        ConfigPresence::Present => return ConfigPresence::Present,
        ConfigPresence::Uncertain => return ConfigPresence::Uncertain,
        ConfigPresence::ConfirmedAbsent => {}
    }

    // Both `cryo.toml` and `.cryo-cas-iso-cryo.toml` appeared absent. To close
    // the race where `cryo.toml` was isolated during the first stat and
    // published+cleaned before the second stat (without creating `.cryo/` in
    // non-chamber directories), coordinate non-blockingly with an existing
    // `.cryo/.config.lock` (never blocking `.registry.lock` -> deadlock-free)
    // and re-check both before confirming absence (Round 81 P2-5, Round 82 P2-2).
    let cfg_lock_path = chamber_dir.join(".cryo").join(".config.lock");
    match std::fs::symlink_metadata(&cfg_lock_path) {
        Ok(_) => match crate::persistence::FileLock::try_lock_exclusive_in_existing_dir(
            chamber_dir,
            &cfg_lock_path,
        ) {
            Ok(None) => ConfigPresence::Uncertain,
            Ok(Some(_cfg_lock)) => check_pair(),
            Err(e) if crate::lifecycle::is_confirmed_dir_absence_or_type_mismatch(&e) => {
                check_pair()
            }
            Err(_) => ConfigPresence::Uncertain,
        },
        Err(e) if crate::lifecycle::is_confirmed_dir_absence_or_type_mismatch(&e) => check_pair(),
        Err(_) => ConfigPresence::Uncertain,
    }
}

/// List all remembered chambers while reporting partial read/inspection errors,
/// exact uncertain chamber paths, and the lock-held post-repair fingerprint
/// (Round 80 P2-4, P2-5, Round 81 P2-5, P2-6, P2-7).
pub fn list_checked_detailed() -> Result<RegistryListing> {
    struct Candidate {
        entry: DaemonEntry,
        file_path: PathBuf,
        canonical_file: PathBuf,
        is_canonical_file: bool,
        dirty: bool,
    }

    let reg = registry_dir()?;
    let _lock = registry_lock(&reg)?;
    let mut entries = std::collections::BTreeMap::<PathBuf, Candidate>::new();
    let mut remove_paths = Vec::new();
    let mut had_error = false;
    let mut unknown_missing = false;
    let mut uncertain_paths = std::collections::HashSet::new();

    let dir = std::fs::read_dir(&reg)
        .with_context(|| format!("failed to read registry directory {}", reg.display()))?;

    for file in dir {
        let file = match file {
            Ok(f) => f,
            Err(_) => {
                had_error = true;
                unknown_missing = true;
                continue;
            }
        };
        let file_path = file.path();
        if file_path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        let content = match std::fs::read_to_string(&file_path) {
            Ok(c) => c,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                had_error = true;
                unknown_missing = true;
                continue;
            }
        };
        let mut entry: DaemonEntry = match serde_json::from_str(&content) {
            Ok(e) => e,
            Err(_) => {
                // Held under `.registry.lock` with atomic writers, so invalid
                // JSON is genuine corruption rather than a concurrent write.
                let _ = std::fs::remove_file(&file_path);
                continue;
            }
        };

        let chamber_dir = PathBuf::from(&entry.dir);
        match inspect_chamber_config_presence(&chamber_dir) {
            ConfigPresence::Present => {}
            ConfigPresence::ConfirmedAbsent => {
                let _ = std::fs::remove_file(&file_path);
                continue;
            }
            ConfigPresence::Uncertain => {
                had_error = true;
                uncertain_paths.insert(canonical_dir(&chamber_dir));
                continue;
            }
        }

        let mut dirty = false;
        if let Some(pid) = entry.pid {
            if !crate::process::is_pid_alive(pid) {
                entry.pid = None;
                entry.socket_path = None;
                dirty = true;
            }
        }

        let canonical = canonical_dir(&chamber_dir);
        let canonical_file = reg.join(entry_filename(&canonical));
        let candidate = Candidate {
            entry,
            is_canonical_file: file_path == canonical_file,
            file_path,
            canonical_file,
            dirty,
        };

        match entries.entry(canonical) {
            std::collections::btree_map::Entry::Vacant(slot) => {
                slot.insert(candidate);
            }
            std::collections::btree_map::Entry::Occupied(mut slot) => {
                if candidate.is_canonical_file && !slot.get().is_canonical_file {
                    remove_paths.push(slot.get().file_path.clone());
                    slot.insert(candidate);
                } else {
                    remove_paths.push(candidate.file_path);
                }
            }
        }
    }

    let mut out = Vec::new();
    for candidate in entries.into_values() {
        if candidate.file_path != candidate.canonical_file {
            crate::persistence::write_atomic(
                &candidate.canonical_file,
                serde_json::to_string(&candidate.entry)?,
            )?;
            remove_paths.push(candidate.file_path);
        } else if candidate.dirty {
            crate::persistence::write_atomic(
                &candidate.file_path,
                serde_json::to_string(&candidate.entry)?,
            )?;
        }
        out.push(candidate.entry);
    }

    for path in remove_paths {
        let _ = std::fs::remove_file(path);
    }

    let post_repair_fingerprint = fingerprint_dir_unlocked(&reg);
    Ok(RegistryListing {
        entries: out,
        had_error,
        unknown_missing,
        uncertain_paths,
        post_repair_fingerprint,
    })
}

/// Tuple wrapper around [`list_checked_detailed`] returning `(entries, had_error)`.
pub fn list_checked() -> Result<(Vec<DaemonEntry>, bool)> {
    let listing = list_checked_detailed()?;
    Ok((listing.entries, listing.had_error))
}

/// List all remembered chambers. Missing chamber directories are pruned;
/// dead PIDs are cleared so the entry remains visible as stopped.
pub fn list() -> Result<Vec<DaemonEntry>> {
    list_checked_detailed().map(|listing| listing.entries)
}

#[cfg(test)]
#[path = "unit_tests/registry.rs"]
mod tests;
