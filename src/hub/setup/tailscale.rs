//! Tailscale node identity, Serve/Funnel/TCPForward/Services JSON inspection,
//! bind reachability helpers, and shell-safe / control-sanitized recovery hints.

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;

/// Active Tailscale node identity (profile-specific node ID + MagicDNS name) so
/// profile switches between confirmation and mutation/rollback are detected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TailscaleIdentity {
    pub node_id: String,
    pub dns_name: String,
}

/// Parsed state of `tailscale serve status --json` for a target port on a node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TailscaleServeState {
    /// Exclusively serving `http://127.0.0.1:<port>` at `/` on `dns_name` over
    /// private background HTTPS (no shadowing sub-path, cross-host listener, or
    /// foreground handlers, and no Funnel exposing this port).
    AlreadyServing { url: String, host: String },
    /// Safe to configure `tailscale serve --bg <port>` on `dns_name:443`.
    Available,
    /// Existing route/mode conflicts with exclusive private HTTPS Serve (refuse overwrite).
    Conflict(String),
    /// Could not read or parse `tailscale serve status --json` (fail closed).
    Unknown(String),
}

/// Result of checking Tailscale's running status/identity, distinguishing a
/// confirmed absent/stopped daemon (`Unavailable`) from an inspection error
/// (`Uncertain`) so rollback fails closed on timeouts or malformed status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TailscaleIdentityLookup {
    /// Tailscale is installed, running, and signed in with this node identity.
    Available(TailscaleIdentity),
    /// Tailscale is positively confirmed absent, stopped, or logged out.
    Unavailable,
    /// Status inspection failed (timeout, transport error, unexpected exit, or
    /// malformed JSON) — continued forwarding exposure cannot be ruled out.
    Uncertain(String),
}

/// Scope of an observed Tailscale forwarding route.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ForwardingScope {
    Background,
    Foreground,
    Service(String),
}

/// Protocol of an observed Tailscale forwarding route.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum ForwardingProtocol {
    Https,
    Http,
    Tcp,
    /// Web route whose TCP listener protocol (HTTP vs HTTPS) could not be
    /// proven from `TCP` entries in `tailscale serve status --json`.
    UnknownWeb,
}

/// Replace ASCII/Unicode control characters (including ANSI ESC and CR/LF) with
/// `?` so untrusted strings from Tailscale Serve configs can never spoof
/// terminal output or inject multiline text.
pub(crate) fn sanitize_terminal_text(raw: &str) -> String {
    raw.chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

/// Sanitize control characters and POSIX single-quote dynamic CLI arguments
/// containing whitespace or shell metacharacters so copy-paste recovery commands
/// are always safe and unambiguous.
pub(crate) fn shell_quote_arg(raw: &str) -> String {
    let clean = sanitize_terminal_text(raw);
    let safe_bare = !clean.is_empty()
        && clean.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'/' | b'.' | b'_' | b'-' | b':' | b'@' | b'%' | b'+' | b','
                )
        });
    if safe_bare {
        clean
    } else {
        let mut quoted = String::with_capacity(clean.len() + 2);
        quoted.push('\'');
        for ch in clean.chars() {
            if ch == '\'' {
                quoted.push_str("'\\''");
            } else {
                quoted.push(ch);
            }
        }
        quoted.push('\'');
        quoted
    }
}

/// Structured description of a Tailscale forwarding route targeting Cryohub,
/// retaining scope, protocol, host, port, mount path, shared-port status, and
/// hostname ownership so recovery instructions are accurate, shell-safe, and
/// never recommend wiping unrelated handlers or shared TCP listeners.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ForwardingRoute {
    pub scope: ForwardingScope,
    pub protocol: ForwardingProtocol,
    pub host: String,
    pub port: String,
    pub mount_path: Option<String>,
    pub shared_port: bool,
    /// True when multiple distinct Web hostnames share this TCP port (removing
    /// the last handler on one hostname deletes the shared TCP listener).
    pub shared_host_port: bool,
    /// True when this Background Web route is bound to a hostname other than
    /// the active node's `dns_name` (`tailscale serve ... off` only targets the
    /// active hostname).
    pub foreign_host: bool,
    pub funnel: bool,
    /// True when listener exclusivity/ownership could not be confirmed by the
    /// latest inspection (e.g. historical observation superseded by a conflict,
    /// profile switch, or inspection failure) so destructive `--https=<port> off`
    /// commands must NEVER be emitted.
    pub exclusivity_unconfirmed: bool,
}

impl ForwardingRoute {
    pub fn background_https(host: impl Into<String>, port: impl Into<String>) -> Self {
        Self {
            scope: ForwardingScope::Background,
            protocol: ForwardingProtocol::Https,
            host: host.into(),
            port: port.into(),
            mount_path: Some("/".to_string()),
            shared_port: false,
            shared_host_port: false,
            foreign_host: false,
            funnel: false,
            exclusivity_unconfirmed: false,
        }
    }

    pub fn display_label(&self) -> String {
        let host = sanitize_terminal_text(&self.host);
        let port = sanitize_terminal_text(&self.port);
        let mount = self.mount_path.as_deref().map(sanitize_terminal_text);
        let endpoint = match self.protocol {
            ForwardingProtocol::Https => {
                let base = if port == "443" {
                    format!("https://{host}")
                } else {
                    format!("https://{host}:{port}")
                };
                match mount.as_deref() {
                    Some("/") | None => base,
                    Some(p) => format!("{base}{p}"),
                }
            }
            ForwardingProtocol::Http => {
                let base = if port == "80" {
                    format!("http://{host}")
                } else {
                    format!("http://{host}:{port}")
                };
                match mount.as_deref() {
                    Some("/") | None => base,
                    Some(p) => format!("{base}{p}"),
                }
            }
            ForwardingProtocol::Tcp => format!("tcp://{host}:{port}"),
            ForwardingProtocol::UnknownWeb => {
                let base = format!("web://{host}:{port}");
                match mount.as_deref() {
                    Some("/") | None => base,
                    Some(p) => format!("{base}{p}"),
                }
            }
        };
        let scoped = match &self.scope {
            ForwardingScope::Background => endpoint,
            ForwardingScope::Foreground => format!("foreground {endpoint}"),
            ForwardingScope::Service(svc) => {
                let safe_svc = sanitize_terminal_text(svc);
                format!("service {safe_svc} ({endpoint})")
            }
        };
        if self.funnel {
            format!("{scoped} [Funnel]")
        } else {
            scoped
        }
    }

    pub fn removal_hint(&self) -> String {
        let label = self.display_label();
        let q_port = shell_quote_arg(&self.port);
        let raw_path = self.mount_path.as_deref().unwrap_or("/");
        let q_path = shell_quote_arg(raw_path);
        match &self.scope {
            ForwardingScope::Foreground => {
                format!("stop the active foreground `tailscale serve` session forwarding {label}")
            }
            ForwardingScope::Background => {
                if self.foreign_host {
                    return format!(
                        "inspect `tailscale serve status` and remove route {label} \
                         (bound to a different hostname than this node; `tailscale serve ... off` only targets the current hostname)"
                    );
                }
                if self.shared_host_port {
                    return format!(
                        "inspect `tailscale serve status` before removing {label} \
                         (port {q_port} is shared across multiple hostnames; removing the last handler on this hostname can remove the shared TCP listener)"
                    );
                }
                if self.exclusivity_unconfirmed {
                    return format!(
                        "inspect `tailscale serve status` before removing {label} \
                         (current listener ownership/exclusivity on port {q_port} could not be confirmed; do not remove port {q_port} if it belongs to or is shared with another service)"
                    );
                }
                match self.protocol {
                    ForwardingProtocol::Https => {
                        if self.shared_port || self.mount_path.as_deref().is_some_and(|p| p != "/")
                        {
                            format!(
                                "`tailscale serve --https={q_port} --set-path={q_path} off` ({label})"
                            )
                        } else {
                            format!("`tailscale serve --https={q_port} off` ({label})")
                        }
                    }
                    ForwardingProtocol::Http => {
                        if self.shared_port || self.mount_path.as_deref().is_some_and(|p| p != "/")
                        {
                            format!(
                                "`tailscale serve --http={q_port} --set-path={q_path} off` ({label})"
                            )
                        } else {
                            format!("`tailscale serve --http={q_port} off` ({label})")
                        }
                    }
                    ForwardingProtocol::Tcp => {
                        format!("`tailscale serve --tcp={q_port} off` ({label})")
                    }
                    ForwardingProtocol::UnknownWeb => {
                        format!("inspect `tailscale serve status` and remove route {label}")
                    }
                }
            }
            ForwardingScope::Service(svc) => {
                let q_svc = shell_quote_arg(svc);
                if self.shared_host_port {
                    return format!(
                        "inspect `tailscale serve status` before removing service route {label} \
                         (port {q_port} is shared across multiple hostnames)"
                    );
                }
                if self.exclusivity_unconfirmed {
                    return format!(
                        "inspect `tailscale serve status` before removing service route {label} \
                         (current listener ownership/exclusivity on port {q_port} could not be confirmed)"
                    );
                }
                match self.protocol {
                    ForwardingProtocol::Https => {
                        if self.shared_port || self.mount_path.as_deref().is_some_and(|p| p != "/")
                        {
                            format!(
                                "`tailscale serve --service={q_svc} --https={q_port} --set-path={q_path} off` ({label})"
                            )
                        } else {
                            format!(
                                "`tailscale serve --service={q_svc} --https={q_port} off` ({label})"
                            )
                        }
                    }
                    ForwardingProtocol::Http => {
                        if self.shared_port || self.mount_path.as_deref().is_some_and(|p| p != "/")
                        {
                            format!(
                                "`tailscale serve --service={q_svc} --http={q_port} --set-path={q_path} off` ({label})"
                            )
                        } else {
                            format!(
                                "`tailscale serve --service={q_svc} --http={q_port} off` ({label})"
                            )
                        }
                    }
                    ForwardingProtocol::Tcp => {
                        format!("`tailscale serve --service={q_svc} --tcp={q_port} off` ({label})")
                    }
                    ForwardingProtocol::UnknownWeb => {
                        format!(
                            "inspect `tailscale serve status` and remove service route for {q_svc} ({label})"
                        )
                    }
                }
            }
        }
    }
}

