//! Local and remote HTTP/HTTPS readiness probes (credential-free HMAC
//! challenge-response), `--public-url` parsing, `public_hosts` normalization,
//! admin link builders, and terminal QR rendering.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use qrcode::render::unicode::Dense1x2;
use qrcode::{EcLevel, QrCode};

use crate::hub::auth::{
    verify_setup_challenge_proof, SETUP_CHALLENGE_HEADER, SETUP_PID_HEADER, SETUP_PROOF_HEADER,
};
use crate::hub::config::is_loopback_host;
use crate::hub::security::format_ipv6_whatwg;
use crate::process::mutation_cancel;

/// Validated remote URL and canonical lowercase hostname for `public_hosts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedPublicUrl {
    pub url: String,
    pub host: String,
    pub is_https: bool,
}

/// Result of probing an explicit remote HTTPS origin (`/` and `/api/whoami`),
/// separating cryptographic forwarding proof from full credential eligibility.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteOriginProbe {
    /// True as soon as `/` proves (via path-bound HMAC + managed PID) that the
    /// remote origin forwards to THIS Cryohub process — even if security
    /// headers were stripped by a proxy, status != 200, or `/api/whoami` later
    /// fails or is interrupted by a cancellation signal.
    pub forwarding_observed: bool,
    /// `Ok(())` when BOTH `/` (200) and `/api/whoami` (401) passed full HMAC,
    /// PID, and security-header verification.
    pub verification: std::result::Result<(), String>,
}

/// True when the local bind host connects via loopback (including wildcard
/// binds `0.0.0.0` / `::` / expanded `0:0:0:0:0:0:0:0`, which
/// [`format_local_url`] connects via loopback) (Round 33 P3-5).
pub fn local_connect_is_loopback(host: &str) -> bool {
    let trimmed = host.trim();
    let unbracketed = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    unbracketed.is_empty()
        || unbracketed
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_unspecified() || ip.is_loopback())
        || is_loopback_host(unbracketed)
}

pub(super) fn is_allowed_probe_host(host: &str) -> bool {
    let trimmed = host.trim();
    let unbracketed = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    local_connect_is_loopback(unbracketed) || unbracketed.parse::<IpAddr>().is_ok()
}

/// Validate that a configured `cryohub.toml` `host` matches BOTH actual
/// `tokio::net::lookup_host((host, port))` bind syntax AND our IP/localhost
/// probe policy (rejecting DNS names, empty strings, whitespace-padded strings,
/// and bracketed literals that `lookup_host` rejects) (Round 31 P3-1).
pub(super) fn is_valid_setup_bind_host(host: &str) -> bool {
    !host.is_empty()
        && host == host.trim()
        && (host.eq_ignore_ascii_case("localhost") || host.parse::<IpAddr>().is_ok())
}

fn concrete_probe_hosts(host: &str) -> Vec<String> {
    let trimmed = host.trim();
    let unbracketed = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    if unbracketed.is_empty() {
        return vec!["127.0.0.1".to_string()];
    }
    if unbracketed.eq_ignore_ascii_case("localhost") {
        return vec!["127.0.0.1".to_string(), "::1".to_string()];
    }
    match unbracketed.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) if v4.is_unspecified() => vec!["127.0.0.1".to_string()],
        Ok(IpAddr::V4(v4)) => vec![v4.to_string()],
        Ok(IpAddr::V6(v6)) if v6.is_unspecified() => vec!["::1".to_string()],
        Ok(IpAddr::V6(v6)) => vec![format_ipv6_whatwg(v6)],
        Err(_) => vec![unbracketed.to_string()],
    }
}

/// Format `http://<host>:<port>` with brackets around IPv6 literals and a
/// connectable concrete loopback IP for wildcard/localhost binds.
pub fn format_local_url(host: &str, port: u16) -> String {
    let trimmed = host.trim();
    let unbracketed = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    let display_host = if unbracketed.is_empty() || unbracketed.eq_ignore_ascii_case("localhost") {
        "127.0.0.1".to_string()
    } else {
        match unbracketed.parse::<IpAddr>() {
            Ok(IpAddr::V4(v4)) if v4.is_unspecified() => "127.0.0.1".to_string(),
            Ok(IpAddr::V4(v4)) => v4.to_string(),
            Ok(IpAddr::V6(v6)) if v6.is_unspecified() => "::1".to_string(),
            Ok(IpAddr::V6(v6)) => format_ipv6_whatwg(v6),
            Err(_) => unbracketed.to_string(),
        }
    };
    if display_host.contains(':') {
        format!("http://[{display_host}]:{port}")
    } else {
        format!("http://{display_host}:{port}")
    }
}

