//! `/api/chambers` routes: list + refresh.

use std::collections::HashMap;
use std::sync::Arc;

use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{Json, Response},
    Extension,
};
use serde::Deserialize;
use serde_json::Value;

use crate::hub::state::AppState;
use crate::hub::tokens::Role;

#[cfg(test)]
type CreateRememberHook = Box<dyn FnOnce(&std::path::Path)>;

#[cfg(test)]
thread_local! {
    /// One-shot test hook firing in `create_chamber_inner` immediately AFTER
    /// `remember_chamber` + `rollback.disarm()` so tests can deterministically
    /// inject an external in-place reset right after registry publication
    /// (Round 85 P2-16).
    pub(crate) static TEST_AFTER_CREATE_REMEMBER_HOOK: std::cell::RefCell<
        Option<CreateRememberHook>,
    > = const { std::cell::RefCell::new(None) };

    /// One-shot test hook firing in `create_chamber_inner` AFTER scaffolding
    /// and BEFORE capturing `created_generation` so tests can reproduce an
    /// external pre-registration clean/reset without deleting the newer
    /// generation on rollback (Round 86 P1-2).
    pub(crate) static TEST_BEFORE_CREATE_GEN_CHECK_HOOK: std::cell::RefCell<
        Option<CreateRememberHook>,
    > = const { std::cell::RefCell::new(None) };
}

/// Validate a user-supplied chamber name. Returns `Ok(())` if safe to use as
/// a directory name under the configured chamber root, otherwise a one-line reason string
/// suitable for the `error` field of a 400 response.
pub fn validate_chamber_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("name is empty".to_string());
    }
    if name.len() > 64 {
        return Err("name too long (max 64 chars)".to_string());
    }
    if name.starts_with('.') {
        return Err("name contains illegal characters".to_string());
    }
    if name == ".." {
        return Err("name contains illegal characters".to_string());
    }
    for c in name.chars() {
        if c == '/' || c == '\\' || c.is_whitespace() || c.is_control() {
            return Err("name contains illegal characters".to_string());
        }
    }
    Ok(())
}

#[derive(Debug, Default, Deserialize)]
pub struct NewChamberPayload {
    pub name: String,
    /// Optional agent command for this chamber (falls back to the hub default).
    #[serde(default)]
    pub agent: Option<String>,
    /// Optional remote Git repository URL to clone into `<chamber>/repo` and
    /// attach as `project_dirs` in `cryo.toml`.
    #[serde(default)]
    pub git_url: Option<String>,
    #[serde(default)]
    pub api_key_provider: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    /// Start the chamber after scaffolding. Optional on the wire so existing
    /// API clients retain the original create-only behavior.
    #[serde(default)]
    pub start: bool,
}

/// Validate a user-supplied remote Git URL. Accepts `https://`, `http://`,
/// `ssh://`, and SCP-style `user@host:path` remotes while rejecting local
/// paths, `file://`, `ext::` command-execution transports, leading `-` option
/// injection, whitespace, and control characters.
pub fn validate_git_url(raw: &str) -> Result<String, String> {
    let url = raw.trim();
    if url.is_empty() {
        return Err("git URL is empty".to_string());
    }
    if url.len() > 2048 {
        return Err("git URL is too long".to_string());
    }
    if url.starts_with('-') {
        return Err("git URL contains illegal characters".to_string());
    }
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("git URL must not contain whitespace or control characters".to_string());
    }

    if let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .or_else(|| url.strip_prefix("ssh://"))
    {
        let Some((authority, path)) = rest.split_once('/') else {
            return Err("git URL must include a host and repository path".to_string());
        };
        if authority.is_empty() || authority.starts_with('-') || path.is_empty() {
            return Err("git URL must include a host and repository path".to_string());
        }
        return Ok(url.to_string());
    }

    if url.contains("://") || url.contains("::") {
        return Err(
            "git URL must use https://, http://, ssh://, or git@host:owner/repo format".to_string(),
        );
    }

    if let Some((user_host, path)) = url.split_once(':') {
        let Some((user, host)) = user_host.split_once('@') else {
            return Err(
                "git URL must use https://, http://, ssh://, or git@host:owner/repo format"
                    .to_string(),
            );
        };
        let valid_user = !user.is_empty()
            && !user.starts_with('-')
            && user
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
        let valid_host = !host.is_empty()
            && !host.starts_with('-')
            && !host.starts_with('.')
            && host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'));
        let valid_path = !path.is_empty()
            && !path.starts_with('-')
            && !path.starts_with('/')
            && !path.split('/').any(|seg| seg == "..");
        if valid_user && valid_host && valid_path {
            return Ok(url.to_string());
        }
    }

    Err("git URL must use https://, http://, ssh://, or git@host:owner/repo format".to_string())
}

