//! Per-chamber visitor feedback HTTP routes:
//! - `GET  /api/chambers/{id}/feedback`                (Owner-only: list all feedback)
//! - `POST /api/chambers/{id}/feedback`                (Visitor/Collaborator/Owner: submit text feedback without waking agent)
//! - `POST /api/chambers/{id}/feedback/{fb_id}/promote` (Owner-only: promote feedback item to a scheduled TODO)
//! - `POST /api/chambers/{id}/feedback/{fb_id}/dismiss` (Owner-only: dismiss open feedback item)

use std::sync::Arc;
use std::time::Duration;

use axum::{
    extract::{FromRequestParts, Path as AxumPath, State},
    http::{request::Parts, HeaderMap, StatusCode},
    response::{IntoResponse, Json, Response},
};
use serde::Deserialize;
use serde_json::json;

use crate::feedback::{
    validate_feedback_text, FeedbackFile, FeedbackSource, FeedbackStatus, FeedbackValidationError,
};
use crate::hub::routes::chamber::CapturedChamberTarget;
use crate::hub::state::{AppState, SseEvent};

/// Default scheduled offset when an owner clicks one-click "Promote to TODO"
/// without providing an explicit `--at` timestamp. Keeping it in the future
/// satisfies daemon TODO scheduling without immediately waking the coding agent.
const DEFAULT_PROMOTE_AT: &str = "+1 hours";
const MAX_PROMOTED_TODO_CHARS: usize = 500;

/// Captures both the chamber target (`dir_pin` + `generation`) and the feedback
/// item ID during request-parts extraction — strictly BEFORE JSON body reading
/// so a concurrent chamber reset cannot be adopted mid-request.
pub(crate) struct CapturedFeedbackTarget {
    target: CapturedChamberTarget,
    fb_id: String,
}

impl FromRequestParts<Arc<AppState>> for CapturedFeedbackTarget {
    type Rejection = StatusCode;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        let AxumPath((id, fb_id)) = AxumPath::<(String, String)>::from_request_parts(parts, state)
            .await
            .map_err(|_| StatusCode::BAD_REQUEST)?;
        let target = CapturedChamberTarget::resolve(state, &id)?;
        Ok(Self { target, fb_id })
    }
}

#[derive(Deserialize)]
pub struct SubmitFeedbackRequest {
    text: String,
}

#[derive(Default, Deserialize)]
pub struct PromoteFeedbackRequest {
    #[serde(default)]
    at: Option<String>,
}

fn map_write_guard_err(err: crate::lifecycle::PinnedChamberWriteError) -> (StatusCode, String) {
    match err {
        crate::lifecycle::PinnedChamberWriteError::Conflict(msg) => (StatusCode::CONFLICT, msg),
        crate::lifecycle::PinnedChamberWriteError::Internal(e) => {
            (StatusCode::INTERNAL_SERVER_ERROR, format!("Failed: {e:#}"))
        }
    }
}

fn map_feedback_err(err: anyhow::Error) -> (StatusCode, String) {
    if let Some(val) = err.downcast_ref::<FeedbackValidationError>() {
        let status = match val {
            FeedbackValidationError::EmptyText
            | FeedbackValidationError::TextTooLong { .. }
            | FeedbackValidationError::InvalidCharacters => StatusCode::BAD_REQUEST,
            FeedbackValidationError::StoreFull { .. } => StatusCode::INSUFFICIENT_STORAGE,
            FeedbackValidationError::InvalidTransition(_) => StatusCode::CONFLICT,
        };
        return (status, val.to_string());
    }
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        format!("Failed: {err:#}"),
    )
}

fn format_promoted_todo_text(fb_id: &str, author: &str, text: &str) -> String {
    let raw = format!("[Feedback {fb_id} from {author}] {text}");
    let full: String = raw.chars().filter(|&c| c != '\0').collect();
    let total_chars = full.chars().count();
    if total_chars <= MAX_PROMOTED_TODO_CHARS {
        return full;
    }
    const ELLIPSIS: &str = "…";
    let keep = MAX_PROMOTED_TODO_CHARS.saturating_sub(1);
    let mut out: String = full.chars().take(keep).collect();
    out.push_str(ELLIPSIS);
    out
}

