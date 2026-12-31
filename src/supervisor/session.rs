//! Demand-driven per-chamber async execution runtime (`ChamberRuntime`).
//!
//! Each running chamber owns one isolated `tokio::spawn` task running this loop:
//! - Sleeps asynchronously via `tokio::select!` until the earliest pending TODO
//!   `due_at`, call-request expiry, inbox retry wake, bounded wall-clock recheck,
//!   `Notify` wake signal, or stop signal — zero filesystem polling for internal state.
//! - Enforces all Four Chamber Invariants atomically against SQLite (`Db`) via
//!   `Db::run_blocking` so Tokio workers never stall on synchronous I/O.
//! - Handles `cryo-agent` IPC calls over per-session channels, including
//!   delivery-acknowledged linger reply windows woken instantaneously on inbox commit.

use std::collections::{HashMap, HashSet};
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use chrono::{Local, NaiveDateTime};
use tokio::sync::{mpsc, oneshot, watch, Notify};

use crate::agent::{
    build_v2_prompt, build_v2_tokio_command, V2PromptConfig, MAX_INSTRUCTIONS_BYTES,
};
use crate::call_request::{is_in_quiet_hours, CallRequestStatus, CallUrgency};
use crate::db::chambers::{ChamberRecord, ChamberStatus};
use crate::db::messages::{normalize_since_timestamp, MessageDirection, NewMessage};
use crate::db::sessions::{SessionRecord, SessionStatus, TriggerKind};
use crate::db::todos::format_todos_for_prompt;
use crate::db::{Db, DbError, DB_TIMESTAMP_FMT};
use crate::hub::voice::config::OutboundCallConfig;
use crate::process::{is_process_group_alive, send_signal_group};
use crate::socket::{DialogFilter, Request, Response, IPC_PROTOCOL_VERSION};

use super::events::{EventBus, HubEvent};
use super::format::{
    crash_fallback_text, delayed_wake_notice, format_claimed_receive, format_dialog_transcript,
    format_todos_full, session_prompt_notice, silent_hibernate_fallback_text,
    unanswered_call_notice_body, HIBERNATE_LINGER_INBOX_RESPONSE,
    HIBERNATE_LINGER_TODO_DUE_RESPONSE,
};
use super::proc_id::{
    capture_process_identity, clear_session_process_identity, save_session_process_identity,
};
use super::tokens::{ActiveSessionEntry, SessionIpcCall, SessionIpcReply, SessionTokenRegistry};
use super::watch::{
    format_wake_sources, ExternalWakeBatch, ExternalWatchHandle, PendingExternalSources,
};

/// Default reply window (5 min) when `hibernate` omits `--linger`.
pub const DEFAULT_LINGER_SECS: u64 = 300;
/// Maximum agent-requested reply window (24h).
pub const MAX_LINGER_SECS: u64 = 86_400;
/// Maximum monotonic sleep before re-evaluating wall-clock schedules (protects
/// against DST transitions, NTP jumps, and host suspend/resume drift).
const MAX_SCHEDULE_RECHECK: Duration = Duration::from_secs(60);
/// Retry interval when an unanswered-call inbox notice fails transiently.
const CALL_NOTIFY_RETRY_DELAY: Duration = Duration::from_secs(5);
/// Maximum exponential backoff cap (minutes) when unread inbox mail remains
/// after repeated unsuccessful sessions.
const INBOX_RETRY_CAP_MINUTES: i64 = 60;

/// Controls how `cryo-agent call` resolves outbound voice guardrails.
#[derive(Clone, Debug, Default)]
pub enum OutboundCallPolicy {
    /// Load `~/.config/cryo/cryohub-voice.toml` dynamically on each request.
    #[default]
    HostVoiceConfig,
    /// Deterministic test override (avoids touching user config files).
    Static(Option<OutboundCallConfig>),
}

/// Runtime tuning knobs (production defaults match Cryochamber's invariants;
/// tests override retry delays and thresholds for fast deterministic runs).
#[derive(Clone, Debug)]
pub struct SupervisorConfig {
    pub max_agent_retries: usize,
    pub retry_base_delay: Duration,
    pub retry_max_delay: Duration,
    pub quick_exit_threshold: Duration,
    pub outbound_calls: OutboundCallPolicy,
    /// Host worker agent profiles (`~/.config/cryo/cryohub-agents.toml`) used
    /// to resolve named profile IDs into commands and server-side env secrets.
    pub worker_agents: Arc<crate::hub::agents::WorkerAgentHub>,
    /// Optional directory prepended to spawned worker `PATH` (used by tests so
    /// parallel in-process suites resolve `cryo-agent`/`cryo-mock` without
    /// mutating the global `PATH` environment variable).
    pub extra_bin_dir: Option<PathBuf>,
}

impl Default for SupervisorConfig {
    fn default() -> Self {
        Self {
            max_agent_retries: 10,
            retry_base_delay: Duration::from_secs(1),
            retry_max_delay: Duration::from_secs(512),
            quick_exit_threshold: Duration::from_secs(5),
            outbound_calls: OutboundCallPolicy::HostVoiceConfig,
            worker_agents: Arc::new(crate::hub::agents::WorkerAgentHub::new()),
            extra_bin_dir: None,
        }
    }
}

impl SupervisorConfig {
    fn retry_backoff(&self, retry_number: usize) -> Duration {
        let shift = retry_number.saturating_sub(1).min(20) as u32;
        let factor = 1_u32.checked_shl(shift).unwrap_or(u32::MAX);
        self.retry_base_delay
            .saturating_mul(factor)
            .min(self.retry_max_delay)
    }

