//! Symlink-safe, bounded, atomic filesystem primitives for OS service files
//! and quarantine recovery backups.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

/// Upper bound (256 KiB) for reading a service unit or LaunchAgent plist so a
/// pathological or special file can never exhaust memory or hang setup.
#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub(super) const MAX_SERVICE_FILE_BYTES: u64 = 256 * 1024;

/// Unix `(dev, ino)` file identity used to confirm ownership before deleting a
/// file created during a transaction.
#[cfg(unix)]
pub(super) type FileIdentity = (u64, u64);

#[cfg(all(unix, any(target_os = "linux", test)))]
pub(super) fn regular_file_identity(path: &Path) -> Option<FileIdentity> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    Some((meta.dev(), meta.ino()))
}

/// Compare two EXISTING directory paths by resolved directory identity
/// (`(dev, ino)` on Unix, canonical path elsewhere). Returns `false` if either
/// directory does not exist or cannot be inspected (no lexical fallback).
#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub(super) fn same_existing_dir_identity(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let (Ok(ma), Ok(mb)) = (std::fs::metadata(a), std::fs::metadata(b)) {
            return ma.is_dir() && mb.is_dir() && ma.dev() == mb.dev() && ma.ino() == mb.ino();
        }
        false
    }
    #[cfg(not(unix))]
    {
        match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
            (Ok(ca), Ok(cb)) => ca.is_dir() && cb.is_dir() && ca == cb,
            _ => false,
        }
    }
}

/// Pinned snapshot of a validated configuration directory identity captured
/// before blocking service-manager queries, holding an open directory FD on
/// Unix so inode recycling or symlink retargeting (`dir A -> dir B` with
/// identical `cryohub.toml` bytes) is detected immediately before activation
/// (Round 55 P2-4).
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(super) struct PinnedDirSnapshot {
    path: PathBuf,
    #[cfg(unix)]
    pinned: Option<(std::fs::File, FileIdentity)>,
    #[cfg(not(unix))]
    canonical: Option<PathBuf>,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
impl PinnedDirSnapshot {
    pub(super) fn capture(path: &Path) -> Result<Self> {
        #[cfg(unix)]
        {
            use std::ffi::CString;
            use std::os::unix::ffi::OsStrExt;
            use std::os::unix::fs::MetadataExt;
            use std::os::unix::io::FromRawFd;

            let c_path = CString::new(path.as_os_str().as_bytes()).map_err(|_| {
                anyhow::anyhow!(
                    "configuration directory path {} contains NUL byte",
                    path.display()
                )
            })?;
            let fd = unsafe {
                libc::open(
                    c_path.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
                )
            };
            if fd < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::NotFound {
                    return Ok(Self {
                        path: path.to_path_buf(),
                        pinned: None,
                    });
                }
                return Err(err).with_context(|| {
                    format!("failed to open configuration directory {}", path.display())
                });
            }
            let file = unsafe { std::fs::File::from_raw_fd(fd) };
            let meta = file.metadata().with_context(|| {
                format!("failed to stat configuration directory {}", path.display())
            })?;
            if !meta.file_type().is_dir() {
                anyhow::bail!(
                    "configuration directory {} is not a directory",
                    path.display()
                );
            }
            let id = (meta.dev(), meta.ino());
            Ok(Self {
                path: path.to_path_buf(),
                pinned: Some((file, id)),
            })
        }
        #[cfg(not(unix))]
        {
            let canonical = match std::fs::canonicalize(path) {
                Ok(c) if c.is_dir() => Some(c),
                Ok(_) => anyhow::bail!(
                    "configuration directory {} is not a directory",
                    path.display()
                ),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => {
                    return Err(e).with_context(|| {
                        format!(
                            "failed to resolve configuration directory {}",
                            path.display()
                        )
                    });
                }
            };
            Ok(Self {
                path: path.to_path_buf(),
                canonical,
            })
        }
    }

    pub(super) fn matches_path(&self, other: &Path) -> bool {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            match self.pinned {
                Some((_, expected_id)) => std::fs::metadata(other)
                    .ok()
                    .is_some_and(|m| m.is_dir() && (m.dev(), m.ino()) == expected_id),
                None => {
                    matches!(
                        std::fs::metadata(other),
                        Err(ref e) if e.kind() == std::io::ErrorKind::NotFound
                    ) && same_config_dir_identity(&self.path, other)
                }
            }
        }
        #[cfg(not(unix))]
        {
            match self.canonical.as_deref() {
                Some(expected) => std::fs::canonicalize(other)
                    .ok()
                    .is_some_and(|c| c.is_dir() && c == expected),
                None => {
                    matches!(
                        std::fs::metadata(other),
                        Err(ref e) if e.kind() == std::io::ErrorKind::NotFound
                    ) && same_config_dir_identity(&self.path, other)
                }
            }
        }
    }

    pub(super) fn verify_unchanged(&self, caller_dir: &Path) -> Result<()> {
        if !self.matches_path(&self.path) || !self.matches_path(caller_dir) {
            anyhow::bail!(
                "Configuration directory '{}' changed identity during restart verification; retry `cryohub restart`",
                self.path.display()
            );
        }
        Ok(())
    }
}