fn redact_url_credentials(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(idx) = rest.find("://") {
        let prefix_end = idx + 3;
        out.push_str(&rest[..prefix_end]);
        rest = &rest[prefix_end..];
        // Authority ends at the next `/`, whitespace, quote, or end of string.
        let auth_end = rest
            .find(|c: char| c == '/' || c.is_whitespace() || c == '\'' || c == '"')
            .unwrap_or(rest.len());
        let auth = &rest[..auth_end];
        if let Some(at) = auth.rfind('@') {
            out.push_str("***@");
            out.push_str(&auth[at + 1..]);
        } else {
            out.push_str(auth);
        }
        rest = &rest[auth_end..];
    }
    out.push_str(rest);
    out
}

pub(crate) async fn clone_git_repo(git_url: &str, dest: &std::path::Path) -> Result<(), String> {
    let mut cmd = tokio::process::Command::new("git");
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "-c",
            "protocol.file.allow=never",
            "-c",
            "protocol.ext.allow=never",
            "-c",
            "core.hooksPath=/dev/null",
            "clone",
            "--",
            git_url,
        ])
        .arg(dest)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);

    let output = tokio::time::timeout(std::time::Duration::from_secs(120), cmd.output())
        .await
        .map_err(|_| "git clone timed out after 120 seconds".to_string())?
        .map_err(|e| format!("failed to run git clone: {e}"))?;

    if output.status.success() {
        return Ok(());
    }

    let stderr = redact_url_credentials(String::from_utf8_lossy(&output.stderr).trim());
    let detail = stderr
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("unknown error")
        .trim();
    let truncated: String = detail.chars().take(300).collect();
    Err(format!("git clone failed: {truncated}"))
}

/// List chambers. An invite sees only the chambers its token is scoped to —
/// the sidebar must not reveal that other chambers exist. Owner and open
/// (no-token) mode see the whole index.
pub async fn get_chambers(
    State(app): State<Arc<AppState>>,
    role: Option<Extension<Role>>,
) -> Json<Value> {
    if let Some(v2) = app.v2() {
        return crate::hub::v2::routes::get_chambers(v2, role).await;
    }
    // Snapshot the index under a short-lived reader, then run blocking
    // per-chamber I/O (state/todos/inbox reads + libc::kill probes) off the
    // async worker. Keep this response out of the discovery index: a concurrent
    // refresh may have added, removed or archived a chamber.
    // This avoids holding the std RwLock writer across filesystem
    // walks, which would otherwise stall every concurrent route that calls
    // `app.resolve(..)` (they all go through `chambers.read()`).
    let app_task = app.clone();
    let value = tokio::task::spawn_blocking(move || {
        let mut snapshot = app_task
            .chambers
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();
        crate::hub::discovery::populate_runtime(&mut snapshot);
        serde_json::to_value(snapshot.values().collect::<Vec<_>>()).unwrap_or(Value::Array(vec![]))
    })
    .await
    .unwrap_or(Value::Array(vec![]));
    let value = match role {
        Some(Extension(Role::Invite {
            chambers, access, ..
        })) => match value {
            Value::Array(items) => Value::Array(
                items
                    .into_iter()
                    .filter(|c| {
                        c["id"]
                            .as_str()
                            .map(|id| crate::hub::auth::scope_covers(&chambers, id))
                            .unwrap_or(false)
                    })
                    .map(|mut c| {
                        // Raw TOML parse diagnostics can echo offending source lines
                        // (potentially containing provider API keys); never expose
                        // raw config diagnostics to invite holders.
                        if let Some(obj) = c.as_object_mut() {
                            if obj.get("config_error").is_some_and(|v| !v.is_null()) {
                                obj.insert(
                                    "config_error".into(),
                                    Value::String("Configuration error in chamber config".into()),
                                );
                            }
                            // Missed-call status & open feedback count are owner-only.
                            obj.insert("has_missed_call".into(), Value::Bool(false));
                            obj.remove("latest_missed_call");
                            obj.insert("open_feedback_count".into(), Value::from(0));
                            // Discuss-only Visitors do not see internal dev chat snippets.
                            if !access.can_act() {
                                obj.insert("last_message_preview".into(), Value::Null);
                                obj.insert("has_open_question".into(), Value::Bool(false));
                            }
                        }
                        c
                    })
                    .collect(),
            ),
            other => other,
        },
        _ => value,
    };
    Json(value)
}

