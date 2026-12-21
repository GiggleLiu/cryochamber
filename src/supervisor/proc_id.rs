//! Cross-platform worker process identity capture and verification.
//!
//! Prevents startup crash recovery from ever signaling an unrelated process
//! group after a host reboot or OS PID recycling by binding each active
//! session's `pgid` to `(boot_id, start_time)` in SQLite `meta`.

use serde::{Deserialize, Serialize};

use crate::db::{Db, DbResult};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerProcessIdentity {
    pub pgid: u32,
    pub boot_id: String,
    pub start_time: String,
}

fn meta_key(session_id: i64) -> String {
    format!("session_proc:{session_id}")
}

/// Capture the current host boot identity and process start timestamp for `pid`.
/// Returns `None` if the platform cannot prove ownership (recovery will then
/// reconcile DB state without sending signals).
pub fn capture_process_identity(pid: u32) -> Option<WorkerProcessIdentity> {
    if pid <= 1 {
        return None;
    }
    let boot_id = current_boot_id()?;
    let start_time = process_start_time(pid)?;
    Some(WorkerProcessIdentity {
        pgid: pid,
        boot_id,
        start_time,
    })
}

/// Returns `true` ONLY when `saved` provably belongs to a currently live
/// process from the same host boot with the exact same OS start timestamp.
pub fn verify_process_identity(saved: &WorkerProcessIdentity) -> bool {
    if saved.pgid <= 1 {
        return false;
    }
    let Some(cur_boot) = current_boot_id() else {
        return false;
    };
    if cur_boot != saved.boot_id {
        return false;
    }
    let Some(cur_start) = process_start_time(saved.pgid) else {
        return false;
    };
    cur_start == saved.start_time
}

/// Persist `identity` into `meta` alongside `sessions.pgid`.
pub fn save_session_process_identity(
    db: &Db,
    session_id: i64,
    identity: &WorkerProcessIdentity,
) -> DbResult<()> {
    let encoded = serde_json::to_string(identity)
        .map_err(|e| crate::db::DbError::Internal(anyhow::Error::new(e)))?;
    db.set_meta(&meta_key(session_id), &encoded)?;
    db.set_session_pgid(session_id, i64::from(identity.pgid))
}

/// Load a persisted worker process identity for `session_id`, if present.
pub fn load_session_process_identity(
    db: &Db,
    session_id: i64,
) -> DbResult<Option<WorkerProcessIdentity>> {
    let Some(raw) = db.get_meta(&meta_key(session_id))? else {
        return Ok(None);
    };
    if raw.trim().is_empty() {
        return Ok(None);
    }
    match serde_json::from_str::<WorkerProcessIdentity>(&raw) {
        Ok(id) => Ok(Some(id)),
        Err(_) => Ok(None),
    }
}

/// Clear both `sessions.pgid` and the persisted `session_proc:<id>` metadata.
pub fn clear_session_process_identity(db: &Db, session_id: i64) {
    let _ = db.clear_session_pgid(session_id);
    let _ = db.set_meta(&meta_key(session_id), "");
}

#[cfg(target_os = "linux")]
fn current_boot_id() -> Option<String> {
    let raw = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

#[cfg(target_os = "linux")]
fn process_start_time(pid: u32) -> Option<String> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // Field 2 (`comm`) may contain spaces and parentheses; locate the LAST `)`
    // so subsequent fields have stable indices starting at field 3 (`state`).
    let after_comm = stat.rsplit_once(')')?.1.trim_start();
    // Field 22 (`starttime`) is index 19 (0-based) after field 2 (`comm`):
    // 0:state(3), 1:ppid(4), ..., 19:starttime(22).
    let starttime = after_comm.split_whitespace().nth(19)?;
    (!starttime.is_empty()).then(|| starttime.to_string())
}

#[cfg(target_os = "macos")]
fn current_boot_id() -> Option<String> {
    let mut mib = [libc::CTL_KERN, libc::KERN_BOOTTIME];
    let mut tv: libc::timeval = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::timeval>();
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as libc::c_uint,
            (&mut tv as *mut libc::timeval).cast::<libc::c_void>(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return None;
    }
    Some(format!("{}:{}", tv.tv_sec, tv.tv_usec))
}

#[cfg(target_os = "macos")]
fn process_start_time(pid: u32) -> Option<String> {
    let pid_i32 = i32::try_from(pid).ok()?;
    let mut mib = [
        libc::CTL_KERN,
        libc::KERN_PROC,
        libc::KERN_PROC_PID,
        pid_i32,
    ];
    let mut info: libc::kinfo_proc = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::kinfo_proc>();
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as libc::c_uint,
            (&mut info as *mut libc::kinfo_proc).cast::<libc::c_void>(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 || len == 0 {
        return None;
    }
    let tv = info.kp_proc.p_starttime;
    Some(format!("{}:{}", tv.tv_sec, tv.tv_usec))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn current_boot_id() -> Option<String> {
    None
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn process_start_time(_pid: u32) -> Option<String> {
    None
}
