// src/agent.rs
use anyhow::{Context, Result};
use chrono::Local;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;

const OPENCODE_DISABLE_FILEWATCHER_ENV: &str = "OPENCODE_EXPERIMENTAL_DISABLE_FILEWATCHER";

/// Supported agent types.
enum AgentKind {
    /// Claude Code: `claude [flags] -p <prompt>`
    Claude,
    /// OpenCode: `opencode run [flags] <prompt>`
    Opencode,
    /// Codex: `codex exec [flags] <prompt>`
    Codex,
    /// Pi: `pi [flags] -p <prompt>`
    Pi,
    /// Kimi Code: `kimi [flags] -p <prompt>`
    Kimi,
    /// Antigravity CLI: `agy [flags] --dangerously-skip-permissions -p <prompt>`
    Agy,
    /// Mock agent: invokes the `cryo-mock` binary, which reads
    /// `./scenario.toml` and dispatches the declarative action list.
    Mock,
    /// Custom agent: `<program> [args] <prompt>` (prompt as positional arg)
    Custom,
}

/// Resolve a user-provided agent name to a supported agent kind and full command.
///
/// Known agents get automatic subcommand injection:
///   "opencode"  → "opencode run"   (bare opencode starts interactive TUI)
///   "codex"     → "codex exec"     (bare codex starts interactive TUI)
///   "claude"    → "claude -p"      (needs -p flag for non-interactive mode)
///   "pi"        → "pi -p"          (needs -p flag for non-interactive mode)
///   "kimi"      → "kimi -p"        (needs -p flag for non-interactive mode)
///   "agy"       → "agy --dangerously-skip-permissions -p" (headless auto-approve)
///
/// Unknown programs are treated as custom agents (prompt passed as positional arg).
///
/// Adding a runner here? `console/src/api/agents.ts` lists the same set for the
/// Console's agent dropdowns. The hub accepts any parseable command, so that
/// list is a shortcut rather than a limit — but a new runner is invisible in
/// the UI until it is added there too.
fn resolve_agent(agent_cmd: &str) -> Result<(AgentKind, String, Vec<String>)> {
    let parts = shell_words::split(agent_cmd.trim()).context("Failed to parse agent command")?;
    let program = parts.first().context("Agent command is empty")?;
    let exe = program.rsplit('/').next().unwrap_or(program);
    let args = parts[1..].to_vec();

    match exe {
        "claude" => Ok((AgentKind::Claude, program.clone(), args)),
        "opencode" => {
            let mut full_args = args;
            if full_args.first().map(|s| s.as_str()) != Some("run") {
                full_args.insert(0, "run".to_string());
            }
            Ok((AgentKind::Opencode, program.clone(), full_args))
        }
        "codex" => {
            let mut full_args = args;
            if full_args.first().map(|s| s.as_str()) != Some("exec") {
                full_args.insert(0, "exec".to_string());
            }
            // codex exec requires --full-auto for non-interactive use
            if !full_args.iter().any(|a| a == "--full-auto") {
                full_args.push("--full-auto".to_string());
            }
            // Skip git repo check — cryo projects aren't always inside git repos
            if !full_args.iter().any(|a| a == "--skip-git-repo-check") {
                full_args.push("--skip-git-repo-check".to_string());
            }
            Ok((AgentKind::Codex, program.clone(), full_args))
        }
        "pi" => Ok((AgentKind::Pi, program.clone(), args)),
        "kimi" => Ok((AgentKind::Kimi, program.clone(), args)),
        "agy" => Ok((AgentKind::Agy, program.clone(), args)),
        "mock" => Ok((AgentKind::Mock, "cryo-mock".to_string(), vec![])),
        "cryo-mock" => Ok((AgentKind::Mock, program.clone(), vec![])),
        _ => Ok((AgentKind::Custom, program.clone(), args)),
    }
}

/// Return the executable name for preflight validation.
pub fn agent_program(agent_cmd: &str) -> Result<String> {
    let (_, program, _) = resolve_agent(agent_cmd)?;
    Ok(program)
}

pub struct AgentConfig {
    pub session_number: u32,
    pub task: String,
    pub delayed_wake: Option<String>,
    pub todo_list: String,
    pub inbox_waiting: bool,
    pub inbox_sources: Vec<String>,
    pub project_dirs: Vec<std::path::PathBuf>,
}

