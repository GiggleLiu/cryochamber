import { HubClient } from '../api/hubClient'
import { HubRouter } from '../api/hubRouter'
import { useAppStore } from '../store/appStore'
import { MemoryHubsBackend, parseHubAccounts, type HubAccount, type HubsBackend } from '../store/hubs'
import { normalizeHubUrl } from './hubKeys'
import { parseVoiceAgents } from './voiceAgent'
import { parseWorkerAgents } from '../api/agents'

/** Everything app mode needs from the shell it runs in, resolved once at start:
 * where the hub list lives, and how to reach a hub. Plan 2 swaps in the Tauri
 * store and a trust-aware transport; tests hand in fakes. */
export interface AppRuntime {
  backend: HubsBackend
  transportFor(hub: HubAccount): typeof fetch
}

let runtime: AppRuntime | null = null

/** Called by the shell before the first render. */
export function setAppRuntime(rt: AppRuntime): void {
  runtime = rt
}

/** The runtime, or a browser-safe placeholder. The placeholder is only ever
 * reached under `isTauri()`, so a production browser build never sees it: it
 * exists so a test (or a `tauri dev` bundle without the store) still boots. */
export function appRuntime(): AppRuntime {
  if (!runtime) {
    runtime = { backend: new MemoryHubsBackend(), transportFor: () => fetch }
  }
  return runtime
}

/** One client per hub: its own origin, its own token, its own transport. A 401
 * is that hub's problem alone — it is noted on the hub's row and its liveness
 * drops, rather than signing the whole app out the way browser mode does. */
export function makeClientFactory(rt: AppRuntime): (hub: HubAccount) => HubClient {
  return (hub) =>
    new HubClient({
      token: hub.token,
      baseUrl: hub.url,
      fetch: rt.transportFor(hub),
      onAuthFailure: () => {
        const store = useAppStore.getState()
        // Ignore a delayed 401 from a removed, re-pinned, or superseded hub.
        const current = store.hubs.find((h) => h.id === hub.id)
        if (
          !current ||
          current.token !== hub.token ||
          current.url !== hub.url ||
          JSON.stringify(current.trust) !== JSON.stringify(hub.trust)
        ) {
          return
        }
        store.markHubAuthFailed(hub.id)
        // Without this the row stays pinned at "connecting" forever: the event
        // loop's own reconnects also 401, and nothing else moves it.
        store.setConnectionForHub(hub.id, 'offline')
      },
    })
}

/** Shown on the Add Hub screen when the stored list could not be read. The
 * warning is the point: an empty list here is indistinguishable from a first
 * run, and adding a hub over it writes a new list where one already exists. */
export const HUB_LOAD_ERROR =
  'Could not read this device’s saved hubs. Adding a hub here replaces the saved list.'

/**
 * App-mode boot: read the remembered hubs, enter app mode over them, then ask
 * each hub who our token is. The identity refresh is fire-and-forget — the
 * list is already on screen from the per-hub caches, and a hub that is down
 * must not hold up the ones that are not.
 *
 * A store that cannot be read still enters app mode, with no hubs and the
 * reason on screen: staying in browser mode would leave the window on a blank
 * Add Hub screen that explains nothing, behind an unhandled rejection.
 */
let nextIdentityProbeSeq = 0
const latestIdentityProbeByFp = new Map<string, number>()
const syncedIdentityFps = new Set<string>()

/** Non-reversible 64-bit FNV-1a token digest so module-level sync sets never
 * retain raw bearer credentials in memory. */
function digestSecret(secret: string): string {
  let h1 = 0x811c9dc5
  let h2 = 0x9e3779b1
  for (let i = 0; i < secret.length; i++) {
    const c = secret.charCodeAt(i)
    h1 = Math.imul(h1 ^ c, 0x01000193) >>> 0
    h2 = Math.imul(h2 ^ (c + i), 0x85ebca6b) >>> 0
  }
  return `${h1.toString(16).padStart(8, '0')}${h2.toString(16).padStart(8, '0')}`
}

/** Identity fingerprint for a remembered hub account so delayed `/api/whoami`
 * responses from a removed, re-pinned, or token-rotated entry are ignored. */
export function hubIdentityFingerprint(hub: HubAccount): string {
  return `${hub.id}\0${hub.url}\0${digestSecret(hub.token)}\0${JSON.stringify(hub.trust)}`
}

export function isHubIdentitySynced(hub: HubAccount): boolean {
  return syncedIdentityFps.has(hubIdentityFingerprint(hub))
}

export function isHubIdentityProbeInFlight(hub: HubAccount): boolean {
  return latestIdentityProbeByFp.has(hubIdentityFingerprint(hub))
}

/** Drop cached sync/probe entries for hubs that were removed or replaced. */
export function pruneSyncedHubIdentities(activeHubs: HubAccount[]): void {
  const active = new Set(activeHubs.map(hubIdentityFingerprint))
  for (const fp of Array.from(syncedIdentityFps)) {
    if (!active.has(fp)) syncedIdentityFps.delete(fp)
  }
  for (const fp of Array.from(latestIdentityProbeByFp.keys())) {
    if (!active.has(fp)) latestIdentityProbeByFp.delete(fp)
  }
}

export function clearSyncedHubIdentities(): void {
  latestIdentityProbeByFp.clear()
  syncedIdentityFps.clear()
}

/** Refresh one app-mode hub's `/api/whoami` identity, capabilities, and
 * voice/worker catalogs. Tracks the latest probe generation per account so a
 * superseded boot or pre-reconnect response can never overwrite newer state. */
