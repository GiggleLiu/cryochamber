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

/// Return the registry directory, creating it if needed.
///
/// Prefers `$XDG_STATE_HOME/cryo/chambers/` so stopped chambers survive
/// daemon exit and reboot, falls back to `~/.cryo/chambers/`.
fn registry_dir() -> Result<PathBuf> {
    let dir = if let Ok(state_home) = std::env::var("XDG_STATE_HOME") {
        PathBuf::from(state_home).join("cryo").join("chambers")
    } else {
        let home = std::env::var("HOME").context("HOME not set")?;
        PathBuf::from(home).join(".cryo").join("chambers")
    };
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

/// Read the current on-disk entry for a chamber, if any.
fn read_entry_in(reg: &Path, dir: &Path) -> Option<DaemonEntry> {
    let path = reg.join(entry_filename(dir));
    let content = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&content).ok()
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

fn write_entry_in(reg: &Path, dir: &Path, entry: &DaemonEntry) -> Result<()> {
    let path = reg.join(entry_filename(dir));
    crate::persistence::write_atomic(&path, serde_json::to_string(entry)?)?;
    Ok(())
}

/// Read-only content fingerprint of the whole registry: every entry file's
/// name and bytes folded into one hash. Unlike [`list`], which repairs the
/// store as it reads (rewriting entries, pruning dead ones), this changes
/// nothing on disk — so the hub's registry watch can poll it and have its own
/// refresh's repair writes compare equal instead of retriggering forever.
pub fn fingerprint() -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let Ok(reg) = registry_dir() else {
        return 0;
    };
    let mut entries: Vec<(String, String)> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&reg) {
        for file in rd.flatten() {
            let path = file.path();
            if path.extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            let name = file.file_name().to_string_lossy().into_owned();
            let content = std::fs::read_to_string(&path).unwrap_or_default();
            entries.push((name, content));
        }
    }
    entries.sort();
    entries.hash(&mut hasher);
    hasher.finish()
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

/// Remove a chamber from the user registry permanently so Cryohub stops
/// surfacing it. Removes both direct hash matches and any alias entries whose
/// stored path resolves to the same directory.
pub fn forget_chamber(dir: &Path) -> Result<()> {
    let reg = registry_dir()?;
    let _lock = registry_lock(&reg)?;
    let target = canonical_dir(dir);
    let raw = dir.to_path_buf();

    let direct = reg.join(entry_filename(&target));
    let _ = std::fs::remove_file(&direct);
    if raw != target {
        let _ = std::fs::remove_file(reg.join(entry_filename(&raw)));
    }

    if let Ok(rd) = std::fs::read_dir(&reg) {
        for file in rd.flatten() {
            let file_path = file.path();
            if file_path.extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            let Ok(content) = std::fs::read_to_string(&file_path) else {
                continue;
            };
            let Ok(entry) = serde_json::from_str::<DaemonEntry>(&content) else {
                continue;
            };
            let entry_path = PathBuf::from(&entry.dir);
            if entry_path == raw || entry_path == target || canonical_dir(&entry_path) == target {
                let _ = std::fs::remove_file(&file_path);
            }
        }
    }
    Ok(())
}

/// List all remembered chambers. Missing chamber directories are pruned;
/// dead PIDs are cleared so the entry remains visible as stopped.
pub fn list() -> Result<Vec<DaemonEntry>> {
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

    let dir = match std::fs::read_dir(&reg) {
        Ok(dir) => dir,
        Err(_) => return Ok(Vec::new()),
    };

    for file in dir {
        let file = file?;
        let file_path = file.path();
        if file_path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        let content = match std::fs::read_to_string(&file_path) {
            Ok(c) => c,
            Err(_) => continue,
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
        if !crate::config::config_path(&chamber_dir).exists() {
            let _ = std::fs::remove_file(&file_path);
            continue;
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

    Ok(out)
}

#[cfg(test)]
#[path = "unit_tests/registry.rs"]
mod tests;
