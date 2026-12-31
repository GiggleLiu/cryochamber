import { useEffect, useLayoutEffect, useRef, useState } from 'react'
import { HubRouter } from '../api/hubRouter'
import { AgentSelect } from '../components/AgentSelect'
import { parseWorkerAgents } from '../api/agents'
import type { WorkerAgentInfo } from '../api/types'
import { useAppStore } from '../store/appStore'
import { useOwnerHub } from '../hooks/useOwnerHub'
import type { HubAccount } from '../store/hubs'
import { isUnauthorized } from '../api/types'
import { compareVersions } from '../lib/format'
import { applyTheme, readTheme, type Theme } from '../lib/theme'
import {
  renderUiMessage,
  useI18n,
  useLanguagePref,
  type LanguagePref,
  type MessageKey,
  type UiMessage,
} from '../lib/i18n'
import { Sheet } from '../components/Sheet'
import { AddHubView } from './AddHubView'
import { appAccessLink } from '../lib/appBoot'
import { isAndroidTauri, isMacosTauri, supportsNativeBgRing } from '../lib/env'
import { normalizeHubUrl } from '../lib/hubKeys'
import {
  formatVoiceAgentOptionLabel,
  pickSuitedVoiceAgent,
  preferredClientLanguages,
} from '../lib/voiceAgent'
import {
  disableWebPush,
  enableWebPush,
  getActiveWebPushSubscription,
  getWebPushSupport,
} from '../lib/webPush'
import {
  getAndroidBackgroundMonitorStatus,
  openAndroidNotificationSettings,
  syncAndroidBackgroundMonitor,
  testAndroidRingNotification,
} from '../lib/androidBgRing'

const THEMES: Array<{ value: Theme; labelKey: MessageKey }> = [
  { value: '', labelKey: 'settings.theme.system' },
  { value: 'light', labelKey: 'settings.theme.light' },
  { value: 'dark', labelKey: 'settings.theme.dark' },
]

const LANGUAGES: Array<{ value: LanguagePref; labelKey?: MessageKey; literal?: string }> = [
  { value: '', labelKey: 'settings.language.auto' },
  { value: 'en', literal: 'English' },
  { value: 'zh', literal: '中文' },
]

/** This bundle's own version, baked in at build time from the crate the
 * console ships inside. Empty when the build could not read it, which every
 * reader below treats as "unknown" rather than as a version. */
const CONSOLE_VERSION = import.meta.env.VITE_CONSOLE_VERSION

const FEEDBACK_ISSUES_URL = 'https://github.com/GiggleLiu/cryochamber/issues/new'

/** Build a GitHub new-issue URL prefilled with safe surface/version context.
 * Never includes hub origins, tokens, user identities, or chamber names. */
export function feedbackUrl(opts: {
  app: boolean
  consoleVersion?: string
  hubVersion?: string | null
}): string {
  const surface = opts.app
    ? `Cryochamber app${opts.consoleVersion ? ` v${opts.consoleVersion}` : ''}`
    : `cryohub web${opts.hubVersion ? ` v${opts.hubVersion}` : ''}`
  const body = ['<!-- Describe your bug report or suggestion below -->', '', '', '---', `Surface: ${surface}`].join('\n')
  const params = new URLSearchParams({ body })
  return `${FEEDBACK_ISSUES_URL}?${params.toString()}`
}

/** Where this session is signed in. The console is served by the hub it talks
 * to, so the origin is both the truth and what an operator can actually read. */
export function hubLabel(): string {
  return typeof window === 'undefined' ? '' : window.location.origin
}

/**
 * Hub-wide settings: what this token is, how the app looks, and controls that
 * affect the host rather than any one chamber. Everything chamber-specific
 * lives in its controls sheet instead.
 *
 * Owner and guest get the same sheet, in the same shell, in the same order —
 * the guest's simply has no Chambers section, because those controls act on
 * host state only an owner may change.
 *
 * App mode adds a Hubs section and turns the owner section per-hub: the app
 * holds N hubs and can own some of them, so "the hub" is a choice rather than
 * the page's origin.
 */
