//! Non-destructive, 3-phase resumable v1 → v2 importer into SQLite (`cryohub.db`).
//!
//! Phases (persisted per legacy chamber in `v1_migration_journal`):
//! 1. **Prepare (`prepared`)**: bind source identity `(src_dev, src_ino)`, layout
//!    (`is_managed_in_place`), target root, `AGENTS.md` ownership (`agents_md_owned`),
//!    and discovery status (`archived`, `intended_running`); copy `plan.md -> AGENTS.md`
//!    and `messages/attachments/` via pinned `O_NOFOLLOW` traversal, `0o600` staging,
//!    `sync_all`, and descriptor-relative no-replace `linkat` publication.
//! 2. **Import (`imported`)**: acquire v1 `.lifecycle.lock -> .daemon.lock ->
//!    .reset.lock` (managed dirs) or probe `.daemon.lock` + live voice claim leases
//!    (external repos), capture a complete SHA-256 + mailbox-mtime `SourceFingerprint`,
//!    validate all v1 inputs strictly, verify fingerprint stability, and commit all
//!    records + `source_fingerprint` in ONE SQLite transaction.
//! 3. **Finalize (`completed`)**: re-verify source identity, stability, fingerprint,
//!    and workspace copies; for in-place managed chambers ONLY, archive legacy state
//!    files into `.cryo-v1-backup/` bound to `source_fingerprint` (`cryo.toml` LAST,
//!    descriptor-relative no-replace publication, identity-preserving removal, `sync_dir`).
//! 4. **Consistent global cutover**: hold token, push, and managed chamber locks
//!    across token/push reconciliation, final journal/chamber/disk verification,
//!    and `v1_migrated_at` publication.

mod fs_ops;
mod records;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use rusqlite::{params, OptionalExtension};

use crate::db::chambers::validate_slug;
use crate::db::{now_timestamp, query_vec, Db, DbError, DbResult};
use crate::hub::discovery::{canonical_scope, encode_id};
use crate::hub::tokens::tokens_lock_path;
use crate::persistence::FileLock;
use crate::registry::{inspect_chamber_config_presence, ConfigPresence, DaemonEntry};

use self::fs_ops::{
    acquire_managed_v1_locks, capture_source_fingerprint, capture_verified_source_pin,
    finalize_managed_backup, inspect_optional_regular_file, prepare_chamber_workspace,
    reject_interrupted_tx_artifacts_in_path, validate_source_stability_pin,
    verify_imported_source_unchanged, verify_workspace_copies_intact, SourceFingerprint,
};
use self::records::{
    import_push_locked, import_snapshot_tx, import_tokens_locked, load_validated_snapshot,
    push_lock_path,
};

pub const META_V1_MIGRATED_AT: &str = "v1_migrated_at";
const META_V1_TARGET_ROOT: &str = "v1_migration_target_root";
const META_V1_TOKENS_PATH: &str = "v1_migration_tokens_path";
const META_V1_PUSH_PATH: &str = "v1_migration_push_path";

/// Filesystem locations inspected by [`migrate_v1_into_db`].
#[derive(Debug, Clone)]
pub struct V1MigrationSources {
    /// Directory containing v1 registry `*.json` entries (may equal `target_chambers_root`).
    pub registry_dir: PathBuf,
    /// Target v2 managed chambers root (e.g. `~/.cryo/chambers`).
    pub target_chambers_root: PathBuf,
    /// Optional path to legacy `cryohub-tokens.json`.
    pub tokens_path: Option<PathBuf>,
    /// Optional path to legacy `cryohub-push.json`.
    pub push_path: Option<PathBuf>,
}

/// Summary returned after running [`migrate_v1_into_db`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct V1MigrationReport {
    pub skipped_already_migrated: bool,
    pub chambers_imported: usize,
    pub messages_imported: usize,
    pub todos_imported: usize,
    pub feedback_imported: usize,
    pub call_requests_imported: usize,
    pub invites_imported: usize,
    pub owner_token_imported: bool,
    pub push_subscriptions_imported: usize,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone)]
