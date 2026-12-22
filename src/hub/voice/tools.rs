//! Tool declarations and execution for voice sessions:
//! - Read-only project tools (`list_project_files`, `search_project`,
//!   `read_project_file`, `read_chamber_context`)
//! - Web search (`web_search`) — pluggable Tavily / Brave / zero-key DuckDuckGo
//! - Visual Companion cards (`show_card`)
//! - Chamber agent delegation (`delegate_to_agent`, Collaborator/Owner only)

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Context;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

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
/// - `read_chamber_context` exposes `plan`, `notes`, `todos`, and
///   `recent_messages` for owners, `todos` and `recent_messages` for
///   Collaborators, and is omitted entirely for Discuss-only `Visitor`
///   sessions so internal dev messages and TODOs never leak to casual guests.
/// - `delegate_to_agent` is omitted entirely for `Visitor` sessions so the
///   model never offers actions a visitor link cannot perform.
pub fn tool_definitions(is_owner: bool, can_act: bool) -> Vec<ToolDef> {
    let chamber_ctx_tool = if is_owner {
        Some(ToolDef {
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
        })
    } else if can_act {
        Some(ToolDef {
            name: "read_chamber_context".into(),
            description:
                "Read the chamber worker's TODO schedule or recent messages and shared call summaries from this room."
                    .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "kind": {
                        "type": "string",
                        "enum": ["todos", "recent_messages"],
                        "description": "Which room view to read"
                    }
                },
                "required": ["kind"]
            }),
        })
    } else {
        None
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
                    "path": { "type": "string", "description": "Relative file path inside the project, e.g. 'src/lib.rs' or 'Cargo.toml'" },
                    "start_line": { "type": "integer", "description": "Optional 1-based start line" },
                    "end_line": { "type": "integer", "description": "Optional 1-based end line (max 200 lines per read)" }
                },
                "required": ["path"]
            }),
        },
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

    if let Some(tool) = chamber_ctx_tool {
        tools.push(tool);
    }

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
    } else {
        tools.push(ToolDef {
            name: "submit_feedback".into(),
            description: "Record structured feedback, bug reports, questions, or feature suggestions from this visitor for the room owner to review later. Does NOT wake the background coding agent or modify project code or TODOs.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "text": {
                        "type": "string",
                        "description": "Concise, actionable summary of the visitor's feedback or suggestion"
                    }
                },
                "required": ["text"]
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
        "submit_feedback" => "Recording feedback…".into(),
        "delegate_to_agent" => "Handing task to chamber agent…".into(),
        other => format!("Running {other}…"),
    }
}

/// Tracks mutating blocking workers (`add_todo`, `delegate_to_agent`)
/// independently of their enclosing async tool tasks so session teardown can
/// cancel unstarted commits, drain workers already in their commit phase, and
/// capture every committed mutation in the call record (Round 78 P2-12, P2-13).
#[derive(Default)]
pub struct VoiceMutationTracker {
    cancelled: AtomicBool,
    in_flight: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl VoiceMutationTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub fn track(&self, handle: tokio::task::JoinHandle<()>) {
        let mut guard = self.in_flight.lock().unwrap_or_else(|p| p.into_inner());
        guard.retain(|h| !h.is_finished());
        guard.push(handle);
    }

    pub async fn drain(&self) {
        loop {
            let batch = {
                let mut guard = self.in_flight.lock().unwrap_or_else(|p| p.into_inner());
                std::mem::take(&mut *guard)
            };
            if batch.is_empty() {
                break;
            }
            for handle in batch {
                let _ = handle.await;
            }
        }
    }
}

pub struct ToolExecCtx {
    pub chamber_id: String,
    /// Open chamber directory pin captured when the voice call started so
    /// active voice tools (`delegate_to_chamber`, `add_todo`) never recreate a
    /// deleted chamber or write into a recreated same-name replacement
    /// (Round 65 P2-5).
    pub chamber_dir_pin: Option<crate::lifecycle::ChamberDirPin>,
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
    /// Tracks mutating blocking tool workers across async task cancellation so
    /// teardown never drops a committed TODO or delegation (Round 78 P2-12/13).
    pub mutation_tracker: Arc<VoiceMutationTracker>,
    pub project: Arc<ProjectContext>,
    pub search: SearchConfig,
    pub app: Arc<AppState>,
}

pub async fn execute_tool(ctx: &ToolExecCtx, name: &str, args_json: &str) -> ToolOutcome {
    execute_tool_with_ipc_timeout(ctx, name, args_json, Duration::from_secs(3)).await
}

