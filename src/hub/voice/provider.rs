//! Provider-agnostic realtime voice interface.
//!
//! The Cryohub voice bridge and mobile client only talk to this normalized
//! command/event surface, so new backends (Gemini Live, OpenAI Realtime, etc.)
//! can be added without changing the session orchestrator or frontend.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use anyhow::Result;
use tokio::sync::{mpsc, watch};

use crate::hub::voice::tools::ToolDef;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone)]
pub struct VoiceSessionParams {
    pub instructions: String,
    pub tools: Vec<ToolDef>,
    pub hotwords: Vec<String>,
    pub greeting: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderToolCall {
    pub call_id: String,
    pub name: String,
    pub arguments: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderToolResult {
    pub call_id: String,
    pub output: String,
}

#[derive(Debug, Clone)]
pub enum ProviderCommand {
    /// Raw 16 kHz mono signed 16-bit little-endian PCM bytes from caller mic.
    SendAudioPcm16k(Vec<u8>),
    Mute,
    Unmute,
    CancelResponse,
    /// Speak a fixed prompt/greeting aloud.
    SayText(String),
    /// Inject side-channel context (pasted URL/note, or live chamber-agent reply).
    InjectContext(String),
    /// Return all results for a parallel tool-call batch in one turn.
    SendToolResults(Vec<ProviderToolResult>),
    Close,
}

#[derive(Debug, Clone)]
pub enum ProviderEvent {
    Ready {
        session_id: Option<String>,
    },
    SpeakingStarted,
    /// Server-side barge-in: client must flush local audio playback immediately.
    SpeakingCanceled,
    SpeakingDone,
    UserTranscript {
        text: String,
        is_final: bool,
        /// Optional provider-assigned utterance/item identifier linking partial
        /// ASR deltas to their matching final transcription event.
        utterance_id: Option<String>,
    },
    AgentTranscript {
        text: String,
        is_final: bool,
    },
    /// Raw 24 kHz mono signed 16-bit little-endian PCM bytes for caller playback.
    AudioOutPcm24k(Vec<u8>),
    ToolCalls(Vec<ProviderToolCall>),
    Error(String),
    Closed,
}

/// Coordinated teardown handle for a live provider transport. Calling
/// [`Self::shutdown_and_wait`] cancels both transport tasks (even mid-handshake)
/// and waits up to `timeout` for them to exit before the session permit drops.
pub struct ProviderShutdown {
    cancel_tx: watch::Sender<bool>,
    done_rx: watch::Receiver<bool>,
}

impl ProviderShutdown {
    pub fn new(cancel_tx: watch::Sender<bool>, done_rx: watch::Receiver<bool>) -> Self {
        Self { cancel_tx, done_rx }
    }

    pub async fn shutdown_and_wait(mut self, timeout: Duration) {
        let _ = self.cancel_tx.send(true);
        let _ = tokio::time::timeout(timeout, self.done_rx.wait_for(|done| *done)).await;
    }
}

pub struct ProviderHandle {
    pub cmd_tx: mpsc::Sender<ProviderCommand>,
    pub event_rx: mpsc::Receiver<ProviderEvent>,
    pub shutdown: Option<ProviderShutdown>,
}

pub trait VoiceProviderFactory: Send + Sync {
    fn name(&self) -> &'static str;
    fn connect(&self, params: VoiceSessionParams) -> BoxFuture<'_, Result<ProviderHandle>>;
}
