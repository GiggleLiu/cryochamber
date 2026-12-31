//! Atomic replacement and cross-process advisory file locking for small
//! configuration, registry, token, and runtime files.

use anyhow::{bail, Context, Result};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
#[cfg(unix)]
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Upper bound (1 MiB) for reading host configuration files (`cryohub.toml`,
/// `cryohub-voice.toml`) so a substituted special or oversized file can never
/// block or exhaust memory.
pub(crate) const MAX_CONFIG_FILE_BYTES: u64 = 1024 * 1024;

/// Soft admission cap (64 MiB) for adding brand-new user TODOs to `todo.json`.
/// Mandatory daemon transitions (`claim_due`, `complete_claimed`,
/// `reschedule_claimed_after_crash`, `done`, `remove`) and all TODO readers
/// validate regular-file non-blocking access without rejecting valid existing
/// histories or boundary-crossing claim/retry transitions (AGENTS.md invariant 3,
/// Round 81 P1-3).
pub(crate) const MAX_TODO_ADMIT_BYTES: u64 = 64 * 1024 * 1024;

/// Fail closed when `path` is absent (`NotFound`) yet a deterministic
/// interrupted-CAS isolation directory `.cryo-cas-iso-<filename>` exists next
/// to it, so readers never mistake an interrupted fallback replacement for a
/// genuinely missing file (Round 80 P2-4).
pub(crate) fn check_no_interrupted_cas_isolation(path: &Path, kind: &str) -> Result<()> {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str()))
    else {
        return Ok(());
    };
    let iso_path = parent.join(crate::lifecycle::cas_isolation_dir_name(name));
    match std::fs::symlink_metadata(&iso_path) {
        Ok(_) => bail!(
            "{kind} {} has an interrupted CAS replacement ({}); recover before reading",
            path.display(),
            iso_path.display()
        ),
        Err(e) if crate::lifecycle::is_confirmed_dir_absence_or_type_mismatch(&e) => Ok(()),
        Err(e) => Err(e).with_context(|| {
            format!(
                "inspecting interrupted CAS isolation directory {}",
                iso_path.display()
            )
        }),
    }
}

/// Raw file bytes plus Unix `(dev, ino)` identity captured from the open file
/// descriptor (`None` on non-Unix).
pub(crate) type BoundedFileRead = (Vec<u8>, Option<(u64, u64)>);

/// Bounded, non-blocking, symlink-rejecting regular-file reader for host
/// configuration files. Returns `Ok(None)` when absent, and `Err` for symlinks,
/// FIFOs/special files, directories, or files exceeding `max_bytes`.
pub fn read_regular_file_bounded(
    path: &Path,
    kind: &str,
    max_bytes: u64,
) -> Result<Option<BoundedFileRead>> {
    Ok(read_regular_file_bounded_with_fd(path, kind, max_bytes)?
        .map(|(buf, file_id, _file)| (buf, file_id)))
}

/// Non-blocking, symlink-rejecting regular-file reader for trusted chamber
/// histories (`todo.json`) that must never reject existing large histories or
/// mandatory claim/retry transitions while still rejecting FIFOs, symlinks,
/// directories, and interrupted CAS isolations (Round 81 P1-3).
pub(crate) fn read_regular_file_nonblocking(
    path: &Path,
    kind: &str,
) -> Result<Option<BoundedFileRead>> {
    read_regular_file_bounded(path, kind, u64::MAX)
}

pub(crate) type BoundedFileReadWithMode = (Vec<u8>, Option<(u64, u64)>, Option<u32>);

/// Like [`read_regular_file_bounded`], also returning the verified open FD's
/// Unix permission bits (`mode & 0o777`; `None` on non-Unix) so callers can
/// verify mode-sensitive secret files such as `cryohub-voice.toml` without a
/// separate path stat (Round 63 P3-3).
pub(crate) fn read_regular_file_bounded_with_id_and_mode(
    path: &Path,
    kind: &str,
    max_bytes: u64,
) -> Result<Option<BoundedFileReadWithMode>> {
    let Some((buf, file_id, file)) = read_regular_file_bounded_with_fd(path, kind, max_bytes)?
    else {
        return Ok(None);
    };
    #[cfg(unix)]
    let mode = {
        let meta = file
            .metadata()
            .with_context(|| format!("stating opened {kind} {}", path.display()))?;
        Some(meta.mode() & 0o777)
    };
    #[cfg(not(unix))]
    let mode = {
        let _ = file;
        None
    };
    Ok(Some((buf, file_id, mode)))
}

#[cfg(unix)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct FdStableMeta {
    dev: u64,
    ino: u64,
    len: u64,
    mode: u32,
    mtime: i64,
    mtime_nsec: i64,
    ctime: i64,
    ctime_nsec: i64,
}

#[cfg(unix)]
impl FdStableMeta {
    fn from_meta(m: &std::fs::Metadata) -> Self {
        Self {
            dev: m.dev(),
            ino: m.ino(),
            len: m.len(),
            mode: m.mode() & 0o777,
            mtime: m.mtime(),
            mtime_nsec: m.mtime_nsec(),
            ctime: m.ctime(),
            ctime_nsec: m.ctime_nsec(),
        }
    }
}

#[cfg(unix)]
type CheckedBoundedReadWithMeta = (Vec<u8>, FdStableMeta, File);

/// Bounded, non-blocking, symlink-rejecting regular-file reader that captures
/// full descriptor metadata (`dev, ino, len, mtime_ns, ctime_ns`) BOTH before
/// and after `read_to_end`, failing closed (`Ok(None)`) if a concurrent open-FD
/// writer modified the file during or immediately after the read (Round 62 P2-2).
#[cfg(unix)]
fn read_regular_file_bounded_checked_meta(
    path: &Path,
    kind: &str,
    max_bytes: u64,
    run_after_read_hook: bool,
) -> Result<Option<CheckedBoundedReadWithMeta>> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                bail!(
                    "{kind} {} is a symlink; refusing to read symlinked config",
                    path.display()
                );
            }
            if !meta.file_type().is_file() {
                bail!(
                    "{kind} {} is not a regular file; refusing to read special/directory entry",
                    path.display()
                );
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            check_no_interrupted_cas_isolation(path, kind)?;
            return Ok(None);
        }
        Err(e) => return Err(e).with_context(|| format!("inspecting {kind} {}", path.display())),
    }

    let mut opts = OpenOptions::new();
    opts.read(true);
    opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let file = match opts.open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            check_no_interrupted_cas_isolation(path, kind)?;
            return Ok(None);
        }
        Err(e) => return Err(e).with_context(|| format!("opening {kind} {}", path.display())),
    };
    let pre_meta_raw = file
        .metadata()
        .with_context(|| format!("stating opened {kind} {}", path.display()))?;
    if !pre_meta_raw.file_type().is_file() {
        bail!(
            "{kind} {} is not a regular file after open; refusing to read",
            path.display()
        );
    }
    if pre_meta_raw.len() > max_bytes {
        bail!(
            "{kind} {} exceeds {max_bytes}-byte safety limit ({} bytes)",
            path.display(),
            pre_meta_raw.len()
        );
    }
    let pre_meta = FdStableMeta::from_meta(&pre_meta_raw);

    let mut buf = Vec::with_capacity(pre_meta_raw.len().min(max_bytes) as usize);
    (&file)
        .take(max_bytes + 1)
        .read_to_end(&mut buf)
        .with_context(|| format!("reading {kind} {}", path.display()))?;
    if buf.len() as u64 > max_bytes {
        bail!(
            "{kind} {} exceeded {max_bytes}-byte safety limit while reading",
            path.display()
        );
    }

    #[cfg(test)]
    if run_after_read_hook {
        run_test_after_final_read_hook(path);
    }
    #[cfg(not(test))]
    let _ = run_after_read_hook;

    let post_meta_raw = file
        .metadata()
        .with_context(|| format!("re-stating opened {kind} {}", path.display()))?;
    let post_meta = FdStableMeta::from_meta(&post_meta_raw);
    if post_meta != pre_meta {
        return Ok(None);
    }

    Ok(Some((buf, pre_meta, file)))
}

pub(crate) type BoundedFileReadWithFd = (Vec<u8>, Option<(u64, u64)>, File);

pub(crate) fn read_regular_file_bounded_with_fd(
    path: &Path,
    kind: &str,
    max_bytes: u64,
) -> Result<Option<BoundedFileReadWithFd>> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                bail!(
                    "{kind} {} is a symlink; refusing to read symlinked config",
                    path.display()
                );
            }
            if !meta.file_type().is_file() {
                bail!(
                    "{kind} {} is not a regular file; refusing to read special/directory entry",
                    path.display()
                );
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            check_no_interrupted_cas_isolation(path, kind)?;
            return Ok(None);
        }
        Err(e) => return Err(e).with_context(|| format!("inspecting {kind} {}", path.display())),
    }

    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let file = match opts.open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            check_no_interrupted_cas_isolation(path, kind)?;
            return Ok(None);
        }
        Err(e) => return Err(e).with_context(|| format!("opening {kind} {}", path.display())),
    };
    let meta = file
        .metadata()
        .with_context(|| format!("stating opened {kind} {}", path.display()))?;
    if !meta.file_type().is_file() {
        bail!(
            "{kind} {} is not a regular file after open; refusing to read",
            path.display()
        );
    }
    if meta.len() > max_bytes {
        bail!(
            "{kind} {} exceeds {max_bytes}-byte safety limit ({} bytes)",
            path.display(),
            meta.len()
        );
    }

    let mut buf = Vec::with_capacity(meta.len().min(max_bytes) as usize);
    (&file)
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .with_context(|| format!("reading {kind} {}", path.display()))?;
    if buf.len() as u64 > max_bytes {
        bail!(
            "{kind} {} exceeded {max_bytes}-byte safety limit while reading",
            path.display()
        );
    }

    #[cfg(unix)]
    let file_id = Some((meta.dev(), meta.ino()));
    #[cfg(not(unix))]
    let file_id = None;

    Ok(Some((buf, file_id, file)))
}

/// Exclusive cross-process advisory lock backed by `flock(2)` on Unix.
/// Released automatically when dropped.
#[derive(Debug)]
pub struct FileLock {
    file: File,
}

