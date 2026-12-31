//! Owner-only invite management + whoami. The auth middleware (default-deny)
//! already restricts `/api/tokens*` to the owner; handlers here only do the
//! work. Token strings appear in exactly one response: creation.

use std::sync::Arc;

use axum::{
    extract::{Path as AxumPath, State},
    http::StatusCode,
    response::Json,
    Extension,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::hub::auth::{AuthCtx, MutateError};
use crate::hub::state::AppState;
use crate::hub::tokens::{InviteAccess, Role};

/// Map a failed transaction onto a status code. `rejected` is the handler's own
/// "this request was invalid" code; a persistence failure is always 500 — and,
/// because the mutation never reached memory either, a retry starts from the
/// same state rather than from a half-applied one.
fn mutate_status(err: MutateError, rejected: StatusCode) -> StatusCode {
    match err {
        MutateError::Rejected(_) => rejected,
        MutateError::Persist(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

/// Who am I? Drives the UI's owner-vs-guest chrome and tells the console
/// which hub version it is talking to (the console ships inside the binary,
/// so this is also the console's version). In open (loopback) mode no auth
/// layer runs, so there is no `Role` extension and the local user — who
/// already has shell access to the machine — is the owner. The owner's `name`
/// is the server-decided sender name, so the client can tell its own messages
/// apart without guessing.
pub async fn get_whoami(
    State(app): State<Arc<AppState>>,
    role: Option<Extension<Role>>,
    owner_name: Option<Extension<crate::hub::config::OwnerName>>,
) -> Json<Value> {
    let version = env!("CARGO_PKG_VERSION");
    let voice_agents = app.voice.list_agents();
    let voice_enabled = app.voice_enabled();
    match role {
        Some(Extension(Role::Invite {
            name,
            chambers,
            access,
        })) => {
            let capabilities = json!({
                "visitor_isolated": true,
                "collaborator_todos": true,
                "visitor_call_history": app.v2().is_some(),
                "voice_agent_switching": true,
            });
            Json(json!({
                "role": "invite",
                "access": access.as_str(),
                "name": name,
                "chambers": chambers,
                "hub_version": version,
                "voice_enabled": voice_enabled,
                "voice_agents": voice_agents,
                "capabilities": capabilities,
            }))
        }
        _ => {
            let name = owner_name
                .map(|Extension(crate::hub::config::OwnerName(n))| n)
                .unwrap_or_else(|| "human".into());
            let raw_default = app
                .default_agent
                .read()
                .map(|agent| agent.clone())
                .unwrap_or_else(|_| crate::config::default_agent());
            let default_agent = app.worker_agents.effective_default_agent(&raw_default);
            let extra_bin = app
                .v2()
                .and_then(|v2| {
                    v2.supervisor
                        .effective_extra_bin_dir()
                        .map(std::path::Path::to_path_buf)
                })
                .or_else(crate::hub::lifecycle::cryo_bin_dir);
            let worker_agents = app
                .worker_agents
                .list_infos(&default_agent, extra_bin.as_deref());
            let capabilities = json!({
                "visitor_isolated": true,
                "collaborator_todos": true,
                "visitor_call_history": app.v2().is_some(),
                "voice_agent_switching": true,
                "worker_agent_profiles": true,
            });
            Json(json!({
                "role": "owner",
                "access": "owner",
                "name": name,
                "hub_version": version,
                "voice_enabled": voice_enabled,
                "voice_agents": voice_agents,
                "worker_agents": worker_agents,
                "capabilities": capabilities,
            }))
        }
    }
}

pub async fn get_tokens(ctx: Option<Extension<Arc<AuthCtx>>>) -> Result<Json<Value>, StatusCode> {
    let ctx = ctx.ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    if let Some(db) = ctx.v2_db() {
        let records = db
            .run_blocking(|db| db.list_invites(true))
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        let invites: Vec<Value> = records
            .into_iter()
            .map(|i| {
                json!({
                    "name": i.name,
                    "chambers": i.chambers,
                    "access": i.role,
                    "created_at": i.created_at,
                    "revoked_at": i.revoked_at,
                })
            })
            .collect();
        return Ok(Json(json!({ "invites": invites })));
    }
    // `with_store` picks up invites the CLI created in another process, so the
    // list is not a stale snapshot from server start.
    let invites = ctx.with_store(|store| {
        // Field-by-field, never `serde_json::to_value(invite)` — the struct
        // carries the secret and a blanket serialization would leak it here.
        store
            .invites
            .iter()
            .map(|i| {
                json!({
                    "name": i.name,
                    "chambers": i.chambers,
                    "access": i.access.as_str(),
                    "created_at": i.created_at,
                    "revoked_at": i.revoked_at,
                })
            })
            .collect::<Vec<Value>>()
    });
    Ok(Json(json!({ "invites": invites })))
}

#[derive(Deserialize)]
pub struct CreateTokenRequest {
    name: String,
    #[serde(default)]
    chambers: Vec<String>,
    #[serde(default)]
    access: InviteAccess,
}

pub async fn post_token(
    ctx: Option<Extension<Arc<AuthCtx>>>,
    Json(req): Json<CreateTokenRequest>,
) -> Result<Json<Value>, StatusCode> {
    let ctx = ctx.ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    if let Some(db) = ctx.v2_db() {
        let name = req.name;
        let raw_chambers = req.chambers;
        let access = req.access;
        let (rec, raw_token) = db
            .run_blocking(move |db| {
                if raw_chambers.is_empty() {
                    return Err(crate::db::DbError::Validation(
                        "invite must grant access to at least one chamber".into(),
                    ));
                }
                let mut resolved_ids = Vec::with_capacity(raw_chambers.len());
                for ch_ref in &raw_chambers {
                    let decoded = crate::hub::auth::decode_chamber_id(ch_ref);
                    let chamber = db.resolve_chamber(&decoded)?.ok_or_else(|| {
                        crate::db::DbError::Validation(format!("chamber '{ch_ref}' not found"))
                    })?;
                    if !resolved_ids.contains(&chamber.id) {
                        resolved_ids.push(chamber.id);
                    }
                }
                db.create_invite(&name, &resolved_ids, access)
            })
            .await
            .map_err(|e| match e {
                crate::db::DbError::Validation(_) | crate::db::DbError::Conflict(_) => {
                    StatusCode::BAD_REQUEST
                }
                _ => StatusCode::INTERNAL_SERVER_ERROR,
            })?;
        return Ok(Json(json!({
            "ok": true,
            "name": rec.name,
            "access": rec.role,
            "visitor_isolated": true,
            "token": raw_token,
            "link_fragment": format!("#invite={}", raw_token),
        })));
    }
    let invite = ctx
        .mutate(|store| store.create_invite_with_access(&req.name, req.chambers, req.access))
        .map_err(|e| mutate_status(e, StatusCode::BAD_REQUEST))?;
    Ok(Json(json!({
        "ok": true,
        "name": invite.name,
        "access": invite.access.as_str(),
        "visitor_isolated": true,
        "token": invite.token,
        "link_fragment": format!("#invite={}", invite.token),
    })))
}

pub async fn post_revoke(
    ctx: Option<Extension<Arc<AuthCtx>>>,
    AxumPath(name): AxumPath<String>,
) -> Result<Json<Value>, StatusCode> {
    let ctx = ctx.ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    if let Some(db) = ctx.v2_db() {
        let revoked = db
            .run_blocking(move |db| db.revoke_invite_by_name(&name))
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        if !revoked {
            return Err(StatusCode::NOT_FOUND);
        }
        return Ok(Json(json!({ "ok": true })));
    }
    ctx.mutate(|store| {
        anyhow::ensure!(store.revoke(&name), "no active invite named '{name}'");
        Ok(())
    })
    .map_err(|e| mutate_status(e, StatusCode::NOT_FOUND))?;
    Ok(Json(json!({ "ok": true })))
}

#[cfg(test)]
#[path = "../../unit_tests/hub/routes/tokens_api.rs"]
mod tests;
