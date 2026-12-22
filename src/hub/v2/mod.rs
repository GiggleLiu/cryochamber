//! Cryohub v2 runtime: SQLite + in-process Supervisor + EventBus→SSE bridge + HTTP routes.

pub mod routes;

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::Arc;

use chrono::{Local, NaiveDateTime};
use serde_json::{json, Value};
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

use crate::call_request::{
    CallRequest, CallRequestStatus, ClockPair, MissedCallSummary, CALL_TIMESTAMP_FMT,
};
use crate::chamber_status::{CallRequestMeta, CallSummaryMeta, ChamberMessage, SettingsRow};
use crate::db::call_requests::CallRequestRecord;
use crate::db::chambers::{ChamberRecord, ChamberStatus};
use crate::db::feedback::FeedbackRecord;
use crate::db::messages::{MessageDirection, MessageKind, MessageRecord};
use crate::db::sessions::{SessionRecord, SessionStatus};
use crate::db::todos::{TodoRecord, TodoStatus};
use crate::db::Db;
use crate::hub::routes::chamber::{HubError, MAX_PLAN_BYTES};
use crate::hub::state::SseEvent;
use crate::log::DailyDigest;
use crate::supervisor::{HubEvent, Supervisor};

/// Live v2 runtime attached to [`crate::hub::state::AppState`].
pub struct V2Runtime {
    pub db: Arc<Db>,
    pub supervisor: Arc<Supervisor>,
    sse_bridge: Option<JoinHandle<()>>,
}

impl Drop for V2Runtime {
    fn drop(&mut self) {
        if let Some(handle) = self.sse_bridge.take() {
            handle.abort();
        }
    }
}

impl V2Runtime {
    pub fn new(db: Arc<Db>, supervisor: Arc<Supervisor>, sse_bridge: JoinHandle<()>) -> Self {
        Self {
            db,
            supervisor,
            sse_bridge: Some(sse_bridge),
        }
    }
}

/// Convert a SQLite [`CallRequestRecord`] to the shared [`CallRequest`] DTO used
/// by voice prompts, tickets, and session orchestration.
pub fn call_request_record_to_v1(rec: &CallRequestRecord) -> CallRequest {
    CallRequest {
        id: rec.id.clone(),
        subject: rec.subject.clone(),
        brief: rec.brief.clone(),
        files: rec.files.clone(),
        urgency: rec.urgency,
        created_at: rec.created_at.clone(),
        expires_at: rec.expires_at.clone(),
        status: rec.status,
        claimed_at: rec.claimed_at.clone(),
        ended_at: rec.ended_at.clone(),
        dismissed: rec.dismissed,
        unanswered_notified: rec.unanswered_notified,
        unanswered_reason: rec.unanswered_reason,
        reservation_id: rec.reservation_id.clone(),
        reservation_expires_at: rec.reservation_expires_at.clone(),
        prior_status: rec.prior_status,
        claim_leased: false,
    }
}

/// Compute unambiguous UTC epoch-millisecond expiry from a local `CALL_TIMESTAMP_FMT`
/// string using a paired local/UTC clock snapshot.
pub fn call_expires_at_utc_ms(expires_at: &str, clock: ClockPair) -> i64 {
    let parsed = NaiveDateTime::parse_from_str(expires_at, CALL_TIMESTAMP_FMT).ok();
    match parsed {
        Some(exp) => {
            let delta_ms = exp.signed_duration_since(clock.local).num_milliseconds();
            clock.utc_ms.saturating_add(delta_ms)
        }
        None => clock.utc_ms,
    }
}

/// Build [`MissedCallSummary`] from a DB call request record.
pub fn missed_call_summary_from_record(rec: &CallRequestRecord) -> MissedCallSummary {
    MissedCallSummary {
        request_id: rec.id.clone(),
        subject: rec.subject.clone(),
        urgency: rec.urgency,
        created_at: rec.created_at.clone(),
    }
}

