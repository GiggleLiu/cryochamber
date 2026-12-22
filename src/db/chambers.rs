//! Chamber registry, configuration, lifecycle status, and attention summaries.

use std::path::{Path, PathBuf};

use chrono::NaiveDateTime;
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};

use crate::config::{ProviderConfig, DEFAULT_AGENT, DEFAULT_MAX_SESSION_DURATION_SECS};
use crate::db::{
    checked_i64, decode_enum_col, decode_json_col, decode_opt_json_col, decode_u64_col,
    now_timestamp, query_vec, Db, DbError, DbResult, DB_TIMESTAMP_FMT,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChamberStatus {
    Running,
    Stopped,
    Archived,
}

impl ChamberStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Stopped => "stopped",
            Self::Archived => "archived",
        }
    }

    pub fn parse(raw: &str) -> DbResult<Self> {
        match raw {
            "running" => Ok(Self::Running),
            "stopped" => Ok(Self::Stopped),
            "archived" => Ok(Self::Archived),
            other => Err(DbError::Internal(anyhow::anyhow!(
                "invalid chamber status in DB: '{other}'"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChamberRecord {
    pub id: String,
    pub slug: String,
    pub legacy_id: Option<String>,
    pub name: String,
    pub dir_path: PathBuf,
    pub project_dirs: Vec<PathBuf>,
    pub watch_dirs: Vec<PathBuf>,
    pub agent_cmd: String,
    pub max_session_duration: u64,
    pub provider: Option<ProviderConfig>,
    pub status: ChamberStatus,
    pub generation: u64,
    pub completed: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone)]
pub struct NewChamber {
    pub id: String,
    pub slug: String,
    pub legacy_id: Option<String>,
    pub name: String,
    pub dir_path: PathBuf,
    pub project_dirs: Vec<PathBuf>,
    pub watch_dirs: Vec<PathBuf>,
    pub agent_cmd: String,
    pub max_session_duration: u64,
    pub provider: Option<ProviderConfig>,
    pub status: ChamberStatus,
    pub completed: bool,
}

impl NewChamber {
    pub fn new(slug: impl Into<String>, dir_path: PathBuf) -> Self {
        let slug = slug.into();
        Self {
            id: slug.clone(),
            name: slug.clone(),
            slug,
            legacy_id: None,
            dir_path,
            project_dirs: Vec::new(),
            watch_dirs: Vec::new(),
            agent_cmd: DEFAULT_AGENT.to_string(),
            max_session_duration: DEFAULT_MAX_SESSION_DURATION_SECS,
            provider: None,
            status: ChamberStatus::Stopped,
            completed: false,
        }
    }
}

/// Safe, secret-free chamber metadata exposed in dashboard summaries
/// (omits `ProviderConfig.env` credentials so secrets can never leak over HTTP).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChamberSummaryInfo {
    pub id: String,
    pub slug: String,
    pub legacy_id: Option<String>,
    pub name: String,
    pub dir_path: PathBuf,
    pub project_dirs: Vec<PathBuf>,
    pub watch_dirs: Vec<PathBuf>,
    pub agent_cmd: String,
    pub max_session_duration: u64,
    pub provider_name: Option<String>,
    pub status: ChamberStatus,
    pub generation: u64,
    pub completed: bool,
    pub created_at: String,
    pub updated_at: String,
}

impl From<ChamberRecord> for ChamberSummaryInfo {
    fn from(c: ChamberRecord) -> Self {
        Self {
            id: c.id,
            slug: c.slug,
            legacy_id: c.legacy_id,
            name: c.name,
            dir_path: c.dir_path,
            project_dirs: c.project_dirs,
            watch_dirs: c.watch_dirs,
            agent_cmd: c.agent_cmd,
            max_session_duration: c.max_session_duration,
            provider_name: c.provider.map(|p| p.name),
            status: c.status,
            generation: c.generation,
            completed: c.completed,
            created_at: c.created_at,
            updated_at: c.updated_at,
        }
    }
}

/// Unified dashboard summary returned in one indexed query per `GET /api/chambers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChamberSummary {
    pub chamber: ChamberSummaryInfo,
    /// Session number of the currently running/lingering session, if active.
    pub active_session_num: Option<u32>,
    /// Highest session number ever executed in this chamber (even when asleep/stopped).
    pub latest_session_num: Option<u32>,
    pub agent_running: bool,
    pub next_due_at: Option<String>,
    pub unread_outbox_count: u64,
    pub open_feedback_count: u64,
    pub has_open_question: bool,
    pub has_missed_call: bool,
    pub last_message_preview: Option<String>,
}

const CHAMBER_COLUMNS: &str = "id, slug, legacy_id, name, dir_path, project_dirs_json, \
    watch_dirs_json, agent_cmd, max_session_duration, provider_json, status, generation, \
    completed, created_at, updated_at";

fn decode_chamber(row: &Row<'_>) -> rusqlite::Result<ChamberRecord> {
    let completed_int: i64 = row.get(12)?;
    Ok(ChamberRecord {
        id: row.get(0)?,
        slug: row.get(1)?,
        legacy_id: row.get(2)?,
        name: row.get(3)?,
        dir_path: PathBuf::from(row.get::<_, String>(4)?),
        project_dirs: decode_json_col(row, 5)?,
        watch_dirs: decode_json_col(row, 6)?,
        agent_cmd: row.get(7)?,
        max_session_duration: decode_u64_col(row, 8)?,
        provider: decode_opt_json_col(row, 9)?,
        status: decode_enum_col(row, 10, ChamberStatus::parse)?,
        generation: decode_u64_col(row, 11)?,
        completed: completed_int != 0,
        created_at: row.get(13)?,
        updated_at: row.get(14)?,
    })
}

/// Validate a v2 chamber slug (`1..=64` chars, safe directory basename).
pub fn validate_slug(slug: &str) -> DbResult<()> {
    if slug.is_empty() {
        return Err(DbError::Validation("chamber slug cannot be empty".into()));
    }
    if slug.len() > 64 {
        return Err(DbError::Validation(
            "chamber slug too long (max 64 chars)".into(),
        ));
    }
    if slug.starts_with('.')
        || slug == ".."
        || slug
            .chars()
            .any(|c| c == '/' || c == '\\' || c.is_whitespace() || c.is_control())
    {
        return Err(DbError::Validation(format!(
            "chamber slug '{slug}' contains illegal characters"
        )));
    }
    Ok(())
}

pub(crate) fn insert_chamber_conn(
    conn: &Connection,
    spec: &NewChamber,
    now: &str,
) -> DbResult<ChamberRecord> {
    validate_slug(&spec.slug)?;
    if spec.id.trim().is_empty() {
        return Err(DbError::Validation("chamber id cannot be empty".into()));
    }
    let max_dur = checked_i64(spec.max_session_duration, "max_session_duration")?;

    // Enforce unambiguous chamber reference namespace across `id`, `slug`, and `legacy_id`.
    for candidate in std::iter::once(spec.id.as_str())
        .chain(std::iter::once(spec.slug.as_str()))
        .chain(spec.legacy_id.as_deref())
    {
        if resolve_chamber_conn(conn, candidate)?.is_some() {
            return Err(DbError::Conflict(format!(
                "chamber reference '{candidate}' conflicts with an existing chamber"
            )));
        }
    }

    let project_dirs_json = serde_json::to_string(&spec.project_dirs)
        .map_err(|e| DbError::Internal(anyhow::Error::new(e)))?;
    let watch_dirs_json = serde_json::to_string(&spec.watch_dirs)
        .map_err(|e| DbError::Internal(anyhow::Error::new(e)))?;
    let provider_json = spec
        .provider
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|e| DbError::Internal(anyhow::Error::new(e)))?;

    let dir_str = spec.dir_path.to_string_lossy().to_string();
    let res = conn.execute(
        "INSERT INTO chambers (
            id, slug, legacy_id, name, dir_path, project_dirs_json, watch_dirs_json,
            agent_cmd, max_session_duration, provider_json, status, generation, completed,
            created_at, updated_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 1, ?12, ?13, ?13)",
        params![
            spec.id,
            spec.slug,
            spec.legacy_id,
            spec.name,
            dir_str,
            project_dirs_json,
            watch_dirs_json,
            spec.agent_cmd,
            max_dur,
            provider_json,
            spec.status.as_str(),
            i64::from(spec.completed),
            now,
        ],
    );
    if let Err(err) = res {
        if is_unique_violation(&err) {
            return Err(DbError::Conflict(format!(
                "chamber '{}' already exists",
                spec.slug
            )));
        }
        return Err(DbError::from(err));
    }

    get_chamber_conn(conn, &spec.id)?
        .ok_or_else(|| DbError::Internal(anyhow::anyhow!("inserted chamber disappeared")))
}