fn is_ambiguous_todo_commit_err(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause
            .downcast_ref::<crate::socket::AmbiguousAfterWriteError>()
            .is_some()
            || cause
                .downcast_ref::<crate::lifecycle::PostRenameSyncError>()
                .is_some()
            || cause
                .downcast_ref::<crate::lifecycle::CasExchangeUndoError>()
                .is_some()
    }) || err.to_string().contains("outcome unresolved")
}

/// Owner-only `GET /api/chambers/{id}/feedback` with ETag/304 support.
/// Uses strict descriptor-anchored loading so corrupt/unreadable storage
/// surfaces as `500` instead of silently appearing empty.
pub(crate) async fn get_feedback(target: CapturedChamberTarget, headers: HeaderMap) -> Response {
    let dir_pin = target.dir_pin;
    let res = tokio::task::spawn_blocking(move || FeedbackFile::load_in_pin(&dir_pin)).await;
    match res {
        Ok(Ok(items)) => match serde_json::to_value(&items) {
            Ok(value) => crate::hub::routes::json_with_etag(&value, &headers),
            Err(err) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("Failed to serialize feedback: {err}") })),
            )
                .into_response(),
        },
        Ok(Err(err)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Failed to read feedback store: {err:#}") })),
        )
            .into_response(),
        Err(join_err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Failed: {join_err}") })),
        )
            .into_response(),
    }
}

/// `POST /api/chambers/{id}/feedback` — allowed for `Visitor`, `Collaborator`,
/// and `Owner` scoped to `{id}` (and open mode). Persists structured feedback
/// into `feedback.json` WITHOUT touching `messages/inbox/`, `todo.json`, or
/// waking the coding agent. Author is always server-derived.
pub(crate) async fn post_feedback(
    State(app): State<Arc<AppState>>,
    target: CapturedChamberTarget,
    role: Option<axum::Extension<crate::hub::tokens::Role>>,
    owner_name: Option<axum::Extension<crate::hub::config::OwnerName>>,
    Json(req): Json<SubmitFeedbackRequest>,
) -> Response {
    if let Some(throttled) = app.write_limiter.refuse(role.as_ref().map(|e| &e.0)) {
        return throttled;
    }
    let text = match validate_feedback_text(&req.text) {
        Ok(validated) => validated,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response();
        }
    };

    let author = match role {
        Some(axum::Extension(crate::hub::tokens::Role::Invite { name, .. })) => name,
        Some(axum::Extension(crate::hub::tokens::Role::Owner)) => owner_name
            .map(|axum::Extension(crate::hub::config::OwnerName(name))| name)
            .unwrap_or_else(|| "owner".into()),
        None => "visitor".into(),
    };

    let chamber_id = target.entry.id;
    let dir_pin = target.dir_pin;
    let expected_gen = target.generation;
    let res = tokio::task::spawn_blocking(move || -> Result<_, (StatusCode, String)> {
        let guard =
            crate::lifecycle::PinnedChamberWriteGuard::acquire_from_pin(&dir_pin, &expected_gen)
                .map_err(map_write_guard_err)?;
        let now = chrono::Local::now().naive_local();
        let item = FeedbackFile::add_in_pin(
            &guard.dir_pin,
            &author,
            &text,
            FeedbackSource::Text,
            None,
            now,
        )
        .map_err(map_feedback_err)?;
        guard
            .verify_after("after recording visitor feedback")
            .map_err(map_write_guard_err)?;
        Ok(item)
    })
    .await;

    match res {
        Ok(Ok(item)) => {
            let _ = app.tx.send(SseEvent::StatusChange { chamber_id });
            (
                StatusCode::CREATED,
                Json(json!({ "ok": true, "item": item })),
            )
                .into_response()
        }
        Ok(Err((status, err))) => (status, Json(json!({ "error": err }))).into_response(),
        Err(join_err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Failed: {join_err}") })),
        )
            .into_response(),
    }
}

