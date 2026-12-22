//! SQLite-backed operational state store for Cryochamber v2 (`~/.cryo/cryohub.db`).
//!
//! All mutable operational state (chambers, sessions, messages, TODOs, visitor
//! feedback, outbound call requests, bearer tokens, and Web Push subscriptions)
//! lives in one WAL-mode SQLite database with strict `0600` file permissions.
//! Human- and agent-authored files (`AGENTS.md`, attached `project_dirs`,
//! immutable `attachments/`, `articles/`, and raw `agent.log`) stay plain files
//! on disk.

pub mod call_requests;
pub mod chambers;
pub mod feedback;
pub mod messages;
pub mod migrate_v1;
pub mod push;
pub mod sessions;
pub mod todos;
pub mod tokens;
pub mod visitor_calls;

use std::fmt;
use std::fs::{self, OpenOptions};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{bail, Context, Result};
use chrono::Local;
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, Transaction, TransactionBehavior};
use serde::de::DeserializeOwned;

/// Numbered forward-only SQL migrations applied in order via `PRAGMA user_version`.
const MIGRATIONS: &[(u32, &str)] = &[
    (1, include_str!("migrations/0001_init.sql")),
    (2, include_str!("migrations/0002_visitor_calls.sql")),
];

/// Current schema version expected after opening [`Db`].
pub const SCHEMA_VERSION: u32 = 2;

/// Canonical local timestamp format (`%Y-%m-%dT%H:%M:%S`) shared across DB tables.
pub const DB_TIMESTAMP_FMT: &str = "%Y-%m-%dT%H:%M:%S";

/// Return the current local timestamp formatted as [`DB_TIMESTAMP_FMT`].
pub fn now_timestamp() -> String {
    Local::now().format(DB_TIMESTAMP_FMT).to_string()
}

/// Typed domain error returned by repository operations so HTTP, IPC, and voice
/// handlers map status codes without matching error strings.
#[derive(Debug)]
pub enum DbError {
    NotFound(String),
    Conflict(String),
    Validation(String),
    StoreFull(String),
    Unauthorized(String),
    Internal(anyhow::Error),
}

impl fmt::Display for DbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(m)
            | Self::Conflict(m)
            | Self::Validation(m)
            | Self::StoreFull(m)
            | Self::Unauthorized(m) => f.write_str(m),
            Self::Internal(err) => write!(f, "{err:#}"),
        }
    }
}

impl std::error::Error for DbError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Internal(err) => Some(err.as_ref()),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for DbError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Internal(anyhow::Error::new(err))
    }
}

impl From<anyhow::Error> for DbError {
    fn from(err: anyhow::Error) -> Self {
        Self::Internal(err)
    }
}

pub type DbResult<T> = std::result::Result<T, DbError>;

/// Cloneable, thread-safe handle to Cryochamber's SQLite operational store.
///
/// Writes serialize through a dedicated WAL writer connection using
/// `BEGIN IMMEDIATE` transactions (eliminating `SQLITE_BUSY_SNAPSHOT` lock
/// upgrades). For file-backed databases, reads use a separate read-only WAL
/// connection so concurrent readers do not block on an active write transaction.
#[derive(Clone)]
pub struct Db {
    path: Option<PathBuf>,
    writer: Arc<Mutex<Connection>>,
    reader: Arc<Mutex<Connection>>,
}

impl fmt::Debug for Db {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Db").field("path", &self.path).finish()
    }
}

impl Db {
    /// Open (or create) a file-backed SQLite database at `path` with mode `0600`,
    /// WAL journaling, foreign keys enabled, and forward migrations applied.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        ensure_secure_db_path(path)?;

        let mut writer = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .with_context(|| format!("failed to open SQLite database at {}", path.display()))?;

        configure_writer(&writer, true)?;
        run_migrations(&mut writer)?;
        harden_sidecar_permissions(path);