/// Complete Tailscale Serve inspection separating **route usability** (`state`,
/// whether setup can safely reuse or configure `:443`) from **forwarding
/// exposure** (`forwarding_routes` and `exposure_uncertain`, covering ALL
/// Serve/Funnel/TCPForward/Services routes that could reach the hub binding).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TailscaleServeInspection {
    pub state: TailscaleServeState,
    pub forwarding_routes: Vec<ForwardingRoute>,
    pub exposure_uncertain: bool,
}

impl TailscaleServeInspection {
    pub fn from_state(state: TailscaleServeState) -> Self {
        match state {
            TailscaleServeState::AlreadyServing { url, host } => {
                let port = serve_url_https_port(&url).to_string();
                Self {
                    forwarding_routes: vec![ForwardingRoute::background_https(host.clone(), port)],
                    state: TailscaleServeState::AlreadyServing { url, host },
                    exposure_uncertain: false,
                }
            }
            TailscaleServeState::Available => Self {
                state: TailscaleServeState::Available,
                forwarding_routes: Vec::new(),
                exposure_uncertain: false,
            },
            TailscaleServeState::Conflict(reason) => Self {
                state: TailscaleServeState::Conflict(reason),
                forwarding_routes: Vec::new(),
                exposure_uncertain: false,
            },
            TailscaleServeState::Unknown(reason) => Self {
                state: TailscaleServeState::Unknown(reason),
                forwarding_routes: Vec::new(),
                exposure_uncertain: true,
            },
        }
    }
}

/// True when `tailscale serve --bg <port>` (which always proxies to IPv4
/// `127.0.0.1:<port>`) can unambiguously reach Cryohub's bind host.
/// Rejects ambiguous hostnames such as `localhost` (which can resolve to `::1`
/// or fail exact IPv4 route confirmation after Serve is enabled) (Round 20 P2-3).
pub fn is_ipv4_loopback_reachable(host: &str) -> bool {
    let trimmed = host.trim();
    let unbracketed = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed)
        .trim_end_matches('.');
    matches!(
        unbracketed.parse::<IpAddr>().ok().map(|ip| ip.to_canonical()),
        Some(IpAddr::V4(v4)) if v4 == std::net::Ipv4Addr::LOCALHOST || v4.is_unspecified()
    )
}

/// Extract the HTTPS port for recovery commands from a Serve URL such as
/// `https://box.ts.net` (`"443"`) or `https://box.ts.net:8443` (`"8443"`).
pub(super) fn serve_url_https_port(url: &str) -> &str {
    let without_scheme = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    let authority = without_scheme.split('/').next().unwrap_or(without_scheme);
    if let Some((_, port)) = authority.rsplit_once(':') {
        if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) {
            return port;
        }
    }
    "443"
}

/// Parse the running node's profile identity (`Self.ID` + `Self.DNSName`) from
/// `tailscale status --json`, distinguishing confirmed non-running states
/// (`Unavailable`) from malformed/incomplete payloads (`Uncertain`).
pub fn parse_tailscale_identity_checked(status_json: &str) -> TailscaleIdentityLookup {
    let value: serde_json::Value = match serde_json::from_str::<serde_json::Value>(status_json) {
        Ok(v) if v.is_object() => v,
        Ok(_) => {
            return TailscaleIdentityLookup::Uncertain(
                "`tailscale status --json` did not return a JSON object".into(),
            );
        }
        Err(e) => {
            return TailscaleIdentityLookup::Uncertain(format!(
                "could not parse `tailscale status --json`: {e}"
            ));
        }
    };
    let Some(backend_state) = value.get("BackendState").and_then(|v| v.as_str()) else {
        return TailscaleIdentityLookup::Uncertain(
            "`tailscale status --json` missing BackendState".into(),
        );
    };
    if matches!(backend_state, "Stopped" | "NeedsLogin" | "NeedsMachineAuth") {
        return TailscaleIdentityLookup::Unavailable;
    }
    if backend_state != "Running" {
        return TailscaleIdentityLookup::Uncertain(format!(
            "`tailscale status --json` reported unexpected BackendState '{}'",
            sanitize_terminal_text(backend_state)
        ));
    }
    let Some(self_obj) = value.get("Self").and_then(|v| v.as_object()) else {
        return TailscaleIdentityLookup::Uncertain(
            "`tailscale status --json` missing Self object while Running".into(),
        );
    };
    let raw_dns = self_obj
        .get("DNSName")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    let raw_id = self_obj
        .get("ID")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    if raw_dns.chars().any(|c| c.is_control()) || raw_id.chars().any(|c| c.is_control()) {
        return TailscaleIdentityLookup::Uncertain(
            "`tailscale status --json` reported control characters in Self.ID or Self.DNSName"
                .into(),
        );
    }
    let dns_name = raw_dns.trim().trim_end_matches('.').to_ascii_lowercase();
    let node_id = raw_id.trim().to_string();
    if dns_name.is_empty() || node_id.is_empty() {
        return TailscaleIdentityLookup::Uncertain(
            "`tailscale status --json` reported Running without non-empty Self.ID and Self.DNSName"
                .into(),
        );
    }
    TailscaleIdentityLookup::Available(TailscaleIdentity { node_id, dns_name })
}

/// Parse the running node's profile identity (`Self.ID` + `Self.DNSName`) from
/// `tailscale status --json`. Requires a non-empty `Self.ID` so profile switches
/// can never be masked by a matching hostname.
pub fn parse_tailscale_identity(status_json: &str) -> Option<TailscaleIdentity> {
    match parse_tailscale_identity_checked(status_json) {
        TailscaleIdentityLookup::Available(id) => Some(id),
        TailscaleIdentityLookup::Unavailable | TailscaleIdentityLookup::Uncertain(_) => None,
    }
}

/// Strip userinfo, query parameters, and fragments from a Tailscale proxy
/// target string before interpolating it into user-facing error diagnostics.
pub(crate) fn redact_proxy_target(raw: &str) -> String {
    let trimmed = raw.trim();
    let (scheme, rest) = match trimmed.split_once("://") {
        Some((s, r))
            if !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.')) =>
        {
            (Some(s), r)
        }
        Some((s, r)) => {
            // Malformed input with credentials before `://` (e.g. `user:pass@https://host`).
            let safe_scheme = s.rsplit_once('@').map(|(_, tail)| tail);
            (safe_scheme.filter(|v| !v.is_empty()), r)
        }
        None => (None, trimmed),
    };
    let no_qf = rest.split(['?', '#']).next().unwrap_or("");
    let authority = no_qf.split('/').next().unwrap_or("");
    let safe_auth = authority
        .rsplit_once('@')
        .map(|(_, host_port)| host_port)
        .unwrap_or(authority);
    let mut out = String::new();
    if let Some(s) = scheme {
        out.push_str(s);
        out.push_str("://");
    }
    out.push_str(safe_auth);
    sanitize_terminal_text(&out)
}