pub(crate) fn get_chamber_conn(conn: &Connection, id: &str) -> DbResult<Option<ChamberRecord>> {
    let sql = format!("SELECT {CHAMBER_COLUMNS} FROM chambers WHERE id = ?1");
    let rec = conn.query_row(&sql, [id], decode_chamber).optional()?;
    Ok(rec)
}

pub(crate) fn resolve_chamber_conn(
    conn: &Connection,
    reference: &str,
) -> DbResult<Option<ChamberRecord>> {
    let sql = format!(
        "SELECT {CHAMBER_COLUMNS} FROM chambers
         WHERE id = ?1 OR slug = ?1 OR legacy_id = ?1
         LIMIT 1"
    );
    let rec = conn
        .query_row(&sql, [reference], decode_chamber)
        .optional()?;
    Ok(rec)
}

pub(crate) fn chamber_has_active_session(conn: &Connection, chamber_id: &str) -> DbResult<bool> {
    let active: bool = conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM sessions
            WHERE chamber_id = ?1 AND status IN ('running', 'lingering')
         )",
        [chamber_id],
        |row| row.get(0),
    )?;
    Ok(active)
}

fn chamber_in_unfinished_v1_migration(conn: &Connection, id: &str) -> DbResult<bool> {
    let migrated: Option<String> = conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'v1_migrated_at'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    if migrated.is_some() {
        return Ok(false);
    }
    let referenced: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM v1_migration_journal WHERE chamber_id = ?1)",
        [id],
        |r| r.get(0),
    )?;
    Ok(referenced)
}

