//! Post-call transcript archiving and shared Call Summary generation.
//!
//! When a voice call ends (clean hang-up or mobile disconnect), this module:
//! 1. Persists the full transcript under `<chamber>/calls/<ts>_<caller>_<id>.md`.
//! 2. Summarizes the discussion using the configured OpenAI-compatible
//!    `[summarizer]` endpoint (falling back cleanly to a deterministic excerpt
//!    when unconfigured or unreachable).
//! 3. Writes the summary to `messages/outbox/` with `kind = "call_summary"`
//!    metadata and broadcasts `SseEvent::NewMessage`, so every participant in
//!    the room and the Chamber Agent see it without triggering a spurious wake.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::{Local, NaiveDateTime};
use serde_json::{json, Value};
use tokio::sync::broadcast;

use crate::chamber_status::{call_summary_meta, message_id_for_path};
use crate::hub::state::SseEvent;
use crate::hub::voice::config::SummarizerConfig;
use crate::hub::voice::context::truncate_chars;

#[derive(Debug, Clone)]
pub struct TranscriptTurn {
    pub speaker: String,
    pub text: String,
    pub timestamp: NaiveDateTime,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedTodo {
    pub id: u32,
    pub text: String,
    pub at: String,
}

#[derive(Debug, Clone)]
pub struct CallRecord {
    pub call_id: String,
    pub chamber_id: String,
    pub chamber_dir: PathBuf,
    /// Open directory identity pinned when the voice call started so late
    /// post-call finalization can never recreate a deleted chamber or publish
    /// a stale transcript/summary into a newly created same-name replacement
    /// (Round 64 P2-9).
    pub chamber_dir_pin: Option<crate::lifecycle::ChamberDirPin>,
    pub chamber_name: String,
    /// Chamber reset generation observed when the call started. Finalization
    /// commits transcript + summary only if the chamber is still in this same
    /// generation under the chamber reset lock.
    pub chamber_generation: String,
    pub caller: String,
    pub started_at: NaiveDateTime,
    pub duration_secs: u64,
    pub turns: Vec<TranscriptTurn>,
    pub cited_files: Vec<String>,
    pub cited_urls: Vec<(String, String)>,
    /// New TODOs explicitly scheduled during this voice discussion.
    pub created_todos: Vec<CreatedTodo>,
    /// Optional agent-initiated outbound call request ID / subject when this
    /// session answered a `cryo-agent call` ring.
    pub call_request_id: Option<String>,
    pub call_request_subject: Option<String>,
}

impl CallRecord {
    pub fn has_meaningful_content(&self) -> bool {
        !self.turns.is_empty() || !self.created_todos.is_empty()
    }
}

/// Cryohub v2 post-call finalization: persists full transcript under
/// `<chamber>/calls/<ts>_<caller>_<id>.md`, inserts `kind = 'call_summary'`
/// directly into SQLite `messages` (idempotent on `call_id`), and emits
/// `HubEvent::MessageAdded`.
pub async fn finalize_call_v2(
    v2: std::sync::Arc<crate::hub::v2::V2Runtime>,
    record: CallRecord,
    summarizer: Option<SummarizerConfig>,
) -> Result<Option<String>> {
    if !record.has_meaningful_content() {
        return Ok(None);
    }
    let Ok(expected_gen) = record.chamber_generation.parse::<u64>() else {
        return Ok(None);
    };
    let rec_for_blocking = record.clone();
    let db = std::sync::Arc::clone(&v2.db);
    let inserted = tokio::task::spawn_blocking(move || -> Result<Option<(String, bool)>> {
        let Some(chamber) = db.get_chamber(&rec_for_blocking.chamber_id)? else {
            return Ok(None);
        };
        if chamber.generation != expected_gen {
            return Ok(None);
        }
        let raw_summary = match summarizer {
            Some(cfg) => match summarize_via_llm(&cfg, &rec_for_blocking) {
                Ok(text) if !text.trim().is_empty() => {
                    ensure_created_todos_section(text, &rec_for_blocking.created_todos)
                }
                Ok(_) => fallback_summary(&rec_for_blocking),
                Err(err) => {
                    eprintln!("Voice call summarizer fell back after error: {err:#}");
                    fallback_summary(&rec_for_blocking)
                }
            },
            None => fallback_summary(&rec_for_blocking),
        };
        let summary_body = bound_summary_body(neutralize_local_markdown_links(&raw_summary));
        let transcript_rel = write_transcript_v2(&chamber.dir_path, &rec_for_blocking)?;

        let mut metadata = BTreeMap::new();
        metadata.insert("kind".into(), "call_summary".into());
        metadata.insert("caller".into(), rec_for_blocking.caller.clone());
        metadata.insert(
            "duration_secs".into(),
            rec_for_blocking.duration_secs.to_string(),
        );
        metadata.insert("call_id".into(), rec_for_blocking.call_id.clone());
        metadata.insert(
            "started_at".into(),
            rec_for_blocking
                .started_at
                .format("%Y-%m-%dT%H:%M:%S")
                .to_string(),
        );
        let ended_at = rec_for_blocking.started_at
            + chrono::Duration::seconds(rec_for_blocking.duration_secs.min(i64::MAX as u64) as i64);
        metadata.insert(
            "ended_at".into(),
            ended_at.format("%Y-%m-%dT%H:%M:%S").to_string(),
        );
        metadata.insert(
            "created_todos_count".into(),
            rec_for_blocking.created_todos.len().to_string(),
        );
        metadata.insert("transcript".into(), transcript_rel.clone());
        if let Some(ref req_id) = rec_for_blocking.call_request_id {
            metadata.insert("call_request_id".into(), req_id.clone());
        }

        let subject = match &rec_for_blocking.call_request_subject {
            Some(topic) => format!(
                "Agent call: {} ({})",
                topic,
                format_duration(rec_for_blocking.duration_secs)
            ),
            None => format!(
                "Voice call with {} ({})",
                rec_for_blocking.caller,
                format_duration(rec_for_blocking.duration_secs)
            ),
        };

        let mut msg = crate::db::messages::NewMessage::outbound(
            &rec_for_blocking.chamber_id,
            "voice",
            &summary_body,
        );
        msg.subject = subject;
        msg.kind = crate::db::messages::MessageKind::CallSummary;
        msg.metadata = metadata;

        // Re-verify expected_gen AND call_id idempotency atomically inside one
        // BEGIN IMMEDIATE transaction so a reset or deletion occurring during
        // LLM summarization can never repopulate the chamber.
        match db.insert_call_summary_if_generation(&msg, &rec_for_blocking.call_id, expected_gen) {
            Ok((saved, newly_inserted)) => Ok(Some((saved.id, newly_inserted))),
            Err(crate::db::DbError::Conflict(_)) | Err(crate::db::DbError::NotFound(_)) => {
                let _ = std::fs::remove_file(chamber.dir_path.join(&transcript_rel));
                Ok(None)
            }
            Err(err) => Err(err.into()),
        }
    })
    .await??;

    if let Some((ref message_id, newly_inserted)) = inserted {
        if newly_inserted {
            v2.supervisor
                .events()
                .emit(crate::supervisor::HubEvent::MessageAdded {
                    chamber_id: record.chamber_id,
                    message_id: message_id.clone(),
                    direction: crate::db::messages::MessageDirection::Out,
                });
        }
    }
    Ok(inserted.map(|(id, _)| id))
}

/// Cryohub v2 post-call finalization for Discuss-only Visitors: saves the call
/// summary and full Markdown transcript strictly in SQLite `visitor_calls`
/// bound to `(chamber_id, token_id)`. Never touches `messages`, `<chamber>/calls/`,
/// or SSE broadcasts, so Discuss visitor calls stay 100% private to that visitor.
pub async fn finalize_visitor_call_v2(
    v2: std::sync::Arc<crate::hub::v2::V2Runtime>,
    token_id: String,
    record: CallRecord,
    summarizer: Option<SummarizerConfig>,
) -> Result<Option<String>> {
    if !record.has_meaningful_content() {
        return Ok(None);
    }
    let Ok(expected_gen) = record.chamber_generation.parse::<u64>() else {
        return Ok(None);
    };
    let rec_for_blocking = record.clone();
    let db = std::sync::Arc::clone(&v2.db);
    let saved = tokio::task::spawn_blocking(move || -> Result<Option<String>> {
        let Some(chamber) = db.get_chamber(&rec_for_blocking.chamber_id)? else {
            return Ok(None);
        };
        if chamber.generation != expected_gen {
            return Ok(None);
        }
        let raw_summary = match summarizer {
            Some(cfg) => match summarize_via_llm(&cfg, &rec_for_blocking) {
                Ok(text) if !text.trim().is_empty() => text,
                Ok(_) => fallback_summary(&rec_for_blocking),
                Err(err) => {
                    eprintln!("Visitor voice call summarizer fell back after error: {err:#}");
                    fallback_summary(&rec_for_blocking)
                }
            },
            None => fallback_summary(&rec_for_blocking),
        };
        let summary_body = bound_summary_body(neutralize_local_markdown_links(&raw_summary));
        let transcript = render_transcript_markdown(&rec_for_blocking);
        let started_at = rec_for_blocking
            .started_at
            .format("%Y-%m-%dT%H:%M:%S")
            .to_string();
        match db.insert_visitor_call_if_generation(
            &rec_for_blocking.chamber_id,
            &token_id,
            &rec_for_blocking.call_id,
            &rec_for_blocking.caller,
            &started_at,
            rec_for_blocking.duration_secs,
            &summary_body,
            &transcript,
            expected_gen,
        ) {
            Ok((row, _)) => Ok(Some(row.id)),
            Err(
                crate::db::DbError::Conflict(_)
                | crate::db::DbError::NotFound(_)
                | crate::db::DbError::Unauthorized(_),
            ) => Ok(None),
            Err(err) => Err(err.into()),
        }
    })
    .await??;
    Ok(saved)
}

fn write_transcript_v2(chamber_dir: &std::path::Path, record: &CallRecord) -> Result<String> {
    use std::io::Write as _;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let calls_dir = chamber_dir.join("calls");
    if let Ok(meta) = std::fs::symlink_metadata(&calls_dir) {
        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
            anyhow::bail!("calls directory is not a regular directory");
        }
    } else {
        std::fs::create_dir_all(&calls_dir)?;
        let _ = std::fs::set_permissions(&calls_dir, std::fs::Permissions::from_mode(0o700));
    }
    let ts = record.started_at.format("%Y-%m-%dT%H-%M-%S").to_string();
    let safe_caller: String = record
        .caller
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .take(32)
        .collect();
    let caller_part = if safe_caller.is_empty() {
        "caller"
    } else {
        &safe_caller
    };
    let short_id = &record.call_id[..record.call_id.len().min(8)];
    let filename = format!("{ts}_{caller_part}_{short_id}.md");
    let target = calls_dir.join(&filename);
    let body = render_transcript_markdown(record);
    let tmp = calls_dir.join(format!(
        ".transcript.tmp.{}.{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&tmp)?;
    if let Err(err) = f.write_all(body.as_bytes()).and_then(|()| f.sync_all()) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err.into());
    }
    drop(f);
    let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    if let Err(err) = std::fs::rename(&tmp, &target) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err.into());
    }
    Ok(format!("calls/{filename}"))
}

