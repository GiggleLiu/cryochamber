//! Agent-initiated outbound voice call requests backed by SQLite transactions.
//!
//! Replaces the 5,113-line file-CAS & advisory-flock implementation in v1 with
//! atomic SQLite row transitions, enforcing:
//! - Single active/ringing call per chamber (`idx_call_requests_one_active`).
//! - Atomic call-request creation + visible outbox card publication (retaining
//!   any active inbox reply obligation).
//! - Strict reservation deadlines on `commit`, `complete` (committed-only),
//!   and `release` (never restoring an expired ring).
//! - Atomic unanswered-call inbox notification + `unanswered_notified = 1`.

use chrono::{Duration, NaiveDateTime};
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};

use crate::call_request::{
    normalize_files, CallRequestStatus, CallUrgency, UnansweredReason, CALL_TIMESTAMP_FMT,
    MAX_BRIEF_CHARS, MAX_SUBJECT_CHARS,
};
use crate::db::chambers::is_unique_violation;
use crate::db::messages::{
    insert_message_conn, session_active_thread_conn, MessageKind, MessageRecord, NewMessage,
};
use crate::db::sessions::require_active_session_for_chamber;
use crate::db::{decode_enum_col, decode_json_col, query_vec, Db, DbError, DbResult};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallRequestRecord {
    pub id: String,
    pub chamber_id: String,
    pub session_id: Option<i64>,
    pub subject: String,
    pub brief: String,
    pub files: Vec<String>,
    pub urgency: CallUrgency,
    pub status: CallRequestStatus,
    /// False while reserved by an un-upgraded voice ticket (`reservation_expires_at`
    /// active); true once upgraded into a live voice WebSocket session.
    pub committed: bool,
    pub reservation_id: Option<String>,
    pub reservation_expires_at: Option<String>,
    pub prior_status: Option<CallRequestStatus>,
    pub unanswered_reason: Option<UnansweredReason>,
    pub unanswered_notified: bool,
    pub dismissed: bool,
    pub created_at: String,
    pub expires_at: String,
    pub claimed_at: Option<String>,
    pub ended_at: Option<String>,
}

const CALL_COLUMNS: &str = "id, chamber_id, session_id, subject, brief, files_json, urgency, \
    status, committed, reservation_id, reservation_expires_at, prior_status, unanswered_reason, \
    unanswered_notified, dismissed, created_at, expires_at, claimed_at, ended_at";

fn parse_status(raw: &str) -> DbResult<CallRequestStatus> {
    match raw {
        "ringing" => Ok(CallRequestStatus::Ringing),
        "claimed" => Ok(CallRequestStatus::Claimed),
        "completed" => Ok(CallRequestStatus::Completed),
        "declined" => Ok(CallRequestStatus::Declined),
        "missed" => Ok(CallRequestStatus::Missed),
        other => Err(DbError::Internal(anyhow::anyhow!(
            "invalid call_request status in DB: '{other}'"
        ))),
    }
}

fn parse_unanswered(raw: &str) -> DbResult<UnansweredReason> {
    match raw {
        "missed" => Ok(UnansweredReason::Missed),
        "declined" => Ok(UnansweredReason::Declined),
        "hung_up_early" => Ok(UnansweredReason::HungUpEarly),
        other => Err(DbError::Internal(anyhow::anyhow!(
            "invalid unanswered_reason in DB: '{other}'"
        ))),
    }
}

fn unanswered_str(r: UnansweredReason) -> &'static str {
    match r {
        UnansweredReason::Missed => "missed",
        UnansweredReason::Declined => "declined",
        UnansweredReason::HungUpEarly => "hung_up_early",
    }
}

fn decode_call_request(row: &Row<'_>) -> rusqlite::Result<CallRequestRecord> {
    let committed_int: i64 = row.get(8)?;
    let prior_raw: Option<String> = row.get(11)?;
    let unanswered_raw: Option<String> = row.get(12)?;
    let notified_int: i64 = row.get(13)?;
    let dismissed_int: i64 = row.get(14)?;

    let prior_status = prior_raw
        .as_deref()
        .map(parse_status)
        .transpose()
        .map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(11, rusqlite::types::Type::Text, Box::new(e))
        })?;
    let unanswered_reason = unanswered_raw
        .as_deref()
        .map(parse_unanswered)
        .transpose()
        .map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(12, rusqlite::types::Type::Text, Box::new(e))
        })?;

    Ok(CallRequestRecord {
        id: row.get(0)?,
        chamber_id: row.get(1)?,
        session_id: row.get(2)?,
        subject: row.get(3)?,
        brief: row.get(4)?,
        files: decode_json_col(row, 5)?,
        urgency: decode_enum_col(row, 6, |s| CallUrgency::parse(s).map_err(DbError::Internal))?,
        status: decode_enum_col(row, 7, parse_status)?,
        committed: committed_int != 0,
        reservation_id: row.get(9)?,
        reservation_expires_at: row.get(10)?,
        prior_status,
        unanswered_reason,
        unanswered_notified: notified_int != 0,
        dismissed: dismissed_int != 0,
        created_at: row.get(15)?,
        expires_at: row.get(16)?,
        claimed_at: row.get(17)?,
        ended_at: row.get(18)?,
    })
}

fn validate_call_fields(
    subject: &str,
    brief: &str,
    files: &[String],
) -> DbResult<(String, String, Vec<String>)> {
    if subject.contains(['\r', '\n', '\0']) {
        return Err(DbError::Validation(
            "call subject must be a single line without newlines or NUL bytes".into(),
        ));
    }
    let subj = subject.trim();
    let br = brief.trim();
    if subj.is_empty() {
        return Err(DbError::Validation("call subject cannot be empty".into()));
    }
    if subj.chars().count() > MAX_SUBJECT_CHARS {
        return Err(DbError::Validation(format!(
            "call subject exceeds {MAX_SUBJECT_CHARS} chars"
        )));
    }
    if br.is_empty() || br.contains('\0') {
        return Err(DbError::Validation("call brief cannot be empty".into()));
    }
    if br.chars().count() > MAX_BRIEF_CHARS {
        return Err(DbError::Validation(format!(
            "call brief exceeds {MAX_BRIEF_CHARS} chars"
        )));
    }
    let normalized_files =
        normalize_files(files).map_err(|e| DbError::Validation(e.to_string()))?;
    Ok((subj.to_string(), br.to_string(), normalized_files))
}

