// src/bin/cryohub.rs
//! Cryohub — global web dashboard for managing cryochambers.

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use std::io::IsTerminal;

const SERVICE_LABEL: &str = "hub";

#[derive(Parser)]
#[command(
    name = "cryohub",
    about = "Cryochamber hub: global web dashboard",
    version
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Start the global hub (installs an OS service that survives reboot unless --foreground)
    Start {
        /// Host to listen on (overrides cryohub.toml)
        #[arg(long)]
        host: Option<String>,
        /// Port to listen on (overrides cryohub.toml)
        #[arg(long)]
        port: Option<u16>,
        /// Agent command to use when creating chambers (saved to cryohub.toml)
        #[arg(long)]
        default_agent: Option<String>,
        /// Run in foreground instead of installing a service
        #[arg(long)]
        foreground: bool,
        /// Enforce bearer auth (the default). Saved to cryohub.toml.
        #[arg(long)]
        public: bool,
        /// Run without authentication (open mode, loopback only). Sharing and
        /// invites do not work in open mode. Saved to cryohub.toml, so
        /// disabling auth is never implicit: a plain `cryohub start` keeps
        /// whatever mode is saved.
        #[arg(long, conflicts_with = "public")]
        no_public: bool,
    },
    /// Guided first-run setup: configure worker & optional voice agent, start Cryohub, set up HTTPS, and print link/QR
    Setup {
        /// Default worker agent command (skips interactive runner prompt)
        #[arg(long)]
        default_agent: Option<String>,
        /// Port to listen on (overrides cryohub.toml)
        #[arg(long)]
        port: Option<u16>,
        /// Public HTTPS URL or hostname (e.g. https://agents.example.com) for public_hosts and QR
        #[arg(long)]
        public_url: Option<String>,
        /// Enable Tailscale Serve HTTPS without prompting
        #[arg(long, conflicts_with_all = ["no_tailscale", "public_url"])]
        tailscale: bool,
        /// Skip Tailscale Serve detection and setup
        #[arg(long, conflicts_with = "tailscale")]
        no_tailscale: bool,
        /// Do not print the terminal QR code
        #[arg(long)]
        no_qr: bool,
        /// Print owner credentials (links/token/QR) even when stdout is not a terminal
        #[arg(long)]
        print_token: bool,
        /// Non-interactive mode: accept detected defaults without prompting
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Stop and remove the global hub service
    Stop,
    /// Restart the global hub service without reinstalling it
    Restart,
    /// Show whether the global hub service is installed.
    Status,
    /// Manage chambers (create, ls, status, start, stop, send, receive, log, export)
    #[command(visible_alias = "ch")]
    Chamber {
        #[command(subcommand)]
        action: cryochamber::hub::cli_chamber::ChamberAction,
    },
    /// Manage access tokens for --public mode
    Token {
        #[command(subcommand)]
        action: TokenAction,
    },
    /// Run the server in the current process (internal - used by the service)
    #[command(hide = true)]
    Daemon {
        #[arg(long)]
        host: Option<String>,
        #[arg(long)]
        port: Option<u16>,
        #[arg(long)]
        public: bool,
    },
}

#[derive(Subcommand)]
enum TokenAction {
    /// Create (if absent) and print the owner token
    Owner,
    /// Create a named invite scoped to chamber ids
    Create {
        #[arg(long)]
        name: String,
        /// Comma-separated chamber ids
        #[arg(long, value_delimiter = ',')]
        chambers: Vec<String>,
        /// Access tier: `visitor` (read-only voice Q&A) or `collaborator` (voice + agent actions)
        #[arg(long, default_value = "collaborator")]
        access: String,
    },
    /// List invites (never prints token strings)
    List,
    /// Revoke an invite by name
    Revoke { name: String },
}

fn main() -> Result<()> {
    cryochamber::process::init_startup_exe();
    let cli = Cli::parse();
    cryochamber::hub::paths::validate_xdg_env()?;
    match cli.command {
        Commands::Start {
            host,
            port,
            default_agent,
            foreground,
            public,
            no_public,
        } => cmd_start(
            host,
            port,
            default_agent,
            foreground,
            public_override(public, no_public),
        ),
        Commands::Setup {
            default_agent,
            port,
            public_url,
            tailscale,
            no_tailscale,
            no_qr,
            print_token,
            yes,
        } => cmd_setup(cryochamber::hub::setup::SetupOptions {
            default_agent,
            port,
            public_url,
            tailscale,
            no_tailscale,
            no_qr,
            print_token,
            yes,
        }),
        Commands::Stop => cmd_stop(),
        Commands::Restart => cmd_restart(),
        Commands::Status => cmd_status(),
        Commands::Chamber { action } => cryochamber::hub::cli_chamber::run(action),
        Commands::Token { action } => cmd_token(action),
        Commands::Daemon { host, port, public } => cmd_daemon(host, port, public.then_some(true)),
    }
}

/// Turn the two mode flags into an override for the saved config. Absent both,
/// `None` leaves the saved mode alone — public mode must survive a plain
/// restart, and turning it off must be deliberate.
fn public_override(public: bool, no_public: bool) -> Option<bool> {
    match (public, no_public) {
        (true, _) => Some(true),
        (false, true) => Some(false),
        (false, false) => None,
    }
}

