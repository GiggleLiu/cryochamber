// src/daemon.rs
//! Persistent daemon that owns the session lifecycle.
//!
//! Long-running process that:
//! - Sleeps until scheduled wake time
//! - Watches messages/inbox/ for reactive wake
//! - Enforces session timeout
//! - Retries crashed agents with exponential backoff

use anyhow::{Context, Result};
use chrono::{Local, NaiveDateTime};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::config::CryoConfig;
use crate::state::{self, CryoState};

trait Clock: Send + Sync {
    fn local_now(&self) -> NaiveDateTime;
    fn monotonic_now(&self) -> Instant;
    fn sleep(&self, duration: Duration);
}

struct SystemClock;

impl Clock for SystemClock {
    fn local_now(&self) -> NaiveDateTime {
        Local::now().naive_local()
    }

    fn monotonic_now(&self) -> Instant {
        Instant::now()
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

/// What the daemon should do after a session completes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionLoopOutcome {
    PlanComplete,
    Hibernate,
    ValidationFailed { quick_exit: bool, retryable: bool },
}

impl SessionLoopOutcome {
    /// The single source of truth for whether a session ended in a crash /
    /// validation failure. Used to update `CryoState::previous_session_crashed`;
    /// an outer-loop `Err` from `run_one_session` is also a crash but is
    /// handled separately because there is no outcome to ask.
    fn is_crash(&self) -> bool {
        matches!(self, SessionLoopOutcome::ValidationFailed { .. })
    }

    fn is_retryable(&self) -> bool {
        matches!(
            self,
            SessionLoopOutcome::ValidationFailed {
                retryable: true,
                ..
            }
        )
    }

    fn without_retry(self) -> Self {
        match self {
            SessionLoopOutcome::ValidationFailed { quick_exit, .. } => {
                SessionLoopOutcome::ValidationFailed {
                    quick_exit,
                    retryable: false,
                }
            }
            other => other,
        }
    }
}

mod diagnostics;
pub(super) mod dialog;
mod effects;
mod inbox;
mod request;
mod schedule;
mod session;
mod startup;
mod watcher;

pub use watcher::{DaemonEvent, InboxWatcher};

use diagnostics::{
    agent_retry_backoff, crash_diagnostic_reference, daemon_missing_outbound_text,
    daemon_unanswered_reply_text, inbox_retry_delay_minutes, ipc_protocol_response,
    resolve_child_exit, resolve_interrupted_session, session_has_retry_blocking_side_effects,
    session_prompt_notice, SessionInterruption, MAX_AGENT_RETRIES,
};
use effects::{ReplyAuthor, SessionEffects};
use inbox::SessionInboxState;
use schedule::{
    compute_sleep_timeout, decide_next_step, delayed_wake_notice, next_wake_from_todos,
    DaemonBootstrapState, NextStep, SessionRunResult,
};
#[cfg(test)]
use schedule::{detect_delayed_wake, WAKE_TIME_FMT};
use startup::{
    resolve_watch_dirs, watcher_startup_notice, StartupDiagnostics, StartupPlatform,
    StartupResources, SystemStartupPlatform, WatcherStartupNotice,
};
use watcher::{should_ignore_inbox_wake, wait_for_idle_event, IdleWaitOutcome};
#[cfg(test)]
use watcher::{EventSource, WaitError};

#[cfg(test)]
use request::TodoRequest;
use request::{
    effective_linger_secs, handle_dialog_request, handle_receive_request, handle_todo_request,
    resolve_hibernate_request, DaemonRequest, FileTodoEffects, ReceiveRequestOutcome,
    TodoRequestOutcome,
};
#[cfg(test)]
use session::ChildExitStatus;
use session::{ProcessSessionLauncher, SessionLauncher, SessionRuntime};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LoopControl {
    Break,
    Idle,
}

struct ActiveSessionContext<'a> {
    cryo_state: &'a CryoState,
    timeout_secs: u64,
    spawn_time: Instant,
    retry_remaining: bool,
}

struct ActiveRequestState<'a> {
    logger: &'a mut crate::log::EventLogger,
    hibernate_outcome: &'a mut Option<SessionLoopOutcome>,
    inbox_state: &'a mut SessionInboxState,
    wait: &'a mut SessionWaitState,
}

/// Reply-window bookkeeping: an accepted `cryo-agent hibernate` held open
/// while the chamber stays quiet. In-memory only, like `SessionInboxState`:
/// a parked hibernate never survives the session. Hibernate is the only call
/// that parks, so the slot needs no kind tag.
struct SessionWaitState {
    /// Monotonic expiry of the currently parked hibernate, if any.
    parked_deadline: Option<Instant>,
    /// When the hibernate parked. On a disconnect-reclaim the session
    /// deadline is shifted by the parked duration — pause semantics — rather
    /// than reset, so a repeatedly-killed client cannot mint fresh session
    /// budgets forever. A mail release keeps the fresh-budget reset.
    parked_since: Option<Instant>,
    /// Set when mail rejects a parked hibernate back into the session; the
    /// loop consumes it to re-arm the session deadline so each conversation
    /// round gets a fresh work budget.
    reset_session_deadline: bool,
    /// Throttle for `todo.json` reads in the linger loop: the inbox is
    /// polled every tick (a cheap readdir — rejecting a parked hibernate
    /// promptly is the UX-critical path), but the TODO parse runs at most
    /// once a second (it is the expensive part, and an invalid `at` warns on
    /// every read). Reset when a hibernate parks so each window's first
    /// check is immediate.
    last_todo_check: Option<Instant>,
}

struct EventLoopMutations<'a> {
    next_wake: &'a mut Option<NaiveDateTime>,
}

/// Retry cadence when `todo.json` shows a past-due pending TODO that
/// `claim_due` could not claim (an I/O failure, e.g. disk full): the wake
/// stays due on disk, so without a pause the event loop would retry the
/// failing write hot.
const TODO_CLAIM_RETRY_DELAY: Duration = Duration::from_secs(60);

/// Response released to a parked hibernate when new inbox mail arrives inside
/// the reply window: the sleep is rejected, the agent handles the work.
pub(super) const HIBERNATE_LINGER_INBOX_RESPONSE: &str =
    "hibernate rejected: new message(s) arrived in the inbox. Run `cryo-agent receive` to \
     read them, reply with `cryo-agent send`, then run `cryo-agent hibernate` again.";

/// Response released to a parked hibernate when a TODO comes due inside the
/// window: the sleep is granted so the outer loop runs the TODO in a fresh
/// session with a proper wake prompt.
pub(super) const HIBERNATE_LINGER_TODO_DUE_RESPONSE: &str =
    "Hibernating. (A TODO is due; the daemon will run it in a fresh session.)";

/// Persists `CryoState` to disk. Abstracted so tests can inject a stub
/// that fails on demand, covering the "disk write failed mid-loop" paths
/// without relying on filesystem permissions (which behave differently on
/// macOS vs. Linux and vary with parent-directory ownership).
trait StateStore: Send + Sync {
    fn save(&self, path: &Path, state: &CryoState) -> Result<()>;
}

struct FsStateStore;

impl StateStore for FsStateStore {
    fn save(&self, path: &Path, state: &CryoState) -> Result<()> {
        state::save_state(path, state)
    }
}

/// The persistent daemon process.
pub struct Daemon {
    dir: PathBuf,
    state_path: PathBuf,
    log_path: PathBuf,
    shutdown: Arc<AtomicBool>,
    clock: Arc<dyn Clock>,
    launcher: Arc<dyn SessionLauncher>,
    state_store: Arc<dyn StateStore>,
}

impl Daemon {
    pub fn new(dir: PathBuf) -> Self {
        Self::with_deps(
            dir,
            Arc::new(SystemClock),
            Arc::new(ProcessSessionLauncher),
            Arc::new(FsStateStore),
        )
    }