    fn watch_retry_backoff(&self, consecutive_failures: u32) -> Duration {
        let base = if self.retry_base_delay.is_zero() {
            Duration::from_millis(200)
        } else {
            self.retry_base_delay
        };
        let shift = consecutive_failures.saturating_sub(1).min(20);
        let factor = 1_u32.checked_shl(shift).unwrap_or(u32::MAX);
        base.saturating_mul(factor)
            .min(self.retry_max_delay.max(base))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum HibernateOutcome {
    PlanComplete,
    Hibernate,
    ReportedFailure { exit_code: u8 },
}

enum AttemptOutcome {
    CleanComplete {
        exit_code: Option<i32>,
        summary: Option<String>,
    },
    CleanHibernate {
        exit_code: Option<i32>,
        summary: Option<String>,
    },
    RetryableCrash,
    TerminalCrash {
        status: SessionStatus,
        exit_code: Option<i32>,
        summary: Option<String>,
        reason: String,
    },
}

enum UnparkKind {
    Disconnect,
    TodoDue,
    Expired,
}

struct ParkedHibernate {
    reply_tx: oneshot::Sender<SessionIpcReply>,
    window_deadline: Instant,
    parked_since: Instant,
}

struct AttemptState {
    deadline: Option<Instant>,
    timeout_secs: u64,
    hibernate_outcome: Option<HibernateOutcome>,
    hibernate_summary: Option<String>,
    parked: Option<ParkedHibernate>,
    /// Newly claimed message IDs mapped to their conversation thread_id so
    /// `dialog` reports omission counts scoped to the displayed conversation.
    session_claimed: Vec<(String, Option<String>)>,
    claimed_any_inbox: bool,
    call_notify_retry_at: Option<Instant>,
}

impl AttemptState {
    fn new(spawn_time: Instant, timeout_secs: u64) -> Self {
        let deadline = if timeout_secs > 0 {
            spawn_time.checked_add(Duration::from_secs(timeout_secs))
        } else {
            None
        };
        Self {
            deadline,
            timeout_secs,
            hibernate_outcome: None,
            hibernate_summary: None,
            parked: None,
            session_claimed: Vec::new(),
            claimed_any_inbox: false,
            call_notify_retry_at: None,
        }
    }

    fn pause_budget_by(&mut self, elapsed: Duration) {
        if let Some(d) = self.deadline {
            self.deadline = d.checked_add(elapsed);
        }
    }

    fn reset_work_budget(&mut self) {
        self.deadline = if self.timeout_secs > 0 {
            Instant::now().checked_add(Duration::from_secs(self.timeout_secs))
        } else {
            None
        };
    }

    fn record_claimed(&mut self, ids: impl IntoIterator<Item = (String, Option<String>)>) {
        self.claimed_any_inbox = true;
        for pair in ids {
            if !self.session_claimed.iter().any(|(id, _)| id == &pair.0) {
                self.session_claimed.push(pair);
            }
        }
    }

    fn scoped_claimed_ids(&self, thread_filter: Option<&str>) -> HashSet<String> {
        self.session_claimed
            .iter()
            .filter(|(_, tid)| match thread_filter {
                Some(target) => tid.as_deref() == Some(target),
                None => true,
            })
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Translate an accepted hibernate (or lack thereof) into an [`AttemptOutcome`]
    /// for shutdown, timeout, or worker termination.
    fn resolve_termination(
        &mut self,
        exit_code: Option<i32>,
        default_status: SessionStatus,
        default_summary: Option<String>,
        default_reason: String,
    ) -> AttemptOutcome {
        match self.hibernate_outcome.take() {
            Some(HibernateOutcome::PlanComplete) => AttemptOutcome::CleanComplete {
                exit_code,
                summary: self.hibernate_summary.take(),
            },
            Some(HibernateOutcome::Hibernate) => AttemptOutcome::CleanHibernate {
                exit_code,
                summary: self.hibernate_summary.take(),
            },
            Some(HibernateOutcome::ReportedFailure { exit_code: rep }) => {
                AttemptOutcome::TerminalCrash {
                    status: SessionStatus::Crashed,
                    exit_code: Some(i32::from(rep)),
                    summary: self.hibernate_summary.take(),
                    reason: "agent exited with failure report".into(),
                }
            }
            None => AttemptOutcome::TerminalCrash {
                status: default_status,
                exit_code,
                summary: default_summary,
                reason: default_reason,
            },
        }
    }
}

/// RAII safety net: if the session future is dropped unexpectedly, kill its
/// process group so worker subprocesses can never leak.
struct ChildPgidGuard {
    pgid: Option<u32>,
}

impl ChildPgidGuard {
    fn new(pgid: u32) -> Self {
        Self { pgid: Some(pgid) }
    }

    fn disarm(&mut self) {
        self.pgid = None;
    }
}

impl Drop for ChildPgidGuard {
    fn drop(&mut self) {
        if let Some(pgid) = self.pgid.take() {
            if is_process_group_alive(pgid) {
                send_signal_group(pgid, libc::SIGKILL);
            }
        }
    }
}

/// Shared execution context passed into each spawned `ChamberRuntime`.
pub(super) struct ChamberRuntime {
    pub(super) chamber_id: String,
    pub(super) db: Arc<Db>,
    pub(super) hub_sock_path: PathBuf,
    pub(super) events: EventBus,
    pub(super) session_tokens: SessionTokenRegistry,
    pub(super) config: SupervisorConfig,
    pub(super) wake_notify: Arc<Notify>,
    pub(super) shutdown_rx: watch::Receiver<bool>,
    pub(super) kick_on_start: bool,
    pub(super) ready_tx: Option<oneshot::Sender<()>>,
}

impl ChamberRuntime {
    pub(super) async fn run(mut self) {
        let initial_chamber = match self.load_chamber().await {
            Ok(Some(c)) => c,
            Ok(None) => {
                let _ = self.ready_tx.take().map(|tx| tx.send(()));
                return;
            }
            Err(err) => {
                eprintln!(
                    "Supervisor[{}]: failed loading chamber: {err}",
                    self.chamber_id
                );
                let _ = self.ready_tx.take().map(|tx| tx.send(()));
                return;
            }
        };

        let external_sources: Arc<Mutex<PendingExternalSources>> =
            Arc::new(Mutex::new(PendingExternalSources::default()));
        let mut watch_dirs_snapshot = initial_chamber.watch_dirs.clone();
        let (mut external_watcher, mut watcher_degraded) = ExternalWatchHandle::start(
            &initial_chamber.dir_path,
            &watch_dirs_snapshot,
            Arc::clone(&external_sources),
            Arc::clone(&self.wake_notify),
        );

        // Signal readiness ONLY AFTER external watchers are armed so files
        // dropped immediately after `start_chamber()` returns are never missed.
        if let Some(tx) = self.ready_tx.take() {
            let _ = tx.send(());
        }

        let mut previous_session_crashed = false;
        let mut consecutive_inbox_failures: u32 = 0;
        let mut inbox_retry_wake: Option<NaiveDateTime> = None;
        let mut failed_inbox_watermark: Option<i64> = None;
        let mut consecutive_watch_failures: u32 = 0;
        let mut watch_retry_at: Option<Instant> = None;

        // Sweep any overdue outbound calls right at startup so missed calls
        // immediately queue an inbox notice.
        let _ = sweep_chamber_calls(&self.db, &self.events, &self.chamber_id, local_now()).await;

        let mut pending_trigger = self.initial_trigger().await;

        loop {
            if *self.shutdown_rx.borrow() {
                break;
            }

            // Refresh external watch_dirs if settings changed or watcher was degraded.
            match self.load_chamber().await {
                Ok(Some(fresh)) => {
                    if fresh.status != ChamberStatus::Running {
                        break;
                    }
                    if fresh.watch_dirs != watch_dirs_snapshot || watcher_degraded {
                        watch_dirs_snapshot = fresh.watch_dirs.clone();
                        let (handle, degraded) = ExternalWatchHandle::start(
                            &fresh.dir_path,
                            &watch_dirs_snapshot,
                            Arc::clone(&external_sources),
                            Arc::clone(&self.wake_notify),
                        );
                        external_watcher = handle;
                        watcher_degraded = degraded;
                    }
                }
                Ok(None) => break,
                Err(err) => {
                    eprintln!(
                        "Supervisor[{}]: transient DB error reloading chamber: {err}",
                        self.chamber_id
                    );
                    tokio::select! {
                        _ = wait_for_shutdown(&mut self.shutdown_rx) => break,
                        _ = tokio::time::sleep(Duration::from_secs(2)) => continue,
                    }
                }
            }
            let _ = &external_watcher;

            if let Some((trigger, scheduled_due, wake_batch)) = pending_trigger.take() {
                match self
                    .run_one_session(
                        trigger,
                        scheduled_due,
                        &wake_batch,
                        &external_sources,
                        previous_session_crashed,
                    )
                    .await
                {
                    Ok(SessionRunDisposition::SkippedNoDemand) => {
                        // Demand-driven scheduled wake found no due TODO and empty inbox.
                    }
                    Ok(SessionRunDisposition::PlanComplete) => {
                        self.events.emit(HubEvent::ChamberStatusChanged {
                            chamber_id: self.chamber_id.clone(),
                            status: ChamberStatus::Stopped,
                            agent_running: false,
                        });
                        self.events.emit(HubEvent::ChamberIndexChanged);
                        break;
                    }
                    Ok(SessionRunDisposition::Cancelled) => {
                        break;
                    }
                    Ok(SessionRunDisposition::CleanHibernate) => {
                        previous_session_crashed = false;
                        consecutive_inbox_failures = 0;
                        inbox_retry_wake = None;
                        failed_inbox_watermark = None;
                        consecutive_watch_failures = 0;
                        watch_retry_at = None;
                    }
                    Ok(SessionRunDisposition::Crashed) => {
                        previous_session_crashed = true;
                        let latest_rowid = self.latest_pending_inbox_rowid().await.ok().flatten();
                        if let Some(rowid) = latest_rowid {
                            consecutive_inbox_failures =
                                consecutive_inbox_failures.saturating_add(1);
                            let delay_min = inbox_retry_delay_minutes(consecutive_inbox_failures);
                            inbox_retry_wake = local_now()
                                .checked_add_signed(chrono::TimeDelta::minutes(delay_min));
                            failed_inbox_watermark = Some(rowid);
                        } else {
                            consecutive_inbox_failures = 0;
                            inbox_retry_wake = None;
                            failed_inbox_watermark = None;
                        }
                        let has_pending_watch = external_sources
                            .lock()
                            .unwrap_or_else(|poison| poison.into_inner())
                            .has_pending();
                        if has_pending_watch {
                            consecutive_watch_failures =
                                consecutive_watch_failures.saturating_add(1);
                            let delay = self.config.watch_retry_backoff(consecutive_watch_failures);
                            watch_retry_at = Some(Instant::now() + delay);
                        } else {
                            consecutive_watch_failures = 0;
                            watch_retry_at = None;
                        }
                    }
                    Err(err) => {
                        eprintln!("Supervisor[{}]: session error: {err:#}", self.chamber_id);
                        previous_session_crashed = true;
                        tokio::select! {
                            _ = wait_for_shutdown(&mut self.shutdown_rx) => break,
                            _ = tokio::time::sleep(Duration::from_secs(2)) => {}
                        }
                    }
                }

                if *self.shutdown_rx.borrow() {
                    break;
                }
            }

            // Sweep overdue calls and evaluate centralized wake demand BEFORE sleeping.
            let now = local_now();
            let sweep = sweep_chamber_calls(&self.db, &self.events, &self.chamber_id, now).await;
            let call_notify_retry_at = if sweep.notify_failed {
                Some(Instant::now() + CALL_NOTIFY_RETRY_DELAY)
            } else {
                None
            };

            if let Some(trig) = self
                .evaluate_idle_demand(
                    &external_sources,
                    &mut watch_retry_at,
                    &mut inbox_retry_wake,
                    &mut failed_inbox_watermark,
                    now,
                )
                .await
            {
                pending_trigger = Some(trig);
                continue;
            }

            // Compute next bounded sleep deadline (capped at MAX_SCHEDULE_RECHECK so
            // wall-clock/DST shifts or suspend/resume are always noticed promptly).
            let next_todo_due = next_due_datetime(&self.db, &self.chamber_id).await;
            let next_call_exp = next_call_expiry_datetime(&self.db, &self.chamber_id).await;
            let earliest_wall = [next_todo_due, inbox_retry_wake, next_call_exp]
                .into_iter()
                .flatten()
                .min();

            let mut sleep_dur = match earliest_wall {
                Some(target) => (target - now)
                    .to_std()
                    .unwrap_or(Duration::ZERO)
                    .min(MAX_SCHEDULE_RECHECK),
                None => MAX_SCHEDULE_RECHECK,
            };
            if let Some(retry_inst) = watch_retry_at {
                sleep_dur = sleep_dur.min(retry_inst.saturating_duration_since(Instant::now()));
            }
            if let Some(retry_inst) = call_notify_retry_at {
                sleep_dur = sleep_dur.min(retry_inst.saturating_duration_since(Instant::now()));
            }
            if watcher_degraded {
                sleep_dur = sleep_dur.min(Duration::from_secs(5));
            }

            tokio::select! {
                _ = wait_for_shutdown(&mut self.shutdown_rx) => {
                    break;
                }
                _ = self.wake_notify.notified() => {}
                _ = tokio::time::sleep(sleep_dur) => {}
            }
        }
    }

    async fn load_chamber(&self) -> Result<Option<ChamberRecord>, DbError> {
        let cid = self.chamber_id.clone();
        self.db.run_blocking(move |db| db.get_chamber(&cid)).await
    }

    async fn latest_pending_inbox_rowid(&self) -> Result<Option<i64>, DbError> {
        let cid = self.chamber_id.clone();
        self.db
            .run_blocking(move |db| db.latest_pending_inbox_rowid(&cid))
            .await
    }

    async fn initial_trigger(
        &self,
    ) -> Option<(TriggerKind, Option<NaiveDateTime>, ExternalWakeBatch)> {
        let cid = self.chamber_id.clone();
        let (has_inbox, has_prior_session, next_due) = match self
            .db
            .run_blocking(move |db| {
                let inbox = db.has_pending_inbox(&cid)?;
                let prior = db.latest_session(&cid)?.is_some();
                let due = db.next_due_at(&cid)?;
                Ok((inbox, prior, due))
            })
            .await
        {
            Ok(v) => v,
            Err(_) => return None,
        };

        if has_inbox {
            return Some((TriggerKind::Inbox, None, ExternalWakeBatch::default()));
        }
        if !has_prior_session {
            return Some((TriggerKind::Bootstrap, None, ExternalWakeBatch::default()));
        }
        if self.kick_on_start {
            return Some((TriggerKind::Manual, None, ExternalWakeBatch::default()));
        }
        let now = local_now();
        if let Some(due) = next_due.as_deref().and_then(parse_db_timestamp) {
            if now >= due {
                return Some((TriggerKind::Todo, Some(due), ExternalWakeBatch::default()));
            }
        }
        None
    }

    /// Centralized idle demand check used after both session completion and
    /// `wake_notify` / timer wakeups. Respects `inbox_retry_wake` unless a
    /// genuinely newer inbound message arrived (`max_rowid > failed_watermark`).
    async fn evaluate_idle_demand(
        &self,
        external_sources: &Arc<Mutex<PendingExternalSources>>,
        watch_retry_at: &mut Option<Instant>,
        inbox_retry_wake: &mut Option<NaiveDateTime>,
        failed_inbox_watermark: &mut Option<i64>,
        now: NaiveDateTime,
    ) -> Option<(TriggerKind, Option<NaiveDateTime>, ExternalWakeBatch)> {
        let watch_ready = watch_retry_at.is_none_or(|retry_at| Instant::now() >= retry_at);
        if watch_ready {
            let ext_batch = drain_external_sources(external_sources);
            if !ext_batch.is_empty() {
                *watch_retry_at = None;
                return Some((TriggerKind::WatchDir, None, ext_batch));
            }
            *watch_retry_at = None;
        }

        let latest_rowid = self.latest_pending_inbox_rowid().await.ok().flatten();
        if let Some(max_rowid) = latest_rowid {
            let new_mail_arrived = failed_inbox_watermark.is_none_or(|wm| max_rowid > wm);
            let backoff_elapsed = inbox_retry_wake.is_none_or(|retry_at| now >= retry_at);
            if new_mail_arrived || backoff_elapsed {
                *inbox_retry_wake = None;
                *failed_inbox_watermark = None;
                return Some((TriggerKind::Inbox, None, ExternalWakeBatch::default()));
            }
        } else {
            *inbox_retry_wake = None;
            *failed_inbox_watermark = None;
        }

        if let Some(due) = next_due_datetime(&self.db, &self.chamber_id).await {
            if now >= due {
                return Some((TriggerKind::Todo, Some(due), ExternalWakeBatch::default()));
            }
        }

        None
    }

    async fn run_one_session(
        &mut self,
        trigger: TriggerKind,
        scheduled_due: Option<NaiveDateTime>,
        wake_batch: &ExternalWakeBatch,
        external_sources: &Arc<Mutex<PendingExternalSources>>,
        previous_session_crashed: bool,
    ) -> Result<SessionRunDisposition> {
        let now = local_now();
        let cid = self.chamber_id.clone();
        let require_demand = trigger == TriggerKind::Todo;

        // Atomic demand check + session allocation + due TODO claim in ONE tx (P1-2).
        let started = self
            .db
            .run_blocking(move |db| {
                db.start_session_and_claim_todos(&cid, trigger, now, require_demand)
            })
            .await
            .map_err(anyhow::Error::new)?;

        let Some((session, claimed_todos)) = started else {
            return Ok(SessionRunDisposition::SkippedNoDemand);
        };

        self.events.emit(HubEvent::SessionChanged {
            chamber_id: self.chamber_id.clone(),
            session_id: session.id,
            session_num: session.session_num,
            status: SessionStatus::Running,
        });
        self.events.emit(HubEvent::ChamberStatusChanged {
            chamber_id: self.chamber_id.clone(),
            status: ChamberStatus::Running,
            agent_running: true,
        });
        if !claimed_todos.is_empty() {
            self.events.emit(HubEvent::TodosChanged {
                chamber_id: self.chamber_id.clone(),
            });
        }

        let delayed = delayed_wake_notice(trigger == TriggerKind::Todo, scheduled_due, now);
        let prompt_notice = session_prompt_notice(delayed.as_deref(), previous_session_crashed);

        let mut retries_used = 0usize;
        let final_attempt = loop {
            let chamber = match self.load_chamber().await {
                Ok(Some(c)) => c,
                Ok(None) => {
                    break AttemptOutcome::TerminalCrash {
                        status: SessionStatus::Cancelled,
                        exit_code: None,
                        summary: Some("Chamber removed during session".into()),
                        reason: "chamber removed during session".into(),
                    };
                }
                Err(err) => {
                    break AttemptOutcome::TerminalCrash {
                        status: SessionStatus::Crashed,
                        exit_code: None,
                        summary: Some(format!("Failed reading chamber record: {err}")),
                        reason: "supervisor error loading chamber".into(),
                    };
                }
            };

            let retry_remaining = retries_used < self.config.max_agent_retries;
            let attempt = self
                .run_single_attempt(
                    &chamber,
                    &session,
                    prompt_notice.as_deref(),
                    wake_batch,
                    retry_remaining,
                )
                .await;

            // Always clear recorded process identity when an attempt ends so
            // retry backoff never retains an exited PGID (P1-1).
            let sid = session.id;
            let _ = self
                .db
                .run_blocking(move |db| {
                    clear_session_process_identity(db, sid);
                    Ok(())
                })
                .await;

            match attempt {
                AttemptOutcome::RetryableCrash if retry_remaining => {
                    retries_used += 1;
                    let delay = self.config.retry_backoff(retries_used);
                    eprintln!(
                        "Supervisor[{}]: retryable failure on session #{}; retrying in {:?} ({}/{})",
                        self.chamber_id,
                        session.session_num,
                        delay,
                        retries_used,
                        self.config.max_agent_retries
                    );
                    let cancelled = tokio::select! {
                        _ = wait_for_shutdown(&mut self.shutdown_rx) => true,
                        _ = tokio::time::sleep(delay) => false,
                    };
                    if cancelled {
                        break AttemptOutcome::TerminalCrash {
                            status: SessionStatus::Cancelled,
                            exit_code: None,
                            summary: Some("Chamber stopped during retry backoff".into()),
                            reason: "agent crashed and chamber stopped before retry completed"
                                .into(),
                        };
                    }
                }
                AttemptOutcome::RetryableCrash => {
                    break AttemptOutcome::TerminalCrash {
                        status: SessionStatus::Crashed,
                        exit_code: None,
                        summary: Some("Agent exited repeatedly without hibernating".into()),
                        reason: "agent crashed after exhausting retries".into(),
                    };
                }
                other => break other,
            }
        };

        // If the session crashed before the worker even started on an external
        // watch wake, preserve the undelivered wake hints for later inspection.
        if matches!(final_attempt, AttemptOutcome::TerminalCrash { .. })
            && !wake_batch.is_empty()
            && !self
                .db
                .run_blocking({
                    let sid = session.id;
                    move |db| db.session_sent_outbox(sid)
                })
                .await
                .unwrap_or(false)
        {
            let mut guard = external_sources
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            guard.requeue(wake_batch.clone());
        }

        self.finalize_session(&session, final_attempt).await
    }

    async fn run_single_attempt(
        &mut self,
        chamber: &ChamberRecord,
        session: &SessionRecord,
        prompt_notice: Option<&str>,
        wake_batch: &ExternalWakeBatch,
        retry_remaining: bool,
    ) -> AttemptOutcome {
        // Propagate authoritative DB reads for prompt construction so a DB error
        // never yields a blank TODO list that gets falsely marked complete (P1-4).
        let cid = self.chamber_id.clone();
        let (todos, inbox_waiting) = match self
            .db
            .run_blocking(move |db| {
                let todos = db.list_todos(&cid)?;
                let inbox = db.has_pending_inbox(&cid)?;
                Ok((todos, inbox))
            })
            .await
        {
            Ok(pair) => pair,
            Err(err) => {
                return AttemptOutcome::TerminalCrash {
                    status: SessionStatus::Crashed,
                    exit_code: None,
                    summary: Some(format!("Failed loading prompt state: {err}")),
                    reason: "failed loading TODO/inbox prompt state".into(),
                };
            }
        };

        let dir_for_fs = chamber.dir_path.clone();
        let session_num = session.session_num;
        let (instructions, agent_log_res) = tokio::task::spawn_blocking(move || {
            let instr = read_optional_instructions(&dir_for_fs);
            let log = open_agent_log(&dir_for_fs, session_num);
            (instr, log)
        })
        .await
        .unwrap_or_else(|e| (None, Err(anyhow::anyhow!("blocking FS task panicked: {e}"))));

        let agent_log = match agent_log_res {
            Ok(f) => f,
            Err(err) => {
                return AttemptOutcome::TerminalCrash {
                    status: SessionStatus::Crashed,
                    exit_code: None,
                    summary: Some(format!("Failed opening agent.log: {err:#}")),
                    reason: "failed opening agent log".into(),
                };
            }
        };

        let todo_display = format_todos_for_prompt(&todos);
        let formatted_sources = format_wake_sources(&chamber.dir_path, &wake_batch.paths);
        let project_dirs: Vec<PathBuf> = chamber
            .project_dirs
            .iter()
            .filter(|p| p.is_absolute())
            .cloned()
            .collect();

        let prompt = build_v2_prompt(&V2PromptConfig {
            session_number: session.session_num,
            instructions,
            delayed_wake: prompt_notice.map(str::to_string),
            todo_list: todo_display,
            inbox_waiting,
            wake_sources: formatted_sources,
            wake_sources_overflow: wake_batch.overflow,
            project_dirs,
        });

        let (cmd_tx, mut cmd_rx) = mpsc::channel::<SessionIpcCall>(64);
        let (session_token, token_guard) = match self.session_tokens.register(ActiveSessionEntry {
            chamber_id: self.chamber_id.clone(),
            session_id: session.id,
            session_num: session.session_num,
            chamber_dir: chamber.dir_path.clone(),
            cmd_tx,
        }) {
            Ok(pair) => pair,
            Err(err) => {
                return AttemptOutcome::TerminalCrash {
                    status: SessionStatus::Crashed,
                    exit_code: None,
                    summary: Some(format!("Failed generating session token: {err:#}")),
                    reason: "failed initializing session token".into(),
                };
            }
        };

        let resolved_worker = match self
            .config
            .worker_agents
            .resolve_persisted_spec(&chamber.agent_cmd)
        {
            Ok(r) => r,
            Err(err) => {
                token_guard.revoke_now();
                return AttemptOutcome::TerminalCrash {
                    status: SessionStatus::Crashed,
                    exit_code: None,
                    summary: Some(format!("Failed resolving worker agent profile: {err:#}")),
                    reason: "failed resolving worker agent profile".into(),
                };
            }
        };

        let launch_command = if resolved_worker.profile_id.is_some() {
            if let Some(ref p) = chamber.provider {
                match crate::hub::agents::apply_provider_cli_args_to_command(
                    &resolved_worker.command,
                    p,
                ) {
                    Ok(cmd) => cmd,
                    Err(err) => {
                        token_guard.revoke_now();
                        return AttemptOutcome::TerminalCrash {
                            status: SessionStatus::Crashed,
                            exit_code: None,
                            summary: Some(format!(
                                "Failed applying chamber provider overrides: {err:#}"
                            )),
                            reason: "failed applying chamber provider overrides".into(),
                        };
                    }
                }
            } else {
                resolved_worker.command
            }
        } else {
            resolved_worker.command
        };

        let mut provider_env: HashMap<String, String> = resolved_worker.env;
        if let Some(ref p) = chamber.provider {
            provider_env.extend(p.env.iter().map(|(k, v)| (k.clone(), v.clone())));
        }

        let mut cmd = match build_v2_tokio_command(
            &launch_command,
            &prompt,
            Some(agent_log),
            &provider_env,
            &chamber.dir_path,
            &self.hub_sock_path,
            &session_token,
            self.config.extra_bin_dir.as_deref(),
        ) {
            Ok(c) => c,
            Err(err) => {
                token_guard.revoke_now();
                return AttemptOutcome::TerminalCrash {
                    status: SessionStatus::Crashed,
                    exit_code: None,
                    summary: Some(format!("Invalid agent command: {err:#}")),
                    reason: "failed building agent command".into(),
                };
            }
        };

        let mut child = match crate::process::spawn_tokio_with_etxtbsy_retry(&mut cmd).await {
            Ok(c) => c,
            Err(err) => {
                token_guard.revoke_now();
                return AttemptOutcome::TerminalCrash {
                    status: SessionStatus::Crashed,
                    exit_code: None,
                    summary: Some(format!("Failed spawning agent: {err}")),
                    reason: "failed spawning agent process".into(),
                };
            }
        };

        let pgid = child.id().unwrap_or(0);
        let mut pgid_guard = ChildPgidGuard::new(pgid);

        // Capture & persist worker process identity (boot_id + start_time + pgid);
        // treat persistence failure as a launch failure (P1-1).
        if pgid > 0 {
            let sid = session.id;
            let persist_res = self
                .db
                .run_blocking(move |db| {
                    if let Some(identity) = capture_process_identity(pgid) {
                        save_session_process_identity(db, sid, &identity)
                    } else {
                        db.set_session_pgid(sid, i64::from(pgid))
                    }
                })
                .await;
            if let Err(err) = persist_res {
                token_guard.revoke_now();
                terminate_child_and_group(&mut child, pgid).await;
                pgid_guard.disarm();
                return AttemptOutcome::TerminalCrash {
                    status: SessionStatus::Crashed,
                    exit_code: None,
                    summary: Some(format!("Failed recording worker process identity: {err}")),
                    reason: "failed persisting worker process identity".into(),
                };
            }
        }

        let spawn_time = Instant::now();
        let mut state = AttemptState::new(spawn_time, chamber.max_session_duration);

        loop {
            // Check expired session deadline BEFORE entering select so queued
            // IPC traffic can never starve timeout enforcement (P2-6).
            if state.parked.is_none() {
                if let Some(d) = state.deadline {
                    if Instant::now() >= d {
                        eprintln!(
                            "Supervisor[{}]: session #{} timed out after {}s — killing process group {}",
                            self.chamber_id, session.session_num, state.timeout_secs, pgid
                        );
                        token_guard.revoke_now();
                        terminate_child_and_group(&mut child, pgid).await;
                        pgid_guard.disarm();
                        return state.resolve_termination(
                            None,
                            SessionStatus::Crashed,
                            Some(format!("Session timed out after {}s", state.timeout_secs)),
                            format!("session timed out after {}s", state.timeout_secs),
                        );
                    }
                }
            }

            let is_parked = state.parked.is_some();
            let now_mono = Instant::now();
            let now_local = local_now();

            // Compute next call-expiry wake (active during BOTH running and lingering, P2-8).
            let call_exp_inst = next_call_expiry_datetime(&self.db, &self.chamber_id)
                .await
                .and_then(|dt| {
                    let dur = (dt - now_local)
                        .to_std()
                        .unwrap_or(Duration::ZERO)
                        .min(MAX_SCHEDULE_RECHECK);
                    now_mono.checked_add(dur)
                });

            let mut next_timer: Option<Instant> = if let Some(ref p) = state.parked {
                let mut soonest = p.window_deadline;
                if let Some(todo_due) = next_due_datetime(&self.db, &self.chamber_id).await {
                    let dur = (todo_due - now_local)
                        .to_std()
                        .unwrap_or(Duration::ZERO)
                        .min(MAX_SCHEDULE_RECHECK);
                    if let Some(inst) = now_mono.checked_add(dur) {
                        soonest = soonest.min(inst);
                    }
                }
                if let Some(recheck) = now_mono.checked_add(MAX_SCHEDULE_RECHECK) {
                    soonest = soonest.min(recheck);
                }
                Some(soonest)
            } else {
                state.deadline
            };

            for extra in [call_exp_inst, state.call_notify_retry_at]
                .into_iter()
                .flatten()
            {
                next_timer = Some(match next_timer {
                    Some(cur) => cur.min(extra),
                    None => extra,
                });
            }

            let sleep_fut = async {
                match next_timer {
                    Some(target) => {
                        tokio::time::sleep_until(tokio::time::Instant::from_std(target)).await
                    }
                    None => std::future::pending::<()>().await,
                }
            };

            let parked_closed_fut = async {
                if let Some(ref mut p) = state.parked {
                    p.reply_tx.closed().await;
                } else {
                    std::future::pending::<()>().await;
                }
            };

            let wake_fut = async {
                if is_parked {
                    self.wake_notify.notified().await;
                } else {
                    std::future::pending::<()>().await;
                }
            };

            tokio::select! {
                biased;

                // 1. Chamber stop / hub shutdown signal.
                _ = wait_for_shutdown(&mut self.shutdown_rx) => {
                    if let Some(p) = state.parked.take() {
                        let _ = p.reply_tx.send(SessionIpcReply::immediate(Response {
                            ok: true,
                            message: "Hibernating.".into(),
                        }));
                    }
                    token_guard.revoke_now();
                    terminate_child_and_group(&mut child, pgid).await;
                    pgid_guard.disarm();
                    return state.resolve_termination(
                        Some(0),
                        SessionStatus::Cancelled,
                        Some("Chamber stopped while session was active".into()),
                        "session interrupted by chamber stop".into(),
                    );
                }

                // 2. Worker subprocess exited.
                wait_res = child.wait() => {
                    let exit_code = wait_res.ok().and_then(|st| st.code());
                    if let Some(p) = state.parked.take() {
                        let _ = p.reply_tx.send(SessionIpcReply::immediate(Response {
                            ok: true,
                            message: "Hibernating.".into(),
                        }));
                    }
                    token_guard.revoke_now();
                    if is_process_group_alive(pgid) {
                        terminate_group_async(pgid).await;
                    }
                    pgid_guard.disarm();

                    if state.hibernate_outcome.is_some() {
                        return state.resolve_termination(
                            exit_code,
                            SessionStatus::Crashed,
                            None,
                            String::new(),
                        );
                    }

                    let elapsed = spawn_time.elapsed();
                    let quick_exit = elapsed < self.config.quick_exit_threshold;
                    let retryable = exit_code.is_some_and(|c| c != 0) || quick_exit;
                    let sid = session.id;
                    let sent_outbox = self
                        .db
                        .run_blocking(move |db| db.session_sent_outbox(sid))
                        .await
                        .unwrap_or(true);
                    let has_side_effects = state.claimed_any_inbox || sent_outbox;
                    if retryable && !has_side_effects && retry_remaining {
                        return AttemptOutcome::RetryableCrash;
                    }
                    let reason = if quick_exit {
                        format!(
                            "agent exited quickly ({:.1}s) without hibernating",
                            elapsed.as_secs_f32()
                        )
                    } else {
                        "agent exited without hibernating".into()
                    };
                    return AttemptOutcome::TerminalCrash {
                        status: SessionStatus::Crashed,
                        exit_code,
                        summary: None,
                        reason,
                    };
                }

                // 3. Parked hibernate client disconnected (e.g. runner shell timeout).
                _ = parked_closed_fut => {
                    self.unpark_hibernate(session, &mut state, UnparkKind::Disconnect).await;
                }

                // 4. Timer tick (session deadline, call expiry, linger expiry, or TODO due).
                _ = sleep_fut => {
                    let now_tick = local_now();
                    let sweep = sweep_chamber_calls(&self.db, &self.events, &self.chamber_id, now_tick).await;
                    state.call_notify_retry_at = if sweep.notify_failed {
                        Some(Instant::now() + CALL_NOTIFY_RETRY_DELAY)
                    } else {
                        None
                    };
                    if state.parked.is_some() {
                        self.check_linger_release(session, &mut state, now_tick).await;
                    }
                    // Active session deadline is checked right at the top of the next iteration.
                }

                // 5. Instant wake during linger (inbox arrived, TODO added, etc.).
                _ = wake_fut => {
                    let now_wake = local_now();
                    let sweep = sweep_chamber_calls(&self.db, &self.events, &self.chamber_id, now_wake).await;
                    state.call_notify_retry_at = if sweep.notify_failed {
                        Some(Instant::now() + CALL_NOTIFY_RETRY_DELAY)
                    } else {
                        None
                    };
                    self.check_linger_release(session, &mut state, now_wake).await;
                }

                // 6. Incoming authenticated `cryo-agent` IPC call.
                Some(ipc_call) = cmd_rx.recv() => {
                    self.handle_agent_request(chamber, session, ipc_call, &mut state).await;
                }
            }
        }
    }

    /// Centralized unpark handler for disconnect, TODO-due release, and window expiry (P2-5).
    /// Always preserves remaining work budget via pause semantics and syncs SQLite status.
    async fn unpark_hibernate(
        &self,
        session: &SessionRecord,
        state: &mut AttemptState,
        kind: UnparkKind,
    ) {
        let Some(p) = state.parked.take() else {
            return;
        };
        state.pause_budget_by(p.parked_since.elapsed());

        match kind {
            UnparkKind::Disconnect => {}
            UnparkKind::TodoDue => {
                let _ = p.reply_tx.send(SessionIpcReply::immediate(Response {
                    ok: true,
                    message: HIBERNATE_LINGER_TODO_DUE_RESPONSE.into(),
                }));
            }
            UnparkKind::Expired => {
                let _ = p.reply_tx.send(SessionIpcReply::immediate(Response {
                    ok: true,
                    message: "Hibernating.".into(),
                }));
            }
        }

        // Sync SQLite from `lingering` back to `running` without clearing the
        // accepted hibernate summary, since the hibernate still stands.
        let sid = session.id;
        if self
            .db
            .run_blocking(move |db| db.resume_lingering_session_mode(sid, false))
            .await
            .is_ok()
        {
            self.events.emit(HubEvent::SessionChanged {
                chamber_id: self.chamber_id.clone(),
                session_id: session.id,
                session_num: session.session_num,
                status: SessionStatus::Running,
            });
        }
    }

    async fn check_linger_release(
        &self,
        session: &SessionRecord,
        state: &mut AttemptState,
        now_local: NaiveDateTime,
    ) {
        let Some(window_deadline) = state.parked.as_ref().map(|p| p.window_deadline) else {
            return;
        };

        let cid = self.chamber_id.clone();
        let has_inbox = match self
            .db
            .run_blocking(move |db| db.has_pending_inbox(&cid))
            .await
        {
            Ok(v) => v,
            Err(err) => {
                eprintln!(
                    "Supervisor[{}]: DB error checking inbox during linger: {err}",
                    self.chamber_id
                );
                return;
            }
        };

        if has_inbox {
            let p = state.parked.take().unwrap();
            let (tracked_reply, delivered_rx) = SessionIpcReply::tracked(Response {
                ok: false,
                message: HIBERNATE_LINGER_INBOX_RESPONSE.into(),
            });
            let delivered = if p.reply_tx.send(tracked_reply).is_ok() {
                // Wait for the IPC task to confirm the response bytes actually
                // flushed to the client socket before clearing hibernate_outcome (P1-6).
                tokio::time::timeout(Duration::from_secs(5), delivered_rx)
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .unwrap_or(false)
            } else {
                false
            };

            if delivered {
                state.hibernate_outcome = None;
                state.hibernate_summary = None;
                state.reset_work_budget();
                let sid = session.id;
                if self
                    .db
                    .run_blocking(move |db| db.resume_lingering_session_mode(sid, true))
                    .await
                    .is_ok()
                {
                    self.events.emit(HubEvent::SessionChanged {
                        chamber_id: self.chamber_id.clone(),
                        session_id: session.id,
                        session_num: session.session_num,
                        status: SessionStatus::Running,
                    });
                }
            } else {
                // Client disconnected or write failed before seeing rejection:
                // accepted hibernate stands with pause semantics!
                state.pause_budget_by(p.parked_since.elapsed());
                let sid = session.id;
                if self
                    .db
                    .run_blocking(move |db| db.resume_lingering_session_mode(sid, false))
                    .await
                    .is_ok()
                {
                    self.events.emit(HubEvent::SessionChanged {
                        chamber_id: self.chamber_id.clone(),
                        session_id: session.id,
                        session_num: session.session_num,
                        status: SessionStatus::Running,
                    });
                }
            }
            return;
        }

        if next_due_datetime(&self.db, &self.chamber_id)
            .await
            .is_some_and(|due| due <= now_local)
        {
            self.unpark_hibernate(session, state, UnparkKind::TodoDue)
                .await;
            return;
        }

        if Instant::now() >= window_deadline {
            self.unpark_hibernate(session, state, UnparkKind::Expired)
                .await;
        }
    }

    async fn handle_agent_request(
        &self,
        chamber: &ChamberRecord,
        session: &SessionRecord,
        ipc_call: SessionIpcCall,
        state: &mut AttemptState,
    ) {
        let SessionIpcCall { request, reply_tx } = ipc_call;
        let now = local_now();
        match request {
            Request::Ping => {
                let _ = reply_tx.send(SessionIpcReply::immediate(Response {
                    ok: true,
                    message: "pong".into(),
                }));
            }
            Request::Hello { protocol_version } => {
                let resp = if protocol_version == IPC_PROTOCOL_VERSION {
                    Response {
                        ok: true,
                        message: format!("IPC protocol {IPC_PROTOCOL_VERSION}"),
                    }
                } else {
                    Response {
                        ok: false,
                        message: format!(
                            "IPC protocol mismatch: hub uses {IPC_PROTOCOL_VERSION}, client uses {protocol_version}."
                        ),
                    }
                };
                let _ = reply_tx.send(SessionIpcReply::immediate(resp));
            }
            Request::Send { text, question } => {
                let resp = self.handle_send_ipc(session, text, question).await;
                let _ = reply_tx.send(SessionIpcReply::immediate(resp));
            }
            Request::Call {
                subject,
                brief,
                files,
                urgency,
            } => {
                let resp = self
                    .handle_call_ipc(session, subject, brief, files, urgency, now)
                    .await;
                let _ = reply_tx.send(SessionIpcReply::immediate(resp));
            }
            Request::Receive => {
                let resp = self.handle_receive_ipc(chamber, session, state).await;
                let _ = reply_tx.send(SessionIpcReply::immediate(resp));
            }
            Request::Dialog { filter } => {
                let resp = self
                    .handle_dialog_ipc(chamber, session, filter, state)
                    .await;
                let _ = reply_tx.send(SessionIpcReply::immediate(resp));
            }
            Request::TodoAdd { text, at, op_id } => {
                let resp = self.handle_todo_add_ipc(text, at, op_id, now).await;
                let _ = reply_tx.send(SessionIpcReply::immediate(resp));
            }
            Request::TodoDone { id } => {
                let resp = self.handle_todo_done_ipc(id).await;
                let _ = reply_tx.send(SessionIpcReply::immediate(resp));
            }
            Request::TodoRemove { id } => {
                let resp = self.handle_todo_remove_ipc(id).await;
                let _ = reply_tx.send(SessionIpcReply::immediate(resp));
            }
            Request::TodoList => {
                let resp = self.handle_todo_list_ipc().await;
                let _ = reply_tx.send(SessionIpcReply::immediate(resp));
            }
            Request::Hibernate {
                complete,
                exit_code,
                summary,
                linger,
            } => {
                self.handle_hibernate_ipc(
                    session, complete, exit_code, summary, linger, reply_tx, state, now,
                )
                .await;
            }
        }
    }

    async fn handle_send_ipc(
        &self,
        session: &SessionRecord,
        text: String,
        question: bool,
    ) -> Response {
        if text.trim().is_empty() {
            return Response {
                ok: false,
                message: "send refused: message text cannot be empty.".into(),
            };
        }
        let cid = self.chamber_id.clone();
        let sid = session.id;
        let res = self
            .db
            .run_blocking(move |db| {
                let mut msg = NewMessage::outbound(&cid, "agent", text);
                msg.subject = "Reply".into();
                msg.is_question = question;
                db.send_outbox_reply(msg, sid)
            })
            .await;
        match res {
            Ok(saved) => {
                self.events.emit(HubEvent::MessageAdded {
                    chamber_id: self.chamber_id.clone(),
                    message_id: saved.id,
                    direction: MessageDirection::Out,
                });
                Response {
                    ok: true,
                    message: "Message sent".into(),
                }
            }
            Err(err) => Response {
                ok: false,
                message: format!("Failed to write message: {err}"),
            },
        }
    }

    async fn handle_receive_ipc(
        &self,
        chamber: &ChamberRecord,
        session: &SessionRecord,
        state: &mut AttemptState,
    ) -> Response {
        let cid = self.chamber_id.clone();
        let sid = session.id;
        let res = self
            .db
            .run_blocking(move |db| {
                let unanswered = db.unanswered_claimed_messages(sid)?;
                if !unanswered.is_empty() {
                    return Ok(Err(
                        "receive refused: send a message for the current inbox batch before receiving again."
                            .to_string(),
                    ));
                }
                let Some(batch) = db.claim_next_conversation(&cid, sid)? else {
                    return Ok(Ok(None));
                };
                let history = match batch.thread_id.as_deref() {
                    Some(tid) => db.list_dialog(&cid, Some(tid), &DialogFilter::All)?,
                    None => Vec::new(),
                };
                Ok(Ok(Some((batch, history))))
            })
            .await;

        match res {
            Ok(Err(refusal)) => Response {
                ok: false,
                message: refusal,
            },
            Ok(Ok(None)) => Response {
                ok: true,
                message: "No messages in inbox.".into(),
            },
            Ok(Ok(Some((batch, history)))) => {
                state.record_claimed(
                    batch
                        .messages
                        .iter()
                        .map(|m| (m.id.clone(), m.thread_id.clone())),
                );
                let rendered = format_claimed_receive(
                    chamber,
                    &batch.messages,
                    batch.thread_id.as_deref(),
                    &history,
                );
                Response {
                    ok: true,
                    message: rendered,
                }
            }
            Err(err) => Response {
                ok: false,
                message: format!("Failed to read inbox: {err}"),
            },
        }
    }

    async fn handle_dialog_ipc(
        &self,
        chamber: &ChamberRecord,
        session: &SessionRecord,
        filter: DialogFilter,
        state: &mut AttemptState,
    ) -> Response {
        if let Err(msg) = validate_dialog_filter(&filter) {
            return Response {
                ok: false,
                message: msg,
            };
        }
        let cid = self.chamber_id.clone();
        let sid = session.id;
        let filter_clone = filter.clone();
        let res = self
            .db
            .run_blocking(move |db| {
                let newly_claimed = db.claim_next_conversation(&cid, sid)?;
                let mut claimed_threaded = false;
                let mut newly_claimed_pairs = Vec::new();
                let active_thread: Option<String> = if let Some(batch) = newly_claimed {
                    claimed_threaded = batch.thread_id.is_some();
                    for m in batch.messages {
                        newly_claimed_pairs.push((m.id, m.thread_id));
                    }
                    batch.thread_id
                } else {
                    let unanswered = db.unanswered_claimed_messages(sid)?;
                    unanswered.first().and_then(|m| m.thread_id.clone())
                };

                let effective_filter = if claimed_threaded {
                    DialogFilter::All
                } else {
                    filter_clone
                };
                let rows = db.list_dialog(&cid, active_thread.as_deref(), &effective_filter)?;
                Ok((newly_claimed_pairs, active_thread, effective_filter, rows))
            })
            .await;

        match res {
            Ok((newly_claimed_pairs, active_thread, effective_filter, rows)) => {
                if !newly_claimed_pairs.is_empty() {
                    state.record_claimed(newly_claimed_pairs);
                }
                let scoped_new = state.scoped_claimed_ids(active_thread.as_deref());
                let rendered =
                    format_dialog_transcript(chamber, &rows, &scoped_new, &effective_filter);
                Response {
                    ok: true,
                    message: rendered,
                }
            }
            Err(err) => Response {
                ok: false,
                message: format!("dialog refused: {err}"),
            },
        }
    }

    async fn handle_todo_add_ipc(
        &self,
        text: String,
        at: String,
        op_id: Option<String>,
        now: NaiveDateTime,
    ) -> Response {
        let cid = self.chamber_id.clone();
        let res = self
            .db
            .run_blocking(move |db| db.add_todo(&cid, &text, &at, now, op_id.as_deref()))
            .await;
        match res {
            Ok(rec) => {
                self.events.emit(HubEvent::TodosChanged {
                    chamber_id: self.chamber_id.clone(),
                });
                self.wake_notify.notify_one();
                Response {
                    ok: true,
                    message: format!("Added todo #{}", rec.seq_id),
                }
            }
            Err(DbError::Validation(msg)) => Response {
                ok: false,
                message: format!("todo add refused: {msg}"),
            },
            Err(err) => Response {
                ok: false,
                message: format!("Failed to add todo: {err}"),
            },
        }
    }

    async fn handle_todo_done_ipc(&self, id: u32) -> Response {
        let cid = self.chamber_id.clone();
        match self
            .db
            .run_blocking(move |db| db.mark_todo_done(&cid, id))
            .await
        {
            Ok(_) => {
                self.events.emit(HubEvent::TodosChanged {
                    chamber_id: self.chamber_id.clone(),
                });
                self.wake_notify.notify_one();
                Response {
                    ok: true,
                    message: format!("Marked todo #{id} as done"),
                }
            }
            Err(err) => Response {
                ok: false,
                message: err.to_string(),
            },
        }
    }

    async fn handle_todo_remove_ipc(&self, id: u32) -> Response {
        let cid = self.chamber_id.clone();
        match self
            .db
            .run_blocking(move |db| db.remove_todo(&cid, id))
            .await
        {
            Ok(()) => {
                self.events.emit(HubEvent::TodosChanged {
                    chamber_id: self.chamber_id.clone(),
                });
                self.wake_notify.notify_one();
                Response {
                    ok: true,
                    message: format!("Removed todo #{id}"),
                }
            }
            Err(err) => Response {
                ok: false,
                message: err.to_string(),
            },
        }
    }

    async fn handle_todo_list_ipc(&self) -> Response {
        let cid = self.chamber_id.clone();
        match self.db.run_blocking(move |db| db.list_todos(&cid)).await {
            Ok(todos) => Response {
                ok: true,
                message: format_todos_full(&todos),
            },
            Err(err) => Response {
                ok: false,
                message: format!("Failed to load todo list: {err}"),
            },
        }
    }

    async fn handle_call_ipc(
        &self,
        session: &SessionRecord,
        subject: String,
        brief: String,
        files: Vec<String>,
        urgency_raw: String,
        now: NaiveDateTime,
    ) -> Response {
        if subject.trim().is_empty() || brief.trim().is_empty() {
            return Response {
                ok: false,
                message: "call request refused: --subject and --brief cannot be empty.".into(),
            };
        }
        let urgency = match CallUrgency::parse(&urgency_raw) {
            Ok(u) => u,
            Err(err) => {
                return Response {
                    ok: false,
                    message: err.to_string(),
                };
            }
        };

        let outbound_cfg = match &self.config.outbound_calls {
            OutboundCallPolicy::HostVoiceConfig => {
                match tokio::task::spawn_blocking(crate::hub::voice::config::load_voice_config)
                    .await
                    .unwrap_or_else(|e| Err(anyhow::anyhow!("{e}")))
                {
                    Ok(Some(cfg)) if cfg.is_configured() => cfg.outbound_calls,
                    Ok(_) => {
                        return Response {
                            ok: false,
                            message: "call request refused: voice is not configured on this host \
                                      (~/.config/cryo/cryohub-voice.toml). Send a text message with \
                                      `cryo-agent send` instead."
                                .into(),
                        };
                    }
                    Err(_) => {
                        return Response {
                            ok: false,
                            message:
                                "call request refused: cryohub-voice.toml could not be loaded \
                                      or has invalid configuration (check syntax and \
                                      [outbound_calls].quiet_hours). Send a text message with \
                                      `cryo-agent send` instead."
                                    .into(),
                        };
                    }
                }
            }
            OutboundCallPolicy::Static(Some(cfg)) => cfg.clone(),
            OutboundCallPolicy::Static(None) => {
                return Response {
                    ok: false,
                    message: "call request refused: voice is not configured on this host. \
                              Send a text message with `cryo-agent send` instead."
                        .into(),
                };
            }
        };

        if !outbound_cfg.enabled {
            return Response {
                ok: false,
                message:
                    "call request refused: outbound calls are disabled in host configuration. \
                          Send a text message with `cryo-agent send` instead."
                        .into(),
            };
        }

        if let Some(ref qh) = outbound_cfg.quiet_hours {
            let trimmed = qh.trim();
            if !trimmed.is_empty()
                && is_in_quiet_hours(trimmed, now.time())
                && !(urgency == CallUrgency::Urgent && outbound_cfg.urgent_bypasses_quiet_hours)
            {
                return Response {
                    ok: false,
                    message: format!(
                        "call request refused: host is currently in quiet hours ({trimmed}). \
                         Send a text message with `cryo-agent send` instead."
                    ),
                };
            }
        }

        let cid = self.chamber_id.clone();
        let sid = session.id;
        let ring_timeout = outbound_cfg.ring_timeout_secs;
        let min_interval = outbound_cfg.min_interval_secs;
        let res = self
            .db
            .run_blocking(move |db| {
                db.create_call_request_with_card(
                    &cid,
                    Some(sid),
                    &subject,
                    &brief,
                    &files,
                    urgency,
                    ring_timeout,
                    min_interval,
                    now,
                )
            })
            .await;

        match res {
            Ok((req, card)) => {
                self.events.emit(HubEvent::CallRequestChanged {
                    chamber_id: self.chamber_id.clone(),
                    call_id: req.id.clone(),
                    status: req.status,
                });
                self.events.emit(HubEvent::MessageAdded {
                    chamber_id: self.chamber_id.clone(),
                    message_id: card.id,
                    direction: MessageDirection::Out,
                });
                Response {
                    ok: true,
                    message: format!(
                        "Call request placed (id: {}, expires: {}). When answered, the \
                         voice assistant will brief the human and post a Call Summary \
                         (or send delegated tasks to your inbox). You may hibernate with \
                         a linger window (e.g. `cryo-agent hibernate --linger 300`).",
                        req.id, req.expires_at
                    ),
                }
            }
            Err(err) => Response {
                ok: false,
                message: format!("call request refused: {err}"),
            },
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn handle_hibernate_ipc(
        &self,
        session: &SessionRecord,
        complete: bool,
        exit_code: u8,
        summary: Option<String>,
        linger: Option<u64>,
        reply_tx: oneshot::Sender<SessionIpcReply>,
        state: &mut AttemptState,
        now: NaiveDateTime,
    ) {
        if state.parked.is_some() && exit_code == 0 {
            let _ = reply_tx.send(SessionIpcReply::immediate(Response {
                ok: false,
                message:
                    "hibernate refused: another hibernate is already parked for this session; \
                          if your earlier call was killed, retry in a moment."
                        .into(),
            }));
            return;
        }
        if exit_code != 0 {
            if let Some(p) = state.parked.take() {
                state.pause_budget_by(p.parked_since.elapsed());
                let _ = p.reply_tx.send(SessionIpcReply::immediate(Response {
                    ok: true,
                    message: "Hibernating.".into(),
                }));
            }
            state.hibernate_outcome = Some(HibernateOutcome::ReportedFailure { exit_code });
            state.hibernate_summary = summary;
            let _ = reply_tx.send(SessionIpcReply::immediate(Response {
                ok: true,
                message: "Failure recorded.".into(),
            }));
            return;
        }

        // Authoritative quietness & schedule check — fail closed on DB errors (P1-4).
        let cid = self.chamber_id.clone();
        let sid = session.id;
        let check = self
            .db
            .run_blocking(move |db| {
                let has_inbox = db.has_pending_inbox(&cid)?;
                let has_unanswered = !db.unanswered_claimed_messages(sid)?.is_empty();
                let next_due = db.next_due_at(&cid)?;
                Ok((has_inbox, has_unanswered, next_due))
            })
            .await;

        let (has_inbox, has_unanswered, next_due_raw) = match check {
            Ok(v) => v,
            Err(err) => {
                let _ = reply_tx.send(SessionIpcReply::immediate(Response {
                    ok: false,
                    message: format!(
                        "hibernate refused: failed verifying chamber state ({err}); retry shortly."
                    ),
                }));
                return;
            }
        };

        if has_inbox {
            let _ = reply_tx.send(SessionIpcReply::immediate(Response {
                ok: false,
                message: "hibernate refused: unread message(s) in inbox. Run `cryo-agent receive` \
                          to read them, reply with `cryo-agent send`, then retry \
                          `cryo-agent hibernate`."
                    .into(),
            }));
            return;
        }

        if has_unanswered {
            let _ = reply_tx.send(SessionIpcReply::immediate(Response {
                ok: false,
                message: "hibernate refused: you have unanswered received message(s). Reply with \
                          `cryo-agent send` before hibernating."
                    .into(),
            }));
            return;
        }

        let next_due = next_due_raw.as_deref().and_then(parse_db_timestamp);
        let has_due_todo = next_due.is_some_and(|due| due <= now);

        if complete {
            if has_due_todo {
                let _ = reply_tx.send(SessionIpcReply::immediate(Response {
                    ok: false,
                    message: "hibernate --complete refused: a TODO is due. Finish that work now, \
                              or clear it with `cryo-agent todo done <id>` / \
                              `cryo-agent todo remove <id>`, then retry \
                              `cryo-agent hibernate --complete`."
                        .into(),
                }));
                return;
            }
            state.hibernate_outcome = Some(HibernateOutcome::PlanComplete);
            state.hibernate_summary = summary;
            let _ = reply_tx.send(SessionIpcReply::immediate(Response {
                ok: true,
                message: "Plan complete. Shutting down.".into(),
            }));
            return;
        }

        if next_due.is_none() {
            let _ = reply_tx.send(SessionIpcReply::immediate(Response {
                ok: false,
                message: "hibernate refused: no pending TODO with a valid `--at` time. Every \
                          session must declare its next wake before hibernating. Run \
                          `cryo-agent todo add \"<next step>\" --at <TIME>` (use \
                          `cryo-agent time \"+30 minutes\"` to compute TIME), then retry \
                          `cryo-agent hibernate`. Use `cryo-agent hibernate --complete` only if \
                          the plan is genuinely finished."
                    .into(),
            }));
            return;
        }

        let linger_secs = linger.unwrap_or(DEFAULT_LINGER_SECS).min(MAX_LINGER_SECS);
        state.hibernate_outcome = Some(HibernateOutcome::Hibernate);
        state.hibernate_summary = summary.clone();

        if linger_secs > 0 {
            let sid = session.id;
            let sum_clone = summary.clone();
            if self
                .db
                .run_blocking(move |db| db.set_session_lingering(sid, sum_clone.as_deref()))
                .await
                .is_ok()
            {
                self.events.emit(HubEvent::SessionChanged {
                    chamber_id: self.chamber_id.clone(),
                    session_id: session.id,
                    session_num: session.session_num,
                    status: SessionStatus::Lingering,
                });
            }
            let now_mono = Instant::now();
            let window_deadline = now_mono
                .checked_add(Duration::from_secs(linger_secs))
                .unwrap_or(now_mono);
            state.parked = Some(ParkedHibernate {
                reply_tx,
                window_deadline,
                parked_since: now_mono,
            });
        } else {
            let _ = reply_tx.send(SessionIpcReply::immediate(Response {
                ok: true,
                message: "Hibernating.".into(),
            }));
        }
    }

    async fn finalize_session(
        &self,
        session: &SessionRecord,
        outcome: AttemptOutcome,
    ) -> Result<SessionRunDisposition> {
        match outcome {
            AttemptOutcome::CleanComplete { exit_code, summary } => {
                self.finalize_clean_session(session, exit_code, summary, true)
                    .await
            }
            AttemptOutcome::CleanHibernate { exit_code, summary } => {
                self.finalize_clean_session(session, exit_code, summary, false)
                    .await
            }
            AttemptOutcome::TerminalCrash {
                status,
                exit_code,
                summary,
                reason,
            } => {
                self.finalize_crash_in_db(session, status, exit_code, summary, reason)
                    .await?;
                if status == SessionStatus::Cancelled {
                    Ok(SessionRunDisposition::Cancelled)
                } else {
                    Ok(SessionRunDisposition::Crashed)
                }
            }
            AttemptOutcome::RetryableCrash => {
                self.finalize_crash_in_db(
                    session,
                    SessionStatus::Crashed,
                    None,
                    Some("Agent crashed after exhausting retries".into()),
                    "agent crashed after exhausting retries".into(),
                )
                .await?;
                Ok(SessionRunDisposition::Crashed)
            }
        }
    }

    /// Unified clean finalization (P1-3, P2-10, P2-19, P3-5):
    /// - Retries transient storage errors rather than falsely replaying completed work.
    /// - Emits the ACTUAL persisted fallback message ID from SQLite.
    /// - Atomically checks unread mail / due TODOs before marking `PlanComplete`.
    async fn finalize_clean_session(
        &self,
        session: &SessionRecord,
        exit_code: Option<i32>,
        summary: Option<String>,
        request_plan_complete: bool,
    ) -> Result<SessionRunDisposition> {
        let mut last_err = None;
        for attempt in 0..3_u64 {
            let sid = session.id;
            let sum = summary.clone();
            let now = local_now();
            match self
                .db
                .run_blocking(move |db| {
                    db.finish_session_clean_checked(
                        sid,
                        exit_code,
                        sum.as_deref(),
                        Some(silent_hibernate_fallback_text()),
                        request_plan_complete,
                        now,
                    )
                })
                .await
            {
                Ok(fin) => {
                    if let Some(fb) = fin.fallback_message {
                        self.events.emit(HubEvent::MessageAdded {
                            chamber_id: self.chamber_id.clone(),
                            message_id: fb.id,
                            direction: MessageDirection::Out,
                        });
                    }
                    self.events.emit(HubEvent::TodosChanged {
                        chamber_id: self.chamber_id.clone(),
                    });
                    self.events.emit(HubEvent::SessionChanged {
                        chamber_id: self.chamber_id.clone(),
                        session_id: session.id,
                        session_num: session.session_num,
                        status: SessionStatus::Completed,
                    });
                    if fin.completed_chamber {
                        return Ok(SessionRunDisposition::PlanComplete);
                    }
                    self.events.emit(HubEvent::ChamberStatusChanged {
                        chamber_id: self.chamber_id.clone(),
                        status: ChamberStatus::Running,
                        agent_running: false,
                    });
                    return Ok(SessionRunDisposition::CleanHibernate);
                }
                Err(DbError::Conflict(msg)) => {
                    // Genuine obligation conflict (e.g. unanswered claimed mail):
                    // settle cleanly through crash finalization.
                    self.finalize_crash_in_db(
                        session,
                        SessionStatus::Crashed,
                        exit_code,
                        summary,
                        format!("agent ended with obligation conflict: {msg}"),
                    )
                    .await?;
                    return Ok(SessionRunDisposition::Crashed);
                }
                Err(err) => {
                    last_err = Some(err);
                    tokio::time::sleep(Duration::from_millis(50 * (attempt + 1))).await;
                }
            }
        }
        Err(anyhow::Error::new(last_err.unwrap()))
    }

    async fn finalize_crash_in_db(
        &self,
        session: &SessionRecord,
        status: SessionStatus,
        exit_code: Option<i32>,
        summary: Option<String>,
        reason: String,
    ) -> Result<()> {
        let fallback = crash_fallback_text(session.session_num, &reason);
        let mut last_err = None;
        for attempt in 0..3_u64 {
            let sid = session.id;
            let sum = summary.clone();
            let fb = fallback.clone();
            let now = local_now();
            match self
                .db
                .run_blocking(move |db| {
                    db.finish_session_crash(sid, status, exit_code, sum.as_deref(), &fb, now)
                })
                .await
            {
                Ok(crash) => {
                    for msg in &crash.fallback_messages {
                        self.events.emit(HubEvent::MessageAdded {
                            chamber_id: self.chamber_id.clone(),
                            message_id: msg.id.clone(),
                            direction: MessageDirection::Out,
                        });
                    }
                    if !crash.retry_todos.is_empty() {
                        self.events.emit(HubEvent::TodosChanged {
                            chamber_id: self.chamber_id.clone(),
                        });
                    }
                    self.events.emit(HubEvent::SessionChanged {
                        chamber_id: self.chamber_id.clone(),
                        session_id: session.id,
                        session_num: session.session_num,
                        status,
                    });
                    self.events.emit(HubEvent::ChamberStatusChanged {
                        chamber_id: self.chamber_id.clone(),
                        status: ChamberStatus::Running,
                        agent_running: false,
                    });
                    return Ok(());
                }
                Err(err) => {
                    last_err = Some(err);
                    tokio::time::sleep(Duration::from_millis(50 * (attempt + 1))).await;
                }
            }
        }
        Err(anyhow::Error::new(last_err.unwrap()))
    }
}

enum SessionRunDisposition {
    SkippedNoDemand,
    PlanComplete,
    CleanHibernate,
    Crashed,
    Cancelled,
}

pub(super) struct CallSweepResult {
    pub(super) notify_failed: bool,
}

pub(super) fn local_now() -> NaiveDateTime {
    Local::now().naive_local()
}

async fn wait_for_shutdown(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow_and_update() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow_and_update() {
            return;
        }
    }
}

fn inbox_retry_delay_minutes(consecutive_failures: u32) -> i64 {
    let shift = consecutive_failures.saturating_sub(1).min(6);
    (1_i64 << shift).min(INBOX_RETRY_CAP_MINUTES)
}

fn drain_external_sources(sources: &Arc<Mutex<PendingExternalSources>>) -> ExternalWakeBatch {
    let mut guard = sources.lock().unwrap_or_else(|poison| poison.into_inner());
    guard.drain()
}

fn parse_db_timestamp(ts: &str) -> Option<NaiveDateTime> {
    NaiveDateTime::parse_from_str(ts, DB_TIMESTAMP_FMT).ok()
}

async fn next_due_datetime(db: &Arc<Db>, chamber_id: &str) -> Option<NaiveDateTime> {
    let cid = chamber_id.to_string();
    db.run_blocking(move |db| db.next_due_at(&cid))
        .await
        .ok()
        .flatten()
        .and_then(|s| parse_db_timestamp(&s))
}

async fn next_call_expiry_datetime(db: &Arc<Db>, chamber_id: &str) -> Option<NaiveDateTime> {
    let cid = chamber_id.to_string();
    let calls = db
        .run_blocking(move |db| db.list_call_requests(&cid))
        .await
        .ok()?;
    calls
        .into_iter()
        .filter_map(|c| match c.status {
            CallRequestStatus::Ringing => parse_db_timestamp(&c.expires_at),
            CallRequestStatus::Claimed if !c.committed => c
                .reservation_expires_at
                .as_deref()
                .and_then(parse_db_timestamp),
            _ => None,
        })
        .min()
}

/// Expire overdue ringing calls strictly within `chamber_id` (P2-9) and enqueue
/// unanswered-call inbox notices, reporting any transient notification failure.
pub(super) async fn sweep_chamber_calls(
    db: &Arc<Db>,
    events: &EventBus,
    chamber_id: &str,
    now: NaiveDateTime,
) -> CallSweepResult {
    let cid = chamber_id.to_string();
    let res = db
        .run_blocking(move |db| {
            let sweep = db.expire_stale_call_requests_for_chamber_detailed(&cid, now)?;
            let unnotified = db.list_unnotified_unanswered_calls(Some(&cid))?;
            let mut inserted_notices = Vec::new();
            let mut notify_failed = false;
            for call in unnotified {
                let body = unanswered_call_notice_body(&call);
                match db.notify_unanswered_call_in_inbox(&cid, &call.id, &body, now) {
                    Ok(Some(msg)) => inserted_notices.push(msg),
                    Ok(None) => {}
                    Err(_) => notify_failed = true,
                }
            }
            Ok((sweep, inserted_notices, notify_failed))
        })
        .await;

    match res {
        Ok((sweep, notices, notify_failed)) => {
            for call in sweep.restored_ringing {
                events.emit(HubEvent::CallRequestChanged {
                    chamber_id: call.chamber_id,
                    call_id: call.id,
                    status: CallRequestStatus::Ringing,
                });
            }
            for call in sweep.missed {
                events.emit(HubEvent::CallRequestChanged {
                    chamber_id: call.chamber_id,
                    call_id: call.id,
                    status: call.status,
                });
            }
            for msg in notices {
                events.emit(HubEvent::MessageAdded {
                    chamber_id: chamber_id.to_string(),
                    message_id: msg.id,
                    direction: MessageDirection::In,
                });
            }
            CallSweepResult { notify_failed }
        }
        Err(_) => CallSweepResult {
            notify_failed: true,
        },
    }
}

fn validate_dialog_filter(filter: &DialogFilter) -> std::result::Result<(), String> {
    match filter {
        DialogFilter::All => Ok(()),
        DialogFilter::LastN { count } => {
            if *count == 0 {
                Err("dialog refused: --last must be at least 1".into())
            } else {
                Ok(())
            }
        }
        DialogFilter::Since { iso } => normalize_since_timestamp(iso)
            .map(|_| ())
            .map_err(|e| format!("dialog refused: {e}")),
    }
}

/// Read optional chamber-local `<dir>/AGENTS.md` safely without following
/// symlinks. Missing files return `None` (never an error).
pub(crate) fn read_optional_instructions(chamber_dir: &Path) -> Option<String> {
    let path = chamber_dir.join("AGENTS.md");
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::OpenOptionsExt;
        match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&path)
        {
            Ok(f) => f,
            Err(_) => return None,
        }
    };
    #[cfg(not(unix))]
    let file = match OpenOptions::new().read(true).open(&path) {
        Ok(f) => f,
        Err(_) => return None,
    };

    let Ok(meta) = file.metadata() else {
        return None;
    };
    if !meta.file_type().is_file() {
        return None;
    }

    let mut buf = Vec::new();
    if file
        .take((MAX_INSTRUCTIONS_BYTES + 1) as u64)
        .read_to_end(&mut buf)
        .is_err()
    {
        return None;
    }
    let truncated = buf.len() > MAX_INSTRUCTIONS_BYTES;
    if truncated {
        buf.truncate(MAX_INSTRUCTIONS_BYTES);
    }
    let mut text = String::from_utf8_lossy(&buf).into_owned();
    if truncated {
        text.push_str("\n\n[... AGENTS.md truncated; read AGENTS.md directly for full text ...]");
    }
    Some(text)
}

/// Open `<chamber>/agent.log` safely (`O_NOFOLLOW`, regular file check) and
/// append a lightweight session separator line before returning the handle for
/// subprocess stdout/stderr redirection.
fn open_agent_log(chamber_dir: &Path, session_num: u32) -> Result<std::fs::File> {
    let path = chamber_dir.join("agent.log");
    #[cfg(unix)]
    let mut file = {
        use std::os::unix::fs::OpenOptionsExt;
        use std::os::unix::io::AsRawFd;
        let f = OpenOptions::new()
            .create(true)
            .append(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(&path)
            .with_context(|| format!("failed to open {}", path.display()))?;
        let meta = f
            .metadata()
            .with_context(|| format!("failed to inspect {}", path.display()))?;
        if !meta.file_type().is_file() {
            anyhow::bail!(
                "refusing to write agent log: {} is not a regular file",
                path.display()
            );
        }
        let fd = f.as_raw_fd();
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags >= 0 {
            let _ = unsafe { libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK) };
        }
        f
    };
    #[cfg(not(unix))]
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .with_context(|| format!("failed to open {}", path.display()))?;

    let ts = local_now().format(DB_TIMESTAMP_FMT);
    let _ = writeln!(file, "\n=== CRYO SESSION #{session_num} ({ts}) ===");
    Ok(file)
}

pub(super) async fn terminate_child_and_group(child: &mut tokio::process::Child, pgid: u32) {
    if pgid > 1 {
        send_signal_group(pgid, libc::SIGTERM);
    } else {
        let _ = child.start_kill();
    }

    let deadline = Instant::now() + Duration::from_secs(2);
    let mut leader_reaped = matches!(child.try_wait(), Ok(Some(_)));
    while Instant::now() < deadline {
        if !leader_reaped && matches!(child.try_wait(), Ok(Some(_))) {
            leader_reaped = true;
        }
        if leader_reaped && (pgid <= 1 || !is_process_group_alive(pgid)) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    if pgid > 1 {
        send_signal_group(pgid, libc::SIGKILL);
    }
    if !leader_reaped {
        let _ = child.start_kill();
        let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
    }
}

pub(super) async fn terminate_group_async(pgid: u32) {
    if pgid <= 1 || !is_process_group_alive(pgid) {
        return;
    }
    send_signal_group(pgid, libc::SIGTERM);
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if !is_process_group_alive(pgid) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    if is_process_group_alive(pgid) {
        send_signal_group(pgid, libc::SIGKILL);
    }
}
