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
    let cfg_path = config::config_path(dir);
    let iso_path = dir.join(cas_isolation_dir_name("cryo.toml"));
    if !cfg_path.exists() && iso_path.symlink_metadata().is_ok() {
        let dir_pin = ChamberDirPin::capture(dir)?;
        let _ = recover_chamber_config_cas_locked(&dir_pin, None)?;
    }
    if !cfg_path.exists() {
        if iso_path.symlink_metadata().is_ok() {
            anyhow::bail!(
                "cryo.toml in {} has an unresolved interrupted CAS replacement at {}; \
                 do NOT run `cryo init` (recover or inspect {} first).",
                dir.display(),
                iso_path.display(),
                iso_path.join("item").display()
            );
        }
        anyhow::bail!(
            "No cryochamber project in this directory: no cryo.toml found. Run `cryo init` first."
        );
    }
    Ok(())
}

/// Verify that `dir_pin` still resolves to its original canonical pathname AND
/// that `lock` refers to `.cryo/<lock_file_name>` strictly inside `dir_pin`
/// (preventing a pathname-opened lock on a replacement chamber directory from
/// authorizing recovery on an already-moved `dir_pin`) (Round 85 P2-15).
pub(crate) fn verify_cryo_lock_matches_pin(
    dir_pin: &ChamberDirPin,
    lock: &crate::persistence::FileLock,
    lock_file_name: &str,
    context: &str,
) -> Result<bool> {
    if !dir_pin.verify_checked(context)? {
        return Ok(false);
    }
    #[cfg(unix)]
    {
        let Some(lock_id) = lock.file_id()? else {
            return Ok(false);
        };
        let Some(cryo_pin) = dir_pin.open_existing_child_dir_pin(".cryo")? else {
            return Ok(false);
        };
        let Some((_, live_id)) = cryo_pin.read_child_file_prefix_with_id(lock_file_name, 0)? else {
            return Ok(false);
        };
        if live_id != Some(lock_id) {
            return Ok(false);
        }
    }
    #[cfg(not(unix))]
    let _ = (lock, lock_file_name);
    Ok(true)
}

/// Recover an interrupted `cryo.toml` `ENOSYS` CAS fallback isolation directory
/// while serialized under `.cryo/.config.lock` (strictly ordered after
/// `reset_lock` when supplied) and revalidating that `.config.lock` belongs to
/// `dir_pin` so concurrent config writers, startup, and validation share one
/// lock domain without ever mutating a moved directory unlocked
/// (Round 81 P1-1, Round 85 P2-15).
pub(crate) fn recover_chamber_config_cas_locked(
    dir_pin: &ChamberDirPin,
    reset_lock: Option<&crate::persistence::FileLock>,
) -> Result<bool> {
    if !dir_pin.child_exists_nofollow(&cas_isolation_dir_name("cryo.toml"))? {
        return Ok(false);
    }
    let chamber = dir_pin.canonical_path();
    let cfg_lock_path = chamber.join(".cryo").join(".config.lock");
    let _cfg_lock = match reset_lock {
        Some(rl) => crate::persistence::FileLock::lock_exclusive_in_existing_dir_distinct_from(
            chamber,
            &cfg_lock_path,
            rl,
        )?,
        None => {
            crate::persistence::FileLock::lock_exclusive_in_existing_dir(chamber, &cfg_lock_path)?
        }
    };
    if !verify_cryo_lock_matches_pin(
        dir_pin,
        &_cfg_lock,
        ".config.lock",
        "under config lock before recovering cryo.toml isolation",
    )? {
        anyhow::bail!(
            "chamber directory {} changed while acquiring config lock; refusing to recover cryo.toml isolation",
            chamber.display()
        );
    }
    dir_pin.recover_interrupted_cas_in_pin("cryo.toml")
}

/// Coordinated outcome of loading `cryo.toml` strictly relative to a
/// [`ChamberDirPin`] while serialized with `.cryo/.config.lock` (Round 83 P2-8,
/// P2-9).
pub(crate) enum CoordinatedConfigRead {
    Loaded(Box<crate::config::CryoConfig>),
    ConfigError(String),
    ConfirmedAbsent,
    ContendedOrUncertain,
}

/// Read `cryo.toml` strictly relative to `dir_pin` while coordinated with
/// `.cryo/.config.lock` (blocking when `blocking == true` for daemon startup,
/// non-blocking without side effects on non-chamber dirs when
/// `blocking == false` for Hub discovery). Recovers uncontended crashed
/// `.cryo-cas-iso-cryo.toml/item`, loads and parses `cryo.toml` under the
/// lock, and distinguishes confirmed absence from live settings-writer
/// contention or transient I/O errors (Round 83 P2-8, P2-9).
#[cfg(test)]
type ConfigLockCheckHook = Box<dyn FnOnce(&Path)>;

#[cfg(test)]
thread_local! {
    /// One-shot test hook firing inside `load_chamber_config_coordinated` AFTER
    /// checking `.cryo/.config.lock` absence and BEFORE checking the CAS
    /// isolation directory so tests can deterministically reproduce the first
    /// settings writer race (Round 84 P2-9).
    pub(crate) static TEST_AFTER_CONFIG_LOCK_CHECK_HOOK: std::cell::RefCell<
        Option<ConfigLockCheckHook>,
    > = const { std::cell::RefCell::new(None) };
}

fn classify_pinned_config_error(err: &anyhow::Error) -> CoordinatedConfigRead {
    if err
        .chain()
        .any(|c| c.is::<crate::config::ConfigParseError>() || c.is::<ChildFileTooLargeError>())
    {
        CoordinatedConfigRead::ConfigError(err.to_string())
    } else {
        CoordinatedConfigRead::ContendedOrUncertain
    }
}

pub(crate) fn load_chamber_config_coordinated(
    dir_pin: &ChamberDirPin,
    blocking: bool,
) -> Result<CoordinatedConfigRead> {
    let chamber = dir_pin.canonical_path();
    let cfg_lock_path = chamber.join(".cryo").join(".config.lock");
    if blocking {
        let _cfg_lock = match crate::persistence::FileLock::lock_exclusive_in_existing_dir(
            chamber,
            &cfg_lock_path,
        ) {
            Ok(lock) => lock,
            Err(e) if is_confirmed_dir_absence_or_type_mismatch(&e) => {
                return Ok(CoordinatedConfigRead::ContendedOrUncertain);
            }
            Err(e) => return Err(e.into()),
        };
        if !verify_cryo_lock_matches_pin(
            dir_pin,
            &_cfg_lock,
            ".config.lock",
            "under blocking config lock before loading cryo.toml",
        )? {
            return Ok(CoordinatedConfigRead::ContendedOrUncertain);
        }
        let _ = dir_pin.recover_interrupted_cas_in_pin("cryo.toml")?;
        return match crate::config::load_config_in_pin(dir_pin)? {
            Some((cfg, ..)) => Ok(CoordinatedConfigRead::Loaded(Box::new(cfg))),
            None => Ok(CoordinatedConfigRead::ConfirmedAbsent),
        };
    }

    // Non-blocking discovery path: never create `.cryo/` in unrelated workspace
    // subdirectories, AND NEVER recover `.cryo-cas-iso-cryo.toml` without first
    // acquiring non-blocking `.cryo/.config.lock` and verifying that the lock
    // belongs to `dir_pin` (Round 84 P2-9, Round 85 P2-15).
    let lock_exists = match std::fs::symlink_metadata(&cfg_lock_path) {
        Ok(_) => true,
        Err(e) if is_confirmed_dir_absence_or_type_mismatch(&e) => false,
        Err(_) => return Ok(CoordinatedConfigRead::ContendedOrUncertain),
    };
    #[cfg(test)]
    if let Some(hook) = TEST_AFTER_CONFIG_LOCK_CHECK_HOOK.with(|cell| cell.borrow_mut().take()) {
        hook(chamber);
    }
    let iso_name = cas_isolation_dir_name("cryo.toml");
    let iso_exists = match dir_pin.child_exists_nofollow(&iso_name) {
        Ok(v) => v,
        Err(_) => return Ok(CoordinatedConfigRead::ContendedOrUncertain),
    };

    if lock_exists || iso_exists {
        let _cfg_lock = match crate::persistence::FileLock::try_lock_exclusive_in_existing_dir(
            chamber,
            &cfg_lock_path,
        ) {
            Ok(Some(lock)) => lock,
            Ok(None) | Err(_) => return Ok(CoordinatedConfigRead::ContendedOrUncertain),
        };
        if !matches!(
            verify_cryo_lock_matches_pin(
                dir_pin,
                &_cfg_lock,
                ".config.lock",
                "under non-blocking config lock during discovery",
            ),
            Ok(true)
        ) {
            return Ok(CoordinatedConfigRead::ContendedOrUncertain);
        }
        if (iso_exists || dir_pin.child_exists_nofollow(&iso_name).unwrap_or(true))
            && dir_pin.recover_interrupted_cas_in_pin("cryo.toml").is_err()
        {
            return Ok(CoordinatedConfigRead::ContendedOrUncertain);
        }
        return match crate::config::load_config_in_pin(dir_pin) {
            Ok(Some((cfg, ..))) => Ok(CoordinatedConfigRead::Loaded(Box::new(cfg))),
            Ok(None) => Ok(CoordinatedConfigRead::ConfirmedAbsent),
            Err(err) => {
                if dir_pin.child_exists_nofollow(&iso_name).unwrap_or(true) {
                    Ok(CoordinatedConfigRead::ContendedOrUncertain)
                } else {
                    Ok(classify_pinned_config_error(&err))
                }
            }
        };
    }

    match crate::config::load_config_in_pin(dir_pin) {
        Ok(Some((cfg, ..))) => Ok(CoordinatedConfigRead::Loaded(Box::new(cfg))),
        Ok(None) => {
            // Re-check whether a concurrent settings writer created
            // `.config.lock` or isolated `cryo.toml` during our unlocked read.
            let lock_now = match std::fs::symlink_metadata(&cfg_lock_path) {
                Ok(_) => true,
                Err(e) if is_confirmed_dir_absence_or_type_mismatch(&e) => false,
                Err(_) => true,
            };
            let iso_now = dir_pin.child_exists_nofollow(&iso_name).unwrap_or(true);
            if lock_now || iso_now {
                Ok(CoordinatedConfigRead::ContendedOrUncertain)
            } else {
                Ok(CoordinatedConfigRead::ConfirmedAbsent)
            }
        }
        Err(err) => {
            let lock_now = match std::fs::symlink_metadata(&cfg_lock_path) {
                Ok(_) => true,
                Err(e) if is_confirmed_dir_absence_or_type_mismatch(&e) => false,
                Err(_) => true,
            };
            let iso_now = dir_pin.child_exists_nofollow(&iso_name).unwrap_or(true);
            if lock_now || iso_now {
                Ok(CoordinatedConfigRead::ContendedOrUncertain)
            } else {
                Ok(classify_pinned_config_error(&err))
            }
        }
    }
}

