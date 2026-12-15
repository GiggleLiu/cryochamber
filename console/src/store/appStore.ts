import { create } from 'zustand'
import { HubClient } from '../api/hubClient'
import { HubRouter, type ConsoleClient } from '../api/hubRouter'
import {
  messageKey,
  type AccessLevel,
  type Chamber,
  type ChamberMessage,
  type Credentials,
  type IncomingCall,
  type MissedCallSummary,
} from '../api/types'
import { chamberKey, legacyHubIdFor, splitChamberKey } from '../lib/hubKeys'
import type { HubAccount, HubsBackend } from './hubs'
import { saveCredentials, clearCredentials } from './auth'
import {
  loadCachedState,
  saveCachedStateDebounced,
  cancelPendingCachedState,
  clearCachedState,
  cacheKey,
  CACHE_PREFIX,
  type CachedState,
} from './cache'
import { accountKey } from '../lib/account'
import { resetChamberEvents } from './chamberEvents'
import { writeViewHash } from '../lib/hashRoute'
import { discardPrewarmedVoiceAudio, prewarmVoiceAudio } from '../lib/voiceSession'
import { cleanupWebPushOnLogout, closeSwCallNotifications } from '../lib/webPush'
import {
  cancelAndroidCallNotification,
  loadAndroidBgRingPref,
  saveAndroidBgRingPref,
} from '../lib/androidBgRing'

const RESOLVED_CALL_TTL_MS = 15 * 60 * 1000

function callHubId(call: Pick<IncomingCall, 'chamberId'>): string {
  return splitChamberKey(call.chamberId).hubId
}

function scopedCallKey(hubId: string, requestId: string): string {
  return `${hubId}::${requestId}`
}

function sortIncomingCalls(list: IncomingCall[]): IncomingCall[] {
  return [...list].sort((a, b) => {
    if (a.urgency !== b.urgency) return a.urgency === 'urgent' ? -1 : 1
    return (a.createdAt || '').localeCompare(b.createdAt || '') || a.requestId.localeCompare(b.requestId)
  })
}

function pruneResolvedCallIds(map: Record<string, number>, now = Date.now()): Record<string, number> {
  const next: Record<string, number> = {}
  for (const [k, ts] of Object.entries(map)) {
    if (now - ts < RESOLVED_CALL_TTL_MS) next[k] = ts
  }
  return next
}

function statusFromClaimReason(
  reason?: string,
): 'claimed' | 'completed' | 'declined' | 'missed' | null {
  switch (reason) {
    case 'answered':
    case 'claimed':
      return 'claimed'
    case 'completed':
      return 'completed'
    case 'declined':
      return 'declined'
    case 'expired':
    case 'missed':
      return 'missed'
    default:
      return null
  }
}

function patchCallRequestStatus(
  messagesByChamber: Record<string, ChamberMessage[]>,
  requestId: string,
  status: 'ringing' | 'claimed' | 'completed' | 'declined' | 'missed',
  chamberId?: string,
): Record<string, ChamberMessage[]> {
  if (!requestId) return messagesByChamber
  const targets = chamberId
    ? messagesByChamber[chamberId]
      ? [chamberId]
      : []
    : Object.keys(messagesByChamber)
  let updated: Record<string, ChamberMessage[]> | null = null
  for (const cid of targets) {
    const list = messagesByChamber[cid]
    if (!list) continue
    let changed = false
    const nextList = list.map((m) => {
      if (m.callRequest?.request_id !== requestId) return m
      if (m.callRequest.status === status) return m
      changed = true
      return { ...m, callRequest: { ...m.callRequest, status } }
    })
    if (changed) {
      if (!updated) updated = { ...messagesByChamber }
      updated[cid] = nextList
    }
  }
  return updated ?? messagesByChamber
}

function sameMissedCall(
  a: MissedCallSummary | null | undefined,
  b: MissedCallSummary | null | undefined,
): boolean {
  if (!a && !b) return true
  if (!a || !b) return false
  return (
    a.requestId === b.requestId &&
    a.subject === b.subject &&
    a.urgency === b.urgency &&
    a.createdAt === b.createdAt
  )
}

function reconcileCallRequestStatuses(
  chamberId: string,
  list: ChamberMessage[],
  known: Record<string, 'claimed' | 'completed' | 'declined' | 'missed'>,
): ChamberMessage[] {
  const hubId = splitChamberKey(chamberId).hubId
  let changed = false
  const next = list.map((m) => {
    const cr = m.callRequest
    if (!cr?.request_id) return m
    const override = known[scopedCallKey(hubId, cr.request_id)]
    if (!override) return m
    // Never let a stale history fetch revert a terminal status back to ringing/claimed.
    if (cr.status === 'ringing' || (cr.status === 'claimed' && override !== 'claimed')) {
      changed = true
      return { ...m, callRequest: { ...cr, status: override } }
    }
    return m
  })
  return changed ? next : list
}

/** Per account: whether the projects list shows the completed and archived
 * folds. A name is reusable and a token is not, so the preference is keyed on
 * the token like every other per-account store. */
const SHOW_COMPLETED_PREFIX = 'agent-console.show-archived.'
const APP_SHOW_COMPLETED_KEY = 'agent-console.app.show-archived'

/** The fields a status refresh is allowed to carry: liveness only. Name and
 * ordering belong to the index read, not to a status event. */
const LIVENESS_FIELDS = [
  'running',
  'agentRunning',
  'nextWakeDisplay',
  'completed',
  'archived',
  'hasOpenQuestion',
  'hasMissedCall',
  'latestMissedCall',
] as const satisfies ReadonlyArray<keyof Chamber>

export interface ActiveCallBarSnapshot {
  chamberId: string
  chamberName: string
  hubLabel?: string
  phase: string
  statusText: string
  startedAtMs: number | null
  endedElapsed: number | null
  muted: boolean
  warning: string | null
  handoffNote: string | null
}

export const AUTH_LOGOUT_REASON = 'Your session is no longer valid — please sign in again.'
export const ACCESS_REVOKED_NOTICE = 'You no longer have access to this chamber.'

export type View = { name: 'projects' } | { name: 'conversation'; chamberId: string }
export type Connection = 'live' | 'connecting' | 'offline'
export type HubRole = 'owner' | 'invite'

/** A message the user sent that the thread has not shown back yet. `sending`
 * → in flight; `sent` → the hub took it and minted `serverId`, waiting for
 * that id to arrive through the stream or the next fetch; `failed` → retry is
 * the user's (no idempotency key on the hub, so never automatic). */
export interface OutboxItem {
  clientId: number
  chamberId: string
  body: string
  state: 'sending' | 'sent' | 'failed'
  serverId: string | null
  /** Why the last attempt failed, in the hub's own words — `null` when it
   * never failed, or failed with nothing worth showing (a synthesized
   * `HTTP 502` tells the user less than "Failed" already does). */
  error: string | null
}

function byKey(a: ChamberMessage, b: ChamberMessage): number {
  const ka = messageKey(a)
  const kb = messageKey(b)
  return ka < kb ? -1 : ka > kb ? 1 : 0
}

/** Dedupe by id, order by messageKey. */
function mergeMessages(...lists: ChamberMessage[][]): ChamberMessage[] {
  const byId = new Map<string, ChamberMessage>()
  for (const list of lists) for (const m of list) if (!byId.has(m.id)) byId.set(m.id, m)
  return [...byId.values()].sort(byKey)
}

/** The name that makes a bubble "mine" in this chamber: the hub the chamber
 * lives on names our token, and two hubs can name the same person differently.
 * Browser mode splits to `''`, which no hub ever fills, so the answer is the
 * one `selfName` the session signed in with. */
export function selfNameFor(
  s: Pick<AppState, 'selfName' | 'selfNameByHub'>,
  chamberKey: string,
): string {
  return s.selfNameByHub[splitChamberKey(chamberKey).hubId] ?? s.selfName
}

/** Unread = messages above this chamber's read watermark from anyone but us.
 * No watermark means the chamber was never opened on this device: only what
 * arrived live since (the cached list) counts, which is what a cold boot showed
 * before too. */
export function unreadCount(
  s: Pick<AppState, 'messagesByChamber' | 'lastReadByChamber' | 'selfName' | 'selfNameByHub'>,
  chamberId: string,
): number {
  const mark = s.lastReadByChamber[chamberId] ?? ''
  const me = selfNameFor(s, chamberId)
  let n = 0
  for (const m of s.messagesByChamber[chamberId] ?? []) {
    if (m.sender !== me && messageKey(m) > mark) n += 1
  }
  return n
}

/** Which hub a row belongs to, and the only place that answer is spelled out:
 * `c.hubId ?? splitChamberKey(c.id).hubId`. A row the router stamped says so
 * itself; a browser row (and every row a pre-multi-hub cache holds) says
 * nothing, and its key carries no hub prefix either — both answer `''`.
 * Anything grouping or filtering chambers by hub must come through here rather
 * than read `hubId` directly, which is what keeps the field safely optional. */
export function hubIdOf(c: Chamber): string {
  return c.hubId ?? splitChamberKey(c.id).hubId
}

/** The app is as connected as its best hub: one live hub still shows live
 * chambers, and only every hub being down is an offline app. */
function aggregateConnection(byHub: Record<string, Connection>): Connection {
  const values = Object.values(byHub)
  if (values.includes('live')) return 'live'
  if (values.includes('connecting')) return 'connecting'
  return values.length === 0 ? 'connecting' : 'offline'
}

/** Drop every entry whose chamber key belongs to `hubId`. */
function withoutHub<T>(map: Record<string, T>, hubId: string): Record<string, T> {
  return Object.fromEntries(
    Object.entries(map).filter(([key]) => splitChamberKey(key).hubId !== hubId),
  )
}