/// Canonicalize an absolute directory path by resolving its deepest existing
/// directory ancestor (handling symlinks such as `/tmp` -> `/private/tmp` or
/// symlinked `$XDG_CONFIG_HOME`) and appending any non-existent trailing normal
/// components. Rejects relative paths and unresolvable `..` segments.
#[cfg(any(target_os = "macos", target_os = "linux", test))]
fn canonicalize_absolute_dir_location(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    if let Ok(c) = std::fs::canonicalize(path) {
        return c.is_dir().then_some(c);
    }
    let mut missing_tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = path;
    loop {
        match std::fs::canonicalize(cur) {
            Ok(base) => {
                if !base.is_dir() {
                    return None;
                }
                let mut out = base;
                for seg in missing_tail.into_iter().rev() {
                    out.push(seg);
                }
                return Some(out);
            }
            Err(_) => {
                let name = cur.file_name()?;
                if name == ".." || name == "." {
                    return None;
                }
                missing_tail.push(name.to_os_string());
                cur = cur.parent()?;
            }
        }
    }
}

/// Compare two absolute directory locations (even when the leaf directory has
/// not been created yet), resolving symlinks on all existing ancestors.
/// Rejects relative paths.
#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub(super) fn same_config_dir_identity(a: &Path, b: &Path) -> bool {
    if !a.is_absolute() || !b.is_absolute() {
        return false;
    }
    if same_existing_dir_identity(a, b) {
        return true;
    }
    match (
        canonicalize_absolute_dir_location(a),
        canonicalize_absolute_dir_location(b),
    ) {
        (Some(ca), Some(cb)) => ca == cb,
        _ => false,
    }
}

/// Compare two executable paths by resolved regular-file identity (following
/// symlinks such as Homebrew/Cargo shims). ONLY for executable binary identity,
/// NEVER for service definition provenance!
#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub(super) fn same_executable_identity(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let (Ok(ma), Ok(mb)) = (std::fs::metadata(a), std::fs::metadata(b)) {
            return ma.is_file() && mb.is_file() && ma.dev() == mb.dev() && ma.ino() == mb.ino();
        }
        false
    }
    #[cfg(not(unix))]
    {
        if let (Ok(ca), Ok(cb)) = (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
            return ca.is_file() && cb.is_file() && ca == cb;
        }
        false
    }
}

/// Compare two service file path slots (filename + resolved parent directory)
/// WITHOUT claiming the file exists or proving ownership.
#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub(super) fn same_service_path_location(a: &Path, b: &Path) -> bool {
    let (Some(a_name), Some(b_name)) = (a.file_name(), b.file_name()) else {
        return false;
    };
    if a_name != b_name {
        return false;
    }
    let (Some(a_parent), Some(b_parent)) = (a.parent(), b.parent()) else {
        return false;
    };
    same_config_dir_identity(a_parent, b_parent)
}

/// Strictly verify that a service-manager reported definition path (`observed`)
/// refers to the exact EXISTING non-symlink regular file at `expected_local`.
///
/// Rejects:
/// - Absent files (an absent file CANNOT prove regular-file ownership!),
/// - Symlinks at either `expected_local` or `observed` (even if they point to
///   each other),
/// - Special files (FIFOs, sockets, dirs, devices),
/// - Hardlinks across different directories (checks existing parent dir + filename).
#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub(super) fn same_existing_service_file_no_follow(observed: &Path, expected_local: &Path) -> bool {
    let (Some(obs_name), Some(exp_name)) = (observed.file_name(), expected_local.file_name())
    else {
        return false;
    };
    if obs_name != exp_name {
        return false;
    }
    let (Some(obs_parent), Some(exp_parent)) = (observed.parent(), expected_local.parent()) else {
        return false;
    };
    if !same_existing_dir_identity(obs_parent, exp_parent) {
        return false;
    }

    match (
        std::fs::symlink_metadata(observed),
        std::fs::symlink_metadata(expected_local),
    ) {
        (Ok(m_obs), Ok(m_exp)) => {
            if !m_obs.file_type().is_file() || !m_exp.file_type().is_file() {
                return false;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                m_obs.dev() == m_exp.dev() && m_obs.ino() == m_exp.ino()
            }
            #[cfg(not(unix))]
            {
                true
            }
        }
        _ => false,
    }
}

