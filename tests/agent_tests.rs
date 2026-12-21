// tests/agent_tests.rs
use cryochamber::agent::{build_prompt, AgentConfig};

#[test]
fn test_build_prompt_first_session() {
    let config = AgentConfig {
        session_number: 1,
        task: "Start the PR review plan".to_string(),
        delayed_wake: None,
        todo_list: "No todos.".to_string(),
        inbox_waiting: false,
        inbox_sources: vec![],
        project_dirs: vec![],
    };
    let prompt = build_prompt(&config);
    assert!(prompt.contains("Session number: 1"));
    assert!(prompt.contains("Start the PR review plan"));
    assert!(prompt.contains("plan.md"));
    assert!(prompt.contains("cryo-agent hibernate"));
    assert!(prompt.contains("cryo-agent send"));
    assert!(prompt.contains("NOTES.md"));
    assert!(!prompt.contains("CLAUDE.md"));
    assert!(!prompt.contains("AGENTS.md"));
}

#[test]
fn test_build_prompt_renders_session_and_todos() {
    let config = AgentConfig {
        session_number: 3,
        task: "Follow up on PRs".to_string(),
        delayed_wake: None,
        todo_list: "1. [#a1b2] Review PR #47".to_string(),
        inbox_waiting: false,
        inbox_sources: vec![],
        project_dirs: vec![],
    };
    let prompt = build_prompt(&config);
    assert!(prompt.contains("Session number: 3"));
    assert!(prompt.contains("Follow up on PRs"));
    assert!(prompt.contains("Review PR #47"));
}

#[test]
fn test_build_prompt_includes_embedded_protocol() {
    let config = AgentConfig {
        session_number: 1,
        task: "Do the thing".to_string(),
        delayed_wake: None,
        todo_list: "No todos.".to_string(),
        inbox_waiting: false,
        inbox_sources: vec![],
        project_dirs: vec![],
    };
    let prompt = build_prompt(&config);
    assert!(prompt.contains("## Cryochamber Protocol"));
    assert!(prompt.contains("cryo-agent hibernate"));
    assert!(prompt.contains("cryo-agent send"));
    assert!(prompt.contains("NOTES.md"));
    assert!(!prompt.contains("CLAUDE.md"));
    assert!(!prompt.contains("AGENTS.md"));
}

#[test]
fn test_build_prompt_section_hints_when_complete() {
    let config = AgentConfig {
        session_number: 1,
        task: "Work".to_string(),
        delayed_wake: None,
        todo_list: "1. [#a] short item".to_string(),
        inbox_waiting: false,
        inbox_sources: vec![],
        project_dirs: vec![],
    };
    let prompt = build_prompt(&config);
    assert!(prompt.contains("## Current Time (no need to call `cryo-agent time` again)"));
    assert!(prompt.contains("## TODO List (no need to call `cryo-agent todo list` again)"));
    assert!(!prompt.contains("\n## Inbox\n\n"));
    assert!(!prompt.contains("(output of"));
}

#[test]
fn test_build_prompt_todo_hint_flips_on_overflow() {
    let long_list = "1. task with a reasonable description\n".repeat(200); // ~7.6 KB
    let config = AgentConfig {
        session_number: 1,
        task: "Work".to_string(),
        delayed_wake: None,
        todo_list: long_list,
        inbox_waiting: false,
        inbox_sources: vec![],
        project_dirs: vec![],
    };
    let prompt = build_prompt(&config);
    assert!(prompt.contains("## TODO List (use `cryo-agent todo list` to get full text)"));
    // Over-cap content is omitted entirely.
    assert!(!prompt.contains("1. task with a reasonable description"));
}

#[test]
fn test_build_prompt_preserves_short_todo_list() {
    let config = AgentConfig {
        session_number: 1,
        task: "Work".to_string(),
        delayed_wake: None,
        todo_list: "1. [#a] short item".to_string(),
        inbox_waiting: false,
        inbox_sources: vec![],
        project_dirs: vec![],
    };
    let prompt = build_prompt(&config);
    assert!(prompt.contains("1. [#a] short item"));
}

