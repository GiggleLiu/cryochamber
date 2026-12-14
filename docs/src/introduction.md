# Cryochamber

**Cryochamber is a hibernation chamber for AI agents** (Claude, OpenCode, Codex, Pi, Kimi Code, Antigravity). It hibernates an agent between sessions and wakes it at the right time — not on a fixed schedule. The agent reads its plan, completes a task, and decides for itself when to wake next. That lets AI agents run tasks that span days, weeks, or even years, like interstellar travelers in stasis.

![An agent makes a plan, hibernates, wakes at the right time, and chooses its next wake](images/cryochamber-concept.jpg)

## Why not cron?

Cron wakes on a fixed schedule, whether or not there is anything to do. Cryochamber hands the scheduling decision to the agent:

- **It saves tokens.** A cron-driven agent burns a full session on every tick, even when nothing has changed. A cryochamber agent sleeps until there is a reason to wake — a TODO it scheduled, or a message in its inbox.
- **It saves your brain.** With cron, a human has to guess the right schedule up front: too fast wastes money, too slow misses things. Here the agent reasons about the situation — a deadline that slipped, a review waiting on the author, a chess opponent's pace — and picks its own next wake.
- **It handles emergencies.** When something demands attention, the agent can schedule a wake minutes out, an inbox message can wake it immediately, and when a real-time human decision is needed it can even ring your phone with `cryo-agent call`.

## Get running in two minutes

> **Platform support:** macOS and Linux only.

```bash
cargo install cryochamber
mkdir my-chamber && cd my-chamber
cryo init          # scaffold plan.md and cryo.toml (or let the make-plan skill guide you)
cryo start         # start the daemon, installed as an OS service
cryohub start      # open the printed dashboard URL in your browser
```

Then edit `plan.md` to describe the agent's goal and tasks. Runnable example chambers (`mr-lazy`, `chess-by-mail`, and more) live in [`examples/chambers/`](https://github.com/GiggleLiu/cryochamber/tree/main/examples/chambers) on GitHub.

## Watch it work — or call in

```bash
cryohub start    # prints the local dashboard URL — open it in your browser
```

![The Agent Console showing a chamber's conversation, with an agent report, a table and a plot](images/agent-console.png)

[Cryohub](./reference/cli.md#hub-cryohub) serves the **[Agent Console](./agent-console.md)**: a voice-first flat conversation stream for each chamber, live 1-on-1 **Voice Rooms**, **agent-initiated calls** with background ringing, a unified **Workspace** (`Plan · Notes · Todos · Log`), and lifecycle controls on a phone or desktop. It is embedded in the `cryohub` binary — nothing else to install. Share a single chamber via a **Discuss** or **Collaborate** invite link, install the [native Android / macOS app](./install-app.md), or bridge a chamber to Zulip with [`cryo-zulip`](./reference/cli.md#zulip-sync-cryo-zulip).

## What a chamber guarantees

- **Every wake produces a visible message.** If the agent exits without replying, the daemon writes a fallback message — a session is never silent.
- **Every inbox message is answered.** Even if the agent crashes mid-session, the sender still gets a reply.
- **Every TODO is honoured.** Failed sessions are rescheduled as visible retry attempts with exponential backoff.
- **Nothing is consumed twice.** Claimed messages and TODOs never silently become pending again.

## Next

- [Getting started](./getting-started.md) — from nothing to a running hub: agent runner setup, a first chamber, voice & mobile access, and sharing it with a friend.
- [How it works](./how-it-works.md) — a five-minute walkthrough: the chamber files, the session loop, and how text and voice interact.
- [Agent Console](./agent-console.md) — the web and phone UI: sign-in, Voice Rooms, agent-initiated calls, invites, and public deployment.
- [Installing the app](./install-app.md) — the native Android APK and macOS app: multi-hub accounts, TLS pinning, and Android background call ringing.
- [CLI reference](./reference/cli.md) — every `cryo`, `cryohub`, `cryo-agent`, and `cryo-zulip` command.
- [Configuration](./reference/configuration.md) — every `cryo.toml`, `cryohub.toml`, and `cryohub-voice.toml` field.
