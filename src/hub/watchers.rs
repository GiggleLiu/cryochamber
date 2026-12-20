//! Lazy per-chamber file watchers. A `WatcherRegistry` keeps one watcher
//! thread per chamber path; `ensure_watching` is idempotent so the discovery
//! pass can just call it for every known chamber on every refresh.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};

use notify::{
    event::{ModifyKind, RenameMode},
    recommended_watcher, Event as NotifyEvent, EventKind, RecursiveMode, Watcher,
};

use crate::hub::state::SseEvent;

/// Cooperative stop signal shared between a `WatcherRegistry` entry and its
/// background polling thread so teardown wakes immediately instead of waiting
/// out a full sleep interval (Round 77 P2-4).
struct StopSignal {
    stopped: Mutex<bool>,
    cvar: Condvar,
}

impl StopSignal {
    fn new() -> Self {
        Self {
            stopped: Mutex::new(false),
            cvar: Condvar::new(),
        }
    }

    fn is_stopped(&self) -> bool {
        *self.stopped.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn signal(&self) {
        let mut stopped = self.stopped.lock().unwrap_or_else(|e| e.into_inner());
        *stopped = true;
        self.cvar.notify_all();
    }

    /// Sleep for up to `duration`, returning `true` immediately if signaled.
    fn wait_stop(&self, duration: std::time::Duration) -> bool {
        let guard = self.stopped.lock().unwrap_or_else(|e| e.into_inner());
        if *guard {
            return true;
        }
        let (guard, _) = self
            .cvar
            .wait_timeout_while(guard, duration, |stopped| !*stopped)
            .unwrap_or_else(|e| e.into_inner());
        *guard
    }
}

/// Identity snapshot of the chamber directory, generation, and mailbox
/// directories that a live watcher is attached to. Any divergence (e.g.
/// external `cryo clean` or `cryo reset`) marks the watcher stale so
/// reconciliation quiesces and replaces it cleanly (Round 80 P2-7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WatcherTargetIdentity {
    pub dir_id: Option<(u64, u64)>,
    pub generation: String,
    pub inbox_id: Option<(u64, u64)>,
    pub outbox_id: Option<(u64, u64)>,
}

pub(crate) type MailboxDirIds = (Option<(u64, u64)>, Option<(u64, u64)>);

/// Inspect the live mailbox `(inbox, outbox)` directory identities anchored to
/// `dir_pin` without creating directories (Round 80 P2-7).
pub(crate) fn mailbox_dir_ids_in_pin(dir_pin: &crate::lifecycle::ChamberDirPin) -> MailboxDirIds {
    let Ok(Some(messages_pin)) = dir_pin.open_existing_child_dir_pin("messages") else {
        return (None, None);
    };
    let inbox_id = messages_pin
        .open_existing_child_dir_pin("inbox")
        .ok()
        .flatten()
        .and_then(|p| p.dir_id());
    let outbox_id = messages_pin
        .open_existing_child_dir_pin("outbox")
        .ok()
        .flatten()
        .and_then(|p| p.dir_id());
    (inbox_id, outbox_id)
}

