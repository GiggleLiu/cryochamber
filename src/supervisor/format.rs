//! Pure formatting and notice helpers for Cryochamber v2 sessions.
//!
//! Keeps `receive`, `dialog`, `todo list`, delayed-wake notices, crash
//! fallbacks, and unanswered-call notices consistent with Cryochamber's
//! protocol contracts without touching v1 filesystem stores.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use chrono::NaiveDateTime;

use crate::call_request::UnansweredReason;
use crate::db::call_requests::CallRequestRecord;
use crate::db::chambers::ChamberRecord;
use crate::db::messages::{MessageDirection, MessageRecord};
use crate::db::todos::{TodoRecord, TodoStatus};
use crate::socket::DialogFilter;

/// Canonical chamber-relative directory for uploaded attachments in Cryochamber v2
/// (matching Stage 1's v1→v2 migrator in `src/db/migrate_v1/fs_ops.rs`).
pub const V2_ATTACHMENTS_DIR: &str = "attachments";

/// Return `<chamber_dir>/attachments`.
pub fn v2_attachments_path(chamber_dir: &Path) -> PathBuf {
    chamber_dir.join(V2_ATTACHMENTS_DIR)
}

pub const NEW_DIALOG_MARKER: &str = "────────── new since last session ──────────";
pub const EMPTY_DIALOG_PLACEHOLDER: &str = "(no dialog history yet)";

pub const HIBERNATE_LINGER_INBOX_RESPONSE: &str =
    "hibernate rejected: new message(s) arrived in the inbox. Run `cryo-agent receive` to \
     read them, reply with `cryo-agent send`, then run `cryo-agent hibernate` again.";

pub const HIBERNATE_LINGER_TODO_DUE_RESPONSE: &str =
    "Hibernating. (A TODO is due; the supervisor will run it in a fresh session.)";

pub const PREVIOUS_SESSION_CRASH_NOTICE: &str =
    "PREVIOUS SESSION CRASHED: The agent exited without calling `cryo-agent hibernate`. \
     Any inbox messages the previous session claimed were already archived when read. Run \
     `cryo-agent dialog` if you need to inspect prior context, then send a human-visible \
     response via `cryo-agent send` if the operator is still waiting. Any TODO that \
     triggered the crashed wake has been re-queued with an `(attempt k)` suffix and an \
     exponential delay.";

/// Rewrite hub file download links into chamber-local `attachments/` paths
/// so worker agents can inspect uploaded files directly from disk.
pub fn rewrite_agent_attachment_links(chamber: &ChamberRecord, body: &str) -> String {
    let mut out = body.to_string();
    let replacement = format!("{V2_ATTACHMENTS_DIR}/");
    for ref_id in std::iter::once(chamber.id.as_str())
        .chain(std::iter::once(chamber.slug.as_str()))
        .chain(chamber.legacy_id.as_deref())
    {
        if !ref_id.is_empty() {
            let prefix = format!("/api/chambers/{ref_id}/files/");
            if out.contains(&prefix) {
                out = out.replace(&prefix, &replacement);
            }
        }
    }
    out
}

/// Format a newly claimed inbox batch for `cryo-agent receive`, prepending
/// thread context when the claimed batch belongs to a reply thread.
pub fn format_claimed_receive(
    chamber: &ChamberRecord,
    claimed: &[MessageRecord],
    thread_id: Option<&str>,
    thread_history: &[MessageRecord],
) -> String {
    if claimed.is_empty() {
        return "No messages in inbox.".to_string();
    }

    let mut out = String::new();
    if let Some(tid) = thread_id {
        let claimed_ids: HashSet<&str> = claimed.iter().map(|m| m.id.as_str()).collect();
        let prior: Vec<&MessageRecord> = thread_history
            .iter()
            .filter(|m| !claimed_ids.contains(m.id.as_str()))
            .collect();
        if let Some((parent, replies)) = prior.split_first() {
            out.push_str(&format!(
                "Thread: {tid}\nParent from {}:\n{}\n",
                parent.from_name,
                rewrite_agent_attachment_links(chamber, &parent.body)
            ));
            for msg in replies {
                out.push_str(&format!(
                    "\n{}: {}\n",
                    msg.from_name,
                    rewrite_agent_attachment_links(chamber, &msg.body)
                ));
            }
            out.push('\n');
        }
    }

    for msg in claimed {
        let label = msg.legacy_filename.as_deref().unwrap_or(&msg.id);
        out.push_str(&format!("--- {label} ---\n"));
        if !msg.from_name.is_empty() {
            out.push_str(&format!("From: {}\n", msg.from_name));
        }
        if !msg.subject.is_empty() {
            out.push_str(&format!("Subject: {}\n", msg.subject));
        }
        out.push('\n');
        out.push_str(&rewrite_agent_attachment_links(chamber, &msg.body));
        out.push_str("\n\n");
    }

    out
}

