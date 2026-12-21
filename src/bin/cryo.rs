// src/bin/cryo.rs
use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use std::path::Path;

use cryochamber::channel::store::MessageStore;
use cryochamber::config;
use cryochamber::lifecycle::{self, DaemonLaunchMode, StartOptions};
use cryochamber::message::Message;
use cryochamber::state::{self, CryoState};

#[derive(Parser)]
#[command(name = "cryo", about = "Long-term AI agent task scheduler", version)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Initialize a working directory with config and template plan
    Init {
        /// Agent command to store in cryo.toml (defaults to the host setting)
        #[arg(long)]
        agent: Option<String>,
    },
    /// Begin a new plan: initialize and run the first task
    Start {
        /// Agent command to use (overrides cryo.toml)
        #[arg(long)]
        agent: Option<String>,
        /// Maximum session duration in seconds (overrides cryo.toml)
        #[arg(long)]
        max_session_duration: Option<u64>,
    },
    /// Show current status: next wake time, last result
    Status,
    /// List all running cryo daemon processes on this machine
    Ps {
        /// Kill all listed daemons
        #[arg(long)]
        kill_all: bool,
    },
    /// Kill the running daemon and restart it
    Restart,
    /// Stop the daemon and remove state
    Cancel,
    /// Stop the daemon and remove all runtime files (confirms first)
    Clean {
        /// Skip confirmation prompt
        #[arg(long)]
        force: bool,
    },
    /// Print the session log
    Log,
    /// Watch the session log in real-time
    Watch {
        /// Show full log from the beginning (default: start from current position)
        #[arg(long)]
        all: bool,
        /// Which log to follow: "cryo" for structured events, "agent" for raw agent output
        #[arg(long, default_value = "cryo")]
        viewpoint: String,
    },
    /// Send a message to the agent's inbox
    Send {
        /// Message body
        body: String,
        /// Sender name (default: "human")
        #[arg(long, default_value = "human")]
        from: String,
        /// Message subject (default: derived from body)
        #[arg(long)]
        subject: Option<String>,
    },
    /// Read messages from the agent's outbox
    Receive,
    /// Run the persistent daemon (internal — use `cryo start` instead)
    #[command(hide = true)]
    Daemon,
}

fn main() -> Result<()> {
    cryochamber::process::init_startup_exe();
    let cli = Cli::parse();

    match cli.command {
        Commands::Init { agent } => cmd_init(agent.as_deref()),
        Commands::Start {
            agent,
            max_session_duration,
        } => cmd_start(agent, max_session_duration),
        Commands::Status => cmd_status(),
        Commands::Ps { kill_all } => cmd_ps(kill_all),
        Commands::Restart => cmd_restart(),
        Commands::Cancel => cmd_cancel(),
        Commands::Clean { force } => cmd_clean(force),
        Commands::Log => cmd_log(),
        Commands::Watch { all, viewpoint } => cmd_watch(all, &viewpoint),
        Commands::Send {
            body,
            from,
            subject,
        } => cmd_send(&body, &from, subject.as_deref()),
        Commands::Daemon => cmd_daemon(),
        Commands::Receive => cmd_receive(),
    }
}

fn cmd_init(agent_cmd: Option<&str>) -> Result<()> {
    let dir = cryochamber::work_dir()?;
    let host_config;
    let agent_cmd = match agent_cmd {
        Some(agent_cmd) => agent_cmd,
        None => {
            host_config = cryochamber::hub::config::load_config()?;
            &host_config.default_agent
        }
    };
    let report = cryochamber::protocol::scaffold_chamber(&dir, agent_cmd)?;

    let line = |label: &str, created: bool| {
        if created {
            println!("  {label} (created)");
        } else {
            println!("  {label} (exists, kept)");
        }
    };
    line("cryo.toml", report.cryo_toml_created);
    line("plan.md", report.plan_created);
    line("README.md", report.readme_created);
    line("NOTES.md", report.notes_created);

    println!("\nCryochamber initialized. Next steps:");
    println!("  1. Edit plan.md with your task plan");
    println!("  2. Run: cryo start");

    Ok(())
}

fn daemon_responding(dir: &Path) -> bool {
    lifecycle::daemon_responding(dir)
}

