//! Per-chamber structured visitor feedback persistence (`.cryo/feedback.json`).
//!
//! Feedback items allow read-only `Visitor` ("Discuss") invitees to leave
//! suggestions, bug reports, or questions — via either the voice agent's
//! `submit_feedback` tool or the Console's Discuss dock text input — WITHOUT
//! writing to `messages/inbox/`, mutating `todo.json`, triggering root
//! `watch_dirs = ["."]` wakes, or colliding with user project files. Room
//! owners review open items in the Workspace Feedback tab and can promote an
//! item to a scheduled TODO or dismiss it.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};

use crate::lifecycle::ChamberDirPin;

pub const FEEDBACK_FILENAME: &str = "feedback.json";
pub const MAX_FEEDBACK_TEXT_CHARS: usize = 2_000;
pub const MAX_FEEDBACK_AUTHOR_CHARS: usize = 128;
pub const MAX_FEEDBACK_ITEMS: usize = 500;
/// Hard serialized size ceiling enforced on reads and status-transition writes.
pub const MAX_FEEDBACK_FILE_BYTES: u64 = 2 * 1024 * 1024;
/// Admission ceiling for new submissions: reserves 256 bytes per slot so any
/// admitted feedback item can always transition `open -> promoting -> promoted`
/// or `dismissed` without ever failing on the file size cap.
pub const MAX_FEEDBACK_ADMIT_BYTES: u64 =
    MAX_FEEDBACK_FILE_BYTES - (MAX_FEEDBACK_ITEMS as u64 * 256);

