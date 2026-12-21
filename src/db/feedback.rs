//! Visitor feedback repository with single-transaction TODO promotion and
//! atomic live-token verification.

use chrono::NaiveDateTime;
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};

use crate::db::todos::{insert_todo_conn, TodoRecord};
use crate::db::{decode_enum_col, now_timestamp, query_vec, Db, DbError, DbResult};
use crate::feedback::{
    validate_feedback_text, FeedbackSource, FeedbackStatus, MAX_FEEDBACK_AUTHOR_CHARS,
    MAX_FEEDBACK_ITEMS,
};

const DEFAULT_PROMOTE_AT: &str = "+1 hours";
const MAX_PROMOTED_TODO_CHARS: usize = 500;

/// Canonical idempotency `op_id` used when promoting feedback `fb_id` to a TODO.
/// Matches v1's `feedback-promote-{id}` prefix so interrupted v1 promotions
/// reconcile 1:1 during v1 → v2 migration.
pub fn promotion_todo_op_id(fb_id: &str) -> String {
    format!("feedback-promote-{fb_id}")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedbackRecord {
    pub id: String,
    pub chamber_id: String,
    pub author: String,
    pub text: String,
    pub source: FeedbackSource,
    pub status: FeedbackStatus,
    pub call_id: Option<String>,
    pub op_id: Option<String>,
    pub promoted_todo_seq: Option<u32>,
    pub promoted_todo_id: Option<i64>,
    pub created_at: String,
    pub resolved_at: Option<String>,
}

const FEEDBACK_COLUMNS: &str = "id, chamber_id, author, text, source, status, call_id, op_id, \
    promoted_todo_seq, promoted_todo_id, created_at, resolved_at";

fn parse_source(raw: &str) -> DbResult<FeedbackSource> {
    match raw {
        "voice" => Ok(FeedbackSource::Voice),
        "text" => Ok(FeedbackSource::Text),
        other => Err(DbError::Internal(anyhow::anyhow!(
            "invalid feedback source '{other}'"
        ))),
    }
}

fn parse_status(raw: &str) -> DbResult<FeedbackStatus> {
    match raw {
        "open" => Ok(FeedbackStatus::Open),
        "promoted" => Ok(FeedbackStatus::Promoted),
        "dismissed" => Ok(FeedbackStatus::Dismissed),
        other => Err(DbError::Internal(anyhow::anyhow!(
            "invalid feedback status '{other}'"
        ))),
    }
}

fn decode_feedback(row: &Row<'_>) -> rusqlite::Result<FeedbackRecord> {
    let promoted_todo_seq = row
        .get::<_, Option<i64>>(8)?
        .map(|v| {
            u32::try_from(v).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    8,
                    rusqlite::types::Type::Integer,
                    Box::new(e),
                )
            })
        })
        .transpose()?;
    Ok(FeedbackRecord {
        id: row.get(0)?,
        chamber_id: row.get(1)?,
        author: row.get(2)?,
        text: row.get(3)?,
        source: decode_enum_col(row, 4, parse_source)?,
        status: decode_enum_col(row, 5, parse_status)?,
        call_id: row.get(6)?,
        op_id: row.get(7)?,
        promoted_todo_seq,
        promoted_todo_id: row.get(9)?,
        created_at: row.get(10)?,
        resolved_at: row.get(11)?,
    })
}

fn source_str(src: FeedbackSource) -> &'static str {
    match src {
        FeedbackSource::Voice => "voice",
        FeedbackSource::Text => "text",
    }
}

fn sanitize_author(raw: &str) -> String {
    let cleaned: String = raw.chars().filter(|&c| c != '\0').collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return "visitor".to_string();
    }
    trimmed.chars().take(MAX_FEEDBACK_AUTHOR_CHARS).collect()
}

fn format_promoted_todo_text(fb_id: &str, author: &str, text: &str) -> String {
    let raw = format!("[Feedback {fb_id} from {author}] {text}");
    let full: String = raw.chars().filter(|&c| c != '\0').collect();
    if full.chars().count() <= MAX_PROMOTED_TODO_CHARS {
        return full;
    }
    let mut out: String = full
        .chars()
        .take(MAX_PROMOTED_TODO_CHARS.saturating_sub(1))
        .collect();
    out.push('…');
    out
}

fn new_feedback_id() -> String {
    let raw = uuid::Uuid::new_v4().simple().to_string();
    format!("fb-{}", &raw[..12])
}