export function SettingsSheet() {
  const { locale, t, setLanguage } = useI18n()
  const languagePref = useLanguagePref()
  // Which hub the owner rows act on, and the choice that steers it — shared
  // with the New Chamber sheet, which asks the same question of the same hubs.
  const { app, ownedHubs, ownerHubId, ownerHub, isOwner, chooseHub } = useOwnerHub()
  const creds = useAppStore((s) => s.creds)
  const hubRole = useAppStore((s) => s.hubRole)
  const hubAccess = useAppStore((s) => s.hubAccess)
  const hubVersion = useAppStore((s) => s.hubVersion)
  const client = useAppStore((s) => s.client)
  const hubs = useAppStore((s) => s.hubs)
  const roleByHub = useAppStore((s) => s.roleByHub)
  const accessByHub = useAppStore((s) => s.accessByHub)
  const versionByHub = useAppStore((s) => s.versionByHub)
  const connectionByHub = useAppStore((s) => s.connectionByHub)
  const authFailedHubs = useAppStore((s) => s.authFailedHubs)
  const pinFailedHubs = useAppStore((s) => s.pinFailedHubs)
  const bgRingPref = useAppStore((s) => s.bgRingPref)
  const setBgRingPref = useAppStore((s) => s.setBgRingPref)
  const removeHub = useAppStore((s) => s.removeHub)
  const showCompletedArchived = useAppStore((s) => s.showCompletedArchived)
  const setShowCompletedArchived = useAppStore((s) => s.setShowCompletedArchived)
  const setSettingsOpen = useAppStore((s) => s.setSettingsOpen)
  const voiceAgents = useAppStore((s) => s.voiceAgents)
  const voiceAgentsByHub = useAppStore((s) => s.voiceAgentsByHub)
  const workerAgentsStore = useAppStore((s) =>
    ownerHubId !== '' ? s.workerAgentsByHub[ownerHubId] : s.workerAgents,
  )
  const setWorkerAgents = useAppStore((s) => s.setWorkerAgents)
  const voiceAgentPrefByHub = useAppStore((s) => s.voiceAgentPrefByHub)
  const setVoiceAgentPref = useAppStore((s) => s.setVoiceAgentPref)
  const logout = useAppStore((s) => s.logout)
  const [theme, setTheme] = useState<Theme>(readTheme)
  const [refreshing, setRefreshing] = useState(false)
  const [refreshError, setRefreshError] = useState<UiMessage | null>(null)
  const [defaultAgent, setDefaultAgent] = useState('')
  const [loadedWorkerAgents, setLoadedWorkerAgents] = useState<WorkerAgentInfo[] | null>(null)
  const [workerCatalogError, setWorkerCatalogError] = useState<string | null>(null)
  const [agentBusy, setAgentBusy] = useState(false)
  const [agentError, setAgentError] = useState<UiMessage | null>(null)
  const [copyNote, setCopyNote] = useState<UiMessage | null>(null)
  const [bgRingEnabled, setBgRingEnabled] = useState(false)
  const [bgRingBusy, setBgRingBusy] = useState(false)
  const [bgRingNote, setBgRingNote] = useState<UiMessage | null>(null)
  const [androidNeedsSettings, setAndroidNeedsSettings] = useState(false)
  const [addingHub, setAddingHub] = useState(false)
  const [repairHub, setRepairHub] = useState<{
    mode: 'repin' | 'token'
    hub: HubAccount
  } | null>(null)
  const [confirmLogout, setConfirmLogout] = useState(false)

  // Which hub the owner rows point at *now*, for a request that resolves after
  // the operator has already switched to another one.
  const selectedRef = useRef(ownerHubId)
  useLayoutEffect(() => {
    selectedRef.current = ownerHubId
  })

  useEffect(() => {
    if (!ownerHub || !isOwner) return
    // Whatever the last hub answered is not this hub's answer: the field goes
    // blank until this one speaks, rather than showing another host's runner —
    // and the last hub's load failure is not this hub's failure either.
    setDefaultAgent('')
    setLoadedWorkerAgents(null)
    setWorkerCatalogError(null)
    setAgentError(null)
    let cancelled = false
    void ownerHub.hostConfig().then(
      (config) => {
        if (cancelled || useAppStore.getState().client !== client) return
        setDefaultAgent(typeof config.default_agent === 'string' ? config.default_agent : '')
        const catalogErr =
          typeof config.worker_agents_error === 'string' && config.worker_agents_error.trim()
            ? config.worker_agents_error.trim()
            : null
        setWorkerCatalogError(catalogErr)
        if (catalogErr) {
          setLoadedWorkerAgents([])
          setWorkerAgents([], ownerHubId)
          return
        }
        const parsed = parseWorkerAgents(config.worker_agents)
        if (parsed.length > 0) {
          setLoadedWorkerAgents(parsed)
          setWorkerAgents(parsed, ownerHubId)
        }
      },
      (error) => {
        if (cancelled || useAppStore.getState().client !== client || isUnauthorized(error)) return
        setAgentError({ key: 'settings.agentLoadError' })
      },
    )
    return () => {
      cancelled = true
    }
  }, [ownerHub, ownerHubId, isOwner, client, setWorkerAgents])

  const showCallsSection = !app || supportsNativeBgRing()

  useEffect(() => {
    if (!isOwner || !showCallsSection) return
    let cancelled = false
    if (app) {
      if (!bgRingPref) {
        setBgRingEnabled(false)
        setAndroidNeedsSettings(false)
        return
      }
      void getAndroidBackgroundMonitorStatus()
        .then((status) => {
          if (cancelled) return
          setBgRingEnabled(status.active)
          if (isAndroidTauri()) {
            setAndroidNeedsSettings(
              !status.notificationsEnabled ||
                !status.callChannelEnabled ||
                !status.fullScreenAllowed,
            )
            if (!status.notificationsEnabled) {
              setBgRingNote({ key: 'settings.androidNotifDisabled' })
            } else if (!status.callChannelEnabled) {
              setBgRingNote({ key: 'settings.androidChannelDisabled' })
            } else if (!status.fullScreenAllowed) {
              setBgRingNote({ key: 'settings.androidFullscreenDisabled' })
            }
          } else {
            setAndroidNeedsSettings(false)
          }
        })
        .catch(() => {
          if (!cancelled) setBgRingEnabled(false)
        })
      return () => {
        cancelled = true
      }
    }
    void getActiveWebPushSubscription().then((sub) => {
      if (!cancelled) setBgRingEnabled(sub !== null)
    })
    return () => {
      cancelled = true
    }
  }, [app, bgRingPref, isOwner, ownerHubId, showCallsSection])

  // App mode's sign-in is its hub list, not a credential.
  if (!creds && !app) return null

  function chooseTheme(next: Theme) {
    applyTheme(next)
    setTheme(next)
  }

  /** A completion that lands after a logout — or after the hub list changed —
   * belongs to a session that no longer exists: applying it would install the
   * previous owner's chamber list under the new account, and a late 401 would
   * sign the new session out. Both modes ask the same question of the store's
   * own client, which is the router in app mode and the hub in browser mode;
   * app mode also drops an answer about a hub the owner rows have left behind.
   * Browser mode's one hub is `''` on both sides, so it asks only the first. */
  function stale(hubId: string): boolean {
    return useAppStore.getState().client !== client || selectedRef.current !== hubId
  }

  async function refreshChambers() {
    const hubId = ownerHubId
    if (!ownerHub || refreshing) return
    setRefreshing(true)
    setRefreshError(null)
    try {
      await ownerHub.refreshIndex()
      // The hub also emits `index`, but re-reading here means the list is
      // already correct when the sheet closes rather than a beat later.
      // In app mode the read goes through the router, which stamps the hub on
      // every row it returns; browser mode's rows are the hub's own ids.
      const list =
        app && client instanceof HubRouter
          ? await client.listChambersFor(hubId)
          : await ownerHub.listChambers()
      if (stale(hubId)) return
      // Only this hub's rows are replaced — `''` in browser mode, which is the
      // whole list there.
      useAppStore.getState().setChambersForHub(hubId, list)
    } catch (e) {
      if (stale(hubId)) return
      if (isUnauthorized(e)) return
      setRefreshError({ key: 'settings.refreshError' })
    } finally {
      setRefreshing(false)
    }
  }

  /** The dropdown saves on change, and the field shows the chosen runner
   * straight away: a select that snapped back while the request was in flight
   * would read as the hub having refused it. A real refusal restores the value
   * the hub still holds, next to the reason it gave. */
  async function chooseDefaultAgent(next: string) {
    const hub = ownerHub
    const hubId = ownerHubId
    const previous = defaultAgent
    if (!hub || agentBusy || !next.trim() || next === previous) return
    setDefaultAgent(next)
    setAgentBusy(true)
    setAgentError(null)
    try {
      const config = await hub.updateHostConfig(next)
      if (stale(hubId)) return
      setDefaultAgent(config.default_agent)
      const parsed = parseWorkerAgents(config.worker_agents)
      if (parsed.length > 0) {
        setLoadedWorkerAgents(parsed)
        setWorkerAgents(parsed, hubId)
      }
    } catch (error) {
      if (stale(hubId)) return
      setDefaultAgent(previous)
      if (isUnauthorized(error)) return
      setAgentError(
        error instanceof Error ? { raw: error.message } : { key: 'settings.agentSaveError' },
      )
    } finally {
      setAgentBusy(false)
    }
  }

  /** Forgetting a hub throws away conversations, watermarks and unsent
   * messages that only exist on this device, so it asks first. */
  function forgetHub(hub: HubAccount) {
    const ok = window.confirm(t('settings.forgetConfirm', { label: hub.label }))
    if (!ok) return
    void removeHub(hub.id)
  }

  async function copyAdminLink() {
    const access = app
      ? ownedHubs.find((hub) => hub.id === ownerHubId)
      : creds && hubRole === 'owner'
        ? { url: window.location.origin, token: creds.token }
        : null
    if (!access) return
    if (!window.confirm(t('settings.copyAdminConfirm'))) {
      return
    }
    try {
      await navigator.clipboard.writeText(appAccessLink(access.url, access.token))
      setCopyNote({ key: 'settings.copyAdminCopied' })
    } catch {
      setCopyNote({ key: 'settings.copyAdminFailed' })
    }
  }

  const accessLabel =
    hubRole === 'owner'
      ? t('role.owner')
      : hubAccess === 'visitor'
        ? t('role.discuss')
        : t('role.collaborator')

  const webPushSupport = !app ? getWebPushSupport() : 'ready'
  const preferredLangs = preferredClientLanguages(languagePref)
  const multiVoiceHubs = app
    ? hubs
        .filter((h) => (voiceAgentsByHub[h.id]?.length ?? 0) > 1)
        .map((h) => ({ id: h.id, label: h.label, agents: voiceAgentsByHub[h.id] ?? [] }))
    : voiceAgents.length > 1
      ? [{ id: '', label: '', agents: voiceAgents }]
      : []

  async function toggleBackgroundRing(next: boolean) {
    if (bgRingBusy) return
    setBgRingBusy(true)
    setBgRingNote(null)
    try {
      if (app) {
        if (!supportsNativeBgRing()) {
          setBgRingNote({ key: 'settings.bgRingUnsupported' })
          return
        }
        const result = await syncAndroidBackgroundMonitor(next, hubs, roleByHub, {
          requestPermission: next,
          authFailedHubs,
          pinFailedHubs,
        })
        const active = next && result.active
        setBgRingPref(active)
        setBgRingEnabled(active)
        setAndroidNeedsSettings(
          isAndroidTauri() &&
            next &&
            (!result.notificationsEnabled ||
              !result.callChannelEnabled ||
              !result.fullScreenAllowed),
        )
        if (result.warning) {
          setBgRingNote({ raw: result.warning })
        } else {
          setBgRingNote(
            active
              ? isMacosTauri()
                ? { key: 'settings.bgRingActiveMac' }
                : { key: 'settings.bgRingActiveAndroid' }
              : { key: 'settings.bgRingDisabled' },
          )
        }
      } else {
        if (!ownerHub) return
        if (next) {
          await enableWebPush(ownerHub)
          setBgRingEnabled(true)
          setBgRingNote({ key: 'settings.webPushEnabled' })
        } else {
          await disableWebPush(ownerHub)
          setBgRingEnabled(false)
          setBgRingNote({ key: 'settings.webPushDisabled' })
        }
      }
    } catch (err) {
      if (app) setBgRingPref(false)
      setBgRingEnabled(false)
      setBgRingNote(err instanceof Error ? { raw: err.message } : { key: 'settings.bgRingError' })
    } finally {
      setBgRingBusy(false)
    }
  }

  async function sendTestRing() {
    if (bgRingBusy) return
    setBgRingBusy(true)
    setBgRingNote(null)
    try {
      if (app) {
        await testAndroidRingNotification()
        setBgRingNote({ key: 'settings.testRingNative' })
      } else if (ownerHub) {
        const res = await ownerHub.testPush()
        if (res.delivered > 0 || res.webhook_sent) {
          setBgRingNote({ key: 'settings.testRingSent' })
        } else {
          setBgRingNote({ key: 'settings.testRingNone' })
        }
      }
    } catch (err) {
      setBgRingNote(err instanceof Error ? { raw: err.message } : { key: 'settings.testRingError' })
    } finally {
      setBgRingBusy(false)
    }
  }

  return (
    <Sheet title={t('settings.title')} label={t('settings.title')} onClose={() => setSettingsOpen(false)}>
      {creds && (
        <div className="group">
          <div className="row account-row">
            <div className="account-main">
              <strong className="account-name">{creds.name}</strong>
              <span className="account-sub">{hubLabel()}</span>
            </div>
            <span className="account-pill">{accessLabel}</span>
          </div>
        </div>
      )}

      {/* The app's own sign-in: every hub it remembers, what that hub calls
          this token, and whether the hub is answering at all. */}
      {app && (
        <>
          <p className="group-label">{t('settings.hubs')}</p>
          <div className="group">
            {hubs.map((h) => {
              const version = versionByHub[h.id]
              const pinFailed = pinFailedHubs.includes(h.id)
              const authFailed = authFailedHubs.includes(h.id)
              const hubRoleLabel =
                roleByHub[h.id] === 'owner'
                  ? t('role.owner')
                  : accessByHub[h.id] === 'visitor'
                    ? t('role.discuss')
                    : t('role.collaborator')
              const older =
                !!version &&
                CONSOLE_VERSION !== '' &&
                compareVersions(version, CONSOLE_VERSION) === -1
              return (
                <div className="row hub-row" key={h.id}>
                  <span className="hub-main">
                    <span className="hub-name">{h.label}</span>
                    <span className="hub-meta">{h.url}</span>
                    <span className="hub-meta">
                      {hubRoleLabel}
                      {version ? ` · cryohub v${version}` : ''}
                    </span>
                    {pinFailed && (
                      <span className="hub-note hub-note-danger">
                        {t('settings.hubCertChanged')}
                      </span>
                    )}
                    {!pinFailed && !authFailed && connectionByHub[h.id] === 'offline' && (
                      <span className="hub-note">{t('settings.hubUnreachable')}</span>
                    )}
                    {!pinFailed && connectionByHub[h.id] === 'connecting' && (
                      <span className="hub-note">{t('settings.hubConnecting')}</span>
                    )}
                    {authFailed && (
                      <span className="hub-note hub-note-danger">
                        {t('settings.hubAuthFailed')}
                      </span>
                    )}
                    {older && (
                      <span className="hub-note">{t('settings.hubOlder')}</span>
                    )}
                  </span>
                  <span className="hub-actions">
                    {pinFailed && (
                      <button
                        className="row-action"
                        aria-label={t('settings.repinAria', { label: h.label })}
                        onClick={() => setRepairHub({ mode: 'repin', hub: h })}
                      >
                        {t('settings.repin')}
                      </button>
                    )}
                    {authFailed && (
                      <button
                        className="row-action"
                        aria-label={t('settings.updateTokenAria', { label: h.label })}
                        onClick={() => setRepairHub({ mode: 'token', hub: h })}
                      >
                        {t('settings.updateToken')}
                      </button>
                    )}
                    <button
                      className="row-action row-action-danger"
                      aria-label={t('settings.removeAria', { label: h.label })}
                      onClick={() => forgetHub(h)}
                    >
                      {t('common.remove')}
                    </button>
                  </span>
                </div>
              )
            })}
            <button className="row" onClick={() => setAddingHub(true)}>
              {t('settings.addHub')}
            </button>
          </div>
        </>
      )}

      <p className="group-label">{t('settings.appearance')}</p>
      <div className="group">
        <div className="row">
          {t('settings.theme')}
          <div className="segmented" role="radiogroup" aria-label={t('settings.theme')}>
            {THEMES.map((opt) => (
              <label key={opt.value || 'system'} className={`segment${theme === opt.value ? ' is-on' : ''}`}>
                <input
                  type="radio"
                  name="theme"
                  checked={theme === opt.value}
                  onChange={() => chooseTheme(opt.value)}
                />
                {t(opt.labelKey)}
              </label>
            ))}
          </div>
        </div>
        <div className="row">
          {t('settings.language')}
          <div className="segmented" role="radiogroup" aria-label={t('settings.language')}>
            {LANGUAGES.map((opt) => (
              <label
                key={opt.value || 'auto'}
                className={`segment${languagePref === opt.value ? ' is-on' : ''}`}
              >
                <input
                  type="radio"
                  name="language"
                  checked={languagePref === opt.value}
                  onChange={() => setLanguage(opt.value)}
                />
                {opt.literal ?? t(opt.labelKey!)}
              </label>
            ))}
          </div>
        </div>
        {multiVoiceHubs.map((entry) => {
          const savedPref = voiceAgentPrefByHub[entry.id] ?? ''
          const effectiveValue = entry.agents.some((a) => a.id === savedPref) ? savedPref : ''
          const autoPicked = pickSuitedVoiceAgent(entry.agents, preferredLangs)
          const rowLabel =
            multiVoiceHubs.length > 1 && entry.label
              ? t('settings.voiceAgentForHub', { label: entry.label })
              : t('settings.voiceAgent')
          return (
            <label className="row" key={`voice-agent-${entry.id || 'browser'}`}>
              {rowLabel}
              <select
                className="row-input is-select"
                aria-label={rowLabel}
                value={effectiveValue}
                onChange={(e) => setVoiceAgentPref(entry.id, e.target.value)}
              >
                <option value="">
                  {autoPicked
                    ? t('voice.agentAutoOption', { name: autoPicked.name })
                    : t('voice.agentAuto')}
                </option>
                {entry.agents.map((agent) => (
                  <option key={agent.id} value={agent.id}>
                    {formatVoiceAgentOptionLabel(agent)}
                  </option>
                ))}
              </select>
            </label>
          )
        })}
      </div>

      {isOwner && (
        <>
          <p className="group-label">{t('settings.chambers')}</p>
          <div className="group">
            {ownedHubs.length > 1 && (
              <label className="row">
                {t('settings.hub')}
                <select
                  className="row-input is-select"
                  aria-label={t('settings.hub')}
                  value={ownerHubId}
                  onChange={(e) => chooseHub(e.target.value)}
                >
                  {ownedHubs.map((h) => (
                    <option key={h.id} value={h.id}>
                      {h.label}
                    </option>
                  ))}
                </select>
              </label>
            )}
            <AgentSelect
              label={t('settings.defaultAgent')}
              value={defaultAgent}
              agents={workerCatalogError ? [] : (loadedWorkerAgents ?? workerAgentsStore)}
              disabled={agentBusy}
              onChange={chooseDefaultAgent}
            />
          </div>
          {agentError ? (
            <p className="group-hint" role="alert">
              {renderUiMessage(agentError, locale)}
            </p>
          ) : workerCatalogError ? (
            <p className="group-hint" role="alert">
              {workerCatalogError}
            </p>
          ) : null}

          {showCallsSection && (
            <>
              <p className="group-label">{t('settings.calls')}</p>
              <div className="group">
                <label className="row">
                  {t('settings.bgRing')}
                  <input
                    type="checkbox"
                    className="switch"
                    checked={bgRingEnabled}
                    disabled={bgRingBusy || (!app && webPushSupport === 'unsupported')}
                    onChange={(e) => void toggleBackgroundRing(e.target.checked)}
                  />
                </label>
                {bgRingEnabled && (
                  <button className="row" onClick={() => void sendTestRing()} disabled={bgRingBusy}>
                    {t('settings.sendTestRing')}
                    <span className="row-value" aria-hidden="true">
                      {t('settings.testBadge')}
                    </span>
                  </button>
                )}
                {isAndroidTauri() && androidNeedsSettings && (
                  <button
                    className="row"
                    onClick={() => void openAndroidNotificationSettings().catch(() => {})}
                  >
                    {t('settings.openAndroidSettings')}
                    <span className="row-value" aria-hidden="true">
                      {t('settings.systemBadge')}
                    </span>
                  </button>
                )}
              </div>
              {!app && webPushSupport === 'ios-needs-pwa' && !bgRingNote && (
                <p className="group-hint">{t('settings.iosPwaHint')}</p>
              )}
              {!app && webPushSupport === 'denied' && !bgRingNote && (
                <p className="group-hint" role="alert">
                  {t('settings.notificationsBlocked')}
                </p>
              )}
              {bgRingNote && (
                <p className="group-hint" role="status">
                  {renderUiMessage(bgRingNote, locale)}
                </p>
              )}
            </>
          )}

          <details className="group group-spaced settings-disclosure">
            <summary className="row">{t('settings.advanced')}</summary>
            <label className="row">
              {t('settings.showCompletedArchived')}
              <input
                type="checkbox"
                className="switch"
                checked={showCompletedArchived}
                onChange={(e) => setShowCompletedArchived(e.target.checked)}
              />
            </label>
            <button className="row" onClick={refreshChambers} disabled={refreshing}>
              {t('settings.refreshChambers')}
              <span className="row-value" aria-hidden="true">
                {refreshing ? t('settings.refreshing') : t('settings.rescan')}
              </span>
            </button>
            <button className="row" onClick={copyAdminLink}>
              {t('settings.copyAdminLink')}
              <span className="row-value">{t('settings.fullAccess')}</span>
            </button>
          </details>
          {refreshError && (
            <p className="group-hint" role="alert">
              {renderUiMessage(refreshError, locale)}
            </p>
          )}
          {copyNote && (
            <p className="group-hint" role="status">
              {renderUiMessage(copyNote, locale)}
            </p>
          )}
        </>
      )}

      <div className="group group-spaced">
        <a
          className="row row-link"
          href={feedbackUrl({ app, consoleVersion: CONSOLE_VERSION, hubVersion })}
          target="_blank"
          rel="noopener noreferrer"
        >
          {t('settings.sendFeedback')}
          <span className="row-value" aria-hidden="true">
            GitHub ↗
          </span>
        </a>
      </div>

      {creds && (
        <div className="group group-spaced">
          {confirmLogout ? (
            <div className="row confirm-row">
              <span className="confirm-question">{t('settings.logoutConfirm')}</span>
              <button className="row-action" onClick={() => setConfirmLogout(false)}>
                {t('common.cancel')}
              </button>
              <button className="row-action row-action-danger" onClick={() => logout()}>
                {t('settings.confirmLogout')}
              </button>
            </div>
          ) : (
            <button className="row row-danger" onClick={() => setConfirmLogout(true)}>
              {t('settings.logout')}
            </button>
          )}
        </div>
      )}

      {/* Browser mode reports the hub's version, not the console's: one hub
          serves this page, and a stale bundle would report a number nobody can
          act on. The app is served by nobody, so it reports itself — each
          hub's version is on its own row above. */}
      <p className="app-version">
        {app
          ? CONSOLE_VERSION
            ? `Agent Console v${CONSOLE_VERSION}`
            : 'Agent Console'
          : hubVersion
            ? `cryohub v${hubVersion}`
            : 'cryohub'}
      </p>

      {addingHub && (
        <Sheet
          title={t('addHub.sheetTitle')}
          label={t('addHub.sheetTitle')}
          onClose={() => setAddingHub(false)}
        >
          <AddHubView compact onAdded={() => setAddingHub(false)} />
        </Sheet>
      )}

      {repairHub && (
        <Sheet
          title={
            repairHub.mode === 'repin'
              ? t('settings.repinSheetTitle', { label: repairHub.hub.label })
              : t('settings.updateTokenSheetTitle', { label: repairHub.hub.label })
          }
          label={
            repairHub.mode === 'repin'
              ? t('settings.repinSheetLabel')
              : t('settings.updateTokenSheetLabel')
          }
          onClose={() => setRepairHub(null)}
        >
          <AddHubView
            key={`${repairHub.mode}:${repairHub.hub.id}`}
            compact
            repairMode={repairHub.mode}
            initialUrl={repairHub.hub.url}
            initialToken={repairHub.mode === 'repin' ? repairHub.hub.token : ''}
            initialLabel={repairHub.hub.label}
            onAdded={(added) => {
              const previous = repairHub.hub
              const repairKind = repairHub.mode
              setRepairHub(null)
              // When rotating to a new token on the same hub, remove the stale
              // revoked account ONLY when the confirmed replacement has the exact
              // same normalized origin and a distinct account ID.
              if (
                repairKind === 'token' &&
                added.id !== previous.id &&
                normalizeHubUrl(added.url) === normalizeHubUrl(previous.url)
              ) {
                void removeHub(previous.id)
              }
            }}
          />
        </Sheet>
      )}
    </Sheet>
  )
}
