//! Atomic replacement and cross-process advisory file locking for small
//! configuration, registry, token, and runtime files.

use std::fs::{File, OpenOptions};
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
#[cfg(unix)]
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

/// Exclusive cross-process advisory lock backed by `flock(2)` on Unix.
/// Released automatically when dropped.
pub struct FileLock {
    file: File,
}

impl FileLock {
    /// Block until an exclusive lock on `lock_path` is acquired.
    pub fn lock_exclusive(lock_path: &Path) -> std::io::Result<Self> {
        let file = open_lock_file(lock_path)?;
        #[cfg(unix)]
        flock_retry(&file, libc::LOCK_EX)?;
        Ok(Self { file })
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
}

impl Drop for FileLock {
    fn drop(&mut self) {
        #[cfg(unix)]
        unsafe {
            let _ = libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

fn open_lock_file(lock_path: &Path) -> std::io::Result<File> {
    if let Some(parent) = lock_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true);
    #[cfg(unix)]
    opts.mode(0o600);
    opts.open(lock_path)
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
    let result = (|| {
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
}