/// Format an unprobed display URL (`cryohub start` / `cryohub status`) for a
/// configured bind `host` and `port`: brackets IPv6 literals and converts
/// wildcard binds (`0.0.0.0` / `::`) to loopback while preserving `localhost`
/// verbatim so an IPv6-only or IPv6-first `localhost` listener is not
/// misreported as `127.0.0.1` (Round 63 P3-2).
pub fn format_display_url(host: &str, port: u16) -> String {
    let trimmed = host.trim();
    let unbracketed = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    if unbracketed.eq_ignore_ascii_case("localhost") {
        return format!("http://localhost:{port}");
    }
    format_local_url(host, port)
}

fn validate_ascii_hostname(host: &str) -> Result<String> {
    if let Ok(v4) = host.parse::<Ipv4Addr>() {
        return Ok(v4.to_string());
    }
    let trimmed = host.trim_end_matches('.');
    if trimmed.is_empty() || trimmed.len() > 253 {
        bail!("--public-url has an invalid hostname '{host}'");
    }
    if !trimmed.is_ascii() {
        bail!(
            "--public-url hostname must be ASCII (use Punycode for internationalized domains): '{host}'"
        );
    }
    for label in trimmed.split('.') {
        if label.is_empty() || label.len() > 63 {
            bail!("--public-url has an invalid hostname label in '{host}'");
        }
        if label.starts_with('-') || label.ends_with('-') {
            bail!("--public-url hostname labels must not start or end with '-': '{host}'");
        }
        if !label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            bail!("--public-url hostname contains invalid characters: '{host}'");
        }
    }
    let last_label = trimmed.rsplit('.').next().unwrap_or("");
    let ends_in_number = !last_label.is_empty()
        && (last_label.bytes().all(|b| b.is_ascii_digit())
            || last_label
                .strip_prefix("0x")
                .or_else(|| last_label.strip_prefix("0X"))
                .is_some_and(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit())));
    if ends_in_number {
        bail!(
            "--public-url has an ambiguous or invalid numeric host '{host}'; \
             use a standard dotted-quad IPv4 address (e.g. 192.168.1.10) or DNS hostname"
        );
    }
    Ok(trimmed.to_ascii_lowercase())
}

fn parse_authority(rest: &str) -> Result<(String, Option<u16>)> {
    if let Some(after_open) = rest.strip_prefix('[') {
        let close = after_open
            .find(']')
            .context("--public-url has an unclosed IPv6 bracket")?;
        let ipv6_str = &after_open[..close];
        let ipv6: Ipv6Addr = ipv6_str
            .parse()
            .with_context(|| format!("--public-url has an invalid IPv6 address '{ipv6_str}'"))?;
        let trailing = &after_open[close + 1..];
        let port = if trailing.is_empty() {
            None
        } else if let Some(p) = trailing.strip_prefix(':') {
            let parsed = p
                .parse::<u16>()
                .context("--public-url has an invalid port")?;
            if parsed == 0 {
                bail!("--public-url port must be between 1 and 65535");
            }
            Some(parsed)
        } else {
            bail!("--public-url has unexpected characters after IPv6 address");
        };
        return Ok((format_ipv6_whatwg(ipv6), port));
    }

    if let Some((h, p)) = rest.rsplit_once(':') {
        if h.contains(':') {
            bail!(
                "--public-url IPv6 literals must be enclosed in brackets, e.g. https://[::1]:8765"
            );
        }
        let parsed = p
            .parse::<u16>()
            .context("--public-url has an invalid port")?;
        if parsed == 0 {
            bail!("--public-url port must be between 1 and 65535");
        }
        return Ok((validate_ascii_hostname(h)?, Some(parsed)));
    }

    Ok((validate_ascii_hostname(rest)?, None))
}