pub(crate) fn is_unique_violation(err: &rusqlite::Error) -> bool {
    matches!(
        err,
        rusqlite::Error::SqliteFailure(inner, _)
            if inner.code == rusqlite::ErrorCode::ConstraintViolation
                && (inner.extended_code.get() == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE
                    || inner.extended_code.get() == rusqlite::ffi::SQLITE_CONSTRAINT_PRIMARYKEY)
    )
}

impl Db {
    /// Insert a new chamber record.
    pub fn create_chamber(&self, spec: &NewChamber) -> DbResult<ChamberRecord> {
        let now = now_timestamp();
        self.write_tx(|tx| insert_chamber_conn(tx, spec, &now))
    }

    /// Look up a chamber by exact primary `id`.
    pub fn get_chamber(&self, id: &str) -> DbResult<Option<ChamberRecord>> {
        self.read(|conn| get_chamber_conn(conn, id))
    }

    /// Resolve a chamber by primary `id`, `slug`, or migrated v1 `legacy_id`.
    pub fn resolve_chamber(&self, reference: &str) -> DbResult<Option<ChamberRecord>> {
        self.read(|conn| resolve_chamber_conn(conn, reference))
    }

    /// Auto-resolve a chamber when a CLI user runs `cryohub ch ...` from inside
    /// an attached `project_dir` (exact match or deepest ancestor prefix match).
    /// Returns [`DbError::Conflict`] listing all tied candidates when multiple
    /// chambers share the exact deepest matching prefix.
    pub fn find_chamber_for_cwd(&self, cwd: &Path) -> DbResult<Option<ChamberRecord>> {
        let canonical_cwd = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
        let all = self.list_chambers()?;
        let mut best_depth: usize = 0;
        let mut matches: Vec<ChamberRecord> = Vec::new();
        for chamber in all {
            let mut chamber_best: Option<usize> = None;
            for pdir in &chamber.project_dirs {
                let canon = pdir.canonicalize().unwrap_or_else(|_| pdir.clone());
                if canonical_cwd.starts_with(&canon) {
                    let depth = canon.components().count();
                    chamber_best = Some(chamber_best.map_or(depth, |d| d.max(depth)));
                }
            }
            if let Some(depth) = chamber_best {
                if depth > best_depth {
                    best_depth = depth;
                    matches.clear();
                    matches.push(chamber);
                } else if depth == best_depth {
                    matches.push(chamber);
                }
            }
        }
        if matches.len() > 1 {
            let slugs: Vec<&str> = matches.iter().map(|c| c.slug.as_str()).collect();
            return Err(DbError::Conflict(format!(
                "current directory matches multiple chambers ({}) — pass the chamber name explicitly",
                slugs.join(", ")
            )));
        }
        Ok(matches.into_iter().next())
    }