/// Non-blocking, descriptor-anchored `cryo.toml` CAS-isolation recovery used
/// during cold Hub discovery outside `.registry.lock`. Returns `Ok(true)` if
/// an interrupted isolation directory was recovered under an acquired
/// `.cryo/.config.lock`, `Ok(false)` if no isolation directory existed or if
/// `.cryo/.config.lock` is actively held by a live settings writer (preserving
/// uncertainty for retry without ever mutating unlocked) (Round 82 P2-2,
/// Round 84 P2-9).
pub(crate) fn try_recover_chamber_config_cas_nonblocking(dir: &Path) -> Result<bool> {
    let dir_pin = ChamberDirPin::capture(dir)?;
    if !dir_pin.child_exists_nofollow(&cas_isolation_dir_name("cryo.toml"))? {
        return Ok(false);
    }
    let chamber = dir_pin.canonical_path();
    let cfg_lock_path = chamber.join(".cryo").join(".config.lock");
    match crate::persistence::FileLock::try_lock_exclusive_in_existing_dir(chamber, &cfg_lock_path)
    {
        Ok(Some(_cfg_lock)) => {
            if !verify_cryo_lock_matches_pin(
                &dir_pin,
                &_cfg_lock,
                ".config.lock",
                "under non-blocking config lock before recovering cryo.toml isolation",
            )? {
                return Ok(false);
            }
            dir_pin.recover_interrupted_cas_in_pin("cryo.toml")
        }
        Ok(None) => Ok(false),
        Err(e) if is_confirmed_dir_absence_or_type_mismatch(&e) => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// Create `cryo.toml` exclusively if missing while serialized under
/// `.cryo/.config.lock` so concurrent `cryo init` can never overwrite an
/// operator's configuration isolated by a live `ENOSYS` CAS settings writer
/// (Round 82 P1-1, Round 85 P2-15).
pub(crate) fn create_chamber_config_if_missing_locked(dir: &Path, content: &str) -> Result<bool> {
    let dir_pin = ChamberDirPin::capture(dir)?;
    let chamber = dir_pin.canonical_path();
    let cfg_lock_path = chamber.join(".cryo").join(".config.lock");
    let _cfg_lock =
        crate::persistence::FileLock::lock_exclusive_in_existing_dir(chamber, &cfg_lock_path)?;
    if !verify_cryo_lock_matches_pin(
        &dir_pin,
        &_cfg_lock,
        ".config.lock",
        "before scaffolding cryo.toml under config lock",
    )? {
        anyhow::bail!(
            "chamber directory {} changed while acquiring config lock; refusing to scaffold cryo.toml",
            chamber.display()
        );
    }
    crate::persistence::check_no_interrupted_cas_isolation(
        &chamber.join("cryo.toml"),
        "chamber file",
    )?;
    let published = dir_pin.publish_child_file_if_matches_with_sync(
        "cryo.toml",
        None,
        content.as_bytes(),
        0o644,
        &ChamberDirPin::sync_dir,
    )?;
    Ok(published.is_some())
}

/// Definitive `cryo.toml` presence verification performed while holding
/// `.cryo/.reset.lock`. Fast-paths when `cryo.toml` is already present; when
/// absent, coordinates with `.cryo/.config.lock` (bounded non-blocking poll to
/// avoid self-deadlock while letting live settings updates finish), verifies
/// lock-to-pin identity, and recovers any crashed isolation before declaring
/// the chamber deleted. Returns `Err` when `.config.lock` remains contended or
/// recovery fails so callers retry instead of discarding completed calls or
/// transcripts (Round 82 P2-3, Round 85 P2-15).
pub(crate) fn verify_chamber_config_present_under_reset_lock(
    dir_pin: &ChamberDirPin,
    reset_lock: &crate::persistence::FileLock,
) -> Result<bool> {
    if dir_pin.child_is_regular_file("cryo.toml")? {
        return Ok(true);
    }
    let chamber = dir_pin.canonical_path();
    let cfg_lock_path = chamber.join(".cryo").join(".config.lock");
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(250);
    let _cfg_lock = loop {
        match crate::persistence::FileLock::try_lock_exclusive_in_existing_dir_distinct_from(
            chamber,
            &cfg_lock_path,
            reset_lock,
        ) {
            Ok(Some(lock)) => break lock,
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    anyhow::bail!(
                        "cryo.toml in {} is locked by a concurrent config update",
                        chamber.display()
                    );
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(e) if is_confirmed_dir_absence_or_type_mismatch(&e) => {
                if !dir_pin.verify_checked("checking chamber presence after missing config lock")? {
                    return Ok(false);
                }
                if std::time::Instant::now() >= deadline {
                    anyhow::bail!(
                        "chamber config lock directory vanished in {}; retry config presence check",
                        chamber.display()
                    );
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(e) => return Err(e.into()),
        }
    };
    if !verify_cryo_lock_matches_pin(
        dir_pin,
        &_cfg_lock,
        ".config.lock",
        "under config lock before verifying cryo.toml presence",
    )? {
        return Ok(false);
    }
    let _ = dir_pin.recover_interrupted_cas_in_pin("cryo.toml")?;
    dir_pin.child_is_regular_file("cryo.toml")
}

/// Result of attempting guarded `timer.json` CAS-isolation recovery under
/// non-blocking `.cryo/.daemon.lock` (Round 82 P2-1).
#[doc(hidden)]
pub enum TimerCasRecoveryOutcome {
    Clean,
    DaemonLockHeld,
}

/// Shared guarded `timer.json` CAS-isolation recovery used before reading
/// daemon state across `prepare_start`, `stop_chamber*`, `reset_chamber*`,
/// `delete_chamber`, `cryo cancel`, and `cryo clean` (Round 82 P2-1,
/// Round 85 P2-15).
#[doc(hidden)]
pub fn recover_timer_cas_if_daemon_stopped_in_pin(
    dir_pin: &ChamberDirPin,
) -> Result<TimerCasRecoveryOutcome> {
    if !dir_pin.child_exists_nofollow(&cas_isolation_dir_name("timer.json"))? {
        return Ok(TimerCasRecoveryOutcome::Clean);
    }
    let chamber = dir_pin.canonical_path();
    match crate::persistence::FileLock::try_lock_exclusive_in_existing_dir(
        chamber,
        &daemon_lock_path(chamber),
    ) {
        Ok(Some(_daemon_lock)) => {
            if !verify_cryo_lock_matches_pin(
                dir_pin,
                &_daemon_lock,
                ".daemon.lock",
                "under daemon lock before recovering timer.json isolation",
            )? {
                anyhow::bail!(
                    "chamber directory {} changed while acquiring daemon lock; refusing to recover timer.json isolation",
                    chamber.display()
                );
            }
            let _ = dir_pin.recover_interrupted_cas_in_pin("timer.json")?;
            Ok(TimerCasRecoveryOutcome::Clean)
        }
        Ok(None) => Ok(TimerCasRecoveryOutcome::DaemonLockHeld),
        Err(e) if is_confirmed_dir_absence_or_type_mismatch(&e) => {
            anyhow::bail!(
                "chamber directory {} disappeared before acquiring daemon lock; refusing to recover timer.json isolation",
                chamber.display()
            );
        }
        Err(e) => Err(e.into()),
    }
}

pub fn require_live_daemon(dir: &Path) -> Result<CryoState> {
    require_live_daemon_with_pin(dir).map(|(_, st)| st)
}

/// Pin the chamber directory BEFORE any project/state reads or IPC probing,
/// confirm a live daemon responds for that pinned chamber, and return BOTH the
/// verified [`ChamberDirPin`] and live [`CryoState`] so callers such as
/// `cryo restart` retain the exact pre-IPC directory identity across restart
/// (Round 62 P3-2, Round 63 P2-1).
pub fn require_live_daemon_with_pin(dir: &Path) -> Result<(ChamberDirPin, CryoState)> {
    let dir_pin = ChamberDirPin::capture(dir)?;
    let canonical = dir_pin.canonical_path();
    require_valid_project(canonical)?;
    let cryo_state = state::load_state(&state::state_path(canonical))?
        .context("No daemon state found. Run `cryo start` first.")?;
    dir_pin.verify("before checking live daemon")?;
    // Use the deadline- and cancellation-aware IPC probe so a wedged socket
    // cannot hang `cryo restart` before socket timeouts apply (Round 62 P3-2).
    let deadline = std::time::Instant::now() + crate::socket::PROBE_CLIENT_IO_TIMEOUT;
    match daemon_client::daemon_responding_until(
        canonical,
        deadline,
        crate::process::is_mutation_cancelled,
    ) {
        daemon_client::ProbeOutcome::Ready if state::is_locked(&cryo_state) => {
            dir_pin.verify("after checking live daemon")?;
            Ok((dir_pin, cryo_state))
        }
        daemon_client::ProbeOutcome::Cancelled => anyhow::bail!(
            "Interrupted by {} while checking live daemon",
            crate::process::mutation_cancel_signal_name()
        ),
        _ => anyhow::bail!(
            "No live daemon in this directory (stale state from a previous run). \
             Run `cryo start` to start a new one, or `cryo cancel` to clean up stale state."
        ),
    }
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

/// Acquire the per-chamber lifecycle serialization lock without ever
/// recreating a deleted chamber directory (Round 68 P2-13).
pub fn acquire_lifecycle_lock(dir: &Path) -> Result<crate::persistence::FileLock> {
    crate::persistence::FileLock::lock_exclusive_in_existing_dir(dir, &lifecycle_lock_path(dir))
        .context("failed to acquire chamber lifecycle lock")
}

/// Returns `Ok(true)` iff another process currently holds `.cryo/.daemon.lock`.
/// Never creates a permanent lock or recreates a missing chamber directory
/// (Round 68 P2-13).
pub fn is_daemon_lock_held(dir: &Path) -> Result<bool> {
    let lock_path = daemon_lock_path(dir);
    if !lock_path.exists() {
        return Ok(false);
    }
    match crate::persistence::FileLock::try_lock_exclusive_in_existing_dir(dir, &lock_path) {
        Ok(None) => Ok(true),
        Ok(Some(_)) => Ok(false),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopOutcome {
    /// A verified live daemon was signaled and confirmed stopped.
    ConfirmedStopped,
    /// No live daemon held the chamber lock or responded on IPC; PID was stale.
    ConfirmedStale,
}

/// Exclusive `.cryo/.daemon.lock` guard returned once a daemon is confirmed
/// stopped or stale, preventing a concurrently launched replacement daemon from
/// starting or having its `timer.json` discarded while callers finish state
/// cleanup (Round 58 P2-1).
pub struct StoppedDaemonLock {
    pub outcome: StopOutcome,
    daemon_lock: crate::persistence::FileLock,
}

impl StoppedDaemonLock {
    pub(crate) fn into_lock(self) -> crate::persistence::FileLock {
        self.daemon_lock
    }
}

/// Stop the chamber daemon when reachable and verify ownership before allowing
/// callers to clear or delete runtime state.
///
/// Distinguishes three cases:
/// 1. Confirmed live & responding on IPC: send SIGTERM/SIGKILL to the recorded
///    PID and verify `.cryo/.daemon.lock` is released.
/// 2. Confirmed stale (`.cryo/.daemon.lock` NOT held and IPC unresponsive):
///    do NOT signal the PID (it may have been recycled to an unrelated process),
///    reacquire exclusive `.cryo/.daemon.lock`, verify `timer.json` still
///    matches, and allow cleanup to proceed.
/// 3. Uncertain liveness (`.cryo/.daemon.lock` IS held by a live daemon, yet
///    IPC is unreachable or the lock remains held / reacquired by a replacement
///    daemon): return an error so callers refuse destructive cleanup.
pub fn stop_daemon_checked(dir: &Path, cryo_state: &CryoState) -> Result<StopOutcome> {
    Ok(stop_daemon_checked_locked_with_preflight(dir, cryo_state, None)?.outcome)
}

/// Like [`stop_daemon_checked`], but returns an exclusive [`StoppedDaemonLock`]
/// held across destructive state cleanup so a concurrent replacement daemon
/// cannot start or lose its `timer.json` (Round 58 P2-1).
pub fn stop_daemon_checked_locked(dir: &Path, cryo_state: &CryoState) -> Result<StoppedDaemonLock> {
    stop_daemon_checked_locked_with_preflight(dir, cryo_state, None)
}

pub fn stop_daemon_checked_locked_with_preflight(
    dir: &Path,
    cryo_state: &CryoState,
    before_terminate: Option<&dyn Fn() -> Result<()>>,
) -> Result<StoppedDaemonLock> {
    if crate::process::is_mutation_cancelled() {
        anyhow::bail!(
            "Interrupted by {} before stopping daemon",
            crate::process::mutation_cancel_signal_name()
        );
    }
    let lock_held = is_daemon_lock_held(dir)?;
    let state_locked = state::is_locked(cryo_state);
    // Bind the cancellation-aware IPC probe directly to `cryo_state.instance_id`
    // (never reloading a newer `timer.json` from disk) so a concurrently started
    // replacement daemon cannot satisfy the probe while an older/recycled PID
    // gets signaled (Round 56 P2-3, Round 57 P2-7).
    let responding = if state_locked || lock_held {
        let probe_deadline = std::time::Instant::now() + crate::socket::PROBE_CLIENT_IO_TIMEOUT;
        match daemon_client::daemon_responding_for_instance_until(
            dir,
            cryo_state.instance_id.as_deref(),
            probe_deadline,
            crate::process::is_mutation_cancelled,
        ) {
            daemon_client::ProbeOutcome::Ready => true,
            daemon_client::ProbeOutcome::Cancelled => {
                anyhow::bail!(
                    "Interrupted by {} while probing daemon before shutdown",
                    crate::process::mutation_cancel_signal_name()
                );
            }
            daemon_client::ProbeOutcome::NotReady | daemon_client::ProbeOutcome::TimedOut => false,
        }
    } else {
        false
    };

    if crate::process::is_mutation_cancelled() {
        anyhow::bail!(
            "Interrupted by {} before signaling daemon",
            crate::process::mutation_cancel_signal_name()
        );
    }

    if responding {
        if let Some(preflight) = before_terminate {
            preflight()?;
        }
        // Re-verify `timer.json` PID and instance_id immediately before
        // signaling `pid` so concurrent replacement cannot trick shutdown into
        // signaling a stale or recycled PID (Round 57 P2-7).
        let current_state = state::load_state(&state::state_path(dir))?.ok_or_else(|| {
            anyhow::anyhow!(
                "Refusing to signal daemon PID {:?}: {} disappeared before termination",
                cryo_state.pid,
                state::state_path(dir).display()
            )
        })?;
        if current_state.pid != cryo_state.pid
            || current_state.instance_id != cryo_state.instance_id
        {
            anyhow::bail!(
                "Refusing to signal daemon PID {:?} (instance {:?}): {} changed concurrently \
                 to PID {:?} (instance {:?}) before termination",
                cryo_state.pid,
                cryo_state.instance_id,
                state::state_path(dir).display(),
                current_state.pid,
                current_state.instance_id
            );
        }
        if lock_held && !is_daemon_lock_held(dir)? {
            anyhow::bail!(
                "Refusing to signal daemon PID {:?}: {} was released before termination",
                cryo_state.pid,
                daemon_lock_path(dir).display()
            );
        }
        if crate::process::is_mutation_cancelled() {
            anyhow::bail!(
                "Interrupted by {} before signaling daemon",
                crate::process::mutation_cancel_signal_name()
            );
        }
        if let Some(pid) = cryo_state.pid {
            crate::process::terminate_pid_checked(pid, true)?;
        }
        if lock_held {
            wait_for_daemon_lock_release(dir, std::time::Duration::from_secs(3))?;
        }
        // Acquire exclusive `.daemon.lock` without recreating a deleted
        // chamber root and re-verify `timer.json` identity BEFORE returning so
        // a replacement daemon that raced in after termination cannot have its
        // state cleared or deleted (Round 58 P2-1, Round 68 P2-13).
        let daemon_lock = crate::persistence::FileLock::try_lock_exclusive_in_existing_dir(
            dir,
            &daemon_lock_path(dir),
        )?
        .ok_or_else(|| {
            anyhow::anyhow!(
                "Refusing to clear chamber state: another daemon acquired {} after termination",
                daemon_lock_path(dir).display()
            )
        })?;
        if let Some(current_state) = state::load_state(&state::state_path(dir))? {
            let matches_stopped_daemon = (current_state.pid == cryo_state.pid
                && current_state.instance_id == cryo_state.instance_id)
                || (current_state.pid.is_none()
                    && (current_state.instance_id.is_none()
                        || current_state.instance_id == cryo_state.instance_id));
            if !matches_stopped_daemon {
                anyhow::bail!(
                    "Refusing to clear chamber state: {} changed concurrently to PID {:?} (instance {:?}) after termination",
                    state::state_path(dir).display(),
                    current_state.pid,
                    current_state.instance_id
                );
            }
        }
        return Ok(StoppedDaemonLock {
            outcome: StopOutcome::ConfirmedStopped,
            daemon_lock,
        });
    }

    if lock_held {
        anyhow::bail!(
            "Refusing to discard chamber state: a live daemon (recorded PID {:?}) still holds {} \
             but is not responding on IPC. Inspect or terminate that process before retrying.",
            cryo_state.pid,
            daemon_lock_path(dir).display()
        );
    }

    // Even when `.daemon.lock` was initially free, a replacement daemon can
    // acquire it during the IPC probe (causing an instance mismatch -> NotReady).
    // Acquire exclusive ownership of `.daemon.lock` without recreating a
    // deleted chamber root and verify `timer.json` identity BEFORE returning
    // `ConfirmedStale` (Round 58 P2-1, Round 68 P2-13).
    let daemon_lock = crate::persistence::FileLock::try_lock_exclusive_in_existing_dir(
        dir,
        &daemon_lock_path(dir),
    )?
    .ok_or_else(|| {
        anyhow::anyhow!(
            "Refusing to discard chamber state: a live daemon acquired {} concurrently \
                 while verifying stale state; retry after inspecting the running daemon",
            daemon_lock_path(dir).display()
        )
    })?;
    if let Some(current_state) = state::load_state(&state::state_path(dir))? {
        if current_state.pid != cryo_state.pid
            || current_state.instance_id != cryo_state.instance_id
        {
            anyhow::bail!(
                "Refusing to discard chamber state: {} changed concurrently to PID {:?} \
                 (instance {:?}) while verifying stale state",
                state::state_path(dir).display(),
                current_state.pid,
                current_state.instance_id
            );
        }
    }

    Ok(StoppedDaemonLock {
        outcome: StopOutcome::ConfirmedStale,
        daemon_lock,
    })
}

fn wait_for_daemon_lock_release(dir: &Path, timeout: std::time::Duration) -> Result<()> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if crate::process::is_mutation_cancelled() {
            anyhow::bail!(
                "Interrupted by {} while waiting for daemon to release {}",
                crate::process::mutation_cancel_signal_name(),
                daemon_lock_path(dir).display()
            );
        }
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

/// Validate XDG and OS-service environment variables BEFORE saving replacement
/// `timer.json` or launching/restarting a chamber daemon so an invalid
/// environment (e.g. relative `XDG_STATE_HOME` or non-UTF-8 `PATH`/`XDG_*`)
/// never wipes prior chamber state or launches an undiscoverable daemon
/// (Round 48 P2-2).
pub fn validate_launch_env() -> Result<()> {
    crate::hub::paths::validate_xdg_env()?;
    if std::env::var("CRYO_NO_SERVICE").is_err() {
        crate::service::preflight_service_env()?;
    }
    Ok(())
}

fn require_regular_plan_file(dir: &Path) -> Result<()> {
    let plan_path = dir.join("plan.md");
    match std::fs::metadata(&plan_path) {
        Ok(meta) if meta.is_file() => Ok(()),
        Ok(_) => anyhow::bail!(
            "plan.md in {} is not a regular file. Replace it with a regular file or run `cryo init`.",
            dir.display()
        ),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            anyhow::bail!(
                "No plan.md found in the working directory. Create one or run `cryo init`."
            )
        }
        Err(err) => Err(err)
            .with_context(|| format!("Failed to inspect plan file {}", plan_path.display())),
    }
}

pub fn prepare_start(dir: &Path, options: StartOptions) -> Result<PreparedStart> {
    prepare_start_checked(dir, options, None)
}

/// Generation-verified variant of [`prepare_start`] that re-checks
/// `expected_generation` AFTER completing any interrupted reset transaction so
/// a queued start for generation G0 never launches a newly rotated G1 chamber
/// (Round 84 P2-10).
pub fn prepare_start_checked(
    dir: &Path,
    options: StartOptions,
    expected_generation: Option<&str>,
) -> Result<PreparedStart> {
    validate_launch_env()?;
    require_valid_project(dir)?;
    let _ = complete_interrupted_reset_if_any(dir)?;
    if let Some(exp_gen) = expected_generation {
        let live_gen = chamber_generation_checked(dir)?;
        if live_gen != exp_gen {
            anyhow::bail!(
                "Chamber generation changed during reset recovery; refusing stale start of {}",
                dir.display()
            );
        }
    }
    // Recover any interrupted `timer.json` CAS fallback under `.daemon.lock`
    // BEFORE reading `timer.json` so `prepare_start` never fails before
    // reaching `save_state_and_launch_daemon_with_pin` (Round 81 P1-1, Round 82 P2-1).
    let start_pin = ChamberDirPin::capture(dir)?;
    if matches!(
        recover_timer_cas_if_daemon_stopped_in_pin(&start_pin)?,
        TimerCasRecoveryOutcome::DaemonLockHeld
    ) {
        anyhow::bail!(
            "A cryochamber daemon is already running. Use `cryo cancel` to stop it first."
        );
    }
    require_regular_plan_file(dir)?;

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

    let cfg = config::load_config(&config::config_path(dir))?.ok_or_else(|| {
        anyhow::anyhow!(
            "No usable project configuration found in {} (cryo.toml is missing). Run `cryo init` first.",
            config::config_path(dir).display()
        )
    })?;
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

/// Result of resolving an agent command's executable using Cryochamber's
/// session search order (`extra_bin_dir` prepended before `PATH`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedExecutable {
    /// Matched executable path on disk.
    pub path: PathBuf,
    /// True when the winning match is working-directory dependent: either the
    /// command path itself is relative, the winning search entry is relative or
    /// empty, OR a relative/empty search entry appeared earlier in the search
    /// order before the winning absolute candidate (so another chamber's working
    /// directory could shadow it) (Round 22 P2-3, Round 23 P2-5).
    pub cwd_dependent: bool,
}

pub fn is_executable_regular_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
            return false;
        };
        // Check actual user execute permission rather than any `0o111` mode bit
        // (Round 22 P2-3).
        unsafe { libc::access(c_path.as_ptr(), libc::X_OK) == 0 }
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn resolve_path_relative_to(base_dir: Option<&Path>, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else if let Some(base) = base_dir {
        base.join(path)
    } else {
        path.to_path_buf()
    }
}

/// Resolve an agent command's executable using the exact search precedence a
/// spawned chamber session receives (`extra_bin_dir` first, then `path_env`)
/// (Round 22 P2-3, Round 23 P2-5).
pub fn resolve_agent_executable_in_path(
    agent_cmd: &str,
    extra_bin_dir: Option<&Path>,
    path_env: Option<&std::ffi::OsStr>,
) -> Result<ResolvedExecutable> {
    resolve_agent_executable_in_dir(None, agent_cmd, extra_bin_dir, path_env)
}

/// Like [`resolve_agent_executable_in_path`], resolving relative runner paths
/// and relative/empty search entries against `base_dir` (the chamber working
/// directory where agent sessions actually execute) when provided (Round 60 P3-3).
pub fn resolve_agent_executable_in_dir(
    base_dir: Option<&Path>,
    agent_cmd: &str,
    extra_bin_dir: Option<&Path>,
    path_env: Option<&std::ffi::OsStr>,
) -> Result<ResolvedExecutable> {
    let program = crate::agent::agent_program(agent_cmd)?;
    let has_sep = program.contains('/') || program.contains(std::path::MAIN_SEPARATOR);
    if has_sep {
        let p = Path::new(&program);
        let candidate = resolve_path_relative_to(base_dir, p);
        if is_executable_regular_file(&candidate) {
            return Ok(ResolvedExecutable {
                path: candidate,
                cwd_dependent: !p.is_absolute(),
            });
        }
        anyhow::bail!(
            "Agent command '{}' not found. Verify it is installed and executable.",
            program
        );
    }

    let mut saw_relative_entry = false;

    if let Some(bin_dir) = extra_bin_dir {
        let is_rel = bin_dir.as_os_str().is_empty() || !bin_dir.is_absolute();
        if is_rel {
            saw_relative_entry = true;
        }
        let candidate = if bin_dir.as_os_str().is_empty() {
            base_dir.unwrap_or_else(|| Path::new(".")).join(&program)
        } else {
            resolve_path_relative_to(base_dir, bin_dir).join(&program)
        };
        if is_executable_regular_file(&candidate) {
            return Ok(ResolvedExecutable {
                path: candidate,
                cwd_dependent: saw_relative_entry,
            });
        }
    }

    // Treat empty `PATH=""` identically to unset `PATH` (do NOT implicitly search
    // cwd `.`, matching `spawn_agent_with_dir`'s `PATH` construction) (Round 45 P3-6).
    if let Some(raw_path) = path_env.filter(|p| !p.is_empty()) {
        for dir in std::env::split_paths(raw_path) {
            let is_rel = dir.as_os_str().is_empty() || !dir.is_absolute();
            if is_rel {
                saw_relative_entry = true;
            }
            let candidate = if dir.as_os_str().is_empty() {
                base_dir.unwrap_or_else(|| Path::new(".")).join(&program)
            } else {
                resolve_path_relative_to(base_dir, &dir).join(&program)
            };
            if is_executable_regular_file(&candidate) {
                return Ok(ResolvedExecutable {
                    path: candidate,
                    cwd_dependent: saw_relative_entry,
                });
            }
        }
    }

    anyhow::bail!(
        "Agent command '{}' not found. Verify it is installed and on your PATH.",
        program
    )
}

pub fn validate_agent_command(agent_cmd: &str, extra_bin_dir: Option<&Path>) -> Result<()> {
    let path_env = std::env::var_os("PATH");
    resolve_agent_executable_in_path(agent_cmd, extra_bin_dir, path_env.as_deref()).map(|_| ())
}

pub fn validate_agent_command_in_dir(
    dir: &Path,
    agent_cmd: &str,
    extra_bin_dir: Option<&Path>,
) -> Result<()> {
    let path_env = std::env::var_os("PATH");
    resolve_agent_executable_in_dir(Some(dir), agent_cmd, extra_bin_dir, path_env.as_deref())
        .map(|_| ())
}

pub fn launch_daemon(dir: &Path, exe: &Path) -> Result<DaemonLaunchMode> {
    launch_daemon_with_preflight(dir, exe, None)
}

fn launch_daemon_with_preflight(
    dir: &Path,
    exe: &Path,
    before_activation: Option<&dyn Fn() -> Result<()>>,
) -> Result<DaemonLaunchMode> {
    validate_launch_env()?;
    if std::env::var("CRYO_NO_SERVICE").is_ok() {
        if let Some(preflight) = before_activation {
            preflight()?;
        }
        crate::process::spawn_daemon(dir, exe)?;
        Ok(DaemonLaunchMode::BackgroundProcess)
    } else {
        let log_path = crate::log::log_path(dir);
        crate::service::install_with_preflight(
            "daemon",
            dir,
            exe,
            &["daemon"],
            &log_path,
            false,
            before_activation,
        )?;
        Ok(DaemonLaunchMode::Service)
    }
}

/// Preflight OS-service capability, publish `timer.json` under `.daemon.lock`,
/// release `.daemon.lock`, and launch the chamber daemon (under the caller's
/// lifecycle lock). Rejects missing/incompatible service tooling BEFORE
/// touching `timer.json`, and on a confirmed clean installation or pre-spawn
/// error re-acquires `.daemon.lock` and verifies exact published identity &
/// bytes before restoring or removing `timer.json` so a concurrently started
/// `cryo daemon` can never have its live state overwritten (Round 49 P2-2,
/// Round 50 P2-6).
pub fn save_state_and_launch_daemon(
    dir: &Path,
    exe: &Path,
    new_state: &CryoState,
) -> Result<DaemonLaunchMode> {
    let dir_pin = ChamberDirPin::capture(dir)?;
    save_state_and_launch_daemon_with_pin(&dir_pin, exe, new_state)
}

/// Like [`save_state_and_launch_daemon`], bound to a [`ChamberDirPin`] captured
/// BEFORE acquiring `.lifecycle.lock` so a directory replacement during lock
/// contention or service preflight/enablement can never mutate or activate the
/// replacement chamber (Round 62 P2-1).
pub fn save_state_and_launch_daemon_with_pin(
    dir_pin: &ChamberDirPin,
    exe: &Path,
    new_state: &CryoState,
) -> Result<DaemonLaunchMode> {
    save_state_and_launch_daemon_with_pin_checked(dir_pin, exe, new_state, None)
}

/// Generation-checked variant of [`save_state_and_launch_daemon_with_pin`] that
/// revalidates `expected_generation` AFTER completing any interrupted reset
/// under `.daemon.lock`, immediately before publishing `timer.json`, and
/// immediately before daemon activation (Round 84 P2-10).
pub fn save_state_and_launch_daemon_with_pin_checked(
    dir_pin: &ChamberDirPin,
    exe: &Path,
    new_state: &CryoState,
    expected_generation: Option<&str>,
) -> Result<DaemonLaunchMode> {
    let dir = dir_pin.canonical_path();
    validate_launch_env()?;
    dir_pin.verify("before daemon launch preflight")?;
    let direct_spawn = std::env::var("CRYO_NO_SERVICE").is_ok();
    if !direct_spawn {
        crate::service::preflight_install("daemon", dir)?;
        if crate::process::is_mutation_cancelled() {
            anyhow::bail!(
                "cryo start cancelled by {}",
                crate::process::mutation_cancel_signal_name()
            );
        }
        dir_pin.verify("after daemon service preflight")?;
    }

    let timer_path = state::state_path(dir);
    let lock_path = daemon_lock_path(dir);
    let verify_generation = |stage: &str| -> Result<()> {
        if let Some(exp_gen) = expected_generation {
            let live_gen = chamber_generation_checked(dir)?;
            if live_gen != exp_gen {
                anyhow::bail!(
                    "Chamber generation changed ({stage}); refusing stale start of {}",
                    dir.display()
                );
            }
        }
        Ok(())
    };
    let validate_start_inputs = || -> Result<()> {
        if crate::process::is_mutation_cancelled() {
            anyhow::bail!(
                "cryo start cancelled by {}",
                crate::process::mutation_cancel_signal_name()
            );
        }
        dir_pin.verify("before validating chamber start inputs")?;
        verify_generation("before validating chamber start inputs")?;
        require_valid_project(dir)?;
        require_regular_plan_file(dir)?;
        let cfg = config::load_config(&config::config_path(dir))?.ok_or_else(|| {
            anyhow::anyhow!(
                "No usable project configuration found in {} (cryo.toml is missing). Run `cryo init` first.",
                config::config_path(dir).display()
            )
        })?;
        let effective_agent = new_state.agent_override.as_deref().unwrap_or(&cfg.agent);
        let resolved_exe = std::fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
        validate_agent_command_in_dir(dir, effective_agent, resolved_exe.parent())?;
        Ok(())
    };

    const TIMER_LIMIT: u64 = crate::persistence::MAX_CONFIG_FILE_BYTES;
    let read_timer = || dir_pin.read_child_file_with_id_and_mode_bounded("timer.json", TIMER_LIMIT);
    let restore_timer = |previous: Option<&PinnedFileRead>, id, bytes: &[u8]| {
        dir_pin.verify("before restoring timer.json")?;
        #[cfg(test)]
        if let Some(hook) = TEST_BEFORE_START_TIMER_ROLLBACK.with(|cell| cell.borrow_mut().take()) {
            hook(dir);
        }
        dir_pin.rollback_child_file_if_matches(
            "timer.json",
            id,
            bytes,
            previous.map(|(bytes, _, _)| bytes.as_slice()),
            previous.map_or(0o644, |(_, _, mode)| *mode),
        )
    };
    let (previous_timer, published_id, published_bytes) = {
        let _daemon_lock = match crate::persistence::FileLock::try_lock_exclusive_in_existing_dir(
            dir, &lock_path,
        )? {
            Some(lock) => lock,
            None => {
                let recorded_pid = load_state_from_pinned_dir(dir_pin)?.and_then(|s| s.pid);
                anyhow::bail!(
                    "A cryochamber daemon is already running (PID: {:?}). Use `cryo cancel` to stop it first.",
                    recorded_pid
                );
            }
        };
        // Complete any interrupted reset transaction BEFORE inspecting or
        // publishing startup `timer.json` (Round 80 P1-2) and recover any
        // interrupted CAS fallback isolation directory under the lock
        // (Round 80 P2-4).
        let _ = complete_interrupted_reset_holding_daemon_lock(dir_pin)?;
        let _ = dir_pin.recover_interrupted_cas_in_pin("timer.json")?;
        let _ = recover_chamber_config_cas_locked(dir_pin, None)?;
        validate_start_inputs()?;
        #[cfg(test)]
        if let Some(hook) = TEST_BEFORE_START_TIMER_SNAPSHOT.with(|cell| cell.borrow_mut().take()) {
            hook(dir);
        }
        dir_pin.verify("before taking startup timer snapshot")?;
        let previous = read_timer()?;
        if let Some(existing) =
            parse_pinned_timer(previous.as_ref().map(|(bytes, _, _)| bytes.as_slice()))?
        {
            if state::is_locked(&existing) {
                anyhow::bail!(
                    "A cryochamber session is already running (PID: {:?}). Use `cryo cancel` to stop it first.",
                    existing.pid
                );
            }
        }
        let published_bytes = serde_json::to_vec_pretty(new_state)?;
        if published_bytes.len() as u64 > TIMER_LIMIT {
            anyhow::bail!("timer.json exceeds the {TIMER_LIMIT}-byte safety limit");
        }
        dir_pin.verify("before publishing startup timer")?;
        verify_generation("before publishing startup timer")?;
        let expected_before = previous
            .as_ref()
            .map(|(bytes, id, _)| (*id, bytes.as_slice()));
        let published_id = match dir_pin.publish_child_file_if_matches_with_sync(
            "timer.json",
            expected_before,
            &published_bytes,
            previous.as_ref().map_or(0o644, |(_, _, mode)| *mode),
            &ChamberDirPin::sync_dir,
        ) {
            Ok(Some(id)) => id,
            Ok(None) => anyhow::bail!("timer.json changed before startup publication"),
            Err(err) => {
                if let Some(published) = err.downcast_ref::<PostRenameSyncError>() {
                    if let Err(restore_err) =
                        restore_timer(previous.as_ref(), published.published_id, &published_bytes)
                    {
                        return Err(err
                            .context("failed to sync startup timer directory")
                            .context(format!(
                                "timer.json publication rollback failed: {restore_err:#}"
                            )));
                    }
                    return Err(err.context("failed to sync startup timer directory"));
                }
                return Err(err);
            }
        };
        (previous, published_id, published_bytes)
    };

    let validate_before_activation = || -> Result<()> {
        validate_start_inputs()?;
        // Confirm our exact published `timer.json` identity and bytes are still
        // intact immediately before activation so deleting or replacing
        // `timer.json` during blocking service-manager steps can never launch a
        // daemon on stale or foreign state (Round 61 P2-5).
        dir_pin.verify("before reading startup timer for activation")?;
        match read_timer()? {
            Some((ref cur_bytes, cur_id, _))
                if cur_id == published_id && cur_bytes.as_slice() == published_bytes.as_slice() =>
            {
                dir_pin.verify("after reading startup timer for activation")?;
                verify_generation("immediately before daemon activation")
            }
            Some(_) => anyhow::bail!(
                "timer.json at {} changed or was replaced before daemon activation; refusing to activate",
                timer_path.display()
            ),
            None => anyhow::bail!(
                "timer.json at {} disappeared before daemon activation; refusing to activate",
                timer_path.display()
            ),
        }
    };

    match launch_daemon_with_preflight(dir, exe, Some(&validate_before_activation)) {
        Ok(mode) => Ok(mode),
        Err(err) => {
            let _suppress = crate::process::enter_rollback_cancel_suppress();
            if direct_spawn || crate::service::is_clean_install_error(&err) {
                // Verify the originally pinned chamber directory is still
                // intact AND acquire `.daemon.lock` without ever recreating a
                // deleted chamber root (Round 63 P2-2).
                if let Err(pin_err) =
                    dir_pin.verify("before rolling back timer.json after launch failure")
                {
                    return Err(err.context(format!(
                        "skipped {} rollback because chamber directory changed or disappeared: {pin_err:#}",
                        timer_path.display()
                    )));
                }
                let rollback_lock =
                    match crate::persistence::FileLock::try_lock_exclusive_in_existing_dir(
                        dir, &lock_path,
                    ) {
                        Ok(Some(lock)) => lock,
                        Ok(None) => {
                            return Err(err.context(format!(
                                "preserved {} because a live daemon acquired {} before rollback",
                                timer_path.display(),
                                lock_path.display()
                            )));
                        }
                        Err(lock_err) if lock_err.kind() == std::io::ErrorKind::NotFound => {
                            return Err(err.context(format!(
                            "skipped {} rollback because chamber directory disappeared before lock acquisition",
                            timer_path.display()
                        )));
                        }
                        Err(lock_err) => {
                            return Err(err.context(format!(
                                "also failed to acquire {} before restoring {}: {lock_err}",
                                lock_path.display(),
                                timer_path.display()
                            )));
                        }
                    };
                if let Err(pin_err) =
                    dir_pin.verify("after acquiring daemon lock for timer.json rollback")
                {
                    drop(rollback_lock);
                    return Err(err.context(format!(
                        "skipped {} rollback because chamber directory changed after lock acquisition: {pin_err:#}",
                        timer_path.display()
                    )));
                }
                let restore_res =
                    restore_timer(previous_timer.as_ref(), published_id, &published_bytes);
                drop(rollback_lock);
                if let Err(restore_err) = restore_res {
                    return Err(err.context(format!(
                        "preserved {} instead of rolling back: {restore_err:#}",
                        timer_path.display()
                    )));
                }
            }
            Err(err)
        }
    }
}

/// Stop the daemon for `dir`, leaving timer.json in place with runtime
/// overrides and session metadata preserved. This is intentionally different
/// from `cryo cancel`, which removes timer.json.
pub fn stop_chamber(dir: &Path) -> Result<()> {
    let dir_pin = ChamberDirPin::capture(dir)?;
    stop_chamber_with_pin(&dir_pin)
}

/// Pin-retaining variant of [`stop_chamber`] so queued lifecycle workers
/// operate strictly on the directory identity captured at discovery
/// (Round 80 P2-2).
pub fn stop_chamber_with_pin(dir_pin: &ChamberDirPin) -> Result<()> {
    stop_chamber_with_pin_checked(dir_pin, None, None)
}

/// Pin-, generation-, and guard-verified variant of [`stop_chamber`] validating
/// directory identity, `expected_generation`, and optional registry membership
/// under `.lifecycle.lock` before stopping the daemon (Round 83 P2-11).
pub(crate) fn stop_chamber_with_pin_checked(
    dir_pin: &ChamberDirPin,
    expected_generation: Option<&str>,
    before_stop_under_lock: Option<&dyn Fn() -> Result<()>>,
) -> Result<()> {
    dir_pin.verify("before acquiring lifecycle lock for chamber stop")?;
    let canonical = dir_pin.canonical_path();
    let _lifecycle_lock = acquire_lifecycle_lock(canonical)?;
    dir_pin.verify("after acquiring lifecycle lock")?;
    if let Some(exp_gen) = expected_generation {
        let live_gen = chamber_generation_checked(canonical)?;
        if live_gen != exp_gen {
            anyhow::bail!(
                "Chamber was reset since discovery; refusing stale stop of {}",
                canonical.display()
            );
        }
    }
    if let Some(guard) = before_stop_under_lock {
        guard()?;
    }
    let verify_pin = || -> Result<()> {
        dir_pin.verify("during chamber stop")?;
        if let Some(exp_gen) = expected_generation {
            let live_gen = chamber_generation_checked(canonical)?;
            if live_gen != exp_gen {
                anyhow::bail!(
                    "Chamber was reset during stop; refusing stale stop of {}",
                    canonical.display()
                );
            }
        }
        Ok(())
    };
    let _daemon_lock = stop_chamber_locked_with_pin_and_preflight(dir_pin, Some(&verify_pin))?;
    Ok(())
}

pub(crate) fn stop_chamber_locked_with_preflight(
    dir: &Path,
    before_destructive: Option<&dyn Fn() -> Result<()>>,
) -> Result<crate::persistence::FileLock> {
    let dir_pin = ChamberDirPin::capture(dir)?;
    stop_chamber_locked_with_pin_and_preflight(&dir_pin, before_destructive)
}

pub(crate) fn stop_chamber_locked_with_pin_and_preflight(
    dir_pin: &ChamberDirPin,
    before_destructive: Option<&dyn Fn() -> Result<()>>,
) -> Result<crate::persistence::FileLock> {
    let dir = dir_pin.canonical_path();
    if crate::process::is_mutation_cancelled() {
        anyhow::bail!(
            "Interrupted by {} before stopping chamber daemon",
            crate::process::mutation_cancel_signal_name()
        );
    }
    if let Some(preflight) = before_destructive {
        preflight()?;
    }
    dir_pin.verify("before stopping chamber daemon")?;
    // Propagate OS service uninstallation errors BEFORE clearing state or
    // deleting a chamber so a preserved/still-enabled service is never hidden
    // behind a seemingly successful stop/reset/delete (Round 34 P2-3).
    // Installations without a service return `Ok(false)` cleanly.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let _ = crate::service::uninstall_with_preflight("daemon", dir, before_destructive)
        .context("Failed to uninstall chamber OS service")?;
    if crate::process::is_mutation_cancelled() {
        anyhow::bail!(
            "Interrupted by {} before stopping chamber daemon",
            crate::process::mutation_cancel_signal_name()
        );
    }
    if let Some(preflight) = before_destructive {
        preflight()?;
    }
    dir_pin.verify("after uninstalling chamber OS service")?;
    // Recover any interrupted `timer.json` CAS fallback if no daemon holds
    // `.daemon.lock` so public `stop_chamber`, `reset_chamber`, and
    // `delete_chamber` do not fail on a pre-publish isolated timer (Round 82 P2-1).
    let _ = recover_timer_cas_if_daemon_stopped_in_pin(dir_pin)?;
    let initial_state = read_timer_state_in_pin(dir_pin)?;
    let daemon_lock = if let Some((st, _, _, _)) = initial_state {
        // Distinguish confirmed termination, confirmed stale ownership, and
        // uncertain liveness. Hold the exclusive `.daemon.lock` guard across
        // the `timer.json` update AND return it so callers like `reset_chamber`
        // and `delete_chamber` keep daemon ownership locked across `.reset.lock`
        // contention and destructive archival/deletion (Round 58 P2-1, Round 59 P2-1).
        let stopped = stop_daemon_checked_locked_with_preflight(dir, &st, before_destructive)?;
        // Re-verify caller preflight and retained `ChamberDirPin` AFTER
        // blocking daemon termination and immediately BEFORE reloading or
        // rewriting `timer.json` via descriptor-anchored CAS (Round 62 P2-1,
        // Round 78 P2-1).
        if let Some(preflight) = before_destructive {
            preflight()?;
        }
        dir_pin.verify("before clearing PID in stopped chamber timer.json")?;
        // Reconcile any post-publish or crash-isolated `timer.json` under the
        // retained `.daemon.lock` before reloading/updating (Round 82 P2-1).
        let _ = dir_pin.recover_interrupted_cas_in_pin("timer.json")?;
        // Re-load AFTER termination strictly through `dir_pin`: a live daemon
        // writes its own final state (pid = None, session_active = false)
        // during shutdown. Null only `pid` from that fresh snapshot via CAS
        // instead of clobbering it or writing into a replacement directory, and
        // do not recreate `timer.json` if it was removed.
        if let Some((latest, raw_bytes, file_id, mode)) = read_timer_state_in_pin(dir_pin)? {
            if latest.pid.is_some() {
                let updated = CryoState {
                    pid: None,
                    ..latest
                };
                let updated_bytes = serde_json::to_string_pretty(&updated)
                    .context("Failed to serialize stopped timer.json")?
                    .into_bytes();
                dir_pin.verify("before publishing stopped timer.json")?;
                let published = dir_pin.publish_child_file_if_matches_with_sync(
                    "timer.json",
                    Some((file_id, &raw_bytes)),
                    &updated_bytes,
                    mode,
                    &ChamberDirPin::sync_dir,
                )?;
                if published.is_none() {
                    anyhow::bail!(
                        "timer.json in {} changed concurrently while clearing stopped daemon PID",
                        dir.display()
                    );
                }
                dir_pin.verify("after publishing stopped timer.json")?;
            }
        }
        stopped.into_lock()
    } else {
        crate::persistence::FileLock::try_lock_exclusive_in_existing_dir(
            dir,
            &daemon_lock_path(dir),
        )?
        .ok_or_else(|| {
            anyhow::anyhow!(
                "Refusing to stop: a live daemon still holds {} with no timer.json.",
                daemon_lock_path(dir).display()
            )
        })?
    };
    Ok(daemon_lock)
}

type PinnedTimerSnapshot = (CryoState, Vec<u8>, Option<(u64, u64)>, u32);

fn read_timer_state_in_pin(dir_pin: &ChamberDirPin) -> Result<Option<PinnedTimerSnapshot>> {
    let Some((raw_bytes, file_id, mode)) = dir_pin.read_child_file_with_id_and_mode_bounded(
        "timer.json",
        crate::persistence::MAX_CONFIG_FILE_BYTES,
    )?
    else {
        return Ok(None);
    };
    let Some(parsed) = parse_pinned_timer(Some(&raw_bytes)).with_context(|| {
        format!(
            "Failed to parse {}",
            dir_pin.canonical_path().join("timer.json").display()
        )
    })?
    else {
        return Ok(None);
    };
    Ok(Some((parsed, raw_bytes, file_id, mode)))
}

/// Restart the daemon for `dir` using the provided cryo executable. Preserves
/// session number and CLI overrides by clearing only the PID lock before
/// relaunching.
pub fn restart_chamber(dir: &Path, exe: &Path) -> Result<DaemonLaunchMode> {
    validate_launch_env()?;
    // Pin chamber directory identity BEFORE acquiring `.lifecycle.lock` so a
    // directory replacement while waiting on locks or service helpers can never
    // stop or restart the replacement chamber (Round 62 P2-1).
    let dir_pin = ChamberDirPin::capture(dir)?;
    restart_chamber_with_pin(&dir_pin, exe)
}

/// Like [`restart_chamber`], retaining a caller-captured [`ChamberDirPin`]
/// (e.g., captured before `require_live_daemon_with_pin`'s blocking IPC check)
/// across lock acquisition and restart (Round 63 P2-1).
pub fn restart_chamber_with_pin(dir_pin: &ChamberDirPin, exe: &Path) -> Result<DaemonLaunchMode> {
    restart_chamber_with_pin_checked(dir_pin, exe, None, None)
}

/// Pin-, generation-, and guard-verified variant of [`restart_chamber_with_pin`]
/// validating generation and registry membership/archived state under
/// `.lifecycle.lock` AND running guarded `timer.json` CAS-isolation recovery
/// before initial restart validation (Round 83 P2-11, P3-4).
pub(crate) fn restart_chamber_with_pin_checked(
    dir_pin: &ChamberDirPin,
    exe: &Path,
    expected_generation: Option<&str>,
    before_restart_under_lock: Option<&dyn Fn() -> Result<()>>,
) -> Result<DaemonLaunchMode> {
    validate_launch_env()?;
    dir_pin.verify("before acquiring lifecycle lock for restart")?;
    let dir = dir_pin.canonical_path();
    let lock_path = lifecycle_lock_path(dir);
    let _lifecycle_lock =
        crate::persistence::FileLock::lock_exclusive_in_existing_dir_with_timeout_and_cancel(
            dir,
            &lock_path,
            std::time::Duration::from_secs(30),
            crate::process::is_mutation_cancelled,
        )
        .with_context(|| format!("Failed to acquire lifecycle lock {}", lock_path.display()))?;
    dir_pin.verify("after acquiring lifecycle lock for restart")?;
    if let Some(exp_gen) = expected_generation {
        let live_gen = chamber_generation_checked(dir)?;
        if live_gen != exp_gen {
            anyhow::bail!(
                "Chamber was reset since discovery; refusing stale restart of {}",
                dir.display()
            );
        }
    }
    if let Some(guard) = before_restart_under_lock {
        guard()?;
    }
    // Recover any interrupted `timer.json` CAS fallback if no live daemon
    // holds `.daemon.lock` BEFORE initial restart validation reads `timer.json`
    // (Round 83 P3-4).
    let _ = recover_timer_cas_if_daemon_stopped_in_pin(dir_pin)?;
    let validate_restart_files = || -> Result<(config::CryoConfig, CryoState)> {
        if crate::process::is_mutation_cancelled() {
            anyhow::bail!(
                "Interrupted by {} before restarting chamber daemon",
                crate::process::mutation_cancel_signal_name()
            );
        }
        dir_pin.verify("during chamber restart")?;
        if let Some(exp_gen) = expected_generation {
            let live_gen = chamber_generation_checked(dir)?;
            if live_gen != exp_gen {
                anyhow::bail!(
                    "Chamber was reset during restart; refusing stale restart of {}",
                    dir.display()
                );
            }
        }
        if let Some(guard) = before_restart_under_lock {
            guard()?;
        }
        // Validate `plan.md` (regular file), `cryo.toml` (must exist), and
        // usable `timer.json` BEFORE and AFTER blocking preflight/service
        // queries and stop-time IPC probes so stale or unusable inputs never
        // kill a healthy daemon (Round 56 P2-2, Round 57 P2-6, Round 58 P2-2,
        // Round 61 P3-3).
        require_regular_plan_file(dir)?;
        let cfg = match load_chamber_config_coordinated(dir_pin, true)? {
            CoordinatedConfigRead::Loaded(c) => *c,
            CoordinatedConfigRead::ConfirmedAbsent => anyhow::bail!(
                "No usable project configuration found in {} (cryo.toml is missing). Run `cryo init` first.",
                config::config_path(dir).display()
            ),
            CoordinatedConfigRead::ConfigError(msg) => anyhow::bail!("{msg}"),
            CoordinatedConfigRead::ContendedOrUncertain => anyhow::bail!(
                "Project configuration {} is temporarily unavailable; retry restart",
                config::config_path(dir).display()
            ),
        };
        let st = state::load_state(&state::state_path(dir))?.ok_or_else(|| {
            anyhow::anyhow!(
                "No usable daemon state found in {} (missing or empty timer.json). Run `cryo start` first.",
                state::state_path(dir).display()
            )
        })?;
        Ok((cfg, st))
    };
    let validate_restart_runner = |cfg: &config::CryoConfig,
                                   st: &CryoState,
                                   svc_env: Option<&crate::service::InstalledServiceExecEnv>|
     -> Result<()> {
        let effective_agent = st.agent_override.as_deref().unwrap_or(&cfg.agent);
        match svc_env {
            Some(env) => {
                // Verify the installed daemon executable itself still exists
                // and is executable BEFORE service activation so a vanished
                // binary cannot stop a healthy running daemon and fail to
                // relaunch it (Round 64 P2-2).
                if !env.exe.is_absolute() || !is_executable_regular_file(&env.exe) {
                    anyhow::bail!(
                        "Installed chamber service executable '{}' is missing or not executable; \
                         reinstall the chamber service with `cryo start`",
                        env.exe.display()
                    );
                }
                // Verify the installed service argv invokes `cryo daemon` with
                // supported arguments (exact 2-arg `[exe, "daemon"]` matching
                // `Commands::Daemon`) so an edited service running e.g.
                // `cryo status` cannot stop a healthy daemon (Round 65 P2-9).
                if env.args.len() != 2 || env.args.get(1).map(String::as_str) != Some("daemon") {
                    anyhow::bail!(
                        "Installed chamber service command ({:?}) is not a valid `cryo daemon` invocation; \
                         refusing restart (reinstall with `cryo start`)",
                        env.args
                    );
                }
                // Verify the installed service definition targets THIS pinned
                // chamber (checking BOTH `CRYO_CHAMBER_DIR`, which `work_dir()`
                // prioritizes, and `WorkingDirectory`) so an edited service
                // targeting another directory cannot stop this chamber and
                // relaunch against the wrong directory (Round 64 P2-3).
                if env.chamber_dir_env.is_none() && env.working_dir.is_none() {
                    anyhow::bail!(
                        "Installed chamber service declares neither {} nor WorkingDirectory; \
                         cannot verify target chamber {} before restart (reinstall with `cryo start`)",
                        crate::CHAMBER_DIR_ENV,
                        dir.display()
                    );
                }
                if let Some(ref chamber_env) = env.chamber_dir_env {
                    if !dir_pin.matches_dir(chamber_env) {
                        anyhow::bail!(
                            "Installed chamber service pins {}='{}' which does not match pinned chamber {}; \
                             refusing restart (reinstall with `cryo start`)",
                            crate::CHAMBER_DIR_ENV,
                            chamber_env.display(),
                            dir.display()
                        );
                    }
                }
                if let Some(ref working_dir) = env.working_dir {
                    if !dir_pin.matches_dir(working_dir) {
                        anyhow::bail!(
                            "Installed chamber service sets WorkingDirectory='{}' which does not match pinned chamber {}; \
                             refusing restart (reinstall with `cryo start`)",
                            working_dir.display(),
                            dir.display()
                        );
                    }
                }
                // Validate effective XDG environment variables (including any
                // manager-inherited values when omitted by legacy units) so a
                // relative `XDG_STATE_HOME`/`XDG_DATA_HOME` cannot stop a
                // healthy daemon only for the replacement to fail startup
                // validation in `validate_xdg_env` (Round 66 P2-10).
                for (key, val) in [
                    ("XDG_STATE_HOME", env.xdg_state_home.as_deref()),
                    ("XDG_DATA_HOME", env.xdg_data_home.as_deref()),
                ] {
                    if let Some(v) = val.filter(|s| !s.is_empty()) {
                        if !Path::new(v).is_absolute() {
                            anyhow::bail!(
                                "Installed chamber service effective {key} ('{v}') is a relative path; \
                                 refusing restart (fix manager environment or reinstall with `cryo start`)"
                            );
                        }
                    }
                }
                // Validate strictly against the verified installed service
                // environment — NEVER fall back to the invoking caller's PATH
                // (Round 62 P2-5, Round 63 P2-3).
                // Resolve symlinks on the installed daemon executable so runner
                // sibling lookup matches `std::env::current_exe()` on Linux
                // (Round 67 P2-15).
                let resolved_exe =
                    std::fs::canonicalize(&env.exe).unwrap_or_else(|_| env.exe.clone());
                let program = crate::agent::agent_program(effective_agent)?;
                let has_sep = program.contains('/') || program.contains(std::path::MAIN_SEPARATOR);
                if !has_sep && env.path_env.is_none() {
                    // Check the installed executable's sibling directory first;
                    // if not found there and the service has no pinned PATH,
                    // fail closed because its runtime PATH is unverifiable.
                    if resolve_agent_executable_in_dir(
                        Some(dir),
                        effective_agent,
                        resolved_exe.parent(),
                        None,
                    )
                    .is_ok()
                    {
                        return Ok(());
                    }
                    anyhow::bail!(
                        "Installed chamber service does not declare an explicit PATH; \
                         cannot verify bare agent command '{effective_agent}' for restart \
                         (reinstall service with `cryo start`)"
                    );
                }
                resolve_agent_executable_in_dir(
                    Some(dir),
                    effective_agent,
                    resolved_exe.parent(),
                    env.path_env.as_deref(),
                )?;
                Ok(())
            }
            None => {
                // Validate the actual daemon executable BEFORE stopping a
                // healthy daemon and resolve symlinks consistently with
                // installed-service restart and `std::env::current_exe()`
                // (Round 68 P2-18).
                if !is_executable_regular_file(exe) {
                    anyhow::bail!(
                        "Chamber daemon executable '{}' is missing or not executable; refusing restart",
                        exe.display()
                    );
                }
                let resolved_exe = std::fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
                let caller_path = std::env::var_os("PATH");
                resolve_agent_executable_in_dir(
                    Some(dir),
                    effective_agent,
                    resolved_exe.parent(),
                    caller_path.as_deref(),
                )?;
                Ok(())
            }
        }
    };
    let (_initial_cfg, before) = validate_restart_files()?;
    if std::env::var("CRYO_NO_SERVICE").is_err() {
        let service_preflight = |svc_env: &crate::service::InstalledServiceExecEnv| -> Result<()> {
            let (cfg, st) = validate_restart_files()?;
            validate_restart_runner(&cfg, &st, Some(svc_env))
        };
        if crate::service::restart_with_preflight("daemon", dir, service_preflight)? {
            wait_for_restarted_daemon_with_pin(dir_pin, Some(&before))?;
            return Ok(DaemonLaunchMode::Service);
        }
    }

    let caller_preflight = || -> Result<()> {
        let (cfg, st) = validate_restart_files()?;
        validate_restart_runner(&cfg, &st, None)
    };
    let direct_no_service = std::env::var("CRYO_NO_SERVICE").is_ok();
    // When installing a fresh service or spawning directly, validate against
    // the caller's executable directory and `PATH` (which the newly launched
    // daemon will inherit) BEFORE preflight_install or stopping the daemon.
    caller_preflight()?;
    // Under `CRYO_NO_SERVICE`, open and retain the validated `cryo.log`
    // descriptor BEFORE stopping a healthy daemon so a symlinked/FIFO
    // `cryo.log` fails cleanly before shutdown (Round 67 P2-12).
    let preopened_direct_log = if direct_no_service {
        Some(crate::process::open_daemon_log_file(dir)?)
    } else {
        crate::service::preflight_install("daemon", dir)?;
        None
    };

    let daemon_lock = stop_chamber_locked_with_preflight(dir, Some(&caller_preflight))?;
    drop(daemon_lock);
    if crate::process::is_mutation_cancelled() {
        anyhow::bail!(
            "Interrupted by {} before relaunching chamber daemon",
            crate::process::mutation_cancel_signal_name()
        );
    }
    caller_preflight()?;
    let launch_mode = if let Some(log_file) = preopened_direct_log {
        validate_launch_env()?;
        crate::process::spawn_daemon_with_log_file(dir, exe, log_file)?;
        DaemonLaunchMode::BackgroundProcess
    } else {
        launch_daemon_with_preflight(dir, exe, Some(&caller_preflight))?
    };
    wait_for_live_daemon_with_pin(dir_pin, before.run_id.as_deref())?;
    Ok(launch_mode)
}

pub(crate) fn load_state_from_pinned_dir(dir_pin: &ChamberDirPin) -> Result<Option<CryoState>> {
    let snapshot = dir_pin.read_child_file_if_exists_bounded(
        "timer.json",
        crate::persistence::MAX_CONFIG_FILE_BYTES,
    )?;
    parse_pinned_timer(snapshot.as_ref().map(|(bytes, _)| bytes.as_slice()))
}

fn parse_pinned_timer(bytes: Option<&[u8]>) -> Result<Option<CryoState>> {
    let Some(bytes) = bytes else {
        return Ok(None);
    };
    let text = std::str::from_utf8(bytes).context("timer.json is not valid UTF-8")?;
    if text.trim().is_empty() {
        return Ok(None);
    }
    Ok(Some(
        serde_json::from_str(text).context("failed to parse timer.json")?,
    ))
}

fn wait_for_restarted_daemon_with_pin(
    dir_pin: &ChamberDirPin,
    before: Option<&CryoState>,
) -> Result<()> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    wait_for_restarted_daemon_with_pin_until(dir_pin, before, deadline)
}

pub(crate) fn wait_for_restarted_daemon_with_pin_until(
    dir_pin: &ChamberDirPin,
    before: Option<&CryoState>,
    deadline: std::time::Instant,
) -> Result<()> {
    let expected_run_id = before.and_then(|b| b.run_id.as_deref());
    loop {
        if crate::process::is_mutation_cancelled() {
            anyhow::bail!(
                "Interrupted by {} while waiting for restarted daemon to become ready",
                crate::process::mutation_cancel_signal_name()
            );
        }
        dir_pin.verify("waiting for restarted chamber daemon")?;
        let now = std::time::Instant::now();
        if now >= deadline {
            anyhow::bail!("Daemon did not restart within 10 seconds. Check cryo.log for errors.");
        }
        let sleep_dur = deadline
            .saturating_duration_since(now)
            .min(std::time::Duration::from_millis(100));
        std::thread::sleep(sleep_dur);
        if crate::process::is_mutation_cancelled() {
            anyhow::bail!(
                "Interrupted by {} while waiting for restarted daemon to become ready",
                crate::process::mutation_cancel_signal_name()
            );
        }
        if std::time::Instant::now() >= deadline {
            anyhow::bail!("Daemon did not restart within 10 seconds. Check cryo.log for errors.");
        }
        dir_pin.verify("polling restarted chamber daemon state")?;
        if let Some(st) = load_state_from_pinned_dir(dir_pin)? {
            let run_ok = expected_run_id.is_none_or(|exp| st.run_id.as_deref() == Some(exp));
            if restarted_state(before, &st) && run_ok && state::is_locked(&st) {
                match daemon_client::daemon_responding_for_instance_until(
                    dir_pin.canonical_path(),
                    st.instance_id.as_deref(),
                    deadline,
                    crate::process::is_mutation_cancelled,
                ) {
                    daemon_client::ProbeOutcome::Ready => {
                        if crate::process::is_mutation_cancelled() {
                            anyhow::bail!(
                                "Interrupted by {} while waiting for restarted daemon to become ready",
                                crate::process::mutation_cancel_signal_name()
                            );
                        }
                        if std::time::Instant::now() > deadline {
                            anyhow::bail!(
                                "Daemon did not restart within 10 seconds. Check cryo.log for errors."
                            );
                        }
                        // Revalidate pinned chamber directory AND persisted run/
                        // instance identity AFTER the successful IPC probe so a
                        // replacement chamber swapped into the same pathname can
                        // NEVER satisfy restart readiness (Round 71 P2-5).
                        dir_pin.verify("confirming restarted chamber daemon readiness")?;
                        if let Some(st2) = load_state_from_pinned_dir(dir_pin)? {
                            let run_ok2 = expected_run_id
                                .is_none_or(|exp| st2.run_id.as_deref() == Some(exp));
                            if st2.instance_id == st.instance_id
                                && st2.run_id == st.run_id
                                && st2.pid == st.pid
                                && run_ok2
                                && state::is_locked(&st2)
                            {
                                return Ok(());
                            }
                        }
                    }
                    daemon_client::ProbeOutcome::Cancelled => {
                        anyhow::bail!(
                            "Interrupted by {} while waiting for restarted daemon to become ready",
                            crate::process::mutation_cancel_signal_name()
                        );
                    }
                    daemon_client::ProbeOutcome::TimedOut => {
                        anyhow::bail!(
                            "Daemon did not restart within 10 seconds. Check cryo.log for errors."
                        );
                    }
                    daemon_client::ProbeOutcome::NotReady => {}
                }
            }
        }
    }
}

fn restarted_state(before: Option<&CryoState>, after: &CryoState) -> bool {
    match before {
        Some(before) => before.pid != after.pid || before.instance_id != after.instance_id,
        None => true,
    }
}

fn create_archive_dir_in_pin(
    dir_pin: &ChamberDirPin,
) -> Result<(ChamberDirPin, ChamberDirPin, String)> {
    dir_pin.verify("before creating archive directory")?;
    let history_pin = dir_pin
        .open_or_create_child_dir_pin("history")
        .with_context(|| {
            format!(
                "Failed to create {}",
                dir_pin.canonical_path().join("history").display()
            )
        })?;
    dir_pin.verify_child_dir_pin(&history_pin, "history", "before creating archive directory")?;
    let ts = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S").to_string();
    // Create the archive directory strictly exclusively so two resets within
    // the same second (or across a DST fallback) never collide or overwrite an
    // earlier archive's files (Round 78 P3-3).
    for attempt in 0..64u32 {
        let candidate = if attempt == 0 {
            ts.clone()
        } else if attempt < 32 {
            format!("{ts}-{attempt}")
        } else {
            format!("{ts}-{}", uuid::Uuid::new_v4().simple())
        };
        match history_pin.create_exclusive_child_dir_pin(&candidate, 0o755) {
            Ok(archive_pin) => {
                history_pin.verify_child_dir_pin(
                    &archive_pin,
                    &candidate,
                    "after creating archive directory",
                )?;
                return Ok((history_pin, archive_pin, candidate));
            }
            Err(err)
                if err.chain().any(|cause| {
                    cause
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|io| io.kind() == std::io::ErrorKind::AlreadyExists)
                }) =>
            {
                continue;
            }
            Err(err) => {
                return Err(err).with_context(|| {
                    format!(
                        "Failed to create {}",
                        history_pin.canonical_path().join(&candidate).display()
                    )
                });
            }
        }
    }
    anyhow::bail!(
        "Failed to allocate a unique archive directory under {}",
        history_pin.canonical_path().display()
    )
}

/// Move `cryo.log` and `cryo-agent.log` into `history/<timestamp>/` within the
/// chamber dir, returning the archive directory. Missing files are skipped.
pub fn archive_logs(dir: &Path) -> Result<PathBuf> {
    let dir_pin = ChamberDirPin::capture(dir)?;
    let (history_pin, archive_pin, _) = create_archive_dir_in_pin(&dir_pin)?;
    for name in ["cryo.log", "cryo-agent.log"] {
        dir_pin.verify("before archiving chamber log")?;
        dir_pin.rename_child_to(name, &archive_pin, name)?;
    }
    archive_pin.sync_dir()?;
    history_pin.sync_dir()?;
    dir_pin.sync_dir()?;
    Ok(archive_pin.canonical_path().to_path_buf())
}

/// Exclusive lock serializing chamber reset against post-call transcript and
/// summary publication without ever recreating a deleted chamber root
/// (Round 68 P2-13).
pub fn chamber_reset_lock(dir: &Path) -> Result<crate::persistence::FileLock> {
    crate::persistence::FileLock::lock_exclusive_in_existing_dir(
        dir,
        &dir.join(".cryo").join(".reset.lock"),
    )
    .context("failed to acquire chamber reset lock")
}

/// Like [`chamber_reset_lock`], but refuses to create `dir` (never calling
/// `create_dir_all`), returning `Ok(None)` when the chamber has already been
/// deleted so late post-call voice summaries can never resurrect a deleted
/// chamber directory (Round 64 P2-9).
pub(crate) fn chamber_reset_lock_in_existing_dir(
    dir: &Path,
) -> Result<Option<crate::persistence::FileLock>> {
    match crate::persistence::FileLock::lock_exclusive_in_existing_dir(
        dir,
        &dir.join(".cryo").join(".reset.lock"),
    ) {
        Ok(lock) => Ok(Some(lock)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).context("failed to acquire chamber reset lock"),
    }
}

/// Bounded, cancellation-aware variant of [`chamber_reset_lock_in_existing_dir`]
/// so cancelled voice mutations waiting on a held reset lock exit promptly
/// during session teardown instead of hanging `drain()` indefinitely
/// (Round 79 P2-10).
pub(crate) fn chamber_reset_lock_in_existing_dir_with_timeout_and_cancel(
    dir: &Path,
    timeout: std::time::Duration,
    is_cancelled: impl Fn() -> bool,
) -> Result<Option<crate::persistence::FileLock>> {
    match crate::persistence::FileLock::lock_exclusive_in_existing_dir_with_timeout_and_cancel(
        dir,
        &dir.join(".cryo").join(".reset.lock"),
        timeout,
        is_cancelled,
    ) {
        Ok(lock) => Ok(Some(lock)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).context("failed to acquire chamber reset lock"),
    }
}

/// Lock in reset -> call-request order and keep both lock files in place
/// throughout clean and reset. The tuple drops the call lock first.
pub fn lock_call_runtime_for_reset(
    pin: &ChamberDirPin,
) -> Result<(crate::persistence::FileLock, crate::persistence::FileLock)> {
    let dir = pin.canonical_path();
    let reset = chamber_reset_lock(dir)?;
    pin.verify("under chamber reset lock")?;
    let calls = crate::call_request::lock_call_requests_after_reset(dir, &reset)
        .context("failed to acquire call-request lock for reset")?;
    pin.verify("under chamber reset and call-request locks")?;
    chamber_generation_checked(dir)?;
    Ok((calls, reset))
}

/// Bounded, cancellation-aware variant of [`lock_call_runtime_for_reset`] for
/// voice session recovery so teardown cancellation never blocks indefinitely on
/// `.reset.lock` or `.call-requests.lock` (Round 81 P2-3).
pub(crate) fn lock_call_runtime_for_reset_cancellable(
    pin: &ChamberDirPin,
    timeout: std::time::Duration,
    is_cancelled: &dyn Fn() -> bool,
) -> Result<Option<(crate::persistence::FileLock, crate::persistence::FileLock)>> {
    let dir = pin.canonical_path();
    let deadline = std::time::Instant::now() + timeout;
    let Some(reset) =
        chamber_reset_lock_in_existing_dir_with_timeout_and_cancel(dir, timeout, is_cancelled)?
    else {
        return Ok(None);
    };
    pin.verify("under chamber reset lock")?;
    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
    let Some(calls) = crate::call_request::lock_call_requests_after_reset_with_timeout_and_cancel(
        dir,
        &reset,
        remaining,
        is_cancelled,
    )?
    else {
        return Ok(None);
    };
    pin.verify("under chamber reset and call-request locks")?;
    chamber_generation_checked(dir)?;
    Ok(Some((calls, reset)))
}

/// Atomically detach the entire call tree before rotating the generation,
/// anchoring staging creation, detachment, and recursive cleanup strictly to
/// retained directory descriptors so a concurrent same-path chamber
/// replacement can never have its `calls/` touched or removed (Round 77 P2-1).
/// A failed rename leaves all claims under their original generation. Once
/// detached, even a partial recursive deletion cannot leave live claims in
/// `calls/requests`. The caller holds both runtime locks throughout cleanup.
pub fn remove_calls_and_rotate_generation(pin: &ChamberDirPin) -> Result<bool> {
    pin.verify("before detaching call runtime for clean")?;
    let cryo_pin = pin.open_or_create_child_dir_pin(".cryo")?;
    pin.verify_child_dir_pin(
        &cryo_pin,
        ".cryo",
        "before detaching call runtime for clean",
    )?;
    let staging_name = format!("clean-calls-{}", uuid::Uuid::new_v4());
    let detached_staging = if pin.child_exists_nofollow("calls")? {
        #[cfg(test)]
        if let Some(hook) = TEST_BEFORE_CLEAN_STAGING_HOOK.with(|cell| cell.borrow_mut().take()) {
            hook(pin.canonical_path());
        }
        pin.verify("before creating clean staging directory")?;
        let staging_pin = cryo_pin.create_exclusive_child_dir_pin(&staging_name, 0o700)?;
        #[cfg(test)]
        if let Some(hook) = TEST_BEFORE_CLEAN_DETACH_HOOK.with(|cell| cell.borrow_mut().take()) {
            hook(pin.canonical_path());
        }
        if let Err(err) = pin.verify("before detaching calls/ for clean") {
            let _ = cryo_pin.remove_owned_child_dir_all(&staging_pin, &staging_name);
            return Err(err);
        }
        match pin.rename_child_to("calls", &staging_pin, "calls") {
            Ok(true) => Some(staging_pin),
            Ok(false) => {
                let _ = cryo_pin.remove_owned_child_dir_all(&staging_pin, &staging_name);
                None
            }
            Err(err) => {
                let _ = cryo_pin.remove_owned_child_dir_all(&staging_pin, &staging_name);
                return Err(err).context("Failed to detach calls/ for clean");
            }
        }
    } else {
        None
    };
    let detached = detached_staging.is_some();
    let generation = (|| {
        if let Some(ref staging_pin) = detached_staging {
            staging_pin.sync_dir()?;
            pin.sync_dir()?;
        }
        rotate_chamber_generation_with_pin(pin)
    })();
    if let Some(ref staging_pin) = detached_staging {
        // Strictly descriptor-anchored & identity-checked cleanup under
        // chamber A's `.cryo` descriptor (never touching a replacement chamber).
        let removal = cryo_pin
            .remove_owned_child_dir_all(staging_pin, &staging_name)
            .with_context(|| {
                format!(
                    "Failed to remove detached calls at {}",
                    staging_pin.canonical_path().display()
                )
            });
        if let Err(err) = removal {
            return match generation {
                Ok(_) => Err(err),
                Err(gen_err) => Err(gen_err.context(err)),
            };
        }
    }
    generation?;
    Ok(detached)
}

/// Read `.cryo/generation` non-blockingly as a bounded regular file, returning
/// `Ok(String::new())` ONLY when the file does not exist and propagating FIFO,
/// symlink, permission, or UTF-8 errors rather than collapsing them to empty
/// generation (Round 67 P2-8).
pub fn chamber_generation_checked(dir: &Path) -> Result<String> {
    const MAX_GEN_BYTES: u64 = 1024;
    let path = dir.join(".cryo").join("generation");
    let Some((bytes, _)) =
        crate::persistence::read_regular_file_bounded(&path, "chamber generation", MAX_GEN_BYTES)?
    else {
        return Ok(String::new());
    };
    let text = String::from_utf8(bytes).with_context(|| {
        format!(
            "chamber generation file {} is not valid UTF-8",
            path.display()
        )
    })?;
    Ok(text.trim().to_string())
}

/// Opaque generation identifier rotated on every chamber reset or clean.
pub fn chamber_generation(dir: &Path) -> String {
    chamber_generation_checked(dir).unwrap_or_default()
}

/// Durably rotate `.cryo/generation` (caller must hold `.cryo/.reset.lock`) so
/// any in-flight voice summary or outbound call finalization started before
/// reset or `cryo clean` observes a mismatched generation and skips publishing
/// stale runtime data (Round 65 P2-6).
pub fn rotate_chamber_generation(dir: &Path) -> Result<String> {
    rotate_chamber_generation_with_pin(&ChamberDirPin::capture(dir)?)
}

fn rotate_chamber_generation_with_pin(pin: &ChamberDirPin) -> Result<String> {
    pin.verify("before rotating chamber generation")?;
    let cryo = pin
        .open_existing_child_dir_pin(".cryo")?
        .context("Chamber metadata directory disappeared before generation rotation")?;
    pin.verify_child_dir_pin(&cryo, ".cryo", "before rotating chamber generation")?;
    let next_gen = uuid::Uuid::new_v4().to_string();
    cryo.write_child_file_atomic_with_id("generation", next_gen.as_bytes(), 0o600)
        .context("Failed to persist next chamber generation")?;
    pin.verify_child_dir_pin(&cryo, ".cryo", "after rotating chamber generation")?;
    Ok(next_gen)
}

/// Pinned directory identity for a chamber across blocking lock waits and
/// service-manager calls so renaming a chamber directory and swapping another
/// directory into its pathname can never redirect reset/archival/deletion onto
/// the replacement directory (Round 60 P2-1).
/// Raw bytes, optional Unix `(dev, ino)` identity, and Unix permission bits
/// returned by [`ChamberDirPin::read_child_file_with_id_and_mode_bounded`].
pub type PinnedFileRead = (Vec<u8>, Option<(u64, u64)>, u32);

/// Expected prior file identity and bytes for
/// [`ChamberDirPin::publish_child_file_if_matches_with_sync`].
pub type PinnedExpectedPrior<'a> = Option<(Option<(u64, u64)>, &'a [u8])>;

/// Error returned by [`PinnedChamberWriteGuard`] distinguishing expected
/// stale-target conflicts (409) from unexpected I/O failures (500).
#[derive(Debug)]
pub enum PinnedChamberWriteError {
    Conflict(String),
    Internal(anyhow::Error),
}

impl std::fmt::Display for PinnedChamberWriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Conflict(msg) => f.write_str(msg),
            Self::Internal(err) => write!(f, "{err:#}"),
        }
    }
}

