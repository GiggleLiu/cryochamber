import { useEffect, useRef, useState } from 'react'
import { useAppStore } from './store/appStore'
import { loadCredentials, saveCredentials } from './store/auth'
import { purgeLegacyStorage } from './store/cache'
import { useEventLoop } from './hooks/useEventLoop'
import {
  applyHubWhoami,
  INVALID_INVITE_REASON,
  MALFORMED_INVITE_REASON,
} from './lib/hubSignIn'
import { downloadUpload, filenameFromHref, HUB_FILES_RE } from './lib/download'
import { isUnauthorized, type AccessLevel } from './api/types'
import { HubClient, type WhoAmI } from './api/hubClient'
import { HubRouter } from './api/hubRouter'
import { isAndroidTauri, isTauri, supportsNativeBgRing } from './lib/env'
import {
  appRuntime,
  bootApp,
  hubIdentityFingerprint,
  parseInviteLink,
  refreshAppHubIdentity,
} from './lib/appBoot'
import {
  ackAndroidCallAction,
  cancelAndroidCallNotification,
  drainPendingAndroidCallActions,
  syncAndroidBackgroundMonitor,
} from './lib/androidBgRing'
import { reconcileWebPush } from './lib/webPush'
import { dispatchBack } from './lib/backStack'
import { chamberKey } from './lib/hubKeys'
import { tauriInvoke, tauriListen } from './lib/tauri'
import { toIncomingCall } from './api/hubClient'
import { AddHubView } from './views/AddHubView'
import { LoginView } from './views/LoginView'
import { ProjectsView } from './views/ProjectsView'
import { ConversationView } from './views/ConversationView'
import { CallOverlay } from './views/CallOverlay'
import { IncomingCallOverlay } from './views/IncomingCallOverlay'
import { SettingsSheet } from './views/SettingsSheet'
import { UpdateBar } from './components/UpdateBar'
import { ErrorBoundary } from './components/ErrorBoundary'
import { Sheet } from './components/Sheet'
import { Logo } from './components/Icon'
import { preloadMarkdown } from './components/MessageBody'
import { hashForView, viewFromHash } from './lib/hashRoute'
import { parseVoiceAgents } from './lib/voiceAgent'
import { parseWorkerAgents } from './api/agents'
import { renderUiMessage, translateKnownNotice, useI18n, type UiMessage } from './lib/i18n'

/** Returned by takeInviteToken for a `#invite=` fragment whose value is not a
 * usable token — the caller says so on the login screen rather than dropping
 * the user at a bare sign-in form with no explanation. */
export const MALFORMED_INVITE = Symbol('malformed-invite')

/** Invite token captured at boot from `#invite=<hex>`. Stripping comes first
 * and happens for ANY `#invite=` fragment, valid or not: a token — or a
 * mangled one that still leaks most of a token — must never survive in the
 * address bar, in history, or in anything the user might paste onward.
 * Consumed by the effect below. */
export function takeInviteToken(): string | typeof MALFORMED_INVITE | null {
  const hash = window.location.hash
  if (!hash.startsWith('#invite=')) return null
  window.history.replaceState(null, '', window.location.pathname)
  const value = hash.slice('#invite='.length)
  return /^[0-9a-f]{32,}$/.test(value) ? value : MALFORMED_INVITE
}

