//! Active 1-on-1 voice call session orchestrator.
//!
//! Bridges a caller's WebSocket (`/api/chambers/{id}/voice`) to the active
//! [`crate::hub::voice::provider::VoiceProviderFactory`], executes bounded
//! project/web/delegation tools, pushes visual companion cards, listens for
//! live chamber-agent outbox replies, enforces call caps and token revocation
//! independently of WebSocket backpressure, and guarantees generation-checked
//! post-call transcript + summary finalization.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::ws::{Message as AxumWsMessage, WebSocket};
use chrono::Local;
use futures_util::future::join_all;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::{mpsc, Semaphore};
use tokio::task::JoinSet;

use crate::hub::auth::AuthCtx;
use crate::hub::state::{AppState, SseEvent};
use crate::hub::tokens::Role;
use crate::hub::voice::context::{truncate_chars, ProjectContext};
use crate::hub::voice::provider::{
    ProviderCommand, ProviderEvent, ProviderToolCall, ProviderToolResult, VoiceSessionParams,
};
use crate::hub::voice::summary::{finalize_call, CallRecord, TranscriptTurn};
use crate::hub::voice::tools::{
    execute_tool, tool_definitions, tool_status_label, ToolExecCtx, ToolOutcome,
};
use crate::hub::voice::{VoiceSessionPermit, VoiceTicket};

const REAUTH_POLL_SECS: u64 = 15;
const CAP_WARNING_LEAD_SECS: u64 = 60;
const PROVIDER_CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const PROVIDER_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);
const CLIENT_WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_CLIENT_CTRL_QUEUE: usize = 64;
const MAX_CLIENT_AUDIO_QUEUE: usize = 24;
const MAX_CALL_CONCURRENT_TOOLS: usize = 4;
const MAX_CLIENT_AUDIO_BYTES: usize = 32 * 1024;
const MAX_NOTE_CHARS: usize = 1_000;
const MAX_NOTES_PER_CALL: usize = 60;
const MAX_TRANSCRIPT_TURNS: usize = 250;
const MAX_TRANSCRIPT_CHARS: usize = 64_000;
const MAX_PENDING_AGENT_BYTES: usize = 16_000;
const MAX_PENDING_USER_CHARS: usize = 4_000;

/// Bounded, non-blocking outbound writer for the client WebSocket.
///
/// Running socket writes in a dedicated task with a per-frame deadline ensures
/// a slow or stalled mobile client never blocks the session loop from firing
/// revocation checks, duration caps, or provider shutdown.
struct OutboundClient {
    ctrl_tx: mpsc::Sender<AxumWsMessage>,
    audio_tx: mpsc::Sender<Vec<u8>>,
    writer_task: tokio::task::JoinHandle<()>,
}

impl OutboundClient {
    fn spawn(mut sink: futures_util::stream::SplitSink<WebSocket, AxumWsMessage>) -> Self {
        let (ctrl_tx, mut ctrl_rx) = mpsc::channel::<AxumWsMessage>(MAX_CLIENT_CTRL_QUEUE);
        let (audio_tx, mut audio_rx) = mpsc::channel::<Vec<u8>>(MAX_CLIENT_AUDIO_QUEUE);
        let writer_task = tokio::spawn(async move {
            loop {
                let next_msg = tokio::select! {
                    biased;
                    ctrl = ctrl_rx.recv() => match ctrl {
                        Some(msg) => msg,
                        None => break,
                    },
                    audio = audio_rx.recv() => match audio {
                        Some(pcm) => AxumWsMessage::Binary(pcm.into()),
                        None => break,
                    },
                };
                let is_close = matches!(next_msg, AxumWsMessage::Close(_));
                if tokio::time::timeout(CLIENT_WRITE_TIMEOUT, sink.send(next_msg))
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .is_none()
                {
                    break;
                }
                if is_close {
                    break;
                }
            }
            let _ = tokio::time::timeout(Duration::from_secs(1), sink.close()).await;
        });
        Self {
            ctrl_tx,
            audio_tx,
            writer_task,
        }
    }

    fn is_alive(&self) -> bool {
        !self.ctrl_tx.is_closed()
    }

    fn send_json(&self, val: &Value) -> bool {
        self.ctrl_tx
            .try_send(AxumWsMessage::Text(val.to_string().into()))
            .is_ok()
    }

    fn send_pong(&self, payload: axum::body::Bytes) -> bool {
        self.ctrl_tx.try_send(AxumWsMessage::Pong(payload)).is_ok()
    }

    /// Best-effort audio send: drops stale frames rather than stalling control
    /// traffic when the mobile link falls behind. Returns `false` only if the
    /// writer task itself has terminated.
    fn send_audio(&self, pcm: Vec<u8>) -> bool {
        match self.audio_tx.try_send(pcm) {
            Ok(()) | Err(mpsc::error::TrySendError::Full(_)) => true,
            Err(mpsc::error::TrySendError::Closed(_)) => false,
        }
    }

    async fn send_json_and_close(self, val: Option<&Value>) {
        if let Some(v) = val {
            let _ = tokio::time::timeout(
                Duration::from_secs(2),
                self.ctrl_tx.send(AxumWsMessage::Text(v.to_string().into())),
            )
            .await;
        }
        let _ = tokio::time::timeout(
            Duration::from_secs(1),
            self.ctrl_tx.send(AxumWsMessage::Close(None)),
        )
        .await;
        drop(self.ctrl_tx);
        drop(self.audio_tx);
        let _ = tokio::time::timeout(Duration::from_secs(2), self.writer_task).await;
    }

    async fn close(self) {
        self.send_json_and_close(None).await;
    }
}

/// Fallible send for ephemeral PCM audio frames (drop on backpressure rather
/// than stalling the session loop).
fn try_send_provider_audio(cmd_tx: &mpsc::Sender<ProviderCommand>, pcm: Vec<u8>) {
    let _ = cmd_tx.try_send(ProviderCommand::SendAudioPcm16k(pcm));
}

/// Bounded async send for control commands (`Mute`, `Unmute`, `CancelResponse`,
/// `InjectContext`, `SendToolResults`, `Close`) so a burst of PCM audio frames
/// cannot silently drop critical state transitions.
async fn send_provider_ctrl(cmd_tx: &mpsc::Sender<ProviderCommand>, cmd: ProviderCommand) {
    let _ = tokio::time::timeout(Duration::from_millis(250), cmd_tx.send(cmd)).await;
}

