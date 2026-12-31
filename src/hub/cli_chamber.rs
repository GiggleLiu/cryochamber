//! `cryohub chamber` (alias `cryohub ch`) CLI over `<CRYO_HOME>/hub.sock`.

use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use clap::Subcommand;

use crate::db::chambers::ChamberSummary;
use crate::db::messages::MessageRecord;
use crate::hub::ipc::{
    default_hub_sock_path, send_operator_command, OperatorCommand, OperatorResponse,
};

#[derive(Subcommand, Debug)]
pub enum ChamberAction {
    /// Create a managed chamber under ~/.cryo/chambers/<name>/
    Create {
        /// Chamber slug (name)
        name: String,
        /// Attach one or more host project directories (repeatable)
        #[arg(long = "attach")]
        attach: Vec<PathBuf>,
        /// Watch external directories for changes (repeatable)
        #[arg(long = "watch")]
        watch: Vec<PathBuf>,
        /// Clone a Git repository into <chamber>/repo and attach it
        #[arg(long)]
        git: Option<String>,
        /// Worker agent command (defaults to hub default_agent)
        #[arg(long)]
        agent: Option<String>,
        /// Path to an initial AGENTS.md instructions file
        #[arg(long)]
        instructions: Option<PathBuf>,
        /// Create chamber in stopped state instead of starting immediately
        #[arg(long)]
        no_start: bool,
    },
    /// List all chambers managed by cryohub
    Ls,
    /// Show detailed status for a chamber (defaults to chamber attached to $PWD)
    Status {
        /// Chamber name/slug (optional when run inside an attached project dir)
        name: Option<String>,
    },
    /// Start a chamber supervisor loop
    Start {
        /// Chamber name/slug (optional when run inside an attached project dir)
        name: Option<String>,
    },
    /// Stop a chamber supervisor loop and any running worker
    Stop {
        /// Chamber name/slug (optional when run inside an attached project dir)
        name: Option<String>,
    },
    /// Restart a chamber supervisor loop
    Restart {
        /// Chamber name/slug (optional when run inside an attached project dir)
        name: Option<String>,
    },
    /// Reset a stopped chamber's runtime state (messages, sessions, TODOs, feedback)
    Reset {
        /// Chamber name/slug (required for destructive reset)
        name: String,
    },
    /// Delete a stopped chamber and its workspace directory
    Delete {
        /// Chamber name/slug (required for destructive deletion)
        name: String,
    },
    /// Send a message into a chamber (wakes the chamber immediately)
    Send {
        /// Read message body from stdin
        #[arg(long)]
        stdin: bool,
        /// Sender name (defaults to "human")
        #[arg(long)]
        from: Option<String>,
        /// Optional conversation thread ID
        #[arg(long)]
        thread: Option<String>,
        /// Either `<message>` (auto-resolved from $PWD) or `<name> <message>` (or `[name]` with --stdin)
        args: Vec<String>,
    },
    /// Print recent messages from a chamber
    Receive {
        /// Chamber name/slug (optional when run inside an attached project dir)
        name: Option<String>,
        /// Maximum number of recent messages to display
        #[arg(long)]
        limit: Option<usize>,
        /// Do not mark unread outbox messages as read
        #[arg(long)]
        no_mark_read: bool,
    },
    /// Show chamber worker diagnostic log (`agent.log`)
    Log {
        /// Chamber name/slug (optional when run inside an attached project dir)
        name: Option<String>,
        /// Number of trailing lines to show
        #[arg(long)]
        tail: Option<usize>,
        /// Poll for appended log output until interrupted
        #[arg(long)]
        follow: bool,
    },
    /// Export chamber conversation history (`md` or `json`)
    Export {
        /// Chamber name/slug (optional when run inside an attached project dir)
        name: Option<String>,
        /// Output format: `md` or `json`
        #[arg(long, default_value = "md")]
        format: String,
    },
}

/// Entry point invoked by `cryohub chamber ...` / `cryohub ch ...`.
pub fn run(action: ChamberAction) -> Result<()> {
    let sock = default_hub_sock_path()?;
    run_against_socket(&sock, action)
}