/** Keep only the entries whose chamber key belongs to one of `hubIds`. */
function onlyHubs<T>(map: Record<string, T>, hubIds: ReadonlySet<string>): Record<string, T> {
  return Object.fromEntries(
    Object.entries(map).filter(([key]) => hubIds.has(splitChamberKey(key).hubId)),
  )
}

/** Cache records are keyed by token, so they survive the access-id migration
 * from URL-only to URL+token. Re-scope every embedded chamber key to the id the
 * current account now uses; otherwise the first fresh index cannot replace the
 * legacy rows and they look like chambers from a hub that no longer exists. */
function scopeCachedState(hubs: HubAccount[], cached: CachedState): CachedState {
  const migratedIds = new Map(hubs.map((hub) => [legacyHubIdFor(hub.url), hub.id]))
  const scoped = (key: string) => {
    const { hubId, chamberId } = splitChamberKey(key)
    const migrated = migratedIds.get(hubId)
    return migrated ? chamberKey(migrated, chamberId) : key
  }
  return {
    chambers: cached.chambers.map((c) => {
      const id = scoped(c.id)
      return { ...c, id, hubId: splitChamberKey(id).hubId }
    }),
    messagesByChamber: Object.fromEntries(
      Object.entries(cached.messagesByChamber).map(([key, messages]) => {
        const id = scoped(key)
        return [id, messages.map((m) => ({ ...m, chamberId: id }))]
      }),
    ),
    lastReadByChamber: Object.fromEntries(
      Object.entries(cached.lastReadByChamber).map(([key, mark]) => [scoped(key), mark]),
    ),
  }
}

let nextClientId = 1

/** How app mode builds a client for a hub, kept from `initApp` so adding or
 * removing a hub can rebuild the router. Process-lifetime configuration, not
 * state: nothing renders from it. */
let hubClientFactory: ((hub: HubAccount) => HubClient) | null = null

export interface AppState {
  /** `browser`: one hub, the one that served this page, signed in with `creds`.
   * `app`: the desktop app's own list of hubs, every one of them at once. */
  mode: 'browser' | 'app'
  creds: Credentials | null
  /** A `HubClient` in browser mode, the `HubRouter` over every hub in app mode. */
  client: ConsoleClient | null
  /** App mode's remembered hubs, in the order the user added them. */
  hubs: HubAccount[]
  /** Where that list is persisted; null until `initApp`. */
  hubsBackend: HubsBackend | null
  /** Per hub, what `/api/whoami` said: the role, the name our token wears, and
   * the hub's version. Browser mode keeps using `hubRole`/`selfName`/`hubVersion`. */
  roleByHub: Record<string, HubRole>
  accessByHub: Record<string, AccessLevel>
  voiceEnabledByHub: Record<string, boolean>
  selfNameByHub: Record<string, string>
  versionByHub: Record<string, string | null>
  /** Per-hub liveness; `connection` is the aggregate the chrome shows. */
  connectionByHub: Record<string, Connection>
  /** Hubs whose token the hub refused: one hub signing out must not sign the
   * app out, so the failure is a note on that hub's row instead. */
  authFailedHubs: string[]
  /** Hubs whose TLS certificate no longer matches the user's pinned fingerprint. */
  pinFailedHubs: string[]
  /** True when app boot could not read saved hub credentials from device storage. */
  hubLoadFailed: boolean
  view: View
  settingsOpen: boolean
  /** A newer console build is installed and waiting; the UpdateBar offers a
   *  reload. Transient — never cached, never persisted. */
  updateAvailable: boolean
  chambers: Chamber[]
  /** The hub index has answered at least once for this session. */
  chambersLoaded: boolean
  messagesByChamber: Record<string, ChamberMessage[]>
  /** `messageKey` of the newest message seen when the chamber was last open. Persisted. */
  lastReadByChamber: Record<string, string>
  /** Chambers whose full history has been fetched this connection; cleared on every setChambers. */
  loadedChambers: string[]
  /** Pagination cursor for older message pages per chamber (session-local). */
  nextPageByChamber: Record<string, string | null>
  /** Chambers where the user already loaded at least one older history page this session. */
  loadedOlderChambers: string[]
  /** Per-hub monotonic registration generation incremented on every `setChambersForHub`,
   * invalidating in-flight pagination/history requests from an earlier connection. */
  hubEpochByHub: Record<string, number>
  /** Hub epoch at which this chamber's first page was last fetched from REST,
   * enabling pagination even when SSE is unavailable while blocking stale pre-reconnect clicks. */
  fetchedEpochByChamber: Record<string, number>
  /** True once `/api/events` for a hub has opened HTTP 200 (after server
   * broadcast subscription); false while connecting/reconnecting so pre-SSE
   * history snapshots are never cached as permanently current. */
  sseReadyByHub: Record<string, boolean>
  /** Message IDs confirmed by authoritative REST fetches (never live SSE pushes),
   * so reconnect overlap checks cannot be fooled by a single post-reconnect SSE event. */
  verifiedHistoryIdsByChamber: Record<string, string[]>
  /** Monotonic sequence counter for live SSE `applyMessage` arrivals. */
  liveMessageSeq: number
  /** Per-chamber map of message ID → live arrival sequence for raced-event tracking. */
  liveMsgSeqByChamber: Record<string, Record<string, number>>
  /** Monotonic sequence counter for accepted `POST /send` acknowledgements so
   * overlapping sends schedule a trailing reconciliation instead of letting an
   * older in-flight GET mark the chamber loaded without the newer message. */
  sendAckSeq: number
  unconfirmedSentSeqByChamber: Record<string, Record<string, number>>
  /** Monotonic sequence counter for live SSE `call_ring` / `call_claimed`
   * transitions so delayed `/api/calls/ringing` snapshots never suppress a newer
   * ring OR resurrect a provisionally answered call. */
  liveCallSeq: number
  liveCallSeqByKey: Record<string, number>
  /** The name the hub stamps on this token's messages: what makes a bubble "mine". */
  selfName: string
  hubRole: HubRole | null
  hubAccess: AccessLevel | null
  voiceEnabled: boolean
  /** Chamber currently hosting an active live voice call overlay, if any. */
  activeCallChamberId: string | null
  /** Optional agent-initiated call request bound to the active voice call. */
  activeCallRequestId: string | null
  /** Whether the active voice call is an explicit callback on a past request. */
  activeCallCallback: boolean
  /** Monotonic per-call session identity so CallOverlay always mounts fresh
   * (zero stale mute/captions/cards across call switches). */
  activeCallSessionId: number
  /** True when the active CallOverlay is collapsed into the floating live bar
   * so the user can browse rooms, transcripts, or plan.md while talking. */
  callMinimized: boolean
  /** Reactive snapshot rendered by `<MiniCallBar />` in both the app shell and
   * any open modal `<Sheet>` while a live call is minimized. */
  activeCallBarState: ActiveCallBarSnapshot | null
  /** Transient banner notice for call policy refusals (e.g. attempting to
   * start a second call while one is already active). */
  callNotice: string | null
  /** Currently ringing agent-initiated incoming call, if any (head of queue). */
  incomingCall: IncomingCall | null
  incomingCalls: IncomingCall[]
  /** Terminal request keys remembered for 15m so delayed SSE/bg events cannot
   * resurrect an already declined, missed, completed, or expired call. */
  resolvedCallIds: Record<string, number>
  /** Provisional ticket-reservation keys (`reason === 'answered'`). Cleared
   * if the hub restores the ring after a failed WebSocket upgrade. */
  provisionalCallIds: Record<string, number>
  /** Scoped call keys with confirmed active native macOS audio playback so
   * IncomingCallOverlay suppresses Web Audio only when native sound is live. */
  nativeRingingCallKeys: Record<string, true>
  /** Reactive native background-call-ring preference (Android & macOS). */
  bgRingPref: boolean
  /** Monotonic per-request status memory so delayed history fetches never
   * revert terminal SSE transitions back to `ringing`. */
  callRequestStatusById: Record<string, 'claimed' | 'completed' | 'declined' | 'missed'>
  /** Version of the hub serving this console; null until whoami answers. */
  hubVersion: string | null
  showCompletedArchived: boolean
  connection: Connection
  /** Why the sign-in screen is what the window shows: browser mode's
   * auth-forced logout, or app mode's unreadable hub store. Cleared on the next
   * setCreds. */
  loginReason: string | null
  /** One-line banner after a chamber was pruned from under the user; cleared on navigate. */
  accessNotice: string | null
  /** Unconfirmed sends per chamber. Session-local: never cached, cleared on logout. */
  outboxByChamber: Record<string, OutboxItem[]>
  setCreds(c: Credentials): void
  logout(reason?: string): void
  /** Enter app mode over a remembered hub list. `makeClient` is the caller's
   * so tests inject a fake transport and the desktop app a trust-aware one. */
  initApp(
    hubs: HubAccount[],
    backend: HubsBackend,
    makeClient: (hub: HubAccount) => HubClient,
    loadFailed?: boolean,
  ): void
  /** Add an access link, or refresh the metadata for that exact URL+token.
   * Different tokens on one hub remain separate because their scopes can expose
   * different chambers. Persists the list and rebuilds the router. */
  addHub(
    hub: HubAccount,
    identity?: {
      access?: AccessLevel
      voiceEnabled?: boolean
      version?: string | null
    },
  ): Promise<void>
  /** Forget a hub: its chambers, conversations, watermarks, unsent messages
   * and local cache go with it. */
  removeHub(hubId: string): Promise<void>
  setChambersForHub(hubId: string, list: Chamber[]): void
  markHubSsePending(hubId: string): void
  markHubSseReady(hubId: string): void
  setConnectionForHub(hubId: string, c: Connection): void
  setHubIdentity(
    hubId: string,
    who: {
      role: HubRole
      access?: AccessLevel
      voiceEnabled?: boolean
      name?: string
      version?: string | null
    },
  ): void
  /** Returns `false` when refused because another call is already active. */
  startCall(chamberId: string, opts?: { callRequestId?: string; callback?: boolean }): boolean
  confirmCallRequestClaimed(chamberId: string, requestId: string): void
  endCall(): void
  setCallMinimized(minimized: boolean): void
  setActiveCallBarState(snapshot: ActiveCallBarSnapshot | null): void
  setCallNotice(notice: string | null): void
  setIncomingCall(call: IncomingCall | null, opts?: { live?: boolean }): void
  setNativeRingPlaying(requestId: string, playing: boolean, hubId?: string): void
  setBgRingPref(enabled: boolean): void
  clearIncomingCall(requestId?: string, opts?: { hubId?: string; chamberId?: string; reason?: string }): void
  reconcileHubCalls(hubId: string, liveCalls: IncomingCall[], opts?: { startedSeq?: number }): void
  markHubAuthFailed(hubId: string): void
  markHubPinFailed(hubId: string): void
  navigate(v: View, options?: { replace?: boolean }): void
  setSettingsOpen(open: boolean): void
  setUpdateAvailable(v: boolean): void
  setChambers(list: Chamber[]): void
  /** Merge fresh liveness into the chambers already on screen. */
  updateChamberStatus(list: Chamber[]): void
  /** Returns `true` when older loaded pages overlapped and were preserved. */
  setMessages(
    chamberId: string,
    msgs: ChamberMessage[],
    options?: {
      preserveOlder?: boolean
      nextPage?: string | null
      fetchStartedSeq?: number
      fetchStartedSendSeq?: number
    },
  ): boolean
  /** Commit an older paginated page without touching `loadedChambers` (so an
   * older page can never cancel an in-flight reconnect first-page refresh).
   * Returns `false` if the hub generation, loaded state, or cursor moved on. */
  prependOlderMessages(
    chamberId: string,
    msgs: ChamberMessage[],
    nextPage: string | null,
    expected: { hubEpoch: number; cursor: string },
  ): boolean
  applyMessage(m: ChamberMessage): void
  markRead(chamberId: string): void
  /** Forget a chamber we no longer have access to: it leaves the list, its
   *  messages and watermark go, and an open conversation on it returns to the
   *  projects list with a notice. */
  pruneChamber(chamberId: string, notice?: string): void
  setAccessNotice(n: string | null): void
  setShowCompletedArchived(on: boolean): void
  setConnection(c: Connection): void
  setHubRole(role: HubRole | null): void
  setHubAccess(access: AccessLevel | null): void
  setVoiceEnabled(enabled: boolean): void
  setHubVersion(v: string | null): void
  /** Queue a send and return its client id; the caller drives the request. */
  enqueueOutbox(chamberId: string, body: string): number
  /** The hub took it and named it; the bubble now waits for that id. */
  markOutboxSent(chamberId: string, clientId: number, serverId: string): void
  /** `error` is the hub's own sentence when it gave one, so the failed bubble
   *  can say *why* (a 429 reads "rate limited"). */
  failOutbox(chamberId: string, clientId: number, error?: string | null): void
  retryOutbox(chamberId: string, clientId: number): void
  resolveOutbox(chamberId: string, clientId: number): void
}

