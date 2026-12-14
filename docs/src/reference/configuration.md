# Configuration

Each chamber is configured through a `cryo.toml` file in its directory. `cryo init` creates one with sensible defaults. Host-wide hub settings live in `cryohub.toml`, and optional Voice Room / outbound-call settings live in `cryohub-voice.toml`.

## `cryo.toml`

```toml
# cryo.toml — cryochamber project configuration
agent = "pi"                     # Agent command (pi, opencode, claude, codex, kimi, agy, ...)
max_session_duration = 3600      # Session timeout in seconds (0 = no timeout)
watch_dirs = ["messages/inbox"]  # Directories to watch for reactive wake ([] disables)
project_dirs = []                # Optional external project/repo folders (read-only to voice)
zulip_poll_interval = 5          # Zulip sync poll interval in seconds

# Provider environment injected into every agent session (optional).
[provider]
name = "anthropic"               # Display name, shown in `cryo status`
env = { ANTHROPIC_API_KEY = "sk-ant-..." }  # Env vars set when spawning the agent
```

| Field | Default | Description |
|-------|---------|-------------|
| `agent` | `"pi"` | Agent command to run. Built-in runners: `"pi"`, `"opencode"`, `"claude"`, `"codex"`, `"kimi"`, `"agy"` (Antigravity CLI), or any executable on `PATH`. New chambers default to the host-level `default_agent` unless `cryo init --agent` or the Console's *+ New chamber* form supplies another runner. An owner can also change it from **⋯ Chamber controls → Settings → Agent**, which rewrites this file (comments and unknown keys are not preserved) and takes effect on the chamber's next restart. |
| `max_session_duration` | `3600` | Session timeout in seconds. `0` disables the timeout. |
| `watch_dirs` | `["messages/inbox"]` | List of directories the daemon watches for new files to wake the agent reactively. Paths are interpreted relative to the chamber directory unless absolute. Set to `[]` to disable reactive wake entirely. |
| `project_dirs` | `[]` | Optional list of external project or repository paths associated with this chamber. The Voice Room assistant receives strictly read-only access (`.gitignore` + secret-file filtered) and an owner-only Git snapshot for these folders, and the chamber agent sees them in its wake prompt. Displayed read-only in **⋯ Chamber controls → Settings → Project folders**. |
| `zulip_poll_interval` | `5` | How often `cryo-zulip sync` polls Zulip, in seconds. `cryo-zulip sync --interval N` overrides it for one run. |

> **The reply window is not configured here.** How long a successful
> `hibernate` stays open for a follow-up message is chosen by the agent per
> hibernate via `cryo-agent hibernate --linger <seconds>` (omitted = 300 s,
> capped at 86400; `0` sleeps immediately). The session clock is suspended
> while a hibernate is parked and each follow-up round gets a fresh budget,
> so a generous linger can hold one session open well past
> `max_session_duration`.

## `[provider]`

Cryochamber supports a single active provider profile. The `[provider]` table
carries a display `name` and an `env` map of environment variables that are
injected into every spawned agent session — this is where API keys for the
agent's model belong.

```toml
[provider]
name = "anthropic"
env = { ANTHROPIC_API_KEY = "sk-ant-...", OPENCODE_MODEL = "claude-sonnet-4-20250514" }
```

`cryo status` shows the provider name once one is configured.

> **Security**: values under `[provider].env` are secrets. `cryo init` writes a
> chamber `.gitignore` that ignores `.cryo/`, but `cryo.toml` itself is *not*
> gitignored — if you commit or push the chamber, keep API keys out of version
> control. Either add `cryo.toml` to your own `.gitignore`, or leave the keys
> out of `cryo.toml` and export them in the environment before `cryo start`
> instead.

### Legacy `[[providers]]` (deprecated)

Older configs used a `[[providers]]` array. It is still accepted for backward
compatibility, but only the first entry is used — provider rotation was removed.
Loading a config that uses `[[providers]]` prints a deprecation warning, and the
next `save` rewrites it to the canonical single `[provider]` form. Migrate to
`[provider]`.

## `cryohub.toml`

Cryohub settings live in `$XDG_CONFIG_HOME/cryo/cryohub.toml`, or `~/.config/cryo/cryohub.toml` if `XDG_CONFIG_HOME` is unset. The default local dashboard URL is `http://127.0.0.1:8765`. The dashboard's **+ New chamber** sheet creates chambers under the configured `chamber_root`, which defaults to `~/.cryo/chambers`.