/// Inspect `path` using `symlink_metadata` (never following symlinks):
/// - Returns `Ok(false)` when absent (`NotFound`).
/// - Returns `Err` when `path` is a symbolic link (valid OR dangling).
/// - Returns `Ok(true)` when `path` exists as a non-symlink entry.
#[cfg(test)]
pub(super) fn ensure_path_not_symlink(path: &Path, kind: &str) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                anyhow::bail!(
                    "{kind} {} is a symlink; Cryochamber refuses to read, overwrite, or restore symlinked service files automatically.",
                    path.display()
                );
            }
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => {
            Err(anyhow::Error::from(e)
                .context(format!("Failed to inspect {kind} {}", path.display())))
        }
    }
}

/// Inspect `path` without following symlinks and require that it is either
/// absent (`Ok(None)`) or a regular file (`Ok(Some(metadata))`), rejecting
/// valid/dangling symlinks AND special files (FIFOs, sockets, dirs, devices)
/// that could hang reads or cause unexpected removal behavior.
#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub(super) fn ensure_regular_or_absent(
    path: &Path,
    kind: &str,
) -> Result<Option<std::fs::Metadata>> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                anyhow::bail!(
                    "{kind} {} is a symlink; Cryochamber refuses to read, overwrite, or restore symlinked service files automatically.",
                    path.display()
                );
            }
            if !meta.file_type().is_file() {
                anyhow::bail!(
                    "{kind} {} is not a regular file; refusing to operate on special or directory entries.",
                    path.display()
                );
            }
            Ok(Some(meta))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => {
            Err(anyhow::Error::from(e)
                .context(format!("Failed to inspect {kind} {}", path.display())))
        }
    }
}

/// Read a service file without following symlinks or blocking on FIFOs/special
/// files, enforcing [`MAX_SERVICE_FILE_BYTES`], and returning its bytes,
/// original Unix permission mode, and exact FD-verified `(dev, ino)` identity.
#[cfg(all(unix, any(target_os = "macos", target_os = "linux", test)))]
pub(super) fn read_regular_file_bounded_no_follow_with_id(
    path: &Path,
    kind: &str,
) -> Result<Option<(Vec<u8>, u32, FileIdentity)>> {
    use std::fs::OpenOptions;
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};

    if ensure_regular_or_absent(path, kind)?.is_none() {
        return Ok(None);
    }

    let mut opts = OpenOptions::new();
    opts.read(true);
    opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);

    let file = match opts.open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(
                anyhow::Error::from(e).context(format!("Failed to open {kind} {}", path.display()))
            );
        }
    };
    let meta = file
        .metadata()
        .with_context(|| format!("Failed to stat opened {kind} {}", path.display()))?;
    if !meta.file_type().is_file() {
        anyhow::bail!(
            "{kind} {} is not a regular file after open; refusing to read.",
            path.display()
        );
    }
    if meta.len() > MAX_SERVICE_FILE_BYTES {
        anyhow::bail!(
            "{kind} {} exceeds {MAX_SERVICE_FILE_BYTES}-byte safety limit ({} bytes).",
            path.display(),
            meta.len()
        );
    }

    let mut buf = Vec::with_capacity(meta.len().min(MAX_SERVICE_FILE_BYTES) as usize);
    file.take(MAX_SERVICE_FILE_BYTES + 1)
        .read_to_end(&mut buf)
        .with_context(|| format!("Failed to read {kind} {}", path.display()))?;
    if buf.len() as u64 > MAX_SERVICE_FILE_BYTES {
        anyhow::bail!(
            "{kind} {} exceeded {MAX_SERVICE_FILE_BYTES}-byte safety limit while reading.",
            path.display()
        );
    }

    let mode = meta.permissions().mode() & 0o777;
    let file_id = (meta.dev(), meta.ino());
    Ok(Some((buf, mode, file_id)))
}

