use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::config::CryoConfig;
use crate::process::{is_process_group_alive, send_signal_group};
use crate::state::CryoState;

use super::effects::FsSessionEffects;
use super::inbox::SessionInboxState;
use super::{session_prompt_notice, ActiveSessionContext, Clock, Daemon, SessionLoopOutcome};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ChildExitStatus {
    pub(super) code: Option<i32>,
}

pub(super) trait SessionRuntime {
    fn accept_request(
        &mut self,
        expected_instance_id: Option<&str>,
    ) -> Result<Option<crate::socket::Request>>;
    fn respond(&mut self, ok: bool, message: String) -> Result<()>;
    /// Move the pending responder into a parked slot without responding.
    /// The parked client stays blocked until `respond_parked`.
    fn park(&mut self) -> Result<()>;
    /// Respond from the parked slot and clear it.
    fn respond_parked(&mut self, ok: bool, message: String) -> Result<()>;
    /// If the parked client has closed its connection (e.g. the agent
    /// runner's shell timeout killed the blocked `cryo-agent hibernate`), drop the
    /// dead responder and return true. Returns false when nothing is parked
    /// or the client is still alive.
    fn reclaim_parked_if_disconnected(&mut self) -> bool;
    fn try_wait(&mut self) -> std::io::Result<Option<ChildExitStatus>>;
    fn terminate(&mut self);
}

struct ProcessSessionRuntime<'a> {
    server: &'a crate::socket::SocketServer,
    child: &'a mut SupervisedChild,
    clock: Arc<dyn Clock>,
    pending_responder: Option<crate::socket::Responder>,
    parked_responder: Option<crate::socket::Responder>,
}

/// RAII wrapper around a spawned agent child process and its process group.
/// Installed immediately after `spawn()` so any early error return (such as a
/// post-spawn `logger.log_event` failure) still terminates and reaps the child
/// and any surviving grandchildren in its process group.
struct SupervisedChild {
    child: std::process::Child,
    pgid: u32,
    clock: Arc<dyn Clock>,
    /// True once the direct child has been reaped AND the process group has
    /// been confirmed empty (or explicitly torn down), preventing signals to
    /// a later-recycled PGID.
    group_cleaned: bool,
    child_reaped: bool,
}

impl SupervisedChild {
    fn new(child: std::process::Child, clock: Arc<dyn Clock>) -> Self {
        let pgid = child.id();
        Self {
            child,
            pgid,
            clock,
            group_cleaned: false,
            child_reaped: false,
        }
    }

    fn pid(&self) -> u32 {
        self.pgid
    }

    fn try_wait(&mut self) -> std::io::Result<Option<ChildExitStatus>> {
        if self.child_reaped {
            return Ok(None);
        }
        match self.child.try_wait()? {
            Some(status) => {
                self.child_reaped = true;
                // Clean up any surviving grandchildren in the agent's process
                // group right after the leader exits (while the group is still
                // active and therefore cannot have been recycled).
                if is_process_group_alive(self.pgid) {
                    self.terminate_group_members();
                }
                self.group_cleaned = true;
                Ok(Some(ChildExitStatus {
                    code: status.code(),
                }))
            }
            None => Ok(None),
        }
    }

    fn terminate(&mut self) {
        if self.group_cleaned {
            return;
        }
        if !self.child_reaped && matches!(self.child.try_wait(), Ok(Some(_))) {
            self.child_reaped = true;
        }
        // If the leader is still alive OR any grandchild still lives in the
        // process group, signal the group with SIGTERM, wait up to 2s, and
        // escalate to SIGKILL if any member survives.
        if !self.child_reaped || is_process_group_alive(self.pgid) {
            self.terminate_group_members();
        }
        if !self.child_reaped {
            let _ = self.child.wait();
            self.child_reaped = true;
        }
        self.group_cleaned = true;
    }

