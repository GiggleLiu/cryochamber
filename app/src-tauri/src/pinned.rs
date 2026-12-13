//! Reaching a hub whose certificate the user pinned.
//!
//! The WebView will not do it: a self-signed hub is refused by the system
//! trust store, and there is no way to tell the WebView "trust exactly this
//! certificate". So the request is made here instead, over a client whose only
//! certificate judgement is [`CapturingVerifier`] comparing the fingerprint
//! against the pin — the same verifier the probe used to show the user which
//! certificate they were pinning.
//!
//! Two shapes, because the console asks for two: everything is buffered into
//! one response, except `/api/events`, which is a stream that stays open and
//! is fed to the console down a channel.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use tauri::async_runtime::JoinHandle;
use tauri::ipc::Channel;
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::{connect_async_tls_with_config, Connector};

use crate::probe::{client_with_verifier_timeout, CapturingVerifier};

/// One request the console would otherwise have made with `fetch`. The body
/// crosses as base64: the IPC bridge speaks JSON, and an upload is bytes.
#[derive(serde::Deserialize)]
pub struct PinnedRequest {
    pub url: String,
    pub method: String,
    pub headers: Vec<(String, String)>,
    pub body_b64: Option<String>,
    /// The pinned end-entity fingerprint, lowercase hex. Every connection this
    /// module opens is judged against it.
    pub sha256: String,
}

#[derive(serde::Serialize)]
pub struct PinnedResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body_b64: String,
}

/// The request body, decoded. Separate from the command so the decode is
/// testable without a hub on the other end.
pub fn decode_body(req: &PinnedRequest) -> Result<Option<Vec<u8>>, String> {
    match &req.body_b64 {
        None => Ok(None),
        Some(encoded) => STANDARD
            .decode(encoded)
            .map(Some)
            .map_err(|_| "The request body could not be read.".to_string()),
    }
}

/// rustls reports the pin refusal several layers down, and `Display` on a
/// reqwest error shows only the top one ("error sending request").
fn detail_of(error: &reqwest::Error) -> String {
    let mut detail = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        detail.push_str(": ");
        detail.push_str(&cause.to_string());
        source = cause.source();
    }
    detail
}

/// What [`CapturingVerifier`] says when the certificate is not the pinned one.
const PIN_MISMATCH: &str = "pinned fingerprint mismatch";

/// The sentence the console shows. A refused pin is the one failure a user can
/// act on, and reqwest's own words for it name nothing they would recognise.
pub fn transport_message(detail: &str) -> String {
    if detail.contains(PIN_MISMATCH) {
        "This hub is presenting a different certificate than the one you pinned.".to_string()
    } else {
        detail.to_string()
    }
}

fn transport_error(error: &reqwest::Error) -> String {
    transport_message(&detail_of(error))
}

/// The one thing that makes this transport safe is the certificate it judges,
/// and plaintext has none: an `http://` URL here would carry the hub's token
/// past a pin check that never runs, over a connection anything on the way can
/// read. The URLs come from `hubs.json` — a file on disk — so this is one
/// hand-edit away rather than hypothetical.
const HTTPS_REQUIRED: &str = "A pinned hub must be reached over https; this address is not.";

/// An allowlist, not a denial, and read off the parsed URL rather than the
/// text: `HTTPS://hub` is https and `http:/hub` is not, and neither reads that
/// way to a `starts_with`.
fn require_https(url: &str) -> Result<(), String> {
    let parsed = reqwest::Url::parse(url).map_err(|_| format!("{url} is not a URL."))?;
    if parsed.scheme() == "https" {
        Ok(())
    } else {
        Err(HTTPS_REQUIRED.to_string())
    }
}

/// A client pinned to this fingerprint. No whole-request deadline: an upload
/// and an event stream both outlive any number the shell could pick.
fn pinned_client(sha256: &str) -> Result<reqwest::Client, String> {
    let verifier = std::sync::Arc::new(CapturingVerifier::new(Some(sha256.to_string())));
    client_with_verifier_timeout(verifier, None)
}

fn header_pairs(headers: &reqwest::header::HeaderMap) -> Vec<(String, String)> {
    headers
        .iter()
        .filter_map(|(name, value)| {
            // A header whose bytes are not text cannot cross into the console;
            // dropping it beats failing the whole response over it.
            value
                .to_str()
                .ok()
                .map(|value| (name.as_str().to_string(), value.to_string()))
        })
        .collect()
}

