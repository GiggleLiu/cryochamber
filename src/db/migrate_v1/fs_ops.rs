//! Pinned (`openat`/`O_NOFOLLOW`) filesystem operations, v1 source identity and
//! stability checks, complete SHA-256 + mailbox-mtime fingerprinting, descriptor-relative
//! no-replace workspace publication, and identity-preserving managed backup.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::call_request::{
    has_any_live_claim_lease, DISPLACED_MARKER_PREFIX, RESTORE_MARKER_PREFIX,
};
use crate::lifecycle::{
    daemon_lock_path, is_daemon_lock_held, lifecycle_lock_path, ChamberDirPin, CAS_ISO_PREFIX,
};
use crate::persistence::FileLock;
use crate::state::CryoState;

pub(super) const RESET_TX_MARKER: &str = "reset-in-progress.json";
pub(super) const REPLY_OBLIGATION_FILE: &str = "reply-obligation.json";
const RMISO_PREFIX: &str = ".cryo-rmiso";

/// Legacy state files archived into `.cryo-v1-backup/` for in-place managed chambers.
/// `cryo.toml` is ALWAYS moved LAST.
pub(super) const BACKUP_CANDIDATE_RELS: [&str; 5] = [
    "todo.json",
    "timer.json",
    ".cryo/feedback.json",
    ".cryo/reply-obligation.json",
    "cryo.toml",
];

/// Fixed imported files that are NOT moved during managed backup.
pub(super) const STATIC_IMPORTED_RELS: [&str; 2] = ["plan.md", "cryo.log"];

