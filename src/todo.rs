use anyhow::{Context, Result};
use chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Canonical minute-precision format used when Cryochamber writes TODO times.
const WAKE_TIME_FMT: &str = "%Y-%m-%dT%H:%M";

const WAKE_TIME_INPUT_FORMATS: &[&str] = &[WAKE_TIME_FMT, "%Y-%m-%dT%H:%M:%S"];

/// Maximum per-attempt reschedule delay. Beyond this, exponential backoff is
/// clamped to one day so a persistently failing TODO still polls once a day.
const RETRY_DELAY_CAP_MINUTES: i64 = 24 * 60;

/// Number of most-recent completed TODOs kept visible in the wake prompt
/// (`display_for_prompt`); older completed items are folded behind a count.
const PROMPT_DONE_ITEMS_SHOWN: usize = 3;

fn format_item(item: &TodoItem) -> String {
    let check = if item.done {
        "x"
    } else if item.claimed {
        "~"
    } else {
        " "
    };
    format!("{}. [{}] {} (at: {})", item.id, check, item.text, item.at)
}

/// A single todo item with an ID, text, scheduled time, and lifecycle state.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TodoItem {
    pub id: u32,
    pub text: String,
    pub done: bool,
    #[serde(default)]
    pub claimed: bool,
    /// Wake/session identifier owning this in-flight claim. Scopes completion
    /// and crash-rescheduling so a later unrelated session can never silently
    /// complete an earlier failed wake's claimed work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim_owner: Option<String>,
    #[serde(default)]
    pub at: String,
    #[serde(default = "default_created")]
    pub created: String,
    /// Optional caller-supplied idempotency / reconciliation token (used by
    /// voice tools to confirm whether an ambiguous IPC or post-publish error
    /// actually persisted on disk) (Round 79 P2-11).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub op_id: Option<String>,
}

#[cfg(test)]
type BeforePinnedTodoSaveHook = Box<dyn FnOnce(&Path)>;

#[cfg(test)]
thread_local! {
    /// Test hook fired right between reading `todo.json` and publishing the
    /// CAS update inside `TodoFile::add_in_pin` (Round 79 P2-12).
    pub(crate) static TEST_BEFORE_PINNED_TODO_SAVE_HOOK: std::cell::RefCell<
        Option<BeforePinnedTodoSaveHook>,
    > = const { std::cell::RefCell::new(None) };
}

fn default_created() -> String {
    "unknown".to_string()
}

#[cfg(test)]
thread_local! {
    /// Optional test override for the new-TODO admission limit so unit
    /// tests can deterministically exercise the exact boundary transition
    /// (add -> claim -> crash retry -> complete) without allocating 64 MiB
    /// (Round 81 P1-3).
    pub(crate) static TEST_MAX_TODO_ADMIT_BYTES: std::cell::Cell<Option<u64>> =
        const { std::cell::Cell::new(None) };
}

/// File-backed TODO operations. This is the single entry point for reading and
/// mutating `todo.json` on disk; higher layers should delegate here instead of
/// open-coding load/mutate/save sequences.
#[derive(Debug, Clone)]
pub struct TodoFile {
    path: PathBuf,
}

pub fn parse_wake_time(input: &str) -> std::result::Result<NaiveDateTime, chrono::ParseError> {
    let mut last_error = None;
    for fmt in WAKE_TIME_INPUT_FORMATS {
        match NaiveDateTime::parse_from_str(input, fmt) {
            Ok(parsed) => return Ok(parsed),
            Err(err) => last_error = Some(err),
        }
    }
    Err(last_error.expect("wake time input format list must not be empty"))
}

/// User-facing description of the wake-time input grammar shared by
/// `cryo-agent time` and `cryo-agent todo add --at`.
pub fn wake_input_usage_error(got: &str) -> String {
    format!(
        "unrecognized time expression {got:?}.\n\
         Accepted forms:\n  \
           +30 minutes            # relative offset (minutes|hours|days|weeks)\n  \
           2026-04-25T10:00       # absolute ISO8601 (also with :SS, a space\n  \
                                  # separator, or date-only = midnight)\n\
         Run `cryo-agent time` for the current time. For natural expressions like\n\
         \"tomorrow 9am\", compute the absolute timestamp yourself and pass it directly."
    )
}

