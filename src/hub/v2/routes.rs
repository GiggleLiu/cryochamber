//! SQLite + Supervisor HTTP route handlers for Cryohub v2.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::{
    body::{Body, Bytes},
    extract::{Multipart, WebSocketUpgrade},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Json, Response},
    Extension,
};
use chrono::Local;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio_util::io::ReaderStream;

use crate::call_request::{is_valid_request_id, CallRequestStatus, ClockPair};
use crate::chamber_status::{render_markdown_safe, MessagePage};
use crate::db::chambers::ChamberStatus;
use crate::db::messages::MessageKind;
use crate::db::DbError;
use crate::feedback::FeedbackSource;
use crate::hub::auth::{AuthCtx, BearerToken};
use crate::hub::config::OwnerName;
use crate::hub::routes::chamber::{
    AgentRequest, HubError, MessageQuery, PlanRequest, ProjectDirsRequest, SendRequest,
};
use crate::hub::routes::chambers::{
    model_refusal, validate_chamber_name, validate_git_url, NewChamberPayload, ProviderConfigInput,
};
use crate::hub::routes::files::{
    attachment_content_type, attachment_disposition, safe_name, safe_rel_path,
    stored_attachment_name, upload_slots, MAX_ATTACHMENTS_DIR_BYTES, MAX_ATTACHMENT_BYTES,
};
use crate::hub::state::AppState;
use crate::hub::tokens::Role;
use crate::hub::v2::{
    build_daily_digests_from_sessions, build_settings_rows, call_expires_at_utc_ms,
    call_request_record_to_v1, feedback_record_to_wire, format_next_wake_display,
    message_record_to_wire, missed_call_summary_from_record, read_instructions_file_checked,
    stage_git_clone, todo_record_to_wire, write_instructions_file, V2Runtime,
};
use crate::hub::voice::push::validate_push_endpoint;
use crate::hub::voice::{MintTicketError, ResolveVoiceError, VOICE_TICKET_TTL};
use crate::supervisor::format::unanswered_call_notice_body;
use crate::supervisor::{CreateChamberInput, HubEvent, V2_ATTACHMENTS_DIR};

fn map_db_err(err: DbError) -> HubError {
    match err {
        DbError::NotFound(m) => HubError::not_found(m),
        DbError::Validation(m) => HubError::bad_request(m),
        DbError::Conflict(m) => HubError::conflict(m),
        DbError::Unauthorized(m) => HubError::new(StatusCode::UNAUTHORIZED, m),
        DbError::StoreFull(m) => HubError::new(StatusCode::INSUFFICIENT_STORAGE, m),
        DbError::Internal(e) => HubError::internal(format!("Internal error: {e:#}")),
    }
}

async fn resolve_v2_chamber(
    v2: &V2Runtime,
    reference: &str,
) -> Result<crate::db::chambers::ChamberRecord, StatusCode> {
    let ref_owned = reference.to_string();
    v2.db
        .run_blocking(move |db| db.resolve_chamber(&ref_owned))
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)
}

/// `GET /api/chambers`
pub async fn get_chambers(v2: Arc<V2Runtime>, role: Option<Extension<Role>>) -> Json<Value> {
    let guest_scope = match role {
        Some(Extension(Role::Invite {
            chambers, access, ..
        })) => Some((chambers, access.can_act())),
        _ => None,
    };
    let now = Local::now().naive_local();
    let res = v2
        .db
        .run_blocking(move |db| {
            let summaries = db.list_chamber_summaries_at(now)?;
            let mut items = Vec::with_capacity(summaries.len());
            for summary in summaries {
                let info = &summary.chamber;
                if let Some((ref allowed, _)) = guest_scope {
                    let covered = crate::hub::auth::scope_covers(allowed, &info.id)
                        || info
                            .legacy_id
                            .as_deref()
                            .is_some_and(|leg| crate::hub::auth::scope_covers(allowed, leg));
                    if !covered {
                        continue;
                    }
                }
                let running = info.status == ChamberStatus::Running;
                let archived = info.status == ChamberStatus::Archived;
                let (next_wake_display, wake_imminent) = if running {
                    format_next_wake_display(summary.next_due_at.as_deref(), now)
                } else {
                    (None, false)
                };
                let is_guest = guest_scope.is_some();
                let is_visitor = guest_scope.as_ref().is_some_and(|(_, can_act)| !can_act);
                let has_missed_call = !is_guest && summary.has_missed_call;
                let latest_missed_call = if has_missed_call {
                    db.latest_unhandled_missed_call(&info.id, now)?
                        .map(|rec| missed_call_summary_from_record(&rec))
                } else {
                    None
                };
                let mut obj = json!({
                    "id": info.id,
                    "slug": info.slug,
                    "name": info.name,
                    "running": running,
                    "agent_running": summary.agent_running,
                    "session": summary.active_session_num.or(summary.latest_session_num),
                    "next_wake": if running { summary.next_due_at } else { None },
                    "next_wake_display": next_wake_display,
                    "wake_imminent": wake_imminent,
                    "has_open_question": if is_visitor { false } else { summary.has_open_question },
                    "has_missed_call": has_missed_call,
                    "open_feedback_count": if is_guest { 0 } else { summary.open_feedback_count },
                    "task": Value::Null,
                    "last_message_preview": if is_visitor { None } else { summary.last_message_preview },
                    "completed": info.completed,
                    "archived": archived,
                });
                if let Some(missed) = latest_missed_call {
                    if let Some(map) = obj.as_object_mut() {
                        map.insert(
                            "latest_missed_call".into(),
                            serde_json::to_value(missed).unwrap_or(Value::Null),
                        );
                    }
                }
                items.push(obj);
            }
            Ok(Value::Array(items))
        })
        .await;
    Json(res.unwrap_or_else(|_| Value::Array(Vec::new())))
}

/// `POST /api/chambers/refresh`
pub async fn post_refresh(v2: Arc<V2Runtime>) -> Json<Value> {
    v2.supervisor.events().emit(HubEvent::ChamberIndexChanged);
    get_chambers(v2, None).await
}