/// Format conversation history for `cryo-agent dialog`.
///
/// `scoped_new_ids` should contain only the newly claimed message IDs belonging
/// to the currently displayed conversation scope. Whenever any newly claimed
/// messages were omitted by `--last` or `--since`, an explicit omission count
/// is always emitted (even when some newer messages fit inside the window).
pub fn format_dialog_transcript(
    chamber: &ChamberRecord,
    messages: &[MessageRecord],
    scoped_new_ids: &HashSet<String>,
    filter: &DialogFilter,
) -> String {
    if messages.is_empty() && scoped_new_ids.is_empty() {
        return format!("{EMPTY_DIALOG_PLACEHOLDER}\n");
    }

    let kept_new = messages
        .iter()
        .filter(|m| scoped_new_ids.contains(&m.id))
        .count();
    let total_new = scoped_new_ids.len();
    let omitted_new = total_new.saturating_sub(kept_new);

    let flag = match filter {
        DialogFilter::LastN { .. } => "--last",
        DialogFilter::All => "--all",
        DialogFilter::Since { .. } => "--since",
    };

    let mut out = String::new();
    let mut marker_emitted = false;
    for msg in messages {
        if scoped_new_ids.contains(&msg.id) && !marker_emitted {
            out.push_str(NEW_DIALOG_MARKER);
            out.push('\n');
            if omitted_new > 0 {
                out.push_str(&format!(
                    "({omitted_new} earlier new message{} omitted by {flag})\n",
                    if omitted_new == 1 { "" } else { "s" }
                ));
            }
            out.push('\n');
            marker_emitted = true;
        }
        let ts = msg
            .created_at
            .get(..16)
            .map(|s| s.replace('T', " "))
            .unwrap_or_else(|| msg.created_at.clone());
        let body = rewrite_agent_attachment_links(chamber, &msg.body);
        let rendered_body = match msg.thread_id.as_deref() {
            Some(tid) => format!("[Thread: {tid}]\n{}", body.trim_end()),
            None => body.trim_end().to_string(),
        };
        out.push_str(&format!(
            "[{}] from: {}\n{}\n\n",
            ts, msg.from_name, rendered_body
        ));
    }

    if !marker_emitted && total_new > 0 {
        out.push_str(NEW_DIALOG_MARKER);
        out.push('\n');
        if omitted_new > 0 {
            out.push_str(&format!(
                "({omitted_new} new message{} omitted by {flag})\n",
                if omitted_new == 1 { "" } else { "s" }
            ));
        }
    }

    if out.is_empty() {
        return format!("{EMPTY_DIALOG_PLACEHOLDER}\n");
    }
    out
}

