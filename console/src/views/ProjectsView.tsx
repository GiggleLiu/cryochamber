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

export const SETUP_GUIDE_URL =
  'https://giggleliu.github.io/cryochamber/guide/getting-started.html'

function formatCallDurationShort(secs?: number): string {
  if (!secs || secs <= 0) return ''
  const m = Math.floor(secs / 60)
  const s = secs % 60
  return m > 0 ? `${m}m ${s}s` : `${s}s`
}

function rowPreview(last: ChamberMessage | undefined): string {
  if (!last) return ''
  const snippet = previewText(last.body)
  if (last.kind === 'call_summary') {
    const dur = formatCallDurationShort(last.callMeta?.duration_secs)
    return dur ? `Call (${dur}) · ${snippet}` : `Call · ${snippet}`
  }
  if (last.kind === 'call_request') {
    const subj = last.callRequest?.subject?.trim()
    return subj ? `Call request: ${subj}` : snippet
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
export function foldedLabel(completed: number, archived: number): string {
  const parts: string[] = []
  if (completed > 0) parts.push(`${completed} completed`)
  if (archived > 0) parts.push(`${archived} archived`)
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
  const [guestAddNotice, setGuestAddNotice] = useState<string | null>(null)
  const guestAddAttemptRef = useRef(0)

  function openGuestAddHub() {
    const attempt = ++guestAddAttemptRef.current
    setGuestAddNotice(null)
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
    setGuestAddNotice(null)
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
    const preview = rowPreview(last)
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
                {pinFailed ? ' · cert changed' : unreachable ? ' · unreachable' : ''}
              </span>
            )}
            {c.hasMissedCall && (
              <span
                className="missed-call-badge"
                title="Missed call — agent tried to reach you"
                aria-label="Missed call — the agent tried to reach you"
              >
                Missed call
              </span>
            )}
          </span>
          {last && <span className="stream-meta">{listTimeLabel(messageSeconds(last))}</span>}
          {count > 0 && (
            <span className="unread-badge" aria-label={`${count} unread`}>
              {count}
            </span>
          )}
          <span className="stream-desc">{preview}</span>
          {/* Only a started chamber has a real schedule; a stopped one reports
              whatever was pending when it died. */}
          {c.running && c.nextWakeDisplay && (
            <span className="stream-wake">next wake {c.nextWakeDisplay}</span>
          )}
        </button>
        {showQuickCall && (
          <button
            type="button"
            className={`room-row-call${inCallHere ? ' is-live' : isRowMissed ? ' is-missed' : ''}`}
            aria-label={
              inCallHere
                ? `Return to call with ${c.name}${rowLabelSuffix}`
                : rowMissedTarget
                  ? `Call back ${c.name}${rowLabelSuffix}`
                  : isRowMissed
                    ? `Open ${c.name}${rowLabelSuffix} missed call`
                    : `Call ${c.name}${rowLabelSuffix}`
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
        <h1>Chambers</h1>
        <div className="topbar-actions">
          {showCreateButton && (
            <button
              className="icon-btn"
              aria-label="New chamber"
              onClick={() => {
                if (canCreate) {
                  setNewChamberInitialHubId(undefined)
                  setNewChamberOpen(true)
                } else {
                  setGuestAddNotice(null)
                  setGuestGuideOpen(true)
                }
              }}
            >
              <Plus />
            </button>
          )}
          <button className="icon-btn" aria-label="Settings" onClick={() => setSettingsOpen(true)}>
            <Gear />
          </button>
        </div>
      </header>

      <div className="projects-scroll">
        {loading && <SkeletonList />}

        {!loading && missedAttention.length > 0 && (
          <section className="hotline-attention" aria-label="Missed calls">
            {missedAttention.map((c) => {
              const hub = mode === 'app' ? hubs.find((h) => h.id === hubIdOf(c)) : undefined
              const displayName = showHubs && hub ? `${c.name} · ${hub.label}` : c.name
              const missed = resolveMissedTarget(c, messagesByChamber[c.id])
              const summary = missed?.subject?.trim() || 'Agent tried to reach you'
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
                      <strong>{displayName} tried to call</strong>
                      <span>{summary}</span>
                    </span>
                  </button>
                  <button
                    type="button"
                    className="hotline-callback-btn"
                    aria-label={
                      missed
                        ? `Call back ${c.name}${a11ySuffix}`
                        : `Open ${c.name}${a11ySuffix} missed call`
                    }
                    onClick={() => startOrCallback(c)}
                  >
                    {missed ? 'Call back' : 'Open'}
                  </button>
                  {missed && (
                    <button
                      type="button"
                      className="hotline-dismiss-btn"
                      aria-label={`Dismiss missed call from ${c.name}${a11ySuffix}`}
                      title="Dismiss"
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
                  <h2>No active chambers</h2>
                  <p>
                    {completedList.length + archivedList.length} completed or archived — turn on
                    “Show completed &amp; archived” in Settings to see them.
                  </p>
                </>
              ) : (
                <>
                  <h2>No chambers yet</h2>
                  <p>Every chamber this token can reach shows up here.</p>
                </>
              )}
            </div>
          )}

        {!loading && mode === 'app' && visible.length === 0 && (
          <div className="empty-state">
            <Inbox size={40} />
            <h2>No chambers yet</h2>
            <p>Add an admin or invite link to see its chambers here.</p>
          </div>
        )}

        {!loading && mode === 'app' && visible.length > 0 && (
          <>
            <h2 className="stream-category">Owned ({owned.length})</h2>
            {ownedActive.length > 0 ? (
              <ul className="stream-list">{ownedActive.map(card)}</ul>
            ) : (
              <p className="stream-category-empty">No active owned chambers.</p>
            )}

            {!showGroups && completedList.length + archivedList.length > 0 && (
              <button className="stream-reveal" onClick={() => setShowCompletedArchived(true)}>
                Show {foldedLabel(completedList.length, archivedList.length)}
              </button>
            )}

            {showGroups && completedList.length > 0 && (
              <details className="stream-group">
                <summary>Completed ({completedList.length})</summary>
                <ul className="stream-list">{completedList.map(card)}</ul>
              </details>
            )}

            {showGroups && archivedList.length > 0 && (
              <details className="stream-group">
                <summary>Archived ({archivedList.length})</summary>
                <ul className="stream-list">{archivedList.map(card)}</ul>
              </details>
            )}

            <h2 className="stream-category">Joined ({joined.length})</h2>
            {joined.length > 0 ? (
              <ul className="stream-list">{joined.map(card)}</ul>
            ) : (
              <p className="stream-category-empty">No joined chambers.</p>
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
            Show {foldedLabel(completedList.length, archivedList.length)}
          </button>
        )}

        {mode !== 'app' && showGroups && completedList.length > 0 && (
          <details className="stream-group">
            <summary>Completed ({completedList.length})</summary>
            <ul className="stream-list">{completedList.map(card)}</ul>
          </details>
        )}

        {mode !== 'app' && showGroups && archivedList.length > 0 && (
          <details className="stream-group">
            <summary>Archived ({archivedList.length})</summary>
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
          title="Create a chamber"
          label="How to create a chamber"
          onClose={closeGuestGuide}
        >
          <p className="group-label">Current access</p>
          <div className="group">
            <div className="guide-body">
              <p>
                {mode === 'app'
                  ? 'You joined through a chamber invite link, which only grants access to the shared chamber. Creating new chambers requires an Owner connection to a cryohub.'
                  : 'This session is signed in with a chamber invite link, which only grants access to shared chambers. Creating new chambers requires an Owner token for this hub.'}
              </p>
            </div>
          </div>

          <p className="group-label">How to connect as Owner</p>
          <div className="group">
            <div className="guide-body">
              {mode === 'app' ? (
                <ol className="guide-steps">
                  <li>
                    Copy the admin link from an owner device (Settings → Advanced → Copy admin
                    link), or get the hub address (<code>cryohub status</code>) and owner token (
                    <code>cryohub token owner</code>) on the host running <code>cryohub</code>.
                  </li>
                  <li>
                    Add that Owner hub below. Your joined chambers stay right where they are.
                  </li>
                </ol>
              ) : (
                <ol className="guide-steps">
                  <li>
                    On the host running <code>cryohub</code>, run <code>cryohub token owner</code>{' '}
                    to print the owner access token.
                  </li>
                  <li>
                    Open Settings, log out of this invite session, and sign in with your owner
                    access token.
                  </li>
                </ol>
              )}
            </div>
          </div>

          {guestAddNotice && (
            <p className="group-hint" role="status">
              {guestAddNotice}
            </p>
          )}

          <div className="sheet-action">
            {mode === 'app' ? (
              <button type="button" className="btn-primary" onClick={openGuestAddHub}>
                Add owner hub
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
                Open Settings
              </button>
            )}
          </div>

          <div className="group">
            <a
              className="row row-link"
              href={SETUP_GUIDE_URL}
              target="_blank"
              rel="noopener noreferrer"
            >
              Set up your own Cryohub
              <span className="row-value" aria-hidden="true">
                Docs ↗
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
                Open Settings
              </button>
            )}
          </div>
        </Sheet>
      )}

      {guestAddAttempt !== null && (
        <Sheet title="Add hub" label="Add hub" onClose={closeGuestAddHub}>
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
                setGuestAddNotice(null)
                setNewChamberInitialHubId(added.id)
                setNewChamberOpen(true)
              } else {
                setGuestAddNotice(
                  'That link is also an invite link. Paste an Owner link or token to create chambers.',
                )
              }
            }}
          />
        </Sheet>
      )}
    </div>
  )
}