/// `POST /api/chambers/new`
pub async fn post_new(
    app: Arc<AppState>,
    v2: Arc<V2Runtime>,
    payload: NewChamberPayload,
) -> (StatusCode, Json<Value>) {
    if let Err(e) = validate_chamber_name(&payload.name) {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": e })));
    }
    let git_url = match payload
        .git_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => match validate_git_url(raw) {
            Ok(valid) => Some(valid),
            Err(e) => return (StatusCode::BAD_REQUEST, Json(json!({ "error": e }))),
        },
        None => None,
    };
    let provider_input = match ProviderConfigInput::from_payload(&payload) {
        Ok(p) => p,
        Err(e) => return (StatusCode::BAD_REQUEST, Json(json!({ "error": e }))),
    };
    let explicit_agent = payload
        .agent
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let resolved_worker = match explicit_agent {
        Some(ref raw) => match app.worker_agents.resolve_input_spec(raw) {
            Ok(r) => r,
            Err(err) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": format!("invalid agent command: {err:#}") })),
                );
            }
        },
        None => {
            let default_spec = app.effective_default_agent();
            match app.worker_agents.resolve_persisted_spec(&default_spec) {
                Ok(r) => r,
                Err(err) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({ "error": format!("invalid agent command: {err:#}") })),
                    );
                }
            }
        }
    };
    let mut chosen_agent = resolved_worker.canonical_spec.clone();
    if provider_input.as_ref().is_some_and(|p| p.model.is_some()) {
        if let Some(err) = model_refusal(&resolved_worker.command) {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": err })));
        }
    }
    let (validate_cmd, provider) = match provider_input {
        Some(ref pi) => match pi.apply_to_agent_and_provider(&resolved_worker.command) {
            Ok((updated_agent, cfg)) => {
                // Keep `profile:<id>` intact in SQLite for named profiles so
                // wake-time resolution retains `[agents.env]` and applies
                // per-chamber provider/model flags dynamically.
                if resolved_worker.profile_id.is_none() && updated_agent != resolved_worker.command
                {
                    chosen_agent = updated_agent.clone();
                }
                (updated_agent, Some(cfg))
            }
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": format!("{e:#}") })),
                );
            }
        },
        None => (resolved_worker.command.clone(), None),
    };
    if payload.start || explicit_agent.is_some() {
        let path_env = std::env::var_os("PATH");
        let check_res = if resolved_worker.profile_id.is_some() {
            crate::hub::agents::validate_resolved_executable(
                &resolved_worker,
                None,
                v2.supervisor.effective_extra_bin_dir(),
                path_env.as_deref(),
            )
        } else {
            crate::lifecycle::validate_agent_command(
                &validate_cmd,
                v2.supervisor.effective_extra_bin_dir(),
            )
        };
        if let Err(err) = check_res {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": format!("cannot start chamber: {err:#}") })),
            );
        }
    }

    // Stage any git clone into a hidden temp directory BEFORE publishing the
    // chamber row so failed clones or concurrent slug recreations can never
    // leave half-built chambers or delete a replacement chamber.
    let staged_clone = match git_url {
        Some(ref url) => {
            match stage_git_clone(v2.supervisor.chambers_root(), &payload.name, url).await {
                Ok(guard) => Some(guard),
                Err(err) => return (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))),
            }
        }
        None => None,
    };
    let staged_path = staged_clone.as_ref().map(|g| g.path().to_path_buf());

    let input = CreateChamberInput {
        slug: payload.name.clone(),
        name: Some(payload.name.clone()),
        agent_cmd: Some(chosen_agent.clone()),
        max_session_duration: None,
        project_dirs: Vec::new(),
        watch_dirs: Vec::new(),
        provider: provider.clone(),
        instructions: None,
        start: false,
    };
    let chamber = match v2
        .supervisor
        .create_chamber_with_staged_repo(input, staged_path)
        .await
    {
        Ok(c) => c,
        Err(err) => {
            let status = if err.to_string().contains("already exists")
                || err.to_string().contains("conflicts")
            {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            return (status, Json(json!({ "error": format!("{err:#}") })));
        }
    };

    let start_error = if payload.start {
        match v2.supervisor.start_chamber(&chamber.id).await {
            Ok(_) => None,
            Err(err) => Some(format!("{err:#}")),
        }
    } else {
        None
    };

    (
        StatusCode::CREATED,
        Json(json!({
            "id": chamber.id,
            "started": payload.start && start_error.is_none(),
            "start_error": start_error,
        })),
    )
}

/// `GET /api/chambers/{id}/status`
pub async fn get_status(v2: Arc<V2Runtime>, id: String) -> Result<Json<Value>, StatusCode> {
    let chamber = resolve_v2_chamber(&v2, &id).await?;
    let cid = chamber.id.clone();
    let dir_path = chamber.dir_path.clone();
    let log_tail = v2
        .supervisor
        .read_agent_log(&cid, Some(200))
        .await
        .unwrap_or_default();

    let payload = v2
        .db
        .run_blocking(move |db| {
            let latest_session = db.latest_session(&cid)?;
            let recent_sessions = db.list_recent_sessions(&cid, 100)?;
            let next_due_at = db.next_due_at(&cid)?;
            let open_feedback_count = db.count_open_feedback(&cid)?;
            let active_session = latest_session.as_ref().filter(|s| {
                matches!(
                    s.status,
                    crate::db::sessions::SessionStatus::Running
                        | crate::db::sessions::SessionStatus::Lingering
                )
            });
            let running = chamber.status == ChamberStatus::Running;
            let agent_running = active_session.is_some();
            let session_num = latest_session.as_ref().map(|s| s.session_num).unwrap_or(0);
            let session_summary = latest_session.as_ref().and_then(|s| s.summary.clone());
            let completion_summary = if chamber.completed {
                session_summary.clone()
            } else {
                None
            };
            let (
                instructions_content,
                instructions_html,
                instructions_editable,
                instructions_error,
            ) = match read_instructions_file_checked(&dir_path) {
                Ok(content) => {
                    let html = render_markdown_safe(&content);
                    (content, html, true, Value::Null)
                }
                Err(err) => (String::new(), String::new(), false, json!(err.message())),
            };
            let settings_rows = build_settings_rows(&chamber);
            let daily_digests = build_daily_digests_from_sessions(&recent_sessions, 3);
            let project_dirs: Vec<String> = chamber
                .project_dirs
                .iter()
                .map(|p| p.display().to_string())
                .collect();

            Ok(json!({
                "running": running,
                "agent_running": agent_running,
                "session": session_num,
                "agent": chamber.agent_cmd,
                "config_agent": chamber.agent_cmd,
                "log_tail": log_tail,
                "daily_digests": daily_digests,
                "next_wake": if running { next_due_at } else { None },
                "notes_content": "",
                "notes_html": "",
                "plan_content": instructions_content,
                "plan_html": instructions_html,
                "instructions_content": instructions_content,
                "instructions_html": instructions_html,
                "instructions_editable": instructions_editable,
                "instructions_error": instructions_error,
                "has_config": true,
                "settings_rows": settings_rows,
                "project_dirs": project_dirs,
                "managed_by_hub": true,
                "task": Value::Null,
                "session_summary": session_summary,
                "completed": chamber.completed,
                "completion_summary": completion_summary,
                "open_feedback_count": open_feedback_count,
            }))
        })
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    Ok(Json(payload))
}

/// `GET /api/chambers/{id}/instructions`
pub async fn get_instructions(v2: Arc<V2Runtime>, id: String) -> Response {
    let chamber = match resolve_v2_chamber(&v2, &id).await {
        Ok(c) => c,
        Err(status) => return status.into_response(),
    };
    let dir_path = chamber.dir_path;
    let res = tokio::task::spawn_blocking(move || read_instructions_file_checked(&dir_path)).await;
    match res {
        Ok(Ok(content)) => {
            let html = render_markdown_safe(&content);
            (
                StatusCode::OK,
                Json(json!({ "content": content, "html": html })),
            )
                .into_response()
        }
        Ok(Err(err)) => err.to_hub_error().into_response(),
        Err(err) => HubError::from_join_err("instructions read task failed", err).into_response(),
    }
}

/// `PUT /api/chambers/{id}/instructions` (and `POST /api/chambers/{id}/plan` alias)
pub async fn put_instructions(v2: Arc<V2Runtime>, id: String, req: PlanRequest) -> Response {
    let chamber = match resolve_v2_chamber(&v2, &id).await {
        Ok(c) => c,
        Err(status) => return status.into_response(),
    };
    let dir_path = chamber.dir_path.clone();
    let content = req.content;
    let res = tokio::task::spawn_blocking(move || write_instructions_file(&dir_path, &content))
        .await
        .map_err(|e| HubError::from_join_err("instructions write task failed", e));
    match res {
        Ok(Ok(bytes)) => {
            v2.supervisor.events().emit(HubEvent::ChamberStatusChanged {
                chamber_id: chamber.id,
                status: chamber.status,
                agent_running: false,
            });
            (StatusCode::OK, Json(json!({ "bytes": bytes }))).into_response()
        }
        Ok(Err(err)) | Err(err) => err.into_response(),
    }
}