fn cmd_start(
    host: Option<String>,
    port: Option<u16>,
    default_agent: Option<String>,
    foreground: bool,
    public: Option<bool>,
) -> Result<()> {
    if !foreground {
        // Validate PATH/XDG service serialization BEFORE acquiring locks or
        // persisting CLI overrides, chamber directories, or owner tokens (Round 49 P3-5).
        cryochamber::service::preflight_service_env()?;
    }
    let default_agent = match default_agent {
        Some(raw) => {
            let resolved = cryochamber::hub::agents::WorkerAgentHub::new()
                .resolve_input_spec(&raw)
                .context("Invalid --default-agent")?;
            if resolved.profile_id.is_some() {
                let path_env = std::env::var_os("PATH");
                let extra_bin = std::env::current_exe()
                    .ok()
                    .and_then(|p| p.parent().map(std::path::Path::to_path_buf));
                cryochamber::hub::agents::validate_resolved_executable(
                    &resolved,
                    None,
                    extra_bin.as_deref(),
                    path_env.as_deref(),
                )
                .context("Invalid --default-agent")?;
                Some(resolved.canonical_spec)
            } else {
                let normalized = cryochamber::hub::lifecycle::normalize_host_default_agent_command(
                    &resolved.command,
                )
                .context("Invalid --default-agent")?;
                Some(normalized)
            }
        }
        None => None,
    };
    let hub_lock = cryochamber::hub::config::acquire_hub_lock()?;
    let _cancel_guard = if !foreground {
        Some(cryochamber::process::enter_mutation_cancel_guard()?)
    } else {
        None
    };
    let check_cancelled = || -> Result<()> {
        if !foreground && cryochamber::process::is_mutation_cancelled() {
            anyhow::bail!(
                "cryohub start cancelled by {}",
                cryochamber::process::mutation_cancel_signal_name()
            );
        }
        Ok(())
    };
    let service_dir = cryochamber::hub::paths::hub_service_dir();
    hub_lock.verify_config_dir_unchanged()?;
    // Validate the effective configuration in memory FIRST (preserving exact
    // config errors such as relative `console_dir` / `chamber_root` or open-mode
    // bind policy), then preflight OS-service capability in service mode BEFORE
    // saving `cryohub.toml`, creating directories, or minting an owner token
    // (Round 49 P3-5, Round 57 P2-3).
    let base_config = cryochamber::hub::config::load_config_at(&hub_lock.pinned_config_path())?;
    hub_lock.verify_config_dir_unchanged()?;
    let preview_config = cryochamber::hub::config::overlay_config(
        base_config,
        host.clone(),
        port,
        public,
        default_agent.clone(),
    );
    cryochamber::hub::config::validate_runtime_config(&preview_config)?;
    if !foreground && preview_config.port == 0 {
        anyhow::bail!(
            "Invalid port 0 for persistent Cryohub service; pass --port <1-65535> \
             (or use --foreground for an ephemeral port)"
        );
    }
    check_cancelled()?;
    let service_snap = if !foreground {
        cryochamber::service::preflight_install(SERVICE_LABEL, &service_dir)?;
        check_cancelled()?;
        hub_lock.verify_config_dir_unchanged()?;
        let snap = cryochamber::service::snapshot(SERVICE_LABEL, &service_dir)?;
        hub_lock.verify_config_dir_unchanged()?;
        snap
    } else {
        None
    };
    check_cancelled()?;
    hub_lock.verify_config_dir_unchanged()?;
    let mut start_guard = if !foreground {
        Some(cryochamber::hub::config::HubStartRollbackGuard::new())
    } else {
        None
    };
    let rollback_on_err = |guard: &mut Option<cryochamber::hub::config::HubStartRollbackGuard>,
                           err: anyhow::Error|
     -> anyhow::Error {
        let _suppress = cryochamber::process::enter_rollback_cancel_suppress();
        if let Some(ref mut g) = guard {
            if let Err(rb_err) = g.rollback() {
                return err.context(format!(
                    "also failed to roll back startup persistence changes: {rb_err:#}"
                ));
            }
        }
        err
    };
    let startup_cfg = cryochamber::hub::config::effective_config_locked_for_start_with_policy(
        &hub_lock,
        host,
        port,
        public,
        default_agent,
        foreground,
    )?;
    let config = startup_cfg.config;
    let prior_cfg_path = startup_cfg.config_path;
    let prior_cfg_bytes = startup_cfg.prior_bytes;
    let expected_final_cfg_bytes = startup_cfg
        .receipt
        .as_ref()
        .map(|r| r.published_bytes.clone())
        .or_else(|| prior_cfg_bytes.clone());
    if let Some(ref mut g) = start_guard {
        g.set_config_receipt(startup_cfg.receipt);
    }
    if let Err(e) = check_cancelled() {
        return Err(rollback_on_err(&mut start_guard, e));
    }
    if let Some(ref mut g) = start_guard {
        if let Err(e) = g.create_chamber_root(&config.chamber_root) {
            return Err(rollback_on_err(&mut start_guard, e));
        }
    } else {
        std::fs::create_dir_all(&config.chamber_root)?;
    }
    if let Err(e) = check_cancelled() {
        return Err(rollback_on_err(&mut start_guard, e));
    }

    // Before binding a socket AND before installing a service: a public hub
    // needs an owner token to be administrable at all, and the operator has to
    // see it while they are still at the terminal — a service start would
    // otherwise print it into a log file nobody reads. In service mode, defer
    // announcing a newly minted token until installation succeeds so a clean
    // installation failure or verified rollback can undo the token without
    // printing stale credentials (Round 50 P3-1, Round 51 P2-2).
    let v2_db_path = cryochamber::db::default_cryo_home()
        .ok()
        .map(|h| h.join("cryohub.db"));
    let use_v2_sqlite_tokens = v2_db_path
        .as_deref()
        .is_some_and(cryochamber::hub::v2_db_is_authoritative_for_tokens);
    let mut foreground_token_receipt: Option<cryochamber::hub::auth::TokenMutationReceipt> = None;
    let mut minted_v2_owner_token: Option<(std::path::PathBuf, String)> = None;
    let minted_token = if config.public {
        if let Err(e) = hub_lock.verify_config_dir_unchanged() {
            return Err(rollback_on_err(&mut start_guard, e));
        }
        if use_v2_sqlite_tokens {
            let db_path = v2_db_path.clone().expect("checked v2 db path");
            let db = match cryochamber::db::Db::open(&db_path) {
                Ok(db) => db,
                Err(e) => return Err(rollback_on_err(&mut start_guard, e)),
            };
            match db.get_active_owner_token() {
                Ok(Some(_)) => None,
                Ok(None) => match db.ensure_owner_token() {
                    Ok(tok) => {
                        minted_v2_owner_token = Some((db_path, tok.clone()));
                        Some(tok)
                    }
                    Err(e) => return Err(rollback_on_err(&mut start_guard, e.into())),
                },
                Err(e) => return Err(rollback_on_err(&mut start_guard, e.into())),
            }
        } else {
            let tokens_path = hub_lock.pinned_config_dir().join("cryohub-tokens.json");
            match cryochamber::hub::ensure_owner_token_with_receipt_cancellable_at(
                &tokens_path,
                std::time::Duration::from_secs(30),
                || !foreground && cryochamber::process::is_mutation_cancelled(),
            ) {
                Ok(Some((tok, tok_receipt))) => {
                    if let Some(ref mut g) = start_guard {
                        g.set_token_receipt(tok_receipt);
                    } else {
                        foreground_token_receipt = Some(tok_receipt);
                    }
                    Some(tok)
                }
                Ok(None) => None,
                Err(e) => return Err(rollback_on_err(&mut start_guard, e)),
            }
        }
    } else {
        None
    };

    if foreground {
        // Revalidate pinned configuration directory AFTER the potentially
        // 30-second token-lock wait so a concurrent directory retarget cannot
        // announce a token from directory A while `serve()` reloads directory B
        // (Round 58 P2-4).
        if let Err(e) = hub_lock.verify_config_dir_unchanged() {
            if let Some((ref db_path, ref tok)) = minted_v2_owner_token {
                if let Err(re) = cryochamber::db::Db::open(db_path)
                    .and_then(|db| Ok(db.delete_owner_token_if_matches(tok)?))
                {
                    return Err(e.context(format!(
                        "also failed to roll back newly created SQLite owner token: {re:#}"
                    )));
                }
            }
            if let Some(ref tok_receipt) = foreground_token_receipt {
                if let Err(re) = cryochamber::hub::auth::rollback_token_mutation(tok_receipt) {
                    return Err(e.context(format!(
                        "also failed to roll back newly created owner token: {re:#}"
                    )));
                }
            }
            return Err(e);
        }
        let pinned_cfg_path = hub_lock.pinned_config_path();
        let pinned_tokens_path = hub_lock.pinned_config_dir().join("cryohub-tokens.json");
        let pinned_dir_id = hub_lock.pinned_config_dir_id();
        if let Some(token) = minted_token {
            if let Some((ref db_path, _)) = minted_v2_owner_token {
                cryochamber::hub::announce_owner_token_at(&token, db_path);
            } else {
                cryochamber::hub::announce_owner_token(&token);
            }
        }
        // Release the transaction lock before blocking in the HTTP server so
        // in-daemon Console Settings updates (`POST /api/config`) can acquire it.
        drop(hub_lock);
        let rt = tokio::runtime::Runtime::new()?;
        return rt.block_on(cryochamber::hub::serve_with_paths_and_pin(
            &config.host,
            config.port,
            config.public,
            Some(&pinned_cfg_path),
            Some(&pinned_tokens_path),
            Some(pinned_dir_id),
        ));
    }

    let rollback_v2_token_if_minted =
        |v2_minted: &Option<(std::path::PathBuf, String)>| -> Result<()> {
            if let Some((ref db_path, ref tok)) = v2_minted {
                let db = cryochamber::db::Db::open(db_path)?;
                let _ = db.delete_owner_token_if_matches(tok)?;
            }
            Ok(())
        };
    let rollback_on_err = |guard: &mut Option<cryochamber::hub::config::HubStartRollbackGuard>,
                           v2_minted: &Option<(std::path::PathBuf, String)>,
                           err: anyhow::Error|
     -> anyhow::Error {
        let mut err = rollback_on_err(guard, err);
        if let Err(rb_err) = rollback_v2_token_if_minted(v2_minted) {
            err = err.context(format!(
                "also failed to roll back newly created SQLite owner token: {rb_err:#}"
            ));
        }
        err
    };

    let exe = match std::env::current_exe().context("Failed to resolve cryohub executable path") {
        Ok(exe) => exe,
        Err(e) => return Err(rollback_on_err(&mut start_guard, &minted_v2_owner_token, e)),
    };
    if let Err(e) = std::fs::create_dir_all(&service_dir) {
        return Err(rollback_on_err(
            &mut start_guard,
            &minted_v2_owner_token,
            e.into(),
        ));
    }
    // The installed unit re-invokes this binary. The mode is persisted in
    // cryohub.toml, but pass it explicitly too so the unit is self-describing.
    let args: &[&str] = if config.public {
        &["daemon", "--public"]
    } else {
        &["daemon"]
    };
    let log_path = cryochamber::hub::paths::hub_log_path();
    if let Some(parent) = log_path.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            return Err(rollback_on_err(
                &mut start_guard,
                &minted_v2_owner_token,
                e.into(),
            ));
        }
    }
    if let Err(e) = check_cancelled() {
        return Err(rollback_on_err(&mut start_guard, &minted_v2_owner_token, e));
    }
    if let Err(e) = hub_lock.verify_config_dir_unchanged() {
        return Err(rollback_on_err(&mut start_guard, &minted_v2_owner_token, e));
    }
    let rollback_service_install = |mut err: anyhow::Error,
                                    receipt: Option<
        cryochamber::service::ServiceInstallReceipt,
    >,
                                    mut service_snap: Option<
        cryochamber::service::ServiceSnapshot,
    >,
                                    mut start_guard: Option<
        cryochamber::hub::config::HubStartRollbackGuard,
    >,
                                    minted_token: Option<String>,
                                    minted_v2_owner_token: Option<(std::path::PathBuf, String)>|
     -> anyhow::Error {
        let _suppress = cryochamber::process::enter_rollback_cancel_suppress();
        if cryochamber::service::is_clean_install_error(&err) {
            return rollback_on_err(&mut start_guard, &minted_v2_owner_token, err);
        }
        if cryochamber::service::is_shutdown_in_progress_error(&err) {
            if let Some(ref mut snap) = service_snap {
                snap.suppress_reactivation_for_shutdown();
            }
        }
        if service_snap.is_some() {
            // 1. Coordinate config restoration FIRST and verify on-disk bytes
            //    match `prior_cfg_bytes` so a failed config rollback or external
            //    replacement NEVER reactivates the prior service on unverified
            //    configuration (Round 51 P2-1, Round 52 P2-1).
            let mut cfg_verified = true;
            if let Some(ref mut g) = start_guard {
                if let Err(cfg_rb_err) = g.rollback_config_only() {
                    cfg_verified = false;
                    err = err.context(format!(
                        "also failed to restore cryohub.toml before service rollback: {cfg_rb_err:#}"
                    ));
                }
            }
            if cfg_verified {
                if let Err(retarget_err) = hub_lock.verify_config_dir_unchanged() {
                    cfg_verified = false;
                    err = err.context(format!(
                        "Cryohub configuration directory was retargeted during startup; refusing to reactivate previous service: {retarget_err:#}"
                    ));
                }
            }
            if cfg_verified
                && !cryochamber::hub::config::verify_config_bytes_match(
                    &prior_cfg_path,
                    prior_cfg_bytes.as_deref(),
                )
            {
                cfg_verified = false;
                err = err.context(
                    "cryohub.toml on disk no longer matches pre-startup configuration; refusing to reactivate previous service",
                );
            }
            // 2. Coordinate owner-token rollback BEFORE reactivating the prior
            //    service so a restored public daemon never loads our newly
            //    minted owner only to lose it to post-restart token removal
            //    (Round 52 P2-3).
            if let Some(ref mut g) = start_guard {
                if let Err(tok_rb_err) = g.rollback_tokens_only() {
                    err = err.context(format!(
                        "also failed to restore cryohub-tokens.json before service rollback: {tok_rb_err:#}"
                    ));
                }
            }
            if let Err(tok_rb_err) = rollback_v2_token_if_minted(&minted_v2_owner_token) {
                err = err.context(format!(
                    "also failed to roll back SQLite owner token before service rollback: {tok_rb_err:#}"
                ));
            }
            let abs_cfg_path = if prior_cfg_path.is_absolute() {
                prior_cfg_path.clone()
            } else if let Ok(cwd) = std::env::current_dir() {
                cwd.join(&prior_cfg_path)
            } else {
                prior_cfg_path.clone()
            };
            let prior_cfg_expect = cryochamber::service::OpenRestoreConfigExpectation {
                path: &abs_cfg_path,
                expected_bytes: prior_cfg_bytes.as_deref(),
            };
            match cryochamber::service::restore_snapshot_for_standalone_start(
                SERVICE_LABEL,
                &service_dir,
                service_snap.as_ref(),
                receipt.as_ref(),
                Some(&prior_cfg_expect),
                cfg_verified,
            ) {
                Ok(outcome) => {
                    if matches!(
                        outcome,
                        cryochamber::service::ServiceRestoreOutcome::Removed
                            | cryochamber::service::ServiceRestoreOutcome::RestoredInactive
                            | cryochamber::service::ServiceRestoreOutcome::RestoredUnloadedToPreserveInactivity
                    ) {
                        if let Some(ref mut g) = start_guard {
                            if let Err(dir_err) = g.rollback_dirs_only() {
                                err = err.context(format!(
                                    "also failed to roll back newly created chamber directories: {dir_err:#}"
                                ));
                            }
                        }
                    }
                    if outcome
                        == cryochamber::service::ServiceRestoreOutcome::RestoredUnloadedToPreserveInactivity
                    {
                        err = err.context(
                            "degraded rollback: restored previous LaunchAgent plist on disk and left it \
                             unloaded to avoid reactivating a previously stopped auto-starting service",
                        );
                    }
                    err
                }
                Err(svc_rb_err) => err.context(format!(
                    "also failed to restore previous OS service: {svc_rb_err:#}"
                )),
            }
        } else {
            match cryochamber::service::restore_snapshot_with_receipt(
                SERVICE_LABEL,
                &service_dir,
                None,
                receipt.as_ref(),
                false,
                None,
            ) {
                Ok(cryochamber::service::ServiceRestoreOutcome::Removed) => {
                    rollback_on_err(&mut start_guard, &minted_v2_owner_token, err)
                }
                Ok(other) => {
                    if let Some((ref db_path, ref tok)) = minted_v2_owner_token {
                        announce_minted_v2_token_if_still_active(db_path, tok);
                    } else {
                        announce_minted_token_if_still_active(
                            &hub_lock.pinned_config_dir().join("cryohub-tokens.json"),
                            minted_token.as_deref(),
                        );
                    }
                    err.context(format!(
                        "newly created OS service rollback ended in {other:?}; preserved startup state"
                    ))
                }
                Err(svc_rb_err) => {
                    if let Some((ref db_path, ref tok)) = minted_v2_owner_token {
                        announce_minted_v2_token_if_still_active(db_path, tok);
                    } else {
                        announce_minted_token_if_still_active(
                            &hub_lock.pinned_config_dir().join("cryohub-tokens.json"),
                            minted_token.as_deref(),
                        );
                    }
                    err.context(format!(
                        "also failed to remove newly created OS service: {svc_rb_err:#}"
                    ))
                }
            }
        }
    };

    // Use transactional installation with a pre-activation preflight so an
    // external edit to `cryohub.toml`, directory retarget, or cancellation
    // signal arriving before or during `systemctl enable` / plist loading
    // aborts BEFORE activating the service (Round 51 P2-1, Round 52 P2-1/P2-2/P2-3,
    // Round 59 P2-4, Round 62 P2-3).
    let before_activation = || -> Result<()> {
        check_cancelled()?;
        hub_lock.verify_config_dir_unchanged()?;
        if !cryochamber::hub::config::verify_config_bytes_match(
            &prior_cfg_path,
            expected_final_cfg_bytes.as_deref(),
        ) {
            anyhow::bail!(
                "cryohub.toml at {} changed externally before service activation; \
                 aborting without activating stale settings (concurrent edit preserved)",
                prior_cfg_path.display()
            );
        }
        Ok(())
    };
    let install_receipt = match cryochamber::service::install_transactional_with_preflight(
        SERVICE_LABEL,
        &service_dir,
        &exe,
        args,
        &log_path,
        true,
        service_snap.as_ref(),
        None,
        Some(&before_activation),
    ) {
        Ok(receipt) => receipt,
        Err(err) => {
            let receipt = cryochamber::service::partial_install_receipt(&err).cloned();
            return Err(rollback_service_install(
                err,
                receipt,
                service_snap,
                start_guard,
                minted_token,
                minted_v2_owner_token,
            ));
        }
    };
    let verify_post_install_unchanged = || -> Result<()> {
        check_cancelled()?;
        hub_lock.verify_config_dir_unchanged()?;
        // Confirm `cryohub.toml` on disk still matches the transaction's
        // expected persisted bytes before committing/reporting settings
        // (Round 61 P2-9, Round 69 P3-3).
        if !cryochamber::hub::config::verify_config_bytes_match(
            &prior_cfg_path,
            expected_final_cfg_bytes.as_deref(),
        ) {
            anyhow::bail!(
                "cryohub.toml at {} changed externally during service startup; \
                 aborting without reporting stale settings (concurrent edit preserved)",
                prior_cfg_path.display()
            );
        }
        Ok(())
    };
    if let Err(post_err) = verify_post_install_unchanged() {
        return Err(rollback_service_install(
            post_err,
            Some(install_receipt),
            service_snap,
            start_guard,
            minted_token,
            minted_v2_owner_token,
        ));
    }
    let pinned_cfg_path = hub_lock.pinned_config_path();
    let pinned_tokens_path = hub_lock.pinned_config_dir().join("cryohub-tokens.json");
    // Reconfirm the effective token store STILL contains the minted owner
    // token using the mutation cancellation predicate, then repeat cheap
    // cancellation + dir + config checks BEFORE printing success so a
    // concurrent change or signal during the token-lock wait rolls back
    // cleanly (Round 68 P3-6, Round 69 P3-3, Round 69 P3-4).
    let confirmed_minted_token = if let Some((ref db_path, ref tok)) = minted_v2_owner_token {
        Some(
            cryochamber::db::Db::open(db_path)
                .and_then(|db| Ok(db.get_active_owner_token()?))
                .map(|cur| cur.as_deref() == Some(tok.as_str())),
        )
    } else {
        reconfirm_minted_owner_token(&pinned_tokens_path, minted_token.as_deref())
    };
    if minted_token.is_some() {
        if let Err(post_tok_err) = verify_post_install_unchanged() {
            return Err(rollback_service_install(
                post_tok_err,
                Some(install_receipt),
                service_snap,
                start_guard,
                minted_token,
                minted_v2_owner_token,
            ));
        }
    }
    if let Some(status) = confirmed_minted_token {
        if let Some((ref db_path, ref tok)) = minted_v2_owner_token {
            emit_reconfirmed_owner_token_at(db_path, Some(tok.as_str()), status);
        } else {
            emit_reconfirmed_owner_token(&pinned_tokens_path, minted_token.as_deref(), status);
        }
    }
    drop(hub_lock);
    let actual_log = cryochamber::service::stdio_log_path(SERVICE_LABEL, &service_dir, &log_path);
    println!(
        "Cryohub service installed: {}",
        cryochamber::hub::setup::format_display_url(&config.host, config.port)
    );
    if config.public {
        println!("Mode: PUBLIC (bearer auth enforced on every /api route)");
    }
    println!("Chamber root: {}", config.chamber_root.display());
    println!("Default agent: {}", config.default_agent);
    println!("Console: {}", config.console_source().describe());
    println!("Config: {}", pinned_cfg_path.display());
    println!("Log: {}", actual_log.display());
    println!("Survives reboot. Stop with: cryohub stop");
    Ok(())
}