/// Read a service file without following symlinks or blocking on FIFOs/special
/// files, enforcing [`MAX_SERVICE_FILE_BYTES`], and returning its bytes plus
/// original Unix permission mode (`0o600` fallback on non-Unix).
#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub(super) fn read_regular_file_bounded_no_follow(
    path: &Path,
    kind: &str,
) -> Result<Option<(Vec<u8>, u32)>> {
    #[cfg(unix)]
    {
        Ok(read_regular_file_bounded_no_follow_with_id(path, kind)?
            .map(|(buf, mode, _)| (buf, mode)))
    }
    #[cfg(not(unix))]
    {
        use std::fs::OpenOptions;
        use std::io::Read;

        if ensure_regular_or_absent(path, kind)?.is_none() {
            return Ok(None);
        }

        let mut opts = OpenOptions::new();
        opts.read(true);

        let file = match opts.open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(anyhow::Error::from(e)
                    .context(format!("Failed to open {kind} {}", path.display())));
            }
        };
        let meta = file
            .metadata()
            .with_context(|| format!("Failed to stat opened {kind} {}", path.display()))?;
        if !meta.file_type().is_file() {
            anyhow::bail!(
                "{kind} {} is not a regular file after open; refusing to read.",
                path.display()
            );
        }
        if meta.len() > MAX_SERVICE_FILE_BYTES {
            anyhow::bail!(
                "{kind} {} exceeds {MAX_SERVICE_FILE_BYTES}-byte safety limit ({} bytes).",
                path.display(),
                meta.len()
            );
        }

        let mut buf = Vec::with_capacity(meta.len().min(MAX_SERVICE_FILE_BYTES) as usize);
        file.take(MAX_SERVICE_FILE_BYTES + 1)
            .read_to_end(&mut buf)
            .with_context(|| format!("Failed to read {kind} {}", path.display()))?;
        if buf.len() as u64 > MAX_SERVICE_FILE_BYTES {
            anyhow::bail!(
                "{kind} {} exceeded {MAX_SERVICE_FILE_BYTES}-byte safety limit while reading.",
                path.display()
            );
        }

        Ok(Some((buf, 0o600)))
    }
}

#[cfg(all(test, unix, any(target_os = "macos", target_os = "linux")))]
pub(super) use crate::persistence::{
    probe_atomic_exchange_supported, set_test_fail_swap_back, set_test_force_exchange_fallback,
    set_test_pre_mutate_hook,
};

/// Remove a regular service file only after verifying from a single
/// `O_NOFOLLOW | O_NONBLOCK` file descriptor AND again after isolating it in a
/// private `0700` directory that it still matches BOTH `(dev, ino)` AND exact
/// expected bytes (P2-3, Round 27 P2-6, Round 28 P2-7).
#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub(super) fn remove_regular_file_if_owned(
    path: &Path,
    kind: &str,
    #[cfg(unix)] expected_id: FileIdentity,
    #[cfg(unix)] expected_bytes: &[u8],
) -> Result<bool> {
    #[cfg(unix)]
    {
        crate::persistence::remove_regular_file_checked(
            path,
            kind,
            MAX_SERVICE_FILE_BYTES,
            Some(expected_id),
            expected_bytes,
        )
    }
    #[cfg(not(unix))]
    {
        if ensure_regular_or_absent(path, kind)?.is_none() {
            return Ok(false);
        }
        match std::fs::remove_file(path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(anyhow::Error::from(e)
                .context(format!("Failed to remove {kind} {}", path.display()))),
        }
    }
}

/// Expected destination file identity and contents immediately before atomic
/// publication so transactional writes can never overwrite an externally
/// created, replaced, or in-place edited file (P2-3).
#[cfg(any(target_os = "macos", target_os = "linux", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ExpectedDestIdentity<'a> {
    /// Destination MUST be absent immediately before atomic hard-link publication.
    MustBeAbsent,
    /// Destination MUST exist as a regular file with this exact `(dev, ino)`
    /// AND exact on-disk bytes (verified from one `O_NOFOLLOW | O_NONBLOCK` FD)
    /// immediately before atomic exchange / move-aside publication.
    #[cfg(unix)]
    MustMatch(FileIdentity, &'a [u8]),
    #[cfg(not(unix))]
    _NonUnix(std::marker::PhantomData<&'a ()>),
}

#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub(super) fn is_dest_identity_mismatch(err: &anyhow::Error) -> bool {
    crate::persistence::is_file_identity_mismatch(err)
}

#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub(super) fn is_post_removal_finalization_error(err: &anyhow::Error) -> bool {
    crate::persistence::is_post_removal_finalization_error(err)
}

