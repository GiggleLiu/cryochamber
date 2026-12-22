import { useCallback, useEffect, useRef, useState } from 'react'
import { isV2ChamberStatus, type ChamberStatus, type LifecycleAction } from '../api/hubClient'
import { useAppStore } from '../store/appStore'
import { subscribeChamberEvents } from '../store/chamberEvents'
import { ApiError, isUnauthorized } from '../api/types'
import { Sheet } from '../components/Sheet'
import { AlertCircle } from '../components/Icon'
import { TodosTab } from './controls/TodosTab'
import { CallsTab } from './controls/CallsTab'
import { FeedbackTab } from './controls/FeedbackTab'
import { PlanTab } from './controls/PlanTab'
import { SettingsTab } from './controls/SettingsTab'
import { LogTab } from './controls/LogTab'
import type { Chamber, ChamberMessage } from '../api/types'
import {
  renderUiMessage,
  t as tr,
  useI18n,
  type Locale,
  type MessageKey,
  type UiMessage,
} from '../lib/i18n'

const WORKSPACE_TABS = ['Todos', 'Calls', 'Feedback'] as const
export type WorkspaceTab = (typeof WORKSPACE_TABS)[number]
export type ControlsSection = 'Workspace' | 'Settings'
type SettingsSubView = 'Instructions' | 'Diagnostics' | null

/** What the hub said, when it said nothing: the panel's status words. */
const FALLBACK_KEY: Record<LifecycleAction, MessageKey> = {
  start: 'controls.fallback.start',
  stop: 'controls.fallback.stop',
  restart: 'controls.fallback.restart',
  reset: 'controls.fallback.reset',
  archive: 'controls.fallback.archive',
  unarchive: 'controls.fallback.unarchive',
  delete: 'controls.fallback.delete',
}

const ACTION_VERB_KEY: Record<LifecycleAction, MessageKey> = {
  start: 'controls.actionVerb.start',
  stop: 'controls.actionVerb.stop',
  restart: 'controls.actionVerb.restart',
  reset: 'controls.actionVerb.reset',
  archive: 'controls.actionVerb.archive',
  unarchive: 'controls.actionVerb.unarchive',
  delete: 'controls.actionVerb.delete',
}

const BARE_LIFECYCLE_RESULT = new Map<string, MessageKey>([
  ['started', 'controls.fallback.start'],
  ['stopped', 'controls.fallback.stop'],
  ['restarted', 'controls.fallback.restart'],
  ['reset', 'controls.fallback.reset'],
  ['archived', 'controls.fallback.archive'],
  ['unarchived', 'controls.fallback.unarchive'],
  ['deleted', 'controls.fallback.delete'],
])

function lifecycleNoticeMessage(action: LifecycleAction, rawMessage?: string): UiMessage {
  const trimmed = rawMessage?.trim() ?? ''
  if (!trimmed) return { key: FALLBACK_KEY[action] }
  return { raw: trimmed }
}

function renderLifecycleNotice(notice: UiMessage | null, locale: Locale): string | null {
  if (!notice) return null
  if ('key' in notice) return renderUiMessage(notice, locale)
  if (locale === 'en') return notice.raw
  const bareKey = BARE_LIFECYCLE_RESULT.get(notice.raw.toLowerCase())
  if (bareKey) return tr(bareKey, undefined, locale)
  const resetMatch = /^Reset: logs archived to (.+)$/.exec(notice.raw)
  if (resetMatch) return tr('controls.resetArchivedTo', { path: resetMatch[1] }, locale)
  return renderUiMessage(notice, locale)
}

type ActionErrorState = UiMessage | { lifecycleAction: LifecycleAction; name: string }

const STATE_KEY: Record<'Working' | 'Asleep' | 'Stopped' | 'Archived', MessageKey> = {
  Working: 'controls.state.Working',
  Asleep: 'controls.state.Asleep',
  Stopped: 'controls.state.Stopped',
  Archived: 'controls.state.Archived',
}

const TAB_KEY: Record<WorkspaceTab, MessageKey> = {
  Todos: 'controls.tab.Todos',
  Calls: 'controls.tab.Calls',
  Feedback: 'controls.tab.Feedback',
}

export function statePillLabel(
  status: Pick<ChamberStatus, 'running' | 'agent_running'>,
  archived: boolean,
): 'Working' | 'Asleep' | 'Stopped' | 'Archived' {
  // Archived is a state the operator chose explicitly, so it wins over whatever
  // the runtime is still reporting while it winds down.
  if (archived) return 'Archived'
  if (status.agent_running) return 'Working'
  if (status.running) return 'Asleep'
  return 'Stopped'
}

