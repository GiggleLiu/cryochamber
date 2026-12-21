//! Legacy v1 snapshot loading and transactional SQLite importers (chambers,
//! sessions, messages, TODOs, feedback, call requests, tokens, and push store).

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Component, Path, PathBuf};

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Local, NaiveDateTime};
use rusqlite::{params, Connection};
use serde::Deserialize;

use crate::call_request::{
    apply_claim_release_to_prior, is_valid_request_id, CallRequest, CallRequestStatus,
    UnansweredReason,
};
use crate::config::CryoConfig;
use crate::db::chambers::{insert_chamber_conn, ChamberStatus, NewChamber};
use crate::db::feedback::promotion_todo_op_id;
use crate::db::messages::{insert_message_conn, MessageDirection, MessageKind, NewMessage};
use crate::db::push::VapidKeypair;
use crate::db::todos::{parse_legacy_due_at, parse_retry_text, schedule_retry_todo_conn};
use crate::db::tokens::V1InviteImport;
use crate::db::{now_timestamp, Db, DbError, DbResult, DB_TIMESTAMP_FMT};
use crate::feedback::{FeedbackItem, FeedbackSource, FeedbackStatus};
use crate::hub::discovery::canonical_scope;
use crate::hub::tokens::{load_tokens, tokens_tx_dir_exists, TokenFile};
use crate::lifecycle::ChamberDirPin;
use crate::message::{self, Message};
use crate::persistence::check_no_interrupted_cas_isolation;
use crate::state::CryoState;
use crate::todo::TodoItem;

use super::fs_ops::{
    inspect_optional_regular_file, normalize_lexical, open_child_dir_chain, read_pinned_file_meta,
    read_pinned_rel_meta, REPLY_OBLIGATION_FILE,
};
use super::{DiscoveredV1Chamber, V1MigrationReport};

const REPLY_OBLIGATION_RECEIPT_KEY: &str = "reply_obligation";

fn default_delivered() -> bool {
    true
}

/// Mirror of v1 `daemon/inbox.rs` `Obligation` schema so corrupt non-boolean
/// `delivered` fields and multi-component filenames fail closed identically to v1.
#[derive(Debug, Deserialize)]
pub(super) struct LegacyReplyObligation {
    pub id: String,
    pub filenames: Vec<String>,
    #[serde(default = "default_delivered")]
    pub delivered: bool,
}

impl LegacyReplyObligation {
    fn validate(&self) -> Result<()> {
        // Explicit read preserves historical boolean type validation without dead-code warnings.
        let _ = self.delivered;
        if self.id.trim().is_empty() {
            bail!("Invalid empty id in reply obligation");
        }
        let valid_names = self.filenames.iter().all(|name| {
            let p = Path::new(name);
            p.components().count() == 1
                && matches!(p.components().next(), Some(Component::Normal(_)))
        });
        if !valid_names {
            bail!("Invalid filename in reply obligation");
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize)]
struct LegacyPushStoreFile {
    vapid_pkcs8_b64: String,
    vapid_public_key_b64: String,
    #[serde(default)]
    next_revision: u64,
    #[serde(default)]
    subscriptions: Vec<crate::hub::voice::push::PushSubscription>,
}

pub(super) struct ValidatedChamberSnapshot {
    pub legacy_id: String,
    pub slug: String,
    pub display_name: String,
    pub target_dir: PathBuf,
    pub cfg: CryoConfig,
    pub external_watch_dirs: Vec<PathBuf>,
    pub project_dirs: Vec<PathBuf>,
    pub status: ChamberStatus,
    pub completed: bool,
    pub historical_session_num: u32,
    pub pending_inbox: Vec<(String, Message)>,
    pub archived_inbox: Vec<(String, Message)>,
    /// Delivered outbox (`outbox/` + `outbox/archive/`): eligible for reply-obligation receipts.
    pub outbox_delivered: Vec<(String, Message)>,
    /// Failed delivery history (`outbox/failed/`): preserved with `delivery_failed = 1`,
    /// NEVER satisfies reply obligations or affects room attention watermarks.
    pub outbox_failed: Vec<(String, Message)>,
    pub reply_obligation: Option<LegacyReplyObligation>,
    pub todos: Vec<TodoItem>,
    pub feedbacks: Vec<FeedbackItem>,
    pub call_requests: Vec<CallRequest>,
}

pub(super) struct ImportCounts {
    pub chamber_id: String,
    pub messages: usize,
    pub todos: usize,
    pub feedback: usize,
    pub call_requests: usize,
}

fn read_pinned_json_optional<T>(
    src_pin: &ChamberDirPin,
    rel: &str,
    allow_blank_default: bool,
) -> Result<Option<T>>
where
    T: for<'de> Deserialize<'de> + Default,
{
    let Some(fm) = read_pinned_rel_meta(src_pin, rel)? else {
        return Ok(None);
    };
    let raw = std::str::from_utf8(&fm.bytes).with_context(|| {
        format!(
            "{rel} in '{}' is not valid UTF-8",
            src_pin.canonical_path().display()
        )
    })?;
    if allow_blank_default && raw.trim().is_empty() {
        return Ok(Some(T::default()));
    }
    let val = serde_json::from_str::<T>(raw).with_context(|| {
        format!(
            "corrupt JSON in '{}/{rel}'",
            src_pin.canonical_path().display()
        )
    })?;
    Ok(Some(val))
}

fn read_pinned_json_optional_strict<T: for<'de> Deserialize<'de>>(
    src_pin: &ChamberDirPin,
    rel: &str,
) -> Result<Option<T>> {
    let Some(fm) = read_pinned_rel_meta(src_pin, rel)? else {
        return Ok(None);
    };
    let raw = std::str::from_utf8(&fm.bytes).with_context(|| {
        format!(
            "{rel} in '{}' is not valid UTF-8",
            src_pin.canonical_path().display()
        )
    })?;
    let val = serde_json::from_str::<T>(raw).with_context(|| {
        format!(
            "corrupt JSON in '{}/{rel}'",
            src_pin.canonical_path().display()
        )
    })?;
    Ok(Some(val))
}

fn read_pinned_mailbox(
    src_pin: &ChamberDirPin,
    box_subpath: &str,
) -> Result<Vec<(String, Message)>> {
    let mut parts = vec!["messages"];
    parts.extend(box_subpath.split('/'));
    let Some(dir_pin) = open_child_dir_chain(src_pin, &parts)? else {
        return Ok(Vec::new());
    };
    let mut names = Vec::new();
    for entry_res in fs::read_dir(dir_pin.canonical_path()).with_context(|| {
        format!(
            "failed listing mailbox {}",
            dir_pin.canonical_path().display()
        )
    })? {
        let entry = entry_res?;
        let fname = entry.file_name();
        let Some(name) = fname.to_str() else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        if Path::new(name).extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }
        names.push(name.to_string());
    }
    names.sort();
    let mut out = Vec::with_capacity(names.len());
    for fname in names {
        let Some(fm) = read_pinned_file_meta(&dir_pin, &fname)? else {
            continue;
        };
        let raw = std::str::from_utf8(&fm.bytes).with_context(|| {
            format!(
                "v1 message {}/{fname} is not valid UTF-8",
                dir_pin.canonical_path().display()
            )
        })?;
        // Match v1 `message::parse_message_file`: use the pinned FD's modification
        // time converted to local NaiveDateTime when frontmatter lacks a timestamp.
        let fallback_ts = match fm.modified {
            Some(mtime) => {
                let dt: DateTime<Local> = mtime.into();
                dt.naive_local()
            }
            None => NaiveDateTime::default(),
        };
        let msg = message::parse_message_with_fallback(raw, fallback_ts).with_context(|| {
            format!(
                "failed parsing v1 message {}/{fname}",
                dir_pin.canonical_path().display()
            )
        })?;
        out.push((fname, msg));
    }
    Ok(out)
}

