//! Live probe for the Qwen-Omni-Realtime wire protocol.
//! Run with:
//!   DASHSCOPE_API_KEY=sk-... cargo run --release --example qwen_probe -- [model] [voice]
//! Prints the session handshake and a single greeting response.

use anyhow::{anyhow, Result};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message as WsMessage;

#[tokio::main]
async fn main() -> Result<()> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let model = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "qwen3.5-omni-plus-realtime".into());
    let voice = std::env::args().nth(2).unwrap_or_else(|| "Jennifer".into());
    let key =
        std::env::var("DASHSCOPE_API_KEY").map_err(|_| anyhow!("DASHSCOPE_API_KEY not set"))?;

    let url = format!("wss://dashscope.aliyuncs.com/api-ws/v1/realtime?model={model}");
    let mut request = url.as_str().into_client_request()?;
    request.headers_mut().insert(
        "Authorization",
        HeaderValue::from_str(&format!("Bearer {}", key.trim()))?,
    );

    let (ws, _) = tokio_tungstenite::connect_async(request).await?;
    let (mut sink, mut source) = ws.split();

    let mut session_id = None;
    let mut audio_bytes = 0usize;
    loop {
        let msg = tokio::time::timeout(std::time::Duration::from_secs(15), source.next())
            .await?
            .ok_or_else(|| anyhow!("websocket closed"))?;
        let text = match msg? {
            WsMessage::Text(t) => t.to_string(),
            other => other.to_string(),
        };
        let val: Value = serde_json::from_str(&text)?;
        println!(
            "<- {}",
            val.get("type").and_then(Value::as_str).unwrap_or("?")
        );
        match val.get("type").and_then(Value::as_str) {
            Some("session.created") => {
                session_id = val
                    .pointer("/session/id")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let update = json!({
                    "type": "session.update",
                    "event_id": "event_probe_1",
                    "session": {
                        "modalities": ["text", "audio"],
                        "voice": voice,
                        "instructions": "You are a friendly quantum computing tutor. Keep replies to one short sentence.",
                        "audio": {
                            "input": {"format": {"type": "pcm", "sample_rate": 16000}},
                            "output": {"voice": voice, "format": {"type": "pcm", "sample_rate": 24000}},
                        },
                        "input_audio_transcription": {"model": "qwen3-asr-flash-realtime"},
                        "turn_detection": {
                            "type": "semantic_vad",
                            "threshold": 0.5,
                            "silence_duration_ms": 800,
                        },
                    },
                });
                sink.send(WsMessage::Text(update.to_string().into()))
                    .await?;
            }
            Some("session.updated") => {
                println!("session_id={session_id:?}");
                let item = json!({
                    "type": "conversation.item.create",
                    "event_id": "event_probe_2",
                    "item": {
                        "type": "message",
                        "role": "user",
                        "content": [{"type": "input_text", "text": "Greet the class in one short sentence."}],
                    },
                });
                sink.send(WsMessage::Text(item.to_string().into())).await?;
                let create = json!({"type": "response.create", "event_id": "event_probe_3"});
                sink.send(WsMessage::Text(create.to_string().into()))
                    .await?;
            }
            Some("response.audio.delta") => {
                if let Some(d) = val.get("delta").and_then(Value::as_str) {
                    audio_bytes += d.len() * 3 / 4; // approx decoded bytes
                }
            }
            Some("response.audio_transcript.delta") | Some("response.text.delta") => {
                if let Some(d) = val.get("delta").and_then(Value::as_str) {
                    print!("{d}");
                }
            }
            Some("response.done") => {
                println!("\n[probe] response.done — audio_bytes≈{audio_bytes}, closing");
                break;
            }
            Some("error") => {
                eprintln!("[probe] ERROR event: {val}");
                break;
            }
            _ => {}
        }
    }
    // Count audio bytes and transcripts if we broke out above.
    let _ = sink.close().await;
    Ok(())
}
