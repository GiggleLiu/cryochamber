import { useEffect, useState } from 'react'
import { initial, tileColor } from '../lib/format'
import { useI18n } from '../lib/i18n'
import { Phone } from './Icon'
import { VisitorFeedbackBox } from './VisitorFeedbackBox'

interface SubmittedNote {
  id: number
  text: string
}

/**
 * Dedicated Voice + Feedback guest room for Discuss-only Visitors.
 * Visitors do not see internal dev chat messages or agent debug logs; they can
 * talk live with the project voice assistant (read-only over attached codebases)
 * and send private feedback notes to the room owner.
 */
export function VisitorRoom({
  chamberId,
  chamberName,
  voiceEnabled,
  voiceCallable,
  activeCallHere,
  onTalk,
}: {
  chamberId: string
  chamberName: string
  voiceEnabled: boolean
  voiceCallable: boolean
  activeCallHere: boolean
  onTalk: () => void
}) {
  const { t } = useI18n()
  const [sentNotes, setSentNotes] = useState<SubmittedNote[]>([])

  useEffect(() => {
    setSentNotes([])
  }, [chamberId])

  return (
    <div className="visitor-room">
      <div className="visitor-room-card">
        <div className="visitor-room-hero">
          <span
            className="visitor-room-tile"
            style={{ background: tileColor(chamberName) }}
            aria-hidden="true"
          >
            {initial(chamberName)}
          </span>
          <h2 className="visitor-room-title">{chamberName}</h2>
          <p className="visitor-room-subtitle">
            {voiceEnabled ? t('visitor.roomSubtitle') : t('visitor.roomSubtitleNoVoice')}
          </p>
        </div>

        <div className="visitor-room-call-area">
          {voiceEnabled ? (
            <button
              type="button"
              className={`visitor-call-hero${activeCallHere ? ' is-live' : ''}`}
              aria-label={
                activeCallHere
                  ? t('conv.returnToCall')
                  : t('conv.callChamber', { name: chamberName })
              }
              disabled={!activeCallHere && !voiceCallable}
              onClick={onTalk}
            >
              {activeCallHere ? (
                <>
                  <span className="voice-live-dot" aria-hidden="true" />
                  <span className="voice-talk-label">{t('conv.returnToCall')}</span>
                </>
              ) : (
                <>
                  <Phone size={20} />
                  <span className="voice-talk-label">{t('conv.call')}</span>
                </>
              )}
            </button>
          ) : (
            <p className="visitor-readonly-note" role="status">
              {t('conv.visitorNoVoice')}
            </p>
          )}
        </div>

        <section className="visitor-room-feedback" aria-label={t('visitor.feedbackHeading')}>
          <h3 className="visitor-room-section-title">{t('visitor.feedbackHeading')}</h3>
          <p className="visitor-room-section-hint">{t('visitor.feedbackHint')}</p>
          <VisitorFeedbackBox
            chamberId={chamberId}
            multiline
            onSubmitted={(text) =>
              setSentNotes((prev) => [{ id: Date.now() + prev.length, text }, ...prev])
            }
          />
          {sentNotes.length > 0 && (
            <ul className="visitor-sent-list" aria-label={t('visitor.sentHistoryLabel')}>
              {sentNotes.map((note) => (
                <li key={note.id} className="visitor-sent-item">
                  {note.text}
                </li>
              ))}
            </ul>
          )}
        </section>
      </div>
    </div>
  )
}