fn terminate_daemon_if_reachable_locked_with_preflight(
    dir: &Path,
    cryo_state: &CryoState,
    before_destructive: Option<&dyn Fn() -> Result<()>>,
) -> Result<lifecycle::StoppedDaemonLock> {
    let locked =
        lifecycle::stop_daemon_checked_locked_with_preflight(dir, cryo_state, before_destructive)?;
    match locked.outcome {
        lifecycle::StopOutcome::ConfirmedStopped => {
            if let Some(pid) = cryo_state.pid {
                println!("Killed daemon (PID {pid}).");
            }
        }
        lifecycle::StopOutcome::ConfirmedStale => {}
    }
    Ok(locked)
}

#[cfg(test)]
fn terminate_daemon_if_reachable(dir: &Path, cryo_state: &CryoState) -> Result<()> {
    let _ = terminate_daemon_if_reachable_locked_with_preflight(dir, cryo_state, None)?;
    Ok(())
}

fn cmd_start(
    agent_override: Option<String>,
    max_session_duration_override: Option<u64>,
) -> Result<()> {
    let raw_dir = cryochamber::work_dir()?;
    // Pin chamber directory identity BEFORE acquiring `.lifecycle.lock` so a
    // replacement directory swapped in during lock contention cannot be started
    // without holding its own lifecycle lock (Round 62 P2-1).
    let dir_pin = lifecycle::ChamberDirPin::capture(&raw_dir)?;
    let dir = dir_pin.canonical_path();
    let _lifecycle_lock = lifecycle::acquire_lifecycle_lock(dir)?;
    dir_pin.verify("after acquiring lifecycle lock")?;
    let _cancel_guard = if std::env::var("CRYO_NO_SERVICE").is_err() {
        Some(cryochamber::process::enter_mutation_cancel_guard()?)
    } else {
        None
    };
    lifecycle::require_valid_project(dir)?;
    warn_removed_zulip_sync(dir);
    let prepared = lifecycle::prepare_start(
        dir,
        StartOptions {
            agent_override,
            max_session_duration_override,
        },
    )?;

    // Validate agent command using effective agent value
    let exe = std::env::current_exe().context("Failed to resolve cryo executable path")?;
    lifecycle::validate_agent_command_in_dir(dir, &prepared.effective_agent, exe.parent())?;

    // Ensure message dirs exist (needed for inbox watching)
    dir_pin.verify("before creating chamber message directories")?;
    MessageStore::new(dir.to_path_buf()).ensure_dirs()?;

    if cryochamber::process::is_mutation_cancelled() {
        anyhow::bail!(
            "cryo start interrupted by {} before launching daemon",
            cryochamber::process::mutation_cancel_signal_name()
        );
    }

    let launch_mode =
        lifecycle::save_state_and_launch_daemon_with_pin(&dir_pin, &exe, &prepared.state)?;
    lifecycle::wait_for_live_daemon_with_pin(&dir_pin, prepared.state.run_id.as_deref())?;

    match launch_mode {
        DaemonLaunchMode::BackgroundProcess => {
            println!("Cryochamber started (background process).")
        }
        DaemonLaunchMode::Service => {
            println!("Cryochamber started (service installed, survives reboot).")
        }
    }

    println!("Use `cryo watch` or `cryohub start` to follow progress.");
    println!("Use `cryo status` to check state.");

    Ok(())
}

fn cmd_daemon() -> Result<()> {
    cryochamber::hub::paths::validate_xdg_env()?;
    let dir = cryochamber::work_dir()?;
    let daemon = cryochamber::daemon::Daemon::new(dir);
    daemon.run()
}

fn warn_removed_zulip_sync(dir: &std::path::Path) {
    write_removed_zulip_sync_notice(dir, &mut std::io::stderr().lock());
}

fn write_removed_zulip_sync_notice(dir: &std::path::Path, stderr: &mut impl std::io::Write) {
    if ["zulip-sync.json", ".cryo/zuliprc"]
        .iter()
        .any(|name| dir.join(name).symlink_metadata().is_ok())
    {
        let _ = writeln!(
            stderr,
            "note: Zulip sync has been removed. If you previously enabled it, run `cryo-zulip unsync` in this chamber to stop the legacy service before deleting zulip-sync.json and .cryo/zuliprc."
        );
    }
}