const initialData = {
  mode: 'browser' as 'browser' | 'app',
  creds: null as Credentials | null,
  client: null as ConsoleClient | null,
  hubs: [] as HubAccount[],
  hubsBackend: null as HubsBackend | null,
  roleByHub: {} as Record<string, HubRole>,
  accessByHub: {} as Record<string, AccessLevel>,
  voiceEnabledByHub: {} as Record<string, boolean>,
  selfNameByHub: {} as Record<string, string>,
  versionByHub: {} as Record<string, string | null>,
  connectionByHub: {} as Record<string, Connection>,
  authFailedHubs: [] as string[],
  pinFailedHubs: [] as string[],
  hubLoadFailed: false,
  view: { name: 'projects' } as View,
  settingsOpen: false,
  updateAvailable: false,
  chambers: [] as Chamber[],
  chambersLoaded: false,
  messagesByChamber: {} as Record<string, ChamberMessage[]>,
  lastReadByChamber: {} as Record<string, string>,
  loadedChambers: [] as string[],
  nextPageByChamber: {} as Record<string, string | null>,
  loadedOlderChambers: [] as string[],
  hubEpochByHub: {} as Record<string, number>,
  fetchedEpochByChamber: {} as Record<string, number>,
  sseReadyByHub: {} as Record<string, boolean>,
  verifiedHistoryIdsByChamber: {} as Record<string, string[]>,
  liveMessageSeq: 0,
  liveMsgSeqByChamber: {} as Record<string, Record<string, number>>,
  sendAckSeq: 0,
  unconfirmedSentSeqByChamber: {} as Record<string, Record<string, number>>,
  liveCallSeq: 0,
  liveCallSeqByKey: {} as Record<string, number>,
  selfName: '',
  hubRole: null as HubRole | null,
  hubAccess: null as AccessLevel | null,
  voiceEnabled: false,
  activeCallChamberId: null as string | null,
  activeCallRequestId: null as string | null,
  activeCallCallback: false,
  activeCallSessionId: 0,
  callMinimized: false,
  activeCallBarState: null as ActiveCallBarSnapshot | null,
  callNotice: null as string | null,
  incomingCall: null as IncomingCall | null,
  incomingCalls: [] as IncomingCall[],
  resolvedCallIds: {} as Record<string, number>,
  provisionalCallIds: {} as Record<string, number>,
  nativeRingingCallKeys: {} as Record<string, true>,
  bgRingPref: false,
  callRequestStatusById: {} as Record<string, 'claimed' | 'completed' | 'declined' | 'missed'>,
  hubVersion: null as string | null,
  showCompletedArchived: false,
  connection: 'connecting' as Connection,
  loginReason: null as string | null,
  accessNotice: null as string | null,
  outboxByChamber: {} as Record<string, OutboxItem[]>,
}

/** The router over exactly these hubs. A hub added or removed rebuilds it
 * rather than patching it, so the event loop's `[client]` effect restarts on
 * the new set. Only reachable in app mode, where `initApp` set the factory. */
function routerOver(hubs: HubAccount[]): HubRouter {
  const make = hubClientFactory
  if (!make) throw new Error('initApp must enter app mode before hubs are added or removed')
  return new HubRouter(hubs.map((hub) => ({ hub, client: make(hub) })))
}

/** Shared by failOutbox/retryOutbox: the target state and the reason to carry
 * with it (a retry is a fresh attempt, so it clears the old reason). */
function setOutboxState(
  chamberId: string,
  clientId: number,
  next: OutboxItem['state'],
  error: string | null,
) {
  return (state: AppState) => ({
    outboxByChamber: {
      ...state.outboxByChamber,
      [chamberId]: (state.outboxByChamber[chamberId] ?? []).map((o) =>
        o.clientId === clientId ? { ...o, state: next, error } : o,
      ),
    },
  })
}

export function showCompletedKey(creds: Pick<Credentials, 'token'>): string {
  return SHOW_COMPLETED_PREFIX + accountKey(creds)
}

function loadShowCompleted(creds: Pick<Credentials, 'token'>): boolean {
  try {
    return localStorage.getItem(showCompletedKey(creds)) === 'true'
  } catch {
    return false
  }
}

function loadAppShowCompleted(): boolean {
  try {
    return localStorage.getItem(APP_SHOW_COMPLETED_KEY) === 'true'
  } catch {
    return false
  }
}

/** Match the hub's `MessageStore::page` cursor ordering (`"{filename}|{mailbox}"`)
 * for pagination boundary checks, while keeping `messageKey` for display sorting. */
function serverCursorKey(id: string): string {
  const slash = id.indexOf('/')
  if (slash <= 0) return id
  return `${id.slice(slash + 1)}|${id.slice(0, slash)}`
}

/** Retire any `sent` outbox items whose server IDs now appear in `merged`. */
function retireConfirmedOutbox(
  outboxByChamber: Record<string, OutboxItem[]>,
  chamberId: string,
  merged: ChamberMessage[],
): Record<string, OutboxItem[]> {
  const pending = outboxByChamber[chamberId]
  if (!pending?.length) return outboxByChamber
  const ids = new Set(merged.map((m) => m.id))
  if (!pending.some((o) => o.serverId !== null && ids.has(o.serverId))) {
    return outboxByChamber
  }
  return {
    ...outboxByChamber,
    [chamberId]: pending.filter((o) => o.serverId === null || !ids.has(o.serverId)),
  }
}

