import { useEffect, useState } from 'react'
import { HubClient } from '../api/hubClient'
import { HubRouter } from '../api/hubRouter'
import { useAppStore } from '../store/appStore'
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

function HubSettingsSheet({
  hubId,
  onRepair,
  onForget,
  onClose,
}: {
  hubId: string
  onRepair: (mode: 'repin' | 'token', hub: HubAccount) => void
  onForget: (hub: HubAccount) => void
  onClose: () => void
}) {
  const { locale, t } = useI18n()
  const mode = useAppStore((s) => s.mode)
  const creds = useAppStore((s) => s.creds)
  const client = useAppStore((s) => s.client)
  const hubs = useAppStore((s) => s.hubs)
  const hubRole = useAppStore((s) => s.hubRole)
  const hubAccess = useAppStore((s) => s.hubAccess)
  const hubVersion = useAppStore((s) => s.hubVersion)
  const roleByHub = useAppStore((s) => s.roleByHub)
  const accessByHub = useAppStore((s) => s.accessByHub)
  const versionByHub = useAppStore((s) => s.versionByHub)
  const connectionByHub = useAppStore((s) => s.connectionByHub)
  const authFailedHubs = useAppStore((s) => s.authFailedHubs)
  const pinFailedHubs = useAppStore((s) => s.pinFailedHubs)
  const [refreshing, setRefreshing] = useState(false)
  const [refreshError, setRefreshError] = useState<UiMessage | null>(null)
  const [copyNote, setCopyNote] = useState<UiMessage | null>(null)

  const app = mode === 'app'
  const hub = app ? hubs.find((h) => h.id === hubId) : undefined
  if (app && !hub) return null
  if (!app && !creds) return null

  const title = hub ? hub.label : creds?.name || hubLabel() || t('settings.hub')
  const address = hub ? hub.url : hubLabel()
  const role = hub ? (roleByHub[hub.id] ?? hub.role) : hubRole
  const access = hub ? accessByHub[hub.id] : hubAccess
  const isOwner = role === 'owner'
  const accessLabel = isOwner
    ? t('role.owner')
    : access === 'visitor'
      ? t('role.discuss')
      : t('role.collaborator')
  const version = hub ? versionByHub[hub.id] : hubVersion
  const pinFailed = hub ? pinFailedHubs.includes(hub.id) : false
  const authFailed = hub ? authFailedHubs.includes(hub.id) : false
  const older =
    !!version && CONSOLE_VERSION !== '' && compareVersions(version, CONSOLE_VERSION) === -1
  const hubClient: HubClient | null = hub
    ? client instanceof HubRouter
      ? (client.forHub(hub.id) ?? null)
      : null
    : client instanceof HubClient
      ? client
      : null

  async function refreshChambers() {
    if (!hubClient || refreshing) return
    setRefreshing(true)
    setRefreshError(null)
    try {
      await hubClient.refreshIndex()
      const list =
        app && client instanceof HubRouter
          ? await client.listChambersFor(hubId)
          : await hubClient.listChambers()
      if (useAppStore.getState().client !== client) return
      useAppStore.getState().setChambersForHub(hubId, list)
    } catch (e) {
      if (useAppStore.getState().client !== client) return
      if (isUnauthorized(e)) return
      setRefreshError({ key: 'settings.refreshError' })
    } finally {
      setRefreshing(false)
    }
  }

  async function copyAdminLink() {
    const accessTarget = hub
      ? isOwner
        ? { url: hub.url, token: hub.token }
        : null
      : creds && isOwner
        ? { url: window.location.origin, token: creds.token }
        : null
    if (!accessTarget) return
    if (!window.confirm(t('settings.copyAdminConfirm'))) return
    try {
      await navigator.clipboard.writeText(appAccessLink(accessTarget.url, accessTarget.token))
      setCopyNote({ key: 'settings.copyAdminCopied' })
    } catch {
      setCopyNote({ key: 'settings.copyAdminFailed' })
    }
  }

  return (
    <Sheet title={title} label={title} onClose={onClose}>
      <div className="group">
        {address && (
          <div className="row">
            {t('settings.hubAddress')}
            <span className="row-value">{address}</span>
          </div>
        )}
        <div className="row">
          {t('settings.hubAccess')}
          <span className="row-value">{accessLabel}</span>
        </div>
        {version && (
          <div className="row">
            {t('settings.hubVersion')}
            <span className="row-value">{`cryohub v${version}`}</span>
          </div>
        )}
      </div>
      {pinFailed && (
        <p className="group-hint" role="alert">
          {t('settings.hubCertChanged')}
        </p>
      )}
      {authFailed && (
        <p className="group-hint" role="alert">
          {t('settings.hubAuthFailed')}
        </p>
      )}
      {hub && !pinFailed && !authFailed && connectionByHub[hub.id] === 'offline' && (
        <p className="group-hint">{t('settings.hubUnreachable')}</p>
      )}
      {hub && !pinFailed && connectionByHub[hub.id] === 'connecting' && (
        <p className="group-hint">{t('settings.hubConnecting')}</p>
      )}
      {older && <p className="group-hint">{t('settings.hubOlder')}</p>}

      {isOwner && (
        <>
          <div className="group group-spaced">
            <button type="button" className="row" onClick={refreshChambers} disabled={refreshing}>
              {t('settings.refreshChambers')}
              <span className="row-value" aria-hidden="true">
                {refreshing ? t('settings.refreshing') : t('settings.rescan')}
              </span>
            </button>
            <button type="button" className="row" onClick={copyAdminLink}>
              {t('settings.copyAdminLink')}
              <span className="row-value">{t('settings.fullAccess')}</span>
            </button>
          </div>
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

      {hub && (
        <div className="group group-spaced">
          {pinFailed && (
            <button
              type="button"
              className="row"
              aria-label={t('settings.repinAria', { label: hub.label })}
              onClick={() => onRepair('repin', hub)}
            >
              {t('settings.repin')}
            </button>
          )}
          {!pinFailed && (
            <button
              type="button"
              className="row"
              aria-label={t('settings.updateTokenAria', { label: hub.label })}
              onClick={() => onRepair('token', hub)}
            >
              {t('settings.updateToken')}
            </button>
          )}
          <button
            type="button"
            className="row row-danger"
            aria-label={t('settings.removeAria', { label: hub.label })}
            onClick={() => onForget(hub)}
          >
            {t('common.remove')}
          </button>
        </div>
      )}
    </Sheet>
  )
}

/**
 * Hub-wide settings: account / hub list (click any hub to open its own
 * settings sheet), appearance, chamber folding, background call notifications,
 * and sign-out. Everything chamber-specific lives in its top status sheet.
 */
export function SettingsSheet() {
  const { locale, t, setLanguage } = useI18n()
  const languagePref = useLanguagePref()
  const mode = useAppStore((s) => s.mode)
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
  const logout = useAppStore((s) => s.logout)
  const [theme, setTheme] = useState<Theme>(readTheme)
  const [bgRingEnabled, setBgRingEnabled] = useState(false)
  const [bgRingBusy, setBgRingBusy] = useState(false)
  const [bgRingNote, setBgRingNote] = useState<UiMessage | null>(null)
  const [androidNeedsSettings, setAndroidNeedsSettings] = useState(false)
  const [selectedHubId, setSelectedHubId] = useState<string | null>(null)
  const [addingHub, setAddingHub] = useState(false)
  const [repairHub, setRepairHub] = useState<{
    mode: 'repin' | 'token'
    hub: HubAccount
  } | null>(null)
  const [confirmLogout, setConfirmLogout] = useState(false)

  const app = mode === 'app'
  const isOwner = app
    ? hubs.some((h) => (roleByHub[h.id] ?? h.role) === 'owner')
    : hubRole === 'owner'
  const browserHubClient = !app && client instanceof HubClient ? client : null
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
  }, [app, bgRingPref, isOwner, showCallsSection])

  // App mode's sign-in is its hub list, not a credential.
  if (!creds && !app) return null

  function chooseTheme(next: Theme) {
    applyTheme(next)
    setTheme(next)
  }

  /** Forgetting a hub throws away conversations, watermarks and unsent
   * messages that only exist on this device, so it asks first. */
  function forgetHub(hub: HubAccount) {
    const ok = window.confirm(t('settings.forgetConfirm', { label: hub.label }))
    if (!ok) return
    if (selectedHubId === hub.id) setSelectedHubId(null)
    void removeHub(hub.id)
  }

  const accessLabel =
    hubRole === 'owner'
      ? t('role.owner')
      : hubAccess === 'visitor'
        ? t('role.discuss')
        : t('role.collaborator')

  const webPushSupport = !app ? getWebPushSupport() : 'ready'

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
        if (!browserHubClient) return
        if (next) {
          await enableWebPush(browserHubClient)
          setBgRingEnabled(true)
          setBgRingNote({ key: 'settings.webPushEnabled' })
        } else {
          await disableWebPush(browserHubClient)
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
      } else if (browserHubClient) {
        const res = await browserHubClient.testPush()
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
          <button
            type="button"
            className="row row-nav account-row"
            onClick={() => setSelectedHubId('')}
          >
            <span className="account-main">
              <strong className="account-name">{creds.name}</strong>
              <span className="account-sub">{hubLabel()}</span>
            </span>
            <span className="account-pill">{accessLabel}</span>
            <span className="row-chevron" aria-hidden="true">
              ›
            </span>
          </button>
        </div>
      )}

      {/* The app's own sign-in: click any remembered hub to inspect its
          details, refresh chambers, copy an admin link, repair, or remove it. */}
      {app && (
        <>
          <p className="group-label">{t('settings.hubs')}</p>
          <div className="group">
            {hubs.map((h) => {
              const version = versionByHub[h.id]
              const pinFailed = pinFailedHubs.includes(h.id)
              const authFailed = authFailedHubs.includes(h.id)
              const hubRoleLabel =
                (roleByHub[h.id] ?? h.role) === 'owner'
                  ? t('role.owner')
                  : accessByHub[h.id] === 'visitor'
                    ? t('role.discuss')
                    : t('role.collaborator')
              const older =
                !!version &&
                CONSOLE_VERSION !== '' &&
                compareVersions(version, CONSOLE_VERSION) === -1
              return (
                <button
                  type="button"
                  className="row row-nav hub-row"
                  key={h.id}
                  onClick={() => setSelectedHubId(h.id)}
                >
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
                  <span className="row-chevron" aria-hidden="true">
                    ›
                  </span>
                </button>
              )
            })}
            <button type="button" className="row" onClick={() => setAddingHub(true)}>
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
      </div>

      {isOwner && (
        <>
          <p className="group-label">{t('settings.chambers')}</p>
          <div className="group">
            <label className="row">
              {t('settings.showCompletedArchived')}
              <input
                type="checkbox"
                className="switch"
                checked={showCompletedArchived}
                onChange={(e) => setShowCompletedArchived(e.target.checked)}
              />
            </label>
          </div>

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

      {selectedHubId !== null && (
        <HubSettingsSheet
          hubId={selectedHubId}
          onRepair={(repairKind, hub) => {
            setSelectedHubId(null)
            setRepairHub({ mode: repairKind, hub })
          }}
          onForget={forgetHub}
          onClose={() => setSelectedHubId(null)}
        />
      )}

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
            initialTrust={repairHub.hub.trust}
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