fn cmd_status() -> Result<()> {
    let dir = cryochamber::work_dir()?;
    lifecycle::require_valid_project(&dir)?;
    warn_removed_zulip_sync(&dir);

    let cfg = config::load_config(&config::config_path(&dir))?.unwrap_or_default();

    match state::load_state(&state::state_path(&dir))? {
        None => {
            println!("No daemon has been started yet. Run `cryo start` to begin.");
            println!("\nConfig (cryo.toml):");
            println!("  Agent: {}", cfg.agent);
        }
        Some(st) => {
            // Runtime state first
            println!(
                "Daemon: {}",
                if state::is_locked(&st) {
                    "running"
                } else {
                    "stopped"
                }
            );
            println!("Session: {}", st.session_number);

            // Show next wake time from TODO list
            let todo_file = cryochamber::todo::TodoFile::new(dir.join("todo.json"));
            match todo_file.next_wake_time() {
                Ok(Some(wake)) => println!("Next wake: {wake}"),
                Ok(None) => println!("Next wake: idle (no pending TODOs)"),
                Err(_) => {}
            }

            if let Some(pid) = st.pid {
                println!("PID: {pid}");
            }

            // Config
            let effective_agent = st.agent_override.as_deref().unwrap_or(&cfg.agent);
            println!("Agent: {effective_agent}");
            if st.agent_override.is_some() {
                println!("  (override; cryo.toml has \"{}\")", cfg.agent);
            }
            if let Some(provider) = cfg.active_provider() {
                println!("Provider: {}", provider.name);
                if cfg.uses_legacy_providers() {
                    println!("  (legacy [[providers]]; use [provider])");
                }
            }
            let effective_timeout = st
                .max_session_duration_override
                .unwrap_or(cfg.max_session_duration);
            if effective_timeout > 0 {
                println!("Session timeout: {effective_timeout}s");
            }

            let log = cryochamber::log::log_path(&dir);
            if let Some(latest) = cryochamber::log::read_latest_session(&log)? {
                println!("\n--- Latest session ---");
                let lines: Vec<&str> = latest.lines().collect();
                let start = lines.len().saturating_sub(10);
                for line in &lines[start..] {
                    println!("{line}");
                }
            }
        }
    }

    Ok(())
}

fn cmd_restart() -> Result<()> {
    let dir = cryochamber::work_dir()?;
    // Guard BOTH the initial bounded IPC liveness check AND service/direct-spawn
    // restart, pinning the chamber directory BEFORE IPC so a replacement during
    // the initial ping can never redirect restart to another chamber
    // (Round 59 P2-3, Round 62 P3-2, Round 63 P2-1).
    let _cancel_guard = cryochamber::process::enter_mutation_cancel_guard()?;
    let (dir_pin, _live_state) = lifecycle::require_live_daemon_with_pin(&dir)?;

    let exe = std::env::current_exe().context("Failed to resolve cryo executable path")?;
    let launch_mode = lifecycle::restart_chamber_with_pin(&dir_pin, &exe)?;

    match launch_mode {
        DaemonLaunchMode::BackgroundProcess => println!("Restarted (background process)."),
        DaemonLaunchMode::Service => println!("Restarted (service)."),
    }
    println!("Use `cryo watch` or `cryohub start` to follow progress.");
    Ok(())
}

fn cmd_ps(kill_all: bool) -> Result<()> {
    // list() auto-cleans dead PIDs from the registry; `cryo ps` only reports
    // the entries that are still running.
    let entries: Vec<_> = cryochamber::registry::list()?
        .into_iter()
        .filter(|entry| entry.pid.is_some())
        .collect();

    if entries.is_empty() {
        println!("No cryo daemons running.");
        return Ok(());
    }

    for entry in &entries {
        let Some(pid) = entry.pid else {
            continue;
        };
        let entry_dir = Path::new(&entry.dir);
        if kill_all {
            // Verify the chamber's recorded PID and live IPC identity before
            // signaling so a recycled PID in the registry can never kill an
            // unrelated process.
            let verified = state::load_state(&state::state_path(entry_dir))
                .ok()
                .flatten()
                .is_some_and(|st| st.pid == Some(pid))
                && daemon_responding(entry_dir);
            if verified {
                cryochamber::process::terminate_pid(pid)?;
                println!("Killed PID {pid:>6}  {}", entry.dir);
            } else {
                eprintln!(
                    "Skipped unverified/stale PID {pid:>6}  {} (not answering on chamber IPC)",
                    entry.dir
                );
            }
        } else {
            println!("PID {pid:>6}  {}", entry.dir);
        }
    }

    Ok(())
}

