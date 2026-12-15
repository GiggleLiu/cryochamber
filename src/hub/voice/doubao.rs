//! Volcengine **Doubao-Seed-Realtime-1.0** (`wss://openspeech.bytedance.com/api/v3/seedrealtime`)
//! implementation of [`VoiceProviderFactory`].
//!
//! Verified wire contract:
//! - Single auth header: `X-Api-Key` (plus `X-Api-Connect-Id` UUID)
//! - Pure JSON text frames in both directions
//! - `session.create` with `model: "1.3.0.0"`, 16 kHz mono PCM uplink (`pcm`),
//!   24 kHz `pcm_s16le` downlink, flat OpenAI-Realtime `tools`, and top-level
//!   `extension` sibling for ASR hotwords & dialog options
//! - Uplink audio paced at 20 ms (640 B) frames; `input_audio_mute.commit` /
//!   `input_audio_unmute.commit` keep muted connections alive
//! - Parallel tool calls returned as one `conversation.item.create` batch with
//!   `role: "tool"`

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::OnceLock;
use std::time::Duration;

use anyhow::{Context, Result};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message as WsMessage;

use crate::hub::voice::config::DoubaoVoiceConfig;
use crate::hub::voice::provider::{
    BoxFuture, ProviderCommand, ProviderEvent, ProviderHandle, ProviderShutdown, ProviderToolCall,
    VoiceProviderFactory, VoiceSessionParams,
};

const INPUT_SAMPLE_RATE: u32 = 16_000;
const OUTPUT_SAMPLE_RATE: u32 = 24_000;
/// 20 ms of 16 kHz 16-bit mono PCM = 320 samples = 640 bytes.
const FRAME_BYTES: usize = 640;
/// Cap queued uplink audio at ~2 seconds to avoid latency creep on jittery links.
const MAX_UPLINK_QUEUE_BYTES: usize = 64_000;

pub struct DoubaoSeedRealtimeFactory {
    cfg: DoubaoVoiceConfig,
}

impl DoubaoSeedRealtimeFactory {
    pub fn new(cfg: DoubaoVoiceConfig) -> Self {
        Self { cfg }
    }
}

impl VoiceProviderFactory for DoubaoSeedRealtimeFactory {
    fn name(&self) -> &'static str {
        "doubao-seed-realtime"
    }

    fn connect(&self, params: VoiceSessionParams) -> BoxFuture<'_, Result<ProviderHandle>> {
        let cfg = self.cfg.clone();
        Box::pin(async move { connect_doubao(cfg, params).await })
    }
}

