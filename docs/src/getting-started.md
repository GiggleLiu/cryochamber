# Getting started

This page walks one machine from nothing to a running hub, with a first
chamber you can read or call from your phone and share with a friend. Five
steps: start the hub, set up an agent runner, connect, create the first chamber,
and share it.

> **Platform:** the hub and daemons run on macOS and Linux. The native app ships
> as a signed arm64 Android APK on GitHub Releases (with background call
> ringing) and supports Apple Silicon macOS; on any phone or desktop, the
> browser console also works as an installable PWA.

## 1. Start the hub

Install Cryochamber from crates.io (the Agent Console is embedded in the
`cryohub` binary):

```bash
cargo install cryochamber
cryohub start
```

(If you are building from a git checkout instead, run `make console-build && cargo install --path . --locked` with Rust and Node.js 22 installed.)

`cryohub start` installs the hub as a user service (it survives reboots),
binds `http://127.0.0.1:8765`, and on the first run prints the **owner
token**:

```
Owner token (save it — or reprint later with `cryohub token owner`):
3f9c…
```

That token is your login — there are no accounts, passwords, or e-mail.
`cryohub token owner` reprints it any time.

## 2. Set up an agent runner

A chamber needs an agent runner installed on the hub host. **Pi** is the
built-in default:

```bash
npm install -g @mariozechner/pi-coding-agent
which pi        # the hub verifies this executable exists before starting a chamber
```

Pi reads provider API keys from the environment, and you do not have to
export anything globally: the **+ New chamber** sheet (step 4) has a folded
*API key* section that writes the key into that chamber's own `cryo.toml` as
`[provider] env`, and the daemon injects it into every session.

Prefer a different runner? `claude`, `opencode`, `codex`, `kimi`, and `agy`
(Antigravity CLI) are built in — pick one per chamber when creating it, or set
the host-wide default under *Settings → Default agent* (see [choosing which
agent a chamber runs](./agent-console.md#choosing-which-agent-a-chamber-runs)).

## 3. Connect

**On the hub machine itself:** open `http://127.0.0.1:8765` in a browser and
paste the owner token.

**From a phone or another machine:** the hub stays bound to loopback, so put
a TLS-terminating reverse proxy in front of it — the [public deployment
section](./agent-console.md#public-deployment-phone-outside-your-network) is
a complete Caddy recipe. Then either:

- open `https://agents.example.com` in the phone's browser and *Add to Home
  Screen* (required on iOS Safari to enable background Web Push call alerts), or
- install the [native app](./install-app.md) (Android APK or macOS) and add an
  owner or invite link. It holds multiple hubs at once under **Owned** and
  **Joined**, pins self-signed certificates, and on Android supports native
  background call ringing even when the app is minimized.

## 4. A first chamber: the host manager

A good bootstrap chamber is one that looks after the hub host itself. In the
console, tap **+ New chamber**, name it `host-manager` (you can also pick an
agent runner, optionally clone a Git repository directly into the chamber, or
paste a provider API key into the folded *API key* section), and create it —
the sheet scaffolds the chamber and starts it in one action.

Then open **⋯ Chamber controls → Workspace → Plan → Edit plan** and give it a
brief like:

```markdown
# Host manager

You look after this machine. Once a day:

- Check free disk space (`df -h /`); warn me when usage crosses 85%.
- Check that `cryohub status` and the other chambers' `cryo status`
  look healthy.
- Report in a few lines; only raise what needs a human.

Wake once a day around 09:00. If I send you a message, handle it and
answer.
```

Nothing needs a restart after editing the plan: the agent reads `plan.md` at
the top of every session. From here it schedules its own wakes, reports every
session into the chamber's conversation, and answers anything you send it.

Want to talk to your chambers by voice or let them call you when blocked? Add
[`~/.config/cryo/cryohub-voice.toml`](./reference/configuration.md#cryohub-voicetoml)
with a Doubao-Seed-Realtime API key and restart `cryohub`.

## 5. Share a chamber with a friend

Open the chamber, tap **Invite** in its header, optionally type the friend's
name, choose an access level (**Discuss** for read-only voice/chat, or
**Collaborate** to also allow sending instructions and delegating work to the
agent), and **Copy invite link**. Send it to them:

- opened in a browser, the link *is* the sign-in — they land directly in
  that one chamber;
- pasted into the app's *Add a chamber → Admin or invite link* field, it fills
  the address and token for them.

The link is scoped to that single chamber: a guest never sees your other
chambers or any owner controls. **People with access** on the same sheet lists
every active link; **Remove** revokes one instantly. Sharing requires that the
friend can reach the hub — that is step 3's reverse proxy.