/// Parse a user-supplied `--public-url` value (full `https://...` / `http://...`
/// origin or bare ASCII hostname such as `agents.example.com`).
pub fn parse_public_url(raw: &str) -> Result<ParsedPublicUrl> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("--public-url cannot be empty");
    }
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        bail!("--public-url must not contain whitespace or control characters");
    }
    if trimmed.contains('\\') {
        bail!("--public-url must not contain backslashes");
    }
    if trimmed.contains('#') || trimmed.contains('?') {
        bail!("--public-url must be a hub base URL without query parameters or fragments");
    }
    if trimmed.contains('@') {
        bail!("--public-url must not include user credentials");
    }

    let (scheme, rest) = if let Some(idx) = trimmed.find("://") {
        let s = trimmed[..idx].to_ascii_lowercase();
        if s != "https" && s != "http" {
            bail!("--public-url must use http:// or https://");
        }
        (s, &trimmed[idx + 3..])
    } else {
        ("https".to_string(), trimmed)
    };

    let rest = rest.trim_end_matches('/');
    if rest.is_empty() {
        bail!("--public-url is missing a host");
    }
    if rest.contains('/') {
        bail!("--public-url must be an origin without a path");
    }

    let (canonical_host, port_opt) = parse_authority(rest)?;

    let host_for_url = if canonical_host.contains(':') {
        format!("[{canonical_host}]")
    } else {
        canonical_host.clone()
    };
    let omit_port = matches!(
        (scheme.as_str(), port_opt),
        ("https", Some(443)) | ("http", Some(80)) | (_, None)
    );
    let url = if omit_port {
        format!("{scheme}://{host_for_url}")
    } else {
        format!("{scheme}://{host_for_url}:{}", port_opt.unwrap())
    };

    Ok(ParsedPublicUrl {
        url,
        host: canonical_host,
        is_https: scheme == "https",
    })
}

/// Add a normalized non-loopback hostname to `public_hosts` if absent.
/// Returns `true` if `public_hosts` was modified.
pub fn add_public_host(public_hosts: &mut Vec<String>, host: &str) -> bool {
    let trimmed = host
        .trim()
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host.trim())
        .trim_end_matches('.');
    let norm = if let Ok(v6) = trimmed.parse::<Ipv6Addr>() {
        format_ipv6_whatwg(v6)
    } else {
        trimmed.to_ascii_lowercase()
    };
    if norm.is_empty() || crate::hub::security::is_implicit_loopback_host(&norm) {
        return false;
    }
    if public_hosts
        .iter()
        .any(|existing| crate::hub::security::normalize_host(existing) == norm)
    {
        return false;
    }
    public_hosts.push(norm);
    true
}

/// Verify ONLY cryptographic process identity (PID + path-bound HMAC proof).
/// Separating this from security-header validation ensures that a reverse proxy
/// which strips security headers still yields `forwarding_observed = true`.
fn verify_challenge_hmac(
    resp: &ureq::http::Response<ureq::Body>,
    owner_token: &str,
    expected_path: &str,
    nonce: &str,
    expected_pid: Option<u32>,
) -> std::result::Result<u32, String> {
    let pid = resp
        .headers()
        .get(SETUP_PID_HEADER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|&p| p > 0)
        .ok_or_else(|| "missing Cryohub process identity header".to_string())?;
    if let Some(want) = expected_pid {
        if pid != want {
            return Err(format!(
                "HTTP listener belongs to PID {pid}, not the newly managed OS service PID {want} \
                 (stop any foreground `cryohub start --foreground` holding this port)"
            ));
        }
    }
    let proof_hdr = resp
        .headers()
        .get(SETUP_PROOF_HEADER)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| "missing Cryohub HMAC proof header".to_string())?;
    if !verify_setup_challenge_proof(owner_token, pid, expected_path, nonce, proof_hdr) {
        return Err(format!(
            "HMAC proof for '{expected_path}' did not match this hub's owner token"
        ));
    }
    Ok(pid)
}

/// Verify mandatory Cryohub security response headers required before issuing
/// admin links or QR codes.
fn verify_security_headers(
    resp: &ureq::http::Response<ureq::Body>,
) -> std::result::Result<(), String> {
    let nosniff = resp
        .headers()
        .get("x-content-type-options")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("nosniff"));
    let no_ref = resp
        .headers()
        .get("referrer-policy")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("no-referrer"));
    if !nosniff || !no_ref {
        return Err("missing Cryohub security headers".into());
    }
    Ok(())
}

fn verify_challenge_response(
    resp: &ureq::http::Response<ureq::Body>,
    owner_token: &str,
    expected_path: &str,
    nonce: &str,
    expected_pid: Option<u32>,
) -> std::result::Result<u32, String> {
    let pid = verify_challenge_hmac(resp, owner_token, expected_path, nonce, expected_pid)?;
    verify_security_headers(resp)?;
    Ok(pid)
}

