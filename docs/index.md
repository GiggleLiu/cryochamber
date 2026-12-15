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

Cryochamber runs two cooperating layers on your Linux or macOS machine: per-directory **`cryo` daemons** that hibernate and wake your AI coding agents (`pi`, `claude`, `codex`, `opencode`, `kimi`, `agy`), and one global **`cryohub`** server that exposes every chamber through a voice-first console and native macOS / Android app.

![An agent makes a plan, hibernates, wakes at the right time, and chooses its next wake](/images/cryochamber-concept.jpg)

## Quick start

```bash
cargo install cryochamber
cryohub start      # installs user service on 127.0.0.1:8765 and prints your owner token
```

Open `http://127.0.0.1:8765`, paste the owner token, and tap **+** to create and start your first chamber (optionally cloning a Git repository). Or manage chambers from the terminal with `cryo init` and `cryo start`.

![Cryochamber voice-first room showing a scientific sweep report, a voice call summary with new TODOs, and the bottom voice dock](/images/voice-room.png)

</div>
