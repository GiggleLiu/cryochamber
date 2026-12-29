//! Alibaba Cloud Model Studio **Qwen-Omni-Realtime**
//! (`wss://dashscope.aliyuncs.com/api-ws/v1/realtime?model=...`)
//! implementation of [`VoiceProviderFactory`].
//!
//! Wire contract (DashScope realtime, OpenAI-Realtime-compatible subset):
//! - Auth header: `Authorization: Bearer <DASHSCOPE_API_KEY>`
//! - Model selection via `?model=<model>` query parameter
//! - First server event `session.created`, then client sends `session.update`
//!   (`modalities`, `voice`, `instructions`, `audio.{input,output}.format`,
//!   `turn_detection`, `input_audio_transcription`, flat `tools`) and waits for
//!   `session.updated`
//! - 16 kHz mono s16le PCM uplink via `input_audio_buffer.append` (20 ms
//!   frames), 24 kHz s16le PCM downlink via `response.audio.delta`
//! - Agent transcript: `response.audio_transcript.{delta,done}`
//! - User transcript: `conversation.item.input_audio_transcription.{delta,completed}`
//! - Tool calls: `response.function_call_arguments.done` (single call per event;
//!   Qwen does NOT support `tool_choice` / `parallel_tool_calls`), results
//!   returned as one `conversation.item.create` per call with
//!   `item.type = "function_call_output"`, then `response.create`
//! - Server-side barge-in: `input_audio_buffer.speech_started` while a response
//!   is active

use std::collections::VecDeque;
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

use crate::hub::voice::config::QwenVoiceConfig;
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

pub struct QwenRealtimeFactory {
    cfg: QwenVoiceConfig,
}

impl QwenRealtimeFactory {
    pub fn new(cfg: QwenVoiceConfig) -> Self {
        Self { cfg }
    }
}

impl VoiceProviderFactory for QwenRealtimeFactory {
    fn name(&self) -> &'static str {
        "qwen-omni-realtime"
    }

    fn connect(&self, params: VoiceSessionParams) -> BoxFuture<'_, Result<ProviderHandle>> {
        let cfg = self.cfg.clone();
        Box::pin(async move { connect_qwen(cfg, params).await })
    }
}

