//! In-process multi-chamber execution supervisor for Cryochamber v2.
//!
//! Replaces per-chamber OS daemons (`com.cryo.daemon.*`) with one panic-isolated
//! `tokio::spawn` task per running chamber inside `cryohub`, sharing one SQLite
//! WAL store (`Db`), one in-process [`EventBus`], exclusive hub home ownership
//! (`.cryohub.lock`), per-chamber serialized lifecycle transitions, and one
//! `0600` Unix socket (`hub.sock`) with per-session 256-bit capability tokens.

pub mod events;
pub mod format;
pub mod proc_id;
pub mod session;
pub mod tokens;
pub mod watch;

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use anyhow::{bail, Context, Result};
use tokio::sync::{oneshot, watch as tokio_watch, Mutex, Notify};
use tokio::task::JoinHandle;

use crate::config::{ProviderConfig, DEFAULT_AGENT, DEFAULT_MAX_SESSION_DURATION_SECS};
use crate::db::chambers::{
    validate_slug, ChamberRecord, ChamberStatus, ChamberSummary, NewChamber,
};
use crate::db::messages::{MessageDirection, MessageRecord, NewMessage};
use crate::db::sessions::SessionStatus;
use crate::db::Db;
use crate::persistence::FileLock;
use crate::process::is_process_group_alive;

pub use events::{EventBus, HubEvent};
pub use format::{v2_attachments_path, V2_ATTACHMENTS_DIR};
pub use session::{OutboundCallPolicy, SupervisorConfig};
pub use tokens::{
    ActiveSessionEntry, SessionIpcCall, SessionIpcReply, SessionTokenGuard, SessionTokenRegistry,
};

use self::format::{crash_fallback_text, export_messages_markdown, unanswered_call_notice_body};
use self::proc_id::{
    clear_session_process_identity, load_session_process_identity, verify_process_identity,
};
use self::session::{local_now, terminate_group_async, ChamberRuntime};

const MAX_LOG_READ_BYTES: u64 = 4 * 1024 * 1024;
const HUB_LOCK_FILENAME: &str = ".cryohub.lock";

/// Summary of startup crash-recovery work performed by [`Supervisor::recover_and_start_all`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecoveryReport {
    pub recovered_sessions: usize,
    pub terminated_processes: usize,
    pub recovered_calls: usize,
    pub resumed_chambers: usize,
}

/// Parameters for creating a new v2 managed chamber under `<cryo_home>/chambers/<slug>/`.
#[derive(Debug, Clone)]
pub struct CreateChamberInput {
    pub slug: String,
    pub name: Option<String>,
    pub agent_cmd: Option<String>,
    pub max_session_duration: Option<u64>,
    pub project_dirs: Vec<PathBuf>,
    pub watch_dirs: Vec<PathBuf>,
    pub provider: Option<ProviderConfig>,
    /// Optional initial content for `<chamber>/AGENTS.md`.
    pub instructions: Option<String>,
    pub start: bool,
}

struct ChamberHandle {
    wake_notify: Arc<Notify>,
    shutdown_tx: tokio_watch::Sender<bool>,
    join: JoinHandle<()>,
}

/// Top-level in-process supervisor owning all active chamber tasks.
pub struct Supervisor {
    db: Arc<Db>,
    cryo_home: PathBuf,
    chambers_root: PathBuf,
    hub_sock_path: PathBuf,
    events: EventBus,
    session_tokens: SessionTokenRegistry,
    config: SupervisorConfig,
    /// Exclusive advisory lock on `<cryo_home>/.cryohub.lock` held for the
    /// lifetime of this supervisor so a second hub instance cannot race on
    /// recovery or displace `hub.sock` (P2-3).
    _hub_lock: FileLock,
    /// Set once `shutdown_all()` starts; rejects new lifecycle mutations (P2-2).
    shutting_down: AtomicBool,
    /// Per-chamber async mutex serializing start/stop/restart/reset/delete (P2-1).
    lifecycle_locks: StdMutex<HashMap<String, Arc<Mutex<()>>>>,
    /// Short-lived map of live chamber tasks (never locked across `join.await`).
    tasks: Mutex<HashMap<String, ChamberHandle>>,
}

impl std::fmt::Debug for Supervisor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Supervisor")
            .field("cryo_home", &self.cryo_home)
            .field("hub_sock_path", &self.hub_sock_path)
            .finish()
    }
}

