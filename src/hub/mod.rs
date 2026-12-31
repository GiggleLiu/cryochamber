pub mod agents;
pub mod auth;
pub mod cli_chamber;
pub mod config;
pub mod discovery;
pub mod ipc;
pub mod lifecycle;
pub mod mime;
pub mod paths;
pub mod ratelimit;
pub mod routes;
pub mod security;
pub mod setup;
pub mod state;
pub mod tokens;
pub mod v2;
pub mod voice;
pub mod watchers;

pub use state::{AppState, SseEvent};

use std::path::PathBuf;
use std::sync::Arc;

use axum::{
    routing::{get, post},
    Router,
};

use crate::hub::state::AppState as WebAppState;

pub fn build_router() -> Router {
    let config = crate::hub::config::load_config().unwrap_or_default();
    let app = Arc::new(WebAppState::from_config(&config));
    app.refresh();
    // Out-of-process registrations (a terminal `cryo start`) only touch
    // registry files; the watch turns them into index refreshes on its own.
    app.spawn_registry_watch();
    build_router_with_config(app, config)
}

pub fn build_router_local_only(workspace_dir: PathBuf) -> Router {
    let app = Arc::new(WebAppState::local_only(workspace_dir));
    app.refresh();
    build_router_with_state(app)
}

/// Separate entry point so integration tests can inject their own `AppState`.
///
/// Reads the hub config once. The security layer needs the bind host and any
/// reverse-proxy hostnames; `post_send` needs the owner sender name. Falling
/// back to defaults if the config is unreadable is safe — the default bind
/// is loopback and the default owner name is `human`.
pub fn build_router_with_state(app: Arc<WebAppState>) -> Router {
    build_router_with_config(app, crate::hub::config::load_config().unwrap_or_default())
}

