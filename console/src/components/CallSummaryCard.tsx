import { memo } from 'react'
import type { ChamberMessage } from '../api/types'
import { exactTimestamp } from '../lib/format'
import { MessageBody } from './MessageBody'
import { Phone } from './Icon'

export function formatCallDuration(secs: number): string {
  const m = Math.floor(secs / 60)
  const s = secs % 60
  if (m === 0) return `${s}s`
  if (s === 0) return `${m}m`
  return `${m}m ${s}s`
}

export const CallSummaryCard = memo(function CallSummaryCard({
  message,
  fetchBlob,
  hubChamberId,
  onOpenTranscript,
}: {
  message: ChamberMessage
  fetchBlob?: (url: string) => Promise<Blob>
  hubChamberId: string
  onOpenTranscript: (title: string, relPath: string) => void
}) {
  return (
    <article className="call-summary-card" title={exactTimestamp(message)}>
      <header className="call-summary-head">
        <span className="call-summary-icon">
          <Phone size={15} />
        </span>
        <div className="call-summary-meta">
          <strong>Voice call with {message.callMeta?.caller ?? message.sender}</strong>
          {message.callMeta && (
            <span className="call-summary-duration">
              {formatCallDuration(message.callMeta.duration_secs)}
            </span>
          )}
        </div>
        {message.callMeta?.transcript && (
          <button
            type="button"
            className="call-summary-transcript-btn"
            onClick={() =>
              onOpenTranscript(
                `Call with ${message.callMeta!.caller}`,
                message.callMeta!.transcript!,
              )
            }
          >
            Transcript
          </button>
        )}
      </header>
      <div className="call-summary-body">
        <MessageBody source={message.body} fetchBlob={fetchBlob} chamberId={hubChamberId} />
      </div>
    </article>
  )
})