#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub(super) fn partial_publish_mismatch(
    err: &anyhow::Error,
) -> Option<&crate::persistence::PartialPublishMismatchError> {
    crate::persistence::partial_publish_mismatch(err)
}

/// Combine one or more accumulated post-mutation finalization errors while
/// preserving the first error's concrete cause chain for typed downcasting
/// (Round 38 P2-1, P2-3).
#[cfg(any(target_os = "macos", target_os = "linux", test))]
fn combine_finalization_errors(errs: Vec<anyhow::Error>) -> Option<anyhow::Error> {
    let mut iter = errs.into_iter();
    let first = iter.next()?;
    let extra: Vec<String> = iter.map(|e| format!("{e:#}")).collect();
    if extra.is_empty() {
        Some(first)
    } else {
        Some(first.context(format!(
            "additional post-mutation finalization errors: {}",
            extra.join("; ")
        )))
    }
}

/// Attach any accumulated post-mutation finalization errors to a mutation
/// result so neither successful completion nor a later failure can drop
/// earlier durability or staging-cleanup diagnostics, preserving the primary
/// error's concrete cause chain (Round 39 P3-1, Round 40 P3-1).
#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub(super) fn finalize_mutation_result<T>(
    result: Result<T>,
    finalization_errs: Vec<anyhow::Error>,
    operation: &str,
) -> Result<T> {
    let Some(fin_err) = combine_finalization_errors(finalization_errs) else {
        return result;
    };
    match result {
        Ok(_) => Err(fin_err),
        Err(later_err) => Err(fin_err.context(format!(
            "subsequent {operation} failure ({later_err:#}) after post-mutation finalization failure"
        ))),
    }
}

/// Attach any accumulated post-mutation finalization errors to a restoration
/// result (Round 39 P3-1).
#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub(super) fn finalize_restore_result<T>(
    result: Result<T>,
    finalization_errs: Vec<anyhow::Error>,
) -> Result<T> {
    finalize_mutation_result(result, finalization_errs, "restoration")
}

/// Atomically write `bytes` to `path` without following a symlink, widening
/// permissions, or overwriting a destination whose existence, `(dev, ino)`,
/// or bytes drifted from `expected_dest`, capturing the staged file's exact
/// `(dev, ino)` identity from the open staging descriptor BEFORE publication.
#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub(super) fn write_file_atomic_checked_no_follow_with_mode(
    path: &Path,
    bytes: &[u8],
    mode_opt: Option<u32>,
    expected_dest: ExpectedDestIdentity<'_>,
) -> Result<Option<FileIdentity>> {
    let expected = match expected_dest {
        ExpectedDestIdentity::MustBeAbsent => crate::persistence::ExpectedFileState::MustBeAbsent,
        #[cfg(unix)]
        ExpectedDestIdentity::MustMatch(id, expected_bytes) => {
            crate::persistence::ExpectedFileState::MustMatch {
                id: Some(id),
                bytes: expected_bytes,
            }
        }
        #[cfg(not(unix))]
        ExpectedDestIdentity::_NonUnix(_) => unreachable!(),
    };
    let staged_id = crate::persistence::write_file_checked_no_follow(
        path,
        "service file",
        bytes,
        MAX_SERVICE_FILE_BYTES,
        mode_opt,
        expected,
    )?;
    #[cfg(unix)]
    {
        Ok(staged_id)
    }
    #[cfg(not(unix))]
    {
        let _ = staged_id;
        Ok(None)
    }
}

#[cfg(test)]
pub(super) fn write_file_atomic_no_follow_with_mode(
    path: &Path,
    bytes: &[u8],
    mode_opt: Option<u32>,
) -> Result<Option<FileIdentity>> {
    #[cfg(unix)]
    let existing = read_regular_file_bounded_no_follow_with_id(path, "Service file")?;
    #[cfg(unix)]
    let expected = match existing.as_ref() {
        Some((orig_bytes, _, id)) => ExpectedDestIdentity::MustMatch(*id, orig_bytes.as_slice()),
        None => ExpectedDestIdentity::MustBeAbsent,
    };
    #[cfg(not(unix))]
    let expected = ExpectedDestIdentity::MustBeAbsent;
    write_file_atomic_checked_no_follow_with_mode(path, bytes, mode_opt, expected)
}

#[cfg(all(test, target_os = "macos"))]
pub(super) fn write_file_atomic_no_follow(path: &Path, bytes: &[u8]) -> Result<()> {
    write_file_atomic_no_follow_with_mode(path, bytes, None).map(|_| ())
}