pub(super) struct DiscoveredV1Chamber {
    pub source_dir: PathBuf,
    pub archived: bool,
    pub intended_running: bool,
}

#[derive(Debug, Clone)]
struct JournalRow {
    legacy_id: String,
    src_dir: PathBuf,
    slug: String,
    target_dir: PathBuf,
    chamber_id: Option<String>,
    is_managed_in_place: bool,
    src_dev: Option<u64>,
    src_ino: Option<u64>,
    agents_md_owned: bool,
    archived: bool,
    intended_running: bool,
    source_fingerprint: Option<String>,
    phase: String,
}

impl JournalRow {
    fn expected_dev_ino(&self) -> Option<(u64, u64)> {
        match (self.src_dev, self.src_ino) {
            (Some(d), Some(i)) => Some((d, i)),
            _ => None,
        }
    }
}

/// Run the strict, non-destructive, resumable v1 → v2 migration into `db`.
pub fn migrate_v1_into_db(db: &Db, sources: &V1MigrationSources) -> Result<V1MigrationReport> {
    migrate_v1_into_db_with_extra_root(db, sources, None)
}

/// Like [`migrate_v1_into_db`], additionally scanning an optional legacy custom
/// `chamber_root` (from `cryohub.toml`) alongside `registry_dir` and
/// `target_chambers_root`.
pub fn migrate_v1_into_db_with_extra_root(
    db: &Db,
    sources: &V1MigrationSources,
    extra_source_root: Option<&Path>,
) -> Result<V1MigrationReport> {
    if db.get_meta(META_V1_MIGRATED_AT)?.is_some() {
        return Ok(V1MigrationReport {
            skipped_already_migrated: true,
            ..Default::default()
        });
    }

    fs::create_dir_all(&sources.target_chambers_root).with_context(|| {
        format!(
            "failed to create target chambers root {}",
            sources.target_chambers_root.display()
        )
    })?;
    let canonical_root = sources
        .target_chambers_root
        .canonicalize()
        .unwrap_or_else(|_| sources.target_chambers_root.clone());

    let _mig_lock = FileLock::lock_exclusive(&canonical_root.join(".v1-migrate.lock"))
        .context("failed to acquire v1 migration lock")?;

    if db.get_meta(META_V1_MIGRATED_AT)?.is_some() {
        return Ok(V1MigrationReport {
            skipped_already_migrated: true,
            ..Default::default()
        });
    }

    // Bind and verify stable target root and global store paths across retries.
    bind_or_verify_migration_sources(db, &canonical_root, sources)?;

    let mut report = V1MigrationReport::default();

    // 1. Resume any unfinished journal entries FIRST, independently of discovery.
    let incomplete_journal = list_incomplete_journal_rows(db)?;
    let mut handled_legacy_ids: HashSet<String> = HashSet::new();
    for jrow in incomplete_journal {
        let entry = DiscoveredV1Chamber {
            source_dir: jrow.src_dir.clone(),
            archived: jrow.archived,
            intended_running: jrow.intended_running,
        };
        let _ = migrate_one_chamber(db, &entry, &jrow.legacy_id, &canonical_root, &mut report)?;
        handled_legacy_ids.insert(jrow.legacy_id);
    }

    // 2. Discover remaining v1 chambers using coordinated config-presence checks.
    let discovered = discover_v1_chambers(sources, &canonical_root, extra_source_root)?;
    for entry in &discovered {
        let legacy_id = encode_id(&entry.source_dir);
        if handled_legacy_ids.contains(&legacy_id) {
            continue;
        }
        let _ = migrate_one_chamber(db, entry, &legacy_id, &canonical_root, &mut report)?;
        handled_legacy_ids.insert(legacy_id);
    }

    // 3. Build legacy authorization scope map EXCLUSIVELY from verified migration
    //    journal bindings (never from unverified or non-legacy DB chambers).
    let legacy_scope_to_id = build_verified_legacy_scope_map(db)?;

    // 4–6. Acquire token + push locks and HOLD them through reconciliation, final
    //      verified journal/disk cutover audit, and `v1_migrated_at` publication.
    let _tokens_lock = match &sources.tokens_path {
        Some(p) if p.parent().is_some_and(Path::is_dir) => Some(
            FileLock::lock_exclusive(&tokens_lock_path(p))
                .with_context(|| format!("failed locking {}", p.display()))?,
        ),
        _ => None,
    };
    let _push_lock = match &sources.push_path {
        Some(p) if p.parent().is_some_and(Path::is_dir) => Some(
            FileLock::lock_exclusive(&push_lock_path(p))
                .with_context(|| format!("failed locking {}", p.display()))?,
        ),
        _ => None,
    };

    if let Some(tokens_path) = &sources.tokens_path {
        import_tokens_locked(db, tokens_path, &legacy_scope_to_id, &mut report)?;
    }

    if let Some(push_path) = &sources.push_path {
        import_push_locked(db, push_path, &mut report)?;
    }

    // Hold managed chamber locks across final verification AND global completion marker.
    let _held_managed_locks = verify_all_journal_entries_before_completion(db, &canonical_root)?;

    db.set_meta(META_V1_MIGRATED_AT, &now_timestamp())?;
    Ok(report)
}