export default function App() {
  const { locale, t } = useI18n()
  const creds = useAppStore((s) => s.creds)
  const client = useAppStore((s) => s.client)
  const mode = useAppStore((s) => s.mode)
  const hubs = useAppStore((s) => s.hubs)
  const roleByHub = useAppStore((s) => s.roleByHub)
  const connectionByHub = useAppStore((s) => s.connectionByHub)
  const identityStatusByHub = useAppStore((s) => s.identityStatusByHub)
  const authFailedHubs = useAppStore((s) => s.authFailedHubs)
  const pinFailedHubs = useAppStore((s) => s.pinFailedHubs)
  const bgRingPref = useAppStore((s) => s.bgRingPref)
  const view = useAppStore((s) => s.view)
  const connection = useAppStore((s) => s.connection)
  const settingsOpen = useAppStore((s) => s.settingsOpen)
  const hubRole = useAppStore((s) => s.hubRole)
  const hubAccess = useAppStore((s) => s.hubAccess)
  const hubAccessPending = useAppStore((s) => s.hubAccessPending)
  const chambers = useAppStore((s) => s.chambers)
  const chambersLoaded = useAppStore((s) => s.chambersLoaded)
  const accessNotice = useAppStore((s) => s.accessNotice)
  const activeCallChamberId = useAppStore((s) => s.activeCallChamberId)
  const activeCallSessionId = useAppStore((s) => s.activeCallSessionId)
  const callMinimized = useAppStore((s) => s.callMinimized)
  const callNotice = useAppStore((s) => s.callNotice)
  const setCallNotice = useAppStore((s) => s.setCallNotice)
  const incomingCall = useAppStore((s) => s.incomingCall)
  const [inviteEvent, setInviteEvent] = useState<{
    id: number
    value: string | typeof MALFORMED_INVITE
  } | null>(() => {
    const initial = takeInviteToken()
    return initial ? { id: 1, value: initial } : null
  })
  const inviteSeqRef = useRef(1)
  const switchProbeSeqRef = useRef(0)
  const appSawOfflineRef = useRef<Set<string>>(new Set())
  const appLastAttemptEpochRef = useRef<Record<string, number>>({})
  const appInflightFpRef = useRef<Map<string, number>>(new Map())
  const appLaunchSeqRef = useRef(0)
  const browserWhoamiSeqRef = useRef(0)
  const browserWhoamiInflightRef = useRef(false)
  const browserWhoamiFailedRef = useRef(false)
  const browserSawOfflineRef = useRef(false)
  const browserAttemptEpochRef = useRef<number | null>(null)
  const [pendingSwitch, setPendingSwitch] = useState<{ token: string; who: WhoAmI } | null>(null)
  const [downloadNote, setDownloadNote] = useState<UiMessage | null>(null)
  const [openedLink, setOpenedLink] = useState<string | null>(null)
  const [routeRevision, setRouteRevision] = useState(0)
  const explicitConversationRoute = useRef(viewFromHash()?.name === 'conversation')
  const chamberCount = chambers.length
  const inviteToken = inviteEvent?.value ?? null

  // The app boots from its own remembered hubs, all of them at once. The three
  // effects that follow are browser mode's single-hub session — a stored
  // credential, an invite fragment, one session-wide identity — and none of
  // them has a meaning when there are N hubs, so the app skips them.
  useEffect(() => {
    if (!isTauri()) return
    void bootApp(appRuntime())
  }, [])

  useEffect(() => {
    if (!isTauri()) return
    let disposed = false
    let stop: (() => void) | undefined
    const accept = (urls: string[]) => {
      const link = urls.find((url) => parseInviteLink(url))
      if (link) setOpenedLink(link)
    }
    let listening: Promise<() => void>
    try {
      listening = tauriListen<string[]>('open-urls', (event) => accept(event.payload))
    } catch {
      return
    }
    void listening
      .then((unlisten) => {
        if (disposed) return unlisten()
        stop = unlisten
        void tauriInvoke<string[]>('take_opened_urls').then(accept).catch(() => {})
      })
      .catch(() => {})
    return () => {
      disposed = true
      stop?.()
    }
  }, [])

  useEffect(() => {
    if (isTauri()) return
    // Before anything reads storage: the pre-cutover build's id maps and
    // message cache are keyed on numbers this build has no use for, and a
    // stale cache under a live key would be read as this build's own.
    purgeLegacyStorage()
    if (!useAppStore.getState().creds) {
      const saved = loadCredentials()
      if (saved) useAppStore.getState().setCreds(saved)
    }
  }, [])

  // Opening an invite link is the whole onboarding flow: when signed out, the
  // token in the fragment is exchanged for a session on the spot. When ALREADY
  // signed in with a different token (fresh tab or pasted `#invite=` hash),
  // probe the incoming token without touching the active session and ask the
  // user before switching so an existing session is never silently overwritten.
  useEffect(() => {
    if (isTauri() || !inviteEvent) return
    const exchangeSeq = ++switchProbeSeqRef.current
    const currentCreds = useAppStore.getState().creds
    const startingToken = currentCreds?.token ?? null
    if (!currentCreds) {
      if (inviteEvent.value === MALFORMED_INVITE) {
        useAppStore.getState().logout(MALFORMED_INVITE_REASON)
        return
      }
      const incomingToken = inviteEvent.value
      void new HubClient({ token: incomingToken })
        .whoami()
        .then((who) => {
          if (switchProbeSeqRef.current !== exchangeSeq) return
          if ((useAppStore.getState().creds?.token ?? null) !== startingToken) return
          applyHubWhoami(incomingToken, who)
        })
        .catch(() => {
          if (switchProbeSeqRef.current !== exchangeSeq) return
          if ((useAppStore.getState().creds?.token ?? null) !== startingToken) return
          useAppStore.getState().logout(INVALID_INVITE_REASON)
        })
      return
    }
    if (inviteEvent.value === MALFORMED_INVITE) {
      setPendingSwitch(null)
      setDownloadNote({ key: 'notice.malformedInvite' })
      return
    }
    if (inviteEvent.value === currentCreds.token) {
      setPendingSwitch(null)
      return
    }
    const incomingToken = inviteEvent.value
    // Probe with a bare HubClient (no `onAuthFailure` hook) so a revoked
    // incoming link never signs out the active session.
    void new HubClient({ token: incomingToken })
      .whoami()
      .then((who) => {
        if (switchProbeSeqRef.current !== exchangeSeq) return
        if ((useAppStore.getState().creds?.token ?? null) !== startingToken) return
        if (useAppStore.getState().creds?.token === incomingToken) return
        setPendingSwitch({ token: incomingToken, who })
      })
      .catch(() => {
        if (switchProbeSeqRef.current !== exchangeSeq) return
        if ((useAppStore.getState().creds?.token ?? null) !== startingToken) return
        setDownloadNote({ key: 'notice.invalidInvite' })
      })
  }, [inviteEvent])

  function applyBrowserWhoami(who: WhoAmI) {
    const s = useAppStore.getState()
    const access = who.access ?? (who.role === 'owner' ? 'owner' : 'collaborator')
    s.setHubRole(who.role)
    s.setHubAccess(access)
    s.setHubCapabilities(who.capabilities ?? {})
    s.setVoiceEnabled(who.voice_enabled === true)
    s.setVoiceAgents(parseVoiceAgents(who.voice_agents))
    s.setWorkerAgents(parseWorkerAgents(who.worker_agents))
    s.setHubVersion(who.hub_version ?? null)
    if (!s.creds) return
    if (s.creds.role === who.role && (!who.name || s.creds.name === who.name)) {
      return
    }
    const next = { ...s.creds, role: who.role, name: who.name ?? s.creds.name }
    saveCredentials(next)
    useAppStore.setState({ creds: next, selfName: next.name })
  }

  function startBrowserWhoami(reqClient: HubClient, epoch: number | null) {
    const seq = ++browserWhoamiSeqRef.current
    browserWhoamiInflightRef.current = true
    if (epoch !== null) browserAttemptEpochRef.current = epoch
    reqClient
      .whoami()
      .then((who) => {
        if (browserWhoamiSeqRef.current !== seq || useAppStore.getState().client !== reqClient) {
          return
        }
        browserWhoamiInflightRef.current = false
        browserWhoamiFailedRef.current = false
        applyBrowserWhoami(who)
      })
      .catch(() => {
        if (browserWhoamiSeqRef.current !== seq || useAppStore.getState().client !== reqClient) {
          return
        }
        browserWhoamiInflightRef.current = false
        browserWhoamiFailedRef.current = true
        const stateNow = useAppStore.getState()
        const currentEpoch = stateNow.hubEpochByHub[''] ?? 0
        if (
          stateNow.connection === 'live' &&
          browserAttemptEpochRef.current !== currentEpoch
        ) {
          startBrowserWhoami(reqClient, currentEpoch)
        }
      })
  }

  // App mode has no session-wide identity: retry `/api/whoami` per hub when a
  // hub recovers from offline or reaches `live` after a failed initial attempt,
  // so `voiceEnabledByHub` / access / capabilities heal automatically.
  useEffect(() => {
    if (mode !== 'app' || !(client instanceof HubRouter)) {
      appSawOfflineRef.current.clear()
      appLastAttemptEpochRef.current = {}
      appInflightFpRef.current.clear()
      return
    }
    const liveIds = new Set(hubs.map((h) => h.id))
    for (const id of Array.from(appSawOfflineRef.current)) {
      if (!liveIds.has(id)) appSawOfflineRef.current.delete(id)
    }
    for (const id of Object.keys(appLastAttemptEpochRef.current)) {
      if (!liveIds.has(id)) delete appLastAttemptEpochRef.current[id]
    }
    const storeState = useAppStore.getState()
    for (const hub of hubs) {
      const conn = connectionByHub[hub.id]
      if (conn === 'offline') {
        appSawOfflineRef.current.add(hub.id)
        continue
      }
      if (
        conn !== 'live' ||
        authFailedHubs.includes(hub.id) ||
        pinFailedHubs.includes(hub.id)
      ) {
        continue
      }
      const recoveredFromOffline = appSawOfflineRef.current.delete(hub.id)
      const status = identityStatusByHub[hub.id]
      const epoch = storeState.hubEpochByHub[hub.id] ?? 0
      const needsRetry =
        recoveredFromOffline ||
        (status === 'failed' && appLastAttemptEpochRef.current[hub.id] !== epoch)
      if (!needsRetry) continue
      const hubClient = client.forHub(hub.id)
      if (!hubClient) continue
      const fp = hubIdentityFingerprint(hub)
      // On offline-to-live recovery, always start a new generation even if an
      // older pre-offline probe is still in flight; `refreshAppHubIdentity`
      // supersedes and ignores the stale attempt.
      if (!recoveredFromOffline && appInflightFpRef.current.has(fp)) continue
      const launchToken = ++appLaunchSeqRef.current
      appLastAttemptEpochRef.current[hub.id] = epoch
      appInflightFpRef.current.set(fp, launchToken)
      void refreshAppHubIdentity(hub, hubClient).finally(() => {
        if (appInflightFpRef.current.get(fp) === launchToken) {
          appInflightFpRef.current.delete(fp)
        }
      })
    }
  }, [mode, client, hubs, connectionByHub, identityStatusByHub, authFailedHubs, pinFailedHubs])

  // Stored credentials carry a role and a name, but both are the hub's answer
  // and both can be stale, so every boot re-asks — this call is also the
  // revocation probe (a 401 signs out through the client's own hook rather
  // than waiting for the event loop). Other failures stay silent and
  // owner-only UI simply stays hidden.
  useEffect(() => {
    // Browser mode's single hub. App mode has no session-wide identity to
    // refresh: each hub answers its own whoami through `setHubIdentity`, which
    // `bootApp` and the app-mode reconnect effect above own.
    browserWhoamiSeqRef.current += 1
    browserWhoamiInflightRef.current = false
    browserWhoamiFailedRef.current = false
    browserSawOfflineRef.current = false
    browserAttemptEpochRef.current = null
    if (isTauri() || !(client instanceof HubClient)) return
    startBrowserWhoami(client, null)
    return () => {
      browserWhoamiSeqRef.current += 1
      browserWhoamiInflightRef.current = false
    }
    // Keyed on the client, not the credentials: a corrected name writes creds
    // back without replacing the client, and re-asking whoami for our own edit
    // would be a second round-trip that can only agree with the first.
  }, [client])

  // If a restored invite or owner session booted briefly offline (or recovered
  // after an offline gap), re-verify `/api/whoami` once SSE reaches `live` so
  // access gates and `voiceEnabled` always recover automatically.
  // Coordinated with `browserWhoamiSeqRef` so an older failure never cancels
  // a newer in-flight retry.
  useEffect(() => {
    if (isTauri() || !(client instanceof HubClient)) return
    if (connection === 'offline') {
      browserSawOfflineRef.current = true
      return
    }
    if (connection !== 'live') return
    const recovered = browserSawOfflineRef.current
    if (recovered) browserSawOfflineRef.current = false
    const epoch = useAppStore.getState().hubEpochByHub[''] ?? 0
    if (!recovered && !hubAccessPending && !browserWhoamiFailedRef.current) return
    if (!recovered && (browserWhoamiInflightRef.current || browserAttemptEpochRef.current === epoch)) {
      return
    }
    startBrowserWhoami(client, epoch)
  }, [client, connection, hubAccessPending])

  useEffect(() => {
    const onHash = () => {
      if (!isTauri()) {
        const incoming = takeInviteToken()
        if (incoming) {
          // If already signed in, restore the active view's hash immediately so
          // probing an invite never unmounts an open conversation or drops drafts.
          const store = useAppStore.getState()
          if (store.creds) {
            window.history.replaceState(null, '', window.location.pathname + hashForView(store.view))
          }
          setInviteEvent({ id: ++inviteSeqRef.current, value: incoming })
          return
        }
      }
      setRouteRevision((n) => n + 1)
    }
    const onPop = () => setRouteRevision((n) => n + 1)
    window.addEventListener('hashchange', onHash)
    window.addEventListener('popstate', onPop)
    return () => {
      window.removeEventListener('hashchange', onHash)
      window.removeEventListener('popstate', onPop)
    }
  }, [])

  // The hash proposes a view; the store owns it. Conversation routes wait for
  // a completed chamber index so a cold deep link is not rejected against an
  // empty pre-boot list. Once the index has loaded, Back and Forward keep
  // working through reconnects from the last known scope.
  useEffect(() => {
    if (!creds) return
    const route = viewFromHash()
    const store = useAppStore.getState()
    if (route?.name === 'conversation') {
      explicitConversationRoute.current = true
      if (!chambersLoaded) return
      if (chambers.some((c) => c.id === route.chamberId)) {
        if (
          store.view.name !== 'conversation' ||
          store.view.chamberId !== route.chamberId
        ) {
          store.navigate(route)
        }
      } else {
        store.navigate({ name: 'projects' }, { replace: true })
      }
      return
    }
    const projects = { name: 'projects' as const }
    if (inviteToken && window.location.hash === '' && store.view.name === 'projects') return
    if (store.view.name !== 'projects' || window.location.hash !== hashForView(projects)) {
      store.navigate(projects, { replace: true })
    }
  }, [creds, chambers, chambersLoaded, routeRevision])

  // A guest's link is tied to one chamber, so landing them in a list of one is
  // a step that says nothing. Once per app start, and only from the default
  // view: a guest who taps Back to the list is meant to stay there, and a
  // re-register after a reconnect must not yank them out of it. An invite that
  // covers several chambers still gets the list, because then the list means
  // something.
  const landed = useRef(false)
  useEffect(() => {
    if (landed.current || hubRole !== 'invite' || chamberCount !== 1) return
    if (explicitConversationRoute.current) return
    const store = useAppStore.getState()
    if (store.view.name !== 'projects') return
    landed.current = true
    store.navigate({ name: 'conversation', chamberId: store.chambers[0].id }, { replace: true })
  }, [hubRole, chamberCount])

  // Last line of defense against SPA-rebooting attachment clicks: whatever
  // rendered the anchor (message body, a stale bundle, future views), a click
  // on any chamber file link downloads in place instead of navigating. Bubble-phase
  // on document, so component handlers (download/lightbox in MessageBody,
  // which call preventDefault) always win first.
  useEffect(() => {
    // App mode has no session-wide `creds`; its hubs are the sign-in.
    if (!client || (mode !== 'app' && !creds)) return
    const origin = window.location.origin
    const onClick = (e: MouseEvent) => {
      if (e.defaultPrevented) return
      const anchor = (e.target as Element | null)?.closest?.('a')
      if (!anchor) return
      const raw = anchor.getAttribute('href') ?? ''
      const href = raw.startsWith(origin + '/') ? raw.slice(origin.length) : raw
      if (!HUB_FILES_RE.test(href)) return
      e.preventDefault()
      const name = filenameFromHref(href)
      // The chamber key names the hub the file lives on. Browser mode ignores
      // it (one hub); in app mode a click outside a conversation cannot name
      // one, and the router refuses rather than guessing — such links only
      // ever render inside a conversation.
      downloadUpload(
        (u) => client.fetchBlobFor(view.name === 'conversation' ? view.chamberId : '', u),
        href,
      ).catch((err) => {
        if (isUnauthorized(err)) return
        setDownloadNote({ key: 'app.downloadFailed', vars: { name } })
      })
    }
    document.addEventListener('click', onClick)
    return () => document.removeEventListener('click', onClick)
  }, [creds, client, mode, view])

  // Android hardware / edge-swipe Back navigation: unwind overlays in LIFO
  // order (Lightbox -> CallOverlay -> Sheet -> Conversation -> Projects) and
  // only minimize the app when already on the root screen.
  useEffect(() => {
    if (!isTauri()) return
    const onAndroidBack = () => {
      if (dispatchBack()) return
      const store = useAppStore.getState()
      if (store.view.name === 'conversation') {
        store.navigate({ name: 'projects' })
        return
      }
      void tauriInvoke('minimize_app').catch(() => {})
    }
    window.addEventListener('cryo:android-back', onAndroidBack)
    return () => window.removeEventListener('cryo:android-back', onAndroidBack)
  }, [])

  // In the native Tauri shell, external http(s) links (Send feedback, message
  // URLs, voice citation cards) must open in the OS browser instead of either
  // being silently ignored (macOS target="_blank") or hijacking the WebView
  // and killing live SSE/voice calls (Android).
  useEffect(() => {
    if (!isTauri()) return
    const origin = window.location.origin
    const onExternalClick = (e: MouseEvent) => {
      if (e.defaultPrevented) return
      const anchor = (e.target as Element | null)?.closest?.('a')
      if (!anchor) return
      const raw = anchor.getAttribute('href') ?? ''
      if (!/^https?:\/\//i.test(raw)) return
      const rel = raw.startsWith(origin + '/') ? raw.slice(origin.length) : raw
      if (HUB_FILES_RE.test(rel)) return
      e.preventDefault()
      void tauriInvoke('open_external_url', { url: anchor.href }).catch(() => {
        setDownloadNote({ key: 'app.openLinkFailed' })
      })
    }
    document.addEventListener('click', onExternalClick)
    return () => document.removeEventListener('click', onExternalClick)
  }, [])

  // Auto-dismiss transient download / link / call policy notices so they never stick forever.
  useEffect(() => {
    if (!downloadNote) return
    const timer = setTimeout(() => setDownloadNote(null), 6000)
    return () => clearTimeout(timer)
  }, [downloadNote])
  useEffect(() => {
    if (!callNotice) return
    const timer = setTimeout(() => setCallNotice(null), 5000)
    return () => clearTimeout(timer)
  }, [callNotice, setCallNotice])

  // Keep native Android / macOS background call monitoring in sync whenever
  // the user preference, hubs/roles, or auth/pin states change — including
  // explicitly disabling monitoring when opted out or when hubs are removed.
  useEffect(() => {
    if (!supportsNativeBgRing() || mode !== 'app') return
    const sync = () => {
      const enabled = useAppStore.getState().bgRingPref
      void syncAndroidBackgroundMonitor(enabled, hubs, roleByHub, {
        authFailedHubs,
        pinFailedHubs,
      }).catch(() => {})
    }
    sync()
    const onVis = () => {
      if (document.visibilityState === 'visible') sync()
    }
    document.addEventListener('visibilitychange', onVis)
    return () => document.removeEventListener('visibilitychange', onVis)
  }, [mode, bgRingPref, hubs, roleByHub, authFailedHubs, pinFailedHubs])

  // Reconcile browser Web Push subscription on owner startup (re-registers if
  // VAPID key rotated or a prior subscribe failed).
  useEffect(() => {
    if (isTauri() || !creds || hubRole !== 'owner' || !(client instanceof HubClient)) return
    void reconcileWebPush(client).catch(() => {})
  }, [creds, hubRole, client])

  // Bridge Service Worker notification clicks (browser/PWA) and native Android
  // notification actions / background SSE call_ring events into the store.
  const isAuthenticated = mode === 'app' ? hubs.length > 0 : Boolean(creds)

  // Warm the markdown/KaTeX chunk during idle time right after sign-in so
  // tapping a conversation renders directly in one pass without flashing
  // plain-text fallbacks and re-parsing all 100 visible messages.
  useEffect(() => {
    if (!isAuthenticated) return
    const ric = (window as unknown as {
      requestIdleCallback?: (cb: () => void, opts?: { timeout: number }) => number
      cancelIdleCallback?: (id: number) => void
    }).requestIdleCallback
    const cic = (window as unknown as { cancelIdleCallback?: (id: number) => void }).cancelIdleCallback
    if (typeof ric === 'function') {
      const id = ric(() => preloadMarkdown(), { timeout: 600 })
      return () => {
        if (typeof cic === 'function') cic(id)
      }
    }
    const timer = setTimeout(preloadMarkdown, 150)
    return () => clearTimeout(timer)
  }, [isAuthenticated])

  useEffect(() => {
    const handleCallAction = (payload: {
      id?: string
      action?: string
      hubId?: string
      chamberId?: string
      requestId?: string
    }): boolean => {
      const store = useAppStore.getState()
      // Never accept or execute notification actions while signed out.
      const authed = store.mode === 'app' ? store.hubs.length > 0 : Boolean(store.creds)
      if (!authed) return false

      const hubId = payload.hubId ?? ''
      const rawChamberId = payload.chamberId ?? ''
      if (store.mode === 'app' && hubId && !store.hubs.some((h) => h.id === hubId)) {
        // Stale action for a removed hub: discard cleanly.
        return true
      }
      const scopedChamberId =
        hubId && rawChamberId ? chamberKey(hubId, rawChamberId) : rawChamberId
      const requestId = payload.requestId ?? ''
      if (requestId) cancelAndroidCallNotification(requestId, hubId)

      if (payload.action === 'decline') {
        store.clearIncomingCall(requestId || undefined, {
          hubId: store.mode === 'app' ? hubId : '',
          chamberId: scopedChamberId || undefined,
          reason: 'declined',
        })
        if (scopedChamberId && requestId) {
          void store.client?.declineCallRequest?.(scopedChamberId, requestId).catch(() => {})
        }
        return true
      }
      if (payload.action === 'answer' && scopedChamberId) {
        // Central single-active-call policy in `startCall` refuses hijacking
        // an ongoing call and publishes `callNotice`.
        const started = store.startCall(
          scopedChamberId,
          requestId ? { callRequestId: requestId, callback: false } : undefined,
        )
        if (started) {
          store.navigate({ name: 'conversation', chamberId: scopedChamberId })
        }
        return true
      }
      if (scopedChamberId) {
        store.navigate({ name: 'conversation', chamberId: scopedChamberId })
      }
      return true
    }

    const drainAndroidActions = () => {
      if (!isAndroidTauri()) return
      void drainPendingAndroidCallActions().then((actions) => {
        for (const item of actions) {
          if (handleCallAction(item)) {
            ackAndroidCallAction(item.id)
          }
        }
      })
    }

    const drainSwActions = () => {
      if (isTauri()) return
      try {
        navigator.serviceWorker?.controller?.postMessage({ type: 'CRYO_DRAIN_PENDING_ACTIONS' })
      } catch {
        /* ignore */
      }
    }

    if (isAuthenticated) {
      drainAndroidActions()
      drainSwActions()
    }

    const onSwMessage = (event: MessageEvent) => {
      const data = event.data as {
        type?: string
        action?: string
        chamberId?: string
        requestId?: string
      } | null
      if (data?.type === 'CRYO_CALL_ACTION') {
        handleCallAction(data)
      } else if (data?.type === 'CRYO_PUSH_SUBSCRIPTION_CHANGED') {
        const s = useAppStore.getState()
        if (s.creds && s.hubRole === 'owner' && s.client instanceof HubClient) {
          void reconcileWebPush(s.client).catch(() => {})
        }
      }
    }
    const onNativePending = () => {
      drainAndroidActions()
    }
    const onNativeAction = (event: Event) => {
      const detail = (event as CustomEvent<{
        action?: string
        hubId?: string
        chamberId?: string
        requestId?: string
      }>).detail
      if (detail) handleCallAction(detail)
    }

    navigator.serviceWorker?.addEventListener?.('message', onSwMessage)
    window.addEventListener('cryo:call-action-pending', onNativePending)
    window.addEventListener('cryo:call-action', onNativeAction)

    let disposed = false
    const unlisteners: Array<() => void> = []
    if (supportsNativeBgRing()) {
      try {
        void tauriListen<Record<string, unknown>>('cryo-bg-call-ring', (ev) => {
          const raw = ev.payload
          const hubId = typeof raw.hub_id === 'string' ? raw.hub_id : ''
          const store = useAppStore.getState()
          if (hubId && !store.hubs.some((h) => h.id === hubId)) return
          const call = toIncomingCall(raw)
          if (call) {
            if (raw.native_audio === true) {
              store.setNativeRingPlaying(call.requestId, true, hubId)
            }
            store.setIncomingCall(
              {
                ...call,
                chamberId: hubId ? chamberKey(hubId, call.chamberId) : call.chamberId,
              },
              { live: true },
            )
          }
        })
          .then((unlisten) => {
            if (disposed) unlisten()
            else unlisteners.push(unlisten)
          })
          .catch(() => {})
        void tauriListen<{ request_id?: string }>('cryo-native-ring-stopped', (ev) => {
          const reqId = ev.payload?.request_id ?? ''
          useAppStore.getState().setNativeRingPlaying(reqId, false)
        })
          .then((unlisten) => {
            if (disposed) unlisten()
            else unlisteners.push(unlisten)
          })
          .catch(() => {})
        void tauriListen<{ hub_id?: string; chamber_id?: string; request_id?: string; reason?: string }>(
          'cryo-bg-call-claimed',
          (ev) => {
            const hubId = ev.payload?.hub_id ?? ''
            const rawChamber = ev.payload?.chamber_id ?? ''
            const chamberId = hubId && rawChamber ? chamberKey(hubId, rawChamber) : rawChamber
            useAppStore.getState().clearIncomingCall(ev.payload?.request_id, {
              hubId,
              chamberId: chamberId || undefined,
              reason: ev.payload?.reason,
            })
          },
        )
          .then((unlisten) => {
            if (disposed) unlisten()
            else unlisteners.push(unlisten)
          })
          .catch(() => {})
      } catch {
        /* non-tauri / test */
      }
    }

    return () => {
      disposed = true
      navigator.serviceWorker?.removeEventListener?.('message', onSwMessage)
      window.removeEventListener('cryo:call-action-pending', onNativePending)
      window.removeEventListener('cryo:call-action', onNativeAction)
      for (const un of unlisteners) un()
    }
  }, [isAuthenticated])

  useEventLoop()

  // What "signed out" means differs: browser mode has no token yet, the app
  // has no hub yet. The app's empty list only means "no hubs" once boot has
  // read the store — `mode === 'app'`. Before that it is just the store's
  // initial value, and Add Hub over it flashes onboarding at someone who has
  // hubs, for the frame it takes the boot to resolve.
  if (isTauri()) {
    if (mode !== 'app') {
      return (
        <div className="boot-screen" role="status" aria-label={t('app.loadingLabel')}>
          <Logo className="login-mark" />
          <p className="boot-label">{t('app.opening')}</p>
        </div>
      )
    }
    if (hubs.length === 0) {
      return (
        <AddHubView
          key={openedLink ?? 'empty'}
          initialLink={openedLink ?? undefined}
          onAdded={() => setOpenedLink(null)}
        />
      )
    }
  } else if (!creds) {
    return <LoginView />
  }

  // Suppress a false "Reconnecting" flash during the very first cold-start
  // fetch before `/api/chambers` has answered once.
  const showReconnecting =
    connection === 'offline' || (connection === 'connecting' && chambersLoaded)

  const roleLabelFor = (access: AccessLevel | null | undefined, role: 'owner' | 'invite') => {
    if (access === 'owner' || role === 'owner') return t('role.owner')
    if (access === 'visitor') return t('role.discuss')
    return t('role.collaborator')
  }

  function confirmSessionSwitch() {
    if (!pendingSwitch) return
    const { token, who } = pendingSwitch
    setPendingSwitch(null)
    landed.current = false
    explicitConversationRoute.current = false
    useAppStore.getState().logout()
    applyHubWhoami(token, who)
  }

  return (
    <div className={`app${activeCallChamberId && callMinimized ? ' has-mini-call' : ''}`}>
      <div className="banner-stack">
        {showReconnecting && (
          <div className="banner" role="status">{t('app.reconnecting')}</div>
        )}
        <UpdateBar />
        {downloadNote && (
          <div className="banner banner-info" role="status">
            <span>{renderUiMessage(downloadNote, locale)}</span>
            <button
              type="button"
              className="banner-dismiss"
              aria-label={t('app.dismissNotice')}
              onClick={() => setDownloadNote(null)}
            >
              ×
            </button>
          </div>
        )}
        {callNotice && (
          <div className="banner banner-info" role="status">
            <span>{translateKnownNotice(callNotice, locale)}</span>
            <button
              type="button"
              className="banner-dismiss"
              aria-label={t('app.dismissCallNotice')}
              onClick={() => setCallNotice(null)}
            >
              ×
            </button>
          </div>
        )}
        {/* A chamber pruned from under the user leaves them on the list with no
            explanation otherwise; cleared by the next navigation. */}
        {accessNotice && (
          <div className="banner banner-info" role="status">
            {translateKnownNotice(accessNotice, locale)}
          </div>
        )}
      </div>
      <ErrorBoundary>
        {activeCallChamberId && (
          <CallOverlay key={activeCallSessionId} chamberId={activeCallChamberId} />
        )}
        {view.name === 'conversation' ? (
          <ConversationView key={view.chamberId} chamberId={view.chamberId} />
        ) : (
          <ProjectsView />
        )}
        {!activeCallChamberId && incomingCall && (
          <IncomingCallOverlay key={`${incomingCall.chamberId}::${incomingCall.requestId}`} call={incomingCall} />
        )}
        {settingsOpen && <SettingsSheet />}
        {openedLink && (
          <Sheet
            title={t('addHub.sheetTitle')}
            label={t('addHub.sheetTitle')}
            onClose={() => setOpenedLink(null)}
          >
            <AddHubView
              key={openedLink}
              initialLink={openedLink}
              compact
              onAdded={() => setOpenedLink(null)}
            />
          </Sheet>
        )}
        {pendingSwitch && creds && (
          <Sheet
            title={t('switchSession.title')}
            label={t('switchSession.title')}
            onClose={() => setPendingSwitch(null)}
          >
            <div className="switch-session-sheet">
              <p className="switch-session-lead">{t('switchSession.body')}</p>
              <div className="group">
                <div className="row">
                  {t('switchSession.current')}
                  <span className="row-value">
                    {creds.name} ({roleLabelFor(hubAccess, creds.role)})
                  </span>
                </div>
                <div className="row">
                  {t('switchSession.incoming')}
                  <span className="row-value">
                    {pendingSwitch.who.name ?? 'human'} (
                    {roleLabelFor(
                      pendingSwitch.who.access ??
                        (pendingSwitch.who.role === 'owner' ? 'owner' : 'collaborator'),
                      pendingSwitch.who.role,
                    )}
                    )
                  </span>
                </div>
              </div>
              {activeCallChamberId && (
                <p className="group-hint">{t('switchSession.endsActiveCall')}</p>
              )}
              <div className="pin-actions">
                <button type="button" className="btn-primary" onClick={confirmSessionSwitch}>
                  {t('switchSession.confirm')}
                </button>
                <button
                  type="button"
                  className="btn-quiet"
                  onClick={() => setPendingSwitch(null)}
                >
                  {t('common.cancel')}
                </button>
              </div>
            </div>
          </Sheet>
        )}
      </ErrorBoundary>
    </div>
  )
}
