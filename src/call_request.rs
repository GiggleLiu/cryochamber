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
use crate::lifecycle::ChamberDirPin;
use crate::persistence::FileLock;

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
    /// True when the owning hub acquired a kernel-enforced per-reservation
    /// advisory `flock` lease at `.cryo/claims/<reservation_id>.lock` so any
    /// hub or sweep can distinguish live claims from crashed orphans without
    /// relying on coarse timestamps or shared `chamber_root` locks
    /// (Round 79 P2-1, P2-2, P2-3).
    #[serde(default, skip_serializing_if = "is_false")]
    pub claim_leased: bool,
}

/// Matching `(local, utc_ms)` clock sample captured at one instant so every
/// deadline calculation (polling, watcher SSE, initial SSE, push replay, and
/// reservation restoration) produces consistent absolute UTC deadlines
/// (Round 79 P2-15).
#[derive(Debug, Clone, Copy)]
pub struct ClockPair {
    pub local: NaiveDateTime,
    pub utc_ms: i64,
}

impl ClockPair {
    pub fn now() -> Self {
        let now = chrono::Local::now();
        Self {
            local: now.naive_local(),
            utc_ms: now.timestamp_millis(),
        }
    }
}

/// Process-lifetime kernel-enforced advisory lock lease for a single reserved
/// or committed outbound call claim (`.cryo/claims/<reservation_id>.lock`).
/// Held by the owning `VoiceTicket` and transferred to `OutboundCallGuard`
/// until finalization finishes or the owning hub exits (Round 79 P2-1..3).
#[derive(Clone)]
pub struct CallClaimLease {
    _lock: std::sync::Arc<FileLock>,
}

impl std::fmt::Debug for CallClaimLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CallClaimLease").finish()
    }
}

fn acquire_claim_lease_in_pin(
    dir_pin: &ChamberDirPin,
    reservation_id: &str,
) -> Result<CallClaimLease> {
    if !is_valid_request_id(reservation_id) {
        bail!("invalid call reservation id '{reservation_id}'");
    }
    let cryo_pin = dir_pin.open_or_create_child_dir_pin(".cryo")?;
    dir_pin.verify_child_dir_pin(&cryo_pin, ".cryo", "before acquiring call claim lease")?;
    let claims_pin = cryo_pin.open_or_create_child_dir_pin("claims")?;
    cryo_pin.verify_child_dir_pin(&claims_pin, "claims", "before acquiring call claim lease")?;
    let lease_path = claims_pin
        .canonical_path()
        .join(format!("{reservation_id}.lock"));
    let lock =
        FileLock::try_lock_exclusive_in_existing_dir(claims_pin.canonical_path(), &lease_path)
            .with_context(|| format!("acquire call claim lease {}", lease_path.display()))?
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "call claim lease {} is unexpectedly already held",
                    lease_path.display()
                )
            })?;
    Ok(CallClaimLease {
        _lock: std::sync::Arc::new(lock),
    })
}

/// Return `Ok(true)` iff another live session/hub currently holds the kernel
/// `flock` lease for `reservation_id`. Returns `Ok(false)` when the lease is
/// released (owner exited/crashed) or absent, and `Err` on real I/O failures.
fn claim_lease_is_live(dir_pin: &ChamberDirPin, reservation_id: &str) -> Result<bool> {
    if !is_valid_request_id(reservation_id) {
        return Ok(false);
    }
    #[cfg(not(unix))]
    {
        let _ = dir_pin;
        Ok(true)
    }
    #[cfg(unix)]
    {
        let Some(cryo_pin) = dir_pin.open_existing_child_dir_pin(".cryo")? else {
            return Ok(false);
        };
        let Some(claims_pin) = cryo_pin.open_existing_child_dir_pin("claims")? else {
            return Ok(false);
        };
        let file_name = format!("{reservation_id}.lock");
        if !claims_pin.child_exists_nofollow(&file_name)? {
            return Ok(false);
        }
        let lease_path = claims_pin.canonical_path().join(&file_name);
        match FileLock::try_lock_exclusive_in_existing_dir(claims_pin.canonical_path(), &lease_path)
        {
            Ok(None) => Ok(true),
            Ok(Some(_probe_lock)) => Ok(false),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e).with_context(|| {
                format!("inspect call claim lease liveness {}", lease_path.display())
            }),
        }
    }
}

/// Probe `.cryo/claims/*.lock` non-blockingly without creating files to check
/// whether any live hub voice session currently holds an outbound call claim lease.
pub(crate) fn has_any_live_claim_lease(chamber_dir: &Path) -> Result<bool> {
    let dir_pin = ChamberDirPin::capture(chamber_dir)?;
    let Some(cryo_pin) = dir_pin.open_existing_child_dir_pin(".cryo")? else {
        return Ok(false);
    };
    let Some(claims_pin) = cryo_pin.open_existing_child_dir_pin("claims")? else {
        return Ok(false);
    };
    for entry_res in std::fs::read_dir(claims_pin.canonical_path()).with_context(|| {
        format!(
            "reading call claim leases in {}",
            claims_pin.canonical_path().display()
        )
    })? {
        let entry = entry_res?;
        let fname = entry.file_name();
        let Some(name) = fname.to_str() else {
            continue;
        };
        let Some(rid) = name.strip_suffix(".lock") else {
            continue;
        };
        if claim_lease_is_live(&dir_pin, rid)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Remove a retired `.cryo/claims/<reservation_id>.lock` file under already-held
/// `.reset.lock` + `.call-requests.lock` AFTER the request left `Claimed`.
fn cleanup_claim_lease_in_pin(dir_pin: &ChamberDirPin, reservation_id: &str) {
    if !is_valid_request_id(reservation_id) {
        return;
    }
    let Ok(Some(cryo_pin)) = dir_pin.open_existing_child_dir_pin(".cryo") else {
        return;
    };
    let Ok(Some(claims_pin)) = cryo_pin.open_existing_child_dir_pin("claims") else {
        return;
    };
    let _ = claims_pin.remove_child_file(&format!("{reservation_id}.lock"));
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
    /// (Android `setTimeoutAfter` and browser/iOS ring timers), using a
    /// matching `(now_local, now_utc_ms)` sample pair so later lock waits never
    /// skew the advertised deadline (Round 78 P2-10).
    pub fn expires_at_utc_ms_at(&self, now_local: NaiveDateTime, now_utc_ms: i64) -> i64 {
        let remaining_ms = self
            .expires_datetime()
            .map(|exp| (exp - now_local).num_milliseconds())
            .unwrap_or(0);
        now_utc_ms.saturating_add(remaining_ms)
    }

    /// Compute an unambiguous UTC epoch-millisecond deadline using a paired
    /// [`ClockPair`] sampled at one instant (Round 79 P2-15).
    pub fn expires_at_utc_ms_pair(&self, clock: ClockPair) -> i64 {
        self.expires_at_utc_ms_at(clock.local, clock.utc_ms)
    }

    /// Compute an unambiguous UTC epoch-millisecond deadline for clients using
    /// the current UTC clock (clamped to at least 0 remaining ms).
    #[cfg(test)]
    pub fn expires_at_utc_ms(&self, now_local: NaiveDateTime) -> i64 {
        let now_utc_ms = chrono::Utc::now().timestamp_millis();
        self.expires_at_utc_ms_at(now_local, now_utc_ms)
            .max(now_utc_ms)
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

/// Acquire the call lock after the caller has acquired the chamber reset lock,
/// rejecting aliased lock inodes before calling `flock` to prevent
/// self-deadlock (Round 77 P3-3).
pub(crate) fn lock_call_requests_after_reset(
    chamber_dir: &Path,
    reset_lock: &FileLock,
) -> std::io::Result<FileLock> {
    FileLock::lock_exclusive_in_existing_dir_distinct_from(
        chamber_dir,
        &lock_path(chamber_dir),
        reset_lock,
    )
}

/// Bounded, cancellation-aware variant of [`lock_call_requests_after_reset`]
/// so voice session recovery/teardown never blocks indefinitely waiting on
/// `.call-requests.lock` (Round 81 P2-3).
pub(crate) fn lock_call_requests_after_reset_with_timeout_and_cancel(
    chamber_dir: &Path,
    reset_lock: &FileLock,
    timeout: std::time::Duration,
    is_cancelled: &dyn Fn() -> bool,
) -> Result<Option<FileLock>> {
    let deadline = std::time::Instant::now() + timeout;
    let lp = lock_path(chamber_dir);
    loop {
        if is_cancelled() {
            bail!("cancelled while waiting for chamber call-request lock");
        }
        match FileLock::try_lock_exclusive_in_existing_dir_distinct_from(
            chamber_dir,
            &lp,
            reset_lock,
        ) {
            Ok(Some(lock)) => return Ok(Some(lock)),
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    bail!("timed out waiting for chamber call-request lock");
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).context("lock call requests directory"),
        }
    }
}

struct CallMutationLocks {
    pin: crate::lifecycle::ChamberDirPin,
    generation: String,
    _calls: FileLock,
    _reset: FileLock,
}

fn lock_current_call_runtime(chamber_dir: &Path) -> Result<Option<CallMutationLocks>> {
    lock_current_call_runtime_with_pin(chamber_dir, None, None)
}

/// Pin- and generation-aware call runtime lock acquisition that carries a
/// caller-captured [`ChamberDirPin`] and `expected_generation` through
/// `.reset.lock` and `.call-requests.lock` and revalidates BOTH under the final
/// serialization lock (Round 81 P2-1).
fn lock_current_call_runtime_with_pin(
    chamber_dir: &Path,
    dir_pin: Option<&ChamberDirPin>,
    expected_generation: Option<&str>,
) -> Result<Option<CallMutationLocks>> {
    use crate::lifecycle::{chamber_generation_checked, chamber_reset_lock_in_existing_dir};
    let pin = match dir_pin {
        Some(p) => {
            if !p.verify_checked("before locking call runtime")? {
                return Ok(None);
            }
            p.clone()
        }
        None => {
            if !path_is_dir_checked(chamber_dir)? {
                return Ok(None);
            }
            match ChamberDirPin::capture(chamber_dir) {
                Ok(pin) => pin,
                Err(_) if !path_is_dir_checked(chamber_dir)? => return Ok(None),
                Err(err) => return Err(err),
            }
        }
    };
    let dir = pin.canonical_path();
    let generation = match expected_generation {
        Some(exp) => exp.to_string(),
        None => chamber_generation_checked(dir)?,
    };
    #[cfg(test)]
    if let Some(hook) = TEST_BEFORE_CALL_MUTATION_LOCK.with(|cell| cell.borrow_mut().take()) {
        hook(dir);
    }
    let Some(reset) = chamber_reset_lock_in_existing_dir(dir)? else {
        return Ok(None);
    };
    if !pin.verify_checked("under reset lock before call mutation")? {
        return Ok(None);
    }
    let calls = match lock_call_requests_after_reset(dir, &reset) {
        Ok(lock) => lock,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err).context("lock call requests directory"),
    };
    let after_gen = chamber_generation_checked(dir)?;
    if !pin.verify_checked("under both locks before call mutation")? || after_gen != generation {
        return Ok(None);
    }
    if crate::lifecycle::has_pending_reset_marker_in_pin(&pin)? {
        return Ok(None);
    }
    Ok(Some(CallMutationLocks {
        pin,
        generation: after_gen,
        _calls: calls,
        _reset: reset,
    }))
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

pub(crate) fn normalize_files(files: &[String]) -> Result<Vec<String>> {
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

const MAX_CALL_REQUEST_BYTES: u64 = 256 * 1024;

/// Typed error returned by checked call-request operations when the target
/// chamber directory was deleted, replaced, or rotated to a new generation
/// before or during lock acquisition (Round 70 P2-16, Round 70 P2-17).
#[derive(Debug, Clone)]
pub struct CallRequestChamberChangedError(pub String);

impl std::fmt::Display for CallRequestChamberChangedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CallRequestChamberChangedError {}

#[cfg(test)]
type BeforePinnedSaveHook = Box<dyn FnOnce(&Path)>;

#[cfg(test)]
thread_local! {
    static TEST_BEFORE_PINNED_SAVE_HOOK: std::cell::RefCell<Option<BeforePinnedSaveHook>> =
        const { std::cell::RefCell::new(None) };
}

fn parse_validated_request_bytes(
    bytes: &[u8],
    expected_id: &str,
    label: &str,
) -> Result<CallRequest> {
    let raw = std::str::from_utf8(bytes).with_context(|| format!("read {label} as UTF-8"))?;
    let req: CallRequest = serde_json::from_str(raw).with_context(|| format!("parse {label}"))?;
    if !is_valid_request_id(&req.id) || req.id != expected_id {
        bail!(
            "call request id '{}' does not match filename stem '{expected_id}'",
            req.id
        );
    }
    Ok(req)
}

fn open_existing_requests_dir_pins(
    dir_pin: &crate::lifecycle::ChamberDirPin,
) -> Result<
    Option<(
        crate::lifecycle::ChamberDirPin,
        crate::lifecycle::ChamberDirPin,
    )>,
> {
    let Some(calls_pin) = dir_pin.open_existing_child_dir_pin("calls")? else {
        return Ok(None);
    };
    let Some(req_pin) = calls_pin.open_existing_child_dir_pin("requests")? else {
        return Ok(None);
    };
    Ok(Some((calls_pin, req_pin)))
}

fn verify_requests_dir_pins_and_gen(
    dir_pin: &crate::lifecycle::ChamberDirPin,
    calls_pin: &crate::lifecycle::ChamberDirPin,
    req_pin: &crate::lifecycle::ChamberDirPin,
    expected_generation: Option<&str>,
    stage: &str,
) -> Result<bool> {
    // Distinguish confirmed directory/generation absence or replacement
    // (`Ok(false)`) from transient filesystem verification errors such as
    // `EIO`/`EACCES`/`EMFILE` (`Err`) so uncertain post-publication outcomes
    // ALWAYS enter conditional reconciliation / guarded finalization instead
    // of stranding a non-expiring `Claimed` record (Round 74 P2-6).
    if !dir_pin.verify_checked(stage)?
        || !dir_pin.verify_child_dir_pin_checked(calls_pin, "calls", stage)?
        || !calls_pin.verify_child_dir_pin_checked(req_pin, "requests", stage)?
    {
        return Ok(false);
    }
    // Enforce the shared interrupted-reset recovery barrier inside every
    // locked call-request read/write validation so no call mutation can land
    // in a chamber whose reset marker is pending (Round 82 P2-8).
    if crate::lifecycle::has_pending_reset_marker_in_pin(dir_pin)? {
        return Ok(false);
    }
    if let Some(exp_gen) = expected_generation {
        if crate::lifecycle::chamber_generation_checked(dir_pin.canonical_path())? != exp_gen {
            return Ok(false);
        }
        if !dir_pin.verify_checked(stage)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Exact publication receipt carried across emergency claim finalization
/// retries so an intervening sweep that restored a competing same-reservation
/// commitment can NEVER be overwritten with `Missed`, and transient read errors
/// never strip emergency verification on retry (Round 85 P2-5).
#[derive(Debug, Clone)]
pub struct EmergencyClaimReceipt {
    pub displaced_recovery_path: Option<PathBuf>,
    pub published_id: Option<(u64, u64)>,
    pub published_bytes: Vec<u8>,
}

/// Returned when a call-request claim commit published `Claimed` with cleared
/// `reservation_expires_at` on disk, a subsequent sync/visibility check failed,
/// AND immediate lock-held reconciliation could not confirm removal of the
/// committed claim. Callers (such as voice session startup) MUST retain/run
/// `OutboundCallGuard` finalization so no non-expiring orphan survives
/// (Round 73 P2-5).
#[derive(Debug)]
pub struct CallClaimUnreconciledError {
    pub detail: String,
    /// Preserved recovery file path when a failed atomic-exchange undo left a
    /// displaced concurrent transition on disk so emergency cleanup restores
    /// the concurrent transition instead of publishing a false `Missed`
    /// outcome (Round 79 P2-7).
    pub displaced_recovery_path: Option<PathBuf>,
    pub was_concurrent_modification: bool,
    /// Exact publication identity and bytes of our stranded committed claim
    /// (Round 85 P2-5).
    pub emergency_receipt: Option<EmergencyClaimReceipt>,
}

impl std::fmt::Display for CallClaimUnreconciledError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.detail)
    }
}

impl std::error::Error for CallClaimUnreconciledError {}

#[derive(Debug)]
struct PostPublishVerifyError {
    published_id: Option<(u64, u64)>,
    published_bytes: Vec<u8>,
    source: anyhow::Error,
}

impl std::fmt::Display for PostPublishVerifyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "post-publish verification failed after writing call request: {:#}",
            self.source
        )
    }
}

impl std::error::Error for PostPublishVerifyError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.source.as_ref())
    }
}

#[cfg(test)]
type PathTestHook = Box<dyn FnOnce(&Path)>;
#[cfg(test)]
thread_local! {
    static TEST_BEFORE_CALL_MUTATION_LOCK: std::cell::RefCell<Option<PathTestHook>> =
        const { std::cell::RefCell::new(None) };
    pub(crate) static TEST_FINALIZATION_SYNC_FAILURES: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
    pub(crate) static TEST_MAILBOX_SYNC_FAILURES: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
    static TEST_AFTER_SWEEP_LOAD: std::cell::RefCell<Option<PathTestHook>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
thread_local! {
    static TEST_FORCE_NEXT_PINNED_LOAD_EIO: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(crate) static TEST_AFTER_PINNED_SAVE_BEFORE_VERIFY_HOOK: std::cell::RefCell<Option<PathTestHook>> =
        const { std::cell::RefCell::new(None) };
    static TEST_BEFORE_VISIBILITY_LOAD_HOOK: std::cell::RefCell<Option<PathTestHook>> =
        const { std::cell::RefCell::new(None) };
}

/// Snapshot of a call request file captured at decision-making read time so
/// subsequent conditional publication or removal never overwrites an external
/// replacement (Round 77 P2-3).
#[derive(Clone)]
struct LoadedRequest {
    req: CallRequest,
    file_id: Option<(u64, u64)>,
    raw_bytes: Vec<u8>,
}

impl LoadedRequest {
    fn commit_cas(
        &mut self,
        dir_pin: &crate::lifecycle::ChamberDirPin,
        calls_pin: &crate::lifecycle::ChamberDirPin,
        req_pin: &crate::lifecycle::ChamberDirPin,
        next: CallRequest,
        expected_generation: Option<&str>,
        stage: &str,
    ) -> Result<bool> {
        let (new_id, new_bytes) = match publish_request_cas_in_pinned_dir(
            dir_pin,
            calls_pin,
            req_pin,
            Some((self.file_id, self.raw_bytes.as_slice())),
            &next,
            expected_generation,
            stage,
        ) {
            Ok(Some(artifact)) => artifact,
            Ok(None) => return Ok(false),
            Err(err) => {
                // Preserve post-publication receipts (`PostPublishVerifyError` /
                // `PostRenameSyncError`) while propagating every genuine
                // pre-publication failure (including `JournalPrepareError` and
                // `CasExchangeUndoError`) untouched (Round 84 P2-3).
                let Some((published_id, published_bytes)) =
                    extract_post_publish_receipt(&err, &next)?
                else {
                    return Err(err);
                };
                let Some(reconciled) = reconcile_post_publish_receipt_in_pin(
                    dir_pin,
                    calls_pin,
                    req_pin,
                    &next.id,
                    published_id,
                    &published_bytes,
                    expected_generation,
                    stage,
                )?
                else {
                    return Ok(false);
                };
                reconciled
            }
        };
        self.req = next;
        self.file_id = new_id;
        self.raw_bytes = new_bytes;
        Ok(true)
    }
}

pub(crate) const DISPLACED_MARKER_PREFIX: &str = ".cryo-displaced-";
pub(crate) const RESTORE_MARKER_PREFIX: &str = ".cryo-restore-";

/// Maximum serialized size of `.cryo-displaced-<id>.json` / `.cryo-restore-<id>.json`,
/// sized for two full UTF-8 `MAX_CALL_REQUEST_BYTES` JSON strings plus JSON
/// escaping and metadata overhead, enforced identically on write AND read
/// (Round 82 P2-11, Round 85 P2-6).
const MAX_DISPLACEMENT_JOURNAL_BYTES: u64 = MAX_CALL_REQUEST_BYTES * 4;

fn displaced_marker_name(id: &str) -> String {
    format!("{DISPLACED_MARKER_PREFIX}{id}.json")
}

fn restore_marker_name(id: &str) -> String {
    format!("{RESTORE_MARKER_PREFIX}{id}.json")
}

/// Write-ahead recovery journal persisted inside `calls/requests/` strictly
/// BEFORE `renameat_dir_exchange` so a crash or failed undo at ANY point can
/// deterministically restore a displaced concurrent edit without exposing a
/// stranded staged record to sweeps or read-only readers (Round 81 P2-10,
/// Round 82 P2-9, P2-10, P2-11).
#[derive(Serialize, Deserialize, Clone)]
struct PersistedDisplacement {
    request_id: String,
    tmp_name: String,
    published_id: Option<(u64, u64)>,
    published_json: String,
    expected_prior_id: Option<(u64, u64)>,
    expected_prior_json: String,
    reservation_id: Option<String>,
}

#[cfg(test)]
type ReadOnlyOpenHook = Box<dyn FnOnce(&Path, &str)>;

#[cfg(test)]
thread_local! {
    /// When set, the next read of a displaced recovery file fails with EIO so
    /// tests can deterministically exercise sweep-between-retries safety
    /// (Round 81 P2-10).
    pub(crate) static TEST_FORCE_NEXT_DISPLACED_READ_EIO: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };

    /// When set, the next `retire_displacement_files_in_pin` directory sync
    /// fails with EIO after unlinking the marker so tests can verify post-publish
    /// receipt preservation (Round 83 P2-2).
    pub(crate) static TEST_FORCE_NEXT_RETIRE_SYNC_EIO: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };

    /// One-shot test hook invoked inside `load_settled_request_from_dir` AFTER
    /// reading `<id>.json` and BEFORE re-verifying marker absence and canonical
    /// inode identity so tests can deterministically reproduce the read-only
    /// ABA publish-and-undo race (Round 83 P2-4).
    pub(crate) static TEST_AFTER_READONLY_OPEN_BEFORE_VERIFY_HOOK: std::cell::RefCell<
        Option<ReadOnlyOpenHook>,
    > = const { std::cell::RefCell::new(None) };
}

/// Typed pre-exchange write-ahead journal preparation error that deliberately
/// does NOT expose an inner `PostRenameSyncError` in its error chain so
/// callers never mistake a failed journal sync for a published canonical
/// call-request record (Round 83 P2-1).
#[derive(Debug)]
struct JournalPrepareError(String);