/// Convert a DB [`MessageRecord`] into the wire [`ChamberMessage`] shape
/// expected by Console, macOS/Android app, and REST clients.
pub fn message_record_to_wire(
    msg: &MessageRecord,
    call_status: Option<CallRequestStatus>,
) -> ChamberMessage {
    let direction = match msg.direction {
        MessageDirection::In => "inbox",
        MessageDirection::Out => "outbox",
    }
    .to_string();

    let kind = match msg.kind {
        MessageKind::Chat => msg.metadata.get("kind").cloned(),
        MessageKind::CallSummary => Some("call_summary".to_string()),
        MessageKind::CallRequest => Some("call_request".to_string()),
        MessageKind::Fallback => Some("fallback".to_string()),
        MessageKind::Notice => msg
            .metadata
            .get("kind")
            .cloned()
            .or_else(|| Some("notice".to_string())),
    };

    let call_meta = if msg.kind == MessageKind::CallSummary
        || msg.metadata.get("kind").map(String::as_str) == Some("call_summary")
    {
        let caller = msg
            .metadata
            .get("caller")
            .cloned()
            .unwrap_or_else(|| msg.from_name.clone());
        let duration_secs = msg
            .metadata
            .get("duration_secs")
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        let transcript = msg.metadata.get("transcript").cloned();
        let call_id = msg.metadata.get("call_id").cloned();
        let started_at = msg.metadata.get("started_at").cloned();
        let created_todos_count = msg
            .metadata
            .get("created_todos_count")
            .and_then(|v| v.parse::<u32>().ok());
        let delegated_tasks_count = msg
            .metadata
            .get("delegated_tasks_count")
            .and_then(|v| v.parse::<u32>().ok());
        Some(CallSummaryMeta {
            caller,
            duration_secs,
            transcript,
            call_id,
            started_at,
            created_todos_count,
            delegated_tasks_count,
        })
    } else {
        None
    };

    let call_request = if msg.kind == MessageKind::CallRequest
        || msg.metadata.get("kind").map(String::as_str) == Some("call_request")
    {
        msg.metadata.get("call_request_id").map(|request_id| {
            let subject = msg
                .metadata
                .get("call_subject")
                .cloned()
                .unwrap_or_else(|| msg.subject.clone());
            let urgency = msg
                .metadata
                .get("call_urgency")
                .cloned()
                .unwrap_or_else(|| "normal".to_string());
            let files = msg
                .metadata
                .get("call_files")
                .map(|raw| {
                    let trimmed = raw.trim();
                    if trimmed.starts_with('[') {
                        if let Ok(parsed) = serde_json::from_str::<Vec<String>>(trimmed) {
                            return parsed
                                .into_iter()
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty())
                                .collect();
                        }
                    }
                    raw.split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            CallRequestMeta {
                request_id: request_id.clone(),
                subject,
                urgency,
                files,
                status: call_status.map(|s| s.as_str().to_string()),
            }
        })
    } else {
        None
    };

    ChamberMessage {
        id: msg.id.clone(),
        direction,
        from: msg.from_name.clone(),
        subject: msg.subject.clone(),
        body: msg.body.clone(),
        timestamp: msg.created_at.clone(),
        session: msg
            .metadata
            .get("session")
            .and_then(|s| s.parse::<u32>().ok()),
        is_question: msg.is_question,
        thread_id: msg.thread_id.clone(),
        shared_from: msg.metadata.get("shared_from").cloned(),
        kind,
        call_meta,
        call_request,
    }
}

/// Convert a DB [`MessageRecord`] into an [`SseEvent::NewMessage`].
pub fn message_record_to_sse(
    msg: &MessageRecord,
    call_status: Option<CallRequestStatus>,
) -> SseEvent {
    let wire = message_record_to_wire(msg, call_status);
    SseEvent::NewMessage {
        id: wire.id,
        chamber_id: msg.chamber_id.clone(),
        direction: wire.direction,
        from: wire.from,
        subject: wire.subject,
        body: wire.body,
        timestamp: wire.timestamp,
        is_question: wire.is_question,
        thread_id: wire.thread_id,
        shared_from: wire.shared_from,
        kind: wire.kind.map(String::into_boxed_str),
        call_meta: wire.call_meta.map(Box::new),
        call_request: wire.call_request.map(Box::new),
    }
}

/// Convert a DB [`FeedbackRecord`] into the Console wire JSON shape.
pub fn feedback_record_to_wire(fb: &FeedbackRecord) -> Value {
    json!({
        "id": fb.id,
        "author": fb.author,
        "text": fb.text,
        "source": fb.source,
        "status": fb.status,
        "created": fb.created_at,
        "call_id": fb.call_id,
        "promoted_todo_id": fb.promoted_todo_seq,
        "promoted_at": fb.resolved_at,
    })
}

/// Convert a DB [`TodoRecord`] into the Console wire JSON shape.
pub fn todo_record_to_wire(todo: &TodoRecord) -> Value {
    json!({
        "id": todo.seq_id,
        "text": todo.text,
        "done": todo.status == TodoStatus::Done,
        "claimed": todo.status == TodoStatus::Claimed,
        "at": todo.due_at.as_deref().unwrap_or(""),
        "created": todo.created_at,
    })
}

/// Read-only snapshot of currently ringing calls across active v2 chambers for
/// initial SSE connect.
pub fn collect_initial_ringing_calls_v2(db: &Db) -> Vec<SseEvent> {
    let clock = ClockPair::now();
    let Ok(rows) = db.list_ringing_calls_readonly(clock.local) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(rows.len());
    for (chamber_id, chamber_name, rec) in rows {
        let expires_at_ms = call_expires_at_utc_ms(&rec.expires_at, clock);
        if expires_at_ms <= clock.utc_ms {
            continue;
        }
        out.push(SseEvent::CallRing {
            chamber_id,
            chamber_name,
            request_id: rec.id,
            subject: rec.subject,
            brief: rec.brief,
            files: rec.files,
            urgency: rec.urgency.as_str().to_string(),
            created_at: rec.created_at,
            expires_at: rec.expires_at,
            expires_at_ms,
        });
    }
    out
}

/// Check whether `call_id` in `chamber_id` is still an unexpired `ringing` call
/// in a non-archived v2 chamber.
pub fn is_call_still_ringing_v2(db: &Db, chamber_id: &str, call_id: &str) -> bool {
    let Ok(Some(chamber)) = db.get_chamber(chamber_id) else {
        return false;
    };
    if chamber.status == ChamberStatus::Archived {
        return false;
    }
    let Ok(Some(req)) = db.get_call_request(chamber_id, call_id) else {
        return false;
    };
    if req.status != CallRequestStatus::Ringing {
        return false;
    }
    let now_str = Local::now()
        .naive_local()
        .format(CALL_TIMESTAMP_FMT)
        .to_string();
    req.expires_at > now_str
}

/// Spawn the in-process bridge translating [`Supervisor`] [`HubEvent`]s directly
/// into [`SseEvent`] frames on `tx` with zero filesystem polling.
pub fn spawn_hub_event_sse_bridge(
    db: Arc<Db>,
    supervisor: Arc<Supervisor>,
    tx: broadcast::Sender<SseEvent>,
) -> JoinHandle<()> {
    let mut rx = supervisor.events().subscribe();
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(event) => translate_hub_event(&db, &tx, event).await,
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    let _ = tx.send(SseEvent::IndexChanged);
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    })
}