/// Persist transcript + shared Call Summary outbox message.
/// Returns `Ok(Some(message_id))` when a summary was written, or `Ok(None)` if
/// the call ended with no conversation turns or delegated tasks.
pub async fn finalize_call(
    record: CallRecord,
    summarizer: Option<SummarizerConfig>,
    tx: broadcast::Sender<SseEvent>,
) -> Result<Option<String>> {
    if !record.has_meaningful_content() {
        return Ok(None);
    }

    // Run optional remote LLM summarization first (pure read of `record` in
    // memory, no disk writes yet), then acquire the chamber reset lock once to
    // verify the chamber has not been reset and commit transcript + summary
    // together atomically within the same generation.
    let rec_for_blocking = record.clone();
    let committed = tokio::task::spawn_blocking(
        move || -> Result<Option<(String, crate::message::Message)>> {
            let raw_summary = match summarizer {
                Some(cfg) => match summarize_via_llm(&cfg, &rec_for_blocking) {
                    Ok(text) if !text.trim().is_empty() => {
                        ensure_created_todos_section(text, &rec_for_blocking.created_todos)
                    }
                    Ok(_) => fallback_summary(&rec_for_blocking),
                    Err(err) => {
                        eprintln!("Voice call summarizer fell back after error: {err:#}");
                        fallback_summary(&rec_for_blocking)
                    }
                },
                None => fallback_summary(&rec_for_blocking),
            };

            // Verify chamber identity and project existence BEFORE and AFTER
            // acquiring `.cryo/.reset.lock` without ever recreating a deleted
            // chamber directory so late post-call summaries never resurrect a
            // deleted chamber or leak into a recreated same-name replacement
            // (Round 64 P2-9). Use `verify_checked` so transient I/O errors
            // propagate into bounded retry instead of permanently discarding
            // the summary (Round 84 P2-5).
            if let Some(ref pin) = rec_for_blocking.chamber_dir_pin {
                if !pin.verify_checked("before acquiring reset lock for voice summary")? {
                    eprintln!(
                        "[voice] chamber {} was deleted or replaced during call {}; skipping stale summary publication",
                        rec_for_blocking.chamber_name, rec_for_blocking.call_id
                    );
                    return Ok(None);
                }
            }
            let target_dir = rec_for_blocking
                .chamber_dir_pin
                .as_ref()
                .map(|pin| pin.canonical_path())
                .unwrap_or(rec_for_blocking.chamber_dir.as_path());
            let Some(_reset_lock) =
                crate::lifecycle::chamber_reset_lock_in_existing_dir(target_dir)?
            else {
                eprintln!(
                    "[voice] chamber {} disappeared before voice summary lock; skipping stale summary publication",
                    rec_for_blocking.chamber_name
                );
                return Ok(None);
            };
            let pinned = match rec_for_blocking.chamber_dir_pin.as_ref() {
                Some(pin) => {
                    if !pin.verify_checked("under reset lock for voice summary")? {
                        eprintln!(
                            "[voice] chamber {} changed identity during call {}; skipping stale summary publication",
                            rec_for_blocking.chamber_name, rec_for_blocking.call_id
                        );
                        return Ok(None);
                    }
                    pin.clone()
                }
                None => match crate::lifecycle::ChamberDirPin::capture(target_dir) {
                    Ok(pin) => pin,
                    Err(err) => {
                        if err.chain().any(|c| {
                            c.downcast_ref::<std::io::Error>().is_some_and(
                                crate::lifecycle::is_confirmed_dir_absence_or_type_mismatch,
                            )
                        }) {
                            eprintln!(
                                "[voice] chamber {} disappeared before voice summary pin; skipping stale summary publication",
                                rec_for_blocking.chamber_name
                            );
                            return Ok(None);
                        }
                        return Err(err).context("capture chamber pin for voice summary");
                    }
                },
            };
            if !crate::lifecycle::verify_chamber_config_present_under_reset_lock(
                &pinned,
                &_reset_lock,
            )? {
                eprintln!(
                    "[voice] chamber {} lost cryo.toml during call {}; skipping stale summary publication",
                    rec_for_blocking.chamber_name, rec_for_blocking.call_id
                );
                return Ok(None);
            }
            // Enforce the shared reset recovery barrier under `.reset.lock` so
            // a voice summary can NEVER be written or broadcast onto a chamber
            // with an interrupted reset whose old mailbox is still pending
            // archival (Round 81 P2-2).
            if crate::lifecycle::has_pending_reset_marker_in_pin(&pinned)? {
                eprintln!(
                    "[voice] chamber {} has a pending interrupted reset during call {}; skipping summary publication",
                    rec_for_blocking.chamber_name, rec_for_blocking.call_id
                );
                return Ok(None);
            }
            // Use `chamber_generation_checked` so unreadable/corrupt
            // `.cryo/generation` fails closed instead of collapsing to `""`
            // (Round 68 P2-15).
            let current_gen =
                match crate::lifecycle::chamber_generation_checked(pinned.canonical_path()) {
                    Ok(g) => g,
                    Err(err) => {
                        eprintln!(
                            "[voice] chamber {} generation unreadable during call {} ({err:#}); refusing summary publication",
                            rec_for_blocking.chamber_name, rec_for_blocking.call_id
                        );
                        return Err(err);
                    }
                };
            if current_gen != rec_for_blocking.chamber_generation {
                eprintln!(
                    "[voice] chamber {} was reset during call {}; skipping stale summary publication",
                    rec_for_blocking.chamber_name, rec_for_blocking.call_id
                );
                return Ok(None);
            }

            let summary_body = bound_summary_body(neutralize_local_markdown_links(&raw_summary));

            // Write transcript strictly through the retained directory FD so a
            // concurrent replacement can never redirect or recreate a removed
            // chamber (Round 68 P2-16).
            let transcript_rel = write_transcript_in_pinned_dir(&pinned, &rec_for_blocking)?;

            // Re-verify chamber pin and generation immediately before
            // publishing the associated summary message (Round 68 P2-16,
            // Round 84 P2-5).
            if !pinned.verify_checked("before publishing voice call summary message")?
                || !crate::lifecycle::verify_chamber_config_present_under_reset_lock(
                    &pinned,
                    &_reset_lock,
                )?
            {
                eprintln!(
                    "[voice] chamber {} changed identity after transcript write for call {}; skipping summary publication",
                    rec_for_blocking.chamber_name, rec_for_blocking.call_id
                );
                return Ok(None);
            }
            if crate::lifecycle::has_pending_reset_marker_in_pin(&pinned)?
                || crate::lifecycle::chamber_generation_checked(pinned.canonical_path())?
                    != rec_for_blocking.chamber_generation
            {
                eprintln!(
                    "[voice] chamber {} was reset after transcript write for call {}; skipping summary publication",
                    rec_for_blocking.chamber_name, rec_for_blocking.call_id
                );
                return Ok(None);
            }

            let mut metadata = BTreeMap::new();
            metadata.insert("kind".into(), "call_summary".into());
            metadata.insert("caller".into(), rec_for_blocking.caller.clone());
            metadata.insert(
                "duration_secs".into(),
                rec_for_blocking.duration_secs.to_string(),
            );
            metadata.insert("call_id".into(), rec_for_blocking.call_id.clone());
            metadata.insert(
                "started_at".into(),
                rec_for_blocking
                    .started_at
                    .format("%Y-%m-%dT%H:%M:%S")
                    .to_string(),
            );
            let ended_at = rec_for_blocking.started_at
                + chrono::Duration::seconds(
                    rec_for_blocking.duration_secs.min(i64::MAX as u64) as i64,
                );
            metadata.insert(
                "ended_at".into(),
                ended_at.format("%Y-%m-%dT%H:%M:%S").to_string(),
            );
            metadata.insert(
                "created_todos_count".into(),
                rec_for_blocking.created_todos.len().to_string(),
            );
            metadata.insert("transcript".into(), transcript_rel);
            if let Some(ref req_id) = rec_for_blocking.call_request_id {
                metadata.insert("call_request_id".into(), req_id.clone());
            }

            let subject = match &rec_for_blocking.call_request_subject {
                Some(topic) => format!(
                    "Agent call: {} ({})",
                    topic,
                    format_duration(rec_for_blocking.duration_secs)
                ),
                None => format!(
                    "Voice call with {} ({})",
                    rec_for_blocking.caller,
                    format_duration(rec_for_blocking.duration_secs)
                ),
            };
            let msg = crate::message::Message {
                from: "voice".into(),
                subject,
                body: summary_body,
                timestamp: Local::now().naive_local(),
                metadata,
                is_question: false,
            };

            // Checked, pinned idempotency on `(kind == "call_summary", call_id)`:
            // scans `messages/outbox` and `messages/outbox/archive` through
            // retained directory pins, propagates inspection errors (never
            // failing open into a duplicate summary), and durably syncs the
            // containing directory before confirming a reused summary receipt
            // (Round 83 P2-5, Round 84 P2-6, P2-7).
            let existing_outbox = crate::channel::MessageStore::find_outbox_receipt_in_pin(
                &pinned,
                MAX_SUMMARY_RECEIPT_BYTES,
                Some(sync_summary_receipt_dir),
                |m| {
                    m.metadata.get("kind").map(String::as_str) == Some("call_summary")
                        && m.metadata.get("call_id").map(String::as_str)
                            == Some(rec_for_blocking.call_id.as_str())
                },
            )?;
            if let Some((existing_path, existing_msg)) = existing_outbox {
                if !pinned.verify_checked("after confirming reused voice call summary")?
                    || !crate::lifecycle::verify_chamber_config_present_under_reset_lock(
                        &pinned,
                        &_reset_lock,
                    )?
                    || crate::lifecycle::has_pending_reset_marker_in_pin(&pinned)?
                    || crate::lifecycle::chamber_generation_checked(pinned.canonical_path())?
                        != rec_for_blocking.chamber_generation
                {
                    return Ok(None);
                }
                let id = message_id_for_path("outbox", &existing_path);
                return Ok(Some((id, existing_msg)));
            }

            let written = crate::channel::MessageStore::write_outbox_in_pin(&pinned, &msg)?;
            let id = message_id_for_path("outbox", &written);
            Ok(Some((id, msg)))
        },
    )
    .await??;

    let Some((id, msg)) = committed else {
        return Ok(None);
    };
    let call_meta = call_summary_meta(&msg).map(Box::new);
    let _ = tx.send(SseEvent::NewMessage {
        id: id.clone(),
        chamber_id: record.chamber_id,
        direction: "outbox".into(),
        from: msg.from,
        subject: msg.subject,
        body: msg.body,
        timestamp: msg.timestamp.format("%Y-%m-%dT%H:%M:%S").to_string(),
        is_question: false,
        thread_id: None,
        shared_from: None,
        kind: Some("call_summary".into()),
        call_meta,
        call_request: None,
    });
    Ok(Some(id))
}