/// Unified RAII finalizer ensuring a claimed outbound call request is
/// transitioned out of `Claimed` on EVERY exit path (provider init failure,
/// connect timeout, hangup during connect, normal hangup, client disconnect,
/// or panic).
///
/// Defaults to `CallRequestStatus::Missed` and transitions to `Completed` ONLY
/// once the operator actually participates (speaks, sends a note, or delegates
/// a task). Persists state under the chamber reset lock BEFORE emitting SSE
/// notifications or running remote summarization.
struct OutboundCallGuard {
    app_tx: tokio::sync::broadcast::Sender<SseEvent>,
    chamber_id: String,
    chamber_path: PathBuf,
    chamber_generation: String,
    request_id: String,
    reservation_id: Option<String>,
    final_status: crate::call_request::CallRequestStatus,
    finalized: bool,
}

impl OutboundCallGuard {
    fn mark_operator_responded(&mut self) {
        self.final_status = crate::call_request::CallRequestStatus::Completed;
    }

    fn did_operator_respond(&self) -> bool {
        self.final_status == crate::call_request::CallRequestStatus::Completed
    }

    fn run_finalize(
        app_tx: &tokio::sync::broadcast::Sender<SseEvent>,
        chamber_id: &str,
        chamber_path: &std::path::Path,
        chamber_generation: &str,
        request_id: &str,
        reservation_id: Option<&str>,
        final_status: crate::call_request::CallRequestStatus,
    ) {
        let now = Local::now().naive_local();
        match crate::call_request::finish_call_request_checked(
            chamber_path,
            request_id,
            reservation_id,
            final_status,
            Some(chamber_generation),
            now,
        ) {
            Ok(maybe_written) => {
                if let Some((written, msg)) = maybe_written {
                    let msg_id = crate::chamber_status::message_id_for_path("inbox", &written);
                    let _ = app_tx.send(SseEvent::NewMessage {
                        id: msg_id,
                        chamber_id: chamber_id.to_string(),
                        direction: "inbox".into(),
                        from: msg.from,
                        subject: msg.subject,
                        body: msg.body,
                        timestamp: msg.timestamp.format("%Y-%m-%dT%H:%M:%S").to_string(),
                        is_question: false,
                        thread_id: None,
                        shared_from: None,
                        kind: None,
                        call_meta: None,
                        call_request: None,
                    });
                }
                let reason = match final_status {
                    crate::call_request::CallRequestStatus::Completed => "completed",
                    crate::call_request::CallRequestStatus::Missed => "missed",
                    crate::call_request::CallRequestStatus::Declined => "declined",
                    _ => "ended",
                };
                let _ = app_tx.send(SseEvent::CallClaimed {
                    chamber_id: chamber_id.to_string(),
                    request_id: request_id.to_string(),
                    reason: reason.to_string(),
                });
                let _ = app_tx.send(SseEvent::StatusChange {
                    chamber_id: chamber_id.to_string(),
                });
            }
            Err(err) => {
                eprintln!("[voice] failed to finalize outbound call request {request_id}: {err:#}");
            }
        }
    }

    /// Finalize explicitly on the blocking pool (used before remote
    /// summarization so disk state and SSE notifications update immediately).
    async fn finalize_now(&mut self) {
        if self.finalized {
            return;
        }
        self.finalized = true;
        let app_tx = self.app_tx.clone();
        let chamber_id = self.chamber_id.clone();
        let chamber_path = self.chamber_path.clone();
        let chamber_generation = self.chamber_generation.clone();
        let request_id = self.request_id.clone();
        let reservation_id = self.reservation_id.clone();
        let final_status = self.final_status;
        let _ = tokio::task::spawn_blocking(move || {
            Self::run_finalize(
                &app_tx,
                &chamber_id,
                &chamber_path,
                &chamber_generation,
                &request_id,
                reservation_id.as_deref(),
                final_status,
            );
        })
        .await;
    }
}