/// Stored handle per chamber: the watcher (kept alive by the thread), the
/// cooperative stop signal, the attached chamber/mailbox identity, and the
/// poll thread handle so destructive or external lifecycle paths can quiesce
/// outstanding watcher work before replacing or deleting files (Round 77 P2-4,
/// Round 80 P2-7).
struct Handle {
    _watcher: notify::RecommendedWatcher,
    stop: Arc<StopSignal>,
    identity: WatcherTargetIdentity,
    poll_thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.stop.signal();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MessageDirection {
    Inbox,
    Outbox,
}

impl MessageDirection {
    fn as_str(self) -> &'static str {
        match self {
            Self::Inbox => "inbox",
            Self::Outbox => "outbox",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct MessageEventPath {
    path: PathBuf,
    direction: MessageDirection,
}

fn is_message_event_kind(kind: &EventKind) -> bool {
    matches!(kind, EventKind::Create(_))
        || matches!(
            kind,
            EventKind::Modify(ModifyKind::Name(RenameMode::Any))
                | EventKind::Modify(ModifyKind::Name(RenameMode::To))
        )
}

fn message_direction_for_path(
    path: &Path,
    inbox_dir: &Path,
    outbox_dir: &Path,
) -> Option<MessageDirection> {
    match (path.starts_with(inbox_dir), path.starts_with(outbox_dir)) {
        (true, _) => Some(MessageDirection::Inbox),
        (false, true) => Some(MessageDirection::Outbox),
        (false, false) => None,
    }
}

fn classify_message_path(
    path: &Path,
    inbox_dir: &Path,
    outbox_dir: &Path,
) -> Option<MessageEventPath> {
    if path.extension().is_none_or(|extension| extension != "md") {
        return None;
    }

    let direction = message_direction_for_path(path, inbox_dir, outbox_dir)?;

    Some(MessageEventPath {
        path: path.to_path_buf(),
        direction,
    })
}

fn classify_message_event_paths(
    event: &NotifyEvent,
    inbox_dir: &Path,
    outbox_dir: &Path,
) -> Vec<MessageEventPath> {
    if !is_message_event_kind(&event.kind) {
        return Vec::new();
    }

    event
        .paths
        .iter()
        .filter_map(|path| classify_message_path(path, inbox_dir, outbox_dir))
        .collect()
}

struct SuppressionState {
    count: usize,
    /// Shared readiness watch flipped to `true` once the removed watcher's
    /// poll thread has actually joined so overlapping suppressors all wait for
    /// poll-thread quiescence before proceeding (Round 79 P2-4).
    quiesce_rx: tokio::sync::watch::Receiver<bool>,
}

#[derive(Default)]
struct WatcherState {
    handles: HashMap<PathBuf, Handle>,
    /// Per-path suppression states held across destructive lifecycle operations
    /// (reset / delete + index refresh) so concurrent `app.refresh()` passes
    /// cannot recreate directories or reinstall watchers for a deleted chamber
    /// (Round 78 P2-3, Round 79 P2-4).
    suppressed: HashMap<PathBuf, SuppressionState>,
}

/// RAII guard suppressing watcher registration for `path` until dropped.
pub struct WatcherSuppressionGuard {
    state: Arc<Mutex<WatcherState>>,
    path: PathBuf,
}

impl Drop for WatcherSuppressionGuard {
    fn drop(&mut self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = st.suppressed.get_mut(&self.path) {
            entry.count = entry.count.saturating_sub(1);
            if entry.count == 0 {
                st.suppressed.remove(&self.path);
            }
        }
    }
}

#[derive(Default, Clone)]
pub struct WatcherRegistry {
    state: Arc<Mutex<WatcherState>>,
}

impl WatcherRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    pub(crate) fn active_count(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .handles
            .len()
    }

    /// Start a watcher for `dir` if we don't already have one.
    pub fn ensure_watching(
        &self,
        chamber_id: String,
        dir: &Path,
        tx: tokio::sync::broadcast::Sender<SseEvent>,
    ) {
        let chamber_name = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| chamber_id.clone());
        self.ensure_watching_named(chamber_id, chamber_name, dir, tx);
    }

    /// Return true if watcher registration is currently suppressed for `dir`.
    pub(crate) fn is_suppressed(&self, dir: &Path) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .suppressed
            .contains_key(dir)
    }