/// Parse the running node's MagicDNS hostname from `tailscale status --json`.
pub fn parse_tailscale_dns_name(status_json: &str) -> Option<String> {
    parse_tailscale_identity(status_json).map(|id| id.dns_name)
}

fn is_valid_serve_port_key(port: &str) -> bool {
    port.parse::<u16>()
        .is_ok_and(|p| p >= 1 && p.to_string() == port)
}

fn is_valid_serve_host(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    if let Some(inner) = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        return inner.parse::<std::net::Ipv6Addr>().is_ok();
    }
    if host.parse::<std::net::Ipv4Addr>().is_ok() {
        return true;
    }
    // Strictly validate RFC-1123 DNS hostname syntax (rejecting `/`, extra `:`,
    // `@`, `..`, leading/trailing hyphens, or non-hostname characters).
    let valid_labels = host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    });
    if !valid_labels {
        return false;
    }
    // Reject ambiguous/invalid numeric hosts that failed strict IPv4 parsing
    // (such as `999.999.999.999`, `127.0.0.01`, `0x7f000001`, or `2130706433`).
    let last_label = host.rsplit('.').next().unwrap_or("");
    let ends_in_number = !last_label.is_empty()
        && (last_label.bytes().all(|b| b.is_ascii_digit())
            || last_label
                .strip_prefix("0x")
                .is_some_and(|hex| !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit())));
    !ends_in_number
}

fn normalize_host_port_key(key: &str) -> Option<(String, String)> {
    // Reject leading/trailing or embedded whitespace before canonical validation (P2-6).
    if key.is_empty() || key.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let (raw_host, port) = key.rsplit_once(':')?;
    if !is_valid_serve_port_key(port) {
        return None;
    }
    let host_trimmed = if raw_host.starts_with('[') {
        raw_host
    } else {
        raw_host.strip_suffix('.').unwrap_or(raw_host)
    };
    let host = host_trimmed.to_ascii_lowercase();
    if !is_valid_serve_host(&host) {
        return None;
    }
    Some((host, port.to_string()))
}

/// Extract `(host_clean, effective_port)` from any Tailscale `Proxy` or
/// `TCPForward` target string (shorthand ports, bare host:port, bracketed IPv6,
/// HTTP/HTTPS/TCP URLs with optional path/query/fragment/userinfo).
fn extract_target_host_port(raw: &str) -> Option<(String, u16)> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() || trimmed.starts_with('/') || trimmed.starts_with("unix:") {
        return None;
    }
    let (scheme_opt, without_scheme) = match trimmed.split_once("://") {
        Some((s, rest)) => (Some(s), rest),
        None => (None, trimmed.as_str()),
    };
    let authority_raw = without_scheme.split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority_raw
        .rsplit_once('@')
        .map(|(_, host_port)| host_port)
        .unwrap_or(authority_raw);
    if authority.is_empty() {
        return None;
    }
    if let Ok(bare_port) = authority.parse::<u16>() {
        return Some((String::new(), bare_port));
    }
    if let Some(after_open) = authority.strip_prefix('[') {
        let close = after_open.find(']')?;
        let host = after_open[..close].to_string();
        let tail = &after_open[close + 1..];
        if let Some(port_str) = tail.strip_prefix(':') {
            return Some((host, port_str.parse::<u16>().ok()?));
        }
        if tail.is_empty() {
            let default_port = match scheme_opt {
                Some("http") => 80,
                Some("https") | Some("https+insecure") => 443,
                _ => return None,
            };
            return Some((host, default_port));
        }
        return None;
    }
    if let Some((host, port_str)) = authority.rsplit_once(':') {
        if !host.contains(':') {
            if let Ok(port) = port_str.parse::<u16>() {
                return Some((host.trim_end_matches('.').to_string(), port));
            }
        }
    }
    let default_port = match scheme_opt {
        Some("http") => 80,
        Some("https") | Some("https+insecure") => 443,
        _ => return None,
    };
    Some((authority.trim_end_matches('.').to_string(), default_port))
}

/// Structured check for whether a Tailscale `Proxy` target on a private Serve
/// route points to Cryohub's local port via an ambiguous/non-canonical form.
fn proxy_target_matches_port_any_form(raw: &str, port: u16) -> bool {
    let Some((host_clean, target_port)) = extract_target_host_port(raw) else {
        return false;
    };
    if target_port != port {
        return false;
    }
    host_clean.is_empty()
        || host_clean == "localhost"
        || host_clean == "0.0.0.0"
        || host_clean == "::"
        || host_clean.parse::<IpAddr>().is_ok_and(|ip| {
            let canon = ip.to_canonical();
            canon.is_loopback() || canon.is_unspecified()
        })
}

/// Conservatively decide whether a Tailscale `Proxy` or `TCPForward`
/// destination could reach Cryohub bound to `hub_host:port`.
fn funnel_target_could_reach_hub(raw: &str, hub_host: &str, port: u16) -> bool {
    let Some((target_host, target_port)) = extract_target_host_port(raw) else {
        return false;
    };
    if target_port != port {
        return false;
    }

    let hub_clean = hub_host
        .trim()
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(hub_host.trim())
        .trim_end_matches('.');

    enum HubBind {
        WildcardOrUnknown,
        Loopback,
        SpecificIp(IpAddr),
    }

    let hub_bind = if hub_clean.is_empty() {
        HubBind::WildcardOrUnknown
    } else if hub_clean.eq_ignore_ascii_case("localhost") {
        HubBind::Loopback
    } else if let Ok(ip) = hub_clean.parse::<IpAddr>() {
        let canon = ip.to_canonical();
        if canon.is_unspecified() {
            HubBind::WildcardOrUnknown
        } else if canon.is_loopback() {
            HubBind::Loopback
        } else {
            HubBind::SpecificIp(canon)
        }
    } else {
        HubBind::WildcardOrUnknown
    };

    match hub_bind {
        HubBind::WildcardOrUnknown => true,
        HubBind::Loopback => match target_host.parse::<IpAddr>() {
            Ok(ip) => {
                let canon = ip.to_canonical();
                canon.is_loopback() || canon.is_unspecified()
            }
            Err(_) => true,
        },
        HubBind::SpecificIp(hub_ip) => match target_host.parse::<IpAddr>() {
            Ok(ip) => {
                let canon = ip.to_canonical();
                canon == hub_ip || canon.is_unspecified()
            }
            Err(_) => true,
        },
    }
}

/// Positively confirm that a `TCPForward` target string strictly names the
/// exact Cryohub `(hub_host, port)` bind (as opposed to an ambiguous family or
/// wildcard match such as `[::1]:port`, `localhost:port`, or `0.0.0.0:port`).
fn tcp_target_matches_exact_hub(raw: &str, hub_host: &str, port: u16) -> bool {
    let Some((target_host, target_port)) = extract_target_host_port(raw) else {
        return false;
    };
    if target_port != port {
        return false;
    }
    let hub_clean = hub_host
        .trim()
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(hub_host.trim())
        .trim_end_matches('.');
    match (target_host.parse::<IpAddr>(), hub_clean.parse::<IpAddr>()) {
        (Ok(tip), Ok(hip)) => {
            let tcanon = tip.to_canonical();
            let hcanon = hip.to_canonical();
            !tcanon.is_unspecified() && !hcanon.is_unspecified() && tcanon == hcanon
        }
        _ => false,
    }
}

fn hub_host_is_ipv4_unspecified(hub_host: &str) -> bool {
    let hub_clean = hub_host
        .trim()
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(hub_host.trim())
        .trim_end_matches('.');
    matches!(
        hub_clean.parse::<IpAddr>().ok().map(|ip| ip.to_canonical()),
        Some(IpAddr::V4(v4)) if v4.is_unspecified()
    )
}

/// Compute the exact canonical HTTP upstream URL for a concrete Cryohub
/// `(hub_host, port)` bind (`http://127.0.0.1:<port>`, `http://[::1]:<port>`,
/// etc.). Returns `None` for wildcard (`0.0.0.0`, `::`), hostname (`localhost`),
/// or unparseable binds where no single concrete proxy upstream can be proven
/// exclusive to Cryohub (P2-1).
fn exact_http_upstream_for_hub(hub_host: &str, port: u16) -> Option<String> {
    let hub_clean = hub_host
        .trim()
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(hub_host.trim())
        .trim_end_matches('.');
    let ip = hub_clean.parse::<IpAddr>().ok()?.to_canonical();
    if ip.is_unspecified() {
        return None;
    }
    match ip {
        IpAddr::V4(v4) => Some(format!("http://{v4}:{port}")),
        IpAddr::V6(v6) => Some(format!("http://[{v6}]:{port}")),
    }
}

