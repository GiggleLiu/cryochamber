//! Single Hub Unix domain socket (`<CRYO_HOME>/hub.sock`, mode `0600`).
//!
//! Serves two authenticated protocols over one NDJSON stream socket:
//! 1. **Agent protocol (`HubIpcEnvelope::Agent`)**: authenticated by a
//!    per-session 256-bit `CRYO_SESSION_TOKEN` injected into each spawned worker.
//!    Routes `cryo-agent` calls (`send`, `receive`, `dialog`, `todo`, `call`,
//!    `hibernate`, `ping`, `hello`) directly to the live session's channel,
//!    watches peer EOF so parked `hibernate --linger` disconnects release cleanly,
//!    and reports actual socket write delivery back to the session loop.
//! 2. **Operator protocol (`HubIpcEnvelope::Operator`)**: authenticated via
//!    kernel peer UID (`SO_PEERCRED` / `getpeereid` == `geteuid()`). Powers
//!    `cryohub ch ...` chamber lifecycle and messaging operations.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::UnixStream as StdUnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader as TokioBufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{oneshot, watch, Notify};
use tokio::task::JoinHandle;

use crate::socket::{Request, Response, DEFAULT_CLIENT_IO_TIMEOUT};
use crate::supervisor::{CreateChamberInput, SessionIpcCall, Supervisor};

/// Maximum incoming request line accepted over `hub.sock` (1 MiB).
const MAX_IPC_REQUEST_BYTES: u64 = 1024 * 1024;
/// Maximum serialized response line enforced identically on server and client (16 MiB).
pub const MAX_IPC_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
/// Server-side timeout for reading a request line or writing a response line.
const SERVER_IO_TIMEOUT: Duration = Duration::from_secs(5);
/// Client-side read timeout for operator commands (covers graceful 2s PGID stop waits).
const OPERATOR_CLIENT_READ_TIMEOUT: Duration = Duration::from_secs(30);
/// Client-side read timeout for `ChamberCreate` with `--git` (120s clone + 15s headroom).
const OPERATOR_GIT_CLONE_READ_TIMEOUT: Duration = Duration::from_secs(135);
/// Bounded drain grace window for active IPC handlers during hub shutdown.
const SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

/// Resolve the default v2 hub Unix socket path (`<CRYO_HOME>/hub.sock`).
pub fn default_hub_sock_path() -> Result<PathBuf> {
    Ok(crate::db::default_cryo_home()?.join("hub.sock"))
}

/// Top-level NDJSON request envelope sent over `hub.sock`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HubIpcEnvelope {
    /// Authenticated worker request from `cryo-agent`.
    Agent {
        session_token: String,
        request: Request,
    },
    /// Same-UID local operator request (used by `cryohub ch ...`).
    Operator { command: OperatorCommand },
}

/// Operator commands served over `hub.sock` for same-UID local CLI clients.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum OperatorCommand {
    Ping,
    ChamberCreate {
        slug: String,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        agent_cmd: Option<String>,
        #[serde(default)]
        max_session_duration: Option<u64>,
        #[serde(default)]
        project_dirs: Vec<PathBuf>,
        #[serde(default)]
        watch_dirs: Vec<PathBuf>,
        #[serde(default)]
        git_url: Option<String>,
        #[serde(default)]
        instructions: Option<String>,
        #[serde(default)]
        start: bool,
    },
    ResolveChamberForCwd {
        cwd: PathBuf,
    },
    ChamberList,
    ChamberStatus {
        reference: String,
    },
    ChamberStart {
        reference: String,
    },
    ChamberStop {
        reference: String,
    },
    ChamberRestart {
        reference: String,
    },
    ChamberReset {
        reference: String,
    },
    ChamberDelete {
        reference: String,
    },
    ChamberSend {
        reference: String,
        from: String,
        body: String,
        #[serde(default)]
        thread_id: Option<String>,
    },
    ChamberReceive {
        reference: String,
        #[serde(default)]
        limit: Option<usize>,
        #[serde(default)]
        mark_read: bool,
    },
    ChamberLog {
        reference: String,
        #[serde(default)]
        tail_lines: Option<usize>,
    },
    ChamberExport {
        reference: String,
        #[serde(default)]
        format: String,
    },
}

