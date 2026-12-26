import type { ChamberMessage } from '../api/types'
import { CallRequestCard } from './CallRequestCard'
import { CallSummaryCard } from './CallSummaryCard'

/**
 * Shared renderer for call entries (`call_summary` and `call_request`) used in
 * both the main conversation stream and the Chamber Status Calls tab.
 */
export function CallThreadItem({
  message,
  selfName,
  compact,
  fetchBlob,
  hubChamberId,
  canCallBack,
  isLatestMissed,
  onOpenTranscript,
  onFollowUp,
  onCallBack,
  onDismissMissed,
}: {
  message: ChamberMessage
  selfName?: string
  compact: boolean
  fetchBlob?: (url: string) => Promise<Blob>
  hubChamberId: string
  canCallBack: boolean
  isLatestMissed: boolean
  onOpenTranscript: (caller: string, relPath: string) => void
  onFollowUp?: (message: ChamberMessage) => void
  onCallBack: (requestId: string, callback: boolean) => void
  onDismissMissed?: (requestId: string) => void
}) {
  if (message.kind === 'call_summary') {
    return (
      <CallSummaryCard
        message={message}
        selfName={selfName}
        compact={compact}
        fetchBlob={fetchBlob}
        hubChamberId={hubChamberId}
        onOpenTranscript={onOpenTranscript}
        onFollowUp={onFollowUp}
      />
    )
  }
  return (
    <CallRequestCard
      message={message}
      fetchBlob={fetchBlob}
      hubChamberId={hubChamberId}
      canCallBack={canCallBack}
      onCallBack={onCallBack}
      onDismiss={isLatestMissed ? onDismissMissed : undefined}
    />
  )
}
