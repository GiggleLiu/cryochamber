import { useCallback, useEffect, useRef, useState } from 'react'
import { hubIdOf, useAppStore } from './store/appStore'
import { loadCredentials } from './store/auth'
import { purgeLegacyStorage } from './store/cache'
import { useEventLoop } from './hooks/useEventLoop'
import { useWhoamiSync } from './hooks/useWhoamiSync'
import { useNativeCallBridge } from './hooks/useNativeCallBridge'
import { useAndroidShareTarget } from './hooks/useAndroidShareTarget'
import {
  applyHubWhoami,
  INVALID_INVITE_REASON,
  MALFORMED_INVITE_REASON,
  roleLabelKey,
} from './lib/hubSignIn'
import { downloadUpload, filenameFromHref, HUB_FILES_RE } from './lib/download'
import { isUnauthorized } from './api/types'
import { HubClient, type WhoAmI } from './api/hubClient'
import { isTauri } from './lib/env'
import { appRuntime, bootApp, parseInviteLink } from './lib/appBoot'
import { dispatchBack } from './lib/backStack'
import { initial, tileColor } from './lib/format'
import { tauriInvoke, tauriListen } from './lib/tauri'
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
  const view = useAppStore((s) => s.view)
  const connection = useAppStore((s) => s.connection)
  const settingsOpen = useAppStore((s) => s.settingsOpen)
  const hubRole = useAppStore((s) => s.hubRole)
  const hubAccess = useAppStore((s) => s.hubAccess)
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
    const initialInvite = takeInviteToken()
    return initialInvite ? { id: 1, value: initialInvite } : null
  })
  const inviteSeqRef = useRef(1)
  const switchProbeSeqRef = useRef(0)
  const [pendingSwitch, setPendingSwitch] = useState<{ token: string; who: WhoAmI } | null>(null)
  const [downloadNote, setDownloadNote] = useState<UiMessage | null>(null)
  const [openedLink, setOpenedLink] = useState<string | null>(null)
  const [routeRevision, setRouteRevision] = useState(0)
  const explicitConversationRoute = useRef(viewFromHash()?.name === 'conversation')
  const chamberCount = chambers.length
  const inviteToken = inviteEvent?.value ?? null
  const isAuthenticated = mode === 'app' ? hubs.length > 0 : Boolean(creds)

  const reportNotice = useCallback((msg: UiMessage) => setDownloadNote(msg), [])

  useWhoamiSync()
  useNativeCallBridge(isAuthenticated)
  const share = useAndroidShareTarget({
    isAuthenticated,
    chambersLoaded,
    onNotice: reportNotice,
  })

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
    purgeLegacyStorage()
    if (!useAppStore.getState().creds) {
      const saved = loadCredentials()
      if (saved) useAppStore.getState().setCreds(saved)
    }
  }, [])

  // Exchange `#invite=` tokens on sign-out, or probe safely and prompt before
  // switching when already signed in under a different token.
  useEffect(() => {
    if (isTauri() || !inviteEvent) return
    const exchangeSeq = ++switchProbeSeqRef.current
    const currentCreds = useAppStore.getState().creds
    const startingToken = currentCreds?.token ?? null
    const stillCurrent = () =>
      switchProbeSeqRef.current === exchangeSeq &&
      (useAppStore.getState().creds?.token ?? null) === startingToken

    if (inviteEvent.value === MALFORMED_INVITE) {
      if (!currentCreds) {
        useAppStore.getState().logout(MALFORMED_INVITE_REASON)
      } else {
        setPendingSwitch(null)
        setDownloadNote({ key: 'notice.malformedInvite' })
      }
      return
    }
    if (currentCreds && inviteEvent.value === currentCreds.token) {
      setPendingSwitch(null)
      return
    }
    const incomingToken = inviteEvent.value
    void new HubClient({ token: incomingToken })
      .whoami()
      .then((who) => {
        if (!stillCurrent()) return
        if (!currentCreds) {
          applyHubWhoami(incomingToken, who)
        } else if (useAppStore.getState().creds?.token !== incomingToken) {
          setPendingSwitch({ token: incomingToken, who })
        }
      })
      .catch(() => {
        if (!stillCurrent()) return
        if (!currentCreds) useAppStore.getState().logout(INVALID_INVITE_REASON)
        else setDownloadNote({ key: 'notice.invalidInvite' })
      })
  }, [inviteEvent])

  useEffect(() => {
    const onHash = () => {
      if (!isTauri()) {
        const incoming = takeInviteToken()
        if (incoming) {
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

  useEffect(() => {
    if (!creds) return
    const route = viewFromHash()
    const store = useAppStore.getState()
    if (route?.name === 'conversation') {
      explicitConversationRoute.current = true
      if (!chambersLoaded) return
      if (chambers.some((c) => c.id === route.chamberId)) {
        if (store.view.name !== 'conversation' || store.view.chamberId !== route.chamberId) {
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

  const landed = useRef(false)
  useEffect(() => {
    if (landed.current || hubRole !== 'invite' || chamberCount !== 1) return
    if (explicitConversationRoute.current) return
    const store = useAppStore.getState()
    if (store.view.name !== 'projects') return
    landed.current = true
    store.navigate({ name: 'conversation', chamberId: store.chambers[0].id }, { replace: true })
  }, [hubRole, chamberCount])

  useEffect(() => {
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

  useEffect(() => {
    if (!isAuthenticated) return
    const ric = (
      window as unknown as {
        requestIdleCallback?: (cb: () => void, opts?: { timeout: number }) => number
        cancelIdleCallback?: (id: number) => void
      }
    ).requestIdleCallback
    const cic = (window as unknown as { cancelIdleCallback?: (id: number) => void })
      .cancelIdleCallback
    if (typeof ric === 'function') {
      const id = ric(() => preloadMarkdown(), { timeout: 600 })
      return () => {
        if (typeof cic === 'function') cic(id)
      }
    }
    const timer = setTimeout(preloadMarkdown, 150)
    return () => clearTimeout(timer)
  }, [isAuthenticated])

  useEventLoop()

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

  const showReconnecting =
    connection === 'offline' || (connection === 'connecting' && chambersLoaded)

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
          <div className="banner" role="status">
            {t('app.reconnecting')}
          </div>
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
          <ConversationView
            key={view.chamberId}
            chamberId={view.chamberId}
            pendingShare={share.pendingShare}
            onConsumeShare={share.consumeShare}
          />
        ) : (
          <ProjectsView />
        )}
        {!activeCallChamberId && incomingCall && (
          <IncomingCallOverlay
            key={`${incomingCall.chamberId}::${incomingCall.requestId}`}
            call={incomingCall}
          />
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
        {share.pickerBatch && (
          <Sheet
            title={t('share.pickChamberTitle')}
            label={t('share.pickChamberTitle')}
            onClose={share.cancelPicker}
          >
            <p className="group-hint">
              {share.pickerBusy ? t('share.preparing') : t('share.pickChamberHint')}
            </p>
            <div className="group">
              {share.pickerTargets.map((c) => {
                const hub = mode === 'app' ? hubs.find((h) => h.id === hubIdOf(c)) : undefined
                return (
                  <button
                    key={c.id}
                    type="button"
                    className="row"
                    disabled={share.pickerBusy}
                    onClick={() => share.chooseChamber(c.id)}
                  >
                    <span className="stream-head">
                      <span className="stream-tile" style={{ background: tileColor(c.name) }}>
                        {initial(c.name)}
                      </span>
                      <span className="stream-name">{c.name}</span>
                      {hub && hubs.length > 1 && <span className="hub-chip">{hub.label}</span>}
                    </span>
                    <span className="row-chevron" aria-hidden="true">
                      ›
                    </span>
                  </button>
                )
              })}
            </div>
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
                    {creds.name} ({t(roleLabelKey(creds.role, hubAccess))})
                  </span>
                </div>
                <div className="row">
                  {t('switchSession.incoming')}
                  <span className="row-value">
                    {pendingSwitch.who.name ?? 'human'} (
                    {t(roleLabelKey(pendingSwitch.who.role, pendingSwitch.who.access))})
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
