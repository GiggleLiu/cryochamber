//! Durable agent-initiated voice call requests (`<chamber>/calls/requests/<id>.json`).
//!
//! Shared between the chamber daemon (which enforces outbound guardrails and
//! records requests from `cryo-agent call`), the hub file watcher (which
//! broadcasts owner-only `call_ring` / `call_claimed` SSE events), and the hub
//! voice gateway (which atomically claims requests, preloads referenced files
//! into the voice brief, and marks completed calls).

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use chrono::{NaiveDateTime, NaiveTime, TimeDelta};
use serde::{Deserialize, Serialize};

use crate::hub::voice::config::OutboundCallConfig;
use crate::persistence::{write_atomic, FileLock};

pub const CALL_TIMESTAMP_FMT: &str = "%Y-%m-%dT%H:%M:%S";
pub const MAX_SUBJECT_CHARS: usize = 160;
pub const MAX_BRIEF_CHARS: usize = 4_000;
pub const MAX_FILES: usize = 12;
pub const MAX_FILE_PATH_CHARS: usize = 512;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallUrgency {
    #[default]
    Normal,
    Urgent,
}

impl CallUrgency {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "normal" => Ok(Self::Normal),
            "urgent" => Ok(Self::Urgent),
            other => bail!("invalid urgency '{other}' (expected 'normal' or 'urgent')"),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Urgent => "urgent",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallRequestStatus {
    Ringing,
    Claimed,
    Completed,
    Declined,
    Missed,
}

impl CallRequestStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ringing => "ringing",
            Self::Claimed => "claimed",
            Self::Completed => "completed",
            Self::Declined => "declined",
            Self::Missed => "missed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallRequest {
    pub id: String,
    pub subject: String,
    pub brief: String,
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub urgency: CallUrgency,
    pub status: CallRequestStatus,
    pub created_at: String,
    pub expires_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claimed_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<String>,
}

impl CallRequest {
    pub fn created_datetime(&self) -> Option<NaiveDateTime> {
        NaiveDateTime::parse_from_str(&self.created_at, CALL_TIMESTAMP_FMT).ok()
    }

    pub fn expires_datetime(&self) -> Option<NaiveDateTime> {
        NaiveDateTime::parse_from_str(&self.expires_at, CALL_TIMESTAMP_FMT).ok()
    }