/// `GET /api/chambers/{id}/messages`
pub async fn get_messages(
    v2: Arc<V2Runtime>,
    id: String,
    role: Option<Extension<Role>>,
    query: MessageQuery,
) -> Result<Json<Value>, StatusCode> {
    let chamber = resolve_v2_chamber(&v2, &id).await?;
    if query.limit.is_some_and(|n| !(1..=100).contains(&n))
        || query.before.as_ref().is_some_and(|v| v.len() > 512)
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let is_guest = matches!(role, Some(Extension(Role::Invite { .. })));
    let cid = chamber.id;
    let value = v2
        .db
        .run_blocking(move |db| {
            let calls: HashMap<String, CallRequestStatus> = if is_guest {
                HashMap::new()
            } else {
                db.list_call_requests(&cid)?
                    .into_iter()
                    .map(|c| (c.id, c.status))
                    .collect()
            };
            let to_wire = |m: &crate::db::messages::MessageRecord| {
                let status = if m.kind == MessageKind::CallRequest {
                    m.metadata
                        .get("call_request_id")
                        .and_then(|rid| calls.get(rid).copied())
                } else {
                    None
                };
                message_record_to_wire(m, status)
            };
            if let Some(limit) = query.limit {
                let (rows, next) =
                    db.list_messages_page(&cid, query.before.as_deref(), limit, is_guest)?;
                let page = MessagePage {
                    messages: rows.iter().map(to_wire).collect(),
                    next,
                };
                serde_json::to_value(page).map_err(|e| DbError::Internal(anyhow::Error::new(e)))
            } else {
                let rows = db.list_messages(&cid, None)?;
                let msgs: Vec<_> = rows
                    .iter()
                    .filter(|m| !is_guest || m.kind != MessageKind::CallRequest)
                    .map(to_wire)
                    .collect();
                serde_json::to_value(msgs).map_err(|e| DbError::Internal(anyhow::Error::new(e)))
            }
        })
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(value))
}

/// `GET /api/chambers/{id}/todos`
pub async fn get_todos(v2: Arc<V2Runtime>, id: String) -> Result<Json<Value>, StatusCode> {
    let chamber = resolve_v2_chamber(&v2, &id).await?;
    let cid = chamber.id;
    let todos = v2
        .db
        .run_blocking(move |db| db.list_todos(&cid))
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(Value::Array(
        todos.iter().map(todo_record_to_wire).collect(),
    )))
}

/// `POST /api/chambers/{id}/send`
pub async fn post_send(
    app: Arc<AppState>,
    v2: Arc<V2Runtime>,
    id: String,
    role: Option<Extension<Role>>,
    owner_name: Option<Extension<OwnerName>>,
    req: SendRequest,
) -> Response {
    if let Some(throttled) = app.write_limiter.refuse(role.as_ref().map(|e| &e.0)) {
        return throttled;
    }
    let chamber = match resolve_v2_chamber(&v2, &id).await {
        Ok(c) => c,
        Err(status) => return status.into_response(),
    };
    let from = match role {
        Some(Extension(Role::Invite { name, .. })) => name,
        Some(Extension(Role::Owner)) => owner_name
            .map(|Extension(OwnerName(n))| n)
            .unwrap_or_else(|| "human".into()),
        None => req.from.unwrap_or_else(|| "human".into()),
    };
    if req.body.trim().is_empty() {
        return HubError::bad_request("Add text or an attachment").into_response();
    }
    match v2
        .supervisor
        .send_inbound_message(&chamber.id, &from, &req.body, None)
        .await
    {
        Ok(msg) => (StatusCode::OK, Json(json!({ "ok": true, "id": msg.id }))).into_response(),
        Err(err) => HubError::internal(format!("Failed: {err:#}")).into_response(),
    }
}

/// `POST /api/chambers/{id}/agent`
pub async fn post_agent(v2: Arc<V2Runtime>, id: String, req: AgentRequest) -> Response {
    let chamber = match resolve_v2_chamber(&v2, &id).await {
        Ok(c) => c,
        Err(status) => return status.into_response(),
    };
    let agent = req.agent.trim();
    if agent.is_empty() {
        return HubError::bad_request("agent command is empty").into_response();
    }
    let resolved = match v2
        .supervisor
        .resolve_and_validate_input_worker_agent_in_dir(&chamber.dir_path, agent)
    {
        Ok(r) => r,
        Err(err) => {
            return HubError::bad_request(format!("invalid agent command: {err:#}"))
                .into_response();
        }
    };
    let cid = chamber.id.clone();
    let agent_owned = resolved.canonical_spec;
    let updated = v2
        .db
        .run_blocking(move |db| db.update_chamber_agent_cmd(&cid, &agent_owned))
        .await;
    match updated {
        Ok(saved) => {
            let restart_required = saved.status == ChamberStatus::Running;
            v2.supervisor.events().emit(HubEvent::ChamberStatusChanged {
                chamber_id: saved.id,
                status: saved.status,
                agent_running: false,
            });
            (
                StatusCode::OK,
                Json(json!({
                    "agent": saved.agent_cmd,
                    "restart_required": restart_required,
                    "override_active": false,
                })),
            )
                .into_response()
        }
        Err(err) => map_db_err(err).into_response(),
    }
}

/// `POST /api/chambers/{id}/project-dirs`
pub async fn post_project_dirs(
    v2: Arc<V2Runtime>,
    id: String,
    req: ProjectDirsRequest,
) -> Response {
    let chamber = match resolve_v2_chamber(&v2, &id).await {
        Ok(c) => c,
        Err(status) => return status.into_response(),
    };
    let mut dirs = Vec::new();
    for raw in req.project_dirs {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let p = PathBuf::from(trimmed);
        if !p.is_absolute() {
            return HubError::bad_request(format!(
                "project directory must be an absolute path: {trimmed}"
            ))
            .into_response();
        }
        if !p.is_dir() {
            return HubError::bad_request(format!("project directory does not exist: {trimmed}"))
                .into_response();
        }
        if !dirs.contains(&p) {
            dirs.push(p);
        }
    }
    let cid = chamber.id.clone();
    let dirs_to_save = dirs.clone();
    match v2
        .db
        .run_blocking(move |db| db.update_chamber_project_dirs(&cid, &dirs_to_save))
        .await
    {
        Ok(saved) => {
            v2.supervisor.events().emit(HubEvent::ChamberStatusChanged {
                chamber_id: saved.id,
                status: saved.status,
                agent_running: false,
            });
            let out: Vec<String> = dirs.iter().map(|p| p.display().to_string()).collect();
            (StatusCode::OK, Json(json!({ "project_dirs": out }))).into_response()
        }
        Err(err) => map_db_err(err).into_response(),
    }
}

/// Lifecycle routes (`start`, `stop`, `restart`, `reset`, `archive`, `unarchive`, `delete`).
pub async fn post_start(v2: Arc<V2Runtime>, id: String) -> Result<Json<Value>, StatusCode> {
    let chamber = resolve_v2_chamber(&v2, &id).await?;
    if chamber.status == ChamberStatus::Archived {
        return Ok(Json(json!({
            "ok": false,
            "message": "Unarchive the chamber before launching it",
        })));
    }
    Ok(Json(match v2.supervisor.start_chamber(&chamber.id).await {
        Ok(_) => json!({ "ok": true, "message": "Started" }),
        Err(e) => json!({ "ok": false, "message": format!("{e:#}") }),
    }))
}

pub async fn post_stop(v2: Arc<V2Runtime>, id: String) -> Result<Json<Value>, StatusCode> {
    let chamber = resolve_v2_chamber(&v2, &id).await?;
    Ok(Json(match v2.supervisor.stop_chamber(&chamber.id).await {
        Ok(_) => json!({ "ok": true, "message": "Stopped" }),
        Err(e) => json!({ "ok": false, "message": format!("{e:#}") }),
    }))
}

pub async fn post_restart(v2: Arc<V2Runtime>, id: String) -> Result<Json<Value>, StatusCode> {
    let chamber = resolve_v2_chamber(&v2, &id).await?;
    if chamber.status == ChamberStatus::Archived {
        return Ok(Json(json!({
            "ok": false,
            "message": "Unarchive the chamber before launching it",
        })));
    }
    Ok(Json(
        match v2.supervisor.restart_chamber(&chamber.id).await {
            Ok(_) => json!({ "ok": true, "message": "Restarted" }),
            Err(e) => json!({ "ok": false, "message": format!("{e:#}") }),
        },
    ))
}

pub async fn post_reset(v2: Arc<V2Runtime>, id: String) -> Result<Json<Value>, StatusCode> {
    let chamber = resolve_v2_chamber(&v2, &id).await?;
    Ok(Json(match v2.supervisor.reset_chamber(&chamber.id).await {
        Ok(c) => json!({
            "ok": true,
            "message": format!("Reset chamber '{}' (generation {})", c.slug, c.generation),
        }),
        Err(e) => json!({ "ok": false, "message": format!("{e:#}") }),
    }))
}

