[![Crates.io](https://img.shields.io/crates/v/cryochamber)](https://crates.io/crates/cryochamber)
[![CI](https://github.com/GiggleLiu/cryochamber/actions/workflows/ci.yml/badge.svg)](https://github.com/GiggleLiu/cryochamber/actions/workflows/ci.yml)
[![Docs](https://img.shields.io/badge/docs-vitepress-blue)](https://giggleliu.github.io/cryochamber/)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

<p align="center">
  <img src="docs/logo/logo.svg" alt="cryochamber logo" width="500">
</p>

**Cryochamber** is a hibernation chamber for AI agents (Claude, OpenCode, Codex, Pi, Kimi Code, Antigravity). It hibernates an AI agent between sessions and wakes it at the right time, not on a fixed schedule. The agent reads its plan, completes a task, and decides when to wake next. Cryochamber empowers AI agents to run tasks that span days, weeks, or even years, like interstellar travelers in stasis.

The goal is to automate long-running activities that are too irregular for cron. A conference deadline slips because submissions are low. A space probe's next burn window depends on orbital mechanics. A code review depends on when the author pushes fixes. Cryochamber lets an AI agent reason about *when* to wake and *what* to do next, with a persistent daemon that manages the lifecycle.

<p align="center">
  <img src="https://github.com/user-attachments/assets/0f07093f-4a54-443e-8886-7bcdde97a451" alt="Cryochamber cartoon explaining make a plan, hibernate, wake at the right time, and choose the next wake" width="900">
</p>

## Quick start

> **Platform support:** macOS and Linux only. Windows is not supported — the daemon relies on Unix domain sockets, POSIX signals, and launchd/systemd services (see issue #27).

**Let your AI agent set up Cryohub** — paste this one-liner into Claude Code, Codex, OpenCode, or another coding agent on your host machine:

```text
Follow https://giggleliu.github.io/cryochamber/guide/getting-started.html to install Cryochamber and set up Cryohub on this machine (ask me before choosing my worker/voice agent, entering secrets, or enabling remote HTTPS).
```

Or install Cryochamber manually (CLI + embedded Agent Console — no Rust toolchain required):

```bash
(set -o pipefail; curl -q --proto '=https' --proto-redir '=https' --tlsv1.2 -LsSf https://giggleliu.github.io/cryochamber/install.sh | sh) \
  && export PATH="${CRYO_INSTALL_DIR:-$HOME/.local/bin}:$PATH"   # add to ~/.zshrc or ~/.bashrc if not already on PATH
```

*(Or install from crates.io with `cargo install cryochamber`.)*

Install and authenticate a **worker coding agent** before running chambers (`pi` is the built-in default; `claude`, `opencode`, `codex`, `kimi`, and `agy` are also built in). Then run guided setup to choose your default worker agent, optionally configure the **voice front-desk agent** (`cryohub-voice.toml`), start Cryohub, and optionally enable Tailscale private HTTPS + a phone QR code:

```bash
cryohub setup
```

*(Or run `cryohub start` directly to install the service without prompts. See [worker & voice agent setup](https://giggleliu.github.io/cryochamber/guide/getting-started.html#set-up-an-agent-runner) for details.)*

Open the URL it shows (or scan the QR code when remote HTTPS is configured) — bearer auth is on by default. If you ever opt out with `--no-public`, remove the reverse-proxy route first (e.g. `tailscale serve --https=443 off`, or `tailscale serve reset` to clear all Serve routes) and remove remote `public_hosts` so an unauthenticated hub is never exposed remotely.

You can create and manage chambers from the Agent Console, or from the terminal with `cryohub ch` (`cryohub chamber`):

```bash
cryohub ch create my-chamber --attach ~/code/my-project --agent claude
cryohub ch ls
cryohub ch send my-chamber "Run the overnight benchmark suite"
```

Cryohub runs once per user as a single process with an embedded SQLite WAL database (`~/.cryo/cryohub.db`), supervises every chamber in-process, and serves the **Agent Console** — a voice-first mobile and desktop UI for live voice rooms, messages, attachments, TODOs, visitor feedback, standing instructions (`AGENTS.md`), diagnostics, and lifecycle controls. It is embedded in the `cryohub` binary; there is nothing else to install.

→ **Documentation:** <https://giggleliu.github.io/cryochamber/>  
→ **CLI reference:** <https://giggleliu.github.io/cryochamber/reference/cli.html>  
→ **中文文档:** <https://giggleliu.github.io/cryochamber/zh/>

## Agent Console, Voice Rooms & Native App

The Agent Console is what `cryohub` serves — usable directly in a browser, installed as a phone PWA (Android + iOS), or wrapped in the native **Cryochamber app** (Android APK on [GitHub Releases](https://github.com/GiggleLiu/cryochamber/releases), plus macOS builds).

- **Voice-first rooms**: switch between live 1-on-1 voice calls (Doubao-Seed-Realtime or Qwen-Omni-Realtime via `cryohub-voice.toml`) and text chat from a single bottom dock. The voice assistant acts as a live front desk with read-only access to the chamber, linked `project_dirs`, Git status, and web search, can record follow-up TODOs (`add_todo`) or hand heavy engineering tasks to the chamber agent (`delegate_to_agent`), and posts a shared call summary with **New TODOs** back to the room stream (or tap **No summary** mid-call for an off-the-record discussion).
- **Agent-initiated calls (`cryo-agent call`)**: when a chamber agent gets blocked or needs a fast decision, it can ring you directly. Receive rings in an open browser, via **Web Push** in a browser/iOS PWA, or via native **background call ringing** in the Android app (even while minimized or locked), with automatic missed-call text summaries if you cannot pick up.
- **Scoped invites**: share a single chamber with a **Discuss** (read-only voice/chat) or **Collaborate** (voice + agent actions) invite link, and revoke access instantly.
- **Multi-hub native app**: hold multiple owner and invite links across hubs, pin self-signed TLS certificates, store tokens in OS-protected storage (Android Keystore / macOS Keychain), and receive native background call rings on Android — see [Apps & browser](https://giggleliu.github.io/cryochamber/deploy/apps.html).

To reach your hub beyond loopback, put a TLS reverse proxy (such as Caddy) in front — auth is already enforced:

```bash
cryohub start           # on first run, prints the owner token only in an interactive terminal
cryohub token owner     # displays it any time (required when stdout is redirected/piped)
```

Public mode puts every `/api` route behind a bearer token; the console's own pages stay public because they are the login screen. Sign-in, Voice Rooms, agent-initiated calls, invites, PWA install, and Tailscale / Caddy deployment are covered in the [documentation](https://giggleliu.github.io/cryochamber/deploy/self-hosting.html); developer notes live in [`console/README.md`](console/README.md).

## Features

- **Agent-guided hibernation**: the agent decides when to wake next instead of running on a fixed cron schedule.
- **Voice Rooms & agent-initiated calls**: talk live to your chamber with a voice-first mobile dock, let agents ring you with `cryo-agent call`, and get background ringing plus missed-call summaries.
- **Single-process SQLite hub & crash recovery**: `cryohub start` installs one global launchd/systemd user service that supervises all chambers in-process, stores messages/TODOs/feedback/calls/tokens atomically in `~/.cryo/cryohub.db` (WAL), automatically migrates stopped v0.4 chambers on first boot (stop legacy daemons with `cryo cancel` before upgrading binaries), and reschedules failed TODO sessions with exponential backoff.
- **External folder watching**: optionally attach `--watch <dir>` (`watch_dirs`) to wake a chamber when an external directory changes.
- **Configurable agents**: `pi`, `claude`, `opencode`, `codex`, `kimi`, and `agy` (Antigravity CLI) are supported out of the box, or pass any custom command. Create chambers locally or by cloning a Git repository straight from the Console.
- **Remote access**: manage chambers from the embedded Agent Console or the native Android/macOS app.

## Development

For source changes, run `make check` for Rust and Console checks, then `cd console && npm run e2e` for browser tests (requires `npx playwright install chromium` once). Native shell checks use `make app-check` and the platform dependencies described in [app/README.md](app/README.md).

## License

[MIT](LICENSE)