/// HTTP wrapper around [`get_chambers`] that emits content-derived `ETag`
/// headers and answers `304 Not Modified` when `If-None-Match` matches.
pub async fn get_chambers_http(
    state: State<Arc<AppState>>,
    role: Option<Extension<Role>>,
    headers: HeaderMap,
) -> Response {
    let Json(value) = get_chambers(state, role).await;
    crate::hub::routes::json_with_etag(&value, &headers)
}

pub async fn post_refresh(State(app): State<Arc<AppState>>) -> Json<Value> {
    if let Some(v2) = app.v2() {
        return crate::hub::v2::routes::post_refresh(v2).await;
    }
    app.refresh_async().await;
    let idx = app.chambers.read().unwrap_or_else(|e| e.into_inner());
    let list: Vec<&crate::hub::discovery::ChamberEntry> = idx.values().collect();
    Json(serde_json::to_value(&list).unwrap_or(Value::Array(vec![])))
}

struct RemoveDirOnDrop(
    Option<(
        crate::lifecycle::ChamberDirPin,
        crate::lifecycle::ChamberDirPin,
        String,
    )>,
);

impl RemoveDirOnDrop {
    fn new(
        parent_pin: crate::lifecycle::ChamberDirPin,
        child_pin: crate::lifecycle::ChamberDirPin,
        name: String,
    ) -> Self {
        Self(Some((parent_pin, child_pin, name)))
    }

    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for RemoveDirOnDrop {
    fn drop(&mut self) {
        if let Some((parent_pin, child_pin, name)) = self.0.take() {
            // Generation-aware rollback: refuse destructive cleanup if
            // ownership is uncertain or an external clean/reset already
            // adopted the directory and started or completed a newer
            // generation (Round 86 P1-2).
            let safe_to_remove = matches!(
                crate::lifecycle::chamber_generation_checked(child_pin.canonical_path()),
                Ok(ref g) if g.is_empty()
            ) && matches!(
                crate::lifecycle::has_pending_reset_marker_in_pin(&child_pin),
                Ok(false)
            );
            if !safe_to_remove {
                return;
            }
            // Recursively remove strictly relative to `parent_pin`'s retained
            // directory FD after confirming the entry still matches
            // `child_pin`'s retained `(dev, ino)` without ever following
            // symlinks (Round 62 P1-1, Round 63 P1-1).
            let _ = parent_pin.remove_owned_child_dir_all(&child_pin, &name);
        }
    }
}

/// Returns `true` when `agent_cmd`'s executable lookup depends on the target
/// chamber's working directory (relative runner path with separator, or a
/// relative/empty entry on `extra_bin_dir` / `PATH`). Used to validate ordinary
/// commands early BEFORE cloning/scaffolding while deferring only genuinely
/// chamber-relative commands until after creation (Round 62 P3-1).
fn agent_needs_chamber_dir_resolution(agent_cmd: &str) -> anyhow::Result<bool> {
    let program = crate::agent::agent_program(agent_cmd)?;
    let has_sep = program.contains('/') || program.contains(std::path::MAIN_SEPARATOR);
    if has_sep {
        return Ok(!std::path::Path::new(&program).is_absolute());
    }
    if crate::hub::lifecycle::cryo_bin_dir()
        .is_some_and(|d| d.as_os_str().is_empty() || !d.is_absolute())
    {
        return Ok(true);
    }
    let path_has_rel = std::env::var_os("PATH")
        .filter(|p| !p.is_empty())
        .is_some_and(|raw| {
            std::env::split_paths(&raw).any(|d| d.as_os_str().is_empty() || !d.is_absolute())
        });
    Ok(path_has_rel)
}

pub async fn post_new(
    State(app): State<Arc<AppState>>,
    Json(payload): Json<NewChamberPayload>,
) -> (StatusCode, Json<Value>) {
    if let Some(v2) = app.v2() {
        return crate::hub::v2::routes::post_new(app, v2, payload).await;
    }
    post_new_with_cloner(app, payload, |url, dest| async move {
        clone_git_repo(&url, &dest).await
    })
    .await
}

pub(crate) async fn post_new_with_cloner<F, Fut>(
    app: Arc<AppState>,
    payload: NewChamberPayload,
    clone_fn: F,
) -> (StatusCode, Json<Value>)
where
    F: FnOnce(String, std::path::PathBuf) -> Fut,
    Fut: std::future::Future<Output = Result<(), String>>,
{
    post_new_inner(app, payload, None, None, clone_fn).await
}

#[cfg(test)]
pub(crate) async fn post_new_with_hooks<F, Fut>(
    app: Arc<AppState>,
    payload: NewChamberPayload,
    after_mkdir: Option<&(dyn Fn(&std::path::Path) + Sync)>,
    clone_fn: F,
) -> (StatusCode, Json<Value>)
where
    F: FnOnce(String, std::path::PathBuf) -> Fut,
    Fut: std::future::Future<Output = Result<(), String>>,
{
    post_new_inner(app, payload, after_mkdir, None, clone_fn).await
}

#[cfg(test)]
pub(crate) async fn post_new_with_all_hooks<F, Fut>(
    app: Arc<AppState>,
    payload: NewChamberPayload,
    after_mkdir: Option<&(dyn Fn(&std::path::Path) + Sync)>,
    before_auto_start: Option<&(dyn Fn(&std::path::Path) + Sync)>,
    clone_fn: F,
) -> (StatusCode, Json<Value>)
where
    F: FnOnce(String, std::path::PathBuf) -> Fut,
    Fut: std::future::Future<Output = Result<(), String>>,
{
    post_new_inner(app, payload, after_mkdir, before_auto_start, clone_fn).await
}

async fn post_new_inner<F, Fut>(
    app: Arc<AppState>,
    payload: NewChamberPayload,
    after_mkdir: Option<&(dyn Fn(&std::path::Path) + Sync)>,
    before_auto_start: Option<&(dyn Fn(&std::path::Path) + Sync)>,
    clone_fn: F,
) -> (StatusCode, Json<Value>)
where
    F: FnOnce(String, std::path::PathBuf) -> Fut,
    Fut: std::future::Future<Output = Result<(), String>>,
{
    if let Err(e) = validate_chamber_name(&payload.name) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e })),
        );
    }
    let git_url = match trim_option(&payload.git_url) {
        Some(raw) => match validate_git_url(&raw) {
            Ok(valid) => Some(valid),
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "error": e })),
                );
            }
        },
        None => None,
    };
    let provider_config = match ProviderConfigInput::from_payload(&payload) {
        Ok(provider_config) => provider_config,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": e })),
            )
        }
    };

    let explicit_agent = trim_option(&payload.agent);
    let resolved_worker = match explicit_agent {
        Some(ref agent) => match app.worker_agents.resolve_input_spec(agent) {
            Ok(r) => r,
            Err(error) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({
                        "error": format!("cannot start chamber: {error:#}")
                    })),
                );
            }
        },
        None => {
            let default_spec = app.effective_default_agent();
            match app.worker_agents.resolve_persisted_spec(&default_spec) {
                Ok(r) => r,
                Err(error) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(serde_json::json!({
                            "error": format!("cannot start chamber: {error:#}")
                        })),
                    );
                }
            }
        }
    };
    if let Some(ref pid) = resolved_worker.profile_id {
        if !resolved_worker.env.is_empty() {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": format!(
                        "cannot start chamber: worker agent profile '{pid}' defines server-only [agents.env] which requires the v2 Supervisor runtime"
                    )
                })),
            );
        }
    }
    // Non-v2 legacy filesystem chambers (`cryo.toml`) execute commands directly
    // without a v2 Supervisor profile registry, so expand env-free profiles to
    // their resolved command for scaffolding and final validation.
    let chosen_agent = resolved_worker.command.clone();
    if provider_config.as_ref().is_some_and(|p| p.model.is_some()) {
        if let Some(error) = model_refusal(&resolved_worker.command) {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": error })),
            );
        }
    }
    if payload.start || explicit_agent.is_some() {
        if resolved_worker.profile_id.is_some() {
            let path_env = std::env::var_os("PATH");
            if let Err(error) = crate::hub::agents::validate_resolved_executable(
                &resolved_worker,
                None,
                crate::hub::lifecycle::cryo_bin_dir().as_deref(),
                path_env.as_deref(),
            ) {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({
                        "error": format!("cannot start chamber: {error:#}")
                    })),
                );
            }
        } else {
            // Validate syntax and non-cwd-dependent executables (absolute paths and
            // cwd-independent PATH lookups) BEFORE creating directories or cloning;
            // defer only genuinely chamber-relative resolution (`./worker` or
            // relative PATH entries) until after cloning/scaffolding and BEFORE
            // disarming rollback (Round 61 P3-1, Round 62 P3-1).
            match agent_needs_chamber_dir_resolution(&resolved_worker.command) {
                Err(error) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(serde_json::json!({
                            "error": format!("cannot start chamber: {error}")
                        })),
                    );
                }
                Ok(false) => {
                    if let Err(error) =
                        crate::hub::lifecycle::validate_agent_command(&resolved_worker.command)
                    {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(serde_json::json!({
                                "error": format!("cannot start chamber: {error}")
                            })),
                        );
                    }
                }
                Ok(true) => {}
            }
        }
    }

    let workspace = app.workspace_dir.clone();
    let target_check = workspace.join(&payload.name);

    if !path_under(&workspace, &target_check) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "name resolves outside the chamber root"
            })),
        );
    }

    if let Err(e) = std::fs::create_dir_all(&workspace) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "error": format!("failed to create chamber root: {e}")
            })),
        );
    }

    // Pin the canonical workspace identity BEFORE creating the chamber directory,
    // create the chamber exclusively inside that canonical workspace, and pin
    // the created chamber's identity BEFORE awaiting async git clone so a
    // workspace symlink retarget during cloning can NEVER cause rollback to
    // delete an unrelated directory (Round 62 P1-1).
    let ws_pin = match crate::lifecycle::ChamberDirPin::capture(&workspace) {
        Ok(p) => p,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": format!("failed to pin chamber root: {e}")
                })),
            );
        }
    };
    let target = ws_pin.canonical_path().join(&payload.name);
    if !path_under(ws_pin.canonical_path(), &target) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "name resolves outside the chamber root"
            })),
        );
    }

    #[cfg(test)]
    let create_res = ws_pin.create_exclusive_child_with_hook(
        &payload.name,
        after_mkdir.map(|f| f as &dyn Fn(&std::path::Path)),
    );
    #[cfg(not(test))]
    let create_res = {
        let _ = after_mkdir;
        ws_pin.create_exclusive_child(&payload.name)
    };
    let target_pin = match create_res {
        Ok(pin) => pin,
        Err(crate::lifecycle::ExclusiveChildCreateError::AlreadyExists) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "chamber already exists" })),
            );
        }
        Err(crate::lifecycle::ExclusiveChildCreateError::Other(e)) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": format!("failed to create chamber directory safely: {e}")
                })),
            );
        }
    };
    let canonical_target = target_pin.canonical_path().to_path_buf();
    let mut rollback =
        RemoveDirOnDrop::new(ws_pin.clone(), target_pin.clone(), payload.name.clone());

    let cloned_repo = if let Some(url) = git_url {
        let repo_dir = canonical_target.join("repo");
        if let Err(e) = clone_fn(url, repo_dir.clone()).await {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": e })),
            );
        }
        if let Err(e) = ws_pin
            .verify("after git clone")
            .and_then(|()| target_pin.verify("after git clone"))
        {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "error": format!("chamber root or directory changed during clone: {e}")
                })),
            );
        }
        Some(repo_dir.canonicalize().unwrap_or(repo_dir))
    } else {
        None
    };

    if let Err(e) = crate::protocol::scaffold_chamber(&canonical_target, &chosen_agent) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "error": format!("scaffold failed: {e}")
            })),
        );
    }
    if let Some(repo_dir) = cloned_repo {
        if let Err(e) = attach_project_dir(&canonical_target, repo_dir) {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": format!("config failed: {e}")
                })),
            );
        }
    }
    if let Some(provider_config) = provider_config {
        if let Err(e) = write_provider_config(&canonical_target, &provider_config) {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": format!("config failed: {e}")
                })),
            );
        }
    }
    if payload.start || explicit_agent.is_some() {
        if let Err(error) =
            crate::hub::lifecycle::validate_agent_command_in_dir(&canonical_target, &chosen_agent)
        {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": format!("cannot start chamber: {error}")
                })),
            );
        }
    }
    #[cfg(test)]
    if let Some(hook) = TEST_BEFORE_CREATE_GEN_CHECK_HOOK.with(|cell| cell.borrow_mut().take()) {
        hook(&canonical_target);
    }
    // Capture and validate the fresh chamber generation BEFORE publishing to
    // the registry so an external reset right after `remember_chamber` can
    // never be adopted as the creation generation, and keep a clean rollback
    // boundary with ZERO fallible steps between `remember_chamber` and
    // `rollback.disarm()` (Round 85 P2-16).
    let created_generation = match crate::lifecycle::chamber_generation_checked(&canonical_target) {
        Ok(g) => g,
        Err(e) => {
            // Generation ownership is uncertain: disarm destructive rollback
            // before returning so we never delete an externally adopted chamber
            // (Round 86 P1-2).
            rollback.disarm();
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": format!("failed to read chamber generation: {e}")
                })),
            );
        }
    };
    if !created_generation.is_empty() {
        // An external clean/reset already rotated this directory to a newer
        // generation: disarm destructive rollback before returning Conflict
        // (Round 86 P1-2).
        rollback.disarm();
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "chamber was reset concurrently before creation finalized"
            })),
        );
    }
    if let Err(e) = ws_pin
        .verify("before finalizing chamber creation")
        .and_then(|()| target_pin.verify("before finalizing chamber creation"))
    {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": format!("chamber root or directory changed before finalizing: {e}")
            })),
        );
    }
    if app.discovery_options.include_registry {
        if let Err(e) = crate::registry::remember_chamber(&canonical_target) {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": format!("registry update failed: {e}")
                })),
            );
        }
    }
    rollback.disarm();
    #[cfg(test)]
    if let Some(hook) = TEST_AFTER_CREATE_REMEMBER_HOOK.with(|cell| cell.borrow_mut().take()) {
        hook(&canonical_target);
    }

    let start_error = if payload.start {
        if let Some(hook) = before_auto_start {
            hook(&canonical_target);
        }
        // Carry the creation-time `target_pin`, `ws_pin`, captured generation,
        // and registry requirement into `start_chamber_with_pin_checked` so a
        // replacement, in-place reset, or external forget before auto-start can
        // NEVER be launched by this create request (Round 61 P2-10,
        // Round 65 P2-12, Round 84 P2-10).
        let start_ws_pin = ws_pin.clone();
        let start_target_pin = target_pin.clone();
        let start_gen = created_generation.clone();
        let require_existing = app.discovery_options.include_registry;
        match tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
            start_ws_pin.verify("before auto-starting newly created chamber")?;
            crate::hub::lifecycle::start_chamber_with_pin_checked(
                &start_target_pin,
                Some(&start_gen),
                require_existing,
            )
        })
        .await
        {
            Ok(Ok(())) => None,
            Ok(Err(error)) => Some(error.to_string()),
            Err(error) => Some(format!("start task failed: {error}")),
        }
    } else {
        let _ = before_auto_start;
        None
    };

    if let Err(e) = ws_pin
        .verify("before refreshing created chamber")
        .and_then(|_| target_pin.verify("before refreshing created chamber"))
    {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": format!("chamber root or directory identity changed after creation: {e}"),
                "start_error": start_error,
            })),
        );
    }

    app.refresh_async().await;
    if let Err(e) = ws_pin
        .verify("before returning created chamber response")
        .and_then(|_| target_pin.verify("before returning created chamber response"))
    {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": format!("chamber root or directory identity changed after creation: {e}"),
                "start_error": start_error,
            })),
        );
    }
    let canonical = canonical_target;
    let expected_id = crate::hub::discovery::encode_id(&canonical);
    let Some(id) = app
        .chambers
        .read()
        .ok()
        .and_then(|idx| idx.get(&expected_id).map(|c| c.id.clone()))
    else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "error": "chamber was created on disk but could not be discovered in the hub index"
            })),
        );
    };

    (
        StatusCode::CREATED,
        Json(serde_json::json!({
            "id": id,
            "started": payload.start && start_error.is_none(),
            "start_error": start_error,
        })),
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProviderConfigInput {
    pub(crate) provider: String,
    pub(crate) api_key: String,
    pub(crate) model: Option<String>,
}

impl ProviderConfigInput {
    pub(crate) fn from_payload(payload: &NewChamberPayload) -> Result<Option<Self>, String> {
        let provider = trim_option(&payload.api_key_provider);
        let api_key = trim_option(&payload.api_key);
        let model = trim_option(&payload.model);
        if provider.is_none() && api_key.is_none() && model.is_none() {
            return Ok(None);
        }
        let provider = provider.ok_or_else(|| "api key provider is empty".to_string())?;
        if !is_valid_provider_id(&provider) {
            return Err("api key provider contains illegal characters".to_string());
        }
        let api_key = api_key.ok_or_else(|| "api key is empty".to_string())?;
        Ok(Some(Self {
            provider: provider.to_ascii_lowercase(),
            api_key,
            model,
        }))
    }
}

fn trim_option(value: &Option<String>) -> Option<String> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn is_valid_provider_id(value: &str) -> bool {
    value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn api_key_env_for_provider(provider: &str) -> String {
    match provider {
        "openai" => "OPENAI_API_KEY".to_string(),
        "openrouter" => "OPENROUTER_API_KEY".to_string(),
        "google" | "gemini" => "GOOGLE_GENERATIVE_AI_API_KEY".to_string(),
        "xai" => "XAI_API_KEY".to_string(),
        "deepseek" => "DEEPSEEK_API_KEY".to_string(),
        "alibaba" | "qwen" => "DASHSCOPE_API_KEY".to_string(),
        "kimi" | "moonshot" => "MOONSHOT_API_KEY".to_string(),
        "glm" | "zhipu" | "zhipuai" => "ZHIPUAI_API_KEY".to_string(),
        "minmax" | "minimax" => "MINIMAX_API_KEY".to_string(),
        "groq" => "GROQ_API_KEY".to_string(),
        "mistral" => "MISTRAL_API_KEY".to_string(),
        "cohere" => "COHERE_API_KEY".to_string(),
        "together" => "TOGETHER_API_KEY".to_string(),
        "perplexity" => "PERPLEXITY_API_KEY".to_string(),
        "fireworks" => "FIREWORKS_API_KEY".to_string(),
        _ => {
            let key = provider
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() {
                        c.to_ascii_uppercase()
                    } else {
                        '_'
                    }
                })
                .collect::<String>();
            format!("{key}_API_KEY")
        }
    }
}

