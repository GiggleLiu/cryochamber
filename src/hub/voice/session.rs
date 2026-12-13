//! Active 1-on-1 voice call session orchestrator.
//!
//! Bridges a caller's WebSocket (`/api/chambers/{id}/voice`) to the active
//! [`crate::hub::voice::provider::VoiceProviderFactory`], executes local
//! project/web/delegation tools, pushes visual companion cards, listens for
//! live chamber-agent outbox replies, enforces call caps and token revocation,
//! and guarantees post-call transcript + summary finalization.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::ws::{Message as AxumWsMessage, WebSocket};
use chrono::Local;
use futures_util::future::join_all;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};

use crate::hub::auth::AuthCtx;
use crate::hub::state::{AppState, SseEvent};
use crate::hub::tokens::Role;
use crate::hub::voice::context::{truncate_chars, ProjectContext};
use crate::hub::voice::provider::{
    ProviderCommand, ProviderEvent, ProviderToolResult, VoiceSessionParams,
};
use crate::hub::voice::summary::{finalize_call, CallRecord, TranscriptTurn};
use crate::hub::voice::tools::{execute_tool, tool_definitions, tool_status_label, ToolExecCtx};
use crate::hub::voice::{VoiceSessionPermit, VoiceTicket};

const REAUTH_POLL_SECS: u64 = 15;
const CAP_WARNING_LEAD_SECS: u64 = 60;
const MAX_CLIENT_AUDIO_BYTES: usize = 32 * 1024;
const MAX_NOTE_CHARS: usize = 1_000;
const MAX_NOTES_PER_CALL: usize = 60;
const MAX_TRANSCRIPT_TURNS: usize = 250;
const MAX_TRANSCRIPT_CHARS: usize = 64_000;
const MAX_PENDING_AGENT_BYTES: usize = 16_000;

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
    let (mut client_tx, mut client_rx) = socket.split();

    let (factory, voice_cfg) = match app.voice.resolve_factory() {
        Ok(pair) => pair,
        Err(err) => {
            let _ = send_json(
                &mut client_tx,
                &json!({ "type": "error", "message": format!("Voice unavailable: {err}") }),
            )
            .await;
            let _ = client_tx.close().await;
            return;
        }
    };

    let call_id = uuid::Uuid::new_v4().to_string();
    let is_owner = matches!(ticket.role, Role::Owner);
    let can_act = ticket.role.can_act();
    let max_secs = voice_cfg.max_call_secs_for_role(&ticket.role);
    let started_at = Local::now().naive_local();
    let start_instant = Instant::now();

    let _ = send_json(
        &mut client_tx,
        &json!({ "type": "state", "state": "connecting", "detail": "Loading project context…" }),
    )
    .await;

    // Build Tier 1 Hot Project Brief + ASR hotwords off the async executor.
    let path_for_ctx = chamber_path.clone();
    let name_for_ctx = chamber_name.clone();
    let (project, hot_brief, hotwords) = match tokio::task::spawn_blocking(move || {
        let project = ProjectContext::load(path_for_ctx, name_for_ctx);
        let brief = project.build_hot_brief(is_owner);
        let hotwords = project.extract_hotwords(32);
        (Arc::new(project), brief, hotwords)
    })
    .await
    {
        Ok(res) => res,
        Err(err) => {
            let _ = send_json(
                &mut client_tx,
                &json!({ "type": "error", "message": format!("Failed to load project context: {err}") }),
            )
            .await;
            let _ = client_tx.close().await;
            return;
        }
    };

    let instructions =
        build_voice_instructions(&chamber_name, &ticket.caller_name, can_act, &hot_brief);
    let tools = tool_definitions(is_owner, can_act);
    let greeting = Some(format!(
        "你好，我是 {} 项目的语音助手，想了解哪部分技术细节可以直接问我。",
        chamber_name
    ));

    let provider_handle = match factory
        .connect(VoiceSessionParams {
            instructions,
            tools,
            hotwords,
            greeting,
        })
        .await
    {
        Ok(handle) => handle,
        Err(err) => {
            let _ = send_json(
                &mut client_tx,
                &json!({ "type": "error", "message": format!("Failed to connect to voice provider: {err:#}") }),
            )
            .await;
            let _ = client_tx.close().await;
            return;
        }
    };

    let provider_cmd = provider_handle.cmd_tx;
    let mut provider_events = provider_handle.event_rx;

    let delegated_log = Arc::new(Mutex::new(Vec::new()));
    let tool_ctx = ToolExecCtx {
        chamber_id: chamber_id.clone(),
        caller_name: ticket.caller_name.clone(),
        call_id: call_id.clone(),
        is_owner,
        can_act,
        auth_role: ticket.auth_role.clone(),
        delegated_log: Arc::clone(&delegated_log),
        project: project.clone(),
        search: voice_cfg.search.clone(),
        app: app.clone(),
    };

    let mut record = CallRecord {
        call_id: call_id.clone(),
        chamber_id: chamber_id.clone(),
        chamber_dir: chamber_path.clone(),
        chamber_name: chamber_name.clone(),
        caller: ticket.caller_name.clone(),
        started_at,
        duration_secs: 0,
        turns: Vec::new(),
        cited_files: Vec::new(),
        cited_urls: Vec::new(),
        delegated_tasks: Vec::new(),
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

    // Execute voice tool calls on a background task so web_search / file reads
    // never stall client WebSocket reads, pings, barge-in, or hang-up.
    let (tool_done_tx, mut tool_done_rx) = tokio::sync::mpsc::channel::<(
        Vec<crate::hub::voice::provider::ProviderToolCall>,
        Vec<crate::hub::voice::tools::ToolOutcome>,
    )>(8);
    let tool_ctx = Arc::new(tool_ctx);

    let mut pending_agent_text = String::new();
    let mut retained_transcript_chars = 0usize;
    let mut notes_sent = 0usize;
    let mut warned_cap = false;
    let mut client_alive = true;

    let exit_reason: &'static str = loop {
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
                            let _ = provider_cmd.try_send(ProviderCommand::SendAudioPcm16k(bounded));
                        }
                    }
                    Some(Ok(AxumWsMessage::Text(text))) => {
                        if let Ok(val) = serde_json::from_str::<Value>(&text) {
                            match val.get("type").and_then(Value::as_str).unwrap_or("") {
                                "ping" => {
                                    let _ = send_json(&mut client_tx, &json!({ "type": "pong" })).await;
                                }
                                "mute" => {
                                    let _ = provider_cmd.send(ProviderCommand::Mute).await;
                                }
                                "unmute" => {
                                    let _ = provider_cmd.send(ProviderCommand::Unmute).await;
                                }
                                "interrupt" => {
                                    let _ = provider_cmd.send(ProviderCommand::CancelResponse).await;
                                }
                                "note" => {
                                    let raw_note = val
                                        .get("text")
                                        .and_then(Value::as_str)
                                        .unwrap_or("")
                                        .trim();
                                    if !raw_note.is_empty() {
                                        if notes_sent >= MAX_NOTES_PER_CALL {
                                            let _ = send_json(
                                                &mut client_tx,
                                                &json!({
                                                    "type": "warning",
                                                    "message": "Note limit reached for this call."
                                                }),
                                            )
                                            .await;
                                        } else {
                                            notes_sent += 1;
                                            let note = truncate_chars(raw_note, MAX_NOTE_CHARS);
                                            push_turn(
                                                &mut record,
                                                &mut retained_transcript_chars,
                                                format!("{} (note)", ticket.caller_name),
                                                &note,
                                            );
                                            let _ = provider_cmd
                                                .send(ProviderCommand::InjectContext(format!(
                                                    "[Caller pasted note]: {note}"
                                                )))
                                                .await;
                                            let _ = send_json(
                                                &mut client_tx,
                                                &json!({
                                                    "type": "caption",
                                                    "speaker": "user",
                                                    "text": note,
                                                    "final": true,
                                                }),
                                            )
                                            .await;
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
                        let _ = client_tx.send(AxumWsMessage::Pong(payload)).await;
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
                        let _ = send_json(
                            &mut client_tx,
                            &json!({
                                "type": "ready",
                                "call_id": call_id,
                                "provider": factory.name(),
                                "access": ticket.role.access_label(),
                                "can_act": can_act,
                                "max_secs": max_secs,
                            }),
                        )
                        .await;
                        let _ = send_json(
                            &mut client_tx,
                            &json!({ "type": "state", "state": "listening" }),
                        )
                        .await;
                    }
                    ProviderEvent::SpeakingStarted => {
                        pending_agent_text.clear();
                        let _ = send_json(
                            &mut client_tx,
                            &json!({ "type": "state", "state": "speaking" }),
                        )
                        .await;
                    }
                    ProviderEvent::SpeakingCanceled => {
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
                        let _ = send_json(&mut client_tx, &json!({ "type": "barge_in" })).await;
                        let _ = send_json(
                            &mut client_tx,
                            &json!({ "type": "state", "state": "listening" }),
                        )
                        .await;
                    }
                    ProviderEvent::SpeakingDone => {
                        if !pending_agent_text.trim().is_empty() {
                            push_turn(
                                &mut record,
                                &mut retained_transcript_chars,
                                "Agent".into(),
                                &pending_agent_text,
                            );
                            pending_agent_text.clear();
                        }
                        let _ = send_json(
                            &mut client_tx,
                            &json!({ "type": "state", "state": "listening" }),
                        )
                        .await;
                    }
                    ProviderEvent::UserTranscript { text, is_final } => {
                        if is_final && !text.trim().is_empty() {
                            push_turn(
                                &mut record,
                                &mut retained_transcript_chars,
                                ticket.caller_name.clone(),
                                &text,
                            );
                        }
                        let _ = send_json(
                            &mut client_tx,
                            &json!({
                                "type": "caption",
                                "speaker": "user",
                                "text": text,
                                "final": is_final,
                            }),
                        )
                        .await;
                    }
                    ProviderEvent::AgentTranscript { text, is_final } => {
                        if is_final {
                            if !text.trim().is_empty() {
                                pending_agent_text = truncate_chars(&text, MAX_PENDING_AGENT_BYTES);
                            }
                        } else if pending_agent_text.len() < MAX_PENDING_AGENT_BYTES {
                            pending_agent_text.push_str(&text);
                        }
                        let _ = send_json(
                            &mut client_tx,
                            &json!({
                                "type": "caption",
                                "speaker": "agent",
                                "text": text,
                                "final": is_final,
                            }),
                        )
                        .await;
                    }
                    ProviderEvent::AudioOutPcm24k(pcm) => {
                        if let Err(err) = client_tx.send(AxumWsMessage::Binary(pcm.into())).await {
                            eprintln!("[voice:{short_id}] client audio send failed: {err}");
                            client_alive = false;
                            break "client audio send error";
                        }
                    }
                    ProviderEvent::ToolCalls(calls) => {
                        if let Some(first) = calls.first() {
                            let label = tool_status_label(&first.name, &first.arguments);
                            let _ = send_json(
                                &mut client_tx,
                                &json!({
                                    "type": "state",
                                    "state": "thinking",
                                    "detail": label,
                                }),
                            )
                            .await;
                        }
                        let ctx = Arc::clone(&tool_ctx);
                        let done_tx = tool_done_tx.clone();
                        tokio::spawn(async move {
                            let outcomes = join_all(
                                calls.iter().map(|c| execute_tool(&ctx, &c.name, &c.arguments)),
                            )
                            .await;
                            let _ = done_tx.send((calls, outcomes)).await;
                        });
                    }
                    ProviderEvent::Error(msg) => {
                        eprintln!("[voice:{short_id}] provider error: {msg}");
                        let _ = send_json(
                            &mut client_tx,
                            &json!({ "type": "error", "message": msg }),
                        )
                        .await;
                    }
                    ProviderEvent::Closed => {
                        break "provider closed";
                    }
                }
            }

            // 2b. Completed background tool batches
            Some((calls, outcomes)) = tool_done_rx.recv() => {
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
                    // Delegated tasks are recorded directly in `delegated_log`
                    // as soon as `delegate_to_agent` writes to the inbox, and
                    // merged into `record.delegated_tasks` before finalization.
                    for card in outcome.cards {
                        let _ = send_json(
                            &mut client_tx,
                            &json!({
                                "type": "card",
                                "id": card.id,
                                "kind": card.kind,
                                "title": card.title,
                                "body": card.body,
                                "source": card.source,
                            }),
                        )
                        .await;
                    }
                    results.push(ProviderToolResult {
                        call_id: call.call_id,
                        output: outcome.output,
                    });
                }
                let _ = provider_cmd.send(ProviderCommand::SendToolResults(results)).await;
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
                    if ev_chamber == chamber_id
                        && direction == "outbox"
                        && kind.as_deref() != Some("call_summary")
                    {
                        let title = if subject.trim().is_empty() {
                            format!("Chamber agent ({from}) replied")
                        } else {
                            format!("{from}: {subject}")
                        };
                        let _ = send_json(
                            &mut client_tx,
                            &json!({
                                "type": "card",
                                "id": uuid::Uuid::new_v4().to_string(),
                                "kind": "markdown",
                                "title": title,
                                "body": truncate_chars(&body, 3_000),
                            }),
                        )
                        .await;
                        let _ = provider_cmd
                            .send(ProviderCommand::InjectContext(format!(
                                "[Background chamber agent update from {from}]: {}",
                                truncate_chars(&body, 1_200)
                            )))
                            .await;
                    }
                }
            }

            // 4. Token revocation + call duration cap watchdog
            _ = watchdog.tick() => {
                if let (Some(ref ctx), Some(ref bearer)) = (&auth_ctx, &ticket.bearer) {
                    if ctx.resolve(bearer).is_none() {
                        let _ = send_json(
                            &mut client_tx,
                            &json!({ "type": "error", "message": "Access token revoked; ending call." }),
                        )
                        .await;
                        break "token revoked";
                    }
                }
                if let Some(limit) = max_secs {
                    let elapsed = start_instant.elapsed().as_secs();
                    if elapsed >= limit {
                        let _ = send_json(
                            &mut client_tx,
                            &json!({ "type": "warning", "message": "Call duration limit reached; wrapping up." }),
                        )
                        .await;
                        break "duration limit reached";
                    }
                    if !warned_cap && limit > CAP_WARNING_LEAD_SECS && elapsed >= limit - CAP_WARNING_LEAD_SECS {
                        warned_cap = true;
                        let _ = send_json(
                            &mut client_tx,
                            &json!({ "type": "warning", "message": "1 minute remaining on this call." }),
                        )
                        .await;
                    }
                }
            }
        }
    };

    // Flush any partial agent turn still buffered at disconnect and reconcile
    // any delegated tasks that succeeded even if a sibling tool was still running.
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

    let _ = provider_cmd.send(ProviderCommand::Close).await;
    // Release the active-session concurrency permit now that the billable
    // provider session is closed, before running post-call summarization.
    drop(permit);

    record.duration_secs = start_instant.elapsed().as_secs();
    eprintln!(
        "[voice:{short_id}] ended reason=\"{exit_reason}\" duration={}s turns={}",
        record.duration_secs,
        record.turns.len()
    );

    match finalize_call(record, voice_cfg.summarizer.clone(), app.tx.clone()).await {
        Ok(Some(message_id)) => {
            if client_alive {
                let _ = send_json(
                    &mut client_tx,
                    &json!({ "type": "summary_ready", "message_id": message_id, "reason": exit_reason }),
                )
                .await;
            }
        }
        Ok(None) => {}
        Err(err) => {
            eprintln!("[voice:{short_id}] failed to finalize voice call summary: {err:#}");
        }
    }

    if client_alive {
        let _ = client_tx.close().await;
    }
}

