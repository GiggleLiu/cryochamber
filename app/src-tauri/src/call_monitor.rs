//! Background SSE call monitor for the native Android and macOS Tauri shells.
//!
//! Android freezes WebView JavaScript when backgrounded or locked, and macOS
//! hides the window to the menu bar or throttles WebViews under App Nap. This
//! Rust task maintains lightweight `/api/events` SSE connections to each owner
//! hub (honoring TLS certificate pins and disabling redirects so bearer tokens
//! cannot be forwarded across scheme changes), reconciles active calls across
//! reconnects and `resync` events, deduplicates live rings in a shared registry,
//! triggers bounded native ring alerts on `call_ring`, and silences them only
//! when no active calls remain.

use std::collections::HashMap;
#[cfg(any(target_os = "android", target_os = "macos"))]
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
#[cfg(any(target_os = "android", target_os = "macos"))]
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(any(target_os = "android", target_os = "macos"))]
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tauri::async_runtime::JoinHandle;
#[cfg(any(target_os = "android", target_os = "macos"))]
use tauri::Emitter;

#[cfg(any(target_os = "android", target_os = "macos"))]
use crate::pinned::{pinned_client, pinned_sse_client, require_https};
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
const DEFAULT_CALL_TIMEOUT_MS: u64 = 90_000;

#[cfg_attr(not(any(target_os = "android", target_os = "macos")), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct MonitorHubTarget {
    pub hub_id: String,
    pub base_url: String,
    pub token: String,
    #[serde(default)]
    pub pin_sha256: Option<String>,
}

/// Active ringing call entry tracked in the shared native ring registry so
/// SSE claims, explicit UI cancellations, hub removals, and multi-call
/// tooltips stay consistent.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ActiveRingEntry {
    chamber_name: String,
    subject: String,
}

#[derive(Default)]
struct ActiveRingRegistry {
    entries: Mutex<HashMap<(String, String), ActiveRingEntry>>,
}

impl ActiveRingRegistry {
    /// Insert a ring entry. Returns `true` if newly inserted, `false` if the
    /// exact `(hub_id, request_id)` was already active (deduplicating replays).
    #[allow(dead_code)]
    fn insert_if_absent(
        &self,
        hub_id: &str,
        request_id: &str,
        chamber_name: String,
        subject: String,
    ) -> bool {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let key = (hub_id.to_string(), request_id.to_string());
        if map.contains_key(&key) {
            return false;
        }
        map.insert(
            key,
            ActiveRingEntry {
                chamber_name,
                subject,
            },
        );
        true
    }

    /// Remove matching ring(s) and return one remaining live entry (if any).
    ///
    /// - Both `hub_id` and `request_id` empty: clears every active ring.
    /// - `request_id` empty, `hub_id` non-empty: clears every ring for `hub_id`.
    /// - `request_id` non-empty, `hub_id` non-empty: clears `(hub_id, request_id)`.
    /// - `request_id` non-empty, `hub_id` empty: clears every ring with that `request_id`.
    fn remove_matching(&self, hub_id: &str, request_id: &str) -> Option<ActiveRingEntry> {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        match (hub_id.is_empty(), request_id.is_empty()) {
            (true, true) => map.clear(),
            (false, true) => map.retain(|(h, _), _| h != hub_id),
            (false, false) => {
                map.remove(&(hub_id.to_string(), request_id.to_string()));
            }
            (true, false) => map.retain(|(_, r), _| r != request_id),
        }
        map.values().next().cloned()
    }

    #[cfg(any(target_os = "android", target_os = "macos"))]
    fn ids_for_hub(&self, hub_id: &str) -> Vec<String> {
        let map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        map.keys()
            .filter(|(h, _)| h == hub_id)
            .map(|(_, r)| r.clone())
            .collect()
    }

    #[cfg(any(target_os = "android", target_os = "macos"))]
    fn contains(&self, hub_id: &str, request_id: &str) -> bool {
        let map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        map.contains_key(&(hub_id.to_string(), request_id.to_string()))
    }