fn reconfirm_minted_owner_token(
    tokens_path: &std::path::Path,
    minted: Option<&str>,
) -> Option<Result<bool>> {
    let token = minted?;
    Some(
        cryochamber::hub::auth::load_tokens_synchronized_cancellable(
            tokens_path,
            std::time::Duration::from_secs(5),
            cryochamber::process::is_mutation_cancelled,
        )
        .map(|loaded| loaded.owner.as_deref() == Some(token)),
    )
}

fn emit_reconfirmed_owner_token(
    tokens_path: &std::path::Path,
    minted: Option<&str>,
    status: Result<bool>,
) {
    emit_reconfirmed_owner_token_at(tokens_path, minted, status);
}

fn emit_reconfirmed_owner_token_at(
    store_path: &std::path::Path,
    minted: Option<&str>,
    status: Result<bool>,
) {
    let Some(token) = minted else {
        return;
    };
    match status {
        Ok(true) => cryochamber::hub::announce_owner_token_at(token, store_path),
        Ok(false) => {
            println!(
                "Note: {} changed during service installation; run `cryohub token owner` to inspect the active owner token.",
                store_path.display()
            );
        }
        Err(e) => {
            println!(
                "Note: could not reconfirm owner token in {} after installation ({e:#}); run `cryohub token owner` to verify.",
                store_path.display()
            );
        }
    }
}

