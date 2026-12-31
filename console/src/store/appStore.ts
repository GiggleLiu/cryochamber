import { create } from 'zustand'
import { HubClient } from '../api/hubClient'
import { HubRouter, type ConsoleClient } from '../api/hubRouter'
import {
  messageKey,
  type AccessLevel,
  type Chamber,
  type ChamberMessage,
  type Credentials,
  type HubCapabilities,
  type IncomingCall,
  type MissedCallSummary,
  type VoiceAgentInfo,
  type WorkerAgentInfo,
} from '../api/types'
import {
  clearAllVoiceAgentPrefs,
  clearVoiceAgentPref,
  clearVoiceAgentPrefsForHub,
  loadAllVoiceAgentPrefs,
  saveVoiceAgentPref,
} from '../lib/voiceAgent'
import { splitChamberKey } from '../lib/hubKeys'
import type { HubAccount, HubsBackend } from './hubs'
import { saveCredentials, clearCredentials } from './auth'
import {
  loadCachedState,
  saveCachedStateDebounced,
  cancelPendingCachedState,
  clearCachedState,
  cacheKey,
  CACHE_PREFIX,
} from './cache'
import { resetChamberEvents } from './chamberEvents'
import { writeViewHash } from '../lib/hashRoute'
import { discardPrewarmedVoiceAudio, prewarmVoiceAudio } from '../lib/voiceSession'
import { cleanupWebPushOnLogout, closeSwCallNotifications } from '../lib/webPush'
import {
  cancelAndroidCallNotification,
  loadAndroidBgRingPref,
  saveAndroidBgRingPref,
} from '../lib/androidBgRing'
import {
  APP_SHOW_COMPLETED_KEY,
  AUTH_LOGOUT_REASON,
  LIVENESS_FIELDS,
  type ActiveCallBarSnapshot,
  type AppState,
  type Connection,
  type HubIdentityStatus,
  type HubRole,
  type OutboxItem,
  type View,
} from './types'
import {
  callHubId,
  patchCallRequestStatus,
  pruneResolvedCallIds,
  reconcileCallRequestStatuses,
  sameMissedCall,
  scopedCallKey,
  sortIncomingCalls,
  statusFromClaimReason,
} from './callHelpers'
import {
  aggregateConnection,
  hubIdOf,
  loadAppShowCompleted,
  loadShowCompleted,
  mergeMessages,
  onlyHubs,
  retireConfirmedOutbox,
  scopeCachedState,
  serverCursorKey,
  setOutboxState,
  showCompletedKey,
  withoutHub,
} from './messageHelpers'

export {
  ACCESS_REVOKED_NOTICE,
  AUTH_LOGOUT_REASON,
  type ActiveCallBarSnapshot,
  type AppState,
  type Connection,
  type HubIdentityStatus,
  type HubRole,
  type OutboxItem,
  type View,
} from './types'
export { hubIdOf, selfNameFor, showCompletedKey, unreadCount } from './messageHelpers'

let nextClientId = 1

/** How app mode builds a client for a hub, kept from `initApp` so adding or
 * removing a hub can rebuild the router. Process-lifetime configuration, not
 * state: nothing renders from it. */
let hubClientFactory: ((hub: HubAccount) => HubClient) | null = null

