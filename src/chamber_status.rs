use crate::channel::store::MessageStore;
use crate::message::Message;
use pulldown_cmark::{html, Event, Options, Parser, Tag, TagEnd};
use serde::Serialize;
use std::path::Path;

/// Parse `cryo.toml` text into a flat list of display rows for the Settings
/// drawer. Top-level scalars become single rows; the `provider` table and
/// legacy `providers` array are expanded to provider rows (name + the *keys*
/// of env maps, never the values, since they may hold API secrets). Unknown
/// sections collapse to a placeholder row. Returns an empty vector for empty
/// or unparseable input so the frontend can fall back to the raw text view.
pub fn parse_settings_rows(src: &str) -> Vec<SettingsRow> {
    if src.is_empty() {
        return Vec::new();
    }
    // The toml v1 crate's `s.parse::<Value>()` parses a single value, not a
    // document. For a TOML document we need `from_str::<Table>`.
    let table: toml::Table = match toml::from_str(src) {
        Ok(t) => t,
        Err(_) => return Vec::new(),
    };

    let mut rows = Vec::new();
    for (key, val) in &table {
        match val {
            toml::Value::String(_)
            | toml::Value::Integer(_)
            | toml::Value::Float(_)
            | toml::Value::Boolean(_)
            | toml::Value::Datetime(_) => rows.push(SettingsRow {
                key: key.clone(),
                value: format_scalar(val),
                kind: "scalar".into(),
            }),
            toml::Value::Array(arr) if key == "providers" => {
                for (i, prov) in arr.iter().enumerate() {
                    rows.push(provider_row(i, prov));
                }
            }
            toml::Value::Array(arr) if arr.iter().all(is_scalar) => rows.push(SettingsRow {
                key: key.clone(),
                value: format_scalar_array(arr),
                kind: "scalar".into(),
            }),
            toml::Value::Array(arr) => rows.push(SettingsRow {
                key: key.clone(),
                value: format!("[{} items]", arr.len()),
                kind: "section".into(),
            }),
            toml::Value::Table(table) if key == "provider" => {
                rows.push(provider_table_row("provider".to_string(), table));
            }
            toml::Value::Table(_) => rows.push(SettingsRow {
                key: key.clone(),
                value: "[table]".into(),
                kind: "section".into(),
            }),
        }
    }
    rows
}

fn is_scalar(value: &toml::Value) -> bool {
    matches!(
        value,
        toml::Value::String(_)
            | toml::Value::Integer(_)
            | toml::Value::Float(_)
            | toml::Value::Boolean(_)
            | toml::Value::Datetime(_)
    )
}

fn format_scalar(value: &toml::Value) -> String {
    match value {
        toml::Value::String(s) => format!("\"{s}\""),
        toml::Value::Integer(i) => i.to_string(),
        toml::Value::Float(f) => f.to_string(),
        toml::Value::Boolean(b) => b.to_string(),
        toml::Value::Datetime(d) => d.to_string(),
        _ => String::new(),
    }
}

fn format_scalar_array(arr: &[toml::Value]) -> String {
    let parts: Vec<String> = arr.iter().map(format_scalar).collect();
    format!("[{}]", parts.join(", "))
}

fn provider_row(index: usize, value: &toml::Value) -> SettingsRow {
    let table = match value.as_table() {
        Some(t) => t,
        None => {
            return SettingsRow {
                key: format!("providers[{index}]"),
                value: "(invalid)".into(),
                kind: "section".into(),
            }
        }
    };
    provider_table_row(format!("providers[{index}]"), table)
}

fn provider_table_row(key: String, table: &toml::Table) -> SettingsRow {
    let name = table
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("(unnamed)");
    let env_keys: Vec<&str> = table
        .get("env")
        .and_then(|v| v.as_table())
        .map(|env| env.keys().map(String::as_str).collect())
        .unwrap_or_default();
    let env_summary = if env_keys.is_empty() {
        String::new()
    } else {
        format!(" · env: {}", env_keys.join(", "))
    };
    SettingsRow {
        key,
        value: format!("{name}{env_summary}"),
        kind: "section".into(),
    }
}