fn normalize_store_path(path: &Path) -> String {
    match path.parent().and_then(|p| p.canonicalize().ok()) {
        Some(parent) => match path.file_name() {
            Some(fname) => parent.join(fname).to_string_lossy().into_owned(),
            None => path.to_string_lossy().into_owned(),
        },
        None => path.to_string_lossy().into_owned(),
    }
}

fn bind_or_verify_migration_sources(
    db: &Db,
    canonical_root: &Path,
    sources: &V1MigrationSources,
) -> Result<()> {
    let root_str = canonical_root.to_string_lossy().into_owned();
    let has_existing_journal = !list_all_journal_rows(db)?.is_empty();

    if let Some(prev_root) = db.get_meta(META_V1_TARGET_ROOT)? {
        if prev_root != root_str {
            bail!(
                "v1 migration target_chambers_root changed between attempts (was '{prev_root}', now '{root_str}'); refusing inconsistent resume"
            );
        }
    } else if has_existing_journal {
        // Test or pre-seeded journal without meta target root: bind now after verifying rows.
        db.set_meta(META_V1_TARGET_ROOT, &root_str)?;
    } else {
        db.set_meta(META_V1_TARGET_ROOT, &root_str)?;
    }

    // Verify configured tokens_path cannot silently disappear or switch across retries.
    match (
        db.get_meta(META_V1_TOKENS_PATH)?,
        sources.tokens_path.as_deref(),
    ) {
        (Some(prev), None) => {
            bail!(
                "v1 migration retry omitted previously configured tokens_path '{prev}'; pass the same store to reconcile authorization safely"
            );
        }
        (Some(prev), Some(curr)) => {
            let curr_norm = normalize_store_path(curr);
            if prev != curr_norm {
                bail!(
                    "v1 migration tokens_path changed between attempts (was '{prev}', now '{curr_norm}')"
                );
            }
        }
        (None, None) if db.has_imported_v1_tokens()? => {
            bail!("v1 migration retry omitted tokens_path even though v1 tokens were previously imported");
        }
        (None, Some(curr)) => {
            if curr.exists() || db.has_imported_v1_tokens()? {
                db.set_meta(META_V1_TOKENS_PATH, &normalize_store_path(curr))?;
            }
        }
        (None, None) => {}
    }

    // Verify configured push_path cannot silently disappear or switch across retries.
    match (
        db.get_meta(META_V1_PUSH_PATH)?,
        sources.push_path.as_deref(),
    ) {
        (Some(prev), None) => {
            bail!(
                "v1 migration retry omitted previously configured push_path '{prev}'; pass the same store to reconcile push state safely"
            );
        }
        (Some(prev), Some(curr)) => {
            let curr_norm = normalize_store_path(curr);
            if prev != curr_norm {
                bail!(
                    "v1 migration push_path changed between attempts (was '{prev}', now '{curr_norm}')"
                );
            }
        }
        (None, None) if db.has_imported_v1_push_state()? => {
            bail!("v1 migration retry omitted push_path even though v1 push state was previously imported");
        }
        (None, Some(curr)) => {
            if curr.exists() || db.has_imported_v1_push_state()? {
                db.set_meta(META_V1_PUSH_PATH, &normalize_store_path(curr))?;
            }
        }
        (None, None) => {}
    }

    Ok(())
}