```toml
host = "127.0.0.1"
port = 8765
chamber_root = "/Users/alice/.cryo/chambers"
default_agent = "pi"
public = true
owner_name = "human"
public_hosts = []
# console_dir = "/absolute/path/to/console/dist"   # optional override, see below
```

For project-owned chamber collections, set `chamber_root` to a project path such as `/path/to/project/.cryo/chambers`.

Unknown keys are rejected: a typo such as `console-dir` fails `cryohub start` with an error naming the key rather than being silently ignored.

| Field | Default | Description |
|-------|---------|-------------|
| `host` | `"127.0.0.1"` | Bind address for the global dashboard service. Open mode (`public = false`) refuses non-loopback binds. |
| `port` | `8765` | TCP port for the global dashboard service. |
| `chamber_root` | `~/.cryo/chambers` | Default location for chambers created from the dashboard UI. |
| `default_agent` | `"pi"` | Host-level agent command for new chambers created by either the Console or plain `cryo init`. Change it in the Console's Settings sheet, edit this file, or run `cryohub start --default-agent <cmd>`. An explicit `cryo init --agent <cmd>` or a per-chamber choice in *+ New chamber* overrides it. Existing chambers keep their own `cryo.toml`. |
| `public` | `true` | Whether bearer-token auth is enforced on every `/api` route. On by default; a config file written before this default that omits the key also loads as `true`, while an explicit `public = false` stays open. Cleared only by `cryohub start --no-public` — a plain `cryohub start` keeps whatever is saved here. |
| `owner_name` | `"human"` | Sender name stamped on messages the owner sends in public mode. A client-supplied `from` is ignored. |
| `public_hosts` | `[]` | Extra `Host` header values to accept, on top of loopback and `host`. Needed when a reverse proxy forwards the public hostname. |
| `console_dir` | *(unset — embedded)* | Serve the [Agent Console](../agent-console.md) from this directory instead of the build embedded in the `cryohub` binary. Must be an absolute path to a vite `dist/`. Development and custom builds only. |

The Console updates `default_agent` without a hub restart. The next chamber it
creates uses the new command; no existing chamber is rewritten. A hand edit to
this file, like every other key here, is picked up on the next `cryohub
restart`. Saving the setting, changing a chamber's agent, passing `cryohub
start --default-agent`, and starting a chamber all verify that the command's
executable is available.

### Serving the Agent Console

The [Agent Console](../agent-console.md) is the hub's web surface — there is no other dashboard — and it is **embedded in the binary**: `cryohub start` serves it with no configuration.

The hub answers `/` and any client-side route with the console's `index.html`, serves hashed assets from `/assets/` with immutable caching, and keeps `/api` untouched. Nothing outside the console source is reachable — a `../` path or a symlink pointing out of an override directory is a 404. The console's own pages stay unauthenticated even under `--public`, because they are the login screen; every `/api` route stays behind the bearer token.

Set `console_dir` only to serve a different build (`make console-build` writes `console/dist/`). Make it **absolute**: the hub canonicalizes it from the service process's working directory, which launchd/systemd choose. `cryohub status` reports which source is live. A hub whose override directory has no `index.html` — or a binary built without the console and no override — answers pages with a short setup page (HTTP 503) rather than a bare 404; the API keeps working throughout.

### Behind a reverse proxy

The hub rejects any request whose `Host` header is neither loopback nor a configured host — that is what stops a malicious page from scripting the loopback service via DNS rebinding. A proxy that preserves the public hostname (Caddy's default) therefore needs that name allowed:

```toml
public_hosts = ["agents.example.com"]
```

The alternative is to make the proxy rewrite it — in Caddy, `header_up Host 127.0.0.1` inside the `reverse_proxy` block.

## `cryohub-voice.toml`

Optional host-local configuration for **Voice Rooms** and **agent-initiated
calls** (`cryo-agent call`). Stored at `$XDG_CONFIG_HOME/cryo/cryohub-voice.toml`
(fallback `~/.config/cryo/cryohub-voice.toml`), separate from `cryohub.toml` so
API keys stay owner-only and never appear in any HTTP payload or chamber
config. Protect it with `chmod 600 ~/.config/cryo/cryohub-voice.toml` (Cryohub
warns on startup if it is group- or world-readable).

```toml
provider = "doubao"
max_visitor_call_secs = 900          # 15 min cap for Discuss invites (0 = no cap)
max_collaborator_call_secs = 3600    # 60 min cap for Collaborate invites (0 = no cap)

