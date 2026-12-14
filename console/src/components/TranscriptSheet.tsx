import { AlertCircle } from './Icon'
import { MessageBody } from './MessageBody'
import { Sheet } from './Sheet'

export interface TranscriptState {
  title: string
  body: string | null
  error: string | null
}

export function TranscriptSheet({
  transcript,
  fetchBlob,
  hubChamberId,
  onClose,
}: {
  transcript: TranscriptState
  fetchBlob?: (url: string) => Promise<Blob>
  hubChamberId: string
  onClose: () => void
}) {
  return (
    <Sheet title={transcript.title} label="Call transcript" onClose={onClose}>
      {transcript.error ? (
        <p className="alert" role="alert">
          <AlertCircle size={18} />
          <span className="alert-body">{transcript.error}</span>
        </p>
      ) : transcript.body === null ? (
        <p className="tab-empty">Loading transcript…</p>
      ) : (
        <div className="transcript-sheet-body">
          <MessageBody source={transcript.body} fetchBlob={fetchBlob} chamberId={hubChamberId} />
        </div>
      )}
    </Sheet>
  )
}