/// Default bounded backoff schedule for deferred voice call summary retries
/// when immediate post-call finalization hits a transient contention or I/O
/// error (such as a concurrent `.config.lock` settings update) (Round 83 P2-5).
pub(crate) const DEFAULT_SUMMARY_RETRY_DELAYS: &[Duration] = &[
    Duration::from_millis(250),
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
];

/// Maximum bytes read when verifying an existing outbox summary receipt, and
/// matching summary body cap (far below the read limit) so no summary written
/// by `finalize_call` can ever be skipped by its receipt reader (Round 85 P2-9).
const MAX_SUMMARY_RECEIPT_BYTES: u64 = 1024 * 1024;
const MAX_SUMMARY_BODY_BYTES: usize = 256 * 1024;
/// Bounded header prefix inspected when verifying a transcript's full
/// `- **Call ID:**` line so arbitrarily large transcripts (> 4 MiB) are always
/// recognized in O(1) without rejecting them for size (Round 85 P2-9).
const TRANSCRIPT_HEADER_PREFIX_BYTES: u64 = 8 * 1024;

fn bound_summary_body(body: String) -> String {
    if body.len() <= MAX_SUMMARY_BODY_BYTES {
        return body;
    }
    const SUFFIX: &str = "\n\n_…summary truncated; see full call transcript._";
    let cap = MAX_SUMMARY_BODY_BYTES.saturating_sub(SUFFIX.len());
    let mut end = cap.min(body.len());
    while end > 0 && !body.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = body[..end].trim_end().to_string();
    out.push_str(SUFFIX);
    out
}

