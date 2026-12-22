import { renderUiMessage, useI18n, type UiMessage } from '../lib/i18n'
import { AlertCircle } from './Icon'
import { MessageBody } from './MessageBody'
import { Sheet } from './Sheet'

export interface TranscriptState {
  caller?: string
  isSelf?: boolean
  title?: string
  body: string | null
  error: UiMessage | null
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
  const { locale, t } = useI18n()
  const title = transcript.isSelf
    ? t('callCard.voiceCall')
    : transcript.caller !== undefined
      ? t('callCard.callWith', { caller: transcript.caller })
      : (transcript.title ?? t('transcript.label'))
  const errorText = renderUiMessage(transcript.error, locale)
  return (
    <Sheet title={title} label={t('transcript.label')} onClose={onClose}>
      {errorText ? (
        <p className="alert" role="alert">
          <AlertCircle size={18} />
          <span className="alert-body">{errorText}</span>
        </p>
      ) : transcript.body === null ? (
        <p className="tab-empty">{t('transcript.loading')}</p>
      ) : (
        <div className="transcript-sheet-body">
          <MessageBody source={transcript.body} fetchBlob={fetchBlob} chamberId={hubChamberId} />
        </div>
      )}
    </Sheet>
  )
}
