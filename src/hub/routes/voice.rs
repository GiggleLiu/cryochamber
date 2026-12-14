//! HTTP & WebSocket handlers for `/api/chambers/{id}/voice*`.
//!
//! Authentication flow:
//! 1. Client calls `POST /api/chambers/{id}/voice/ticket` through the normal
//!    bearer-auth + CSRF middleware (`Access::ChamberRead`).
//! 2. Server mints a 30-second single-use ticket bound to `(chamber_id, role,
//!    bearer)`.
//! 3. Client opens `GET /api/chambers/{id}/voice?ticket=<hex>`. Because browser
//!    `WebSocket` cannot attach an `Authorization` header, this route validates
//!    and consumes the single-use ticket before upgrading — missing, expired,
//!    revoked, or wrong-chamber tickets fail closed with `401 Unauthorized`.

use std::sync::Arc;

use axum::{
    body::Bytes,
    extract::{Path as AxumPath, Query, State, WebSocketUpgrade},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
    Extension,
};
use chrono::Local;
use serde::Deserialize;
use serde_json::json;

use crate::call_request::{
    decline_call_request_with_notify, dismiss_call_request, is_valid_request_id, list_ringing,
    release_call_request_reservation, reserve_call_request, ClaimOutcome, DeclineOutcome,
    ReleaseOutcome,
};
use crate::hub::auth::{AuthCtx, BearerToken};
use crate::hub::config::OwnerName;
use crate::hub::state::{AppState, SseEvent};
use crate::hub::tokens::Role;
use crate::hub::voice::{release_ticket_reservation, MintTicketError, VOICE_TICKET_TTL};

/// Maximum single WebSocket frame / message accepted from a voice client.
/// Legitimate PCM frames are 3.2 KiB (100 ms @ 16 kHz) and control JSON frames
/// are under 4 KiB; 64 KiB leaves generous headroom while blocking memory DoS.
const MAX_VOICE_WS_MESSAGE_BYTES: usize = 64 * 1024;

#[derive(Debug, Default, Deserialize)]
struct VoiceTicketBody {
    #[serde(default)]
    call_request_id: Option<String>,
    #[serde(default)]
    callback: bool,
}

