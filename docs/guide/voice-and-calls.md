# Voice rooms & agent calls

When voice is configured on your Cryohub host, every chamber becomes a **voice-first room**: talk live with a chamber, review code or figures on screen while speaking, and let blocked agents ring your phone or Mac.

![Cryochamber voice-first room](/images/voice-room.png)

## Voice-first room dock

For **Owners** and **Collaborators**, each room has a single bottom dock (while **Discuss** visitors get a dedicated **Voice + Feedback** guest room with a primary Call button and private feedback box, with no dev chat composer):

- **Phone button (center):** start a live full-duplex 1-on-1 voice call with the chamber's voice assistant.
- **Keyboard button (left):** toggle between the voice dock and the text composer.
- **Paperclip button (right):** attach files or images (up to 10 files, 25 MB each) in either mode.

During an active call, you can **minimize** the call overlay into a compact top bar to scroll the room history, inspect attachments, or read **Visual Cards** (code snippets, file excerpts, search results) pushed by the assistant without hanging up. Tapping the center voice orb while the agent is speaking acts as a manual interrupt fallback alongside automatic speech barge-in.

During a call, use the audio output button to choose a speaker or headset when your device supports switching. On Android, the button toggles directly between earpiece and speaker when those are the only two choices. If Android asks for Bluetooth permission, choose the device after the prompt.

## What the voice assistant can do

Capabilities and context visibility depend on your access tier. **Owners** connect with standing instructions (`AGENTS.md`), TODOs, live status, recent messages, and a Git snapshot preloaded; **Collaborators** receive worker status, open TODOs, recent room messages, shared call summaries, and read-only tools over attached source repositories (`list_project_files`, `search_project`, `read_project_file`); **Discuss (Visitor)** guests receive only read-only tools over attached source repositories, web search, and `submit_feedback` (no internal dev chat history, `AGENTS.md`, TODOs, live status, chamber artifacts, or Git snapshots):

| Capability | Owner | Collaborator invite | Discuss invite |
| --- | :---: | :---: | :---: |
| Live voice Q&A + recent room messages & shared call summaries | Yes | Yes | Voice Q&A only (no dev chat) |
| Live worker status & scheduled TODOs (voice context + top status sheet) | Yes | Yes (read-only) | — |
| Read-only attached source code (`project_dirs` & cloned chamber repo, `.gitignore` + secret-filtered) | Yes | Yes | Yes |
| Owner-only chamber context (`AGENTS.md`, `agent.log`, Git snapshot) | Yes | — | — |
| Live web search (`web_search`) | Yes | Yes | Yes |
| Queue immediate or scheduled worker TODOs (`add_todo`) | Yes (immediate or scheduled + callback) | Yes (immediate work; reply posted in Chat) | — |
| Record visitor feedback (`submit_feedback`) | — | — | Yes |
| Call duration limit | Uncapped | `max_collaborator_call_secs` (default 60 min) | `max_visitor_call_secs` (default 15 min) |

::: warning Guest visibility of source code & call privacy
When you share a chamber with a **Discuss** or **Collaborator** invite, the guest's voice calls can read non-ignored source files inside attached `project_dirs` (and any Git repo cloned into the chamber); for Discuss visitors, chamber-local `attachments/`, `articles/`, and `.knowledge/` are also excluded even if `project_dirs` overlaps the chamber. **Owner** and **Collaborator** calls always save **Call Summaries** and archived transcripts (collapsed into compact 1-line pills in Chat with a **"Follow up in Chat"** action, and browsable in full under the **top status header → Calls**). **Discuss (Visitor)** calls are **private to that visitor's invite token**: summaries and transcripts are stored in an isolated per-token table and shown only under **Your calls** inside that visitor's Voice + Feedback room — never written to the room stream, `<chamber>/calls/`, or visible to other visitors.
:::

When an Owner or Collaborator hangs up, Cryohub writes a **Call Summary** card into the room stream. Any TODOs recorded during the call appear explicitly under **New TODOs**, and the call transcript (capped at 250 turns or 64,000 characters) is archived under `<chamber>/calls/`. Discuss-only visitor calls are saved privately for that visitor under **Your calls** so guests can review their own conversations without cluttering the room stream or seeing internal dev chat.

## Agent-initiated calls (`cryo-agent call`)

A running chamber agent can ring the owner when it needs a fast decision or hits a blocker:

```bash
cryo-agent call \
  --subject "Distance-9 sweep diverged on node 4" \
  --brief "Two parameter fixes look viable; confirm whether to switch preconditioner before burning 6 GPU-hours." \
  --file logs/node4.err \
  --urgency urgent
```

What happens next:

1. **Ringing:** Cryohub checks `[outbound_calls]` guardrails (`enabled`, `min_interval_secs` cooldown, and `quiet_hours`), then rings the owner across all active channels:
   - **Open browser or app:** full-screen incoming call sheet with subject and brief.
   - **Android app (background / locked):** foreground call service wakes the screen with a native ringtone and Answer / Decline actions.
   - **macOS app (background / menu bar):** plays a chime, posts a Notification Center alert, bounces the Dock icon, and brings the window forward.
   - **Browser / iOS PWA:** delivers a **Web Push** alert (enable under **Settings → Background call ring**).
   - **Optional webhook:** sends an HTTP `POST` with a JSON `call_ring` payload (`chamber_id`, `chamber_name`, `request_id`, `subject`, `brief` up to 240 chars, `urgency`, `expires_at`, `expires_at_ms`) to `webhook_url`, with optional `Authorization: Bearer <webhook_bearer>`. Works directly with generic JSON webhook endpoints (or services like Pushover / Bark / Feishu through a small adapter). Because the payload includes the call subject and brief, use an authenticated endpoint or an unpredictable private topic if posting to a public relay such as `ntfy.sh`.