#[cfg(test)]
pub(crate) static TEST_SUMMARY_REUSE_SYNC_CALLS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<PathBuf, usize>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

#[cfg(test)]
pub(crate) static TEST_SUMMARY_REUSE_SYNC_FAILURES: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<PathBuf, usize>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

#[cfg(test)]
pub(crate) static TEST_DEFERRED_FINALIZE_ATTEMPTS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, usize>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

#[cfg(test)]
pub(crate) static TEST_DEFERRED_FINALIZE_FIRST_FAILURE: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, std::sync::Arc<tokio::sync::Notify>>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

#[cfg(test)]
type SummaryReuseSyncHook = Box<dyn FnOnce(&std::path::Path) + Send>;

#[cfg(test)]
pub(crate) static TEST_ON_SUMMARY_REUSE_SYNC_HOOKS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<PathBuf, SummaryReuseSyncHook>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

fn sync_summary_receipt_dir(dir_pin: &crate::lifecycle::ChamberDirPin) -> Result<()> {
    #[cfg(test)]
    {
        let dir_path = dir_pin.canonical_path().to_path_buf();
        if let Ok(mut calls) = TEST_SUMMARY_REUSE_SYNC_CALLS.lock() {
            *calls.entry(dir_path.clone()).or_insert(0) += 1;
        }
        let hook = TEST_ON_SUMMARY_REUSE_SYNC_HOOKS
            .lock()
            .ok()
            .and_then(|mut map| map.remove(&dir_path));
        if let Some(hook) = hook {
            hook(&dir_path);
        }
        let should_fail = TEST_SUMMARY_REUSE_SYNC_FAILURES
            .lock()
            .ok()
            .and_then(|mut map| {
                let remaining = map.get_mut(&dir_path)?;
                if *remaining > 0 {
                    *remaining -= 1;
                    let rem = *remaining;
                    if rem == 0 {
                        map.remove(&dir_path);
                    }
                    Some(true)
                } else {
                    None
                }
            })
            .unwrap_or(false);
        if should_fail {
            #[cfg(unix)]
            return Err(std::io::Error::from_raw_os_error(libc::EIO))
                .context("injected summary receipt reuse dir sync failure");
            #[cfg(not(unix))]
            return Err(std::io::Error::other(
                "injected summary receipt reuse dir sync failure",
            ))
            .context("injected summary receipt reuse dir sync failure");
        }
    }
    dir_pin
        .sync_dir()
        .context("sync pinned directory for reused voice call receipt")
}