/// Mailbox subdirectories imported from v1.
pub(super) const MAILBOX_SUBPATHS: [&str; 5] = [
    "inbox",
    "inbox/archive",
    "outbox",
    "outbox/archive",
    "outbox/failed",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct FileDigest {
    pub len: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct MailboxFileDigest {
    pub len: u64,
    pub sha256: String,
    pub mtime_secs: Option<i64>,
    pub mtime_nanos: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct SourceFingerprint {
    pub backup_candidates: BTreeMap<String, Option<FileDigest>>,
    pub static_files: BTreeMap<String, Option<FileDigest>>,
    /// Mailbox `.md` files track BOTH content digest AND mtime (used by v1's
    /// missing-timestamp fallback in `message::parse_message_with_fallback`).
    pub mailbox_files: BTreeMap<String, MailboxFileDigest>,
    /// Attachments and call requests.
    pub dynamic_files: BTreeMap<String, FileDigest>,
}

pub(super) struct PinnedFileMeta {
    pub bytes: Vec<u8>,
    pub file_id: Option<(u64, u64)>,
    pub modified: Option<SystemTime>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ArtifactCheckMode {
    General,
    CryoInternal,
    CallsRequests,
}

pub(super) fn digest_bytes(bytes: &[u8]) -> FileDigest {
    let hash = ring::digest::digest(&ring::digest::SHA256, bytes);
    let mut hex = String::with_capacity(64);
    for b in hash.as_ref() {
        let _ = write!(&mut hex, "{b:02x}");
    }
    FileDigest {
        len: bytes.len() as u64,
        sha256: hex,
    }
}

fn system_time_parts(t: Option<SystemTime>) -> (Option<i64>, Option<u32>) {
    match t {
        None => (None, None),
        Some(st) => match st.duration_since(UNIX_EPOCH) {
            Ok(d) => (i64::try_from(d.as_secs()).ok(), Some(d.subsec_nanos())),
            Err(e) => {
                let d = e.duration();
                (
                    i64::try_from(d.as_secs()).ok().map(|s| -s),
                    Some(d.subsec_nanos()),
                )
            }
        },
    }
}

/// Strictly inspect an optional regular file by pathname: returns `Ok(false)` ONLY
/// on `NotFound`, rejects symlinks/non-regular files, and propagates I/O errors.
pub(super) fn inspect_optional_regular_file(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                bail!("refusing to migrate symlinked file {}", path.display());
            }
            if !meta.file_type().is_file() {
                bail!("refusing to migrate non-regular file {}", path.display());
            }
            Ok(true)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err).with_context(|| format!("failed to inspect {}", path.display())),
    }
}

/// Capture a non-symlink directory handle at `src_dir` and optionally verify its
/// Unix `(dev, ino)` identity against a persisted journal binding.
pub(super) fn capture_verified_source_pin(
    src_dir: &Path,
    expected_dev_ino: Option<(u64, u64)>,
) -> Result<ChamberDirPin> {
    let pin = ChamberDirPin::capture_nofollow(src_dir).with_context(|| {
        format!(
            "v1 chamber source '{}' is missing, replaced by a symlink, or invalid",
            src_dir.display()
        )
    })?;
    if let Some(expected) = expected_dev_ino {
        if pin.dir_id() != Some(expected) {
            bail!(
                "v1 chamber source '{}' changed filesystem identity (expected {:?}, found {:?}); refusing to proceed",
                src_dir.display(),
                expected,
                pin.dir_id()
            );
        }
    }
    Ok(pin)
}

/// Open a single-component child directory strictly relative to `parent`'s open FD
/// (`O_DIRECTORY | O_NOFOLLOW`), returning `Ok(None)` ONLY on confirmed absence
/// and failing closed if the entry exists as a symlink or non-directory!
pub(super) fn open_child_dir_strict(
    parent: &ChamberDirPin,
    child_name: &str,
) -> Result<Option<ChamberDirPin>> {
    if let Some(pin) = parent.open_existing_child_dir_pin(child_name)? {
        return Ok(Some(pin));
    }
    if parent.child_exists_nofollow(child_name)? {
        bail!(
            "refusing symlink or non-directory '{}' inside '{}'",
            child_name,
            parent.canonical_path().display()
        );
    }
    Ok(None)
}

/// Walk a multi-component relative path strictly through pinned `O_NOFOLLOW`
/// directory FDs, rejecting any symlinked or non-directory intermediate component.
pub(super) fn open_child_dir_chain(
    root_pin: &ChamberDirPin,
    parts: &[&str],
) -> Result<Option<ChamberDirPin>> {
    if parts.is_empty() {
        return Ok(None);
    }
    let Some(mut cur) = open_child_dir_strict(root_pin, parts[0])? else {
        return Ok(None);
    };
    for part in &parts[1..] {
        let Some(next) = open_child_dir_strict(&cur, part)? else {
            return Ok(None);
        };
        cur = next;
    }
    Ok(Some(cur))
}

/// Read a regular single-component file strictly relative to `pin`'s open FD
/// (`O_NOFOLLOW | O_NONBLOCK`), returning bytes, `(dev, ino)`, and FD `mtime`,
/// or `Ok(None)` on confirmed absence (rejecting interrupted CAS isolation dirs).
pub(super) fn read_pinned_file_meta(
    pin: &ChamberDirPin,
    file_name: &str,
) -> Result<Option<PinnedFileMeta>> {
    let Some(mut file) = pin.open_regular_child_file(file_name)? else {
        return Ok(None);
    };
    let meta = file.metadata().with_context(|| {
        format!(
            "failed fstat on {}",
            pin.canonical_path().join(file_name).display()
        )
    })?;
    #[cfg(unix)]
    let file_id = Some((meta.dev(), meta.ino()));
    #[cfg(not(unix))]
    let file_id = None;
    let modified = meta.modified().ok();
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).with_context(|| {
        format!(
            "failed reading {}",
            pin.canonical_path().join(file_name).display()
        )
    })?;
    Ok(Some(PinnedFileMeta {
        bytes,
        file_id,
        modified,
    }))
}

/// Read a multi-component relative path strictly through pinned `O_NOFOLLOW` handles.
pub(super) fn read_pinned_rel_meta(
    root_pin: &ChamberDirPin,
    rel: &str,
) -> Result<Option<PinnedFileMeta>> {
    let parts: Vec<&str> = rel.split('/').collect();
    match parts.as_slice() {
        [fname] => read_pinned_file_meta(root_pin, fname),
        [dirs @ .., fname] => {
            let Some(parent_pin) = open_child_dir_chain(root_pin, dirs)? else {
                return Ok(None);
            };
            read_pinned_file_meta(&parent_pin, fname)
        }
        [] => bail!("empty relative path"),
    }
}