fn cmd_cancel() -> Result<()> {
    let raw_dir = cryochamber::work_dir()?;
    lifecycle::require_valid_project(&raw_dir)?;
    // Pin chamber directory identity BEFORE acquiring locks or uninstalling
    // services so swapping another directory into the same pathname during
    // blocking waits can never cancel or delete the replacement (Round 61 P2-4).
    let dir_pin = lifecycle::ChamberDirPin::capture(&raw_dir)?;
    let dir = dir_pin.canonical_path();
    let _lifecycle_lock = lifecycle::acquire_lifecycle_lock(dir)?;
    dir_pin.verify("after acquiring lifecycle lock")?;

    // Scope `MutationCancelGuard` strictly to the OS-service uninstall step so
    // an interrupt during `systemctl`/`launchctl` kills the helper group and
    // aborts cleanly, while an interrupt during daemon termination immediately
    // stops `cryo cancel` before deleting `timer.json` (Round 53 P2-3).
    let verify_before_uninstall = || dir_pin.verify("before uninstalling daemon service");
    let service_removed = {
        let _cancel_guard = cryochamber::process::enter_mutation_cancel_guard()?;
        let removed = cryochamber::service::uninstall_with_preflight(
            "daemon",
            dir,
            Some(&verify_before_uninstall),
        )?;
        if cryochamber::process::is_mutation_cancelled() {
            anyhow::bail!(
                "cryo cancel interrupted by {} before removing runtime state",
                cryochamber::process::mutation_cancel_signal_name()
            );
        }
        removed
    };
    dir_pin.verify("after uninstalling daemon service")?;
    if service_removed {
        println!("Service removed.");
    }

    // Recover any interrupted `timer.json` CAS isolation when no live daemon
    // holds `.daemon.lock` so `cryo cancel` handles pre-publish isolated
    // timers cleanly (Round 82 P2-1).
    let _ = lifecycle::recover_timer_cas_if_daemon_stopped_in_pin(&dir_pin)?;
    let sp = state::state_path(dir);
    match state::load_state(&sp)? {
        None => {
            if lifecycle::is_daemon_lock_held(dir)? {
                anyhow::bail!(
                    "Refusing to cancel: a live daemon still holds {} with no timer.json.",
                    lifecycle::daemon_lock_path(dir).display()
                );
            }
            if !service_removed {
                anyhow::bail!("Nothing to cancel. No daemon state or service found.");
            }
        }
        Some(cryo_state) => {
            // Hold the exclusive `.daemon.lock` guard across `timer.json`
            // removal so a concurrently launched replacement daemon cannot have
            // its state file deleted (Round 58 P2-1), re-verifying directory
            // identity before stopping and before deleting `timer.json` (Round 61 P2-4).
            let verify_before_stop = || dir_pin.verify("before terminating chamber daemon");
            let _daemon_lock = terminate_daemon_if_reachable_locked_with_preflight(
                dir,
                &cryo_state,
                Some(&verify_before_stop),
            )?;
            dir_pin.verify("before removing timer.json")?;
            // Reconcile any post-publish leftover `.cryo-cas-iso-timer.json`
            // under retained `.daemon.lock` BEFORE deleting `timer.json` so a
            // cancelled predecessor can never resurrect on next start (Round 82 P2-1).
            let _ = dir_pin.recover_interrupted_cas_in_pin("timer.json")?;
            if dir_pin.remove_child_file_if_exists("timer.json")? {
                println!("Removed timer.json.");
            }
        }
    }

    println!("Cryochamber cancelled.");
    Ok(())
}

