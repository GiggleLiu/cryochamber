//! Per-chamber HTTP handlers. All functions take `dir: &Path` so they can be
//! reused across chambers — nothing here is tied to a single global project.

use std::path::Path;
use std::sync::Arc;

use axum::{
    extract::{FromRequestParts, Path as AxumPath, State},
    http::{request::Parts, HeaderMap, StatusCode},
    response::{IntoResponse, Json, Response},
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::hub::state::{AppState, SseEvent};

/// Chamber target captured from request parts BEFORE reading request bodies or
/// awaiting concurrency permits, retaining the open directory pin(s) and
/// generation recorded at discovery so mutations never fall back to pathname
/// capture or adopt an inode-reused replacement (Round 80 P1-1, P2-1, P2-2).
pub(crate) struct CapturedChamberTarget {
    pub path: std::path::PathBuf,
    pub entry: crate::hub::discovery::ChamberEntry,
    pub dir_pin: crate::lifecycle::ChamberDirPin,
    pub workspace_pin: Option<crate::lifecycle::ChamberDirPin>,
    pub generation: String,
}

impl CapturedChamberTarget {
    pub(crate) fn resolve(app: &AppState, id: &str) -> Result<Self, StatusCode> {
        let (path, entry) = app.resolve(id).ok_or(StatusCode::NOT_FOUND)?;
        let dir_pin = entry.dir_pin.clone().ok_or(StatusCode::CONFLICT)?;
        let generation = entry.generation.clone().ok_or(StatusCode::CONFLICT)?;
        let workspace_pin = entry.workspace_pin.clone();
        Ok(Self {
            path,
            entry,
            dir_pin,
            workspace_pin,
            generation,
        })
    }
}

impl FromRequestParts<Arc<AppState>> for CapturedChamberTarget {
    type Rejection = StatusCode;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        let AxumPath(id) = AxumPath::<String>::from_request_parts(parts, state)
            .await
            .map_err(|_| StatusCode::BAD_REQUEST)?;
        Self::resolve(state, &id)
    }
}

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
pub(crate) async fn post_send_http(
    State(app): State<Arc<AppState>>,
    target: CapturedChamberTarget,
    role: Option<axum::Extension<crate::hub::tokens::Role>>,
    owner_name: Option<axum::Extension<crate::hub::config::OwnerName>>,
    Json(req): Json<SendRequest>,
) -> Response {
    post_send_with_target(app, target, role, owner_name, req).await
}

pub async fn post_send(
    State(app): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
    role: Option<axum::Extension<crate::hub::tokens::Role>>,
    owner_name: Option<axum::Extension<crate::hub::config::OwnerName>>,
    Json(req): Json<SendRequest>,
) -> Response {
    let target = match CapturedChamberTarget::resolve(&app, &id) {
        Ok(target) => target,
        Err(status) => return status.into_response(),
    };
    post_send_with_target(app, target, role, owner_name, req).await
}

