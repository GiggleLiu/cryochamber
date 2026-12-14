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
    /// Staged locally while the corresponding outbox card is being written;
    /// invisible to ring watchers until activated to `Ringing`.
    Creating,
    Ringing,
    Claimed,
    Completed,
    Declined,
    Missed,
}

impl CallRequestStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Creating => "creating",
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
    /// Unique identifier for an in-flight claim/ticket reservation so only the
    /// owning ticket or voice session can commit, release, or finish it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reservation_id: Option<String>,
    /// Deadline by which a reserved voice ticket must upgrade to a live WS
    /// session before the reservation expires and restores the call request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reservation_expires_at: Option<String>,
    /// Status before the current claim/reservation so releasing an un-upgraded
    /// reservation can restore `Ringing` (or a callback's prior status).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_status: Option<CallRequestStatus>,
    /// Terminal unanswered reason waiting for inbox notification delivery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unanswered_reason: Option<UnansweredReason>,
    /// True once the unanswered-call inbox wake has been durably written (or
    /// verified already present on disk).
    #[serde(default)]
    pub unanswered_notified: bool,
    /// True once the owner explicitly dismissed this missed/declined call
    /// notification (hides the Missed call badge & hotline strip without
    /// altering historical timeline status).
    #[serde(default, skip_serializing_if = "is_false")]
    pub dismissed: bool,
}

fn is_false(v: &bool) -> bool {
    !*v
}

impl CallRequest {
    pub fn created_datetime(&self) -> Option<NaiveDateTime> {
        NaiveDateTime::parse_from_str(&self.created_at, CALL_TIMESTAMP_FMT).ok()
    }

    pub fn expires_datetime(&self) -> Option<NaiveDateTime> {
        NaiveDateTime::parse_from_str(&self.expires_at, CALL_TIMESTAMP_FMT).ok()
    }

    pub fn reservation_expires_datetime(&self) -> Option<NaiveDateTime> {
        self.reservation_expires_at
            .as_deref()
            .and_then(|s| NaiveDateTime::parse_from_str(s, CALL_TIMESTAMP_FMT).ok())
    }

    pub fn is_expired_at(&self, now: NaiveDateTime) -> bool {
        self.expires_datetime().is_some_and(|exp| now >= exp)
    }

    pub fn is_reservation_expired_at(&self, now: NaiveDateTime) -> bool {
        self.status == CallRequestStatus::Claimed
            && self
                .reservation_expires_datetime()
                .is_some_and(|exp| now >= exp)
    }

