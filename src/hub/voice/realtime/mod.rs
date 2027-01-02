//! Shared transport for the JSON realtime providers. Keep the socket, audio
//! queue and response state in one task so a failed write cannot orphan a reader.
mod events;

use std::collections::VecDeque;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::{mpsc, watch};
use tokio::time::{timeout, MissedTickBehavior};
use tokio_tungstenite::tungstenite::{handshake::client::Request, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use super::provider::{ProviderCommand, ProviderEvent, ProviderHandle, ProviderShutdown};
use super::{doubao, qwen};
use events::Responses;

type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;
pub(super) const INPUT_SAMPLE_RATE: u32 = 16_000;
pub(super) const OUTPUT_SAMPLE_RATE: u32 = 24_000;
const FRAME_BYTES: usize = INPUT_SAMPLE_RATE as usize * 2 / 50;
const MAX_UPLINK_QUEUE_BYTES: usize = FRAME_BYTES * 100;
const IO_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Protocol {
    Doubao,
    Qwen,
}

pub(super) fn event(kind: &str) -> Value {
    json!({"type": kind, "event_id": format!("event_{}", uuid::Uuid::new_v4().simple())})
}

impl Protocol {
    fn frames(self, cmd: ProviderCommand) -> Vec<Value> {
        match self {
            Self::Doubao => doubao::command_frames(cmd),
            Self::Qwen => qwen::command_frames(cmd),
        }
    }

    async fn handshake(self, socket: &mut Socket, init: &Value) -> Result<Option<String>> {
        match self {
            Self::Doubao => {
                send(socket, init).await?;
                wait_for(socket, "session.created").await
            }
            Self::Qwen => {
                let id = wait_for(socket, "session.created").await?;
                send(socket, init).await?;
                let updated = wait_for(socket, "session.updated").await?;
                Ok(id.or(updated))
            }
        }
    }
}

pub(super) async fn connect(
    protocol: Protocol,
    request: Request,
    init: Value,
    greeting: Option<String>,
) -> Result<ProviderHandle> {
    // Both rustls backends may be enabled transitively. Respect an embedding
    // application's existing default and use the hub's configured ring otherwise.
    #[allow(deprecated)]
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
    // Complete negotiation inside the cancellable factory future. The caller's
    // connect deadline covers the entire exchange, including both Qwen phases.
    let (mut socket, _) = tokio_tungstenite::connect_async(request)
        .await
        .map_err(|_| anyhow!("Voice provider WebSocket connection failed."))?;
    let session_id = timeout(
        Duration::from_secs(15),
        protocol.handshake(&mut socket, &init),
    )
    .await
    .context("Voice provider handshake timed out.")??;

    let greeting = greeting.filter(|s| !s.trim().is_empty());
    let mut responses = Responses::new(protocol, greeting.is_some());
    if let Some(line) = greeting {
        for frame in protocol.frames(ProviderCommand::SayText(line)) {
            send(&mut socket, &frame).await?;
        }
    }

    let (cmd_tx, mut cmd_rx) = mpsc::channel(128);
    let (event_tx, event_rx) = mpsc::channel(256);
    let (cancel_tx, mut cancel_rx) = watch::channel(false);
    let (done_tx, done_rx) = watch::channel(false);
    event_tx.send(ProviderEvent::Ready { session_id }).await?;
    tokio::spawn(async move {
        tokio::select! {
            biased;
            _ = cancel_rx.changed() => {}
            _ = event_tx.closed() => {}
            result = pump(&mut socket, protocol, &mut responses, &mut cmd_rx, &event_tx) => {
                if let Err(e) = result {
                    let _ = event_tx.try_send(ProviderEvent::Error(e.to_string()));
                }
                // If the downstream is full, dropping the sender also signals EOF.
                let _ = event_tx.try_send(ProviderEvent::Closed);
            }
        }
        let _ = timeout(Duration::from_secs(1), async {
            for frame in protocol.frames(ProviderCommand::Close) {
                let _ = send(&mut socket, &frame).await;
            }
            let _ = socket.close(None).await;
        })
        .await;
        let _ = done_tx.send(true);
    });
    Ok(ProviderHandle {
        cmd_tx,
        event_rx,
        shutdown: Some(ProviderShutdown::new(cancel_tx, done_rx)),
    })
}

async fn send(socket: &mut Socket, frame: &Value) -> Result<()> {
    timeout(
        IO_TIMEOUT,
        socket.send(Message::Text(frame.to_string().into())),
    )
    .await
    .context("Voice provider write timed out.")?
    .map_err(|_| anyhow!("Voice provider write failed."))
}

/// Tungstenite queues pong automatically and flushes it on the next read/write,
/// including while negotiating. Never relay raw server errors or close reasons.
async fn read(socket: &mut Socket) -> Result<Option<Value>> {
    loop {
        let value = match socket.next().await {
            Some(Ok(Message::Text(t))) => serde_json::from_str::<Value>(&t),
            Some(Ok(Message::Binary(b))) => serde_json::from_slice(&b),
            Some(Ok(Message::Close(_))) | None => return Ok(None),
            Some(Ok(_)) => continue,
            Some(Err(_)) => bail!("Voice provider connection lost."),
        }
        .map_err(|_| anyhow!("Invalid voice provider message."))?;
        match value["type"].as_str() {
            Some("error") => bail!("Voice provider rejected the request. Check the model, credentials and session settings."),
            Some("session.closed") => return Ok(None),
            _ => return Ok(Some(value)),
        }
    }
}

async fn wait_for(socket: &mut Socket, expected: &str) -> Result<Option<String>> {
    while let Some(value) = read(socket).await? {
        if value["type"] == expected {
            return Ok(value
                .pointer("/session/id")
                .and_then(Value::as_str)
                .map(str::to_owned));
        }
    }
    bail!("Voice provider disconnected before {expected}.")
}

#[derive(Default)]
struct Uplink {
    pcm: VecDeque<u8>,
    muted: bool,
}

impl Uplink {
    fn push(&mut self, bytes: &[u8]) {
        if self.muted {
            return;
        }
        // The session aligns s16le chunks. Keep only the newest two seconds
        // even when one input alone exceeds the entire queue.
        let bytes = &bytes[..bytes.len() & !1];
        let bytes = &bytes[bytes.len().saturating_sub(MAX_UPLINK_QUEUE_BYTES)..];
        self.pcm
            .drain(..(self.pcm.len() + bytes.len()).saturating_sub(MAX_UPLINK_QUEUE_BYTES));
        self.pcm.extend(bytes);
    }

    fn frame(&mut self) -> [u8; FRAME_BYTES] {
        let mut frame = [0; FRAME_BYTES];
        for (slot, byte) in frame
            .iter_mut()
            .zip(self.pcm.drain(..self.pcm.len().min(FRAME_BYTES)))
        {
            *slot = byte;
        }
        frame
    }
}

async fn pump(
    socket: &mut Socket,
    protocol: Protocol,
    responses: &mut Responses,
    commands: &mut mpsc::Receiver<ProviderCommand>,
    events: &mpsc::Sender<ProviderEvent>,
) -> Result<()> {
    let mut audio = Uplink::default();
    let mut tick = tokio::time::interval(Duration::from_millis(20));
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let silence = BASE64.encode([0; FRAME_BYTES]);
    loop {
        tokio::select! {
            message = read(socket) => {
                let Some(value) = message? else { return Ok(()) };
                for ev in responses.receive(&value)? {
                    timeout(IO_TIMEOUT, events.send(ev)).await.context("Voice event queue stalled.")??;
                }
            }
            cmd = commands.recv() => {
                let Some(cmd) = cmd else { return Ok(()) };
                match &cmd {
                    ProviderCommand::Close => return Ok(()),
                    ProviderCommand::SendAudioPcm16k(bytes) => {
                        audio.push(bytes);
                        continue;
                    }
                    ProviderCommand::Mute | ProviderCommand::Unmute => {
                        let muted = matches!(cmd, ProviderCommand::Mute);
                        if audio.muted == muted { continue; }
                        audio.muted = muted;
                        audio.pcm.clear();
                    }
                    ProviderCommand::CancelResponse => {
                        if !responses.cancel() { continue; }
                        timeout(IO_TIMEOUT, events.send(ProviderEvent::SpeakingCanceled))
                            .await.context("Voice event queue stalled.")??;
                    }
                    _ => {}
                }
                for frame in protocol.frames(cmd) {
                    send(socket, &frame).await?;
                }
            }
            _ = tick.tick(), if !audio.muted => {
                let encoded = if audio.pcm.is_empty() { silence.clone() } else { BASE64.encode(audio.frame()) };
                let mut frame = event("input_audio_buffer.append");
                frame["audio"] = Value::String(encoded);
                send(socket, &frame).await?;
            }
        }
    }
}

#[cfg(test)]
mod tests;