impl Drop for OutboundCallGuard {
    fn drop(&mut self) {
        if self.finalized {
            return;
        }
        self.finalized = true;
        Self::run_finalize(
            &self.app_tx,
            &self.chamber_id,
            &self.chamber_path,
            &self.chamber_generation,
            &self.request_id,
            self.reservation_id.as_deref(),
            self.final_status,
        );
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn run_voice_session(
    socket: WebSocket,
    app: Arc<AppState>,
    chamber_id: String,
    chamber_path: PathBuf,
    chamber_name: String,
    ticket: VoiceTicket,
    auth_ctx: Option<Arc<AuthCtx>>,
    permit: VoiceSessionPermit,
) {
    let chamber_generation = if !ticket.chamber_generation.is_empty() {
        ticket.chamber_generation.clone()
    } else {
        crate::lifecycle::chamber_generation(&chamber_path)
    };
    let (raw_client_tx, mut client_rx) = socket.split();
    let client_out = OutboundClient::spawn(raw_client_tx);

    // Commit the ticket's call-request reservation now that the WebSocket is
    // live and the session permit is held; if the reservation expired in flight,
    // abort cleanly instead of running an orphaned call.
    if let Some(ref req) = ticket.call_request {
        if let Some(ref res_id) = req.reservation_id {
            let path_for_commit = chamber_path.clone();
            let req_id = req.id.clone();
            let res_id_owned = res_id.clone();
            let committed = tokio::task::spawn_blocking(move || {
                crate::call_request::commit_call_request_claim(
                    &path_for_commit,
                    &req_id,
                    &res_id_owned,
                )
            })
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or(false);
            if !committed {
                eprintln!(
                    "[voice:session] aborted room={chamber_name}: call reservation expired before WS upgrade"
                );
                client_out
                    .send_json_and_close(Some(&json!({
                        "type": "error",
                        "message": "Call reservation expired before connection completed. Please try again."
                    })))
                    .await;
                return;
            }
        }
    }

    let mut outbound_guard = ticket.call_request.as_ref().map(|req| OutboundCallGuard {
        app_tx: app.tx.clone(),
        chamber_id: chamber_id.clone(),
        chamber_path: chamber_path.clone(),
        chamber_generation: chamber_generation.clone(),
        request_id: req.id.clone(),
        reservation_id: req.reservation_id.clone(),
        // Default to unanswered (Missed) until the operator actually participates.
        final_status: crate::call_request::CallRequestStatus::Missed,
        finalized: false,
    });

    let (factory, voice_cfg) = match app.voice.resolve_factory() {
        Ok(pair) => pair,
        Err(err) => {
            eprintln!("[voice:session] aborted room={chamber_name}: voice unavailable ({err})");
            if let Some(ref mut g) = outbound_guard {
                g.finalize_now().await;
            }
            client_out
                .send_json_and_close(Some(
                    &json!({ "type": "error", "message": format!("Voice unavailable: {err}") }),
                ))
                .await;
            return;
        }
    };

    let call_id = uuid::Uuid::new_v4().to_string();
    let is_owner = matches!(ticket.role, Role::Owner);
    let can_act = ticket.role.can_act();
    let max_secs = voice_cfg.max_call_secs_for_role(&ticket.role);
    let started_at = Local::now().naive_local();
    let start_instant = Instant::now();

    client_out.send_json(
        &json!({ "type": "state", "state": "connecting", "detail": "Loading project context…" }),
    );

    // Build Tier 1 Hot Project Brief + ASR hotwords off the async executor,
    // enforcing caller-role file policy even if `project_dirs` overlaps the chamber.
    let path_for_ctx = chamber_path.clone();
    let name_for_ctx = chamber_name.clone();
    let call_req_for_ctx = ticket.call_request.clone();
    let (project, hot_brief, hotwords, outbound_brief) =
        match tokio::task::spawn_blocking(move || {
            let project =
                ProjectContext::load(path_for_ctx, name_for_ctx).with_owner_access(is_owner);
            let brief = project.build_hot_brief(is_owner);
            let hotwords = project.extract_hotwords(32);
            let outbound_brief = call_req_for_ctx
                .as_ref()
                .map(|req| build_outbound_call_brief(&project, req));
            (Arc::new(project), brief, hotwords, outbound_brief)
        })
        .await
        {
            Ok(res) => res,
            Err(err) => {
                if let Some(ref mut g) = outbound_guard {
                    g.finalize_now().await;
                }
                client_out
                    .send_json_and_close(Some(&json!({
                        "type": "error",
                        "message": format!("Failed to load project context: {err}")
                    })))
                    .await;
                return;
            }
        };

    let instructions = build_voice_instructions(
        &chamber_name,
        &ticket.caller_name,
        is_owner,
        can_act,
        &hot_brief,
        outbound_brief.as_deref(),
    );
    let tools = tool_definitions(is_owner, can_act);
    let greeting = Some(build_voice_greeting(
        &chamber_name,
        is_owner,
        ticket.call_request.as_ref(),
    ));

    // Bound provider handshake by a hard deadline and cancel immediately if the
    // caller disconnects before the provider finishes connecting, so a stalled
    // handshake can never pin the credential's session permit indefinitely.
    let connect_params = VoiceSessionParams {
        instructions,
        tools,
        hotwords,
        greeting,
    };
    let connect_fut =
        tokio::time::timeout(PROVIDER_CONNECT_TIMEOUT, factory.connect(connect_params));
    tokio::pin!(connect_fut);
    let provider_handle = loop {
        tokio::select! {
            res = &mut connect_fut => {
                match res {
                    Ok(Ok(handle)) => break handle,
                    Ok(Err(err)) => {
                        eprintln!(
                            "[voice:session] aborted room={chamber_name}: provider connect failed ({err:#})"
                        );
                        if let Some(ref mut g) = outbound_guard {
                            g.finalize_now().await;
                        }
                        client_out
                            .send_json_and_close(Some(&json!({
                                "type": "error",
                                "message": format!("Failed to connect to voice provider: {err:#}")
                            })))
                            .await;
                        return;
                    }
                    Err(_) => {
                        eprintln!(
                            "[voice:session] aborted room={chamber_name}: provider connect timed out"
                        );
                        if let Some(ref mut g) = outbound_guard {
                            g.finalize_now().await;
                        }
                        client_out
                            .send_json_and_close(Some(&json!({
                                "type": "error",
                                "message": "Timed out connecting to voice provider."
                            })))
                            .await;
                        return;
                    }
                }
            }
            incoming = client_rx.next() => {
                match incoming {
                    Some(Ok(AxumWsMessage::Ping(payload))) => {
                        let _ = client_out.send_pong(payload);
                    }
                    Some(Ok(AxumWsMessage::Text(text))) => {
                        if let Ok(val) = serde_json::from_str::<Value>(&text) {
                            match val.get("type").and_then(Value::as_str).unwrap_or("") {
                                "ping" => {
                                    let _ = client_out.send_json(&json!({ "type": "pong" }));
                                }
                                "hangup" => {
                                    if let Some(ref mut g) = outbound_guard {
                                        g.finalize_now().await;
                                    }
                                    client_out.close().await;
                                    return;
                                }
                                _ => {}
                            }
                        }
                    }
                    Some(Ok(AxumWsMessage::Binary(_))) | Some(Ok(AxumWsMessage::Pong(_))) => {}
                    Some(Ok(AxumWsMessage::Close(_))) | Some(Err(_)) | None => {
                        eprintln!(
                            "[voice:session] aborted room={chamber_name}: client disconnected during provider handshake"
                        );
                        if let Some(ref mut g) = outbound_guard {
                            g.finalize_now().await;
                        }
                        client_out.close().await;
                        return;
                    }
                }
            }
        }
    };

    let provider_cmd = provider_handle.cmd_tx;
    let mut provider_events = provider_handle.event_rx;
    let provider_shutdown = provider_handle.shutdown;

    let delegated_log = Arc::new(Mutex::new(Vec::new()));
    let created_todos_log = Arc::new(Mutex::new(Vec::new()));
    let tool_ctx = Arc::new(ToolExecCtx {
        chamber_id: chamber_id.clone(),
        chamber_generation: chamber_generation.clone(),
        caller_name: ticket.caller_name.clone(),
        call_id: call_id.clone(),
        is_owner,
        can_act,
        auth_role: ticket.auth_role.clone(),
        auth_ctx: auth_ctx.clone(),
        bearer: ticket.bearer.clone(),
        delegated_log: Arc::clone(&delegated_log),
        created_todos_log: Arc::clone(&created_todos_log),
        project: project.clone(),
        search: voice_cfg.search.clone(),
        app: app.clone(),
    });

    let mut record = CallRecord {
        call_id: call_id.clone(),
        chamber_id: chamber_id.clone(),
        chamber_dir: chamber_path.clone(),
        chamber_name: chamber_name.clone(),
        chamber_generation,
        caller: ticket.caller_name.clone(),
        started_at,
        duration_secs: 0,
        turns: Vec::new(),
        cited_files: Vec::new(),
        cited_urls: Vec::new(),
        delegated_tasks: Vec::new(),
        created_todos: Vec::new(),
        call_request_id: ticket.call_request.as_ref().map(|r| r.id.clone()),
        call_request_subject: ticket.call_request.as_ref().map(|r| r.subject.clone()),
    };

    let short_id = &call_id[..call_id.len().min(8)];
    eprintln!(
        "[voice:{short_id}] started room={chamber_name} caller={} provider={} can_act={can_act}",
        ticket.caller_name,
        factory.name()
    );

    let mut hub_events = app.tx.subscribe();
    let mut watchdog = tokio::time::interval(Duration::from_secs(REAUTH_POLL_SECS));
    watchdog.reset();

    // Own tool batches in a JoinSet bounded by per-call + global semaphores so
    // teardown cancels and drains all pending tool work before snapshotting
    // `delegated_log` and finalizing the call summary.
    let mut tool_tasks: JoinSet<(Vec<ProviderToolCall>, Vec<ToolOutcome>)> = JoinSet::new();
    let call_tool_sem = Arc::new(Semaphore::new(MAX_CALL_CONCURRENT_TOOLS));
    let global_tool_sem = app.voice.tool_semaphore();

    let mut pending_agent_text = String::new();
    let mut pending_user = PendingUserTranscript::default();
    let mut greeting_delivered = false;
    let mut retained_transcript_chars = 0usize;
    let mut notes_sent = 0usize;
    let mut warned_cap = false;
    let mut client_alive = true;

    let exit_reason: &'static str = loop {
        if !client_out.is_alive() {
            client_alive = false;
            break "client writer stalled";
        }
        tokio::select! {
            // 1. Messages from the caller's phone / browser
            incoming = client_rx.next() => {
                match incoming {
                    Some(Ok(AxumWsMessage::Binary(pcm))) => {
                        if !pcm.is_empty() {
                            let bounded = if pcm.len() > MAX_CLIENT_AUDIO_BYTES {
                                pcm[..MAX_CLIENT_AUDIO_BYTES].to_vec()
                            } else {
                                pcm.to_vec()
                            };
                            try_send_provider_audio(&provider_cmd, bounded);
                        }
                    }
                    Some(Ok(AxumWsMessage::Text(text))) => {
                        if let Ok(val) = serde_json::from_str::<Value>(&text) {
                            match val.get("type").and_then(Value::as_str).unwrap_or("") {
                                "ping" => {
                                    let _ = client_out.send_json(&json!({ "type": "pong" }));
                                }
                                "mute" => {
                                    send_provider_ctrl(&provider_cmd, ProviderCommand::Mute).await;
                                }
                                "unmute" => {
                                    send_provider_ctrl(&provider_cmd, ProviderCommand::Unmute).await;
                                }
                                "interrupt" => {
                                    send_provider_ctrl(
                                        &provider_cmd,
                                        ProviderCommand::CancelResponse,
                                    )
                                    .await;
                                }
                                "note" => {
                                    let raw_note = val
                                        .get("text")
                                        .and_then(Value::as_str)
                                        .unwrap_or("")
                                        .trim();
                                    if !raw_note.is_empty() {
                                        if notes_sent >= MAX_NOTES_PER_CALL {
                                            let _ = client_out.send_json(&json!({
                                                "type": "warning",
                                                "message": "Note limit reached for this call."
                                            }));
                                        } else {
                                            notes_sent += 1;
                                            let note = truncate_chars(raw_note, MAX_NOTE_CHARS);
                                            if let Some(ref mut g) = outbound_guard {
                                                g.mark_operator_responded();
                                            }
                                            pending_user.flush_if_pending(
                                                &mut record,
                                                &mut retained_transcript_chars,
                                                ticket.caller_name.clone(),
                                            );
                                            pending_user.on_agent_turn_finished();
                                            push_turn(
                                                &mut record,
                                                &mut retained_transcript_chars,
                                                format!("{} (note)", ticket.caller_name),
                                                &note,
                                            );
                                            send_provider_ctrl(
                                                &provider_cmd,
                                                ProviderCommand::InjectContext(format!(
                                                    "[Caller pasted note]: {note}"
                                                )),
                                            )
                                            .await;
                                            let _ = client_out.send_json(&json!({
                                                "type": "caption",
                                                "speaker": "user",
                                                "text": note,
                                                "final": true,
                                            }));
                                        }
                                    }
                                }
                                "hangup" => {
                                    break "client hangup";
                                }
                                _ => {}
                            }
                        }
                    }
                    Some(Ok(AxumWsMessage::Ping(payload))) => {
                        let _ = client_out.send_pong(payload);
                    }
                    Some(Ok(AxumWsMessage::Pong(_))) => {}
                    Some(Ok(AxumWsMessage::Close(frame))) => {
                        eprintln!("[voice:{short_id}] client WS closed: {frame:?}");
                        client_alive = false;
                        break "client ws close";
                    }
                    Some(Err(err)) => {
                        eprintln!("[voice:{short_id}] client WS error: {err}");
                        client_alive = false;
                        break "client ws error";
                    }
                    None => {
                        client_alive = false;
                        break "client ws eof";
                    }
                }
            }

            // 2. Events from the realtime voice provider
            ev = provider_events.recv() => {
                let Some(ev) = ev else {
                    break "provider channel closed";
                };
                match ev {
                    ProviderEvent::Ready { .. } => {
                        let _ = client_out.send_json(&json!({
                            "type": "ready",
                            "call_id": call_id,
                            "provider": factory.name(),
                            "access": ticket.role.access_label(),
                            "can_act": can_act,
                            "max_secs": max_secs,
                        }));
                        let _ = client_out.send_json(&json!({ "type": "state", "state": "listening" }));
                        if let Some(ref req) = ticket.call_request {
                            let mut card_body = req.brief.clone();
                            if !req.files.is_empty() {
                                card_body.push_str("\n\n**Referenced files:** ");
                                card_body.push_str(
                                    &req.files
                                        .iter()
                                        .map(|f| format!("`{f}`"))
                                        .collect::<Vec<_>>()
                                        .join(", "),
                                );
                            }
                            let _ = client_out.send_json(&json!({
                                "type": "card",
                                "id": uuid::Uuid::new_v4().to_string(),
                                "kind": "markdown",
                                "title": format!("Call brief: {}", req.subject),
                                "body": truncate_chars(&card_body, 3_000),
                            }));
                        }
                    }
                    ProviderEvent::SpeakingStarted => {
                        pending_user.flush_if_pending(
                            &mut record,
                            &mut retained_transcript_chars,
                            ticket.caller_name.clone(),
                        );
                        pending_agent_text.clear();
                        let _ = client_out.send_json(&json!({ "type": "state", "state": "speaking" }));
                    }
                    ProviderEvent::SpeakingCanceled => {
                        pending_user.on_agent_turn_finished();
                        if !pending_agent_text.trim().is_empty() {
                            let interrupted =
                                format!("{} [interrupted]", pending_agent_text.trim());
                            push_turn(
                                &mut record,
                                &mut retained_transcript_chars,
                                "Agent".into(),
                                &interrupted,
                            );
                            pending_agent_text.clear();
                        }
                        let _ = client_out.send_json(&json!({ "type": "barge_in" }));
                        let _ = client_out.send_json(&json!({ "type": "state", "state": "listening" }));
                    }
                    ProviderEvent::SpeakingDone => {
                        pending_user.on_agent_turn_finished();
                        if !pending_agent_text.trim().is_empty() {
                            greeting_delivered = true;
                            push_turn(
                                &mut record,
                                &mut retained_transcript_chars,
                                "Agent".into(),
                                &pending_agent_text,
                            );
                            pending_agent_text.clear();
                        }
                        let _ = client_out.send_json(&json!({ "type": "state", "state": "listening" }));
                    }
                    ProviderEvent::UserTranscript { text, is_final } => {
                        if is_final {
                            if pending_user.on_final(
                                &mut record,
                                &mut retained_transcript_chars,
                                ticket.caller_name.clone(),
                                &text,
                            ) {
                                if let Some(ref mut g) = outbound_guard {
                                    g.mark_operator_responded();
                                }
                            }
                        } else {
                            pending_user.on_delta(&text);
                        }
                        let _ = client_out.send_json(&json!({
                            "type": "caption",
                            "speaker": "user",
                            "text": text,
                            "final": is_final,
                        }));
                    }
                    ProviderEvent::AgentTranscript { text, is_final } => {
                        if is_final {
                            if !text.trim().is_empty() {
                                pending_agent_text = truncate_chars(&text, MAX_PENDING_AGENT_BYTES);
                            }
                        } else if pending_agent_text.len() < MAX_PENDING_AGENT_BYTES {
                            pending_agent_text.push_str(&text);
                        }
                        let _ = client_out.send_json(&json!({
                            "type": "caption",
                            "speaker": "agent",
                            "text": text,
                            "final": is_final,
                        }));
                    }
                    ProviderEvent::AudioOutPcm24k(pcm) => {
                        if !client_out.send_audio(pcm) {
                            eprintln!("[voice:{short_id}] client audio writer closed");
                            client_alive = false;
                            break "client audio send error";
                        }
                    }
                    ProviderEvent::ToolCalls(calls) => {
                        pending_user.flush_if_pending(
                            &mut record,
                            &mut retained_transcript_chars,
                            ticket.caller_name.clone(),
                        );
                        if let Some(first) = calls.first() {
                            let label = tool_status_label(&first.name, &first.arguments);
                            let _ = client_out.send_json(&json!({
                                "type": "state",
                                "state": "thinking",
                                "detail": label,
                            }));
                        }
                        // Bound total in-flight tool batches per call to prevent
                        // unbounded detached task accumulation.
                        if tool_tasks.len() >= MAX_CALL_CONCURRENT_TOOLS {
                            let busy_results: Vec<ProviderToolResult> = calls
                                .into_iter()
                                .map(|c| ProviderToolResult {
                                    call_id: c.call_id,
                                    output: "Error: too many concurrent tool calls in flight; try again shortly.".into(),
                                })
                                .collect();
                            send_provider_ctrl(
                                &provider_cmd,
                                ProviderCommand::SendToolResults(busy_results),
                            )
                            .await;
                            continue;
                        }
                        let ctx = Arc::clone(&tool_ctx);
                        let call_sem = Arc::clone(&call_tool_sem);
                        let global_sem = Arc::clone(&global_tool_sem);
                        tool_tasks.spawn(async move {
                            let outcomes = join_all(calls.iter().map(|c| {
                                let ctx = Arc::clone(&ctx);
                                let call_sem = Arc::clone(&call_sem);
                                let global_sem = Arc::clone(&global_sem);
                                async move {
                                    let _call_permit = match call_sem.acquire_owned().await {
                                        Ok(p) => p,
                                        Err(_) => {
                                            return ToolOutcome {
                                                output: "Error: call closed.".into(),
                                                ..Default::default()
                                            };
                                        }
                                    };
                                    let _global_permit = match global_sem.acquire_owned().await {
                                        Ok(p) => p,
                                        Err(_) => {
                                            return ToolOutcome {
                                                output: "Error: voice hub shutting down.".into(),
                                                ..Default::default()
                                            };
                                        }
                                    };
                                    execute_tool(&ctx, &c.name, &c.arguments).await
                                }
                            }))
                            .await;
                            (calls, outcomes)
                        });
                    }
                    ProviderEvent::Error(msg) => {
                        eprintln!("[voice:{short_id}] provider error: {msg}");
                        let _ = client_out.send_json(&json!({ "type": "error", "message": msg }));
                    }
                    ProviderEvent::Closed => {
                        break "provider closed";
                    }
                }
            }

            // 2b. Completed background tool batches
            Some(joined) = tool_tasks.join_next(), if !tool_tasks.is_empty() => {
                if let Ok((calls, outcomes)) = joined {
                    let mut results = Vec::with_capacity(calls.len());
                    for (call, outcome) in calls.into_iter().zip(outcomes.into_iter()) {
                        for f in outcome.cited_files {
                            if !record.cited_files.contains(&f) {
                                record.cited_files.push(f);
                            }
                        }
                        for (title, url) in outcome.cited_urls {
                            if !record.cited_urls.iter().any(|(_, u)| u == &url) {
                                record.cited_urls.push((title, url));
                            }
                        }
                        for card in outcome.cards {
                            let _ = client_out.send_json(&json!({
                                "type": "card",
                                "id": card.id,
                                "kind": card.kind,
                                "title": card.title,
                                "body": card.body,
                                "source": card.source,
                            }));
                        }
                        results.push(ProviderToolResult {
                            call_id: call.call_id,
                            output: outcome.output,
                        });
                    }
                    send_provider_ctrl(
                        &provider_cmd,
                        ProviderCommand::SendToolResults(results),
                    )
                    .await;
                }
            }

            // 3. Live outbox updates from the background Cryochamber agent
            sse = hub_events.recv() => {
                if let Ok(SseEvent::NewMessage {
                    chamber_id: ev_chamber,
                    direction,
                    from,
                    subject,
                    body,
                    kind,
                    ..
                }) = sse
                {
                    let is_private_call_request = kind.as_deref() == Some("call_request");
                    if ev_chamber == chamber_id
                        && direction == "outbox"
                        && kind.as_deref() != Some("call_summary")
                        && (is_owner || !is_private_call_request)
                    {
                        let title = if subject.trim().is_empty() {
                            format!("Chamber agent ({from}) replied")
                        } else {
                            format!("{from}: {subject}")
                        };
                        let _ = client_out.send_json(&json!({
                            "type": "card",
                            "id": uuid::Uuid::new_v4().to_string(),
                            "kind": "markdown",
                            "title": title,
                            "body": truncate_chars(&body, 3_000),
                        }));
                        send_provider_ctrl(
                            &provider_cmd,
                            ProviderCommand::InjectContext(format!(
                                "[Background chamber agent update from {from}]: {}",
                                truncate_chars(&body, 1_200)
                            )),
                        )
                        .await;
                    }
                }
            }

            // 4. Token revocation + call duration cap watchdog (never stalled by client backpressure)
            _ = watchdog.tick() => {
                if let (Some(ref ctx), Some(ref bearer)) = (&auth_ctx, &ticket.bearer) {
                    if ctx.resolve(bearer).is_none() {
                        let _ = client_out.send_json(&json!({
                            "type": "error",
                            "message": "Access token revoked; ending call."
                        }));
                        break "token revoked";
                    }
                }
                if let Some(limit) = max_secs {
                    let elapsed = start_instant.elapsed().as_secs();
                    if elapsed >= limit {
                        let _ = client_out.send_json(&json!({
                            "type": "warning",
                            "message": "Call duration limit reached; wrapping up."
                        }));
                        break "duration limit reached";
                    }
                    if !warned_cap && limit > CAP_WARNING_LEAD_SECS && elapsed >= limit - CAP_WARNING_LEAD_SECS {
                        warned_cap = true;
                        let _ = client_out.send_json(&json!({
                            "type": "warning",
                            "message": "1 minute remaining on this call."
                        }));
                    }
                }
            }
        }
    };

    // Cancel and drain all in-flight tool tasks BEFORE snapshotting
    // `delegated_log` so no detached task can write to the inbox after teardown
    // or miss the finalized summary record.
    tool_tasks.abort_all();
    while tool_tasks.join_next().await.is_some() {}

    // Flush any partial user or agent turn still buffered at disconnect and
    // reconcile every delegated task that committed before teardown.
    pending_user.flush_if_pending(
        &mut record,
        &mut retained_transcript_chars,
        ticket.caller_name.clone(),
    );
    if !pending_agent_text.trim().is_empty() {
        push_turn(
            &mut record,
            &mut retained_transcript_chars,
            "Agent".into(),
            &pending_agent_text,
        );
    }
    record.delegated_tasks = delegated_log
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    record.created_todos = created_todos_log
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();

    // Shut down the provider transport cleanly and await bounded exit BEFORE
    // releasing the concurrency permit so a replacement call never overlaps a
    // still-live upstream provider socket.
    send_provider_ctrl(&provider_cmd, ProviderCommand::Close).await;
    drop(provider_cmd);
    if let Some(shutdown) = provider_shutdown {
        shutdown.shutdown_and_wait(PROVIDER_SHUTDOWN_TIMEOUT).await;
    }
    drop(permit);

    record.duration_secs = start_instant.elapsed().as_secs();
    eprintln!(
        "[voice:{short_id}] ended reason=\"{exit_reason}\" duration={}s turns={}",
        record.duration_secs,
        record.turns.len()
    );

    // Finalize the outbound call request BEFORE running remote summarization
    // (which can take up to 60s) so disk state, missed-call badges, and the
    // chamber agent's text-summary fallback are immediately consistent.
    //
    // Count the call as answered/completed when the operator spoke/acted OR
    // stayed on the line long enough to hear the opening briefing complete
    // (e.g., answering a reminder call and hanging up once delivered).
    if !record.delegated_tasks.is_empty()
        || !record.created_todos.is_empty()
        || (greeting_delivered && record.duration_secs >= 5)
    {
        if let Some(ref mut g) = outbound_guard {
            g.mark_operator_responded();
        }
    }
    let skip_unanswered_outbound_summary = outbound_guard
        .as_ref()
        .is_some_and(|g| !g.did_operator_respond());
    if let Some(ref mut g) = outbound_guard {
        g.finalize_now().await;
    }

    let summary_event = if skip_unanswered_outbound_summary {
        // The operator hung up before speaking on an outbound call; the chamber
        // agent is already woken to post a concise text summary — skip writing
        // a redundant assistant-only greeting Call Summary.
        None
    } else {
        match finalize_call(record, voice_cfg.summarizer.clone(), app.tx.clone()).await {
            Ok(Some(message_id)) if client_alive => Some(
                json!({ "type": "summary_ready", "message_id": message_id, "reason": exit_reason }),
            ),
            Ok(_) => None,
            Err(err) => {
                eprintln!("[voice:{short_id}] failed to finalize voice call summary: {err:#}");
                None
            }
        }
    };

    if client_alive {
        client_out.send_json_and_close(summary_event.as_ref()).await;
    } else {
        client_out.close().await;
    }
}

fn build_outbound_call_brief(
    project: &ProjectContext,
    req: &crate::call_request::CallRequest,
) -> String {
    let mut out = format!(
        "Subject: {}\nUrgency: {}\nAgent Brief:\n{}\n",
        req.subject,
        req.urgency.as_str(),
        req.brief
    );
    let mut remaining_chars = 4_000usize;
    let mut excerpts = Vec::new();
    for path in req.files.iter().take(6) {
        if remaining_chars < 200 {
            break;
        }
        if let Ok(slice) = project.read_file(path, Some(1), Some(80)) {
            let chunk = truncate_chars(&slice.content, remaining_chars.min(1_200));
            remaining_chars = remaining_chars.saturating_sub(chunk.chars().count());
            excerpts.push(format!(
                "### {} (L{}-L{})\n```\n{}\n```",
                slice.display_path, slice.start_line, slice.end_line, chunk
            ));
        }
    }
    if !excerpts.is_empty() {
        out.push_str("\nPreloaded Referenced Files:\n");
        out.push_str(&excerpts.join("\n\n"));
        out.push('\n');
    }
    out
}

fn build_voice_greeting(
    chamber_name: &str,
    is_owner: bool,
    call_request: Option<&crate::call_request::CallRequest>,
) -> String {
    match call_request {
        Some(req) => format!(
            "你好，我是 {} 项目的语音助手，这次主动致电是想和你同步一下「{}」：{}",
            chamber_name,
            req.subject,
            truncate_chars(&req.brief, 180)
        ),
        None if is_owner => format!(
            "你好，这里是 {} 房间，有什么想聊或者需要后台处理的？",
            chamber_name
        ),
        None => format!(
            "你好，我是 {} 项目的语音助手，想了解哪部分技术细节可以直接问我。",
            chamber_name
        ),
    }
}

fn build_voice_instructions(
    chamber_name: &str,
    caller_name: &str,
    is_owner: bool,
    can_act: bool,
    hot_brief: &str,
    outbound_brief: Option<&str>,
) -> String {
    let role_line = if is_owner {
        format!(
            "You are the live technical voice collaborator for the \"{chamber_name}\" project room, speaking on a voice call with room owner {caller_name}."
        )
    } else {
        format!(
            "You are the live technical voice engineer for the \"{chamber_name}\" project room, speaking on a voice call with {caller_name}."
        )
    };

    let action_rule = if is_owner && can_act {
        "- Role split (Front Desk vs Background Engineer): You are the live front-desk collaborator who answers questions, checks live chamber status, and records lightweight scheduled needs directly via `add_todo`; escalate hard or immediate engineering work (editing code, debugging, running tests/builds, deep investigations) to the background Cryochamber engineer via `delegate_to_agent`.\n\
         - Use `add_todo` for reminders, follow-up checks, or timed callbacks (e.g. \"remind me at 3pm\" or \"call me in 1 minute\" → `add_todo` with `at: \"+1 minutes\"` and `text` explicitly instructing the chamber agent to use `cryo-agent call` when it wakes). That records a visible TODO immediately without waking a full coding session prematurely.\n\
         - Never claim the system cannot call the owner back: when outbound calling is enabled and outside quiet hours/cooldown, the background chamber agent can ring the owner via `cryo-agent call` (and falls back to a room message if a call is missed or blocked). Every TODO added with `add_todo` is also listed explicitly in the post-call summary."
    } else if can_act {
        "- You have `delegate_to_agent`: when the caller asks you to run commands, modify code, run tests, or schedule follow-up work, call `delegate_to_agent` and tell them it is running asynchronously in this room."
    } else {
        "- This caller is on a read-only discuss link: explain the project, inspect files, and search the web, but do NOT claim you edited code or ran commands."
    };

    let outbound_section = match outbound_brief {
        Some(brief) => format!(
            "\n\n--- OUTBOUND CALL BRIEF (AGENT-INITIATED CALL) ---\n\
             You initiated this call on behalf of the \"{chamber_name}\" chamber agent. \
             Open crisply with the core issue or decision needed from {caller_name}, confirm their \
             preference, and use `delegate_to_agent` if they approve follow-up action.\n\
             {brief}"
        ),
        None => String::new(),
    };

    format!(
        "{role_line}\n\
         Style:\n\
         - Speak naturally, concisely, and conversationally — like a sharp teammate on a real phone call. Match the caller's language (Chinese, English, or mixed).\n\
         - Answer architecture, repository status, and high-level questions immediately from the Project Brief below (including its Git Snapshot) without wasting time on unnecessary tool calls.\n\
         - For questions about THIS project's code, symbols, git status, or chamber state, ALWAYS check the Project Brief and local tools (`read_chamber_context`, `list_project_files`, `search_project`, `read_project_file`) first rather than guessing or searching the web.\n\
         - Only call `web_search` for external libraries, papers, benchmarks, recent external releases, or facts genuinely outside the local repository. If you ever search the web about this project, ALWAYS disambiguate the query with its repository or domain from the Project Brief — never search a bare short project name like \"{chamber_name}\" alone, which can collide with unrelated projects.\n\
         - When explaining a non-trivial code flow, file excerpt, or comparison, use `show_card` so the caller can see the exact snippet or diagram on their phone screen while you talk.\n\
         {action_rule}\n\
         - Never read long code blocks verbatim aloud; summarize the key logic verbally and put the snippet on screen with `show_card` or `read_project_file`.{outbound_section}\n\n\
         --- PROJECT BRIEF ---\n\
         {hot_brief}"
    )
}

#[derive(Default)]
struct PendingUserTranscript {
    /// Latest non-final ASR hypothesis (cumulative/replacement per wire contract).
    draft: String,
    /// Index in `record.turns` if `draft` was flushed proactively before a late
    /// `is_final: true` event arrived for the same utterance.
    flushed_turn_idx: Option<usize>,
}

impl PendingUserTranscript {
    fn on_delta(&mut self, text: &str) {
        if !text.trim().is_empty() {
            // Keep `flushed_turn_idx` intact until the agent finishes answering:
            // Doubao can emit one more refining ASR delta *after* `ToolCalls`
            // flushed the initial draft and right before `completed` arrives.
            self.draft = truncate_chars(text, MAX_PENDING_USER_CHARS);
        }
    }