pub async fn post_archive(v2: Arc<V2Runtime>, id: String) -> Result<Json<Value>, StatusCode> {
    let chamber = resolve_v2_chamber(&v2, &id).await?;
    let cid = chamber.id.clone();
    let res = v2
        .db
        .run_blocking(move |db| db.set_chamber_status(&cid, ChamberStatus::Archived))
        .await;
    Ok(Json(match res {
        Ok(updated) => {
            v2.supervisor.events().emit(HubEvent::ChamberStatusChanged {
                chamber_id: updated.id,
                status: updated.status,
                agent_running: false,
            });
            json!({ "ok": true, "message": "Archived" })
        }
        Err(e) => json!({ "ok": false, "message": e.to_string() }),
    }))
}

pub async fn post_unarchive(v2: Arc<V2Runtime>, id: String) -> Result<Json<Value>, StatusCode> {
    let chamber = resolve_v2_chamber(&v2, &id).await?;
    let cid = chamber.id.clone();
    let res = v2
        .db
        .run_blocking(move |db| db.set_chamber_status(&cid, ChamberStatus::Stopped))
        .await;
    Ok(Json(match res {
        Ok(updated) => {
            v2.supervisor.events().emit(HubEvent::ChamberStatusChanged {
                chamber_id: updated.id,
                status: updated.status,
                agent_running: false,
            });
            json!({ "ok": true, "message": "Unarchived" })
        }
        Err(e) => json!({ "ok": false, "message": e.to_string() }),
    }))
}

pub async fn post_delete(v2: Arc<V2Runtime>, id: String) -> Result<Json<Value>, StatusCode> {
    let chamber = resolve_v2_chamber(&v2, &id).await?;
    Ok(Json(
        match v2.supervisor.delete_chamber(&chamber.id).await {
            Ok(_) => json!({
                "ok": true,
                "message": "Deleted chamber",
                "deleted_files": true,
            }),
            Err(e) => json!({ "ok": false, "message": format!("{e:#}") }),
        },
    ))
}

/// `GET /api/chambers/{id}/feedback`
pub async fn get_feedback(v2: Arc<V2Runtime>, id: String, headers: HeaderMap) -> Response {
    let chamber = match resolve_v2_chamber(&v2, &id).await {
        Ok(c) => c,
        Err(status) => return status.into_response(),
    };
    let cid = chamber.id;
    match v2.db.run_blocking(move |db| db.list_feedback(&cid)).await {
        Ok(items) => {
            let value = Value::Array(items.iter().map(feedback_record_to_wire).collect());
            crate::hub::routes::json_with_etag(&value, &headers)
        }
        Err(err) => map_db_err(err).into_response(),
    }
}

/// `POST /api/chambers/{id}/feedback`
#[allow(clippy::too_many_arguments)]
pub async fn post_feedback(
    app: Arc<AppState>,
    v2: Arc<V2Runtime>,
    id: String,
    role: Option<Extension<Role>>,
    owner_name: Option<Extension<OwnerName>>,
    bearer: Option<Extension<BearerToken>>,
    text: String,
) -> Response {
    if let Some(throttled) = app.write_limiter.refuse(role.as_ref().map(|e| &e.0)) {
        return throttled;
    }
    let chamber = match resolve_v2_chamber(&v2, &id).await {
        Ok(c) => c,
        Err(status) => return status.into_response(),
    };
    let author = match role {
        Some(Extension(Role::Invite { name, .. })) => name,
        Some(Extension(Role::Owner)) => owner_name
            .map(|Extension(OwnerName(n))| n)
            .unwrap_or_else(|| "owner".into()),
        None => "visitor".into(),
    };
    let active_token_id = match (app.auth_ctx(), bearer) {
        (Some(ctx), Some(Extension(BearerToken(raw)))) => {
            let Some(verified) = ctx.resolve_verified(&raw) else {
                return StatusCode::UNAUTHORIZED.into_response();
            };
            Some(verified.token_id)
        }
        _ => None,
    };
    let cid = chamber.id.clone();
    let res = v2
        .db
        .run_blocking(move |db| {
            db.submit_feedback(
                &cid,
                &author,
                &text,
                FeedbackSource::Text,
                None,
                None,
                active_token_id.as_deref(),
            )
        })
        .await;
    match res {
        Ok(item) => {
            v2.supervisor.events().emit(HubEvent::FeedbackChanged {
                chamber_id: chamber.id,
            });
            (
                StatusCode::CREATED,
                Json(json!({ "ok": true, "item": feedback_record_to_wire(&item) })),
            )
                .into_response()
        }
        Err(err) => map_db_err(err).into_response(),
    }
}

/// `POST /api/chambers/{id}/feedback/{fb_id}/dismiss`
pub async fn post_dismiss_feedback(v2: Arc<V2Runtime>, id: String, fb_id: String) -> Response {
    let chamber = match resolve_v2_chamber(&v2, &id).await {
        Ok(c) => c,
        Err(status) => return status.into_response(),
    };
    let cid = chamber.id.clone();
    match v2
        .db
        .run_blocking(move |db| db.dismiss_feedback(&cid, &fb_id))
        .await
    {
        Ok(item) => {
            v2.supervisor.events().emit(HubEvent::FeedbackChanged {
                chamber_id: chamber.id,
            });
            (
                StatusCode::OK,
                Json(json!({ "ok": true, "item": feedback_record_to_wire(&item) })),
            )
                .into_response()
        }
        Err(err) => map_db_err(err).into_response(),
    }
}

/// `POST /api/chambers/{id}/feedback/{fb_id}/promote`
pub async fn post_promote_feedback(
    v2: Arc<V2Runtime>,
    id: String,
    fb_id: String,
    at: Option<String>,
) -> Response {
    let chamber = match resolve_v2_chamber(&v2, &id).await {
        Ok(c) => c,
        Err(status) => return status.into_response(),
    };
    let now = Local::now().naive_local();
    let cid = chamber.id.clone();
    let clean_at = at.filter(|s| !s.trim().is_empty());
    match v2
        .db
        .run_blocking(move |db| db.promote_feedback_to_todo(&cid, &fb_id, clean_at.as_deref(), now))
        .await
    {
        Ok((item, todo)) => {
            v2.supervisor.events().emit(HubEvent::TodosChanged {
                chamber_id: chamber.id.clone(),
            });
            v2.supervisor.events().emit(HubEvent::FeedbackChanged {
                chamber_id: chamber.id.clone(),
            });
            v2.supervisor.wake_chamber(&chamber.id).await;
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "item": feedback_record_to_wire(&item),
                    "todo_id": todo.seq_id,
                    "at": todo.due_at.unwrap_or_default(),
                    "via_daemon": chamber.status == ChamberStatus::Running,
                })),
            )
                .into_response()
        }
        Err(err) => map_db_err(err).into_response(),
    }
}

/// `POST /api/chambers/{id}/uploads` — store into `<chamber>/attachments/` (v2 canonical).
pub async fn post_upload(
    app: Arc<AppState>,
    v2: Arc<V2Runtime>,
    id: String,
    role: Option<Extension<Role>>,
    mut multipart: Multipart,
) -> Response {
    if let Some(throttled) = app.write_limiter.refuse(role.as_ref().map(|e| &e.0)) {
        return throttled;
    }
    let chamber = match resolve_v2_chamber(&v2, &id).await {
        Ok(c) => c,
        Err(status) => return status.into_response(),
    };
    let Ok(slot) = Arc::clone(upload_slots()).acquire_owned().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    while let Ok(Some(field)) = multipart.next_field().await {
        if field.name() != Some("file") {
            continue;
        }
        let original = field.file_name().unwrap_or("attachment").to_string();
        let bytes = match field.bytes().await {
            Ok(b) => b,
            Err(_) => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
        };
        if bytes.len() > MAX_ATTACHMENT_BYTES {
            return StatusCode::PAYLOAD_TOO_LARGE.into_response();
        }
        let stored = stored_attachment_name(&original, &bytes);
        let dir_path = chamber.dir_path.clone();
        let write_stored = stored.clone();
        let store_res = tokio::task::spawn_blocking(move || {
            let _slot = slot;
            store_v2_attachment(&dir_path, &write_stored, &bytes)
        })
        .await;
        match store_res {
            Ok(Ok(())) => {
                let url = format!("/api/chambers/{}/files/{}", chamber.id, stored);
                return (
                    StatusCode::OK,
                    Json(json!({
                        "ok": true,
                        "name": stored,
                        "markdown": format!("[{original}]({url})"),
                    })),
                )
                    .into_response();
            }
            Ok(Err(status)) => return status.into_response(),
            Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        }
    }
    StatusCode::BAD_REQUEST.into_response()
}

