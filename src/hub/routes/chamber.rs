//! Per-chamber HTTP handlers. All functions take `dir: &Path` so they can be
//! reused across chambers — nothing here is tied to a single global project.

use std::path::Path;
use std::sync::Arc;

use axum::{
    extract::{Path as AxumPath, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Json, Response},
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::channel::store::MessageStore;
use crate::hub::state::{AppState, SseEvent};

/// Build the JSON status payload for a single chamber.
pub fn status_json(dir: &Path) -> Value {
    let status = crate::chamber_status::status(dir);

    json!({
        "running": status.running,
        "agent_running": status.agent_running,
        "session": status.session,
        "agent": status.agent,
        "config_agent": status.config_agent,
        "log_tail": status.log_tail,
        "daily_digests": status.daily_digests,
        "next_wake": status.next_wake,
        "notes_content": status.notes_content,
        "notes_html": status.notes_html,
        "plan_content": status.plan_content,
        "plan_html": status.plan_html,
        // `config_content` (the raw cryo.toml, which may hold an API key) is
        // deliberately never serialized. The masked `settings_rows` (env key
        // names only) plus `has_config` carry everything the UI needs.
        "has_config": status.has_config,
        "settings_rows": status.settings_rows,
        "project_dirs": status.project_dirs,
        "task": status.task,
        "session_summary": status.session_summary,
        "completed": status.completed,
        "completion_summary": status.completion_summary,
    })
}

/// Build the JSON TODO list for a chamber. Items are returned in file order
/// (i.e. insertion order). Missing `todo.json` and parse errors both yield `[]`.
pub fn todos_json(dir: &Path) -> Value {
    serde_json::to_value(crate::chamber_status::todos(dir))
        .unwrap_or_else(|_| Value::Array(Vec::new()))
}

/// Build the list of all messages (archive + inbox + outbox) for a chamber.
pub fn messages_json(dir: &Path) -> Value {
    serde_json::to_value(crate::chamber_status::messages(dir))
        .unwrap_or_else(|_| Value::Array(Vec::new()))
}

pub async fn get_status(
    State(app): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, StatusCode> {
    let (path, _) = app.resolve(&id).ok_or(StatusCode::NOT_FOUND)?;
    let workspace = app.workspace_dir.clone();
    tokio::task::spawn_blocking(move || {
        let mut value = status_json(&path);
        if let Some(obj) = value.as_object_mut() {
            obj.insert(
                "managed_by_hub".into(),
                Value::Bool(crate::hub::lifecycle::is_hub_managed_dir(&workspace, &path)),
            );
        }
        Json(value)
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

/// HTTP wrapper around [`get_status`] with `ETag` / `304 Not Modified` support
/// so unchanged status polls skip resending `plan_html`/`notes_html`/`log_tail`.
pub async fn get_status_http(
    state: State<Arc<AppState>>,
    id: AxumPath<String>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    let Json(value) = get_status(state, id).await?;
    Ok(crate::hub::routes::json_with_etag(&value, &headers))
}

#[derive(Deserialize)]
pub struct MessageQuery {
    limit: Option<usize>,
    before: Option<String>,
}

pub async fn get_messages(
    State(app): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
    role: Option<axum::Extension<crate::hub::tokens::Role>>,
    axum::extract::Query(query): axum::extract::Query<MessageQuery>,
) -> Result<Json<Value>, StatusCode> {
    let (path, _) = app.resolve(&id).ok_or(StatusCode::NOT_FOUND)?;
    if query.limit.is_some_and(|n| !(1..=100).contains(&n))
        || query.before.as_ref().is_some_and(|value| value.len() > 512)
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let is_guest = matches!(
        role,
        Some(axum::Extension(crate::hub::tokens::Role::Invite { .. }))
    );
    tokio::task::spawn_blocking(move || {
        if let Some(limit) = query.limit {
            let mut page =
                crate::chamber_status::message_page(&path, query.before.as_deref(), limit)
                    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
            if is_guest {
                // Owner-only outbound call requests (and their private briefs /
                // request IDs) must never be exposed to invited visitors.
                page.messages
                    .retain(|m| m.kind.as_deref() != Some("call_request"));
            }
            serde_json::to_value(page)
                .map(Json)
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
        } else {
            let mut msgs = crate::chamber_status::messages(&path);
            if is_guest {
                msgs.retain(|m| m.kind.as_deref() != Some("call_request"));
            }
            serde_json::to_value(msgs)
                .map(Json)
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
        }
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
}

pub async fn get_todos(
    State(app): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, StatusCode> {
    let (path, _) = app.resolve(&id).ok_or(StatusCode::NOT_FOUND)?;
    Ok(Json(todos_json(&path)))
}

#[derive(Deserialize)]
pub struct SendRequest {
    body: String,
    from: Option<String>,
    subject: Option<String>,
}

/// Send a message into a chamber's inbox.
///
/// In public mode the sender identity is the server's to decide, never the
/// browser's: an invite is attributed to its own name, and the owner to the
/// configured `owner_name` (default `human`). A client-supplied `from` is
/// ignored in both cases, so nobody can sign a message as somebody else.
///
/// Open (loopback) mode has no role layer at all — the local user already has
/// shell access to the chamber — so there `from` is still honored.
///
/// Answers `{"ok":true,"id":<mailbox id>}` — the id the messages list and the
/// SSE `message` frame use for the same file, so the client can reconcile an
/// optimistic bubble on it. A write failure is a `500 {"error"}`: the client
/// treats non-2xx as failure and shows the server's text, so a `200 ok:false`
/// would be a lie it has to special-case.
///
/// Argument order matters: axum requires the `Json` body extractor last.
pub async fn post_send(
    State(app): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
    role: Option<axum::Extension<crate::hub::tokens::Role>>,
    owner_name: Option<axum::Extension<crate::hub::config::OwnerName>>,
    Json(req): Json<SendRequest>,
) -> Response {
    let Some((path, entry)) = app.resolve(&id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if let Some(throttled) = app.write_limiter.refuse(role.as_ref().map(|e| &e.0)) {
        return throttled;
    }
    let from = match role {
        Some(axum::Extension(crate::hub::tokens::Role::Invite { name, .. })) => name,
        Some(axum::Extension(crate::hub::tokens::Role::Owner)) => owner_name
            .map(|axum::Extension(crate::hub::config::OwnerName(name))| name)
            .unwrap_or_else(|| "human".into()),
        None => req.from.unwrap_or_else(|| "human".into()),
    };
    if req.body.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "Add text or an attachment"})),
        )
            .into_response();
    }
    let store = MessageStore::new(path.clone());
    let msg = crate::message::Message {
        from,
        subject: req.subject.unwrap_or_default(),
        body: req.body,
        timestamp: chrono::Local::now().naive_local(),
        metadata: std::collections::BTreeMap::new(),
        is_question: false,
    };
    match store.send_in(&msg) {
        Ok(written) => {
            let id = crate::chamber_status::message_id_for_path("inbox", &written);
            let _ = app.tx.send(SseEvent::NewMessage {
                id: id.clone(),
                chamber_id: entry.id,
                direction: "inbox".into(),
                from: msg.from.clone(),
                subject: msg.subject.clone(),
                body: msg.body.clone(),
                timestamp: msg.timestamp.format("%Y-%m-%dT%H:%M:%S").to_string(),
                is_question: msg.is_question,
                thread_id: None,
                shared_from: None,
                kind: None,
                call_meta: None,
                call_request: None,
            });
            (StatusCode::OK, Json(json!({"ok": true, "id": id}))).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": format!("Failed: {e}")})),
        )
            .into_response(),
    }
}

/// Cap on a plan written through the API. `plan.md` is the chamber's brief, not
/// a document store; a megabyte is far past any brief an agent can act on, and
/// the router's own body limit is sized for 25 MB attachments, so without this
/// the plan editor would inherit the attachment cap.
pub const MAX_PLAN_BYTES: usize = 1024 * 1024;

#[derive(Deserialize)]
pub struct PlanRequest {
    content: String,
}

/// Replace a chamber's `plan.md`.
///
/// Owner-only. Unlike the agent setting, this needs no restart and no daemon
/// involvement: the agent is told to read `plan.md` at the top of every
/// session, so the next wake sees the new brief.
///
/// Last write wins. The chamber's own agent can rewrite `plan.md` between the
/// editor loading it and the operator saving — there is no revision token,
/// because the agent is instructed to keep its running state in `NOTES.md` and
/// the operator is the one who owns the plan.
pub async fn post_plan(
    State(app): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<PlanRequest>,
) -> Response {
    let Some((path, _entry)) = app.resolve(&id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if req.content.len() > MAX_PLAN_BYTES {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({
                "error": format!(
                    "plan is {} bytes; the limit is {MAX_PLAN_BYTES}",
                    req.content.len()
                )
            })),
        )
            .into_response();
    }
    // Written with a trailing newline: `plan.md` is a text file every other
    // writer (the `cryo init` template, an editor on the host) ends with one,
    // and a textarea does not.
    let mut content = req.content.replace("\r\n", "\n");
    if !content.is_empty() && !content.ends_with('\n') {
        content.push('\n');
    }
    let plan_path = path.join("plan.md");
    let content_bytes = content.len();
    let write_res =
        tokio::task::spawn_blocking(move || crate::persistence::write_durable(&plan_path, content))
            .await;
    match write_res {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("could not write plan.md: {error}") })),
            )
                .into_response();
        }
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("plan write task failed: {error}") })),
            )
                .into_response();
        }
    }
    app.refresh();
    (StatusCode::OK, Json(json!({ "bytes": content_bytes }))).into_response()
}