fn announce_minted_v2_token_if_still_active(db_path: &std::path::Path, minted: &str) {
    let status = cryochamber::db::Db::open(db_path)
        .and_then(|db| Ok(db.get_active_owner_token()?))
        .map(|cur| cur.as_deref() == Some(minted));
    emit_reconfirmed_owner_token_at(db_path, Some(minted), status);
}

fn announce_minted_token_if_still_active(tokens_path: &std::path::Path, minted: Option<&str>) {
    if let Some(status) = reconfirm_minted_owner_token(tokens_path, minted) {
        emit_reconfirmed_owner_token(tokens_path, minted, status);
    }
}

fn cmd_setup(opts: cryochamber::hub::setup::SetupOptions) -> Result<()> {
    let env = cryochamber::hub::setup::RealSetupEnv {
        service_label: SERVICE_LABEL,
    };
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let tty = cryochamber::hub::setup::TerminalCaps {
        stdin_tty: stdin.is_terminal(),
        stdout_tty: stdout.is_terminal(),
    };
    let mut reader = stdin.lock();
    let mut writer = stdout.lock();
    cryochamber::hub::setup::run_setup(&opts, &env, &mut reader, &mut writer, tty)?;
    Ok(())
}

fn cmd_stop() -> Result<()> {
    let _hub_lock = cryochamber::hub::config::acquire_hub_lock()?;
    let _cancel_guard = cryochamber::process::enter_mutation_cancel_guard()?;
    let service_dir = cryochamber::hub::paths::hub_service_dir();
    if cryochamber::service::uninstall(SERVICE_LABEL, &service_dir)? {
        println!("Cryohub service stopped and removed.");
        return Ok(());
    }
    println!("No global cryohub service installed.");
    print_legacy_installed();
    Ok(())
}