/// Spawn a bounded background retry task for [`finalize_call`] retaining the
/// `CallRecord` across transient pre-publication errors (revalidating pin,
/// generation, pending reset marker, and `call_id` idempotency on every
/// attempt) so transcripts and summaries are never silently discarded during
/// transient settings contention (Round 83 P2-5).
pub(crate) fn spawn_deferred_finalize_call(
    record: CallRecord,
    summarizer: Option<SummarizerConfig>,
    tx: broadcast::Sender<SseEvent>,
    retry_delays: Vec<Duration>,
) -> tokio::task::JoinHandle<Option<String>> {
    tokio::spawn(async move {
        let short_id = record.call_id.chars().take(8).collect::<String>();
        for delay in retry_delays {
            tokio::time::sleep(delay).await;
            #[cfg(test)]
            if let Ok(mut attempts) = TEST_DEFERRED_FINALIZE_ATTEMPTS.lock() {
                *attempts.entry(record.call_id.clone()).or_insert(0) += 1;
            }
            match finalize_call(record.clone(), summarizer.clone(), tx.clone()).await {
                Ok(Some(id)) => {
                    eprintln!("[voice:{short_id}] deferred voice call summary finalized ({id})");
                    return Some(id);
                }
                Ok(None) => return None,
                Err(err) => {
                    eprintln!(
                        "[voice:{short_id}] deferred voice call summary retry failed: {err:#}"
                    );
                    #[cfg(test)]
                    if let Ok(mut map) = TEST_DEFERRED_FINALIZE_FIRST_FAILURE.lock() {
                        if let Some(notify) = map.remove(&record.call_id) {
                            notify.notify_waiters();
                        }
                    }
                }
            }
        }
        None
    })
}