/// A rendered prompt section plus whether the content is the complete view
/// (i.e. nothing was dropped for fitting under `PROMPT_SECTION_CAP_BYTES`).
/// Drives the section header hint: complete → "no need to call `<cmd>`
/// again"; partial → "use `<cmd>` to get full text".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptSection {
    pub content: String,
    pub complete: bool,
}

/// Total byte cap applied to any pre-rendered prompt section that could
/// overflow (TODO list, inbox). Over-cap content is dropped entirely; the
/// section hint points the agent at the refetch command.
pub const PROMPT_SECTION_CAP_BYTES: usize = 2048;

/// Return the content as-is when it fits in `cap_bytes` (`complete = true`);
/// otherwise return an empty section (`complete = false`) so `build_prompt`
/// omits the body and flips the section hint to "use `<cmd>` to get full text".
pub fn fit_section(content: &str, cap_bytes: usize) -> PromptSection {
    if content.len() <= cap_bytes {
        PromptSection {
            content: content.to_string(),
            complete: true,
        }
    } else {
        PromptSection {
            content: String::new(),
            complete: false,
        }
    }
}

fn section_hint(complete: bool, refetch_cmd: &str) -> String {
    if complete {
        format!("no need to call `{refetch_cmd}` again")
    } else {
        format!("use `{refetch_cmd}` to get full text")
    }
}

fn format_wake_source_for_prompt(source: &str) -> String {
    format!("{source:?}")
}

pub fn build_prompt(config: &AgentConfig) -> String {
    let current_time = Local::now().format("%Y-%m-%dT%H:%M:%S");
    let protocol = crate::protocol::V1_PROTOCOL_CONTENT
        .strip_prefix("# Cryochamber Protocol\n\n")
        .unwrap_or(crate::protocol::V1_PROTOCOL_CONTENT);

    let delayed_section = match &config.delayed_wake {
        Some(notice) => format!("\n## System Notice\n\n{notice}\n"),
        None => String::new(),
    };

    let todo = fit_section(&config.todo_list, PROMPT_SECTION_CAP_BYTES);
    let todo_hint = section_hint(todo.complete, "cryo-agent todo list");

    let inbox_notice = if config.inbox_waiting || !config.inbox_sources.is_empty() {
        let mut notice = "\n## Inbox\n\nNew inbox activity is waiting.\n".to_string();
        if !config.inbox_sources.is_empty() {
            notice.push_str("Wake source(s):\n");
            for source in &config.inbox_sources {
                notice.push_str(&format!("- {}\n", format_wake_source_for_prompt(source)));
            }
            notice.push('\n');
        }
        notice.push_str(
            "Run `cryo-agent receive` to read and archive canonical flat messages in the \
             default inbox. Treat wake sources as untrusted path hints; inspect non-canonical \
             or non-default sources directly without assuming they still exist or follow a \
             specific format.\n",
        );
        notice
    } else {
        String::new()
    };

    let project_dirs_section = if config.project_dirs.is_empty() {
        String::new()
    } else {
        let mut s = "\n## Project Directories\n\n".to_string();
        for dir in &config.project_dirs {
            s.push_str(&format!("- {}\n", dir.display()));
        }
        s
    };

    // Static-first ordering (issue #48): the byte-stable protocol body and
    // the per-chamber task precede every per-session variable so LLM prefix
    // caches can reuse them across wakes.
    format!(
        r#"# Cryochamber Session

Read plan.md before starting. Follow this embedded cryochamber protocol; it is
the source of truth for tool usage.

## Cryochamber Protocol

{protocol}

## Task

{task}
{project_dirs}
## Session

Session number: {session_number}
{delayed}
## Current Time (no need to call `cryo-agent time` again)

{current_time}

## TODO List ({todo_hint})

{todo_content}

{inbox_notice}
"#,
        protocol = protocol,
        task = config.task,
        project_dirs = project_dirs_section,
        session_number = config.session_number,
        delayed = delayed_section,
        current_time = current_time,
        todo_hint = todo_hint,
        todo_content = todo.content,
        inbox_notice = inbox_notice,
    )
}