/// Only skip a chamber when v1's coordinated check returns `ConfirmedAbsent`.
/// Once `Present` is observed, disappearance before reading is treated as an
/// unsettled source (fail closed) rather than silently skipped.
fn require_chamber_config_present_or_skip(dir: &Path) -> Result<bool> {
    match inspect_chamber_config_presence(dir) {
        ConfigPresence::ConfirmedAbsent => Ok(false),
        ConfigPresence::Uncertain => bail!(
            "v1 chamber '{}' has an unsettled or isolated cryo.toml configuration; reconcile before migrating",
            dir.display()
        ),
        ConfigPresence::Present => {
            if !inspect_optional_regular_file(&dir.join("cryo.toml"))? {
                bail!(
                    "v1 chamber '{}' cryo.toml disappeared or became isolated during discovery; reconcile before migrating",
                    dir.display()
                );
            }
            Ok(true)
        }
    }
}

fn discover_v1_chambers(
    sources: &V1MigrationSources,
    canonical_root: &Path,
    extra_source_root: Option<&Path>,
) -> Result<Vec<DiscoveredV1Chamber>> {
    let mut by_canon: BTreeMap<PathBuf, DiscoveredV1Chamber> = BTreeMap::new();

    reject_interrupted_tx_artifacts_in_path(&sources.registry_dir, "registry")?;

    match fs::read_dir(&sources.registry_dir) {
        Ok(entries) => {
            for entry_res in entries {
                let dir_entry = entry_res.with_context(|| {
                    format!(
                        "failed reading registry dir {}",
                        sources.registry_dir.display()
                    )
                })?;
                let path = dir_entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                if path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with('.'))
                {
                    continue;
                }
                if !inspect_optional_regular_file(&path)? {
                    continue;
                }
                let raw = fs::read_to_string(&path)
                    .with_context(|| format!("failed reading registry entry {}", path.display()))?;
                let entry: DaemonEntry = serde_json::from_str(&raw)
                    .with_context(|| format!("corrupt registry entry {}", path.display()))?;
                let src = PathBuf::from(&entry.dir);
                // Match v1 `registry.rs:651-696`: resolve valid registered directory aliases
                // (symlinks pointing to real chamber directories) to their canonical target.
                match fs::metadata(&src) {
                    Ok(meta) if meta.is_dir() => {}
                    Ok(_) => continue,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(e) => {
                        return Err(e).with_context(|| {
                            format!("failed inspecting registered chamber {}", src.display())
                        });
                    }
                }
                let canon = src.canonicalize().with_context(|| {
                    format!("failed canonicalizing registered chamber {}", src.display())
                })?;
                if !require_chamber_config_present_or_skip(&canon)? {
                    continue;
                }
                if let Some(pid) = entry.pid {
                    if crate::process::is_pid_alive(pid) {
                        bail!(
                            "v1 chamber '{}' still has a live daemon (PID {pid}); stop it before migrating",
                            canon.display()
                        );
                    }
                }
                by_canon.insert(
                    canon.clone(),
                    DiscoveredV1Chamber {
                        source_dir: canon,
                        archived: entry.archived,
                        intended_running: entry.pid.is_some() && !entry.archived,
                    },
                );
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(err).with_context(|| {
                format!(
                    "failed opening registry dir {}",
                    sources.registry_dir.display()
                )
            });
        }
    }

    let mut scan_roots = vec![canonical_root.to_path_buf()];
    if let Some(extra) = extra_source_root {
        let extra_canon = extra.canonicalize().unwrap_or_else(|_| extra.to_path_buf());
        if extra_canon != canonical_root && extra_canon.is_dir() {
            scan_roots.push(extra_canon);
        }
    }
    for root in scan_roots {
        match fs::read_dir(&root) {
            Ok(entries) => {
                for entry_res in entries {
                    let dir_entry = entry_res.with_context(|| {
                        format!("failed reading chambers root {}", root.display())
                    })?;
                    let path = dir_entry.path();
                    if path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with('.'))
                    {
                        continue;
                    }
                    let meta = fs::symlink_metadata(&path)?;
                    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                        continue;
                    }
                    if !require_chamber_config_present_or_skip(&path)? {
                        continue;
                    }
                    let canon = path.canonicalize().unwrap_or(path);
                    by_canon
                        .entry(canon.clone())
                        .or_insert(DiscoveredV1Chamber {
                            source_dir: canon,
                            archived: false,
                            intended_running: false,
                        });
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("failed opening chambers root {}", root.display()));
            }
        }
    }

    Ok(by_canon.into_values().collect())
}

