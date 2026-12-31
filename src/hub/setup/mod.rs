//! Guided first-run setup for Cryohub (`cryohub setup`).
//!
//! Guides the operator through:
//! 1. **Worker agent** detection & selection (`default_agent` in `cryohub.toml`),
//! 2. Optional **Voice agent** status/setup (`cryohub-voice.toml`, mode `0600`,
//!    with fail-closed hidden terminal input and `sigaction`-restoring signal
//!    cleanup),
//! 3. Serialized, locked hub configuration + OS user service installation,
//!    managed-PID verification bound inside a zero-credential HMAC challenge-
//!    response readiness probe (Console `200` + API `401` + concrete loopback
//!    IP), optional **Tailscale Serve** private HTTPS + `public_hosts`, remote
//!    HTTPS origin verification for explicit `--public-url`, and browser/app
//!    admin links + terminal QR code (printed only on interactive stdout or
//!    with `--print-token`).

mod env;
mod probe;
mod rollback;
mod tailscale;
mod tty;

#[cfg(test)]
use std::any::Any;
use std::io::{BufRead, Write};
#[cfg(test)]
use std::path::Path;
#[cfg(test)]
use std::path::PathBuf;
#[cfg(test)]
use std::process::Command;
use std::time::Duration;

use anyhow::{bail, Context, Result};

#[cfg(test)]
use crate::hub::auth::{SETUP_CHALLENGE_HEADER, SETUP_PID_HEADER, SETUP_PROOF_HEADER};

use crate::hub::config::{is_loopback_host, HubConfig};
use crate::hub::voice::config::{DoubaoVoiceConfig, VoiceConfig};

use env::ConfigFileState;
pub use env::{RealSetupEnv, SetupEnv, SetupTransactionGuard};
pub use probe::{
    add_public_host, browser_admin_link, format_display_url, format_local_url,
    local_connect_is_loopback, native_app_link, parse_public_url, render_terminal_qr,
    verify_hub_ready_http, verify_remote_origin_http, verify_remote_origin_http_detailed,
    ParsedPublicUrl, RemoteOriginProbe,
};
pub use tailscale::{
    is_ipv4_loopback_reachable, parse_tailscale_dns_name, parse_tailscale_identity,
    parse_tailscale_identity_checked, parse_tailscale_serve_inspection_for_bind,
    parse_tailscale_serve_state, parse_tailscale_serve_state_for_bind, ForwardingProtocol,
    ForwardingRoute, ForwardingScope, TailscaleIdentity, TailscaleIdentityLookup,
    TailscaleServeInspection, TailscaleServeState,
};
pub use tty::TerminalCaps;

#[cfg(test)]
use crate::hub::lifecycle::resolve_relative_executable_path;
#[cfg(test)]
use crate::process::{mutation_cancel, run_command_with_timeout};
#[cfg(test)]
use env::classify_tailscale_status_output;
#[cfg(test)]
use probe::{
    verify_hub_ready_http_with_retry, verify_origin_routes_http, verify_origin_routes_http_detailed,
};
use rollback::SetupRollback;
#[cfg(test)]
use tailscale::{redact_proxy_target, sanitize_terminal_text, shell_quote_arg};
#[cfg(all(unix, test))]
use tty::read_hidden_line_on_fd;
use tty::{prompt_line, prompt_yes_no};

/// Built-in worker agent runners probed on `PATH` during `cryohub setup`.
/// Mirrors `src/agent.rs` (`resolve_agent`) and `console/src/api/agents.ts`.
pub const KNOWN_AGENT_RUNNERS: &[&str] = &["pi", "codex", "opencode", "kimi", "agy"];

/// Options for [`run_setup`], parsed from `cryohub setup` CLI flags.
#[derive(Debug, Clone, Default)]
pub struct SetupOptions {
    pub default_agent: Option<String>,
    pub port: Option<u16>,
    pub public_url: Option<String>,
    pub tailscale: bool,
    pub no_tailscale: bool,
    pub no_qr: bool,
    pub print_token: bool,
    pub yes: bool,
}

/// Result of a completed setup run, returned for callers and tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupOutcome {
    pub config: HubConfig,
    pub local_url: String,
    pub remote_url: Option<String>,
    pub voice_configured: bool,
    pub tailscale_enabled: bool,
    pub credentials_printed: bool,
    pub qr_printed: bool,
}

/// Detect which built-in worker runners from [`KNOWN_AGENT_RUNNERS`] are
/// available according to `check`.
pub fn detect_installed_agents_with(check: impl Fn(&str) -> bool) -> Vec<String> {
    KNOWN_AGENT_RUNNERS
        .iter()
        .copied()
        .filter(|runner| check(runner))
        .map(String::from)
        .collect()
}

#[cfg(test)]
pub(crate) fn normalize_setup_agent_command_with(
    raw: &str,
    extra_bin_dir: Option<&Path>,
    path_env: Option<&std::ffi::OsStr>,
) -> Result<String> {
    crate::hub::lifecycle::normalize_host_default_agent_command_with(raw, extra_bin_dir, path_env)
}

fn resolve_setup_agent_choice(
    raw: &str,
    persisted: bool,
    worker_cfg: Option<&crate::hub::agents::WorkerAgentsConfig>,
    worker_cfg_err: Option<&str>,
    env: &dyn SetupEnv,
) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("agent command is empty");
    }
    if let Some(id_part) = crate::hub::agents::parse_profile_spec(trimmed) {
        if let Some(err) = worker_cfg_err {
            bail!("{err}");
        }
        let id_trimmed = id_part.trim();
        let Some(profile) = worker_cfg.and_then(|c| c.find_profile(id_trimmed)) else {
            bail!("worker agent profile '{id_trimmed}' is not defined in cryohub-agents.toml");
        };
        env.validate_profile_agent(profile.command.trim())?;
        return Ok(crate::hub::agents::format_profile_spec(&profile.id));
    }
    if !persisted {
        if let Some(profile) = worker_cfg.and_then(|c| c.find_profile(trimmed)) {
            env.validate_profile_agent(profile.command.trim())?;
            return Ok(crate::hub::agents::format_profile_spec(&profile.id));
        }
    }
    let normalized = env.normalize_agent_command(trimmed)?;
    env.validate_agent(&normalized)?;
    Ok(normalized)
}

/// Outcome of the interactive worker-agent prompt: `(agent_cmd, explicitly_chosen)`.
#[allow(clippy::too_many_arguments)]
fn choose_default_agent(
    opts: &SetupOptions,
    current_agent: &str,
    has_explicit_default: bool,
    installed: &[String],
    env: &dyn SetupEnv,
    input: &mut dyn BufRead,
    output: &mut dyn Write,
    interactive: bool,
) -> Result<(String, bool)> {
    let (worker_cfg, worker_cfg_err) = match env.load_worker_agents_config() {
        Ok(cfg) => (cfg, None),
        Err(err) => (None, Some(format!("{err:#}"))),
    };

    if let Some(explicit) = opts.default_agent.as_deref() {
        let resolved = resolve_setup_agent_choice(
            explicit,
            false,
            worker_cfg.as_ref(),
            worker_cfg_err.as_deref(),
            env,
        )
        .context("Invalid --default-agent")?;
        return Ok((resolved, true));
    }

    let recommended_from_catalog = if !has_explicit_default {
        worker_cfg
            .as_ref()
            .and_then(|cfg| cfg.default_profile_id().and_then(|id| cfg.find_profile(id)))
            .and_then(|profile| {
                env.validate_profile_agent(profile.command.trim())
                    .ok()
                    .map(|()| crate::hub::agents::format_profile_spec(&profile.id))
            })
    } else {
        None
    };

    let recommended = if let Some(profile_spec) = recommended_from_catalog {
        profile_spec
    } else if let Ok(validated_current) = resolve_setup_agent_choice(
        current_agent,
        true,
        worker_cfg.as_ref(),
        worker_cfg_err.as_deref(),
        env,
    ) {
        validated_current
    } else if let Some(first) = installed.first() {
        let normalized = env
            .normalize_agent_command(first)
            .context("Failed to normalize detected worker agent")?;
        env.validate_agent(&normalized)
            .context("Normalized detected worker agent failed validation")?;
        normalized
    } else {
        current_agent.to_string()
    };

    if installed.is_empty() && worker_cfg.as_ref().is_none_or(|c| c.agents.is_empty()) {
        writeln!(
            output,
            "No built-in worker agent ({}) found on PATH yet.",
            KNOWN_AGENT_RUNNERS.join(", ")
        )?;
        if !interactive {
            writeln!(
                output,
                "Keeping default worker agent `{recommended}` — install and authenticate one before starting a chamber, or pass `--default-agent <cmd>` for a custom runner."
            )?;
            return Ok((recommended, false));
        }
        writeln!(
            output,
            "Enter a custom worker agent command (or pass `--default-agent <cmd>`), or press Enter to keep `{recommended}`."
        )?;
    } else {
        if !installed.is_empty() {
            writeln!(output, "Detected worker agents: {}", installed.join(", "))?;
        }
        if !interactive {
            return Ok((recommended, false));
        }
    }

    loop {
        let Some(choice) = prompt_line(
            input,
            output,
            &format!("Default worker agent [{recommended}]: "),
        )?
        else {
            bail!("Setup cancelled (EOF on input). No configuration was modified.");
        };
        if choice.is_empty() {
            return Ok((recommended, false));
        }
        match resolve_setup_agent_choice(
            &choice,
            false,
            worker_cfg.as_ref(),
            worker_cfg_err.as_deref(),
            env,
        ) {
            Ok(resolved) => return Ok((resolved, true)),
            Err(e) => {
                writeln!(
                    output,
                    "  {e}. Try again or press Enter to use `{recommended}`."
                )?;
            }
        }
    }
}

enum VoicePromptOutcome {
    AlreadyConfigured,
    SkippedOrExistingPartial,
    PendingCreate(Box<VoiceConfig>),
}

