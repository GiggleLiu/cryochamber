//! Security middleware for the hub web server.
//!
//! Three guards are applied to the whole router in `build_router_with_state`:
//!
//! 1. **Host-header allowlist** — the hub binds loopback by default and can
//!    start/stop chambers and surface provider config. A malicious web page can
//!    point a hostname it controls at `127.0.0.1` (DNS rebinding) and script
//!    requests against the hub. Rejecting any request whose `Host` header host
//!    part is not loopback (or the configured bind host) defeats that: a
//!    cross-origin page cannot forge the victim's `Host` header.
//! 2. **CSRF guard** — every state-changing route is a POST. A cross-origin
//!    *simple* request (form post, `<img>`, top-level navigation) cannot set a
//!    custom request header, so requiring `X-Cryo-CSRF` (or a browser-supplied
//!    same-origin / direct-navigation `Sec-Fetch-Site`) on non-GET/HEAD
//!    requests blocks drive-by state changes while the hub's own `fetch` calls
//!    (which set the header) still work.
//! 3. **Response headers** — `X-Content-Type-Options: nosniff` and
//!    `Referrer-Policy: no-referrer` on *every* response, including the 403s
//!    the guards above write. `nosniff` keeps a chamber attachment or a
//!    mistyped asset from being reinterpreted as HTML and run as a
//!    same-origin page; `no-referrer` keeps hub URLs, which name chambers and
//!    files, out of the `Referer` any outbound link would send. The
//!    per-document policy (a CSP) belongs to the HTML that carries it, so it
//!    lives with the console route rather than here.

use std::sync::Arc;

use axum::{
    extract::Request,
    http::{header, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Router,
};

/// Loopback hosts that are always allowed, independent of configuration.
const LOOPBACK_HOSTS: [&str; 3] = ["127.0.0.1", "localhost", "::1"];

/// Whether `host` (after host-part normalization) is one of the implicitly
/// allowed loopback `Host` header values (`127.0.0.1`, `localhost`, `::1`).
///
/// Shared between the HTTP host guard and `cryohub setup`'s `public_hosts`
/// builder so non-default loopback aliases such as `127.0.0.2` are never
/// dropped by setup while rejected by the guard (Round 57 P3-6).
pub fn is_implicit_loopback_host(host: &str) -> bool {
    let norm = normalize_host(host);
    LOOPBACK_HOSTS.iter().any(|h| *h == norm)
}

/// Wrap `router` with the host guard, the CSRF guard, and the response
/// headers every answer carries. `configured_hosts` are the host
/// names from `HubConfig` — the bind host (so non-default binds keep working)
/// plus `public_hosts` (so a reverse proxy may forward the public hostname
/// rather than rewriting it to loopback).
pub fn apply(router: Router, configured_hosts: Vec<String>) -> Router {
    let allowed = Arc::new(build_allowlist(configured_hosts));
    router
        .layer(axum::middleware::from_fn(
            move |req: Request, next: Next| {
                let allowed = allowed.clone();
                async move { guard(&allowed, req, next).await }
            },
        ))
        // Outermost, so the guard's own 403s carry the headers too: "every
        // response" has no exception for the ones security writes itself.
        .layer(axum::middleware::from_fn(response_headers))
}

/// Headers every response carries: no MIME sniffing (a chamber attachment or
/// a mistyped asset must never be reinterpreted as HTML) and no referrer (the
/// console's URLs may carry chamber ids that need not leak to linked hosts).
async fn response_headers(req: Request, next: Next) -> Response {
    let mut resp = next.run(req).await;
    let h = resp.headers_mut();
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        header::HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        header::HeaderValue::from_static("no-referrer"),
    );
    resp
}

/// Build the set of allowed host-parts: loopback plus the configured hosts.
fn build_allowlist(configured_hosts: Vec<String>) -> Vec<String> {
    let mut allowed: Vec<String> = LOOPBACK_HOSTS.iter().map(|h| h.to_string()).collect();
    for host in configured_hosts {
        let norm = normalize_host(&host);
        if !norm.is_empty() && !allowed.contains(&norm) {
            allowed.push(norm);
        }
    }
    allowed
}