[doubao]
api_key = "<your-doubao-seed-realtime-api-key>"
# ws_url = "wss://openspeech.bytedance.com/api/v3/seedrealtime"
# model = "1.3.0.0"
# voice = "zh_female_vv_jupiter_bigtts"
# speed = 0                          # speech speed adjustment
# loudness = 0                       # loudness adjustment
# enable_websearch = false           # Volcengine built-in search (requires volc_websearch_api_key)

[search]
provider = "duckduckgo"              # "duckduckgo" (zero-key default), "tavily", or "brave"
# api_key = "..."                    # required for tavily / brave
timeout_secs = 8

# Optional OpenAI-compatible LLM for richer post-call room summaries
# [summarizer]
# base_url = "https://ark.cn-beijing.volces.com/api/v3"
# api_key = "<your-llm-api-key>"
# model = "<model-or-endpoint-id>"
# timeout_secs = 15

# Guardrails for agent-initiated outbound calls (`cryo-agent call`)
[outbound_calls]
enabled = true
ring_timeout_secs = 90               # seconds before an unanswered ring expires to missed
min_interval_secs = 300              # minimum cooldown between rings per chamber
# quiet_hours = "23:00-08:00"        # local-time window during which calls do not ring
urgent_bypasses_quiet_hours = false  # allow `--urgency urgent` to ring during quiet_hours
# webhook_url = "https://ntfy.sh/my-cryochamber-topic"
# webhook_bearer = "<optional-bearer-token>"
```

| Section / Field | Default | Description |
|-----------------|---------|-------------|
| `provider` | `"doubao"` | Active realtime voice provider (`"doubao"` / `"doubao-seed-realtime"`). Voice Rooms activate automatically once `[doubao].api_key` is set. |
| `max_visitor_call_secs` | `900` | Maximum call length in seconds for `visitor` (Discuss) invite links (`0` = unlimited). Owner calls are uncapped. |
| `max_collaborator_call_secs` | `3600` | Maximum call length in seconds for `collaborator` invite links (`0` = unlimited). |
| `[doubao].api_key` | *(required for voice)* | Doubao-Seed-Realtime API key. |
| `[doubao].ws_url`, `model`, `voice`, `speed`, `loudness` | Volcengine defaults | Realtime endpoint URL, model ID (`"1.3.0.0"`), speaker voice ID, and audio tuning. |
| `[search].provider`, `api_key`, `timeout_secs` | `"duckduckgo"`, `None`, `8` | Live web search backend used by the Voice Room `web_search` tool (`"duckduckgo"`, `"tavily"`, or `"brave"`). |
| `[summarizer]` | *(optional)* | OpenAI-compatible chat completions endpoint used to summarize finished Voice Room calls into the room stream. When omitted (or if it times out), Cryohub falls back to a deterministic local summary; newly created TODOs are always listed explicitly. |
| `[outbound_calls].enabled` | `true` | Master switch for `cryo-agent call`. |
| `[outbound_calls].ring_timeout_secs` | `90` | Seconds before an unanswered call expires to `missed` and posts a missed-call text brief. |
| `[outbound_calls].min_interval_secs` | `300` | Per-chamber cooldown between agent-initiated calls. |
| `[outbound_calls].quiet_hours` | *(unset)* | Optional local-time `"HH:MM-HH:MM"` window (supports overnight spans such as `"23:00-08:00"`). |
| `[outbound_calls].urgent_bypasses_quiet_hours` | `false` | Whether `--urgency urgent` bypasses `quiet_hours`. |
| `[outbound_calls].webhook_url`, `webhook_bearer` | *(unset)* | Optional HTTP POST webhook fired on every `call_ring` (works with ntfy, Bark, Pushover, Feishu, etc.). |

Restart `cryohub` (`cryohub restart`) after editing `cryohub-voice.toml`.

## Override config from the command line

Flags passed to `cryo start` override `cryo.toml` for that session. The overrides are stored in `timer.json` (runtime state) and do not modify `cryo.toml`.

```bash
cryo start --agent claude
cryo start --max-session-duration 3600
```

## Config vs. state

| File | Purpose | Persists across runs |
|------|---------|----------------------|
| `cryo.toml` | Project configuration. | Yes |
| `timer.json` | Runtime state: session number, PID lock, CLI overrides. | No |
| `cryohub.toml` | Host-wide Cryohub configuration. | Yes |
| `cryohub-voice.toml` | Host-wide Voice Room & outbound-call secrets/settings (`0600`). | Yes |
