import { useRef, useState } from 'react'
import type { Chamber, ChamberMessage } from '../api/types'
import {
  hubIdOf,
  isOwnerFor,
  isVoiceCallable,
  unreadCount,
  useAppStore,
} from '../store/appStore'
import { useOwnerHub } from '../hooks/useOwnerHub'
import { Gear, Inbox, Phone, Plus } from '../components/Icon'
import { initial, listTimeLabel, messageSeconds, previewText, tileColor } from '../lib/format'
import { splitChamberKey } from '../lib/hubKeys'
import { AddHubView } from './AddHubView'
import { NewChamberSheet } from './NewChamberSheet'
import { Sheet } from '../components/Sheet'
import { StatusDot } from '../components/StatusDot'
import { getLocale, t as tr, useI18n, type Locale } from '../lib/i18n'

export const SETUP_GUIDE_URL =
  'https://giggleliu.github.io/cryochamber/guide/getting-started.html'

export function setupGuideUrl(locale: Locale = getLocale()): string {
  return locale === 'zh'
    ? 'https://giggleliu.github.io/cryochamber/zh/guide/getting-started.html'
    : SETUP_GUIDE_URL
}

function formatCallDurationShort(secs?: number): string {
  if (!secs || secs <= 0) return ''
  const m = Math.floor(secs / 60)
  const s = secs % 60
  return m > 0 ? `${m}m ${s}s` : `${s}s`
}

function rowPreview(last: ChamberMessage | undefined, locale: Locale): string {
  if (!last) return ''
  const snippet = previewText(last.body, locale)
  if (last.kind === 'call_summary') {
    const dur = formatCallDurationShort(last.callMeta?.duration_secs)
    return dur
      ? tr('projects.callPreviewWithDuration', { dur, snippet }, locale)
      : tr('projects.callPreview', { snippet }, locale)
  }
  if (last.kind === 'call_request') {
    const subj = last.callRequest?.subject?.trim()
    return subj ? tr('projects.callRequestPreview', { subject: subj }, locale) : snippet
  }
  return snippet
}

function resolveMissedTarget(
  c: Chamber,
  msgs: ChamberMessage[] | undefined,
): { requestId: string; subject: string } | null {
  if (c.latestMissedCall?.requestId) {
    return { requestId: c.latestMissedCall.requestId, subject: c.latestMissedCall.subject }
  }
  if (!msgs) return null
  for (let i = msgs.length - 1; i >= 0; i -= 1) {
    const cr = msgs[i].callRequest
    if (cr && (cr.status === 'missed' || cr.status === 'declined')) {
      return { requestId: cr.request_id, subject: cr.subject }
    }
  }
  return null
}

/** How the folded chambers are counted on the reveal row. Naming both kinds
 * only when both exist keeps the row from claiming an archive that is empty. */
export function foldedLabel(
  completed: number,
  archived: number,
  locale: Locale = getLocale(),
): string {
  const parts: string[] = []
  if (completed > 0) parts.push(tr('projects.completedCount', { count: completed }, locale))
  if (archived > 0) parts.push(tr('projects.archivedCount', { count: archived }, locale))
  return parts.join(' · ')
}

/** One hub can be saved through several scoped links. If their scopes overlap,
 * show the chamber once; admin access wins because it carries the controls the
 * joined copy cannot offer. */
export function dedupeChambers(
  chambers: Chamber[],
  hubs: Array<{ id: string; url: string }>,
  roleByHub: Record<string, 'owner' | 'invite'>,
): Chamber[] {
  const byHub = new Map(hubs.map((h) => [h.id, h]))
  const visible = new Map<string, Chamber>()
  for (const chamber of chambers) {
    const { hubId, chamberId } = splitChamberKey(chamber.id)
    const hub = byHub.get(hubId)
    const key = hub ? `${hub.url}\n${chamberId}` : chamber.id
    const previous = visible.get(key)
    const previousHubId = previous ? splitChamberKey(previous.id).hubId : ''
    if (!previous || (roleByHub[hubId] === 'owner' && roleByHub[previousHubId] !== 'owner')) {
      visible.set(key, chamber)
    }
  }
  return [...visible.values()]
}

