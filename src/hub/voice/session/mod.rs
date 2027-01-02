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

use std::collections::VecDeque;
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
    ProviderCommand, ProviderEvent, ProviderHandle, ProviderToolCall, ProviderToolResult,
    VoiceSessionParams,
};
use crate::hub::voice::summary::{finalize_call, CallRecord, TranscriptTurn};
use crate::hub::voice::tools::{
    execute_tool, tool_definitions, tool_status_label, ToolExecCtx, ToolOutcome,
    VoiceMutationTracker,
};
use crate::hub::voice::{ResolvedVoiceSelection, VoiceSessionPermit, VoiceTicket};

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
const MAX_RECONNECT_AUDIO_BYTES: usize = 64_000;
const MAX_NOTES_PER_CALL: usize = 60;
const MAX_LIVE_NOTES: usize = 20;
const MAX_PENDING_AGENT_BYTES: usize = 16_000;
const MAX_SWITCH_CONTEXT_TURNS: usize = 20;
const MAX_SWITCH_CONTEXT_CHARS: usize = 4_000;
const SWITCH_MUTATION_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);
const AWAITING_RESPONSE_SETTLE_TIMEOUT: Duration = Duration::from_secs(2);

fn push_live_note(live_notes: &mut VecDeque<String>, entry: String) {
    if live_notes.len() >= MAX_LIVE_NOTES {
        live_notes.pop_front();
    }
    live_notes.push_back(entry);
}

#[allow(clippy::too_many_arguments)]
fn ingest_caller_note(
    note: &str,
    caller_name: &str,
    notes_sent: &mut usize,
    record: &mut CallRecord,
    retained_transcript_chars: &mut usize,
    live_notes: &mut VecDeque<String>,
    client_out: &OutboundClient,
) -> bool {
    if *notes_sent >= MAX_NOTES_PER_CALL {
        let _ = client_out.send_json(&json!({
            "type": "warning",
            "message": "Note limit reached for this call."
        }));
        return false;
    }
    *notes_sent += 1;
    push_turn(
        record,
        retained_transcript_chars,
        format!("{caller_name} (note)"),
        note,
    );
    push_live_note(live_notes, format!("[Caller note]: {note}"));
    let _ = client_out.send_json(&json!({
        "type": "caption",
        "speaker": "user",
        "text": note,
        "final": true,
        "source": "note",
    }));
    true
}

fn parse_todo_card_id(title: &str) -> Option<u32> {
    let rest = title.strip_prefix("TODO #")?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

fn push_committed_action(committed_call_actions: &mut Vec<String>, summary: String) {
    if !committed_call_actions.contains(&summary) {
        if committed_call_actions.len() >= 20 {
            committed_call_actions.remove(0);
        }
        committed_call_actions.push(summary);
    }
}

fn apply_tool_outcomes(
    calls: Vec<ProviderToolCall>,
    outcomes: Vec<ToolOutcome>,
    record: &mut CallRecord,
    client_out: &OutboundClient,
    committed_call_actions: &mut Vec<String>,
    emitted_todo_ids: &mut std::collections::HashSet<u32>,
) -> Vec<ProviderToolResult> {
    let mut results = Vec::with_capacity(calls.len());
    for (call, outcome) in calls.into_iter().zip(outcomes) {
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
        let first_card_title = outcome.cards.first().map(|c| c.title.clone());
        for card in outcome.cards {
            if call.name == "add_todo" && card.kind == "delegated" {
                if let Some(id) = parse_todo_card_id(&card.title) {
                    emitted_todo_ids.insert(id);
                }
            }
            let _ = client_out.send_json(&json!({
                "type": "card",
                "id": card.id,
                "kind": card.kind,
                "title": card.title,
                "body": card.body,
                "source": card.source,
            }));
        }
        if matches!(call.name.as_str(), "add_todo" | "submit_feedback") {
            if let Some(title) = first_card_title {
                let summary = format!(
                    "[{}]: {} — {}",
                    call.name,
                    title,
                    truncate_chars(outcome.output.trim(), 240)
                );
                push_committed_action(committed_call_actions, summary);
            }
        }
        results.push(ProviderToolResult {
            call_id: call.call_id,
            output: outcome.output,
        });
    }
    results
}

fn collect_newest_lines<'a>(
    items: impl DoubleEndedIterator<Item = &'a str>,
    budget: usize,
) -> (Vec<String>, usize) {
    let mut lines = Vec::new();
    let mut left = budget;
    for item in items.rev() {
        let text = item.trim();
        if text.is_empty() {
            continue;
        }
        let line = format!("- {text}");
        let len = line.chars().count();
        let sep = usize::from(!lines.is_empty());
        if len + sep <= left {
            left -= len + sep;
            lines.push(line);
        } else if lines.is_empty() && left > 0 {
            lines.push(truncate_chars(&line, left));
            left = 0;
            break;
        } else {
            break;
        }
    }
    lines.reverse();
    (lines, budget - left)
}

#[cfg(test)]
fn format_prior_call_context(
    turns: &[TranscriptTurn],
    committed_actions: &[String],
) -> Option<String> {
    format_call_context(turns, committed_actions, &VecDeque::new())
}

