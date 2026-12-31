//! Lightweight external `watch_dirs` adapter for Cryochamber v2.
//!
//! Internal chamber state (inbox messages, TODOs, call requests, feedback)
//! never uses filesystem watchers in v2 — SQLite commits wake chambers directly
//! via `tokio::sync::Notify`. This small adapter is retained *only* for explicit
//! user-configured external `watch_dirs` (e.g. a shared output dropbox).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::Notify;

/// Maximum distinct external wake paths buffered in memory per chamber so
/// file bursts cannot grow memory unboundedly or exceed OS `ARG_MAX`.
pub const MAX_BUFFERED_WAKE_SOURCES: usize = 64;

/// Bounded, deduplicated queue of pending external wake-source paths.
#[derive(Debug, Default)]
pub struct PendingExternalSources {
    paths: BTreeSet<PathBuf>,
    overflow: usize,
}

/// Snapshot drained from [`PendingExternalSources`] when starting a wake.
#[derive(Debug, Default, Clone)]
pub struct ExternalWakeBatch {
    pub paths: Vec<PathBuf>,
    pub overflow: usize,
}

impl ExternalWakeBatch {
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty() && self.overflow == 0
    }
}

impl PendingExternalSources {
    pub fn push(&mut self, path: PathBuf) {
        if self.paths.contains(&path) {
            return;
        }
        if self.paths.len() < MAX_BUFFERED_WAKE_SOURCES {
            self.paths.insert(path);
        } else {
            self.overflow = self.overflow.saturating_add(1);
        }
    }

    pub fn push_rescan(&mut self, roots: &[PathBuf]) {
        for root in roots {
            self.push(root.clone());
        }
        if roots.is_empty() {
            self.overflow = self.overflow.saturating_add(1);
        }
    }

    /// Re-insert an undelivered batch (e.g. if spawn failed before starting).
    pub fn requeue(&mut self, batch: ExternalWakeBatch) {
        for path in batch.paths {
            self.push(path);
        }
        self.overflow = self.overflow.saturating_add(batch.overflow);
    }

    pub fn has_pending(&self) -> bool {
        !self.paths.is_empty() || self.overflow > 0
    }

    pub fn drain(&mut self) -> ExternalWakeBatch {
        let paths = std::mem::take(&mut self.paths).into_iter().collect();
        let overflow = std::mem::take(&mut self.overflow);
        ExternalWakeBatch { paths, overflow }
    }
}

/// Active `notify` watcher for one chamber's external `watch_dirs`.
pub struct ExternalWatchHandle {
    _watcher: RecommendedWatcher,
    /// True if some configured `watch_dirs` were missing or failed to attach
    /// so the supervisor should retry attaching them on subsequent rechecks.
    pub degraded: bool,
}

impl ExternalWatchHandle {
    /// Start watching explicit external directories in `watch_dirs`.
    ///
    /// Returns `(handle, degraded)` where `degraded` is `true` if one or more
    /// configured directories could not yet be watched (e.g. not created yet).
    pub fn start(
        chamber_dir: &Path,
        watch_dirs: &[PathBuf],
        pending_sources: Arc<Mutex<PendingExternalSources>>,
        wake_notify: Arc<Notify>,
    ) -> (Option<Self>, bool) {
        let (external_dirs, had_missing) = resolve_external_watch_dirs(chamber_dir, watch_dirs);
        if external_dirs.is_empty() {
            return (None, had_missing);
        }

        let roots_for_rescan = external_dirs.clone();
        let mut watcher =
            match notify::recommended_watcher(move |res: notify::Result<notify::Event>| match res {
                Ok(event) => {
                    if event.need_rescan() {
                        {
                            let mut queue = pending_sources
                                .lock()
                                .unwrap_or_else(|poison| poison.into_inner());
                            queue.push_rescan(&roots_for_rescan);
                        }
                        wake_notify.notify_one();
                        return;
                    }
                    let is_new_file = event.kind.is_create()
                        || matches!(
                            event.kind,
                            notify::EventKind::Modify(notify::event::ModifyKind::Name(
                                notify::event::RenameMode::To
                                    | notify::event::RenameMode::Both
                                    | notify::event::RenameMode::Any,
                            ))
                        );
                    if !is_new_file {
                        return;
                    }

                    let meaningful: Vec<PathBuf> = event
                        .paths
                        .into_iter()
                        .filter(|p| !is_transient_dotfile(p))
                        .collect();
                    if meaningful.is_empty() {
                        return;
                    }

                    {
                        let mut queue = pending_sources
                            .lock()
                            .unwrap_or_else(|poison| poison.into_inner());
                        for path in meaningful {
                            queue.push(path);
                        }
                    }
                    wake_notify.notify_one();
                }
                Err(err) => {
                    eprintln!(
                        "Supervisor: external watch_dirs event error (requesting rescan): {err}"
                    );
                    {
                        let mut queue = pending_sources
                            .lock()
                            .unwrap_or_else(|poison| poison.into_inner());
                        queue.push_rescan(&roots_for_rescan);
                    }
                    wake_notify.notify_one();
                }
            }) {
                Ok(w) => w,
                Err(err) => {
                    eprintln!(
                        "Supervisor: failed to initialize external watch_dirs watcher: {err}"
                    );
                    return (None, true);
                }
            };

        let mut watched_any = false;
        let mut degraded = had_missing;
        for dir in &external_dirs {
            match watcher.watch(dir, RecursiveMode::NonRecursive) {
                Ok(()) => watched_any = true,
                Err(err) => {
                    degraded = true;
                    eprintln!("Supervisor: skipping watch_dir {} ({err})", dir.display());
                }
            }
        }

        if watched_any {
            (
                Some(Self {
                    _watcher: watcher,
                    degraded,
                }),
                degraded,
            )
        } else {
            (None, true)
        }
    }
}

fn resolve_external_watch_dirs(chamber_dir: &Path, watch_dirs: &[PathBuf]) -> (Vec<PathBuf>, bool) {
    let internal_inbox = chamber_dir.join("messages").join("inbox");
    let canonical_inbox = internal_inbox
        .canonicalize()
        .unwrap_or_else(|_| internal_inbox.clone());
    let mut resolved = BTreeSet::new();
    let mut had_missing = false;
    for raw in watch_dirs {
        let candidate = if raw.is_absolute() {
            raw.clone()
        } else {
            chamber_dir.join(raw)
        };
        if candidate == internal_inbox {
            continue;
        }
        if !candidate.is_dir() {
            had_missing = true;
            continue;
        }
        let canonical = candidate.canonicalize().unwrap_or(candidate);
        if canonical == canonical_inbox {
            continue;
        }
        resolved.insert(canonical);
    }
    (resolved.into_iter().collect(), had_missing)
}

fn is_transient_dotfile(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with('.'))
}

/// Format external wake-source paths relative to `chamber_dir` when inside it.
pub(crate) fn format_wake_sources(chamber_dir: &Path, sources: &[PathBuf]) -> Vec<String> {
    let root = chamber_dir
        .canonicalize()
        .unwrap_or_else(|_| chamber_dir.to_path_buf());
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for src in sources {
        if is_transient_dotfile(src) {
            continue;
        }
        let path = src.canonicalize().unwrap_or_else(|_| src.to_path_buf());
        let display = path
            .strip_prefix(&root)
            .unwrap_or(&path)
            .display()
            .to_string();
        if seen.insert(display.clone()) {
            out.push(display);
        }
    }
    out
}