const JOURNAL_COLUMNS: &str = "legacy_id, src_dir, slug, target_dir, chamber_id, \
    is_managed_in_place, src_dev, src_ino, agents_md_owned, \
    archived, intended_running, source_fingerprint, phase";

fn decode_journal_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<JournalRow> {
    let src_dev = r.get::<_, Option<i64>>(6)?.map(|v| v as u64);
    let src_ino = r.get::<_, Option<i64>>(7)?.map(|v| v as u64);
    Ok(JournalRow {
        legacy_id: r.get(0)?,
        src_dir: PathBuf::from(r.get::<_, String>(1)?),
        slug: r.get(2)?,
        target_dir: PathBuf::from(r.get::<_, String>(3)?),
        chamber_id: r.get(4)?,
        is_managed_in_place: r.get::<_, i64>(5)? != 0,
        src_dev,
        src_ino,
        agents_md_owned: r.get::<_, i64>(8)? != 0,
        archived: r.get::<_, i64>(9)? != 0,
        intended_running: r.get::<_, i64>(10)? != 0,
        source_fingerprint: r.get(11)?,
        phase: r.get(12)?,
    })
}

fn load_journal_row(db: &Db, legacy_id: &str) -> DbResult<Option<JournalRow>> {
    let sql = format!("SELECT {JOURNAL_COLUMNS} FROM v1_migration_journal WHERE legacy_id = ?1");
    db.read(|conn| {
        conn.query_row(&sql, [legacy_id], decode_journal_row)
            .optional()
            .map_err(DbError::from)
    })
}

fn list_incomplete_journal_rows(db: &Db) -> DbResult<Vec<JournalRow>> {
    let sql = format!(
        "SELECT {JOURNAL_COLUMNS} FROM v1_migration_journal \
         WHERE phase != 'completed' ORDER BY legacy_id ASC"
    );
    db.read(|conn| query_vec(conn, &sql, [], decode_journal_row))
}

fn list_all_journal_rows(db: &Db) -> DbResult<Vec<JournalRow>> {
    let sql = format!("SELECT {JOURNAL_COLUMNS} FROM v1_migration_journal ORDER BY legacy_id ASC");
    db.read(|conn| query_vec(conn, &sql, [], decode_journal_row))
}

/// Verify that a journal row's bound SQLite chamber exists and matches its exact
/// `legacy_id`, `slug`, and `target_dir`.
fn verify_journal_chamber_binding(db: &Db, jrow: &JournalRow) -> Result<String> {
    let cid = jrow.chamber_id.as_deref().ok_or_else(|| {
        anyhow::anyhow!(
            "migration journal for '{}' in phase '{}' has no chamber_id",
            jrow.legacy_id,
            jrow.phase
        )
    })?;
    let Some(ch) = db.get_chamber(cid)? else {
        bail!(
            "migration journal for '{}' points to missing SQLite chamber '{cid}'",
            jrow.legacy_id
        );
    };
    if ch.legacy_id.as_deref() != Some(jrow.legacy_id.as_str())
        || ch.slug != jrow.slug
        || ch.dir_path != jrow.target_dir
    {
        bail!(
            "migration journal binding mismatch for '{}': journal=(slug='{}', target='{}') vs chamber=(id='{}', legacy_id={:?}, slug='{}', dir='{}')",
            jrow.legacy_id,
            jrow.slug,
            jrow.target_dir.display(),
            ch.id,
            ch.legacy_id,
            ch.slug,
            ch.dir_path.display()
        );
    }
    Ok(ch.id)
}

