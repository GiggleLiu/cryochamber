import { useCallback, useEffect, useRef, useState } from 'react'
import { isUnauthorized, type ChamberMessage } from '../api/types'
import { useAppStore } from '../store/appStore'
import { useI18n } from '../lib/i18n'
import { CallSummaryCard } from './CallSummaryCard'
import { Phone } from './Icon'
import { VisitorFeedbackBox } from './VisitorFeedbackBox'

interface SubmittedNote {
  id: number
  text: string
}

/**
 * Dedicated Voice + Feedback + private call history room for Discuss-only
 * Visitors. Visitors do not see internal dev chat messages, TODOs, or other
 * people's calls; they can talk live with the project voice assistant
 * (read-only over attached codebases), review their own past call summaries &
 * transcripts, and send private feedback notes to the room owner.
 */
export function VisitorRoom({
  chamberId,
  hubChamberId,
  chamberName,
  selfName,
  voiceEnabled,
  voiceCallable,
  activeCallHere,
  fetchBlob,
  onTalk,
  onOpenTranscript,
}: {
  chamberId: string
  hubChamberId: string
  chamberName: string
  selfName?: string
  voiceEnabled: boolean
  voiceCallable: boolean
  activeCallHere: boolean
  fetchBlob?: (url: string) => Promise<Blob>
  onTalk: () => void
  onOpenTranscript: (caller: string, callId: string) => void
}) {
  const { t } = useI18n()
  const client = useAppStore((s) => s.client)
  const [sentNotes, setSentNotes] = useState<SubmittedNote[]>([])
  const [myCalls, setMyCalls] = useState<ChamberMessage[]>([])
  const [callsLoading, setCallsLoading] = useState(false)
  const [callsError, setCallsError] = useState(false)
  const prevActiveCallRef = useRef(activeCallHere)
  const reqSeqRef = useRef(0)

  const loadMyCalls = useCallback(async () => {
    const fn = client?.chamberMyCalls
    if (!fn) {
      setMyCalls([])
      setCallsLoading(false)
      setCallsError(false)
      return
    }
    const seq = ++reqSeqRef.current
    setCallsLoading(true)
    setCallsError(false)
    try {
      const list = await fn.call(client, chamberId)
      if (reqSeqRef.current !== seq) return
      setMyCalls(list)
    } catch (e) {
      if (reqSeqRef.current !== seq) return
      if (isUnauthorized(e)) return
      setCallsError(true)
    } finally {
      if (reqSeqRef.current === seq) setCallsLoading(false)
    }
  }, [client, chamberId])

  useEffect(() => {
    setSentNotes([])
    setMyCalls([])
    void loadMyCalls()
  }, [chamberId, loadMyCalls])

  // Refresh the visitor's own call history automatically when their voice call ends.
  useEffect(() => {
    const wasActive = prevActiveCallRef.current
    prevActiveCallRef.current = activeCallHere
    if (wasActive && !activeCallHere) {
      void loadMyCalls()
    }
  }, [activeCallHere, loadMyCalls])

  return (
    <div className="visitor-room">
      <div className="visitor-room-card">
        <div className="visitor-room-hero">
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

        {(voiceEnabled || myCalls.length > 0) && (
          <section className="visitor-room-calls" aria-label={t('visitor.callsHeading')}>
            <h3 className="visitor-room-section-title">{t('visitor.callsHeading')}</h3>
            <p className="visitor-room-section-hint">{t('visitor.callsHint')}</p>
            {callsLoading && myCalls.length === 0 ? (
              <p className="visitor-room-section-hint">{t('common.loading')}</p>
            ) : callsError && myCalls.length === 0 ? (
              <div className="visitor-calls-error">
                <p className="visitor-feedback-error" role="alert">
                  {t('visitor.callsLoadError')}
                </p>
                <button
                  type="button"
                  className="visitor-feedback-btn"
                  onClick={() => void loadMyCalls()}
                >
                  {t('common.retry')}
                </button>
              </div>
            ) : myCalls.length === 0 ? (
              <p className="visitor-room-section-hint">{t('visitor.callsEmpty')}</p>
            ) : (
              <div className="visitor-calls-list">
                {myCalls.map((call) => (
                  <CallSummaryCard
                    key={call.id}
                    message={call}
                    selfName={selfName}
                    compact
                    fetchBlob={fetchBlob}
                    hubChamberId={hubChamberId}
                    onOpenTranscript={onOpenTranscript}
                  />
                ))}
              </div>
            )}
          </section>
        )}
      </div>
    </div>
  )
}
