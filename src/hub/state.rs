//! Shared application state for the web server.

use std::collections::{BTreeSet, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};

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

pub(crate) type DeferredCallKey = (String, String, Option<String>);

type RecoveredChamberKey = (Option<(u64, u64)>, String);
type RecoveryCandidate = (PathBuf, crate::lifecycle::ChamberDirPin, String);

/// Authoritative registry discovery cursor shared across manual refreshes and
/// background polling so a manual refresh followed by an external revert to an
/// older fingerprint is never skipped by a stale private poll variable
/// (Round 82 P2-5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RegistryCursor {
    Unseeded,
    Consumed(u64),
    Invalidated,
}

fn apply_overview_to_entry(
    entry: &mut ChamberEntry,
    overview: crate::chamber_status::ChamberOverview,
) {
    entry.running = overview.running;
    entry.agent_running = overview.agent_running;
    entry.session = overview.session;
    entry.next_wake = overview.next_wake;
    entry.next_wake_display = overview.next_wake_display;
    entry.wake_imminent = overview.wake_imminent;
    entry.has_open_question = overview.has_open_question;
    entry.has_missed_call = overview.has_missed_call;
    entry.latest_missed_call = overview.latest_missed_call;
    entry.task = overview.task;
    entry.last_message_preview = overview.last_message_preview;
    entry.completed = overview.completed;
}

