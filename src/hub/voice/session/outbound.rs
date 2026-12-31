//! Bounded outbound WebSocket writer queue, PCM-16 stream alignment,
//! provider channel helpers, and outbound call-request RAII finalization.

use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use axum::extract::ws::{Message as AxumWsMessage, WebSocket};
use futures_util::{Sink, SinkExt};
use serde_json::{json, Value};
use tokio::sync::{mpsc, Notify};

use crate::call_request::{
    self, CallClaimLease, CallRequest, CallRequestStatus, FinalizationProgress,
    FinishCallRequestOutcome,
};
use crate::hub::state::{AppState, DeferredCallKey, SseEvent};
use crate::hub::voice::provider::ProviderCommand;
use crate::lifecycle::ChamberDirPin;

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
pub(super) const MAX_CLIENT_AUDIO_BYTES_QUEUED: usize = 4 * 1024 * 1024;
const MAX_CLIENT_AUDIO_FRAMES_QUEUED: usize = 2048;
const MAX_DOWNLINK_AUDIO_CHUNK_BYTES: usize = 256 * 1024;

pub(super) enum AudioQueueItem {
    AudioStart(u64),
    Pcm { gen: u64, data: Vec<u8> },
    AudioEnd(u64),
}

pub(super) enum NextOutbound {
    Msg(AxumWsMessage),
    Empty,
    Closed,
}

#[derive(Default)]
pub(super) struct OutboundQueueState {
    ctrl: VecDeque<AxumWsMessage>,
    pub(super) audio: VecDeque<AudioQueueItem>,
    pub(super) audio_bytes: usize,
    audio_gen: u64,
    /// Response generations for which the WebSocket writer task actually
    /// completed at least one `sink.send(Binary(pcm))` call (not merely queue
    /// admission) (Round 81 P2-12).
    delivered_pcm_gens: HashSet<u64>,
    /// Timestamp of the very first downlink PCM frame actually delivered to
    /// the client WebSocket sink (used to measure how long the caller actually
    /// listened to the opening briefing).
    first_pcm_delivered_at: Option<Instant>,
    pub(super) dropped_audio_frames: u64,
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
pub(super) struct OutboundQueue {
    pub(super) state: Mutex<OutboundQueueState>,
    notify: Notify,
}

impl OutboundQueue {
    pub(super) fn new() -> Self {
        Self {
            state: Mutex::new(OutboundQueueState::default()),
            notify: Notify::new(),
        }
    }

    pub(super) fn is_alive(&self) -> bool {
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

    pub(super) fn push_audio(&self, pcm: Vec<u8>) -> bool {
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
                    let gen = guard.audio_gen;
                    guard
                        .audio
                        .push_back(AudioQueueItem::Pcm { gen, data: chunk });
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
            .rposition(|item| matches!(item, AudioQueueItem::Pcm { .. }))?;
        let item = guard.audio.remove(pos)?;
        if let AudioQueueItem::Pcm { ref data, .. } = item {
            guard.audio_bytes = guard.audio_bytes.saturating_sub(data.len());
        }
        Some(item)
    }

    /// Enqueue a generation-tagged end-of-response audio marker strictly after
    /// all PCM frames already queued for the current response. If the audio
    /// queue is full of PCM frames, evict the final PCM frame (outside the lock)
    /// so the end marker is never silently discarded and the client always
    /// transitions cleanly out of audible playback.
    pub(super) fn push_audio_end(&self) -> bool {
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
    pub(super) fn begin_speaking(&self) -> bool {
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
    pub(super) fn flush_audio(&self) -> usize {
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
    pub(super) fn cancel_audio_and_send_barge_in(&self) -> bool {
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

    pub(super) fn current_audio_gen(&self) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .audio_gen
    }

    pub(super) fn record_pcm_delivered(&self, gen: u64) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.delivered_pcm_gens.insert(gen);
        guard
            .first_pcm_delivered_at
            .get_or_insert_with(Instant::now);
    }

    #[cfg(test)]
    pub(super) fn has_delivered_pcm_for_gen(&self, gen: u64) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .delivered_pcm_gens
            .contains(&gen)
    }

    pub(super) fn first_pcm_delivered_at(&self) -> Option<Instant> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .first_pcm_delivered_at
    }

    #[cfg(test)]
    pub(super) fn pop_next(&self) -> NextOutbound {
        self.pop_next_with_pcm_gen().0
    }

    pub(super) fn pop_next_with_pcm_gen(&self) -> (NextOutbound, Option<u64>) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if guard.closed {
            return (NextOutbound::Closed, None);
        }
        if let Some(msg) = guard.ctrl.pop_front() {
            return (NextOutbound::Msg(msg), None);
        }
        if guard.closing {
            return (NextOutbound::Closed, None);
        }
        if let Some(item) = guard.audio.pop_front() {
            return match item {
                AudioQueueItem::AudioStart(gen) => (
                    NextOutbound::Msg(AxumWsMessage::Text(
                        json!({ "type": "audio_start", "gen": gen })
                            .to_string()
                            .into(),
                    )),
                    None,
                ),
                AudioQueueItem::Pcm { gen, data } => {
                    guard.audio_bytes = guard.audio_bytes.saturating_sub(data.len());
                    (
                        NextOutbound::Msg(AxumWsMessage::Binary(data.into())),
                        Some(gen),
                    )
                }
                AudioQueueItem::AudioEnd(gen) => (
                    NextOutbound::Msg(AxumWsMessage::Text(
                        json!({ "type": "audio_end", "gen": gen })
                            .to_string()
                            .into(),
                    )),
                    None,
                ),
            };
        }
        (NextOutbound::Empty, None)
    }