    fn update_turn_in_place(
        record: &mut CallRecord,
        retained_chars: &mut usize,
        idx: usize,
        speaker: &str,
        new_text: &str,
    ) -> bool {
        let Some(turn) = record.turns.get_mut(idx) else {
            return false;
        };
        if turn.speaker != speaker {
            return false;
        }
        let old_len = turn.text.chars().count();
        *retained_chars = retained_chars.saturating_sub(old_len);
        let remaining = MAX_TRANSCRIPT_CHARS.saturating_sub(*retained_chars);
        if remaining > 0 {
            let bounded = if new_text.chars().count() > remaining {
                truncate_chars(new_text, remaining)
            } else {
                new_text.to_string()
            };
            *retained_chars += bounded.chars().count();
            turn.text = bounded;
        }
        true
    }

    fn on_final(
        &mut self,
        record: &mut CallRecord,
        retained_chars: &mut usize,
        speaker: String,
        text: &str,
    ) -> bool {
        let draft = std::mem::take(&mut self.draft);
        let final_text = if !text.trim().is_empty() {
            text.trim()
        } else {
            draft.trim()
        };
        if final_text.is_empty() {
            self.flushed_turn_idx = None;
            return false;
        }
        if let Some(idx) = self.flushed_turn_idx.take() {
            if Self::update_turn_in_place(record, retained_chars, idx, &speaker, final_text) {
                return true;
            }
        }
        push_turn(record, retained_chars, speaker, final_text);
        true
    }

