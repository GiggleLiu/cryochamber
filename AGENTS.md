# AGENTS.md

Developer and coding-agent guidance when working on this repository.
For project overview and usage, see `README.md`.

> **Scope note:** Most of this document's normative content is duplicated where its real audiences can see it: `templates/protocol.md` (for in-chamber agents — injected into every wake prompt) and `docs/` (the VitePress documentation site for end users). What lives only here is maintainer-facing design rationale — *why* a rule exists, not *how* to follow it. When changing an operational contract, land the change in those user-visible surfaces first, then mirror it here.

## Build & Test

```bash
cargo build                          # build
cargo test --all-features            # run all tests (including mock-agent integration tests)
cargo test --all-features --test supervisor_tests  # run a single integration test suite
cargo test test_event_logger         # run a single test by name
cargo fmt --all                      # format
cargo clippy --all-targets --all-features -- -D warnings  # lint (warnings are errors)
```

## Make Targets

```bash
make check          # fmt-check + clippy + test + console-check
make build          # cargo build
make test           # cargo test
make fmt            # cargo fmt
make clippy         # cargo clippy (warnings are errors)
make console-check  # type-check and unit-test the Agent Console (npm ci, tsc, vitest)
make coverage       # generate coverage report (auto-installs cargo-llvm-cov)
make cli            # cargo install --path .
make console-build  # build the Agent Console (embedded into cryohub on the next cargo build)
make app-dev        # run the native shell against the Vite dev server (requires tauri-cli)
make app-macos      # build the macOS app bundle + dmg from the production console build
make app-android    # build the arm64 Android APK
make app-check      # fmt-check + clippy + test the native shell crate (app/src-tauri)
make logo           # compile logo with typst
make example        # run an example (DIR=examples/chambers/mr-lazy or .../chess-by-mail)
make example-start-all # start all example chambers (AGENT=pi|opencode|codex|kimi|agy)
make example-cancel # stop a running example (DIR=examples/chambers/...)
make example-hub    # start global cryohub in foreground (PORT=8765)
make example-clean  # remove auto-generated files from all examples
make run-plan       # execute a plan with Codex
make check-agent    # quick agent smoke test (AGENT=pi|opencode|codex|kimi|agy)
make check-round-trip # full round-trip test with mr-lazy
make check-service  # verify OS service install/uninstall lifecycle (launchd/systemd)
make check-mock     # run mock agent integration tests (no external agent required)
make docs           # build VitePress documentation (English + Chinese)
make docs-dev       # run VitePress dev server with live reload (en + zh)
make docs-preview   # build and preview the production VitePress site locally
make copilot-review # request Copilot code review on current PR
make release V=x.y.z # tag and push a release (triggers CI publish to crates.io)
```

## Codex CLI (for `make run-plan`)

`make run-plan` invokes `codex exec` on the latest plan in `docs/plans/`.
Auth: `codex login` (ChatGPT) or `printenv OPENAI_API_KEY | codex login --with-api-key`.
Verify with `codex login status`. Override model via `CODEX_MODEL=gpt-5.5 make run-plan`.
Output goes to `run-plan-output.log`.

## Architecture

### Core Loop

`cryohub daemon` → open `~/.cryo/cryohub.db` (WAL SQLite) → idempotent v1 migration → bind `~/.cryo/hub.sock` → crash-recovery sweep → `Supervisor` spawns one panic-isolated `ChamberRuntime` Tokio task per `running` chamber → demand-driven wake on earliest due TODO / inbox / external `watch_dirs` → spawn worker agent (`CRYO_HUB_SOCK` + per-session `CRYO_SESSION_TOKEN`) → ...

### Binaries

| Binary | Purpose |
|--------|---------|
| `cryohub` | Single global hub server + operator CLI — `setup`, `start`, `stop`, `restart`, `status`, `chamber` (`ch`: `create`, `ls`, `status`, `start`, `stop`, `restart`, `reset`, `delete`, `send`, `receive`, `log`, `export`), `token {owner,create,list,revoke}`, `daemon` (internal). Supervises all chambers in-process, serves `/api` + embedded Agent Console + Voice Rooms, and handles `hub.sock` IPC. |
| `cryo-agent` | Agent-side IPC/utility CLI — `hibernate`, `send`, `call`, `receive`, `dialog`, `time`, `todo` (used by the spawned worker agent over `CRYO_HUB_SOCK` with `CRYO_SESSION_TOKEN`; `time` is purely local). |

