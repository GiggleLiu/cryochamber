//! Reaching a hub whose certificate the user pinned.
//!
//! Split into focused submodules:
//! - [`http`]: buffered `fetch` requests (`pinned_fetch`)
//! - [`sse`]: streaming `/api/events` transport (`pinned_sse`, `pinned_sse_cancel`)
//! - [`ws`]: full-duplex voice WebSocket transport (`pinned_ws_*`)

pub mod http;
pub mod sse;
pub mod ws;

pub use sse::SseStreams;
pub use ws::PinnedWsSessions;

use crate::probe::{client_with_verifier_options, client_with_verifier_timeout, CapturingVerifier};

/// rustls reports the pin refusal several layers down, and `Display` on a
/// reqwest error shows only the top one ("error sending request").
pub(crate) fn detail_of(error: &reqwest::Error) -> String {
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

pub(crate) fn transport_error(error: &reqwest::Error) -> String {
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
pub(crate) fn require_https(url: &str) -> Result<(), String> {
    let parsed = reqwest::Url::parse(url).map_err(|_| format!("{url} is not a URL."))?;
    if parsed.scheme() == "https" {
        Ok(())
    } else {
        Err(HTTPS_REQUIRED.to_string())
    }
}

const MAX_CACHED_PINNED_CLIENTS: usize = 32;

#[derive(Default)]
struct PinnedClientPool {
    clients: std::collections::HashMap<String, reqwest::Client>,
    order: std::collections::VecDeque<String>,
}

impl PinnedClientPool {
    fn get_and_touch(&mut self, sha256: &str) -> Option<reqwest::Client> {
        let client = self.clients.get(sha256)?.clone();
        if let Some(pos) = self.order.iter().position(|k| k == sha256) {
            self.order.remove(pos);
        }
        self.order.push_back(sha256.to_string());
        Some(client)
    }

    fn insert_or_existing(&mut self, sha256: &str, client: reqwest::Client) -> reqwest::Client {
        // Recheck under the lock so concurrent cache misses converge on the
        // exact same pooled client instead of keeping duplicate pools.
        if let Some(existing) = self.get_and_touch(sha256) {
            return existing;
        }
        while self.clients.len() >= MAX_CACHED_PINNED_CLIENTS {
            if let Some(oldest) = self.order.pop_front() {
                self.clients.remove(&oldest);
            } else {
                break;
            }
        }
        self.clients.insert(sha256.to_string(), client.clone());
        self.order.push_back(sha256.to_string());
        client
    }
}

static PINNED_CLIENTS: std::sync::OnceLock<std::sync::Mutex<PinnedClientPool>> =
    std::sync::OnceLock::new();

/// A pooled HTTP/2 + gzip client pinned to `sha256` for buffered REST requests.
/// Reuses warm TCP/TLS connections across `pinned_fetch` and background call
/// reconciliation instead of paying a fresh handshake on every request.
pub(crate) fn pinned_client(sha256: &str) -> Result<reqwest::Client, String> {
    let pool = PINNED_CLIENTS.get_or_init(|| std::sync::Mutex::new(PinnedClientPool::default()));
    {
        let mut guard = pool.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(client) = guard.get_and_touch(sha256) {
            return Ok(client);
        }
    }
    let verifier = std::sync::Arc::new(CapturingVerifier::new(Some(sha256.to_string())));
    let candidate = client_with_verifier_timeout(verifier, None)?;
    let mut guard = pool.lock().unwrap_or_else(|e| e.into_inner());
    Ok(guard.insert_or_existing(sha256, candidate))
}

/// Dedicated streaming client pinned to `sha256` for long-lived `/api/events`
/// SSE connections. Kept separate from the buffered REST pool (so a low-stream
/// HTTP/2 peer cannot let SSE starve API calls) and disables gzip decoding so
/// proxies never buffer SSE chunks.
pub(crate) fn pinned_sse_client(sha256: &str) -> Result<reqwest::Client, String> {
    let verifier = std::sync::Arc::new(CapturingVerifier::new(Some(sha256.to_string())));
    client_with_verifier_options(verifier, None, true)
}

pub(crate) fn header_pairs(headers: &reqwest::header::HeaderMap) -> Vec<(String, String)> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_guard_refuses_plaintext_without_refusing_everything() {
        assert!(require_https("https://hub.example:8443/api/events").is_ok());
        assert!(require_https("HTTPS://hub.example/api/whoami").is_ok());
        let err = require_https("not a url").unwrap_err();
        assert!(err.contains("is not a URL"), "{err}");
    }

    #[test]
    fn a_refused_pin_is_reported_in_words_a_user_can_act_on() {
        let said = transport_message(
            "error sending request: invalid peer certificate: Other(General(\"pinned fingerprint mismatch\"))",
        );
        assert!(said.contains("different certificate"), "{said}");
        assert_eq!(
            transport_message("connection refused"),
            "connection refused"
        );
    }

    #[test]
    fn pinned_client_pools_and_evicts_lru_without_clearing_all() {
        let mut pool = PinnedClientPool::default();
        let dummy = || reqwest::Client::new();
        let first = dummy();
        let _ = pool.insert_or_existing("fp-0", first);
        for i in 1..MAX_CACHED_PINNED_CLIENTS {
            let _ = pool.insert_or_existing(&format!("fp-{i}"), dummy());
        }
        // Touch fp-0 so fp-1 becomes the least recently used entry.
        assert!(pool.get_and_touch("fp-0").is_some());
        let _ = pool.insert_or_existing("fp-new", dummy());
        assert_eq!(pool.clients.len(), MAX_CACHED_PINNED_CLIENTS);
        assert!(pool.clients.contains_key("fp-0"));
        assert!(!pool.clients.contains_key("fp-1"));
        assert!(pool.clients.contains_key("fp-new"));

        // Smoke-test public pooled and dedicated SSE builders.
        let fp = "a".repeat(64);
        assert!(pinned_client(&fp).is_ok());
        assert!(pinned_client(&fp).is_ok());
        assert!(pinned_sse_client(&fp).is_ok());
    }
}