fn dir_regular_bytes_bounded(dir: &Path, depth: usize) -> Result<u64, StatusCode> {
    if depth == 0 {
        return Ok(0);
    }
    let mut total = 0u64;
    let Ok(entries) = fs::read_dir(dir) else {
        return Ok(0);
    };
    for entry in entries {
        let entry = entry.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        let meta =
            fs::symlink_metadata(entry.path()).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.file_type().is_file() {
            total = total.saturating_add(meta.len());
        } else if meta.file_type().is_dir() {
            total = total.saturating_add(dir_regular_bytes_bounded(&entry.path(), depth - 1)?);
        }
    }
    Ok(total)
}

fn store_v2_attachment(chamber_dir: &Path, stored: &str, bytes: &[u8]) -> Result<(), StatusCode> {
    let root = chamber_dir
        .canonicalize()
        .map_err(|_| StatusCode::NOT_FOUND)?;
    let att_dir = root.join(V2_ATTACHMENTS_DIR);
    if let Ok(meta) = fs::symlink_metadata(&att_dir) {
        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
            return Err(StatusCode::CONFLICT);
        }
    } else {
        fs::create_dir_all(&att_dir).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        let _ = fs::set_permissions(&att_dir, fs::Permissions::from_mode(0o700));
    }
    let canon_att = att_dir
        .canonicalize()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if !canon_att.starts_with(&root) {
        return Err(StatusCode::CONFLICT);
    }
    let target = canon_att.join(stored);
    let existing_len = fs::symlink_metadata(&target)
        .ok()
        .filter(|m| m.file_type().is_file())
        .map(|m| m.len())
        .unwrap_or(0);
    let used = dir_regular_bytes_bounded(&canon_att, 4)?;
    let projected = used
        .saturating_sub(existing_len)
        .saturating_add(bytes.len() as u64);
    if projected > MAX_ATTACHMENTS_DIR_BYTES {
        return Err(StatusCode::INSUFFICIENT_STORAGE);
    }

    let tmp = canon_att.join(format!(
        ".upload.tmp.{}.{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&tmp)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if file
        .write_all(bytes)
        .and_then(|()| file.sync_all())
        .is_err()
    {
        let _ = fs::remove_file(&tmp);
        return Err(StatusCode::INTERNAL_SERVER_ERROR);
    }
    drop(file);
    let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    if fs::rename(&tmp, &target).is_err() {
        let _ = fs::remove_file(&tmp);
        return Err(StatusCode::INTERNAL_SERVER_ERROR);
    }
    Ok(())
}

fn find_contained_attachment(chamber_dir: &Path, name: &str) -> Option<PathBuf> {
    let root = chamber_dir.canonicalize().ok()?;
    for sub in [V2_ATTACHMENTS_DIR, crate::attachments::ATTACHMENTS_SUBDIR] {
        let dir = root.join(sub);
        let Ok(meta) = fs::symlink_metadata(&dir) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
            continue;
        }
        let Ok(canon_dir) = dir.canonicalize() else {
            continue;
        };
        if !canon_dir.starts_with(&root) {
            continue;
        }
        let candidate = canon_dir.join(name);
        if let Ok(resolved) = candidate.canonicalize() {
            if resolved.starts_with(&canon_dir) && resolved.is_file() {
                return Some(resolved);
            }
        }
    }
    None
}

/// `GET /api/chambers/{id}/files/{name}` — checks `<chamber>/attachments/` first,
/// falling back to legacy `<chamber>/messages/attachments/`.
pub async fn get_file(
    v2: Arc<V2Runtime>,
    id: String,
    name: String,
) -> Result<Response, StatusCode> {
    let chamber = resolve_v2_chamber(&v2, &id).await?;
    if name.contains('/')
        || name.contains('\\')
        || name.starts_with('.')
        || name != safe_name(&name)
    {
        return Err(StatusCode::NOT_FOUND);
    }
    let dir_path = chamber.dir_path;
    let read_name = name.clone();
    let bytes = tokio::task::spawn_blocking(move || {
        let resolved = find_contained_attachment(&dir_path, &read_name)?;
        fs::read(resolved).ok()
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    .ok_or(StatusCode::NOT_FOUND)?;
    Ok((
        [
            (
                header::CONTENT_TYPE,
                attachment_content_type(&name).to_string(),
            ),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{name}\""),
            ),
        ],
        bytes,
    )
        .into_response())
}