/// Atomically create a unique, owner-only (`0600`) non-auto-loading quarantine
/// backup copy (`<name>.cryo-backup.<id>`) using `O_CREAT | O_EXCL`
/// (`create_new(true)`), so earlier recovery copies are never overwritten and
/// symlink collisions can never redirect writes.
#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub(super) fn write_unique_quarantine_backup(original: &Path, raw: &[u8]) -> Result<PathBuf> {
    use std::fs::OpenOptions;
    use std::io::Write;
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt;

    if let Some(parent) = original.parent() {
        std::fs::create_dir_all(parent).with_context(|| {
            format!(
                "failed to create quarantine backup dir {}",
                parent.display()
            )
        })?;
    }
    let base_name = original.file_name().unwrap_or_default().to_string_lossy();
    for _ in 0..16 {
        let candidate = original.with_file_name(format!(
            "{base_name}.cryo-backup.{}",
            crate::state::new_instance_id()
        ));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        opts.mode(0o600);
        match opts.open(&candidate) {
            Ok(mut file) => {
                file.write_all(raw)?;
                file.flush()?;
                file.sync_all()?;
                return Ok(candidate);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(anyhow::Error::from(e).context(format!(
                    "failed to write quarantine backup {}",
                    candidate.display()
                )));
            }
        }
    }
    anyhow::bail!(
        "failed to allocate a unique quarantine backup path next to {}",
        original.display()
    )
}

/// Base state directory for fallback quarantine backups.
#[cfg(any(target_os = "macos", target_os = "linux", test))]
fn quarantine_fallback_state_base() -> Option<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_STATE_HOME") {
        if !xdg.is_empty() {
            return Some(PathBuf::from(xdg));
        }
    }
    if let Some(state_dir) = dirs::state_dir() {
        return Some(state_dir);
    }
    dirs::home_dir().map(|h| h.join(".local/state"))
}

/// Open an existing directory without following symlinks and verify ownership
/// and non-group/world-writable permissions via `fstat` on the open descriptor.
#[cfg(all(unix, any(target_os = "macos", target_os = "linux", test)))]
fn open_verified_base_dir(dir: &Path) -> Result<std::os::fd::OwnedFd> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::DirBuilderExt;

    if std::fs::symlink_metadata(dir).is_err() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .with_context(|| format!("failed to create fallback state base {}", dir.display()))?;
    }
    let c_path = CString::new(dir.as_os_str().as_bytes())
        .with_context(|| format!("invalid NUL byte in fallback state base {}", dir.display()))?;
    let raw_fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if raw_fd < 0 {
        let err = std::io::Error::last_os_error();
        return Err(anyhow::Error::from(err).context(format!(
            "fallback state base {} could not be opened safely (symlink or non-directory)",
            dir.display()
        )));
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } != 0 {
        return Err(
            anyhow::Error::from(std::io::Error::last_os_error()).context(format!(
                "failed to fstat fallback state base {}",
                dir.display()
            )),
        );
    }
    const MODE_GW_WRITE: libc::mode_t = 0o022;
    const MODE_PERM_MASK: libc::mode_t = 0o777;

    let mode = st.st_mode;
    if (mode & libc::S_IFMT) != libc::S_IFDIR {
        anyhow::bail!("fallback state base {} is not a directory", dir.display());
    }
    let my_uid = unsafe { libc::geteuid() };
    if st.st_uid != my_uid {
        anyhow::bail!(
            "fallback state base {} is owned by uid {} (expected {})",
            dir.display(),
            st.st_uid,
            my_uid
        );
    }
    if (mode & MODE_GW_WRITE) != 0 {
        anyhow::bail!(
            "fallback state base {} is group/world-writable (mode {:o}); refusing untrusted parent directory",
            dir.display(),
            mode & MODE_PERM_MASK
        );
    }
    Ok(fd)
}

