//! Native WebSocket transport for Voice Room calls through Rust/rustls.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use tauri::ipc::Channel;
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::{connect_async_tls_with_config, Connector};

use crate::probe::CapturingVerifier;

use super::transport_message;

/// Frames forwarded from a native WebSocket to the console over a Tauri IPC
/// channel. Untagged so each event is identified by its field name, matching
/// [`super::SseEvent`].
#[derive(Clone, serde::Serialize)]
#[serde(untagged)]
pub enum WsEvent {
    Open { open: bool },
    Text { text: String },
    Bin { bin_b64: String },
    Error { error: String },
    Closed { closed: bool },
}

/// Bounded outgoing PCM audio frame queue. On a stalled mobile link, new
/// frames are dropped via `try_send` instead of accumulating unbounded memory
/// or delaying control and close messages.
const MAX_WS_AUDIO_BACKLOG: usize = 32;
/// Bounded text control frame queue (`mute`, `unmute`, `note`, `ping`, `hangup`).
const MAX_WS_CTRL_BACKLOG: usize = 32;
/// Hard deadline for completing the WebSocket TLS + HTTP upgrade handshake.
const WS_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

struct WsSessionHandle {
    generation: u64,
    audio_tx: Option<mpsc::Sender<Vec<u8>>>,
    ctrl_tx: Option<mpsc::Sender<String>>,
    close_tx: watch::Sender<bool>,
}

/// Active native voice WebSocket sessions keyed by the console's session id.
#[derive(Default)]
pub struct PinnedWsSessions {
    sessions: Arc<Mutex<HashMap<String, WsSessionHandle>>>,
    next_gen: AtomicU64,
}

async fn wait_closed(rx: &mut watch::Receiver<bool>) {
    loop {
        if *rx.borrow_and_update() {
            return;
        }
        if rx.changed().await.is_err() {
            return;
        }
    }
}

const WSS_REQUIRED_FOR_PIN: &str =
    "A pinned hub voice connection must use wss://; this address is not.";
const WSS_REQUIRED: &str = "Voice connections must use wss:// unless plain HTTP was allowed.";

/// Enforce scheme and TLS rules before any WebSocket handshake leaves the shell:
/// * A pinned certificate fingerprint ALWAYS requires `wss://`.
/// * Plain `ws://` is allowed only when the user explicitly confirmed a
///   plain-HTTP hub (`allow_insecure == true`) and no pin is set.
pub fn validate_ws_url(
    url: &str,
    sha256: Option<&str>,
    allow_insecure: bool,
) -> Result<(), String> {
    let parsed = reqwest::Url::parse(url).map_err(|_| format!("{url} is not a URL."))?;
    match parsed.scheme() {
        "wss" => Ok(()),
        "ws" => {
            if sha256.is_some() {
                Err(WSS_REQUIRED_FOR_PIN.to_string())
            } else if allow_insecure {
                Ok(())
            } else {
                Err(WSS_REQUIRED.to_string())
            }
        }
        _ => Err(if sha256.is_some() {
            WSS_REQUIRED_FOR_PIN.to_string()
        } else {
            WSS_REQUIRED.to_string()
        }),
    }
}

#[allow(deprecated)]
fn ws_connector(sha256: Option<&str>) -> Result<Option<Connector>, String> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let Some(pin) = sha256 else {
        return Ok(None);
    };
    let verifier = Arc::new(CapturingVerifier::new(Some(pin.to_string())));
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|_| "Could not set up a TLS client.".to_string())?
    .dangerous()
    .with_custom_certificate_verifier(verifier)
    .with_no_client_auth();
    Ok(Some(Connector::Rustls(Arc::new(config))))
}