/// Render markdown to HTML, escaping any embedded raw HTML so plan.md can't
/// inject script tags into the hub UI. Output is empty when input is empty.
pub fn render_markdown_safe(src: &str) -> String {
    if src.is_empty() {
        return String::new();
    }
    let opts = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    // CommonMark links do not nest, so a single flag pairs each neutralized
    // link-start with its end tag.
    let mut in_unsafe_link = false;
    let parser = Parser::new_ext(src, opts).map(move |event| match event {
        Event::Html(s) | Event::InlineHtml(s) => Event::Text(s),
        // Drop raw images — they're a side-channel for fetching arbitrary URLs
        // from the operator's browser, and plan.md is reference text, not a
        // gallery. Keeps the rendered output minimal and predictable.
        Event::Start(Tag::Image { .. }) => Event::Start(Tag::Emphasis),
        Event::End(TagEnd::Image) => Event::End(TagEnd::Emphasis),
        // A `javascript:` (or other non-web-scheme) destination clicked in
        // the hub UI runs in the hub's origin, where the operator's bearer
        // token lives. Chamber files are agent-written, i.e. untrusted; an
        // unsafe link renders as plain emphasis instead.
        Event::Start(Tag::Link { ref dest_url, .. }) if !safe_link_dest(dest_url) => {
            in_unsafe_link = true;
            Event::Start(Tag::Emphasis)
        }
        Event::End(TagEnd::Link) if in_unsafe_link => {
            in_unsafe_link = false;
            Event::End(TagEnd::Emphasis)
        }
        other => other,
    });
    let mut out = String::with_capacity(src.len() + src.len() / 4);
    html::push_html(&mut out, parser);
    out
}