const initialData = {
  mode: 'browser' as 'browser' | 'app',
  creds: null as Credentials | null,
  client: null as ConsoleClient | null,
  hubs: [] as HubAccount[],
  hubsBackend: null as HubsBackend | null,
  roleByHub: {} as Record<string, HubRole>,
  accessByHub: {} as Record<string, AccessLevel>,
  accessPendingHubs: [] as string[],
  capabilitiesByHub: {} as Record<string, HubCapabilities>,
  voiceEnabledByHub: {} as Record<string, boolean>,
  voiceAgentsByHub: {} as Record<string, VoiceAgentInfo[]>,
  workerAgentsByHub: {} as Record<string, WorkerAgentInfo[]>,
  voiceAgentPrefByChamber: {} as Record<string, string>,
  identityStatusByHub: {} as Record<string, HubIdentityStatus>,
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
  hubAccessPending: false,
  hubCapabilities: null as HubCapabilities | null,
  voiceEnabled: false,
  voiceAgents: [] as VoiceAgentInfo[],
  workerAgents: [] as WorkerAgentInfo[],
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
        hubAccess: c.role === 'owner' ? 'owner' : null,
        hubAccessPending: c.role !== 'owner',
        hubCapabilities: null,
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
        voiceAgentPrefByChamber: loadAllVoiceAgentPrefs(),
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
        // Saved invite accounts stay access-pending until `whoami` confirms
        // whether they are `visitor` or `collaborator`, preventing stale
        // cached messages from flashing or firing a 403 history fetch.
        roleByHub: Object.fromEntries(hubs.map((h) => [h.id, h.role])),
        accessByHub: Object.fromEntries(
          hubs.filter((h) => h.role === 'owner').map((h) => [h.id, 'owner' as AccessLevel]),
        ),
        accessPendingHubs: hubs.filter((h) => h.role !== 'owner').map((h) => h.id),
        capabilitiesByHub: {},
        voiceEnabledByHub: {},
        voiceAgentsByHub: {},
        workerAgentsByHub: {},
        voiceAgentPrefByChamber: loadAllVoiceAgentPrefs(hubs.map((h) => h.id)),
        identityStatusByHub: Object.fromEntries(
          hubs.map((h) => [h.id, 'pending' as HubIdentityStatus]),
        ),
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
      const identityChanged = Boolean(
        known &&
          (known.token !== hub.token || JSON.stringify(known.trust) !== JSON.stringify(hub.trust)),
      )
      const resolvedAccess: AccessLevel | undefined =
        identity?.access !== undefined
          ? identity.access
          : hub.role === 'owner'
            ? 'owner'
            : state.accessByHub[hub.id]
      const accessByHub =
        resolvedAccess !== undefined
          ? { ...state.accessByHub, [hub.id]: resolvedAccess }
          : state.accessByHub
      const accessPendingHubs =
        resolvedAccess !== undefined
          ? state.accessPendingHubs.filter((id) => id !== hub.id)
          : state.accessPendingHubs.includes(hub.id)
            ? state.accessPendingHubs
            : [...state.accessPendingHubs, hub.id]
      const capabilitiesByHub =
        identity?.capabilities !== undefined
          ? { ...state.capabilitiesByHub, [hub.id]: identity.capabilities }
          : state.capabilitiesByHub
      const voiceEnabledByHub =
        identity?.voiceEnabled !== undefined
          ? { ...state.voiceEnabledByHub, [hub.id]: identity.voiceEnabled }
          : identityChanged
            ? Object.fromEntries(
                Object.entries(state.voiceEnabledByHub).filter(([id]) => id !== hub.id),
              )
            : state.voiceEnabledByHub
      const voiceAgentsByHub =
        identity?.voiceAgents !== undefined
          ? { ...state.voiceAgentsByHub, [hub.id]: identity.voiceAgents }
          : identityChanged
            ? Object.fromEntries(
                Object.entries(state.voiceAgentsByHub).filter(([id]) => id !== hub.id),
              )
            : state.voiceAgentsByHub
      const workerAgentsByHub =
        identity?.workerAgents !== undefined
          ? { ...state.workerAgentsByHub, [hub.id]: identity.workerAgents }
          : identityChanged
            ? Object.fromEntries(
                Object.entries(state.workerAgentsByHub).filter(([id]) => id !== hub.id),
              )
            : state.workerAgentsByHub
      const identityStatusByHub = {
        ...state.identityStatusByHub,
        [hub.id]:
          identity !== undefined
            ? ('synced' as HubIdentityStatus)
            : known && !identityChanged && state.identityStatusByHub[hub.id]
              ? state.identityStatusByHub[hub.id]
              : ('pending' as HubIdentityStatus),
      }
      const versionByHub =
        identity?.version !== undefined
          ? { ...state.versionByHub, [hub.id]: identity.version }
          : state.versionByHub
      const onThisHub = (key: string) => splitChamberKey(key).hubId === hub.id
      const purgeVisitor = resolvedAccess === 'visitor'
      set({
        hubs,
        client: routerOver(hubs),
        roleByHub: { ...state.roleByHub, [hub.id]: hub.role },
        accessByHub,
        accessPendingHubs,
        capabilitiesByHub,
        voiceEnabledByHub,
        voiceAgentsByHub,
        workerAgentsByHub,
        voiceAgentPrefByChamber: {
          ...loadAllVoiceAgentPrefs([hub.id]),
          ...state.voiceAgentPrefByChamber,
        },
        identityStatusByHub,
        selfNameByHub: { ...state.selfNameByHub, [hub.id]: hub.name },
        versionByHub,
        ...(purgeVisitor
          ? {
              messagesByChamber: withoutHub(state.messagesByChamber, hub.id),
              lastReadByChamber: withoutHub(state.lastReadByChamber, hub.id),
              outboxByChamber: withoutHub(state.outboxByChamber, hub.id),
              loadedChambers: state.loadedChambers.filter((id) => !onThisHub(id)),
              nextPageByChamber: withoutHub(state.nextPageByChamber, hub.id),
              loadedOlderChambers: state.loadedOlderChambers.filter((id) => !onThisHub(id)),
              verifiedHistoryIdsByChamber: withoutHub(state.verifiedHistoryIdsByChamber, hub.id),
              liveMsgSeqByChamber: withoutHub(state.liveMsgSeqByChamber, hub.id),
              unconfirmedSentSeqByChamber: withoutHub(state.unconfirmedSentSeqByChamber, hub.id),
            }
          : {}),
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
      if (purgeVisitor) persist()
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
      const capabilitiesByHub = { ...state.capabilitiesByHub }
      const voiceEnabledByHub = { ...state.voiceEnabledByHub }
      const voiceAgentsByHub = { ...state.voiceAgentsByHub }
      const workerAgentsByHub = { ...state.workerAgentsByHub }
      const identityStatusByHub = { ...state.identityStatusByHub }
      const selfNameByHub = { ...state.selfNameByHub }
      const versionByHub = { ...state.versionByHub }
      delete connectionByHub[hubId]
      delete roleByHub[hubId]
      delete accessByHub[hubId]
      delete capabilitiesByHub[hubId]
      delete voiceEnabledByHub[hubId]
      delete voiceAgentsByHub[hubId]
      delete workerAgentsByHub[hubId]
      clearVoiceAgentPrefsForHub(hubId)
      delete identityStatusByHub[hubId]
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
        accessPendingHubs: state.accessPendingHubs.filter((id) => id !== hubId),
        capabilitiesByHub,
        voiceEnabledByHub,
        voiceAgentsByHub,
        workerAgentsByHub,
        voiceAgentPrefByChamber: withoutHub(state.voiceAgentPrefByChamber, hubId),
        identityStatusByHub,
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

    setHubIdentity: (hubId, who) => {
      let purgedVisitor = false
      set((state) => {
        const nextAccess: AccessLevel | undefined =
          who.access !== undefined
            ? who.access
            : who.role === 'owner'
              ? 'owner'
              : state.accessByHub[hubId]
        const onThisHub = (key: string) => splitChamberKey(key).hubId === hubId
        const purgeVisitor = nextAccess === 'visitor'
        purgedVisitor = purgeVisitor
        return {
          roleByHub: { ...state.roleByHub, [hubId]: who.role },
          accessByHub:
            nextAccess === undefined
              ? state.accessByHub
              : { ...state.accessByHub, [hubId]: nextAccess },
          accessPendingHubs:
            nextAccess !== undefined
              ? state.accessPendingHubs.filter((id) => id !== hubId)
              : state.accessPendingHubs,
          capabilitiesByHub:
            who.capabilities === undefined
              ? state.capabilitiesByHub
              : { ...state.capabilitiesByHub, [hubId]: who.capabilities },
          voiceEnabledByHub:
            who.voiceEnabled === undefined
              ? state.voiceEnabledByHub
              : { ...state.voiceEnabledByHub, [hubId]: who.voiceEnabled },
          voiceAgentsByHub:
            who.voiceAgents === undefined
              ? state.voiceAgentsByHub
              : { ...state.voiceAgentsByHub, [hubId]: who.voiceAgents },
          workerAgentsByHub:
            who.workerAgents === undefined
              ? state.workerAgentsByHub
              : { ...state.workerAgentsByHub, [hubId]: who.workerAgents },
          identityStatusByHub: { ...state.identityStatusByHub, [hubId]: 'synced' },
          selfNameByHub:
            who.name === undefined
              ? state.selfNameByHub
              : { ...state.selfNameByHub, [hubId]: who.name },
          versionByHub:
            who.version === undefined
              ? state.versionByHub
              : { ...state.versionByHub, [hubId]: who.version },
          ...(purgeVisitor
            ? {
                messagesByChamber: withoutHub(state.messagesByChamber, hubId),
                lastReadByChamber: withoutHub(state.lastReadByChamber, hubId),
                outboxByChamber: withoutHub(state.outboxByChamber, hubId),
                loadedChambers: state.loadedChambers.filter((id) => !onThisHub(id)),
                nextPageByChamber: withoutHub(state.nextPageByChamber, hubId),
                loadedOlderChambers: state.loadedOlderChambers.filter((id) => !onThisHub(id)),
                verifiedHistoryIdsByChamber: withoutHub(state.verifiedHistoryIdsByChamber, hubId),
                liveMsgSeqByChamber: withoutHub(state.liveMsgSeqByChamber, hubId),
                unconfirmedSentSeqByChamber: withoutHub(state.unconfirmedSentSeqByChamber, hubId),
              }
            : {}),
        }
      })
      if (purgedVisitor) persist()
    },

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

    markHubIdentityFailed: (hubId) =>
      set((state) =>
        state.identityStatusByHub[hubId] === 'failed'
          ? state
          : {
              identityStatusByHub: {
                ...state.identityStatusByHub,
                [hubId]: 'failed',
              },
            },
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
        const voiceAgentPrefByChamber = { ...state.voiceAgentPrefByChamber }
        delete messagesByChamber[chamberId]
        delete lastReadByChamber[chamberId]
        delete outboxByChamber[chamberId]
        delete nextPageByChamber[chamberId]
        delete fetchedEpochByChamber[chamberId]
        delete verifiedHistoryIdsByChamber[chamberId]
        delete liveMsgSeqByChamber[chamberId]
        delete unconfirmedSentSeqByChamber[chamberId]
        delete voiceAgentPrefByChamber[chamberId]
        clearVoiceAgentPref(chamberId)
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
          voiceAgentPrefByChamber,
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
    setHubAccess: (access) => {
      set((state) => ({
        hubAccess: access,
        hubAccessPending: false,
        ...(access === 'visitor'
          ? {
              messagesByChamber: {},
              lastReadByChamber: {},
              outboxByChamber: {},
              loadedChambers: [],
              nextPageByChamber: {},
              loadedOlderChambers: [],
              verifiedHistoryIdsByChamber: {},
              liveMsgSeqByChamber: {},
              unconfirmedSentSeqByChamber: {},
            }
          : {}),
      }))
      if (access === 'visitor') persist()
    },
    setHubCapabilities: (caps) => set({ hubCapabilities: caps }),
    setVoiceEnabled: (enabled) => set({ voiceEnabled: enabled }),
    setVoiceAgents: (agents) => set({ voiceAgents: agents }),
    setWorkerAgents: (agents, hubId) => {
      if (hubId && hubId !== '') {
        set((state) => ({
          workerAgentsByHub: { ...state.workerAgentsByHub, [hubId]: agents },
        }))
      } else {
        set({ workerAgents: agents })
      }
    },
    setVoiceAgentPref: (chamberId, agentId) => {
      const trimmed = agentId.trim()
      saveVoiceAgentPref(chamberId, trimmed)
      set((state) => ({
        voiceAgentPrefByChamber: { ...state.voiceAgentPrefByChamber, [chamberId]: trimmed },
      }))
    },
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

/** Resolve the caller's access state for a chamber (or browser session).
 * Returns `'pending'` while a restored invite credential is still waiting for
 * `/api/whoami` to distinguish `visitor` from `collaborator`, so cached
 * internal dev messages never flash and no 403 `/messages` fetch fires. */
export function accessStateFor(
  s: Pick<
    AppState,
    | 'hubRole'
    | 'roleByHub'
    | 'hubAccess'
    | 'accessByHub'
    | 'hubAccessPending'
    | 'accessPendingHubs'
  >,
  scope?: string,
): AccessLevel | 'pending' {
  if (scope !== undefined) {
    const hubId = splitChamberKey(scope).hubId
    if (hubId !== '') {
      const resolved = s.accessByHub[hubId]
      if (resolved !== undefined) return resolved
      if (s.accessPendingHubs.includes(hubId)) return 'pending'
      if (s.roleByHub[hubId] === 'owner') return 'owner'
      if (s.hubAccess !== null) return s.hubAccess
      if (s.hubAccessPending) return 'pending'
      return 'collaborator'
    }
  }
  if (s.hubAccess !== null) return s.hubAccess
  if (s.hubAccessPending) return 'pending'
  if (s.hubRole === 'owner') return 'owner'
  return 'collaborator'
}

export function useAccessState(scope?: string): AccessLevel | 'pending' {
  return useAppStore((s) => accessStateFor(s, scope))
}

/** True only when the token for this chamber's hub can access the shared dev
 * stream (`owner` or verified `collaborator`). Discuss `visitor` links and
 * unverified restored invite sessions (`pending`) both return `false`. */
export function canActFor(
  s: Pick<
    AppState,
    | 'hubRole'
    | 'roleByHub'
    | 'hubAccess'
    | 'accessByHub'
    | 'hubAccessPending'
    | 'accessPendingHubs'
  >,
  scope?: string,
): boolean {
  const access = accessStateFor(s, scope)
  return access !== 'visitor' && access !== 'pending'
}

export function useCanAct(scope?: string): boolean {
  return useAppStore((s) => canActFor(s, scope))
}

export function hubCapabilitiesFor(
  s: Pick<AppState, 'hubCapabilities' | 'capabilitiesByHub'>,
  scope?: string,
): HubCapabilities | null {
  if (scope !== undefined) {
    const hubId = splitChamberKey(scope).hubId
    if (hubId !== '') return s.capabilitiesByHub[hubId] ?? null
  }
  return s.hubCapabilities
}

export function useHubCapabilities(scope?: string): HubCapabilities | null {
  return useAppStore((s) => hubCapabilitiesFor(s, scope))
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

const EMPTY_VOICE_AGENTS: VoiceAgentInfo[] = []

export function voiceAgentsFor(
  s: Pick<AppState, 'voiceAgents' | 'voiceAgentsByHub'>,
  scope?: string,
): VoiceAgentInfo[] {
  if (scope === undefined) return s.voiceAgents
  const hubId = splitChamberKey(scope).hubId
  if (hubId !== '') return s.voiceAgentsByHub[hubId] ?? EMPTY_VOICE_AGENTS
  return s.voiceAgents
}

export function useVoiceAgents(scope?: string): VoiceAgentInfo[] {
  return useAppStore((s) => voiceAgentsFor(s, scope))
}

const EMPTY_WORKER_AGENTS: WorkerAgentInfo[] = []

export function workerAgentsFor(
  s: Pick<AppState, 'workerAgents' | 'workerAgentsByHub'>,
  scope?: string,
): WorkerAgentInfo[] {
  if (scope === undefined) return s.workerAgents
  const hubId = splitChamberKey(scope).hubId
  if (hubId !== '') return s.workerAgentsByHub[hubId] ?? EMPTY_WORKER_AGENTS
  return s.workerAgents
}

export function useWorkerAgents(scope?: string): WorkerAgentInfo[] {
  return useAppStore((s) => workerAgentsFor(s, scope))
}

export function voiceAgentPrefFor(
  s: Pick<AppState, 'voiceAgentPrefByChamber'>,
  chamberId?: string,
): string {
  if (!chamberId) return ''
  return s.voiceAgentPrefByChamber[chamberId] ?? ''
}

export function useVoiceAgentPref(chamberId?: string): string {
  return useAppStore((s) => voiceAgentPrefFor(s, chamberId))
}

export type VoiceUnavailableReason = 'not_configured' | 'offline'

/** Returns why a new voice call cannot currently be placed for `chamberId`, or
 * `null` when voice is enabled on that hub and the hub is reachable. */
export function voiceUnavailableReasonFor(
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
): VoiceUnavailableReason | null {
  if (s.mode === 'app') {
    const hubId = splitChamberKey(chamberId).hubId
    if (
      s.pinFailedHubs.includes(hubId) ||
      s.authFailedHubs.includes(hubId) ||
      s.connectionByHub[hubId] === 'offline'
    ) {
      return 'offline'
    }
  } else if (s.connection === 'offline') {
    return 'offline'
  }
  if (!voiceEnabledFor(s, chamberId)) return 'not_configured'
  return null
}

export function useVoiceUnavailableReason(chamberId: string): VoiceUnavailableReason | null {
  return useAppStore((s) => voiceUnavailableReasonFor(s, chamberId))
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
  return voiceUnavailableReasonFor(s, chamberId) === null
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
  clearAllVoiceAgentPrefs()
  useAppStore.setState({ ...initialData, showCompletedArchived: false })
}
