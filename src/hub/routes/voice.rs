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
    extract::{Path as AxumPath, Query, State, WebSocketUpgrade},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
    Extension,
};
use serde::Deserialize;
use serde_json::json;

use crate::hub::auth::{AuthCtx, BearerToken};
use crate::hub::config::OwnerName;
use crate::hub::state::AppState;
use crate::hub::tokens::Role;
use crate::hub::voice::{MintTicketError, VOICE_TICKET_TTL};

/// Maximum single WebSocket frame / message accepted from a voice client.
/// Legitimate PCM frames are 3.2 KiB (100 ms @ 16 kHz) and control JSON frames
/// are under 4 KiB; 64 KiB leaves generous headroom while blocking memory DoS.
const MAX_VOICE_WS_MESSAGE_BYTES: usize = 64 * 1024;

/// Mint a single-use WebSocket upgrade ticket for a voice call in chamber `{id}`.
pub async fn post_voice_ticket(
    State(app): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
    role: Option<Extension<Role>>,
    owner_name: Option<Extension<OwnerName>>,
    bearer: Option<Extension<BearerToken>>,
) -> Response {
    let Some((_path, entry)) = app.resolve(&id) else {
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

    let ticket = match app.voice.mint_ticket(
        entry.id.clone(),
        resolved_role.clone(),
        auth_role,
        caller_name,
        bearer_str,
    ) {
        Ok(t) => t,
        Err(MintTicketError::TooManyActiveSessions) => {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({
                    "error": "A voice call is already active for this link. End the current call before starting another."
                })),
            )
                .into_response();
        }
        Err(MintTicketError::TooManyPendingTickets) => {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({
                    "error": "Too many pending voice connection attempts. Wait a moment and try again."
                })),
            )
                .into_response();
        }
        Err(MintTicketError::Internal(err)) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("could not mint voice ticket: {err}") })),
            )
                .into_response();
        }
    };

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
        return StatusCode::UNAUTHORIZED.into_response();
    };
    // Resolve the chamber first so the ticket is verified against the exact
    // canonical encoded chamber ID (`entry.id`) rather than re-decoding Axum's
    // already-decoded path segment. Unknown chambers still return 401 so
    // unauthenticated callers cannot probe chamber existence.
    let Some((chamber_path, entry)) = app.resolve(&id) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Some(ticket) = app.voice.take_ticket(ticket_token, &entry.id) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };

    // Re-check live token revocation between ticket mint and WS upgrade.
    let auth_ctx = auth_ctx.map(|Extension(ctx)| ctx);
    if let (Some(ref ctx), Some(ref bearer)) = (&auth_ctx, &ticket.bearer) {
        if ctx.resolve(bearer).is_none() {
            return StatusCode::UNAUTHORIZED.into_response();
        }
    }

    let Some(permit) = app.voice.acquire_session(&ticket) else {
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
        Err(rejection) => return rejection.into_response(),
    };

    let chamber_id = entry.id;
    let chamber_name = entry.name;
    ws.max_message_size(MAX_VOICE_WS_MESSAGE_BYTES)
        .max_frame_size(MAX_VOICE_WS_MESSAGE_BYTES)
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