/// Verify directly (without proxy, redirects, or transmitting the owner token)
/// that our exact managed public-mode Cryohub process is listening on a
/// concrete IP derived from `connect_host:port`, and return that verified URL.
pub fn verify_hub_ready_http(
    connect_host: &str,
    port: u16,
    owner_token: &str,
    expected_host_header: Option<&str>,
    expected_pid: Option<u32>,
) -> Result<String> {
    verify_hub_ready_http_with_retry(
        connect_host,
        port,
        owner_token,
        expected_host_header,
        expected_pid,
        12,
        Duration::from_millis(250),
    )
}

pub(crate) fn verify_hub_ready_http_with_retry(
    connect_host: &str,
    port: u16,
    owner_token: &str,
    expected_host_header: Option<&str>,
    expected_pid: Option<u32>,
    max_attempts: usize,
    retry_delay: Duration,
) -> Result<String> {
    verify_hub_ready_http_with_check(
        connect_host,
        port,
        owner_token,
        expected_host_header,
        expected_pid,
        max_attempts,
        retry_delay,
        || Ok(()),
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn verify_hub_ready_http_with_check(
    connect_host: &str,
    port: u16,
    owner_token: &str,
    expected_host_header: Option<&str>,
    expected_pid: Option<u32>,
    max_attempts: usize,
    retry_delay: Duration,
    mut check_service: impl FnMut() -> Result<()>,
) -> Result<String> {
    let max_attempts = max_attempts.max(1);
    if !is_allowed_probe_host(connect_host) {
        bail!(
            "Refusing to probe non-IP bind host '{connect_host}'. \
             Bind Cryohub to 127.0.0.1 (or a local IP literal)."
        );
    }

    let candidates = concrete_probe_hosts(connect_host);
    let agent = ureq::Agent::new_with_config(
        ureq::config::Config::builder()
            .proxy(None)
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(2)))
            .build(),
    );

    let formatted_host = expected_host_header.map(|h| {
        if h.contains(':') && !h.starts_with('[') {
            format!("[{h}]")
        } else {
            h.to_string()
        }
    });

    let mut last_err: Option<String> = None;
    for attempt in 0..max_attempts {
        if mutation_cancel::is_forward_cancelled() {
            bail!(
                "Setup interrupted by {}; rolling back changes.",
                mutation_cancel::signal_name()
            );
        }
        for cand_host in &candidates {
            let base = format_local_url(cand_host, port);
            let root_url = format!("{base}/");
            let chambers_url = format!("{base}/api/chambers");
            let nonce = uuid::Uuid::new_v4().simple().to_string();

            let mut root_req = agent.get(&root_url).header(SETUP_CHALLENGE_HEADER, &nonce);
            if let Some(ref h) = formatted_host {
                root_req = root_req.header("Host", h);
            }

            match root_req.call() {
                Ok(root_resp) => {
                    let code = root_resp.status().as_u16();
                    if code == 403 {
                        if let Some(h) = expected_host_header {
                            last_err = Some(format!(
                                "Cryohub rejected Host header '{h}' with HTTP 403. \
                                 Confirm `public_hosts` in cryohub.toml and restart Cryohub."
                            ));
                            continue;
                        }
                    }

                    if let Err(reason) = verify_challenge_response(
                        &root_resp,
                        owner_token,
                        "/",
                        &nonce,
                        expected_pid,
                    ) {
                        last_err = Some(format!(
                            "Service listening at {base} did not prove it is this managed public-mode Cryohub process \
                             (HTTP {code}: {reason})"
                        ));
                        continue;
                    }

                    if code == 503 {
                        bail!(
                            "Cryohub is running at {base}, but the Agent Console is unavailable (HTTP 503 on `/`). \
                             Build the embedded console (`make console-build`) or verify `console_dir` in cryohub.toml."
                        );
                    }
                    if code != 200 {
                        bail!(
                            "Cryohub root endpoint GET {root_url} returned HTTP {code} instead of 200 OK."
                        );
                    }

                    let whoami_url = format!("{base}/api/whoami");
                    let whoami_nonce = uuid::Uuid::new_v4().simple().to_string();
                    let mut whoami_req = agent
                        .get(&whoami_url)
                        .header(SETUP_CHALLENGE_HEADER, &whoami_nonce);
                    if let Some(ref h) = formatted_host {
                        whoami_req = whoami_req.header("Host", h);
                    }
                    let whoami_resp = whoami_req
                        .call()
                        .with_context(|| format!("GET {whoami_url} failed"))?;
                    let whoami_code = whoami_resp.status().as_u16();
                    if whoami_code != 401 {
                        bail!(
                            "Refusing to continue: GET {whoami_url} returned HTTP {whoami_code} instead of 401 Unauthorized."
                        );
                    }
                    if let Err(reason) = verify_challenge_response(
                        &whoami_resp,
                        owner_token,
                        "/api/whoami",
                        &whoami_nonce,
                        expected_pid,
                    ) {
                        bail!(
                            "Refusing to continue: GET {whoami_url} did not prove it routes to this Cryohub process ({reason})."
                        );
                    }

                    let mut api_req = agent.get(&chambers_url);
                    if let Some(ref h) = formatted_host {
                        api_req = api_req.header("Host", h);
                    }
                    let api_resp = api_req
                        .call()
                        .with_context(|| format!("GET {chambers_url} failed"))?;
                    let api_code = api_resp.status().as_u16();
                    if api_code != 401 {
                        bail!(
                            "Refusing to continue: GET {chambers_url} returned HTTP {api_code} instead of 401 Unauthorized."
                        );
                    }

                    // Re-check managed service state BEFORE declaring readiness
                    // so a service that entered shutdown (`deactivating`) during
                    // the successful HTTP probes is never reported ready
                    // (Round 62 P2-4).
                    check_service()?;
                    return Ok(base);
                }
                Err(e) => {
                    last_err = Some(e.to_string());
                }
            }
        }
        check_service()?;
        if attempt + 1 < max_attempts {
            std::thread::sleep(retry_delay);
        }
    }
    bail!(
        "Cryohub did not become ready on {connect_host}:{port} ({}). Check `cryohub status` and the service log.",
        last_err.unwrap_or_else(|| "no response".to_string())
    )
}