    fn clear(&self) {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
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
    revision: Arc<AtomicU64>,
    live_hubs: Arc<AtomicUsize>,
    active_rings: Arc<ActiveRingRegistry>,
    configured_targets: Mutex<Option<Vec<MonitorHubTarget>>>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl BackgroundCallMonitor {
    /// Bump revision, abort every running monitor task, and await their
    /// termination before clearing shared ring state (preventing an obsolete
    /// task from restarting audio after teardown).
    async fn abort_and_wait_all(&self) -> u64 {
        let rev = self.revision.fetch_add(1, Ordering::AcqRel) + 1;
        let handles: Vec<JoinHandle<()>> = {
            let mut guard = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *guard)
        };
        for handle in &handles {
            handle.abort();
        }
        for handle in handles {
            let _ = handle.await;
        }
        self.live_hubs.store(0, Ordering::Release);
        *self
            .configured_targets
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        self.active_rings.clear();
        rev
    }

    /// Synchronous invalidator for application shutdown (`RunEvent::Exit`).
    #[allow(dead_code)]
    pub fn shutdown(&self) {
        self.revision.fetch_add(1, Ordering::AcqRel);
        let handles: Vec<JoinHandle<()>> = {
            let mut guard = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *guard)
        };
        for handle in handles {
            handle.abort();
        }
        self.live_hubs.store(0, Ordering::Release);
        *self
            .configured_targets
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        self.active_rings.clear();
    }

    #[cfg(any(target_os = "android", target_os = "macos"))]
    fn install_tasks(&self, targets: Vec<MonitorHubTarget>, next: Vec<JoinHandle<()>>) {
        let mut guard = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        for handle in guard.drain(..) {
            handle.abort();
        }
        *guard = next;
        *self
            .configured_targets
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(targets);
    }

    #[cfg(any(target_os = "android", target_os = "macos"))]
    fn matches_live_config(&self, targets: &[MonitorHubTarget]) -> bool {
        if targets.is_empty() {
            return false;
        }
        let same_targets = self
            .configured_targets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_deref()
            == Some(targets);
        if !same_targets {
            return false;
        }
        self.live_hubs.load(Ordering::Acquire) == targets.len()
    }
}

/// Decrements `live_hubs` whenever a `run_hub_monitor` task exits (normal
/// return, 401/403 stop, or abort) so status queries always reflect truth.
#[cfg(any(target_os = "android", target_os = "macos"))]
struct LiveHubGuard {
    counter: Arc<AtomicUsize>,
}

#[cfg(any(target_os = "android", target_os = "macos"))]
impl LiveHubGuard {
    fn new(counter: Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::AcqRel);
        Self { counter }
    }
}

#[cfg(any(target_os = "android", target_os = "macos"))]
impl Drop for LiveHubGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Trigger platform native ring alert. Returns `Ok(true)` when native audio
/// playback is confirmed active (used on macOS to coordinate Web Audio fallback).
fn notify_ring(
    _app: &tauri::AppHandle,
    _payload: &CallNotificationPayload,
) -> Result<bool, String> {
    #[cfg(target_os = "android")]
    {
        show_android_call_notification(_app, _payload)?;
        Ok(true)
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

fn clear_or_refresh_notification(
    _app: &tauri::AppHandle,
    _hub_id: &str,
    _request_id: &str,
    _remaining: Option<&ActiveRingEntry>,
) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        let _ = _remaining;
        cancel_android_call_notification(_app, _hub_id, _request_id)
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(next) = _remaining {
            let tip = crate::macos_tray::format_ring_tooltip(&next.chamber_name, &next.subject);
            crate::macos_tray::update_macos_ring_indicator(_app, Some(&tip), false);
            Ok(())
        } else {
            crate::macos_tray::cancel_macos_call_notification(_app)
        }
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

/// Compute remaining ring duration in milliseconds relative to `now_ms`.
/// Returns `None` if an absolute expiration deadline has already elapsed so
/// stale calls (e.g. after sleep or delayed SSE delivery) never trigger alerts.
#[allow(dead_code)]
fn remaining_timeout_ms_at(expires_at_ms: Option<i64>, now_ms: i64) -> Option<u64> {
    let Some(exp_ms) = expires_at_ms else {
        return Some(DEFAULT_CALL_TIMEOUT_MS);
    };
    let rem = exp_ms.saturating_sub(now_ms);
    if rem <= 0 {
        return None;
    }
    Some((rem as u64).clamp(5_000, 600_000))
}

#[cfg(any(target_os = "android", target_os = "macos"))]
fn remaining_timeout_ms(expires_at_ms: Option<i64>) -> Option<u64> {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    remaining_timeout_ms_at(expires_at_ms, now_ms)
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
fn build_sse_client(target: &MonitorHubTarget, url: &str) -> Result<reqwest::Client, String> {
    if let Some(pin) = target
        .pin_sha256
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        require_https(url)?;
        pinned_sse_client(pin)
    } else {
        // Disable redirects and gzip on unpinned SSE clients so bearer tokens
        // never cross scheme downgrades and proxies never buffer SSE frames.
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .no_gzip()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| format!("Failed to build SSE HTTP client: {e}"))
    }
}

#[cfg(any(target_os = "android", target_os = "macos"))]
fn build_reconcile_client(target: &MonitorHubTarget, url: &str) -> Result<reqwest::Client, String> {
    if let Some(pin) = target
        .pin_sha256
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        require_https(url)?;
        pinned_client(pin)
    } else {
        // Disable redirects on unpinned clients too so an HTTPS->HTTP redirect
        // on the same host/port can never leak the owner bearer token over
        // plaintext.
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| format!("Failed to build HTTP client: {e}"))
    }
}

