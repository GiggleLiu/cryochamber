//! Session lifecycle tracking, atomic Invariant #1/#2/#3 finalization, and
//! startup crash-recovery queries.

use chrono::NaiveDateTime;
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};

use crate::db::chambers::{get_chamber_conn, is_unique_violation, ChamberStatus};
use crate::db::messages::{
    insert_message_conn, session_sent_outbox_conn, settle_unanswered_claims_with_fallback_tx,
    MessageKind, MessageRecord, NewMessage,
};
use crate::db::todos::{
    claim_due_todos_tx, complete_claimed_todos_tx, reschedule_claimed_on_crash_tx, TodoRecord,
};
use crate::db::{
    decode_enum_col, decode_u32_col, now_timestamp, query_vec, Db, DbError, DbResult,
    DB_TIMESTAMP_FMT,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriggerKind {
    Bootstrap,
    Todo,
    Inbox,
    WatchDir,
    Manual,
}

impl TriggerKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bootstrap => "bootstrap",
            Self::Todo => "todo",
            Self::Inbox => "inbox",
            Self::WatchDir => "watch_dir",
            Self::Manual => "manual",
        }
    }

    pub fn parse(raw: &str) -> DbResult<Self> {
        match raw {
            "bootstrap" => Ok(Self::Bootstrap),
            "todo" => Ok(Self::Todo),
            "inbox" => Ok(Self::Inbox),
            "watch_dir" => Ok(Self::WatchDir),
            "manual" => Ok(Self::Manual),
            other => Err(DbError::Internal(anyhow::anyhow!(
                "invalid session trigger_kind in DB: '{other}'"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Running,
    Lingering,
    Completed,
    Crashed,
    Cancelled,
}

impl SessionStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Lingering => "lingering",
            Self::Completed => "completed",
            Self::Crashed => "crashed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn parse(raw: &str) -> DbResult<Self> {
        match raw {
            "running" => Ok(Self::Running),
            "lingering" => Ok(Self::Lingering),
            "completed" => Ok(Self::Completed),
            "crashed" => Ok(Self::Crashed),
            "cancelled" => Ok(Self::Cancelled),
            other => Err(DbError::Internal(anyhow::anyhow!(
                "invalid session status in DB: '{other}'"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRecord {
    pub id: i64,
    pub chamber_id: String,
    pub session_num: u32,
    pub trigger_kind: TriggerKind,
    pub status: SessionStatus,
    pub pgid: Option<i64>,
    pub exit_code: Option<i32>,
    pub summary: Option<String>,
    pub active_thread_id: Option<String>,
    pub started_at: String,
    pub ended_at: Option<String>,
}

/// Atomic outcome of [`Db::finish_session_clean_checked`].
#[derive(Debug, Clone)]
pub struct CleanFinalization {
    pub session: SessionRecord,
    pub fallback_message: Option<MessageRecord>,
    /// True iff `request_plan_complete` was requested AND no unread inbox
    /// message or due TODO arrived before finalization committed.
    pub completed_chamber: bool,
}

/// Atomic outcome of [`Db::finish_session_crash`].
#[derive(Debug, Clone)]
pub struct CrashFinalization {
    pub session: SessionRecord,
    pub retry_todos: Vec<TodoRecord>,
    pub fallback_messages: Vec<MessageRecord>,
}

const SESSION_COLUMNS: &str = "id, chamber_id, session_num, trigger_kind, status, pgid, \
    exit_code, summary, active_thread_id, started_at, ended_at";

fn decode_session(row: &Row<'_>) -> rusqlite::Result<SessionRecord> {
    Ok(SessionRecord {
        id: row.get(0)?,
        chamber_id: row.get(1)?,
        session_num: decode_u32_col(row, 2)?,
        trigger_kind: decode_enum_col(row, 3, TriggerKind::parse)?,
        status: decode_enum_col(row, 4, SessionStatus::parse)?,
        pgid: row.get(5)?,
        exit_code: row.get(6)?,
        summary: row.get(7)?,
        active_thread_id: row.get(8)?,
        started_at: row.get(9)?,
        ended_at: row.get(10)?,
    })
}

pub(crate) fn get_session_conn(conn: &Connection, id: i64) -> DbResult<Option<SessionRecord>> {
    let sql = format!("SELECT {SESSION_COLUMNS} FROM sessions WHERE id = ?1");
    Ok(conn.query_row(&sql, [id], decode_session).optional()?)
}

/// Validate inside an open transaction that `session_id` exists, belongs to
/// `chamber_id`, and is currently active (`running` or `lingering`).
pub(crate) fn require_active_session_for_chamber(
    conn: &Connection,
    chamber_id: &str,
    session_id: i64,
) -> DbResult<SessionRecord> {
    let session = get_session_conn(conn, session_id)?
        .ok_or_else(|| DbError::NotFound(format!("session {session_id} not found")))?;
    if session.chamber_id != chamber_id {
        return Err(DbError::Conflict(format!(
            "session {session_id} belongs to chamber '{}', not '{chamber_id}'",
            session.chamber_id
        )));
    }
    if !matches!(
        session.status,
        SessionStatus::Running | SessionStatus::Lingering
    ) {
        return Err(DbError::Conflict(format!(
            "session {session_id} is not active (status '{}')",
            session.status.as_str()
        )));
    }
    Ok(session)
}

fn require_active_session(conn: &Connection, session_id: i64) -> DbResult<SessionRecord> {
    let session = get_session_conn(conn, session_id)?
        .ok_or_else(|| DbError::NotFound(format!("session {session_id} not found")))?;
    if !matches!(
        session.status,
        SessionStatus::Running | SessionStatus::Lingering
    ) {
        return Err(DbError::Conflict(format!(
            "session {session_id} already finished with status '{}'",
            session.status.as_str()
        )));
    }
    Ok(session)
}

fn has_outstanding_obligations(conn: &Connection, session_id: i64) -> DbResult<(bool, bool)> {
    let unanswered_mail: bool = conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM messages
            WHERE direction = 'in' AND claimed_session_id = ?1 AND replied = 0
         )",
        [session_id],
        |r| r.get(0),
    )?;
    let claimed_todos: bool = conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM todos
            WHERE status = 'claimed' AND claimed_session_id = ?1
         )",
        [session_id],
        |r| r.get(0),
    )?;
    Ok((unanswered_mail, claimed_todos))
}

impl Db {
    /// Allocate the next monotonic `session_num` for `chamber_id` and insert a
    /// `running` session row. Rejects archived chambers and concurrent active sessions.
    pub fn start_session(
        &self,
        chamber_id: &str,
        trigger_kind: TriggerKind,
        pgid: Option<i64>,
    ) -> DbResult<SessionRecord> {
        let now = now_timestamp();
        self.write_tx(|tx| {
            let chamber = get_chamber_conn(tx, chamber_id)?
                .ok_or_else(|| DbError::NotFound(format!("chamber '{chamber_id}' not found")))?;
            if chamber.status == ChamberStatus::Archived {
                return Err(DbError::Conflict(
                    "Unarchive the chamber before starting a session".into(),
                ));
            }
            let max_num: i64 = tx.query_row(
                "SELECT COALESCE(MAX(session_num), 0) FROM sessions WHERE chamber_id = ?1",
                [chamber_id],
                |row| row.get(0),
            )?;
            let next_num = u32::try_from(max_num)
                .ok()
                .and_then(|n| n.checked_add(1))
                .ok_or_else(|| {
                    DbError::StoreFull(format!(
                        "chamber '{chamber_id}' reached maximum session number ({})",
                        u32::MAX
                    ))
                })?;

            let res = tx.execute(
                "INSERT INTO sessions (
                    chamber_id, session_num, trigger_kind, status, pgid, started_at
                 ) VALUES (?1, ?2, ?3, 'running', ?4, ?5)",
                params![
                    chamber_id,
                    i64::from(next_num),
                    trigger_kind.as_str(),
                    pgid,
                    now
                ],
            );
            if let Err(err) = res {
                if is_unique_violation(&err) {
                    return Err(DbError::Conflict(format!(
                        "chamber '{chamber_id}' already has an active session"
                    )));
                }
                return Err(DbError::from(err));
            }
            let id = tx.last_insert_rowid();
            get_session_conn(tx, id)?
                .ok_or_else(|| DbError::Internal(anyhow::anyhow!("inserted session disappeared")))
        })
    }

    /// Atomically check demand (when `require_demand` is true), allocate the
    /// next session row, and claim all past-due TODOs in ONE `BEGIN IMMEDIATE`
    /// transaction so a failed TODO claim can never strand an active session.
    ///
    /// Returns `Ok(None)` when `require_demand == true` and neither a due TODO
    /// nor a pending inbound message exists.
    pub fn start_session_and_claim_todos(
        &self,
        chamber_id: &str,
        trigger_kind: TriggerKind,
        now: NaiveDateTime,
        require_demand: bool,
    ) -> DbResult<Option<(SessionRecord, Vec<TodoRecord>)>> {
        let now_str = now.format(DB_TIMESTAMP_FMT).to_string();
        let started_at = now_timestamp();
        self.write_tx(|tx| {
            let chamber = get_chamber_conn(tx, chamber_id)?
                .ok_or_else(|| DbError::NotFound(format!("chamber '{chamber_id}' not found")))?;
            if chamber.status == ChamberStatus::Archived {
                return Err(DbError::Conflict(
                    "Unarchive the chamber before starting a session".into(),
                ));
            }
            if require_demand {
                let has_inbox: bool = tx.query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM messages
                        WHERE chamber_id = ?1 AND direction = 'in' AND consumed = 0
                     )",
                    [chamber_id],
                    |r| r.get(0),
                )?;
                let has_due_todo: bool = tx.query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM todos
                        WHERE chamber_id = ?1 AND status = 'pending'
                          AND due_at IS NOT NULL AND due_at <= ?2
                     )",
                    params![chamber_id, now_str],
                    |r| r.get(0),
                )?;
                if !has_inbox && !has_due_todo {
                    return Ok(None);
                }
            }

            let max_num: i64 = tx.query_row(
                "SELECT COALESCE(MAX(session_num), 0) FROM sessions WHERE chamber_id = ?1",
                [chamber_id],
                |row| row.get(0),
            )?;
            let next_num = u32::try_from(max_num)
                .ok()
                .and_then(|n| n.checked_add(1))
                .ok_or_else(|| {
                    DbError::StoreFull(format!(
                        "chamber '{chamber_id}' reached maximum session number ({})",
                        u32::MAX
                    ))
                })?;

            let res = tx.execute(
                "INSERT INTO sessions (
                    chamber_id, session_num, trigger_kind, status, pgid, started_at
                 ) VALUES (?1, ?2, ?3, 'running', NULL, ?4)",
                params![
                    chamber_id,
                    i64::from(next_num),
                    trigger_kind.as_str(),
                    started_at
                ],
            );
            if let Err(err) = res {
                if is_unique_violation(&err) {
                    return Err(DbError::Conflict(format!(
                        "chamber '{chamber_id}' already has an active session"
                    )));
                }
                return Err(DbError::from(err));
            }
            let session_id = tx.last_insert_rowid();
            let claimed = claim_due_todos_tx(tx, chamber_id, &now_str, session_id)?;
            let session = get_session_conn(tx, session_id)?.ok_or_else(|| {
                DbError::Internal(anyhow::anyhow!("inserted session disappeared"))
            })?;
            Ok(Some((session, claimed)))
        })
    }

    /// Record the spawned subprocess PGID after process launch (active sessions only).
    pub fn set_session_pgid(&self, session_id: i64, pgid: i64) -> DbResult<()> {
        self.write_tx(|tx| {
            let changed = tx.execute(
                "UPDATE sessions SET pgid = ?1
                 WHERE id = ?2 AND status IN ('running', 'lingering')",
                params![pgid, session_id],
            )?;
            if changed == 0 {
                return Err(DbError::Conflict(format!(
                    "session {session_id} is not active"
                )));
            }
            Ok(())
        })
    }

    /// Clear the recorded subprocess PGID after an attempt exits (so retry
    /// backoff never retains an exited PGID).
    pub fn clear_session_pgid(&self, session_id: i64) -> DbResult<()> {
        self.write_tx(|tx| {
            tx.execute(
                "UPDATE sessions SET pgid = NULL
                 WHERE id = ?1 AND status IN ('running', 'lingering')",
                [session_id],
            )?;
            Ok(())
        })
    }

    /// Transition an active `running` session into `lingering` during a reply window.
    pub fn set_session_lingering(&self, session_id: i64, summary: Option<&str>) -> DbResult<()> {
        self.write_tx(|tx| {
            let changed = tx.execute(
                "UPDATE sessions SET status = 'lingering', summary = ?1
                 WHERE id = ?2 AND status = 'running'",
                params![summary, session_id],
            )?;
            if changed == 0 {
                return Err(DbError::Conflict(format!(
                    "session {session_id} is not running"
                )));
            }
            Ok(())
        })
    }

    /// Re-activate a `lingering` session when follow-up mail wakes it inside
    /// the reply window, clearing the rejected provisional hibernate summary.
    pub fn resume_lingering_session(&self, session_id: i64) -> DbResult<()> {
        self.resume_lingering_session_mode(session_id, true)
    }

    /// Re-activate a `lingering` session with explicit control over whether
    /// the provisional hibernate summary is cleared (`true` on inbox rejection,
    /// `false` on client disconnect / accepted release where the hibernate stands).
    pub fn resume_lingering_session_mode(
        &self,
        session_id: i64,
        clear_summary: bool,
    ) -> DbResult<()> {
        self.write_tx(|tx| {
            let sql = if clear_summary {
                "UPDATE sessions SET status = 'running', summary = NULL
                 WHERE id = ?1 AND status = 'lingering'"
            } else {
                "UPDATE sessions SET status = 'running'
                 WHERE id = ?1 AND status = 'lingering'"
            };
            let changed = tx.execute(sql, [session_id])?;
            if changed == 0 {
                return Err(DbError::Conflict(format!(
                    "session {session_id} is not lingering"
                )));
            }
            Ok(())
        })
    }

    /// Atomically complete a clean session (normal exit / hibernate):
    /// - Refuses if the session still has unanswered claimed inbox messages (Invariant #2).
    /// - Enforces Invariant #1: requires existing visible outbound output, or
    ///   atomically inserts `fallback_if_silent` (refuses silent finalization when `None`).
    /// - Marks all TODOs claimed by `session_id` as `done` in the same transaction.
    pub fn finish_session_clean(
        &self,
        session_id: i64,
        exit_code: Option<i32>,
        summary: Option<&str>,
        fallback_if_silent: Option<&str>,
    ) -> DbResult<SessionRecord> {
        let res = self.finish_session_clean_checked(
            session_id,
            exit_code,
            summary,
            fallback_if_silent,
            false,
            chrono::Local::now().naive_local(),
        )?;
        Ok(res.session)
    }

    /// Atomically complete a clean session, returning the actual committed
    /// fallback message (if inserted) and conditionally stopping/completing
    /// the chamber ONLY if `request_plan_complete` is true AND no unread inbox
    /// mail or due TODO arrived while the worker was exiting.
    pub fn finish_session_clean_checked(
        &self,
        session_id: i64,
        exit_code: Option<i32>,
        summary: Option<&str>,
        fallback_if_silent: Option<&str>,
        request_plan_complete: bool,
        now: NaiveDateTime,
    ) -> DbResult<CleanFinalization> {
        let now_str = now_timestamp();
        let due_cutoff = now.format(DB_TIMESTAMP_FMT).to_string();
        self.write_tx(|tx| {
            let session = require_active_session(tx, session_id)?;
            let (unanswered_mail, _) = has_outstanding_obligations(tx, session_id)?;
            if unanswered_mail {
                return Err(DbError::Conflict(format!(
                    "cannot cleanly complete session {session_id} with unanswered claimed messages"
                )));
            }
            let fallback_message = if !session_sent_outbox_conn(tx, session_id)? {
                let Some(body) = fallback_if_silent else {
                    return Err(DbError::Conflict(format!(
                        "cannot finalize silent session {session_id} with no visible outbound message (Chamber Invariant #1); pass fallback_if_silent or send an outbox message first"
                    )));
                };
                if body.trim().is_empty() {
                    return Err(DbError::Validation(
                        "fallback_if_silent cannot be empty or whitespace-only".into(),
                    ));
                }
                let mut notice = NewMessage::outbound(&session.chamber_id, "cryochamber", body);
                notice.kind = MessageKind::Fallback;
                Some(insert_message_conn(
                    tx,
                    &notice,
                    true,
                    true,
                    Some(session_id),
                    None,
                    None,
                )?)
            } else {
                None
            };
            let _ = complete_claimed_todos_tx(tx, session_id, &now_str)?;
            tx.execute(
                "UPDATE sessions
                 SET status = 'completed', pgid = NULL, exit_code = ?1, summary = ?2, ended_at = ?3
                 WHERE id = ?4 AND status IN ('running', 'lingering')",
                params![exit_code, summary, now_str, session_id],
            )?;

            let mut completed_chamber = false;
            if request_plan_complete {
                let has_inbox: bool = tx.query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM messages
                        WHERE chamber_id = ?1 AND direction = 'in' AND consumed = 0
                     )",
                    [&session.chamber_id],
                    |r| r.get(0),
                )?;
                let has_due_todo: bool = tx.query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM todos
                        WHERE chamber_id = ?1 AND status = 'pending'
                          AND due_at IS NOT NULL AND due_at <= ?2
                     )",
                    params![&session.chamber_id, due_cutoff],
                    |r| r.get(0),
                )?;
                if !has_inbox && !has_due_todo {
                    tx.execute(
                        "UPDATE chambers
                         SET completed = 1, status = 'stopped', updated_at = ?1
                         WHERE id = ?2 AND status = 'running'",
                        params![now_str, &session.chamber_id],
                    )?;
                    completed_chamber = true;
                }
            }

            let updated = get_session_conn(tx, session_id)?
                .ok_or_else(|| DbError::NotFound(format!("session {session_id} not found")))?;
            Ok(CleanFinalization {
                session: updated,
                fallback_message,
                completed_chamber,
            })
        })
    }

    /// Atomically finalize a crashed or cancelled session while upholding all
    /// Four Chamber Invariants in ONE SQLite transaction:
    /// 1. Marks claimed TODOs `done` and creates fresh exponential-backoff retries (Invariants #3/#4).
    /// 2. Answers any unanswered claimed inbound conversations with a `cryochamber` fallback reply (Invariant #2).
    /// 3. If the session produced zero visible outbox messages, posts a `cryochamber` stand-in notice (Invariant #1).
    /// 4. Transitions the session to `crashed` or `cancelled`.
    pub fn finish_session_crash(
        &self,
        session_id: i64,
        status: SessionStatus,
        exit_code: Option<i32>,
        summary: Option<&str>,
        fallback_body: &str,
        now: NaiveDateTime,
    ) -> DbResult<CrashFinalization> {
        if !matches!(status, SessionStatus::Crashed | SessionStatus::Cancelled) {
            return Err(DbError::Validation(
                "finish_session_crash requires Crashed or Cancelled status".into(),
            ));
        }
        if fallback_body.trim().is_empty() {
            return Err(DbError::Validation(
                "fallback_body cannot be empty or whitespace-only".into(),
            ));
        }
        let now_str = now_timestamp();
        self.write_tx(|tx| {
            let session = require_active_session(tx, session_id)?;
            let retry_todos = reschedule_claimed_on_crash_tx(tx, session_id, now, &now_str)?;
            let mut fallback_messages = settle_unanswered_claims_with_fallback_tx(
                tx,
                &session.chamber_id,
                session_id,
                fallback_body,
            )?;

            if !session_sent_outbox_conn(tx, session_id)? {
                let mut notice =
                    NewMessage::outbound(&session.chamber_id, "cryochamber", fallback_body);
                notice.kind = MessageKind::Fallback;
                let msg =
                    insert_message_conn(tx, &notice, true, true, Some(session_id), None, None)?;
                fallback_messages.push(msg);
            }

            tx.execute(
                "UPDATE sessions
                 SET status = ?1, pgid = NULL, exit_code = ?2, summary = COALESCE(?3, summary), ended_at = ?4
                 WHERE id = ?5 AND status IN ('running', 'lingering')",
                params![status.as_str(), exit_code, summary, now_str, session_id],
            )?;

            let updated = get_session_conn(tx, session_id)?
                .ok_or_else(|| DbError::NotFound(format!("session {session_id} not found")))?;
            Ok(CrashFinalization {
                session: updated,
                retry_todos,
                fallback_messages,
            })
        })
    }

    /// Finalize an active session that already satisfies Invariants #1–#3 (has
    /// posted at least one visible outbox message, zero unanswered inbox
    /// obligations, and zero still-claimed TODOs). Refuses silent or stranded
    /// finalization (use [`Self::finish_session_clean`] or [`Self::finish_session_crash`]).
    pub fn finish_session(
        &self,
        session_id: i64,
        status: SessionStatus,
        exit_code: Option<i32>,
        summary: Option<&str>,
    ) -> DbResult<SessionRecord> {
        if matches!(status, SessionStatus::Running | SessionStatus::Lingering) {
            return Err(DbError::Validation(
                "finish_session requires a terminal status".into(),
            ));
        }
        let now = now_timestamp();
        self.write_tx(|tx| {
            let _ = require_active_session(tx, session_id)?;
            let (unanswered_mail, claimed_todos) = has_outstanding_obligations(tx, session_id)?;
            if unanswered_mail || claimed_todos {
                return Err(DbError::Conflict(format!(
                    "cannot finalize session {session_id} while obligations remain (unanswered_mail={unanswered_mail}, claimed_todos={claimed_todos}); use finish_session_clean or finish_session_crash"
                )));
            }
            if !session_sent_outbox_conn(tx, session_id)? {
                return Err(DbError::Conflict(format!(
                    "cannot finalize silent session {session_id} with no visible outbound message (Chamber Invariant #1); use finish_session_clean or finish_session_crash"
                )));
            }
            tx.execute(
                "UPDATE sessions
                 SET status = ?1, exit_code = ?2, summary = COALESCE(?3, summary), ended_at = ?4
                 WHERE id = ?5 AND status IN ('running', 'lingering')",
                params![status.as_str(), exit_code, summary, now, session_id],
            )?;
            get_session_conn(tx, session_id)?
                .ok_or_else(|| DbError::NotFound(format!("session {session_id} not found")))
        })
    }

    /// Return all `running` or `lingering` sessions across all chambers for startup crash recovery.
    pub fn list_active_sessions(&self) -> DbResult<Vec<SessionRecord>> {
        self.read(|conn| {
            let sql = format!(
                "SELECT {SESSION_COLUMNS} FROM sessions
                 WHERE status IN ('running', 'lingering')
                 ORDER BY id ASC"
            );
            query_vec(conn, &sql, [], decode_session)
        })
    }

    /// Return the most recent session for `chamber_id`.
    pub fn latest_session(&self, chamber_id: &str) -> DbResult<Option<SessionRecord>> {
        self.read(|conn| {
            let sql = format!(
                "SELECT {SESSION_COLUMNS} FROM sessions
                 WHERE chamber_id = ?1
                 ORDER BY session_num DESC
                 LIMIT 1"
            );
            Ok(conn
                .query_row(&sql, [chamber_id], decode_session)
                .optional()?)
        })
    }

    /// Return recent sessions for a chamber (newest first), used by status & daily digests.
    pub fn list_recent_sessions(
        &self,
        chamber_id: &str,
        limit: usize,
    ) -> DbResult<Vec<SessionRecord>> {
        self.read(|conn| {
            let sql = format!(
                "SELECT {SESSION_COLUMNS} FROM sessions
                 WHERE chamber_id = ?1
                 ORDER BY session_num DESC
                 LIMIT ?2"
            );
            query_vec(
                conn,
                &sql,
                params![chamber_id, limit as i64],
                decode_session,
            )
        })
    }
}
