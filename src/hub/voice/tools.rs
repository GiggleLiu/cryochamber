//! Tool declarations and execution for voice sessions:
//! - Read-only project tools (`list_project_files`, `search_project`,
//!   `read_project_file`, `read_chamber_context`)
//! - Web search (`web_search`) — pluggable Tavily / Brave / zero-key DuckDuckGo
//! - Visual Companion cards (`show_card`)
//! - Chamber agent delegation (`delegate_to_agent`, Collaborator/Owner only)

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::channel::store::MessageStore;
use crate::hub::state::{AppState, SseEvent};
use crate::hub::tokens::Role;
use crate::hub::voice::config::SearchConfig;
use crate::hub::voice::context::{truncate_chars, ProjectContext};
use crate::hub::voice::summary::CreatedTodo;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VisualCard {
    pub id: String,
    /// `"code"` | `"markdown"` | `"links"` | `"delegated"`
    pub kind: String,
    pub title: String,
    pub body: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

#[derive(Debug, Default)]
pub struct ToolOutcome {
    pub output: String,
    pub cards: Vec<VisualCard>,
    pub cited_files: Vec<String>,
    pub cited_urls: Vec<(String, String)>,
    pub delegated: Option<String>,
}

/// Build the function-calling tool list exposed to the voice model.
///
/// - `read_chamber_context` only exposes `plan`, `notes`, and `todos` when
///   `is_owner` is true; guest sessions can only query `recent_messages`.
/// - `delegate_to_agent` is omitted entirely for `Visitor` sessions so the
///   model never offers actions a visitor link cannot perform.
pub fn tool_definitions(is_owner: bool, can_act: bool) -> Vec<ToolDef> {
    let chamber_ctx_tool = if is_owner {
        ToolDef {
            name: "read_chamber_context".into(),
            description:
                "Read the room's plan, agent NOTES.md, TODO list, or recent room messages.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "kind": {
                        "type": "string",
                        "enum": ["plan", "notes", "todos", "recent_messages"],
                        "description": "Which chamber context document to read"
                    }
                },
                "required": ["kind"]
            }),
        }
    } else {
        ToolDef {
            name: "read_chamber_context".into(),
            description: "Read recent messages and shared call summaries from this room.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "kind": {
                        "type": "string",
                        "enum": ["recent_messages"],
                        "description": "Which room history view to read"
                    }
                },
                "required": ["kind"]
            }),
        }
    };

    let mut tools = vec![
        ToolDef {
            name: "list_project_files".into(),
            description: "List files and subdirectories in the attached project codebase(s)."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "dir": { "type": "string", "description": "Optional relative subdirectory path" },
                    "max_depth": { "type": "integer", "description": "Traversal depth (1-5, default 2)" }
                }
            }),
        },
        ToolDef {
            name: "search_project".into(),
            description: "Search for a symbol, keyword, or error string across the attached project files.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Case-insensitive search text" },
                    "path_filter": { "type": "string", "description": "Optional substring filter on file paths (e.g. 'src/hub')" }
                },
                "required": ["query"]
            }),
        },
        ToolDef {
            name: "read_project_file".into(),
            description: "Read a specific file (or line range) from the attached project codebase to answer technical questions accurately.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Relative file path inside the project, e.g. 'src/daemon.rs' or 'Cargo.toml'" },
                    "start_line": { "type": "integer", "description": "Optional 1-based start line" },
                    "end_line": { "type": "integer", "description": "Optional 1-based end line (max 200 lines per read)" }
                },
                "required": ["path"]
            }),
        },
        chamber_ctx_tool,
        ToolDef {
            name: "web_search".into(),
            description: "Search the live web for external technical docs, papers, library versions, benchmarks, or news outside this repository. Prefer local project tools for questions about this project; if searching externally about this project, include its repository/domain rather than a bare short project name.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search query" }
                },
                "required": ["query"]
            }),
        },
        ToolDef {
            name: "show_card".into(),
            description: "Display a visual markdown, code snippet, or diagram card on the caller's phone screen while speaking.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "kind": { "type": "string", "enum": ["code", "markdown", "links"] },
                    "title": { "type": "string", "description": "Short card heading" },
                    "body": { "type": "string", "description": "Markdown or fenced code content" },
                    "source": { "type": "string", "description": "Optional file path or URL" }
                },
                "required": ["title", "body"]
            }),
        },
    ];

    if is_owner && can_act {
        tools.push(ToolDef {
            name: "add_todo".into(),
            description: "Record a scheduled TODO directly in this chamber's TODO list without immediately waking the full coding agent. Use this front-desk tool for reminders, scheduled follow-ups, or timed phone callbacks (include `cryo-agent call` in `text` when the owner wants a phone callback at that time).".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "text": {
                        "type": "string",
                        "description": "Concrete actionable TODO description"
                    },
                    "at": {
                        "type": "string",
                        "description": "Scheduled wake time: relative offset like '+1 minutes', '+30 minutes', '+2 hours', '+1 days', or local ISO8601 like '2026-12-14T15:00'"
                    }
                },
                "required": ["text", "at"]
            }),
        });
    }

    if can_act {
        let delegate_desc = if is_owner {
            "Escalate an immediate coding, debugging, test-running, or investigation task to the background Cryochamber engineer. The chamber agent wakes asynchronously, works on the task, posts its result into this room, and can proactively ring the owner via `cryo-agent call` when needed."
        } else {
            "Hand off a concrete coding, debugging, test-running, or scheduling task to the background Cryochamber agent. The task runs asynchronously and posts its result into this room."
        };
        tools.push(ToolDef {
            name: "delegate_to_agent".into(),
            description: delegate_desc.into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "summary": { "type": "string", "description": "Short 1-line title for the delegated task" },
                    "instruction": { "type": "string", "description": "Detailed actionable instruction for the chamber agent" }
                },
                "required": ["summary", "instruction"]
            }),
        });
    }

    tools
}