/// Positively confirm that a Web `Proxy` target strictly matches Cryohub's
/// verified `(hub_host, port)` HTTP upstream (preserving address family!)
/// without any competing handler action (P2-1).
fn web_handler_confirms_exact_upstream(
    handler: &serde_json::Value,
    proxy_str: &str,
    hub_host: &str,
    port: u16,
) -> bool {
    let Some(expected_http) = exact_http_upstream_for_hub(hub_host, port) else {
        return false;
    };
    let proxy_norm = proxy_str.trim().trim_end_matches('/').to_ascii_lowercase();
    if proxy_norm != expected_http {
        return false;
    }
    let has_competing_action = handler.as_object().is_some_and(|obj| {
        obj.iter()
            .any(|(k, v)| k != "Proxy" && k != "AcceptAppCaps" && json_value_is_active_unknown(v))
    });
    !has_competing_action
}

fn scope_funnel_enabled(scope: &serde_json::Value, dns_lower: &str, target_port: &str) -> bool {
    let Some(funnel) = scope.get("AllowFunnel").and_then(|v| v.as_object()) else {
        return false;
    };
    funnel.iter().any(|(k, v)| {
        v.as_bool() == Some(true)
            && normalize_host_port_key(k).is_some_and(|(h, p)| h == dns_lower && p == target_port)
    })
}

fn scope_tcp_https(scope: &serde_json::Value, https_port: &str) -> bool {
    scope
        .get("TCP")
        .and_then(|v| v.as_object())
        .and_then(|tcp| tcp.get(https_port))
        .and_then(|entry| entry.get("HTTPS"))
        .and_then(|b| b.as_bool())
        == Some(true)
}

fn scope_tcp_http(scope: &serde_json::Value, http_port: &str) -> bool {
    scope
        .get("TCP")
        .and_then(|v| v.as_object())
        .and_then(|tcp| tcp.get(http_port))
        .and_then(|entry| entry.get("HTTP"))
        .and_then(|b| b.as_bool())
        == Some(true)
}

fn scope_web_protocol(scope: &serde_json::Value, port: &str) -> ForwardingProtocol {
    if scope_tcp_https(scope, port) {
        ForwardingProtocol::Https
    } else if scope_tcp_http(scope, port) {
        ForwardingProtocol::Http
    } else {
        ForwardingProtocol::UnknownWeb
    }
}

fn json_value_is_active_unknown(v: &serde_json::Value) -> bool {
    match v {
        serde_json::Value::Null => false,
        serde_json::Value::Bool(b) => *b,
        serde_json::Value::String(s) => !s.is_empty(),
        serde_json::Value::Array(a) => !a.is_empty(),
        serde_json::Value::Object(m) => !m.is_empty(),
        serde_json::Value::Number(_) => true,
    }
}

/// Strictly validate all recognized Serve schema fields (`TCP`, `Web`,
/// `AllowFunnel`) within a single scope (background, foreground session, or
/// service config).
///
/// Returns `(malformed_reason, has_unrecognized_tcp)`:
/// - `malformed_reason` is `Some(...)` when ANY recognized field has a wrong
///   JSON type or unparseable key (e.g. non-object `Web`/`Handlers`/handler,
///   non-string `Proxy`/`TCPForward`, non-bool `HTTP`/`HTTPS`/`AllowFunnel`),
///   which MUST set BOTH `exposure_uncertain = true` and prevent `Available` /
///   `AlreadyServing`.
/// - `has_unrecognized_tcp` is `true` when a valid `TCP` entry contains an
///   unrecognized active directive (such as `TerminateTLS`), marking
///   `exposure_uncertain = true`.
fn validate_serve_scope_fields(
    scope: &serde_json::Value,
    scope_label: &str,
) -> (Option<String>, bool) {
    let mut malformed: Option<String> = None;
    let mut unrecognized_tcp = false;
    let mut note_malformed = |msg: String| {
        if malformed.is_none() {
            malformed = Some(msg);
        }
    };

    if let Some(tcp_val) = scope.get("TCP") {
        if !tcp_val.is_null() {
            match tcp_val.as_object() {
                None => note_malformed(format!("{scope_label} has non-object `TCP` field")),
                Some(tcp_map) => {
                    for (tcp_port, entry) in tcp_map {
                        if !is_valid_serve_port_key(tcp_port) {
                            note_malformed(format!(
                                "{scope_label} has invalid `TCP` port key '{}'",
                                sanitize_terminal_text(tcp_port)
                            ));
                            continue;
                        }
                        let Some(obj) = entry.as_object() else {
                            note_malformed(format!(
                                "{scope_label} `TCP.{tcp_port}` entry is not a JSON object"
                            ));
                            continue;
                        };
                        let mut tcp_http = false;
                        let mut tcp_https = false;
                        let mut tcp_forward = false;
                        let mut tcp_terminate_tls = false;
                        for (k, v) in obj {
                            match k.as_str() {
                                "HTTP" => {
                                    if !v.is_null() && !v.is_boolean() {
                                        note_malformed(format!(
                                            "{scope_label} `TCP.{tcp_port}.HTTP` is not a boolean"
                                        ));
                                    } else if v.as_bool() == Some(true) {
                                        tcp_http = true;
                                    }
                                }
                                "HTTPS" => {
                                    if !v.is_null() && !v.is_boolean() {
                                        note_malformed(format!(
                                            "{scope_label} `TCP.{tcp_port}.HTTPS` is not a boolean"
                                        ));
                                    } else if v.as_bool() == Some(true) {
                                        tcp_https = true;
                                    }
                                }
                                "TCPForward" => {
                                    if !v.is_null() && !v.is_string() {
                                        note_malformed(format!(
                                            "{scope_label} `TCP.{tcp_port}.TCPForward` is not a string"
                                        ));
                                    } else if v.as_str().is_some_and(|s| !s.trim().is_empty()) {
                                        tcp_forward = true;
                                    }
                                }
                                "TerminateTLS" => {
                                    if !v.is_null() && !v.is_string() {
                                        note_malformed(format!(
                                            "{scope_label} `TCP.{tcp_port}.TerminateTLS` is not a string"
                                        ));
                                    } else if v.as_str().is_some_and(|s| !s.trim().is_empty()) {
                                        tcp_terminate_tls = true;
                                        unrecognized_tcp = true;
                                    }
                                }
                                _ => {
                                    if json_value_is_active_unknown(v) {
                                        unrecognized_tcp = true;
                                        note_malformed(format!(
                                            "{scope_label} `TCP.{tcp_port}` has unrecognized field '{}'",
                                            sanitize_terminal_text(k)
                                        ));
                                    }
                                }
                            }
                        }
                        let active_modes = usize::from(tcp_http)
                            + usize::from(tcp_https)
                            + usize::from(tcp_forward);
                        if active_modes > 1 || (tcp_terminate_tls && (tcp_http || tcp_https)) {
                            note_malformed(format!(
                                "{scope_label} `TCP.{tcp_port}` specifies mutually exclusive modes (HTTP/HTTPS/TCPForward/TerminateTLS)"
                            ));
                        } else if active_modes == 0 && !tcp_terminate_tls {
                            note_malformed(format!(
                                "{scope_label} `TCP.{tcp_port}` specifies no active listener mode"
                            ));
                        }
                    }
                }
            }
        }
    }

    if let Some(web_val) = scope.get("Web") {
        if !web_val.is_null() {
            match web_val.as_object() {
                None => note_malformed(format!("{scope_label} has non-object `Web` field")),
                Some(web_map) => {
                    for (host_port, cfg) in web_map {
                        if normalize_host_port_key(host_port).is_none() {
                            note_malformed(format!(
                                "{scope_label} has invalid `Web` host:port key '{}'",
                                sanitize_terminal_text(host_port)
                            ));
                            continue;
                        }
                        let Some(cfg_obj) = cfg.as_object() else {
                            note_malformed(format!(
                                "{scope_label} `Web` entry '{}' is not a JSON object",
                                sanitize_terminal_text(host_port)
                            ));
                            continue;
                        };
                        for (ck, cv) in cfg_obj {
                            if ck == "Handlers" {
                                if !cv.is_null() {
                                    let Some(handlers) = cv.as_object() else {
                                        note_malformed(format!(
                                            "{scope_label} `Web` entry '{}' has non-object `Handlers`",
                                            sanitize_terminal_text(host_port)
                                        ));
                                        continue;
                                    };
                                    for (mount_path, handler) in handlers {
                                        let Some(h_obj) = handler.as_object() else {
                                            note_malformed(format!(
                                                "{scope_label} handler '{}' on '{}' is not a JSON object",
                                                sanitize_terminal_text(mount_path),
                                                sanitize_terminal_text(host_port)
                                            ));
                                            continue;
                                        };
                                        let mut active_actions = 0usize;
                                        for (hk, hv) in h_obj {
                                            match hk.as_str() {
                                                "Proxy" | "Path" | "Text" | "Redirect" => {
                                                    if !hv.is_null() && !hv.is_string() {
                                                        note_malformed(format!(
                                                            "{scope_label} handler '{}' on '{}' has non-string `{hk}`",
                                                            sanitize_terminal_text(mount_path),
                                                            sanitize_terminal_text(host_port)
                                                        ));
                                                    } else if hv
                                                        .as_str()
                                                        .is_some_and(|s| !s.is_empty())
                                                    {
                                                        active_actions += 1;
                                                    }
                                                }
                                                "AcceptAppCaps" => {
                                                    // Supported Tailscale HTTPHandler metadata (ipn/serve.go).
                                                    if !hv.is_null() {
                                                        let valid_caps =
                                                            hv.as_array().is_some_and(|arr| {
                                                                arr.iter()
                                                                    .all(|item| item.is_string())
                                                            });
                                                        if !valid_caps {
                                                            note_malformed(format!(
                                                                "{scope_label} handler '{}' on '{}' has invalid `AcceptAppCaps` (expected array of strings)",
                                                                sanitize_terminal_text(mount_path),
                                                                sanitize_terminal_text(host_port)
                                                            ));
                                                        }
                                                    }
                                                }
                                                _ => {
                                                    if json_value_is_active_unknown(hv) {
                                                        note_malformed(format!(
                                                            "{scope_label} handler '{}' on '{}' has unrecognized field '{}'",
                                                            sanitize_terminal_text(mount_path),
                                                            sanitize_terminal_text(host_port),
                                                            sanitize_terminal_text(hk)
                                                        ));
                                                    }
                                                }
                                            }
                                        }
                                        if active_actions == 0 {
                                            note_malformed(format!(
                                                "{scope_label} handler '{}' on '{}' specifies no active action (expected one of Proxy/Path/Text/Redirect)",
                                                sanitize_terminal_text(mount_path),
                                                sanitize_terminal_text(host_port)
                                            ));
                                        } else if active_actions > 1 {
                                            note_malformed(format!(
                                                "{scope_label} handler '{}' on '{}' specifies mutually exclusive actions (Proxy/Path/Text/Redirect)",
                                                sanitize_terminal_text(mount_path),
                                                sanitize_terminal_text(host_port)
                                            ));
                                        }
                                    }
                                }
                            } else if json_value_is_active_unknown(cv) {
                                note_malformed(format!(
                                    "{scope_label} `Web` entry '{}' has unrecognized field '{}'",
                                    sanitize_terminal_text(host_port),
                                    sanitize_terminal_text(ck)
                                ));
                            }
                        }
                    }
                }
            }
        }
    }

    if let Some(funnel_val) = scope.get("AllowFunnel") {
        if !funnel_val.is_null() {
            match funnel_val.as_object() {
                None => note_malformed(format!("{scope_label} has non-object `AllowFunnel` field")),
                Some(funnel_map) => {
                    for (k, v) in funnel_map {
                        if normalize_host_port_key(k).is_none() {
                            note_malformed(format!(
                                "{scope_label} has invalid `AllowFunnel` key '{}'",
                                sanitize_terminal_text(k)
                            ));
                        }
                        if !v.is_null() && !v.is_boolean() {
                            note_malformed(format!(
                                "{scope_label} `AllowFunnel` entry '{}' is not a boolean",
                                sanitize_terminal_text(k)
                            ));
                        }
                    }
                }
            }
        }
    }

    (malformed, unrecognized_tcp)
}