/// Whether a markdown link destination is safe to emit as an `href`.
///
/// Browsers strip ASCII whitespace and control characters when parsing URLs,
/// so `jav\tascript:` reaches the click as `javascript:` — the same stripping
/// happens here before the scheme is read. A destination with a scheme must
/// use one of the plain web schemes; scheme-less destinations (relative
/// paths, fragments) stay, since they cannot carry a script scheme.
fn safe_link_dest(dest: &str) -> bool {
    let cleaned: String = dest
        .chars()
        .filter(|c| !c.is_ascii_whitespace() && !c.is_ascii_control())
        .collect();
    let lower = cleaned.to_ascii_lowercase();
    match lower.find(':') {
        // A ':' after '/', '?' or '#' is path/query/fragment data, not a scheme.
        Some(colon) if !lower[..colon].contains(['/', '?', '#']) => {
            matches!(&lower[..colon], "http" | "https" | "mailto")
        }
        _ => true,
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ChamberStatus {
    pub running: bool,
    pub agent_running: bool,
    pub session: u32,
    /// The command that will actually run: a `cryo start --agent` override
    /// from `timer.json` when one is in force, else `cryo.toml`'s `agent`.
    pub agent: String,
    /// What `cryo.toml` says, which is the value an editor writes back. Equal
    /// to `agent` unless a CLI override is in force — and when they differ, a
    /// restart alone will not make `config_agent` take effect.
    pub config_agent: String,
    pub log_tail: String,
    pub daily_digests: Vec<crate::log::DailyDigest>,
    pub next_wake: Option<String>,
    pub notes_content: String,
    pub notes_html: String,
    pub plan_content: String,
    pub plan_html: String,
    /// Raw `cryo.toml` text. Kept server-side (e.g. to derive `settings_rows`)
    /// but never serialized: it can contain a provider API key. The hub UI must
    /// use `has_config` + the masked `settings_rows` instead.
    #[serde(skip)]
    pub config_content: String,
    /// Whether a non-empty `cryo.toml` exists, so the UI can distinguish an
    /// absent config from one that failed to parse — without shipping the text.
    pub has_config: bool,
    pub settings_rows: Vec<SettingsRow>,
    pub project_dirs: Vec<String>,
    pub task: Option<String>,
    pub session_summary: Option<String>,
    pub completed: bool,
    pub completion_summary: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SettingsRow {
    pub key: String,
    pub value: String,
    pub kind: String,
}

/// Structured metadata for a `kind = "call_summary"` outbox message, so
/// clients can render a dedicated Call Summary card and link to the saved
/// transcript file under `calls/`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CallSummaryMeta {
    pub caller: String,
    pub duration_secs: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transcript: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_todos_count: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delegated_tasks_count: Option<u32>,
}

/// Extract structured call summary metadata from a mailbox message's frontmatter.
pub fn call_summary_meta(msg: &Message) -> Option<CallSummaryMeta> {
    if msg.metadata.get("kind").map(String::as_str) != Some("call_summary") {
        return None;
    }
    let caller = msg
        .metadata
        .get("caller")
        .cloned()
        .unwrap_or_else(|| msg.from.clone());
    let duration_secs = msg
        .metadata
        .get("duration_secs")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    let transcript = msg.metadata.get("transcript").cloned();
    let call_id = msg.metadata.get("call_id").cloned();
    let started_at = msg.metadata.get("started_at").cloned();
    let created_todos_count = msg
        .metadata
        .get("created_todos_count")
        .and_then(|v| v.parse::<u32>().ok());
    let delegated_tasks_count = msg
        .metadata
        .get("delegated_tasks_count")
        .and_then(|v| v.parse::<u32>().ok());
    Some(CallSummaryMeta {
        caller,
        duration_secs,
        transcript,
        call_id,
        started_at,
        created_todos_count,
        delegated_tasks_count,
    })
}

/// Structured metadata for a `kind = "call_request"` outbox message produced
/// when the chamber agent calls `cryo-agent call`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CallRequestMeta {
    pub request_id: String,
    pub subject: String,
    pub urgency: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
}

/// Extract structured call-request metadata from a mailbox message's
/// frontmatter, enriching live `status` from `<chamber>/calls/requests/<id>.json`
/// when `chamber_dir` is available.
pub fn call_request_meta(msg: &Message, chamber_dir: Option<&Path>) -> Option<CallRequestMeta> {
    if msg.metadata.get("kind").map(String::as_str) != Some("call_request") {
        return None;
    }
    let request_id = msg.metadata.get("call_request_id")?.clone();
    let subject = msg
        .metadata
        .get("call_subject")
        .cloned()
        .unwrap_or_else(|| msg.subject.clone());
    let urgency = msg
        .metadata
        .get("call_urgency")
        .cloned()
        .unwrap_or_else(|| "normal".into());
    let files = msg
        .metadata
        .get("call_files")
        .map(|raw| {
            let trimmed = raw.trim();
            if trimmed.starts_with('[') {
                if let Ok(parsed) = serde_json::from_str::<Vec<String>>(trimmed) {
                    return parsed
                        .into_iter()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect();
                }
            }
            raw.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let status = chamber_dir
        .and_then(|dir| {
            crate::call_request::peek_call_request(
                dir,
                &request_id,
                chrono::Local::now().naive_local(),
            )
        })
        .map(|req| req.status.as_str().to_string());
    Some(CallRequestMeta {
        request_id,
        subject,
        urgency,
        files,
        status,
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct ChamberMessage {
    pub id: String,
    pub direction: String,
    pub from: String,
    pub subject: String,
    pub body: String,
    pub timestamp: String,
    pub session: Option<u32>,
    pub is_question: bool,
    pub thread_id: Option<String>,
    pub shared_from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call_meta: Option<CallSummaryMeta>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call_request: Option<CallRequestMeta>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChamberOverview {
    pub running: bool,
    pub agent_running: bool,
    pub session: Option<u32>,
    pub next_wake: Option<String>,
    pub next_wake_display: Option<String>,
    pub wake_imminent: bool,
    pub has_open_question: bool,
    pub has_missed_call: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_missed_call: Option<crate::call_request::MissedCallSummary>,
    pub task: Option<String>,
    pub last_message_preview: Option<String>,
    pub completed: bool,
}

pub fn status(dir: &Path) -> ChamberStatus {
    let cfg = crate::config::load_config(&crate::config::config_path(dir))
        .ok()
        .flatten()
        .unwrap_or_default();

    let state = crate::state::load_state(&crate::state::state_path(dir))
        .ok()
        .flatten();
    let (running, agent_running) = runtime_flags(state.as_ref());
    let session = state.as_ref().map(|st| st.session_number).unwrap_or(0);
    let agent = state
        .as_ref()
        .and_then(|st| st.agent_override.as_deref())
        .unwrap_or(&cfg.agent)
        .to_string();
    let config_agent = cfg.agent.clone();

    let log_file = crate::log::log_path(dir);
    let log_text = std::fs::read_to_string(&log_file).unwrap_or_default();
    let current = crate::log::current_session(&log_text).unwrap_or_default();
    let completion_summary = crate::log::session_plan_complete(current);
    let completed = completion_summary.is_some();

    let plan_content = std::fs::read_to_string(dir.join("plan.md")).unwrap_or_default();
    let plan_html = render_markdown_safe(&plan_content);
    let notes_content = std::fs::read_to_string(dir.join("NOTES.md")).unwrap_or_default();
    let notes_html = render_markdown_safe(&notes_content);
    let config_content = std::fs::read_to_string(dir.join("cryo.toml")).unwrap_or_default();
    let has_config = !config_content.is_empty();
    let settings_rows = parse_settings_rows(&config_content);
    let project_dirs: Vec<String> = cfg
        .project_dirs
        .iter()
        .map(|p| p.display().to_string())
        .collect();

    ChamberStatus {
        running,
        agent_running,
        session,
        agent,
        config_agent,
        log_tail: crate::log::recent_sessions(&log_text, 5)
            .unwrap_or_default()
            .to_owned(),
        daily_digests: crate::log::digests_from_text(&log_text, 3),
        next_wake: next_wake(dir),
        notes_content,
        notes_html,
        plan_content,
        plan_html,
        config_content,
        has_config,
        settings_rows,
        project_dirs,
        task: crate::log::session_task(current),
        session_summary: crate::log::session_summary(current),
        completed,
        completion_summary,
    }
}

pub fn messages(dir: &Path) -> Vec<ChamberMessage> {
    let store = MessageStore::new(dir.to_path_buf());
    let sessions = message_sessions(dir);
    let mut all = Vec::new();
    collect_messages(&store, dir, &sessions, "inbox/archive", "inbox", &mut all);
    collect_messages(&store, dir, &sessions, "inbox", "inbox", &mut all);
    collect_messages(&store, dir, &sessions, "outbox", "outbox", &mut all);
    collect_messages(&store, dir, &sessions, "outbox/archive", "outbox", &mut all);
    collect_messages(&store, dir, &sessions, "outbox/failed", "outbox", &mut all);
    all.sort_by(|a, b| a.timestamp.cmp(&b.timestamp));
    all
}

#[derive(Serialize)]
pub struct MessagePage {
    pub messages: Vec<ChamberMessage>,
    pub next: Option<String>,
}

pub fn message_page(dir: &Path, before: Option<&str>, limit: usize) -> anyhow::Result<MessagePage> {
    anyhow::ensure!(
        (1..=100).contains(&limit),
        "limit must be between 1 and 100"
    );
    let (rows, next) = MessageStore::new(dir.to_path_buf()).page(before, limit)?;
    let sessions = message_sessions(dir);
    let messages = rows
        .into_iter()
        .map(|(source, filename, msg)| {
            message_model(
                dir,
                &filename,
                &msg,
                source.split('/').next().unwrap(),
                &source,
                &sessions,
            )
        })
        .collect();
    Ok(MessagePage { messages, next })
}

/// Stable id of a mailbox message: its *top-level* mailbox (`inbox` or
/// `outbox`) joined to the message file name. Both the messages list and the
/// SSE `message` event must use this, so a pushed message can be matched
/// against the fetched list instead of being rendered twice.
///
/// Inbox IDs survive archive-on-claim. Historical outbox archive and failed
/// entries retain the same IDs they had in the live outbox.
/// Filenames already carry a timestamp, a content hash and a counter, so
/// collapsing the sub-box cannot make two distinct messages share an id.
pub fn message_id(source: &str, filename: &str) -> String {
    let top_box = source.split('/').next().unwrap_or(source);
    format!("{top_box}/{filename}")
}

/// [`message_id`] for a message *file path* — the path `MessageStore::send_in`
/// returns, or the one a file watcher reports.
pub fn message_id_for_path(source: &str, path: &Path) -> String {
    let filename = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    message_id(source, &filename)
}

pub fn todos(dir: &Path) -> Vec<crate::todo::TodoItem> {
    crate::todo::TodoFile::new(dir.join("todo.json"))
        .items()
        .unwrap_or_default()
}

pub fn feedback(dir: &Path) -> Vec<crate::feedback::FeedbackItem> {
    crate::feedback::FeedbackFile::load_readonly(dir)
}

pub fn overview(dir: &Path) -> ChamberOverview {
    let state = crate::state::load_state(&crate::state::state_path(dir))
        .ok()
        .flatten();
    let next_wake = next_wake(dir);
    let current_session = crate::log::read_current_session_tail(&crate::log::log_path(dir));
    let current = current_session.as_deref().unwrap_or_default();

    let (running, agent_running) = runtime_flags(state.as_ref());

    let mailbox = scan_mailbox_overview(dir);
    let last_human_activity = match (mailbox.last_human_reply, mailbox.last_call_summary) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    };
    let latest_missed_call = crate::call_request::latest_unhandled_missed_call(
        dir,
        last_human_activity,
        chrono::Local::now().naive_local(),
    );

    ChamberOverview {
        running,
        agent_running,
        session: state.as_ref().map(|st| st.session_number),
        next_wake_display: next_wake.clone(),
        wake_imminent: wake_imminent(next_wake.as_deref()),
        next_wake,
        has_open_question: mailbox.has_open_question,
        has_missed_call: latest_missed_call.is_some(),
        latest_missed_call,
        task: crate::log::session_task(current),
        last_message_preview: mailbox.last_message_preview,
        completed: crate::log::session_plan_complete(current).is_some(),
    }
}

/// True iff the chamber has an open agent-asked question — that is, the
/// most recent outbox message marked `is_question` is newer than the most
/// recent human inbox reply (across `inbox/` and `inbox/archive/`).
///
/// `operator` and `cryochamber` inbox messages are *not* counted as
/// replies; they represent system actions (wake signals, fallback notices)
/// rather than answers from the user.
pub fn has_open_question(dir: &Path) -> bool {
    let (last_human_reply, _) = scan_inbox_overview(dir, false);
    let (has_question, _, _) = scan_outbox_overview(dir, last_human_reply, None, false, false);
    has_question
}

struct MailboxOverview {
    last_human_reply: Option<chrono::NaiveDateTime>,
    last_call_summary: Option<chrono::NaiveDateTime>,
    has_open_question: bool,
    last_message_preview: Option<String>,
}

type PreviewCandidate = (chrono::NaiveDateTime, String, Option<String>);
type NonstandardBoxFile = (String, crate::message::MessageFile);
type StandardBoxFile = (chrono::NaiveDateTime, String, crate::message::MessageFile);

/// Parse the `YYYY-MM-DDTHH-MM-SS_` timestamp prefix produced by
/// [`crate::message::write_message`]. Legacy/custom filenames return `None` and
/// are always inspected rather than skipped by reverse-chronological early exit.
fn filename_timestamp_prefix(filename: &str) -> Option<chrono::NaiveDateTime> {
    let prefix = filename.get(..19)?;
    if filename.as_bytes().get(19) != Some(&b'_') {
        return None;
    }
    chrono::NaiveDateTime::parse_from_str(prefix, "%Y-%m-%dT%H-%M-%S").ok()
}

fn collect_box_files(
    dir: &Path,
    subdirs: &[&str],
) -> (Vec<NonstandardBoxFile>, Vec<StandardBoxFile>) {
    let mut nonstandard = Vec::new();
    let mut standard = Vec::new();
    let mut seen_filenames = std::collections::HashSet::new();
    for subdir in subdirs {
        let box_dir = dir.join("messages").join(subdir);
        let Ok(files) = crate::message::list_message_files(&box_dir) else {
            continue;
        };
        for file in files {
            // A concurrent daemon archive move can leave a file visible in both
            // live and archive listings across consecutive `read_dir` calls.
            if !seen_filenames.insert(file.filename.clone()) {
                continue;
            }
            if let Some(ts) = filename_timestamp_prefix(&file.filename) {
                standard.push((ts, (*subdir).to_string(), file));
            } else {
                nonstandard.push(((*subdir).to_string(), file));
            }
        }
    }
    standard.sort_by(|(ts_a, _, file_a), (ts_b, _, file_b)| {
        ts_b.cmp(ts_a)
            .then_with(|| file_b.filename.cmp(&file_a.filename))
    });
    (nonstandard, standard)
}

/// Parse a mailbox file tolerating an in-flight archive/failed move between
/// directory enumeration and `open()`, matching `MessageStore::page`.
fn parse_box_file_stable(
    dir: &Path,
    subdir: &str,
    file: &crate::message::MessageFile,
) -> Option<Message> {
    crate::message::parse_message_file(&file.path)
        .or_else(|err| {
            if subdir.contains('/') {
                return Err(err);
            }
            let base = dir.join("messages").join(subdir);
            crate::message::parse_message_file(&base.join("archive").join(&file.filename)).or_else(
                |_| crate::message::parse_message_file(&base.join("failed").join(&file.filename)),
            )
        })
        .ok()
}

fn consider_preview(best: &mut Option<PreviewCandidate>, filename: &str, msg: &Message) {
    // Exclude owner-only call_request cards from the shared chamber preview so
    // guests cannot read outbound call briefs via GET /api/chambers.
    if msg.metadata.get("kind").map(String::as_str) == Some("call_request") {
        return;
    }
    let replaces = match best {
        None => true,
        Some((best_ts, best_file, _)) => (msg.timestamp, filename) > (*best_ts, best_file.as_str()),
    };
    if replaces {
        *best = Some((msg.timestamp, filename.to_string(), preview_body(&msg.body)));
    }
}

/// Scan `inbox/` and `inbox/archive/` newest-first in a single pass to find
/// the latest human reply timestamp and (optionally) the newest inbox preview
/// candidate, stopping as soon as older timestamp-prefixed files cannot beat
/// the best results already seen.
fn scan_inbox_overview(
    dir: &Path,
    need_preview: bool,
) -> (Option<chrono::NaiveDateTime>, Option<PreviewCandidate>) {
    let (nonstandard, standard) = collect_box_files(dir, &["inbox", "inbox/archive"]);
    let mut best_human_ts: Option<chrono::NaiveDateTime> = None;
    let mut best_preview: Option<PreviewCandidate> = None;

    for (subdir, file) in nonstandard {
        let Some(msg) = parse_box_file_stable(dir, &subdir, &file) else {
            continue;
        };
        if is_human_reply_sender(&msg.from) {
            best_human_ts = Some(match best_human_ts {
                Some(prev) => prev.max(msg.timestamp),
                None => msg.timestamp,
            });
        }
        if need_preview {
            consider_preview(&mut best_preview, &file.filename, &msg);
        }
    }

    for (file_ts, subdir, file) in standard {
        let human_settled = best_human_ts.is_some_and(|ts| file_ts < ts);
        let preview_settled = !need_preview
            || best_preview
                .as_ref()
                .is_some_and(|(best_ts, _, _)| file_ts < *best_ts);
        if human_settled && preview_settled {
            break;
        }
        let Some(msg) = parse_box_file_stable(dir, &subdir, &file) else {
            continue;
        };
        if is_human_reply_sender(&msg.from) {
            best_human_ts = Some(match best_human_ts {
                Some(prev) => prev.max(msg.timestamp),
                None => msg.timestamp,
            });
        }
        if need_preview {
            consider_preview(&mut best_preview, &file.filename, &msg);
        }
    }

    (best_human_ts, best_preview)
}

fn call_summary_activity_timestamp(msg: &Message) -> chrono::NaiveDateTime {
    let parse_ts = |raw: &str| {
        chrono::NaiveDateTime::parse_from_str(raw.trim(), "%Y-%m-%dT%H:%M:%S")
            .or_else(|_| chrono::NaiveDateTime::parse_from_str(raw.trim(), "%Y-%m-%d %H:%M:%S"))
            .ok()
    };
    if let Some(ended) = msg.metadata.get("ended_at").and_then(|s| parse_ts(s)) {
        return ended;
    }
    if let Some(started) = msg.metadata.get("started_at").and_then(|s| parse_ts(s)) {
        let dur = msg
            .metadata
            .get("duration_secs")
            .and_then(|s| s.trim().parse::<i64>().ok())
            .unwrap_or(0)
            .max(0);
        return started + chrono::Duration::seconds(dur);
    }
    msg.timestamp
}

/// Scan `outbox/` and `outbox/archive/` newest-first in a single pass to check
/// for open questions newer than (or at the same second as) `last_human_reply`,
/// optionally track the latest completed room `call_summary` activity time,
/// and refine `best_preview`.
fn scan_outbox_overview(
    dir: &Path,
    last_human_reply: Option<chrono::NaiveDateTime>,
    mut best_preview: Option<PreviewCandidate>,
    need_preview: bool,
    need_call_summary: bool,
) -> (
    bool,
    Option<chrono::NaiveDateTime>,
    Option<PreviewCandidate>,
) {
    let (nonstandard, standard) = collect_box_files(dir, &["outbox", "outbox/archive"]);
    let mut has_question = false;
    let mut best_call_summary: Option<chrono::NaiveDateTime> = None;

    for (subdir, file) in nonstandard {
        let Some(msg) = parse_box_file_stable(dir, &subdir, &file) else {
            continue;
        };
        if !has_question
            && msg.is_question
            && last_human_reply.is_none_or(|reply_ts| msg.timestamp >= reply_ts)
        {
            has_question = true;
        }
        if need_call_summary && msg.metadata.get("kind").map(String::as_str) == Some("call_summary")
        {
            let activity_ts = call_summary_activity_timestamp(&msg);
            best_call_summary = Some(match best_call_summary {
                Some(prev) => prev.max(activity_ts),
                None => activity_ts,
            });
        }
        if need_preview {
            consider_preview(&mut best_preview, &file.filename, &msg);
        }
    }

    for (file_ts, subdir, file) in standard {
        let question_settled =
            has_question || last_human_reply.is_some_and(|reply_ts| file_ts < reply_ts);
        // Any outbox file written before `max(last_human_reply, best_call_summary)`
        // cannot beat the clearing watermark (a summary's activity time is <= its
        // publication timestamp `file_ts`), so the scan can stop early even on
        // chambers that have never recorded a voice call.
        let summary_floor = match (last_human_reply, best_call_summary) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        let summary_settled = !need_call_summary || summary_floor.is_some_and(|ts| file_ts < ts);
        let preview_settled = !need_preview
            || best_preview
                .as_ref()
                .is_some_and(|(best_ts, _, _)| file_ts < *best_ts);
        if question_settled && summary_settled && preview_settled {
            break;
        }
        let Some(msg) = parse_box_file_stable(dir, &subdir, &file) else {
            continue;
        };
        if !has_question
            && msg.is_question
            && last_human_reply.is_none_or(|reply_ts| msg.timestamp >= reply_ts)
        {
            has_question = true;
        }
        if need_call_summary && msg.metadata.get("kind").map(String::as_str) == Some("call_summary")
        {
            let activity_ts = call_summary_activity_timestamp(&msg);
            best_call_summary = Some(match best_call_summary {
                Some(prev) => prev.max(activity_ts),
                None => activity_ts,
            });
        }
        if need_preview {
            consider_preview(&mut best_preview, &file.filename, &msg);
        }
    }

    (has_question, best_call_summary, best_preview)
}

fn scan_mailbox_overview(dir: &Path) -> MailboxOverview {
    let (last_human_reply, inbox_preview) = scan_inbox_overview(dir, true);
    let (has_open_question, last_call_summary, best_preview) =
        scan_outbox_overview(dir, last_human_reply, inbox_preview, true, true);
    MailboxOverview {
        last_human_reply,
        last_call_summary,
        has_open_question,
        last_message_preview: best_preview.and_then(|(_, _, preview)| preview),
    }
}

fn is_human_reply_sender(from: &str) -> bool {
    !matches!(from, "operator" | "cryochamber" | "agent")
}

fn next_wake(dir: &Path) -> Option<String> {
    crate::todo::TodoFile::new(dir.join("todo.json"))
        .next_wake_time()
        .ok()
        .flatten()
}

fn wake_imminent(next_wake: Option<&str>) -> bool {
    next_wake
        .and_then(|w| crate::todo::parse_wake_time(w).ok())
        .map(|wake| {
            let diff = wake - chrono::Local::now().naive_local();
            let diff_ms = diff.num_milliseconds();
            (0..=3_600_000).contains(&diff_ms)
        })
        .unwrap_or(false)
}

fn runtime_flags(state: Option<&crate::state::CryoState>) -> (bool, bool) {
    let running = state.map(crate::state::is_locked).unwrap_or(false);
    let agent_running = state
        .map(|st| st.session_active && running)
        .unwrap_or(false);
    (running, agent_running)
}

fn message_sessions(dir: &Path) -> Vec<crate::log::SessionSummary> {
    let epoch = chrono::NaiveDate::from_ymd_opt(1970, 1, 1)
        .unwrap()
        .and_hms_opt(0, 0, 0)
        .unwrap();
    crate::log::parse_sessions_since(&dir.join("cryo.log"), epoch).unwrap_or_default()
}

fn session_for_message(
    sessions: &[crate::log::SessionSummary],
    msg_ts: chrono::NaiveDateTime,
) -> Option<u32> {
    let end = sessions.partition_point(|session| session.timestamp <= msg_ts);
    end.checked_sub(1)
        .map(|index| sessions[index].session_number)
}

fn collect_messages(
    store: &MessageStore,
    dir: &Path,
    sessions: &[crate::log::SessionSummary],
    source: &str,
    direction: &str,
    out: &mut Vec<ChamberMessage>,
) {
    let messages = match source {
        "inbox/archive" => store.read_inbox_archive_named(),
        "inbox" => store.read_inbox_readonly_named(),
        "outbox" => store.read_outbox_named(),
        "outbox/archive" => store.read_outbox_archive_named(),
        "outbox/failed" => store.read_outbox_failed_named(),
        _ => return,
    };
    if let Ok(messages) = messages {
        for (filename, msg) in messages {
            out.push(message_model(
                dir, &filename, &msg, direction, source, sessions,
            ));
        }
    }
}

fn message_model(
    dir: &Path,
    filename: &str,
    msg: &Message,
    direction: &str,
    source: &str,
    sessions: &[crate::log::SessionSummary],
) -> ChamberMessage {
    ChamberMessage {
        id: message_id(source, filename),
        direction: direction.to_string(),
        from: msg.from.clone(),
        subject: msg.subject.clone(),
        body: msg.body.clone(),
        timestamp: msg.timestamp.format("%Y-%m-%dT%H:%M:%S").to_string(),
        session: session_for_message(sessions, msg.timestamp),
        is_question: msg.is_question,
        thread_id: msg.metadata.get("thread_id").cloned(),
        shared_from: msg.metadata.get("shared_from").cloned(),
        kind: msg.metadata.get("kind").cloned(),
        call_meta: call_summary_meta(msg),
        call_request: call_request_meta(msg, Some(dir)),
    }
}

fn preview_body(body: &str) -> Option<String> {
    let line = body.lines().find(|line| !line.trim().is_empty())?.trim();
    if line.chars().count() <= 120 {
        return Some(line.to_string());
    }
    Some(line.chars().take(117).collect::<String>() + "...")
}

#[cfg(test)]
#[path = "unit_tests/chamber_status.rs"]
mod tests;
