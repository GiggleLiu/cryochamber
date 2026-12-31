# Configuration

Cryochamber uses host-wide TOML files plus one SQLite database (`$CRYO_HOME/cryohub.db`, default `~/.cryo/cryohub.db`):

- **`cryohub.toml`** — host-wide Cryohub settings (`~/.config/cryo/cryohub.toml`).
- **`cryohub-agents.toml`** — optional host-wide named worker agent profiles & per-profile env secrets (`~/.config/cryo/cryohub-agents.toml`, mode `0600`).
- **`cryohub-voice.toml`** — host-wide Voice Room & outbound-call secrets/settings (`~/.config/cryo/cryohub-voice.toml`, mode `0600`).
- **Per-chamber settings** (`agent`, `max_session_duration`, `project_dirs`, `watch_dirs`, optional provider env) are stored directly in `cryohub.db`. Standing instructions live in `<chamber>/AGENTS.md`.

## Chamber settings & provider env {#provider}

When creating a chamber via the Console's **+ New chamber** sheet (`agent`, optional Git repo, optional Provider API key / model) or `cryohub ch create` (`--agent`, `--attach`, `--watch`, `--git`, `--instructions`, `--no-start`), Cryohub stores per-chamber settings in `cryohub.db`. Stopped v0.4 chambers (`cryo.toml`) are migrated automatically on first boot (stop running legacy daemons with `cryo cancel` before upgrading):

| Field | Default | Description |
| --- | --- | --- |
| `agent` | host `default_agent` (`"pi"`) | Agent runner command on `PATH` (or named `profile:<id>` from `cryohub-agents.toml`). Set via Console **+ New chamber** or `cryohub ch create --agent`, and changeable anytime from the chamber's **top status header → Agent settings → Worker agent** (applies on next restart). |
| `max_session_duration` | `3600` | Maximum duration in seconds per session (`0` disables timeout; inherited from migrated v0.4 `cryo.toml`). Paused while a `hibernate --linger` reply window is parked. |
| `project_dirs` | `[]` | Attached external codebases (`cryohub ch create --attach <dir>` or cloned repo). Visible to the chamber agent prompt and exposed strictly read-only (`.gitignore` + secret-file filtered) to the Voice Room assistant for both owners and invited guests (Git snapshots remain owner-only). |
| `watch_dirs` | `[]` | Optional external directories (`cryohub ch create --watch <dir>`) monitored via OS filesystem notifications to wake the agent reactively. Internal messages and TODOs wake via in-process SQLite notifications without filesystem watchers. |
| Provider env | *(optional)* | Single active provider env map configured via the Console's **+ New chamber → Provider** section (or migrated from v0.4 `[provider]`), injected into every spawned agent process (`PATH` is reserved and ignored so binaries always resolve from the host/service `PATH`). |

## `cryohub.toml`

Stored at `${XDG_CONFIG_HOME:-$HOME/.config}/cryo/cryohub.toml`. Unknown keys are rejected on startup so typos fail loudly.

```toml
host = "127.0.0.1"
port = 8765
chamber_root = "/Users/alice/.cryo/chambers"
default_agent = "pi"
public = true
owner_name = "human"
public_hosts = ["agents.example.com"]
# console_dir = "/absolute/path/to/console/dist"  # dev/custom override only
```

| Field | Default | Description |
| --- | --- | --- |
| `host` | `"127.0.0.1"` | Bind address. Open mode (`public = false`) refuses non-loopback binds. |
| `port` | `8765` | TCP port. |
| `chamber_root` | `~/.cryo/chambers` | Directory where chambers created via the Console's **+ New chamber** sheet live. |
| `default_agent` | `"pi"` | Host-wide default runner for new chambers (Console and `cryohub ch create`). Existing chambers keep their saved runner in `cryohub.db`. Set via `cryohub.toml`, `cryohub-agents.toml` (`default = true` / `default_agent`), `cryohub setup`, `cryohub start --default-agent`, or `POST /api/config`. |
| `public` | `true` | Enforce bearer-token auth on REST/SSE `/api` routes (browser Voice Room WebSocket upgrades use a 30-second single-use ticket minted over `/api`). Only cleared explicitly via `cryohub start --no-public`. |
| `owner_name` | `"human"` | Sender name stamped on owner messages in public mode. |
| `public_hosts` | `[]` | Additional `Host` header values accepted by Cryohub's DNS-rebinding guard (required for Tailscale Serve or Caddy hostnames). |
| `console_dir` | *(embedded)* | Absolute path to an external Vite `console/dist` directory to override the embedded Agent Console (development only). |

