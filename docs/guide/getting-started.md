# Getting started

Walk one machine from a fresh install to a running **Cryohub** and your first autonomous chamber.

::: info Platform support
`cryo` and `cryohub` run on **macOS** and **Linux** (daemons use Unix domain sockets and `launchd` / `systemd` user services; Windows is not supported). Clients run in any browser (PWA) or as the native **macOS** (Apple Silicon) and **Android** (arm64) apps.
:::

## 1. Install and start Cryohub

Install Cryochamber from crates.io. The web Agent Console is embedded inside the `cryohub` binary — nothing else to install.

```bash
cargo install cryochamber
cryohub start
```

*(Building from a git checkout instead? Run `make console-build && cargo install --path . --locked` with Rust and Node.js 22 installed.)*

`cryohub start` installs Cryohub as a reboot-persistent user service on `http://127.0.0.1:8765`, enables bearer-token auth by default, and prints your **owner token** on the first run:

```text
Owner token (save it — or reprint later with `cryohub token owner`):
3f9c...
```

There are no accounts, passwords, or email sign-ups. Your token is your identity, and `cryohub token owner` reprints it anytime.

## 2. Set up an agent runner {#set-up-an-agent-runner}

Each chamber runs a CLI coding agent installed on the hub host. Built-in runners:

| Runner | Command | Notes |
| --- | --- | --- |
| **Pi** *(default)* | `pi` | `npm install -g @mariozechner/pi-coding-agent` |
| **Claude Code** | `claude` | Anthropic CLI |
| **Codex** | `codex` | OpenAI CLI |
| **OpenCode** | `opencode` | OpenCode CLI |
| **Kimi Code** | `kimi` | Moonshot CLI |
| **Antigravity** | `agy` | Antigravity CLI |

Verify that your chosen runner is on `PATH` and authenticated without interactive login prompts (`which claude`, `which pi`, etc.). Cryohub checks that the executable exists before creating or starting a chamber.

You can set the host-wide default runner under **Settings → Default agent** in the Console (or `cryohub start --default-agent claude`), and still override the runner per chamber.

::: tip Environment & API keys
If your runner reads model API keys from the environment, export them in the service environment or configure `[provider] env` in that chamber's `cryo.toml` (see [Configuration](/reference/configuration#provider)).
:::

## 3. Connect to the Console

- **On the hub machine:** open `http://127.0.0.1:8765` in a browser and paste the owner token.
- **From your phone or another laptop:** `cryohub` binds to loopback (`127.0.0.1`) by default. Expose it over HTTPS with **Tailscale Serve** (zero domain required) or **Caddy** — see [Deploy Cryohub](/deploy/self-hosting). Then sign in from a browser PWA or the [native macOS / Android app](/deploy/apps).

## 4. Create your first chamber

### From the Console (recommended)

1. Tap **+** in the top bar of the projects list.
2. Enter a chamber **Name** (required — or paste an optional **Git repo** URL using `https://`, `http://`, `ssh://`, or `git@host:owner/repo` to clone a repository straight into the chamber and auto-fill the name).
3. Choose the **Agent** runner (defaults to your host default) and tap **Create and start**.
4. Open **⋯ Chamber controls → Workspace → Plan → Edit plan** and describe the mission in plain markdown:

```markdown
# Benchmark & paper watcher

## Goal
Keep the simulation suite healthy and track our overnight cluster runs.

## Tasks
1. Check `slurm_status.log` and recent benchmark outputs in the repo.
2. If a run finished, summarize key metrics (runtime, error rate, regressions)
   with `cryo-agent send` and update `NOTES.md`.
3. If a run failed or needs a parameter decision, call me with `cryo-agent call`
   or send a concise diagnosis.
4. Schedule the next check with `cryo-agent todo add` — every 2 hours while a
   job is active, otherwise once daily at 09:00.
```

You do not need to restart the chamber after editing `plan.md`: the agent reads `plan.md` at the top of every session.

### From the terminal

If you prefer managing a chamber directly inside an existing directory:

```bash
mkdir my-chamber && cd my-chamber
cryo init --agent claude
# Edit plan.md
cryo start
```

`cryo start` automatically registers the chamber so it appears in Cryohub. Runnable example chambers also live under [`examples/chambers/`](https://github.com/GiggleLiu/cryochamber/tree/main/examples/chambers).

## 5. Next steps

- **Enable Voice Rooms & outbound calls:** configure [`cryohub-voice.toml`](/guide/voice-and-calls#setup) so you can talk to your chambers and let agents ring you.
- **Reach your hub remotely:** set up [Tailscale Serve or Caddy TLS](/deploy/self-hosting).
- **Install the native app:** get multi-hub accounts, TLS pinning, and background ringing on [macOS or Android](/deploy/apps).
- **Share with a collaborator:** mint a scoped [Discuss or Collaborator invite link](/deploy/sharing).
