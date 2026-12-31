[![Crates.io](https://img.shields.io/crates/v/cryochamber)](https://crates.io/crates/cryochamber)
[![CI](https://github.com/GiggleLiu/cryochamber/actions/workflows/ci.yml/badge.svg)](https://github.com/GiggleLiu/cryochamber/actions/workflows/ci.yml)
[![Docs](https://img.shields.io/badge/docs-vitepress-blue)](https://giggleliu.github.io/cryochamber/)
[![License: MITNC-1.1](https://img.shields.io/badge/License-MITNC--1.1-red.svg)](LICENSE)

<p align="center">
  <img src="docs/logo/logo.svg" alt="cryochamber logo" width="500">
</p>

**Cryochamber** lets you introduce a project or onboard a collaborator in 10 minutes. Share a link, and anyone can call a voice agent that knows your codebase while a hibernating coding agent handles the real work.

- **Introduce a project in 10 minutes.** Send a browser link instead of booking a walkthrough. Guests call the voice agent to ask about your code and results, then leave feedback with zero setup while your other projects stay private.
- **Onboard a collaborator in 10 minutes.** Send a Collaborator link so a teammate can talk through the repo, see shared chat and TODOs, and queue tasks for the coding agent right away.
- **Keep work moving while you are away.** Your coding agent (Pi, Codex, OpenCode, Kimi Code, or Antigravity) sleeps at zero cost between runs, wakes on its own schedule, messages, or file changes, and rings your phone when a job needs a decision.

<p align="center">
  <img src="https://github.com/user-attachments/assets/0f07093f-4a54-443e-8886-7bcdde97a451" alt="Cryochamber illustration titled 'Share a project. Call an agent.' showing a guest sharing a project folder at the window, a developer on the phone with a voice assistant over an open blueprint, a hard-hat worker robot carrying a task clipboard to the workbench, and a hibernating robot asleep in a frosted cryochamber" width="900">
</p>

## Quick start

Cryochamber runs through **Cryohub** (`cryohub`), a single self-hosted server on your macOS or Linux machine. Each project you add becomes a **chamber** with its own workspace, coding agent, schedule, chat, and voice room. On the client side, anyone can open the built-in **Agent Console** in any modern browser (Windows, macOS, Linux, Android, or iOS), install it as a phone web app, or use the native Android and macOS apps.

> **Platform support.** Hosting `cryohub` requires macOS or Linux (Windows hosting is not supported yet; see issue #27). Clients work in any modern browser on any OS.

**Let your coding agent set it up.** Paste this into Codex, OpenCode, Pi, Antigravity, or another coding agent on your host machine:

```text
Follow https://giggleliu.github.io/cryochamber/guide/getting-started.html to install Cryochamber and set up Cryohub on this machine (ask me before choosing my worker/voice agent, entering secrets, or enabling remote HTTPS).
```

Or install manually and run guided setup (see the [getting started guide](https://giggleliu.github.io/cryochamber/guide/getting-started.html) for agent setup and options):

```bash
(set -o pipefail; curl -q --proto '=https' --proto-redir '=https' --tlsv1.2 -LsSf https://giggleliu.github.io/cryochamber/install.sh | sh) \
  && export PATH="${CRYO_INSTALL_DIR:-$HOME/.local/bin}:$PATH" \
  && cryohub setup
```

Open the URL or scan the QR code `cryohub setup` prints, then add your first project. Token login is enabled by default.

- Documentation: <https://giggleliu.github.io/cryochamber/>
- Self-hosting & remote access: <https://giggleliu.github.io/cryochamber/deploy/self-hosting.html>
- Apps & browser: <https://giggleliu.github.io/cryochamber/deploy/apps.html>
- 中文文档: <https://giggleliu.github.io/cryochamber/zh/>

## What you get

- **Live voice front desk.** Call any project from your browser or phone to talk through code, plots, and results without interrupting running jobs, queue work for the coding agent, and get a call summary when you hang up.
- **Agent-initiated calls.** When a coding agent hits a blocker or needs a decision, it rings your browser, phone, or macOS app directly and leaves a missed-call summary if you cannot pick up.
- **Scoped project sharing.** Share one chamber and revoke access anytime. Discuss links give guests a private voice Q&A and feedback room without internal dev chat. Collaborator links join the shared chat, voice calls, TODOs, and task queue.
- **Hibernating coding agents.** Works with Pi, Codex, OpenCode, Kimi Code, Antigravity, or any custom CLI agent. Workers sleep at zero token cost between runs, wake on schedule, messages, or watched folders, and retry crashed tasks automatically.
- **Browser and native apps.** Open your hub from any browser, install it on your phone, or use the multi-hub native app (Android APK on [GitHub Releases](https://github.com/GiggleLiu/cryochamber/releases), plus macOS builds) with background call ringing on Android.

## Contributing & license

For development and release checks, see [CONTRIBUTING.md](CONTRIBUTING.md). Licensed under [MITNC-1.1](LICENSE).