/// The bare executable name of an agent command (`"pi --provider x"` -> `"pi"`).
fn agent_executable(agent_cmd: &str) -> anyhow::Result<String> {
    let program = crate::agent::agent_program(agent_cmd)?;
    Ok(program.rsplit('/').next().unwrap_or(&program).to_string())
}

/// Why a chosen model cannot reach this runner, or `None` if it can.
///
/// An API key is universal — every runner reads it from the environment — but a
/// *model* only reaches the runner through a runner-specific flag or env var,
/// and Cryohub knows those for `opencode` and `pi` alone. Writing the model
/// nowhere and creating the chamber anyway would hand the owner a chamber that
/// silently ignores the model they picked, so `post_new` refuses instead.
pub(crate) fn model_refusal(agent_cmd: &str) -> Option<String> {
    match agent_executable(agent_cmd) {
        Ok(exe) if exe == "opencode" || exe == "pi" => None,
        Ok(_) => Some(format!(
            "the host agent `{agent_cmd}` takes its model from its own command, not from Cryohub: \
             leave Model blank and add the model flag to `agent` in the chamber's cryo.toml"
        )),
        Err(error) => Some(format!(
            "the host agent `{agent_cmd}` is not a command Cryohub can parse ({error:#}): fix \
             `default_agent` in cryohub.toml before creating a chamber with a model"
        )),
    }
}