/// Build the legacy authorization scope map EXCLUSIVELY from verified migration
/// journal rows joined to their exact bound SQLite chambers.
fn build_verified_legacy_scope_map(db: &Db) -> Result<HashMap<String, String>> {
    let mut map = HashMap::new();
    for jrow in list_all_journal_rows(db)? {
        let cid = verify_journal_chamber_binding(db, &jrow)?;
        map.insert(canonical_scope(&jrow.legacy_id), cid);
    }
    Ok(map)
}

fn migrate_one_chamber(
    db: &Db,
    entry: &DiscoveredV1Chamber,
    legacy_id: &str,
    canonical_root: &Path,
    report: &mut V1MigrationReport,
) -> Result<String> {
    let existing_row = load_journal_row(db, legacy_id)?;

    let (jrow, src_pin, _managed_locks) = match existing_row {
        Some(row) => {
            if row.phase == "completed" {
                let cid = verify_journal_chamber_binding(db, &row)?;
                return Ok(cid);
            }
            // Validate layout consistency and source identity (NO symlink following!)
            // BEFORE acquiring any writable locks or modifying anything!
            if row.is_managed_in_place && row.src_dir.parent() != Some(canonical_root) {
                bail!(
                    "managed migration journal for '{}' no longer resides under target root '{}'",
                    row.legacy_id,
                    canonical_root.display()
                );
            }
            if !row.is_managed_in_place && canonical_root.starts_with(&row.src_dir) {
                bail!(
                    "refusing migration: target chambers root '{}' is nested inside external chamber '{}'",
                    canonical_root.display(),
                    row.src_dir.display()
                );
            }
            let src_pin = capture_verified_source_pin(&row.src_dir, row.expected_dev_ino())?;
            let managed_locks = if row.is_managed_in_place {
                Some(acquire_managed_v1_locks(&src_pin)?)
            } else {
                None
            };
            (row, src_pin, managed_locks)
        }
        None => {
            let src_dir = &entry.source_dir;
            let is_managed_in_place = src_dir.parent().is_some_and(|p| p == canonical_root);
            if !is_managed_in_place && canonical_root.starts_with(src_dir) {
                bail!(
                    "refusing migration: target chambers root '{}' is nested inside external chamber '{}'",
                    canonical_root.display(),
                    src_dir.display()
                );
            }
            let src_pin = capture_verified_source_pin(src_dir, None)?;
            let managed_locks = if is_managed_in_place {
                Some(acquire_managed_v1_locks(&src_pin)?)
            } else {
                None
            };

            // Refuse if ANY pre-existing SQLite chamber already claims this legacy_id.
            let legacy_collision: bool = db.read(|conn| {
                let exists: bool = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM chambers WHERE legacy_id = ?1)",
                    [legacy_id],
                    |r| r.get(0),
                )?;
                Ok(exists)
            })?;
            if legacy_collision {
                bail!(
                    "refusing v1 migration for '{legacy_id}': chamber with this legacy_id already exists without a migration journal entry"
                );
            }

            validate_source_stability_pin(&src_pin, is_managed_in_place)?;
            let raw_name = src_dir
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("chamber");
            let slug = allocate_unique_slug(db, canonical_root, raw_name, is_managed_in_place)?;
            let target_dir = if is_managed_in_place {
                src_dir.clone()
            } else {
                canonical_root.join(&slug)
            };
            let agents_md_owned =
                !is_managed_in_place || !src_pin.child_exists_nofollow("AGENTS.md")?;
            let (src_dev, src_ino) = match src_pin.dir_id() {
                Some((d, i)) => (Some(d), Some(i)),
                None => (None, None),
            };
            let now = now_timestamp();
            db.write_tx(|tx| {
                tx.execute(
                    "INSERT INTO v1_migration_journal (
                        legacy_id, src_dir, slug, target_dir, chamber_id,
                        is_managed_in_place, src_dev, src_ino, agents_md_owned,
                        archived, intended_running, source_fingerprint, phase, updated_at
                     ) VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?6, ?7, ?8, ?9, ?10, NULL, 'prepared', ?11)",
                    params![
                        legacy_id,
                        src_dir.to_string_lossy().as_ref(),
                        slug,
                        target_dir.to_string_lossy().as_ref(),
                        i64::from(is_managed_in_place),
                        src_dev.map(|v| v as i64),
                        src_ino.map(|v| v as i64),
                        i64::from(agents_md_owned),
                        i64::from(entry.archived),
                        i64::from(entry.intended_running),
                        now,
                    ],
                )?;
                Ok(())
            })?;
            let row = JournalRow {
                legacy_id: legacy_id.to_string(),
                src_dir: src_dir.clone(),
                slug,
                target_dir,
                chamber_id: None,
                is_managed_in_place,
                src_dev,
                src_ino,
                agents_md_owned,
                archived: entry.archived,
                intended_running: entry.intended_running,
                source_fingerprint: None,
                phase: "prepared".to_string(),
            };
            (row, src_pin, managed_locks)
        }
    };

    let (chamber_id, recorded_fp) = if jrow.phase == "prepared" {
        validate_source_stability_pin(&src_pin, jrow.is_managed_in_place)?;
        let pre_fp = capture_source_fingerprint(&src_pin)?;
        prepare_chamber_workspace(
            &src_pin,
            &jrow.target_dir,
            jrow.is_managed_in_place,
            jrow.agents_md_owned,
        )?;
        let snapshot = load_validated_snapshot(
            &src_pin,
            entry,
            legacy_id,
            &jrow.slug,
            &jrow.target_dir,
            jrow.is_managed_in_place,
        )?;
        let post_fp = capture_source_fingerprint(&src_pin)?;
        if pre_fp != post_fp {
            bail!(
                "v1 chamber '{}' changed concurrently while snapshotting; stop v1 writers and retry",
                jrow.src_dir.display()
            );
        }
        let fp_json =
            serde_json::to_string(&post_fp).context("failed serializing v1 source fingerprint")?;
        let counts = import_snapshot_tx(db, &snapshot, &fp_json)?;
        report.chambers_imported += 1;
        report.messages_imported += counts.messages;
        report.todos_imported += counts.todos;
        report.feedback_imported += counts.feedback;
        report.call_requests_imported += counts.call_requests;
        (counts.chamber_id, post_fp)
    } else {
        validate_source_stability_pin(&src_pin, jrow.is_managed_in_place)?;
        let cid = verify_journal_chamber_binding(db, &jrow)?;
        let fp_raw = jrow.source_fingerprint.as_deref().ok_or_else(|| {
            anyhow::anyhow!(
                "migration journal for '{legacy_id}' is in phase '{}' without a recorded source_fingerprint",
                jrow.phase
            )
        })?;
        let recorded: SourceFingerprint = serde_json::from_str(fp_raw).with_context(|| {
            format!("corrupt source_fingerprint in migration journal for '{legacy_id}'")
        })?;
        verify_imported_source_unchanged(&src_pin, &recorded, jrow.is_managed_in_place)?;
        verify_workspace_copies_intact(&jrow.target_dir, &recorded, jrow.agents_md_owned)?;
        (cid, recorded)
    };

    if jrow.is_managed_in_place {
        finalize_managed_backup(&src_pin, &recorded_fp)?;
    }

    let now = now_timestamp();
    db.write_tx(|tx| {
        tx.execute(
            "UPDATE v1_migration_journal SET phase = 'completed', chamber_id = ?1, updated_at = ?2
             WHERE legacy_id = ?3",
            params![chamber_id, now, legacy_id],
        )?;
        Ok(())
    })?;

    Ok(chamber_id)
}