impl Supervisor {
    /// Construct a `Supervisor` after acquiring exclusive hub ownership over
    /// `cryo_home` via `<cryo_home>/.cryohub.lock`.
    pub fn new(
        db: Arc<Db>,
        cryo_home: PathBuf,
        hub_sock_path: PathBuf,
        config: SupervisorConfig,
    ) -> Result<Self> {
        if !cryo_home.exists() {
            fs::create_dir_all(&cryo_home)
                .with_context(|| format!("failed creating CRYO_HOME {}", cryo_home.display()))?;
            let _ = fs::set_permissions(&cryo_home, fs::Permissions::from_mode(0o700));
        }
        let lock_path = cryo_home.join(HUB_LOCK_FILENAME);
        let hub_lock = FileLock::try_lock_exclusive_in_existing_dir(&cryo_home, &lock_path)
            .with_context(|| format!("failed locking {}", lock_path.display()))?
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Another cryohub instance is already running for {}",
                    cryo_home.display()
                )
            })?;

        let chambers_root = cryo_home.join("chambers");
        Ok(Self {
            db,
            cryo_home,
            chambers_root,
            hub_sock_path,
            events: EventBus::default(),
            session_tokens: SessionTokenRegistry::new(),
            config,
            _hub_lock: hub_lock,
            shutting_down: AtomicBool::new(false),
            lifecycle_locks: StdMutex::new(HashMap::new()),
            tasks: Mutex::new(HashMap::new()),
        })
    }

    pub fn db(&self) -> &Arc<Db> {
        &self.db
    }

    pub fn cryo_home(&self) -> &Path {
        &self.cryo_home
    }

    pub fn chambers_root(&self) -> &Path {
        &self.chambers_root
    }

    pub fn hub_sock_path(&self) -> &Path {
        &self.hub_sock_path
    }

    pub fn events(&self) -> &EventBus {
        &self.events
    }

    pub fn session_tokens(&self) -> &SessionTokenRegistry {
        &self.session_tokens
    }

    pub fn worker_agents(&self) -> &Arc<crate::hub::agents::WorkerAgentHub> {
        &self.config.worker_agents
    }

    pub fn validate_persisted_worker_agent_in_dir(&self, dir: &Path, saved: &str) -> Result<()> {
        let resolved = self.config.worker_agents.resolve_persisted_spec(saved)?;
        let path_env = std::env::var_os("PATH");
        crate::hub::agents::validate_resolved_executable(
            &resolved,
            Some(dir),
            self.effective_extra_bin_dir(),
            path_env.as_deref(),
        )
    }

    pub fn resolve_and_validate_input_worker_agent_in_dir(
        &self,
        dir: &Path,
        input: &str,
    ) -> Result<crate::hub::agents::ResolvedWorkerAgent> {
        let resolved = self.config.worker_agents.resolve_input_spec(input)?;
        let path_env = std::env::var_os("PATH");
        crate::hub::agents::validate_resolved_executable(
            &resolved,
            Some(dir),
            self.effective_extra_bin_dir(),
            path_env.as_deref(),
        )?;
        Ok(resolved)
    }

    fn ensure_not_shutting_down(&self) -> Result<()> {
        if self.shutting_down.load(Ordering::Acquire) {
            bail!("cryohub is shutting down");
        }
        Ok(())
    }

    fn chamber_lifecycle_lock(&self, chamber_id: &str) -> Arc<Mutex<()>> {
        let mut map = self
            .lifecycle_locks
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        Arc::clone(
            map.entry(chamber_id.to_string())
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }

    pub(crate) fn effective_extra_bin_dir(&self) -> Option<&Path> {
        self.config
            .extra_bin_dir
            .as_deref()
            .or_else(|| crate::process::startup_exe_dir())
    }

    /// Startup crash-recovery sweep + resume of all `running` chambers:
    /// 1. Finds all `sessions WHERE status IN ('running', 'lingering')`.
    /// 2. Verifies persisted worker process identity `(boot_id, start_time, pgid)`
    ///    BEFORE signaling — never signals an unrelated or recycled PGID (P1-1).
    /// 3. Finalizes every orphaned session atomically in SQLite (rescheduling
    ///    claimed TODOs, answering unanswered claimed inbox threads, and posting
    ///    Invariant #1 notices).
    /// 4. Reconciles orphaned committed outbound calls and enqueues missed-call notices.
    /// 5. Spawns a panic-isolated [`ChamberRuntime`] for every chamber with
    ///    `status = 'running'`.
    pub async fn recover_and_start_all(self: &Arc<Self>) -> Result<RecoveryReport> {
        self.ensure_not_shutting_down()?;
        let now = local_now();
        let mut report = RecoveryReport::default();

        let active_sessions = self
            .db
            .run_blocking(|db| db.list_active_sessions())
            .await
            .map_err(anyhow::Error::new)?;

        for session in active_sessions {
            let sid = session.id;
            let saved_identity = self
                .db
                .run_blocking(move |db| load_session_process_identity(db, sid))
                .await
                .ok()
                .flatten();

            if let Some(identity) = saved_identity {
                if verify_process_identity(&identity) && is_process_group_alive(identity.pgid) {
                    terminate_group_async(identity.pgid).await;
                    report.terminated_processes += 1;
                }
            }

            let fallback = crash_fallback_text(
                session.session_num,
                "previous session was interrupted when cryohub restarted",
            );
            let res = self
                .db
                .run_blocking(move |db| {
                    clear_session_process_identity(db, sid);
                    db.finish_session_crash(
                        sid,
                        SessionStatus::Crashed,
                        None,
                        Some("Recovered orphaned session on cryohub startup"),
                        &fallback,
                        now,
                    )
                })
                .await;

            match res {
                Ok(crash) => {
                    report.recovered_sessions += 1;
                    for msg in &crash.fallback_messages {
                        self.events.emit(HubEvent::MessageAdded {
                            chamber_id: session.chamber_id.clone(),
                            message_id: msg.id.clone(),
                            direction: MessageDirection::Out,
                        });
                    }
                    if !crash.retry_todos.is_empty() {
                        self.events.emit(HubEvent::TodosChanged {
                            chamber_id: session.chamber_id.clone(),
                        });
                    }
                    self.events.emit(HubEvent::SessionChanged {
                        chamber_id: session.chamber_id.clone(),
                        session_id: session.id,
                        session_num: session.session_num,
                        status: SessionStatus::Crashed,
                    });
                }
                Err(err) => {
                    eprintln!(
                        "Supervisor: failed recovering orphaned session {} (chamber {}): {err}",
                        session.id, session.chamber_id
                    );
                }
            }
        }

        // Reconcile orphaned active outbound calls and enqueue missed-call notices.
        let (orphaned_calls, expired_calls, inserted_notices) = self
            .db
            .run_blocking(move |db| {
                let orphaned = db.reconcile_orphaned_active_calls(now)?;
                let expired = db.expire_stale_call_requests(now)?;
                let unnotified = db.list_unnotified_unanswered_calls(None)?;
                let mut notices = Vec::new();
                for call in unnotified {
                    let body = unanswered_call_notice_body(&call);
                    if let Some(msg) =
                        db.notify_unanswered_call_in_inbox(&call.chamber_id, &call.id, &body, now)?
                    {
                        notices.push((call.chamber_id, msg.id));
                    }
                }
                Ok((orphaned, expired, notices))
            })
            .await
            .map_err(anyhow::Error::new)?;

        report.recovered_calls = orphaned_calls.len();
        for call in orphaned_calls.into_iter().chain(expired_calls) {
            self.events.emit(HubEvent::CallRequestChanged {
                chamber_id: call.chamber_id,
                call_id: call.id,
                status: call.status,
            });
        }
        for (cid, mid) in inserted_notices {
            self.events.emit(HubEvent::MessageAdded {
                chamber_id: cid,
                message_id: mid,
                direction: MessageDirection::In,
            });
        }

        // Resume all chambers marked `running`.
        let running_chambers = self
            .db
            .run_blocking(|db| db.list_chambers_by_status(ChamberStatus::Running))
            .await
            .map_err(anyhow::Error::new)?;
        for chamber in running_chambers {
            let lock = self.chamber_lifecycle_lock(&chamber.id);
            let _guard = lock.lock().await;
            if self.shutting_down.load(Ordering::Acquire) {
                break;
            }
            if self.spawn_chamber_task(chamber.id, false).await {
                report.resumed_chambers += 1;
            }
        }

        Ok(report)
    }

    /// Create a new managed chamber directory under `<cryo_home>/chambers/<slug>/`,
    /// write optional `AGENTS.md`, persist its SQLite record, and optionally start it.
    pub async fn create_chamber(
        self: &Arc<Self>,
        input: CreateChamberInput,
    ) -> Result<ChamberRecord> {
        self.create_chamber_with_staged_repo(input, None).await
    }

    /// Like [`Self::create_chamber`], additionally moving an already-cloned
    /// staging repository directory into `<chamber>/repo` and attaching it to
    /// `project_dirs` BEFORE inserting the chamber row into SQLite so failed or
    /// concurrent clones never publish a half-built chamber or delete a
    /// same-slug replacement.
    pub async fn create_chamber_with_staged_repo(
        self: &Arc<Self>,
        input: CreateChamberInput,
        staged_repo_dir: Option<PathBuf>,
    ) -> Result<ChamberRecord> {
        self.ensure_not_shutting_down()?;
        validate_slug(&input.slug).map_err(anyhow::Error::new)?;
        let resolved = match input.agent_cmd.as_deref() {
            Some(raw) => self.config.worker_agents.resolve_input_spec(raw)?,
            None => {
                let default_spec = self
                    .config
                    .worker_agents
                    .effective_default_agent(DEFAULT_AGENT, false);
                self.config
                    .worker_agents
                    .resolve_persisted_spec(&default_spec)?
            }
        };
        let agent_cmd = resolved.canonical_spec.clone();

        // Preflight runner executable BEFORE creating any directories (P2-15).
        let path_env = std::env::var_os("PATH");
        crate::hub::agents::validate_resolved_executable(
            &resolved,
            None,
            self.effective_extra_bin_dir(),
            path_env.as_deref(),
        )?;

        for dir in &input.project_dirs {
            if !dir.is_absolute() {
                bail!(
                    "attached project directory must be an absolute path: {}",
                    dir.display()
                );
            }
        }

        let chambers_root = self.chambers_root.clone();
        let slug = input.slug.clone();
        let instructions = input.instructions.clone();

        // Exclusive `fs::create_dir` on the leaf so concurrent creates for the
        // same slug can NEVER share or delete each other's workspace (P1-5).
        let (chamber_dir, attached_repo) =
            tokio::task::spawn_blocking(move || -> Result<(PathBuf, Option<PathBuf>)> {
                fs::create_dir_all(&chambers_root).with_context(|| {
                    format!("failed to create chambers root {}", chambers_root.display())
                })?;
                let dir = chambers_root.join(&slug);
                match fs::create_dir(&dir) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                        bail!("chamber directory already exists: {}", dir.display());
                    }
                    Err(e) => {
                        return Err(e).with_context(|| {
                            format!("failed to create chamber directory {}", dir.display())
                        });
                    }
                }
                let setup_res = (|| -> Result<Option<PathBuf>> {
                    fs::create_dir_all(v2_attachments_path(&dir)).with_context(|| {
                        format!(
                            "failed to create attachments directory under {}",
                            dir.display()
                        )
                    })?;
                    if let Some(ref text) = instructions {
                        let instructions_path = dir.join("AGENTS.md");
                        fs::write(&instructions_path, text).with_context(|| {
                            format!("failed to write {}", instructions_path.display())
                        })?;
                    }
                    if let Some(staged) = staged_repo_dir {
                        let repo_dest = dir.join("repo");
                        fs::rename(&staged, &repo_dest).with_context(|| {
                            format!(
                                "failed moving cloned repo {} to {}",
                                staged.display(),
                                repo_dest.display()
                            )
                        })?;
                        return Ok(Some(repo_dest));
                    }
                    Ok(None)
                })();
                match setup_res {
                    Ok(repo) => Ok((dir, repo)),
                    Err(err) => {
                        let _ = fs::remove_dir_all(&dir);
                        Err(err)
                    }
                }
            })
            .await
            .context("create_chamber FS task panicked")??;

        let mut project_dirs = input.project_dirs;
        if let Some(repo) = attached_repo {
            if !project_dirs.contains(&repo) {
                project_dirs.push(repo);
            }
        }

        let mut spec = NewChamber::new(&input.slug, chamber_dir.clone());
        spec.name = input.name.unwrap_or_else(|| input.slug.clone());
        spec.agent_cmd = agent_cmd;
        spec.max_session_duration = input
            .max_session_duration
            .unwrap_or(DEFAULT_MAX_SESSION_DURATION_SECS);
        spec.project_dirs = project_dirs;
        spec.watch_dirs = input.watch_dirs;
        spec.provider = input.provider;
        spec.status = ChamberStatus::Stopped;

        let created = match self
            .db
            .run_blocking(move |db| db.create_chamber(&spec))
            .await
        {
            Ok(c) => c,
            Err(err) => {
                // Safe rollback: WE exclusively created `chamber_dir` above.
                let dir_to_clean = chamber_dir;
                let _ =
                    tokio::task::spawn_blocking(move || fs::remove_dir_all(&dir_to_clean)).await;
                return Err(anyhow::Error::new(err));
            }
        };

        self.events.emit(HubEvent::ChamberIndexChanged);

        if input.start {
            return self.start_chamber(&created.id).await;
        }
        Ok(created)
    }

    /// Resolve a chamber by id, slug, or migrated legacy_id.
    pub async fn resolve_chamber(&self, reference: &str) -> Result<ChamberRecord> {
        let r = reference.to_string();
        self.db
            .run_blocking(move |db| db.resolve_chamber(&r))
            .await
            .map_err(anyhow::Error::new)?
            .ok_or_else(|| anyhow::anyhow!("chamber '{reference}' not found"))
    }

    /// Start a stopped chamber (serialized per chamber, preflights runner,
    /// waits for external watcher registration before returning).
    pub async fn start_chamber(self: &Arc<Self>, reference: &str) -> Result<ChamberRecord> {
        self.ensure_not_shutting_down()?;
        let initial = self.resolve_chamber(reference).await?;
        let lock = self.chamber_lifecycle_lock(&initial.id);
        let _guard = lock.lock().await;
        self.ensure_not_shutting_down()?;

        let chamber = self.resolve_chamber(&initial.id).await?;
        self.validate_persisted_worker_agent_in_dir(&chamber.dir_path, &chamber.agent_cmd)?;

        let cid = chamber.id.clone();
        let updated = self
            .db
            .run_blocking(move |db| db.set_chamber_status(&cid, ChamberStatus::Running))
            .await
            .map_err(anyhow::Error::new)?;

        let spawned = self.spawn_chamber_task(updated.id.clone(), false).await;
        if spawned {
            self.events.emit(HubEvent::ChamberStatusChanged {
                chamber_id: updated.id.clone(),
                status: ChamberStatus::Running,
                agent_running: false,
            });
            self.events.emit(HubEvent::ChamberIndexChanged);
        }
        Ok(updated)
    }

    /// Stop a running chamber cleanly (serialized per chamber), waiting for any
    /// active worker process group to terminate and finalize its session in SQLite.
    pub async fn stop_chamber(self: &Arc<Self>, reference: &str) -> Result<ChamberRecord> {
        let initial = self.resolve_chamber(reference).await?;
        let lock = self.chamber_lifecycle_lock(&initial.id);
        let _guard = lock.lock().await;

        self.stop_chamber_task_locked(&initial.id).await;

        let cid = initial.id.clone();
        let updated = self
            .db
            .run_blocking(move |db| db.set_chamber_status(&cid, ChamberStatus::Stopped))
            .await
            .map_err(anyhow::Error::new)?;
        self.events.emit(HubEvent::ChamberStatusChanged {
            chamber_id: updated.id.clone(),
            status: ChamberStatus::Stopped,
            agent_running: false,
        });
        self.events.emit(HubEvent::ChamberIndexChanged);
        Ok(updated)
    }

    /// Stop and restart a chamber (serialized per chamber), preflighting the
    /// runner executable and triggering an immediate session wake.
    pub async fn restart_chamber(self: &Arc<Self>, reference: &str) -> Result<ChamberRecord> {
        self.ensure_not_shutting_down()?;
        let initial = self.resolve_chamber(reference).await?;
        let lock = self.chamber_lifecycle_lock(&initial.id);
        let _guard = lock.lock().await;
        self.ensure_not_shutting_down()?;

        let chamber = self.resolve_chamber(&initial.id).await?;
        self.validate_persisted_worker_agent_in_dir(&chamber.dir_path, &chamber.agent_cmd)?;

        self.stop_chamber_task_locked(&chamber.id).await;

        let cid = chamber.id.clone();
        let updated = self
            .db
            .run_blocking(move |db| db.set_chamber_status(&cid, ChamberStatus::Running))
            .await
            .map_err(anyhow::Error::new)?;
        let _ = self.spawn_chamber_task(updated.id.clone(), true).await;
        self.events.emit(HubEvent::ChamberStatusChanged {
            chamber_id: updated.id.clone(),
            status: ChamberStatus::Running,
            agent_running: false,
        });
        self.events.emit(HubEvent::ChamberIndexChanged);
        Ok(updated)
    }

    /// Reset a stopped chamber's runtime history in SQLite (bumping generation)
    /// and clear its raw `agent.log`, preserving config, `AGENTS.md`, and repos.
    pub async fn reset_chamber(&self, reference: &str) -> Result<ChamberRecord> {
        let initial = self.resolve_chamber(reference).await?;
        let lock = self.chamber_lifecycle_lock(&initial.id);
        let _guard = lock.lock().await;

        if self.is_task_running(&initial.id).await {
            bail!("Stop the chamber before resetting it");
        }
        let cid = initial.id.clone();
        let updated = self
            .db
            .run_blocking(move |db| db.reset_chamber_state(&cid))
            .await
            .map_err(anyhow::Error::new)?;

        let log_path = updated.dir_path.join("agent.log");
        let _ = tokio::task::spawn_blocking(move || {
            if log_path.exists() {
                let _ = fs::remove_file(&log_path);
            }
        })
        .await;

        self.events.emit(HubEvent::ChamberIndexChanged);
        self.events.emit(HubEvent::TodosChanged {
            chamber_id: updated.id.clone(),
        });
        Ok(updated)
    }

    /// Delete a stopped/archived chamber from SQLite and remove its managed
    /// workspace directory (strictly only when inside `chambers_root`).
    pub async fn delete_chamber(&self, reference: &str) -> Result<ChamberRecord> {
        let initial = self.resolve_chamber(reference).await?;
        let lock = self.chamber_lifecycle_lock(&initial.id);
        let _guard = lock.lock().await;

        if self.is_task_running(&initial.id).await {
            bail!("Stop the chamber before deleting it");
        }
        let cid = initial.id.clone();
        let deleted = self
            .db
            .run_blocking(move |db| db.delete_chamber(&cid))
            .await
            .map_err(anyhow::Error::new)?;

        let chambers_root = self.chambers_root.clone();
        let target_dir = deleted.dir_path.clone();
        let _ = tokio::task::spawn_blocking(move || {
            if let (Ok(canon_root), Ok(canon_dir)) =
                (chambers_root.canonicalize(), target_dir.canonicalize())
            {
                if canon_dir.starts_with(&canon_root) && canon_dir != canon_root {
                    let _ = fs::remove_dir_all(&canon_dir);
                }
            }
        })
        .await;

        self.events.emit(HubEvent::ChamberIndexChanged);
        Ok(deleted)
    }

    /// Insert an inbound message from a human/operator and wake the chamber
    /// immediately (waking either an idle timer or a lingering reply window).
    pub async fn send_inbound_message(
        &self,
        reference: &str,
        from_name: &str,
        body: &str,
        thread_id: Option<String>,
    ) -> Result<MessageRecord> {
        if body.trim().is_empty() {
            bail!("message body cannot be empty");
        }
        let chamber = self.resolve_chamber(reference).await?;
        let cid = chamber.id.clone();
        let from = from_name.to_string();
        let body = body.to_string();
        let saved = self
            .db
            .run_blocking(move |db| {
                let mut msg = NewMessage::inbound(&cid, from, body);
                msg.thread_id = thread_id;
                db.insert_message(&msg)
            })
            .await
            .map_err(anyhow::Error::new)?;
        self.events.emit(HubEvent::MessageAdded {
            chamber_id: chamber.id.clone(),
            message_id: saved.id.clone(),
            direction: MessageDirection::In,
        });
        self.wake_chamber(&chamber.id).await;
        Ok(saved)
    }

    /// Wake a running chamber's `ChamberRuntime` immediately.
    pub async fn wake_chamber(&self, chamber_id: &str) {
        let tasks = self.tasks.lock().await;
        if let Some(handle) = tasks.get(chamber_id) {
            handle.wake_notify.notify_one();
        }
    }

    /// List all chamber attention summaries in one indexed SQLite query.
    pub async fn list_summaries(&self) -> Result<Vec<ChamberSummary>> {
        self.db
            .run_blocking(|db| db.list_chamber_summaries())
            .await
            .map_err(anyhow::Error::new)
    }

    /// Fetch the attention summary for one resolved chamber.
    pub async fn chamber_summary(&self, reference: &str) -> Result<ChamberSummary> {
        let chamber = self.resolve_chamber(reference).await?;
        let summaries = self.list_summaries().await?;
        summaries
            .into_iter()
            .find(|s| s.chamber.id == chamber.id)
            .ok_or_else(|| anyhow::anyhow!("chamber '{}' disappeared", chamber.id))
    }

    /// List messages for a chamber; when `mark_read` is true, atomically marks
    /// ONLY the returned unread outbound messages as read in one transaction (P2-12).
    pub async fn receive_messages(
        &self,
        reference: &str,
        limit: Option<usize>,
        mark_read: bool,
    ) -> Result<Vec<MessageRecord>> {
        let chamber = self.resolve_chamber(reference).await?;
        let cid = chamber.id;
        self.db
            .run_blocking(move |db| {
                if mark_read {
                    db.list_messages_and_mark_read(&cid, limit)
                } else {
                    db.list_messages(&cid, limit)
                }
            })
            .await
            .map_err(anyhow::Error::new)
    }

    /// Read the bounded tail of `<chamber>/agent.log` safely from EOF without
    /// following symlinks (P3-1).
    pub async fn read_agent_log(
        &self,
        reference: &str,
        tail_lines: Option<usize>,
    ) -> Result<String> {
        let chamber = self.resolve_chamber(reference).await?;
        let path = chamber.dir_path.join("agent.log");
        tokio::task::spawn_blocking(move || read_log_tail_sync(&path, tail_lines))
            .await
            .context("read_agent_log task panicked")?
    }

    /// Export a chamber's full conversation and metadata as `"md"` or `"json"`.
    pub async fn export_chamber(&self, reference: &str, format: &str) -> Result<String> {
        let chamber = self.resolve_chamber(reference).await?;
        let fmt = format.trim().to_ascii_lowercase();
        let cid = chamber.id.clone();
        match fmt.as_str() {
            "" | "md" | "markdown" => {
                let messages = self
                    .db
                    .run_blocking(move |db| db.list_messages(&cid, None))
                    .await
                    .map_err(anyhow::Error::new)?;
                Ok(export_messages_markdown(&chamber, &messages))
            }
            "json" => {
                let (messages, todos) = self
                    .db
                    .run_blocking(move |db| {
                        let m = db.list_messages(&cid, None)?;
                        let t = db.list_todos(&cid)?;
                        Ok((m, t))
                    })
                    .await
                    .map_err(anyhow::Error::new)?;
                let payload = serde_json::json!({
                    "chamber": crate::db::chambers::ChamberSummaryInfo::from(chamber),
                    "messages": messages,
                    "todos": todos,
                });
                Ok(serde_json::to_string_pretty(&payload)?)
            }
            other => bail!("unsupported export format '{other}' (expected 'md' or 'json')"),
        }
    }

    /// Gracefully stop every active chamber task and reject any new starts (P2-2).
    pub async fn shutdown_all(&self) {
        self.shutting_down.store(true, Ordering::Release);

        // Drain repeatedly until no tasks remain (covers any in-flight start
        // that checked `shutting_down` right before it flipped).
        loop {
            let handles: Vec<(String, ChamberHandle)> = {
                let mut tasks = self.tasks.lock().await;
                if tasks.is_empty() {
                    break;
                }
                tasks.drain().collect()
            };
            for (_, handle) in &handles {
                let _ = handle.shutdown_tx.send(true);
                handle.wake_notify.notify_one();
            }
            for (cid, handle) in handles {
                if let Err(err) = handle.join.await {
                    eprintln!("Supervisor: task for chamber '{cid}' terminated abnormally: {err}");
                }
            }
        }
    }

    async fn is_task_running(&self, chamber_id: &str) -> bool {
        let mut tasks = self.tasks.lock().await;
        if let Some(handle) = tasks.get(chamber_id) {
            if handle.join.is_finished() {
                tasks.remove(chamber_id);
                return false;
            }
            return true;
        }
        false
    }

    /// Must be called while holding `chamber_lifecycle_lock(chamber_id)`.
    async fn stop_chamber_task_locked(&self, chamber_id: &str) {
        let handle = {
            let mut tasks = self.tasks.lock().await;
            tasks.remove(chamber_id)
        };
        if let Some(handle) = handle {
            let _ = handle.shutdown_tx.send(true);
            handle.wake_notify.notify_one();
            let _ = handle.join.await;
        }
    }

    /// Spawn a panic-isolated chamber runtime task if one is not already active,
    /// awaiting its watcher-ready handshake before returning (P2-16).
    /// Must be called while holding `chamber_lifecycle_lock(chamber_id)`.
    async fn spawn_chamber_task(self: &Arc<Self>, chamber_id: String, kick_on_start: bool) -> bool {
        if self.shutting_down.load(Ordering::Acquire) {
            return false;
        }
        {
            let mut tasks = self.tasks.lock().await;
            if let Some(existing) = tasks.get(&chamber_id) {
                if !existing.join.is_finished() {
                    if kick_on_start {
                        existing.wake_notify.notify_one();
                    }
                    return false;
                }
                tasks.remove(&chamber_id);
            }
        }

        let wake_notify = Arc::new(Notify::new());
        let (shutdown_tx, shutdown_rx) = tokio_watch::channel(false);
        let (ready_tx, ready_rx) = oneshot::channel();

        let runtime = ChamberRuntime {
            chamber_id: chamber_id.clone(),
            db: Arc::clone(&self.db),
            hub_sock_path: self.hub_sock_path.clone(),
            events: self.events.clone(),
            session_tokens: self.session_tokens.clone(),
            config: self.config.clone(),
            wake_notify: Arc::clone(&wake_notify),
            shutdown_rx,
            kick_on_start,
            ready_tx: Some(ready_tx),
        };

        let sup_db = Arc::clone(&self.db);
        let sup_events = self.events.clone();
        let cid = chamber_id.clone();
        let join = tokio::spawn(async move {
            let inner = tokio::spawn(runtime.run());
            if let Err(join_err) = inner.await {
                if join_err.is_panic() {
                    eprintln!("Supervisor: chamber '{cid}' task panicked: {join_err}");
                    let cid_clone = cid.clone();
                    let _ = sup_db
                        .run_blocking(move |db| {
                            if let Some(latest) = db.latest_session(&cid_clone)? {
                                if matches!(
                                    latest.status,
                                    SessionStatus::Running | SessionStatus::Lingering
                                ) {
                                    let fb = crash_fallback_text(
                                        latest.session_num,
                                        "internal supervisor error interrupted session",
                                    );
                                    clear_session_process_identity(db, latest.id);
                                    let _ = db.finish_session_crash(
                                        latest.id,
                                        SessionStatus::Crashed,
                                        None,
                                        Some("Chamber runtime task panicked"),
                                        &fb,
                                        local_now(),
                                    );
                                }
                            }
                            let _ = db.set_chamber_status(&cid_clone, ChamberStatus::Stopped);
                            Ok(())
                        })
                        .await;
                    sup_events.emit(HubEvent::ChamberStatusChanged {
                        chamber_id: cid,
                        status: ChamberStatus::Stopped,
                        agent_running: false,
                    });
                }
            }
        });

        {
            let mut tasks = self.tasks.lock().await;
            tasks.insert(
                chamber_id,
                ChamberHandle {
                    wake_notify,
                    shutdown_tx,
                    join,
                },
            );
        }

        // Wait for external watcher installation before returning so newly
        // created files immediately after `start_chamber()` are never missed.
        let _ = ready_rx.await;
        true
    }
}

