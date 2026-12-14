//! Background SSE call monitor for the native Tauri shell.
//!
//! Android freezes WebView JavaScript when the app is backgrounded or the screen
//! is locked. Paired with `CallMonitorService` (an Android `remoteMessaging`
//! foreground service), this Rust task maintains lightweight `/api/events` SSE
//! connections to each owner hub (honoring TLS certificate pins) and triggers
//! native Android ringtone + full-screen call notifications on `call_ring` and
//! silences them immediately on `call_claimed`.

use std::sync::Mutex;
use std::time::Duration;

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tauri::async_runtime::JoinHandle;
use tauri::Emitter;

use crate::pinned::{pinned_client, require_https};
use crate::shell::{
    cancel_android_call_notification, set_android_background_monitor,
    show_android_call_notification, CallNotificationPayload,
};

const MAX_MONITOR_TARGETS: usize = 8;
const INITIAL_BACKOFF_SECS: u64 = 2;
const MAX_BACKOFF_SECS: u64 = 30;
const MAX_SSE_BUFFER_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Deserialize)]
pub struct MonitorHubTarget {
    pub hub_id: String,
    pub base_url: String,
    pub token: String,
    #[serde(default)]
    pub pin_sha256: Option<String>,
}

#[derive(Default)]
pub struct BackgroundCallMonitor {
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl BackgroundCallMonitor {
    fn replace(&self, next: Vec<JoinHandle<()>>) {
        let mut guard = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        for handle in guard.drain(..) {
            handle.abort();
        }
        *guard = next;
    }
}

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
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct RawCallClaimed {
    #[serde(default)]
    chamber_id: String,
    request_id: String,
    #[serde(default)]
    reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum BgCallEvent {
    Ring(RawCallRing),
    Claimed(RawCallClaimed),
}

/// Incremental line-oriented SSE frame parser extracting `(event_name, data)`.
#[derive(Default)]
struct SseFrameParser {
    buf: String,
    event_name: Option<String>,
    data_lines: Vec<String>,
}

impl SseFrameParser {
    fn push_str(&mut self, chunk: &str) -> Vec<(String, String)> {
        if self.buf.len() + chunk.len() > MAX_SSE_BUFFER_BYTES {
            self.buf.clear();
            self.event_name = None;
            self.data_lines.clear();
            return Vec::new();
        }
        self.buf.push_str(chunk);
        let mut out = Vec::new();
        while let Some(pos) = self.buf.find('\n') {
            let mut line = self.buf[..pos].to_string();
            self.buf.drain(..=pos);
            if line.ends_with('\r') {
                line.pop();
            }
            if line.is_empty() {
                if !self.data_lines.is_empty() {
                    let ev = self.event_name.take().unwrap_or_else(|| "message".into());
                    let data = self.data_lines.join("\n");
                    self.data_lines.clear();
                    out.push((ev, data));
                } else {
                    self.event_name = None;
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
                self.data_lines.push(data.to_string());
            }
        }
        out
    }
}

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
        _ => None,
    }
}

fn build_events_url(base_url: &str) -> Result<String, String> {
    let trimmed = base_url.trim().trim_end_matches('/');
    let parsed = reqwest::Url::parse(trimmed).map_err(|_| "Invalid hub base URL.".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("Hub URL must use http or https.".to_string());
    }
    Ok(format!("{trimmed}/api/events"))
}

fn build_client(target: &MonitorHubTarget, events_url: &str) -> Result<reqwest::Client, String> {
    if let Some(pin) = target
        .pin_sha256
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        require_https(events_url)?;
        pinned_client(pin)
    } else {
        reqwest::Client::builder()
            .build()
            .map_err(|e| format!("Failed to build HTTP client: {e}"))
    }
}