fn read_pinned_call_requests(src_pin: &ChamberDirPin) -> Result<Vec<CallRequest>> {
    let Some(req_pin) = open_child_dir_chain(src_pin, &["calls", "requests"])? else {
        return Ok(Vec::new());
    };
    let mut names = Vec::new();
    for entry_res in fs::read_dir(req_pin.canonical_path()).with_context(|| {
        format!(
            "failed listing call requests dir {}",
            req_pin.canonical_path().display()
        )
    })? {
        let entry = entry_res?;
        let fname = entry.file_name();
        let Some(name) = fname.to_str() else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        if Path::new(name).extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        names.push(name.to_string());
    }
    names.sort();

    let mut out = Vec::with_capacity(names.len());
    for fname in names {
        let stem = fname.strip_suffix(".json").unwrap_or(&fname);
        if !is_valid_request_id(stem) {
            bail!(
                "invalid call request filename '{}' in {}",
                fname,
                req_pin.canonical_path().display()
            );
        }
        let Some(fm) = read_pinned_file_meta(&req_pin, &fname)? else {
            continue;
        };
        let cr: CallRequest = serde_json::from_slice(&fm.bytes).with_context(|| {
            format!(
                "corrupt call request JSON in {}/{fname}",
                req_pin.canonical_path().display()
            )
        })?;
        if !is_valid_request_id(&cr.id) || cr.id != stem {
            bail!(
                "call request id '{}' does not match filename stem '{stem}' in {}",
                cr.id,
                req_pin.canonical_path().display()
            );
        }
        out.push(cr);
    }
    Ok(out)
}

