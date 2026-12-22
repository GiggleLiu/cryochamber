//! Private per-visitor voice call history (`visitor_calls` table).
//!
//! Strictly isolated by `(chamber_id, token_id)` so Discuss-only visitors can
//! review their own call summaries and transcripts across reloads/devices
//! without ever leaking into shared room Chat, the background coding agent, or
//! any other user's session (including a later invite reusing the same name).

use rusqlite::{params, OptionalExtension, Row};
use serde::{Deserialize, Serialize};

use crate::db::{checked_i64, decode_u64_col, now_timestamp, query_vec, Db, DbError, DbResult};

const MAX_VISITOR_TRANSCRIPT_BYTES: usize = 256 * 1024;
const MAX_VISITOR_CALLS_LIST_LIMIT: usize = 50;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VisitorCallRecord {
    pub id: String,
    pub chamber_id: String,
    pub token_id: String,
    pub caller_name: String,
    pub started_at: String,
    pub duration_secs: u64,
    pub summary_body: String,
    pub created_at: String,
}

fn decode_visitor_call(row: &Row<'_>) -> rusqlite::Result<VisitorCallRecord> {
    Ok(VisitorCallRecord {
        id: row.get(0)?,
        chamber_id: row.get(1)?,
        token_id: row.get(2)?,
        caller_name: row.get(3)?,
        started_at: row.get(4)?,
        duration_secs: decode_u64_col(row, 5)?,
        summary_body: row.get(6)?,
        created_at: row.get(7)?,
    })
}

fn bound_utf8_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    const SUFFIX: &str = "\n\n_…transcript truncated._";
    let cap = max_bytes.saturating_sub(SUFFIX.len());
    let mut end = cap.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = s[..end].trim_end().to_string();
    out.push_str(SUFFIX);
    out
}

impl Db {
    /// Atomically persist a private Discuss-visitor call summary + transcript
    /// ONLY if `chamber_id` still matches `expected_generation` AND `token_id`
    /// is still present (not deleted/revoked). Idempotent on `call_id`.
    #[allow(clippy::too_many_arguments)]
    pub fn insert_visitor_call_if_generation(
        &self,
        chamber_id: &str,
        token_id: &str,
        call_id: &str,
        caller_name: &str,
        started_at: &str,
        duration_secs: u64,
        summary_body: &str,
        transcript: &str,
        expected_generation: u64,
    ) -> DbResult<(VisitorCallRecord, bool)> {
        let dur = checked_i64(duration_secs, "duration_secs")?;
        let bounded_transcript = bound_utf8_bytes(transcript, MAX_VISITOR_TRANSCRIPT_BYTES);
        let created_at = now_timestamp();
        self.write_tx(|tx| {
            let gen: Option<i64> = tx
                .query_row(
                    "SELECT generation FROM chambers WHERE id = ?1",
                    [chamber_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(live_gen) = gen else {
                return Err(DbError::NotFound(format!(
                    "chamber '{chamber_id}' no longer exists"
                )));
            };
            if live_gen as u64 != expected_generation {
                return Err(DbError::Conflict(format!(
                    "chamber '{chamber_id}' was reset (generation {live_gen} != {expected_generation})"
                )));
            }
            let token_exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM tokens WHERE id = ?1 AND revoked_at IS NULL)",
                [token_id],
                |r| r.get(0),
            )?;
            if !token_exists {
                return Err(DbError::Unauthorized(
                    "visitor token is no longer active".into(),
                ));
            }
            if let Some(existing) = tx
                .query_row(
                    "SELECT id, chamber_id, token_id, caller_name, started_at, duration_secs, summary_body, created_at
                     FROM visitor_calls
                     WHERE id = ?1 AND chamber_id = ?2 AND token_id = ?3",
                    params![call_id, chamber_id, token_id],
                    decode_visitor_call,
                )
                .optional()?
            {
                return Ok((existing, false));
            }
            tx.execute(
                "INSERT INTO visitor_calls (
                    id, chamber_id, token_id, caller_name, started_at, duration_secs,
                    summary_body, transcript, created_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    call_id,
                    chamber_id,
                    token_id,
                    caller_name,
                    started_at,
                    dur,
                    summary_body,
                    bounded_transcript,
                    created_at,
                ],
            )?;
            let saved = tx.query_row(
                "SELECT id, chamber_id, token_id, caller_name, started_at, duration_secs, summary_body, created_at
                 FROM visitor_calls WHERE id = ?1",
                [call_id],
                decode_visitor_call,
            )?;
            Ok((saved, true))
        })
    }

    /// List one visitor token's own calls in `chamber_id`, newest-first.
    pub fn list_visitor_calls(
        &self,
        chamber_id: &str,
        token_id: &str,
        limit: usize,
    ) -> DbResult<Vec<VisitorCallRecord>> {
        let cap = limit.clamp(1, MAX_VISITOR_CALLS_LIST_LIMIT) as i64;
        self.read(|conn| {
            query_vec(
                conn,
                "SELECT id, chamber_id, token_id, caller_name, started_at, duration_secs, summary_body, created_at
                 FROM visitor_calls
                 WHERE chamber_id = ?1 AND token_id = ?2
                 ORDER BY created_at DESC, id DESC
                 LIMIT ?3",
                params![chamber_id, token_id, cap],
                decode_visitor_call,
            )
        })
    }

    /// Fetch the verbatim Markdown transcript for one call strictly owned by
    /// `(chamber_id, token_id)`.
    pub fn get_visitor_call_transcript(
        &self,
        chamber_id: &str,
        token_id: &str,
        call_id: &str,
    ) -> DbResult<Option<String>> {
        self.read(|conn| {
            Ok(conn
                .query_row(
                    "SELECT transcript FROM visitor_calls
                     WHERE chamber_id = ?1 AND token_id = ?2 AND id = ?3",
                    params![chamber_id, token_id, call_id],
                    |r| r.get(0),
                )
                .optional()?)
        })
    }
}