/// Inspect existing voice configuration and optionally collect a new API key
/// interactively. Actual file publication is deferred until the cross-process
/// setup lock is held so concurrent setup runs cannot overwrite each other.
fn collect_voice_agent_choice(
    env: &dyn SetupEnv,
    input: &mut dyn BufRead,
    output: &mut dyn Write,
    interactive: bool,
    stdin_tty: bool,
) -> Result<VoicePromptOutcome> {
    let voice_path = env.voice_config_path();
    let file_exists = env.voice_config_exists();
    let existing = match env.load_voice_config() {
        Ok(cfg) => cfg,
        Err(e) => {
            writeln!(
                output,
                "Warning: existing voice config at {} could not be loaded ({e}); leaving it untouched.",
                voice_path.display()
            )?;
            return Ok(VoicePromptOutcome::SkippedOrExistingPartial);
        }
    };

    if let Some(ref cfg) = existing {
        if cfg.is_configured() {
            writeln!(
                output,
                "Voice agent: configured ({}, {})",
                cfg.summary_label(),
                voice_path.display()
            )?;
            return Ok(VoicePromptOutcome::AlreadyConfigured);
        }
    }

    // Never destructively rewrite an existing partial voice file (preserving
    // operator comments, unknown fields, and preventing silent reuse of a
    // custom or plaintext ws_url). Only write a brand-new minimal config here.
    if file_exists || existing.is_some() {
        writeln!(
            output,
            "Voice agent: existing {} has no active API key; leaving file untouched so your settings and comments are preserved. Add `[doubao].api_key` or `[qwen].api_key` for your selected provider (over wss://) to enable Voice Rooms.",
            voice_path.display()
        )?;
        return Ok(VoicePromptOutcome::SkippedOrExistingPartial);
    }

    if interactive {
        let configure_now = prompt_yes_no(
            input,
            output,
            "Configure optional Voice Room agent (Doubao-Seed-Realtime) now?",
            false,
        )?;
        if configure_now {
            let Some(api_key) = env.read_secret_line(
                "Doubao-Seed-Realtime API key (input hidden, Enter to skip): ",
                input,
                output,
                stdin_tty,
            )?
            else {
                bail!("Setup cancelled (EOF on input). No configuration was modified.");
            };
            if !api_key.is_empty() {
                if api_key.chars().any(|c| c.is_control()) {
                    bail!("Voice API key must not contain control characters");
                }
                let cfg = VoiceConfig {
                    provider: "doubao".to_string(),
                    doubao: Some(DoubaoVoiceConfig::with_api_key(api_key)),
                    ..Default::default()
                };
                return Ok(VoicePromptOutcome::PendingCreate(Box::new(cfg)));
            }
        }
    }

    writeln!(
        output,
        "Voice agent: not configured (optional — text chat & chambers work without it; add {} for Voice Rooms & calls: https://giggleliu.github.io/cryochamber/guide/voice-and-calls.html#setup)",
        voice_path.display()
    )?;
    Ok(VoicePromptOutcome::SkippedOrExistingPartial)
}

struct MutationOutcome {
    config: HubConfig,
    token: String,
    local_url: String,
    log_path: std::path::PathBuf,
    managed_pid: u32,
    pinned_host: String,
    pinned_port: u16,
    ready_connect_host: String,
    ready_host_header: Option<String>,
    remote: Option<ParsedPublicUrl>,
    remote_verify_error: Option<String>,
    prepared_qr: Option<String>,
    qr_render_error: Option<String>,
    voice_configured: bool,
    tailscale_enabled: bool,
    verified_tailscale_id: Option<TailscaleIdentity>,
}

fn ensure_not_cancelled(env: &dyn SetupEnv) -> Result<()> {
    if env.is_cancelled() {
        bail!("Setup interrupted by signal; rolling back changes.");
    }
    Ok(())
}

/// Invoke `env.install_or_restart_service_with_preflight(config, ...)` while
/// keeping `rollback.service_touched` and `rollback.created_service_receipt`
/// strictly synchronized across clean, partial, and multi-install failures, and
/// checking cancellation, pinned directory identity, and `cryohub.toml` drift
/// at every pre-mutation and pre-activation boundary (Round 62 P2-3):
/// - Clean pre-write errors leave `service_touched` and any earlier receipt
///   untouched (while updating the receipt if a clean pre-activation revert
///   rewrote the unit to a new inode).
/// - Non-clean errors ALWAYS mark `service_touched = true` and update
///   `created_service_receipt` to the newly attached partial receipt (or clear
///   any stale earlier receipt to `None` when none is attached).
fn install_or_restart_service_tracked(
    env: &dyn SetupEnv,
    setup_lock: &dyn SetupTransactionGuard,
    config: &HubConfig,
    rollback: &mut SetupRollback,
) -> Result<std::path::PathBuf> {
    let expected_cfg_state = rollback
        .last_written_config_state
        .clone()
        .or_else(|| rollback.previous_config_state.clone());
    let external_cfg_detected = std::cell::Cell::new(false);
    let preflight = || -> Result<()> {
        ensure_not_cancelled(env)?;
        setup_lock.verify_dirs_unchanged()?;
        let actual = env.read_config_state()?;
        if actual != expected_cfg_state {
            external_cfg_detected.set(true);
            bail!(
                "cryohub.toml changed externally before service activation; \
                 aborting without activating stale settings (concurrent edit preserved)"
            );
        }
        Ok(())
    };
    let result = env.install_or_restart_service_with_preflight(
        config,
        rollback.service_snapshot.as_ref(),
        rollback.created_service_receipt.as_ref(),
        Some(&preflight),
    );
    if external_cfg_detected.get() {
        rollback.external_config_observed = true;
    }
    match result {
        Ok((log_path, receipt)) => {
            rollback.service_touched = true;
            rollback.created_service_receipt = Some(receipt);
            Ok(log_path)
        }
        Err(e) => {
            if crate::service::is_shutdown_in_progress_error(&e) {
                if let Some(ref mut snap) = rollback.service_snapshot {
                    snap.suppress_reactivation_for_shutdown();
                }
            }
            if crate::service::is_clean_install_error(&e) {
                if rollback.service_touched {
                    if let Some(reverted) = crate::service::partial_install_receipt(&e) {
                        rollback.created_service_receipt = Some(reverted.clone());
                    }
                }
            } else {
                rollback.service_touched = true;
                rollback.created_service_receipt =
                    crate::service::partial_install_receipt(&e).cloned();
            }
            Err(e)
        }
    }
}

/// Verify the managed OS service is active and suppress rollback reactivation
/// if an operator-initiated shutdown (`ActiveState=deactivating`) is observed
/// during readiness polling (Round 47 P2-2).
fn verify_service_active_tracked(env: &dyn SetupEnv, rollback: &mut SetupRollback) -> Result<u32> {
    match env.verify_service_active() {
        Ok(pid) => Ok(pid),
        Err(e) => {
            if crate::service::is_shutdown_in_progress_error(&e) {
                if let Some(ref mut snap) = rollback.service_snapshot {
                    snap.suppress_reactivation_for_shutdown();
                }
            }
            Err(e)
        }
    }
}

/// Verify HTTP readiness and suppress rollback reactivation if an operator
/// stopped the service (`ActiveState=deactivating`) during readiness polling
/// (Round 47 P2-2).
fn verify_hub_ready_tracked(
    env: &dyn SetupEnv,
    connect_host: &str,
    port: u16,
    owner_token: &str,
    expected_host_header: Option<&str>,
    expected_pid: Option<u32>,
    rollback: &mut SetupRollback,
) -> Result<String> {
    match env.verify_hub_ready(
        connect_host,
        port,
        owner_token,
        expected_host_header,
        expected_pid,
    ) {
        Ok(url) => Ok(url),
        Err(e) => {
            if crate::service::is_shutdown_in_progress_error(&e) {
                if let Some(ref mut snap) = rollback.service_snapshot {
                    snap.suppress_reactivation_for_shutdown();
                }
            }
            Err(e)
        }
    }
}

/// Verify `cryohub.toml` has not been externally modified on disk since our
/// last write (so concurrent comments, formatting, unknown keys, or setting
/// edits by an uncoordinated editor are NEVER overwritten), then add `host` to
/// `public_hosts` and persist atomically.
#[allow(clippy::too_many_arguments)]
fn merge_and_save_public_host(
    env: &dyn SetupEnv,
    setup_lock: &dyn SetupTransactionGuard,
    config: &mut HubConfig,
    host: &str,
    pinned_host: &str,
    pinned_port: u16,
    rollback: &mut SetupRollback,
) -> Result<bool> {
    ensure_not_cancelled(env)?;
    setup_lock.verify_dirs_unchanged()?;
    let expected_state = rollback
        .last_written_config_state
        .as_ref()
        .or(rollback.previous_config_state.as_ref());
    let cur_state = env.read_config_state()?;
    if cur_state.as_ref() != expected_state {
        rollback.external_config_observed = true;
        bail!(
            "cryohub.toml changed concurrently on disk; aborting Tailscale configuration update \
             so external edits and comments are preserved untouched. Re-run `cryohub setup` when finished."
        );
    }
    let mut latest = match cur_state.as_ref() {
        Some(st) => {
            let text = std::str::from_utf8(&st.bytes).context("cryohub.toml is not valid UTF-8")?;
            toml::from_str::<HubConfig>(text).context("parsing cryohub.toml")?
        }
        None => HubConfig::default(),
    };
    if latest.host != pinned_host || latest.port != pinned_port {
        bail!(
            "Cryohub bind address changed concurrently from {pinned_host}:{pinned_port} to {}:{}; \
             aborting Tailscale setup so credentials are never issued for a mismatched route.",
            latest.host,
            latest.port
        );
    }
    let modified = add_public_host(&mut latest.public_hosts, host);
    if modified || !latest.public {
        latest.public = true;
        match env.save_config_checked(&latest, expected_state) {
            Ok(written_state) => {
                rollback.last_written_config_state = Some(written_state);
            }
            Err(e) if crate::persistence::is_file_identity_mismatch(&e) => {
                rollback.external_config_observed = true;
                bail!(
                    "cryohub.toml changed concurrently on disk; aborting Tailscale configuration update \
                     so external edits and comments are preserved untouched ({e}). Re-run `cryohub setup` when finished."
                );
            }
            Err(e) => {
                if let Some(pm) = crate::persistence::partial_publish_mismatch(&e) {
                    if pm.published_cleanly_before_finalization_failure {
                        if let Some(ref bytes) = pm.staged_bytes {
                            let st = ConfigFileState {
                                bytes: bytes.clone(),
                                file_id: pm.staged_still_at_dest,
                                file_mode: None,
                            };
                            if let Some(ref staging_path) = pm.leftover_staging_path {
                                rollback.leftover_config_staging =
                                    Some((staging_path.clone(), st.clone()));
                            }
                            rollback.last_written_config_state = Some(st);
                        } else {
                            rollback.external_config_observed = true;
                        }
                    } else {
                        rollback.external_config_observed = true;
                    }
                }
                return Err(e);
            }
        }
        *config = latest;
        return Ok(true);
    }
    *config = latest;
    Ok(false)
}