2. **Answered:** the Voice Room opens with the agent's brief and referenced `--file` paths already loaded so the voice assistant immediately explains the issue and delegates your decision back to the chamber agent.
3. **Declined or missed:** if you hang up, decline, or do not answer within `ring_timeout_secs` (default 90 s), Cryohub notifies the chamber and posts a concise **missed-call summary** card into the room stream — with buttons to **Call back** or **Dismiss**.

## Setup (`cryohub-voice.toml`) {#setup}

Voice settings live in `~/.config/cryo/cryohub-voice.toml` (or `$XDG_CONFIG_HOME/cryo/cryohub-voice.toml`), separate from `cryohub.toml` so API keys never appear in HTTP payloads or chamber files.

```bash
mkdir -p ~/.config/cryo
touch ~/.config/cryo/cryohub-voice.toml
chmod 600 ~/.config/cryo/cryohub-voice.toml
```

Paste a minimal config using **Doubao-Seed-Realtime** (Volcengine):

```toml
provider = "doubao"
max_visitor_call_secs = 900
max_collaborator_call_secs = 3600

[doubao]
api_key = "<your-doubao-seed-realtime-api-key>"
# model = "1.3.0.0"
# voice = "zh_female_vv_jupiter_bigtts"   # or e.g. bilingual voices supported by your endpoint

[search]
provider = "duckduckgo"                   # zero-key default; also "tavily" or "brave"

# Optional: richer post-call summaries via any OpenAI-compatible chat API
# [summarizer]
# base_url = "https://ark.cn-beijing.volces.com/api/v3"
# api_key = "<your-llm-api-key>"
# model = "<model-or-endpoint-id>"

[outbound_calls]
enabled = true
ring_timeout_secs = 90
min_interval_secs = 300
# quiet_hours = "23:00-08:00"
urgent_bypasses_quiet_hours = false
# webhook_url = "https://hooks.example.com/cryochamber-ring"
# webhook_bearer = "<optional-bearer-token>"
```

To use **Qwen-Omni-Realtime**, change the top-level `provider` to `"qwen"` and add a `[qwen]` section. The default endpoint is in Beijing. Use a DashScope API key for the endpoint's region.

```toml
provider = "qwen"

[qwen]
api_key = "<your-dashscope-api-key>"
model = "qwen3.5-omni-plus-realtime"
voice = "Jennifer"

[opening]
inbound = "Welcome to {chamber}. What would you like to discuss?"
owner = ""
outbound = "Calling from {chamber} about {subject}. {brief}"
```

### Multiple voice agents & automatic language switching

To offer multiple voice agents (for example **Doubao** for Chinese and **Qwen** for English, or multiple voices on the same provider), add `[[agents]]` entries with BCP-47 `languages`. Each entry inherits unset credentials and defaults from top-level `[doubao]` / `[qwen]` and `[opening]`, and can override `voice`, `model`, `[agents.opening]`, or provider-specific fields (`[agents.doubao]` / `[agents.qwen]`):

```toml
[doubao]
api_key = "<your-doubao-seed-realtime-api-key>"

[qwen]
api_key = "<your-dashscope-api-key>"

[[agents]]
id = "doubao-zh"
name = "Doubao"
provider = "doubao"
languages = ["zh"]

[[agents]]
id = "qwen-en"
name = "Jennifer"
provider = "qwen"
languages = ["en"]
voice = "Jennifer"

[agents.opening]
inbound = "Welcome to {chamber}. What would you like to discuss?"
```

When two or more voice agents are configured, the Agent Console defaults to **Auto (match language)** — picking the agent whose `languages` best match the caller's Console or browser language (falling back to the first `[[agents]]` entry on ties or unmatched languages). Callers can view or override the **Voice model** per chamber directly inside the chamber's **top status header** (shown read-only when 1 voice agent is configured or as a selector when `>= 2`; for Discuss Visitors, tapping the chamber header opens a minimal **Agent settings** sheet with **Voice model**), keeping hub `⚙️` Settings, the Voice Dock, and the active call screen uncluttered.

### Customize the opening

Both providers use the same optional `[opening]` settings (and each `[[agents]]` entry may override any slot via `[agents.opening]`). Changes apply on the next call. In the example above, invited callers hear the welcome line, the assistant waits for the owner to speak on inbound calls, and agent-initiated calls start with the subject and brief.

`owner` and `guest` override `inbound` for the owner and invited callers respectively. Agent-initiated calls use only `outbound`. Omit the settings to keep the built-in greetings (Chinese by default, or English for voice agents whose configured primary language is `en`). Set a line to `""` to listen first. All templates support `{chamber}`. Only `outbound` expands `{subject}` and `{brief}` (the first 180 characters of the brief). Qwen generates speech from a reading instruction, so its wording can vary.

Cryohub warns on startup if `cryohub-voice.toml` is group- or world-readable. For the full field list, see [Configuration → `cryohub-voice.toml`](/reference/configuration#cryohub-voice-toml).

::: tip Network & audio quality
Live Voice Rooms stream 16 kHz PCM microphone audio upstream and 24 kHz PCM assistant audio downstream over WebSockets. If your hub is behind a CDN proxy (such as Cloudflare orange-cloud) and you notice sluggish UI loads or voice latency, switching to **DNS-only** (direct to your reverse proxy) or connecting via **Tailscale** removes the extra proxy hop.
:::
