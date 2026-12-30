//! Set DASHSCOPE_API_KEY and run `cargo run --example qwen_probe -- [model] [voice]`.
//! Exercise the production adapter, including tool negotiation and the opening.

use std::time::Duration;

use anyhow::{bail, Context, Result};
use cryochamber::hub::voice::{
    config::QwenVoiceConfig,
    provider::{ProviderEvent, VoiceProviderFactory, VoiceSessionParams},
    qwen::QwenRealtimeFactory,
    tools::tool_definitions,
};

#[tokio::main]
async fn main() -> Result<()> {
    let key = std::env::var("DASHSCOPE_API_KEY").context("DASHSCOPE_API_KEY not set")?;
    let mut cfg = QwenVoiceConfig::with_api_key(key);
    let mut args = std::env::args().skip(1);
    if let Some(model) = args.next() {
        cfg.model = model;
    }
    if let Some(voice) = args.next() {
        cfg.voice = voice;
    }
    let factory = QwenRealtimeFactory::new(cfg);
    let params = VoiceSessionParams {
        instructions: "You are a friendly tutor.".into(),
        tools: tool_definitions(true, true),
        hotwords: vec![],
        greeting: Some("Welcome to our class!".into()),
    };
    let mut handle =
        tokio::time::timeout(Duration::from_secs(20), factory.connect(params)).await??;
    let result = tokio::time::timeout(Duration::from_secs(30), async {
        let mut bytes = 0;
        while let Some(event) = handle.event_rx.recv().await {
            match event {
                ProviderEvent::Ready { .. } => println!("Qwen session ready"),
                ProviderEvent::AudioOutPcm24k(pcm) => bytes += pcm.len(),
                ProviderEvent::AgentTranscript {
                    text,
                    is_final: true,
                } => println!("{text}"),
                ProviderEvent::SpeakingDone if bytes > 0 => return Ok(bytes),
                ProviderEvent::Error(message) => bail!("{message}"),
                ProviderEvent::Closed
                | ProviderEvent::SpeakingCanceled
                | ProviderEvent::SpeakingDone => break,
                _ => {}
            }
        }
        bail!("Probe ended without a complete audio response")
    })
    .await;
    if let Some(shutdown) = handle.shutdown {
        shutdown.shutdown_and_wait(Duration::from_secs(2)).await;
    }
    println!("Received {} PCM bytes", result??);
    Ok(())
}
