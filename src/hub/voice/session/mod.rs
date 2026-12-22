//! Active 1-on-1 voice call session orchestrator.
//!
//! Bridges a caller's WebSocket (`/api/chambers/{id}/voice`) to the active
//! [`crate::hub::voice::provider::VoiceProviderFactory`], executes bounded
//! project/web/delegation tools, pushes visual companion cards, listens for
//! live chamber-agent outbox replies, enforces call caps and token revocation
//! independently of WebSocket backpressure, and guarantees generation-checked
//! post-call transcript + summary finalization.

mod asr;
mod outbound;
mod prompt;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::ws::{Message as AxumWsMessage, WebSocket};
use chrono::Local;
use futures_util::future::join_all;
#[cfg(test)]
use futures_util::Sink;
use futures_util::StreamExt;
use serde_json::{json, Value};
#[cfg(test)]
use tokio::sync::Notify;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::hub::auth::AuthCtx;
use crate::hub::state::{AppState, SseEvent};
use crate::hub::tokens::Role;
use crate::hub::voice::context::{truncate_chars, ProjectContext};
use crate::hub::voice::provider::{
    ProviderCommand, ProviderEvent, ProviderToolCall, ProviderToolResult, VoiceSessionParams,
};
use crate::hub::voice::summary::{finalize_call, CallRecord};
use crate::hub::voice::tools::{
    execute_tool, tool_definitions, tool_status_label, ToolExecCtx, ToolOutcome,
    VoiceMutationTracker,
};
use crate::hub::voice::{VoiceSessionPermit, VoiceTicket};

#[cfg(test)]
use asr::{is_likely_asr_revision, normalize_asr_chars};
use asr::{push_turn, PendingUserTranscript};
use outbound::{
    align_pcm16_stream, send_provider_ctrl, try_send_provider_audio, OutboundCallGuard,
    OutboundClient,
};
#[cfg(test)]
use outbound::{AudioQueueItem, NextOutbound, OutboundQueue, MAX_CLIENT_AUDIO_BYTES_QUEUED};
use prompt::{build_outbound_call_brief, build_voice_greeting, build_voice_instructions};

