//! Background SSE call monitor for the native Android and macOS Tauri shells.
//!
//! Android freezes WebView JavaScript when backgrounded or locked, and macOS
//! hides the window to the menu bar or throttles WebViews under App Nap. This
//! Rust task maintains lightweight `/api/events` SSE connections to each owner
//! hub (honoring TLS certificate pins), reconciles active calls across
//! reconnects and `resync` events, triggers bounded native ring alerts on
//! `call_ring`, and silences them immediately on `call_claimed`.

#[cfg(any(target_os = "android", target_os = "macos"))]
use std::collections::{HashMap, HashSet};
#[cfg(target_os = "macos")]
use std::sync::atomic::AtomicUsize;
#[cfg(any(target_os = "android", target_os = "macos"))]
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(any(target_os = "android", target_os = "macos"))]
use std::sync::Arc;
use std::sync::Mutex;
#[cfg(any(target_os = "android", target_os = "macos"))]
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(any(target_os = "android", target_os = "macos"))]
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tauri::async_runtime::JoinHandle;
#[cfg(any(target_os = "android", target_os = "macos"))]
use tauri::Emitter;

#[cfg(any(target_os = "android", target_os = "macos"))]
use crate::pinned::{pinned_client, require_https};
use crate::shell::CallNotificationPayload;
#[cfg(target_os = "android")]
use crate::shell::{cancel_android_call_notification, show_android_call_notification};

#[cfg(any(target_os = "android", target_os = "macos"))]
const MAX_MONITOR_TARGETS: usize = 8;
#[cfg(any(target_os = "android", target_os = "macos"))]
const INITIAL_BACKOFF_SECS: u64 = 2;
#[cfg(any(target_os = "android", target_os = "macos"))]
const MAX_BACKOFF_SECS: u64 = 30;
#[cfg(any(target_os = "android", target_os = "macos"))]
const HEADER_TIMEOUT: Duration = Duration::from_secs(15);
#[cfg(any(target_os = "android", target_os = "macos"))]
const STREAM_INACTIVITY_TIMEOUT: Duration = Duration::from_secs(45);
#[cfg(any(target_os = "android", target_os = "macos"))]
const HEALTHY_STREAM_MIN_SECS: u64 = 10;
#[cfg(any(target_os = "android", target_os = "macos"))]
const RECONCILE_TIMEOUT: Duration = Duration::from_secs(10);
#[allow(dead_code)]
const MAX_SSE_EVENT_BYTES: usize = 64 * 1024;
#[cfg(any(target_os = "android", target_os = "macos"))]
const DEFAULT_CALL_TIMEOUT_MS: u64 = 90_000;

#[cfg_attr(not(any(target_os = "android", target_os = "macos")), allow(dead_code))]
#[derive(Debug, Clone, Deserialize)]
pub struct MonitorHubTarget {
    pub hub_id: String,
    pub base_url: String,
    pub token: String,
    #[serde(default)]
    pub pin_sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackgroundMonitorResult {
    pub supported: bool,
    pub active: bool,
    pub configured_hubs: usize,
    pub excluded_hubs: Vec<String>,
    pub fgs_running: bool,
    pub notifications_enabled: bool,
    pub call_channel_enabled: bool,
    pub full_screen_allowed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

#[derive(Default)]
pub struct BackgroundCallMonitor {
    config_lock: tokio::sync::Mutex<()>,
    #[cfg(any(target_os = "android", target_os = "macos"))]
    revision: Arc<AtomicU64>,
    #[cfg(target_os = "macos")]
    active_hubs: AtomicUsize,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl BackgroundCallMonitor {
    fn abort_all(&self) {
        let mut guard = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        for handle in guard.drain(..) {
            handle.abort();
        }
        #[cfg(target_os = "macos")]
        self.active_hubs.store(0, Ordering::Release);
    }

    #[cfg(any(target_os = "android", target_os = "macos"))]
    fn replace(&self, next: Vec<JoinHandle<()>>) {
        let mut guard = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        for handle in guard.drain(..) {
            handle.abort();
        }
        *guard = next;
    }
}

fn notify_ring(_app: &tauri::AppHandle, _payload: &CallNotificationPayload) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        show_android_call_notification(_app, _payload)
    }
    #[cfg(target_os = "macos")]
    {
        crate::macos_tray::show_macos_call_notification(_app, _payload)
    }
    #[cfg(not(any(target_os = "android", target_os = "macos")))]
    {
        Err("Native incoming-call notifications are only supported on Android and macOS.".into())
    }
}

fn clear_ring_notification(
    _app: &tauri::AppHandle,
    _hub_id: &str,
    _request_id: &str,
) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        cancel_android_call_notification(_app, _hub_id, _request_id)
    }
    #[cfg(target_os = "macos")]
    {
        crate::macos_tray::cancel_macos_call_notification(_app)
    }
    #[cfg(not(any(target_os = "android", target_os = "macos")))]
    {
        Ok(())
    }
}