/// Acquire v1 chamber locks on an ALREADY-VERIFIED managed chamber pin in strict
/// v1 lock order: `.cryo/.lifecycle.lock` -> `.cryo/.daemon.lock` (non-blocking)
/// -> `.cryo/.reset.lock`. Never follows symlinks or recreates missing chambers.
pub(super) fn acquire_managed_v1_locks(
    dir_pin: &ChamberDirPin,
) -> Result<(FileLock, FileLock, FileLock)> {
    let cryo_pin = dir_pin.open_or_create_child_dir_pin(".cryo")?;
    let lifecycle_lock = FileLock::lock_exclusive(&lifecycle_lock_path(dir_pin.canonical_path()))
        .with_context(|| {
        format!(
            "failed acquiring v1 lifecycle lock in {}",
            dir_pin.canonical_path().display()
        )
    })?;
    let daemon_lock = match FileLock::try_lock_exclusive_in_existing_dir(
        dir_pin.canonical_path(),
        &daemon_lock_path(dir_pin.canonical_path()),
    )
    .with_context(|| {
        format!(
            "failed probing v1 daemon lock in {}",
            dir_pin.canonical_path().display()
        )
    })? {
        Some(lock) => lock,
        None => bail!(
            "v1 chamber '{}' still has a live daemon holding .daemon.lock; stop it before migrating",
            dir_pin.canonical_path().display()
        ),
    };
    let reset_lock = FileLock::lock_exclusive(&cryo_pin.canonical_path().join(".reset.lock"))
        .with_context(|| {
            format!(
                "failed acquiring v1 reset lock in {}",
                dir_pin.canonical_path().display()
            )
        })?;
    Ok((lifecycle_lock, daemon_lock, reset_lock))
}

/// Inspect a pinned directory for interrupted v1 transaction artifacts, including
/// `.cryo-cas-iso-*`, `.cryo-rmiso.*` (interrupted conditional removal!), `.cryo-tx`,
/// `.cryo-displaced-*` / `.cryo-restore-*` (calls/requests), and `.cryo/` internals.
pub(super) fn reject_interrupted_tx_artifacts_in_pin(
    pin: &ChamberDirPin,
    label: &str,
    mode: ArtifactCheckMode,
) -> Result<()> {
    for entry_res in fs::read_dir(pin.canonical_path()).with_context(|| {
        format!(
            "failed reading {label} directory '{}'",
            pin.canonical_path().display()
        )
    })? {
        let entry = entry_res?;
        let name = entry.file_name().to_string_lossy().to_string();
        if mode == ArtifactCheckMode::CryoInternal && name == RESET_TX_MARKER {
            bail!(
                "{label} '{}' has an interrupted v1 reset marker ({RESET_TX_MARKER}); finish or clear reset before migrating",
                pin.canonical_path().display()
            );
        }
        let is_cas_or_tx = name.starts_with(CAS_ISO_PREFIX)
            || name.starts_with(RMISO_PREFIX)
            || name.contains(".cryo-tx");
        let is_call_journal = mode == ArtifactCheckMode::CallsRequests
            && (name.starts_with(DISPLACED_MARKER_PREFIX)
                || name.starts_with(RESTORE_MARKER_PREFIX));
        let is_internal = mode == ArtifactCheckMode::CryoInternal
            && (name.contains(".cas-") || name.ends_with(".tx") || name.ends_with(".tmp"));
        if is_cas_or_tx || is_call_journal || is_internal {
            bail!(
                "{label} '{}' has an interrupted v1 transaction artifact '{name}'; reconcile before migrating",
                pin.canonical_path().display()
            );
        }
    }
    Ok(())
}

/// Reject interrupted v1 transaction artifacts in an optional pathname directory.
pub(super) fn reject_interrupted_tx_artifacts_in_path(dir: &Path, label: &str) -> Result<()> {
    match fs::symlink_metadata(dir) {
        Ok(m) if m.file_type().is_symlink() => {
            bail!("refusing symlinked {label} directory '{}'", dir.display());
        }
        Ok(m) if !m.file_type().is_dir() => {
            bail!("refusing non-directory {label} '{}'", dir.display());
        }
        Ok(_) => {
            let pin = ChamberDirPin::capture_nofollow(dir)?;
            reject_interrupted_tx_artifacts_in_pin(&pin, label, ArtifactCheckMode::General)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("failed inspecting {}", dir.display())),
    }
}

