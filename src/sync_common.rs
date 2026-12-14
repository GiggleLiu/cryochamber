//! Shared sync backend abstractions: summary types and sync-loop helpers.

use crate::message::Message;
use anyhow::{Context, Result};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SyncBackend {
    Zulip,
}

impl SyncBackend {
    pub fn as_str(&self) -> &'static str {
        match self {
            SyncBackend::Zulip => "zulip",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "zulip" => Some(SyncBackend::Zulip),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SyncSummary {
    pub backend: SyncBackend,
    pub configured: bool,
    pub installed: bool,
    pub running: bool,
    pub target: String,
    pub last_pushed_session: Option<u32>,
    pub log_tail_path: PathBuf,
}

/// RAII guard for sync daemon pid files. Writes the current PID on
/// construction and unlinks the file on `Drop`, so the pid file is cleaned up
/// even when setup code below the write returns an error via `?`. Without
/// this, a crashed daemon can leave a stale pid file whose PID is later
/// recycled to an unrelated process — `libc::kill(pid, 0)` would then report
/// the daemon as "running" in the hub UI.
pub struct PidFile {
    path: PathBuf,
}

impl PidFile {
    pub fn create(path: PathBuf) -> Result<Self> {
        std::fs::write(&path, std::process::id().to_string())
            .with_context(|| format!("Failed to write {}", path.display()))?;
        Ok(Self { path })
    }
}

impl Drop for PidFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncLoopCommand {
    /// Pull succeeded (or failed transiently); proceed to push the outbox.
    /// Pull and push are independent operations — a transient pull failure
    /// should not block delivery of locally queued outbox messages.
    Send,
    /// Pull detected a condition where send is also unsafe (e.g. the cycle
    /// has no usable client because configuration could not load). Skip send
    /// for this cycle and retry next tick.
    SkipSend,
    /// The backend is in an unrecoverable state (auth failure, missing token,
    /// mis-set-up channel, stream not found). Terminating the loop cleanly
    /// so operators see the reason in the log instead of a silent restart
    /// loop that keeps hitting the same wall.
    Halt { reason: String },
}

/// Outcome of a single send phase. `Continue` is the healthy path (whether
/// push succeeded or hit a transient error). `Halt` signals that push hit an
/// unrecoverable condition (e.g. auth failure) and the loop should exit so
/// operators see a single clear message rather than a silent retry storm.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncCycleStatus {
    Continue,
    Halt { reason: String },
}

/// Rate limiter for logging repeated transient sync errors. A sync daemon
/// polling every 30 s against a dead network otherwise writes one identical
/// log line per cycle — thousands over a long outage. This logs the first
/// failure, then every `LOG_EVERY`-th consecutive one (with the running
/// count), and one recovery line when the operation succeeds again. Methods
/// return the line to log (`None` = stay quiet) so callers own the printing
/// and tests need no I/O.
pub struct TransientErrorLog {
    operation: &'static str,
    consecutive: u64,
}

impl TransientErrorLog {
    const LOG_EVERY: u64 = 20;

    pub fn new(operation: &'static str) -> Self {
        Self {
            operation,
            consecutive: 0,
        }
    }

    pub fn failed(&mut self, err: &anyhow::Error) -> Option<String> {
        self.consecutive += 1;
        if self.consecutive == 1 || self.consecutive.is_multiple_of(Self::LOG_EVERY) {
            Some(format!(
                "{} error (transient, {} consecutive): {err:#}",
                self.operation, self.consecutive
            ))
        } else {
            None
        }
    }

    pub fn recovered(&mut self) -> Option<String> {
        if self.consecutive == 0 {
            return None;
        }
        let line = format!(
            "{} recovered after {} consecutive error(s)",
            self.operation, self.consecutive
        );
        self.consecutive = 0;
        Some(line)
    }
}

/// Classification of a sync backend error:
/// - `AuthOrConfig`: account-wide auth, permission, or target misconfiguration
///   that will not self-heal. Queued messages MUST remain queued and the sync
///   loop should halt with a clear diagnostic.
/// - `PermanentMessage`: rejection specific to a single message payload (e.g.,
///   HTTP 400 validation error, 413 Payload Too Large, 422 Unprocessable). Move
///   that message to `outbox/failed/` so it stays inspectable without wedging
///   later messages.
/// - `Transient`: network blip, rate limit (429), or 5xx. Leave queued and retry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncErrorKind {
    AuthOrConfig,
    PermanentMessage,
    Transient,
}