/// Verify an explicit remote HTTPS origin (`--public-url https://...`) routes
/// BOTH `/` (HTTP 200) and `/api/whoami` (HTTP 401) to THIS exact Cryohub
/// process using credential-free, path-bound HMAC challenges, returning
/// cryptographic forwarding evidence even if security headers were stripped or
/// `/api/whoami` fails or is interrupted.
pub fn verify_remote_origin_http_detailed(
    origin_url: &str,
    owner_token: &str,
    expected_pid: Option<u32>,
) -> RemoteOriginProbe {
    let clean = origin_url.trim_end_matches('/');
    if !clean.starts_with("https://") {
        return RemoteOriginProbe {
            forwarding_observed: false,
            verification: Err(format!(
                "Refusing remote origin probe on non-HTTPS URL '{clean}'"
            )),
        };
    }
    verify_origin_routes_http_detailed(clean, owner_token, expected_pid)
}

/// Verify an explicit remote HTTPS origin (`--public-url https://...`) routes
/// BOTH `/` (HTTP 200) and `/api/whoami` (HTTP 401) to THIS exact Cryohub
/// process using credential-free, path-bound HMAC challenges before emitting
/// owner links or QR codes.
pub fn verify_remote_origin_http(
    origin_url: &str,
    owner_token: &str,
    expected_pid: Option<u32>,
) -> Result<()> {
    verify_remote_origin_http_detailed(origin_url, owner_token, expected_pid)
        .verification
        .map_err(anyhow::Error::msg)
}