async fn post_send_with_target(
    app: Arc<AppState>,
    target: CapturedChamberTarget,
    role: Option<axum::Extension<crate::hub::tokens::Role>>,
    owner_name: Option<axum::Extension<crate::hub::config::OwnerName>>,
    req: SendRequest,
) -> Response {
    let entry = target.entry;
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
    let msg = crate::message::Message {
        from,
        subject: req.subject.unwrap_or_default(),
        body: req.body,
        timestamp: chrono::Local::now().naive_local(),
        metadata: std::collections::BTreeMap::new(),
        is_question: false,
    };
    // Use the open directory pin and generation captured at discovery (before
    // HTTP body collection), serialize via non-creating reset lock, require a
    // live regular `cryo.toml`, and publish strictly through `MessageStore`
    // anchored to the retained descriptor (Round 80 P1-1, P2-1).
    let dir_pin = target.dir_pin;
    let expected_gen = target.generation;
    let write_msg = msg.clone();
    let send_res = tokio::task::spawn_blocking(
        move || -> Result<std::path::PathBuf, (StatusCode, String)> {
            let guard = crate::lifecycle::PinnedChamberWriteGuard::acquire_from_pin(
                &dir_pin,
                &expected_gen,
            )
            .map_err(|e| match e {
                crate::lifecycle::PinnedChamberWriteError::Conflict(msg) => {
                    (StatusCode::CONFLICT, msg)
                }
                crate::lifecycle::PinnedChamberWriteError::Internal(err) => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("Failed: {err:#}"),
                ),
            })?;
            let written =
                crate::channel::MessageStore::write_inbox_in_pin(&guard.dir_pin, &write_msg)
                    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("Failed: {e:#}")))?;
            guard
                .verify_after("after posting inbox message")
                .map_err(|e| match e {
                    crate::lifecycle::PinnedChamberWriteError::Conflict(msg) => {
                        (StatusCode::CONFLICT, msg)
                    }
                    crate::lifecycle::PinnedChamberWriteError::Internal(err) => (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        format!("Failed: {err:#}"),
                    ),
                })?;
            Ok(written)
        },
    )
    .await;
    match send_res {
        Ok(Ok(written)) => {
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
        Ok(Err((status, err))) => (status, Json(json!({"error": err}))).into_response(),
        Err(join_err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": format!("Failed: {join_err}")})),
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
pub(crate) async fn post_plan_http(
    State(app): State<Arc<AppState>>,
    target: CapturedChamberTarget,
    Json(req): Json<PlanRequest>,
) -> Response {
    post_plan_with_target(app, target, req).await
}

pub async fn post_plan(
    State(app): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<PlanRequest>,
) -> Response {
    let target = match CapturedChamberTarget::resolve(&app, &id) {
        Ok(target) => target,
        Err(status) => return status.into_response(),
    };
    post_plan_with_target(app, target, req).await
}

async fn post_plan_with_target(
    app: Arc<AppState>,
    target: CapturedChamberTarget,
    req: PlanRequest,
) -> Response {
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
    let content_bytes = content.len();
    let dir_pin = target.dir_pin;
    let expected_gen = target.generation;
    let write_res = tokio::task::spawn_blocking(
        move || -> Result<(), crate::lifecycle::PinnedChamberWriteError> {
            let guard = crate::lifecycle::PinnedChamberWriteGuard::acquire_from_pin(
                &dir_pin,
                &expected_gen,
            )?;
            guard
                .dir_pin
                .write_child_file_atomic_with_id("plan.md", content.as_bytes(), 0o644)
                .map_err(crate::lifecycle::PinnedChamberWriteError::Internal)?;
            guard.verify_after("after writing plan.md")?;
            Ok(())
        },
    )
    .await;
    match write_res {
        Ok(Ok(())) => {}
        Ok(Err(crate::lifecycle::PinnedChamberWriteError::Conflict(msg))) => {
            return (StatusCode::CONFLICT, Json(json!({ "error": msg }))).into_response();
        }
        Ok(Err(crate::lifecycle::PinnedChamberWriteError::Internal(error))) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("could not write plan.md: {error:#}") })),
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
    app.refresh_async().await;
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
pub(crate) async fn post_agent_http(
    State(app): State<Arc<AppState>>,
    target: CapturedChamberTarget,
    Json(req): Json<AgentRequest>,
) -> Response {
    post_agent_with_target(app, target, req).await
}

pub async fn post_agent(
    State(app): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<AgentRequest>,
) -> Response {
    let target = match CapturedChamberTarget::resolve(&app, &id) {
        Ok(target) => target,
        Err(status) => return status.into_response(),
    };
    post_agent_with_target(app, target, req).await
}

/// Shared pinned, lock-serialized `cryo.toml` CAS mutation helper used by both
/// `post_agent` and `post_project_dirs` so lock ordering (`.reset.lock ->
/// .config.lock`), interrupted CAS recovery, error mapping, and post-write
/// verification stay in one place (Round 81 Section 6 DRY).
fn update_chamber_config_in_pin<T>(
    dir_pin: &crate::lifecycle::ChamberDirPin,
    expected_gen: &str,
    stage: &str,
    mutate: impl FnOnce(&crate::lifecycle::ChamberDirPin, &mut crate::config::CryoConfig) -> (bool, T),
) -> Result<T, crate::lifecycle::PinnedChamberWriteError> {
    let guard = crate::lifecycle::PinnedChamberWriteGuard::acquire_from_pin(dir_pin, expected_gen)?;
    let chamber = guard.dir_pin.canonical_path();
    let _cfg_lock = crate::persistence::FileLock::lock_exclusive_in_existing_dir_distinct_from(
        chamber,
        &chamber.join(".cryo").join(".config.lock"),
        guard.reset_lock(),
    )
    .map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            crate::lifecycle::PinnedChamberWriteError::Conflict("Chamber was deleted.".to_string())
        } else {
            crate::lifecycle::PinnedChamberWriteError::Internal(e.into())
        }
    })?;
    // Verify `.config.lock` belongs to `guard.dir_pin` before recovering or
    // mutating `cryo.toml` through the retained descriptor (Round 86 P2-15).
    if !crate::lifecycle::verify_cryo_lock_matches_pin(
        &guard.dir_pin,
        &_cfg_lock,
        ".config.lock",
        "under config lock before updating chamber config",
    )
    .map_err(crate::lifecycle::PinnedChamberWriteError::Internal)?
    {
        return Err(crate::lifecycle::PinnedChamberWriteError::Conflict(
            "Chamber directory changed before config update.".to_string(),
        ));
    }
    let _ = guard
        .dir_pin
        .recover_interrupted_cas_in_pin("cryo.toml")
        .map_err(crate::lifecycle::PinnedChamberWriteError::Internal)?;
    let Some((mut config, raw_bytes, file_id, mode)) =
        crate::config::load_config_in_pin(&guard.dir_pin)
            .map_err(crate::lifecycle::PinnedChamberWriteError::Internal)?
    else {
        return Err(crate::lifecycle::PinnedChamberWriteError::Conflict(
            "Chamber cryo.toml no longer exists.".to_string(),
        ));
    };
    let (changed, output) = mutate(&guard.dir_pin, &mut config);
    if changed {
        let saved = crate::config::save_config_in_pin(
            &guard.dir_pin,
            &config,
            Some((file_id, raw_bytes.as_slice())),
            mode,
        )
        .map_err(crate::lifecycle::PinnedChamberWriteError::Internal)?;
        if !saved {
            return Err(crate::lifecycle::PinnedChamberWriteError::Conflict(
                "cryo.toml changed concurrently; retry the update.".to_string(),
            ));
        }
    }
    guard.verify_after(stage)?;
    Ok(output)
}