/// Load a complete validated v1 chamber snapshot strictly through `src_pin`.
/// Requires `cryo.toml` to exist and parse cleanly (never fabricates defaults).
pub(super) fn load_validated_snapshot(
    src_pin: &ChamberDirPin,
    entry: &DiscoveredV1Chamber,
    legacy_id: &str,
    slug: &str,
    target_dir: &Path,
    is_managed_in_place: bool,
) -> Result<ValidatedChamberSnapshot> {
    let src_dir = src_pin.canonical_path();
    let display_name = src_dir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(slug)
        .to_string();

    let Some(cfg_meta) = read_pinned_file_meta(src_pin, "cryo.toml")? else {
        bail!(
            "cannot import v1 chamber '{}': required cryo.toml is missing",
            src_dir.display()
        );
    };
    let cfg_str = std::str::from_utf8(&cfg_meta.bytes)
        .with_context(|| format!("cryo.toml in '{}' is not valid UTF-8", src_dir.display()))?;
    let mut cfg: CryoConfig = toml::from_str(cfg_str)
        .with_context(|| format!("failed parsing cryo.toml in '{}'", src_dir.display()))?;

    let timer: Option<CryoState> = match read_pinned_file_meta(src_pin, "timer.json")? {
        None => None,
        Some(fm) => {
            let raw = std::str::from_utf8(&fm.bytes).with_context(|| {
                format!("timer.json in '{}' is not valid UTF-8", src_dir.display())
            })?;
            if raw.trim().is_empty() {
                None
            } else {
                Some(serde_json::from_str(raw).with_context(|| {
                    format!("failed parsing timer.json in '{}'", src_dir.display())
                })?)
            }
        }
    };
    if let Some(ref st) = timer {
        cfg.apply_overrides(st);
    }

    let inbox_canon = normalize_lexical(&src_dir.join("messages").join("inbox"));
    let mut external_watch_dirs = Vec::new();
    let mut seen_watches = HashSet::new();
    for raw_w in &cfg.watch_dirs {
        let abs = if raw_w.is_absolute() {
            raw_w.clone()
        } else {
            src_dir.join(raw_w)
        };
        let norm = abs
            .canonicalize()
            .unwrap_or_else(|_| normalize_lexical(&abs));
        if norm == inbox_canon {
            continue;
        }
        if seen_watches.insert(norm.clone()) {
            external_watch_dirs.push(norm);
        }
    }

    let mut project_dirs = Vec::new();
    let mut seen_pdirs = HashSet::new();
    if !is_managed_in_place {
        seen_pdirs.insert(src_dir.to_path_buf());
        project_dirs.push(src_dir.to_path_buf());
    }
    for p in &cfg.project_dirs {
        let resolved = if p.is_absolute() {
            p.clone()
        } else {
            src_dir.join(p)
        };
        let canon = resolved
            .canonicalize()
            .unwrap_or_else(|_| normalize_lexical(&resolved));
        if canon != target_dir && seen_pdirs.insert(canon.clone()) {
            project_dirs.push(canon);
        }
    }

    let pending_inbox = read_pinned_mailbox(src_pin, "inbox")?;
    let archived_inbox = read_pinned_mailbox(src_pin, "inbox/archive")?;
    let mut outbox_delivered = read_pinned_mailbox(src_pin, "outbox")?;
    outbox_delivered.extend(read_pinned_mailbox(src_pin, "outbox/archive")?);
    let outbox_failed = read_pinned_mailbox(src_pin, "outbox/failed")?;

    let reply_obligation: Option<LegacyReplyObligation> =
        read_pinned_json_optional_strict(src_pin, &format!(".cryo/{REPLY_OBLIGATION_FILE}"))?;
    if let Some(ref ob) = reply_obligation {
        ob.validate()?;
    }

    let todos: Vec<TodoItem> =
        read_pinned_json_optional(src_pin, "todo.json", true)?.unwrap_or_default();
    let feedbacks: Vec<FeedbackItem> =
        read_pinned_json_optional(src_pin, ".cryo/feedback.json", false)?.unwrap_or_default();
    let call_requests = read_pinned_call_requests(src_pin)?;

    let completed = match read_pinned_file_meta(src_pin, "cryo.log")? {
        None => false,
        Some(_) => {
            match crate::log::parse_latest_session_plan_complete(&src_dir.join("cryo.log")) {
                Ok(summary) => summary.is_some(),
                Err(err) => bail!(
                    "failed inspecting cryo.log in '{}': {err:#}",
                    src_dir.display()
                ),
            }
        }
    };

    let status = if entry.archived {
        ChamberStatus::Archived
    } else if entry.intended_running && !completed {
        ChamberStatus::Running
    } else {
        ChamberStatus::Stopped
    };

    Ok(ValidatedChamberSnapshot {
        legacy_id: legacy_id.to_string(),
        slug: slug.to_string(),
        display_name,
        target_dir: target_dir.to_path_buf(),
        cfg,
        external_watch_dirs,
        project_dirs,
        status,
        completed,
        historical_session_num: timer.as_ref().map(|s| s.session_number).unwrap_or(0),
        pending_inbox,
        archived_inbox,
        outbox_delivered,
        outbox_failed,
        reply_obligation,
        todos,
        feedbacks,
        call_requests,
    })
}