/// Response returned for [`HubIpcEnvelope::Operator`] requests.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OperatorResponse {
    pub ok: bool,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

impl OperatorResponse {
    fn ok(message: impl Into<String>, data: Option<serde_json::Value>) -> Self {
        Self {
            ok: true,
            message: message.into(),
            data,
        }
    }

    fn err(message: impl Into<String>) -> Self {
        Self {
            ok: false,
            message: message.into(),
            data: None,
        }
    }
}

struct ActiveHandlers {
    count: AtomicUsize,
    drained: Notify,
}

impl ActiveHandlers {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            count: AtomicUsize::new(0),
            drained: Notify::new(),
        })
    }

    fn enter(self: &Arc<Self>) -> ActiveHandlerGuard {
        self.count.fetch_add(1, Ordering::AcqRel);
        ActiveHandlerGuard {
            inner: Arc::clone(self),
        }
    }

    async fn wait_zero(&self) {
        loop {
            if self.count.load(Ordering::Acquire) == 0 {
                return;
            }
            let notified = self.drained.notified();
            if self.count.load(Ordering::Acquire) == 0 {
                return;
            }
            notified.await;
        }
    }
}

struct ActiveHandlerGuard {
    inner: Arc<ActiveHandlers>,
}

impl Drop for ActiveHandlerGuard {
    fn drop(&mut self) {
        if self.inner.count.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.inner.drained.notify_waiters();
        }
    }
}

/// Running async Unix socket server bound to `hub.sock`.
pub struct HubIpcServer {
    path: PathBuf,
    /// `(dev, ino)` of the exact socket we bound so cleanup never unlinks a
    /// socket owned by another instance (P2-3).
    bound_id: (u64, u64),
    /// Gates `Operator` commands until hub startup recovery completes while
    /// allowing `Agent` RPCs from resumed workers immediately.
    operator_ready: Arc<AtomicBool>,
    shutdown_tx: watch::Sender<bool>,
    active_handlers: Arc<ActiveHandlers>,
    join: Option<JoinHandle<()>>,
}

impl HubIpcServer {
    /// Bind `path` safely (mode `0600`, symlink-safe) and start accepting
    /// both agent and operator connections immediately.
    pub fn start(path: PathBuf, supervisor: Arc<Supervisor>) -> Result<Self> {
        Self::start_with_readiness(path, supervisor, true)
    }

    /// Bind `path` safely before startup recovery so resumed worker agents can
    /// reach `hub.sock` immediately, while holding local `Operator` commands
    /// until [`Self::mark_ready`] is called after recovery finishes.
    pub fn start_unready(path: PathBuf, supervisor: Arc<Supervisor>) -> Result<Self> {
        Self::start_with_readiness(path, supervisor, false)
    }

    /// Open the operator gate once startup recovery has completed.
    pub fn mark_ready(&self) {
        self.operator_ready.store(true, Ordering::Release);
    }