impl std::error::Error for PinnedChamberWriteError {}

/// Shared, FD-anchored chamber mutation guard enforcing a uniform protocol
/// across hub sends, uploads, plan/settings updates, and CLI sends:
///   1. Capture `ChamberDirPin` matching the indexed `(dev, ino)` identity.
///   2. Acquire a non-creating `.reset.lock` (never resurrecting deleted dirs).
///   3. Re-verify directory identity, a live regular `cryo.toml`, and optional
///      chamber generation under the lock.
///
/// (Round 79 P1-1, P2-5, P2-16).
pub struct PinnedChamberWriteGuard {
    pub dir_pin: ChamberDirPin,
    pub generation: String,
    reset_lock: crate::persistence::FileLock,
}

impl PinnedChamberWriteGuard {
    /// Acquire a mandatory pin- and generation-anchored write guard directly
    /// from an already-captured [`ChamberDirPin`] (holding an open directory
    /// FD so the kernel cannot recycle the inode) and mandatory expected
    /// generation (Round 80 P1-1, P2-1).
    pub fn acquire_from_pin(
        dir_pin: &ChamberDirPin,
        expected_generation: &str,
    ) -> std::result::Result<Self, PinnedChamberWriteError> {
        if !dir_pin
            .verify_checked("before acquiring reset lock for chamber write")
            .map_err(PinnedChamberWriteError::Internal)?
        {
            return Err(PinnedChamberWriteError::Conflict(
                "Chamber changed or no longer exists.".to_string(),
            ));
        }
        // Complete any interrupted reset transaction BEFORE accepting a new
        // runtime mutation so newly acknowledged work can never be archived
        // away on the next startup (Round 80 P1-2).
        let _ = complete_interrupted_reset_if_any_in_pin(dir_pin)
            .map_err(PinnedChamberWriteError::Internal)?;
        let Some(reset_lock) = chamber_reset_lock_in_existing_dir(dir_pin.canonical_path())
            .map_err(PinnedChamberWriteError::Internal)?
        else {
            return Err(PinnedChamberWriteError::Conflict(
                "Chamber was deleted.".to_string(),
            ));
        };
        if !dir_pin
            .verify_checked("under reset lock before chamber write")
            .map_err(PinnedChamberWriteError::Internal)?
        {
            return Err(PinnedChamberWriteError::Conflict(
                "Chamber changed or was deleted.".to_string(),
            ));
        }
        // Reconcile any interrupted `cryo.toml` CAS isolation under
        // `.reset.lock -> .config.lock` BEFORE validating `cryo.toml` so
        // writers and settings routes recover instead of rejecting with
        // missing-config Conflict (Round 81 P1-1).
        let _ = recover_chamber_config_cas_locked(dir_pin, Some(&reset_lock))
            .map_err(PinnedChamberWriteError::Internal)?;
        if !dir_pin
            .child_is_regular_file("cryo.toml")
            .map_err(PinnedChamberWriteError::Internal)?
        {
            return Err(PinnedChamberWriteError::Conflict(
                "Chamber cryo.toml is missing or no longer a regular file.".to_string(),
            ));
        }
        // Reject if an interrupted reset marker still exists (for example,
        // another process failed mid-reset while `.daemon.lock` prevented
        // automatic completion).
        if has_pending_reset_marker_in_pin(dir_pin).map_err(PinnedChamberWriteError::Internal)? {
            return Err(PinnedChamberWriteError::Conflict(
                "Chamber has a pending interrupted reset; retry after recovery completes."
                    .to_string(),
            ));
        }
        let generation = chamber_generation_checked(dir_pin.canonical_path())
            .map_err(PinnedChamberWriteError::Internal)?;
        if generation != expected_generation {
            return Err(PinnedChamberWriteError::Conflict(
                "Chamber was reset while preparing write.".to_string(),
            ));
        }
        Ok(Self {
            dir_pin: dir_pin.clone(),
            generation,
            reset_lock,
        })
    }

    pub fn reset_lock(&self) -> &crate::persistence::FileLock {
        &self.reset_lock
    }

    pub fn verify_after(&self, stage: &str) -> std::result::Result<(), PinnedChamberWriteError> {
        if !self
            .dir_pin
            .verify_checked(stage)
            .map_err(PinnedChamberWriteError::Internal)?
        {
            return Err(PinnedChamberWriteError::Conflict(
                "Chamber changed or was deleted during write.".to_string(),
            ));
        }
        if !self
            .dir_pin
            .child_is_regular_file("cryo.toml")
            .map_err(PinnedChamberWriteError::Internal)?
        {
            return Err(PinnedChamberWriteError::Conflict(
                "Chamber cryo.toml disappeared during write.".to_string(),
            ));
        }
        let live_gen = chamber_generation_checked(self.dir_pin.canonical_path())
            .map_err(PinnedChamberWriteError::Internal)?;
        if live_gen != self.generation {
            return Err(PinnedChamberWriteError::Conflict(
                "Chamber generation changed during write.".to_string(),
            ));
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct ChamberDirPin {
    orig_dir: PathBuf,
    canonical: PathBuf,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    /// Open non-following directory descriptor (`O_RDONLY | O_DIRECTORY |
    /// O_NOFOLLOW | O_CLOEXEC`) held for the lifetime of the pin so the kernel
    /// cannot recycle `(dev, ino)` across async operations and child creation
    /// and rollback can operate strictly relative to the pinned directory FD
    /// (Round 63 P1-1).
    #[cfg(unix)]
    dir_fd: std::sync::Arc<std::fs::File>,
}

impl std::fmt::Debug for ChamberDirPin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut ds = f.debug_struct("ChamberDirPin");
        ds.field("orig_dir", &self.orig_dir)
            .field("canonical", &self.canonical);
        #[cfg(unix)]
        ds.field("dev", &self.dev).field("ino", &self.ino);
        ds.finish()
    }
}

#[cfg(unix)]
fn open_dir_fd_no_follow(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
}

#[cfg(unix)]
fn drain_dir_fd_contents(dir_fd: std::os::unix::io::RawFd) -> std::io::Result<()> {
    use std::ffi::CStr;
    use std::os::unix::io::FromRawFd;

    let dup_fd = unsafe { libc::fcntl(dir_fd, libc::F_DUPFD_CLOEXEC, 0) };
    if dup_fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let dirp = unsafe { libc::fdopendir(dup_fd) };
    if dirp.is_null() {
        let err = std::io::Error::last_os_error();
        unsafe {
            libc::close(dup_fd);
        }
        return Err(err);
    }
    struct DirHandle(*mut libc::DIR);
    impl Drop for DirHandle {
        fn drop(&mut self) {
            unsafe {
                libc::closedir(self.0);
            }
        }
    }
    let handle = DirHandle(dirp);

    loop {
        let ent = unsafe { libc::readdir(handle.0) };
        if ent.is_null() {
            break;
        }
        let name = unsafe { CStr::from_ptr((*ent).d_name.as_ptr()) };
        if name.to_bytes() == b"." || name.to_bytes() == b".." {
            continue;
        }
        // Try unlinking as a non-directory first (handles files, symlinks,
        // FIFOs, sockets without ever following symlinks).
        let rc = unsafe { libc::unlinkat(dir_fd, name.as_ptr(), 0) };
        if rc == 0 {
            continue;
        }
        let err = std::io::Error::last_os_error();
        let raw = err.raw_os_error();
        if raw == Some(libc::ENOENT) {
            continue;
        }
        if raw == Some(libc::EISDIR) || raw == Some(libc::EPERM) {
            // Open child directory strictly non-following via `openat`.
            let child_raw = unsafe {
                libc::openat(
                    dir_fd,
                    name.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if child_raw >= 0 {
                let child_file = unsafe { std::fs::File::from_raw_fd(child_raw) };
                let _ = drain_dir_fd_contents(child_raw);
                drop(child_file);
                let _ = unsafe { libc::unlinkat(dir_fd, name.as_ptr(), libc::AT_REMOVEDIR) };
            }
        }
    }
    Ok(())
}

/// Outcome of exclusively creating a child directory anchored to a pinned
/// parent [`ChamberDirPin`].
#[derive(Debug)]
pub(crate) enum ExclusiveChildCreateError {
    AlreadyExists,
    Other(anyhow::Error),
}

/// Error returned when an atomic child-file publication succeeded in renaming
/// the replacement into place (`renameat`) but failed the subsequent parent
/// directory `fsync` (`sync_dir`). Callers can inspect `published_id` so the
/// already-visible destination is STILL included in guarded rollback
/// (Round 68 P1-2).
#[derive(Debug)]
pub struct PostRenameSyncError {
    pub published_id: Option<(u64, u64)>,
    pub source: anyhow::Error,
}

impl std::fmt::Display for PostRenameSyncError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "published file before directory fsync failed: {:#}",
            self.source
        )
    }
}

impl std::error::Error for PostRenameSyncError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.source.as_ref())
    }
}

/// Error returned when a compare-and-swap atomic exchange (`RENAME_EXCHANGE` /
/// `RENAME_SWAP`) detected concurrent modification of the destination AND the
/// undo exchange failed while our newly staged file may STILL remain live at
/// the target path. Callers can inspect `published_id` to perform guarded
/// rollback of the transaction-owned object without overwriting concurrent
/// edits (Round 73 P2-9).
#[derive(Debug)]
pub struct CasExchangeUndoError {
    pub published_id: Option<(u64, u64)>,
    pub displaced_recovery_path: PathBuf,
    /// True when the undo was triggered by a confirmed concurrent modification
    /// (so `displaced_recovery_path` holds an external edit that must remain
    /// preserved); false when triggered by a transient verification I/O error.
    pub was_concurrent_modification: bool,
    pub detail: String,
}

impl std::fmt::Display for CasExchangeUndoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.detail)
    }
}

impl std::error::Error for CasExchangeUndoError {}

/// Deterministic size-limit failure from bounded FD-pinned child reads,
/// carrying the observed Unix `(dev, ino)` identity for callers that need to
/// identify the oversized entry.
#[derive(Debug, Clone)]
pub struct ChildFileTooLargeError {
    pub path: PathBuf,
    pub max_bytes: u64,
    pub observed_bytes: u64,
    pub file_id: Option<(u64, u64)>,
}

impl std::fmt::Display for ChildFileTooLargeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} is {} bytes, exceeding the {}-byte limit",
            self.path.display(),
            self.observed_bytes,
            self.max_bytes
        )
    }
}

impl std::error::Error for ChildFileTooLargeError {}

/// Deterministic per-entry failure returned by pinned child file openers when
/// an existing entry is not a regular file (e.g. symlink, FIFO, socket,
/// directory), allowing queue processors to skip/warn on the entry without
/// starving later entries while still propagating directory-identity errors
/// (Round 71 P2-7).
#[derive(Debug, Clone)]
pub struct NonRegularChildFileError {
    pub path: PathBuf,
    pub detail: String,
}

impl std::fmt::Display for NonRegularChildFileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} is not a regular file ({})",
            self.path.display(),
            self.detail
        )
    }
}

impl std::error::Error for NonRegularChildFileError {}

/// Deterministic per-entry failure returned by pinned child file operations
/// when a single-component filename is invalid on the current platform
/// (e.g. contains NUL or a path separator), allowing queue processors to skip
/// unsupported entries cleanly without starving later valid messages
/// (Round 72 P2-5).
#[derive(Debug, Clone)]
pub struct InvalidChildFileNameError {
    pub name: String,
}

impl std::fmt::Display for InvalidChildFileNameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "invalid single-component child file name '{}'",
            self.name
        )
    }
}

impl std::error::Error for InvalidChildFileNameError {}

/// Validate that `name` is a single filename component on the current OS
/// (allowing literal backslashes on Unix where `\` is a valid filename byte,
/// while rejecting `/` and `\0`, and also rejecting `\` on non-Unix)
/// (Round 72 P2-5).
pub fn validate_single_component_name(name: &str) -> Result<()> {
    #[cfg(unix)]
    let invalid =
        name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\0');
    #[cfg(not(unix))]
    let invalid = name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0');
    if invalid {
        return Err(anyhow::Error::new(InvalidChildFileNameError {
            name: name.to_string(),
        }));
    }
    Ok(())
}

static PINNED_ISO_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Generate a short (`<= 34` bytes), process-wide unique staging filename using
/// a monotonic atomic counter AND a random UUIDv4 suffix so rapid multi-file
/// rollbacks or concurrent writes can NEVER collide (Round 72 P2-13).
#[cfg(unix)]
fn next_unique_stage_name(prefix: &str) -> String {
    let seq = PINNED_ISO_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let rand_hex: String = uuid::Uuid::new_v4()
        .simple()
        .to_string()
        .chars()
        .take(8)
        .collect();
    format!(".{prefix}.{:x}.{seq:x}.{rand_hex}", std::process::id())
}

/// Atomically create a brand-new staging file (`O_CREAT | O_EXCL | O_NOFOLLOW`)
/// inside `dir_fd`, retrying on `AlreadyExists` with fresh monotonic + UUID
/// suffixes (Round 72 P2-13).
#[cfg(unix)]
fn open_exclusive_staged_file(
    dir_fd: i32,
    prefix: &str,
    mode: u32,
) -> std::io::Result<(String, std::ffi::CString, std::fs::File)> {
    use std::ffi::CString;
    use std::os::unix::io::FromRawFd;

    let mut last_err = std::io::Error::new(std::io::ErrorKind::AlreadyExists, "staging collision");
    for _ in 0..32u32 {
        let name = next_unique_stage_name(prefix);
        let c_name = CString::new(name.as_str()).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid staging name")
        })?;
        let raw_fd = unsafe {
            libc::openat(
                dir_fd,
                c_name.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                (mode & 0o777) as libc::c_uint,
            )
        };
        if raw_fd >= 0 {
            let file = unsafe { std::fs::File::from_raw_fd(raw_fd) };
            return Ok((name, c_name, file));
        }
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::AlreadyExists {
            last_err = err;
            continue;
        }
        return Err(err);
    }
    Err(last_err)
}

#[cfg(all(unix, test))]
type AfterRollbackExchangeHook = Box<dyn FnOnce(&Path)>;

#[cfg(all(unix, test))]
type BeforePinnedRenameHook = Box<dyn FnOnce(&Path, &str)>;