    /// List all chambers ordered by name.
    pub fn list_chambers(&self) -> DbResult<Vec<ChamberRecord>> {
        self.read(|conn| {
            let sql = format!("SELECT {CHAMBER_COLUMNS} FROM chambers ORDER BY name ASC, id ASC");
            query_vec(conn, &sql, [], decode_chamber)
        })
    }

    /// List chambers with a given lifecycle status (e.g. `Running` on startup).
    pub fn list_chambers_by_status(&self, status: ChamberStatus) -> DbResult<Vec<ChamberRecord>> {
        self.read(|conn| {
            let sql = format!(
                "SELECT {CHAMBER_COLUMNS} FROM chambers WHERE status = ?1 ORDER BY name ASC, id ASC"
            );
            query_vec(conn, &sql, [status.as_str()], decode_chamber)
        })
    }

    /// Transition chamber lifecycle status (`running`, `stopped`, `archived`).
    pub fn set_chamber_status(&self, id: &str, status: ChamberStatus) -> DbResult<ChamberRecord> {
        let now = now_timestamp();
        self.write_tx(|tx| {
            let current = get_chamber_conn(tx, id)?
                .ok_or_else(|| DbError::NotFound(format!("chamber '{id}' not found")))?;
            if status == ChamberStatus::Archived
                && (current.status == ChamberStatus::Running || chamber_has_active_session(tx, id)?)
            {
                return Err(DbError::Conflict(
                    "Stop the chamber before archiving it".into(),
                ));
            }
            if status == ChamberStatus::Running && current.status == ChamberStatus::Archived {
                return Err(DbError::Conflict(
                    "Unarchive the chamber before launching it".into(),
                ));
            }
            let completed = if status == ChamberStatus::Running {
                0_i64
            } else {
                i64::from(current.completed)
            };
            tx.execute(
                "UPDATE chambers SET status = ?1, completed = ?2, updated_at = ?3 WHERE id = ?4",
                params![status.as_str(), completed, now, id],
            )?;
            get_chamber_conn(tx, id)?
                .ok_or_else(|| DbError::NotFound(format!("chamber '{id}' not found")))
        })
    }

    /// Mark a chamber's mission completed (from `hibernate --complete`).
    pub fn set_chamber_completed(&self, id: &str, completed: bool) -> DbResult<()> {
        let now = now_timestamp();
        self.write_tx(|tx| {
            let changed = tx.execute(
                "UPDATE chambers SET completed = ?1, updated_at = ?2 WHERE id = ?3",
                params![i64::from(completed), now, id],
            )?;
            if changed == 0 {
                return Err(DbError::NotFound(format!("chamber '{id}' not found")));
            }
            Ok(())
        })
    }

    /// Atomically update only `agent_cmd` for `id` (never overwriting concurrent
    /// edits to `project_dirs` or other columns).
    pub fn update_chamber_agent_cmd(&self, id: &str, agent_cmd: &str) -> DbResult<ChamberRecord> {
        let now = now_timestamp();
        self.write_tx(|tx| {
            let changed = tx.execute(
                "UPDATE chambers SET agent_cmd = ?1, updated_at = ?2 WHERE id = ?3",
                params![agent_cmd, now, id],
            )?;
            if changed == 0 {
                return Err(DbError::NotFound(format!("chamber '{id}' not found")));
            }
            get_chamber_conn(tx, id)?
                .ok_or_else(|| DbError::NotFound(format!("chamber '{id}' not found")))
        })
    }