/// As [`build_router_with_state`], with the config supplied rather than read
/// from disk, so tests can exercise a configuration without installing one on
/// the machine running them.
pub fn build_router_with_config(
    app: Arc<WebAppState>,
    config: crate::hub::config::HubConfig,
) -> Router {
    if let Ok(mut default_agent) = app.default_agent.write() {
        *default_agent = config.default_agent.clone();
    }
    let mut configured_hosts = vec![config.host.clone()];
    configured_hosts.extend(config.public_hosts.iter().cloned());
    // The page surface belongs entirely to the console, which is served from
    // disk by the fallback below. The hub registers no page routes of its own:
    // a Vite build emits its own `/`, `/assets` and everything under them, and
    // a second dashboard registered here would shadow them.
    let router = Router::new()
        .route(
            "/api/chambers",
            get(crate::hub::routes::chambers::get_chambers_http),
        )
        .route(
            "/api/chambers/refresh",
            post(crate::hub::routes::chambers::post_refresh),
        )
        .route(
            "/api/chambers/new",
            post(crate::hub::routes::chambers::post_new),
        )
        .route(
            "/api/config",
            get(crate::hub::routes::config::get_config)
                .post(crate::hub::routes::config::post_config),
        )
        .route(
            "/api/chambers/{id}/status",
            get(crate::hub::routes::chamber::get_status_http),
        )
        .route(
            "/api/chambers/{id}/messages",
            get(crate::hub::routes::chamber::get_messages),
        )
        .route(
            "/api/chambers/{id}/todos",
            get(crate::hub::routes::chamber::get_todos),
        )
        .route(
            "/api/chambers/{id}/send",
            post(crate::hub::routes::chamber::post_send_http),
        )
        .route(
            "/api/chambers/{id}/plan",
            post(crate::hub::routes::chamber::post_plan_http),
        )
        .route(
            "/api/chambers/{id}/instructions",
            get(crate::hub::routes::chamber::get_instructions)
                .put(crate::hub::routes::chamber::put_instructions_http),
        )
        .route(
            "/api/chambers/{id}/feedback",
            get(crate::hub::routes::feedback::get_feedback)
                .post(crate::hub::routes::feedback::post_feedback),
        )
        .route(
            "/api/chambers/{id}/feedback/{fb_id}/promote",
            post(crate::hub::routes::feedback::post_promote_feedback),
        )
        .route(
            "/api/chambers/{id}/feedback/{fb_id}/dismiss",
            post(crate::hub::routes::feedback::post_dismiss_feedback),
        )
        .route(
            "/api/chambers/{id}/agent",
            post(crate::hub::routes::chamber::post_agent_http),
        )
        .route(
            "/api/chambers/{id}/project-dirs",
            post(crate::hub::routes::chamber::post_project_dirs_http),
        )
        .route(
            "/api/chambers/{id}/voice/ticket",
            post(crate::hub::routes::voice::post_voice_ticket),
        )
        .route(
            "/api/chambers/{id}/voice",
            get(crate::hub::routes::voice::get_voice_ws),
        )
        .route(
            "/api/chambers/{id}/my-calls",
            get(crate::hub::routes::voice::get_my_calls),
        )
        .route(
            "/api/chambers/{id}/my-calls/{call_id}/transcript",
            get(crate::hub::routes::voice::get_my_call_transcript),
        )
        .route(
            "/api/calls/ringing",
            get(crate::hub::routes::voice::get_ringing_calls),
        )
        .route(
            "/api/chambers/{id}/calls/requests/{req_id}/decline",
            post(crate::hub::routes::voice::post_decline_call_request),
        )
        .route(
            "/api/chambers/{id}/calls/requests/{req_id}/dismiss",
            post(crate::hub::routes::voice::post_dismiss_call_request),
        )
        .route(
            "/api/push/vapid-key",
            get(crate::hub::routes::push::get_vapid_key),
        )
        .route(
            "/api/push/subscribe",
            post(crate::hub::routes::push::post_subscribe),
        )
        .route(
            "/api/push/unsubscribe",
            post(crate::hub::routes::push::post_unsubscribe),
        )
        .route(
            "/api/push/test",
            post(crate::hub::routes::push::post_test_push),
        )
        .route(
            "/api/chambers/{id}/start",
            post(crate::hub::routes::chamber::post_start),
        )
        .route(
            "/api/chambers/{id}/stop",
            post(crate::hub::routes::chamber::post_stop),
        )
        .route(
            "/api/chambers/{id}/restart",
            post(crate::hub::routes::chamber::post_restart),
        )
        .route(
            "/api/chambers/{id}/reset",
            post(crate::hub::routes::chamber::post_reset),
        )
        .route(
            "/api/chambers/{id}/archive",
            post(crate::hub::routes::chamber::post_archive),
        )
        .route(
            "/api/chambers/{id}/unarchive",
            post(crate::hub::routes::chamber::post_unarchive),
        )
        .route(
            "/api/chambers/{id}/delete",
            post(crate::hub::routes::chamber::post_delete),
        )
        .route(
            "/api/chambers/{id}/uploads",
            post(crate::hub::routes::files::post_upload),
        )
        .route(
            "/api/chambers/{id}/files/{name}",
            get(crate::hub::routes::files::get_file),
        )
        .route(
            "/api/chambers/{id}/file",
            get(crate::hub::routes::files::get_chamber_file),
        )
        .route("/api/events", get(crate::hub::routes::events::get_events))
        .route(
            "/api/whoami",
            get(crate::hub::routes::tokens_api::get_whoami),
        )
        .route(
            "/api/tokens",
            get(crate::hub::routes::tokens_api::get_tokens)
                .post(crate::hub::routes::tokens_api::post_token),
        )
        .route(
            "/api/tokens/{name}/revoke",
            post(crate::hub::routes::tokens_api::post_revoke),
        )
        .with_state(app);
    // The console fallback needs no `AppState`, so it is attached after
    // `with_state` and only ever sees paths no hub route claimed.
    let console = Arc::new(config.console_source());
    let router =
        router.fallback(move |req| crate::hub::routes::console::serve(console.clone(), req));
    let router = router
        // Bound the buffered body so the 25 MB attachment cap binds before an
        // unbounded upload is read into memory. The slack covers multipart
        // framing overhead; the exact cap is enforced in `post_upload`.
        .layer(axum::extract::DefaultBodyLimit::max(
            crate::hub::routes::files::MAX_ATTACHMENT_BYTES + 1024 * 1024,
        ))
        .layer(axum::Extension(crate::hub::config::OwnerName(
            config.owner_name,
        )));
    crate::hub::security::apply(router, configured_hosts)
}

/// Public-mode router: same routes, wrapped in the bearer-token guard.
///
/// The `Extension(ctx)` layer sits *inside* the guard, so by the time a handler
/// runs the request carries both the resolved `Role` (inserted by the guard)
/// and the live token store. Open (loopback) mode builds the router without it,
/// which is how the token-management handlers know to answer 503.
pub fn build_router_public(app: Arc<WebAppState>, ctx: Arc<crate::hub::auth::AuthCtx>) -> Router {
    build_router_public_with_config(
        app,
        ctx,
        crate::hub::config::load_config().unwrap_or_default(),
    )
}

