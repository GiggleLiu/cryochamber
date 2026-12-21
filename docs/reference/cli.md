# CLI reference

Cryochamber ships two binaries: **`cryohub`** (global hub server + operator CLI) and **`cryo-agent`** (worker-side IPC CLI). Every binary accepts `--version` and `--help`. For file settings (`cryohub.toml`, `cryohub-voice.toml`), see [Configuration](/reference/configuration).

## Hub service & tokens (`cryohub`)

One global user service per machine, runnable from any directory.

| Command | Description |
| --- | --- |
| `cryohub setup [--default-agent <cmd>] [--port <n>] [--public-url <url>] [--tailscale \| --no-tailscale] [--no-qr] [--print-token] [--yes]` | Guided first-run setup: detect installed worker agents, optionally configure the voice agent (`cryohub-voice.toml`), start the user service (on Linux requires `systemd --user` and `busctl --json=short`; fails closed if unavailable — use `cryohub start --foreground` and `cryohub token owner`), verify live readiness + auth, optionally configure Tailscale Serve HTTPS + `public_hosts`, and print browser/app admin links + QR code (credentials printed only on a TTY or with `--print-token`). |
| `cryohub start [--host <ip>] [--port <n>] [--default-agent <cmd>]` | Install and start the global hub service (default `127.0.0.1:8765`, bearer auth on). On first run, prints the owner token only when stdout is an interactive terminal; when redirected or piped, it suppresses the token and prints `cryohub token owner` retrieval instructions instead. Supplied flags update `cryohub.toml`. |
| `cryohub start --foreground` | Run in the current terminal instead of installing a user service. |
| `cryohub start --public` | Enforce bearer auth on REST/SSE `/api` routes (with single-use tickets for browser Voice Room WebSockets) — the default, persisted to `cryohub.toml`. |
| `cryohub start --no-public` | Opt out of auth on loopback only (non-loopback binds refused; sharing disabled; persisted to `cryohub.toml`). |
| `cryohub stop` | Stop and uninstall the global hub service (gracefully shuts down all supervised chambers). |
| `cryohub restart` | Restart the installed hub service without reinstalling it. |
| `cryohub status` | Print hub URL, auth mode, `chamber_root`, `default_agent`, config/log paths, console source (`embedded` or `console_dir`), and service status. |
| `cryohub token owner` | Print the owner token (creates one in `cryohub.db` on first use; idempotent). |
| `cryohub token create --name <name> --chambers <slug,...> [--access visitor\|collaborator]` | Mint a scoped invite by chamber slug/ID (`collaborator` default; `visitor` = Discuss). Prints token and `#invite=` fragment **once**. |
| `cryohub token list` | List invites with tier, scope, creation time, and revocation state (never prints secrets). |
| `cryohub token revoke <name>` | Revoke an invite immediately, closing active SSE streams. |

## Chamber CLI (`cryohub ch` / `cryohub chamber`)

Talks to the running hub over `$CRYO_HOME/hub.sock` (default `~/.cryo/hub.sock`). For non-destructive commands (`status`, `start`, `stop`, `restart`, `send`, `receive`, `log`, `export`), `[name]` is optional when your current working directory is inside an attached `--attach` project folder (`$PWD` auto-resolution). Destructive `reset` and `delete` always require an explicit chamber name.

| Category | Command | Description |
| --- | --- | --- |
| **Lifecycle** | `cryohub ch create <name> [--attach <dir>...] [--watch <dir>...] [--git <url>] [--agent <cmd>] [--instructions <file>] [--no-start]` | Create a managed chamber under `~/.cryo/chambers/<name>/` and start it immediately (unless `--no-start`). |
| | `cryohub ch ls` | List all managed chambers with status, active session, unread replies, open feedback count, and next wake time. |
| | `cryohub ch status [name]` | Show detailed chamber status, runner, paths, next wake, attention counters, and attached/watch directories. |
| | `cryohub ch start [name]` | Start a stopped chamber supervisor task. |
| | `cryohub ch stop [name]` | Stop a running chamber and terminate its worker process group cleanly. |
| | `cryohub ch restart [name]` | Restart a chamber supervisor task. |
| | `cryohub ch reset <name>` | Permanently clear runtime history (messages, sessions, TODOs, visitor feedback, logs) of a stopped chamber while keeping `AGENTS.md` and settings. |
| | `cryohub ch delete <name>` | Delete a stopped chamber record and its managed workspace directory (`~/.cryo/chambers/<name>/`; attached external project directories are never deleted). |
| **Messaging** | `cryohub ch send [name] "<msg>" [--from <name>] [--thread <id>]` | Send a message into a chamber and wake it immediately (pass `--stdin` to read the body from stdin). |
| | `cryohub ch receive [name] [--limit N] [--no-mark-read]` | Print recent room messages (marks returned outbox messages read unless `--no-mark-read`). |
| **Diagnostics** | `cryohub ch log [name] [--tail N] [--follow]` | Print or follow `<chamber>/agent.log` (tracks inode + byte offset across log rotations). |
| | `cryohub ch export [name] [--format md\|json]` | Export chamber conversation history as Markdown or JSON. |

## Agent IPC (`cryo-agent`)

Called by the spawned AI worker over `CRYO_HUB_SOCK` using `CRYO_SESSION_TOKEN`. Not intended for human operators.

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
| | `cryo-agent receive` | Claim the next pending inbox conversation (one thread at a time; other threads stay queued until you answer with `cryo-agent send`). Hub attachment links rewrite to chamber-local `attachments/...` paths. |
| | `cryo-agent dialog [--last N \| --all \| --since <iso>]` | Print conversation history (default last 20) and claim the next pending inbox conversation if none is currently active. |
| **Time** | `cryo-agent time [OFFSET \| ISO]` | Local-only utility: print current local ISO 8601 time, compute `+N minutes\|hours\|days\|weeks`, or validate an ISO timestamp. |
