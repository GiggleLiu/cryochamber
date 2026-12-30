---
layout: home

hero:
  name: Cryochamber
  text: Share a project. Call an agent.
  tagline: Introduce a project or onboard a collaborator in 10 minutes. Share a link so anyone can call a voice agent that knows your codebase while a hibernating coding agent handles the work.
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
  - title: Introduce a project in 10 minutes
    details: Send a browser link instead of booking a walkthrough. Guests call the voice agent to ask about your code and results, then leave feedback with zero setup while your other projects stay private.
  - title: Onboard a collaborator in 10 minutes
    details: Send a Collaborator link so a teammate can talk through the repo, see shared chat and TODOs, and queue tasks for the coding agent right away.
  - title: Hibernating coding agent
    details: Your worker agent (Pi, Claude, Codex, OpenCode, Kimi Code, or Antigravity) sleeps at zero cost between runs, wakes on its own schedule, messages, or file changes, and restarts automatically after reboots.
  - title: Agent-initiated calls & any browser
    details: When a job needs a decision, the agent rings your phone or macOS app directly and leaves a summary if you miss it. Any modern web browser can open the console on Windows, macOS, Linux, Android, or iOS.
---

<div class="home-section">

## How it fits together

Cryochamber runs through **`cryohub`**, a single self-hosted background server on your Linux or macOS machine. Each project you add becomes a **chamber** with its own workspace, coding agent (Pi, Claude, Codex, OpenCode, Kimi Code, or Antigravity), task schedule, chat, and optional voice front desk. One `cryohub` process manages all your chambers and serves the built-in Agent Console to any modern web browser (Windows, macOS, Linux, Android, iOS) or the native macOS and Android apps.

![Cryochamber illustration titled 'Share a project. Call an agent.' showing a guest sharing a project folder at the window, a developer on the phone with a voice assistant over an open blueprint, a hard-hat worker robot carrying a task clipboard to the workbench, and a hibernating robot asleep in a frosted cryochamber](/images/cryochamber-concept.jpg)

## Quick start

```bash
(set -o pipefail; curl -q --proto '=https' --proto-redir '=https' --tlsv1.2 -LsSf https://giggleliu.github.io/cryochamber/install.sh | sh) \
  && export PATH="${CRYO_INSTALL_DIR:-$HOME/.local/bin}:$PATH" \
  && cryohub setup   # worker agent, optional voice agent, service, Tailscale HTTPS + QR
```

*(Or install from crates.io with `cargo install cryochamber`.)* Open the URL or scan the QR code printed by `cryohub setup`, then tap **+** to create and start your first chamber (optionally cloning a Git repository). Or manage chambers from the terminal with `cryohub ch create`, `cryohub ch ls`, and `cryohub ch send`.

![Cryochamber voice-first room showing a scientific sweep report, a voice call summary with new TODOs, and the bottom voice dock](/images/voice-room.png)

</div>