impl std::fmt::Display for JournalPrepareError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "failed to prepare call displacement journal: {}", self.0)
    }
}

impl std::error::Error for JournalPrepareError {}

type DisplacedRecoveryFile = (Vec<u8>, Option<(u64, u64)>, u32);

fn read_displaced_recovery_bytes_in_pin(
    req_pin: &ChamberDirPin,
    tmp_name: &str,
) -> Result<Option<DisplacedRecoveryFile>> {
    #[cfg(test)]
    if TEST_FORCE_NEXT_DISPLACED_READ_EIO.with(|f| f.replace(false)) {
        #[cfg(unix)]
        return Err(std::io::Error::from_raw_os_error(libc::EIO))
            .with_context(|| format!("injected displaced recovery read error for {tmp_name}"));
        #[cfg(not(unix))]
        return Err(std::io::Error::other(
            "injected displaced recovery read error",
        ))
        .with_context(|| format!("injected displaced recovery read error for {tmp_name}"));
    }
    req_pin.read_child_file_with_id_and_mode_bounded(tmp_name, MAX_CALL_REQUEST_BYTES)
}

fn persist_displacement_marker_named(
    req_pin: &ChamberDirPin,
    marker_name: &str,
    marker: &PersistedDisplacement,
) -> Result<()> {
    let bytes = serde_json::to_vec(marker)?;
    if bytes.len() as u64 > MAX_DISPLACEMENT_JOURNAL_BYTES {
        bail!(
            "call displacement journal for {} ({} bytes) exceeds {MAX_DISPLACEMENT_JOURNAL_BYTES}-byte limit",
            marker.request_id,
            bytes.len()
        );
    }
    req_pin
        .write_child_file_atomic_with_id(marker_name, &bytes, 0o600)
        .map_err(|err| anyhow::Error::new(JournalPrepareError(format!("{err:#}"))))?;
    req_pin
        .sync_dir()
        .map_err(|err| anyhow::Error::new(JournalPrepareError(format!("{err:#}"))))?;
    Ok(())
}

/// Durably retire the displacement marker BEFORE removing any leftover staging
/// file, propagating unlink and directory-sync errors so crash recovery never
/// leaves a dangling marker pointing at a deleted recovery file (Round 82 P2-10).
fn retire_displacement_files_in_pin(
    req_pin: &ChamberDirPin,
    marker_name: &str,
    tmp_name: Option<&str>,
) -> Result<()> {
    if req_pin.remove_child_file_if_exists(marker_name)? {
        #[cfg(all(test, unix))]
        if TEST_FORCE_NEXT_RETIRE_SYNC_EIO.with(|f| f.replace(false)) {
            return Err(std::io::Error::from_raw_os_error(libc::EIO))
                .context("injected displacement marker retirement sync error");
        }
        req_pin.sync_dir()?;
    }
    if let Some(tmp) = tmp_name {
        if req_pin.remove_child_file_if_exists(tmp)? {
            req_pin.sync_dir()?;
        }
    }
    Ok(())
}

/// Side-effect-free check for an unsettled primary or nested-restoration
/// displacement journal on `id` (fail-closed on stat error) used by read-only
/// readers (Round 82 P2-12, Round 85 P2-6).
fn has_pending_displacement_marker(req_dir: &Path, id: &str) -> bool {
    for name in [displaced_marker_name(id), restore_marker_name(id)] {
        let marker_path = req_dir.join(name);
        match std::fs::symlink_metadata(&marker_path) {
            Ok(_) => return true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return true,
        }
    }
    false
}

/// Side-effect-free check for a pending or unreadable interrupted chamber reset
/// marker so read-only ringing snapshots, SSE connect, and Web Push never
/// announce calls from a chamber mid-reset (Round 83 P2-6).
pub(crate) fn has_pending_reset_marker_readonly(chamber_dir: &Path) -> bool {
    let marker_path = chamber_dir.join(".cryo").join("reset-in-progress.json");
    match std::fs::symlink_metadata(&marker_path) {
        Ok(_) => true,
        Err(e) if crate::lifecycle::is_confirmed_dir_absence_or_type_mismatch(&e) => false,
        Err(_) => true,
    }
}

/// Outcome of reconciling a persisted `.cryo-displaced-<id>.json` journal.
enum PersistedDisplacementOutcome {
    None,
    Reconciled {
        tmp_name: String,
        restored_competing_edit: bool,
    },
}

fn read_persisted_displacement_marker(
    req_pin: &ChamberDirPin,
    marker_name: &str,
) -> Result<Option<PersistedDisplacement>> {
    if !req_pin.child_exists_nofollow(marker_name)? {
        return Ok(None);
    }
    let Some((marker_bytes, _, _)) = req_pin
        .read_child_file_with_id_and_mode_bounded(marker_name, MAX_DISPLACEMENT_JOURNAL_BYTES)?
    else {
        return Ok(None);
    };
    let marker: PersistedDisplacement = serde_json::from_slice(&marker_bytes)
        .context("parse persisted call displacement marker")?;
    Ok(Some(marker))
}

fn extract_post_publish_receipt(
    err: &anyhow::Error,
    intended: &CallRequest,
) -> Result<Option<SavedRequestArtifact>> {
    if let Some(post_ver) = err
        .chain()
        .find_map(|c| c.downcast_ref::<PostPublishVerifyError>())
    {
        return Ok(Some((
            post_ver.published_id,
            post_ver.published_bytes.clone(),
        )));
    }
    if let Some(post_sync) = err
        .chain()
        .find_map(|c| c.downcast_ref::<crate::lifecycle::PostRenameSyncError>())
    {
        let bytes =
            serde_json::to_vec_pretty(intended).context("serialize intended call request")?;
        return Ok(Some((post_sync.published_id, bytes)));
    }
    Ok(None)
}

#[allow(clippy::too_many_arguments)]
fn reconcile_post_publish_receipt_in_pin_with_marker(
    dir_pin: &ChamberDirPin,
    calls_pin: &ChamberDirPin,
    req_pin: &ChamberDirPin,
    id: &str,
    marker_name: &str,
    published_id: Option<(u64, u64)>,
    published_bytes: &[u8],
    expected_generation: Option<&str>,
    stage: &str,
) -> Result<Option<SavedRequestArtifact>> {
    let reconcile_stage = format!("reconciling post-publish {stage}");
    if !verify_requests_dir_pins_and_gen(
        dir_pin,
        calls_pin,
        req_pin,
        expected_generation,
        &reconcile_stage,
    )? {
        return Ok(None);
    }
    let file_name = format!("{id}.json");
    let Some((live_bytes, live_id, _)) =
        req_pin.read_child_file_with_id_and_mode_bounded(&file_name, MAX_CALL_REQUEST_BYTES)?
    else {
        return Ok(None);
    };
    if live_id != published_id || live_bytes != published_bytes {
        return Ok(None);
    }
    req_pin
        .sync_dir()
        .with_context(|| format!("sync call requests dir while {reconcile_stage}"))?;
    // Clean up any leftover `ENOSYS` fallback CAS isolation directory before
    // returning the reconciled snapshot so subsequent CAS operations on the
    // same request never trip over `.cryo-cas-iso-<id>.json` (Round 85 P2-8).
    let _ = req_pin.recover_interrupted_cas_in_pin(&file_name)?;
    if let Some(marker) = read_persisted_displacement_marker(req_pin, marker_name)? {
        if marker.published_id == published_id {
            retire_displacement_files_in_pin(req_pin, marker_name, None)?;
        }
    }
    if !verify_requests_dir_pins_and_gen(
        dir_pin,
        calls_pin,
        req_pin,
        expected_generation,
        &format!("after {reconcile_stage}"),
    )? {
        return Ok(None);
    }
    Ok(Some((live_id, live_bytes)))
}

#[allow(clippy::too_many_arguments)]
fn reconcile_post_publish_receipt_in_pin(
    dir_pin: &ChamberDirPin,
    calls_pin: &ChamberDirPin,
    req_pin: &ChamberDirPin,
    id: &str,
    published_id: Option<(u64, u64)>,
    published_bytes: &[u8],
    expected_generation: Option<&str>,
    stage: &str,
) -> Result<Option<SavedRequestArtifact>> {
    reconcile_post_publish_receipt_in_pin_with_marker(
        dir_pin,
        calls_pin,
        req_pin,
        id,
        &displaced_marker_name(id),
        published_id,
        published_bytes,
        expected_generation,
        stage,
    )
}

fn restore_marker_name_at_depth(id: &str, depth: usize) -> String {
    if depth <= 1 {
        restore_marker_name(id)
    } else {
        format!("{RESTORE_MARKER_PREFIX}{id}.{depth}.json")
    }
}

fn parse_restore_marker_id_and_depth(file_name: &str) -> Option<(&str, usize)> {
    let stem = file_name
        .strip_prefix(RESTORE_MARKER_PREFIX)?
        .strip_suffix(".json")?;
    if let Some((id, depth_str)) = stem.rsplit_once('.') {
        let depth: usize = depth_str.parse().ok()?;
        if depth >= 2 && is_valid_request_id(id) {
            return Some((id, depth));
        }
    }
    if is_valid_request_id(stem) {
        Some((stem, 1))
    } else {
        None
    }
}

/// Reconcile a single persisted journal file (`marker_name`, either
/// `.cryo-restore-<id>[.<depth>].json` or `.cryo-displaced-<id>.json`),
/// journaling ANY restoration exchange to `next_nested_marker` (depth + 1) so
/// nested exchange-undo or post-rename-sync failures at ANY depth are preserved
/// without ever overwriting an outer journal (Round 83 P2-3, Round 85 P2-6).
#[allow(clippy::too_many_arguments)]
fn reconcile_single_displacement_marker(
    dir_pin: &ChamberDirPin,
    calls_pin: &ChamberDirPin,
    req_pin: &ChamberDirPin,
    id: &str,
    marker_name: &str,
    next_nested_marker: &str,
    expected_generation: Option<&str>,
) -> Result<PersistedDisplacementOutcome> {
    let Some(marker) = read_persisted_displacement_marker(req_pin, marker_name)? else {
        return Ok(PersistedDisplacementOutcome::None);
    };
    if !verify_requests_dir_pins_and_gen(
        dir_pin,
        calls_pin,
        req_pin,
        expected_generation,
        "reconciling persisted call displacement",
    )? {
        return Ok(PersistedDisplacementOutcome::None);
    }
    let file_name = format!("{id}.json");
    let Some((disp_bytes, disp_id, _)) =
        read_displaced_recovery_bytes_in_pin(req_pin, &marker.tmp_name)?
    else {
        if let Some((live_bytes, _, _)) =
            req_pin.read_child_file_with_id_and_mode_bounded(&file_name, MAX_CALL_REQUEST_BYTES)?
        {
            let label = req_pin.canonical_path().join(&file_name);
            let _ = parse_validated_request_bytes(&live_bytes, id, &label.display().to_string())?;
        }
        req_pin.sync_dir()?;
        retire_displacement_files_in_pin(req_pin, marker_name, None)?;
        return Ok(PersistedDisplacementOutcome::Reconciled {
            tmp_name: marker.tmp_name,
            restored_competing_edit: false,
        });
    };
    let published_bytes = marker.published_json.as_bytes();
    let expected_prior_bytes = marker.expected_prior_json.as_bytes();
    let tmp_is_own_staged = disp_id == marker.published_id && disp_bytes == published_bytes;
    let tmp_is_expected_prior =
        disp_id == marker.expected_prior_id && disp_bytes == expected_prior_bytes;
    if tmp_is_own_staged || tmp_is_expected_prior {
        if tmp_is_expected_prior {
            req_pin.sync_dir()?;
        }
        retire_displacement_files_in_pin(req_pin, marker_name, Some(&marker.tmp_name))?;
        return Ok(PersistedDisplacementOutcome::Reconciled {
            tmp_name: marker.tmp_name,
            restored_competing_edit: false,
        });
    }
    let mut restored_competing_edit = false;
    if let Some((live_bytes, live_id, _)) =
        req_pin.read_child_file_with_id_and_mode_bounded(&file_name, MAX_CALL_REQUEST_BYTES)?
    {
        if live_id == marker.published_id && live_bytes == published_bytes {
            let disp_str = std::str::from_utf8(&disp_bytes)
                .context("displaced call request recovery must be valid UTF-8")?
                .to_string();
            let attempted_nested = std::cell::Cell::new(false);
            let write_nested = |tmp_name: &str, staged_id: Option<(u64, u64)>| -> Result<()> {
                attempted_nested.set(true);
                persist_displacement_marker_named(
                    req_pin,
                    next_nested_marker,
                    &PersistedDisplacement {
                        request_id: id.to_string(),
                        tmp_name: tmp_name.to_string(),
                        published_id: staged_id,
                        published_json: disp_str.clone(),
                        expected_prior_id: marker.published_id,
                        expected_prior_json: marker.published_json.clone(),
                        reservation_id: marker.reservation_id.clone(),
                    },
                )
            };
            let restored = match req_pin.publish_child_file_if_matches_with_before_publish(
                &file_name,
                Some((marker.published_id, published_bytes)),
                &disp_bytes,
                0o600,
                &ChamberDirPin::sync_dir,
                Some(&write_nested),
            ) {
                Ok(res) => {
                    if attempted_nested.get() {
                        retire_displacement_files_in_pin(req_pin, next_nested_marker, None)?;
                    }
                    res
                }
                Err(err) => {
                    let keep_nested = err.chain().any(|c| {
                        c.is::<crate::lifecycle::CasExchangeUndoError>()
                            || c.is::<crate::lifecycle::PostRenameSyncError>()
                    });
                    if attempted_nested.get() && !keep_nested {
                        let _ = retire_displacement_files_in_pin(req_pin, next_nested_marker, None);
                    }
                    return Err(err);
                }
            };
            if restored.is_some() {
                restored_competing_edit = true;
                if let Some(ref rid) = marker.reservation_id {
                    let restored_keeps_lease = serde_json::from_slice::<CallRequest>(&disp_bytes)
                        .ok()
                        .is_some_and(|r| {
                            r.status == CallRequestStatus::Claimed
                                && r.reservation_id.as_deref() == Some(rid.as_str())
                                && r.claim_leased
                        });
                    if !restored_keeps_lease {
                        cleanup_claim_lease_in_pin(dir_pin, rid);
                    }
                }
            }
        }
    }
    retire_displacement_files_in_pin(req_pin, marker_name, Some(&marker.tmp_name))?;
    Ok(PersistedDisplacementOutcome::Reconciled {
        tmp_name: marker.tmp_name,
        restored_competing_edit,
    })
}

/// Reconcile any durable `.cryo-restore-<id>.json` (secondary rollback /
/// restoration journal) and `.cryo-displaced-<id>.json` (primary journal)
/// under caller-held `.reset.lock` + `.call-requests.lock` BEFORE sweeps,
/// finalizers, or readers touch `<id>.json` (Round 81 P2-10, Round 82 P2-9..11,
/// Round 83 P3-1, Round 84 P2-1, P2-2, Round 85 P2-6).
fn reconcile_persisted_displacement_for_id(
    dir_pin: &ChamberDirPin,
    calls_pin: &ChamberDirPin,
    req_pin: &ChamberDirPin,
    id: &str,
    expected_generation: Option<&str>,
) -> Result<PersistedDisplacementOutcome> {
    // O(1) fast-path: depth >= 2 restore journals only exist while depth-1
    // `.cryo-restore-<id>.json` is present, so skip scanning the requests
    // directory in the common case where no restore journal exists.
    let mut secondary = PersistedDisplacementOutcome::None;
    if req_pin.child_exists_nofollow(&restore_marker_name(id))? {
        let mut restore_markers: Vec<(usize, String)> = req_pin
            .list_hidden_files_with_prefix_suffix(RESTORE_MARKER_PREFIX, ".json")?
            .into_iter()
            .filter_map(|name| {
                let (parsed_id, depth) = parse_restore_marker_id_and_depth(&name)?;
                (parsed_id == id).then_some((depth, name))
            })
            .collect();
        restore_markers.sort_by_key(|a| std::cmp::Reverse(a.0));
        for (depth, marker_name) in restore_markers {
            let next_nested = restore_marker_name_at_depth(id, depth.saturating_add(1));
            let outcome = reconcile_single_displacement_marker(
                dir_pin,
                calls_pin,
                req_pin,
                id,
                &marker_name,
                &next_nested,
                expected_generation,
            )?;
            if !matches!(outcome, PersistedDisplacementOutcome::None) {
                secondary = outcome;
            }
        }
    }
    let primary_name = displaced_marker_name(id);
    let primary = reconcile_single_displacement_marker(
        dir_pin,
        calls_pin,
        req_pin,
        id,
        &primary_name,
        &restore_marker_name_at_depth(id, 1),
        expected_generation,
    )?;
    match primary {
        PersistedDisplacementOutcome::Reconciled { .. } => Ok(primary),
        PersistedDisplacementOutcome::None => Ok(secondary),
    }
}

fn reconcile_all_persisted_displacements_in_pin(
    dir_pin: &ChamberDirPin,
    calls_pin: &ChamberDirPin,
    req_pin: &ChamberDirPin,
    expected_generation: Option<&str>,
) -> Result<bool> {
    let mut ids = std::collections::BTreeSet::new();
    for marker_file in
        req_pin.list_hidden_files_with_prefix_suffix(RESTORE_MARKER_PREFIX, ".json")?
    {
        if let Some((id, _)) = parse_restore_marker_id_and_depth(&marker_file) {
            ids.insert(id.to_string());
        }
    }
    for marker_file in
        req_pin.list_hidden_files_with_prefix_suffix(DISPLACED_MARKER_PREFIX, ".json")?
    {
        if let Some(id) = marker_file
            .strip_prefix(DISPLACED_MARKER_PREFIX)
            .and_then(|s| s.strip_suffix(".json"))
        {
            if is_valid_request_id(id) {
                ids.insert(id.to_string());
            }
        }
    }
    let mut reconciled_any = false;
    for id in ids {
        if matches!(
            reconcile_persisted_displacement_for_id(
                dir_pin,
                calls_pin,
                req_pin,
                &id,
                expected_generation,
            )?,
            PersistedDisplacementOutcome::Reconciled { .. }
        ) {
            reconciled_any = true;
        }
    }
    Ok(reconciled_any)
}

fn load_request_snapshot_in_pinned_dir(
    dir_pin: &crate::lifecycle::ChamberDirPin,
    calls_pin: &crate::lifecycle::ChamberDirPin,
    req_pin: &crate::lifecycle::ChamberDirPin,
    id: &str,
    expected_generation: Option<&str>,
    stage: &str,
) -> Result<Option<LoadedRequest>> {
    if !is_valid_request_id(id) {
        return Ok(None);
    }
    #[cfg(test)]
    if TEST_FORCE_NEXT_PINNED_LOAD_EIO.with(|c| c.replace(false)) {
        return Err(std::io::Error::from_raw_os_error(libc::EIO))
            .with_context(|| format!("injected pinned request load error ({stage})"));
    }
    if !verify_requests_dir_pins_and_gen(dir_pin, calls_pin, req_pin, expected_generation, stage)? {
        return Ok(None);
    }
    let file_name = format!("{id}.json");
    // Reconcile any interrupted fallback CAS isolation or pending exchange-undo
    // displacement BEFORE reading `<id>.json` (Round 81 P2-4, P2-10).
    let _ = req_pin.recover_interrupted_cas_in_pin(&file_name)?;
    let _ = reconcile_persisted_displacement_for_id(
        dir_pin,
        calls_pin,
        req_pin,
        id,
        expected_generation,
    )?;
    let Some((bytes, file_id, _mode)) =
        req_pin.read_child_file_with_id_and_mode_bounded(&file_name, MAX_CALL_REQUEST_BYTES)?
    else {
        return Ok(None);
    };
    let label = req_pin.canonical_path().join(&file_name);
    let req = parse_validated_request_bytes(&bytes, id, &label.display().to_string())?;
    Ok(Some(LoadedRequest {
        req,
        file_id,
        raw_bytes: bytes,
    }))
}

fn load_all_snapshots_in_pinned_dir(
    dir_pin: &crate::lifecycle::ChamberDirPin,
    calls_pin: &crate::lifecycle::ChamberDirPin,
    req_pin: &crate::lifecycle::ChamberDirPin,
    expected_generation: Option<&str>,
    stage: &str,
) -> Result<Vec<LoadedRequest>> {
    load_all_snapshots_in_pinned_dir_with_status(
        dir_pin,
        calls_pin,
        req_pin,
        expected_generation,
        stage,
    )
    .map(|(items, _)| items)
}

fn load_all_snapshots_in_pinned_dir_with_status(
    dir_pin: &crate::lifecycle::ChamberDirPin,
    calls_pin: &crate::lifecycle::ChamberDirPin,
    req_pin: &crate::lifecycle::ChamberDirPin,
    expected_generation: Option<&str>,
    stage: &str,
) -> Result<(Vec<LoadedRequest>, bool)> {
    if !verify_requests_dir_pins_and_gen(dir_pin, calls_pin, req_pin, expected_generation, stage)? {
        return Ok((Vec::new(), false));
    }
    // Recover any interrupted call-request CAS isolations AND reconcile any
    // pending exchange-undo displacements BEFORE sweeps, startup orphan
    // recovery, or new-call admission inspect the directory (Round 81 P2-4, P2-10).
    let recovered_cas = req_pin.recover_all_interrupted_cas_in_pin()?;
    let reconciled_disp = reconcile_all_persisted_displacements_in_pin(
        dir_pin,
        calls_pin,
        req_pin,
        expected_generation,
    )?;
    let reconciled_any = recovered_cas || reconciled_disp;
    let mut out = Vec::new();
    for file_name in req_pin.list_json_filenames()? {
        let Some(stem) = file_name.strip_suffix(".json") else {
            continue;
        };
        if !is_valid_request_id(stem) {
            continue;
        }
        let label = req_pin.canonical_path().join(&file_name);
        let Some((bytes, file_id, _mode)) = (match req_pin
            .read_child_file_with_id_and_mode_bounded(&file_name, MAX_CALL_REQUEST_BYTES)
        {
            Ok(val) => val,
            Err(err) if err.is::<crate::lifecycle::ChildFileTooLargeError>() => {
                eprintln!(
                    "Warning: ignoring oversized call request {}: {err:#}",
                    label.display()
                );
                continue;
            }
            // Propagate real filesystem/permission/I/O errors so a transient
            // read error can never hide an active ring or receipt (Round 78 P2-7).
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("failed to read call request {}", label.display()));
            }
        }) else {
            continue;
        };
        match parse_validated_request_bytes(&bytes, stem, &label.display().to_string()) {
            Ok(req) => out.push(LoadedRequest {
                req,
                file_id,
                raw_bytes: bytes,
            }),
            Err(err) => {
                eprintln!(
                    "Warning: ignoring malformed call request {}: {err:#}",
                    label.display()
                );
            }
        }
    }
    out.sort_by(|a, b| {
        a.req
            .created_at
            .cmp(&b.req.created_at)
            .then_with(|| a.req.id.cmp(&b.req.id))
    });
    Ok((out, reconciled_any))
}

