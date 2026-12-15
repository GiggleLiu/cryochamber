//! Streaming `/api/events` SSE transport against a certificate-pinned hub.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use futures_util::StreamExt;
use tauri::async_runtime::JoinHandle;
use tauri::ipc::Channel;

use super::{pinned_sse_client, require_https, transport_error};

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

fn require_http_or_https(url: &str) -> Result<(), String> {
    let parsed = reqwest::Url::parse(url).map_err(|_| format!("{url} is not a URL."))?;
    if matches!(parsed.scheme(), "http" | "https") {
        Ok(())
    } else {
        Err("Event streams require an http or https address.".to_string())
    }
}

/// Dedicated streaming client using the system trust store for unpinned
/// `/api/events` SSE connections. Explicitly disables gzip decoding so
/// `tauri-plugin-http`'s unified `reqwest` gzip feature never causes proxies
/// to buffer foreground SSE frames.
pub(crate) fn unpinned_sse_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .tcp_keepalive(std::time::Duration::from_secs(30))
        .no_gzip()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| format!("Failed to build SSE HTTP client: {e}"))
}

/// The stream itself: connect, say what the hub answered, then forward bytes
/// as they arrive. Every send failure ends the stream — a channel that no
/// longer delivers means the console has gone.
async fn run_stream(
    url: String,
    sha256: Option<String>,
    headers: Vec<(String, String)>,
    on_event: Channel<SseEvent>,
) -> Result<(), String> {
    let client = match sha256 {
        Some(pin) => {
            require_https(&url)?;
            pinned_sse_client(&pin)?
        }
        None => {
            require_http_or_https(&url)?;
            unpinned_sse_client()?
        }
    };
    let mut request = client.get(&url);
    for (name, value) in &headers {
        if name.eq_ignore_ascii_case("accept-encoding") {
            continue;
        }
        request = request.header(name, value);
    }
    // Never invite intermediaries to buffer SSE chunks behind gzip.
    request = request.header(reqwest::header::ACCEPT_ENCODING, "identity");
    let response = request.send().await.map_err(|e| transport_error(&e))?;
    let status = response.status();
    on_event
        .send(SseEvent::Open {
            status: status.as_u16(),
        })
        .map_err(|_| "The console stopped listening to this stream.".to_string())?;
    // Non-2xx responses (e.g. 401/503) are never read as SSE streams by the
    // console; close promptly instead of keeping a background body stream open.
    if !status.is_success() {
        let _ = on_event.send(SseEvent::Done { done: true });
        return Ok(());
    }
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

async fn spawn_registered_stream(
    state: tauri::State<'_, SseStreams>,
    stream_id: String,
    url: String,
    sha256: Option<String>,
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
            handle.abort();
            return Ok(());
        }
        Registration::Duplicate { handle } => {
            handle.abort();
            return Err("Could not allocate an event stream.".to_string());
        }
        Registration::Registered => {}
    }
    let outcome = rx.recv().await.unwrap_or(Ok(()));
    state.with(|streams| streams.finish(&stream_id));
    outcome
}

/// Hold the console's pinned `/api/events` connection open until it ends or is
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
    spawn_registered_stream(state, stream_id, url, Some(sha256), headers, on_event).await
}

/// Hold an unpinned (system-trusted HTTPS or plain HTTP) `/api/events`
/// connection open with gzip explicitly disabled so proxies never buffer SSE
/// frames even though the workspace enables `reqwest/gzip` for REST calls.
#[tauri::command]
pub async fn native_sse(
    state: tauri::State<'_, SseStreams>,
    stream_id: String,
    url: String,
    headers: Vec<(String, String)>,
    on_event: Channel<SseEvent>,
) -> Result<(), String> {
    spawn_registered_stream(state, stream_id, url, None, headers, on_event).await
}

/// Stop a live stream. The console calls this when its reader is released or
/// its `AbortSignal` fires.
#[tauri::command]
pub fn pinned_sse_cancel(state: tauri::State<'_, SseStreams>, stream_id: String) {
    cancel_stream(&state, stream_id);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn silent_channel() -> Channel<SseEvent> {
        Channel::new(|_| Ok(()))
    }

    const PLAINTEXT_URLS: [&str; 3] = [
        "http://127.0.0.1:1/api/whoami",
        "HTTP://127.0.0.1:1/api/whoami",
        "ftp://127.0.0.1:1/api/whoami",
    ];

    #[test]
    fn a_pinned_event_stream_to_a_url_with_no_tls_is_refused_the_same_way() {
        for url in PLAINTEXT_URLS {
            let err = tauri::async_runtime::block_on(run_stream(
                url.into(),
                Some("0".repeat(64)),
                vec![("Authorization".into(), "Bearer secret".into())],
                silent_channel(),
            ))
            .unwrap_err();
            assert!(err.contains("https"), "{url}: {err}");
        }
    }

    #[test]
    fn unpinned_sse_refuses_non_http_schemes_and_omits_gzip_on_wire() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let bad = tauri::async_runtime::block_on(run_stream(
            "ftp://127.0.0.1:1/api/events".into(),
            None,
            vec![],
            silent_channel(),
        ))
        .unwrap_err();
        assert!(bad.contains("http or https"), "{bad}");

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 2048];
            let n = stream.read(&mut buf).unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).to_lowercase();
            let body = "event: status\ndata: {}\n\n";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).unwrap();
            req
        });

        let url = format!("http://{addr}/api/events");
        tauri::async_runtime::block_on(run_stream(
            url,
            None,
            vec![("Accept-Encoding".into(), "gzip".into())],
            silent_channel(),
        ))
        .unwrap();

        let req = server.join().unwrap();
        assert!(
            req.contains("accept-encoding: identity"),
            "SSE request must advertise identity: {req}"
        );
        assert!(
            !req.contains("gzip"),
            "SSE request must never advertise gzip: {req}"
        );
    }

    #[test]
    fn unknown_stream_cancel_is_a_noop() {
        let streams = SseStreams::default();
        cancel_stream(&streams, "7".into());
    }

    fn streams() -> Streams<&'static str> {
        Streams::default()
    }

    #[test]
    fn a_cancel_that_arrives_first_refuses_the_registration_behind_it() {
        let mut streams = streams();
        assert!(streams.cancel("1".into()).is_none());
        match streams.register("1".into(), "the stream") {
            Registration::AlreadyCancelled { handle } => assert_eq!(handle, "the stream"),
            Registration::Registered | Registration::Duplicate { .. } => {
                panic!("a cancelled stream must not be registered")
            }
        }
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
        assert!(streams
            .cancelled
            .contains(&(MAX_CANCELLED_IDS as u64 * 4 - 1).to_string()));
        assert!(!streams.cancelled.contains(&"0".to_string()));
    }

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
}