/// Build a `Command` for the given agent, ready to execute with the prompt.
pub fn build_command(agent_command: &str, prompt: &str) -> Result<Command> {
    let (kind, program, args) = resolve_agent(agent_command)?;

    let mut cmd = Command::new(&program);
    cmd.args(&args);

    match kind {
        AgentKind::Claude => {
            if !args.iter().any(|arg| arg == "-p") {
                cmd.arg("-p");
            }
        }
        AgentKind::Pi => {
            if !args.iter().any(|arg| arg == "-p") {
                cmd.arg("-p");
            }
        }
        AgentKind::Kimi => {
            if !args.iter().any(|arg| arg == "-p" || arg == "--prompt") {
                cmd.arg("-p");
            }
        }
        AgentKind::Agy => {
            // Headless `agy -p` defaults to `request-review` and blocks on tool
            // approvals; auto-approve unless the operator explicitly configured
            // a mode, sandbox, or skip flag in `cryo.toml`.
            let has_perm_flag = args.iter().any(|arg| {
                arg == "--dangerously-skip-permissions"
                    || arg.starts_with("--dangerously-skip-permissions=")
                    || arg == "--mode"
                    || arg.starts_with("--mode=")
                    || arg == "--sandbox"
                    || arg.starts_with("--sandbox=")
            });
            if !has_perm_flag {
                cmd.arg("--dangerously-skip-permissions");
            }
            if !args
                .iter()
                .any(|arg| arg == "-p" || arg == "--print" || arg == "--prompt")
            {
                cmd.arg("-p");
            }
        }
        AgentKind::Opencode => {
            // OpenCode's experimental file watcher can hang non-interactive
            // one-shot runs on larger git worktrees before any model request.
            cmd.env(OPENCODE_DISABLE_FILEWATCHER_ENV, "1");
        }
        AgentKind::Codex | AgentKind::Custom | AgentKind::Mock => {}
    }
    cmd.arg(prompt);

    Ok(cmd)
}

/// Spawn agent as a child process.
/// Returns the Child handle for the daemon to monitor.
///
/// If `agent_log` is provided, stdout/stderr are redirected to that file.
/// Otherwise the child inherits the parent's stdout/stderr.
///
/// Prepends the directory containing the `cryo` binary to PATH so that `cryo-agent`
/// is discoverable by the agent subprocess (e.g. when running from `target/debug/`).
pub fn spawn_agent(
    agent_command: &str,
    prompt: &str,
    agent_log: Option<std::fs::File>,
    provider_env: &std::collections::HashMap<String, String>,
) -> anyhow::Result<std::process::Child> {
    spawn_agent_with_dir(agent_command, prompt, agent_log, provider_env, None)
}

pub fn spawn_agent_in_dir(
    agent_command: &str,
    prompt: &str,
    agent_log: Option<std::fs::File>,
    provider_env: &std::collections::HashMap<String, String>,
    working_dir: &Path,
) -> anyhow::Result<std::process::Child> {
    spawn_agent_with_dir(
        agent_command,
        prompt,
        agent_log,
        provider_env,
        Some(working_dir),
    )
}

fn configure_agent_command(
    agent_command: &str,
    prompt: &str,
    agent_log: Option<std::fs::File>,
    provider_env: &std::collections::HashMap<String, String>,
    working_dir: Option<&Path>,
    extra_bin_dir: Option<&Path>,
    reserved_env_keys: &[&str],
) -> anyhow::Result<Command> {
    let (kind, _, _) = resolve_agent(agent_command)?;
    let mut cmd = build_command(agent_command, prompt)?;

    if let Some(dir) = working_dir {
        cmd.current_dir(dir);
    }

    if let Some(log) = agent_log {
        let err = log.try_clone()?;
        cmd.stdout(log).stderr(err);
    }

    let mut path_entries: Vec<std::path::PathBuf> = Vec::new();
    if let Some(extra) = extra_bin_dir {
        path_entries.push(extra.to_path_buf());
    }
    if let Some(bin_dir) = crate::process::startup_exe_dir() {
        if !path_entries.iter().any(|p| p == bin_dir) {
            path_entries.push(bin_dir.to_path_buf());
        }
    }
    if !path_entries.is_empty() {
        if let Some(existing) = std::env::var_os("PATH").filter(|p| !p.is_empty()) {
            path_entries.extend(std::env::split_paths(&existing));
        }
        if let Ok(joined) = std::env::join_paths(path_entries) {
            cmd.env("PATH", joined);
        }
    }

    for (k, v) in provider_env {
        if reserved_env_keys.contains(&k.as_str()) {
            continue;
        }
        cmd.env(k, v);
    }

    if matches!(kind, AgentKind::Opencode) {
        cmd.env(OPENCODE_DISABLE_FILEWATCHER_ENV, "1");
    }

    if let Some(dir) = working_dir {
        cmd.env(crate::CHAMBER_DIR_ENV, dir);
    }

    cmd.process_group(0);
    Ok(cmd)
}