const REAUTH_POLL_SECS: u64 = 15;
const CAP_WARNING_LEAD_SECS: u64 = 60;
const PROVIDER_CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const PROVIDER_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_CALL_CONCURRENT_TOOLS: usize = 4;
const MAX_CLIENT_AUDIO_BYTES: usize = 32 * 1024;
const MAX_NOTE_CHARS: usize = 1_000;
const MAX_NOTES_PER_CALL: usize = 60;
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
    let (raw_client_tx, mut client_rx) = socket.split();
    let client_out = OutboundClient::spawn(raw_client_tx);
    let v2_runtime = app.v2();
    let (chamber_dir_pin, chamber_generation, v2_project_dirs) = if let Some(ref v2) = v2_runtime {
        let cid = chamber_id.clone();
        let chamber_opt = v2
            .db
            .run_blocking(move |db| db.get_chamber(&cid))
            .await
            .ok()
            .flatten();
        let Some(chamber) = chamber_opt else {
            client_out
                .send_json_and_close(Some(&json!({
                    "type": "error",
                    "message": "Chamber is no longer available."
                })))
                .await;
            return;
        };
        let current_gen = chamber.generation.to_string();
        if let Some(ref expected) = ticket.chamber_generation {
            if *expected != current_gen {
                client_out
                    .send_json_and_close(Some(&json!({
                        "type": "error",
                        "message": "Chamber was reset before the call connected."
                    })))
                    .await;
                return;
            }
        }
        (None, current_gen, Some(chamber.project_dirs))
    } else {
        let chamber_dir_pin = match ticket.chamber_dir_pin.clone() {
            Some(pin) => match pin.verify("starting voice session") {
                Ok(()) => pin,
                Err(err) => {
                    eprintln!(
                        "[voice:session] aborted room={chamber_name}: chamber directory changed after ticket issuance ({err:#})"
                    );
                    client_out
                        .send_json_and_close(Some(&json!({
                            "type": "error",
                            "message": "Chamber directory was deleted or replaced."
                        })))
                        .await;
                    return;
                }
            },
            None => match crate::lifecycle::ChamberDirPin::capture(&chamber_path) {
                Ok(pin) => pin,
                Err(err) => {
                    eprintln!(
                        "[voice:session] aborted room={chamber_name}: chamber directory unavailable ({err:#})"
                    );
                    client_out
                        .send_json_and_close(Some(&json!({
                            "type": "error",
                            "message": "Chamber directory is no longer available."
                        })))
                        .await;
                    return;
                }
            },
        };
        match crate::lifecycle::has_pending_reset_marker_in_pin(&chamber_dir_pin) {
            Ok(false) => {}
            Ok(true) => {
                eprintln!(
                    "[voice:session] aborted room={chamber_name}: chamber has a pending interrupted reset"
                );
                client_out
                    .send_json_and_close(Some(&json!({
                        "type": "error",
                        "message": "Chamber has a pending interrupted reset; retry after recovery."
                    })))
                    .await;
                return;
            }
            Err(err) => {
                eprintln!(
                    "[voice:session] aborted room={chamber_name}: chamber reset state unreadable ({err:#})"
                );
                client_out
                    .send_json_and_close(Some(&json!({
                        "type": "error",
                        "message": "Chamber reset state is unreadable."
                    })))
                    .await;
                return;
            }
        }
        let current_generation = match crate::lifecycle::chamber_generation_checked(
            chamber_dir_pin.canonical_path(),
        ) {
            Ok(gen) => gen,
            Err(err) => {
                eprintln!(
                    "[voice:session] aborted room={chamber_name}: chamber generation unreadable ({err:#})"
                );
                client_out
                    .send_json_and_close(Some(&json!({
                        "type": "error",
                        "message": "Chamber generation state is unreadable."
                    })))
                    .await;
                return;
            }
        };
        let chamber_generation = match ticket.chamber_generation {
            Some(ref expected_gen) => {
                if current_generation != *expected_gen {
                    eprintln!(
                        "[voice:session] aborted room={chamber_name}: chamber generation rotated before session start"
                    );
                    client_out
                        .send_json_and_close(Some(&json!({
                            "type": "error",
                            "message": "Chamber was reset before the call connected."
                        })))
                        .await;
                    return;
                }
                expected_gen.clone()
            }
            None => current_generation,
        };
        (Some(chamber_dir_pin), chamber_generation, None)
    };

    if let Some(ref req) = ticket.call_request {
        if let Some(ref res_id) = req.reservation_id {
            let committed = if let Some(ref v2) = v2_runtime {
                let cid = chamber_id.clone();
                let rid = req.id.clone();
                let res_owned = res_id.clone();
                let now = Local::now().naive_local();
                v2.db
                    .run_blocking(move |db| db.commit_call_reservation(&cid, &rid, &res_owned, now))
                    .await
                    .is_ok()
            } else {
                let pin_for_commit = chamber_dir_pin.clone().expect("v1 pin present");
                let path_for_commit = chamber_path.clone();
                let gen_for_commit = chamber_generation.clone();
                let req_id = req.id.clone();
                let res_id_owned = res_id.clone();
                let commit_outcome = tokio::task::spawn_blocking(move || {
                    crate::call_request::commit_call_request_claim_checked_with_pin(
                        &path_for_commit,
                        Some(&pin_for_commit),
                        &req_id,
                        &res_id_owned,
                        Some(&gen_for_commit),
                    )
                })
                .await;
                match commit_outcome {
                    Ok(Ok(true)) => true,
                    Ok(Ok(false)) => false,
                    Ok(Err(err)) => {
                        eprintln!(
                            "[voice:session] call claim commit errored for room={chamber_name} ({err:#}); attempting guarded finalization before closing"
                        );
                        let unreconciled_recovery = err
                            .chain()
                            .find_map(|c| {
                                c.downcast_ref::<crate::call_request::CallClaimUnreconciledError>()
                            })
                            .map(|unrec| {
                                (
                                    unrec.displaced_recovery_path.clone(),
                                    unrec.emergency_receipt.clone(),
                                )
                            });
                        if let (Some((displaced_path, emergency_receipt)), Some(ref pin)) =
                            (unreconciled_recovery, &chamber_dir_pin)
                        {
                            let mut cleanup_guard =
                                OutboundCallGuard::new_with_lease_and_emergency_receipt(
                                    &app,
                                    &chamber_id,
                                    pin,
                                    &chamber_generation,
                                    req,
                                    ticket.call_claim_lease.clone(),
                                    displaced_path,
                                    emergency_receipt,
                                );
                            cleanup_guard.finalize_now().await;
                        }
                        false
                    }
                    Err(join_err) => {
                        eprintln!(
                            "[voice:session] call claim commit task failed for room={chamber_name} ({join_err}); attempting guarded finalization before closing"
                        );
                        if let Some(ref pin) = chamber_dir_pin {
                            let mut cleanup_guard = OutboundCallGuard::new_with_lease_and_recovery(
                                &app,
                                &chamber_id,
                                pin,
                                &chamber_generation,
                                req,
                                ticket.call_claim_lease.clone(),
                                None,
                            );
                            cleanup_guard.finalize_now().await;
                        }
                        false
                    }
                }
            };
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

    let mut outbound_guard = ticket.call_request.as_ref().map(|req| {
        if v2_runtime.is_some() {
            OutboundCallGuard::new_v2(&app, &chamber_id, &chamber_generation, req)
        } else {
            OutboundCallGuard::new_with_lease_and_recovery(
                &app,
                &chamber_id,
                chamber_dir_pin.as_ref().expect("v1 pin present"),
                &chamber_generation,
                req,
                ticket.call_claim_lease.clone(),
                None,
            )
        }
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
    let cid_for_ctx = chamber_id.clone();
    let v2_for_ctx = v2_runtime.clone();
    let call_req_for_ctx = ticket.call_request.clone();
    let (project, hot_brief, hotwords, outbound_brief) =
        match tokio::task::spawn_blocking(move || {
            let project = match v2_project_dirs {
                Some(dirs) => ProjectContext::with_project_dirs(path_for_ctx, name_for_ctx, dirs),
                None => ProjectContext::load(path_for_ctx, name_for_ctx),
            }
            .with_access(is_owner, can_act);
            let brief = match v2_for_ctx {
                Some(ref v2) => project.build_hot_brief_v2(&v2.db, &cid_for_ctx, is_owner, can_act),
                None => project.build_hot_brief(is_owner, can_act),
            };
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
    let mutation_tracker = Arc::new(VoiceMutationTracker::new());
    let tool_ctx = Arc::new(ToolExecCtx {
        chamber_id: chamber_id.clone(),
        chamber_dir_pin: chamber_dir_pin.clone(),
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
        mutation_tracker: Arc::clone(&mutation_tracker),
        project: project.clone(),
        search: voice_cfg.search.clone(),
        app: app.clone(),
    });

    let record_chamber_dir = chamber_dir_pin
        .as_ref()
        .map(|p| p.canonical_path().to_path_buf())
        .unwrap_or_else(|| chamber_path.clone());
    let mut record = CallRecord {
        call_id: call_id.clone(),
        chamber_id: chamber_id.clone(),
        chamber_dir: record_chamber_dir,
        chamber_dir_pin,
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

    // Discuss-only Visitors (`!can_act`) never subscribe to internal hub
    // room broadcasts so background agent replies can neither appear as cards
    // nor be injected into the voice model's context.
    let mut hub_events = can_act.then(|| app.tx.subscribe());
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
    // Measure the answered-briefing duration threshold strictly from after
    // successful provider connection (never including context loading or
    // handshake setup time) and require actual writer-level PCM socket
    // transmission for a completed unsuppressed greeting response generation
    // (never merely queue admission) (Round 80 P2-11, Round 81 P2-12).
    let briefing_started_at = Instant::now();
    let mut current_speaking_gen: Option<u64> = None;
    let mut completed_greeting_gens: Vec<u64> = Vec::new();
    let mut retained_transcript_chars = 0usize;
    let mut notes_sent = 0usize;
    let mut warned_cap = false;
    let mut record_call = can_act;
    let mut client_alive = true;
    let mut uplink_odd_byte: Option<u8> = None;
    let mut downlink_odd_byte: Option<u8> = None;
    let mut suppress_audio_until_next_speaking = false;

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
                                // Truncating an oversized frame breaks stream continuity;
                                // reset odd-byte carryover so subsequent frames stay aligned.
                                uplink_odd_byte = None;
                                &pcm[..(MAX_CLIENT_AUDIO_BYTES & !1)]
                            } else {
                                &pcm[..]
                            };
                            let aligned = align_pcm16_stream(&mut uplink_odd_byte, bounded);
                            if !aligned.is_empty() {
                                try_send_provider_audio(&provider_cmd, aligned);
                            }
                        }
                    }
                    Some(Ok(AxumWsMessage::Text(text))) => {
                        if let Ok(val) = serde_json::from_str::<Value>(&text) {
                            match val.get("type").and_then(Value::as_str).unwrap_or("") {
                                "ping" => {
                                    let _ = client_out.send_json(&json!({ "type": "pong" }));
                                }
                                "mute" => {
                                    uplink_odd_byte = None;
                                    send_provider_ctrl(&provider_cmd, ProviderCommand::Mute).await;
                                }
                                "unmute" => {
                                    send_provider_ctrl(&provider_cmd, ProviderCommand::Unmute).await;
                                }
                                "interrupt" => {
                                    downlink_odd_byte = None;
                                    suppress_audio_until_next_speaking = true;
                                    client_out.flush_audio();
                                    send_provider_ctrl(
                                        &provider_cmd,
                                        ProviderCommand::CancelResponse,
                                    )
                                    .await;
                                }
                                "set_recording" => {
                                    let req_id = val.get("req_id").and_then(Value::as_u64);
                                    let ack = if can_act {
                                        if let Some(enabled) =
                                            val.get("record").and_then(Value::as_bool)
                                        {
                                            record_call = enabled;
                                            let mut body = json!({
                                                "type": "recording_state",
                                                "record": record_call,
                                            });
                                            if let Some(id) = req_id {
                                                body["req_id"] = json!(id);
                                            }
                                            Some(body)
                                        } else {
                                            None
                                        }
                                    } else {
                                        let mut body = json!({
                                            "type": "recording_state",
                                            "record": false,
                                        });
                                        if let Some(id) = req_id {
                                            body["req_id"] = json!(id);
                                        }
                                        Some(body)
                                    };
                                    if let Some(ack) = ack {
                                        if !client_out.send_critical_json(&ack) {
                                            client_alive = false;
                                            break "client writer stalled";
                                        }
                                    }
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
                                            // Keep pending ASR identity independent of pasted
                                            // notes (notes use speaker `"{caller} (note)"`).
                                            pending_user.flush_if_pending(
                                                &mut record,
                                                &mut retained_transcript_chars,
                                                ticket.caller_name.clone(),
                                            );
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
                                                "source": "note",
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
                        if !client_out.send_critical_json(&json!({
                            "type": "ready",
                            "call_id": call_id,
                            "provider": factory.name(),
                            "access": ticket.role.access_label(),
                            "can_act": can_act,
                            "recorded": can_act,
                            "max_secs": max_secs,
                            "audio_end_supported": true,
                        })) || !client_out
                            .send_critical_json(&json!({ "type": "state", "state": "listening" }))
                        {
                            client_alive = false;
                            break "client control queue overflow";
                        }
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
                        downlink_odd_byte = None;
                        suppress_audio_until_next_speaking = false;
                        pending_user.on_speaking_started(
                            &mut record,
                            &mut retained_transcript_chars,
                            ticket.caller_name.clone(),
                        );
                        pending_agent_text.clear();
                        if !client_out.begin_speaking() {
                            client_alive = false;
                            break "client control queue overflow";
                        }
                        current_speaking_gen = Some(client_out.current_audio_gen());
                    }
                    ProviderEvent::SpeakingCanceled => {
                        downlink_odd_byte = None;
                        suppress_audio_until_next_speaking = false;
                        current_speaking_gen = None;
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
                        if !client_out.cancel_audio_and_send_barge_in() {
                            client_alive = false;
                            break "client control queue overflow";
                        }
                    }
                    ProviderEvent::SpeakingDone => {
                        downlink_odd_byte = None;
                        let was_suppressed = suppress_audio_until_next_speaking;
                        suppress_audio_until_next_speaking = false;
                        let turn_gen = current_speaking_gen
                            .take()
                            .unwrap_or_else(|| client_out.current_audio_gen());
                        pending_user.on_agent_turn_finished();
                        if !pending_agent_text.trim().is_empty() {
                            if !was_suppressed {
                                completed_greeting_gens.push(turn_gen);
                            }
                            push_turn(
                                &mut record,
                                &mut retained_transcript_chars,
                                "Agent".into(),
                                &pending_agent_text,
                            );
                            pending_agent_text.clear();
                        }
                        if !was_suppressed {
                            let _ = client_out.send_audio_end();
                        }
                        if !client_out
                            .send_critical_json(&json!({ "type": "state", "state": "listening" }))
                        {
                            client_alive = false;
                            break "client control queue overflow";
                        }
                    }
                    ProviderEvent::UserTranscript { text, is_final, utterance_id } => {
                        if is_final {
                            if pending_user.on_final(
                                &mut record,
                                &mut retained_transcript_chars,
                                ticket.caller_name.clone(),
                                &text,
                                utterance_id.as_deref(),
                            ) {
                                if let Some(ref mut g) = outbound_guard {
                                    g.mark_operator_responded();
                                }
                            }
                        } else {
                            pending_user.on_delta(
                                &mut record,
                                &mut retained_transcript_chars,
                                &ticket.caller_name,
                                &text,
                                utterance_id.as_deref(),
                            );
                        }
                        let mut payload = json!({
                            "type": "caption",
                            "speaker": "user",
                            "text": text,
                            "final": is_final,
                        });
                        if let Some(ref uid) = utterance_id {
                            payload["utterance_id"] = json!(uid);
                        }
                        let _ = client_out.send_json(&payload);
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
                        if suppress_audio_until_next_speaking {
                            continue;
                        }
                        let aligned = align_pcm16_stream(&mut downlink_odd_byte, &pcm);
                        if !aligned.is_empty() && !client_out.send_audio(aligned) {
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
            //    (Owner and Collaborator sessions only; Discuss Visitors never
            //    receive internal room replies as cards or injected context).
            sse = async {
                match hub_events.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            }, if can_act && hub_events.is_some() => {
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
                    if can_act
                        && ev_chamber == chamber_id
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

    // Capture actual call duration, post-connect briefing duration, and
    // writer-level PCM transmission receipt BEFORE teardown/flush so neither
    // handshake setup, teardown waits, nor un-flushed queued audio can falsely
    // satisfy the 5-second answered-briefing threshold (Round 79 P2-10,
    // Round 80 P2-11, Round 81 P2-12).
    let ended_duration_secs = start_instant.elapsed().as_secs();
    let briefing_elapsed_secs = briefing_started_at.elapsed().as_secs();
    let greeting_delivered = completed_greeting_gens
        .iter()
        .any(|&gen| client_out.has_delivered_pcm_for_gen(gen));

    // Immediately drop any queued downlink audio on loop exit so a client that
    // just hung up never keeps receiving buffered PCM during teardown/summary.
    client_out.flush_audio();

    // Cancel unstarted blocking mutations, abort async tool wrappers, and drain
    // every blocking mutation worker that already entered its commit phase
    // BEFORE snapshotting `delegated_log` / `created_todos_log` so no committed
    // TODO or delegation can ever be omitted from the final call record
    // (Round 78 P2-12, P2-13).
    mutation_tracker.cancel();
    tool_tasks.abort_all();
    while tool_tasks.join_next().await.is_some() {}
    mutation_tracker.drain().await;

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

    record.duration_secs = ended_duration_secs;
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
        || (greeting_delivered && briefing_elapsed_secs >= 5)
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

    let summary_event = if !record_call {
        // Off-the-record call (always for Discuss-only Visitors, or when an
        // Owner / Collaborator toggled "No summary"): never archive verbatim
        // transcripts under `calls/` or publish shared Call Summaries. Explicit
        // visitor notes persist privately via `submit_feedback`.
        client_alive
            .then(|| json!({ "type": "summary_ready", "message_id": "", "reason": exit_reason }))
    } else if skip_unanswered_outbound_summary {
        // The operator hung up before speaking on an outbound call; the chamber
        // agent is already woken to post a concise text summary — skip writing
        // a redundant assistant-only greeting Call Summary.
        None
    } else if let Some(ref v2) = v2_runtime {
        match crate::hub::voice::summary::finalize_call_v2(
            Arc::clone(v2),
            record,
            voice_cfg.summarizer.clone(),
        )
        .await
        {
            Ok(Some(message_id)) if client_alive => Some(
                json!({ "type": "summary_ready", "message_id": message_id, "reason": exit_reason }),
            ),
            Ok(_) => None,
            Err(err) => {
                eprintln!("[voice:{short_id}] failed to finalize v2 voice call summary: {err:#}");
                None
            }
        }
    } else {
        let retry_record = record.clone();
        match finalize_call(record, voice_cfg.summarizer.clone(), app.tx.clone()).await {
            Ok(Some(message_id)) if client_alive => Some(
                json!({ "type": "summary_ready", "message_id": message_id, "reason": exit_reason }),
            ),
            Ok(_) => None,
            Err(err) => {
                eprintln!(
                    "[voice:{short_id}] failed to finalize voice call summary (scheduling bounded retry): {err:#}"
                );
                std::mem::drop(crate::hub::voice::summary::spawn_deferred_finalize_call(
                    retry_record,
                    voice_cfg.summarizer.clone(),
                    app.tx.clone(),
                    crate::hub::voice::summary::DEFAULT_SUMMARY_RETRY_DELAYS.to_vec(),
                ));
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

#[cfg(test)]
#[path = "../../../unit_tests/hub/voice/session.rs"]
mod tests;