/// As [`build_router_public`], with the config supplied rather than read from
/// disk. See [`build_router_with_config`].
pub fn build_router_public_with_config(
    app: Arc<WebAppState>,
    ctx: Arc<crate::hub::auth::AuthCtx>,
    config: crate::hub::config::HubConfig,
) -> Router {
    app.set_auth_ctx(ctx.clone());
    let router = build_router_with_config(app.clone(), config).layer(axum::Extension(ctx.clone()));
    crate::hub::auth::apply_auth(router, app, ctx)
}

/// Make sure a public hub has an owner token, creating one on first run.
///
/// Public mode is the default, so a missing owner token is the normal state of
/// a brand-new hub, not an operator error: the hub mints one instead of
/// refusing to start (a hub nobody can administer *is* the failure this used
/// to prevent, and creating the token prevents it just as well).
///
/// Returns `Some(token)` only when it had to create it, so a caller at a
/// terminal can show it. An existing token is never re-read out of the store
/// here; `cryohub token owner` is how it is printed again.
pub fn ensure_owner_token() -> anyhow::Result<Option<String>> {
    ensure_owner_token_at(&crate::hub::tokens::default_tokens_path())
}

/// [`ensure_owner_token`] against an explicit store path.
pub fn ensure_owner_token_at(path: &std::path::Path) -> anyhow::Result<Option<String>> {
    Ok(ensure_owner_token_with_receipt_at(path)?.map(|(token, _)| token))
}

/// Ensure an owner token exists in the default token store, returning BOTH the
/// newly generated secret AND the exact lock-captured [`TokenMutationReceipt`]
/// so service-mode `cryohub start` can roll back without losing recovered
/// invitations or clobbering concurrent token mutations (Round 51 P2-2).
pub fn ensure_owner_token_with_receipt(
) -> anyhow::Result<Option<(String, crate::hub::auth::TokenMutationReceipt)>> {
    ensure_owner_token_with_receipt_at(&crate::hub::tokens::default_tokens_path())
}

/// [`ensure_owner_token_with_receipt`] against an explicit store path.
pub fn ensure_owner_token_with_receipt_at(
    path: &std::path::Path,
) -> anyhow::Result<Option<(String, crate::hub::auth::TokenMutationReceipt)>> {
    ensure_owner_token_with_receipt_cancellable_at(
        path,
        std::time::Duration::from_secs(30),
        crate::process::is_mutation_cancelled,
    )
}

/// Bounded, cancellation-aware [`ensure_owner_token_with_receipt`] for
/// standalone startup transactions so a stalled token lock holder cannot make
/// Ctrl+C / SIGTERM hang indefinitely (Round 53 P2-2).
pub fn ensure_owner_token_with_receipt_cancellable(
    timeout: std::time::Duration,
    is_cancelled: impl Fn() -> bool,
) -> anyhow::Result<Option<(String, crate::hub::auth::TokenMutationReceipt)>> {
    ensure_owner_token_with_receipt_cancellable_at(
        &crate::hub::tokens::default_tokens_path(),
        timeout,
        is_cancelled,
    )
}

pub fn ensure_owner_token_with_receipt_cancellable_at(
    path: &std::path::Path,
    timeout: std::time::Duration,
    is_cancelled: impl Fn() -> bool,
) -> anyhow::Result<Option<(String, crate::hub::auth::TokenMutationReceipt)>> {
    let loaded =
        crate::hub::auth::load_tokens_synchronized_cancellable(path, timeout, &is_cancelled)?;
    if let Some(existing) = loaded.owner {
        if !crate::hub::tokens::TokenFile::is_valid_owner_token(&existing) {
            anyhow::bail!(
                "existing owner token in {} is empty or invalid (must be non-empty visible ASCII); \
                 remove the invalid `owner` entry (or delete the token file) and re-run `cryohub start --public`, `cryohub setup`, or `cryohub token owner` to generate a new owner token",
                path.display()
            );
        }
        return Ok(None);
    }
    let (created, receipt) = crate::hub::auth::AuthCtx::mutate_at_returning_receipt_cancellable(
        path,
        timeout,
        &is_cancelled,
        |store| {
            if let Some(existing) = store.owner.as_deref() {
                if !crate::hub::tokens::TokenFile::is_valid_owner_token(existing) {
                    anyhow::bail!(
                        "existing owner token in {} is empty or invalid (must be non-empty visible ASCII); \
                         remove the invalid `owner` entry (or delete the token file) and re-run `cryohub start --public`, `cryohub setup`, or `cryohub token owner` to generate a new owner token",
                        path.display()
                    );
                }
                return Ok(None);
            }
            Ok(Some(store.ensure_owner()?))
        },
    )
    .map_err(|e| match e {
        crate::hub::auth::MutateError::Rejected(e) => e,
        crate::hub::auth::MutateError::Persist(e) => {
            let ctx = crate::hub::auth::persist_error_context(&e);
            e.context(ctx)
        }
    })?;
    match (created, receipt) {
        (Some(token), Some(rcpt)) => Ok(Some((token, rcpt))),
        _ => Ok(None),
    }
}