impl FileLock {
    /// Verify that `path` still resolves (non-following) to the exact same
    /// regular file inode as this held lock descriptor, catching external
    /// replacement of the lock file or its parent directory (Round 67 P2-6).
    pub fn verify_same_inode(&self, path: &Path) -> std::io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let held = self.file.metadata()?;
            let current = std::fs::symlink_metadata(path)?;
            if !current.file_type().is_file()
                || current.dev() != held.dev()
                || current.ino() != held.ino()
            {
                return Err(std::io::Error::other(format!(
                    "lock file {} changed identity while lock was held",
                    path.display()
                )));
            }
            Ok(())
        }
        #[cfg(not(unix))]
        {
            if !path.is_file() {
                return Err(std::io::Error::other(format!(
                    "lock file {} disappeared while lock was held",
                    path.display()
                )));
            }
            Ok(())
        }
    }

    /// Acquire exclusive locks across all `lock_paths` in a globally consistent
    /// kernel `(dev, ino)` order (deduplicating identical inodes such as hard
    /// links so a process can never deadlock against itself or AB/BA-deadlock
    /// across path aliases) while rejecting symlink lock leaves (Round 57 P3-2).
    pub(crate) fn acquire_all_exclusive(lock_paths: &[PathBuf]) -> std::io::Result<Vec<Self>> {
        let opened = open_dedup_sorted_lock_files(lock_paths)?;
        let mut held = Vec::with_capacity(opened.len());
        for (_, file) in opened {
            #[cfg(unix)]
            flock_retry(&file, libc::LOCK_EX)?;
            held.push(Self { file });
        }
        Ok(held)
    }

    /// Non-blocking acquisition across all `lock_paths` in deduplicated kernel
    /// `(dev, ino)` order. Returns `Ok(Err(contended_path))` if any lock is
    /// currently held by another process (Round 57 P3-2).
    pub(crate) fn try_acquire_all_exclusive(
        lock_paths: &[PathBuf],
    ) -> std::io::Result<std::result::Result<Vec<Self>, PathBuf>> {
        let opened = open_dedup_sorted_lock_files(lock_paths)?;
        let mut held = Vec::with_capacity(opened.len());
        for (path, file) in opened {
            #[cfg(unix)]
            match flock_retry(&file, libc::LOCK_EX | libc::LOCK_NB) {
                Ok(()) => held.push(Self { file }),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(Err(path)),
                Err(e) => return Err(e),
            }
            #[cfg(not(unix))]
            {
                let _ = path;
                held.push(Self { file });
            }
        }
        Ok(Ok(held))
    }

    /// Block until an exclusive lock on `lock_path` is acquired.
    pub fn lock_exclusive(lock_path: &Path) -> std::io::Result<Self> {
        let file = open_lock_file(lock_path)?;
        #[cfg(unix)]
        flock_retry(&file, libc::LOCK_EX)?;
        Ok(Self { file })
    }

    /// Acquire an exclusive lock on `lock_path` without ever creating
    /// `existing_root` (only creating an immediate missing `.cryo` child
    /// directory via `create_dir`, never `create_dir_all`), so an in-flight
    /// background operation cannot resurrect a deleted chamber directory
    /// (Round 62 P2-8).
    pub fn lock_exclusive_in_existing_dir(
        existing_root: &Path,
        lock_path: &Path,
    ) -> std::io::Result<Self> {
        let file = open_lock_file_in_existing_root(existing_root, lock_path)?;
        #[cfg(unix)]
        flock_retry(&file, libc::LOCK_EX)?;
        Ok(Self { file })
    }

    /// Return the Unix `(dev, ino)` identity of the open lock descriptor
    /// (`None` on non-Unix).
    pub fn file_id(&self) -> std::io::Result<Option<(u64, u64)>> {
        #[cfg(unix)]
        {
            let meta = self.file.metadata()?;
            Ok(Some((meta.dev(), meta.ino())))
        }
        #[cfg(not(unix))]
        {
            Ok(None)
        }
    }

    fn open_lock_file_in_existing_dir_distinct_from(
        existing_root: &Path,
        lock_path: &Path,
        held_lock: &FileLock,
    ) -> std::io::Result<File> {
        let file = open_lock_file_in_existing_root(existing_root, lock_path)?;
        #[cfg(unix)]
        {
            let meta = file.metadata()?;
            if held_lock.file_id()? == Some((meta.dev(), meta.ino())) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!(
                        "lock file {} aliases an already-held runtime lock inode; refusing to self-deadlock",
                        lock_path.display()
                    ),
                ));
            }
        }
        #[cfg(not(unix))]
        let _ = held_lock;
        Ok(file)
    }

    /// Acquire an exclusive lock on `lock_path` under `existing_root`,
    /// refusing before calling `flock` if `lock_path` resolves to the same
    /// inode as `held_lock` (for example, hard-linked `.reset.lock` and
    /// `.call-requests.lock`), which would otherwise self-deadlock the calling
    /// thread (Round 77 P3-3).
    pub fn lock_exclusive_in_existing_dir_distinct_from(
        existing_root: &Path,
        lock_path: &Path,
        held_lock: &FileLock,
    ) -> std::io::Result<Self> {
        let file = Self::open_lock_file_in_existing_dir_distinct_from(
            existing_root,
            lock_path,
            held_lock,
        )?;
        #[cfg(unix)]
        flock_retry(&file, libc::LOCK_EX)?;
        Ok(Self { file })
    }

    /// Non-blocking variant of [`lock_exclusive_in_existing_dir_distinct_from`]
    /// for bounded, cancellation-aware lock polling (Round 81 P2-3).
    pub fn try_lock_exclusive_in_existing_dir_distinct_from(
        existing_root: &Path,
        lock_path: &Path,
        held_lock: &FileLock,
    ) -> std::io::Result<Option<Self>> {
        let file = Self::open_lock_file_in_existing_dir_distinct_from(
            existing_root,
            lock_path,
            held_lock,
        )?;
        #[cfg(unix)]
        {
            match flock_retry(&file, libc::LOCK_EX | libc::LOCK_NB) {
                Ok(()) => Ok(Some(Self { file })),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
                Err(e) => Err(e),
            }
        }
        #[cfg(not(unix))]
        Ok(Some(Self { file }))
    }

    /// Attempt to acquire an exclusive lock without blocking.
    /// Returns `Ok(None)` when another process currently holds the lock.
    pub fn try_lock_exclusive(lock_path: &Path) -> std::io::Result<Option<Self>> {
        let file = open_lock_file(lock_path)?;
        #[cfg(unix)]
        {
            match flock_retry(&file, libc::LOCK_EX | libc::LOCK_NB) {
                Ok(()) => Ok(Some(Self { file })),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
                Err(e) => Err(e),
            }
        }
        #[cfg(not(unix))]
        Ok(Some(Self { file }))
    }

    /// Non-blocking exclusive lock acquisition that refuses to create
    /// `existing_root` (never calling `create_dir_all` on a deleted chamber
    /// directory) (Round 63 P2-2).
    pub fn try_lock_exclusive_in_existing_dir(
        existing_root: &Path,
        lock_path: &Path,
    ) -> std::io::Result<Option<Self>> {
        let file = open_lock_file_in_existing_root(existing_root, lock_path)?;
        #[cfg(unix)]
        {
            match flock_retry(&file, libc::LOCK_EX | libc::LOCK_NB) {
                Ok(()) => Ok(Some(Self { file })),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
                Err(e) => Err(e),
            }
        }
        #[cfg(not(unix))]
        Ok(Some(Self { file }))
    }

    /// Acquire an exclusive lock with a hard wall-clock deadline and cooperative
    /// cancellation polling so a stalled lock holder cannot make setup
    /// uninterruptible or hold outer transaction locks indefinitely (P2-8).
    pub fn lock_exclusive_with_timeout_and_cancel(
        lock_path: &Path,
        timeout: std::time::Duration,
        is_cancelled: impl Fn() -> bool,
    ) -> std::io::Result<Self> {
        if is_cancelled() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                format!("cancelled before acquiring lock {}", lock_path.display()),
            ));
        }
        let file = open_lock_file(lock_path)?;
        Self::lock_open_file_exclusive_with_timeout_and_cancel(
            file,
            lock_path,
            timeout,
            is_cancelled,
        )
    }

    /// Bounded, cancellation-aware variant of [`lock_exclusive_in_existing_dir`]
    /// that never recreates `existing_root` (never calling `create_dir_all`)
    /// and aborts promptly on Ctrl+C / SIGTERM during lock contention
    /// (Round 64 P2-7).
    pub fn lock_exclusive_in_existing_dir_with_timeout_and_cancel(
        existing_root: &Path,
        lock_path: &Path,
        timeout: std::time::Duration,
        is_cancelled: impl Fn() -> bool,
    ) -> std::io::Result<Self> {
        if is_cancelled() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                format!("cancelled before acquiring lock {}", lock_path.display()),
            ));
        }
        let file = open_lock_file_in_existing_root(existing_root, lock_path)?;
        Self::lock_open_file_exclusive_with_timeout_and_cancel(
            file,
            lock_path,
            timeout,
            is_cancelled,
        )
    }

    fn lock_open_file_exclusive_with_timeout_and_cancel(
        file: File,
        lock_path: &Path,
        timeout: std::time::Duration,
        is_cancelled: impl Fn() -> bool,
    ) -> std::io::Result<Self> {
        #[cfg(unix)]
        {
            let start = std::time::Instant::now();
            loop {
                if is_cancelled() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::Interrupted,
                        format!("cancelled while waiting for lock {}", lock_path.display()),
                    ));
                }
                match flock_retry(&file, libc::LOCK_EX | libc::LOCK_NB) {
                    Ok(()) => {
                        if is_cancelled() {
                            unsafe {
                                let _ = libc::flock(file.as_raw_fd(), libc::LOCK_UN);
                            }
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::Interrupted,
                                format!("cancelled while acquiring lock {}", lock_path.display()),
                            ));
                        }
                        return Ok(Self { file });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        let elapsed = start.elapsed();
                        if elapsed >= timeout {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::TimedOut,
                                format!(
                                    "timed out after {}s waiting for lock {} (another process is holding it)",
                                    timeout.as_secs(),
                                    lock_path.display()
                                ),
                            ));
                        }
                        let step = (timeout - elapsed).min(std::time::Duration::from_millis(25));
                        std::thread::sleep(step);
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        #[cfg(not(unix))]
        {
            let _ = (lock_path, timeout, is_cancelled);
            Ok(Self { file })
        }
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        #[cfg(unix)]
        unsafe {
            let _ = libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

fn open_lock_file_raw(lock_path: &Path) -> std::io::Result<File> {
    if let Some(parent) = lock_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    open_lock_file_existing_parent(lock_path)
}

#[cfg(unix)]
fn reject_aliased_lock_file(file: &File, lock_path: &Path) -> std::io::Result<()> {
    let meta = file.metadata()?;
    // Reject multiply-linked runtime lock files (e.g. `.daemon.lock`
    // hard-linked to `.reset.lock`) so acquiring nested chamber locks can
    // never self-deadlock on the same inode (Round 78 P3-1).
    if meta.nlink() > 1 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "lock file {} has {} hard links (aliases an already-held runtime lock); refusing to self-deadlock",
                lock_path.display(),
                meta.nlink()
            ),
        ));
    }
    Ok(())
}

fn open_lock_file(lock_path: &Path) -> std::io::Result<File> {
    let file = open_lock_file_raw(lock_path)?;
    #[cfg(unix)]
    reject_aliased_lock_file(&file, lock_path)?;
    Ok(file)
}

#[cfg(test)]
thread_local! {
    /// Countdown fault injector for `open_lock_file_in_existing_root`:
    /// `Some(0)` injects an `EIO` metadata failure on the very next call and
    /// clears; `Some(n)` decrements to `Some(n - 1)` so tests can target either
    /// the first (`.reset.lock`) or second (`.call-requests.lock`) lock call.
    pub(crate) static TEST_FORCE_LOCK_ROOT_META_EIO: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
}

fn open_lock_file_in_existing_root(
    existing_root: &Path,
    lock_path: &Path,
) -> std::io::Result<File> {
    #[cfg(test)]
    {
        let inject = TEST_FORCE_LOCK_ROOT_META_EIO.with(|cell| match cell.get() {
            Some(0) => {
                cell.set(None);
                true
            }
            Some(n) => {
                cell.set(Some(n - 1));
                false
            }
            None => false,
        });
        if inject {
            #[cfg(unix)]
            return Err(std::io::Error::from_raw_os_error(libc::EIO));
            #[cfg(not(unix))]
            return Err(std::io::Error::other("injected lock root metadata EIO"));
        }
    }
    // Use fallible metadata inspection instead of `Path::is_dir()`, which
    // silently collapses transient I/O errors into `false` -> `NotFound` and
    // would prematurely abort call finalization recovery (Round 77 P2-2).
    match std::fs::metadata(existing_root) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("{} is not a directory", existing_root.display()),
            ));
        }
        Err(e) if crate::lifecycle::is_confirmed_dir_absence_or_type_mismatch(&e) => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("directory {} does not exist", existing_root.display()),
            ));
        }
        Err(e) => return Err(e),
    }
    if let Some(parent) = lock_path.parent() {
        if parent != existing_root {
            match std::fs::create_dir(parent) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
    }
    let file = open_lock_file_existing_parent(lock_path)?;
    #[cfg(unix)]
    reject_aliased_lock_file(&file, lock_path)?;
    Ok(file)
}

fn open_lock_file_existing_parent(lock_path: &Path) -> std::io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        opts.mode(0o600);
        // Never follow a symlink leaf for a lock file (Round 57 P3-2).
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    let file = opts.open(lock_path)?;
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "lock file {} is not a regular file; refusing to lock",
                lock_path.display()
            ),
        ));
    }
    Ok(file)
}

fn open_dedup_sorted_lock_files(lock_paths: &[PathBuf]) -> std::io::Result<Vec<(PathBuf, File)>> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let mut entries: Vec<((u64, u64), PathBuf, File)> = Vec::with_capacity(lock_paths.len());
        for p in lock_paths {
            let file = open_lock_file_raw(p)?;
            let meta = file.metadata()?;
            entries.push(((meta.dev(), meta.ino()), p.clone(), file));
        }
        entries.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        let mut deduped: Vec<(PathBuf, File)> = Vec::with_capacity(entries.len());
        let mut last_id: Option<(u64, u64)> = None;
        for (id, path, file) in entries {
            if last_id == Some(id) {
                continue;
            }
            last_id = Some(id);
            deduped.push((path, file));
        }
        Ok(deduped)
    }
    #[cfg(not(unix))]
    {
        let mut sorted = lock_paths.to_vec();
        sorted.sort();
        sorted.dedup();
        let mut out = Vec::with_capacity(sorted.len());
        for p in sorted {
            out.push((p.clone(), open_lock_file_raw(&p)?));
        }
        Ok(out)
    }
}

#[cfg(unix)]
fn flock_retry(file: &File, op: libc::c_int) -> std::io::Result<()> {
    loop {
        let rc = unsafe { libc::flock(file.as_raw_fd(), op) };
        if rc == 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        return Err(err);
    }
}

pub(crate) fn write_atomic(path: &Path, contents: impl AsRef<[u8]>) -> std::io::Result<()> {
    replace(path, contents.as_ref(), false)
}

pub(crate) fn write_durable(path: &Path, contents: impl AsRef<[u8]>) -> std::io::Result<()> {
    replace(path, contents.as_ref(), true)
}