/// Human-friendly status string shown on the mobile call screen while a tool runs.
pub fn tool_status_label(name: &str, args_json: &str) -> String {
    let args: Value = serde_json::from_str(args_json).unwrap_or(Value::Null);
    match name {
        "read_project_file" => match args.get("path").and_then(Value::as_str) {
            Some(p) => format!("Reading {p}…"),
            None => "Reading project file…".into(),
        },
        "search_project" => match args.get("query").and_then(Value::as_str) {
            Some(q) => format!("Searching \"{}\"…", truncate_chars(q, 32)),
            None => "Searching project…".into(),
        },
        "list_project_files" => "Browsing project files…".into(),
        "read_chamber_context" => "Checking room context…".into(),
        "web_search" => match args.get("query").and_then(Value::as_str) {
            Some(q) => format!("Searching web: \"{}\"…", truncate_chars(q, 32)),
            None => "Searching web…".into(),
        },
        "show_card" => "Preparing visual card…".into(),
        "add_todo" => "Adding TODO…".into(),
        "delegate_to_agent" => "Handing task to chamber agent…".into(),
        other => format!("Running {other}…"),
    }
}

pub struct ToolExecCtx {
    pub chamber_id: String,
    /// Chamber reset generation observed when the call started. Verified under
    /// `chamber_reset_lock` before delegating into the chamber inbox.
    pub chamber_generation: String,
    pub caller_name: String,
    pub call_id: String,
    pub is_owner: bool,
    pub can_act: bool,
    /// Authenticated role for rate limiting (`None` in loopback open mode).
    pub auth_role: Option<Role>,
    /// Live auth store + bearer token for re-authorizing mutating tools right
    /// before writing so a revoked credential cannot delegate work.
    pub auth_ctx: Option<Arc<crate::hub::auth::AuthCtx>>,
    pub bearer: Option<String>,
    /// Records delegated task summaries immediately upon inbox write so a
    /// hang-up during a parallel tool batch never loses delegated work.
    pub delegated_log: Arc<Mutex<Vec<String>>>,
    /// Records newly scheduled TODOs immediately upon persistence so the
    /// post-call summary and transcript always list them explicitly.
    pub created_todos_log: Arc<Mutex<Vec<CreatedTodo>>>,
    pub project: Arc<ProjectContext>,
    pub search: SearchConfig,
    pub app: Arc<AppState>,
}