/// Validate that a pinned v1 chamber contains no symlinked operational subdirs,
/// no interrupted reset/CAS/rmiso/call-displacement markers, no live daemon
/// (`.daemon.lock` or `timer.json` PID), and no live voice claim leases.
pub(super) fn validate_source_stability_pin(
    src_pin: &ChamberDirPin,
    managed_daemon_lock_held: bool,
) -> Result<()> {
    let src_dir = src_pin.canonical_path();

    reject_interrupted_tx_artifacts_in_pin(src_pin, "chamber root", ArtifactCheckMode::General)?;
    if let Some(cryo_pin) = open_child_dir_strict(src_pin, ".cryo")? {
        reject_interrupted_tx_artifacts_in_pin(
            &cryo_pin,
            "chamber .cryo",
            ArtifactCheckMode::CryoInternal,
        )?;
        let _ = open_child_dir_strict(&cryo_pin, "claims")?;
    }
    if let Some(req_pin) = open_child_dir_chain(src_pin, &["calls", "requests"])? {
        reject_interrupted_tx_artifacts_in_pin(
            &req_pin,
            "chamber calls/requests",
            ArtifactCheckMode::CallsRequests,
        )?;
    }
    if let Some(messages_pin) = open_child_dir_strict(src_pin, "messages")? {
        for sub in MAILBOX_SUBPATHS {
            let parts: Vec<&str> = sub.split('/').collect();
            if let Some(sub_pin) = open_child_dir_chain(&messages_pin, &parts)? {
                reject_interrupted_tx_artifacts_in_pin(
                    &sub_pin,
                    &format!("chamber messages/{sub}"),
                    ArtifactCheckMode::General,
                )?;
            }
        }
        let _ = open_child_dir_strict(&messages_pin, "attachments")?;
    }

    if !managed_daemon_lock_held && is_daemon_lock_held(src_dir)? {
        bail!(
            "v1 chamber '{}' still has a live daemon holding .daemon.lock; stop it before migrating",
            src_dir.display()
        );
    }

    if has_any_live_claim_lease(src_dir)? {
        bail!(
            "v1 chamber '{}' still has an active voice-session claim lease; stop cryohub before migrating",
            src_dir.display()
        );
    }

    if let Some(timer_meta) = read_pinned_file_meta(src_pin, "timer.json")? {
        let trimmed = std::str::from_utf8(&timer_meta.bytes)
            .with_context(|| format!("timer.json in '{}' is not valid UTF-8", src_dir.display()))?
            .trim();
        if !trimmed.is_empty() {
            let timer: CryoState = serde_json::from_str(trimmed)
                .with_context(|| format!("corrupt timer.json in '{}'", src_dir.display()))?;
            if let Some(pid) = timer.pid {
                if crate::process::is_pid_alive(pid) {
                    bail!(
                        "v1 chamber '{}' still has a running daemon (PID {pid} in timer.json); stop it before migrating",
                        src_dir.display()
                    );
                }
            }
        }
    }

    Ok(())
}

fn collect_pinned_mailbox_digests(
    dir_pin: &ChamberDirPin,
    rel_prefix: &str,
    out: &mut BTreeMap<String, MailboxFileDigest>,
) -> Result<()> {
    let mut names = Vec::new();
    for entry_res in fs::read_dir(dir_pin.canonical_path())? {
        let entry = entry_res?;
        let fname = entry.file_name();
        let Some(name) = fname.to_str() else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        if Path::new(name).extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }
        names.push(name.to_string());
    }
    names.sort();
    for name in names {
        if let Some(meta) = read_pinned_file_meta(dir_pin, &name)? {
            let d = digest_bytes(&meta.bytes);
            let (mtime_secs, mtime_nanos) = system_time_parts(meta.modified);
            out.insert(
                format!("{rel_prefix}/{name}"),
                MailboxFileDigest {
                    len: d.len,
                    sha256: d.sha256,
                    mtime_secs,
                    mtime_nanos,
                },
            );
        }
    }
    Ok(())
}