fn transcript_matches_call_id(bytes: &[u8], call_id: &str) -> bool {
    let text = match std::str::from_utf8(bytes) {
        Ok(s) => s,
        // A bounded prefix read of a multi-megabyte UTF-8 transcript can slice
        // a multibyte codepoint at the exact `TRANSCRIPT_HEADER_PREFIX_BYTES`
        // cutoff (`error_len().is_none()`); inspect the complete UTF-8 prefix.
        Err(e) if e.error_len().is_none() => {
            std::str::from_utf8(&bytes[..e.valid_up_to()]).unwrap_or("")
        }
        Err(_) => return false,
    };
    let expected_line = format!("- **Call ID:** {call_id}");
    text.lines()
        .take(16)
        .any(|line| line.trim() == expected_line)
}

fn render_transcript_markdown(record: &CallRecord) -> String {
    let mut doc = format!(
        "# Voice Call Transcript — {}\n\n- **Caller:** {}\n- **Started:** {}\n- **Duration:** {}\n- **Call ID:** {}\n\n",
        record.chamber_name,
        record.caller,
        record.started_at.format("%Y-%m-%d %H:%M:%S"),
        format_duration(record.duration_secs),
        record.call_id,
    );

    if !record.cited_files.is_empty() {
        doc.push_str("## Files Referenced\n");
        for f in &record.cited_files {
            doc.push_str(&format!("- `{f}`\n"));
        }
        doc.push('\n');
    }

    if !record.cited_urls.is_empty() {
        doc.push_str("## Web References\n");
        for (title, url) in &record.cited_urls {
            doc.push_str(&format!("- [{title}]({url})\n"));
        }
        doc.push('\n');
    }

    if !record.created_todos.is_empty() {
        doc.push_str("## New TODOs from This Discussion\n");
        for todo in &record.created_todos {
            doc.push_str(&format!("- [ ] #{} ({}) {}\n", todo.id, todo.at, todo.text));
        }
        doc.push('\n');
    }

    doc.push_str("## Transcript\n\n");
    for turn in &record.turns {
        doc.push_str(&format!(
            "**{}** _{}_:\n{}\n\n",
            turn.speaker,
            turn.timestamp.format("%H:%M:%S"),
            turn.text.trim()
        ));
    }
    doc
}