fn cmd_restart() -> Result<()> {
    let hub_lock = cryochamber::hub::config::acquire_hub_lock()?;
    let _cancel_guard = cryochamber::process::enter_mutation_cancel_guard()?;
    hub_lock.verify_config_dir_unchanged()?;
    let config = cryochamber::hub::config::load_config()?;
    hub_lock.verify_config_dir_unchanged()?;
    // Validate static path invariants early, but defer bind-policy checks
    // until installed daemon CLI overrides (`--public`, `--host`, `--port`)
    // have been overlaid onto the service's effective configuration so an
    // installed `--public` or loopback `--host` override is honored (Round 51 P3-3).
    config.validate_console_dir()?;
    config.validate_chamber_root()?;
    let service_dir = cryochamber::hub::paths::hub_service_dir();
    if cryochamber::service::restart_with_config_check(SERVICE_LABEL, &service_dir, |svc| {
        hub_lock.verify_config_dir_unchanged()?;
        if !svc.exe.is_absolute() || !cryochamber::lifecycle::is_executable_regular_file(&svc.exe) {
            anyhow::bail!(
                "Installed Cryohub service executable '{}' is missing or not executable; \
                 run `cryohub start` to reinstall the service",
                svc.exe.display()
            );
        }
        let path = svc.config_root.join("cryo").join("cryohub.toml");
        let base = cryochamber::hub::config::load_config_at(&path)?;
        hub_lock.verify_config_dir_unchanged()?;
        let effective = cryochamber::hub::config::overlay_config(
            base,
            svc.host_override.clone(),
            svc.port_override,
            svc.public_override,
            None,
        );
        if effective.port == 0 {
            anyhow::bail!(
                "Invalid port 0 for persistent Cryohub service (in {}); update `port` to 1-65535 and retry",
                path.display()
            );
        }
        cryochamber::hub::config::validate_runtime_config_for(&effective, &path)?;
        // When restarting a public Cryohub service, run a bounded, non-mutating
        // owner-provisioning feasibility check BEFORE restarting so an invalid
        // owner token, corrupt store, unusable token lock, or near-limit
        // ownerless invite store that cannot add an owner fails cleanly without
        // stopping a healthy running daemon (Round 67 P2-13, Round 68 P2-19).
        if effective.public {
            let v2_db_path = cryochamber::db::default_cryo_home()
                .ok()
                .map(|h| h.join("cryohub.db"));
            if let Some(ref db_path) =
                v2_db_path.filter(|p| cryochamber::hub::v2_db_is_authoritative_for_tokens(p))
            {
                let _ = cryochamber::db::Db::open(db_path).with_context(|| {
                    format!(
                        "Failed to open Cryohub SQLite database at {} before restarting public service",
                        db_path.display()
                    )
                })?;
            } else {
                let tokens_path = svc.config_root.join("cryo").join("cryohub-tokens.json");
                cryochamber::hub::auth::preflight_owner_provisioning_feasible_cancellable(
                    &tokens_path,
                    std::time::Duration::from_secs(5),
                    cryochamber::process::is_mutation_cancelled,
                )
                .with_context(|| {
                    format!(
                        "Failed to validate Cryohub token store / owner provisioning feasibility at {} before restarting public service",
                        tokens_path.display()
                    )
                })?;
            }
            hub_lock.verify_config_dir_unchanged()?;
        }
        Ok(())
    })? {
        println!("Cryohub service restarted.");
        return Ok(());
    }
    println!("No global cryohub service installed.");
    print_legacy_installed();
    Ok(())
}