export const useAppStore = create<AppState>()((set, get) => {
  /** Mirror the list, messages and watermarks to the per-account cache so the
   * next boot paints instantly and unread counts survive a reload. */
  const persist = () => {
    const s = get()
    // App mode has no session-wide `creds`: each hub keeps its own record under
    // its own token, holding only its own rows. Anything else would leak one
    // hub's chambers into another's cache — and survive that hub being removed.
    if (s.mode === 'app') {
      // Grouped by token because the record is keyed on it: two entries for
      // one hub reached two ways (a tunnel and its LAN name) share a record,
      // and writing it once per hub would keep only the last alias's rows.
      const idsByToken = new Map<string, Set<string>>()
      for (const hub of s.hubs) {
        const ids = idsByToken.get(hub.token) ?? new Set<string>()
        ids.add(hub.id)
        idsByToken.set(hub.token, ids)
      }
      for (const [token, ids] of idsByToken) {
        saveCachedStateDebounced(
          { token },
          {
            chambers: s.chambers.filter((c) => ids.has(hubIdOf(c))),
            messagesByChamber: onlyHubs(s.messagesByChamber, ids),
            lastReadByChamber: onlyHubs(s.lastReadByChamber, ids),
          },
        )
      }
      return
    }
    if (s.creds) {
      saveCachedStateDebounced(s.creds, {
        chambers: s.chambers,
        messagesByChamber: s.messagesByChamber,
        lastReadByChamber: s.lastReadByChamber,
      })
    }
  }

  return {
    ...initialData,

    setCreds: (c) => {
      saveCredentials(c)
      // Hydrate from the local cache before any round-trip: the list and recent
      // messages render immediately, and the network refresh merges on top
      // (loadedChambers stays empty so every opened conversation re-fetches).
      const cached = loadCachedState(c)
      // The client owns the only 401 path in the app: guard by client identity
      // so a delayed 401 from an earlier account never signs out the new one.
      const nextClient = new HubClient({
        token: c.token,
        onAuthFailure: () => {
          if (get().client === nextClient) get().logout(AUTH_LOGOUT_REASON)
        },
      })
      set({
        creds: c,
        client: nextClient,
        selfName: c.name,
        hubRole: c.role,
        hubAccess: c.role === 'owner' ? 'owner' : 'collaborator',
        view: { name: 'projects' },
        chambersLoaded: false,
        loadedChambers: [],
        nextPageByChamber: {},
        loadedOlderChambers: [],
        hubEpochByHub: {},
        fetchedEpochByChamber: {},
        sseReadyByHub: {},
        verifiedHistoryIdsByChamber: {},
        liveMsgSeqByChamber: {},
        unconfirmedSentSeqByChamber: {},
        liveCallSeqByKey: {},
        loginReason: null,
        accessNotice: null,
        activeCallChamberId: null,
        activeCallRequestId: null,
        activeCallCallback: false,
        callMinimized: false,
        activeCallBarState: null,
        callNotice: null,
        incomingCall: null,
        incomingCalls: [],
        resolvedCallIds: {},
        callRequestStatusById: {},
        showCompletedArchived: loadShowCompleted(c),
        ...(cached
          ? {
              chambers: cached.chambers,
              messagesByChamber: cached.messagesByChamber,
              lastReadByChamber: cached.lastReadByChamber,
            }
          : {}),
      })
    },

    logout: (reason) => {
      const state = get()
      const creds = state.creds
      const browserClient = state.client instanceof HubClient ? state.client : null
      // Order matters: a pending write would otherwise land after the clear.
      cancelPendingCachedState()
      discardPrewarmedVoiceAudio()
      if (creds) clearCachedState(creds)
      clearCredentials()
      void cleanupWebPushOnLogout(browserClient)
      set({ ...initialData, loginReason: reason ?? null })
    },

    initApp: (hubs, backend, makeClient, loadFailed = false) => {
      hubClientFactory = makeClient
      // Hydrate from every hub's cache before a single round-trip, as browser
      // mode does at sign-in: the list and recent messages paint immediately,
      // and each hub's index read merges its own rows on top. The keys are
      // composite, so the hubs' records cannot collide.
      const chambers: Chamber[] = []
      const messagesByChamber: Record<string, ChamberMessage[]> = {}
      const lastReadByChamber: Record<string, string> = {}
      // The cache is keyed on the token, not on the hub: two entries for one
      // hub reached two ways (a tunnel and its LAN name) share a record, and
      // reading it once per hub pushed the same rows in twice.
      const hydrated = new Set<string>()
      for (const hub of hubs) {
        if (hydrated.has(cacheKey({ token: hub.token }))) continue
        hydrated.add(cacheKey({ token: hub.token }))
        const loaded = loadCachedState({ token: hub.token })
        if (!loaded) continue
        const cached = scopeCachedState(
          hubs.filter((candidate) => candidate.token === hub.token),
          loaded,
        )
        chambers.push(...cached.chambers)
        Object.assign(messagesByChamber, cached.messagesByChamber)
        Object.assign(lastReadByChamber, cached.lastReadByChamber)
      }
      set({
        mode: 'app',
        chambers: chambers.sort((a, b) => a.name.localeCompare(b.name)),
        messagesByChamber,
        lastReadByChamber,
        // A cached tail is not a fetched history: every conversation opened
        // this session still refetches its own.
        loadedChambers: [],
        nextPageByChamber: {},
        loadedOlderChambers: [],
        hubEpochByHub: {},
        fetchedEpochByChamber: {},
        sseReadyByHub: {},
        verifiedHistoryIdsByChamber: {},
        liveMsgSeqByChamber: {},
        unconfirmedSentSeqByChamber: {},
        liveCallSeqByKey: {},
        hubs,
        hubsBackend: backend,
        client: routerOver(hubs),
        // What the stored accounts last knew; `bootApp`'s whoami refreshes it.
        roleByHub: Object.fromEntries(hubs.map((h) => [h.id, h.role])),
        selfNameByHub: Object.fromEntries(hubs.map((h) => [h.id, h.name])),
        versionByHub: {},
        connectionByHub: Object.fromEntries(hubs.map((h) => [h.id, 'connecting' as Connection])),
        // With no hubs there is no index to wait for — the app shows Add Hub.
        chambersLoaded: hubs.length === 0,
        authFailedHubs: [],
        pinFailedHubs: [],
        hubLoadFailed: loadFailed,
        ...(loadFailed ? {} : { loginReason: null }),
        view: { name: 'projects' },
        showCompletedArchived: loadAppShowCompleted(),
        bgRingPref: loadAndroidBgRingPref(),
      })
    },

    addHub: async (hub, identity) => {
      const state = get()
      const known = state.hubs.find((h) => h.id === hub.id)
      const hubs = known ? state.hubs.map((h) => (h.id === hub.id ? hub : h)) : [...state.hubs, hub]
      const fallbackAccess: AccessLevel = hub.role === 'owner' ? 'owner' : 'collaborator'
      const accessByHub =
        identity?.access !== undefined
          ? { ...state.accessByHub, [hub.id]: identity.access }
          : state.accessByHub[hub.id] !== undefined
            ? state.accessByHub
            : { ...state.accessByHub, [hub.id]: fallbackAccess }
      const voiceEnabledByHub =
        identity?.voiceEnabled !== undefined
          ? { ...state.voiceEnabledByHub, [hub.id]: identity.voiceEnabled }
          : state.voiceEnabledByHub
      const versionByHub =
        identity?.version !== undefined
          ? { ...state.versionByHub, [hub.id]: identity.version }
          : state.versionByHub
      set({
        hubs,
        client: routerOver(hubs),
        roleByHub: { ...state.roleByHub, [hub.id]: hub.role },
        accessByHub,
        voiceEnabledByHub,
        selfNameByHub: { ...state.selfNameByHub, [hub.id]: hub.name },
        versionByHub,
        connectionByHub: {
          ...state.connectionByHub,
          [hub.id]: state.connectionByHub[hub.id] ?? 'connecting',
        },
        // Every caller has just authenticated this token, so whatever the old
        // one failed with is history.
        authFailedHubs: state.authFailedHubs.filter((id) => id !== hub.id),
        pinFailedHubs: state.pinFailedHubs.filter((id) => id !== hub.id),
        hubLoadFailed: false,
        loginReason: null,
      })
      await state.hubsBackend?.save(hubs)
    },

    removeHub: async (hubId) => {
      const state = get()
      const hub = state.hubs.find((h) => h.id === hubId)
      if (!hub) return
      const hubs = state.hubs.filter((h) => h.id !== hubId)
      // Order matters, as in logout: a pending debounced write would otherwise
      // land after the clear and put the forgotten hub's cache back.
      cancelPendingCachedState()
      // The cache is keyed on the token, like every other per-account store —
      // so an alias of the same hub that stays still owns the shared record.
      if (!hubs.some((h) => h.token === hub.token)) clearCachedState({ token: hub.token })
      const connectionByHub = { ...state.connectionByHub }
      const roleByHub = { ...state.roleByHub }
      const accessByHub = { ...state.accessByHub }
      const voiceEnabledByHub = { ...state.voiceEnabledByHub }
      const selfNameByHub = { ...state.selfNameByHub }
      const versionByHub = { ...state.versionByHub }
      delete connectionByHub[hubId]
      delete roleByHub[hubId]
      delete accessByHub[hubId]
      delete voiceEnabledByHub[hubId]
      delete selfNameByHub[hubId]
      delete versionByHub[hubId]
      const onThisHub = (key: string) => splitChamberKey(key).hubId === hubId
      const leavingConversation =
        state.view.name === 'conversation' && onThisHub(state.view.chamberId)
      const activeCallChamberId =
        state.activeCallChamberId && onThisHub(state.activeCallChamberId)
          ? null
          : state.activeCallChamberId
      const activeCallRequestId =
        activeCallChamberId === null ? null : state.activeCallRequestId
      const survivingIncoming = state.incomingCalls.filter((c) => !onThisHub(c.chamberId))
      const nativeRingingCallKeys = Object.fromEntries(
        Object.entries(state.nativeRingingCallKeys).filter(
          ([key]) => !key.startsWith(`${hubId}::`),
        ),
      ) as Record<string, true>
      cancelAndroidCallNotification('', hubId)
      set({
        hubs,
        client: routerOver(hubs),
        chambers: state.chambers.filter((c) => hubIdOf(c) !== hubId),
        messagesByChamber: withoutHub(state.messagesByChamber, hubId),
        lastReadByChamber: withoutHub(state.lastReadByChamber, hubId),
        outboxByChamber: withoutHub(state.outboxByChamber, hubId),
        loadedChambers: state.loadedChambers.filter((id) => !onThisHub(id)),
        nextPageByChamber: withoutHub(state.nextPageByChamber, hubId),
        loadedOlderChambers: state.loadedOlderChambers.filter((id) => !onThisHub(id)),
        hubEpochByHub: Object.fromEntries(
          Object.entries(state.hubEpochByHub).filter(([id]) => id !== hubId),
        ),
        fetchedEpochByChamber: withoutHub(state.fetchedEpochByChamber, hubId),
        sseReadyByHub: Object.fromEntries(
          Object.entries(state.sseReadyByHub).filter(([id]) => id !== hubId),
        ),
        verifiedHistoryIdsByChamber: withoutHub(state.verifiedHistoryIdsByChamber, hubId),
        liveMsgSeqByChamber: withoutHub(state.liveMsgSeqByChamber, hubId),
        unconfirmedSentSeqByChamber: withoutHub(state.unconfirmedSentSeqByChamber, hubId),
        liveCallSeqByKey: Object.fromEntries(
          Object.entries(state.liveCallSeqByKey).filter(([key]) => !key.startsWith(`${hubId}::`)),
        ),
        roleByHub,
        accessByHub,
        voiceEnabledByHub,
        selfNameByHub,
        versionByHub,
        connectionByHub,
        connection: aggregateConnection(connectionByHub),
        authFailedHubs: state.authFailedHubs.filter((id) => id !== hubId),
        pinFailedHubs: state.pinFailedHubs.filter((id) => id !== hubId),
        activeCallChamberId,
        activeCallRequestId,
        callMinimized: activeCallChamberId === null ? false : state.callMinimized,
        activeCallBarState: activeCallChamberId === null ? null : state.activeCallBarState,
        incomingCalls: survivingIncoming,
        incomingCall: survivingIncoming[0] ?? null,
        nativeRingingCallKeys,
        // A conversation on a forgotten hub has nowhere left to talk to.
        view: leavingConversation ? { name: 'projects' } : state.view,
      })
      // The cancel above took the surviving hubs' pending writes down with the
      // forgotten hub's; without this their records stay at whatever the last
      // flush left, and a boot after that hydrates a stale list.
      persist()
      await state.hubsBackend?.save(hubs)
    },

    setHubIdentity: (hubId, who) =>
      set((state) => ({
        roleByHub: { ...state.roleByHub, [hubId]: who.role },
        accessByHub:
          who.access === undefined
            ? state.accessByHub
            : { ...state.accessByHub, [hubId]: who.access },
        voiceEnabledByHub:
          who.voiceEnabled === undefined
            ? state.voiceEnabledByHub
            : { ...state.voiceEnabledByHub, [hubId]: who.voiceEnabled },
        selfNameByHub:
          who.name === undefined
            ? state.selfNameByHub
            : { ...state.selfNameByHub, [hubId]: who.name },
        versionByHub:
          who.version === undefined
            ? state.versionByHub
            : { ...state.versionByHub, [hubId]: who.version },
      })),

    startCall: (chamberId, opts) => {
      const current = get()
      // Enforce the single-active-call policy centrally so tapping Talk on
      // another chamber or an unrelated callback card never silently drops the
      // ongoing call or resets microphone mute state.
      if (current.activeCallChamberId) {
        const sameTarget =
          current.activeCallChamberId === chamberId &&
          (!opts?.callRequestId || opts.callRequestId === current.activeCallRequestId)
        if (sameTarget) {
          if (current.callMinimized) set({ callMinimized: false })
          return true
        }
        set({ callNotice: 'End your current voice call before starting another.' })
        return false
      }
      // Unlock AudioContext synchronously while still inside the tap gesture
      // (required on iOS Safari before React mounts CallOverlay).
      prewarmVoiceAudio()
      set((state) => {
        const reqId = opts?.callRequestId ?? null
        const hubId = splitChamberKey(chamberId).hubId
        // Dismiss an active incoming ring overlay on Answer; do NOT mark the
        // request claimed/resolved until `createVoiceTicket` succeeds so a
        // failed mic check never corrupts subsequent callback selection.
        const nextIncoming =
          reqId && opts?.callback !== true
            ? state.incomingCalls.filter(
                (c) => !(c.requestId === reqId && callHubId(c) === hubId),
              )
            : state.incomingCalls
        return {
          activeCallChamberId: chamberId,
          activeCallRequestId: reqId,
          activeCallCallback: opts?.callback === true,
          activeCallSessionId: state.activeCallSessionId + 1,
          callMinimized: false,
          callNotice: null,
          incomingCalls: nextIncoming,
          incomingCall: nextIncoming[0] ?? null,
        }
      })
      return true
    },
    confirmCallRequestClaimed: (chamberId, requestId) => {
      if (!requestId) return
      const hubId = splitChamberKey(chamberId).hubId
      cancelAndroidCallNotification(requestId, hubId)
      closeSwCallNotifications(requestId)
      set((state) => {
        const key = scopedCallKey(hubId, requestId)
        const resolved = {
          ...pruneResolvedCallIds(state.resolvedCallIds),
          [key]: Date.now(),
        }
        return {
          resolvedCallIds: resolved,
          callRequestStatusById: {
            ...state.callRequestStatusById,
            [key]: 'claimed',
          },
          messagesByChamber: patchCallRequestStatus(
            state.messagesByChamber,
            requestId,
            'claimed',
            chamberId,
          ),
        }
      })
    },
    endCall: () => {
      discardPrewarmedVoiceAudio()
      set({
        activeCallChamberId: null,
        activeCallRequestId: null,
        activeCallCallback: false,
        callMinimized: false,
        activeCallBarState: null,
      })
    },
    setCallMinimized: (minimized) =>
      set((state) =>
        state.activeCallChamberId ? { callMinimized: minimized } : { callMinimized: false },
      ),
    setActiveCallBarState: (snapshot) => set({ activeCallBarState: snapshot }),
    setCallNotice: (notice) => set({ callNotice: notice }),
    setIncomingCall: (call, opts) =>
      set((state) => {
        if (!call) return { incomingCall: null, incomingCalls: [], nativeRingingCallKeys: {} }
        const hubId = callHubId(call)
        const key = scopedCallKey(hubId, call.requestId)
        const resolved = pruneResolvedCallIds(state.resolvedCallIds)
        const provisional = pruneResolvedCallIds(state.provisionalCallIds)
        // Never resurrect a call that reached a terminal resolution.
        if (resolved[key]) return state
        // Provisional ticket reservations block stale non-live replays, but an
        // authoritative live `call_ring` (e.g. restored after a failed WS
        // upgrade) clears the reservation and surfaces the ring again.
        if (provisional[key]) {
          if (!opts?.live) return state
          delete provisional[key]
        }
        if (
          state.activeCallRequestId === call.requestId &&
          state.activeCallChamberId &&
          splitChamberKey(state.activeCallChamberId).hubId === hubId
        ) {
          return state
        }
        // Ignore already-expired calls when an unambiguous UTC deadline is present.
        if (typeof call.expiresAtMs === 'number' && call.expiresAtMs <= Date.now()) {
          return state
        }
        const filtered = state.incomingCalls.filter(
          (c) => scopedCallKey(callHubId(c), c.requestId) !== key,
        )
        const nextCalls = sortIncomingCalls([...filtered, call])
        const nextLiveCallSeq = opts?.live ? state.liveCallSeq + 1 : state.liveCallSeq
        const liveCallSeqByKey = opts?.live
          ? { ...state.liveCallSeqByKey, [key]: nextLiveCallSeq }
          : state.liveCallSeqByKey
        return {
          incomingCalls: nextCalls,
          incomingCall: nextCalls[0] ?? null,
          resolvedCallIds: resolved,
          provisionalCallIds: provisional,
          liveCallSeq: nextLiveCallSeq,
          liveCallSeqByKey,
        }
      }),
    setNativeRingPlaying: (requestId, playing, hubId) =>
      set((state) => {
        if (!requestId) return playing ? state : { nativeRingingCallKeys: {} }
        const next = { ...state.nativeRingingCallKeys }
        if (playing) {
          next[scopedCallKey(hubId ?? '', requestId)] = true
        } else if (hubId !== undefined) {
          delete next[scopedCallKey(hubId, requestId)]
        } else {
          for (const key of Object.keys(next)) {
            if (key.endsWith(`::${requestId}`)) delete next[key]
          }
        }
        return { nativeRingingCallKeys: next }
      }),
    setBgRingPref: (enabled) => {
      saveAndroidBgRingPref(enabled)
      set({ bgRingPref: enabled })
    },
    clearIncomingCall: (requestId, opts) =>
      set((state) => {
        const now = Date.now()
        const resolved = pruneResolvedCallIds(state.resolvedCallIds, now)
        const provisional = pruneResolvedCallIds(state.provisionalCallIds, now)
        if (!requestId) {
          return {
            incomingCalls: [],
            incomingCall: null,
            resolvedCallIds: resolved,
            provisionalCallIds: provisional,
            nativeRingingCallKeys: {},
            liveCallSeqByKey: {},
          }
        }
        const targetHub =
          opts?.hubId !== undefined
            ? opts.hubId
            : opts?.chamberId
              ? splitChamberKey(opts.chamberId).hubId
              : undefined
        const matching = state.incomingCalls.filter(
          (c) =>
            c.requestId === requestId &&
            (targetHub === undefined || callHubId(c) === targetHub),
        )
        const remaining = state.incomingCalls.filter(
          (c) =>
            !(
              c.requestId === requestId &&
              (targetHub === undefined || callHubId(c) === targetHub)
            ),
        )
        const isProvisional = opts?.reason === 'answered'
        const targetMap = isProvisional ? provisional : resolved
        const nativeRingingCallKeys = { ...state.nativeRingingCallKeys }
        const liveCallSeqByKey = { ...state.liveCallSeqByKey }
        const nextLiveCallSeq = state.liveCallSeq + 1
        if (targetHub !== undefined) {
          const key = scopedCallKey(targetHub, requestId)
          targetMap[key] = now
          if (!isProvisional) delete provisional[key]
          delete nativeRingingCallKeys[key]
          liveCallSeqByKey[key] = nextLiveCallSeq
          cancelAndroidCallNotification(requestId, targetHub)
        } else {
          for (const m of matching) {
            const key = scopedCallKey(callHubId(m), m.requestId)
            targetMap[key] = now
            if (!isProvisional) delete provisional[key]
            delete nativeRingingCallKeys[key]
            liveCallSeqByKey[key] = nextLiveCallSeq
            cancelAndroidCallNotification(m.requestId, callHubId(m))
          }
          const fallbackKey = scopedCallKey('', requestId)
          targetMap[fallbackKey] = now
          if (!isProvisional) delete provisional[fallbackKey]
          delete nativeRingingCallKeys[fallbackKey]
          liveCallSeqByKey[fallbackKey] = nextLiveCallSeq
          if (matching.length === 0) {
            cancelAndroidCallNotification(requestId)
          }
        }
        closeSwCallNotifications(requestId)
        const nextStatus = statusFromClaimReason(opts?.reason)
        const nextStatusMap = nextStatus ? { ...state.callRequestStatusById } : state.callRequestStatusById
        if (nextStatus) {
          if (targetHub !== undefined) {
            nextStatusMap[scopedCallKey(targetHub, requestId)] = nextStatus
          } else {
            for (const m of matching) {
              nextStatusMap[scopedCallKey(callHubId(m), m.requestId)] = nextStatus
            }
            nextStatusMap[scopedCallKey('', requestId)] = nextStatus
          }
        }
        const messagesByChamber = nextStatus
          ? patchCallRequestStatus(state.messagesByChamber, requestId, nextStatus, opts?.chamberId)
          : state.messagesByChamber
        return {
          incomingCalls: remaining,
          incomingCall: remaining[0] ?? null,
          resolvedCallIds: resolved,
          provisionalCallIds: provisional,
          nativeRingingCallKeys,
          liveCallSeq: nextLiveCallSeq,
          liveCallSeqByKey,
          callRequestStatusById: nextStatusMap,
          messagesByChamber,
        }
      }),
    reconcileHubCalls: (hubId, liveCalls, opts) =>
      set((state) => {
        const now = Date.now()
        const resolved = pruneResolvedCallIds(state.resolvedCallIds, now)
        const provisional = pruneResolvedCallIds(state.provisionalCallIds, now)
        const nativeRingingCallKeys = { ...state.nativeRingingCallKeys }
        const liveCallSeqByKey = { ...state.liveCallSeqByKey }
        const liveKeys = new Set(liveCalls.map((c) => scopedCallKey(callHubId(c), c.requestId)))
        const keptOtherHubs = state.incomingCalls.filter((c) => callHubId(c) !== hubId)
        const preservedRacedLive: IncomingCall[] = []
        for (const existing of state.incomingCalls) {
          if (callHubId(existing) !== hubId) continue
          const k = scopedCallKey(hubId, existing.requestId)
          if (!liveKeys.has(k)) {
            // Preserve live SSE calls that arrived *after* this snapshot began
            // so a delayed `/api/calls/ringing` response can never suppress them.
            if (
              opts?.startedSeq !== undefined &&
              (state.liveCallSeqByKey[k] ?? 0) > opts.startedSeq
            ) {
              if (typeof existing.expiresAtMs !== 'number' || existing.expiresAtMs > now) {
                preservedRacedLive.push(existing)
                continue
              }
            }
            resolved[k] = now
            delete provisional[k]
            delete nativeRingingCallKeys[k]
            delete liveCallSeqByKey[k]
            cancelAndroidCallNotification(existing.requestId, hubId)
            closeSwCallNotifications(existing.requestId)
          }
        }
        const liveValid = liveCalls.filter((c) => {
          const k = scopedCallKey(callHubId(c), c.requestId)
          if (resolved[k]) return false
          // Authoritative `/api/calls/ringing` clears older provisional
          // reservations (e.g. restored after a failed WS upgrade), EXCEPT when
          // the claim/answer occurred *after* this snapshot request started.
          if (provisional[k]) {
            if (
              opts?.startedSeq !== undefined &&
              (state.liveCallSeqByKey[k] ?? 0) > opts.startedSeq
            ) {
              return false
            }
            delete provisional[k]
          }
          if (typeof c.expiresAtMs === 'number' && c.expiresAtMs <= now) return false
          return true
        })
        const nextCalls = sortIncomingCalls([...keptOtherHubs, ...preservedRacedLive, ...liveValid])
        return {
          incomingCalls: nextCalls,
          incomingCall: nextCalls[0] ?? null,
          resolvedCallIds: resolved,
          provisionalCallIds: provisional,
          nativeRingingCallKeys,
          liveCallSeqByKey,
        }
      }),

    markHubAuthFailed: (hubId) =>
      set((state) =>
        state.authFailedHubs.includes(hubId)
          ? state
          : { authFailedHubs: [...state.authFailedHubs, hubId] },
      ),

    markHubPinFailed: (hubId) =>
      set((state) =>
        state.pinFailedHubs.includes(hubId)
          ? state
          : { pinFailedHubs: [...state.pinFailedHubs, hubId] },
      ),

    navigate: (v, options) => {
      if (get().mode !== 'app') writeViewHash(v, options?.replace)
      set({ view: v, accessNotice: null })
    },
    setSettingsOpen: (open) => set({ settingsOpen: open }),
    setUpdateAvailable: (v) => set({ updateAvailable: v }),

    /** Browser mode's one hub is the anonymous `''`, so this is the whole list. */
    setChambers: (list) => get().setChambersForHub('', list),

    setChambersForHub: (hubId, list) => {
      set((state) => ({
        // Only this hub's rows are replaced; the other hubs answered their own
        // index reads and their rows are still current.
        chambers: [...state.chambers.filter((c) => hubIdOf(c) !== hubId), ...list].sort((a, b) =>
          a.name.localeCompare(b.name),
        ),
        chambersLoaded: true,
        // Clearing loadedChambers on an index read is what makes a re-register
        // re-fetch histories over whatever the stream left behind — but only
        // for the hub that re-registered, since no other hub was interrupted.
        loadedChambers: state.loadedChambers.filter((id) => splitChamberKey(id).hubId !== hubId),
        hubEpochByHub: {
          ...state.hubEpochByHub,
          [hubId]: (state.hubEpochByHub[hubId] ?? 0) + 1,
        },
      }))
      persist()
    },

    markHubSsePending: (hubId) =>
      set((state) =>
        state.sseReadyByHub[hubId] === false
          ? state
          : { sseReadyByHub: { ...state.sseReadyByHub, [hubId]: false } },
      ),

    markHubSseReady: (hubId) =>
      set((state) => ({
        sseReadyByHub: { ...state.sseReadyByHub, [hubId]: true },
        // Any history fetched before `/api/events` subscribed on the server
        // could have missed messages arriving in that gap; clear loadedChambers
        // and bump this hub's epoch so open/subsequent views reconcile once.
        loadedChambers: state.loadedChambers.filter(
          (id) => splitChamberKey(id).hubId !== hubId,
        ),
        hubEpochByHub: {
          ...state.hubEpochByHub,
          [hubId]: (state.hubEpochByHub[hubId] ?? 0) + 1,
        },
      })),

    updateChamberStatus: (list) => {
      const byId = new Map(list.map((c) => [c.id, c]))
      set((state) => {
        let touched = false
        const chambers = state.chambers.map((c) => {
          const fresh = byId.get(c.id)
          if (!fresh) return c
          // Only liveness: a status refresh must not reorder or replace rows.
          // A field the refresh left undefined leaves what we knew in place.
          const patch: Partial<Chamber> = {}
          let changed = false
          for (const k of LIVENESS_FIELDS) {
            const v = fresh[k]
            if (v === undefined) continue
            if (k === 'latestMissedCall') {
              if (sameMissedCall(v as MissedCallSummary | null, c.latestMissedCall)) continue
            } else if (Object.is(v, c[k])) {
              continue
            }
            Object.assign(patch, { [k]: v })
            changed = true
          }
          if (!changed) return c
          touched = true
          return { ...c, ...patch }
        })
        // Returning the state object itself is Zustand's "nothing happened":
        // no listener fires and every selector keeps its reference. Status
        // events arrive several times a session and mostly say the same thing;
        // a fresh array would re-render every consumer for nothing — and, with
        // the sheet's focus effect behind it, yank focus from whatever the
        // owner is typing.
        return touched ? { chambers } : state
      })
    },

    /** The mailbox fetch is the whole history: it replaces what we had, except
     * live messages newer than anything fetched (they raced the fetch), and —
     * when `preserveOlder` is set for a reconnect refresh of page 1 — older
     * pages the user already scrolled back into. */
    setMessages: (chamberId, msgs, options) => {
      let preservedOlder = false
      const hubId = splitChamberKey(chamberId).hubId
      set((state) => {
        const existing = state.messagesByChamber[chamberId] ?? []
        const liveSeqMap = state.liveMsgSeqByChamber[chamberId] ?? {}
        const newest = msgs.length ? messageKey(msgs[msgs.length - 1]) : ''
        const fetchedIds = new Set(msgs.map((m) => m.id))
        let oldestCursor = ''
        for (const m of msgs) {
          const c = serverCursorKey(m.id)
          if (oldestCursor === '' || c < oldestCursor) oldestCursor = c
        }
        // Preserve live SSE arrivals recorded *after* this fetch began even
        // when they share the same second as the newest REST message (where
        // cross-direction `messageKey` tie-breaking would otherwise sort them
        // earlier and drop them), while keeping empty-history resets clean.
        const raced = existing.filter((m) => {
          if (fetchedIds.has(m.id)) return false
          if (
            options?.fetchStartedSeq !== undefined &&
            (liveSeqMap[m.id] ?? 0) > options.fetchStartedSeq
          ) {
            return true
          }
          return msgs.length > 0 && messageKey(m) > newest
        })
        // Preserve already-paginated older history ONLY when the refreshed page
        // overlaps previously *REST-verified* history IDs (never live SSE pushes),
        // comparing against the server's `filename|mailbox` pagination order.
        // Once overlap is verified, retain every existing older message (including
        // prior live SSE arrivals before `oldestCursor`) so none become unreachable.
        const verifiedIds = new Set(state.verifiedHistoryIdsByChamber[chamberId] ?? [])
        const overlaps = msgs.some((m) => verifiedIds.has(m.id))
        const older =
          options?.preserveOlder && msgs.length > 0 && overlaps
            ? existing.filter(
                (m) => !fetchedIds.has(m.id) && serverCursorKey(m.id) < oldestCursor,
              )
            : []
        preservedOlder = older.length > 0
        const hasNextPageOption = options !== undefined && 'nextPage' in options
        let nextPageByChamber = state.nextPageByChamber
        let loadedOlderChambers = state.loadedOlderChambers
        if (!options?.preserveOlder || !preservedOlder) {
          if (hasNextPageOption) {
            nextPageByChamber = {
              ...state.nextPageByChamber,
              [chamberId]: options.nextPage ?? null,
            }
          }
          if (state.loadedOlderChambers.includes(chamberId)) {
            loadedOlderChambers = state.loadedOlderChambers.filter((id) => id !== chamberId)
          }
        }
        const merged = reconcileCallRequestStatuses(
          chamberId,
          mergeMessages(older, msgs, raced),
          state.callRequestStatusById,
        )
        const mergedIds = new Set(merged.map((m) => m.id))
        const mergedVerifiedIds = Array.from(
          new Set([
            ...older.filter((m) => verifiedIds.has(m.id)).map((m) => m.id),
            ...msgs.map((m) => m.id),
          ]),
        )
        const nextLiveSeqMap: Record<string, number> = {}
        for (const m of raced) {
          const seq = liveSeqMap[m.id]
          if (seq !== undefined) nextLiveSeqMap[m.id] = seq
        }
        // Reconcile unconfirmed accepted sends: drop anything confirmed in
        // `merged` (or accepted before this fetch began), while keeping any
        // newer send accepted *after* `fetchStartedSendSeq` so a trailing
        // reconciliation runs and this older snapshot cannot mark the room loaded.
        const prevUnconfirmed = state.unconfirmedSentSeqByChamber[chamberId]
        let unconfirmedSentSeqByChamber = state.unconfirmedSentSeqByChamber
        let hasNewerUnconfirmed = false
        if (prevUnconfirmed) {
          const remainingUnconfirmed: Record<string, number> = {}
          for (const [ackId, seq] of Object.entries(prevUnconfirmed)) {
            if (mergedIds.has(ackId)) continue
            if (
              options?.fetchStartedSendSeq !== undefined &&
              seq <= options.fetchStartedSendSeq
            ) {
              continue
            }
            remainingUnconfirmed[ackId] = seq
          }
          hasNewerUnconfirmed = Object.keys(remainingUnconfirmed).length > 0
          unconfirmedSentSeqByChamber = { ...state.unconfirmedSentSeqByChamber }
          if (hasNewerUnconfirmed) {
            unconfirmedSentSeqByChamber[chamberId] = remainingUnconfirmed
          } else {
            delete unconfirmedSentSeqByChamber[chamberId]
          }
        }
        // Only mark the chamber 0-RTT cached once this hub's SSE connection is
        // subscribed AND no newer unconfirmed send postdates this snapshot.
        const canMarkLoaded = state.sseReadyByHub[hubId] !== false && !hasNewerUnconfirmed
        const loadedChambers =
          canMarkLoaded && !state.loadedChambers.includes(chamberId)
            ? [...state.loadedChambers, chamberId]
            : !canMarkLoaded && state.loadedChambers.includes(chamberId)
              ? state.loadedChambers.filter((id) => id !== chamberId)
              : state.loadedChambers
        const currentEpoch = state.hubEpochByHub[hubId] ?? 0
        return {
          messagesByChamber: {
            ...state.messagesByChamber,
            [chamberId]: merged,
          },
          outboxByChamber: retireConfirmedOutbox(state.outboxByChamber, chamberId, merged),
          loadedChambers,
          fetchedEpochByChamber: {
            ...state.fetchedEpochByChamber,
            [chamberId]: currentEpoch,
          },
          nextPageByChamber,
          loadedOlderChambers,
          verifiedHistoryIdsByChamber: {
            ...state.verifiedHistoryIdsByChamber,
            [chamberId]: mergedVerifiedIds,
          },
          liveMsgSeqByChamber: {
            ...state.liveMsgSeqByChamber,
            [chamberId]: nextLiveSeqMap,
          },
          unconfirmedSentSeqByChamber,
        }
      })
      persist()
      return preservedOlder
    },

    prependOlderMessages: (chamberId, msgs, nextPage, expected) => {
      let committed = false
      const hubId = splitChamberKey(chamberId).hubId
      set((state) => {
        if ((state.hubEpochByHub[hubId] ?? 0) !== expected.hubEpoch) return state
        if (state.fetchedEpochByChamber[chamberId] !== expected.hubEpoch) return state
        if ((state.nextPageByChamber[chamberId] ?? null) !== expected.cursor) return state
        committed = true
        const existing = state.messagesByChamber[chamberId] ?? []
        const merged = reconcileCallRequestStatuses(
          chamberId,
          mergeMessages(msgs, existing),
          state.callRequestStatusById,
        )
        const mergedIds = new Set(merged.map((m) => m.id))
        const prevVerified = state.verifiedHistoryIdsByChamber[chamberId] ?? []
        const nextVerified = Array.from(new Set([...msgs.map((m) => m.id), ...prevVerified]))
        const prevUnconfirmed = state.unconfirmedSentSeqByChamber[chamberId]
        let unconfirmedSentSeqByChamber = state.unconfirmedSentSeqByChamber
        if (prevUnconfirmed && Object.keys(prevUnconfirmed).some((id) => mergedIds.has(id))) {
          const remaining: Record<string, number> = {}
          for (const [id, seq] of Object.entries(prevUnconfirmed)) {
            if (!mergedIds.has(id)) remaining[id] = seq
          }
          unconfirmedSentSeqByChamber = { ...state.unconfirmedSentSeqByChamber }
          if (Object.keys(remaining).length > 0) unconfirmedSentSeqByChamber[chamberId] = remaining
          else delete unconfirmedSentSeqByChamber[chamberId]
        }
        return {
          messagesByChamber: {
            ...state.messagesByChamber,
            [chamberId]: merged,
          },
          outboxByChamber: retireConfirmedOutbox(state.outboxByChamber, chamberId, merged),
          unconfirmedSentSeqByChamber,
          nextPageByChamber: {
            ...state.nextPageByChamber,
            [chamberId]: nextPage,
          },
          loadedOlderChambers: state.loadedOlderChambers.includes(chamberId)
            ? state.loadedOlderChambers
            : [...state.loadedOlderChambers, chamberId],
          verifiedHistoryIdsByChamber: {
            ...state.verifiedHistoryIdsByChamber,
            [chamberId]: nextVerified,
          },
        }
      })
      if (committed) persist()
      return committed
    },

    applyMessage: (m) => {
      set((state) => {
        const list = state.messagesByChamber[m.chamberId] ?? []
        const alreadyPresent = list.some((x) => x.id === m.id)
        const nextSeq = alreadyPresent ? state.liveMessageSeq : state.liveMessageSeq + 1
        const messagesByChamber = alreadyPresent
          ? state.messagesByChamber
          : { ...state.messagesByChamber, [m.chamberId]: mergeMessages(list, [m]) }
        const liveMsgSeqByChamber = alreadyPresent
          ? state.liveMsgSeqByChamber
          : {
              ...state.liveMsgSeqByChamber,
              [m.chamberId]: {
                ...(state.liveMsgSeqByChamber[m.chamberId] ?? {}),
                [m.id]: nextSeq,
              },
            }
        // The id the hub minted is the only correlation there is: someone else
        // posting the same text can no longer retire our pending bubble.
        const pending = state.outboxByChamber[m.chamberId]
        const outboxByChamber = pending?.some((o) => o.serverId === m.id)
          ? {
              ...state.outboxByChamber,
              [m.chamberId]: pending.filter((o) => o.serverId !== m.id),
            }
          : state.outboxByChamber
        const prevUnconfirmed = state.unconfirmedSentSeqByChamber[m.chamberId]
        let unconfirmedSentSeqByChamber = state.unconfirmedSentSeqByChamber
        if (prevUnconfirmed && m.id in prevUnconfirmed) {
          const remaining = { ...prevUnconfirmed }
          delete remaining[m.id]
          unconfirmedSentSeqByChamber = { ...state.unconfirmedSentSeqByChamber }
          if (Object.keys(remaining).length > 0) unconfirmedSentSeqByChamber[m.chamberId] = remaining
          else delete unconfirmedSentSeqByChamber[m.chamberId]
        }
        return {
          messagesByChamber,
          outboxByChamber,
          liveMessageSeq: nextSeq,
          liveMsgSeqByChamber,
          unconfirmedSentSeqByChamber,
        }
      })
      persist()
    },

    markRead: (chamberId) => {
      const msgs = get().messagesByChamber[chamberId] ?? []
      if (msgs.length === 0) return
      const newest = messageKey(msgs[msgs.length - 1])
      // Monotonic: a stale render must never walk the watermark backwards.
      if ((get().lastReadByChamber[chamberId] ?? '') >= newest) return
      set((state) => ({ lastReadByChamber: { ...state.lastReadByChamber, [chamberId]: newest } }))
      persist()
    },

    // Access was revoked: navigating away is not enough, because the chamber
    // stays in the list, stays tappable, and fails again on every tap.
    pruneChamber: (chamberId, notice) => {
      let redirected = false
      set((state) => {
        const messagesByChamber = { ...state.messagesByChamber }
        const lastReadByChamber = { ...state.lastReadByChamber }
        const outboxByChamber = { ...state.outboxByChamber }
        const nextPageByChamber = { ...state.nextPageByChamber }
        const fetchedEpochByChamber = { ...state.fetchedEpochByChamber }
        const verifiedHistoryIdsByChamber = { ...state.verifiedHistoryIdsByChamber }
        const liveMsgSeqByChamber = { ...state.liveMsgSeqByChamber }
        const unconfirmedSentSeqByChamber = { ...state.unconfirmedSentSeqByChamber }
        delete messagesByChamber[chamberId]
        delete lastReadByChamber[chamberId]
        delete outboxByChamber[chamberId]
        delete nextPageByChamber[chamberId]
        delete fetchedEpochByChamber[chamberId]
        delete verifiedHistoryIdsByChamber[chamberId]
        delete liveMsgSeqByChamber[chamberId]
        delete unconfirmedSentSeqByChamber[chamberId]
        redirected = state.view.name === 'conversation' && state.view.chamberId === chamberId
        return {
          chambers: state.chambers.filter((c) => c.id !== chamberId),
          messagesByChamber,
          lastReadByChamber,
          outboxByChamber,
          loadedChambers: state.loadedChambers.filter((id) => id !== chamberId),
          fetchedEpochByChamber,
          nextPageByChamber,
          loadedOlderChambers: state.loadedOlderChambers.filter((id) => id !== chamberId),
          verifiedHistoryIdsByChamber,
          liveMsgSeqByChamber,
          unconfirmedSentSeqByChamber,
          view:
            state.view.name === 'conversation' && state.view.chamberId === chamberId
              ? { name: 'projects' as const }
              : state.view,
          accessNotice: notice ?? state.accessNotice,
        }
      })
      if (redirected && get().mode !== 'app') writeViewHash({ name: 'projects' }, true)
      persist()
    },

    setAccessNotice: (n) => set({ accessNotice: n }),

    setShowCompletedArchived: (on) =>
      set((state) => {
        if (state.creds) {
          try {
            localStorage.setItem(showCompletedKey(state.creds), String(on))
          } catch {
            /* storage unavailable: the choice still applies for this session */
          }
        } else if (state.mode === 'app') {
          try {
            localStorage.setItem(APP_SHOW_COMPLETED_KEY, String(on))
          } catch {
            /* storage unavailable: the choice still applies for this session */
          }
        }
        return { showCompletedArchived: on }
      }),

    setConnection: (c) => get().setConnectionForHub('', c),

    setConnectionForHub: (hubId, c) =>
      set((state) => {
        const connectionByHub = { ...state.connectionByHub, [hubId]: c }
        const pinFailedHubs =
          c === 'live' ? state.pinFailedHubs.filter((id) => id !== hubId) : state.pinFailedHubs
        const sseReadyByHub =
          c === 'live' ? state.sseReadyByHub : { ...state.sseReadyByHub, [hubId]: false }
        return {
          connectionByHub,
          pinFailedHubs,
          sseReadyByHub,
          connection: aggregateConnection(connectionByHub),
        }
      }),

    setHubRole: (role) => set({ hubRole: role }),
    setHubAccess: (access) => set({ hubAccess: access }),
    setVoiceEnabled: (enabled) => set({ voiceEnabled: enabled }),
    setHubVersion: (v) => set({ hubVersion: v }),

    enqueueOutbox: (chamberId, body) => {
      const clientId = nextClientId
      nextClientId += 1
      set((state) => ({
        outboxByChamber: {
          ...state.outboxByChamber,
          [chamberId]: [
            ...(state.outboxByChamber[chamberId] ?? []),
            { clientId, chamberId, body, state: 'sending' as const, serverId: null, error: null },
          ],
        },
      }))
      return clientId
    },

    /** The hub took it and named it. If that message already sits in the
     * thread (the stream beat the response), the bubble is done now. */
    markOutboxSent: (chamberId, clientId, serverId) =>
      set((state) => {
        const already = (state.messagesByChamber[chamberId] ?? []).some((m) => m.id === serverId)
        const items = state.outboxByChamber[chamberId] ?? []
        if (already) {
          return {
            outboxByChamber: {
              ...state.outboxByChamber,
              [chamberId]: items.filter((o) => o.clientId !== clientId),
            },
          }
        }
        const nextSendAckSeq = state.sendAckSeq + 1
        const ackKey = serverId || `#client-${clientId}`
        return {
          outboxByChamber: {
            ...state.outboxByChamber,
            [chamberId]: items.map((o) =>
              o.clientId === clientId ? { ...o, state: 'sent' as const, serverId } : o,
            ),
          },
          sendAckSeq: nextSendAckSeq,
          unconfirmedSentSeqByChamber: {
            ...state.unconfirmedSentSeqByChamber,
            [chamberId]: {
              ...(state.unconfirmedSentSeqByChamber[chamberId] ?? {}),
              [ackKey]: nextSendAckSeq,
            },
          },
        }
      }),

    failOutbox: (chamberId, clientId, error = null) =>
      set(setOutboxState(chamberId, clientId, 'failed', error)),
    retryOutbox: (chamberId, clientId) =>
      set(setOutboxState(chamberId, clientId, 'sending', null)),

    resolveOutbox: (chamberId, clientId) =>
      set((state) => {
        const items = state.outboxByChamber[chamberId] ?? []
        const target = items.find((o) => o.clientId === clientId)
        const unconfirmedSend =
          target?.state === 'sent' &&
          target.serverId !== null &&
          !(state.messagesByChamber[chamberId] ?? []).some((m) => m.id === target.serverId)
        return {
          outboxByChamber: {
            ...state.outboxByChamber,
            [chamberId]: items.filter((o) => o.clientId !== clientId),
          },
          // If the acknowledgement timeout retired a sent message before SSE or
          // REST ever confirmed it, invalidate cached history so an open or
          // subsequent visit reconciles from the server instead of losing it.
          loadedChambers: unconfirmedSend
            ? state.loadedChambers.filter((id) => id !== chamberId)
            : state.loadedChambers,
        }
      }),
  }
})