fn collect_pinned_matching_digests(
    dir_pin: &ChamberDirPin,
    rel_prefix: &str,
    ext: &str,
    out: &mut BTreeMap<String, FileDigest>,
) -> Result<()> {
    let mut names = Vec::new();
    for entry_res in fs::read_dir(dir_pin.canonical_path())? {
        let entry = entry_res?;
        let fname = entry.file_name();
        let Some(name) = fname.to_str() else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        if Path::new(name).extension().and_then(|e| e.to_str()) != Some(ext) {
            continue;
        }
        names.push(name.to_string());
    }
    names.sort();
    for name in names {
        if let Some(meta) = read_pinned_file_meta(dir_pin, &name)? {
            out.insert(format!("{rel_prefix}/{name}"), digest_bytes(&meta.bytes));
        }
    }
    Ok(())
}

fn collect_pinned_recursive_digests(
    dir_pin: &ChamberDirPin,
    rel_prefix: &str,
    out: &mut BTreeMap<String, FileDigest>,
) -> Result<()> {
    let mut entries = Vec::new();
    for entry_res in fs::read_dir(dir_pin.canonical_path())? {
        let entry = entry_res?;
        let fname = entry.file_name();
        let Some(name) = fname.to_str() else {
            bail!("non-UTF-8 entry in {}", dir_pin.canonical_path().display());
        };
        entries.push(name.to_string());
    }
    entries.sort();
    for name in entries {
        let child_path = dir_pin.canonical_path().join(&name);
        let meta = fs::symlink_metadata(&child_path)?;
        if meta.file_type().is_symlink() {
            bail!("refusing symlinked file {}", child_path.display());
        }
        let child_rel = format!("{rel_prefix}/{name}");
        if meta.file_type().is_dir() {
            if let Some(sub_pin) = open_child_dir_strict(dir_pin, &name)? {
                collect_pinned_recursive_digests(&sub_pin, &child_rel, out)?;
            }
        } else if meta.file_type().is_file() {
            if let Some(fm) = read_pinned_file_meta(dir_pin, &name)? {
                out.insert(child_rel, digest_bytes(&fm.bytes));
            }
        } else {
            bail!("refusing non-regular file {}", child_path.display());
        }
    }
    Ok(())
}

/// Capture a complete SHA-256 + mailbox-mtime content fingerprint covering EVERY
/// v1 file imported into SQLite or copied into the v2 chamber workspace.
pub(super) fn capture_source_fingerprint(src_pin: &ChamberDirPin) -> Result<SourceFingerprint> {
    let mut backup_candidates = BTreeMap::new();
    for rel in BACKUP_CANDIDATE_RELS {
        let digest = read_pinned_rel_meta(src_pin, rel)?.map(|m| digest_bytes(&m.bytes));
        backup_candidates.insert(rel.to_string(), digest);
    }

    let mut static_files = BTreeMap::new();
    for rel in STATIC_IMPORTED_RELS {
        let digest = read_pinned_rel_meta(src_pin, rel)?.map(|m| digest_bytes(&m.bytes));
        static_files.insert(rel.to_string(), digest);
    }

    let mut mailbox_files = BTreeMap::new();
    let mut dynamic_files = BTreeMap::new();
    if let Some(messages_pin) = open_child_dir_strict(src_pin, "messages")? {
        for sub in MAILBOX_SUBPATHS {
            let parts: Vec<&str> = sub.split('/').collect();
            if let Some(sub_pin) = open_child_dir_chain(&messages_pin, &parts)? {
                collect_pinned_mailbox_digests(
                    &sub_pin,
                    &format!("messages/{sub}"),
                    &mut mailbox_files,
                )?;
            }
        }
        if let Some(att_pin) = open_child_dir_strict(&messages_pin, "attachments")? {
            collect_pinned_recursive_digests(&att_pin, "messages/attachments", &mut dynamic_files)?;
        }
    }
    if let Some(req_pin) = open_child_dir_chain(src_pin, &["calls", "requests"])? {
        collect_pinned_matching_digests(&req_pin, "calls/requests", "json", &mut dynamic_files)?;
    }

    Ok(SourceFingerprint {
        backup_candidates,
        static_files,
        mailbox_files,
        dynamic_files,
    })
}