/// Mint a single-use WebSocket upgrade ticket for a voice call in chamber `{id}`.
///
/// Accepts an optional JSON body `{ "call_request_id": "...", "callback": false }`
/// (owner-only) to claim an agent-initiated call request so the voice session
/// opens with the agent's brief and speaks first.
pub async fn post_voice_ticket(
    State(app): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
    role: Option<Extension<Role>>,
    owner_name: Option<Extension<OwnerName>>,
    bearer: Option<Extension<BearerToken>>,
    body: Bytes,
) -> Response {
    let Some((chamber_path, entry)) = app.resolve(&id) else {
        return StatusCode::NOT_FOUND.into_response();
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
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "Invalid JSON body for voice ticket request." })),
                )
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
    let max_secs = app
        .voice
        .load_config()
        .ok()
        .flatten()
        .and_then(|cfg| cfg.max_call_secs_for_role(&resolved_role));

    // Pre-check admission limits before reserving an outbound call request so a
    // 429 cap error never temporarily takes a ringing call off other devices.
    if let Err(err) = app.voice.check_can_mint(&resolved_role, auth_role.as_ref()) {
        return mint_error_response(err);
    }

    let chamber_generation = crate::lifecycle::chamber_generation(&chamber_path);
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
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "Invalid call_request_id." })),
            )
                .into_response();
        }
        match reserve_call_request(
            &chamber_path,
            req_id,
            Local::now().naive_local(),
            reservation_ttl_secs,
            parsed_body.callback,
        ) {
            Ok(ClaimOutcome::Claimed(req)) => Some(*req),
            Ok(ClaimOutcome::AlreadyClaimed) => {
                return (
                    StatusCode::CONFLICT,
                    Json(json!({
                        "error": "This call was already answered on another device."
                    })),
                )
                    .into_response();
            }
            Ok(ClaimOutcome::Declined) => {
                return (
                    StatusCode::CONFLICT,
                    Json(json!({ "error": "This call request was already declined." })),
                )
                    .into_response();
            }
            Ok(ClaimOutcome::NotFound) => {
                return (
                    StatusCode::NOT_FOUND,
                    Json(json!({ "error": "Call request not found." })),
                )
                    .into_response();
            }
            Err(err) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "error": format!("Failed to reserve call request: {err}") })),
                )
                    .into_response();
            }
        }
    } else {
        None
    };

    let ticket = match app.voice.mint_ticket_with_request(
        entry.id.clone(),
        chamber_path.clone(),
        chamber_generation,
        resolved_role.clone(),
        auth_role,
        caller_name,
        bearer_str,
        reserved_request.clone(),
    ) {
        Ok(t) => t,
        Err(err) => {
            if let Some(ref req) = reserved_request {
                if let Some(ref res_id) = req.reservation_id {
                    let _ = release_call_request_reservation(
                        &chamber_path,
                        &req.id,
                        res_id,
                        Local::now().naive_local(),
                    );
                }
            }
            return mint_error_response(err);
        }
    };

    if let Some(ref req) = reserved_request {
        let _ = app.tx.send(SseEvent::CallClaimed {
            chamber_id: entry.id.clone(),
            request_id: req.id.clone(),
            reason: "answered".to_string(),
        });
        let _ = app.tx.send(SseEvent::StatusChange {
            chamber_id: entry.id.clone(),
        });
    }

    eprintln!(
        "[voice:ticket] minted room={} outbound_req={} callback={}",
        entry.name,
        reserved_request.is_some(),
        parsed_body.callback,
    );
    let encoded_id = urlencoding::encode(&entry.id);
    (
        StatusCode::OK,
        Json(json!({
            "ticket": ticket,
            "expires_in": VOICE_TICKET_TTL.as_secs(),
            "ws_path": format!("/api/chambers/{encoded_id}/voice?ticket={ticket}"),
            "access": resolved_role.access_label(),
            "can_act": resolved_role.can_act(),
            "max_secs": max_secs,
        })),
    )
        .into_response()
}

#[derive(Deserialize)]
pub struct VoiceWsQuery {
    ticket: Option<String>,
}