/// Announce a freshly created owner token during `cryohub start`.
///
/// Enforces the terminal-only credential invariant (`AGENTS.md`): the secret is
/// printed ONLY when stdout is an interactive terminal. When stdout is
/// redirected or captured (such as logs, pipes, or automation), only safe
/// retrieval instructions are emitted without the token (Round 77 P2-8).
pub fn announce_owner_token(token: &str) {
    announce_owner_token_at(token, &crate::hub::tokens::default_tokens_path());
}

/// Announce a freshly created owner token, displaying `store_path` as its
/// storage location (e.g., `cryohub.db` in v2 or `cryohub-tokens.json` in v1).
pub fn announce_owner_token_at(token: &str, store_path: &std::path::Path) {
    use std::io::IsTerminal;
    let mut stdout = std::io::stdout().lock();
    let mut stderr = std::io::stderr().lock();
    announce_owner_token_to(
        token,
        std::io::stdout().is_terminal(),
        store_path,
        &mut stdout,
        &mut stderr,
    );
}

/// Return `true` when `<CRYO_HOME>/cryohub.db` is the authoritative token
/// backend (either v1→v2 migration has completed, or the SQLite DB already
/// holds an active owner token).
pub fn v2_db_is_authoritative_for_tokens(db_path: &std::path::Path) -> bool {
    if !db_path.is_file() {
        return false;
    }
    let Ok(db) = crate::db::Db::open(db_path) else {
        return false;
    };
    db.get_meta(crate::db::migrate_v1::META_V1_MIGRATED_AT)
        .ok()
        .flatten()
        .is_some()
        || db.get_active_owner_token().ok().flatten().is_some()
}

pub(crate) fn announce_owner_token_to(
    token: &str,
    stdout_is_terminal: bool,
    tokens_path: &std::path::Path,
    out: &mut dyn std::io::Write,
    err: &mut dyn std::io::Write,
) {
    if stdout_is_terminal {
        let _ = writeln!(
            out,
            "Owner token (save it — or reprint later with `cryohub token owner`):\n{token}"
        );
    } else {
        let _ = writeln!(
            out,
            "Owner token minted (suppressed because stdout is not a terminal; run `cryohub token owner` in a terminal to display it)."
        );
    }
    let _ = writeln!(err, "Stored in {}", tokens_path.display());
}

/// Service-unit entry point: captures the pinned configuration directory
/// identity BEFORE reading `cryohub.toml`, overlays unit flag overrides in
/// memory, binds canonical config & token paths throughout startup, and
/// revalidates the configuration directory after blocking DNS and token-store
/// operations (Round 60 P2-3).
pub async fn serve_daemon(
    host: Option<String>,
    port: Option<u16>,
    public: Option<bool>,
) -> anyhow::Result<()> {
    serve_inner(host, port, public, None, None, None).await
}

/// Serve the hub. In `public` mode every `/api` route is behind the bearer
/// guard; otherwise the hub is the loopback-only dashboard it has always been.
///
/// The owner token is settled *first*, before any workspace scan or socket
/// bind: a public hub without an owner token could never be administered, and
/// discovering that after the port is open would be worse than not starting at
/// all. `cryohub start` normally creates it a moment earlier; this call is what
/// covers `cryohub daemon` after someone deletes the store.
pub async fn serve(host: &str, port: u16, public: bool) -> anyhow::Result<()> {
    serve_with_paths(host, port, public, None, None).await
}

/// Like [`serve`], but binds configuration and token loading to explicitly
/// verified pinned paths (used by foreground `cryohub start --foreground` so a
/// concurrent config-directory retarget after token creation cannot reload
/// config or tokens from a different directory) (Round 58 P2-4).
pub async fn serve_with_paths(
    host: &str,
    port: u16,
    public: bool,
    config_path: Option<&std::path::Path>,
    tokens_path: Option<&std::path::Path>,
) -> anyhow::Result<()> {
    serve_with_paths_and_pin(host, port, public, config_path, tokens_path, None).await
}