    pub(super) fn mark_closed(&self) {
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
pub(super) struct OutboundClient {
    queue: Arc<OutboundQueue>,
    writer_task: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for OutboundClient {
    fn drop(&mut self) {
        self.queue.begin_close(None);
    }
}

impl OutboundClient {
    pub(super) fn spawn(sink: futures_util::stream::SplitSink<WebSocket, AxumWsMessage>) -> Self {
        Self::spawn_with_sink(sink)
    }

    pub(super) fn spawn_with_sink<S, E>(mut sink: S) -> Self
    where
        S: Sink<AxumWsMessage, Error = E> + Unpin + Send + 'static,
    {
        let queue = Arc::new(OutboundQueue::new());
        let writer_queue = Arc::clone(&queue);
        let writer_task = tokio::spawn(async move {
            loop {
                let next_msg = loop {
                    // Register waiter BEFORE locking so any concurrent enqueue
                    // or close either appears in `pop_next_with_pcm_gen()` or wakes `notified`.
                    let notified = writer_queue.notify.notified();
                    tokio::pin!(notified);
                    notified.as_mut().enable();

                    match writer_queue.pop_next_with_pcm_gen() {
                        (NextOutbound::Msg(msg), pcm_gen) => break Some((msg, pcm_gen)),
                        (NextOutbound::Closed, _) => break None,
                        (NextOutbound::Empty, _) => notified.await,
                    }
                };
                let Some((next_msg, pcm_gen)) = next_msg else {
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
                if let Some(gen) = pcm_gen {
                    writer_queue.record_pcm_delivered(gen);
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

    pub(super) fn is_alive(&self) -> bool {
        self.queue.is_alive()
    }

    pub(super) fn send_json(&self, val: &Value) -> bool {
        self.queue
            .push_ctrl(AxumWsMessage::Text(val.to_string().into()), false)
    }

    pub(super) fn send_critical_json(&self, val: &Value) -> bool {
        self.queue
            .push_ctrl(AxumWsMessage::Text(val.to_string().into()), true)
    }

    pub(super) fn send_pong(&self, payload: axum::body::Bytes) -> bool {
        self.queue.push_ctrl(AxumWsMessage::Pong(payload), false)
    }

    /// Drop any queued downlink PCM chunks immediately (e.g. on manual
    /// interrupt or session loop teardown).
    pub(super) fn flush_audio(&self) {
        let _ = self.queue.flush_audio();
    }

    /// Atomically advance response generation and enqueue `state: speaking`.
    pub(super) fn begin_speaking(&self) -> bool {
        self.queue.begin_speaking()
    }

    /// Atomically flush queued audio and enqueue `barge_in` + `state: listening`.
    pub(super) fn cancel_audio_and_send_barge_in(&self) -> bool {
        self.queue.cancel_audio_and_send_barge_in()
    }

    pub(super) fn current_audio_gen(&self) -> u64 {
        self.queue.current_audio_gen()
    }

    #[cfg(test)]
    pub(super) fn has_delivered_pcm_for_gen(&self, gen: u64) -> bool {
        self.queue.has_delivered_pcm_for_gen(gen)
    }

    pub(super) fn first_pcm_delivered_at(&self) -> Option<Instant> {
        self.queue.first_pcm_delivered_at()
    }

    /// Best-effort bounded audio send: absorbs fast TTS bursts without dropping
    /// chunks under normal network links, while staying bounded if a client
    /// stalls. Returns `false` only if the writer task itself has terminated.
    pub(super) fn send_audio(&self, pcm: Vec<u8>) -> bool {
        self.queue.push_audio(pcm)
    }

    /// Enqueue an ordered `audio_end` marker strictly after the last PCM frame
    /// of the completed response so short tails always flush cleanly.
    pub(super) fn send_audio_end(&self) -> bool {
        self.queue.push_audio_end()
    }

    pub(super) async fn send_json_and_close(mut self, val: Option<&Value>) {
        self.queue.begin_close(val);
        if let Some(handle) = self.writer_task.take() {
            let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
        }
    }

    pub(super) async fn close(self) {
        self.send_json_and_close(None).await;
    }
}

/// Preserve 16-bit s16le sample framing across arbitrary byte-stream chunks by
/// carrying over a single trailing odd byte into the next chunk.
pub(super) fn align_pcm16_stream(carry: &mut Option<u8>, incoming: &[u8]) -> Vec<u8> {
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
pub(super) fn try_send_provider_audio(cmd_tx: &mpsc::Sender<ProviderCommand>, pcm: Vec<u8>) {
    let _ = cmd_tx.try_send(ProviderCommand::SendAudioPcm16k(pcm));
}

/// Bounded async send for control commands (`Mute`, `Unmute`, `CancelResponse`,
/// `InjectContext`, `SendToolResults`, `Close`) so a burst of PCM audio frames
/// cannot silently drop critical state transitions.
pub(super) async fn send_provider_ctrl(
    cmd_tx: &mpsc::Sender<ProviderCommand>,
    cmd: ProviderCommand,
) {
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
pub(super) struct OutboundCallGuard {
    pending: Option<OutboundFinalization>,
}

struct OutboundFinalization {
    app: Weak<AppState>,
    runtime: tokio::runtime::Handle,
    app_tx: tokio::sync::broadcast::Sender<SseEvent>,
    chamber_id: String,
    chamber_dir_pin: Option<ChamberDirPin>,
    chamber_generation: String,
    request_id: String,
    reservation_id: Option<String>,
    final_status: CallRequestStatus,
    progress: FinalizationProgress,
    /// Advisory `flock` lease held across the entire live session and deferred
    /// finalization retries so no other hub or sweep can prematurely reclaim
    /// this active claim (Round 79 P2-1..3).
    _claim_lease: Option<CallClaimLease>,
}

impl OutboundCallGuard {
    #[cfg(test)]
    pub(super) fn new(
        app: &Arc<AppState>,
        chamber_id: &str,
        chamber_dir_pin: &ChamberDirPin,
        chamber_generation: &str,
        req: &CallRequest,
    ) -> Self {
        Self::new_with_lease_and_recovery(
            app,
            chamber_id,
            chamber_dir_pin,
            chamber_generation,
            req,
            None,
            None,
        )
    }

    pub(super) fn new_with_lease_and_recovery(
        app: &Arc<AppState>,
        chamber_id: &str,
        chamber_dir_pin: &ChamberDirPin,
        chamber_generation: &str,
        req: &CallRequest,
        claim_lease: Option<CallClaimLease>,
        displaced_recovery_path: Option<std::path::PathBuf>,
    ) -> Self {
        Self::new_with_lease_and_emergency_receipt(
            app,
            chamber_id,
            chamber_dir_pin,
            chamber_generation,
            req,
            claim_lease,
            displaced_recovery_path,
            None,
        )
    }

    pub(super) fn new_v2(
        app: &Arc<AppState>,
        chamber_id: &str,
        chamber_generation: &str,
        req: &CallRequest,
    ) -> Self {
        Self {
            pending: Some(OutboundFinalization {
                app: Arc::downgrade(app),
                runtime: tokio::runtime::Handle::current(),
                app_tx: app.tx.clone(),
                chamber_id: chamber_id.to_owned(),
                chamber_dir_pin: None,
                chamber_generation: chamber_generation.to_owned(),
                request_id: req.id.clone(),
                reservation_id: req.reservation_id.clone(),
                final_status: CallRequestStatus::Missed,
                progress: FinalizationProgress::with_emergency_receipt(None, None),
                _claim_lease: None,
            }),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn new_with_lease_and_emergency_receipt(
        app: &Arc<AppState>,
        chamber_id: &str,
        chamber_dir_pin: &ChamberDirPin,
        chamber_generation: &str,
        req: &CallRequest,
        claim_lease: Option<CallClaimLease>,
        displaced_recovery_path: Option<std::path::PathBuf>,
        emergency_receipt: Option<crate::call_request::EmergencyClaimReceipt>,
    ) -> Self {
        Self {
            pending: Some(OutboundFinalization {
                app: Arc::downgrade(app),
                runtime: tokio::runtime::Handle::current(),
                app_tx: app.tx.clone(),
                chamber_id: chamber_id.to_owned(),
                chamber_dir_pin: Some(chamber_dir_pin.clone()),
                chamber_generation: chamber_generation.to_owned(),
                request_id: req.id.clone(),
                reservation_id: req.reservation_id.clone(),
                final_status: CallRequestStatus::Missed,
                progress: FinalizationProgress::with_emergency_receipt(
                    displaced_recovery_path,
                    emergency_receipt,
                ),
                _claim_lease: claim_lease,
            }),
        }
    }

    pub(super) fn mark_operator_responded(&mut self) {
        if let Some(pending) = &mut self.pending {
            pending.final_status = CallRequestStatus::Completed;
        }
    }

    pub(super) fn did_operator_respond(&self) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|pending| pending.final_status == CallRequestStatus::Completed)
    }

    /// Persist on the blocking pool before running remote summarization.
    pub(super) async fn finalize_now(&mut self) {
        if let Some(pending) = self.pending.take() {
            let _ = tokio::task::spawn_blocking(move || {
                pending.finish_or_defer(Duration::from_millis(100), Duration::from_millis(250))
            })
            .await;
        }
    }
}

impl Drop for OutboundCallGuard {
    fn drop(&mut self) {
        // Never block an async worker thread with filesystem locks or retry
        // sleeps during Drop: claim the deduplication slot immediately and hand
        // off recovery to a background Tokio task using `spawn_blocking`
        // (Round 77 P2-5).
        if let Some(pending) = self.pending.take() {
            pending.defer_nonblocking(Duration::from_millis(100));
        }
    }
}

struct DeferredFinalizationSlot {
    app: Weak<AppState>,
    key: DeferredCallKey,
}

impl Drop for DeferredFinalizationSlot {
    fn drop(&mut self) {
        if let Some(app) = self.app.upgrade() {
            app.deferred_call_finalizations
                .lock()
                .unwrap()
                .remove(&self.key);
        }
    }
}

impl OutboundFinalization {
    fn claim_deferred_slot(&self) -> Option<DeferredFinalizationSlot> {
        let app = self.app.upgrade()?;
        let key = (
            self.chamber_id.clone(),
            self.request_id.clone(),
            self.reservation_id.clone(),
        );
        if !app
            .deferred_call_finalizations
            .lock()
            .unwrap()
            .insert(key.clone())
        {
            return None;
        }
        Some(DeferredFinalizationSlot {
            app: self.app.clone(),
            key,
        })
    }

    /// Hand off immediately without blocking the caller (used by `Drop`).
    fn defer_nonblocking(self, initial_backoff: Duration) {
        let Some(slot) = self.claim_deferred_slot() else {
            return;
        };
        let runtime = self.runtime.clone();
        runtime.spawn(self.retry_deferred(slot, None, initial_backoff));
    }

    fn finish_or_defer(mut self, immediate_backoff: Duration, deferred_backoff: Duration) {
        match self.attempt(4, immediate_backoff) {
            Ok(outcome) => self.emit(outcome),
            Err(err) => {
                let Some(slot) = self.claim_deferred_slot() else {
                    return;
                };
                eprintln!(
                    "[voice] deferring finalization of outbound call request {}: {err:#}",
                    self.request_id
                );
                let runtime = self.runtime.clone();
                runtime.spawn(self.retry_deferred(slot, Some(deferred_backoff), deferred_backoff));
            }
        }
    }

    async fn retry_deferred(
        mut self,
        slot: DeferredFinalizationSlot,
        first_delay: Option<Duration>,
        mut backoff: Duration,
    ) {
        let mut next_delay = first_delay;
        loop {
            if let Some(delay) = next_delay {
                tokio::time::sleep(delay).await;
            }
            if slot.app.strong_count() == 0 {
                return;
            }
            let result = tokio::task::spawn_blocking(move || {
                let outcome = self.attempt(1, Duration::ZERO);
                (self, outcome)
            })
            .await;
            let Ok((pending, outcome)) = result else {
                return;
            };
            self = pending;
            match outcome {
                Ok(outcome) => {
                    self.emit(outcome);
                    return;
                }
                Err(err) => {
                    if next_delay.is_none() {
                        eprintln!(
                            "[voice] deferring finalization of outbound call request {} after drop: {err:#}",
                            self.request_id
                        );
                    }
                }
            }
            next_delay = Some(backoff);
            backoff = backoff.saturating_mul(2).min(Duration::from_secs(30));
        }
    }

    fn attempt(
        &mut self,
        attempts: usize,
        backoff: Duration,
    ) -> anyhow::Result<FinishCallRequestOutcome> {
        if let Some(app) = self.app.upgrade() {
            if let Some(v2) = app.v2() {
                let Some(ref res_id) = self.reservation_id else {
                    return Ok(FinishCallRequestOutcome::Skipped);
                };
                let now = chrono::Local::now().naive_local();
                let outcome_res = if self.final_status == CallRequestStatus::Completed {
                    v2.db
                        .complete_call_request(&self.chamber_id, &self.request_id, res_id, now)
                } else {
                    v2.db
                        .abandon_call_request(&self.chamber_id, &self.request_id, res_id, now)
                };
                match outcome_res {
                    Ok(rec) => {
                        v2.supervisor.events().emit(
                            crate::supervisor::HubEvent::CallRequestChanged {
                                chamber_id: self.chamber_id.clone(),
                                call_id: rec.id.clone(),
                                status: rec.status,
                            },
                        );
                        if rec.status == CallRequestStatus::Missed {
                            let notice =
                                crate::supervisor::format::unanswered_call_notice_body(&rec);
                            if let Ok(Some(msg)) = v2.db.notify_unanswered_call_in_inbox(
                                &self.chamber_id,
                                &rec.id,
                                &notice,
                                now,
                            ) {
                                v2.supervisor.events().emit(
                                    crate::supervisor::HubEvent::MessageAdded {
                                        chamber_id: self.chamber_id.clone(),
                                        message_id: msg.id,
                                        direction: crate::db::messages::MessageDirection::In,
                                    },
                                );
                                let sup = Arc::clone(&v2.supervisor);
                                let cid = self.chamber_id.clone();
                                self.runtime.spawn(async move {
                                    sup.wake_chamber(&cid).await;
                                });
                            }
                        }
                        return Ok(FinishCallRequestOutcome::Skipped);
                    }
                    Err(crate::db::DbError::Conflict(_) | crate::db::DbError::NotFound(_)) => {
                        return Ok(FinishCallRequestOutcome::Skipped);
                    }
                    Err(err) => return Err(anyhow::Error::new(err)),
                }
            }
        }
        let Some(ref pin) = self.chamber_dir_pin else {
            return Ok(FinishCallRequestOutcome::Skipped);
        };
        call_request::retry_call_finalization(
            pin.canonical_path(),
            Some(pin),
            &self.request_id,
            self.reservation_id.as_deref(),
            self.final_status,
            Some(&self.chamber_generation),
            attempts,
            backoff,
            &mut self.progress,
        )
    }

    fn emit(&self, outcome: FinishCallRequestOutcome) {
        let FinishCallRequestOutcome::Finalized(maybe_written) = outcome else {
            return;
        };
        if let Some((written, msg)) = maybe_written {
            let msg_id = crate::chamber_status::message_id_for_path("inbox", &written);
            let _ = self.app_tx.send(SseEvent::NewMessage {
                id: msg_id,
                chamber_id: self.chamber_id.clone(),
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
        let reason = match self.final_status {
            CallRequestStatus::Completed => "completed",
            CallRequestStatus::Missed => "missed",
            CallRequestStatus::Declined => "declined",
            _ => "ended",
        };
        let _ = self.app_tx.send(SseEvent::CallClaimed {
            chamber_id: self.chamber_id.clone(),
            request_id: self.request_id.clone(),
            reason: reason.to_string(),
        });
        let _ = self.app_tx.send(SseEvent::StatusChange {
            chamber_id: self.chamber_id.clone(),
        });
    }
}

#[cfg(test)]
#[path = "../../../unit_tests/hub/voice/outbound_finalization.rs"]
mod finalization_tests;