    /// Atomically update only `project_dirs` for `id` (never overwriting
    /// concurrent edits to `agent_cmd` or other columns).
    pub fn update_chamber_project_dirs(
        &self,
        id: &str,
        project_dirs: &[PathBuf],
    ) -> DbResult<ChamberRecord> {
        let now = now_timestamp();
        let project_dirs_json = serde_json::to_string(project_dirs)
            .map_err(|e| DbError::Internal(anyhow::Error::new(e)))?;
        self.write_tx(|tx| {
            let changed = tx.execute(
                "UPDATE chambers SET project_dirs_json = ?1, updated_at = ?2 WHERE id = ?3",
                params![project_dirs_json, now, id],
            )?;
            if changed == 0 {
                return Err(DbError::NotFound(format!("chamber '{id}' not found")));
            }
            get_chamber_conn(tx, id)?
                .ok_or_else(|| DbError::NotFound(format!("chamber '{id}' not found")))
        })
    }

    /// Update editable chamber settings (`agent_cmd`, `max_session_duration`,
    /// `project_dirs`, `watch_dirs`, `provider`).
    pub fn update_chamber_config(
        &self,
        id: &str,
        agent_cmd: &str,
        max_session_duration: u64,
        project_dirs: &[PathBuf],
        watch_dirs: &[PathBuf],
        provider: Option<&ProviderConfig>,
    ) -> DbResult<ChamberRecord> {
        let max_dur = checked_i64(max_session_duration, "max_session_duration")?;
        let now = now_timestamp();
        let project_dirs_json = serde_json::to_string(project_dirs)
            .map_err(|e| DbError::Internal(anyhow::Error::new(e)))?;
        let watch_dirs_json = serde_json::to_string(watch_dirs)
            .map_err(|e| DbError::Internal(anyhow::Error::new(e)))?;
        let provider_json = provider
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| DbError::Internal(anyhow::Error::new(e)))?;
        self.write_tx(|tx| {
            let changed = tx.execute(
                "UPDATE chambers
                 SET agent_cmd = ?1, max_session_duration = ?2, project_dirs_json = ?3,
                     watch_dirs_json = ?4, provider_json = ?5, updated_at = ?6
                 WHERE id = ?7",
                params![
                    agent_cmd,
                    max_dur,
                    project_dirs_json,
                    watch_dirs_json,
                    provider_json,
                    now,
                    id,
                ],
            )?;
            if changed == 0 {
                return Err(DbError::NotFound(format!("chamber '{id}' not found")));
            }
            get_chamber_conn(tx, id)?
                .ok_or_else(|| DbError::NotFound(format!("chamber '{id}' not found")))
        })
    }

    /// Atomically reset a chamber's runtime state in SQLite: bumps `generation`,
    /// clears `completed`, and wipes `sessions`, `messages`, `todos`, `feedback`,
    /// and `call_requests` while preserving chamber config, `AGENTS.md`, and
    /// invite tokens. Refuses while the chamber is running, has an active session,
    /// or is referenced by an unfinished v1 migration.
    pub fn reset_chamber_state(&self, id: &str) -> DbResult<ChamberRecord> {
        let now = now_timestamp();
        self.write_tx(|tx| {
            let current = get_chamber_conn(tx, id)?
                .ok_or_else(|| DbError::NotFound(format!("chamber '{id}' not found")))?;
            if current.status == ChamberStatus::Running || chamber_has_active_session(tx, id)? {
                return Err(DbError::Conflict(
                    "Stop the chamber before resetting it".into(),
                ));
            }
            if chamber_in_unfinished_v1_migration(tx, id)? {
                return Err(DbError::Conflict(
                    "Cannot reset chamber while v1 migration is incomplete".into(),
                ));
            }
            tx.execute("DELETE FROM visitor_calls WHERE chamber_id = ?1", [id])?;
            tx.execute("DELETE FROM call_requests WHERE chamber_id = ?1", [id])?;
            tx.execute("DELETE FROM feedback WHERE chamber_id = ?1", [id])?;
            tx.execute("DELETE FROM todos WHERE chamber_id = ?1", [id])?;
            tx.execute("DELETE FROM messages WHERE chamber_id = ?1", [id])?;
            tx.execute("DELETE FROM sessions WHERE chamber_id = ?1", [id])?;
            tx.execute(
                "UPDATE chambers
                 SET generation = generation + 1, completed = 0, updated_at = ?1
                 WHERE id = ?2",
                params![now, id],
            )?;
            get_chamber_conn(tx, id)?
                .ok_or_else(|| DbError::NotFound(format!("chamber '{id}' not found")))
        })
    }

    /// Delete a stopped/archived chamber and all dependent rows via `ON DELETE CASCADE`.
    /// Refuses while the chamber is running or has an active session.
    pub fn delete_chamber(&self, id: &str) -> DbResult<ChamberRecord> {
        self.write_tx(|tx| {
            let current = get_chamber_conn(tx, id)?
                .ok_or_else(|| DbError::NotFound(format!("chamber '{id}' not found")))?;
            if current.status == ChamberStatus::Running || chamber_has_active_session(tx, id)? {
                return Err(DbError::Conflict(
                    "Stop the chamber before deleting it".into(),
                ));
            }
            if chamber_in_unfinished_v1_migration(tx, id)? {
                return Err(DbError::Conflict(
                    "Cannot delete chamber while v1 migration is incomplete".into(),
                ));
            }
            // Clear historical completed journal links only after global migration succeeded.
            tx.execute(
                "UPDATE v1_migration_journal SET chamber_id = NULL WHERE chamber_id = ?1",
                [id],
            )?;
            tx.execute("DELETE FROM chambers WHERE id = ?1", [id])?;
            Ok(current)
        })
    }

    /// Single indexed SQL query powering `GET /api/chambers` with unified
    /// owner attention counters (`unread_outbox_count`, `open_feedback_count`,
    /// `has_open_question`, `has_missed_call`) matching v1 watermark semantics.
    pub fn list_chamber_summaries(&self) -> DbResult<Vec<ChamberSummary>> {
        self.list_chamber_summaries_at(chrono::Local::now().naive_local())
    }

    /// Deterministic clock-injected variant of [`Self::list_chamber_summaries`].
    pub fn list_chamber_summaries_at(&self, now: NaiveDateTime) -> DbResult<Vec<ChamberSummary>> {
        let now_str = now.format(DB_TIMESTAMP_FMT).to_string();
        self.read(|conn| {
            let sql = "SELECT
                    c.id, c.slug, c.legacy_id, c.name, c.dir_path, c.project_dirs_json,
                    c.watch_dirs_json, c.agent_cmd, c.max_session_duration, c.provider_json,
                    c.status, c.generation, c.completed, c.created_at, c.updated_at,
                    (SELECT s.session_num FROM sessions s
                     WHERE s.chamber_id = c.id AND s.status IN ('running', 'lingering')
                     ORDER BY s.session_num DESC LIMIT 1),
                    (SELECT MAX(s.session_num) FROM sessions s WHERE s.chamber_id = c.id),
                    (SELECT MIN(t.due_at) FROM todos t
                     WHERE t.chamber_id = c.id AND t.status = 'pending' AND t.due_at IS NOT NULL),
                    (SELECT COUNT(*) FROM messages m
                     WHERE m.chamber_id = c.id AND m.direction = 'out' AND m.delivery_failed = 0 AND m.read_at IS NULL),
                    (SELECT COUNT(*) FROM feedback f
                     WHERE f.chamber_id = c.id AND f.status = 'open'),
                    EXISTS(SELECT 1 FROM messages q
                           WHERE q.chamber_id = c.id
                             AND q.direction = 'out'
                             AND q.delivery_failed = 0
                             AND q.is_question = 1
                             AND NOT EXISTS(
                                 SELECT 1 FROM messages hum
                                 WHERE hum.chamber_id = c.id
                                   AND hum.direction = 'in'
                                   AND hum.from_name NOT IN ('operator', 'cryochamber', 'agent')
                                   AND hum.created_at > q.created_at
                             )),
                    EXISTS(SELECT 1 FROM call_requests cr
                           WHERE cr.chamber_id = c.id
                             AND cr.dismissed = 0
                             AND (
                                 cr.status IN ('missed', 'declined')
                                 OR (cr.status = 'ringing' AND cr.expires_at <= ?1)
                                 OR (cr.status = 'claimed'
                                     AND cr.committed = 0
                                     AND cr.reservation_expires_at IS NOT NULL
                                     AND cr.reservation_expires_at <= ?1
                                     AND COALESCE(cr.prior_status, 'ringing') = 'ringing'
                                     AND cr.expires_at <= ?1)
                             )
                             AND NOT EXISTS(
                                 SELECT 1 FROM call_requests ans
                                 WHERE ans.chamber_id = c.id
                                   AND ans.status IN ('claimed', 'completed')
                                   AND (ans.status = 'completed'
                                        OR ans.committed = 1
                                        OR ans.reservation_expires_at IS NULL
                                        OR ans.reservation_expires_at > ?1)
                                   AND COALESCE(ans.claimed_at, ans.created_at)
                                       > COALESCE(cr.ended_at, cr.expires_at, cr.created_at)
                             )
                             AND NOT EXISTS(
                                 SELECT 1 FROM messages hum
                                 WHERE hum.chamber_id = c.id
                                   AND hum.direction = 'in'
                                   AND hum.from_name NOT IN ('operator', 'cryochamber', 'agent')
                                   AND hum.created_at > COALESCE(cr.ended_at, cr.expires_at, cr.created_at)
                             )),
                    (SELECT m.body FROM messages m
                     WHERE m.chamber_id = c.id AND m.kind != 'call_request' AND m.delivery_failed = 0
                     ORDER BY m.created_at DESC, m.rowid DESC LIMIT 1)
                 FROM chambers c
                 ORDER BY c.name ASC, c.id ASC";
            query_vec(conn, sql, [&now_str], |row| {
                let chamber = decode_chamber(row)?;
                let active_session_num = row
                    .get::<_, Option<i64>>(15)?
                    .map(|v| {
                        u32::try_from(v).map_err(|e| {
                            rusqlite::Error::FromSqlConversionFailure(
                                15,
                                rusqlite::types::Type::Integer,
                                Box::new(e),
                            )
                        })
                    })
                    .transpose()?;
                let latest_session_num = row
                    .get::<_, Option<i64>>(16)?
                    .map(|v| {
                        u32::try_from(v).map_err(|e| {
                            rusqlite::Error::FromSqlConversionFailure(
                                16,
                                rusqlite::types::Type::Integer,
                                Box::new(e),
                            )
                        })
                    })
                    .transpose()?;
                let next_due_at: Option<String> = row.get(17)?;
                let unread_outbox_count = decode_u64_col(row, 18)?;
                let open_feedback_count = decode_u64_col(row, 19)?;
                let has_open_question: i64 = row.get(20)?;
                let has_missed_call: i64 = row.get(21)?;
                let last_body: Option<String> = row.get(22)?;
                Ok(ChamberSummary {
                    chamber: ChamberSummaryInfo::from(chamber),
                    agent_running: active_session_num.is_some(),
                    active_session_num,
                    latest_session_num,
                    next_due_at,
                    unread_outbox_count,
                    open_feedback_count,
                    has_open_question: has_open_question != 0,
                    has_missed_call: has_missed_call != 0,
                    last_message_preview: last_body.map(|body| preview_line(&body)),
                })
            })
        })
    }
}

fn preview_line(body: &str) -> String {
    let first = body
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    const MAX_PREVIEW_CHARS: usize = 120;
    if first.chars().count() <= MAX_PREVIEW_CHARS {
        first.to_string()
    } else {
        let mut out: String = first.chars().take(MAX_PREVIEW_CHARS - 1).collect();
        out.push('…');
        out
    }
}
