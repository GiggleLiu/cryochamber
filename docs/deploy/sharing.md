# Sharing & permissions

Cryohub lets you share a **single chamber** with a colleague or collaborator without exposing your other chambers, host configuration, or owner controls.

::: info Requires public mode & remote reachability
Invite links require bearer auth (`public = true`, the default) and a hub address your guest can reach (see [Deploy Cryohub](/deploy/self-hosting)). Sharing is disabled in open loopback mode (`--no-public`).
:::

## Access tiers

| Surface | Owner | Collaborator invite | Discuss invite |
| --- | --- | --- | --- |
| **Projects list** | All chambers (status dots, next wake, missed calls, Completed / Archived) | Invited chamber(s) only (with basic running dot & next wake) | Invited chamber(s) only (with basic running dot & next wake) |
| **Room stream** | Read, send text, upload files, open attachments & `articles/` / `.knowledge/` artifacts | Read, send text, upload files, open attachments & `articles/` / `.knowledge/` artifacts | Read stream, shared call summaries, attachments & `articles/` / `.knowledge/` artifacts + lightweight text feedback input (never wakes coding agent) |
| **Voice Room — room & code** | Full-duplex voice + recent messages + read-only `project_dirs` & cloned repo + web search | Full-duplex voice + recent messages + read-only `project_dirs` & cloned repo + web search | Full-duplex voice + recent messages + read-only `project_dirs` & cloned repo + web search |
| **Voice Room — private & actions** | `plan.md`, `NOTES.md`, TODOs, live status, Git snapshot + `add_todo` + `delegate_to_agent` (calls recorded to room summary) | `delegate_to_agent` (no private chamber files or `add_todo`; calls recorded to room summary) | Private/ephemeral call (not saved to room stream or transcripts); `submit_feedback` saves private notes for the owner |
| **Agent-initiated calls** | Receives rings, answers, declines, calls back, dismisses | Hidden | Hidden |
| **⋯ Chamber controls** | Start, Stop, Restart, Archive, Delete, Workspace (`Plan · Notes · Todos · Feedback · Log`), Settings | Hidden | Hidden |
| **Invite management** | Mint & revoke links, inspect people with access | Hidden | Hidden |
| **+ button** | Opens **New chamber** sheet | Opens guidance sheet to connect or set up your own Cryohub | Opens guidance sheet to connect or set up your own Cryohub |

::: warning What invited guests can read
Inviting someone to a chamber grants read-only access to:
- Room messages, uploaded attachments, shared **Call Summaries** and archived call transcripts, and chamber artifacts under `articles/` and `.knowledge/`.
- Basic chamber liveness (`running` / `agent_running`) and next-wake time shown in the Projects list.
- Non-ignored source files inside attached `project_dirs` (including any Git repository cloned into the chamber) via Voice Room tools.

The detailed status endpoint, `plan.md`, `NOTES.md`, TODOs, logs, and Git snapshots remain owner-only.
:::

Permissions are enforced server-side with **default-deny routing**: owner-only endpoints (lifecycle, status, TODOs, feedback review/triage, tokens) return `403`, out-of-scope chambers return `404` so chamber existence is not leaked, voice WebSocket upgrades use a single-use ticket minted over the bearer-authenticated API, and guest SSE streams never carry log lines, outbound rings, or messages from other chambers.

## Minting and revoking invites

### From the Console

1. Sign in as owner, open the chamber, and tap **Invite** in the header.
2. Optionally enter a label (blank becomes `guest-1`, `guest-2`, …; names are unique per hub).
3. Choose **Discuss** (read-only voice & stream) or **Collaborator** (voice, text chat, attachments, and `delegate_to_agent`), then tap **Copy invite link**.
4. Send the link. The secret is shown **once** — if lost, mint a new link.
   - Opening the link in a browser signs the guest directly into that chamber.
   - Pasting it into the native app's **Add hub → Admin or invite link** field imports the address and token in one step.
5. **People with access** on the same sheet lists every active invite for the chamber. **Remove** revokes access immediately: active SSE streams close and the guest's next request receives `401`.

### From the CLI

Pass the chamber's canonical absolute path (or its percent-encoded hub ID) to `--chambers` — a bare display name does not match a registered chamber:

```bash
# Run from inside the chamber directory (or pass its absolute path)
cryohub token create --name alice --chambers "$(pwd -P)" --access visitor

# Mint a Collaborator invite
cryohub token create --name bob --chambers "$(pwd -P)" --access collaborator

# List active and revoked invites (never prints secrets)
cryohub token list

# Revoke immediately
cryohub token revoke alice
```

## Creating your own chambers after joining an invite

If you joined someone else's chamber via an invite link and want to create your own chambers, tap **+** in the top bar. Invite links are intentionally scoped to the shared chamber, so creating chambers requires your own **Cryohub** running with an owner token — follow [Getting started](/guide/getting-started) to spin up your own hub and add it alongside any joined chambers.
