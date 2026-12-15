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
  <img src="https://github.com/user-attachments/assets/7be712b2-f704-4a39-a2a0-b0e70ae05109" alt="Cryochamber cartoon explaining make a plan, hibernate, wake at the right time, and choose the next wake" width="900">
</p>

## Quick start

> **Platform support:** macOS and Linux only. Windows is not supported — the daemon relies on Unix domain sockets, POSIX signals, and launchd/systemd services (see issue #27).

Install Cryochamber (CLI + embedded Agent Console):

```bash
cargo install cryochamber
```

Install and authenticate an agent runner before starting a chamber (`pi` is the built-in default; `claude`, `opencode`, `codex`, `kimi`, and `agy` are also built in). See [runner setup](https://giggleliu.github.io/cryochamber/guide/getting-started.html#set-up-an-agent-runner). The runner must be on `PATH` and able to run without interactive login.

Create a chamber, edit its plan, then start it:

```bash
mkdir my-chamber && cd my-chamber
cryo init
# Edit plan.md to describe the goal before starting the agent.
cryo start
```

If your AI agent supports custom skills, you can skip the manual `plan.md` step: open the agent in the chamber directory and ask it to invoke the [make-plan skill](.claude/skills/make-plan/SKILL.md), which walks you through setup interactively.

Start Cryohub to talk to and manage your chambers from a browser or phone:

```bash
cryohub start      # copy the owner token it prints on first run
```

Open the URL it shows and paste that token to sign in — bearer auth is on by default (`--no-public` opts out, but sharing does not work in open mode).

Cryohub runs once per user, discovers chambers on this machine, and serves the **Agent Console** — a voice-first mobile and desktop UI for live voice rooms, messages, attachments, plans, TODOs, notes, logs, and lifecycle controls. It is embedded in the `cryohub` binary; there is nothing else to install.

→ **Documentation:** <https://giggleliu.github.io/cryochamber/>  
→ **CLI reference:** <https://giggleliu.github.io/cryochamber/reference/cli.html>  
→ **中文文档:** <https://giggleliu.github.io/cryochamber/zh/>

## Agent Console, Voice Rooms & Native App

The Agent Console is what `cryohub` serves — usable directly in a browser, installed as a phone PWA (Android + iOS), or wrapped in the native **Cryochamber app** (Android APK on [GitHub Releases](https://github.com/GiggleLiu/cryochamber/releases), plus macOS builds).

- **Voice-first rooms**: switch between live 1-on-1 voice calls (Doubao-Seed-Realtime via `cryohub-voice.toml`) and text chat from a single bottom dock. The voice assistant acts as a live front desk with read-only access to the chamber, linked `project_dirs`, Git status, and web search, can record follow-up TODOs (`add_todo`) or hand heavy engineering tasks to the chamber agent (`delegate_to_agent`), and posts a shared call summary with **New TODOs** back to the room stream.
- **Agent-initiated calls (`cryo-agent call`)**: when a chamber agent gets blocked or needs a fast decision, it can ring you directly. Receive rings in an open browser, via **Web Push** in a browser/iOS PWA, or via native **background call ringing** in the Android app (even while minimized or locked), with automatic missed-call text summaries if you cannot pick up.
- **Scoped invites**: share a single chamber with a **Discuss** (read-only voice/chat) or **Collaborate** (voice + agent actions) invite link, and revoke access instantly.
- **Multi-hub native app**: hold multiple owner and invite links across hubs, pin self-signed TLS certificates, store tokens in OS-protected storage (Android Keystore / macOS Keychain), and receive native background call rings on Android — see [Apps & browser](https://giggleliu.github.io/cryochamber/deploy/apps.html).

To reach your hub beyond loopback, put a TLS reverse proxy (such as Caddy) in front — auth is already enforced:

```bash
cryohub start           # prints the owner token on first run — this is your login
cryohub token owner     # reprints it any time
```

Public mode puts every `/api` route behind a bearer token; the console's own pages stay public because they are the login screen. Sign-in, Voice Rooms, agent-initiated calls, invites, PWA install, and Tailscale / Caddy deployment are covered in the [documentation](https://giggleliu.github.io/cryochamber/deploy/self-hosting.html); developer notes live in [`console/README.md`](console/README.md).

## Features

- **Agent-guided hibernation**: the agent decides when to wake next instead of running on a fixed cron schedule.
- **Voice Rooms & agent-initiated calls**: talk live to your chamber with a voice-first mobile dock, let agents ring you with `cryo-agent call`, and get background ringing plus missed-call summaries.
- **Folder watching**: configure `watch_dirs` to wake the agent when a folder changes, such as `messages/inbox/` or another project directory.
- **Crash recovery and reboot persistence**: `cryo start` installs a launchd/systemd service by default, so scheduled sessions survive machine reboots; failed TODO sessions are rescheduled as visible retry attempts with exponential backoff.
- **Configurable agents**: `pi`, `claude`, `opencode`, `codex`, `kimi`, and `agy` (Antigravity CLI) are supported out of the box, or pass any custom command. Create chambers locally or by cloning a Git repository straight from the Console.
- **Remote access & Zulip bridge**: manage chambers from the embedded Agent Console, native Android/macOS app, or bridge a chamber to Zulip with `cryo-zulip`.

## Development

For source changes, run `make check` for Rust and Console checks, then `cd console && npm run e2e` for browser tests (requires `npx playwright install chromium` once). Native shell checks use `make app-check` and the platform dependencies described in [app/README.md](app/README.md).

## License

[MIT](LICENSE)