/// Final pre-completion audit across EVERY journal row, returning the held managed
/// chamber locks so callers keep them locked across `set_meta(META_V1_MIGRATED_AT)`.
fn verify_all_journal_entries_before_completion(
    db: &Db,
    canonical_root: &Path,
) -> Result<Vec<(FileLock, FileLock, FileLock)>> {
    let all_rows = list_all_journal_rows(db)?;
    let mut held_locks = Vec::new();
    for jrow in all_rows {
        if jrow.phase != "completed" {
            bail!(
                "cannot complete v1 migration: journal entry '{}' remains in phase '{}'",
                jrow.legacy_id,
                jrow.phase
            );
        }
        let _ = verify_journal_chamber_binding(db, &jrow)?;
        if jrow.is_managed_in_place && jrow.src_dir.parent() != Some(canonical_root) {
            bail!(
                "cannot complete v1 migration: managed journal '{}' no longer resides under '{}'",
                jrow.legacy_id,
                canonical_root.display()
            );
        }
        let fp_raw = jrow.source_fingerprint.as_deref().ok_or_else(|| {
            anyhow::anyhow!(
                "cannot complete v1 migration: journal entry '{}' has no source_fingerprint",
                jrow.legacy_id
            )
        })?;
        let recorded: SourceFingerprint = serde_json::from_str(fp_raw).with_context(|| {
            format!(
                "corrupt source_fingerprint in migration journal for '{}'",
                jrow.legacy_id
            )
        })?;
        let src_pin = capture_verified_source_pin(&jrow.src_dir, jrow.expected_dev_ino())?;
        if jrow.is_managed_in_place {
            held_locks.push(acquire_managed_v1_locks(&src_pin)?);
        }
        validate_source_stability_pin(&src_pin, jrow.is_managed_in_place)?;
        verify_imported_source_unchanged(&src_pin, &recorded, jrow.is_managed_in_place)?;
        verify_workspace_copies_intact(&jrow.target_dir, &recorded, jrow.agents_md_owned)?;
    }
    Ok(held_locks)
}