/// Prompt the user for y/n confirmation. Returns true if confirmed.
fn confirm(prompt: &str) -> bool {
    eprint!("{prompt} [y/N] ");
    let mut input = String::new();
    if std::io::stdin().read_line(&mut input).is_err() {
        return false;
    }
    matches!(input.trim(), "y" | "Y" | "yes" | "Yes")
}

fn cmd_clean(force: bool) -> Result<()> {
    let raw_dir = cryochamber::work_dir()?;
    lifecycle::require_valid_project(&raw_dir)?;
    // Pin chamber directory identity BEFORE the interactive confirmation prompt
    // and locks so replacing the directory while waiting on stdin or locks can
    // never wipe the replacement directory's runtime files (Round 61 P2-4).
    let dir_pin = lifecycle::ChamberDirPin::capture(&raw_dir)?;
    let dir = dir_pin.canonical_path();

    if !force && !confirm("Stop daemon and remove all runtime files?") {
        println!("Aborted.");
        return Ok(());
    }
    dir_pin.verify("after confirmation prompt")?;

    let _lifecycle_lock = lifecycle::acquire_lifecycle_lock(dir)?;
    dir_pin.verify("after acquiring lifecycle lock")?;

    // Scope `MutationCancelGuard` strictly to OS-service uninstallation so an
    // interrupt during daemon termination immediately aborts `cryo clean`
    // BEFORE deleting `timer.json`, `todo.json`, `messages/`, or `calls/`
    // (Round 53 P2-3).
    let verify_before_uninstall = || dir_pin.verify("before uninstalling chamber service");
    {
        let _cancel_guard = cryochamber::process::enter_mutation_cancel_guard()?;
        if cryochamber::service::uninstall_with_preflight(
            "daemon",
            dir,
            Some(&verify_before_uninstall),
        )? {
            println!("Removed daemon service.");
        }
        if cryochamber::process::is_mutation_cancelled() {
            anyhow::bail!(
                "cryo clean interrupted by {} before removing runtime files",
                cryochamber::process::mutation_cancel_signal_name()
            );
        }
    }
    dir_pin.verify("after uninstalling chamber service")?;
    // `cryohub` is global and stores its service log in user-level Cryo state,
    // not in a chamber dir. `cryo clean` is chamber-scoped, so it cannot and
    // should not touch hub state. Use `cryohub stop` to remove the hub service.

    // Kill daemon process if still running and retain exclusive `.daemon.lock`
    // across destructive runtime file cleanup so a replacement daemon cannot
    // race in and lose its runtime state (Round 58 P2-1).
    let sp = state::state_path(dir);
    let _daemon_lock_guard: Option<lifecycle::StoppedDaemonLock>;
    let _empty_daemon_lock: Option<cryochamber::persistence::FileLock>;
    let verify_before_stop = || dir_pin.verify("before terminating chamber daemon");
    // Reconcile any interrupted `timer.json` CAS isolation before reading
    // daemon state so `cryo clean` never stalls on an isolated `timer.json`
    // (Round 81 P1-1, P1-2, Round 82 P2-1).
    let _ = lifecycle::recover_timer_cas_if_daemon_stopped_in_pin(&dir_pin)?;
    if let Some(cryo_state) = state::load_state(&sp)? {
        _daemon_lock_guard = Some(terminate_daemon_if_reachable_locked_with_preflight(
            dir,
            &cryo_state,
            Some(&verify_before_stop),
        )?);
        _empty_daemon_lock = None;
    } else {
        _daemon_lock_guard = None;
        _empty_daemon_lock = Some(
            cryochamber::persistence::FileLock::try_lock_exclusive_in_existing_dir(
                dir,
                &lifecycle::daemon_lock_path(dir),
            )?
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Refusing to clean: a live daemon still holds {} with no timer.json.",
                    lifecycle::daemon_lock_path(dir).display()
                )
            })?,
        );
    }
    dir_pin.verify("after securing chamber daemon lock")?;
    let runtime_locks = lifecycle::lock_call_runtime_for_reset(&dir_pin)?;

    // Reconcile runtime CAS isolation directories BEFORE deleting canonical
    // runtime files so previous-generation `todo.json` / `timer.json` can never
    // be resurrected after `cryo clean` (Round 81 P1-2).
    let _ = dir_pin.recover_interrupted_cas_in_pin("todo.json")?;
    let _ = dir_pin.recover_interrupted_cas_in_pin("timer.json")?;

    // Remove chamber runtime files via `dir_pin` so a same-path replacement
    // can never be mutated. Hub logs are user-level Cryo state and are not
    // part of a chamber clean.
    let runtime_files = ["timer.json", "todo.json", "cryo.log", "cryo-agent.log"];
    for name in &runtime_files {
        dir_pin.verify("before removing chamber runtime file")?;
        if dir_pin.remove_child_file_if_exists(name)? {
            println!("Removed {name}");
        }
    }

    if lifecycle::remove_calls_and_rotate_generation(&dir_pin)? {
        println!("Removed calls/");
    }
    dir_pin.verify("before removing chamber messages")?;
    if let Some(messages_pin) = dir_pin.open_existing_child_dir_pin("messages")? {
        dir_pin.remove_owned_child_dir_all(&messages_pin, "messages")?;
        println!("Removed messages/");
    }

    dir_pin.verify("before removing chamber socket")?;
    if let Some(cryo_pin) = dir_pin.open_existing_child_dir_pin(".cryo")? {
        dir_pin.verify_child_dir_pin(&cryo_pin, ".cryo", "before removing chamber socket")?;
        if cryo_pin.remove_child_file_if_exists("cryo.sock")? {
            println!("Removed .cryo/cryo.sock");
        }
        dir_pin.verify("before removing reply obligation journal")?;
        if cryo_pin.remove_child_file_if_exists("reply-obligation.json")? {
            println!("Removed .cryo/reply-obligation.json");
        }
        dir_pin.verify("before removing visitor feedback store")?;
        let _ =
            cryo_pin.recover_interrupted_cas_in_pin(cryochamber::feedback::FEEDBACK_FILENAME)?;
        if cryo_pin.remove_child_file_if_exists(cryochamber::feedback::FEEDBACK_FILENAME)? {
            println!("Removed .cryo/{}", cryochamber::feedback::FEEDBACK_FILENAME);
        }
    }
    // Keep `.cryo/.lifecycle.lock`, `.cryo/.daemon.lock`, `.cryo/.reset.lock`,
    // and `.cryo/.call-requests.lock` in place — unlinking advisory lock files
    // allows an existing waiter and a subsequent caller to lock different inodes.
    drop(runtime_locks);
    drop(_daemon_lock_guard);
    drop(_empty_daemon_lock);
    drop(_lifecycle_lock);

    println!("Clean.");
    Ok(())
}