#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct RawCallRing {
    chamber_id: String,
    #[serde(default)]
    chamber_name: String,
    request_id: String,
    #[serde(default)]
    subject: String,
    #[serde(default)]
    brief: String,
    #[serde(default)]
    files: Vec<String>,
    #[serde(default)]
    urgency: String,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    expires_at: String,
    #[serde(default)]
    expires_at_ms: Option<i64>,
}

#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct RawCallClaimed {
    #[serde(default)]
    chamber_id: String,
    request_id: String,
    #[serde(default)]
    reason: String,
}

#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
enum BgCallEvent {
    Ring(RawCallRing),
    Claimed(RawCallClaimed),
    Resync,
}

/// Incremental byte-buffered SSE frame parser extracting `(event_name, data)`.
///
/// Buffers raw bytes until `\n` so multi-byte UTF-8 characters split across
/// TCP chunks never become replacement characters, and enforces a per-event
/// size limit that discards ONLY the oversized event through its blank-line
/// delimiter while preserving subsequent events in the same chunk.
#[allow(dead_code)]
#[derive(Default)]
struct SseFrameParser {
    line_buf: Vec<u8>,
    event_name: Option<String>,
    data_lines: Vec<String>,
    event_bytes: usize,
    oversized: bool,
}

impl SseFrameParser {
    #[allow(dead_code)]
    fn push_bytes(&mut self, chunk: &[u8]) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for &b in chunk {
            if b == b'\n' {
                if self.line_buf.last() == Some(&b'\r') {
                    self.line_buf.pop();
                }
                let line = if self.oversized {
                    let is_empty = self.line_buf.is_empty();
                    self.line_buf.clear();
                    if is_empty {
                        // End of oversized event: reset cleanly for next event.
                        self.event_name = None;
                        self.data_lines.clear();
                        self.event_bytes = 0;
                        self.oversized = false;
                    }
                    continue;
                } else {
                    let s = String::from_utf8_lossy(&self.line_buf).into_owned();
                    self.line_buf.clear();
                    s
                };

                if line.is_empty() {
                    if !self.data_lines.is_empty() {
                        let ev = self.event_name.take().unwrap_or_else(|| "message".into());
                        let data = self.data_lines.join("\n");
                        self.data_lines.clear();
                        self.event_bytes = 0;
                        out.push((ev, data));
                    } else {
                        self.event_name = None;
                        self.event_bytes = 0;
                    }
                    continue;
                }
                if line.starts_with(':') {
                    continue;
                }
                if let Some(rest) = line.strip_prefix("event:") {
                    self.event_name = Some(rest.trim().to_string());
                } else if let Some(rest) = line.strip_prefix("data:") {
                    let data = rest.strip_prefix(' ').unwrap_or(rest);
                    self.event_bytes = self.event_bytes.saturating_add(data.len() + 1);
                    if self.event_bytes > MAX_SSE_EVENT_BYTES {
                        self.oversized = true;
                        self.event_name = None;
                        self.data_lines.clear();
                    } else {
                        self.data_lines.push(data.to_string());
                    }
                }
            } else if !self.oversized {
                if self.line_buf.len() >= MAX_SSE_EVENT_BYTES {
                    self.oversized = true;
                    self.line_buf.clear();
                    self.event_name = None;
                    self.data_lines.clear();
                } else {
                    self.line_buf.push(b);
                }
            } else {
                // While discarding an oversized event, only a newline immediately
                // after a newline (empty line) ends the event; track non-CR bytes
                // in `line_buf` with a single sentinel byte so blank lines are
                // detected without unbounded allocation.
                if b != b'\r' && self.line_buf.is_empty() {
                    self.line_buf.push(1);
                }
            }
        }
        out
    }
}

