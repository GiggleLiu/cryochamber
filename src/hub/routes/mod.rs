//! HTTP route handlers for the hub UI.

pub mod chamber;
pub mod chambers;
pub mod config;
pub mod console;
pub mod events;
pub mod feedback;
pub mod files;
pub mod push;
pub mod tokens_api;
pub mod voice;

use std::fmt::Write as _;

use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::Value;

fn strip_weak_etag(tag: &str) -> &str {
    let trimmed = tag.trim();
    trimmed.strip_prefix("W/").unwrap_or(trimmed)
}

fn etag_matches(if_none_match: &str, etag: &str) -> bool {
    if if_none_match.trim() == "*" {
        return true;
    }
    let want = strip_weak_etag(etag);
    if_none_match.split(',').any(|t| strip_weak_etag(t) == want)
}

/// Serialize `value` once, attach a content-derived SHA-256 `ETag`, and return
/// `304 Not Modified` (zero body bytes) when `If-None-Match` matches.
///
/// Always emits `Cache-Control: private, no-cache` and `Vary: Authorization`
/// so responses filtered for different bearer tokens can never be shared.
pub fn json_with_etag(value: &Value, request_headers: &HeaderMap) -> Response {
    let body = serde_json::to_vec(value).unwrap_or_else(|_| b"null".to_vec());
    let digest = ring::digest::digest(&ring::digest::SHA256, &body);
    let mut etag = String::with_capacity(18);
    etag.push('"');
    for b in &digest.as_ref()[..8] {
        let _ = write!(&mut etag, "{b:02x}");
    }
    etag.push('"');

    let matched = request_headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .any(|inm| etag_matches(inm, &etag));

    if matched {
        return (
            StatusCode::NOT_MODIFIED,
            [
                (header::ETAG, etag),
                (header::CACHE_CONTROL, "private, no-cache".to_string()),
                (header::VARY, "Authorization".to_string()),
            ],
        )
            .into_response();
    }

    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/json".to_string()),
            (header::ETAG, etag),
            (header::CACHE_CONTROL, "private, no-cache".to_string()),
            (header::VARY, "Authorization".to_string()),
        ],
        body,
    )
        .into_response()
}

#[cfg(test)]
mod etag_tests {
    use super::*;
    use axum::http::HeaderValue;
    use serde_json::json;

    #[test]
    fn json_with_etag_returns_200_then_304_on_match_and_200_on_change() {
        let val = json!({"running": true, "session": 4});
        let resp = json_with_etag(&val, &HeaderMap::new());
        assert_eq!(resp.status(), StatusCode::OK);
        let etag = resp
            .headers()
            .get(header::ETAG)
            .expect("ETag header")
            .to_str()
            .unwrap()
            .to_string();
        assert_eq!(
            resp.headers()
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("private, no-cache")
        );
        assert_eq!(
            resp.headers()
                .get(header::VARY)
                .and_then(|v| v.to_str().ok()),
            Some("Authorization")
        );

        let mut req_headers = HeaderMap::new();
        req_headers.insert(header::IF_NONE_MATCH, HeaderValue::from_str(&etag).unwrap());
        let not_mod = json_with_etag(&val, &req_headers);
        assert_eq!(not_mod.status(), StatusCode::NOT_MODIFIED);

        // Weak ETag validator form (`W/"..."`) also matches per RFC 9110.
        let mut weak_headers = HeaderMap::new();
        weak_headers.insert(
            header::IF_NONE_MATCH,
            HeaderValue::from_str(&format!("W/{etag}")).unwrap(),
        );
        assert_eq!(
            json_with_etag(&val, &weak_headers).status(),
            StatusCode::NOT_MODIFIED
        );

        // Repeated weak prefixes (`W/W/"..."`) are malformed and must not match.
        let mut double_weak = HeaderMap::new();
        double_weak.insert(
            header::IF_NONE_MATCH,
            HeaderValue::from_str(&format!("W/W/{etag}")).unwrap(),
        );
        assert_eq!(json_with_etag(&val, &double_weak).status(), StatusCode::OK);

        // Multiple `If-None-Match` header fields are all checked per RFC 9110 §5.3.
        let mut multi_headers = HeaderMap::new();
        multi_headers.append(header::IF_NONE_MATCH, HeaderValue::from_static("\"other\""));
        multi_headers.append(header::IF_NONE_MATCH, HeaderValue::from_str(&etag).unwrap());
        assert_eq!(
            json_with_etag(&val, &multi_headers).status(),
            StatusCode::NOT_MODIFIED
        );

        // Changed payload produces a distinct ETag and returns 200 OK.
        let changed = json!({"running": false, "session": 4});
        let fresh = json_with_etag(&changed, &req_headers);
        assert_eq!(fresh.status(), StatusCode::OK);
        assert_ne!(
            fresh.headers().get(header::ETAG).unwrap().to_str().unwrap(),
            etag
        );
    }
}