    fn start_with_readiness(
        path: PathBuf,
        supervisor: Arc<Supervisor>,
        initially_ready: bool,
    ) -> Result<Self> {
        prepare_socket_path(&path)?;
        let listener = UnixListener::bind(&path)
            .with_context(|| format!("failed to bind hub IPC socket at {}", path.display()))?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
            .with_context(|| format!("failed to enforce 0600 permissions on {}", path.display()))?;
        let meta = fs::symlink_metadata(&path)
            .with_context(|| format!("failed inspecting bound socket {}", path.display()))?;
        let bound_id = (meta.dev(), meta.ino());

        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let active_handlers = ActiveHandlers::new();
        let operator_ready = Arc::new(AtomicBool::new(initially_ready));
        let serve_path = path.clone();
        let handlers_for_loop = Arc::clone(&active_handlers);
        let ready_for_loop = Arc::clone(&operator_ready);

        let join = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = shutdown_rx.changed() => {
                        if *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    accepted = listener.accept() => {
                        match accepted {
                            Ok((stream, _)) => {
                                let sup = Arc::clone(&supervisor);
                                let guard = handlers_for_loop.enter();
                                let ready = Arc::clone(&ready_for_loop);
                                tokio::spawn(async move {
                                    let _guard = guard;
                                    handle_connection(stream, sup, ready).await;
                                });
                            }
                            Err(err) => {
                                eprintln!(
                                    "HubIpc[{}]: accept error: {err}",
                                    serve_path.display()
                                );
                                tokio::time::sleep(Duration::from_millis(50)).await;
                            }
                        }
                    }
                }
            }
        });

        Ok(Self {
            path,
            bound_id,
            operator_ready,
            shutdown_tx,
            active_handlers,
            join: Some(join),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Stop accepting new connections, drain active IPC handlers (bounded),
    /// and remove `hub.sock` if we still own it (P2-2, P2-3).
    pub async fn shutdown(mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(join) = self.join.take() {
            let _ = join.await;
        }
        let _ =
            tokio::time::timeout(SHUTDOWN_DRAIN_TIMEOUT, self.active_handlers.wait_zero()).await;
        cleanup_socket_path(&self.path, self.bound_id);
    }
}

impl Drop for HubIpcServer {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(join) = self.join.take() {
            join.abort();
        }
        cleanup_socket_path(&self.path, self.bound_id);
    }
}

fn prepare_socket_path(path: &Path) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .context("hub socket path must have a parent directory")?;
    if !parent.exists() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create socket directory {}", parent.display()))?;
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
    }

    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                bail!(
                    "refusing to bind hub IPC socket over symlink {}",
                    path.display()
                );
            }
            if !meta.file_type().is_socket() {
                bail!(
                    "refusing to replace non-socket path {} with hub IPC socket",
                    path.display()
                );
            }
            fs::remove_file(path)
                .with_context(|| format!("failed removing stale socket {}", path.display()))?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(e)
                .with_context(|| format!("failed inspecting socket path {}", path.display()));
        }
    }
    Ok(())
}

fn cleanup_socket_path(path: &Path, expected_id: (u64, u64)) {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_socket() && (meta.dev(), meta.ino()) == expected_id {
            let _ = fs::remove_file(path);
        }
    }
}

fn verify_same_uid(stream: &UnixStream) -> Result<()> {
    let cred = stream
        .peer_cred()
        .context("failed to read Unix socket peer credentials")?;
    let expected_uid = unsafe { libc::geteuid() };
    if cred.uid() != expected_uid {
        bail!(
            "unauthorized peer UID {} (expected {})",
            cred.uid(),
            expected_uid
        );
    }
    Ok(())
}