/// Like [`serve_with_paths`], also verifying the configuration directory
/// identity matches the caller's pre-verified [`PinnedConfigDirId`] before the
/// first configuration read so replacing the directory at the same canonical
/// pathname between transaction-lock release and server startup is rejected
/// (Round 61 P2-8).
pub async fn serve_with_paths_and_pin(
    host: &str,
    port: u16,
    public: bool,
    config_path: Option<&std::path::Path>,
    tokens_path: Option<&std::path::Path>,
    expected_dir_id: Option<crate::hub::config::PinnedConfigDirId>,
) -> anyhow::Result<()> {
    serve_inner(
        Some(host.to_string()),
        Some(port),
        Some(public),
        config_path,
        tokens_path,
        expected_dir_id,
    )
    .await
}

type PreparedHubStartup = (
    Arc<WebAppState>,
    crate::hub::config::HubConfig,
    Option<Arc<crate::hub::auth::AuthCtx>>,
    Vec<std::net::SocketAddr>,
);

/// Prepare hub startup state while pinning configuration directory identity
/// BEFORE the first configuration read, routing config and token loading
/// through canonical pinned paths, and revalidating directory identity after
/// blocking DNS and token-store operations (Round 60 P2-3, Round 61 P2-8).
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) async fn prepare_hub_startup_with_hook(
    host_override: Option<String>,
    port_override: Option<u16>,
    public_override: Option<bool>,
    config_path: Option<&std::path::Path>,
    tokens_path: Option<&std::path::Path>,
    expected_dir_id: Option<crate::hub::config::PinnedConfigDirId>,
    after_config_load: Option<&dyn Fn()>,
) -> anyhow::Result<PreparedHubStartup> {
    prepare_hub_startup_inner(
        host_override,
        port_override,
        public_override,
        config_path,
        tokens_path,
        expected_dir_id,
        after_config_load,
        true,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn prepare_hub_startup_inner(
    host_override: Option<String>,
    port_override: Option<u16>,
    public_override: Option<bool>,
    config_path: Option<&std::path::Path>,
    tokens_path: Option<&std::path::Path>,
    expected_dir_id: Option<crate::hub::config::PinnedConfigDirId>,
    after_config_load: Option<&dyn Fn()>,
    init_legacy_tokens: bool,
) -> anyhow::Result<PreparedHubStartup> {
    crate::hub::paths::validate_xdg_env()?;
    let raw_cfg_dir = config_path
        .and_then(|p| p.parent())
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(crate::hub::paths::hub_config_dir);
    let observed_dir_id = crate::hub::config::PinnedConfigDirId::capture_existing(&raw_cfg_dir)?;
    let mut pinned_dir_id = match (expected_dir_id, observed_dir_id) {
        (Some(exp), Some(cur)) if exp.matches(&cur) => Some(exp),
        (Some(exp), Some(cur)) => anyhow::bail!(
            "Cryohub configuration directory {} changed identity before server startup \
             (expected {}, got {}); refusing to start",
            raw_cfg_dir.display(),
            exp.canonical_dir().display(),
            cur.canonical_dir().display()
        ),
        (Some(exp), None) => anyhow::bail!(
            "Cryohub configuration directory {} disappeared before server startup (was {}); refusing to start",
            raw_cfg_dir.display(),
            exp.canonical_dir().display()
        ),
        (None, cur) => cur,
    };

    let effective_cfg_path = match (config_path, pinned_dir_id.as_ref()) {
        (Some(p), Some(id)) => match p.file_name() {
            Some(name) => id.canonical_dir().join(name),
            None => p.to_path_buf(),
        },
        (Some(p), None) => p.to_path_buf(),
        (None, Some(id)) => id.canonical_dir().join("cryohub.toml"),
        (None, None) => crate::hub::paths::hub_config_path(),
    };
    let mut effective_tokens_path = match (tokens_path, pinned_dir_id.as_ref()) {
        (Some(p), Some(id)) if p.parent() == Some(raw_cfg_dir.as_path()) => match p.file_name() {
            Some(name) => id.canonical_dir().join(name),
            None => p.to_path_buf(),
        },
        (Some(p), _) => p.to_path_buf(),
        (None, Some(id)) => id.canonical_dir().join("cryohub-tokens.json"),
        (None, None) => crate::hub::tokens::default_tokens_path(),
    };

    let loaded_config = crate::hub::config::load_config_at(&effective_cfg_path)?;
    let config = crate::hub::config::overlay_config(
        loaded_config,
        host_override,
        port_override,
        public_override,
        None,
    );
    crate::hub::config::validate_runtime_config_for(&config, &effective_cfg_path)?;

    if let Some(hook) = after_config_load {
        hook();
    }

    // Resolve the bind address up front so open (unauthenticated) mode cannot
    // be tricked into binding a non-loopback address via DNS or `/etc/hosts`.
    let bind_addrs: Vec<std::net::SocketAddr> =
        tokio::net::lookup_host((config.host.as_str(), config.port))
            .await
            .map_err(|e| {
                anyhow::anyhow!(
                    "failed to resolve bind host '{}:{}': {e}",
                    config.host,
                    config.port
                )
            })?
            .collect();
    if bind_addrs.is_empty() {
        anyhow::bail!(
            "bind host '{}:{}' resolved to no addresses",
            config.host,
            config.port
        );
    }
    if !config.public {
        if let Some(non_loopback) = bind_addrs.iter().find(|addr| !addr.ip().is_loopback()) {
            anyhow::bail!(
                "Refusing to bind open (unauthenticated) mode to non-loopback address {non_loopback} \
                 (resolved from '{}'). Use 127.0.0.1 or enable --public.",
                config.host
            );
        }
    }

    let check_dir_consistency = |expected: &Option<crate::hub::config::PinnedConfigDirId>,
                                 stage: &str|
     -> anyhow::Result<
        Option<crate::hub::config::PinnedConfigDirId>,
    > {
        let current = crate::hub::config::PinnedConfigDirId::capture_existing(&raw_cfg_dir)?;
        match (expected.as_ref(), current) {
                (Some(orig), Some(cur)) if orig.matches(&cur) => Ok(Some(cur)),
                (Some(orig), Some(cur)) => anyhow::bail!(
                    "Cryohub configuration directory {} was retargeted {stage} (from {} to {}); refusing to start",
                    raw_cfg_dir.display(),
                    orig.canonical_dir().display(),
                    cur.canonical_dir().display()
                ),
                (Some(orig), None) => anyhow::bail!(
                    "Cryohub configuration directory {} disappeared {stage} (was {}); refusing to start",
                    raw_cfg_dir.display(),
                    orig.canonical_dir().display()
                ),
                (None, cur) => Ok(cur),
            }
    };

    let after_dns_id = check_dir_consistency(&pinned_dir_id, "during startup DNS resolution")?;
    if pinned_dir_id.is_none() {
        if let Some(cur) = after_dns_id {
            if cur.canonical_dir().join("cryohub.toml").exists() {
                anyhow::bail!(
                    "Cryohub configuration directory {} appeared concurrently with cryohub.toml during startup; refusing to start with stale defaults",
                    cur.canonical_dir().display()
                );
            }
            if tokens_path.is_none() {
                effective_tokens_path = cur.canonical_dir().join("cryohub-tokens.json");
            }
            pinned_dir_id = Some(cur);
        }
    }

    let ctx = if config.public && init_legacy_tokens {
        // Mint but do not print: this path is normally a launchd/systemd unit
        // whose stdout is a 0644 log file. The token is recoverable from the
        // store, so there is nothing to gain by leaking it into a log.
        if ensure_owner_token_at(&effective_tokens_path)?.is_some() {
            eprintln!("Created a new owner token — run `cryohub token owner` to print it.");
        }
        if pinned_dir_id.is_none() {
            if let Some(cur) =
                crate::hub::config::PinnedConfigDirId::capture_existing(&raw_cfg_dir)?
            {
                if cur.canonical_dir().join("cryohub.toml").exists() {
                    anyhow::bail!(
                        "Cryohub configuration directory {} appeared concurrently with cryohub.toml during startup; refusing to start with stale defaults",
                        cur.canonical_dir().display()
                    );
                }
                if tokens_path.is_none() {
                    effective_tokens_path = cur.canonical_dir().join("cryohub-tokens.json");
                }
                pinned_dir_id = Some(cur);
            }
        }
        Some(crate::hub::auth::AuthCtx::load(&effective_tokens_path)?)
    } else {
        None
    };

    let final_dir_id =
        check_dir_consistency(&pinned_dir_id, "during startup token initialization")?;
    if pinned_dir_id.is_none() {
        if let Some(ref cur) = final_dir_id {
            if cur.canonical_dir().join("cryohub.toml").exists() {
                anyhow::bail!(
                    "Cryohub configuration directory {} appeared concurrently with cryohub.toml during startup; refusing to start with stale defaults",
                    cur.canonical_dir().display()
                );
            }
        }
    }

    let app = Arc::new(WebAppState::from_config(&config));
    if let Some(dir_id) = final_dir_id {
        app.set_pinned_config_dir_id(dir_id);
    }
    if let Some(ref ctx) = ctx {
        app.set_auth_ctx(ctx.clone());
    }
    Ok((app, config, ctx, bind_addrs))
}

async fn serve_inner(
    host_override: Option<String>,
    port_override: Option<u16>,
    public_override: Option<bool>,
    config_path: Option<&std::path::Path>,
    tokens_path: Option<&std::path::Path>,
    expected_dir_id: Option<crate::hub::config::PinnedConfigDirId>,
) -> anyhow::Result<()> {
    let cryo_home = crate::db::default_cryo_home()?;
    let db_path = cryo_home.join("cryohub.db");
    let v2_authoritative = v2_db_is_authoritative_for_tokens(&db_path);
    let (prepared_app, config, legacy_ctx, bind_addrs) = prepare_hub_startup_inner(
        host_override,
        port_override,
        public_override,
        config_path,
        tokens_path,
        expected_dir_id,
        None,
        !v2_authoritative,
    )
    .await?;
    // Bind the HTTP listener BEFORE opening SQLite / acquiring `.cryohub.lock`
    // so a second hub instance targeting an already-bound port fails
    // immediately without mutating anything.
    let listener = tokio::net::TcpListener::bind(bind_addrs.as_slice()).await?;
    let bound = listener.local_addr()?;

    // Boot Cryohub v2 runtime: SQLite WAL DB → idempotent v1 migration →
    // in-process Supervisor → EventBus→SSE bridge & Push dispatcher →
    // single `hub.sock` IPC (agent-ready, operator-gated) → crash recovery &
    // resume of `running` chambers → operator gate open.
    let hub_sock = cryo_home.join("hub.sock");
    let effective_tokens_path = legacy_ctx
        .as_ref()
        .map(|c| c.path.clone())
        .or_else(|| tokens_path.map(std::path::Path::to_path_buf))
        .unwrap_or_else(crate::hub::tokens::default_tokens_path);
    let registry_dir = crate::registry::registry_dir_path()?;
    let target_chambers_root = cryo_home.join("chambers");
    let push_path = crate::hub::paths::hub_push_store_path();
    let extra_source_root = config.chamber_root.clone();
    let db = {
        let db_path_c = db_path.clone();
        let tokens_for_fallback = effective_tokens_path.clone();
        let sources = crate::db::migrate_v1::V1MigrationSources {
            registry_dir,
            target_chambers_root,
            tokens_path: Some(effective_tokens_path),
            push_path: Some(push_path),
        };
        let is_public = config.public;
        tokio::task::spawn_blocking(move || -> anyhow::Result<Arc<crate::db::Db>> {
            let db = Arc::new(crate::db::Db::open(&db_path_c)?);
            let report = crate::db::migrate_v1::migrate_v1_into_db_with_extra_root(
                &db,
                &sources,
                Some(&extra_source_root),
            )?;
            if !report.skipped_already_migrated && report.chambers_imported > 0 {
                eprintln!(
                    "[hub] migrated {} v1 chamber(s) into {}",
                    report.chambers_imported,
                    db_path_c.display()
                );
            }
            if is_public && db.get_active_owner_token()?.is_none() {
                // If an explicit legacy tokens file carries a valid owner token
                // (e.g., created before switching open -> public), import it
                // before minting a fresh SQLite owner token.
                let mut imported = false;
                if tokens_for_fallback.is_file() {
                    if let Ok(loaded) = crate::hub::tokens::load_tokens(&tokens_for_fallback) {
                        if let Some(ref owner) = loaded.owner {
                            if crate::hub::tokens::TokenFile::is_valid_owner_token(owner) {
                                let now = chrono::Local::now()
                                    .naive_local()
                                    .format(crate::db::DB_TIMESTAMP_FMT)
                                    .to_string();
                                let _ = db.import_owner_token(owner, &now)?;
                                imported = true;
                            }
                        }
                    }
                }
                if !imported {
                    let _ = db.ensure_owner_token()?;
                    eprintln!(
                        "Created a new owner token in {} — run `cryohub token owner` to print it.",
                        db_path_c.display()
                    );
                }
            }
            Ok(db)
        })
        .await??
    };

    let supervisor = Arc::new(crate::supervisor::Supervisor::new(
        Arc::clone(&db),
        cryo_home,
        hub_sock.clone(),
        crate::supervisor::SupervisorConfig::default(),
    )?);

    let app = Arc::new(WebAppState::from_v2(
        Arc::clone(&db),
        Arc::clone(&supervisor),
        &config,
    ));
    app.set_default_agent_explicit(prepared_app.is_default_agent_explicit());
    if let Some(dir_id) = prepared_app.pinned_config_dir_id() {
        app.set_pinned_config_dir_id(dir_id);
    }
    let ctx = if config.public {
        let v2_ctx = crate::hub::auth::AuthCtx::from_db(Arc::clone(&db));
        app.set_auth_ctx(Arc::clone(&v2_ctx));
        Some(v2_ctx)
    } else {
        None
    };

    // Bind `hub.sock` BEFORE resuming chambers so early worker RPCs succeed
    // immediately; hold `Operator` commands until recovery completes.
    let ipc_server =
        crate::hub::ipc::HubIpcServer::start_unready(hub_sock, Arc::clone(&supervisor))?;

    // Subscribe the push dispatcher BEFORE crash recovery / chamber startup so
    // no early `CallRing` event can be missed.
    let push_dispatcher = crate::hub::voice::push::spawn_call_ring_dispatcher(Arc::clone(&app));
    let recovery = supervisor.recover_and_start_all().await?;
    if recovery.recovered_sessions > 0 || recovery.resumed_chambers > 0 {
        eprintln!(
            "[hub] startup recovery: resumed={} recovered_sessions={} recovered_calls={}",
            recovery.resumed_chambers, recovery.recovered_sessions, recovery.recovered_calls
        );
    }
    push_dispatcher.reconcile_now();
    ipc_server.mark_ready();

    let router = match ctx {
        Some(ctx) => {
            println!("Cryochamber hub: PUBLIC mode (bearer auth enforced)");
            build_router_public_with_config(Arc::clone(&app), ctx, config)
        }
        None => build_router_with_config(Arc::clone(&app), config),
    };
    println!("Cryochamber hub: http://{bound}");

    let (http_shutdown_tx, http_shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let mut serve_handle = tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async move {
                let _ = http_shutdown_rx.await;
            })
            .await
    });
    let serve_res = tokio::select! {
        res = &mut serve_handle => match res {
            Ok(inner) => inner,
            Err(e) => Err(std::io::Error::other(format!("HTTP server task panicked: {e}"))),
        },
        _ = hub_shutdown_signal() => {
            // Terminate open SSE streams immediately, then drain active HTTP
            // requests up to a bounded 5-second ceiling so an idle or stalled
            // client connection can never hang hub shutdown.
            app.signal_shutdown();
            let _ = http_shutdown_tx.send(());
            match tokio::time::timeout(std::time::Duration::from_secs(5), &mut serve_handle).await {
                Ok(Ok(inner)) => inner,
                Ok(Err(e)) => Err(std::io::Error::other(format!("HTTP server task panicked: {e}"))),
                Err(_) => {
                    eprintln!("[hub] HTTP graceful drain timed out after 5s; forcing shutdown");
                    serve_handle.abort();
                    Ok(())
                }
            }
        }
    };
    // Stop supervised workers while `hub.sock` is still accepting in-flight
    // agent finalization RPCs, then tear down `hub.sock`.
    supervisor.shutdown_all().await;
    ipc_server.shutdown().await;
    serve_res?;
    Ok(())
}