/// One buffered request through the pinned client.
#[tauri::command]
pub async fn pinned_fetch(req: PinnedRequest) -> Result<PinnedResponse, String> {
    require_https(&req.url)?;
    let body = decode_body(&req)?;
    let method = reqwest::Method::from_bytes(req.method.as_bytes())
        .map_err(|_| format!("{} is not an HTTP method.", req.method))?;
    let client = pinned_client(&req.sha256)?;
    let mut request = client.request(method, &req.url);
    for (name, value) in &req.headers {
        request = request.header(name, value);
    }
    if let Some(body) = body {
        request = request.body(body);
    }
    let response = request.send().await.map_err(|e| transport_error(&e))?;
    let status = response.status().as_u16();
    let headers = header_pairs(response.headers());
    let bytes = response.bytes().await.map_err(|e| transport_error(&e))?;
    Ok(PinnedResponse {
        status,
        headers,
        body_b64: STANDARD.encode(&bytes),
    })
}

/// What the console's `ReadableStream` is fed. Untagged, so each message is
/// just its fields and the console tells them apart by which field is there.
#[derive(Clone, serde::Serialize)]
#[serde(untagged)]
pub enum SseEvent {
    Open { status: u16 },
    Chunk { chunk_b64: String },
    Done { done: bool },
}

/// What a registration found waiting for it.
enum Registration<H> {
    Registered,
    /// The console cancelled this id before the task ever reached the map;
    /// the handle comes straight back to be aborted rather than registered.
    AlreadyCancelled {
        handle: H,
    },
    Duplicate {
        handle: H,
    },
}

/// A cancel can only lose the race for as long as it takes `pinned_sse`'s
/// future to be polled, so a handful of remembered ids is already generous.
/// The cap is what keeps a console that cancels streams it has already
/// finished from growing the set for the life of the window.
const MAX_CANCELLED_IDS: usize = 64;

/// The live streams by the id the console minted for each, plus the ids it
/// cancelled before there was anything to cancel.
///
/// Generic over the handle so the bookkeeping — which is where every race
/// lives — can be tested without an async runtime.
struct Streams<H> {
    running: HashMap<String, H>,
    cancelled: VecDeque<String>,
}

impl<H> Default for Streams<H> {
    fn default() -> Self {
        Self {
            running: HashMap::new(),
            cancelled: VecDeque::new(),
        }
    }
}

impl<H> Streams<H> {
    /// `pinned_sse_cancel` is a synchronous command and can run before the
    /// `pinned_sse` future it means to stop has been polled even once — the
    /// console mounts, unmounts and remounts its event loop faster than that.
    /// So a cancel that finds nothing is remembered rather than dropped, and
    /// the registration that arrives afterwards is refused.
    fn register(&mut self, stream_id: String, handle: H) -> Registration<H> {
        if let Some(at) = self.cancelled.iter().position(|id| id == &stream_id) {
            self.cancelled.remove(at);
            return Registration::AlreadyCancelled { handle };
        }
        if self.running.contains_key(&stream_id) {
            return Registration::Duplicate { handle };
        }
        self.running.insert(stream_id, handle);
        Registration::Registered
    }

    fn cancel(&mut self, stream_id: String) -> Option<H> {
        if let Some(handle) = self.running.remove(&stream_id) {
            return Some(handle);
        }
        // ponytail: at most 64 entries; pair this queue with a HashSet if the cap grows.
        if !self.cancelled.contains(&stream_id) {
            self.cancelled.push_back(stream_id);
        }
        while self.cancelled.len() > MAX_CANCELLED_IDS {
            self.cancelled.pop_front();
        }
        None
    }

    fn finish(&mut self, stream_id: &str) {
        self.running.remove(stream_id);
    }
}

/// The live event streams. A stream outlives the call that started it only in
/// the sense that the console can reach in and stop it; nothing else looks in
/// here.
#[derive(Default)]
pub struct SseStreams(Mutex<Streams<JoinHandle<()>>>);