/// Revalidate Tailscale profile identity, exclusive Serve route state against
/// the exact pinned hub binding, and persisted `cryohub.toml` right before
/// accepting the Tailscale origin for credential emission.
fn revalidate_tailscale_origin_before_credentials(
    env: &dyn SetupEnv,
    expected_ts_id: &TailscaleIdentity,
    expected_url: &str,
    expected_host: &str,
    pinned_host: &str,
    pinned_port: u16,
    rollback: &mut SetupRollback,
) -> Result<()> {
    ensure_not_cancelled(env)?;
    match env.tailscale_identity_checked() {
        TailscaleIdentityLookup::Available(id) if id == *expected_ts_id => {}
        _ => {
            rollback.invalidate_historical_exclusivity();
            bail!("Active Tailscale profile changed before credential emission; aborting setup.");
        }
    }
    let final_insp = env.tailscale_serve_inspection(expected_host, pinned_host, pinned_port);
    rollback.record_inspection(&final_insp);
    match &final_insp.state {
        TailscaleServeState::AlreadyServing { url, host }
            if url == expected_url && host == expected_host => {}
        other => {
            bail!(
                "Tailscale Serve route for {expected_host} -> 127.0.0.1:{pinned_port} changed \
                 before credential emission (state: {other:?}); refusing to print credentials."
            );
        }
    }
    // Recheck Tailscale profile identity AFTER final Serve inspection so a
    // mid-inspection profile switch cannot emit stale admin links or QR codes
    // (Round 31 P2-6).
    match env.tailscale_identity_checked() {
        TailscaleIdentityLookup::Available(id) if id == *expected_ts_id => {}
        _ => {
            rollback.invalidate_historical_exclusivity();
            bail!(
                "Active Tailscale profile changed during final Serve verification before credential emission; aborting setup."
            );
        }
    }
    let persisted = env.load_config()?;
    let host_allowed = persisted
        .public_hosts
        .iter()
        .any(|h| crate::hub::security::normalize_host(h) == expected_host);
    if persisted.host != pinned_host
        || persisted.port != pinned_port
        || !persisted.public
        || !host_allowed
    {
        bail!(
            "cryohub.toml changed concurrently before credential emission (bind {}:{}, public={}); \
             refusing to print Tailscale credentials.",
            persisted.host,
            persisted.port,
            persisted.public
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn execute_setup_mutations(
    opts: &SetupOptions,
    env: &dyn SetupEnv,
    setup_lock: &dyn SetupTransactionGuard,
    output: &mut dyn Write,
    interactive: bool,
    may_print_credentials: bool,
    chosen_agent: String,
    agent_explicitly_set: bool,
    initial_agent: &str,
    voice_prompt: VoicePromptOutcome,
    explicit_public: Option<ParsedPublicUrl>,
    preflight_ts_id: Option<TailscaleIdentity>,
    interactive_tailscale_confirm: Option<(TailscaleIdentity, bool, u16)>,
    mut config: HubConfig,
    rollback: &mut SetupRollback,
) -> Result<MutationOutcome> {
    ensure_not_cancelled(env)?;
    setup_lock.verify_dirs_unchanged()?;

    // Validate bind host and port against the fresh locked configuration BEFORE
    // creating voice secrets or performing any service/config mutations
    // (Round 31 P3-1).
    let effective_port = opts.port.unwrap_or(config.port);
    if effective_port == 0 {
        bail!("Invalid port 0 in cryohub.toml; pass --port <1-65535>");
    }
    if !probe::is_valid_setup_bind_host(&config.host) {
        bail!(
            "Refusing to configure Cryohub with unsupported non-IP bind host '{}'. \
             Update `host` in {} to 127.0.0.1 (or a local IP literal) and re-run `cryohub setup`.",
            config.host,
            env.config_path().display()
        );
    }

    let voice_configured = match voice_prompt {
        VoicePromptOutcome::AlreadyConfigured => true,
        VoicePromptOutcome::SkippedOrExistingPartial => false,
        VoicePromptOutcome::PendingCreate(voice_cfg) => {
            let voice_path = env.voice_config_path();
            if env.voice_config_exists() {
                writeln!(
                    output,
                    "Voice agent: {} was created concurrently; leaving the existing file untouched.",
                    voice_path.display()
                )?;
                env.load_voice_config()
                    .ok()
                    .flatten()
                    .is_some_and(|c| c.is_configured())
            } else {
                setup_lock.verify_dirs_unchanged()?;
                match env.create_voice_config_exclusive_state(&voice_cfg) {
                    Ok(Some(created_state)) => {
                        rollback.created_voice_state = Some(created_state);
                        true
                    }
                    Ok(None) => {
                        writeln!(
                            output,
                            "Voice agent: {} was created concurrently; leaving the existing file untouched.",
                            voice_path.display()
                        )?;
                        env.load_voice_config()
                            .ok()
                            .flatten()
                            .is_some_and(|c| c.is_configured())
                    }
                    Err(e) => {
                        // Preserve rollback ownership (including any leftover
                        // hard-linked staging path holding the API key) when
                        // voice config publication succeeded and only
                        // post-publication finalization failed (Round 36 P2-1,
                        // Round 37 P2-1).
                        if let Some(pm) = crate::persistence::partial_publish_mismatch(&e) {
                            if pm.published_cleanly_before_finalization_failure {
                                if let Some(ref bytes) = pm.staged_bytes {
                                    #[cfg(unix)]
                                    let created_mode = Some(0o600);
                                    #[cfg(not(unix))]
                                    let created_mode = None;
                                    let st = ConfigFileState {
                                        bytes: bytes.clone(),
                                        file_id: pm.staged_still_at_dest,
                                        file_mode: created_mode,
                                    };
                                    if let Some(ref staging_path) = pm.leftover_staging_path {
                                        rollback.leftover_voice_staging =
                                            Some((staging_path.clone(), st.clone()));
                                    }
                                    rollback.created_voice_state = Some(st);
                                }
                            }
                        }
                        return Err(e);
                    }
                }
            }
        }
    };
    ensure_not_cancelled(env)?;

    // Only overwrite `default_agent` if the operator explicitly selected/passed
    // it OR disk still matches the initial pre-prompt value (avoiding clobbering
    // a concurrent Console Settings update made while prompts waited).
    if agent_explicitly_set || config.default_agent == initial_agent {
        config.default_agent = chosen_agent;
    }
    if let Some(port) = opts.port {
        config.port = port;
    }
    let pinned_host = config.host.clone();
    let pinned_port = config.port;
    rollback.target_host = pinned_host.clone();
    rollback.target_port = pinned_port;

    // Under the transaction lock, ALWAYS perform a fresh pre-mutation Tailscale
    // exposure probe covering ALL distinct bindings: the config previous
    // binding, the effective restored service binding (after unit/plist
    // `--host`/`--port` overrides), AND the requested binding.
    let prior_ts_id = rollback
        .tailscale_identity
        .clone()
        .or_else(|| preflight_ts_id.clone())
        .or_else(|| {
            interactive_tailscale_confirm
                .as_ref()
                .map(|(id, _, _)| id.clone())
        });
    if let Some(ref id) = prior_ts_id {
        rollback.tailscale_identity = Some(id.clone());
    }
    if !opts.no_tailscale {
        let mut probe_bindings: Vec<(String, u16)> = rollback
            .previous_bindings()
            .into_iter()
            .map(|(h, p)| (h.to_string(), p))
            .collect();
        let req_bind = (pinned_host.clone(), pinned_port);
        if !probe_bindings.contains(&req_bind) {
            probe_bindings.push(req_bind);
        }
        let initial_ts_lookup = env.tailscale_identity_checked();
        // Check cancellation IMMEDIATELY after each blocking Tailscale helper
        // BEFORE marking exposure uncertain, creating directories, or
        // persisting config (Round 57 P2-4).
        ensure_not_cancelled(env)?;
        match initial_ts_lookup {
            TailscaleIdentityLookup::Available(ts_id) => {
                if let Some(ref expected_id) = prior_ts_id {
                    if *expected_id != ts_id {
                        rollback.invalidate_historical_exclusivity();
                    }
                }
                rollback.tailscale_identity = Some(ts_id.clone());
                for (bh, bp) in &probe_bindings {
                    let insp = env.tailscale_serve_inspection(&ts_id.dns_name, bh, *bp);
                    ensure_not_cancelled(env)?;
                    rollback.record_inspection(&insp);
                }
                let post_ts_lookup = env.tailscale_identity_checked();
                ensure_not_cancelled(env)?;
                if !matches!(
                    post_ts_lookup,
                    TailscaleIdentityLookup::Available(ref post_id) if post_id == &ts_id
                ) {
                    rollback.invalidate_historical_exclusivity();
                }
            }
            TailscaleIdentityLookup::Uncertain(_) => {
                rollback.invalidate_historical_exclusivity();
            }
            TailscaleIdentityLookup::Unavailable => {
                if prior_ts_id.is_some() {
                    rollback.invalidate_historical_exclusivity();
                }
            }
        }
    }
    ensure_not_cancelled(env)?;
    setup_lock.verify_dirs_unchanged()?;

    if !config.public {
        writeln!(
            output,
            "Enabling bearer-token authentication (public mode) for secure remote access."
        )?;
        config.public = true;
    }

    if let Some(ref parsed) = explicit_public {
        add_public_host(&mut config.public_hosts, &parsed.host);
    }

    // Prepare chamber root BEFORE the final pre-save raw-byte comparison so
    // slow directory setup never widens the window for non-cooperating external
    // editors, tracking newly created directories for safe rollback (Round 54 P2-5).
    config.validate_chamber_root()?;
    ensure_not_cancelled(env)?;
    setup_lock.verify_dirs_unchanged()?;
    rollback.created_chamber_dirs = env.ensure_chamber_root_tracked(&config.chamber_root)?;
    ensure_not_cancelled(env)?;
    setup_lock.verify_dirs_unchanged()?;

    if rollback.previous_config_state.is_none() || config != rollback.previous_config {
        match env.save_config_checked(&config, rollback.previous_config_state.as_ref()) {
            Ok(written_state) => {
                rollback.last_written_config_state = Some(written_state);
            }
            Err(e) if crate::persistence::is_file_identity_mismatch(&e) => {
                rollback.external_config_observed = true;
                bail!(
                    "cryohub.toml changed concurrently on disk before setup saved changes; \
                     aborting to preserve external edits ({e}). Re-run `cryohub setup` when finished."
                );
            }
            Err(e) => {
                if let Some(pm) = crate::persistence::partial_publish_mismatch(&e) {
                    if pm.published_cleanly_before_finalization_failure {
                        if let Some(ref bytes) = pm.staged_bytes {
                            let st = ConfigFileState {
                                bytes: bytes.clone(),
                                file_id: pm.staged_still_at_dest,
                                file_mode: None,
                            };
                            if let Some(ref staging_path) = pm.leftover_staging_path {
                                rollback.leftover_config_staging =
                                    Some((staging_path.clone(), st.clone()));
                            }
                            rollback.last_written_config_state = Some(st);
                        } else {
                            rollback.external_config_observed = true;
                        }
                    } else {
                        rollback.external_config_observed = true;
                    }
                }
                return Err(e);
            }
        }
    } else {
        let cur_config_state = env.read_config_state()?;
        if cur_config_state != rollback.previous_config_state {
            rollback.external_config_observed = true;
            bail!(
                "cryohub.toml changed concurrently on disk before setup saved changes; \
                 aborting to preserve external edits. Re-run `cryohub setup` when finished."
            );
        }
    }
    ensure_not_cancelled(env)?;
    setup_lock.verify_dirs_unchanged()?;

    let (token, owner_receipt) = env.ensure_owner_token_with_receipt()?;
    rollback.owner_token_receipt = owner_receipt;
    if !crate::hub::tokens::TokenFile::is_valid_owner_token(&token) {
        bail!(
            "existing owner token in {} is empty or invalid; remove the invalid `owner` entry (or delete the token file) and re-run `cryohub setup` to generate a new owner token",
            crate::hub::tokens::default_tokens_path().display()
        );
    }
    rollback.owner_token = Some(token.clone());
    ensure_not_cancelled(env)?;
    setup_lock.verify_dirs_unchanged()?;

    // Mark `service_touched` ONLY when installation succeeded OR failed in a way
    // that may have mutated service state. A `ServiceInstallCleanError` proves
    // pre-existing service state was left untouched; a post-publication failure
    // retains its `ServiceInstallReceipt` via `ServiceInstallPartialError`.
    let mut log_path =
        install_or_restart_service_tracked(env, setup_lock, &config, rollback).with_context(
            || {
                format!(
                    "Could not install or restart the OS service (config at {}). \
                     You can run `CRYO_NO_SERVICE=1 cryohub start --foreground` directly (and retrieve your login token with `cryohub token owner`).",
                    env.config_path().display()
                )
            },
        )?;
    ensure_not_cancelled(env)?;

    let mut managed_pid = verify_service_active_tracked(env, rollback)?;
    ensure_not_cancelled(env)?;

    let initial_host_header = explicit_public
        .as_ref()
        .filter(|p| !crate::hub::security::is_implicit_loopback_host(&p.host))
        .map(|p| p.host.as_str());
    let mut ready_connect_host = pinned_host.clone();
    let mut ready_host_header: Option<String> = initial_host_header.map(String::from);
    let local_url = verify_hub_ready_tracked(
        env,
        &ready_connect_host,
        pinned_port,
        &token,
        ready_host_header.as_deref(),
        Some(managed_pid),
        rollback,
    )?;
    ensure_not_cancelled(env)?;
    setup_lock.verify_dirs_unchanged()?;

    let mut remote: Option<ParsedPublicUrl> = None;
    let mut tailscale_enabled = false;
    let mut verified_tailscale_id: Option<TailscaleIdentity> = None;

    if let Some(parsed) = explicit_public {
        if !is_loopback_host(&parsed.host) || parsed.is_https {
            remote = Some(parsed);
        }
    } else if !opts.no_tailscale {
        let current_ts_id = match env.tailscale_identity_checked() {
            TailscaleIdentityLookup::Available(id) => Some(id),
            TailscaleIdentityLookup::Unavailable => {
                if rollback.tailscale_identity.is_some() {
                    rollback.invalidate_historical_exclusivity();
                }
                None
            }
            TailscaleIdentityLookup::Uncertain(reason) => {
                rollback.invalidate_historical_exclusivity();
                ensure_not_cancelled(env)?;
                if opts.tailscale {
                    bail!("--tailscale requested, but could not verify Tailscale status: {reason}");
                }
                None
            }
        };
        ensure_not_cancelled(env)?;
        setup_lock.verify_dirs_unchanged()?;
        if let Some(ref expected_id) = preflight_ts_id {
            if current_ts_id.as_ref() != Some(expected_id) {
                rollback.invalidate_historical_exclusivity();
                bail!(
                    "Active Tailscale profile changed after preflight; aborting --tailscale setup."
                );
            }
        }
        if let Some(ts_id) = current_ts_id {
            if rollback
                .tailscale_identity
                .as_ref()
                .is_some_and(|prev| prev != &ts_id)
            {
                rollback.invalidate_historical_exclusivity();
            }
            let dns_name = ts_id.dns_name.clone();
            rollback.tailscale_identity = Some(ts_id.clone());
            if !is_ipv4_loopback_reachable(&pinned_host) {
                let msg = format!(
                    "Tailscale Serve forwards to 127.0.0.1:{pinned_port}, which cannot reach Cryohub bound to '{pinned_host}'. \
                     Bind Cryohub to 127.0.0.1 (`cryohub start --host 127.0.0.1`) to use Tailscale Serve."
                );
                if opts.tailscale {
                    bail!("{msg}");
                }
                writeln!(output, "Skipping Tailscale Serve: {msg}")?;
            } else {
                let serve_insp =
                    env.tailscale_serve_inspection(&dns_name, &pinned_host, pinned_port);
                rollback.record_inspection(&serve_insp);
                ensure_not_cancelled(env)?;
                setup_lock.verify_dirs_unchanged()?;

                // Honor any interactive Tailscale refusal, profile change, or
                // port change across BOTH `AlreadyServing` and `Available` so
                // an operator's explicit "No" is never overridden if a Serve
                // route appears before acquiring the lock (Round 20 P2-4).
                let interactive_consent_ok = if opts.tailscale {
                    true
                } else if let Some((ref confirmed_id, confirmed, confirmed_port)) =
                    interactive_tailscale_confirm
                {
                    if !confirmed {
                        false
                    } else if *confirmed_id != ts_id {
                        rollback.invalidate_historical_exclusivity();
                        writeln!(
                            output,
                            "Skipping Tailscale Serve: active Tailscale profile changed during confirmation."
                        )?;
                        false
                    } else if confirmed_port != pinned_port {
                        writeln!(
                            output,
                            "Skipping Tailscale Serve: Cryohub port changed after confirmation."
                        )?;
                        false
                    } else {
                        true
                    }
                } else {
                    true
                };

                if interactive_consent_ok {
                    match serve_insp.state {
                        TailscaleServeState::AlreadyServing { url, host } => {
                            if merge_and_save_public_host(
                                env,
                                setup_lock,
                                &mut config,
                                &host,
                                &pinned_host,
                                pinned_port,
                                rollback,
                            )? {
                                ensure_not_cancelled(env)?;
                                setup_lock.verify_dirs_unchanged()?;
                                log_path = install_or_restart_service_tracked(
                                    env, setup_lock, &config, rollback,
                                )?;
                                managed_pid = verify_service_active_tracked(env, rollback)?;
                            }
                            ensure_not_cancelled(env)?;
                            setup_lock.verify_dirs_unchanged()?;
                            ready_connect_host = "127.0.0.1".to_string();
                            ready_host_header = Some(host.clone());
                            verify_hub_ready_tracked(
                                env,
                                &ready_connect_host,
                                pinned_port,
                                &token,
                                ready_host_header.as_deref(),
                                Some(managed_pid),
                                rollback,
                            )?;
                            revalidate_tailscale_origin_before_credentials(
                                env,
                                &ts_id,
                                &url,
                                &host,
                                &pinned_host,
                                pinned_port,
                                rollback,
                            )?;
                            tailscale_enabled = true;
                            verified_tailscale_id = Some(ts_id.clone());
                            remote = Some(ParsedPublicUrl {
                                url,
                                host,
                                is_https: true,
                            });
                        }
                        TailscaleServeState::Conflict(reason) => {
                            if opts.tailscale {
                                bail!("{reason}");
                            }
                            writeln!(output, "Skipping Tailscale Serve: {reason}")?;
                        }
                        TailscaleServeState::Unknown(reason) => {
                            if opts.tailscale {
                                bail!(
                                    "Refusing to modify Tailscale Serve because current status is unreadable: {reason}"
                                );
                            }
                            writeln!(
                                output,
                                "Skipping Tailscale Serve (could not inspect existing routes): {reason}"
                            )?;
                        }
                        TailscaleServeState::Available => {
                            let should_enable = if opts.tailscale
                                || interactive_tailscale_confirm.is_some()
                            {
                                true
                            } else {
                                writeln!(
                                    output,
                                    "Tailscale detected ({dns_name}). Run `cryohub setup --tailscale` (or `tailscale serve --bg {pinned_port}`) to enable private HTTPS."
                                )?;
                                false
                            };

                            if should_enable {
                                ensure_not_cancelled(env)?;
                                verify_hub_ready_tracked(
                                    env,
                                    "127.0.0.1",
                                    pinned_port,
                                    &token,
                                    None,
                                    Some(managed_pid),
                                    rollback,
                                )?;
                                ensure_not_cancelled(env)?;
                                setup_lock.verify_dirs_unchanged()?;
                                let pre_enable_same_profile = matches!(
                                    env.tailscale_identity_checked(),
                                    TailscaleIdentityLookup::Available(ref id) if id == &ts_id
                                );
                                ensure_not_cancelled(env)?;
                                setup_lock.verify_dirs_unchanged()?;
                                if !pre_enable_same_profile {
                                    rollback.invalidate_historical_exclusivity();
                                    if opts.tailscale {
                                        bail!(
                                            "Active Tailscale profile changed immediately before enabling Serve; aborting setup."
                                        );
                                    }
                                    writeln!(
                                        output,
                                        "Skipping Tailscale Serve: active Tailscale profile changed during confirmation."
                                    )?;
                                    ensure_not_cancelled(env)?;
                                    return Ok(MutationOutcome {
                                        config,
                                        token,
                                        local_url,
                                        log_path,
                                        managed_pid,
                                        pinned_host,
                                        pinned_port,
                                        ready_connect_host,
                                        ready_host_header,
                                        remote: None,
                                        remote_verify_error: None,
                                        prepared_qr: None,
                                        qr_render_error: None,
                                        voice_configured,
                                        tailscale_enabled: false,
                                        verified_tailscale_id: None,
                                    });
                                }
                                let pre_mutate_insp = env.tailscale_serve_inspection(
                                    &dns_name,
                                    &pinned_host,
                                    pinned_port,
                                );
                                rollback.record_inspection(&pre_mutate_insp);
                                ensure_not_cancelled(env)?;
                                setup_lock.verify_dirs_unchanged()?;
                                // Recheck Tailscale profile identity AFTER
                                // `pre_mutate_insp` and immediately BEFORE
                                // `enable_tailscale_serve` so a mid-inspection
                                // profile switch cannot activate forwarding on
                                // an unintended profile (Round 31 P2-5).
                                let post_pre_mutate_same_profile = matches!(
                                    env.tailscale_identity_checked(),
                                    TailscaleIdentityLookup::Available(ref id) if id == &ts_id
                                );
                                ensure_not_cancelled(env)?;
                                setup_lock.verify_dirs_unchanged()?;
                                if !post_pre_mutate_same_profile {
                                    rollback.invalidate_historical_exclusivity();
                                    if opts.tailscale {
                                        bail!(
                                            "Active Tailscale profile changed during pre-activation Serve inspection; aborting setup."
                                        );
                                    }
                                    writeln!(
                                        output,
                                        "Skipping Tailscale Serve: active Tailscale profile changed during Serve inspection."
                                    )?;
                                    ensure_not_cancelled(env)?;
                                    return Ok(MutationOutcome {
                                        config,
                                        token,
                                        local_url,
                                        log_path,
                                        managed_pid,
                                        pinned_host,
                                        pinned_port,
                                        ready_connect_host,
                                        ready_host_header,
                                        remote: None,
                                        remote_verify_error: None,
                                        prepared_qr: None,
                                        qr_render_error: None,
                                        voice_configured,
                                        tailscale_enabled: false,
                                        verified_tailscale_id: None,
                                    });
                                }

                                let (ts_url, ts_host) = match pre_mutate_insp.state {
                                    TailscaleServeState::AlreadyServing { url, host } => {
                                        (url, host)
                                    }
                                    TailscaleServeState::Conflict(reason) => {
                                        if opts.tailscale {
                                            bail!("{reason}");
                                        }
                                        writeln!(output, "Skipping Tailscale Serve: {reason}")?;
                                        ensure_not_cancelled(env)?;
                                        return Ok(MutationOutcome {
                                            config,
                                            token,
                                            local_url,
                                            log_path,
                                            managed_pid,
                                            pinned_host,
                                            pinned_port,
                                            ready_connect_host,
                                            ready_host_header,
                                            remote: None,
                                            remote_verify_error: None,
                                            prepared_qr: None,
                                            qr_render_error: None,
                                            voice_configured,
                                            tailscale_enabled: false,
                                            verified_tailscale_id: None,
                                        });
                                    }
                                    TailscaleServeState::Unknown(reason) => {
                                        if opts.tailscale {
                                            bail!(
                                                "Refusing to modify Tailscale Serve because status became unreadable: {reason}"
                                            );
                                        }
                                        writeln!(
                                            output,
                                            "Skipping Tailscale Serve (status changed and became unreadable): {reason}"
                                        )?;
                                        ensure_not_cancelled(env)?;
                                        return Ok(MutationOutcome {
                                            config,
                                            token,
                                            local_url,
                                            log_path,
                                            managed_pid,
                                            pinned_host,
                                            pinned_port,
                                            ready_connect_host,
                                            ready_host_header,
                                            remote: None,
                                            remote_verify_error: None,
                                            prepared_qr: None,
                                            qr_render_error: None,
                                            voice_configured,
                                            tailscale_enabled: false,
                                            verified_tailscale_id: None,
                                        });
                                    }
                                    TailscaleServeState::Available => {
                                        // Revalidate expected `cryohub.toml`,
                                        // managed service PID, local readiness,
                                        // and Tailscale profile identity
                                        // immediately BEFORE enabling Serve so
                                        // drift or shutdown during the slow
                                        // inspections never activates persistent
                                        // forwarding (Round 63 P2-8).
                                        ensure_not_cancelled(env)?;
                                        setup_lock.verify_dirs_unchanged()?;
                                        let expected_cfg_state_before = rollback
                                            .last_written_config_state
                                            .as_ref()
                                            .or(rollback.previous_config_state.as_ref());
                                        let actual_cfg_state = env.read_config_state()?;
                                        if actual_cfg_state.as_ref() != expected_cfg_state_before {
                                            rollback.external_config_observed = true;
                                            bail!(
                                                "cryohub.toml changed externally before enabling Tailscale Serve; \
                                                 aborting without modifying Tailscale Serve (concurrent edit preserved)"
                                            );
                                        }
                                        let cur_pid = verify_service_active_tracked(env, rollback)?;
                                        if cur_pid != managed_pid {
                                            bail!(
                                                "Managed Cryohub OS service changed PID before enabling Tailscale Serve \
                                                 (expected {managed_pid}, observed {cur_pid}); aborting setup."
                                            );
                                        }
                                        verify_hub_ready_tracked(
                                            env,
                                            "127.0.0.1",
                                            pinned_port,
                                            &token,
                                            None,
                                            Some(managed_pid),
                                            rollback,
                                        )?;
                                        ensure_not_cancelled(env)?;
                                        setup_lock.verify_dirs_unchanged()?;
                                        // Repeat Tailscale Serve inspection AFTER
                                        // the potentially slow service and HTTP
                                        // readiness checks so a conflicting or
                                        // unreadable Serve state that appeared on
                                        // the same profile during readiness is
                                        // caught and recorded for rollback before
                                        // invoking `tailscale serve --bg`
                                        // (Round 64 P2-10).
                                        let final_pre_enable_insp = env.tailscale_serve_inspection(
                                            &dns_name,
                                            &pinned_host,
                                            pinned_port,
                                        );
                                        rollback.record_inspection(&final_pre_enable_insp);
                                        ensure_not_cancelled(env)?;
                                        setup_lock.verify_dirs_unchanged()?;
                                        if !matches!(
                                            env.tailscale_identity_checked(),
                                            TailscaleIdentityLookup::Available(ref id) if id == &ts_id
                                        ) {
                                            rollback.invalidate_historical_exclusivity();
                                            bail!(
                                                "Active Tailscale profile changed immediately before enabling Serve; aborting setup."
                                            );
                                        }
                                        let expected_cfg_state_after = rollback
                                            .last_written_config_state
                                            .as_ref()
                                            .or(rollback.previous_config_state.as_ref())
                                            .cloned();
                                        let actual_cfg_state = env.read_config_state()?;
                                        if actual_cfg_state != expected_cfg_state_after {
                                            rollback.external_config_observed = true;
                                            bail!(
                                                "cryohub.toml changed externally before enabling Tailscale Serve; \
                                                 aborting without modifying Tailscale Serve (concurrent edit preserved)"
                                            );
                                        }
                                        match final_pre_enable_insp.state {
                                            TailscaleServeState::AlreadyServing { url, host } => {
                                                (url, host)
                                            }
                                            TailscaleServeState::Conflict(reason) => {
                                                if opts.tailscale {
                                                    bail!("{reason}");
                                                }
                                                writeln!(
                                                    output,
                                                    "Skipping Tailscale Serve: {reason}"
                                                )?;
                                                ensure_not_cancelled(env)?;
                                                return Ok(MutationOutcome {
                                                    config,
                                                    token,
                                                    local_url,
                                                    log_path,
                                                    managed_pid,
                                                    pinned_host,
                                                    pinned_port,
                                                    ready_connect_host,
                                                    ready_host_header,
                                                    remote: None,
                                                    remote_verify_error: None,
                                                    prepared_qr: None,
                                                    qr_render_error: None,
                                                    voice_configured,
                                                    tailscale_enabled: false,
                                                    verified_tailscale_id: None,
                                                });
                                            }
                                            TailscaleServeState::Unknown(reason) => {
                                                if opts.tailscale {
                                                    bail!(
                                                        "Refusing to modify Tailscale Serve because status became unreadable: {reason}"
                                                    );
                                                }
                                                writeln!(
                                                    output,
                                                    "Skipping Tailscale Serve (status changed and became unreadable): {reason}"
                                                )?;
                                                ensure_not_cancelled(env)?;
                                                return Ok(MutationOutcome {
                                                    config,
                                                    token,
                                                    local_url,
                                                    log_path,
                                                    managed_pid,
                                                    pinned_host,
                                                    pinned_port,
                                                    ready_connect_host,
                                                    ready_host_header,
                                                    remote: None,
                                                    remote_verify_error: None,
                                                    prepared_qr: None,
                                                    qr_render_error: None,
                                                    voice_configured,
                                                    tailscale_enabled: false,
                                                    verified_tailscale_id: None,
                                                });
                                            }
                                            TailscaleServeState::Available => {
                                                // Re-verify directory pins and
                                                // managed service liveness AFTER
                                                // the blocking Tailscale
                                                // Consistency-based reconciliation
                                                // of managed service PID and
                                                // remote Tailscale state before
                                                // enabling persistent Serve
                                                // forwarding: if the PID check
                                                // blocked (`>= 25ms`, e.g. on
                                                // production `systemctl`/`launchctl`
                                                // polling), perform ONE fresh
                                                // Tailscale refresh (checking
                                                // profile identity BOTH before
                                                // AND after Serve inspection!)
                                                // and ONE post-refresh PID
                                                // confirmation so a healthy
                                                // 50ms service-manager probe
                                                // succeeds cleanly while any
                                                // profile switch or PID change
                                                // fails closed (Round 67 P2-17,
                                                // Round 68 P2-24, Round 69 P2-18,
                                                // Round 70 P1-1, Round 70 P2-1).
                                                // Final pre-enable consistency barrier
                                                // with ZERO elapsed-time heuristics
                                                // (Round 67 P2-17, Round 68 P2-24,
                                                // Round 69 P2-18, Round 70 P1-1,
                                                // Round 70 P2-1, Round 71 P2-4,
                                                // Round 72 P2-4, Round 73 P2-6,
                                                // Round 74 P2-7):
                                                // 1. Local checks + blocking managed
                                                //    service PID check.
                                                // 2. Local checks + final blocking
                                                //    Tailscale profile & Serve check
                                                //    (ALWAYS AFTER the final blocking
                                                //    PID check so profile/route drift
                                                //    during PID inspection is caught).
                                                // 3. Final non-blocking local checks
                                                //    (cancellation, pinned dir
                                                //    identities, exact config snapshot,
                                                //    and non-blocking live-PID check)
                                                //    immediately before Serve activation
                                                //    with ZERO blocking operations after
                                                //    step 2.
                                                let verify_local_pre_enable =
                                                    |rollback: &mut SetupRollback| -> Result<()> {
                                                        ensure_not_cancelled(env)?;
                                                        setup_lock.verify_dirs_unchanged()?;
                                                        if env.read_config_state()?
                                                            != expected_cfg_state_after
                                                        {
                                                            rollback.external_config_observed =
                                                                true;
                                                            bail!(
                                                                "cryohub.toml changed externally before enabling Tailscale Serve; \
                                                                 aborting without modifying Tailscale Serve (concurrent edit preserved)"
                                                            );
                                                        }
                                                        Ok(())
                                                    };
                                                let verify_ts_available =
                                                    |rollback: &mut SetupRollback| -> Result<()> {
                                                        if !matches!(
                                                            env.tailscale_identity_checked(),
                                                            TailscaleIdentityLookup::Available(ref id) if id == &ts_id
                                                        ) {
                                                            rollback
                                                                .invalidate_historical_exclusivity(
                                                                );
                                                            bail!(
                                                                "Active Tailscale profile changed before enabling Tailscale Serve; aborting setup."
                                                            );
                                                        }
                                                        let post_pid_insp = env
                                                            .tailscale_serve_inspection(
                                                                &dns_name,
                                                                &pinned_host,
                                                                pinned_port,
                                                            );
                                                        rollback.record_inspection(&post_pid_insp);
                                                        if !matches!(
                                                            post_pid_insp.state,
                                                            TailscaleServeState::Available
                                                        ) {
                                                            bail!(
                                                                "Tailscale Serve state changed before enabling Tailscale Serve; aborting setup."
                                                            );
                                                        }
                                                        if !matches!(
                                                            env.tailscale_identity_checked(),
                                                            TailscaleIdentityLookup::Available(ref id) if id == &ts_id
                                                        ) {
                                                            rollback
                                                                .invalidate_historical_exclusivity(
                                                                );
                                                            bail!(
                                                                "Active Tailscale profile changed during refreshed Serve inspection before enabling Serve; aborting setup."
                                                            );
                                                        }
                                                        Ok(())
                                                    };
                                                ensure_not_cancelled(env)?;
                                                setup_lock.verify_dirs_unchanged()?;
                                                let pre_enable_pid =
                                                    verify_service_active_tracked(env, rollback)?;
                                                if pre_enable_pid != managed_pid {
                                                    bail!(
                                                        "Managed Cryohub OS service changed PID after Tailscale inspection \
                                                         (expected {managed_pid}, observed {pre_enable_pid}); aborting before enabling Tailscale Serve."
                                                    );
                                                }
                                                verify_local_pre_enable(rollback)?;
                                                verify_ts_available(rollback)?;
                                                verify_local_pre_enable(rollback)?;
                                                env.verify_service_pid_nonblocking(managed_pid)?;
                                                rollback.serve_attempted_by_us = true;
                                                env.enable_tailscale_serve(
                                                    pinned_port,
                                                    interactive,
                                                )?;
                                                ensure_not_cancelled(env)?;
                                                setup_lock.verify_dirs_unchanged()?;

                                                let post_enable_same_profile = matches!(
                                                    env.tailscale_identity_checked(),
                                                    TailscaleIdentityLookup::Available(ref id) if id == &ts_id
                                                );
                                                if !post_enable_same_profile {
                                                    rollback.invalidate_historical_exclusivity();
                                                    bail!(
                                                        "Active Tailscale profile changed while enabling Serve; aborting setup."
                                                    );
                                                }

                                                let expected_url = format!("https://{dns_name}");
                                                let mut post_insp = env.tailscale_serve_inspection(
                                                    &dns_name,
                                                    &pinned_host,
                                                    pinned_port,
                                                );
                                                for _ in 0..5 {
                                                    ensure_not_cancelled(env)?;
                                                    if !matches!(
                                                        post_insp.state,
                                                        TailscaleServeState::Available
                                                    ) {
                                                        break;
                                                    }
                                                    std::thread::sleep(Duration::from_millis(200));
                                                    post_insp = env.tailscale_serve_inspection(
                                                        &dns_name,
                                                        &pinned_host,
                                                        pinned_port,
                                                    );
                                                }
                                                rollback.record_inspection(&post_insp);
                                                if !matches!(
                                                    env.tailscale_identity_checked(),
                                                    TailscaleIdentityLookup::Available(ref id) if id == &ts_id
                                                ) {
                                                    rollback.invalidate_historical_exclusivity();
                                                    bail!(
                                                        "Active Tailscale profile changed during post-enable Serve verification; aborting setup."
                                                    );
                                                }
                                                match &post_insp.state {
                                                    TailscaleServeState::AlreadyServing {
                                                        url,
                                                        host,
                                                    } if url == &expected_url => {
                                                        (url.clone(), host.clone())
                                                    }
                                                    other => {
                                                        bail!(
                                                            "`tailscale serve --bg {pinned_port}` did not activate an exclusive private HTTPS route for {dns_name} (state: {other:?}). \
                                                             Verify with `tailscale serve status` and re-run `cryohub setup`."
                                                        );
                                                    }
                                                }
                                            }
                                        }
                                    }
                                };

                                ensure_not_cancelled(env)?;
                                setup_lock.verify_dirs_unchanged()?;
                                if merge_and_save_public_host(
                                    env,
                                    setup_lock,
                                    &mut config,
                                    &ts_host,
                                    &pinned_host,
                                    pinned_port,
                                    rollback,
                                )? {
                                    ensure_not_cancelled(env)?;
                                    setup_lock.verify_dirs_unchanged()?;
                                    log_path = install_or_restart_service_tracked(
                                        env, setup_lock, &config, rollback,
                                    )?;
                                    managed_pid = verify_service_active_tracked(env, rollback)?;
                                }
                                ensure_not_cancelled(env)?;
                                setup_lock.verify_dirs_unchanged()?;
                                ready_connect_host = "127.0.0.1".to_string();
                                ready_host_header = Some(ts_host.clone());
                                verify_hub_ready_tracked(
                                    env,
                                    &ready_connect_host,
                                    pinned_port,
                                    &token,
                                    ready_host_header.as_deref(),
                                    Some(managed_pid),
                                    rollback,
                                )?;
                                revalidate_tailscale_origin_before_credentials(
                                    env,
                                    &ts_id,
                                    &ts_url,
                                    &ts_host,
                                    &pinned_host,
                                    pinned_port,
                                    rollback,
                                )?;
                                tailscale_enabled = true;
                                verified_tailscale_id = Some(ts_id.clone());
                                remote = Some(ParsedPublicUrl {
                                    url: ts_url,
                                    host: ts_host,
                                    is_https: true,
                                });
                            }
                        }
                    }
                }
            }
        } else if opts.tailscale {
            bail!(
                "--tailscale requested, but `tailscale` is no longer running. \
                 Verify `tailscale status` and re-run."
            );
        }
    }

    // Verify EVERY remote HTTPS origin (both `--public-url https://...` and
    // Tailscale `https://<dns_name>`) inside the rollback-protected transaction
    // so any cancellation signal during remote verification triggers full
    // rollback instead of leaving half-applied changes behind.
    let mut remote_verify_error: Option<String> = None;
    let mut prepared_qr: Option<String> = None;
    let mut qr_render_error: Option<String> = None;
    if let Some(ref pub_target) = remote {
        if pub_target.is_https {
            ensure_not_cancelled(env)?;
            let probe = env.probe_remote_origin(&pub_target.url, &token, Some(managed_pid));
            if probe.forwarding_observed && !tailscale_enabled {
                rollback.record_external_proxy(&pub_target.url);
            }
            ensure_not_cancelled(env)?;
            setup_lock.verify_dirs_unchanged()?;
            // Re-verify Tailscale profile identity, route exclusivity, Funnel
            // absence, and `cryohub.toml` AFTER the slow HTTPS probes complete
            // on BOTH `Ok` and `Err` probe outcomes so setup never returns
            // `tailscale_enabled = true` after the route disappeared or gained
            // Funnel (P2-2, Round 57 P3-7).
            if tailscale_enabled {
                if let Some(ref ts_id) = verified_tailscale_id {
                    revalidate_tailscale_origin_before_credentials(
                        env,
                        ts_id,
                        &pub_target.url,
                        &pub_target.host,
                        &pinned_host,
                        pinned_port,
                        rollback,
                    )?;
                }
            }
            match probe.verification {
                Ok(()) => {
                    if may_print_credentials
                        && !opts.no_qr
                        && crate::hub::tokens::TokenFile::is_console_link_compatible_token(&token)
                    {
                        let web_link = browser_admin_link(&pub_target.url, &token);
                        match render_terminal_qr(&web_link) {
                            Ok(qr) => prepared_qr = Some(qr),
                            Err(e) => qr_render_error = Some(e.to_string()),
                        }
                    }
                }
                Err(reason) => {
                    remote_verify_error = Some(reason);
                }
            }
        }
    }

    // Final pre-credential cancellation and pinned-directory barrier inside
    // the transaction (Round 58 P2-5).
    ensure_not_cancelled(env)?;
    setup_lock.verify_dirs_unchanged()?;
    Ok(MutationOutcome {
        config,
        token,
        local_url,
        log_path,
        managed_pid,
        pinned_host,
        pinned_port,
        ready_connect_host,
        ready_host_header,
        remote,
        remote_verify_error,
        prepared_qr,
        qr_render_error,
        voice_configured,
        tailscale_enabled,
        verified_tailscale_id,
    })
}

/// Run the guided first-run setup workflow.
pub fn run_setup(
    opts: &SetupOptions,
    env: &dyn SetupEnv,
    input: &mut dyn BufRead,
    output: &mut dyn Write,
    tty: TerminalCaps,
) -> Result<SetupOutcome> {
    if opts.tailscale && opts.no_tailscale {
        bail!("--tailscale and --no-tailscale cannot be used together");
    }
    if opts.tailscale && opts.public_url.is_some() {
        bail!("--tailscale and --public-url cannot be used together");
    }
    if opts.port == Some(0) {
        bail!("--port must be between 1 and 65535");
    }

    let interactive = !opts.yes && tty.stdin_tty && tty.stdout_tty;
    let may_print_credentials = tty.stdout_tty || opts.print_token;

    let explicit_public = opts
        .public_url
        .as_deref()
        .map(parse_public_url)
        .transpose()?;

    crate::hub::paths::validate_xdg_env()?;
    let initial_config = env.load_config()?;
    initial_config.validate_console_dir()?;
    initial_config.validate_chamber_root()?;

    if !probe::is_valid_setup_bind_host(&initial_config.host) {
        bail!(
            "Refusing to configure Cryohub with unsupported non-IP bind host '{}'. \
             Update `host` in {} to 127.0.0.1 (or a local IP literal) and re-run `cryohub setup`.",
            initial_config.host,
            env.config_path().display()
        );
    }

    let target_port = opts.port.unwrap_or(initial_config.port);
    if target_port == 0 {
        bail!("Invalid port 0 in cryohub.toml; pass --port <1-65535>");
    }

    // Preflight explicit --tailscale BEFORE prompts or any mutation, retaining
    // the verified node identity so profile switches during prompts are caught.
    let mut preflight_ts_id: Option<TailscaleIdentity> = None;
    let mut preflight_observed_ts_id: Option<TailscaleIdentity> = None;
    let mut preflight_forwarding_routes: Vec<ForwardingRoute> = Vec::new();
    let mut preflight_exposure_uncertain = false;
    if opts.tailscale {
        let _ts_cancel_guard = env.install_mutation_cancel_guard()?;
        let ts_id = match env.tailscale_identity_checked() {
            TailscaleIdentityLookup::Available(id) => id,
            TailscaleIdentityLookup::Unavailable => {
                ensure_not_cancelled(env)?;
                bail!(
                    "--tailscale requested, but `tailscale` is not installed or not running. \
                     Install/start Tailscale or run without --tailscale."
                );
            }
            TailscaleIdentityLookup::Uncertain(reason) => {
                ensure_not_cancelled(env)?;
                bail!("--tailscale requested, but could not verify Tailscale status: {reason}");
            }
        };
        ensure_not_cancelled(env)?;
        if !is_ipv4_loopback_reachable(&initial_config.host) {
            bail!(
                "Tailscale Serve forwards to 127.0.0.1:{}, which cannot reach Cryohub bound to '{}'. \
                 Bind Cryohub to 127.0.0.1 (`cryohub start --host 127.0.0.1`) to use Tailscale Serve.",
                target_port,
                initial_config.host
            );
        }
        let insp =
            env.tailscale_serve_inspection(&ts_id.dns_name, &initial_config.host, target_port);
        ensure_not_cancelled(env)?;
        for r in &insp.forwarding_routes {
            if !preflight_forwarding_routes.contains(r) {
                preflight_forwarding_routes.push(r.clone());
            }
        }
        if insp.exposure_uncertain {
            preflight_exposure_uncertain = true;
        }
        match insp.state {
            TailscaleServeState::AlreadyServing { .. } | TailscaleServeState::Available => {}
            TailscaleServeState::Conflict(reason) => bail!("{reason}"),
            TailscaleServeState::Unknown(reason) => bail!(
                "Refusing to modify Tailscale Serve because current status is unreadable: {reason}"
            ),
        }
        preflight_observed_ts_id = Some(ts_id.clone());
        preflight_ts_id = Some(ts_id);
    }

    writeln!(output, "Cryohub setup")?;
    writeln!(output, "-------------")?;

    // 1. Worker agent detection & selection.
    writeln!(output, "1. Worker agent (runs inside each chamber)")?;
    let has_explicit_default = env
        .read_config_bytes()
        .ok()
        .flatten()
        .is_some_and(|b| crate::hub::config::config_bytes_have_explicit_default_agent(&b))
        || initial_config.default_agent.trim() != crate::config::DEFAULT_AGENT;
    let installed_agents = detect_installed_agents_with(|cmd| env.validate_agent(cmd).is_ok());
    let (chosen_agent, agent_explicitly_set) = choose_default_agent(
        opts,
        &initial_config.default_agent,
        has_explicit_default,
        &installed_agents,
        env,
        input,
        output,
        interactive,
    )?;

    // 2. Optional Voice agent check & guided collection (file creation happens
    //    under the shared transaction lock below via atomic create-new).
    writeln!(output)?;
    writeln!(
        output,
        "2. Voice agent (optional front-desk for Voice Rooms & agent calls)"
    )?;
    let voice_prompt = collect_voice_agent_choice(env, input, output, interactive, tty.stdin_tty)?;

    // Collect any optional interactive Tailscale Serve confirmation BEFORE
    // acquiring the shared hub transaction lock so user input never holds the
    // cross-process lock or leaves partial mutations on Ctrl+C / EOF.
    let mut interactive_tailscale_confirm: Option<(TailscaleIdentity, bool, u16)> = None;
    if interactive && !opts.tailscale && !opts.no_tailscale && explicit_public.is_none() {
        let prompt_ts_id: Option<TailscaleIdentity> = {
            let _ts_cancel_guard = env.install_mutation_cancel_guard()?;
            let id_lookup = env.tailscale_identity_checked();
            ensure_not_cancelled(env)?;
            match id_lookup {
                TailscaleIdentityLookup::Available(ts_id) => {
                    preflight_observed_ts_id = Some(ts_id.clone());
                    if is_ipv4_loopback_reachable(&initial_config.host) {
                        let insp = env.tailscale_serve_inspection(
                            &ts_id.dns_name,
                            &initial_config.host,
                            target_port,
                        );
                        ensure_not_cancelled(env)?;
                        for r in &insp.forwarding_routes {
                            if !preflight_forwarding_routes.contains(r) {
                                preflight_forwarding_routes.push(r.clone());
                            }
                        }
                        if insp.exposure_uncertain {
                            preflight_exposure_uncertain = true;
                        }
                        matches!(insp.state, TailscaleServeState::Available).then_some(ts_id)
                    } else {
                        None
                    }
                }
                TailscaleIdentityLookup::Uncertain(_) => {
                    preflight_exposure_uncertain = true;
                    None
                }
                TailscaleIdentityLookup::Unavailable => None,
            }
        };
        if let Some(ts_id) = prompt_ts_id {
            let confirmed = prompt_yes_no(
                input,
                output,
                &format!(
                    "Tailscale detected ({}). Expose Cryohub over private HTTPS via `tailscale serve --bg {target_port}`?",
                    ts_id.dns_name
                ),
                true,
            )?;
            interactive_tailscale_confirm = Some((ts_id, confirmed, target_port));
        }
    }

    // 3. Serialize ALL mutations under the shared cross-process hub transaction
    //    lock and handle cancellation signals cleanly so helper process groups
    //    are terminated and rollback runs on Ctrl+C / SIGTERM / SIGHUP.
    writeln!(output)?;
    writeln!(output, "3. Cryohub service & remote HTTPS")?;
    let setup_lock = env.acquire_setup_lock()?;
    let _cancel_guard = env.install_mutation_cancel_guard()?;
    setup_lock.verify_dirs_unchanged()?;

    crate::hub::paths::validate_xdg_env()?;
    // Parse the locked config snapshot directly from the exact raw bytes read
    // once (with its FD-verified `(dev, ino)` identity) so rollback bytes,
    // identity, and parsed fields can never diverge (Round 28 P2-7).
    let previous_config_state = env.read_config_state()?;
    let fresh_config = match previous_config_state.as_ref() {
        Some(st) => {
            let text = std::str::from_utf8(&st.bytes).context("cryohub.toml is not valid UTF-8")?;
            toml::from_str::<HubConfig>(text).context("parsing cryohub.toml")?
        }
        None => HubConfig::default(),
    };
    fresh_config.validate_console_dir()?;
    fresh_config.validate_chamber_root()?;
    let service_snapshot = env.snapshot_service().with_context(|| {
        "Could not inspect the OS service manager. \
         On hosts without a user systemd manager or busctl, run `CRYO_NO_SERVICE=1 cryohub start --foreground` directly \
         (and retrieve your login token with `cryohub token owner`)."
    })?;
    ensure_not_cancelled(env)?;
    setup_lock.verify_dirs_unchanged()?;

    // Preflight transactional restoration viability before mutating any config,
    // service, or Tailscale state: transactional rollback cannot prove
    // `--public` enforcement on a different executable identity or on custom
    // directives/wrappers (`EnvironmentFile`, macOS `Program` overrides, etc.),
    // so a later readiness failure would quarantine and disable the previous
    // working service (Round 41 P2-1, Round 42 P2-1, P3-3).
    if let Some(viability) = service_snapshot
        .as_ref()
        .map(|snap| snap.restoration_viability())
    {
        let cur_exe_display = std::env::current_exe()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| "cryohub".to_string());
        let cur_exe_quoted = shell_words::quote(&cur_exe_display);
        match viability {
            crate::service::ServiceRestorationViability::Viable => {}
            crate::service::ServiceRestorationViability::ExecutableMismatch(old_exe) => {
                bail!(
                    "Existing Cryohub service is configured to run '{}' instead of '{cur_exe_display}'. \
                     Transactional rollback cannot verify `--public` enforcement on a different executable, \
                     so a setup failure would quarantine and disable the previous service. \
                     To migrate install paths safely without risking downtime, first switch the service binary with `{cur_exe_quoted} start` \
                     (or stop the previous service with `cryohub stop`), then re-run `{cur_exe_quoted} setup`.",
                    old_exe.display()
                );
            }
            crate::service::ServiceRestorationViability::Unverifiable(reason) => {
                bail!(
                    "Existing Cryohub service cannot be safely verified for transactional rollback ({reason}), \
                     so a setup failure would quarantine and disable the previous service. \
                     Inspect the existing service definition and either switch it cleanly with `{cur_exe_quoted} start` \
                     or stop it with `cryohub stop` before re-running `{cur_exe_quoted} setup`."
                );
            }
        }
    }

    // Derive the effective previous binding from the captured service snapshot
    // (applying any `--host` / `--port` flags onto `fresh_config`). Any
    // unresolved binding marks exposure as uncertain so rollback fails closed.
    let (effective_prev_host, effective_prev_port, effective_prev_uncertain) =
        match service_snapshot.as_ref() {
            None => (fresh_config.host.clone(), fresh_config.port, false),
            Some(snap) => match snap.effective_bind_overrides() {
                Some((host_ov, port_ov)) => (
                    host_ov.unwrap_or_else(|| fresh_config.host.clone()),
                    port_ov.unwrap_or(fresh_config.port),
                    false,
                ),
                None => (fresh_config.host.clone(), fresh_config.port, true),
            },
        };

    let mut rollback = SetupRollback::new(
        previous_config_state,
        fresh_config.clone(),
        effective_prev_host,
        effective_prev_port,
        effective_prev_uncertain,
        service_snapshot,
        preflight_forwarding_routes,
        preflight_observed_ts_id,
        preflight_exposure_uncertain,
        opts.no_tailscale,
        fresh_config.host.clone(),
        opts.port.unwrap_or(fresh_config.port),
    );
    let mutation = match execute_setup_mutations(
        opts,
        env,
        setup_lock.as_ref(),
        output,
        interactive,
        may_print_credentials,
        chosen_agent,
        agent_explicitly_set,
        &initial_config.default_agent,
        voice_prompt,
        explicit_public,
        preflight_ts_id,
        interactive_tailscale_confirm,
        fresh_config,
        &mut rollback,
    )
    .and_then(|mut m| {
        // Common rollback-protected success barrier covering BOTH main and
        // early `Ok(MutationOutcome)` returns so a directory retarget, signal,
        // managed service stop/replacement, or concurrent external config/voice
        // edit arriving during readiness or late Tailscale/HTTPS inspections
        // always aborts cleanly (or suppresses stale announcements) while
        // preserving concurrent edits (Round 58 P2-5, Round 61 P2-9,
        // Round 62 P2-4, Round 62 P3-3).
        ensure_not_cancelled(env)?;
        setup_lock.verify_dirs_unchanged()?;
        let cur_pid = verify_service_active_tracked(env, &mut rollback)?;
        if cur_pid != m.managed_pid {
            bail!(
                "Managed Cryohub OS service changed PID before setup completed \
                 (expected {}, observed {}); aborting without reporting success",
                m.managed_pid,
                cur_pid
            );
        }
        verify_hub_ready_tracked(
            env,
            &m.ready_connect_host,
            m.pinned_port,
            &m.token,
            m.ready_host_header.as_deref(),
            Some(m.managed_pid),
            &mut rollback,
        )?;
        // Revalidate Tailscale profile identity and Serve route AFTER the
        // final blocking service & local HTTP readiness checks so a route drop,
        // Funnel addition, or profile switch during final readiness never
        // emits stale remote links or QR codes (Round 63 P2-9).
        if m.tailscale_enabled {
            if let (Some(ref ts_id), Some(ref pub_target)) = (&m.verified_tailscale_id, &m.remote) {
                revalidate_tailscale_origin_before_credentials(
                    env,
                    ts_id,
                    &pub_target.url,
                    &pub_target.host,
                    &m.pinned_host,
                    m.pinned_port,
                    &mut rollback,
                )?;
                // Final pre-credentials consistency barrier with ZERO
                // elapsed-time heuristics (Round 67 P2-17, Round 70 P1-1,
                // Round 71 P2-4, Round 72 P2-4, Round 74 P2-7):
                // 1. Blocking managed service PID verification.
                // 2. Final blocking remote Tailscale origin & profile
                //    revalidation (ALWAYS AFTER the final blocking PID check).
                // 3. Final non-blocking local + live-PID checks below.
                ensure_not_cancelled(env)?;
                setup_lock.verify_dirs_unchanged()?;
                let post_ts_pid = verify_service_active_tracked(env, &mut rollback)?;
                if post_ts_pid != m.managed_pid {
                    bail!(
                        "Managed Cryohub OS service changed PID during final Tailscale verification \
                         (expected {}, observed {}); aborting without reporting success",
                        m.managed_pid,
                        post_ts_pid
                    );
                }
                revalidate_tailscale_origin_before_credentials(
                    env,
                    ts_id,
                    &pub_target.url,
                    &pub_target.host,
                    &m.pinned_host,
                    m.pinned_port,
                    &mut rollback,
                )?;
            }
        }
        ensure_not_cancelled(env)?;
        setup_lock.verify_dirs_unchanged()?;
        env.verify_service_pid_nonblocking(m.managed_pid)?;
        // Reconfirm owner token non-blockingly AFTER the final blocking
        // Tailscale Serve/profile checks so an owner-token replacement during
        // those inspections never emits obsolete login links or QR codes
        // (Round 75 P2-7).
        env.verify_owner_token_nonblocking(&m.token)?;
        let expected_cfg_state = rollback
            .last_written_config_state
            .as_ref()
            .or(rollback.previous_config_state.as_ref());
        let actual_cfg_state = env.read_config_state()?;
        if actual_cfg_state.as_ref() != expected_cfg_state {
            rollback.external_config_observed = true;
            bail!(
                "cryohub.toml changed externally before setup completed; \
                 aborting without reporting stale settings (concurrent edit preserved)"
            );
        }
        // Recheck a newly created `cryohub-voice.toml` (bytes, identity, AND
        // Unix permissions) before announcing it so setup never announces a
        // voice configuration removed, edited, or chmod'd during readiness
        // while preserving concurrent edits (Round 62 P3-3, Round 63 P3-3).
        if let Some(ref expected_voice) = rollback.created_voice_state {
            let actual_voice = env.read_voice_config_state()?;
            if actual_voice.as_ref() != Some(expected_voice) {
                rollback.created_voice_state = None;
                m.voice_configured = actual_voice.is_some()
                    && env
                        .load_voice_config()
                        .ok()
                        .flatten()
                        .is_some_and(|c| c.is_configured());
            }
        }
        Ok(m)
    }) {
        Ok(m) => m,
        Err(err) => {
            let rollback_notes = rollback.apply(env);
            if rollback_notes.is_empty() {
                return Err(err);
            }
            return Err(err.context(format!(
                "Setup failed (rollback details: {})",
                rollback_notes.join("; ")
            )));
        }
    };

    let MutationOutcome {
        config,
        token,
        local_url,
        log_path,
        managed_pid: _,
        pinned_host: _,
        pinned_port: _,
        ready_connect_host: _,
        ready_host_header: _,
        remote,
        remote_verify_error,
        prepared_qr,
        qr_render_error,
        voice_configured,
        tailscale_enabled,
        verified_tailscale_id: _,
    } = mutation;

    // Announce committed service and newly created voice configuration only
    // after all setup mutations and final verification succeed so a rolled-back
    // transaction never leaves misleading success messages in stdout
    // (Round 41 P3-5, Round 42 P3-2).
    if rollback.created_voice_state.is_some() {
        writeln!(
            output,
            "Voice agent configured in {} (mode 0600). Customize voice, search, or outbound calls anytime.",
            env.voice_config_path().display()
        )?;
    }
    writeln!(output, "Cryohub service running at {local_url}")?;
    writeln!(output, "Worker agent: {}", config.default_agent)?;
    writeln!(output, "Log: {}", log_path.display())?;

    // 4. Connection links + QR code (strictly gated on safe, verified origin +
    //    transaction-committed cancellation barrier + interactive stdout or
    //    `--print-token`).
    writeln!(output)?;
    let mut credentials_printed = false;
    let mut qr_printed = false;
    let link_compatible = crate::hub::tokens::TokenFile::is_console_link_compatible_token(&token);
    let remote_url = remote.as_ref().map(|r| r.url.clone());

    if let Some(ref pub_target) = remote {
        writeln!(output, "Hub URL:    {}", pub_target.url)?;
        if !pub_target.is_https {
            writeln!(
                output,
                "Warning: {} uses plaintext HTTP. Refusing to embed owner credentials in an unencrypted link or QR code.",
                pub_target.url
            )?;
            if local_connect_is_loopback(&config.host) {
                writeln!(
                    output,
                    "Put verified HTTPS (Tailscale Serve or Caddy) in front before signing in remotely, or use local loopback ({local_url}) with `cryohub token owner`."
                )?;
            } else {
                writeln!(
                    output,
                    "Bind Cryohub to 127.0.0.1 behind verified HTTPS (Tailscale Serve or Caddy) before signing in with `cryohub token owner`."
                )?;
            }
        } else if let Some(ref verify_err) = remote_verify_error {
            writeln!(
                output,
                "Warning: could not verify that {} routes to this Cryohub instance ({verify_err}).",
                pub_target.url
            )?;
            if local_connect_is_loopback(&config.host) {
                writeln!(
                    output,
                    "Refusing to embed owner credentials in an unverified remote link or QR code. \
                     Confirm your HTTPS route forwards directly to {local_url} and re-run `cryohub setup`, \
                     or connect locally at {local_url} using `cryohub token owner`."
                )?;
            } else {
                writeln!(
                    output,
                    "Refusing to embed owner credentials in an unverified remote link or QR code. \
                     Bind Cryohub to 127.0.0.1 behind verified HTTPS (Tailscale Serve or Caddy) and re-run `cryohub setup` before signing in with `cryohub token owner`."
                )?;
            }
        } else if may_print_credentials {
            if link_compatible {
                let web_link = browser_admin_link(&pub_target.url, &token);
                let app_link = native_app_link(&pub_target.url, &token);
                writeln!(output, "Admin link: {web_link}")?;
                writeln!(output, "App link:   {app_link}")?;
                credentials_printed = true;
                if let Some(ref qr) = prepared_qr {
                    writeln!(output)?;
                    writeln!(
                        output,
                        "Scan with your phone camera to open the Agent Console:"
                    )?;
                    writeln!(output, "{qr}")?;
                    qr_printed = true;
                } else if let Some(ref qr_err) = qr_render_error {
                    writeln!(
                        output,
                        "Note: Skipped QR code ({qr_err}); use the Admin link or App link above instead."
                    )?;
                }
            } else {
                writeln!(output, "Owner token: {token}")?;
                writeln!(
                    output,
                    "Note: Existing owner token does not match the Agent Console `#invite=` link format \
                     (at least 32 lowercase hex characters); `#invite=` admin/app links and QR codes were omitted. \
                     Sign in manually at {} with the owner token above, or remove `owner` from cryohub-tokens.json \
                     and re-run `cryohub setup` to generate a standard 64-character hex owner token.",
                    pub_target.url
                )?;
                credentials_printed = true;
            }
        } else {
            writeln!(
                output,
                "Owner credentials omitted because stdout is not a terminal. \
                 Re-run interactively, pass --print-token, or run `cryohub token owner`."
            )?;
            if !link_compatible {
                writeln!(
                    output,
                    "Note: Existing owner token does not match the `#invite=` link format (at least 32 lowercase hex characters); \
                     sign in manually at {} with `cryohub token owner`, or remove `owner` from cryohub-tokens.json \
                     and re-run `cryohub setup` to generate a standard 64-character hex owner token.",
                    pub_target.url
                )?;
            }
        }
    } else if local_connect_is_loopback(&config.host) {
        if may_print_credentials {
            if link_compatible {
                let local_link = browser_admin_link(&local_url, &token);
                writeln!(output, "Local URL:   {local_link}")?;
                writeln!(output, "Owner token: {token}")?;
            } else {
                writeln!(output, "Local URL:   {local_url}")?;
                writeln!(output, "Owner token: {token}")?;
                writeln!(
                    output,
                    "Note: Existing owner token does not match the Agent Console `#invite=` link format \
                     (at least 32 lowercase hex characters); `#invite=` link embedding was omitted. \
                     Sign in manually at {local_url} with the owner token above, or remove `owner` from cryohub-tokens.json \
                     and re-run `cryohub setup` to generate a standard 64-character hex owner token."
                )?;
            }
            credentials_printed = true;
        } else {
            writeln!(output, "Local URL:   {local_url}")?;
            writeln!(
                output,
                "Owner credentials omitted because stdout is not a terminal. \
                 Re-run interactively, pass --print-token, or run `cryohub token owner`."
            )?;
            if !link_compatible {
                writeln!(
                    output,
                    "Note: Existing owner token does not match the `#invite=` link format (at least 32 lowercase hex characters); \
                     sign in manually at {local_url} with `cryohub token owner`, or remove `owner` from cryohub-tokens.json \
                     and re-run `cryohub setup` to generate a standard 64-character hex owner token."
                )?;
            }
        }
        if !config.public_hosts.is_empty() {
            writeln!(
                output,
                "Configured public_hosts: {} (pass --public-url https://<host>[:port] to print a remote admin link and QR code).",
                config.public_hosts.join(", ")
            )?;
        }
        writeln!(output)?;
        writeln!(
            output,
            "To connect from your phone or another device over HTTPS:"
        )?;
        writeln!(
            output,
            "  - Tailscale (zero domain): install Tailscale, then run `cryohub setup --tailscale`"
        )?;
        writeln!(
            output,
            "  - Caddy / custom domain:   https://giggleliu.github.io/cryochamber/deploy/self-hosting.html"
        )?;
    } else {
        writeln!(output, "Hub URL: {local_url}")?;
        writeln!(
            output,
            "Warning: Cryohub is bound to non-loopback plaintext HTTP ({}). Refusing to embed owner credentials in an unencrypted link.",
            config.host
        )?;
        writeln!(
            output,
            "Bind to 127.0.0.1 behind verified HTTPS (Tailscale Serve or Caddy) before signing in with `cryohub token owner`."
        )?;
    }

    if credentials_printed {
        if link_compatible {
            writeln!(
                output,
                "Keep this link private — it grants owner access to every chamber on this hub."
            )?;
        } else {
            writeln!(
                output,
                "Keep this owner token private — it grants owner access to every chamber on this hub."
            )?;
        }
    }
    writeln!(
        output,
        "Reprint your token anytime with `cryohub token owner`."
    )?;

    Ok(SetupOutcome {
        config,
        local_url,
        remote_url,
        voice_configured,
        tailscale_enabled,
        credentials_printed,
        qr_printed,
    })
}

#[cfg(test)]
#[path = "../../unit_tests/hub/setup.rs"]
mod tests;
