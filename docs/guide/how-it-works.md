# How it works

A five-minute mental model of Cryochamber's files, daemon loop, guarantees, and two-agent voice architecture.

## Why not cron?

Cron wakes on a fixed schedule whether or not anything changed. Cryochamber hands scheduling to the agent:

- **No wasted tokens.** A chamber sleeps until a scheduled TODO comes due or a message arrives in its inbox.
- **Adaptive cadence.** The agent adjusts its own wake schedule to the situation — every 15 minutes during an active benchmark or PR review, once a week while waiting on external feedback.
- **Escalation when it matters.** When a blocking decision cannot wait, the agent can ring you directly with `cryo-agent call`.

## A chamber is a directory

Every chamber is a plain directory on disk. `cryo init` creates:

- **`plan.md`** — the operator's brief (goal, tasks, constraints). Read by the agent at the start of every session; editable anytime from disk or **⋯ → Workspace → Plan**.
- **`NOTES.md`** — the agent's working memory across sessions. Read and written directly by the agent; shown read-only in the Console so human edits never clobber agent state.
- **`cryo.toml`** — chamber configuration: `agent` command, `max_session_duration`, `watch_dirs`, linked `project_dirs`, and optional `[provider]` environment variables.

At runtime, the daemon maintains state alongside them: `timer.json` (PID and session counter), `todo.json` (scheduled wakes), `cryo.log` (structured events), `cryo-agent.log` (raw runner output), `messages/inbox/` and `messages/outbox/`, and `.cryo/cryo.sock` (agent IPC socket).

## The session loop

```text
daemon wakes agent            ← earliest pending TODO due, or watch_dirs / inbox event
        │
        ▼
agent reads plan.md + NOTES.md
        │
        ▼
runs tools, code, analysis
        │
        ▼
cryo-agent send "..."         ← visible message in the room stream (never silent)
        │
        ▼
cryo-agent todo add ... --at  ← declares the next wake time
        │
        ▼
cryo-agent hibernate          ← optional reply window (--linger), then daemon sleeps
        │
        └────────────────── next trigger ──────────────────┘
```

1. **Demand-driven wakes.** The daemon wakes an agent on startup, when a pending TODO reaches its `--at` timestamp, or when a file lands in `watch_dirs` (default `["messages/inbox"]`). If a scheduled timer fires with no due TODO and an empty inbox, no session is spawned.
2. **Structured IPC (`cryo-agent`).** The spawned agent communicates with the daemon through `cryo-agent` commands over `.cryo/cryo.sock` (`receive`, `dialog`, `send`, `todo`, `call`, `hibernate`). Raw stdout/stderr goes to `cryo-agent.log` for diagnostics.
3. **Reply window (`--linger`).** When the agent calls `cryo-agent hibernate`, it passes an optional `--linger <seconds>` hint (default `300`, `0` sleeps immediately). If you reply while the window is open, the same running session handles the follow-up immediately; otherwise the daemon sleeps until the next TODO or inbox message.

## Four daemon guarantees

1. **Every wake produces a visible message.** If an agent exits without calling `cryo-agent send`, the daemon posts a `from: cryochamber` fallback summary so a session is never silent.
2. **Every inbox message is answered.** Even if the agent crashes mid-session, the daemon posts a fallback reply or interruption notice. Clean `hibernate` is refused while unread inbox mail exists.
3. **Every TODO is honoured.** If a session crashes after claiming a due TODO, the daemon marks the original attempt done and schedules a new `(attempt k)` retry TODO with exponential backoff (`2^k` minutes, capped at 1 day).
4. **Claims are terminal.** Claimed inbox messages are archived immediately into `messages/inbox/archive/` and never silently replayed; if a hard stop interrupted external side effects, startup writes an interruption notice so you decide whether to resend.

## Two-agent architecture: front desk vs. engineer

When Voice Rooms are enabled, each chamber separates **low-latency conversation** from **heavy engineering execution**:

```text
  You (phone / macOS / web)
         │
         ├── Live voice call ──▶ Voice Assistant (front desk)
         │                         • Strictly read-only access to attached codebase(s)
         │                         • Owner-only plan / NOTES.md / TODOs / Git snapshot
         │                         • Web search & visual cards (code, diffs, tables)
         │                         • add_todo (owner) & delegate_to_agent
         │                         • Posts Call Summary + New TODOs on hang-up
         │                                       │
         │                                 delegates work
         │                                       ▼
         └── Text stream ──────▶ Chamber Agent (engineer)
                                   • Full coding / shell / build / cluster access
                                   • Works asynchronously across sessions
                                   • Reports results to the room stream
                                   • Rings you via `cryo-agent call` when blocked
```

- **Why split the roles?** A realtime voice model is fast and conversational, but should not run arbitrary shell commands mid-sentence. Giving it read-only visibility plus `add_todo` and `delegate_to_agent` lets you discuss results naturally while walking, queue concrete tasks, and let the full coding agent execute safely in the background.
- **Shared memory:** Finished Owner and Collaborator voice calls write a **Call Summary** (with newly created TODOs listed explicitly) back into the room stream, so both you and the chamber agent see the exact outcome on the next session. Discuss-only visitor calls stay private and unrecorded unless the visitor explicitly leaves feedback.

## Workspace & controls

Inside any chamber, **⋯ Chamber controls** (owner-only) gives you lifecycle actions (**Start**, **Stop**, **Restart**, **Archive**, **Delete**) plus two views:

- **Workspace** — unified five-tab page: **Plan** (editable `plan.md`), **Notes** (read-only `NOTES.md`), **Todos** (pending, active, completed), **Feedback** (visitor suggestions with one-click promote to TODO or dismiss), and **Log** (session count, last summary, daily digests, live log tail).
- **Settings** — switch the chamber's **Agent** runner (takes effect on next restart) and inspect linked **Project folders** (`project_dirs`, read-only).
