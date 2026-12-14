//! Shared application state for the web server.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use crate::hub::discovery::{ChamberEntry, ChamberIndex, DiscoveryOptions};

/// SSE event broadcast to all connected clients. Every event carries
/// `chamber_id` so the sidebar (which listens to all events) and the detail
/// pane (which filters to one id) can route them.
#[derive(Clone, Debug)]
pub enum SseEvent {
    NewMessage {
        /// Mailbox id of the message, identical to the `id` the messages list
        /// (`crate::chamber_status::messages`) reports for the same file — see
        /// [`crate::chamber_status::message_id`]. Clients dedupe on it.
        id: String,
        chamber_id: String,
        direction: String,
        from: String,
        subject: String,
        body: String,
        timestamp: String,
        is_question: bool,
        thread_id: Option<String>,
        shared_from: Option<String>,
        kind: Option<Box<str>>,
        call_meta: Option<Box<crate::chamber_status::CallSummaryMeta>>,
        call_request: Option<Box<crate::chamber_status::CallRequestMeta>>,
    },
    /// Owner-only incoming call ring broadcast when an agent invokes `cryo-agent call`.
    CallRing {
        chamber_id: String,
        chamber_name: String,
        request_id: String,
        subject: String,
        brief: String,
        files: Vec<String>,
        urgency: String,
        created_at: String,
        expires_at: String,
        /// Unambiguous UTC epoch-millisecond deadline for Android/browser timers.
        expires_at_ms: i64,
    },
    /// Owner-only notification that a ringing call request was answered, declined, or expired.
    CallClaimed {
        chamber_id: String,
        request_id: String,
        reason: String,
    },
    StatusChange {
        chamber_id: String,
    },
    LogLine {
        chamber_id: String,
        line: String,
    },
    /// Index-level refresh — chambers list changed (added/removed).
    IndexChanged,
}

pub struct AppState {
    pub workspace_dir: PathBuf,
    pub default_agent: RwLock<String>,
    pub discovery_options: DiscoveryOptions,
    pub chambers: Arc<RwLock<ChamberIndex>>,
    pub tx: tokio::sync::broadcast::Sender<SseEvent>,
    pub watchers: crate::hub::watchers::WatcherRegistry,
    /// Per-credential throttle for the two routes a guest may write through.
    pub write_limiter: crate::hub::ratelimit::RateLimiter,
    /// Voice gateway config, provider factory, and single-use WS ticket store.
    pub voice: Arc<crate::hub::voice::VoiceHub>,
    /// Owner Web Push VAPID keys and subscriptions for background call rings.
    pub push: Arc<crate::hub::voice::push::PushHub>,
    /// Live public-mode auth context (when configured), used to bind Web Push
    /// subscriptions to the current owner credential generation.
    pub auth_ctx: RwLock<Option<Arc<crate::hub::auth::AuthCtx>>>,
}

fn watcher_targets(idx: &ChamberIndex) -> (BTreeSet<PathBuf>, Vec<(String, String, PathBuf)>) {
    let entries: Vec<(String, String, PathBuf)> = idx
        .values()
        .filter(|entry| !entry.archived)
        .map(|entry| (entry.id.clone(), entry.name.clone(), entry.path.clone()))
        .collect();
    let paths = entries.iter().map(|(_, _, path)| path.clone()).collect();
    (paths, entries)
}

impl AppState {
    pub fn global() -> Self {
        let config = crate::hub::config::load_config().unwrap_or_default();
        Self::with_discovery_options_and_agent(
            config.chamber_root,
            DiscoveryOptions::all_chambers(),
            config.default_agent,
        )
    }

    pub fn new(workspace_dir: PathBuf) -> Self {
        Self::with_discovery_options(workspace_dir, DiscoveryOptions::all_chambers())
    }

    pub fn local_only(workspace_dir: PathBuf) -> Self {
        Self::with_discovery_options(workspace_dir, DiscoveryOptions::local_only())
    }

    pub fn with_discovery_options(
        workspace_dir: PathBuf,
        discovery_options: DiscoveryOptions,
    ) -> Self {
        Self::with_discovery_options_and_agent(
            workspace_dir,
            discovery_options,
            crate::config::default_agent(),
        )
    }

    pub fn with_discovery_options_and_agent(
        workspace_dir: PathBuf,
        discovery_options: DiscoveryOptions,
        default_agent: String,
    ) -> Self {
        let (tx, _rx) = tokio::sync::broadcast::channel::<SseEvent>(256);
        Self {
            workspace_dir,
            default_agent: RwLock::new(default_agent),
            discovery_options,
            chambers: Arc::new(RwLock::new(ChamberIndex::new())),
            tx,
            watchers: crate::hub::watchers::WatcherRegistry::new(),
            write_limiter: crate::hub::ratelimit::RateLimiter::new(
                crate::hub::ratelimit::WRITE_BURST,
                crate::hub::ratelimit::WRITE_REFILL_PER_MIN,
            ),
            voice: Arc::new(crate::hub::voice::VoiceHub::new()),
            push: Arc::new(crate::hub::voice::push::PushHub::new()),
            auth_ctx: RwLock::new(None),
        }
    }

    pub fn set_auth_ctx(&self, ctx: Arc<crate::hub::auth::AuthCtx>) {
        if let Ok(mut guard) = self.auth_ctx.write() {
            *guard = Some(ctx);
        }
    }