/// Like [`execute_tool`], using a caller-scoped IPC timeout instead of any
/// process-global override so concurrent integration tests never interfere
/// with one another (Round 81 P3-2).
#[doc(hidden)]
pub async fn execute_tool_with_ipc_timeout(
    ctx: &ToolExecCtx,
    name: &str,
    args_json: &str,
    todo_ipc_timeout: Duration,
) -> ToolOutcome {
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
            if !ctx.can_act {
                return ToolOutcome {
                    output: "Permission denied: discuss-only visitors cannot read internal room messages or chamber context.".into(),
                    ..Default::default()
                };
            }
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
            if let Some(v2) = ctx.app.v2() {
                let normalized_kind = kind.trim().to_ascii_lowercase();
                if !ctx.is_owner
                    && !matches!(
                        normalized_kind.as_str(),
                        "recent_messages" | "messages" | "history" | "todos" | "todo"
                    )
                {
                    return ToolOutcome {
                        output: "Permission denied: collaborators can only read todos or recent_messages.".into(),
                        ..Default::default()
                    };
                }
                let cid = ctx.chamber_id.clone();
                let chamber_dir = ctx.project.chamber_dir.clone();
                let is_owner = ctx.is_owner;
                let res = v2
                    .db
                    .run_blocking(move |db| {
                        let text = match normalized_kind.as_str() {
                            "plan" | "instructions" => {
                                let body = crate::hub::v2::read_instructions_file(&chamber_dir);
                                if body.trim().is_empty() {
                                    "No standing instructions (AGENTS.md) configured yet.".into()
                                } else {
                                    truncate_chars(body.trim(), 8_000)
                                }
                            }
                            "notes" => {
                                let p = chamber_dir.join("NOTES.md");
                                match std::fs::read_to_string(&p) {
                                    Ok(s) if !s.trim().is_empty() => {
                                        truncate_chars(s.trim(), 8_000)
                                    }
                                    _ => "No NOTES.md file present in this chamber.".into(),
                                }
                            }
                            "todos" | "todo" => {
                                let todos = db.list_todos(&cid)?;
                                if todos.is_empty() {
                                    "No TODOs scheduled.".into()
                                } else {
                                    crate::db::todos::format_todos_for_prompt(&todos)
                                }
                            }
                            "recent_messages" | "messages" | "history" => {
                                let msgs = db.list_messages(&cid, Some(20))?;
                                let lines: Vec<String> = msgs
                                    .into_iter()
                                    .filter(|m| {
                                        is_owner
                                            || m.kind
                                                != crate::db::messages::MessageKind::CallRequest
                                    })
                                    .map(|m| {
                                        format!(
                                            "[{}] {}: {}",
                                            m.created_at,
                                            m.from_name,
                                            truncate_chars(m.body.trim(), 400)
                                        )
                                    })
                                    .collect();
                                if lines.is_empty() {
                                    "No recent messages in this room.".into()
                                } else {
                                    truncate_chars(&lines.join("\n"), 8_000)
                                }
                            }
                            other => format!("Unknown chamber context kind '{other}'."),
                        };
                        Ok(text)
                    })
                    .await;
                return match res {
                    Ok(output) => ToolOutcome {
                        output,
                        ..Default::default()
                    },
                    Err(e) => ToolOutcome {
                        output: format!("Error: {e}"),
                        ..Default::default()
                    },
                };
            }
            let project = ctx.project.clone();
            let is_owner = ctx.is_owner;
            let can_act = ctx.can_act;
            let res = tokio::task::spawn_blocking(move || {
                project.read_chamber_doc(&kind, is_owner, can_act)
            })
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

            if let Some(v2) = ctx.app.v2() {
                let Ok(expected_gen) = ctx.chamber_generation.parse::<u64>() else {
                    return ToolOutcome {
                        output: "Failed to add TODO: invalid chamber generation.".into(),
                        ..Default::default()
                    };
                };
                let cid = ctx.chamber_id.clone();
                let text_db = text.clone();
                let at_db = normalized_at.clone();
                let now_db = chrono::Local::now().naive_local();
                let op_id = uuid::Uuid::new_v4().simple().to_string();
                let created_log = Arc::clone(&ctx.created_todos_log);
                let tracker = Arc::clone(&ctx.mutation_tracker);
                let v2_worker = Arc::clone(&v2);
                let (done_tx, done_rx) = tokio::sync::oneshot::channel();
                let worker = tokio::spawn(async move {
                    if tracker.is_cancelled() {
                        let _ = done_tx.send(Err("Voice call ended before TODO was saved.".into()));
                        return;
                    }
                    let cid_db = cid.clone();
                    let text_for_log = text_db.clone();
                    let at_fallback = at_db.clone();
                    let res = v2_worker
                        .db
                        .run_blocking(move |db| {
                            db.add_todo_if_generation(
                                &cid_db,
                                &text_db,
                                &at_db,
                                now_db,
                                Some(&op_id),
                                expected_gen,
                            )
                        })
                        .await;
                    match res {
                        Ok((todo, running)) => {
                            let id = todo.seq_id;
                            let effective_at = todo.due_at.unwrap_or(at_fallback);
                            {
                                let mut guard =
                                    created_log.lock().unwrap_or_else(|p| p.into_inner());
                                if !guard.iter().any(|existing| existing.id == id) {
                                    guard.push(CreatedTodo {
                                        id,
                                        text: text_for_log,
                                        at: effective_at.clone(),
                                    });
                                }
                            }
                            v2_worker.supervisor.events().emit(
                                crate::supervisor::HubEvent::TodosChanged {
                                    chamber_id: cid.clone(),
                                },
                            );
                            v2_worker.supervisor.wake_chamber(&cid).await;
                            let _ = done_tx.send(Ok((id, effective_at, running)));
                        }
                        Err(err) => {
                            let _ = done_tx.send(Err(format!("Failed to add TODO: {err}")));
                        }
                    }
                });
                ctx.mutation_tracker.track(worker);
                return match done_rx
                    .await
                    .unwrap_or_else(|_| Err("Voice call ended before TODO was saved.".into()))
                {
                    Ok((id, effective_at, running)) => {
                        let card = VisualCard {
                            id: uuid::Uuid::new_v4().to_string(),
                            kind: "delegated".into(),
                            title: format!("TODO #{id} ({effective_at})"),
                            body: text,
                            source: None,
                        };
                        let detail = if running {
                            format!(
                                "Added TODO #{id} scheduled for {effective_at}. The running chamber updated its wake schedule automatically."
                            )
                        } else {
                            format!(
                                "Added TODO #{id} scheduled for {effective_at}. Note: the chamber is currently stopped, so it will run once started."
                            )
                        };
                        ToolOutcome {
                            output: detail,
                            cards: vec![card],
                            ..Default::default()
                        }
                    }
                    Err(msg) => ToolOutcome {
                        output: msg,
                        ..Default::default()
                    },
                };
            }

            let chamber_dir = ctx.project.chamber_dir.clone();
            let dir_pin = ctx.chamber_dir_pin.clone();
            let expected_gen = ctx.chamber_generation.clone();
            let text_clone = text.clone();
            let at_clone = normalized_at.clone();
            let created_log = Arc::clone(&ctx.created_todos_log);
            let app_tx = ctx.app.tx.clone();
            let chamber_id = ctx.chamber_id.clone();
            let tracker = Arc::clone(&ctx.mutation_tracker);
            let (done_tx, done_rx) = tokio::sync::oneshot::channel();
            let worker = tokio::task::spawn_blocking(move || {
                let res = add_chamber_todo(
                    &chamber_dir,
                    dir_pin.as_ref(),
                    &expected_gen,
                    &text_clone,
                    &at_clone,
                    todo_ipc_timeout,
                    || tracker.is_cancelled(),
                );
                // Record committed TODO and broadcast SSE INSIDE the blocking
                // worker so cancelling the outer async task after commit can
                // never leave an unrecorded TODO mutation (Round 78 P2-13).
                if let Ok((id, _)) = &res {
                    let created = CreatedTodo {
                        id: *id,
                        text: text_clone,
                        at: at_clone,
                    };
                    {
                        let mut guard = created_log.lock().unwrap_or_else(|p| p.into_inner());
                        if !guard.iter().any(|existing| existing.id == created.id) {
                            guard.push(created);
                        }
                    }
                    let _ = app_tx.send(SseEvent::StatusChange { chamber_id });
                }
                let _ = done_tx.send(res);
            });
            ctx.mutation_tracker.track(worker);
            let add_res = done_rx
                .await
                .unwrap_or_else(|_| Err(anyhow::anyhow!("todo task cancelled")));

            match add_res {
                Ok((id, via_daemon)) => {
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
        "submit_feedback" => {
            // Hard server-side role gate matching `tool_definitions` and the
            // documented Discuss-only contract: Owners and Collaborators use
            // `add_todo` / `delegate_to_agent`, never `submit_feedback`.
            if ctx.can_act {
                return ToolOutcome {
                    output: "Permission denied: submit_feedback is only available on discuss-only visitor links.".into(),
                    ..Default::default()
                };
            }
            if !is_live_visitor_feedback_authorized(
                ctx.auth_ctx.as_deref(),
                ctx.bearer.as_deref(),
                &ctx.chamber_id,
            ) {
                return ToolOutcome {
                    output: "Permission denied: access token was revoked.".into(),
                    ..Default::default()
                };
            }
            let raw_text = args.get("text").and_then(Value::as_str).unwrap_or("");
            let text = match crate::feedback::validate_feedback_text(raw_text) {
                Ok(validated) => validated,
                Err(err) => {
                    return ToolOutcome {
                        output: format!("Error: {err}"),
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
                    output: "Rate limit reached: too many submissions recently. Wait a moment before recording more feedback.".into(),
                    ..Default::default()
                };
            }

            if let Some(v2) = ctx.app.v2() {
                let Ok(expected_gen) = ctx.chamber_generation.parse::<u64>() else {
                    return ToolOutcome {
                        output: "Failed to record feedback: invalid chamber generation.".into(),
                        ..Default::default()
                    };
                };
                let token_id = match (&ctx.auth_ctx, &ctx.bearer) {
                    (Some(auth_ctx), Some(bearer)) => match auth_ctx.resolve_verified(bearer) {
                        Some(v) => Some(v.token_id),
                        None => {
                            return ToolOutcome {
                                output: "Permission denied: access token was revoked.".into(),
                                ..Default::default()
                            };
                        }
                    },
                    _ => None,
                };
                let cid = ctx.chamber_id.clone();
                let author = ctx.caller_name.clone();
                let call_id = ctx.call_id.clone();
                let text_db = text.clone();
                let op_id = uuid::Uuid::new_v4().simple().to_string();
                let tracker = Arc::clone(&ctx.mutation_tracker);
                let v2_worker = Arc::clone(&v2);
                let (done_tx, done_rx) = tokio::sync::oneshot::channel();
                let worker = tokio::spawn(async move {
                    if tracker.is_cancelled() {
                        let _ = done_tx
                            .send(Err("Voice call ended before feedback was recorded.".into()));
                        return;
                    }
                    let cid_db = cid.clone();
                    let res = v2_worker
                        .db
                        .run_blocking(move |db| {
                            db.submit_feedback_if_generation(
                                &cid_db,
                                &author,
                                &text_db,
                                crate::feedback::FeedbackSource::Voice,
                                Some(&call_id),
                                Some(&op_id),
                                token_id.as_deref(),
                                Some(expected_gen),
                            )
                        })
                        .await;
                    match res {
                        Ok(item) => {
                            v2_worker.supervisor.events().emit(
                                crate::supervisor::HubEvent::FeedbackChanged { chamber_id: cid },
                            );
                            let _ = done_tx.send(Ok(item.id));
                        }
                        Err(err) => {
                            let _ = done_tx.send(Err(format!("Failed to record feedback: {err}")));
                        }
                    }
                });
                ctx.mutation_tracker.track(worker);
                return match done_rx.await.unwrap_or_else(|_| {
                    Err("Voice call ended before feedback was recorded.".into())
                }) {
                    Ok(item_id) => {
                        let card = VisualCard {
                            id: uuid::Uuid::new_v4().to_string(),
                            kind: "markdown".into(),
                            title: format!("Feedback ({item_id})"),
                            body: text,
                            source: None,
                        };
                        ToolOutcome {
                            output: format!(
                                "Recorded feedback {item_id} for the room owner to review later (no coding agent was woken)."
                            ),
                            cards: vec![card],
                            ..Default::default()
                        }
                    }
                    Err(msg) => ToolOutcome {
                        output: msg,
                        ..Default::default()
                    },
                };
            }

            let chamber_dir = ctx.project.chamber_dir.clone();
            let dir_pin = ctx.chamber_dir_pin.clone();
            let expected_gen = ctx.chamber_generation.clone();
            let author = ctx.caller_name.clone();
            let call_id = ctx.call_id.clone();
            let text_clone = text.clone();
            let app_tx = ctx.app.tx.clone();
            let chamber_id = ctx.chamber_id.clone();
            let auth_ctx = ctx.auth_ctx.clone();
            let bearer = ctx.bearer.clone();
            let op_id = uuid::Uuid::new_v4().simple().to_string();
            let tracker = Arc::clone(&ctx.mutation_tracker);
            let (done_tx, done_rx) = tokio::sync::oneshot::channel();
            let worker = tokio::task::spawn_blocking(move || {
                let res = record_voice_feedback_blocking(
                    &chamber_dir,
                    dir_pin.as_ref(),
                    &expected_gen,
                    &chamber_id,
                    auth_ctx.as_deref(),
                    bearer.as_deref(),
                    &author,
                    &text_clone,
                    &call_id,
                    &op_id,
                    || tracker.is_cancelled(),
                );
                if res.is_ok() {
                    let _ = app_tx.send(SseEvent::StatusChange { chamber_id });
                }
                let _ = done_tx.send(res);
            });
            ctx.mutation_tracker.track(worker);
            let add_res = done_rx
                .await
                .unwrap_or_else(|_| Err(anyhow::anyhow!("feedback task cancelled")));

            match add_res {
                Ok(item) => {
                    let card = VisualCard {
                        id: uuid::Uuid::new_v4().to_string(),
                        kind: "markdown".into(),
                        title: format!("Feedback ({})", item.id),
                        body: text,
                        source: None,
                    };
                    ToolOutcome {
                        output: format!(
                            "Recorded feedback {} for the room owner to review later (no coding agent was woken).",
                            item.id
                        ),
                        cards: vec![card],
                        ..Default::default()
                    }
                }
                Err(err) => ToolOutcome {
                    output: format!("Failed to record feedback: {err}"),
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
            if let Some(v2) = ctx.app.v2() {
                let Ok(expected_gen) = ctx.chamber_generation.parse::<u64>() else {
                    return ToolOutcome {
                        output: "Failed to delegate task: invalid chamber generation.".into(),
                        ..Default::default()
                    };
                };
                let cid = ctx.chamber_id.clone();
                let caller = ctx.caller_name.clone();
                let body = format!(
                    "[Voice call {} — {}]\n\n{}",
                    ctx.call_id, summary, instruction
                );
                let summary_for_worker = summary.clone();
                let delegated_log = Arc::clone(&ctx.delegated_log);
                let tracker = Arc::clone(&ctx.mutation_tracker);
                let v2_worker = Arc::clone(&v2);
                let (done_tx, done_rx) = tokio::sync::oneshot::channel();
                let worker = tokio::spawn(async move {
                    if tracker.is_cancelled() {
                        let _ = done_tx
                            .send(Err("Voice call ended before task could be queued.".into()));
                        return;
                    }
                    let cid_db = cid.clone();
                    let res = v2_worker
                        .db
                        .run_blocking(move |db| {
                            let mut msg =
                                crate::db::messages::NewMessage::inbound(&cid_db, &caller, &body);
                            msg.subject = summary_for_worker.clone();
                            db.insert_message_if_generation(&msg, expected_gen)
                        })
                        .await;
                    match res {
                        Ok(saved) => {
                            delegated_log
                                .lock()
                                .unwrap_or_else(|p| p.into_inner())
                                .push(saved.subject);
                            v2_worker.supervisor.events().emit(
                                crate::supervisor::HubEvent::MessageAdded {
                                    chamber_id: cid.clone(),
                                    message_id: saved.id,
                                    direction: crate::db::messages::MessageDirection::In,
                                },
                            );
                            v2_worker.supervisor.wake_chamber(&cid).await;
                            let _ = done_tx.send(Ok(()));
                        }
                        Err(err) => {
                            let _ = done_tx.send(Err(format!("Failed to delegate task: {err}")));
                        }
                    }
                });
                ctx.mutation_tracker.track(worker);
                return match done_rx
                    .await
                    .unwrap_or_else(|_| Err("Voice call ended before task could be queued.".into()))
                {
                    Ok(()) => {
                        let card = VisualCard {
                            id: uuid::Uuid::new_v4().to_string(),
                            kind: "delegated".into(),
                            title: format!("Delegated: {summary}"),
                            body: instruction,
                            source: None,
                        };
                        ToolOutcome {
                            output: format!(
                                "Task \"{summary}\" handed to the chamber agent. It will run asynchronously and post its reply in this room."
                            ),
                            cards: vec![card],
                            delegated: Some(summary),
                            ..Default::default()
                        }
                    }
                    Err(msg) => ToolOutcome {
                        output: msg,
                        ..Default::default()
                    },
                };
            }

            // Offload blocking lock acquisition, validation, pinned mailbox
            // publication, and delegated_log accounting to a tracked blocking
            // worker so Tokio async workers never stall on `.reset.lock` and
            // session teardown drains any committed delegation cleanly
            // (Round 78 P2-12, P2-13).
            let chamber_dir = ctx.project.chamber_dir.clone();
            let dir_pin = ctx.chamber_dir_pin.clone();
            let expected_gen = ctx.chamber_generation.clone();
            let caller_name = ctx.caller_name.clone();
            let call_id = ctx.call_id.clone();
            let chamber_id = ctx.chamber_id.clone();
            let summary_clone = summary.clone();
            let instruction_clone = instruction.clone();
            let delegated_log = Arc::clone(&ctx.delegated_log);
            let app_tx = ctx.app.tx.clone();
            let tracker = Arc::clone(&ctx.mutation_tracker);
            let (done_tx, done_rx) = tokio::sync::oneshot::channel();
            let worker = tokio::task::spawn_blocking(move || {
                let res = delegate_to_chamber_blocking(
                    &chamber_dir,
                    dir_pin.as_ref(),
                    &expected_gen,
                    &caller_name,
                    &call_id,
                    &summary_clone,
                    &instruction_clone,
                    || tracker.is_cancelled(),
                );
                if let Ok((written, msg)) = &res {
                    delegated_log
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .push(summary_clone);
                    let id = crate::chamber_status::message_id_for_path("inbox", written);
                    let _ = app_tx.send(SseEvent::NewMessage {
                        id,
                        chamber_id,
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
                }
                let _ = done_tx.send(res.map(|_| ()));
            });
            ctx.mutation_tracker.track(worker);
            let delegate_res = done_rx
                .await
                .unwrap_or_else(|_| Err("Voice call ended before task could be queued.".into()));

            match delegate_res {
                Ok(()) => {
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
                Err(msg) => ToolOutcome {
                    output: msg,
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
const VOICE_MUTATION_LOCK_TIMEOUT: Duration = Duration::from_secs(5);

/// Three-way result for reconciling a `TodoAdd` receipt after an ambiguous
/// daemon IPC failure so inspection errors never masquerade as a confirmed
/// non-commit (Round 81 P2-11).
enum TodoReceiptLookup {
    Found(u32),
    Absent,
    InspectionFailed(anyhow::Error),
}

/// Scan `messages/inbox/` and `messages/inbox/archive/` through `MessageStore`
/// anchored to `dir_pin` for a voice delegation carrying `voice_op_id` so
/// post-publish sync errors never drop an already-visible delegation from
/// `delegated_log` (Round 79 P2-11, Round 80 P3-1).
fn find_delegated_message_by_op_id_in_pin(
    dir_pin: &crate::lifecycle::ChamberDirPin,
    op_id: &str,
) -> anyhow::Result<Option<std::path::PathBuf>> {
    crate::channel::MessageStore::find_inbox_receipt_in_pin(
        dir_pin,
        crate::persistence::MAX_CONFIG_FILE_BYTES,
        Some(|box_pin: &crate::lifecycle::ChamberDirPin| box_pin.sync_dir()),
        |msg| msg.metadata.get("voice_op_id").map(String::as_str) == Some(op_id),
    )
}

/// Complete any pending interrupted reset before acquiring `.reset.lock` for a
/// voice tool mutation, respecting session cancellation and the bounded timeout.
fn complete_interrupted_reset_for_voice_mutation(
    chamber_dir: &std::path::Path,
    dir_pin: Option<&crate::lifecycle::ChamberDirPin>,
    stage: &str,
    action: &str,
    is_cancelled: &impl Fn() -> bool,
) -> anyhow::Result<()> {
    if let Some(pin) = dir_pin {
        pin.verify(stage).map_err(|_| {
            anyhow::anyhow!(
                "Chamber was deleted or replaced during this call; refusing to {action}."
            )
        })?;
        let _ = crate::lifecycle::complete_interrupted_reset_if_any_in_pin_cancellable(
            pin,
            VOICE_MUTATION_LOCK_TIMEOUT,
            is_cancelled,
        )?;
    } else if let Ok(pin) = crate::lifecycle::ChamberDirPin::capture(chamber_dir) {
        let _ = crate::lifecycle::complete_interrupted_reset_if_any_in_pin_cancellable(
            &pin,
            VOICE_MUTATION_LOCK_TIMEOUT,
            is_cancelled,
        )?;
    }
    Ok(())
}

/// Acquire the bounded, cancellation-aware chamber `.reset.lock` and verify
/// directory identity, `cryo.toml` presence, absence of pending reset markers,
/// and matching chamber generation. Shared across voice inbox delegation,
/// TODO creation, and visitor feedback recording so every voice mutation holds
/// identical lifecycle and teardown guarantees.
fn acquire_voice_chamber_reset_lock(
    chamber_dir: &std::path::Path,
    dir_pin: Option<&crate::lifecycle::ChamberDirPin>,
    expected_generation: &str,
    stage: &str,
    action: &str,
    is_cancelled: &impl Fn() -> bool,
) -> anyhow::Result<(
    crate::persistence::FileLock,
    crate::lifecycle::ChamberDirPin,
)> {
    if is_cancelled() {
        anyhow::bail!("voice call ended before {action}");
    }
    if let Some(pin) = dir_pin {
        pin.verify(stage)?;
    }
    let target_dir = dir_pin.map(|p| p.canonical_path()).unwrap_or(chamber_dir);
    if !crate::config::config_path(target_dir).is_file() {
        anyhow::bail!(
            "chamber {} no longer has cryo.toml; refusing to {action}",
            target_dir.display()
        );
    }
    let lock = crate::lifecycle::chamber_reset_lock_in_existing_dir_with_timeout_and_cancel(
        target_dir,
        VOICE_MUTATION_LOCK_TIMEOUT,
        is_cancelled,
    )?
    .ok_or_else(|| {
        anyhow::anyhow!(
            "chamber {} was deleted during this call; refusing to {action}",
            target_dir.display()
        )
    })?;
    if is_cancelled() {
        anyhow::bail!("voice call ended before {action}");
    }
    let active_pin = match dir_pin {
        Some(pin) => {
            pin.verify(stage)?;
            pin.clone()
        }
        None => crate::lifecycle::ChamberDirPin::capture(target_dir)?,
    };
    if !active_pin.child_is_regular_file("cryo.toml")? {
        anyhow::bail!(
            "chamber {} no longer has cryo.toml; refusing to {action}",
            target_dir.display()
        );
    }
    if crate::lifecycle::has_pending_reset_marker_in_pin(&active_pin)? {
        anyhow::bail!(
            "chamber {} has a pending interrupted reset; refusing to {action}",
            target_dir.display()
        );
    }
    let current_gen = crate::lifecycle::chamber_generation_checked(active_pin.canonical_path())
        .with_context(|| format!("Error inspecting chamber generation before {action}"))?;
    if current_gen != expected_generation {
        anyhow::bail!(
            "chamber was reset during this call; refusing to {action} into the new generation"
        );
    }
    Ok((lock, active_pin))
}

fn is_live_visitor_feedback_authorized(
    auth_ctx: Option<&crate::hub::auth::AuthCtx>,
    bearer: Option<&str>,
    chamber_id: &str,
) -> bool {
    let (Some(auth_ctx), Some(bearer)) = (auth_ctx, bearer) else {
        return true;
    };
    match auth_ctx.resolve(bearer) {
        Some(Role::Invite {
            chambers, access, ..
        }) => !access.can_act() && crate::hub::auth::scope_covers(&chambers, chamber_id),
        _ => false,
    }
}

#[allow(clippy::too_many_arguments)]
fn record_voice_feedback_blocking(
    chamber_dir: &std::path::Path,
    dir_pin: Option<&crate::lifecycle::ChamberDirPin>,
    expected_generation: &str,
    chamber_id: &str,
    auth_ctx: Option<&crate::hub::auth::AuthCtx>,
    bearer: Option<&str>,
    author: &str,
    text: &str,
    call_id: &str,
    op_id: &str,
    is_cancelled: impl Fn() -> bool,
) -> anyhow::Result<crate::feedback::FeedbackItem> {
    if is_cancelled() {
        anyhow::bail!("voice call ended before recording feedback");
    }
    complete_interrupted_reset_for_voice_mutation(
        chamber_dir,
        dir_pin,
        "before checking pending reset for voice feedback",
        "record feedback",
        &is_cancelled,
    )?;
    let (_reset_lock, active_pin) = acquire_voice_chamber_reset_lock(
        chamber_dir,
        dir_pin,
        expected_generation,
        "under reset lock recording voice feedback",
        "record feedback",
        &is_cancelled,
    )?;
    if is_cancelled() {
        anyhow::bail!("voice call ended before recording feedback");
    }
    // Revalidate live credential & chamber scope right before commit (under
    // `.reset.lock`) so a token revoked while waiting on the lock cannot write.
    if !is_live_visitor_feedback_authorized(auth_ctx, bearer, chamber_id) {
        anyhow::bail!("Permission denied: access token was revoked.");
    }
    let now = chrono::Local::now().naive_local();
    let item = crate::feedback::FeedbackFile::add_with_op_id_in_pin(
        &active_pin,
        author,
        text,
        crate::feedback::FeedbackSource::Voice,
        Some(call_id.to_string()),
        Some(op_id.to_string()),
        now,
    )?;
    active_pin.verify("after recording voice feedback")?;
    Ok(item)
}

#[allow(clippy::too_many_arguments)]
fn delegate_to_chamber_blocking(
    chamber_dir: &std::path::Path,
    dir_pin: Option<&crate::lifecycle::ChamberDirPin>,
    expected_generation: &str,
    caller_name: &str,
    call_id: &str,
    summary: &str,
    instruction: &str,
    is_cancelled: impl Fn() -> bool,
) -> Result<(std::path::PathBuf, crate::message::Message), String> {
    if is_cancelled() {
        return Err("Voice call ended before task could be queued.".into());
    }
    complete_interrupted_reset_for_voice_mutation(
        chamber_dir,
        dir_pin,
        "before delegating voice task",
        "delegate task",
        &is_cancelled,
    )
    .map_err(|err| format!("{err}"))?;
    let (_reset_lock, pinned) = acquire_voice_chamber_reset_lock(
        chamber_dir,
        dir_pin,
        expected_generation,
        "under reset lock delegating voice task",
        "delegate task",
        &is_cancelled,
    )
    .map_err(|err| format!("Failed to lock chamber for task delegation: {err}"))?;
    let op_id = uuid::Uuid::new_v4().simple().to_string();
    let mut metadata = BTreeMap::new();
    metadata.insert("origin".into(), "voice_call".into());
    metadata.insert("call_id".into(), call_id.to_string());
    metadata.insert("voice_op_id".into(), op_id.clone());
    let msg = crate::message::Message {
        from: caller_name.to_string(),
        subject: summary.to_string(),
        body: instruction.to_string(),
        timestamp: chrono::Local::now().naive_local(),
        metadata,
        is_question: false,
    };
    if is_cancelled() {
        return Err("Voice call ended before task could be queued.".into());
    }
    // Write strictly through `MessageStore` anchored to the retained directory
    // FD; on post-publish sync errors reconcile by `voice_op_id` through
    // `MessageStore::find_inbox_receipt_in_pin` so a committed delegation is
    // never omitted from `delegated_log` (Round 68 P2-16, Round 79 P2-11,
    // Round 80 P3-1).
    match crate::channel::MessageStore::write_inbox_in_pin(&pinned, &msg) {
        Ok(written) => Ok((written, msg)),
        Err(err) => {
            if let Ok(Some(found)) = find_delegated_message_by_op_id_in_pin(&pinned, &op_id) {
                return Ok((found, msg));
            }
            Err(format!("Failed to queue task for chamber agent: {err}"))
        }
    }
}

fn add_chamber_todo(
    chamber_dir: &std::path::Path,
    dir_pin: Option<&crate::lifecycle::ChamberDirPin>,
    expected_generation: &str,
    text: &str,
    normalized_at: &str,
    ipc_timeout: Duration,
    is_cancelled: impl Fn() -> bool,
) -> anyhow::Result<(u32, bool)> {
    add_chamber_todo_with_op_id(
        chamber_dir,
        dir_pin,
        expected_generation,
        text,
        normalized_at,
        None,
        ipc_timeout,
        is_cancelled,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn add_chamber_todo_with_op_id(
    chamber_dir: &std::path::Path,
    dir_pin: Option<&crate::lifecycle::ChamberDirPin>,
    expected_generation: &str,
    text: &str,
    normalized_at: &str,
    op_id: Option<String>,
    ipc_timeout: Duration,
    is_cancelled: impl Fn() -> bool,
) -> anyhow::Result<(u32, bool)> {
    if is_cancelled() {
        anyhow::bail!("voice call ended before TODO was committed");
    }
    complete_interrupted_reset_for_voice_mutation(
        chamber_dir,
        dir_pin,
        "before checking pending reset for voice TODO",
        "add TODO",
        &is_cancelled,
    )?;
    let op_id = op_id.unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string());
    let target_dir = dir_pin.map(|p| p.canonical_path()).unwrap_or(chamber_dir);
    let verify_target_under_reset_lock = |stage: &str| {
        acquire_voice_chamber_reset_lock(
            chamber_dir,
            dir_pin,
            expected_generation,
            stage,
            "add TODO",
            &is_cancelled,
        )
    };

    let try_daemon_ipc = |pinned_instance_id: &str,
                          active_pin: &crate::lifecycle::ChamberDirPin|
     -> anyhow::Result<Option<(u32, bool)>> {
        if is_cancelled() {
            anyhow::bail!("voice call ended before TODO was committed");
        }
        active_pin.verify("before daemon IPC for voice TODO")?;
        let deadline = std::time::Instant::now() + ipc_timeout;
        let req = crate::socket::Request::TodoAdd {
            text: text.to_string(),
            at: normalized_at.to_string(),
            op_id: Some(op_id.clone()),
        };
        match crate::socket::send_mutating_request_with_deadline(
            active_pin.canonical_path(),
            &req,
            Some(pinned_instance_id),
            deadline,
            &is_cancelled,
        ) {
            Ok(resp) if resp.ok => {
                let id = parse_added_todo_id(&resp.message).unwrap_or_else(|| {
                    crate::todo::TodoFile::find_by_op_id_in_pin(active_pin, &op_id)
                        .ok()
                        .flatten()
                        .map(|i| i.id)
                        .unwrap_or(0)
                });
                Ok(Some((id, true)))
            }
            Ok(resp) => anyhow::bail!("{}", resp.message),
            Err(err) if err.to_string().contains("Cannot connect to daemon socket") => Ok(None),
            Err(err) => {
                // Reconcile ambiguous post-write IPC errors (response timeout,
                // dropped reply, etc.) by `op_id` strictly through `active_pin`.
                // Preserve receipt inspection errors separately from verified
                // absence so an unreadable `todo.json` / generation check after
                // a successful `Ping` barrier NEVER claims the daemon confirmed
                // no commit (Round 79 P2-11, Round 80 P2-10, Round 81 P2-11).
                let check_receipt = || -> TodoReceiptLookup {
                    if let Err(pin_err) = active_pin.verify("reconciling ambiguous voice TODO IPC")
                    {
                        return TodoReceiptLookup::InspectionFailed(pin_err);
                    }
                    match crate::lifecycle::chamber_generation_checked(active_pin.canonical_path())
                    {
                        Ok(gen) if gen == expected_generation => {}
                        Ok(_) => {
                            return TodoReceiptLookup::InspectionFailed(anyhow::anyhow!(
                                "chamber generation changed during TODO reconciliation"
                            ));
                        }
                        Err(gen_err) => return TodoReceiptLookup::InspectionFailed(gen_err),
                    }
                    match crate::todo::TodoFile::find_by_op_id_in_pin(active_pin, &op_id) {
                        Ok(Some(found)) => TodoReceiptLookup::Found(found.id),
                        Ok(None) => TodoReceiptLookup::Absent,
                        Err(read_err) => TodoReceiptLookup::InspectionFailed(read_err),
                    }
                };
                if let TodoReceiptLookup::Found(found_id) = check_receipt() {
                    return Ok(Some((found_id, true)));
                }
                let post_write = err.chain().any(|c| {
                    c.downcast_ref::<crate::socket::AmbiguousAfterWriteError>()
                        .is_some()
                });
                if post_write {
                    let barrier_deadline = std::time::Instant::now() + Duration::from_secs(3);
                    let barrier_res = crate::socket::send_request_with_deadline(
                        active_pin.canonical_path(),
                        &crate::socket::Request::Ping,
                        Some(pinned_instance_id),
                        barrier_deadline,
                        || false,
                    );
                    match check_receipt() {
                        TodoReceiptLookup::Found(found_id) => return Ok(Some((found_id, true))),
                        TodoReceiptLookup::InspectionFailed(insp_err) => {
                            return Err(err.context(format!(
                                "TODO commit outcome unresolved (receipt inspection failed after daemon barrier: {insp_err:#})"
                            )));
                        }
                        TodoReceiptLookup::Absent => match barrier_res {
                            Ok(resp) if resp.ok => {
                                // Absence of `op_id` in `todo.json` cannot prove
                                // historical non-commit because a committed TODO
                                // may have been removed before inspection
                                // (Round 82 P2-14).
                                return Err(err.context(
                                    "TODO commit outcome unresolved (no matching receipt found after daemon Ping barrier; \
                                     the TODO either did not commit or was already removed — check TODOs before retrying)",
                                ));
                            }
                            Ok(resp) => {
                                return Err(err.context(format!(
                                    "TODO commit outcome unresolved (daemon barrier returned: {})",
                                    resp.message
                                )));
                            }
                            Err(barrier_err) => {
                                return Err(err.context(format!(
                                    "TODO commit outcome unresolved (daemon barrier failed: {barrier_err:#})"
                                )));
                            }
                        },
                    }
                }
                Err(err)
            }
        }
    };

    let (instance_id, initial_pin) = {
        let (_reset_lock, active_pin) = verify_target_under_reset_lock("before adding voice TODO")?;
        let inst = crate::lifecycle::load_state_from_pinned_dir(&active_pin)
            .context("failed to read chamber daemon state (timer.json) before adding voice TODO")?
            .and_then(|s| s.instance_id);
        (inst, active_pin)
    };
    if let Some(ref pinned_instance_id) = instance_id {
        if let Some(res) = try_daemon_ipc(pinned_instance_id, &initial_pin)? {
            return Ok(res);
        }
    }

    let daemon_lock_path = crate::lifecycle::daemon_lock_path(target_dir);
    let _daemon_lock = match crate::persistence::FileLock::try_lock_exclusive_in_existing_dir(
        target_dir,
        &daemon_lock_path,
    ) {
        Ok(Some(lock)) => lock,
        Ok(None) => {
            let (retry_inst, retry_pin) = {
                let (_reset_lock, active_pin) =
                    verify_target_under_reset_lock("rechecking live daemon for voice TODO")?;
                let inst = crate::lifecycle::load_state_from_pinned_dir(&active_pin)
                    .context("failed to read chamber daemon state while daemon lock is held")?
                    .and_then(|s| s.instance_id);
                (inst, active_pin)
            };
            if let Some(ref inst) = retry_inst {
                if let Some(res) = try_daemon_ipc(inst, &retry_pin)? {
                    return Ok(res);
                }
            }
            anyhow::bail!(
                "chamber daemon is running or starting (holds {}); refusing to bypass daemon IPC for TODO write",
                daemon_lock_path.display()
            );
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            anyhow::bail!(
                "chamber {} disappeared while acquiring daemon lock for voice TODO",
                target_dir.display()
            );
        }
        Err(e) => {
            return Err(e).with_context(|| {
                format!(
                    "failed to acquire chamber daemon lock {} for voice TODO",
                    daemon_lock_path.display()
                )
            });
        }
    };

    // Daemon is proven stopped (`_daemon_lock` held): finish any interrupted
    // reset BEFORE writing a new offline TODO (Round 80 P1-2), then persist
    // directly via descriptor-anchored CAS (`TodoFile::add_in_pin`) under the
    // bounded non-creating reset lock (Round 79 P2-12).
    if let Some(pin) = dir_pin {
        let _ = crate::lifecycle::complete_interrupted_reset_holding_daemon_lock_cancellable(
            pin,
            VOICE_MUTATION_LOCK_TIMEOUT,
            &is_cancelled,
        )?;
    } else if let Ok(pin) = crate::lifecycle::ChamberDirPin::capture(target_dir) {
        let _ = crate::lifecycle::complete_interrupted_reset_holding_daemon_lock_cancellable(
            &pin,
            VOICE_MUTATION_LOCK_TIMEOUT,
            &is_cancelled,
        )?;
    }
    let (_reset_lock, active_pin) =
        verify_target_under_reset_lock("under reset lock adding voice TODO")?;
    if is_cancelled() {
        anyhow::bail!("voice call ended before TODO was committed");
    }
    match crate::todo::TodoFile::add_in_pin(
        &active_pin,
        text.to_string(),
        normalized_at.to_string(),
        Some(op_id.clone()),
    ) {
        Ok(id) => Ok((id, false)),
        Err(err) => {
            // ONLY reconcile by `op_id` on `PostRenameSyncError` (where CAS
            // verified our prior snapshot and only post-rename `sync_dir`
            // failed). NEVER accept our staged `op_id` on
            // `CasExchangeUndoError`, where a displaced concurrent TODO edit
            // may be stranded in the recovery file (Round 80 P2-8).
            let is_post_rename_sync = err.chain().any(|c| {
                c.downcast_ref::<crate::lifecycle::PostRenameSyncError>()
                    .is_some()
            });
            if is_post_rename_sync {
                if let Ok(Some(found)) =
                    crate::todo::TodoFile::find_by_op_id_in_pin(&active_pin, &op_id)
                {
                    return Ok((found.id, false));
                }
            }
            Err(err)
        }
    }
}

fn parse_added_todo_id(message: &str) -> Option<u32> {
    let idx = message.find('#')?;
    let digits: String = message[idx + 1..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse().ok()
}
