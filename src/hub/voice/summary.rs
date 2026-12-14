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

use anyhow::Result;
use chrono::{Local, NaiveDateTime};
use serde_json::{json, Value};
use tokio::sync::broadcast;

use crate::chamber_status::{call_summary_meta, message_id_for_path};
use crate::channel::store::MessageStore;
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
    pub delegated_tasks: Vec<String>,
    /// New TODOs explicitly scheduled during this voice discussion.
    pub created_todos: Vec<CreatedTodo>,
    /// Optional agent-initiated outbound call request ID / subject when this
    /// session answered a `cryo-agent call` ring.
    pub call_request_id: Option<String>,
    pub call_request_subject: Option<String>,
}

impl CallRecord {
    pub fn has_meaningful_content(&self) -> bool {
        !self.turns.is_empty() || !self.delegated_tasks.is_empty() || !self.created_todos.is_empty()
    }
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
            // Neutralize any non-HTTP(S) markdown links in the summary so
            // caller-supplied notes or transcripts can never trigger local
            // file attachment uploads on Zulip-synced chambers.
            let summary_body = neutralize_local_markdown_links(&raw_summary);

            let _reset_lock =
                crate::lifecycle::chamber_reset_lock(&rec_for_blocking.chamber_dir)?;
            let current_gen = crate::lifecycle::chamber_generation(&rec_for_blocking.chamber_dir);
            if current_gen != rec_for_blocking.chamber_generation {
                eprintln!(
                    "[voice] chamber {} was reset during call {}; skipping stale summary publication",
                    rec_for_blocking.chamber_name, rec_for_blocking.call_id
                );
                return Ok(None);
            }

            let transcript_rel = write_transcript(&rec_for_blocking)?;

            let mut metadata = BTreeMap::new();
            metadata.insert("kind".into(), "call_summary".into());
            metadata.insert("caller".into(), rec_for_blocking.caller.clone());
            metadata.insert(
                "duration_secs".into(),
                rec_for_blocking.duration_secs.to_string(),
            );
            metadata.insert("call_id".into(), rec_for_blocking.call_id.clone());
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

            let store = MessageStore::new(rec_for_blocking.chamber_dir.clone());
            let written = store.send_out(&msg)?;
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

fn write_transcript(record: &CallRecord) -> Result<String> {
    let calls_dir = record.chamber_dir.join("calls");
    std::fs::create_dir_all(&calls_dir)?;
    let ts = record.started_at.format("%Y-%m-%dT%H-%M-%S");
    let safe_caller = sanitize_slug(&record.caller);
    let short_id: String = record
        .call_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .collect();
    let filename = format!("{ts}_{safe_caller}_{short_id}.md");
    let full_path = calls_dir.join(&filename);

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

    if !record.delegated_tasks.is_empty() {
        doc.push_str("## Tasks Delegated to Chamber Agent\n");
        for t in &record.delegated_tasks {
            doc.push_str(&format!("- {t}\n"));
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

    crate::persistence::write_durable(&full_path, doc)?;
    Ok(format!("calls/{filename}"))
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
            "\nNew TODOs scheduled during this discussion: {}",
            items.join("; ")
        ));
    }
    if !record.delegated_tasks.is_empty() {
        extras.push_str(&format!(
            "\nDelegated to chamber agent: {}",
            record.delegated_tasks.join("; ")
        ));
    }

    let prompt = format!(
        "Summarize this technical voice call about project \"{}\" with caller \"{}\".\n\
         Match the primary language used in the conversation.\n\
         Keep it concise and scannable in Markdown with at most 4 short sections:\n\
         - **Topics & Takeaways** (2-5 crisp bullets with concrete technical details)\n\
         - **New TODOs** (explicit checklist `- [ ] ...` of every new TODO scheduled or action item agreed during this discussion; omit only if none)\n\
         - **References** (only if files or URLs were cited)\n\
         - **Delegated to Chamber Agent** (only if tasks were delegated to the background agent)\n\n\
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
        out.push_str("\n\n");
    }

    if !record.delegated_tasks.is_empty() {
        out.push_str("**Delegated to chamber agent:**\n");
        for task in &record.delegated_tasks {
            out.push_str(&format!("- {task}\n"));
        }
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
/// attachment links by Zulip sync or other downstream renderers.
pub fn neutralize_local_markdown_links(body: &str) -> String {
    let mut out = body.to_string();
    for _ in 0..8 {
        let links = crate::channel::zulip::markdown_links(&out);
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
