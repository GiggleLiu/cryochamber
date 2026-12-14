use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

use crate::channel::store::MessageStore;
use crate::config;
use crate::daemon_client;
use crate::state::{self, CryoState};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DaemonLaunchMode {
    BackgroundProcess,
    Service,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StartOptions {
    pub agent_override: Option<String>,
    pub max_session_duration_override: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct PreparedStart {
    pub effective_agent: String,
    pub state: CryoState,
}

pub fn require_valid_project(dir: &Path) -> Result<()> {
    if !config::config_path(dir).exists() {
        anyhow::bail!(
            "No cryochamber project in this directory: no cryo.toml found. Run `cryo init` first."
        );
    }
    Ok(())
}

pub fn require_live_daemon(dir: &Path) -> Result<CryoState> {
    require_valid_project(dir)?;
    let cryo_state = state::load_state(&state::state_path(dir))?
        .context("No daemon state found. Run `cryo start` first.")?;
    if !state::is_locked(&cryo_state) || !daemon_responding(dir) {
        anyhow::bail!(
            "No live daemon in this directory (stale state from a previous run). \
             Run `cryo start` to start a new one, or `cryo cancel` to clean up stale state."
        );
    }
    Ok(cryo_state)
}

/// Path to the exclusive advisory lock held by a live daemon for its entire
/// lifetime. Probing this lock distinguishes a truly live Cryochamber daemon
/// from a recycled/stale PID recorded in `timer.json`.
pub fn daemon_lock_path(dir: &Path) -> PathBuf {
    dir.join(".cryo").join(".daemon.lock")
}

/// Path to the advisory lock serializing chamber lifecycle mutations
/// (`start`, `stop`, `restart`, `cancel`, `clean`, `reset`).
pub fn lifecycle_lock_path(dir: &Path) -> PathBuf {
    dir.join(".cryo").join(".lifecycle.lock")
}

/// Acquire the per-chamber lifecycle serialization lock.
pub fn acquire_lifecycle_lock(dir: &Path) -> Result<crate::persistence::FileLock> {
    crate::persistence::FileLock::lock_exclusive(&lifecycle_lock_path(dir))
        .context("failed to acquire chamber lifecycle lock")
}

/// Returns `Ok(true)` iff another process currently holds `.cryo/.daemon.lock`.
/// Never creates a permanent lock — any probe handle is dropped immediately.
pub fn is_daemon_lock_held(dir: &Path) -> Result<bool> {
    let lock_path = daemon_lock_path(dir);
    if !lock_path.exists() {
        return Ok(false);
    }
    Ok(crate::persistence::FileLock::try_lock_exclusive(&lock_path)?.is_none())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopOutcome {
    /// A verified live daemon was signaled and confirmed stopped.
    ConfirmedStopped,
    /// No live daemon held the chamber lock or responded on IPC; PID was stale.
    ConfirmedStale,
}

/// Stop the chamber daemon when reachable and verify ownership before allowing
/// callers to clear or delete runtime state.
///
/// Distinguishes three cases:
/// 1. Confirmed live & responding on IPC: send SIGTERM/SIGKILL to the recorded
///    PID and verify `.cryo/.daemon.lock` is released.
/// 2. Confirmed stale (`.cryo/.daemon.lock` NOT held and IPC unresponsive):
///    do NOT signal the PID (it may have been recycled to an unrelated process)
///    and allow cleanup to proceed.
/// 3. Uncertain liveness (`.cryo/.daemon.lock` IS held by a live daemon, yet
///    IPC is unreachable or the lock remains held after termination): return an
///    error so callers refuse destructive cleanup.
pub fn stop_daemon_checked(dir: &Path, cryo_state: &CryoState) -> Result<StopOutcome> {
    let lock_held = is_daemon_lock_held(dir)?;
    let state_locked = state::is_locked(cryo_state);
    let responding = (state_locked || lock_held) && daemon_responding(dir);

    if responding {
        if let Some(pid) = cryo_state.pid {
            crate::process::terminate_pid(pid)?;
        }
        if lock_held {
            wait_for_daemon_lock_release(dir, std::time::Duration::from_secs(3))?;
        }
        return Ok(StopOutcome::ConfirmedStopped);
    }

    if lock_held {
        anyhow::bail!(
            "Refusing to discard chamber state: a live daemon (recorded PID {:?}) still holds {} \
             but is not responding on IPC. Inspect or terminate that process before retrying.",
            cryo_state.pid,
            daemon_lock_path(dir).display()
        );
    }

    Ok(StopOutcome::ConfirmedStale)
}

fn wait_for_daemon_lock_release(dir: &Path, timeout: std::time::Duration) -> Result<()> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if !is_daemon_lock_held(dir)? {
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            anyhow::bail!(
                "Daemon process still holds {} after termination attempt; refusing to clear state.",
                daemon_lock_path(dir).display()
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

pub fn prepare_start(dir: &Path, options: StartOptions) -> Result<PreparedStart> {
    require_valid_project(dir)?;

    if !dir.join("plan.md").exists() {
        anyhow::bail!("No plan.md found in the working directory. Create one or run `cryo init`.");
    }

    if is_daemon_lock_held(dir)? {
        let recorded_pid = state::load_state(&state::state_path(dir))?.and_then(|s| s.pid);
        anyhow::bail!(
            "A cryochamber daemon is already running (PID: {:?}). Use `cryo cancel` to stop it first.",
            recorded_pid
        );
    }

    if let Some(existing) = state::load_state(&state::state_path(dir))? {
        if state::is_locked(&existing) {
            anyhow::bail!(
                "A cryochamber session is already running (PID: {:?}). Use `cryo cancel` to stop it first.",
                existing.pid
            );
        }
    }

    let cfg = config::load_config(&config::config_path(dir))?.unwrap_or_default();
    let effective_agent = options
        .agent_override
        .as_deref()
        .unwrap_or(&cfg.agent)
        .to_string();

    let state = CryoState {
        session_number: 0,
        pid: None,
        agent_override: options.agent_override,
        max_session_duration_override: options.max_session_duration_override,
        instance_id: None,
        run_id: Some(state::new_run_id()),
        session_active: false,
        previous_session_crashed: false,
    };

    Ok(PreparedStart {
        effective_agent,
        state,
    })
}

pub fn validate_agent_command(agent_cmd: &str, extra_bin_dir: Option<&Path>) -> Result<()> {
    let program = crate::agent::agent_program(agent_cmd)?;
    let mut cmd = std::process::Command::new("which");
    cmd.arg(&program)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    if let Some(bin_dir) = extra_bin_dir {
        let path = std::env::var("PATH").unwrap_or_default();
        cmd.env("PATH", format!("{}:{}", bin_dir.display(), path));
    }
    match cmd.status() {
        Ok(s) if s.success() => Ok(()),
        _ => anyhow::bail!(
            "Agent command '{}' not found. Verify it is installed and on your PATH.",
            program
        ),
    }
}

pub fn launch_daemon(dir: &Path, exe: &Path) -> Result<DaemonLaunchMode> {
    if std::env::var("CRYO_NO_SERVICE").is_ok() {
        crate::process::spawn_daemon(dir, exe)?;
        Ok(DaemonLaunchMode::BackgroundProcess)
    } else {
        let log_path = crate::log::log_path(dir);
        crate::service::install("daemon", dir, exe, &["daemon"], &log_path, false)?;
        Ok(DaemonLaunchMode::Service)
    }
}

/// Stop the daemon for `dir`, leaving timer.json in place with runtime
/// overrides and session metadata preserved. This is intentionally different
/// from `cryo cancel`, which removes timer.json.
pub fn stop_chamber(dir: &Path) -> Result<()> {
    let _lifecycle_lock = acquire_lifecycle_lock(dir)?;
    stop_chamber_locked(dir)
}

pub(crate) fn stop_chamber_locked(dir: &Path) -> Result<()> {
    let _ = crate::service::uninstall("daemon", dir);
    if let Some(st) = state::load_state(&state::state_path(dir))? {
        // Distinguish confirmed termination, confirmed stale ownership, and
        // uncertain liveness. Refuses to clear timer.json if a live daemon
        // still owns `.cryo/.daemon.lock` while unreachable on IPC.
        let _ = stop_daemon_checked(dir, &st)?;
        // Re-load AFTER termination: a live daemon writes its own final state
        // (pid = None, session_active = false) during shutdown. Null only `pid`
        // from that fresh snapshot instead of clobbering it with the stale
        // pre-termination one, which would otherwise resurrect a stranded
        // `session_active` / `previous_session_crashed`.
        let latest = state::load_state(&state::state_path(dir))?.unwrap_or(st);
        let updated = CryoState {
            pid: None,
            ..latest
        };
        state::save_state(&state::state_path(dir), &updated)?;
    } else if is_daemon_lock_held(dir)? {
        anyhow::bail!(
            "Refusing to stop: a live daemon still holds {} with no timer.json.",
            daemon_lock_path(dir).display()
        );
    }
    Ok(())
}

/// Restart the daemon for `dir` using the provided cryo executable. Preserves
/// session number and CLI overrides by clearing only the PID lock before
/// relaunching.
pub fn restart_chamber(dir: &Path, exe: &Path) -> Result<DaemonLaunchMode> {
    let _lifecycle_lock = acquire_lifecycle_lock(dir)?;
    if std::env::var("CRYO_NO_SERVICE").is_err() {
        let before = state::load_state(&state::state_path(dir))?;
        if crate::service::restart("daemon", dir)? {
            wait_for_restarted_daemon(dir, before.as_ref())?;
            return Ok(DaemonLaunchMode::Service);
        }
    }

    stop_chamber_locked(dir)?;
    let launch_mode = launch_daemon(dir, exe)?;
    wait_for_live_daemon(dir)?;
    Ok(launch_mode)
}

fn wait_for_restarted_daemon(dir: &Path, before: Option<&CryoState>) -> Result<()> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        std::thread::sleep(std::time::Duration::from_millis(100));
        if let Some(st) = state::load_state(&state::state_path(dir))? {
            if restarted_state(before, &st) && state::is_locked(&st) && daemon_responding(dir) {
                return Ok(());
            }
        }
        if std::time::Instant::now() > deadline {
            anyhow::bail!("Daemon did not restart within 10 seconds. Check cryo.log for errors.");
        }
    }
}

fn restarted_state(before: Option<&CryoState>, after: &CryoState) -> bool {
    match before {
        Some(before) => before.pid != after.pid || before.instance_id != after.instance_id,
        None => true,
    }
}

fn new_archive_dir(dir: &Path) -> Result<PathBuf> {
    let ts = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S").to_string();
    let archive = dir.join("history").join(&ts);
    std::fs::create_dir_all(&archive)
        .with_context(|| format!("Failed to create {}", archive.display()))?;
    Ok(archive)
}

fn move_into_archive(dir: &Path, archive: &Path, name: &str) -> Result<()> {
    let src = dir.join(name);
    if !src.exists() {
        return Ok(());
    }
    let dst = archive.join(name);
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create {}", parent.display()))?;
    }
    std::fs::rename(&src, &dst)
        .with_context(|| format!("Failed to move {} to {}", src.display(), dst.display()))?;
    Ok(())
}

/// Move `cryo.log` and `cryo-agent.log` into `history/<timestamp>/` within the
/// chamber dir, returning the archive directory. Missing files are skipped.
pub fn archive_logs(dir: &Path) -> Result<PathBuf> {
    let archive = new_archive_dir(dir)?;
    for name in ["cryo.log", "cryo-agent.log"] {
        move_into_archive(dir, &archive, name)?;
    }
    Ok(archive)
}

/// Exclusive lock serializing chamber reset against post-call transcript and
/// summary publication so a reset can never split a transcript from its summary.
pub(crate) fn chamber_reset_lock(dir: &Path) -> Result<crate::persistence::FileLock> {
    crate::persistence::FileLock::lock_exclusive(&dir.join(".cryo").join(".reset.lock"))
        .context("failed to acquire chamber reset lock")
}

/// Opaque generation identifier rotated on every chamber reset.
pub fn chamber_generation(dir: &Path) -> String {
    std::fs::read_to_string(dir.join(".cryo").join("generation"))
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// Move resettable runtime state into `history/<timestamp>/`, returning the
/// archive directory. Sync configuration files such as `zulip-sync.json`
/// and `.cryo/zuliprc` stay in place.
pub fn archive_runtime(dir: &Path) -> Result<PathBuf> {
    let _reset_lock = chamber_reset_lock(dir)?;
    let archive = new_archive_dir(dir)?;
    for name in [
        "cryo.log",
        "cryo-agent.log",
        "todo.json",
        "NOTES.md",
        "messages",
        "calls",
        "timer.json",
    ] {
        move_into_archive(dir, &archive, name)?;
    }
    // Archive any pending reply-obligation journal alongside `messages/` so a
    // reset chamber never aborts on next startup looking for moved inbox files.
    let obligation = dir.join(".cryo").join("reply-obligation.json");
    if obligation.exists() {
        let dest = archive.join("reply-obligation.json");
        std::fs::rename(&obligation, &dest).with_context(|| {
            format!(
                "Failed to archive {} -> {}",
                obligation.display(),
                dest.display()
            )
        })?;
    }
    let next_gen = uuid::Uuid::new_v4().to_string();
    crate::persistence::write_durable(&dir.join(".cryo").join("generation"), next_gen)
        .context("Failed to persist next chamber generation")?;
    Ok(archive)
}

/// Reset the chamber: stop the daemon if needed, archive runtime state, and
/// recreate the message directories so any external sync daemon can keep
/// delivering into the live chamber directory.
pub fn reset_chamber(dir: &Path) -> Result<PathBuf> {
    let _lifecycle_lock = acquire_lifecycle_lock(dir)?;
    stop_chamber_locked(dir)?;
    let archive = archive_runtime(dir)?;
    MessageStore::new(dir.to_path_buf()).ensure_dirs()?;
    Ok(archive)
}

pub fn daemon_responding(dir: &Path) -> bool {
    daemon_client::daemon_responding(dir)
}

pub fn wait_for_live_daemon(dir: &Path) -> Result<()> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    wait_for_live_daemon_until(dir, deadline)
}

pub fn wait_for_live_daemon_until(dir: &Path, deadline: std::time::Instant) -> Result<()> {
    loop {
        std::thread::sleep(std::time::Duration::from_millis(100));
        if let Some(st) = state::load_state(&state::state_path(dir))? {
            if state::is_locked(&st) && daemon_responding(dir) {
                return Ok(());
            }
        }
        if std::time::Instant::now() > deadline {
            anyhow::bail!("Daemon did not start within 10 seconds. Check cryo.log for errors.");
        }
    }
}

#[cfg(test)]
#[path = "unit_tests/lifecycle.rs"]
mod tests;
