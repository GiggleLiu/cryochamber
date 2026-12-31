//! Host-level Cryohub configuration exposed to the owner console.

use std::sync::Arc;

use axum::{extract::State, http::StatusCode, response::Json};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::hub::agents::WorkerAgentInfo;
use crate::hub::state::AppState;

#[derive(Debug, Serialize)]
pub struct HostConfigResponse {
    pub default_agent: String,
    pub worker_agents: Vec<WorkerAgentInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worker_agents_error: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateHostConfig {
    pub default_agent: String,
}

pub async fn get_config(State(app): State<Arc<AppState>>) -> Json<HostConfigResponse> {
    let extra_bin = app
        .v2()
        .and_then(|v2| {
            v2.supervisor
                .effective_extra_bin_dir()
                .map(std::path::Path::to_path_buf)
        })
        .or_else(crate::hub::lifecycle::cryo_bin_dir);
    let catalog = app.discover_worker_agents(extra_bin.as_deref());
    Json(HostConfigResponse {
        default_agent: catalog.default_agent,
        worker_agents: catalog.agents,
        worker_agents_error: catalog.error,
    })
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
    let resolved = match app.worker_agents.resolve_input_spec(default_agent) {
        Ok(r) => r,
        Err(error) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": format!("invalid default agent: {error}") })),
            );
        }
    };
    let extra_bin = app
        .v2()
        .and_then(|v2| {
            v2.supervisor
                .effective_extra_bin_dir()
                .map(std::path::Path::to_path_buf)
        })
        .or_else(crate::hub::lifecycle::cryo_bin_dir);
    let path_env = std::env::var_os("PATH");
    let desired_agent = if resolved.profile_id.is_some() {
        if let Err(error) = crate::hub::agents::validate_resolved_executable(
            &resolved,
            None,
            extra_bin.as_deref(),
            path_env.as_deref(),
        ) {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": format!("invalid default agent: {error}") })),
            );
        }
        resolved.canonical_spec
    } else {
        match crate::hub::lifecycle::normalize_host_default_agent_command_with(
            &resolved.command,
            extra_bin.as_deref(),
            path_env.as_deref(),
        ) {
            Ok(normalized) => normalized,
            Err(error) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": format!("invalid default agent: {error}") })),
                );
            }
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
                app_for_tx.set_default_agent_explicit(
                    crate::hub::config::config_file_has_explicit_default_agent(&cfg_path),
                );
            }
            return Err(err);
        }
        // Publish to live state BEFORE releasing the transaction lock so
        // concurrent POSTs and request cancellations cannot leave memory stale.
        if let Ok(mut active) = app_for_tx.default_agent.write() {
            *active = config.default_agent.clone();
        }
        app_for_tx.set_default_agent_explicit(true);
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

    let catalog = app
        .worker_agents
        .discover(&saved_agent, true, extra_bin.as_deref());
    let mut payload = json!({
        "default_agent": saved_agent,
        "worker_agents": catalog.agents,
    });
    if let Some(err) = catalog.error {
        payload["worker_agents_error"] = json!(err);
    }
    (StatusCode::OK, Json(payload))
}

#[cfg(test)]
#[path = "../../unit_tests/hub/routes/config.rs"]
mod tests;