/// Create (if absent) and open a single child directory relative to an already
/// verified parent FD (`mkdirat` + `openat(O_DIRECTORY | O_NOFOLLOW)`), verify
/// `uid == geteuid()` BEFORE any `fchmod`, and enforce either non-group/world-
/// writable (`0o022`) or strictly private (`0o700`) permissions on the FD.
#[cfg(all(unix, any(target_os = "macos", target_os = "linux", test)))]
fn open_or_create_verified_subdir_at(
    parent_fd: std::os::fd::RawFd,
    parent_display: &Path,
    child_name: &str,
    require_0700: bool,
) -> Result<std::os::fd::OwnedFd> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    const MODE_DIR_PRIVATE: libc::mode_t = 0o700;
    const MODE_GROUP_OTHER: libc::mode_t = 0o077;
    const MODE_GW_WRITE: libc::mode_t = 0o022;
    const MODE_PERM_MASK: libc::mode_t = 0o777;

    let c_name = CString::new(child_name)
        .with_context(|| format!("invalid directory name '{child_name}'"))?;
    let rc = unsafe { libc::mkdirat(parent_fd, c_name.as_ptr(), MODE_DIR_PRIVATE) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        if err.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(anyhow::Error::from(err).context(format!(
                "failed to create quarantine backup subdir {}/{}",
                parent_display.display(),
                child_name
            )));
        }
    }

    let raw_fd = unsafe {
        libc::openat(
            parent_fd,
            c_name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if raw_fd < 0 {
        let err = std::io::Error::last_os_error();
        return Err(anyhow::Error::from(err).context(format!(
            "quarantine backup directory {}/{} is a symlink or non-directory",
            parent_display.display(),
            child_name
        )));
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } != 0 {
        return Err(
            anyhow::Error::from(std::io::Error::last_os_error()).context(format!(
                "failed to fstat quarantine backup directory {}/{}",
                parent_display.display(),
                child_name
            )),
        );
    }
    let mut mode = st.st_mode;
    if (mode & libc::S_IFMT) != libc::S_IFDIR {
        anyhow::bail!(
            "quarantine backup path {}/{} is not a directory",
            parent_display.display(),
            child_name
        );
    }
    let my_uid = unsafe { libc::geteuid() };
    if st.st_uid != my_uid {
        anyhow::bail!(
            "quarantine backup directory {}/{} is owned by uid {} (expected {})",
            parent_display.display(),
            child_name,
            st.st_uid,
            my_uid
        );
    }
    if require_0700 {
        if (mode & MODE_GROUP_OTHER) != 0 {
            if unsafe { libc::fchmod(fd.as_raw_fd(), MODE_DIR_PRIVATE) } != 0 {
                return Err(
                    anyhow::Error::from(std::io::Error::last_os_error()).context(format!(
                        "failed to fchmod 0700 on quarantine backup directory {}/{}",
                        parent_display.display(),
                        child_name
                    )),
                );
            }
            if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } != 0 {
                return Err(
                    anyhow::Error::from(std::io::Error::last_os_error()).context(format!(
                        "failed to re-stat quarantine backup directory {}/{}",
                        parent_display.display(),
                        child_name
                    )),
                );
            }
            mode = st.st_mode;
        }
        if (mode & MODE_GROUP_OTHER) != 0 {
            anyhow::bail!(
                "quarantine backup directory {}/{} has overly broad permissions {:o}",
                parent_display.display(),
                child_name,
                mode & MODE_PERM_MASK
            );
        }
    } else if (mode & MODE_GW_WRITE) != 0 {
        anyhow::bail!(
            "quarantine backup parent directory {}/{} is group/world-writable (mode {:o})",
            parent_display.display(),
            child_name,
            mode & MODE_PERM_MASK
        );
    }
    Ok(fd)
}

/// Write a unique owner-only (`0600`) backup file directly relative to an
/// already opened, verified directory FD via `openat(O_CREAT | O_EXCL | O_NOFOLLOW)`.
#[cfg(all(unix, any(target_os = "macos", target_os = "linux", test)))]
fn write_unique_backup_in_dir_fd(
    dir_fd: std::os::fd::RawFd,
    dir_display: &Path,
    base_name: &str,
    raw: &[u8],
) -> Result<PathBuf> {
    use std::ffi::CString;
    use std::io::Write;
    use std::os::fd::FromRawFd;

    for _ in 0..16 {
        let filename = format!(
            "{base_name}.cryo-backup.{}",
            crate::state::new_instance_id()
        );
        let c_name = CString::new(filename.as_str())
            .with_context(|| format!("invalid backup filename '{filename}'"))?;
        let file_mode: libc::c_uint = 0o600;
        let raw_fd = unsafe {
            libc::openat(
                dir_fd,
                c_name.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                file_mode,
            )
        };
        if raw_fd < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::AlreadyExists {
                continue;
            }
            return Err(anyhow::Error::from(err).context(format!(
                "failed to create fallback quarantine backup {}",
                dir_display.join(&filename).display()
            )));
        }
        let mut file = unsafe { std::fs::File::from_raw_fd(raw_fd) };
        file.write_all(raw)?;
        file.flush()?;
        file.sync_all()?;
        return Ok(dir_display.join(&filename));
    }
    anyhow::bail!(
        "failed to allocate a unique fallback quarantine backup in {}",
        dir_display.display()
    )
}

