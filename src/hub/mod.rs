pub mod auth;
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
/// Enforces the terminal-only credential invariant (`CLAUDE.md`): the secret is
/// printed ONLY when stdout is an interactive terminal. When stdout is
/// redirected or captured (such as logs, pipes, or automation), only safe
/// retrieval instructions are emitted without the token (Round 77 P2-8).
pub fn announce_owner_token(token: &str) {
    use std::io::IsTerminal;
    let mut stdout = std::io::stdout().lock();
    let mut stderr = std::io::stderr().lock();
    announce_owner_token_to(
        token,
        std::io::stdout().is_terminal(),
        &crate::hub::tokens::default_tokens_path(),
        &mut stdout,
        &mut stderr,
    );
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

    let ctx = if config.public {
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
    let (app, config, ctx, bind_addrs) = prepare_hub_startup_with_hook(
        host_override,
        port_override,
        public_override,
        config_path,
        tokens_path,
        expected_dir_id,
        None,
    )
    .await?;
    // Bind the HTTP listener BEFORE any startup mutations or orphan claim
    // recovery so a second hub instance targeting an already-bound port fails
    // immediately without touching the running hub's active call claims
    // (Round 78 P2-9).
    let listener = tokio::net::TcpListener::bind(bind_addrs.as_slice()).await?;
    let bound = listener.local_addr()?;

    // Acquire non-blocking exclusive serving ownership across the global
    // registry domain BEFORE enabling legacy (unleased) startup orphan
    // recovery so two hubs with different `chamber_root` paths sharing the same
    // user registry cannot clobber each other's claims (Round 78 P2-9,
    // Round 79 P2-1). All production claims also hold kernel-enforced per-claim
    // advisory `flock` leases.
    let serve_lock_path = crate::hub::paths::hub_global_serve_lock_path();
    let _global_serve_lock = match crate::persistence::FileLock::try_lock_exclusive(
        &serve_lock_path,
    ) {
        Ok(Some(lock)) => Some(lock),
        Ok(None) => {
            eprintln!(
                    "[hub] another Cryohub instance already holds {}; restricting startup recovery to dead-lease claims",
                    serve_lock_path.display()
                );
            None
        }
        Err(err) => {
            eprintln!(
                    "[hub] warning: could not acquire global serving lock {} ({err}); restricting startup recovery to dead-lease claims",
                    serve_lock_path.display()
                );
            None
        }
    };

    // Subscribe the push dispatcher BEFORE starting chamber watchers so no
    // early `CallRing` event can be dropped before subscription, record global
    // serving ownership (with precision-consistent whole-second legacy cutoff),
    // then refresh, recover orphaned claims, and run a deduplicated ringing
    // reconciliation pass (Round 79 P2-14, Round 80 P2-6).
    if _global_serve_lock.is_some() {
        app.enable_legacy_orphan_recovery();
    }
    let push_dispatcher = crate::hub::voice::push::spawn_call_ring_dispatcher(app.clone());
    let registry_had_err = app.refresh_async().await;
    app.recover_orphaned_call_claims(_global_serve_lock.is_some());
    push_dispatcher.reconcile_now();
    if registry_had_err {
        let app_retry = Arc::downgrade(&app);
        let push_retry = push_dispatcher.clone();
        let allow_unleased = _global_serve_lock.is_some();
        tokio::spawn(async move {
            let mut backoff = std::time::Duration::from_secs(1);
            loop {
                tokio::time::sleep(backoff).await;
                let Some(app) = app_retry.upgrade() else {
                    return;
                };
                if !app.refresh_async().await {
                    app.recover_orphaned_call_claims(allow_unleased);
                    push_retry.reconcile_now();
                    return;
                }
                backoff = backoff
                    .saturating_mul(2)
                    .min(std::time::Duration::from_secs(30));
            }
        });
    }
    app.spawn_registry_watch();
    let router = match ctx {
        Some(ctx) => {
            println!("Cryochamber hub: PUBLIC mode (bearer auth enforced)");
            build_router_public_with_config(app, ctx, config)
        }
        None => build_router_with_config(app, config),
    };
    println!("Cryochamber hub: http://{bound}");
    axum::serve(listener, router).await?;
    Ok(())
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