async fn guard(allowed: &[String], req: Request, next: Next) -> Response {
    // Only browser requests carry a host: the `Host` header (HTTP/1.1) or the
    // `:authority` (HTTP/2). A request with neither comes from a local
    // non-browser client (curl, scripts, the oneshot test harness) and is
    // neither a DNS-rebinding nor a CSRF vector — a browser can never *omit*
    // the host — so it passes through. Any request that names a host is treated
    // as browser-originated and must clear both guards.
    if let Some(host) = request_host(&req) {
        if !host_is_allowed(host, allowed) {
            if req.uri().path().ends_with("/voice") {
                eprintln!("[voice:security] rejected 403: host {host:?} not in allowlist");
            }
            return StatusCode::FORBIDDEN.into_response();
        }
        if is_state_changing(req.method()) && !csrf_ok(&req) {
            if req.uri().path().contains("/voice") {
                eprintln!(
                    "[voice:security] rejected 403: CSRF check failed for {} {}",
                    req.method(),
                    req.uri().path()
                );
            }
            return StatusCode::FORBIDDEN.into_response();
        }
    }
    next.run(req).await
}

/// The host the request targets: the `Host` header (HTTP/1.1) or, failing that,
/// the URI authority (HTTP/2 / absolute-form). `None` means the request carried
/// no host at all.
fn request_host(req: &Request) -> Option<&str> {
    req.headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(host_part)
        .or_else(|| req.uri().host())
}

fn host_is_allowed(host: &str, allowed: &[String]) -> bool {
    let norm = normalize_host(host);
    allowed.iter().any(|a| a == &norm)
}

fn is_state_changing(method: &Method) -> bool {
    !matches!(*method, Method::GET | Method::HEAD)
}

/// A request passes the CSRF check if it carries the custom `X-Cryo-CSRF`
/// header (which a cross-origin simple request cannot set) or a
/// `Sec-Fetch-Site` the browser marks as same-origin / direct navigation.
fn csrf_ok(req: &Request) -> bool {
    let headers = req.headers();
    if headers.contains_key("x-cryo-csrf") {
        return true;
    }
    match headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) {
        Some(site) => matches!(site, "same-origin" | "none"),
        None => false,
    }
}

/// Strip the `:port` (and any IPv6 brackets) from a `Host` header value.
fn host_part(value: &str) -> &str {
    let value = value.trim();
    if let Some(rest) = value.strip_prefix('[') {
        // Bracketed IPv6 literal: `[::1]` or `[::1]:8765`.
        return match rest.find(']') {
            Some(end) => &rest[..end],
            None => rest,
        };
    }
    // An unbracketed IPv6 literal (more than one colon) carries no port suffix.
    if value.matches(':').count() > 1 {
        return value;
    }
    match value.split_once(':') {
        Some((host, _)) => host,
        None => value,
    }
}

/// Format an IPv6 address per the WHATWG URL IPv6 serializer (pure 16-bit hex
/// pieces without dotted-quad IPv4-mapped syntax) so `[::ffff:192.0.2.10]`
/// canonicalizes to `::ffff:c000:20a`, matching browsers' `Host` header.
pub(crate) fn format_ipv6_whatwg(ip: std::net::Ipv6Addr) -> String {
    let segs = ip.segments();
    let mut best_start = 8usize;
    let mut best_len = 0usize;
    let mut i = 0;
    while i < 8 {
        if segs[i] == 0 {
            let start = i;
            while i < 8 && segs[i] == 0 {
                i += 1;
            }
            let len = i - start;
            if len >= 2 && len > best_len {
                best_start = start;
                best_len = len;
            }
        } else {
            i += 1;
        }
    }
    let mut out = String::new();
    let mut idx = 0;
    while idx < 8 {
        if best_len >= 2 && idx == best_start {
            out.push_str("::");
            idx += best_len;
            continue;
        }
        if idx > 0 && !(best_len >= 2 && idx == best_start + best_len) {
            out.push(':');
        }
        use std::fmt::Write;
        let _ = write!(out, "{:x}", segs[idx]);
        idx += 1;
    }
    out
}

/// Lowercase, strip IPv6 brackets, and apply WHATWG IPv6 canonicalization so
/// `[::1]`, `::1`, `[::ffff:192.0.2.10]`, and `::ffff:c000:20a` compare equal.
pub(crate) fn normalize_host(host: &str) -> String {
    let inner = host.trim().trim_start_matches('[').trim_end_matches(']');
    if let Ok(v6) = inner.parse::<std::net::Ipv6Addr>() {
        return format_ipv6_whatwg(v6);
    }
    inner.to_ascii_lowercase()
}

#[cfg(test)]
#[path = "../unit_tests/hub/security.rs"]
mod tests;
