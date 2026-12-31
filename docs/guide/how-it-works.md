# How it works

A five-minute mental model of Cryochamber's files, daemon loop, guarantees, and two-agent voice architecture.

## Why not cron?

Cron wakes on a fixed schedule whether or not anything changed. Cryochamber hands scheduling to the agent:

- **No wasted tokens.** A chamber sleeps until a scheduled TODO comes due or a message arrives in its inbox.
- **Adaptive cadence.** The agent adjusts its own wake schedule to the situation — every 15 minutes during an active benchmark or PR review, once a week while waiting on external feedback.
- **Escalation when it matters.** When a blocking decision cannot wait, the agent can ring you directly with `cryo-agent call`.

## One global hub, one SQLite database, clean chamber folders

Cryochamber runs a single global `cryohub` process per user (`$CRYO_HOME`, default `~/.cryo`):

- **`~/.cryo/cryohub.db`** — SQLite (WAL) database storing every chamber's config, sessions, messages, TODOs, visitor feedback, call requests, bearer tokens, and Web Push subscriptions in ACID transactions.
- **`~/.cryo/hub.sock`** — single mode-`0600` Unix domain socket serving both session-authenticated worker IPC (`cryo-agent`) and same-UID local CLI commands (`cryohub ch`).
- **`~/.cryo/chambers/<slug>/`** — lean per-chamber workspace holding only real files:
  - **`AGENTS.md`** — optional standing instructions (injected straight into the wake prompt; editable via Dev Chat or directly on disk).
  - **`attachments/`**, **`calls/`**, **`articles/`**, **`.knowledge/`**, and optional cloned **`repo/`**.
  - **`agent.log`** — raw worker stdout/stderr for maintainer diagnostics.

External repositories you link via `--attach` (`project_dirs`) stay completely untouched — Cryochamber never drops runtime files into your Git repos.

## The session loop

```text
hub supervisor wakes agent    ← earliest pending TODO due, inbound message, or watch_dirs
        │
        ▼
prompt carries AGENTS.md + TODO list + inbox notice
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
cryo-agent hibernate          ← optional reply window (--linger), then supervisor sleeps
        │
        └────────────────── next trigger ──────────────────┘
```

1. **Demand-driven wakes.** Each running chamber is a lightweight async task inside `cryohub` that wakes on startup, when a pending TODO reaches its `--at` timestamp, on an inbound message commit, or when an explicitly configured external `watch_dirs` folder changes. No filesystem polling is used for internal state.
2. **Session-scoped IPC (`cryo-agent`).** Every spawned worker receives `CRYO_HUB_SOCK` and a per-session 256-bit `CRYO_SESSION_TOKEN` to invoke `cryo-agent` (`receive`, `dialog`, `send`, `todo`, `call`, `hibernate`). Raw stdout/stderr appends to `agent.log`.
3. **Reply window (`--linger`).** When the agent calls `cryo-agent hibernate`, it passes an optional `--linger <seconds>` hint (default `300`, `0` sleeps immediately). If a reply arrives while parked, the supervisor wakes the same running session instantaneously via an in-process `Notify`.

## Four chamber guarantees

1. **Every wake produces a visible message.** If an agent exits without calling `cryo-agent send`, the supervisor posts a `from: cryochamber` fallback summary so a session is never silent.
2. **Every inbox message is answered.** Even if the agent crashes mid-session, the supervisor commits a fallback reply or interruption notice atomically in SQLite. Clean `hibernate` is refused while unread inbox mail exists.
3. **Every TODO is honoured.** If a session crashes after claiming a due TODO, the supervisor marks the original attempt done and inserts a new `(attempt k)` retry TODO with exponential backoff (`2^k` minutes, capped at 1 day).
4. **Claims are terminal.** Claimed inbox messages are marked consumed immediately in SQLite and never silently replayed; on crash recovery, startup writes an interruption notice so you decide whether to resend.

## Two-agent architecture: front desk vs. engineer

When Voice Rooms are enabled, each chamber separates **low-latency conversation** from **heavy engineering execution**:

```text
  You (phone / macOS / web)
         │
         ├── Live voice call ──▶ Voice Assistant (front desk)
         │                         • Strictly read-only access to attached codebase(s)
         │                         • Owner-only plan / NOTES.md / TODOs / Git snapshot
         │                         • Web search & visual cards (code, diffs, tables)
         │                         • Unified `add_todo` (immediate `"now"` or scheduled `at`)
         │                         • Posts Call Summary + New TODOs on hang-up
         │                                       │
         │                                 queues TODOs
         │                                       ▼
         └── Text stream ──────▶ Chamber Agent (engineer)
                                   • Full coding / shell / build / cluster access
                                   • Works asynchronously across sessions
                                   • Reports results to the room stream
                                   • Rings you via `cryo-agent call` when done or blocked
```

- **Why split the roles?** A realtime voice model is fast and conversational, but should not run arbitrary shell commands mid-sentence. Giving it read-only visibility plus one unified `add_todo` tool (immediate `"now"` wake for deep work, or future `at` for reminders/callbacks) lets you discuss results naturally while walking, queue concrete tasks, and let the full coding agent execute safely in the background and ring you back via `cryo-agent call` when done.
- **Shared memory (and private visitor history):** Finished Owner and Collaborator voice calls automatically write a **Call Summary** (with newly created TODOs listed explicitly) back into the room stream, so both you and the chamber agent see the exact outcome on the next session. Discuss-only visitor calls are saved strictly to that visitor's own private call history (never posted to the shared room stream or visible to others).

## Top status & flat settings

Inside any chamber, dynamic runtime state and static settings live cleanly in two places:

- **Top status header (Owner & Collaborator):** tap the chamber title/status in the header (badged for Owners when visitor feedback is waiting) to view live **State** (`Working` / `Asleep` / `Stopped` / `Archived`, session number, next wake), Owner-only lifecycle buttons (**Start**, **Stop**, **Restart**, **Archive**, **Unarchive**), a collapsible **Agent settings** fold (Owner: **Worker agent**, per-chamber **Voice model** when `>= 2` voice agents exist, and **Diagnostics (`agent.log`)**; Collaborator: **Voice model** when `>= 2` voice agents exist), and tabs directly below:
  - **Todos** (active in-progress tasks, future scheduled TODOs, and done history),
  - **Calls** (recorded voice call summaries & call requests newest-first with full transcripts and **"Follow up in Chat"**), and
  - **Feedback** (Owner-only visitor suggestions with atomic one-click promote to TODO or dismiss).
- **⋯ Chamber settings (Owner-only, room & storage):** inspect linked **Project folders** (`project_dirs`), inspect **Config details**, or open **Danger zone** (**Reset**, **Delete**).
- **Discuss (Visitor):** dedicated **Voice + Feedback + Your calls** guest room with no internal dev chat or workspace controls (when `>= 2` voice agents are configured, tapping the chamber header opens a minimal **Agent settings** sheet with only **Voice model**).