pub struct AppState {
    pub workspace_dir: PathBuf,
    pub default_agent: RwLock<String>,
    /// True when `default_agent` was explicitly configured in `cryohub.toml` or
    /// updated via `/api/config`, so an explicit `default_agent = "pi"` is not
    /// silently overridden by `cryohub-agents.toml`'s default profile.
    pub default_agent_explicit: std::sync::atomic::AtomicBool,
    pub discovery_options: DiscoveryOptions,
    pub chambers: Arc<RwLock<ChamberIndex>>,
    pub tx: tokio::sync::broadcast::Sender<SseEvent>,
    pub(crate) deferred_call_finalizations:
        std::sync::Mutex<std::collections::HashSet<DeferredCallKey>>,
    pub watchers: crate::hub::watchers::WatcherRegistry,
    /// Per-credential throttle for the two routes a guest may write through.
    pub write_limiter: crate::hub::ratelimit::RateLimiter,
    /// Voice gateway config, provider factory, and single-use WS ticket store.
    pub voice: Arc<crate::hub::voice::VoiceHub>,
    /// Server-configured worker agent profiles (`~/.config/cryo/cryohub-agents.toml`).
    pub worker_agents: Arc<crate::hub::agents::WorkerAgentHub>,
    /// Owner Web Push VAPID keys and subscriptions for background call rings.
    pub push: Arc<crate::hub::voice::push::PushHub>,
    /// Live public-mode auth context (when configured), used to bind Web Push
    /// subscriptions to the current owner credential generation.
    pub auth_ctx: RwLock<Option<Arc<crate::hub::auth::AuthCtx>>>,
    /// Startup configuration directory identity (`(canonical_dir, dev, ino)`),
    /// verified by `POST /api/config` before persisting settings so a symlink
    /// retarget after startup cannot redirect writes to another directory
    /// (Round 59 P2-5).
    pub pinned_config_dir_id: RwLock<Option<crate::hub::config::PinnedConfigDirId>>,
    /// Serializes `refresh()` discovery + index swap + watcher reconciliation
    /// so an older overlapping refresh cannot overwrite a post-delete index or
    /// install watchers for removed chambers (Round 78 P2-3).
    refresh_lock: Mutex<()>,
    /// Tracks `(dir_id, generation)` pairs that have already completed
    /// orphan recovery so newly discovered or newly unarchived chambers
    /// recover both dead-lease and eligible legacy unleased claims on first
    /// activation (Round 79 P2-3, Round 80 P2-6).
    recovered_chambers: Mutex<HashSet<RecoveredChamberKey>>,
    /// Deduplicates background orphan-recovery retry tasks across startup and
    /// post-start chamber activation (Round 81 P2-8).
    in_flight_recovery: Mutex<HashSet<RecoveredChamberKey>>,
    /// Whole-second truncated startup cutoff when this hub instance owns the
    /// registry-domain global serve lock, enabling eligible pre-boot legacy
    /// unleased claim recovery across initial boot, deferred retries, and
    /// later chamber unarchive/activation (Round 80 P2-6).
    legacy_recovery_cutoff: RwLock<Option<chrono::NaiveDateTime>>,
    /// Set whenever `refresh_checked` encountered an incomplete discovery,
    /// activation-recovery, or watcher-installation error so
    /// `registry_poll_once` retries automatically on the next tick even if the
    /// registry fingerprint did not change (Round 80 P2-5, Round 81 P2-8, P2-9).
    last_refresh_failed: std::sync::atomic::AtomicBool,
    /// Authoritative post-repair registry content fingerprint captured while
    /// holding `.registry.lock` during the last clean discovery pass (shared
    /// across manual refreshes AND background polling; invalidated if a pass
    /// cannot compute a trustworthy fingerprint) (Round 81 P2-6, Round 82 P2-5).
    last_consumed_registry_fp: Mutex<RegistryCursor>,
    /// Canonical chamber paths explicitly deleted/forgotten through this hub
    /// while serialized under `refresh_lock`, cleared automatically after any
    /// clean authoritative discovery pass so partial-discovery merges never
    /// resurrect removed external chambers and tombstones never grow unbounded
    /// (Round 81 P2-7, Round 82 P2-6, Round 83 P3-3).
    removed_paths: Mutex<HashSet<PathBuf>>,
    /// Live v2 SQLite + Supervisor runtime (present in production `cryohub`
    /// and v2 integration tests; `None` only in legacy v1 filesystem tests).
    pub v2: Option<Arc<crate::hub::v2::V2Runtime>>,
    /// Shutdown broadcast signal used to terminate open SSE streams promptly
    /// during graceful hub shutdown.
    shutdown_tx: tokio::sync::watch::Sender<bool>,
    /// Tracks whether real OS watchers have been wired on this `AppState` so
    /// drift detection catches failed watcher replacements without starting
    /// OS watchers in unrelated unit tests (Round 81 P2-9).
    watchers_wired: std::sync::atomic::AtomicBool,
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
        Self::from_config(&config)
    }

    /// Construct global hub state directly from a pre-validated [`HubConfig`]
    /// snapshot so `serve()` never rereads a diverging config file.
    pub fn from_config(config: &crate::hub::config::HubConfig) -> Self {
        let state = Self::with_discovery_options_and_agent(
            config.chamber_root.clone(),
            DiscoveryOptions::all_chambers(),
            config.default_agent.clone(),
        );
        if crate::hub::config::config_file_has_explicit_default_agent(
            &crate::hub::paths::hub_config_path(),
        ) {
            state.set_default_agent_explicit(true);
        }
        state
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
        let (shutdown_tx, _shutdown_rx) = tokio::sync::watch::channel(false);
        let explicit = !default_agent.trim().is_empty()
            && default_agent.trim() != crate::config::DEFAULT_AGENT;
        Self {
            workspace_dir,
            default_agent: RwLock::new(default_agent),
            default_agent_explicit: std::sync::atomic::AtomicBool::new(explicit),
            discovery_options,
            chambers: Arc::new(RwLock::new(ChamberIndex::new())),
            tx,
            deferred_call_finalizations: Default::default(),
            watchers: crate::hub::watchers::WatcherRegistry::new(),
            write_limiter: crate::hub::ratelimit::RateLimiter::new(
                crate::hub::ratelimit::WRITE_BURST,
                crate::hub::ratelimit::WRITE_REFILL_PER_MIN,
            ),
            voice: Arc::new(crate::hub::voice::VoiceHub::new()),
            worker_agents: Arc::new(crate::hub::agents::WorkerAgentHub::new()),
            push: Arc::new(crate::hub::voice::push::PushHub::new()),
            auth_ctx: RwLock::new(None),
            pinned_config_dir_id: RwLock::new(None),
            refresh_lock: Mutex::new(()),
            recovered_chambers: Mutex::new(HashSet::new()),
            in_flight_recovery: Mutex::new(HashSet::new()),
            legacy_recovery_cutoff: RwLock::new(None),
            last_refresh_failed: std::sync::atomic::AtomicBool::new(false),
            last_consumed_registry_fp: Mutex::new(RegistryCursor::Unseeded),
            removed_paths: Mutex::new(HashSet::new()),
            v2: None,
            shutdown_tx,
            watchers_wired: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Construct a Cryohub v2 `AppState` backed by SQLite + in-process `Supervisor`
    /// and wire the zero-latency `HubEvent` → `SseEvent` bridge immediately.
    pub fn from_v2(
        db: Arc<crate::db::Db>,
        supervisor: Arc<crate::supervisor::Supervisor>,
        config: &crate::hub::config::HubConfig,
    ) -> Self {
        let mut state = Self::with_discovery_options_and_agent(
            supervisor.chambers_root().to_path_buf(),
            DiscoveryOptions::local_only(),
            config.default_agent.clone(),
        );
        state.worker_agents = Arc::clone(supervisor.worker_agents());
        let sse_bridge = crate::hub::v2::spawn_hub_event_sse_bridge(
            Arc::clone(&db),
            Arc::clone(&supervisor),
            state.tx.clone(),
        );
        let runtime = Arc::new(crate::hub::v2::V2Runtime::new(db, supervisor, sse_bridge));
        state.voice.attach_v2(&runtime);
        state.v2 = Some(runtime);
        state
    }

    pub fn v2(&self) -> Option<Arc<crate::hub::v2::V2Runtime>> {
        self.v2.clone()
    }

    pub fn with_worker_agents(
        mut self,
        worker_agents: Arc<crate::hub::agents::WorkerAgentHub>,
    ) -> Self {
        self.worker_agents = worker_agents;
        self
    }

    pub fn set_default_agent_explicit(&self, explicit: bool) {
        self.default_agent_explicit
            .store(explicit, std::sync::atomic::Ordering::Release);
    }

    pub fn is_default_agent_explicit(&self) -> bool {
        self.default_agent_explicit
            .load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn effective_default_agent(&self) -> String {
        let raw_default = self
            .default_agent
            .read()
            .map(|a| a.clone())
            .unwrap_or_else(|_| crate::config::default_agent());
        self.worker_agents
            .effective_default_agent(&raw_default, self.is_default_agent_explicit())
    }

    pub fn discover_worker_agents(
        &self,
        extra_bin: Option<&std::path::Path>,
    ) -> crate::hub::agents::WorkerAgentCatalog {
        let raw_default = self
            .default_agent
            .read()
            .map(|a| a.clone())
            .unwrap_or_else(|_| crate::config::default_agent());
        self.worker_agents
            .discover(&raw_default, self.is_default_agent_explicit(), extra_bin)
    }

    pub fn auth_ctx(&self) -> Option<Arc<crate::hub::auth::AuthCtx>> {
        self.auth_ctx.read().ok()?.clone()
    }

    /// Signal all open SSE connections to close cleanly during hub shutdown.
    pub fn signal_shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
    }

    pub fn subscribe_shutdown(&self) -> tokio::sync::watch::Receiver<bool> {
        self.shutdown_tx.subscribe()
    }

    /// Record explicit removal of `path` serialized with `refresh_lock` and
    /// evict it from the live index so a subsequent partial-discovery refresh
    /// can never resurrect a deliberately forgotten external chamber (Round 81
    /// P2-7, Round 82 P2-6, Round 83 P3-3).
    pub fn forget_indexed_chamber(&self, path: &std::path::Path) {
        let _refresh_guard = self.refresh_lock.lock().unwrap_or_else(|e| e.into_inner());
        let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        self.removed_paths
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(canonical.clone());
        if let Ok(mut idx) = self.chambers.write() {
            idx.retain(|_, entry| entry.path != canonical && entry.path != path);
        }
    }

    /// Revalidate live unarchived registry membership (and optionally active
    /// non-archived index membership) for `(path, pin, expected_gen)` —
    /// returning `Ok(true)` if eligible, `Ok(false)` if confirmed ineligible,
    /// and `Err` on transient registry/filesystem errors so recovery retries
    /// instead of permanently caching a skipped pass (Round 82 P2-7,
    /// Round 83 P2-13, Round 84 P2-14, P2-15).
    fn check_chamber_eligible_for_recovery(
        &self,
        path: &std::path::Path,
        pin: &crate::lifecycle::ChamberDirPin,
        expected_gen: &str,
        check_live_index: bool,
    ) -> anyhow::Result<bool> {
        if check_live_index && !self.is_chamber_active_with(path, pin, expected_gen) {
            return Ok(false);
        }
        crate::registry::check_chamber_membership_with_pin(
            pin,
            self.discovery_options.include_registry,
            true,
        )
    }

    /// True iff `chamber_id` resolves in the live index to an active,
    /// unarchived entry matching the retained `(path, pin.dir_id(), expected_gen)`
    /// (Round 85 P2-13).
    pub(crate) fn is_active_unarchived_chamber(
        &self,
        chamber_id: &str,
        path: &std::path::Path,
        pin: &crate::lifecycle::ChamberDirPin,
        expected_gen: &str,
    ) -> bool {
        self.resolve(chamber_id)
            .is_some_and(|(resolved_path, entry)| {
                !entry.archived
                    && resolved_path == path
                    && entry.dir_id() == pin.dir_id()
                    && entry.generation.as_deref() == Some(expected_gen)
            })
    }

    /// Return `true` iff `path` is still present in the live index, NOT
    /// archived, and still bound to the exact `(pin.dir_id(), expected_gen)`
    /// (used to retire deferred orphan-recovery retries immediately after a
    /// chamber is archived, forgotten, deleted, or reset) (Round 82 P2-7).
    fn is_chamber_active_with(
        &self,
        path: &std::path::Path,
        pin: &crate::lifecycle::ChamberDirPin,
        expected_gen: &str,
    ) -> bool {
        let Ok(idx) = self.chambers.read() else {
            return false;
        };
        idx.values().any(|entry| {
            !entry.archived
                && entry.path == path
                && entry.dir_id() == pin.dir_id()
                && entry.generation.as_deref() == Some(expected_gen)
        })
    }

    /// Refresh runtime summary fields (`has_missed_call`, `latest_missed_call`,
    /// etc.) for a single active chamber after orphan recovery, serialized with
    /// `refresh_lock` and verifying the retained `(pin.dir_id(), expected_gen)`
    /// so a concurrent full refresh or replacement chamber can never overwrite
    /// or receive an obsolete overview. Returns `Err` on transient verification
    /// or generation-read failures so callers preserve retry state rather than
    /// silently abandoning the refresh (Round 82 P2-12, Round 84 P3-4,
    /// Round 85 P3-1).
    fn refresh_entry_runtime(
        &self,
        path: &std::path::Path,
        pin: &crate::lifecycle::ChamberDirPin,
        expected_gen: &str,
    ) -> anyhow::Result<bool> {
        let _refresh_guard = self.refresh_lock.lock().unwrap_or_else(|e| e.into_inner());
        if !self.is_chamber_active_with(path, pin, expected_gen) {
            return Ok(false);
        }
        if !pin.verify_checked("before refreshing entry runtime after orphan recovery")? {
            return Ok(false);
        }
        if crate::lifecycle::chamber_generation_checked(pin.canonical_path())? != expected_gen {
            return Ok(false);
        }
        let overview = crate::chamber_status::overview(pin.canonical_path());
        let mut changed_id = None;
        if let Ok(mut idx) = self.chambers.write() {
            if let Some(entry) = idx.values_mut().find(|e| {
                !e.archived
                    && e.path == path
                    && e.dir_id() == pin.dir_id()
                    && e.generation.as_deref() == Some(expected_gen)
            }) {
                apply_overview_to_entry(entry, overview);
                changed_id = Some(entry.id.clone());
            }
        }
        if let Some(chamber_id) = changed_id {
            let _ = self.tx.send(SseEvent::StatusChange { chamber_id });
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Record global registry-domain serving ownership and freeze a
    /// whole-second truncated startup cutoff so legacy unleased claims from
    /// strictly before startup are recovered on every chamber's first
    /// activation (boot, retry, or unarchive) without ever touching
    /// same-second post-boot records (Round 80 P2-6).
    pub fn enable_legacy_orphan_recovery(&self) {
        use chrono::Timelike;
        let now = chrono::Local::now().naive_local();
        let cutoff = now.with_nanosecond(0).unwrap_or(now);
        self.enable_legacy_orphan_recovery_at(cutoff);
    }

    pub fn enable_legacy_orphan_recovery_at(&self, cutoff: chrono::NaiveDateTime) {
        use chrono::Timelike;
        let cutoff_sec = cutoff.with_nanosecond(0).unwrap_or(cutoff);
        if let Ok(mut guard) = self.legacy_recovery_cutoff.write() {
            if guard.is_none() {
                *guard = Some(cutoff_sec);
            }
        }
    }

    fn legacy_recovery_cutoff(&self) -> Option<chrono::NaiveDateTime> {
        self.legacy_recovery_cutoff.read().ok().and_then(|g| *g)
    }

    pub fn set_auth_ctx(&self, ctx: Arc<crate::hub::auth::AuthCtx>) {
        if let Ok(mut guard) = self.auth_ctx.write() {
            *guard = Some(ctx);
        }
    }

    pub fn set_pinned_config_dir_id(&self, id: crate::hub::config::PinnedConfigDirId) {
        if let Ok(mut guard) = self.pinned_config_dir_id.write() {
            *guard = Some(id);
        }
    }

    pub fn pinned_config_dir_id(&self) -> Option<crate::hub::config::PinnedConfigDirId> {
        self.pinned_config_dir_id.read().ok()?.clone()
    }

    /// Current owner credential generation fingerprint (`None` in open mode).
    pub fn owner_generation(&self) -> Option<String> {
        let ctx = self.auth_ctx.read().ok()?.clone()?;
        ctx.owner_generation()
    }

    /// Recover any `Claimed` outbound call requests stranded by a previous hub
    /// restart or crash. Invoke once at startup AFTER exclusive serving
    /// ownership is established.
    ///
    /// - Leased claims (`claim_leased == true`) are ALWAYS checked via their
    ///   kernel-enforced advisory `flock` lease so live claims (including
    ///   same-second or cross-hub claims) are NEVER reclaimed while dead-owner
    ///   orphans are recovered reliably (Round 79 P2-1, P2-2).
    /// - Legacy unleased claims (`claim_leased == false`) are recovered ONLY
    ///   when `allow_unleased_recovery` is true (global serve lock held) and
    ///   strictly before `startup_now`.
    /// - Any chamber whose initial recovery hits a transient I/O error
    ///   retains its mandatory `(pin, expected_gen)` captured BEFORE initial
    ///   recovery and retries on a capped-backoff background task (Round 78
    ///   P2-8, Round 79 P2-2, P2-3).
    pub fn recover_orphaned_call_claims(self: &Arc<Self>, allow_unleased_recovery: bool) {
        if allow_unleased_recovery {
            self.enable_legacy_orphan_recovery();
        }
        let snapshot: ChamberIndex = self
            .chambers
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let (mut had_err, recovered_targets) =
            self.recover_chambers_inner(&snapshot, Some(allow_unleased_recovery), Some(self), true);
        for (path, pin, expected_gen) in &recovered_targets {
            if let Err(err) = self.refresh_entry_runtime(path, pin, expected_gen) {
                eprintln!(
                    "[hub] failed to refresh chamber runtime after orphan recovery for {}: {err:#}",
                    path.display()
                );
                had_err = true;
            }
        }
        if had_err {
            self.last_refresh_failed
                .store(true, std::sync::atomic::Ordering::Release);
        }
    }

    /// Unified orphan-claim recovery dispatch shared by startup boot,
    /// `refresh_async` (including post-unarchive activation), and synchronous
    /// `refresh`. Uses ONE `in_flight_recovery` exclusion set across immediate
    /// AND deferred attempts, enforces fallible lock-held eligibility checks on
    /// BOTH immediate and deferred passes, keeps all blocking registry checks
    /// off Tokio async workers, and caches ONLY genuinely completed recovery
    /// passes (Round 81 P2-8, Round 82 P2-7, Round 84 P2-14, P2-15, P3-2).
    ///
    /// Returns `(had_error, recovered_targets)`.
    fn recover_chambers_inner(
        &self,
        idx: &ChamberIndex,
        allow_unleased_override: Option<bool>,
        app_arc: Option<&Arc<Self>>,
        check_live_index_immediately: bool,
    ) -> (bool, Vec<RecoveryCandidate>) {
        let candidates: Vec<RecoveryCandidate> = {
            let done = self
                .recovered_chambers
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let mut in_flight = self
                .in_flight_recovery
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            idx.values()
                .filter(|e| !e.archived)
                .filter_map(|e| {
                    let pin = e.dir_pin.clone()?;
                    let gen = e.generation.clone()?;
                    let key = (pin.dir_id(), gen.clone());
                    if done.contains(&key) || !in_flight.insert(key) {
                        return None;
                    }
                    Some((e.path.clone(), pin, gen))
                })
                .collect()
        };
        if candidates.is_empty() {
            return (false, Vec::new());
        }
        let legacy_cutoff = match allow_unleased_override {
            Some(false) => None,
            Some(true) | None => self.legacy_recovery_cutoff(),
        };
        let allow_unleased = allow_unleased_override.unwrap_or(legacy_cutoff.is_some());
        let now = chrono::Local::now().naive_local();
        let mut had_error = false;
        let mut recovered_targets = Vec::new();
        for (path, pin, expected_gen) in candidates {
            let key = (pin.dir_id(), expected_gen.clone());
            struct ReleaseInFlight<'a> {
                set: &'a Mutex<HashSet<RecoveredChamberKey>>,
                key: RecoveredChamberKey,
                armed: bool,
            }
            impl Drop for ReleaseInFlight<'_> {
                fn drop(&mut self) {
                    if self.armed {
                        self.set
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .remove(&self.key);
                    }
                }
            }
            let mut immediate_guard = ReleaseInFlight {
                set: &self.in_flight_recovery,
                key: key.clone(),
                armed: true,
            };
            let still_eligible_immediate = || {
                self.check_chamber_eligible_for_recovery(
                    &path,
                    &pin,
                    &expected_gen,
                    check_live_index_immediately,
                )
            };
            match crate::call_request::recover_orphaned_claims_checked(
                &path,
                Some(&pin),
                Some(&expected_gen),
                legacy_cutoff,
                allow_unleased,
                now,
                Some(&still_eligible_immediate),
            ) {
                Ok(outcome) => {
                    if outcome.completed {
                        self.recovered_chambers
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .insert(key);
                        if outcome.changed() {
                            recovered_targets.push((path, pin, expected_gen));
                        }
                    }
                }
                Err(err) => {
                    had_error = true;
                    eprintln!(
                        "[hub] failed to recover orphaned call claims in {} (scheduling retry): {err:#}",
                        path.display()
                    );
                    let Some(arc) = app_arc else {
                        continue;
                    };
                    let Ok(handle) = tokio::runtime::Handle::try_current() else {
                        continue;
                    };
                    immediate_guard.armed = false;
                    let app_weak = Arc::downgrade(arc);
                    handle.spawn(async move {
                        struct ClearInFlight {
                            app_weak: std::sync::Weak<AppState>,
                            key: RecoveredChamberKey,
                        }
                        impl Drop for ClearInFlight {
                            fn drop(&mut self) {
                                if let Some(app) = self.app_weak.upgrade() {
                                    app.in_flight_recovery
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner())
                                        .remove(&self.key);
                                }
                            }
                        }
                        enum DeferredRecoveryStep {
                            Retire,
                            Completed,
                            Retry {
                                err: anyhow::Error,
                                needs_runtime_refresh: bool,
                            },
                        }
                        let _clear = ClearInFlight {
                            app_weak: app_weak.clone(),
                            key: key.clone(),
                        };
                        let mut backoff = std::time::Duration::from_secs(1);
                        let mut needs_runtime_refresh = false;
                        loop {
                            tokio::time::sleep(backoff).await;
                            let Some(app) = app_weak.upgrade() else {
                                return;
                            };
                            let retry_path = path.clone();
                            let retry_pin = pin.clone();
                            let retry_gen = expected_gen.clone();
                            let retry_key = key.clone();
                            let app_for_blocking = app.clone();
                            let prior_refresh_pending = needs_runtime_refresh;
                            // Run ALL blocking registry checks, recovery, cache
                            // update, and serialized runtime refresh inside ONE
                            // `spawn_blocking` task so Tokio async workers
                            // never block on `.registry.lock` (Round 84 P3-2,
                            // P3-4, Round 85 P3-1).
                            let res = tokio::task::spawn_blocking(move || {
                                match app_for_blocking.check_chamber_eligible_for_recovery(
                                    &retry_path,
                                    &retry_pin,
                                    &retry_gen,
                                    true,
                                ) {
                                    Ok(false) => return DeferredRecoveryStep::Retire,
                                    Err(err) => {
                                        return DeferredRecoveryStep::Retry {
                                            err,
                                            needs_runtime_refresh: prior_refresh_pending,
                                        };
                                    }
                                    Ok(true) => {}
                                }
                                let retry_now = chrono::Local::now().naive_local();
                                let still_eligible = || {
                                    app_for_blocking.check_chamber_eligible_for_recovery(
                                        &retry_path,
                                        &retry_pin,
                                        &retry_gen,
                                        true,
                                    )
                                };
                                let outcome = match crate::call_request::recover_orphaned_claims_checked(
                                    &retry_path,
                                    Some(&retry_pin),
                                    Some(&retry_gen),
                                    legacy_cutoff,
                                    allow_unleased,
                                    retry_now,
                                    Some(&still_eligible),
                                ) {
                                    Ok(outcome) => outcome,
                                    Err(err) => {
                                        return DeferredRecoveryStep::Retry {
                                            err,
                                            needs_runtime_refresh: prior_refresh_pending,
                                        };
                                    }
                                };
                                if !outcome.completed {
                                    return DeferredRecoveryStep::Retire;
                                }
                                let mut refresh_pending =
                                    prior_refresh_pending || outcome.changed();
                                if refresh_pending {
                                    match app_for_blocking.refresh_entry_runtime(
                                        &retry_path,
                                        &retry_pin,
                                        &retry_gen,
                                    ) {
                                        Ok(_) => refresh_pending = false,
                                        Err(err) => {
                                            app_for_blocking.last_refresh_failed.store(
                                                true,
                                                std::sync::atomic::Ordering::Release,
                                            );
                                            return DeferredRecoveryStep::Retry {
                                                err,
                                                needs_runtime_refresh: true,
                                            };
                                        }
                                    }
                                }
                                match app_for_blocking.check_chamber_eligible_for_recovery(
                                    &retry_path,
                                    &retry_pin,
                                    &retry_gen,
                                    true,
                                ) {
                                    Ok(true) => {
                                        app_for_blocking
                                            .recovered_chambers
                                            .lock()
                                            .unwrap_or_else(|e| e.into_inner())
                                            .insert(retry_key);
                                        DeferredRecoveryStep::Completed
                                    }
                                    Ok(false) => DeferredRecoveryStep::Retire,
                                    Err(err) => DeferredRecoveryStep::Retry {
                                        err,
                                        needs_runtime_refresh: refresh_pending,
                                    },
                                }
                            })
                            .await;
                            match res {
                                Ok(DeferredRecoveryStep::Completed)
                                | Ok(DeferredRecoveryStep::Retire)
                                | Err(_) => return,
                                Ok(DeferredRecoveryStep::Retry {
                                    err: retry_err,
                                    needs_runtime_refresh: next_refresh,
                                }) => {
                                    needs_runtime_refresh = next_refresh;
                                    eprintln!(
                                        "[hub] deferred orphan claim recovery retry failed for {}: {retry_err:#}",
                                        path.display()
                                    );
                                }
                            }
                            backoff = backoff
                                .saturating_mul(2)
                                .min(std::time::Duration::from_secs(30));
                        }
                    });
                }
            }
        }
        (had_error, recovered_targets)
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

    /// Refresh the chamber index with a fresh discovery pass, returning `true`
    /// if discovery, activation recovery, or watcher installation encountered
    /// a transient error.
    pub fn refresh_checked(&self) -> bool {
        self.refresh_checked_inner(None).0
    }

    fn refresh_checked_inner(&self, app_arc: Option<&Arc<Self>>) -> (bool, Option<u64>) {
        let _refresh_guard = self.refresh_lock.lock().unwrap_or_else(|e| e.into_inner());
        let outcome = crate::hub::discovery::discover_with_options_detailed(
            &self.workspace_dir,
            self.discovery_options,
        );
        // Under `refresh_lock`, discovery is strictly serialized with
        // `forget_indexed_chamber`: clear tombstones for rediscovered paths,
        // and retire ALL tombstones after a clean authoritative discovery pass
        // so permanently deleted paths never accumulate unboundedly
        // (Round 83 P3-3).
        {
            let mut removed = self.removed_paths.lock().unwrap_or_else(|e| e.into_inner());
            if !outcome.had_error {
                removed.clear();
            } else {
                for entry in outcome.index.values() {
                    removed.remove(&entry.path);
                }
            }
        }
        let mut merged = if outcome.had_error {
            let removed = self
                .removed_paths
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let mut next = outcome.index;
            if let Ok(prev) = self.chambers.read() {
                for (id, old_entry) in prev.iter() {
                    if next.contains_key(id) || removed.contains(&old_entry.path) {
                        continue;
                    }
                    // Preserve ONLY entries whose individual discovery outcome
                    // was uncertain (or when directory listing itself failed),
                    // so explicitly forgotten external chambers are NEVER
                    // resurrected by an unrelated entry's error (Round 81 P2-7).
                    if !outcome.unknown_missing
                        && !outcome.uncertain_paths.contains(&old_entry.path)
                    {
                        continue;
                    }
                    let still_alive = old_entry
                        .dir_pin
                        .as_ref()
                        .and_then(|pin| {
                            pin.verify_checked("preserving index entry during partial discovery")
                                .ok()
                        })
                        .unwrap_or(true);
                    if still_alive {
                        next.insert(id.clone(), old_entry.clone());
                    }
                }
            }
            next
        } else {
            outcome.index
        };
        let (recovery_err, recovered_targets) =
            self.recover_chambers_inner(&merged, None, app_arc, false);
        if !recovered_targets.is_empty() {
            let recovered_set: HashSet<&PathBuf> =
                recovered_targets.iter().map(|(p, _, _)| p).collect();
            for entry in merged.values_mut() {
                if recovered_set.contains(&entry.path) {
                    apply_overview_to_entry(entry, crate::chamber_status::overview(&entry.path));
                }
            }
        }
        // After a clean authoritative discovery pass, reconcile completed
        // recovery keys against live active chamber identities (retaining any
        // in-flight keys) so keys never grow unboundedly or bleed across
        // recycled legacy directory inodes (Round 84 P3-3). Preserves the
        // `recovered_chambers -> in_flight_recovery` lock order.
        if !outcome.had_error {
            let active_keys: HashSet<RecoveredChamberKey> = merged
                .values()
                .filter(|e| !e.archived)
                .filter_map(|e| Some((e.dir_pin.as_ref()?.dir_id(), e.generation.clone()?)))
                .collect();
            let mut done = self
                .recovered_chambers
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let in_flight = self
                .in_flight_recovery
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            done.retain(|k| active_keys.contains(k) || in_flight.contains(k));
        }
        if let Ok(mut idx) = self.chambers.write() {
            *idx = merged;
        }
        let _ = self.tx.send(SseEvent::IndexChanged);
        let watcher_err = self.wire_watchers_checked();
        let had_error = outcome.had_error || recovery_err || watcher_err;
        self.last_refresh_failed
            .store(had_error, std::sync::atomic::Ordering::Release);
        if !outcome.had_error && self.discovery_options.include_registry {
            let mut cursor = self
                .last_consumed_registry_fp
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            *cursor = match outcome.registry_fingerprint {
                Some(fp) => RegistryCursor::Consumed(fp),
                None => RegistryCursor::Invalidated,
            };
        }
        (had_error, outcome.registry_fingerprint)
    }

    /// Overwrite the chamber index with a fresh discovery pass.
    pub fn refresh(&self) {
        let _ = self.refresh_checked();
    }

    /// Execute the full serialized discovery + index update + activation
    /// recovery (with background retry scheduling) + watcher reconciliation
    /// pass on Tokio's blocking pool (Round 79 P2-13, Round 81 P2-8). Returns
    /// `true` if discovery, recovery, or watcher installation hit an error.
    pub async fn refresh_async(self: &Arc<Self>) -> bool {
        let app = Arc::clone(self);
        tokio::task::spawn_blocking(move || app.refresh_checked_inner(Some(&app)).0)
            .await
            .unwrap_or(false)
    }

    /// Re-run watcher reconciliation against the current chamber index on
    /// Tokio's blocking pool (called after dropping a watcher suppression
    /// guard so surviving chambers are never left permanently unwatched)
    /// (Round 79 P2-4).
    pub async fn reconcile_watchers_async(self: &Arc<Self>) {
        let app = Arc::clone(self);
        let _ = tokio::task::spawn_blocking(move || {
            let _refresh_guard = app.refresh_lock.lock().unwrap_or_else(|e| e.into_inner());
            if app.wire_watchers_checked() {
                app.last_refresh_failed
                    .store(true, std::sync::atomic::Ordering::Release);
            }
        })
        .await;
    }

    /// Detect external lifecycle changes (e.g. `cryo clean`, `cryo reset`, or
    /// another hub resetting/replacing a chamber) OR a missing watcher on an
    /// active unsuppressed chamber whose replacement installation previously
    /// failed (Round 80 P2-7, Round 81 P2-9).
    fn any_indexed_chamber_lifecycle_drifted(&self) -> bool {
        let entries: Vec<ChamberEntry> = {
            let Ok(idx) = self.chambers.read() else {
                return false;
            };
            idx.values().filter(|e| !e.archived).cloned().collect()
        };
        let watchers_active = self
            .watchers_wired
            .load(std::sync::atomic::Ordering::Acquire);
        for entry in entries {
            let Some(ref pin) = entry.dir_pin else {
                return true;
            };
            if !pin
                .verify_checked("polling chamber lifecycle drift")
                .unwrap_or(false)
            {
                return true;
            }
            let live_gen = crate::lifecycle::chamber_generation_checked(pin.canonical_path()).ok();
            if live_gen != entry.generation {
                return true;
            }
            match self.watchers.watched_identity(&entry.path) {
                Some(watched) => {
                    let (live_inbox, live_outbox) =
                        crate::hub::watchers::mailbox_dir_ids_in_pin(pin);
                    if watched.dir_id != pin.dir_id()
                        || watched.generation != live_gen.unwrap_or_default()
                        || watched.inbox_id != live_inbox
                        || watched.outbox_id != live_outbox
                    {
                        return true;
                    }
                }
                None if watchers_active && !self.watchers.is_suppressed(&entry.path) => {
                    return true;
                }
                None => {}
            }
        }
        false
    }

    /// One pass of the registry and external-lifecycle staleness check:
    /// refreshes whenever the registry fingerprint changed, a previous refresh
    /// failed (even if the fingerprint is unchanged), or an indexed chamber's
    /// generation / mailbox directories / watcher drifted. Advances `*last`
    /// strictly to the lock-held post-repair fingerprint actually consumed by
    /// discovery so chambers registered concurrently right after discovery
    /// unlock are NEVER skipped (Round 80 P2-5, P2-7, Round 81 P2-6).
    pub fn registry_poll_once(&self, last: &mut u64) {
        self.registry_poll_once_inner(last, None);
    }

    fn registry_poll_once_inner(&self, last: &mut u64, app_arc: Option<&Arc<Self>>) {
        let cursor = *self
            .last_consumed_registry_fp
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (fingerprint, registry_changed) = if self.discovery_options.include_registry {
            let live_fp = crate::registry::fingerprint_checked();
            let changed = match (cursor, live_fp) {
                (_, None) | (RegistryCursor::Invalidated, _) => true,
                (RegistryCursor::Consumed(consumed), Some(live)) => live != consumed,
                (RegistryCursor::Unseeded, Some(live)) => live != *last,
            };
            (live_fp, changed)
        } else {
            (Some(*last), false)
        };
        let retry_needed = self
            .last_refresh_failed
            .load(std::sync::atomic::Ordering::Acquire);
        let lifecycle_drifted = self.any_indexed_chamber_lifecycle_drifted();
        if registry_changed || retry_needed || lifecycle_drifted {
            let (had_error, consumed_fp) = self.refresh_checked_inner(app_arc);
            if !had_error {
                if let Some(fp) = consumed_fp {
                    *last = fp;
                }
            }
        } else if let Some(fp) = fingerprint {
            *last = fp;
        }
    }

    /// Follow registry changes made by other processes (a terminal `cryo
    /// start` writes its own registry entry) so the console learns about new
    /// chambers on its own instead of needing Settings → Refresh chambers.
    /// Uses the authoritative `last_consumed_registry_fp` cursor shared across
    /// manual refreshes and background polling (Round 81 P2-6, Round 82 P2-5).
    #[cfg(not(test))]
    pub fn spawn_registry_watch(self: &Arc<Self>) {
        if !self.discovery_options.include_registry {
            return;
        }
        let app = Arc::downgrade(self);
        let initial_fp = match *self
            .last_consumed_registry_fp
            .lock()
            .unwrap_or_else(|e| e.into_inner())
        {
            RegistryCursor::Consumed(fp) => fp,
            RegistryCursor::Unseeded | RegistryCursor::Invalidated => {
                crate::registry::fingerprint()
            }
        };
        std::thread::spawn(move || {
            let mut last = initial_fp;
            loop {
                std::thread::sleep(std::time::Duration::from_secs(1));
                let Some(app) = app.upgrade() else {
                    return;
                };
                app.registry_poll_once_inner(&mut last, Some(&app));
            }
        });
    }

    /// Tests drive `registry_poll_once` directly; no background threads from
    /// route/state tests.
    #[cfg(test)]
    pub fn spawn_registry_watch(self: &Arc<Self>) {}

    /// Shared real watcher reconciliation implementation returning `true` if
    /// any active unsuppressed chamber failed to install a watcher (Round 81
    /// P2-9, Section 6 DRY).
    fn wire_watchers_inner(&self) -> bool {
        self.watchers_wired
            .store(true, std::sync::atomic::Ordering::Release);
        let (paths, entries): (BTreeSet<PathBuf>, Vec<(String, String, PathBuf)>) = {
            let idx = self.chambers.read().unwrap_or_else(|e| e.into_inner());
            watcher_targets(&idx)
        };
        let mut had_err = false;
        for (id, name, path) in entries {
            if !self.watchers.ensure_watching_named_with_policy(
                id,
                name,
                &path,
                self.tx.clone(),
                self.discovery_options.include_registry,
            ) {
                had_err = true;
            }
        }
        self.watchers.retain(&paths);
        had_err
    }

    #[cfg(test)]
    fn wire_watchers_checked(&self) -> bool {
        // Unit tests exercise WatcherRegistry directly unless they explicitly
        // enable real OS watchers via `wire_watchers_real_for_test`.
        if self
            .watchers_wired
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return self.wire_watchers_inner();
        }
        false
    }

    #[cfg(not(test))]
    fn wire_watchers_checked(&self) -> bool {
        self.wire_watchers_inner()
    }

    /// Synchronise the watcher registry with the current chamber index:
    /// start watchers for any new chambers and stop watchers for removed ones.
    pub fn wire_watchers(&self) {
        let _ = self.wire_watchers_checked();
    }

    #[cfg(test)]
    pub(crate) fn wire_watchers_real_for_test(&self) -> bool {
        let err = self.wire_watchers_inner();
        if err {
            self.last_refresh_failed
                .store(true, std::sync::atomic::Ordering::Release);
        }
        err
    }
}

#[cfg(test)]
#[path = "../unit_tests/hub/state.rs"]
mod tests;