fn scope_funnel_enabled_any_host(
    scope: &serde_json::Value,
    target_host: &str,
    target_port: &str,
) -> bool {
    let Some(funnel) = scope.get("AllowFunnel").and_then(|v| v.as_object()) else {
        return false;
    };
    funnel.iter().any(|(k, v)| {
        v.as_bool() == Some(true)
            && normalize_host_port_key(k).is_some_and(|(h, p)| h == target_host && p == target_port)
    })
}

fn scope_funnel_enabled_port(scope: &serde_json::Value, target_port: &str) -> bool {
    let Some(funnel) = scope.get("AllowFunnel").and_then(|v| v.as_object()) else {
        return false;
    };
    funnel.iter().any(|(k, v)| {
        v.as_bool() == Some(true)
            && normalize_host_port_key(k).is_some_and(|(_, p)| p == target_port)
    })
}

/// Collect distinct normalized hostnames with non-empty `Handlers` for each
/// port in a `Web` object so cross-host shared listeners are always detected.
fn collect_web_hosts_by_port(scope: &serde_json::Value) -> HashMap<String, HashSet<String>> {
    let mut by_port: HashMap<String, HashSet<String>> = HashMap::new();
    let Some(web) = scope.get("Web").and_then(|v| v.as_object()) else {
        return by_port;
    };
    for (host_port, cfg) in web {
        let Some((entry_host, entry_port)) = normalize_host_port_key(host_port) else {
            continue;
        };
        let has_handlers = cfg
            .get("Handlers")
            .and_then(|h| h.as_object())
            .is_some_and(|h| !h.is_empty());
        if has_handlers {
            by_port.entry(entry_port).or_default().insert(entry_host);
        }
    }
    by_port
}

/// Parse `tailscale serve status --json` across BOTH background config and all
/// active `Foreground.<session-id>` entries, assuming a conservative wildcard
/// hub listener (`0.0.0.0`).
pub fn parse_tailscale_serve_state(
    serve_json: &str,
    dns_name: &str,
    port: u16,
) -> TailscaleServeState {
    parse_tailscale_serve_state_for_bind(serve_json, dns_name, "0.0.0.0", port)
}