    /// Compute an unambiguous UTC epoch-millisecond deadline for clients
    /// (Android `setTimeoutAfter` and browser/iOS ring timers).
    pub fn expires_at_utc_ms(&self, now_local: NaiveDateTime) -> i64 {
        let remaining_ms = self
            .expires_datetime()
            .map(|exp| (exp - now_local).num_milliseconds().max(0))
            .unwrap_or(0);
        chrono::Utc::now().timestamp_millis() + remaining_ms
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimOutcome {
    Claimed(Box<CallRequest>),
    AlreadyClaimed,
    Declined,
    NotFound,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReleaseOutcome {
    RestoredRinging(CallRequest),
    ExpiredToMissed(CallRequest),
    RestoredOther(CallRequest),
    NotMatching,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeclineOutcome {
    Declined(Box<CallRequest>),
    NotRinging,
    NotFound,
}

pub fn requests_dir(chamber_dir: &Path) -> PathBuf {
    chamber_dir.join("calls").join("requests")
}

/// Keep the call-request advisory lock under `.cryo/` (outside `calls/`) so
/// `cryo reset` archiving `calls/` never splits lock inodes across processes.
fn lock_path(chamber_dir: &Path) -> PathBuf {
    chamber_dir.join(".cryo").join(".call-requests.lock")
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

/// Strictly parse a local-time quiet hours window like `"23:00-08:00"` or
/// `"13:00-14:00"`. Rejects malformed syntax and zero-length windows.
pub fn validate_quiet_hours(window: &str) -> Result<(NaiveTime, NaiveTime)> {
    let trimmed = window.trim();
    let Some((start_raw, end_raw)) = trimmed.split_once('-') else {
        bail!("invalid quiet_hours '{trimmed}' (expected HH:MM-HH:MM, e.g. 23:00-08:00)");
    };
    let start = NaiveTime::parse_from_str(start_raw.trim(), "%H:%M").with_context(|| {
        format!("invalid quiet_hours start time in '{trimmed}' (expected HH:MM-HH:MM)")
    })?;
    let end = NaiveTime::parse_from_str(end_raw.trim(), "%H:%M").with_context(|| {
        format!("invalid quiet_hours end time in '{trimmed}' (expected HH:MM-HH:MM)")
    })?;
    if start == end {
        bail!("invalid quiet_hours '{trimmed}': start and end times cannot be identical");
    }
    Ok((start, end))
}

/// Check whether `now` falls within a local-time quiet hours window like
/// `"23:00-08:00"` (crosses midnight) or `"13:00-14:00"` (same day).
/// Invalid or empty window strings return `false`.
pub fn is_in_quiet_hours(window: &str, now: NaiveTime) -> bool {
    let Ok((start, end)) = validate_quiet_hours(window) else {
        return false;
    };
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

fn normalize_files(files: &[String]) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for raw in files {
        if raw.contains(['\r', '\n', '\0']) {
            bail!("call request refused: --file paths cannot contain newlines or NUL bytes.");
        }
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
    Ok(out)
}

fn load_request_from_path(path: &Path) -> Result<CallRequest> {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| anyhow::anyhow!("invalid call request filename {}", path.display()))?;
    if !is_valid_request_id(stem) {
        bail!("invalid call request filename stem '{stem}'");
    }
    let raw = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let req: CallRequest =
        serde_json::from_str(&raw).with_context(|| format!("parse {}", path.display()))?;
    if !is_valid_request_id(&req.id) || req.id != stem {
        bail!(
            "call request id '{}' does not match filename stem '{stem}'",
            req.id
        );
    }
    Ok(req)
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
        // Skip staging temp files created by atomic replace.
        if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with('.'))
        {
            continue;
        }
        match load_request_from_path(&path) {
            Ok(req) => out.push(req),
            Err(err) => {
                eprintln!(
                    "Warning: ignoring malformed call request {}: {err:#}",
                    path.display()
                );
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
    if !is_valid_request_id(&req.id) {
        bail!(
            "refusing to persist call request with invalid id '{}'",
            req.id
        );
    }
    let dir = requests_dir(chamber_dir);
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("create call requests dir {}", dir.display()))?;
    let json = serde_json::to_string_pretty(req).context("serialize call request")?;
    write_atomic(&request_path(chamber_dir, &req.id), &json)?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnansweredReason {
    Declined,
    Missed,
    HungUpEarly,
}

fn unanswered_notification_already_written(chamber_dir: &Path, request_id: &str) -> bool {
    let store = crate::channel::store::MessageStore::new(chamber_dir.to_path_buf());
    let matches_req = |msg: &crate::message::Message| {
        msg.metadata.get("kind").map(String::as_str) == Some("call_unanswered")
            && msg.metadata.get("call_request_id").map(String::as_str) == Some(request_id)
    };
    if let Ok(inbox) = store.read_inbox_readonly_named() {
        if inbox.iter().any(|(_, m)| matches_req(m)) {
            return true;
        }
    }
    if let Ok(archive) = store.read_inbox_archive_named() {
        if archive.iter().any(|(_, m)| matches_req(m)) {
            return true;
        }
    }
    false
}

/// Write a `from: cryochamber` inbox message informing the chamber agent that
/// its outbound voice call was not completed (declined, missed, or hung up
/// before speaking), and instructing it to post a concise text summary via
/// `cryo-agent send` so the operator can read and reply when free.
///
/// Idempotent per `req.id`: checks both live inbox and inbox archive for an
/// existing `call_unanswered` notification with the same `call_request_id`
/// before writing. Returns `Ok(None)` if already delivered.
pub fn notify_agent_call_unanswered(
    chamber_dir: &Path,
    req: &CallRequest,
    reason: UnansweredReason,
    now: NaiveDateTime,
) -> Result<Option<(PathBuf, crate::message::Message)>> {
    if unanswered_notification_already_written(chamber_dir, &req.id) {
        return Ok(None);
    }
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
    let mut metadata = std::collections::BTreeMap::new();
    metadata.insert("kind".into(), "call_unanswered".into());
    metadata.insert("call_request_id".into(), req.id.clone());
    let msg = crate::message::Message {
        from: "cryochamber".to_string(),
        subject,
        body,
        timestamp: now,
        metadata,
        is_question: false,
    };
    let path = crate::channel::store::MessageStore::new(chamber_dir.to_path_buf()).send_in(&msg)?;
    Ok(Some((path, msg)))
}

fn try_deliver_pending_unanswered_unlocked(
    chamber_dir: &Path,
    req: &mut CallRequest,
    now: NaiveDateTime,
) -> Option<(PathBuf, crate::message::Message)> {
    if req.unanswered_notified {
        return None;
    }
    let reason = req.unanswered_reason?;
    match notify_agent_call_unanswered(chamber_dir, req, reason, now) {
        Ok(written) => {
            req.unanswered_notified = true;
            let _ = save_unlocked(chamber_dir, req);
            written
        }
        Err(err) => {
            eprintln!(
                "Warning: failed to deliver unanswered-call inbox notice for {} (will retry): {err:#}",
                req.id
            );
            None
        }
    }
}

/// Apply reservation expiry to a single request in memory (returns true if mutated).
fn apply_reservation_expiry(req: &mut CallRequest, now: NaiveDateTime) -> bool {
    if !req.is_reservation_expired_at(now) {
        return false;
    }
    let prev = req
        .prior_status
        .take()
        .unwrap_or(CallRequestStatus::Ringing);
    req.reservation_id = None;
    req.reservation_expires_at = None;
    if prev == CallRequestStatus::Ringing {
        if req.is_expired_at(now) {
            req.status = CallRequestStatus::Missed;
            req.ended_at = Some(req.expires_at.clone());
            if !req.unanswered_notified {
                req.unanswered_reason = Some(UnansweredReason::Missed);
            }
        } else {
            req.status = CallRequestStatus::Ringing;
            req.claimed_at = None;
            req.ended_at = None;
        }
    } else {
        req.status = prev;
    }
    true
}

/// Expire any `Ringing` entries whose `expires_at <= now` and any un-upgraded
/// `Claimed` ticket reservations whose `reservation_expires_at <= now`,
/// persisting `Missed` / restored status on disk, retrying any pending
/// unanswered-call inbox notifications, and returning newly expired requests.
fn expire_stale_unlocked(
    chamber_dir: &Path,
    all: &mut [CallRequest],
    now: NaiveDateTime,
) -> Vec<CallRequest> {
    let mut expired = Vec::new();
    for req in all.iter_mut() {
        // Clean up abandoned `Creating` staging records older than 60s.
        if req.status == CallRequestStatus::Creating {
            if let Some(created) = req.created_datetime() {
                if (now - created).num_seconds() >= 60 {
                    let _ = std::fs::remove_file(request_path(chamber_dir, &req.id));
                }
            }
            continue;
        }

        // Release any un-upgraded voice ticket reservations that expired before WS start.
        if req.is_reservation_expired_at(now) {
            let mut candidate = req.clone();
            apply_reservation_expiry(&mut candidate, now);
            if save_unlocked(chamber_dir, &candidate).is_ok() {
                *req = candidate;
                if req.status == CallRequestStatus::Missed {
                    let _ = try_deliver_pending_unanswered_unlocked(chamber_dir, req, now);
                    expired.push(req.clone());
                }
            }
            continue;
        }

        if req.status == CallRequestStatus::Ringing && req.is_expired_at(now) {
            let mut candidate = req.clone();
            candidate.status = CallRequestStatus::Missed;
            // Use the scheduled expiration timestamp (not sweep time) so the
            // missed-call watermark is deterministic regardless of hub downtime.
            candidate.ended_at = Some(candidate.expires_at.clone());
            if !candidate.unanswered_notified {
                candidate.unanswered_reason = Some(UnansweredReason::Missed);
            }
            if save_unlocked(chamber_dir, &candidate).is_ok() {
                *req = candidate;
                let _ = try_deliver_pending_unanswered_unlocked(chamber_dir, req, now);
                expired.push(req.clone());
            }
            continue;
        }

        // Retry any previously persisted terminal unanswered notification that
        // failed to reach the inbox on an earlier attempt.
        if matches!(
            req.status,
            CallRequestStatus::Missed | CallRequestStatus::Declined
        ) && !req.unanswered_notified
            && req.unanswered_reason.is_some()
        {
            let _ = try_deliver_pending_unanswered_unlocked(chamber_dir, req, now);
        }
    }
    expired
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissedCallSummary {
    pub request_id: String,
    pub subject: String,
    pub urgency: CallUrgency,
    pub created_at: String,
}

/// Most recent unhandled missed or declined agent call newer than (or at the
/// same second as) both the latest human inbox reply and any completed/active
/// call. Used by `/api/chambers` so clients have an authoritative `request_id`
/// for callbacks even before room history loads.
pub fn latest_unhandled_missed_call(
    chamber_dir: &Path,
    last_human_reply: Option<NaiveDateTime>,
    now: NaiveDateTime,
) -> Option<MissedCallSummary> {
    let dir = requests_dir(chamber_dir);
    if !dir.exists() {
        return None;
    }
    let all = load_all_unlocked(chamber_dir);
    if all.is_empty() {
        return None;
    }
    let latest_answered_ts = all
        .iter()
        .filter(|r| {
            matches!(
                r.status,
                CallRequestStatus::Claimed | CallRequestStatus::Completed
            ) && !r.is_reservation_expired_at(now)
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

    all.into_iter()
        .filter_map(|r| {
            if r.dismissed {
                return None;
            }
            let is_unhandled_state = matches!(
                r.status,
                CallRequestStatus::Missed | CallRequestStatus::Declined
            ) || (r.status == CallRequestStatus::Ringing
                && r.is_expired_at(now))
                || (r.is_reservation_expired_at(now)
                    && r.prior_status.unwrap_or(CallRequestStatus::Ringing)
                        == CallRequestStatus::Ringing
                    && r.is_expired_at(now));
            if !is_unhandled_state {
                return None;
            }
            let ts = r
                .ended_at
                .as_deref()
                .and_then(|s| NaiveDateTime::parse_from_str(s, CALL_TIMESTAMP_FMT).ok())
                .or_else(|| r.expires_datetime())
                .or_else(|| r.created_datetime())?;
            // Consistent with `has_unanswered_question`: timestamps have 1-second
            // precision, so same-second equality does not prove the reply came after.
            if !clear_watermark.is_none_or(|wm| ts >= wm) {
                return None;
            }
            Some((ts, r))
        })
        .max_by(|(ts_a, a), (ts_b, b)| {
            ts_a.cmp(ts_b)
                .then_with(|| a.created_at.cmp(&b.created_at))
                .then_with(|| a.id.cmp(&b.id))
        })
        .map(|(_, r)| MissedCallSummary {
            request_id: r.id,
            subject: r.subject,
            urgency: r.urgency,
            created_at: r.created_at,
        })
}

/// True iff this chamber has an unhandled missed or declined agent call newer
/// than (or at the same second as) both the latest human inbox reply and any
/// completed/active call.
pub fn has_unhandled_missed_call(
    chamber_dir: &Path,
    last_human_reply: Option<NaiveDateTime>,
    now: NaiveDateTime,
) -> bool {
    latest_unhandled_missed_call(chamber_dir, last_human_reply, now).is_some()
}

/// Stage a new outbound call request in `Creating` status after checking all
/// guardrails (`enabled`, `quiet_hours`, no active ring, and cooldown). Call
/// [`activate_call_request`] once the companion outbox card is durably written,
/// or [`abort_staged_call_request`] if outbox publication fails.
pub fn stage_call_request(
    chamber_dir: &Path,
    subject: &str,
    brief: &str,
    files: &[String],
    urgency: CallUrgency,
    now: NaiveDateTime,
    cfg: &OutboundCallConfig,
) -> Result<CallRequest> {
    if subject.contains(['\r', '\n', '\0']) {
        bail!("call request refused: --subject must be a single line without newlines.");
    }
    let subject = truncate_chars(subject, MAX_SUBJECT_CHARS);
    if subject.is_empty() {
        bail!("call request refused: --subject cannot be empty.");
    }
    let brief = truncate_chars(brief, MAX_BRIEF_CHARS);
    if brief.is_empty() {
        bail!("call request refused: --brief cannot be empty.");
    }
    let files = normalize_files(files)?;

    if !cfg.enabled {
        bail!(
            "call request refused: outbound calls are disabled in cryohub-voice.toml \
             ([outbound_calls] enabled = false). Send a text message with `cryo-agent send` instead."
        );
    }

    if let Some(ref window) = cfg.quiet_hours {
        let trimmed = window.trim();
        if !trimmed.is_empty() {
            // Fail closed on malformed quiet_hours syntax.
            validate_quiet_hours(trimmed).context("call request refused: invalid quiet_hours")?;
            let bypass = urgency == CallUrgency::Urgent && cfg.urgent_bypasses_quiet_hours;
            if !bypass && is_in_quiet_hours(trimmed, now.time()) {
                bail!(
                    "call request refused: inside quiet hours ({trimmed}). \
                     Send an async text message with `cryo-agent send` instead."
                );
            }
        }
    }

    let _lock = FileLock::lock_exclusive(&lock_path(chamber_dir))
        .context("lock call requests directory")?;

    let mut all = load_all_unlocked(chamber_dir);
    let _ = expire_stale_unlocked(chamber_dir, &mut all, now);

    if all.iter().any(|r| {
        matches!(
            r.status,
            CallRequestStatus::Ringing | CallRequestStatus::Creating
        )
    }) {
        bail!(
            "call request refused: a call request is already ringing for this chamber. \
             Wait for it to be answered or expire before placing another call."
        );
    }

    if cfg.min_interval_secs > 0 {
        if let Some(latest) = all
            .iter()
            .filter(|r| r.status != CallRequestStatus::Creating)
            .filter_map(|r| r.created_datetime())
            .max()
        {
            let elapsed = (now - latest).num_seconds();
            // Handle backward clock adjustments (DST / NTP) conservatively so a
            // short clock rollback cannot silently disable cooldown.
            if elapsed < 0 && (-elapsed) < 86_400 {
                bail!(
                    "call request refused: cooldown active (clock moved backward by {}s since last call). \
                     Send a text message with `cryo-agent send` instead.",
                    -elapsed
                );
            }
            if elapsed >= 0 && (elapsed as u64) < cfg.min_interval_secs {
                let remaining = cfg.min_interval_secs - elapsed as u64;
                bail!(
                    "call request refused: cooldown active ({remaining}s remaining before another \
                     outbound call is allowed). Send a text message with `cryo-agent send` instead."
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
        files,
        urgency,
        status: CallRequestStatus::Creating,
        created_at: now.format(CALL_TIMESTAMP_FMT).to_string(),
        expires_at: expires.format(CALL_TIMESTAMP_FMT).to_string(),
        claimed_at: None,
        ended_at: None,
        reservation_id: None,
        reservation_expires_at: None,
        prior_status: None,
        unanswered_reason: None,
        unanswered_notified: false,
        dismissed: false,
    };
    save_unlocked(chamber_dir, &req)?;
    Ok(req)
}

/// Promote a staged `Creating` request to `Ringing` so watchers can ring devices.
pub fn activate_call_request(chamber_dir: &Path, id: &str) -> Result<CallRequest> {
    if !is_valid_request_id(id) {
        bail!("invalid call request id '{id}'");
    }
    let _lock = FileLock::lock_exclusive(&lock_path(chamber_dir))
        .context("lock call requests directory")?;
    let path = request_path(chamber_dir, id);
    let mut req = load_request_from_path(&path)?;
    if req.status == CallRequestStatus::Creating {
        req.status = CallRequestStatus::Ringing;
        save_unlocked(chamber_dir, &req)?;
    }
    Ok(req)
}

/// Remove a staged `Creating` request when outbox publication fails so no
/// orphan ring or cooldown entry remains on disk.
pub fn abort_staged_call_request(chamber_dir: &Path, id: &str) {
    if !is_valid_request_id(id) {
        return;
    }
    if let Ok(_lock) = FileLock::lock_exclusive(&lock_path(chamber_dir)) {
        let path = request_path(chamber_dir, id);
        if let Ok(req) = load_request_from_path(&path) {
            if req.status == CallRequestStatus::Creating {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}

/// Create and persist a new outbound call request immediately in `Ringing`
/// status after checking guardrails.
pub fn create_call_request(
    chamber_dir: &Path,
    subject: &str,
    brief: &str,
    files: &[String],
    urgency: CallUrgency,
    now: NaiveDateTime,
    cfg: &OutboundCallConfig,
) -> Result<CallRequest> {
    let staged = stage_call_request(chamber_dir, subject, brief, files, urgency, now, cfg)?;
    activate_call_request(chamber_dir, &staged.id)
}

/// Read a single call request by ID (read-only peek; adjusts status in memory
/// if its ring window or ticket reservation has elapsed).
pub fn peek_call_request(chamber_dir: &Path, id: &str, now: NaiveDateTime) -> Option<CallRequest> {
    if !is_valid_request_id(id) {
        return None;
    }
    let mut req = load_request_from_path(&request_path(chamber_dir, id)).ok()?;
    if req.status == CallRequestStatus::Creating {
        return None;
    }
    apply_reservation_expiry(&mut req, now);
    if req.status == CallRequestStatus::Ringing && req.is_expired_at(now) {
        req.status = CallRequestStatus::Missed;
    }
    Some(req)
}

/// Side-effect-free snapshot of currently `Ringing` requests (used on SSE
/// connect so snapshots never swallow expiration transitions from the watcher).
pub fn list_ringing_readonly(chamber_dir: &Path, now: NaiveDateTime) -> Vec<CallRequest> {
    let dir = requests_dir(chamber_dir);
    if !dir.exists() {
        return Vec::new();
    }
    load_all_unlocked(chamber_dir)
        .into_iter()
        .filter_map(|mut r| {
            apply_reservation_expiry(&mut r, now);
            (r.status == CallRequestStatus::Ringing && !r.is_expired_at(now)).then_some(r)
        })
        .collect()
}

/// List all currently `Ringing` requests in `chamber_dir`, expiring any stale
/// `Ringing` entries (or expired un-upgraded reservations) on disk and retrying
/// pending unanswered notifications. Returns `(ringing, newly_expired)`.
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

/// Daemon-side sweep for overdue call requests and pending unanswered-call
/// notifications so headless or hub-offline chambers still expire rings and
/// wake their agent.
pub fn sweep_call_requests(chamber_dir: &Path, now: NaiveDateTime) -> Result<Vec<CallRequest>> {
    let (_, expired) = list_ringing(chamber_dir, now)?;
    Ok(expired)
}

/// Return the earliest expiration timestamp among currently `Ringing` (or
/// reserved `Claimed`) requests so the daemon can schedule an idle wakeup
/// without polling disk when no hub is running.
pub fn next_call_expiry(chamber_dir: &Path) -> Option<NaiveDateTime> {
    let dir = requests_dir(chamber_dir);
    if !dir.exists() {
        return None;
    }
    load_all_unlocked(chamber_dir)
        .into_iter()
        .filter_map(|r| match r.status {
            CallRequestStatus::Ringing => r.expires_datetime(),
            CallRequestStatus::Claimed => r.reservation_expires_datetime(),
            _ => None,
        })
        .min()
}

/// Atomically reserve a call request while minting a voice ticket.
///
/// The reservation expires automatically after `reservation_ttl_secs` if the
/// caller never upgrades to a WebSocket session (browser closed, 429 cap,
/// dropped HTTP response, or hub restart), preventing calls from being
/// permanently stranded in `Claimed`.
pub fn reserve_call_request(
    chamber_dir: &Path,
    id: &str,
    now: NaiveDateTime,
    reservation_ttl_secs: u64,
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
    if !path.exists() {
        return Ok(ClaimOutcome::NotFound);
    }
    let mut req = load_request_from_path(&path)?;

    // Expire any stale un-upgraded reservation first so a previous abandoned
    // ticket never permanently blocks a retry.
    if apply_reservation_expiry(&mut req, now) {
        save_unlocked(chamber_dir, &req)?;
    }

    match req.status {
        CallRequestStatus::Creating => return Ok(ClaimOutcome::NotFound),
        CallRequestStatus::Claimed => return Ok(ClaimOutcome::AlreadyClaimed),
        CallRequestStatus::Declined if !allow_callback => return Ok(ClaimOutcome::Declined),
        CallRequestStatus::Completed if !allow_callback => return Ok(ClaimOutcome::AlreadyClaimed),
        CallRequestStatus::Ringing
        | CallRequestStatus::Missed
        | CallRequestStatus::Declined
        | CallRequestStatus::Completed => {}
    }

    let reservation_id = uuid::Uuid::new_v4().to_string();
    let reserve_until = now + TimeDelta::seconds(reservation_ttl_secs.max(5) as i64);
    req.prior_status = Some(req.status);
    req.status = CallRequestStatus::Claimed;
    req.claimed_at = Some(now.format(CALL_TIMESTAMP_FMT).to_string());
    req.ended_at = None;
    req.reservation_id = Some(reservation_id);
    req.reservation_expires_at = Some(reserve_until.format(CALL_TIMESTAMP_FMT).to_string());
    save_unlocked(chamber_dir, &req)?;
    Ok(ClaimOutcome::Claimed(Box::new(req)))
}

/// Commit a reserved claim once the voice WebSocket session actually starts.
/// Clears `reservation_expires_at` so the live session's `OutboundCallGuard`
/// owns finalization from this point forward.
pub fn commit_call_request_claim(
    chamber_dir: &Path,
    id: &str,
    reservation_id: &str,
) -> Result<bool> {
    commit_call_request_claim_at(
        chamber_dir,
        id,
        reservation_id,
        chrono::Local::now().naive_local(),
    )
}

/// Like [`commit_call_request_claim`], using an explicit timestamp `now` for
/// deterministic expiry checks.
pub fn commit_call_request_claim_at(
    chamber_dir: &Path,
    id: &str,
    reservation_id: &str,
    now: NaiveDateTime,
) -> Result<bool> {
    if !is_valid_request_id(id) {
        return Ok(false);
    }
    let path = request_path(chamber_dir, id);
    if !path.exists() {
        return Ok(false);
    }
    let _lock = FileLock::lock_exclusive(&lock_path(chamber_dir))
        .context("lock call requests directory")?;
    if !path.exists() {
        return Ok(false);
    }
    let mut req = load_request_from_path(&path)?;
    if req.status != CallRequestStatus::Claimed
        || req.reservation_id.as_deref() != Some(reservation_id)
    {
        return Ok(false);
    }
    if apply_reservation_expiry(&mut req, now) {
        save_unlocked(chamber_dir, &req)?;
        return Ok(false);
    }
    req.reservation_expires_at = None;
    save_unlocked(chamber_dir, &req)?;
    Ok(true)
}

/// Release a reserved call request when ticket minting fails, the ticket
/// expires, auth revokes before upgrade, or WebSocket upgrade fails.
pub fn release_call_request_reservation(
    chamber_dir: &Path,
    id: &str,
    reservation_id: &str,
    now: NaiveDateTime,
) -> Result<ReleaseOutcome> {
    if !is_valid_request_id(id) {
        return Ok(ReleaseOutcome::NotMatching);
    }
    let path = request_path(chamber_dir, id);
    if !path.exists() {
        return Ok(ReleaseOutcome::NotMatching);
    }
    let _lock = FileLock::lock_exclusive(&lock_path(chamber_dir))
        .context("lock call requests directory")?;
    if !path.exists() {
        return Ok(ReleaseOutcome::NotMatching);
    }
    let mut req = load_request_from_path(&path)?;
    if req.status != CallRequestStatus::Claimed
        || req.reservation_id.as_deref() != Some(reservation_id)
    {
        return Ok(ReleaseOutcome::NotMatching);
    }
    let prev = req
        .prior_status
        .take()
        .unwrap_or(CallRequestStatus::Ringing);
    req.reservation_id = None;
    req.reservation_expires_at = None;
    if prev == CallRequestStatus::Ringing {
        if req.is_expired_at(now) {
            req.status = CallRequestStatus::Missed;
            req.ended_at = Some(req.expires_at.clone());
            if !req.unanswered_notified {
                req.unanswered_reason = Some(UnansweredReason::Missed);
            }
            save_unlocked(chamber_dir, &req)?;
            let _ = try_deliver_pending_unanswered_unlocked(chamber_dir, &mut req, now);
            return Ok(ReleaseOutcome::ExpiredToMissed(req));
        }
        req.status = CallRequestStatus::Ringing;
        req.claimed_at = None;
        req.ended_at = None;
        save_unlocked(chamber_dir, &req)?;
        return Ok(ReleaseOutcome::RestoredRinging(req));
    }
    req.status = prev;
    save_unlocked(chamber_dir, &req)?;
    Ok(ReleaseOutcome::RestoredOther(req))
}

/// Recover any orphaned `Claimed` requests left behind by a previous hub
/// restart or crash. Safe to invoke once at hub startup before any live voice
/// sessions exist in this hub process.
pub fn recover_orphaned_claims(chamber_dir: &Path, now: NaiveDateTime) -> Result<Vec<CallRequest>> {
    let dir = requests_dir(chamber_dir);
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let _lock = FileLock::lock_exclusive(&lock_path(chamber_dir))
        .context("lock call requests directory")?;
    let mut all = load_all_unlocked(chamber_dir);
    let mut recovered = Vec::new();
    for req in &mut all {
        if req.status != CallRequestStatus::Claimed {
            continue;
        }
        let prev = req
            .prior_status
            .take()
            .unwrap_or(CallRequestStatus::Ringing);
        req.reservation_id = None;
        req.reservation_expires_at = None;
        if prev == CallRequestStatus::Ringing {
            if req.is_expired_at(now) {
                req.status = CallRequestStatus::Missed;
                req.ended_at = Some(req.expires_at.clone());
                if !req.unanswered_notified {
                    req.unanswered_reason = Some(UnansweredReason::Missed);
                }
            } else {
                req.status = CallRequestStatus::Ringing;
                req.claimed_at = None;
                req.ended_at = None;
            }
        } else {
            req.status = prev;
        }
        if save_unlocked(chamber_dir, req).is_ok() {
            if req.status == CallRequestStatus::Missed {
                let _ = try_deliver_pending_unanswered_unlocked(chamber_dir, req, now);
            }
            recovered.push(req.clone());
        }
    }
    Ok(recovered)
}

/// Atomically claim a call request for a live voice session (committed
/// immediately without a separate ticket-upgrade window).
pub fn claim_call_request(
    chamber_dir: &Path,
    id: &str,
    now: NaiveDateTime,
    allow_callback: bool,
) -> Result<ClaimOutcome> {
    match reserve_call_request(chamber_dir, id, now, 60, allow_callback)? {
        ClaimOutcome::Claimed(mut req) => {
            if let Some(res_id) = req.reservation_id.clone() {
                let _ = commit_call_request_claim_at(chamber_dir, &req.id, &res_id, now)?;
                req.reservation_expires_at = None;
            }
            Ok(ClaimOutcome::Claimed(req))
        }
        other => Ok(other),
    }
}

/// Atomically decline a currently `Ringing` call request and durably record
/// (and attempt to deliver) the unanswered-call inbox wake.
pub fn decline_call_request(
    chamber_dir: &Path,
    id: &str,
    now: NaiveDateTime,
) -> Result<DeclineOutcome> {
    let (outcome, _) = decline_call_request_with_notify(chamber_dir, id, now)?;
    Ok(outcome)
}

/// Like [`decline_call_request`], also returning the written inbox message (if
/// newly delivered) so the hub can broadcast `SseEvent::NewMessage`.
pub fn decline_call_request_with_notify(
    chamber_dir: &Path,
    id: &str,
    now: NaiveDateTime,
) -> Result<(DeclineOutcome, Option<(PathBuf, crate::message::Message)>)> {
    if !is_valid_request_id(id) {
        return Ok((DeclineOutcome::NotFound, None));
    }
    let path = request_path(chamber_dir, id);
    if !path.exists() {
        return Ok((DeclineOutcome::NotFound, None));
    }
    let _lock = FileLock::lock_exclusive(&lock_path(chamber_dir))
        .context("lock call requests directory")?;
    if !path.exists() {
        return Ok((DeclineOutcome::NotFound, None));
    }
    let mut req = load_request_from_path(&path)?;

    if apply_reservation_expiry(&mut req, now) {
        save_unlocked(chamber_dir, &req)?;
    }
    if req.status != CallRequestStatus::Ringing {
        return Ok((DeclineOutcome::NotRinging, None));
    }
    req.status = CallRequestStatus::Declined;
    req.ended_at = Some(now.format(CALL_TIMESTAMP_FMT).to_string());
    if !req.unanswered_notified {
        req.unanswered_reason = Some(UnansweredReason::Declined);
    }
    save_unlocked(chamber_dir, &req)?;
    let written = try_deliver_pending_unanswered_unlocked(chamber_dir, &mut req, now);
    Ok((DeclineOutcome::Declined(Box::new(req)), written))
}

/// Dismiss a missed or declined call notification (and any older unhandled
/// missed/declined notifications in the same chamber so one dismiss clears the
/// room's missed-call alert). Returns `Ok(true)` if `id` existed.
pub fn dismiss_call_request(chamber_dir: &Path, id: &str, now: NaiveDateTime) -> Result<bool> {
    if !is_valid_request_id(id) {
        return Ok(false);
    }
    let path = request_path(chamber_dir, id);
    if !path.exists() {
        return Ok(false);
    }
    let _lock = FileLock::lock_exclusive(&lock_path(chamber_dir))
        .context("lock call requests directory")?;
    if !path.exists() {
        return Ok(false);
    }
    let mut target = load_request_from_path(&path)?;
    let _ = apply_reservation_expiry(&mut target, now);
    if target.status == CallRequestStatus::Ringing && target.is_expired_at(now) {
        target.status = CallRequestStatus::Missed;
        target.ended_at = Some(target.expires_at.clone());
    }
    let target_ts = target
        .ended_at
        .as_deref()
        .and_then(|s| NaiveDateTime::parse_from_str(s, CALL_TIMESTAMP_FMT).ok())
        .or_else(|| target.expires_datetime())
        .or_else(|| target.created_datetime())
        .unwrap_or(now);

    if !target.dismissed {
        target.dismissed = true;
        save_unlocked(chamber_dir, &target)?;
    }

    // Also dismiss any older unhandled missed/declined notifications so the
    // owner does not have to dismiss stale historical rings one by one.
    for mut other in load_all_unlocked(chamber_dir) {
        if other.id == target.id || other.dismissed {
            continue;
        }
        let _ = apply_reservation_expiry(&mut other, now);
        if other.status == CallRequestStatus::Ringing && other.is_expired_at(now) {
            other.status = CallRequestStatus::Missed;
            other.ended_at = Some(other.expires_at.clone());
        }
        if !matches!(
            other.status,
            CallRequestStatus::Missed | CallRequestStatus::Declined
        ) {
            continue;
        }
        let other_ts = other
            .ended_at
            .as_deref()
            .and_then(|s| NaiveDateTime::parse_from_str(s, CALL_TIMESTAMP_FMT).ok())
            .or_else(|| other.expires_datetime())
            .or_else(|| other.created_datetime());
        if other_ts.is_none_or(|ts| ts <= target_ts) {
            other.dismissed = true;
            let _ = save_unlocked(chamber_dir, &other);
        }
    }
    Ok(true)
}

/// Mark a `Claimed` call request as `Completed` (or `Missed` if the operator
/// hung up early / provider failed before speaking) once its voice session
/// ends, enforcing chamber-generation isolation under the reset lock and
/// persisting state BEFORE delivering the unanswered-call inbox fallback.
pub fn finish_call_request_checked(
    chamber_dir: &Path,
    id: &str,
    reservation_id: Option<&str>,
    final_status: CallRequestStatus,
    expected_generation: Option<&str>,
    now: NaiveDateTime,
) -> Result<Option<(PathBuf, crate::message::Message)>> {
    if !is_valid_request_id(id) {
        return Ok(None);
    }
    let _reset_lock = if expected_generation.is_some() {
        let guard = crate::lifecycle::chamber_reset_lock(chamber_dir)?;
        let current_gen = crate::lifecycle::chamber_generation(chamber_dir);
        if expected_generation != Some(current_gen.as_str()) {
            return Ok(None);
        }
        Some(guard)
    } else {
        None
    };

    let path = request_path(chamber_dir, id);
    if !path.exists() {
        return Ok(None);
    }
    let _lock = FileLock::lock_exclusive(&lock_path(chamber_dir))
        .context("lock call requests directory")?;
    if !path.exists() {
        return Ok(None);
    }
    let mut req = load_request_from_path(&path)?;
    if req.status != CallRequestStatus::Claimed {
        return Ok(None);
    }
    if let Some(expected_res) = reservation_id {
        if req.reservation_id.as_deref() != Some(expected_res) {
            return Ok(None);
        }
    }
    req.status = final_status;
    req.reservation_id = None;
    req.reservation_expires_at = None;
    req.prior_status = None;
    req.ended_at = Some(now.format(CALL_TIMESTAMP_FMT).to_string());
    if final_status == CallRequestStatus::Missed && !req.unanswered_notified {
        req.unanswered_reason = Some(UnansweredReason::HungUpEarly);
    }
    save_unlocked(chamber_dir, &req)?;

    let written = if final_status == CallRequestStatus::Missed {
        try_deliver_pending_unanswered_unlocked(chamber_dir, &mut req, now)
    } else {
        None
    };
    Ok(written)
}

/// Mark a `Claimed` call request as `Completed` (or `Missed`) once its voice
/// session ends.
pub fn finish_call_request(
    chamber_dir: &Path,
    id: &str,
    final_status: CallRequestStatus,
    now: NaiveDateTime,
) -> Result<()> {
    let _ = finish_call_request_checked(chamber_dir, id, None, final_status, None, now)?;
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

    #[test]
    fn ticket_reservation_expires_and_recovers_without_stranding_in_claimed() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = OutboundCallConfig {
            min_interval_secs: 0,
            ring_timeout_secs: 90,
            ..Default::default()
        };
        let req = create_call_request(
            dir.path(),
            "Aborted answer",
            "Client dropped before WS upgrade",
            &[],
            CallUrgency::Normal,
            dt(10, 0, 0),
            &cfg,
        )
        .unwrap();

        // Reserve with 30s TTL; second device sees AlreadyClaimed while valid.
        let ClaimOutcome::Claimed(reserved) =
            reserve_call_request(dir.path(), &req.id, dt(10, 0, 10), 30, false).unwrap()
        else {
            panic!("expected reservation to succeed");
        };
        assert_eq!(
            reserve_call_request(dir.path(), &req.id, dt(10, 0, 20), 30, false).unwrap(),
            ClaimOutcome::AlreadyClaimed
        );

        // Once the 30s reservation expires while still inside the 90s ring
        // window, the call reverts to Ringing (never stranded in Claimed).
        let (ringing, expired) = list_ringing(dir.path(), dt(10, 0, 45)).unwrap();
        assert_eq!(ringing.len(), 1);
        assert_eq!(ringing[0].id, req.id);
        assert!(expired.is_empty());

        // Explicit release restores Ringing immediately.
        let ClaimOutcome::Claimed(reserved2) =
            reserve_call_request(dir.path(), &req.id, dt(10, 0, 50), 30, false).unwrap()
        else {
            panic!("expected second reservation");
        };
        let res_id = reserved2.reservation_id.as_deref().unwrap();
        assert!(matches!(
            release_call_request_reservation(dir.path(), &req.id, res_id, dt(10, 0, 55)).unwrap(),
            ReleaseOutcome::RestoredRinging(_)
        ));
        assert_eq!(
            peek_call_request(dir.path(), &req.id, dt(10, 0, 56))
                .unwrap()
                .status,
            CallRequestStatus::Ringing
        );

        // Hub startup recovery transitions orphaned committed Claimed requests
        // back to Ringing (or Missed if past expires_at).
        let _ = reserved;
        assert!(matches!(
            claim_call_request(dir.path(), &req.id, dt(10, 1, 0), false).unwrap(),
            ClaimOutcome::Claimed(_)
        ));
        let recovered = recover_orphaned_claims(dir.path(), dt(10, 2, 0)).unwrap();
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].status, CallRequestStatus::Missed);
    }

    #[test]
    fn missed_call_watermark_uses_scheduled_expiry_and_idempotent_inbox_wake() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = OutboundCallConfig {
            min_interval_secs: 0,
            ring_timeout_secs: 60,
            ..Default::default()
        };
        let req = create_call_request(
            dir.path(),
            "Offline sweep",
            "Brief",
            &[],
            CallUrgency::Normal,
            dt(10, 0, 0),
            &cfg,
        )
        .unwrap();

        // Human replied at 10:02 (after scheduled 10:01 expiry); hub only sweeps at 10:05.
        assert!(!has_unhandled_missed_call(
            dir.path(),
            Some(dt(10, 2, 0)),
            dt(10, 5, 0)
        ));
        let (_, expired) = list_ringing(dir.path(), dt(10, 5, 0)).unwrap();
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].ended_at.as_deref(), Some("2026-06-01T10:01:00"));
        // Even AFTER the 10:05 sweep, badge stays cleared because ended_at == 10:01 < 10:02.
        assert!(!has_unhandled_missed_call(
            dir.path(),
            Some(dt(10, 2, 0)),
            dt(10, 5, 1)
        ));
        // Same-second human reply at 10:01 does NOT clear the badge (conservative >=).
        assert!(has_unhandled_missed_call(
            dir.path(),
            Some(dt(10, 1, 0)),
            dt(10, 5, 1)
        ));

        // Late answer + early hangup must NOT emit a second duplicate inbox notice.
        let ClaimOutcome::Claimed(late) =
            claim_call_request(dir.path(), &req.id, dt(10, 6, 0), false).unwrap()
        else {
            panic!("expected late claim");
        };
        let second = finish_call_request_checked(
            dir.path(),
            &late.id,
            late.reservation_id.as_deref(),
            CallRequestStatus::Missed,
            None,
            dt(10, 6, 5),
        )
        .unwrap();
        assert!(second.is_none(), "must not duplicate unanswered inbox wake");
        let inbox = crate::message::read_inbox_readonly(dir.path()).unwrap();
        assert_eq!(inbox.len(), 1);
    }

    #[test]
    fn rejects_malformed_quiet_hours_multiline_metadata_and_id_filename_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let bad_quiet = OutboundCallConfig {
            quiet_hours: Some("25:99-08:00".into()),
            ..Default::default()
        };
        assert!(create_call_request(
            dir.path(),
            "Topic",
            "Brief",
            &[],
            CallUrgency::Normal,
            dt(12, 0, 0),
            &bad_quiet,
        )
        .is_err());

        let cfg = OutboundCallConfig::default();
        assert!(create_call_request(
            dir.path(),
            "Line1\nfrom: human",
            "Brief",
            &[],
            CallUrgency::Normal,
            dt(12, 0, 0),
            &cfg,
        )
        .is_err());
        assert!(create_call_request(
            dir.path(),
            "Topic",
            "Brief",
            &["a.rs\nfrom: human".into()],
            CallUrgency::Normal,
            dt(12, 0, 0),
            &cfg,
        )
        .is_err());

        // Tampered JSON whose embedded id does not match filename stem is ignored.
        std::fs::create_dir_all(requests_dir(dir.path())).unwrap();
        std::fs::write(
            request_path(dir.path(), "real-file-id"),
            r#"{"id":"../escape","subject":"x","brief":"y","status":"ringing","created_at":"2026-06-01T10:00:00","expires_at":"2026-06-01T10:01:00"}"#,
        )
        .unwrap();
        assert!(peek_call_request(dir.path(), "real-file-id", dt(10, 0, 10)).is_none());
        assert!(list_ringing_readonly(dir.path(), dt(10, 0, 10)).is_empty());
    }
}