/// `GET /api/chambers/{id}/file?path=...`
pub async fn get_chamber_file(
    v2: Arc<V2Runtime>,
    id: String,
    rel_path: String,
) -> Result<Response, StatusCode> {
    let chamber = resolve_v2_chamber(&v2, &id).await?;
    if !safe_rel_path(&rel_path) {
        return Err(StatusCode::NOT_FOUND);
    }
    let name = rel_path.rsplit('/').next().unwrap_or(&rel_path).to_string();
    let dir_path = chamber.dir_path;
    let read_path = rel_path.clone();
    let (file, len) = tokio::task::spawn_blocking(move || {
        let root = dir_path.canonicalize().ok()?;
        let resolved = root.join(&read_path).canonicalize().ok()?;
        if !resolved.starts_with(&root) {
            return None;
        }
        let rel = resolved.strip_prefix(&root).ok()?;
        let comps: Vec<_> = rel.components().collect();
        let top = comps.first()?.as_os_str().to_str()?;
        let allowed = match top {
            "attachments" | "articles" | ".knowledge" => true,
            "messages" => comps
                .get(1)
                .and_then(|c| c.as_os_str().to_str())
                .is_some_and(|s| s == "attachments"),
            "calls" => {
                comps.len() == 2
                    && resolved
                        .extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("md"))
            }
            _ => false,
        };
        if !allowed {
            return None;
        }
        let file = fs::File::open(&resolved).ok()?;
        let meta = file.metadata().ok().filter(|m| m.is_file())?;
        Some((file, meta.len()))
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    .ok_or(StatusCode::NOT_FOUND)?;

    let body = Body::from_stream(ReaderStream::new(tokio::fs::File::from_std(file)));
    Response::builder()
        .header(header::CONTENT_TYPE, attachment_content_type(&name))
        .header(header::CONTENT_DISPOSITION, attachment_disposition(&name))
        .header(header::CONTENT_LENGTH, len)
        .body(body)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

/// `GET /api/calls/ringing`
pub async fn get_ringing_calls(v2: Arc<V2Runtime>) -> Response {
    let clock = ClockPair::now();
    let res = v2
        .db
        .run_blocking(move |db| {
            let sweep = db.expire_stale_call_requests_detailed(clock.local)?;
            let mut notified_chambers = Vec::new();
            for req in &sweep.missed {
                let notice = unanswered_call_notice_body(req);
                if let Ok(Some(msg)) = db.notify_unanswered_call_in_inbox(
                    &req.chamber_id,
                    &req.id,
                    &notice,
                    clock.local,
                ) {
                    notified_chambers.push((req.chamber_id.clone(), msg.id));
                }
            }
            let ringing = db.list_ringing_calls_readonly(clock.local)?;
            Ok((sweep, notified_chambers, ringing))
        })
        .await;
    match res {
        Ok((sweep, notified, ringing)) => {
            for req in sweep.restored_ringing {
                v2.supervisor.events().emit(HubEvent::CallRequestChanged {
                    chamber_id: req.chamber_id,
                    call_id: req.id,
                    status: CallRequestStatus::Ringing,
                });
            }
            for req in sweep.missed {
                v2.supervisor.events().emit(HubEvent::CallRequestChanged {
                    chamber_id: req.chamber_id,
                    call_id: req.id,
                    status: CallRequestStatus::Missed,
                });
            }
            for (cid, mid) in notified {
                v2.supervisor.events().emit(HubEvent::MessageAdded {
                    chamber_id: cid.clone(),
                    message_id: mid,
                    direction: crate::db::messages::MessageDirection::In,
                });
                v2.supervisor.wake_chamber(&cid).await;
            }
            let now_utc = chrono::Utc::now().timestamp_millis();
            let calls: Vec<Value> = ringing
                .into_iter()
                .filter_map(|(chamber_id, chamber_name, rec)| {
                    let expires_at_ms = call_expires_at_utc_ms(&rec.expires_at, clock);
                    if expires_at_ms <= now_utc {
                        return None;
                    }
                    Some(json!({
                        "chamber_id": chamber_id,
                        "chamber_name": chamber_name,
                        "request_id": rec.id,
                        "subject": rec.subject,
                        "brief": rec.brief,
                        "files": rec.files,
                        "urgency": rec.urgency.as_str(),
                        "created_at": rec.created_at,
                        "expires_at": rec.expires_at,
                        "expires_at_ms": expires_at_ms,
                    }))
                })
                .collect();
            (StatusCode::OK, Json(json!({ "calls": calls }))).into_response()
        }
        Err(err) => map_db_err(err).into_response(),
    }
}

/// `POST /api/chambers/{id}/calls/requests/{req_id}/decline`
pub async fn post_decline_call_request(v2: Arc<V2Runtime>, id: String, req_id: String) -> Response {
    let chamber = match resolve_v2_chamber(&v2, &id).await {
        Ok(c) => c,
        Err(status) => return status.into_response(),
    };
    if !is_valid_request_id(&req_id) {
        return HubError::bad_request("Invalid call_request_id.").into_response();
    }
    let now = Local::now().naive_local();
    let cid = chamber.id.clone();
    let rid = req_id.clone();
    let res = v2
        .db
        .run_blocking(move |db| {
            let declined = db.decline_call_request(&cid, &rid, now)?;
            let notice = unanswered_call_notice_body(&declined);
            let msg = db.notify_unanswered_call_in_inbox(&cid, &rid, &notice, now)?;
            Ok((declined, msg))
        })
        .await;
    match res {
        Ok((declined, msg)) => {
            v2.supervisor.events().emit(HubEvent::CallRequestChanged {
                chamber_id: chamber.id.clone(),
                call_id: declined.id,
                status: CallRequestStatus::Declined,
            });
            if let Some(m) = msg {
                v2.supervisor.events().emit(HubEvent::MessageAdded {
                    chamber_id: chamber.id.clone(),
                    message_id: m.id,
                    direction: crate::db::messages::MessageDirection::In,
                });
                v2.supervisor.wake_chamber(&chamber.id).await;
            }
            (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
        }
        Err(err) => map_db_err(err).into_response(),
    }
}

/// `POST /api/chambers/{id}/calls/requests/{req_id}/dismiss`
pub async fn post_dismiss_call_request(v2: Arc<V2Runtime>, id: String, req_id: String) -> Response {
    let chamber = match resolve_v2_chamber(&v2, &id).await {
        Ok(c) => c,
        Err(status) => return status.into_response(),
    };
    if !is_valid_request_id(&req_id) {
        return HubError::bad_request("Invalid call request ID.").into_response();
    }
    let now = Local::now().naive_local();
    let cid = chamber.id.clone();
    match v2
        .db
        .run_blocking(move |db| db.dismiss_call_request(&cid, &req_id, now))
        .await
    {
        Ok(_) => {
            v2.supervisor.events().emit(HubEvent::ChamberStatusChanged {
                chamber_id: chamber.id,
                status: chamber.status,
                agent_running: false,
            });
            (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
        }
        Err(err) => map_db_err(err).into_response(),
    }
}

#[derive(Debug, Default, Deserialize)]
struct VoiceTicketBody {
    #[serde(default)]
    call_request_id: Option<String>,
    #[serde(default)]
    callback: bool,
    #[serde(default)]
    agent_id: Option<String>,
}

/// `POST /api/chambers/{id}/voice/ticket`
#[allow(clippy::too_many_arguments)]
pub async fn post_voice_ticket(
    app: Arc<AppState>,
    v2: Arc<V2Runtime>,
    id: String,
    role: Option<Extension<Role>>,
    owner_name: Option<Extension<OwnerName>>,
    bearer: Option<Extension<BearerToken>>,
    body: Bytes,
) -> Response {
    let chamber = match resolve_v2_chamber(&v2, &id).await {
        Ok(c) => c,
        Err(status) => return status.into_response(),
    };
    if !app.voice_enabled() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "error": "Voice is not configured on this hub. Add ~/.config/cryo/cryohub-voice.toml to enable voice calls."
            })),
        )
            .into_response();
    }
    let parsed_body: VoiceTicketBody = if body.iter().all(|b| b.is_ascii_whitespace()) {
        VoiceTicketBody::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(v) => v,
            Err(_) => {
                return HubError::bad_request("Invalid JSON body for voice ticket request.")
                    .into_response();
            }
        }
    };
    let auth_role = role.map(|Extension(r)| r);
    let resolved_role = auth_role.clone().unwrap_or(Role::Owner);
    let caller_name = match &resolved_role {
        Role::Invite { name, .. } => name.clone(),
        Role::Owner => owner_name
            .map(|Extension(OwnerName(n))| n)
            .unwrap_or_else(|| "human".into()),
    };
    let bearer_str = bearer.map(|Extension(BearerToken(t))| t);
    let requested_agent_id = parsed_body
        .agent_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let selection = match app.voice.resolve_selection(requested_agent_id) {
        Ok(sel) => sel,
        Err(ResolveVoiceError::UnknownAgent {
            requested,
            available,
        }) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "error": format!("Unknown voice agent '{requested}'."),
                    "voice_agents": available,
                })),
            )
                .into_response();
        }
        Err(ResolveVoiceError::NotConfigured(err)) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({
                    "error": format!("Voice is not configured on this hub: {err}"),
                })),
            )
                .into_response();
        }
    };
    let max_secs = selection.config.max_call_secs_for_role(&resolved_role);

    if let Err(err) = app.voice.check_can_mint(&resolved_role, auth_role.as_ref()) {
        return mint_err_response(err);
    }

    let reservation_ttl_secs = VOICE_TICKET_TTL.as_secs() + 5;
    let reserved_request = if let Some(req_id) = parsed_body
        .call_request_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !matches!(resolved_role, Role::Owner) {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "error": "Only the hub owner can answer agent-initiated calls." })),
            )
                .into_response();
        }
        if !is_valid_request_id(req_id) {
            return HubError::bad_request("Invalid call_request_id.").into_response();
        }
        let cid = chamber.id.clone();
        let rid = req_id.to_string();
        let res_id = format!("res-{}", uuid::Uuid::new_v4().simple());
        let allow_cb = parsed_body.callback;
        let now = Local::now().naive_local();
        match v2
            .db
            .run_blocking(move |db| {
                db.reserve_call_request(&cid, &rid, &res_id, reservation_ttl_secs, allow_cb, now)
            })
            .await
        {
            Ok(rec) => Some(call_request_record_to_v1(&rec)),
            Err(err) => return map_db_err(err).into_response(),
        }
    } else {
        None
    };

    let gen_str = chamber.generation.to_string();
    let minted = app.voice.mint_ticket_with_leased_request_and_agent(
        chamber.id.clone(),
        chamber.dir_path.clone(),
        None,
        Some(gen_str),
        resolved_role.clone(),
        auth_role,
        caller_name,
        bearer_str,
        reserved_request.clone(),
        None,
        Some(selection.agent.id.clone()),
    );
    match minted {
        Ok(ticket) => {
            if let Some(ref req) = reserved_request {
                v2.supervisor.events().emit(HubEvent::CallRequestChanged {
                    chamber_id: chamber.id.clone(),
                    call_id: req.id.clone(),
                    status: CallRequestStatus::Claimed,
                });
                // Actively sweep abandoned reservations once the reservation TTL
                // elapses so an unconsumed voice ticket never suppresses ringing
                // permanently for connected SSE / Push clients.
                let v2_timer = Arc::clone(&v2);
                let cid_timer = chamber.id.clone();
                let delay = std::time::Duration::from_secs(reservation_ttl_secs + 1);
                tokio::spawn(async move {
                    tokio::time::sleep(delay).await;
                    let now = Local::now().naive_local();
                    let cid_db = cid_timer.clone();
                    let swept = v2_timer
                        .db
                        .run_blocking(move |db| {
                            let sweep =
                                db.expire_stale_call_requests_for_chamber_detailed(&cid_db, now)?;
                            let mut notices = Vec::new();
                            for missed in &sweep.missed {
                                let body = unanswered_call_notice_body(missed);
                                if let Ok(Some(msg)) = db.notify_unanswered_call_in_inbox(
                                    &missed.chamber_id,
                                    &missed.id,
                                    &body,
                                    now,
                                ) {
                                    notices.push((missed.chamber_id.clone(), msg.id));
                                }
                            }
                            Ok((sweep, notices))
                        })
                        .await;
                    if let Ok((sweep, notices)) = swept {
                        for restored in sweep.restored_ringing {
                            v2_timer
                                .supervisor
                                .events()
                                .emit(HubEvent::CallRequestChanged {
                                    chamber_id: restored.chamber_id,
                                    call_id: restored.id,
                                    status: CallRequestStatus::Ringing,
                                });
                        }
                        for missed in sweep.missed {
                            v2_timer
                                .supervisor
                                .events()
                                .emit(HubEvent::CallRequestChanged {
                                    chamber_id: missed.chamber_id,
                                    call_id: missed.id,
                                    status: CallRequestStatus::Missed,
                                });
                        }
                        for (cid, mid) in notices {
                            v2_timer.supervisor.events().emit(HubEvent::MessageAdded {
                                chamber_id: cid.clone(),
                                message_id: mid,
                                direction: crate::db::messages::MessageDirection::In,
                            });
                            v2_timer.supervisor.wake_chamber(&cid).await;
                        }
                    }
                });
            }
            let access = match &resolved_role {
                Role::Owner => "owner",
                Role::Invite { access, .. } => access.as_str(),
            };
            let ws_path = format!(
                "/api/chambers/{}/voice?ticket={}",
                urlencoding::encode(&chamber.id),
                ticket
            );
            (
                StatusCode::OK,
                Json(json!({
                    "ticket": ticket,
                    "expires_in": VOICE_TICKET_TTL.as_secs(),
                    "ws_path": ws_path,
                    "access": access,
                    "can_act": resolved_role.can_act(),
                    "max_secs": max_secs,
                    "agent": selection.agent,
                    "voice_agents": selection.all_agents,
                })),
            )
                .into_response()
        }
        Err(err) => {
            if let Some(ref req) = reserved_request {
                if let Some(ref res_id) = req.reservation_id {
                    let cid = chamber.id.clone();
                    let rid = req.id.clone();
                    let res_owned = res_id.clone();
                    let now = Local::now().naive_local();
                    if let Ok(released) = v2
                        .db
                        .run_blocking(move |db| {
                            db.release_call_reservation(&cid, &rid, &res_owned, now)
                        })
                        .await
                    {
                        v2.supervisor.events().emit(HubEvent::CallRequestChanged {
                            chamber_id: chamber.id.clone(),
                            call_id: released.id,
                            status: released.status,
                        });
                    }
                }
            }
            mint_err_response(err)
        }
    }
}