#[cfg(all(unix, test))]
thread_local! {
    pub(crate) static TEST_AFTER_ROLLBACK_EXCHANGE_HOOK: std::cell::RefCell<
        Option<AfterRollbackExchangeHook>,
    > = const { std::cell::RefCell::new(None) };
    pub(crate) static TEST_FORCE_DISPLACED_VERIFY_EIO: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    pub(crate) static TEST_FORCE_STAGED_UNLINK_EIO: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    pub(crate) static TEST_BEFORE_HARDLINK_ROLLBACK_HOOK: std::cell::RefCell<
        Option<Box<dyn FnOnce()>>,
    > = const { std::cell::RefCell::new(None) };
    pub(crate) static TEST_REMOVE_CAS_TMP_BEFORE_EXCHANGE: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    pub(crate) static TEST_FORCE_EXCHANGE_UNDO_EIO: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    pub(crate) static TEST_FORCE_ROLLBACK_PUBLISH_EIO: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    pub(crate) static TEST_FORCE_POST_RENAME_SYNC_EIO: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    /// When set, the next post-rename directory sync on a `.cryo-displaced-*`
    /// write-ahead journal fails with EIO (Round 83 P2-1).
    pub(crate) static TEST_FORCE_JOURNAL_SYNC_EIO: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    pub(crate) static TEST_BEFORE_PINNED_RENAME_HOOK: std::cell::RefCell<
        Option<BeforePinnedRenameHook>,
    > = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
type StartupTimerHook = Box<dyn FnOnce(&Path)>;

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_BEFORE_START_TIMER_SNAPSHOT: std::cell::RefCell<Option<StartupTimerHook>> =
        const { std::cell::RefCell::new(None) };
    pub(crate) static TEST_BEFORE_START_TIMER_ROLLBACK: std::cell::RefCell<Option<StartupTimerHook>> =
        const { std::cell::RefCell::new(None) };
    pub(crate) static TEST_BEFORE_CLEAN_STAGING_HOOK: std::cell::RefCell<Option<StartupTimerHook>> =
        const { std::cell::RefCell::new(None) };
    pub(crate) static TEST_BEFORE_CLEAN_DETACH_HOOK: std::cell::RefCell<Option<StartupTimerHook>> =
        const { std::cell::RefCell::new(None) };
    pub(crate) static TEST_BEFORE_ARCHIVE_DETACH_HOOK: std::cell::RefCell<Option<StartupTimerHook>> =
        const { std::cell::RefCell::new(None) };
    pub(crate) static TEST_BEFORE_RENAME_CHILD_HOOK: std::cell::RefCell<Option<StartupTimerHook>> =
        const { std::cell::RefCell::new(None) };
    pub(crate) static TEST_FORCE_LIST_DIR_EIO: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    pub(crate) static TEST_FORCE_NEXT_PIN_VERIFY_EIO: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(crate) static TEST_FORCE_PIN_VERIFY_EIO_FOR_PATH: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<(PathBuf, String), usize>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

#[cfg(all(test, unix))]
pub(crate) static TEST_FORCE_POST_RENAME_SYNC_EIO_FOR_DIR: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<PathBuf, usize>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

fn run_post_rename_sync(
    pin: &ChamberDirPin,
    file_name: &str,
    sync_fn: &dyn Fn(&ChamberDirPin) -> Result<()>,
) -> Result<()> {
    #[cfg(all(test, unix))]
    {
        if file_name.starts_with(".cryo-displaced-") || file_name.starts_with(".cryo-restore-") {
            if TEST_FORCE_JOURNAL_SYNC_EIO.with(|f| f.replace(false)) {
                return Err(anyhow::Error::from(std::io::Error::from_raw_os_error(
                    libc::EIO,
                )));
            }
        } else if TEST_FORCE_POST_RENAME_SYNC_EIO.with(|f| f.replace(false)) {
            return Err(anyhow::Error::from(std::io::Error::from_raw_os_error(
                libc::EIO,
            )));
        } else if let Ok(mut map) = TEST_FORCE_POST_RENAME_SYNC_EIO_FOR_DIR.lock() {
            if let Some(remaining) = map.get_mut(&pin.canonical) {
                if *remaining > 0 {
                    *remaining -= 1;
                    if *remaining == 0 {
                        map.remove(&pin.canonical);
                    }
                    return Err(anyhow::Error::from(std::io::Error::from_raw_os_error(
                        libc::EIO,
                    )));
                }
            }
        }
    }
    #[cfg(not(all(test, unix)))]
    let _ = file_name;
    sync_fn(pin)
}

/// Move a file ALREADY under our exclusive staging control (such as a newly
/// staged temp file or an item inside an exclusively created `.cryo-*`
/// isolation directory) to `to_fd/to` strictly without replacing an existing
/// destination. NEVER invoke this on a live shared source path: use
/// [`IsolatedLiveChild::isolate`] to atomically capture live sources first
/// (Round 71 P2-13).
#[cfg(unix)]
fn noreplace_move_staged(
    from_fd: i32,
    from: &std::ffi::CString,
    to_fd: i32,
    to: &std::ffi::CString,
) -> std::io::Result<()> {
    match crate::persistence::renameat_dir_noreplace_between(from_fd, from, to_fd, to) {
        Ok(()) => Ok(()),
        Err(e)
            if matches!(
                e.raw_os_error(),
                Some(libc::ENOSYS) | Some(libc::EINVAL) | Some(libc::EOPNOTSUPP)
            ) =>
        {
            link_then_unlink_staged(from_fd, from, to_fd, to)
        }
        Err(e) => Err(e),
    }
}

/// Restore an isolated file strictly without overwriting a concurrent writer.
/// Falls back to `linkat` + `unlinkat` (without triggering the staged-unlink
/// test fault) when `renameat_dir_noreplace_between` is unsupported.
#[cfg(unix)]
fn restore_isolated_noreplace(
    iso: &IsolatedLiveChild,
    to_fd: i32,
    to: &std::ffi::CString,
) -> std::io::Result<()> {
    match crate::persistence::renameat_dir_noreplace_between(iso.dir_fd(), iso.c_item(), to_fd, to)
    {
        Ok(()) => Ok(()),
        Err(e)
            if matches!(
                e.raw_os_error(),
                Some(libc::ENOSYS) | Some(libc::EINVAL) | Some(libc::EOPNOTSUPP)
            ) =>
        {
            if unsafe { libc::linkat(iso.dir_fd(), iso.c_item().as_ptr(), to_fd, to.as_ptr(), 0) }
                != 0
            {
                return Err(std::io::Error::last_os_error());
            }
            if unsafe { libc::unlinkat(iso.dir_fd(), iso.c_item().as_ptr(), 0) } != 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() != std::io::ErrorKind::NotFound {
                    return Err(err);
                }
            }
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// Hard-link publication fallback for filesystems without no-replace rename.
/// The staged source unlink is CHECKED: if it fails, the destination is
/// atomically isolated BEFORE verifying it still refers to the same inode as
/// the staged source, eliminating the check-to-unlink TOCTOU race and
/// restoring any concurrently written replacement without overwriting newer
/// writes (Round 75 P2-4, Round 77 P3-4).
#[cfg(unix)]
fn link_then_unlink_staged(
    from_fd: i32,
    from: &std::ffi::CString,
    to_fd: i32,
    to: &std::ffi::CString,
) -> std::io::Result<()> {
    if unsafe { libc::linkat(from_fd, from.as_ptr(), to_fd, to.as_ptr(), 0) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    #[cfg(test)]
    let force_unlink_error = TEST_FORCE_STAGED_UNLINK_EIO.with(|fault| fault.replace(false));
    #[cfg(not(test))]
    let force_unlink_error = false;
    let unlink_err = if force_unlink_error {
        std::io::Error::from_raw_os_error(libc::EIO)
    } else if unsafe { libc::unlinkat(from_fd, from.as_ptr(), 0) } == 0 {
        return Ok(());
    } else {
        std::io::Error::last_os_error()
    };
    if unlink_err.kind() == std::io::ErrorKind::NotFound {
        return Ok(());
    }
    let mut st_from: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe {
        libc::fstatat(
            from_fd,
            from.as_ptr(),
            &mut st_from,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        return Err(unlink_err);
    }
    #[cfg(test)]
    if let Some(hook) = TEST_BEFORE_HARDLINK_ROLLBACK_HOOK.with(|cell| cell.borrow_mut().take()) {
        hook();
    }
    let iso = match IsolatedLiveChild::isolate(to_fd, to, to_fd, "cryo-hlrb") {
        Ok(iso) => iso,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(unlink_err),
        Err(rb) => {
            return Err(std::io::Error::new(
                unlink_err.kind(),
                format!(
                    "hard-link move left both source and destination links (source unlink: {unlink_err}; isolate rollback: {rb})"
                ),
            ));
        }
    };
    let mut st_iso: libc::stat = unsafe { std::mem::zeroed() };
    let same_inode = unsafe {
        libc::fstatat(
            iso.dir_fd(),
            iso.c_item().as_ptr(),
            &mut st_iso,
            libc::AT_SYMLINK_NOFOLLOW,
        ) == 0
    } && st_from.st_dev == st_iso.st_dev
        && st_from.st_ino == st_iso.st_ino;
    if same_inode {
        iso.remove_item_and_dir();
        return Err(unlink_err);
    }
    // Another writer replaced `to` before rollback isolated it. Restore the
    // displaced replacement without overwriting any newer writer.
    if let Err(restore_err) = restore_isolated_noreplace(&iso, to_fd, to) {
        return Err(std::io::Error::new(
            unlink_err.kind(),
            format!(
                "hard-link rollback isolated a concurrent replacement and failed to restore it ({restore_err}); preserved in {} (source unlink: {unlink_err})",
                iso.dir_name
            ),
        ));
    }
    let _ = iso.remove_empty_dir();
    Err(unlink_err)
}

pub(crate) const CAS_ISO_PREFIX: &str = ".cryo-cas-iso-";

/// Deterministic sibling isolation directory name used by the `ENOSYS` CAS
/// fallback so readers can distinguish an interrupted replacement from genuine
/// file absence and locked recovery can restore the original (Round 80 P2-4).
#[doc(hidden)]
pub fn cas_isolation_dir_name(file_name: &str) -> String {
    format!("{CAS_ISO_PREFIX}{file_name}")
}

/// Atomically isolated live child entry captured inside a brand-new exclusive
/// `0o700` staging directory via a single kernel `renameat` (NEVER `linkat` +
/// `unlinkat` on a live source, so a concurrent replacement can NEVER be
/// unlinked without being captured) (Round 71 P2-13).
#[cfg(unix)]
struct IsolatedLiveChild {
    parent_fd: i32,
    dir_name: String,
    c_dir_name: std::ffi::CString,
    dir_file: std::fs::File,
    c_item: std::ffi::CString,
}

#[cfg(unix)]
impl IsolatedLiveChild {
    fn isolate_deterministic(
        src_fd: i32,
        c_name: &std::ffi::CString,
        dst_parent_fd: i32,
        dir_name: &str,
    ) -> std::io::Result<Self> {
        use std::ffi::CString;
        use std::os::unix::io::{AsRawFd, FromRawFd};

        let c_item = CString::new("item").expect("static item name");
        let c_dir_name = CString::new(dir_name).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid isolation dir")
        })?;
        if unsafe { libc::mkdirat(dst_parent_fd, c_dir_name.as_ptr(), 0o700) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        let iso_raw_fd = unsafe {
            libc::openat(
                dst_parent_fd,
                c_dir_name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if iso_raw_fd < 0 {
            let err = std::io::Error::last_os_error();
            unsafe {
                let _ = libc::unlinkat(dst_parent_fd, c_dir_name.as_ptr(), libc::AT_REMOVEDIR);
            }
            return Err(err);
        }
        let dir_file = unsafe { std::fs::File::from_raw_fd(iso_raw_fd) };
        if unsafe {
            libc::renameat(
                src_fd,
                c_name.as_ptr(),
                dir_file.as_raw_fd(),
                c_item.as_ptr(),
            )
        } != 0
        {
            let err = std::io::Error::last_os_error();
            drop(dir_file);
            unsafe {
                let _ = libc::unlinkat(dst_parent_fd, c_dir_name.as_ptr(), libc::AT_REMOVEDIR);
            }
            return Err(err);
        }
        let _ = dir_file.sync_all();
        Ok(Self {
            parent_fd: dst_parent_fd,
            dir_name: dir_name.to_string(),
            c_dir_name,
            dir_file,
            c_item,
        })
    }

    fn isolate(
        src_fd: i32,
        c_name: &std::ffi::CString,
        dst_parent_fd: i32,
        prefix: &str,
    ) -> std::io::Result<Self> {
        use std::ffi::CString;
        use std::os::unix::io::{AsRawFd, FromRawFd};

        let c_item = CString::new("item").expect("static item name");
        let mut created = None;
        let mut last_err =
            std::io::Error::new(std::io::ErrorKind::AlreadyExists, "isolation dir collision");
        for _ in 0..32u32 {
            let seq = PINNED_ISO_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let full_tag = uuid::Uuid::new_v4().simple().to_string();
            let dir_name = format!(".{prefix}.{:x}.{seq:x}.{full_tag}", std::process::id());
            let c_dir_name = CString::new(dir_name.as_str()).map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid isolation dir")
            })?;
            if unsafe { libc::mkdirat(dst_parent_fd, c_dir_name.as_ptr(), 0o700) } == 0 {
                created = Some((dir_name, c_dir_name));
                break;
            }
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::AlreadyExists {
                last_err = err;
                continue;
            }
            return Err(err);
        }
        let Some((dir_name, c_dir_name)) = created else {
            return Err(last_err);
        };
        let iso_raw_fd = unsafe {
            libc::openat(
                dst_parent_fd,
                c_dir_name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if iso_raw_fd < 0 {
            let err = std::io::Error::last_os_error();
            unsafe {
                let _ = libc::unlinkat(dst_parent_fd, c_dir_name.as_ptr(), libc::AT_REMOVEDIR);
            }
            return Err(err);
        }
        let dir_file = unsafe { std::fs::File::from_raw_fd(iso_raw_fd) };
        // Single atomic POSIX `renameat` into our newly created empty private
        // directory: guaranteed never to overwrite any existing entry AND
        // guaranteed to capture whichever exact inode occupied `src_fd/c_name`
        // without any link-then-unlink race window.
        if unsafe {
            libc::renameat(
                src_fd,
                c_name.as_ptr(),
                dir_file.as_raw_fd(),
                c_item.as_ptr(),
            )
        } != 0
        {
            let err = std::io::Error::last_os_error();
            drop(dir_file);
            unsafe {
                let _ = libc::unlinkat(dst_parent_fd, c_dir_name.as_ptr(), libc::AT_REMOVEDIR);
            }
            return Err(err);
        }
        Ok(Self {
            parent_fd: dst_parent_fd,
            dir_name,
            c_dir_name,
            dir_file,
            c_item,
        })
    }

    fn dir_fd(&self) -> i32 {
        use std::os::unix::io::AsRawFd;
        self.dir_file.as_raw_fd()
    }

    fn c_item(&self) -> &std::ffi::CString {
        &self.c_item
    }

    fn recovery_path(&self, dst_parent_canonical: &Path) -> PathBuf {
        dst_parent_canonical.join(&self.dir_name).join("item")
    }

    fn remove_empty_dir(&self) -> std::io::Result<()> {
        if unsafe { libc::unlinkat(self.parent_fd, self.c_dir_name.as_ptr(), libc::AT_REMOVEDIR) }
            != 0
        {
            let err = std::io::Error::last_os_error();
            if err.kind() != std::io::ErrorKind::NotFound {
                return Err(err);
            }
        }
        Ok(())
    }

    fn remove_item_and_dir(&self) {
        unsafe {
            let _ = libc::unlinkat(self.dir_fd(), self.c_item.as_ptr(), 0);
            let _ = libc::unlinkat(self.parent_fd, self.c_dir_name.as_ptr(), libc::AT_REMOVEDIR);
        }
    }
}

#[cfg(all(unix, test))]
type BeforeDetachRenameHook = Box<dyn FnOnce(&Path, &std::ffi::OsStr)>;

#[cfg(all(unix, test))]
thread_local! {
    pub(crate) static TEST_BEFORE_DETACH_RENAME_HOOK: std::cell::RefCell<
        Option<BeforeDetachRenameHook>,
    > = const { std::cell::RefCell::new(None) };
}

#[cfg(all(unix, test))]
type BeforePinnedRenameSendHook = Box<dyn FnOnce(&Path, &str) + Send>;

#[cfg(all(unix, test))]
pub(crate) static TEST_BEFORE_PINNED_RENAME_HOOKS_FOR_PATH: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<(PathBuf, String), BeforePinnedRenameSendHook>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

pub(crate) type ChildFilePrefixWithId = (Vec<u8>, Option<(u64, u64)>);

#[cfg(unix)]
const DELETION_TOMBSTONE_PREFIX: &str = ".cryo-del-";

#[cfg(unix)]
#[derive(serde::Serialize, serde::Deserialize)]
struct DeletionTombstoneTx {
    tombstone: String,
    dev: u64,
    ino: u64,
}

/// Active managed-deletion tombstone returned by [`ChamberDirPin::detach_owned_child_dir`].
/// Keeps an exclusive non-blocking `flock` on `.cryo-del-<uuid>.json` for the
/// lifetime of the detach+drain transaction so concurrent workspace discovery
/// never races an in-progress deletion while crashed or blocked deletions are
/// automatically reaped once the guard drops (Round 85 P2-3).
#[cfg(unix)]
pub(crate) struct DetachedTombstone {
    pub(crate) name: String,
    _tx_lock: std::fs::File,
}

impl ChamberDirPin {
    pub fn capture(dir: &Path) -> Result<Self> {
        let canonical = dir.canonicalize().with_context(|| {
            format!(
                "chamber directory {} does not exist or cannot be resolved",
                dir.display()
            )
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let dir_file = open_dir_fd_no_follow(&canonical).with_context(|| {
                format!(
                    "failed to open canonical chamber directory {} without following symlinks",
                    canonical.display()
                )
            })?;
            let fd_meta = dir_file.metadata().with_context(|| {
                format!(
                    "failed to inspect canonical chamber directory {}",
                    canonical.display()
                )
            })?;
            if !fd_meta.is_dir() {
                anyhow::bail!(
                    "chamber path {} is not a real directory",
                    canonical.display()
                );
            }
            let path_meta = std::fs::symlink_metadata(&canonical).with_context(|| {
                format!(
                    "failed to verify canonical chamber directory {}",
                    canonical.display()
                )
            })?;
            if path_meta.file_type().is_symlink()
                || !path_meta.is_dir()
                || path_meta.dev() != fd_meta.dev()
                || path_meta.ino() != fd_meta.ino()
            {
                anyhow::bail!(
                    "chamber path {} changed while capturing directory identity",
                    canonical.display()
                );
            }
            Ok(Self {
                orig_dir: dir.to_path_buf(),
                canonical,
                dev: fd_meta.dev(),
                ino: fd_meta.ino(),
                dir_fd: std::sync::Arc::new(dir_file),
            })
        }
        #[cfg(not(unix))]
        {
            let meta = std::fs::symlink_metadata(&canonical).with_context(|| {
                format!(
                    "failed to inspect canonical chamber directory {}",
                    canonical.display()
                )
            })?;
            if meta.file_type().is_symlink() || !meta.is_dir() {
                anyhow::bail!(
                    "chamber path {} is not a real directory",
                    canonical.display()
                );
            }
            Ok(Self {
                orig_dir: dir.to_path_buf(),
                canonical,
            })
        }
    }

    /// Capture a pinned directory handle WITHOUT following a symlink at `dir`
    /// itself (rejecting any symlink replacement of a previously recorded path).
    pub(crate) fn capture_nofollow(dir: &Path) -> Result<Self> {
        let lmeta = std::fs::symlink_metadata(dir).with_context(|| {
            format!(
                "directory {} does not exist or cannot be inspected",
                dir.display()
            )
        })?;
        if lmeta.file_type().is_symlink() || !lmeta.file_type().is_dir() {
            anyhow::bail!("refusing symlink or non-directory at {}", dir.display());
        }
        let pin = Self::capture(dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if pin.dev != lmeta.dev() || pin.ino != lmeta.ino() {
                anyhow::bail!(
                    "directory {} changed identity during capture",
                    dir.display()
                );
            }
        }
        Ok(pin)
    }

    /// Descriptor-relative, atomic **no-replace** file publication strictly
    /// anchored to THIS pinned directory's open FD:
    /// - Stages temp file via `openat(dir_fd, O_WRONLY|O_CREAT|O_EXCL|O_NOFOLLOW|O_CLOEXEC)`
    ///   with explicit `fchmod(mode)`, writes `bytes`, and calls `sync_all()`.
    /// - Publishes via `linkat(dir_fd, tmp, dir_fd, dst, 0)` (atomically failing
    ///   with `EEXIST` rather than overwriting any existing or concurrent file)
    ///   and cleans up `tmp` via `unlinkat(dir_fd, tmp, 0)`.
    /// - If `EEXIST`: opens existing `file_name` via `openat(O_NOFOLLOW)`,
    ///   verifies exact byte equivalence, and calls `sync_all()` on the existing
    ///   file AND `sync_dir()` so durable publication is guaranteed before any
    ///   caller removes a source file.
    pub(crate) fn publish_child_file_no_replace_verified(
        &self,
        file_name: &str,
        bytes: &[u8],
        mode: u32,
    ) -> Result<()> {
        validate_single_component_name(file_name)?;
        #[cfg(unix)]
        {
            use std::ffi::CString;
            use std::io::{Read, Write};
            use std::os::unix::fs::PermissionsExt;
            use std::os::unix::io::{AsRawFd, FromRawFd};

            let dir_fd = self.dir_fd.as_raw_fd();
            let tmp_name = format!(
                ".mig-tmp-{}",
                &uuid::Uuid::new_v4().simple().to_string()[..12]
            );
            let c_tmp = CString::new(tmp_name.as_str())?;
            let c_dst = CString::new(file_name)?;

            let tmp_fd = unsafe {
                libc::openat(
                    dir_fd,
                    c_tmp.as_ptr(),
                    libc::O_WRONLY
                        | libc::O_CREAT
                        | libc::O_EXCL
                        | libc::O_NOFOLLOW
                        | libc::O_CLOEXEC,
                    mode as libc::mode_t,
                )
            };
            if tmp_fd < 0 {
                return Err(std::io::Error::last_os_error()).with_context(|| {
                    format!("failed staging temp file in {}", self.canonical.display())
                });
            }
            let mut tmp_file = unsafe { std::fs::File::from_raw_fd(tmp_fd) };
            let stage_res = (|| -> Result<()> {
                tmp_file.set_permissions(std::fs::Permissions::from_mode(mode))?;
                tmp_file.write_all(bytes)?;
                tmp_file.sync_all()?;
                Ok(())
            })();
            drop(tmp_file);
            if let Err(err) = stage_res {
                unsafe {
                    libc::unlinkat(dir_fd, c_tmp.as_ptr(), 0);
                }
                return Err(err).with_context(|| {
                    format!(
                        "failed writing/syncing staged file in {}",
                        self.canonical.display()
                    )
                });
            }

            let link_rc =
                unsafe { libc::linkat(dir_fd, c_tmp.as_ptr(), dir_fd, c_dst.as_ptr(), 0) };
            let link_err = if link_rc != 0 {
                Some(std::io::Error::last_os_error())
            } else {
                None
            };
            unsafe {
                libc::unlinkat(dir_fd, c_tmp.as_ptr(), 0);
            }

            match link_err {
                None => {
                    self.sync_dir()?;
                    Ok(())
                }
                Some(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    let Some(mut existing) = self.open_regular_child_file(file_name)? else {
                        anyhow::bail!(
                            "destination conflict: {}/{file_name} disappeared concurrently",
                            self.canonical.display()
                        );
                    };
                    let mut existing_bytes = Vec::new();
                    existing.read_to_end(&mut existing_bytes)?;
                    if existing_bytes != bytes {
                        anyhow::bail!(
                            "destination conflict: {}/{file_name} already exists with different content",
                            self.canonical.display()
                        );
                    }
                    // Ensure an existing destination from a prior crashed pass is
                    // durably synced before the caller removes any source file.
                    existing.sync_all()?;
                    self.sync_dir()?;
                    Ok(())
                }
                Some(err) => Err(err).with_context(|| {
                    format!(
                        "failed descriptor-relative no-replace publication of {}/{file_name}",
                        self.canonical.display()
                    )
                }),
            }
        }
        #[cfg(not(unix))]
        {
            let _ = mode;
            let dst = self.canonical.join(file_name);
            let tmp = self.canonical.join(format!(
                ".mig-tmp-{}",
                &uuid::Uuid::new_v4().simple().to_string()[..12]
            ));
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp)?;
            use std::io::Write;
            f.write_all(bytes)?;
            f.sync_all()?;
            drop(f);
            let res = std::fs::hard_link(&tmp, &dst);
            let _ = std::fs::remove_file(&tmp);
            match res {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let existing = std::fs::read(&dst)?;
                    if existing == bytes {
                        Ok(())
                    } else {
                        anyhow::bail!("destination conflict at {}", dst.display());
                    }
                }
                Err(e) => Err(e.into()),
            }
        }
    }

    /// Return the pinned Unix `(dev, ino)` directory identity (`None` on non-Unix).
    pub fn dir_id(&self) -> Option<(u64, u64)> {
        #[cfg(unix)]
        {
            Some((self.dev, self.ino))
        }
        #[cfg(not(unix))]
        {
            None
        }
    }

    /// Return `Ok(true)` iff single-component child `name` directly under THIS
    /// pinned directory exists and is a regular file (without following
    /// symlinks), `Ok(false)` if absent or non-regular, and `Err` on real I/O
    /// errors.
    pub fn child_is_regular_file(&self, name: &str) -> Result<bool> {
        validate_single_component_name(name)?;
        #[cfg(unix)]
        {
            use std::ffi::CString;
            use std::os::unix::io::AsRawFd;

            let c_name = CString::new(name)?;
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            if unsafe {
                libc::fstatat(
                    self.dir_fd.as_raw_fd(),
                    c_name.as_ptr(),
                    &mut st,
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            } != 0
            {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::NotFound {
                    return Ok(false);
                }
                return Err(err).with_context(|| {
                    format!("failed to stat {}", self.canonical.join(name).display())
                });
            }
            Ok((st.st_mode & libc::S_IFMT) == libc::S_IFREG)
        }
        #[cfg(not(unix))]
        {
            self.verify("checking pinned child regular file")?;
            match std::fs::symlink_metadata(self.canonical.join(name)) {
                Ok(m) => Ok(m.file_type().is_file()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
                Err(e) => Err(e.into()),
            }
        }
    }

    /// Return the byte length of single-component regular child `name` directly
    /// under THIS pinned directory via `fstatat(AT_SYMLINK_NOFOLLOW)` without
    /// reading file contents into RAM (`Ok(None)` if absent) (Round 79 P3-3).
    pub fn child_regular_file_len(&self, name: &str) -> Result<Option<u64>> {
        validate_single_component_name(name)?;
        #[cfg(unix)]
        {
            use std::ffi::CString;
            use std::os::unix::io::AsRawFd;

            let c_name = CString::new(name)?;
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            if unsafe {
                libc::fstatat(
                    self.dir_fd.as_raw_fd(),
                    c_name.as_ptr(),
                    &mut st,
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            } != 0
            {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::NotFound {
                    return Ok(None);
                }
                return Err(err).with_context(|| {
                    format!("failed to stat {}", self.canonical.join(name).display())
                });
            }
            if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
                anyhow::bail!(
                    "{} is not a regular file",
                    self.canonical.join(name).display()
                );
            }
            Ok(Some(st.st_size.max(0) as u64))
        }
        #[cfg(not(unix))]
        {
            self.verify("checking pinned child length")?;
            match std::fs::symlink_metadata(self.canonical.join(name)) {
                Ok(m) if m.file_type().is_file() => Ok(Some(m.len())),
                Ok(_) => anyhow::bail!(
                    "{} is not a regular file",
                    self.canonical.join(name).display()
                ),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e.into()),
            }
        }
    }

    /// Fallible, descriptor-relative recursive sum of regular file lengths under
    /// THIS pinned directory (ignoring symlinks, failing closed on I/O errors
    /// or subdirectories deeper than `max_depth`) (Round 79 P3-3).
    pub fn total_regular_bytes_recursive(&self, max_depth: usize) -> Result<u64> {
        self.verify("before scanning pinned directory quota")?;
        #[cfg(unix)]
        if crate::persistence::clear_errno_for_readdir() {
            use std::ffi::CStr;
            use std::os::unix::io::AsRawFd;

            let dir_fd = self.dir_fd.as_raw_fd();
            let dup_fd = unsafe {
                libc::openat(
                    dir_fd,
                    c".".as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
                )
            };
            if dup_fd < 0 {
                return Err(std::io::Error::last_os_error()).with_context(|| {
                    format!("failed to read directory {}", self.canonical.display())
                });
            }
            let dirp = unsafe { libc::fdopendir(dup_fd) };
            if dirp.is_null() {
                let err = std::io::Error::last_os_error();
                unsafe {
                    libc::close(dup_fd);
                }
                return Err(err).with_context(|| {
                    format!("failed to read directory {}", self.canonical.display())
                });
            }
            struct DirHandle(*mut libc::DIR);
            impl Drop for DirHandle {
                fn drop(&mut self) {
                    unsafe {
                        libc::closedir(self.0);
                    }
                }
            }
            let handle = DirHandle(dirp);
            let mut total = 0u64;
            loop {
                let _ = crate::persistence::clear_errno_for_readdir();
                let ent = unsafe { libc::readdir(handle.0) };
                if ent.is_null() {
                    let err = std::io::Error::last_os_error();
                    if err.raw_os_error().unwrap_or(0) != 0 {
                        return Err(err).with_context(|| {
                            format!(
                                "failed while scanning directory {}",
                                self.canonical.display()
                            )
                        });
                    }
                    break;
                }
                let raw_c = unsafe { CStr::from_ptr((*ent).d_name.as_ptr()) };
                let bytes = raw_c.to_bytes();
                if bytes == b"." || bytes == b".." {
                    continue;
                }
                let mut st: libc::stat = unsafe { std::mem::zeroed() };
                if unsafe {
                    libc::fstatat(dir_fd, raw_c.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW)
                } != 0
                {
                    let err = std::io::Error::last_os_error();
                    if err.kind() == std::io::ErrorKind::NotFound {
                        continue;
                    }
                    return Err(err).with_context(|| {
                        format!("failed to stat child in {}", self.canonical.display())
                    });
                }
                match st.st_mode & libc::S_IFMT {
                    libc::S_IFLNK => continue,
                    libc::S_IFREG => {
                        total = total.saturating_add(st.st_size.max(0) as u64);
                    }
                    libc::S_IFDIR => {
                        if max_depth == 0 {
                            anyhow::bail!(
                                "directory nesting limit exceeded under {}",
                                self.canonical.display()
                            );
                        }
                        let name = std::str::from_utf8(bytes).with_context(|| {
                            format!(
                                "non-UTF-8 subdirectory name under {}",
                                self.canonical.display()
                            )
                        })?;
                        if let Some(child_pin) = self.open_existing_child_dir_pin(name)? {
                            total = total.saturating_add(
                                child_pin.total_regular_bytes_recursive(max_depth - 1)?,
                            );
                        }
                    }
                    _ => {}
                }
            }
            return Ok(total);
        }
        let mut total = 0u64;
        for entry_res in std::fs::read_dir(&self.canonical)
            .with_context(|| format!("failed to read directory {}", self.canonical.display()))?
        {
            let entry = entry_res.with_context(|| {
                format!(
                    "failed while scanning directory {}",
                    self.canonical.display()
                )
            })?;
            let ft = entry
                .file_type()
                .with_context(|| format!("failed to inspect {}", entry.path().display()))?;
            if ft.is_symlink() {
                continue;
            }
            if ft.is_file() {
                let meta = entry
                    .metadata()
                    .with_context(|| format!("failed to stat {}", entry.path().display()))?;
                total = total.saturating_add(meta.len());
            } else if ft.is_dir() {
                if max_depth == 0 {
                    anyhow::bail!(
                        "directory nesting limit exceeded under {}",
                        self.canonical.display()
                    );
                }
                let name = entry
                    .file_name()
                    .into_string()
                    .map_err(|_| anyhow::anyhow!("non-UTF-8 subdirectory name"))?;
                if let Some(child_pin) = self.open_existing_child_dir_pin(&name)? {
                    total = total
                        .saturating_add(child_pin.total_regular_bytes_recursive(max_depth - 1)?);
                }
            }
        }
        Ok(total)
    }

    /// Exclusively create child directory `name` anchored directly to this
    /// pinned parent directory's open FD (`mkdirat` + `openat(O_NOFOLLOW |
    /// O_DIRECTORY)` + empty-directory ownership proof), refusing to adopt any
    /// symlink or pre-existing directory substituted between creation and open
    /// (Round 63 P1-1).
    #[cfg(not(test))]
    pub(crate) fn create_exclusive_child(
        &self,
        name: &str,
    ) -> std::result::Result<Self, ExclusiveChildCreateError> {
        self.create_exclusive_child_inner(name, None)
    }

    #[cfg(test)]
    pub(crate) fn create_exclusive_child_with_hook(
        &self,
        name: &str,
        after_mkdir: Option<&dyn Fn(&Path)>,
    ) -> std::result::Result<Self, ExclusiveChildCreateError> {
        self.create_exclusive_child_inner(name, after_mkdir)
    }

    fn create_exclusive_child_inner(
        &self,
        name: &str,
        after_mkdir: Option<&dyn Fn(&Path)>,
    ) -> std::result::Result<Self, ExclusiveChildCreateError> {
        if let Err(e) = self.verify("before creating child chamber directory") {
            return Err(ExclusiveChildCreateError::Other(e));
        }
        if name.is_empty()
            || name == "."
            || name == ".."
            || name.contains('/')
            || name.contains('\\')
            || name.contains('\0')
        {
            return Err(ExclusiveChildCreateError::Other(anyhow::anyhow!(
                "invalid single-component child directory name '{name}'"
            )));
        }
        let child_path = self.canonical.join(name);

        #[cfg(unix)]
        {
            use std::ffi::CString;
            use std::os::unix::fs::MetadataExt;
            use std::os::unix::io::{AsRawFd, FromRawFd};

            let c_name = CString::new(name).map_err(|e| {
                ExclusiveChildCreateError::Other(anyhow::anyhow!("invalid child name: {e}"))
            })?;
            let parent_fd = self.dir_fd.as_raw_fd();

            // Create a uniquely named staging directory inside `parent_fd`,
            // retain its non-following FD and `(dev, ino)` BEFORE publication,
            // then atomically publish it to `c_name` via
            // `renameat_dir_noreplace` so even an empty replacement directory
            // swapped in after publication can NEVER be adopted as owned
            // (Round 64 P1-1).
            let mut staged: Option<(CString, std::fs::File, u64, u64)> = None;
            for _attempt in 0..32u32 {
                let seq = PINNED_ISO_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let rand_hex: String = uuid::Uuid::new_v4()
                    .simple()
                    .to_string()
                    .chars()
                    .take(8)
                    .collect();
                let tmp_str = format!(
                    ".cryo-chamber-tmp.{:x}.{seq:x}.{rand_hex}",
                    std::process::id(),
                );
                let Ok(c_tmp) = CString::new(tmp_str) else {
                    continue;
                };
                if unsafe { libc::mkdirat(parent_fd, c_tmp.as_ptr(), 0o777) } != 0 {
                    let err = std::io::Error::last_os_error();
                    if err.kind() == std::io::ErrorKind::AlreadyExists {
                        continue;
                    }
                    return Err(ExclusiveChildCreateError::Other(anyhow::anyhow!(
                        "failed to create staging directory for {}: {err}",
                        child_path.display()
                    )));
                }
                let raw_fd = unsafe {
                    libc::openat(
                        parent_fd,
                        c_tmp.as_ptr(),
                        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                    )
                };
                if raw_fd < 0 {
                    let err = std::io::Error::last_os_error();
                    unsafe {
                        let _ = libc::unlinkat(parent_fd, c_tmp.as_ptr(), libc::AT_REMOVEDIR);
                    }
                    return Err(ExclusiveChildCreateError::Other(anyhow::anyhow!(
                        "failed to open staging directory for {}: {err}",
                        child_path.display()
                    )));
                }
                let staged_file = unsafe { std::fs::File::from_raw_fd(raw_fd) };
                let fd_meta = match staged_file.metadata() {
                    Ok(m) => m,
                    Err(e) => {
                        drop(staged_file);
                        unsafe {
                            let _ = libc::unlinkat(parent_fd, c_tmp.as_ptr(), libc::AT_REMOVEDIR);
                        }
                        return Err(ExclusiveChildCreateError::Other(anyhow::anyhow!(
                            "failed to stat staging directory for {}: {e}",
                            child_path.display()
                        )));
                    }
                };
                if !fd_meta.is_dir()
                    || fd_meta.uid() != unsafe { libc::geteuid() }
                    || !crate::persistence::is_dir_fd_empty(&staged_file).unwrap_or(false)
                {
                    drop(staged_file);
                    unsafe {
                        let _ = libc::unlinkat(parent_fd, c_tmp.as_ptr(), libc::AT_REMOVEDIR);
                    }
                    return Err(ExclusiveChildCreateError::Other(anyhow::anyhow!(
                        "staging directory for {} failed ownership/emptiness verification; refusing to publish",
                        child_path.display()
                    )));
                }
                staged = Some((c_tmp, staged_file, fd_meta.dev(), fd_meta.ino()));
                break;
            }
            let Some((c_tmp, staged_file, staged_dev, staged_ino)) = staged else {
                return Err(ExclusiveChildCreateError::Other(anyhow::anyhow!(
                    "failed to allocate unique staging directory for {}",
                    child_path.display()
                )));
            };

            if let Err(err) = crate::persistence::renameat_dir_noreplace(parent_fd, &c_tmp, &c_name)
            {
                drop(staged_file);
                unsafe {
                    let _ = libc::unlinkat(parent_fd, c_tmp.as_ptr(), libc::AT_REMOVEDIR);
                }
                if err.kind() == std::io::ErrorKind::AlreadyExists
                    || err.raw_os_error() == Some(libc::ENOTEMPTY)
                {
                    return Err(ExclusiveChildCreateError::AlreadyExists);
                }
                return Err(ExclusiveChildCreateError::Other(anyhow::anyhow!(
                    "failed to publish directory {}: {err}",
                    child_path.display()
                )));
            }

            if let Some(hook) = after_mkdir {
                hook(&child_path);
            }

            if let Err(e) = self.verify("after publishing child chamber directory") {
                return Err(ExclusiveChildCreateError::Other(e));
            }
            // Confirm `c_name` under `parent_fd` STILL resolves (non-following)
            // to our exact pre-publication staged `(dev, ino)` identity; even
            // an empty replacement directory has a distinct inode because
            // `staged_file` holds our original inode open (Round 64 P1-1).
            let check_fd = unsafe {
                libc::openat(
                    parent_fd,
                    c_name.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if check_fd < 0 {
                let err = std::io::Error::last_os_error();
                return Err(ExclusiveChildCreateError::Other(anyhow::anyhow!(
                    "published chamber directory {} was replaced or became non-directory before ownership verification ({err}); refusing to adopt",
                    child_path.display()
                )));
            }
            let check_file = unsafe { std::fs::File::from_raw_fd(check_fd) };
            let check_meta = check_file.metadata().map_err(|e| {
                ExclusiveChildCreateError::Other(anyhow::anyhow!(
                    "failed to stat published child directory {}: {e}",
                    child_path.display()
                ))
            })?;
            if !check_meta.is_dir()
                || check_meta.dev() != staged_dev
                || check_meta.ino() != staged_ino
            {
                return Err(ExclusiveChildCreateError::Other(anyhow::anyhow!(
                    "published chamber directory {} changed identity before ownership pin completed; refusing to adopt replacement",
                    child_path.display()
                )));
            }
            let path_meta = std::fs::symlink_metadata(&child_path).map_err(|e| {
                ExclusiveChildCreateError::Other(anyhow::anyhow!(
                    "failed to verify created child directory {}: {e}",
                    child_path.display()
                ))
            })?;
            if path_meta.file_type().is_symlink()
                || !path_meta.is_dir()
                || path_meta.dev() != staged_dev
                || path_meta.ino() != staged_ino
            {
                return Err(ExclusiveChildCreateError::Other(anyhow::anyhow!(
                    "created chamber directory {} changed identity before ownership pin completed; refusing to adopt",
                    child_path.display()
                )));
            }
            drop(check_file);
            Ok(Self {
                orig_dir: child_path.clone(),
                canonical: child_path,
                dev: staged_dev,
                ino: staged_ino,
                dir_fd: std::sync::Arc::new(staged_file),
            })
        }

        #[cfg(not(unix))]
        {
            let _ = after_mkdir;
            match std::fs::create_dir(&child_path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    return Err(ExclusiveChildCreateError::AlreadyExists);
                }
                Err(e) => {
                    return Err(ExclusiveChildCreateError::Other(anyhow::anyhow!(
                        "failed to create directory {}: {e}",
                        child_path.display()
                    )));
                }
            }
            Self::capture(&child_path).map_err(ExclusiveChildCreateError::Other)
        }
    }

    /// Atomically detach an owned child directory to a unique hidden tombstone
    /// sibling under THIS pinned parent FD BEFORE draining it via
    /// [`Self::remove_owned_child_dir_all`]. Once detached, the original child
    /// pathname immediately returns `ENOENT`, so no concurrent reader or sweep
    /// referencing the old pathname can recreate `.cryo/` lock files inside it
    /// and cause `ENOTEMPTY` during final directory removal (Round 77 P2-4).
    /// Atomically detach an owned child directory into a sibling hidden
    /// tombstone name strictly relative to THIS pinned parent directory's open
    /// FD after confirming `(dev, ino)` matches `child_pin`, persisting a
    /// verified `.cryo-del-<uuid>.json` deletion transaction record so any
    /// interrupted or blocked drain remains recoverable across Hub refreshes.
    ///
    /// Requires POSITIVE post-rename `openat(O_DIRECTORY)` + `(dev, ino)`
    /// confirmation before returning `Ok(Some(tombstone))`; any failed reopen,
    /// non-directory replacement (`ENOTDIR`/`ELOOP`), or identity mismatch
    /// refuses cleanup and preserves both objects (Round 84 P2-12, Round 85
    /// P1-1, P2-3).
    #[cfg(unix)]
    pub(crate) fn detach_owned_child_dir(
        &self,
        child_pin: &Self,
        child_name: &std::ffi::OsStr,
    ) -> Result<Option<DetachedTombstone>> {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::MetadataExt;
        use std::os::unix::io::{AsRawFd, FromRawFd};

        let name_bytes = child_name.as_bytes();
        if name_bytes.is_empty()
            || name_bytes == b"."
            || name_bytes == b".."
            || name_bytes.contains(&b'/')
            || name_bytes.contains(&0)
        {
            anyhow::bail!(
                "invalid single-component child directory name for {}",
                child_pin.canonical.display()
            );
        }
        let c_name = CString::new(name_bytes)?;
        let parent_fd = self.dir_fd.as_raw_fd();
        let raw_fd = unsafe {
            libc::openat(
                parent_fd,
                c_name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if raw_fd < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::NotFound {
                return Ok(None);
            }
            return Err(err).with_context(|| {
                format!(
                    "failed to open owned directory {} for detached removal",
                    child_pin.canonical.display()
                )
            });
        }
        let child_file = unsafe { std::fs::File::from_raw_fd(raw_fd) };
        let meta = child_file.metadata()?;
        if meta.dev() != child_pin.dev || meta.ino() != child_pin.ino {
            anyhow::bail!(
                "refusing cleanup of {}: entry no longer matches owned directory identity",
                child_pin.canonical.display()
            );
        }
        let tombstone = format!(
            "{DELETION_TOMBSTONE_PREFIX}{}",
            uuid::Uuid::new_v4().simple()
        );
        let tx_name = format!("{tombstone}.json");
        let tx_bytes = serde_json::to_vec(&DeletionTombstoneTx {
            tombstone: tombstone.clone(),
            dev: child_pin.dev,
            ino: child_pin.ino,
        })?;
        self.write_child_file_atomic_with_id(&tx_name, &tx_bytes, 0o600)?;
        let tx_lock_file = self
            .open_regular_child_file(&tx_name)?
            .ok_or_else(|| anyhow::anyhow!("deletion transaction marker {tx_name} vanished"))?;
        {
            let rc =
                unsafe { libc::flock(tx_lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if rc != 0 {
                let err = std::io::Error::last_os_error();
                let _ = self.remove_child_file_if_exists(&tx_name);
                return Err(err).with_context(|| {
                    format!("failed to lock deletion transaction marker {tx_name}")
                });
            }
            // Revalidate under the acquired flock that `tx_name` still points
            // to the locked descriptor (protecting against a concurrent reaper
            // unlinking `tx_name` before we locked it, Round 86 P2-5).
            let lock_meta = tx_lock_file.metadata()?;
            let live_id = self
                .read_child_file_prefix_with_id(&tx_name, 0)?
                .and_then(|(_, id)| id);
            if live_id != Some((lock_meta.dev(), lock_meta.ino())) {
                anyhow::bail!(
                    "deletion transaction marker {tx_name} was retired concurrently before detach"
                );
            }
        }
        self.sync_dir()?;

        let clear_tx_marker = || {
            let _ = self.remove_child_file_if_exists(&tx_name);
            let _ = self.sync_dir();
        };

        #[cfg(test)]
        if let Some(hook) = TEST_BEFORE_DETACH_RENAME_HOOK.with(|cell| cell.borrow_mut().take()) {
            hook(&self.canonical, child_name);
        }

        let c_tomb = CString::new(tombstone.as_str())?;
        let renamed = match crate::persistence::renameat_dir_noreplace(parent_fd, &c_name, &c_tomb)
        {
            Ok(()) => Ok(()),
            Err(e)
                if matches!(
                    e.raw_os_error(),
                    Some(libc::ENOSYS) | Some(libc::EINVAL) | Some(libc::EOPNOTSUPP)
                ) =>
            {
                if unsafe { libc::renameat(parent_fd, c_name.as_ptr(), parent_fd, c_tomb.as_ptr()) }
                    == 0
                {
                    Ok(())
                } else {
                    Err(std::io::Error::last_os_error())
                }
            }
            Err(e) => Err(e),
        };
        match renamed {
            Ok(()) => {
                // Positively verify the detached tombstone is a real directory
                // matching our exact owned `(dev, ino)` BEFORE allowing ANY
                // draining on `child_pin` (Round 85 P1-1).
                let check_fd = unsafe {
                    libc::openat(
                        parent_fd,
                        c_tomb.as_ptr(),
                        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                    )
                };
                if check_fd < 0 {
                    let err = std::io::Error::last_os_error();
                    let restore_outcome =
                        if matches!(err.raw_os_error(), Some(libc::ENOTDIR) | Some(libc::ELOOP)) {
                            let res = crate::persistence::renameat_dir_noreplace(
                                parent_fd, &c_tomb, &c_name,
                            );
                            clear_tx_marker();
                            Some(res)
                        } else {
                            None
                        };
                    drop(child_file);
                    return match restore_outcome {
                        Some(Ok(())) => Err(anyhow::anyhow!(
                            "refusing cleanup of {}: non-directory object replaced chamber before detach (restored foreign entry)",
                            child_pin.canonical.display()
                        )),
                        Some(Err(restore_err)) => Err(anyhow::anyhow!(
                            "refusing cleanup of {}: non-directory object replaced chamber before detach ({err}) and restoration from {tombstone} failed: {restore_err}",
                            child_pin.canonical.display()
                        )),
                        None => Err(err).with_context(|| {
                            format!(
                                "failed to verify detached tombstone {tombstone} for {}; preserving both objects without draining",
                                child_pin.canonical.display()
                            )
                        }),
                    };
                }
                let check_file = unsafe { std::fs::File::from_raw_fd(check_fd) };
                let check_meta = match check_file.metadata() {
                    Ok(m) => m,
                    Err(err) => {
                        drop(check_file);
                        drop(child_file);
                        return Err(err).with_context(|| {
                            format!(
                                "failed to inspect detached tombstone {tombstone} for {}; preserving both objects without draining",
                                child_pin.canonical.display()
                            )
                        });
                    }
                };
                let matches =
                    check_meta.dev() == child_pin.dev && check_meta.ino() == child_pin.ino;
                drop(check_file);
                if !matches {
                    let restore_res =
                        crate::persistence::renameat_dir_noreplace(parent_fd, &c_tomb, &c_name);
                    clear_tx_marker();
                    drop(child_file);
                    return match restore_res {
                        Ok(()) => Err(anyhow::anyhow!(
                            "refusing cleanup of {}: entry changed identity before detached removal (restored replacement)",
                            child_pin.canonical.display()
                        )),
                        Err(restore_err) => Err(anyhow::anyhow!(
                            "refusing cleanup of {}: entry changed identity before detached removal and restoration from {tombstone} failed: {restore_err}",
                            child_pin.canonical.display()
                        )),
                    };
                }
                drop(child_file);
                self.sync_dir()?;
                Ok(Some(DetachedTombstone {
                    name: tombstone,
                    _tx_lock: tx_lock_file,
                }))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                clear_tx_marker();
                drop(child_file);
                Ok(None)
            }
            Err(e) => {
                clear_tx_marker();
                drop(child_file);
                Err(e).with_context(|| {
                    format!(
                        "failed to detach owned directory {} before removal",
                        child_pin.canonical.display()
                    )
                })
            }
        }
    }

    /// Finish removing an already-detached verified tombstone and retire its
    /// `.cryo-del-<uuid>.json` deletion transaction record (Round 85 P2-3).
    #[cfg(unix)]
    pub(crate) fn finish_deletion_tombstone(
        &self,
        child_pin: &Self,
        tombstone: &str,
    ) -> Result<()> {
        validate_single_component_name(tombstone)?;
        self.remove_owned_child_dir_all(child_pin, tombstone)?;
        let tx_name = format!("{tombstone}.json");
        let _ = self.remove_child_file_if_exists(&tx_name)?;
        self.sync_dir()?;
        Ok(())
    }

    /// Reap any persisted `.cryo-del-*.json` managed-deletion tombstones whose
    /// directory still matches the recorded `(dev, ino)` identity so a
    /// previously interrupted or permission-blocked post-detach drain recovers
    /// cleanly on subsequent Hub refreshes once the obstacle is cleared
    /// (Round 85 P2-3).
    pub(crate) fn reap_pending_deletion_tombstones(&self) -> Result<usize> {
        #[cfg(unix)]
        {
            use std::ffi::CString;
            use std::os::unix::fs::MetadataExt;
            use std::os::unix::io::{AsRawFd, FromRawFd};

            self.verify("before reaping deletion tombstones")?;
            let mut markers = Vec::new();
            for entry in std::fs::read_dir(&self.canonical)? {
                let Ok(entry) = entry else {
                    continue;
                };
                if let Some(name) = entry.file_name().to_str() {
                    if name.starts_with(DELETION_TOMBSTONE_PREFIX) && name.ends_with(".json") {
                        markers.push(name.to_string());
                    }
                }
            }
            markers.sort();
            let mut reaped = 0usize;
            for tx_name in markers {
                let Ok(Some(tx_lock_file)) = self.open_regular_child_file(&tx_name) else {
                    continue;
                };
                // Skip tombstones actively owned by a live `delete_chamber_with_pin`.
                let rc =
                    unsafe { libc::flock(tx_lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
                if rc != 0 {
                    continue;
                }
                let Ok(lock_meta) = tx_lock_file.metadata() else {
                    continue;
                };
                let Some((bytes, live_id, _)) = self
                    .read_child_file_with_id_and_mode_bounded(
                        &tx_name,
                        crate::persistence::MAX_CONFIG_FILE_BYTES,
                    )
                    .ok()
                    .flatten()
                else {
                    continue;
                };
                if live_id != Some((lock_meta.dev(), lock_meta.ino())) {
                    continue;
                }
                let Ok(tx) = serde_json::from_slice::<DeletionTombstoneTx>(&bytes) else {
                    continue;
                };
                if !tx.tombstone.starts_with(DELETION_TOMBSTONE_PREFIX)
                    || validate_single_component_name(&tx.tombstone).is_err()
                    || tx_name != format!("{}.json", tx.tombstone)
                {
                    continue;
                }
                let Ok(c_tomb) = CString::new(tx.tombstone.as_str()) else {
                    continue;
                };
                let raw_fd = unsafe {
                    libc::openat(
                        self.dir_fd.as_raw_fd(),
                        c_tomb.as_ptr(),
                        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                    )
                };
                if raw_fd < 0 {
                    let err = std::io::Error::last_os_error();
                    if err.kind() == std::io::ErrorKind::NotFound {
                        let _ = self.remove_child_file_if_exists(&tx_name);
                        let _ = self.sync_dir();
                    }
                    continue;
                }
                let tomb_file = unsafe { std::fs::File::from_raw_fd(raw_fd) };
                let Ok(meta) = tomb_file.metadata() else {
                    continue;
                };
                if meta.dev() != tx.dev || meta.ino() != tx.ino {
                    // Tombstone directory does not match recorded `(dev, ino)`:
                    // never delete a foreign directory, only retire stale marker.
                    drop(tomb_file);
                    let _ = self.remove_child_file_if_exists(&tx_name);
                    let _ = self.sync_dir();
                    continue;
                }
                let tomb_path = self.canonical.join(&tx.tombstone);
                let tomb_pin = ChamberDirPin {
                    orig_dir: tomb_path.clone(),
                    canonical: tomb_path,
                    dev: meta.dev(),
                    ino: meta.ino(),
                    dir_fd: std::sync::Arc::new(tomb_file),
                };
                if self
                    .finish_deletion_tombstone(&tomb_pin, &tx.tombstone)
                    .is_ok()
                {
                    reaped += 1;
                }
                drop(tx_lock_file);
            }
            Ok(reaped)
        }
        #[cfg(not(unix))]
        {
            Ok(0)
        }
    }

    /// Recursively remove an exclusively created child directory strictly
    /// relative to THIS pinned parent directory's open FD after confirming the
    /// child entry still resolves (non-following) to `child_pin`'s retained
    /// `(dev, ino)` identity (Round 63 P1-1).
    pub fn remove_owned_child_dir_all(&self, child_pin: &Self, child_name: &str) -> Result<()> {
        #[cfg(unix)]
        {
            use std::ffi::CString;
            use std::os::unix::fs::MetadataExt;
            use std::os::unix::io::{AsRawFd, FromRawFd};

            let c_name = CString::new(child_name)?;
            let parent_fd = self.dir_fd.as_raw_fd();
            let raw_fd = unsafe {
                libc::openat(
                    parent_fd,
                    c_name.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if raw_fd < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::NotFound {
                    return Ok(());
                }
                return Err(err).with_context(|| {
                    format!(
                        "failed to open owned chamber directory {} for removal",
                        child_pin.canonical.display()
                    )
                });
            }
            let child_file = unsafe { std::fs::File::from_raw_fd(raw_fd) };
            let meta = child_file.metadata()?;
            if meta.dev() != child_pin.dev || meta.ino() != child_pin.ino {
                anyhow::bail!(
                    "refusing cleanup of {}: entry no longer matches owned directory identity",
                    child_pin.canonical.display()
                );
            }
            drain_dir_fd_contents(raw_fd)?;
            // Revalidate `c_name` under `parent_fd` AFTER recursive drain and
            // BEFORE `unlinkat(AT_REMOVEDIR)` while keeping `child_file` open
            // (so the kernel cannot recycle `(dev, ino)`), preventing removal
            // of a directory swapped in during a slow drain (Round 65 P2-11).
            let recheck_fd = unsafe {
                libc::openat(
                    parent_fd,
                    c_name.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if recheck_fd < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::NotFound {
                    return Ok(());
                }
                return Err(err).with_context(|| {
                    format!(
                        "failed to revalidate owned chamber directory {} before removal",
                        child_pin.canonical.display()
                    )
                });
            }
            let recheck_file = unsafe { std::fs::File::from_raw_fd(recheck_fd) };
            let recheck_meta = recheck_file.metadata()?;
            if recheck_meta.dev() != child_pin.dev || recheck_meta.ino() != child_pin.ino {
                anyhow::bail!(
                    "refusing final removal of {}: entry changed identity during recursive drain",
                    child_pin.canonical.display()
                );
            }
            drop(recheck_file);
            let rc = unsafe { libc::unlinkat(parent_fd, c_name.as_ptr(), libc::AT_REMOVEDIR) };
            drop(child_file);
            if rc != 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() != std::io::ErrorKind::NotFound {
                    return Err(err.into());
                }
            }
            Ok(())
        }
        #[cfg(not(unix))]
        {
            let _ = child_name;
            if child_pin.verify("chamber creation rollback").is_ok() {
                std::fs::remove_dir_all(child_pin.canonical_path())?;
            }
            Ok(())
        }
    }

    /// Open or create a single-component child directory strictly relative to
    /// THIS pinned directory's open FD (`mkdirat` + `openat(O_NOFOLLOW |
    /// O_DIRECTORY)`), returning a pinned descriptor for the child directory
    /// without ever following symlinks or a renamed parent path
    /// (Round 66 P1-2/P1-3).
    pub fn open_or_create_child_dir_pin(&self, child_name: &str) -> Result<Self> {
        if child_name.is_empty()
            || child_name == "."
            || child_name == ".."
            || child_name.contains('/')
            || child_name.contains('\\')
            || child_name.contains('\0')
        {
            anyhow::bail!("invalid single-component child directory name '{child_name}'");
        }
        let child_path = self.canonical.join(child_name);
        #[cfg(unix)]
        {
            use std::ffi::CString;
            use std::os::unix::fs::MetadataExt;
            use std::os::unix::io::{AsRawFd, FromRawFd};

            let c_name = CString::new(child_name)?;
            let parent_fd = self.dir_fd.as_raw_fd();
            let mut created_dir = false;
            if unsafe { libc::mkdirat(parent_fd, c_name.as_ptr(), 0o777) } != 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() != std::io::ErrorKind::AlreadyExists {
                    return Err(err).with_context(|| {
                        format!("failed to create directory {}", child_path.display())
                    });
                }
            } else {
                created_dir = true;
            }
            if created_dir {
                self.sync_dir()?;
            }
            let raw_fd = unsafe {
                libc::openat(
                    parent_fd,
                    c_name.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if raw_fd < 0 {
                let err = std::io::Error::last_os_error();
                return Err(err).with_context(|| {
                    format!(
                        "failed to open child directory {} relative to pinned parent",
                        child_path.display()
                    )
                });
            }
            let child_file = unsafe { std::fs::File::from_raw_fd(raw_fd) };
            let meta = child_file.metadata().with_context(|| {
                format!("failed to stat child directory {}", child_path.display())
            })?;
            if !meta.is_dir() {
                anyhow::bail!("child path {} is not a directory", child_path.display());
            }
            Ok(Self {
                orig_dir: child_path.clone(),
                canonical: child_path,
                dev: meta.dev(),
                ino: meta.ino(),
                dir_fd: std::sync::Arc::new(child_file),
            })
        }
        #[cfg(not(unix))]
        {
            self.verify("before opening child directory")?;
            match std::fs::create_dir(&child_path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => {
                    return Err(e).with_context(|| {
                        format!("failed to create directory {}", child_path.display())
                    });
                }
            }
            Self::capture(&child_path)
        }
    }

    /// Open an already-existing single-component child directory strictly
    /// relative to THIS pinned directory's open FD (`openat(O_RDONLY |
    /// O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)`), returning `Ok(None)` if absent
    /// without ever creating directories or following symlinks (Round 68 P2-10).
    pub fn open_existing_child_dir_pin(&self, child_name: &str) -> Result<Option<Self>> {
        if child_name.is_empty()
            || child_name == "."
            || child_name == ".."
            || child_name.contains('/')
            || child_name.contains('\\')
            || child_name.contains('\0')
        {
            anyhow::bail!("invalid single-component child directory name '{child_name}'");
        }
        let child_path = self.canonical.join(child_name);
        #[cfg(unix)]
        {
            use std::ffi::CString;
            use std::os::unix::fs::MetadataExt;
            use std::os::unix::io::{AsRawFd, FromRawFd};

            let c_name = CString::new(child_name)?;
            let raw_fd = unsafe {
                libc::openat(
                    self.dir_fd.as_raw_fd(),
                    c_name.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if raw_fd < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::NotFound
                    || err.raw_os_error() == Some(libc::ENOTDIR)
                    || err.raw_os_error() == Some(libc::ELOOP)
                {
                    return Ok(None);
                }
                return Err(err).with_context(|| {
                    format!(
                        "failed to open child directory {} relative to pinned parent",
                        child_path.display()
                    )
                });
            }
            let child_file = unsafe { std::fs::File::from_raw_fd(raw_fd) };
            let meta = child_file.metadata().with_context(|| {
                format!("failed to stat child directory {}", child_path.display())
            })?;
            if !meta.is_dir() {
                return Ok(None);
            }
            Ok(Some(Self {
                orig_dir: child_path.clone(),
                canonical: child_path,
                dev: meta.dev(),
                ino: meta.ino(),
                dir_fd: std::sync::Arc::new(child_file),
            }))
        }
        #[cfg(not(unix))]
        {
            self.verify("before opening pinned child directory")?;
            if !child_path.is_dir() {
                return Ok(None);
            }
            Ok(Some(Self::capture(&child_path)?))
        }
    }

    /// Open a regular single-component child file strictly relative to THIS
    /// pinned directory's open FD (`openat(O_RDONLY | O_NOFOLLOW | O_NONBLOCK |
    /// O_CLOEXEC)`), rejecting symlinks and non-regular files (FIFOs, dirs)
    /// and returning `Ok(None)` when absent (Round 69 P2-1).
    pub fn open_regular_child_file(&self, file_name: &str) -> Result<Option<std::fs::File>> {
        validate_single_component_name(file_name)?;
        #[cfg(unix)]
        {
            use std::ffi::CString;
            use std::os::unix::io::{AsRawFd, FromRawFd};

            let c_name = CString::new(file_name)?;
            let raw_fd = unsafe {
                libc::openat(
                    self.dir_fd.as_raw_fd(),
                    c_name.as_ptr(),
                    libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
                )
            };
            if raw_fd < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::NotFound {
                    let iso_name = cas_isolation_dir_name(file_name);
                    if self.child_exists_nofollow(&iso_name)? {
                        anyhow::bail!(
                            "interrupted CAS replacement for {}: original preserved in {}",
                            self.canonical.join(file_name).display(),
                            self.canonical.join(&iso_name).display()
                        );
                    }
                    return Ok(None);
                }
                if matches!(
                    err.raw_os_error(),
                    Some(libc::ELOOP) | Some(libc::ENXIO) | Some(libc::EISDIR)
                ) {
                    return Err(anyhow::Error::new(NonRegularChildFileError {
                        path: self.canonical.join(file_name),
                        detail: err.to_string(),
                    }));
                }
                return Err(err).with_context(|| {
                    format!(
                        "failed to open {} for reading",
                        self.canonical.join(file_name).display()
                    )
                });
            }
            let file = unsafe { std::fs::File::from_raw_fd(raw_fd) };
            let meta = file.metadata().with_context(|| {
                format!(
                    "failed to stat {}",
                    self.canonical.join(file_name).display()
                )
            })?;
            if !meta.is_file() {
                return Err(anyhow::Error::new(NonRegularChildFileError {
                    path: self.canonical.join(file_name),
                    detail: "not a regular file".to_string(),
                }));
            }
            Ok(Some(file))
        }
        #[cfg(not(unix))]
        {
            self.verify("before opening pinned child file")?;
            let path = self.canonical.join(file_name);
            let meta = match std::fs::symlink_metadata(&path) {
                Ok(m) => m,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    let iso_name = cas_isolation_dir_name(file_name);
                    if self.child_exists_nofollow(&iso_name)? {
                        anyhow::bail!(
                            "interrupted CAS replacement for {}: original preserved in {}",
                            path.display(),
                            self.canonical.join(&iso_name).display()
                        );
                    }
                    return Ok(None);
                }
                Err(e) => return Err(e.into()),
            };
            if !meta.is_file() {
                return Err(anyhow::Error::new(NonRegularChildFileError {
                    path,
                    detail: "not a regular file".to_string(),
                }));
            }
            Ok(Some(std::fs::File::open(&path)?))
        }
    }

    /// Recover an interrupted `ENOSYS` CAS fallback isolation directory
    /// `.cryo-cas-iso-<file_name>` under a caller-held lock: if `file_name`
    /// already exists (crash after publish), clean up the leftover isolation
    /// directory; if `file_name` is absent (crash between isolation and
    /// publish), atomically restore `.cryo-cas-iso-<file_name>/item` back to
    /// `file_name` via `noreplace` before cleaning up (Round 80 P2-4).
    #[doc(hidden)]
    pub fn recover_interrupted_cas_in_pin(&self, file_name: &str) -> Result<bool> {
        validate_single_component_name(file_name)?;
        let iso_name = cas_isolation_dir_name(file_name);
        if !self.child_exists_nofollow(&iso_name)? {
            return Ok(false);
        }
        let Some(iso_pin) = self.open_existing_child_dir_pin(&iso_name)? else {
            return Ok(false);
        };
        #[cfg(unix)]
        {
            use std::ffi::CString;
            use std::os::unix::io::AsRawFd;

            let dir_fd = self.dir_fd.as_raw_fd();
            let iso_fd = iso_pin.dir_fd.as_raw_fd();
            let c_iso = CString::new(iso_name.as_str())?;
            let c_name = CString::new(file_name)?;
            let c_item = CString::new("item")?;
            if self.child_exists_nofollow(file_name)? {
                unsafe {
                    let _ = libc::unlinkat(iso_fd, c_item.as_ptr(), 0);
                }
                if unsafe { libc::unlinkat(dir_fd, c_iso.as_ptr(), libc::AT_REMOVEDIR) } != 0 {
                    let err = std::io::Error::last_os_error();
                    if err.kind() != std::io::ErrorKind::NotFound {
                        return Err(err).with_context(|| {
                            format!(
                                "failed to clean up completed CAS isolation directory {}",
                                self.canonical.join(&iso_name).display()
                            )
                        });
                    }
                }
                self.sync_dir()?;
                return Ok(true);
            }
            match noreplace_move_staged(iso_fd, &c_item, dir_fd, &c_name) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => unsafe {
                    let _ = libc::unlinkat(iso_fd, c_item.as_ptr(), 0);
                },
                Err(e) => {
                    return Err(e).with_context(|| {
                        format!(
                            "failed to restore interrupted CAS file {} from {}",
                            self.canonical.join(file_name).display(),
                            self.canonical.join(&iso_name).join("item").display()
                        )
                    });
                }
            }
            self.sync_dir()?;
            if unsafe { libc::unlinkat(dir_fd, c_iso.as_ptr(), libc::AT_REMOVEDIR) } != 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() != std::io::ErrorKind::NotFound {
                    return Err(err).with_context(|| {
                        format!(
                            "restored {} but failed to remove isolation directory {}",
                            self.canonical.join(file_name).display(),
                            self.canonical.join(&iso_name).display()
                        )
                    });
                }
            }
            self.sync_dir()?;
            Ok(true)
        }
        #[cfg(not(unix))]
        {
            let iso_dir = self.canonical.join(&iso_name);
            let item_path = iso_dir.join("item");
            let target_path = self.canonical.join(file_name);
            if !self.child_exists_nofollow(file_name)? {
                std::fs::rename(&item_path, &target_path)?;
            } else {
                let _ = std::fs::remove_file(&item_path);
            }
            let _ = std::fs::remove_dir(&iso_dir);
            Ok(true)
        }
    }

    /// Read a regular single-component child file strictly relative to THIS
    /// pinned directory's open FD, returning exact bytes, Unix `(dev, ino)`
    /// identity (`None` on non-Unix), and Unix mode bits (`mode & 0o777`)
    /// (Round 69 P2-2, Round 69 P2-3).
    pub fn read_child_file_with_id_and_mode_bounded(
        &self,
        file_name: &str,
        max_bytes: u64,
    ) -> Result<Option<PinnedFileRead>> {
        let Some(file) = self.open_regular_child_file(file_name)? else {
            return Ok(None);
        };
        use std::io::Read;
        let meta = file.metadata().with_context(|| {
            format!(
                "failed to stat {}",
                self.canonical.join(file_name).display()
            )
        })?;
        #[cfg(unix)]
        let (file_id, mode) = {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            (
                Some((meta.dev(), meta.ino())),
                meta.permissions().mode() & 0o777,
            )
        };
        #[cfg(not(unix))]
        let (file_id, mode) = (None, 0o644);
        if meta.len() > max_bytes {
            return Err(anyhow::Error::new(ChildFileTooLargeError {
                path: self.canonical.join(file_name),
                max_bytes,
                observed_bytes: meta.len(),
                file_id,
            }));
        }
        let mut buf = Vec::new();
        file.take(max_bytes.saturating_add(1))
            .read_to_end(&mut buf)
            .with_context(|| {
                format!(
                    "failed to read {}",
                    self.canonical.join(file_name).display()
                )
            })?;
        if (buf.len() as u64) > max_bytes {
            return Err(anyhow::Error::new(ChildFileTooLargeError {
                path: self.canonical.join(file_name),
                max_bytes,
                observed_bytes: buf.len() as u64,
                file_id,
            }));
        }
        Ok(Some((buf, file_id, mode)))
    }

    /// Read up to `prefix_bytes` from a regular child file anchored to THIS
    /// pinned directory's open FD along with its Unix `(dev, ino)` identity,
    /// without rejecting files larger than `prefix_bytes` (used for bounded
    /// header receipt verification of arbitrarily large transcripts)
    /// (Round 85 P2-9, P2-11).
    pub(crate) fn read_child_file_prefix_with_id(
        &self,
        file_name: &str,
        prefix_bytes: u64,
    ) -> Result<Option<ChildFilePrefixWithId>> {
        let Some(file) = self.open_regular_child_file(file_name)? else {
            return Ok(None);
        };
        use std::io::Read;
        let meta = file.metadata().with_context(|| {
            format!(
                "failed to stat {}",
                self.canonical.join(file_name).display()
            )
        })?;
        #[cfg(unix)]
        let file_id = {
            use std::os::unix::fs::MetadataExt;
            Some((meta.dev(), meta.ino()))
        };
        #[cfg(not(unix))]
        let file_id = None;
        let mut buf = Vec::new();
        file.take(prefix_bytes)
            .read_to_end(&mut buf)
            .with_context(|| {
                format!(
                    "failed to read header prefix of {}",
                    self.canonical.join(file_name).display()
                )
            })?;
        Ok(Some((buf, file_id)))
    }

    /// Read a regular single-component child file strictly relative to THIS
    /// pinned directory's open FD (`openat(O_RDONLY | O_NOFOLLOW | O_NONBLOCK |
    /// O_CLOEXEC)`), enforcing `max_bytes` and returning BOTH exact bytes and
    /// Unix file permission bits (`mode & 0o777`). Distinguishes confirmed
    /// absence (`Ok(None)`) from permission, symlink, FIFO, oversized, or I/O
    /// errors (`Err`) (Round 66 P1-2, Round 68 P2-4, Round 68 P3-3).
    pub fn read_child_file_if_exists_bounded(
        &self,
        file_name: &str,
        max_bytes: u64,
    ) -> Result<Option<(Vec<u8>, u32)>> {
        Ok(self
            .read_child_file_with_id_and_mode_bounded(file_name, max_bytes)?
            .map(|(buf, _, mode)| (buf, mode)))
    }

    /// Publish `data` to `file_name` relative to THIS pinned directory ONLY if
    /// the destination still matches `expected_prior` (`None` => must be
    /// absent via `RENAME_NOREPLACE`/`linkat`; `Some((exp_id, exp_bytes))` =>
    /// must match exact inode AND bytes via atomic `RENAME_EXCHANGE`/`RENAME_SWAP`
    /// with displaced-entry verification and restore on mismatch). Returns
    /// `Ok(Some(published_id))` if published, or `Ok(None)` if a concurrent
    /// creator/editor changed `file_name` (leaving the concurrent edit intact
    /// so the caller can re-read and merge) (Round 69 P2-3).
    pub fn publish_child_file_if_matches_with_sync(
        &self,
        file_name: &str,
        expected_prior: PinnedExpectedPrior<'_>,
        data: &[u8],
        mode: u32,
        sync_fn: &dyn Fn(&ChamberDirPin) -> Result<()>,
    ) -> Result<Option<Option<(u64, u64)>>> {
        self.publish_child_file_if_matches_inner(
            file_name,
            expected_prior,
            data,
            mode,
            sync_fn,
            None,
            None,
            false,
        )
    }

    /// Atomically recover, read, parse, mutate, and compare-and-swap publish a
    /// regular child file inside this pinned directory. Shared across runtime
    /// stores (`todo.json`, `.cryo/feedback.json`) so CAS recovery, identity
    /// verification, and atomic publication live in one place.
    #[allow(clippy::too_many_arguments)]
    pub fn cas_update_child_file<S, T>(
        &self,
        file_name: &str,
        read_max_bytes: u64,
        default_mode: u32,
        parse: impl FnOnce(&[u8], &Path) -> Result<S>,
        default_missing: impl FnOnce() -> S,
        mutate: impl FnOnce(&mut S) -> Result<(bool, T)>,
        serialize: impl FnOnce(&S) -> Result<Vec<u8>>,
        before_publish: impl FnOnce(&Self) -> Result<()>,
        after_publish: impl FnOnce(&Self) -> Result<()>,
        on_conflict: impl FnOnce(&Path) -> String,
    ) -> Result<T> {
        let _ = self.recover_interrupted_cas_in_pin(file_name)?;
        let child_path = self.canonical_path().join(file_name);
        let existing = self.read_child_file_with_id_and_mode_bounded(file_name, read_max_bytes)?;
        let (mut state, prior_owned, mode) = match existing {
            Some((raw_bytes, file_id, mode)) => {
                let parsed = parse(&raw_bytes, &child_path)?;
                (parsed, Some((file_id, raw_bytes)), mode)
            }
            None => (default_missing(), None, default_mode),
        };
        let (changed, output) = mutate(&mut state)?;
        if !changed {
            return Ok(output);
        }
        let bytes = serialize(&state)?;
        before_publish(self)?;
        self.verify(&format!("before publishing pinned {file_name}"))?;
        let prior = prior_owned
            .as_ref()
            .map(|(file_id, raw)| (*file_id, raw.as_slice()));
        let published = self.publish_child_file_if_matches_with_sync(
            file_name,
            prior,
            &bytes,
            mode,
            &Self::sync_dir,
        )?;
        if published.is_none() {
            anyhow::bail!("{}", on_conflict(&child_path));
        }
        self.verify(&format!("after publishing pinned {file_name}"))?;
        after_publish(self)?;
        Ok(output)
    }

    /// Like [`publish_child_file_if_matches_with_sync`], invoking
    /// `before_publish(&tmp_name, Some(staged_id))` strictly AFTER staging &
    /// syncing `tmp_name` and verifying `expected_prior` and strictly BEFORE
    /// `renameat_dir_exchange` so callers can persist a write-ahead recovery
    /// journal before exposing the exchange (Round 82 P2-9).
    #[allow(clippy::type_complexity)]
    pub(crate) fn publish_child_file_if_matches_with_before_publish(
        &self,
        file_name: &str,
        expected_prior: PinnedExpectedPrior<'_>,
        data: &[u8],
        mode: u32,
        sync_fn: &dyn Fn(&ChamberDirPin) -> Result<()>,
        before_publish: Option<&dyn Fn(&str, Option<(u64, u64)>) -> Result<()>>,
    ) -> Result<Option<Option<(u64, u64)>>> {
        self.publish_child_file_if_matches_inner(
            file_name,
            expected_prior,
            data,
            mode,
            sync_fn,
            before_publish,
            None,
            false,
        )
    }

    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn publish_child_file_if_matches_with_sync_and_faults(
        &self,
        file_name: &str,
        expected_prior: PinnedExpectedPrior<'_>,
        data: &[u8],
        mode: u32,
        sync_fn: &dyn Fn(&ChamberDirPin) -> Result<()>,
        before_exchange: Option<&dyn Fn()>,
        force_undo_eio: bool,
    ) -> Result<Option<Option<(u64, u64)>>> {
        self.publish_child_file_if_matches_inner(
            file_name,
            expected_prior,
            data,
            mode,
            sync_fn,
            None,
            before_exchange,
            force_undo_eio,
        )
    }

    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    fn publish_child_file_if_matches_inner(
        &self,
        file_name: &str,
        expected_prior: PinnedExpectedPrior<'_>,
        data: &[u8],
        mode: u32,
        sync_fn: &dyn Fn(&ChamberDirPin) -> Result<()>,
        before_publish: Option<&dyn Fn(&str, Option<(u64, u64)>) -> Result<()>>,
        before_exchange: Option<&dyn Fn()>,
        force_undo_eio: bool,
    ) -> Result<Option<Option<(u64, u64)>>> {
        validate_single_component_name(file_name)?;
        #[cfg(not(unix))]
        let _ = (before_publish, before_exchange, force_undo_eio);
        #[cfg(unix)]
        {
            use std::ffi::CString;
            use std::io::{Read, Write};
            use std::os::unix::fs::MetadataExt;
            use std::os::unix::io::{AsRawFd, FromRawFd};

            let dir_fd = self.dir_fd.as_raw_fd();
            let c_name = CString::new(file_name)?;
            let (tmp_name, c_tmp, mut f) = open_exclusive_staged_file(dir_fd, "cryo-cas", mode)
                .with_context(|| {
                    format!(
                        "failed to stage temporary file for {}",
                        self.canonical.join(file_name).display()
                    )
                })?;
            let staged_id = (|| -> Result<(u64, u64)> {
                f.write_all(data)?;
                f.flush()?;
                if unsafe { libc::fchmod(f.as_raw_fd(), (mode & 0o777) as libc::mode_t) } != 0 {
                    return Err(std::io::Error::last_os_error().into());
                }
                f.sync_all()?;
                let meta = f.metadata()?;
                Ok((meta.dev(), meta.ino()))
            })();
            drop(f);
            let staged_id = match staged_id {
                Ok(id) => id,
                Err(e) => {
                    unsafe {
                        let _ = libc::unlinkat(dir_fd, c_tmp.as_ptr(), 0);
                    }
                    return Err(e);
                }
            };

            let verify_displaced = |parent_fd,
                                    name: &CString,
                                    exp_id: Option<(u64, u64)>,
                                    exp_bytes: &[u8]|
             -> Result<bool> {
                #[cfg(test)]
                if TEST_FORCE_DISPLACED_VERIFY_EIO.with(|fault| fault.replace(false)) {
                    return Err(std::io::Error::from_raw_os_error(libc::EIO))
                        .context("inspect displaced file");
                }
                let mut st: libc::stat = unsafe { std::mem::zeroed() };
                if unsafe {
                    libc::fstatat(parent_fd, name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW)
                } != 0
                {
                    return Err(std::io::Error::last_os_error()).context("stat displaced file");
                }
                if st.st_mode & libc::S_IFMT != libc::S_IFREG {
                    return Ok(false);
                }
                let fd = unsafe {
                    libc::openat(
                        parent_fd,
                        name.as_ptr(),
                        libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
                    )
                };
                if fd < 0 {
                    return Err(std::io::Error::last_os_error()).context("open displaced file");
                }
                let file = unsafe { std::fs::File::from_raw_fd(fd) };
                let meta = file.metadata().context("stat opened displaced file")?;
                if !meta.is_file() || exp_id.is_some_and(|id| id != (meta.dev(), meta.ino())) {
                    return Ok(false);
                }
                let mut buf = Vec::new();
                file.take((exp_bytes.len() as u64).saturating_add(1))
                    .read_to_end(&mut buf)
                    .context("read displaced file")?;
                Ok(buf == exp_bytes)
            };

            #[cfg(test)]
            if let Some(hook) = TEST_BEFORE_PINNED_RENAME_HOOK.with(|cell| cell.borrow_mut().take())
            {
                hook(&self.canonical, file_name);
            }
            #[cfg(test)]
            {
                let path_hook = TEST_BEFORE_PINNED_RENAME_HOOKS_FOR_PATH
                    .lock()
                    .ok()
                    .and_then(|mut map| {
                        map.remove(&(self.canonical.clone(), file_name.to_string()))
                    });
                if let Some(hook) = path_hook {
                    hook(&self.canonical, file_name);
                }
            }
            match expected_prior {
                None => {
                    let pub_res = match noreplace_move_staged(dir_fd, &c_tmp, dir_fd, &c_name) {
                        Ok(()) => Ok(true),
                        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
                        Err(e) => Err(e),
                    };
                    match pub_res {
                        Ok(true) => {
                            if let Err(sync_err) = run_post_rename_sync(self, file_name, sync_fn) {
                                return Err(anyhow::Error::new(PostRenameSyncError {
                                    published_id: Some(staged_id),
                                    source: sync_err,
                                }));
                            }
                            Ok(Some(Some(staged_id)))
                        }
                        Ok(false) => {
                            unsafe {
                                let _ = libc::unlinkat(dir_fd, c_tmp.as_ptr(), 0);
                            }
                            Ok(None)
                        }
                        Err(e) => {
                            unsafe {
                                let _ = libc::unlinkat(dir_fd, c_tmp.as_ptr(), 0);
                            }
                            Err(e).with_context(|| {
                                format!(
                                    "failed to publish {}",
                                    self.canonical.join(file_name).display()
                                )
                            })
                        }
                    }
                }
                Some((exp_id, exp_bytes)) => {
                    // Quick non-destructive check: destination must still be a
                    // regular file matching `exp_id`.
                    let mut st: libc::stat = unsafe { std::mem::zeroed() };
                    if unsafe {
                        libc::fstatat(dir_fd, c_name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW)
                    } != 0
                    {
                        let err = std::io::Error::last_os_error();
                        unsafe {
                            let _ = libc::unlinkat(dir_fd, c_tmp.as_ptr(), 0);
                        }
                        if err.kind() == std::io::ErrorKind::NotFound {
                            return Ok(None);
                        }
                        return Err(err.into());
                    }
                    if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
                        unsafe {
                            let _ = libc::unlinkat(dir_fd, c_tmp.as_ptr(), 0);
                        }
                        anyhow::bail!(
                            "refusing to overwrite non-regular destination {}",
                            self.canonical.join(file_name).display()
                        );
                    }
                    if let Some((ed, ei)) = exp_id {
                        if (st.st_dev as u64, st.st_ino as u64) != (ed, ei) {
                            unsafe {
                                let _ = libc::unlinkat(dir_fd, c_tmp.as_ptr(), 0);
                            }
                            return Ok(None);
                        }
                    }
                    if let Some(before_pub) = before_publish {
                        if let Err(err) = before_pub(&tmp_name, Some(staged_id)) {
                            unsafe {
                                let _ = libc::unlinkat(dir_fd, c_tmp.as_ptr(), 0);
                            }
                            return Err(err);
                        }
                    }
                    if let Some(hook) = before_exchange {
                        hook();
                    }
                    #[cfg(test)]
                    if TEST_REMOVE_CAS_TMP_BEFORE_EXCHANGE.with(|f| f.replace(false)) {
                        unsafe {
                            let _ = libc::unlinkat(dir_fd, c_tmp.as_ptr(), 0);
                        }
                    }
                    match crate::persistence::renameat_dir_exchange(dir_fd, &c_tmp, &c_name) {
                        Ok(()) => {
                            let verified = verify_displaced(dir_fd, &c_tmp, exp_id, exp_bytes);
                            if matches!(verified, Ok(true)) {
                                unsafe {
                                    let _ = libc::unlinkat(dir_fd, c_tmp.as_ptr(), 0);
                                }
                                if let Err(sync_err) =
                                    run_post_rename_sync(self, file_name, sync_fn)
                                {
                                    return Err(anyhow::Error::new(PostRenameSyncError {
                                        published_id: Some(staged_id),
                                        source: sync_err,
                                    }));
                                }
                                Ok(Some(Some(staged_id)))
                            } else {
                                let trigger = match &verified {
                                    Err(err) => {
                                        format!("displaced file verification failed: {err:#}")
                                    }
                                    Ok(_) => "concurrent modification".to_string(),
                                };
                                // Restore the displaced entry if our staged inode
                                // is still live at `c_name` and verify the
                                // restored displacement before unlinking `c_tmp`.
                                // If restoration CANNOT be confirmed, preserve
                                // `c_tmp` untouched and return an explicit
                                // recovery `Err` (NEVER `Ok(None)`) so callers
                                // do not retry and mistake our staged file for
                                // success while the displaced edit is stranded
                                // (Round 71 P2-14, Round 73 P2-9).
                                let mut cur_st: libc::stat = unsafe { std::mem::zeroed() };
                                let cur_stat_rc = unsafe {
                                    libc::fstatat(
                                        dir_fd,
                                        c_name.as_ptr(),
                                        &mut cur_st,
                                        libc::AT_SYMLINK_NOFOLLOW,
                                    )
                                };
                                if cur_stat_rc != 0 {
                                    let stat_err = std::io::Error::last_os_error();
                                    let _ = self.sync_dir();
                                    let detail = format!(
                                        "cannot verify atomic exchange state of {} after {trigger} ({stat_err}); displaced entry preserved at {}",
                                        self.canonical.join(file_name).display(),
                                        self.canonical.join(&tmp_name).display()
                                    );
                                    if stat_err.kind() == std::io::ErrorKind::NotFound {
                                        anyhow::bail!("{detail}");
                                    }
                                    return Err(anyhow::Error::new(CasExchangeUndoError {
                                        published_id: Some(staged_id),
                                        displaced_recovery_path: self.canonical.join(&tmp_name),
                                        was_concurrent_modification: matches!(verified, Ok(false)),
                                        detail,
                                    }));
                                }
                                let still_staged =
                                    (cur_st.st_dev as u64, cur_st.st_ino as u64) == staged_id;
                                if !still_staged {
                                    let _ = self.sync_dir();
                                    anyhow::bail!(
                                        "cannot undo atomic exchange of {} after {trigger}; destination changed and displaced entry preserved at {}",
                                        self.canonical.join(file_name).display(),
                                        self.canonical.join(&tmp_name).display()
                                    );
                                }
                                #[cfg(test)]
                                let forced_eio = force_undo_eio
                                    || TEST_FORCE_EXCHANGE_UNDO_EIO.with(|f| f.replace(false));
                                #[cfg(not(test))]
                                let forced_eio = force_undo_eio;
                                let undo_res = if forced_eio {
                                    Err(std::io::Error::from_raw_os_error(libc::EIO))
                                } else {
                                    crate::persistence::renameat_dir_exchange(
                                        dir_fd, &c_tmp, &c_name,
                                    )
                                };
                                match undo_res {
                                    Ok(()) => {
                                        let undone =
                                            verify_displaced(dir_fd, &c_tmp, Some(staged_id), data);
                                        if matches!(undone, Ok(true)) {
                                            unsafe {
                                                let _ = libc::unlinkat(dir_fd, c_tmp.as_ptr(), 0);
                                            }
                                            let _ = self.sync_dir();
                                            verified.map(|_| None)
                                        } else {
                                            let _ = self.sync_dir();
                                            let mut post_st: libc::stat =
                                                unsafe { std::mem::zeroed() };
                                            let post_rc = unsafe {
                                                libc::fstatat(
                                                    dir_fd,
                                                    c_name.as_ptr(),
                                                    &mut post_st,
                                                    libc::AT_SYMLINK_NOFOLLOW,
                                                )
                                            };
                                            let staged_maybe_live = if post_rc == 0 {
                                                (post_st.st_dev as u64, post_st.st_ino as u64)
                                                    == staged_id
                                            } else {
                                                std::io::Error::last_os_error().kind()
                                                    != std::io::ErrorKind::NotFound
                                            };
                                            let detail = format!(
                                                "could not verify atomic exchange undo of {} after {trigger} ({undone:?}); staging entry preserved at {}",
                                                self.canonical.join(file_name).display(),
                                                self.canonical.join(&tmp_name).display()
                                            );
                                            if staged_maybe_live {
                                                return Err(anyhow::Error::new(
                                                    CasExchangeUndoError {
                                                        published_id: Some(staged_id),
                                                        displaced_recovery_path: self
                                                            .canonical
                                                            .join(&tmp_name),
                                                        was_concurrent_modification: matches!(
                                                            verified,
                                                            Ok(false)
                                                        ),
                                                        detail,
                                                    },
                                                ));
                                            }
                                            anyhow::bail!("{detail}");
                                        }
                                    }
                                    Err(undo_err) => {
                                        let _ = self.sync_dir();
                                        let detail = format!(
                                            "failed to undo atomic exchange of {} after {trigger} ({undo_err}); displaced entry preserved at {}",
                                            self.canonical.join(file_name).display(),
                                            self.canonical.join(&tmp_name).display()
                                        );
                                        Err(anyhow::Error::new(CasExchangeUndoError {
                                            published_id: Some(staged_id),
                                            displaced_recovery_path: self.canonical.join(&tmp_name),
                                            was_concurrent_modification: matches!(
                                                verified,
                                                Ok(false)
                                            ),
                                            detail,
                                        }))
                                    }
                                }
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                            unsafe {
                                let _ = libc::unlinkat(dir_fd, c_tmp.as_ptr(), 0);
                            }
                            // `RENAME_EXCHANGE`/`RENAME_SWAP` returns `ENOENT`
                            // when EITHER operand is missing. Reinspect the
                            // live destination before treating it as absent or
                            // replaced so external removal of our staging file
                            // never hides a still-live expected entry
                            // (Round 77 P3-2).
                            let mut live_st: libc::stat = unsafe { std::mem::zeroed() };
                            if unsafe {
                                libc::fstatat(
                                    dir_fd,
                                    c_name.as_ptr(),
                                    &mut live_st,
                                    libc::AT_SYMLINK_NOFOLLOW,
                                )
                            } != 0
                            {
                                let stat_err = std::io::Error::last_os_error();
                                if stat_err.kind() == std::io::ErrorKind::NotFound {
                                    return Ok(None);
                                }
                                return Err(stat_err).with_context(|| {
                                    format!(
                                        "exchange of {} returned ENOENT and live destination re-inspection failed",
                                        self.canonical.join(file_name).display()
                                    )
                                });
                            }
                            match verify_displaced(dir_fd, &c_name, exp_id, exp_bytes)? {
                                false => Ok(None),
                                true => anyhow::bail!(
                                    "atomic exchange of {} returned ENOENT while expected destination is still present (staging entry missing)",
                                    self.canonical.join(file_name).display()
                                ),
                            }
                        }
                        Err(e)
                            if matches!(
                                e.raw_os_error(),
                                Some(libc::ENOSYS) | Some(libc::EINVAL) | Some(libc::EOPNOTSUPP)
                            ) =>
                        {
                            // Fallback for filesystems without `RENAME_EXCHANGE`:
                            // atomically capture the live source into a
                            // deterministic exclusive isolation directory
                            // `.cryo-cas-iso-<file_name>` via ONE `renameat`
                            // so a crash before publication leaves a durable
                            // marker that readers fail closed on and locked
                            // recovery restores cleanly (Round 70 P2-14,
                            // Round 71 P2-13, Round 80 P2-4).
                            let iso_name = cas_isolation_dir_name(file_name);
                            let iso = match IsolatedLiveChild::isolate_deterministic(
                                dir_fd, &c_name, dir_fd, &iso_name,
                            ) {
                                Ok(iso) => iso,
                                Err(re) => {
                                    unsafe {
                                        let _ = libc::unlinkat(dir_fd, c_tmp.as_ptr(), 0);
                                    }
                                    if re.kind() == std::io::ErrorKind::NotFound {
                                        return Ok(None);
                                    }
                                    if re.kind() == std::io::ErrorKind::AlreadyExists {
                                        anyhow::bail!(
                                            "interrupted CAS replacement already pending for {} at {}; recover before retrying",
                                            self.canonical.join(file_name).display(),
                                            self.canonical.join(&iso_name).display()
                                        );
                                    }
                                    return Err(re.into());
                                }
                            };
                            let _ = self.sync_dir();
                            let verified =
                                verify_displaced(iso.dir_fd(), iso.c_item(), exp_id, exp_bytes);
                            if !matches!(verified, Ok(true)) {
                                unsafe {
                                    let _ = libc::unlinkat(dir_fd, c_tmp.as_ptr(), 0);
                                }
                                if let Err(restore_err) = noreplace_move_staged(
                                    iso.dir_fd(),
                                    iso.c_item(),
                                    dir_fd,
                                    &c_name,
                                ) {
                                    let _ = self.sync_dir();
                                    let rec = iso.recovery_path(&self.canonical);
                                    anyhow::bail!(
                                        "failed to restore displaced {} from {} after verification {verified:?} ({restore_err}); original preserved at {}",
                                        self.canonical.join(file_name).display(),
                                        rec.display(),
                                        rec.display()
                                    );
                                }
                                iso.remove_empty_dir().with_context(|| {
                                    format!(
                                        "restored displaced {} but failed to remove isolation directory {} after verification {verified:?}",
                                        self.canonical.join(file_name).display(),
                                        self.canonical.join(&iso.dir_name).display()
                                    )
                                })?;
                                let _ = self.sync_dir();
                                return verified.map(|_| None);
                            }
                            if let Err(pub_err) =
                                noreplace_move_staged(dir_fd, &c_tmp, dir_fd, &c_name)
                            {
                                unsafe {
                                    let _ = libc::unlinkat(dir_fd, c_tmp.as_ptr(), 0);
                                }
                                if pub_err.kind() == std::io::ErrorKind::AlreadyExists {
                                    // A concurrent replacement appeared at
                                    // `c_name` while we held only the verified
                                    // prior `exp_bytes` in `iso`; leave the
                                    // concurrent replacement untouched.
                                    iso.remove_item_and_dir();
                                    let _ = self.sync_dir();
                                    return Ok(None);
                                }
                                if let Err(restore_err) = noreplace_move_staged(
                                    iso.dir_fd(),
                                    iso.c_item(),
                                    dir_fd,
                                    &c_name,
                                ) {
                                    let _ = self.sync_dir();
                                    let rec = iso.recovery_path(&self.canonical);
                                    anyhow::bail!(
                                        "failed to publish {} ({pub_err}) and failed to restore isolated original from {} ({restore_err}); original preserved at {}",
                                        self.canonical.join(file_name).display(),
                                        rec.display(),
                                        rec.display()
                                    );
                                }
                                let cleanup_note = match iso.remove_empty_dir() {
                                    Ok(()) => String::new(),
                                    Err(rm_err) => format!(
                                        "; isolation cleanup failed ({rm_err}) at {}",
                                        self.canonical.join(&iso.dir_name).display()
                                    ),
                                };
                                let _ = self.sync_dir();
                                return Err(pub_err).with_context(|| {
                                    format!(
                                        "failed to publish {} (restored original{cleanup_note})",
                                        self.canonical.join(file_name).display()
                                    )
                                });
                            }
                            if let Err(sync_err) = run_post_rename_sync(self, file_name, sync_fn) {
                                return Err(anyhow::Error::new(PostRenameSyncError {
                                    published_id: Some(staged_id),
                                    source: sync_err,
                                }));
                            }
                            iso.remove_item_and_dir();
                            let _ = self.sync_dir();
                            Ok(Some(Some(staged_id)))
                        }
                        Err(e) => {
                            unsafe {
                                let _ = libc::unlinkat(dir_fd, c_tmp.as_ptr(), 0);
                            }
                            Err(e.into())
                        }
                    }
                }
            }
        }
        #[cfg(not(unix))]
        {
            let _ = expected_prior;
            self.write_child_file_atomic_with_id_and_sync(file_name, data, mode, sync_fn)
                .map(Some)
        }
    }

    /// Create a brand-new exclusive single-component child directory under THIS
    /// pinned directory (`mkdirat` + non-following `openat(O_DIRECTORY)`) and
    /// return its pinned descriptor (Round 77 P2-1).
    pub(crate) fn create_exclusive_child_dir_pin(
        &self,
        child_name: &str,
        mode: u32,
    ) -> Result<Self> {
        validate_single_component_name(child_name)?;
        let child_path = self.canonical.join(child_name);
        #[cfg(unix)]
        {
            use std::ffi::CString;
            use std::os::unix::fs::MetadataExt;
            use std::os::unix::io::{AsRawFd, FromRawFd};

            let c_name = CString::new(child_name)?;
            let parent_fd = self.dir_fd.as_raw_fd();
            if unsafe { libc::mkdirat(parent_fd, c_name.as_ptr(), (mode & 0o777) as libc::mode_t) }
                != 0
            {
                return Err(std::io::Error::last_os_error()).with_context(|| {
                    format!(
                        "failed to create exclusive directory {}",
                        child_path.display()
                    )
                });
            }
            let raw_fd = unsafe {
                libc::openat(
                    parent_fd,
                    c_name.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if raw_fd < 0 {
                let err = std::io::Error::last_os_error();
                unsafe {
                    let _ = libc::unlinkat(parent_fd, c_name.as_ptr(), libc::AT_REMOVEDIR);
                }
                return Err(err).with_context(|| {
                    format!(
                        "failed to open exclusive directory {}",
                        child_path.display()
                    )
                });
            }
            let dir_file = unsafe { std::fs::File::from_raw_fd(raw_fd) };
            let meta = dir_file.metadata()?;
            if !meta.is_dir() {
                anyhow::bail!("{} is not a directory", child_path.display());
            }
            Ok(Self {
                orig_dir: child_path.clone(),
                canonical: child_path,
                dev: meta.dev(),
                ino: meta.ino(),
                dir_fd: std::sync::Arc::new(dir_file),
            })
        }
        #[cfg(not(unix))]
        {
            let _ = mode;
            std::fs::create_dir(&child_path).with_context(|| {
                format!(
                    "failed to create exclusive directory {}",
                    child_path.display()
                )
            })?;
            Self::capture(&child_path)
        }
    }

    /// Check whether a single-component child entry exists directly under THIS
    /// pinned directory without following symlinks (`fstatat(AT_SYMLINK_NOFOLLOW)`).
    pub(crate) fn child_exists_nofollow(&self, child_name: &str) -> Result<bool> {
        validate_single_component_name(child_name)?;
        #[cfg(unix)]
        {
            use std::ffi::CString;
            use std::os::unix::io::AsRawFd;

            let c_name = CString::new(child_name)?;
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            if unsafe {
                libc::fstatat(
                    self.dir_fd.as_raw_fd(),
                    c_name.as_ptr(),
                    &mut st,
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            } == 0
            {
                return Ok(true);
            }
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::NotFound {
                return Ok(false);
            }
            Err(err).with_context(|| {
                format!(
                    "failed to inspect {}",
                    self.canonical.join(child_name).display()
                )
            })
        }
        #[cfg(not(unix))]
        {
            let path = self.canonical.join(child_name);
            match path.symlink_metadata() {
                Ok(_) => Ok(true),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
                Err(e) => Err(e).with_context(|| format!("failed to inspect {}", path.display())),
            }
        }
    }

    /// Rename a single-component child entry from THIS pinned directory to
    /// `dst_dir/dst_name` via descriptor-relative `renameat`, returning
    /// `Ok(false)` ONLY when `src_name` is confirmed absent. On an ambiguous
    /// `ENOENT` (for example when `dst_dir` was concurrently detached/removed),
    /// reinspects BOTH `dst_dir` and `src_name` and returns `Err` whenever
    /// source absence cannot be confirmed (Round 77 P2-1, Round 78 P2-2).
    pub(crate) fn rename_child_to(
        &self,
        src_name: &str,
        dst_dir: &Self,
        dst_name: &str,
    ) -> Result<bool> {
        validate_single_component_name(src_name)?;
        validate_single_component_name(dst_name)?;
        if !self.child_exists_nofollow(src_name)? {
            return Ok(false);
        }
        #[cfg(test)]
        if let Some(hook) = TEST_BEFORE_RENAME_CHILD_HOOK.with(|cell| cell.borrow_mut().take()) {
            hook(dst_dir.canonical_path());
        }
        #[cfg(unix)]
        {
            use std::ffi::CString;
            use std::os::unix::io::AsRawFd;

            let c_src = CString::new(src_name)?;
            let c_dst = CString::new(dst_name)?;
            if unsafe {
                libc::renameat(
                    self.dir_fd.as_raw_fd(),
                    c_src.as_ptr(),
                    dst_dir.dir_fd.as_raw_fd(),
                    c_dst.as_ptr(),
                )
            } != 0
            {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::NotFound {
                    dst_dir.verify("destination directory after renameat ENOENT")?;
                    if !self.child_exists_nofollow(src_name)? {
                        return Ok(false);
                    }
                    return Err(err).with_context(|| {
                        format!(
                            "Failed to move {} to {}: renameat returned ENOENT while source still exists (destination directory detached or missing)",
                            self.canonical.join(src_name).display(),
                            dst_dir.canonical.join(dst_name).display()
                        )
                    });
                }
                return Err(err).with_context(|| {
                    format!(
                        "Failed to move {} to {}",
                        self.canonical.join(src_name).display(),
                        dst_dir.canonical.join(dst_name).display()
                    )
                });
            }
            Ok(true)
        }
        #[cfg(not(unix))]
        {
            let src = self.canonical.join(src_name);
            let dst = dst_dir.canonical.join(dst_name);
            match std::fs::rename(&src, &dst) {
                Ok(()) => Ok(true),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    dst_dir.verify("destination directory after rename ENOENT")?;
                    if !self.child_exists_nofollow(src_name)? {
                        return Ok(false);
                    }
                    Err(e).with_context(|| {
                        format!(
                            "Failed to move {} to {}: rename returned ENOENT while source still exists",
                            src.display(),
                            dst.display()
                        )
                    })
                }
                Err(e) => Err(e).with_context(|| {
                    format!("Failed to move {} to {}", src.display(), dst.display())
                }),
            }
        }
    }

    /// Atomically remove a regular single-component child file ONLY if it
    /// still matches `expected_id` and `expected_bytes` (isolating it before
    /// verification and restoring via no-replace on mismatch so a concurrent
    /// replacement is never unlinked) (Round 77 P2-3).
    pub(crate) fn remove_child_file_if_matches(
        &self,
        file_name: &str,
        expected_id: Option<(u64, u64)>,
        expected_bytes: &[u8],
    ) -> Result<bool> {
        validate_single_component_name(file_name)?;
        #[cfg(unix)]
        {
            use std::ffi::CString;
            use std::io::Read;
            use std::os::unix::fs::MetadataExt;
            use std::os::unix::io::{AsRawFd, FromRawFd};

            let dir_fd = self.dir_fd.as_raw_fd();
            let c_name = CString::new(file_name)?;
            let iso = match IsolatedLiveChild::isolate(dir_fd, &c_name, dir_fd, "cryo-rmiso") {
                Ok(iso) => iso,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
                Err(e) => {
                    return Err(e).with_context(|| {
                        format!(
                            "failed to isolate {} for conditional removal",
                            self.canonical.join(file_name).display()
                        )
                    });
                }
            };
            let matches = (|| -> Result<bool> {
                let mut st: libc::stat = unsafe { std::mem::zeroed() };
                if unsafe {
                    libc::fstatat(
                        iso.dir_fd(),
                        iso.c_item().as_ptr(),
                        &mut st,
                        libc::AT_SYMLINK_NOFOLLOW,
                    )
                } != 0
                {
                    return Err(std::io::Error::last_os_error()).context("stat isolated file");
                }
                if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
                    return Ok(false);
                }
                let fd = unsafe {
                    libc::openat(
                        iso.dir_fd(),
                        iso.c_item().as_ptr(),
                        libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
                    )
                };
                if fd < 0 {
                    return Err(std::io::Error::last_os_error()).context("open isolated file");
                }
                let file = unsafe { std::fs::File::from_raw_fd(fd) };
                let meta = file.metadata().context("stat opened isolated file")?;
                if !meta.is_file() || expected_id.is_some_and(|id| id != (meta.dev(), meta.ino())) {
                    return Ok(false);
                }
                let mut buf = Vec::new();
                file.take((expected_bytes.len() as u64).saturating_add(1))
                    .read_to_end(&mut buf)
                    .context("read isolated file")?;
                Ok(buf == expected_bytes)
            })();
            match matches {
                Ok(true) => {
                    iso.remove_item_and_dir();
                    let _ = self.sync_dir();
                    Ok(true)
                }
                other => {
                    if let Err(restore_err) = restore_isolated_noreplace(&iso, dir_fd, &c_name) {
                        let _ = self.sync_dir();
                        let rec = iso.recovery_path(&self.canonical);
                        anyhow::bail!(
                            "failed to restore mismatched {} from {} ({restore_err}); preserved at {}",
                            self.canonical.join(file_name).display(),
                            rec.display(),
                            rec.display()
                        );
                    }
                    let _ = iso.remove_empty_dir();
                    let _ = self.sync_dir();
                    other
                }
            }
        }
        #[cfg(not(unix))]
        {
            let Some((bytes, id, _)) = self.read_child_file_with_id_and_mode_bounded(
                file_name,
                (expected_bytes.len() as u64).saturating_add(1),
            )?
            else {
                return Ok(false);
            };
            if id != expected_id || bytes != expected_bytes {
                return Ok(false);
            }
            self.remove_child_file(file_name)?;
            Ok(true)
        }
    }

    /// List sorted regular filenames ending with `suffix` directly under THIS
    /// pinned directory via its open directory descriptor (immune to parent
    /// pathname replacement), skipping hidden/non-UTF-8/invalid entries with
    /// diagnostics (Round 69 P2-2, Round 71 P2-7, Round 72 P2-5, Round 77 P2-3).
    /// Shared FD-anchored directory listing supporting regular files (suffix)
    /// and hidden recovery entries (prefixes such as `.cryo-cas-iso-` or
    /// `.cryo-displaced-`) without duplicating `fdopendir`/`readdir` logic
    /// (Round 81 P1-2, P2-4, P2-10).
    fn list_entries_matching(
        &self,
        include_hidden: bool,
        want_dir: bool,
        predicate: impl Fn(&str) -> bool,
    ) -> Result<Vec<String>> {
        self.verify("before listing pinned directory")?;
        #[cfg(test)]
        if TEST_FORCE_LIST_DIR_EIO.with(|f| f.replace(false)) {
            #[cfg(unix)]
            return Err(std::io::Error::from_raw_os_error(libc::EIO))
                .with_context(|| format!("failed to read directory {}", self.canonical.display()));
            #[cfg(not(unix))]
            return Err(std::io::Error::other("injected directory listing EIO"))
                .with_context(|| format!("failed to read directory {}", self.canonical.display()));
        }
        #[cfg(unix)]
        if crate::persistence::clear_errno_for_readdir() {
            use std::ffi::CStr;
            use std::os::unix::io::AsRawFd;

            let dir_fd = self.dir_fd.as_raw_fd();
            let dup_fd = unsafe {
                libc::openat(
                    dir_fd,
                    c".".as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
                )
            };
            if dup_fd < 0 {
                return Err(std::io::Error::last_os_error()).with_context(|| {
                    format!("failed to read directory {}", self.canonical.display())
                });
            }
            let dirp = unsafe { libc::fdopendir(dup_fd) };
            if dirp.is_null() {
                let err = std::io::Error::last_os_error();
                unsafe {
                    libc::close(dup_fd);
                }
                return Err(err).with_context(|| {
                    format!("failed to read directory {}", self.canonical.display())
                });
            }
            struct DirHandle(*mut libc::DIR);
            impl Drop for DirHandle {
                fn drop(&mut self) {
                    unsafe {
                        libc::closedir(self.0);
                    }
                }
            }
            let handle = DirHandle(dirp);
            let mut names = Vec::new();
            loop {
                let _ = crate::persistence::clear_errno_for_readdir();
                let ent = unsafe { libc::readdir(handle.0) };
                if ent.is_null() {
                    let err = std::io::Error::last_os_error();
                    if err.raw_os_error().unwrap_or(0) != 0 {
                        return Err(err).with_context(|| {
                            format!(
                                "failed while reading directory {}",
                                self.canonical.display()
                            )
                        });
                    }
                    break;
                }
                let raw_c = unsafe { CStr::from_ptr((*ent).d_name.as_ptr()) };
                let bytes = raw_c.to_bytes();
                if bytes == b"." || bytes == b".." {
                    continue;
                }
                let name = match std::str::from_utf8(bytes) {
                    Ok(s) => s.to_string(),
                    Err(_) => {
                        eprintln!(
                            "Warning: skipping non-UTF-8 filename {:?} in {}",
                            bytes,
                            self.canonical.display()
                        );
                        continue;
                    }
                };
                if (!include_hidden && name.starts_with('.')) || !predicate(&name) {
                    continue;
                }
                let mut st: libc::stat = unsafe { std::mem::zeroed() };
                if unsafe {
                    libc::fstatat(dir_fd, raw_c.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW)
                } != 0
                {
                    let stat_err = std::io::Error::last_os_error();
                    if stat_err.kind() == std::io::ErrorKind::NotFound {
                        continue;
                    }
                    return Err(stat_err).with_context(|| {
                        format!(
                            "failed to inspect {} while listing directory",
                            self.canonical.join(&name).display()
                        )
                    });
                }
                let mode_type = st.st_mode & libc::S_IFMT;
                if want_dir {
                    if mode_type != libc::S_IFDIR {
                        continue;
                    }
                } else if mode_type != libc::S_IFREG {
                    continue;
                }
                if validate_single_component_name(&name).is_err() {
                    eprintln!(
                        "Warning: skipping unsupported filename '{}' in {}",
                        name,
                        self.canonical.display()
                    );
                    continue;
                }
                names.push(name);
            }
            names.sort();
            return Ok(names);
        }
        let mut names = Vec::new();
        for entry in std::fs::read_dir(&self.canonical)
            .with_context(|| format!("failed to read directory {}", self.canonical.display()))?
        {
            let entry = entry?;
            let raw_name = entry.file_name();
            let name = match raw_name.into_string() {
                Ok(s) => s,
                Err(os) => {
                    eprintln!(
                        "Warning: skipping non-UTF-8 filename {:?} in {}",
                        os,
                        self.canonical.display()
                    );
                    continue;
                }
            };
            if (!include_hidden && name.starts_with('.')) || !predicate(&name) {
                continue;
            }
            let ft = entry.file_type()?;
            if want_dir {
                if !ft.is_dir() {
                    continue;
                }
            } else if !ft.is_file() {
                continue;
            }
            if validate_single_component_name(&name).is_err() {
                eprintln!(
                    "Warning: skipping unsupported filename '{}' in {}",
                    name,
                    self.canonical.display()
                );
                continue;
            }
            names.push(name);
        }
        self.verify("after listing pinned directory")?;
        names.sort();
        Ok(names)
    }

    pub(crate) fn list_filenames_with_suffix(&self, suffix: &str) -> Result<Vec<String>> {
        self.list_entries_matching(false, false, |name| name.ends_with(suffix))
    }

    /// List sorted hidden regular files directly under THIS pinned directory
    /// matching `prefix` and `suffix` (e.g. `.cryo-displaced-*.json`)
    /// (Round 81 P2-10).
    pub(crate) fn list_hidden_files_with_prefix_suffix(
        &self,
        prefix: &str,
        suffix: &str,
    ) -> Result<Vec<String>> {
        self.list_entries_matching(true, false, |name| {
            name.starts_with(prefix) && name.ends_with(suffix)
        })
    }

    /// Recover every `.cryo-cas-iso-<file_name>` directory directly under THIS
    /// pinned directory under a caller-held lock (Round 81 P1-2, P2-4).
    pub(crate) fn recover_all_interrupted_cas_in_pin(&self) -> Result<bool> {
        let iso_dirs = self.list_entries_matching(true, true, |name| {
            name.starts_with(CAS_ISO_PREFIX) && name.len() > CAS_ISO_PREFIX.len()
        })?;
        let mut recovered_any = false;
        for iso_dir in iso_dirs {
            if let Some(target_name) = iso_dir.strip_prefix(CAS_ISO_PREFIX) {
                if validate_single_component_name(target_name).is_ok()
                    && self.recover_interrupted_cas_in_pin(target_name)?
                {
                    recovered_any = true;
                }
            }
        }
        Ok(recovered_any)
    }

    /// List sorted `.md` filenames directly under THIS pinned directory.
    pub fn list_md_filenames(&self) -> Result<Vec<String>> {
        self.list_filenames_with_suffix(".md")
    }

    /// List sorted `.json` filenames directly under THIS pinned directory.
    pub(crate) fn list_json_filenames(&self) -> Result<Vec<String>> {
        self.list_filenames_with_suffix(".json")
    }

    /// Bounded wrapper around [`Self::read_child_file_if_exists_bounded`]
    /// (capped at 64 MiB) returning only the file bytes (Round 66 P1-2,
    /// Round 68 P2-4).
    pub fn read_child_file_if_exists(&self, file_name: &str) -> Result<Option<Vec<u8>>> {
        Ok(self
            .read_child_file_if_exists_bounded(file_name, 64 * 1024 * 1024)?
            .map(|(bytes, _)| bytes))
    }

    /// Atomically stage and publish a single-component child file strictly
    /// relative to THIS pinned directory's open FD (`openat(O_CREAT | O_EXCL |
    /// O_NOFOLLOW)` + `fsync` + `renameat` + `sync_dir`), verifying with
    /// `fstatat(AT_SYMLINK_NOFOLLOW)` that any pre-existing destination is a
    /// regular file (never blocking on a FIFO or replacing a symlink/directory)
    /// and returning the staged file's Unix `(dev, ino)` identity. If
    /// `renameat` succeeds but `sync_dir` fails, wraps the error in
    /// [`PostRenameSyncError`] carrying the published `(dev, ino)` so callers
    /// can still include the published file in guarded rollback (Round 66 P1-2,
    /// P2-8, Round 68 P1-2).
    pub fn write_child_file_atomic_with_id(
        &self,
        file_name: &str,
        data: &[u8],
        mode: u32,
    ) -> Result<Option<(u64, u64)>> {
        self.write_child_file_atomic_with_id_and_sync(file_name, data, mode, &|pin| pin.sync_dir())
    }

    /// Same as [`Self::write_child_file_atomic_with_id`] with an injectable
    /// post-rename directory sync function (used by tests to inject parent
    /// directory fsync failures at every publication stage) (Round 68 P1-2).
    pub fn write_child_file_atomic_with_id_and_sync(
        &self,
        file_name: &str,
        data: &[u8],
        mode: u32,
        sync_fn: &dyn Fn(&Self) -> Result<()>,
    ) -> Result<Option<(u64, u64)>> {
        validate_single_component_name(file_name)?;
        #[cfg(unix)]
        {
            use std::ffi::CString;
            use std::io::Write;
            use std::os::unix::fs::MetadataExt;
            use std::os::unix::io::AsRawFd;

            let dir_fd = self.dir_fd.as_raw_fd();
            let c_name = CString::new(file_name)?;
            // Reject an existing FIFO, symlink, directory, or other special
            // file WITHOUT opening it (so a FIFO with no reader can never
            // block publication).
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            if unsafe { libc::fstatat(dir_fd, c_name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) }
                == 0
            {
                if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
                    anyhow::bail!(
                        "refusing to overwrite non-regular file {}",
                        self.canonical.join(file_name).display()
                    );
                }
            } else {
                let err = std::io::Error::last_os_error();
                if err.kind() != std::io::ErrorKind::NotFound {
                    return Err(err).with_context(|| {
                        format!(
                            "failed to inspect destination {}",
                            self.canonical.join(file_name).display()
                        )
                    });
                }
            }

            // Use a short (`<= 34` bytes), process-wide unique staging name
            // (monotonic counter + random UUIDv4 hex) with O_EXCL collision
            // retry so long leaf names never hit NAME_MAX and rapid multi-file
            // writes never collide (Round 67 P2-3, Round 72 P2-13).
            let (_tmp_name, c_tmp, mut f) = open_exclusive_staged_file(dir_fd, "cryo-tmp", mode)
                .with_context(|| {
                    format!(
                        "failed to stage temporary file for {}",
                        self.canonical.join(file_name).display()
                    )
                })?;
            let renamed = (|| -> Result<(u64, u64)> {
                f.write_all(data).with_context(|| {
                    format!(
                        "failed to write {}",
                        self.canonical.join(file_name).display()
                    )
                })?;
                f.flush()?;
                if unsafe { libc::fchmod(f.as_raw_fd(), (mode & 0o777) as libc::mode_t) } != 0 {
                    return Err(std::io::Error::last_os_error()).with_context(|| {
                        format!(
                            "failed to set mode on {}",
                            self.canonical.join(file_name).display()
                        )
                    });
                }
                f.sync_all()?;
                let meta = f.metadata()?;
                let id = (meta.dev(), meta.ino());
                drop(f);
                #[cfg(test)]
                if let Some(hook) =
                    TEST_BEFORE_PINNED_RENAME_HOOK.with(|cell| cell.borrow_mut().take())
                {
                    hook(&self.canonical, file_name);
                }
                if unsafe { libc::renameat(dir_fd, c_tmp.as_ptr(), dir_fd, c_name.as_ptr()) } != 0 {
                    return Err(std::io::Error::last_os_error()).with_context(|| {
                        format!(
                            "failed to publish {}",
                            self.canonical.join(file_name).display()
                        )
                    });
                }
                Ok(id)
            })();
            match renamed {
                Ok(id) => {
                    // Flush the retained parent directory descriptor after
                    // rename so dependent receipt/cursor writes cannot outlive
                    // a lost rename across power loss (Round 67 P2-5). If sync
                    // fails AFTER rename succeeded, surface a typed
                    // PostRenameSyncError carrying `id` so callers still roll
                    // back this destination cleanly (Round 68 P1-2).
                    if let Err(sync_err) = run_post_rename_sync(self, file_name, sync_fn) {
                        return Err(anyhow::Error::new(PostRenameSyncError {
                            published_id: Some(id),
                            source: sync_err,
                        }));
                    }
                    Ok(Some(id))
                }
                Err(e) => {
                    unsafe {
                        let _ = libc::unlinkat(dir_fd, c_tmp.as_ptr(), 0);
                    }
                    Err(e)
                }
            }
        }
        #[cfg(not(unix))]
        {
            let _ = mode;
            self.verify("before writing pinned chamber child file")?;
            let path = self.canonical.join(file_name);
            crate::persistence::write_durable(&path, data)
                .with_context(|| format!("failed to write {}", path.display()))?;
            if let Err(sync_err) = sync_fn(self) {
                return Err(anyhow::Error::new(PostRenameSyncError {
                    published_id: None,
                    source: sync_err,
                }));
            }
            Ok(None)
        }
    }

    /// Synchronize THIS pinned directory's retained descriptor to durable
    /// storage (tolerating `EINVAL`/`EROFS` on filesystems that do not support
    /// directory fsync) (Round 67 P2-5).
    pub fn sync_dir(&self) -> Result<()> {
        #[cfg(unix)]
        {
            match self.dir_fd.sync_all() {
                Ok(()) => Ok(()),
                Err(e) if matches!(e.raw_os_error(), Some(libc::EINVAL) | Some(libc::EROFS)) => {
                    Ok(())
                }
                Err(e) => Err(e).with_context(|| {
                    format!("failed to sync directory {}", self.canonical.display())
                }),
            }
        }
        #[cfg(not(unix))]
        {
            Ok(())
        }
    }

    /// Verify that a single-component child directory pin still matches BOTH
    /// its own canonical identity AND the current non-following entry under
    /// THIS pinned parent descriptor (catching replacement of `.cryo` alone
    /// while the chamber root stays intact) (Round 67 P2-6).
    pub fn verify_child_dir_pin(
        &self,
        child: &ChamberDirPin,
        child_name: &str,
        stage: &str,
    ) -> Result<()> {
        self.verify(stage)?;
        child.verify(stage)?;
        #[cfg(unix)]
        {
            use std::ffi::CString;
            use std::os::unix::io::AsRawFd;
            let c_name = CString::new(child_name)?;
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            if unsafe {
                libc::fstatat(
                    self.dir_fd.as_raw_fd(),
                    c_name.as_ptr(),
                    &mut st,
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            } != 0
            {
                let err = std::io::Error::last_os_error();
                return Err(err).with_context(|| {
                    format!(
                        "child directory {} disappeared under pinned parent ({stage})",
                        self.canonical.join(child_name).display()
                    )
                });
            }
            if (st.st_mode & libc::S_IFMT) != libc::S_IFDIR
                || (st.st_dev as u64) != child.dev
                || (st.st_ino as u64) != child.ino
            {
                anyhow::bail!(
                    "child directory {} changed identity under pinned parent ({stage}); aborting",
                    self.canonical.join(child_name).display()
                );
            }
        }
        Ok(())
    }

    /// Like [`verify_child_dir_pin`], distinguishing confirmed directory
    /// absence/symlink/replacement (`Ok(false)`) from transient filesystem
    /// inspection errors such as `EIO`/`EACCES`/`EMFILE` (`Err`) so callers
    /// never mistake a transient I/O error for chamber/directory replacement
    /// (Round 74 P2-6).
    pub fn verify_child_dir_pin_checked(
        &self,
        child: &ChamberDirPin,
        child_name: &str,
        stage: &str,
    ) -> Result<bool> {
        if !self.verify_checked(stage)? {
            return Ok(false);
        }
        if !child.verify_checked(stage)? {
            return Ok(false);
        }
        #[cfg(unix)]
        {
            use std::ffi::CString;
            use std::os::unix::io::AsRawFd;
            let c_name = CString::new(child_name)?;
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            if unsafe {
                libc::fstatat(
                    self.dir_fd.as_raw_fd(),
                    c_name.as_ptr(),
                    &mut st,
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            } != 0
            {
                let err = std::io::Error::last_os_error();
                if is_confirmed_dir_absence_or_type_mismatch(&err) {
                    return Ok(false);
                }
                return Err(err).with_context(|| {
                    format!(
                        "failed to inspect child directory {} under pinned parent ({stage})",
                        self.canonical.join(child_name).display()
                    )
                });
            }
            if (st.st_mode & libc::S_IFMT) != libc::S_IFDIR
                || (st.st_dev as u64) != child.dev
                || (st.st_ino as u64) != child.ino
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Roll back a single-component child file strictly relative to THIS pinned
    /// directory's open FD ONLY if the displaced entry matches BOTH
    /// `expected_id` (the `(dev, ino)` we staged) AND `expected_bytes` (the
    /// exact bytes we wrote), using atomic two-file exchange (`RENAME_EXCHANGE`
    /// / `RENAME_SWAP`) or descriptor-relative isolate-and-verify (`renameat`
    /// with `RENAME_NOREPLACE` / `linkat`) so there is ZERO check-to-replacement
    /// race against concurrent edits (Round 66 P1-2, Round 67 P2-7,
    /// Round 68 P2-8).
    pub fn rollback_child_file_if_matches(
        &self,
        file_name: &str,
        expected_id: Option<(u64, u64)>,
        expected_bytes: &[u8],
        prior_bytes: Option<&[u8]>,
        mode: u32,
    ) -> Result<()> {
        self.rollback_child_file_if_matches_with_hook(
            file_name,
            expected_id,
            expected_bytes,
            prior_bytes,
            mode,
            None,
        )
    }

    /// Same as [`Self::rollback_child_file_if_matches`] with an optional hook
    /// invoked immediately after pre-checking and staging the replacement but
    /// before atomic exchange/isolation, enabling deterministic regression
    /// testing of concurrent edits (Round 68 P2-8).
    pub fn rollback_child_file_if_matches_with_hook(
        &self,
        file_name: &str,
        expected_id: Option<(u64, u64)>,
        expected_bytes: &[u8],
        prior_bytes: Option<&[u8]>,
        mode: u32,
        before_replace_hook: Option<&dyn Fn()>,
    ) -> Result<()> {
        validate_single_component_name(file_name)?;
        #[cfg(unix)]
        {
            use std::ffi::CString;
            use std::io::{Read, Write};
            use std::os::unix::fs::MetadataExt;
            use std::os::unix::io::{AsRawFd, FromRawFd};

            let dir_fd = self.dir_fd.as_raw_fd();
            let c_name = CString::new(file_name)?;

            let verify_entry_in = |parent_fd: i32, c_entry: &CString, label: &str| -> Result<()> {
                let raw_fd = unsafe {
                    libc::openat(
                        parent_fd,
                        c_entry.as_ptr(),
                        libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
                    )
                };
                if raw_fd < 0 {
                    let err = std::io::Error::last_os_error();
                    return Err(err).with_context(|| {
                        format!(
                            "refusing rollback of {}: {label} is missing or unreadable",
                            self.canonical.join(file_name).display()
                        )
                    });
                }
                let cur_file = unsafe { std::fs::File::from_raw_fd(raw_fd) };
                let cur_meta = cur_file.metadata()?;
                if !cur_meta.is_file() {
                    anyhow::bail!(
                        "refusing rollback of {}: entry is no longer a regular file",
                        self.canonical.join(file_name).display()
                    );
                }
                if let Some((exp_dev, exp_ino)) = expected_id {
                    if cur_meta.dev() != exp_dev || cur_meta.ino() != exp_ino {
                        anyhow::bail!(
                            "refusing rollback of {}: file identity changed externally",
                            self.canonical.join(file_name).display()
                        );
                    }
                }
                let mut cur_bytes = Vec::new();
                cur_file
                    .take((expected_bytes.len() as u64).saturating_add(1))
                    .read_to_end(&mut cur_bytes)?;
                if cur_bytes.as_slice() != expected_bytes {
                    anyhow::bail!(
                        "refusing rollback of {}: file contents changed in place externally",
                        self.canonical.join(file_name).display()
                    );
                }
                Ok(())
            };
            let verify_entry = |c_entry: &CString, label: &str| -> Result<()> {
                verify_entry_in(dir_fd, c_entry, label)
            };

            let publish_noreplace = |c_src: &CString, c_dst: &CString| -> std::io::Result<()> {
                noreplace_move_staged(dir_fd, c_src, dir_fd, c_dst)
            };

            // Fast non-mutating pre-check before touching the directory.
            verify_entry(&c_name, "staged file")?;

            match prior_bytes {
                Some(orig) => {
                    let (tmp_name, c_tmp, mut f) = open_exclusive_staged_file(
                        dir_fd, "cryo-rbn", mode,
                    )
                    .with_context(|| {
                        format!(
                            "failed to stage rollback restoration for {}",
                            self.canonical.join(file_name).display()
                        )
                    })?;
                    let staged_id = (|| -> Result<(u64, u64)> {
                        f.write_all(orig)?;
                        f.flush()?;
                        if unsafe { libc::fchmod(f.as_raw_fd(), (mode & 0o777) as libc::mode_t) }
                            != 0
                        {
                            return Err(std::io::Error::last_os_error().into());
                        }
                        f.sync_all()?;
                        let meta = f.metadata()?;
                        Ok((meta.dev(), meta.ino()))
                    })();
                    drop(f);
                    let staged_id = match staged_id {
                        Ok(id) => id,
                        Err(e) => {
                            unsafe {
                                let _ = libc::unlinkat(dir_fd, c_tmp.as_ptr(), 0);
                            }
                            return Err(e);
                        }
                    };

                    if let Some(hook) = before_replace_hook {
                        hook();
                    }

                    // Prefer atomic two-entry exchange (`RENAME_EXCHANGE` /
                    // `RENAME_SWAP`): `c_name` atomically becomes `orig` (zero
                    // missing-file window) while `c_tmp` atomically isolates
                    // the displaced live entry for exact post-isolation
                    // verification (Round 68 P2-8).
                    match crate::persistence::renameat_dir_exchange(dir_fd, &c_tmp, &c_name) {
                        Ok(()) => match verify_entry(&c_tmp, "displaced file") {
                            Ok(()) => {
                                unsafe {
                                    let _ = libc::unlinkat(dir_fd, c_tmp.as_ptr(), 0);
                                }
                                self.sync_dir()?;
                                Ok(())
                            }
                            Err(mismatch_err) => {
                                #[cfg(test)]
                                if let Some(hook) = TEST_AFTER_ROLLBACK_EXCHANGE_HOOK
                                    .with(|cell| cell.borrow_mut().take())
                                {
                                    hook(&self.canonical.join(file_name));
                                }
                                // Only swap back if `c_name` still holds our
                                // staged inode so we never clobber yet another
                                // concurrent replacement.
                                let mut cur_st: libc::stat = unsafe { std::mem::zeroed() };
                                let still_staged = unsafe {
                                    libc::fstatat(
                                        dir_fd,
                                        c_name.as_ptr(),
                                        &mut cur_st,
                                        libc::AT_SYMLINK_NOFOLLOW,
                                    )
                                } == 0
                                    && (cur_st.st_dev as u64, cur_st.st_ino as u64) == staged_id;
                                let recovery_path = self.canonical.join(&tmp_name);
                                if !still_staged {
                                    let _ = self.sync_dir();
                                    return Err(mismatch_err).with_context(|| {
                                        format!(
                                            "rollback undo skipped because {} changed again; displaced entry preserved at {}",
                                            self.canonical.join(file_name).display(),
                                            recovery_path.display()
                                        )
                                    });
                                }
                                match crate::persistence::renameat_dir_exchange(
                                    dir_fd, &c_tmp, &c_name,
                                ) {
                                    Ok(()) => {
                                        // Verify `c_tmp` actually received our
                                        // unmodified staged rollback file (BOTH
                                        // `(dev, ino) == staged_id` AND exact
                                        // bytes `== orig`) before unlinking it so
                                        // an in-place concurrent edit during the
                                        // exchange window is NEVER deleted
                                        // (Round 69 P2-9, Round 70 P2-15, Round 72 P3-2).
                                        let swapped_is_ours = {
                                            let fd = unsafe {
                                                libc::openat(
                                                    dir_fd,
                                                    c_tmp.as_ptr(),
                                                    libc::O_RDONLY
                                                        | libc::O_NOFOLLOW
                                                        | libc::O_NONBLOCK
                                                        | libc::O_CLOEXEC,
                                                )
                                            };
                                            if fd < 0 {
                                                false
                                            } else {
                                                let f = unsafe { std::fs::File::from_raw_fd(fd) };
                                                f.metadata().ok().is_some_and(|m| {
                                                    m.is_file() && (m.dev(), m.ino()) == staged_id
                                                }) && {
                                                    let mut rb_buf = Vec::new();
                                                    f.take((orig.len() as u64).saturating_add(1))
                                                        .read_to_end(&mut rb_buf)
                                                        .is_ok()
                                                        && rb_buf.as_slice() == orig
                                                }
                                            }
                                        };
                                        if swapped_is_ours {
                                            unsafe {
                                                let _ = libc::unlinkat(dir_fd, c_tmp.as_ptr(), 0);
                                            }
                                            let _ = self.sync_dir();
                                            Err(mismatch_err)
                                        } else {
                                            let _ = self.sync_dir();
                                            Err(mismatch_err).with_context(|| {
                                                format!(
                                                    "rollback undo restored external file at {}, but exchanged temp file was modified in place; preserved at {}",
                                                    self.canonical.join(file_name).display(),
                                                    recovery_path.display()
                                                )
                                            })
                                        }
                                    }
                                    Err(undo_err) => {
                                        let _ = self.sync_dir();
                                        Err(mismatch_err).with_context(|| {
                                            format!(
                                                "rollback undo exchange failed ({undo_err}); displaced external entry preserved at {}",
                                                recovery_path.display()
                                            )
                                        })
                                    }
                                }
                            }
                        },
                        Err(e)
                            if matches!(
                                e.raw_os_error(),
                                Some(libc::ENOSYS) | Some(libc::EINVAL) | Some(libc::EOPNOTSUPP)
                            ) =>
                        {
                            // Fallback for filesystems without atomic exchange:
                            // atomically isolate live entry into a private
                            // directory via ONE `renameat`, verify, and publish
                            // `c_tmp` with no-replace. Distinguish genuine
                            // destination collisions (`AlreadyExists`) from
                            // publication errors (`EIO`, etc.) so original
                            // recovery bytes in `c_tmp` are NEVER deleted on
                            // publication failure (Round 71 P2-13, P2-15).
                            let iso = match IsolatedLiveChild::isolate(
                                dir_fd, &c_name, dir_fd, "cryo-rbi",
                            ) {
                                Ok(iso) => iso,
                                Err(err) => {
                                    unsafe {
                                        let _ = libc::unlinkat(dir_fd, c_tmp.as_ptr(), 0);
                                    }
                                    return Err(err).with_context(|| {
                                        format!(
                                            "failed to isolate {} during rollback",
                                            self.canonical.join(file_name).display()
                                        )
                                    });
                                }
                            };
                            match verify_entry_in(iso.dir_fd(), iso.c_item(), "isolated file") {
                                Ok(()) => {
                                    #[cfg(test)]
                                    let pub_res = if TEST_FORCE_ROLLBACK_PUBLISH_EIO
                                        .with(|f| f.replace(false))
                                    {
                                        Err(std::io::Error::from_raw_os_error(libc::EIO))
                                    } else {
                                        publish_noreplace(&c_tmp, &c_name)
                                    };
                                    #[cfg(not(test))]
                                    let pub_res = publish_noreplace(&c_tmp, &c_name);
                                    if let Err(pub_err) = pub_res {
                                        if pub_err.kind() == std::io::ErrorKind::AlreadyExists {
                                            unsafe {
                                                let _ = libc::unlinkat(dir_fd, c_tmp.as_ptr(), 0);
                                            }
                                            iso.remove_item_and_dir();
                                            let _ = self.sync_dir();
                                            return Err(pub_err).with_context(|| {
                                                format!(
                                                    "refusing rollback of {}: concurrent replacement appeared during restore",
                                                    self.canonical.join(file_name).display()
                                                )
                                            });
                                        }
                                        // Non-collision publication error:
                                        // PRESERVE `c_tmp` (holding `orig`)
                                        // untouched, attempt safe restoration
                                        // of `iso` back to `c_name`, and report
                                        // exact recovery paths (Round 71 P2-15).
                                        let orig_recovery = self.canonical.join(&tmp_name);
                                        let restore_note = match noreplace_move_staged(
                                            iso.dir_fd(),
                                            iso.c_item(),
                                            dir_fd,
                                            &c_name,
                                        ) {
                                            Ok(()) => {
                                                let rm_note = match iso.remove_empty_dir() {
                                                    Ok(()) => String::new(),
                                                    Err(rm_err) => format!(
                                                        "; isolation cleanup failed ({rm_err}) at {}",
                                                        self.canonical.join(&iso.dir_name).display()
                                                    ),
                                                };
                                                format!(
                                                    "restored staged file at {}; original rollback copy preserved at {}{rm_note}",
                                                    self.canonical.join(file_name).display(),
                                                    orig_recovery.display()
                                                )
                                            }
                                            Err(restore_err) => format!(
                                                "restore of isolated copy failed ({restore_err}); original rollback copy preserved at {} and isolated staged copy preserved at {}",
                                                orig_recovery.display(),
                                                iso.recovery_path(&self.canonical).display()
                                            ),
                                        };
                                        let _ = self.sync_dir();
                                        return Err(pub_err).with_context(|| {
                                            format!(
                                                "failed to publish rollback restoration of {} ({restore_note})",
                                                self.canonical.join(file_name).display()
                                            )
                                        });
                                    }
                                    iso.remove_item_and_dir();
                                    self.sync_dir()?;
                                    Ok(())
                                }
                                Err(mismatch_err) => {
                                    unsafe {
                                        let _ = libc::unlinkat(dir_fd, c_tmp.as_ptr(), 0);
                                    }
                                    if let Err(restore_err) = noreplace_move_staged(
                                        iso.dir_fd(),
                                        iso.c_item(),
                                        dir_fd,
                                        &c_name,
                                    ) {
                                        let _ = self.sync_dir();
                                        return Err(mismatch_err).with_context(|| {
                                            format!(
                                                "failed to restore concurrently modified {} ({restore_err}); displaced copy preserved at {}",
                                                self.canonical.join(file_name).display(),
                                                iso.recovery_path(&self.canonical).display()
                                            )
                                        });
                                    }
                                    let rm_res = iso.remove_empty_dir();
                                    let _ = self.sync_dir();
                                    if let Err(rm_err) = rm_res {
                                        return Err(mismatch_err).with_context(|| {
                                            format!(
                                                "additionally failed to remove isolation directory {} ({rm_err})",
                                                self.canonical.join(&iso.dir_name).display()
                                            )
                                        });
                                    }
                                    Err(mismatch_err)
                                }
                            }
                        }
                        Err(e) => {
                            unsafe {
                                let _ = libc::unlinkat(dir_fd, c_tmp.as_ptr(), 0);
                            }
                            Err(e).with_context(|| {
                                format!(
                                    "failed to exchange {} during rollback",
                                    self.canonical.join(file_name).display()
                                )
                            })
                        }
                    }
                }
                None => {
                    if let Some(hook) = before_replace_hook {
                        hook();
                    }
                    // Reject non-regular destination before isolation.
                    let mut st: libc::stat = unsafe { std::mem::zeroed() };
                    if unsafe {
                        libc::fstatat(dir_fd, c_name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW)
                    } != 0
                    {
                        let err = std::io::Error::last_os_error();
                        return Err(err).with_context(|| {
                            format!(
                                "refusing rollback removal of {}: file is missing or unreadable",
                                self.canonical.join(file_name).display()
                            )
                        });
                    }
                    if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
                        anyhow::bail!(
                            "refusing rollback removal of {}: entry is not a regular file",
                            self.canonical.join(file_name).display()
                        );
                    }
                    // Isolate into a brand-new exclusive private directory via
                    // ONE `renameat` first, then verify the isolated inode and
                    // exact bytes before unlinking (Round 68 P2-8, Round 71 P2-13).
                    let iso = match IsolatedLiveChild::isolate(dir_fd, &c_name, dir_fd, "cryo-rbi")
                    {
                        Ok(iso) => iso,
                        Err(err) => {
                            return Err(err).with_context(|| {
                                format!(
                                    "failed to isolate {} for rollback removal",
                                    self.canonical.join(file_name).display()
                                )
                            });
                        }
                    };
                    match verify_entry_in(iso.dir_fd(), iso.c_item(), "isolated file") {
                        Ok(()) => {
                            if unsafe { libc::unlinkat(iso.dir_fd(), iso.c_item().as_ptr(), 0) }
                                != 0
                            {
                                let err = std::io::Error::last_os_error();
                                if err.kind() != std::io::ErrorKind::NotFound {
                                    return Err(err).with_context(|| {
                                        format!(
                                            "failed to unlink isolated rolled-back {}",
                                            self.canonical.join(file_name).display()
                                        )
                                    });
                                }
                            }
                            if let Err(rm_err) = iso.remove_empty_dir() {
                                let _ = self.sync_dir();
                                return Err(rm_err).with_context(|| {
                                    format!(
                                        "rolled back {} but failed to clean up isolation directory {}",
                                        self.canonical.join(file_name).display(),
                                        self.canonical.join(&iso.dir_name).display()
                                    )
                                });
                            }
                            self.sync_dir()?;
                            Ok(())
                        }
                        Err(mismatch_err) => {
                            if let Err(restore_err) =
                                noreplace_move_staged(iso.dir_fd(), iso.c_item(), dir_fd, &c_name)
                            {
                                let _ = self.sync_dir();
                                return Err(mismatch_err).with_context(|| {
                                    format!(
                                        "failed to restore concurrently modified {} ({restore_err}); displaced copy preserved at {}",
                                        self.canonical.join(file_name).display(),
                                        iso.recovery_path(&self.canonical).display()
                                    )
                                });
                            }
                            let rm_res = iso.remove_empty_dir();
                            let _ = self.sync_dir();
                            if let Err(rm_err) = rm_res {
                                return Err(mismatch_err).with_context(|| {
                                    format!(
                                        "additionally failed to remove isolation directory {} ({rm_err})",
                                        self.canonical.join(&iso.dir_name).display()
                                    )
                                });
                            }
                            Err(mismatch_err)
                        }
                    }
                }
            }
        }
        #[cfg(not(unix))]
        {
            let _ = (expected_id, mode);
            self.verify("before rolling back pinned child file")?;
            if let Some(hook) = before_replace_hook {
                hook();
            }
            let path = self.canonical.join(file_name);
            let cur_bytes = std::fs::read(&path)?;
            if cur_bytes.as_slice() != expected_bytes {
                anyhow::bail!(
                    "refusing rollback of {}: file contents changed externally",
                    path.display()
                );
            }
            match prior_bytes {
                Some(orig) => crate::persistence::write_durable(&path, orig)?,
                None => {
                    if let Err(e) = std::fs::remove_file(&path) {
                        if e.kind() != std::io::ErrorKind::NotFound {
                            return Err(e.into());
                        }
                    }
                }
            }
            Ok(())
        }
    }

    /// Remove a single-component child file strictly relative to THIS pinned
    /// directory's open FD (`unlinkat(..., 0)`), returning `Ok(true)` if removed
    /// and `Ok(false)` if already absent, so a concurrent directory swap at the
    /// pathname can NEVER unlink a file inside a replacement directory
    /// (Round 64 P2-8, Round 77 P2-1).
    pub fn remove_child_file_if_exists(&self, file_name: &str) -> Result<bool> {
        validate_single_component_name(file_name)?;
        #[cfg(unix)]
        {
            use std::ffi::CString;
            use std::os::unix::io::AsRawFd;

            let c_name = CString::new(file_name)?;
            let rc = unsafe { libc::unlinkat(self.dir_fd.as_raw_fd(), c_name.as_ptr(), 0) };
            if rc != 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::NotFound {
                    return Ok(false);
                }
                return Err(err).with_context(|| {
                    format!(
                        "failed to remove {}",
                        self.canonical.join(file_name).display()
                    )
                });
            }
            Ok(true)
        }
        #[cfg(not(unix))]
        {
            self.verify("before removing pinned chamber child file")?;
            let path = self.canonical.join(file_name);
            match std::fs::remove_file(&path) {
                Ok(()) => Ok(true),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
                Err(e) => Err(e).with_context(|| format!("failed to remove {}", path.display())),
            }
        }
    }

    /// Remove a single-component child file strictly relative to THIS pinned
    /// directory's open FD (`unlinkat(..., 0)`), ignoring `NotFound`.
    pub(crate) fn remove_child_file(&self, file_name: &str) -> Result<()> {
        let _ = self.remove_child_file_if_exists(file_name)?;
        Ok(())
    }

    /// True when `path` is an absolute path resolving to the exact same
    /// canonical directory and Unix `(dev, ino)` identity as this pin
    /// (Round 64 P2-3).
    pub fn matches_dir(&self, path: &Path) -> bool {
        if !path.is_absolute() {
            return false;
        }
        let Ok(resolved) = path.canonicalize() else {
            return false;
        };
        if resolved != self.canonical {
            return false;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let Ok(meta) = std::fs::metadata(&resolved) else {
                return false;
            };
            meta.is_dir() && meta.dev() == self.dev && meta.ino() == self.ino
        }
        #[cfg(not(unix))]
        {
            resolved.is_dir()
        }
    }

    pub fn canonical_path(&self) -> &Path {
        &self.canonical
    }

    /// Like [`verify`], returning `Ok(true)` when the pinned directory still
    /// matches its original identity and path, `Ok(false)` ONLY when absence,
    /// non-directory/symlink replacement, inode change, or path retargeting is
    /// confirmed, and `Err` on transient filesystem I/O errors such as `EIO`,
    /// `EACCES`, or `EMFILE` (Round 74 P2-6).
    pub fn verify_checked(&self, stage: &str) -> Result<bool> {
        #[cfg(test)]
        {
            let mut inject = TEST_FORCE_NEXT_PIN_VERIFY_EIO.with(|c| c.replace(false));
            if !inject {
                if let Ok(mut map) = TEST_FORCE_PIN_VERIFY_EIO_FOR_PATH.lock() {
                    let key = (self.canonical.clone(), stage.to_string());
                    if let Some(remaining) = map.get_mut(&key) {
                        if *remaining > 0 {
                            *remaining -= 1;
                            if *remaining == 0 {
                                map.remove(&key);
                            }
                            inject = true;
                        }
                    }
                }
            }
            if inject {
                #[cfg(unix)]
                let io_err = std::io::Error::from_raw_os_error(libc::EIO);
                #[cfg(not(unix))]
                let io_err = std::io::Error::other("injected verification I/O error");
                return Err(io_err).with_context(|| {
                    format!(
                        "injected directory pin verification I/O error for {} ({stage})",
                        self.canonical.display()
                    )
                });
            }
        }
        let meta = match std::fs::symlink_metadata(&self.canonical) {
            Ok(meta) => meta,
            Err(err) if is_confirmed_dir_absence_or_type_mismatch(&err) => return Ok(false),
            Err(err) => {
                return Err(err).with_context(|| {
                    format!(
                        "chamber directory {} could not be inspected ({stage})",
                        self.canonical.display()
                    )
                });
            }
        };
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Ok(false);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if meta.dev() != self.dev || meta.ino() != self.ino {
                return Ok(false);
            }
        }
        let resolved_canonical = match self.canonical.canonicalize() {
            Ok(p) => p,
            Err(err) if is_confirmed_dir_absence_or_type_mismatch(&err) => return Ok(false),
            Err(err) => {
                return Err(err).with_context(|| {
                    format!(
                        "chamber directory {} could not be canonicalized ({stage})",
                        self.canonical.display()
                    )
                });
            }
        };
        if resolved_canonical != self.canonical {
            return Ok(false);
        }
        let resolved_orig = match self.orig_dir.canonicalize() {
            Ok(p) => p,
            Err(err) if is_confirmed_dir_absence_or_type_mismatch(&err) => return Ok(false),
            Err(err) => {
                return Err(err).with_context(|| {
                    format!(
                        "chamber path {} could not be resolved ({stage})",
                        self.orig_dir.display()
                    )
                });
            }
        };
        Ok(resolved_orig == self.canonical)
    }

    pub fn verify(&self, stage: &str) -> Result<()> {
        #[cfg(test)]
        {
            let key = (self.canonical.clone(), stage.to_string());
            let inject = TEST_FORCE_PIN_VERIFY_EIO_FOR_PATH
                .lock()
                .ok()
                .and_then(|mut map| {
                    let count = map.get_mut(&key)?;
                    if *count > 0 {
                        *count -= 1;
                        let rem = *count;
                        if rem == 0 {
                            map.remove(&key);
                        }
                        Some(true)
                    } else {
                        None
                    }
                })
                .unwrap_or(false);
            if inject {
                #[cfg(unix)]
                return Err(std::io::Error::from_raw_os_error(libc::EIO)).with_context(|| {
                    format!(
                        "injected directory pin verification I/O error for {} ({stage})",
                        self.canonical.display()
                    )
                });
                #[cfg(not(unix))]
                return Err(std::io::Error::other("injected pin verify EIO")).with_context(|| {
                    format!(
                        "injected directory pin verification I/O error for {} ({stage})",
                        self.canonical.display()
                    )
                });
            }
        }
        let meta = std::fs::symlink_metadata(&self.canonical).with_context(|| {
            format!(
                "chamber directory {} disappeared or could not be inspected ({stage})",
                self.canonical.display()
            )
        })?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            anyhow::bail!(
                "chamber directory {} was replaced by a non-directory or symlink ({stage}); aborting to protect replacement",
                self.canonical.display()
            );
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if meta.dev() != self.dev || meta.ino() != self.ino {
                anyhow::bail!(
                    "chamber directory {} changed identity ({stage}); aborting to protect replacement directory",
                    self.canonical.display()
                );
            }
        }
        let resolved_canonical = self.canonical.canonicalize().with_context(|| {
            format!(
                "chamber directory {} could no longer be canonicalized ({stage})",
                self.canonical.display()
            )
        })?;
        if resolved_canonical != self.canonical {
            anyhow::bail!(
                "chamber directory {} moved to {} ({stage}); aborting to protect replacement directory",
                self.canonical.display(),
                resolved_canonical.display()
            );
        }
        let resolved_orig = self.orig_dir.canonicalize().with_context(|| {
            format!(
                "chamber path {} could no longer be resolved ({stage})",
                self.orig_dir.display()
            )
        })?;
        if resolved_orig != self.canonical {
            anyhow::bail!(
                "chamber path {} was retargeted from {} to {} ({stage}); aborting to protect replacement directory",
                self.orig_dir.display(),
                self.canonical.display(),
                resolved_orig.display()
            );
        }
        Ok(())
    }
}

pub(crate) fn is_confirmed_dir_absence_or_type_mismatch(err: &std::io::Error) -> bool {
    if err.kind() == std::io::ErrorKind::NotFound {
        return true;
    }
    #[cfg(unix)]
    if matches!(err.raw_os_error(), Some(libc::ENOENT) | Some(libc::ENOTDIR)) {
        return true;
    }
    false
}

const RESET_TX_MARKER: &str = "reset-in-progress.json";

#[derive(serde::Serialize, serde::Deserialize)]
struct ResetTxMarker {
    archive_name: String,
    #[serde(default)]
    generation_rotated: bool,
}

#[cfg(test)]
thread_local! {
    /// When set, `archive_runtime_with_pin` aborts with an injected error right
    /// after moving `messages/` and before moving `.cryo/reply-obligation.json`
    /// so tests can deterministically exercise crash recovery (Round 79 P2-6).
    pub(crate) static TEST_FAIL_RESET_BEFORE_OBLIGATION_MOVE: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };

    /// When set, `archive_runtime_with_pin` aborts with an injected error right
    /// after persisting `.cryo/reset-in-progress.json` (and rotating
    /// generation) and BEFORE moving `messages/` or `todo.json` so tests can
    /// verify the shared reset recovery barrier across writers and startup
    /// (Round 80 P1-2).
    pub(crate) static TEST_FAIL_RESET_AFTER_MARKER_WRITE: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// Non-creating check for a pending interrupted reset transaction marker
/// relative to `dir_pin` (Round 80 P1-2).
pub(crate) fn has_pending_reset_marker_in_pin(dir_pin: &ChamberDirPin) -> Result<bool> {
    let Some(cryo_pin) = dir_pin.open_existing_child_dir_pin(".cryo")? else {
        return Ok(false);
    };
    cryo_pin.child_exists_nofollow(RESET_TX_MARKER)
}

fn finish_interrupted_reset_locked(
    dir_pin: &ChamberDirPin,
    cryo_pin: &ChamberDirPin,
    marker: ResetTxMarker,
) -> Result<()> {
    validate_single_component_name(&marker.archive_name)?;
    let history_pin = dir_pin.open_or_create_child_dir_pin("history")?;
    dir_pin.verify_child_dir_pin(&history_pin, "history", "completing interrupted reset")?;
    let archive_pin = history_pin.open_or_create_child_dir_pin(&marker.archive_name)?;
    history_pin.verify_child_dir_pin(
        &archive_pin,
        &marker.archive_name,
        "completing interrupted reset",
    )?;
    if !archive_pin.child_exists_nofollow("calls")?
        && dir_pin.rename_child_to("calls", &archive_pin, "calls")?
    {
        archive_pin.sync_dir()?;
        dir_pin.sync_dir()?;
    }
    if !marker.generation_rotated {
        rotate_chamber_generation_with_pin(dir_pin)?;
        let rotated_bytes = serde_json::to_vec(&ResetTxMarker {
            archive_name: marker.archive_name,
            generation_rotated: true,
        })?;
        cryo_pin.write_child_file_atomic_with_id(RESET_TX_MARKER, &rotated_bytes, 0o600)?;
        cryo_pin.sync_dir()?;
    }
    finish_reset_archive_items(dir_pin, &history_pin, &archive_pin, cryo_pin)?;
    Ok(())
}

fn finish_reset_archive_items(
    dir_pin: &ChamberDirPin,
    history_pin: &ChamberDirPin,
    archive_pin: &ChamberDirPin,
    cryo_pin: &ChamberDirPin,
) -> Result<()> {
    // Reconcile runtime CAS isolation directories BEFORE archiving canonical
    // runtime files so neither pre-publish nor post-publish leftover isolation
    // dirs can resurrect old-generation TODOs, feedback, or timer state after
    // reset (Round 81 P1-2).
    let _ = dir_pin.recover_interrupted_cas_in_pin("todo.json")?;
    let _ = dir_pin.recover_interrupted_cas_in_pin("timer.json")?;
    for name in [
        "cryo.log",
        "cryo-agent.log",
        "todo.json",
        "NOTES.md",
        "messages",
        "timer.json",
    ] {
        dir_pin.verify("before archiving chamber runtime")?;
        if !archive_pin.child_exists_nofollow(name)? {
            dir_pin.rename_child_to(name, archive_pin, name)?;
        }
    }
    #[cfg(test)]
    if TEST_FAIL_RESET_BEFORE_OBLIGATION_MOVE.with(|f| f.replace(false)) {
        anyhow::bail!("injected reset interruption before archiving reply-obligation.json");
    }
    // Archive `.cryo/feedback.json` and any pending reply-obligation journal
    // alongside `messages/` under the durable reset transaction marker so a
    // crash between these moves is finished cleanly before daemon recovery runs
    // (Round 79 P2-6), without ever touching unrelated root project files.
    dir_pin.verify("before finalizing chamber reset")?;
    dir_pin.verify_child_dir_pin(cryo_pin, ".cryo", "before archiving reply obligation")?;
    let _ = cryo_pin.recover_interrupted_cas_in_pin(crate::feedback::FEEDBACK_FILENAME)?;
    if !archive_pin.child_exists_nofollow(crate::feedback::FEEDBACK_FILENAME)? {
        cryo_pin.rename_child_to(
            crate::feedback::FEEDBACK_FILENAME,
            archive_pin,
            crate::feedback::FEEDBACK_FILENAME,
        )?;
    }
    cryo_pin.rename_child_to(
        "reply-obligation.json",
        archive_pin,
        "reply-obligation.json",
    )?;
    // Sync all changed parent directories before clearing the reset marker.
    archive_pin.sync_dir()?;
    history_pin.sync_dir()?;
    cryo_pin.sync_dir()?;
    dir_pin.sync_dir()?;
    cryo_pin.remove_child_file(RESET_TX_MARKER)?;
    cryo_pin.sync_dir()?;
    Ok(())
}

/// Complete an interrupted reset transaction while the caller ALREADY holds
/// `.cryo/.daemon.lock` (preserving the strict `.daemon.lock -> .reset.lock ->
/// .call-requests.lock` lock hierarchy) (Round 80 P1-2).
pub(crate) fn complete_interrupted_reset_holding_daemon_lock(
    dir_pin: &ChamberDirPin,
) -> Result<bool> {
    if !has_pending_reset_marker_in_pin(dir_pin)? {
        return Ok(false);
    }
    let _runtime_locks = lock_call_runtime_for_reset(dir_pin)?;
    complete_interrupted_reset_with_runtime_locks(dir_pin)
}

/// Bounded, cancellation-aware variant of
/// [`complete_interrupted_reset_holding_daemon_lock`] for voice teardown
/// (Round 81 P2-3).
pub(crate) fn complete_interrupted_reset_holding_daemon_lock_cancellable(
    dir_pin: &ChamberDirPin,
    timeout: std::time::Duration,
    is_cancelled: &dyn Fn() -> bool,
) -> Result<bool> {
    if is_cancelled() {
        anyhow::bail!("cancelled before checking interrupted chamber reset");
    }
    if !has_pending_reset_marker_in_pin(dir_pin)? {
        return Ok(false);
    }
    let Some(_runtime_locks) =
        lock_call_runtime_for_reset_cancellable(dir_pin, timeout, is_cancelled)?
    else {
        return Ok(false);
    };
    complete_interrupted_reset_with_runtime_locks(dir_pin)
}

fn complete_interrupted_reset_with_runtime_locks(dir_pin: &ChamberDirPin) -> Result<bool> {
    let Some(cryo_pin) = dir_pin.open_existing_child_dir_pin(".cryo")? else {
        return Ok(false);
    };
    let Some((marker_bytes, _)) = cryo_pin.read_child_file_if_exists_bounded(
        RESET_TX_MARKER,
        crate::persistence::MAX_CONFIG_FILE_BYTES,
    )?
    else {
        return Ok(false);
    };
    let marker: ResetTxMarker =
        serde_json::from_slice(&marker_bytes).context("parse reset-in-progress.json")?;
    finish_interrupted_reset_locked(dir_pin, &cryo_pin, marker)?;
    MessageStore::ensure_dirs_in_pin(dir_pin)?;
    dir_pin.sync_dir()?;
    Ok(true)
}

/// Complete an interrupted reset transaction relative to `dir_pin` by
/// acquiring `.daemon.lock` (non-blocking) followed by `.reset.lock ->
/// .call-requests.lock`. Returns `Ok(false)` when no marker exists or when
/// `.daemon.lock` is currently held by another owner (callers must still check
/// [`has_pending_reset_marker_in_pin`] under `.reset.lock` and fail closed)
/// (Round 80 P1-2).
pub(crate) fn complete_interrupted_reset_if_any_in_pin(dir_pin: &ChamberDirPin) -> Result<bool> {
    if !has_pending_reset_marker_in_pin(dir_pin)? {
        return Ok(false);
    }
    let canonical = dir_pin.canonical_path();
    let _daemon_lock = match crate::persistence::FileLock::try_lock_exclusive_in_existing_dir(
        canonical,
        &daemon_lock_path(canonical),
    ) {
        Ok(Some(lock)) => lock,
        Ok(None) => return Ok(false),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    complete_interrupted_reset_holding_daemon_lock(dir_pin)
}

/// Bounded, cancellation-aware variant of
/// [`complete_interrupted_reset_if_any_in_pin`] so voice mutations waiting on a
/// held `.reset.lock` or `.call-requests.lock` abort promptly on session
/// cancellation (Round 81 P2-3).
pub(crate) fn complete_interrupted_reset_if_any_in_pin_cancellable(
    dir_pin: &ChamberDirPin,
    timeout: std::time::Duration,
    is_cancelled: &dyn Fn() -> bool,
) -> Result<bool> {
    if is_cancelled() {
        anyhow::bail!("cancelled before checking interrupted chamber reset");
    }
    if !has_pending_reset_marker_in_pin(dir_pin)? {
        return Ok(false);
    }
    let canonical = dir_pin.canonical_path();
    let _daemon_lock = match crate::persistence::FileLock::try_lock_exclusive_in_existing_dir(
        canonical,
        &daemon_lock_path(canonical),
    ) {
        Ok(Some(lock)) => lock,
        Ok(None) => return Ok(false),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    complete_interrupted_reset_holding_daemon_lock_cancellable(dir_pin, timeout, is_cancelled)
}

/// Complete an interrupted reset transaction (if `.cryo/reset-in-progress.json`
/// exists) BEFORE ordinary writers or daemon startup proceed so a crash
/// mid-reset can neither emit false interruption notices nor silently archive
/// newly acknowledged work on the next startup (Round 79 P2-6, Round 80 P1-2).
pub fn complete_interrupted_reset_if_any(dir: &Path) -> Result<bool> {
    let marker_path = dir.join(".cryo").join(RESET_TX_MARKER);
    match std::fs::symlink_metadata(&marker_path) {
        Ok(_) => {}
        Err(e) if is_confirmed_dir_absence_or_type_mismatch(&e) => return Ok(false),
        Err(e) => {
            return Err(e).with_context(|| {
                format!("failed to inspect reset marker {}", marker_path.display())
            });
        }
    }
    let dir_pin = ChamberDirPin::capture(dir)?;
    complete_interrupted_reset_if_any_in_pin(&dir_pin)
}

/// Move resettable runtime state into `history/<timestamp>/`, returning the
/// archive directory.
pub fn archive_runtime(dir: &Path) -> Result<PathBuf> {
    let dir_pin = ChamberDirPin::capture(dir)?;
    archive_runtime_with_pin(&dir_pin)
}

fn archive_runtime_with_pin(dir_pin: &ChamberDirPin) -> Result<PathBuf> {
    archive_runtime_with_pin_matching_gen(dir_pin, None)
}

fn archive_runtime_with_pin_matching_gen(
    dir_pin: &ChamberDirPin,
    expected_generation: Option<&str>,
) -> Result<PathBuf> {
    let _runtime_locks = lock_call_runtime_for_reset(dir_pin)?;
    if let Some(exp_gen) = expected_generation {
        let live_gen = chamber_generation_checked(dir_pin.canonical_path())?;
        if live_gen != exp_gen {
            anyhow::bail!(
                "Chamber generation changed since discovery; refusing stale reset of {}",
                dir_pin.canonical_path().display()
            );
        }
    }
    let cryo_pin = dir_pin.open_or_create_child_dir_pin(".cryo")?;
    dir_pin.verify_child_dir_pin(&cryo_pin, ".cryo", "before archiving chamber runtime")?;
    // If an earlier reset crashed mid-archive, finish it first before starting
    // a fresh archive so no pending reply obligation is left orphaned.
    if let Some((marker_bytes, _)) = cryo_pin.read_child_file_if_exists_bounded(
        RESET_TX_MARKER,
        crate::persistence::MAX_CONFIG_FILE_BYTES,
    )? {
        let marker: ResetTxMarker =
            serde_json::from_slice(&marker_bytes).context("parse reset-in-progress.json")?;
        finish_interrupted_reset_locked(dir_pin, &cryo_pin, marker)?;
    }

    // Reconcile any interrupted call-request CAS isolations before moving `calls/`
    // into history so archived history holds canonical files cleanly (Round 81 P1-2).
    if let Some(calls_pin) = dir_pin.open_existing_child_dir_pin("calls")? {
        if let Some(req_pin) = calls_pin.open_existing_child_dir_pin("requests")? {
            let _ = req_pin.recover_all_interrupted_cas_in_pin()?;
        }
    }

    let (history_pin, archive_pin, archive_name) = create_archive_dir_in_pin(dir_pin)?;
    // Archive calls in one descriptor-relative rename before rotating the
    // generation. Every failure before that rename leaves active claims in the
    // old generation; once the durable transaction marker is written right
    // before the first destructive move, every subsequent crash is completed
    // deterministically before writers or startup proceed (Round 76 P2-3,
    // Round 77 P2-1, Round 80 P1-2).
    #[cfg(test)]
    if let Some(hook) = TEST_BEFORE_ARCHIVE_DETACH_HOOK.with(|cell| cell.borrow_mut().take()) {
        hook(dir_pin.canonical_path());
    }
    dir_pin.verify("before archiving call runtime")?;
    let initial_marker_bytes = serde_json::to_vec(&ResetTxMarker {
        archive_name: archive_name.clone(),
        generation_rotated: false,
    })?;
    cryo_pin.write_child_file_atomic_with_id(RESET_TX_MARKER, &initial_marker_bytes, 0o600)?;
    cryo_pin.sync_dir()?;

    let calls_moved = match dir_pin.rename_child_to("calls", &archive_pin, "calls") {
        Ok(moved) => moved,
        Err(err) => {
            // No destructive move succeeded yet; clear the uncommitted marker.
            let _ = cryo_pin.remove_child_file(RESET_TX_MARKER);
            let _ = cryo_pin.sync_dir();
            return Err(err);
        }
    };
    if calls_moved {
        archive_pin.sync_dir()?;
        dir_pin.sync_dir()?;
    }
    rotate_chamber_generation_with_pin(dir_pin)?;

    // Record generation rotation inside the durable reset transaction marker
    // BEFORE moving mailbox / TODO / reply obligation so any crash from here
    // through obligation archival preserves the rotated generation and finishes
    // cleanly before new writes or startup run (Round 79 P2-6, Round 80 P1-2).
    let rotated_marker_bytes = serde_json::to_vec(&ResetTxMarker {
        archive_name,
        generation_rotated: true,
    })?;
    cryo_pin.write_child_file_atomic_with_id(RESET_TX_MARKER, &rotated_marker_bytes, 0o600)?;
    cryo_pin.sync_dir()?;
    #[cfg(test)]
    if TEST_FAIL_RESET_AFTER_MARKER_WRITE.with(|f| f.replace(false)) {
        anyhow::bail!("injected reset interruption after persisting reset marker");
    }

    finish_reset_archive_items(dir_pin, &history_pin, &archive_pin, &cryo_pin)?;
    Ok(archive_pin.canonical_path().to_path_buf())
}

/// Reset the chamber: stop the daemon if needed, archive runtime state, and
/// recreate the message directories.
pub fn reset_chamber(dir: &Path) -> Result<PathBuf> {
    let dir_pin = ChamberDirPin::capture(dir)?;
    reset_chamber_with_pin(&dir_pin)
}

/// Like [`reset_chamber`], retaining a caller-captured [`ChamberDirPin`]
/// across pre-reset waits (such as watcher quiescence) and anchoring stopped
/// state updates, archival, and mailbox recreation strictly to `dir_pin`
/// (Round 78 P1-1, Round 78 P2-1).
pub fn reset_chamber_with_pin(dir_pin: &ChamberDirPin) -> Result<PathBuf> {
    reset_chamber_with_pin_matching_gen(dir_pin, None)
}

/// Pin- and generation-anchored reset that verifies BOTH the retained open
/// directory pin AND `expected_generation` under `.lifecycle.lock`,
/// `.daemon.lock`, and `.reset.lock` so a stale reset request can never archive
/// a newer chamber generation (Round 81 P2-1).
pub fn reset_chamber_with_pin_matching_gen(
    dir_pin: &ChamberDirPin,
    expected_generation: Option<&str>,
) -> Result<PathBuf> {
    reset_chamber_with_pin_checked(dir_pin, expected_generation, None)
}

/// Pin-, generation-, and guard-verified variant of
/// [`reset_chamber_with_pin_matching_gen`] validating live registry membership
/// under `.lifecycle.lock` (and again before archival) so a queued reset can
/// never stop or archive a forgotten external chamber (Round 84 P2-11).
pub(crate) fn reset_chamber_with_pin_checked(
    dir_pin: &ChamberDirPin,
    expected_generation: Option<&str>,
    before_reset_under_lock: Option<&dyn Fn() -> Result<()>>,
) -> Result<PathBuf> {
    dir_pin.verify("before acquiring lifecycle lock for reset")?;
    let canonical = dir_pin.canonical_path();
    let _lifecycle_lock = acquire_lifecycle_lock(canonical)?;
    dir_pin.verify("after acquiring lifecycle lock")?;
    if let Some(exp_gen) = expected_generation {
        let live_gen = chamber_generation_checked(canonical)?;
        if live_gen != exp_gen {
            anyhow::bail!(
                "Chamber was already reset since discovery; refusing stale reset of {}",
                canonical.display()
            );
        }
    }
    if let Some(guard) = before_reset_under_lock {
        guard()?;
    }
    // Retain exclusive `.daemon.lock` across `.reset.lock` acquisition,
    // runtime archival, and directory recreation so a replacement daemon
    // cannot acquire `.daemon.lock` while waiting for `.reset.lock` and have
    // its live state archived (Round 59 P2-1), while re-verifying the pinned
    // chamber directory identity after every blocking operation (Round 60 P2-1).
    let verify_before_stop = || {
        dir_pin.verify("before stopping chamber daemon")?;
        if let Some(guard) = before_reset_under_lock {
            guard()?;
        }
        Ok(())
    };
    let _daemon_lock =
        stop_chamber_locked_with_pin_and_preflight(dir_pin, Some(&verify_before_stop))?;
    dir_pin.verify("after stopping chamber daemon")?;
    if let Some(guard) = before_reset_under_lock {
        guard()?;
    }
    let archive = archive_runtime_with_pin_matching_gen(dir_pin, expected_generation)?;
    MessageStore::ensure_dirs_in_pin(dir_pin)?;
    dir_pin.verify("after completing chamber reset")?;
    Ok(archive)
}

pub fn daemon_responding(dir: &Path) -> bool {
    daemon_client::daemon_responding(dir)
}

pub fn wait_for_live_daemon(dir: &Path) -> Result<()> {
    let dir_pin = ChamberDirPin::capture(dir)?;
    wait_for_live_daemon_with_pin(&dir_pin, None)
}

/// Pin- and run-ID-aware variant of [`wait_for_live_daemon`] carrying the
/// original chamber directory pin and expected `run_id` through readiness
/// polling and revalidating BOTH after the IPC probe succeeds so a replacement
/// chamber's daemon swapped into the same pathname can NEVER satisfy startup
/// readiness (Round 71 P2-5).
pub fn wait_for_live_daemon_with_pin(
    dir_pin: &ChamberDirPin,
    expected_run_id: Option<&str>,
) -> Result<()> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    wait_for_live_daemon_with_pin_until(dir_pin, expected_run_id, deadline)
}

pub fn wait_for_live_daemon_until(dir: &Path, deadline: std::time::Instant) -> Result<()> {
    let dir_pin = ChamberDirPin::capture(dir)?;
    wait_for_live_daemon_with_pin_until(&dir_pin, None, deadline)
}

pub fn wait_for_live_daemon_with_pin_until(
    dir_pin: &ChamberDirPin,
    expected_run_id: Option<&str>,
    deadline: std::time::Instant,
) -> Result<()> {
    loop {
        if crate::process::is_mutation_cancelled() {
            anyhow::bail!(
                "Interrupted by {} while waiting for daemon to become ready",
                crate::process::mutation_cancel_signal_name()
            );
        }
        dir_pin.verify("waiting for chamber daemon to become ready")?;
        let now = std::time::Instant::now();
        if now >= deadline {
            anyhow::bail!("Daemon did not start within 10 seconds. Check cryo.log for errors.");
        }
        let sleep_dur = deadline
            .saturating_duration_since(now)
            .min(std::time::Duration::from_millis(100));
        std::thread::sleep(sleep_dur);
        if crate::process::is_mutation_cancelled() {
            anyhow::bail!(
                "Interrupted by {} while waiting for daemon to become ready",
                crate::process::mutation_cancel_signal_name()
            );
        }
        if std::time::Instant::now() >= deadline {
            anyhow::bail!("Daemon did not start within 10 seconds. Check cryo.log for errors.");
        }
        dir_pin.verify("polling chamber daemon state")?;
        if let Some(st) = load_state_from_pinned_dir(dir_pin)? {
            let run_ok = expected_run_id.is_none_or(|exp| st.run_id.as_deref() == Some(exp));
            if run_ok && state::is_locked(&st) {
                match daemon_client::daemon_responding_for_instance_until(
                    dir_pin.canonical_path(),
                    st.instance_id.as_deref(),
                    deadline,
                    crate::process::is_mutation_cancelled,
                ) {
                    daemon_client::ProbeOutcome::Ready => {
                        if crate::process::is_mutation_cancelled() {
                            anyhow::bail!(
                                "Interrupted by {} while waiting for daemon to become ready",
                                crate::process::mutation_cancel_signal_name()
                            );
                        }
                        if std::time::Instant::now() > deadline {
                            anyhow::bail!(
                                "Daemon did not start within 10 seconds. Check cryo.log for errors."
                            );
                        }
                        // Revalidate pinned chamber directory AND persisted run/
                        // instance identity AFTER the successful IPC probe so a
                        // replacement chamber's daemon swapped into the pathname
                        // can NEVER satisfy startup readiness (Round 71 P2-5).
                        dir_pin.verify("confirming chamber daemon readiness")?;
                        if let Some(st2) = load_state_from_pinned_dir(dir_pin)? {
                            let run_ok2 = expected_run_id
                                .is_none_or(|exp| st2.run_id.as_deref() == Some(exp));
                            if st2.instance_id == st.instance_id
                                && st2.run_id == st.run_id
                                && st2.pid == st.pid
                                && run_ok2
                                && state::is_locked(&st2)
                            {
                                return Ok(());
                            }
                        }
                    }
                    daemon_client::ProbeOutcome::Cancelled => {
                        anyhow::bail!(
                            "Interrupted by {} while waiting for daemon to become ready",
                            crate::process::mutation_cancel_signal_name()
                        );
                    }
                    daemon_client::ProbeOutcome::TimedOut => {
                        anyhow::bail!(
                            "Daemon did not start within 10 seconds. Check cryo.log for errors."
                        );
                    }
                    daemon_client::ProbeOutcome::NotReady => {}
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "unit_tests/lifecycle.rs"]
mod tests;