/// Commit a validated v1 snapshot into SQLite inside ONE transaction.
/// Refuses namespace collisions on `id`, `slug`, `legacy_id`, or `dir_path`
/// instead of silently skipping import.
pub(super) fn import_snapshot_tx(
    db: &Db,
    snap: &ValidatedChamberSnapshot,
    source_fingerprint_json: &str,
) -> Result<ImportCounts> {
    let now_dt = Local::now().naive_local();
    let now = now_dt.format(DB_TIMESTAMP_FMT).to_string();

    let spec = NewChamber {
        id: snap.slug.clone(),
        slug: snap.slug.clone(),
        legacy_id: Some(snap.legacy_id.clone()),
        name: snap.display_name.clone(),
        dir_path: snap.target_dir.clone(),
        project_dirs: snap.project_dirs.clone(),
        watch_dirs: snap.external_watch_dirs.clone(),
        agent_cmd: snap.cfg.agent.clone(),
        max_session_duration: snap.cfg.max_session_duration,
        provider: snap.cfg.active_provider().cloned(),
        status: snap.status,
        completed: snap.completed,
    };

    db.write_tx(|tx| {
        let collision: bool = tx.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM chambers
                WHERE id = ?1 OR slug = ?1 OR legacy_id = ?2 OR dir_path = ?3
             )",
            params![
                snap.slug,
                snap.legacy_id,
                snap.target_dir.to_string_lossy().as_ref()
            ],
            |r| r.get(0),
        )?;
        if collision {
            return Err(DbError::Conflict(format!(
                "refusing v1 import for '{}': colliding chamber already exists in SQLite (slug='{}', target='{}')",
                snap.legacy_id,
                snap.slug,
                snap.target_dir.display()
            )));
        }

        let chamber = insert_chamber_conn(tx, &spec, &now)?;
        let legacy_session_id = import_legacy_session_tx(tx, &chamber.id, snap, &now)?;
        let messages = import_messages_tx(tx, &chamber.id, snap, legacy_session_id, &now)?;
        let (todos, seq_to_row_id, op_id_to_todo) =
            import_todos_tx(tx, &chamber.id, &snap.todos, now_dt, &now)?;
        let feedback = import_feedback_tx(
            tx,
            &chamber.id,
            &snap.feedbacks,
            &seq_to_row_id,
            &op_id_to_todo,
            &now,
        )?;
        let notified_call_ids = collect_unanswered_call_notice_ids(snap);
        let call_requests = import_call_requests_tx(
            tx,
            &chamber.id,
            &snap.call_requests,
            &notified_call_ids,
            legacy_session_id,
            now_dt,
            &now,
        )?;

        tx.execute(
            "UPDATE v1_migration_journal
             SET chamber_id = ?1, phase = 'imported', source_fingerprint = ?2, updated_at = ?3
             WHERE legacy_id = ?4",
            params![chamber.id, source_fingerprint_json, now, snap.legacy_id],
        )?;

        Ok(ImportCounts {
            chamber_id: chamber.id,
            messages,
            todos,
            feedback,
            call_requests,
        })
    })
    .map_err(anyhow::Error::new)
}

fn collect_unanswered_call_notice_ids(snap: &ValidatedChamberSnapshot) -> HashSet<String> {
    snap.pending_inbox
        .iter()
        .chain(snap.archived_inbox.iter())
        .filter_map(|(_, msg)| {
            if msg.metadata.get("kind").map(String::as_str) == Some("call_unanswered") {
                msg.metadata.get("call_request_id").cloned()
            } else {
                None
            }
        })
        .collect()
}

fn import_legacy_session_tx(
    tx: &Connection,
    chamber_id: &str,
    snap: &ValidatedChamberSnapshot,
    now: &str,
) -> DbResult<Option<i64>> {
    if snap.historical_session_num == 0
        && snap.archived_inbox.is_empty()
        && snap.outbox_delivered.is_empty()
        && snap.outbox_failed.is_empty()
    {
        return Ok(None);
    }
    let snum = snap.historical_session_num.max(1);
    tx.execute(
        "INSERT INTO sessions (
            chamber_id, session_num, trigger_kind, status, summary, started_at, ended_at
         ) VALUES (?1, ?2, 'bootstrap', 'completed', 'Imported from Cryochamber v1', ?3, ?3)",
        params![chamber_id, i64::from(snum), now],
    )?;
    Ok(Some(tx.last_insert_rowid()))
}