    /// Current owner credential generation fingerprint (`None` in open mode).
    pub fn owner_generation(&self) -> Option<String> {
        let ctx = self.auth_ctx.read().ok()?.clone()?;
        ctx.owner_generation()
    }

    /// Recover any `Claimed` outbound call requests stranded by a previous hub
    /// restart or crash. Invoke once at startup before accepting voice sessions.
    pub fn recover_orphaned_call_claims(&self) {
        let paths: Vec<PathBuf> = {
            let idx = self.chambers.read().unwrap_or_else(|e| e.into_inner());
            idx.values()
                .filter(|e| !e.archived)
                .map(|e| e.path.clone())
                .collect()
        };
        let now = chrono::Local::now().naive_local();
        for path in paths {
            if let Err(err) = crate::call_request::recover_orphaned_claims(&path, now) {
                eprintln!(
                    "[hub] failed to recover orphaned call claims in {}: {err:#}",
                    path.display()
                );
            }
        }
    }

    /// Replace the voice gateway hub (used in integration tests with a mock provider).
    pub fn with_voice(mut self, voice: Arc<crate::hub::voice::VoiceHub>) -> Self {
        self.voice = voice;
        self
    }

    /// Replace the Web Push store (used in integration tests).
    pub fn with_push(mut self, push: Arc<crate::hub::voice::push::PushHub>) -> Self {
        self.push = push;
        self
    }

    pub fn voice_enabled(&self) -> bool {
        self.voice.is_enabled()
    }

    /// Resolve an id to `(path, ChamberEntry)` if the id refers to a known
    /// chamber in the current index.
    ///
    /// The `id` may arrive either as the raw percent-encoded form (the key
    /// stored in the index) or as the decoded absolute path string (because
    /// axum's `Path` extractor percent-decodes path parameters before calling
    /// the handler). Both forms are tried.
    pub fn resolve(&self, id: &str) -> Option<(PathBuf, ChamberEntry)> {
        let idx = self.chambers.read().ok()?;
        // Fast path: id is already in encoded form (direct key lookup).
        if let Some(e) = idx.get(id) {
            return Some((e.path.clone(), e.clone()));
        }
        // Slow path: axum decoded the percent-encoding, so re-encode and retry.
        let re_encoded = crate::hub::discovery::encode_id(std::path::Path::new(id));
        idx.get(&re_encoded).map(|e| (e.path.clone(), e.clone()))
    }

    /// Overwrite the chamber index with a fresh discovery pass.
    pub fn refresh(&self) {
        let fresh = crate::hub::discovery::discover_with_options(
            &self.workspace_dir,
            self.discovery_options,
        );
        if let Ok(mut idx) = self.chambers.write() {
            *idx = fresh;
        }
        let _ = self.tx.send(SseEvent::IndexChanged);
        self.wire_watchers();
    }

    /// One pass of the registry staleness check: refresh the index when the
    /// registry's content fingerprint moved since the previous pass. Split
    /// from the watch thread so tests can drive it directly.
    pub fn registry_poll_once(&self, last: &mut u64) {
        let fingerprint = crate::registry::fingerprint();
        if fingerprint != *last {
            *last = fingerprint;
            self.refresh();
        }
    }

    /// Follow registry changes made by other processes (a terminal `cryo
    /// start` writes its own registry entry) so the console learns about new
    /// chambers on its own instead of needing Settings → Refresh chambers.
    /// A 1s content-fingerprint poll, not a notify watcher: `refresh()` itself
    /// rewrites entries (pid repair in `registry::list`), and a fingerprint
    /// makes those self-writes compare equal instead of looping forever.
    #[cfg(not(test))]
    pub fn spawn_registry_watch(self: &Arc<Self>) {
        if !self.discovery_options.include_registry {
            return;
        }
        let app = Arc::downgrade(self);
        std::thread::spawn(move || {
            let mut last = crate::registry::fingerprint();
            loop {
                std::thread::sleep(std::time::Duration::from_secs(1));
                let Some(app) = app.upgrade() else {
                    return;
                };
                app.registry_poll_once(&mut last);
            }
        });
    }

    /// Tests drive `registry_poll_once` directly; no background threads from
    /// route/state tests.
    #[cfg(test)]
    pub fn spawn_registry_watch(self: &Arc<Self>) {}

    /// Synchronise the watcher registry with the current chamber index:
    /// start watchers for any new chambers and stop watchers for removed ones.
    /// Tests that populate the index directly should call this after writing.
    #[cfg(test)]
    pub fn wire_watchers(&self) {
        // Unit tests exercise WatcherRegistry directly. Avoid starting real OS
        // watchers from unrelated route/state tests, since they are
        // process-global resources and make the parallel test harness flaky.
    }

    /// Synchronise the watcher registry with the current chamber index:
    /// start watchers for any new chambers and stop watchers for removed ones.
    /// Tests that populate the index directly should call this after writing.
    #[cfg(not(test))]
    pub fn wire_watchers(&self) {
        let (paths, entries): (BTreeSet<PathBuf>, Vec<(String, String, PathBuf)>) = {
            let idx = self.chambers.read().unwrap_or_else(|e| e.into_inner());
            watcher_targets(&idx)
        };
        for (id, name, path) in entries {
            self.watchers
                .ensure_watching_named(id, name, &path, self.tx.clone());
        }
        self.watchers.retain(&paths);
    }
}

#[cfg(test)]
#[path = "../unit_tests/hub/state.rs"]
mod tests;