/// Parse `tailscale serve status --json` across background config, all active
/// `Foreground.<session-id>` entries, and all `Services.<name>` configs for a
/// hub bound to `hub_host:port`, returning BOTH route usability (`state`) and
/// structured forwarding exposure (`forwarding_routes`, `exposure_uncertain`).
pub fn parse_tailscale_serve_inspection_for_bind(
    serve_json: &str,
    dns_name: &str,
    hub_host: &str,
    port: u16,
) -> TailscaleServeInspection {
    let value: serde_json::Value = match serde_json::from_str::<serde_json::Value>(serve_json) {
        Ok(v) if v.is_object() => v,
        Ok(_) => {
            return TailscaleServeInspection::from_state(TailscaleServeState::Unknown(
                "`tailscale serve status --json` did not return a JSON object".into(),
            ))
        }
        Err(e) => {
            return TailscaleServeInspection::from_state(TailscaleServeState::Unknown(format!(
                "could not parse `tailscale serve status --json`: {e}"
            )))
        }
    };

    let dns_lower = dns_name.trim().trim_end_matches('.').to_ascii_lowercase();
    let safe_dns = sanitize_terminal_text(&dns_lower);
    let exact_ipv4_target = format!("http://127.0.0.1:{port}");
    let exact_web_target = exact_http_upstream_for_hub(hub_host, port);
    let expected_web_display = exact_web_target
        .clone()
        .unwrap_or_else(|| exact_ipv4_target.clone());
    let format_https_route = |entry_port: &str| -> String {
        if entry_port == "443" {
            format!("https://{dns_lower}")
        } else {
            format!("https://{dns_lower}:{entry_port}")
        }
    };

    let mut foreground_scopes: Vec<&serde_json::Value> = Vec::new();
    if let Some(fg_val) = value.get("Foreground") {
        if !fg_val.is_null() {
            let Some(fg_map) = fg_val.as_object() else {
                return TailscaleServeInspection::from_state(TailscaleServeState::Unknown(
                    "`tailscale serve status --json` has non-object `Foreground` field".into(),
                ));
            };
            for session in fg_map.values() {
                if !session.is_object() {
                    return TailscaleServeInspection::from_state(TailscaleServeState::Unknown(
                        "`tailscale serve status --json` has non-object `Foreground` entry".into(),
                    ));
                }
                foreground_scopes.push(session);
            }
        }
    }

    let is_funnel_anywhere = |target_port: &str| -> bool {
        scope_funnel_enabled(&value, &dns_lower, target_port)
            || foreground_scopes
                .iter()
                .any(|fg| scope_funnel_enabled(fg, &dns_lower, target_port))
    };

    let is_funnel_any_host_on_port = |target_port: &str| -> bool {
        scope_funnel_enabled_port(&value, target_port)
            || foreground_scopes
                .iter()
                .any(|fg| scope_funnel_enabled_port(fg, target_port))
    };

    // Pre-scan foreground and background Web maps for duplicate normalized
    // `(host, port)` keys matching `dns_lower` (e.g. `box.ts.net:443` and
    // `BOX.TS.NET.:443`), rejecting immediately and marking exposure uncertain.
    for fg in &foreground_scopes {
        if let Some(web) = fg.get("Web").and_then(|v| v.as_object()) {
            let mut seen_fg_web_keys: HashSet<(String, String)> = HashSet::new();
            for host_port in web.keys() {
                let Some((entry_host, entry_port)) = normalize_host_port_key(host_port) else {
                    continue;
                };
                if entry_host == dns_lower
                    && !seen_fg_web_keys.insert((entry_host, entry_port.clone()))
                {
                    return TailscaleServeInspection {
                        state: TailscaleServeState::Conflict(format!(
                            "Active foreground Tailscale Serve contains ambiguous duplicate Web keys \
                             normalizing to {safe_dns}:{entry_port}; refusing to treat it as an exclusive Cryohub origin"
                        )),
                        forwarding_routes: Vec::new(),
                        exposure_uncertain: true,
                    };
                }
            }
        }
    }
    if let Some(web) = value.get("Web").and_then(|v| v.as_object()) {
        let mut seen_bg_web_keys: HashSet<(String, String)> = HashSet::new();
        for host_port in web.keys() {
            let Some((entry_host, entry_port)) = normalize_host_port_key(host_port) else {
                continue;
            };
            if entry_host == dns_lower && !seen_bg_web_keys.insert((entry_host, entry_port.clone()))
            {
                return TailscaleServeInspection {
                    state: TailscaleServeState::Conflict(format!(
                        "Tailscale Serve contains ambiguous duplicate Web keys normalizing to \
                         {safe_dns}:{entry_port}; refusing to treat it as an exclusive Cryohub origin"
                    )),
                    forwarding_routes: Vec::new(),
                    exposure_uncertain: true,
                };
            }
        }
    }

    let mut funnel_conflict: Option<String> = None;
    let mut route_conflict: Option<String> = None;
    let mut conflict_443: Option<String> = None;
    let mut malformed_reason: Option<String> = None;
    let mut matching_private: Option<(String, String, String)> = None;
    let mut foreground_ports_on_host: HashSet<String> = HashSet::new();
    let mut forwarding_routes: Vec<ForwardingRoute> = Vec::new();
    let mut exposure_uncertain = false;

    fn record_scope_validation(
        scope: &serde_json::Value,
        label: &str,
        malformed_reason: &mut Option<String>,
        exposure_uncertain: &mut bool,
    ) {
        let (mal, unrec_tcp) = validate_serve_scope_fields(scope, label);
        if let Some(reason) = mal {
            *exposure_uncertain = true;
            if malformed_reason.is_none() {
                *malformed_reason = Some(reason);
            }
        }
        if unrec_tcp {
            *exposure_uncertain = true;
        }
    }

    // Build cross-host port occupancy maps across background + all foreground
    // scopes so shared TCP listeners across hostnames are always caught.
    let bg_hosts_by_port = collect_web_hosts_by_port(&value);
    let mut combined_hosts_by_port = bg_hosts_by_port.clone();
    for fg in &foreground_scopes {
        for (p, hosts) in collect_web_hosts_by_port(fg) {
            combined_hosts_by_port.entry(p).or_default().extend(hosts);
        }
    }

    // Helper to inspect Tailscale `Services` maps (in either top-level or
    // foreground scopes) so service-scoped Web and TCP forwarding targeting
    // our hub is always captured with its exact service identity.
    #[allow(clippy::too_many_arguments)]
    fn inspect_services_in(
        scope_val: &serde_json::Value,
        dns_lower: &str,
        hub_host: &str,
        port: u16,
        forwarding_routes: &mut Vec<ForwardingRoute>,
        funnel_conflict: &mut Option<String>,
        malformed_reason: &mut Option<String>,
        exposure_uncertain: &mut bool,
    ) {
        let Some(services_val) = scope_val.get("Services") else {
            return;
        };
        if services_val.is_null() {
            return;
        }
        let Some(services_map) = services_val.as_object() else {
            *exposure_uncertain = true;
            if malformed_reason.is_none() {
                *malformed_reason =
                    Some("`tailscale serve status --json` has non-object `Services` field".into());
            }
            return;
        };
        for (svc_name, svc_cfg) in services_map {
            if !svc_cfg.is_object() {
                *exposure_uncertain = true;
                if malformed_reason.is_none() {
                    *malformed_reason = Some(format!(
                        "`tailscale serve status --json` service '{}' is not a JSON object",
                        sanitize_terminal_text(svc_name)
                    ));
                }
                continue;
            }
            let svc_label = format!("service '{}'", sanitize_terminal_text(svc_name));
            let (mal, unrec_tcp) = validate_serve_scope_fields(svc_cfg, &svc_label);
            if let Some(reason) = mal {
                *exposure_uncertain = true;
                if malformed_reason.is_none() {
                    *malformed_reason = Some(reason);
                }
            }
            if unrec_tcp {
                *exposure_uncertain = true;
            }
            let svc_hosts_by_port = collect_web_hosts_by_port(svc_cfg);
            if let Some(web) = svc_cfg.get("Web").and_then(|v| v.as_object()) {
                for (host_port, cfg) in web {
                    let Some((entry_host, entry_port)) = normalize_host_port_key(host_port) else {
                        continue;
                    };
                    let Some(handlers) = cfg.get("Handlers").and_then(|h| h.as_object()) else {
                        continue;
                    };
                    let proto = scope_web_protocol(svc_cfg, &entry_port);
                    let funnel = scope_funnel_enabled_any_host(svc_cfg, &entry_host, &entry_port);
                    let shared_host_port = svc_hosts_by_port
                        .get(&entry_port)
                        .is_some_and(|hs| hs.len() > 1);
                    let shared_port = handlers.len() > 1 || shared_host_port;
                    for (mount_path, handler) in handlers {
                        if let Some(proxy_str) = handler.get("Proxy").and_then(|p| p.as_str()) {
                            if funnel_target_could_reach_hub(proxy_str, hub_host, port) {
                                let exact_upstream = web_handler_confirms_exact_upstream(
                                    handler, proxy_str, hub_host, port,
                                );
                                let route = ForwardingRoute {
                                    scope: ForwardingScope::Service(svc_name.clone()),
                                    protocol: proto.clone(),
                                    host: entry_host.clone(),
                                    port: entry_port.clone(),
                                    mount_path: Some(mount_path.clone()),
                                    shared_port,
                                    shared_host_port,
                                    foreign_host: false,
                                    funnel,
                                    exclusivity_unconfirmed: !exact_upstream,
                                };
                                if !forwarding_routes.contains(&route) {
                                    forwarding_routes.push(route);
                                }
                                if funnel {
                                    *funnel_conflict = Some(format!(
                                        "Tailscale Service '{}' has Funnel enabled on {}:{} \
                                         forwarding to port {port}; refusing to treat {} as private tailnet HTTPS",
                                        sanitize_terminal_text(svc_name),
                                        sanitize_terminal_text(&entry_host),
                                        sanitize_terminal_text(&entry_port),
                                        sanitize_terminal_text(dns_lower)
                                    ));
                                }
                            }
                        }
                    }
                }
            }
            if let Some(tcp_map) = svc_cfg.get("TCP").and_then(|v| v.as_object()) {
                for (tcp_port, entry) in tcp_map {
                    if let Some(fwd) = entry.get("TCPForward").and_then(|v| v.as_str()) {
                        if funnel_target_could_reach_hub(fwd, hub_host, port) {
                            let funnel = scope_funnel_enabled_port(svc_cfg, tcp_port);
                            let exact_tcp = tcp_target_matches_exact_hub(fwd, hub_host, port);
                            let route = ForwardingRoute {
                                scope: ForwardingScope::Service(svc_name.clone()),
                                protocol: ForwardingProtocol::Tcp,
                                host: svc_name.clone(),
                                port: tcp_port.clone(),
                                mount_path: None,
                                shared_port: false,
                                shared_host_port: false,
                                foreign_host: false,
                                funnel,
                                exclusivity_unconfirmed: !exact_tcp,
                            };
                            if !forwarding_routes.contains(&route) {
                                forwarding_routes.push(route);
                            }
                            if funnel {
                                let safe_fwd = redact_proxy_target(fwd);
                                *funnel_conflict = Some(format!(
                                    "Tailscale Service '{}' Funnel TCPForward on port {} -> {safe_fwd} \
                                     exposes port {port}; refusing to treat {} as private tailnet HTTPS",
                                    sanitize_terminal_text(svc_name),
                                    sanitize_terminal_text(tcp_port),
                                    sanitize_terminal_text(dns_lower)
                                ));
                            }
                        }
                    }
                }
            }
        }
    }

    record_scope_validation(
        &value,
        "background Serve config",
        &mut malformed_reason,
        &mut exposure_uncertain,
    );

    for fg in &foreground_scopes {
        record_scope_validation(
            fg,
            "foreground Serve session",
            &mut malformed_reason,
            &mut exposure_uncertain,
        );
        inspect_services_in(
            fg,
            &dns_lower,
            hub_host,
            port,
            &mut forwarding_routes,
            &mut funnel_conflict,
            &mut malformed_reason,
            &mut exposure_uncertain,
        );
        let fg_hosts_by_port = collect_web_hosts_by_port(fg);
        if let Some(web) = fg.get("Web").and_then(|v| v.as_object()) {
            for (host_port, cfg) in web {
                let Some((entry_host, entry_port)) = normalize_host_port_key(host_port) else {
                    continue;
                };
                let Some(handlers) = cfg.get("Handlers").and_then(|h| h.as_object()) else {
                    continue;
                };
                if handlers.is_empty() {
                    continue;
                }
                if entry_host == dns_lower {
                    foreground_ports_on_host.insert(entry_port.clone());
                }

                let proto = scope_web_protocol(fg, &entry_port);
                let funnel = if entry_host == dns_lower {
                    is_funnel_anywhere(&entry_port)
                } else {
                    scope_funnel_enabled_any_host(fg, &entry_host, &entry_port)
                };
                let shared_host_port = fg_hosts_by_port
                    .get(&entry_port)
                    .is_some_and(|hs| hs.len() > 1)
                    || combined_hosts_by_port
                        .get(&entry_port)
                        .is_some_and(|hs| hs.len() > 1);
                let shared_port = handlers.len() > 1 || shared_host_port;
                let mut any_targets_hub = false;
                for (mount_path, handler) in handlers {
                    if let Some(proxy_str) = handler.get("Proxy").and_then(|p| p.as_str()) {
                        if funnel_target_could_reach_hub(proxy_str, hub_host, port) {
                            any_targets_hub = true;
                            let exact_upstream = web_handler_confirms_exact_upstream(
                                handler, proxy_str, hub_host, port,
                            );
                            let route = ForwardingRoute {
                                scope: ForwardingScope::Foreground,
                                protocol: proto.clone(),
                                host: entry_host.clone(),
                                port: entry_port.clone(),
                                mount_path: Some(mount_path.clone()),
                                shared_port,
                                shared_host_port,
                                foreign_host: entry_host != dns_lower,
                                funnel,
                                exclusivity_unconfirmed: !exact_upstream,
                            };
                            if !forwarding_routes.contains(&route) {
                                forwarding_routes.push(route);
                            }
                        }
                    }
                }
                if entry_host != dns_lower {
                    let safe_host = sanitize_terminal_text(&entry_host);
                    let safe_port = sanitize_terminal_text(&entry_port);
                    let safe_dns = sanitize_terminal_text(&dns_lower);
                    if funnel && any_targets_hub {
                        funnel_conflict = Some(format!(
                            "Active foreground Tailscale Funnel on {safe_host}:{safe_port} exposes port {port}; \
                             refusing to treat {safe_dns} as private tailnet HTTPS"
                        ));
                    } else if entry_port == "443" {
                        conflict_443 = Some(format!(
                            "Active foreground Tailscale Serve session occupies port 443 for another hostname ({safe_host}); \
                             refusing to treat {safe_dns}:443 as exclusive"
                        ));
                    }
                    continue;
                }
                let safe_dns = sanitize_terminal_text(&dns_lower);
                let safe_port = sanitize_terminal_text(&entry_port);
                if funnel && any_targets_hub {
                    funnel_conflict = Some(format!(
                        "Active foreground Tailscale Funnel on {safe_dns}:{safe_port} exposes port {port}; \
                         refusing to treat {safe_dns} as private tailnet HTTPS"
                    ));
                } else if entry_port == "443" {
                    conflict_443 = Some(format!(
                        "Active foreground Tailscale Serve session occupies {safe_dns}:443; \
                         refusing to overwrite or treat it as persistent setup"
                    ));
                }
            }
        }
        if let Some(tcp_map) = fg.get("TCP").and_then(|v| v.as_object()) {
            for (tcp_port, entry) in tcp_map {
                foreground_ports_on_host.insert(tcp_port.clone());
                if let Some(fwd) = entry.get("TCPForward").and_then(|v| v.as_str()) {
                    if funnel_target_could_reach_hub(fwd, hub_host, port) {
                        let funnel = is_funnel_any_host_on_port(tcp_port);
                        let exact_tcp = tcp_target_matches_exact_hub(fwd, hub_host, port);
                        let route = ForwardingRoute {
                            scope: ForwardingScope::Foreground,
                            protocol: ForwardingProtocol::Tcp,
                            host: dns_lower.clone(),
                            port: tcp_port.clone(),
                            mount_path: None,
                            shared_port: false,
                            shared_host_port: false,
                            foreign_host: false,
                            funnel,
                            exclusivity_unconfirmed: !exact_tcp,
                        };
                        if !forwarding_routes.contains(&route) {
                            forwarding_routes.push(route);
                        }
                        if funnel {
                            let safe_fwd = redact_proxy_target(fwd);
                            let safe_dns = sanitize_terminal_text(&dns_lower);
                            let safe_tcp_port = sanitize_terminal_text(tcp_port);
                            funnel_conflict = Some(format!(
                                "Active foreground Tailscale Funnel TCPForward on {safe_dns}:{safe_tcp_port} -> {safe_fwd} exposes port {port}; \
                                 refusing to treat {safe_dns} as private tailnet HTTPS"
                            ));
                        }
                    }
                }
                if tcp_port == "443" {
                    let safe_dns = sanitize_terminal_text(&dns_lower);
                    conflict_443 = Some(format!(
                        "Active foreground Tailscale session occupies port 443 on {safe_dns}"
                    ));
                }
            }
        }
    }

    if let Some(tcp_443) = value
        .get("TCP")
        .and_then(|v| v.as_object())
        .and_then(|tcp| tcp.get("443"))
    {
        if tcp_443.get("HTTPS").and_then(|b| b.as_bool()) != Some(true) {
            conflict_443 = Some(format!(
                "Tailscale port 443 on {safe_dns} is already configured for non-HTTPS traffic"
            ));
        }
    }

    if let Some(web) = value.get("Web").and_then(|v| v.as_object()) {
        for (host_port, cfg) in web {
            let Some((entry_host, entry_port)) = normalize_host_port_key(host_port) else {
                continue;
            };
            let Some(handlers) = cfg.get("Handlers").and_then(|h| h.as_object()) else {
                continue;
            };
            if handlers.is_empty() {
                continue;
            }

            let entry_funnel = if entry_host == dns_lower {
                is_funnel_anywhere(&entry_port)
            } else {
                scope_funnel_enabled_any_host(&value, &entry_host, &entry_port)
            };
            let proto = scope_web_protocol(&value, &entry_port);
            let shared_host_port = combined_hosts_by_port
                .get(&entry_port)
                .is_some_and(|hs| hs.len() > 1);
            let shared_port = handlers.len() > 1 || shared_host_port;
            let mut any_handler_targets_hub = false;
            for (mount_path, handler) in handlers {
                if let Some(proxy_str) = handler.get("Proxy").and_then(|p| p.as_str()) {
                    if funnel_target_could_reach_hub(proxy_str, hub_host, port) {
                        any_handler_targets_hub = true;
                        let exact_upstream =
                            web_handler_confirms_exact_upstream(handler, proxy_str, hub_host, port);
                        let route = ForwardingRoute {
                            scope: ForwardingScope::Background,
                            protocol: proto.clone(),
                            host: entry_host.clone(),
                            port: entry_port.clone(),
                            mount_path: Some(mount_path.clone()),
                            shared_port,
                            shared_host_port,
                            foreign_host: entry_host != dns_lower,
                            funnel: entry_funnel,
                            exclusivity_unconfirmed: !exact_upstream,
                        };
                        if !forwarding_routes.contains(&route) {
                            forwarding_routes.push(route);
                        }
                    }
                }
            }

            if entry_host != dns_lower {
                let safe_host = sanitize_terminal_text(&entry_host);
                let safe_port = sanitize_terminal_text(&entry_port);
                let safe_dns = sanitize_terminal_text(&dns_lower);
                if entry_funnel && any_handler_targets_hub {
                    funnel_conflict = Some(format!(
                        "Tailscale Funnel (public internet access) is enabled on {safe_host}:{safe_port} \
                         forwarding to port {port}; refusing to treat {safe_dns} as private tailnet HTTPS"
                    ));
                } else if entry_port == "443" {
                    conflict_443 = Some(format!(
                        "Tailscale Serve port 443 is already occupied by another hostname ({safe_host}); \
                         refusing to treat {safe_dns}:443 as exclusive"
                    ));
                }
                continue;
            }

            let safe_dns = sanitize_terminal_text(&dns_lower);
            let safe_port = sanitize_terminal_text(&entry_port);
            if entry_funnel && any_handler_targets_hub {
                funnel_conflict = Some(format!(
                    "Tailscale Funnel (public internet access) is enabled on {safe_dns}:{safe_port} \
                     forwarding to port {port}; refusing to treat {safe_dns} as private tailnet HTTPS"
                ));
                continue;
            }

            let root_handler = handlers.get("/").and_then(|r| r.as_object());
            let root_has_competing_action = root_handler.is_some_and(|obj| {
                obj.iter().any(|(k, v)| {
                    k != "Proxy" && k != "AcceptAppCaps" && json_value_is_active_unknown(v)
                })
            });
            let root_proxy_raw = root_handler
                .and_then(|r| r.get("Proxy"))
                .and_then(|p| p.as_str());
            let root_proxy_norm =
                root_proxy_raw.map(|p| p.trim().trim_end_matches('/').to_ascii_lowercase());
            let root_targets_hub = root_proxy_norm.as_deref().is_some_and(|p| {
                exact_web_target.as_deref() == Some(p)
                    || proxy_target_matches_port_any_form(p, port)
                    || funnel_target_could_reach_hub(p, hub_host, port)
            });

            if root_has_competing_action && (root_targets_hub || any_handler_targets_hub) {
                let msg = format!(
                    "Tailscale Serve `/` handler on {safe_dns}:{safe_port} specifies a competing \
                     action (such as Redirect, Path, or Text) alongside Proxy; refusing to treat it \
                     as an exclusive Cryohub origin"
                );
                if entry_port == "443" {
                    conflict_443 = Some(msg.clone());
                }
                route_conflict = Some(msg);
                continue;
            }

            if let Some(ref proxy_norm) = root_proxy_norm {
                let matches_private_upstream = exact_web_target.as_deref()
                    == Some(proxy_norm.as_str())
                    || (hub_host_is_ipv4_unspecified(hub_host) && proxy_norm == &exact_ipv4_target);
                if matches_private_upstream {
                    if foreground_ports_on_host.contains(&entry_port) {
                        route_conflict = Some(format!(
                            "Active foreground Tailscale session shadows background Serve route on {safe_dns}:{safe_port}"
                        ));
                        continue;
                    }
                    if shared_host_port {
                        let msg = format!(
                            "Tailscale Serve port {safe_port} on {safe_dns} is shared with another hostname; \
                             refusing to treat it as an exclusive Cryohub origin"
                        );
                        if entry_port == "443" {
                            conflict_443 = Some(msg.clone());
                        }
                        route_conflict = Some(msg);
                        continue;
                    }
                    if handlers.len() != 1 {
                        let extra_count = handlers.keys().filter(|k| k.as_str() != "/").count();
                        let msg = format!(
                            "Tailscale Serve on {safe_dns}:{safe_port} mixes `/` with {extra_count} \
                             additional handler path(s); refusing to treat it as an exclusive Cryohub origin"
                        );
                        if entry_port == "443" {
                            conflict_443 = Some(msg.clone());
                        }
                        route_conflict = Some(msg);
                        continue;
                    }
                    if !scope_tcp_https(&value, &entry_port) {
                        if entry_port == "443" {
                            conflict_443 = Some(format!(
                                "Tailscale Serve on {safe_dns}:{safe_port} is not configured for HTTPS"
                            ));
                        }
                        continue;
                    }
                    let url = format_https_route(&entry_port);
                    if matching_private.is_none() || entry_port == "443" {
                        matching_private = Some((url, dns_lower.clone(), entry_port));
                    }
                    continue;
                } else if proxy_target_matches_port_any_form(proxy_norm, port) {
                    let safe_target = redact_proxy_target(proxy_norm);
                    let msg = format!(
                        "Tailscale Serve on {safe_dns}:{safe_port} proxies to '{safe_target}' instead of \
                         '{expected_web_display}', which is ambiguous across address families, queries, or schemes; \
                         reconfigure it with `tailscale serve --bg {port}`"
                    );
                    if entry_port == "443" {
                        conflict_443 = Some(msg.clone());
                    }
                    route_conflict = Some(msg);
                    continue;
                }
            }

            if entry_port == "443" {
                conflict_443 = Some(format!(
                    "Tailscale Serve on {safe_dns}:443 already has an existing handler; \
                     refusing to overwrite it automatically"
                ));
            }
        }
    }

    if let Some(tcp_map) = value.get("TCP").and_then(|v| v.as_object()) {
        for (tcp_port, entry) in tcp_map {
            if let Some(fwd) = entry.get("TCPForward").and_then(|v| v.as_str()) {
                if funnel_target_could_reach_hub(fwd, hub_host, port) {
                    let funnel = is_funnel_any_host_on_port(tcp_port);
                    let exact_tcp = tcp_target_matches_exact_hub(fwd, hub_host, port);
                    let route = ForwardingRoute {
                        scope: ForwardingScope::Background,
                        protocol: ForwardingProtocol::Tcp,
                        host: dns_lower.clone(),
                        port: tcp_port.clone(),
                        mount_path: None,
                        shared_port: false,
                        shared_host_port: false,
                        foreign_host: false,
                        funnel,
                        exclusivity_unconfirmed: !exact_tcp,
                    };
                    if !forwarding_routes.contains(&route) {
                        forwarding_routes.push(route);
                    }
                    if funnel {
                        let safe_fwd = redact_proxy_target(fwd);
                        let safe_dns = sanitize_terminal_text(&dns_lower);
                        let safe_tcp_port = sanitize_terminal_text(tcp_port);
                        funnel_conflict = Some(format!(
                            "Tailscale Funnel TCPForward is enabled on {safe_dns}:{safe_tcp_port} -> {safe_fwd}; \
                             refusing to treat {safe_dns} as private tailnet HTTPS"
                        ));
                    }
                }
            }
        }
    }

    inspect_services_in(
        &value,
        &dns_lower,
        hub_host,
        port,
        &mut forwarding_routes,
        &mut funnel_conflict,
        &mut malformed_reason,
        &mut exposure_uncertain,
    );

    forwarding_routes.sort();
    let state = if let Some(reason) = funnel_conflict.or(route_conflict) {
        TailscaleServeState::Conflict(reason)
    } else if let Some(reason) = malformed_reason {
        TailscaleServeState::Unknown(reason)
    } else if exposure_uncertain {
        TailscaleServeState::Unknown(
            "`tailscale serve status --json` contains TCP TLS-termination or opaque forwarding state whose target cannot be verified"
                .into(),
        )
    } else if let Some((url, host, _entry_port)) = matching_private {
        TailscaleServeState::AlreadyServing { url, host }
    } else if let Some(reason) = conflict_443 {
        TailscaleServeState::Conflict(reason)
    } else if is_funnel_any_host_on_port("443") {
        TailscaleServeState::Conflict(format!(
            "Tailscale Funnel is enabled on port 443 ({safe_dns}); refusing to modify Serve config automatically"
        ))
    } else {
        TailscaleServeState::Available
    };

    TailscaleServeInspection {
        state,
        forwarding_routes,
        exposure_uncertain,
    }
}

/// Parse `tailscale serve status --json` usability state across BOTH background
/// config and all active `Foreground.<session-id>` entries for `hub_host:port`.
pub fn parse_tailscale_serve_state_for_bind(
    serve_json: &str,
    dns_name: &str,
    hub_host: &str,
    port: u16,
) -> TailscaleServeState {
    parse_tailscale_serve_inspection_for_bind(serve_json, dns_name, hub_host, port).state
}