    fn with_deps(
        dir: PathBuf,
        clock: Arc<dyn Clock>,
        launcher: Arc<dyn SessionLauncher>,
        state_store: Arc<dyn StateStore>,
    ) -> Self {
        let state_path = dir.join("timer.json");
        let log_path = dir.join("cryo.log");
        Self {
            dir,
            state_path,
            log_path,
            shutdown: Arc::new(AtomicBool::new(false)),
            clock,
            launcher,
            state_store,
        }
    }

    #[cfg(test)]
    fn new_with_clock(dir: PathBuf, clock: Arc<dyn Clock>) -> Self {
        Self::with_deps(
            dir,
            clock,
            Arc::new(ProcessSessionLauncher),
            Arc::new(FsStateStore),
        )
    }

    /// Test-only constructor: inject both the clock and the session launcher.
    /// Production always uses `ProcessSessionLauncher`; tests pass a
    /// `ScriptedSessionLauncher` to drive the outer event loop without
    /// spawning real subprocesses.
    #[cfg(test)]
    fn new_with_clock_and_launcher(
        dir: PathBuf,
        clock: Arc<dyn Clock>,
        launcher: Arc<dyn SessionLauncher>,
    ) -> Self {
        Self::with_deps(dir, clock, launcher, Arc::new(FsStateStore))
    }

    /// All in-daemon state writes funnel through this, so tests can stub
    /// `StateStore` and all save paths respond consistently.
    fn save_state(&self, cryo_state: &CryoState) -> Result<()> {
        self.state_store.save(&self.state_path, cryo_state)
    }

    fn save_state_or_log(&self, cryo_state: &CryoState, context: &str) {
        if let Err(e) = self.save_state(cryo_state) {
            eprintln!("Daemon: failed to {context}: {e}");
        }
    }

    fn build_bootstrap_state(
        &self,
        cryo_state: &CryoState,
        config: &CryoConfig,
    ) -> DaemonBootstrapState {
        let next_wake = next_wake_from_todos(&self.dir);
        let run_now = cryo_state.session_number == 0
            || next_wake.is_some_and(|w| self.clock.local_now() >= w);

        let watch_dirs = resolve_watch_dirs(&self.dir, &config.watch_dirs);

        DaemonBootstrapState {
            next_wake,
            run_now,
            watch_dirs,
        }
    }

    fn prepare_shutdown_state(&self, cryo_state: &mut CryoState) {
        cryo_state.pid = None;
        cryo_state.instance_id = None;
        cryo_state.session_active = false;
    }

    fn prepare_startup_state(&self, cryo_state: &mut CryoState) {
        cryo_state.pid = Some(std::process::id());
        cryo_state.instance_id = Some(state::new_instance_id());
        if cryo_state.run_id.is_none() {
            cryo_state.run_id = Some(state::new_run_id());
        }
        // Clear any stale `session_active` left over from a SIGKILL mid-session
        // in a previous run — the hub reads this flag to animate the sidebar
        // dot and should never see "in-session" for a daemon that isn't.
        cryo_state.session_active = false;
    }

    fn prepare_runtime_startup<P: StartupPlatform>(
        &self,
        platform: &P,
        watch_dirs: &[PathBuf],
        tx: mpsc::Sender<DaemonEvent>,
    ) -> Result<StartupResources<P::Server, P::Watcher>> {
        platform.register_signal_handlers(&self.shutdown)?;

        let sock_path = crate::socket::socket_path(&self.dir);
        if let Some(parent) = sock_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let server = platform.bind_socket_server(&sock_path)?;

        let registry_warning = platform
            .register_registry(&self.dir, &sock_path)
            .err()
            .map(|e| e.to_string());

        let (watcher, watcher_warning) = if watch_dirs.is_empty() {
            (None, None)
        } else {
            match platform.start_inbox_watcher(watch_dirs, tx) {
                Ok(watcher) => (Some(watcher), None),
                Err(e) => (None, Some(e.to_string())),
            }
        };

        Ok(StartupResources {
            sock_path,
            server,
            watcher,
            diagnostics: StartupDiagnostics {
                registry_warning,
                watcher_warning,
            },
        })
    }

    /// Handle one idle socket request. Returns `Ok(true)` if a TODO mutation
    /// succeeded and the event loop should recompute its cached `next_wake`.
    fn handle_idle_request(
        &self,
        request: crate::socket::Request,
        responder: crate::socket::Responder,
    ) -> Result<bool> {
        match DaemonRequest::from(request) {
            DaemonRequest::Ping => {
                let _ = responder.respond(&crate::socket::Response {
                    ok: true,
                    message: "pong".into(),
                });
                Ok(false)
            }
            DaemonRequest::Hello { protocol_version } => {
                let _ = responder.respond(&ipc_protocol_response(protocol_version));
                Ok(false)
            }
            DaemonRequest::Todo(todo_request) => {
                let is_mutation = !matches!(todo_request, request::TodoRequest::List);
                let mut effects = FileTodoEffects::new(&self.dir);
                let response =
                    handle_todo_request(todo_request, &mut effects, self.clock.local_now())
                        .into_response();
                let mutated = is_mutation && response.ok;
                let _ = responder.respond(&response);
                Ok(mutated)
            }
            // Reading the inbox is only valid inside an active session, which
            // owns a `SessionInboxState` and therefore a reply obligation (the
            // agent's next `send`, or the daemon fallback). When idle there is
            // no such state, so claiming + archiving a batch here would
            // terminally consume it with nobody on the hook to answer —
            // violating invariant 2. Refuse without touching the inbox.
            DaemonRequest::Receive | DaemonRequest::Dialog { .. } => {
                let _ = responder.respond(&crate::socket::Response {
                    ok: false,
                    message:
                        "No active session. Inbox can only be read while the agent is running."
                            .into(),
                });
                Ok(false)
            }
            DaemonRequest::Send { .. }
            | DaemonRequest::Call { .. }
            | DaemonRequest::Hibernate { .. } => {
                let _ = responder.respond(&crate::socket::Response {
                    ok: false,
                    message:
                        "No active session. This command is only valid while the agent is running."
                            .into(),
                });
                Ok(false)
            }
        }
    }