fn import_messages_tx(
    tx: &Connection,
    chamber_id: &str,
    snap: &ValidatedChamberSnapshot,
    legacy_session_id: Option<i64>,
    now: &str,
) -> DbResult<usize> {
    let mut ref_to_msg_id: HashMap<String, String> = HashMap::new();
    for (box_tag, top_box, list) in [
        ("outbox", "outbox", &snap.outbox_delivered),
        ("outbox_failed", "outbox/failed", &snap.outbox_failed),
        ("inbox_archive", "inbox", &snap.archived_inbox),
        ("inbox", "inbox", &snap.pending_inbox),
    ] {
        for (fname, _) in list {
            let id = deterministic_v1_msg_id(&snap.legacy_id, box_tag, fname);
            let qualified = format!("{top_box}/{fname}");
            ref_to_msg_id.entry(qualified).or_insert_with(|| id.clone());
            if box_tag == "outbox_failed" {
                ref_to_msg_id
                    .entry(format!("outbox/{fname}"))
                    .or_insert_with(|| id.clone());
            }
            ref_to_msg_id.entry(fname.clone()).or_insert(id);
        }
    }

    let obligation_filenames: HashSet<&str> = snap
        .reply_obligation
        .as_ref()
        .map(|ob| ob.filenames.iter().map(String::as_str).collect())
        .unwrap_or_default();

    let obligation_receipt_msg_id: Option<String> = snap.reply_obligation.as_ref().and_then(|ob| {
        snap.outbox_delivered.iter().find_map(|(fname, msg)| {
            if msg
                .metadata
                .get(REPLY_OBLIGATION_RECEIPT_KEY)
                .is_some_and(|v| v == &ob.id)
            {
                Some(deterministic_v1_msg_id(&snap.legacy_id, "outbox", fname))
            } else {
                None
            }
        })
    });

    let obligation_thread_id: Option<String> = snap.reply_obligation.as_ref().and_then(|_| {
        snap.archived_inbox
            .iter()
            .chain(snap.pending_inbox.iter())
            .find(|(fname, _)| obligation_filenames.contains(fname.as_str()))
            .and_then(|(_, msg)| remap_thread_id(msg, &ref_to_msg_id))
    });

    let mut msg_count = 0usize;

    for (fname, msg) in &snap.outbox_delivered {
        let id = deterministic_v1_msg_id(&snap.legacy_id, "outbox", fname);
        let new_msg = build_migrated_new_message(
            chamber_id,
            id,
            format!("outbox/{fname}"),
            MessageDirection::Out,
            false,
            msg,
            &ref_to_msg_id,
        );
        let _ = insert_message_conn(tx, &new_msg, true, true, legacy_session_id, None, Some(now))?;
        msg_count += 1;
    }

    for (fname, msg) in &snap.outbox_failed {
        let id = deterministic_v1_msg_id(&snap.legacy_id, "outbox_failed", fname);
        let new_msg = build_migrated_new_message(
            chamber_id,
            id,
            format!("outbox/{fname}"),
            MessageDirection::Out,
            true,
            msg,
            &ref_to_msg_id,
        );
        let _ = insert_message_conn(tx, &new_msg, true, true, legacy_session_id, None, Some(now))?;
        msg_count += 1;
    }

    let fallback_notice_id = match (&snap.reply_obligation, &obligation_receipt_msg_id) {
        (Some(ob), None) => {
            let notice_id = deterministic_v1_msg_id(&snap.legacy_id, "obligation_fallback", &ob.id);
            let mut notice = NewMessage::outbound(
                chamber_id,
                "cryochamber",
                format!(
                    "Previous v1 session was interrupted before replying to {} claimed message(s) (obligation {}). Please resend if you still need action.",
                    ob.filenames.len(),
                    ob.id
                ),
            );
            notice.id = Some(notice_id.clone());
            notice.subject = "Interrupted v1 session".to_string();
            notice.kind = MessageKind::Fallback;
            notice.thread_id = obligation_thread_id.clone();
            notice.created_at = Some(now.to_string());
            notice
                .metadata
                .insert(REPLY_OBLIGATION_RECEIPT_KEY.to_string(), ob.id.clone());
            let _ = insert_message_conn(tx, &notice, true, true, legacy_session_id, None, None)?;
            msg_count += 1;
            Some(notice_id)
        }
        (_, existing_receipt) => existing_receipt.clone(),
    };

    for (fname, msg) in &snap.archived_inbox {
        let id = deterministic_v1_msg_id(&snap.legacy_id, "inbox_archive", fname);
        let new_msg = build_migrated_new_message(
            chamber_id,
            id,
            format!("inbox/{fname}"),
            MessageDirection::In,
            false,
            msg,
            &ref_to_msg_id,
        );
        let reply_ref = if obligation_filenames.contains(fname.as_str()) {
            fallback_notice_id.as_deref()
        } else {
            None
        };
        let _ = insert_message_conn(
            tx,
            &new_msg,
            true,
            true,
            legacy_session_id,
            reply_ref,
            Some(now),
        )?;
        msg_count += 1;
    }

    for (fname, msg) in &snap.pending_inbox {
        let id = deterministic_v1_msg_id(&snap.legacy_id, "inbox", fname);
        let new_msg = build_migrated_new_message(
            chamber_id,
            id,
            format!("inbox/{fname}"),
            MessageDirection::In,
            false,
            msg,
            &ref_to_msg_id,
        );
        let in_obligation = obligation_filenames.contains(fname.as_str());
        let _ = insert_message_conn(
            tx,
            &new_msg,
            in_obligation,
            in_obligation,
            if in_obligation {
                legacy_session_id
            } else {
                None
            },
            if in_obligation {
                fallback_notice_id.as_deref()
            } else {
                None
            },
            None,
        )?;
        msg_count += 1;
    }

    Ok(msg_count)
}

