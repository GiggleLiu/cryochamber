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

export function CallRequestCard({
  message,
  fetchBlob,
  hubChamberId,
  canCallBack,
  onCallBack,
}: {
  message: ChamberMessage
  fetchBlob?: (url: string) => Promise<Blob>
  hubChamberId: string
  canCallBack: boolean
  onCallBack: (requestId: string, callback: boolean) => void
}) {
  const meta = message.callRequest
  const status = statusLabel(meta?.status)
  const isRinging = meta?.status === 'ringing'
  const isClaimed = meta?.status === 'claimed'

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
          <button
            type="button"
            className="call-request-action-btn"
            disabled={isClaimed}
            onClick={() => onCallBack(meta.request_id, !isRinging)}
          >
            {isClaimed ? 'In call' : isRinging ? 'Answer' : 'Call back'}
          </button>
        )}
      </header>
      <div className="call-summary-body">
        <MessageBody source={message.body} fetchBlob={fetchBlob} chamberId={hubChamberId} />
      </div>
    </article>
  )
}