fn checked_add_secs(now: NaiveDateTime, secs: u64, field: &str) -> DbResult<NaiveDateTime> {
    let secs_i64 = i64::try_from(secs)
        .map_err(|_| DbError::Validation(format!("{field} overflows duration range")))?;
    let delta = Duration::try_seconds(secs_i64)
        .ok_or_else(|| DbError::Validation(format!("{field} overflows duration range")))?;
    now.checked_add_signed(delta)
        .ok_or_else(|| DbError::Validation(format!("{field} overflows representable timestamp")))
}

fn checked_sub_secs(now: NaiveDateTime, secs: u64, field: &str) -> DbResult<NaiveDateTime> {
    let secs_i64 = i64::try_from(secs)
        .map_err(|_| DbError::Validation(format!("{field} overflows duration range")))?;
    let delta = Duration::try_seconds(secs_i64)
        .ok_or_else(|| DbError::Validation(format!("{field} overflows duration range")))?;
    now.checked_sub_signed(delta)
        .ok_or_else(|| DbError::Validation(format!("{field} overflows representable timestamp")))
}

pub(crate) fn get_call_request_conn(
    conn: &Connection,
    chamber_id: &str,
    call_id: &str,
) -> DbResult<Option<CallRequestRecord>> {
    let sql = format!(
        "SELECT {CALL_COLUMNS} FROM call_requests WHERE chamber_id = ?1 AND id = ?2 LIMIT 1"
    );
    Ok(conn
        .query_row(&sql, params![chamber_id, call_id], decode_call_request)
        .optional()?)
}

#[allow(clippy::too_many_arguments)]
fn insert_call_request_tx(
    tx: &Connection,
    chamber_id: &str,
    session_id: Option<i64>,
    subject: &str,
    brief: &str,
    files: &[String],
    urgency: CallUrgency,
    ring_timeout_secs: u64,
    min_interval_secs: u64,
    now: NaiveDateTime,
) -> DbResult<CallRequestRecord> {
    let (subj, br, norm_files) = validate_call_fields(subject, brief, files)?;
    let files_json =
        serde_json::to_string(&norm_files).map_err(|e| DbError::Internal(anyhow::Error::new(e)))?;
    let clamped_ring_timeout = ring_timeout_secs.clamp(15, 600);
    let created_at = now.format(CALL_TIMESTAMP_FMT).to_string();
    let expires_at = checked_add_secs(now, clamped_ring_timeout, "ring_timeout_secs")?
        .format(CALL_TIMESTAMP_FMT)
        .to_string();
    let cutoff = if min_interval_secs > 0 {
        Some(
            checked_sub_secs(now, min_interval_secs, "min_interval_secs")?
                .format(CALL_TIMESTAMP_FMT)
                .to_string(),
        )
    } else {
        None
    };
    let id = format!("call-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);

    if let Some(sid) = session_id {
        require_active_session_for_chamber(tx, chamber_id, sid)?;
    }

    let _ = expire_stale_in_tx(tx, Some(chamber_id), &created_at)?;

    let has_active: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM call_requests
            WHERE chamber_id = ?1 AND status IN ('ringing', 'claimed')
         )",
        [chamber_id],
        |row| row.get(0),
    )?;
    if has_active {
        return Err(DbError::Conflict(
            "another outbound call request is already ringing or active".into(),
        ));
    }

    if let Some(ref cutoff_ts) = cutoff {
        let recent: bool = tx.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM call_requests
                WHERE chamber_id = ?1 AND created_at > ?2
             )",
            params![chamber_id, cutoff_ts],
            |row| row.get(0),
        )?;
        if recent {
            return Err(DbError::Conflict(format!(
                "outbound call cooldown active ({min_interval_secs}s between calls)"
            )));
        }
    }

    tx.execute(
        "INSERT INTO call_requests (
            id, chamber_id, session_id, subject, brief, files_json, urgency,
            status, committed, unanswered_notified, dismissed, created_at, expires_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'ringing', 0, 0, 0, ?8, ?9)",
        params![
            id,
            chamber_id,
            session_id,
            subj,
            br,
            files_json,
            urgency.as_str(),
            created_at,
            expires_at,
        ],
    )?;

    get_call_request_conn(tx, chamber_id, &id)?
        .ok_or_else(|| DbError::Internal(anyhow::anyhow!("inserted call_request disappeared")))
}

/// Result of sweeping overdue call rings and abandoned ticket reservations.
#[derive(Debug, Clone, Default)]
pub struct ExpirySweepResult {
    /// Calls that transitioned to `missed` (ring deadline elapsed).
    pub missed: Vec<CallRequestRecord>,
    /// Calls whose abandoned uncommitted ticket reservation expired while their
    /// ring deadline is still in the future (restored back to `ringing`).
    pub restored_ringing: Vec<CallRequestRecord>,
}

impl Db {
    /// Create a new `ringing` outbound call request atomically (without outbox card).
    #[allow(clippy::too_many_arguments)]
    pub fn create_call_request(
        &self,
        chamber_id: &str,
        session_id: Option<i64>,
        subject: &str,
        brief: &str,
        files: &[String],
        urgency: CallUrgency,
        ring_timeout_secs: u64,
        min_interval_secs: u64,
        now: NaiveDateTime,
    ) -> DbResult<CallRequestRecord> {
        self.write_tx(|tx| {
            Ok(insert_call_request_tx(
                tx,
                chamber_id,
                session_id,
                subject,
                brief,
                files,
                urgency,
                ring_timeout_secs,
                min_interval_secs,
                now,
            ))
        })?
    }