#[test]
fn test_fit_section_under_cap_is_complete() {
    let s = cryochamber::agent::fit_section("short", 2048);
    assert!(s.complete);
    assert_eq!(s.content, "short");
}

#[test]
fn test_fit_section_over_cap_is_empty_and_incomplete() {
    let big = "x".repeat(5_000);
    let s = cryochamber::agent::fit_section(&big, 2048);
    assert!(!s.complete);
    assert!(s.content.is_empty());
}

#[test]
fn test_build_prompt_inbox_section_shows_no_messages_when_empty() {
    let config = AgentConfig {
        session_number: 1,
        task: "Work".to_string(),
        delayed_wake: None,
        todo_list: "No todos.".to_string(),
        inbox_waiting: false,
        inbox_sources: vec![],
        project_dirs: vec![],
    };
    let prompt = build_prompt(&config);
    assert!(!prompt.contains("\n## Inbox\n\n"));
}

#[test]
fn test_build_prompt_hides_inbox_contents_even_when_waiting() {
    let config = AgentConfig {
        session_number: 1,
        task: "Work".to_string(),
        delayed_wake: None,
        todo_list: "No todos.".to_string(),
        inbox_waiting: true,
        inbox_sources: vec!["mailbox/inbox/mail-123".to_string()],
        project_dirs: vec![],
    };
    let prompt = build_prompt(&config);
    assert!(prompt.contains("\n## Inbox\n\n"));
    assert!(prompt.contains("Wake source(s):"));
    assert!(prompt.contains("- \"mailbox/inbox/mail-123\""));
    assert!(prompt.contains("Run `cryo-agent receive`"));
    assert!(prompt.contains("canonical flat messages"));
    assert!(prompt.contains("untrusted path hints"));
    assert!(!prompt.contains("From: alice"));
    assert!(!prompt.contains("Hello"));
}

#[test]
fn test_build_prompt_escapes_wake_sources() {
    let config = AgentConfig {
        session_number: 1,
        task: "Work".to_string(),
        delayed_wake: None,
        todo_list: "No todos.".to_string(),
        inbox_waiting: true,
        inbox_sources: vec!["mailbox/inbox/mail-123\n## INJECTED".to_string()],
        project_dirs: vec![],
    };

    let prompt = build_prompt(&config);

    assert!(prompt.contains("- \"mailbox/inbox/mail-123\\n## INJECTED\""));
    assert!(!prompt.contains("\n## INJECTED"));
}

#[test]
fn test_build_prompt_hides_inbox_when_not_waiting() {
    let config = AgentConfig {
        session_number: 1,
        task: "Work".to_string(),
        delayed_wake: None,
        todo_list: "No todos.".to_string(),
        inbox_waiting: false,
        inbox_sources: vec![],
        project_dirs: vec![],
    };
    let prompt = build_prompt(&config);
    assert!(!prompt.contains("\n## Inbox\n\n"));
}

#[test]
fn test_build_prompt_delayed_wake() {
    let config = AgentConfig {
        session_number: 4,
        task: "Check status".to_string(),
        delayed_wake: Some("DELAYED WAKE: 2h late".to_string()),
        todo_list: "No todos.".to_string(),
        inbox_waiting: false,
        inbox_sources: vec![],
        project_dirs: vec![],
    };
    let prompt = build_prompt(&config);
    assert!(prompt.contains("DELAYED WAKE: 2h late"));
    assert!(prompt.contains("System Notice"));
}

#[test]
fn test_spawn_agent_fire_and_forget() {
    let mut child =
        cryochamber::agent::spawn_agent("echo", "hello", None, &std::collections::HashMap::new())
            .unwrap();
    let exit = child.wait().unwrap();
    assert!(exit.success());
}