### Modules

| Module | Purpose |
|--------|---------|
| `socket` | Unix domain socket IPC — message types (`Request`/`Response`), client (`send_request`), server (`SocketServer`). |
| `db` | SQLite WAL storage layer (`~/.cryo/cryohub.db`): chambers, sessions, messages, TODOs, feedback, call requests, tokens, Web Push subscriptions, summary queries, and idempotent non-destructive v1 → v2 migration (`db::migrate_v1`). |
| `supervisor` | In-process async chamber runtime (`Supervisor`, `ChamberRuntime`, `EventBus`, `SessionTokenRegistry`, external `watch_dirs` adapter). Enforces all Four Chamber Invariants atomically against SQLite with zero internal filesystem polling. |
| `hub` | Global web dashboard, `hub.sock` IPC (`hub::ipc`), `cryohub ch` CLI (`hub::cli_chamber`), v2 HTTP/SSE/WS routes (`hub::v2`), worker agent profiles (`hub::agents`), auth, Web Push, and realtime voice rooms (`hub::voice`). Served by the `cryohub` binary. |
| `agent` | Builds lightweight wake prompts (`AgentConfig`, `build_prompt`) and spawns external agent subprocesses (stdout/stderr appended to `<chamber>/agent.log`, `CRYO_HUB_SOCK` + `CRYO_SESSION_TOKEN` injected). |
| `protocol` | Loads bundled templates from `templates/` via `include_str!` (agent protocol, default `AGENTS.md`). |
| `process` | Process management utilities: `send_signal`, `terminate_pid`, `spawn_daemon`. |
| `persistence` | Atomic file writes (`write_atomic`), `0600` secret file writes (`write_atomic_secret`), and advisory file locking (`FileLock`). |
| `service` | OS service management: install/uninstall launchd (macOS) or systemd (Linux) user services for `cryohub start` (survives reboots). Use `cryohub start --foreground` for service-free foreground operation (`CRYO_NO_SERVICE=1` disables OS service installation in test/non-service flows). |
| `config`, `message`, `todo`, `feedback`, `call_request`, `registry`, `lifecycle`, `log`, `state`, `chamber_status` | Shared chamber config/types and v1 on-disk format readers retained to support automatic non-destructive `db::migrate_v1` upgrades from `v0.4.0` chambers. |

### Chamber Invariants

Four guarantees the v2 `Supervisor` / `ChamberRuntime` must preserve. Every change to the session lifecycle, inbox handling, or TODO scheduling must be checked against them. If a proposed change would violate one, it is wrong by default and needs an explicit justification.

1. **Every wake produces at least one visible message to the user.** If the agent exits without calling `cryo-agent send`, the supervisor writes a `from: cryochamber` fallback row into SQLite `messages` so the operator always has *something* to look at for that wake. Retryable runner failures before any outbound message or inbox claim may defer this fallback across the bounded in-supervisor retry loop; after retries are exhausted the fallback is mandatory. Silent finalized wakes are a bug.
   *Scope:* a "wake" here is a wake that starts a session. A scheduled fire that claims no due TODO and finds no pending inbox messages starts no session (demand-driven wakes). Bootstrap and inbox wakes always start a session.
2. **Every inbox message is answered — by the agent or by the chamber.** An agent crash mid-processing is acceptable; leaving the sender with no reply is not. In SQLite, `receive` / `dialog` atomically claim pending inbox rows inside a transaction and mark the active session's reply obligation; if the session ends (or `cryohub` restarts after a hard crash) with claimed inbox rows still unanswered, the supervisor records the fallback/interruption reply in `messages`. The hibernate quietness gate enforces the front half of this: a session cannot end in a clean hibernate while unread inbox rows exist — a crash, failure report (`--exit N`), timeout, or shutdown still ends the session and leaves unread rows for the next session.
3. **Every TODO is honoured, and every failure is reported.** When a TODO's `at` time arrives, the supervisor claims it (`status = 'claimed'`) and runs a session. While claimed, the scheduler ignores it so the same wake does not loop. If the session succeeds, the supervisor marks it `done`. If the session crashes, the supervisor marks the claimed TODO `done` and inserts a *new* TODO with an `(attempt k)` suffix and a `2^k`-minute delay capped at 1 day. A manual completion (`cryo-agent todo done` or the Console Workspace) is the only way to stop the retry cycle short of a successful session.
4. **Claim/consumption is terminal — a picked-up message or TODO never returns to pending, regardless of whether processing succeeded.** Claimed inbox messages are never moved back to `pending` and never re-delivered. Claimed TODOs are never reopened: successful sessions mark them `done`, and crashed sessions mark them `done` plus insert a fresh retry row with a new ID. If a human still wants action on an unanswered message, they resend.