const COLLABORATOR_TABS = ['Todos', 'Calls'] as const
type CollaboratorWorkspaceTab = (typeof COLLABORATOR_TABS)[number]

/**
 * Read-only Workspace sheet for Collaborators (`canAct && !isOwner`):
 * surfaces live worker state (Working / Asleep / Stopped, session #, next wake)
 * from the chamber index alongside the worker's TODO schedule (active `In progress`
 * tasks + future scheduled TODOs + done history) and recorded Calls archive.
 * Keeps owner-only lifecycle controls, `AGENTS.md`, `agent.log`, settings,
 * invites, and private visitor feedback strictly out of reach.
 */
export function CollaboratorWorkspaceSheet({
  chamber,
  hubChamberId,
  fetchBlob,
  historyLoading = false,
  historyError = null,
  onRetryHistory,
  hasEarlier = false,
  loadingEarlier = false,
  onLoadEarlier,
  onOpenTranscript,
  onFollowUp,
  onClose,
}: {
  chamber: Chamber
  hubChamberId?: string
  fetchBlob?: (url: string) => Promise<Blob>
  historyLoading?: boolean
  historyError?: string | null
  onRetryHistory?: () => void
  hasEarlier?: boolean
  loadingEarlier?: boolean
  onLoadEarlier?: () => void
  onOpenTranscript?: (caller: string, relPath: string) => void
  onFollowUp?: (message: ChamberMessage) => void
  onClose: () => void
}) {
  const { t } = useI18n()
  const [tab, setTab] = useState<CollaboratorWorkspaceTab>('Todos')
  const pill = statePillLabel(
    { running: chamber.running === true, agent_running: chamber.agentRunning === true },
    chamber.archived,
  )

  return (
    <Sheet
      title={t('controls.workspace')}
      label={`${chamber.name} ${t('controls.workspace')}`}
      onClose={onClose}
    >
      <p className="group-label">{t('controls.workerStatus')}</p>
      <div className="group">
        <div className="row">
          {t('controls.state')}
          <span className={`row-value state-${pill.toLowerCase()}`}>{t(STATE_KEY[pill])}</span>
        </div>
        {typeof chamber.session === 'number' && chamber.session > 0 && (
          <div className="row">
            {t('controls.session')}
            <span className="row-value">#{chamber.session}</span>
          </div>
        )}
        {chamber.running && chamber.nextWakeDisplay && (
          <div className="row">
            {t('controls.nextWake')}
            <span className="row-value">{chamber.nextWakeDisplay}</span>
          </div>
        )}
      </div>

      <div className="workspace-tabs" role="tablist" aria-label={t('controls.workspaceSections')}>
        {COLLABORATOR_TABS.map((item) => (
          <button
            key={item}
            type="button"
            role="tab"
            aria-selected={tab === item}
            className={`workspace-tab${tab === item ? ' is-active' : ''}`}
            onClick={() => setTab(item)}
          >
            {t(TAB_KEY[item])}
          </button>
        ))}
      </div>
      <div role="tabpanel" aria-label={t(TAB_KEY[tab])}>
        {tab === 'Todos' && <TodosTab chamberId={chamber.id} />}
        {tab === 'Calls' && (
          <CallsTab
            chamberId={chamber.id}
            hubChamberId={hubChamberId ?? chamber.id}
            fetchBlob={fetchBlob}
            canCallBack={false}
            latestMissedCallId={null}
            historyLoading={historyLoading}
            historyError={historyError}
            onRetryHistory={onRetryHistory}
            hasEarlier={hasEarlier}
            loadingEarlier={loadingEarlier}
            onLoadEarlier={onLoadEarlier}
            onOpenTranscript={onOpenTranscript}
            onFollowUp={
              onFollowUp
                ? (m) => {
                    onClose()
                    onFollowUp(m)
                  }
                : undefined
            }
          />
        )}
      </div>
    </Sheet>
  )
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
  hubChamberId,
  fetchBlob,
  canCallBack = false,
  latestMissedCallId = null,
  historyLoading = false,
  historyError = null,
  onRetryHistory,
  hasEarlier = false,
  loadingEarlier = false,
  onLoadEarlier,
  onOpenTranscript,
  onFollowUp,
  onCallBack,
  onDismissMissed,
  onClose,
}: {
  chamberId: string
  chamberName: string
  /** From the chamber index; `GET /status` does not report it. */
  archived: boolean
  hubChamberId?: string
  fetchBlob?: (url: string) => Promise<Blob>
  canCallBack?: boolean
  latestMissedCallId?: string | null
  historyLoading?: boolean
  historyError?: string | null
  onRetryHistory?: () => void
  hasEarlier?: boolean
  loadingEarlier?: boolean
  onLoadEarlier?: () => void
  onOpenTranscript?: (caller: string, relPath: string) => void
  onFollowUp?: (message: ChamberMessage) => void
  onCallBack?: (requestId: string, callback: boolean) => void
  onDismissMissed?: (requestId: string) => void
  onClose: () => void
}) {
  const { locale, t } = useI18n()
  const client = useAppStore((s) => s.client)
  const activeCallChamberId = useAppStore((s) => s.activeCallChamberId)
  const [status, setStatus] = useState<ChamberStatus | null>(null)
  const [notice, setNotice] = useState<UiMessage | null>(null)
  // Two error slots, not one. The hub emits `status` every few seconds while a
  // session runs, and each one refetches; a shared slot let a successful
  // refetch wipe the refusal an action had just reported, seconds after the
  // operator pressed the button and without them touching anything.
  const [loadError, setLoadError] = useState<UiMessage | null>(null)
  const [actionError, setActionError] = useState<ActionErrorState | null>(null)
  const [pending, setPending] = useState(false)
  const [confirmAction, setConfirmAction] = useState<'reset' | 'stop' | 'delete' | null>(null)
  // The detail sheet on top of this one, if any. `Workspace` focuses on
  // `Todos` + `Feedback`; `Settings` holds agent selection, project folders,
  // standing instructions (`AGENTS.md`), and maintainer diagnostics (`agent.log`).
  const [section, setSection] = useState<ControlsSection | null>(null)
  const [workspaceTab, setWorkspaceTab] = useState<WorkspaceTab>('Todos')
  const [settingsSubView, setSettingsSubView] = useState<SettingsSubView>(null)
  const [instructionsDirty, setInstructionsDirty] = useState(false)
  const [instructionsCloseAttempt, setInstructionsCloseAttempt] = useState(0)
  const pendingCloseActionRef = useRef<'subview' | null>(null)

  const load = useCallback(async () => {
    if (!client) return
    try {
      // `chamberId` is the console-side chamber key: browser mode's raw id, or
      // one naming the hub the router sends this to.
      setStatus(await client.chamberStatus(chamberId))
      setLoadError(null)
    } catch (e) {
      if (isUnauthorized(e)) return
      setLoadError({ key: 'controls.loadError', vars: { name: chamberName } })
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
      setNotice(lifecycleNoticeMessage(action, result.message))
    } catch (e) {
      if (isUnauthorized(e)) return
      // A refusal reaches here too now (the client throws on `{ok:false}`), so
      // the pill must still be refreshed before the hub's own words are shown.
      await load().catch(() => {})
      // Only words the hub actually sent are worth showing; a synthesized
      // `HTTP 502` tells the operator nothing they can act on.
      setActionError(
        e instanceof ApiError && e.hubSaid
          ? { raw: e.message }
          : { lifecycleAction: action, name: chamberName },
      )
    } finally {
      setPending(false)
    }
  }

  function openWorkspace() {
    setWorkspaceTab((status?.open_feedback_count ?? 0) > 0 ? 'Feedback' : 'Todos')
    setSection('Workspace')
  }

  function closeDetailSheet() {
    setSettingsSubView(null)
    setSection(null)
  }

  function closeSettingsSubView() {
    if (settingsSubView === 'Instructions' && instructionsDirty) {
      pendingCloseActionRef.current = 'subview'
      setInstructionsCloseAttempt((n) => n + 1)
      return
    }
    pendingCloseActionRef.current = null
    setSettingsSubView(null)
  }

  const pill = status ? statePillLabel(status, archived) : null
  // One alert line: what the operator just did outranks a stale load failure.
  const renderedActionError = actionError
    ? 'lifecycleAction' in actionError
      ? t('controls.actionError', {
          action: t(ACTION_VERB_KEY[actionError.lifecycleAction]),
          name: actionError.name,
        })
      : renderUiMessage(actionError, locale)
    : null
  const alert = renderedActionError ?? renderUiMessage(loadError, locale)
  const renderedNotice = renderLifecycleNotice(notice, locale)
  const inActiveCall = activeCallChamberId === chamberId

  const isV2 = status ? isV2ChamberStatus(status) : false
  const openFeedbackCount = status?.open_feedback_count ?? 0
  const sectionTitle =
    section === 'Workspace' ? t('controls.workspace') : section === 'Settings' ? t('controls.settings') : ''
  const subViewTitle =
    settingsSubView === 'Instructions'
      ? t(isV2 ? 'controls.instructions' : 'controls.instructionsV1')
      : settingsSubView === 'Diagnostics'
        ? t(isV2 ? 'controls.diagnostics' : 'controls.diagnosticsV1')
        : ''

  return (
    <Sheet title={chamberName} label={t('controls.label')} onClose={onClose}>
      {alert && (
        <p className="alert" role="alert">
          <AlertCircle size={18} />
          <span className="alert-body">{alert}</span>
        </p>
      )}
      {renderedNotice && (
        <p className="sheet-toast" role="status">
          {renderedNotice}
        </p>
      )}

      {status === null ? (
        // Nothing to say twice: a failed load has already said it in the alert.
        loadError ? null : <p className="tab-empty">{t('common.loading')}</p>
      ) : (
        <>
          <div className="group">
            <div className="row">
              {t('controls.state')}
              <span className={`row-value state-${pill!.toLowerCase()}`}>{t(STATE_KEY[pill!])}</span>
            </div>
            {status.running && status.next_wake && (
              <div className="row">
                {t('controls.nextWake')}
                <span className="row-value">{status.next_wake}</span>
              </div>
            )}
            {status.completed && (
              <div className="row">
                {t('controls.plan')}
                <span className="row-value">{t('controls.planComplete')}</span>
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
                  {t('controls.unarchive')}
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
                        {t('controls.stop')}
                      </button>
                      <button
                        type="button"
                        className="action-pill"
                        disabled={pending}
                        onClick={() => act('restart')}
                      >
                        {t('controls.restart')}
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
                        {t('controls.start')}
                      </button>
                      <button
                        type="button"
                        className="action-pill"
                        disabled={pending}
                        onClick={() => act('archive')}
                      >
                        {t('controls.archive')}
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
                  {t('controls.confirmStop', { name: chamberName })}
                </span>
                <button className="row-action" onClick={() => setConfirmAction(null)}>
                  {t('common.cancel')}
                </button>
                <button
                  className="row-action row-action-danger"
                  disabled={pending}
                  onClick={() => act('stop')}
                >
                  {t('controls.stopNamed', { name: chamberName })}
                </button>
              </div>
            </div>
          )}

          <p className="group-label">{t('controls.detail')}</p>
          <div className="group">
            <button className="row row-nav" onClick={openWorkspace}>
              {t('controls.workspace')}
              <span className="row-value" aria-hidden="true">
                {openFeedbackCount > 0 ? (
                  <span className="feedback-count-badge">
                    {t('projects.feedbackBadge', { count: openFeedbackCount })}
                  </span>
                ) : (
                  t('controls.workspaceSub')
                )}
              </span>
              <span className="row-chevron" aria-hidden="true">
                ›
              </span>
            </button>
            <button className="row row-nav" onClick={() => setSection('Settings')}>
              {t('controls.settings')}
              <span className="row-chevron" aria-hidden="true">
                ›
              </span>
            </button>
          </div>

          <details className="group group-spaced settings-disclosure">
            <summary className="row">{t('controls.dangerZone')}</summary>
            {!archived &&
              (confirmAction === 'reset' ? (
                <div className="row confirm-row">
                  <span className="confirm-question">
                    {t(isV2 ? 'controls.confirmResetV2' : 'controls.confirmReset', {
                      name: chamberName,
                    })}
                  </span>
                  <button className="row-action" onClick={() => setConfirmAction(null)}>
                    {t('common.cancel')}
                  </button>
                  <button
                    className="row-action row-action-danger"
                    disabled={pending}
                    onClick={() => act('reset')}
                  >
                    {t('controls.resetNamed', { name: chamberName })}
                  </button>
                </div>
              ) : (
                <button
                  type="button"
                  className="row row-danger"
                  disabled={pending}
                  onClick={() => setConfirmAction('reset')}
                >
                  {t('controls.resetButton')}
                  <span className="row-value" aria-hidden="true">
                    {t(isV2 ? 'controls.clearHistoryV2' : 'controls.clearHistory')}
                  </span>
                </button>
              ))}
            {confirmAction === 'delete' ? (
              <div className="row confirm-row">
                <span className="confirm-question">
                  {status.managed_by_hub === false
                    ? t('controls.confirmUnregister', { name: chamberName })
                    : t('controls.confirmDelete', { name: chamberName })}
                </span>
                <button className="row-action" onClick={() => setConfirmAction(null)}>
                  {t('common.cancel')}
                </button>
                <button
                  className="row-action row-action-danger"
                  disabled={pending}
                  onClick={() => act('delete')}
                >
                  {t('controls.deleteNamed', { name: chamberName })}
                </button>
              </div>
            ) : (
              <button
                type="button"
                className="row row-danger"
                disabled={pending || inActiveCall}
                onClick={() => setConfirmAction('delete')}
              >
                {t('controls.deleteButton')}
                <span className="row-value" aria-hidden="true">
                  {inActiveCall
                    ? t('controls.endCallFirst')
                    : status.managed_by_hub === false
                      ? t('controls.unregister')
                      : t('controls.removePermanently')}
                </span>
              </button>
            )}
          </details>
        </>
      )}

      {section !== null && status !== null && (
        <Sheet
          title={sectionTitle}
          label={`${chamberName} ${sectionTitle}`}
          onClose={closeDetailSheet}
        >
          {section === 'Workspace' && (
            <>
              <div className="workspace-tabs" role="tablist" aria-label={t('controls.workspaceSections')}>
                {WORKSPACE_TABS.map((tab) => (
                  <button
                    key={tab}
                    type="button"
                    role="tab"
                    aria-selected={workspaceTab === tab}
                    className={`workspace-tab${workspaceTab === tab ? ' is-active' : ''}`}
                    onClick={() => setWorkspaceTab(tab)}
                  >
                    {t(TAB_KEY[tab])}
                    {tab === 'Feedback' && openFeedbackCount > 0 && (
                      <span className="feedback-count-badge is-inline">{openFeedbackCount}</span>
                    )}
                  </button>
                ))}
              </div>
              <div role="tabpanel" aria-label={t(TAB_KEY[workspaceTab])}>
                {workspaceTab === 'Todos' && <TodosTab chamberId={chamberId} />}
                {workspaceTab === 'Calls' && (
                  <CallsTab
                    chamberId={chamberId}
                    hubChamberId={hubChamberId ?? chamberId}
                    fetchBlob={fetchBlob}
                    canCallBack={canCallBack}
                    latestMissedCallId={latestMissedCallId}
                    historyLoading={historyLoading}
                    historyError={historyError}
                    onRetryHistory={onRetryHistory}
                    hasEarlier={hasEarlier}
                    loadingEarlier={loadingEarlier}
                    onLoadEarlier={onLoadEarlier}
                    onOpenTranscript={onOpenTranscript}
                    onFollowUp={
                      onFollowUp
                        ? (m) => {
                            closeDetailSheet()
                            onClose()
                            onFollowUp(m)
                          }
                        : undefined
                    }
                    onCallBack={
                      onCallBack
                        ? (requestId, callback) => {
                            closeDetailSheet()
                            onClose()
                            onCallBack(requestId, callback)
                          }
                        : undefined
                    }
                    onDismissMissed={onDismissMissed}
                  />
                )}
                {workspaceTab === 'Feedback' && <FeedbackTab chamberId={chamberId} />}
              </div>
            </>
          )}
          {section === 'Settings' && (
            <SettingsTab
              status={status}
              chamberId={chamberId}
              onAgentChanged={load}
              onOpenInstructions={() => setSettingsSubView('Instructions')}
              onOpenDiagnostics={() => setSettingsSubView('Diagnostics')}
            />
          )}
        </Sheet>
      )}

      {section === 'Settings' && settingsSubView !== null && status !== null && (
        <Sheet
          title={subViewTitle}
          label={`${chamberName} ${subViewTitle}`}
          onClose={closeSettingsSubView}
        >
          {settingsSubView === 'Instructions' && (
            <PlanTab
              key={chamberId}
              status={status}
              chamberId={chamberId}
              onSaved={load}
              onDirtyChange={setInstructionsDirty}
              closeAttempt={instructionsCloseAttempt}
              onDiscardAndClose={() => {
                pendingCloseActionRef.current = null
                setInstructionsDirty(false)
                setSettingsSubView(null)
              }}
            />
          )}
          {settingsSubView === 'Diagnostics' && (
            <LogTab
              chamberId={chamberId}
              session={status.session}
              sessionSummary={status.session_summary}
              digests={status.daily_digests}
              logTail={status.log_tail}
            />
          )}
        </Sheet>
      )}
    </Sheet>
  )
}