/// Owner-only `POST /api/chambers/{id}/feedback/{fb_id}/dismiss` — marks an
/// open feedback item as dismissed (rejecting items that are already promoted
/// or reserved for promotion with `409 Conflict`).
pub(crate) async fn post_dismiss_feedback(
    State(app): State<Arc<AppState>>,
    captured: CapturedFeedbackTarget,
) -> Response {
    let chamber_id = captured.target.entry.id;
    let dir_pin = captured.target.dir_pin;
    let expected_gen = captured.target.generation;
    let fb_id = captured.fb_id;
    let res = tokio::task::spawn_blocking(move || -> Result<_, (StatusCode, String)> {
        let guard =
            crate::lifecycle::PinnedChamberWriteGuard::acquire_from_pin(&dir_pin, &expected_gen)
                .map_err(map_write_guard_err)?;
        let item = FeedbackFile::dismiss_in_pin(&guard.dir_pin, &fb_id)
            .map_err(map_feedback_err)?
            .ok_or_else(|| {
                (
                    StatusCode::NOT_FOUND,
                    format!("Feedback {fb_id} not found."),
                )
            })?;
        guard
            .verify_after("after dismissing visitor feedback")
            .map_err(map_write_guard_err)?;
        Ok(item)
    })
    .await;

    match res {
        Ok(Ok(item)) => {
            let _ = app.tx.send(SseEvent::StatusChange { chamber_id });
            (StatusCode::OK, Json(json!({ "ok": true, "item": item }))).into_response()
        }
        Ok(Err((status, err))) => (status, Json(json!({ "error": err }))).into_response(),
        Err(join_err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Failed: {join_err}") })),
        )
            .into_response(),
    }
}