fn attach_project_dir(
    target: &std::path::Path,
    repo_dir: std::path::PathBuf,
) -> anyhow::Result<()> {
    let config_path = crate::config::config_path(target);
    let mut config = crate::config::load_config(&config_path)?.unwrap_or_default();
    if !config.project_dirs.contains(&repo_dir) {
        config.project_dirs.push(repo_dir);
    }
    crate::config::save_config(&config_path, &config)?;
    Ok(())
}

impl ProviderConfigInput {
    /// Apply provider/model wiring to `agent_cmd`, returning the updated agent
    /// command and secret-bearing [`crate::config::ProviderConfig`].
    pub(crate) fn apply_to_agent_and_provider(
        &self,
        agent_cmd: &str,
    ) -> anyhow::Result<(String, crate::config::ProviderConfig)> {
        let mut agent = agent_cmd.to_string();
        let mut env = HashMap::new();
        match agent_executable(&agent)?.as_str() {
            "opencode" => {
                env.insert("OPENCODE_PROVIDER".to_string(), self.provider.clone());
                if let Some(model) = &self.model {
                    env.insert("OPENCODE_MODEL".to_string(), model.clone());
                }
            }
            "pi" => {
                agent.push_str(" --provider ");
                agent.push_str(&shell_words::quote(&self.provider));
                if let Some(model) = &self.model {
                    agent.push_str(" --model ");
                    agent.push_str(&shell_words::quote(model));
                }
            }
            other => {
                if self.model.is_some() {
                    anyhow::bail!(
                        "`{other}` takes its model from its own command, not from Cryohub"
                    );
                }
            }
        }
        env.insert(
            api_key_env_for_provider(&self.provider),
            self.api_key.clone(),
        );
        Ok((
            agent,
            crate::config::ProviderConfig {
                name: self.provider.clone(),
                model: self.model.clone(),
                env,
            },
        ))
    }
}