/// Run a chamber CLI command against an explicit `hub.sock` path (also testable directly).
pub fn run_against_socket(sock: &Path, action: ChamberAction) -> Result<()> {
    match action {
        ChamberAction::Create {
            name,
            attach,
            watch,
            git,
            agent,
            instructions,
            no_start,
        } => {
            let mut project_dirs = Vec::with_capacity(attach.len());
            for dir in attach {
                let abs = resolve_cli_dir(&dir)?;
                project_dirs.push(abs);
            }
            let mut watch_dirs = Vec::with_capacity(watch.len());
            for dir in watch {
                let abs = resolve_cli_dir(&dir)?;
                watch_dirs.push(abs);
            }
            let instructions_text = match instructions {
                Some(path) => Some(std::fs::read_to_string(&path).with_context(|| {
                    format!("failed reading instructions file {}", path.display())
                })?),
                None => None,
            };
            let agent_cmd = agent.or_else(|| {
                let cfg_path = crate::hub::paths::hub_config_path();
                let explicit =
                    crate::hub::config::config_file_has_explicit_default_agent(&cfg_path);
                let raw_default = crate::hub::config::load_config_at(&cfg_path)
                    .ok()
                    .map(|c| c.default_agent)
                    .unwrap_or_else(crate::config::default_agent);
                Some(
                    crate::hub::agents::WorkerAgentHub::new()
                        .effective_default_agent(&raw_default, explicit),
                )
            });
            let resp = send_op(
                sock,
                &OperatorCommand::ChamberCreate {
                    slug: name,
                    name: None,
                    agent_cmd,
                    max_session_duration: None,
                    project_dirs,
                    watch_dirs,
                    git_url: git,
                    instructions: instructions_text,
                    start: !no_start,
                },
            )?;
            println!("{}", resp.message);
        }
        ChamberAction::Ls => {
            let resp = send_op(sock, &OperatorCommand::ChamberList)?;
            let summaries: Vec<ChamberSummary> = resp
                .data
                .map(serde_json::from_value)
                .transpose()
                .context("failed parsing chamber list")?
                .unwrap_or_default();
            if summaries.is_empty() {
                println!("(no chambers)");
                return Ok(());
            }
            println!("NAME\tSTATUS\tACTIVE\tSESSION\tUNREAD\tFEEDBACK\tNEXT_WAKE");
            for s in summaries {
                let active = if s.agent_running { "working" } else { "-" };
                let sess = s
                    .active_session_num
                    .or(s.latest_session_num)
                    .map(|n| format!("#{n}"))
                    .unwrap_or_else(|| "-".into());
                let wake = s.next_due_at.as_deref().unwrap_or("-");
                println!(
                    "{}\t{}\t{}\t{}\t{}\t{}\t{}",
                    s.chamber.slug,
                    s.chamber.status.as_str(),
                    active,
                    sess,
                    s.unread_outbox_count,
                    s.open_feedback_count,
                    wake
                );
            }
        }
        ChamberAction::Status { name } => {
            let reference = resolve_chamber_arg(sock, name)?;
            let resp = send_op(sock, &OperatorCommand::ChamberStatus { reference })?;
            let summary: ChamberSummary = serde_json::from_value(
                resp.data
                    .ok_or_else(|| anyhow::anyhow!("missing chamber status data"))?,
            )?;
            let c = &summary.chamber;
            println!("Chamber: {}", c.slug);
            println!("Status:  {}", c.status.as_str());
            println!(
                "Working: {}",
                if summary.agent_running { "yes" } else { "no" }
            );
            println!("Agent:   {}", c.agent_cmd);
            println!("Dir:     {}", c.dir_path.display());
            if let Some(n) = summary.active_session_num.or(summary.latest_session_num) {
                println!("Session: #{n}");
            }
            if let Some(ref due) = summary.next_due_at {
                println!("Next wake: {due}");
            }
            println!(
                "Attention: unread_outbox={} open_feedback={} open_question={} missed_call={}",
                summary.unread_outbox_count,
                summary.open_feedback_count,
                summary.has_open_question,
                summary.has_missed_call
            );
            if !c.project_dirs.is_empty() {
                println!("Attached dirs:");
                for d in &c.project_dirs {
                    println!("  - {}", d.display());
                }
            }
            if !c.watch_dirs.is_empty() {
                println!("Watch dirs:");
                for d in &c.watch_dirs {
                    println!("  - {}", d.display());
                }
            }
        }
        ChamberAction::Start { name } => {
            let reference = resolve_chamber_arg(sock, name)?;
            let resp = send_op(sock, &OperatorCommand::ChamberStart { reference })?;
            println!("{}", resp.message);
        }
        ChamberAction::Stop { name } => {
            let reference = resolve_chamber_arg(sock, name)?;
            let resp = send_op(sock, &OperatorCommand::ChamberStop { reference })?;
            println!("{}", resp.message);
        }
        ChamberAction::Restart { name } => {
            let reference = resolve_chamber_arg(sock, name)?;
            let resp = send_op(sock, &OperatorCommand::ChamberRestart { reference })?;
            println!("{}", resp.message);
        }
        ChamberAction::Reset { name } => {
            let reference = require_explicit_chamber_name(&name)?;
            let resp = send_op(sock, &OperatorCommand::ChamberReset { reference })?;
            println!("{}", resp.message);
        }
        ChamberAction::Delete { name } => {
            let reference = require_explicit_chamber_name(&name)?;
            let resp = send_op(sock, &OperatorCommand::ChamberDelete { reference })?;
            println!("{}", resp.message);
        }
        ChamberAction::Send {
            stdin,
            from,
            thread,
            args,
        } => {
            let (reference, body) = if stdin {
                if args.len() > 1 {
                    bail!("unexpected extra arguments with --stdin; usage: cryohub ch send [name] --stdin");
                }
                let reference = resolve_chamber_arg(sock, args.into_iter().next())?;
                let mut buf = String::new();
                std::io::stdin()
                    .read_to_string(&mut buf)
                    .context("failed reading message from stdin")?;
                (reference, buf)
            } else {
                match args.len() {
                    0 => bail!("message body is required; usage: cryohub ch send [name] <message>"),
                    1 => {
                        let reference = resolve_chamber_arg(sock, None)?;
                        (reference, args.into_iter().next().unwrap_or_default())
                    }
                    _ => {
                        let mut iter = args.into_iter();
                        let name = require_explicit_chamber_name(&iter.next().unwrap_or_default())?;
                        let body = iter.collect::<Vec<_>>().join(" ");
                        (name, body)
                    }
                }
            };
            if body.trim().is_empty() {
                bail!("message body cannot be empty");
            }
            let sender = from.unwrap_or_else(|| {
                crate::hub::config::load_config()
                    .map(|c| c.owner_name)
                    .unwrap_or_else(|_| "human".to_string())
            });
            let resp = send_op(
                sock,
                &OperatorCommand::ChamberSend {
                    reference,
                    from: sender,
                    body,
                    thread_id: thread,
                },
            )?;
            println!("{}", resp.message);
        }
        ChamberAction::Receive {
            name,
            limit,
            no_mark_read,
        } => {
            let reference = resolve_chamber_arg(sock, name)?;
            let resp = send_op(
                sock,
                &OperatorCommand::ChamberReceive {
                    reference,
                    limit,
                    mark_read: !no_mark_read,
                },
            )?;
            let msgs: Vec<MessageRecord> = resp
                .data
                .map(serde_json::from_value)
                .transpose()
                .context("failed parsing messages")?
                .unwrap_or_default();
            if msgs.is_empty() {
                println!("(no messages)");
                return Ok(());
            }
            for m in msgs {
                println!(
                    "[{}] ({}) {}: {}",
                    m.created_at,
                    m.direction.as_str(),
                    m.from_name,
                    m.body
                );
            }
        }
        ChamberAction::Log { name, tail, follow } => {
            let reference = resolve_chamber_arg(sock, name)?;
            if !follow {
                let resp = send_op(
                    sock,
                    &OperatorCommand::ChamberLog {
                        reference,
                        tail_lines: tail,
                    },
                )?;
                if !resp.message.is_empty() {
                    print!("{}", resp.message);
                    if !resp.message.ends_with('\n') {
                        println!();
                    }
                }
            } else {
                // Resolve the chamber workspace once and follow `<chamber>/agent.log`
                // directly by `(dev, ino)` + byte offset so `--tail N --follow` never
                // replays earlier lines and survives log truncation/rotation cleanly.
                let status_resp = send_op(sock, &OperatorCommand::ChamberStatus { reference })?;
                let summary: ChamberSummary = serde_json::from_value(
                    status_resp
                        .data
                        .ok_or_else(|| anyhow::anyhow!("missing chamber status data"))?,
                )?;
                follow_agent_log(&summary.chamber.dir_path.join("agent.log"), tail)?;
            }
        }
        ChamberAction::Export { name, format } => {
            let reference = resolve_chamber_arg(sock, name)?;
            let resp = send_op(sock, &OperatorCommand::ChamberExport { reference, format })?;
            print!("{}", resp.message);
            if !resp.message.ends_with('\n') {
                println!();
            }
        }
    }
    Ok(())
}