async fn translate_hub_event(db: &Arc<Db>, tx: &broadcast::Sender<SseEvent>, event: HubEvent) {
    match event {
        HubEvent::ChamberIndexChanged => {
            let _ = tx.send(SseEvent::IndexChanged);
        }
        HubEvent::ChamberStatusChanged { chamber_id, .. }
        | HubEvent::SessionChanged { chamber_id, .. }
        | HubEvent::TodosChanged { chamber_id }
        | HubEvent::FeedbackChanged { chamber_id } => {
            let _ = tx.send(SseEvent::StatusChange { chamber_id });
        }
        HubEvent::MessageAdded {
            chamber_id,
            message_id,
            ..
        } => {
            let cid = chamber_id.clone();
            let mid = message_id.clone();
            let fetched = db
                .run_blocking(move |db| {
                    let msg = db.get_message(&cid, &mid)?;
                    let call_status = match msg.as_ref() {
                        Some(m) if m.kind == MessageKind::CallRequest => m
                            .metadata
                            .get("call_request_id")
                            .and_then(|rid| db.get_call_request(&cid, rid).ok().flatten())
                            .map(|r| r.status),
                        _ => None,
                    };
                    Ok((msg, call_status))
                })
                .await;
            if let Ok((Some(msg), call_status)) = fetched {
                let _ = tx.send(message_record_to_sse(&msg, call_status));
                let _ = tx.send(SseEvent::StatusChange {
                    chamber_id: chamber_id.clone(),
                });
            }
        }
        HubEvent::CallRequestChanged {
            chamber_id,
            call_id,
            status,
        } => {
            if status == CallRequestStatus::Ringing {
                let cid = chamber_id.clone();
                let rid = call_id.clone();
                let clock = ClockPair::now();
                let fetched = db
                    .run_blocking(move |db| {
                        let chamber = db.get_chamber(&cid)?;
                        let req = db.get_call_request(&cid, &rid)?;
                        Ok((chamber, req))
                    })
                    .await;
                if let Ok((Some(chamber), Some(req))) = fetched {
                    if chamber.status != ChamberStatus::Archived
                        && req.status == CallRequestStatus::Ringing
                    {
                        let expires_at_ms = call_expires_at_utc_ms(&req.expires_at, clock);
                        if expires_at_ms > clock.utc_ms {
                            let _ = tx.send(SseEvent::CallRing {
                                chamber_id: chamber.id.clone(),
                                chamber_name: chamber.name,
                                request_id: req.id,
                                subject: req.subject,
                                brief: req.brief,
                                files: req.files,
                                urgency: req.urgency.as_str().to_string(),
                                created_at: req.created_at,
                                expires_at: req.expires_at,
                                expires_at_ms,
                            });
                        }
                    }
                }
            } else {
                let reason = match status {
                    CallRequestStatus::Claimed => "answered",
                    CallRequestStatus::Declined => "declined",
                    CallRequestStatus::Missed => "expired",
                    CallRequestStatus::Completed => "completed",
                    CallRequestStatus::Ringing | CallRequestStatus::Creating => "ringing",
                };
                let _ = tx.send(SseEvent::CallClaimed {
                    chamber_id: chamber_id.clone(),
                    request_id: call_id,
                    reason: reason.to_string(),
                });
            }
            let _ = tx.send(SseEvent::StatusChange { chamber_id });
        }
    }
}