/// Normalize any accepted wake-time input to the canonical `%Y-%m-%dT%H:%M`
/// form: a relative offset resolved against `now`, or an absolute ISO8601
/// timestamp. Anything else fails with the accepted-forms usage error.
pub fn normalize_wake_input(input: &str, now: NaiveDateTime) -> anyhow::Result<String> {
    let s = input.trim();
    if looks_like_iso_date(s) {
        return parse_iso_timestamp(s);
    }
    let offset = parse_relative_offset(s)?;
    let target = now
        .checked_add_signed(offset)
        .ok_or_else(|| anyhow::anyhow!("wake time {input:?} overflows representable date range"))?;
    Ok(target.format(WAKE_TIME_FMT).to_string())
}

/// Heuristic: input starts with `YYYY-MM-DD` → try ISO8601.
fn looks_like_iso_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 10
        && b[0..4].iter().all(|c| c.is_ascii_digit())
        && b[4] == b'-'
        && b[5..7].iter().all(|c| c.is_ascii_digit())
        && b[7] == b'-'
        && b[8..10].iter().all(|c| c.is_ascii_digit())
}

/// Parse an ISO8601-ish absolute timestamp and return it normalized to `%Y-%m-%dT%H:%M`.
pub fn parse_iso_timestamp(s: &str) -> anyhow::Result<String> {
    let dt_formats = [
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M",
        "%Y-%m-%d %H:%M:%S",
    ];
    for fmt in &dt_formats {
        if let Ok(dt) = NaiveDateTime::parse_from_str(s, fmt) {
            return Ok(dt.format(WAKE_TIME_FMT).to_string());
        }
    }
    if let Ok(date) = chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        let dt = date.and_hms_opt(0, 0, 0).unwrap();
        return Ok(dt.format(WAKE_TIME_FMT).to_string());
    }
    anyhow::bail!("{}", wake_input_usage_error(s))
}

/// Parse "+N minutes|hours|days|weeks" (the `+` is optional).
pub fn parse_relative_offset(s: &str) -> anyhow::Result<chrono::Duration> {
    let rel = s.trim_start_matches('+');
    let parts: Vec<&str> = rel.splitn(2, ' ').collect();
    if parts.len() != 2 {
        anyhow::bail!("{}", wake_input_usage_error(s));
    }
    let n: i64 = parts[0]
        .parse()
        .map_err(|_| anyhow::anyhow!("{}", wake_input_usage_error(s)))?;
    // Reject negative offsets: a past `at` time becomes an immediately-due TODO
    // (spurious instant wake). Only non-negative relative offsets are accepted.
    if n < 0 {
        anyhow::bail!("{}", wake_input_usage_error(s));
    }
    let unit = parts[1].trim_end_matches('s');
    let delta = match unit {
        "minute" | "min" => chrono::TimeDelta::try_minutes(n),
        "hour" | "hr" => chrono::TimeDelta::try_hours(n),
        "day" => chrono::TimeDelta::try_days(n),
        "week" => chrono::TimeDelta::try_weeks(n),
        _ => anyhow::bail!("{}", wake_input_usage_error(s)),
    };
    delta.ok_or_else(|| anyhow::anyhow!("relative offset {s:?} overflows representable duration"))
}

impl TodoFile {
    pub fn new(path: impl AsRef<Path>) -> Self {
        Self {
            path: path.as_ref().to_path_buf(),
        }
    }

    pub fn items(&self) -> Result<Vec<TodoItem>> {
        load_items(&self.path)
    }

    pub fn display(&self) -> Result<String> {
        let items = load_items(&self.path)?;
        if items.is_empty() {
            return Ok("No todos.".to_string());
        }
        Ok(items.iter().map(format_item).collect::<Vec<_>>().join("\n"))
    }