/// Format all non-removed TODOs for `cryo-agent todo list`.
pub fn format_todos_full(todos: &[TodoRecord]) -> String {
    if todos.is_empty() {
        return "(no todos)".to_string();
    }
    todos
        .iter()
        .map(|item| {
            let mark = match item.status {
                TodoStatus::Pending => " ",
                TodoStatus::Claimed => "~",
                TodoStatus::Done => "x",
                TodoStatus::Removed => "-",
            };
            let due = match item.due_at.as_deref() {
                Some(ts) => ts.strip_suffix(":00").unwrap_or(ts),
                None => "unscheduled",
            };
            format!("{}. [{}] {} (at: {})", item.seq_id, mark, item.text, due)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Delayed-wake warning when a scheduled wake runs >5 minutes after its due time.
pub fn delayed_wake_notice(
    is_scheduled_wake: bool,
    scheduled_due: Option<NaiveDateTime>,
    now: NaiveDateTime,
) -> Option<String> {
    if !is_scheduled_wake {
        return None;
    }
    let scheduled = scheduled_due?;
    let delay = now - scheduled;
    if delay <= chrono::Duration::minutes(5) {
        return None;
    }
    let delay_str = if delay.num_hours() > 0 {
        format!("{}h {}m", delay.num_hours(), delay.num_minutes() % 60)
    } else {
        format!("{}m", delay.num_minutes())
    };
    Some(format!(
        "DELAYED WAKE: This session was scheduled for {} but is running {} late \
         (the host machine was likely suspended or powered off). \
         Check whether time-sensitive tasks need adjustment.",
        scheduled.format("%Y-%m-%dT%H:%M"),
        delay_str,
    ))
}

pub fn session_prompt_notice(
    delayed_wake: Option<&str>,
    previous_session_crashed: bool,
) -> Option<String> {
    match (delayed_wake, previous_session_crashed) {
        (Some(delayed), true) => Some(format!("{delayed}\n\n{PREVIOUS_SESSION_CRASH_NOTICE}")),
        (Some(delayed), false) => Some(delayed.to_string()),
        (None, true) => Some(PREVIOUS_SESSION_CRASH_NOTICE.to_string()),
        (None, false) => None,
    }
}

pub fn crash_diagnostic_reference(session_num: u32) -> String {
    if session_num > 0 {
        format!("\n\nDiagnostics for session #{session_num} are in the owner log (`agent.log`).")
    } else {
        "\n\nDiagnostics are in the owner log (`agent.log`).".to_string()
    }
}

pub fn silent_hibernate_fallback_text() -> &'static str {
    "(cryochamber: agent hibernated without sending a message)"
}

pub fn crash_fallback_text(session_num: u32, reason: &str) -> String {
    format!(
        "(cryochamber: {reason}){}",
        crash_diagnostic_reference(session_num)
    )
}

pub fn unanswered_call_notice_body(call: &CallRequestRecord) -> String {
    let reason = match call.unanswered_reason {
        Some(UnansweredReason::Declined) => "declined by the operator",
        Some(UnansweredReason::HungUpEarly) => "ended before the operator spoke",
        Some(UnansweredReason::Missed) | None => "unanswered (ring timeout expired)",
    };
    format!(
        "Your outbound call request \"{}\" (id: {}) was {reason}.\n\n\
         Original brief:\n{}\n\n\
         Follow up with a concise text message via `cryo-agent send` summarizing the context, \
         options, and decision needed so the operator can respond asynchronously.",
        call.subject, call.id, call.brief
    )
}

/// Export a chamber's conversation history as Markdown.
pub fn export_messages_markdown(chamber: &ChamberRecord, messages: &[MessageRecord]) -> String {
    let mut out = format!("# Chamber: {} ({})\n\n", chamber.name, chamber.slug);
    if messages.is_empty() {
        out.push_str("_No messages recorded._\n");
        return out;
    }
    for msg in messages {
        let dir_label = match msg.direction {
            MessageDirection::In => "IN",
            MessageDirection::Out => "OUT",
        };
        out.push_str(&format!(
            "## [{}] [{}] {}",
            msg.created_at, dir_label, msg.from_name
        ));
        if !msg.subject.is_empty() {
            out.push_str(&format!(" — {}", msg.subject));
        }
        out.push('\n');
        if let Some(tid) = msg.thread_id.as_deref() {
            out.push_str(&format!("_Thread: `{tid}`_\n"));
        }
        out.push('\n');
        out.push_str(msg.body.trim_end());
        out.push_str("\n\n---\n\n");
    }
    out
}