fn write_provider_config(
    target: &std::path::Path,
    provider: &ProviderConfigInput,
) -> anyhow::Result<()> {
    let config_path = crate::config::config_path(target);
    let mut config = crate::config::load_config(&config_path)?.unwrap_or_default();
    let mut env = HashMap::new();
    match agent_executable(&config.agent)?.as_str() {
        "opencode" => {
            env.insert("OPENCODE_PROVIDER".to_string(), provider.provider.clone());
            if let Some(model) = &provider.model {
                env.insert("OPENCODE_MODEL".to_string(), model.clone());
            }
        }
        "pi" => {
            config.agent.push_str(" --provider ");
            config
                .agent
                .push_str(&shell_words::quote(&provider.provider));
            if let Some(model) = &provider.model {
                config.agent.push_str(" --model ");
                config.agent.push_str(&shell_words::quote(model));
            }
        }
        // Any other runner: the API key below is the whole wiring. `post_new`
        // refuses a model for these before it creates the directory, with a
        // message that says why; this arm makes the drop impossible rather
        // than merely unreached, since it reads the *scaffolded* agent while
        // the guard reads the host default.
        other => {
            if provider.model.is_some() {
                anyhow::bail!("`{other}` takes its model from its own command, not from Cryohub");
            }
        }
    }
    env.insert(
        api_key_env_for_provider(&provider.provider),
        provider.api_key.clone(),
    );
    config.provider = Some(crate::config::ProviderConfig {
        name: provider.provider.clone(),
        model: provider.model.clone(),
        env,
    });
    config.providers.clear();
    crate::config::save_config(&config_path, &config)?;
    Ok(())
}

/// Lexical containment check: `target` must be under `parent`. Used as
/// belt-and-suspenders against `..` even though `validate_chamber_name`
/// already rejects path separators.
fn path_under(parent: &std::path::Path, target: &std::path::Path) -> bool {
    let p = parent
        .components()
        .filter(|c| !matches!(c, std::path::Component::CurDir))
        .collect::<Vec<_>>();
    let t = target
        .components()
        .filter(|c| !matches!(c, std::path::Component::CurDir))
        .collect::<Vec<_>>();
    if t.len() <= p.len() {
        return false;
    }
    p.iter().zip(t.iter()).all(|(a, b)| a == b)
        && !t
            .iter()
            .any(|c| matches!(c, std::path::Component::ParentDir))
}

#[cfg(test)]
#[path = "../../unit_tests/hub/routes/chambers.rs"]
mod tests;