/// `GET /api/chambers/{id}/voice?ticket=...`
pub async fn get_voice_ws(
    app: Arc<AppState>,
    v2: Arc<V2Runtime>,
    id: String,
    ticket_token: String,
    auth_ctx: Option<Extension<Arc<AuthCtx>>>,
    ws: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
) -> Response {
    let chamber = match resolve_v2_chamber(&v2, &id).await {
        Ok(c) => c,
        Err(status) => return status.into_response(),
    };
    let Some(ticket) = app.voice.take_ticket(&ticket_token, &chamber.id) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let auth_ctx = auth_ctx.map(|Extension(c)| c);
    if let (Some(ref ctx), Some(ref bearer)) = (&auth_ctx, &ticket.bearer) {
        let still_valid = match ctx.resolve(bearer) {
            Some(Role::Owner) => matches!(ticket.role, Role::Owner),
            Some(Role::Invite {
                chambers, access, ..
            }) => {
                matches!(ticket.role, Role::Invite { access: prev, .. } if prev == access)
                    && crate::hub::auth::scope_covers(&chambers, &chamber.id)
            }
            None => false,
        };
        if !still_valid {
            release_v2_ticket(&v2, &chamber.id, &ticket).await;
            return StatusCode::UNAUTHORIZED.into_response();
        }
    }
    if ticket
        .chamber_generation
        .as_deref()
        .is_some_and(|g| g != chamber.generation.to_string())
    {
        release_v2_ticket(&v2, &chamber.id, &ticket).await;
        return HubError::conflict(
            "Chamber was reset since ticket issuance; request a fresh voice ticket.",
        )
        .into_response();
    }
    let Some(permit) = app.voice.acquire_session(&ticket) else {
        release_v2_ticket(&v2, &chamber.id, &ticket).await;
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({ "error": "Voice call concurrency limit reached for this credential." })),
        )
            .into_response();
    };
    let ws = match ws {
        Ok(ws) => ws,
        Err(rejection) => {
            release_v2_ticket(&v2, &chamber.id, &ticket).await;
            return rejection.into_response();
        }
    };

    let chamber_id = chamber.id;
    let chamber_path = chamber.dir_path;
    let chamber_name = chamber.name;
    let v2_for_fail = Arc::clone(&v2);
    let cid_for_fail = chamber_id.clone();
    let ticket_for_fail = ticket.clone();
    ws.max_message_size(64 * 1024)
        .max_frame_size(64 * 1024)
        .on_failed_upgrade(move |_| {
            tokio::spawn(async move {
                release_v2_ticket(&v2_for_fail, &cid_for_fail, &ticket_for_fail).await;
            });
        })
        .on_upgrade(move |socket| {
            crate::hub::voice::session::run_voice_session(
                socket,
                app,
                chamber_id,
                chamber_path,
                chamber_name,
                ticket,
                auth_ctx,
                permit,
            )
        })
}

async fn release_v2_ticket(
    v2: &V2Runtime,
    chamber_id: &str,
    ticket: &crate::hub::voice::VoiceTicket,
) {
    let Some(ref req) = ticket.call_request else {
        return;
    };
    let Some(ref res_id) = req.reservation_id else {
        return;
    };
    let cid = chamber_id.to_string();
    let rid = req.id.clone();
    let res_owned = res_id.clone();
    let now = Local::now().naive_local();
    if let Ok(released) = v2
        .db
        .run_blocking(move |db| db.release_call_reservation(&cid, &rid, &res_owned, now))
        .await
    {
        v2.supervisor.events().emit(HubEvent::CallRequestChanged {
            chamber_id: chamber_id.to_string(),
            call_id: released.id,
            status: released.status,
        });
    }
}

