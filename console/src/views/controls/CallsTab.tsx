import { useMemo } from 'react'
import type { ChamberMessage } from '../../api/types'
import { selfNameFor, useAppStore } from '../../store/appStore'
import { useI18n } from '../../lib/i18n'
import { CallSummaryCard } from '../../components/CallSummaryCard'
import { CallRequestCard } from '../../components/CallRequestCard'
import { AlertCircle, Phone } from '../../components/Icon'

/**
 * Dedicated Calls meeting log inside Workspace (`Todos · Calls · Feedback`
 * for owners, `Todos · Calls` for collaborators). Displays all recorded voice
 * call summaries and agent-initiated call requests newest-first, separate from
 * the main dev Chat stream, with direct server pagination and inline error/retry.
 */
export function CallsTab({
  chamberId,
  hubChamberId,
  fetchBlob,
  canCallBack,
  latestMissedCallId,
  historyLoading = false,
  historyError = null,
  onRetryHistory,
  hasEarlier,
  loadingEarlier,
  onLoadEarlier,
  onOpenTranscript,
  onFollowUp,
  onCallBack,
  onDismissMissed,
}: {
  chamberId: string
  hubChamberId: string
  fetchBlob?: (url: string) => Promise<Blob>
  canCallBack: boolean
  latestMissedCallId: string | null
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
}) {
  const { t } = useI18n()
  const messages = useAppStore((s) => s.messagesByChamber[chamberId])
  const selfName = useAppStore((s) => selfNameFor(s, chamberId))

  const callItems = useMemo(() => {
    const list = messages ?? []
    const filtered: ChamberMessage[] = []
    for (let i = list.length - 1; i >= 0; i -= 1) {
      const m = list[i]
      if (m.kind === 'call_summary' || m.kind === 'call_request') {
        filtered.push(m)
      }
    }
    return filtered
  }, [messages])

  const errorBanner = historyError ? (
    <div className="alert" role="alert">
      <AlertCircle size={18} />
      <div className="alert-body">
        <strong>{t('conv.loadErrorTitle')}</strong>
        <p className="alert-detail">{historyError}</p>
        {onRetryHistory && (
          <button type="button" className="alert-action" onClick={onRetryHistory}>
            {t('common.retry')}
          </button>
        )}
      </div>
    </div>
  ) : null

  if (callItems.length === 0) {
    if (historyLoading) {
      return (
        <div className="calls-tab-empty">
          <p className="tab-empty">{t('common.loading')}</p>
        </div>
      )
    }
    if (historyError) {
      return <div className="calls-tab-list">{errorBanner}</div>
    }
    if (hasEarlier && onLoadEarlier) {
      return (
        <div className="calls-tab-empty">
          <Phone size={28} />
          <p className="tab-empty">{t('calls.noneInLoaded')}</p>
          <button
            type="button"
            className="stream-reveal"
            disabled={loadingEarlier}
            onClick={onLoadEarlier}
          >
            {loadingEarlier ? t('conv.loadingEarlier') : t('calls.loadEarlier')}
          </button>
        </div>
      )
    }
    return (
      <div className="calls-tab-empty">
        <Phone size={28} />
        <p className="tab-empty">{t('calls.empty')}</p>
      </div>
    )
  }

  return (
    <div className="calls-tab-list">
      {errorBanner}
      {callItems.map((m) =>
        m.kind === 'call_summary' ? (
          <CallSummaryCard
            key={m.id}
            message={m}
            selfName={selfName}
            compact={false}
            fetchBlob={fetchBlob}
            hubChamberId={hubChamberId}
            onOpenTranscript={onOpenTranscript ?? (() => {})}
            onFollowUp={onFollowUp}
          />
        ) : (
          <CallRequestCard
            key={m.id}
            message={m}
            fetchBlob={fetchBlob}
            hubChamberId={hubChamberId}
            canCallBack={canCallBack}
            onCallBack={onCallBack ?? (() => {})}
            onDismiss={
              latestMissedCallId && m.callRequest?.request_id === latestMissedCallId
                ? onDismissMissed
                : undefined
            }
          />
        ),
      )}
      {hasEarlier && onLoadEarlier && (
        <button
          type="button"
          className="stream-reveal"
          disabled={loadingEarlier}
          onClick={onLoadEarlier}
        >
          {loadingEarlier ? t('conv.loadingEarlier') : t('calls.loadEarlier')}
        </button>
      )}
    </div>
  )
}