    /// Like [`Self::display`], but bounded for the per-session wake prompt:
    /// pending and claimed items are always shown, while only the *last*
    /// [`PROMPT_DONE_ITEMS_SHOWN`] completed items in list order stay
    /// visible. List order approximates creation order (completion times are
    /// not tracked), which is the recency that matters for prompt context.
    /// The daemon injects this list into every session prompt, and done items
    /// are never deleted, so the unbounded form would grow with chamber age
    /// forever.
    pub fn display_for_prompt(&self) -> Result<String> {
        let items = load_items(&self.path)?;
        if items.is_empty() {
            return Ok("No todos.".to_string());
        }
        let done_count = items.iter().filter(|i| i.done).count();
        let hidden = done_count.saturating_sub(PROMPT_DONE_ITEMS_SHOWN);
        if hidden == 0 {
            return Ok(items.iter().map(format_item).collect::<Vec<_>>().join("\n"));
        }
        let mut lines = vec![format!(
            "({hidden} completed TODOs hidden — `cryo-agent todo list` shows all)"
        )];
        let mut done_seen = 0;
        for item in &items {
            if item.done {
                done_seen += 1;
                if done_seen <= hidden {
                    continue;
                }
            }
            lines.push(format_item(item));
        }
        Ok(lines.join("\n"))
    }

    pub fn next_wake_time(&self) -> Result<Option<String>> {
        Ok(load_items(&self.path)?
            .iter()
            .filter(|i| !i.done && !i.claimed && !i.at.is_empty())
            .map(|i| i.at.as_str())
            .min()
            .map(String::from))
    }

    pub fn next_valid_wake(&self) -> Result<Option<NaiveDateTime>> {
        Ok(load_items(&self.path)?
            .iter()
            .filter(|i| !i.done && !i.claimed && !i.at.is_empty())
            .filter_map(|i| {
                let parsed = parse_wake_time(&i.at);
                if parsed.is_err() {
                    eprintln!(
                        "Daemon: Skipping TODO #{} with invalid at value: {:?}",
                        i.id, i.at
                    );
                }
                parsed.ok()
            })
            .min())
    }

    fn todo_admit_limit() -> u64 {
        #[cfg(test)]
        if let Some(limit) = TEST_MAX_TODO_ADMIT_BYTES.with(|c| c.get()) {
            return limit;
        }
        crate::persistence::MAX_TODO_ADMIT_BYTES
    }

    pub fn add(&self, text: String, at: String) -> Result<u32> {
        self.add_with_op_id(text, at, None)
    }

    pub fn add_with_op_id(&self, text: String, at: String, op_id: Option<String>) -> Result<u32> {
        let mut items = load_items(&self.path)?;
        let (id, inserted) = add_item_in_vec(&mut items, text, at, op_id);
        // Idempotent replay of an already-recorded `op_id` or pending duplicate
        // returns immediately without re-serializing, writing, or enforcing the
        // new-item admission cap (Round 82 P3-1).
        if !inserted {
            return Ok(id);
        }
        let content = serde_json::to_string(&items)?;
        let max_bytes = Self::todo_admit_limit();
        if content.len() as u64 > max_bytes {
            anyhow::bail!(
                "todo.json {} serialized size ({} bytes) exceeds {max_bytes}-byte admission limit; \
                 run `cryo clean` or archive historical TODOs before adding more",
                self.path.display(),
                content.len()
            );
        }
        crate::persistence::write_atomic(&self.path, content)
            .with_context(|| format!("Failed to write {}", self.path.display()))?;
        Ok(id)
    }