fn allocate_unique_slug(
    db: &Db,
    target_root: &Path,
    raw_name: &str,
    in_place: bool,
) -> Result<String> {
    let base: String = raw_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = base.trim_matches(|c| c == '.' || c == '-');
    let base_slug = if trimmed.is_empty() {
        "chamber".to_string()
    } else {
        trimmed.chars().take(56).collect()
    };

    if in_place
        && validate_slug(&base_slug).is_ok()
        && !chamber_uses_slug(db, &base_slug)?
        && !journal_uses_slug(db, &base_slug)?
    {
        return Ok(base_slug);
    }

    for suffix in 0..10_000_u32 {
        let candidate = if suffix == 0 {
            base_slug.clone()
        } else {
            format!("{base_slug}-{suffix}")
        };
        if validate_slug(&candidate).is_err() {
            continue;
        }
        let dir_free = in_place || !target_root.join(&candidate).exists();
        if dir_free && !chamber_uses_slug(db, &candidate)? && !journal_uses_slug(db, &candidate)? {
            return Ok(candidate);
        }
    }
    bail!("could not allocate unique chamber slug for '{raw_name}'")
}

fn chamber_uses_slug(db: &Db, slug: &str) -> DbResult<bool> {
    db.read(|conn| {
        let used: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM chambers WHERE id = ?1 OR slug = ?1)",
            [slug],
            |r| r.get(0),
        )?;
        Ok(used)
    })
}

fn journal_uses_slug(db: &Db, slug: &str) -> DbResult<bool> {
    db.read(|conn| {
        let used: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM v1_migration_journal WHERE slug = ?1)",
            [slug],
            |r| r.get(0),
        )?;
        Ok(used)
    })
}

/// Clear the migration marker inside a test DB to exercise resumption paths.
#[cfg(test)]
pub(crate) fn clear_migrated_marker(db: &Db) -> DbResult<()> {
    db.write_tx(|tx| {
        tx.execute("DELETE FROM meta WHERE key = ?1", [META_V1_MIGRATED_AT])?;
        Ok(())
    })
}
