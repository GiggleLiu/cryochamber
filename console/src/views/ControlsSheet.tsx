import { useCallback, useEffect, useRef, useState } from 'react'
import type { ChamberStatus, LifecycleAction } from '../api/hubClient'
import { useAppStore } from '../store/appStore'
import { subscribeChamberEvents } from '../store/chamberEvents'
import { ApiError, isUnauthorized } from '../api/types'
import { Sheet } from '../components/Sheet'
import { AlertCircle } from '../components/Icon'
import { TodosTab } from './controls/TodosTab'
import { HtmlTab } from './controls/HtmlTab'
import { PlanTab } from './controls/PlanTab'
import { SettingsTab } from './controls/SettingsTab'
import { LogTab } from './controls/LogTab'

const WORKSPACE_TABS = ['Plan', 'Notes', 'Todos', 'Log'] as const
export type WorkspaceTab = (typeof WORKSPACE_TABS)[number]
export type ControlsSection = 'Workspace' | 'Settings'

/** What the hub said, when it said nothing: the panel's status words. */
const FALLBACK_MESSAGE: Record<LifecycleAction, string> = {
  start: 'started',
  stop: 'stopped',
  restart: 'restarted',
  reset: 'reset',
  archive: 'archived',
  unarchive: 'unarchived',
  delete: 'deleted',
}

export function statePillLabel(
  status: ChamberStatus,
  archived: boolean,
): 'Working' | 'Asleep' | 'Stopped' | 'Archived' {
  // Archived is a state the operator chose explicitly, so it wins over whatever
  // the runtime is still reporting while it winds down.
  if (archived) return 'Archived'
  if (status.agent_running) return 'Working'
  if (status.running) return 'Asleep'
  return 'Stopped'
}

/**
 * Everything the control panel can do to one chamber, in the conversation the
 * operator is already looking at.
 *
 * State comes from `GET /status` only — never optimistically from the button
 * that was pressed: a lifecycle action that half-succeeded must not leave the
 * UI claiming otherwise, so every action ends in a refetch.
 */