fn resolve_cli_dir(raw: &Path) -> Result<PathBuf> {
    let abs = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        std::env::current_dir()?.join(raw)
    };
    if !abs.is_dir() {
        bail!("directory does not exist: {}", abs.display());
    }
    Ok(abs.canonicalize().unwrap_or(abs))
}

fn require_explicit_chamber_name(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("chamber name cannot be empty");
    }
    Ok(trimmed.to_string())
}

fn follow_agent_log(log_path: &Path, tail_lines: Option<usize>) -> Result<()> {
    let mut file_id: Option<(u64, u64)> = None;
    let mut offset: u64 = 0;

    if let Ok(mut f) = std::fs::File::open(log_path) {
        if let Ok(meta) = f.metadata() {
            file_id = Some((meta.dev(), meta.ino()));
            let mut buf = Vec::new();
            let _ = f.read_to_end(&mut buf);
            offset = buf.len() as u64;
            let text = String::from_utf8_lossy(&buf);
            let initial = match tail_lines {
                Some(0) => String::new(),
                Some(n) => {
                    let lines: Vec<&str> = text.lines().collect();
                    let start = lines.len().saturating_sub(n);
                    let mut out = lines[start..].join("\n");
                    if !out.is_empty() && text.ends_with('\n') {
                        out.push('\n');
                    }
                    out
                }
                None => text.into_owned(),
            };
            if !initial.is_empty() {
                print!("{initial}");
                if !initial.ends_with('\n') {
                    println!();
                }
                let _ = std::io::stdout().flush();
            }
        }
    }

    loop {
        std::thread::sleep(Duration::from_millis(250));
        let Ok(meta) = std::fs::metadata(log_path) else {
            file_id = None;
            offset = 0;
            continue;
        };
        let cur_id = (meta.dev(), meta.ino());
        if file_id != Some(cur_id) || meta.len() < offset {
            file_id = Some(cur_id);
            offset = 0;
        }
        if meta.len() <= offset {
            continue;
        }
        if let Ok(mut f) = std::fs::File::open(log_path) {
            if f.seek(SeekFrom::Start(offset)).is_ok() {
                let mut delta = Vec::new();
                if f.read_to_end(&mut delta).is_ok() && !delta.is_empty() {
                    offset = offset.saturating_add(delta.len() as u64);
                    print!("{}", String::from_utf8_lossy(&delta));
                    let _ = std::io::stdout().flush();
                }
            }
        }
    }
}