/**
 * The single owner check. Owner-only UI is never rendered for anyone else —
 * not disabled, absent — and a session whose role has not come back from
 * `/api/whoami` yet is not an owner either.
 *
 * This is chrome only. Security is the hub's default-deny classifier; the app
 * never trusts its own flag for anything but what it draws.
 */
export function useIsOwner(scope?: string): boolean {
  return useAppStore((s) => isOwnerFor(s, scope))
}

/** The check itself. Without a scope it answers for the session (browser
 * mode's one hub); with a chamber key it answers for the hub that chamber is
 * on, because a token can own one hub and be a guest on the next. */
export function isOwnerFor(
  s: Pick<AppState, 'hubRole' | 'roleByHub'>,
  scope?: string,
): boolean {
  if (scope === undefined) return s.hubRole === 'owner'
  return (s.roleByHub[splitChamberKey(scope).hubId] ?? s.hubRole) === 'owner'
}

/** True unless the token for this chamber's hub is explicitly a read-only
 * `visitor` discuss link. Older hubs omit `access`, which stays `collaborator`. */
export function canActFor(
  s: Pick<AppState, 'hubAccess' | 'accessByHub'>,
  scope?: string,
): boolean {
  const access = scope === undefined ? s.hubAccess : (s.accessByHub[splitChamberKey(scope).hubId] ?? s.hubAccess)
  return access !== 'visitor'
}