    fn terminate_group_members(&mut self) {
        send_signal_group(self.pgid, libc::SIGTERM);
        // Poll in small increments up to 2s so fast-exiting agents finish
        // immediately while still giving stubborn processes the full 2s grace.
        let mut waited = Duration::ZERO;
        let grace = Duration::from_secs(2);
        let step = Duration::from_millis(100);
        while waited < grace {
            if !self.child_reaped && matches!(self.child.try_wait(), Ok(Some(_))) {
                self.child_reaped = true;
            }
            if self.child_reaped && !is_process_group_alive(self.pgid) {
                return;
            }
            let sleep_for = step.min(grace.saturating_sub(waited));
            self.clock.sleep(sleep_for);
            waited += sleep_for;
        }
        if !self.child_reaped && matches!(self.child.try_wait(), Ok(Some(_))) {
            self.child_reaped = true;
        }
        if !self.child_reaped || is_process_group_alive(self.pgid) {
            send_signal_group(self.pgid, libc::SIGKILL);
        }
        if !self.child_reaped {
            let _ = self.child.wait();
            self.child_reaped = true;
        }
    }
}

impl Drop for SupervisedChild {
    fn drop(&mut self) {
        self.terminate();
    }
}

impl<'a> ProcessSessionRuntime<'a> {
    fn new(
        server: &'a crate::socket::SocketServer,
        child: &'a mut SupervisedChild,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            server,
            child,
            clock,
            pending_responder: None,
            parked_responder: None,
        }
    }
}

impl SessionRuntime for ProcessSessionRuntime<'_> {
    fn accept_request(
        &mut self,
        expected_instance_id: Option<&str>,
    ) -> Result<Option<crate::socket::Request>> {
        match self.server.accept_one(expected_instance_id) {
            Ok(Some((request, responder))) => {
                self.pending_responder = Some(responder);
                Ok(Some(request))
            }
            Ok(None) => Ok(None),
            Err(e) => {
                if let Some(io_err) = e.downcast_ref::<std::io::Error>() {
                    if io_err.kind() == std::io::ErrorKind::WouldBlock {
                        return Ok(None);
                    }
                }
                Err(e)
            }
        }
    }

    fn respond(&mut self, ok: bool, message: String) -> Result<()> {
        let responder = self
            .pending_responder
            .take()
            .context("Missing pending session responder")?;
        responder.respond(&crate::socket::Response { ok, message })?;
        Ok(())
    }

    fn park(&mut self) -> Result<()> {
        anyhow::ensure!(
            self.parked_responder.is_none(),
            "a wait is already parked for this session"
        );
        let responder = self
            .pending_responder
            .take()
            .context("Missing pending session responder to park")?;
        self.parked_responder = Some(responder);
        Ok(())
    }

    fn respond_parked(&mut self, ok: bool, message: String) -> Result<()> {
        let responder = self
            .parked_responder
            .take()
            .context("Missing parked responder")?;
        responder.respond(&crate::socket::Response { ok, message })?;
        Ok(())
    }

    fn reclaim_parked_if_disconnected(&mut self) -> bool {
        let disconnected = self
            .parked_responder
            .as_ref()
            .is_some_and(|responder| responder.peer_disconnected());
        if disconnected {
            self.parked_responder = None;
        }
        disconnected
    }

    fn try_wait(&mut self) -> std::io::Result<Option<ChildExitStatus>> {
        self.child.try_wait()
    }

    fn terminate(&mut self) {
        let _ = &self.clock;
        self.child.terminate();
    }
}

/// Materializes a single agent session.
///
/// Production code spawns a real child via [`ProcessSessionLauncher`]; tests
/// can swap in a scripted implementation that bypasses process creation and
/// drives the session purely through the injected `Clock` and event source.
/// This is what makes multi-session behavior (wake -> run -> hibernate -> sleep
/// -> wake) testable in-process without wall-clock delays.
pub(super) trait SessionLauncher: Send + Sync {
    #[allow(clippy::too_many_arguments)]
    fn run_session(
        &self,
        daemon: &Daemon,
        config: &CryoConfig,
        cryo_state: &CryoState,
        server: &crate::socket::SocketServer,
        delayed_wake: Option<&str>,
        wake_sources: &[PathBuf],
        provider_env: &std::collections::HashMap<String, String>,
        provider_name: Option<&str>,
        retry_remaining: bool,
    ) -> Result<SessionLoopOutcome>;
}