fn resolve_chamber_arg(sock: &Path, explicit: Option<String>) -> Result<String> {
    if let Some(name) = explicit {
        return require_explicit_chamber_name(&name);
    }
    let cwd = std::env::current_dir().context("cannot determine current working directory")?;
    let resp = send_op_raw(sock, &OperatorCommand::ResolveChamberForCwd { cwd })?;
    if resp.ok {
        return Ok(resp.message);
    }
    if resp.message.contains("multiple chambers") {
        bail!("{}", resp.message);
    }
    bail!(
        "No chamber specified and current directory is not attached to any chamber — pass a chamber name or run 'cryohub ch ls'"
    )
}

fn send_op(sock: &Path, cmd: &OperatorCommand) -> Result<OperatorResponse> {
    let resp = send_op_raw(sock, cmd)?;
    if !resp.ok {
        bail!("{}", resp.message);
    }
    Ok(resp)
}

fn send_op_raw(sock: &Path, cmd: &OperatorCommand) -> Result<OperatorResponse> {
    send_operator_command(sock, cmd).map_err(|err| {
        let text = format!("{err:#}");
        if text.contains("Cannot connect to cryohub socket") {
            anyhow::anyhow!("cryohub is not running — run 'cryohub start'")
        } else {
            err
        }
    })
}