        let reader = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .with_context(|| {
            format!(
                "failed to open read-only SQLite connection at {}",
                path.display()
            )
        })?;
        configure_reader(&reader)?;

        Ok(Self {
            path: Some(path.to_path_buf()),
            writer: Arc::new(Mutex::new(writer)),
            reader: Arc::new(Mutex::new(reader)),
        })
    }

    /// Open an isolated in-memory SQLite database with all migrations applied.
    /// Intended for fast deterministic unit tests.
    pub fn open_in_memory() -> Result<Self> {
        let mut conn = Connection::open_in_memory().context("failed to open in-memory SQLite")?;
        configure_writer(&conn, false)?;
        run_migrations(&mut conn)?;
        let shared = Arc::new(Mutex::new(conn));
        Ok(Self {
            path: None,
            writer: Arc::clone(&shared),
            reader: shared,
        })
    }

    /// Filesystem path of this database (`None` for in-memory test DBs).
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Current SQLite `PRAGMA user_version`.
    pub fn schema_version(&self) -> Result<u32> {
        self.read(|conn| {
            let v: u32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
            Ok(v)
        })
        .map_err(anyhow::Error::new)
    }

    /// Execute a read-only closure against the WAL reader connection.
    pub fn read<T>(&self, f: impl FnOnce(&Connection) -> DbResult<T>) -> DbResult<T> {
        let conn = self
            .reader
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        f(&conn)
    }

    /// Execute a write closure inside a `BEGIN IMMEDIATE` transaction.
    /// Rolls back automatically if the closure returns `Err`.
    pub fn write_tx<T>(&self, f: impl FnOnce(&Transaction<'_>) -> DbResult<T>) -> DbResult<T> {
        let mut conn = self
            .writer
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let result = f(&tx)?;
        tx.commit()?;
        Ok(result)
    }

    /// Offload a synchronous DB operation onto Tokio's blocking pool so async
    /// HTTP, SSE, and voice handlers never stall reactor threads.
    pub async fn run_blocking<T, F>(&self, f: F) -> DbResult<T>
    where
        T: Send + 'static,
        F: FnOnce(&Db) -> DbResult<T> + Send + 'static,
    {
        let db = self.clone();
        tokio::task::spawn_blocking(move || f(&db))
            .await
            .map_err(|e| DbError::Internal(anyhow::anyhow!("DB blocking task panicked: {e}")))?
    }

    /// Read a value from the `meta` key-value table.
    pub fn get_meta(&self, key: &str) -> DbResult<Option<String>> {
        self.read(|conn| get_meta_conn(conn, key))
    }

    /// Upsert a value in the `meta` key-value table.
    pub fn set_meta(&self, key: &str, value: &str) -> DbResult<()> {
        self.write_tx(|tx| set_meta_conn(tx, key, value))
    }
}

pub(crate) fn get_meta_conn(conn: &Connection, key: &str) -> DbResult<Option<String>> {
    let val = conn
        .query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| {
            row.get(0)
        })
        .optional()?;
    Ok(val)
}

pub(crate) fn set_meta_conn(conn: &Connection, key: &str, value: &str) -> DbResult<()> {
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        rusqlite::params![key, value],
    )?;
    Ok(())
}

/// Prepare `sql`, map every row through `decode`, and collect into a `Vec<T>`.
pub(crate) fn query_vec<T, P, F>(
    conn: &Connection,
    sql: &str,
    params: P,
    decode: F,
) -> DbResult<Vec<T>>
where
    P: rusqlite::Params,
    F: FnMut(&Row<'_>) -> rusqlite::Result<T>,
{
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt
        .query_map(params, decode)?
        .collect::<rusqlite::Result<Vec<T>>>()?;
    Ok(rows)
}

/// Decode a JSON-serialized TEXT column at index `idx`.
pub(crate) fn decode_json_col<T: DeserializeOwned>(
    row: &Row<'_>,
    idx: usize,
) -> rusqlite::Result<T> {
    let raw: String = row.get(idx)?;
    serde_json::from_str(&raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(idx, rusqlite::types::Type::Text, Box::new(e))
    })
}