/// Write a unique owner-only (`0600`) quarantine backup next to `original`,
/// falling back to a descriptor-verified, non-symlink, owner-only (`0700`)
/// directory under Cryochamber's user state directory if the service directory
/// itself is unwritable so the original snapshot is not lost after replacement.
#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub(super) fn write_unique_quarantine_backup_with_fallback(
    original: &Path,
    raw: &[u8],
) -> Result<PathBuf> {
    let primary_err = match write_unique_quarantine_backup(original, raw) {
        Ok(path) => return Ok(path),
        Err(e) => e,
    };
    let Some(base) = quarantine_fallback_state_base() else {
        return Err(primary_err);
    };
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        let base_fd =
            open_verified_base_dir(&base).map_err(|e| anyhow::anyhow!("{primary_err}; {e}"))?;
        let cryo_dir = base.join("cryo");
        let cryo_fd = open_or_create_verified_subdir_at(base_fd.as_raw_fd(), &base, "cryo", false)
            .map_err(|e| anyhow::anyhow!("{primary_err}; {e}"))?;
        let fallback_dir = cryo_dir.join("quarantine-backups");
        let fallback_fd = open_or_create_verified_subdir_at(
            cryo_fd.as_raw_fd(),
            &cryo_dir,
            "quarantine-backups",
            true,
        )
        .map_err(|e| anyhow::anyhow!("{primary_err}; {e}"))?;
        let base_name = original
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "service".to_string());
        write_unique_backup_in_dir_fd(fallback_fd.as_raw_fd(), &fallback_dir, &base_name, raw)
            .map_err(|fb_err| {
                anyhow::anyhow!(
                    "{primary_err}; fallback backup in {} also failed: {fb_err}",
                    fallback_dir.display()
                )
            })
    }
    #[cfg(not(unix))]
    {
        let fallback_dir = base.join("cryo").join("quarantine-backups");
        let base_name = original
            .file_name()
            .unwrap_or_else(|| std::ffi::OsStr::new("service"));
        write_unique_quarantine_backup(&fallback_dir.join(base_name), raw).map_err(|fb_err| {
            anyhow::anyhow!(
                "{primary_err}; fallback backup in {} also failed: {fb_err}",
                fallback_dir.display()
            )
        })
    }
}

/// Build an accurate, non-misleading summary of quarantine backup status.
/// Never follows symlinks or blocks on special files, and distinguishes
/// matching on-disk bytes, missing files, unreadable/special files, and
/// confirmed replacement definitions.
#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub(super) fn honest_quarantine_backup_summary(
    orig_files: &[(PathBuf, Vec<u8>)],
    backups: &[Option<PathBuf>],
) -> String {
    let mut saved = Vec::new();
    let mut unsaved_notes = Vec::new();
    for ((path, orig_raw), backup_opt) in orig_files.iter().zip(backups.iter()) {
        if let Some(backup) = backup_opt {
            saved.push(backup.display().to_string());
        } else {
            match read_regular_file_bounded_no_follow(path, "service file") {
                Ok(Some((on_disk, _))) if on_disk.as_slice() == orig_raw.as_slice() => {
                    unsaved_notes.push(format!(
                        "no backup written for {} (on-disk file still matches original snapshot)",
                        path.display()
                    ));
                }
                Ok(Some(_)) => {
                    unsaved_notes.push(format!(
                        "WARNING: backup failed for {} AND the on-disk file currently contains a replacement definition rather than the original snapshot",
                        path.display()
                    ));
                }
                Ok(None) => {
                    unsaved_notes.push(format!(
                        "WARNING: backup failed for {} AND the on-disk file is currently missing",
                        path.display()
                    ));
                }
                Err(e) => {
                    unsaved_notes.push(format!(
                        "WARNING: backup failed for {} AND the on-disk file could not be verified ({e})",
                        path.display()
                    ));
                }
            }
        }
    }
    let mut parts = Vec::new();
    if !saved.is_empty() {
        parts.push(format!("backup(s) saved to {}", saved.join(", ")));
    }
    parts.extend(unsaved_notes);
    if parts.is_empty() {
        "no original service files to back up".to_string()
    } else {
        parts.join("; ")
    }
}