async fn post_agent_with_target(
    app: Arc<AppState>,
    target: CapturedChamberTarget,
    req: AgentRequest,
) -> Response {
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
    if let Err(error) = crate::hub::lifecycle::validate_agent_command_in_dir(&target.path, agent) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("invalid agent command: {error:#}") })),
        )
            .into_response();
    }

    let agent_owned = agent.to_string();
    let dir_pin = target.dir_pin;
    let expected_gen = target.generation;
    let updated = tokio::task::spawn_blocking(move || {
        update_chamber_config_in_pin(
            &dir_pin,
            &expected_gen,
            "after updating chamber agent in cryo.toml",
            |pin, config| {
                let state = crate::lifecycle::load_state_from_pinned_dir(pin)
                    .ok()
                    .flatten();
                let restart_required = state.as_ref().is_some_and(crate::state::is_locked);
                let override_active = state.as_ref().is_some_and(|st| st.agent_override.is_some());
                let changed = config.agent != agent_owned;
                if changed {
                    config.agent = agent_owned;
                }
                (
                    changed,
                    (config.agent.clone(), restart_required, override_active),
                )
            },
        )
    })
    .await;
    let (saved_agent, restart_required, override_active) = match updated {
        Ok(Ok(res)) => res,
        Ok(Err(crate::lifecycle::PinnedChamberWriteError::Conflict(msg))) => {
            return (StatusCode::CONFLICT, Json(json!({ "error": msg }))).into_response();
        }
        Ok(Err(crate::lifecycle::PinnedChamberWriteError::Internal(error))) => {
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
    app.refresh_async().await;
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
pub(crate) async fn post_project_dirs_http(
    State(app): State<Arc<AppState>>,
    target: CapturedChamberTarget,
    Json(req): Json<ProjectDirsRequest>,
) -> Response {
    post_project_dirs_with_target(app, target, req).await
}

pub async fn post_project_dirs(
    State(app): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<ProjectDirsRequest>,
) -> Response {
    let target = match CapturedChamberTarget::resolve(&app, &id) {
        Ok(target) => target,
        Err(status) => return status.into_response(),
    };
    post_project_dirs_with_target(app, target, req).await
}

async fn post_project_dirs_with_target(
    app: Arc<AppState>,
    target: CapturedChamberTarget,
    req: ProjectDirsRequest,
) -> Response {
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
    let dir_pin = target.dir_pin;
    let expected_gen = target.generation;
    let dirs_to_save = dirs.clone();
    let saved = tokio::task::spawn_blocking(move || {
        update_chamber_config_in_pin(
            &dir_pin,
            &expected_gen,
            "after updating project_dirs in cryo.toml",
            |_pin, config| {
                config.project_dirs = dirs_to_save;
                (true, ())
            },
        )
    })
    .await;
    match saved {
        Ok(Ok(())) => {}
        Ok(Err(crate::lifecycle::PinnedChamberWriteError::Conflict(msg))) => {
            return (StatusCode::CONFLICT, Json(json!({ "error": msg }))).into_response();
        }
        Ok(Err(crate::lifecycle::PinnedChamberWriteError::Internal(error))) => {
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
    app.refresh_async().await;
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
    let target = CapturedChamberTarget::resolve(&app, &id)?;
    if target.entry.archived {
        return Ok(Json(json!({
            "ok": false,
            "message": "Unarchive the chamber before launching it",
        })));
    }
    let expected_gen = target.generation;
    let require_existing = app.discovery_options.include_registry;
    let result = run_blocking_lifecycle_pinned(app, target.dir_pin, move |pin| {
        crate::hub::lifecycle::start_chamber_with_pin_checked(
            pin,
            Some(&expected_gen),
            require_existing,
        )
    })
    .await;
    Ok(Json(lifecycle_status_json(result, "Started")))
}

pub async fn post_stop(
    State(app): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, StatusCode> {
    let target = CapturedChamberTarget::resolve(&app, &id)?;
    let expected_gen = target.generation;
    let require_existing = app.discovery_options.include_registry;
    let result = run_blocking_lifecycle_pinned(app, target.dir_pin, move |pin| {
        crate::hub::lifecycle::stop_chamber_with_pin_checked(
            pin,
            Some(&expected_gen),
            require_existing,
        )
    })
    .await;
    Ok(Json(lifecycle_status_json(result, "Stopped")))
}

pub async fn post_restart(
    State(app): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, StatusCode> {
    let target = CapturedChamberTarget::resolve(&app, &id)?;
    if target.entry.archived {
        return Ok(Json(json!({
            "ok": false,
            "message": "Unarchive the chamber before launching it",
        })));
    }
    let expected_gen = target.generation;
    let require_existing = app.discovery_options.include_registry;
    let result = run_blocking_lifecycle_pinned(app, target.dir_pin, move |pin| {
        crate::hub::lifecycle::restart_chamber_with_pin_checked(
            pin,
            Some(&expected_gen),
            require_existing,
        )
    })
    .await;
    Ok(Json(lifecycle_status_json(result, "Restarted")))
}

pub async fn post_reset(
    State(app): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, StatusCode> {
    let target = CapturedChamberTarget::resolve(&app, &id)?;
    // Execute the full captured-pin verification -> suppression -> blocking
    // reset -> refresh -> watcher reconciliation lifecycle inside an
    // independently owned Tokio task using the open directory descriptor
    // retained at discovery so replacements (including after delete+recreate
    // inode reuse) can never be adopted and HTTP cancellation never drops
    // suppression mid-reset (Round 79 P1-1, P2-4, P2-13, Round 80 P1-1).
    let path = target.path;
    let dir_pin = target.dir_pin;
    let expected_gen = target.generation;
    let require_existing = app.discovery_options.include_registry;
    let op = tokio::spawn(async move {
        let verify_pin = dir_pin.clone();
        let verify_gen = expected_gen.clone();
        tokio::task::spawn_blocking(move || {
            verify_pin.verify("verifying captured chamber pin before reset")?;
            let live_gen =
                crate::lifecycle::chamber_generation_checked(verify_pin.canonical_path())?;
            if live_gen != verify_gen {
                anyhow::bail!("Chamber was already reset since discovery.");
            }
            crate::registry::verify_chamber_membership_with_pin(
                &verify_pin,
                require_existing,
                false,
            )?;
            Ok::<_, anyhow::Error>(())
        })
        .await
        .map_err(|e| anyhow::anyhow!("Lifecycle task failed: {e}"))??;
        let suppress_guard = app.watchers.suppress_and_quiesce(&path).await;
        let result = tokio::task::spawn_blocking(move || {
            crate::hub::lifecycle::reset_chamber_with_pin_checked(
                &dir_pin,
                Some(&expected_gen),
                require_existing,
            )
        })
        .await
        .map_err(|e| anyhow::anyhow!("Lifecycle task failed: {e}"))
        .and_then(|r| r);
        app.refresh_async().await;
        drop(suppress_guard);
        app.reconcile_watchers_async().await;
        result
    })
    .await;
    let result = match op {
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
    let target = CapturedChamberTarget::resolve(&app, &id)?;
    let path = target.path;
    let dir_pin = target.dir_pin;
    let expected_gen = target.generation;
    let require_existing = app.discovery_options.include_registry;
    // Mirror `post_reset`/`post_delete`: verify captured pin/generation,
    // suppress and quiesce any live watcher BEFORE committing archival so a
    // trailing watcher sweep can never mutate an archived chamber
    // (Round 85 P2-18).
    let op = tokio::spawn(async move {
        let verify_pin = dir_pin.clone();
        let verify_gen = expected_gen.clone();
        tokio::task::spawn_blocking(move || {
            verify_pin.verify("verifying captured chamber pin before archive")?;
            let live_gen =
                crate::lifecycle::chamber_generation_checked(verify_pin.canonical_path())?;
            if live_gen != verify_gen {
                anyhow::bail!("Chamber was already reset since discovery.");
            }
            crate::registry::verify_chamber_membership_with_pin(
                &verify_pin,
                require_existing,
                false,
            )?;
            Ok::<_, anyhow::Error>(())
        })
        .await
        .map_err(|e| anyhow::anyhow!("Lifecycle task failed: {e}"))??;
        let suppress_guard = app.watchers.suppress_and_quiesce(&path).await;
        let result = tokio::task::spawn_blocking(move || {
            crate::hub::lifecycle::archive_chamber_with_pin_checked(
                &dir_pin,
                Some(&expected_gen),
                require_existing,
            )
        })
        .await
        .map_err(|e| anyhow::anyhow!("Lifecycle task failed: {e}"))
        .and_then(|r| r);
        app.refresh_async().await;
        drop(suppress_guard);
        app.reconcile_watchers_async().await;
        result
    })
    .await;
    let result = match op {
        Ok(r) => r,
        Err(e) => Err(anyhow::anyhow!("Lifecycle task failed: {e}")),
    };
    Ok(Json(lifecycle_status_json(result, "Archived")))
}

pub async fn post_unarchive(
    State(app): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, StatusCode> {
    let target = CapturedChamberTarget::resolve(&app, &id)?;
    let expected_gen = target.generation;
    let require_existing = app.discovery_options.include_registry;
    let result = run_blocking_lifecycle_pinned(app, target.dir_pin, move |pin| {
        crate::hub::lifecycle::unarchive_chamber_with_pin_checked(
            pin,
            Some(&expected_gen),
            require_existing,
        )
    })
    .await;
    Ok(Json(lifecycle_status_json(result, "Unarchived")))
}

pub async fn post_delete(
    State(app): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, StatusCode> {
    let target = CapturedChamberTarget::resolve(&app, &id)?;
    // Execute the complete discovery-pin verification -> watcher suppression &
    // shared quiescence -> blocking delete -> async refresh -> final watcher
    // reconciliation inside an owned Tokio task using the open descriptors
    // captured at discovery (Round 78 P1-1, Round 79 P1-1, P2-4, P2-13,
    // Round 80 P1-1).
    let path = target.path;
    let dir_pin = target.dir_pin;
    let ws_pin = target.workspace_pin;
    let expected_gen = target.generation;
    let op = tokio::spawn(async move {
        let capture_ws = app.workspace_dir.clone();
        let delete_target = tokio::task::spawn_blocking(move || {
            crate::hub::lifecycle::delete_target_from_captured(
                &capture_ws,
                dir_pin,
                ws_pin,
                Some(expected_gen),
            )
        })
        .await
        .map_err(|e| anyhow::anyhow!("Lifecycle task failed: {e}"))??;
        let suppress_guard = app.watchers.suppress_and_quiesce(&path).await;
        let workspace = app.workspace_dir.clone();
        let result = tokio::task::spawn_blocking(move || {
            crate::hub::lifecycle::delete_chamber_with_pin(&workspace, &delete_target)
        })
        .await
        .map_err(|e| anyhow::anyhow!("Lifecycle task failed: {e}"))
        .and_then(|r| r);
        if result.is_ok() {
            // Mark the chamber explicitly removed serialized with
            // `refresh_lock` BEFORE refreshing so an in-flight refresh or
            // unrelated partial-discovery error can never resurrect a
            // deliberately forgotten external chamber (Round 81 P2-7, Round 82 P2-6).
            let app_for_forget = app.clone();
            let path_for_forget = path.clone();
            let _ = tokio::task::spawn_blocking(move || {
                app_for_forget.forget_indexed_chamber(&path_for_forget);
            })
            .await;
        }
        app.refresh_async().await;
        drop(suppress_guard);
        app.reconcile_watchers_async().await;
        result
    })
    .await;
    let result = match op {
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

async fn run_blocking_lifecycle_pinned<F, T>(
    app: Arc<AppState>,
    dir_pin: crate::lifecycle::ChamberDirPin,
    action: F,
) -> anyhow::Result<T>
where
    F: FnOnce(&crate::lifecycle::ChamberDirPin) -> anyhow::Result<T> + Send + 'static,
    T: Send + 'static,
{
    let result = tokio::task::spawn_blocking(move || action(&dir_pin)).await;
    app.refresh_async().await;
    match result {
        Ok(result) => result,
        Err(e) => Err(anyhow::anyhow!("Lifecycle task failed: {e}")),
    }
}

#[cfg(test)]
#[path = "../../unit_tests/hub/routes/chamber.rs"]
mod tests;
