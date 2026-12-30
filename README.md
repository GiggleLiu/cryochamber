[![Crates.io](https://img.shields.io/crates/v/cryochamber)](https://crates.io/crates/cryochamber)
[![CI](https://github.com/GiggleLiu/cryochamber/actions/workflows/ci.yml/badge.svg)](https://github.com/GiggleLiu/cryochamber/actions/workflows/ci.yml)
[![Docs](https://img.shields.io/badge/docs-vitepress-blue)](https://giggleliu.github.io/cryochamber/)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

<p align="center">
  <img src="docs/logo/logo.svg" alt="cryochamber logo" width="500">
</p>

**Cryochamber** lets you introduce a project or onboard a collaborator in 10 minutes. Share a link, and anyone can call a voice agent that knows your codebase while a hibernating coding agent handles the real work.

- **Introduce a project in 10 minutes.** Send a browser link instead of booking a walkthrough. Guests call the voice agent to ask about your code and results, then leave feedback with zero setup while your other projects stay private.
- **Onboard a collaborator in 10 minutes.** Send a Collaborator link so a teammate can talk through the repo, see shared chat and TODOs, and queue tasks for the coding agent right away.
- **Keep work moving while you are away.** Your coding agent (Pi, Claude, Codex, OpenCode, Kimi Code, or Antigravity) sleeps at zero cost between runs, wakes on its own schedule, messages, or file changes, and rings your phone when a job needs a decision.

<p align="center">
  <img src="https://github.com/user-attachments/assets/0f07093f-4a54-443e-8886-7bcdde97a451" alt="Cryochamber illustration titled 'Share a project. Call an agent.' showing a guest sharing a project folder at the window, a developer on the phone with a voice assistant over an open blueprint, a hard-hat worker robot carrying a task clipboard to the workbench, and a hibernating robot asleep in a frosted cryochamber" width="900">
</p>

## Quick start

Cryochamber runs through **Cryohub** (`cryohub`), a single self-hosted background server you run once per user on your workstation or dev machine. Each project you add becomes a **chamber** with its own workspace, coding agent, TODO schedule, messages, and voice room. Backed by an embedded SQLite WAL database (`~/.cryo/cryohub.db`), `cryohub` supervises every chamber in-process and serves the **Agent Console** web UI straight from the same binary. Nothing else is needed on the host.

> **Platform support.** The `cryohub` server runs on macOS and Linux. Windows is not supported for hosting because the daemon relies on Unix domain sockets, POSIX signals, and launchd or systemd services (see issue #27). On the client side, any modern web browser on Windows, macOS, Linux, Android, or iOS can open the Agent Console, and native apps are available for Android and macOS.

**Let your AI agent set up Cryohub.** Paste this one-liner into Claude Code, Codex, OpenCode, or another coding agent on your host machine:

```text
Follow https://giggleliu.github.io/cryochamber/guide/getting-started.html to install Cryochamber and set up Cryohub on this machine (ask me before choosing my worker/voice agent, entering secrets, or enabling remote HTTPS).
```

Or install Cryochamber manually. The release archive ships the CLI and embedded Agent Console with no Rust toolchain required:

```bash
(set -o pipefail; curl -q --proto '=https' --proto-redir '=https' --tlsv1.2 -LsSf https://giggleliu.github.io/cryochamber/install.sh | sh) \
  && export PATH="${CRYO_INSTALL_DIR:-$HOME/.local/bin}:$PATH"   # add to ~/.zshrc or ~/.bashrc if not already on PATH
```

You can also install from crates.io with `cargo install cryochamber`.

Install and authenticate a worker coding agent before running chambers (`pi` is the built-in default; `claude`, `opencode`, `codex`, `kimi`, and `agy` are also built in). Then run guided setup to pick your default worker agent, optionally configure the voice front-desk agent (`cryohub-voice.toml`), start Cryohub, and optionally enable Tailscale private HTTPS with a phone QR code:

```bash
cryohub setup
```

To install the service without prompts, run `cryohub start` instead. See [worker & voice agent setup](https://giggleliu.github.io/cryochamber/guide/getting-started.html#set-up-an-agent-runner) for details.

Open the URL it prints, or scan the QR code when remote HTTPS is configured. Bearer auth is on by default. If you ever opt out with `--no-public`, remove the reverse-proxy route first (for example `tailscale serve --https=443 off`, or `tailscale serve reset` to clear all Serve routes) and remove remote `public_hosts` so an unauthenticated hub is never exposed remotely.

Create and manage chambers from the Agent Console, or from the terminal with `cryohub ch` (`cryohub chamber`):

```bash
cryohub ch create my-chamber --attach ~/code/my-project --agent claude
cryohub ch ls
cryohub ch send my-chamber "Run the overnight benchmark suite"
```

- Documentation: <https://giggleliu.github.io/cryochamber/>
- CLI reference: <https://giggleliu.github.io/cryochamber/reference/cli.html>
- 中文文档: <https://giggleliu.github.io/cryochamber/zh/>

## Agent Console, voice rooms, and native app

`cryohub` serves the Agent Console directly in a browser, as a phone PWA on Android and iOS, or inside the native Cryochamber app (Android APK on [GitHub Releases](https://github.com/GiggleLiu/cryochamber/releases), plus macOS builds). Use it to manage chambers, live voice rooms, chat, attachments, TODOs, visitor feedback, `AGENTS.md` instructions, and diagnostics.

- **Voice-first rooms.** Switch between live 1-on-1 voice calls (Doubao-Seed-Realtime or Qwen-Omni-Realtime via `cryohub-voice.toml`) and text chat from one bottom dock. The voice assistant has read-only access to the attached codebase and web search, queues immediate or scheduled work for the coding agent via `add_todo`, and posts a Call Summary with new TODOs back to the room when Owner or Collaborator calls end.
- **Agent-initiated calls (`cryo-agent call`).** When a worker agent hits a blocker or needs a decision, it rings you directly in an open browser, via Web Push in a browser or iOS PWA, in the macOS app, or via native background call ringing on Android even while minimized or locked. Unanswered rings leave a missed-call summary in the room.
- **Scoped invites.** Share a single chamber and revoke access at any time. Discuss links open an isolated voice, feedback, and private call-history room with read-only code Q&A and no internal dev chat. Collaborator links join the shared chat, voice calls, read-only TODOs, and immediate task queueing.
- **Multi-hub native app.** Keep multiple owner and invite links across hubs, pin self-signed TLS certificates, store tokens in Android Keystore or macOS Keychain, and receive background call rings on Android. See [Apps & browser](https://giggleliu.github.io/cryochamber/deploy/apps.html).

To reach your hub beyond loopback, put a TLS reverse proxy such as Caddy in front. Auth is already enforced:

```bash
cryohub start           # on first run, prints the owner token only in an interactive terminal
cryohub token owner     # displays it any time (required when stdout is redirected/piped)
```

Public mode puts every `/api` route behind a bearer token while keeping the console's own pages public as the login screen. The [documentation](https://giggleliu.github.io/cryochamber/deploy/self-hosting.html) covers sign-in, voice rooms, agent-initiated calls, invites, PWA install, and Tailscale or Caddy deployment. Developer notes live in [`console/README.md`](console/README.md).

## Features

- **Voice front desk plus coding worker.** Talk through code, plots, and progress live without interrupting running jobs, then let the coding agent handle edits, builds, and long runs asynchronously.
- **Agent-guided hibernation.** The worker sleeps at zero token cost between sessions and chooses its own next wake time instead of polling on a fixed cron schedule.
- **Scoped project sharing.** Invite guests to a single chamber for private voice Q&A and feedback, or bring collaborators into shared chat and tasks without exposing other chambers.
- **Single-process SQLite hub and crash recovery.** `cryohub start` installs one launchd or systemd user service that supervises every chamber in-process and stores messages, TODOs, feedback, calls, and tokens atomically in `~/.cryo/cryohub.db` (WAL). It migrates stopped v0.4 chambers on first boot (stop legacy daemons with `cryo cancel` first) and retries crashed TODO sessions with exponential backoff.
- **External folder watching.** Pass `--watch <dir>` (`watch_dirs`) to wake a chamber when an external directory changes.
- **Configurable coding agents.** `pi`, `claude`, `opencode`, `codex`, `kimi`, and `agy` (Antigravity CLI) work out of the box, or pass any custom command. Create chambers locally or clone a Git repository straight from the Console.

## Development

For source changes, run `make check` for Rust and Console checks, then `cd console && npm run e2e` for browser tests (run `npx playwright install chromium` once first). Native shell checks use `make app-check` and the platform dependencies in [app/README.md](app/README.md).

## License

[MIT](LICENSE)