export function ControlsSheet({
  chamberId,
  chamberName,
  archived,
  onClose,
}: {
  chamberId: string
  chamberName: string
  /** From the chamber index; `GET /status` does not report it. */
  archived: boolean
  onClose: () => void
}) {
  const client = useAppStore((s) => s.client)
  const activeCallChamberId = useAppStore((s) => s.activeCallChamberId)
  const [status, setStatus] = useState<ChamberStatus | null>(null)
  const [notice, setNotice] = useState<string | null>(null)
  // Two error slots, not one. The hub emits `status` every few seconds while a
  // session runs, and each one refetches; a shared slot let a successful
  // refetch wipe the refusal an action had just reported, seconds after the
  // operator pressed the button and without them touching anything.
  const [loadError, setLoadError] = useState<string | null>(null)
  const [actionError, setActionError] = useState<string | null>(null)
  const [pending, setPending] = useState(false)
  const [confirmAction, setConfirmAction] = useState<'reset' | 'stop' | 'delete' | null>(null)
  // The detail sheet on top of this one, if any. `Workspace` unifies Plan,
  // Notes, Todos, and Log into a single tabbed page; `Settings` holds agent
  // selection and read-only project folder / config details.
  const [section, setSection] = useState<ControlsSection | null>(null)
  const [workspaceTab, setWorkspaceTab] = useState<WorkspaceTab>('Plan')
  const [planDirty, setPlanDirty] = useState(false)
  const [planCloseAttempt, setPlanCloseAttempt] = useState(0)
  const pendingWorkspaceTargetRef = useRef<WorkspaceTab | 'close' | null>(null)

  const load = useCallback(async () => {
    if (!client) return
    try {
      // `chamberId` is the console-side chamber key: browser mode's raw id, or
      // one naming the hub the router sends this to.
      setStatus(await client.chamberStatus(chamberId))
      setLoadError(null)
    } catch (e) {
      if (isUnauthorized(e)) return
      setLoadError(`Could not load ${chamberName}. Check your connection and try again.`)
    }
  }, [client, chamberId, chamberName])

  useEffect(() => {
    void load()
  }, [load])

  // The hub already runs one event stream for the whole app; this sheet just
  // listens to the slice about its own chamber.
  useEffect(
    () =>
      subscribeChamberEvents(chamberId, (ev) => {
        if (ev.type === 'status') void load()
      }),
    [chamberId, load],
  )

  async function act(action: LifecycleAction) {
    if (!client || pending) return
    setPending(true)
    setNotice(null)
    setActionError(null)
    setConfirmAction(null)
    try {
      const result = await client.lifecycle(chamberId, action)
      if (action === 'delete') {
        useAppStore.getState().pruneChamber(chamberId)
        onClose()
        return
      }
      // The refetch comes first and the verdict after it: no optimistic UI, so
      // the pill only moves once `GET /status` says it moved.
      await load()
      setNotice(result.message || FALLBACK_MESSAGE[action])
    } catch (e) {
      if (isUnauthorized(e)) return
      // A refusal reaches here too now (the client throws on `{ok:false}`), so
      // the pill must still be refreshed before the hub's own words are shown.
      await load().catch(() => {})
      // Only words the hub actually sent are worth showing; a synthesized
      // `HTTP 502` tells the operator nothing they can act on.
      setActionError(
        e instanceof ApiError && e.hubSaid
          ? e.message
          : `Could not ${action} ${chamberName}. Check your connection and try again.`,
      )
    } finally {
      setPending(false)
    }
  }

  function openWorkspace() {
    pendingWorkspaceTargetRef.current = null
    setWorkspaceTab('Plan')
    setSection('Workspace')
  }

  function selectWorkspaceTab(next: WorkspaceTab) {
    if (next === workspaceTab) return
    if (workspaceTab === 'Plan' && planDirty) {
      pendingWorkspaceTargetRef.current = next
      setPlanCloseAttempt((n) => n + 1)
      return
    }
    setWorkspaceTab(next)
  }

  function closeDetailSheet() {
    if (section === 'Workspace' && workspaceTab === 'Plan' && planDirty) {
      pendingWorkspaceTargetRef.current = 'close'
      setPlanCloseAttempt((n) => n + 1)
      return
    }
    pendingWorkspaceTargetRef.current = null
    setSection(null)
  }

  const pill = status ? statePillLabel(status, archived) : null
  // One alert line: what the operator just did outranks a stale load failure.
  const alert = actionError ?? loadError
  const inActiveCall = activeCallChamberId === chamberId

  return (
    <Sheet title={chamberName} label="Chamber controls" onClose={onClose}>
      {alert && (
        <p className="alert" role="alert">
          <AlertCircle size={18} />
          <span className="alert-body">{alert}</span>
        </p>
      )}
      {notice && (
        <p className="sheet-toast" role="status">
          {notice}
        </p>
      )}

      {status === null ? (
        // Nothing to say twice: a failed load has already said it in the alert.
        loadError ? null : <p className="tab-empty">Loading…</p>
      ) : (
        <>
          <div className="group">
            <div className="row">
              State
              <span className={`row-value state-${pill!.toLowerCase()}`}>{pill}</span>
            </div>
            {status.running && status.next_wake && (
              <div className="row">
                Next wake
                <span className="row-value">{status.next_wake}</span>
              </div>
            )}
            {status.completed && (
              <div className="row">
                Plan
                <span className="row-value">✓ complete</span>
              </div>
            )}
            <div className="action-strip">
              {archived ? (
                <button
                  type="button"
                  className="action-pill"
                  disabled={pending}
                  onClick={() => act('unarchive')}
                >
                  Unarchive
                </button>
              ) : (
                <>
                  {status.running ? (
                    <>
                      <button
                        type="button"
                        className="action-pill"
                        disabled={pending}
                        onClick={() =>
                          status.agent_running ? setConfirmAction('stop') : void act('stop')
                        }
                      >
                        Stop
                      </button>
                      <button
                        type="button"
                        className="action-pill"
                        disabled={pending}
                        onClick={() => act('restart')}
                      >
                        Restart
                      </button>
                    </>
                  ) : (
                    <>
                      <button
                        type="button"
                        className="action-pill is-primary"
                        disabled={pending}
                        onClick={() => act('start')}
                      >
                        Start
                      </button>
                      <button
                        type="button"
                        className="action-pill"
                        disabled={pending}
                        onClick={() => act('archive')}
                      >
                        Archive
                      </button>
                    </>
                  )}
                </>
              )}
            </div>
          </div>

          {confirmAction === 'stop' && (
            <div className="group">
              <div className="row confirm-row">
                <span className="confirm-question">
                  Stop {chamberName} while the agent is working? The active session will be interrupted.
                </span>
                <button className="row-action" onClick={() => setConfirmAction(null)}>
                  Cancel
                </button>
                <button
                  className="row-action row-action-danger"
                  disabled={pending}
                  onClick={() => act('stop')}
                >
                  Stop {chamberName}
                </button>
              </div>
            </div>
          )}

          <p className="group-label">Detail</p>
          <div className="group">
            <button className="row row-nav" onClick={openWorkspace}>
              Workspace
              <span className="row-value" aria-hidden="true">
                Plan · Notes · Todos · Log
              </span>
              <span className="row-chevron" aria-hidden="true">
                ›
              </span>
            </button>
            <button className="row row-nav" onClick={() => setSection('Settings')}>
              Settings
              <span className="row-chevron" aria-hidden="true">
                ›
              </span>
            </button>
          </div>

          <details className="group group-spaced settings-disclosure">
            <summary className="row">Danger zone</summary>
            {!archived &&
              (confirmAction === 'reset' ? (
                <div className="row confirm-row">
                  <span className="confirm-question">
                    Reset {chamberName}? Stops the chamber and archives all messages, call history,
                    notes, todos, and logs to history/ (cryo.toml and plan.md are kept). It stays
                    stopped until you start it again.
                  </span>
                  <button className="row-action" onClick={() => setConfirmAction(null)}>
                    Cancel
                  </button>
                  <button
                    className="row-action row-action-danger"
                    disabled={pending}
                    onClick={() => act('reset')}
                  >
                    Reset {chamberName}
                  </button>
                </div>
              ) : (
                <button
                  type="button"
                  className="row row-danger"
                  disabled={pending}
                  onClick={() => setConfirmAction('reset')}
                >
                  Reset chamber…
                  <span className="row-value" aria-hidden="true">
                    Clear history
                  </span>
                </button>
              ))}
            {confirmAction === 'delete' ? (
              <div className="row confirm-row">
                <span className="confirm-question">
                  {status.managed_by_hub === false
                    ? `Remove ${chamberName} from Cryohub? Stops the chamber and unregisters it. Files on disk are kept.`
                    : `Delete ${chamberName} permanently? Stops the chamber and deletes its directory, messages, call history, notes, and any cloned repo. This cannot be undone.`}
                </span>
                <button className="row-action" onClick={() => setConfirmAction(null)}>
                  Cancel
                </button>
                <button
                  className="row-action row-action-danger"
                  disabled={pending}
                  onClick={() => act('delete')}
                >
                  Delete {chamberName}
                </button>
              </div>
            ) : (
              <button
                type="button"
                className="row row-danger"
                disabled={pending || inActiveCall}
                onClick={() => setConfirmAction('delete')}
              >
                Delete chamber…
                <span className="row-value" aria-hidden="true">
                  {inActiveCall
                    ? 'End call first'
                    : status.managed_by_hub === false
                      ? 'Unregister'
                      : 'Remove permanently'}
                </span>
              </button>
            )}
          </details>
        </>
      )}

      {section !== null && status !== null && (
        <Sheet
          title={section}
          label={`${chamberName} ${section}`}
          onClose={closeDetailSheet}
        >
          {section === 'Workspace' && (
            <>
              <div className="workspace-tabs" role="tablist" aria-label="Workspace sections">
                {WORKSPACE_TABS.map((tab) => (
                  <button
                    key={tab}
                    type="button"
                    role="tab"
                    aria-selected={workspaceTab === tab}
                    className={`workspace-tab${workspaceTab === tab ? ' is-active' : ''}`}
                    onClick={() => selectWorkspaceTab(tab)}
                  >
                    {tab}
                  </button>
                ))}
              </div>
              <div role="tabpanel" aria-label={workspaceTab}>
                {workspaceTab === 'Plan' && (
                  <PlanTab
                    key={chamberId}
                    status={status}
                    chamberId={chamberId}
                    onSaved={load}
                    onDirtyChange={setPlanDirty}
                    closeAttempt={planCloseAttempt}
                    onDiscardAndClose={() => {
                      const target = pendingWorkspaceTargetRef.current
                      pendingWorkspaceTargetRef.current = null
                      setPlanDirty(false)
                      if (target && target !== 'close') {
                        setWorkspaceTab(target)
                      } else {
                        setSection(null)
                      }
                    }}
                  />
                )}
                {workspaceTab === 'Notes' && (
                  <HtmlTab html={status.notes_html} empty="No NOTES.md in this chamber." />
                )}
                {workspaceTab === 'Todos' && <TodosTab chamberId={chamberId} />}
                {workspaceTab === 'Log' && (
                  <LogTab
                    chamberId={chamberId}
                    session={status.session}
                    sessionSummary={status.session_summary}
                    digests={status.daily_digests}
                    logTail={status.log_tail}
                  />
                )}
              </div>
            </>
          )}
          {section === 'Settings' && (
            <SettingsTab status={status} chamberId={chamberId} onAgentChanged={load} />
          )}
        </Sheet>
      )}
    </Sheet>
  )
}