    pub fn is_expired_at(&self, now: NaiveDateTime) -> bool {
        self.expires_datetime().is_some_and(|exp| now >= exp)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimOutcome {
    Claimed(CallRequest),
    AlreadyClaimed,
    Declined,
    NotFound,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeclineOutcome {
    Declined(CallRequest),
    NotRinging,
    NotFound,
}

pub fn requests_dir(chamber_dir: &Path) -> PathBuf {
    chamber_dir.join("calls").join("requests")
}

fn lock_path(chamber_dir: &Path) -> PathBuf {
    requests_dir(chamber_dir).join(".lock")
}

pub fn request_path(chamber_dir: &Path, id: &str) -> PathBuf {
    requests_dir(chamber_dir).join(format!("{id}.json"))
}

/// Validate a call request ID before using it in a filesystem path.
pub fn is_valid_request_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Check whether `now` falls within a local-time quiet hours window like
/// `"23:00-08:00"` (crosses midnight) or `"13:00-14:00"` (same day).
/// Invalid or empty window strings return `false`.
pub fn is_in_quiet_hours(window: &str, now: NaiveTime) -> bool {
    let Some((start_raw, end_raw)) = window.trim().split_once('-') else {
        return false;
    };
    let Ok(start) = NaiveTime::parse_from_str(start_raw.trim(), "%H:%M") else {
        return false;
    };
    let Ok(end) = NaiveTime::parse_from_str(end_raw.trim(), "%H:%M") else {
        return false;
    };
    if start == end {
        return false;
    }
    if start < end {
        now >= start && now < end
    } else {
        // Crosses midnight, e.g. 23:00-08:00
        now >= start || now < end
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    trimmed.chars().take(max_chars).collect()
}

fn normalize_files(files: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for raw in files {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.chars().count() > MAX_FILE_PATH_CHARS {
            continue;
        }
        if !out.iter().any(|existing| existing == trimmed) {
            out.push(trimmed.to_string());
        }
        if out.len() >= MAX_FILES {
            break;
        }
    }
    out
}

fn load_all_unlocked(chamber_dir: &Path) -> Vec<CallRequest> {
    let dir = requests_dir(chamber_dir);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        if let Ok(raw) = std::fs::read_to_string(&path) {
            if let Ok(req) = serde_json::from_str::<CallRequest>(&raw) {
                out.push(req);
            }
        }
    }
    out.sort_by(|a, b| {
        a.created_at
            .cmp(&b.created_at)
            .then_with(|| a.id.cmp(&b.id))
    });
    out
}

fn save_unlocked(chamber_dir: &Path, req: &CallRequest) -> Result<()> {
    let dir = requests_dir(chamber_dir);
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("create call requests dir {}", dir.display()))?;
    let json = serde_json::to_string_pretty(req).context("serialize call request")?;
    write_atomic(&request_path(chamber_dir, &req.id), &json)?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnansweredReason {
    Declined,
    Missed,
    HungUpEarly,
}

/// Write a `from: cryochamber` inbox message informing the chamber agent that
/// its outbound voice call was not completed (declined, missed, or hung up
/// before speaking), and instructing it to post a concise text summary via
/// `cryo-agent send` so the operator can read and reply when free.
pub fn notify_agent_call_unanswered(
    chamber_dir: &Path,
    req: &CallRequest,
    reason: UnansweredReason,
    now: NaiveDateTime,
) -> Result<(PathBuf, crate::message::Message)> {
    let (subject, body) = match reason {
        UnansweredReason::Declined => (
            format!("Call declined: {}", req.subject),
            format!(
                "The operator declined your voice call request (\"{}\") — they cannot take a \
                 phone call right now. Please post a concise text summary in the room \
                 (`cryo-agent send`) covering the key context, options, and decision needed so \
                 they can read and reply when available.",
                req.subject
            ),
        ),
        UnansweredReason::Missed => (
            format!("Missed call: {}", req.subject),
            format!(
                "Your voice call request (\"{}\") went unanswered (missed call) — the operator \
                 may be away or unable to take a call right now. Please post a concise text \
                 summary in the room (`cryo-agent send`) covering the key context, options, and \
                 decision needed so they can review and reply asynchronously.",
                req.subject
            ),
        ),
        UnansweredReason::HungUpEarly => (
            format!("Call ended early: {}", req.subject),
            format!(
                "The operator hung up your voice call (\"{}\") before responding — they may be \
                 unable to talk right now. Please post a concise text summary in the room \
                 (`cryo-agent send`) covering the key context, options, and decision needed so \
                 they can read and reply when available.",
                req.subject
            ),
        ),
    };
    let msg = crate::message::Message {
        from: "cryochamber".to_string(),
        subject,
        body,
        timestamp: now,
        metadata: std::collections::BTreeMap::new(),
        is_question: false,
    };
    let path = crate::channel::store::MessageStore::new(chamber_dir.to_path_buf()).send_in(&msg)?;
    Ok((path, msg))
}

/// Expire any `Ringing` entries whose `expires_at <= now`, persisting `Missed`
/// status on disk, notifying the chamber agent's inbox once per expired call,
/// and returning those newly expired requests.
fn expire_stale_unlocked(
    chamber_dir: &Path,
    all: &mut [CallRequest],
    now: NaiveDateTime,
) -> Vec<CallRequest> {
    let mut expired = Vec::new();
    let now_str = now.format(CALL_TIMESTAMP_FMT).to_string();
    for req in all.iter_mut() {
        if req.status == CallRequestStatus::Ringing && req.is_expired_at(now) {
            req.status = CallRequestStatus::Missed;
            req.ended_at = Some(now_str.clone());
            if save_unlocked(chamber_dir, req).is_ok() {
                let _ =
                    notify_agent_call_unanswered(chamber_dir, req, UnansweredReason::Missed, now);
            }
            expired.push(req.clone());
        }
    }
    expired
}

/// True iff this chamber has an unhandled missed or declined agent call newer
/// than both the latest human inbox reply and any completed/active call.
pub fn has_unhandled_missed_call(
    chamber_dir: &Path,
    last_human_reply: Option<NaiveDateTime>,
    now: NaiveDateTime,
) -> bool {
    let dir = requests_dir(chamber_dir);
    if !dir.exists() {
        return false;
    }
    let all = load_all_unlocked(chamber_dir);
    if all.is_empty() {
        return false;
    }
    let latest_answered_ts = all
        .iter()
        .filter(|r| {
            matches!(
                r.status,
                CallRequestStatus::Claimed | CallRequestStatus::Completed
            )
        })
        .filter_map(|r| {
            r.claimed_at
                .as_deref()
                .and_then(|s| NaiveDateTime::parse_from_str(s, CALL_TIMESTAMP_FMT).ok())
                .or_else(|| r.created_datetime())
        })
        .max();
    let clear_watermark = match (last_human_reply, latest_answered_ts) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) | (None, Some(a)) => Some(a),
        (None, None) => None,
    };

    all.iter().any(|r| {
        let is_unhandled_state = matches!(
            r.status,
            CallRequestStatus::Missed | CallRequestStatus::Declined
        ) || (r.status == CallRequestStatus::Ringing
            && r.is_expired_at(now));
        if !is_unhandled_state {
            return false;
        }
        let Some(ts) = r
            .ended_at
            .as_deref()
            .and_then(|s| NaiveDateTime::parse_from_str(s, CALL_TIMESTAMP_FMT).ok())
            .or_else(|| r.created_datetime())
        else {
            return false;
        };
        clear_watermark.is_none_or(|wm| ts > wm)
    })
}

/// Create and persist a new outbound call request after checking guardrails
/// (`enabled`, `quiet_hours`, no active ring, and `min_interval_secs` cooldown).
pub fn create_call_request(
    chamber_dir: &Path,
    subject: &str,
    brief: &str,
    files: &[String],
    urgency: CallUrgency,
    now: NaiveDateTime,
    cfg: &OutboundCallConfig,
) -> Result<CallRequest> {
    let subject = truncate_chars(subject, MAX_SUBJECT_CHARS);
    if subject.is_empty() {
        bail!("call request refused: --subject cannot be empty.");
    }
    let brief = truncate_chars(brief, MAX_BRIEF_CHARS);
    if brief.is_empty() {
        bail!("call request refused: --brief cannot be empty.");
    }

    if !cfg.enabled {
        bail!(
            "call request refused: outbound calls are disabled in cryohub-voice.toml \
             ([outbound_calls] enabled = false). Send a message with `cryo-agent send --question` instead."
        );
    }

    if let Some(ref window) = cfg.quiet_hours {
        let bypass = urgency == CallUrgency::Urgent && cfg.urgent_bypasses_quiet_hours;
        if !bypass && is_in_quiet_hours(window, now.time()) {
            bail!(
                "call request refused: inside quiet hours ({window}). \
                 Send an async message with `cryo-agent send --question` instead."
            );
        }
    }

    let _lock = FileLock::lock_exclusive(&lock_path(chamber_dir))
        .context("lock call requests directory")?;

    let mut all = load_all_unlocked(chamber_dir);
    let _ = expire_stale_unlocked(chamber_dir, &mut all, now);

    if all.iter().any(|r| r.status == CallRequestStatus::Ringing) {
        bail!(
            "call request refused: a call request is already ringing for this chamber. \
             Wait for it to be answered or expire before placing another call."
        );
    }

    if cfg.min_interval_secs > 0 {
        if let Some(latest) = all.iter().filter_map(|r| r.created_datetime()).max() {
            let elapsed = (now - latest).num_seconds();
            if elapsed >= 0 && (elapsed as u64) < cfg.min_interval_secs {
                let remaining = cfg.min_interval_secs - elapsed as u64;
                bail!(
                    "call request refused: cooldown active ({remaining}s remaining before another \
                     outbound call is allowed). Send a text message with `cryo-agent send --question` instead."
                );
            }
        }
    }

    let timeout_secs = cfg.ring_timeout_secs.clamp(15, 600) as i64;
    let expires = now + TimeDelta::seconds(timeout_secs);
    let req = CallRequest {
        id: uuid::Uuid::new_v4().to_string(),
        subject,
        brief,
        files: normalize_files(files),
        urgency,
        status: CallRequestStatus::Ringing,
        created_at: now.format(CALL_TIMESTAMP_FMT).to_string(),
        expires_at: expires.format(CALL_TIMESTAMP_FMT).to_string(),
        claimed_at: None,
        ended_at: None,
    };
    save_unlocked(chamber_dir, &req)?;
    Ok(req)
}

/// Read a single call request by ID (read-only peek; adjusts status to `Missed`
/// in memory if its ring window has elapsed).
pub fn peek_call_request(chamber_dir: &Path, id: &str, now: NaiveDateTime) -> Option<CallRequest> {
    if !is_valid_request_id(id) {
        return None;
    }
    let raw = std::fs::read_to_string(request_path(chamber_dir, id)).ok()?;
    let mut req: CallRequest = serde_json::from_str(&raw).ok()?;
    if req.status == CallRequestStatus::Ringing && req.is_expired_at(now) {
        req.status = CallRequestStatus::Missed;
    }
    Some(req)
}

/// List all currently `Ringing` requests in `chamber_dir`, expiring any stale
/// `Ringing` entries to `Missed` on disk. Returns `(ringing, newly_expired)`.
pub fn list_ringing(
    chamber_dir: &Path,
    now: NaiveDateTime,
) -> Result<(Vec<CallRequest>, Vec<CallRequest>)> {
    let dir = requests_dir(chamber_dir);
    if !dir.exists() {
        return Ok((Vec::new(), Vec::new()));
    }
    let _lock = FileLock::lock_exclusive(&lock_path(chamber_dir))
        .context("lock call requests directory")?;
    let mut all = load_all_unlocked(chamber_dir);
    let expired = expire_stale_unlocked(chamber_dir, &mut all, now);
    let ringing = all
        .into_iter()
        .filter(|r| r.status == CallRequestStatus::Ringing)
        .collect();
    Ok((ringing, expired))
}

/// Atomically claim a call request for a live voice session.
///
/// - `Ringing` or `Missed` transitions to `Claimed` (so answering right as a
///   ring expires or tapping "Call back" on a missed card always works).
/// - When `allow_callback` is true, `Declined` and `Completed` may also start
///   a fresh callback session using the original brief.
/// - `Claimed` always returns [`ClaimOutcome::AlreadyClaimed`] so two devices
///   cannot double-answer the same live call simultaneously.
pub fn claim_call_request(
    chamber_dir: &Path,
    id: &str,
    now: NaiveDateTime,
    allow_callback: bool,
) -> Result<ClaimOutcome> {
    if !is_valid_request_id(id) {
        return Ok(ClaimOutcome::NotFound);
    }
    let path = request_path(chamber_dir, id);
    if !path.exists() {
        return Ok(ClaimOutcome::NotFound);
    }
    let _lock = FileLock::lock_exclusive(&lock_path(chamber_dir))
        .context("lock call requests directory")?;
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return Ok(ClaimOutcome::NotFound);
    };
    let mut req: CallRequest =
        serde_json::from_str(&raw).with_context(|| format!("parse {}", path.display()))?;