async fn handle_connection(
    stream: UnixStream,
    supervisor: Arc<Supervisor>,
    operator_ready: Arc<AtomicBool>,
) {
    let peer_same_uid = verify_same_uid(&stream).is_ok();
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = TokioBufReader::new(read_half);

    let line = match read_bounded_line(&mut reader, MAX_IPC_REQUEST_BYTES, SERVER_IO_TIMEOUT).await
    {
        Ok(Some(l)) => l,
        Ok(None) | Err(_) => return,
    };

    let envelope: HubIpcEnvelope = match serde_json::from_str(line.trim()) {
        Ok(env) => env,
        Err(err) => {
            let _ = write_agent_response(
                &mut write_half,
                &Response {
                    ok: false,
                    message: format!("Malformed IPC request: {err}"),
                },
            )
            .await;
            return;
        }
    };

    match envelope {
        HubIpcEnvelope::Agent {
            session_token,
            request,
        } => {
            let Some(entry) = supervisor.session_tokens().lookup(&session_token) else {
                let _ = write_agent_response(
                    &mut write_half,
                    &Response {
                        ok: false,
                        message: "Invalid or expired session token. This command is only valid \
                                  inside an active cryochamber session."
                            .into(),
                    },
                )
                .await;
                return;
            };

            let (reply_tx, reply_rx) = oneshot::channel();
            if entry
                .cmd_tx
                .send(SessionIpcCall { request, reply_tx })
                .await
                .is_err()
            {
                let _ = write_agent_response(
                    &mut write_half,
                    &Response {
                        ok: false,
                        message: "Session has ended.".into(),
                    },
                )
                .await;
                return;
            }

            // Await session response while concurrently watching for client EOF
            // (so a parked `hibernate --linger` killed by a runner timeout
            // immediately drops `reply_rx` and wakes `reply_tx.closed()`).
            let reply = tokio::select! {
                res = reply_rx => match res {
                    Ok(r) => r,
                    Err(_) => crate::supervisor::SessionIpcReply::immediate(Response {
                        ok: false,
                        message: "Session ended before completing request.".into(),
                    }),
                },
                _ = wait_for_peer_eof(&mut reader) => {
                    return;
                }
            };

            let delivered = write_agent_response(&mut write_half, &reply.response)
                .await
                .is_ok();
            if let Some(ack_tx) = reply.delivered_tx {
                let _ = ack_tx.send(delivered);
            }
        }
        HubIpcEnvelope::Operator { command } => {
            if !peer_same_uid {
                let _ = write_operator_response(
                    &mut write_half,
                    &OperatorResponse::err(
                        "Unauthorized: local Unix socket peer UID does not match cryohub owner.",
                    ),
                )
                .await;
                return;
            }
            if !operator_ready.load(Ordering::Acquire) {
                let _ = write_operator_response(
                    &mut write_half,
                    &OperatorResponse::err("cryohub is starting up — retry in a moment"),
                )
                .await;
                return;
            }
            let response = dispatch_operator_command(&supervisor, command).await;
            let _ = write_operator_response(&mut write_half, &response).await;
        }
    }
}

async fn read_bounded_line<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: u64,
    timeout: Duration,
) -> Result<Option<String>> {
    let mut raw = Vec::new();
    let read_res = tokio::time::timeout(timeout, async {
        let mut limited = reader.take(max_bytes + 1);
        limited.read_until(b'\n', &mut raw).await
    })
    .await;

    let n = match read_res {
        Ok(Ok(n)) => n,
        Ok(Err(e)) => return Err(e.into()),
        Err(_) => bail!("IPC read timed out"),
    };
    if n == 0 {
        return Ok(None);
    }
    if raw.len() as u64 > max_bytes {
        bail!("IPC request exceeded {max_bytes} byte limit");
    }
    let text = String::from_utf8(raw).context("IPC request was not valid UTF-8")?;
    if text.trim().is_empty() {
        return Ok(None);
    }
    Ok(Some(text))
}

async fn wait_for_peer_eof<R: tokio::io::AsyncRead + Unpin>(reader: &mut R) {
    let mut buf = [0u8; 64];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(_) => continue,
        }
    }
}

/// Write an agent [`Response`] while enforcing [`MAX_IPC_RESPONSE_BYTES`] on
/// the server side so oversized payloads return an actionable structured error
/// instead of truncated JSON (P2-18).
async fn write_agent_response<W: tokio::io::AsyncWrite + Unpin>(
    writer: &mut W,
    response: &Response,
) -> Result<()> {
    let mut payload = serde_json::to_string(response)?;
    payload.push('\n');
    if payload.len() > MAX_IPC_RESPONSE_BYTES {
        let err_resp = Response {
            ok: false,
            message: format!(
                "Response exceeded {} MiB IPC size limit; narrow the query with `--last N` or `--since <iso>`.",
                MAX_IPC_RESPONSE_BYTES / (1024 * 1024)
            ),
        };
        payload = serde_json::to_string(&err_resp)?;
        payload.push('\n');
    }
    write_raw_line(writer, payload.as_bytes()).await
}