/// Production `SessionLauncher`: spawns a real agent subprocess, wraps it in
/// `ProcessSessionRuntime`, and delegates to `Daemon::drive_active_session`.
pub(super) struct ProcessSessionLauncher;

impl SessionLauncher for ProcessSessionLauncher {
    #[allow(clippy::too_many_arguments)]
    fn run_session(
        &self,
        daemon: &Daemon,
        config: &CryoConfig,
        cryo_state: &CryoState,
        server: &crate::socket::SocketServer,
        delayed_wake: Option<&str>,
        wake_sources: &[PathBuf],
        provider_env: &std::collections::HashMap<String, String>,
        provider_name: Option<&str>,
        retry_remaining: bool,
    ) -> Result<SessionLoopOutcome> {
        let agent_cmd = config.agent.clone();

        let task = daemon
            .get_task()
            .unwrap_or_else(|| "Continue the plan".to_string());

        let timeout_secs = config.max_session_duration;

        eprintln!(
            "Daemon: Session #{}: Running agent...",
            cryo_state.session_number
        );

        let store = crate::channel::store::MessageStore::new(daemon.dir.clone());

        // Inbox messages are not shown inline anymore. The daemon still
        // detects whether any are waiting so it can tell the agent to run
        // `cryo-agent receive`, but the content itself stays hidden until
        // the agent explicitly asks for it.
        let inbox_filenames: Vec<String> = store.list_inbox_filenames()?;
        let inbox_waiting = !inbox_filenames.is_empty();
        let mut inbox_sources = format_wake_sources(&daemon.dir, wake_sources);
        if inbox_waiting && inbox_sources.is_empty() {
            inbox_sources.push(display_source_path(
                &daemon.dir,
                &daemon.dir.join("messages").join("inbox"),
            ));
        }

        let todo_path = daemon.dir.join("todo.json");
        let todo_display = match crate::todo::TodoFile::new(&todo_path).display_for_prompt() {
            Ok(display) => display,
            Err(err) => {
                eprintln!(
                    "Daemon: Error loading TODO list from {}: {}",
                    todo_path.display(),
                    err
                );
                format!("Error loading TODO list ({err}). Please check todo.json.")
            }
        };

        let notice = session_prompt_notice(delayed_wake, cryo_state.previous_session_crashed);

        // Reload `project_dirs` from `cryo.toml` before each wake so edits made
        // through the Hub API take effect on the next session without a daemon
        // restart (matching how `plan.md` edits apply on the next wake).
        let project_dirs = effective_project_dirs(&daemon.dir, &config.project_dirs);

        let agent_config = crate::agent::AgentConfig {
            session_number: cryo_state.session_number,
            task: task.clone(),
            delayed_wake: notice,
            todo_list: todo_display,
            inbox_waiting,
            inbox_sources,
            project_dirs,
        };
        let prompt = crate::agent::build_prompt(&agent_config);

        let mut logger = crate::log::EventLogger::begin(
            &daemon.log_path,
            cryo_state.session_number,
            &task,
            &agent_cmd,
            &inbox_filenames,
        )?;

        if let Some(notice) = delayed_wake {
            logger.log_event(&format!("delayed wake: {notice}"))?;
        }
        if cryo_state.previous_session_crashed {
            logger.log_event("previous session crashed — agent advised to check inbox archive")?;
        }

        let mut effects = FsSessionEffects::new(&daemon.dir);
        let mut launch_and_prepare = || -> Result<(SupervisedChild, std::time::Instant)> {
            let agent_log_file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(crate::log::agent_log_path(&daemon.dir))?;

            let child = crate::agent::spawn_agent_in_dir(
                &agent_cmd,
                &prompt,
                Some(agent_log_file),
                provider_env,
                &daemon.dir,
            )?;
            // Install RAII supervision immediately after spawn so any subsequent
            // logging error cannot leak an orphaned agent process group.
            let supervised = SupervisedChild::new(child, Arc::clone(&daemon.clock));
            let child_pid = supervised.pid();
            let spawn_time = daemon.clock.monotonic_now();
            logger.log_event(&format!("agent started (pid {child_pid})"))?;
            if let Some(name) = provider_name {
                logger.log_event(&format!("provider: {name}"))?;
            }
            Ok((supervised, spawn_time))
        };

        let (mut supervised, spawn_time) = match launch_and_prepare() {
            Ok(pair) => pair,
            Err(err) => {
                // Centralize wake finalization for pre-driver failures too:
                // emit a human-visible fallback notice and close the session
                // log cleanly instead of leaving a silent wake.
                let mut inbox_state = SessionInboxState::new();
                daemon.finalize_human_replies(
                    &mut effects,
                    &mut logger,
                    &mut inbox_state,
                    cryo_state.session_number,
                    false,
                    false,
                );
                let _ = logger.finish(&format!("agent launch failed: {err:#}"));
                return Err(err);
            }
        };

        let mut runtime =
            ProcessSessionRuntime::new(server, &mut supervised, Arc::clone(&daemon.clock));
        let context = ActiveSessionContext {
            cryo_state,
            timeout_secs,
            spawn_time,
            retry_remaining,
        };
        let outcome = daemon.drive_active_session(&mut runtime, &mut effects, context, logger);

        // `runtime` borrows `&mut supervised`; drop it first, then ensure the
        // child process group is torn down on any error path (and Drop also
        // enforces this unconditionally).
        drop(runtime);
        if outcome.is_err() {
            supervised.terminate();
        }
        outcome
    }
}