/// Structured error when reading `<chamber>/AGENTS.md` (or legacy `plan.md`)
/// for browser editing so oversized or binary files are never silently
/// truncated or lossily overwritten.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstructionsReadError {
    TooLarge { bytes: u64, limit: usize },
    InvalidUtf8,
    NotRegularFile,
    Io(String),
}

impl InstructionsReadError {
    pub fn message(&self) -> String {
        match self {
            Self::TooLarge { bytes, limit } => format!(
                "AGENTS.md is {bytes} bytes, exceeding the {limit}-byte editor limit; edit it directly on disk."
            ),
            Self::InvalidUtf8 => {
                "AGENTS.md contains invalid UTF-8 and cannot be edited safely in the browser."
                    .into()
            }
            Self::NotRegularFile => {
                "AGENTS.md is not a regular file (symlink or special file) and cannot be edited."
                    .into()
            }
            Self::Io(err) => format!("Could not read AGENTS.md: {err}"),
        }
    }

    pub(crate) fn to_hub_error(&self) -> HubError {
        match self {
            Self::TooLarge { .. } => {
                HubError::new(axum::http::StatusCode::PAYLOAD_TOO_LARGE, self.message())
            }
            Self::InvalidUtf8 => {
                HubError::new(axum::http::StatusCode::UNPROCESSABLE_ENTITY, self.message())
            }
            Self::NotRegularFile => HubError::conflict(self.message()),
            Self::Io(_) => HubError::internal(self.message()),
        }
    }
}

