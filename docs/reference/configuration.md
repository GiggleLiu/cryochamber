# Configuration

Cryochamber uses three TOML files:

- **`cryo.toml`** — per-chamber configuration inside each chamber directory.
- **`cryohub.toml`** — host-wide Cryohub settings (`~/.config/cryo/cryohub.toml`).
- **`cryohub-voice.toml`** — host-wide Voice Room & outbound-call secrets/settings (`~/.config/cryo/cryohub-voice.toml`, mode `0600`).

Existing configs can still contain `zulip_poll_interval`. [Stop the legacy sync service](/deploy/self-hosting#zulip-migration) before deleting `zulip-sync.json` and `.cryo/zuliprc`.

## `cryo.toml`

Created by `cryo init` or the Console's **+ New chamber** sheet:

```toml
agent = "pi"                     # Agent command (pi, claude, codex, opencode, kimi, agy, ...)
max_session_duration = 3600      # Session timeout in seconds (0 = no timeout)
watch_dirs = ["messages/inbox"]  # Directories watched for reactive wake ([] disables)
project_dirs = []                # External repos/folders exposed read-only to voice & prompt

# Optional environment injected into every spawned agent session
[provider]
name = "anthropic"
env = { ANTHROPIC_API_KEY = "sk-ant-..." }
```

| Field | Default | Description |
| --- | --- | --- |
| `agent` | `"pi"` | Agent runner command on `PATH` (or custom command string). New chambers inherit `default_agent` from `cryohub.toml` unless overridden. Can also be changed from **⋯ Chamber controls → Settings → Agent** (rewrites `cryo.toml` and applies on next restart; if the chamber was launched with `cryo start --agent ...`, that CLI override persists in `timer.json` across restarts until you `cryo cancel` and start fresh without `--agent`). |
| `max_session_duration` | `3600` | Maximum duration in seconds per session (`0` disables timeout). Paused while a `hibernate --linger` reply window is parked. |
| `watch_dirs` | `["messages/inbox"]` | Directories watched via OS filesystem notifications to wake the agent reactively. Relative to the chamber directory unless absolute; `[]` disables reactive wake. |
| `project_dirs` | `[]` | External codebases or project paths associated with this chamber. Visible to the chamber agent prompt and exposed strictly read-only (`.gitignore` + secret-file filtered) to the Voice Room assistant for both owners and invited guests (Git snapshots remain owner-only). Shown read-only in Chamber Settings. |

### `[provider]` {#provider}

Single active provider profile whose `env` map is injected into every spawned agent process (note: `PATH` is reserved and ignored in `[provider].env` so the daemon always resolves agent binaries from the host/service `PATH`):

```toml
[provider]
name = "anthropic"
env = { ANTHROPIC_API_KEY = "sk-ant-...", OPENCODE_MODEL = "claude-sonnet-4-20250514" }
```

::: warning Keep secrets out of Git
`cryo init` gitignores `.cryo/`, not `cryo.toml`. If you version-control a chamber directory, either add `cryo.toml` to `.gitignore` or export API keys in the host environment instead of writing them into `[provider].env`.
:::

*(Legacy `[[providers]]` arrays are still parsed with a deprecation warning using the first entry only; migrate to `[provider]`.)*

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
| `default_agent` | `"pi"` | Host-wide default runner for new chambers (Console and plain `cryo init`). Existing chambers keep their own `cryo.toml`. Updating it in Console Settings takes effect immediately without a hub restart. |
| `public` | `true` | Enforce bearer-token auth on REST/SSE `/api` routes (browser Voice Room WebSocket upgrades use a 30-second single-use ticket minted over `/api`). Only cleared explicitly via `cryohub start --no-public`. |
| `owner_name` | `"human"` | Sender name stamped on owner messages in public mode. |
| `public_hosts` | `[]` | Additional `Host` header values accepted by Cryohub's DNS-rebinding guard (required for Tailscale Serve or Caddy hostnames). |
| `console_dir` | *(embedded)* | Absolute path to an external Vite `console/dist` directory to override the embedded Agent Console (development only). |

Hand edits to `cryohub.toml` take effect after `cryohub restart`.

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
| `provider` | `"doubao"` | Realtime voice provider (`"doubao"` / `"doubao-seed-realtime"`). Voice Rooms activate once `[doubao].api_key` is non-empty. |
| `max_visitor_call_secs` | `900` | Max duration (s) for Discuss invites (`0` = unlimited). Owner calls are uncapped. |
| `max_collaborator_call_secs` | `3600` | Max duration (s) for Collaborator invites (`0` = unlimited). |
| `[doubao].api_key` | *(required)* | Doubao-Seed-Realtime API key. |
| `[doubao].ws_url`, `model`, `voice`, `speed`, `loudness` | Volcengine defaults | Endpoint URL, model ID (`"1.3.0.0"`), speaker voice ID, and speech tuning. |
| `[search].provider`, `api_key`, `timeout_secs` | `"duckduckgo"`, unset, `8` | Web search backend for the Voice Room `web_search` tool. |
| `[summarizer]` | *(optional)* | OpenAI-compatible chat completions endpoint for post-call summaries (falls back to deterministic local summary; **New TODOs** are always listed). |
| `[outbound_calls].enabled` | `true` | Master toggle for `cryo-agent call`. |
| `[outbound_calls].ring_timeout_secs` | `90` | Seconds before an unanswered ring expires to a missed-call brief. |
| `[outbound_calls].min_interval_secs` | `300` | Per-chamber cooldown between outbound calls. |
| `[outbound_calls].quiet_hours` | *(unset)* | Local `"HH:MM-HH:MM"` window (supports overnight spans such as `"23:00-08:00"`). |
| `[outbound_calls].urgent_bypasses_quiet_hours` | `false` | Allow `--urgency urgent` calls to ring during `quiet_hours`. |
| `[outbound_calls].webhook_url`, `webhook_bearer` | *(unset)* | Optional HTTP POST webhook triggered on every `call_ring` with a JSON payload (`chamber_id`, `chamber_name`, `request_id`, `subject`, `brief` up to 240 chars, `urgency`, `expires_at`, `expires_at_ms`). Because the payload includes the call subject and brief, use an authenticated endpoint or an unpredictable private topic if targeting a public relay such as `ntfy.sh`. |

Restart Cryohub (`cryohub restart`) after editing `cryohub-voice.toml`.

## CLI overrides & config vs. state

Flags passed to `cryo start` (e.g. `cryo start --agent claude --max-session-duration 1800`) override `cryo.toml` for that run only and are stored in `timer.json`, leaving `cryo.toml` untouched.

| File | Scope | Persists across `cryo cancel` |
| --- | --- | :---: |
| `cryo.toml` | Per-chamber configuration | Yes |
| `timer.json` | Runtime PID lock, session counter, CLI overrides | No |
| `cryohub.toml` | Host-wide Cryohub configuration | Yes |
| `cryohub-voice.toml` | Host-wide voice & outbound-call secrets (`0600`) | Yes |