/// `GET /api/chambers/{id}/my-calls` — private call history scoped strictly to
/// the caller's own verified bearer token (`token_id`).
pub async fn get_my_calls(
    app: Arc<AppState>,
    v2: Arc<V2Runtime>,
    id: String,
    bearer: Option<Extension<BearerToken>>,
) -> Response {
    let chamber = match resolve_v2_chamber(&v2, &id).await {
        Ok(c) => c,
        Err(status) => return status.into_response(),
    };
    let token_id = match (app.auth_ctx(), bearer) {
        (Some(ctx), Some(Extension(BearerToken(raw)))) => match ctx.resolve_verified(&raw) {
            Some(v) => v.token_id,
            None => return StatusCode::UNAUTHORIZED.into_response(),
        },
        _ => return (StatusCode::OK, Json(json!({ "calls": [] }))).into_response(),
    };
    let cid = chamber.id;
    match v2
        .db
        .run_blocking(move |db| db.list_visitor_calls(&cid, &token_id, 50))
        .await
    {
        Ok(rows) => {
            let calls: Vec<Value> = rows
                .into_iter()
                .map(|r| {
                    json!({
                        "call_id": r.id,
                        "caller": r.caller_name,
                        "started_at": r.started_at,
                        "duration_secs": r.duration_secs,
                        "body": r.summary_body,
                        "created_at": r.created_at,
                    })
                })
                .collect();
            (
                StatusCode::OK,
                [
                    (header::CACHE_CONTROL, "private, no-cache"),
                    (header::VARY, "Authorization"),
                ],
                Json(json!({ "calls": calls })),
            )
                .into_response()
        }
        Err(err) => map_db_err(err).into_response(),
    }
}

/// `GET /api/chambers/{id}/my-calls/{call_id}/transcript` — verbatim Markdown
/// transcript strictly scoped to `(chamber_id, token_id, call_id)`.
pub async fn get_my_call_transcript(
    app: Arc<AppState>,
    v2: Arc<V2Runtime>,
    id: String,
    call_id: String,
    bearer: Option<Extension<BearerToken>>,
) -> Response {
    let chamber = match resolve_v2_chamber(&v2, &id).await {
        Ok(c) => c,
        Err(status) => return status.into_response(),
    };
    let token_id = match (app.auth_ctx(), bearer) {
        (Some(ctx), Some(Extension(BearerToken(raw)))) => match ctx.resolve_verified(&raw) {
            Some(v) => v.token_id,
            None => return StatusCode::UNAUTHORIZED.into_response(),
        },
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    let cid = chamber.id;
    match v2
        .db
        .run_blocking(move |db| db.get_visitor_call_transcript(&cid, &token_id, &call_id))
        .await
    {
        Ok(Some(body)) => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "text/markdown; charset=utf-8"),
                (header::CACHE_CONTROL, "private, no-cache"),
                (header::VARY, "Authorization"),
            ],
            body,
        )
            .into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(err) => map_db_err(err).into_response(),
    }
}

fn mint_err_response(err: MintTicketError) -> Response {
    match err {
        MintTicketError::TooManyActiveSessions => (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({
                "error": "A voice call is already active for this link. End the current call before starting another."
            })),
        )
            .into_response(),
        MintTicketError::TooManyPendingTickets => (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({
                "error": "Too many pending voice connection attempts. Wait a moment and try again."
            })),
        )
            .into_response(),
        MintTicketError::Internal(err) => HubError::internal(format!(
            "could not mint voice ticket: {err}"
        ))
        .into_response(),
    }
}

/// `GET /api/push/vapid-key`
pub async fn get_vapid_key(app: Arc<AppState>, v2: Arc<V2Runtime>) -> Response {
    let owner_gen = app.owner_generation();
    match v2
        .db
        .run_blocking(move |db| {
            let kp = db.get_or_init_vapid_keypair()?;
            let subs = db.list_push_subscriptions()?;
            let count = subs
                .iter()
                .filter(|s| match owner_gen.as_deref() {
                    Some(expected) => s.owner_gen.as_deref() == Some(expected),
                    None => true,
                })
                .count();
            Ok((kp.public_key_b64, count))
        })
        .await
    {
        Ok((public_key, subscription_count)) => (
            StatusCode::OK,
            Json(json!({
                "public_key": public_key,
                "subscription_count": subscription_count,
            })),
        )
            .into_response(),
        Err(err) => map_db_err(err).into_response(),
    }
}

/// `POST /api/push/subscribe`
pub async fn post_subscribe(
    app: Arc<AppState>,
    v2: Arc<V2Runtime>,
    endpoint: String,
    p256dh: String,
    auth: String,
    label: Option<String>,
) -> Response {
    let endpoint_trim = endpoint.trim().to_string();
    if let Err(err) = validate_push_endpoint(&endpoint_trim) {
        return HubError::bad_request(err.to_string()).into_response();
    }
    let ua_pub = match crate::hub::voice::push::decode_base64url_checked(p256dh.trim()) {
        Ok(b) if b.len() == 65 && b[0] == 0x04 => b,
        _ => {
            return HubError::bad_request("p256dh must be a 65-byte uncompressed P-256 public key")
                .into_response();
        }
    };
    let auth_bytes = match crate::hub::voice::push::decode_base64url_checked(auth.trim()) {
        Ok(b) if b.len() == 16 => b,
        _ => return HubError::bad_request("auth secret must be 16 bytes").into_response(),
    };
    use base64::Engine as _;
    let norm_p256dh = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&ua_pub);
    let norm_auth = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&auth_bytes);
    let clean_label = label.and_then(|s| {
        let t: String = s.trim().chars().take(80).collect();
        (!t.is_empty()).then_some(t)
    });
    let owner_gen = app.owner_generation();
    match v2
        .db
        .run_blocking(move |db| {
            let _ = db.get_or_init_vapid_keypair()?;
            if let Some(ref og) = owner_gen {
                let _ = db.prune_push_subscriptions_for_other_owners(og)?;
            }
            let _ = db.upsert_push_subscription(
                &endpoint_trim,
                &norm_p256dh,
                &norm_auth,
                clean_label.as_deref(),
                owner_gen.as_deref(),
            )?;
            let count = db.list_push_subscriptions()?.len();
            Ok(count)
        })
        .await
    {
        Ok(count) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "subscription_count": count })),
        )
            .into_response(),
        Err(err) => map_db_err(err).into_response(),
    }
}

/// `POST /api/push/unsubscribe`
pub async fn post_unsubscribe(v2: Arc<V2Runtime>, endpoint: String) -> Response {
    let ep = endpoint.trim().to_string();
    match v2
        .db
        .run_blocking(move |db| {
            let _ = db.delete_push_subscription(&ep, None)?;
            Ok(db.list_push_subscriptions()?.len())
        })
        .await
    {
        Ok(count) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "subscription_count": count })),
        )
            .into_response(),
        Err(err) => map_db_err(err).into_response(),
    }
}

/// `POST /api/push/test`
pub async fn post_test_push(app: Arc<AppState>, v2: Arc<V2Runtime>) -> Response {
    let payload = json!({
        "type": "test",
        "chamber_id": "",
        "chamber_name": "Cryochamber",
        "request_id": "test",
        "subject": "Background ring is working",
        "brief": "Your device will ring here when an agent calls you.",
        "urgency": "normal",
    });
    let owner_gen = app.owner_generation();
    let app_clone = app.clone();
    let db = v2.db.clone();
    let res = tokio::task::spawn_blocking(move || {
        let (delivered, pruned) =
            app_clone
                .push
                .send_to_db_for_owner(&db, &payload, 60, owner_gen.as_deref())?;
        let webhook_sent = app_clone
            .voice
            .load_config()
            .ok()
            .flatten()
            .and_then(|c| {
                let url = c.outbound_calls.webhook_url?;
                Some(
                    crate::hub::voice::push::send_webhook(
                        &url,
                        c.outbound_calls.webhook_bearer.as_deref(),
                        &payload,
                    )
                    .is_ok(),
                )
            })
            .unwrap_or(false);
        Ok::<(usize, usize, bool), anyhow::Error>((delivered, pruned, webhook_sent))
    })
    .await;
    match res {
        Ok(Ok((delivered, pruned, webhook_sent))) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "delivered": delivered,
                "pruned": pruned,
                "webhook_sent": webhook_sent,
            })),
        )
            .into_response(),
        Ok(Err(err)) => HubError::internal(format!("Push test failed: {err}")).into_response(),
        Err(err) => HubError::internal(format!("Push test task failed: {err}")).into_response(),
    }
}