pub async fn execute_tool(ctx: &ToolExecCtx, name: &str, args_json: &str) -> ToolOutcome {
    let trimmed_args = args_json.trim();
    let args: Value = if trimmed_args.is_empty() {
        json!({})
    } else {
        match serde_json::from_str::<Value>(trimmed_args) {
            Ok(val) if val.is_object() => val,
            Ok(_) | Err(_) => {
                return ToolOutcome {
                    output: "Error: malformed or incomplete JSON arguments for tool call."
                        .to_string(),
                    ..Default::default()
                };
            }
        }
    };
    match name {
        "list_project_files" => {
            let dir = args.get("dir").and_then(Value::as_str).map(str::to_string);
            let max_depth = args
                .get("max_depth")
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .unwrap_or(2);
            let project = ctx.project.clone();
            let res =
                tokio::task::spawn_blocking(move || project.list_files(dir.as_deref(), max_depth))
                    .await
                    .unwrap_or_else(|e| Err(anyhow::anyhow!("task failed: {e}")));
            match res {
                Ok(out) => ToolOutcome {
                    output: out,
                    ..Default::default()
                },
                Err(e) => ToolOutcome {
                    output: format!("Error: {e}"),
                    ..Default::default()
                },
            }
        }
        "search_project" => {
            let query = args
                .get("query")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let filter = args
                .get("path_filter")
                .and_then(Value::as_str)
                .map(str::to_string);
            let project = ctx.project.clone();
            let res = tokio::task::spawn_blocking(move || {
                project.search_files(&query, filter.as_deref())
            })
            .await
            .unwrap_or_else(|e| Err(anyhow::anyhow!("task failed: {e}")));
            match res {
                Ok(hits) if hits.is_empty() => ToolOutcome {
                    output: "No matching lines found.".into(),
                    ..Default::default()
                },
                Ok(hits) => {
                    let mut cited = Vec::new();
                    let lines: Vec<String> = hits
                        .iter()
                        .map(|h| {
                            if !cited.contains(&h.display_path) {
                                cited.push(h.display_path.clone());
                            }
                            format!("{}:{}: {}", h.display_path, h.line_number, h.line_text)
                        })
                        .collect();
                    ToolOutcome {
                        output: lines.join("\n"),
                        cited_files: cited,
                        ..Default::default()
                    }
                }
                Err(e) => ToolOutcome {
                    output: format!("Error: {e}"),
                    ..Default::default()
                },
            }
        }
        "read_project_file" => {
            let path = args
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let start = args
                .get("start_line")
                .and_then(Value::as_u64)
                .map(|n| n as usize);
            let end = args
                .get("end_line")
                .and_then(Value::as_u64)
                .map(|n| n as usize);
            let project = ctx.project.clone();
            let res = tokio::task::spawn_blocking(move || project.read_file(&path, start, end))
                .await
                .unwrap_or_else(|e| Err(anyhow::anyhow!("task failed: {e}")));
            match res {
                Ok(slice) => {
                    let header = format!(
                        "{} (lines {}-{} of {}{})",
                        slice.display_path,
                        slice.start_line,
                        slice.end_line,
                        slice.total_lines,
                        if slice.truncated { ", truncated" } else { "" }
                    );
                    let lang = fence_lang(&slice.display_path);
                    let card_excerpt = truncate_chars(&slice.content, 1_800);
                    let card = VisualCard {
                        id: uuid::Uuid::new_v4().to_string(),
                        kind: "code".into(),
                        title: slice.display_path.clone(),
                        body: format!("```{lang}\n{card_excerpt}\n```"),
                        source: Some(format!(
                            "{}:L{}-L{}",
                            slice.display_path, slice.start_line, slice.end_line
                        )),
                    };
                    ToolOutcome {
                        output: format!("{header}\n{}", slice.content),
                        cards: vec![card],
                        cited_files: vec![slice.display_path],
                        ..Default::default()
                    }
                }
                Err(e) => ToolOutcome {
                    output: format!("Error: {e}"),
                    ..Default::default()
                },
            }
        }
        "read_chamber_context" => {
            let default_kind = if ctx.is_owner {
                "plan"
            } else {
                "recent_messages"
            };
            let kind = args
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or(default_kind)
                .to_string();
            let project = ctx.project.clone();
            let is_owner = ctx.is_owner;
            let res =
                tokio::task::spawn_blocking(move || project.read_chamber_doc(&kind, is_owner))
                    .await
                    .unwrap_or_else(|e| Err(anyhow::anyhow!("task failed: {e}")));
            match res {
                Ok(text) => ToolOutcome {
                    output: text,
                    ..Default::default()
                },
                Err(e) => ToolOutcome {
                    output: format!("Error: {e}"),
                    ..Default::default()
                },
            }
        }
        "web_search" => {
            let query = args
                .get("query")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if query.is_empty() {
                return ToolOutcome {
                    output: "Error: query is empty".into(),
                    ..Default::default()
                };
            }
            let search_cfg = ctx.search.clone();
            let q_clone = query.clone();
            let res = tokio::task::spawn_blocking(move || run_web_search(&search_cfg, &q_clone))
                .await
                .unwrap_or_else(|e| Err(anyhow::anyhow!("search task failed: {e}")));
            match res {
                Ok(hits) if hits.is_empty() => ToolOutcome {
                    output: format!("No web results found for \"{query}\"."),
                    ..Default::default()
                },
                Ok(hits) => {
                    let mut text_out = String::new();
                    let mut md_card = String::new();
                    let mut cited = Vec::new();
                    for (i, h) in hits.iter().enumerate() {
                        text_out.push_str(&format!(
                            "{}. {}\n   URL: {}\n   {}\n",
                            i + 1,
                            h.title,
                            h.url,
                            h.snippet
                        ));
                        md_card.push_str(&format!(
                            "- [{}]({})\n  {}\n",
                            escape_md_label(&h.title),
                            h.url,
                            truncate_chars(&h.snippet, 160)
                        ));
                        cited.push((h.title.clone(), h.url.clone()));
                    }
                    let card = VisualCard {
                        id: uuid::Uuid::new_v4().to_string(),
                        kind: "links".into(),
                        title: format!("Web: {}", truncate_chars(&query, 48)),
                        body: md_card,
                        source: None,
                    };
                    ToolOutcome {
                        output: text_out,
                        cards: vec![card],
                        cited_urls: cited,
                        ..Default::default()
                    }
                }
                Err(e) => ToolOutcome {
                    output: format!("Web search failed: {e}"),
                    ..Default::default()
                },
            }
        }
        "show_card" => {
            let kind = args
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or("markdown")
                .to_string();
            let title = args
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("Note")
                .to_string();
            let body = args
                .get("body")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let source = args
                .get("source")
                .and_then(Value::as_str)
                .map(str::to_string);
            let card = VisualCard {
                id: uuid::Uuid::new_v4().to_string(),
                kind,
                title: title.clone(),
                body: truncate_chars(&body, 4_000),
                source,
            };
            ToolOutcome {
                output: format!("Displayed card \"{title}\" on the caller's screen."),
                cards: vec![card],
                ..Default::default()
            }
        }
        "add_todo" => {
            if !(ctx.is_owner && ctx.can_act) {
                return ToolOutcome {
                    output: "Permission denied: only the room owner can add chamber TODOs.".into(),
                    ..Default::default()
                };
            }
            if let (Some(ref auth_ctx), Some(ref bearer)) = (&ctx.auth_ctx, &ctx.bearer) {
                match auth_ctx.resolve(bearer) {
                    Some(Role::Owner) => {}
                    _ => {
                        return ToolOutcome {
                            output: "Permission denied: access token was revoked.".into(),
                            ..Default::default()
                        };
                    }
                }
            }
            let raw_text = args
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if raw_text.is_empty() {
                return ToolOutcome {
                    output: "Error: TODO text is empty.".into(),
                    ..Default::default()
                };
            }
            let text = truncate_chars(raw_text, 500);
            let raw_at = args.get("at").and_then(Value::as_str).unwrap_or("").trim();
            if raw_at.is_empty() {
                return ToolOutcome {
                    output: "Error: `at` time is required (e.g. '+1 minutes', '+2 hours', or '2026-12-14T15:00').".into(),
                    ..Default::default()
                };
            }
            let now = chrono::Local::now().naive_local();
            let normalized_at = match crate::todo::normalize_wake_input(raw_at, now) {
                Ok(ts) => ts,
                Err(err) => {
                    return ToolOutcome {
                        output: format!("Invalid `at` time: {err}"),
                        ..Default::default()
                    };
                }
            };
            if ctx
                .app
                .write_limiter
                .refuse(ctx.auth_role.as_ref())
                .is_some()
            {
                return ToolOutcome {
                    output: "Rate limit reached: too many writes recently. Wait a moment before adding another TODO.".into(),
                    ..Default::default()
                };
            }

            let chamber_dir = ctx.project.chamber_dir.clone();
            let expected_gen = ctx.chamber_generation.clone();
            let text_clone = text.clone();
            let at_clone = normalized_at.clone();
            let add_res = tokio::task::spawn_blocking(move || {
                add_chamber_todo(&chamber_dir, &expected_gen, &text_clone, &at_clone)
            })
            .await
            .unwrap_or_else(|e| Err(anyhow::anyhow!("todo task failed: {e}")));

            match add_res {
                Ok((id, via_daemon)) => {
                    let created = CreatedTodo {
                        id,
                        text: text.clone(),
                        at: normalized_at.clone(),
                    };
                    {
                        let mut guard = ctx
                            .created_todos_log
                            .lock()
                            .unwrap_or_else(|p| p.into_inner());
                        if !guard.iter().any(|existing| existing.id == created.id) {
                            guard.push(created);
                        }
                    }
                    let _ = ctx.app.tx.send(SseEvent::StatusChange {
                        chamber_id: ctx.chamber_id.clone(),
                    });
                    let card = VisualCard {
                        id: uuid::Uuid::new_v4().to_string(),
                        kind: "delegated".into(),
                        title: format!("TODO #{id} ({normalized_at})"),
                        body: text.clone(),
                        source: None,
                    };
                    let detail = if via_daemon {
                        format!(
                            "Added TODO #{id} scheduled for {normalized_at}. The running chamber daemon updated its wake schedule automatically."
                        )
                    } else {
                        format!(
                            "Added TODO #{id} scheduled for {normalized_at}. Note: the chamber daemon is currently stopped, so it will run once the chamber is started."
                        )
                    };
                    ToolOutcome {
                        output: detail,
                        cards: vec![card],
                        ..Default::default()
                    }
                }
                Err(err) => ToolOutcome {
                    output: format!("Failed to add TODO: {err}"),
                    ..Default::default()
                },
            }
        }
        "delegate_to_agent" => {
            // Hard server-side permission gate — never trust the model alone,
            // and re-check live token revocation before committing inbox work.
            if !ctx.can_act {
                return ToolOutcome {
                    output: "Permission denied: this invite link is discuss-only and cannot trigger chamber agent actions.".into(),
                    ..Default::default()
                };
            }
            if let (Some(ref auth_ctx), Some(ref bearer)) = (&ctx.auth_ctx, &ctx.bearer) {
                match auth_ctx.resolve(bearer) {
                    Some(live_role) if live_role.can_act() => {}
                    _ => {
                        return ToolOutcome {
                            output: "Permission denied: access token was revoked.".into(),
                            ..Default::default()
                        };
                    }
                }
            }
            let summary = args
                .get("summary")
                .and_then(Value::as_str)
                .unwrap_or("Voice call task")
                .trim()
                .to_string();
            let instruction = args
                .get("instruction")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if instruction.is_empty() {
                return ToolOutcome {
                    output: "Error: instruction is empty".into(),
                    ..Default::default()
                };
            }
            if ctx
                .app
                .write_limiter
                .refuse(ctx.auth_role.as_ref())
                .is_some()
            {
                return ToolOutcome {
                    output: "Rate limit reached: too many messages or delegated tasks were sent recently. Wait a moment before delegating another task.".into(),
                    ..Default::default()
                };
            }
            let _reset_lock = match crate::lifecycle::chamber_reset_lock(&ctx.project.chamber_dir) {
                Ok(lock) => lock,
                Err(err) => {
                    return ToolOutcome {
                        output: format!("Error locking chamber for task delegation: {err}"),
                        ..Default::default()
                    };
                }
            };
            if crate::lifecycle::chamber_generation(&ctx.project.chamber_dir)
                != ctx.chamber_generation
            {
                return ToolOutcome {
                    output: "Chamber was reset during this call; refusing to queue stale task into the new chamber generation.".into(),
                    ..Default::default()
                };
            }
            let store = MessageStore::new(ctx.project.chamber_dir.clone());
            let mut metadata = BTreeMap::new();
            metadata.insert("origin".into(), "voice_call".into());
            metadata.insert("call_id".into(), ctx.call_id.clone());
            let msg = crate::message::Message {
                from: ctx.caller_name.clone(),
                subject: summary.clone(),
                body: instruction.clone(),
                timestamp: chrono::Local::now().naive_local(),
                metadata,
                is_question: false,
            };
            match store.send_in(&msg) {
                Ok(written) => {
                    ctx.delegated_log
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .push(summary.clone());
                    let id = crate::chamber_status::message_id_for_path("inbox", &written);
                    let _ = ctx.app.tx.send(SseEvent::NewMessage {
                        id,
                        chamber_id: ctx.chamber_id.clone(),
                        direction: "inbox".into(),
                        from: msg.from.clone(),
                        subject: msg.subject.clone(),
                        body: msg.body.clone(),
                        timestamp: msg.timestamp.format("%Y-%m-%dT%H:%M:%S").to_string(),
                        is_question: false,
                        thread_id: None,
                        shared_from: None,
                        kind: None,
                        call_meta: None,
                        call_request: None,
                    });
                    let card = VisualCard {
                        id: uuid::Uuid::new_v4().to_string(),
                        kind: "delegated".into(),
                        title: format!("Queued for agent: {summary}"),
                        body: instruction.clone(),
                        source: None,
                    };
                    ToolOutcome {
                        output: format!(
                            "Task queued in chamber inbox (subject: \"{summary}\"). The chamber daemon will run it asynchronously and post the result back into this room."
                        ),
                        cards: vec![card],
                        delegated: Some(summary),
                        ..Default::default()
                    }
                }
                Err(e) => ToolOutcome {
                    output: format!("Failed to queue task for chamber agent: {e}"),
                    ..Default::default()
                },
            }
        }
        other => ToolOutcome {
            output: format!("Unknown tool: {other}"),
            ..Default::default()
        },
    }
}