    match req.status {
        CallRequestStatus::Claimed => return Ok(ClaimOutcome::AlreadyClaimed),
        CallRequestStatus::Declined if !allow_callback => return Ok(ClaimOutcome::Declined),
        CallRequestStatus::Completed if !allow_callback => return Ok(ClaimOutcome::AlreadyClaimed),
        CallRequestStatus::Ringing
        | CallRequestStatus::Missed
        | CallRequestStatus::Declined
        | CallRequestStatus::Completed => {}
    }

    req.status = CallRequestStatus::Claimed;
    req.claimed_at = Some(now.format(CALL_TIMESTAMP_FMT).to_string());
    req.ended_at = None;
    save_unlocked(chamber_dir, &req)?;
    Ok(ClaimOutcome::Claimed(req))
}

/// Atomically decline a currently `Ringing` call request.
pub fn decline_call_request(
    chamber_dir: &Path,
    id: &str,
    now: NaiveDateTime,
) -> Result<DeclineOutcome> {
    if !is_valid_request_id(id) {
        return Ok(DeclineOutcome::NotFound);
    }
    let path = request_path(chamber_dir, id);
    if !path.exists() {
        return Ok(DeclineOutcome::NotFound);
    }
    let _lock = FileLock::lock_exclusive(&lock_path(chamber_dir))
        .context("lock call requests directory")?;
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return Ok(DeclineOutcome::NotFound);
    };
    let mut req: CallRequest =
        serde_json::from_str(&raw).with_context(|| format!("parse {}", path.display()))?;

    if req.status != CallRequestStatus::Ringing {
        return Ok(DeclineOutcome::NotRinging);
    }
    req.status = CallRequestStatus::Declined;
    req.ended_at = Some(now.format(CALL_TIMESTAMP_FMT).to_string());
    save_unlocked(chamber_dir, &req)?;
    Ok(DeclineOutcome::Declined(req))
}

