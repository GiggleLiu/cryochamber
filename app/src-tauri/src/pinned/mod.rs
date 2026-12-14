//! Reaching a hub whose certificate the user pinned.
//!
//! Split into focused submodules:
//! - [`http`]: buffered `fetch` requests (`pinned_fetch`)
//! - [`sse`]: streaming `/api/events` transport (`pinned_sse`, `pinned_sse_cancel`)
//! - [`ws`]: full-duplex voice WebSocket transport (`pinned_ws_*`)

pub mod http;
pub mod sse;
pub mod ws;

pub use http::{decode_body, pinned_fetch, PinnedRequest, PinnedResponse};
pub use sse::{cancel_stream, pinned_sse, pinned_sse_cancel, SseEvent, SseStreams};
pub use ws::{
    pinned_ws_close, pinned_ws_connect, pinned_ws_send_bin, pinned_ws_send_text, validate_ws_url,
    PinnedWsSessions, WsEvent,
};

use crate::probe::{client_with_verifier_timeout, CapturingVerifier};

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

/// A client pinned to this fingerprint. No whole-request deadline: an upload
/// and an event stream both outlive any number the shell could pick.
pub(crate) fn pinned_client(sha256: &str) -> Result<reqwest::Client, String> {
    let verifier = std::sync::Arc::new(CapturingVerifier::new(Some(sha256.to_string())));
    client_with_verifier_timeout(verifier, None)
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
}