/// Open a native WebSocket for a voice room call and stream events back to the
/// console. Because the WebView CSP withholds hub origins from `connect-src`,
/// every native voice call rides this bridge — verifying pinned fingerprints
/// for self-signed hubs and OS roots for CA-signed hubs.
#[tauri::command]
pub async fn pinned_ws_connect(
    state: tauri::State<'_, PinnedWsSessions>,
    id: String,
    url: String,
    sha256: Option<String>,
    allow_insecure: Option<bool>,
    on_event: Channel<WsEvent>,
) -> Result<(), String> {
    let pin = sha256.as_deref().filter(|s| !s.is_empty());
    validate_ws_url(&url, pin, allow_insecure.unwrap_or(false))?;
    let connector = ws_connector(pin)?;

    // Register a pre-connect cancellation handle BEFORE starting the handshake
    // so `pinned_ws_close` can abort a hung connect immediately.
    let (close_tx, mut close_rx) = watch::channel(false);
    let generation = state.next_gen.fetch_add(1, Ordering::Relaxed);
    {
        let mut sessions = state.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let pending = WsSessionHandle {
            generation,
            audio_tx: None,
            ctrl_tx: None,
            close_tx: close_tx.clone(),
        };
        if let Some(prev) = sessions.insert(id.clone(), pending) {
            let _ = prev.close_tx.send(true);
        }
    }

    let connect_res = tokio::select! {
        biased;
        _ = wait_closed(&mut close_rx) => {
            let mut sessions = state.sessions.lock().unwrap_or_else(|e| e.into_inner());
            if sessions.get(&id).is_some_and(|h| h.generation == generation) {
                sessions.remove(&id);
            }
            return Err("Voice connection was cancelled.".to_string());
        }
        res = tokio::time::timeout(
            WS_CONNECT_TIMEOUT,
            connect_async_tls_with_config(url.as_str(), None, false, connector),
        ) => res,
    };

    let (stream, _response) = match connect_res {
        Ok(Ok(pair)) => pair,
        Ok(Err(e)) => {
            let mut sessions = state.sessions.lock().unwrap_or_else(|e| e.into_inner());
            if sessions
                .get(&id)
                .is_some_and(|h| h.generation == generation)
            {
                sessions.remove(&id);
            }
            return Err(transport_message(&e.to_string()));
        }
        Err(_) => {
            let mut sessions = state.sessions.lock().unwrap_or_else(|e| e.into_inner());
            if sessions
                .get(&id)
                .is_some_and(|h| h.generation == generation)
            {
                sessions.remove(&id);
            }
            return Err("Timed out opening voice WebSocket connection.".to_string());
        }
    };

    let (mut write, mut read) = stream.split();
    let (audio_tx, mut audio_rx) = mpsc::channel::<Vec<u8>>(MAX_WS_AUDIO_BACKLOG);
    let (ctrl_tx, mut ctrl_rx) = mpsc::channel::<String>(MAX_WS_CTRL_BACKLOG);

    {
        let mut sessions = state.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let still_current = sessions
            .get(&id)
            .is_some_and(|h| h.generation == generation && !*close_rx.borrow());
        if !still_current {
            return Err("Voice connection was cancelled.".to_string());
        }
        sessions.insert(
            id.clone(),
            WsSessionHandle {
                generation,
                audio_tx: Some(audio_tx),
                ctrl_tx: Some(ctrl_tx),
                close_tx,
            },
        );
    }

    let _ = on_event.send(WsEvent::Open { open: true });

    let sessions = Arc::clone(&state.sessions);
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::select! {
                biased;

                // Cancellation always preempts queued audio and text frames.
                _ = wait_closed(&mut close_rx) => {
                    break;
                }
                ctrl = ctrl_rx.recv() => {
                    match ctrl {
                        Some(text) => {
                            let cancelled = tokio::select! {
                                biased;
                                _ = wait_closed(&mut close_rx) => true,
                                res = write.send(WsMessage::Text(text.into())) => res.is_err(),
                            };
                            if cancelled {
                                break;
                            }
                        }
                        None => break,
                    }
                }
                incoming = read.next() => {
                    match incoming {
                        Some(Ok(WsMessage::Text(text))) => {
                            if on_event.send(WsEvent::Text { text: text.to_string() }).is_err() {
                                break;
                            }
                        }
                        Some(Ok(WsMessage::Binary(bytes))) => {
                            if on_event.send(WsEvent::Bin { bin_b64: STANDARD.encode(&bytes) }).is_err() {
                                break;
                            }
                        }
                        Some(Ok(WsMessage::Ping(payload))) => {
                            let cancelled = tokio::select! {
                                biased;
                                _ = wait_closed(&mut close_rx) => true,
                                res = write.send(WsMessage::Pong(payload)) => res.is_err(),
                            };
                            if cancelled {
                                break;
                            }
                        }
                        Some(Ok(WsMessage::Pong(_))) | Some(Ok(WsMessage::Frame(_))) => {}
                        Some(Ok(WsMessage::Close(_))) | None => break,
                        Some(Err(err)) => {
                            let _ = on_event.send(WsEvent::Error {
                                error: transport_message(&err.to_string()),
                            });
                            break;
                        }
                    }
                }
                Some(bytes) = audio_rx.recv() => {
                    let cancelled = tokio::select! {
                        biased;
                        _ = wait_closed(&mut close_rx) => true,
                        res = write.send(WsMessage::Binary(bytes.into())) => res.is_err(),
                    };
                    if cancelled {
                        break;
                    }
                }
            }
        }
        drop(write);
        {
            let mut guard = sessions.lock().unwrap_or_else(|e| e.into_inner());
            if guard.get(&id).is_some_and(|h| h.generation == generation) {
                guard.remove(&id);
            }
        }
        let _ = on_event.send(WsEvent::Closed { closed: true });
    });

    Ok(())
}