    /// Service all queued idle socket requests. Returns `true` if any TODO
    /// mutation succeeded so the event loop refreshes `next_wake`.
    fn service_idle_socket_requests(
        &self,
        server: &crate::socket::SocketServer,
        expected_instance_id: Option<&str>,
    ) -> bool {
        let mut any_todo_mutated = false;
        loop {
            match server.accept_one(expected_instance_id) {
                Ok(Some((request, responder))) => {
                    match self.handle_idle_request(request, responder) {
                        Ok(mutated) => any_todo_mutated |= mutated,
                        Err(e) => eprintln!("Daemon: idle socket request failed: {e}"),
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    if let Some(io_err) = e.downcast_ref::<std::io::Error>() {
                        if io_err.kind() == std::io::ErrorKind::WouldBlock {
                            break;
                        }
                    }
                    eprintln!("Daemon: socket accept error: {e}");
                    break;
                }
            }
        }
        any_todo_mutated
    }

    fn apply_next_step(
        &self,
        step: NextStep,
        state: EventLoopMutations<'_>,
    ) -> Result<LoopControl> {
        match step {
            NextStep::PlanComplete => {
                eprintln!("Daemon: plan complete. Shutting down.");
                Ok(LoopControl::Break)
            }
            NextStep::Hibernate {
                next_wake: refreshed_next_wake,
            } => {
                *state.next_wake = refreshed_next_wake;
                if let Some(w) = *state.next_wake {
                    eprintln!("Daemon: next wake at {}", w.format("%Y-%m-%d %H:%M"));
                } else {
                    eprintln!("Daemon: no pending TODOs, idling");
                }
                Ok(LoopControl::Idle)
            }
        }
    }

    fn sleep_agent_retry_backoff(
        &self,
        duration: Duration,
        server: Option<&crate::socket::SocketServer>,
        expected_instance_id: Option<&str>,
    ) -> bool {
        let mut remaining = duration;
        while remaining > Duration::ZERO {
            if self.shutdown.load(Ordering::Relaxed) {
                return false;
            }
            if let Some(srv) = server {
                let _ = self.service_idle_socket_requests(srv, expected_instance_id);
            }
            let step = remaining.min(Duration::from_millis(250));
            self.clock.sleep(step);
            remaining = remaining.saturating_sub(step);
        }
        !self.shutdown.load(Ordering::Relaxed)
    }

    /// Run the daemon event loop. Blocks until SIGTERM or plan completion.
    pub fn run(&self) -> Result<()> {
        // Acquire exclusive OS ownership lock for the entire daemon lifetime
        // BEFORE loading/mutating timer.json, recovering inbox obligations, or
        // binding the IPC socket, without recreating a deleted chamber dir
        // (Round 69 P2-11).
        let _daemon_lock = match crate::persistence::FileLock::try_lock_exclusive_in_existing_dir(
            &self.dir,
            &crate::lifecycle::daemon_lock_path(&self.dir),
        )? {
            Some(lock) => lock,
            None => anyhow::bail!(
                "Another daemon is already running for this chamber. Use `cryo cancel` first."
            ),
        };

        // Complete any interrupted reset transaction BEFORE loading `timer.json`
        // or publishing startup state (Round 80 P1-2), and recover any
        // interrupted CAS fallback isolation dirs under `.daemon.lock`
        // (Round 80 P2-4).
        let dir_pin = crate::lifecycle::ChamberDirPin::capture(&self.dir)?;
        let _ = crate::lifecycle::complete_interrupted_reset_holding_daemon_lock(&dir_pin)?;
        let _ = dir_pin.recover_interrupted_cas_in_pin("timer.json")?;
        let _ = dir_pin.recover_interrupted_cas_in_pin("todo.json")?;

        let mut cryo_state =
            state::load_state(&self.state_path)?.context("No cryochamber state found")?;

        // Secondary guard: refuse to start if another daemon is both locked AND
        // answering on its socket (covers mixed-version upgrades before
        // `.daemon.lock` existed).
        if state::is_locked(&cryo_state) && crate::daemon_client::daemon_responding(&self.dir) {
            anyhow::bail!(
                "Another daemon is already running (PID: {:?}). Use `cryo cancel` first.",
                cryo_state.pid
            );
        }

        inbox::recover(&self.dir)?;

        // Load project config while holding `.cryo/.config.lock` across
        // recovery AND pinned read so a concurrent `ENOSYS` CAS settings
        // update can never cause daemon startup to fall back to default config;
        // fall back to defaults ONLY on confirmed absence under the lock
        // (Round 83 P2-8).
        let mut config = match crate::lifecycle::load_chamber_config_coordinated(&dir_pin, true)? {
            crate::lifecycle::CoordinatedConfigRead::Loaded(cfg) => *cfg,
            crate::lifecycle::CoordinatedConfigRead::ConfirmedAbsent => {
                crate::config::CryoConfig::default()
            }
            crate::lifecycle::CoordinatedConfigRead::ConfigError(msg) => anyhow::bail!("{msg}"),
            crate::lifecycle::CoordinatedConfigRead::ContendedOrUncertain => anyhow::bail!(
                "Failed to load {} safely during daemon startup",
                crate::config::config_path(&self.dir).display()
            ),
        };
        config.apply_overrides(&cryo_state);
        let stale_session_active = cryo_state.session_active;
        let recovered_claimed_todos = self.reschedule_claimed_after_crash(None).unwrap_or(false);
        if stale_session_active || recovered_claimed_todos {
            cryo_state.previous_session_crashed = true;
        }
        cryo_state.session_active = false;
        let bootstrap = self.build_bootstrap_state(&cryo_state, &config);

        // Save PID so other commands can detect the running daemon, mint a
        // new instance_id, and clear any stale session_active from a prior
        // SIGKILL mid-session.
        self.prepare_startup_state(&mut cryo_state);
        self.save_state(&cryo_state)?;

        let (tx, rx) = mpsc::channel();
        let startup = match self.prepare_runtime_startup(
            &SystemStartupPlatform,
            &bootstrap.watch_dirs,
            tx.clone(),
        ) {
            Ok(startup) => startup,
            Err(e) => {
                self.prepare_shutdown_state(&mut cryo_state);
                if let Err(save_err) = self.save_state(&cryo_state) {
                    eprintln!("Daemon: failed to restore state after startup failure: {save_err}");
                }
                return Err(e);
            }
        };

        let sock_path = startup.sock_path;
        let server = startup.server;
        eprintln!("Daemon: socket listening at {}", sock_path.display());
        if let Some(warning) = startup.diagnostics.registry_warning {
            eprintln!("Daemon: failed to update chamber registry: {warning}");
        }

        let watcher_started = startup.watcher.is_some();
        match watcher_startup_notice(
            startup.diagnostics.watcher_warning.as_deref(),
            watcher_started,
        ) {
            WatcherStartupNotice::Warning(warning) => {
                eprintln!("Daemon: failed to start watch_dirs watcher: {warning}");
            }
            WatcherStartupNotice::Started => {
                let label = bootstrap
                    .watch_dirs
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ");
                eprintln!("Daemon: watching {label} for new files");
            }
            WatcherStartupNotice::Silent => {}
        }
        let _watcher = startup.watcher;

        // Spawn a thread that forwards signals to the event channel,
        // so recv_timeout() unblocks immediately on SIGTERM/SIGINT.
        let shutdown_flag = Arc::clone(&self.shutdown);
        let signal_tx = tx;
        let signal_clock = Arc::clone(&self.clock);
        std::thread::spawn(move || loop {
            signal_clock.sleep(Duration::from_millis(250));
            if shutdown_flag.load(Ordering::Relaxed) {
                let _ = signal_tx.send(DaemonEvent::Shutdown);
                break;
            }
        });

        // The event loop persists final state before
        // returning. All we need to do after is release external OS resources.
        let loop_result = self.run_event_loop(&config, &mut cryo_state, bootstrap, &server, &rx);
        crate::registry::unregister(&self.dir);
        crate::socket::SocketServer::cleanup(&sock_path);
        eprintln!("Daemon: exited cleanly");
        loop_result
    }

    /// The core event loop, extracted so tests can drive it without installing
    /// real signal handlers or inotify watchers.
    ///
    /// Callers are responsible for populating `cryo_state.pid`/`instance_id`,
    /// binding the socket server, and wiring whatever they want on `rx`
    /// (inbox watcher, signal-forwarding thread, scripted events, etc.).
    /// The loop exits on plan completion, explicit shutdown, or channel
    /// disconnection. Final state cleanup happens in the caller.
    fn run_event_loop(
        &self,
        config: &CryoConfig,
        cryo_state: &mut CryoState,
        bootstrap: DaemonBootstrapState,
        server: &crate::socket::SocketServer,
        rx: &mpsc::Receiver<DaemonEvent>,
    ) -> Result<()> {
        let mut next_wake = bootstrap.next_wake;
        let mut run_now = bootstrap.run_now;
        let mut inbox_wake = false;
        let mut inbox_wake_sources = Vec::new();
        let mut scheduled_wake = false;
        let mut pending_todo_finalizations: Vec<(String, bool)> = Vec::new();
        let mut consecutive_inbox_failures: u32 = 0;
        let mut inbox_retry_wake: Option<NaiveDateTime> = None;

        // Expire any overdue outbound call requests and retry pending
        // unanswered-call inbox wakes before checking the inbox at startup so
        // headless or hub-offline chambers still wake on missed calls.
        if let Err(e) = crate::call_request::sweep_call_requests(&self.dir, self.clock.local_now())
        {
            eprintln!("Daemon: failed to sweep call requests at startup: {e:#}");
        }

        // Inbox messages delivered while the daemon was down (after `cryo
        // restart`, a service auto-restart, or a crash-restart) were never seen
        // by the notify watcher, which only reports files created *after* it
        // starts. Left alone they would sit unread until an unrelated TODO
        // fired — forever if none is pending — violating invariant 2 (every
        // inbox message is answered). Treat a non-empty inbox at startup as an
        // inbox wake so the first session processes it, suppressing the
        // delayed-wake notice as for any inbox-triggered wake.
        match crate::message::list_inbox(&self.dir) {
            Ok(files) if !files.is_empty() => {
                run_now = true;
                inbox_wake = true;
            }
            Ok(_) => {}
            Err(e) => eprintln!("Daemon: failed to list inbox at startup: {e}"),
        }

        loop {
            if self.shutdown.load(Ordering::Relaxed) {
                eprintln!("Daemon: received shutdown signal");
                break;
            }

            // Retry any previously failed TODO claim finalizations before
            // starting new work so failed claims are never lost or completed
            // by an unrelated later session.
            if !pending_todo_finalizations.is_empty() {
                let mut still_pending = Vec::new();
                let mut progressed = false;
                for (owner, is_crash) in pending_todo_finalizations.drain(..) {
                    let res = if is_crash {
                        self.reschedule_claimed_after_crash(Some(&owner))
                            .map(|_| ())
                    } else {
                        self.complete_claimed_todos(&owner)
                    };
                    if res.is_err() {
                        still_pending.push((owner, is_crash));
                    } else {
                        progressed = true;
                    }
                }
                pending_todo_finalizations = still_pending;
                if progressed {
                    let todo_wake = next_wake_from_todos(&self.dir);
                    next_wake = match (todo_wake, inbox_retry_wake) {
                        (Some(a), Some(b)) => Some(a.min(b)),
                        (Some(a), None) | (None, Some(a)) => Some(a),
                        (None, None) => None,
                    };
                }
            }

            if run_now {
                run_now = false;
                let is_inbox_wake = inbox_wake;
                inbox_wake = false;
                let is_scheduled_wake = scheduled_wake;
                scheduled_wake = false;
                let wake_sources = std::mem::take(&mut inbox_wake_sources);

                // Detect delayed wake: if the scheduled wake time has long passed
                // (e.g. computer was sleeping), notify the agent instead of failing.
                // Skip this check for inbox-triggered wakes — the agent should handle
                // the user's message without a spurious delay warning.
                let delayed_wake =
                    delayed_wake_notice(is_inbox_wake, next_wake, self.clock.local_now());

                // Build provider env for this session
                let active_provider = config.active_provider();
                let provider_env: std::collections::HashMap<String, String> =
                    active_provider.map(|p| p.env.clone()).unwrap_or_default();
                let provider_name = active_provider.map(|p| p.name.as_str());

                // Claim the wake's due TODOs once under a unique wake ID so
                // completion/rescheduling only ever finalizes THIS wake's work.
                let wake_id = state::new_instance_id();
                let claimed_due = match self.claim_past_due_todos(&wake_id) {
                    Ok(count) => count,
                    Err(e) if is_scheduled_wake => {
                        // todo.json unreadable/unwritable at wake time. Keep
                        // the stale `next_wake` armed so this wake refires,
                        // paced, until the file heals — resyncing from the
                        // same broken file would yield None and silently
                        // park the chamber forever.
                        eprintln!(
                            "Daemon: failed to claim due TODOs ({e:#}); retrying in {}s",
                            TODO_CLAIM_RETRY_DELAY.as_secs()
                        );
                        self.sleep_agent_retry_backoff(
                            TODO_CLAIM_RETRY_DELAY,
                            Some(server),
                            cryo_state.instance_id.as_deref(),
                        );
                        continue;
                    }
                    Err(e) => {
                        // Inbox/bootstrap wakes carry their own work;
                        // run the session even though no TODO could be
                        // claimed, so the message still gets answered.
                        eprintln!("Daemon: failed to claim TODO list: {e:#}");
                        0
                    }
                };

                // Scheduled wakes are demand-driven: the cached `next_wake`
                // only decides when to re-check `todo.json`; whether a
                // session runs is decided by what this wake actually claimed
                // (or by inbox files awaiting a receive). A stale cache —
                // however it came to disagree with disk — therefore costs a
                // file read, never an agent session. Bootstrap and
                // inbox wakes are explicit demand and run regardless.
                if is_scheduled_wake && claimed_due == 0 {
                    // Fail open on a listing error: skipping is only safe
                    // when the inbox is *known* empty (invariant 2).
                    let inbox_has_files = crate::message::list_valid_inbox(&self.dir)
                        .map(|files| !files.is_empty())
                        .unwrap_or(true);
                    if !inbox_has_files {
                        next_wake = next_wake_from_todos(&self.dir);
                        eprintln!(
                            "Daemon: scheduled wake found no due TODO and an empty inbox — \
                             nothing to run; next wake: {}",
                            next_wake
                                .map(|t| t.to_string())
                                .unwrap_or_else(|| "none".into()),
                        );
                        continue;
                    }
                }

                let mut retries_used = 0usize;
                let session_result = loop {
                    cryo_state.session_number += 1;
                    cryo_state.session_active = true;
                    self.save_state_or_log(cryo_state, "persist session-active state");

                    let retry_remaining = retries_used < MAX_AGENT_RETRIES;
                    match self.run_one_session(
                        config,
                        cryo_state,
                        server,
                        delayed_wake.as_deref(),
                        &wake_sources,
                        &provider_env,
                        provider_name,
                        retry_remaining,
                    ) {
                        Ok(outcome) if outcome.is_retryable() && retry_remaining => {
                            cryo_state.previous_session_crashed = false;
                            cryo_state.session_active = false;
                            self.save_state_or_log(
                                cryo_state,
                                "persist retryable failed session state",
                            );

                            retries_used += 1;
                            let delay = agent_retry_backoff(retries_used);
                            eprintln!(
                                "Daemon: retryable agent failure; retrying in {}s ({}/{})",
                                delay.as_secs(),
                                retries_used,
                                MAX_AGENT_RETRIES
                            );
                            if !self.sleep_agent_retry_backoff(
                                delay,
                                Some(server),
                                cryo_state.instance_id.as_deref(),
                            ) {
                                eprintln!("Daemon: received shutdown signal");
                                self.write_deferred_retry_failure_reply(cryo_state.session_number);
                                cryo_state.previous_session_crashed = outcome.is_crash();
                                let finalize_res = if outcome.is_crash() {
                                    self.reschedule_claimed_after_crash(Some(&wake_id))
                                        .map(|_| ())
                                } else {
                                    self.complete_claimed_todos(&wake_id)
                                };
                                if finalize_res.is_err() {
                                    pending_todo_finalizations
                                        .push((wake_id.clone(), outcome.is_crash()));
                                }
                                self.save_state_or_log(
                                    cryo_state,
                                    "persist interrupted retry state",
                                );
                                break Ok(outcome);
                            }
                        }
                        Ok(outcome) => {
                            // Single source of truth: outcome decides crash-status.
                            cryo_state.previous_session_crashed = outcome.is_crash();
                            cryo_state.session_active = false;
                            let finalize_res = if outcome.is_crash() {
                                self.reschedule_claimed_after_crash(Some(&wake_id))
                                    .map(|_| ())
                            } else {
                                self.complete_claimed_todos(&wake_id)
                            };
                            if finalize_res.is_err() {
                                pending_todo_finalizations
                                    .push((wake_id.clone(), outcome.is_crash()));
                            }
                            // Persist session number only after successful completion
                            self.save_state_or_log(cryo_state, "persist completed session state");
                            break Ok(outcome);
                        }
                        Err(e) => {
                            cryo_state.session_number -= 1;
                            cryo_state.session_active = false;
                            cryo_state.previous_session_crashed = true;
                            if self.reschedule_claimed_after_crash(Some(&wake_id)).is_err() {
                                pending_todo_finalizations.push((wake_id.clone(), true));
                            }
                            self.save_state_or_log(cryo_state, "persist failed session state");
                            eprintln!("Daemon: session failed: {e}");
                            break Err(());
                        }
                    }
                };

                let session_unsuccessful = matches!(
                    session_result,
                    Ok(SessionLoopOutcome::ValidationFailed { .. }) | Err(())
                );
                let mut refreshed_next_wake = match session_result.as_ref() {
                    Ok(SessionLoopOutcome::PlanComplete) => next_wake,
                    _ => next_wake_from_todos(&self.dir),
                };

                // If an unsuccessful session left unread messages in the inbox,
                // schedule a bounded exponential-backoff wake so unread mail
                // cannot sit stranded when no TODO or future fs event exists.
                let unread_inbox_remaining = crate::message::list_valid_inbox(&self.dir)
                    .map(|files| !files.is_empty())
                    .unwrap_or(false);
                if session_unsuccessful && unread_inbox_remaining {
                    consecutive_inbox_failures = consecutive_inbox_failures.saturating_add(1);
                    let delay_min = inbox_retry_delay_minutes(consecutive_inbox_failures);
                    let now = self.clock.local_now();
                    inbox_retry_wake =
                        now.checked_add_signed(chrono::TimeDelta::minutes(delay_min));
                    if let Some(retry_at) = inbox_retry_wake {
                        eprintln!(
                            "Daemon: unread inbox message(s) remain after failed session; \
                             scheduling retry wake in {delay_min}m"
                        );
                        refreshed_next_wake = match refreshed_next_wake {
                            Some(existing) => Some(existing.min(retry_at)),
                            None => Some(retry_at),
                        };
                    }
                } else {
                    consecutive_inbox_failures = 0;
                    inbox_retry_wake = None;
                }

                let session_result_ref = match &session_result {
                    Ok(outcome) => SessionRunResult::Outcome(outcome),
                    Err(()) => SessionRunResult::Error,
                };
                let step = decide_next_step(session_result_ref, refreshed_next_wake);
                match self.apply_next_step(
                    step,
                    EventLoopMutations {
                        next_wake: &mut next_wake,
                    },
                )? {
                    LoopControl::Break => break,
                    LoopControl::Idle => {}
                }
            }

            let expected_instance_id = cryo_state.instance_id.as_deref();
            if self.service_idle_socket_requests(server, expected_instance_id) {
                let todo_wake = next_wake_from_todos(&self.dir);
                next_wake = match (todo_wake, inbox_retry_wake) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (Some(a), None) | (None, Some(a)) => Some(a),
                    (None, None) => None,
                };
            }

            let now_idle = self.clock.local_now();
            if let Ok(expired_calls) = crate::call_request::sweep_call_requests(&self.dir, now_idle)
            {
                if !expired_calls.is_empty()
                    && crate::message::list_valid_inbox(&self.dir)
                        .map(|f| !f.is_empty())
                        .unwrap_or(false)
                {
                    run_now = true;
                    inbox_wake = true;
                    continue;
                }
            }

            // Wait for next event (wake promptly for overdue outbound call expiry
            // even when cryohub is not running).
            let effective_sleep_wake =
                match (next_wake, crate::call_request::next_call_expiry(&self.dir)) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (Some(a), None) | (None, Some(a)) => Some(a),
                    (None, None) => None,
                };
            let timeout = compute_sleep_timeout(effective_sleep_wake, now_idle)
                .min(Duration::from_millis(250));

            match wait_for_idle_event(rx, timeout, next_wake, || self.clock.local_now()) {
                IdleWaitOutcome::WakeFromInbox { paths } => {
                    let inbox_dir = self.dir.join("messages").join("inbox");
                    let inbox_empty = crate::channel::store::MessageStore::new(self.dir.clone())
                        .list_inbox_filenames()
                        .map(|files| files.is_empty())
                        .unwrap_or(false);
                    if should_ignore_inbox_wake(&paths, &inbox_dir, inbox_empty) {
                        eprintln!("Daemon: ignoring stale inbox events (inbox empty)");
                    } else {
                        eprintln!("Daemon: inbox changed, waking up");
                        run_now = true;
                        inbox_wake = true;
                        inbox_wake_sources = paths;
                    }
                }
                IdleWaitOutcome::WakeFromSchedule => {
                    eprintln!("Daemon: scheduled wake time reached");
                    run_now = true;
                    scheduled_wake = true;
                }
                IdleWaitOutcome::Shutdown => break,
                IdleWaitOutcome::StayIdle => {}
                IdleWaitOutcome::Disconnected => {
                    eprintln!("Daemon: event channel disconnected");
                    break;
                }
            }
        }