    /// Return the identity of the watcher currently registered for `dir`, if any.
    pub(crate) fn watched_identity(&self, dir: &Path) -> Option<WatcherTargetIdentity> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .handles
            .get(dir)
            .map(|h| h.identity.clone())
    }

    /// Start (or replace if stale after an external reset/clean/replacement) a
    /// watcher for `dir` with an explicit display name. Returns `true` if a
    /// live up-to-date watcher is installed (or registration is deliberately
    /// suppressed), and `false` if watcher installation failed so callers can
    /// schedule a retry without waiting for registry changes (Round 78 P2-3,
    /// Round 80 P2-7, Round 81 P2-9).
    pub fn ensure_watching_named(
        &self,
        chamber_id: String,
        chamber_name: String,
        dir: &Path,
        tx: tokio::sync::broadcast::Sender<SseEvent>,
    ) -> bool {
        self.ensure_watching_named_with_policy(chamber_id, chamber_name, dir, tx, false)
    }

    /// Registry-policy-aware variant of [`Self::ensure_watching_named`] used by
    /// `AppState` so watcher call-request sweeps enforce active, unarchived
    /// membership under `.lifecycle.lock` before mutating claims (Round 85 P2-18).
    pub(crate) fn ensure_watching_named_with_policy(
        &self,
        chamber_id: String,
        chamber_name: String,
        dir: &Path,
        tx: tokio::sync::broadcast::Sender<SseEvent>,
        require_registered: bool,
    ) -> bool {
        let existing_identity = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.suppressed.contains_key(dir) {
                return true;
            }
            st.handles.get(dir).map(|h| h.identity.clone())
        };

        if let Some(existing_id) = existing_identity {
            let live_matches = crate::lifecycle::ChamberDirPin::capture(dir)
                .ok()
                .and_then(|pin| {
                    let generation =
                        crate::lifecycle::chamber_generation_checked(pin.canonical_path()).ok()?;
                    let (inbox_id, outbox_id) = mailbox_dir_ids_in_pin(&pin);
                    Some(
                        inbox_id.is_some()
                            && outbox_id.is_some()
                            && existing_id.dir_id == pin.dir_id()
                            && existing_id.generation == generation
                            && existing_id.inbox_id == inbox_id
                            && existing_id.outbox_id == outbox_id,
                    )
                })
                .unwrap_or(false);
            if live_matches {
                return true;
            }
            // Existing watcher is attached to a stale generation or replaced
            // mailbox directory: remove, signal, and quiesce its poll thread
            // outside the registry lock before installing a fresh watcher
            // (Round 80 P2-7).
            let stale = {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let removed = st.handles.remove(dir);
                if let Some(ref h) = removed {
                    h.stop.signal();
                }
                removed
            };
            if let Some(mut handle) = stale {
                if let Some(join) = handle.poll_thread.take() {
                    let _ = join.join();
                }
            }
        }

        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.suppressed.contains_key(dir) || st.handles.contains_key(dir) {
            return true;
        }
        if let Some(handle) = spawn_watcher(chamber_id, chamber_name, dir, tx, require_registered) {
            st.handles.insert(dir.to_path_buf(), handle);
            true
        } else {
            false
        }
    }

    /// Drop watchers for any chamber whose path is not in `keep`.
    pub fn retain(&self, keep: &std::collections::BTreeSet<PathBuf>) {
        let removed: Vec<Handle> = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let mut removed = Vec::new();
            let to_remove: Vec<PathBuf> = st
                .handles
                .keys()
                .filter(|p| !keep.contains(*p))
                .cloned()
                .collect();
            for p in to_remove {
                if let Some(handle) = st.handles.remove(&p) {
                    handle.stop.signal();
                    removed.push(handle);
                }
            }
            removed
        };
        drop(removed);
    }

    fn take_and_signal_watcher(&self, dir: &Path) -> Option<Handle> {
        let handle = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.handles.remove(dir)
        };
        if let Some(ref h) = handle {
            h.stop.signal();
        }
        handle
    }

    /// Drop the watcher for a single chamber path and wait synchronously for
    /// its background poll thread to finish so no trailing poll can recreate
    /// metadata or race reset/deletion (Round 77 P2-4).
    pub fn drop_watcher(&self, dir: &Path) {
        if let Some(mut handle) = self.take_and_signal_watcher(dir) {
            if let Some(join) = handle.poll_thread.take() {
                let _ = join.join();
            }
        }
    }

    /// Async-safe variant of [`Self::drop_watcher`] that removes and signals
    /// the watcher immediately, then joins the background poll thread on
    /// Tokio's blocking pool without stalling async workers (Round 77 P2-4).
    pub async fn drop_watcher_quiesced(&self, dir: &Path) {
        if let Some(mut handle) = self.take_and_signal_watcher(dir) {
            if let Some(join) = handle.poll_thread.take() {
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = join.join();
                })
                .await;
            }
        }
    }

    /// Atomically block future watcher installations for `dir`, remove and
    /// signal any existing watcher, and await shared poll-thread exit on
    /// Tokio's blocking pool (including when multiple suppressors overlap on
    /// the same `dir`). Hold the returned guard across destructive reset/delete
    /// and index refresh, then reconcile watchers after dropping the guard so
    /// surviving chambers are never left unwatched (Round 78 P2-3, Round 79 P2-4).
    pub async fn suppress_and_quiesce(&self, dir: &Path) -> WatcherSuppressionGuard {
        let mut quiesce_rx = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = st.suppressed.get_mut(dir) {
                existing.count += 1;
                existing.quiesce_rx.clone()
            } else {
                let removed = st.handles.remove(dir);
                if let Some(ref h) = removed {
                    h.stop.signal();
                }
                let (tx, rx) = tokio::sync::watch::channel(false);
                if let Some(mut handle) = removed {
                    if let Some(join) = handle.poll_thread.take() {
                        tokio::task::spawn_blocking(move || {
                            let _ = join.join();
                            let _ = tx.send(true);
                        });
                    } else {
                        let _ = tx.send(true);
                    }
                } else {
                    let _ = tx.send(true);
                }
                st.suppressed.insert(
                    dir.to_path_buf(),
                    SuppressionState {
                        count: 1,
                        quiesce_rx: rx.clone(),
                    },
                );
                rx
            }
        };
        let guard = WatcherSuppressionGuard {
            state: Arc::clone(&self.state),
            path: dir.to_path_buf(),
        };
        let _ = quiesce_rx.wait_for(|&done| done).await;
        guard
    }
}