/// Decode an optional JSON-serialized TEXT column at index `idx`.
pub(crate) fn decode_opt_json_col<T: DeserializeOwned>(
    row: &Row<'_>,
    idx: usize,
) -> rusqlite::Result<Option<T>> {
    let raw: Option<String> = row.get(idx)?;
    match raw {
        Some(s) => serde_json::from_str(&s).map(Some).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(idx, rusqlite::types::Type::Text, Box::new(e))
        }),
        None => Ok(None),
    }
}

/// Decode a constrained TEXT enum column at index `idx` via `parse`.
pub(crate) fn decode_enum_col<T>(
    row: &Row<'_>,
    idx: usize,
    parse: impl FnOnce(&str) -> DbResult<T>,
) -> rusqlite::Result<T> {
    let raw: String = row.get(idx)?;
    parse(&raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(idx, rusqlite::types::Type::Text, Box::new(e))
    })
}

/// Checked conversion from non-negative SQLite `INTEGER` to `u32`.
pub(crate) fn decode_u32_col(row: &Row<'_>, idx: usize) -> rusqlite::Result<u32> {
    let v: i64 = row.get(idx)?;
    u32::try_from(v).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(idx, rusqlite::types::Type::Integer, Box::new(e))
    })
}

/// Checked conversion from non-negative SQLite `INTEGER` to `u64`.
pub(crate) fn decode_u64_col(row: &Row<'_>, idx: usize) -> rusqlite::Result<u64> {
    let v: i64 = row.get(idx)?;
    u64::try_from(v).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(idx, rusqlite::types::Type::Integer, Box::new(e))
    })
}

/// Checked conversion from `u64` to SQLite signed `i64`.
pub(crate) fn checked_i64(val: u64, field: &str) -> DbResult<i64> {
    i64::try_from(val)
        .map_err(|_| DbError::Validation(format!("{field} value {val} exceeds i64::MAX")))
}

/// Resolve the default v2 Cryohub home directory (`$CRYO_HOME` or `~/.cryo`).
pub fn default_cryo_home() -> Result<PathBuf> {
    if let Some(raw) = std::env::var_os("CRYO_HOME") {
        if !raw.is_empty() {
            let p = PathBuf::from(&raw);
            if !p.is_absolute() {
                bail!("CRYO_HOME must be an absolute path (got '{}')", p.display());
            }
            return Ok(p);
        }
    }
    let home = dirs::home_dir().context("HOME directory could not be determined")?;
    Ok(home.join(".cryo"))
}

/// Default SQLite database path (`<CRYO_HOME>/cryohub.db`).
pub fn default_db_path() -> Result<PathBuf> {
    Ok(default_cryo_home()?.join("cryohub.db"))
}

/// Default managed chambers root (`<CRYO_HOME>/chambers`).
pub fn default_chambers_root() -> Result<PathBuf> {
    Ok(default_cryo_home()?.join("chambers"))
}

/// Reject symlinks, ensure parent directory exists with restrictive permissions
/// (`0700` when newly created), and pre-create/chmod the DB file to `0600` so
/// bearer tokens and VAPID keys inside `cryohub.db` are never group/world-readable.
/// Handles concurrent initializers racing on `create_new` safely.
fn ensure_secure_db_path(path: &Path) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .context("SQLite database path must have a parent directory")?;
    if !parent.exists() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create DB directory {}", parent.display()))?;
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
    }

    match OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)
    {
        Ok(_) => return Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(err) => {
            return Err(err)
                .with_context(|| format!("failed to create 0600 DB file {}", path.display()));
        }
    }

    // Existing path (or created concurrently by another opener): verify regular non-symlink file.
    let meta = fs::symlink_metadata(path)
        .with_context(|| format!("failed to inspect DB path {}", path.display()))?;
    if meta.file_type().is_symlink() {
        bail!(
            "refusing to open symlinked SQLite database path: {}",
            path.display()
        );
    }
    if !meta.file_type().is_file() {
        bail!(
            "refusing to open non-regular SQLite database path: {}",
            path.display()
        );
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .with_context(|| format!("failed to enforce 0600 permissions on {}", path.display()))?;
    Ok(())
}

