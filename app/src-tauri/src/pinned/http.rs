//! Buffered HTTP `fetch` requests against a certificate-pinned hub.

use std::time::Duration;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;

use super::{header_pairs, pinned_client, require_https, transport_error};

const PINNED_HTTP_RESPONSE_TIMEOUT: Duration = Duration::from_secs(30);
const PINNED_HTTP_BODY_TIMEOUT: Duration = Duration::from_secs(120);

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
    let response = tokio::time::timeout(PINNED_HTTP_RESPONSE_TIMEOUT, request.send())
        .await
        .map_err(|_| "Request timed out waiting for the hub to respond.".to_string())?
        .map_err(|e| transport_error(&e))?;
    let status = response.status().as_u16();
    let headers = header_pairs(response.headers());
    let bytes = tokio::time::timeout(PINNED_HTTP_BODY_TIMEOUT, response.bytes())
        .await
        .map_err(|_| "Timed out reading the response body from the hub.".to_string())?
        .map_err(|e| transport_error(&e))?;
    Ok(PinnedResponse {
        status,
        headers,
        body_b64: STANDARD.encode(&bytes),
    })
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

    const PLAINTEXT_URLS: [&str; 3] = [
        "http://127.0.0.1:1/api/whoami",
        "HTTP://127.0.0.1:1/api/whoami",
        "ftp://127.0.0.1:1/api/whoami",
    ];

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
}