#[derive(Deserialize)]
pub struct AgentRequest {
    agent: String,
}

/// Set one chamber's `agent` command in its own `cryo.toml`.
///
/// Owner-only, like every other write to a chamber's working state. The command
/// is checked for parseability and availability before it is persisted, so the
/// Console cannot save a runner this host cannot launch.
///
/// Answers `{agent, restart_required, override_active}`. The daemon reads
/// `cryo.toml` once when it starts, so a chamber that is already running keeps
/// its old runner until it is restarted — the response says so rather than
/// restarting a live session out from under a working agent. `override_active`
/// is the case a restart would *not* fix: `cryo start --agent` parked an
/// override in `timer.json`, and `apply_overrides` makes the daemon ignore
/// `cryo.toml`'s `agent` for as long as it is there. Writing the file is still
/// the right thing to do — it is where the override is eventually dropped back
/// to — but the caller has to be told it is not what runs tonight.
pub async fn post_agent(
    State(app): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<AgentRequest>,
) -> Response {
    let Some((path, _entry)) = app.resolve(&id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let agent = req.agent.trim();
    if agent.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "agent command is empty" })),
        )
            .into_response();
    }
    // `{error:#}` preserves the shell parser's specific reason (for example an
    // unbalanced quote) as well as the missing-executable preflight.
    if let Err(error) = crate::hub::lifecycle::validate_agent_command(agent) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("invalid agent command: {error:#}") })),
        )
            .into_response();
    }

    let agent_owned = agent.to_string();
    let cfg_dir = path.clone();
    let updated = tokio::task::spawn_blocking(move || -> anyhow::Result<(String, bool, bool)> {
        let _lock = crate::persistence::FileLock::lock_exclusive(
            &cfg_dir.join(".cryo").join(".config.lock"),
        )?;
        let config_path = crate::config::config_path(&cfg_dir);
        let mut config = crate::config::load_config(&config_path)?.unwrap_or_default();
        let state = crate::state::load_state(&crate::state::state_path(&cfg_dir))
            .ok()
            .flatten();
        let restart_required = state.as_ref().is_some_and(crate::state::is_locked);
        let override_active = state.as_ref().is_some_and(|st| st.agent_override.is_some());
        if config.agent != agent_owned {
            config.agent = agent_owned;
            crate::config::save_config(&config_path, &config)?;
        }
        Ok((config.agent, restart_required, override_active))
    })
    .await;
    let (saved_agent, restart_required, override_active) = match updated {
        Ok(Ok(res)) => res,
        Ok(Err(error)) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("could not update cryo.toml: {error:#}") })),
            )
                .into_response();
        }
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("config update task failed: {error}") })),
            )
                .into_response();
        }
    };
    app.refresh();
    (
        StatusCode::OK,
        Json(json!({
            "agent": saved_agent,
            "restart_required": restart_required,
            "override_active": override_active,
        })),
    )
        .into_response()
}