/// Verify that NO imported input changed since `recorded` was captured (allowing
/// only already-archived managed backup files whose pinned bytes in `.cryo-v1-backup/`
/// match the recorded digest).
pub(super) fn verify_imported_source_unchanged(
    src_pin: &ChamberDirPin,
    recorded: &SourceFingerprint,
    is_managed_in_place: bool,
) -> Result<()> {
    let current = capture_source_fingerprint(src_pin)?;

    if current.static_files != recorded.static_files {
        bail!(
            "v1 chamber '{}' static files (plan.md/cryo.log) changed after import; refusing to finalize",
            src_pin.canonical_path().display()
        );
    }
    if current.mailbox_files != recorded.mailbox_files {
        bail!(
            "v1 chamber '{}' mailbox messages changed after import; refusing to finalize",
            src_pin.canonical_path().display()
        );
    }
    if current.dynamic_files != recorded.dynamic_files {
        bail!(
            "v1 chamber '{}' attachments or call requests changed after import; refusing to finalize",
            src_pin.canonical_path().display()
        );
    }

    let backup_pin = if is_managed_in_place {
        open_child_dir_strict(src_pin, ".cryo-v1-backup")?
    } else {
        None
    };

    for rel in BACKUP_CANDIDATE_RELS {
        let rec = recorded.backup_candidates.get(rel).cloned().flatten();
        let cur = current.backup_candidates.get(rel).cloned().flatten();
        match (rec, cur) {
            (None, None) => {}
            (None, Some(_)) => {
                bail!(
                    "v1 chamber '{}' file '{rel}' was created after import; refusing to archive unimported changes",
                    src_pin.canonical_path().display()
                );
            }
            (Some(r), Some(c)) => {
                if r != c {
                    bail!(
                        "v1 chamber '{}' file '{rel}' changed after import; refusing to archive unimported changes",
                        src_pin.canonical_path().display()
                    );
                }
            }
            (Some(r), None) => {
                if !is_managed_in_place {
                    bail!(
                        "v1 external chamber '{}' file '{rel}' disappeared after import",
                        src_pin.canonical_path().display()
                    );
                }
                let Some(ref bpin) = backup_pin else {
                    bail!(
                        "v1 chamber '{}' file '{rel}' missing from source and .cryo-v1-backup does not exist",
                        src_pin.canonical_path().display()
                    );
                };
                let fname = Path::new(rel)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .context("backup candidate must have valid UTF-8 filename")?;
                let backed_up = read_pinned_file_meta(bpin, fname)?.map(|m| digest_bytes(&m.bytes));
                if backed_up.as_ref() != Some(&r) {
                    bail!(
                        "v1 chamber '{}' file '{rel}' missing from source and does not match verified backup",
                        src_pin.canonical_path().display()
                    );
                }
            }
        }
    }

    Ok(())
}

fn ensure_private_dir(path: &Path) -> Result<ChamberDirPin> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.file_type().is_dir() => {
            bail!(
                "refusing non-directory/symlink target dir {}",
                path.display()
            );
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(path)
                .with_context(|| format!("failed creating dir {}", path.display()))?;
            #[cfg(unix)]
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
        }
        Err(e) => return Err(e).with_context(|| format!("failed inspecting {}", path.display())),
    }
    ChamberDirPin::capture_nofollow(path)
}