    /// Descriptor-anchored, CAS-guarded TODO addition strictly relative to
    /// `dir_pin` so an offline voice fallback can never overwrite a
    /// replacement chamber's `todo.json` or recreate a deleted chamber
    /// directory (Round 79 P2-12, Round 81 P1-3).
    pub fn add_in_pin(
        dir_pin: &crate::lifecycle::ChamberDirPin,
        text: String,
        at: String,
        op_id: Option<String>,
    ) -> Result<u32> {
        let _ = dir_pin.recover_interrupted_cas_in_pin("todo.json")?;
        let existing = dir_pin.read_child_file_with_id_and_mode_bounded("todo.json", u64::MAX)?;
        let (mut items, prior_owned, mode) = match existing {
            Some((raw_bytes, file_id, mode)) => {
                let parsed =
                    parse_todo_bytes(&raw_bytes, &dir_pin.canonical_path().join("todo.json"))?;
                (parsed, Some((file_id, raw_bytes)), mode)
            }
            None => (Vec::new(), None, 0o644),
        };
        let (id, inserted) = add_item_in_vec(&mut items, text, at, op_id);
        if !inserted {
            return Ok(id);
        }
        let content = serde_json::to_string(&items)?;
        let max_bytes = Self::todo_admit_limit();
        if content.len() as u64 > max_bytes {
            anyhow::bail!(
                "todo.json {} serialized size ({} bytes) exceeds {max_bytes}-byte admission limit; \
                 preserving previous file (run `cryo clean` or archive historical TODOs)",
                dir_pin.canonical_path().join("todo.json").display(),
                content.len()
            );
        }
        #[cfg(test)]
        if let Some(hook) = TEST_BEFORE_PINNED_TODO_SAVE_HOOK.with(|cell| cell.borrow_mut().take())
        {
            hook(dir_pin.canonical_path());
        }
        dir_pin.verify("before publishing pinned todo.json")?;
        let prior = prior_owned
            .as_ref()
            .map(|(file_id, bytes)| (*file_id, bytes.as_slice()));
        let published = dir_pin.publish_child_file_if_matches_with_sync(
            "todo.json",
            prior,
            content.as_bytes(),
            mode,
            &crate::lifecycle::ChamberDirPin::sync_dir,
        )?;
        if published.is_none() {
            anyhow::bail!(
                "todo.json in {} changed concurrently while adding TODO",
                dir_pin.canonical_path().display()
            );
        }
        dir_pin.verify("after publishing pinned todo.json")?;
        Ok(id)
    }

    /// Look up a persisted TODO item by its caller-supplied `op_id` strictly
    /// through `dir_pin` to reconcile ambiguous IPC or post-publish outcomes.
    /// Treats an existing but empty/whitespace-only `todo.json` as an uncertain
    /// inspection error rather than confirmed absence (Round 79 P2-11, Round 80
    /// P1-3, Round 81 P1-3, Round 82 P2-14).
    pub fn find_by_op_id_in_pin(
        dir_pin: &crate::lifecycle::ChamberDirPin,
        op_id: &str,
    ) -> Result<Option<TodoItem>> {
        let Some((raw_bytes, _, _)) =
            dir_pin.read_child_file_with_id_and_mode_bounded("todo.json", u64::MAX)?
        else {
            return Ok(None);
        };
        let path = dir_pin.canonical_path().join("todo.json");
        let text = std::str::from_utf8(&raw_bytes)
            .with_context(|| format!("{} is not valid UTF-8", path.display()))?;
        if text.trim().is_empty() {
            anyhow::bail!(
                "{} exists but is empty; TODO receipt inspection is uncertain",
                path.display()
            );
        }
        let items: Vec<TodoItem> = serde_json::from_str(text)
            .with_context(|| format!("Failed to parse {}", path.display()))?;
        Ok(items
            .into_iter()
            .find(|item| item.op_id.as_deref() == Some(op_id)))
    }

    pub fn done(&self, id: u32) -> Result<()> {
        self.update(|items| {
            let item = items
                .iter_mut()
                .find(|i| i.id == id)
                .with_context(|| format!("Todo item {id} not found"))?;
            item.done = true;
            item.claimed = false;
            item.claim_owner = None;
            Ok(())
        })
    }

    pub fn remove(&self, id: u32) -> Result<()> {
        self.update(|items| {
            let pos = items
                .iter()
                .position(|i| i.id == id)
                .with_context(|| format!("Todo item {id} not found"))?;
            items.remove(pos);
            Ok(())
        })
    }

    pub fn claim_due(&self, now: &NaiveDateTime) -> Result<Vec<TodoItem>> {
        self.claim_due_inner(now, None)
    }