impl SseStreams {
    /// A poisoned lock means another stream panicked while holding it; the map
    /// itself is still sound, so carry on rather than take the app down.
    fn with<T>(&self, act: impl FnOnce(&mut Streams<JoinHandle<()>>) -> T) -> T {
        act(&mut self.0.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

/// Stop one stream and remember the id in case its task has not registered
/// yet. Unknown ids are ordinary: the console cancels on every teardown path,
/// including ones where the stream already ended.
pub fn cancel_stream(state: &SseStreams, stream_id: String) {
    if let Some(handle) = state.with(|streams| streams.cancel(stream_id)) {
        handle.abort();
    }
}

/// The stream itself: connect, say what the hub answered, then forward bytes
/// as they arrive. Every send failure ends the stream — a channel that no
/// longer delivers means the console has gone.
async fn run_stream(
    url: String,
    sha256: String,
    headers: Vec<(String, String)>,
    on_event: Channel<SseEvent>,
) -> Result<(), String> {
    require_https(&url)?;
    let client = pinned_client(&sha256)?;
    let mut request = client.get(&url);
    for (name, value) in &headers {
        request = request.header(name, value);
    }
    let response = request.send().await.map_err(|e| transport_error(&e))?;
    on_event
        .send(SseEvent::Open {
            status: response.status().as_u16(),
        })
        .map_err(|_| "The console stopped listening to this stream.".to_string())?;
    let mut body = response.bytes_stream();
    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(|e| transport_error(&e))?;
        on_event
            .send(SseEvent::Chunk {
                chunk_b64: STANDARD.encode(&chunk),
            })
            .map_err(|_| "The console stopped listening to this stream.".to_string())?;
    }
    on_event
        .send(SseEvent::Done { done: true })
        .map_err(|_| "The console stopped listening to this stream.".to_string())?;
    Ok(())
}

/// Hold the console's `/api/events` connection open until it ends or is
/// cancelled. The work runs in a task so `pinned_sse_cancel` has something to
/// abort; the outcome comes back over a channel rather than by joining, because
/// an aborted task has no outcome to report and cancellation is not a failure.
#[tauri::command]
pub async fn pinned_sse(
    state: tauri::State<'_, SseStreams>,
    stream_id: String,
    url: String,
    sha256: String,
    headers: Vec<(String, String)>,
    on_event: Channel<SseEvent>,
) -> Result<(), String> {
    let (tx, mut rx) = tauri::async_runtime::channel::<Result<(), String>>(1);
    let handle = tauri::async_runtime::spawn(async move {
        let outcome = run_stream(url, sha256, headers, on_event).await;
        let _ = tx.send(outcome).await;
    });
    match state.with(|streams| streams.register(stream_id.clone(), handle)) {
        Registration::AlreadyCancelled { handle } => {
            // The console stopped this stream before its task was ever in the
            // map. Nothing is waiting on the answer, but the connection is
            // real and has to be let go of.
            handle.abort();
            return Ok(());
        }
        Registration::Duplicate { handle } => {
            handle.abort();
            return Err("Could not allocate an event stream.".to_string());
        }
        Registration::Registered => {}
    }
    // A cancelled task drops its sender, which closes the channel: that is the
    // `None` below, and it means the console asked for this and is not waiting
    // to be told anything went wrong.
    let outcome = rx.recv().await.unwrap_or(Ok(()));
    state.with(|streams| streams.finish(&stream_id));
    outcome
}

/// Stop a live stream. The console calls this when its reader is released or
/// its `AbortSignal` fires.
#[tauri::command]
pub fn pinned_sse_cancel(state: tauri::State<'_, SseStreams>, stream_id: String) {
    cancel_stream(&state, stream_id);
}

/// Frames forwarded from a native WebSocket to the console over a Tauri IPC
/// channel. Untagged so each event is identified by its field name, matching
/// [`SseEvent`].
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

struct WsSessionHandle {
    generation: u64,
    audio_tx: mpsc::Sender<Vec<u8>>,
    ctrl_tx: mpsc::Sender<String>,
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
    let (stream, _response) = connect_async_tls_with_config(url.as_str(), None, false, connector)
        .await
        .map_err(|e| transport_message(&e.to_string()))?;

    let (mut write, mut read) = stream.split();
    let (audio_tx, mut audio_rx) = mpsc::channel::<Vec<u8>>(MAX_WS_AUDIO_BACKLOG);
    let (ctrl_tx, mut ctrl_rx) = mpsc::channel::<String>(MAX_WS_CTRL_BACKLOG);
    let (close_tx, mut close_rx) = watch::channel(false);
    let generation = state.next_gen.fetch_add(1, Ordering::Relaxed);

    let handle = WsSessionHandle {
        generation,
        audio_tx,
        ctrl_tx,
        close_tx,
    };
    {
        let mut sessions = state.sessions.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(prev) = sessions.insert(id.clone(), handle) {
            let _ = prev.close_tx.send(true);
        }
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
        .map(|h| h.audio_tx.clone());
    if let Some(tx) = tx {
        // Bounded audio queue: drop stale frames on a stalled link instead of
        // growing memory or blocking control/close frames.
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
        .map(|h| h.ctrl_tx.clone());
    if let Some(tx) = tx {
        let _ = tx.try_send(text);
    }
    Ok(())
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

    fn request_with(body_b64: Option<String>) -> PinnedRequest {
        PinnedRequest {
            url: "https://hub.example/api/whoami".into(),
            method: "POST".into(),
            headers: vec![],
            body_b64,
            sha256: "0".repeat(64),
        }
    }

    #[test]
    fn request_body_decodes_from_b64() {
        let req = request_with(Some(STANDARD.encode(b"{\"a\":1}")));
        assert_eq!(decode_body(&req).unwrap().unwrap(), b"{\"a\":1}");
    }

    #[test]
    fn a_bodyless_request_decodes_to_nothing() {
        assert!(decode_body(&request_with(None)).unwrap().is_none());
    }

    #[test]
    fn a_body_that_is_not_base64_is_refused_rather_than_guessed_at() {
        let err = decode_body(&request_with(Some("not base64!!".into()))).unwrap_err();
        assert!(err.contains("could not be read"), "{err}");
    }

    /// A channel that throws its messages away. `run_stream` needs one; these
    /// tests are about the refusal that happens before anything is sent.
    fn silent_channel() -> Channel<SseEvent> {
        Channel::new(|_| Ok(()))
    }

    /// Port 1 answers nothing, so a request that *did* leave would come back
    /// with a transport error — a different sentence from the refusal.
    const PLAINTEXT_URLS: [&str; 3] = [
        "http://127.0.0.1:1/api/whoami",
        "HTTP://127.0.0.1:1/api/whoami",
        "ftp://127.0.0.1:1/api/whoami",
    ];

    #[test]
    fn a_pinned_request_to_a_url_with_no_tls_is_refused_before_the_token_leaves() {
        for url in PLAINTEXT_URLS {
            let req = PinnedRequest {
                url: url.into(),
                method: "GET".into(),
                headers: vec![("Authorization".into(), "Bearer secret".into())],
                body_b64: None,
                sha256: "0".repeat(64),
            };
            let err = tauri::async_runtime::block_on(pinned_fetch(req))
                .err()
                .unwrap_or_else(|| panic!("{url} was not refused"));
            assert!(err.contains("https"), "{url}: {err}");
        }
    }

    #[test]
    fn a_pinned_event_stream_to_a_url_with_no_tls_is_refused_the_same_way() {
        for url in PLAINTEXT_URLS {
            let err = tauri::async_runtime::block_on(run_stream(
                url.into(),
                "0".repeat(64),
                vec![("Authorization".into(), "Bearer secret".into())],
                silent_channel(),
            ))
            .unwrap_err();
            assert!(err.contains("https"), "{url}: {err}");
        }
    }

    #[test]
    fn the_guard_refuses_plaintext_without_refusing_everything() {
        // Every spelling of https is a hub the app must still be able to reach
        // — including the uppercase one a `starts_with` test would have turned
        // away — and anything that is not a URL is refused in its own words
        // rather than as a scheme problem.
        assert!(require_https("https://hub.example:8443/api/events").is_ok());
        assert!(require_https("HTTPS://hub.example/api/whoami").is_ok());
        let err = require_https("not a url").unwrap_err();
        assert!(err.contains("is not a URL"), "{err}");
    }

    #[test]
    fn unknown_stream_cancel_is_a_noop() {
        let streams = SseStreams::default();
        cancel_stream(&streams, "7".into()); // must not panic
    }

    /// The bookkeeping, with a handle a test can recognise by sight.
    fn streams() -> Streams<&'static str> {
        Streams::default()
    }

    #[test]
    fn a_cancel_that_arrives_first_refuses_the_registration_behind_it() {
        let mut streams = streams();
        // `pinned_sse_cancel` runs while `pinned_sse`'s future is still
        // unpolled: there is nothing to abort yet.
        assert!(streams.cancel("1".into()).is_none());
        match streams.register("1".into(), "the stream") {
            Registration::AlreadyCancelled { handle } => assert_eq!(handle, "the stream"),
            Registration::Registered | Registration::Duplicate { .. } => {
                panic!("a cancelled stream must not be registered — nobody would ever stop it")
            }
        }
        // And the refusal is spent: the id is free for the next stream.
        assert!(matches!(
            streams.register("1".into(), "a later stream"),
            Registration::Registered
        ));
        assert_eq!(streams.cancel("1".into()), Some("a later stream"));
    }

    #[test]
    fn duplicate_random_id_is_refused_without_displacing_the_live_stream() {
        let mut streams = streams();
        assert!(matches!(
            streams.register("same".into(), "first"),
            Registration::Registered
        ));
        match streams.register("same".into(), "second") {
            Registration::Duplicate { handle } => assert_eq!(handle, "second"),
            Registration::Registered | Registration::AlreadyCancelled { .. } => {
                panic!("duplicate id was accepted")
            }
        }
        assert_eq!(streams.cancel("same".into()), Some("first"));
    }

    #[test]
    fn a_finished_stream_leaves_nothing_behind() {
        let mut streams = streams();
        assert!(matches!(
            streams.register("done".into(), "done"),
            Registration::Registered
        ));
        streams.finish("done");
        assert!(streams.running.is_empty());
        // A cancel the console sends after the stream already ended is
        // remembered — it cannot know — but only until the set fills.
        assert!(streams.cancel("done".into()).is_none());
        assert_eq!(streams.cancelled.len(), 1);
    }

    #[test]
    fn the_remembered_cancels_stay_bounded() {
        let mut streams = streams();
        for id in 0..(MAX_CANCELLED_IDS as u64 * 4) {
            assert!(streams.cancel(id.to_string()).is_none());
        }
        assert_eq!(streams.cancelled.len(), MAX_CANCELLED_IDS);
        // The most recent ids are the ones a racing registration could still
        // be about; the oldest are what gets dropped.
        assert!(streams
            .cancelled
            .contains(&(MAX_CANCELLED_IDS as u64 * 4 - 1).to_string()));
        assert!(!streams.cancelled.contains(&"0".to_string()));
    }

    #[test]
    fn a_refused_pin_is_reported_in_words_a_user_can_act_on() {
        let said = transport_message(
            "error sending request: invalid peer certificate: Other(General(\"pinned fingerprint mismatch\"))",
        );
        assert!(said.contains("different certificate"), "{said}");
        // Everything else keeps the transport's own words — they are the only
        // description of what actually went wrong.
        assert_eq!(
            transport_message("connection refused"),
            "connection refused"
        );
    }

    /// The console tells the three messages apart by which field is present,
    /// so the wire shape is part of the contract.
    #[test]
    fn stream_events_serialize_as_bare_fields() {
        let open = serde_json::to_string(&SseEvent::Open { status: 200 }).unwrap();
        let chunk = serde_json::to_string(&SseEvent::Chunk {
            chunk_b64: "aGk=".into(),
        })
        .unwrap();
        let done = serde_json::to_string(&SseEvent::Done { done: true }).unwrap();
        assert_eq!(open, r#"{"status":200}"#);
        assert_eq!(chunk, r#"{"chunk_b64":"aGk="}"#);
        assert_eq!(done, r#"{"done":true}"#);
    }

    #[test]
    fn ws_url_validation_enforces_tls_and_pin_safety() {
        assert!(validate_ws_url("wss://hub.example/api/chambers/a/voice", None, false).is_ok());
        assert!(validate_ws_url(
            "WSS://hub.example:8443/api/chambers/a/voice",
            Some("aa"),
            false
        )
        .is_ok());
        // A pinned connection can NEVER downgrade to plaintext ws:// even if allow_insecure is set.
        assert!(
            validate_ws_url("ws://127.0.0.1:8765/api/chambers/a/voice", Some("aa"), true).is_err()
        );
        // Plain ws:// requires explicit opt-in from a confirmed plain-HTTP hub.
        assert!(validate_ws_url("ws://127.0.0.1:8765/api/chambers/a/voice", None, false).is_err());
        assert!(validate_ws_url("ws://127.0.0.1:8765/api/chambers/a/voice", None, true).is_ok());
        // Non-WS schemes are always rejected.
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