/// Stateful incremental log tailer that tracks file identity (dev/ino on Unix),
/// byte offset, and an incomplete trailing line buffer.
///
/// - Idle polls check `metadata()` only (zero opens/reads/allocations).
/// - Active reads inspect metadata on the *opened* file descriptor to avoid
///   stat/open races and detect equal-or-larger file replacements by identity.
/// - Only complete `\n`-terminated records are decoded so writes split across
///   500ms polls never fragment lines or corrupt multibyte UTF-8 characters.
#[derive(Default)]
struct LogTailer {
    #[cfg(unix)]
    identity: Option<(u64, u64)>,
    offset: u64,
    pending: Vec<u8>,
}

const MAX_PENDING_LOG_LINE_BYTES: usize = 256 * 1024;

#[cfg(unix)]
fn file_identity(meta: &std::fs::Metadata) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    (meta.dev(), meta.ino())
}

const MAX_STATE_POLL_BYTES: u64 = 1024 * 1024;

/// Non-blocking, symlink-rejecting, bounded regular-file read for `timer.json`
/// polling so a FIFO or special file can never block watcher teardown
/// (Round 78 P3-2).
fn read_regular_text_nonblocking(path: &Path, kind: &str) -> Option<String> {
    let (bytes, _) =
        crate::persistence::read_regular_file_bounded(path, kind, MAX_STATE_POLL_BYTES).ok()??;
    String::from_utf8(bytes).ok()
}

impl LogTailer {
    fn from_existing(log_path: &Path) -> Self {
        match std::fs::symlink_metadata(log_path) {
            Ok(meta) if meta.file_type().is_file() => Self {
                #[cfg(unix)]
                identity: Some(file_identity(&meta)),
                offset: meta.len(),
                pending: Vec::new(),
            },
            _ => Self::default(),
        }
    }