fn replace(path: &Path, contents: &[u8], durable: bool) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let seq = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_file_name(format!(
        ".{name}.tmp-{}-{seq}",
        crate::state::new_instance_id()
    ));
    // Set permissions at creation, before writing possible provider secrets.
    // create_new refuses symlinks and collisions without touching their target.
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    opts.mode(0o600);
    let mut file = opts.open(&tmp)?;
    let result = (|| -> std::io::Result<()> {
        file.write_all(contents)?;
        file.flush()?;
        if durable {
            file.sync_all()?;
        }
        drop(file);
        std::fs::rename(&tmp, path)?;
        if durable {
            if let Ok(dir) = File::open(path.parent().unwrap_or(Path::new("."))) {
                let _ = dir.sync_all();
            }
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Expected destination state immediately before checked atomic publication
/// (`write_file_checked_no_follow`), shared by OS service files and host
/// configuration files (`cryohub.toml`, `cryohub-voice.toml`) (Round 28 P2-7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExpectedFileState<'a> {
    /// Destination MUST be absent immediately before atomic hard-link publication.
    MustBeAbsent,
    /// Destination MUST exist as a regular file with this exact Unix `(dev, ino)`
    /// identity (when `unix`) AND exact on-disk bytes.
    MustMatch {
        id: Option<(u64, u64)>,
        bytes: &'a [u8],
    },
}

/// Typed error returned ONLY when checked publication/removal aborted cleanly
/// and the destination is confirmed untouched (or atomically swapped back).
#[derive(Debug)]
pub(crate) struct FileIdentityMismatchError(pub(crate) String);

impl std::fmt::Display for FileIdentityMismatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for FileIdentityMismatchError {}

pub(crate) fn is_file_identity_mismatch(err: &anyhow::Error) -> bool {
    err.chain()
        .any(|cause| cause.is::<FileIdentityMismatchError>())
}

/// Typed error returned by [`remove_regular_file_checked`] ONLY when the
/// target regular file was verified and deleted cleanly, and only post-removal
/// finalization (removing the empty move-aside directory or syncing the parent
/// directory) failed (Round 37 P2-2).
#[derive(Debug)]
pub(crate) struct PostRemovalFinalizationError(pub(crate) String);

impl std::fmt::Display for PostRemovalFinalizationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PostRemovalFinalizationError {}

pub(crate) fn is_post_removal_finalization_error(err: &anyhow::Error) -> bool {
    err.chain()
        .any(|cause| cause.is::<PostRemovalFinalizationError>())
}

/// Typed error returned when publication reached or crossed the destination
/// mutation boundary without completing cleanly — for example, an atomic
/// exchange displaced a concurrent object whose swap-back could not be
/// confirmed, OR post-publication cleanup / parent-directory synchronization
/// failed after the staged file was already installed at the destination
/// (Round 28 P2-8, Round 34 P2-5, Round 35 P2-2/P3-5/P3-7, Round 36 P2-1).
#[derive(Debug)]
pub(crate) struct PartialPublishMismatchError {
    pub(crate) message: String,
    pub(crate) staged_still_at_dest: Option<(u64, u64)>,
    pub(crate) displaced_path: Option<PathBuf>,
    pub(crate) tx_marker_path: Option<PathBuf>,
    /// True ONLY when our staged file was cleanly published with verified
    /// destination provenance and only post-publication cleanup or parent
    /// directory sync failed (NOT a concurrent external modification!).
    pub(crate) published_cleanly_before_finalization_failure: bool,
    /// Exact serialized bytes of our staged file when
    /// `published_cleanly_before_finalization_failure` is true, allowing
    /// transactional callers (such as `cryohub setup`) to retain checked
    /// rollback ownership of the published file.
    pub(crate) staged_bytes: Option<Vec<u8>>,
    /// Path of an unremoved staging file still hard-linked to the staged inode
    /// (same `staged_still_at_dest` and `staged_bytes`) when post-publication
    /// staging unlink failed, enabling checked cleanup during rollback
    /// (Round 37 P2-1).
    pub(crate) leftover_staging_path: Option<PathBuf>,
}

impl std::fmt::Display for PartialPublishMismatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)?;
        if self.staged_still_at_dest.is_some() {
            f.write_str(" (staged file remains at destination)")?;
        }
        if let Some(ref p) = self.leftover_staging_path {
            write!(f, " (remaining staging file at {})", p.display())?;
        }
        if let Some(ref p) = self.displaced_path {
            write!(f, " (preserved displaced object at {})", p.display())?;
        }
        if let Some(ref p) = self.tx_marker_path {
            write!(f, " (remaining transaction marker at {})", p.display())?;
        }
        Ok(())
    }
}

impl std::error::Error for PartialPublishMismatchError {}

pub(crate) fn partial_publish_mismatch(
    err: &anyhow::Error,
) -> Option<&PartialPublishMismatchError> {
    err.chain()
        .find_map(|cause| cause.downcast_ref::<PartialPublishMismatchError>())
}

#[cfg(all(test, unix))]
type TestPreMutateHook = Box<dyn FnMut(&Path)>;

#[cfg(all(test, unix))]
std::thread_local! {
    static TEST_PRE_MUTATE_HOOK: std::cell::RefCell<Option<TestPreMutateHook>> =
        std::cell::RefCell::new(None);
    static TEST_PRE_RESTORE_HOOK: std::cell::RefCell<Option<TestPreMutateHook>> =
        std::cell::RefCell::new(None);
    static TEST_AFTER_STAGING_VERIFY_HOOK: std::cell::RefCell<Option<TestPreMutateHook>> =
        std::cell::RefCell::new(None);
    static TEST_AFTER_FINAL_READ_HOOK: std::cell::RefCell<Option<TestPreMutateHook>> =
        std::cell::RefCell::new(None);
    static TEST_FORCE_EXCHANGE_FALLBACK: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    static TEST_FORCE_NOREPLACE_FALLBACK: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    static TEST_FAIL_SWAP_BACK: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    static TEST_FAIL_ASIDE_FILE_REMOVE: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    static TEST_FAIL_ASIDE_DIR_REMOVE: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    static TEST_FAIL_TMP_FILE_REMOVE: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    static TEST_FAIL_PARENT_DIR_SYNC: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

#[cfg(all(test, unix))]
pub(crate) fn set_test_pre_mutate_hook(hook: Option<TestPreMutateHook>) {
    TEST_PRE_MUTATE_HOOK.with(|cell| *cell.borrow_mut() = hook);
}

#[cfg(all(test, unix))]
pub(crate) fn set_test_pre_restore_hook(hook: Option<TestPreMutateHook>) {
    TEST_PRE_RESTORE_HOOK.with(|cell| *cell.borrow_mut() = hook);
}

#[cfg(all(test, unix))]
pub(crate) fn set_test_after_staging_verify_hook(hook: Option<TestPreMutateHook>) {
    TEST_AFTER_STAGING_VERIFY_HOOK.with(|cell| *cell.borrow_mut() = hook);
}

#[cfg(all(test, unix))]
fn run_test_after_staging_verify_hook(path: &Path) {
    let hook = TEST_AFTER_STAGING_VERIFY_HOOK.with(|cell| cell.borrow_mut().take());
    if let Some(mut f) = hook {
        f(path);
    }
}

#[cfg(all(test, unix))]
pub(crate) fn set_test_after_final_read_hook(hook: Option<TestPreMutateHook>) {
    TEST_AFTER_FINAL_READ_HOOK.with(|cell| *cell.borrow_mut() = hook);
}

#[cfg(all(test, unix))]
fn run_test_after_final_read_hook(path: &Path) {
    let hook = TEST_AFTER_FINAL_READ_HOOK.with(|cell| cell.borrow_mut().take());
    if let Some(mut f) = hook {
        f(path);
    }
}

#[cfg(all(test, unix))]
pub(crate) fn set_test_force_exchange_fallback(force: bool) {
    TEST_FORCE_EXCHANGE_FALLBACK.with(|cell| cell.set(force));
}

#[cfg(all(test, unix))]
pub(crate) fn set_test_force_noreplace_fallback(force: bool) {
    TEST_FORCE_NOREPLACE_FALLBACK.with(|cell| cell.set(force));
}

#[cfg(all(test, unix))]
pub(crate) fn set_test_fail_swap_back(fail: bool) {
    TEST_FAIL_SWAP_BACK.with(|cell| cell.set(fail));
}

#[cfg(all(test, unix))]
pub(crate) fn set_test_fail_aside_file_remove(fail: bool) {
    TEST_FAIL_ASIDE_FILE_REMOVE.with(|cell| cell.set(fail));
}

#[cfg(all(test, unix))]
pub(crate) fn set_test_fail_aside_dir_remove(fail: bool) {
    TEST_FAIL_ASIDE_DIR_REMOVE.with(|cell| cell.set(fail));
}

#[cfg(all(test, unix))]
pub(crate) fn set_test_fail_tmp_file_remove(fail: bool) {
    TEST_FAIL_TMP_FILE_REMOVE.with(|cell| cell.set(fail));
}

#[cfg(all(test, unix))]
static TEST_FAIL_PARENT_DIR_SYNC_GLOBAL: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(all(test, unix))]
pub(crate) fn set_test_fail_parent_dir_sync(fail: bool) {
    TEST_FAIL_PARENT_DIR_SYNC.with(|cell| cell.set(fail));
}

#[cfg(all(test, unix))]
#[allow(dead_code)]
pub(crate) fn set_test_fail_parent_dir_sync_once_any_thread(fail: bool) {
    TEST_FAIL_PARENT_DIR_SYNC_GLOBAL.store(fail, std::sync::atomic::Ordering::SeqCst);
}

/// Normalize an empty parent path (as returned by `Path::new("file").parent()`)
/// to `"."` so `create_dir_all`, `File::open`, and move-aside directories work
/// cleanly for single-component relative paths (Round 36 P3-1).
fn normalize_parent_dir(parent: &Path) -> &Path {
    if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    }
}

/// Synchronize a parent directory after renaming, linking, or removing entries
/// so directory-entry durability is established (Round 35 P2-2, Round 36 P3-1).
/// Ignores only `EINVAL` on special filesystems that do not support directory
/// `fsync(2)`, surfacing genuine I/O or permission failures.
pub(crate) fn sync_parent_dir(parent: &Path) -> std::io::Result<()> {
    let effective_parent = normalize_parent_dir(parent);
    #[cfg(all(test, unix))]
    if TEST_FAIL_PARENT_DIR_SYNC.with(|cell| cell.replace(false))
        || TEST_FAIL_PARENT_DIR_SYNC_GLOBAL.swap(false, std::sync::atomic::Ordering::SeqCst)
    {
        return Err(std::io::Error::from_raw_os_error(libc::EIO));
    }
    let dir = File::open(effective_parent)?;
    match dir.sync_all() {
        Ok(()) => Ok(()),
        #[cfg(unix)]
        Err(e) if e.raw_os_error() == Some(libc::EINVAL) => Ok(()),
        Err(e) => Err(e),
    }
}

#[cfg(all(test, unix))]
fn run_test_pre_mutate_hook(path: &Path) {
    let mut hook = TEST_PRE_MUTATE_HOOK.with(|cell| cell.borrow_mut().take());
    if let Some(ref mut cb) = hook {
        cb(path);
    }
}

#[cfg(all(test, unix))]
fn run_test_pre_restore_hook(path: &Path) {
    let mut hook = TEST_PRE_RESTORE_HOOK.with(|cell| cell.borrow_mut().take());
    if let Some(ref mut cb) = hook {
        cb(path);
    }
}

/// RAII guard that removes a newly created staging file on any early error exit
/// (Round 28 P3-1), bound to the retained staging FD, `(dev, ino)` identity,
/// and expected bytes so a concurrently replaced staging file is never unlinked
/// during error unwinding or cleanup (Round 57 P2-12, Round 58 P2-8).
#[cfg(unix)]
enum OwnedRemoveFailure {
    Changed,
    Io(std::io::Error),
}

/// Re-read `path` via `O_NOFOLLOW | O_NONBLOCK`, confirm exact `(dev, ino)` and
/// exact bytes match `(expected_id, expected_bytes)`, confirm non-following
/// `symlink_metadata(path)` still matches `(dev, ino, len, mtime, mtime_nsec)`
/// while keeping the verified descriptor open, and ONLY THEN unlink `path`
/// (Round 60 P2-7, Round 61 P2-2).
#[cfg(unix)]
fn verify_and_remove_owned_file(
    path: &Path,
    kind: &str,
    max_bytes: u64,
    expected_id: Option<(u64, u64)>,
    expected_bytes: &[u8],
) -> std::result::Result<(), OwnedRemoveFailure> {
    verify_and_remove_owned_file_with_mode(path, kind, max_bytes, expected_id, expected_bytes, None)
}

#[cfg(unix)]
fn verify_and_remove_owned_file_with_mode(
    path: &Path,
    kind: &str,
    max_bytes: u64,
    expected_id: Option<(u64, u64)>,
    expected_bytes: &[u8],
    expected_mode: Option<u32>,
) -> std::result::Result<(), OwnedRemoveFailure> {
    let Some(exp_id) = expected_id else {
        return Err(OwnedRemoveFailure::Changed);
    };
    let Ok(Some((cur_bytes, stable_meta, fd))) =
        read_regular_file_bounded_checked_meta(path, kind, max_bytes, true)
    else {
        return Err(OwnedRemoveFailure::Changed);
    };
    if (stable_meta.dev, stable_meta.ino) != exp_id
        || stable_meta.len != expected_bytes.len() as u64
        || cur_bytes.as_slice() != expected_bytes
        || expected_mode.is_some_and(|exp_m| stable_meta.mode != (exp_m & 0o777))
    {
        return Err(OwnedRemoveFailure::Changed);
    }
    let still_same = matches!(
        std::fs::symlink_metadata(path),
        Ok(m) if m.file_type().is_file() && FdStableMeta::from_meta(&m) == stable_meta
    );
    if !still_same {
        return Err(OwnedRemoveFailure::Changed);
    }
    let res = match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(re) if re.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(re) => Err(OwnedRemoveFailure::Io(re)),
    };
    drop(fd);
    res
}