export function useCanAct(scope?: string): boolean {
  return useAppStore((s) => canActFor(s, scope))
}

export function voiceEnabledFor(
  s: Pick<AppState, 'voiceEnabled' | 'voiceEnabledByHub'>,
  scope?: string,
): boolean {
  if (scope === undefined) return s.voiceEnabled
  return s.voiceEnabledByHub[splitChamberKey(scope).hubId] ?? s.voiceEnabled
}

export function useVoiceEnabled(scope?: string): boolean {
  return useAppStore((s) => voiceEnabledFor(s, scope))
}

/** True when a new voice call can actually be initiated for `chamberId`:
 * voice must be enabled on its hub AND that hub must be reachable/authenticated. */
export function isVoiceCallable(
  s: Pick<
    AppState,
    | 'mode'
    | 'connection'
    | 'connectionByHub'
    | 'authFailedHubs'
    | 'pinFailedHubs'
    | 'voiceEnabled'
    | 'voiceEnabledByHub'
  >,
  chamberId: string,
): boolean {
  if (!voiceEnabledFor(s, chamberId)) return false
  if (s.mode === 'app') {
    const hubId = splitChamberKey(chamberId).hubId
    if (s.pinFailedHubs.includes(hubId) || s.authFailedHubs.includes(hubId)) return false
    return s.connectionByHub[hubId] !== 'offline'
  }
  return s.connection !== 'offline'
}

export function useVoiceCallable(chamberId: string): boolean {
  return useAppStore((s) => isVoiceCallable(s, chamberId))
}

export function isNativeRingPlayingFor(
  s: Pick<AppState, 'nativeRingingCallKeys'>,
  call: Pick<IncomingCall, 'chamberId' | 'requestId'>,
): boolean {
  return Boolean(s.nativeRingingCallKeys[scopedCallKey(callHubId(call), call.requestId)])
}

export function resetAppStore(): void {
  resetChamberEvents()
  cancelPendingCachedState()
  hubClientFactory = null
  try {
    for (const key of Object.keys(localStorage)) {
      if (key.startsWith(CACHE_PREFIX)) localStorage.removeItem(key)
    }
  } catch {
    /* storage unavailable */
  }
  useAppStore.setState({ ...initialData, showCompletedArchived: false })
}
