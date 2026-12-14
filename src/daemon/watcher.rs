//! Filesystem watching and idle event coalescing for the chamber daemon.

use anyhow::{Context, Result};
use chrono::NaiveDateTime;
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

/// Events the daemon responds to.
#[derive(Debug, PartialEq)]
pub enum DaemonEvent {
    /// New file appeared in a watched inbox/source directory.
    InboxChanged { paths: Vec<PathBuf> },
    /// SIGTERM or SIGINT received.
    Shutdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WaitError {
    Timeout,
    Disconnected,
}

pub(super) trait EventSource {
    fn recv_timeout(&self, timeout: Duration) -> Result<DaemonEvent, WaitError>;
    fn drain_inbox_changed(&self, paths: &mut Vec<PathBuf>);
}

impl EventSource for mpsc::Receiver<DaemonEvent> {
    fn recv_timeout(&self, timeout: Duration) -> Result<DaemonEvent, WaitError> {
        self.recv_timeout(timeout).map_err(Into::into)
    }

    fn drain_inbox_changed(&self, paths: &mut Vec<PathBuf>) {
        while let Ok(DaemonEvent::InboxChanged { paths: more_paths }) = self.try_recv() {
            paths.extend(more_paths);
        }
    }
}

impl From<mpsc::RecvTimeoutError> for WaitError {
    fn from(value: mpsc::RecvTimeoutError) -> Self {
        match value {
            mpsc::RecvTimeoutError::Timeout => Self::Timeout,
            mpsc::RecvTimeoutError::Disconnected => Self::Disconnected,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum IdleWaitOutcome {
    WakeFromInbox { paths: Vec<PathBuf> },
    WakeFromSchedule,
    Shutdown,
    Disconnected,
    StayIdle,
}

/// Wait for an inbox/shutdown event or for the scheduled wake deadline to arrive.
///
/// The caller typically caps `timeout` far below the real wake deadline so the
/// daemon stays responsive to shutdown and idle-loop housekeeping. Because of
/// that cap, a bare timeout is NOT sufficient evidence the wake fired — this
/// function re-queries `now_fn` on timeout and only reports
/// `WakeFromSchedule` when the deadline has actually been reached. Otherwise
/// it reports `StayIdle` so the caller loops back to sleep.
pub(super) fn wait_for_idle_event(
    source: &impl EventSource,
    timeout: Duration,
    scheduled_wake: Option<NaiveDateTime>,
    now_fn: impl FnOnce() -> NaiveDateTime,
) -> IdleWaitOutcome {
    match source.recv_timeout(timeout) {
        Ok(DaemonEvent::InboxChanged { mut paths }) => {
            source.drain_inbox_changed(&mut paths);
            IdleWaitOutcome::WakeFromInbox {
                paths: dedupe_paths(paths),
            }
        }
        Ok(DaemonEvent::Shutdown) => IdleWaitOutcome::Shutdown,
        Err(WaitError::Timeout) => match scheduled_wake {
            Some(deadline) if now_fn() >= deadline => IdleWaitOutcome::WakeFromSchedule,
            _ => IdleWaitOutcome::StayIdle,
        },
        Err(WaitError::Disconnected) => IdleWaitOutcome::Disconnected,
    }
}

pub(super) fn dedupe_paths(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut deduped = Vec::new();
    for path in paths {
        if !deduped.iter().any(|existing| existing == &path) {
            deduped.push(path);
        }
    }
    deduped
}

/// True if a `WakeFromInbox` event should be dropped instead of spawning a
/// new session.
///
/// The notify watcher forwards file-arrival events under `messages/inbox`
/// (creates and renames into the directory; atomic tmp+rename writers only
/// produce the latter), including any rename shuffling caused by
/// `MessageStore` archiving a batch the agent claimed mid-session (e.g. after
/// mail rejected its parked hibernate). Those events sit
/// queued on the channel while the session is active and would otherwise
/// look like a fresh wake once the idle loop resumes, even though the inbox
/// is empty. Ignore the wake iff all three hold:
///   (a) `paths` is non-empty — an empty path list carries no evidence about
///       which files arrived, so it must always wake regardless of inbox
///       state (fail open).
///   (b) every path lies inside `inbox_dir` — a mixed batch (e.g. some other
///       watched dir) must still wake.
///   (c) the caller has already determined the inbox is empty. A listing
///       error must be treated as non-empty (fail open — wake rather than
///       risk stranding a message unread).
pub(super) fn should_ignore_inbox_wake(
    paths: &[PathBuf],
    inbox_dir: &Path,
    inbox_empty: bool,
) -> bool {
    if paths.is_empty() || !inbox_empty {
        return false;
    }
    paths.iter().all(|path| path_is_within(inbox_dir, path))
}

/// Canonicalize-or-fallback containment check. A stale watcher path usually
/// no longer exists (it was archived away), so canonicalizing it directly
/// fails; canonicalizing only the raw path while the root resolves symlinks
/// (e.g. macOS `/var` → `/private/var` temp dirs) would make the two sides
/// disagree. Resolve the path's parent directory instead — for inbox events
/// that is the inbox dir itself, which still exists — and re-attach the file
/// name. Any residual mismatch returns false, which fails open into a wake.
pub(super) fn path_is_within(root: &Path, path: &Path) -> bool {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    if let Ok(path) = path.canonicalize() {
        return path.starts_with(&root);
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => {
            let parent = parent
                .canonicalize()
                .unwrap_or_else(|_| parent.to_path_buf());
            parent.join(name).starts_with(&root)
        }
        _ => path.starts_with(&root),
    }
}

/// Watches one or more directories for new files and sends events to a
/// channel. Historically this only watched `messages/inbox/`, but it now
/// accepts an arbitrary list of paths configured via `watch_dirs`.
pub struct InboxWatcher {
    _watcher: RecommendedWatcher,
}

impl InboxWatcher {
    /// Start watching the given directories. Sends `DaemonEvent::InboxChanged`
    /// with changed paths to `tx` when a new file is created in any of them.
    pub fn start(paths: &[PathBuf], tx: mpsc::Sender<DaemonEvent>) -> Result<Self> {
        if paths.is_empty() {
            anyhow::bail!("InboxWatcher requires at least one path");
        }

        let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            if let Ok(event) = res {
                // Atomic writers (tmp-file + rename) never produce a Create
                // event: the file appears via a rename-into-dir instead. Treat
                // those as new files too.
                let is_new_file = event.kind.is_create()
                    || matches!(
                        event.kind,
                        notify::EventKind::Modify(notify::event::ModifyKind::Name(
                            notify::event::RenameMode::To
                                | notify::event::RenameMode::Both
                                | notify::event::RenameMode::Any,
                        ))
                    );
                if is_new_file {
                    let _ = tx.send(DaemonEvent::InboxChanged { paths: event.paths });
                }
            }
        })
        .context("Failed to create file watcher")?;

        for path in paths {
            watcher
                .watch(path, RecursiveMode::NonRecursive)
                .with_context(|| format!("Failed to watch {}", path.display()))?;
        }

        Ok(Self { _watcher: watcher })
    }
}