### Key Design Decisions

- **Single global `cryohub` process + SQLite**: `cryohub` is the sole long-running daemon (installed as a launchd/systemd user service by `cryohub start`, or run directly with `cryohub start --foreground`). All mutable chamber state (chambers, sessions, messages, TODOs, visitor feedback, call requests, auth tokens, push subscriptions) lives in `~/.cryo/cryohub.db` (SQLite WAL). Every chamber runs as an in-process async `ChamberRuntime` inside `Supervisor`, waking immediately via `tokio::sync::Notify` instead of polling internal files.
- **Authenticated `hub.sock` IPC**: Spawned agent sessions receive `CRYO_HUB_SOCK` (`~/.cryo/hub.sock`) and a per-session `CRYO_SESSION_TOKEN`. `cryo-agent` subcommands (`hibernate`, `send`, `call`, `receive`, `dialog`, `todo`) send authenticated JSON requests over `hub.sock`. Only `cryo-agent time` is purely local.
- **No per-chamber `cryo` binary**: Chamber lifecycle and messaging from the terminal go through `cryohub ch {create,ls,status,start,stop,restart,reset,delete,send,receive,log,export}` over `hub.sock` (requires a running `cryohub`).
- **Single-file instructions & memory (`AGENTS.md`)**: Each chamber workspace (`~/.cryo/chambers/<slug>/`, optionally linked to external repos via `--attach`) holds `AGENTS.md` (edited via Dev Chat, on disk, or `PUT /api/chambers/{id}/instructions`), `attachments/`, `calls/` (verbatim call transcripts for Owner/Collaborator calls), and `agent.log` (raw runner stdout/stderr, read via the top status header → `Diagnostics (agent.log)`). There are no separate `plan.md`, `NOTES.md`, `timer.json`, `todo.json`, or `messages/inbox/` files for new v2 chambers.
- **Fire-and-forget agent**: The supervisor spawns the external agent CLI with stdout/stderr appended to `<chamber>/agent.log`. Stdout/stderr are diagnostic logs, not a human communication channel; all structured communication flows through `cryo-agent`.
- **No forced-wake command**: There is no `wake` command or SIGUSR1 wake path. A chamber wakes for a due TODO, incoming message, external `watch_dirs` event, or start/restart bootstrap. `cryohub ch send` / Console messaging carries intent and guarantees a reply (invariant 2); `cryohub ch restart` covers the message-less "kick it now" case.
- **External `watch_dirs`**: Optional directory watches configured per chamber wake the agent via `notify` when external files change. Internal messaging never uses filesystem watching.
- **Provider config & host worker agent profiles (`cryohub-agents.toml`)**: Cryohub supports optional host-wide named worker agent profiles in `~/.config/cryo/cryohub-agents.toml` (`0600`, group/world-writable modes rejected, `[[agents]]` with `id`, `name`, cwd-independent `command`, and server-only `[agents.env]`; list order determines priority and legacy `default_agent`/`default` keys are silently ignored on load). Owner-only `/api/whoami` exposes strictly non-secret `worker_agents` configured in `cryohub-agents.toml` (empty when absent, or surfacing a sanitized `worker_agents_error` when present but invalid; the Console renders a read-only current agent label for 0–1 profiles and a selector only when `>= 2` profiles are configured). Chambers store either a canonical `profile:<id>` reference (resolved dynamically on every wake so model/key updates apply automatically and deleted profiles fail closed without persisting secrets in SQLite) or a raw command string, alongside optional per-chamber `provider` overrides in SQLite.
- **Preflight validation**: Chamber creation, start, and per-chamber agent updates resolve worker profiles and validate that the configured agent executable exists on PATH via `hub::lifecycle::validate_agent_command` before spawning or saving.
- **Default worker agent resolution (list order = priority)**: There is no hub-level `default_agent` setting, `--default-agent` flag, or `/api/config` endpoint. New chambers default to the first `[[agents]]` profile in `cryohub-agents.toml`, else the first installed runner on `PATH` (`pi`, `agy`, `opencode`, `codex`, `kimi`), else `"pi"`. Each chamber stores its own `agent` profile ID or command in SQLite; Owners can change it anytime from the chamber's top status header (applies on next restart).
- **Attachments**: The Console composer stages up to 10 attachments (up to 25 MB each), uploads serially through authenticated routes into `<chamber>/attachments/`, and rewrites links to chamber-local paths for `cryo-agent receive` / `dialog`.
- **`cryo-agent time` input grammar**: Accepts three forms only — empty (current time), `+N minutes|hours|days|weeks` (relative offset), and ISO8601 (`2026-04-25T10:00` or date-only) as validated pass-through. Natural-language parsing is deliberately not supported.
- **The Agent Console is the hub's only web surface**: The console ships embedded inside `cryohub` via `rust-embed` over `console/dist/` (with `console_dir` in `cryohub.toml` as the single absolute-path dev override). Message bodies render Markdown plus KaTeX LaTeX. The browser never fetches hub files unauthenticated (`MessageBody` defers hub image URLs through authenticated blob fetches). In Chat, recorded call summaries collapse into 1-line pills (with inline expand + `"Follow up in Chat"` draft pre-fill, showing `"Voice call"` for self-calls or the `Agent call:` topic when present) and chamber-authored system notices (`fallback` / `notice` outbox rows) render as muted 1-line event dividers. Call buttons are never hidden or pre-blocked on network/config state; tapping Call always opens `CallOverlay` to handle mic, ticket, and errors uniformly. Tapping the chamber's **top status header** opens the unified flat Status & Workspace sheet (`State`, `Session`, `Next wake`, Owner-only lifecycle buttons, flat `Worker agent`, per-chamber `Voice model` — hidden when 0 voice agents, read-only label when 1, `<select>` when `>= 2` — and `Diagnostics (agent.log)` for Owners / `Voice model` only for Collaborators, followed by `Todos · Feedback` for Owners or read-only `Todos` directly without a tab bar for Collaborators; Discuss Visitors get a minimal `Agent settings` sheet with `Voice model` when `>= 1` voice agent exists). The Owner-only **`⋯`** button opens room/storage Chamber Settings (`Project folders`, `Config details`, `Danger zone`). Global `⚙️` Settings uses click-a-hub (`HubSettingsSheet`) for per-hub details and Owner actions (`Refresh chambers`, `Copy admin link`, repair/remove). Opening a browser `#invite=<token>` link while already signed in under a different token probes the link safely and prompts before switching sessions.
- **Bearer auth ("public mode") is the hub's default**: `HubConfig.public` defaults to `true`; every `/api` route requires `Authorization: Bearer <token>`. Roles are `Owner`, `Collaborator`, and read-only `Visitor` ("Discuss"). Collaborators can read/write room messages, attachments, and read-only worker TODOs (`GET /todos` + voice context), while `GET /status`, `AGENTS.md`, `agent.log`, lifecycle mutations, feedback triage, and invites remain Owner-only. Discuss Visitors get a dedicated Voice + Feedback + private own-call history room (`GET /my-calls`, `GET /my-calls/{call_id}/transcript` backed by SQLite `visitor_calls` strictly isolated by `(chamber_id, token_id)`) and are blocked server-side (`403` on `/messages`, `/todos`, `/files/{name}`, `/file`, `/send`, `/uploads`; `NewMessage` SSE and live voice hub broadcasts suppressed; `read_chamber_context` and chamber-local `attachments/` / `articles/` / `.knowledge/` excluded from voice file tools). `/api/whoami` advertises `capabilities: { visitor_isolated, collaborator_todos, visitor_call_history, voice_agent_switching, worker_agent_profiles }` so consoles never promise isolation or capabilities on older hubs. Tokens live in SQLite `tokens` (imported automatically from legacy `cryohub-tokens.json` during v1 migration). `cryohub start` mints a missing owner token and prints it only at the terminal; `cryohub token owner` reprints it. `--no-public` saves loopback-only open mode.
- **Voice calls & unified `add_todo` tool**: Realtime voice rooms (`hub::voice`) connect the Console to **Doubao-Seed-Realtime** or **Qwen-Omni-Realtime** (`cryohub-voice.toml`, supporting optional `[[agents]]` with BCP-47 `languages` and per-agent `[agents.opening]` overrides alongside shared `[opening]` templates — list order defines tie-break and unmatched fallback, with legacy `default_agent`/`default` keys silently ignored on load; `/api/whoami` exposes non-secret `voice_agents` so clients auto-pick by language and show the per-chamber `Voice model` directly in the chamber's **top status header** — or a minimal `Agent settings` sheet for Discuss Visitors — without cluttering hub `⚙️` Settings, the Voice Dock, or the active call screen) with read-only project tools plus one unified action tool `add_todo` (Owners: immediate `at: "now"` or future `at`, with `cryo-agent call` callback instructions for deep work; Collaborators: immediate `at: "now"` only, results posted in room Chat; Discuss Visitors: `submit_feedback` only). Owner and Collaborator calls always save a Call Summary (`<chamber>/calls/*.md` + `call_summary` message); Discuss Visitor calls save a private summary + transcript strictly to SQLite `visitor_calls` visible only to that visitor's token.
- **Reply window & hibernate quietness gate**: There is no blocking `receive --wait`. Hibernate is refused while unread inbox rows exist (`--complete` additionally while a TODO is due; `--exit N` is never gated). When `--linger <secs>` (default `300`, max `86400`, `0` = sleep immediately) is nonzero, the supervisor parks the accepted hibernate over `hub.sock`; incoming mail wakes the parked session back to `receive → send → hibernate`, while a due TODO or expiry grants the sleep.
- **Scheduled wakes are demand-driven**: A scheduled wake that claims no due TODO and finds no pending inbox messages starts no session.

### Layout on Disk

- `~/.cryo/cryohub.db` — SQLite WAL database (chambers, sessions, messages, TODOs, feedback, call requests, tokens, Web Push subscriptions)
- `~/.cryo/hub.sock` — Unix domain socket for `cryo-agent` and `cryohub ch` IPC
- `~/.cryo/chambers/<slug>/` — Default managed chamber workspace (`AGENTS.md`, `attachments/`, `calls/`, `agent.log`)
- `~/.config/cryo/cryohub.toml` — Hub configuration (`host`, `port`, `public`, `public_hosts`, `chamber_root`, `console_dir`, `owner_name`)
- `~/.config/cryo/cryohub-agents.toml` — Optional named worker agent profiles & per-profile env secrets (`0600`)
- `~/.config/cryo/cryohub-voice.toml` — Optional voice provider & search credentials (`0600`)
- `~/Library/LaunchAgents/com.cryo.hub.*.plist` / `~/.config/systemd/user/cryo-hub-*.service` — OS service files for `cryohub`

## Documentation

Main documentation lives in the VitePress site at `docs/` (published to [giggleliu.github.io/cryochamber](https://giggleliu.github.io/cryochamber/)). Keep `README.md` lean — detailed guides belong in `docs/`.

- `README.md` — Project overview and quickstart only
- `CONTRIBUTING.md` — Maintainer release checks, signing secrets, and dependency audit notes
- `docs/` — VitePress source (EN at root, ZH under `docs/zh/`): guide, deployment & clients, CLI/config reference
- `Makefile` — Dev targets (`check`, `build`, `test`, `check-agent`, `check-round-trip`, `console-build`, etc.)
- `templates/` — Single source of truth for agent protocol and default `AGENTS.md` template
- `docs/plans/` — Design documents (key design decisions only)
- `docs/reports/` — Code review reports
- `examples/` — Showcase examples (`chambers/` holds runnable chambers)

## Skills

- `.agents/skills/make-plan/SKILL.md` — Agent skill that guides users through creating a new cryochamber application via conversational Q&A. Additional repo-local skills (`fix-pr`, `review-implementation`, `daemon-state-diagram`, `release`, `chat-bridge`) live alongside it.

## Commit Convention

Conventional commits: `feat:`, `test:`, `docs:`, `chore:`, `fix:`

Do not commit implementation plans. Design documents should only be committed when they contain a key design decision.
