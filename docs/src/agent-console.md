# Agent Console

The **Agent Console** is the web surface `cryohub` serves — a voice-first,
installable app for talking to, reading, and steering every chamber the hub
knows about. Each chamber is a single flat room stream combining agent reports,
owner instructions, file attachments, call summaries, and live 1-on-1 **Voice
Rooms**, with workspace views and chamber controls a tap away.

It is **embedded in the `cryohub` binary**. There is nothing to install: start
the hub and open the URL it prints.

```bash
cryohub start        # http://127.0.0.1:8765
```

![The Agent Console showing a chamber's conversation, with an agent report, a table and a plot](images/agent-console.png)

## Signing in

`cryohub start` runs in **public mode**: every `/api` route needs a bearer
token, and the console shows a login screen. The first run creates the owner
token and prints it — that line is your login, so keep it:

```
Owner token (save it — or reprint later with `cryohub token owner`):
3f9c…
```

Two kinds of token open the console:

- **The owner token.** Printed by the first `cryohub start`, and reprintable
  any time with `cryohub token owner` (idempotent — the same secret). Paste it
  into *Access token*. This is you: full control of every chamber.
- **An invite link.** Someone with the owner token mints a link scoped to one
  chamber (with either **Discuss** or **Collaborate** access) and sends it to
  you. Opening the link *is* signing in — the token rides in the `#invite=`
  fragment, is stored, and is stripped from the address bar before anything
  else runs.

There are no accounts, passwords or e-mail. A token is the identity.

`cryohub start --no-public` opts out: no login, and the hub is open to whoever
can reach `127.0.0.1` (non-loopback binds are refused in open mode). Sharing
and invite links do not work in open mode.

## Owner surface vs. guest surface

| | Owner | Collaborator invite | Discuss (visitor) invite |
|---|---|---|---|
| Projects list | every chamber, with status dots, next wake, missed-call strip, Completed / Archived groups | only invited chamber(s), flat | only invited chamber(s), flat |
| Room stream | read, send text, upload files, open attachments | read, send text, upload files, open attachments | read stream & attachments (text composer hidden) |
| **Voice Room** | live voice call + read-only codebase/Git snapshot + web search + `add_todo` + `delegate_to_agent` | live voice call + read-only codebase + web search + `delegate_to_agent` | live voice call + read-only codebase + web search (no agent actions) |
| **Agent-initiated calls** | receives rings, answers, declines, calls back, or dismisses missed calls | never shown | never shown |
| **⋯ Chamber controls** (launch, stop, restart, archive, delete; **Workspace** `Plan · Notes · Todos · Log`, **Settings**) | yes | never shown | never shown |
| **Invite** (mint Discuss / Collaborate links, People with access, Remove) | yes | never shown | never shown |
| **+ New chamber**, *Refresh chambers*, *Show completed & archived* | yes | never shown | never shown |

The table is a UI decision on top of the real one: the hub classifies every
route **default-deny**. A guest calling an owner route directly — chamber
status, todos, lifecycle, call requests, token management — gets `403`
regardless of what the app draws, and a guest's live event stream never carries
log lines, outbound rings, or other chambers' messages.

## Creating and deleting a chamber

The owner-only **+ New chamber** sheet creates and starts a chamber in one
operation:

- **Name**: chamber directory name under `chamber_root`.
- **Agent**: defaults to the host-level `default_agent` from `cryohub.toml`,
  or pick another runner (`pi`, `opencode`, `claude`, `codex`, `kimi`, `agy`)
  for this chamber.
- **Git repository (optional)**: paste an `https://`, `http://`, or `ssh://`
  Git remote URL to clone the repo directly into the new chamber before
  scaffolding. If cloning fails, nothing partial is left behind.
- **API key (optional, folded)**: write a `[provider] env` key (and optional
  model for `opencode` / `pi`) into that chamber's `cryo.toml`.

The hub verifies that the chosen agent's executable is available before
creating anything. If scaffolding succeeds but the daemon cannot launch, the
new chamber remains available and the Console surfaces the start error so it
can be fixed and launched from **⋯ Chamber controls**.

To remove a chamber, open **⋯ Chamber controls → Delete chamber…** (owner-only).
The chamber daemon is stopped and unregistered from Cryohub; for chambers
created under `chamber_root`, you can also delete the directory on disk (externally
registered folders are only forgotten from the hub, never deleted).

## Voice Rooms

When [voice is configured](./reference/configuration.md#cryohub-voicetoml) on
the hub host, every chamber room gets a WeChat-style **voice-first bottom
dock**:

- Tap the **phone button** to start a live 1-on-1 full-duplex voice call with
  the chamber's voice assistant; tap the **keyboard button** to switch to the
  text composer (attachment upload stays accessible in both modes).
- Minimize a live call into a compact top bar so you can scroll the room stream
  or inspect **Visual Cards** (code snippets, files, search results) while
  continuing to talk.
- The voice assistant plays the **front-desk** role while the chamber's coding
  agent plays the **background engineer** role:
  - It starts informed by `plan.md`, `NOTES.md`, recent room messages, and (for
    owners) a live chamber status brief (daemon state, session number, next
    wake, pending TODOs) plus a read-only Git snapshot of the chamber and
    linked `project_dirs`.
  - It can inspect files/grep inside the chamber and `project_dirs` read-only
    (`.gitignore` + secret-file filtered) and run live web searches.
  - For **owners**, it can record follow-up reminders directly via `add_todo`
    (routed through the live daemon so `next_wake` updates immediately).
  - For **owners and collaborators**, it can hand coding or action tasks to the
    background chamber agent via `delegate_to_agent`.
- When the call ends, Cryohub saves the full transcript and posts a shared
  **Call Summary** back to the room stream — including an explicit **New
  TODOs** checklist for any TODOs created during the call.

## Agent-initiated calls & background ringing

When a chamber agent hits a blocker or needs a real-time human decision, it can
call the owner using [`cryo-agent call`](./reference/cli.md#agent-ipc-cryo-agent):

- **In an open Console**: an incoming call overlay rings with the subject,
  brief, and urgency. Answering launches the Voice Room preloaded with the
  agent's brief and referenced files; declining or letting the ring expire
  posts a concise **missed-call text brief** into the chamber stream so you can
  respond in text whenever you are free.
- **Missed-call strip & cards**: missed or declined calls appear on the home
  screen hotline strip and inside the room stream with **Call back** and
  **Dismiss** actions.
- **Background ringing**: enable **Settings → Background call ring** so your
  phone rings even when the Console is minimized or locked:
  - **Android native app**: runs a persistent foreground service
    (`CallMonitorService`) over authenticated SSE (honoring TLS certificate
    pins), triggers native ringtones and a full-screen incoming call screen,
    and lets you Answer or Decline directly from the lock screen.
  - **macOS native app**: stays resident in the menu bar when the window is
    closed, monitors owner hubs over authenticated SSE (honoring TLS pins),
    posts a macOS Notification Center alert, plays a bounded system chime,
    bounces the Dock icon, and brings the window to front so you can answer
    immediately.
  - **Browser / iOS PWA**: uses standard Web Push notifications (on iOS Safari,
    first *Add to Home Screen* and open the installed PWA, then enable
    **Background call ring** in Settings).
  - **External webhooks**: optionally configure `[outbound_calls].webhook_url`
    in `cryohub-voice.toml` to forward rings to ntfy, Bark, Pushover, Feishu,
    or your own endpoint.

Guardrails (enable/disable, ring timeout, cooldown between rings, quiet hours,
and urgent bypass) are configured under `[outbound_calls]` in
[`cryohub-voice.toml`](./reference/configuration.md#cryohub-voicetoml).

## Messages and attaching files

Every chamber uses one flat conversation stream. Message bodies support
Markdown — including tables and fenced code blocks — plus inline LaTeX between
single dollar signs and display LaTeX between double dollar signs. The Console
renders and sanitizes this content in the browser.

To attach files, use the paperclip, drop files onto the composer, or paste
files from the clipboard. You can stage up to 10 files per message, each no
larger than 25 MB. Image previews, upload progress, removal, and retry controls
appear before you send. A message may contain only attachments; text is
optional.

Sent files appear as download cards. Text files can be previewed inline; PDFs
use the browser's built-in viewer, with a download fallback when unavailable.

Uploaded files that are ready stay attached when a saved draft reloads. Files
still queued or uploading live only in the browser tab because the browser does
not persist their bytes. If the page reloads before an upload finishes, attach
those files again.

## Inviting someone to a chamber

1. Sign in with the owner token, open the chamber, tap **Invite** in its header.
2. Optionally name the person (blank becomes `guest-1`, `guest-2`, …; names are
   unique across the hub), choose **Discuss** (read-only voice & stream) or
   **Collaborate** (voice, text chat, uploads, and delegating tasks to the
   agent), then tap **Copy invite link**. The link is minted, scoped to that
   one chamber, and copied in a single gesture.
3. Send it. It is shown **once**; the hub does not show it again. Lost link,
   new link.
4. **People with access** on the same sheet lists every active link that
   reaches this chamber. **Remove** revokes one after a confirm: the link stops
   working immediately, the guest's open event stream ends, and their next
   request gets `401`, dropping them at the login screen with *"Your session is
   no longer valid — please sign in again."* (Opening the revoked link itself
   says *"This invite link is no longer valid."*)

Sharing needs public mode — on an open loopback hub the sheet says so instead
of minting a link nobody would need.

The same tokens can be managed from the CLI:

```bash
cryohub token create --name alice --chambers qec-decoders --access visitor
cryohub token create --name bob   --chambers qec-decoders --access collaborator
cryohub token list
cryohub token revoke alice
```

## Workspace & chamber settings

Open **⋯ Chamber controls** from a chamber's header to manage its lifecycle
(Launch, Stop, Restart, Archive, Delete) and open two detail views:

- **Workspace**: a single unified page with four tabs — **Plan** (view and edit
  `plan.md`), **Notes** (read-only `NOTES.md`), **Todos** (pending, active, and
  completed TODOs), and **Log** (session number, last-session summary, daily
  digests, and live log tail).
- **Settings**: change this chamber's **Agent** runner and inspect its linked
  **Project folders** (`project_dirs` from `cryo.toml`, shown read-only).

### Choosing which agent a chamber runs

Two dropdowns, both owner-only:

- **Settings → Default agent** is the host-wide default, saved to
  `default_agent` in `cryohub.toml`. It is the runner **new** chambers default
  to — in the console's *+ New chamber* sheet and in a plain `cryo init` on the
  same machine. Changing it never rewrites a chamber that already exists.
- **⋯ Chamber controls → Settings → Agent** is one chamber's own runner, saved
  to `agent` in that chamber's `cryo.toml`.

Both lists offer `pi`, `opencode`, `claude`, `codex`, `kimi`, and `agy`
(Antigravity CLI), plus whatever is currently saved — a hand-written command
like `pi --thinking high`, or a path to your own runner, stays selectable
rather than being quietly replaced. Anything else you want to run, write into
`cryo.toml` directly.

Saving either dropdown verifies that the command's executable is available on
the Hub host. An unavailable runner is rejected without changing the setting.

The daemon reads `cryo.toml` when it starts, so changing a **running**
chamber's agent takes effect on its next restart; the console says so when that
is the case. Saving also rewrites `cryo.toml`, which does not preserve comments
in that file.

### Editing a chamber's plan

**⋯ Chamber controls → Workspace → Plan → Edit plan** opens `plan.md` as
markdown source and writes it back. Owner-only.

Nothing has to be restarted: the agent is told to read `plan.md` at the top of
every session, so the next wake works from the new brief. Last write wins — the
console has no conflict dialog, because the chamber's own agent is instructed to
keep its running state in `NOTES.md`, which stays read-only here for the same
reason.

## Installing it on a phone or desktop

The console is a PWA. Once it is open in a browser:

- **Android / Chrome:** *⋮ → Add to Home screen* (or *Install app*), or install
  the [native Android APK](./install-app.md#android) for multi-hub accounts and
  native background call ringing.
- **iOS / Safari:** *Share → Add to Home Screen* (this also enables Web Push
  background call notifications in Settings).
- **macOS:** Chrome *Install*, Safari *File → Add to Dock*, or the native macOS
  app.

The browser PWA is bound to the hub that served it — one hub per install. The
native app lifts that limit, keeps several access links, and groups their
chambers under **Owned** and **Joined**; see [Installing the
app](./install-app.md). Updates to the browser PWA arrive automatically with
the hub: after a `cargo install cryochamber` upgrade and `cryohub restart`, the
open app detects the new Service Worker build and shows an *Update available ·
Reload* bar.

You can also file bug reports or feature requests anytime via **Settings → Send
feedback**, which opens the GitHub issues tracker.

## Public deployment (phone outside your network)

`cryohub` stays bound to loopback. To reach it from a phone on the go, put a
TLS-terminating reverse proxy in front of it. Public mode is already on, so
there is nothing to switch — just make sure you have the owner token.

```bash
cryohub start                # bearer auth on every /api route; prints the owner token on first run
cryohub token owner          # or reprint it later — it is your login
```

Caddy is the documented proxy. Copy this to `/etc/caddy/Caddyfile`, replace
the hostname (it needs an A/AAAA record pointing at the host *before* you
reload, or no certificate can be issued), and `systemctl reload caddy`:

```caddyfile
agents.example.com {
	encode zstd gzip
	reverse_proxy 127.0.0.1:8765
}
```

Caddy forwards WebSocket upgrades automatically for Voice Rooms as well as SSE
streams. The hub rejects any request whose `Host` header is neither loopback
nor a configured name — that is what stops DNS rebinding — and Caddy forwards
the public hostname by default, so allow it in `cryohub.toml`:

```toml
public_hosts = ["agents.example.com"]
```

(The alternative is `header_up Host 127.0.0.1` inside the `reverse_proxy`
block.) Then open `https://agents.example.com` on the phone, paste the owner
token or open an invite link, and *Add to Home Screen* — or add the hub in the
native Android app.

The console's own pages stay unauthenticated under `--public` — they are the
login screen. Everything under `/api` is behind the token.

In public mode every credential — guests and the owner alike — is throttled on
sends and uploads to a burst of 5 and 10 per minute; past that the hub answers
`429` with a `Retry-After` header. Inbox sends can wake an agent and uploads
use the owner's disk, so the limit keeps an invite link from running up the
owner's bill or filling the chamber with files.

## Serving a build from somewhere else (`console_dir`)

You never need this to use the console. It exists for development and for
running a console build that is newer or different from the one embedded in
the binary:

```toml
# ~/.config/cryo/cryohub.toml
console_dir = "/home/alice/src/cryochamber/console/dist"
```

The path must be **absolute** (the hub canonicalizes it from the service
process's working directory, which launchd/systemd choose). `make
console-build` produces `console/dist/`; `cryohub restart` picks it up.
`cryohub status` prints which source is live — `Console: embedded` or
`Console: <path> (present|missing)`.

The hub serves `index.html` for `/` and any client-side route, hashed assets
from `/assets/` with immutable caching, and never lets a request name a file
outside the console directory. `/api` is untouched.

## What is stored on the device

In a browser, the access token, the name the hub knows you by, a per-chamber
read watermark, text drafts, ready attachment references, and a small cache of
recent messages are stored in `localStorage` for the hub's origin. Queued and
in-progress file bytes are not stored. Logging out clears the stored data. In
the native app, hub tokens are kept in OS-protected credential storage (Android
Keystore / macOS Keychain) rather than `localStorage`. Message bodies are
rendered client-side and sanitized before they reach the DOM.