/// Strictly read `<chamber>/AGENTS.md` (falling back to legacy `plan.md` when
/// `AGENTS.md` does not exist) without silent truncation or lossy UTF-8 decoding.
pub fn read_instructions_file_checked(chamber_dir: &Path) -> Result<String, InstructionsReadError> {
    for name in ["AGENTS.md", "plan.md"] {
        let path = chamber_dir.join(name);
        match read_regular_text_strict(&path, MAX_PLAN_BYTES) {
            Ok(Some(content)) => return Ok(content),
            Ok(None) => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(String::new())
}

fn read_regular_text_strict(
    path: &Path,
    max_bytes: usize,
) -> Result<Option<String>, InstructionsReadError> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
            return Err(InstructionsReadError::NotRegularFile);
        }
        Err(e) => return Err(InstructionsReadError::Io(e.to_string())),
    };
    let meta = file
        .metadata()
        .map_err(|e| InstructionsReadError::Io(e.to_string()))?;
    if !meta.is_file() {
        return Err(InstructionsReadError::NotRegularFile);
    }
    if meta.len() > max_bytes as u64 {
        return Err(InstructionsReadError::TooLarge {
            bytes: meta.len(),
            limit: max_bytes,
        });
    }
    let mut buf = Vec::new();
    let mut limited = file.take((max_bytes as u64) + 1);
    limited
        .read_to_end(&mut buf)
        .map_err(|e| InstructionsReadError::Io(e.to_string()))?;
    if buf.len() > max_bytes {
        return Err(InstructionsReadError::TooLarge {
            bytes: buf.len() as u64,
            limit: max_bytes,
        });
    }
    let text = String::from_utf8(buf).map_err(|_| InstructionsReadError::InvalidUtf8)?;
    Ok(Some(text))
}

/// RAII staging directory for `git clone` before chamber creation so a failed
/// or cancelled clone is always cleaned up and never touches a published chamber.
pub(crate) struct StagedCloneGuard {
    path: std::path::PathBuf,
}