fn write_transcript_in_pinned_dir(
    dir_pin: &crate::lifecycle::ChamberDirPin,
    record: &CallRecord,
) -> Result<String> {
    let calls_pin = dir_pin.open_or_create_child_dir_pin("calls")?;
    dir_pin.verify_child_dir_pin(&calls_pin, "calls", "preparing voice call transcript")?;
    let ts = record.started_at.format("%Y-%m-%dT%H-%M-%S");
    let safe_caller = sanitize_slug(&record.caller);
    let full_sanitized_id: String = record
        .call_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    let short_id: String = full_sanitized_id.chars().take(8).collect();
    let primary_name = format!("{ts}_{safe_caller}_{short_id}.md");
    let fallback_name = format!("{ts}_{safe_caller}_{full_sanitized_id}.md");
    let candidates: Vec<String> = if fallback_name == primary_name {
        vec![primary_name]
    } else {
        vec![primary_name, fallback_name]
    };

    let doc = render_transcript_markdown(record);

    // For each candidate filename (8-char short ID first, then full-ID
    // fallback): inspect header prefix in O(1) (never failing on large
    // transcripts, Round 85 P2-9), reuse ONLY after syncing `calls/` and
    // re-verifying BOTH `(dev, ino)` AND the full `- **Call ID:**` header
    // (Round 85 P2-11), and publish via expected-absence CAS (`expected_prior:
    // None`) so a concurrent writer creating a colliding file right before
    // rename can NEVER be overwritten (Round 85 P2-10).
    for candidate in &candidates {
        for attempt in 0..2 {
            match calls_pin
                .read_child_file_prefix_with_id(candidate, TRANSCRIPT_HEADER_PREFIX_BYTES)?
            {
                Some((prefix, file_id)) => {
                    if transcript_matches_call_id(&prefix, &record.call_id) {
                        sync_summary_receipt_dir(&calls_pin)?;
                        dir_pin.verify_child_dir_pin(
                            &calls_pin,
                            "calls",
                            "after syncing reused voice call transcript",
                        )?;
                        let Some((current_prefix, current_id)) = calls_pin
                            .read_child_file_prefix_with_id(
                                candidate,
                                TRANSCRIPT_HEADER_PREFIX_BYTES,
                            )?
                        else {
                            // Vanished concurrently; retry this candidate once.
                            continue;
                        };
                        if current_id == file_id
                            && transcript_matches_call_id(&current_prefix, &record.call_id)
                        {
                            return Ok(format!("calls/{candidate}"));
                        }
                        if attempt == 1 {
                            anyhow::bail!(
                                "transcript receipt at calls/{candidate} changed concurrently during durability confirmation"
                            );
                        }
                        continue;
                    }
                    // Existing file belongs to a different call_id; never
                    // overwrite it — advance to the next candidate filename.
                    break;
                }
                None => {
                    if calls_pin
                        .publish_child_file_if_matches_with_sync(
                            candidate,
                            None,
                            doc.as_bytes(),
                            0o600,
                            &crate::lifecycle::ChamberDirPin::sync_dir,
                        )?
                        .is_some()
                    {
                        return Ok(format!("calls/{candidate}"));
                    }
                    // Expected-absence CAS conflicted (a file appeared right
                    // before rename): loop once to inspect the newly present
                    // file and either reuse a verified receipt or fall back to
                    // the full-ID filename.
                }
            }
        }
    }

    anyhow::bail!(
        "refusing to overwrite unrelated transcript object at calls/{}",
        candidates.last().map(String::as_str).unwrap_or("")
    )
}

fn summarize_via_llm(cfg: &SummarizerConfig, record: &CallRecord) -> Result<String> {
    let base = cfg.base_url.trim_end_matches('/');
    let url = format!("{base}/chat/completions");
    let timeout = Duration::from_secs(cfg.timeout_secs.clamp(3, 60));
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .build()
        .new_agent();

    let mut transcript = String::new();
    for turn in &record.turns {
        transcript.push_str(&format!("{}: {}\n", turn.speaker, turn.text.trim()));
    }
    let transcript = truncate_chars(&transcript, 14_000);

    let mut extras = String::new();
    if !record.cited_files.is_empty() {
        extras.push_str(&format!(
            "\nFiles inspected: {}",
            record.cited_files.join(", ")
        ));
    }
    if !record.cited_urls.is_empty() {
        let links: Vec<String> = record
            .cited_urls
            .iter()
            .map(|(t, u)| format!("[{t}]({u})"))
            .collect();
        extras.push_str(&format!("\nWeb links: {}", links.join(", ")));
    }
    if !record.created_todos.is_empty() {
        let items: Vec<String> = record
            .created_todos
            .iter()
            .map(|t| format!("#{} ({}) {}", t.id, t.at, t.text))
            .collect();
        extras.push_str(&format!(
            "\nNew TODOs queued during this discussion: {}",
            items.join("; ")
        ));
    }

    let prompt = format!(
        "Summarize this technical voice call about project \"{}\" with caller \"{}\".\n\
         Match the primary language used in the conversation.\n\
         Keep it concise and scannable in Markdown with at most 3 short sections:\n\
         - **Topics & Takeaways** (2-5 crisp bullets with concrete technical details)\n\
         - **New TODOs** (explicit checklist `- [ ] ...` of every new TODO queued or action item agreed during this discussion; omit only if none)\n\
         - **References** (only if files or URLs were cited)\n\n\
         Transcript:\n{transcript}{extras}",
        record.chamber_name, record.caller
    );

    let payload = json!({
        "model": cfg.model,
        "temperature": 0.2,
        "messages": [
            {
                "role": "system",
                "content": "You write crisp, factual engineering call notes for a shared project room."
            },
            {
                "role": "user",
                "content": prompt
            }
        ]
    });

    let raw = agent
        .post(&url)
        .header("Authorization", &format!("Bearer {}", cfg.api_key))
        .header("Content-Type", "application/json")
        .send(serde_json::to_string(&payload)?)?
        .into_body()
        .read_to_string()?;
    let val: Value = serde_json::from_str(&raw)?;

    let content = val
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    Ok(content)
}