#[allow(dead_code)]
fn parse_bg_call_event(event: &str, data: &str) -> Option<BgCallEvent> {
    match event {
        "call_ring" => serde_json::from_str::<RawCallRing>(data)
            .ok()
            .filter(|r| !r.chamber_id.is_empty() && !r.request_id.is_empty())
            .map(BgCallEvent::Ring),
        "call_claimed" => serde_json::from_str::<RawCallClaimed>(data)
            .ok()
            .filter(|c| !c.request_id.is_empty())
            .map(BgCallEvent::Claimed),
        "resync" => Some(BgCallEvent::Resync),
        _ => None,
    }
}

#[cfg(any(target_os = "android", target_os = "macos"))]
fn remaining_timeout_ms(expires_at_ms: Option<i64>) -> u64 {
    let Some(exp_ms) = expires_at_ms else {
        return DEFAULT_CALL_TIMEOUT_MS;
    };
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    let rem = exp_ms.saturating_sub(now_ms);
    if rem <= 0 {
        return 5_000;
    }
    (rem as u64).clamp(5_000, 600_000)
}

/// RFC 3986 path-segment percent-encoder (avoids adding a crate dependency to
/// the standalone `app/src-tauri` workspace).
#[allow(dead_code)]
fn percent_encode_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[allow(dead_code)]
fn build_api_url(base_url: &str, path: &str) -> Result<String, String> {
    let trimmed = base_url.trim().trim_end_matches('/');
    let parsed = reqwest::Url::parse(trimmed).map_err(|_| "Invalid hub base URL.".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("Hub URL must use http or https.".to_string());
    }
    Ok(format!("{trimmed}{path}"))
}

#[cfg(any(target_os = "android", target_os = "macos"))]
fn build_client(target: &MonitorHubTarget, url: &str) -> Result<reqwest::Client, String> {
    if let Some(pin) = target
        .pin_sha256
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        require_https(url)?;
        pinned_client(pin)
    } else {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .build()
            .map_err(|e| format!("Failed to build HTTP client: {e}"))
    }
}

#[cfg(any(target_os = "android", target_os = "macos"))]
fn emit_ring(
    app: &tauri::AppHandle,
    hub_id: &str,
    ring: &RawCallRing,
    active_rings: &Arc<Mutex<HashMap<String, HashSet<String>>>>,
) {
    let chamber_name = if ring.chamber_name.trim().is_empty() {
        ring.chamber_id.clone()
    } else {
        ring.chamber_name.clone()
    };
    let urgency = if ring.urgency.is_empty() {
        "normal".to_string()
    } else {
        ring.urgency.clone()
    };
    let timeout_ms = remaining_timeout_ms(ring.expires_at_ms);
    {
        let mut map = active_rings.lock().unwrap_or_else(|e| e.into_inner());
        map.entry(hub_id.to_string())
            .or_default()
            .insert(ring.request_id.clone());
    }
    let notif = CallNotificationPayload {
        hub_id: hub_id.to_string(),
        chamber_id: ring.chamber_id.clone(),
        chamber_name: chamber_name.clone(),
        request_id: ring.request_id.clone(),
        subject: ring.subject.clone(),
        brief: ring.brief.clone(),
        urgency: urgency.clone(),
        timeout_ms,
    };
    let _ = notify_ring(app, &notif);
    let _ = app.emit(
        "cryo-bg-call-ring",
        serde_json::json!({
            "hub_id": hub_id,
            "chamber_id": ring.chamber_id,
            "chamber_name": chamber_name,
            "request_id": ring.request_id,
            "subject": ring.subject,
            "brief": ring.brief,
            "files": ring.files,
            "urgency": urgency,
            "created_at": ring.created_at,
            "expires_at": ring.expires_at,
            "expires_at_ms": ring.expires_at_ms,
        }),
    );
}

#[cfg(any(target_os = "android", target_os = "macos"))]
fn emit_claimed(
    app: &tauri::AppHandle,
    hub_id: &str,
    chamber_id: &str,
    request_id: &str,
    reason: &str,
    active_rings: &Arc<Mutex<HashMap<String, HashSet<String>>>>,
) {
    let still_ringing = {
        let mut map = active_rings.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(set) = map.get_mut(hub_id) {
            set.remove(request_id);
        }
        map.values().any(|s| !s.is_empty())
    };
    #[cfg(target_os = "android")]
    {
        let _ = still_ringing;
        let _ = clear_ring_notification(app, hub_id, request_id);
    }
    #[cfg(target_os = "macos")]
    {
        if !still_ringing {
            let _ = clear_ring_notification(app, hub_id, request_id);
        }
    }
    let _ = app.emit(
        "cryo-bg-call-claimed",
        serde_json::json!({
            "hub_id": hub_id,
            "chamber_id": chamber_id,
            "request_id": request_id,
            "reason": reason,
        }),
    );
}