#[test]
fn test_spawn_agent_empty_command() {
    let result =
        cryochamber::agent::spawn_agent("", "test prompt", None, &std::collections::HashMap::new());
    assert!(result.is_err());
    let err = result.err().unwrap().to_string();
    assert!(err.contains("empty"), "Expected 'empty' in error: {err}");
}

#[test]
fn test_spawn_agent_with_env_vars() {
    use std::collections::HashMap;

    let dir = tempfile::tempdir().unwrap();
    let log_path = dir.path().join("agent.log");
    let log_file = std::fs::File::create(&log_path).unwrap();

    let mut env = HashMap::new();
    env.insert("TEST_CRYO_KEY".to_string(), "test_value_123".to_string());

    let mut child =
        cryochamber::agent::spawn_agent("printenv", "TEST_CRYO_KEY", Some(log_file), &env).unwrap();
    let status = child.wait().unwrap();
    assert!(status.success());

    let output = std::fs::read_to_string(&log_path).unwrap();
    assert!(
        output.contains("test_value_123"),
        "Expected env var in output: {output}"
    );
}

#[test]
fn test_spawn_agent_with_empty_env_vars() {
    use std::collections::HashMap;
    let env = HashMap::new();

    let child = cryochamber::agent::spawn_agent("echo", "hello", None, &env);
    assert!(child.is_ok());
    let mut child = child.unwrap();
    let _ = child.wait();
}

#[test]
fn test_spawn_agent_in_dir_sets_working_directory() {
    let dir = tempfile::tempdir().unwrap();
    let log_path = dir.path().join("agent.log");
    let log_file = std::fs::File::create(&log_path).unwrap();
    let env = std::collections::HashMap::new();

    let mut child = cryochamber::agent::spawn_agent_in_dir(
        "sh -c 'pwd'",
        "ignored",
        Some(log_file),
        &env,
        dir.path(),
    )
    .unwrap();
    let status = child.wait().unwrap();
    assert!(status.success());

    let output = std::fs::read_to_string(&log_path).unwrap();
    let reported_dir = std::fs::canonicalize(output.trim()).unwrap();
    let expected_dir = std::fs::canonicalize(dir.path()).unwrap();
    assert_eq!(reported_dir, expected_dir);
}

#[test]
fn test_resolve_mock_agent() {
    let cmd = cryochamber::agent::build_command("mock", "test prompt").unwrap();
    let program = format!("{cmd:?}");
    assert!(
        program.contains("cryo-mock"),
        "mock should resolve to cryo-mock: {program}"
    );
}

#[test]
fn test_mock_agent_program() {
    let program = cryochamber::agent::agent_program("mock").unwrap();
    assert_eq!(program, "cryo-mock");
}

#[test]
fn test_build_command_opencode_disables_filewatcher() {
    let cmd = cryochamber::agent::build_command("opencode", "test prompt").unwrap();
    let program = cmd.get_program().to_string_lossy();
    let args: Vec<String> = cmd
        .get_args()
        .map(|arg| arg.to_string_lossy().to_string())
        .collect();
    let env: std::collections::HashMap<String, Option<String>> = cmd
        .get_envs()
        .map(|(key, value)| {
            (
                key.to_string_lossy().to_string(),
                value.map(|v| v.to_string_lossy().to_string()),
            )
        })
        .collect();

    assert_eq!(program, "opencode");
    assert_eq!(args, vec!["run", "test prompt"]);
    assert_eq!(
        env.get("OPENCODE_EXPERIMENTAL_DISABLE_FILEWATCHER"),
        Some(&Some("1".to_string()))
    );
}