struct TempFileGuard<'a> {
    path: Option<PathBuf>,
    #[cfg(unix)]
    expected_id: Option<(u64, u64)>,
    expected_bytes: Option<Vec<u8>>,
    max_bytes: u64,
    kind: &'a str,
    /// Open FD retained across staging, publication, and Drop cleanup on Unix
    /// so the kernel cannot recycle `expected_id`'s inode before unlink
    /// verification completes.
    #[cfg(unix)]
    _staged_fd: Option<std::fs::File>,
}

impl<'a> TempFileGuard<'a> {
    fn new(
        path: PathBuf,
        #[cfg(unix)] expected_id: Option<(u64, u64)>,
        max_bytes: u64,
        kind: &'a str,
        #[cfg(unix)] staged_fd: Option<std::fs::File>,
    ) -> Self {
        Self {
            path: Some(path),
            #[cfg(unix)]
            expected_id,
            expected_bytes: None,
            max_bytes,
            kind,
            #[cfg(unix)]
            _staged_fd: staged_fd,
        }
    }

    fn set_verified_payload(
        &mut self,
        #[cfg(unix)] id: Option<(u64, u64)>,
        bytes: Vec<u8>,
        #[cfg(unix)] staged_fd: std::fs::File,
    ) {
        #[cfg(unix)]
        {
            self.expected_id = id;
            self._staged_fd = Some(staged_fd);
        }
        self.expected_bytes = Some(bytes);
    }

    fn disarm(&mut self) {
        self.path = None;
    }

    fn matches_owned_staging(&self, path: &Path) -> bool {
        #[cfg(unix)]
        {
            let Some(exp_id) = self.expected_id else {
                return false;
            };
            if let Some(ref exp_bytes) = self.expected_bytes {
                let bytes_ok = matches!(
                    read_regular_file_bounded(path, self.kind, self.max_bytes),
                    Ok(Some((ref cur_b, cur_id)))
                        if cur_id == Some(exp_id) && cur_b.as_slice() == exp_bytes.as_slice()
                );
                if !bytes_ok {
                    return false;
                }
                #[cfg(test)]
                run_test_after_staging_verify_hook(path);
                // Re-read exact bytes AND compare pre-read vs post-read FD
                // metadata and non-following pathname metadata (`dev, ino, len,
                // mtime_ns, ctime_ns`) so even a same-length in-place edit
                // arriving during or immediately after the read is caught and
                // preserved (Round 58 P2-8, Round 59 P2-8, Round 61 P2-2, Round 62 P2-2).
                let Ok(Some((ref cur_b2, stable_meta, _fd2))) =
                    read_regular_file_bounded_checked_meta(path, self.kind, self.max_bytes, true)
                else {
                    return false;
                };
                if (stable_meta.dev, stable_meta.ino) != exp_id
                    || stable_meta.len != exp_bytes.len() as u64
                    || cur_b2.as_slice() != exp_bytes.as_slice()
                {
                    return false;
                }
                return matches!(
                    std::fs::symlink_metadata(path),
                    Ok(m) if m.file_type().is_file() && FdStableMeta::from_meta(&m) == stable_meta
                );
            }
            // Revalidate the pathname's non-following `(dev, ino)` immediately
            // BEFORE unlinking when no payload bytes have been committed yet.
            matches!(
                std::fs::symlink_metadata(path),
                Ok(m) if m.file_type().is_file() && (m.dev(), m.ino()) == exp_id
            )
        }
        #[cfg(not(unix))]
        {
            if let Some(ref exp_bytes) = self.expected_bytes {
                matches!(
                    read_regular_file_bounded(path, self.kind, self.max_bytes),
                    Ok(Some((ref cur_b, _))) if cur_b.as_slice() == exp_bytes.as_slice()
                )
            } else {
                true
            }
        }
    }

    /// Explicitly remove the staging file after successful hard-link
    /// publication so an unsuccessful unlink (or concurrent replacement of the
    /// staging file) is surfaced rather than silently ignored or deleting an
    /// external replacement (Round 35 P3-5, Round 58 P2-8).
    fn remove_now(mut self) -> std::io::Result<()> {
        let Some(path) = self.path.take() else {
            return Ok(());
        };
        #[cfg(all(test, unix))]
        if TEST_FAIL_TMP_FILE_REMOVE.with(|cell| cell.replace(false)) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "injected temp-file remove failure",
            ));
        }
        if !self.matches_owned_staging(&path) {
            return Err(std::io::Error::other(
                "staging file changed identity or contents before cleanup; left untouched",
            ));
        }
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }
}

impl Drop for TempFileGuard<'_> {
    fn drop(&mut self) {
        if let Some(p) = self.path.take() {
            if self.matches_owned_staging(&p) {
                let _ = std::fs::remove_file(&p);
            }
        }
    }
}

#[cfg(unix)]
fn clear_errno() -> std::io::Result<()> {
    #[cfg(any(target_os = "linux", target_os = "l4re", target_os = "dragonfly"))]
    {
        extern "C" {
            fn __errno_location() -> *mut libc::c_int;
        }
        unsafe {
            *__errno_location() = 0;
        }
        Ok(())
    }
    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
    {
        extern "C" {
            fn __error() -> *mut libc::c_int;
        }
        unsafe {
            *__error() = 0;
        }
        Ok(())
    }
    #[cfg(any(target_os = "android", target_os = "openbsd", target_os = "netbsd"))]
    {
        extern "C" {
            fn __errno() -> *mut libc::c_int;
        }
        unsafe {
            *__errno() = 0;
        }
        Ok(())
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "l4re",
        target_os = "dragonfly",
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "android",
        target_os = "openbsd",
        target_os = "netbsd",
    )))]
    {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "errno reset before readdir is not supported on this platform",
        ))
    }
}

/// Inspect a pinned directory file descriptor for any entry other than `.` and
/// `..`. Resets `errno` before every `readdir(3)` call and checks `errno` on
/// `NULL` so I/O or permission errors are never misclassified as an empty
/// directory (Round 57 P2-5, Round 58 P3-2).
#[cfg(unix)]
pub(crate) fn is_dir_fd_empty(dir_fd: &std::fs::File) -> std::io::Result<bool> {
    use std::ffi::CStr;
    use std::os::unix::io::IntoRawFd;

    struct DirGuard(*mut libc::DIR);
    impl Drop for DirGuard {
        fn drop(&mut self) {
            unsafe {
                libc::closedir(self.0);
            }
        }
    }

    let dup = dir_fd.try_clone()?;
    let raw = dup.into_raw_fd();
    let dirp = unsafe { libc::fdopendir(raw) };
    if dirp.is_null() {
        let err = std::io::Error::last_os_error();
        unsafe {
            libc::close(raw);
        }
        return Err(err);
    }
    let _guard = DirGuard(dirp);
    unsafe {
        libc::rewinddir(dirp);
    }
    loop {
        clear_errno()?;
        let ent = unsafe { libc::readdir(dirp) };
        if ent.is_null() {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error().unwrap_or(0) != 0 {
                return Err(err);
            }
            return Ok(true);
        }
        let name = unsafe { CStr::from_ptr((*ent).d_name.as_ptr()) }.to_bytes();
        if name != b"." && name != b".." {
            return Ok(false);
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn path_to_cstring(path: &Path) -> std::io::Result<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "path contains NUL"))
}

#[cfg(unix)]
fn is_rename_flags_unsupported(err: &std::io::Error) -> bool {
    matches!(
        err.raw_os_error(),
        Some(code)
            if code == libc::ENOSYS
                || code == libc::EINVAL
                || code == libc::ENOTSUP
                || code == libc::EOPNOTSUPP
    )
}

#[cfg(unix)]
fn atomic_exchange_paths(a: &Path, b: &Path, is_swap_back: bool) -> std::io::Result<()> {
    #[cfg(test)]
    if is_swap_back && TEST_FAIL_SWAP_BACK.with(|c| c.get()) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "simulated swap-back failure",
        ));
    }
    #[cfg(not(test))]
    let _ = is_swap_back;

    #[cfg(test)]
    if !is_swap_back && TEST_FORCE_EXCHANGE_FALLBACK.with(|c| c.get()) {
        return Err(std::io::Error::from_raw_os_error(libc::ENOSYS));
    }

    #[cfg(target_os = "linux")]
    {
        let a_c = path_to_cstring(a)?;
        let b_c = path_to_cstring(b)?;
        let rc = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                libc::AT_FDCWD,
                a_c.as_ptr(),
                libc::AT_FDCWD,
                b_c.as_ptr(),
                libc::RENAME_EXCHANGE as libc::c_uint,
            )
        };
        if rc == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }
    #[cfg(target_os = "macos")]
    {
        extern "C" {
            fn renamex_np(
                from: *const libc::c_char,
                to: *const libc::c_char,
                flags: libc::c_uint,
            ) -> libc::c_int;
        }
        const RENAME_SWAP: libc::c_uint = 0x0000_0002;
        let a_c = path_to_cstring(a)?;
        let b_c = path_to_cstring(b)?;
        let rc = unsafe { renamex_np(a_c.as_ptr(), b_c.as_ptr(), RENAME_SWAP) };
        if rc == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (a, b);
        Err(std::io::Error::from_raw_os_error(libc::ENOSYS))
    }
}

/// Probe whether the filesystem hosting `dir` supports atomic two-path exchange
/// (`renameat2(RENAME_EXCHANGE)` on Linux, `renamex_np(RENAME_SWAP)` on macOS)
/// (Round 29 P3-2).
#[cfg(all(test, unix))]
pub(crate) fn probe_atomic_exchange_supported(dir: &Path) -> bool {
    let id = crate::state::new_instance_id();
    let a = dir.join(format!(".cryo-probe-a.{id}"));
    let b = dir.join(format!(".cryo-probe-b.{id}"));
    if std::fs::write(&a, b"a").is_err() || std::fs::write(&b, b"b").is_err() {
        let _ = std::fs::remove_file(&a);
        let _ = std::fs::remove_file(&b);
        return false;
    }
    let prev_force = TEST_FORCE_EXCHANGE_FALLBACK.with(|c| c.replace(false));
    let prev_fail = TEST_FAIL_SWAP_BACK.with(|c| c.replace(false));
    let supported = atomic_exchange_paths(&a, &b, false).is_ok();
    TEST_FORCE_EXCHANGE_FALLBACK.with(|c| c.set(prev_force));
    TEST_FAIL_SWAP_BACK.with(|c| c.set(prev_fail));
    let _ = std::fs::remove_file(&a);
    let _ = std::fs::remove_file(&b);
    supported
}

#[cfg(unix)]
fn atomic_rename_noreplace(src: &Path, dst: &Path) -> std::io::Result<()> {
    #[cfg(test)]
    if TEST_FORCE_NOREPLACE_FALLBACK.with(|c| c.get()) {
        return Err(std::io::Error::from_raw_os_error(libc::ENOSYS));
    }
    #[cfg(target_os = "linux")]
    {
        let s_c = path_to_cstring(src)?;
        let d_c = path_to_cstring(dst)?;
        let rc = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                libc::AT_FDCWD,
                s_c.as_ptr(),
                libc::AT_FDCWD,
                d_c.as_ptr(),
                libc::RENAME_NOREPLACE as libc::c_uint,
            )
        };
        if rc == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }
    #[cfg(target_os = "macos")]
    {
        extern "C" {
            fn renamex_np(
                from: *const libc::c_char,
                to: *const libc::c_char,
                flags: libc::c_uint,
            ) -> libc::c_int;
        }
        const RENAME_EXCL: libc::c_uint = 0x0000_0004;
        let s_c = path_to_cstring(src)?;
        let d_c = path_to_cstring(dst)?;
        let rc = unsafe { renamex_np(s_c.as_ptr(), d_c.as_ptr(), RENAME_EXCL) };
        if rc == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        std::fs::hard_link(src, dst)?;
        let _ = std::fs::remove_file(src);
        Ok(())
    }
}

/// Reset thread-local `errno` to `0` before calling `libc::readdir` so callers
/// can reliably distinguish end-of-directory (`null` with `errno == 0`) from a
/// directory enumeration error (`null` with `errno != 0`). Returns `true` when
/// `errno` was cleared on this platform (Round 78 P2-7).
#[cfg(unix)]
pub(crate) fn clear_errno_for_readdir() -> bool {
    #[cfg(target_os = "linux")]
    {
        unsafe {
            *libc::__errno_location() = 0;
        }
        true
    }
    #[cfg(target_os = "macos")]
    {
        extern "C" {
            fn __error() -> *mut libc::c_int;
        }
        unsafe {
            *__error() = 0;
        }
        true
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        false
    }
}