    fn poll_delta(&mut self, log_path: &Path) -> (bool, Vec<String>) {
        use std::io::{Read, Seek, SeekFrom};

        let Ok(stat) = std::fs::symlink_metadata(log_path) else {
            return (false, Vec::new());
        };
        if !stat.file_type().is_file() {
            return (false, Vec::new());
        }
        #[cfg(unix)]
        let same_identity = self
            .identity
            .is_some_and(|prev| prev == file_identity(&stat));
        #[cfg(not(unix))]
        let same_identity = true;

        if same_identity && stat.len() == self.offset {
            return (false, Vec::new());
        }

        let mut opts = std::fs::OpenOptions::new();
        opts.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC);
        }
        let Ok(mut file) = opts.open(log_path) else {
            return (false, Vec::new());
        };
        let Ok(meta) = file.metadata() else {
            return (false, Vec::new());
        };
        if !meta.file_type().is_file() {
            return (false, Vec::new());
        }
        let size = meta.len();
        #[cfg(unix)]
        let replaced = self
            .identity
            .is_some_and(|prev| prev != file_identity(&meta));
        #[cfg(not(unix))]
        let replaced = false;

        let mut rotated = false;
        // Detect both truncation and atomic file replacement (even when the
        // replacement file has equal or greater length).
        if replaced || size < self.offset {
            rotated = true;
            self.offset = 0;
            self.pending.clear();
        }
        #[cfg(unix)]
        {
            self.identity = Some(file_identity(&meta));
        }

        if size <= self.offset {
            return (rotated, Vec::new());
        }
        if file.seek(SeekFrom::Start(self.offset)).is_err() {
            return (rotated, Vec::new());
        }
        let mut chunk = Vec::new();
        if file.read_to_end(&mut chunk).is_err() || chunk.is_empty() {
            return (rotated, Vec::new());
        }
        self.offset = self.offset.saturating_add(chunk.len() as u64);
        self.pending.extend_from_slice(&chunk);

        let mut lines = Vec::new();
        let mut pos = 0;
        while let Some(rel) = self.pending[pos..].iter().position(|&b| b == b'\n') {
            let end = pos + rel;
            let line_end = if end > pos && self.pending[end - 1] == b'\r' {
                end - 1
            } else {
                end
            };
            if line_end > pos {
                let text = String::from_utf8_lossy(&self.pending[pos..line_end]);
                if !text.trim().is_empty() {
                    lines.push(text.into_owned());
                }
            }
            pos = end + 1;
        }
        if pos > 0 {
            self.pending.drain(..pos);
        }
        // Cap unbounded unterminated lines so pending memory stays bounded,
        // flushing on a UTF-8 boundary so trailing multibyte characters are not split.
        if self.pending.len() > MAX_PENDING_LOG_LINE_BYTES {
            let flush_len = utf8_safe_flush_len(&self.pending);
            if flush_len > 0 {
                let text = String::from_utf8_lossy(&self.pending[..flush_len]);
                if !text.trim().is_empty() {
                    lines.push(text.into_owned());
                }
                self.pending.drain(..flush_len);
            }
        }
        (rotated, lines)
    }
}

/// Return the longest prefix length of `buf` that does not cut a valid
/// trailing multi-byte UTF-8 sequence in half.
fn utf8_safe_flush_len(buf: &[u8]) -> usize {
    let max_back = buf.len().min(3);
    for back in 1..=max_back {
        let start = buf.len() - back;
        if let Err(err) = std::str::from_utf8(&buf[start..]) {
            if err.valid_up_to() == 0 && err.error_len().is_none() {
                return start;
            }
        }
    }
    buf.len()
}