fn cmd_status() -> Result<()> {
    let service_dir = cryochamber::hub::paths::hub_service_dir();
    let config = cryochamber::hub::config::load_config()?;
    if cryochamber::service::is_installed(SERVICE_LABEL, &service_dir) {
        println!(
            "Cryohub service: installed ({})",
            cryochamber::service::service_label(SERVICE_LABEL, &service_dir)
        );
        let fallback = cryochamber::hub::paths::hub_log_path();
        let log = cryochamber::service::stdio_log_path(SERVICE_LABEL, &service_dir, &fallback);
        if log.exists() {
            println!("Log: {}", log.display());
        }
    } else {
        println!("Cryohub service: not installed");
    }
    println!(
        "URL: {}",
        cryochamber::hub::setup::format_display_url(&config.host, config.port)
    );
    println!(
        "Mode: {}",
        if config.public {
            "public (bearer auth)"
        } else {
            "open (loopback)"
        }
    );
    println!("Chamber root: {}", config.chamber_root.display());
    println!("Default agent: {}", config.default_agent);
    println!("Console: {}", config.console_source().describe());
    println!(
        "Config: {}",
        cryochamber::hub::paths::hub_config_path().display()
    );
    print_legacy_installed();
    Ok(())
}

/// List older cwd-scoped hub services, if any, so users can clean them up
/// after upgrading to the single global hub service.
fn print_legacy_installed() {
    let service_dir = cryochamber::hub::paths::hub_service_dir();
    let installed = cryochamber::service::list_installed(SERVICE_LABEL);
    let others: Vec<_> = installed
        .into_iter()
        .filter(|s| s.dir.as_deref() != Some(service_dir.as_path()))
        .collect();
    if others.is_empty() {
        return;
    }
    println!("\nLegacy cwd-scoped cryohub services installed on this machine:");
    for s in others {
        match s.dir {
            Some(d) => println!("  {} → {}", s.label, d.display()),
            None => println!("  {} → (working directory not parseable)", s.label),
        }
    }
    println!("(These are from older Cryohub versions; remove them from their listed directories.)");
}