#[allow(clippy::type_complexity)]
fn import_todos_tx(
    tx: &Connection,
    chamber_id: &str,
    todos: &[TodoItem],
    now_dt: NaiveDateTime,
    now: &str,
) -> DbResult<(usize, HashMap<u32, i64>, HashMap<String, (u32, i64)>)> {
    let mut todo_count = 0usize;
    let mut seq_to_row_id: HashMap<u32, i64> = HashMap::new();
    let mut op_id_to_todo: HashMap<String, (u32, i64)> = HashMap::new();
    let mut used_seqs: HashSet<u32> = HashSet::new();
    let mut orphaned_claims: Vec<(String, u32)> = Vec::new();

    for item in todos {
        let seq = if item.id > 0 && used_seqs.insert(item.id) {
            item.id
        } else {
            let mut candidate = used_seqs.iter().copied().max().unwrap_or(0);
            loop {
                candidate = candidate.checked_add(1).ok_or_else(|| {
                    DbError::StoreFull("TODO sequence number exhausted during migration".into())
                })?;
                if used_seqs.insert(candidate) {
                    break candidate;
                }
            }
        };

        let due_at = parse_legacy_due_at(&item.at);
        let (_base, parsed_attempts) = parse_retry_text(&item.text);
        let created = if item.created.is_empty() || item.created == "unknown" {
            now
        } else {
            item.created.as_str()
        };

        let is_orphaned_claim = item.claimed && !item.done;
        let (status_str, completed_at) = if item.done || is_orphaned_claim {
            ("done", Some(now))
        } else {
            ("pending", None)
        };
        if is_orphaned_claim {
            orphaned_claims.push((item.text.clone(), parsed_attempts));
        }

        tx.execute(
            "INSERT INTO todos (
                chamber_id, seq_id, text, due_at, status, attempts, op_id, created_at, completed_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                chamber_id,
                i64::from(seq),
                item.text,
                due_at,
                status_str,
                i64::from(parsed_attempts),
                item.op_id,
                created,
                completed_at,
            ],
        )?;
        let row_id = tx.last_insert_rowid();
        seq_to_row_id.insert(seq, row_id);
        if let Some(ref op) = item.op_id {
            op_id_to_todo.insert(op.clone(), (seq, row_id));
        }
        todo_count += 1;
    }

    for (orig_text, prev_attempts) in orphaned_claims {
        let (_rec, inserted) =
            schedule_retry_todo_conn(tx, chamber_id, &orig_text, prev_attempts, now_dt)?;
        if inserted {
            todo_count += 1;
        }
    }

    Ok((todo_count, seq_to_row_id, op_id_to_todo))
}

fn import_feedback_tx(
    tx: &Connection,
    chamber_id: &str,
    feedbacks: &[FeedbackItem],
    seq_to_row_id: &HashMap<u32, i64>,
    op_id_to_todo: &HashMap<String, (u32, i64)>,
    now: &str,
) -> DbResult<usize> {
    let mut fb_count = 0usize;
    for fb in feedbacks {
        let source = match fb.source {
            FeedbackSource::Voice => "voice",
            FeedbackSource::Text => "text",
        };
        let reconciled_todo = if fb.status == FeedbackStatus::Open {
            fb.promoting_op_id
                .as_deref()
                .and_then(|op| op_id_to_todo.get(op).copied())
                .or_else(|| op_id_to_todo.get(&promotion_todo_op_id(&fb.id)).copied())
        } else {
            None
        };

        let (status_str, promoted_seq, promoted_row_id, resolved_at) =
            if let Some((seq, row_id)) = reconciled_todo {
                ("promoted", Some(i64::from(seq)), Some(row_id), Some(now))
            } else {
                let s = match fb.status {
                    FeedbackStatus::Open => "open",
                    FeedbackStatus::Promoted => "promoted",
                    FeedbackStatus::Dismissed => "dismissed",
                };
                let row_id = fb
                    .promoted_todo_id
                    .and_then(|seq| seq_to_row_id.get(&seq).copied());
                (
                    s,
                    fb.promoted_todo_id.map(i64::from),
                    row_id,
                    fb.promoted_at.as_deref(),
                )
            };

        tx.execute(
            "INSERT INTO feedback (
                id, chamber_id, author, text, source, status, call_id, op_id,
                promoted_todo_seq, promoted_todo_id, created_at, resolved_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                fb.id,
                chamber_id,
                fb.author,
                fb.text,
                source,
                status_str,
                fb.call_id,
                fb.op_id,
                promoted_seq,
                promoted_row_id,
                fb.created,
                resolved_at,
            ],
        )?;
        fb_count += 1;
    }
    Ok(fb_count)
}

fn call_ring_expired_at(expires_at: &str, now_dt: NaiveDateTime, now_str: &str) -> bool {
    match NaiveDateTime::parse_from_str(expires_at, DB_TIMESTAMP_FMT) {
        Ok(exp) => exp <= now_dt,
        Err(_) => expires_at <= now_str,
    }
}