Hand edits to `cryohub.toml` take effect after `cryohub restart`.

## `cryohub-agents.toml` {#cryohub-agents-toml}

Stored at `${XDG_CONFIG_HOME:-$HOME/.config}/cryo/cryohub-agents.toml` (protect with `chmod 600`; group- or world-writable modes are refused). Optional: when omitted, Cryohub automatically detects which built-in runners (`pi`, `agy`, `opencode`, `codex`, `kimi`) are installed on `PATH`.

```toml
default_agent = "codex-fast"

[[agents]]
id = "codex-fast"
name = "Codex (GPT-5.5)"
command = "codex -m gpt-5.5"
default = true
[agents.env]
OPENAI_API_KEY = "<your-openai-api-key>"

[[agents]]
id = "pi-qwen"
name = "Pi (Qwen Coder)"
command = "pi --provider dashscope --model qwen3-coder-plus"
[agents.env]
DASHSCOPE_API_KEY = "<your-dashscope-api-key>"

[[agents]]
id = "agy"
name = "Antigravity"
command = "agy"
```

| Field | Default | Description |
| --- | --- | --- |
| `default_agent` | First `[[agents]]` entry (or `default = true`) | Optional default profile ID used for new chambers when `cryohub.toml` has not overridden `default_agent`. |
| `[[agents]].id` | *(required)* | Stable profile identifier (`[A-Za-z0-9._-]`, up to 64 chars). Chambers store configured profile selections as `profile:<id>` (CLI flags accept either `<id>` or `profile:<id>`) so removing a profile fails closed instead of running an unrelated binary. |
| `[[agents]].name` | `id` | Human-readable label shown in the Owner Console's runner dropdowns. |
| `[[agents]].command` | *(required)* | Exact CLI command & flags launched on every chamber wake. Must use an absolute executable path or a cwd-independent bare executable on `PATH` (relative paths such as `./worker` are rejected). |
| `[[agents]].default` | `false` | Optional alternative to top-level `default_agent` (at most one entry may set `default = true`). |
| `[agents.env]` | `{}` | Server-side environment variables (such as API keys or base URLs) injected into spawned worker processes. Kept strictly in this `0600` file — never exposed over `/api` or copied into `cryohub.db`. Reserved Cryochamber keys (`PATH`, `CRYO_CHAMBER_DIR`, `CRYO_HUB_SOCK`, `CRYO_SESSION_TOKEN`) are rejected. |

Cryohub reads `cryohub-agents.toml` dynamically on each chamber wake and discovery request, so rotating an API key or updating a profile's model flag takes effect on the next session without editing individual chambers. Non-secret `worker_agents` metadata is exposed only to Owner tokens (never to Collaborators or Discuss Visitors).

## `cryohub-voice.toml` {#cryohub-voice-toml}

<span id="cryohub-voicetoml"></span>

Stored at `${XDG_CONFIG_HOME:-$HOME/.config}/cryo/cryohub-voice.toml` (protect with `chmod 600`).

```toml
provider = "doubao"
max_visitor_call_secs = 900
max_collaborator_call_secs = 3600

[doubao]
api_key = "<your-doubao-seed-realtime-api-key>"
# ws_url = "wss://openspeech.bytedance.com/api/v3/seedrealtime"
# model = "1.3.0.0"
# voice = "zh_female_vv_jupiter_bigtts"
# speed = 0
# loudness = 0
# enable_websearch = false

[search]
provider = "duckduckgo"              # "duckduckgo", "tavily", or "brave"
# api_key = "..."                    # required for tavily / brave
timeout_secs = 8

# Optional OpenAI-compatible LLM for richer post-call summaries
# [summarizer]
# base_url = "https://ark.cn-beijing.volces.com/api/v3"
# api_key = "<your-llm-api-key>"
# model = "<model-or-endpoint-id>"
# timeout_secs = 15

[outbound_calls]
enabled = true
ring_timeout_secs = 90
min_interval_secs = 300
# quiet_hours = "23:00-08:00"
urgent_bypasses_quiet_hours = false
# webhook_url = "https://hooks.example.com/cryochamber-ring"
# webhook_bearer = "<optional-bearer-token>"
```

