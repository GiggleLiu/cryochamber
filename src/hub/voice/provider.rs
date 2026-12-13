//! Provider-agnostic realtime voice interface.
//!
//! The Cryohub voice bridge and mobile client only talk to this normalized
//! command/event surface, so new backends (Gemini Live, OpenAI Realtime, etc.)
//! can be added without changing the session orchestrator or frontend.

use std::future::Future;
use std::pin::Pin;

use anyhow::Result;
use tokio::sync::mpsc;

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

pub struct ProviderHandle {
    pub cmd_tx: mpsc::Sender<ProviderCommand>,
    pub event_rx: mpsc::Receiver<ProviderEvent>,
}

pub trait VoiceProviderFactory: Send + Sync {
    fn name(&self) -> &'static str;
    fn connect(&self, params: VoiceSessionParams) -> BoxFuture<'_, Result<ProviderHandle>>;
}