fn harden_sidecar_permissions(path: &Path) {
    let base = path.as_os_str().to_os_string();
    for suffix in ["-wal", "-shm"] {
        let mut sidecar = base.clone();
        sidecar.push(suffix);
        let p = PathBuf::from(sidecar);
        if let Ok(meta) = fs::symlink_metadata(&p) {
            if meta.file_type().is_file() {
                let _ = fs::set_permissions(&p, fs::Permissions::from_mode(0o600));
            }
        }
    }
}

fn configure_writer(conn: &Connection, file_backed: bool) -> Result<()> {
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;",
    )
    .context("failed to apply base SQLite pragmas")?;
    if file_backed {
        // Switching journal_mode to WAL can return SQLITE_BUSY immediately
        // during concurrent first-open lock upgrades; retry with bounded jitter
        // and verify the returned mode is actually `wal`.
        let mut mode = String::new();
        let mut last_err = None;
        for attempt in 0..25_u64 {
            match conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get::<_, String>(0)) {
                Ok(m) => {
                    mode = m;
                    last_err = None;
                    break;
                }
                Err(err)
                    if matches!(
                        err,
                        rusqlite::Error::SqliteFailure(inner, _)
                            if inner.code == rusqlite::ErrorCode::DatabaseBusy
                                || inner.code == rusqlite::ErrorCode::DatabaseLocked
                    ) =>
                {
                    last_err = Some(err);
                    std::thread::sleep(std::time::Duration::from_millis(10 + attempt * 5));
                }
                Err(err) => return Err(err).context("failed to enable SQLite WAL mode"),
            }
        }
        if let Some(err) = last_err {
            return Err(err).context("timed out enabling SQLite WAL mode under contention");
        }
        if !mode.eq_ignore_ascii_case("wal") {
            bail!("SQLite refused WAL journal mode (active mode: '{mode}')");
        }
        // `synchronous = FULL` ensures terminal inbox claims and TODO transitions
        // survive OS crashes and power loss, matching v1's fsync durability contract.
        conn.execute_batch("PRAGMA synchronous = FULL;")
            .context("failed to enable SQLite synchronous=FULL")?;
    }
    Ok(())
}

fn configure_reader(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;
         PRAGMA query_only = ON;",
    )
    .context("failed to configure SQLite reader connection")?;
    Ok(())
}

/// Apply pending forward migrations inside a single `BEGIN IMMEDIATE`
/// transaction so two concurrent openers never race on `PRAGMA user_version`.
fn run_migrations(conn: &mut Connection) -> Result<()> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .context("failed to acquire exclusive migration transaction")?;
    let mut current: u32 = tx
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .context("failed to read PRAGMA user_version")?;
    if current > SCHEMA_VERSION {
        bail!(
            "SQLite database schema version {current} is newer than supported version {SCHEMA_VERSION}; upgrade cryohub first"
        );
    }
    for &(version, sql) in MIGRATIONS {
        if version <= current {
            continue;
        }
        tx.execute_batch(sql)
            .with_context(|| format!("failed to execute SQL migration {version}"))?;
        tx.execute_batch(&format!("PRAGMA user_version = {version};"))
            .with_context(|| format!("failed to update PRAGMA user_version to {version}"))?;
        current = version;
    }
    tx.commit()
        .context("failed to commit SQLite schema migrations")?;
    Ok(())
}

#[cfg(test)]
#[path = "../unit_tests/db.rs"]
mod tests;