impl StagedCloneGuard {
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for StagedCloneGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Stage a validated `git_url` clone into a hidden temp directory inside
/// `chambers_root` (same filesystem as `<chambers_root>/<slug>/repo` for
/// atomic `rename`) BEFORE creating or publishing any chamber record.
pub(crate) async fn stage_git_clone(
    chambers_root: &Path,
    slug: &str,
    git_url: &str,
) -> Result<StagedCloneGuard, String> {
    let root = chambers_root.to_path_buf();
    let safe_slug: String = slug
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .take(32)
        .collect();
    let staged_path = root.join(format!(
        ".clone-{}-{}",
        if safe_slug.is_empty() {
            "repo"
        } else {
            &safe_slug
        },
        uuid::Uuid::new_v4().simple()
    ));
    let root_for_mkdir = root.clone();
    tokio::task::spawn_blocking(move || fs::create_dir_all(&root_for_mkdir))
        .await
        .map_err(|e| format!("failed preparing chambers root: {e}"))?
        .map_err(|e| format!("failed creating chambers root: {e}"))?;
    let guard = StagedCloneGuard { path: staged_path };
    crate::hub::routes::chambers::clone_git_repo(git_url, guard.path()).await?;
    Ok(guard)
}

/// Read `<chamber>/AGENTS.md` (symlink-safe, bounded to `MAX_PLAN_BYTES`),
/// falling back to legacy `plan.md` if `AGENTS.md` does not yet exist.
pub fn read_instructions_file(chamber_dir: &Path) -> String {
    for name in ["AGENTS.md", "plan.md"] {
        let path = chamber_dir.join(name);
        if let Some(content) = read_regular_text_bounded(&path, MAX_PLAN_BYTES) {
            return content;
        }
    }
    String::new()
}

fn read_regular_text_bounded(path: &Path, max_bytes: usize) -> Option<String> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    let mut buf = Vec::new();
    let mut limited = file.take((max_bytes as u64) + 1);
    limited.read_to_end(&mut buf).ok()?;
    if buf.len() > max_bytes {
        buf.truncate(max_bytes);
    }
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// Atomically write `<chamber>/AGENTS.md` (CRLF → LF, trailing `\n`, `0o600`,
/// symlink-safe). Returns the written byte length.
pub(crate) fn write_instructions_file(
    chamber_dir: &Path,
    raw_content: &str,
) -> Result<usize, HubError> {
    if raw_content.len() > MAX_PLAN_BYTES {
        return Err(HubError::new(
            axum::http::StatusCode::PAYLOAD_TOO_LARGE,
            format!(
                "instructions are {} bytes; the limit is {MAX_PLAN_BYTES}",
                raw_content.len()
            ),
        ));
    }
    let mut content = raw_content.replace("\r\n", "\n");
    if !content.is_empty() && !content.ends_with('\n') {
        content.push('\n');
    }
    if content.len() > MAX_PLAN_BYTES {
        return Err(HubError::new(
            axum::http::StatusCode::PAYLOAD_TOO_LARGE,
            format!(
                "instructions are {} bytes; the limit is {MAX_PLAN_BYTES}",
                content.len()
            ),
        ));
    }

    let target = chamber_dir.join("AGENTS.md");
    if let Ok(meta) = fs::symlink_metadata(&target) {
        if !meta.file_type().is_file() {
            return Err(HubError::conflict(
                "AGENTS.md is not a regular file; refusing to overwrite",
            ));
        }
    }

    let tmp = chamber_dir.join(format!(
        ".AGENTS.md.tmp.{}.{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&tmp)
        .map_err(|e| HubError::internal(format!("could not create AGENTS.md temp file: {e}")))?;
    if let Err(e) = file
        .write_all(content.as_bytes())
        .and_then(|()| file.sync_all())
    {
        let _ = fs::remove_file(&tmp);
        return Err(HubError::internal(format!(
            "could not write AGENTS.md: {e}"
        )));
    }
    drop(file);
    let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    if let Err(e) = fs::rename(&tmp, &target) {
        let _ = fs::remove_file(&tmp);
        return Err(HubError::internal(format!(
            "could not replace AGENTS.md: {e}"
        )));
    }
    Ok(content.len())
}

/// Aggregate recent SQLite session rows into the Console's [`DailyDigest`] shape.
pub fn build_daily_digests_from_sessions(
    sessions: &[SessionRecord],
    max_days: usize,
) -> Vec<DailyDigest> {
    let mut by_day: BTreeMap<String, DailyDigest> = BTreeMap::new();
    for s in sessions {
        let date = s.started_at.get(..10).unwrap_or(&s.started_at).to_string();
        let entry = by_day.entry(date.clone()).or_insert(DailyDigest {
            date,
            total_sessions: 0,
            failed_sessions: 0,
            latest_session: 0,
        });
        entry.total_sessions += 1;
        if s.status == SessionStatus::Crashed || s.exit_code.is_some_and(|c| c != 0) {
            entry.failed_sessions += 1;
        }
        entry.latest_session = entry.latest_session.max(s.session_num);
    }
    by_day.into_values().rev().take(max_days).collect()
}

/// Build safe, secret-free [`SettingsRow`] entries from a [`ChamberRecord`]
/// (env key names only — NEVER secret values).
pub fn build_settings_rows(chamber: &ChamberRecord) -> Vec<SettingsRow> {
    let mut rows = vec![
        SettingsRow {
            key: "agent".into(),
            value: chamber.agent_cmd.clone(),
            kind: "scalar".into(),
        },
        SettingsRow {
            key: "max_session_duration".into(),
            value: chamber.max_session_duration.to_string(),
            kind: "scalar".into(),
        },
    ];
    if !chamber.project_dirs.is_empty() {
        rows.push(SettingsRow {
            key: "project_dirs".into(),
            value: chamber
                .project_dirs
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", "),
            kind: "list".into(),
        });
    }
    if !chamber.watch_dirs.is_empty() {
        rows.push(SettingsRow {
            key: "watch_dirs".into(),
            value: chamber
                .watch_dirs
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", "),
            kind: "list".into(),
        });
    }
    if let Some(ref provider) = chamber.provider {
        rows.push(SettingsRow {
            key: "provider".into(),
            value: provider.name.clone(),
            kind: "scalar".into(),
        });
        if !provider.env.is_empty() {
            let mut keys: Vec<&str> = provider.env.keys().map(String::as_str).collect();
            keys.sort_unstable();
            rows.push(SettingsRow {
                key: "provider.env".into(),
                value: keys.join(", "),
                kind: "list".into(),
            });
        }
    }
    rows
}

/// Format relative display string + imminence flag for a scheduled `due_at` timestamp.
pub fn format_next_wake_display(
    due_at: Option<&str>,
    now: NaiveDateTime,
) -> (Option<String>, bool) {
    let Some(raw) = due_at else {
        return (None, false);
    };
    let parsed = NaiveDateTime::parse_from_str(raw, crate::db::DB_TIMESTAMP_FMT)
        .or_else(|_| crate::todo::parse_wake_time(raw))
        .ok();
    let Some(dt) = parsed else {
        return (Some(raw.to_string()), false);
    };
    let diff_ms = dt.signed_duration_since(now).num_milliseconds();
    let display = crate::hub::format_relative_time(diff_ms);
    let imminent = diff_ms <= 5 * 60 * 1000;
    (Some(display), imminent)
}