#[test]
fn test_spawn_agent_opencode_filewatcher_env_cannot_be_overridden_by_provider_env() {
    use std::collections::HashMap;
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let opencode_path = dir.path().join("opencode");
    std::fs::write(
        &opencode_path,
        "#!/bin/sh\nprintenv OPENCODE_EXPERIMENTAL_DISABLE_FILEWATCHER > opencode-env.txt\n",
    )
    .unwrap();
    let mut permissions = std::fs::metadata(&opencode_path).unwrap().permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&opencode_path, permissions).unwrap();

    let mut provider_env = HashMap::new();
    provider_env.insert(
        "OPENCODE_EXPERIMENTAL_DISABLE_FILEWATCHER".to_string(),
        "0".to_string(),
    );

    let mut child = cryochamber::agent::spawn_agent_in_dir(
        opencode_path.to_str().unwrap(),
        "unused prompt",
        None,
        &provider_env,
        dir.path(),
    )
    .unwrap();
    let status = child.wait().unwrap();
    assert!(status.success());

    let output = std::fs::read_to_string(dir.path().join("opencode-env.txt")).unwrap();
    assert_eq!(output.trim(), "1");
}

#[test]
fn test_build_command_pi_injects_print_flag() {
    let cmd = cryochamber::agent::build_command("pi", "test prompt").unwrap();
    let program = cmd.get_program().to_string_lossy();
    let args: Vec<String> = cmd
        .get_args()
        .map(|arg| arg.to_string_lossy().to_string())
        .collect();

    assert_eq!(program, "pi");
    assert_eq!(args, vec!["-p", "test prompt"]);
}

#[test]
fn test_build_command_pi_print_flag_is_idempotent() {
    let cmd = cryochamber::agent::build_command("pi --name nightly -p", "test prompt").unwrap();
    let args: Vec<String> = cmd
        .get_args()
        .map(|arg| arg.to_string_lossy().to_string())
        .collect();

    assert_eq!(args.iter().filter(|arg| arg.as_str() == "-p").count(), 1);
    assert_eq!(args.last().map(String::as_str), Some("test prompt"));
}

#[test]
fn test_pi_agent_program() {
    let program = cryochamber::agent::agent_program("pi").unwrap();
    assert_eq!(program, "pi");
}

#[test]
fn test_build_command_kimi_injects_prompt_flag() {
    let cmd = cryochamber::agent::build_command("kimi", "test prompt").unwrap();
    let program = cmd.get_program().to_string_lossy();
    let args: Vec<String> = cmd
        .get_args()
        .map(|arg| arg.to_string_lossy().to_string())
        .collect();

    assert_eq!(program, "kimi");
    assert_eq!(args, vec!["-p", "test prompt"]);
}

#[test]
fn test_build_command_kimi_matches_path_basename() {
    let cmd = cryochamber::agent::build_command("/opt/kimi/bin/kimi", "test prompt").unwrap();
    let program = cmd.get_program().to_string_lossy();
    let args: Vec<String> = cmd
        .get_args()
        .map(|arg| arg.to_string_lossy().to_string())
        .collect();

    assert_eq!(program, "/opt/kimi/bin/kimi");
    assert_eq!(args, vec!["-p", "test prompt"]);
}

#[test]
fn test_build_command_kimi_prompt_flag_is_idempotent() {
    let cmd =
        cryochamber::agent::build_command("kimi -m kimi-code/kimi-for-coding -p", "test prompt")
            .unwrap();
    let args: Vec<String> = cmd
        .get_args()
        .map(|arg| arg.to_string_lossy().to_string())
        .collect();

    assert_eq!(args.iter().filter(|arg| arg.as_str() == "-p").count(), 1);
    assert_eq!(args.last().map(String::as_str), Some("test prompt"));
}

#[test]
fn test_build_command_kimi_long_prompt_flag_is_idempotent() {
    let cmd = cryochamber::agent::build_command("kimi --prompt", "test prompt").unwrap();
    let args: Vec<String> = cmd
        .get_args()
        .map(|arg| arg.to_string_lossy().to_string())
        .collect();

    assert!(!args.iter().any(|arg| arg == "-p"));
    assert_eq!(
        args.iter().filter(|arg| arg.as_str() == "--prompt").count(),
        1
    );
    assert_eq!(args.last().map(String::as_str), Some("test prompt"));
}