/// The service-unit entry point. Reads the config and honours the unit's flags
/// in memory only — a boot is not a configuration act, and re-saving here is
/// how an older binary once dropped a key it did not know.
fn cmd_daemon(host: Option<String>, port: Option<u16>, public: Option<bool>) -> Result<()> {
    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(cryochamber::hub::serve_daemon(host, port, public))
}

/// Unwrap a token transaction. Both failure modes abort the command; for
/// persistence failures, `persist_error_context` distinguishes clean
/// pre-publication aborts ("no change was made") from post-publication cleanup,
/// sync, or conflict failures where the new store may already be installed.
fn unwrap_mutation<T>(result: Result<T, cryochamber::hub::auth::MutateError>) -> Result<T> {
    use cryochamber::hub::auth::MutateError;
    match result {
        Ok(value) => Ok(value),
        Err(MutateError::Rejected(e)) => Err(e),
        Err(MutateError::Persist(e)) => {
            let ctx = cryochamber::hub::auth::persist_error_context(&e);
            Err(e.context(ctx))
        }
    }
}

fn cmd_token(action: TokenAction) -> Result<()> {
    use cryochamber::hub::{auth::AuthCtx, tokens};

    // When a v2 SQLite DB is authoritative under CRYO_HOME, operate directly on
    // SQLite so CLI token operations stay 100% consistent with Cryohub v2.
    if let Ok(cryo_home) = cryochamber::db::default_cryo_home() {
        let db_path = cryo_home.join("cryohub.db");
        if cryochamber::hub::v2_db_is_authoritative_for_tokens(&db_path) {
            let db = cryochamber::db::Db::open(&db_path)?;
            match action {
                TokenAction::Owner => {
                    let token = db.ensure_owner_token()?;
                    println!("{token}");
                    eprintln!("Owner token stored in {}", db_path.display());
                }
                TokenAction::Create {
                    name,
                    chambers,
                    access,
                } => {
                    let access: tokens::InviteAccess = access.parse()?;
                    let mut resolved = Vec::with_capacity(chambers.len());
                    for ch_ref in &chambers {
                        let decoded = cryochamber::hub::auth::decode_chamber_id(ch_ref);
                        let rec = db.resolve_chamber(&decoded)?.ok_or_else(|| {
                            anyhow::anyhow!("chamber '{ch_ref}' not found in cryohub.db")
                        })?;
                        if !resolved.contains(&rec.id) {
                            resolved.push(rec.id);
                        }
                    }
                    let (rec, raw_token) = db.create_invite(&name, &resolved, access)?;
                    println!("token: {raw_token}");
                    println!("access: {}", rec.role);
                    println!("link fragment: #invite={raw_token}");
                }
                TokenAction::List => {
                    let invites = db.list_invites(true)?;
                    if invites.is_empty() {
                        println!("(no invites)");
                        return Ok(());
                    }
                    println!("NAME\tACCESS\tSTATUS\tCHAMBERS\tCREATED\tREVOKED");
                    for i in invites {
                        let status = if i.revoked_at.is_some() {
                            "revoked"
                        } else {
                            "active"
                        };
                        println!(
                            "{}\t{}\t{}\t{}\t{}\t{}",
                            i.name,
                            i.role,
                            status,
                            i.chambers.join(","),
                            i.created_at,
                            i.revoked_at.as_deref().unwrap_or("-")
                        );
                    }
                }
                TokenAction::Revoke { name } => {
                    anyhow::ensure!(
                        db.revoke_invite_by_name(&name)?,
                        "no active invite named '{name}'"
                    );
                    println!("revoked {name}");
                }
            }
            return Ok(());
        }
    }

    // Go through `AuthCtx` rather than load/mutate/save by hand, so the CLI
    // gets the same transaction as the API: the change is persisted before it
    // is considered to have happened.
    let path = tokens::default_tokens_path();
    let ctx = AuthCtx::load(&path)?;
    match action {
        TokenAction::Owner => {
            let token = unwrap_mutation(ctx.mutate(|store| store.ensure_owner()))?;
            // Bare on stdout so `cryohub token owner` composes in a pipeline;
            // everything explanatory goes to stderr.
            println!("{token}");
            eprintln!("Owner token stored in {}", path.display());
        }
        TokenAction::Create {
            name,
            chambers,
            access,
        } => {
            let access: tokens::InviteAccess = access.parse()?;
            let invite = unwrap_mutation(
                ctx.mutate(|store| store.create_invite_with_access(&name, chambers, access)),
            )?;
            // The only moment this secret is ever printed — it is not
            // recoverable from `token list` or the API afterwards.
            println!("token: {}", invite.token);
            println!("access: {}", invite.access.as_str());
            println!("link fragment: #invite={}", invite.token);
        }
        TokenAction::List => {
            ctx.with_store(|store| {
                if store.invites.is_empty() {
                    println!("(no invites)");
                    return;
                }
                println!("NAME\tACCESS\tSTATUS\tCHAMBERS\tCREATED\tREVOKED");
                for i in &store.invites {
                    let status = if i.revoked_at.is_some() {
                        "revoked"
                    } else {
                        "active"
                    };
                    println!(
                        "{}\t{}\t{}\t{}\t{}\t{}",
                        i.name,
                        i.access.as_str(),
                        status,
                        i.chambers.join(","),
                        i.created_at,
                        i.revoked_at.as_deref().unwrap_or("-")
                    );
                }
            });
        }
        TokenAction::Revoke { name } => {
            unwrap_mutation(ctx.mutate(|store| {
                anyhow::ensure!(store.revoke(&name), "no active invite named '{name}'");
                Ok(())
            }))?;
            println!("revoked {name}");
        }
    }
    Ok(())
}