/// Owner-only `POST /api/chambers/{id}/feedback/{fb_id}/promote` — durably
/// reserves promotion under `.reset.lock`, creates a scheduled TODO (reusing
/// the daemon-IPC + pinned-fallback TODO helper with the reserved `op_id` for
/// idempotency), reconciles the actual persisted TODO schedule, and marks the
/// feedback item promoted.
pub(crate) async fn post_promote_feedback(
    State(app): State<Arc<AppState>>,
    captured: CapturedFeedbackTarget,
    body: Option<Json<PromoteFeedbackRequest>>,
) -> Response {
    let raw_at = body
        .and_then(|Json(req)| req.at)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_PROMOTE_AT.to_string());
    let now = chrono::Local::now().naive_local();
    let normalized_at = match crate::todo::normalize_wake_input(&raw_at, now) {
        Ok(ts) => ts,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": format!("Invalid schedule time: {err}") })),
            )
                .into_response();
        }
    };

    let chamber_id = captured.target.entry.id;
    let chamber_path = captured.target.path;
    let dir_pin = captured.target.dir_pin;
    let expected_gen = captured.target.generation;
    let fb_id = captured.fb_id;
    let res = tokio::task::spawn_blocking(move || -> Result<_, (StatusCode, String)> {
        // Step 1: Durably reserve promotion under `.reset.lock` (also recovers
        // interrupted feedback CAS), then release `.reset.lock` BEFORE calling
        // `add_chamber_todo_with_op_id` (which follows `.daemon.lock -> .reset.lock`).
        let (existing, op_id, newly_reserved) = {
            let guard = crate::lifecycle::PinnedChamberWriteGuard::acquire_from_pin(
                &dir_pin,
                &expected_gen,
            )
            .map_err(map_write_guard_err)?;
            let reserved = FeedbackFile::reserve_promotion_in_pin(&guard.dir_pin, &fb_id)
                .map_err(map_feedback_err)?
                .ok_or_else(|| {
                    (
                        StatusCode::NOT_FOUND,
                        format!("Feedback {fb_id} not found."),
                    )
                })?;
            guard
                .verify_after("after reserving feedback promotion")
                .map_err(map_write_guard_err)?;
            reserved
        };
        if existing.status == FeedbackStatus::Promoted {
            let todo_id = existing.promoted_todo_id.unwrap_or(0);
            let at = existing
                .promoted_at
                .clone()
                .unwrap_or_else(|| normalized_at.clone());
            return Ok((existing, todo_id, at, false));
        }

        // Step 2: Persist TODO via shared daemon-IPC + pinned-fallback path
        // with the reserved deterministic `op_id` and feedback ID in text so
        // retries/races never duplicate or collapse distinct feedback items.
        let todo_text = format_promoted_todo_text(&fb_id, &existing.author, &existing.text);
        let todo_res = crate::hub::voice::tools::add_chamber_todo_with_op_id(
            &chamber_path,
            Some(&dir_pin),
            &expected_gen,
            &todo_text,
            &normalized_at,
            Some(op_id.clone()),
            Duration::from_secs(3),
            || false,
        );
        let (todo_id, via_daemon) = match todo_res {
            Ok(pair) => pair,
            Err(err) => {
                // Reconcile under `.reset.lock`: if the TODO actually landed,
                // complete promotion; otherwise, if WE created the reservation
                // and the failure is definitely pre-commit (not ambiguous),
                // release the reservation so the open item stays dismissible.
                if let Ok(guard) = crate::lifecycle::PinnedChamberWriteGuard::acquire_from_pin(
                    &dir_pin,
                    &expected_gen,
                ) {
                    if let Ok(Some(committed)) =
                        crate::todo::TodoFile::find_by_op_id_in_pin(&guard.dir_pin, &op_id)
                    {
                        let committed_at = if committed.at.trim().is_empty() {
                            normalized_at.clone()
                        } else {
                            committed.at
                        };
                        let updated = FeedbackFile::mark_promoted_in_pin(
                            &guard.dir_pin,
                            &fb_id,
                            committed.id,
                            &committed_at,
                        )
                        .map_err(map_feedback_err)?
                        .ok_or_else(|| {
                            (
                                StatusCode::NOT_FOUND,
                                format!("Feedback {fb_id} not found."),
                            )
                        })?;
                        guard
                            .verify_after("after reconciling promoted visitor feedback")
                            .map_err(map_write_guard_err)?;
                        let returned_todo_id = updated.promoted_todo_id.unwrap_or(committed.id);
                        let returned_at = updated.promoted_at.clone().unwrap_or(committed_at);
                        return Ok((updated, returned_todo_id, returned_at, false));
                    }
                    if newly_reserved && !is_ambiguous_todo_commit_err(&err) {
                        let _ = FeedbackFile::clear_promotion_reservation_in_pin(
                            &guard.dir_pin,
                            &fb_id,
                            &op_id,
                        );
                    }
                }
                let msg = err.to_string();
                let status = if msg.contains("reset") || msg.contains("deleted") {
                    StatusCode::CONFLICT
                } else {
                    StatusCode::INTERNAL_SERVER_ERROR
                };
                return Err((status, format!("Failed to add TODO: {err}")));
            }
        };

        // Step 3: Reconcile the actual persisted TODO schedule (important when
        // retrying an interrupted promotion later) and mark `Promoted` under
        // `.reset.lock`.
        let guard =
            crate::lifecycle::PinnedChamberWriteGuard::acquire_from_pin(&dir_pin, &expected_gen)
                .map_err(map_write_guard_err)?;
        let actual_at = crate::todo::TodoFile::find_by_op_id_in_pin(&guard.dir_pin, &op_id)
            .ok()
            .flatten()
            .map(|todo| todo.at)
            .filter(|at| !at.trim().is_empty())
            .unwrap_or_else(|| normalized_at.clone());
        let updated =
            FeedbackFile::mark_promoted_in_pin(&guard.dir_pin, &fb_id, todo_id, &actual_at)
                .map_err(map_feedback_err)?
                .ok_or_else(|| {
                    (
                        StatusCode::NOT_FOUND,
                        format!("Feedback {fb_id} not found."),
                    )
                })?;
        guard
            .verify_after("after marking visitor feedback promoted")
            .map_err(map_write_guard_err)?;
        let returned_todo_id = updated.promoted_todo_id.unwrap_or(todo_id);
        let returned_at = updated.promoted_at.clone().unwrap_or(actual_at);
        Ok((updated, returned_todo_id, returned_at, via_daemon))
    })
    .await;

    match res {
        Ok(Ok((item, todo_id, at, via_daemon))) => {
            let _ = app.tx.send(SseEvent::StatusChange { chamber_id });
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "item": item,
                    "todo_id": todo_id,
                    "at": at,
                    "via_daemon": via_daemon,
                })),
            )
                .into_response()
        }
        Ok(Err((status, err))) => (status, Json(json!({ "error": err }))).into_response(),
        Err(join_err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Failed: {join_err}") })),
        )
            .into_response(),
    }
}