fn read_log_tail_sync(path: &Path, tail_lines: Option<usize>) -> Result<String> {
    #[cfg(unix)]
    let mut file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(String::new()),
        Err(e) => return Err(e).with_context(|| format!("failed reading {}", path.display())),
    };
    #[cfg(not(unix))]
    let mut file = match OpenOptions::new().read(true).open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(String::new()),
        Err(e) => return Err(e).with_context(|| format!("failed reading {}", path.display())),
    };

    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        bail!("agent.log is not a regular file");
    }

    let file_len = meta.len();
    let truncated_from_front = file_len > MAX_LOG_READ_BYTES;
    if truncated_from_front {
        file.seek(SeekFrom::End(-(MAX_LOG_READ_BYTES as i64)))?;
    }

    let mut buf = Vec::new();
    file.take(MAX_LOG_READ_BYTES).read_to_end(&mut buf)?;
    let mut text = String::from_utf8_lossy(&buf).into_owned();
    if truncated_from_front {
        if let Some(idx) = text.find('\n') {
            text.drain(..=idx);
        }
    }

    if let Some(n) = tail_lines {
        let lines: Vec<&str> = text.lines().collect();
        let start = lines.len().saturating_sub(n);
        return Ok(lines[start..].join("\n"));
    }
    Ok(text)
}
