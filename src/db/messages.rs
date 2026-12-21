//! Room messages, conversation claiming, and Invariant #2 reply tracking.

use std::collections::BTreeMap;

use chrono::NaiveDateTime;
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};

use crate::db::sessions::require_active_session_for_chamber;
use crate::db::{
    decode_enum_col, decode_json_col, now_timestamp, query_vec, Db, DbError, DbResult,
    DB_TIMESTAMP_FMT,
};
use crate::socket::DialogFilter;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageDirection {
    In,
    Out,
}

impl MessageDirection {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::In => "in",
            Self::Out => "out",
        }
    }

    pub fn parse(raw: &str) -> DbResult<Self> {
        match raw {
            "in" => Ok(Self::In),
            "out" => Ok(Self::Out),
            other => Err(DbError::Internal(anyhow::anyhow!(
                "invalid message direction in DB: '{other}'"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageKind {
    Chat,
    CallSummary,
    CallRequest,
    Fallback,
    Notice,
}

impl MessageKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::CallSummary => "call_summary",
            Self::CallRequest => "call_request",
            Self::Fallback => "fallback",
            Self::Notice => "notice",
        }
    }

    pub fn parse(raw: &str) -> DbResult<Self> {
        match raw {
            "chat" => Ok(Self::Chat),
            "call_summary" => Ok(Self::CallSummary),
            "call_request" => Ok(Self::CallRequest),
            "fallback" => Ok(Self::Fallback),
            "notice" => Ok(Self::Notice),
            other => Err(DbError::Internal(anyhow::anyhow!(
                "invalid message kind in DB: '{other}'"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageRecord {
    pub id: String,
    pub chamber_id: String,
    pub direction: MessageDirection,
    pub thread_id: Option<String>,
    pub legacy_filename: Option<String>,
    pub from_name: String,
    pub subject: String,
    pub body: String,
    pub kind: MessageKind,
    pub is_question: bool,
    pub delivery_failed: bool,
    pub metadata: BTreeMap<String, String>,
    pub attachments: Vec<String>,
    pub consumed: bool,
    pub replied: bool,
    pub claimed_session_id: Option<i64>,
    pub replied_by_msg_id: Option<String>,
    pub read_at: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone)]
pub struct NewMessage {
    pub id: Option<String>,
    pub chamber_id: String,
    pub direction: MessageDirection,
    pub thread_id: Option<String>,
    pub legacy_filename: Option<String>,
    pub from_name: String,
    pub subject: String,
    pub body: String,
    pub kind: MessageKind,
    pub is_question: bool,
    pub delivery_failed: bool,
    pub metadata: BTreeMap<String, String>,
    pub attachments: Vec<String>,
    pub created_at: Option<String>,
}

impl NewMessage {
    pub fn inbound(
        chamber_id: impl Into<String>,
        from_name: impl Into<String>,
        body: impl Into<String>,
    ) -> Self {
        Self {
            id: None,
            chamber_id: chamber_id.into(),
            direction: MessageDirection::In,
            thread_id: None,
            legacy_filename: None,
            from_name: from_name.into(),
            subject: String::new(),
            body: body.into(),
            kind: MessageKind::Chat,
            is_question: false,
            delivery_failed: false,
            metadata: BTreeMap::new(),
            attachments: Vec::new(),
            created_at: None,
        }
    }

    pub fn outbound(
        chamber_id: impl Into<String>,
        from_name: impl Into<String>,
        body: impl Into<String>,
    ) -> Self {
        Self {
            id: None,
            chamber_id: chamber_id.into(),
            direction: MessageDirection::Out,
            thread_id: None,
            legacy_filename: None,
            from_name: from_name.into(),
            subject: String::new(),
            body: body.into(),
            kind: MessageKind::Chat,
            is_question: false,
            delivery_failed: false,
            metadata: BTreeMap::new(),
            attachments: Vec::new(),
            created_at: None,
        }
    }
}

/// One newly claimed batch returned by `cryo-agent receive` / `dialog`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimedConversation {
    pub thread_id: Option<String>,
    pub messages: Vec<MessageRecord>,
}

const MESSAGE_COLUMNS: &str = "id, chamber_id, direction, thread_id, legacy_filename, from_name, \
    subject, body, kind, is_question, delivery_failed, metadata_json, attachments_json, consumed, \
    replied, claimed_session_id, replied_by_msg_id, read_at, created_at";

fn decode_message(row: &Row<'_>) -> rusqlite::Result<MessageRecord> {
    let is_q: i64 = row.get(9)?;
    let failed_i: i64 = row.get(10)?;
    let consumed_i: i64 = row.get(13)?;
    let replied_i: i64 = row.get(14)?;

    Ok(MessageRecord {
        id: row.get(0)?,
        chamber_id: row.get(1)?,
        direction: decode_enum_col(row, 2, MessageDirection::parse)?,
        thread_id: row.get(3)?,
        legacy_filename: row.get(4)?,
        from_name: row.get(5)?,
        subject: row.get(6)?,
        body: row.get(7)?,
        kind: decode_enum_col(row, 8, MessageKind::parse)?,
        is_question: is_q != 0,
        delivery_failed: failed_i != 0,
        metadata: decode_json_col(row, 11)?,
        attachments: decode_json_col(row, 12)?,
        consumed: consumed_i != 0,
        replied: replied_i != 0,
        claimed_session_id: row.get(15)?,
        replied_by_msg_id: row.get(16)?,
        read_at: row.get(17)?,
        created_at: row.get(18)?,
    })
}

/// Generate a monotonic, lexicographically sortable message ID (`msg-<ms_hex12>-<seq_hex6>-<rand_hex6>`)
/// so `(created_at, id)` sorting on the Console matches SQLite insertion order identically.
pub(crate) fn new_message_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let seq = SEQ.fetch_add(1, Ordering::Relaxed) & 0xFF_FFFF;
    let rand_tail = &uuid::Uuid::new_v4().simple().to_string()[..6];
    format!("msg-{ms:012x}-{seq:06x}-{rand_tail}")
}

/// Normalize `--since` timestamp inputs (ISO8601 `T`, space separator, minute
/// precision, or date-only) to canonical `%Y-%m-%dT%H:%M:%S` so lexical
/// SQLite comparisons are always exact.
pub fn normalize_since_timestamp(raw: &str) -> DbResult<String> {
    let s = raw.trim();
    for fmt in [
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%d %H:%M",
    ] {
        if let Ok(dt) = NaiveDateTime::parse_from_str(s, fmt) {
            return Ok(dt.format(DB_TIMESTAMP_FMT).to_string());
        }
    }
    if let Ok(date) = chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        let dt = date.and_hms_opt(0, 0, 0).unwrap();
        return Ok(dt.format(DB_TIMESTAMP_FMT).to_string());
    }
    Err(DbError::Validation(format!(
        "invalid --since timestamp '{raw}' (expected ISO8601 like 2026-12-21T10:00:00 or 2026-12-21)"
    )))
}

fn is_valid_attachment_ref(raw: &str) -> bool {
    let trimmed = raw.trim();
    !trimmed.is_empty()
        && !raw.contains(['\0', '\r', '\n', '/', '\\'])
        && trimmed != "."
        && trimmed != ".."
}

fn validate_attachments(attachments: &[String]) -> DbResult<()> {
    for att in attachments {
        if !is_valid_attachment_ref(att) {
            return Err(DbError::Validation(format!(
                "invalid attachment reference '{att}'"
            )));
        }
    }
    Ok(())
}

fn require_meaningful_outbound_content(msg: &NewMessage) -> DbResult<()> {
    if msg.delivery_failed {
        return Err(DbError::Validation(
            "cannot submit a failed delivery through session reply or status API".into(),
        ));
    }
    validate_attachments(&msg.attachments)?;
    if msg.body.trim().is_empty() && msg.attachments.is_empty() {
        return Err(DbError::Validation(
            "outbound message cannot be empty or whitespace-only without valid attachments".into(),
        ));
    }
    Ok(())
}

/// Centralized session conversation context lookup shared by `messages` and `call_requests`.
/// Preserves the session's active conversation thread even after the first reply
/// discharges the inbox obligation, until a subsequent `claim_next_conversation` replaces it.
pub(crate) fn session_active_thread_conn(
    conn: &Connection,
    session_id: i64,
) -> DbResult<Option<String>> {
    conn.query_row(
        "SELECT active_thread_id FROM sessions WHERE id = ?1",
        [session_id],
        |r| r.get::<_, Option<String>>(0),
    )
    .optional()
    .map(Option::flatten)
    .map_err(DbError::from)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn insert_message_conn(
    conn: &Connection,
    msg: &NewMessage,
    consumed: bool,
    replied: bool,
    claimed_session_id: Option<i64>,
    replied_by_msg_id: Option<&str>,
    read_at: Option<&str>,
) -> DbResult<MessageRecord> {
    let id = msg.id.clone().unwrap_or_else(new_message_id);
    let created_at = msg.created_at.clone().unwrap_or_else(now_timestamp);
    let meta_json = serde_json::to_string(&msg.metadata)
        .map_err(|e| DbError::Internal(anyhow::Error::new(e)))?;
    let att_json = serde_json::to_string(&msg.attachments)
        .map_err(|e| DbError::Internal(anyhow::Error::new(e)))?;

    conn.execute(
        "INSERT INTO messages (
            id, chamber_id, direction, thread_id, legacy_filename, from_name, subject, body,
            kind, is_question, delivery_failed, metadata_json, attachments_json, consumed, replied,
            claimed_session_id, replied_by_msg_id, read_at, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)",
        params![
            id,
            msg.chamber_id,
            msg.direction.as_str(),
            msg.thread_id,
            msg.legacy_filename,
            msg.from_name,
            msg.subject,
            msg.body,
            msg.kind.as_str(),
            i64::from(msg.is_question),
            i64::from(msg.delivery_failed),
            meta_json,
            att_json,
            i64::from(consumed),
            i64::from(replied),
            claimed_session_id,
            replied_by_msg_id,
            read_at,
            created_at,
        ],
    )?;

    let sql = format!("SELECT {MESSAGE_COLUMNS} FROM messages WHERE id = ?1");
    conn.query_row(&sql, [&id], decode_message)
        .map_err(DbError::from)
}

pub(crate) fn session_sent_outbox_conn(conn: &Connection, session_id: i64) -> DbResult<bool> {
    // Evaluate meaningful content in Rust rather than SQLite's ASCII-space-only
    // `TRIM()` so tabs, newlines, Unicode whitespace, and blank attachment entries
    // can never satisfy Chamber Invariant #1.
    let rows: Vec<(String, Vec<String>)> = query_vec(
        conn,
        "SELECT body, attachments_json FROM messages
         WHERE direction = 'out'
           AND claimed_session_id = ?1
           AND delivery_failed = 0",
        [session_id],
        |row| Ok((row.get(0)?, decode_json_col(row, 1)?)),
    )?;
    Ok(rows.iter().any(|(body, attachments)| {
        !body.trim().is_empty() || attachments.iter().any(|a| is_valid_attachment_ref(a))
    }))
}

/// Settle every distinct unanswered claimed conversation owned by `session_id`
/// with a `cryochamber` fallback reply preserving each conversation's `thread_id`.
pub(crate) fn settle_unanswered_claims_with_fallback_tx(
    conn: &Connection,
    chamber_id: &str,
    session_id: i64,
    fallback_body: &str,
) -> DbResult<Vec<MessageRecord>> {
    let distinct_threads: Vec<Option<String>> = query_vec(
        conn,
        "SELECT DISTINCT thread_id FROM messages
         WHERE chamber_id = ?1
           AND direction = 'in'
           AND claimed_session_id = ?2
           AND replied = 0
         ORDER BY thread_id ASC",
        params![chamber_id, session_id],
        |r| r.get(0),
    )?;
    let mut fallbacks = Vec::with_capacity(distinct_threads.len());
    for tid in distinct_threads {
        let mut notice = NewMessage::outbound(chamber_id, "cryochamber", fallback_body);
        notice.kind = MessageKind::Fallback;
        notice.thread_id = tid.clone();
        let out = insert_message_conn(conn, &notice, true, true, Some(session_id), None, None)?;
        conn.execute(
            "UPDATE messages
             SET replied = 1, replied_by_msg_id = ?1
             WHERE chamber_id = ?2
               AND direction = 'in'
               AND claimed_session_id = ?3
               AND replied = 0
               AND thread_id IS ?4",
            params![out.id, chamber_id, session_id, tid],
        )?;
        fallbacks.push(out);
    }
    Ok(fallbacks)
}

impl Db {
    /// Insert an inbound or outbound message (not attached to a session obligation).
    pub fn insert_message(&self, msg: &NewMessage) -> DbResult<MessageRecord> {
        let is_out = msg.direction == MessageDirection::Out;
        self.write_tx(|tx| insert_message_conn(tx, msg, is_out, is_out, None, None, None))
    }

    /// Insert an outbound message attributed to `session_id` (counts toward
    /// Invariant #1 visible output) WITHOUT discharging any pending inbox reply
    /// obligation (used for `call_request` cards and non-reply status notices).
    pub fn send_outbox_status(
        &self,
        mut msg: NewMessage,
        session_id: i64,
    ) -> DbResult<MessageRecord> {
        msg.direction = MessageDirection::Out;
        require_meaningful_outbound_content(&msg)?;
        self.write_tx(|tx| {
            require_active_session_for_chamber(tx, &msg.chamber_id, session_id)?;
            insert_message_conn(tx, &msg, true, true, Some(session_id), None, None)
        })
    }

    /// True if `chamber_id` has at least one unconsumed inbound message waiting.
    pub fn has_pending_inbox(&self, chamber_id: &str) -> DbResult<bool> {
        self.read(|conn| {
            let pending: bool = conn.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM messages
                    WHERE chamber_id = ?1 AND direction = 'in' AND consumed = 0
                 )",
                [chamber_id],
                |row| row.get(0),
            )?;
            Ok(pending)
        })
    }

    /// Return the highest SQLite `rowid` among unconsumed inbound messages in
    /// `chamber_id` (`None` when inbox is empty). Used to distinguish genuinely
    /// new inbound arrivals from stale wake permits during crash backoff.
    pub fn latest_pending_inbox_rowid(&self, chamber_id: &str) -> DbResult<Option<i64>> {
        self.read(|conn| {
            let max_id: Option<i64> = conn
                .query_row(
                    "SELECT MAX(rowid) FROM messages
                     WHERE chamber_id = ?1 AND direction = 'in' AND consumed = 0",
                    [chamber_id],
                    |row| row.get(0),
                )
                .optional()?
                .flatten();
            Ok(max_id)
        })
    }

    /// Atomically claim the next unconsumed inbound conversation for `session_id`,
    /// returning **only the newly claimed messages** (never re-delivering messages
    /// already claimed earlier in the same conversation).
    ///
    /// Preserves Cryochamber's conversation grouping and unread-parent ordering:
    /// - Validates `session_id` is active and belongs to `chamber_id`.
    /// - If `session_id` already holds an unreplied conversation `T`:
    ///   - Claims and returns any *newly arrived* unconsumed messages in `T`.
    ///   - Blocks claiming any *other* conversation until `T` is answered.
    /// - Otherwise picks the oldest unconsumed message (delivering an unconsumed
    ///   parent batch first if a threaded reply's parent is still pending).
    pub fn claim_next_conversation(
        &self,
        chamber_id: &str,
        session_id: i64,
    ) -> DbResult<Option<ClaimedConversation>> {
        self.write_tx(|tx| {
            require_active_session_for_chamber(tx, chamber_id, session_id)?;

            let active_claim_thread: Option<Option<String>> = tx
                .query_row(
                    "SELECT thread_id FROM messages
                     WHERE chamber_id = ?1
                       AND direction = 'in'
                       AND claimed_session_id = ?2
                       AND replied = 0
                     ORDER BY created_at ASC, rowid ASC
                     LIMIT 1",
                    params![chamber_id, session_id],
                    |row| row.get(0),
                )
                .optional()?;

            let target_thread: Option<String> = if let Some(existing_tid) = active_claim_thread {
                existing_tid
            } else {
                let first: Option<(String, Option<String>)> = tx
                    .query_row(
                        "SELECT id, thread_id FROM messages
                         WHERE chamber_id = ?1 AND direction = 'in' AND consumed = 0
                         ORDER BY created_at ASC, rowid ASC
                         LIMIT 1",
                        [chamber_id],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?;
                let Some((_first_id, mut tid)) = first else {
                    return Ok(None);
                };

                // Unread-parent ordering rule: if the oldest pending message is a
                // threaded follow-up whose parent message is ALSO pending, claim
                // the parent's conversation first.
                if let Some(ref thread_ref) = tid {
                    let parent_pending: Option<Option<String>> = tx
                        .query_row(
                            "SELECT thread_id FROM messages
                             WHERE chamber_id = ?1 AND direction = 'in' AND consumed = 0
                               AND (id = ?2 OR legacy_filename = ?2)
                             LIMIT 1",
                            params![chamber_id, thread_ref],
                            |r| r.get(0),
                        )
                        .optional()?;
                    if let Some(parent_tid) = parent_pending {
                        tid = parent_tid;
                    }
                }
                tid
            };

            // Select ONLY newly unconsumed messages in `target_thread` (NULL-safe `IS`).
            let select_sql = format!(
                "SELECT {MESSAGE_COLUMNS} FROM messages
                 WHERE chamber_id = ?1
                   AND direction = 'in'
                   AND consumed = 0
                   AND thread_id IS ?2
                 ORDER BY created_at ASC, rowid ASC"
            );
            let mut newly_claimed = query_vec(
                tx,
                &select_sql,
                params![chamber_id, target_thread],
                decode_message,
            )?;
            if newly_claimed.is_empty() {
                return Ok(None);
            }

            // Set-based atomic UPDATE marks exactly those unconsumed rows claimed
            // and records the session's active conversation thread until replaced.
            tx.execute(
                "UPDATE messages
                 SET consumed = 1, claimed_session_id = ?1
                 WHERE chamber_id = ?2
                   AND direction = 'in'
                   AND consumed = 0
                   AND thread_id IS ?3",
                params![session_id, chamber_id, target_thread],
            )?;
            tx.execute(
                "UPDATE sessions SET active_thread_id = ?1 WHERE id = ?2",
                params![target_thread, session_id],
            )?;

            for msg in &mut newly_claimed {
                msg.consumed = true;
                msg.claimed_session_id = Some(session_id);
            }

            Ok(Some(ClaimedConversation {
                thread_id: target_thread,
                messages: newly_claimed,
            }))
        })
    }

    /// Return all inbound messages claimed by `session_id` that have not yet
    /// received an outbox reply (Invariant #2 check).
    pub fn unanswered_claimed_messages(&self, session_id: i64) -> DbResult<Vec<MessageRecord>> {
        self.read(|conn| {
            let sql = format!(
                "SELECT {MESSAGE_COLUMNS} FROM messages
                 WHERE direction = 'in'
                   AND claimed_session_id = ?1
                   AND replied = 0
                 ORDER BY created_at ASC, rowid ASC"
            );
            query_vec(conn, &sql, [session_id], decode_message)
        })
    }

    /// Atomically insert an outbound reply from `session_id` (inheriting the
    /// active claimed conversation's `thread_id` if omitted, rejecting a
    /// conflicting explicit `thread_id`) and mark that conversation replied.
    pub fn send_outbox_reply(
        &self,
        mut msg: NewMessage,
        session_id: i64,
    ) -> DbResult<MessageRecord> {
        msg.direction = MessageDirection::Out;
        require_meaningful_outbound_content(&msg)?;
        self.write_tx(|tx| {
            require_active_session_for_chamber(tx, &msg.chamber_id, session_id)?;

            let pending_thread: Option<Option<String>> = tx
                .query_row(
                    "SELECT thread_id FROM messages
                     WHERE chamber_id = ?1
                       AND direction = 'in'
                       AND claimed_session_id = ?2
                       AND replied = 0
                     ORDER BY created_at ASC, rowid ASC
                     LIMIT 1",
                    params![msg.chamber_id, session_id],
                    |row| row.get(0),
                )
                .optional()?;

            if let Some(ref active_tid) = pending_thread {
                match (&msg.thread_id, active_tid) {
                    (None, Some(tid)) => msg.thread_id = Some(tid.clone()),
                    (Some(explicit), Some(tid)) if explicit != tid => {
                        return Err(DbError::Conflict(format!(
                            "reply thread_id '{explicit}' does not match active claimed thread '{tid}'"
                        )));
                    }
                    (Some(explicit), None) => {
                        return Err(DbError::Conflict(format!(
                            "reply specifies thread_id '{explicit}' while active claimed conversation is unthreaded"
                        )));
                    }
                    _ => {}
                }
            } else if msg.thread_id.is_none() {
                msg.thread_id = session_active_thread_conn(tx, session_id)?;
            }

            let out = insert_message_conn(tx, &msg, true, true, Some(session_id), None, None)?;

            if let Some(active_tid) = pending_thread {
                tx.execute(
                    "UPDATE messages
                     SET replied = 1, replied_by_msg_id = ?1
                     WHERE chamber_id = ?2
                       AND direction = 'in'
                       AND claimed_session_id = ?3
                       AND replied = 0
                       AND thread_id IS ?4",
                    params![out.id, msg.chamber_id, session_id, active_tid],
                )?;
            }

            Ok(out)
        })
    }

    /// True if `session_id` has posted at least one visible outbox message
    /// (Invariant #1 check on session end; uses `idx_messages_session_out`).
    pub fn session_sent_outbox(&self, session_id: i64) -> DbResult<bool> {
        self.read(|conn| session_sent_outbox_conn(conn, session_id))
    }

    /// Insert a message ONLY if `chamber_id` still exists at `expected_generation`
    /// inside ONE `BEGIN IMMEDIATE` transaction (preventing stale voice writes
    /// after a chamber reset or delete).
    pub fn insert_message_if_generation(
        &self,
        msg: &NewMessage,
        expected_generation: u64,
    ) -> DbResult<MessageRecord> {
        let consumed = msg.direction == MessageDirection::Out;
        let replied = msg.direction == MessageDirection::Out;
        self.write_tx(|tx| {
            let gen: Option<i64> = tx
                .query_row(
                    "SELECT generation FROM chambers WHERE id = ?1",
                    [&msg.chamber_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(live_gen) = gen else {
                return Err(DbError::NotFound(format!(
                    "chamber '{}' no longer exists",
                    msg.chamber_id
                )));
            };
            if live_gen as u64 != expected_generation {
                return Err(DbError::Conflict(format!(
                    "chamber '{}' was reset (generation {live_gen} != {expected_generation})",
                    msg.chamber_id
                )));
            }
            insert_message_conn(tx, msg, consumed, replied, None, None, None)
        })
    }

    /// Atomically persist a `call_summary` outbox message ONLY if `chamber_id`
    /// still matches `expected_generation` AND no summary for `call_id` already
    /// exists (idempotent on `call_id` inside ONE `BEGIN IMMEDIATE` transaction).
    /// Returns `(record, newly_inserted)`.
    pub fn insert_call_summary_if_generation(
        &self,
        msg: &NewMessage,
        call_id: &str,
        expected_generation: u64,
    ) -> DbResult<(MessageRecord, bool)> {
        self.write_tx(|tx| {
            let gen: Option<i64> = tx
                .query_row(
                    "SELECT generation FROM chambers WHERE id = ?1",
                    [&msg.chamber_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(live_gen) = gen else {
                return Err(DbError::NotFound(format!(
                    "chamber '{}' no longer exists",
                    msg.chamber_id
                )));
            };
            if live_gen as u64 != expected_generation {
                return Err(DbError::Conflict(format!(
                    "chamber '{}' was reset (generation {live_gen} != {expected_generation})",
                    msg.chamber_id
                )));
            }
            let existing_sql = format!(
                "SELECT {MESSAGE_COLUMNS} FROM messages
                 WHERE chamber_id = ?1
                   AND kind = 'call_summary'
                   AND json_extract(metadata_json, '$.call_id') = ?2
                 LIMIT 1"
            );
            if let Some(existing) = tx
                .query_row(
                    &existing_sql,
                    params![msg.chamber_id, call_id],
                    decode_message,
                )
                .optional()?
            {
                return Ok((existing, false));
            }
            let created = insert_message_conn(tx, msg, true, true, None, None, None)?;
            Ok((created, true))
        })
    }

    /// Fetch one message by chamber + primary ID.
    pub fn get_message(
        &self,
        chamber_id: &str,
        message_id: &str,
    ) -> DbResult<Option<MessageRecord>> {
        self.read(|conn| {
            let sql = format!(
                "SELECT {MESSAGE_COLUMNS} FROM messages
                 WHERE chamber_id = ?1 AND id = ?2
                 LIMIT 1"
            );
            Ok(conn
                .query_row(&sql, params![chamber_id, message_id], decode_message)
                .optional()?)
        })
    }

    /// List room messages chronologically (optionally capped to the most recent `limit`).
    pub fn list_messages(
        &self,
        chamber_id: &str,
        limit: Option<usize>,
    ) -> DbResult<Vec<MessageRecord>> {
        self.read(|conn| {
            let filter = match limit {
                Some(n) => DialogFilter::LastN { count: n as u32 },
                None => DialogFilter::All,
            };
            query_messages_filtered(conn, chamber_id, false, None, &filter, None)
        })
    }

    /// Keyset-paginated chronological message page matching v1 `GET /messages?limit=&before=`.
    ///
    /// `before` is a `message_id` cursor returned in the previous page's `next`.
    /// Returns `(chronological_messages, next_before_cursor)`.
    pub fn list_messages_page(
        &self,
        chamber_id: &str,
        before: Option<&str>,
        limit: usize,
        exclude_call_requests: bool,
    ) -> DbResult<(Vec<MessageRecord>, Option<String>)> {
        if !(1..=100).contains(&limit) {
            return Err(DbError::Validation(
                "limit must be between 1 and 100".into(),
            ));
        }
        self.read(|conn| {
            let cursor: Option<(String, String)> = match before {
                Some(before_id) => {
                    let row = conn
                        .query_row(
                            "SELECT created_at, id FROM messages
                             WHERE chamber_id = ?1 AND id = ?2
                             LIMIT 1",
                            params![chamber_id, before_id],
                            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                        )
                        .optional()?;
                    if row.is_none() {
                        return Ok((Vec::new(), None));
                    }
                    row
                }
                None => None,
            };

            let kind_clause = if exclude_call_requests {
                "AND kind != 'call_request'"
            } else {
                ""
            };
            let fetch_limit = (limit as i64) + 1;
            let mut rows = match cursor {
                Some((ref ts, ref cid)) => {
                    let sql = format!(
                        "SELECT {MESSAGE_COLUMNS} FROM messages
                         WHERE chamber_id = ?1
                           {kind_clause}
                           AND (created_at < ?2 OR (created_at = ?2 AND id < ?3))
                         ORDER BY created_at DESC, id DESC
                         LIMIT ?4"
                    );
                    query_vec(
                        conn,
                        &sql,
                        params![chamber_id, ts, cid, fetch_limit],
                        decode_message,
                    )?
                }
                None => {
                    let sql = format!(
                        "SELECT {MESSAGE_COLUMNS} FROM messages
                         WHERE chamber_id = ?1
                           {kind_clause}
                         ORDER BY created_at DESC, id DESC
                         LIMIT ?2"
                    );
                    query_vec(conn, &sql, params![chamber_id, fetch_limit], decode_message)?
                }
            };

            let has_more = rows.len() > limit;
            if has_more {
                rows.truncate(limit);
            }
            rows.reverse();
            let next = if has_more {
                rows.first().map(|m| m.id.clone())
            } else {
                None
            };
            Ok((rows, next))
        })
    }

    /// Fetch historical conversation messages matching `cryo-agent dialog`'s
    /// [`DialogFilter`]. Strictly excludes unconsumed pending inbox messages
    /// (`direction = 'out' OR consumed = 1`) and includes the thread root parent
    /// when scoped to a `thread_id`.
    pub fn list_dialog(
        &self,
        chamber_id: &str,
        thread_id: Option<&str>,
        filter: &DialogFilter,
    ) -> DbResult<Vec<MessageRecord>> {
        let normalized_since = match filter {
            DialogFilter::Since { iso } => Some(normalize_since_timestamp(iso)?),
            _ => None,
        };
        self.read(|conn| {
            query_messages_filtered(
                conn,
                chamber_id,
                true,
                thread_id,
                filter,
                normalized_since.as_deref(),
            )
        })
    }

    /// Mark all unread outbound messages in `chamber_id` as read by the owner.
    pub fn mark_outbox_read(&self, chamber_id: &str) -> DbResult<u64> {
        let now = now_timestamp();
        self.write_tx(|tx| {
            let changed = tx.execute(
                "UPDATE messages SET read_at = ?1
                 WHERE chamber_id = ?2 AND direction = 'out' AND read_at IS NULL",
                params![now, chamber_id],
            )?;
            Ok(changed as u64)
        })
    }

    /// Atomically fetch up to `limit` chronological messages and mark ONLY the
    /// returned unread outbound messages as read in the same transaction.
    pub fn list_messages_and_mark_read(
        &self,
        chamber_id: &str,
        limit: Option<usize>,
    ) -> DbResult<Vec<MessageRecord>> {
        let now = now_timestamp();
        let filter = match limit {
            Some(n) => DialogFilter::LastN { count: n as u32 },
            None => DialogFilter::All,
        };
        self.write_tx(|tx| {
            let mut rows = query_messages_filtered(tx, chamber_id, false, None, &filter, None)?;
            for msg in &mut rows {
                if msg.direction == MessageDirection::Out && msg.read_at.is_none() {
                    tx.execute(
                        "UPDATE messages SET read_at = ?1
                         WHERE id = ?2 AND chamber_id = ?3 AND read_at IS NULL",
                        params![now, msg.id, chamber_id],
                    )?;
                    msg.read_at = Some(now.clone());
                }
            }
            Ok(rows)
        })
    }
}

/// Shared filtered query builder powering both [`Db::list_messages`] and [`Db::list_dialog`].
fn query_messages_filtered(
    conn: &Connection,
    chamber_id: &str,
    historical_only: bool,
    thread_id: Option<&str>,
    filter: &DialogFilter,
    normalized_since: Option<&str>,
) -> DbResult<Vec<MessageRecord>> {
    // Resolve a legacy thread alias (e.g. `outbox/old.md`) to its chamber-local
    // canonical message ID BEFORE applying dialog visibility filters, so follow-ups
    // whose root had `delivery_failed = 1` still resolve via the legacy alias!
    let resolved_thread_id: Option<String> = match thread_id {
        Some(raw_tid) => {
            let canonical: Option<String> = conn
                .query_row(
                    "SELECT id FROM messages
                     WHERE chamber_id = ?1 AND (id = ?2 OR legacy_filename = ?2)
                     ORDER BY created_at ASC, rowid ASC
                     LIMIT 1",
                    params![chamber_id, raw_tid],
                    |r| r.get(0),
                )
                .optional()?;
            Some(canonical.unwrap_or_else(|| raw_tid.to_string()))
        }
        None => None,
    };

    let hist_clause = if historical_only {
        "AND delivery_failed = 0 AND (direction = 'out' OR consumed = 1)"
    } else {
        ""
    };
    let common_where = format!(
        "chamber_id = ?1
         {hist_clause}
         AND (?2 IS NULL OR thread_id = ?2 OR id = ?2 OR legacy_filename = ?2
              OR thread_id = ?3 OR id = ?3 OR legacy_filename = ?3)
         AND (?4 IS NULL OR created_at >= ?4)"
    );

    match filter {
        DialogFilter::LastN { count } => {
            let sql = format!(
                "SELECT {MESSAGE_COLUMNS} FROM (
                    SELECT rowid AS _rid, {MESSAGE_COLUMNS} FROM messages
                    WHERE {common_where}
                    ORDER BY created_at DESC, rowid DESC
                    LIMIT ?5
                 ) ORDER BY created_at ASC, _rid ASC"
            );
            query_vec(
                conn,
                &sql,
                params![
                    chamber_id,
                    resolved_thread_id.as_deref(),
                    thread_id,
                    normalized_since,
                    i64::from(*count)
                ],
                decode_message,
            )
        }
        DialogFilter::All | DialogFilter::Since { .. } => {
            let sql = format!(
                "SELECT {MESSAGE_COLUMNS} FROM messages
                 WHERE {common_where}
                 ORDER BY created_at ASC, rowid ASC"
            );
            query_vec(
                conn,
                &sql,
                params![
                    chamber_id,
                    resolved_thread_id.as_deref(),
                    thread_id,
                    normalized_since
                ],
                decode_message,
            )
        }
    }
}
