//! HTTP & WebSocket handlers for `/api/chambers/{id}/voice*`.
//!
//! Authentication flow:
//! 1. Client calls `POST /api/chambers/{id}/voice/ticket` through the normal
//!    bearer-auth + CSRF middleware (`Access::ChamberDiscuss`).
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
use serde::Deserialize;
use serde_json::json;

use crate::call_request::{
    is_valid_request_id, reserve_call_request_leased_checked_with_pin,
    CallRequestChamberChangedError, ClaimOutcome, ClockPair, DeclineOutcome, ReleaseOutcome,
};
use crate::hub::auth::{AuthCtx, BearerToken};
use crate::hub::config::OwnerName;
use crate::hub::state::{AppState, SseEvent};
use crate::hub::tokens::Role;
use crate::hub::voice::{
    release_ticket_reservation, MintTicketError, ResolveVoiceError, VOICE_TICKET_TTL,
};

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
    #[serde(default)]
    agent_id: Option<String>,
}

/// Mint a single-use WebSocket upgrade ticket for a voice call in chamber `{id}`.
///
/// Accepts an optional JSON body `{ "call_request_id": "...", "callback": false }`
/// (owner-only) to claim an agent-initiated call request so the voice session
/// opens with the agent's brief and speaks first.
/// Pre-body voice ticket extractor: captures BOTH the discovery-retained open
/// directory pin AND the live pre-body chamber generation BEFORE Axum collects
/// `body: Bytes`, rejecting pending interrupted resets so a delayed request
/// body can never cross a reset or admit a session onto a half-reset mailbox
/// (Round 81 P2-2).
pub(crate) struct CapturedVoiceTicketTarget {
    pub target: crate::hub::routes::chamber::CapturedChamberTarget,
    pub pre_body_generation: String,
}

impl axum::extract::FromRequestParts<Arc<AppState>> for CapturedVoiceTicketTarget {
    type Rejection = StatusCode;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        let target =
            crate::hub::routes::chamber::CapturedChamberTarget::from_request_parts(parts, state)
                .await?;
        let pin = target.dir_pin.clone();
        let pre_body_generation = tokio::task::spawn_blocking(move || {
            if !pin
                .verify_checked("before reading voice ticket body")
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
            {
                return Err(StatusCode::CONFLICT);
            }
            if crate::lifecycle::has_pending_reset_marker_in_pin(&pin)
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
            {
                return Err(StatusCode::CONFLICT);
            }
            crate::lifecycle::chamber_generation_checked(pin.canonical_path())
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
        })
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)??;
        Ok(Self {
            target,
            pre_body_generation,
        })
    }
}

pub(crate) enum MaybeCapturedVoiceTicketTarget {
    V2 { id: String },
    V1(Box<CapturedVoiceTicketTarget>),
}

impl axum::extract::FromRequestParts<Arc<AppState>> for MaybeCapturedVoiceTicketTarget {
    type Rejection = StatusCode;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        if state.v2().is_some() {
            let AxumPath(id) = AxumPath::<String>::from_request_parts(parts, state)
                .await
                .map_err(|_| StatusCode::BAD_REQUEST)?;
            return Ok(Self::V2 { id });
        }
        Ok(Self::V1(Box::new(
            CapturedVoiceTicketTarget::from_request_parts(parts, state).await?,
        )))
    }
}

