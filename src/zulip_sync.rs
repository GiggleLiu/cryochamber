use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Persistent state for the Zulip sync utility.
/// Stored in `zulip-sync.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZulipSyncState {
    /// Zulip server URL (e.g. "https://zulip.example.com")
    pub site: String,
    /// Zulip stream name
    pub stream: String,
    /// Zulip stream numeric ID
    pub stream_id: u64,
    /// Bot's email address (used to filter own messages on pull)
    pub self_email: String,
    /// Topic name for outgoing messages (default: "cryochamber")
    #[serde(default)]
    pub topic: Option<String>,
    /// ID of the last fetched message (anchor for polling)
    #[serde(default)]
    pub last_message_id: Option<u64>,
    /// Last session number that was pushed (to prevent duplicate posts)
    #[serde(default)]
    pub last_pushed_session: Option<u32>,
    /// Stable chamber run ID paired with `last_pushed_session` so a fresh
    /// `cryo start` (which resets session_number to 0) is never skipped as
    /// already pushed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_pushed_run_id: Option<String>,
}

impl ZulipSyncState {
    /// Get the topic name, defaulting to "cryochamber".
    pub fn topic_name(&self) -> &str {
        self.topic.as_deref().unwrap_or("cryochamber")
    }
}

pub fn initial_last_message_id(
    import_history: bool,
    newest_message_id: Option<u64>,
) -> Option<u64> {
    if import_history {
        None
    } else {
        newest_message_id
    }
}

pub fn remember_seen_message_id(previous: Option<u64>, seen: Option<u64>) -> Option<u64> {
    match (previous, seen) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (None, Some(b)) => Some(b),
        (Some(a), None) => Some(a),
        (None, None) => None,
    }
}

pub fn sync_lock_path(dir: &Path) -> PathBuf {
    dir.join(".cryo").join(".zulip-sync.lock")
}

pub fn sync_state_path(dir: &Path) -> PathBuf {
    dir.join("zulip-sync.json")
}

pub fn imported_receipt_path(dir: &Path) -> PathBuf {
    dir.join(".cryo").join("zulip-imported-ids.json")
}

/// Cap on retained imported Zulip message IDs in the durable deduplication
/// receipt. High enough to span many pagination windows while keeping the file
/// small and fast to rewrite durably.
const MAX_IMPORTED_IDS: usize = 10_000;

/// Archive-aware durable receipt of Zulip message IDs already imported into the
/// chamber inbox. Prevents duplicate imports if a pull crashes mid-batch or if
/// cursor persistence (`zulip-sync.json`) fails after messages were written and
/// potentially archived by the daemon.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ZulipImportReceipt {
    #[serde(default)]
    pub imported_ids: BTreeSet<u64>,
}

impl ZulipImportReceipt {
    /// Load the receipt from disk. If no receipt file exists yet (e.g. chamber
    /// upgraded from an older version), seed it from any `zulip_message_id`
    /// already present in `messages/inbox/` and `messages/inbox/archive/`.
    pub fn load_or_seed(dir: &Path) -> Result<Self> {
        let path = imported_receipt_path(dir);
        if path.exists() {
            let raw = std::fs::read_to_string(&path)?;
            if !raw.trim().is_empty() {
                let receipt: Self = serde_json::from_str(&raw)?;
                return Ok(receipt);
            }
        }
        let mut imported_ids = BTreeSet::new();
        let store = crate::channel::store::MessageStore::new(dir.to_path_buf());
        for rows in [
            store.read_inbox_named().unwrap_or_default(),
            store.read_inbox_archive_named().unwrap_or_default(),
        ] {
            for (_, msg) in rows {
                if let Some(id) = msg
                    .metadata
                    .get("zulip_message_id")
                    .and_then(|v| v.parse::<u64>().ok())
                {
                    imported_ids.insert(id);
                }
            }
        }
        let mut receipt = Self { imported_ids };
        receipt.trim();
        Ok(receipt)
    }

    pub fn contains(&self, id: u64) -> bool {
        self.imported_ids.contains(&id)
    }