#[cfg(any(target_os = "android", target_os = "macos"))]
fn emit_ring(
    app: &tauri::AppHandle,
    hub_id: &str,
    ring: &RawCallRing,
    revision: u64,
    current_rev: &Arc<AtomicU64>,
    active_rings: &Arc<ActiveRingRegistry>,
) {
    if current_rev.load(Ordering::Acquire) != revision {
        return;
    }
    // Discard already-expired calls before touching notifications or UI.
    let Some(timeout_ms) = remaining_timeout_ms(ring.expires_at_ms) else {
        return;
    };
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

    // Deduplicate replayed `call_ring` events for an already-ringing request so
    // foreground transitions or reconnect snapshots don't re-alert or restart audio.
    if !active_rings.insert_if_absent(
        hub_id,
        &ring.request_id,
        chamber_name.clone(),
        ring.subject.clone(),
    ) {
        return;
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
    let native_audio = notify_ring(app, &notif).unwrap_or(false);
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
            "native_audio": native_audio,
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
    active_rings: &Arc<ActiveRingRegistry>,
) {
    let remaining = active_rings.remove_matching(hub_id, request_id);
    let _ = clear_or_refresh_notification(app, hub_id, request_id, remaining.as_ref());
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
    active_rings: &Arc<ActiveRingRegistry>,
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
    let stale_ids: Vec<String> = active_rings
        .ids_for_hub(&target.hub_id)
        .into_iter()
        .filter(|id| !live_ids.contains(id))
        .collect();
    for stale in stale_ids {
        emit_claimed(app, &target.hub_id, "", &stale, "reconciled", active_rings);
    }
    for ring in &parsed.calls {
        if !active_rings.contains(&target.hub_id, &ring.request_id) {
            emit_ring(
                app,
                &target.hub_id,
                ring,
                revision,
                current_rev,
                active_rings,
            );
        }
    }
}

#[cfg(any(target_os = "android", target_os = "macos"))]
async fn run_hub_monitor(
    app: tauri::AppHandle,
    target: MonitorHubTarget,
    revision: u64,
    current_rev: Arc<AtomicU64>,
    _live_guard: LiveHubGuard,
    active_rings: Arc<ActiveRingRegistry>,
) {
    let Ok(events_url) = build_api_url(&target.base_url, "/api/events") else {
        return;
    };
    let Ok(sse_client) = build_sse_client(&target, &events_url) else {
        return;
    };
    let Ok(reconcile_client) = build_reconcile_client(&target, &events_url) else {
        return;
    };
    let auth_header = format!("Bearer {}", target.token);
    let mut backoff = INITIAL_BACKOFF_SECS;
    let mut had_prior_connection = false;

    loop {
        if current_rev.load(Ordering::Acquire) != revision {
            return;
        }
        let req = sse_client
            .get(&events_url)
            .header("Authorization", &auth_header)
            .header("Accept", "text/event-stream")
            .header(reqwest::header::ACCEPT_ENCODING, "identity");
        match tokio::time::timeout(HEADER_TIMEOUT, req.send()).await {
            Ok(Ok(resp)) if resp.status().is_success() => {
                let connected_at = Instant::now();
                let mut saw_bytes = false;
                if had_prior_connection {
                    reconcile_ringing_calls(
                        &app,
                        &reconcile_client,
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
                                emit_ring(
                                    &app,
                                    &target.hub_id,
                                    &ring,
                                    revision,
                                    &current_rev,
                                    &active_rings,
                                );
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
                                    &reconcile_client,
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
                let remaining = active_rings.remove_matching(&target.hub_id, "");
                let _ = clear_or_refresh_notification(&app, &target.hub_id, "", remaining.as_ref());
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
    active_rings: Arc<ActiveRingRegistry>,
) {
    loop {
        if current_rev.load(Ordering::Acquire) != revision {
            return;
        }
        let has_rings = !active_rings
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty();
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
                let Ok(client) = build_reconcile_client(target, &url) else {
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

#[cfg(any(target_os = "android", target_os = "macos"))]
fn partition_targets(
    enabled: bool,
    targets: Vec<MonitorHubTarget>,
) -> (Vec<MonitorHubTarget>, Vec<String>) {
    let mut valid_targets = Vec::new();
    let mut excluded_hubs = Vec::new();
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
    (valid_targets, excluded_hubs)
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
        let _ = monitor.abort_and_wait_all().await;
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
        let (valid_targets, excluded_hubs) = partition_targets(enabled, targets);
        let warning = if !excluded_hubs.is_empty() {
            Some(format!(
                "Monitoring up to {MAX_MONITOR_TARGETS} hubs; {} additional hub(s) excluded.",
                excluded_hubs.len()
            ))
        } else {
            None
        };

        // Keep existing SSE streams and active ring registry intact when the
        // target set has not changed and every monitor task is still live.
        if enabled && monitor.matches_live_config(&valid_targets) {
            let live = monitor.live_hubs.load(Ordering::Acquire);
            return Ok(BackgroundMonitorResult {
                supported: true,
                active: live > 0,
                configured_hubs: live,
                excluded_hubs,
                fgs_running: live > 0,
                notifications_enabled: true,
                call_channel_enabled: true,
                full_screen_allowed: true,
                warning,
            });
        }

        let revision = monitor.abort_and_wait_all().await;
        let _ = clear_or_refresh_notification(&app, "", "", None);

        let active = enabled && !valid_targets.is_empty();
        let configured_hubs = if active { valid_targets.len() } else { 0 };

        if active {
            let mut handles: Vec<JoinHandle<()>> = Vec::with_capacity(valid_targets.len());
            for target in &valid_targets {
                let live_guard = LiveHubGuard::new(Arc::clone(&monitor.live_hubs));
                handles.push(tauri::async_runtime::spawn(run_hub_monitor(
                    app.clone(),
                    target.clone(),
                    revision,
                    Arc::clone(&monitor.revision),
                    live_guard,
                    Arc::clone(&monitor.active_rings),
                )));
            }
            monitor.install_tasks(valid_targets, handles);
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
        let (valid_targets, excluded_hubs) = partition_targets(enabled, targets);
        let want_active = enabled && !valid_targets.is_empty();

        // If already actively monitoring the exact same targets and Android FGS
        // + permissions remain healthy, preserve live streams & active rings.
        if want_active
            && !request_permission.unwrap_or(false)
            && monitor.matches_live_config(&valid_targets)
        {
            if let Ok(status) = crate::shell::get_android_background_monitor_status(&app) {
                if status.fgs_running && status.notifications_enabled && status.call_channel_enabled
                {
                    let warning = if !status.full_screen_allowed {
                        Some("Full-screen lock-screen alerts are disabled in Android settings; calls will ring as heads-up notifications.".into())
                    } else if !excluded_hubs.is_empty() {
                        Some(format!(
                            "Monitoring up to {MAX_MONITOR_TARGETS} hubs; {} additional hub(s) excluded.",
                            excluded_hubs.len()
                        ))
                    } else {
                        None
                    };
                    return Ok(BackgroundMonitorResult {
                        supported: true,
                        active: true,
                        configured_hubs: valid_targets.len(),
                        excluded_hubs,
                        fgs_running: status.fgs_running,
                        notifications_enabled: status.notifications_enabled,
                        call_channel_enabled: status.call_channel_enabled,
                        full_screen_allowed: status.full_screen_allowed,
                        warning,
                    });
                }
            }
        }

        // Always bump revision, await obsolete tasks, and clear stale
        // notifications before reconfiguring the foreground service.
        let revision = monitor.abort_and_wait_all().await;
        let _ = clear_or_refresh_notification(&app, "", "", None);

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
            Some(
                "The \"Incoming agent calls\" notification channel is disabled in Android settings."
                    .into(),
            )
        } else if want_active && !status.fgs_running {
            Some(
                "Android blocked starting the background listener service. Reopen Cryochamber to retry."
                    .into(),
            )
        } else if actually_active && !status.full_screen_allowed {
            Some(
                "Full-screen lock-screen alerts are disabled in Android settings; calls will ring as heads-up notifications."
                    .into(),
            )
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
            let mut target_map = HashMap::new();
            let mut handles: Vec<JoinHandle<()>> = Vec::with_capacity(valid_targets.len() + 1);
            for target in &valid_targets {
                target_map.insert(target.hub_id.clone(), target.clone());
                let live_guard = LiveHubGuard::new(Arc::clone(&monitor.live_hubs));
                handles.push(tauri::async_runtime::spawn(run_hub_monitor(
                    app.clone(),
                    target.clone(),
                    revision,
                    Arc::clone(&monitor.revision),
                    live_guard,
                    Arc::clone(&monitor.active_rings),
                )));
            }
            handles.push(tauri::async_runtime::spawn(run_native_decline_worker(
                app.clone(),
                target_map,
                revision,
                Arc::clone(&monitor.revision),
                Arc::clone(&monitor.active_rings),
            )));
            monitor.install_tasks(valid_targets, handles);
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
        let configured_hubs = _monitor.live_hubs.load(Ordering::Acquire);
        Ok(BackgroundMonitorResult {
            supported: true,
            active: status.fgs_running
                && status.notifications_enabled
                && status.call_channel_enabled,
            configured_hubs,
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
        let configured_hubs = _monitor.live_hubs.load(Ordering::Acquire);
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
    monitor: tauri::State<'_, BackgroundCallMonitor>,
    hub_id: Option<String>,
    request_id: String,
) -> Result<(), String> {
    let hub = hub_id.as_deref().unwrap_or("");
    let remaining = monitor.active_rings.remove_matching(hub, &request_id);
    clear_or_refresh_notification(&app, hub, &request_id, remaining.as_ref())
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
    notify_ring(&app, &payload).map(|_| ())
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

    #[test]
    fn remaining_timeout_ms_discards_expired_deadlines_and_clamps_live_ones() {
        assert_eq!(
            remaining_timeout_ms_at(None, 1_000),
            Some(DEFAULT_CALL_TIMEOUT_MS)
        );
        assert_eq!(remaining_timeout_ms_at(Some(1_000), 1_000), None);
        assert_eq!(remaining_timeout_ms_at(Some(500), 1_000), None);
        assert_eq!(remaining_timeout_ms_at(Some(2_000), 1_000), Some(5_000));
        assert_eq!(remaining_timeout_ms_at(Some(45_000), 1_000), Some(44_000));
        assert_eq!(
            remaining_timeout_ms_at(Some(1_000_000), 1_000),
            Some(600_000)
        );
    }

    #[test]
    fn active_ring_registry_deduplicates_and_preserves_remaining_calls_on_cancel() {
        let reg = ActiveRingRegistry::default();
        assert!(reg.insert_if_absent("hub-a", "req-1", "Fugu".into(), "First".into()));
        // Duplicate replay does not re-trigger.
        assert!(!reg.insert_if_absent("hub-a", "req-1", "Fugu".into(), "First".into()));
        assert!(reg.insert_if_absent("hub-b", "req-2", "Omeco".into(), "Second".into()));

        // Cancelling req-1 keeps req-2 alive and returns it for tray refresh.
        let rem = reg
            .remove_matching("hub-a", "req-1")
            .expect("req-2 should remain");
        assert_eq!(rem.chamber_name, "Omeco");
        assert_eq!(rem.subject, "Second");

        // Cancelling req-2 without hub_id still removes it and leaves empty.
        assert!(reg.remove_matching("", "req-2").is_none());
    }
}