#[cfg(test)]
thread_local! {
    /// When set, the next `spawn_watcher` call returns `None` so tests can
    /// verify failed watcher replacement self-heals without registry changes
    /// (Round 81 P2-9).
    pub(crate) static TEST_FAIL_NEXT_WATCHER_SPAWN: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

fn spawn_watcher(
    chamber_id: String,
    chamber_name: String,
    dir: &Path,
    tx: tokio::sync::broadcast::Sender<SseEvent>,
    require_registered: bool,
) -> Option<Handle> {
    #[cfg(test)]
    if TEST_FAIL_NEXT_WATCHER_SPAWN.with(|f| f.replace(false)) {
        return None;
    }
    // Require an existing pinned chamber and create mailbox directories ONLY
    // through that retained descriptor BEFORE deriving watcher paths so a
    // concurrent deletion can never be resurrected by pathname `create_dir_all`
    // and canonical paths match OS watcher events on macOS (Round 78 P2-3).
    let dir_pin = crate::lifecycle::ChamberDirPin::capture(dir).ok()?;
    crate::channel::MessageStore::ensure_dirs_in_pin(&dir_pin).ok()?;
    dir_pin.verify("before attaching chamber watcher").ok()?;
    let generation = crate::lifecycle::chamber_generation_checked(dir_pin.canonical_path()).ok()?;
    let (inbox_id, outbox_id) = mailbox_dir_ids_in_pin(&dir_pin);
    let identity = WatcherTargetIdentity {
        dir_id: dir_pin.dir_id(),
        generation,
        inbox_id,
        outbox_id,
    };
    let canonical_dir = dir_pin.canonical_path();
    let inbox = canonical_dir.join("messages").join("inbox");
    let outbox = canonical_dir.join("messages").join("outbox");

    // File watcher: messages
    let tx_msg = tx.clone();
    // Canonicalize so that `starts_with` works on macOS where tempdir may
    // return a symlink (e.g. /var/folders/… → /private/var/folders/…).
    let inbox_for_cb = inbox.canonicalize().unwrap_or_else(|_| inbox.clone());
    let outbox_for_cb = outbox.canonicalize().unwrap_or_else(|_| outbox.clone());
    let dir_for_cb = canonical_dir.to_path_buf();
    let id_for_cb = chamber_id.clone();
    let mut watcher = recommended_watcher(move |res: Result<NotifyEvent, _>| {
        if let Ok(event) = res {
            for message_path in classify_message_event_paths(&event, &inbox_for_cb, &outbox_for_cb)
            {
                if let Ok(msg) =
                    crate::channel::MessageStore::parse_message_file(&message_path.path)
                {
                    // The watched dirs are `messages/inbox` and
                    // `messages/outbox`, non-recursively, so the direction
                    // is also the mailbox source the messages list uses.
                    let source = message_path.direction.as_str();
                    let call_meta = crate::chamber_status::call_summary_meta(&msg).map(Box::new);
                    let call_request =
                        crate::chamber_status::call_request_meta(&msg, Some(&dir_for_cb))
                            .map(Box::new);
                    let kind = msg.metadata.get("kind").map(|s| s.as_str().into());
                    let _ = tx_msg.send(SseEvent::NewMessage {
                        id: crate::chamber_status::message_id_for_path(source, &message_path.path),
                        chamber_id: id_for_cb.clone(),
                        direction: source.to_string(),
                        from: msg.from,
                        subject: msg.subject,
                        body: msg.body,
                        timestamp: msg.timestamp.format("%Y-%m-%dT%H:%M:%S").to_string(),
                        is_question: msg.is_question,
                        thread_id: msg.metadata.get("thread_id").cloned(),
                        shared_from: msg.metadata.get("shared_from").cloned(),
                        kind,
                        call_meta,
                        call_request,
                    });
                }
            }
        }
    })
    .ok()?;

    dir_pin.verify("before registering notify watches").ok()?;
    watcher.watch(&inbox, RecursiveMode::NonRecursive).ok()?;
    watcher.watch(&outbox, RecursiveMode::NonRecursive).ok()?;

    // Background poll: log tail + timer.json change + outbound call requests.
    let stop = Arc::new(StopSignal::new());
    let stop_clone = stop.clone();
    let tx_log = tx.clone();
    let tx_state = tx.clone();
    let tx_calls = tx;
    let log_path = crate::log::log_path(dir);
    let state_path = crate::state::state_path(dir);
    let calls_dir_root = dir_pin.canonical_path().to_path_buf();
    let dir_pin_poll = dir_pin.clone();
    let gen_poll = identity.generation.clone();
    let id_log = chamber_id.clone();
    let id_state = chamber_id.clone();
    let id_calls = chamber_id;
    let poll_thread = std::thread::spawn(move || {
        let mut log_tailer = LogTailer::from_existing(&log_path);
        let mut last_state =
            read_regular_text_nonblocking(&state_path, "timer.json").unwrap_or_default();
        let mut known_ringing: HashSet<String> = HashSet::new();
        loop {
            if stop_clone.wait_stop(std::time::Duration::from_millis(500)) {
                return;
            }
            if stop_clone.is_stopped() {
                return;
            }
            let (rotated, new_lines) = log_tailer.poll_delta(&log_path);
            if rotated {
                let _ = tx_log.send(SseEvent::LogLine {
                    chamber_id: id_log.clone(),
                    line: "--- log rotated ---".to_string(),
                });
            }
            for text in new_lines {
                let _ = tx_log.send(SseEvent::LogLine {
                    chamber_id: id_log.clone(),
                    line: text,
                });
            }
            if stop_clone.is_stopped() {
                return;
            }
            if let Some(content) = read_regular_text_nonblocking(&state_path, "timer.json") {
                if content != last_state {
                    let _ = tx_state.send(SseEvent::StatusChange {
                        chamber_id: id_state.clone(),
                    });
                    last_state = content;
                }
            }
            if stop_clone.is_stopped() {
                return;
            }
            let still_eligible = || -> anyhow::Result<bool> {
                if stop_clone.is_stopped() {
                    return Ok(false);
                }
                crate::registry::check_chamber_membership_with_pin(
                    &dir_pin_poll,
                    require_registered,
                    true,
                )
            };
            if let Ok(Some((ringing, expired, now_calls, now_utc_ms))) =
                crate::call_request::list_ringing_now_with_utc_checked_with_pin(
                    &calls_dir_root,
                    Some(&dir_pin_poll),
                    Some(gen_poll.as_str()),
                    Some(&still_eligible),
                )
            {
                if stop_clone.is_stopped() {
                    return;
                }
                let emit_utc_ms = chrono::Utc::now().timestamp_millis();
                let active_ids: HashSet<String> = ringing.iter().map(|r| r.id.clone()).collect();
                let mut expired_ids: HashSet<String> = HashSet::new();
                for req in ringing {
                    let expires_at_ms = req.expires_at_utc_ms_at(now_calls, now_utc_ms);
                    if expires_at_ms <= emit_utc_ms {
                        continue;
                    }
                    if known_ringing.insert(req.id.clone()) {
                        let _ = tx_calls.send(SseEvent::CallRing {
                            chamber_id: id_calls.clone(),
                            chamber_name: chamber_name.clone(),
                            request_id: req.id,
                            subject: req.subject,
                            brief: req.brief,
                            files: req.files,
                            urgency: req.urgency.as_str().to_string(),
                            created_at: req.created_at,
                            expires_at: req.expires_at,
                            expires_at_ms,
                        });
                    }
                }
                for req in expired {
                    expired_ids.insert(req.id.clone());
                    known_ringing.remove(&req.id);
                    let _ = tx_calls.send(SseEvent::CallClaimed {
                        chamber_id: id_calls.clone(),
                        request_id: req.id,
                        reason: "expired".to_string(),
                    });
                    let _ = tx_calls.send(SseEvent::StatusChange {
                        chamber_id: id_calls.clone(),
                    });
                }
                // Reconcile any previously known ringing ID that disappeared
                // out-of-band (e.g. expired by daemon sweep or archived on reset)
                // so connected devices never miss a dismissal.
                let disappeared: Vec<String> = known_ringing
                    .iter()
                    .filter(|id| !active_ids.contains(*id) && !expired_ids.contains(*id))
                    .cloned()
                    .collect();
                for id in disappeared {
                    if stop_clone.is_stopped() {
                        return;
                    }
                    known_ringing.remove(&id);
                    let reason =
                        crate::call_request::peek_call_request(&calls_dir_root, &id, now_calls)
                            .map(|r| match r.status {
                                crate::call_request::CallRequestStatus::Declined => "declined",
                                crate::call_request::CallRequestStatus::Claimed => "answered",
                                crate::call_request::CallRequestStatus::Completed => "completed",
                                _ => "expired",
                            })
                            .unwrap_or("expired");
                    let _ = tx_calls.send(SseEvent::CallClaimed {
                        chamber_id: id_calls.clone(),
                        request_id: id,
                        reason: reason.to_string(),
                    });
                    let _ = tx_calls.send(SseEvent::StatusChange {
                        chamber_id: id_calls.clone(),
                    });
                }
            }
        }
    });

    Some(Handle {
        _watcher: watcher,
        stop,
        identity,
        poll_thread: Some(poll_thread),
    })
}

#[cfg(test)]
#[path = "../unit_tests/hub/watchers.rs"]
mod tests;