pub(crate) fn verify_origin_routes_http_detailed(
    clean_origin: &str,
    owner_token: &str,
    expected_pid: Option<u32>,
) -> RemoteOriginProbe {
    let root_url = format!("{clean_origin}/");
    let whoami_url = format!("{clean_origin}/api/whoami");
    let agent = ureq::Agent::new_with_config(
        ureq::config::Config::builder()
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(5)))
            .build(),
    );

    // 1. Verify Console entry `/` proves cryptographic routing to this exact
    //    Cryohub process FIRST (before checking security headers or status).
    if mutation_cancel::is_forward_cancelled() {
        return RemoteOriginProbe {
            forwarding_observed: false,
            verification: Err(format!(
                "Remote origin verification interrupted by {}.",
                mutation_cancel::signal_name()
            )),
        };
    }
    let root_nonce = uuid::Uuid::new_v4().simple().to_string();
    let root_resp = match agent
        .get(&root_url)
        .header(SETUP_CHALLENGE_HEADER, &root_nonce)
        .call()
    {
        Ok(r) => r,
        Err(e) => {
            return RemoteOriginProbe {
                forwarding_observed: false,
                verification: Err(format!("GET {root_url} failed: {e}")),
            };
        }
    };
    let root_code = root_resp.status().as_u16();
    let root_pid = match verify_challenge_hmac(
        &root_resp,
        owner_token,
        "/",
        &root_nonce,
        expected_pid,
    ) {
        Ok(pid) => pid,
        Err(reason) => {
            return RemoteOriginProbe {
                forwarding_observed: false,
                verification: Err(format!(
                    "{root_url} did not prove it routes to this Cryohub instance (HTTP {root_code}: {reason})"
                )),
            };
        }
    };
    // Root response cryptographically proved (PID + path-bound HMAC) that this
    // external origin forwards to THIS Cryohub process. Keep
    // `forwarding_observed = true` for EVERY subsequent failure/cancellation!
    if let Err(reason) = verify_security_headers(&root_resp) {
        return RemoteOriginProbe {
            forwarding_observed: true,
            verification: Err(format!(
                "{root_url} reached this Cryohub instance but failed security check (HTTP {root_code}: {reason})"
            )),
        };
    }
    if root_code != 200 {
        return RemoteOriginProbe {
            forwarding_observed: true,
            verification: Err(format!(
                "{root_url} returned HTTP {root_code} instead of 200 OK"
            )),
        };
    }

    // 2. Verify `/api/whoami` (where the Console sends the owner bearer token)
    //    also routes to the exact same Cryohub process and returns 401 without auth.
    if mutation_cancel::is_forward_cancelled() {
        return RemoteOriginProbe {
            forwarding_observed: true,
            verification: Err(format!(
                "Remote origin verification interrupted by {}.",
                mutation_cancel::signal_name()
            )),
        };
    }
    let whoami_nonce = uuid::Uuid::new_v4().simple().to_string();
    let whoami_resp = match agent
        .get(&whoami_url)
        .header(SETUP_CHALLENGE_HEADER, &whoami_nonce)
        .call()
    {
        Ok(r) => r,
        Err(e) => {
            return RemoteOriginProbe {
                forwarding_observed: true,
                verification: Err(format!("GET {whoami_url} failed: {e}")),
            };
        }
    };
    let whoami_code = whoami_resp.status().as_u16();
    if whoami_code != 401 {
        return RemoteOriginProbe {
            forwarding_observed: true,
            verification: Err(format!(
                "{whoami_url} returned HTTP {whoami_code} instead of 401 Unauthorized"
            )),
        };
    }
    if let Err(reason) = verify_challenge_response(
        &whoami_resp,
        owner_token,
        "/api/whoami",
        &whoami_nonce,
        Some(expected_pid.unwrap_or(root_pid)),
    ) {
        return RemoteOriginProbe {
            forwarding_observed: true,
            verification: Err(format!(
                "{whoami_url} did not prove it routes to this same Cryohub process ({reason})"
            )),
        };
    }

    RemoteOriginProbe {
        forwarding_observed: true,
        verification: Ok(()),
    }
}

#[cfg(test)]
pub(crate) fn verify_origin_routes_http(
    clean_origin: &str,
    owner_token: &str,
    expected_pid: Option<u32>,
) -> Result<()> {
    verify_origin_routes_http_detailed(clean_origin, owner_token, expected_pid)
        .verification
        .map_err(anyhow::Error::msg)
}

/// Build the browser / universal admin link (`<base>/#invite=<token>`).
pub fn browser_admin_link(base_url: &str, token: &str) -> String {
    format!("{}/#invite={token}", base_url.trim_end_matches('/'))
}

/// Build the native app deep link (`cryochamber://add?hub=...#invite=<token>`).
/// Mirrors `appAccessLink` in `console/src/lib/appBoot.ts`.
pub fn native_app_link(base_url: &str, token: &str) -> String {
    let clean = base_url.trim_end_matches('/');
    format!(
        "cryochamber://add?hub={}#invite={token}",
        urlencoding::encode(clean)
    )
}

/// Render a compact Unicode half-block QR code suitable for terminals.
pub fn render_terminal_qr(payload: &str) -> Result<String> {
    let code = QrCode::with_error_correction_level(payload.as_bytes(), EcLevel::L)
        .context("Failed to encode QR code")?;
    let rendered = code.render::<Dense1x2>().quiet_zone(true).build();
    Ok(rendered)
}