    /// Atomically create a `ringing` outbound call request AND publish its
    /// visible `kind = 'call_request'` outbox card in ONE SQLite transaction
    /// (preserving exact v1 card metadata and session conversation thread, even
    /// after an earlier reply in the same session discharged inbox obligations).
    /// Counts toward Invariant #1 visible session output while leaving any
    /// pending inbox reply obligation intact.
    #[allow(clippy::too_many_arguments)]
    pub fn create_call_request_with_card(
        &self,
        chamber_id: &str,
        session_id: Option<i64>,
        subject: &str,
        brief: &str,
        files: &[String],
        urgency: CallUrgency,
        ring_timeout_secs: u64,
        min_interval_secs: u64,
        now: NaiveDateTime,
    ) -> DbResult<(CallRequestRecord, MessageRecord)> {
        self.write_tx(|tx| {
            let req = match insert_call_request_tx(
                tx,
                chamber_id,
                session_id,
                subject,
                brief,
                files,
                urgency,
                ring_timeout_secs,
                min_interval_secs,
                now,
            ) {
                Ok(r) => r,
                Err(err) => return Ok(Err(err)),
            };
            let active_thread = match session_id {
                Some(sid) => session_active_thread_conn(tx, sid)?,
                None => None,
            };

            let mut card = NewMessage::outbound(chamber_id, "agent", &req.brief);
            card.subject = format!("Call request: {}", req.subject);
            card.kind = MessageKind::CallRequest;
            card.thread_id = active_thread.clone();
            card.created_at = Some(req.created_at.clone());
            card.metadata
                .insert("kind".to_string(), "call_request".to_string());
            card.metadata
                .insert("call_request_id".to_string(), req.id.clone());
            card.metadata
                .insert("call_subject".to_string(), req.subject.clone());
            card.metadata
                .insert("call_urgency".to_string(), req.urgency.as_str().to_string());
            if !req.files.is_empty() {
                if let Ok(encoded) = serde_json::to_string(&req.files) {
                    card.metadata.insert("call_files".to_string(), encoded);
                }
            }
            if let Some(tid) = active_thread {
                card.metadata.insert("thread_id".to_string(), tid);
            }
            let msg = insert_message_conn(tx, &card, true, true, session_id, None, None)?;
            Ok(Ok((req, msg)))
        })?
    }

    /// Look up one call request by chamber + call ID.
    pub fn get_call_request(
        &self,
        chamber_id: &str,
        call_id: &str,
    ) -> DbResult<Option<CallRequestRecord>> {
        self.read(|conn| get_call_request_conn(conn, chamber_id, call_id))
    }