| Section / Field | Default | Description |
| --- | --- | --- |
| `provider` | `"doubao"` | Single-agent fallback provider (`doubao` or `qwen`) when `[[agents]]` is omitted. |
| `default_agent` | First `[[agents]]` entry (or `default = true`) | Optional fallback agent ID when `[[agents]]` is configured and the caller's language does not match any entry. |
| `[[agents]]` | *(optional — synthesizes one agent from `provider`)* | List of named voice agents exposed to clients (`id`, optional `name`, `provider`, BCP-47 `languages` such as `["zh"]` or `["en"]`, optional `default = true`, optional `voice` / `model` / `ws_url` / `api_key`, optional `[agents.opening]`, and optional `[agents.doubao]` / `[agents.qwen]` overrides). Inherits unset provider fields from top-level `[doubao]` / `[qwen]` and `[opening]`. API keys are never sent to clients. |
| `[opening].inbound`, `owner`, `guest`, `outbound` | Built-in Chinese (or English for `en` agents) greetings | Shared [opening templates](/guide/voice-and-calls#customize-the-opening) (overrideable per agent under `[agents.opening]`). Use an empty string to listen first. |
| `[qwen].api_key`, `ws_url` | Key required for Qwen | DashScope key and endpoint, defaulting to `wss://dashscope.aliyuncs.com/api-ws/v1/realtime`. |
| `[qwen].model`, `voice`, `transcription_model` | `qwen3.5-omni-plus-realtime`, `Jennifer`, `qwen3-asr-flash-realtime` | Realtime model, speaker and transcription model. |
| `[qwen].vad_type`, `vad_threshold`, `silence_duration_ms` | `semantic_vad`, `0.5`, `800` | Voice activity detection mode, sensitivity (−1 to 1), and silence duration (200 to 6000 ms). |
| `max_visitor_call_secs` | `900` | Max duration (s) for Discuss invites (`0` = unlimited). Owner calls are uncapped. |
| `max_collaborator_call_secs` | `3600` | Max duration (s) for Collaborator invites (`0` = unlimited). |
| `[doubao].api_key` | Required for Doubao | Doubao-Seed-Realtime API key. |
| `[doubao].ws_url`, `model`, `voice`, `speed`, `loudness` | Volcengine defaults | Endpoint URL, model ID (`"1.3.0.0"`), speaker voice ID, and speech tuning. |
| `[search].provider`, `api_key`, `timeout_secs` | `"duckduckgo"`, unset, `8` | Web search backend for the Voice Room `web_search` tool. |
| `[summarizer]` | *(optional)* | OpenAI-compatible chat completions endpoint for post-call summaries (falls back to deterministic local summary; **New TODOs** are always listed). |
| `[outbound_calls].enabled` | `true` | Master toggle for `cryo-agent call`. |
| `[outbound_calls].ring_timeout_secs` | `90` | Seconds before an unanswered ring expires to a missed-call brief. |
| `[outbound_calls].min_interval_secs` | `300` | Per-chamber cooldown between outbound calls. |
| `[outbound_calls].quiet_hours` | *(unset)* | Local `"HH:MM-HH:MM"` window (supports overnight spans such as `"23:00-08:00"`). |
| `[outbound_calls].urgent_bypasses_quiet_hours` | `false` | Allow `--urgency urgent` calls to ring during `quiet_hours`. |
| `[outbound_calls].webhook_url`, `webhook_bearer` | *(unset)* | Optional HTTP POST webhook triggered on every `call_ring` with a JSON payload (`chamber_id`, `chamber_name`, `request_id`, `subject`, `brief` up to 240 chars, `urgency`, `expires_at`, `expires_at_ms`). Because the payload includes the call subject and brief, use an authenticated endpoint or an unpredictable private topic if targeting a public relay such as `ntfy.sh`. |

Cryohub reads `cryohub-voice.toml` again for each new call.

## Runtime files & environment

Set `CRYO_HOME` (default `~/.cryo`) to relocate the hub database, Unix socket, and managed chamber directories:

| Path | Scope | Purpose |
| --- | --- | --- |
| `$CRYO_HOME/cryohub.db` | Global (mode `0600`) | SQLite WAL store for chambers, messages, TODOs, feedback, calls, tokens, and push subscriptions |
| `$CRYO_HOME/hub.sock` | Global (mode `0600`) | Single Unix domain socket for `cryo-agent` and `cryohub ch` IPC |
| `$CRYO_HOME/chambers/<slug>/` | Per chamber | `AGENTS.md`, `attachments/`, `calls/`, `articles/`, `.knowledge/`, `repo/`, `agent.log` |
| `~/.config/cryo/cryohub.toml` | Global | Host-wide Cryohub network & default settings |
| `~/.config/cryo/cryohub-voice.toml` | Global (mode `0600`) | Host-wide voice & outbound-call secrets |