#[allow(deprecated)]
fn ensure_rustls_provider() {
    static INIT: OnceLock<()> = OnceLock::new();
    INIT.get_or_init(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

async fn connect_doubao(
    cfg: DoubaoVoiceConfig,
    params: VoiceSessionParams,
) -> Result<ProviderHandle> {
    ensure_rustls_provider();

    let mut request = cfg
        .ws_url
        .as_str()
        .into_client_request()
        .with_context(|| format!("invalid Doubao WS URL: {}", cfg.ws_url))?;
    request.headers_mut().insert(
        "X-Api-Key",
        HeaderValue::from_str(cfg.api_key.trim()).context("invalid Doubao X-Api-Key header")?,
    );
    request.headers_mut().insert(
        "X-Api-Connect-Id",
        HeaderValue::from_str(&uuid::Uuid::new_v4().to_string())
            .context("invalid connect-id header")?,
    );

    let (ws_stream, _response) = tokio_tungstenite::connect_async(request)
        .await
        .context("connecting to Doubao-Seed-Realtime WebSocket")?;
    let (mut ws_sink, mut ws_source) = ws_stream.split();

    let init_frame = build_session_create(&cfg, &params);
    ws_sink
        .send(WsMessage::Text(init_frame.to_string().into()))
        .await
        .context("sending Doubao session.create")?;

    let (cmd_tx, mut cmd_rx) = mpsc::channel::<ProviderCommand>(128);
    let (event_tx, event_rx) = mpsc::channel::<ProviderEvent>(256);
    let (pong_tx, mut pong_rx) = mpsc::channel::<tokio_tungstenite::tungstenite::Bytes>(8);
    let (ready_tx, mut ready_rx) = watch::channel(false);
    let (cancel_tx, mut cancel_rx_writer) = watch::channel(false);
    let mut cancel_rx_reader = cancel_tx.subscribe();
    let (done_tx, done_rx) = watch::channel(false);

    let greeting = params.greeting.clone();
    let event_tx_writer = event_tx.clone();

    // Writer + 20ms audio pacer task
    let writer_handle = tokio::spawn(async move {
        let mut pcm_queue: VecDeque<u8> = VecDeque::with_capacity(FRAME_BYTES * 8);
        let mut muted = false;
        let mut tick = tokio::time::interval(Duration::from_millis(20));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        // Wait for `session.created` while still honoring cancellation so a
        // hangup during handshake exits immediately instead of hanging for 15s.
        let ready_status = tokio::time::timeout(Duration::from_secs(15), async {
            tokio::select! {
                res = wait_flag(&mut ready_rx) => res.then_some(true).ok_or(()),
                _ = wait_flag(&mut cancel_rx_writer) => Ok(false),
            }
        })
        .await;
        match ready_status {
            Ok(Ok(true)) => {}
            Ok(Ok(false)) => {
                let _ = ws_sink.close().await;
                return;
            }
            Ok(Err(_)) => {
                // Reader exited before `session.created` (it already reported closure/error).
                return;
            }
            Err(_) => {
                eprintln!("[voice:doubao] timed out waiting for session.created");
                let _ = event_tx_writer
                    .send(ProviderEvent::Error(
                        "Voice provider handshake timed out waiting for session.created.".into(),
                    ))
                    .await;
                let _ = event_tx_writer.send(ProviderEvent::Closed).await;
                let _ = ws_sink.close().await;
                return;
            }
        }

        if let Some(hello) = greeting.filter(|s| !s.trim().is_empty()) {
            let frame = json!({
                "type": "speech_text_buffer.commit",
                "event_id": next_event_id(),
                "text": hello,
            });
            if let Err(err) = ws_sink
                .send(WsMessage::Text(frame.to_string().into()))
                .await
            {
                let _ = event_tx_writer
                    .send(ProviderEvent::Error(format!("Doubao send failed: {err}")))
                    .await;
                let _ = event_tx_writer.send(ProviderEvent::Closed).await;
                return;
            }
        }

        let silence_b64 = BASE64.encode([0u8; FRAME_BYTES]);

        loop {
            tokio::select! {
                _ = wait_flag(&mut cancel_rx_writer) => {
                    let close_frame = json!({
                        "type": "session.close",
                        "event_id": next_event_id(),
                    });
                    let _ = tokio::time::timeout(
                        Duration::from_secs(1),
                        ws_sink.send(WsMessage::Text(close_frame.to_string().into())),
                    ).await;
                    let _ = tokio::time::timeout(Duration::from_secs(1), ws_sink.close()).await;
                    return;
                }
                cmd = cmd_rx.recv() => {
                    let Some(cmd) = cmd else {
                        let close_frame = json!({
                            "type": "session.close",
                            "event_id": next_event_id(),
                        });
                        let _ = ws_sink.send(WsMessage::Text(close_frame.to_string().into())).await;
                        let _ = ws_sink.close().await;
                        return;
                    };
                    match cmd {
                        ProviderCommand::SendAudioPcm16k(bytes) => {
                            if muted {
                                continue;
                            }
                            if pcm_queue.len() + bytes.len() > MAX_UPLINK_QUEUE_BYTES {
                                let overflow = (pcm_queue.len() + bytes.len())
                                    .saturating_sub(MAX_UPLINK_QUEUE_BYTES);
                                // Keep 16-bit s16le sample alignment by dropping an even byte count.
                                let aligned_overflow = overflow.saturating_add(1) & !1;
                                let max_even = pcm_queue.len() & !1;
                                let drop_n = aligned_overflow.min(max_even);
                                for _ in 0..drop_n {
                                    pcm_queue.pop_front();
                                }
                            }
                            pcm_queue.extend(bytes);
                        }
                        ProviderCommand::Mute => {
                            if !muted {
                                muted = true;
                                pcm_queue.clear();
                                let frame = json!({
                                    "type": "input_audio_mute.commit",
                                    "event_id": next_event_id(),
                                });
                                if ws_sink.send(WsMessage::Text(frame.to_string().into())).await.is_err() {
                                    return;
                                }
                            }
                        }
                        ProviderCommand::Unmute => {
                            if muted {
                                muted = false;
                                let frame = json!({
                                    "type": "input_audio_unmute.commit",
                                    "event_id": next_event_id(),
                                });
                                if ws_sink.send(WsMessage::Text(frame.to_string().into())).await.is_err() {
                                    return;
                                }
                            }
                        }
                        ProviderCommand::CancelResponse => {
                            let frame = json!({
                                "type": "response.cancel",
                                "event_id": next_event_id(),
                            });
                            if ws_sink.send(WsMessage::Text(frame.to_string().into())).await.is_err() {
                                return;
                            }
                        }
                        ProviderCommand::SayText(text) => {
                            let frame = json!({
                                "type": "speech_text_buffer.commit",
                                "event_id": next_event_id(),
                                "text": text,
                            });
                            if ws_sink.send(WsMessage::Text(frame.to_string().into())).await.is_err() {
                                return;
                            }
                        }
                        ProviderCommand::InjectContext(text) => {
                            let frame = json!({
                                "type": "conversation.item.create",
                                "event_id": next_event_id(),
                                "items": [{
                                    "role": "user",
                                    "content": [{ "type": "input_text", "text": text }],
                                }],
                            });
                            if ws_sink.send(WsMessage::Text(frame.to_string().into())).await.is_err() {
                                return;
                            }
                        }
                        ProviderCommand::SendToolResults(results) => {
                            if results.is_empty() {
                                continue;
                            }
                            let items: Vec<Value> = results
                                .into_iter()
                                .map(|r| {
                                    json!({
                                        "call_id": r.call_id,
                                        "role": "tool",
                                        "content": [{ "type": "input_text", "text": r.output }],
                                    })
                                })
                                .collect();
                            let frame = json!({
                                "type": "conversation.item.create",
                                "event_id": next_event_id(),
                                "items": items,
                            });
                            if ws_sink.send(WsMessage::Text(frame.to_string().into())).await.is_err() {
                                return;
                            }
                        }
                        ProviderCommand::Close => {
                            let frame = json!({
                                "type": "session.close",
                                "event_id": next_event_id(),
                            });
                            let _ = ws_sink.send(WsMessage::Text(frame.to_string().into())).await;
                            let _ = ws_sink.close().await;
                            return;
                        }
                    }
                }
                Some(payload) = pong_rx.recv() => {
                    if let Err(err) = ws_sink.send(WsMessage::Pong(payload)).await {
                        eprintln!("[voice:doubao] pong send failed: {err}");
                        return;
                    }
                }
                _ = tick.tick(), if !muted => {
                    let b64 = if pcm_queue.len() >= FRAME_BYTES {
                        let mut frame = [0u8; FRAME_BYTES];
                        for slot in &mut frame {
                            *slot = pcm_queue.pop_front().unwrap_or(0);
                        }
                        BASE64.encode(frame)
                    } else if !pcm_queue.is_empty() {
                        let mut frame = [0u8; FRAME_BYTES];
                        let n = pcm_queue.len();
                        for slot in frame.iter_mut().take(n) {
                            *slot = pcm_queue.pop_front().unwrap_or(0);
                        }
                        BASE64.encode(frame)
                    } else {
                        silence_b64.clone()
                    };
                    let frame = json!({
                        "type": "input_audio_buffer.append",
                        "audio": b64,
                    });
                    if let Err(err) = ws_sink.send(WsMessage::Text(frame.to_string().into())).await {
                        eprintln!("[voice:doubao] audio append send failed: {err}");
                        return;
                    }
                }
            }
        }
    });

    // Reader task
    let reader_handle = tokio::spawn(async move {
        let mut tracker = CallTracker::default();
        loop {
            let msg = tokio::select! {
                _ = wait_flag(&mut cancel_rx_reader) => break,
                next = ws_source.next() => match next {
                    Some(m) => m,
                    None => break,
                },
            };
            let text = match msg {
                Ok(WsMessage::Text(t)) => t.to_string(),
                Ok(WsMessage::Binary(b)) => String::from_utf8_lossy(&b).into_owned(),
                Ok(WsMessage::Ping(payload)) => {
                    let _ = pong_tx.try_send(payload);
                    continue;
                }
                Ok(WsMessage::Pong(_)) | Ok(WsMessage::Frame(_)) => continue,
                Ok(WsMessage::Close(frame)) => {
                    eprintln!("[voice:doubao] server closed WebSocket: {frame:?}");
                    let _ = event_tx.send(ProviderEvent::Closed).await;
                    break;
                }
                Err(err) => {
                    eprintln!("[voice:doubao] WebSocket read error: {err}");
                    let _ = event_tx
                        .send(ProviderEvent::Error(format!(
                            "Doubao WebSocket error: {err}"
                        )))
                        .await;
                    let _ = event_tx.send(ProviderEvent::Closed).await;
                    break;
                }
            };

            let Ok(val) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            let ev_type = val.get("type").and_then(Value::as_str).unwrap_or("");
            match ev_type {
                "session.created" => {
                    let session_id = val
                        .pointer("/session/id")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let _ = ready_tx.send(true);
                    if event_tx
                        .send(ProviderEvent::Ready { session_id })
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                "session.closed" => {
                    eprintln!("[voice:doubao] session.closed: {val}");
                    let _ = event_tx.send(ProviderEvent::Closed).await;
                    break;
                }
                "response.created" => {
                    tracker.reset_deltas();
                    if event_tx.send(ProviderEvent::SpeakingStarted).await.is_err() {
                        break;
                    }
                }
                "response.canceled" => {
                    tracker.reset_deltas();
                    if event_tx
                        .send(ProviderEvent::SpeakingCanceled)
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                "response.done" => {
                    tracker.reset_deltas();
                    if event_tx.send(ProviderEvent::SpeakingDone).await.is_err() {
                        break;
                    }
                }
                "conversation.item.input_audio_transcription.delta" => {
                    let t = extract_text(&val);
                    let utterance_id = extract_utterance_id(&val);
                    if !t.is_empty()
                        && event_tx
                            .send(ProviderEvent::UserTranscript {
                                text: t,
                                is_final: false,
                                utterance_id,
                            })
                            .await
                            .is_err()
                    {
                        break;
                    }
                }
                "conversation.item.input_audio_transcription.completed" => {
                    let t = extract_text(&val);
                    let utterance_id = extract_utterance_id(&val);
                    if !t.is_empty()
                        && event_tx
                            .send(ProviderEvent::UserTranscript {
                                text: t,
                                is_final: true,
                                utterance_id,
                            })
                            .await
                            .is_err()
                    {
                        break;
                    }
                }
                "response.output_text.delta" => {
                    let t = extract_text(&val);
                    if !t.is_empty()
                        && event_tx
                            .send(ProviderEvent::AgentTranscript {
                                text: t,
                                is_final: false,
                            })
                            .await
                            .is_err()
                    {
                        break;
                    }
                }
                "response.output_text.done" => {
                    let t = extract_text(&val);
                    if !t.is_empty()
                        && event_tx
                            .send(ProviderEvent::AgentTranscript {
                                text: t,
                                is_final: true,
                            })
                            .await
                            .is_err()
                    {
                        break;
                    }
                }
                "response.output_audio.delta" => {
                    if let Some(pcm) = extract_audio(&val) {
                        if !pcm.is_empty()
                            && event_tx
                                .send(ProviderEvent::AudioOutPcm24k(pcm))
                                .await
                                .is_err()
                        {
                            break;
                        }
                    }
                }
                "response.function_call_arguments.delta" => {
                    tracker.push_delta(&val);
                }
                "response.function_call_arguments.done" => {
                    let calls = tracker.extract_done(&val);
                    if !calls.is_empty()
                        && event_tx
                            .send(ProviderEvent::ToolCalls(calls))
                            .await
                            .is_err()
                    {
                        break;
                    }
                }
                "error" => {
                    eprintln!("[voice:doubao] provider error event: {val}");
                    let msg = val
                        .pointer("/error/message")
                        .and_then(Value::as_str)
                        .or_else(|| val.get("message").and_then(Value::as_str))
                        .unwrap_or("Doubao realtime session error")
                        .to_string();
                    if event_tx.send(ProviderEvent::Error(msg)).await.is_err() {
                        break;
                    }
                }
                _ => {}
            }
        }
    });

    tokio::spawn(async move {
        let _ = tokio::join!(writer_handle, reader_handle);
        let _ = done_tx.send(true);
    });

    Ok(ProviderHandle {
        cmd_tx,
        event_rx,
        shutdown: Some(ProviderShutdown::new(cancel_tx, done_rx)),
    })
}

pub fn build_session_create(cfg: &DoubaoVoiceConfig, params: &VoiceSessionParams) -> Value {
    let tools: Vec<Value> = params
        .tools
        .iter()
        .map(|t| {
            json!({
                "type": "function",
                "name": t.name,
                "description": t.description,
                "parameters": t.parameters,
            })
        })
        .collect();

    let mut extension = serde_json::Map::new();
    if !params.hotwords.is_empty() {
        let hotwords: Vec<Value> = params
            .hotwords
            .iter()
            .map(|w| json!({ "word": w }))
            .collect();
        extension.insert(
            "asr".into(),
            json!({ "extra": { "context": { "hotwords": hotwords } } }),
        );
    }

    // Only turn on built-in Volcengine search when an explicit fusion search key
    // is configured; otherwise our `web_search` function tool handles live search.
    let use_volc_search = cfg.enable_websearch
        && cfg
            .volc_websearch_api_key
            .as_deref()
            .is_some_and(|k| !k.trim().is_empty());
    if use_volc_search {
        let mut dialog = serde_json::Map::new();
        dialog.insert("enable_volc_websearch".into(), json!(true));
        if let Some(ref st) = cfg.volc_websearch_type {
            dialog.insert("volc_websearch_type".into(), json!(st));
        }
        if let Some(ref key) = cfg.volc_websearch_api_key {
            dialog.insert("volc_websearch_api_key".into(), json!(key));
        }
        extension.insert("dialog".into(), Value::Object(dialog));
    }

    // Doubao's server-side prompt loader templates `session.instructions` into a
    // YAML double-quoted scalar without escaping backslashes, so any literal `\`
    // (e.g. LaTeX `\Sigma_1`, regex `\d`, Windows paths) triggers:
    //   `yaml: line 44: found unknown escape character`
    // Doubling backslashes here lets the upstream YAML parser decode them back
    // to single literal backslashes cleanly.
    let safe_instructions = params.instructions.replace('\\', "\\\\");

    let mut root = json!({
        "type": "session.create",
        "event_id": next_event_id(),
        "session": {
            "model": cfg.model,
            "instructions": safe_instructions,
            "audio": {
                "input": {
                    "format": { "type": "pcm", "rate": INPUT_SAMPLE_RATE }
                },
                "output": {
                    "format": { "type": "pcm_s16le", "rate": OUTPUT_SAMPLE_RATE },
                    "voice": cfg.voice,
                    "speed": cfg.speed,
                    "loudness": cfg.loudness,
                }
            },
            "tools": tools,
        }
    });

    if !extension.is_empty() {
        if let Some(obj) = root.as_object_mut() {
            obj.insert("extension".into(), Value::Object(extension));
        }
    }
    root
}

async fn wait_flag(rx: &mut tokio::sync::watch::Receiver<bool>) -> bool {
    rx.wait_for(|v| *v).await.is_ok()
}

fn next_event_id() -> String {
    format!("ev_{}", uuid::Uuid::new_v4().simple())
}

fn extract_text(val: &Value) -> String {
    for ptr in [
        "/delta",
        "/text",
        "/transcript",
        "/item/content/0/text",
        "/data/text",
    ] {
        if let Some(s) = val.pointer(ptr).and_then(Value::as_str) {
            return s.to_string();
        }
    }
    String::new()
}

fn extract_utterance_id(val: &Value) -> Option<String> {
    for ptr in ["/item_id", "/utterance_id", "/item/id", "/data/item_id"] {
        if let Some(id) = val
            .pointer(ptr)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(id.to_string());
        }
    }
    None
}

fn extract_audio(val: &Value) -> Option<Vec<u8>> {
    for ptr in ["/delta", "/audio", "/data/audio", "/data/delta"] {
        if let Some(b64) = val.pointer(ptr).and_then(Value::as_str) {
            if let Ok(bytes) = BASE64.decode(b64.as_bytes()) {
                return Some(bytes);
            }
        }
    }
    None
}

#[derive(Default)]
struct CallTracker {
    deltas: HashMap<String, String>,
    delivered: HashSet<String>,
}

impl CallTracker {
    fn reset_deltas(&mut self) {
        self.deltas.clear();
    }

    fn push_delta(&mut self, val: &Value) {
        let Some(call_id) = val
            .get("call_id")
            .or_else(|| val.get("id"))
            .and_then(Value::as_str)
        else {
            return;
        };
        let delta = val
            .get("delta")
            .or_else(|| val.get("arguments"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if !delta.is_empty() {
            self.deltas
                .entry(call_id.to_string())
                .or_default()
                .push_str(delta);
        }
    }

    fn extract_done(&mut self, val: &Value) -> Vec<ProviderToolCall> {
        if self.delivered.len() > 512 {
            self.delivered.clear();
        }
        let raw_items: Vec<&Value> = if let Some(arr) = val.get("items").and_then(Value::as_array) {
            arr.iter().collect()
        } else if let Some(arr) = val.get("calls").and_then(Value::as_array) {
            arr.iter().collect()
        } else if val.get("call_id").is_some() || val.get("name").is_some() {
            vec![val]
        } else {
            Vec::new()
        };

        let mut out = Vec::new();
        for item in raw_items {
            let call_id = item
                .get("call_id")
                .or_else(|| item.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let name = item
                .get("name")
                .or_else(|| item.pointer("/function/name"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let mut arguments = item
                .get("arguments")
                .or_else(|| item.pointer("/function/arguments"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if arguments.trim().is_empty() {
                if let Some(buf) = self.deltas.remove(&call_id) {
                    arguments = buf;
                }
            } else {
                self.deltas.remove(&call_id);
            }
            if name.is_empty() {
                continue;
            }
            if !call_id.is_empty() && !self.delivered.insert(call_id.clone()) {
                continue;
            }
            out.push(ProviderToolCall {
                call_id,
                name,
                arguments,
            });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn call_tracker_preserves_interleaved_argument_deltas() {
        let mut tracker = CallTracker::default();
        tracker.push_delta(&json!({ "call_id": "c1", "delta": "{\"path\":" }));
        tracker.push_delta(&json!({ "call_id": "c2", "delta": "{\"query\":" }));
        tracker.push_delta(&json!({ "call_id": "c1", "delta": "\"README.md\"}" }));
        tracker.push_delta(&json!({ "call_id": "c2", "delta": "\"tokens\"}" }));

        let first = tracker.extract_done(&json!({
            "call_id": "c1",
            "name": "read_file"
        }));
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].call_id, "c1");
        assert_eq!(first[0].arguments, "{\"path\":\"README.md\"}");

        // Completing c1 must NOT erase c2's buffered deltas.
        let second = tracker.extract_done(&json!({
            "call_id": "c2",
            "name": "search_files"
        }));
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].call_id, "c2");
        assert_eq!(second[0].arguments, "{\"query\":\"tokens\"}");
    }
}
