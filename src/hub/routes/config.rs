//! Host-level Cryohub configuration exposed to the owner console.

use std::sync::Arc;

use axum::{extract::State, http::StatusCode, response::Json};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::hub::state::AppState;

#[derive(Debug, Serialize)]
pub struct HostConfigResponse {
    pub default_agent: String,
}

#[derive(Debug, Deserialize)]
pub struct UpdateHostConfig {
    pub default_agent: String,
}

pub async fn get_config(State(app): State<Arc<AppState>>) -> Json<HostConfigResponse> {
    let default_agent = app
        .default_agent
        .read()
        .map(|agent| agent.clone())
        .unwrap_or_else(|_| crate::config::default_agent());
    Json(HostConfigResponse { default_agent })
}

pub async fn post_config(
    State(app): State<Arc<AppState>>,
    Json(payload): Json<UpdateHostConfig>,
) -> (StatusCode, Json<Value>) {
    post_config_with_lock_timeout(app, payload, std::time::Duration::from_secs(2)).await
}

async fn post_config_with_lock_timeout(
    app: Arc<AppState>,
    payload: UpdateHostConfig,
    lock_timeout: std::time::Duration,
) -> (StatusCode, Json<Value>) {
    let default_agent = payload.default_agent.trim();
    if default_agent.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "default agent is empty" })),
        );
    }
    let desired_agent =
        match crate::hub::lifecycle::normalize_host_default_agent_command(default_agent) {
            Ok(normalized) => normalized,
            Err(error) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": format!("invalid default agent: {error}") })),
                );
            }
        };
    let app_for_tx = Arc::clone(&app);
    enum PostConfigOutcome {
        Saved(String),
        Locked,
        Conflict(String),
    }
    let save_res = tokio::task::spawn_blocking(move || -> anyhow::Result<PostConfigOutcome> {
        let Some(lock) = crate::hub::config::acquire_hub_lock_timeout(lock_timeout)? else {
            return Ok(PostConfigOutcome::Locked);
        };
        lock.verify_config_dir_unchanged()?;
        // Verify the newly acquired lock resolves to the SAME configuration
        // directory identity captured at hub startup so a concurrent symlink
        // retarget cannot write settings into a different directory while
        // mutating this hub's in-memory state (Round 59 P2-5).
        if let Some(expected_dir_id) = app_for_tx.pinned_config_dir_id() {
            if !expected_dir_id.matches(&lock.pinned_config_dir_id()) {
                return Ok(PostConfigOutcome::Conflict(
                    "hub configuration directory changed identity since hub startup; refusing to write settings to a different directory".to_string(),
                ));
            }
        }
        let cfg_path = lock.pinned_config_path();
        let (mut config, prior_snapshot) =
            crate::hub::config::load_config_with_snapshot_at(&cfg_path)?;
        config.default_agent = desired_agent;
        lock.verify_config_dir_unchanged()?;
        if let Err(err) =
            crate::hub::config::save_config_checked_at(&cfg_path, &config, prior_snapshot.as_ref())
        {
            if crate::persistence::is_file_identity_mismatch(&err) {
                return Ok(PostConfigOutcome::Conflict(format!(
                    "hub configuration changed concurrently on disk; retry saving: {err:#}"
                )));
            }
            // `save_config_checked_at` already attempts guarded rollback on a
            // post-publication finalization failure; if restoration itself
            // failed and the new config remains on disk, reconcile live memory
            // from disk so in-memory state never diverges from restart state
            // (Round 67 P2-11).
            if let Ok(reloaded) = crate::hub::config::load_config_at(&cfg_path) {
                if let Ok(mut active) = app_for_tx.default_agent.write() {
                    *active = reloaded.default_agent;
                }
            }
            return Err(err);
        }
        // Publish to live state BEFORE releasing the transaction lock so
        // concurrent POSTs and request cancellations cannot leave memory stale.
        if let Ok(mut active) = app_for_tx.default_agent.write() {
            *active = config.default_agent.clone();
        }
        Ok(PostConfigOutcome::Saved(config.default_agent))
    })
    .await;

    let saved_agent = match save_res {
        Ok(Ok(PostConfigOutcome::Saved(agent))) => agent,
        Ok(Ok(PostConfigOutcome::Locked)) => {
            return (
                StatusCode::CONFLICT,
                Json(json!({
                    "error": "hub configuration is currently locked by another command; retry shortly"
                })),
            );
        }
        Ok(Ok(PostConfigOutcome::Conflict(msg))) => {
            return (StatusCode::CONFLICT, Json(json!({ "error": msg })));
        }
        Ok(Err(error)) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": error.to_string() })),
            );
        }
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": error.to_string() })),
            );
        }
    };

    (
        StatusCode::OK,
        Json(json!({ "default_agent": saved_agent })),
    )
}

#[cfg(test)]
#[path = "../../unit_tests/hub/routes/config.rs"]
mod tests;
