//! Active 1-on-1 voice call session orchestrator.
//!
//! Bridges a caller's WebSocket (`/api/chambers/{id}/voice`) to the active
//! [`crate::hub::voice::provider::VoiceProviderFactory`], executes bounded
//! project/web/delegation tools, pushes visual companion cards, listens for
//! live chamber-agent outbox replies, enforces call caps and token revocation
//! independently of WebSocket backpressure, and guarantees generation-checked
//! post-call transcript + summary finalization.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::ws::{Message as AxumWsMessage, WebSocket};
use chrono::Local;
use futures_util::future::join_all;
use futures_util::{Sink, SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::{mpsc, Notify, Semaphore};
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
const MAX_CLIENT_CTRL_QUEUE: usize = 128;
const MAX_CLIENT_CRITICAL_CTRL_QUEUE: usize = 256;
/// Realtime TTS providers (e.g. Doubao Seed Realtime) burst speech at 10-15x
/// real time (~1.6 MB for a 33 s reply in ~2.7 s). Buffer up to 4 MiB of
/// downlink payload (~87 s of 24 kHz s16le mono PCM) per call inside
/// `OutboundQueue` so cross-region/mobile links never drop mid-sentence chunks.
/// Individual downlink chunks are capped at 256 KiB; note aggregate memory per
/// call also includes Vec spare capacity, at most one in-flight frame, and the
/// upstream provider event channel.
const MAX_CLIENT_AUDIO_BYTES_QUEUED: usize = 4 * 1024 * 1024;
const MAX_CLIENT_AUDIO_FRAMES_QUEUED: usize = 2048;
const MAX_DOWNLINK_AUDIO_CHUNK_BYTES: usize = 256 * 1024;
const MAX_CALL_CONCURRENT_TOOLS: usize = 4;
const MAX_CLIENT_AUDIO_BYTES: usize = 32 * 1024;
const MAX_NOTE_CHARS: usize = 1_000;
const MAX_NOTES_PER_CALL: usize = 60;
const MAX_TRANSCRIPT_TURNS: usize = 250;
const MAX_TRANSCRIPT_CHARS: usize = 64_000;
const MAX_PENDING_AGENT_BYTES: usize = 16_000;
const MAX_PENDING_USER_CHARS: usize = 4_000;
const LATE_FINAL_WINDOW: Duration = Duration::from_secs(4);

enum AudioQueueItem {
    AudioStart(u64),
    Pcm(Vec<u8>),
    AudioEnd(u64),
}

enum NextOutbound {
    Msg(AxumWsMessage),
    Empty,
    Closed,
}

#[derive(Default)]
struct OutboundQueueState {
    ctrl: VecDeque<AxumWsMessage>,
    audio: VecDeque<AudioQueueItem>,
    audio_bytes: usize,
    audio_gen: u64,
    dropped_audio_frames: u64,
    closing: bool,
    closed: bool,
}

/// Single-mutex ordered outbound queue bridging the voice session loop and the
/// dedicated client WebSocket writer task.
///
/// Keeping `ctrl`, `audio`, and `audio_gen` under one mutex guarantees atomic
/// barge-in ordering (clearing stale PCM and enqueuing `barge_in` happen in one
/// critical section so post-barge-in audio can never overtake `barge_in`),
/// ordered `audio_end` delivery strictly after the last PCM frame of a turn,
/// and deallocation/logging strictly outside the lock.
struct OutboundQueue {
    state: Mutex<OutboundQueueState>,
    notify: Notify,
}

impl OutboundQueue {
    fn new() -> Self {
        Self {
            state: Mutex::new(OutboundQueueState::default()),
            notify: Notify::new(),
        }
    }

    fn is_alive(&self) -> bool {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        !guard.closed
    }

    fn push_ctrl(&self, msg: AxumWsMessage, critical: bool) -> bool {
        let limit = if critical {
            MAX_CLIENT_CRITICAL_CTRL_QUEUE
        } else {
            MAX_CLIENT_CTRL_QUEUE
        };
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if guard.closed || guard.closing || guard.ctrl.len() >= limit {
            return false;
        }
        guard.ctrl.push_back(msg);
        drop(guard);
        self.notify.notify_one();
        true
    }

    fn push_audio(&self, pcm: Vec<u8>) -> bool {
        if pcm.is_empty() {
            return true;
        }
        let chunks: Vec<Vec<u8>> = if pcm.len() <= MAX_DOWNLINK_AUDIO_CHUNK_BYTES {
            vec![pcm]
        } else {
            // Split oversized frames on even 16-bit sample boundaries.
            let step = MAX_DOWNLINK_AUDIO_CHUNK_BYTES & !1;
            pcm.chunks(step).map(|c| c.to_vec()).collect()
        };

        let mut log_info: Option<(usize, usize, u64)> = None;
        let mut rejected: Vec<Vec<u8>> = Vec::new();
        let mut pushed_any = false;
        let mut closed = false;
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.closed || guard.closing {
                closed = true;
                rejected = chunks;
            } else {
                for chunk in chunks {
                    let len = chunk.len();
                    if guard.audio_bytes.saturating_add(len) > MAX_CLIENT_AUDIO_BYTES_QUEUED
                        || guard.audio.len() >= MAX_CLIENT_AUDIO_FRAMES_QUEUED
                    {
                        guard.dropped_audio_frames += 1;
                        let dropped = guard.dropped_audio_frames;
                        if dropped == 1 || dropped.is_multiple_of(32) {
                            log_info = Some((guard.audio.len(), guard.audio_bytes, dropped));
                        }
                        // Drop rejected payload outside the mutex critical section.
                        rejected.push(chunk);
                        continue;
                    }
                    guard.audio_bytes += len;
                    guard.audio.push_back(AudioQueueItem::Pcm(chunk));
                    pushed_any = true;
                }
            }
        }
        drop(rejected);
        if closed {
            return false;
        }
        if let Some((frames, bytes, dropped)) = log_info {
            eprintln!(
                "[voice:audio] outbound queue full ({frames} frames, {bytes} bytes); dropped {dropped} chunk(s)"
            );
        }
        if pushed_any {
            self.notify.notify_one();
        }
        true
    }

    /// Evict the most recent queued PCM chunk to make room for a generation
    /// marker (`AudioStart` / `AudioEnd`) without ever discarding an existing
    /// generation marker.
    fn evict_last_pcm(guard: &mut OutboundQueueState) -> Option<AudioQueueItem> {
        let pos = guard
            .audio
            .iter()
            .rposition(|item| matches!(item, AudioQueueItem::Pcm(_)))?;
        let item = guard.audio.remove(pos)?;
        if let AudioQueueItem::Pcm(ref pcm) = item {
            guard.audio_bytes = guard.audio_bytes.saturating_sub(pcm.len());
        }
        Some(item)
    }

    /// Enqueue a generation-tagged end-of-response audio marker strictly after
    /// all PCM frames already queued for the current response. If the audio
    /// queue is full of PCM frames, evict the final PCM frame (outside the lock)
    /// so the end marker is never silently discarded and the client always
    /// transitions cleanly out of audible playback.
    fn push_audio_end(&self) -> bool {
        let mut evicted: Option<AudioQueueItem> = None;
        let ok = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.closed || guard.closing {
                false
            } else {
                let gen = guard.audio_gen;
                if let Some(AudioQueueItem::AudioEnd(prev_gen)) = guard.audio.back_mut() {
                    *prev_gen = gen;
                } else {
                    if guard.audio.len() >= MAX_CLIENT_AUDIO_FRAMES_QUEUED {
                        evicted = Self::evict_last_pcm(&mut guard);
                    }
                    guard.audio.push_back(AudioQueueItem::AudioEnd(gen));
                }
                true
            }
        };
        drop(evicted);
        if ok {
            self.notify.notify_one();
        }
        ok
    }

    /// Advance `audio_gen`, push an ordered `AudioStart(gen)` bracket into the
    /// FIFO audio queue (strictly AFTER any still-queued PCM of an earlier
    /// response), and atomically enqueue a generation-tagged `state: speaking`
    /// control frame.
    fn begin_speaking(&self) -> bool {
        let mut evicted: Option<AudioQueueItem> = None;
        let ok = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.closed || guard.closing || guard.ctrl.len() >= MAX_CLIENT_CRITICAL_CTRL_QUEUE {
                false
            } else {
                guard.audio_gen = guard.audio_gen.wrapping_add(1);
                let gen = guard.audio_gen;
                if guard.audio.len() >= MAX_CLIENT_AUDIO_FRAMES_QUEUED {
                    evicted = Self::evict_last_pcm(&mut guard);
                }
                guard.audio.push_back(AudioQueueItem::AudioStart(gen));
                guard.ctrl.push_back(AxumWsMessage::Text(
                    json!({ "type": "state", "state": "speaking", "gen": gen })
                        .to_string()
                        .into(),
                ));
                true
            }
        };
        drop(evicted);
        if ok {
            self.notify.notify_one();
        }
        ok
    }

    /// Detach all queued downlink audio under the lock and drop it outside the
    /// critical section, advancing `audio_gen`.
    fn flush_audio(&self) -> usize {
        let detached = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.audio_bytes = 0;
            guard.audio_gen = guard.audio_gen.wrapping_add(1);
            std::mem::take(&mut guard.audio)
        };
        let cleared = detached.len();
        drop(detached);
        cleared
    }

    /// Atomically clear all queued stale audio, advance `audio_gen`, and enqueue
    /// critical `barge_in` + `state: listening` frames so no new-generation PCM
    /// can ever be dequeued ahead of `barge_in`.
    fn cancel_audio_and_send_barge_in(&self) -> bool {
        let (ok, detached) = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let detached = std::mem::take(&mut guard.audio);
            guard.audio_bytes = 0;
            guard.audio_gen = guard.audio_gen.wrapping_add(1);
            let gen = guard.audio_gen;
            if guard.closed
                || guard.closing
                || guard.ctrl.len() + 2 > MAX_CLIENT_CRITICAL_CTRL_QUEUE
            {
                (false, detached)
            } else {
                guard.ctrl.push_back(AxumWsMessage::Text(
                    json!({ "type": "barge_in", "gen": gen }).to_string().into(),
                ));
                guard.ctrl.push_back(AxumWsMessage::Text(
                    json!({ "type": "state", "state": "listening" })
                        .to_string()
                        .into(),
                ));
                (true, detached)
            }
        };
        drop(detached);
        if ok {
            self.notify.notify_one();
        }
        ok
    }

    fn begin_close(&self, final_json: Option<&Value>) {
        let detached = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let detached = std::mem::take(&mut guard.audio);
            guard.audio_bytes = 0;
            guard.audio_gen = guard.audio_gen.wrapping_add(1);
            if !guard.closed && !guard.closing {
                if let Some(v) = final_json {
                    guard
                        .ctrl
                        .push_back(AxumWsMessage::Text(v.to_string().into()));
                }
                guard.ctrl.push_back(AxumWsMessage::Close(None));
                guard.closing = true;
            }
            detached
        };
        drop(detached);
        self.notify.notify_waiters();
    }

    fn pop_next(&self) -> NextOutbound {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if guard.closed {
            return NextOutbound::Closed;
        }
        if let Some(msg) = guard.ctrl.pop_front() {
            return NextOutbound::Msg(msg);
        }
        if guard.closing {
            return NextOutbound::Closed;
        }
        if let Some(item) = guard.audio.pop_front() {
            return match item {
                AudioQueueItem::AudioStart(gen) => NextOutbound::Msg(AxumWsMessage::Text(
                    json!({ "type": "audio_start", "gen": gen })
                        .to_string()
                        .into(),
                )),
                AudioQueueItem::Pcm(pcm) => {
                    guard.audio_bytes = guard.audio_bytes.saturating_sub(pcm.len());
                    NextOutbound::Msg(AxumWsMessage::Binary(pcm.into()))
                }
                AudioQueueItem::AudioEnd(gen) => NextOutbound::Msg(AxumWsMessage::Text(
                    json!({ "type": "audio_end", "gen": gen })
                        .to_string()
                        .into(),
                )),
            };
        }
        NextOutbound::Empty
    }

    fn mark_closed(&self) {
        let detached = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.closed = true;
            guard.closing = true;
            guard.audio_bytes = 0;
            let audio = std::mem::take(&mut guard.audio);
            let ctrl = std::mem::take(&mut guard.ctrl);
            (audio, ctrl)
        };
        drop(detached);
        self.notify.notify_waiters();
    }
}