    /// Atomically reserve a call for an owner answering or calling back, enforcing
    /// single-active-call per chamber and preserving full prior state across rollback.
    ///
    /// Matching v1 (`src/call_request.rs:3076-3084`), reserving a `declined` or
    /// `completed` call requires `allow_callback == true`. Persists stale expiries
    /// even when the reservation is rejected.
    #[allow(clippy::too_many_arguments)]
    pub fn reserve_call_request(
        &self,
        chamber_id: &str,
        call_id: &str,
        reservation_id: &str,
        reservation_ttl_secs: u64,
        allow_callback: bool,
        now: NaiveDateTime,
    ) -> DbResult<CallRequestRecord> {
        let now_str = now.format(CALL_TIMESTAMP_FMT).to_string();
        let clamped_ttl = reservation_ttl_secs.max(5);
        let res_exp = checked_add_secs(now, clamped_ttl, "reservation_ttl_secs")?
            .format(CALL_TIMESTAMP_FMT)
            .to_string();

        self.write_tx(|tx| {
            let _ = expire_stale_in_tx(tx, Some(chamber_id), &now_str)?;
            let Some(current) = get_call_request_conn(tx, chamber_id, call_id)? else {
                return Ok(Err(DbError::NotFound(format!(
                    "call request '{call_id}' not found"
                ))));
            };
            match current.status {
                CallRequestStatus::Ringing | CallRequestStatus::Missed => {}
                CallRequestStatus::Declined | CallRequestStatus::Completed if allow_callback => {}
                CallRequestStatus::Declined | CallRequestStatus::Completed => {
                    return Ok(Err(DbError::Conflict(format!(
                        "call request '{call_id}' in status '{}' requires explicit callback intent",
                        current.status.as_str()
                    ))));
                }
                _ => {
                    return Ok(Err(DbError::Conflict(format!(
                        "call request '{call_id}' cannot be reserved from status '{}'",
                        current.status.as_str()
                    ))));
                }
            }

            // Callback contention guard: never allow reserving an older call while
            // a DIFFERENT call in this chamber is already ringing or claimed.
            let other_active: bool = tx.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM call_requests
                    WHERE chamber_id = ?1 AND id != ?2 AND status IN ('ringing', 'claimed')
                 )",
                params![chamber_id, call_id],
                |r| r.get(0),
            )?;
            if other_active {
                return Ok(Err(DbError::Conflict(
                    "another call in this chamber is already ringing or active".into(),
                )));
            }

            let res = tx.execute(
                "UPDATE call_requests
                 SET status = 'claimed',
                     committed = 0,
                     prior_status = ?1,
                     prior_claimed_at = claimed_at,
                     prior_ended_at = ended_at,
                     prior_dismissed = dismissed,
                     reservation_id = ?2,
                     reservation_expires_at = ?3,
                     claimed_at = ?4,
                     ended_at = NULL
                 WHERE chamber_id = ?5 AND id = ?6",
                params![
                    current.status.as_str(),
                    reservation_id,
                    res_exp,
                    now_str,
                    chamber_id,
                    call_id,
                ],
            );
            if let Err(err) = res {
                if is_unique_violation(&err) {
                    return Ok(Err(DbError::Conflict(
                        "another call in this chamber is already ringing or active".into(),
                    )));
                }
                return Err(DbError::from(err));
            }
            let updated = get_call_request_conn(tx, chamber_id, call_id)?.ok_or_else(|| {
                DbError::Internal(anyhow::anyhow!("reserved call_request disappeared"))
            })?;
            Ok(Ok(updated))
        })?
    }

    /// Promote an unexpired reserved voice ticket (`committed = 0`) into a live
    /// active voice call (`committed = 1`, clearing `reservation_expires_at`).
    /// Persists expired-reservation rollback BEFORE returning `Err(Conflict)`.
    pub fn commit_call_reservation(
        &self,
        chamber_id: &str,
        call_id: &str,
        reservation_id: &str,
        now: NaiveDateTime,
    ) -> DbResult<CallRequestRecord> {
        let now_str = now.format(CALL_TIMESTAMP_FMT).to_string();
        self.write_tx(|tx| {
            let _ = expire_stale_in_tx(tx, Some(chamber_id), &now_str)?;
            let changed = tx.execute(
                "UPDATE call_requests
                 SET committed = 1, reservation_expires_at = NULL
                 WHERE chamber_id = ?1
                   AND id = ?2
                   AND status = 'claimed'
                   AND committed = 0
                   AND reservation_id = ?3
                   AND (reservation_expires_at IS NULL OR reservation_expires_at > ?4)",
                params![chamber_id, call_id, reservation_id, now_str],
            )?;
            if changed == 0 {
                return Ok(Err(DbError::Conflict(format!(
                    "call request '{call_id}' has no unexpired reservation '{reservation_id}'"
                ))));
            }
            let updated = get_call_request_conn(tx, chamber_id, call_id)?.ok_or_else(|| {
                DbError::Internal(anyhow::anyhow!("committed call_request disappeared"))
            })?;
            Ok(Ok(updated))
        })?
    }

    /// Release an un-upgraded reservation owned by `reservation_id`. If the
    /// prior status was `ringing` and its ring deadline has already elapsed,
    /// transitions directly to `missed` with `ended_at = expires_at`; otherwise
    /// restores the exact saved prior status, `claimed_at`, `ended_at`, and `dismissed`.
    pub fn release_call_reservation(
        &self,
        chamber_id: &str,
        call_id: &str,
        reservation_id: &str,
        now: NaiveDateTime,
    ) -> DbResult<CallRequestRecord> {
        let now_str = now.format(CALL_TIMESTAMP_FMT).to_string();
        self.write_tx(|tx| {
            let current = get_call_request_conn(tx, chamber_id, call_id)?
                .ok_or_else(|| DbError::NotFound(format!("call request '{call_id}' not found")))?;
            if current.status != CallRequestStatus::Claimed
                || current.committed
                || current.reservation_id.as_deref() != Some(reservation_id)
            {
                return Err(DbError::Conflict(format!(
                    "reservation '{reservation_id}' does not own an uncommitted reservation on '{call_id}'"
                )));
            }
            let prior = current.prior_status.unwrap_or(CallRequestStatus::Missed);
            let ring_expired = prior == CallRequestStatus::Ringing && current.expires_at <= now_str;
            if ring_expired {
                tx.execute(
                    "UPDATE call_requests
                     SET status = 'missed',
                         committed = 0,
                         reservation_id = NULL,
                         reservation_expires_at = NULL,
                         claimed_at = NULL,
                         dismissed = COALESCE(prior_dismissed, 0),
                         unanswered_reason = COALESCE(unanswered_reason, ?1),
                         ended_at = COALESCE(prior_ended_at, expires_at),
                         prior_status = NULL,
                         prior_claimed_at = NULL,
                         prior_ended_at = NULL,
                         prior_dismissed = NULL
                     WHERE chamber_id = ?2 AND id = ?3",
                    params![
                        unanswered_str(UnansweredReason::Missed),
                        chamber_id,
                        call_id
                    ],
                )?;
            } else {
                tx.execute(
                    "UPDATE call_requests
                     SET status = ?1,
                         committed = 0,
                         reservation_id = NULL,
                         reservation_expires_at = NULL,
                         claimed_at = prior_claimed_at,
                         ended_at = prior_ended_at,
                         dismissed = COALESCE(prior_dismissed, dismissed),
                         prior_status = NULL,
                         prior_claimed_at = NULL,
                         prior_ended_at = NULL,
                         prior_dismissed = NULL
                     WHERE chamber_id = ?2 AND id = ?3",
                    params![prior.as_str(), chamber_id, call_id],
                )?;
            }
            get_call_request_conn(tx, chamber_id, call_id)?.ok_or_else(|| {
                DbError::Internal(anyhow::anyhow!("released call_request disappeared"))
            })
        })
    }

    /// Mark an active **committed** (`committed = 1`) call request `completed`
    /// owned by `reservation_id`. Clears any prior `unanswered_reason` and
    /// `prior_*` fields. Uncommitted ticket reservations are rejected.
    pub fn complete_call_request(
        &self,
        chamber_id: &str,
        call_id: &str,
        reservation_id: &str,
        now: NaiveDateTime,
    ) -> DbResult<CallRequestRecord> {
        let ended_at = now.format(CALL_TIMESTAMP_FMT).to_string();
        self.write_tx(|tx| {
            let changed = tx.execute(
                "UPDATE call_requests
                 SET status = 'completed',
                     committed = 0,
                     reservation_id = NULL,
                     reservation_expires_at = NULL,
                     prior_status = NULL,
                     prior_claimed_at = NULL,
                     prior_ended_at = NULL,
                     prior_dismissed = NULL,
                     unanswered_reason = NULL,
                     dismissed = 1,
                     ended_at = ?1
                 WHERE chamber_id = ?2
                   AND id = ?3
                   AND status = 'claimed'
                   AND committed = 1
                   AND reservation_id = ?4",
                params![ended_at, chamber_id, call_id, reservation_id],
            )?;
            if changed == 0 {
                return Err(DbError::Conflict(format!(
                    "call request '{call_id}' is not an active committed call for reservation '{reservation_id}'"
                )));
            }
            get_call_request_conn(tx, chamber_id, call_id)?.ok_or_else(|| {
                DbError::Internal(anyhow::anyhow!("completed call_request disappeared"))
            })
        })
    }

    /// Reservation-scoped transition for an active committed call where the
    /// owner hung up before speaking (`Missed` + `UnansweredReason::HungUpEarly`).
    /// Never regresses a previously `Completed` call back to `Missed`: if the
    /// user started a callback on an already-completed call and hung up early,
    /// its original completed state and timestamps are restored.
    pub fn abandon_call_request(
        &self,
        chamber_id: &str,
        call_id: &str,
        reservation_id: &str,
        now: NaiveDateTime,
    ) -> DbResult<CallRequestRecord> {
        let ended_at = now.format(CALL_TIMESTAMP_FMT).to_string();
        self.write_tx(|tx| {
            let changed = tx.execute(
                "UPDATE call_requests
                 SET status = CASE WHEN prior_status = 'completed' THEN 'completed' ELSE 'missed' END,
                     committed = 0,
                     reservation_id = NULL,
                     reservation_expires_at = NULL,
                     unanswered_reason = CASE WHEN prior_status = 'completed' THEN NULL ELSE ?1 END,
                     dismissed = CASE WHEN prior_status = 'completed' THEN COALESCE(prior_dismissed, 1) ELSE 0 END,
                     claimed_at = CASE WHEN prior_status = 'completed' THEN COALESCE(prior_claimed_at, claimed_at) ELSE claimed_at END,
                     ended_at = CASE WHEN prior_status = 'completed' THEN COALESCE(prior_ended_at, ?2) ELSE ?2 END,
                     prior_status = NULL,
                     prior_claimed_at = NULL,
                     prior_ended_at = NULL,
                     prior_dismissed = NULL
                 WHERE chamber_id = ?3
                   AND id = ?4
                   AND status = 'claimed'
                   AND committed = 1
                   AND reservation_id = ?5",
                params![
                    unanswered_str(UnansweredReason::HungUpEarly),
                    ended_at,
                    chamber_id,
                    call_id,
                    reservation_id,
                ],
            )?;
            if changed == 0 {
                return Err(DbError::Conflict(format!(
                    "call request '{call_id}' is not an active committed call for reservation '{reservation_id}'"
                )));
            }
            get_call_request_conn(tx, chamber_id, call_id)?.ok_or_else(|| {
                DbError::Internal(anyhow::anyhow!("abandoned call_request disappeared"))
            })
        })
    }

    /// Startup reconciliation: recover any `claimed` + `committed = 1` calls
    /// orphaned when `cryohub` exited mid-call, transitioning them to `missed`
    /// (`hung_up_early`, `dismissed = 0`) so they never block future outbound calls.
    pub fn reconcile_orphaned_active_calls(
        &self,
        now: NaiveDateTime,
    ) -> DbResult<Vec<CallRequestRecord>> {
        let now_str = now.format(CALL_TIMESTAMP_FMT).to_string();
        self.write_tx(|tx| {
            let sql = format!(
                "SELECT {CALL_COLUMNS} FROM call_requests
                 WHERE status = 'claimed' AND committed = 1"
            );
            let orphaned: Vec<CallRequestRecord> = query_vec(tx, &sql, [], decode_call_request)?;
            if orphaned.is_empty() {
                return Ok(Vec::new());
            }
            tx.execute(
                "UPDATE call_requests
                 SET status = 'missed',
                     committed = 0,
                     reservation_id = NULL,
                     reservation_expires_at = NULL,
                     prior_status = NULL,
                     prior_claimed_at = NULL,
                     prior_ended_at = NULL,
                     prior_dismissed = NULL,
                     unanswered_reason = ?1,
                     dismissed = 0,
                     ended_at = ?2
                 WHERE status = 'claimed' AND committed = 1",
                params![unanswered_str(UnansweredReason::HungUpEarly), now_str],
            )?;
            let mut out = Vec::with_capacity(orphaned.len());
            for mut item in orphaned {
                item.status = CallRequestStatus::Missed;
                item.committed = false;
                item.reservation_id = None;
                item.reservation_expires_at = None;
                item.prior_status = None;
                item.unanswered_reason = Some(UnansweredReason::HungUpEarly);
                item.dismissed = false;
                item.ended_at = Some(now_str.clone());
                out.push(item);
            }
            Ok(out)
        })
    }

    /// Explicitly decline an unexpired `ringing` call request. Persists expiry
    /// of stale calls BEFORE returning `Err(Conflict)` on a late decline.
    pub fn decline_call_request(
        &self,
        chamber_id: &str,
        call_id: &str,
        now: NaiveDateTime,
    ) -> DbResult<CallRequestRecord> {
        let now_str = now.format(CALL_TIMESTAMP_FMT).to_string();
        self.write_tx(|tx| {
            let _ = expire_stale_in_tx(tx, Some(chamber_id), &now_str)?;
            let changed = tx.execute(
                "UPDATE call_requests
                 SET status = 'declined',
                     unanswered_reason = 'declined',
                     ended_at = ?1
                 WHERE chamber_id = ?2 AND id = ?3 AND status = 'ringing' AND expires_at > ?1",
                params![now_str, chamber_id, call_id],
            )?;
            if changed == 0 {
                return Ok(Err(DbError::Conflict(format!(
                    "call request '{call_id}' is not an unexpired ringing call"
                ))));
            }
            let updated = get_call_request_conn(tx, chamber_id, call_id)?.ok_or_else(|| {
                DbError::Internal(anyhow::anyhow!("declined call_request disappeared"))
            })?;
            Ok(Ok(updated))
        })?
    }

    /// Dismiss a missed/declined call notification (and any older unhandled
    /// missed/declined notifications in the same chamber, matching v1) without
    /// altering historical status. Persists stale expiries even when rejected.
    pub fn dismiss_call_request(
        &self,
        chamber_id: &str,
        call_id: &str,
        now: NaiveDateTime,
    ) -> DbResult<CallRequestRecord> {
        let now_str = now.format(CALL_TIMESTAMP_FMT).to_string();
        self.write_tx(|tx| {
            let _ = expire_stale_in_tx(tx, Some(chamber_id), &now_str)?;
            let Some(target) = get_call_request_conn(tx, chamber_id, call_id)? else {
                return Ok(Err(DbError::NotFound(format!(
                    "call request '{call_id}' not found"
                ))));
            };
            if !matches!(
                target.status,
                CallRequestStatus::Missed | CallRequestStatus::Declined
            ) {
                return Ok(Err(DbError::Conflict(format!(
                    "call request '{call_id}' cannot be dismissed from status '{}'",
                    target.status.as_str()
                ))));
            }
            let cutoff_ts = target.ended_at.as_deref().unwrap_or(&target.expires_at);
            tx.execute(
                "UPDATE call_requests
                 SET dismissed = 1
                 WHERE chamber_id = ?1
                   AND status IN ('missed', 'declined')
                   AND (id = ?2 OR COALESCE(ended_at, expires_at, created_at) <= ?3)",
                params![chamber_id, call_id, cutoff_ts],
            )?;
            let updated = get_call_request_conn(tx, chamber_id, call_id)?.ok_or_else(|| {
                DbError::Internal(anyhow::anyhow!("dismissed call_request disappeared"))
            })?;
            Ok(Ok(updated))
        })?
    }

    /// Atomically enqueue the unanswered-call agent inbox notice AND set
    /// `unanswered_notified = 1` in ONE transaction (idempotent: returns `Ok(None)`
    /// if already notified or not in an unanswered state).
    pub fn notify_unanswered_call_in_inbox(
        &self,
        chamber_id: &str,
        call_id: &str,
        notice_body: &str,
        now: NaiveDateTime,
    ) -> DbResult<Option<MessageRecord>> {
        let created_at = now.format(CALL_TIMESTAMP_FMT).to_string();
        self.write_tx(|tx| {
            let Some(req) = get_call_request_conn(tx, chamber_id, call_id)? else {
                return Err(DbError::NotFound(format!(
                    "call request '{call_id}' not found"
                )));
            };
            if req.unanswered_notified
                || !matches!(
                    req.status,
                    CallRequestStatus::Missed | CallRequestStatus::Declined
                )
            {
                return Ok(None);
            }
            let mut msg = NewMessage::inbound(chamber_id, "cryochamber", notice_body);
            msg.subject = format!("Unanswered call: {}", req.subject);
            msg.kind = MessageKind::Notice;
            msg.created_at = Some(created_at);
            msg.metadata
                .insert("kind".to_string(), "call_unanswered".to_string());
            msg.metadata
                .insert("call_request_id".to_string(), req.id.clone());
            let inserted = insert_message_conn(tx, &msg, false, false, None, None, None)?;
            tx.execute(
                "UPDATE call_requests SET unanswered_notified = 1
                 WHERE chamber_id = ?1 AND id = ?2",
                params![chamber_id, call_id],
            )?;
            Ok(Some(inserted))
        })
    }

    /// Durable query for unanswered calls (`missed`/`declined`) whose agent inbox
    /// fallback notification has not yet been delivered.
    pub fn list_unnotified_unanswered_calls(
        &self,
        chamber_id: Option<&str>,
    ) -> DbResult<Vec<CallRequestRecord>> {
        self.read(|conn| match chamber_id {
            Some(cid) => query_vec(
                conn,
                &format!(
                    "SELECT {CALL_COLUMNS} FROM call_requests
                     WHERE chamber_id = ?1
                       AND status IN ('missed', 'declined')
                       AND unanswered_notified = 0
                     ORDER BY created_at ASC, rowid ASC"
                ),
                [cid],
                decode_call_request,
            ),
            None => query_vec(
                conn,
                &format!(
                    "SELECT {CALL_COLUMNS} FROM call_requests
                     WHERE status IN ('missed', 'declined')
                       AND unanswered_notified = 0
                     ORDER BY created_at ASC, rowid ASC"
                ),
                [],
                decode_call_request,
            ),
        })
    }

    /// Expire all overdue `ringing` calls (to `missed`) and timed-out un-upgraded
    /// reservations across all chambers, returning EVERY newly missed call.
    pub fn expire_stale_call_requests(
        &self,
        now: NaiveDateTime,
    ) -> DbResult<Vec<CallRequestRecord>> {
        Ok(self.expire_stale_call_requests_detailed(now)?.missed)
    }

    /// Like [`Self::expire_stale_call_requests`], returning both newly missed calls
    /// AND abandoned reservations restored back to active `ringing` state.
    pub fn expire_stale_call_requests_detailed(
        &self,
        now: NaiveDateTime,
    ) -> DbResult<ExpirySweepResult> {
        let now_str = now.format(CALL_TIMESTAMP_FMT).to_string();
        self.write_tx(|tx| expire_stale_in_tx(tx, None, &now_str))
    }

    /// Expire overdue `ringing` calls and timed-out reservations strictly
    /// within `chamber_id` so one chamber's sweep never consumes another
    /// chamber's expiry wakeup.
    pub fn expire_stale_call_requests_for_chamber(
        &self,
        chamber_id: &str,
        now: NaiveDateTime,
    ) -> DbResult<Vec<CallRequestRecord>> {
        Ok(self
            .expire_stale_call_requests_for_chamber_detailed(chamber_id, now)?
            .missed)
    }

    /// Detailed chamber-scoped expiry sweep returning both newly missed calls and
    /// abandoned reservations restored to `ringing`.
    pub fn expire_stale_call_requests_for_chamber_detailed(
        &self,
        chamber_id: &str,
        now: NaiveDateTime,
    ) -> DbResult<ExpirySweepResult> {
        let now_str = now.format(CALL_TIMESTAMP_FMT).to_string();
        self.write_tx(|tx| expire_stale_in_tx(tx, Some(chamber_id), &now_str))
    }

    /// List recent call requests for a chamber (newest first).
    pub fn list_call_requests(&self, chamber_id: &str) -> DbResult<Vec<CallRequestRecord>> {
        self.read(|conn| {
            let sql = format!(
                "SELECT {CALL_COLUMNS} FROM call_requests
                 WHERE chamber_id = ?1
                 ORDER BY created_at DESC, rowid DESC"
            );
            query_vec(conn, &sql, [chamber_id], decode_call_request)
        })
    }

    /// Return all currently unexpired `ringing` calls across active (non-archived)
    /// chambers alongside `(chamber_id, chamber_name)`. Read-only snapshot suitable
    /// for SSE connect and push reconciliation without mutating expired rows.
    pub fn list_ringing_calls_readonly(
        &self,
        now: NaiveDateTime,
    ) -> DbResult<Vec<(String, String, CallRequestRecord)>> {
        let now_str = now.format(CALL_TIMESTAMP_FMT).to_string();
        self.read(|conn| {
            let sql = "SELECT
                    c.id, c.name,
                    cr.id, cr.chamber_id, cr.session_id, cr.subject, cr.brief, cr.files_json,
                    cr.urgency, cr.status, cr.committed, cr.reservation_id, cr.reservation_expires_at,
                    cr.prior_status, cr.unanswered_reason, cr.unanswered_notified, cr.dismissed,
                    cr.created_at, cr.expires_at, cr.claimed_at, cr.ended_at
                 FROM call_requests cr
                 INNER JOIN chambers c ON c.id = cr.chamber_id
                 WHERE c.status != 'archived'
                   AND cr.status = 'ringing'
                   AND cr.expires_at > ?1
                 ORDER BY c.name ASC, cr.created_at ASC, cr.rowid ASC";
            let mut stmt = conn.prepare(sql)?;
            let rows = stmt.query_map([&now_str], |row| {
                let chamber_id: String = row.get(0)?;
                let chamber_name: String = row.get(1)?;
                let committed_int: i64 = row.get(10)?;
                let prior_raw: Option<String> = row.get(13)?;
                let unanswered_raw: Option<String> = row.get(14)?;
                let notified_int: i64 = row.get(15)?;
                let dismissed_int: i64 = row.get(16)?;
                let prior_status = prior_raw
                    .as_deref()
                    .map(parse_status)
                    .transpose()
                    .map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            13,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    })?;
                let unanswered_reason = unanswered_raw
                    .as_deref()
                    .map(parse_unanswered)
                    .transpose()
                    .map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            14,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    })?;
                let rec = CallRequestRecord {
                    id: row.get(2)?,
                    chamber_id: row.get(3)?,
                    session_id: row.get(4)?,
                    subject: row.get(5)?,
                    brief: row.get(6)?,
                    files: decode_json_col(row, 7)?,
                    urgency: decode_enum_col(row, 8, |s| {
                        CallUrgency::parse(s).map_err(DbError::Internal)
                    })?,
                    status: decode_enum_col(row, 9, parse_status)?,
                    committed: committed_int != 0,
                    reservation_id: row.get(11)?,
                    reservation_expires_at: row.get(12)?,
                    prior_status,
                    unanswered_reason,
                    unanswered_notified: notified_int != 0,
                    dismissed: dismissed_int != 0,
                    created_at: row.get(17)?,
                    expires_at: row.get(18)?,
                    claimed_at: row.get(19)?,
                    ended_at: row.get(20)?,
                };
                Ok((chamber_id, chamber_name, rec))
            })?;
            let mut out = Vec::new();
            for item in rows {
                out.push(item?);
            }
            Ok(out)
        })
    }

    /// Return the latest unhandled missed/declined call for `chamber_id` (matching
    /// `list_chamber_summaries_at`'s `has_missed_call` watermark logic).
    pub fn latest_unhandled_missed_call(
        &self,
        chamber_id: &str,
        now: NaiveDateTime,
    ) -> DbResult<Option<CallRequestRecord>> {
        let now_str = now.format(CALL_TIMESTAMP_FMT).to_string();
        self.read(|conn| {
            let predicate = unhandled_missed_call_where_sql("?1", "?2");
            let sql = format!(
                "SELECT {CALL_COLUMNS} FROM call_requests cr
                 WHERE {predicate}
                 ORDER BY COALESCE(cr.ended_at, cr.expires_at, cr.created_at) DESC, cr.rowid DESC
                 LIMIT 1"
            );
            Ok(conn
                .query_row(&sql, params![chamber_id, now_str], decode_call_request)
                .optional()?)
        })
    }
}