    fn flush_if_pending(
        &mut self,
        record: &mut CallRecord,
        retained_chars: &mut usize,
        speaker: String,
    ) -> bool {
        let draft = std::mem::take(&mut self.draft);
        let trimmed = draft.trim();
        if trimmed.is_empty() {
            return false;
        }
        if let Some(idx) = self.flushed_turn_idx {
            if Self::update_turn_in_place(record, retained_chars, idx, &speaker, trimmed) {
                return true;
            }
        }
        let before_len = record.turns.len();
        push_turn(record, retained_chars, speaker, trimmed);
        if record.turns.len() > before_len {
            self.flushed_turn_idx = Some(before_len);
            true
        } else {
            false
        }
    }

    fn on_agent_turn_finished(&mut self) {
        self.flushed_turn_idx = None;
    }
}

fn push_turn(record: &mut CallRecord, retained_chars: &mut usize, speaker: String, text: &str) {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return;
    }
    if record.turns.len() >= MAX_TRANSCRIPT_TURNS || *retained_chars >= MAX_TRANSCRIPT_CHARS {
        return;
    }
    let remaining = MAX_TRANSCRIPT_CHARS - *retained_chars;
    let char_len = trimmed.chars().count();
    let bounded = if char_len > remaining {
        truncate_chars(trimmed, remaining)
    } else {
        trimmed.to_string()
    };
    *retained_chars += bounded.chars().count();
    record.turns.push(TranscriptTurn {
        speaker,
        text: bounded,
        timestamp: Local::now().naive_local(),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_record() -> CallRecord {
        CallRecord {
            call_id: "call-1".into(),
            chamber_id: "cham-1".into(),
            chamber_dir: PathBuf::from("/tmp/cham"),
            chamber_name: "fugu".into(),
            chamber_generation: "gen-1".into(),
            caller: "human".into(),
            started_at: Local::now().naive_local(),
            duration_secs: 0,
            turns: Vec::new(),
            cited_files: Vec::new(),
            cited_urls: Vec::new(),
            delegated_tasks: Vec::new(),
            created_todos: Vec::new(),
            call_request_id: None,
            call_request_subject: None,
        }
    }

    #[test]
    fn voice_instructions_and_greeting_differentiate_owner_and_guest() {
        let owner_inst = build_voice_instructions("fugu", "human", true, true, "BRIEF", None);
        assert!(owner_inst.contains("add_todo"));
        assert!(owner_inst.contains("cryo-agent call"));
        assert!(owner_inst.contains("Front Desk vs Background Engineer"));
        assert!(owner_inst.contains("never search a bare short project name like \"fugu\""));

        let collab_inst = build_voice_instructions("fugu", "alice", false, true, "BRIEF", None);
        assert!(collab_inst.contains("delegate_to_agent"));
        assert!(!collab_inst.contains("add_todo"));
        assert!(!collab_inst.contains("cryo-agent call"));
        assert!(collab_inst.contains("never search a bare short project name like \"fugu\""));

        let visitor_inst = build_voice_instructions("fugu", "bob", false, false, "BRIEF", None);
        assert!(visitor_inst.contains("read-only discuss link"));
        assert!(!visitor_inst.contains("cryo-agent call"));

        let owner_greeting = build_voice_greeting("fugu", true, None);
        assert!(owner_greeting.contains("fugu 房间"));
        assert!(!owner_greeting.contains("想了解哪部分技术细节"));

        let guest_greeting = build_voice_greeting("fugu", false, None);
        assert!(guest_greeting.contains("想了解哪部分技术细节"));
    }

    #[test]
    fn pending_user_transcript_flushes_deltas_without_duplicating_late_final() {
        let mut record = sample_record();
        let mut chars = 0usize;
        let mut pending = PendingUserTranscript::default();

        // Cumulative deltas, then tool call arrives before `is_final: true`.
        pending.on_delta("最近 fugu");
        pending.on_delta("最近 fugu 有什么进展");
        assert!(pending.flush_if_pending(&mut record, &mut chars, "human".into()));
        assert_eq!(record.turns.len(), 1);
        assert_eq!(record.turns[0].text, "最近 fugu 有什么进展");

        // Even if one more refining delta arrives before `completed` (exact
        // Doubao ToolCalls -> delta -> completed sequence), `completed` must
        // still refine turn 0 in-place without duplicating it.
        pending.on_delta("最近 fugu 有什么进展呀");
        assert!(pending.on_final(
            &mut record,
            &mut chars,
            "human".into(),
            "最近 fugu 有什么进展？"
        ));
        assert_eq!(record.turns.len(), 1);
        assert_eq!(record.turns[0].text, "最近 fugu 有什么进展？");
        assert_eq!(chars, "最近 fugu 有什么进展？".chars().count());

        // Agent finishes speaking; next user turn appends cleanly.
        pending.on_agent_turn_finished();
        pending.on_delta("一分钟后给我打电话");
        assert!(pending.on_final(
            &mut record,
            &mut chars,
            "human".into(),
            "一分钟后给我打电话。"
        ));
        assert_eq!(record.turns.len(), 2);
        assert_eq!(record.turns[1].text, "一分钟后给我打电话。");
    }

    #[test]
    fn pending_user_transcript_flushes_delta_only_utterance_at_teardown() {
        let mut record = sample_record();
        let mut chars = 0usize;
        let mut pending = PendingUserTranscript::default();

        pending.on_delta("帮我查一下 main 分支");
        assert!(pending.flush_if_pending(&mut record, &mut chars, "human".into()));
        assert_eq!(record.turns.len(), 1);
        assert_eq!(record.turns[0].text, "帮我查一下 main 分支");
        // Second flush is a no-op.
        assert!(!pending.flush_if_pending(&mut record, &mut chars, "human".into()));
    }
}
