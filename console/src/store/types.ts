import type { HubClient } from '../api/hubClient'
import type { ConsoleClient } from '../api/hubRouter'
import type {
  AccessLevel,
  Chamber,
  ChamberMessage,
  Credentials,
  HubCapabilities,
  IncomingCall,
  VoiceAgentInfo,
  WorkerAgentInfo,
} from '../api/types'
import type { HubAccount, HubsBackend } from './hubs'

/** Per account: whether the projects list shows the completed and archived
 * folds. A name is reusable and a token is not, so the preference is keyed on
 * the token like every other per-account store. */
export const SHOW_COMPLETED_PREFIX = 'agent-console.show-archived.'
export const APP_SHOW_COMPLETED_KEY = 'agent-console.app.show-archived'

/** The fields a status refresh is allowed to carry: liveness only. Name and
 * ordering belong to the index read, not to a status event. */
export const LIVENESS_FIELDS = [
  'running',
  'agentRunning',
  'session',
  'nextWakeDisplay',
  'completed',
  'archived',
  'hasOpenQuestion',
  'hasMissedCall',
  'latestMissedCall',
  'openFeedbackCount',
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
export type HubIdentityStatus = 'pending' | 'synced' | 'failed'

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
  /** Saved invite hubs in app mode whose exact access tier (`visitor` vs
   * `collaborator`) has not yet been confirmed by `/api/whoami` this session. */
  accessPendingHubs: string[]
  capabilitiesByHub: Record<string, HubCapabilities>
  voiceEnabledByHub: Record<string, boolean>
  voiceAgentsByHub: Record<string, VoiceAgentInfo[]>
  workerAgentsByHub: Record<string, WorkerAgentInfo[]>
  /** Preferred voice agent ID per chamber (`''` = Auto match client language).
   * Keyed by chamber key (`cham-a` in browser mode, `<hubId>:cham-a` in app mode). */
  voiceAgentPrefByChamber: Record<string, string>
  identityStatusByHub: Record<string, HubIdentityStatus>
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
  /** True in browser mode after restoring a saved invite credential until
   * `/api/whoami` confirms whether it is a `visitor` or `collaborator`. */
  hubAccessPending: boolean
  hubCapabilities: HubCapabilities | null
  voiceEnabled: boolean
  voiceAgents: VoiceAgentInfo[]
  workerAgents: WorkerAgentInfo[]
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
      voiceAgents?: VoiceAgentInfo[]
      workerAgents?: WorkerAgentInfo[]
      version?: string | null
      capabilities?: HubCapabilities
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
      voiceAgents?: VoiceAgentInfo[]
      workerAgents?: WorkerAgentInfo[]
      name?: string
      version?: string | null
      capabilities?: HubCapabilities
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
  markHubIdentityFailed(hubId: string): void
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
  setHubCapabilities(caps: HubCapabilities | null): void
  setVoiceEnabled(enabled: boolean): void
  setVoiceAgents(agents: VoiceAgentInfo[]): void
  setWorkerAgents(agents: WorkerAgentInfo[], hubId?: string): void
  setVoiceAgentPref(chamberId: string, agentId: string): void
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