/// Shared SQL `WHERE` predicate identifying unhandled missed/declined call
/// requests on alias `cr`. Reused by both [`Db::latest_unhandled_missed_call`]
/// and [`Db::list_chamber_summaries_at`] so missed-call badges and callback
/// targets never diverge.
///
/// Either a newer human inbound message OR a newer non-failed room
/// `call_summary` clears older missed calls (Discuss Visitor calls live
/// strictly in `visitor_calls`, never `messages`).
pub(super) fn unhandled_missed_call_where_sql(chamber_expr: &str, now_param: &str) -> String {
    format!(
        "cr.chamber_id = {chamber_expr}
           AND cr.dismissed = 0
           AND (
               cr.status IN ('missed', 'declined')
               OR (cr.status = 'ringing' AND cr.expires_at <= {now_param})
               OR (cr.status = 'claimed'
                   AND cr.committed = 0
                   AND cr.reservation_expires_at IS NOT NULL
                   AND cr.reservation_expires_at <= {now_param}
                   AND COALESCE(cr.prior_status, 'ringing') = 'ringing'
                   AND cr.expires_at <= {now_param})
           )
           AND NOT EXISTS(
               SELECT 1 FROM call_requests ans
               WHERE ans.chamber_id = cr.chamber_id
                 AND ans.status IN ('claimed', 'completed')
                 AND (ans.status = 'completed'
                      OR ans.committed = 1
                      OR ans.reservation_expires_at IS NULL
                      OR ans.reservation_expires_at > {now_param})
                 AND COALESCE(ans.claimed_at, ans.created_at)
                     > COALESCE(cr.ended_at, cr.expires_at, cr.created_at)
           )
           AND NOT EXISTS(
               SELECT 1 FROM messages hum
               WHERE hum.chamber_id = cr.chamber_id
                 AND (
                     (hum.direction = 'in'
                      AND hum.from_name NOT IN ('operator', 'cryochamber', 'agent')
                      AND hum.created_at > COALESCE(cr.ended_at, cr.expires_at, cr.created_at))
                     OR (hum.kind = 'call_summary'
                         AND hum.delivery_failed = 0
                         AND COALESCE(
                             json_extract(hum.metadata_json, '$.ended_at'),
                             json_extract(hum.metadata_json, '$.started_at'),
                             hum.created_at
                         ) > COALESCE(cr.ended_at, cr.expires_at, cr.created_at))
                 )
           )"
    )
}