pub(crate) fn get_feedback_conn(
    conn: &Connection,
    chamber_id: &str,
    fb_id: &str,
) -> DbResult<Option<FeedbackRecord>> {
    let sql = format!(
        "SELECT {FEEDBACK_COLUMNS} FROM feedback WHERE chamber_id = ?1 AND id = ?2 LIMIT 1"
    );
    Ok(conn
        .query_row(&sql, params![chamber_id, fb_id], decode_feedback)
        .optional()?)
}

impl Db {
    /// Submit visitor feedback atomically.
    ///
    /// When `require_active_token_id` is provided (e.g., an in-flight voice or
    /// HTTP Discuss session), token validity and chamber scope are verified
    /// inside the exact same `BEGIN IMMEDIATE` transaction so revoking an
    /// invite immediately refuses concurrent submissions.
    #[allow(clippy::too_many_arguments)]
    pub fn submit_feedback(
        &self,
        chamber_id: &str,
        author: &str,
        raw_text: &str,
        source: FeedbackSource,
        call_id: Option<&str>,
        op_id: Option<&str>,
        require_active_token_id: Option<&str>,
    ) -> DbResult<FeedbackRecord> {
        self.submit_feedback_if_generation(
            chamber_id,
            author,
            raw_text,
            source,
            call_id,
            op_id,
            require_active_token_id,
            None,
        )
    }

