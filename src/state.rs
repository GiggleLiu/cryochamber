// src/state.rs
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CryoState {
    pub session_number: u32,
    pub pid: Option<u32>,
    // --- CLI overrides (only set if user passed explicit flags to `cryo start`) ---
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_override: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_session_duration_override: Option<u64>,

    /// Identity token for the currently running daemon instance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,

    /// Stable identifier for the current chamber run, minted on each fresh
    /// `cryo start` and preserved across daemon restarts/exits so external
    /// deduplication never collides when a new run
    /// resets `session_number` to 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,

    /// True while the daemon has an agent subprocess running a session.
    /// Set `true` before spawning and cleared after `run_one_session` returns
    /// (success or crash), and again on daemon startup. The hub reads this
    /// flag to animate the sidebar "agent running" dot.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub session_active: bool,

    /// True iff the previous session exited without calling `cryo-agent hibernate`.
    /// Used to inject a "previous session crashed" notice into the next prompt so
    /// the agent can check `messages/inbox/archive/` and decide whether any
    /// message still needs a response. Cleared once the notice has been delivered.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub previous_session_crashed: bool,
}

pub fn state_path(dir: &Path) -> PathBuf {
    dir.join("timer.json")
}

pub fn save_state(path: &Path, state: &CryoState) -> Result<()> {
    let json = serde_json::to_string_pretty(state)?;
    let max_bytes = crate::persistence::MAX_CONFIG_FILE_BYTES;
    if json.len() as u64 > max_bytes {
        anyhow::bail!(
            "timer.json {} serialized size ({} bytes) exceeds {max_bytes}-byte safety limit; preserving previous file",
            path.display(),
            json.len()
        );
    }
    crate::persistence::write_atomic(path, json)?;
    Ok(())
}

pub fn load_state(path: &Path) -> Result<Option<CryoState>> {
    // Use bounded, non-blocking, non-symlink regular-file reads so a FIFO or
    // special file at `timer.json` can never block guarded CLI startup
    // indefinitely while holding `.lifecycle.lock` (Round 54 P2-6).
    let Some((bytes, _id)) = crate::persistence::read_regular_file_bounded(
        path,
        "timer.json",
        crate::persistence::MAX_CONFIG_FILE_BYTES,
    )?
    else {
        return Ok(None);
    };
    let contents = std::str::from_utf8(&bytes)
        .map_err(|e| anyhow::anyhow!("timer.json {} is not valid UTF-8: {e}", path.display()))?;
    if contents.trim().is_empty() {
        // File exists but is empty — likely caught mid-write (truncate-then-write race).
        return Ok(None);
    }
    let state: CryoState = serde_json::from_str(contents)?;
    Ok(Some(state))
}

pub fn new_instance_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("{:x}-{:x}", std::process::id(), nanos)
}

pub fn new_run_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

pub fn is_locked(state: &CryoState) -> bool {
    state.pid.is_some_and(crate::process::is_pid_alive)
}

#[cfg(test)]
#[path = "unit_tests/state.rs"]
mod tests;