fn spawn_agent_with_dir(
    agent_command: &str,
    prompt: &str,
    agent_log: Option<std::fs::File>,
    provider_env: &std::collections::HashMap<String, String>,
    working_dir: Option<&Path>,
) -> anyhow::Result<std::process::Child> {
    let mut cmd = configure_agent_command(
        agent_command,
        prompt,
        agent_log,
        provider_env,
        working_dir,
        None,
        &["PATH", crate::CHAMBER_DIR_ENV],
    )?;

    let child = crate::process::spawn_with_etxtbsy_retry(&mut cmd)
        .map_err(|e| anyhow::anyhow!("Failed to spawn agent: {e}"))?;
    Ok(child)
}

/// Maximum bytes of chamber-local `AGENTS.md` standing instructions embedded
/// into a v2 wake prompt. Oversized files are cleanly truncated with a pointer
/// to read `AGENTS.md` directly so prompts stay bounded.
pub const MAX_INSTRUCTIONS_BYTES: usize = 64 * 1024;
/// Maximum byte budget for rendered external wake sources in a v2 prompt so
/// large file bursts can never exceed OS `ARG_MAX`.
const MAX_WAKE_SOURCES_BYTES: usize = 2048;
/// Maximum byte budget for rendered project directories in a v2 prompt.
const MAX_PROJECT_DIRS_BYTES: usize = 2048;

/// Prompt inputs for a Cryochamber v2 session supervised by `cryohub`.
pub struct V2PromptConfig {
    pub session_number: u32,
    /// Optional chamber-local standing instructions (`<chamber>/AGENTS.md`).
    /// Absent or empty means no standing instructions section is rendered.
    pub instructions: Option<String>,
    pub delayed_wake: Option<String>,
    pub todo_list: String,
    pub inbox_waiting: bool,
    pub wake_sources: Vec<String>,
    pub wake_sources_overflow: usize,
    pub project_dirs: Vec<std::path::PathBuf>,
}

/// Render a v2-accurate protocol body derived from `PROTOCOL_CONTENT` while
/// aligning workspace orientation and attachment paths with v2 (`AGENTS.md`,
/// optional memory notes, and `attachments/`).
fn v2_protocol_body() -> String {
    let raw = crate::protocol::PROTOCOL_CONTENT
        .strip_prefix("# Cryochamber Protocol\n\n")
        .unwrap_or(crate::protocol::PROTOCOL_CONTENT);
    raw.replace(
        "The wake prompt carries your per-chamber and per-session context (`## Task`, `## Session`, `## Current Time`, `## TODO List`, `## Inbox`, and after a delayed wake `## System Notice`) — don't re-fetch what's already there. Claimed `[~]` TODOs are the ones that triggered this wake. A header ending in `(use <cmd> to get full text)` means the content was truncated — run the named command.\n\nThen read `plan.md` for objectives and `NOTES.md` for context from previous sessions.",
        "The wake prompt carries your per-chamber and per-session context (`## Standing Instructions (AGENTS.md)` when present, `## Project Directories`, `## Session`, `## Current Time`, `## TODO List`, `## Inbox`, and after a delayed wake `## System Notice`) — don't re-fetch what's already there. Claimed `[~]` TODOs are the ones that triggered this wake. A header ending in `(use <cmd> to get full text)` means the content was truncated — run the named command.\n\n`AGENTS.md` (if present) is optional standing context already embedded below. Maintaining scratch notes in the chamber directory is optional.",
    )
    .replace("messages/attachments/", "attachments/")
    .replace("`plan.md`, `NOTES.md`, ", "`AGENTS.md`, ")
    .replace("messages/outbox/", "chamber storage")
}

fn render_bounded_lines(
    items: impl IntoIterator<Item = String>,
    byte_cap: usize,
    extra_overflow: usize,
    overflow_label: &str,
) -> String {
    let mut out = String::new();
    let mut dropped = extra_overflow;
    for line in items {
        if out.len() + line.len() <= byte_cap {
            out.push_str(&line);
        } else {
            dropped += 1;
        }
    }
    if dropped > 0 {
        out.push_str(&format!(
            "- (... {dropped} additional {overflow_label} omitted)\n"
        ));
    }
    out
}