fn import_call_requests_tx(
    tx: &Connection,
    chamber_id: &str,
    call_requests: &[CallRequest],
    notified_call_ids: &HashSet<String>,
    legacy_session_id: Option<i64>,
    now_dt: NaiveDateTime,
    now: &str,
) -> DbResult<usize> {
    let mut reconciled: Vec<CallRequest> = call_requests
        .iter()
        .filter(|cr| cr.status != CallRequestStatus::Creating)
        .cloned()
        .collect();
    reconciled.sort_by(|a, b| {
        a.created_at
            .cmp(&b.created_at)
            .then_with(|| a.id.cmp(&b.id))
    });

    for cr in &mut reconciled {
        if notified_call_ids.contains(&cr.id) {
            cr.unanswered_notified = true;
        }
        match cr.status {
            CallRequestStatus::Claimed => {
                // Match v1 (`call_request.rs:2064-2086`): dead leased claims AND
                // uncommitted reservations restore their prior status (including
                // returning an unexpired leased claim to `Ringing` or prior callback
                // state), while legacy non-leased committed calls mark `HungUpEarly`.
                if cr.claim_leased || cr.reservation_expires_at.is_some() {
                    apply_claim_release_to_prior(cr, now_dt);
                } else {
                    cr.reservation_id = None;
                    cr.reservation_expires_at = None;
                    cr.prior_status = None;
                    cr.status = CallRequestStatus::Missed;
                    cr.unanswered_reason = Some(UnansweredReason::HungUpEarly);
                    cr.dismissed = false;
                    if cr.ended_at.is_none() {
                        cr.ended_at = Some(now.to_string());
                    }
                }
            }
            CallRequestStatus::Ringing => {
                if call_ring_expired_at(&cr.expires_at, now_dt, now) {
                    cr.status = CallRequestStatus::Missed;
                    if !cr.unanswered_notified {
                        cr.unanswered_reason = Some(UnansweredReason::Missed);
                    }
                    cr.ended_at = Some(cr.expires_at.clone());
                }
            }
            CallRequestStatus::Creating
            | CallRequestStatus::Completed
            | CallRequestStatus::Declined
            | CallRequestStatus::Missed => {}
        }
    }

    // Keep at most ONE unexpired `Ringing` call per chamber (the newest).
    let newest_ringing_idx = reconciled
        .iter()
        .rposition(|cr| cr.status == CallRequestStatus::Ringing);
    for (idx, cr) in reconciled.iter_mut().enumerate() {
        if cr.status == CallRequestStatus::Ringing && Some(idx) != newest_ringing_idx {
            cr.status = CallRequestStatus::Missed;
            if !cr.unanswered_notified {
                cr.unanswered_reason = Some(UnansweredReason::Missed);
            }
            if cr.ended_at.is_none() {
                cr.ended_at = Some(now.to_string());
            }
        }
    }

    let mut call_count = 0usize;
    for cr in &reconciled {
        let files_json = serde_json::to_string(&cr.files)
            .map_err(|e| DbError::Internal(anyhow::Error::new(e)))?;
        let unanswered = cr.unanswered_reason.map(|r| match r {
            UnansweredReason::Missed => "missed",
            UnansweredReason::Declined => "declined",
            UnansweredReason::HungUpEarly => "hung_up_early",
        });
        let prior = cr.prior_status.and_then(|s| match s {
            CallRequestStatus::Creating => None,
            other => Some(other.as_str()),
        });

        tx.execute(
            "INSERT INTO call_requests (
                id, chamber_id, session_id, subject, brief, files_json, urgency,
                status, committed, reservation_id, reservation_expires_at, prior_status,
                unanswered_reason, unanswered_notified, dismissed,
                created_at, expires_at, claimed_at, ended_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
            params![
                cr.id,
                chamber_id,
                legacy_session_id,
                cr.subject,
                cr.brief,
                files_json,
                cr.urgency.as_str(),
                cr.status.as_str(),
                cr.reservation_id,
                cr.reservation_expires_at,
                prior,
                unanswered,
                i64::from(cr.unanswered_notified),
                i64::from(cr.dismissed),
                cr.created_at,
                cr.expires_at,
                cr.claimed_at,
                cr.ended_at,
            ],
        )?;
        call_count += 1;
    }
    Ok(call_count)
}

