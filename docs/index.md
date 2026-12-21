---
layout: home

hero:
  name: Cryochamber
  text: A hibernation chamber for AI agents
  tagline: Agents wake on their own schedule, work on long-running research and engineering tasks, talk with you by voice, and call you when they need a decision.
  image:
    src: /mark.svg
    alt: Cryochamber
  actions:
    - theme: brand
      text: Get started
      link: /guide/getting-started
    - theme: alt
      text: Deploy Cryohub
      link: /deploy/self-hosting
    - theme: alt
      text: GitHub
      link: https://github.com/GiggleLiu/cryochamber

features:
  - title: Self-scheduled hibernation
    details: Agents decide when to wake next instead of burning tokens on a fixed cron schedule. Survives reboots via launchd and systemd.
  - title: Voice-first rooms
    details: Talk live to any chamber from your phone or laptop. A read-only front-desk voice assistant inspects your repo, records TODOs, and delegates deep work.
  - title: Agent-initiated calls
    details: When a running agent hits a blocker or finishes a long run, it rings your phone or macOS menu bar directly — and leaves a text summary if you miss it.
  - title: Self-hosted & scoped sharing
    details: Runs on your workstation or server behind bearer auth. Share a single chamber via a Discuss or Collaborator invite link and revoke it instantly.
---

<div class="home-section">

## How it fits together

Cryochamber runs one global **`cryohub`** process on your Linux or macOS machine backed by SQLite (`~/.cryo/cryohub.db`). It supervises all your chambers and **worker coding agents** (`pi`, `claude`, `codex`, `opencode`, `kimi`, `agy`) in-process over a single Unix socket (`hub.sock`), and serves the voice-first console, an optional **voice front-desk agent** (`cryohub-voice.toml`), and the native macOS / Android app.

![An agent makes a plan, hibernates, wakes at the right time, and chooses its next wake](/images/cryochamber-concept.jpg)

## Quick start

```bash
(set -o pipefail; curl -q --proto '=https' --proto-redir '=https' --tlsv1.2 -LsSf https://giggleliu.github.io/cryochamber/install.sh | sh) \
  && export PATH="${CRYO_INSTALL_DIR:-$HOME/.local/bin}:$PATH" \
  && cryohub setup   # worker agent, optional voice agent, service, Tailscale HTTPS + QR
```

*(Or install from crates.io with `cargo install cryochamber`.)* Open the URL or scan the QR code printed by `cryohub setup`, then tap **+** to create and start your first chamber (optionally cloning a Git repository). Or manage chambers from the terminal with `cryohub ch create`, `cryohub ch ls`, and `cryohub ch send`.

![Cryochamber voice-first room showing a scientific sweep report, a voice call summary with new TODOs, and the bottom voice dock](/images/voice-room.png)

</div>
