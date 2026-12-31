# Getting started

Walk one machine from a fresh install to a running **Cryohub** and your first autonomous chamber.

::: info Platform support
`cryohub` and `cryo-agent` run on **macOS** and **Linux** (Cryohub uses a Unix domain socket and `launchd` / `systemd` user services; Windows is not supported). On Linux, transactional user service installation (`cryohub setup` / `cryohub start`) requires both `systemd --user` (`systemctl`) and `busctl` with structured `--json=short` D-Bus property support (`org.freedesktop.DBus.Properties.GetAll`); on minimal or container Linux hosts without `busctl` or a user systemd manager, service installation fails closed rather than activating an unverified unit—use `cryohub start --foreground` (print your login token with `cryohub token owner`). Clients run in any browser (PWA) or as the native **macOS** (Apple Silicon) and **Android** (arm64) apps.
:::

If you upgraded from a release with Zulip sync enabled, [stop the legacy sync service](/deploy/self-hosting#zulip-migration).

## 1. Install and set up Cryohub

Install prebuilt binaries (macOS & Linux — no Rust or Node.js required; the web Agent Console is embedded inside `cryohub`), make sure your worker coding agent (such as `pi`, `codex`, or `agy`) is on `PATH`, and run the guided setup:

```bash
(set -o pipefail; curl -q --proto '=https' --proto-redir '=https' --tlsv1.2 -LsSf https://giggleliu.github.io/cryochamber/install.sh | sh) \
  && export PATH="${CRYO_INSTALL_DIR:-$HOME/.local/bin}:$PATH" \
  && cryohub setup
# Install a worker coding CLI first so the background service captures its PATH, e.g.:
# npm install -g @mariozechner/pi-coding-agent
```

*Prefer crates.io or building from source?*

```bash
cargo install cryochamber
cryohub setup
```

*(From a git checkout: `make console-build && cargo install --path . --locked` with Rust and Node.js 22 installed.)*

`cryohub setup` captures your current shell `PATH` in the installed background service. If you install a worker CLI or change your `PATH` later (for example via `nvm`, `fnm`, or `mise`), re-run `cryohub setup` (or `cryohub start`) from a shell where the runner is on `PATH`.

`cryohub setup` walks through your **worker coding agent**, optional **voice agent** (`cryohub-voice.toml`), installs Cryohub as a reboot-persistent user service on `http://127.0.0.1:8765` with bearer-token auth enabled, optionally configures **Tailscale Serve** private HTTPS + `public_hosts`, and prints your owner admin link (plus a terminal QR code whenever a remote HTTPS URL is configured).

You can also start Cryohub directly without the wizard using `cryohub start`, which prints your **owner token** on the first run only when stdout is an interactive terminal:

```text
Owner token (save it — or reprint later with `cryohub token owner`):
3f9c...
```

When stdout is redirected or piped (for example in logs or scripts), the token is suppressed and only retrieval instructions are printed instead. There are no accounts, passwords, or email sign-ups. Your token is your identity, and `cryohub token owner` displays it anytime.

## 2. Set up the worker agent and voice agent {#set-up-an-agent-runner}

Cryochamber uses **two cooperating agents**:

- **Worker agent (required, per chamber):** a CLI coding agent installed on your host that wakes inside a chamber, reads standing instructions (`AGENTS.md`, injected into the wake prompt), edits code, runs experiments, and schedules TODOs.
- **Voice agent (optional, host-wide):** a realtime voice front desk configured in `~/.config/cryo/cryohub-voice.toml` that handles live calls in every room, inspects attached code read-only, records TODOs, delegates engineering work to the worker agent, and powers agent-initiated calls (`cryo-agent call`).

### Worker agent (coding CLI)

Built-in worker runners:

| Runner | Command | Notes |
| --- | --- | --- |
| **Pi** *(default)* | `pi` | `npm install -g @mariozechner/pi-coding-agent` |
| **Codex** | `codex` | OpenAI CLI |
| **OpenCode** | `opencode` | OpenCode CLI |
| **Kimi Code** | `kimi` | Moonshot CLI |
| **Antigravity** | `agy` | Antigravity CLI |

Verify that your chosen runner is on `PATH` and authenticated without interactive login prompts (`which pi`, `which codex`, etc.) **before** running `cryohub setup`. Cryohub checks that the executable exists on the service's `PATH` before creating or starting a chamber; if you install a runner or change `PATH` afterward, re-run `cryohub setup` (or `cryohub start`) so the service picks up the updated `PATH`.

New chambers automatically pick the first configured profile in `~/.config/cryo/cryohub-agents.toml` (list order defines priority) or, when that file is absent, the first installed runner on `PATH` (`pi`, `agy`, `opencode`, `codex`, `kimi`) — and you can override the runner per chamber via `cryohub ch create --agent` or the chamber's **top status header → Worker agent**.

::: tip Named worker profiles & API keys
You can define reusable named worker profiles (custom models, flags, and server-only API keys) in `~/.config/cryo/cryohub-agents.toml` (mode `0600`) so the Console offers your configured profiles automatically — see [Configuration](/reference/configuration#cryohub-agents-toml). Without it, Cryohub auto-detects installed runners on `PATH` and also supports per-chamber keys under **+ New chamber → Provider**.
:::

### Voice agent (optional, Voice Rooms & calls)

Live Voice Rooms and `cryo-agent call` use a separate host-level config (`~/.config/cryo/cryohub-voice.toml`, mode `0600`) for **Doubao-Seed-Realtime** or **Qwen-Omni-Realtime** so API keys stay isolated from chamber files.

- **Guided:** answer `y` when `cryohub setup` asks to configure the Voice Room agent and paste your Doubao-Seed-Realtime API key (input is hidden and saved with mode `0600`).
- **Manual / advanced:** edit `~/.config/cryo/cryohub-voice.toml` to select Qwen, customize the opening and voice, or configure web search (`duckduckgo` / `tavily` / `brave`), an optional post-call `[summarizer]` LLM, or `[outbound_calls]` quiet hours & webhooks — see [Voice rooms & agent calls](/guide/voice-and-calls#setup).

If you skip voice setup, text chat, attachments, plans, TODOs, logs, and chamber controls all work out of the box.

## 3. Connect to the Console

- **On the hub machine:** open `http://127.0.0.1:8765` in a browser and paste the owner token.
- **From your phone or another laptop:** `cryohub` binds to loopback (`127.0.0.1`) by default. Expose it over HTTPS with **Tailscale Serve** (zero domain required) or **Caddy** — see [Deploy Cryohub](/deploy/self-hosting). Then sign in from a browser PWA or the [native macOS / Android app](/deploy/apps).

## 4. Create your first chamber

### From the Console (recommended)

1. Tap **+** in the top bar of the projects list.
2. Enter a chamber **Name** (required — or paste an optional **Git repo** URL using `https://`, `http://`, `ssh://`, or `git@host:owner/repo` to clone a repository straight into the chamber and auto-fill the name).
3. Choose the **Agent** runner (defaults to your host default) and tap **Create and start**.
4. Describe the chamber's mission directly in Chat (or write standing instructions into `<chamber>/AGENTS.md` — for example via `cryohub ch create --instructions` or asking the worker agent to update `AGENTS.md`):

```markdown
# Benchmark & paper watcher

## Goal
Keep the simulation suite healthy and track our overnight cluster runs.

## Tasks
1. Check `slurm_status.log` and recent benchmark outputs in the repo.
2. If a run finished, summarize key metrics (runtime, error rate, regressions)
   with `cryo-agent send`.
3. If a run failed or needs a parameter decision, call me with `cryo-agent call`
   or send a concise diagnosis.
4. Schedule the next check with `cryo-agent todo add` — every 2 hours while a
   job is active, otherwise once daily at 09:00.
```

You do not need to restart the chamber after editing `AGENTS.md`: standing instructions are embedded directly into the next session's wake prompt.

### From the terminal

Create and control chambers over `hub.sock` from any directory with `cryohub ch` (`cryohub chamber`):

```bash
cryohub ch create my-chamber --attach ~/code/my-project --agent codex
cryohub ch status my-chamber
cryohub ch send my-chamber "Start checking the overnight cluster run"
```

When run inside an attached project directory (`--attach`), commands like `cryohub ch status`, `cryohub ch send "<msg>"`, and `cryohub ch log --follow` auto-resolve the chamber from `$PWD`. Runnable example instructions live under [`examples/chambers/`](https://github.com/GiggleLiu/cryochamber/tree/main/examples/chambers).

## 5. Next steps

- **Enable Voice Rooms & outbound calls:** configure [`cryohub-voice.toml`](/guide/voice-and-calls#setup) so you can talk to your chambers and let agents ring you.
- **Reach your hub remotely:** set up [Tailscale Serve or Caddy TLS](/deploy/self-hosting).
- **Install the native app:** get multi-hub accounts, TLS pinning, and background ringing on [macOS or Android](/deploy/apps).
- **Share with a collaborator:** mint a scoped [Discuss or Collaborator invite link](/deploy/sharing).