/// Clean deterministic fallback when `[summarizer]` is absent or fails.
pub fn fallback_summary(record: &CallRecord) -> String {
    let mut out = format!(
        "**Voice call with {}** ({}, {} turns)\n\n",
        record.caller,
        format_duration(record.duration_secs),
        record.turns.len()
    );

    if !record.turns.is_empty() {
        out.push_str("**Highlights**\n");
        for turn in record.turns.iter().take(6) {
            out.push_str(&format!(
                "- **{}:** {}\n",
                turn.speaker,
                truncate_chars(turn.text.trim(), 160)
            ));
        }
        if record.turns.len() > 6 {
            out.push_str(&format!(
                "- _…and {} more turns in the full transcript._\n",
                record.turns.len() - 6
            ));
        }
        out.push('\n');
    }

    if !record.cited_files.is_empty() {
        out.push_str("**Files referenced:** ");
        let formatted: Vec<String> = record
            .cited_files
            .iter()
            .map(|f| format!("`{f}`"))
            .collect();
        out.push_str(&formatted.join(", "));
        out.push_str("\n\n");
    }

    if !record.cited_urls.is_empty() {
        out.push_str("**Web links:**\n");
        for (title, url) in &record.cited_urls {
            out.push_str(&format!("- [{title}]({url})\n"));
        }
        out.push('\n');
    }

    if !record.created_todos.is_empty() {
        out.push_str(&format_created_todos_block(&record.created_todos));
    }

    neutralize_local_markdown_links(out.trim())
}

fn format_created_todos_block(todos: &[CreatedTodo]) -> String {
    let mut out = String::from("**New TODOs:**\n");
    for todo in todos {
        out.push_str(&format!("- [ ] #{} ({}) {}\n", todo.id, todo.at, todo.text));
    }
    out.trim_end().to_string()
}

fn ensure_created_todos_section(summary: String, todos: &[CreatedTodo]) -> String {
    if todos.is_empty() {
        return summary;
    }
    let lower = summary.to_ascii_lowercase();
    let has_all_ids = todos.iter().all(|t| lower.contains(&format!("#{}", t.id)));
    if has_all_ids && lower.contains("todo") {
        return summary;
    }
    format!(
        "{}\n\n{}",
        summary.trim_end(),
        format_created_todos_block(todos)
    )
}

/// Break any inline markdown link whose destination is not an `http://` or
/// `https://` URL (inserting a space between `]` and `(`) so untrusted voice
/// call transcripts or pasted notes can never be parsed as local chamber
/// attachment links by downstream renderers.
pub fn neutralize_local_markdown_links(body: &str) -> String {
    let mut out = body.to_string();
    for _ in 0..8 {
        let links = crate::attachments::markdown_links(&out);
        let mut break_positions: Vec<usize> = Vec::new();
        for link in links {
            let target = out[link.span.clone()].trim();
            let lower = target.to_ascii_lowercase();
            if lower.starts_with("http://") || lower.starts_with("https://") {
                continue;
            }
            // `markdown_links` guarantees `](` immediately precedes any leading
            // whitespace before `link.span.start`.
            let prefix = out[..link.span.start].trim_end();
            if prefix.ends_with("](") {
                // Insert a space between `]` and `(`.
                break_positions.push(prefix.len() - 1);
            }
        }
        if break_positions.is_empty() {
            break;
        }
        break_positions.sort_unstable();
        break_positions.dedup();
        for pos in break_positions.into_iter().rev() {
            out.insert(pos, ' ');
        }
    }
    out
}

pub fn format_duration(secs: u64) -> String {
    let mins = secs / 60;
    let rem = secs % 60;
    if mins == 0 {
        format!("{rem}s")
    } else if rem == 0 {
        format!("{mins}m")
    } else {
        format!("{mins}m {rem}s")
    }
}

fn sanitize_slug(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .take(24)
        .collect();
    if cleaned.trim_matches('_').is_empty() {
        "caller".to_string()
    } else {
        cleaned
    }
}