fn format_call_context(
    turns: &[TranscriptTurn],
    committed_actions: &[String],
    live_notes: &VecDeque<String>,
) -> Option<String> {
    const NOTES_OPEN: &str = "<live_notes_data>";
    const NOTES_CLOSE: &str = "</live_notes_data>";
    const ACTIONS_HEADER: &str =
        "Committed actions already completed in this call (do not duplicate):";

    let mut remaining = MAX_SWITCH_CONTEXT_CHARS;

    // 1. Reserve dedicated budget for live notes & background updates first so
    //    long transcript history or responses never evict acknowledged notes.
    let mut note_lines: Vec<String> = Vec::new();
    if !live_notes.is_empty() {
        let frame_cost = NOTES_OPEN.chars().count() + NOTES_CLOSE.chars().count() + 4;
        let note_budget = (MAX_SWITCH_CONTEXT_CHARS / 2).min(remaining);
        if note_budget > frame_cost + 16 {
            let (lines, used) = collect_newest_lines(
                live_notes.iter().map(String::as_str),
                note_budget - frame_cost,
            );
            if !lines.is_empty() {
                note_lines = lines;
                remaining = remaining.saturating_sub(frame_cost + used);
            }
        }
    }

    // 2. Reserve dedicated budget for committed mutating actions (`add_todo` /
    //    `submit_feedback`) separately from background updates so notes never
    //    evict TODO confirmations.
    let mut action_lines: Vec<String> = Vec::new();
    if !committed_actions.is_empty() {
        let header_cost = ACTIONS_HEADER.chars().count() + 2;
        let action_budget = (MAX_SWITCH_CONTEXT_CHARS / 4).min(remaining);
        if action_budget > header_cost + 16 {
            let (lines, used) = collect_newest_lines(
                committed_actions.iter().map(String::as_str),
                action_budget - header_cost,
            );
            if !lines.is_empty() {
                action_lines = lines;
                remaining = remaining.saturating_sub(header_cost + used);
            }
        }
    }

    // 3. Fill remaining budget with newest archival conversation turns.
    let start = turns.len().saturating_sub(MAX_SWITCH_CONTEXT_TURNS);
    let mut turn_lines: Vec<String> = Vec::new();
    for turn in turns[start..].iter().rev() {
        let text = turn.text.trim();
        if text.is_empty() {
            continue;
        }
        let line = format!("{}: {}", turn.speaker, text);
        let len = line.chars().count();
        let sep = usize::from(!turn_lines.is_empty());
        if len + sep <= remaining {
            remaining -= len + sep;
            turn_lines.push(line);
        } else if turn_lines.is_empty() && remaining > 0 {
            let prefix = format!("{}: ", turn.speaker);
            let prefix_len = prefix.chars().count();
            if remaining > prefix_len + 4 {
                let tail_budget = remaining - prefix_len - 1;
                let text_chars: Vec<char> = text.chars().collect();
                let keep_from = text_chars.len().saturating_sub(tail_budget);
                let tail: String = text_chars[keep_from..].iter().collect();
                turn_lines.push(format!("{prefix}…{tail}"));
            } else {
                turn_lines.push(truncate_chars(&line, remaining));
            }
            break;
        } else {
            break;
        }
    }
    turn_lines.reverse();

    let mut out_lines: Vec<String> = Vec::new();
    if !turn_lines.is_empty() {
        out_lines.extend(turn_lines);
    }
    if !action_lines.is_empty() {
        if !out_lines.is_empty() {
            out_lines.push(String::new());
        }
        out_lines.push(ACTIONS_HEADER.to_string());
        out_lines.extend(action_lines);
    }
    if !note_lines.is_empty() {
        if !out_lines.is_empty() {
            out_lines.push(String::new());
        }
        out_lines.push(NOTES_OPEN.to_string());
        out_lines.extend(note_lines);
        out_lines.push(NOTES_CLOSE.to_string());
    }
    if out_lines.is_empty() {
        None
    } else {
        Some(out_lines.join("\n"))
    }
}

enum ConnectOutcome {
    Connected {
        handle: ProviderHandle,
        selection: Box<ResolvedVoiceSelection>,
        switched_agent: bool,
    },
    ClientHangup,
    ClientDisconnected,
    TokenRevoked,
    DurationLimitReached,
    Failed {
        reason: &'static str,
        message: String,
    },
}

fn push_reconnect_audio(buf: &mut Vec<u8>, odd_byte: &mut Option<u8>, pcm: &[u8]) {
    let aligned = align_pcm16_stream(odd_byte, pcm);
    if aligned.is_empty() {
        return;
    }
    let slice = &aligned[aligned.len().saturating_sub(MAX_RECONNECT_AUDIO_BYTES)..];
    let drop_n = (buf.len() + slice.len()).saturating_sub(MAX_RECONNECT_AUDIO_BYTES);
    if drop_n > 0 {
        buf.drain(..drop_n);
    }
    buf.extend_from_slice(slice);
}