async fn hub_shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}

/// Format a duration in milliseconds as a human-readable relative string.
/// Negative or zero values mean the time has passed.
pub fn format_relative_time(diff_ms: i64) -> String {
    match classify_relative_time(diff_ms) {
        RelativeTimeDisplay::Now => "now".to_string(),
        RelativeTimeDisplay::LessThanMinute => "<1m".to_string(),
        RelativeTimeDisplay::Minutes(minutes) => format!("{minutes}m"),
        RelativeTimeDisplay::HoursMinutes { hours, minutes } => format!("{hours}h {minutes}m"),
        RelativeTimeDisplay::DaysHours { days, hours } => format!("{days}d {hours}h"),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RelativeTimeDisplay {
    Now,
    LessThanMinute,
    Minutes(i64),
    HoursMinutes { hours: i64, minutes: i64 },
    DaysHours { days: i64, hours: i64 },
}

fn classify_relative_time(diff_ms: i64) -> RelativeTimeDisplay {
    match diff_ms {
        ..=0 => RelativeTimeDisplay::Now,
        1..=59_999 => RelativeTimeDisplay::LessThanMinute,
        60_000..=3_599_999 => RelativeTimeDisplay::Minutes(diff_ms / 60_000),
        3_600_000..=86_399_999 => RelativeTimeDisplay::HoursMinutes {
            hours: diff_ms / 3_600_000,
            minutes: (diff_ms % 3_600_000) / 60_000,
        },
        _ => RelativeTimeDisplay::DaysHours {
            days: diff_ms / 86_400_000,
            hours: (diff_ms % 86_400_000) / 3_600_000,
        },
    }
}

#[cfg(test)]
#[path = "../unit_tests/hub/mod.rs"]
mod tests;