    pub fn claim_due_for(&self, now: &NaiveDateTime, owner: &str) -> Result<Vec<TodoItem>> {
        self.claim_due_inner(now, Some(owner))
    }

    fn claim_due_inner(&self, now: &NaiveDateTime, owner: Option<&str>) -> Result<Vec<TodoItem>> {
        let mut items = load_items(&self.path)?;
        let mut claimed = Vec::new();
        for item in &mut items {
            if item.done || item.claimed || item.at.is_empty() {
                continue;
            }
            if let Ok(at) = parse_wake_time(&item.at) {
                if at <= *now {
                    item.claimed = true;
                    item.claim_owner = owner.map(str::to_string);
                    claimed.push(item.clone());
                }
            }
        }
        if !claimed.is_empty() {
            save_items(&self.path, &items)?;
        }
        Ok(claimed)
    }

    pub fn complete_claimed(&self) -> Result<Vec<TodoItem>> {
        self.complete_claimed_inner(None)
    }

    /// Complete only claimed TODOs belonging to `owner` so a later session
    /// cannot accidentally complete an earlier failed wake's still-claimed work.
    pub fn complete_claimed_for(&self, owner: &str) -> Result<Vec<TodoItem>> {
        self.complete_claimed_inner(Some(owner))
    }

    fn complete_claimed_inner(&self, owner: Option<&str>) -> Result<Vec<TodoItem>> {
        self.update(|items| {
            let mut completed = Vec::new();
            for item in items.iter_mut() {
                if item.done || !item.claimed {
                    continue;
                }
                if let Some(expected) = owner {
                    if item.claim_owner.as_deref() != Some(expected) {
                        continue;
                    }
                }
                item.done = true;
                item.claimed = false;
                item.claim_owner = None;
                completed.push(item.clone());
            }
            Ok(completed)
        })
    }

    pub fn reschedule_claimed_after_crash(&self, now: NaiveDateTime) -> Result<Vec<u32>> {
        self.reschedule_claimed_for_after_crash(now, None)
    }

    /// Reschedule claimed TODOs after a crash. When `owner` is `Some(id)`,
    /// reschedules only claims owned by that wake; when `None` (daemon startup
    /// crash recovery), reschedules all orphaned claims.
    pub fn reschedule_claimed_for_after_crash(
        &self,
        now: NaiveDateTime,
        owner: Option<&str>,
    ) -> Result<Vec<u32>> {
        self.update(|items| {
            let mut consumed = Vec::new();
            for item in items.iter_mut() {
                if item.done || !item.claimed {
                    continue;
                }
                if let Some(expected) = owner {
                    if item.claim_owner.as_deref() != Some(expected) {
                        continue;
                    }
                }
                consumed.push((item.text.clone(), item.at.clone()));
                item.done = true;
                item.claimed = false;
                item.claim_owner = None;
            }

            let mut ids = Vec::with_capacity(consumed.len());
            for (text, _) in consumed {
                let (new_text, attempt) = bump_attempt(&text);
                let delay_min = retry_delay_minutes(attempt);
                let at = now
                    .checked_add_signed(chrono::TimeDelta::minutes(delay_min))
                    .unwrap_or(now);
                let at_str = at.format(WAKE_TIME_FMT).to_string();

                if let Some(existing) = items
                    .iter()
                    .find(|i| !i.done && !i.claimed && i.text == new_text && i.at == at_str)
                {
                    ids.push(existing.id);
                    continue;
                }

                let id = items.iter().map(|i| i.id).max().unwrap_or(0) + 1;
                let created = chrono::Local::now()
                    .naive_local()
                    .format("%Y-%m-%dT%H:%M:%S")
                    .to_string();
                items.push(TodoItem {
                    id,
                    text: new_text,
                    done: false,
                    claimed: false,
                    claim_owner: None,
                    at: at_str,
                    created,
                    op_id: None,
                });
                ids.push(id);
            }

            Ok(ids)
        })
    }

