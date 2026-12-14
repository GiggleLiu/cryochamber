//! Pure daemon diagnostic, backoff, fallback, and session-exit decision helpers.

use std::time::Duration;

use super::inbox::SessionInboxState;
use super::SessionLoopOutcome;

/// Backoff cap (minutes) when unread inbox messages remain after repeated
/// unsuccessful sessions, so stranded mail always retries without busy-looping.
const INBOX_RETRY_CAP_MINUTES: i64 = 60;

/// Compute bounded exponential retry delay for unread inbox messages left
/// behind after a failed session: 1m, 2m, 4m, 8m, 16m, 32m, capped at 60m.
pub(super) fn inbox_retry_delay_minutes(consecutive_failures: u32) -> i64 {
    let shift = consecutive_failures.saturating_sub(1).min(6);
    (1_i64 << shift).min(INBOX_RETRY_CAP_MINUTES)
}

/// Non-disclosing pointer appended to crash fallback messages. Raw agent
/// stdout/stderr stays in the owner-only `cryo-agent.log` so invite holders
/// and external sync bridges never receive unsanitized diagnostics or secrets.
pub(super) fn crash_diagnostic_reference(session_number: u32) -> String {
    if session_number > 0 {
        format!(
            "\n\nDiagnostics for session #{session_number} are in the owner log (`cryo-agent.log`)."
        )
    } else {
        "\n\nDiagnostics are in the owner log (`cryo-agent.log`).".to_string()
    }
}

pub(super) fn daemon_unanswered_reply_text(clean_hibernate: bool) -> &'static str {
    if clean_hibernate {
        "(daemon: agent hibernated without replying)"
    } else {
        "(daemon: agent crashed before replying)"
    }
}

pub(super) fn daemon_missing_outbound_text(clean_hibernate: bool) -> &'static str {
    if clean_hibernate {
        "(daemon: agent hibernated without sending anything)"
    } else {
        "(daemon: agent crashed before sending)"
    }
}

pub(super) fn session_has_retry_blocking_side_effects(inbox_state: &SessionInboxState) -> bool {
    inbox_state.has_claimed_batch() || inbox_state.has_agent_outbound_message()
}

/// Retry transient agent-runner failures before surfacing a final daemon
/// fallback. The count is retries after the initial attempt.
pub(super) const MAX_AGENT_RETRIES: usize = 10;

pub(super) fn agent_retry_backoff(retry_number: usize) -> Duration {
    debug_assert!(retry_number >= 1);
    Duration::from_secs(1_u64 << retry_number.saturating_sub(1).min(63))
}

pub(super) fn ipc_protocol_response(protocol_version: u32) -> crate::socket::Response {
    let daemon_version = crate::socket::IPC_PROTOCOL_VERSION;
    if protocol_version == daemon_version {
        return crate::socket::Response {
            ok: true,
            message: format!("IPC protocol {daemon_version}"),
        };
    }

    crate::socket::Response {
        ok: false,
        message: format!(
            "IPC protocol mismatch: daemon uses {daemon_version}, client uses {protocol_version}. \
             Run `cryo restart` after installing matching `cryo` and `cryo-agent` binaries."
        ),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SessionInterruption {
    Shutdown,
    Timeout,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct InterruptedSessionDecision {
    pub(super) outcome: SessionLoopOutcome,
    pub(super) finish_reason: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ChildExitDecision {
    pub(super) outcome: SessionLoopOutcome,
    pub(super) finish_reason: &'static str,
    pub(super) quick_exit: bool,
    pub(super) retryable: bool,
}

pub(super) fn resolve_interrupted_session(
    interruption: SessionInterruption,
    hibernate_outcome: Option<SessionLoopOutcome>,
) -> InterruptedSessionDecision {
    match (interruption, hibernate_outcome) {
        (SessionInterruption::Shutdown, Some(outcome)) => InterruptedSessionDecision {
            outcome,
            finish_reason: "daemon shutdown — using agent's hibernate outcome",
        },
        (SessionInterruption::Timeout, Some(outcome)) => InterruptedSessionDecision {
            outcome,
            finish_reason: "session timeout — using agent's hibernate outcome",
        },
        (SessionInterruption::Shutdown, None) => InterruptedSessionDecision {
            outcome: SessionLoopOutcome::ValidationFailed {
                quick_exit: false,
                retryable: false,
            },
            finish_reason: "daemon shutdown — agent terminated",
        },
        (SessionInterruption::Timeout, None) => InterruptedSessionDecision {
            outcome: SessionLoopOutcome::ValidationFailed {
                quick_exit: false,
                retryable: false,
            },
            finish_reason: "session timeout — agent killed",
        },
    }
}

const QUICK_EXIT_THRESHOLD: Duration = Duration::from_secs(5);

pub(super) fn resolve_child_exit(
    hibernate_outcome: Option<SessionLoopOutcome>,
    elapsed: Duration,
    exit_code: Option<i32>,
) -> ChildExitDecision {
    if let Some(outcome) = hibernate_outcome {
        return ChildExitDecision {
            outcome,
            finish_reason: "session complete",
            quick_exit: false,
            retryable: false,
        };
    }

    let quick_exit = elapsed < QUICK_EXIT_THRESHOLD;
    let retryable = exit_code.is_some_and(|code| code != 0) || quick_exit;
    ChildExitDecision {
        outcome: SessionLoopOutcome::ValidationFailed {
            quick_exit,
            retryable,
        },
        finish_reason: "agent exited without hibernate",
        quick_exit,
        retryable,
    }
}

pub(super) const PREVIOUS_SESSION_CRASH_NOTICE: &str =
    "PREVIOUS SESSION CRASHED: The agent exited without calling \
     `cryo-agent hibernate`. Any inbox messages the previous session \
     received were already archived when they were read. Check \
     `messages/inbox/archive/` if you need to inspect them, then send \
     a human-visible response via \
     `cryo-agent send` if the user is still waiting for a response. \
     Any TODO that triggered the crashed wake has been re-queued \
     with an `(attempt k)` suffix and an exponential delay.";

pub(super) fn session_prompt_notice(
    delayed_wake: Option<&str>,
    previous_session_crashed: bool,
) -> Option<String> {
    match (delayed_wake, previous_session_crashed) {
        (Some(delayed), true) => Some(format!("{delayed}\n\n{PREVIOUS_SESSION_CRASH_NOTICE}")),
        (Some(delayed), false) => Some(delayed.to_string()),
        (None, true) => Some(PREVIOUS_SESSION_CRASH_NOTICE.to_string()),
        (None, false) => None,
    }
}
