import { HubClient, type WhoAmI } from '../api/hubClient'
import { useAppStore } from '../store/appStore'
import { parseVoiceAgents } from './voiceAgent'
import { parseWorkerAgents } from '../api/agents'

/** Shown when a token no longer opens the hub — the invite-link case, which is
 * the one users actually hit (the owner revoked it, or it expired). */
export const INVALID_INVITE_REASON = 'This invite link is no longer valid.'

/** Shown when the `#invite=` fragment never looked like a token at all: a link
 * truncated by a chat client, a copy that lost half its characters. Distinct
 * from the revoked case, because the fix is different — ask for the link again. */
export const MALFORMED_INVITE_REASON = 'This invite link is not valid.'

/** Commit a verified `/api/whoami` answer into the browser-mode store. */
export function applyHubWhoami(token: string, who: WhoAmI): void {
  const store = useAppStore.getState()
  const access = who.access ?? (who.role === 'owner' ? 'owner' : 'collaborator')
  store.setCreds({ token, name: who.name ?? 'human', role: who.role })
  store.setHubRole(who.role)
  store.setHubAccess(access)
  store.setHubCapabilities(who.capabilities ?? {})
  store.setVoiceEnabled(who.voice_enabled === true)
  store.setVoiceAgents(parseVoiceAgents(who.voice_agents))
  store.setWorkerAgents(parseWorkerAgents(who.worker_agents))
  store.setHubVersion(who.hub_version ?? null)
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
