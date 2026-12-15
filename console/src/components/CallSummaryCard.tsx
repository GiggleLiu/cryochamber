import { memo } from 'react'
import type { ChamberMessage } from '../api/types'
import { exactTimestamp } from '../lib/format'
import { useI18n } from '../lib/i18n'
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
  onOpenTranscript: (caller: string, relPath: string) => void
}) {
  const { t } = useI18n()
  const caller = message.callMeta?.caller ?? message.sender
  return (
    <article className="call-summary-card" title={exactTimestamp(message)}>
      <header className="call-summary-head">
        <span className="call-summary-icon">
          <Phone size={15} />
        </span>
        <div className="call-summary-meta">
          <strong>{t('callCard.voiceCallWith', { caller })}</strong>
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
              onOpenTranscript(message.callMeta!.caller, message.callMeta!.transcript!)
            }
          >
            {t('callCard.transcript')}
          </button>
        )}
      </header>
      <div className="call-summary-body">
        <MessageBody source={message.body} fetchBlob={fetchBlob} chamberId={hubChamberId} />
      </div>
    </article>
  )
})
