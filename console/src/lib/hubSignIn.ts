import { HubClient, type WhoAmI } from '../api/hubClient'
import type { AccessLevel } from '../api/types'
import { useAppStore } from '../store/appStore'
import { parseVoiceAgents } from './voiceAgent'
import { parseWorkerAgents } from '../api/agents'
import type { MessageKey } from './i18n'

/** Shown when a token no longer opens the hub — the invite-link case, which is
 * the one users actually hit (the owner revoked it, or it expired). */
export const INVALID_INVITE_REASON = 'This invite link is no longer valid.'

/** Shown when the `#invite=` fragment never looked like a token at all: a link
 * truncated by a chat client, a copy that lost half its characters. Distinct
 * from the revoked case, because the fix is different — ask for the link again. */
export const MALFORMED_INVITE_REASON = 'This invite link is not valid.'

/** Single i18n role label mapping shared by Settings and session-switch prompts. */
export function roleLabelKey(
  role: 'owner' | 'invite' | null | undefined,
  access?: AccessLevel | null,
): MessageKey {
  if (role === 'owner' || access === 'owner') return 'role.owner'
  return access === 'visitor' ? 'role.discuss' : 'role.collaborator'
}

/** Normalize a raw `/api/whoami` payload once for both browser and multi-hub app modes. */
export function parseWhoAmIIdentity(who: WhoAmI) {
  return {
    role: who.role,
    access: (who.access ?? (who.role === 'owner' ? 'owner' : 'collaborator')) as AccessLevel,
    capabilities: who.capabilities ?? {},
    voiceAgents: parseVoiceAgents(who.voice_agents),
    workerAgents: parseWorkerAgents(who.worker_agents),
    name: who.name,
    version: who.hub_version ?? null,
  }
}

/** Commit normalized `/api/whoami` identity metadata into browser-mode store fields. */
export function commitBrowserWhoami(who: WhoAmI): void {
  const store = useAppStore.getState()
  const id = parseWhoAmIIdentity(who)
  store.setHubRole(id.role)
  store.setHubAccess(id.access)
  store.setHubCapabilities(id.capabilities)
  store.setVoiceAgents(id.voiceAgents)
  store.setWorkerAgents(id.workerAgents)
  store.setHubVersion(id.version)
}

/** Commit a verified `/api/whoami` answer into the browser-mode store. */
export function applyHubWhoami(token: string, who: WhoAmI): void {
  useAppStore.getState().setCreds({ token, name: who.name ?? 'human', role: who.role })
  commitBrowserWhoami(who)
}

/**
 * Exchange a hub access token (owner or invite) for a signed-in session: ask
 * the hub who the bearer is, then store the identity it answered with.
 * Rejects when the token is rejected — callers decide how to say so, since the
 * invite-link path and the paste-a-token path word it differently.
 */
export async function signInWithHubToken(token: string): Promise<void> {
  const probe = new HubClient({ token })
  const who = await probe.whoami()
  applyHubWhoami(token, who)
}
