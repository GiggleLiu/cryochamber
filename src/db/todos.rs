//! Scheduled TODOs, demand-driven wake queries, and crash-retry exponential backoff.

use chrono::{Duration, NaiveDateTime};
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};

use crate::db::sessions::require_active_session_for_chamber;
use crate::db::{
    decode_enum_col, decode_u32_col, now_timestamp, query_vec, Db, DbError, DbResult,
    DB_TIMESTAMP_FMT,
};
use crate::todo::{normalize_wake_input, parse_wake_time};

/// Maximum per-attempt reschedule delay (24 hours), matching Cryochamber's retry cap.
const RETRY_DELAY_CAP_MINUTES: i64 = 24 * 60;
const PROMPT_DONE_ITEMS_SHOWN: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    Pending,
    Claimed,
    Done,
    Removed,
}

impl TodoStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Claimed => "claimed",
            Self::Done => "done",
            Self::Removed => "removed",
        }
    }

    pub fn parse(raw: &str) -> DbResult<Self> {
        match raw {
            "pending" => Ok(Self::Pending),
            "claimed" => Ok(Self::Claimed),
            "done" => Ok(Self::Done),
            "removed" => Ok(Self::Removed),
            other => Err(DbError::Internal(anyhow::anyhow!(
                "invalid todo status in DB: '{other}'"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoRecord {
    pub id: i64,
    pub chamber_id: String,
    pub seq_id: u32,
    pub text: String,
    /// Fixed-width `%Y-%m-%dT%H:%M:%S` schedule timestamp (`None` only for
    /// imported legacy TODOs that had an empty or unparseable `at` field).
    pub due_at: Option<String>,
    pub status: TodoStatus,
    pub claimed_session_id: Option<i64>,
    pub attempts: u32,
    pub op_id: Option<String>,
    pub created_at: String,
    pub completed_at: Option<String>,
}

const TODO_COLUMNS: &str = "id, chamber_id, seq_id, text, due_at, status, \
    claimed_session_id, attempts, op_id, created_at, completed_at";

fn decode_todo(row: &Row<'_>) -> rusqlite::Result<TodoRecord> {
    Ok(TodoRecord {
        id: row.get(0)?,
        chamber_id: row.get(1)?,
        seq_id: decode_u32_col(row, 2)?,
        text: row.get(3)?,
        due_at: row.get(4)?,
        status: decode_enum_col(row, 5, TodoStatus::parse)?,
        claimed_session_id: row.get(6)?,
        attempts: decode_u32_col(row, 7)?,
        op_id: row.get(8)?,
        created_at: row.get(9)?,
        completed_at: row.get(10)?,
    })
}

/// Normalize a user/agent `--at` expression to fixed-width `%Y-%m-%dT%H:%M:%S`
/// so second-precision legacy timestamps and minute-precision timestamps sort
/// and compare identically in SQLite.
pub fn normalize_due_at(at_input: &str, now: NaiveDateTime) -> DbResult<String> {
    let trimmed = at_input.trim();
    for fmt in ["%Y-%m-%dT%H:%M:%S", "%Y-%m-%d %H:%M:%S"] {
        if let Ok(dt) = NaiveDateTime::parse_from_str(trimmed, fmt) {
            return Ok(dt.format(DB_TIMESTAMP_FMT).to_string());
        }
    }
    let normalized_min =
        normalize_wake_input(trimmed, now).map_err(|e| DbError::Validation(e.to_string()))?;
    let dt = parse_wake_time(&normalized_min)
        .map_err(|e| DbError::Validation(format!("failed parsing normalized wake time: {e}")))?;
    Ok(dt.format(DB_TIMESTAMP_FMT).to_string())
}

/// Parse a legacy v1 `TodoItem.at` string using v1's exact persisted wake-time
/// grammar (`crate::todo::parse_wake_time` without trimming, matching v1's
/// `todo.rs:247, 422`), returning `None` for empty or historically invalid
/// deadlines so they remain unscheduled identically to v1.
pub fn parse_legacy_due_at(raw: &str) -> Option<String> {
    parse_wake_time(raw)
        .ok()
        .map(|dt| dt.format(DB_TIMESTAMP_FMT).to_string())
}

pub(crate) fn allocate_next_todo_seq(conn: &Connection, chamber_id: &str) -> DbResult<u32> {
    let max_seq: i64 = conn.query_row(
        "SELECT COALESCE(MAX(seq_id), 0) FROM todos WHERE chamber_id = ?1",
        [chamber_id],
        |row| row.get(0),
    )?;
    u32::try_from(max_seq)
        .ok()
        .and_then(|n| n.checked_add(1))
        .ok_or_else(|| {
            DbError::StoreFull(format!(
                "chamber '{chamber_id}' reached maximum TODO sequence number ({})",
                u32::MAX
            ))
        })
}

/// Insert a pending TODO inside an existing transaction, returning
/// `(record, inserted)` where `inserted == false` means an existing `op_id` or
/// identical pending `(text, due_at)` was deduplicated.
pub(crate) fn insert_todo_conn(
    conn: &Connection,
    chamber_id: &str,
    text: &str,
    at_input: &str,
    now: NaiveDateTime,
    op_id: Option<&str>,
    attempts: u32,
) -> DbResult<(TodoRecord, bool)> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(DbError::Validation("TODO text cannot be empty".into()));
    }
    if trimmed.contains('\0') {
        return Err(DbError::Validation(
            "TODO text contains unsupported NUL characters".into(),
        ));
    }

    // 1. Idempotency reconciliation by `op_id`.
    if let Some(op) = op_id {
        let sql = format!(
            "SELECT {TODO_COLUMNS} FROM todos WHERE chamber_id = ?1 AND op_id = ?2 LIMIT 1"
        );
        if let Some(existing) = conn
            .query_row(&sql, params![chamber_id, op], decode_todo)
            .optional()?
        {
            return Ok((existing, false));
        }
    }

    let due_at = normalize_due_at(at_input, now)?;

    // 2. Duplicate suppression matching v1: if an identical pending `(text, due_at)`
    //    already exists in this chamber, return it instead of creating duplicate work.
    let dup_sql = format!(
        "SELECT {TODO_COLUMNS} FROM todos
         WHERE chamber_id = ?1 AND status = 'pending' AND text = ?2 AND due_at = ?3
         ORDER BY seq_id ASC LIMIT 1"
    );
    if let Some(existing) = conn
        .query_row(&dup_sql, params![chamber_id, trimmed, due_at], decode_todo)
        .optional()?
    {
        return Ok((existing, false));
    }

    let next_seq = allocate_next_todo_seq(conn, chamber_id)?;
    let created_at = now_timestamp();

    conn.execute(
        "INSERT INTO todos (
            chamber_id, seq_id, text, due_at, status, attempts, op_id, created_at
         ) VALUES (?1, ?2, ?3, ?4, 'pending', ?5, ?6, ?7)",
        params![
            chamber_id,
            i64::from(next_seq),
            trimmed,
            due_at,
            i64::from(attempts),
            op_id,
            created_at,
        ],
    )?;

    let row_id = conn.last_insert_rowid();
    let sql = format!("SELECT {TODO_COLUMNS} FROM todos WHERE id = ?1");
    let rec = conn
        .query_row(&sql, [row_id], decode_todo)
        .map_err(DbError::from)?;
    Ok((rec, true))
}

/// Shared exponential-backoff retry scheduler used by both crash finalization
/// and v1 orphaned-claim migration. Returns `(record, inserted)`.
pub(crate) fn schedule_retry_todo_conn(
    conn: &Connection,
    chamber_id: &str,
    orig_text: &str,
    prev_attempts: u32,
    now: NaiveDateTime,
) -> DbResult<(TodoRecord, bool)> {
    let (base, parsed_attempt) = parse_retry_text(orig_text);
    let next_attempt = prev_attempts.max(parsed_attempt).saturating_add(1);
    let delay = Duration::minutes(retry_backoff_minutes(next_attempt));
    let target_dt = now.checked_add_signed(delay).ok_or_else(|| {
        DbError::Validation("retry wake time overflows representable date range".into())
    })?;
    let retry_due = target_dt.format(DB_TIMESTAMP_FMT).to_string();
    let retry_text = format!("{base} (attempt {next_attempt})");
    insert_todo_conn(
        conn,
        chamber_id,
        &retry_text,
        &retry_due,
        now,
        None,
        next_attempt,
    )
}

pub(crate) fn claim_due_todos_tx(
    conn: &Connection,
    chamber_id: &str,
    now_str: &str,
    session_id: i64,
) -> DbResult<Vec<TodoRecord>> {
    let select_sql = format!(
        "SELECT {TODO_COLUMNS} FROM todos
         WHERE chamber_id = ?1 AND status = 'pending'
           AND due_at IS NOT NULL AND due_at <= ?2
         ORDER BY seq_id ASC"
    );
    let mut newly_claimed =
        query_vec(conn, &select_sql, params![chamber_id, now_str], decode_todo)?;
    if newly_claimed.is_empty() {
        return Ok(Vec::new());
    }
    conn.execute(
        "UPDATE todos
         SET status = 'claimed', claimed_session_id = ?1
         WHERE chamber_id = ?2 AND status = 'pending'
           AND due_at IS NOT NULL AND due_at <= ?3",
        params![session_id, chamber_id, now_str],
    )?;
    for item in &mut newly_claimed {
        item.status = TodoStatus::Claimed;
        item.claimed_session_id = Some(session_id);
    }
    Ok(newly_claimed)
}

pub(crate) fn complete_claimed_todos_tx(
    conn: &Connection,
    session_id: i64,
    completed_at: &str,
) -> DbResult<u64> {
    let changed = conn.execute(
        "UPDATE todos
         SET status = 'done', completed_at = ?1
         WHERE status = 'claimed' AND claimed_session_id = ?2",
        params![completed_at, session_id],
    )?;
    Ok(changed as u64)
}

pub(crate) fn reschedule_claimed_on_crash_tx(
    conn: &Connection,
    session_id: i64,
    now: NaiveDateTime,
    completed_at: &str,
) -> DbResult<Vec<TodoRecord>> {
    let sql = format!(
        "SELECT {TODO_COLUMNS} FROM todos
         WHERE status = 'claimed' AND claimed_session_id = ?1
         ORDER BY seq_id ASC"
    );
    let claimed: Vec<TodoRecord> = query_vec(conn, &sql, [session_id], decode_todo)?;
    if claimed.is_empty() {
        return Ok(Vec::new());
    }

    conn.execute(
        "UPDATE todos SET status = 'done', completed_at = ?1
         WHERE status = 'claimed' AND claimed_session_id = ?2",
        params![completed_at, session_id],
    )?;

    let mut retries = Vec::with_capacity(claimed.len());
    for item in claimed {
        let (rec, _) =
            schedule_retry_todo_conn(conn, &item.chamber_id, &item.text, item.attempts, now)?;
        retries.push(rec);
    }
    Ok(retries)
}

/// Extract `(base_text, existing_attempt)` from a TODO string that may end with ` (attempt N)`.
pub(crate) fn parse_retry_text(text: &str) -> (&str, u32) {
    if let Some(prefix) = text.strip_suffix(')') {
        if let Some(idx) = prefix.rfind(" (attempt ") {
            let num_part = &prefix[idx + " (attempt ".len()..];
            if let Ok(n) = num_part.parse::<u32>() {
                return (&text[..idx], n);
            }
        }
    }
    (text, 0)
}

/// Compute `2^attempt` minutes capped at 24 hours (`RETRY_DELAY_CAP_MINUTES`).
pub fn retry_backoff_minutes(attempt: u32) -> i64 {
    let shift = attempt.min(20);
    (1_i64 << shift).min(RETRY_DELAY_CAP_MINUTES)
}

fn display_due(due_at: Option<&str>) -> &str {
    match due_at {
        Some(ts) => ts.strip_suffix(":00").unwrap_or(ts),
        None => "unscheduled",
    }
}

/// Render a chamber's TODO list in the compact wake-prompt format (`[ ]`, `[~]`, `[x]`).
pub fn format_todos_for_prompt(todos: &[TodoRecord]) -> String {
    let active: Vec<&TodoRecord> = todos
        .iter()
        .filter(|t| matches!(t.status, TodoStatus::Pending | TodoStatus::Claimed))
        .collect();
    let done: Vec<&TodoRecord> = todos
        .iter()
        .filter(|t| t.status == TodoStatus::Done)
        .collect();

    if active.is_empty() && done.is_empty() {
        return "(no todos)".to_string();
    }

    let mut lines = Vec::new();
    for item in active {
        let mark = match item.status {
            TodoStatus::Claimed => "~",
            _ => " ",
        };
        lines.push(format!(
            "{}. [{}] {} (at: {})",
            item.seq_id,
            mark,
            item.text,
            display_due(item.due_at.as_deref())
        ));
    }
    let omitted = done.len().saturating_sub(PROMPT_DONE_ITEMS_SHOWN);
    if omitted > 0 {
        lines.push(format!("... ({omitted} older completed TODOs omitted)"));
    }
    for item in done.iter().skip(omitted) {
        lines.push(format!(
            "{}. [x] {} (at: {})",
            item.seq_id,
            item.text,
            display_due(item.due_at.as_deref())
        ));
    }
    lines.join("\n")
}

impl Db {
    /// Add a scheduled TODO (idempotent on `op_id` and deduplicated on pending `(text, due_at)`).
    pub fn add_todo(
        &self,
        chamber_id: &str,
        text: &str,
        at_input: &str,
        now: NaiveDateTime,
        op_id: Option<&str>,
    ) -> DbResult<TodoRecord> {
        self.write_tx(|tx| Ok(insert_todo_conn(tx, chamber_id, text, at_input, now, op_id, 0)?.0))
    }

    /// Atomically add a scheduled TODO ONLY if `chamber_id` still matches
    /// `expected_generation` inside ONE `BEGIN IMMEDIATE` transaction.
    /// Returns `(todo, chamber_is_running)`.
    pub fn add_todo_if_generation(
        &self,
        chamber_id: &str,
        text: &str,
        at_input: &str,
        now: NaiveDateTime,
        op_id: Option<&str>,
        expected_generation: u64,
    ) -> DbResult<(TodoRecord, bool)> {
        self.write_tx(|tx| {
            let row: Option<(i64, String)> = tx
                .query_row(
                    "SELECT generation, status FROM chambers WHERE id = ?1",
                    [chamber_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((live_gen, status)) = row else {
                return Err(DbError::NotFound(format!(
                    "chamber '{chamber_id}' no longer exists"
                )));
            };
            if live_gen as u64 != expected_generation {
                return Err(DbError::Conflict(format!(
                    "chamber '{chamber_id}' was reset (generation {live_gen} != {expected_generation})"
                )));
            }
            let (todo, _) = insert_todo_conn(tx, chamber_id, text, at_input, now, op_id, 0)?;
            Ok((todo, status == "running"))
        })
    }

    /// List all non-removed TODOs for a chamber ordered by `seq_id`.
    pub fn list_todos(&self, chamber_id: &str) -> DbResult<Vec<TodoRecord>> {
        self.read(|conn| {
            let sql = format!(
                "SELECT {TODO_COLUMNS} FROM todos
                 WHERE chamber_id = ?1 AND status != 'removed'
                 ORDER BY seq_id ASC"
            );
            query_vec(conn, &sql, [chamber_id], decode_todo)
        })
    }

    /// Return the earliest scheduled pending TODO `due_at` for demand-driven wakes.
    pub fn next_due_at(&self, chamber_id: &str) -> DbResult<Option<String>> {
        self.read(|conn| {
            let due: Option<String> = conn
                .query_row(
                    "SELECT MIN(due_at) FROM todos
                     WHERE chamber_id = ?1 AND status = 'pending' AND due_at IS NOT NULL",
                    [chamber_id],
                    |row| row.get(0),
                )
                .optional()?
                .flatten();
            Ok(due)
        })
    }

    /// Atomically claim all scheduled pending TODOs whose `due_at <= now` for
    /// `session_id`, returning **only the newly claimed rows** (never repeating
    /// previously claimed TODOs if called again in the same session).
    pub fn claim_due_todos(
        &self,
        chamber_id: &str,
        now: NaiveDateTime,
        session_id: i64,
    ) -> DbResult<Vec<TodoRecord>> {
        let now_str = now.format(DB_TIMESTAMP_FMT).to_string();
        self.write_tx(|tx| {
            require_active_session_for_chamber(tx, chamber_id, session_id)?;
            claim_due_todos_tx(tx, chamber_id, &now_str, session_id)
        })
    }

    /// Mark all TODOs claimed by `session_id` as `done`.
    pub fn complete_claimed_todos(&self, session_id: i64) -> DbResult<u64> {
        let now = now_timestamp();
        self.write_tx(|tx| complete_claimed_todos_tx(tx, session_id, &now))
    }

    /// Mark a single TODO `done` by its per-chamber `seq_id`.
    pub fn mark_todo_done(&self, chamber_id: &str, seq_id: u32) -> DbResult<TodoRecord> {
        let now = now_timestamp();
        self.write_tx(|tx| {
            let changed = tx.execute(
                "UPDATE todos
                 SET status = 'done', completed_at = ?1
                 WHERE chamber_id = ?2 AND seq_id = ?3 AND status IN ('pending', 'claimed')",
                params![now, chamber_id, i64::from(seq_id)],
            )?;
            if changed == 0 {
                return Err(DbError::NotFound(format!(
                    "open TODO #{seq_id} not found in chamber '{chamber_id}'"
                )));
            }
            let sql =
                format!("SELECT {TODO_COLUMNS} FROM todos WHERE chamber_id = ?1 AND seq_id = ?2");
            tx.query_row(&sql, params![chamber_id, i64::from(seq_id)], decode_todo)
                .map_err(DbError::from)
        })
    }

    /// Soft-remove a TODO by its per-chamber `seq_id`.
    ///
    /// Rejects removing a `claimed` TODO (Invariant #3: explicit `todo done` is
    /// the only way to stop crash-retry accounting for a claimed item).
    pub fn remove_todo(&self, chamber_id: &str, seq_id: u32) -> DbResult<()> {
        self.write_tx(|tx| {
            let status_raw: Option<String> = tx
                .query_row(
                    "SELECT status FROM todos
                     WHERE chamber_id = ?1 AND seq_id = ?2 AND status != 'removed'",
                    params![chamber_id, i64::from(seq_id)],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(status_raw) = status_raw else {
                return Err(DbError::NotFound(format!(
                    "TODO #{seq_id} not found in chamber '{chamber_id}'"
                )));
            };
            if status_raw == "claimed" {
                return Err(DbError::Conflict(format!(
                    "cannot remove claimed TODO #{seq_id}; use `cryo-agent todo done {seq_id}` to mark it complete"
                )));
            }
            tx.execute(
                "UPDATE todos SET status = 'removed'
                 WHERE chamber_id = ?1 AND seq_id = ?2 AND status != 'removed'",
                params![chamber_id, i64::from(seq_id)],
            )?;
            Ok(())
        })
    }

    /// Invariant #3/#4 crash handler: atomically marks every TODO claimed by the
    /// crashed `session_id` as `done` and inserts a fresh retry TODO with
    /// `(attempt k)` and `2^k`-minute exponential backoff (capped at 24h).
    pub fn reschedule_claimed_on_crash(
        &self,
        session_id: i64,
        now: NaiveDateTime,
    ) -> DbResult<Vec<TodoRecord>> {
        let completed_at = now_timestamp();
        self.write_tx(|tx| reschedule_claimed_on_crash_tx(tx, session_id, now, &completed_at))
    }
}