const FEEDBACK_TIMESTAMP_FMT: &str = "%Y-%m-%dT%H:%M:%S";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedbackSource {
    Voice,
    Text,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedbackStatus {
    Open,
    Promoted,
    Dismissed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedbackItem {
    /// Globally unique opaque identifier (`fb-<12-hex>`) so IDs never collide
    /// across chamber resets or `cryo clean` generations.
    pub id: String,
    pub author: String,
    pub text: String,
    pub source: FeedbackSource,
    pub status: FeedbackStatus,
    pub created: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    /// Internal submission receipt used to reconcile ambiguous post-rename sync
    /// errors without creating duplicate items on retry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub op_id: Option<String>,
    /// Durable promotion reservation set under `.reset.lock` before creating
    /// the corresponding TODO so concurrent dismissal is rejected and
    /// interrupted promotions resume idempotently with the same TODO `op_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub promoting_op_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub promoted_todo_id: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub promoted_at: Option<String>,
}

/// Typed validation/capacity error for feedback mutations so HTTP and voice
/// handlers can map client errors cleanly without matching free-form text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeedbackValidationError {
    EmptyText,
    TextTooLong { max_chars: usize },
    InvalidCharacters,
    StoreFull { max_items: usize },
    InvalidTransition(String),
}

impl std::fmt::Display for FeedbackValidationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyText => write!(f, "Feedback text cannot be empty."),
            Self::TextTooLong { max_chars } => {
                write!(f, "Feedback is too long (max {max_chars} characters).")
            }
            Self::InvalidCharacters => {
                write!(f, "Feedback text contains unsupported NUL characters.")
            }
            Self::StoreFull { max_items } => write!(
                f,
                "Feedback inbox is full ({max_items} open items); ask the owner to review old feedback."
            ),
            Self::InvalidTransition(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for FeedbackValidationError {}

pub fn feedback_path(dir: &Path) -> PathBuf {
    dir.join(".cryo").join(FEEDBACK_FILENAME)
}

/// Validate and trim visitor feedback text consistently across HTTP, voice,
/// and store admission paths. Rejects embedded NUL bytes so promoted TODOs
/// can never poison agent subprocess argv construction.
pub fn validate_feedback_text(raw: &str) -> std::result::Result<String, FeedbackValidationError> {
    if raw.contains('\0') {
        return Err(FeedbackValidationError::InvalidCharacters);
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(FeedbackValidationError::EmptyText);
    }
    if trimmed.chars().count() > MAX_FEEDBACK_TEXT_CHARS {
        return Err(FeedbackValidationError::TextTooLong {
            max_chars: MAX_FEEDBACK_TEXT_CHARS,
        });
    }
    Ok(trimmed.to_string())
}

fn sanitize_author(raw: &str) -> String {
    let cleaned: String = raw.chars().filter(|&c| c != '\0').collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return "visitor".to_string();
    }
    trimmed.chars().take(MAX_FEEDBACK_AUTHOR_CHARS).collect()
}

fn new_feedback_id(existing: &[FeedbackItem]) -> String {
    loop {
        let raw = uuid::Uuid::new_v4().simple().to_string();
        let candidate = format!("fb-{}", &raw[..12]);
        if !existing.iter().any(|item| item.id == candidate) {
            return candidate;
        }
    }
}

fn parse_feedback_bytes(raw_bytes: &[u8], path: &Path) -> Result<Vec<FeedbackItem>> {
    let text = std::str::from_utf8(raw_bytes)
        .with_context(|| format!("{} is not valid UTF-8", path.display()))?;
    serde_json::from_str(text).with_context(|| format!("Failed to parse {}", path.display()))
}

fn open_cryo_dir_pin_existing(dir_pin: &ChamberDirPin) -> Result<Option<ChamberDirPin>> {
    let Some(cryo_pin) = dir_pin.open_existing_child_dir_pin(".cryo")? else {
        return Ok(None);
    };
    dir_pin.verify_child_dir_pin(&cryo_pin, ".cryo", "accessing .cryo/feedback.json")?;
    Ok(Some(cryo_pin))
}

fn open_or_create_cryo_dir_pin(dir_pin: &ChamberDirPin) -> Result<ChamberDirPin> {
    let cryo_pin = dir_pin.open_or_create_child_dir_pin(".cryo")?;
    dir_pin.verify_child_dir_pin(&cryo_pin, ".cryo", "updating .cryo/feedback.json")?;
    Ok(cryo_pin)
}

/// File-backed per-chamber feedback store (`.cryo/feedback.json`). All
/// mutations operate strictly relative to a caller-verified [`ChamberDirPin`]
/// using compare-and-swap atomic publication (mirroring `TodoFile::add_in_pin`).
pub struct FeedbackFile;

impl FeedbackFile {
    /// Recover any interrupted CAS publication of `.cryo/feedback.json` under
    /// a caller-held `.reset.lock`.
    pub fn recover_interrupted_cas_in_pin(dir_pin: &ChamberDirPin) -> Result<bool> {
        let Some(cryo_pin) = open_cryo_dir_pin_existing(dir_pin)? else {
            return Ok(false);
        };
        cryo_pin.recover_interrupted_cas_in_pin(FEEDBACK_FILENAME)
    }

    /// Side-effect-free read for best-effort callers. Missing, unreadable,
    /// oversized, or corrupt files return an empty list.
    pub fn load_readonly(dir: &Path) -> Vec<FeedbackItem> {
        let Ok(pin) = ChamberDirPin::capture(dir) else {
            return Vec::new();
        };
        Self::load_in_pin(&pin).unwrap_or_default()
    }

    /// Strict descriptor-anchored read propagating I/O, size, truncation, or
    /// parse errors. Confirmed absence of `.cryo/` or `.cryo/feedback.json`
    /// returns `Ok(Vec::new())`.
    pub fn load_in_pin(dir_pin: &ChamberDirPin) -> Result<Vec<FeedbackItem>> {
        let Some(cryo_pin) = open_cryo_dir_pin_existing(dir_pin)? else {
            return Ok(Vec::new());
        };
        let Some((raw_bytes, _, _)) = cryo_pin
            .read_child_file_with_id_and_mode_bounded(FEEDBACK_FILENAME, MAX_FEEDBACK_FILE_BYTES)?
        else {
            return Ok(Vec::new());
        };
        parse_feedback_bytes(
            &raw_bytes,
            &cryo_pin.canonical_path().join(FEEDBACK_FILENAME),
        )
    }

    /// Look up a persisted feedback item by its internal `op_id` strictly
    /// through `dir_pin`.
    pub fn find_by_op_id_in_pin(
        dir_pin: &ChamberDirPin,
        op_id: &str,
    ) -> Result<Option<FeedbackItem>> {
        let items = Self::load_in_pin(dir_pin)?;
        Ok(items
            .into_iter()
            .find(|item| item.op_id.as_deref() == Some(op_id)))
    }

    /// Atomically append a validated feedback item to `.cryo/feedback.json`
    /// inside `dir_pin`. Callers must hold `PinnedChamberWriteGuard`
    /// (`.reset.lock`).
    ///
    /// When the store reaches `MAX_FEEDBACK_ITEMS` or `MAX_FEEDBACK_ADMIT_BYTES`,
    /// the oldest *reviewed* (`Promoted` / `Dismissed`) items are pruned first
    /// so reviewing feedback genuinely restores capacity while preserving all
    /// `Open` items and globally unique IDs.
    pub fn add_in_pin(
        dir_pin: &ChamberDirPin,
        author: &str,
        text: &str,
        source: FeedbackSource,
        call_id: Option<String>,
        now: NaiveDateTime,
    ) -> Result<FeedbackItem> {
        Self::add_with_op_id_in_pin(dir_pin, author, text, source, call_id, None, now)
    }

    /// Same as [`Self::add_in_pin`] with an explicit idempotency `op_id` for
    /// reconciling ambiguous `PostRenameSyncError` outcomes.
    pub fn add_with_op_id_in_pin(
        dir_pin: &ChamberDirPin,
        author: &str,
        text: &str,
        source: FeedbackSource,
        call_id: Option<String>,
        op_id: Option<String>,
        now: NaiveDateTime,
    ) -> Result<FeedbackItem> {
        let text_owned = validate_feedback_text(text)?;
        let author = sanitize_author(author);
        let created = now.format(FEEDBACK_TIMESTAMP_FMT).to_string();
        let op_id = op_id.unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string());
        let res = Self::mutate_in_pin(dir_pin, MAX_FEEDBACK_ADMIT_BYTES, |items| {
            if let Some(existing) = items
                .iter()
                .find(|i| i.op_id.as_deref() == Some(op_id.as_str()))
            {
                return Ok((false, existing.clone()));
            }
            let item = FeedbackItem {
                id: new_feedback_id(items),
                author,
                text: text_owned,
                source,
                status: FeedbackStatus::Open,
                created,
                call_id,
                op_id: Some(op_id.clone()),
                promoting_op_id: None,
                promoted_todo_id: None,
                promoted_at: None,
            };
            items.push(item.clone());
            while items.len() > MAX_FEEDBACK_ITEMS
                || serde_json::to_string_pretty(items)?.len() as u64 > MAX_FEEDBACK_ADMIT_BYTES
            {
                let Some(evict_idx) = items
                    .iter()
                    .position(|i| i.status != FeedbackStatus::Open && i.id != item.id)
                else {
                    return Err(FeedbackValidationError::StoreFull {
                        max_items: MAX_FEEDBACK_ITEMS,
                    }
                    .into());
                };
                items.remove(evict_idx);
            }
            Ok((true, item))
        });
        match res {
            Ok(item) => Ok(item),
            Err(err) => {
                // Only reconcile on `PostRenameSyncError`, where the atomic
                // publish already landed and only post-rename `sync_dir` failed.
                // Never accept a staged `op_id` on `CasExchangeUndoError`.
                let is_post_rename_sync = err.chain().any(|c| {
                    c.downcast_ref::<crate::lifecycle::PostRenameSyncError>()
                        .is_some()
                });
                if is_post_rename_sync {
                    if let Ok(Some(found)) = Self::find_by_op_id_in_pin(dir_pin, &op_id) {
                        return Ok(found);
                    }
                }
                Err(err)
            }
        }
    }

    /// Durably reserve promotion for `id` under `.reset.lock` BEFORE creating
    /// the corresponding TODO. Returns `(item, op_id, newly_reserved)`.
    ///
    /// - If `Open` and unreserved: sets `promoting_op_id = "feedback-promote-{id}"`
    ///   and returns `newly_reserved = true`.
    /// - If `Open` and already reserved: returns the existing `op_id` with
    ///   `newly_reserved = false`.
    /// - If already `Promoted`: returns the item without rewriting the store.
    /// - If `Dismissed`: returns `Err(FeedbackValidationError::InvalidTransition)`.
    pub fn reserve_promotion_in_pin(
        dir_pin: &ChamberDirPin,
        id: &str,
    ) -> Result<Option<(FeedbackItem, String, bool)>> {
        Self::mutate_in_pin(dir_pin, MAX_FEEDBACK_FILE_BYTES, |items| {
            let Some(item) = items.iter_mut().find(|i| i.id == id) else {
                return Ok((false, None));
            };
            match item.status {
                FeedbackStatus::Promoted => {
                    let op_id = format!("feedback-promote-{}", item.id);
                    Ok((false, Some((item.clone(), op_id, false))))
                }
                FeedbackStatus::Dismissed => Err(FeedbackValidationError::InvalidTransition(
                    "Cannot promote dismissed feedback.".to_string(),
                )
                .into()),
                FeedbackStatus::Open => {
                    if let Some(existing_op) = item.promoting_op_id.clone() {
                        return Ok((false, Some((item.clone(), existing_op, false))));
                    }
                    let op_id = format!("feedback-promote-{}", item.id);
                    item.promoting_op_id = Some(op_id.clone());
                    Ok((true, Some((item.clone(), op_id, true))))
                }
            }
        })
    }

    /// Release an unfulfilled promotion reservation matching `op_id` after a
    /// confirmed pre-commit TODO failure so the open item can be dismissed or
    /// retried cleanly.
    pub fn clear_promotion_reservation_in_pin(
        dir_pin: &ChamberDirPin,
        id: &str,
        op_id: &str,
    ) -> Result<bool> {
        Self::mutate_in_pin(dir_pin, MAX_FEEDBACK_FILE_BYTES, |items| {
            let Some(item) = items.iter_mut().find(|i| i.id == id) else {
                return Ok((false, false));
            };
            if item.status == FeedbackStatus::Open && item.promoting_op_id.as_deref() == Some(op_id)
            {
                item.promoting_op_id = None;
                return Ok((true, true));
            }
            Ok((false, false))
        })
    }

    /// Dismiss feedback `id` (`Open -> Dismissed`, idempotent if already
    /// `Dismissed`; rejects `Promoted` and items with an active promotion
    /// reservation with `InvalidTransition`).
    pub fn dismiss_in_pin(dir_pin: &ChamberDirPin, id: &str) -> Result<Option<FeedbackItem>> {
        Self::mutate_in_pin(dir_pin, MAX_FEEDBACK_FILE_BYTES, |items| {
            let Some(item) = items.iter_mut().find(|i| i.id == id) else {
                return Ok((false, None));
            };
            match item.status {
                FeedbackStatus::Open => {
                    if item.promoting_op_id.is_some() {
                        return Err(FeedbackValidationError::InvalidTransition(
                            "Feedback is already being promoted to a TODO.".to_string(),
                        )
                        .into());
                    }
                    item.status = FeedbackStatus::Dismissed;
                    Ok((true, Some(item.clone())))
                }
                FeedbackStatus::Dismissed => Ok((false, Some(item.clone()))),
                FeedbackStatus::Promoted => Err(FeedbackValidationError::InvalidTransition(
                    "Feedback was already promoted to a TODO.".to_string(),
                )
                .into()),
            }
        })
    }

    /// Record that feedback `id` was promoted to scheduled TODO `#todo_id` at
    /// `at`. Idempotent if already `Promoted`; rejects `Dismissed`.
    pub fn mark_promoted_in_pin(
        dir_pin: &ChamberDirPin,
        id: &str,
        todo_id: u32,
        at: &str,
    ) -> Result<Option<FeedbackItem>> {
        let at_owned = at.to_string();
        Self::mutate_in_pin(dir_pin, MAX_FEEDBACK_FILE_BYTES, |items| {
            let Some(item) = items.iter_mut().find(|i| i.id == id) else {
                return Ok((false, None));
            };
            match item.status {
                FeedbackStatus::Dismissed => Err(FeedbackValidationError::InvalidTransition(
                    "Cannot promote dismissed feedback.".to_string(),
                )
                .into()),
                FeedbackStatus::Promoted if item.promoted_todo_id.is_some() => {
                    Ok((false, Some(item.clone())))
                }
                _ => {
                    item.status = FeedbackStatus::Promoted;
                    item.promoting_op_id = None;
                    item.promoted_todo_id = Some(todo_id);
                    item.promoted_at = Some(at_owned);
                    Ok((true, Some(item.clone())))
                }
            }
        })
    }

    fn mutate_in_pin<T>(
        dir_pin: &ChamberDirPin,
        max_bytes: u64,
        mutate: impl FnOnce(&mut Vec<FeedbackItem>) -> Result<(bool, T)>,
    ) -> Result<T> {
        let cryo_pin = open_or_create_cryo_dir_pin(dir_pin)?;
        let _ = cryo_pin.recover_interrupted_cas_in_pin(FEEDBACK_FILENAME)?;
        let existing = cryo_pin
            .read_child_file_with_id_and_mode_bounded(FEEDBACK_FILENAME, MAX_FEEDBACK_FILE_BYTES)?;
        let (mut items, prior_owned, mode) = match existing {
            Some((raw_bytes, file_id, mode)) => {
                let parsed = parse_feedback_bytes(
                    &raw_bytes,
                    &cryo_pin.canonical_path().join(FEEDBACK_FILENAME),
                )?;
                (parsed, Some((file_id, raw_bytes)), mode)
            }
            None => (Vec::new(), None, 0o644),
        };
        let (changed, output) = mutate(&mut items)?;
        if !changed {
            return Ok(output);
        }
        let content = serde_json::to_string_pretty(&items)?;
        if content.len() as u64 > max_bytes {
            return Err(FeedbackValidationError::StoreFull {
                max_items: MAX_FEEDBACK_ITEMS,
            }
            .into());
        }
        dir_pin.verify_child_dir_pin(
            &cryo_pin,
            ".cryo",
            "before publishing pinned feedback.json",
        )?;
        let prior = prior_owned
            .as_ref()
            .map(|(file_id, bytes)| (*file_id, bytes.as_slice()));
        let published = cryo_pin.publish_child_file_if_matches_with_sync(
            FEEDBACK_FILENAME,
            prior,
            content.as_bytes(),
            mode,
            &ChamberDirPin::sync_dir,
        )?;
        if published.is_none() {
            anyhow::bail!(
                "{} changed concurrently while updating feedback",
                cryo_pin.canonical_path().join(FEEDBACK_FILENAME).display()
            );
        }
        dir_pin.verify_child_dir_pin(
            &cryo_pin,
            ".cryo",
            "after publishing pinned feedback.json",
        )?;
        Ok(output)
    }
}

#[cfg(test)]
#[path = "unit_tests/feedback.rs"]
mod tests;