#[derive(Debug, Clone)]
pub struct WebHit {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

fn run_web_search(cfg: &SearchConfig, query: &str) -> anyhow::Result<Vec<WebHit>> {
    let timeout = Duration::from_secs(cfg.timeout_secs.clamp(2, 20));
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .build()
        .new_agent();

    let key = cfg
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    match (cfg.provider.trim().to_ascii_lowercase().as_str(), key) {
        ("tavily", Some(api_key)) => search_tavily(&agent, api_key, query),
        ("brave", Some(api_key)) => search_brave(&agent, api_key, query),
        _ => search_duckduckgo(&agent, query),
    }
}

fn search_tavily(agent: &ureq::Agent, api_key: &str, query: &str) -> anyhow::Result<Vec<WebHit>> {
    let body = json!({
        "api_key": api_key,
        "query": query,
        "max_results": 5,
        "search_depth": "basic",
    });
    let raw = agent
        .post("https://api.tavily.com/search")
        .header("Content-Type", "application/json")
        .send(serde_json::to_string(&body)?)?
        .into_body()
        .read_to_string()?;
    let val: Value = serde_json::from_str(&raw)?;
    let results = val
        .get("results")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Ok(results
        .into_iter()
        .filter_map(|item| {
            let title = item.get("title")?.as_str()?.trim().to_string();
            let url = item.get("url")?.as_str()?.trim().to_string();
            let snippet = item
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            Some(WebHit {
                title,
                url,
                snippet: truncate_chars(&snippet, 260),
            })
        })
        .take(5)
        .collect())
}

fn search_brave(agent: &ureq::Agent, api_key: &str, query: &str) -> anyhow::Result<Vec<WebHit>> {
    let url = format!(
        "https://api.search.brave.com/res/v1/web/search?q={}&count=5",
        urlencoding::encode(query)
    );
    let raw = agent
        .get(&url)
        .header("Accept", "application/json")
        .header("X-Subscription-Token", api_key)
        .call()?
        .into_body()
        .read_to_string()?;
    let val: Value = serde_json::from_str(&raw)?;
    let results = val
        .pointer("/web/results")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Ok(results
        .into_iter()
        .filter_map(|item| {
            let title = item.get("title")?.as_str()?.trim().to_string();
            let url = item.get("url")?.as_str()?.trim().to_string();
            let snippet = item
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            Some(WebHit {
                title,
                url,
                snippet: truncate_chars(&snippet, 260),
            })
        })
        .take(5)
        .collect())
}

/// Zero-key fallback search via DuckDuckGo's lightweight HTML endpoint.
fn search_duckduckgo(agent: &ureq::Agent, query: &str) -> anyhow::Result<Vec<WebHit>> {
    let url = format!(
        "https://html.duckduckgo.com/html/?q={}",
        urlencoding::encode(query)
    );
    let html = agent
        .get(&url)
        .header(
            "User-Agent",
            "Mozilla/5.0 (compatible; CryochamberVoice/1.0)",
        )
        .call()?
        .into_body()
        .read_to_string()?;
    Ok(parse_ddg_html(&html))
}

/// Parse result links and snippets out of DuckDuckGo HTML results.
pub fn parse_ddg_html(html: &str) -> Vec<WebHit> {
    let mut hits = Vec::new();
    let mut rest = html;
    while let Some(pos) = rest.find("result__a") {
        let after = &rest[pos..];
        let Some(href_start) = after.find("href=\"") else {
            break;
        };
        let href_rest = &after[href_start + 6..];
        let Some(href_end) = href_rest.find('"') else {
            break;
        };
        let raw_href = &href_rest[..href_end];
        let resolved_url = unwrap_ddg_redirect(raw_href);

        let Some(tag_end) = href_rest.find('>') else {
            break;
        };
        let title_rest = &href_rest[tag_end + 1..];
        let Some(a_close) = title_rest.find("</a>") else {
            break;
        };
        let title = html_unescape(&strip_html_tags(&title_rest[..a_close]))
            .trim()
            .to_string();

        // Look ahead within the same result block for `result__snippet`.
        let lookahead_end = floor_char_boundary(title_rest, a_close.saturating_add(2_000));
        let block = &title_rest[a_close..lookahead_end];
        let snippet = extract_ddg_snippet(block);

        if !title.is_empty()
            && (resolved_url.starts_with("http://") || resolved_url.starts_with("https://"))
        {
            hits.push(WebHit {
                title,
                url: resolved_url,
                snippet,
            });
            if hits.len() >= 5 {
                break;
            }
        }
        rest = &title_rest[a_close + 4..];
    }
    hits
}

fn unwrap_ddg_redirect(href: &str) -> String {
    let unescaped = html_unescape(href);
    if let Some(idx) = unescaped.find("uddg=") {
        let encoded = &unescaped[idx + 5..];
        let encoded = encoded.split('&').next().unwrap_or(encoded);
        if let Ok(decoded) = urlencoding::decode(encoded) {
            return decoded.into_owned();
        }
    }
    if unescaped.starts_with("//") {
        format!("https:{unescaped}")
    } else {
        unescaped
    }
}

fn extract_ddg_snippet(block: &str) -> String {
    let Some(pos) = block.find("result__snippet") else {
        return String::new();
    };
    let after = &block[pos..];
    let Some(gt) = after.find('>') else {
        return String::new();
    };
    let body = &after[gt + 1..];
    let end = body
        .find("</a>")
        .or_else(|| body.find("</div>"))
        .or_else(|| body.find("</span>"))
        .unwrap_or_else(|| floor_char_boundary(body, 400));
    truncate_chars(html_unescape(&strip_html_tags(&body[..end])).trim(), 260)
}

fn floor_char_boundary(s: &str, max_bytes: usize) -> usize {
    if max_bytes >= s.len() {
        return s.len();
    }
    let mut i = max_bytes;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn strip_html_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for ch in s.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

fn html_unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&nbsp;", " ")
}

fn escape_md_label(s: &str) -> String {
    s.replace('[', "\\[").replace(']', "\\]")
}

fn fence_lang(path: &str) -> &'static str {
    match std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
    {
        "rs" => "rust",
        "ts" | "tsx" => "ts",
        "js" | "jsx" | "mjs" => "js",
        "py" => "python",
        "toml" => "toml",
        "json" => "json",
        "yaml" | "yml" => "yaml",
        "md" => "markdown",
        "sh" | "bash" => "bash",
        "css" => "css",
        "html" => "html",
        "go" => "go",
        "sql" => "sql",
        _ => "",
    }
}

