import { memo } from 'react'
import type { ChamberMessage } from '../api/types'
import { exactTimestamp } from '../lib/format'
import { MessageBody } from './MessageBody'
import { Phone } from './Icon'

function statusLabel(status?: string): string | null {
  switch (status) {
    case 'ringing':
      return 'Ringing'
    case 'claimed':
      return 'In call'
    case 'completed':
      return 'Answered'
    case 'declined':
      return 'Declined'
    case 'missed':
      return 'Missed'
    default:
      return null
  }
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
  const meta = message.callRequest
  const status = statusLabel(meta?.status)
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
          <strong>{meta?.subject || message.subject || 'Agent call request'}</strong>
          {meta?.urgency === 'urgent' && (
            <span className="call-urgency-pill is-urgent">Urgent</span>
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
                Dismiss
              </button>
            )}
            <button
              type="button"
              className="call-request-action-btn"
              disabled={isClaimed}
              onClick={() => onCallBack(meta.request_id, !isRinging)}
            >
              {isClaimed ? 'In call' : isRinging ? 'Answer' : 'Call back'}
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