fn cmd_log() -> Result<()> {
    let dir = cryochamber::work_dir()?;
    let log = cryochamber::log::log_path(&dir);
    if log.exists() {
        let contents = std::fs::read_to_string(log)?;
        println!("{contents}");
    } else {
        println!("No log file found.");
    }
    Ok(())
}

fn build_inbox_message(from: &str, subject: &str, body: &str) -> Message {
    Message {
        from: from.to_string(),
        subject: subject.to_string(),
        body: body.to_string(),
        timestamp: chrono::Local::now().naive_local(),
        metadata: std::collections::BTreeMap::new(),
        is_question: false,
    }
}

/// Check if a daemon is running in the given directory.
fn is_daemon_running(dir: &std::path::Path) -> bool {
    if let Ok(Some(st)) = state::load_state(&state::state_path(dir)) {
        return state::is_locked(&st) && daemon_responding(dir);
    }
    false
}

fn cmd_send(body: &str, from: &str, subject: Option<&str>) -> Result<()> {
    let dir = cryochamber::work_dir()?;
    lifecycle::require_valid_project(&dir)?;

    let subject = subject.unwrap_or_else(|| {
        // Default subject: first line of the body only, so a multi-line send
        // never leaks extra text into the (single-line) subject frontmatter.
        // Truncate at a char boundary to avoid panic on non-ASCII input.
        let first_line = body.lines().next().unwrap_or("");
        let mut end = first_line.len().min(50);
        while end > 0 && !first_line.is_char_boundary(end) {
            end -= 1;
        }
        &first_line[..end]
    });
    let msg = build_inbox_message(from, subject, body);
    // Capture directory pin and reconcile any interrupted reset BEFORE
    // capturing the expected generation and acquiring the write guard so
    // CLI sends cannot adopt a concurrent replacement/reset or be archived
    // away by a pending reset (Round 80 P1-2, P2-1).
    let dir_pin = lifecycle::ChamberDirPin::capture(&dir)?;
    let _ = lifecycle::complete_interrupted_reset_if_any(&dir)?;
    let expected_gen = lifecycle::chamber_generation_checked(dir_pin.canonical_path())?;
    let guard = lifecycle::PinnedChamberWriteGuard::acquire_from_pin(&dir_pin, &expected_gen)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let path = MessageStore::write_inbox_in_pin(&guard.dir_pin, &msg)?;
    guard
        .verify_after("after sending inbox message")
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    println!(
        "Message sent to {}",
        path.strip_prefix(&dir).unwrap_or(&path).display()
    );

    if !is_daemon_running(&dir) {
        eprintln!("Warning: no daemon is running. Message queued for the next `cryo start`.");
    }

    Ok(())
}