fn build_voice_instructions(
    chamber_name: &str,
    caller_name: &str,
    can_act: bool,
    hot_brief: &str,
) -> String {
    let action_rule = if can_act {
        "- You have `delegate_to_agent`: when the caller asks you to run commands, modify code, run tests, or schedule follow-up work, call `delegate_to_agent` and tell them it is running asynchronously in this room."
    } else {
        "- This caller is on a read-only discuss link: explain the project, inspect files, and search the web, but do NOT claim you edited code or ran commands."
    };

    format!(
        "You are the live technical voice engineer for the \"{chamber_name}\" project room, speaking on a voice call with {caller_name}.\n\
         Style:\n\
         - Speak naturally, concisely, and conversationally — like a sharp teammate on a real phone call. Match the caller's language (Chinese, English, or mixed).\n\
         - Answer architecture and high-level questions immediately from the Project Brief below without wasting time on unnecessary tool calls.\n\
         - When asked for exact code details, symbols, line numbers, or config values you do not have verbatim, use `search_project` or `read_project_file` first rather than guessing.\n\
         - When asked about external libraries, benchmarks, recent releases, or anything outside the project, call `web_search`.\n\
         - When explaining a non-trivial code flow, file excerpt, or comparison, use `show_card` so the caller can see the exact snippet or diagram on their phone screen while you talk.\n\
         {action_rule}\n\
         - Never read long code blocks verbatim aloud; summarize the key logic verbally and put the snippet on screen with `show_card` or `read_project_file`.\n\n\
         --- PROJECT BRIEF ---\n\
         {hot_brief}"
    )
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

async fn send_json(
    tx: &mut futures_util::stream::SplitSink<WebSocket, AxumWsMessage>,
    val: &Value,
) -> Result<(), axum::Error> {
    tx.send(AxumWsMessage::Text(val.to_string().into())).await
}
