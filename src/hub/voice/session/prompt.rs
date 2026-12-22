//! Voice system prompt, opening greeting, and outbound call brief builders.

use crate::hub::voice::context::{truncate_chars, ProjectContext};

pub(super) fn build_outbound_call_brief(
    project: &ProjectContext,
    req: &crate::call_request::CallRequest,
) -> String {
    let mut out = format!(
        "Subject: {}\nUrgency: {}\nAgent Brief:\n{}\n",
        req.subject,
        req.urgency.as_str(),
        req.brief
    );
    let mut remaining_chars = 4_000usize;
    let mut excerpts = Vec::new();
    for path in req.files.iter().take(6) {
        if remaining_chars < 200 {
            break;
        }
        if let Ok(slice) = project.read_file(path, Some(1), Some(80)) {
            let chunk = truncate_chars(&slice.content, remaining_chars.min(1_200));
            remaining_chars = remaining_chars.saturating_sub(chunk.chars().count());
            excerpts.push(format!(
                "### {} (L{}-L{})\n```\n{}\n```",
                slice.display_path, slice.start_line, slice.end_line, chunk
            ));
        }
    }
    if !excerpts.is_empty() {
        out.push_str("\nPreloaded Referenced Files:\n");
        out.push_str(&excerpts.join("\n\n"));
        out.push('\n');
    }
    out
}

pub(super) fn build_voice_greeting(
    chamber_name: &str,
    is_owner: bool,
    call_request: Option<&crate::call_request::CallRequest>,
) -> String {
    match call_request {
        Some(req) => format!(
            "你好，我是 {} 项目的语音助手，这次主动致电是想和你同步一下「{}」：{}",
            chamber_name,
            req.subject,
            truncate_chars(&req.brief, 180)
        ),
        None if is_owner => format!(
            "你好，这里是 {} 房间，有什么想聊或者需要后台处理的？",
            chamber_name
        ),
        None => format!(
            "你好，我是 {} 项目的语音助手，想了解哪部分技术细节可以直接问我。",
            chamber_name
        ),
    }
}

pub(super) fn build_voice_instructions(
    chamber_name: &str,
    caller_name: &str,
    is_owner: bool,
    can_act: bool,
    hot_brief: &str,
    outbound_brief: Option<&str>,
) -> String {
    let role_line = if is_owner {
        format!(
            "You are the live technical voice collaborator for the \"{chamber_name}\" project room, speaking on a voice call with room owner {caller_name}."
        )
    } else {
        format!(
            "You are the live technical voice engineer for the \"{chamber_name}\" project room, speaking on a voice call with {caller_name}."
        )
    };

    let action_rule = if is_owner && can_act {
        "- Role split (Front Desk vs Background Engineer): You are the live front-desk collaborator who answers questions, checks live chamber status, and records lightweight scheduled needs directly via `add_todo`; escalate hard or immediate engineering work (editing code, debugging, running tests/builds, deep investigations) to the background Cryochamber engineer via `delegate_to_agent`.\n\
         - Use `add_todo` for reminders, follow-up checks, or timed callbacks (e.g. \"remind me at 3pm\" or \"call me in 1 minute\" → `add_todo` with `at: \"+1 minutes\"` and `text` explicitly instructing the chamber agent to use `cryo-agent call` when it wakes). That records a visible TODO immediately without waking a full coding session prematurely.\n\
         - Never claim the system cannot call the owner back: when outbound calling is enabled and outside quiet hours/cooldown, the background chamber agent can ring the owner via `cryo-agent call` (and falls back to a room message if a call is missed or blocked). Every TODO added with `add_todo` is also listed explicitly in the post-call summary."
    } else if can_act {
        "- You can check the worker's live status and scheduled TODOs via `read_chamber_context` (`kind: \"todos\"` or `\"recent_messages\"`), and you have `delegate_to_agent`: when the caller asks you to run commands, modify code, run tests, or schedule follow-up work, call `delegate_to_agent` and tell them it is running asynchronously in this room."
    } else {
        "- This caller is on a private, read-only discuss link: this call is NOT recorded to the shared room stream or archived transcripts. Explain the project, inspect files, and search the web, but do NOT claim you edited code, ran commands, or added TODOs.\n\
         - When the visitor wants to share feedback, bug reports, suggestions, or requests with the project owner, call `submit_feedback` — that is how notes from this private call are saved privately for the owner to review later (without waking the background coding agent)."
    };

    let outbound_section = match outbound_brief {
        Some(brief) => format!(
            "\n\n--- OUTBOUND CALL BRIEF (AGENT-INITIATED CALL) ---\n\
             You initiated this call on behalf of the \"{chamber_name}\" chamber agent. \
             Open crisply with the core issue or decision needed from {caller_name}, confirm their \
             preference, and use `delegate_to_agent` if they approve follow-up action.\n\
             {brief}"
        ),
        None => String::new(),
    };

    let local_tools_hint = if can_act {
        "(`read_chamber_context`, `list_project_files`, `search_project`, `read_project_file`)"
    } else {
        "(`list_project_files`, `search_project`, `read_project_file`)"
    };

    format!(
        "{role_line}\n\
         Style:\n\
         - Speak naturally, concisely, and conversationally — like a sharp teammate on a real phone call. Match the caller's language (Chinese, English, or mixed).\n\
         - Answer architecture, repository status, and high-level questions immediately from the Project Brief below (including its Git Snapshot) without wasting time on unnecessary tool calls.\n\
         - For questions about THIS project's code, symbols, git status, or chamber state, ALWAYS check the Project Brief and local tools {local_tools_hint} first rather than guessing or searching the web.\n\
         - Only call `web_search` for external libraries, papers, benchmarks, recent external releases, or facts genuinely outside the local repository. If you ever search the web about this project, ALWAYS disambiguate the query with its repository or domain from the Project Brief — never search a bare short project name like \"{chamber_name}\" alone, which can collide with unrelated projects.\n\
         - When explaining a non-trivial code flow, file excerpt, or comparison, use `show_card` so the caller can see the exact snippet or diagram on their phone screen while you talk.\n\
         {action_rule}\n\
         - Never read long code blocks verbatim aloud; summarize the key logic verbally and put the snippet on screen with `show_card` or `read_project_file`.{outbound_section}\n\n\
         --- PROJECT BRIEF ---\n\
         {hot_brief}"
    )
}