#[allow(deprecated)]
fn ensure_rustls_provider() {
    static INIT: OnceLock<()> = OnceLock::new();
    INIT.get_or_init(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// Append `model=<model>` to the configured WebSocket endpoint.
pub fn build_ws_url(ws_url: &str, model: &str) -> String {
    let base = ws_url.trim();
    let sep = if base.contains('?') { '&' } else { '?' };
    format!("{base}{sep}model={}", model.trim())
}

async fn connect_qwen(cfg: QwenVoiceConfig, params: VoiceSessionParams) -> Result<ProviderHandle> {
    ensure_rustls_provider();

    let url = build_ws_url(&cfg.ws_url, &cfg.model);
    let mut request = url
        .as_str()
        .into_client_request()
        .with_context(|| format!("invalid Qwen realtime WS URL: {url}"))?;
    request.headers_mut().insert(
        "Authorization",
        HeaderValue::from_str(&format!("Bearer {}", cfg.api_key.trim()))
            .context("invalid Qwen Authorization header")?,
    );

    let (ws_stream, _response) = tokio_tungstenite::connect_async(request)
        .await
        .context("connecting to Qwen-Omni-Realtime WebSocket")?;
    let (mut ws_sink, mut ws_source) = ws_stream.split();

    let init_frame = build_session_update(&cfg, &params);
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<ProviderCommand>(128);
    let (event_tx, event_rx) = mpsc::channel::<ProviderEvent>(256);
    let (pong_tx, mut pong_rx) = mpsc::channel::<tokio_tungstenite::tungstenite::Bytes>(8);
    let (created_tx, mut created_rx) = watch::channel(false);
    let (updated_tx, mut updated_rx) = watch::channel(false);
    let (cancel_tx, mut cancel_rx_writer) = watch::channel(false);
    let mut cancel_rx_reader = cancel_tx.subscribe();
    let (done_tx, done_rx) = watch::channel(false);

    let greeting = params.greeting.clone();
    let event_tx_writer = event_tx.clone();

    // Writer + 20 ms audio pacer task
    let writer_handle = tokio::spawn(async move {
        let mut pcm_queue: VecDeque<u8> = VecDeque::with_capacity(FRAME_BYTES * 8);
        let mut muted = false;
        let mut tick = tokio::time::interval(Duration::from_millis(20));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        // Wait for `session.created` while honoring cancellation.
        let handshake = tokio::time::timeout(Duration::from_secs(15), async {
            tokio::select! {
                res = wait_flag(&mut created_rx) => res.then_some(true).ok_or(()),
                _ = wait_flag(&mut cancel_rx_writer) => Ok(false),
            }
        })
        .await;
        match handshake {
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
                eprintln!("[voice:qwen] timed out waiting for session.created");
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

        // Send session.update once the server session exists.
        if let Err(err) = ws_sink
            .send(WsMessage::Text(init_frame.to_string().into()))
            .await
        {
            let _ = event_tx_writer
                .send(ProviderEvent::Error(format!("Qwen send failed: {err}")))
                .await;
            let _ = event_tx_writer.send(ProviderEvent::Closed).await;
            return;
        }

        // Wait for `session.updated` before any audio or greeting.
        let updated = tokio::time::timeout(Duration::from_secs(15), async {
            tokio::select! {
                res = wait_flag(&mut updated_rx) => res.then_some(true).ok_or(()),
                _ = wait_flag(&mut cancel_rx_writer) => Ok(false),
            }
        })
        .await;
        match updated {
            Ok(Ok(true)) => {}
            Ok(Ok(false)) => {
                let _ = ws_sink.close().await;
                return;
            }
            Ok(Err(_)) => return,
            Err(_) => {
                eprintln!("[voice:qwen] timed out waiting for session.updated");
                let _ = event_tx_writer
                    .send(ProviderEvent::Error(
                        "Voice provider handshake timed out waiting for session.updated.".into(),
                    ))
                    .await;
                let _ = event_tx_writer.send(ProviderEvent::Closed).await;
                let _ = ws_sink.close().await;
                return;
            }
        }

        if let Some(hello) = greeting.filter(|s| !s.trim().is_empty()) {
            if let Err(err) = speak_text(&mut ws_sink, &hello).await {
                let _ = event_tx_writer
                    .send(ProviderEvent::Error(format!("Qwen greeting failed: {err}")))
                    .await;
                let _ = event_tx_writer.send(ProviderEvent::Closed).await;
                return;
            }
        }

        let silence_b64 = BASE64.encode([0u8; FRAME_BYTES]);

        loop {
            tokio::select! {
                _ = wait_flag(&mut cancel_rx_writer) => {
                    let _ = tokio::time::timeout(Duration::from_secs(1), ws_sink.close()).await;
                    return;
                }
                cmd = cmd_rx.recv() => {
                    let Some(cmd) = cmd else {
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
                                    "type": "input_audio_buffer.clear",
                                    "event_id": next_event_id(),
                                });
                                if ws_sink.send(WsMessage::Text(frame.to_string().into())).await.is_err() {
                                    return;
                                }
                            }
                        }
                        ProviderCommand::Unmute => {
                            muted = false;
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
                            if speak_text(&mut ws_sink, &text).await.is_err() {
                                return;
                            }
                        }
                        ProviderCommand::InjectContext(text) => {
                            if create_user_text_item(&mut ws_sink, &text).await.is_err() {
                                return;
                            }
                        }
                        ProviderCommand::SendToolResults(results) => {
                            if results.is_empty() {
                                continue;
                            }
                            for r in results {
                                let frame = json!({
                                    "type": "conversation.item.create",
                                    "event_id": next_event_id(),
                                    "item": {
                                        "type": "function_call_output",
                                        "call_id": r.call_id,
                                        "output": r.output,
                                    },
                                });
                                if ws_sink.send(WsMessage::Text(frame.to_string().into())).await.is_err() {
                                    return;
                                }
                            }
                            let frame = json!({
                                "type": "response.create",
                                "event_id": next_event_id(),
                            });
                            if ws_sink.send(WsMessage::Text(frame.to_string().into())).await.is_err() {
                                return;
                            }
                        }
                        ProviderCommand::Close => {
                            let _ = ws_sink.close().await;
                            return;
                        }
                    }
                }
                Some(payload) = pong_rx.recv() => {
                    if ws_sink.send(WsMessage::Pong(payload)).await.is_err() {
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
                        "event_id": next_event_id(),
                        "audio": b64,
                    });
                    if ws_sink.send(WsMessage::Text(frame.to_string().into())).await.is_err() {
                        return;
                    }
                }
            }
        }
    });

    // Reader task
    let reader_handle = tokio::spawn(async move {
        let mut speaking = false;
        let mut session_id: Option<String> = None;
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
                    eprintln!("[voice:qwen] server closed WebSocket: {frame:?}");
                    let _ = event_tx.send(ProviderEvent::Closed).await;
                    break;
                }
                Err(err) => {
                    eprintln!("[voice:qwen] WebSocket read error: {err}");
                    let _ = event_tx
                        .send(ProviderEvent::Error(format!("Qwen WebSocket error: {err}")))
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
                    session_id = val
                        .pointer("/session/id")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let _ = created_tx.send(true);
                }
                "session.updated" => {
                    let _ = updated_tx.send(true);
                    if event_tx
                        .send(ProviderEvent::Ready {
                            session_id: session_id.clone(),
                        })
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                "input_audio_buffer.speech_started" => {
                    // Server-side barge-in: cancel playback only if we are speaking.
                    if speaking {
                        speaking = false;
                        if event_tx
                            .send(ProviderEvent::SpeakingCanceled)
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                }
                "response.created" => {
                    speaking = true;
                    if event_tx.send(ProviderEvent::SpeakingStarted).await.is_err() {
                        break;
                    }
                }
                "response.done" => {
                    speaking = false;
                    if event_tx.send(ProviderEvent::SpeakingDone).await.is_err() {
                        break;
                    }
                }
                "conversation.item.input_audio_transcription.delta" => {
                    let t = extract_text(&val);
                    if !t.is_empty()
                        && event_tx
                            .send(ProviderEvent::UserTranscript {
                                text: t,
                                is_final: false,
                                utterance_id: extract_utterance_id(&val),
                            })
                            .await
                            .is_err()
                    {
                        break;
                    }
                }
                "conversation.item.input_audio_transcription.completed" => {
                    let t = extract_text(&val);
                    if !t.is_empty()
                        && event_tx
                            .send(ProviderEvent::UserTranscript {
                                text: t,
                                is_final: true,
                                utterance_id: extract_utterance_id(&val),
                            })
                            .await
                            .is_err()
                    {
                        break;
                    }
                }
                "response.audio_transcript.delta" | "response.text.delta" => {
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
                "response.audio_transcript.done" | "response.text.done" => {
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
                "response.audio.delta" => {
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
                "response.function_call_arguments.done" => {
                    let calls = extract_tool_calls(&val);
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
                    eprintln!("[voice:qwen] provider error event: {val}");
                    let msg = val
                        .pointer("/error/message")
                        .and_then(Value::as_str)
                        .or_else(|| val.get("message").and_then(Value::as_str))
                        .unwrap_or("Qwen realtime session error")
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

/// Queue a user text item and ask the model to respond to it.
async fn speak_text(
    ws_sink: &mut futures_util::stream::SplitSink<
        tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        WsMessage,
    >,
    text: &str,
) -> Result<()> {
    create_user_text_item(ws_sink, text).await?;
    let frame = json!({
        "type": "response.create",
        "event_id": next_event_id(),
    });
    ws_sink
        .send(WsMessage::Text(frame.to_string().into()))
        .await
        .context("sending Qwen response.create")?;
    Ok(())
}

async fn create_user_text_item(
    ws_sink: &mut futures_util::stream::SplitSink<
        tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        WsMessage,
    >,
    text: &str,
) -> Result<()> {
    let frame = json!({
        "type": "conversation.item.create",
        "event_id": next_event_id(),
        "item": {
            "type": "message",
            "role": "user",
            "content": [{ "type": "input_text", "text": text }],
        },
    });
    ws_sink
        .send(WsMessage::Text(frame.to_string().into()))
        .await
        .context("sending Qwen conversation.item.create")?;
    Ok(())
}

pub fn build_session_update(cfg: &QwenVoiceConfig, params: &VoiceSessionParams) -> Value {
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

    let threshold = cfg
        .vad_threshold
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|v| (0.0..=1.0).contains(v))
        .unwrap_or(0.5);

    let mut session = json!({
        "modalities": ["text", "audio"],
        "voice": cfg.voice,
        "instructions": params.instructions,
        "audio": {
            "input": {
                "format": {
                    "type": "pcm",
                    "sample_rate": INPUT_SAMPLE_RATE,
                }
            },
            "output": {
                "voice": cfg.voice,
                "format": {
                    "type": "pcm",
                    "sample_rate": OUTPUT_SAMPLE_RATE,
                }
            }
        },
        "input_audio_transcription": {
            "model": cfg.transcription_model,
        },
        "turn_detection": {
            "type": cfg.vad_type,
            "threshold": threshold,
            "silence_duration_ms": cfg.silence_duration_ms,
        },
    });

    if !tools.is_empty() {
        session["tools"] = json!(tools);
    }

    json!({
        "type": "session.update",
        "event_id": next_event_id(),
        "session": session,
    })
}

async fn wait_flag(rx: &mut tokio::sync::watch::Receiver<bool>) -> bool {
    rx.wait_for(|v| *v).await.is_ok()
}

fn next_event_id() -> String {
    format!("event_{}", uuid::Uuid::new_v4().simple())
}

fn extract_text(val: &Value) -> String {
    for ptr in [
        "/delta",
        "/text",
        "/transcript",
        "/item/content/0/text",
        "/item/content/0/transcript",
    ] {
        if let Some(s) = val.pointer(ptr).and_then(Value::as_str) {
            return s.to_string();
        }
    }
    String::new()
}

fn extract_utterance_id(val: &Value) -> Option<String> {
    for ptr in ["/item_id", "/utterance_id", "/item/id"] {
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
    for ptr in ["/delta", "/audio"] {
        if let Some(b64) = val.pointer(ptr).and_then(Value::as_str) {
            if let Ok(bytes) = BASE64.decode(b64.as_bytes()) {
                return Some(bytes);
            }
        }
    }
    None
}

/// Parse a `response.function_call_arguments.done` event (single call), or a
/// batched `items`/`calls` array if the service ever groups them.
fn extract_tool_calls(val: &Value) -> Vec<ProviderToolCall> {
    let raw_items: Vec<&Value> = if let Some(arr) = val.get("items").and_then(Value::as_array) {
        arr.iter().collect()
    } else if let Some(arr) = val.get("calls").and_then(Value::as_array) {
        arr.iter().collect()
    } else {
        vec![val]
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
        let arguments = item
            .get("arguments")
            .or_else(|| item.pointer("/function/arguments"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if name.is_empty() {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hub::voice::tools::ToolDef;

    #[test]
    fn ws_url_appends_model_query() {
        assert_eq!(
            build_ws_url(
                "wss://dashscope.aliyuncs.com/api-ws/v1/realtime",
                "qwen3.5-omni-plus-realtime"
            ),
            "wss://dashscope.aliyuncs.com/api-ws/v1/realtime?model=qwen3.5-omni-plus-realtime"
        );
        assert_eq!(
            build_ws_url("wss://x.example/rt?region=cn", "m"),
            "wss://x.example/rt?region=cn&model=m"
        );
    }

    #[test]
    fn session_update_carries_voice_format_and_tools() {
        let cfg = QwenVoiceConfig::with_api_key("k".into());
        let params = VoiceSessionParams {
            instructions: "teach".into(),
            tools: vec![ToolDef {
                name: "read_project_file".into(),
                description: "read a file".into(),
                parameters: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
            }],
            hotwords: vec![],
            greeting: None,
        };
        let frame = build_session_update(&cfg, &params);
        assert_eq!(frame["type"], "session.update");
        assert_eq!(frame["session"]["voice"], "Jennifer");
        assert_eq!(
            frame["session"]["audio"]["input"]["format"]["sample_rate"],
            16000
        );
        assert_eq!(
            frame["session"]["audio"]["output"]["format"]["sample_rate"],
            24000
        );
        assert_eq!(frame["session"]["audio"]["output"]["voice"], "Jennifer");
        assert_eq!(frame["session"]["turn_detection"]["type"], "semantic_vad");
        assert_eq!(frame["session"]["tools"][0]["name"], "read_project_file");
        assert!(frame["session"].get("tool_choice").is_none());
    }

    #[test]
    fn parses_function_call_arguments_done_event() {
        let val = json!({
            "type": "response.function_call_arguments.done",
            "response_id": "resp_1",
            "item_id": "item_1",
            "output_index": 0,
            "name": "read_project_file",
            "call_id": "call_abc",
            "arguments": "{\"path\": \"week1/1.learning-sheet.typ\"}"
        });
        let calls = extract_tool_calls(&val);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].call_id, "call_abc");
        assert_eq!(calls[0].name, "read_project_file");
        assert_eq!(
            calls[0].arguments,
            "{\"path\": \"week1/1.learning-sheet.typ\"}"
        );
    }
}