        // Persist pid=None so external observers (e.g. the hub, `cryo status`)
        // see a consistent shutdown state.
        self.prepare_shutdown_state(cryo_state);
        self.save_state_or_log(cryo_state, "save final state");

        Ok(())
    }

    /// Delegate to the injected `SessionLauncher`.
    ///
    /// In production the launcher is `ProcessSessionLauncher`, which spawns a
    /// real agent. In tests a `ScriptedSessionLauncher` returns canned
    /// outcomes so the outer event loop can be exercised without wall-clock
    /// delays or subprocess management.
    #[allow(clippy::too_many_arguments)]
    fn run_one_session(
        &self,
        config: &CryoConfig,
        cryo_state: &CryoState,
        server: &crate::socket::SocketServer,
        delayed_wake: Option<&str>,
        wake_sources: &[PathBuf],
        provider_env: &std::collections::HashMap<String, String>,
        provider_name: Option<&str>,
        retry_remaining: bool,
    ) -> Result<SessionLoopOutcome> {
        self.launcher.run_session(
            self,
            config,
            cryo_state,
            server,
            delayed_wake,
            wake_sources,
            provider_env,
            provider_name,
            retry_remaining,
        )
    }

    /// Deliver an IPC response to a client without aborting the active agent
    /// session if the peer disconnected (e.g. EPIPE / connection reset).
    fn respond_best_effort(runtime: &mut impl SessionRuntime, ok: bool, message: String) {
        if let Err(e) = runtime.respond(ok, message) {
            eprintln!("Daemon: IPC client disconnected while writing response: {e}");
        }
    }

    fn handle_active_request(
        &self,
        request: crate::socket::Request,
        runtime: &mut impl SessionRuntime,
        effects: &mut impl SessionEffects,
        state: ActiveRequestState<'_>,
    ) -> Result<()> {
        match DaemonRequest::from(request) {
            DaemonRequest::Ping => {
                Self::respond_best_effort(runtime, true, "pong".into());
            }
            DaemonRequest::Hello { protocol_version } => {
                let response = ipc_protocol_response(protocol_version);
                Self::respond_best_effort(runtime, response.ok, response.message);
            }
            DaemonRequest::Send { text, question } => {
                if text.trim().is_empty() {
                    Self::respond_best_effort(
                        runtime,
                        false,
                        "send refused: message text cannot be empty.".into(),
                    );
                    return Ok(());
                }
                let has_claimed_batch = state.inbox_state.has_claimed_batch();
                match effects.write_reply(
                    ReplyAuthor::Agent,
                    &text,
                    self.clock.local_now(),
                    question,
                ) {
                    Ok(()) => {
                        if has_claimed_batch {
                            state.inbox_state.complete_agent_send();
                        } else {
                            state.inbox_state.record_status_send();
                        }
                        // `send --stdin` bodies end with the heredoc's final
                        // newline; trim it so the log line doesn't render a
                        // meaningless trailing ⏎ inside the quotes.
                        state
                            .logger
                            .log_event(&format!("send: \"{}\"", text.trim_end()))?;
                        Self::respond_best_effort(runtime, true, "Message sent".into());
                    }
                    Err(e) => {
                        state.logger.log_event(&format!("send failed: {e}"))?;
                        Self::respond_best_effort(
                            runtime,
                            false,
                            format!("Failed to write message: {e}"),
                        );
                    }
                }
            }
            DaemonRequest::Call {
                subject,
                brief,
                files,
                urgency,
            } => {
                if subject.trim().is_empty() || brief.trim().is_empty() {
                    Self::respond_best_effort(
                        runtime,
                        false,
                        "call request refused: --subject and --brief cannot be empty.".into(),
                    );
                    return Ok(());
                }
                let parsed_urgency = match crate::call_request::CallUrgency::parse(&urgency) {
                    Ok(u) => u,
                    Err(e) => {
                        Self::respond_best_effort(runtime, false, format!("{e}"));
                        return Ok(());
                    }
                };
                match effects.request_call(
                    &subject,
                    &brief,
                    &files,
                    parsed_urgency,
                    self.clock.local_now(),
                ) {
                    Ok(req) => {
                        // A call request posts a visible outbox card (satisfying
                        // Invariant 1) without discharging an active Invariant 2
                        // inbox reply obligation until an explicit `send` or
                        // completed conversation answers the operator.
                        state.inbox_state.record_status_send();
                        state.logger.log_event(&format!(
                            "call requested: id={} urgency={} subject=\"{}\"",
                            req.id,
                            req.urgency.as_str(),
                            req.subject
                        ))?;
                        Self::respond_best_effort(
                            runtime,
                            true,
                            format!(
                                "Call request placed (id: {}, expires: {}). When answered, the \
                                 voice assistant will brief the human and post a Call Summary \
                                 (or send delegated tasks to your inbox). You may hibernate with \
                                 a linger window (e.g. `cryo-agent hibernate --linger 300`).",
                                req.id, req.expires_at
                            ),
                        );
                    }
                    Err(e) => {
                        state
                            .logger
                            .log_event(&format!("call request refused: {e}"))?;
                        Self::respond_best_effort(runtime, false, format!("{e}"));
                    }
                }
            }
            DaemonRequest::Hibernate {
                complete,
                exit_code,
                summary,
                linger,
            } => {
                if state.wait.parked_deadline.is_some() && exit_code == 0 {
                    // A hibernate is already parked for this session. Refuse
                    // BEFORE resolving or logging the request: a second answer
                    // could contradict the parked call's eventual resolution,
                    // and a refused `--complete` must not write its terminal
                    // "plan complete" log marker. If the earlier call was
                    // killed, the linger tick reclaims the slot within one
                    // iteration, so a retry succeeds.
                    state
                        .logger
                        .log_event("hibernate refused: another hibernate is parked")?;
                    Self::respond_best_effort(
                        runtime,
                        false,
                        "hibernate refused: another hibernate is already parked for this session; \
                         if your earlier call was killed, retry in a moment."
                            .into(),
                    );
                    return Ok(());
                }
                if exit_code != 0 && state.wait.parked_deadline.is_some() {
                    // Failure reports are never gated — not even by a parked
                    // hibernate. Release the parked call (its client is
                    // typically already gone) and record this failure.
                    Self::release_parked_call(runtime, state.wait, state.logger);
                }
                let has_due_todo = effects
                    .next_valid_todo_wake()
                    .is_some_and(|wake| wake <= self.clock.local_now());
                let decision = resolve_hibernate_request(
                    complete,
                    exit_code,
                    summary.as_deref(),
                    effects.has_pending_todo_with_valid_wake(),
                    effects.has_unread_inbox(),
                    has_due_todo,
                );
                state.logger.log_event(&decision.log_event)?;
                let linger_secs = if decision.outcome == Some(SessionLoopOutcome::Hibernate) {
                    effective_linger_secs(linger)
                } else {
                    0
                };
                if linger_secs > 0 {
                    // Quiet chamber + open window: hold the hibernate instead
                    // of granting it. The parked responder is answered by the
                    // linger tick — with new work (ok=false) or with sleep
                    // (ok=true on TODO-due / expiry).
                    *state.hibernate_outcome = decision.outcome;
                    runtime.park()?;
                    let now_mono = self.clock.monotonic_now();
                    state.wait.parked_deadline = now_mono
                        .checked_add(Duration::from_secs(linger_secs))
                        .or(Some(now_mono));
                    state.wait.parked_since = Some(now_mono);
                    state.wait.last_todo_check = None;
                    state
                        .logger
                        .log_event(&format!("hibernate: parked ({linger_secs}s reply window)"))?;
                } else {
                    if let Some(outcome) = decision.outcome {
                        *state.hibernate_outcome = Some(outcome);
                    }
                    Self::respond_best_effort(
                        runtime,
                        decision.response_ok,
                        decision.response_message.into(),
                    );
                }
            }
            DaemonRequest::Receive => {
                if state.inbox_state.has_claimed_batch() {
                    Self::respond_best_effort(
                        runtime,
                        false,
                        "receive refused: send a message for the current inbox batch before receiving again."
                            .into(),
                    );
                    return Ok(());
                }

                let ReceiveRequestOutcome {
                    ok,
                    message,
                    log_event,
                    claimed_filenames,
                } = handle_receive_request(effects);
                if ok {
                    state.inbox_state.record_claimed_batch(&claimed_filenames);
                }
                Self::respond_best_effort(runtime, ok, message);
                if let Some(event) = log_event {
                    state.logger.log_event(&event)?;
                }
            }
            DaemonRequest::Dialog { filter } => {
                let outcome =
                    handle_dialog_request(filter, state.inbox_state.claimed_filenames(), effects);
                if !outcome.claimed_filenames.is_empty() {
                    state
                        .inbox_state
                        .record_claimed_batch(&outcome.claimed_filenames);
                }
                Self::respond_best_effort(runtime, outcome.ok, outcome.message);
                if let Some(event) = outcome.log_event {
                    state.logger.log_event(&event)?;
                }
            }
            DaemonRequest::Todo(todo_request) => {
                let TodoRequestOutcome {
                    ok,
                    message,
                    log_event,
                } = handle_todo_request(todo_request, effects, self.clock.local_now());
                if let Some(event) = log_event {
                    state.logger.log_event(&event)?;
                }
                Self::respond_best_effort(runtime, ok, message);
            }
        }
        Ok(())
    }

    fn finalize_human_replies(
        &self,
        effects: &mut impl SessionEffects,
        logger: &mut crate::log::EventLogger,
        inbox_state: &mut SessionInboxState,
        session_number: u32,
        clean_hibernate: bool,
        suppress_missing_outbound: bool,
    ) {
        // Keep raw agent stdout/stderr in the owner-only `cryo-agent.log`;
        // shared conversations receive only a generic session reference.
        let debug_suffix = if clean_hibernate {
            String::new()
        } else {
            crash_diagnostic_reference(session_number)
        };
        let mut daemon_wrote_reply = false;
        let message_count = inbox_state.claimed_message_count();
        if message_count > 0 {
            let text = format!(
                "{}{debug_suffix}",
                daemon_unanswered_reply_text(clean_hibernate)
            );
            match effects.write_reply(ReplyAuthor::Daemon, &text, self.clock.local_now(), false) {
                Ok(()) => {
                    if let Err(e) = logger.log_event(&format!(
                        "daemon reply: {} unanswered inbox message{} [{}]",
                        message_count,
                        if message_count == 1 { "" } else { "s" },
                        inbox_state.claimed_filenames().join(", "),
                    )) {
                        eprintln!("Daemon: failed to log daemon reply: {e}");
                    }
                    inbox_state.complete_daemon_fallback();
                    daemon_wrote_reply = true;
                }
                Err(e) => {
                    eprintln!(
                        "Daemon: failed to write daemon reply for unanswered inbox messages: {e:#}"
                    );
                    if let Err(log_err) = logger.log_event(&format!("daemon reply failed: {e:#}")) {
                        eprintln!("Daemon: failed to log daemon reply failure: {log_err}");
                    }
                }
            }
        }

        if message_count == 0
            && !inbox_state.has_agent_outbound_message()
            && !daemon_wrote_reply
            && !suppress_missing_outbound
        {
            match effects.write_reply(
                ReplyAuthor::Daemon,
                &format!(
                    "{}{debug_suffix}",
                    daemon_missing_outbound_text(clean_hibernate)
                ),
                self.clock.local_now(),
                false,
            ) {
                Ok(()) => {
                    if let Err(e) =
                        logger.log_event("daemon reply: no outbound message sent by agent")
                    {
                        eprintln!("Daemon: failed to log daemon status reply: {e}");
                    }
                }
                Err(e) => {
                    eprintln!(
                        "Daemon: failed to write daemon status for session without outbound message: {e:#}"
                    );
                    if let Err(log_err) =
                        logger.log_event(&format!("daemon status reply failed: {e:#}"))
                    {
                        eprintln!("Daemon: failed to log daemon status reply failure: {log_err}");
                    }
                }
            }
        }
    }

    fn write_deferred_retry_failure_reply(&self, session_number: u32) {
        let text = format!(
            "{}{}",
            daemon_missing_outbound_text(false),
            crash_diagnostic_reference(session_number)
        );
        let mut effects = effects::FsSessionEffects::new(&self.dir);
        if let Err(e) =
            effects.write_reply(ReplyAuthor::Daemon, &text, self.clock.local_now(), false)
        {
            eprintln!("Daemon: failed to write deferred retry failure reply: {e:#}");
        }
    }

    /// Best-effort release of a parked hibernate when the session ends for
    /// reasons other than the reply window's own resolutions (mail, due TODO,
    /// expiry). Never fails the caller: the blocked cryo-agent may already be
    /// dead.
    fn release_parked_call(
        runtime: &mut impl SessionRuntime,
        wait_state: &mut SessionWaitState,
        logger: &mut crate::log::EventLogger,
    ) {
        if wait_state.parked_deadline.take().is_some() {
            let _ = runtime.respond_parked(true, "Hibernating.".into());
            let _ = logger.log_event("linger: interrupted — hibernate accepted");
        }
    }

    /// A linger-release log failure must not skip finalization of
    /// already-claimed batches: finalize best-effort, then propagate.
    fn linger_release_log_failed(
        &self,
        effects: &mut impl SessionEffects,
        mut logger: crate::log::EventLogger,
        inbox_state: &mut SessionInboxState,
        session_number: u32,
        clean_hibernate: bool,
        error: anyhow::Error,
    ) -> anyhow::Error {
        self.finalize_human_replies(
            effects,
            &mut logger,
            inbox_state,
            session_number,
            clean_hibernate,
            false,
        );
        let _ = logger.finish(&format!("error logging linger release: {error}"));
        error
    }

    fn drive_active_session(
        &self,
        runtime: &mut impl SessionRuntime,
        effects: &mut impl SessionEffects,
        context: ActiveSessionContext<'_>,
        mut logger: crate::log::EventLogger,
    ) -> Result<SessionLoopOutcome> {
        let mut deadline = if context.timeout_secs > 0 {
            context
                .spawn_time
                .checked_add(Duration::from_secs(context.timeout_secs))
        } else {
            None
        };
        let mut wait_state = SessionWaitState {
            parked_deadline: None,
            parked_since: None,
            reset_session_deadline: false,
            last_todo_check: None,
        };

        let mut hibernate_outcome: Option<SessionLoopOutcome> = None;
        let mut inbox_state = SessionInboxState::new();
        let session_number = context.cryo_state.session_number;

        // Linger-release log failure: finalize claimed batches and propagate.
        // A macro because each arm moves `logger` while `effects` and
        // `inbox_state` stay borrowed — a closure cannot do both.
        macro_rules! linger_log_failed {
            ($e:expr, $clean:expr) => {
                return Err(self.linger_release_log_failed(
                    effects,
                    logger,
                    &mut inbox_state,
                    session_number,
                    $clean,
                    $e,
                ))
            };
        }
        let expected_instance_id = context.cryo_state.instance_id.as_deref();

        loop {
            if self.shutdown.load(Ordering::Relaxed) {
                Self::release_parked_call(runtime, &mut wait_state, &mut logger);
                runtime.terminate();
                let clean_hibernate = hibernate_outcome.is_some();
                let decision = resolve_interrupted_session(
                    SessionInterruption::Shutdown,
                    hibernate_outcome.take(),
                );
                self.finalize_human_replies(
                    effects,
                    &mut logger,
                    &mut inbox_state,
                    session_number,
                    clean_hibernate,
                    false,
                );
                logger.finish(decision.finish_reason)?;
                return Ok(decision.outcome);
            }

            if wait_state.parked_deadline.is_none() {
                if let Some(d) = deadline {
                    if self.clock.monotonic_now() >= d {
                        eprintln!(
                            "Daemon: session timeout ({}s) — killing agent",
                            context.timeout_secs
                        );
                        runtime.terminate();
                        let clean_hibernate = hibernate_outcome.is_some();
                        let decision = resolve_interrupted_session(
                            SessionInterruption::Timeout,
                            hibernate_outcome.take(),
                        );
                        self.finalize_human_replies(
                            effects,
                            &mut logger,
                            &mut inbox_state,
                            session_number,
                            clean_hibernate,
                            false,
                        );
                        logger.finish(decision.finish_reason)?;
                        return Ok(decision.outcome);
                    }
                }
            }

            match runtime.accept_request(expected_instance_id) {
                Ok(Some(request)) => {
                    if let Err(e) = self.handle_active_request(
                        request,
                        runtime,
                        effects,
                        ActiveRequestState {
                            logger: &mut logger,
                            hibernate_outcome: &mut hibernate_outcome,
                            inbox_state: &mut inbox_state,
                            wait: &mut wait_state,
                        },
                    ) {
                        Self::release_parked_call(runtime, &mut wait_state, &mut logger);
                        let clean_hibernate = hibernate_outcome.is_some();
                        self.finalize_human_replies(
                            effects,
                            &mut logger,
                            &mut inbox_state,
                            session_number,
                            clean_hibernate,
                            false,
                        );
                        logger.finish(&format!("error handling agent request: {e}"))?;
                        return Err(e);
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    eprintln!("Daemon: socket accept error: {e}");
                }
            }

            match runtime.try_wait() {
                Ok(Some(status)) => {
                    let elapsed = self
                        .clock
                        .monotonic_now()
                        .saturating_duration_since(context.spawn_time);
                    let exit_code = status.code;
                    logger.log_event(&format!(
                        "agent exited (code {})",
                        exit_code
                            .map(|c| c.to_string())
                            .unwrap_or_else(|| "signal".into())
                    ))?;

                    let clean_hibernate = hibernate_outcome.is_some();
                    let decision = resolve_child_exit(hibernate_outcome.take(), elapsed, exit_code);
                    if decision.quick_exit {
                        let elapsed_s = format!("{:.1}s", elapsed.as_secs_f32());
                        eprintln!(
                            "Daemon: agent exited in {elapsed_s} without hibernating — possible causes:\n  \
                             - Missing or invalid API key\n  \
                             - Agent command misconfigured (try running it manually)\n  \
                             - Check cryo-agent.log for details"
                        );
                        logger.log_event(&format!(
                            "quick exit detected ({elapsed_s} without hibernate)"
                        ))?;
                    }
                    Self::release_parked_call(runtime, &mut wait_state, &mut logger);
                    let mut outcome = decision.outcome;
                    if decision.retryable && session_has_retry_blocking_side_effects(&inbox_state) {
                        logger.log_event(
                            "retry disabled: session already sent or received messages",
                        )?;
                        outcome = outcome.without_retry();
                    }
                    let suppress_missing_outbound = context.retry_remaining
                        && outcome.is_retryable()
                        && !inbox_state.has_claimed_batch()
                        && !inbox_state.has_agent_outbound_message();
                    if suppress_missing_outbound {
                        logger.log_event(
                            "daemon reply deferred: retryable agent failure, retry remains",
                        )?;
                    }
                    self.finalize_human_replies(
                        effects,
                        &mut logger,
                        &mut inbox_state,
                        session_number,
                        clean_hibernate,
                        suppress_missing_outbound,
                    );
                    logger.finish(decision.finish_reason)?;
                    return Ok(outcome);
                }
                Ok(None) => {}
                Err(e) => {
                    Self::release_parked_call(runtime, &mut wait_state, &mut logger);
                    let clean_hibernate = hibernate_outcome.is_some();
                    self.finalize_human_replies(
                        effects,
                        &mut logger,
                        &mut inbox_state,
                        session_number,
                        clean_hibernate,
                        false,
                    );
                    logger.finish(&format!("error checking agent: {e}"))?;
                    return Err(e.into());
                }
            }

            if let Some(window_deadline) = wait_state.parked_deadline {
                // Reply-window linger. Notice-only: never claims a batch, so a
                // dead client here loses nothing.
                let now_mono = self.clock.monotonic_now();
                let todo_check_due = wait_state.last_todo_check.is_none_or(|t| {
                    now_mono.saturating_duration_since(t) >= Duration::from_secs(1)
                });
                if todo_check_due {
                    wait_state.last_todo_check = Some(now_mono);
                    // Expire overdue call requests while lingering so an agent
                    // parked after `cryo-agent call` gets woken immediately on
                    // ring timeout even if cryohub is offline.
                    let _ =
                        crate::call_request::sweep_call_requests(&self.dir, self.clock.local_now());
                }
                if runtime.reclaim_parked_if_disconnected() {
                    wait_state.parked_deadline = None;
                    // Pause, don't reset: the recorded hibernate stands, so if
                    // the agent exits now the session ends cleanly, and a
                    // repeatedly-killed client cannot mint fresh session budgets.
                    if let (Some(d), Some(since)) = (deadline, wait_state.parked_since.take()) {
                        deadline = d.checked_add(
                            self.clock.monotonic_now().saturating_duration_since(since),
                        );
                    }
                    if let Err(e) =
                        logger.log_event("linger: client disconnected — hibernate stands")
                    {
                        linger_log_failed!(e, hibernate_outcome.is_some());
                    }
                } else if effects.has_unread_inbox() {
                    // New mail inside the window: reject the parked hibernate
                    // so the same LLM context handles it. Commit the
                    // transition only once the rejection is DELIVERED — a
                    // client that died between the disconnect probe and this
                    // response never saw it, so its hibernate must stand and
                    // the mail waits for a fresh session.
                    if runtime
                        .respond_parked(false, HIBERNATE_LINGER_INBOX_RESPONSE.into())
                        .is_ok()
                    {
                        // The earlier hibernate no longer covers this work —
                        // clear it so a crash from here is real.
                        wait_state.parked_deadline = None;
                        wait_state.parked_since = None;
                        wait_state.reset_session_deadline = true;
                        hibernate_outcome = None;
                        if let Err(e) =
                            logger.log_event("linger: released — inbox message(s) waiting")
                        {
                            linger_log_failed!(e, false);
                        }
                    } else {
                        // Same bookkeeping as the disconnect-reclaim arm.
                        wait_state.parked_deadline = None;
                        if let (Some(d), Some(since)) = (deadline, wait_state.parked_since.take()) {
                            deadline = d.checked_add(
                                self.clock.monotonic_now().saturating_duration_since(since),
                            );
                        }
                        if let Err(e) = logger.log_event(
                            "linger: client disconnected before release — hibernate stands",
                        ) {
                            linger_log_failed!(e, hibernate_outcome.is_some());
                        }
                    }
                } else if todo_check_due
                    && effects
                        .next_valid_todo_wake()
                        .is_some_and(|wake| wake <= self.clock.local_now())
                {
                    // A TODO came due: end the window, grant the sleep. The
                    // outer loop claims the TODO and runs it in a fresh
                    // session with a proper wake prompt.
                    wait_state.parked_deadline = None;
                    wait_state.parked_since = None;
                    if let Err(e) =
                        logger.log_event("linger: released — TODO due, hibernate accepted")
                    {
                        let _ =
                            runtime.respond_parked(true, HIBERNATE_LINGER_TODO_DUE_RESPONSE.into());
                        linger_log_failed!(e, hibernate_outcome.is_some());
                    }
                    if runtime
                        .respond_parked(true, HIBERNATE_LINGER_TODO_DUE_RESPONSE.into())
                        .is_err()
                    {
                        let _ = logger.log_event("linger: parked respond failed after release");
                    }
                } else if now_mono >= window_deadline {
                    wait_state.parked_deadline = None;
                    wait_state.parked_since = None;
                    if let Err(e) = logger.log_event("linger: expired — hibernate accepted") {
                        let _ = runtime.respond_parked(true, "Hibernating.".into());
                        linger_log_failed!(e, hibernate_outcome.is_some());
                    }
                    if runtime.respond_parked(true, "Hibernating.".into()).is_err() {
                        let _ = logger.log_event("linger: parked respond failed after expiry");
                    }
                }
                // Quiet and inside the window: keep lingering.
            }
            if wait_state.reset_session_deadline {
                wait_state.reset_session_deadline = false;
                deadline = if context.timeout_secs > 0 {
                    self.clock
                        .monotonic_now()
                        .checked_add(Duration::from_secs(context.timeout_secs))
                } else {
                    None
                };
            }

            self.clock.sleep(Duration::from_millis(100));
        }
    }

    fn get_task(&self) -> Option<String> {
        crate::log::parse_latest_session_task(&self.log_path)
            .ok()
            .flatten()
    }

    /// Claim all past-due TODOs for the upcoming wake under `wake_id` and
    /// return how many were claimed. Errors propagate: the caller must
    /// distinguish "nothing due" from "cannot read/write todo.json".
    fn claim_past_due_todos(&self, wake_id: &str) -> Result<usize> {
        let now = self.clock.local_now();
        let items =
            crate::todo::TodoFile::new(self.dir.join("todo.json")).claim_due_for(&now, wake_id)?;
        if !items.is_empty() {
            eprintln!("Daemon: claimed {} due TODO(s)", items.len());
        }
        Ok(items.len())
    }

    /// Mark claimed TODOs belonging to `wake_id` as done after a successful
    /// session. Returns `Err` when persistence fails so the event loop can
    /// retry finalization before starting subsequent work.
    fn complete_claimed_todos(&self, wake_id: &str) -> Result<()> {
        match crate::todo::TodoFile::new(self.dir.join("todo.json")).complete_claimed_for(wake_id) {
            Ok(items) => {
                if !items.is_empty() {
                    eprintln!("Daemon: completed {} claimed TODO(s)", items.len());
                }
                Ok(())
            }
            Err(e) => {
                eprintln!("Daemon: failed to complete claimed TODOs: {e}");
                Err(e)
            }
        }
    }

    /// Re-inject claimed TODOs after a crashed session. When `owner` is
    /// `Some(wake_id)`, reschedules only that wake's claims; when `None`
    /// (startup crash recovery), reschedules all orphaned claims.
    fn reschedule_claimed_after_crash(&self, owner: Option<&str>) -> Result<bool> {
        let now = self.clock.local_now();
        let ids = match crate::todo::TodoFile::new(self.dir.join("todo.json"))
            .reschedule_claimed_for_after_crash(now, owner)
        {
            Ok(ids) => ids,
            Err(e) => {
                eprintln!("Daemon: failed to reschedule TODO list: {e}");
                return Err(e);
            }
        };
        if ids.is_empty() {
            return Ok(false);
        }
        eprintln!(
            "Daemon: rescheduled {} claimed TODO(s) after crash (new ids: {:?})",
            ids.len(),
            ids,
        );
        Ok(true)
    }
}

#[cfg(test)]
#[path = "unit_tests/daemon.rs"]
mod tests;

#[cfg(test)]
#[path = "unit_tests/daemon/dialog.rs"]
mod dialog_tests;

#[cfg(test)]
#[path = "unit_tests/daemon/request.rs"]
mod request_tests;

#[cfg(test)]
#[path = "unit_tests/daemon/session.rs"]
mod session_tests;

#[cfg(test)]
#[path = "unit_tests/daemon_properties.rs"]
mod property_tests;