function SkeletonList() {
  return (
    <div className="stream-list" aria-hidden="true">
      {[0, 1, 2, 3].map((i) => (
        <div className="skeleton-row" key={i}>
          <div className="skeleton skeleton-tile" />
          <div className="skeleton-lines">
            <div className="skeleton" />
            <div className="skeleton" />
          </div>
        </div>
      ))}
    </div>
  )
}

export function ProjectsView() {
  const { locale, t } = useI18n()
  const chambers = useAppStore((s) => s.chambers)
  // Selected once, at the top: `unreadCount` is derived per row inside `card`,
  // because a selector returning a fresh map would re-render on every store
  // write whether or not any count actually moved.
  const messagesByChamber = useAppStore((s) => s.messagesByChamber)
  const lastReadByChamber = useAppStore((s) => s.lastReadByChamber)
  const selfName = useAppStore((s) => s.selfName)
  const selfNameByHub = useAppStore((s) => s.selfNameByHub)
  const connection = useAppStore((s) => s.connection)
  const mode = useAppStore((s) => s.mode)
  const hubs = useAppStore((s) => s.hubs)
  const connectionByHub = useAppStore((s) => s.connectionByHub)
  const authFailedHubs = useAppStore((s) => s.authFailedHubs)
  const pinFailedHubs = useAppStore((s) => s.pinFailedHubs)
  const navigate = useAppStore((s) => s.navigate)
  const setSettingsOpen = useAppStore((s) => s.setSettingsOpen)
  // Per row, never per session: a token can own one hub and be a guest on the
  // next, so the fold is asked of the hub each chamber lives on. A session-wide
  // `useIsOwner()` answers false for every app-mode row (no `hubRole`), which
  // folded nothing while Settings still offered the switch.
  const hubRole = useAppStore((s) => s.hubRole)
  const roleByHub = useAppStore((s) => s.roleByHub)
  const voiceEnabled = useAppStore((s) => s.voiceEnabled)
  const voiceEnabledByHub = useAppStore((s) => s.voiceEnabledByHub)
  const activeCallChamberId = useAppStore((s) => s.activeCallChamberId)
  const setCallMinimized = useAppStore((s) => s.setCallMinimized)
  const startCall = useAppStore((s) => s.startCall)
  const client = useAppStore((s) => s.client)
  const updateChamberStatus = useAppStore((s) => s.updateChamberStatus)
  const ownerFor = (c: Chamber) => isOwnerFor({ hubRole, roleByHub }, c.id)
  const callableFor = (c: Chamber) =>
    isVoiceCallable(
      {
        mode,
        connection,
        connectionByHub,
        authFailedHubs,
        pinFailedHubs,
        voiceEnabled,
        voiceEnabledByHub,
      },
      c.id,
    )
  // Creating a chamber is a hub-level act: owning *any* hub opens the creation
  // form directly. When the session only holds guest invite link(s), keep the
  // `+` button visible so tapping it explains why and guides the user straight
  // to connecting an Owner hub/token instead of leaving them guessing.
  const canCreate = useOwnerHub().isOwner
  const isGuestOnly =
    !canCreate &&
    (mode === 'app'
      ? hubs.some((h) => roleByHub[h.id] === 'invite')
      : hubRole === 'invite')
  const showCreateButton = canCreate || isGuestOnly
  const [newChamberOpen, setNewChamberOpen] = useState(false)
  const [newChamberInitialHubId, setNewChamberInitialHubId] = useState<string | undefined>(undefined)
  const [guestGuideOpen, setGuestGuideOpen] = useState(false)
  const [guestAddAttempt, setGuestAddAttempt] = useState<number | null>(null)
  const [guestAddCommitting, setGuestAddCommitting] = useState(false)
  const [guestAddNotice, setGuestAddNotice] = useState<boolean>(false)
  const guestAddAttemptRef = useRef(0)

  function openGuestAddHub() {
    const attempt = ++guestAddAttemptRef.current
    setGuestAddNotice(false)
    setGuestAddCommitting(false)
    setGuestAddAttempt(attempt)
  }

  function closeGuestAddHub() {
    if (guestAddCommitting) return
    guestAddAttemptRef.current += 1
    setGuestAddAttempt(null)
  }

  function closeGuestGuide() {
    if (guestAddCommitting) return
    guestAddAttemptRef.current += 1
    setGuestGuideOpen(false)
    setGuestAddAttempt(null)
    setGuestAddNotice(false)
  }
  const showCompletedArchived = useAppStore((s) => s.showCompletedArchived)
  const setShowCompletedArchived = useAppStore((s) => s.setShowCompletedArchived)
  // Every chamber this token can reach. The Completed/Archived fold below is
  // the only filing there is — a second, per-project hide switch used to live
  // in Settings and could leave a guest staring at an empty list.
  const visible = mode === 'app' ? dedupeChambers(chambers, hubs, roleByHub) : chambers
  // The folds are an owner's filing system, never a filter on anyone else's
  // list: a guest scoped to a finished chamber still sees it as a plain row,
  // so their whole list can never disappear behind a preference they cannot
  // reach. Archived wins over completed: the operator put it away on purpose,
  // and one chamber must never appear in two groups.
  const owned = visible.filter(ownerFor)
  const joined = visible.filter((c) => !ownerFor(c))
  const archivedList = owned.filter((c) => c.archived)
  const completedList = owned.filter((c) => !c.archived && c.completed)
  const ownedActive = owned.filter((c) => !c.archived && !c.completed)
  const active = visible.filter((c) => !ownerFor(c) || (!c.archived && !c.completed))
  // The lists are already empty for anything this token does not own, so the
  // switch is the only remaining question.
  const showGroups = showCompletedArchived
  // Nothing to show yet *and* still connecting means the first register is in
  // flight — show the shape of the list rather than an empty state that would
  // be contradicted a moment later. Once offline, the empty state plus the
  // reconnecting banner is the honest report.
  const loading = chambers.length === 0 && connection === 'connecting'
  // Which hub a row lives on only means something once the app holds more than
  // one: a chip that says the same word on every row is noise, and browser mode
  // never has a second hub to name.
  const showHubs = mode === 'app' && hubs.length > 1

  // Surface missed agent calls right at the top of the home screen as a 1-tap
  // attention strip so you never have to hunt through the list to call back.
  const missedAttention = active.filter((c) => c.hasMissedCall && ownerFor(c) && callableFor(c))

  function startOrCallback(c: Chamber) {
    if (activeCallChamberId === c.id) {
      setCallMinimized(false)
      return
    }
    if (c.hasMissedCall && ownerFor(c)) {
      const missed = resolveMissedTarget(c, messagesByChamber[c.id])
      if (missed) {
        startCall(c.id, { callRequestId: missed.requestId, callback: true })
        return
      }
      // Authoritative request metadata not loaded yet (e.g. older hub on cold
      // cache): open the chamber so history loads instead of silently placing
      // an unrelated ordinary call without the agent's call-request brief.
      navigate({ name: 'conversation', chamberId: c.id })
      return
    }
    startCall(c.id)
  }

  function dismissMissed(c: Chamber, requestId: string) {
    updateChamberStatus([{ ...c, hasMissedCall: false, latestMissedCall: null }])
    void client?.dismissCallRequest?.(c.id, requestId).catch(() => {})
  }

  function card(c: Chamber) {
    // `hubIdOf`, never `c.hubId`: a row hydrated from the cache carries its hub
    // in its key alone. Resolve the hub in app mode regardless of whether
    // multiple hubs are configured so single-hub mode still surfaces cert pin
    // failures and suppresses Quick Call.
    const hub = mode === 'app' ? hubs.find((h) => h.id === hubIdOf(c)) : undefined
    // Only a hub we have actually failed to reach is unreachable. "Connecting"
    // is a call still in flight, and saying it is down would be a verdict the
    // app has not got yet.
    const pinFailed = hub ? pinFailedHubs.includes(hub.id) : false
    const unreachable = hub ? !pinFailed && connectionByHub[hub.id] === 'offline' : false
    const count = unreadCount(
      { messagesByChamber, lastReadByChamber, selfName, selfNameByHub },
      c.id,
    )
    const last = messagesByChamber[c.id]?.at(-1)
    const preview = rowPreview(last, locale)
    const inCallHere = activeCallChamberId === c.id
    const showQuickCall = inCallHere || callableFor(c)
    const rowLabelSuffix = showHubs && hub ? ` (${hub.label})` : ''
    const rowMissedTarget =
      c.hasMissedCall && ownerFor(c) ? resolveMissedTarget(c, messagesByChamber[c.id]) : null
    const isRowMissed = Boolean(c.hasMissedCall && ownerFor(c))
    return (
      <li key={c.id} className="stream-row">
        <button
          className="stream-card"
          onClick={() => navigate({ name: 'conversation', chamberId: c.id })}
        >
          <span className="stream-tile" style={{ background: tileColor(c.name) }}>
            {initial(c.name)}
          </span>
          <span className="stream-head">
            {/* Liveness reads before the name, the same way it does in the
                conversation header — the glance that used to need the controls
                sheet. */}
            <StatusDot running={c.running} agentRunning={c.agentRunning} />
            <span className="stream-name">{c.name}</span>
            {/* Which hub, and — when that hub is down — that everything on this
                row is the last thing it said rather than the current state. */}
            {hub && (showHubs || unreachable || pinFailed) && (
              <span className={`hub-chip${unreachable || pinFailed ? ' is-unreachable' : ''}`}>
                {hub.label}
                {pinFailed ? t('projects.certChanged') : unreachable ? t('projects.unreachable') : ''}
              </span>
            )}
            {c.hasMissedCall && (
              <span
                className="missed-call-badge"
                title={t('projects.missedBadgeTitle')}
                aria-label={t('projects.missedBadgeAria')}
              >
                {t('projects.missedBadge')}
              </span>
            )}
          </span>
          {last && <span className="stream-meta">{listTimeLabel(messageSeconds(last), undefined, locale)}</span>}
          {count > 0 && (
            <span className="unread-badge" aria-label={t('projects.unread', { count })}>
              {count}
            </span>
          )}
          <span className="stream-desc">{preview}</span>
          {/* Only a started chamber has a real schedule; a stopped one reports
              whatever was pending when it died. */}
          {c.running && c.nextWakeDisplay && (
            <span className="stream-wake">{t('projects.nextWake', { when: c.nextWakeDisplay })}</span>
          )}
        </button>
        {showQuickCall && (
          <button
            type="button"
            className={`room-row-call${inCallHere ? ' is-live' : isRowMissed ? ' is-missed' : ''}`}
            aria-label={
              inCallHere
                ? t('projects.quickCallReturn', { name: c.name, suffix: rowLabelSuffix })
                : rowMissedTarget
                  ? t('projects.quickCallBack', { name: c.name, suffix: rowLabelSuffix })
                  : isRowMissed
                    ? t('projects.quickCallMissed', { name: c.name, suffix: rowLabelSuffix })
                    : t('projects.quickCall', { name: c.name, suffix: rowLabelSuffix })
            }
            onClick={() => startOrCallback(c)}
          >
            <Phone size={18} />
          </button>
        )}
      </li>
    )
  }

  return (
    <div className="projects">
      <header className="topbar">
        <h1>{t('projects.title')}</h1>
        <div className="topbar-actions">
          {showCreateButton && (
            <button
              className="icon-btn"
              aria-label={t('projects.newChamber')}
              onClick={() => {
                if (canCreate) {
                  setNewChamberInitialHubId(undefined)
                  setNewChamberOpen(true)
                } else {
                  setGuestAddNotice(false)
                  setGuestGuideOpen(true)
                }
              }}
            >
              <Plus />
            </button>
          )}
          <button className="icon-btn" aria-label={t('projects.settings')} onClick={() => setSettingsOpen(true)}>
            <Gear />
          </button>
        </div>
      </header>

      <div className="projects-scroll">
        {loading && <SkeletonList />}

        {!loading && missedAttention.length > 0 && (
          <section className="hotline-attention" aria-label={t('projects.missedCallsLabel')}>
            {missedAttention.map((c) => {
              const hub = mode === 'app' ? hubs.find((h) => h.id === hubIdOf(c)) : undefined
              const displayName = showHubs && hub ? `${c.name} · ${hub.label}` : c.name
              const missed = resolveMissedTarget(c, messagesByChamber[c.id])
              const summary = missed?.subject?.trim() || t('projects.agentTriedToReach')
              const a11ySuffix = showHubs && hub ? ` (${hub.label})` : ''
              return (
                <div key={c.id} className="hotline-card">
                  <button
                    type="button"
                    className="hotline-card-main"
                    onClick={() => navigate({ name: 'conversation', chamberId: c.id })}
                  >
                    <span className="hotline-card-icon" aria-hidden="true">
                      <Phone size={16} />
                    </span>
                    <span className="hotline-card-text">
                      <strong>{t('projects.triedToCall', { name: displayName })}</strong>
                      <span>{summary}</span>
                    </span>
                  </button>
                  <button
                    type="button"
                    className="hotline-callback-btn"
                    aria-label={
                      missed
                        ? t('projects.quickCallBack', { name: c.name, suffix: a11ySuffix })
                        : t('projects.quickCallMissed', { name: c.name, suffix: a11ySuffix })
                    }
                    onClick={() => startOrCallback(c)}
                  >
                    {missed ? t('projects.callBack') : t('common.open')}
                  </button>
                  {missed && (
                    <button
                      type="button"
                      className="hotline-dismiss-btn"
                      aria-label={t('projects.dismissMissedAria', {
                        name: c.name,
                        suffix: a11ySuffix,
                      })}
                      title={t('common.dismiss')}
                      onClick={() => dismissMissed(c, missed.requestId)}
                    >
                      ×
                    </button>
                  )}
                </div>
              )
            })}
          </section>
        )}

        {!loading && mode !== 'app' &&
          active.length === 0 &&
          (!showGroups || completedList.length + archivedList.length === 0) && (
            <div className="empty-state">
              <Inbox size={40} />
              {/* An owner whose chambers are all completed/archived with the
                  toggle off has projects — the empty state must say where. */}
              {!showGroups && completedList.length + archivedList.length > 0 ? (
                <>
                  <h2>{t('projects.noActiveTitle')}</h2>
                  <p>
                    {t('projects.noActiveBody', {
                      count: completedList.length + archivedList.length,
                    })}
                  </p>
                </>
              ) : (
                <>
                  <h2>{t('projects.emptyTitle')}</h2>
                  <p>{t('projects.emptyBrowser')}</p>
                </>
              )}
            </div>
          )}

        {!loading && mode === 'app' && visible.length === 0 && (
          <div className="empty-state">
            <Inbox size={40} />
            <h2>{t('projects.emptyTitle')}</h2>
            <p>{t('projects.emptyApp')}</p>
          </div>
        )}

        {!loading && mode === 'app' && visible.length > 0 && (
          <>
            <h2 className="stream-category">{t('projects.owned', { count: owned.length })}</h2>
            {ownedActive.length > 0 ? (
              <ul className="stream-list">{ownedActive.map(card)}</ul>
            ) : (
              <p className="stream-category-empty">{t('projects.noActiveOwned')}</p>
            )}

            {!showGroups && completedList.length + archivedList.length > 0 && (
              <button className="stream-reveal" onClick={() => setShowCompletedArchived(true)}>
                {t('projects.showFolded', {
                  label: foldedLabel(completedList.length, archivedList.length, locale),
                })}
              </button>
            )}

            {showGroups && completedList.length > 0 && (
              <details className="stream-group">
                <summary>{t('projects.completedGroup', { count: completedList.length })}</summary>
                <ul className="stream-list">{completedList.map(card)}</ul>
              </details>
            )}

            {showGroups && archivedList.length > 0 && (
              <details className="stream-group">
                <summary>{t('projects.archivedGroup', { count: archivedList.length })}</summary>
                <ul className="stream-list">{archivedList.map(card)}</ul>
              </details>
            )}

            <h2 className="stream-category">{t('projects.joined', { count: joined.length })}</h2>
            {joined.length > 0 ? (
              <ul className="stream-list">{joined.map(card)}</ul>
            ) : (
              <p className="stream-category-empty">{t('projects.noJoined')}</p>
            )}
          </>
        )}

        {mode !== 'app' && active.length > 0 && <ul className="stream-list">{active.map(card)}</ul>}

        {/* With the toggle off, completed and archived chambers vanish from the
            list. Saying how many are folded away — and offering the one tap
            that unfolds them — is the difference between a filter and a
            chamber that looks lost. The empty state covers the case where
            there is no active list to sit under. */}
        {mode !== 'app' && !showGroups && active.length > 0 && completedList.length + archivedList.length > 0 && (
          <button className="stream-reveal" onClick={() => setShowCompletedArchived(true)}>
            {t('projects.showFolded', {
              label: foldedLabel(completedList.length, archivedList.length, locale),
            })}
          </button>
        )}

        {mode !== 'app' && showGroups && completedList.length > 0 && (
          <details className="stream-group">
            <summary>{t('projects.completedGroup', { count: completedList.length })}</summary>
            <ul className="stream-list">{completedList.map(card)}</ul>
          </details>
        )}

        {mode !== 'app' && showGroups && archivedList.length > 0 && (
          <details className="stream-group">
            <summary>{t('projects.archivedGroup', { count: archivedList.length })}</summary>
            <ul className="stream-list">{archivedList.map(card)}</ul>
          </details>
        )}
      </div>

      {newChamberOpen && canCreate && (
        <NewChamberSheet
          initialHubId={newChamberInitialHubId}
          onClose={() => {
            setNewChamberOpen(false)
            setNewChamberInitialHubId(undefined)
          }}
        />
      )}

      {guestGuideOpen && !canCreate && (
        <Sheet
          title={t('guestGuide.title')}
          label={t('guestGuide.label')}
          onClose={closeGuestGuide}
        >
          <p className="group-label">{t('guestGuide.currentAccess')}</p>
          <div className="group">
            <div className="guide-body">
              <p>{mode === 'app' ? t('guestGuide.descApp') : t('guestGuide.descBrowser')}</p>
            </div>
          </div>

          <p className="group-label">{t('guestGuide.howToConnect')}</p>
          <div className="group">
            <div className="guide-body">
              {mode === 'app' ? (
                <ol className="guide-steps">
                  <li>
                    {t('guestGuide.appStep1BeforeHub')} <code>cryohub</code>
                    {t('guestGuide.appStep1BeforeStatus')}
                    <code>cryohub status</code>
                    {t('guestGuide.appStep1Between')}
                    <code>cryohub token owner</code>
                    {t('guestGuide.appStep1AfterToken')}
                  </li>
                  <li>{t('guestGuide.appStep2')}</li>
                </ol>
              ) : (
                <ol className="guide-steps">
                  <li>
                    {t('guestGuide.browserStep1Before')} <code>cryohub</code>
                    {t('guestGuide.browserStep1Between')} <code>cryohub token owner</code>{' '}
                    {t('guestGuide.browserStep1After')}
                  </li>
                  <li>{t('guestGuide.browserStep2')}</li>
                </ol>
              )}
            </div>
          </div>

          {guestAddNotice && (
            <p className="group-hint" role="status">
              {t('guestGuide.stillInviteNotice')}
            </p>
          )}

          <div className="sheet-action">
            {mode === 'app' ? (
              <button type="button" className="btn-primary" onClick={openGuestAddHub}>
                {t('guestGuide.addOwnerHub')}
              </button>
            ) : (
              <button
                type="button"
                className="btn-primary"
                onClick={() => {
                  closeGuestGuide()
                  setSettingsOpen(true)
                }}
              >
                {t('guestGuide.openSettings')}
              </button>
            )}
          </div>

          <div className="group">
            <a
              className="row row-link"
              href={setupGuideUrl(locale)}
              target="_blank"
              rel="noopener noreferrer"
            >
              {t('guestGuide.setupOwn')}
              <span className="row-value" aria-hidden="true">
                {t('guestGuide.docsBadge')}
              </span>
            </a>
            {mode === 'app' && (
              <button
                type="button"
                className="row"
                onClick={() => {
                  closeGuestGuide()
                  setSettingsOpen(true)
                }}
              >
                {t('guestGuide.openSettings')}
              </button>
            )}
          </div>
        </Sheet>
      )}

      {guestAddAttempt !== null && (
        <Sheet
          title={t('addHub.sheetTitle')}
          label={t('addHub.sheetTitle')}
          onClose={closeGuestAddHub}
        >
          <AddHubView
            key={guestAddAttempt}
            compact
            onCommittingChange={setGuestAddCommitting}
            onAdded={(added) => {
              // Ignore late completions from a dismissed or superseded Add Hub sheet.
              if (guestAddAttemptRef.current !== guestAddAttempt) return
              guestAddAttemptRef.current += 1
              setGuestAddCommitting(false)
              setGuestAddAttempt(null)
              if (added.role === 'owner') {
                setGuestGuideOpen(false)
                setGuestAddNotice(false)
                setNewChamberInitialHubId(added.id)
                setNewChamberOpen(true)
              } else {
                setGuestAddNotice(true)
              }
            }}
          />
        </Sheet>
      )}
    </div>
  )
}