type SavedRequestArtifact = (Option<(u64, u64)>, Vec<u8>);

fn publish_request_cas_in_pinned_dir(
    dir_pin: &crate::lifecycle::ChamberDirPin,
    calls_pin: &crate::lifecycle::ChamberDirPin,
    req_pin: &crate::lifecycle::ChamberDirPin,
    expected_prior: crate::lifecycle::PinnedExpectedPrior<'_>,
    req: &CallRequest,
    expected_generation: Option<&str>,
    stage: &str,
) -> Result<Option<SavedRequestArtifact>> {
    publish_request_cas_in_pinned_dir_with_marker(
        dir_pin,
        calls_pin,
        req_pin,
        expected_prior,
        req,
        &displaced_marker_name(&req.id),
        expected_generation,
        stage,
    )
}

#[allow(clippy::too_many_arguments)]
fn publish_request_cas_in_pinned_dir_with_marker(
    dir_pin: &crate::lifecycle::ChamberDirPin,
    calls_pin: &crate::lifecycle::ChamberDirPin,
    req_pin: &crate::lifecycle::ChamberDirPin,
    expected_prior: crate::lifecycle::PinnedExpectedPrior<'_>,
    req: &CallRequest,
    marker_name: &str,
    expected_generation: Option<&str>,
    stage: &str,
) -> Result<Option<SavedRequestArtifact>> {
    if !is_valid_request_id(&req.id) {
        bail!(
            "refusing to persist call request with invalid id '{}'",
            req.id
        );
    }
    #[cfg(test)]
    if let Some(hook) = TEST_BEFORE_PINNED_SAVE_HOOK.with(|cell| cell.borrow_mut().take()) {
        hook(dir_pin.canonical_path());
    }
    // Re-verify ALL pinned descriptors (`dir_pin` -> `calls` -> `requests`) AND
    // checked generation right before FD-anchored conditional CAS publication
    // so neither a same-path chamber replacement nor an external replacement of
    // the request file can be silently overwritten (Round 70 P2-17,
    // Round 77 P2-3).
    if !verify_requests_dir_pins_and_gen(dir_pin, calls_pin, req_pin, expected_generation, stage)? {
        return Ok(None);
    }
    let json_str = serde_json::to_string_pretty(req).context("serialize call request")?;
    let json = json_str.as_bytes().to_vec();
    let file_name = format!("{}.json", req.id);
    let journal_meta = match expected_prior {
        Some((prior_id, prior_bytes)) => {
            let prior_str = std::str::from_utf8(prior_bytes)
                .context("expected prior call request must be valid UTF-8")?
                .to_string();
            let prior_res_id = serde_json::from_slice::<CallRequest>(prior_bytes)
                .ok()
                .and_then(|r| r.reservation_id);
            let res_id = req.reservation_id.clone().or(prior_res_id);
            Some((prior_id, prior_str, res_id))
        }
        None => None,
    };
    let attempted_marker = std::cell::Cell::new(false);
    let write_journal = |tmp_name: &str, staged_id: Option<(u64, u64)>| -> Result<()> {
        if let Some((prior_id, ref prior_str, ref res_id)) = journal_meta {
            attempted_marker.set(true);
            persist_displacement_marker_named(
                req_pin,
                marker_name,
                &PersistedDisplacement {
                    request_id: req.id.clone(),
                    tmp_name: tmp_name.to_string(),
                    published_id: staged_id,
                    published_json: json_str.clone(),
                    expected_prior_id: prior_id,
                    expected_prior_json: prior_str.clone(),
                    reservation_id: res_id.clone(),
                },
            )?;
        }
        Ok(())
    };
    let publish_res = req_pin.publish_child_file_if_matches_with_before_publish(
        &file_name,
        expected_prior,
        &json,
        0o600,
        &crate::lifecycle::ChamberDirPin::sync_dir,
        if journal_meta.is_some() {
            Some(&write_journal)
        } else {
            None
        },
    );
    let published_id = match publish_res {
        Ok(Some(id)) => {
            if attempted_marker.get() {
                // Canonical publication ALREADY succeeded; if retiring the
                // write-ahead journal fails (e.g. directory sync EIO), surface
                // `PostPublishVerifyError` carrying `(id, json)` so callers
                // preserve the publication receipt and reconcile cleanly
                // (Round 83 P2-2).
                if let Err(retire_err) =
                    retire_displacement_files_in_pin(req_pin, marker_name, None)
                {
                    return Err(anyhow::Error::new(PostPublishVerifyError {
                        published_id: id,
                        published_bytes: json,
                        source: retire_err,
                    }));
                }
            }
            id
        }
        Ok(None) => {
            if attempted_marker.get() {
                retire_displacement_files_in_pin(req_pin, marker_name, None)?;
            }
            return Ok(None);
        }
        Err(err) => {
            // Only `CasExchangeUndoError` leaves a displaced competing record
            // in `tmp_name` awaiting reconciliation; on pre-exchange errors
            // (including partial journal persistence errors) or
            // `PostRenameSyncError` (where `verify_displaced` already passed
            // and `tmp_name` was unlinked), remove any marker so read-only
            // callers do not hide a settled record (Round 82 P2-9, P2-12).
            let keep_marker = err
                .chain()
                .any(|c| c.is::<crate::lifecycle::CasExchangeUndoError>());
            if attempted_marker.get() && !keep_marker {
                let _ = retire_displacement_files_in_pin(req_pin, marker_name, None);
            }
            return Err(err);
        }
    };
    #[cfg(test)]
    if let Some(hook) =
        TEST_AFTER_PINNED_SAVE_BEFORE_VERIFY_HOOK.with(|cell| cell.borrow_mut().take())
    {
        hook(dir_pin.canonical_path());
    }
    // Re-verify the full directory chain (`dir_pin` -> `calls` -> `requests`)
    // and checked generation AFTER publication so a write that landed inside a
    // concurrently detached `calls/requests` directory can NEVER report `Ok(Some)`
    // (Round 72 P2-14). Wrap verification errors in `PostPublishVerifyError` so
    // callers know the file was already written and can reconcile it (Round 73 P2-5).
    match verify_requests_dir_pins_and_gen(
        dir_pin,
        calls_pin,
        req_pin,
        expected_generation,
        &format!("after {stage}"),
    ) {
        Ok(true) => Ok(Some((published_id, json))),
        Ok(false) => Ok(None),
        Err(verify_err) => Err(anyhow::Error::new(PostPublishVerifyError {
            published_id,
            published_bytes: json,
            source: verify_err,
        })),
    }
}

fn sync_mailbox_dir_for_receipt(box_pin: &crate::lifecycle::ChamberDirPin) -> Result<()> {
    #[cfg(test)]
    if TEST_MAILBOX_SYNC_FAILURES.with(|count| {
        let remaining = count.get();
        count.set(remaining.saturating_sub(1));
        remaining > 0
    }) {
        #[cfg(unix)]
        return Err(std::io::Error::from_raw_os_error(libc::EIO))
            .context("sync pinned mailbox directory for unanswered-call receipt");
        #[cfg(not(unix))]
        return Err(std::io::Error::other("injected mailbox sync EIO"))
            .context("sync pinned mailbox directory for unanswered-call receipt");
    }
    box_pin
        .sync_dir()
        .context("sync pinned mailbox directory for unanswered-call receipt")
}

/// Confirm that a matching unanswered-call notification exists inside
/// `messages/inbox/` or `messages/inbox/archive/` AND that its containing
/// pinned mailbox directory is durably synced and revalidated before callers
/// record `unanswered_notified = true` (Round 77 P2-6, Round 80 P3-1).
fn unanswered_notification_already_written_pinned(
    dir_pin: &crate::lifecycle::ChamberDirPin,
    request_id: &str,
) -> Result<bool> {
    Ok(crate::channel::MessageStore::find_inbox_receipt_in_pin(
        dir_pin,
        MAX_CALL_REQUEST_BYTES,
        Some(sync_mailbox_dir_for_receipt),
        |msg| {
            msg.metadata.get("kind").map(String::as_str) == Some("call_unanswered")
                && msg.metadata.get("call_request_id").map(String::as_str) == Some(request_id)
        },
    )?
    .is_some())
}

fn build_unanswered_message(
    req: &CallRequest,
    reason: UnansweredReason,
    now: NaiveDateTime,
) -> crate::message::Message {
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
    crate::message::Message {
        from: "cryochamber".to_string(),
        subject,
        body,
        timestamp: now,
        metadata,
        is_question: false,
    }
}

fn try_deliver_pending_unanswered_pinned_unlocked(
    dir_pin: &crate::lifecycle::ChamberDirPin,
    calls_pin: &crate::lifecycle::ChamberDirPin,
    req_pin: &crate::lifecycle::ChamberDirPin,
    loaded: &mut LoadedRequest,
    expected_generation: Option<&str>,
    now: NaiveDateTime,
) -> Option<(PathBuf, crate::message::Message)> {
    match deliver_pending_unanswered_pinned(
        dir_pin,
        calls_pin,
        req_pin,
        loaded,
        expected_generation,
        now,
    ) {
        Ok(written) => written,
        Err(err) => {
            eprintln!(
                "Warning: failed to deliver pinned unanswered-call inbox notice for {} (will retry): {err:#}",
                loaded.req.id
            );
            None
        }
    }
}

fn deliver_pending_unanswered_pinned(
    dir_pin: &crate::lifecycle::ChamberDirPin,
    calls_pin: &crate::lifecycle::ChamberDirPin,
    req_pin: &crate::lifecycle::ChamberDirPin,
    loaded: &mut LoadedRequest,
    expected_generation: Option<&str>,
    now: NaiveDateTime,
) -> Result<Option<(PathBuf, crate::message::Message)>> {
    // Only terminal unanswered statuses (`Missed` / `Declined`) are eligible
    // for unanswered-call notifications; a completed callback must never emit
    // an obsolete missed-call wake (Round 79 P2-8).
    if !matches!(
        loaded.req.status,
        CallRequestStatus::Missed | CallRequestStatus::Declined
    ) {
        return Ok(None);
    }
    let Some(reason) = loaded
        .req
        .unanswered_reason
        .filter(|_| !loaded.req.unanswered_notified)
    else {
        return Ok(None);
    };
    // Perform receipt scanning BEFORE final revalidation so any external
    // replacement during mailbox scans is caught immediately before inbox
    // publication (Round 79 P2-8).
    let already_written = unanswered_notification_already_written_pinned(dir_pin, &loaded.req.id)?;
    if !verify_requests_dir_pins_and_gen(
        dir_pin,
        calls_pin,
        req_pin,
        expected_generation,
        "before delivering pinned unanswered-call notice",
    )? {
        return Ok(None);
    }
    let file_name = format!("{}.json", loaded.req.id);
    let Some((live_bytes, live_id, _)) =
        req_pin.read_child_file_with_id_and_mode_bounded(&file_name, MAX_CALL_REQUEST_BYTES)?
    else {
        return Ok(None);
    };
    if live_id != loaded.file_id || live_bytes != loaded.raw_bytes {
        return Ok(None);
    }
    let written = if already_written {
        None
    } else {
        let msg = build_unanswered_message(&loaded.req, reason, now);
        let path = crate::channel::MessageStore::write_inbox_in_pin(dir_pin, &msg)?;
        Some((path, msg))
    };
    let mut updated = loaded.req.clone();
    updated.unanswered_notified = true;
    // The durable inbox message is itself the receipt. A later sweep can mark
    // the request if CAS-saving this flag fails or if the agent archived it.
    let _ = loaded.commit_cas(
        dir_pin,
        calls_pin,
        req_pin,
        updated,
        expected_generation,
        "saving unanswered_notified flag",
    );
    Ok(written)
}

#[cfg(test)]
pub(crate) fn load_request_from_path(path: &Path) -> Result<CallRequest> {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| anyhow::anyhow!("invalid call request filename {}", path.display()))?;
    if !is_valid_request_id(stem) {
        bail!("invalid call request filename stem '{stem}'");
    }
    let Some((raw, _)) = crate::persistence::read_regular_file_bounded(
        path,
        "call request",
        MAX_CALL_REQUEST_BYTES,
    )?
    else {
        bail!("Call request {} disappeared.", path.display());
    };
    let req: CallRequest =
        serde_json::from_slice(&raw).with_context(|| format!("parse {}", path.display()))?;
    if !is_valid_request_id(&req.id) || req.id != stem {
        bail!(
            "call request id '{}' does not match filename stem '{stem}'",
            req.id
        );
    }
    Ok(req)
}

/// Side-effect-free, ABA-safe read-only snapshot of a single call request.
/// Rejects chambers with pending/unreadable resets (Round 83 P2-6), excludes
/// records with an unsettled displacement marker, AND retains the opened file
/// `(dev, ino)` across the final marker check and canonical pathname stat so a
/// publish-and-undo ABA sequence can never expose an uncommitted intermediate
/// status such as a staged `Missed` record (Round 82 P2-12, Round 83 P2-4).
fn load_settled_request_from_dir(chamber_dir: &Path, id: &str) -> Result<Option<CallRequest>> {
    if !is_valid_request_id(id) || has_pending_reset_marker_readonly(chamber_dir) {
        return Ok(None);
    }
    let req_dir = requests_dir(chamber_dir);
    let path = req_dir.join(format!("{id}.json"));
    for _attempt in 0..2 {
        if has_pending_reset_marker_readonly(chamber_dir)
            || has_pending_displacement_marker(&req_dir, id)
        {
            return Ok(None);
        }
        let Some((raw, opened_id, _opened_file)) =
            crate::persistence::read_regular_file_bounded_with_fd(
                &path,
                "call request",
                MAX_CALL_REQUEST_BYTES,
            )?
        else {
            return Ok(None);
        };
        #[cfg(test)]
        if let Some(hook) =
            TEST_AFTER_READONLY_OPEN_BEFORE_VERIFY_HOOK.with(|cell| cell.borrow_mut().take())
        {
            hook(chamber_dir, id);
        }
        if has_pending_reset_marker_readonly(chamber_dir)
            || has_pending_displacement_marker(&req_dir, id)
        {
            return Ok(None);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let live_id = match std::fs::symlink_metadata(&path) {
                Ok(meta) if meta.file_type().is_file() => Some((meta.dev(), meta.ino())),
                Ok(_) => return Ok(None),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(_) => return Ok(None),
            };
            if opened_id != live_id {
                // Canonical pathname was replaced between open and verification
                // (e.g. publish-and-undo ABA); retry once to read the settled file.
                continue;
            }
        }
        // Explicitly retain the opened FD through final marker and pathname
        // verification so the kernel cannot recycle its inode number mid-check
        // (Round 84 P2-4).
        drop(_opened_file);
        #[cfg(not(unix))]
        let _ = opened_id;
        let req: CallRequest =
            serde_json::from_slice(&raw).with_context(|| format!("parse {}", path.display()))?;
        if !is_valid_request_id(&req.id) || req.id != id {
            bail!(
                "call request id '{}' does not match filename stem '{id}'",
                req.id
            );
        }
        return Ok(Some(req));
    }
    Ok(None)
}

