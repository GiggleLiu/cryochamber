//! Owner-only HTTP handlers for Web Push subscriptions (`/api/push/*`).
//!
//! All routes under `/api/push/*` are automatically `Access::OwnerOnly` via
//! `hub::auth::classify`'s fail-closed default.

use std::sync::Arc;

use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use serde::Deserialize;
use serde_json::json;

use crate::hub::state::AppState;

/// `GET /api/push/vapid-key` — return the hub's base64url P-256 VAPID public
/// key (auto-generated on first call) and active subscription count.
pub async fn get_vapid_key(State(app): State<Arc<AppState>>) -> Response {
    if let Some(v2) = app.v2() {
        return crate::hub::v2::routes::get_vapid_key(app, v2).await;
    }
    let owner_gen = app.owner_generation();
    match app.push.vapid_public_info_for_owner(owner_gen.as_deref()) {
        Ok((public_key, subscription_count)) => (
            StatusCode::OK,
            Json(json!({
                "public_key": public_key,
                "subscription_count": subscription_count,
            })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Failed to load VAPID key: {err}") })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
pub struct SubscribeKeys {
    p256dh: String,
    auth: String,
}

#[derive(Deserialize)]
pub struct SubscribeBody {
    endpoint: String,
    keys: SubscribeKeys,
    #[serde(default)]
    label: Option<String>,
}

/// `POST /api/push/subscribe` — register or update an owner browser/PWA Web
/// Push subscription.
pub async fn post_subscribe(
    State(app): State<Arc<AppState>>,
    Json(body): Json<SubscribeBody>,
) -> Response {
    if let Some(v2) = app.v2() {
        return crate::hub::v2::routes::post_subscribe(
            app,
            v2,
            body.endpoint,
            body.keys.p256dh,
            body.keys.auth,
            body.label,
        )
        .await;
    }
    let owner_gen = app.owner_generation();
    match app.push.subscribe_for_owner(
        &body.endpoint,
        &body.keys.p256dh,
        &body.keys.auth,
        body.label,
        owner_gen,
    ) {
        Ok(count) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "subscription_count": count })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("{err}") })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
pub struct UnsubscribeBody {
    endpoint: String,
}

/// `POST /api/push/unsubscribe` — remove an owner Web Push subscription.
pub async fn post_unsubscribe(
    State(app): State<Arc<AppState>>,
    Json(body): Json<UnsubscribeBody>,
) -> Response {
    if let Some(v2) = app.v2() {
        return crate::hub::v2::routes::post_unsubscribe(v2, body.endpoint).await;
    }
    match app.push.unsubscribe(&body.endpoint) {
        Ok(count) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "subscription_count": count })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("{err}") })),
        )
            .into_response(),
    }
}

/// `POST /api/push/test` — send a test background notification to all
/// subscribed owner browsers/PWAs (and optional configured webhook).
pub async fn post_test_push(State(app): State<Arc<AppState>>) -> Response {
    if let Some(v2) = app.v2() {
        return crate::hub::v2::routes::post_test_push(app, v2).await;
    }
    let app_clone = app.clone();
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
    let res = tokio::task::spawn_blocking(move || {
        let (delivered, pruned) =
            app_clone
                .push
                .send_to_all_for_owner(&payload, 60, owner_gen.as_deref())?;
        let webhook_sent = if let Some(outbound) = app_clone
            .voice
            .load_config()
            .ok()
            .flatten()
            .map(|c| c.outbound_calls)
        {
            if let Some(ref url) = outbound.webhook_url {
                crate::hub::voice::push::send_webhook(
                    url,
                    outbound.webhook_bearer.as_deref(),
                    &payload,
                )
                .is_ok()
            } else {
                false
            }
        } else {
            false
        };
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
        Ok(Err(err)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Push test failed: {err}") })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Push test task failed: {err}") })),
        )
            .into_response(),
    }
}