fn deterministic_v1_msg_id(legacy_id: &str, mailbox_tag: &str, filename: &str) -> String {
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    ctx.update(legacy_id.as_bytes());
    ctx.update(b"\0");
    ctx.update(mailbox_tag.as_bytes());
    ctx.update(b"\0");
    ctx.update(filename.as_bytes());
    let digest = ctx.finish();
    let mut out = String::with_capacity(6 + 24);
    out.push_str("v1msg-");
    for b in &digest.as_ref()[..12] {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn remap_thread_id(msg: &Message, ref_to_msg_id: &HashMap<String, String>) -> Option<String> {
    msg.metadata.get("thread_id").map(|raw| {
        ref_to_msg_id
            .get(raw)
            .cloned()
            .unwrap_or_else(|| raw.clone())
    })
}

fn build_migrated_new_message(
    chamber_id: &str,
    id: String,
    qualified_legacy_filename: String,
    direction: MessageDirection,
    delivery_failed: bool,
    msg: &Message,
    ref_to_msg_id: &HashMap<String, String>,
) -> NewMessage {
    NewMessage {
        id: Some(id),
        chamber_id: chamber_id.to_string(),
        direction,
        thread_id: remap_thread_id(msg, ref_to_msg_id),
        legacy_filename: Some(qualified_legacy_filename),
        from_name: msg.from.clone(),
        subject: msg.subject.clone(),
        body: msg.body.clone(),
        kind: infer_message_kind(msg),
        is_question: msg.is_question,
        delivery_failed,
        metadata: msg.metadata.clone(),
        attachments: Vec::new(),
        created_at: Some(msg.timestamp.format(DB_TIMESTAMP_FMT).to_string()),
    }
}

fn infer_message_kind(msg: &Message) -> MessageKind {
    match msg.metadata.get("kind").map(String::as_str) {
        Some("call_summary") => MessageKind::CallSummary,
        Some("call_request") => MessageKind::CallRequest,
        Some("call_unanswered") | Some("notice") => MessageKind::Notice,
        Some("fallback") => MessageKind::Fallback,
        _ if msg.from == "cryochamber" => MessageKind::Fallback,
        _ => MessageKind::Chat,
    }
}

/// Atomically import and reconcile the complete v1 token snapshot (owner + invites)
/// while the caller holds v1's token lock across global cutover.
pub(super) fn import_tokens_locked(
    db: &Db,
    tokens_path: &Path,
    legacy_scope_to_id: &HashMap<String, String>,
    report: &mut V1MigrationReport,
) -> Result<()> {
    if tokens_tx_dir_exists(tokens_path) {
        bail!(
            "token store {} has an unresolved transaction directory (.cryo-tx); reconcile before migrating",
            tokens_path.display()
        );
    }
    check_no_interrupted_cas_isolation(tokens_path, "token store")?;

    let file_exists = inspect_optional_regular_file(tokens_path)?;
    if !file_exists {
        if db.has_imported_v1_tokens()? {
            bail!(
                "previously imported v1 token store {} disappeared before migration completed; restore it or resolve manually before retrying",
                tokens_path.display()
            );
        }
        return Ok(());
    }

    let tf = load_tokens(tokens_path)?;
    let now = now_timestamp();

    if let Some(owner) = tf.owner.as_deref() {
        if !TokenFile::is_valid_owner_token(owner) {
            bail!(
                "corrupt v1 token store {}: owner token is empty or contains invalid characters",
                tokens_path.display()
            );
        }
    }

    let mut owned_revoked = Vec::new();
    let mut owned_active = Vec::new();

    for inv in tf.invites {
        if inv.token.trim().is_empty() {
            if inv.revoked_at.is_none() {
                bail!(
                    "corrupt v1 token store {}: active invite '{}' has an empty token",
                    tokens_path.display(),
                    inv.name
                );
            }
            continue;
        }

        let mut mapped_chambers = Vec::new();
        let mut unresolved = Vec::new();
        for c in &inv.chambers {
            if let Some(id) = legacy_scope_to_id.get(&canonical_scope(c)) {
                mapped_chambers.push(id.clone());
            } else {
                unresolved.push(c.clone());
            }
        }
        if !unresolved.is_empty() {
            report.warnings.push(format!(
                "invite '{}': {} chamber scope(s) no longer exist on disk and were omitted",
                inv.name,
                unresolved.len()
            ));
        }

        let created = if inv.created_at.is_empty() {
            now.clone()
        } else {
            inv.created_at
        };
        if let Some(rev) = inv.revoked_at {
            owned_revoked.push((
                inv.name,
                inv.token,
                mapped_chambers,
                inv.access,
                created,
                rev,
            ));
        } else if !mapped_chambers.is_empty() {
            owned_active.push((inv.name, inv.token, mapped_chambers, inv.access, created));
        }
    }

    let revoked_refs: Vec<_> = owned_revoked
        .iter()
        .map(|(n, t, c, a, cr, rv)| V1InviteImport {
            name: n.as_str(),
            raw_token: t.as_str(),
            chambers: c.as_slice(),
            access: *a,
            created_at: cr.as_str(),
            revoked_at: Some(rv.as_str()),
        })
        .collect();
    let active_refs: Vec<_> = owned_active
        .iter()
        .map(|(n, t, c, a, cr)| V1InviteImport {
            name: n.as_str(),
            raw_token: t.as_str(),
            chambers: c.as_slice(),
            access: *a,
            created_at: cr.as_str(),
            revoked_at: None,
        })
        .collect();

    let (owner_inserted, invites_inserted) =
        db.reconcile_v1_token_snapshot(tf.owner.as_deref(), &revoked_refs, &active_refs, &now)?;
    if owner_inserted {
        report.owner_token_imported = true;
    }
    report.invites_imported += invites_inserted;
    Ok(())
}

pub(super) fn push_lock_path(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".lock");
    PathBuf::from(os)
}

/// Atomically import and reconcile the v1 Web Push store while the caller holds
/// v1's `{push_path}.lock` across global cutover.
pub(super) fn import_push_locked(
    db: &Db,
    push_path: &Path,
    report: &mut V1MigrationReport,
) -> Result<()> {
    check_no_interrupted_cas_isolation(push_path, "push store")?;
    if !inspect_optional_regular_file(push_path)? {
        if db.has_imported_v1_push_state()? {
            bail!(
                "previously imported v1 push store {} disappeared before migration completed",
                push_path.display()
            );
        }
        return Ok(());
    }

    let raw = fs::read_to_string(push_path)
        .with_context(|| format!("failed reading {}", push_path.display()))?;
    let pf: LegacyPushStoreFile = serde_json::from_str(&raw)
        .with_context(|| format!("corrupt JSON in {}", push_path.display()))?;

    let kp = VapidKeypair {
        pkcs8_b64: pf.vapid_pkcs8_b64,
        public_key_b64: pf.vapid_public_key_b64,
    };
    let applied = db.reconcile_v1_push_store(&kp, &pf.subscriptions, pf.next_revision)?;
    report.push_subscriptions_imported += applied;
    Ok(())
}