export async function refreshAppHubIdentity(
  hub: HubAccount,
  client: HubClient,
): Promise<boolean> {
  const expectedFp = hubIdentityFingerprint(hub)
  const seq = ++nextIdentityProbeSeq
  latestIdentityProbeByFp.set(expectedFp, seq)
  try {
    const who = await client.whoami()
    if (latestIdentityProbeByFp.get(expectedFp) !== seq) {
      return false
    }
    latestIdentityProbeByFp.delete(expectedFp)
    const store = useAppStore.getState()
    const current = store.hubs.find((h) => h.id === hub.id)
    if (!current || hubIdentityFingerprint(current) !== expectedFp) {
      return false
    }
    const name = who.name ?? current.name
    const identity = {
      role: who.role,
      access: who.access ?? (who.role === 'owner' ? 'owner' : 'collaborator'),
      capabilities: who.capabilities ?? {},
      voiceAgents: parseVoiceAgents(who.voice_agents),
      workerAgents: parseWorkerAgents(who.worker_agents),
      name: who.name,
      version: who.hub_version ?? null,
    }
    syncedIdentityFps.add(expectedFp)
    store.setHubIdentity(hub.id, identity)
    // Only a changed answer is written back: `addHub` rebuilds the router,
    // which restarts every hub's event loop — a needless cost on a boot
    // where the hub said what the file already holds.
    if (who.role !== current.role || name !== current.name) {
      store.addHub({ ...current, role: who.role, name }, identity).catch(() => {})
    }
    return true
  } catch {
    if (latestIdentityProbeByFp.get(expectedFp) !== seq) {
      return false
    }
    latestIdentityProbeByFp.delete(expectedFp)
    syncedIdentityFps.delete(expectedFp)
    return false
  }
}

export async function bootApp(rt: AppRuntime): Promise<void> {
  let hubs: HubAccount[] = []
  let loadError: string | null = null
  try {
    hubs = parseHubAccounts(await rt.backend.load())
  } catch {
    loadError = HUB_LOAD_ERROR
  }
  const makeClient = makeClientFactory(rt)
  useAppStore.getState().initApp(hubs, rt.backend, makeClient, Boolean(loadError))
  if (loadError) useAppStore.setState({ loginReason: loadError })
  const router = useAppStore.getState().client
  for (const hub of hubs) {
    const hubClient =
      router instanceof HubRouter ? (router.forHub(hub.id) ?? makeClient(hub)) : makeClient(hub)
    void refreshAppHubIdentity(hub, hubClient).then((ok) => {
      const s = useAppStore.getState()
      const retryClient = s.client instanceof HubRouter ? s.client.forHub(hub.id) : undefined
      if (
        !ok &&
        retryClient &&
        s.connectionByHub[hub.id] === 'live' &&
        !s.authFailedHubs.includes(hub.id) &&
        !s.pinFailedHubs.includes(hub.id) &&
        !isHubIdentitySynced(hub) &&
        !isHubIdentityProbeInFlight(hub)
      ) {
        void refreshAppHubIdentity(hub, retryClient)
      }
    })
  }
}

/** The access-link token grammar, as App.tsx's `takeInviteToken` reads it. */
const INVITE_TOKEN_RE = /^[0-9a-f]{32,}$/

/** A link Android can route straight to the app. The admin token stays in the
 * fragment, matching browser invite links, instead of becoming a query value
 * that a server or proxy might log. */
export function appAccessLink(url: string, token: string): string {
  const link = new URL('cryochamber://add')
  link.searchParams.set('hub', normalizeHubUrl(url))
  link.hash = `invite=${token}`
  return link.toString()
}

/** Try parsing a single candidate URL as an invite or `cryochamber://add` link. */
function parseInviteUrlCandidate(candidate: string): { url: string; token: string } | null {
  let parsed: URL
  try {
    parsed = new URL(candidate.trim())
  } catch {
    return null
  }
  if (!parsed.hash.startsWith('#invite=')) return null
  const token = parsed.hash.slice('#invite='.length)
  if (!INVITE_TOKEN_RE.test(token)) return null
  try {
    if (parsed.protocol === 'cryochamber:' && parsed.hostname === 'add') {
      const hub = parsed.searchParams.get('hub')
      return hub ? { url: normalizeHubUrl(hub), token } : null
    }
    if (parsed.protocol === 'http:' || parsed.protocol === 'https:') {
      return {
        url: normalizeHubUrl(`${parsed.protocol}//${parsed.host}${parsed.pathname}`),
        token,
      }
    }
  } catch {
    return null
  }
  return null
}

const EMBEDDED_INVITE_RE = /(?:cryochamber:\/\/add\?[^\s<>'")]+|https?:\/\/[^\s<>'")]+)#invite=[0-9a-f]{32,}/gi

/**
 * A browser invite link, `cryochamber://add` app link, or Android shared text
 * (including `data:text/plain,...` URIs or messages with surrounding prose),
 * split into the hub it points at and the token it carries. Anything else is
 * `null`, so the caller can leave the form alone.
 */
export function parseInviteLink(text: string): { url: string; token: string } | null {
  let raw = text.trim()
  if (!raw) return null
  // Android `ACTION_SEND` text/plain intents can arrive as `data:text/plain,...`.
  const dataPrefix = /^data:text\/plain(?:;[^,]*)?,/i.exec(raw)
  if (dataPrefix) {
    const payload = raw.slice(dataPrefix[0].length)
    try {
      raw = decodeURIComponent(payload).trim()
    } catch {
      raw = payload.trim()
    }
  }
  const direct = parseInviteUrlCandidate(raw)
  if (direct) return direct
  for (const match of raw.matchAll(EMBEDDED_INVITE_RE)) {
    const trimmed = match[0].replace(/[.,!?;:)\]]+$/, '')
    const parsed = parseInviteUrlCandidate(trimmed)
    if (parsed) return parsed
  }
  return null
}