/// Atomically publish a directory (or entry) `src_name -> dst_name` inside the
/// pinned directory descriptor `parent_fd`, strictly refusing to overwrite an
/// existing destination (`RENAME_NOREPLACE` on Linux, `renameatx_np` with
/// `RENAME_EXCL` on macOS) so directory ownership can be pinned before the
/// directory ever appears at its final name (Round 55 P3-1).
#[cfg(unix)]
pub(crate) fn renameat_dir_noreplace(
    parent_fd: std::os::unix::io::RawFd,
    src_name: &std::ffi::CStr,
    dst_name: &std::ffi::CStr,
) -> std::io::Result<()> {
    renameat_dir_noreplace_between(parent_fd, src_name, parent_fd, dst_name)
}

#[cfg(all(unix, test))]
thread_local! {
    pub(crate) static TEST_FORCE_RENAMEAT_FLAGS_ENOSYS: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

#[cfg(unix)]
pub(crate) fn renameat_dir_noreplace_between(
    src_dir_fd: std::os::unix::io::RawFd,
    src_name: &std::ffi::CStr,
    dst_dir_fd: std::os::unix::io::RawFd,
    dst_name: &std::ffi::CStr,
) -> std::io::Result<()> {
    #[cfg(test)]
    if TEST_FORCE_RENAMEAT_FLAGS_ENOSYS.with(|c| c.get()) {
        return Err(std::io::Error::from_raw_os_error(libc::ENOSYS));
    }
    #[cfg(target_os = "linux")]
    {
        let rc = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                src_dir_fd,
                src_name.as_ptr(),
                dst_dir_fd,
                dst_name.as_ptr(),
                libc::RENAME_NOREPLACE as libc::c_uint,
            )
        };
        if rc == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }
    #[cfg(target_os = "macos")]
    {
        extern "C" {
            fn renameatx_np(
                fromfd: libc::c_int,
                from: *const libc::c_char,
                tofd: libc::c_int,
                to: *const libc::c_char,
                flags: libc::c_uint,
            ) -> libc::c_int;
        }
        const RENAME_EXCL: libc::c_uint = 0x0000_0004;
        let rc = unsafe {
            renameatx_np(
                src_dir_fd,
                src_name.as_ptr(),
                dst_dir_fd,
                dst_name.as_ptr(),
                RENAME_EXCL,
            )
        };
        if rc == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (src_dir_fd, src_name, dst_dir_fd, dst_name);
        Err(std::io::Error::from_raw_os_error(libc::ENOSYS))
    }
}

/// Atomically exchange two entries `a_name <-> b_name` inside the pinned
/// directory descriptor `parent_fd` (`RENAME_EXCHANGE` on Linux,
/// `renameatx_np` with `RENAME_SWAP` on macOS) so rollback/replacement has
/// zero check-to-replace gap and zero missing-file window (Round 68 P2-8).
#[cfg(unix)]
pub(crate) fn renameat_dir_exchange(
    parent_fd: std::os::unix::io::RawFd,
    a_name: &std::ffi::CStr,
    b_name: &std::ffi::CStr,
) -> std::io::Result<()> {
    #[cfg(test)]
    if TEST_FORCE_RENAMEAT_FLAGS_ENOSYS.with(|c| c.get()) {
        return Err(std::io::Error::from_raw_os_error(libc::ENOSYS));
    }
    #[cfg(target_os = "linux")]
    {
        let rc = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                parent_fd,
                a_name.as_ptr(),
                parent_fd,
                b_name.as_ptr(),
                libc::RENAME_EXCHANGE as libc::c_uint,
            )
        };
        if rc == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }
    #[cfg(target_os = "macos")]
    {
        extern "C" {
            fn renameatx_np(
                fromfd: libc::c_int,
                from: *const libc::c_char,
                tofd: libc::c_int,
                to: *const libc::c_char,
                flags: libc::c_uint,
            ) -> libc::c_int;
        }
        const RENAME_SWAP: libc::c_uint = 0x0000_0002;
        let rc = unsafe {
            renameatx_np(
                parent_fd,
                a_name.as_ptr(),
                parent_fd,
                b_name.as_ptr(),
                RENAME_SWAP,
            )
        };
        if rc == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (parent_fd, a_name, b_name);
        Err(std::io::Error::from_raw_os_error(libc::ENOSYS))
    }
}

#[cfg(unix)]
struct ScopedAsideDir {
    path: PathBuf,
    removed: bool,
}