#[allow(clippy::too_many_arguments)]
async fn connect_provider_cancellable(
    app: &Arc<AppState>,
    chamber_name: &str,
    mut selection: ResolvedVoiceSelection,
    client_rx: &mut futures_util::stream::SplitStream<WebSocket>,
    client_out: &OutboundClient,
    auth_ctx: Option<&Arc<AuthCtx>>,
    bearer: Option<&str>,
    max_secs: Option<u64>,
    start_instant: Instant,
    warned_cap: &mut bool,
    watchdog: &mut tokio::time::Interval,
    caller_muted: &mut bool,
    uplink_odd_byte: &mut Option<u8>,
    buffered_audio: &mut Vec<u8>,
    buffered_notes: &mut Vec<String>,
    build_params: impl Fn(&ResolvedVoiceSelection) -> VoiceSessionParams,
) -> ConnectOutcome {
    let mut switched_agent = false;
    'connect: loop {
        let connect_params = build_params(&selection);
        let factory = Arc::clone(&selection.factory);
        let connect_fut =
            tokio::time::timeout(PROVIDER_CONNECT_TIMEOUT, factory.connect(connect_params));
        tokio::pin!(connect_fut);
        loop {
            tokio::select! {
                res = &mut connect_fut => {
                    match res {
                        Ok(Ok(handle)) => {
                            return ConnectOutcome::Connected {
                                handle,
                                selection: Box::new(selection),
                                switched_agent,
                            };
                        }
                        Ok(Err(err)) => {
                            eprintln!(
                                "[voice:session] provider connect failed room={chamber_name} agent={}: {err:#}",
                                selection.agent.id
                            );
                            return ConnectOutcome::Failed {
                                reason: "provider connect failed",
                                message: format!("Failed to connect to voice provider: {err:#}"),
                            };
                        }
                        Err(_) => {
                            eprintln!(
                                "[voice:session] provider connect timed out room={chamber_name} agent={}",
                                selection.agent.id
                            );
                            return ConnectOutcome::Failed {
                                reason: "provider connect timed out",
                                message: "Timed out connecting to voice provider.".to_string(),
                            };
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
                                    "mute" => {
                                        *caller_muted = true;
                                        *uplink_odd_byte = None;
                                        buffered_audio.clear();
                                    }
                                    "unmute" => {
                                        *caller_muted = false;
                                    }
                                    "note" => {
                                        if let Some(note) = crate::hub::voice::normalize_note_text(
                                            val.get("text").and_then(Value::as_str),
                                        ) {
                                            if buffered_notes.len() < MAX_NOTES_PER_CALL {
                                                buffered_notes.push(note);
                                            }
                                        }
                                    }
                                    "switch_agent" => {
                                        let target_id = val
                                            .get("agent_id")
                                            .and_then(Value::as_str)
                                            .unwrap_or("")
                                            .trim();
                                        if !target_id.is_empty() && target_id != selection.agent.id {
                                            match app.voice.resolve_selection(Some(target_id)) {
                                                Ok(next_sel) => {
                                                    selection = next_sel;
                                                    switched_agent = true;
                                                    *uplink_odd_byte = None;
                                                    buffered_audio.clear();
                                                    let _ = client_out.send_json(&json!({
                                                        "type": "state",
                                                        "state": "connecting",
                                                        "detail": "Switching voice agent…"
                                                    }));
                                                    continue 'connect;
                                                }
                                                Err(err) => {
                                                    let _ = client_out.send_json(&json!({
                                                        "type": "warning",
                                                        "message": format!("Could not switch voice agent: {err}")
                                                    }));
                                                }
                                            }
                                        }
                                    }
                                    "hangup" => {
                                        return ConnectOutcome::ClientHangup;
                                    }
                                    _ => {}
                                }
                            }
                        }
                        Some(Ok(AxumWsMessage::Binary(pcm))) => {
                            if !*caller_muted {
                                push_reconnect_audio(buffered_audio, uplink_odd_byte, &pcm);
                            }
                        }
                        Some(Ok(AxumWsMessage::Pong(_))) => {}
                        Some(Ok(AxumWsMessage::Close(_))) | Some(Err(_)) | None => {
                            eprintln!(
                                "[voice:session] client disconnected during provider handshake room={chamber_name}"
                            );
                            return ConnectOutcome::ClientDisconnected;
                        }
                    }
                }
                _ = watchdog.tick() => {
                    if let (Some(ctx), Some(token)) = (auth_ctx, bearer) {
                        if ctx.resolve(token).is_none() {
                            let _ = client_out.send_json(&json!({
                                "type": "error",
                                "message": "Access token revoked; ending call."
                            }));
                            return ConnectOutcome::TokenRevoked;
                        }
                    }
                    if let Some(limit) = max_secs {
                        let elapsed = start_instant.elapsed().as_secs();
                        if elapsed >= limit {
                            let _ = client_out.send_json(&json!({
                                "type": "warning",
                                "message": "Call duration limit reached; wrapping up."
                            }));
                            return ConnectOutcome::DurationLimitReached;
                        }
                        if !*warned_cap
                            && limit > CAP_WARNING_LEAD_SECS
                            && elapsed >= limit - CAP_WARNING_LEAD_SECS
                        {
                            *warned_cap = true;
                            let _ = client_out.send_json(&json!({
                                "type": "warning",
                                "message": "1 minute remaining on this call."
                            }));
                        }
                    }
                }
            }
        }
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

    let initial_selection = match app
        .voice
        .resolve_selection(ticket.agent_id.as_deref())
        .or_else(|err| {
            if ticket.agent_id.is_some() {
                Err(err)
            } else {
                app.voice.resolve_selection(None)
            }
        }) {
        Ok(sel) => sel,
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
    let visitor_token_id: Option<String> = if !can_act && v2_runtime.is_some() {
        match (&auth_ctx, &ticket.bearer) {
            (Some(ref ctx), Some(ref bearer)) => ctx.resolve_verified(bearer).map(|v| v.token_id),
            _ => None,
        }
    } else {
        None
    };
    let has_private_history = !can_act && visitor_token_id.is_some();
    let max_secs = initial_selection
        .config
        .max_call_secs_for_role(&ticket.role);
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

    let record_chamber_dir = chamber_dir_pin
        .as_ref()
        .map(|p| p.canonical_path().to_path_buf())
        .unwrap_or_else(|| chamber_path.clone());
    let mut record = CallRecord {
        call_id: call_id.clone(),
        chamber_id: chamber_id.clone(),
        chamber_dir: record_chamber_dir,
        chamber_dir_pin: chamber_dir_pin.clone(),
        chamber_name: chamber_name.clone(),
        chamber_generation: chamber_generation.clone(),
        caller: ticket.caller_name.clone(),
        started_at,
        duration_secs: 0,
        turns: Vec::new(),
        cited_files: Vec::new(),
        cited_urls: Vec::new(),
        created_todos: Vec::new(),
        call_request_id: ticket.call_request.as_ref().map(|r| r.id.clone()),
        call_request_subject: ticket.call_request.as_ref().map(|r| r.subject.clone()),
    };
    let mut retained_transcript_chars = 0usize;
    let mut committed_call_actions: Vec<String> = Vec::new();
    let mut live_notes: VecDeque<String> = VecDeque::new();
    let mut notes_sent = 0usize;
    if let Some(ref initial_note) = ticket.initial_context {
        notes_sent = 1;
        push_turn(
            &mut record,
            &mut retained_transcript_chars,
            format!("{} (note)", ticket.caller_name),
            initial_note,
        );
        push_live_note(&mut live_notes, format!("[Caller note]: {initial_note}"));
    }
    // Ticket-seeded context is pre-call metadata, not proof the operator spoke
    // or answered an outbound call.
    let initial_seeded_turns = record.turns.len();

    // Subscribe BEFORE the initial provider handshake so background outbox
    // updates arriving during connect are never missed (Discuss Visitors never
    // subscribe to internal hub broadcasts).
    let mut hub_events = can_act.then(|| app.tx.subscribe());

    let tools = tool_definitions(is_owner, can_act);
    let build_session_params =
        |sel: &ResolvedVoiceSelection, call_ctx: Option<&str>, allow_greeting: bool| {
            VoiceSessionParams {
                instructions: build_voice_instructions(
                    &chamber_name,
                    &ticket.caller_name,
                    is_owner,
                    can_act,
                    &hot_brief,
                    outbound_brief.as_deref(),
                    &sel.agent.languages,
                    call_ctx,
                ),
                tools: tools.clone(),
                hotwords: hotwords.clone(),
                greeting: allow_greeting
                    .then(|| {
                        build_voice_greeting(
                            &sel.opening,
                            &sel.agent.languages,
                            &chamber_name,
                            is_owner,
                            ticket.call_request.as_ref(),
                        )
                    })
                    .flatten(),
            }
        };

    let mut watchdog = tokio::time::interval(Duration::from_secs(REAUTH_POLL_SECS));
    watchdog.reset();
    let mut warned_cap = false;
    let mut caller_muted = false;
    let mut uplink_odd_byte: Option<u8> = None;
    let mut buffered_audio = Vec::new();
    let mut buffered_notes = Vec::new();
    let initial_context = format_call_context(&record.turns, &committed_call_actions, &live_notes);

    let (provider_handle, mut active_selection) = match connect_provider_cancellable(
        &app,
        &chamber_name,
        initial_selection,
        &mut client_rx,
        &client_out,
        auth_ctx.as_ref(),
        ticket.bearer.as_deref(),
        max_secs,
        start_instant,
        &mut warned_cap,
        &mut watchdog,
        &mut caller_muted,
        &mut uplink_odd_byte,
        &mut buffered_audio,
        &mut buffered_notes,
        |sel| build_session_params(sel, initial_context.as_deref(), true),
    )
    .await
    {
        ConnectOutcome::Connected {
            handle, selection, ..
        } => (handle, *selection),
        ConnectOutcome::Failed { message, .. } => {
            if let Some(ref mut g) = outbound_guard {
                g.finalize_now().await;
            }
            client_out
                .send_json_and_close(Some(&json!({ "type": "error", "message": message })))
                .await;
            return;
        }
        ConnectOutcome::ClientHangup
        | ConnectOutcome::ClientDisconnected
        | ConnectOutcome::TokenRevoked
        | ConnectOutcome::DurationLimitReached => {
            if let Some(ref mut g) = outbound_guard {
                g.finalize_now().await;
            }
            client_out.close().await;
            return;
        }
    };

    let mut provider_cmd = Some(provider_handle.cmd_tx);
    let mut provider_events = provider_handle.event_rx;
    let mut provider_shutdown = provider_handle.shutdown;

    let created_todos_log = Arc::new(Mutex::new(Vec::new()));
    let mutation_tracker = Arc::new(VoiceMutationTracker::new());
    let tool_ctx = Arc::new(ToolExecCtx {
        chamber_id: chamber_id.clone(),
        chamber_dir_pin,
        chamber_generation,
        caller_name: ticket.caller_name.clone(),
        call_id: call_id.clone(),
        is_owner,
        can_act,
        auth_role: ticket.auth_role.clone(),
        auth_ctx: auth_ctx.clone(),
        bearer: ticket.bearer.clone(),
        created_todos_log: Arc::clone(&created_todos_log),
        mutation_tracker: Arc::clone(&mutation_tracker),
        project: project.clone(),
        search: active_selection.config.search.clone(),
        app: app.clone(),
    });

    let short_id = &call_id[..call_id.len().min(8)];
    eprintln!(
        "[voice:{short_id}] started room={chamber_name} caller={} agent={} provider={} can_act={can_act}",
        ticket.caller_name,
        active_selection.agent.id,
        active_selection.factory.name()
    );

    // Own tool batches in JoinSets bounded by per-call + global semaphores so
    // read-only tools cancel quickly on agent switch while mutating batches
    // (`add_todo`, `submit_feedback`) finish and deliver their confirmation cards
    // and handoff context cleanly without forwarding obsolete provider call IDs.
    let mut tool_tasks: JoinSet<(Vec<ProviderToolCall>, Vec<ToolOutcome>)> = JoinSet::new();
    let mut mutating_tool_tasks: JoinSet<(Vec<ProviderToolCall>, Vec<ToolOutcome>)> =
        JoinSet::new();
    let mut emitted_todo_ids: std::collections::HashSet<u32> = std::collections::HashSet::new();
    let call_tool_sem = Arc::new(Semaphore::new(MAX_CALL_CONCURRENT_TOOLS));
    let global_tool_sem = app.voice.tool_semaphore();

    let mut pending_agent_text = String::new();
    let mut pending_user = PendingUserTranscript::default();
    let mut switch_downtime = Duration::ZERO;
    let mut provider_epoch: u64 = 0;
    let mut current_speaking_gen: Option<u64> = None;
    let mut awaiting_response_since: Option<Instant> = None;
    let record_call = can_act;
    let mut client_alive = true;
    let mut initial_ready_emitted = false;
    let mut client_ready_pending = true;
    let mut downlink_odd_byte: Option<u8> = None;
    let mut suppress_audio_until_next_speaking = false;
    let mut context_dirty = false;
    let mut pending_reconnect: Option<(ResolvedVoiceSelection, bool)> = None;

    for note in buffered_notes.drain(..) {
        if ingest_caller_note(
            &note,
            &ticket.caller_name,
            &mut notes_sent,
            &mut record,
            &mut retained_transcript_chars,
            &mut live_notes,
            &client_out,
        ) {
            context_dirty = true;
        }
    }
    if caller_muted {
        buffered_audio.clear();
        if let Some(ref tx) = provider_cmd {
            send_provider_ctrl(tx, ProviderCommand::Mute).await;
        }
    } else if !buffered_audio.is_empty() && !context_dirty {
        if let Some(ref tx) = provider_cmd {
            try_send_provider_audio(tx, std::mem::take(&mut buffered_audio));
        }
    }

    let exit_reason: &'static str = loop {
        if !client_out.is_alive() {
            client_alive = false;
            break "client writer stalled";
        }
        let awaiting_response = awaiting_response_since
            .is_some_and(|since| since.elapsed() < AWAITING_RESPONSE_SETTLE_TIMEOUT);
        if !awaiting_response {
            awaiting_response_since = None;
        }
        // Unify mid-call context injection (pasted notes + background chamber
        // updates) with `switch_agent` via one provider-agnostic reconnect path
        // once initial `ready` has been sent and the active turn + tools settle.
        if pending_reconnect.is_none()
            && context_dirty
            && initial_ready_emitted
            && !client_ready_pending
            && current_speaking_gen.is_none()
            && tool_tasks.is_empty()
            && mutating_tool_tasks.is_empty()
            && !awaiting_response
            && !pending_user.has_pending()
        {
            context_dirty = false;
            pending_reconnect = Some((active_selection.clone(), false));
        }
        if let Some((next_selection, announce_switch)) = pending_reconnect.take() {
            pending_user.flush_if_pending(
                &mut record,
                &mut retained_transcript_chars,
                ticket.caller_name.clone(),
            );
            if !pending_agent_text.trim().is_empty() {
                let text_out = if current_speaking_gen.is_some() {
                    format!("{} [interrupted]", pending_agent_text.trim())
                } else {
                    pending_agent_text.trim().to_string()
                };
                push_turn(
                    &mut record,
                    &mut retained_transcript_chars,
                    "Agent".into(),
                    &text_out,
                );
                pending_agent_text.clear();
            }
            pending_user = PendingUserTranscript::default();

            let switch_started_at = Instant::now();
            let was_speaking = current_speaking_gen.take().is_some();
            awaiting_response_since = None;
            downlink_odd_byte = None;
            suppress_audio_until_next_speaking = false;
            if announce_switch {
                uplink_odd_byte = None;
                buffered_audio.clear();
                client_ready_pending = true;
                if was_speaking {
                    if !client_out.cancel_audio_and_send_barge_in() {
                        client_alive = false;
                        break "client control queue overflow";
                    }
                } else {
                    client_out.flush_audio();
                }
                let _ = client_out.send_json(&json!({
                    "type": "state",
                    "state": "connecting",
                    "detail": "Switching voice agent…"
                }));
            }

            while let Some(joined) = tool_tasks.try_join_next() {
                if let Ok((calls, outcomes)) = joined {
                    let _ = apply_tool_outcomes(
                        calls,
                        outcomes,
                        &mut record,
                        &client_out,
                        &mut committed_call_actions,
                        &mut emitted_todo_ids,
                    );
                }
            }
            tool_tasks.abort_all();
            while tool_tasks.join_next().await.is_some() {}
            if let Some(old_tx) = provider_cmd.take() {
                send_provider_ctrl(&old_tx, ProviderCommand::Close).await;
                drop(old_tx);
            }
            if let Some(shutdown) = provider_shutdown.take() {
                shutdown.shutdown_and_wait(PROVIDER_SHUTDOWN_TIMEOUT).await;
            }
            let drain_deadline = tokio::time::Instant::now() + SWITCH_MUTATION_DRAIN_TIMEOUT;
            while !mutating_tool_tasks.is_empty() {
                match tokio::time::timeout_at(drain_deadline, mutating_tool_tasks.join_next()).await
                {
                    Ok(Some(Ok((calls, outcomes)))) => {
                        let _ = apply_tool_outcomes(
                            calls,
                            outcomes,
                            &mut record,
                            &client_out,
                            &mut committed_call_actions,
                            &mut emitted_todo_ids,
                        );
                    }
                    Ok(Some(Err(_))) => {}
                    Ok(None) => break,
                    Err(_) => {
                        mutating_tool_tasks.abort_all();
                        while mutating_tool_tasks.join_next().await.is_some() {}
                        mutation_tracker.drain().await;
                        break;
                    }
                }
            }
            let committed_todos_snapshot = created_todos_log
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone();
            for todo in committed_todos_snapshot {
                if emitted_todo_ids.insert(todo.id) {
                    let title = format!("TODO #{} ({})", todo.id, todo.at);
                    let _ = client_out.send_json(&json!({
                        "type": "card",
                        "id": uuid::Uuid::new_v4().to_string(),
                        "kind": "delegated",
                        "title": title,
                        "body": todo.text,
                        "source": Value::Null,
                    }));
                    let summary = format!(
                        "[add_todo]: TODO #{} ({}) — {}",
                        todo.id,
                        todo.at,
                        truncate_chars(&todo.text, 240)
                    );
                    push_committed_action(&mut committed_call_actions, summary);
                }
            }

            let prior_context =
                format_call_context(&record.turns, &committed_call_actions, &live_notes);
            let allow_greeting = !initial_ready_emitted && record.turns.is_empty();
            buffered_notes.clear();
            let connect_res = connect_provider_cancellable(
                &app,
                &chamber_name,
                next_selection,
                &mut client_rx,
                &client_out,
                auth_ctx.as_ref(),
                ticket.bearer.as_deref(),
                max_secs,
                start_instant,
                &mut warned_cap,
                &mut watchdog,
                &mut caller_muted,
                &mut uplink_odd_byte,
                &mut buffered_audio,
                &mut buffered_notes,
                |sel| build_session_params(sel, prior_context.as_deref(), allow_greeting),
            )
            .await;
            if client_out.first_pcm_delivered_at().is_some() {
                switch_downtime += switch_started_at.elapsed();
            }
            match connect_res {
                ConnectOutcome::Connected {
                    handle,
                    selection,
                    switched_agent,
                } => {
                    active_selection = *selection;
                    provider_epoch = provider_epoch.wrapping_add(1);
                    provider_cmd = Some(handle.cmd_tx);
                    provider_events = handle.event_rx;
                    provider_shutdown = handle.shutdown;
                    if announce_switch || switched_agent {
                        client_ready_pending = true;
                        eprintln!(
                            "[voice:{short_id}] switched room={chamber_name} agent={} provider={}",
                            active_selection.agent.id,
                            active_selection.factory.name()
                        );
                    }
                    for note in buffered_notes.drain(..) {
                        if ingest_caller_note(
                            &note,
                            &ticket.caller_name,
                            &mut notes_sent,
                            &mut record,
                            &mut retained_transcript_chars,
                            &mut live_notes,
                            &client_out,
                        ) {
                            context_dirty = true;
                        }
                    }
                    if caller_muted {
                        buffered_audio.clear();
                        if let Some(ref tx) = provider_cmd {
                            send_provider_ctrl(tx, ProviderCommand::Mute).await;
                        }
                    } else if !buffered_audio.is_empty() && !context_dirty {
                        if let Some(ref tx) = provider_cmd {
                            try_send_provider_audio(tx, std::mem::take(&mut buffered_audio));
                        }
                    }
                }
                ConnectOutcome::Failed { reason, message } => {
                    let _ = client_out.send_json(&json!({
                        "type": "error",
                        "message": message
                    }));
                    break reason;
                }
                ConnectOutcome::ClientHangup => break "client hangup",
                ConnectOutcome::ClientDisconnected => {
                    client_alive = false;
                    break "client ws close";
                }
                ConnectOutcome::TokenRevoked => break "token revoked",
                ConnectOutcome::DurationLimitReached => break "duration limit reached",
            }
            continue;
        }
        let settle_deadline = awaiting_response_since
            .filter(|_| context_dirty)
            .map(|since| tokio::time::Instant::from_std(since + AWAITING_RESPONSE_SETTLE_TIMEOUT));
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
                                if let Some(ref tx) = provider_cmd {
                                    try_send_provider_audio(tx, aligned);
                                }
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
                                    caller_muted = true;
                                    uplink_odd_byte = None;
                                    if let Some(ref tx) = provider_cmd {
                                        send_provider_ctrl(tx, ProviderCommand::Mute).await;
                                    }
                                }
                                "unmute" => {
                                    caller_muted = false;
                                    if let Some(ref tx) = provider_cmd {
                                        send_provider_ctrl(tx, ProviderCommand::Unmute).await;
                                    }
                                }
                                "interrupt" => {
                                    downlink_odd_byte = None;
                                    suppress_audio_until_next_speaking = true;
                                    client_out.flush_audio();
                                    if let Some(ref tx) = provider_cmd {
                                        send_provider_ctrl(tx, ProviderCommand::CancelResponse)
                                            .await;
                                    }
                                }
                                "switch_agent" => {
                                    let target_id = val
                                        .get("agent_id")
                                        .and_then(Value::as_str)
                                        .unwrap_or("")
                                        .trim();
                                    if target_id.is_empty() || target_id == active_selection.agent.id {
                                        continue;
                                    }
                                    match app.voice.resolve_selection(Some(target_id)) {
                                        Ok(next_sel) => {
                                            context_dirty = false;
                                            pending_reconnect = Some((next_sel, true));
                                        }
                                        Err(err) => {
                                            let _ = client_out.send_json(&json!({
                                                "type": "warning",
                                                "message": format!("Could not switch voice agent: {err}")
                                            }));
                                        }
                                    }
                                }
                                "note" => {
                                    if let Some(note) = crate::hub::voice::normalize_note_text(
                                        val.get("text").and_then(Value::as_str),
                                    ) {
                                        let had_pending_speech = pending_user.has_pending();
                                        // Keep pending ASR identity independent of pasted
                                        // notes (notes use speaker `"{caller} (note)"`).
                                        pending_user.flush_if_pending(
                                            &mut record,
                                            &mut retained_transcript_chars,
                                            ticket.caller_name.clone(),
                                        );
                                        if ingest_caller_note(
                                            &note,
                                            &ticket.caller_name,
                                            &mut notes_sent,
                                            &mut record,
                                            &mut retained_transcript_chars,
                                            &mut live_notes,
                                            &client_out,
                                        ) {
                                            if let Some(ref mut g) = outbound_guard {
                                                g.mark_operator_responded();
                                            }
                                            if had_pending_speech {
                                                awaiting_response_since = Some(Instant::now());
                                            }
                                            context_dirty = true;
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
                        if !client_ready_pending {
                            continue;
                        }
                        client_ready_pending = false;
                        if !client_out.send_critical_json(&json!({
                            "type": "ready",
                            "call_id": call_id,
                            "provider": active_selection.factory.name(),
                            "agent": active_selection.agent,
                            "voice_agents": active_selection.all_agents,
                            "access": ticket.role.access_label(),
                            "can_act": can_act,
                            "recorded": can_act || has_private_history,
                            "private_history": has_private_history,
                            "max_secs": max_secs,
                            "audio_end_supported": true,
                        })) || !client_out
                            .send_critical_json(&json!({ "type": "state", "state": "listening" }))
                        {
                            client_alive = false;
                            break "client control queue overflow";
                        }
                        if !initial_ready_emitted {
                            initial_ready_emitted = true;
                            if let Some(ref note) = ticket.initial_context {
                                let _ = client_out.send_json(&json!({
                                    "type": "caption",
                                    "speaker": "user",
                                    "text": note,
                                    "final": true,
                                    "source": "note",
                                }));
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
                    }
                    ProviderEvent::SpeakingStarted => {
                        awaiting_response_since = None;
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
                        awaiting_response_since = None;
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
                        awaiting_response_since = None;
                        downlink_odd_byte = None;
                        let was_suppressed = suppress_audio_until_next_speaking;
                        suppress_audio_until_next_speaking = false;
                        current_speaking_gen = None;
                        pending_user.on_agent_turn_finished();
                        if !pending_agent_text.trim().is_empty() {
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
                        if tool_tasks.is_empty()
                            && mutating_tool_tasks.is_empty()
                            && !client_out.send_critical_json(
                                &json!({ "type": "state", "state": "listening" }),
                            )
                        {
                            client_alive = false;
                            break "client control queue overflow";
                        }
                    }
                    ProviderEvent::UserTranscript { text, is_final, utterance_id } => {
                        if is_final {
                            awaiting_response_since = Some(Instant::now());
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
                            if provider_epoch > 0 {
                                payload["utterance_id"] = json!(format!("p{provider_epoch}:{uid}"));
                            } else {
                                payload["utterance_id"] = json!(uid);
                            }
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
                        // Log tool names only — never raw arguments — so private
                        // visitor queries, cards, or feedback never land in daemon logs.
                        let tool_names: Vec<&str> = calls.iter().map(|c| c.name.as_str()).collect();
                        eprintln!(
                            "[voice:{short_id}] room={chamber_name} tool_calls=[{}]",
                            tool_names.join(", ")
                        );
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
                        if tool_tasks.len() + mutating_tool_tasks.len() >= MAX_CALL_CONCURRENT_TOOLS
                        {
                            let busy_results: Vec<ProviderToolResult> = calls
                                .into_iter()
                                .map(|c| ProviderToolResult {
                                    call_id: c.call_id,
                                    output: "Error: too many concurrent tool calls in flight; try again shortly.".into(),
                                })
                                .collect();
                            if let Some(ref tx) = provider_cmd {
                                send_provider_ctrl(
                                    tx,
                                    ProviderCommand::SendToolResults(busy_results),
                                )
                                .await;
                            }
                            continue;
                        }
                        let has_mutation = calls
                            .iter()
                            .any(|c| matches!(c.name.as_str(), "add_todo" | "submit_feedback"));
                        let ctx = Arc::clone(&tool_ctx);
                        let call_sem = Arc::clone(&call_tool_sem);
                        let global_sem = Arc::clone(&global_tool_sem);
                        let target_set = if has_mutation {
                            &mut mutating_tool_tasks
                        } else {
                            &mut tool_tasks
                        };
                        target_set.spawn(async move {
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
                    let results = apply_tool_outcomes(
                        calls,
                        outcomes,
                        &mut record,
                        &client_out,
                        &mut committed_call_actions,
                        &mut emitted_todo_ids,
                    );
                    if let Some(ref tx) = provider_cmd {
                        awaiting_response_since = Some(Instant::now());
                        send_provider_ctrl(tx, ProviderCommand::SendToolResults(results)).await;
                    }
                }
            }

            // 2c. Completed mutating tool batches (`add_todo`, `submit_feedback`)
            Some(joined) = mutating_tool_tasks.join_next(), if !mutating_tool_tasks.is_empty() => {
                if let Ok((calls, outcomes)) = joined {
                    let results = apply_tool_outcomes(
                        calls,
                        outcomes,
                        &mut record,
                        &client_out,
                        &mut committed_call_actions,
                        &mut emitted_todo_ids,
                    );
                    if let Some(ref tx) = provider_cmd {
                        awaiting_response_since = Some(Instant::now());
                        send_provider_ctrl(tx, ProviderCommand::SendToolResults(results)).await;
                    }
                }
            }

            // 2d. Wake once the post-ASR / post-tool settle window expires so a
            //     deferred silent context refresh runs even if the provider stays quiet.
            _ = async {
                match settle_deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending().await,
                }
            }, if settle_deadline.is_some() => {
                awaiting_response_since = None;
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
                match sse {
                    Ok(SseEvent::NewMessage {
                        chamber_id: ev_chamber,
                        direction,
                        from,
                        subject,
                        body,
                        kind,
                        ..
                    }) => {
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
                            push_live_note(
                                &mut live_notes,
                                format!(
                                    "[Background chamber agent update from {from}]: {}",
                                    truncate_chars(&body, 1_200)
                                ),
                            );
                            context_dirty = true;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                        eprintln!(
                            "[voice:{short_id}] room={chamber_name} hub broadcast lagged by {skipped} events"
                        );
                    }
                    _ => {}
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
    let briefing_elapsed_secs = client_out
        .first_pcm_delivered_at()
        .map(|first| first.elapsed().saturating_sub(switch_downtime).as_secs())
        .unwrap_or(0);

    // Immediately drop any queued downlink audio on loop exit so a client that
    // just hung up never keeps receiving buffered PCM during teardown/summary.
    client_out.flush_audio();

    // Cancel unstarted blocking mutations, abort async tool wrappers, and drain
    // every blocking mutation worker that already entered its commit phase
    // BEFORE snapshotting `created_todos_log` so no committed TODO can ever be
    // omitted from the final call record (Round 78 P2-12, P2-13).
    mutation_tracker.cancel();
    tool_tasks.abort_all();
    while tool_tasks.join_next().await.is_some() {}
    mutating_tool_tasks.abort_all();
    while mutating_tool_tasks.join_next().await.is_some() {}
    mutation_tracker.drain().await;

    // Flush any partial user or agent turn still buffered at disconnect and
    // reconcile every TODO that committed before teardown.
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
    record.created_todos = created_todos_log
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();

    // Shut down the provider transport cleanly and await bounded exit BEFORE
    // releasing the concurrency permit so a replacement call never overlaps a
    // still-live upstream provider socket.
    if let Some(tx) = provider_cmd.take() {
        send_provider_ctrl(&tx, ProviderCommand::Close).await;
        drop(tx);
    }
    if let Some(shutdown) = provider_shutdown.take() {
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
    // Count the call as answered/completed when the operator spoke (including a
    // partial streaming ASR turn flushed above), created a TODO, OR listened
    // for at least 5 seconds AFTER the first downlink PCM audio frame actually
    // reached the client socket (excluding any post-audio switch downtime).
    let operator_spoke = record.turns[initial_seeded_turns..]
        .iter()
        .any(|t| t.speaker != "Agent");
    let heard_briefing = briefing_elapsed_secs >= 5;
    if operator_spoke || !record.created_todos.is_empty() || heard_briefing {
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

    let summarizer = active_selection.config.summarizer.clone();
    let summary_event = if !record_call {
        // Discuss-only Visitors: never touch shared room `messages` or
        // `<chamber>/calls/`. On Cryohub v2 with a verified visitor token, save
        // a private summary + transcript strictly to `visitor_calls` so the
        // visitor can review their own call history later.
        if let (Some(ref v2), Some(tok_id)) = (&v2_runtime, visitor_token_id) {
            match crate::hub::voice::summary::finalize_visitor_call_v2(
                Arc::clone(v2),
                tok_id,
                record,
                summarizer,
            )
            .await
            {
                Ok(Some(cid)) if client_alive => Some(json!({
                    "type": "summary_ready",
                    "message_id": cid,
                    "private_history": true,
                    "reason": exit_reason,
                })),
                Ok(_) if client_alive => Some(json!({
                    "type": "summary_ready",
                    "message_id": "",
                    "private_history": true,
                    "reason": exit_reason,
                })),
                Ok(_) => None,
                Err(err) => {
                    eprintln!(
                        "[voice:{short_id}] failed to finalize private visitor call summary: {err:#}"
                    );
                    client_alive.then(|| {
                        json!({ "type": "summary_ready", "message_id": "", "reason": exit_reason })
                    })
                }
            }
        } else {
            client_alive.then(
                || json!({ "type": "summary_ready", "message_id": "", "reason": exit_reason }),
            )
        }
    } else if skip_unanswered_outbound_summary {
        // The operator hung up before speaking on an outbound call; the chamber
        // agent is already woken to post a concise text summary — skip writing
        // a redundant assistant-only greeting Call Summary.
        None
    } else if let Some(ref v2) = v2_runtime {
        match crate::hub::voice::summary::finalize_call_v2(Arc::clone(v2), record, summarizer).await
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
        match finalize_call(record, summarizer.clone(), app.tx.clone()).await {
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
                    summarizer,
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