/// Fetch `GET /api/calls/ringing` for a hub after reconnect or `resync`,
/// canceling any previously ringing notifications that disappeared remotely
/// and surfacing any active rings we missed while offline.
#[cfg(any(target_os = "android", target_os = "macos"))]
async fn reconcile_ringing_calls(
    app: &tauri::AppHandle,
    client: &reqwest::Client,
    target: &MonitorHubTarget,
    auth_header: &str,
    revision: u64,
    current_rev: &Arc<AtomicU64>,
    active_rings: &Arc<Mutex<HashMap<String, HashSet<String>>>>,
) {
    #[derive(Deserialize)]
    struct RingingResp {
        #[serde(default)]
        calls: Vec<RawCallRing>,
    }
    let Ok(url) = build_api_url(&target.base_url, "/api/calls/ringing") else {
        return;
    };
    let req = client
        .get(&url)
        .header("Authorization", auth_header)
        .header("Accept", "application/json");
    let Ok(Ok(resp)) = tokio::time::timeout(RECONCILE_TIMEOUT, req.send()).await else {
        return;
    };
    if !resp.status().is_success() {
        return;
    }
    let Ok(Ok(body)) = tokio::time::timeout(RECONCILE_TIMEOUT, resp.bytes()).await else {
        return;
    };
    let Ok(parsed) = serde_json::from_slice::<RingingResp>(&body) else {
        return;
    };
    if current_rev.load(Ordering::Acquire) != revision {
        return;
    }
    let live_ids: HashSet<String> = parsed.calls.iter().map(|c| c.request_id.clone()).collect();
    let stale_ids: Vec<String> = {
        let map = active_rings.lock().unwrap_or_else(|e| e.into_inner());
        map.get(&target.hub_id)
            .map(|set| {
                set.iter()
                    .filter(|id| !live_ids.contains(*id))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    };
    for stale in stale_ids {
        emit_claimed(app, &target.hub_id, "", &stale, "reconciled", active_rings);
    }
    for ring in &parsed.calls {
        let already_known = {
            let map = active_rings.lock().unwrap_or_else(|e| e.into_inner());
            map.get(&target.hub_id)
                .is_some_and(|set| set.contains(&ring.request_id))
        };
        if !already_known {
            emit_ring(app, &target.hub_id, ring, active_rings);
        }
    }
}

#[cfg(any(target_os = "android", target_os = "macos"))]
async fn run_hub_monitor(
    app: tauri::AppHandle,
    target: MonitorHubTarget,
    revision: u64,
    current_rev: Arc<AtomicU64>,
    active_rings: Arc<Mutex<HashMap<String, HashSet<String>>>>,
) {
    let Ok(events_url) = build_api_url(&target.base_url, "/api/events") else {
        return;
    };
    let Ok(client) = build_client(&target, &events_url) else {
        return;
    };
    let auth_header = format!("Bearer {}", target.token);
    let mut backoff = INITIAL_BACKOFF_SECS;
    let mut had_prior_connection = false;

    loop {
        if current_rev.load(Ordering::Acquire) != revision {
            return;
        }
        let req = client
            .get(&events_url)
            .header("Authorization", &auth_header)
            .header("Accept", "text/event-stream");
        match tokio::time::timeout(HEADER_TIMEOUT, req.send()).await {
            Ok(Ok(resp)) if resp.status().is_success() => {
                let connected_at = Instant::now();
                let mut saw_bytes = false;
                if had_prior_connection {
                    reconcile_ringing_calls(
                        &app,
                        &client,
                        &target,
                        &auth_header,
                        revision,
                        &current_rev,
                        &active_rings,
                    )
                    .await;
                }
                had_prior_connection = true;

                let mut stream = resp.bytes_stream();
                let mut parser = SseFrameParser::default();
                loop {
                    if current_rev.load(Ordering::Acquire) != revision {
                        return;
                    }
                    let next = tokio::time::timeout(STREAM_INACTIVITY_TIMEOUT, stream.next()).await;
                    let bytes = match next {
                        Ok(Some(Ok(b))) => b,
                        // Inactivity deadline, EOF, or transport error -> reconnect.
                        Ok(Some(Err(_))) | Ok(None) | Err(_) => break,
                    };
                    if !bytes.is_empty() {
                        saw_bytes = true;
                    }
                    for (ev_name, data) in parser.push_bytes(&bytes) {
                        if current_rev.load(Ordering::Acquire) != revision {
                            return;
                        }
                        match parse_bg_call_event(&ev_name, &data) {
                            Some(BgCallEvent::Ring(ring)) => {
                                emit_ring(&app, &target.hub_id, &ring, &active_rings);
                            }
                            Some(BgCallEvent::Claimed(claimed)) => {
                                emit_claimed(
                                    &app,
                                    &target.hub_id,
                                    &claimed.chamber_id,
                                    &claimed.request_id,
                                    &claimed.reason,
                                    &active_rings,
                                );
                            }
                            Some(BgCallEvent::Resync) => {
                                reconcile_ringing_calls(
                                    &app,
                                    &client,
                                    &target,
                                    &auth_header,
                                    revision,
                                    &current_rev,
                                    &active_rings,
                                )
                                .await;
                            }
                            None => {}
                        }
                    }
                }
                // Only reset reconnect backoff after a genuinely healthy stream
                // (avoiding rapid reconnect storms on 200 + immediate EOF).
                if saw_bytes || connected_at.elapsed().as_secs() >= HEALTHY_STREAM_MIN_SECS {
                    backoff = INITIAL_BACKOFF_SECS;
                }
            }
            Ok(Ok(resp)) if resp.status().as_u16() == 401 || resp.status().as_u16() == 403 => {
                // Revoked or unauthorized token: clear any stale rings for this
                // hub and stop polling until reconfigured.
                let still_ringing = {
                    let mut map = active_rings.lock().unwrap_or_else(|e| e.into_inner());
                    map.remove(&target.hub_id);
                    map.values().any(|s| !s.is_empty())
                };
                #[cfg(target_os = "android")]
                {
                    let _ = still_ringing;
                    let _ = clear_ring_notification(&app, &target.hub_id, "");
                }
                #[cfg(target_os = "macos")]
                {
                    if !still_ringing {
                        let _ = clear_ring_notification(&app, &target.hub_id, "");
                    }
                }
                return;
            }
            Ok(Ok(_)) | Ok(Err(_)) | Err(_) => {}
        }

        tokio::time::sleep(Duration::from_secs(backoff)).await;
        backoff = (backoff * 2).min(MAX_BACKOFF_SECS);
    }
}

/// Polls native Android Decline taps while any call is ringing and executes the
/// authenticated `POST /api/chambers/{id}/calls/requests/{req_id}/decline`
/// directly through the hub's pinned client — works even when the WebView is
/// dead and the screen is locked.
#[cfg(target_os = "android")]
async fn run_native_decline_worker(
    app: tauri::AppHandle,
    targets: HashMap<String, MonitorHubTarget>,
    revision: u64,
    current_rev: Arc<AtomicU64>,
    active_rings: Arc<Mutex<HashMap<String, HashSet<String>>>>,
) {
    loop {
        if current_rev.load(Ordering::Acquire) != revision {
            return;
        }
        let has_rings = {
            let map = active_rings.lock().unwrap_or_else(|e| e.into_inner());
            map.values().any(|s| !s.is_empty())
        };
        if let Ok(declines) = crate::shell::take_android_pending_declines(&app) {
            for item in declines {
                if current_rev.load(Ordering::Acquire) != revision {
                    return;
                }
                let Some(target) = targets.get(&item.hub_id) else {
                    continue;
                };
                let encoded_chamber = percent_encode_segment(&item.chamber_id);
                let encoded_req = percent_encode_segment(&item.request_id);
                let path =
                    format!("/api/chambers/{encoded_chamber}/calls/requests/{encoded_req}/decline");
                let Ok(url) = build_api_url(&target.base_url, &path) else {
                    continue;
                };
                let Ok(client) = build_client(target, &url) else {
                    continue;
                };
                let req = client
                    .post(&url)
                    .header("Authorization", format!("Bearer {}", target.token))
                    .header("X-Cryo-CSRF", "1");
                let Ok(Ok(resp)) = tokio::time::timeout(RECONCILE_TIMEOUT, req.send()).await else {
                    continue;
                };
                let code = resp.status().as_u16();
                if resp.status().is_success() || code == 404 || code == 409 {
                    let _ = crate::shell::ack_android_call_action_by_request(
                        &app,
                        &item.hub_id,
                        &item.request_id,
                        "decline",
                    );
                    emit_claimed(
                        &app,
                        &item.hub_id,
                        &item.chamber_id,
                        &item.request_id,
                        "declined",
                        &active_rings,
                    );
                }
            }
        }
        let interval = if has_rings {
            Duration::from_millis(350)
        } else {
            Duration::from_secs(3)
        };
        tokio::time::sleep(interval).await;
    }
}

#[tauri::command]
pub async fn configure_background_monitor(
    app: tauri::AppHandle,
    monitor: tauri::State<'_, BackgroundCallMonitor>,
    enabled: bool,
    targets: Vec<MonitorHubTarget>,
    request_permission: Option<bool>,
) -> Result<BackgroundMonitorResult, String> {
    let _serial = monitor.config_lock.lock().await;

    #[cfg(not(any(target_os = "android", target_os = "macos")))]
    {
        let _ = (app, enabled, targets, request_permission);
        monitor.abort_all();
        Ok(BackgroundMonitorResult {
            supported: false,
            active: false,
            configured_hubs: 0,
            excluded_hubs: Vec::new(),
            fgs_running: false,
            notifications_enabled: false,
            call_channel_enabled: false,
            full_screen_allowed: false,
            warning: Some(
                "Native background call ringing is only available on Android and macOS.".into(),
            ),
        })
    }

    #[cfg(target_os = "macos")]
    {
        let _ = request_permission;
        let revision = monitor.revision.fetch_add(1, Ordering::AcqRel) + 1;
        monitor.abort_all();
        let _ = clear_ring_notification(&app, "", "");

        let mut valid_targets: Vec<MonitorHubTarget> = Vec::new();
        let mut excluded_hubs: Vec<String> = Vec::new();
        if enabled {
            for target in targets {
                if target.token.trim().is_empty()
                    || build_api_url(&target.base_url, "/api/events").is_err()
                {
                    excluded_hubs.push(target.hub_id);
                    continue;
                }
                if valid_targets.len() >= MAX_MONITOR_TARGETS {
                    excluded_hubs.push(target.hub_id);
                    continue;
                }
                valid_targets.push(target);
            }
        }

        let active = enabled && !valid_targets.is_empty();
        let configured_hubs = if active { valid_targets.len() } else { 0 };
        let warning = if !excluded_hubs.is_empty() {
            Some(format!(
                "Monitoring up to {MAX_MONITOR_TARGETS} hubs; {} additional hub(s) excluded.",
                excluded_hubs.len()
            ))
        } else {
            None
        };

        if active {
            let active_rings: Arc<Mutex<HashMap<String, HashSet<String>>>> =
                Arc::new(Mutex::new(HashMap::new()));
            let mut handles: Vec<JoinHandle<()>> = Vec::with_capacity(valid_targets.len());
            for target in valid_targets {
                let app_clone = app.clone();
                let rev_clone = Arc::clone(&monitor.revision);
                let rings_clone = Arc::clone(&active_rings);
                handles.push(tauri::async_runtime::spawn(run_hub_monitor(
                    app_clone,
                    target,
                    revision,
                    rev_clone,
                    rings_clone,
                )));
            }
            monitor.replace(handles);
            monitor
                .active_hubs
                .store(configured_hubs, Ordering::Release);
        }

        Ok(BackgroundMonitorResult {
            supported: true,
            active,
            configured_hubs,
            excluded_hubs,
            fgs_running: active,
            notifications_enabled: true,
            call_channel_enabled: true,
            full_screen_allowed: true,
            warning,
        })
    }

    #[cfg(target_os = "android")]
    {
        // Always bump revision and stop obsolete listeners + notifications
        // independently of whether starting the foreground service succeeds.
        let revision = monitor.revision.fetch_add(1, Ordering::AcqRel) + 1;
        monitor.abort_all();
        let _ = cancel_android_call_notification(&app, "", "");

        let mut valid_targets: Vec<MonitorHubTarget> = Vec::new();
        let mut excluded_hubs: Vec<String> = Vec::new();
        if enabled {
            for target in targets {
                if target.token.trim().is_empty()
                    || build_api_url(&target.base_url, "/api/events").is_err()
                {
                    excluded_hubs.push(target.hub_id);
                    continue;
                }
                if valid_targets.len() >= MAX_MONITOR_TARGETS {
                    excluded_hubs.push(target.hub_id);
                    continue;
                }
                valid_targets.push(target);
            }
        }

        let want_active = enabled && !valid_targets.is_empty();
        let status = crate::shell::set_android_background_monitor(
            &app,
            want_active,
            request_permission.unwrap_or(false),
        )?;

        let actually_active = want_active
            && status.fgs_running
            && status.notifications_enabled
            && status.call_channel_enabled;

        let warning = if want_active && !status.notifications_enabled {
            Some("Notifications are disabled for Cryochamber in Android settings.".into())
        } else if want_active && !status.call_channel_enabled {
            Some("The \"Incoming agent calls\" notification channel is disabled in Android settings.".into())
        } else if want_active && !status.fgs_running {
            Some("Android blocked starting the background listener service. Reopen Cryochamber to retry.".into())
        } else if actually_active && !status.full_screen_allowed {
            Some("Full-screen lock-screen alerts are disabled in Android settings; calls will ring as heads-up notifications.".into())
        } else if !excluded_hubs.is_empty() {
            Some(format!(
                "Monitoring up to {MAX_MONITOR_TARGETS} hubs; {} additional hub(s) excluded.",
                excluded_hubs.len()
            ))
        } else {
            None
        };

        let configured_hubs = if actually_active {
            valid_targets.len()
        } else {
            0
        };

        if actually_active {
            let active_rings: Arc<Mutex<HashMap<String, HashSet<String>>>> =
                Arc::new(Mutex::new(HashMap::new()));
            let mut target_map = HashMap::new();
            let mut handles: Vec<JoinHandle<()>> = Vec::with_capacity(valid_targets.len() + 1);
            for target in valid_targets {
                target_map.insert(target.hub_id.clone(), target.clone());
                let app_clone = app.clone();
                let rev_clone = Arc::clone(&monitor.revision);
                let rings_clone = Arc::clone(&active_rings);
                handles.push(tauri::async_runtime::spawn(run_hub_monitor(
                    app_clone,
                    target,
                    revision,
                    rev_clone,
                    rings_clone,
                )));
            }
            handles.push(tauri::async_runtime::spawn(run_native_decline_worker(
                app.clone(),
                target_map,
                revision,
                Arc::clone(&monitor.revision),
                active_rings,
            )));
            monitor.replace(handles);
        }

        Ok(BackgroundMonitorResult {
            supported: true,
            active: actually_active,
            configured_hubs,
            excluded_hubs,
            fgs_running: status.fgs_running,
            notifications_enabled: status.notifications_enabled,
            call_channel_enabled: status.call_channel_enabled,
            full_screen_allowed: status.full_screen_allowed,
            warning,
        })
    }
}

#[tauri::command]
pub async fn get_background_monitor_status(
    _app: tauri::AppHandle,
    _monitor: tauri::State<'_, BackgroundCallMonitor>,
) -> Result<BackgroundMonitorResult, String> {
    #[cfg(target_os = "android")]
    {
        let status = crate::shell::get_android_background_monitor_status(&_app)?;
        Ok(BackgroundMonitorResult {
            supported: true,
            active: status.fgs_running
                && status.notifications_enabled
                && status.call_channel_enabled,
            configured_hubs: 0,
            excluded_hubs: Vec::new(),
            fgs_running: status.fgs_running,
            notifications_enabled: status.notifications_enabled,
            call_channel_enabled: status.call_channel_enabled,
            full_screen_allowed: status.full_screen_allowed,
            warning: None,
        })
    }
    #[cfg(target_os = "macos")]
    {
        let configured_hubs = _monitor.active_hubs.load(Ordering::Acquire);
        let active = configured_hubs > 0;
        Ok(BackgroundMonitorResult {
            supported: true,
            active,
            configured_hubs,
            excluded_hubs: Vec::new(),
            fgs_running: active,
            notifications_enabled: true,
            call_channel_enabled: true,
            full_screen_allowed: true,
            warning: None,
        })
    }
    #[cfg(not(any(target_os = "android", target_os = "macos")))]
    {
        Ok(BackgroundMonitorResult {
            supported: false,
            active: false,
            configured_hubs: 0,
            excluded_hubs: Vec::new(),
            fgs_running: false,
            notifications_enabled: false,
            call_channel_enabled: false,
            full_screen_allowed: false,
            warning: None,
        })
    }
}

#[tauri::command]
pub async fn cancel_call_notification(
    app: tauri::AppHandle,
    hub_id: Option<String>,
    request_id: String,
) -> Result<(), String> {
    clear_ring_notification(&app, hub_id.as_deref().unwrap_or(""), &request_id)
}

#[tauri::command]
pub async fn trigger_test_ring_notification(app: tauri::AppHandle) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let timeout_ms = 8_000;
    #[cfg(not(target_os = "macos"))]
    let timeout_ms = 15_000;

    let payload = CallNotificationPayload {
        hub_id: String::new(),
        chamber_id: String::new(),
        chamber_name: "Cryochamber".into(),
        request_id: "test-ring".into(),
        subject: "Test incoming call".into(),
        brief: "Background call ring is active on this device.".into(),
        urgency: "normal".into(),
        timeout_ms,
    };
    notify_ring(&app, &payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sse_parser_reassembles_split_chunks_and_crlf() {
        let mut parser = SseFrameParser::default();
        assert!(parser.push_bytes(b": keepalive\r\nevent: call_").is_empty());
        let events = parser.push_bytes(
            b"ring\r\ndata: {\"chamber_id\":\"c1\",\"chamber_name\":\"Fugu\",\"request_id\":\"r1\",\"subject\":\"Sync\",\"brief\":\"Hi\",\"urgency\":\"urgent\"}\r\n\r\n",
        );
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].0, "call_ring");
        let parsed = parse_bg_call_event(&events[0].0, &events[0].1).unwrap();
        assert!(matches!(
            parsed,
            BgCallEvent::Ring(r) if r.chamber_id == "c1" && r.request_id == "r1" && r.urgency == "urgent"
        ));
    }

    #[test]
    fn sse_parser_preserves_multibyte_utf8_across_single_byte_chunks() {
        let fixture = "event: call_ring\ndata: {\"chamber_id\":\"c1\",\"chamber_name\":\"量子室\",\"request_id\":\"r2\",\"subject\":\"架构讨论 🚀\",\"brief\":\"请接听电话\",\"urgency\":\"urgent\"}\n\n";
        let mut parser = SseFrameParser::default();
        let mut collected = Vec::new();
        for b in fixture.as_bytes() {
            collected.extend(parser.push_bytes(&[*b]));
        }
        assert_eq!(collected.len(), 1);
        let parsed = parse_bg_call_event(&collected[0].0, &collected[0].1).unwrap();
        match parsed {
            BgCallEvent::Ring(r) => {
                assert_eq!(r.chamber_name, "量子室");
                assert_eq!(r.subject, "架构讨论 🚀");
                assert_eq!(r.brief, "请接听电话");
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[test]
    fn sse_parser_drops_oversized_event_without_losing_following_call_ring() {
        let mut payload = Vec::new();
        payload.extend_from_slice(b"event: log\ndata: ");
        payload.extend(std::iter::repeat_n(b'x', MAX_SSE_EVENT_BYTES + 2048));
        payload.extend_from_slice(b"\n\nevent: call_ring\ndata: {\"chamber_id\":\"c1\",\"request_id\":\"r3\",\"subject\":\"After big log\"}\n\n");

        let mut parser = SseFrameParser::default();
        let events = parser.push_bytes(&payload);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].0, "call_ring");
        let parsed = parse_bg_call_event(&events[0].0, &events[0].1).unwrap();
        assert!(matches!(
            parsed,
            BgCallEvent::Ring(r) if r.request_id == "r3" && r.subject == "After big log"
        ));
    }

    #[test]
    fn percent_encode_segment_encodes_slashes_and_unicode() {
        assert_eq!(percent_encode_segment("abc-123_~.z"), "abc-123_~.z");
        assert_eq!(percent_encode_segment("a/b c%d"), "a%2Fb%20c%25d");
    }

    #[test]
    fn parse_bg_call_event_handles_claimed_resync_and_ignores_other_events() {
        let claimed = parse_bg_call_event(
            "call_claimed",
            r#"{"chamber_id":"c1","request_id":"r1","reason":"answered"}"#,
        )
        .unwrap();
        assert!(matches!(
            claimed,
            BgCallEvent::Claimed(c) if c.request_id == "r1" && c.reason == "answered"
        ));
        assert_eq!(
            parse_bg_call_event("resync", "{}"),
            Some(BgCallEvent::Resync)
        );
        assert!(parse_bg_call_event("log", r#"{"line":"hi"}"#).is_none());
    }
}