/// Upgrade to a live 1-on-1 voice WebSocket session after consuming a valid
/// single-use ticket.
pub async fn get_voice_ws(
    ws: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
    State(app): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
    Query(query): Query<VoiceWsQuery>,
    auth_ctx: Option<Extension<Arc<AuthCtx>>>,
) -> Response {
    let Some(ticket_token) = query.ticket.as_deref().filter(|t| !t.is_empty()) else {
        eprintln!("[voice:ws] rejected: missing ticket");
        return StatusCode::UNAUTHORIZED.into_response();
    };
    // Resolve the chamber first so the ticket is verified against the exact
    // canonical encoded chamber ID (`entry.id`) rather than re-decoding Axum's
    // already-decoded path segment. Unknown chambers still return 401 so
    // unauthenticated callers cannot probe chamber existence.
    let Some((chamber_path, entry)) = app.resolve(&id) else {
        eprintln!("[voice:ws] rejected: unknown chamber id");
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Some(ticket) = app.voice.take_ticket(ticket_token, &entry.id) else {
        eprintln!(
            "[voice:ws] rejected room={}: invalid, expired, or already-used ticket",
            entry.name
        );
        return StatusCode::UNAUTHORIZED.into_response();
    };

    // Re-check live token revocation between ticket mint and WS upgrade.
    let auth_ctx = auth_ctx.map(|Extension(ctx)| ctx);
    if let (Some(ref ctx), Some(ref bearer)) = (&auth_ctx, &ticket.bearer) {
        if ctx.resolve(bearer).is_none() {
            eprintln!("[voice:ws] rejected room={}: bearer revoked", entry.name);
            broadcast_release_outcome(
                &app,
                &entry.id,
                &entry.name,
                release_ticket_reservation(&ticket),
            );
            return StatusCode::UNAUTHORIZED.into_response();
        }
    }

    let Some(permit) = app.voice.acquire_session(&ticket) else {
        eprintln!(
            "[voice:ws] rejected room={}: active call concurrency cap reached",
            entry.name
        );
        broadcast_release_outcome(
            &app,
            &entry.id,
            &entry.name,
            release_ticket_reservation(&ticket),
        );
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({
                "error": "Voice call concurrency limit reached for this credential."
            })),
        )
            .into_response();
    };

    let ws = match ws {
        Ok(ws) => ws,
        Err(rejection) => {
            eprintln!(
                "[voice:ws] rejected room={}: websocket upgrade failed ({rejection})",
                entry.name
            );
            broadcast_release_outcome(
                &app,
                &entry.id,
                &entry.name,
                release_ticket_reservation(&ticket),
            );
            return rejection.into_response();
        }
    };

    let chamber_id = entry.id;
    let chamber_name = entry.name;
    let ws_corr = uuid::Uuid::new_v4().to_string();
    let corr_short = ws_corr[..8].to_string();
    let corr_for_fail = corr_short.clone();
    let corr_for_sess = corr_short.clone();
    let ticket_for_fail = ticket.clone();
    let app_for_fail = app.clone();
    let id_for_fail = chamber_id.clone();
    let name_for_fail = chamber_name.clone();
    eprintln!(
        "[voice:ws:{corr_short}] upgrading room={chamber_name} outbound_req={}",
        ticket.call_request.is_some()
    );
    ws.max_message_size(MAX_VOICE_WS_MESSAGE_BYTES)
        .max_frame_size(MAX_VOICE_WS_MESSAGE_BYTES)
        .on_failed_upgrade(move |err| {
            eprintln!(
                "[voice:ws:{corr_for_fail}] async upgrade failed room={name_for_fail}: {err}"
            );
            tokio::task::spawn_blocking(move || {
                let outcome = release_ticket_reservation(&ticket_for_fail);
                broadcast_release_outcome(&app_for_fail, &id_for_fail, &name_for_fail, outcome);
            });
        })
        .on_upgrade(move |socket| {
            eprintln!("[voice:ws:{corr_for_sess}] upgrade completed room={chamber_name}");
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

/// Owner-only `GET /api/calls/ringing` — returns all currently ringing
/// agent-initiated call requests across active chambers, expiring any stale
/// rings along the way.
pub async fn get_ringing_calls(State(app): State<Arc<AppState>>) -> Response {
    let entries: Vec<_> = {
        let idx = app.chambers.read().unwrap_or_else(|e| e.into_inner());
        idx.values()
            .filter(|e| !e.archived)
            .map(|e| (e.id.clone(), e.name.clone(), e.path.clone()))
            .collect()
    };
    let now = Local::now().naive_local();
    let mut calls = Vec::new();
    for (chamber_id, chamber_name, path) in entries {
        if let Ok((ringing, expired)) = list_ringing(&path, now) {
            for req in expired {
                let _ = app.tx.send(SseEvent::CallClaimed {
                    chamber_id: chamber_id.clone(),
                    request_id: req.id,
                    reason: "expired".to_string(),
                });
            }
            for req in ringing {
                let expires_at_ms = req.expires_at_utc_ms(now);
                calls.push(json!({
                    "chamber_id": chamber_id,
                    "chamber_name": chamber_name,
                    "request_id": req.id,
                    "subject": req.subject,
                    "brief": req.brief,
                    "files": req.files,
                    "urgency": req.urgency.as_str(),
                    "created_at": req.created_at,
                    "expires_at": req.expires_at,
                    "expires_at_ms": expires_at_ms,
                }));
            }
        }
    }
    (StatusCode::OK, Json(json!({ "calls": calls }))).into_response()
}

/// Owner-only `POST /api/chambers/{id}/calls/requests/{req_id}/decline` —
/// declines a ringing call request, dismisses it on all owner devices via SSE,
/// and leaves a short note in the chamber inbox so the agent knows.
pub async fn post_decline_call_request(
    State(app): State<Arc<AppState>>,
    AxumPath((id, req_id)): AxumPath<(String, String)>,
) -> Response {
    let Some((chamber_path, entry)) = app.resolve(&id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !is_valid_request_id(&req_id) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Invalid call_request_id." })),
        )
            .into_response();
    }
    let now = Local::now().naive_local();
    match decline_call_request_with_notify(&chamber_path, &req_id, now) {
        Ok((DeclineOutcome::Declined(req), written_msg)) => {
            let _ = app.tx.send(SseEvent::CallClaimed {
                chamber_id: entry.id.clone(),
                request_id: req.id.clone(),
                reason: "declined".to_string(),
            });
            if let Some((written, msg)) = written_msg {
                let msg_id = crate::chamber_status::message_id_for_path("inbox", &written);
                let _ = app.tx.send(SseEvent::NewMessage {
                    id: msg_id,
                    chamber_id: entry.id.clone(),
                    direction: "inbox".into(),
                    from: msg.from,
                    subject: msg.subject,
                    body: msg.body,
                    timestamp: msg.timestamp.format("%Y-%m-%dT%H:%M:%S").to_string(),
                    is_question: false,
                    thread_id: None,
                    shared_from: None,
                    kind: None,
                    call_meta: None,
                    call_request: None,
                });
            }
            let _ = app.tx.send(SseEvent::StatusChange {
                chamber_id: entry.id,
            });
            (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
        }
        Ok((DeclineOutcome::NotRinging, _)) => (
            StatusCode::CONFLICT,
            Json(json!({ "error": "This call request is no longer ringing." })),
        )
            .into_response(),
        Ok((DeclineOutcome::NotFound, _)) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Call request not found." })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Failed to decline call request: {err}") })),
        )
            .into_response(),
    }
}