pub(crate) async fn post_voice_ticket(
    State(app): State<Arc<AppState>>,
    captured: MaybeCapturedVoiceTicketTarget,
    role: Option<Extension<Role>>,
    owner_name: Option<Extension<OwnerName>>,
    bearer: Option<Extension<BearerToken>>,
    body: Bytes,
) -> Response {
    let captured = match captured {
        MaybeCapturedVoiceTicketTarget::V2 { id } => match app.v2() {
            Some(v2) => {
                return crate::hub::v2::routes::post_voice_ticket(
                    app, v2, id, role, owner_name, bearer, body,
                )
                .await;
            }
            None => return StatusCode::NOT_FOUND.into_response(),
        },
        MaybeCapturedVoiceTicketTarget::V1(c) => *c,
    };
    let target = captured.target;
    let pre_body_generation = captured.pre_body_generation;
    let chamber_path = target.path;
    let entry = target.entry;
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

    // Pre-check admission limits before reserving an outbound call request so a
    // 429 cap error never temporarily takes a ringing call off other devices.
    if let Err(err) = app.voice.check_can_mint(&resolved_role, auth_role.as_ref()) {
        return mint_error_response(err);
    }

    // Verify the open directory pin AND that generation did NOT rotate while
    // collecting `body: Bytes` (and no interrupted reset marker is pending).
    // For outbound call-request reservations, also require the generation to
    // match discovery; for fresh operator-initiated calls, bind strictly to
    // `pre_body_generation` captured BEFORE body collection so fresh
    // post-reset tickets still work while delayed bodies across a reset are
    // rejected with 409 Conflict (Round 68 P2-14, Round 81 P2-2).
    let chamber_dir_pin = target.dir_pin;
    if let Err(err) = chamber_dir_pin.verify("before minting voice ticket") {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "error": format!("Chamber directory unavailable: {err}") })),
        )
            .into_response();
    }
    match crate::lifecycle::has_pending_reset_marker_in_pin(&chamber_dir_pin) {
        Ok(false) => {}
        Ok(true) => {
            return (
                StatusCode::CONFLICT,
                Json(json!({ "error": "Chamber has a pending interrupted reset; retry after recovery." })),
            )
                .into_response();
        }
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("Failed to inspect chamber reset state: {err}") })),
            )
                .into_response();
        }
    }
    let chamber_generation =
        match crate::lifecycle::chamber_generation_checked(chamber_dir_pin.canonical_path()) {
            Ok(gen) => gen,
            Err(err) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(
                        json!({ "error": format!("Failed to inspect chamber generation: {err}") }),
                    ),
                )
                    .into_response();
            }
        };
    if chamber_generation != pre_body_generation {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "error": "Chamber was reset while preparing voice call." })),
        )
            .into_response();
    }
    if parsed_body
        .call_request_id
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty())
        && chamber_generation != target.generation
    {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "error": "Chamber was reset; refresh before answering a call." })),
        )
            .into_response();
    }
    let reservation_ttl_secs = VOICE_TICKET_TTL.as_secs() + 5;

    let (reserved_request, reserved_lease) = if let Some(req_id) = parsed_body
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
        let reserve_path = chamber_path.clone();
        let reserve_pin = chamber_dir_pin.clone();
        let reserve_req_id = req_id.to_string();
        let reserve_gen = chamber_generation.clone();
        let reserve_callback = parsed_body.callback;
        let reserve_res = tokio::task::spawn_blocking(move || {
            reserve_call_request_leased_checked_with_pin(
                &reserve_path,
                &reserve_pin,
                &reserve_req_id,
                Some(&reserve_gen),
                reservation_ttl_secs,
                reserve_callback,
            )
        })
        .await;
        match reserve_res {
            Ok(Ok((ClaimOutcome::Claimed(req), lease))) => (Some(*req), lease),
            Ok(Ok((ClaimOutcome::AlreadyClaimed, _))) => {
                return (
                    StatusCode::CONFLICT,
                    Json(json!({
                        "error": "This call was already answered on another device."
                    })),
                )
                    .into_response();
            }
            Ok(Ok((ClaimOutcome::Declined, _))) => {
                return (
                    StatusCode::CONFLICT,
                    Json(json!({ "error": "This call request was already declined." })),
                )
                    .into_response();
            }
            Ok(Ok((ClaimOutcome::NotFound, _))) => {
                return (
                    StatusCode::NOT_FOUND,
                    Json(json!({ "error": "Call request not found." })),
                )
                    .into_response();
            }
            Ok(Err(err))
                if err
                    .downcast_ref::<CallRequestChamberChangedError>()
                    .is_some() =>
            {
                return (
                    StatusCode::CONFLICT,
                    Json(json!({ "error": format!("{err}") })),
                )
                    .into_response();
            }
            Ok(Err(err)) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "error": format!("Failed to reserve call request: {err}") })),
                )
                    .into_response();
            }
            Err(join_err) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "error": format!("Call reservation task failed: {join_err}") })),
                )
                    .into_response();
            }
        }
    } else {
        (None, None)
    };

    let ticket = match app.voice.mint_ticket_with_leased_request_and_agent(
        entry.id.clone(),
        chamber_path.clone(),
        Some(chamber_dir_pin.clone()),
        Some(chamber_generation.clone()),
        resolved_role.clone(),
        auth_role,
        caller_name,
        bearer_str,
        reserved_request.clone(),
        reserved_lease.clone(),
        Some(selection.agent.id.clone()),
    ) {
        Ok(t) => t,
        Err(err) => {
            if let Some(req) = reserved_request {
                if let Some(res_id) = req.reservation_id {
                    let rel_path = chamber_path.clone();
                    let rel_pin = chamber_dir_pin.clone();
                    let rel_gen = chamber_generation.clone();
                    let rel_id = req.id.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        let _ =
                            crate::call_request::release_call_request_reservation_checked_with_pin(
                                &rel_path,
                                Some(&rel_pin),
                                &rel_id,
                                &res_id,
                                Some(&rel_gen),
                                None,
                            );
                        drop(reserved_lease);
                    })
                    .await;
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
            "agent": selection.agent,
            "voice_agents": selection.all_agents,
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
    if let Some(v2) = app.v2() {
        return crate::hub::v2::routes::get_voice_ws(
            app,
            v2,
            id,
            ticket_token.to_string(),
            auth_ctx,
            ws,
        )
        .await;
    }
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
    let release_ticket_async = |ticket: crate::hub::voice::VoiceTicket,
                                app: Arc<AppState>,
                                cid: String,
                                cname: String| async move {
        let outcome = tokio::task::spawn_blocking(move || release_ticket_reservation(&ticket))
            .await
            .ok()
            .flatten();
        broadcast_release_outcome(&app, &cid, &cname, outcome);
    };
    if let (Some(ref ctx), Some(ref bearer)) = (&auth_ctx, &ticket.bearer) {
        if ctx.resolve(bearer).is_none() {
            eprintln!("[voice:ws] rejected room={}: bearer revoked", entry.name);
            release_ticket_async(ticket, app.clone(), entry.id.clone(), entry.name.clone()).await;
            return StatusCode::UNAUTHORIZED.into_response();
        }
    }

    // Verify pinned chamber directory identity and checked generation
    // (including legitimate empty initial generation `Some("")`) BEFORE
    // admitting the WebSocket so a ticket minted before the first reset or
    // same-path replacement cannot cross into the new chamber (Round 68 P2-14).
    if let Some(ref pin) = ticket.chamber_dir_pin {
        if let Err(err) = pin.verify("admitting voice WebSocket ticket") {
            eprintln!(
                "[voice:ws] rejected room={}: chamber directory replaced or deleted since ticket issuance ({err:#})",
                entry.name
            );
            release_ticket_async(ticket, app.clone(), entry.id.clone(), entry.name.clone()).await;
            return (
                StatusCode::CONFLICT,
                Json(json!({
                    "error": "Chamber directory was deleted or replaced; request a fresh voice ticket."
                })),
            )
                .into_response();
        }
        match crate::lifecycle::has_pending_reset_marker_in_pin(pin) {
            Ok(false) => {}
            Ok(true) => {
                eprintln!(
                    "[voice:ws] rejected room={}: chamber has a pending interrupted reset",
                    entry.name
                );
                release_ticket_async(ticket, app.clone(), entry.id.clone(), entry.name.clone())
                    .await;
                return (
                    StatusCode::CONFLICT,
                    Json(json!({
                        "error": "Chamber has a pending interrupted reset; retry after recovery."
                    })),
                )
                    .into_response();
            }
            Err(err) => {
                eprintln!(
                    "[voice:ws] rejected room={}: failed to inspect chamber reset state ({err:#})",
                    entry.name
                );
                release_ticket_async(ticket, app.clone(), entry.id.clone(), entry.name.clone())
                    .await;
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({
                        "error": "Chamber reset state is unreadable."
                    })),
                )
                    .into_response();
            }
        }
        if let Some(ref expected_gen) = ticket.chamber_generation {
            match crate::lifecycle::chamber_generation_checked(pin.canonical_path()) {
                Ok(cur_gen) if cur_gen == *expected_gen => {}
                Ok(_) => {
                    eprintln!(
                        "[voice:ws] rejected room={}: chamber generation rotated since ticket issuance",
                        entry.name
                    );
                    release_ticket_async(ticket, app.clone(), entry.id.clone(), entry.name.clone())
                        .await;
                    return (
                        StatusCode::CONFLICT,
                        Json(json!({
                            "error": "Chamber was reset since ticket issuance; request a fresh voice ticket."
                        })),
                    )
                        .into_response();
                }
                Err(err) => {
                    eprintln!(
                        "[voice:ws] rejected room={}: chamber generation unreadable ({err:#})",
                        entry.name
                    );
                    release_ticket_async(ticket, app.clone(), entry.id.clone(), entry.name.clone())
                        .await;
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({
                            "error": "Chamber generation state is unreadable."
                        })),
                    )
                        .into_response();
                }
            }
        }
    }

    let Some(permit) = app.voice.acquire_session(&ticket) else {
        eprintln!(
            "[voice:ws] rejected room={}: active call concurrency cap reached",
            entry.name
        );
        release_ticket_async(ticket, app.clone(), entry.id.clone(), entry.name.clone()).await;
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
            release_ticket_async(ticket, app.clone(), entry.id.clone(), entry.name.clone()).await;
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
/// rings along the way. Blocking call-request locks/IO run on Tokio's blocking
/// pool so a slow reset or clean never stalls async workers (Round 77 P2-5).
pub async fn get_ringing_calls(State(app): State<Arc<AppState>>) -> Response {
    if let Some(v2) = app.v2() {
        return crate::hub::v2::routes::get_ringing_calls(v2).await;
    }
    let require_registered = app.discovery_options.include_registry;
    let entries: Vec<_> = {
        let idx = app.chambers.read().unwrap_or_else(|e| e.into_inner());
        idx.values()
            .filter(|e| !e.archived)
            .filter_map(|e| {
                let pin = e.dir_pin.clone()?;
                let gen = e.generation.clone()?;
                Some((e.id.clone(), e.name.clone(), e.path.clone(), pin, gen))
            })
            .collect()
    };
    let app_for_poll = app.clone();
    let polled = tokio::task::spawn_blocking(move || {
        let mut results = Vec::with_capacity(entries.len());
        for (chamber_id, chamber_name, path, pin, expected_gen) in entries {
            let still_eligible = || -> anyhow::Result<bool> {
                if !app_for_poll.is_active_unarchived_chamber(
                    &chamber_id,
                    &path,
                    &pin,
                    &expected_gen,
                ) {
                    return Ok(false);
                }
                crate::registry::check_chamber_membership_with_pin(&pin, require_registered, true)
            };
            if let Ok(Some((ringing, expired, now, poll_utc_ms))) =
                crate::call_request::list_ringing_now_with_utc_checked_with_pin(
                    &path,
                    Some(&pin),
                    Some(expected_gen.as_str()),
                    Some(&still_eligible),
                )
            {
                if !app_for_poll.is_active_unarchived_chamber(
                    &chamber_id,
                    &path,
                    &pin,
                    &expected_gen,
                ) {
                    continue;
                }
                // Use the paired UTC sample captured alongside `now` inside
                // `list_ringing_now_with_utc_checked_with_pin` so slow lock
                // waits on later chambers never extend earlier chambers'
                // advertised deadlines (Round 78 P2-10, Round 86 P2-17).
                let ringing_with_deadlines: Vec<_> = ringing
                    .into_iter()
                    .map(|req| {
                        let deadline_ms = req.expires_at_utc_ms_at(now, poll_utc_ms);
                        (req, deadline_ms)
                    })
                    .collect();
                results.push((
                    chamber_id,
                    chamber_name,
                    path,
                    pin,
                    expected_gen,
                    ringing_with_deadlines,
                    expired,
                ));
            }
        }
        results
    })
    .await
    .unwrap_or_default();

    let emit_utc_ms = chrono::Utc::now().timestamp_millis();
    let mut calls = Vec::new();
    for (chamber_id, chamber_name, path, pin, expected_gen, ringing, expired) in polled {
        if !app.is_active_unarchived_chamber(&chamber_id, &path, &pin, &expected_gen) {
            continue;
        }
        for req in expired {
            let _ = app.tx.send(SseEvent::CallClaimed {
                chamber_id: chamber_id.clone(),
                request_id: req.id,
                reason: "expired".to_string(),
            });
        }
        for (req, expires_at_ms) in ringing {
            if expires_at_ms <= emit_utc_ms {
                continue;
            }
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
    (StatusCode::OK, Json(json!({ "calls": calls }))).into_response()
}

/// Owner-only `POST /api/chambers/{id}/calls/requests/{req_id}/decline` —
/// declines a ringing call request, dismisses it on all owner devices via SSE,
/// and leaves a short note in the chamber inbox so the agent knows.
pub async fn post_decline_call_request(
    State(app): State<Arc<AppState>>,
    AxumPath((id, req_id)): AxumPath<(String, String)>,
) -> Response {
    if let Some(v2) = app.v2() {
        return crate::hub::v2::routes::post_decline_call_request(v2, id, req_id).await;
    }
    let target = match crate::hub::routes::chamber::CapturedChamberTarget::resolve(&app, &id) {
        Ok(target) => target,
        Err(status) => return status.into_response(),
    };
    let entry = target.entry;
    if !is_valid_request_id(&req_id) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Invalid call_request_id." })),
        )
            .into_response();
    }
    let dir_pin = target.dir_pin;
    let expected_gen = target.generation;
    let result = tokio::task::spawn_blocking(move || {
        crate::call_request::decline_call_request_with_notify_checked_with_pin(
            dir_pin.canonical_path(),
            &dir_pin,
            &req_id,
            &expected_gen,
        )
    })
    .await;
    match result {
        Ok(Ok((DeclineOutcome::Declined(req), written_msg))) => {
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
        Ok(Ok((DeclineOutcome::NotRinging, _))) => (
            StatusCode::CONFLICT,
            Json(json!({ "error": "This call request is no longer ringing." })),
        )
            .into_response(),
        Ok(Ok((DeclineOutcome::NotFound, _))) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Call request not found." })),
        )
            .into_response(),
        Ok(Err(err)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Failed to decline call request: {err}") })),
        )
            .into_response(),
        Err(join_err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Decline task failed: {join_err}") })),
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
    if let Some(v2) = app.v2() {
        return crate::hub::v2::routes::post_dismiss_call_request(v2, id, req_id).await;
    }
    let target = match crate::hub::routes::chamber::CapturedChamberTarget::resolve(&app, &id) {
        Ok(target) => target,
        Err(status) => return status.into_response(),
    };
    let entry = target.entry;
    if !is_valid_request_id(&req_id) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Invalid call request ID." })),
        )
            .into_response();
    }
    let dir_pin = target.dir_pin;
    let expected_gen = target.generation;
    let result = tokio::task::spawn_blocking(move || {
        crate::call_request::dismiss_call_request_checked_with_pin(
            dir_pin.canonical_path(),
            &dir_pin,
            &req_id,
            &expected_gen,
        )
    })
    .await;
    match result {
        Ok(Ok(true)) => {
            let _ = app.tx.send(SseEvent::StatusChange {
                chamber_id: entry.id,
            });
            (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
        }
        Ok(Ok(false)) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Call request not found." })),
        )
            .into_response(),
        Ok(Err(err)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Failed to dismiss call request: {err}") })),
        )
            .into_response(),
        Err(join_err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Dismiss task failed: {join_err}") })),
        )
            .into_response(),
    }
}

pub(crate) async fn get_my_calls(
    State(app): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
    bearer: Option<Extension<BearerToken>>,
) -> Response {
    match app.v2() {
        Some(v2) => crate::hub::v2::routes::get_my_calls(app, v2, id, bearer).await,
        None => (StatusCode::OK, Json(json!({ "calls": [] }))).into_response(),
    }
}

pub(crate) async fn get_my_call_transcript(
    State(app): State<Arc<AppState>>,
    AxumPath((id, call_id)): AxumPath<(String, String)>,
    bearer: Option<Extension<BearerToken>>,
) -> Response {
    match app.v2() {
        Some(v2) => {
            crate::hub::v2::routes::get_my_call_transcript(app, v2, id, call_id, bearer).await
        }
        None => StatusCode::NOT_FOUND.into_response(),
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
    let clock = ClockPair::now();
    match outcome {
        Some(ReleaseOutcome::RestoredRinging(req)) => {
            let expires_at_ms = req.expires_at_utc_ms_pair(clock);
            if expires_at_ms > clock.utc_ms {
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
            }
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