async fn run_hub_monitor(app: tauri::AppHandle, target: MonitorHubTarget) {
    let Ok(events_url) = build_events_url(&target.base_url) else {
        return;
    };
    let Ok(client) = build_client(&target, &events_url) else {
        return;
    };
    let auth_header = format!("Bearer {}", target.token);
    let mut backoff = INITIAL_BACKOFF_SECS;

    loop {
        let req = client
            .get(&events_url)
            .header("Authorization", &auth_header)
            .header("Accept", "text/event-stream");
        match req.send().await {
            Ok(resp) if resp.status().is_success() => {
                backoff = INITIAL_BACKOFF_SECS;
                let mut stream = resp.bytes_stream();
                let mut parser = SseFrameParser::default();
                while let Some(chunk_res) = stream.next().await {
                    let Ok(bytes) = chunk_res else {
                        break;
                    };
                    let text = String::from_utf8_lossy(&bytes);
                    for (ev_name, data) in parser.push_str(&text) {
                        match parse_bg_call_event(&ev_name, &data) {
                            Some(BgCallEvent::Ring(ring)) => {
                                let chamber_name = if ring.chamber_name.trim().is_empty() {
                                    ring.chamber_id.clone()
                                } else {
                                    ring.chamber_name.clone()
                                };
                                let notif = CallNotificationPayload {
                                    hub_id: target.hub_id.clone(),
                                    chamber_id: ring.chamber_id.clone(),
                                    chamber_name: chamber_name.clone(),
                                    request_id: ring.request_id.clone(),
                                    subject: ring.subject.clone(),
                                    brief: ring.brief.clone(),
                                    urgency: if ring.urgency.is_empty() {
                                        "normal".into()
                                    } else {
                                        ring.urgency.clone()
                                    },
                                };
                                let _ = show_android_call_notification(&app, &notif);
                                let _ = app.emit(
                                    "cryo-bg-call-ring",
                                    serde_json::json!({
                                        "hub_id": target.hub_id,
                                        "chamber_id": ring.chamber_id,
                                        "chamber_name": chamber_name,
                                        "request_id": ring.request_id,
                                        "subject": ring.subject,
                                        "brief": ring.brief,
                                        "files": ring.files,
                                        "urgency": notif.urgency,
                                        "created_at": ring.created_at,
                                        "expires_at": ring.expires_at,
                                    }),
                                );
                            }
                            Some(BgCallEvent::Claimed(claimed)) => {
                                let _ = cancel_android_call_notification(&app, &claimed.request_id);
                                let _ = app.emit(
                                    "cryo-bg-call-claimed",
                                    serde_json::json!({
                                        "hub_id": target.hub_id,
                                        "chamber_id": claimed.chamber_id,
                                        "request_id": claimed.request_id,
                                        "reason": claimed.reason,
                                    }),
                                );
                            }
                            None => {}
                        }
                    }
                }
            }
            Ok(resp) if resp.status().as_u16() == 401 || resp.status().as_u16() == 403 => {
                // Revoked or unauthorized token: stop polling this hub until reconfigured.
                return;
            }
            Ok(_) | Err(_) => {}
        }

        tokio::time::sleep(Duration::from_secs(backoff)).await;
        backoff = (backoff * 2).min(MAX_BACKOFF_SECS);
    }
}

#[tauri::command]
pub async fn configure_background_monitor(
    app: tauri::AppHandle,
    monitor: tauri::State<'_, BackgroundCallMonitor>,
    enabled: bool,
    targets: Vec<MonitorHubTarget>,
) -> Result<(), String> {
    let valid_targets: Vec<MonitorHubTarget> = if enabled {
        targets
            .into_iter()
            .filter(|t| !t.token.trim().is_empty() && build_events_url(&t.base_url).is_ok())
            .take(MAX_MONITOR_TARGETS)
            .collect()
    } else {
        Vec::new()
    };

    let active = enabled && !valid_targets.is_empty();
    set_android_background_monitor(&app, active)?;

    let handles: Vec<JoinHandle<()>> = valid_targets
        .into_iter()
        .map(|target| {
            let app_clone = app.clone();
            tauri::async_runtime::spawn(run_hub_monitor(app_clone, target))
        })
        .collect();
    monitor.replace(handles);
    Ok(())
}

#[tauri::command]
pub async fn cancel_call_notification(
    app: tauri::AppHandle,
    request_id: String,
) -> Result<(), String> {
    cancel_android_call_notification(&app, &request_id)
}

#[tauri::command]
pub async fn trigger_test_ring_notification(app: tauri::AppHandle) -> Result<(), String> {
    let payload = CallNotificationPayload {
        hub_id: String::new(),
        chamber_id: String::new(),
        chamber_name: "Cryochamber".into(),
        request_id: "test-ring".into(),
        subject: "Test incoming call".into(),
        brief: "Background call ring is active on this device.".into(),
        urgency: "normal".into(),
    };
    show_android_call_notification(&app, &payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sse_parser_reassembles_split_chunks_and_crlf() {
        let mut parser = SseFrameParser::default();
        assert!(parser.push_str(": keepalive\r\nevent: call_").is_empty());
        let events = parser.push_str(
            "ring\r\ndata: {\"chamber_id\":\"c1\",\"chamber_name\":\"Fugu\",\"request_id\":\"r1\",\"subject\":\"Sync\",\"brief\":\"Hi\",\"urgency\":\"urgent\"}\r\n\r\n",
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
    fn parse_bg_call_event_handles_claimed_and_ignores_other_events() {
        let claimed = parse_bg_call_event(
            "call_claimed",
            r#"{"chamber_id":"c1","request_id":"r1","reason":"answered"}"#,
        )
        .unwrap();
        assert!(matches!(
            claimed,
            BgCallEvent::Claimed(c) if c.request_id == "r1" && c.reason == "answered"
        ));
        assert!(parse_bg_call_event("status", r#"{"chamber_id":"c1"}"#).is_none());
        assert!(parse_bg_call_event("call_ring", r#"{"chamber_id":""}"#).is_none());
    }

    #[test]
    fn build_events_url_validates_scheme_and_strips_trailing_slash() {
        assert_eq!(
            build_events_url("https://hub.example:8443/").unwrap(),
            "https://hub.example:8443/api/events"
        );
        assert!(build_events_url("file:///etc/passwd").is_err());
        assert!(build_events_url("not a url").is_err());
    }
}