/// Add a TODO to `chamber_dir`, routing through the running daemon's IPC socket
/// first so `next_wake` refreshes immediately, and falling back to direct
/// `todo.json` persistence when the daemon is stopped.
fn add_chamber_todo(
    chamber_dir: &std::path::Path,
    expected_generation: &str,
    text: &str,
    normalized_at: &str,
) -> anyhow::Result<(u32, bool)> {
    // Check generation under reset lock without holding it across daemon IPC.
    {
        let _reset_lock = crate::lifecycle::chamber_reset_lock(chamber_dir)?;
        if crate::lifecycle::chamber_generation(chamber_dir) != expected_generation {
            anyhow::bail!(
                "chamber was reset during this call; refusing to add TODO into the new generation"
            );
        }
    }

    let instance_id = crate::state::load_state(&crate::state::state_path(chamber_dir))
        .ok()
        .flatten()
        .and_then(|s| s.instance_id);
    let io_timeout = Some(Duration::from_secs(3));
    let req = crate::socket::Request::TodoAdd {
        text: text.to_string(),
        at: normalized_at.to_string(),
    };
    match crate::socket::send_request_with_timeouts(
        chamber_dir,
        &req,
        instance_id.as_deref(),
        io_timeout,
        io_timeout,
    ) {
        Ok(resp) if resp.ok => {
            let id = parse_added_todo_id(&resp.message).unwrap_or_else(|| {
                crate::todo::TodoFile::new(chamber_dir.join("todo.json"))
                    .items()
                    .ok()
                    .and_then(|items| {
                        items
                            .into_iter()
                            .rev()
                            .find(|i| !i.done && i.text == text && i.at == normalized_at)
                            .map(|i| i.id)
                    })
                    .unwrap_or(0)
            });
            return Ok((id, true));
        }
        Ok(resp) => {
            anyhow::bail!("{}", resp.message);
        }
        Err(err) if err.to_string().contains("Cannot connect to daemon socket") => {}
        Err(err) => return Err(err),
    }

    // Daemon is stopped: persist directly under the reset lock.
    let _reset_lock = crate::lifecycle::chamber_reset_lock(chamber_dir)?;
    if crate::lifecycle::chamber_generation(chamber_dir) != expected_generation {
        anyhow::bail!(
            "chamber was reset during this call; refusing to add TODO into the new generation"
        );
    }
    let id = crate::todo::TodoFile::new(chamber_dir.join("todo.json"))
        .add(text.to_string(), normalized_at.to_string())?;
    Ok((id, false))
}

fn parse_added_todo_id(message: &str) -> Option<u32> {
    let idx = message.find('#')?;
    let digits: String = message[idx + 1..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse().ok()
}