/// Write an [`OperatorResponse`] while enforcing [`MAX_IPC_RESPONSE_BYTES`] (P2-18).
async fn write_operator_response<W: tokio::io::AsyncWrite + Unpin>(
    writer: &mut W,
    response: &OperatorResponse,
) -> Result<()> {
    let mut payload = serde_json::to_string(response)?;
    payload.push('\n');
    if payload.len() > MAX_IPC_RESPONSE_BYTES {
        let err_resp = OperatorResponse::err(format!(
            "Response exceeded {} MiB IPC size limit; use a smaller limit or tail_lines.",
            MAX_IPC_RESPONSE_BYTES / (1024 * 1024)
        ));
        payload = serde_json::to_string(&err_resp)?;
        payload.push('\n');
    }
    write_raw_line(writer, payload.as_bytes()).await
}

async fn write_raw_line<W: tokio::io::AsyncWrite + Unpin>(
    writer: &mut W,
    bytes: &[u8],
) -> Result<()> {
    tokio::time::timeout(SERVER_IO_TIMEOUT, async {
        writer.write_all(bytes).await?;
        writer.flush().await
    })
    .await
    .context("IPC write timed out")??;
    Ok(())
}

async fn dispatch_operator_command(
    supervisor: &Arc<Supervisor>,
    command: OperatorCommand,
) -> OperatorResponse {
    match command {
        OperatorCommand::Ping => OperatorResponse::ok("pong", None),
        OperatorCommand::ChamberCreate {
            slug,
            name,
            agent_cmd,
            max_session_duration,
            project_dirs,
            watch_dirs,
            git_url,
            instructions,
            start,
        } => {
            if let Err(err) = crate::db::chambers::validate_slug(&slug) {
                return OperatorResponse::err(format!("{err}"));
            }
            let valid_git = match git_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(raw) => match crate::hub::routes::chambers::validate_git_url(raw) {
                    Ok(u) => Some(u),
                    Err(err) => return OperatorResponse::err(err),
                },
                None => None,
            };
            // Stage git clone in a hidden directory BEFORE creating or publishing
            // any chamber row so a failed clone or concurrent slug recreation can
            // never delete a replacement chamber.
            let staged_clone = match valid_git {
                Some(ref url) => {
                    match crate::hub::v2::stage_git_clone(supervisor.chambers_root(), &slug, url)
                        .await
                    {
                        Ok(guard) => Some(guard),
                        Err(err) => return OperatorResponse::err(err),
                    }
                }
                None => None,
            };
            let staged_path = staged_clone.as_ref().map(|g| g.path().to_path_buf());
            let input = CreateChamberInput {
                slug,
                name,
                agent_cmd,
                max_session_duration,
                project_dirs,
                watch_dirs,
                provider: None,
                instructions,
                start,
            };
            match supervisor
                .create_chamber_with_staged_repo(input, staged_path)
                .await
            {
                Ok(chamber) => {
                    let info = crate::db::chambers::ChamberSummaryInfo::from(chamber);
                    OperatorResponse::ok(
                        format!("Created chamber '{}'", info.slug),
                        serde_json::to_value(info).ok(),
                    )
                }
                Err(err) => OperatorResponse::err(format!("{err:#}")),
            }
        }
        OperatorCommand::ResolveChamberForCwd { cwd } => {
            match supervisor
                .db()
                .run_blocking(move |db| db.find_chamber_for_cwd(&cwd))
                .await
            {
                Ok(Some(chamber)) => {
                    let info = crate::db::chambers::ChamberSummaryInfo::from(chamber);
                    OperatorResponse::ok(info.slug.clone(), serde_json::to_value(info).ok())
                }
                Ok(None) => OperatorResponse::err("No chamber attached to current directory"),
                Err(err) => OperatorResponse::err(format!("{err}")),
            }
        }
        OperatorCommand::ChamberList => match supervisor.list_summaries().await {
            Ok(list) => OperatorResponse::ok(
                format!("{} chamber(s)", list.len()),
                serde_json::to_value(list).ok(),
            ),
            Err(err) => OperatorResponse::err(format!("{err:#}")),
        },
        OperatorCommand::ChamberStatus { reference } => {
            match supervisor.chamber_summary(&reference).await {
                Ok(summary) => OperatorResponse::ok(
                    format!(
                        "Chamber '{}' ({})",
                        summary.chamber.slug,
                        summary.chamber.status.as_str()
                    ),
                    serde_json::to_value(summary).ok(),
                ),
                Err(err) => OperatorResponse::err(format!("{err:#}")),
            }
        }
        OperatorCommand::ChamberStart { reference } => {
            match supervisor.start_chamber(&reference).await {
                Ok(chamber) => {
                    let info = crate::db::chambers::ChamberSummaryInfo::from(chamber);
                    OperatorResponse::ok(
                        format!("Started chamber '{}'", info.slug),
                        serde_json::to_value(info).ok(),
                    )
                }
                Err(err) => OperatorResponse::err(format!("{err:#}")),
            }
        }
        OperatorCommand::ChamberStop { reference } => {
            match supervisor.stop_chamber(&reference).await {
                Ok(chamber) => {
                    let info = crate::db::chambers::ChamberSummaryInfo::from(chamber);
                    OperatorResponse::ok(
                        format!("Stopped chamber '{}'", info.slug),
                        serde_json::to_value(info).ok(),
                    )
                }
                Err(err) => OperatorResponse::err(format!("{err:#}")),
            }
        }
        OperatorCommand::ChamberRestart { reference } => {
            match supervisor.restart_chamber(&reference).await {
                Ok(chamber) => {
                    let info = crate::db::chambers::ChamberSummaryInfo::from(chamber);
                    OperatorResponse::ok(
                        format!("Restarted chamber '{}'", info.slug),
                        serde_json::to_value(info).ok(),
                    )
                }
                Err(err) => OperatorResponse::err(format!("{err:#}")),
            }
        }
        OperatorCommand::ChamberReset { reference } => {
            match supervisor.reset_chamber(&reference).await {
                Ok(chamber) => {
                    let info = crate::db::chambers::ChamberSummaryInfo::from(chamber);
                    OperatorResponse::ok(
                        format!(
                            "Reset chamber '{}' (generation {})",
                            info.slug, info.generation
                        ),
                        serde_json::to_value(info).ok(),
                    )
                }
                Err(err) => OperatorResponse::err(format!("{err:#}")),
            }
        }
        OperatorCommand::ChamberDelete { reference } => {
            match supervisor.delete_chamber(&reference).await {
                Ok(chamber) => {
                    OperatorResponse::ok(format!("Deleted chamber '{}'", chamber.slug), None)
                }
                Err(err) => OperatorResponse::err(format!("{err:#}")),
            }
        }
        OperatorCommand::ChamberSend {
            reference,
            from,
            body,
            thread_id,
        } => match supervisor
            .send_inbound_message(&reference, &from, &body, thread_id)
            .await
        {
            Ok(msg) => OperatorResponse::ok("Message sent", serde_json::to_value(msg).ok()),
            Err(err) => OperatorResponse::err(format!("{err:#}")),
        },
        OperatorCommand::ChamberReceive {
            reference,
            limit,
            mark_read,
        } => match supervisor
            .receive_messages(&reference, limit, mark_read)
            .await
        {
            Ok(msgs) => OperatorResponse::ok(
                format!("{} message(s)", msgs.len()),
                serde_json::to_value(msgs).ok(),
            ),
            Err(err) => OperatorResponse::err(format!("{err:#}")),
        },
        OperatorCommand::ChamberLog {
            reference,
            tail_lines,
        } => match supervisor.read_agent_log(&reference, tail_lines).await {
            Ok(log) => OperatorResponse::ok(log, None),
            Err(err) => OperatorResponse::err(format!("{err:#}")),
        },
        OperatorCommand::ChamberExport { reference, format } => {
            match supervisor.export_chamber(&reference, &format).await {
                Ok(exported) => OperatorResponse::ok(exported, None),
                Err(err) => OperatorResponse::err(format!("{err:#}")),
            }
        }
    }
}