fn copy_pinned_dir_recursive(src_pin: &ChamberDirPin, dst_pin: &ChamberDirPin) -> Result<()> {
    let mut entries = Vec::new();
    for entry_res in fs::read_dir(src_pin.canonical_path())? {
        let entry = entry_res?;
        let fname = entry.file_name();
        let Some(name) = fname.to_str() else {
            bail!("non-UTF-8 entry in {}", src_pin.canonical_path().display());
        };
        entries.push(name.to_string());
    }
    entries.sort();

    for name in entries {
        let src_path = src_pin.canonical_path().join(&name);
        let meta = fs::symlink_metadata(&src_path)?;
        if meta.file_type().is_symlink() {
            bail!(
                "refusing to copy symlink inside attachments: {}",
                src_path.display()
            );
        }
        if meta.file_type().is_dir() {
            if let Some(child_src_pin) = open_child_dir_strict(src_pin, &name)? {
                let child_dst_pin = dst_pin.open_or_create_child_dir_pin(&name)?;
                #[cfg(unix)]
                fs::set_permissions(
                    child_dst_pin.canonical_path(),
                    fs::Permissions::from_mode(0o700),
                )?;
                copy_pinned_dir_recursive(&child_src_pin, &child_dst_pin)?;
            }
        } else if meta.file_type().is_file() {
            if let Some(fm) = read_pinned_file_meta(src_pin, &name)? {
                dst_pin.publish_child_file_no_replace_verified(&name, &fm.bytes, 0o600)?;
            }
        } else {
            bail!(
                "refusing to copy non-regular file inside attachments: {}",
                src_path.display()
            );
        }
    }
    dst_pin.sync_dir()?;
    Ok(())
}

/// Prepare v2 workspace copies (`plan.md -> AGENTS.md` and `messages/attachments/ ->
/// attachments/`) with pinned traversal, `0o600` private permissions, descriptor-relative
/// `openat`/`linkat` no-replace publication, `sync_all`, and `sync_dir`.
///
/// When `agents_md_owned` is true (external targets or managed chambers that did not
/// have a pre-existing `AGENTS.md`), requires exact byte equality with `plan.md` on
/// retry so stale migration-created copies can never silently survive a `plan.md` edit.
pub(super) fn prepare_chamber_workspace(
    src_pin: &ChamberDirPin,
    target_dir: &Path,
    is_managed_in_place: bool,
    agents_md_owned: bool,
) -> Result<()> {
    let target_pin = if is_managed_in_place {
        ChamberDirPin::capture_nofollow(target_dir)?
    } else {
        ensure_private_dir(target_dir)?
    };

    if let Some(plan_meta) = read_pinned_file_meta(src_pin, "plan.md")? {
        if agents_md_owned {
            target_pin.publish_child_file_no_replace_verified(
                "AGENTS.md",
                &plan_meta.bytes,
                0o600,
            )?;
        } else {
            // Pre-existing user AGENTS.md in an in-place managed chamber: verify it is
            // a regular non-symlink file and leave its contents untouched.
            if read_pinned_file_meta(&target_pin, "AGENTS.md")?.is_none() {
                bail!(
                    "pre-existing AGENTS.md in managed chamber '{}' disappeared before import",
                    target_dir.display()
                );
            }
        }
    }

    if let Some(att_src_pin) = open_child_dir_chain(src_pin, &["messages", "attachments"])? {
        let att_dst_pin = target_pin.open_or_create_child_dir_pin("attachments")?;
        #[cfg(unix)]
        fs::set_permissions(
            att_dst_pin.canonical_path(),
            fs::Permissions::from_mode(0o700),
        )?;
        copy_pinned_dir_recursive(&att_src_pin, &att_dst_pin)?;
    }

    Ok(())
}

/// Verify on `imported` / pre-completion recovery that all workspace copies
/// (`AGENTS.md` and `attachments/**`) remain intact and match `recorded`.
pub(super) fn verify_workspace_copies_intact(
    target_dir: &Path,
    recorded: &SourceFingerprint,
    agents_md_owned: bool,
) -> Result<()> {
    let target_pin = ChamberDirPin::capture_nofollow(target_dir).with_context(|| {
        format!(
            "migrated target workspace '{}' is missing, symlinked, or invalid",
            target_dir.display()
        )
    })?;

    if let Some(Some(plan_digest)) = recorded.static_files.get("plan.md") {
        let Some(agents_meta) = read_pinned_file_meta(&target_pin, "AGENTS.md")? else {
            bail!(
                "migrated workspace '{}' is missing AGENTS.md copied from plan.md",
                target_dir.display()
            );
        };
        if agents_md_owned && digest_bytes(&agents_meta.bytes) != *plan_digest {
            bail!(
                "migrated workspace '{}' AGENTS.md does not match imported plan.md",
                target_dir.display()
            );
        }
    }

    for (rel, expected_digest) in &recorded.dynamic_files {
        let Some(sub_rel) = rel.strip_prefix("messages/attachments/") else {
            continue;
        };
        let target_rel = format!("attachments/{sub_rel}");
        let Some(att_meta) = read_pinned_rel_meta(&target_pin, &target_rel)? else {
            bail!(
                "migrated workspace '{}' is missing copied attachment '{target_rel}'",
                target_dir.display()
            );
        };
        if digest_bytes(&att_meta.bytes) != *expected_digest {
            bail!(
                "migrated workspace '{}' attachment '{target_rel}' does not match imported source digest",
                target_dir.display()
            );
        }
    }

    Ok(())
}