/// Mark a `Claimed` call request as `Completed` (or `Missed` if the operator
/// hung up early before speaking) once its voice session ends.
pub fn finish_call_request(
    chamber_dir: &Path,
    id: &str,
    final_status: CallRequestStatus,
    now: NaiveDateTime,
) -> Result<()> {
    if !is_valid_request_id(id) {
        return Ok(());
    }
    let path = request_path(chamber_dir, id);
    if !path.exists() {
        return Ok(());
    }
    let _lock = FileLock::lock_exclusive(&lock_path(chamber_dir))
        .context("lock call requests directory")?;
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return Ok(());
    };
    let mut req: CallRequest =
        serde_json::from_str(&raw).with_context(|| format!("parse {}", path.display()))?;
    if req.status == CallRequestStatus::Claimed {
        req.status = final_status;
        req.ended_at = Some(now.format(CALL_TIMESTAMP_FMT).to_string());
        save_unlocked(chamber_dir, &req)?;
    }
    Ok(())
}

/// Mark a `Claimed` call request as `Completed` once its voice session ends.
pub fn complete_call_request(chamber_dir: &Path, id: &str, now: NaiveDateTime) -> Result<()> {
    finish_call_request(chamber_dir, id, CallRequestStatus::Completed, now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn dt(h: u32, m: u32, s: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, 6, 1)
            .unwrap()
            .and_hms_opt(h, m, s)
            .unwrap()
    }

    #[test]
    fn quiet_hours_handles_midnight_and_same_day_windows() {
        let t = |h, m| NaiveTime::from_hms_opt(h, m, 0).unwrap();
        assert!(is_in_quiet_hours("23:00-08:00", t(23, 30)));
        assert!(is_in_quiet_hours("23:00-08:00", t(3, 15)));
        assert!(!is_in_quiet_hours("23:00-08:00", t(8, 0)));
        assert!(!is_in_quiet_hours("23:00-08:00", t(15, 0)));

        assert!(is_in_quiet_hours("13:00-14:00", t(13, 30)));
        assert!(!is_in_quiet_hours("13:00-14:00", t(14, 0)));
        assert!(!is_in_quiet_hours("invalid", t(13, 30)));
    }

    #[test]
    fn create_enforces_disabled_quiet_hours_and_cooldown() {
        let dir = tempfile::tempdir().unwrap();
        let disabled = OutboundCallConfig {
            enabled: false,
            ..Default::default()
        };
        let err = create_call_request(
            dir.path(),
            "Topic",
            "Brief",
            &[],
            CallUrgency::Normal,
            dt(12, 0, 0),
            &disabled,
        )
        .unwrap_err();
        assert!(err.to_string().contains("disabled"));

        let quiet = OutboundCallConfig {
            quiet_hours: Some("23:00-08:00".into()),
            urgent_bypasses_quiet_hours: false,
            ..Default::default()
        };
        assert!(create_call_request(
            dir.path(),
            "Late check",
            "Brief",
            &[],
            CallUrgency::Urgent,
            dt(23, 30, 0),
            &quiet,
        )
        .is_err());

        let quiet_bypass = OutboundCallConfig {
            quiet_hours: Some("23:00-08:00".into()),
            urgent_bypasses_quiet_hours: true,
            min_interval_secs: 300,
            ring_timeout_secs: 90,
            enabled: true,
            ..Default::default()
        };
        let req = create_call_request(
            dir.path(),
            "Prod outage",
            "Server crashed",
            &["src/main.rs".into()],
            CallUrgency::Urgent,
            dt(23, 30, 0),
            &quiet_bypass,
        )
        .unwrap();
        assert_eq!(req.status, CallRequestStatus::Ringing);

        // Concurrent ring refused.
        let err = create_call_request(
            dir.path(),
            "Second",
            "Brief",
            &[],
            CallUrgency::Urgent,
            dt(23, 30, 10),
            &quiet_bypass,
        )
        .unwrap_err();
        assert!(err.to_string().contains("already ringing"));

        // After expiry (90s), cooldown (300s) still blocks until 5 minutes pass.
        let err = create_call_request(
            dir.path(),
            "Second",
            "Brief",
            &[],
            CallUrgency::Urgent,
            dt(23, 32, 0),
            &quiet_bypass,
        )
        .unwrap_err();
        assert!(err.to_string().contains("cooldown active"));

        // After cooldown elapses, a fresh call succeeds.
        let second = create_call_request(
            dir.path(),
            "Follow-up",
            "All clear?",
            &[],
            CallUrgency::Urgent,
            dt(23, 35, 1),
            &quiet_bypass,
        )
        .unwrap();
        assert_ne!(second.id, req.id);
    }

    #[test]
    fn claim_decline_expire_and_complete_transitions() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = OutboundCallConfig {
            min_interval_secs: 0,
            ring_timeout_secs: 60,
            ..Default::default()
        };
        let req = create_call_request(
            dir.path(),
            "Design review",
            "Need to pick between A and B",
            &["src/lib.rs".into()],
            CallUrgency::Normal,
            dt(10, 0, 0),
            &cfg,
        )
        .unwrap();

        // Listed while ringing.
        let (ringing, expired) = list_ringing(dir.path(), dt(10, 0, 30)).unwrap();
        assert_eq!(ringing.len(), 1);
        assert!(expired.is_empty());

        // First device claims; second device gets AlreadyClaimed.
        assert!(matches!(
            claim_call_request(dir.path(), &req.id, dt(10, 0, 35), false).unwrap(),
            ClaimOutcome::Claimed(_)
        ));
        assert_eq!(
            claim_call_request(dir.path(), &req.id, dt(10, 0, 36), false).unwrap(),
            ClaimOutcome::AlreadyClaimed
        );

        // Complete transitions Claimed -> Completed.
        complete_call_request(dir.path(), &req.id, dt(10, 5, 0)).unwrap();
        let done = peek_call_request(dir.path(), &req.id, dt(10, 5, 1)).unwrap();
        assert_eq!(done.status, CallRequestStatus::Completed);

        // Callback on completed works only when allow_callback is true.
        assert_eq!(
            claim_call_request(dir.path(), &req.id, dt(10, 6, 0), false).unwrap(),
            ClaimOutcome::AlreadyClaimed
        );
        assert!(matches!(
            claim_call_request(dir.path(), &req.id, dt(10, 6, 0), true).unwrap(),
            ClaimOutcome::Claimed(_)
        ));

        // Second request expires to Missed and supports callback.
        let req2 = create_call_request(
            dir.path(),
            "Missed call",
            "Quick sync",
            &[],
            CallUrgency::Normal,
            dt(11, 0, 0),
            &cfg,
        )
        .unwrap();
        let (ringing, expired) = list_ringing(dir.path(), dt(11, 1, 5)).unwrap();
        assert!(ringing.is_empty());
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].status, CallRequestStatus::Missed);
        assert!(matches!(
            claim_call_request(dir.path(), &req2.id, dt(11, 2, 0), true).unwrap(),
            ClaimOutcome::Claimed(_)
        ));

        // Third request declined.
        let req3 = create_call_request(
            dir.path(),
            "Declined call",
            "Not urgent",
            &[],
            CallUrgency::Normal,
            dt(12, 0, 0),
            &cfg,
        )
        .unwrap();
        assert!(matches!(
            decline_call_request(dir.path(), &req3.id, dt(12, 0, 10)).unwrap(),
            DeclineOutcome::Declined(_)
        ));
        assert_eq!(
            decline_call_request(dir.path(), &req3.id, dt(12, 0, 11)).unwrap(),
            DeclineOutcome::NotRinging
        );
    }

    #[test]
    fn rejects_invalid_request_ids() {
        assert!(!is_valid_request_id(""));
        assert!(!is_valid_request_id("../secret"));
        assert!(!is_valid_request_id("a/b"));
        assert!(is_valid_request_id("550e8400-e29b-41d4-a716-446655440000"));
    }
}
