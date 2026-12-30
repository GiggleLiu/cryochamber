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

use anyhow::{Context, Result};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, http::HeaderValue};

use super::config::DoubaoVoiceConfig;
use super::provider::{
    BoxFuture, ProviderCommand, ProviderHandle, VoiceProviderFactory, VoiceSessionParams,
};
use super::realtime::{self, event, Protocol, INPUT_SAMPLE_RATE, OUTPUT_SAMPLE_RATE};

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

async fn connect_doubao(
    cfg: DoubaoVoiceConfig,
    params: VoiceSessionParams,
) -> Result<ProviderHandle> {
    let mut request = cfg
        .ws_url
        .as_str()
        .into_client_request()
        .context("invalid Doubao WS URL")?;
    request.headers_mut().insert(
        "X-Api-Key",
        HeaderValue::from_str(cfg.api_key.trim()).context("invalid Doubao X-Api-Key header")?,
    );
    request.headers_mut().insert(
        "X-Api-Connect-Id",
        HeaderValue::from_str(&uuid::Uuid::new_v4().to_string())
            .context("invalid connect-id header")?,
    );

    let init = build_session_create(&cfg, &params);
    realtime::connect(Protocol::Doubao, request, init, params.greeting).await
}

pub(super) fn command_frames(cmd: ProviderCommand) -> Vec<Value> {
    let frame = match cmd {
        ProviderCommand::Mute => event("input_audio_mute.commit"),
        ProviderCommand::Unmute => event("input_audio_unmute.commit"),
        ProviderCommand::CancelResponse => event("response.cancel"),
        ProviderCommand::SayText(text) => {
            let mut frame = event("speech_text_buffer.commit");
            frame["text"] = Value::String(text);
            frame
        }
        ProviderCommand::InjectContext(text) => {
            let mut frame = event("conversation.item.create");
            frame["items"] =
                json!([{"role":"user","content":[{"type":"input_text","text": text}]}]);
            frame
        }
        ProviderCommand::SendToolResults(results) if !results.is_empty() => {
            let mut frame = event("conversation.item.create");
            frame["items"] = Value::Array(
                results
                    .into_iter()
                    .map(|r| {
                        json!({
                            "call_id": r.call_id, "role": "tool",
                            "content": [{"type": "input_text", "text": r.output}]
                        })
                    })
                    .collect(),
            );
            frame
        }
        _ => return Vec::new(),
    };
    vec![frame]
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

    let mut root = event("session.create");
    root["session"] = json!({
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
    });

    if !extension.is_empty() {
        root["extension"] = Value::Object(extension);
    }
    root
}
