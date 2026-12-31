# Sharing & permissions

Cryohub lets you share a **single chamber** with a colleague or collaborator without exposing your other chambers, host configuration, or owner controls.

::: info Requires public mode & remote reachability
Invite links require bearer auth (`public = true`, the default) and a hub address your guest can reach (see [Deploy Cryohub](/deploy/self-hosting)). Sharing is disabled in open loopback mode (`--no-public`).
:::

## Access tiers

| Surface | Owner | Collaborator invite | Discuss invite |
| --- | --- | --- | --- |
| **Projects list** | All chambers (status dots, next wake, missed calls, Completed / Archived) | Invited chamber(s) only (with basic running dot & next wake) | Invited chamber(s) only (basic running dot; no internal dev message previews) |
| **Room view** | Dev Chat (with compact collapsible call pills & muted system notices), attachments, `articles/` / `.knowledge/` | Shared Dev Chat (with compact collapsible call pills, `"Follow up in Chat"`, attachments & artifacts) | Dedicated **Voice + Feedback + Your calls** guest room (prominent Call button, private feedback box, and own private call history; internal dev messages & attachments are hidden and blocked with `403`) |
| **Voice Room — context & code** | Full-duplex voice + recent messages + live status & TODOs + read-only `project_dirs` & cloned repo + web search | Full-duplex voice + recent messages + worker status & open TODOs + read-only `project_dirs` & cloned repo + web search | Full-duplex voice + read-only `project_dirs` & cloned repo + web search (no internal dev chat history, TODOs, or chamber artifacts) |
| **Voice Room — private & actions** | `AGENTS.md`, TODOs, live status, Git snapshot + `add_todo` (`"now"` or scheduled `at`, with `cryo-agent call` callbacks); call summary always saved to room | `add_todo` (immediate `"now"` only) + read-only worker status/TODOs (no `AGENTS.md`, Git snapshot, or `cryo-agent call`); call summary always saved to room | Private call saved strictly to that visitor's own **Your calls** history (`visitor_calls`); `submit_feedback` saves private notes for the owner |
| **Agent-initiated calls** | Receives rings, answers, declines, calls back, dismisses | Hidden | Hidden |
| **Status & settings** | **Top status header:** live State, Start/Stop/Restart/Archive, flat `Worker agent`, `Voice model`, `Diagnostics (agent.log)`, and `Todos · Feedback`; **⋯ Settings:** Project folders, Config details, Danger zone (Reset/Delete) | **Top status header** (read-only): live Worker status (`Working` / `Asleep` / `Stopped`, session, next wake), `Voice model` (if configured), and `Todos` | Header **Voice model** (if configured) |
| **Invite management** | Mint & revoke links, inspect people with access | Hidden | Hidden |
| **+ button** | Opens **New chamber** sheet | Opens guidance sheet to connect or set up your own Cryohub | Opens guidance sheet to connect or set up your own Cryohub |

::: warning What invited guests can read
- **Collaborator invites** can read and write room messages, view live worker status and scheduled **TODOs** (via the **top status header** and Voice Room tools), queue immediate work (`add_todo`), read/upload attachments, view shared **Call Summaries** / transcripts, read chamber artifacts (`articles/`, `.knowledge/`), and read non-ignored source files in attached `project_dirs` via Voice Room tools.
- **Discuss (Visitor) invites** see only the **Voice + Feedback + Your calls** guest room (their own private call history via `/my-calls` strictly isolated per token) and read-only non-ignored source files in attached `project_dirs` via Voice Room tools — internal dev messages, TODOs, other people's calls, attachments, `articles/`, `.knowledge/`, and room transcripts are blocked server-side (`403` on HTTP reads; excluded from voice file tools), and `NewMessage` events are filtered out of their SSE stream and live voice sessions.

The detailed status endpoint (`GET /status`), `AGENTS.md`, `agent.log`, lifecycle/settings actions, visitor feedback triage, and Git snapshots remain strictly owner-only.
:::

Permissions are enforced server-side with **default-deny routing**: owner-only endpoints (lifecycle, `GET /status`, feedback review/triage, tokens) return `403`, Discuss Visitor requests to internal dev routes (`/messages`, `/todos`, `/files/{name}`, `/file`, `/send`, `/uploads`) return `403`, out-of-scope chambers return `404` so chamber existence is not leaked, voice WebSocket upgrades use a single-use ticket minted over the bearer-authenticated API, and guest SSE streams filter out log lines, outbound rings, other chambers, and (for Discuss Visitors) all `NewMessage` events.

## Minting and revoking invites

### From the Console

1. Sign in as owner, open the chamber, and tap **Invite** in the header.
2. Optionally enter a label (blank becomes `guest-1`, `guest-2`, …; names are unique per hub).
3. Choose **Discuss** (private Voice + Feedback + own call history room with no dev chat access) or **Collaborator** (voice, text chat, worker status & TODOs, attachments, and immediate `add_todo`), then tap **Copy invite link**.
4. Send the link. The secret is shown **once** — if lost, mint a new link.
   - Opening the link in a browser signs the guest directly into that chamber (or prompts to switch sessions if the browser is already signed in under a different token).
   - Pasting it into the native app's **Add hub → Admin or invite link** field imports the address and token in one step.
5. **People with access** on the same sheet lists every active invite for the chamber. **Remove** revokes access immediately: active SSE streams close and the guest's next request receives `401`.

### From the CLI

Pass the chamber slug or ID to `--chambers`:

```bash
# Mint a Discuss (visitor) invite
cryohub token create --name alice --chambers my-chamber --access visitor

# Mint a Collaborator invite
cryohub token create --name bob --chambers my-chamber --access collaborator

# List active and revoked invites (never prints secrets)
cryohub token list

# Revoke immediately
cryohub token revoke alice
```

## Creating your own chambers after joining an invite

If you joined someone else's chamber via an invite link and want to create your own chambers, tap **+** in the top bar. Invite links are intentionally scoped to the shared chamber, so creating chambers requires your own **Cryohub** running with an owner token — follow [Getting started](/guide/getting-started) to spin up your own hub and add it alongside any joined chambers.