/// Optional structured error a sync backend can return to declare its exact
/// [`SyncErrorKind`] without relying solely on string heuristics.
#[derive(Debug)]
pub struct ClassifiedSyncError {
    pub kind: SyncErrorKind,
    pub message: String,
}

impl ClassifiedSyncError {
    pub fn new(kind: SyncErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for ClassifiedSyncError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ClassifiedSyncError {}

/// Classify anyhow errors from sync pull/push calls.
/// Prefers an embedded [`ClassifiedSyncError`] anywhere in the error chain, and
/// falls back to well-known substrings for unstructured errors. Anything
/// unrecognized is `Transient` by default — we'd rather keep running on an
/// unclassified hiccup than halt or discard messages on one.
pub fn classify_sync_error(err: &anyhow::Error) -> SyncErrorKind {
    for cause in err.chain() {
        if let Some(classified) = cause.downcast_ref::<ClassifiedSyncError>() {
            return classified.kind;
        }
    }

    let text: String = err.chain().map(|c| format!("{c}\n")).collect();
    let lower = text.to_ascii_lowercase();
    const AUTH_MARKERS: &[&str] = &[
        // ureq 3.x renders a status error as "http status: 401" (Zulip path).
        "http status: 401",
        "http status: 403",
        // Other stringified auth-error phrasings.
        "http 401",
        "http 403",
        "401 unauthorized",
        "403 forbidden",
        "requires authentication",
        "bad credentials",
        "invalid api key",
        "authentication failed",
        "not authenticated",
        "must authenticate",
        "resource not accessible",
        "stream_does_not_exist",
        "stream does not exist",
        "channel does not exist",
    ];
    if AUTH_MARKERS.iter().any(|m| lower.contains(m)) {
        return SyncErrorKind::AuthOrConfig;
    }

    const PERMANENT_MESSAGE_MARKERS: &[&str] = &[
        "http status: 400",
        "http status: 413",
        "http status: 422",
        "http 400",
        "http 413",
        "http 422",
        "400 bad request",
        "413 payload too large",
        "413 content too large",
        "422 unprocessable",
        "message must not be empty",
        "message too long",
        "content too long",
    ];
    if PERMANENT_MESSAGE_MARKERS.iter().any(|m| lower.contains(m)) {
        return SyncErrorKind::PermanentMessage;
    }

    SyncErrorKind::Transient
}

pub trait SyncLoopBackend {
    fn receive(&mut self) -> Result<SyncLoopCommand>;
    fn send(&mut self) -> Result<SyncCycleStatus>;
}

/// Format an outbox message before posting it to an external sync backend.
///
/// Agent replies use the body alone because the external service already
/// shows which integration posted it. System messages are quoted so fallback
/// alerts read as generated status. Other senders keep explicit
/// attribution in the body.
pub fn format_outbox_post(msg: &Message) -> String {
    match outbox_post_style(msg) {
        OutboxPostStyle::BodyOnly => msg.body.clone(),
        OutboxPostStyle::SystemQuote => format_system_quote(msg),
        OutboxPostStyle::Attributed => {
            format!("**{}** ({})\n\n{}", msg.from, msg.subject, msg.body)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutboxPostStyle {
    BodyOnly,
    SystemQuote,
    Attributed,
}

fn outbox_post_style(msg: &Message) -> OutboxPostStyle {
    match msg.from.as_str() {
        "agent" => OutboxPostStyle::BodyOnly,
        "cryochamber" => OutboxPostStyle::SystemQuote,
        _ => OutboxPostStyle::Attributed,
    }
}

fn format_system_quote(msg: &Message) -> String {
    let mut out = format!("> **{}**\n>\n", msg.subject);
    for line in msg.body.lines() {
        out.push_str("> ");
        out.push_str(line);
        out.push('\n');
    }
    if out.ends_with('\n') {
        out.pop();
    }
    out
}

pub fn watch_outbox(dir: &Path, tx: Sender<()>) -> Result<notify::RecommendedWatcher> {
    use notify::Watcher;

    let outbox_path = dir.join("messages").join("outbox");
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        if let Ok(event) = res {
            if event.kind.is_create() {
                let _ = tx.send(());
            }
        }
    })
    .context("Failed to create outbox watcher")?;
    watcher
        .watch(&outbox_path, notify::RecursiveMode::NonRecursive)
        .context("Failed to watch messages/outbox/")?;
    Ok(watcher)
}

/// Push queued outbox messages to the backend in filename (timestamp) order.
///
/// Failure handling separates queue-preserving errors from message-specific rejections:
/// - **Transient** failures (5xx, network blip, timeout, 429) stop the cycle and
///   return the error, leaving this and every later message queued for retry.
/// - **AuthOrConfig** failures (401/403, missing stream, bad credentials) ALSO
///   leave every queued message untouched and propagate the error so the outer
///   sync loop can halt cleanly without draining the outbox.
/// - **PermanentMessage** failures (confirmed 400/413/422 payload rejections)
///   move only the offending message to `messages/outbox/failed/` and continue
///   delivering later messages so one bad body cannot wedge the queue.
pub fn push_outbox_messages(
    dir: &Path,
    success_message: impl Fn(&str) -> String,
    mut post: impl FnMut(&str) -> Result<()>,
) -> Result<()> {
    push_outbox_messages_with_meta(dir, success_message, |_msg, body| post(body))
}

/// Variant of [`push_outbox_messages`] that also passes the parsed [`Message`]
/// metadata to `post` so sync backends can make policy decisions (e.g. never
/// treating untrusted voice call summaries as local attachment upload requests).
pub fn push_outbox_messages_with_meta(
    dir: &Path,
    success_message: impl Fn(&str) -> String,
    mut post: impl FnMut(&crate::message::Message, &str) -> Result<()>,
) -> Result<()> {
    let store = crate::channel::store::MessageStore::new(dir.to_path_buf());
    let messages = store.read_outbox_named()?;
    if messages.is_empty() {
        return Ok(());
    }

    for (filename, msg) in messages {
        let body = format_outbox_post(&msg);
        match post(&msg, &body) {
            Ok(()) => {
                eprintln!("{}", success_message(&filename));
                store.archive_outbox(std::slice::from_ref(&filename))?;
            }
            Err(e) => match classify_sync_error(&e) {
                SyncErrorKind::Transient | SyncErrorKind::AuthOrConfig => {
                    // Retriable or account/config failure: keep this message and
                    // everything behind it queued, and propagate to the caller so
                    // AuthOrConfig halts the sync loop cleanly.
                    return Err(e).with_context(|| format!("Failed to post outbox/{filename}"));
                }
                SyncErrorKind::PermanentMessage => {
                    // Confirmed message-specific rejection. Move it to
                    // messages/outbox/failed/ so operators can inspect it and
                    // later messages in the outbox can still be delivered.
                    eprintln!(
                        "Sync: permanently rejected outbox/{filename} ({e:#}); moving to messages/outbox/failed/"
                    );
                    store.fail_outbox(std::slice::from_ref(&filename))?;
                }
            },
        }
    }

    Ok(())
}

pub fn spawn_shutdown_notifier(shutdown: Arc<AtomicBool>, tx: Sender<()>) {
    std::thread::spawn(move || {
        while !shutdown.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(250));
        }
        let _ = tx.send(());
    });
}

pub fn run_sync_loop<B: SyncLoopBackend + ?Sized>(
    label: &str,
    shutdown: Arc<AtomicBool>,
    event_rx: Receiver<()>,
    interval: Duration,
    backend: &mut B,
) -> Result<()> {
    run_sync_loop_with_settle_delay(
        label,
        shutdown,
        event_rx,
        interval,
        Duration::from_millis(200),
        backend,
    )
}

fn run_sync_loop_with_settle_delay<B: SyncLoopBackend + ?Sized>(
    label: &str,
    shutdown: Arc<AtomicBool>,
    event_rx: Receiver<()>,
    interval: Duration,
    settle_delay: Duration,
    backend: &mut B,
) -> Result<()> {
    loop {
        if shutdown.load(Ordering::Relaxed) {
            eprintln!("{label}: shutting down");
            break;
        }

        match backend.receive()? {
            SyncLoopCommand::Send => match backend.send()? {
                SyncCycleStatus::Continue => {}
                SyncCycleStatus::Halt { reason } => {
                    eprintln!("{label}: halting — {reason}");
                    break;
                }
            },
            SyncLoopCommand::SkipSend => {}
            SyncLoopCommand::Halt { reason } => {
                eprintln!("{label}: halting — {reason}");
                break;
            }
        }

        if shutdown.load(Ordering::Relaxed) {
            eprintln!("{label}: shutting down");
            break;
        }

        match event_rx.recv_timeout(interval) {
            Ok(()) => {
                std::thread::sleep(settle_delay);
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    eprintln!("{label}: stopped");
    Ok(())
}

#[cfg(test)]
#[path = "unit_tests/sync_common.rs"]
mod tests;