    pub fn record(&mut self, id: u64) {
        self.imported_ids.insert(id);
        self.trim();
    }

    pub fn save(&self, dir: &Path) -> Result<()> {
        let path = imported_receipt_path(dir);
        let json = serde_json::to_string(&self)?;
        crate::persistence::write_durable(&path, json)?;
        Ok(())
    }

    fn trim(&mut self) {
        while self.imported_ids.len() > MAX_IMPORTED_IDS {
            let _ = self.imported_ids.pop_first();
        }
    }
}

/// True iff `(session_num, run_id)` has already been pushed according to
/// `sync_state`. When a chamber has a `run_id`, both the run ID and session
/// number must match so a fresh `cryo start` never collides with a prior run's
/// `last_pushed_session`.
pub fn is_session_already_pushed(
    sync_state: &ZulipSyncState,
    session_num: u32,
    run_id: Option<&str>,
) -> bool {
    if sync_state.last_pushed_session != Some(session_num) {
        return false;
    }
    match run_id {
        Some(current_run) => sync_state.last_pushed_run_id.as_deref() == Some(current_run),
        None => true,
    }
}

pub fn save_sync_state(path: &Path, state: &ZulipSyncState) -> Result<()> {
    let json = serde_json::to_string_pretty(state)?;
    crate::persistence::write_durable(path, json)?;
    Ok(())
}

/// Serialize a read-modify-write transaction on `zulip-sync.json` under the
/// per-chamber cross-process lock so concurrent `pull`, `push`, and
/// `sync-daemon` operations cannot clobber each other's fields.
pub fn update_sync_state<F>(dir: &Path, mut update: F) -> Result<Option<ZulipSyncState>>
where
    F: FnMut(&mut ZulipSyncState),
{
    let _lock = crate::persistence::FileLock::lock_exclusive(&sync_lock_path(dir))?;
    update_sync_state_locked(dir, &mut update)
}

/// Same as [`update_sync_state`] when the caller already holds
/// [`sync_lock_path`].
pub fn update_sync_state_locked<F>(dir: &Path, mut update: F) -> Result<Option<ZulipSyncState>>
where
    F: FnMut(&mut ZulipSyncState),
{
    let path = sync_state_path(dir);
    let Some(mut state) = load_sync_state(&path)? else {
        return Ok(None);
    };
    update(&mut state);
    save_sync_state(&path, &state)?;
    Ok(Some(state))
}

pub fn load_sync_state(path: &Path) -> Result<Option<ZulipSyncState>> {
    if !path.exists() {
        return Ok(None);
    }
    let contents = std::fs::read_to_string(path)?;
    let state: ZulipSyncState = serde_json::from_str(&contents)?;
    Ok(Some(state))
}

pub fn sync_pid_path(dir: &Path) -> PathBuf {
    dir.join("cryo-zulip-sync.pid")
}

pub fn read_sync_pid(dir: &Path) -> Option<u32> {
    let content = std::fs::read_to_string(sync_pid_path(dir)).ok()?;
    content.trim().parse::<u32>().ok()
}

pub fn is_sync_running(dir: &Path) -> bool {
    read_sync_pid(dir).is_some_and(crate::process::is_pid_alive)
}

pub fn summarize(dir: &Path) -> Option<crate::sync_common::SyncSummary> {
    let state = load_sync_state(&dir.join("zulip-sync.json"))
        .ok()
        .flatten()?;
    Some(crate::sync_common::SyncSummary {
        backend: crate::sync_common::SyncBackend::Zulip,
        configured: true,
        installed: crate::service::is_installed("zulip-sync", dir),
        running: is_sync_running(dir),
        target: format!("{} · {} / {}", state.site, state.stream, state.topic_name()),
        last_pushed_session: state.last_pushed_session,
        log_tail_path: dir.join("cryo-zulip-sync.log"),
    })
}

#[cfg(test)]
#[path = "unit_tests/zulip_sync.rs"]
mod pid_tests;
