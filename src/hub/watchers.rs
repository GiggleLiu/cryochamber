//! Lazy per-chamber file watchers. A `WatcherRegistry` keeps one watcher
//! thread per chamber path; `ensure_watching` is idempotent so the discovery
//! pass can just call it for every known chamber on every refresh.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use notify::{
    event::{ModifyKind, RenameMode},
    recommended_watcher, Event as NotifyEvent, EventKind, RecursiveMode, Watcher,
};

use crate::hub::state::SseEvent;

/// Stored handle per chamber: the watcher (kept alive by the thread) and the
/// stop flag for the background log/state poll thread.
struct Handle {
    _watcher: notify::RecommendedWatcher,
    _stop: Arc<AtomicBool>,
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

#[derive(Default, Clone)]
pub struct WatcherRegistry {
    inner: Arc<Mutex<HashMap<PathBuf, Handle>>>,
}

impl WatcherRegistry {
    pub fn new() -> Self {
        Self::default()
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

    /// Start a watcher for `dir` with an explicit display name.
    pub fn ensure_watching_named(
        &self,
        chamber_id: String,
        chamber_name: String,
        dir: &Path,
        tx: tokio::sync::broadcast::Sender<SseEvent>,
    ) {
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if map.contains_key(dir) {
            return;
        }
        if let Some(handle) = spawn_watcher(chamber_id, chamber_name, dir, tx) {
            map.insert(dir.to_path_buf(), handle);
        }
    }

    /// Drop watchers for any chamber whose path is not in `keep`.
    pub fn retain(&self, keep: &std::collections::BTreeSet<PathBuf>) {
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        // Signal poll threads to stop before dropping their handles.
        for (p, handle) in map.iter() {
            if !keep.contains(p) {
                handle._stop.store(true, Ordering::Relaxed);
            }
        }
        map.retain(|p, _| keep.contains(p));
    }

    /// Drop the watcher for a single chamber path so the next `ensure_watching`
    /// rebuilds it. Needed after reset: `archive_runtime` renames `messages/`
    /// out from under the notify handle, leaving it tied to the archived dir
    /// instead of the freshly re-created one.
    pub fn drop_watcher(&self, dir: &Path) {
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(handle) = map.remove(dir) {
            handle._stop.store(true, Ordering::Relaxed);
        }
    }
}

/// Read only newly appended lines from `log_path` since `last_size`.
///
/// Uses `metadata().len()` first so idle 500ms ticks perform zero file opens,
/// zero reads, and zero allocations, then seeks directly to `last_size` when
/// the file has grown. Returns `(rotated, new_lines)`.
fn tail_log_delta(log_path: &Path, last_size: &mut u64) -> (bool, Vec<String>) {
    use std::io::{Read, Seek, SeekFrom};

    let Ok(meta) = std::fs::metadata(log_path) else {
        return (false, Vec::new());
    };
    let size = meta.len();
    let mut rotated = false;
    // Detect truncation / rotation (e.g. `cryo clean` or archive step replaced
    // the file with a smaller one). Without this branch the tailer would be
    // stuck forever waiting for the old length to be re-reached.
    if size < *last_size {
        rotated = true;
        *last_size = 0;
    }
    if size <= *last_size {
        return (rotated, Vec::new());
    }
    let Ok(mut file) = std::fs::File::open(log_path) else {
        return (rotated, Vec::new());
    };
    if file.seek(SeekFrom::Start(*last_size)).is_err() {
        return (rotated, Vec::new());
    }
    let mut new_bytes = Vec::new();
    if file.read_to_end(&mut new_bytes).is_err() || new_bytes.is_empty() {
        return (rotated, Vec::new());
    }
    *last_size = last_size.saturating_add(new_bytes.len() as u64);
    let mut lines = Vec::new();
    for line in new_bytes.split(|b| *b == b'\n') {
        if !line.is_empty() {
            let text = String::from_utf8_lossy(line).into_owned();
            if !text.trim().is_empty() {
                lines.push(text);
            }
        }
    }
    (rotated, lines)
}

fn spawn_watcher(
    chamber_id: String,
    chamber_name: String,
    dir: &Path,
    tx: tokio::sync::broadcast::Sender<SseEvent>,
) -> Option<Handle> {
    let inbox = dir.join("messages").join("inbox");
    let outbox = dir.join("messages").join("outbox");

    // File watcher: messages
    let tx_msg = tx.clone();
    // Canonicalize so that `starts_with` works on macOS where tempdir may
    // return a symlink (e.g. /var/folders/… → /private/var/folders/…).
    let inbox_for_cb = inbox.canonicalize().unwrap_or_else(|_| inbox.clone());
    let outbox_for_cb = outbox.canonicalize().unwrap_or_else(|_| outbox.clone());
    let dir_for_cb = dir.to_path_buf();
    let id_for_cb = chamber_id.clone();
    let mut watcher = recommended_watcher(move |res: Result<NotifyEvent, _>| {
        if let Ok(event) = res {
            for message_path in classify_message_event_paths(&event, &inbox_for_cb, &outbox_for_cb)
            {
                if let Ok(msg) = crate::message::parse_message_file(&message_path.path) {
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

    let _ = std::fs::create_dir_all(&inbox);
    let _ = std::fs::create_dir_all(&outbox);
    watcher.watch(&inbox, RecursiveMode::NonRecursive).ok()?;
    watcher.watch(&outbox, RecursiveMode::NonRecursive).ok()?;

    // Background poll: log tail + timer.json change + outbound call requests.
    let stop = Arc::new(AtomicBool::new(false));
    let stop_clone = stop.clone();
    let tx_log = tx.clone();
    let tx_state = tx.clone();
    let tx_calls = tx;
    let log_path = crate::log::log_path(dir);
    let state_path = crate::state::state_path(dir);
    let calls_dir_root = dir.to_path_buf();
    let id_log = chamber_id.clone();
    let id_state = chamber_id.clone();
    let id_calls = chamber_id;
    std::thread::spawn(move || {
        let mut last_size = log_path.metadata().map(|m| m.len()).unwrap_or(0);
        let mut last_state = std::fs::read_to_string(&state_path).unwrap_or_default();
        let mut known_ringing: HashSet<String> = HashSet::new();
        loop {
            if stop_clone.load(Ordering::Relaxed) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
            let (rotated, new_lines) = tail_log_delta(&log_path, &mut last_size);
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
            if let Ok(content) = std::fs::read_to_string(&state_path) {
                if content != last_state {
                    let _ = tx_state.send(SseEvent::StatusChange {
                        chamber_id: id_state.clone(),
                    });
                    last_state = content;
                }
            }
            let now_calls = chrono::Local::now().naive_local();
            if let Ok((ringing, expired)) =
                crate::call_request::list_ringing(&calls_dir_root, now_calls)
            {
                let active_ids: HashSet<String> = ringing.iter().map(|r| r.id.clone()).collect();
                let mut expired_ids: HashSet<String> = HashSet::new();
                for req in ringing {
                    if known_ringing.insert(req.id.clone()) {
                        let expires_at_ms = req.expires_at_utc_ms(now_calls);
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
        _stop: stop,
    })
}

#[cfg(test)]
#[path = "../unit_tests/hub/watchers.rs"]
mod tests;