/// Bounded, non-blocking outbound writer for the client WebSocket.
///
/// Running socket writes in a dedicated task with a per-frame deadline ensures
/// a slow or stalled mobile client never blocks the session loop from firing
/// revocation checks, duration caps, or provider shutdown.
struct OutboundClient {
    queue: Arc<OutboundQueue>,
    writer_task: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for OutboundClient {
    fn drop(&mut self) {
        self.queue.begin_close(None);
    }
}

impl OutboundClient {
    fn spawn(sink: futures_util::stream::SplitSink<WebSocket, AxumWsMessage>) -> Self {
        Self::spawn_with_sink(sink)
    }

    fn spawn_with_sink<S, E>(mut sink: S) -> Self
    where
        S: Sink<AxumWsMessage, Error = E> + Unpin + Send + 'static,
    {
        let queue = Arc::new(OutboundQueue::new());
        let writer_queue = Arc::clone(&queue);
        let writer_task = tokio::spawn(async move {
            loop {
                let next_msg = loop {
                    // Register waiter BEFORE locking so any concurrent enqueue
                    // or close either appears in `pop_next()` or wakes `notified`.
                    let notified = writer_queue.notify.notified();
                    tokio::pin!(notified);
                    notified.as_mut().enable();

                    match writer_queue.pop_next() {
                        NextOutbound::Msg(msg) => break Some(msg),
                        NextOutbound::Closed => break None,
                        NextOutbound::Empty => notified.await,
                    }
                };
                let Some(next_msg) = next_msg else {
                    break;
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
            writer_queue.mark_closed();
            let _ = tokio::time::timeout(Duration::from_secs(1), sink.close()).await;
        });
        Self {
            queue,
            writer_task: Some(writer_task),
        }
    }

    fn is_alive(&self) -> bool {
        self.queue.is_alive()
    }

    fn send_json(&self, val: &Value) -> bool {
        self.queue
            .push_ctrl(AxumWsMessage::Text(val.to_string().into()), false)
    }

    fn send_critical_json(&self, val: &Value) -> bool {
        self.queue
            .push_ctrl(AxumWsMessage::Text(val.to_string().into()), true)
    }

    fn send_pong(&self, payload: axum::body::Bytes) -> bool {
        self.queue.push_ctrl(AxumWsMessage::Pong(payload), false)
    }

    /// Drop any queued downlink PCM chunks immediately (e.g. on manual
    /// interrupt or session loop teardown).
    fn flush_audio(&self) {
        let _ = self.queue.flush_audio();
    }

    /// Atomically advance response generation and enqueue `state: speaking`.
    fn begin_speaking(&self) -> bool {
        self.queue.begin_speaking()
    }

    /// Atomically flush queued audio and enqueue `barge_in` + `state: listening`.
    fn cancel_audio_and_send_barge_in(&self) -> bool {
        self.queue.cancel_audio_and_send_barge_in()
    }

    /// Best-effort bounded audio send: absorbs fast TTS bursts without dropping
    /// chunks under normal network links, while staying bounded if a client
    /// stalls. Returns `false` only if the writer task itself has terminated.
    fn send_audio(&self, pcm: Vec<u8>) -> bool {
        self.queue.push_audio(pcm)
    }

    /// Enqueue an ordered `audio_end` marker strictly after the last PCM frame
    /// of the completed response so short tails always flush cleanly.
    fn send_audio_end(&self) -> bool {
        self.queue.push_audio_end()
    }

    async fn send_json_and_close(mut self, val: Option<&Value>) {
        self.queue.begin_close(val);
        if let Some(handle) = self.writer_task.take() {
            let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
        }
    }

    async fn close(self) {
        self.send_json_and_close(None).await;
    }
}

/// Preserve 16-bit s16le sample framing across arbitrary byte-stream chunks by
/// carrying over a single trailing odd byte into the next chunk.
fn align_pcm16_stream(carry: &mut Option<u8>, incoming: &[u8]) -> Vec<u8> {
    if incoming.is_empty() {
        return Vec::new();
    }
    let total = incoming.len() + usize::from(carry.is_some());
    if total < 2 {
        *carry = Some(incoming[0]);
        return Vec::new();
    }
    let even_len = total & !1;
    let mut out = Vec::with_capacity(even_len);
    if let Some(b) = carry.take() {
        out.push(b);
    }
    let take_from_incoming = even_len - out.len();
    out.extend_from_slice(&incoming[..take_from_incoming]);
    if take_from_incoming < incoming.len() {
        *carry = Some(incoming[take_from_incoming]);
    }
    out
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
                    }
                    ProviderEvent::SpeakingCanceled => {
                        downlink_odd_byte = None;
                        suppress_audio_until_next_speaking = false;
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

    // Immediately drop any queued downlink audio on loop exit so a client that
    // just hung up never keeps receiving buffered PCM during teardown/summary.
    client_out.flush_audio();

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

fn normalize_asr_chars(text: &str) -> Vec<char> {
    text.chars()
        .filter(|c| {
            !c.is_whitespace()
                && *c != '\u{FEFF}'
                && !matches!(
                    c,
                    '，' | '。'
                        | '！'
                        | '？'
                        | ','
                        | '.'
                        | '!'
                        | '?'
                        | '、'
                        | '；'
                        | ';'
                        | '：'
                        | ':'
                        | '「'
                        | '」'
                        | '『'
                        | '』'
                        | '"'
                        | '\''
                        | '“'
                        | '”'
                        | '‘'
                        | '’'
                        | '('
                        | ')'
                        | '（'
                        | '）'
                        | '【'
                        | '】'
                        | '['
                        | ']'
                )
        })
        .flat_map(|c| match c {
            '零' | '〇' => '0'.to_lowercase(),
            '一' => '1'.to_lowercase(),
            '二' | '两' => '2'.to_lowercase(),
            '三' => '3'.to_lowercase(),
            '四' => '4'.to_lowercase(),
            '五' => '5'.to_lowercase(),
            '六' => '6'.to_lowercase(),
            '七' => '7'.to_lowercase(),
            '八' => '8'.to_lowercase(),
            '九' => '9'.to_lowercase(),
            other => other.to_lowercase(),
        })
        .collect()
}

fn lcs_char_len(a: &[char], b: &[char]) -> usize {
    if a.is_empty() || b.is_empty() {
        return 0;
    }
    // Cap both inputs to their trailing 200 Unicode scalar values (matching
    // `voiceCaptions.ts`) so long transcripts inspect the actual tail consistently.
    let s1 = if a.len() > 200 {
        &a[a.len() - 200..]
    } else {
        a
    };
    let s2 = if b.len() > 200 {
        &b[b.len() - 200..]
    } else {
        b
    };
    let mut prev = vec![0usize; s2.len() + 1];
    let mut curr = vec![0usize; s2.len() + 1];
    for &ca in s1 {
        for (j, &cb) in s2.iter().enumerate() {
            curr[j + 1] = if ca == cb {
                prev[j] + 1
            } else {
                prev[j + 1].max(curr[j])
            };
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[s2.len()]
}

fn is_echo_prefix_trimmed_revision_chars(a: &[char], b: &[char]) -> bool {
    if b.len() < 6 || a.len() < b.len() + 3 {
        return false;
    }
    let tail_start = a.len().saturating_sub(b.len() + 4);
    let a_tail = &a[tail_start..];
    let b_cmp = if b.len() > 200 {
        &b[b.len() - 200..]
    } else {
        b
    };
    lcs_char_len(a_tail, b_cmp) * 100 >= b_cmp.len() * 85
}

/// Extract an ordered sequence of polarity-bearing tokens (English negation
/// words/contractions, CJK negation chars, and CJK action/polarity bigrams) so
/// strict cross-turn matching rejects both single-term flips (`启用` <-> `停用`)
/// and swapped compound instructions (`开启A，关闭B` <-> `关闭A，开启B`).
fn polarity_sequence(text: &str) -> Vec<&'static str> {
    let mut seq: Vec<&'static str> = Vec::new();
    let mut ascii_word = String::new();
    let flush_word = |word: &mut String, out: &mut Vec<&'static str>| {
        if word.is_empty() {
            return;
        }
        let is_neg = word.ends_with("n't")
            || matches!(
                word.as_str(),
                "no" | "not"
                    | "never"
                    | "none"
                    | "nothing"
                    | "neither"
                    | "nor"
                    | "without"
                    | "dont"
                    | "cant"
                    | "cannot"
                    | "wont"
                    | "mustnt"
                    | "neednt"
                    | "mightnt"
                    | "shant"
                    | "oughtnt"
                    | "darent"
                    | "aint"
                    | "shouldnt"
                    | "wouldnt"
                    | "couldnt"
                    | "isnt"
                    | "arent"
                    | "wasnt"
                    | "werent"
                    | "didnt"
                    | "doesnt"
                    | "havent"
                    | "hasnt"
                    | "hadnt"
            );
        if is_neg {
            out.push("NEG");
        }
        word.clear();
    };
    let mut prev_char: Option<char> = None;
    for c in text.chars() {
        if c.is_ascii_alphanumeric() || c == '\'' || c == '’' {
            let mapped = if c == '’' { '\'' } else { c };
            for lc in mapped.to_lowercase() {
                ascii_word.push(lc);
            }
        } else {
            flush_word(&mut ascii_word, &mut seq);
            if matches!(c, '不' | '别' | '没' | '莫' | '勿' | '非' | '未') {
                seq.push("CJK_NEG");
            }
            if let Some(p) = prev_char {
                if let Some(tag) = match (p, c) {
                    // Positive / initiate action bigrams
                    ('开', '启') => Some("开启"),
                    ('开', '始') => Some("开始"),
                    ('启', '用') => Some("启用"),
                    ('启', '动') => Some("启动"),
                    ('打', '开') => Some("打开"),
                    ('允', '许') => Some("允许"),
                    ('同', '意') => Some("同意"),
                    ('批', '准') => Some("批准"),
                    ('继', '续') => Some("继续"),
                    ('保', '留') => Some("保留"),
                    ('上', '线') => Some("上线"),
                    ('部', '署') => Some("部署"),
                    ('发', '布') => Some("发布"),
                    ('合', '并') => Some("合并"),
                    ('通', '过') => Some("通过"),
                    // Negative / stop / reverse action bigrams
                    ('关', '闭') => Some("关闭"),
                    ('关', '掉') => Some("关掉"),
                    ('停', '止') => Some("停止"),
                    ('停', '用') => Some("停用"),
                    ('终', '止') => Some("终止"),
                    ('禁', '用') => Some("禁用"),
                    ('禁', '止') => Some("禁止"),
                    ('取', '消') => Some("取消"),
                    ('删', '除') => Some("删除"),
                    ('拒', '绝') => Some("拒绝"),
                    ('暂', '停') => Some("暂停"),
                    ('撤', '销') => Some("撤销"),
                    ('撤', '回') => Some("撤回"),
                    ('回', '滚') => Some("回滚"),
                    ('下', '线') => Some("下线"),
                    ('废', '弃') => Some("废弃"),
                    _ => None,
                } {
                    seq.push(tag);
                }
            }
        }
        prev_char = Some(c);
    }
    flush_word(&mut ascii_word, &mut seq);
    seq
}

/// Extract canonical lowercase ASCII alphanumeric words (mapping CJK digits to
/// ASCII digits and expanding common English `n't` contractions) so strict
/// cross-turn matching rejects word substitutions such as
/// `"Start automatic deployment"` -> `"Stop automatic deployment"` or
/// `"Deploy v1"` -> `"Deploy v2"`, while still accepting punctuation/casing/
/// contraction refinements and CJK digit equivalences (`2` <-> `二`).
fn canonical_alnum_words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let flush = |buf: &mut String, out: &mut Vec<String>| {
        let trimmed = buf.trim_matches('\'');
        if trimmed.is_empty() {
            buf.clear();
            return;
        }
        match trimmed {
            "dont" | "don't" => {
                out.push("do".into());
                out.push("not".into());
            }
            "doesnt" | "doesn't" => {
                out.push("does".into());
                out.push("not".into());
            }
            "didnt" | "didn't" => {
                out.push("did".into());
                out.push("not".into());
            }
            "cant" | "can't" | "cannot" => {
                out.push("can".into());
                out.push("not".into());
            }
            "wont" | "won't" => {
                out.push("will".into());
                out.push("not".into());
            }
            "shant" | "shan't" => {
                out.push("shall".into());
                out.push("not".into());
            }
            "shouldnt" | "shouldn't" => {
                out.push("should".into());
                out.push("not".into());
            }
            "wouldnt" | "wouldn't" => {
                out.push("would".into());
                out.push("not".into());
            }
            "couldnt" | "couldn't" => {
                out.push("could".into());
                out.push("not".into());
            }
            "isnt" | "isn't" => {
                out.push("is".into());
                out.push("not".into());
            }
            "arent" | "aren't" => {
                out.push("are".into());
                out.push("not".into());
            }
            "wasnt" | "wasn't" => {
                out.push("was".into());
                out.push("not".into());
            }
            "werent" | "weren't" => {
                out.push("were".into());
                out.push("not".into());
            }
            "havent" | "haven't" => {
                out.push("have".into());
                out.push("not".into());
            }
            "hasnt" | "hasn't" => {
                out.push("has".into());
                out.push("not".into());
            }
            "hadnt" | "hadn't" => {
                out.push("had".into());
                out.push("not".into());
            }
            "mustnt" | "mustn't" => {
                out.push("must".into());
                out.push("not".into());
            }
            "neednt" | "needn't" => {
                out.push("need".into());
                out.push("not".into());
            }
            "mightnt" | "mightn't" => {
                out.push("might".into());
                out.push("not".into());
            }
            "oughtnt" | "oughtn't" => {
                out.push("ought".into());
                out.push("not".into());
            }
            "darent" | "daren't" => {
                out.push("dare".into());
                out.push("not".into());
            }
            "aint" | "ain't" => {
                out.push("am".into());
                out.push("not".into());
            }
            other => {
                if let Some(stem) = other.strip_suffix("n't") {
                    let clean: String = stem.chars().filter(|&ch| ch != '\'').collect();
                    if !clean.is_empty() {
                        out.push(clean);
                    }
                    out.push("not".into());
                } else {
                    let clean: String = other.chars().filter(|&ch| ch != '\'').collect();
                    if !clean.is_empty() {
                        out.push(clean);
                    }
                }
            }
        }
        buf.clear();
    };
    for c in text.chars() {
        let mapped = match c {
            '’' => '\'',
            '零' | '〇' => '0',
            '一' => '1',
            '二' | '两' => '2',
            '三' => '3',
            '四' => '4',
            '五' => '5',
            '六' => '6',
            '七' => '7',
            '八' => '8',
            '九' => '9',
            _ => c,
        };
        if mapped.is_ascii_alphanumeric() || mapped == '\'' {
            current.push(mapped.to_ascii_lowercase());
        } else {
            flush(&mut current, &mut words);
        }
    }
    flush(&mut current, &mut words);
    words
}

/// Strict LCS edit check over the full diverging middle (after stripping common
/// prefix/suffix): requires `total_lcs / max_len >= 0.80`, rejects contiguous
/// multi-character replacements (`del >= 2 && ins >= 2`, e.g. `测试` -> `生产`),
/// and rejects cross-hunk transpositions/swaps (`deleted ∩ inserted != ∅`, e.g.
/// `开启测试...关闭生产` <-> `开启生产...关闭测试` or `前门...后门` <-> `后门...前门`),
/// while still accepting 1-char CJK homophone/contraction refinements.
fn strict_lcs_accepts(a: &[char], b: &[char]) -> bool {
    let max_len = a.len().max(b.len());
    let mut prefix = 0usize;
    while prefix < a.len() && prefix < b.len() && a[prefix] == b[prefix] {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < a.len() - prefix
        && suffix < b.len() - prefix
        && a[a.len() - 1 - suffix] == b[b.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let mid_a = &a[prefix..a.len() - suffix];
    let mid_b = &b[prefix..b.len() - suffix];
    if mid_a.is_empty() && mid_b.is_empty() {
        return true;
    }
    if mid_a.len() > 200 || mid_b.len() > 200 {
        return false;
    }
    let rows = mid_a.len() + 1;
    let cols = mid_b.len() + 1;
    let mut dp = vec![0u16; rows * cols];
    for i in 1..rows {
        let ch1 = mid_a[i - 1];
        for j in 1..cols {
            dp[i * cols + j] = if ch1 == mid_b[j - 1] {
                dp[(i - 1) * cols + (j - 1)] + 1
            } else {
                dp[(i - 1) * cols + j].max(dp[i * cols + (j - 1)])
            };
        }
    }
    let total_lcs = prefix + suffix + dp[mid_a.len() * cols + mid_b.len()] as usize;
    if total_lcs * 100 < max_len * 80 {
        return false;
    }
    let mut i = mid_a.len();
    let mut j = mid_b.len();
    let mut del_run = 0usize;
    let mut ins_run = 0usize;
    let mut deleted: std::collections::HashSet<char> = std::collections::HashSet::new();
    let mut inserted: std::collections::HashSet<char> = std::collections::HashSet::new();
    while i > 0 || j > 0 {
        if i > 0
            && j > 0
            && mid_a[i - 1] == mid_b[j - 1]
            && dp[i * cols + j] == dp[(i - 1) * cols + (j - 1)] + 1
        {
            if del_run >= 2 || ins_run >= 2 {
                return false;
            }
            del_run = 0;
            ins_run = 0;
            i -= 1;
            j -= 1;
        } else if i > 0 && (j == 0 || dp[(i - 1) * cols + j] >= dp[i * cols + (j - 1)]) {
            deleted.insert(mid_a[i - 1]);
            del_run += 1;
            i -= 1;
        } else {
            inserted.insert(mid_b[j - 1]);
            ins_run += 1;
            j -= 1;
        }
    }
    if del_run >= 2 || ins_run >= 2 {
        return false;
    }
    if deleted.iter().any(|ch| inserted.contains(ch)) {
        return false;
    }
    true
}

/// Compare an existing provisional ASR hypothesis against an incoming event.
///
/// When `strict` is `true` (active agent speech or cross-turn late completion
/// after `SpeakingDone`), reject polarity/negation flips, Latin/digit word
/// substitutions, multi-char CJK target replacements/swaps, suffix deletions,
/// and loose length ratios so distinct instructions can never overwrite one another.
fn is_likely_asr_revision(existing: &str, incoming: &str, strict: bool) -> bool {
    let a = normalize_asr_chars(existing);
    let b = normalize_asr_chars(incoming);
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if strict {
        // Apply polarity and canonical word/number checks BEFORE normalized
        // equality so punctuation-separated versions (`Deploy v1.2` vs
        // `Deploy v12`) and swapped polarity terms (`开启A，关闭B` vs
        // `关闭A，开启B`) can never collapse.
        if polarity_sequence(existing) != polarity_sequence(incoming) {
            return false;
        }
        if canonical_alnum_words(existing) != canonical_alnum_words(incoming) {
            return false;
        }
        if a == b {
            return true;
        }
        let min_len = a.len().min(b.len());
        let max_len = a.len().max(b.len());
        // Strict matching (used during active agent speech or across a
        // completed agent turn):
        // - Never accept a strict suffix deletion (`a.ends_with(&b)`) or strict
        //   prefix truncation (`a.starts_with(&b)`), which could strip leading
        //   negation or step-delete a target noun ("改为测试" -> "改为").
        // - Measure LCS against `max_len` and reject multi-char edits or
        //   target swaps (`开启测试...关闭生产` <-> `开启生产...关闭测试`).
        if a.len() > b.len() && (a.ends_with(&b) || a.starts_with(&b)) {
            return false;
        }
        if min_len < 4 || min_len * 100 < max_len * 80 {
            return false;
        }
        return strict_lcs_accepts(&a, &b);
    }
    if a == b {
        return true;
    }
    let min_len = a.len().min(b.len());
    let max_len = a.len().max(b.len());

    if b.starts_with(&a) {
        return true;
    }
    if a.starts_with(&b) {
        return min_len >= 2 && min_len * 100 >= max_len * 60;
    }
    if is_echo_prefix_trimmed_revision_chars(&a, &b) {
        return true;
    }
    if min_len < 3 || min_len * 100 < max_len * 55 {
        return false;
    }
    let cmp_min = a.len().min(200).min(b.len().min(200));
    lcs_char_len(&a, &b) * 100 >= cmp_min * 80
}

#[derive(Default)]
struct PendingUserTranscript {
    /// Per-utterance-ID pending deltas (isolated so interleaved IDs never clobber
    /// each other's drafts or late-final turn indices).
    id_drafts: HashMap<String, String>,
    /// Unified arrival order across identified (`Some(uid)`) and unidentified
    /// (`None`) pending drafts so mixed-ID interleaving preserves chronology.
    draft_order: VecDeque<Option<String>>,
    /// Mapping from provider `utterance_id` -> index in `record.turns`.
    id_turns: HashMap<String, usize>,
    /// Latest unidentified non-final ASR hypothesis.
    draft: String,
    /// Index in `record.turns` if an unidentified `draft` was flushed proactively.
    flushed_turn_idx: Option<usize>,
    /// True once `SpeakingStarted` began answering `flushed_turn_idx`, so an
    /// unrelated barge-in delta (e.g. `"Stop"`) cannot hijack or overwrite it.
    /// False when flushed pre-speech (e.g. `ToolCalls` or pasted note).
    flushed_locked_on_speaking: bool,
    /// Immutable baseline text captured when `flushed_turn_idx` was locked on
    /// `SpeakingStarted`, preventing multi-step partial updates from drifting
    /// into a distinct instruction.
    flushed_baseline: Option<String>,
    /// Retained unidentified flushed turn index right after `SpeakingDone` /
    /// `SpeakingCanceled`, bounded by `LATE_FINAL_WINDOW`, so a delayed
    /// `input_audio_transcription.completed` refines that turn in place.
    late_final_turn_idx: Option<usize>,
    late_final_at: Option<Instant>,
    /// Immutable baseline text for `late_final_turn_idx`.
    late_final_baseline: Option<String>,
}

impl PendingUserTranscript {
    fn clear_late_final(&mut self) {
        self.late_final_turn_idx = None;
        self.late_final_at = None;
        self.late_final_baseline = None;
    }

    fn record_id_turn(&mut self, uid: &str, idx: usize) {
        if self.id_turns.len() >= 256 && !self.id_turns.contains_key(uid) {
            self.id_turns.clear();
        }
        self.id_turns.insert(uid.to_string(), idx);
    }

    fn record_unidentified_draft(&mut self, trimmed: &str) {
        self.draft = truncate_chars(trimmed, MAX_PENDING_USER_CHARS);
        if !self.draft.is_empty() && !self.draft_order.iter().any(|e| e.is_none()) {
            self.draft_order.push_back(None);
        }
    }

    fn remove_id_draft_marker(&mut self, uid: &str) {
        self.draft_order.retain(|e| e.as_deref() != Some(uid));
    }

    fn remove_unidentified_draft_marker(&mut self) {
        self.draft_order.retain(|e| e.is_some());
    }

    fn flush_unidentified_draft(
        &mut self,
        record: &mut CallRecord,
        retained_chars: &mut usize,
        speaker: &str,
    ) -> bool {
        let draft = std::mem::take(&mut self.draft);
        let trimmed = draft.trim();
        if trimmed.is_empty() {
            return false;
        }
        if let Some(idx) = self.flushed_turn_idx {
            if !self.flushed_locked_on_speaking
                && Self::update_turn_in_place(record, retained_chars, idx, speaker, trimmed)
            {
                return true;
            }
        }
        let before_len = record.turns.len();
        push_turn(record, retained_chars, speaker.to_string(), trimmed);
        if record.turns.len() > before_len {
            self.flushed_turn_idx = Some(before_len);
            self.flushed_locked_on_speaking = false;
            true
        } else {
            false
        }
    }

    fn flush_draft_entry(
        &mut self,
        entry: Option<String>,
        record: &mut CallRecord,
        retained_chars: &mut usize,
        speaker: &str,
    ) -> bool {
        match entry {
            Some(uid) => {
                let Some(raw) = self.id_drafts.remove(&uid) else {
                    return false;
                };
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    return false;
                }
                if let Some(&idx) = self.id_turns.get(&uid) {
                    if Self::update_turn_in_place(record, retained_chars, idx, speaker, trimmed) {
                        return true;
                    }
                }
                let before_len = record.turns.len();
                push_turn(record, retained_chars, speaker.to_string(), trimmed);
                if record.turns.len() > before_len {
                    self.record_id_turn(&uid, before_len);
                    true
                } else {
                    false
                }
            }
            None => self.flush_unidentified_draft(record, retained_chars, speaker),
        }
    }

    fn flush_draft_order_before(
        &mut self,
        target: Option<&str>,
        record: &mut CallRecord,
        retained_chars: &mut usize,
        speaker: &str,
    ) {
        let target_pos = self.draft_order.iter().position(|e| e.as_deref() == target);
        let flush_count = target_pos.unwrap_or(self.draft_order.len());
        for _ in 0..flush_count {
            if let Some(entry) = self.draft_order.pop_front() {
                let _ = self.flush_draft_entry(entry, record, retained_chars, speaker);
            }
        }
        if target_pos.is_some()
            && self
                .draft_order
                .front()
                .is_some_and(|e| e.as_deref() == target)
        {
            let _ = self.draft_order.pop_front();
        }
    }

    fn on_delta(
        &mut self,
        record: &mut CallRecord,
        retained_chars: &mut usize,
        speaker: &str,
        text: &str,
        utterance_id: Option<&str>,
    ) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        // 1. Identified utterance: isolated per `utterance_id`.
        if let Some(uid) = utterance_id {
            if let Some(&idx) = self.id_turns.get(uid) {
                let _ = Self::update_turn_in_place(record, retained_chars, idx, speaker, trimmed);
                self.id_drafts.remove(uid);
                self.remove_id_draft_marker(uid);
                return;
            }
            if !self.id_drafts.contains_key(uid) {
                // Flush oldest pending drafts in unified arrival order before
                // accepting a 65th concurrent identified draft so evicted IDs
                // keep their turn slot in `id_turns` and preserve chronology.
                while self.id_drafts.len() >= 64 {
                    let Some(oldest) = self.draft_order.pop_front() else {
                        self.id_drafts.clear();
                        break;
                    };
                    let _ = self.flush_draft_entry(oldest, record, retained_chars, speaker);
                }
                self.draft_order.push_back(Some(uid.to_string()));
            }
            self.id_drafts.insert(
                uid.to_string(),
                truncate_chars(trimmed, MAX_PENDING_USER_CHARS),
            );
            return;
        }

        // 2. Unidentified utterance.
        // Expire stale `late_final_turn_idx`. Only allow a non-final delta to
        // refine `late_final_turn_idx` on an *exact* normalized match against
        // its immutable baseline (e.g. punctuation refinement `"Deploy to prod"`
        // -> `"Deploy to prod!"`), so a Turn 2 partial prefix (e.g.
        // `"请把默认部署环境改为"`) can never drift or corrupt Turn 0.
        let late_matches = if let Some(late_idx) = self.late_final_turn_idx {
            let within_window = self
                .late_final_at
                .is_some_and(|t| t.elapsed() <= LATE_FINAL_WINDOW);
            if !within_window {
                self.clear_late_final();
                None
            } else if record.turns.get(late_idx).is_some_and(|t| {
                let baseline = self
                    .late_final_baseline
                    .as_deref()
                    .unwrap_or(t.text.as_str());
                t.speaker == speaker
                    && is_likely_asr_revision(baseline, trimmed, true)
                    && normalize_asr_chars(baseline) == normalize_asr_chars(trimmed)
            }) {
                Some(late_idx)
            } else {
                None
            }
        } else {
            None
        };

        if let Some(idx) = self.flushed_turn_idx {
            let flushed_strict_match = record.turns.get(idx).is_some_and(|t| {
                let baseline = if self.flushed_locked_on_speaking {
                    self.flushed_baseline.as_deref().unwrap_or(t.text.as_str())
                } else {
                    t.text.as_str()
                };
                t.speaker == speaker && is_likely_asr_revision(baseline, trimmed, true)
            });
            if let Some(late_idx) = late_matches.filter(|_| !flushed_strict_match) {
                let _ =
                    Self::update_turn_in_place(record, retained_chars, late_idx, speaker, trimmed);
                return;
            }
            if !self.flushed_locked_on_speaking {
                // Pre-speech flush (e.g. ToolCalls or pasted note): still the
                // active utterance, so refine the flushed turn directly.
                let _ = Self::update_turn_in_place(record, retained_chars, idx, speaker, trimmed);
                return;
            }
            if flushed_strict_match {
                let _ = Self::update_turn_in_place(record, retained_chars, idx, speaker, trimmed);
                return;
            }
            // Unrelated delta arriving after `SpeakingStarted` is a barge-in:
            // preserve the earlier flushed turn (and its immutable baseline)
            // for any delayed final while tracking the barge-in in `self.draft`.
            self.flushed_turn_idx = None;
            self.flushed_locked_on_speaking = false;
            let baseline = self
                .flushed_baseline
                .take()
                .or_else(|| record.turns.get(idx).map(|t| t.text.clone()));
            self.late_final_turn_idx = Some(idx);
            self.late_final_at = Some(Instant::now());
            self.late_final_baseline = baseline;
            self.record_unidentified_draft(trimmed);
            return;
        }

        if let Some(late_idx) = late_matches {
            let _ = Self::update_turn_in_place(record, retained_chars, late_idx, speaker, trimmed);
            return;
        }

        self.record_unidentified_draft(trimmed);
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
        utterance_id: Option<&str>,
    ) -> bool {
        // 1. Identified utterance: resolve strictly by `utterance_id` without
        // disturbing any other utterance's draft or turn, while preserving
        // arrival chronology if an earlier utterance's draft is still pending.
        if let Some(uid) = utterance_id {
            let own_draft = self.id_drafts.remove(uid).unwrap_or_default();
            let final_text = if !text.trim().is_empty() {
                text.trim()
            } else {
                own_draft.trim()
            };
            if final_text.is_empty() {
                self.remove_id_draft_marker(uid);
                return false;
            }
            if let Some(&idx) = self.id_turns.get(uid) {
                if Self::update_turn_in_place(record, retained_chars, idx, &speaker, final_text) {
                    self.remove_id_draft_marker(uid);
                    return true;
                }
            }
            // Flush only drafts that arrived *before* `uid` (identified or
            // unidentified), leaving any later pending drafts untouched so both
            // `A partial -> B partial -> A final -> B final` and
            // `A partial -> B partial -> B final -> A final` preserve `[A, B]`.
            self.flush_draft_order_before(Some(uid), record, retained_chars, &speaker);
            let before_len = record.turns.len();
            push_turn(record, retained_chars, speaker, final_text);
            if record.turns.len() > before_len {
                self.record_id_turn(uid, before_len);
            }
            return true;
        }

        // 2. Unidentified utterance.
        let draft = std::mem::take(&mut self.draft);
        let final_text = if !text.trim().is_empty() {
            text.trim()
        } else {
            draft.trim()
        };
        if final_text.is_empty() {
            self.remove_unidentified_draft_marker();
            self.flushed_turn_idx = None;
            self.flushed_locked_on_speaking = false;
            self.flushed_baseline = None;
            return false;
        }

        // Expire stale `late_final_turn_idx` if past `LATE_FINAL_WINDOW`, but
        // do not clear an active window merely because a newer barge-in finalized
        // first — otherwise Turn 0's delayed final would replay after the barge-in.
        // Always compare against the immutable `late_final_baseline`.
        let draft_continues_turn2 =
            !draft.is_empty() && is_likely_asr_revision(&draft, final_text, false);
        let late_matches: Option<(usize, bool)> = if let Some(late_idx) = self.late_final_turn_idx {
            let within_window = self
                .late_final_at
                .is_some_and(|t| t.elapsed() <= LATE_FINAL_WINDOW);
            if !within_window {
                self.clear_late_final();
                None
            } else if record.turns.get(late_idx).is_some_and(|t| {
                let baseline = self
                    .late_final_baseline
                    .as_deref()
                    .unwrap_or(t.text.as_str());
                let exact_norm = normalize_asr_chars(baseline) == normalize_asr_chars(final_text);
                t.speaker == speaker
                    && is_likely_asr_revision(baseline, final_text, true)
                    && (!draft_continues_turn2 || exact_norm)
            }) {
                let exact_norm = record.turns.get(late_idx).is_some_and(|t| {
                    let baseline = self
                        .late_final_baseline
                        .as_deref()
                        .unwrap_or(t.text.as_str());
                    normalize_asr_chars(baseline) == normalize_asr_chars(final_text)
                });
                Some((late_idx, exact_norm))
            } else {
                None
            }
        } else {
            None
        };

        // 2a. Active proactively-flushed turn (`ToolCalls`, pasted note, or `SpeakingStarted`).
        if let Some(idx) = self.flushed_turn_idx {
            let flushed_matches_turn = record.turns.get(idx).is_some_and(|t| {
                if self.flushed_locked_on_speaking {
                    let baseline = self.flushed_baseline.as_deref().unwrap_or(t.text.as_str());
                    t.speaker == speaker && is_likely_asr_revision(baseline, final_text, true)
                } else {
                    // Pre-speech flushed Turn 2 (e.g. ahead of a pasted note):
                    // non-strict continuation check preserves Turn 2 priority
                    // across multi-char extensions like `改为` -> `改为乙`.
                    t.speaker == speaker && is_likely_asr_revision(&t.text, final_text, false)
                }
            });
            // If an earlier `late_final_turn_idx` strictly matches this final
            // and either the newer flushed turn does NOT continue it OR this
            // final is an exact normalized match of Turn 0's baseline, update
            // Turn 0 in place and keep `flushed_turn_idx` intact for Turn 2.
            if let Some((late_idx, _)) =
                late_matches.filter(|&(_, exact_norm)| !flushed_matches_turn || exact_norm)
            {
                self.clear_late_final();
                if Self::update_turn_in_place(
                    record,
                    retained_chars,
                    late_idx,
                    &speaker,
                    final_text,
                ) {
                    if !draft.is_empty() && !is_likely_asr_revision(&draft, final_text, true) {
                        self.draft = draft;
                    } else {
                        self.remove_unidentified_draft_marker();
                    }
                    return true;
                }
            }
            self.flushed_turn_idx = None;
            let locked = std::mem::replace(&mut self.flushed_locked_on_speaking, false);
            let locked_baseline = self.flushed_baseline.take();
            let matches_prior = if !locked {
                // Pre-speech flush (before `SpeakingStarted`): refine unconditionally.
                record.turns.get(idx).is_some_and(|t| t.speaker == speaker)
            } else {
                // Post-`SpeakingStarted`: compare strictly against the immutable
                // baseline captured on `SpeakingStarted`.
                flushed_matches_turn
            };
            if matches_prior
                && Self::update_turn_in_place(record, retained_chars, idx, &speaker, final_text)
            {
                if !draft.is_empty() && !is_likely_asr_revision(&draft, final_text, false) {
                    self.draft = draft;
                } else {
                    self.remove_unidentified_draft_marker();
                }
                return true;
            }
            if locked {
                // Final-only barge-in while `idx` was already being answered:
                // keep `idx` (and its immutable baseline) in `late_final_turn_idx`
                // so its delayed final still refines `idx` in place instead of
                // replaying after this barge-in.
                self.late_final_turn_idx = Some(idx);
                self.late_final_at = Some(Instant::now());
                self.late_final_baseline =
                    locked_baseline.or_else(|| record.turns.get(idx).map(|t| t.text.clone()));
            }
        } else if let Some((late_idx, _)) = late_matches {
            // 2b. Delayed `completed` arriving shortly after `SpeakingDone` / `SpeakingCanceled`.
            self.clear_late_final();
            if Self::update_turn_in_place(record, retained_chars, late_idx, &speaker, final_text) {
                // Preserve any unrelated barge-in `draft` still awaiting its own final.
                if !draft.is_empty() && !is_likely_asr_revision(&draft, final_text, true) {
                    self.draft = draft;
                } else {
                    self.remove_unidentified_draft_marker();
                }
                return true;
            }
        }

        // Flush only drafts that arrived *before* this unidentified utterance
        // (or all pending drafts if this final arrived with no prior partial),
        // leaving later identified drafts untouched so mixed-ID sequences
        // preserve exact arrival chronology.
        self.flush_draft_order_before(None, record, retained_chars, &speaker);

        push_turn(record, retained_chars, speaker, final_text);
        true
    }

    fn on_speaking_started(
        &mut self,
        record: &mut CallRecord,
        retained_chars: &mut usize,
        speaker: String,
    ) -> bool {
        // Expire any unidentified cross-turn `late_final_turn_idx` once a new
        // agent response begins so it can never span multiple exchanges.
        self.clear_late_final();
        let flushed = self.flush_if_pending(record, retained_chars, speaker);
        if let Some(idx) = self.flushed_turn_idx {
            self.flushed_locked_on_speaking = true;
            self.flushed_baseline = record.turns.get(idx).map(|t| t.text.clone());
        }
        flushed
    }

    fn flush_if_pending(
        &mut self,
        record: &mut CallRecord,
        retained_chars: &mut usize,
        speaker: String,
    ) -> bool {
        let mut flushed_any = false;

        // Flush all pending identified and unidentified drafts in unified arrival order.
        while let Some(entry) = self.draft_order.pop_front() {
            if self.flush_draft_entry(entry, record, retained_chars, &speaker) {
                flushed_any = true;
            }
        }

        // Defensive fallback if an unidentified draft ever lacked a queue marker.
        if !self.draft.trim().is_empty()
            && self.flush_unidentified_draft(record, retained_chars, &speaker)
        {
            flushed_any = true;
        }

        flushed_any
    }

    fn on_agent_turn_finished(&mut self) {
        // Only transition `flushed_turn_idx` into `late_final_turn_idx` when it
        // was actually the turn being answered (`flushed_locked_on_speaking`).
        // A pre-speech flushed barge-in (e.g. flushed ahead of a pasted note or
        // tool call) stays in `flushed_turn_idx` and never clobbers Turn 0's
        // active `late_final_turn_idx`.
        if self.flushed_locked_on_speaking {
            if let Some(idx) = self.flushed_turn_idx.take() {
                self.flushed_locked_on_speaking = false;
                self.late_final_turn_idx = Some(idx);
                self.late_final_at = Some(Instant::now());
                self.late_final_baseline = self.flushed_baseline.take();
            }
        }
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
        pending.on_delta(&mut record, &mut chars, "human", "最近 fugu", None);
        pending.on_delta(
            &mut record,
            &mut chars,
            "human",
            "最近 fugu 有什么进展",
            None,
        );
        assert!(pending.flush_if_pending(&mut record, &mut chars, "human".into()));
        assert_eq!(record.turns.len(), 1);
        assert_eq!(record.turns[0].text, "最近 fugu 有什么进展");

        // Even if one more refining delta arrives before `completed` (exact
        // Doubao ToolCalls -> delta -> completed sequence), `completed` must
        // still refine turn 0 in-place without duplicating it.
        pending.on_delta(
            &mut record,
            &mut chars,
            "human",
            "最近 fugu 有什么进展呀",
            None,
        );
        assert!(pending.on_final(
            &mut record,
            &mut chars,
            "human".into(),
            "最近 fugu 有什么进展？",
            None,
        ));
        assert_eq!(record.turns.len(), 1);
        assert_eq!(record.turns[0].text, "最近 fugu 有什么进展？");
        assert_eq!(chars, "最近 fugu 有什么进展？".chars().count());

        // Agent finishes speaking; next user turn appends cleanly.
        pending.on_agent_turn_finished();
        pending.on_delta(&mut record, &mut chars, "human", "一分钟后给我打电话", None);
        assert!(pending.on_final(
            &mut record,
            &mut chars,
            "human".into(),
            "一分钟后给我打电话。",
            None,
        ));
        assert_eq!(record.turns.len(), 2);
        assert_eq!(record.turns[1].text, "一分钟后给我打电话。");
    }

    #[test]
    fn pending_user_transcript_flushes_delta_only_utterance_at_teardown() {
        let mut record = sample_record();
        let mut chars = 0usize;
        let mut pending = PendingUserTranscript::default();

        pending.on_delta(
            &mut record,
            &mut chars,
            "human",
            "帮我查一下 main 分支",
            None,
        );
        assert!(pending.flush_if_pending(&mut record, &mut chars, "human".into()));
        assert_eq!(record.turns.len(), 1);
        assert_eq!(record.turns[0].text, "帮我查一下 main 分支");
        // Second flush is a no-op.
        assert!(!pending.flush_if_pending(&mut record, &mut chars, "human".into()));
    }

    #[test]
    fn pending_user_transcript_refines_late_final_arriving_after_speaking_done() {
        let mut record = sample_record();
        let mut chars = 0usize;
        let mut pending = PendingUserTranscript::default();

        // Exact production race: fast Doubao response finishes (`SpeakingDone`)
        // BEFORE `input_audio_transcription.completed` arrives with a digit/word refinement.
        pending.on_delta(
            &mut record,
            &mut chars,
            "human",
            "而是和2价原子，对吧？OK",
            None,
        );
        assert!(pending.on_speaking_started(&mut record, &mut chars, "human".into()));
        push_turn(
            &mut record,
            &mut chars,
            "Agent".into(),
            "那你要不要我直接跑一条二价Sr的MQDT示例？",
        );
        pending.on_agent_turn_finished();

        assert!(pending.on_final(
            &mut record,
            &mut chars,
            "human".into(),
            "是是核二价原子，对吧？OK。",
            None,
        ));
        assert_eq!(record.turns.len(), 2);
        assert_eq!(record.turns[0].text, "是是核二价原子，对吧？OK。");
        assert_eq!(record.turns[1].speaker, "Agent");

        // A genuinely new single-shot turn right after is still appended cleanly.
        assert!(pending.on_final(
            &mut record,
            &mut chars,
            "human".into(),
            "好，跑一下吧。",
            None,
        ));
        assert_eq!(record.turns.len(), 3);
        assert_eq!(record.turns[2].text, "好，跑一下吧。");
    }

    #[test]
    fn pending_user_transcript_preserves_distinct_finals_and_handles_substantive_refinements() {
        // P0-1: Unidentified already-finalized caller utterances MUST NEVER be
        // overwritten by a shorter suffix utterance.
        let mut record = sample_record();
        let mut chars = 0usize;
        let mut pending = PendingUserTranscript::default();
        assert!(pending.on_final(
            &mut record,
            &mut chars,
            "human".into(),
            "Do not deploy.",
            None
        ));
        assert!(pending.on_final(&mut record, &mut chars, "human".into(), "Deploy!", None));
        assert_eq!(record.turns.len(), 2);
        assert_eq!(record.turns[0].text, "Do not deploy.");
        assert_eq!(record.turns[1].text, "Deploy!");

        // P0-2a: Provisional "Do not deploy to prod" -> Agent reply -> listening ->
        // "Deploy to prod!" within 4 s must NOT overwrite Turn 0.
        let mut record_dnd = sample_record();
        let mut chars_dnd = 0usize;
        let mut pending_dnd = PendingUserTranscript::default();
        pending_dnd.on_delta(
            &mut record_dnd,
            &mut chars_dnd,
            "human",
            "Do not deploy to prod",
            None,
        );
        assert!(pending_dnd.on_speaking_started(&mut record_dnd, &mut chars_dnd, "human".into()));
        push_turn(
            &mut record_dnd,
            &mut chars_dnd,
            "Agent".into(),
            "Holding off.",
        );
        pending_dnd.on_agent_turn_finished();
        assert!(pending_dnd.on_final(
            &mut record_dnd,
            &mut chars_dnd,
            "human".into(),
            "Deploy to prod!",
            None
        ));
        assert_eq!(record_dnd.turns.len(), 3);
        assert_eq!(record_dnd.turns[0].text, "Do not deploy to prod");
        assert_eq!(record_dnd.turns[2].text, "Deploy to prod!");

        // P1: Negation flip ("Do not deploy to prod" -> reply -> "Do deploy to prod!")
        // must NEVER overwrite Turn 0 despite high character overlap.
        let mut record_flip = sample_record();
        let mut chars_flip = 0usize;
        let mut pending_flip = PendingUserTranscript::default();
        pending_flip.on_delta(
            &mut record_flip,
            &mut chars_flip,
            "human",
            "Do not deploy to prod",
            None,
        );
        assert!(pending_flip.on_speaking_started(
            &mut record_flip,
            &mut chars_flip,
            "human".into()
        ));
        push_turn(
            &mut record_flip,
            &mut chars_flip,
            "Agent".into(),
            "Holding off.",
        );
        pending_flip.on_agent_turn_finished();
        assert!(pending_flip.on_final(
            &mut record_flip,
            &mut chars_flip,
            "human".into(),
            "Do deploy to prod!",
            None
        ));
        assert_eq!(record_flip.turns.len(), 3);
        assert_eq!(record_flip.turns[0].text, "Do not deploy to prod");
        assert_eq!(record_flip.turns[2].text, "Do deploy to prod!");

        // Negation contraction flip (`mustn't` -> `must`) rejected, while
        // polarity-preserving contraction (`Do not deploy` -> `Don't deploy`) accepted.
        assert!(!is_likely_asr_revision(
            "You mustn't deploy to prod",
            "You must deploy to prod!",
            true
        ));
        assert!(is_likely_asr_revision(
            "Do not deploy",
            "Don't deploy",
            true
        ));

        // P0-2b: Barge-in negation ("Do not deploy" -> SpeakingStarted -> partial
        // "Deploy!" -> SpeakingCanceled -> final "Deploy!") must NOT overwrite Turn 0.
        let mut record_barge_neg = sample_record();
        let mut chars_barge_neg = 0usize;
        let mut pending_barge_neg = PendingUserTranscript::default();
        pending_barge_neg.on_delta(
            &mut record_barge_neg,
            &mut chars_barge_neg,
            "human",
            "Do not deploy",
            None,
        );
        assert!(pending_barge_neg.on_speaking_started(
            &mut record_barge_neg,
            &mut chars_barge_neg,
            "human".into()
        ));
        pending_barge_neg.on_delta(
            &mut record_barge_neg,
            &mut chars_barge_neg,
            "human",
            "Deploy!",
            None,
        );
        pending_barge_neg.on_agent_turn_finished();
        assert!(pending_barge_neg.on_final(
            &mut record_barge_neg,
            &mut chars_barge_neg,
            "human".into(),
            "Deploy!",
            None,
        ));
        assert_eq!(record_barge_neg.turns.len(), 2);
        assert_eq!(record_barge_neg.turns[0].text, "Do not deploy");
        assert_eq!(record_barge_neg.turns[1].text, "Deploy!");

        // P1: Interleaved out-of-order finals (`A partial -> B partial -> B final -> A final`)
        // must preserve `[A, B]` arrival chronology matching the Console.
        let mut record_order = sample_record();
        let mut chars_order = 0usize;
        let mut pending_order = PendingUserTranscript::default();
        pending_order.on_delta(
            &mut record_order,
            &mut chars_order,
            "human",
            "Deploy",
            Some("A"),
        );
        pending_order.on_delta(
            &mut record_order,
            &mut chars_order,
            "human",
            "Cancel that",
            Some("B"),
        );
        assert!(pending_order.on_final(
            &mut record_order,
            &mut chars_order,
            "human".into(),
            "Cancel that.",
            Some("B"),
        ));
        assert!(pending_order.on_final(
            &mut record_order,
            &mut chars_order,
            "human".into(),
            "Deploy.",
            Some("A"),
        ));
        assert_eq!(record_order.turns.len(), 2);
        assert_eq!(record_order.turns[0].text, "Deploy.");
        assert_eq!(record_order.turns[1].text, "Cancel that.");

        // P1: Final-only utterance B arriving while A only has a partial (`A partial -> B final -> A final`)
        // must still preserve `[A, B]` chronology.
        let mut record_order2 = sample_record();
        let mut chars_order2 = 0usize;
        let mut pending_order2 = PendingUserTranscript::default();
        pending_order2.on_delta(
            &mut record_order2,
            &mut chars_order2,
            "human",
            "Deploy",
            Some("A"),
        );
        assert!(pending_order2.on_final(
            &mut record_order2,
            &mut chars_order2,
            "human".into(),
            "Cancel that.",
            Some("B"),
        ));
        assert!(pending_order2.on_final(
            &mut record_order2,
            &mut chars_order2,
            "human".into(),
            "Deploy.",
            Some("A"),
        ));
        assert_eq!(record_order2.turns.len(), 2);
        assert_eq!(record_order2.turns[0].text, "Deploy.");
        assert_eq!(record_order2.turns[1].text, "Cancel that.");

        // Mixed identified + unidentified: `A partial -> unidentified B final -> A final` -> `[A, B]`.
        let mut record_order3 = sample_record();
        let mut chars_order3 = 0usize;
        let mut pending_order3 = PendingUserTranscript::default();
        pending_order3.on_delta(
            &mut record_order3,
            &mut chars_order3,
            "human",
            "Deploy to prod",
            Some("A"),
        );
        assert!(pending_order3.on_final(
            &mut record_order3,
            &mut chars_order3,
            "human".into(),
            "Cancel that.",
            None,
        ));
        assert!(pending_order3.on_final(
            &mut record_order3,
            &mut chars_order3,
            "human".into(),
            "Deploy to prod.",
            Some("A"),
        ));
        assert_eq!(record_order3.turns.len(), 2);
        assert_eq!(record_order3.turns[0].text, "Deploy to prod.");
        assert_eq!(record_order3.turns[1].text, "Cancel that.");

        // Mixed unidentified + identified: `unidentified partial -> B final -> unidentified final` -> `[A, B]`.
        let mut record_order4 = sample_record();
        let mut chars_order4 = 0usize;
        let mut pending_order4 = PendingUserTranscript::default();
        pending_order4.on_delta(
            &mut record_order4,
            &mut chars_order4,
            "human",
            "Deploy to prod",
            None,
        );
        assert!(pending_order4.on_final(
            &mut record_order4,
            &mut chars_order4,
            "human".into(),
            "Cancel that.",
            Some("B"),
        ));
        assert!(pending_order4.on_final(
            &mut record_order4,
            &mut chars_order4,
            "human".into(),
            "Deploy to prod.",
            None,
        ));
        assert_eq!(record_order4.turns.len(), 2);
        assert_eq!(record_order4.turns[0].text, "Deploy to prod.");
        assert_eq!(record_order4.turns[1].text, "Cancel that.");

        // Mixed-ID in-order finals AND out-of-order finals AND proactive flush
        // must all preserve `[A, B]` arrival chronology across `(Some("A"), None)`
        // and `(None, Some("B"))`.
        for (id_a, id_b) in [(Some("A"), None), (None, Some("B"))] {
            // In-order finals: `A partial -> B partial -> A final -> B final`.
            let mut rec_in = sample_record();
            let mut ch_in = 0usize;
            let mut p_in = PendingUserTranscript::default();
            p_in.on_delta(&mut rec_in, &mut ch_in, "human", "Deploy to prod", id_a);
            p_in.on_delta(&mut rec_in, &mut ch_in, "human", "Cancel that", id_b);
            assert!(p_in.on_final(
                &mut rec_in,
                &mut ch_in,
                "human".into(),
                "Deploy to prod.",
                id_a
            ));
            assert!(p_in.on_final(
                &mut rec_in,
                &mut ch_in,
                "human".into(),
                "Cancel that.",
                id_b
            ));
            assert_eq!(rec_in.turns.len(), 2);
            assert_eq!(rec_in.turns[0].text, "Deploy to prod.");
            assert_eq!(rec_in.turns[1].text, "Cancel that.");

            // Out-of-order finals: `A partial -> B partial -> B final -> A final`.
            let mut rec_out = sample_record();
            let mut ch_out = 0usize;
            let mut p_out = PendingUserTranscript::default();
            p_out.on_delta(&mut rec_out, &mut ch_out, "human", "Deploy to prod", id_a);
            p_out.on_delta(&mut rec_out, &mut ch_out, "human", "Cancel that", id_b);
            assert!(p_out.on_final(
                &mut rec_out,
                &mut ch_out,
                "human".into(),
                "Cancel that.",
                id_b
            ));
            assert!(p_out.on_final(
                &mut rec_out,
                &mut ch_out,
                "human".into(),
                "Deploy to prod.",
                id_a
            ));
            assert_eq!(rec_out.turns.len(), 2);
            assert_eq!(rec_out.turns[0].text, "Deploy to prod.");
            assert_eq!(rec_out.turns[1].text, "Cancel that.");

            // Proactive flush (`flush_if_pending`): `A partial -> B partial -> flush`.
            let mut rec_fl = sample_record();
            let mut ch_fl = 0usize;
            let mut p_fl = PendingUserTranscript::default();
            p_fl.on_delta(&mut rec_fl, &mut ch_fl, "human", "Deploy to prod", id_a);
            p_fl.on_delta(&mut rec_fl, &mut ch_fl, "human", "Cancel that", id_b);
            assert!(p_fl.flush_if_pending(&mut rec_fl, &mut ch_fl, "human".into()));
            assert_eq!(rec_fl.turns.len(), 2);
            assert_eq!(rec_fl.turns[0].text, "Deploy to prod");
            assert_eq!(rec_fl.turns[1].text, "Cancel that");
        }

        // Delayed Turn-0 final arriving AFTER a barge-in cancellation final must
        // refine Turn 0 in place rather than replaying after the cancellation.
        let mut rec_cancel = sample_record();
        let mut ch_cancel = 0usize;
        let mut p_cancel = PendingUserTranscript::default();
        p_cancel.on_delta(
            &mut rec_cancel,
            &mut ch_cancel,
            "human",
            "Deploy to prod",
            None,
        );
        assert!(p_cancel.on_speaking_started(&mut rec_cancel, &mut ch_cancel, "human".into()));
        p_cancel.on_delta(
            &mut rec_cancel,
            &mut ch_cancel,
            "human",
            "Cancel that",
            None,
        );
        p_cancel.on_agent_turn_finished();
        assert!(p_cancel.on_final(
            &mut rec_cancel,
            &mut ch_cancel,
            "human".into(),
            "Cancel that.",
            None
        ));
        assert!(p_cancel.on_final(
            &mut rec_cancel,
            &mut ch_cancel,
            "human".into(),
            "Deploy to prod.",
            None
        ));
        assert_eq!(rec_cancel.turns.len(), 2);
        assert_eq!(rec_cancel.turns[0].text, "Deploy to prod.");
        assert_eq!(rec_cancel.turns[1].text, "Cancel that.");

        // Final-only barge-in while Turn 0 is locked on speaking, followed by Turn 0's delayed final.
        let mut rec_cancel2 = sample_record();
        let mut ch_cancel2 = 0usize;
        let mut p_cancel2 = PendingUserTranscript::default();
        p_cancel2.on_delta(
            &mut rec_cancel2,
            &mut ch_cancel2,
            "human",
            "Deploy to prod",
            None,
        );
        assert!(p_cancel2.on_speaking_started(&mut rec_cancel2, &mut ch_cancel2, "human".into()));
        assert!(p_cancel2.on_final(
            &mut rec_cancel2,
            &mut ch_cancel2,
            "human".into(),
            "Cancel that.",
            None
        ));
        p_cancel2.on_agent_turn_finished();
        assert!(p_cancel2.on_final(
            &mut rec_cancel2,
            &mut ch_cancel2,
            "human".into(),
            "Deploy to prod.",
            None
        ));
        assert_eq!(rec_cancel2.turns.len(), 2);
        assert_eq!(rec_cancel2.turns[0].text, "Deploy to prod.");
        assert_eq!(rec_cancel2.turns[1].text, "Cancel that.");

        // Reverse order: Turn 0 delayed final arrives before barge-in final.
        let mut rec_cancel3 = sample_record();
        let mut ch_cancel3 = 0usize;
        let mut p_cancel3 = PendingUserTranscript::default();
        p_cancel3.on_delta(
            &mut rec_cancel3,
            &mut ch_cancel3,
            "human",
            "Deploy to prod",
            None,
        );
        assert!(p_cancel3.on_speaking_started(&mut rec_cancel3, &mut ch_cancel3, "human".into()));
        p_cancel3.on_delta(
            &mut rec_cancel3,
            &mut ch_cancel3,
            "human",
            "Cancel that",
            None,
        );
        p_cancel3.on_agent_turn_finished();
        assert!(p_cancel3.on_final(
            &mut rec_cancel3,
            &mut ch_cancel3,
            "human".into(),
            "Deploy to prod.",
            None
        ));
        assert!(p_cancel3.on_final(
            &mut rec_cancel3,
            &mut ch_cancel3,
            "human".into(),
            "Cancel that.",
            None
        ));
        assert_eq!(rec_cancel3.turns.len(), 2);
        assert_eq!(rec_cancel3.turns[0].text, "Deploy to prod.");
        assert_eq!(rec_cancel3.turns[1].text, "Cancel that.");

        // Action-verb substitution, dotted version distinctions, and CJK polarity
        // flips/swaps must all be rejected in strict mode.
        assert!(!is_likely_asr_revision(
            "Start automatic deployment",
            "Stop automatic deployment",
            true
        ));
        assert!(!is_likely_asr_revision(
            "Enable automatic deployment",
            "Disable automatic deployment",
            true
        ));
        assert!(!is_likely_asr_revision("Deploy v1.2", "Deploy v12", true));
        assert!(!is_likely_asr_revision(
            "启用生产环境自动部署",
            "停用生产环境自动部署",
            true
        ));
        assert!(!is_likely_asr_revision(
            "开启测试环境，关闭生产环境",
            "关闭测试环境，开启生产环境",
            true
        ));
        assert!(!is_likely_asr_revision(
            "开启测试环境的自动部署，关闭生产环境的自动部署",
            "开启生产环境的自动部署，关闭测试环境的自动部署",
            true
        ));
        assert!(!is_likely_asr_revision(
            "部署到测试环境的自动化流水线",
            "部署到生产环境的自动化流水线",
            true
        ));
        assert!(!is_likely_asr_revision(
            "请把前门打开然后把后门关闭",
            "请把后门打开然后把前门关闭",
            true
        ));
        assert!(!is_likely_asr_revision(
            "开启自动生产环境部署流程",
            "关闭自动生产环境部署流程",
            true
        ));
        assert!(is_likely_asr_revision(
            "而是和2价原子，对吧？OK",
            "是是核二价原子，对吧？OK。",
            true
        ));

        // Proactive pre-speech flush (e.g. pasted note) during a barge-in must
        // NOT let `SpeakingCanceled` clobber Turn 0's `late_final_turn_idx`, AND
        // a delayed Turn 0 *delta* arriving afterwards must refine Turn 0 rather
        // than overwriting the pre-speech flushed cancellation.
        let mut rec_note_barge = sample_record();
        let mut ch_note_barge = 0usize;
        let mut p_note_barge = PendingUserTranscript::default();
        p_note_barge.on_delta(
            &mut rec_note_barge,
            &mut ch_note_barge,
            "human",
            "Deploy to prod",
            None,
        );
        assert!(p_note_barge.on_speaking_started(
            &mut rec_note_barge,
            &mut ch_note_barge,
            "human".into()
        ));
        p_note_barge.on_delta(
            &mut rec_note_barge,
            &mut ch_note_barge,
            "human",
            "Cancel that",
            None,
        );
        assert!(p_note_barge.flush_if_pending(
            &mut rec_note_barge,
            &mut ch_note_barge,
            "human".into()
        ));
        push_turn(
            &mut rec_note_barge,
            &mut ch_note_barge,
            "human".into(),
            "[note: hold]",
        );
        p_note_barge.on_agent_turn_finished();
        p_note_barge.on_delta(
            &mut rec_note_barge,
            &mut ch_note_barge,
            "human",
            "Deploy to prod!",
            None,
        );
        assert_eq!(rec_note_barge.turns[0].text, "Deploy to prod!");
        assert_eq!(rec_note_barge.turns[1].text, "Cancel that");
        assert!(p_note_barge.on_final(
            &mut rec_note_barge,
            &mut ch_note_barge,
            "human".into(),
            "Deploy to prod.",
            None
        ));
        assert!(p_note_barge.on_final(
            &mut rec_note_barge,
            &mut ch_note_barge,
            "human".into(),
            "Cancel that.",
            None
        ));
        assert_eq!(rec_note_barge.turns.len(), 3);
        assert_eq!(rec_note_barge.turns[0].text, "Deploy to prod.");
        assert_eq!(rec_note_barge.turns[1].text, "Cancel that.");
        assert_eq!(rec_note_barge.turns[2].text, "[note: hold]");

        // Multi-step intermediate ASR partial stepping stones ("改为测试" ->
        // "好的。" -> partial "改为" -> final "改为生产", and 1-char "改为甲" ->
        // partial "改为" -> final "改为乙") must NEVER overwrite Turn 0 or drift
        // its immutable baseline.
        for (turn0, mid, turn2) in [
            (
                "请把默认部署环境改为测试",
                "请把默认部署环境改为",
                "请把默认部署环境改为生产",
            ),
            (
                "请把默认部署环境改为甲",
                "请把默认部署环境改为",
                "请把默认部署环境改为乙",
            ),
        ] {
            let mut rec_step = sample_record();
            let mut ch_step = 0usize;
            let mut p_step = PendingUserTranscript::default();
            p_step.on_delta(&mut rec_step, &mut ch_step, "human", turn0, None);
            assert!(p_step.on_speaking_started(&mut rec_step, &mut ch_step, "human".into()));
            push_turn(&mut rec_step, &mut ch_step, "agent".into(), "好的。");
            p_step.on_agent_turn_finished();
            p_step.on_delta(&mut rec_step, &mut ch_step, "human", mid, None);
            assert!(p_step.on_final(&mut rec_step, &mut ch_step, "human".into(), turn2, None));
            assert_eq!(rec_step.turns.len(), 3);
            assert_eq!(rec_step.turns[0].text, turn0);
            assert_eq!(rec_step.turns[1].text, "好的。");
            assert_eq!(rec_step.turns[2].text, turn2);
        }

        // Interleaved pasted note flushing Turn 2 partial must still preserve
        // Turn 2 priority while retaining the exact-normalized Turn 0 exception.
        let mut rec_note_turn2 = sample_record();
        let mut ch_note_turn2 = 0usize;
        let mut p_note_turn2 = PendingUserTranscript::default();
        p_note_turn2.on_delta(
            &mut rec_note_turn2,
            &mut ch_note_turn2,
            "human",
            "请把默认部署环境改为甲",
            None,
        );
        assert!(p_note_turn2.on_speaking_started(
            &mut rec_note_turn2,
            &mut ch_note_turn2,
            "human".into()
        ));
        push_turn(
            &mut rec_note_turn2,
            &mut ch_note_turn2,
            "agent".into(),
            "好的。",
        );
        p_note_turn2.on_agent_turn_finished();
        p_note_turn2.on_delta(
            &mut rec_note_turn2,
            &mut ch_note_turn2,
            "human",
            "请把默认部署环境改",
            None,
        );
        assert!(p_note_turn2.flush_if_pending(
            &mut rec_note_turn2,
            &mut ch_note_turn2,
            "human".into()
        ));
        push_turn(
            &mut rec_note_turn2,
            &mut ch_note_turn2,
            "human".into(),
            "Cargo.toml",
        );
        // Exact-normalized Turn 0 delayed final still refines Turn 0 in place:
        assert!(p_note_turn2.on_final(
            &mut rec_note_turn2,
            &mut ch_note_turn2,
            "human".into(),
            "请把默认部署环境改为甲。",
            None
        ));
        // Turn 2 final updates Turn 2 (never Turn 0):
        assert!(p_note_turn2.on_final(
            &mut rec_note_turn2,
            &mut ch_note_turn2,
            "human".into(),
            "请把默认部署环境改为乙",
            None
        ));
        assert_eq!(rec_note_turn2.turns.len(), 4);
        assert_eq!(rec_note_turn2.turns[0].text, "请把默认部署环境改为甲。");
        assert_eq!(rec_note_turn2.turns[1].text, "好的。");
        assert_eq!(rec_note_turn2.turns[2].text, "请把默认部署环境改为乙");
        assert_eq!(rec_note_turn2.turns[3].text, "Cargo.toml");

        // Also verify Turn 2 final arriving WITHOUT an exact Turn 0 final:
        let mut rec_note_turn2_only = sample_record();
        let mut ch_note_turn2_only = 0usize;
        let mut p_note_turn2_only = PendingUserTranscript::default();
        p_note_turn2_only.on_delta(
            &mut rec_note_turn2_only,
            &mut ch_note_turn2_only,
            "human",
            "请把默认部署环境改为甲",
            None,
        );
        assert!(p_note_turn2_only.on_speaking_started(
            &mut rec_note_turn2_only,
            &mut ch_note_turn2_only,
            "human".into()
        ));
        push_turn(
            &mut rec_note_turn2_only,
            &mut ch_note_turn2_only,
            "agent".into(),
            "好的。",
        );
        p_note_turn2_only.on_agent_turn_finished();
        p_note_turn2_only.on_delta(
            &mut rec_note_turn2_only,
            &mut ch_note_turn2_only,
            "human",
            "请把默认部署环境改",
            None,
        );
        assert!(p_note_turn2_only.flush_if_pending(
            &mut rec_note_turn2_only,
            &mut ch_note_turn2_only,
            "human".into()
        ));
        push_turn(
            &mut rec_note_turn2_only,
            &mut ch_note_turn2_only,
            "human".into(),
            "Cargo.toml",
        );
        assert!(p_note_turn2_only.on_final(
            &mut rec_note_turn2_only,
            &mut ch_note_turn2_only,
            "human".into(),
            "请把默认部署环境改为乙",
            None
        ));
        assert_eq!(rec_note_turn2_only.turns.len(), 4);
        assert_eq!(rec_note_turn2_only.turns[0].text, "请把默认部署环境改为甲");
        assert_eq!(rec_note_turn2_only.turns[1].text, "好的。");
        assert_eq!(rec_note_turn2_only.turns[2].text, "请把默认部署环境改为乙");
        assert_eq!(rec_note_turn2_only.turns[3].text, "Cargo.toml");

        // During active speech (`flushed_locked_on_speaking`), multi-step partial
        // truncation + replacement must also preserve Turn 0 against its
        // immutable `flushed_baseline`.
        let mut rec_spk_step = sample_record();
        let mut ch_spk_step = 0usize;
        let mut p_spk_step = PendingUserTranscript::default();
        p_spk_step.on_delta(
            &mut rec_spk_step,
            &mut ch_spk_step,
            "human",
            "请把默认部署环境改为测试",
            None,
        );
        assert!(p_spk_step.on_speaking_started(
            &mut rec_spk_step,
            &mut ch_spk_step,
            "human".into()
        ));
        p_spk_step.on_delta(
            &mut rec_spk_step,
            &mut ch_spk_step,
            "human",
            "请把默认部署环境改为测",
            None,
        );
        p_spk_step.on_delta(
            &mut rec_spk_step,
            &mut ch_spk_step,
            "human",
            "请把默认部署环境改为",
            None,
        );
        assert!(p_spk_step.on_final(
            &mut rec_spk_step,
            &mut ch_spk_step,
            "human".into(),
            "请把默认部署环境改为生产",
            None
        ));
        assert_eq!(rec_spk_step.turns.len(), 2);
        assert_eq!(rec_spk_step.turns[0].text, "请把默认部署环境改为测试");
        assert_eq!(rec_spk_step.turns[1].text, "请把默认部署环境改为生产");

        // Eviction beyond 64 concurrent identified drafts flushes oldest in arrival order
        // so late finals for evicted utterances update their original turn slot in place.
        let mut rec_evict = sample_record();
        let mut ch_evict = 0usize;
        let mut p_evict = PendingUserTranscript::default();
        p_evict.on_delta(&mut rec_evict, &mut ch_evict, "human", "first-unid", None);
        for i in 0..65 {
            p_evict.on_delta(
                &mut rec_evict,
                &mut ch_evict,
                "human",
                &format!("utt-draft-{i}"),
                Some(&format!("id-{i}")),
            );
        }
        assert!(p_evict.on_final(
            &mut rec_evict,
            &mut ch_evict,
            "human".into(),
            "utt-final-64",
            Some("id-64")
        ));
        assert!(p_evict.on_final(
            &mut rec_evict,
            &mut ch_evict,
            "human".into(),
            "utt-final-0",
            Some("id-0")
        ));
        assert!(p_evict.on_final(
            &mut rec_evict,
            &mut ch_evict,
            "human".into(),
            "first-unid.",
            None
        ));
        assert_eq!(rec_evict.turns[0].text, "first-unid.");
        assert_eq!(rec_evict.turns[1].text, "utt-final-0");
        assert_eq!(rec_evict.turns.last().unwrap().text, "utt-final-64");

        // P0-2b: Unrelated barge-in ("Explain the project" -> SpeakingStarted ->
        // partial "Stop" -> SpeakingCanceled -> final "Stop") must NOT overwrite
        // the preceding caller question.
        let mut record_barge = sample_record();
        let mut chars_barge = 0usize;
        let mut pending_barge = PendingUserTranscript::default();
        pending_barge.on_delta(
            &mut record_barge,
            &mut chars_barge,
            "human",
            "Explain the project",
            None,
        );
        assert!(pending_barge.on_speaking_started(
            &mut record_barge,
            &mut chars_barge,
            "human".into()
        ));
        pending_barge.on_delta(&mut record_barge, &mut chars_barge, "human", "Stop", None);
        pending_barge.on_agent_turn_finished();
        assert!(pending_barge.on_final(
            &mut record_barge,
            &mut chars_barge,
            "human".into(),
            "Stop",
            None,
        ));
        assert_eq!(record_barge.turns.len(), 2);
        assert_eq!(record_barge.turns[0].text, "Explain the project");
        assert_eq!(record_barge.turns[1].text, "Stop");

        // P0-1 safe echo revision: explicit matching `utterance_id` DOES collapse cleanly.
        let mut record3 = sample_record();
        let mut chars3 = 0usize;
        let mut pending3 = PendingUserTranscript::default();
        assert!(pending3.on_final(
            &mut record3,
            &mut chars3,
            "guest-6".into(),
            "你好，我是 FUGU 项目的，你能看到我们之前对话吗",
            Some("utt-1"),
        ));
        assert!(pending3.on_final(
            &mut record3,
            &mut chars3,
            "guest-6".into(),
            "你能看到我们之前的对话吗？",
            Some("utt-1"),
        ));
        assert_eq!(record3.turns.len(), 1);
        assert_eq!(record3.turns[0].text, "你能看到我们之前的对话吗？");

        // P1-6: Interleaved utterance IDs A and B never lose drafts or duplicate turns.
        let mut record_inter = sample_record();
        let mut chars_inter = 0usize;
        let mut pending_inter = PendingUserTranscript::default();
        pending_inter.on_delta(
            &mut record_inter,
            &mut chars_inter,
            "human",
            "First question",
            Some("utt-A"),
        );
        assert!(pending_inter.on_speaking_started(
            &mut record_inter,
            &mut chars_inter,
            "human".into()
        ));
        push_turn(
            &mut record_inter,
            &mut chars_inter,
            "Agent".into(),
            "Answer A",
        );
        pending_inter.on_agent_turn_finished();
        pending_inter.on_delta(
            &mut record_inter,
            &mut chars_inter,
            "human",
            "Second question",
            Some("utt-B"),
        );
        // Delayed final for A updates Turn 0 in place and preserves B's pending draft.
        assert!(pending_inter.on_final(
            &mut record_inter,
            &mut chars_inter,
            "human".into(),
            "First question?",
            Some("utt-A"),
        ));
        assert!(pending_inter.flush_if_pending(
            &mut record_inter,
            &mut chars_inter,
            "human".into()
        ));
        assert_eq!(record_inter.turns.len(), 3);
        assert_eq!(record_inter.turns[0].text, "First question?");
        assert_eq!(record_inter.turns[2].text, "Second question");

        // P0-2: Unrelated follow-up after `SpeakingDone` ("Show logs" -> "Show costs",
        // "No" -> "Now show me the test results") must NOT overwrite Turn 0.
        let mut record4 = sample_record();
        let mut chars4 = 0usize;
        let mut pending4 = PendingUserTranscript::default();
        pending4.on_delta(&mut record4, &mut chars4, "human", "Show logs", None);
        assert!(pending4.on_speaking_started(&mut record4, &mut chars4, "human".into()));
        push_turn(&mut record4, &mut chars4, "Agent".into(), "Which logs?");
        pending4.on_agent_turn_finished();
        assert!(pending4.on_final(
            &mut record4,
            &mut chars4,
            "human".into(),
            "Show costs",
            None
        ));
        assert_eq!(record4.turns.len(), 3);
        assert_eq!(record4.turns[0].text, "Show logs");
        assert_eq!(record4.turns[2].text, "Show costs");

        let mut record5 = sample_record();
        let mut chars5 = 0usize;
        let mut pending5 = PendingUserTranscript::default();
        pending5.on_delta(&mut record5, &mut chars5, "human", "No", None);
        assert!(pending5.on_speaking_started(&mut record5, &mut chars5, "human".into()));
        push_turn(&mut record5, &mut chars5, "Agent".into(), "Understood.");
        pending5.on_agent_turn_finished();
        assert!(pending5.on_final(
            &mut record5,
            &mut chars5,
            "human".into(),
            "Now show me the test results",
            None,
        ));
        assert_eq!(record5.turns.len(), 3);
        assert_eq!(record5.turns[0].text, "No");
        assert_eq!(record5.turns[2].text, "Now show me the test results");

        // P1-6/P1-7: Substantive pre-speech refinement across ToolCalls or pasted note (`ice` -> note -> `eyes`).
        let mut record6 = sample_record();
        let mut chars6 = 0usize;
        let mut pending6 = PendingUserTranscript::default();
        pending6.on_delta(&mut record6, &mut chars6, "human", "ice", None);
        assert!(pending6.flush_if_pending(&mut record6, &mut chars6, "human".into()));
        push_turn(
            &mut record6,
            &mut chars6,
            "human (note)".into(),
            "Cargo.toml",
        );
        assert!(pending6.on_final(&mut record6, &mut chars6, "human".into(), "eyes", None));
        assert_eq!(record6.turns.len(), 2);
        assert_eq!(record6.turns[0].text, "eyes");
        assert_eq!(record6.turns[1].speaker, "human (note)");

        // P2-6: >200-char + emoji Unicode transcripts compare the actual tail cleanly,
        // and Greek/BOM normalization matches TS character-for-character.
        let long_prefix = "😀".repeat(210);
        let with_echo = format!("{long_prefix}\u{FEFF} 你能看到我们之前对话吗");
        assert!(is_likely_asr_revision(
            &with_echo,
            "你能看到我们之前的对话吗？",
            false
        ));
        assert_eq!(normalize_asr_chars("ΟΣ"), vec!['ο', 'σ']);
    }

    #[test]
    fn align_pcm16_stream_preserves_samples_split_across_odd_chunks() {
        let mut carry = None;
        let a = align_pcm16_stream(&mut carry, &[0x01, 0x02, 0x03]);
        assert_eq!(a, vec![0x01, 0x02]);
        assert_eq!(carry, Some(0x03));
        let b = align_pcm16_stream(&mut carry, &[0x04, 0x05, 0x06]);
        assert_eq!(b, vec![0x03, 0x04, 0x05, 0x06]);
        assert_eq!(carry, None);
    }

    #[tokio::test]
    async fn outbound_client_absorbs_large_tts_burst_orders_audio_end_and_flushes_atomically() {
        use std::pin::Pin;
        use std::task::{Context, Poll, Waker};

        struct GateState {
            paused: bool,
            waker: Option<Waker>,
        }

        struct GatedSink {
            gate: Arc<Mutex<GateState>>,
            parked: Arc<Notify>,
            sent: Arc<Mutex<Vec<AxumWsMessage>>>,
        }

        impl GatedSink {
            fn set_paused(gate: &Mutex<GateState>, paused: bool) {
                let waker = {
                    let mut g = gate.lock().unwrap_or_else(|e| e.into_inner());
                    g.paused = paused;
                    if !paused {
                        g.waker.take()
                    } else {
                        None
                    }
                };
                if let Some(w) = waker {
                    w.wake();
                }
            }
        }

        impl Sink<AxumWsMessage> for GatedSink {
            type Error = ();

            fn poll_ready(
                self: Pin<&mut Self>,
                cx: &mut Context<'_>,
            ) -> Poll<Result<(), Self::Error>> {
                let mut g = self.gate.lock().unwrap_or_else(|e| e.into_inner());
                if g.paused {
                    // Register waker synchronously BEFORE notifying `parked` so
                    // unpausing can never race with waker registration.
                    g.waker = Some(cx.waker().clone());
                    drop(g);
                    self.parked.notify_waiters();
                    return Poll::Pending;
                }
                Poll::Ready(Ok(()))
            }

            fn start_send(self: Pin<&mut Self>, item: AxumWsMessage) -> Result<(), Self::Error> {
                self.sent
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(item);
                Ok(())
            }

            fn poll_flush(
                self: Pin<&mut Self>,
                _cx: &mut Context<'_>,
            ) -> Poll<Result<(), Self::Error>> {
                Poll::Ready(Ok(()))
            }

            fn poll_close(
                self: Pin<&mut Self>,
                _cx: &mut Context<'_>,
            ) -> Poll<Result<(), Self::Error>> {
                Poll::Ready(Ok(()))
            }
        }

        // 1. Large 100-chunk burst (~2 MB) + ordered `audio_end`: control preempts
        // PCM, all 100 audio chunks arrive in order with 0 drops, and `audio_end`
        // arrives strictly AFTER the 100th PCM chunk.
        let gate = Arc::new(Mutex::new(GateState {
            paused: true,
            waker: None,
        }));
        let parked = Arc::new(Notify::new());
        let sent = Arc::new(Mutex::new(Vec::new()));
        let client = OutboundClient::spawn_with_sink(GatedSink {
            gate: Arc::clone(&gate),
            parked: Arc::clone(&parked),
            sent: Arc::clone(&sent),
        });

        let parked_wait = parked.notified();
        tokio::pin!(parked_wait);
        parked_wait.as_mut().enable();
        assert!(client.send_json(&json!({ "type": "hold_1" })));
        tokio::time::timeout(Duration::from_secs(1), parked_wait)
            .await
            .expect("writer should park on paused sink");

        for i in 0u16..100 {
            let mut chunk = vec![0u8; 20_000];
            chunk[..2].copy_from_slice(&i.to_le_bytes());
            assert!(client.send_audio(chunk));
        }
        assert!(client.send_audio_end());
        assert!(client.send_critical_json(&json!({ "type": "state", "state": "listening" })));

        GatedSink::set_paused(&gate, false);

        // Wait for hold_1 + state + 100 PCM + audio_end = 103 frames.
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if sent.lock().unwrap().len() >= 103 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("all burst frames and audio_end should drain");

        {
            let frames = sent.lock().unwrap();
            assert!(matches!(frames[0], AxumWsMessage::Text(_)));
            assert!(matches!(frames[1], AxumWsMessage::Text(_)));
            let bin_indices: Vec<u16> = frames
                .iter()
                .filter_map(|m| match m {
                    AxumWsMessage::Binary(b) => Some(u16::from_le_bytes([b[0], b[1]])),
                    _ => None,
                })
                .collect();
            assert_eq!(bin_indices, (0u16..100).collect::<Vec<_>>());
            assert!(
                matches!(frames.last(), Some(AxumWsMessage::Text(t)) if t.contains("audio_end")),
                "audio_end must follow the final PCM frame"
            );
        }

        // 2. Atomic barge-in flush drops queued stale audio, sends `barge_in` +
        // `state: listening`, and guarantees post-barge-in audio follows `barge_in`.
        GatedSink::set_paused(&gate, true);
        sent.lock().unwrap().clear();
        let parked_wait = parked.notified();
        tokio::pin!(parked_wait);
        parked_wait.as_mut().enable();
        assert!(client.send_json(&json!({ "type": "hold_2" })));
        tokio::time::timeout(Duration::from_secs(1), parked_wait)
            .await
            .expect("writer should park before barge-in flush");

        for i in 0u16..30 {
            assert!(client.send_audio(vec![(i & 0xff) as u8; 10_000]));
        }
        assert!(client.cancel_audio_and_send_barge_in());
        assert!(client.send_audio(vec![0xAB, 0xCD, 0xEF, 0x01]));

        GatedSink::set_paused(&gate, false);

        // hold_2 + barge_in + state:listening + post-barge-in PCM = 4 frames.
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if sent.lock().unwrap().len() >= 4 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("post-barge-in frames should drain");

        tokio::time::sleep(Duration::from_millis(20)).await;
        {
            let frames = sent.lock().unwrap();
            assert_eq!(frames.len(), 4);
            assert!(matches!(&frames[1], AxumWsMessage::Text(t) if t.contains("barge_in")));
            assert!(matches!(&frames[2], AxumWsMessage::Text(t) if t.contains("listening")));
            assert!(
                matches!(&frames[3], AxumWsMessage::Binary(b) if b.as_ref() == [0xAB, 0xCD, 0xEF, 0x01])
            );
        }

        client.close().await;
    }

    #[test]
    fn outbound_queue_enforces_byte_budget_and_flushes_cleanly() {
        let q = OutboundQueue::new();
        // Fill exactly to 4 MiB cap (2048 frames x 2048 B = 4 MiB)
        for _ in 0..2048 {
            assert!(q.push_audio(vec![1u8; 2048]));
        }
        // One more frame exceeds cap -> dropped (returns true, count unchanged)
        assert!(q.push_audio(vec![2u8; 2048]));
        {
            let guard = q.state.lock().unwrap();
            assert_eq!(guard.audio.len(), 2048);
            assert_eq!(guard.audio_bytes, MAX_CLIENT_AUDIO_BYTES_QUEUED);
            assert_eq!(guard.dropped_audio_frames, 1);
        }
        // `push_audio_end()` at the 2048-frame limit must evict the tail PCM
        // frame rather than silently dropping the end marker, and a subsequent
        // `begin_speaking()` must preserve that `AudioEnd` marker while evicting
        // an older PCM chunk instead.
        assert!(q.push_audio_end());
        assert!(q.begin_speaking());
        {
            let guard = q.state.lock().unwrap();
            assert_eq!(guard.audio.len(), 2048);
            let len = guard.audio.len();
            assert!(matches!(
                guard.audio.get(len - 2),
                Some(AudioQueueItem::AudioEnd(0))
            ));
            assert!(matches!(
                guard.audio.get(len - 1),
                Some(AudioQueueItem::AudioStart(1))
            ));
        }
        assert_eq!(q.flush_audio(), 2048);
        assert!(matches!(
            q.pop_next(),
            NextOutbound::Msg(AxumWsMessage::Text(t)) if t.contains("\"speaking\"")
        ));
        assert!(matches!(q.pop_next(), NextOutbound::Empty));
        q.mark_closed();
        assert!(!q.push_audio(vec![3u8; 64]));
    }
}