fn cmd_receive() -> Result<()> {
    let dir = cryochamber::work_dir()?;
    let messages = MessageStore::new(dir).read_outbox_named()?;

    if messages.is_empty() {
        println!("No messages in outbox.");
        return Ok(());
    }

    for (filename, msg) in &messages {
        println!("--- {} ---", filename);
        println!("From: {}", msg.from);
        println!("Subject: {}", msg.subject);
        println!("Time: {}", msg.timestamp.format("%Y-%m-%dT%H:%M:%S"));
        println!();
        println!("{}", msg.body);
        println!();
    }

    Ok(())
}

fn cmd_watch(show_all: bool, viewpoint: &str) -> Result<()> {
    use std::io::Read;

    let dir = cryochamber::work_dir()?;
    lifecycle::require_valid_project(&dir)?;
    let log = match viewpoint {
        "agent" => cryochamber::log::agent_log_path(&dir),
        "cryo" => cryochamber::log::log_path(&dir),
        other => anyhow::bail!("Unknown viewpoint '{other}'. Use 'cryo' or 'agent'."),
    };
    let state_file = state::state_path(&dir);

    if !log.exists() {
        println!("Waiting for first session output...");
    }

    // Start from end of file unless --all
    let mut pos = if show_all {
        0
    } else {
        log.metadata().map(|m| m.len()).unwrap_or(0)
    };

    let mut no_state_ticks: u32 = 0;

    loop {
        // Read new content from the log file
        if log.exists() {
            let file_len = log.metadata().map(|m| m.len()).unwrap_or(0);
            if file_len > pos {
                let mut f = std::fs::File::open(&log)?;
                std::io::Seek::seek(&mut f, std::io::SeekFrom::Start(pos))?;
                let mut buf = String::new();
                f.read_to_string(&mut buf)?;
                print!("{buf}");
                pos = file_len;
                no_state_ticks = 0; // reset grace period on new output
            }
        }

        // Check if a daemon is currently running (PID is alive)
        if let Some(st) = state::load_state(&state_file)? {
            no_state_ticks = 0;
            if state::is_locked(&st) {
                // Daemon is running, keep polling
            } else {
                // Daemon has exited — final drain
                if log.exists() {
                    let file_len = log.metadata().map(|m| m.len()).unwrap_or(0);
                    if file_len > pos {
                        let mut f = std::fs::File::open(&log)?;
                        std::io::Seek::seek(&mut f, std::io::SeekFrom::Start(pos))?;
                        let mut buf = String::new();
                        f.read_to_string(&mut buf)?;
                        print!("{buf}");
                    }
                }
                println!("\n(No active session or pending timer. Exiting watch.)");
                break;
            }
        } else {
            no_state_ticks += 1;
            // 500ms * 20 = 10s grace period
            if no_state_ticks >= 20 {
                println!("\n(No cryochamber instance found. Exiting watch.)");
                break;
            }
        }

        std::thread::sleep(std::time::Duration::from_millis(500));
    }

    Ok(())
}

#[cfg(test)]
#[path = "unit_tests/cryo.rs"]
mod tests;