#[test]
fn test_kimi_agent_program() {
    let program = cryochamber::agent::agent_program("kimi").unwrap();
    assert_eq!(program, "kimi");
}

#[test]
fn test_build_command_agy_injects_headless_flags() {
    let cmd = cryochamber::agent::build_command("agy", "test prompt").unwrap();
    let program = cmd.get_program().to_string_lossy();
    let args: Vec<String> = cmd
        .get_args()
        .map(|arg| arg.to_string_lossy().to_string())
        .collect();

    assert_eq!(program, "agy");
    assert_eq!(
        args,
        vec!["--dangerously-skip-permissions", "-p", "test prompt"]
    );
}

#[test]
fn test_build_command_agy_matches_path_basename() {
    let cmd =
        cryochamber::agent::build_command("/home/user/.local/bin/agy", "test prompt").unwrap();
    let program = cmd.get_program().to_string_lossy();
    let args: Vec<String> = cmd
        .get_args()
        .map(|arg| arg.to_string_lossy().to_string())
        .collect();

    assert_eq!(program, "/home/user/.local/bin/agy");
    assert_eq!(
        args,
        vec!["--dangerously-skip-permissions", "-p", "test prompt"]
    );
}

#[test]
fn test_build_command_agy_respects_explicit_flags() {
    let cmd = cryochamber::agent::build_command("agy --mode auto --print", "test prompt").unwrap();
    let args: Vec<String> = cmd
        .get_args()
        .map(|arg| arg.to_string_lossy().to_string())
        .collect();

    assert!(!args
        .iter()
        .any(|arg| arg == "--dangerously-skip-permissions"));
    assert!(!args.iter().any(|arg| arg == "-p"));
    assert_eq!(args, vec!["--mode", "auto", "--print", "test prompt"]);
}

#[test]
fn test_build_command_agy_respects_value_bearing_permission_flags() {
    let cmd = cryochamber::agent::build_command(
        "agy --dangerously-skip-permissions=false",
        "test prompt",
    )
    .unwrap();
    let args: Vec<String> = cmd
        .get_args()
        .map(|arg| arg.to_string_lossy().to_string())
        .collect();
    assert_eq!(
        args,
        vec!["--dangerously-skip-permissions=false", "-p", "test prompt"]
    );

    let cmd = cryochamber::agent::build_command("agy --sandbox=true", "test prompt").unwrap();
    let args: Vec<String> = cmd
        .get_args()
        .map(|arg| arg.to_string_lossy().to_string())
        .collect();
    assert_eq!(args, vec!["--sandbox=true", "-p", "test prompt"]);
}

#[test]
fn test_agy_agent_program() {
    let program = cryochamber::agent::agent_program("agy --effort high").unwrap();
    assert_eq!(program, "agy");
}

#[test]
fn test_build_command_claude_p_flag_is_idempotent() {
    let cmd = cryochamber::agent::build_command("claude -p", "test prompt").unwrap();
    let args: Vec<String> = cmd
        .get_args()
        .map(|arg| arg.to_string_lossy().to_string())
        .collect();

    assert_eq!(args.iter().filter(|arg| arg.as_str() == "-p").count(), 1);
    assert_eq!(args.last().map(String::as_str), Some("test prompt"));
}