    /// Like [`Self::submit_feedback`], additionally verifying `expected_generation`
    /// atomically inside the same `BEGIN IMMEDIATE` transaction when provided.
    #[allow(clippy::too_many_arguments)]
    pub fn submit_feedback_if_generation(
        &self,
        chamber_id: &str,
        author: &str,
        raw_text: &str,
        source: FeedbackSource,
        call_id: Option<&str>,
        op_id: Option<&str>,
        require_active_token_id: Option<&str>,
        expected_generation: Option<u64>,
    ) -> DbResult<FeedbackRecord> {
        let text =
            validate_feedback_text(raw_text).map_err(|e| DbError::Validation(e.to_string()))?;
        let author = sanitize_author(author);
        let created_at = now_timestamp();

        self.write_tx(|tx| {
            if let Some(exp_gen) = expected_generation {
                let live_gen: Option<i64> = tx
                    .query_row(
                        "SELECT generation FROM chambers WHERE id = ?1",
                        [chamber_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                let Some(live_gen) = live_gen else {
                    return Err(DbError::NotFound(format!(
                        "chamber '{chamber_id}' no longer exists"
                    )));
                };
                if live_gen as u64 != exp_gen {
                    return Err(DbError::Conflict(format!(
                        "chamber '{chamber_id}' was reset (generation {live_gen} != {exp_gen})"
                    )));
                }
            }
            if let Some(token_id) = require_active_token_id {
                let valid: bool = tx.query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM tokens t
                        WHERE t.id = ?1
                          AND t.revoked_at IS NULL
                          AND (
                              t.role = 'owner'
                              OR EXISTS(
                                  SELECT 1 FROM token_chambers tc
                                  WHERE tc.token_id = t.id AND tc.chamber_id = ?2
                              )
                          )
                     )",
                    params![token_id, chamber_id],
                    |row| row.get(0),
                )?;
                if !valid {
                    return Err(DbError::Unauthorized(
                        "access token has been revoked or does not include this chamber".into(),
                    ));
                }
            }

            if let Some(op) = op_id {
                let sql = format!(
                    "SELECT {FEEDBACK_COLUMNS} FROM feedback
                     WHERE chamber_id = ?1 AND op_id = ?2 LIMIT 1"
                );
                if let Some(existing) = tx
                    .query_row(&sql, params![chamber_id, op], decode_feedback)
                    .optional()?
                {
                    return Ok(existing);
                }
            }

            let open_count: i64 = tx.query_row(
                "SELECT COUNT(*) FROM feedback WHERE chamber_id = ?1 AND status = 'open'",
                [chamber_id],
                |row| row.get(0),
            )?;
            if open_count as usize >= MAX_FEEDBACK_ITEMS {
                return Err(DbError::StoreFull(format!(
                    "Feedback inbox is full ({MAX_FEEDBACK_ITEMS} open items); ask the owner to review old feedback."
                )));
            }

            let total_count: i64 = tx.query_row(
                "SELECT COUNT(*) FROM feedback WHERE chamber_id = ?1",
                [chamber_id],
                |row| row.get(0),
            )?;
            if total_count as usize >= MAX_FEEDBACK_ITEMS {
                let excess = (total_count as usize - MAX_FEEDBACK_ITEMS) + 1;
                tx.execute(
                    "DELETE FROM feedback
                     WHERE chamber_id = ?1
                       AND rowid IN (
                           SELECT rowid FROM feedback
                           WHERE chamber_id = ?1 AND status != 'open'
                           ORDER BY created_at ASC, rowid ASC
                           LIMIT ?2
                       )",
                    params![chamber_id, excess as i64],
                )?;
            }

            let id = new_feedback_id();
            tx.execute(
                "INSERT INTO feedback (
                    id, chamber_id, author, text, source, status, call_id, op_id, created_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, 'open', ?6, ?7, ?8)",
                params![
                    id,
                    chamber_id,
                    author,
                    text,
                    source_str(source),
                    call_id,
                    op_id,
                    created_at,
                ],
            )?;

            get_feedback_conn(tx, chamber_id, &id)?
                .ok_or_else(|| DbError::Internal(anyhow::anyhow!("inserted feedback disappeared")))
        })
    }

    /// List all feedback items for `chamber_id` (newest first).
    pub fn list_feedback(&self, chamber_id: &str) -> DbResult<Vec<FeedbackRecord>> {
        self.read(|conn| {
            let sql = format!(
                "SELECT {FEEDBACK_COLUMNS} FROM feedback
                 WHERE chamber_id = ?1
                 ORDER BY created_at DESC, rowid DESC"
            );
            query_vec(conn, &sql, [chamber_id], decode_feedback)
        })
    }

    /// Count open (unreviewed) visitor feedback items for `chamber_id`.
    pub fn count_open_feedback(&self, chamber_id: &str) -> DbResult<u64> {
        self.read(|conn| {
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM feedback WHERE chamber_id = ?1 AND status = 'open'",
                [chamber_id],
                |row| row.get(0),
            )?;
            Ok(count as u64)
        })
    }

    /// Promote an `open` feedback item into a scheduled TODO inside ONE single
    /// atomic SQLite transaction — eliminating partial-commit / CAS rollback races.
    pub fn promote_feedback_to_todo(
        &self,
        chamber_id: &str,
        fb_id: &str,
        at_input: Option<&str>,
        now: NaiveDateTime,
    ) -> DbResult<(FeedbackRecord, TodoRecord)> {
        let resolved_at = now_timestamp();
        let schedule = at_input.unwrap_or(DEFAULT_PROMOTE_AT);

        self.write_tx(|tx| {
            let item = get_feedback_conn(tx, chamber_id, fb_id)?
                .ok_or_else(|| DbError::NotFound(format!("feedback '{fb_id}' not found")))?;
            if item.status != FeedbackStatus::Open {
                return Err(DbError::Conflict(format!(
                    "feedback '{fb_id}' is already {:?}",
                    item.status
                )));
            }

            let todo_text = format_promoted_todo_text(&item.id, &item.author, &item.text);
            let todo_op_id = promotion_todo_op_id(&item.id);
            let (todo, _) = insert_todo_conn(
                tx,
                chamber_id,
                &todo_text,
                schedule,
                now,
                Some(&todo_op_id),
                0,
            )?;

            tx.execute(
                "UPDATE feedback
                 SET status = 'promoted',
                     promoted_todo_seq = ?1,
                     promoted_todo_id = ?2,
                     resolved_at = ?3
                 WHERE chamber_id = ?4 AND id = ?5 AND status = 'open'",
                params![
                    i64::from(todo.seq_id),
                    todo.id,
                    resolved_at,
                    chamber_id,
                    fb_id
                ],
            )?;

            let updated = get_feedback_conn(tx, chamber_id, fb_id)?.ok_or_else(|| {
                DbError::Internal(anyhow::anyhow!("promoted feedback disappeared"))
            })?;
            Ok((updated, todo))
        })
    }

    /// Dismiss an `open` feedback item.
    pub fn dismiss_feedback(&self, chamber_id: &str, fb_id: &str) -> DbResult<FeedbackRecord> {
        let resolved_at = now_timestamp();
        self.write_tx(|tx| {
            let item = get_feedback_conn(tx, chamber_id, fb_id)?
                .ok_or_else(|| DbError::NotFound(format!("feedback '{fb_id}' not found")))?;
            if item.status != FeedbackStatus::Open {
                return Err(DbError::Conflict(format!(
                    "feedback '{fb_id}' is already {:?}",
                    item.status
                )));
            }
            tx.execute(
                "UPDATE feedback
                 SET status = 'dismissed', resolved_at = ?1
                 WHERE chamber_id = ?2 AND id = ?3 AND status = 'open'",
                params![resolved_at, chamber_id, fb_id],
            )?;
            get_feedback_conn(tx, chamber_id, fb_id)?
                .ok_or_else(|| DbError::Internal(anyhow::anyhow!("dismissed feedback disappeared")))
        })
    }
}