fn expire_stale_in_tx(
    tx: &Connection,
    chamber_id: Option<&str>,
    now_str: &str,
) -> DbResult<ExpirySweepResult> {
    let sql_res_missed = format!(
        "SELECT {CALL_COLUMNS} FROM call_requests
         WHERE (?1 IS NULL OR chamber_id = ?1)
           AND status = 'claimed'
           AND committed = 0
           AND reservation_expires_at IS NOT NULL
           AND reservation_expires_at <= ?2
           AND prior_status = 'ringing'
           AND expires_at <= ?2"
    );
    let mut newly_missed: Vec<CallRequestRecord> = query_vec(
        tx,
        &sql_res_missed,
        params![chamber_id, now_str],
        decode_call_request,
    )?;

    let sql_res_restored = format!(
        "SELECT {CALL_COLUMNS} FROM call_requests
         WHERE (?1 IS NULL OR chamber_id = ?1)
           AND status = 'claimed'
           AND committed = 0
           AND reservation_expires_at IS NOT NULL
           AND reservation_expires_at <= ?2
           AND prior_status = 'ringing'
           AND expires_at > ?2"
    );
    let mut restored_ringing: Vec<CallRequestRecord> = query_vec(
        tx,
        &sql_res_restored,
        params![chamber_id, now_str],
        decode_call_request,
    )?;

    tx.execute(
        "UPDATE call_requests
         SET status = CASE
                 WHEN prior_status = 'ringing' AND expires_at > ?2 THEN 'ringing'
                 ELSE COALESCE(NULLIF(prior_status, 'ringing'), 'missed')
             END,
             unanswered_reason = CASE
                 WHEN prior_status = 'ringing' AND expires_at <= ?2 THEN COALESCE(unanswered_reason, ?3)
                 ELSE unanswered_reason
             END,
             ended_at = CASE
                 WHEN prior_status = 'ringing' AND expires_at <= ?2 THEN COALESCE(prior_ended_at, expires_at)
                 ELSE prior_ended_at
             END,
             claimed_at = CASE
                 WHEN prior_status = 'ringing' AND expires_at <= ?2 THEN NULL
                 ELSE prior_claimed_at
             END,
             dismissed = COALESCE(prior_dismissed, dismissed),
             reservation_id = NULL,
             reservation_expires_at = NULL,
             prior_status = NULL,
             prior_claimed_at = NULL,
             prior_ended_at = NULL,
             prior_dismissed = NULL
         WHERE (?1 IS NULL OR chamber_id = ?1)
           AND status = 'claimed'
           AND committed = 0
           AND reservation_expires_at IS NOT NULL
           AND reservation_expires_at <= ?2",
        params![
            chamber_id,
            now_str,
            unanswered_str(UnansweredReason::Missed)
        ],
    )?;

    for item in &mut newly_missed {
        item.status = CallRequestStatus::Missed;
        item.unanswered_reason = Some(UnansweredReason::Missed);
        item.ended_at = Some(item.expires_at.clone());
        item.reservation_id = None;
        item.reservation_expires_at = None;
        item.prior_status = None;
        item.claimed_at = None;
    }

    for item in &mut restored_ringing {
        item.status = CallRequestStatus::Ringing;
        item.committed = false;
        item.reservation_id = None;
        item.reservation_expires_at = None;
        item.prior_status = None;
        item.claimed_at = None;
    }

    let sql_ringing = format!(
        "SELECT {CALL_COLUMNS} FROM call_requests
         WHERE (?1 IS NULL OR chamber_id = ?1)
           AND status = 'ringing' AND expires_at <= ?2"
    );
    let ringing_expired: Vec<CallRequestRecord> = query_vec(
        tx,
        &sql_ringing,
        params![chamber_id, now_str],
        decode_call_request,
    )?;
    if !ringing_expired.is_empty() {
        tx.execute(
            "UPDATE call_requests
             SET status = 'missed',
                 unanswered_reason = ?2,
                 ended_at = expires_at
             WHERE (?1 IS NULL OR chamber_id = ?1)
               AND status = 'ringing' AND expires_at <= ?3",
            params![
                chamber_id,
                unanswered_str(UnansweredReason::Missed),
                now_str
            ],
        )?;
        for mut item in ringing_expired {
            item.status = CallRequestStatus::Missed;
            item.unanswered_reason = Some(UnansweredReason::Missed);
            item.ended_at = Some(item.expires_at.clone());
            newly_missed.push(item);
        }
    }

    Ok(ExpirySweepResult {
        missed: newly_missed,
        restored_ringing,
    })
}