/// Owner-only `POST /api/chambers/{id}/calls/requests/{req_id}/dismiss` —
/// acknowledges and clears a missed or declined call notification without
/// requiring a callback.
pub async fn post_dismiss_call_request(
    State(app): State<Arc<AppState>>,
    AxumPath((id, req_id)): AxumPath<(String, String)>,
) -> Response {
    let Some((chamber_path, entry)) = app.resolve(&id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !is_valid_request_id(&req_id) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Invalid call request ID." })),
        )
            .into_response();
    }
    let now = Local::now().naive_local();
    match dismiss_call_request(&chamber_path, &req_id, now) {
        Ok(true) => {
            let _ = app.tx.send(SseEvent::StatusChange {
                chamber_id: entry.id,
            });
            (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
        }
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Call request not found." })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Failed to dismiss call request: {err}") })),
        )
            .into_response(),
    }
}

fn mint_error_response(err: MintTicketError) -> Response {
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
        MintTicketError::Internal(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("could not mint voice ticket: {err}") })),
        )
            .into_response(),
    }
}

fn broadcast_release_outcome(
    app: &AppState,
    chamber_id: &str,
    chamber_name: &str,
    outcome: Option<ReleaseOutcome>,
) {
    let now = Local::now().naive_local();
    match outcome {
        Some(ReleaseOutcome::RestoredRinging(req)) => {
            let expires_at_ms = req.expires_at_utc_ms(now);
            let _ = app.tx.send(SseEvent::CallRing {
                chamber_id: chamber_id.to_string(),
                chamber_name: chamber_name.to_string(),
                request_id: req.id,
                subject: req.subject,
                brief: req.brief,
                files: req.files,
                urgency: req.urgency.as_str().to_string(),
                created_at: req.created_at,
                expires_at: req.expires_at,
                expires_at_ms,
            });
            let _ = app.tx.send(SseEvent::StatusChange {
                chamber_id: chamber_id.to_string(),
            });
        }
        Some(ReleaseOutcome::ExpiredToMissed(req)) => {
            let _ = app.tx.send(SseEvent::CallClaimed {
                chamber_id: chamber_id.to_string(),
                request_id: req.id,
                reason: "expired".to_string(),
            });
            let _ = app.tx.send(SseEvent::StatusChange {
                chamber_id: chamber_id.to_string(),
            });
        }
        Some(ReleaseOutcome::RestoredOther(_)) => {
            let _ = app.tx.send(SseEvent::StatusChange {
                chamber_id: chamber_id.to_string(),
            });
        }
        Some(ReleaseOutcome::NotMatching) | None => {}
    }
}
