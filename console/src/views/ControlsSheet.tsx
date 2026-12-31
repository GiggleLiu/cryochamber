import { useCallback, useEffect, useState } from 'react'
import { isV2ChamberStatus, type ChamberStatus, type LifecycleAction } from '../api/hubClient'
import { useAppStore } from '../store/appStore'
import { subscribeChamberEvents } from '../store/chamberEvents'
import { ApiError, isUnauthorized, type Chamber, type ChamberMessage } from '../api/types'
import { Sheet } from '../components/Sheet'
import { NoticeBanner } from '../components/NoticeBanner'
import { TodosTab } from './controls/TodosTab'
import { CallsTab } from './controls/CallsTab'
import { FeedbackTab } from './controls/FeedbackTab'
import { SettingsTab } from './controls/SettingsTab'
import { AgentSettingsFold } from './controls/AgentSettingsFold'
import { LogTab } from './controls/LogTab'
import {
  renderUiMessage,
  t as tr,
  useI18n,
  type Locale,
  type MessageKey,
  type UiMessage,
} from '../lib/i18n'

const OWNER_STATUS_TABS = ['Todos', 'Calls', 'Feedback'] as const
const COLLABORATOR_STATUS_TABS = ['Todos', 'Calls'] as const
export type WorkspaceTab = (typeof OWNER_STATUS_TABS)[number]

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

/** Shared owner status loader + SSE live refresh hook used by both
 * `ChamberStatusSheet` (owner mode) and `ChamberSettingsSheet`. */
function useOwnerChamberStatus(chamberId: string, chamberName: string, enabled: boolean) {
  const client = useAppStore((s) => s.client)
  const [status, setStatus] = useState<ChamberStatus | null>(null)
  const [loadError, setLoadError] = useState<UiMessage | null>(null)

  const load = useCallback(async () => {
    if (!client || !enabled) return
    try {
      setStatus(await client.chamberStatus(chamberId))
      setLoadError(null)
    } catch (e) {
      if (isUnauthorized(e)) return
      setLoadError({ key: 'controls.loadError', vars: { name: chamberName } })
    }
  }, [client, chamberId, chamberName, enabled])

  useEffect(() => {
    if (!enabled) return
    void load()
  }, [enabled, load])

  useEffect(() => {
    if (!enabled) return
    return subscribeChamberEvents(chamberId, (ev) => {
      if (ev.type === 'status') void load()
    })
  }, [chamberId, enabled, load])

  return { status, loadError, load }
}

/**
 * Unified Dynamic Status & Workspace sheet opened by tapping the chamber's top
 * status header.
 *
 * - **Owner (`isOwner = true`):** shows live State (`Working` / `Asleep` /
 *   `Stopped` / `Archived`), Session #, Next wake, Plan completion, and
 *   lifecycle actions (`Start` / `Stop` / `Restart` / `Archive` / `Unarchive`)
 *   sourced strictly from `GET /status` (no optimistic UI), followed directly
 *   by the `Todos · Calls · Feedback` tabs.
 * - **Collaborator (`isOwner = false`):** read-only live worker State, Session
 *   #, and Next wake from the chamber index (never calls owner-only
 *   `GET /status`), followed directly by `Todos · Calls`.
 */
function buildStatusViewModel(
  chamber: Chamber,
  status: ChamberStatus | null,
  tab: WorkspaceTab,
  isOwner: boolean,
) {
  const tabs: readonly WorkspaceTab[] = isOwner ? OWNER_STATUS_TABS : COLLABORATOR_STATUS_TABS
  const activeTab: WorkspaceTab = !isOwner && tab === 'Feedback' ? 'Todos' : tab
  if (isOwner) {
    return {
      tabs,
      activeTab,
      loading: status === null,
      pill: status ? statePillLabel(status, chamber.archived) : null,
      sessionNum: status?.session ?? null,
      nextWake: status?.running ? status.next_wake : null,
      openFeedbackCount: status?.open_feedback_count ?? chamber.openFeedbackCount ?? 0,
    }
  }
  return {
    tabs,
    activeTab,
    loading: false,
    pill: statePillLabel(
      { running: chamber.running === true, agent_running: chamber.agentRunning === true },
      chamber.archived,
    ),
    sessionNum: typeof chamber.session === 'number' ? chamber.session : null,
    nextWake: chamber.running ? chamber.nextWakeDisplay : null,
    openFeedbackCount: 0,
  }
}