/// #48: everything that is byte-stable across wakes (the protocol body and
/// the per-chamber task) must precede all per-session variables, so LLM
/// prefix caches can reuse it. Guard the invariant by asserting the common
/// byte prefix of two maximally-different sessions still spans the protocol
/// and task sections.
#[test]
fn prompt_static_prefix_precedes_all_per_session_variables() {
    let task = "Watch the CI dashboard and report failures.";
    let a = cryochamber::agent::build_prompt(&cryochamber::agent::AgentConfig {
        session_number: 1,
        task: task.to_string(),
        delayed_wake: None,
        todo_list: "No todos.".to_string(),
        inbox_waiting: false,
        inbox_sources: vec![],
        project_dirs: vec![],
    });
    let b = cryochamber::agent::build_prompt(&cryochamber::agent::AgentConfig {
        session_number: 42,
        task: task.to_string(),
        delayed_wake: Some("The machine was suspended.".to_string()),
        todo_list: "1. [ ] check CI (at: 2026-07-09T09:00)".to_string(),
        inbox_waiting: true,
        inbox_sources: vec!["messages/inbox".to_string()],
        project_dirs: vec![],
    });

    let common: usize = a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count();
    let common_str = &a[..common];

    assert!(
        common_str.contains("## Cryochamber Protocol"),
        "protocol heading must be in the shared prefix (common = {common} bytes)"
    );
    assert!(
        common_str.contains(task),
        "the per-chamber task must be in the shared prefix (common = {common} bytes)"
    );
    assert!(
        common >= 4000,
        "shared prefix must span the protocol body, got {common} bytes"
    );
}

#[test]
fn spawn_agent_in_dir_exports_chamber_dir_env() {
    // The agent's shell may run commands from any cwd (opencode does), so the
    // spawned session must carry the chamber location in the environment for
    // cryo-agent to resolve — cwd alone routed real sessions to the wrong
    // chamber's socket.
    let dir = tempfile::tempdir().unwrap();
    let mut child = cryochamber::agent::spawn_agent_in_dir(
        "sh -c \"printenv CRYO_CHAMBER_DIR > probe.txt\"",
        "unused prompt",
        None,
        &Default::default(),
        dir.path(),
    )
    .unwrap();
    child.wait().unwrap();
    let probe = std::fs::read_to_string(dir.path().join("probe.txt")).unwrap();
    assert_eq!(probe.trim(), dir.path().to_string_lossy());
}

#[test]
fn provider_env_cannot_override_chamber_dir() {
    // Provider env comes from user-editable cryo.toml; the chamber identity
    // comes from the daemon. If the provider map could shadow
    // CRYO_CHAMBER_DIR, replies and TODOs would route to another chamber.
    let dir = tempfile::tempdir().unwrap();
    let mut provider_env = std::collections::HashMap::new();
    provider_env.insert(
        "CRYO_CHAMBER_DIR".to_string(),
        "/tmp/other-chamber".to_string(),
    );
    let mut child = cryochamber::agent::spawn_agent_in_dir(
        "sh -c \"printenv CRYO_CHAMBER_DIR > probe.txt\"",
        "unused prompt",
        None,
        &provider_env,
        dir.path(),
    )
    .unwrap();
    child.wait().unwrap();
    let probe = std::fs::read_to_string(dir.path().join("probe.txt")).unwrap();
    assert_eq!(probe.trim(), dir.path().to_string_lossy());
}

#[test]
fn round62_p2_5_provider_env_cannot_override_path() {
    // Provider env maps hold model/API credentials; reserving PATH ensures a
    // chamber's [provider.env] cannot diverge from validated runner resolution
    // or shadow `cryo-agent`.
    let dir = tempfile::tempdir().unwrap();
    let mut provider_env = std::collections::HashMap::new();
    provider_env.insert(
        "PATH".to_string(),
        "/definitely-not-a-real-path".to_string(),
    );
    let mut child = cryochamber::agent::spawn_agent_in_dir(
        "sh -c \"printenv PATH > probe.txt\"",
        "unused prompt",
        None,
        &provider_env,
        dir.path(),
    )
    .unwrap();
    let status = child.wait().unwrap();
    assert!(status.success(), "spawned probe should exit cleanly");
    let probe = std::fs::read_to_string(dir.path().join("probe.txt")).unwrap();
    assert_ne!(
        probe.trim(),
        "/definitely-not-a-real-path",
        "R62-P2-5: provider_env must not override PATH"
    );
    assert!(
        !probe.trim().is_empty(),
        "R62-P2-5: spawned agent must keep non-empty validated PATH"
    );
}