/// True for paths the watcher sees only because of someone else's atomic
/// write. `message::write_message` stages every inbox file as `.<name>.tmp`
/// before renaming it into place, so the watcher reports a path that is gone
/// by the time the agent wakes. Naming it as a wake source sends the agent
/// chasing a file that does not exist — a real session was lost that way.
/// Dotfiles are never canonical chamber messages, so skipping all of them
/// covers editor swap files and similar noise too.
pub(crate) fn is_transient_write_artifact(source: &Path) -> bool {
    source
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with('.'))
}

/// Render wake-source paths for the prompt, dropping transient write
/// artifacts. If that leaves nothing, the caller falls back to naming the
/// inbox directory itself, so the agent still learns where to look.
pub(crate) fn format_wake_sources(chamber_dir: &Path, wake_sources: &[PathBuf]) -> Vec<String> {
    let mut formatted = Vec::new();
    for source in wake_sources {
        if is_transient_write_artifact(source) {
            continue;
        }
        let display = display_source_path(chamber_dir, source);
        if !formatted.iter().any(|existing| existing == &display) {
            formatted.push(display);
        }
    }
    formatted
}

fn display_source_path(chamber_dir: &Path, source: &Path) -> String {
    let root = chamber_dir
        .canonicalize()
        .unwrap_or_else(|_| chamber_dir.to_path_buf());
    let path = source
        .canonicalize()
        .unwrap_or_else(|_| source.to_path_buf());

    path.strip_prefix(&root)
        .unwrap_or(&path)
        .display()
        .to_string()
}

/// Reload `project_dirs` from `<chamber>/cryo.toml` before launching a session,
/// filtering to absolute paths so hand-edited relative paths cannot resolve
/// against an unrelated working directory. Falls back to `fallback` if
/// `cryo.toml` cannot be read.
pub(crate) fn effective_project_dirs(chamber_dir: &Path, fallback: &[PathBuf]) -> Vec<PathBuf> {
    let raw = crate::config::load_config(&crate::config::config_path(chamber_dir))
        .ok()
        .flatten()
        .map(|fresh| fresh.project_dirs)
        .unwrap_or_else(|| fallback.to_vec());
    raw.into_iter().filter(|p| p.is_absolute()).collect()
}