    fn update<R>(&self, f: impl FnOnce(&mut Vec<TodoItem>) -> Result<R>) -> Result<R> {
        let mut items = load_items(&self.path)?;
        let output = f(&mut items)?;
        save_items(&self.path, &items)?;
        Ok(output)
    }
}

/// Insert a TODO item into `items` unless an identical `op_id` or pending
/// `(text, at)` already exists. Returns `(id, inserted)` so callers can return
/// immediately on idempotent replays without rewriting or re-checking admission
/// limits (Round 82 P3-1).
fn add_item_in_vec(
    items: &mut Vec<TodoItem>,
    text: String,
    at: String,
    op_id: Option<String>,
) -> (u32, bool) {
    if let Some(ref oid) = op_id {
        if let Some(existing) = items
            .iter()
            .find(|i| i.op_id.as_deref() == Some(oid.as_str()))
        {
            return (existing.id, false);
        }
    }
    if let Some(existing) = items
        .iter()
        .find(|i| !i.done && !i.claimed && i.text == text && i.at == at)
    {
        return (existing.id, false);
    }
    let id = items.iter().map(|i| i.id).max().unwrap_or(0) + 1;
    let created = chrono::Local::now()
        .naive_local()
        .format("%Y-%m-%dT%H:%M:%S")
        .to_string();
    items.push(TodoItem {
        id,
        text,
        done: false,
        claimed: false,
        claim_owner: None,
        at,
        created,
        op_id,
    });
    (id, true)
}

fn parse_todo_bytes(bytes: &[u8], path: &Path) -> Result<Vec<TodoItem>> {
    let content = std::str::from_utf8(bytes)
        .with_context(|| format!("{} is not valid UTF-8", path.display()))?;
    if content.trim().is_empty() {
        // File exists but is empty — likely caught mid-write (truncate-then-write
        // race). Treat as no items rather than hard-erroring, which would
        // otherwise silently disable all scheduling and retry. Mirrors
        // `state::load_state`.
        return Ok(Vec::new());
    }
    serde_json::from_str(content).with_context(|| format!("Failed to parse {}", path.display()))
}

fn load_items(path: &Path) -> Result<Vec<TodoItem>> {
    // Use non-blocking, symlink-rejecting regular-file reads without a fixed
    // byte cutoff so FIFOs/special files never block AND existing large
    // histories plus mandatory claim/retry transitions at or above the
    // admission cap always remain readable (Round 79 P2-13, Round 81 P1-3).
    let Some((bytes, _)) = crate::persistence::read_regular_file_nonblocking(path, "todo.json")?
    else {
        return Ok(Vec::new());
    };
    parse_todo_bytes(&bytes, path)
}

fn save_items(path: &Path, items: &[TodoItem]) -> Result<()> {
    // Mandatory state transitions (`claim_due`, `complete_claimed`,
    // `reschedule_claimed_after_crash`, `done`, `remove`) are never blocked by
    // the new-TODO admission cap so acknowledged work can always be claimed
    // and retried (CLAUDE.md invariant 3, Round 81 P1-3).
    let content = serde_json::to_string(items)?;
    crate::persistence::write_atomic(path, content)
        .with_context(|| format!("Failed to write {}", path.display()))?;
    Ok(())
}

fn parse_attempt(text: &str) -> (String, u32) {
    if let Some(open) = text.rfind(" (attempt ") {
        let rest = &text[open + " (attempt ".len()..];
        if let Some(inner) = rest.strip_suffix(')') {
            if let Ok(n) = inner.parse::<u32>() {
                return (text[..open].to_string(), n);
            }
        }
    }
    (text.to_string(), 0)
}

fn bump_attempt(text: &str) -> (String, u32) {
    let (base, prev) = parse_attempt(text);
    let next = prev.saturating_add(1);
    (format!("{base} (attempt {next})"), next)
}

fn retry_delay_minutes(attempt: u32) -> i64 {
    let k = attempt.max(1);
    if k >= 11 {
        return RETRY_DELAY_CAP_MINUTES;
    }
    (1i64 << k).min(RETRY_DELAY_CAP_MINUTES)
}

#[cfg(test)]
#[path = "unit_tests/todo.rs"]
mod tests;