export function ChamberStatusSheet({
  chamber,
  isOwner,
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
  chamber: Chamber
  isOwner: boolean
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
  const { status, loadError, load } = useOwnerChamberStatus(chamber.id, chamber.name, isOwner)
  const [tab, setTab] = useState<WorkspaceTab>('Todos')
  const [notice, setNotice] = useState<UiMessage | null>(null)
  const [actionError, setActionError] = useState<ActionErrorState | null>(null)
  const [pending, setPending] = useState(false)
  const [agentSaving, setAgentSaving] = useState(false)
  const [lifecycleGeneration, setLifecycleGeneration] = useState(0)
  const [confirmStop, setConfirmStop] = useState(false)
  const [diagnosticsOpen, setDiagnosticsOpen] = useState(false)
  const lifecycleBusy = pending || agentSaving

  async function act(action: LifecycleAction) {
    if (!client || lifecycleBusy) return
    setPending(true)
    setNotice(null)
    setActionError(null)
    setConfirmStop(false)
    try {
      const result = await client.lifecycle(chamber.id, action)
      await load()
      if (action === 'restart' || action === 'start') {
        setLifecycleGeneration((n) => n + 1)
      }
      setNotice(lifecycleNoticeMessage(action, result.message))
    } catch (e) {
      if (isUnauthorized(e)) return
      await load().catch(() => {})
      setActionError(
        e instanceof ApiError && e.hubSaid
          ? { raw: e.message }
          : { lifecycleAction: action, name: chamber.name },
      )
    } finally {
      setPending(false)
    }
  }

  const { tabs, activeTab, loading, pill, sessionNum, nextWake, openFeedbackCount } =
    buildStatusViewModel(chamber, status, tab, isOwner)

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
  const isV2 = status ? isV2ChamberStatus(status) : false
  const diagnosticsTitle = t(isV2 ? 'controls.diagnostics' : 'controls.diagnosticsV1')

  return (
    <Sheet
      title={chamber.name}
      label={`${chamber.name} ${t('controls.statusSheetLabel')}`}
      onClose={onClose}
    >
      {alert && <NoticeBanner>{alert}</NoticeBanner>}
      {renderedNotice && (
        <p className="sheet-toast" role="status">
          {renderedNotice}
        </p>
      )}

      {loading ? (
        loadError ? null : <p className="tab-empty">{t('common.loading')}</p>
      ) : (
        <div className="group">
          <div className="row">
            {t('controls.state')}
            <span className={`row-value state-${pill!.toLowerCase()}`}>{t(STATE_KEY[pill!])}</span>
          </div>
          {typeof sessionNum === 'number' && sessionNum > 0 && (
            <div className="row">
              {t('controls.session')}
              <span className="row-value">#{sessionNum}</span>
            </div>
          )}
          {nextWake && (
            <div className="row">
              {t('controls.nextWake')}
              <span className="row-value">{nextWake}</span>
            </div>
          )}
          {isOwner && status?.completed && (
            <div className="row">
              {t('controls.plan')}
              <span className="row-value">{t('controls.planComplete')}</span>
            </div>
          )}
          {isOwner && status && (
            <div className="action-strip">
              {chamber.archived ? (
                <button
                  type="button"
                  className="action-pill"
                  disabled={lifecycleBusy}
                  onClick={() => act('unarchive')}
                >
                  {t('controls.unarchive')}
                </button>
              ) : status.running ? (
                <>
                  <button
                    type="button"
                    className="action-pill"
                    disabled={lifecycleBusy}
                    onClick={() => (status.agent_running ? setConfirmStop(true) : void act('stop'))}
                  >
                    {t('controls.stop')}
                  </button>
                  <button
                    type="button"
                    className="action-pill"
                    disabled={lifecycleBusy}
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
                    disabled={lifecycleBusy}
                    onClick={() => act('start')}
                  >
                    {t('controls.start')}
                  </button>
                  <button
                    type="button"
                    className="action-pill"
                    disabled={lifecycleBusy}
                    onClick={() => act('archive')}
                  >
                    {t('controls.archive')}
                  </button>
                </>
              )}
            </div>
          )}
        </div>
      )}

      {confirmStop && (
        <div className="group">
          <div className="row confirm-row">
            <span className="confirm-question">
              {t('controls.confirmStop', { name: chamber.name })}
            </span>
            <button type="button" className="row-action" onClick={() => setConfirmStop(false)}>
              {t('common.cancel')}
            </button>
            <button
              type="button"
              className="row-action row-action-danger"
              disabled={lifecycleBusy}
              onClick={() => act('stop')}
            >
              {t('controls.stopNamed', { name: chamber.name })}
            </button>
          </div>
        </div>
      )}

      <AgentSettingsFold
        chamberId={chamber.id}
        isOwner={isOwner}
        status={status}
        disabled={pending}
        lifecycleGeneration={lifecycleGeneration}
        onBusyChange={setAgentSaving}
        onAgentChanged={load}
        onOpenDiagnostics={isOwner ? () => setDiagnosticsOpen(true) : undefined}
      />

      <div className="workspace-tabs" role="tablist" aria-label={t('controls.workspaceSections')}>
        {tabs.map((item) => (
          <button
            key={item}
            type="button"
            role="tab"
            aria-selected={activeTab === item}
            className={`workspace-tab${activeTab === item ? ' is-active' : ''}`}
            onClick={() => setTab(item)}
          >
            {t(TAB_KEY[item])}
            {item === 'Feedback' && openFeedbackCount > 0 && (
              <span className="feedback-count-badge is-inline">{openFeedbackCount}</span>
            )}
          </button>
        ))}
      </div>
      <div role="tabpanel" aria-label={t(TAB_KEY[activeTab])}>
        {activeTab === 'Todos' && <TodosTab chamberId={chamber.id} />}
        {activeTab === 'Calls' && (
          <CallsTab
            chamberId={chamber.id}
            hubChamberId={hubChamberId ?? chamber.id}
            fetchBlob={fetchBlob}
            canCallBack={isOwner && canCallBack}
            latestMissedCallId={isOwner ? latestMissedCallId : null}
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
            onCallBack={
              isOwner && onCallBack
                ? (requestId, callback) => {
                    onClose()
                    onCallBack(requestId, callback)
                  }
                : undefined
            }
            onDismissMissed={isOwner ? onDismissMissed : undefined}
          />
        )}
        {isOwner && activeTab === 'Feedback' && <FeedbackTab chamberId={chamber.id} />}
      </div>

      {isOwner && diagnosticsOpen && status !== null && (
        <Sheet
          title={diagnosticsTitle}
          label={`${chamber.name} ${diagnosticsTitle}`}
          onClose={() => setDiagnosticsOpen(false)}
        >
          <LogTab
            chamberId={chamber.id}
            session={status.session}
            sessionSummary={status.session_summary}
            digests={status.daily_digests}
            logTail={status.log_tail}
          />
        </Sheet>
      )}
    </Sheet>
  )
}

/**
 * Flat top-level Chamber Settings sheet opened by the Owner-only `⋯` button:
 * linked Project folders, Config details, and Danger zone (`Reset chamber…`,
 * `Delete chamber…`).
 *
 * Dynamic runtime state (Working/Asleep/Stopped, Start/Stop/Restart, Agent
 * settings, Diagnostics, Todos, Calls, Feedback) lives in `ChamberStatusSheet`
 * via the top header.
 */
export function ChamberSettingsSheet({
  chamberId,
  chamberName,
  archived,
  onClose,
}: {
  chamberId: string
  chamberName: string
  archived: boolean
  onClose: () => void
}) {
  const { locale, t } = useI18n()
  const client = useAppStore((s) => s.client)
  const activeCallChamberId = useAppStore((s) => s.activeCallChamberId)
  const { status, loadError, load } = useOwnerChamberStatus(chamberId, chamberName, true)
  const [notice, setNotice] = useState<UiMessage | null>(null)
  const [actionError, setActionError] = useState<ActionErrorState | null>(null)
  const [pending, setPending] = useState(false)
  const [confirmAction, setConfirmAction] = useState<'reset' | 'delete' | null>(null)

  async function act(action: 'reset' | 'delete') {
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
      await load()
      setNotice(lifecycleNoticeMessage(action, result.message))
    } catch (e) {
      if (isUnauthorized(e)) return
      await load().catch(() => {})
      setActionError(
        e instanceof ApiError && e.hubSaid
          ? { raw: e.message }
          : { lifecycleAction: action, name: chamberName },
      )
    } finally {
      setPending(false)
    }
  }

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

  return (
    <Sheet title={t('controls.settings')} label={t('controls.settingsLabel')} onClose={onClose}>
      {alert && <NoticeBanner>{alert}</NoticeBanner>}
      {renderedNotice && (
        <p className="sheet-toast" role="status">
          {renderedNotice}
        </p>
      )}

      {status === null ? (
        loadError ? null : <p className="tab-empty">{t('common.loading')}</p>
      ) : (
        <>
          <SettingsTab status={status} />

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
                  <button
                    type="button"
                    className="row-action"
                    onClick={() => setConfirmAction(null)}
                  >
                    {t('common.cancel')}
                  </button>
                  <button
                    type="button"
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
                <button
                  type="button"
                  className="row-action"
                  onClick={() => setConfirmAction(null)}
                >
                  {t('common.cancel')}
                </button>
                <button
                  type="button"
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
    </Sheet>
  )
}