/// Archive managed legacy v1 state files into `.cryo-v1-backup/`, bound directly
/// to `recorded` (`SourceFingerprint`), using descriptor-relative `0o600` + `sync_all`
/// and no-replace `linkat` publication (syncing even byte-equal existing backups)
/// followed by identity-preserving `remove_child_file_if_matches` and `sync_dir`.
///
/// Always archives `cryo.toml` **LAST**.
pub(super) fn finalize_managed_backup(
    src_pin: &ChamberDirPin,
    recorded: &SourceFingerprint,
) -> Result<()> {
    verify_imported_source_unchanged(src_pin, recorded, true)?;

    let mut backup_pin: Option<ChamberDirPin> = None;

    for rel in BACKUP_CANDIDATE_RELS {
        let expected = recorded.backup_candidates.get(rel).cloned().flatten();
        let (parent_pin_opt, fname): (Option<ChamberDirPin>, &str) =
            if let Some(sub) = rel.strip_prefix(".cryo/") {
                (open_child_dir_strict(src_pin, ".cryo")?, sub)
            } else {
                (None, rel)
            };
        let parent_pin = parent_pin_opt.as_ref().unwrap_or(src_pin);
        let src_read = if parent_pin_opt.is_none() && rel.starts_with(".cryo/") {
            None
        } else {
            read_pinned_file_meta(parent_pin, fname)?
        };

        let Some(src_meta) = src_read else {
            if let Some(exp) = expected {
                let bpin = match &backup_pin {
                    Some(b) => b,
                    None => {
                        let Some(opened) = open_child_dir_strict(src_pin, ".cryo-v1-backup")?
                        else {
                            bail!(
                                "backup verification failed: '{rel}' missing from source and backup"
                            );
                        };
                        backup_pin = Some(opened);
                        backup_pin.as_ref().unwrap()
                    }
                };
                let backed = read_pinned_file_meta(bpin, fname)?.map(|m| digest_bytes(&m.bytes));
                if backed.as_ref() != Some(&exp) {
                    bail!(
                        "backup verification failed: '{rel}' missing from source and backup digest mismatches"
                    );
                }
            }
            continue;
        };

        let Some(exp) = expected else {
            bail!(
                "refusing to archive unimported file '{rel}' that did not exist in recorded snapshot"
            );
        };
        if digest_bytes(&src_meta.bytes) != exp {
            bail!("refusing to archive '{rel}': live bytes differ from recorded imported snapshot");
        }

        let bpin = match &backup_pin {
            Some(b) => b,
            None => {
                let created = src_pin.open_or_create_child_dir_pin(".cryo-v1-backup")?;
                #[cfg(unix)]
                fs::set_permissions(created.canonical_path(), fs::Permissions::from_mode(0o700))?;
                backup_pin = Some(created);
                backup_pin.as_ref().unwrap()
            }
        };

        bpin.publish_child_file_no_replace_verified(fname, &src_meta.bytes, 0o600)?;

        let removed =
            parent_pin.remove_child_file_if_matches(fname, src_meta.file_id, &src_meta.bytes)?;
        if !removed {
            bail!(
                "source file '{rel}' changed concurrently during backup; concurrent version preserved"
            );
        }
        parent_pin.sync_dir()?;
    }

    Ok(())
}

pub(super) fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}