fn load_all_unlocked(chamber_dir: &Path) -> Vec<CallRequest> {
    if has_pending_reset_marker_readonly(chamber_dir) {
        return Vec::new();
    }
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
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if file_name.starts_with('.') {
            continue;
        }
        let Some(stem) = file_name.strip_suffix(".json") else {
            continue;
        };
        if !is_valid_request_id(stem) {
            continue;
        }
        match load_settled_request_from_dir(chamber_dir, stem) {
            Ok(Some(req)) => out.push(req),
            Ok(None) => {}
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnansweredReason {
    Declined,
    Missed,
    HungUpEarly,
}

/// Deliver an unanswered-call notice for a request that still matches on
/// disk. A notice already durably present in the live inbox or archive counts
/// as delivered.
pub fn notify_agent_call_unanswered(
    chamber_dir: &Path,
    req: &CallRequest,
    reason: UnansweredReason,
    now: NaiveDateTime,
) -> Result<Option<(PathBuf, crate::message::Message)>> {
    if !path_is_dir_checked(&requests_dir(chamber_dir))? {
        return Ok(None);
    }
    let Some(locks) = lock_current_call_runtime(chamber_dir)? else {
        return Ok(None);
    };
    let Some((calls_pin, req_pin)) = open_existing_requests_dir_pins(&locks.pin)? else {
        return Ok(None);
    };
    let current = load_request_snapshot_in_pinned_dir(
        &locks.pin,
        &calls_pin,
        &req_pin,
        &req.id,
        Some(&locks.generation),
        "loading unanswered-call notice",
    )?;
    if current.as_ref().map(|loaded| &loaded.req) != Some(req) {
        return Ok(None);
    }
    write_unanswered_notice_pinned(&locks.pin, req, reason, now)
}

fn write_unanswered_notice_pinned(
    dir_pin: &ChamberDirPin,
    req: &CallRequest,
    reason: UnansweredReason,
    now: NaiveDateTime,
) -> Result<Option<(PathBuf, crate::message::Message)>> {
    if unanswered_notification_already_written_pinned(dir_pin, &req.id)? {
        return Ok(None);
    }
    let msg = build_unanswered_message(req, reason, now);
    let written = crate::channel::MessageStore::write_inbox_in_pin(dir_pin, &msg)?;
    Ok(Some((written, msg)))
}

/// Apply ordinary ring expiration (`Ringing` past `expires_at` -> `Missed`
/// with deterministic scheduled deadline and `UnansweredReason::Missed`) in
/// memory so sweep, dismissal, and decline share identical expiration rules
/// (Round 78 P2-11).
fn apply_ring_expiry(req: &mut CallRequest, now: NaiveDateTime) -> bool {
    if req.status != CallRequestStatus::Ringing || !req.is_expired_at(now) {
        return false;
    }
    req.status = CallRequestStatus::Missed;
    // Use the scheduled expiration timestamp (not sweep time) so the
    // missed-call watermark is deterministic regardless of hub downtime.
    req.ended_at = Some(req.expires_at.clone());
    if !req.unanswered_notified {
        req.unanswered_reason = Some(UnansweredReason::Missed);
    }
    true
}

/// Transition an expired or dead-lease `Claimed` request back to its prior
/// status (or `Missed` if its ring deadline already passed).
pub(crate) fn apply_claim_release_to_prior(req: &mut CallRequest, now: NaiveDateTime) {
    let prev = req
        .prior_status
        .take()
        .unwrap_or(CallRequestStatus::Ringing);
    req.reservation_id = None;
    req.reservation_expires_at = None;
    req.claim_leased = false;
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
}

/// Apply reservation expiry to a single request in memory (returns true if mutated).
fn apply_reservation_expiry(req: &mut CallRequest, now: NaiveDateTime) -> bool {
    if !req.is_reservation_expired_at(now) {
        return false;
    }
    apply_claim_release_to_prior(req, now);
    true
}

/// Expire any `Ringing` entries whose `expires_at <= now`, any un-upgraded
/// `Claimed` ticket reservations whose `reservation_expires_at <= now`, and any
/// `claim_leased` `Claimed` records whose owning hub/session lease is dead,
/// persisting transitions via conditional CAS against the exact decision-making
/// read snapshot and propagating conflict-reload I/O failures (Round 77 P2-3,
/// Round 79 P2-1..3, P2-9).
fn expire_stale_unlocked(
    pin: &ChamberDirPin,
    calls_pin: &ChamberDirPin,
    req_pin: &ChamberDirPin,
    expected_generation: Option<&str>,
    all: &mut Vec<LoadedRequest>,
    now: NaiveDateTime,
) -> Result<Vec<CallRequest>> {
    let mut expired = Vec::new();
    let mut refreshed = Vec::with_capacity(all.len());
    for mut item in std::mem::take(all) {
        // Clean up abandoned `Creating` staging records older than 60s via
        // FD-anchored identity/bytes-checked removal (never pathname unlink).
        if item.req.status == CallRequestStatus::Creating {
            if let Some(created) = item.req.created_datetime() {
                if (now - created).num_seconds() >= 60 {
                    let file_name = format!("{}.json", item.req.id);
                    match req_pin.remove_child_file_if_matches(
                        &file_name,
                        item.file_id,
                        &item.raw_bytes,
                    ) {
                        Ok(true) => continue,
                        Ok(false) => {
                            // Entry was concurrently removed or replaced; propagate
                            // real read errors instead of silently dropping live calls
                            // (Round 79 P2-9).
                            if let Some(live) = load_request_snapshot_in_pinned_dir(
                                pin,
                                calls_pin,
                                req_pin,
                                &item.req.id,
                                expected_generation,
                                "reloading replaced Creating call request",
                            )? {
                                refreshed.push(live);
                            }
                            continue;
                        }
                        Err(err) => return Err(err),
                    }
                }
            }
            refreshed.push(item);
            continue;
        }

        // Recover any leased `Claimed` request whose owning session/hub died
        // (even without a reservation expiry, across multi-hub / unarchived /
        // post-boot chambers), or release expired un-upgraded reservations
        // (Round 79 P2-1..3).
        let dead_leased_claim =
            if item.req.status == CallRequestStatus::Claimed && item.req.claim_leased {
                let live = match item.req.reservation_id.as_deref() {
                    Some(rid) => claim_lease_is_live(pin, rid)?,
                    None => false,
                };
                !live
            } else {
                false
            };
        if dead_leased_claim || item.req.is_reservation_expired_at(now) {
            let old_res_id = item.req.reservation_id.clone();
            let mut candidate = item.req.clone();
            apply_claim_release_to_prior(&mut candidate, now);
            match item.commit_cas(
                pin,
                calls_pin,
                req_pin,
                candidate,
                expected_generation,
                "expiring stale or dead-lease call claim",
            ) {
                Ok(true) => {
                    if let Some(ref rid) = old_res_id {
                        cleanup_claim_lease_in_pin(pin, rid);
                    }
                    if item.req.status == CallRequestStatus::Missed {
                        let _ = try_deliver_pending_unanswered_pinned_unlocked(
                            pin,
                            calls_pin,
                            req_pin,
                            &mut item,
                            expected_generation,
                            now,
                        );
                        expired.push(item.req.clone());
                    }
                    refreshed.push(item);
                }
                Ok(false) => {
                    if let Some(live) = load_request_snapshot_in_pinned_dir(
                        pin,
                        calls_pin,
                        req_pin,
                        &item.req.id,
                        expected_generation,
                        "reloading replaced call reservation",
                    )? {
                        refreshed.push(live);
                    }
                }
                Err(err) => return Err(err),
            }
            continue;
        }

        if item.req.status == CallRequestStatus::Ringing && item.req.is_expired_at(now) {
            let mut candidate = item.req.clone();
            apply_ring_expiry(&mut candidate, now);
            match item.commit_cas(
                pin,
                calls_pin,
                req_pin,
                candidate,
                expected_generation,
                "expiring ringing call request",
            ) {
                Ok(true) => {
                    let _ = try_deliver_pending_unanswered_pinned_unlocked(
                        pin,
                        calls_pin,
                        req_pin,
                        &mut item,
                        expected_generation,
                        now,
                    );
                    expired.push(item.req.clone());
                    refreshed.push(item);
                }
                Ok(false) => {
                    if let Some(live) = load_request_snapshot_in_pinned_dir(
                        pin,
                        calls_pin,
                        req_pin,
                        &item.req.id,
                        expected_generation,
                        "reloading replaced ringing call request",
                    )? {
                        refreshed.push(live);
                    }
                }
                Err(err) => return Err(err),
            }
            continue;
        }

        // Retry any previously persisted terminal unanswered notification that
        // failed to reach the inbox on an earlier attempt.
        if matches!(
            item.req.status,
            CallRequestStatus::Missed | CallRequestStatus::Declined
        ) && !item.req.unanswered_notified
            && item.req.unanswered_reason.is_some()
        {
            let _ = try_deliver_pending_unanswered_pinned_unlocked(
                pin,
                calls_pin,
                req_pin,
                &mut item,
                expected_generation,
                now,
            );
        }
        refreshed.push(item);
    }
    *all = refreshed;
    Ok(expired)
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

    // Finish any interrupted reset transaction before acquiring call locks and
    // staging a new outbound call request (Round 80 P1-2).
    let _ = crate::lifecycle::complete_interrupted_reset_if_any(chamber_dir)?;
    let Some(locks) = lock_current_call_runtime(chamber_dir)? else {
        bail!("Chamber changed before staging call request.");
    };
    let expected_gen = Some(locks.generation.as_str());
    let calls_pin = locks.pin.open_or_create_child_dir_pin("calls")?;
    let req_pin = calls_pin.open_or_create_child_dir_pin("requests")?;
    let mut all = load_all_snapshots_in_pinned_dir(
        &locks.pin,
        &calls_pin,
        &req_pin,
        expected_gen,
        "loading call requests before staging",
    )?;
    let _ = expire_stale_unlocked(
        &locks.pin,
        &calls_pin,
        &req_pin,
        expected_gen,
        &mut all,
        now,
    )?;

    if all.iter().any(|item| {
        matches!(
            item.req.status,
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
            .filter(|item| item.req.status != CallRequestStatus::Creating)
            .filter_map(|item| item.req.created_datetime())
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
        claim_leased: false,
    };
    if publish_request_cas_in_pinned_dir(
        &locks.pin,
        &calls_pin,
        &req_pin,
        None,
        &req,
        expected_gen,
        "staging call request",
    )?
    .is_none()
    {
        bail!("Chamber or call request changed while staging call request.");
    }
    Ok(req)
}

/// Promote a staged `Creating` request to `Ringing` so watchers can ring devices.
pub fn activate_call_request(chamber_dir: &Path, id: &str) -> Result<CallRequest> {
    if !is_valid_request_id(id) {
        bail!("invalid call request id '{id}'");
    }
    let Some(locks) = lock_current_call_runtime(chamber_dir)? else {
        bail!("Chamber changed before activating call request.");
    };
    let expected_gen = Some(locks.generation.as_str());
    let Some((calls_pin, req_pin)) = open_existing_requests_dir_pins(&locks.pin)? else {
        bail!("Call requests directory disappeared before activation.");
    };
    let Some(mut loaded) = load_request_snapshot_in_pinned_dir(
        &locks.pin,
        &calls_pin,
        &req_pin,
        id,
        expected_gen,
        "loading staged call request for activation",
    )?
    else {
        bail!("Call request {id} disappeared before activation.");
    };
    if loaded.req.status == CallRequestStatus::Creating {
        let mut next = loaded.req.clone();
        next.status = CallRequestStatus::Ringing;
        if !loaded.commit_cas(
            &locks.pin,
            &calls_pin,
            &req_pin,
            next,
            expected_gen,
            "activating staged call request",
        )? {
            bail!("Call request changed before activation.");
        }
    }
    Ok(loaded.req)
}

/// Remove a staged `Creating` request when outbox publication fails so no
/// orphan ring or cooldown entry remains on disk.
pub fn abort_staged_call_request(chamber_dir: &Path, id: &str) {
    if !is_valid_request_id(id) {
        return;
    }
    if !matches!(path_is_dir_checked(&requests_dir(chamber_dir)), Ok(true)) {
        return;
    }
    if let Ok(Some(locks)) = lock_current_call_runtime(chamber_dir) {
        let expected_gen = Some(locks.generation.as_str());
        if let Ok(Some((calls_pin, req_pin))) = open_existing_requests_dir_pins(&locks.pin) {
            if let Ok(Some(loaded)) = load_request_snapshot_in_pinned_dir(
                &locks.pin,
                &calls_pin,
                &req_pin,
                id,
                expected_gen,
                "loading staged call request for abort",
            ) {
                if loaded.req.status == CallRequestStatus::Creating {
                    let file_name = format!("{id}.json");
                    let _ = req_pin.remove_child_file_if_matches(
                        &file_name,
                        loaded.file_id,
                        &loaded.raw_bytes,
                    );
                }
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
    let mut req = load_settled_request_from_dir(chamber_dir, id).ok()??;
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

/// Like [`list_ringing_readonly`], pairing the read with a single [`ClockPair`]
/// instant so initial SSE snapshots and push replay compute consistent UTC
/// deadlines without clock drift (Round 79 P2-15).
pub fn list_ringing_readonly_with_utc(chamber_dir: &Path) -> (Vec<CallRequest>, ClockPair) {
    let clock = ClockPair::now();
    (list_ringing_readonly(chamber_dir, clock.local), clock)
}

/// List all currently `Ringing` requests in `chamber_dir`, expiring any stale
/// `Ringing` entries (or expired un-upgraded reservations) on disk and retrying
/// pending unanswered notifications. Returns `(ringing, newly_expired)`.
pub(crate) type RingingPollResult = (Vec<CallRequest>, Vec<CallRequest>, NaiveDateTime, i64);

pub fn list_ringing(
    chamber_dir: &Path,
    now: NaiveDateTime,
) -> Result<(Vec<CallRequest>, Vec<CallRequest>)> {
    let Some((ringing, expired, _, _)) =
        list_ringing_inner(chamber_dir, Some(now), None, None, None)?
    else {
        return Ok((Vec::new(), Vec::new()));
    };
    Ok((ringing, expired))
}

/// Like [`list_ringing`], sampling wall-clock time AFTER lock acquisition so
/// blocking lock waits do not skew expiry checks, and returning the sampled
/// timestamp alongside `(ringing, newly_expired)` (Round 77 P2-5).
pub fn list_ringing_now(
    chamber_dir: &Path,
) -> Result<(Vec<CallRequest>, Vec<CallRequest>, NaiveDateTime)> {
    match list_ringing_inner(chamber_dir, None, None, None, None)? {
        Some((ringing, expired, now, _)) => Ok((ringing, expired, now)),
        None => Ok((Vec::new(), Vec::new(), ClockPair::now().local)),
    }
}

/// Like [`list_ringing_now`], also returning the paired UTC millisecond
/// timestamp sampled at the exact instant `now` was captured so callers compute
/// consistent absolute deadlines without post-poll clock drift (Round 78 P2-10).
pub fn list_ringing_now_with_utc(chamber_dir: &Path) -> Result<RingingPollResult> {
    match list_ringing_inner(chamber_dir, None, None, None, None)? {
        Some(res) => Ok(res),
        None => {
            let clock = ClockPair::now();
            Ok((Vec::new(), Vec::new(), clock.local, clock.utc_ms))
        }
    }
}

/// Pin-, generation-, and live-eligibility-gated variant of
/// [`list_ringing_now_with_utc`] used by Hub chamber watchers and HTTP ringing
/// queries. Returns `Ok(None)` when the sweep was skipped (e.g., contended
/// `.lifecycle.lock`, ineligible/archived chamber, or stale pin/generation) so
/// callers preserve existing state instead of mistaking a skipped tick for an
/// authoritative empty ringing set (Round 85 P2-18, Round 86 P2-17, P2-18).
pub(crate) fn list_ringing_now_with_utc_checked_with_pin(
    chamber_dir: &Path,
    expected_pin: Option<&ChamberDirPin>,
    expected_generation: Option<&str>,
    still_eligible: Option<&dyn Fn() -> Result<bool>>,
) -> Result<Option<RingingPollResult>> {
    list_ringing_inner(
        chamber_dir,
        None,
        expected_pin,
        expected_generation,
        still_eligible,
    )
}

fn list_ringing_inner(
    chamber_dir: &Path,
    now_override: Option<NaiveDateTime>,
    expected_pin: Option<&ChamberDirPin>,
    expected_generation: Option<&str>,
    still_eligible: Option<&dyn Fn() -> Result<bool>>,
) -> Result<Option<RingingPollResult>> {
    let sample_now = || {
        let clock = ClockPair::now();
        (now_override.unwrap_or(clock.local), clock.utc_ms)
    };
    if let Some(pin) = expected_pin {
        if !pin.verify_checked("before listing ringing call requests")? {
            return Ok(None);
        }
    }
    // Checked, non-mutating absence fast path so polling chambers with no
    // call requests (or undergoing deletion) never creates `.cryo/` or lock
    // files (Round 77 P2-4).
    if !path_is_dir_checked(&requests_dir(chamber_dir))? {
        if let Some(check) = still_eligible {
            if !check()? {
                return Ok(None);
            }
        }
        let (now, utc_ms) = sample_now();
        return Ok(Some((Vec::new(), Vec::new(), now, utc_ms)));
    }
    let Some(locks) =
        lock_current_call_runtime_with_pin(chamber_dir, expected_pin, expected_generation)?
    else {
        return Ok(None);
    };
    // When live eligibility gating is requested (Hub watchers / HTTP sweeps),
    // acquire a NON-BLOCKING `.lifecycle.lock` before evaluating
    // `still_eligible()`. Because `LOCK_NB` never waits, this cannot introduce
    // an AB-BA wait cycle with threads holding `.lifecycle.lock` ->
    // `.reset.lock`, while strictly excluding concurrent archive/delete across
    // the eligibility check and any call-request mutation. A contended lock
    // returns `Ok(None)` (skipped) rather than an empty list (Round 85 P2-18,
    // Round 86 P2-18).
    let _lifecycle_lock = if still_eligible.is_some() {
        let target_dir = locks.pin.canonical_path();
        let lifecycle_lock_path = target_dir.join(".cryo").join(".lifecycle.lock");
        match crate::persistence::FileLock::try_lock_exclusive_in_existing_dir_distinct_from(
            target_dir,
            &lifecycle_lock_path,
            &locks._reset,
        ) {
            Ok(Some(lock)) => {
                if lock.file_id()? == locks._calls.file_id()?
                    || !crate::lifecycle::verify_cryo_lock_matches_pin(
                        &locks.pin,
                        &lock,
                        ".lifecycle.lock",
                        "under watcher lifecycle lock before ringing sweep",
                    )?
                {
                    return Ok(None);
                }
                Some(lock)
            }
            Ok(None) => return Ok(None),
            Err(e) if crate::lifecycle::is_confirmed_dir_absence_or_type_mismatch(&e) => {
                return Ok(None);
            }
            Err(e) => {
                return Err(e).context("acquire non-blocking lifecycle lock for watcher sweep");
            }
        }
    } else {
        None
    };
    if let Some(check) = still_eligible {
        if !check()? {
            return Ok(None);
        }
    }
    let expected_gen = Some(locks.generation.as_str());
    let Some((calls_pin, req_pin)) = open_existing_requests_dir_pins(&locks.pin)? else {
        let (now, utc_ms) = sample_now();
        return Ok(Some((Vec::new(), Vec::new(), now, utc_ms)));
    };
    let mut all = load_all_snapshots_in_pinned_dir(
        &locks.pin,
        &calls_pin,
        &req_pin,
        expected_gen,
        "loading ringing call requests",
    )?;
    #[cfg(test)]
    if let Some(hook) = TEST_AFTER_SWEEP_LOAD.with(|cell| cell.borrow_mut().take()) {
        hook(locks.pin.canonical_path());
    }
    let (now, now_utc_ms) = sample_now();
    if !verify_requests_dir_pins_and_gen(
        &locks.pin,
        &calls_pin,
        &req_pin,
        expected_gen,
        "before applying ringing sweep",
    )? {
        return Ok(None);
    }
    let expired = expire_stale_unlocked(
        &locks.pin,
        &calls_pin,
        &req_pin,
        expected_gen,
        &mut all,
        now,
    )?;
    let ringing = all
        .into_iter()
        .filter(|item| {
            item.req.status == CallRequestStatus::Ringing && !item.req.is_expired_at(now)
        })
        .map(|item| item.req)
        .collect();
    Ok(Some((ringing, expired, now, now_utc_ms)))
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
    if !path_is_dir_checked(&requests_dir(chamber_dir))? {
        return Ok(ClaimOutcome::NotFound);
    }
    let Some(locks) = lock_current_call_runtime(chamber_dir)? else {
        return Ok(ClaimOutcome::NotFound);
    };
    let expected_gen = Some(locks.generation.as_str());
    let Some((calls_pin, req_pin)) = open_existing_requests_dir_pins(&locks.pin)? else {
        return Ok(ClaimOutcome::NotFound);
    };
    let Some(mut loaded) = load_request_snapshot_in_pinned_dir(
        &locks.pin,
        &calls_pin,
        &req_pin,
        id,
        expected_gen,
        "loading call request for reservation",
    )?
    else {
        return Ok(ClaimOutcome::NotFound);
    };

    // Expire any stale un-upgraded reservation first so a previous abandoned
    // ticket never permanently blocks a retry.
    let mut next = loaded.req.clone();
    if apply_reservation_expiry(&mut next, now)
        && !loaded.commit_cas(
            &locks.pin,
            &calls_pin,
            &req_pin,
            next,
            expected_gen,
            "persisting expired call reservation",
        )?
    {
        bail!("Call request changed before reservation.");
    }

    match loaded.req.status {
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
    let mut reserved = loaded.req.clone();
    reserved.prior_status = Some(reserved.status);
    reserved.status = CallRequestStatus::Claimed;
    reserved.claimed_at = Some(now.format(CALL_TIMESTAMP_FMT).to_string());
    reserved.ended_at = None;
    reserved.reservation_id = Some(reservation_id);
    reserved.reservation_expires_at = Some(reserve_until.format(CALL_TIMESTAMP_FMT).to_string());
    if !loaded.commit_cas(
        &locks.pin,
        &calls_pin,
        &req_pin,
        reserved,
        expected_gen,
        "saving call reservation",
    )? {
        bail!("Call request changed before reservation.");
    }
    Ok(ClaimOutcome::Claimed(Box::new(loaded.req)))
}

/// Identity-, reset-lock-, and generation-guarded variant of
/// [`reserve_call_request`] acquiring `.reset.lock` -> `.call-requests.lock` in
/// consistent order, verifying `dir_pin` + `expected_generation` AND sampling
/// wall-clock time AFTER lock acquisition, and reading/writing strictly
/// through pinned `calls`/`requests` directory FDs (Round 70 P2-16,
/// Round 70 P2-17, Round 70 P2-18).
pub fn reserve_call_request_checked_with_pin(
    chamber_dir: &Path,
    dir_pin: &crate::lifecycle::ChamberDirPin,
    id: &str,
    expected_generation: Option<&str>,
    reservation_ttl_secs: u64,
    allow_callback: bool,
) -> Result<ClaimOutcome> {
    let (outcome, _) = reserve_call_request_checked_with_pin_inner(
        chamber_dir,
        dir_pin,
        id,
        expected_generation,
        reservation_ttl_secs,
        allow_callback,
        false,
    )?;
    Ok(outcome)
}

/// Like [`reserve_call_request_checked_with_pin`], additionally acquiring a
/// kernel-enforced per-reservation [`CallClaimLease`] (`claim_leased = true`)
/// BEFORE publishing the reserved `Claimed` record so live claims cannot be
/// reclaimed by another hub or deferred retry, while crashed orphans are
/// recoverable immediately by any hub or sweep (Round 79 P2-1..3).
pub fn reserve_call_request_leased_checked_with_pin(
    chamber_dir: &Path,
    dir_pin: &crate::lifecycle::ChamberDirPin,
    id: &str,
    expected_generation: Option<&str>,
    reservation_ttl_secs: u64,
    allow_callback: bool,
) -> Result<(ClaimOutcome, Option<CallClaimLease>)> {
    reserve_call_request_checked_with_pin_inner(
        chamber_dir,
        dir_pin,
        id,
        expected_generation,
        reservation_ttl_secs,
        allow_callback,
        true,
    )
}

fn reserve_call_request_checked_with_pin_inner(
    chamber_dir: &Path,
    dir_pin: &crate::lifecycle::ChamberDirPin,
    id: &str,
    expected_generation: Option<&str>,
    reservation_ttl_secs: u64,
    allow_callback: bool,
    acquire_lease: bool,
) -> Result<(ClaimOutcome, Option<CallClaimLease>)> {
    if !is_valid_request_id(id) {
        return Ok((ClaimOutcome::NotFound, None));
    }
    let effective_dir = dir_pin.canonical_path();
    let _ = chamber_dir;
    let Some(_reset_lock) = crate::lifecycle::chamber_reset_lock_in_existing_dir(effective_dir)?
    else {
        return Err(anyhow::Error::new(CallRequestChamberChangedError(
            "Chamber directory disappeared before call reservation.".into(),
        )));
    };
    if dir_pin
        .verify("under reset lock before reserving call request")
        .is_err()
    {
        return Err(anyhow::Error::new(CallRequestChamberChangedError(
            "Chamber directory was replaced before call reservation.".into(),
        )));
    }
    if let Some(exp_gen) = expected_generation {
        if crate::lifecycle::chamber_generation_checked(effective_dir)? != exp_gen {
            return Err(anyhow::Error::new(CallRequestChamberChangedError(
                "Chamber was reset before call reservation.".into(),
            )));
        }
    }
    let _lock = match lock_call_requests_after_reset(effective_dir, &_reset_lock) {
        Ok(lock) => lock,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(anyhow::Error::new(CallRequestChamberChangedError(
                "Chamber directory disappeared before call-request lock.".into(),
            )));
        }
        Err(err) => return Err(err).context("lock call requests directory"),
    };
    if dir_pin
        .verify("under call-requests lock before reserving call request")
        .is_err()
    {
        return Err(anyhow::Error::new(CallRequestChamberChangedError(
            "Chamber directory was replaced while waiting for call-request lock.".into(),
        )));
    }
    if let Some(exp_gen) = expected_generation {
        if crate::lifecycle::chamber_generation_checked(effective_dir)? != exp_gen {
            return Err(anyhow::Error::new(CallRequestChamberChangedError(
                "Chamber was reset while waiting for call-request lock.".into(),
            )));
        }
    }
    if crate::lifecycle::has_pending_reset_marker_in_pin(dir_pin)? {
        return Err(anyhow::Error::new(CallRequestChamberChangedError(
            "Chamber has a pending interrupted reset; refusing call reservation.".into(),
        )));
    }
    let Some((calls_pin, req_pin)) = open_existing_requests_dir_pins(dir_pin)? else {
        return Ok((ClaimOutcome::NotFound, None));
    };
    let Some(mut loaded) = load_request_snapshot_in_pinned_dir(
        dir_pin,
        &calls_pin,
        &req_pin,
        id,
        expected_generation,
        "loading call request for pinned reservation",
    )?
    else {
        return Ok((ClaimOutcome::NotFound, None));
    };

    // Sample wall-clock time AFTER acquiring BOTH `.reset.lock` and
    // `.call-requests.lock` so lock contention cannot skew expiry or TTL
    // (Round 70 P2-18). Also recover a dead-lease orphan before admitting a
    // fresh claim (Round 79 P2-3).
    let now = chrono::Local::now().naive_local();
    let dead_leased = loaded.req.status == CallRequestStatus::Claimed
        && loaded.req.claim_leased
        && !loaded
            .req
            .reservation_id
            .as_deref()
            .map_or(Ok(false), |rid| claim_lease_is_live(dir_pin, rid))?;
    if dead_leased || loaded.req.is_reservation_expired_at(now) {
        let old_rid = loaded.req.reservation_id.clone();
        let mut next = loaded.req.clone();
        apply_claim_release_to_prior(&mut next, now);
        if !loaded.commit_cas(
            dir_pin,
            &calls_pin,
            &req_pin,
            next,
            expected_generation,
            "persisting expired or dead-lease call reservation before re-reserve",
        )? {
            return Err(anyhow::Error::new(CallRequestChamberChangedError(
                "Chamber or call request changed while expiring stale reservation.".into(),
            )));
        }
        if let Some(ref rid) = old_rid {
            cleanup_claim_lease_in_pin(dir_pin, rid);
        }
    }

    match loaded.req.status {
        CallRequestStatus::Creating => return Ok((ClaimOutcome::NotFound, None)),
        CallRequestStatus::Claimed => return Ok((ClaimOutcome::AlreadyClaimed, None)),
        CallRequestStatus::Declined if !allow_callback => {
            return Ok((ClaimOutcome::Declined, None))
        }
        CallRequestStatus::Completed if !allow_callback => {
            return Ok((ClaimOutcome::AlreadyClaimed, None))
        }
        CallRequestStatus::Ringing
        | CallRequestStatus::Missed
        | CallRequestStatus::Declined
        | CallRequestStatus::Completed => {}
    }

    let reservation_id = uuid::Uuid::new_v4().to_string();
    let lease = if acquire_lease {
        Some(acquire_claim_lease_in_pin(dir_pin, &reservation_id)?)
    } else {
        None
    };
    let reserve_until = now + TimeDelta::seconds(reservation_ttl_secs.max(5) as i64);
    let mut reserved = loaded.req.clone();
    reserved.prior_status = Some(reserved.status);
    reserved.status = CallRequestStatus::Claimed;
    reserved.claimed_at = Some(now.format(CALL_TIMESTAMP_FMT).to_string());
    reserved.ended_at = None;
    reserved.reservation_id = Some(reservation_id.clone());
    reserved.reservation_expires_at = Some(reserve_until.format(CALL_TIMESTAMP_FMT).to_string());
    reserved.claim_leased = lease.is_some();
    if !loaded.commit_cas(
        dir_pin,
        &calls_pin,
        &req_pin,
        reserved,
        expected_generation,
        "saving pinned call reservation",
    )? {
        drop(lease);
        if acquire_lease {
            cleanup_claim_lease_in_pin(dir_pin, &reservation_id);
        }
        return Err(anyhow::Error::new(CallRequestChamberChangedError(
            "Chamber or call request changed before call reservation could be persisted.".into(),
        )));
    }
    Ok((ClaimOutcome::Claimed(Box::new(loaded.req)), lease))
}

/// Commit a reserved claim once the voice WebSocket session actually starts.
/// Clears `reservation_expires_at` so the live session's `OutboundCallGuard`
/// owns finalization from this point forward.
pub fn commit_call_request_claim(
    chamber_dir: &Path,
    id: &str,
    reservation_id: &str,
) -> Result<bool> {
    commit_call_request_claim_checked_with_pin_at(chamber_dir, None, id, reservation_id, None, None)
}

/// Like [`commit_call_request_claim`], using an explicit timestamp `now` for
/// deterministic expiry checks while reusing the full reconciled commit
/// implementation (Round 79 P3-1).
pub fn commit_call_request_claim_at(
    chamber_dir: &Path,
    id: &str,
    reservation_id: &str,
    now: NaiveDateTime,
) -> Result<bool> {
    commit_call_request_claim_checked_with_pin_at(
        chamber_dir,
        None,
        id,
        reservation_id,
        None,
        Some(now),
    )
}

/// Commit a call-request reservation strictly under `.reset.lock` ->
/// `.call-requests.lock` (matching `finish_call_request_checked_with_pin_outcome`)
/// while verifying `dir_pin` AND `expected_generation`, sampling wall-clock
/// time AFTER acquiring both locks, and reading/writing strictly through
/// pinned `calls`/`requests` directory FDs so a concurrent reset, replacement,
/// or lock contention past reservation expiry can NEVER commit a stale or
/// expired reservation (Round 69 P2-14, Round 70 P2-17, Round 70 P2-18).
pub fn commit_call_request_claim_checked_with_pin(
    chamber_dir: &Path,
    dir_pin: Option<&crate::lifecycle::ChamberDirPin>,
    id: &str,
    reservation_id: &str,
    expected_generation: Option<&str>,
) -> Result<bool> {
    commit_call_request_claim_checked_with_pin_at(
        chamber_dir,
        dir_pin,
        id,
        reservation_id,
        expected_generation,
        None,
    )
}

fn commit_call_request_claim_checked_with_pin_at(
    chamber_dir: &Path,
    dir_pin: Option<&crate::lifecycle::ChamberDirPin>,
    id: &str,
    reservation_id: &str,
    expected_generation: Option<&str>,
    now_override: Option<NaiveDateTime>,
) -> Result<bool> {
    if !is_valid_request_id(id) {
        return Ok(false);
    }
    let effective_dir = dir_pin.map(|p| p.canonical_path()).unwrap_or(chamber_dir);
    if !path_is_dir_checked(&requests_dir(effective_dir))? {
        return Ok(false);
    }
    let Some(_reset_lock) = crate::lifecycle::chamber_reset_lock_in_existing_dir(effective_dir)?
    else {
        return Ok(false);
    };
    let owned_pin;
    let active_pin = match dir_pin {
        Some(pin) => {
            if pin.verify("before committing voice call claim").is_err() {
                return Ok(false);
            }
            pin
        }
        None => {
            owned_pin = match crate::lifecycle::ChamberDirPin::capture(effective_dir) {
                Ok(p) => p,
                Err(_) => return Ok(false),
            };
            &owned_pin
        }
    };
    let live_gen = crate::lifecycle::chamber_generation_checked(active_pin.canonical_path())?;
    if let Some(exp_gen) = expected_generation {
        if live_gen != exp_gen {
            return Ok(false);
        }
    }
    let effective_gen = expected_generation.or(Some(live_gen.as_str()));
    let _lock = match lock_call_requests_after_reset(active_pin.canonical_path(), &_reset_lock) {
        Ok(lock) => lock,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err).context("lock call requests directory"),
    };
    // Re-verify pinned directory identity and checked generation AFTER
    // acquiring `.call-requests.lock` so blocking lock contention cannot cross
    // a reset or replacement (Round 69 P2-14, Round 70 P2-17).
    if active_pin
        .verify("under call-request lock before committing claim")
        .is_err()
    {
        return Ok(false);
    }
    if let Some(exp_gen) = effective_gen {
        if crate::lifecycle::chamber_generation_checked(active_pin.canonical_path())? != exp_gen {
            return Ok(false);
        }
    }
    if crate::lifecycle::has_pending_reset_marker_in_pin(active_pin)? {
        return Ok(false);
    }
    let Some((calls_pin, req_pin)) = open_existing_requests_dir_pins(active_pin)? else {
        return Ok(false);
    };
    let Some(mut loaded) = load_request_snapshot_in_pinned_dir(
        active_pin,
        &calls_pin,
        &req_pin,
        id,
        effective_gen,
        "loading call request for pinned commit",
    )?
    else {
        return Ok(false);
    };
    if loaded.req.status != CallRequestStatus::Claimed
        || loaded.req.reservation_id.as_deref() != Some(reservation_id)
    {
        return Ok(false);
    }
    // Sample effective wall-clock time AFTER acquiring BOTH `.reset.lock` and
    // `.call-requests.lock` unless deterministic `now_override` was provided
    // (Round 70 P2-18, Round 79 P3-1).
    let effective_now = now_override.unwrap_or_else(|| chrono::Local::now().naive_local());
    let mut expired_check = loaded.req.clone();
    if apply_reservation_expiry(&mut expired_check, effective_now) {
        // Only remove the reservation lease when the release CAS POSITIVELY
        // published; on `Ok(false)` a competing edit (such as a live expiry
        // extension carrying the same reservation_id) won and still needs its
        // lease pathname (Round 85 P2-7).
        if loaded.commit_cas(
            active_pin,
            &calls_pin,
            &req_pin,
            expired_check,
            effective_gen,
            "persisting expired call claim during commit",
        )? {
            cleanup_claim_lease_in_pin(active_pin, reservation_id);
            if loaded.req.status == CallRequestStatus::Missed {
                let _ = try_deliver_pending_unanswered_pinned_unlocked(
                    active_pin,
                    &calls_pin,
                    &req_pin,
                    &mut loaded,
                    effective_gen,
                    effective_now,
                );
            }
        }
        return Ok(false);
    }
    let prior_req = loaded.req.clone();
    let mut committed_req = loaded.req.clone();
    committed_req.reservation_expires_at = None;
    let committed_bytes_expected = serde_json::to_string_pretty(&committed_req)
        .context("serialize committed call request")?
        .into_bytes();

    // Shared lock-held reconciliation helper returning `Ok(true)` ONLY when
    // rollback positively replaced our stranded `Claimed` file on disk,
    // `Ok(false)` when already gone/replaced (skipped), or
    // `Err(CallClaimUnreconciledError)` when rollback failed. Uses the
    // secondary `.cryo-restore-<id>.json` write-ahead journal so a competing
    // edit displaced during rollback is preserved and tracked (Round 71 P2-16,
    // Round 73 P2-5, Round 79 P2-7, Round 85 P2-5, P2-6).
    let reconcile_published_claim = |committed_id: Option<(u64, u64)>,
                                     committed_bytes: &[u8],
                                     trigger: &anyhow::Error|
     -> Result<bool> {
        if let Ok(false) = verify_requests_dir_pins_and_gen(
            active_pin,
            &calls_pin,
            &req_pin,
            effective_gen,
            "checking generation before call claim reconciliation",
        ) {
            return Ok(false);
        }
        let file_name = format!("{id}.json");
        let _ = req_pin.recover_interrupted_cas_in_pin(&file_name);
        let mut reverted = prior_req.clone();
        let now_after = now_override.unwrap_or_else(|| chrono::Local::now().naive_local());
        let prev = reverted
            .prior_status
            .take()
            .unwrap_or(CallRequestStatus::Ringing);
        reverted.reservation_id = None;
        reverted.reservation_expires_at = None;
        reverted.claim_leased = false;
        let mut became_missed = false;
        if prev == CallRequestStatus::Ringing {
            if reverted.is_expired_at(now_after) {
                reverted.status = CallRequestStatus::Missed;
                reverted.ended_at = Some(reverted.expires_at.clone());
                if !reverted.unanswered_notified {
                    reverted.unanswered_reason = Some(UnansweredReason::Missed);
                }
                became_missed = true;
            } else {
                reverted.status = CallRequestStatus::Ringing;
                reverted.claimed_at = None;
                reverted.ended_at = None;
            }
        } else {
            reverted.status = prev;
        }
        let rollback_marker = restore_marker_name(&reverted.id);
        let finish_reverted = |reverted_id: Option<(u64, u64)>, reverted_bytes: Vec<u8>| {
            cleanup_claim_lease_in_pin(active_pin, reservation_id);
            if became_missed {
                let mut reverted_loaded = LoadedRequest {
                    req: reverted.clone(),
                    file_id: reverted_id,
                    raw_bytes: reverted_bytes,
                };
                let _ = try_deliver_pending_unanswered_pinned_unlocked(
                    active_pin,
                    &calls_pin,
                    &req_pin,
                    &mut reverted_loaded,
                    effective_gen,
                    now_after,
                );
            }
            Ok(true)
        };
        match publish_request_cas_in_pinned_dir_with_marker(
            active_pin,
            &calls_pin,
            &req_pin,
            Some((committed_id, committed_bytes)),
            &reverted,
            &rollback_marker,
            effective_gen,
            "rolling back unverified call claim",
        ) {
            Ok(Some((reverted_id, reverted_bytes))) => finish_reverted(reverted_id, reverted_bytes),
            Ok(None) => Ok(false),
            Err(rec_err) => {
                if let Ok(Some((pub_id, pub_bytes))) =
                    extract_post_publish_receipt(&rec_err, &reverted)
                {
                    if let Ok(Some((live_id, live_bytes))) =
                        reconcile_post_publish_receipt_in_pin_with_marker(
                            active_pin,
                            &calls_pin,
                            &req_pin,
                            &reverted.id,
                            &rollback_marker,
                            pub_id,
                            &pub_bytes,
                            effective_gen,
                            "rolling back unverified call claim",
                        )
                    {
                        return finish_reverted(live_id, live_bytes);
                    }
                }
                let (disp_path, was_concurrent) = rec_err
                    .chain()
                    .find_map(|c| c.downcast_ref::<crate::lifecycle::CasExchangeUndoError>())
                    .map(|cas| {
                        (
                            Some(cas.displaced_recovery_path.clone()),
                            cas.was_concurrent_modification,
                        )
                    })
                    .unwrap_or((None, false));
                Err(anyhow::Error::new(CallClaimUnreconciledError {
                    detail: format!(
                        "post-publish claim check failed ({trigger:#}) and conditional rollback failed ({rec_err:#}); reservation {reservation_id} for {id} may still be Claimed on disk"
                    ),
                    displaced_recovery_path: disp_path.clone(),
                    was_concurrent_modification: was_concurrent,
                    emergency_receipt: Some(EmergencyClaimReceipt {
                        displaced_recovery_path: disp_path,
                        published_id: committed_id,
                        published_bytes: committed_bytes.to_vec(),
                    }),
                }))
            }
        }
    };

    match publish_request_cas_in_pinned_dir(
        active_pin,
        &calls_pin,
        &req_pin,
        Some((loaded.file_id, loaded.raw_bytes.as_slice())),
        &committed_req,
        effective_gen,
        "committing call request claim",
    ) {
        Ok(Some((committed_id, committed_bytes))) => {
            #[cfg(test)]
            if let Some(hook) =
                TEST_BEFORE_VISIBILITY_LOAD_HOOK.with(|cell| cell.borrow_mut().take())
            {
                hook(active_pin.canonical_path());
            }
            match load_request_snapshot_in_pinned_dir(
                active_pin,
                &calls_pin,
                &req_pin,
                id,
                effective_gen,
                "confirming committed call claim visibility",
            ) {
                Ok(visible) => Ok(visible.is_some_and(|v| {
                    v.req.status == CallRequestStatus::Claimed
                        && v.req.reservation_id.as_deref() == Some(reservation_id)
                        && v.req.reservation_expires_at.is_none()
                })),
                Err(vis_err) => {
                    reconcile_published_claim(committed_id, &committed_bytes, &vis_err)?;
                    Ok(false)
                }
            }
        }
        Ok(None) => Ok(false),
        Err(err) => {
            if let Some(post_sync) = err
                .chain()
                .find_map(|cause| cause.downcast_ref::<crate::lifecycle::PostRenameSyncError>())
            {
                reconcile_published_claim(post_sync.published_id, &committed_bytes_expected, &err)?;
                return Ok(false);
            }
            if let Some(post_ver) = err
                .chain()
                .find_map(|cause| cause.downcast_ref::<PostPublishVerifyError>())
            {
                reconcile_published_claim(post_ver.published_id, &post_ver.published_bytes, &err)?;
                return Ok(false);
            }
            if let Some(cas_err) = err
                .chain()
                .find_map(|cause| cause.downcast_ref::<crate::lifecycle::CasExchangeUndoError>())
            {
                let displaced_name = cas_err
                    .displaced_recovery_path
                    .file_name()
                    .and_then(|n| n.to_str());
                let displaced_matches_original = !cas_err.was_concurrent_modification
                    && displaced_name.is_some_and(|tmp_name| {
                        matches!(
                            req_pin.read_child_file_with_id_and_mode_bounded(
                                tmp_name,
                                MAX_CALL_REQUEST_BYTES
                            ),
                            Ok(Some((bytes, disp_id, _)))
                                if disp_id == loaded.file_id && bytes == loaded.raw_bytes
                        )
                    });
                let marker_name = displaced_marker_name(id);
                if displaced_matches_original {
                    // Only unlink the redundant displaced snapshot when
                    // rollback POSITIVELY replaced our stranded Claimed file
                    // (not when rollback skipped), retiring the marker FIRST
                    // (Round 79 P2-7, Round 82 P2-10).
                    let rolled_back = reconcile_published_claim(
                        cas_err.published_id,
                        &committed_bytes_expected,
                        &err,
                    )?;
                    if rolled_back {
                        retire_displacement_files_in_pin(&req_pin, &marker_name, displaced_name)?;
                    }
                    return Ok(false);
                }
                let file_name = format!("{id}.json");
                let staged_live = match req_pin
                    .read_child_file_with_id_and_mode_bounded(&file_name, MAX_CALL_REQUEST_BYTES)
                {
                    Ok(Some((bytes, live_id, _))) => {
                        live_id == cas_err.published_id && bytes == committed_bytes_expected
                    }
                    Ok(None) => false,
                    Err(_) => true,
                };
                if staged_live {
                    // The write-ahead displacement journal was already
                    // persisted and synced BEFORE `renameat_dir_exchange` in
                    // `publish_request_cas_in_pinned_dir` (Round 82 P2-9).
                    return Err(anyhow::Error::new(CallClaimUnreconciledError {
                        detail: format!(
                            "atomic exchange undo failed while committed claim for {id} (reservation {reservation_id}) may remain live ({err:#})"
                        ),
                        displaced_recovery_path: Some(cas_err.displaced_recovery_path.clone()),
                        was_concurrent_modification: cas_err.was_concurrent_modification,
                        emergency_receipt: Some(EmergencyClaimReceipt {
                            displaced_recovery_path: Some(cas_err.displaced_recovery_path.clone()),
                            published_id: cas_err.published_id,
                            published_bytes: committed_bytes_expected,
                        }),
                    }));
                }
                retire_displacement_files_in_pin(&req_pin, &marker_name, displaced_name)?;
                return Ok(false);
            }
            Err(err)
        }
    }
}

/// Release a reserved call request when ticket minting fails, the ticket
/// expires, auth revokes before upgrade, or WebSocket upgrade fails.
pub fn release_call_request_reservation(
    chamber_dir: &Path,
    id: &str,
    reservation_id: &str,
    now: NaiveDateTime,
) -> Result<ReleaseOutcome> {
    release_call_request_reservation_checked_with_pin_inner(
        chamber_dir,
        None,
        id,
        reservation_id,
        None,
        Some(now),
    )
}

/// Identity- and generation-guarded variant of
/// [`release_call_request_reservation`] acquiring `.reset.lock` ->
/// `.call-requests.lock` in consistent order, sampling effective time AFTER
/// lock acquisition (`now: None`), and reading/writing strictly through pinned
/// `calls`/`requests` directory FDs so rejecting or expiring a stale voice
/// ticket can NEVER mutate a replacement chamber, cross a generation boundary,
/// or revive an already-expired ringing request after lock contention
/// (Round 69 P2-13, Round 70 P2-17, Round 70 P2-18).
pub fn release_call_request_reservation_checked_with_pin(
    chamber_dir: &Path,
    dir_pin: Option<&crate::lifecycle::ChamberDirPin>,
    id: &str,
    reservation_id: &str,
    expected_generation: Option<&str>,
    now_override: Option<NaiveDateTime>,
) -> Result<ReleaseOutcome> {
    release_call_request_reservation_checked_with_pin_inner(
        chamber_dir,
        dir_pin,
        id,
        reservation_id,
        expected_generation,
        now_override,
    )
}

fn release_call_request_reservation_checked_with_pin_inner(
    chamber_dir: &Path,
    dir_pin: Option<&crate::lifecycle::ChamberDirPin>,
    id: &str,
    reservation_id: &str,
    expected_generation: Option<&str>,
    now_override: Option<NaiveDateTime>,
) -> Result<ReleaseOutcome> {
    if !is_valid_request_id(id) {
        return Ok(ReleaseOutcome::NotMatching);
    }
    let effective_dir = dir_pin.map(|p| p.canonical_path()).unwrap_or(chamber_dir);
    let Some(_reset_lock) = crate::lifecycle::chamber_reset_lock_in_existing_dir(effective_dir)?
    else {
        return Ok(ReleaseOutcome::NotMatching);
    };
    let owned_pin;
    let active_pin = match dir_pin {
        Some(pin) => {
            if pin
                .verify("before releasing voice call reservation")
                .is_err()
            {
                return Ok(ReleaseOutcome::NotMatching);
            }
            pin
        }
        None => {
            owned_pin = match crate::lifecycle::ChamberDirPin::capture(effective_dir) {
                Ok(p) => p,
                Err(_) => return Ok(ReleaseOutcome::NotMatching),
            };
            &owned_pin
        }
    };
    if let Some(exp_gen) = expected_generation {
        if crate::lifecycle::chamber_generation_checked(active_pin.canonical_path())? != exp_gen {
            return Ok(ReleaseOutcome::NotMatching);
        }
    }
    let _lock = match lock_call_requests_after_reset(active_pin.canonical_path(), &_reset_lock) {
        Ok(lock) => lock,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ReleaseOutcome::NotMatching);
        }
        Err(err) => return Err(err).context("lock call requests directory"),
    };
    if active_pin
        .verify("under call-request lock before releasing reservation")
        .is_err()
    {
        return Ok(ReleaseOutcome::NotMatching);
    }
    if let Some(exp_gen) = expected_generation {
        if crate::lifecycle::chamber_generation_checked(active_pin.canonical_path())? != exp_gen {
            return Ok(ReleaseOutcome::NotMatching);
        }
    }
    if crate::lifecycle::has_pending_reset_marker_in_pin(active_pin)? {
        return Ok(ReleaseOutcome::NotMatching);
    }
    let Some((calls_pin, req_pin)) = open_existing_requests_dir_pins(active_pin)? else {
        return Ok(ReleaseOutcome::NotMatching);
    };
    let Some(mut loaded) = load_request_snapshot_in_pinned_dir(
        active_pin,
        &calls_pin,
        &req_pin,
        id,
        expected_generation,
        "loading call request for pinned release",
    )?
    else {
        return Ok(ReleaseOutcome::NotMatching);
    };
    if loaded.req.status != CallRequestStatus::Claimed
        || loaded.req.reservation_id.as_deref() != Some(reservation_id)
    {
        return Ok(ReleaseOutcome::NotMatching);
    }
    // Sample effective wall-clock time AFTER acquiring BOTH locks unless a
    // deterministic synthetic timestamp was supplied by tests (Round 70 P2-18).
    let effective_now = now_override.unwrap_or_else(|| chrono::Local::now().naive_local());
    let mut next = loaded.req.clone();
    let prev = next
        .prior_status
        .take()
        .unwrap_or(CallRequestStatus::Ringing);
    next.reservation_id = None;
    next.reservation_expires_at = None;
    next.claim_leased = false;
    if prev == CallRequestStatus::Ringing {
        if next.is_expired_at(effective_now) {
            next.status = CallRequestStatus::Missed;
            next.ended_at = Some(next.expires_at.clone());
            if !next.unanswered_notified {
                next.unanswered_reason = Some(UnansweredReason::Missed);
            }
            if !loaded.commit_cas(
                active_pin,
                &calls_pin,
                &req_pin,
                next,
                expected_generation,
                "saving missed call on reservation release",
            )? {
                return Ok(ReleaseOutcome::NotMatching);
            }
            cleanup_claim_lease_in_pin(active_pin, reservation_id);
            let _ = try_deliver_pending_unanswered_pinned_unlocked(
                active_pin,
                &calls_pin,
                &req_pin,
                &mut loaded,
                expected_generation,
                effective_now,
            );
            return Ok(ReleaseOutcome::ExpiredToMissed(loaded.req));
        }
        next.status = CallRequestStatus::Ringing;
        next.claimed_at = None;
        next.ended_at = None;
        if !loaded.commit_cas(
            active_pin,
            &calls_pin,
            &req_pin,
            next,
            expected_generation,
            "restoring ringing call on reservation release",
        )? {
            return Ok(ReleaseOutcome::NotMatching);
        }
        cleanup_claim_lease_in_pin(active_pin, reservation_id);
        return Ok(ReleaseOutcome::RestoredRinging(loaded.req));
    }
    next.status = prev;
    if !loaded.commit_cas(
        active_pin,
        &calls_pin,
        &req_pin,
        next,
        expected_generation,
        "restoring prior status on reservation release",
    )? {
        return Ok(ReleaseOutcome::NotMatching);
    }
    cleanup_claim_lease_in_pin(active_pin, reservation_id);
    Ok(ReleaseOutcome::RestoredOther(loaded.req))
}

/// Recover any orphaned `Claimed` requests left behind by a previous hub
/// restart or crash. Safe to invoke once at hub startup before any live voice
/// sessions exist in this hub process. Propagates persistence errors rather
/// than silently discarding them (Round 78 P2-8).
pub fn recover_orphaned_claims(chamber_dir: &Path, now: NaiveDateTime) -> Result<Vec<CallRequest>> {
    recover_orphaned_claims_with_options(chamber_dir, None, None, None, true, now)
}

/// Recover ONLY `claim_leased` `Claimed` records whose kernel `flock` lease is
/// confirmed dead (safe to invoke at any time, including multi-hub setups,
/// newly unarchived chambers, and post-boot refreshes without touching live
/// same-second or cross-hub claims) (Round 79 P2-1..3).
#[cfg(test)]
pub(crate) fn recover_dead_leased_claims(
    chamber_dir: &Path,
    expected_pin: Option<&ChamberDirPin>,
    expected_generation: Option<&str>,
    now: NaiveDateTime,
) -> Result<Vec<CallRequest>> {
    recover_orphaned_claims_with_options(
        chamber_dir,
        expected_pin,
        expected_generation,
        None,
        false,
        now,
    )
}

/// Like [`recover_orphaned_claims`], optionally constraining recovery to a
/// specific pinned chamber directory, generation, and (for legacy unleased
/// records) `claimed_at <= cutoff`, while ALWAYS respecting live
/// [`CallClaimLease`] locks for `claim_leased` claims (Round 78 P2-8,
/// Round 79 P2-1..3).
#[cfg(test)]
pub(crate) fn recover_orphaned_claims_with_cutoff(
    chamber_dir: &Path,
    expected_pin: Option<&ChamberDirPin>,
    expected_generation: Option<&str>,
    claimed_at_cutoff: Option<NaiveDateTime>,
    now: NaiveDateTime,
) -> Result<Vec<CallRequest>> {
    recover_orphaned_claims_with_options(
        chamber_dir,
        expected_pin,
        expected_generation,
        claimed_at_cutoff,
        true,
        now,
    )
}

#[derive(Debug, Default)]
pub(crate) struct OrphanRecoveryOutcome {
    pub recovered: Vec<CallRequest>,
    /// True if any interrupted CAS isolation or displacement marker was
    /// reconciled during recovery (even when zero claims transitioned) so
    /// callers refresh cached runtime fields promptly (Round 83 P3-1).
    pub reconciled_runtime: bool,
    /// True ONLY when the recovery pass actually completed against an eligible
    /// chamber (false when skipped due to pin/gen mismatch or `still_eligible`
    /// returning `Ok(false)`) so callers never cache a skipped pass in
    /// `recovered_chambers` (Round 84 P2-15).
    pub completed: bool,
}

impl OrphanRecoveryOutcome {
    pub(crate) fn changed(&self) -> bool {
        !self.recovered.is_empty() || self.reconciled_runtime
    }
}

pub(crate) fn recover_orphaned_claims_with_options(
    chamber_dir: &Path,
    expected_pin: Option<&ChamberDirPin>,
    expected_generation: Option<&str>,
    claimed_at_cutoff: Option<NaiveDateTime>,
    allow_unleased_recovery: bool,
    now: NaiveDateTime,
) -> Result<Vec<CallRequest>> {
    recover_orphaned_claims_checked(
        chamber_dir,
        expected_pin,
        expected_generation,
        claimed_at_cutoff,
        allow_unleased_recovery,
        now,
        None,
    )
    .map(|o| o.recovered)
}

/// Lock-held, eligibility-verified orphan claim recovery that serializes
/// eligibility-dependent mutation with concurrent archive/removal using
/// non-blocking `.lifecycle.lock` -> `.reset.lock` -> `.call-requests.lock`
/// (preserving the global lock hierarchy), revalidates fallible
/// `still_eligible() -> Result<bool>` under all locks BEFORE journal
/// reconciliation or mutation, propagates transient registry/contention errors
/// for retry backoff, and marks `completed` ONLY when a full recovery pass
/// succeeds (Round 83 P2-13, P3-1, Round 84 P2-14, P2-15).
pub(crate) fn recover_orphaned_claims_checked(
    chamber_dir: &Path,
    expected_pin: Option<&ChamberDirPin>,
    expected_generation: Option<&str>,
    claimed_at_cutoff: Option<NaiveDateTime>,
    allow_unleased_recovery: bool,
    now: NaiveDateTime,
    still_eligible: Option<&dyn Fn() -> Result<bool>>,
) -> Result<OrphanRecoveryOutcome> {
    if let Some(pin) = expected_pin {
        if !pin.verify_checked("before recovering orphaned call claims")? {
            return Ok(OrphanRecoveryOutcome::default());
        }
    }
    if !path_is_dir_checked(&requests_dir(chamber_dir))? {
        if let Some(check) = still_eligible {
            if !check()? {
                return Ok(OrphanRecoveryOutcome::default());
            }
        }
        return Ok(OrphanRecoveryOutcome {
            completed: true,
            ..OrphanRecoveryOutcome::default()
        });
    }
    // When live eligibility gating is active, acquire non-blocking
    // `.lifecycle.lock` FIRST (strictly following `.lifecycle.lock` ->
    // `.reset.lock` -> `.call-requests.lock` -> `.registry.lock`) so archive
    // or removal cannot interleave between registry eligibility verification
    // and call-request mutation (Round 84 P2-14).
    let _lifecycle_lock = if still_eligible.is_some() {
        let target_dir = expected_pin
            .map(ChamberDirPin::canonical_path)
            .unwrap_or(chamber_dir);
        let lock_path = target_dir.join(".cryo").join(".lifecycle.lock");
        match crate::persistence::FileLock::try_lock_exclusive_in_existing_dir(
            target_dir, &lock_path,
        ) {
            Ok(Some(lock)) => Some(lock),
            Ok(None) => {
                anyhow::bail!(
                    "chamber lifecycle lock is busy in {}; deferring orphan claim recovery",
                    target_dir.display()
                );
            }
            Err(e) if crate::lifecycle::is_confirmed_dir_absence_or_type_mismatch(&e) => {
                return Ok(OrphanRecoveryOutcome::default());
            }
            Err(e) => {
                return Err(e).context("acquire non-blocking lifecycle lock for orphan recovery");
            }
        }
    } else {
        None
    };
    let Some(locks) =
        lock_current_call_runtime_with_pin(chamber_dir, expected_pin, expected_generation)?
    else {
        return Ok(OrphanRecoveryOutcome::default());
    };
    if let Some(check) = still_eligible {
        if !check()? {
            return Ok(OrphanRecoveryOutcome::default());
        }
    }
    let expected_gen = Some(locks.generation.as_str());
    let Some((calls_pin, req_pin)) = open_existing_requests_dir_pins(&locks.pin)? else {
        return Ok(OrphanRecoveryOutcome {
            completed: true,
            ..OrphanRecoveryOutcome::default()
        });
    };
    let (mut all, reconciled_runtime) = load_all_snapshots_in_pinned_dir_with_status(
        &locks.pin,
        &calls_pin,
        &req_pin,
        expected_gen,
        "loading call requests for orphan recovery",
    )?;
    let mut recovered = Vec::new();
    let mut first_err: Option<anyhow::Error> = None;
    for item in &mut all {
        match claim_needs_orphan_recovery(
            &locks.pin,
            &item.req,
            claimed_at_cutoff,
            allow_unleased_recovery,
        ) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(err) => {
                if first_err.is_none() {
                    first_err = Some(err);
                }
                continue;
            }
        }
        let old_rid = item.req.reservation_id.clone();
        let mut next = item.req.clone();
        apply_claim_release_to_prior(&mut next, now);
        match item.commit_cas(
            &locks.pin,
            &calls_pin,
            &req_pin,
            next,
            expected_gen,
            "recovering orphaned call claim",
        ) {
            Ok(true) => {
                if let Some(ref rid) = old_rid {
                    cleanup_claim_lease_in_pin(&locks.pin, rid);
                }
                if item.req.status == CallRequestStatus::Missed {
                    let _ = try_deliver_pending_unanswered_pinned_unlocked(
                        &locks.pin,
                        &calls_pin,
                        &req_pin,
                        item,
                        expected_gen,
                        now,
                    );
                }
                recovered.push(item.req.clone());
            }
            Ok(false) => {
                // Reload after CAS conflict and verify the replacement no
                // longer needs orphan recovery; otherwise return a retryable
                // error so `recovered_chambers` NEVER caches an incomplete pass
                // (Round 85 P2-17).
                match load_request_snapshot_in_pinned_dir(
                    &locks.pin,
                    &calls_pin,
                    &req_pin,
                    &item.req.id,
                    expected_gen,
                    "rechecking orphan claim after CAS conflict",
                ) {
                    Ok(Some(reloaded)) => {
                        match claim_needs_orphan_recovery(
                            &locks.pin,
                            &reloaded.req,
                            claimed_at_cutoff,
                            allow_unleased_recovery,
                        ) {
                            Ok(true) => {
                                if first_err.is_none() {
                                    first_err = Some(anyhow::anyhow!(
                                        "orphaned call claim {} changed concurrently and still requires recovery",
                                        reloaded.req.id
                                    ));
                                }
                            }
                            Ok(false) => {}
                            Err(err) => {
                                if first_err.is_none() {
                                    first_err = Some(err);
                                }
                            }
                        }
                    }
                    Ok(None) => {}
                    Err(err) => {
                        if first_err.is_none() {
                            first_err = Some(err);
                        }
                    }
                }
            }
            Err(err) => {
                if first_err.is_none() {
                    first_err = Some(err);
                }
            }
        }
    }
    if let Some(err) = first_err {
        return Err(err);
    }
    Ok(OrphanRecoveryOutcome {
        recovered,
        reconciled_runtime,
        completed: true,
    })
}

fn claim_needs_orphan_recovery(
    pin: &ChamberDirPin,
    req: &CallRequest,
    claimed_at_cutoff: Option<NaiveDateTime>,
    allow_unleased_recovery: bool,
) -> Result<bool> {
    if req.status != CallRequestStatus::Claimed {
        return Ok(false);
    }
    if req.claim_leased {
        let live = match req.reservation_id.as_deref() {
            Some(rid) => claim_lease_is_live(pin, rid)?,
            None => false,
        };
        return Ok(!live);
    }
    if !allow_unleased_recovery {
        return Ok(false);
    }
    if let Some(cutoff) = claimed_at_cutoff {
        use chrono::Timelike;
        let cutoff_sec = cutoff.with_nanosecond(0).unwrap_or(cutoff);
        let claimed_ts = req
            .claimed_at
            .as_deref()
            .and_then(|s| NaiveDateTime::parse_from_str(s, CALL_TIMESTAMP_FMT).ok());
        // Compare whole-second `claimed_at` against a whole-second truncated
        // cutoff (`ts >= cutoff_sec`) so same-second post-boot records are
        // NEVER reclaimed (Round 79 P2-2, Round 80 P2-6).
        if claimed_ts.is_some_and(|ts| ts >= cutoff_sec) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Atomically claim a call request for a live voice session (committed
/// immediately without a separate ticket-upgrade window). Only clears the
/// in-memory reservation expiry and returns `Claimed` after confirmed
/// commitment (Round 78 P3-4).
pub fn claim_call_request(
    chamber_dir: &Path,
    id: &str,
    now: NaiveDateTime,
    allow_callback: bool,
) -> Result<ClaimOutcome> {
    match reserve_call_request(chamber_dir, id, now, 60, allow_callback)? {
        ClaimOutcome::Claimed(mut req) => {
            if let Some(res_id) = req.reservation_id.clone() {
                if !commit_call_request_claim_at(chamber_dir, &req.id, &res_id, now)? {
                    return Ok(ClaimOutcome::AlreadyClaimed);
                }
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
    decline_call_request_with_notify_inner(chamber_dir, None, id, None, Some(now))
}

/// Like [`decline_call_request_with_notify`], sampling wall-clock time AFTER
/// lock acquisition so blocking lock waits do not skew expiry checks
/// (Round 77 P2-5).
pub fn decline_call_request_with_notify_now(
    chamber_dir: &Path,
    id: &str,
) -> Result<(DeclineOutcome, Option<(PathBuf, crate::message::Message)>)> {
    decline_call_request_with_notify_inner(chamber_dir, None, id, None, None)
}

/// Pin- and generation-anchored variant of
/// [`decline_call_request_with_notify_now`] revalidating the captured chamber
/// identity under `.reset.lock` + `.call-requests.lock` (Round 81 P2-1).
pub fn decline_call_request_with_notify_checked_with_pin(
    chamber_dir: &Path,
    dir_pin: &ChamberDirPin,
    id: &str,
    expected_generation: &str,
) -> Result<(DeclineOutcome, Option<(PathBuf, crate::message::Message)>)> {
    decline_call_request_with_notify_inner(
        chamber_dir,
        Some(dir_pin),
        id,
        Some(expected_generation),
        None,
    )
}

fn decline_call_request_with_notify_inner(
    chamber_dir: &Path,
    dir_pin: Option<&ChamberDirPin>,
    id: &str,
    expected_generation: Option<&str>,
    now_override: Option<NaiveDateTime>,
) -> Result<(DeclineOutcome, Option<(PathBuf, crate::message::Message)>)> {
    if !is_valid_request_id(id) {
        return Ok((DeclineOutcome::NotFound, None));
    }
    if dir_pin.is_none() && !path_is_dir_checked(&requests_dir(chamber_dir))? {
        return Ok((DeclineOutcome::NotFound, None));
    }
    let Some(locks) =
        lock_current_call_runtime_with_pin(chamber_dir, dir_pin, expected_generation)?
    else {
        return Ok((
            if dir_pin.is_some() {
                DeclineOutcome::NotRinging
            } else {
                DeclineOutcome::NotFound
            },
            None,
        ));
    };
    let expected_gen = Some(locks.generation.as_str());
    let Some((calls_pin, req_pin)) = open_existing_requests_dir_pins(&locks.pin)? else {
        return Ok((DeclineOutcome::NotFound, None));
    };
    let Some(mut loaded) = load_request_snapshot_in_pinned_dir(
        &locks.pin,
        &calls_pin,
        &req_pin,
        id,
        expected_gen,
        "loading call request for decline",
    )?
    else {
        return Ok((DeclineOutcome::NotFound, None));
    };
    let now = now_override.unwrap_or_else(|| chrono::Local::now().naive_local());

    let mut expired_check = loaded.req.clone();
    let res_expired = apply_reservation_expiry(&mut expired_check, now);
    let ring_expired = apply_ring_expiry(&mut expired_check, now);
    if res_expired || ring_expired {
        if !loaded.commit_cas(
            &locks.pin,
            &calls_pin,
            &req_pin,
            expired_check,
            expected_gen,
            "persisting expired call state before decline",
        )? {
            bail!("Call request changed before decline.");
        }
        if loaded.req.status == CallRequestStatus::Missed {
            let _ = try_deliver_pending_unanswered_pinned_unlocked(
                &locks.pin,
                &calls_pin,
                &req_pin,
                &mut loaded,
                expected_gen,
                now,
            );
        }
    }
    if loaded.req.status != CallRequestStatus::Ringing {
        return Ok((DeclineOutcome::NotRinging, None));
    }
    let mut declined = loaded.req.clone();
    declined.status = CallRequestStatus::Declined;
    declined.ended_at = Some(now.format(CALL_TIMESTAMP_FMT).to_string());
    if !declined.unanswered_notified {
        declined.unanswered_reason = Some(UnansweredReason::Declined);
    }
    if !loaded.commit_cas(
        &locks.pin,
        &calls_pin,
        &req_pin,
        declined,
        expected_gen,
        "declining call request",
    )? {
        bail!("Call request changed before decline.");
    }
    let written = try_deliver_pending_unanswered_pinned_unlocked(
        &locks.pin,
        &calls_pin,
        &req_pin,
        &mut loaded,
        expected_gen,
        now,
    );
    Ok((DeclineOutcome::Declined(Box::new(loaded.req)), written))
}

/// Dismiss a missed or declined call notification (and any older unhandled
/// missed/declined notifications in the same chamber so one dismiss clears the
/// room's missed-call alert). Returns `Ok(true)` if `id` existed.
pub fn dismiss_call_request(chamber_dir: &Path, id: &str, now: NaiveDateTime) -> Result<bool> {
    dismiss_call_request_inner(chamber_dir, None, id, None, Some(now))
}

/// Like [`dismiss_call_request`], sampling wall-clock time AFTER lock
/// acquisition (Round 77 P2-5).
pub fn dismiss_call_request_now(chamber_dir: &Path, id: &str) -> Result<bool> {
    dismiss_call_request_inner(chamber_dir, None, id, None, None)
}

/// Pin- and generation-anchored variant of [`dismiss_call_request_now`]
/// revalidating the captured chamber identity under `.reset.lock` +
/// `.call-requests.lock` (Round 81 P2-1).
pub fn dismiss_call_request_checked_with_pin(
    chamber_dir: &Path,
    dir_pin: &ChamberDirPin,
    id: &str,
    expected_generation: &str,
) -> Result<bool> {
    dismiss_call_request_inner(
        chamber_dir,
        Some(dir_pin),
        id,
        Some(expected_generation),
        None,
    )
}

fn dismiss_call_request_inner(
    chamber_dir: &Path,
    dir_pin: Option<&ChamberDirPin>,
    id: &str,
    expected_generation: Option<&str>,
    now_override: Option<NaiveDateTime>,
) -> Result<bool> {
    if !is_valid_request_id(id) {
        return Ok(false);
    }
    if dir_pin.is_none() && !path_is_dir_checked(&requests_dir(chamber_dir))? {
        return Ok(false);
    }
    let Some(locks) =
        lock_current_call_runtime_with_pin(chamber_dir, dir_pin, expected_generation)?
    else {
        return Ok(false);
    };
    let expected_gen = Some(locks.generation.as_str());
    let Some((calls_pin, req_pin)) = open_existing_requests_dir_pins(&locks.pin)? else {
        return Ok(false);
    };
    let Some(mut target) = load_request_snapshot_in_pinned_dir(
        &locks.pin,
        &calls_pin,
        &req_pin,
        id,
        expected_gen,
        "loading call request for dismissal",
    )?
    else {
        return Ok(false);
    };
    let now = now_override.unwrap_or_else(|| chrono::Local::now().naive_local());
    let mut updated_target = target.req.clone();
    let target_res_expired = apply_reservation_expiry(&mut updated_target, now);
    let target_ring_expired = apply_ring_expiry(&mut updated_target, now);
    let target_expired = target_res_expired || target_ring_expired;
    let target_ts = updated_target
        .ended_at
        .as_deref()
        .and_then(|s| NaiveDateTime::parse_from_str(s, CALL_TIMESTAMP_FMT).ok())
        .or_else(|| updated_target.expires_datetime())
        .or_else(|| updated_target.created_datetime())
        .unwrap_or(now);

    if !updated_target.dismissed || target_expired {
        updated_target.dismissed = true;
        if !target.commit_cas(
            &locks.pin,
            &calls_pin,
            &req_pin,
            updated_target,
            expected_gen,
            "dismissing call request",
        )? {
            bail!("Call request changed before dismissal.");
        }
        if !target.req.unanswered_notified && target.req.unanswered_reason.is_some() {
            let _ = try_deliver_pending_unanswered_pinned_unlocked(
                &locks.pin,
                &calls_pin,
                &req_pin,
                &mut target,
                expected_gen,
                now,
            );
        }
    }

    // Also dismiss any older unhandled missed/declined notifications so the
    // owner does not have to dismiss stale historical rings one by one.
    let others = load_all_snapshots_in_pinned_dir(
        &locks.pin,
        &calls_pin,
        &req_pin,
        expected_gen,
        "loading older call requests for dismissal",
    )?;
    for mut other in others {
        if other.req.id == target.req.id || other.req.dismissed {
            continue;
        }
        let mut next_other = other.req.clone();
        let _ = apply_reservation_expiry(&mut next_other, now);
        let _ = apply_ring_expiry(&mut next_other, now);
        if !matches!(
            next_other.status,
            CallRequestStatus::Missed | CallRequestStatus::Declined
        ) {
            continue;
        }
        let other_ts = next_other
            .ended_at
            .as_deref()
            .and_then(|s| NaiveDateTime::parse_from_str(s, CALL_TIMESTAMP_FMT).ok())
            .or_else(|| next_other.expires_datetime())
            .or_else(|| next_other.created_datetime());
        if other_ts.is_none_or(|ts| ts <= target_ts) {
            next_other.dismissed = true;
            if other
                .commit_cas(
                    &locks.pin,
                    &calls_pin,
                    &req_pin,
                    next_other,
                    expected_gen,
                    "dismissing older call request",
                )
                .is_ok_and(|saved| saved)
                && !other.req.unanswered_notified
                && other.req.unanswered_reason.is_some()
            {
                let _ = try_deliver_pending_unanswered_pinned_unlocked(
                    &locks.pin,
                    &calls_pin,
                    &req_pin,
                    &mut other,
                    expected_gen,
                    now,
                );
            }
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
    finish_call_request_checked_with_pin(
        chamber_dir,
        None,
        id,
        reservation_id,
        final_status,
        expected_generation,
        now,
    )
}

/// Outcome of finalizing an outbound call request under pin/generation checks
/// so callers can distinguish a skipped stale/deleted/mismatched request from
/// a real state transition that did not need an inbox fallback message
/// (Round 66 P3-4).
#[derive(Debug)]
pub enum FinishCallRequestOutcome {
    /// Finalization was skipped because the chamber disappeared, was replaced,
    /// was reset, or the call request was no longer in a matching `Claimed` state.
    Skipped,
    /// The call request transitioned on disk to `final_status`, optionally
    /// writing an unanswered-call inbox fallback message.
    Finalized(Option<(PathBuf, crate::message::Message)>),
}

/// Like [`finish_call_request_checked`], additionally pinning directory
/// identity via `dir_pin` and acquiring `.cryo/.reset.lock` / `.call-requests.lock`
/// without ever recreating a deleted chamber directory, and returning
/// [`FinishCallRequestOutcome`] so callers never broadcast completion events
/// for skipped stale finalizations (Round 65 P2-4, Round 66 P3-4).
pub fn finish_call_request_checked_with_pin_outcome(
    chamber_dir: &Path,
    dir_pin: Option<&crate::lifecycle::ChamberDirPin>,
    id: &str,
    reservation_id: Option<&str>,
    final_status: CallRequestStatus,
    expected_generation: Option<&str>,
    now: NaiveDateTime,
) -> Result<FinishCallRequestOutcome> {
    finish_call_request_with_progress(
        chamber_dir,
        dir_pin,
        id,
        reservation_id,
        final_status,
        expected_generation,
        now,
        &mut FinalizationProgress::default(),
    )
}

struct PublishedTerminalReceipt {
    file_id: Option<(u64, u64)>,
    bytes: Vec<u8>,
    request: CallRequest,
    require_exact_match: bool,
}

#[derive(Clone)]
struct PendingTerminalDisplacement {
    displaced_recovery_path: PathBuf,
    published_id: Option<(u64, u64)>,
    published_bytes: Vec<u8>,
    terminal: CallRequest,
}

/// Retains proof of this finalizer's publication across immediate and deferred
/// retries. The original reservation was verified under both locks before
/// this artifact was written, then deliberately cleared in the terminal JSON.
#[derive(Default)]
pub(crate) struct FinalizationProgress {
    published: Option<PublishedTerminalReceipt>,
    /// Preserved displaced-transition file from a failed atomic-exchange undo
    /// (`CallClaimUnreconciledError`) so emergency cleanup restores a
    /// concurrent `Completed`/`Declined` transition instead of clobbering it
    /// with a false `Missed` outcome (Round 79 P2-7).
    pub(crate) displaced_recovery_path: Option<PathBuf>,
    /// Exact publication identity and bytes of our stranded committed claim
    /// retained across retries until settled or terminal publication succeeds
    /// (Round 85 P2-5).
    pub(crate) emergency_claim_receipt: Option<EmergencyClaimReceipt>,
    /// Preserved displaced-transition state from a failed atomic-exchange undo
    /// during terminal publication itself so retries NEVER mistake a stranded
    /// staged terminal record for success while a competing transition sits in
    /// the recovery file (Round 80 P2-8).
    pending_terminal_displacement: Option<PendingTerminalDisplacement>,
}

impl FinalizationProgress {
    #[cfg(test)]
    pub(crate) fn with_displaced_recovery(displaced_recovery_path: Option<PathBuf>) -> Self {
        Self {
            published: None,
            displaced_recovery_path,
            emergency_claim_receipt: None,
            pending_terminal_displacement: None,
        }
    }

    pub(crate) fn with_emergency_receipt(
        displaced_recovery_path: Option<PathBuf>,
        emergency_claim_receipt: Option<EmergencyClaimReceipt>,
    ) -> Self {
        let disp = displaced_recovery_path.or_else(|| {
            emergency_claim_receipt
                .as_ref()
                .and_then(|r| r.displaced_recovery_path.clone())
        });
        Self {
            published: None,
            displaced_recovery_path: disp,
            emergency_claim_receipt,
            pending_terminal_displacement: None,
        }
    }
}

/// Remove any stale staging file left behind by a previously retired
/// displacement transaction without touching `.cryo-displaced-<id>.json` (which
/// may now belong to a newer transaction, Round 84 P2-2).
fn cleanup_stale_displacement_tmp_only(
    req_pin: &ChamberDirPin,
    displaced_path: &Path,
) -> Result<()> {
    if let Some(tmp_name) = displaced_path.file_name().and_then(|n| n.to_str()) {
        if req_pin.remove_child_file_if_exists(tmp_name)? {
            req_pin.sync_dir()?;
        }
    }
    Ok(())
}

/// Evaluate whether the settled canonical `loaded` record confirms a prior
/// pending terminal publication after journal reconciliation.
fn resolve_settled_pending_terminal(
    loaded: &LoadedRequest,
    pending: &PendingTerminalDisplacement,
    restored_our_competing_edit: bool,
    progress: &mut FinalizationProgress,
) -> bool {
    progress.pending_terminal_displacement = None;
    if restored_our_competing_edit {
        progress.published = None;
        return false;
    }
    let exact_match =
        loaded.file_id == pending.published_id && loaded.raw_bytes == pending.published_bytes;
    let matched =
        exact_match || matches_monotonic_terminal_publication(&loaded.req, &pending.terminal);
    if matched {
        progress.published = Some(PublishedTerminalReceipt {
            file_id: loaded.file_id,
            bytes: loaded.raw_bytes.clone(),
            request: pending.terminal.clone(),
            require_exact_match: false,
        });
        true
    } else {
        progress.published = None;
        false
    }
}

/// True iff `observed` matches `intended` on every immutable terminal field
/// while permitting only monotonic `false -> true` transitions on
/// `unanswered_notified` and `dismissed` (Round 77 P3-1).
fn matches_monotonic_terminal_publication(observed: &CallRequest, intended: &CallRequest) -> bool {
    if (!observed.unanswered_notified && intended.unanswered_notified)
        || (!observed.dismissed && intended.dismissed)
    {
        return false;
    }
    let mut normalized = observed.clone();
    normalized.unanswered_notified = intended.unanswered_notified;
    normalized.dismissed = intended.dismissed;
    normalized == *intended
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn finish_call_request_with_progress(
    chamber_dir: &Path,
    dir_pin: Option<&crate::lifecycle::ChamberDirPin>,
    id: &str,
    reservation_id: Option<&str>,
    final_status: CallRequestStatus,
    expected_generation: Option<&str>,
    now: NaiveDateTime,
    progress: &mut FinalizationProgress,
) -> Result<FinishCallRequestOutcome> {
    if !is_valid_request_id(id) {
        return Ok(FinishCallRequestOutcome::Skipped);
    }
    // Distinguish confirmed chamber deletion/replacement (`Skipped`) from
    // transient filesystem errors (`Err`) everywhere in finalization so a
    // single EIO during teardown never silently strands a committed,
    // non-expiring `Claimed` request (Round 75 P2-6).
    if let Some(pin) = dir_pin {
        if !pin.verify_checked("before finalizing outbound call request")? {
            return Ok(FinishCallRequestOutcome::Skipped);
        }
    }
    let effective_dir = dir_pin.map(|p| p.canonical_path()).unwrap_or(chamber_dir);
    if !path_is_dir_checked(effective_dir)? {
        return Ok(FinishCallRequestOutcome::Skipped);
    }
    let active_pin_owned;
    let active_pin = match dir_pin {
        Some(pin) => pin,
        None => {
            active_pin_owned = match crate::lifecycle::ChamberDirPin::capture(effective_dir) {
                Ok(p) => p,
                Err(e) => {
                    if !path_is_dir_checked(effective_dir)? {
                        return Ok(FinishCallRequestOutcome::Skipped);
                    }
                    return Err(e).context("pin chamber directory before finalizing call request");
                }
            };
            &active_pin_owned
        }
    };
    let Some(_reset_lock) = crate::lifecycle::chamber_reset_lock_in_existing_dir(effective_dir)?
    else {
        return Ok(FinishCallRequestOutcome::Skipped);
    };
    if !active_pin.verify_checked("under reset lock finalizing outbound call request")? {
        return Ok(FinishCallRequestOutcome::Skipped);
    }
    // Verify `cryo.toml` strictly under `.reset.lock` + `.config.lock` so a
    // concurrent `ENOSYS` CAS settings update can never look like a deleted
    // chamber and prematurely return `Ok(Skipped)` (Round 82 P2-3).
    if dir_pin.is_some()
        && !crate::lifecycle::verify_chamber_config_present_under_reset_lock(
            active_pin,
            &_reset_lock,
        )?
    {
        return Ok(FinishCallRequestOutcome::Skipped);
    }
    let _lock = match lock_call_requests_after_reset(active_pin.canonical_path(), &_reset_lock) {
        Ok(lock) => lock,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(FinishCallRequestOutcome::Skipped);
        }
        Err(e) => return Err(e).context("lock call requests directory"),
    };
    if !active_pin.verify_checked("under call-requests lock finalizing outbound call request")? {
        return Ok(FinishCallRequestOutcome::Skipped);
    }
    if crate::lifecycle::has_pending_reset_marker_in_pin(active_pin)? {
        return Ok(FinishCallRequestOutcome::Skipped);
    }
    let generation = crate::lifecycle::chamber_generation_checked(active_pin.canonical_path())?;
    if expected_generation.is_some_and(|expected| expected != generation) {
        return Ok(FinishCallRequestOutcome::Skipped);
    }
    let expected_generation = Some(generation.as_str());
    let Some((calls_pin, req_pin)) = open_existing_requests_dir_pins(active_pin)? else {
        return Ok(FinishCallRequestOutcome::Skipped);
    };
    let filename = format!("{id}.json");
    let _ = req_pin.recover_interrupted_cas_in_pin(&filename)?;
    // Always reconcile any persisted `.cryo-displaced-<id>.json` journal FIRST
    // through the single journal-verified reconciler so:
    // 1. Emergency claim recovery restores EVERY genuine competing transition
    //    (including `Ringing` and same-reservation edits, Round 84 P2-1).
    // 2. A stale finalizer NEVER retires a newer transaction's marker; any
    //    newer transaction's journal is reconciled independently before
    //    evaluating this finalizer's receipt (Round 84 P2-2).
    let reconciled_displacement = reconcile_persisted_displacement_for_id(
        active_pin,
        &calls_pin,
        &req_pin,
        id,
        expected_generation,
    )?;
    let emergency_disp_path = progress.displaced_recovery_path.clone().or_else(|| {
        progress
            .emergency_claim_receipt
            .as_ref()
            .and_then(|r| r.displaced_recovery_path.clone())
    });
    if let Some(ref disp_path) = emergency_disp_path {
        let our_tmp = disp_path.file_name().and_then(|n| n.to_str());
        let restored_our_competing = matches!(
            &reconciled_displacement,
            PersistedDisplacementOutcome::Reconciled {
                tmp_name,
                restored_competing_edit: true,
            } if Some(tmp_name.as_str()) == our_tmp
        );
        cleanup_stale_displacement_tmp_only(&req_pin, disp_path)?;
        if restored_our_competing {
            progress.displaced_recovery_path = None;
            progress.emergency_claim_receipt = None;
            return Ok(FinishCallRequestOutcome::Skipped);
        }
    }
    #[cfg(test)]
    if TEST_FORCE_NEXT_PINNED_LOAD_EIO.with(|c| c.replace(false)) {
        #[cfg(unix)]
        return Err(std::io::Error::from_raw_os_error(libc::EIO))
            .context("injected canonical call request read EIO");
        #[cfg(not(unix))]
        return Err(std::io::Error::other(
            "injected canonical call request read EIO",
        ))
        .context("injected canonical call request read EIO");
    }
    let Some((bytes, file_id, _)) =
        req_pin.read_child_file_with_id_and_mode_bounded(&filename, MAX_CALL_REQUEST_BYTES)?
    else {
        progress.pending_terminal_displacement = None;
        progress.displaced_recovery_path = None;
        progress.emergency_claim_receipt = None;
        return Ok(FinishCallRequestOutcome::Skipped);
    };
    let req: CallRequest =
        serde_json::from_slice(&bytes).context("parse call request for finalization")?;
    if req.id != id {
        bail!("Call request ID does not match its filename.");
    }
    let mut loaded = LoadedRequest {
        req,
        file_id,
        raw_bytes: bytes,
    };
    if let Some(pending) = progress.pending_terminal_displacement.clone() {
        let our_tmp = pending
            .displaced_recovery_path
            .file_name()
            .and_then(|n| n.to_str());
        let restored_our_competing = matches!(
            &reconciled_displacement,
            PersistedDisplacementOutcome::Reconciled {
                tmp_name,
                restored_competing_edit: true,
            } if Some(tmp_name.as_str()) == our_tmp
        );
        cleanup_stale_displacement_tmp_only(&req_pin, &pending.displaced_recovery_path)?;
        if !resolve_settled_pending_terminal(&loaded, &pending, restored_our_competing, progress) {
            return Ok(FinishCallRequestOutcome::Skipped);
        }
    } else if let Some(receipt) = &progress.published {
        let exact_match = loaded.file_id == receipt.file_id && loaded.raw_bytes == receipt.bytes;
        let matched = if receipt.require_exact_match {
            exact_match
        } else {
            exact_match || matches_monotonic_terminal_publication(&loaded.req, &receipt.request)
        };
        if !matched {
            return Ok(FinishCallRequestOutcome::Skipped);
        }
    } else {
        // Retain exact emergency claim receipt across retries until terminal
        // publication succeeds or mismatch is confirmed (Round 85 P2-5):
        // - If an exact `emergency_claim_receipt` is held, ONLY finalize if the
        //   live file STILL matches our exact stranded committed publication
        //   `(published_id, published_bytes)`.
        // - Otherwise, if only `displaced_recovery_path` was supplied, still
        //   reject reserved (`reservation_expires_at.is_some()`) records.
        if let Some(ref em) = progress.emergency_claim_receipt {
            if loaded.file_id != em.published_id || loaded.raw_bytes != em.published_bytes {
                progress.displaced_recovery_path = None;
                progress.emergency_claim_receipt = None;
                return Ok(FinishCallRequestOutcome::Skipped);
            }
        } else if progress.displaced_recovery_path.is_some()
            && loaded.req.reservation_expires_at.is_some()
        {
            progress.displaced_recovery_path = None;
            return Ok(FinishCallRequestOutcome::Skipped);
        }
        if loaded.req.status != CallRequestStatus::Claimed
            || reservation_id
                .is_some_and(|expected| loaded.req.reservation_id.as_deref() != Some(expected))
        {
            progress.displaced_recovery_path = None;
            progress.emergency_claim_receipt = None;
            return Ok(FinishCallRequestOutcome::Skipped);
        }
        let mut terminal = loaded.req.clone();
        terminal.status = final_status;
        terminal.reservation_id = None;
        terminal.reservation_expires_at = None;
        terminal.prior_status = None;
        terminal.claim_leased = false;
        terminal.ended_at = Some(now.format(CALL_TIMESTAMP_FMT).to_string());
        if final_status == CallRequestStatus::Completed {
            // Clear any stale pending unanswered reason carried over from an
            // earlier missed/declined call before callback so a completed
            // callback can never emit an obsolete unanswered wake (Round 79 P2-8).
            terminal.unanswered_reason = None;
        } else if final_status == CallRequestStatus::Missed && !terminal.unanswered_notified {
            terminal.unanswered_reason = Some(UnansweredReason::HungUpEarly);
        }
        let prior_file_id = loaded.file_id;
        let prior_raw_bytes = loaded.raw_bytes.clone();
        match publish_request_cas_in_pinned_dir(
            active_pin,
            &calls_pin,
            &req_pin,
            Some((prior_file_id, prior_raw_bytes.as_slice())),
            &terminal,
            expected_generation,
            "saving finalized outbound call request",
        ) {
            Ok(Some((published_id, published_bytes))) => {
                progress.displaced_recovery_path = None;
                progress.emergency_claim_receipt = None;
                loaded = LoadedRequest {
                    req: terminal.clone(),
                    file_id: published_id,
                    raw_bytes: published_bytes.clone(),
                };
                progress.published = Some(PublishedTerminalReceipt {
                    file_id: published_id,
                    bytes: published_bytes,
                    request: terminal,
                    require_exact_match: false,
                });
            }
            Ok(None) => {
                progress.displaced_recovery_path = None;
                progress.emergency_claim_receipt = None;
                return Ok(FinishCallRequestOutcome::Skipped);
            }
            Err(err) => {
                if let Some(error) = err
                    .chain()
                    .find_map(|c| c.downcast_ref::<crate::lifecycle::CasExchangeUndoError>())
                {
                    progress.displaced_recovery_path = None;
                    progress.emergency_claim_receipt = None;
                    let published_bytes = serde_json::to_vec_pretty(&terminal)?;
                    let pending = PendingTerminalDisplacement {
                        displaced_recovery_path: error.displaced_recovery_path.clone(),
                        published_id: error.published_id,
                        published_bytes,
                        terminal: terminal.clone(),
                    };
                    // Write-ahead displacement journal was already persisted
                    // and synced BEFORE `renameat_dir_exchange` inside
                    // `publish_request_cas_in_pinned_dir` (Round 82 P2-9).
                    progress.pending_terminal_displacement = Some(pending.clone());
                    let reconciled_inline = reconcile_persisted_displacement_for_id(
                        active_pin,
                        &calls_pin,
                        &req_pin,
                        id,
                        expected_generation,
                    )?;
                    if !verify_requests_dir_pins_and_gen(
                        active_pin,
                        &calls_pin,
                        &req_pin,
                        expected_generation,
                        "reconciling terminal call exchange undo failure",
                    )? {
                        progress.pending_terminal_displacement = None;
                        return Ok(FinishCallRequestOutcome::Skipped);
                    }
                    let Some((observed, observed_id, _)) = req_pin
                        .read_child_file_with_id_and_mode_bounded(
                            &filename,
                            MAX_CALL_REQUEST_BYTES,
                        )?
                    else {
                        progress.pending_terminal_displacement = None;
                        return Ok(FinishCallRequestOutcome::Skipped);
                    };
                    let observed_req: CallRequest = serde_json::from_slice(&observed)
                        .context("parse live call request after terminal exchange undo failure")?;
                    let live_loaded = LoadedRequest {
                        req: observed_req,
                        file_id: observed_id,
                        raw_bytes: observed,
                    };
                    let our_tmp = pending
                        .displaced_recovery_path
                        .file_name()
                        .and_then(|n| n.to_str());
                    let restored_our_competing = matches!(
                        &reconciled_inline,
                        PersistedDisplacementOutcome::Reconciled {
                            tmp_name,
                            restored_competing_edit: true,
                        } if Some(tmp_name.as_str()) == our_tmp
                    );
                    cleanup_stale_displacement_tmp_only(
                        &req_pin,
                        &pending.displaced_recovery_path,
                    )?;
                    if !resolve_settled_pending_terminal(
                        &live_loaded,
                        &pending,
                        restored_our_competing,
                        progress,
                    ) {
                        return Ok(FinishCallRequestOutcome::Skipped);
                    }
                    loaded = live_loaded;
                } else {
                    let Some((published_id, published_bytes)) =
                        extract_post_publish_receipt(&err, &terminal)?
                    else {
                        return Err(err);
                    };
                    progress.displaced_recovery_path = None;
                    progress.emergency_claim_receipt = None;
                    progress.published = Some(PublishedTerminalReceipt {
                        file_id: published_id,
                        bytes: published_bytes.clone(),
                        request: terminal.clone(),
                        require_exact_match: false,
                    });
                    if !verify_requests_dir_pins_and_gen(
                        active_pin,
                        &calls_pin,
                        &req_pin,
                        expected_generation,
                        "reconciling terminal call publication",
                    )? {
                        return Ok(FinishCallRequestOutcome::Skipped);
                    }
                    let _ = req_pin.recover_interrupted_cas_in_pin(&filename)?;
                    let Some((observed, observed_id, _)) = req_pin
                        .read_child_file_with_id_and_mode_bounded(
                            &filename,
                            MAX_CALL_REQUEST_BYTES,
                        )?
                    else {
                        return Ok(FinishCallRequestOutcome::Skipped);
                    };
                    let observed_req: CallRequest = serde_json::from_slice(&observed)
                        .context("parse reconciled call request after publication error")?;
                    let exact_match = observed_id == published_id && observed == published_bytes;
                    let matched = exact_match
                        || matches_monotonic_terminal_publication(&observed_req, &terminal);
                    if !matched {
                        return Ok(FinishCallRequestOutcome::Skipped);
                    }
                    let marker_name = displaced_marker_name(id);
                    if let Some(marker) =
                        read_persisted_displacement_marker(&req_pin, &marker_name)?
                    {
                        if marker.published_id == published_id {
                            retire_displacement_files_in_pin(&req_pin, &marker_name, None)?;
                        }
                    }
                    loaded = LoadedRequest {
                        req: observed_req,
                        file_id: observed_id,
                        raw_bytes: observed,
                    };
                }
            }
        }
    }
    #[cfg(test)]
    if TEST_FINALIZATION_SYNC_FAILURES.with(|count| {
        let remaining = count.get();
        count.set(remaining.saturating_sub(1));
        remaining > 0
    }) {
        return Err(std::io::Error::from_raw_os_error(libc::EIO))
            .context("sync terminal call publication");
    }
    req_pin
        .sync_dir()
        .context("sync terminal call publication")?;
    if !verify_requests_dir_pins_and_gen(
        active_pin,
        &calls_pin,
        &req_pin,
        expected_generation,
        "after syncing terminal call publication",
    )? {
        return Ok(FinishCallRequestOutcome::Skipped);
    }
    if let Some(rid) = reservation_id {
        cleanup_claim_lease_in_pin(active_pin, rid);
    }
    let written = deliver_pending_unanswered_pinned(
        active_pin,
        &calls_pin,
        &req_pin,
        &mut loaded,
        expected_generation,
        now,
    )?;
    Ok(FinishCallRequestOutcome::Finalized(written))
}

/// `Ok(true)` if `path` is an existing directory, `Ok(false)` only on
/// confirmed absence / non-directory, `Err` on transient inspection errors.
fn path_is_dir_checked(path: &Path) -> Result<bool> {
    match std::fs::metadata(path) {
        Ok(m) => Ok(m.is_dir()),
        Err(e) if crate::lifecycle::is_confirmed_dir_absence_or_type_mismatch(&e) => Ok(false),
        Err(e) => Err(e).with_context(|| format!("failed to inspect {}", path.display())),
    }
}

/// Bounded, reservation- and generation-conditional retry around
/// [`finish_call_request_checked_with_pin_outcome`] for outbound call
/// teardown. Each attempt re-checks the pinned chamber, generation, and exact
/// reservation, so retries can never finalize a different call; transient
/// errors are retried instead of stranding a non-expiring `Claimed` request
/// whose guard has already marked itself finalized (Round 75 P2-6).
#[allow(clippy::too_many_arguments)]
pub fn finish_call_request_checked_with_pin_outcome_retrying(
    chamber_dir: &Path,
    dir_pin: Option<&crate::lifecycle::ChamberDirPin>,
    id: &str,
    reservation_id: Option<&str>,
    final_status: CallRequestStatus,
    expected_generation: Option<&str>,
    attempts: usize,
    backoff: std::time::Duration,
) -> Result<FinishCallRequestOutcome> {
    retry_call_finalization(
        chamber_dir,
        dir_pin,
        id,
        reservation_id,
        final_status,
        expected_generation,
        attempts,
        backoff,
        &mut FinalizationProgress::default(),
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn retry_call_finalization(
    chamber_dir: &Path,
    dir_pin: Option<&crate::lifecycle::ChamberDirPin>,
    id: &str,
    reservation_id: Option<&str>,
    final_status: CallRequestStatus,
    expected_generation: Option<&str>,
    attempts: usize,
    backoff: std::time::Duration,
    progress: &mut FinalizationProgress,
) -> Result<FinishCallRequestOutcome> {
    let mut last_err = None;
    for attempt in 0..attempts.max(1) {
        if attempt > 0 {
            std::thread::sleep(backoff.saturating_mul(attempt as u32));
        }
        match finish_call_request_with_progress(
            chamber_dir,
            dir_pin,
            id,
            reservation_id,
            final_status,
            expected_generation,
            chrono::Local::now().naive_local(),
            progress,
        ) {
            Ok(outcome) => return Ok(outcome),
            Err(err) => last_err = Some(err),
        }
    }
    Err(last_err.expect("at least one finalization attempt"))
}

pub fn finish_call_request_checked_with_pin(
    chamber_dir: &Path,
    dir_pin: Option<&crate::lifecycle::ChamberDirPin>,
    id: &str,
    reservation_id: Option<&str>,
    final_status: CallRequestStatus,
    expected_generation: Option<&str>,
    now: NaiveDateTime,
) -> Result<Option<(PathBuf, crate::message::Message)>> {
    match finish_call_request_checked_with_pin_outcome(
        chamber_dir,
        dir_pin,
        id,
        reservation_id,
        final_status,
        expected_generation,
        now,
    )? {
        FinishCallRequestOutcome::Skipped => Ok(None),
        FinishCallRequestOutcome::Finalized(written) => Ok(written),
    }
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

    #[test]
    fn round70_p2_17_checked_commit_and_release_never_write_into_replacement_chamber() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = OutboundCallConfig::default();
        let now = chrono::Local::now().naive_local();

        // Test BOTH checked commit AND checked release when chamber A is
        // replaced by an empty chamber B at the exact same pathname AFTER A's
        // request was loaded and right BEFORE saving!
        for is_commit in [true, false] {
            let live_path = tmp
                .path()
                .join(if is_commit { "commit-ch" } else { "release-ch" });
            let moved_path = tmp.path().join(if is_commit {
                "commit-ch-old"
            } else {
                "release-ch-old"
            });
            let repl_path = tmp.path().join(if is_commit {
                "commit-ch-new"
            } else {
                "release-ch-new"
            });
            std::fs::create_dir_all(&live_path).unwrap();
            std::fs::create_dir_all(&repl_path).unwrap();
            std::fs::write(live_path.join("cryo.toml"), "agent = \"true\"\n").unwrap();
            std::fs::write(repl_path.join("cryo.toml"), "agent = \"true\"\n").unwrap();

            let req = create_call_request(
                &live_path,
                "Check",
                "Body",
                &[],
                CallUrgency::Normal,
                now,
                &cfg,
            )
            .unwrap();
            let pin = crate::lifecycle::ChamberDirPin::capture(&live_path).unwrap();
            let gen0 = crate::lifecycle::chamber_generation_checked(&live_path).unwrap();
            let ClaimOutcome::Claimed(reserved) = reserve_call_request_checked_with_pin(
                &live_path,
                &pin,
                &req.id,
                Some(&gen0),
                60,
                false,
            )
            .unwrap() else {
                panic!("expected Claimed");
            };
            let res_id = reserved.reservation_id.as_deref().unwrap().to_string();

            let live_hook = live_path.clone();
            let moved_hook = moved_path.clone();
            let repl_hook = repl_path.clone();
            TEST_BEFORE_PINNED_SAVE_HOOK.with(|cell| {
                *cell.borrow_mut() = Some(Box::new(move |_| {
                    std::fs::rename(&live_hook, &moved_hook).unwrap();
                    std::fs::rename(&repl_hook, &live_hook).unwrap();
                }));
            });

            if is_commit {
                let ok = commit_call_request_claim_checked_with_pin(
                    &live_path,
                    Some(&pin),
                    &req.id,
                    &res_id,
                    Some(&gen0),
                )
                .unwrap();
                assert!(
                    !ok,
                    "R70-P2-17: checked commit must fail closed when chamber A is replaced before save"
                );
            } else {
                let outcome = release_call_request_reservation_checked_with_pin(
                    &live_path,
                    Some(&pin),
                    &req.id,
                    &res_id,
                    Some(&gen0),
                    None,
                )
                .unwrap();
                assert!(
                    matches!(outcome, ReleaseOutcome::NotMatching),
                    "R70-P2-17: checked release must return NotMatching when chamber A is replaced before save, got: {outcome:?}"
                );
            }
            assert!(
                !live_path.join("calls").exists(),
                "R70-P2-17 (is_commit={is_commit}): replacement chamber B MUST NOT have calls/ created or written into!"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn round71_p2_16_post_rename_sync_eio_reconciles_claim_without_stranding() {
        let tmp = tempfile::tempdir().unwrap();
        let ch = tmp.path().join("r71-p2-16-chamber");
        std::fs::create_dir_all(&ch).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"true\"\n").unwrap();
        let cfg = OutboundCallConfig::default();
        let now = chrono::Local::now().naive_local();

        let req = create_call_request(
            &ch,
            "Need help",
            "Check sync EIO",
            &[],
            CallUrgency::Normal,
            now,
            &cfg,
        )
        .unwrap();
        let pin = crate::lifecycle::ChamberDirPin::capture(&ch).unwrap();
        let gen0 = crate::lifecycle::chamber_generation_checked(&ch).unwrap();
        let ClaimOutcome::Claimed(reserved) =
            reserve_call_request_checked_with_pin(&ch, &pin, &req.id, Some(&gen0), 60, false)
                .unwrap()
        else {
            panic!("expected Claimed");
        };
        let res_id = reserved.reservation_id.as_deref().unwrap().to_string();

        // Inject EIO into the requests-directory `sync_dir` IMMEDIATELY AFTER
        // the `Claimed` (with `reservation_expires_at: None`) rename succeeds!
        crate::lifecycle::TEST_FORCE_POST_RENAME_SYNC_EIO.with(|f| f.set(true));
        let committed = commit_call_request_claim_checked_with_pin(
            &ch,
            Some(&pin),
            &req.id,
            &res_id,
            Some(&gen0),
        )
        .unwrap();
        assert!(
            !committed,
            "R71-P2-16: commit must reconcile and return Ok(false) when post-rename dir sync fails"
        );
        // Inspect the persisted request on disk: it MUST NOT be stranded as
        // `Claimed` with `reservation_expires_at: None`! It should be cleanly
        // reconciled back to `Ringing` (ready for retry or normal expiry).
        let after = load_request_from_path(&request_path(&ch, &req.id)).unwrap();
        assert_eq!(
            after.status,
            CallRequestStatus::Ringing,
            "R71-P2-16: reconciled call request must return to Ringing, not remain stranded Claimed"
        );
        assert!(
            after.reservation_id.is_none() && after.reservation_expires_at.is_none(),
            "R71-P2-16: reservation metadata must be cleared after reconciliation"
        );
        // Advance past the call's expiry deadline and confirm ordinary expiry
        // cleanly transitions it to `Missed`!
        let future = now + TimeDelta::seconds(cfg.ring_timeout_secs as i64 + 60);
        let (_, expired) = list_ringing(&ch, future).unwrap();
        assert_eq!(expired.len(), 1);
        assert_eq!(
            load_request_from_path(&request_path(&ch, &req.id))
                .unwrap()
                .status,
            CallRequestStatus::Missed
        );

        // R72-P2-14: If `calls/requests` is moved aside and replaced during the
        // claim commit rename (leaving the visible replacement with its
        // still-expiring reservation), `commit_call_request_claim_checked_with_pin`
        // MUST return `Ok(false)` instead of reporting success in a detached dir!
        let ch2 = tmp.path().join("r72-p2-14-detached-requests");
        std::fs::create_dir_all(&ch2).unwrap();
        std::fs::write(ch2.join("cryo.toml"), "agent = \"true\"\n").unwrap();
        let req2 = create_call_request(
            &ch2,
            "Detached test",
            "Body",
            &[],
            CallUrgency::Normal,
            now,
            &cfg,
        )
        .unwrap();
        let pin2 = crate::lifecycle::ChamberDirPin::capture(&ch2).unwrap();
        let gen2 = crate::lifecycle::chamber_generation_checked(&ch2).unwrap();
        let ClaimOutcome::Claimed(reserved2) =
            reserve_call_request_checked_with_pin(&ch2, &pin2, &req2.id, Some(&gen2), 60, false)
                .unwrap()
        else {
            panic!("expected Claimed");
        };
        let res_id2 = reserved2.reservation_id.as_deref().unwrap().to_string();
        let req_dir = requests_dir(&ch2);
        let moved_req_dir = ch2.join("calls/requests.detached");
        let saved_reserved_json = std::fs::read(request_path(&ch2, &req2.id)).unwrap();
        let req_file_name = format!("{}.json", req2.id);
        crate::lifecycle::TEST_BEFORE_PINNED_RENAME_HOOK.with(|cell| {
            *cell.borrow_mut() = Some(Box::new(move |_dir, _fname| {
                // Move `calls/requests` aside and recreate it containing the
                // still-expiring reservation right during claim commit!
                std::fs::rename(&req_dir, &moved_req_dir).unwrap();
                std::fs::create_dir_all(&req_dir).unwrap();
                std::fs::write(req_dir.join(&req_file_name), &saved_reserved_json).unwrap();
            }));
        });
        let committed2 = commit_call_request_claim_checked_with_pin(
            &ch2,
            Some(&pin2),
            &req2.id,
            &res_id2,
            Some(&gen2),
        )
        .unwrap();
        assert!(
            !committed2,
            "R72-P2-14: claim commit MUST return Ok(false) when calls/requests is replaced during write!"
        );
        // The visible request still retains its expiration deadline.
        let visible2 = load_request_from_path(&request_path(&ch2, &req2.id)).unwrap();
        assert!(
            visible2.reservation_expires_at.is_some(),
            "R72-P2-14: visible replacement request retains reservation_expires_at"
        );

        // R73-P2-5: Inject a read error ONLY on the visibility readback right
        // after the successful `Claimed` (cleared expiry) rename! Commit MUST
        // reconcile under the still-held locks and leave ZERO non-expiring
        // `Claimed` orphan on disk!
        let ch3 = tmp.path().join("r73-p2-5-visibility-readback-eio");
        std::fs::create_dir_all(&ch3).unwrap();
        std::fs::write(ch3.join("cryo.toml"), "agent = \"true\"\n").unwrap();
        let req3 = create_call_request(
            &ch3,
            "Visibility EIO test",
            "Body",
            &[],
            CallUrgency::Normal,
            now,
            &cfg,
        )
        .unwrap();
        let pin3 = crate::lifecycle::ChamberDirPin::capture(&ch3).unwrap();
        let gen3 = crate::lifecycle::chamber_generation_checked(&ch3).unwrap();
        let ClaimOutcome::Claimed(reserved3) =
            reserve_call_request_checked_with_pin(&ch3, &pin3, &req3.id, Some(&gen3), 60, false)
                .unwrap()
        else {
            panic!("expected Claimed");
        };
        let res_id3 = reserved3.reservation_id.as_deref().unwrap().to_string();

        // Arm `TEST_FORCE_NEXT_PINNED_LOAD_EIO` from `TEST_BEFORE_PINNED_SAVE_HOOK`
        // so the initial pre-commit load succeeds, the commit rename succeeds,
        // and ONLY the post-rename visibility readback fails with EIO!
        TEST_BEFORE_PINNED_SAVE_HOOK.with(|cell| {
            *cell.borrow_mut() = Some(Box::new(|_dir| {
                TEST_FORCE_NEXT_PINNED_LOAD_EIO.with(|f| f.set(true));
            }));
        });
        let committed3 = commit_call_request_claim_checked_with_pin(
            &ch3,
            Some(&pin3),
            &req3.id,
            &res_id3,
            Some(&gen3),
        )
        .unwrap();
        assert!(
            !committed3,
            "R73-P2-5: visibility readback error must reconcile and return Ok(false)"
        );
        let after3 = load_request_from_path(&request_path(&ch3, &req3.id)).unwrap();
        assert_eq!(
            after3.status,
            CallRequestStatus::Ringing,
            "R73-P2-5: reconciled claim must revert to Ringing (not stranded as non-expiring Claimed!)"
        );
        assert!(
            after3.reservation_id.is_none() && after3.reservation_expires_at.is_none(),
            "R73-P2-5: reservation metadata must be cleared cleanly after reconciliation"
        );
    }

    #[cfg(unix)]
    #[test]
    fn round74_p2_6_directory_verify_eio_reconciles_without_stranding_claim() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = OutboundCallConfig::default();
        let now = chrono::Local::now().naive_local();

        // Case A: Inject a one-shot directory pin verification EIO immediately
        // AFTER `Claimed` (with cleared expiry) is published on disk (during
        // post-publish verification in `save_request_in_pinned_dir_with_id`).
        // `verify_requests_dir_pins_and_gen` MUST propagate `Err` (NOT `Ok(false)`)
        // so `PostPublishVerifyError` triggers conditional reconciliation and
        // leaves ZERO unowned non-expiring `Claimed` record!
        {
            let ch = tmp.path().join("r74-p2-6-post-publish-verify-eio");
            std::fs::create_dir_all(&ch).unwrap();
            std::fs::write(ch.join("cryo.toml"), "agent = \"true\"\n").unwrap();
            let req = create_call_request(
                &ch,
                "Post-publish verify EIO",
                "Body",
                &[],
                CallUrgency::Normal,
                now,
                &cfg,
            )
            .unwrap();
            let pin = crate::lifecycle::ChamberDirPin::capture(&ch).unwrap();
            let gen = crate::lifecycle::chamber_generation_checked(&ch).unwrap();
            let ClaimOutcome::Claimed(reserved) =
                reserve_call_request_checked_with_pin(&ch, &pin, &req.id, Some(&gen), 60, false)
                    .unwrap()
            else {
                panic!("expected Claimed");
            };
            let res_id = reserved.reservation_id.as_deref().unwrap().to_string();

            TEST_AFTER_PINNED_SAVE_BEFORE_VERIFY_HOOK.with(|cell| {
                *cell.borrow_mut() = Some(Box::new(|_dir| {
                    crate::lifecycle::TEST_FORCE_NEXT_PIN_VERIFY_EIO.with(|f| f.set(true));
                }));
            });
            let committed = commit_call_request_claim_checked_with_pin(
                &ch,
                Some(&pin),
                &req.id,
                &res_id,
                Some(&gen),
            )
            .unwrap();
            assert!(
                !committed,
                "R74-P2-6 (Case A): post-publish directory verify EIO must reconcile and return Ok(false)"
            );
            let after = load_request_from_path(&request_path(&ch, &req.id)).unwrap();
            assert_eq!(
                after.status,
                CallRequestStatus::Ringing,
                "R74-P2-6 (Case A): reconciled claim must revert to Ringing (never stranded as non-expiring Claimed!)"
            );
            assert!(
                after.reservation_id.is_none() && after.reservation_expires_at.is_none(),
                "R74-P2-6 (Case A): reservation fields must be cleared after reconciliation"
            );
        }

        // Case B: Inject a one-shot directory pin verification EIO during
        // visibility confirmation (`load_request_in_pinned_dir` after save).
        // Must propagate `Err` (NOT `Ok(None)`) -> reconcile cleanly to Ringing!
        {
            let ch = tmp.path().join("r74-p2-6-visibility-verify-eio");
            std::fs::create_dir_all(&ch).unwrap();
            std::fs::write(ch.join("cryo.toml"), "agent = \"true\"\n").unwrap();
            let req = create_call_request(
                &ch,
                "Visibility verify EIO",
                "Body",
                &[],
                CallUrgency::Normal,
                now,
                &cfg,
            )
            .unwrap();
            let pin = crate::lifecycle::ChamberDirPin::capture(&ch).unwrap();
            let gen = crate::lifecycle::chamber_generation_checked(&ch).unwrap();
            let ClaimOutcome::Claimed(reserved) =
                reserve_call_request_checked_with_pin(&ch, &pin, &req.id, Some(&gen), 60, false)
                    .unwrap()
            else {
                panic!("expected Claimed");
            };
            let res_id = reserved.reservation_id.as_deref().unwrap().to_string();

            TEST_BEFORE_VISIBILITY_LOAD_HOOK.with(|cell| {
                *cell.borrow_mut() = Some(Box::new(|_dir| {
                    crate::lifecycle::TEST_FORCE_NEXT_PIN_VERIFY_EIO.with(|f| f.set(true));
                }));
            });
            let committed = commit_call_request_claim_checked_with_pin(
                &ch,
                Some(&pin),
                &req.id,
                &res_id,
                Some(&gen),
            )
            .unwrap();
            assert!(
                !committed,
                "R74-P2-6 (Case B): visibility directory verify EIO must reconcile and return Ok(false)"
            );
            let after = load_request_from_path(&request_path(&ch, &req.id)).unwrap();
            assert_eq!(
                after.status,
                CallRequestStatus::Ringing,
                "R74-P2-6 (Case B): reconciled claim must revert to Ringing (never stranded as non-expiring Claimed!)"
            );
            assert!(
                after.reservation_id.is_none() && after.reservation_expires_at.is_none(),
                "R74-P2-6 (Case B): reservation fields must be cleared after reconciliation"
            );
        }

        // Case C: If post-publish verify hits EIO AND reconciliation write ALSO
        // fails (read-only `calls/requests` dir), commit MUST return
        // `CallClaimUnreconciledError` so `voice/session` runs emergency
        // `OutboundCallGuard` finalization!
        {
            use std::os::unix::fs::PermissionsExt;
            let ch = tmp.path().join("r74-p2-6-unreconciled-eio");
            std::fs::create_dir_all(&ch).unwrap();
            std::fs::write(ch.join("cryo.toml"), "agent = \"true\"\n").unwrap();
            let req = create_call_request(
                &ch,
                "Unreconciled verify EIO",
                "Body",
                &[],
                CallUrgency::Normal,
                now,
                &cfg,
            )
            .unwrap();
            let pin = crate::lifecycle::ChamberDirPin::capture(&ch).unwrap();
            let gen = crate::lifecycle::chamber_generation_checked(&ch).unwrap();
            let ClaimOutcome::Claimed(reserved) =
                reserve_call_request_checked_with_pin(&ch, &pin, &req.id, Some(&gen), 60, false)
                    .unwrap()
            else {
                panic!("expected Claimed");
            };
            let res_id = reserved.reservation_id.as_deref().unwrap().to_string();
            let req_dir = requests_dir(&ch);
            let req_dir_c = req_dir.clone();

            TEST_AFTER_PINNED_SAVE_BEFORE_VERIFY_HOOK.with(|cell| {
                *cell.borrow_mut() = Some(Box::new(move |_dir| {
                    crate::lifecycle::TEST_FORCE_NEXT_PIN_VERIFY_EIO.with(|f| f.set(true));
                    std::fs::set_permissions(&req_dir_c, std::fs::Permissions::from_mode(0o500))
                        .unwrap();
                }));
            });
            let err = commit_call_request_claim_checked_with_pin(
                &ch,
                Some(&pin),
                &req.id,
                &res_id,
                Some(&gen),
            )
            .unwrap_err();
            std::fs::set_permissions(&req_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
            assert!(
                err.chain()
                    .any(|c| c.downcast_ref::<CallClaimUnreconciledError>().is_some()),
                "R74-P2-6 (Case C): failed reconciliation after verify EIO must return CallClaimUnreconciledError, got: {err:#}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn round75_p2_6_finalization_verify_eio_is_retried_not_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = OutboundCallConfig::default();
        let now = chrono::Local::now().naive_local();
        let ch = tmp.path().join("r75-p2-6-finalize-eio");
        std::fs::create_dir_all(&ch).unwrap();
        std::fs::write(ch.join("cryo.toml"), "agent = \"true\"\n").unwrap();
        let req = create_call_request(
            &ch,
            "Finalize EIO",
            "Body",
            &[],
            CallUrgency::Normal,
            now,
            &cfg,
        )
        .unwrap();
        let pin = crate::lifecycle::ChamberDirPin::capture(&ch).unwrap();
        let gen = crate::lifecycle::chamber_generation_checked(&ch).unwrap();
        let ClaimOutcome::Claimed(reserved) =
            reserve_call_request_checked_with_pin(&ch, &pin, &req.id, Some(&gen), 60, false)
                .unwrap()
        else {
            panic!("expected Claimed");
        };
        let res_id = reserved.reservation_id.as_deref().unwrap().to_string();
        assert!(commit_call_request_claim_checked_with_pin(
            &ch,
            Some(&pin),
            &req.id,
            &res_id,
            Some(&gen)
        )
        .unwrap());

        // A single transient pin-verification EIO during teardown MUST surface
        // as `Err` (never `Skipped`) and leave the claim untouched.
        crate::lifecycle::TEST_FORCE_NEXT_PIN_VERIFY_EIO.with(|f| f.set(true));
        let err = finish_call_request_checked_with_pin_outcome(
            &ch,
            Some(&pin),
            &req.id,
            Some(&res_id),
            CallRequestStatus::Completed,
            Some(&gen),
            now,
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("injected directory pin verification I/O error"),
            "R75-P2-6: transient verify error must propagate, got: {err:#}"
        );
        let still = load_request_from_path(&request_path(&ch, &req.id)).unwrap();
        assert_eq!(still.status, CallRequestStatus::Claimed);

        // The bounded retrying finalizer used by `OutboundCallGuard` MUST
        // finalize after the transient error instead of stranding the claim.
        crate::lifecycle::TEST_FORCE_NEXT_PIN_VERIFY_EIO.with(|f| f.set(true));
        let outcome = finish_call_request_checked_with_pin_outcome_retrying(
            &ch,
            Some(&pin),
            &req.id,
            Some(&res_id),
            CallRequestStatus::Completed,
            Some(&gen),
            3,
            std::time::Duration::from_millis(1),
        )
        .unwrap();
        assert!(matches!(outcome, FinishCallRequestOutcome::Finalized(_)));
        let done = load_request_from_path(&request_path(&ch, &req.id)).unwrap();
        assert_eq!(done.status, CallRequestStatus::Completed);
        assert!(done.reservation_id.is_none() && done.reservation_expires_at.is_none());
    }
}

#[cfg(test)]
#[path = "unit_tests/call_request_round76.rs"]
mod round76_tests;
