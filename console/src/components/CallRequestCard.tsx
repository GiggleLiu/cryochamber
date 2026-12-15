import { memo } from 'react'
import type { ChamberMessage } from '../api/types'
import { exactTimestamp } from '../lib/format'
import { useI18n, type MessageKey } from '../lib/i18n'
import { MessageBody } from './MessageBody'
import { Phone } from './Icon'

const STATUS_KEY: Record<string, MessageKey> = {
  ringing: 'callCard.status.ringing',
  claimed: 'callCard.status.claimed',
  completed: 'callCard.status.completed',
  declined: 'callCard.status.declined',
  missed: 'callCard.status.missed',
}

export const CallRequestCard = memo(function CallRequestCard({
  message,
  fetchBlob,
  hubChamberId,
  canCallBack,
  onCallBack,
  onDismiss,
}: {
  message: ChamberMessage
  fetchBlob?: (url: string) => Promise<Blob>
  hubChamberId: string
  canCallBack: boolean
  onCallBack: (requestId: string, callback: boolean) => void
  onDismiss?: (requestId: string) => void
}) {
  const { t } = useI18n()
  const meta = message.callRequest
  const statusKey = meta?.status ? STATUS_KEY[meta.status] : undefined
  const status = statusKey ? t(statusKey) : null
  const isRinging = meta?.status === 'ringing'
  const isClaimed = meta?.status === 'claimed'
  const showDismiss = Boolean(
    canCallBack &&
      meta?.request_id &&
      onDismiss &&
      (meta.status === 'missed' || meta.status === 'declined'),
  )

  return (
    <article className="call-request-card" title={exactTimestamp(message)}>
      <header className="call-summary-head">
        <span className="call-summary-icon">
          <Phone size={15} />
        </span>
        <div className="call-summary-meta">
          <strong>{meta?.subject || message.subject || t('callCard.defaultSubject')}</strong>
          {meta?.urgency === 'urgent' && (
            <span className="call-urgency-pill is-urgent">{t('callCard.urgent')}</span>
          )}
          {status && <span className="call-request-status">{status}</span>}
        </div>
        {canCallBack && meta?.request_id && (
          <div className="call-request-actions">
            {showDismiss && (
              <button
                type="button"
                className="call-request-dismiss-btn"
                onClick={() => onDismiss!(meta.request_id)}
              >
                {t('common.dismiss')}
              </button>
            )}
            <button
              type="button"
              className="call-request-action-btn"
              disabled={isClaimed}
              onClick={() => onCallBack(meta.request_id, !isRinging)}
            >
              {isClaimed ? t('callCard.status.claimed') : isRinging ? t('conv.answer') : t('conv.callBack')}
            </button>
          </div>
        )}
      </header>
      <div className="call-summary-body">
        <MessageBody source={message.body} fetchBlob={fetchBlob} chamberId={hubChamberId} />
      </div>
    </article>
  )
})