#[tauri::command]
pub fn pinned_ws_send_bin(
    state: tauri::State<'_, PinnedWsSessions>,
    id: String,
    data_b64: String,
) -> Result<(), String> {
    let bytes = STANDARD
        .decode(data_b64)
        .map_err(|_| "The audio frame could not be decoded.".to_string())?;
    let tx = state
        .sessions
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&id)
        .and_then(|h| h.audio_tx.clone());
    if let Some(tx) = tx {
        let _ = tx.try_send(bytes);
    }
    Ok(())
}

#[tauri::command]
pub fn pinned_ws_send_text(
    state: tauri::State<'_, PinnedWsSessions>,
    id: String,
    text: String,
) -> Result<(), String> {
    let tx = state
        .sessions
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&id)
        .and_then(|h| h.ctrl_tx.clone());
    let Some(tx) = tx else {
        return Err("Voice connection is not ready.".to_string());
    };
    tx.try_send(text)
        .map_err(|_| "Voice control channel is busy or closed.".to_string())
}

#[tauri::command]
pub fn pinned_ws_close(state: tauri::State<'_, PinnedWsSessions>, id: String) {
    let handle = state
        .sessions
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&id);
    if let Some(handle) = handle {
        let _ = handle.close_tx.send(true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ws_url_validation_enforces_tls_and_pin_safety() {
        assert!(validate_ws_url("wss://hub.example/api/chambers/a/voice", None, false).is_ok());
        assert!(validate_ws_url(
            "WSS://hub.example:8443/api/chambers/a/voice",
            Some("aa"),
            false
        )
        .is_ok());
        assert!(
            validate_ws_url("ws://127.0.0.1:8765/api/chambers/a/voice", Some("aa"), true).is_err()
        );
        assert!(validate_ws_url("ws://127.0.0.1:8765/api/chambers/a/voice", None, false).is_err());
        assert!(validate_ws_url("ws://127.0.0.1:8765/api/chambers/a/voice", None, true).is_ok());
        assert!(validate_ws_url("https://hub.example/api/chambers/a/voice", None, true).is_err());
    }

    #[test]
    fn ws_events_serialize_as_bare_fields() {
        assert_eq!(
            serde_json::to_string(&WsEvent::Open { open: true }).unwrap(),
            r#"{"open":true}"#
        );
        assert_eq!(
            serde_json::to_string(&WsEvent::Text { text: "hi".into() }).unwrap(),
            r#"{"text":"hi"}"#
        );
        assert_eq!(
            serde_json::to_string(&WsEvent::Bin {
                bin_b64: "AA==".into()
            })
            .unwrap(),
            r#"{"bin_b64":"AA=="}"#
        );
        assert_eq!(
            serde_json::to_string(&WsEvent::Error {
                error: "boom".into()
            })
            .unwrap(),
            r#"{"error":"boom"}"#
        );
        assert_eq!(
            serde_json::to_string(&WsEvent::Closed { closed: true }).unwrap(),
            r#"{"closed":true}"#
        );
    }

    #[test]
    fn ws_close_signal_preempts_when_already_latched_or_fired() {
        let (tx, mut rx) = watch::channel(false);
        tx.send(true).unwrap();
        tauri::async_runtime::block_on(wait_closed(&mut rx));

        let (audio_tx, _audio_rx) = mpsc::channel::<Vec<u8>>(MAX_WS_AUDIO_BACKLOG);
        for _ in 0..MAX_WS_AUDIO_BACKLOG {
            assert!(audio_tx.try_send(vec![0u8; 640]).is_ok());
        }
        assert!(
            audio_tx.try_send(vec![0u8; 640]).is_err(),
            "audio queue must drop excess frames once bounded capacity is reached"
        );
    }
}
