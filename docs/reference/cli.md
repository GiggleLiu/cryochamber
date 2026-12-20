# CLI reference

Every Cryochamber binary accepts `--version` and `--help`. For file settings (`cryo.toml`, `cryohub.toml`, `cryohub-voice.toml`), see [Configuration](/reference/configuration).

When legacy Zulip files are present, `cryo start` and `cryo status` prompt you to [stop the legacy sync service](/deploy/self-hosting#zulip-migration) before deleting the files.

## Operator CLI (`cryo`)

Run inside a chamber directory unless noted otherwise.

| Category | Command | Description |
| --- | --- | --- |
| **Lifecycle** | `cryo init [--agent <cmd>]` | Initialize `cryo.toml`, `plan.md`, `NOTES.md`, and `README.md` (existing files are kept). Defaults to `default_agent` in `cryohub.toml` (built-in default: `pi`). |
| | `cryo start [--agent <cmd>] [--max-session-duration <secs>]` | Start the daemon as an OS user service (`launchd` / `systemd`). CLI overrides are saved in `timer.json`. Set `CRYO_NO_SERVICE=1` to spawn directly without a service. |
| | `cryo status` | Show daemon liveness, session number, provider name, and next wake time. |
| | `cryo restart` | Restart the running chamber daemon (restarts the existing OS service in place). |
| | `cryo cancel` | Stop the daemon and clear runtime state. |
| **Logs** | `cryo watch [--all] [--viewpoint cryo\|agent]` | Follow logs live. `cryo` (default) follows structured events (`cryo.log`); `agent` follows raw runner stdout/stderr (`cryo-agent.log`). |
| | `cryo log` | Print the full structured session log. |
| **Messaging** | `cryo send "<msg>" [--from <name>] [--subject <text>]` | Write a message into `messages/inbox/`, waking the agent when `watch_dirs` includes inbox. |
| | `cryo receive` | Print messages the agent sent to `messages/outbox/`. |
| **Housekeeping** | `cryo clean [--force]` | Remove runtime state, logs, and messages. |
| | `cryo ps [--kill-all]` | List (or stop) every running `cryo` daemon on this machine. Run from anywhere. |

## Hub (`cryohub`)

One global user service per machine, runnable from any directory.

| Command | Description |
| --- | --- |
| `cryohub setup [--default-agent <cmd>] [--port <n>] [--public-url <url>] [--tailscale \| --no-tailscale] [--no-qr] [--print-token] [--yes]` | Guided first-run setup: detect installed worker agents, optionally configure the voice agent (`cryohub-voice.toml`), persist authenticated hub settings, start the user service (on Linux requires `systemd --user` and `busctl --json=short`; fails closed if unavailable — use `CRYO_NO_SERVICE=1 cryohub start --foreground` and `cryohub token owner`), verify live readiness + auth, optionally configure Tailscale Serve HTTPS + `public_hosts`, and print browser/app admin links + QR code (credentials printed only on a TTY or with `--print-token`). |
| `cryohub start [--host <ip>] [--port <n>] [--default-agent <cmd>]` | Install and start the global hub service (default `127.0.0.1:8765`, bearer auth on). On first run, prints the owner token only when stdout is an interactive terminal; when redirected or piped, it suppresses the token and prints `cryohub token owner` retrieval instructions instead. Supplied flags update `cryohub.toml`. |
| `cryohub start --foreground` | Run in the current terminal instead of installing a user service. Prefix with `CRYO_NO_SERVICE=1` on hosts without user `systemd` / `busctl` so Console-created chambers also spawn without systemd (retrieve the login token with `cryohub token owner`). |
| `cryohub start --public` | Enforce bearer auth on REST/SSE `/api` routes (with single-use tickets for browser Voice Room WebSockets) — the default, persisted to `cryohub.toml`. |
| `cryohub start --no-public` | Opt out of auth on loopback only (non-loopback binds refused; sharing disabled; persisted to `cryohub.toml`). |
| `cryohub stop` | Stop and uninstall the global hub service. |
| `cryohub restart` | Restart the installed hub service without reinstalling it. |
| `cryohub status` | Print hub URL, auth mode, `chamber_root`, `default_agent`, config/log paths, console source (`embedded` or `console_dir`), service status, and any legacy cwd-scoped hub services. |
| `cryohub token owner` | Print the owner token (creates one on first use; idempotent). |
| `cryohub token create --name <name> --chambers <path,...> [--access visitor\|collaborator]` | Mint a scoped invite using canonical absolute chamber path(s) (e.g. `$(pwd -P)`) or encoded chamber IDs (`collaborator` default; `visitor` = Discuss). Prints token and `#invite=` fragment **once**. |
| `cryohub token list` | List invites with tier, scope, creation time, and revocation state (never prints secrets). |
| `cryohub token revoke <name>` | Revoke an invite immediately, closing active SSE streams. |

## Agent IPC (`cryo-agent`)

Called by the spawned AI agent over `.cryo/cryo.sock` (resolved via `CRYO_CHAMBER_DIR`). Not intended for human operators.

| Category | Command | Description |
| --- | --- | --- |
| **Hibernating** | `cryo-agent hibernate --summary "..." [--linger <secs>]` | End the session when more work remains. Refused while unread inbox mail exists or when no pending TODO declares a next wake. Optional `--linger` reply window (default `300`, max `86400`, `0` sleeps immediately). |
| | `cryo-agent hibernate --complete` | End the session and mark the plan complete. Refused while unread mail exists or a TODO is due. |
| | `cryo-agent hibernate --exit <N>` | Report a failed session; consumed TODOs are rescheduled as numbered retry attempts with exponential backoff. Never refused or lingered. |
| **TODOs** | `cryo-agent todo add "<text>" --at <TIME>` | Schedule a wake via TODO. `--at` accepts `+N minutes\|hours\|days\|weeks`, ISO 8601 (`2026-08-15T22:00`), or date-only (`2026-08-15`). |
| | `cryo-agent todo list` | List all TODO items. |
| | `cryo-agent todo done <id>` | Mark a TODO item complete. |
| | `cryo-agent todo remove <id>` | Remove a TODO item. |
| **Messaging & calls** | `cryo-agent send "<message>"` | Write an outbox message and satisfy the current reply obligation. |
| | `cryo-agent send --stdin` | Read the outbox message verbatim from stdin (safe for multi-line or shell-sensitive markdown). |
| | `cryo-agent call --subject "..." (--brief "..." \| --stdin) [--file <path,...>] [--urgency normal\|urgent]` | Ring the owner for a live voice call with preloaded brief and files. Posts a missed-call brief into the stream if declined or unanswered. |
| | `cryo-agent receive` | Claim and archive all pending inbox messages immediately. Hub attachment links rewrite to local `messages/attachments/...` paths. |
| | `cryo-agent dialog [--last N \| --all \| --since <iso>]` | Print conversation history (default last 20) and claim/archive any pending inbox batch. |
| **Time** | `cryo-agent time [OFFSET \| ISO]` | Local-only utility: print current local ISO 8601 time, compute `+N minutes\|hours\|days\|weeks`, or validate an ISO timestamp. |