#[derive(Deserialize)]
pub struct ProjectDirsRequest {
    project_dirs: Vec<String>,
}

/// Set the external project directories attached to a chamber in `cryo.toml`.
///
/// Owner-only. Each path must be absolute and point to an existing directory on
/// the hub host; paths are trimmed and deduplicated in order. Takes effect
/// immediately for new voice calls and on the next daemon wake without needing
/// a daemon restart.
pub async fn post_project_dirs(
    State(app): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<ProjectDirsRequest>,
) -> Response {
    let Some((path, _entry)) = app.resolve(&id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut dirs = Vec::new();
    for raw in req.project_dirs {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let p = std::path::PathBuf::from(trimmed);
        if !p.is_absolute() {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": format!("project directory must be an absolute path: {trimmed}") })),
            )
                .into_response();
        }
        if !p.is_dir() {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": format!("project directory does not exist: {trimmed}") })),
            )
                .into_response();
        }
        if !dirs.contains(&p) {
            dirs.push(p);
        }
    }
    let cfg_dir = path.clone();
    let dirs_to_save = dirs.clone();
    let saved = tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        let _lock = crate::persistence::FileLock::lock_exclusive(
            &cfg_dir.join(".cryo").join(".config.lock"),
        )?;
        let config_path = crate::config::config_path(&cfg_dir);
        let mut config = crate::config::load_config(&config_path)?.unwrap_or_default();
        config.project_dirs = dirs_to_save;
        crate::config::save_config(&config_path, &config)?;
        Ok(())
    })
    .await;
    match saved {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("could not update cryo.toml: {error:#}") })),
            )
                .into_response();
        }
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("config update task failed: {error}") })),
            )
                .into_response();
        }
    }
    app.refresh();
    let project_dirs: Vec<String> = dirs.iter().map(|p| p.display().to_string()).collect();
    (
        StatusCode::OK,
        Json(json!({ "project_dirs": project_dirs })),
    )
        .into_response()
}