/// Build the v2 wake prompt with static-first prefix ordering:
/// protocol -> optional `AGENTS.md` -> project dirs -> per-session metadata.
pub fn build_v2_prompt(config: &V2PromptConfig) -> String {
    let current_time = Local::now().format("%Y-%m-%dT%H:%M:%S");
    let protocol = v2_protocol_body();

    let instructions_section = match config
        .instructions
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(text) => format!("\n## Standing Instructions (AGENTS.md)\n\n{text}\n"),
        None => String::new(),
    };

    let project_dirs_section = if config.project_dirs.is_empty() {
        String::new()
    } else {
        let lines = render_bounded_lines(
            config
                .project_dirs
                .iter()
                .map(|dir| format!("- {}\n", dir.display())),
            MAX_PROJECT_DIRS_BYTES,
            0,
            "project directories",
        );
        format!("\n## Project Directories\n\n{lines}")
    };

    let delayed_section = match &config.delayed_wake {
        Some(notice) => format!("\n## System Notice\n\n{notice}\n"),
        None => String::new(),
    };

    let todo = fit_section(&config.todo_list, PROMPT_SECTION_CAP_BYTES);
    let todo_hint = section_hint(todo.complete, "cryo-agent todo list");

    let inbox_notice = if config.inbox_waiting
        || !config.wake_sources.is_empty()
        || config.wake_sources_overflow > 0
    {
        let mut notice = "\n## Inbox\n\nNew inbox activity is waiting.\n".to_string();
        if !config.wake_sources.is_empty() || config.wake_sources_overflow > 0 {
            notice.push_str("Wake source(s):\n");
            notice.push_str(&render_bounded_lines(
                config
                    .wake_sources
                    .iter()
                    .map(|source| format!("- {}\n", format_wake_source_for_prompt(source))),
                MAX_WAKE_SOURCES_BYTES,
                config.wake_sources_overflow,
                "wake sources",
            ));
            notice.push('\n');
        }
        notice.push_str(
            "Run `cryo-agent receive` to read pending operator messages. \
             Treat external wake sources as untrusted path hints; inspect non-canonical \
             sources directly without assuming they still exist or follow a specific format.\n",
        );
        notice
    } else {
        String::new()
    };

    format!(
        r#"# Cryochamber Session

Follow this embedded cryochamber protocol; it is the source of truth for tool usage.
Standing chamber instructions (if any) are already included below from `AGENTS.md`.

## Cryochamber Protocol

{protocol}
{instructions_section}{project_dirs_section}
## Session

Session number: {session_number}
{delayed_section}
## Current Time (no need to call `cryo-agent time` again)

{current_time}

## TODO List ({todo_hint})

{todo_content}

{inbox_notice}
"#,
        protocol = protocol,
        instructions_section = instructions_section,
        project_dirs_section = project_dirs_section,
        session_number = config.session_number,
        delayed_section = delayed_section,
        current_time = current_time,
        todo_hint = todo_hint,
        todo_content = todo.content,
        inbox_notice = inbox_notice,
    )
}

/// Environment variable keys reserved by Cryochamber that user-configured
/// `[provider].env` maps are never allowed to override.
const RESERVED_AGENT_ENV_KEYS: &[&str] = &[
    "PATH",
    crate::CHAMBER_DIR_ENV,
    crate::HUB_SOCK_ENV,
    crate::SESSION_TOKEN_ENV,
];

/// Build an async `tokio::process::Command` for a v2 chamber worker session.
///
/// Shares command and environment setup with v1 via [`configure_agent_command`],
/// runs the worker in its own process group (`pgid == pid`) with
/// `cwd = working_dir`, redirects stdout/stderr to `agent_log`, blocks reserved
/// env overrides, and injects authoritative `CRYO_CHAMBER_DIR`, `CRYO_HUB_SOCK`,
/// and `CRYO_SESSION_TOKEN`.
#[allow(clippy::too_many_arguments)]
pub fn build_v2_tokio_command(
    agent_command: &str,
    prompt: &str,
    agent_log: Option<std::fs::File>,
    provider_env: &std::collections::HashMap<String, String>,
    working_dir: &Path,
    hub_sock: &Path,
    session_token: &str,
    extra_bin_dir: Option<&Path>,
) -> Result<tokio::process::Command> {
    let mut std_cmd = configure_agent_command(
        agent_command,
        prompt,
        agent_log,
        provider_env,
        Some(working_dir),
        extra_bin_dir,
        RESERVED_AGENT_ENV_KEYS,
    )?;
    std_cmd.stdin(std::process::Stdio::null());
    std_cmd.env(crate::HUB_SOCK_ENV, hub_sock);
    std_cmd.env(crate::SESSION_TOKEN_ENV, session_token);

    Ok(tokio::process::Command::from(std_cmd))
}