/// Send an authenticated worker IPC request from `cryo-agent` to `hub.sock`.
///
/// Ordinary requests enforce [`DEFAULT_CLIENT_IO_TIMEOUT`] on write and read;
/// `Request::Hibernate` uses an unbounded read timeout because the supervisor
/// intentionally parks the connection during a `--linger` reply window.
pub fn send_agent_request(
    sock_path: &Path,
    session_token: &str,
    request: &Request,
) -> Result<Response> {
    let read_timeout = match request {
        Request::Hibernate { .. } => None,
        _ => Some(DEFAULT_CLIENT_IO_TIMEOUT),
    };
    let envelope = HubIpcEnvelope::Agent {
        session_token: session_token.to_string(),
        request: request.clone(),
    };
    send_envelope_sync(
        sock_path,
        &envelope,
        Some(DEFAULT_CLIENT_IO_TIMEOUT),
        read_timeout,
    )
}

/// Send a local same-UID operator command to `hub.sock`.
pub fn send_operator_command(
    sock_path: &Path,
    command: &OperatorCommand,
) -> Result<OperatorResponse> {
    let read_timeout = match command {
        OperatorCommand::ChamberCreate {
            git_url: Some(_), ..
        } => OPERATOR_GIT_CLONE_READ_TIMEOUT,
        _ => OPERATOR_CLIENT_READ_TIMEOUT,
    };
    let envelope = HubIpcEnvelope::Operator {
        command: command.clone(),
    };
    send_envelope_sync(
        sock_path,
        &envelope,
        Some(DEFAULT_CLIENT_IO_TIMEOUT),
        Some(read_timeout),
    )
}