pub async fn post_start(
    State(app): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, StatusCode> {
    let (path, entry) = app.resolve(&id).ok_or(StatusCode::NOT_FOUND)?;
    if entry.archived {
        return Ok(Json(json!({
            "ok": false,
            "message": "Unarchive the chamber before launching it",
        })));
    }
    let result = run_blocking_lifecycle(app, path, crate::hub::lifecycle::start_chamber).await;
    Ok(Json(lifecycle_status_json(result, "Started")))
}

pub async fn post_stop(
    State(app): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, StatusCode> {
    let (path, _entry) = app.resolve(&id).ok_or(StatusCode::NOT_FOUND)?;
    let result = run_blocking_lifecycle(app, path, crate::hub::lifecycle::stop_chamber).await;
    Ok(Json(lifecycle_status_json(result, "Stopped")))
}

pub async fn post_restart(
    State(app): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, StatusCode> {
    let (path, entry) = app.resolve(&id).ok_or(StatusCode::NOT_FOUND)?;
    if entry.archived {
        return Ok(Json(json!({
            "ok": false,
            "message": "Unarchive the chamber before launching it",
        })));
    }
    let result = run_blocking_lifecycle(app, path, crate::hub::lifecycle::restart_chamber).await;
    Ok(Json(lifecycle_status_json(result, "Restarted")))
}

pub async fn post_reset(
    State(app): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, StatusCode> {
    let (path, _entry) = app.resolve(&id).ok_or(StatusCode::NOT_FOUND)?;
    // Drop before reset AND again immediately after `reset_chamber` completes,
    // before `app.refresh()`, so a concurrent refresh during reset cannot leave
    // the watcher tied to the archived `messages/` directory.
    app.watchers.drop_watcher(&path);
    let reset_path = path.clone();
    let result =
        tokio::task::spawn_blocking(move || crate::hub::lifecycle::reset_chamber(&reset_path))
            .await;
    app.watchers.drop_watcher(&path);
    app.refresh();
    let result = match result {
        Ok(r) => r,
        Err(e) => Err(anyhow::anyhow!("Lifecycle task failed: {e}")),
    };
    match result {
        Ok(archive) => Ok(Json(json!({
            "ok": true,
            "message": format!("Reset: logs archived to {}", archive.display()),
            "archive": archive.display().to_string(),
        }))),
        Err(e) => Ok(Json(json!({"ok": false, "message": e.to_string()}))),
    }
}

pub async fn post_archive(
    State(app): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, StatusCode> {
    let (path, _entry) = app.resolve(&id).ok_or(StatusCode::NOT_FOUND)?;
    let result = run_blocking_lifecycle(app, path, crate::hub::lifecycle::archive_chamber).await;
    Ok(Json(lifecycle_status_json(result, "Archived")))
}

pub async fn post_unarchive(
    State(app): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, StatusCode> {
    let (path, _entry) = app.resolve(&id).ok_or(StatusCode::NOT_FOUND)?;
    let result = run_blocking_lifecycle(app, path, crate::hub::lifecycle::unarchive_chamber).await;
    Ok(Json(lifecycle_status_json(result, "Unarchived")))
}

pub async fn post_delete(
    State(app): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, StatusCode> {
    let (path, _entry) = app.resolve(&id).ok_or(StatusCode::NOT_FOUND)?;
    app.watchers.drop_watcher(&path);
    let workspace = app.workspace_dir.clone();
    let delete_path = path.clone();
    let result = tokio::task::spawn_blocking(move || {
        crate::hub::lifecycle::delete_chamber(&workspace, &delete_path)
    })
    .await;
    app.watchers.drop_watcher(&path);
    app.refresh();
    let result = match result {
        Ok(r) => r,
        Err(e) => Err(anyhow::anyhow!("Lifecycle task failed: {e}")),
    };
    match result {
        Ok(outcome) => {
            let message = if outcome.deleted_files {
                "Deleted chamber"
            } else {
                "Removed from Cryohub (files on disk were kept)"
            };
            Ok(Json(json!({
                "ok": true,
                "message": message,
                "deleted_files": outcome.deleted_files,
            })))
        }
        Err(e) => Ok(Json(json!({"ok": false, "message": e.to_string()}))),
    }
}

fn lifecycle_status_json(result: anyhow::Result<()>, success_message: &str) -> Value {
    match result {
        Ok(()) => json!({"ok": true, "message": success_message}),
        Err(e) => json!({"ok": false, "message": e.to_string()}),
    }
}

async fn run_blocking_lifecycle<F, T>(
    app: Arc<AppState>,
    path: std::path::PathBuf,
    action: F,
) -> anyhow::Result<T>
where
    F: FnOnce(&std::path::Path) -> anyhow::Result<T> + Send + 'static,
    T: Send + 'static,
{
    let result = tokio::task::spawn_blocking(move || action(&path)).await;
    app.refresh();
    match result {
        Ok(result) => result,
        Err(e) => Err(anyhow::anyhow!("Lifecycle task failed: {e}")),
    }
}

#[cfg(test)]
#[path = "../../unit_tests/hub/routes/chamber.rs"]
mod tests;