#[cfg(unix)]
impl ScopedAsideDir {
    fn create_in(parent: &Path, prefix: &str) -> Result<Self> {
        use std::os::unix::fs::DirBuilderExt;
        for _ in 0..32 {
            let candidate = parent.join(format!(".{prefix}.{}", crate::state::new_instance_id()));
            let mut builder = std::fs::DirBuilder::new();
            builder.mode(0o700);
            match builder.create(&candidate) {
                Ok(()) => {
                    return Ok(Self {
                        path: candidate,
                        removed: false,
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => {
                    return Err(anyhow::Error::from(e).context(format!(
                        "failed to create isolated move-aside directory in {}",
                        parent.display()
                    )));
                }
            }
        }
        bail!(
            "failed to allocate isolated move-aside directory in {}",
            parent.display()
        )
    }

    fn create_at_exact(candidate: PathBuf) -> Result<Self> {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = std::fs::DirBuilder::new();
        builder.mode(0o700);
        builder.create(&candidate).with_context(|| {
            format!(
                "failed to create durable transaction directory {} (an unresolved interrupted transaction may exist)",
                candidate.display()
            )
        })?;
        Ok(Self {
            path: candidate,
            removed: false,
        })
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn remove_now(mut self) -> std::io::Result<()> {
        self.removed = true;
        #[cfg(test)]
        if TEST_FAIL_ASIDE_DIR_REMOVE.with(|cell| cell.replace(false)) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "injected aside-dir remove failure",
            ));
        }
        match std::fs::remove_dir(&self.path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }
}

/// Atomically restore an isolated regular file (`src`) to `dst` ONLY when `dst`
/// is absent (never overwriting a concurrent file), using `RENAME_NOREPLACE` /
/// `RENAME_EXCL` with hard-link fallback (Round 31 P2-10).
#[cfg(unix)]
pub(crate) fn restore_isolated_file_if_absent(src: &Path, dst: &Path) -> std::io::Result<()> {
    match atomic_rename_noreplace(src, dst) {
        Ok(()) => Ok(()),
        Err(e) if is_rename_flags_unsupported(&e) => {
            std::fs::hard_link(src, dst)?;
            let _ = std::fs::remove_file(src);
            Ok(())
        }
        Err(e) => Err(e),
    }
}

#[cfg(unix)]
impl Drop for ScopedAsideDir {
    fn drop(&mut self) {
        if !self.removed {
            let _ = std::fs::remove_dir(&self.path);
        }
    }
}

#[cfg(unix)]
fn persist_displaced_object(displaced_path: &Path, orig_path: &Path) -> PathBuf {
    if let Some(parent) = orig_path.parent() {
        let base_name = orig_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file");
        for _ in 0..32 {
            let dest = parent.join(format!(
                ".{base_name}.cryo-displaced.{}",
                crate::state::new_instance_id()
            ));
            match atomic_rename_noreplace(displaced_path, &dest) {
                Ok(()) => return dest,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) if is_rename_flags_unsupported(&e) => {
                    if std::fs::hard_link(displaced_path, &dest).is_ok() {
                        let _ = std::fs::remove_file(displaced_path);
                        return dest;
                    }
                    break;
                }
                Err(_) => break,
            }
        }
    }
    displaced_path.to_path_buf()
}

#[cfg(unix)]
enum RestoreDisplacedOutcome {
    RestoredToOrig(String),
    PreservedAt(PathBuf, String),
}

#[cfg(unix)]
fn restore_or_preserve_displaced(
    displaced_path: &Path,
    orig_path: &Path,
) -> RestoreDisplacedOutcome {
    match atomic_rename_noreplace(displaced_path, orig_path) {
        Ok(()) => {
            return RestoreDisplacedOutcome::RestoredToOrig(format!(
                "restored displaced object to {}",
                orig_path.display()
            ));
        }
        Err(e) if is_rename_flags_unsupported(&e) => {
            if std::fs::hard_link(displaced_path, orig_path).is_ok() {
                let _ = std::fs::remove_file(displaced_path);
                return RestoreDisplacedOutcome::RestoredToOrig(format!(
                    "restored displaced file to {}",
                    orig_path.display()
                ));
            }
        }
        Err(_) => {}
    }
    let saved = persist_displaced_object(displaced_path, orig_path);
    let msg = format!("preserved displaced object at {}", saved.display());
    RestoreDisplacedOutcome::PreservedAt(saved, msg)
}

fn verify_expected_file_state(
    path: &Path,
    kind: &str,
    max_bytes: u64,
    expected: ExpectedFileState<'_>,
) -> Result<Option<u32>> {
    match expected {
        ExpectedFileState::MustBeAbsent => match std::fs::symlink_metadata(path) {
            Ok(_) => Err(anyhow::Error::new(FileIdentityMismatchError(format!(
                "{kind} {} appeared concurrently before atomic publication; refusing to overwrite",
                path.display()
            )))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(anyhow::Error::from(e).context(format!(
                "failed to inspect {kind} {} before publication",
                path.display()
            ))),
        },
        ExpectedFileState::MustMatch { id, bytes } => {
            match std::fs::symlink_metadata(path) {
                Ok(m) if m.file_type().is_symlink() || !m.file_type().is_file() => {
                    return Err(anyhow::Error::new(FileIdentityMismatchError(format!(
                        "{kind} {} was replaced by a symlink or non-regular file before atomic publication; refusing to overwrite",
                        path.display()
                    ))));
                }
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Err(anyhow::Error::new(FileIdentityMismatchError(format!(
                        "{kind} {} disappeared concurrently before atomic publication; refusing to recreate",
                        path.display()
                    ))));
                }
                Err(e) => {
                    return Err(anyhow::Error::from(e).context(format!(
                        "failed to inspect {kind} {} before publication",
                        path.display()
                    )));
                }
            }
            let Some((disk_bytes, cur_id)) = read_regular_file_bounded(path, kind, max_bytes)?
            else {
                return Err(anyhow::Error::new(FileIdentityMismatchError(format!(
                    "{kind} {} disappeared concurrently before atomic publication; refusing to recreate",
                    path.display()
                ))));
            };
            #[cfg(unix)]
            {
                if id.is_none() || cur_id != id {
                    return Err(anyhow::Error::new(FileIdentityMismatchError(format!(
                        "{kind} {} was replaced concurrently before atomic publication; refusing to overwrite",
                        path.display()
                    ))));
                }
            }
            #[cfg(not(unix))]
            let _ = (id, cur_id);
            if disk_bytes != bytes {
                return Err(anyhow::Error::new(FileIdentityMismatchError(format!(
                    "{kind} {} was modified in place on disk before atomic publication; refusing to overwrite",
                    path.display()
                ))));
            }
            #[cfg(unix)]
            let mode = {
                use std::os::unix::fs::PermissionsExt;
                std::fs::symlink_metadata(path)
                    .ok()
                    .map(|m| m.permissions().mode() & 0o777)
            };
            #[cfg(not(unix))]
            let mode = None;
            Ok(mode)
        }
    }
}

/// Recovery-preserving, symlink-safe checked atomic publication shared by
/// service unit files, token stores, and host configuration files (Round 27
/// P2-6, Round 28 P2-7/P2-8/P3-1, Round 29 P2-6).
pub(crate) fn write_file_checked_no_follow(
    path: &Path,
    kind: &str,
    bytes: &[u8],
    max_bytes: u64,
    mode_opt: Option<u32>,
    expected: ExpectedFileState<'_>,
) -> Result<Option<(u64, u64)>> {
    write_file_checked_no_follow_inner(
        path, kind, bytes, max_bytes, mode_opt, expected, false, None,
    )
    .map(|(id, _)| id)
}

/// Checked atomic publication that isolates and verifies the displaced file
/// inside an optional deterministic transaction directory (`tx_dir`) BEFORE
/// ever exposing the new staged bytes at `path` (Round 30 P1-2, Round 31 P2-10),
/// returning BOTH the Unix `(dev, ino)` identity and staging `Metadata`.
/// Used for credential stores (`cryohub-tokens.json`) so a concurrent external
/// rotation or revocation can NEVER be overwritten or temporarily replaced by a
/// stale draft, AND a crash mid-isolation leaves a deterministic recovery
/// record under `tx_dir/orig`.
pub(crate) fn write_file_checked_no_follow_isolate_returning_meta(
    path: &Path,
    kind: &str,
    bytes: &[u8],
    max_bytes: u64,
    mode_opt: Option<u32>,
    expected: ExpectedFileState<'_>,
    tx_dir: Option<&Path>,
) -> Result<(Option<(u64, u64)>, std::fs::Metadata)> {
    write_file_checked_no_follow_inner(
        path, kind, bytes, max_bytes, mode_opt, expected, true, tx_dir,
    )
}

#[allow(clippy::too_many_arguments)]
fn write_file_checked_no_follow_inner(
    path: &Path,
    kind: &str,
    bytes: &[u8],
    max_bytes: u64,
    mode_opt: Option<u32>,
    expected: ExpectedFileState<'_>,
    isolate_before_publish: bool,
    tx_dir: Option<&Path>,
) -> Result<(Option<(u64, u64)>, std::fs::Metadata)> {
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    if bytes.len() as u64 > max_bytes {
        bail!(
            "refusing to write {kind} {} exceeding {max_bytes}-byte safety limit ({} bytes)",
            path.display(),
            bytes.len()
        );
    }

    let existing_mode = verify_expected_file_state(path, kind, max_bytes, expected)?;
    let parent = normalize_parent_dir(
        path.parent()
            .with_context(|| format!("{kind} path {} has no parent directory", path.display()))?,
    );
    std::fs::create_dir_all(parent)
        .with_context(|| format!("failed to create directory {}", parent.display()))?;

    #[cfg(unix)]
    let target_mode = mode_opt
        .or(existing_mode)
        .map(|m| m & 0o777)
        .unwrap_or(0o600);
    #[cfg(not(unix))]
    let _ = (existing_mode, mode_opt);

    let base_name = path.file_name().unwrap_or_default().to_string_lossy();
    for _ in 0..16 {
        let tmp_path = path.with_file_name(format!(
            ".{base_name}.cryo-tmp.{}",
            crate::state::new_instance_id()
        ));
        let mut opts = OpenOptions::new();
        opts.read(true).write(true).create_new(true);
        #[cfg(unix)]
        opts.mode(0o600);
        match opts.open(&tmp_path) {
            Ok(mut file) => {
                #[cfg(unix)]
                let initial_id = file.metadata().ok().map(|m| (m.dev(), m.ino()));
                #[cfg(unix)]
                let initial_fd = file.try_clone().ok();
                let mut tmp_guard = TempFileGuard::new(
                    tmp_path.clone(),
                    #[cfg(unix)]
                    initial_id,
                    max_bytes,
                    kind,
                    #[cfg(unix)]
                    initial_fd,
                );
                let mut staged_id: Option<(u64, u64)> = None;
                let write_res = (|| -> Result<std::fs::Metadata> {
                    file.write_all(bytes)?;
                    file.flush()?;
                    #[cfg(unix)]
                    if target_mode != 0o600 {
                        file.set_permissions(std::fs::Permissions::from_mode(target_mode))?;
                    }
                    file.sync_all()?;
                    let meta = file.metadata()?;
                    #[cfg(unix)]
                    {
                        staged_id = Some((meta.dev(), meta.ino()));
                    }
                    Ok(meta)
                })();
                let staged_meta = write_res
                    .with_context(|| format!("failed to stage {kind} {}", path.display()))?;
                // Bind `TempFileGuard` to the exact verified `(dev, ino)`,
                // staged bytes, and open FD so both post-publication
                // verification AND error-unwinding cleanup never unlink a
                // concurrently replaced staging file (Round 57 P2-12,
                // Round 58 P2-8).
                tmp_guard.set_verified_payload(
                    #[cfg(unix)]
                    staged_id,
                    bytes.to_vec(),
                    #[cfg(unix)]
                    file,
                );
                #[cfg(not(unix))]
                drop(file);
                verify_expected_file_state(path, kind, max_bytes, expected)?;
                let matches_staged = |target: &Path| -> bool {
                    #[cfg(unix)]
                    {
                        staged_id.is_some()
                            && matches!(
                                read_regular_file_bounded(target, kind, max_bytes),
                                Ok(Some((ref cur_b, cur_id)))
                                    if cur_id == staged_id && cur_b.as_slice() == bytes
                            )
                    }
                    #[cfg(not(unix))]
                    {
                        matches!(
                            read_regular_file_bounded(target, kind, max_bytes),
                            Ok(Some((ref cur_b, _))) if cur_b.as_slice() == bytes
                        )
                    }
                };
                if !matches_staged(&tmp_path) {
                    tmp_guard.disarm();
                    return Err(anyhow::Error::new(FileIdentityMismatchError(format!(
                        "staged {kind} source {} was modified or replaced before publication of {}; refusing to publish",
                        tmp_path.display(),
                        path.display()
                    ))));
                }

                match expected {
                    ExpectedFileState::MustBeAbsent => match std::fs::hard_link(&tmp_path, path) {
                        Ok(()) => {
                            if !matches_staged(path) {
                                if !matches_staged(&tmp_path) {
                                    tmp_guard.disarm();
                                }
                                return Err(anyhow::Error::new(PartialPublishMismatchError {
                                    message: format!(
                                        "staged {kind} source was replaced during atomic publication of {}; refusing to claim ownership",
                                        path.display()
                                    ),
                                    staged_still_at_dest: None,
                                    displaced_path: None,
                                    tx_marker_path: None,
                                    published_cleanly_before_finalization_failure: false,
                                    staged_bytes: None,
                                    leftover_staging_path: None,
                                }));
                            }
                            let mut post_issues: Vec<String> = Vec::new();
                            let tmp_remove_failed = match tmp_guard.remove_now() {
                                Ok(()) => false,
                                Err(re) => {
                                    post_issues.push(format!(
                                        "failed to remove staging file {}: {re}",
                                        tmp_path.display()
                                    ));
                                    true
                                }
                            };
                            if let Err(se) = sync_parent_dir(parent) {
                                post_issues.push(format!(
                                    "failed to sync parent directory {}: {se}",
                                    parent.display()
                                ));
                            }
                            if !post_issues.is_empty() {
                                return Err(anyhow::Error::new(PartialPublishMismatchError {
                                    message: format!(
                                        "published new {kind} {}, but post-publication finalization failed ({})",
                                        path.display(),
                                        post_issues.join("; ")
                                    ),
                                    staged_still_at_dest: staged_id,
                                    displaced_path: None,
                                    tx_marker_path: None,
                                    published_cleanly_before_finalization_failure: true,
                                    staged_bytes: Some(bytes.to_vec()),
                                    leftover_staging_path: tmp_remove_failed.then_some(tmp_path),
                                }));
                            }
                            return Ok((staged_id, staged_meta));
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                            return Err(anyhow::Error::new(FileIdentityMismatchError(format!(
                                "{kind} {} was created concurrently before atomic publication; refusing to overwrite",
                                path.display()
                            ))));
                        }
                        Err(e) => {
                            return Err(anyhow::Error::from(e).context(format!(
                                "failed to atomically publish new {kind} {}",
                                path.display()
                            )));
                        }
                    },
                    ExpectedFileState::MustMatch {
                        id: expected_id,
                        bytes: expected_bytes,
                    } => {
                        #[cfg(unix)]
                        {
                            #[cfg(test)]
                            run_test_pre_mutate_hook(path);

                            let exchange_attempt = if isolate_before_publish {
                                Err(std::io::Error::from_raw_os_error(libc::ENOSYS))
                            } else {
                                atomic_exchange_paths(&tmp_path, path, false)
                            };
                            match exchange_attempt {
                                Ok(()) => {
                                    // `tmp_path` now holds the displaced destination object.
                                    tmp_guard.disarm();
                                    // Retain an open non-following FD on the verified displaced
                                    // object across `matches_staged(path)` and re-verify
                                    // `symlink_metadata(&tmp_path)` immediately BEFORE unlinking
                                    // so a replacement arriving during published-file verification
                                    // can never be removed (Round 60 P2-7).
                                    let displaced_pin_fd = match read_regular_file_bounded_with_fd(
                                        &tmp_path, kind, max_bytes,
                                    ) {
                                        Ok(Some((ref disp_bytes, disp_id, fd)))
                                            if expected_id.is_some()
                                                && disp_id == expected_id
                                                && disp_bytes.as_slice() == expected_bytes =>
                                        {
                                            Some(fd)
                                        }
                                        _ => None,
                                    };
                                    let displaced_matches = displaced_pin_fd.is_some();
                                    let published_matches = matches_staged(path);
                                    if displaced_matches && published_matches {
                                        #[cfg(test)]
                                        run_test_after_staging_verify_hook(&tmp_path);
                                        let mut post_issues: Vec<String> = Vec::new();
                                        let tmp_remove_failed = match verify_and_remove_owned_file(
                                            &tmp_path,
                                            kind,
                                            max_bytes,
                                            expected_id,
                                            expected_bytes,
                                        ) {
                                            Ok(()) => false,
                                            Err(OwnedRemoveFailure::Changed) => {
                                                post_issues.push(format!(
                                                    "displaced {kind} staging file {} changed identity or contents before cleanup; preserved untouched",
                                                    tmp_path.display()
                                                ));
                                                true
                                            }
                                            Err(OwnedRemoveFailure::Io(re)) => {
                                                post_issues.push(format!(
                                                    "failed to remove displaced {kind} staging file {}: {re}",
                                                    tmp_path.display()
                                                ));
                                                true
                                            }
                                        };
                                        drop(displaced_pin_fd);
                                        if let Err(se) = sync_parent_dir(parent) {
                                            post_issues.push(format!(
                                                "failed to sync parent directory {}: {se}",
                                                parent.display()
                                            ));
                                        }
                                        if !post_issues.is_empty() {
                                            return Err(anyhow::Error::new(
                                                PartialPublishMismatchError {
                                                    message: format!(
                                                        "published replacement {kind} {}, but post-publication finalization failed ({})",
                                                        path.display(),
                                                        post_issues.join("; ")
                                                    ),
                                                    staged_still_at_dest: staged_id,
                                                    displaced_path: tmp_remove_failed
                                                        .then_some(tmp_path),
                                                    tx_marker_path: None,
                                                    published_cleanly_before_finalization_failure: true,
                                                    staged_bytes: Some(bytes.to_vec()),
                                                    leftover_staging_path: None,
                                                },
                                            ));
                                        }
                                        return Ok((staged_id, staged_meta));
                                    }
                                    if displaced_matches && !published_matches {
                                        // Staged source was replaced before atomic exchange:
                                        // `tmp_path` holds our displaced original while `path`
                                        // holds an unverified file. Preserve `tmp_path` instead
                                        // of discarding it (Round 57 P2-12).
                                        let saved = persist_displaced_object(&tmp_path, path);
                                        return Err(anyhow::Error::new(
                                            PartialPublishMismatchError {
                                                message: format!(
                                                    "staged {kind} source was replaced before atomic exchange of {}; preserved displaced original",
                                                    path.display()
                                                ),
                                                staged_still_at_dest: None,
                                                displaced_path: Some(saved),
                                                tx_marker_path: None,
                                                published_cleanly_before_finalization_failure: false,
                                                staged_bytes: None,
                                                leftover_staging_path: None,
                                            },
                                        ));
                                    }
                                    // Displaced object diverged: attempt atomic swap-back ONLY
                                    // while `path` still holds our exact staged file.
                                    let path_still_staged = staged_id.is_some()
                                        && matches!(
                                            read_regular_file_bounded(path, kind, max_bytes),
                                            Ok(Some((ref cur_b, cur_id)))
                                                if cur_id == staged_id
                                                    && cur_b.as_slice() == bytes
                                        );
                                    if path_still_staged
                                        && atomic_exchange_paths(&tmp_path, path, true).is_ok()
                                    {
                                        let swapped_out_fd = match read_regular_file_bounded_with_fd(
                                            &tmp_path, kind, max_bytes,
                                        ) {
                                            Ok(Some((ref cur_b, cur_id, fd)))
                                                if staged_id.is_some()
                                                    && cur_id == staged_id
                                                    && cur_b.as_slice() == bytes =>
                                            {
                                                Some(fd)
                                            }
                                            _ => None,
                                        };
                                        if let Some(swapped_pin_fd) = swapped_out_fd {
                                            #[cfg(test)]
                                            run_test_after_staging_verify_hook(&tmp_path);
                                            let cleanup_res = verify_and_remove_owned_file(
                                                &tmp_path, kind, max_bytes, staged_id, bytes,
                                            );
                                            drop(swapped_pin_fd);
                                            match cleanup_res {
                                                Ok(()) => {}
                                                Err(OwnedRemoveFailure::Changed) => {
                                                    return Err(anyhow::Error::new(
                                                        PartialPublishMismatchError {
                                                            message: format!(
                                                                "{kind} {} was replaced or modified concurrently before atomic replacement \
                                                                 (atomically restored concurrent object), and swapped-back staging file {} \
                                                                 changed before cleanup; preserved untouched",
                                                                path.display(),
                                                                tmp_path.display()
                                                            ),
                                                            staged_still_at_dest: None,
                                                            displaced_path: Some(tmp_path),
                                                            tx_marker_path: None,
                                                            published_cleanly_before_finalization_failure: false,
                                                            staged_bytes: None,
                                                            leftover_staging_path: None,
                                                        },
                                                    ));
                                                }
                                                Err(OwnedRemoveFailure::Io(re)) => {
                                                    eprintln!(
                                                        "warning: failed to remove swapped-back {kind} staging file {}: {re}",
                                                        tmp_path.display()
                                                    );
                                                }
                                            }
                                            return Err(anyhow::Error::new(
                                                FileIdentityMismatchError(format!(
                                                    "{kind} {} was replaced or modified concurrently before atomic replacement (atomically restored concurrent object); refusing to overwrite",
                                                    path.display()
                                                )),
                                            ));
                                        }
                                        let saved = persist_displaced_object(&tmp_path, path);
                                        return Err(anyhow::Error::new(
                                            PartialPublishMismatchError {
                                                message: format!(
                                                    "{kind} {} encountered a third concurrent write during swap-back",
                                                    path.display()
                                                ),
                                                staged_still_at_dest: None,
                                                displaced_path: Some(saved),
                                                tx_marker_path: None,
                                                published_cleanly_before_finalization_failure: false,
                                                staged_bytes: None,
                                                leftover_staging_path: None,
                                            },
                                        ));
                                    }
                                    // Swap-back failed or was skipped because `path` changed:
                                    // preserve the displaced concurrent object AND report
                                    // whether our staged file still sits at `path` (Round 28 P2-8).
                                    let saved = persist_displaced_object(&tmp_path, path);
                                    let still_ours = if staged_id.is_some()
                                        && matches!(
                                            read_regular_file_bounded(path, kind, max_bytes),
                                            Ok(Some((ref cur_b, cur_id)))
                                                if cur_id == staged_id
                                                    && cur_b.as_slice() == bytes
                                        ) {
                                        staged_id
                                    } else {
                                        None
                                    };
                                    return Err(anyhow::Error::new(PartialPublishMismatchError {
                                        message: format!(
                                            "{kind} {} was replaced or modified concurrently and atomic swap-back could not restore it",
                                            path.display()
                                        ),
                                        staged_still_at_dest: still_ours,
                                        displaced_path: Some(saved),
                                        tx_marker_path: None,
                                        published_cleanly_before_finalization_failure: false,
                                        staged_bytes: None,
                                        leftover_staging_path: None,
                                    }));
                                }
                                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                                    return Err(anyhow::Error::new(FileIdentityMismatchError(
                                        format!(
                                            "{kind} {} disappeared concurrently before atomic replacement; refusing to recreate",
                                            path.display()
                                        ),
                                    )));
                                }
                                Err(e) if is_rename_flags_unsupported(&e) => {
                                    let (aside_dir, aside_name) = match tx_dir {
                                        Some(exact_dir) => (
                                            ScopedAsideDir::create_at_exact(
                                                exact_dir.to_path_buf(),
                                            )?,
                                            "orig",
                                        ),
                                        None => (
                                            ScopedAsideDir::create_in(parent, "cryo-swap")?,
                                            "target",
                                        ),
                                    };
                                    let aside_path = aside_dir.path().join(aside_name);
                                    match std::fs::rename(path, &aside_path) {
                                        Ok(()) => {}
                                        Err(re) if re.kind() == std::io::ErrorKind::NotFound => {
                                            return Err(anyhow::Error::new(
                                                FileIdentityMismatchError(format!(
                                                    "{kind} {} disappeared concurrently before replacement; refusing to recreate",
                                                    path.display()
                                                )),
                                            ));
                                        }
                                        Err(re) => {
                                            return Err(anyhow::Error::from(re).context(format!(
                                                "failed to isolate {kind} {} before replacement",
                                                path.display()
                                            )));
                                        }
                                    }
                                    let aside_pin_fd = match read_regular_file_bounded_with_fd(
                                        &aside_path,
                                        kind,
                                        max_bytes,
                                    ) {
                                        Ok(Some((ref disp_bytes, disp_id, fd)))
                                            if expected_id.is_some()
                                                && disp_id == expected_id
                                                && disp_bytes.as_slice() == expected_bytes =>
                                        {
                                            Some(fd)
                                        }
                                        _ => None,
                                    };
                                    let displaced_matches = aside_pin_fd.is_some();
                                    if !displaced_matches {
                                        #[cfg(test)]
                                        run_test_pre_restore_hook(path);
                                        return match restore_or_preserve_displaced(
                                            &aside_path,
                                            path,
                                        ) {
                                            RestoreDisplacedOutcome::RestoredToOrig(detail) => {
                                                Err(anyhow::Error::new(FileIdentityMismatchError(
                                                    format!(
                                                        "{kind} {} was replaced or modified concurrently before replacement ({detail}); refusing to overwrite",
                                                        path.display()
                                                    ),
                                                )))
                                            }
                                            RestoreDisplacedOutcome::PreservedAt(saved, _detail) => {
                                                Err(anyhow::Error::new(
                                                    PartialPublishMismatchError {
                                                        message: format!(
                                                            "{kind} {} was replaced concurrently and could not be restored in place",
                                                            path.display()
                                                        ),
                                                        staged_still_at_dest: None,
                                                        displaced_path: Some(saved),
                                                        tx_marker_path: None,
                                                        published_cleanly_before_finalization_failure: false,
                                                        staged_bytes: None,
                                                        leftover_staging_path: None,
                                                    },
                                                ))
                                            }
                                        };
                                    }
                                    if !matches_staged(&tmp_path) {
                                        tmp_guard.disarm();
                                        return match restore_or_preserve_displaced(&aside_path, path)
                                        {
                                            RestoreDisplacedOutcome::RestoredToOrig(detail) => {
                                                Err(anyhow::Error::new(FileIdentityMismatchError(
                                                    format!(
                                                        "staged {kind} source was modified or replaced before fallback publication of {} ({detail}); refusing to publish",
                                                        path.display()
                                                    ),
                                                )))
                                            }
                                            RestoreDisplacedOutcome::PreservedAt(saved, _detail) => {
                                                Err(anyhow::Error::new(
                                                    PartialPublishMismatchError {
                                                        message: format!(
                                                            "staged {kind} source was replaced before fallback publication of {} and displaced original could not be restored in place",
                                                            path.display()
                                                        ),
                                                        staged_still_at_dest: None,
                                                        displaced_path: Some(saved),
                                                        tx_marker_path: None,
                                                        published_cleanly_before_finalization_failure: false,
                                                        staged_bytes: None,
                                                        leftover_staging_path: None,
                                                    },
                                                ))
                                            }
                                        };
                                    }
                                    let pub_res = match atomic_rename_noreplace(&tmp_path, path) {
                                        Ok(()) => {
                                            tmp_guard.disarm();
                                            Ok(())
                                        }
                                        Err(pe) if is_rename_flags_unsupported(&pe) => {
                                            std::fs::hard_link(&tmp_path, path)
                                        }
                                        Err(pe) => Err(pe),
                                    };
                                    match pub_res {
                                        Ok(()) => {
                                            if !matches_staged(path) {
                                                if !matches_staged(&tmp_path) {
                                                    tmp_guard.disarm();
                                                }
                                                let saved =
                                                    persist_displaced_object(&aside_path, path);
                                                return Err(anyhow::Error::new(
                                                    PartialPublishMismatchError {
                                                        message: format!(
                                                            "staged {kind} source was replaced during fallback publication of {}; preserved displaced original",
                                                            path.display()
                                                        ),
                                                        staged_still_at_dest: None,
                                                        displaced_path: Some(saved),
                                                        tx_marker_path: None,
                                                        published_cleanly_before_finalization_failure: false,
                                                        staged_bytes: None,
                                                        leftover_staging_path: None,
                                                    },
                                                ));
                                            }
                                            let mut cleanup_issues: Vec<String> = Vec::new();
                                            let tmp_remove_failed = match tmp_guard.remove_now() {
                                                Ok(()) => false,
                                                Err(re) => {
                                                    cleanup_issues.push(format!(
                                                        "failed to remove staging file {}: {re}",
                                                        tmp_path.display()
                                                    ));
                                                    true
                                                }
                                            };
                                            #[cfg(test)]
                                            run_test_after_staging_verify_hook(&aside_path);
                                            let aside_file_res: std::result::Result<
                                                (),
                                                OwnedRemoveFailure,
                                            > = {
                                                #[cfg(test)]
                                                {
                                                    if TEST_FAIL_ASIDE_FILE_REMOVE
                                                        .with(|cell| cell.replace(false))
                                                    {
                                                        Err(OwnedRemoveFailure::Io(
                                                            std::io::Error::new(
                                                                std::io::ErrorKind::PermissionDenied,
                                                                "injected aside-file remove failure",
                                                            ),
                                                        ))
                                                    } else {
                                                        verify_and_remove_owned_file(
                                                            &aside_path,
                                                            kind,
                                                            max_bytes,
                                                            expected_id,
                                                            expected_bytes,
                                                        )
                                                    }
                                                }
                                                #[cfg(not(test))]
                                                {
                                                    verify_and_remove_owned_file(
                                                        &aside_path,
                                                        kind,
                                                        max_bytes,
                                                        expected_id,
                                                        expected_bytes,
                                                    )
                                                }
                                            };
                                            drop(aside_pin_fd);
                                            let orig_remove_failed = match aside_file_res {
                                                Ok(()) => false,
                                                Err(OwnedRemoveFailure::Changed) => {
                                                    cleanup_issues.push(format!(
                                                        "displaced {kind} backup {} changed identity or contents before cleanup; preserved untouched",
                                                        aside_path.display()
                                                    ));
                                                    true
                                                }
                                                Err(OwnedRemoveFailure::Io(re)) => {
                                                    cleanup_issues.push(format!(
                                                        "failed to remove displaced {kind} backup {}: {re}",
                                                        aside_path.display()
                                                    ));
                                                    true
                                                }
                                            };
                                            // Explicitly remove the transaction directory BEFORE
                                            // syncing the parent directory so a clean publication
                                            // does not leave a stale marker on disk (Round 33 P2-5).
                                            let aside_dir_path = aside_dir.path().to_path_buf();
                                            let dir_remove_failed = match aside_dir.remove_now() {
                                                Ok(()) => false,
                                                Err(de) => {
                                                    cleanup_issues.push(format!(
                                                        "failed to remove transaction directory {}: {de}",
                                                        aside_dir_path.display()
                                                    ));
                                                    true
                                                }
                                            };
                                            let sync_failed = match sync_parent_dir(parent) {
                                                Ok(()) => false,
                                                Err(se) => {
                                                    cleanup_issues.push(format!(
                                                        "failed to sync parent directory {}: {se}",
                                                        parent.display()
                                                    ));
                                                    true
                                                }
                                            };
                                            // Surface unresolved post-publication cleanup or parent
                                            // directory sync failure as an explicit error so callers
                                            // never report success without durability or with a
                                            // leftover staging/backup/transaction marker
                                            // (Round 34 P2-5, Round 35 P2-2/P3-5/P3-7).
                                            if tmp_remove_failed
                                                || orig_remove_failed
                                                || (tx_dir.is_some() && dir_remove_failed)
                                                || sync_failed
                                            {
                                                let displaced_path = orig_remove_failed
                                                    .then_some(aside_path.clone());
                                                let tx_marker_path = (!orig_remove_failed
                                                    && tx_dir.is_some()
                                                    && dir_remove_failed)
                                                    .then_some(aside_dir_path);
                                                return Err(anyhow::Error::new(
                                                    PartialPublishMismatchError {
                                                        message: format!(
                                                            "published replacement {kind} {}, but post-publication finalization failed ({})",
                                                            path.display(),
                                                            cleanup_issues.join("; ")
                                                        ),
                                                        staged_still_at_dest: staged_id,
                                                        displaced_path,
                                                        tx_marker_path,
                                                        published_cleanly_before_finalization_failure: true,
                                                        staged_bytes: Some(bytes.to_vec()),
                                                        leftover_staging_path: tmp_remove_failed
                                                            .then_some(tmp_path),
                                                    },
                                                ));
                                            }
                                            if dir_remove_failed {
                                                eprintln!("warning: {}", cleanup_issues.join("; "));
                                            }
                                            return Ok((staged_id, staged_meta));
                                        }
                                        Err(pe)
                                            if pe.kind() == std::io::ErrorKind::AlreadyExists =>
                                        {
                                            let saved = persist_displaced_object(&aside_path, path);
                                            return Err(anyhow::Error::new(
                                                PartialPublishMismatchError {
                                                    message: format!(
                                                        "{kind} {} was recreated concurrently during replacement; refusing to overwrite",
                                                        path.display()
                                                    ),
                                                    staged_still_at_dest: None,
                                                    displaced_path: Some(saved),
                                                    tx_marker_path: None,
                                                    published_cleanly_before_finalization_failure: false,
                                                    staged_bytes: None,
                                                    leftover_staging_path: None,
                                                },
                                            ));
                                        }
                                        Err(pe) => {
                                            return match restore_or_preserve_displaced(
                                                &aside_path,
                                                path,
                                            ) {
                                                RestoreDisplacedOutcome::RestoredToOrig(d) => {
                                                    Err(anyhow::Error::from(pe).context(format!(
                                                        "failed to publish replacement {kind} {} ({d})",
                                                        path.display()
                                                    )))
                                                }
                                                RestoreDisplacedOutcome::PreservedAt(saved, _d) => {
                                                    Err(anyhow::Error::new(
                                                        PartialPublishMismatchError {
                                                            message: format!(
                                                                "failed to publish replacement {kind} {} ({pe})",
                                                                path.display()
                                                            ),
                                                            staged_still_at_dest: None,
                                                            displaced_path: Some(saved),
                                                            tx_marker_path: None,
                                                            published_cleanly_before_finalization_failure: false,
                                                            staged_bytes: None,
                                                            leftover_staging_path: None,
                                                        },
                                                    ))
                                                }
                                            };
                                        }
                                    }
                                }
                                Err(e) => {
                                    return Err(anyhow::Error::from(e).context(format!(
                                        "failed to atomically replace {kind} {}",
                                        path.display()
                                    )));
                                }
                            }
                        }
                        #[cfg(not(unix))]
                        {
                            let _ = (expected_id, expected_bytes, isolate_before_publish, tx_dir);
                            std::fs::rename(&tmp_path, path).with_context(|| {
                                format!("failed to replace {kind} {}", path.display())
                            })?;
                            tmp_guard.disarm();
                            if let Err(se) = sync_parent_dir(parent) {
                                return Err(anyhow::Error::new(PartialPublishMismatchError {
                                    message: format!(
                                        "published replacement {kind} {}, but failed to sync parent directory {}: {se}",
                                        path.display(),
                                        parent.display()
                                    ),
                                    staged_still_at_dest: staged_id,
                                    displaced_path: None,
                                    tx_marker_path: None,
                                    published_cleanly_before_finalization_failure: true,
                                    staged_bytes: Some(bytes.to_vec()),
                                    leftover_staging_path: None,
                                }));
                            }
                            return Ok((staged_id, staged_meta));
                        }
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(anyhow::Error::from(e).context(format!(
                    "failed to create staging file next to {}",
                    path.display()
                )));
            }
        }
    }
    bail!(
        "failed to allocate a unique staging file next to {}",
        path.display()
    )
}

/// Remove a regular file only after verifying from a single non-following FD
/// AND again after isolating it inside a private `0700` directory that its
/// `(dev, ino)` identity and exact bytes still match expectations. Restores or
/// preserves any concurrent replacement instead of deleting it (Round 27 P2-6,
/// Round 28 P2-7).
pub(crate) fn remove_regular_file_checked(
    path: &Path,
    kind: &str,
    max_bytes: u64,
    expected_id: Option<(u64, u64)>,
    expected_bytes: &[u8],
) -> Result<bool> {
    remove_regular_file_checked_with_mode(path, kind, max_bytes, expected_id, expected_bytes, None)
}

/// Like [`remove_regular_file_checked`], additionally verifying that the
/// file's Unix permission bits (`mode & 0o777`) still match `expected_mode`
/// (when `Some`) before isolation and removal so concurrent permission edits
/// are preserved rather than deleted during rollback (Round 63 P3-3).
pub(crate) fn remove_regular_file_checked_with_mode(
    path: &Path,
    kind: &str,
    max_bytes: u64,
    expected_id: Option<(u64, u64)>,
    expected_bytes: &[u8],
    expected_mode: Option<u32>,
) -> Result<bool> {
    let Some((disk_bytes, cur_id, cur_mode)) =
        read_regular_file_bounded_with_id_and_mode(path, kind, max_bytes)?
    else {
        return Ok(false);
    };
    #[cfg(unix)]
    if expected_id.is_none() || cur_id != expected_id {
        return Err(anyhow::Error::new(FileIdentityMismatchError(format!(
            "{kind} {} was replaced by a different file (inode changed); refusing to delete it.",
            path.display()
        ))));
    }
    #[cfg(unix)]
    if let Some(exp_mode) = expected_mode {
        if cur_mode != Some(exp_mode & 0o777) {
            return Err(anyhow::Error::new(FileIdentityMismatchError(format!(
                "{kind} {} permissions changed concurrently on disk; refusing to delete it.",
                path.display()
            ))));
        }
    }
    #[cfg(not(unix))]
    let _ = (expected_id, cur_id, cur_mode, expected_mode);
    if disk_bytes != expected_bytes {
        return Err(anyhow::Error::new(FileIdentityMismatchError(format!(
            "{kind} {} was modified in place on disk; refusing to delete it.",
            path.display()
        ))));
    }

    #[cfg(unix)]
    {
        #[cfg(test)]
        run_test_pre_mutate_hook(path);

        let parent = normalize_parent_dir(
            path.parent()
                .with_context(|| format!("missing parent directory for {}", path.display()))?,
        );
        let aside_dir = ScopedAsideDir::create_in(parent, "cryo-rm")?;
        let aside_path = aside_dir.path().join("target");
        match std::fs::rename(path, &aside_path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => {
                return Err(anyhow::Error::from(e).context(format!(
                    "Failed to isolate {kind} {} before removal",
                    path.display()
                )));
            }
        }
        match verify_and_remove_owned_file_with_mode(
            &aside_path,
            kind,
            max_bytes,
            expected_id,
            expected_bytes,
            expected_mode,
        ) {
            Ok(()) => {
                // Finalize the move-aside directory BEFORE synchronizing the parent
                // directory, and surface post-removal finalization failures rather
                // than silently reporting durable deletion (Round 36 P2-2).
                let aside_dir_path = aside_dir.path().to_path_buf();
                let mut finalize_issues: Vec<String> = Vec::new();
                if let Err(de) = aside_dir.remove_now() {
                    finalize_issues.push(format!(
                        "failed to remove move-aside directory {}: {de}",
                        aside_dir_path.display()
                    ));
                }
                if let Err(se) = sync_parent_dir(parent) {
                    finalize_issues.push(format!(
                        "failed to sync parent directory {}: {se}",
                        parent.display()
                    ));
                }
                if !finalize_issues.is_empty() {
                    return Err(anyhow::Error::new(PostRemovalFinalizationError(format!(
                        "Removed {kind} {}, but post-removal finalization failed ({})",
                        path.display(),
                        finalize_issues.join("; ")
                    ))));
                }
                Ok(true)
            }
            Err(OwnedRemoveFailure::Changed) => {
                let detail = match restore_or_preserve_displaced(&aside_path, path) {
                    RestoreDisplacedOutcome::RestoredToOrig(d)
                    | RestoreDisplacedOutcome::PreservedAt(_, d) => d,
                };
                Err(anyhow::Error::new(FileIdentityMismatchError(format!(
                    "{kind} {} was replaced or modified concurrently before removal ({detail}); refusing to delete it.",
                    path.display()
                ))))
            }
            Err(OwnedRemoveFailure::Io(e)) => {
                let detail = match restore_or_preserve_displaced(&aside_path, path) {
                    RestoreDisplacedOutcome::RestoredToOrig(d)
                    | RestoreDisplacedOutcome::PreservedAt(_, d) => d,
                };
                Err(anyhow::Error::from(e).context(format!(
                    "Failed to remove isolated {kind} {} ({detail})",
                    path.display()
                )))
            }
        }
    }
    #[cfg(not(unix))]
    {
        match std::fs::remove_file(path) {
            Ok(()) => {
                if let Some(parent) = path.parent() {
                    if let Err(se) = sync_parent_dir(parent) {
                        return Err(anyhow::Error::new(PostRemovalFinalizationError(format!(
                            "Removed {kind} {}, but failed to sync parent directory {}: {se}",
                            path.display(),
                            normalize_parent_dir(parent).display()
                        ))));
                    }
                }
                Ok(true)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(anyhow::Error::from(e)
                .context(format!("Failed to remove {kind} {}", path.display()))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn atomic_replace_preserves_old_readers_and_cleans_failed_writes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config");
        std::fs::write(&path, "old").unwrap();
        let old = std::fs::File::open(&path).unwrap();
        write_atomic(&path, "secret").unwrap();
        assert_eq!(std::io::read_to_string(old).unwrap(), "old");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "secret");
        #[cfg(unix)]
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let occupied = dir.path().join("directory");
        std::fs::create_dir(&occupied).unwrap();
        assert!(write_atomic(&occupied, "replacement").is_err());
        assert!(occupied.is_dir());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn file_lock_excludes_concurrent_holders_and_releases_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let lock_path = dir.path().join(".state.lock");
        let guard = FileLock::try_lock_exclusive(&lock_path)
            .unwrap()
            .expect("first lock should succeed");
        assert!(
            FileLock::try_lock_exclusive(&lock_path).unwrap().is_none(),
            "second non-blocking lock must fail while held"
        );
        drop(guard);
        assert!(
            FileLock::try_lock_exclusive(&lock_path).unwrap().is_some(),
            "lock must be re-acquirable after drop"
        );
    }

    #[cfg(unix)]
    #[test]
    fn checked_write_remove_swap_back_fallback_and_staging_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("cfg.toml");

        // 1. MustBeAbsent creation returns FD-verified identity; concurrent creation rejected.
        let orig_bytes = b"port = 8765\n";
        let orig_id = write_file_checked_no_follow(
            &target,
            "test config",
            orig_bytes,
            MAX_CONFIG_FILE_BYTES,
            Some(0o600),
            ExpectedFileState::MustBeAbsent,
        )
        .unwrap();
        assert!(orig_id.is_some());
        let dup_err = write_file_checked_no_follow(
            &target,
            "test config",
            b"port = 9999\n",
            MAX_CONFIG_FILE_BYTES,
            Some(0o600),
            ExpectedFileState::MustBeAbsent,
        )
        .unwrap_err();
        assert!(is_file_identity_mismatch(&dup_err));

        // 2. Exchange fallback path (`set_test_force_exchange_fallback(true)`) preserves
        //    concurrent replacement and cleans staging file.
        set_test_force_exchange_fallback(true);
        let concurrent_bytes = b"port = 7777\n# external\n";
        set_test_pre_mutate_hook(Some(Box::new(move |p: &Path| {
            let sibling = p.with_extension("ext");
            std::fs::write(&sibling, concurrent_bytes).unwrap();
            std::fs::rename(&sibling, p).unwrap();
        })));
        let fb_err = write_file_checked_no_follow(
            &target,
            "test config",
            b"port = 8888\n",
            MAX_CONFIG_FILE_BYTES,
            Some(0o600),
            ExpectedFileState::MustMatch {
                id: orig_id,
                bytes: orig_bytes,
            },
        )
        .unwrap_err();
        set_test_force_exchange_fallback(false);
        set_test_pre_mutate_hook(None);
        assert!(is_file_identity_mismatch(&fb_err));
        assert_eq!(std::fs::read(&target).unwrap(), concurrent_bytes);

        // 3. Failed atomic swap-back (`set_test_fail_swap_back(true)`) returns
        //    `PartialPublishMismatchError` (NOT `FileIdentityMismatchError`),
        //    retains `displaced_path`, and reports `staged_still_at_dest` when
        //    the hosting filesystem supports atomic two-path exchange (Round 29 P3-2).
        //    On filesystems without atomic exchange, the move-aside fallback
        //    cleanly restores the concurrent edit with `FileIdentityMismatchError`.
        set_test_fail_swap_back(false);
        {
            let (_, cur_id) =
                read_regular_file_bounded(&target, "test config", MAX_CONFIG_FILE_BYTES)
                    .unwrap()
                    .unwrap();
            let edited_bytes = b"port = 6666\n# raced in-place\n";
            let supports_exchange = probe_atomic_exchange_supported(dir.path());
            set_test_fail_swap_back(true);
            set_test_pre_mutate_hook(Some(Box::new(move |p: &Path| {
                let mut f = OpenOptions::new()
                    .write(true)
                    .truncate(true)
                    .open(p)
                    .unwrap();
                f.write_all(edited_bytes).unwrap();
            })));
            let staged_attempt = b"port = 9000\n";
            let pm_err = write_file_checked_no_follow(
                &target,
                "test config",
                staged_attempt,
                MAX_CONFIG_FILE_BYTES,
                Some(0o600),
                ExpectedFileState::MustMatch {
                    id: cur_id,
                    bytes: concurrent_bytes,
                },
            )
            .unwrap_err();
            set_test_fail_swap_back(false);
            set_test_pre_mutate_hook(None);
            if supports_exchange {
                assert!(!is_file_identity_mismatch(&pm_err));
                let pm = partial_publish_mismatch(&pm_err)
                    .expect("failed swap-back must return PartialPublishMismatchError");
                assert!(pm.staged_still_at_dest.is_some());
                let displaced = pm
                    .displaced_path
                    .as_ref()
                    .expect("must record displaced_path");
                assert_eq!(std::fs::read(displaced).unwrap(), edited_bytes);
                assert_eq!(std::fs::read(&target).unwrap(), staged_attempt);
                let _ = std::fs::remove_file(displaced);
            } else {
                assert!(
                    is_file_identity_mismatch(&pm_err),
                    "without atomic exchange support, move-aside fallback must cleanly return FileIdentityMismatchError: {pm_err:#}"
                );
                assert_eq!(std::fs::read(&target).unwrap(), edited_bytes);
            }
        }

        // 4. Checked removal removes only when `(dev, ino)` AND exact bytes match.
        let (final_bytes, final_id) =
            read_regular_file_bounded(&target, "test config", MAX_CONFIG_FILE_BYTES)
                .unwrap()
                .unwrap();
        assert!(remove_regular_file_checked(
            &target,
            "test config",
            MAX_CONFIG_FILE_BYTES,
            final_id,
            &final_bytes,
        )
        .unwrap());
        assert!(!target.exists());
    }
}