fn send_envelope_sync<T: for<'de> Deserialize<'de>>(
    sock_path: &Path,
    envelope: &HubIpcEnvelope,
    write_timeout: Option<Duration>,
    read_timeout: Option<Duration>,
) -> Result<T> {
    let mut stream = StdUnixStream::connect(sock_path).map_err(|e| {
        anyhow::anyhow!(
            "Cannot connect to cryohub socket at {}: {e} (is cryohub running?)",
            sock_path.display()
        )
    })?;
    let _ = stream.set_write_timeout(write_timeout);
    let _ = stream.set_read_timeout(read_timeout);

    let mut payload = serde_json::to_string(envelope)?;
    payload.push('\n');
    stream.write_all(payload.as_bytes())?;
    stream.flush()?;

    let mut reader = BufReader::new(stream).take((MAX_IPC_RESPONSE_BYTES + 1) as u64);
    let mut line = String::new();
    let n = reader.read_line(&mut line)?;
    if n == 0 {
        bail!("cryohub closed socket without responding");
    }
    if line.len() > MAX_IPC_RESPONSE_BYTES {
        bail!(
            "response from cryohub exceeded {} MiB IPC limit",
            MAX_IPC_RESPONSE_BYTES / (1024 * 1024)
        );
    }
    let parsed: T = serde_json::from_str(line.trim())
        .context("failed to parse response from cryohub socket")?;
    Ok(parsed)
}
