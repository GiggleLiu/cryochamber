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

fn terminate_daemon_if_reachable(dir: &Path, cryo_state: &CryoState) -> Result<()> {
    match lifecycle::stop_daemon_checked(dir, cryo_state)? {
        lifecycle::StopOutcome::ConfirmedStopped => {
            if let Some(pid) = cryo_state.pid {
                println!("Killed daemon (PID {pid}).");
            }
        }
        lifecycle::StopOutcome::ConfirmedStale => {}
    }
    Ok(())
}

fn cmd_start(
    agent_override: Option<String>,
    max_session_duration_override: Option<u64>,
) -> Result<()> {
    let dir = cryochamber::work_dir()?;
    let _lifecycle_lock = lifecycle::acquire_lifecycle_lock(&dir)?;
    let prepared = lifecycle::prepare_start(
        &dir,
        StartOptions {
            agent_override,
            max_session_duration_override,
        },
    )?;

    // Validate agent command using effective agent value
    let exe = std::env::current_exe().context("Failed to resolve cryo executable path")?;
    lifecycle::validate_agent_command(&prepared.effective_agent, exe.parent())?;

    // Ensure message dirs exist (needed for inbox watching)
    MessageStore::new(dir.clone()).ensure_dirs()?;

    state::save_state(&state::state_path(&dir), &prepared.state)?;

    let launch_mode = lifecycle::launch_daemon(&dir, &exe)?;
    lifecycle::wait_for_live_daemon(&dir)?;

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
    let dir = cryochamber::work_dir()?;
    let daemon = cryochamber::daemon::Daemon::new(dir);
    daemon.run()
}

fn cmd_status() -> Result<()> {
    let dir = cryochamber::work_dir()?;
    lifecycle::require_valid_project(&dir)?;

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
    lifecycle::require_live_daemon(&dir)?;

    let exe = std::env::current_exe().context("Failed to resolve cryo executable path")?;
    let launch_mode = lifecycle::restart_chamber(&dir, &exe)?;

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
    let dir = cryochamber::work_dir()?;
    lifecycle::require_valid_project(&dir)?;
    let _lifecycle_lock = lifecycle::acquire_lifecycle_lock(&dir)?;

    // Uninstall system service (launchd/systemd) if installed
    let service_removed = cryochamber::service::uninstall("daemon", &dir)?;
    if service_removed {
        println!("Service removed.");
    }

    let sp = state::state_path(&dir);
    match state::load_state(&sp)? {
        None => {
            if lifecycle::is_daemon_lock_held(&dir)? {
                anyhow::bail!(
                    "Refusing to cancel: a live daemon still holds {} with no timer.json.",
                    lifecycle::daemon_lock_path(&dir).display()
                );
            }
            if !service_removed {
                anyhow::bail!("Nothing to cancel. No daemon state or service found.");
            }
        }
        Some(cryo_state) => {
            terminate_daemon_if_reachable(&dir, &cryo_state)?;
            // Only clean up state file once termination/staleness is confirmed.
            std::fs::remove_file(sp)?;
            println!("Removed timer.json.");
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
    let dir = cryochamber::work_dir()?;
    lifecycle::require_valid_project(&dir)?;

    if !force && !confirm("Stop daemon and remove all runtime files?") {
        println!("Aborted.");
        return Ok(());
    }

    let _lifecycle_lock = lifecycle::acquire_lifecycle_lock(&dir)?;

    // Uninstall services (daemon + zulip-sync)
    if cryochamber::service::uninstall("daemon", &dir)? {
        println!("Removed daemon service.");
    }
    if cryochamber::service::uninstall("zulip-sync", &dir)? {
        println!("Removed zulip-sync service.");
    }
    // `cryohub` is global and stores its service log in user-level Cryo state,
    // not in a chamber dir. `cryo clean` is chamber-scoped, so it cannot and
    // should not touch hub state. Use `cryohub stop` to remove the hub service.

    // Kill daemon process if still running; refuse destructive cleanup if a
    // live daemon still owns `.cryo/.daemon.lock` while unreachable on IPC.
    let sp = state::state_path(&dir);
    if let Some(cryo_state) = state::load_state(&sp)? {
        terminate_daemon_if_reachable(&dir, &cryo_state)?;
    } else if lifecycle::is_daemon_lock_held(&dir)? {
        anyhow::bail!(
            "Refusing to clean: a live daemon still holds {} with no timer.json.",
            lifecycle::daemon_lock_path(&dir).display()
        );
    }

    // Remove chamber runtime files. Hub logs are user-level Cryo state and are
    // not part of a chamber clean.
    let runtime_files = [
        "timer.json",
        "todo.json",
        "cryo.log",
        "cryo-agent.log",
        "cryo-zulip-sync.log",
        "cryo-zulip-sync.pid",
    ];
    for name in &runtime_files {
        let path = dir.join(name);
        if path.exists() {
            std::fs::remove_file(&path)?;
            println!("Removed {name}");
        }
    }

    // Remove runtime directories. Keep sync configuration such as
    // zulip-sync.json and .cryo/zuliprc.
    let runtime_dirs = ["messages", "calls"];
    for name in &runtime_dirs {
        let path = dir.join(name);
        if path.exists() {
            std::fs::remove_dir_all(&path)?;
            println!("Removed {name}/");
        }
    }

    let sock_path = cryochamber::socket::socket_path(&dir);
    if sock_path.exists() {
        std::fs::remove_file(&sock_path)?;
        println!("Removed .cryo/cryo.sock");
    }
    let obligation_path = dir.join(".cryo").join("reply-obligation.json");
    if obligation_path.exists() {
        std::fs::remove_file(&obligation_path)?;
        println!("Removed .cryo/reply-obligation.json");
    }
    let cryo_dir = dir.join(".cryo");
    // Drop our lifecycle lock handle before removing `.cryo/` if empty.
    drop(_lifecycle_lock);
    let lifecycle_lock_file = lifecycle::lifecycle_lock_path(&dir);
    let _ = std::fs::remove_file(&lifecycle_lock_file);
    let daemon_lock_file = lifecycle::daemon_lock_path(&dir);
    let _ = std::fs::remove_file(&daemon_lock_file);
    if cryo_dir.exists() && cryo_dir.read_dir()?.next().is_none() {
        std::fs::remove_dir(&cryo_dir)?;
        println!("Removed .cryo/");
    }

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
    let store = MessageStore::new(dir.clone());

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
    let path = store.send_in(&msg)?;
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
