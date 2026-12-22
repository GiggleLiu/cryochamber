import { useEffect, useState, type FormEvent, type KeyboardEvent } from 'react'
import { useAppStore } from '../store/appStore'
import { ApiError, isUnauthorized } from '../api/types'
import { useI18n } from '../lib/i18n'
import { hasHardwareKeyboard } from './Composer'

export const MAX_VISITOR_FEEDBACK_CHARS = 2000

/**
 * Lightweight text feedback box shown inside the read-only Discuss dock so
 * visitors who cannot (or prefer not to) start a voice call can leave
 * feedback for the room owner without waking the coding agent.
 */
export function VisitorFeedbackBox({
  chamberId,
  multiline = false,
  onSubmitted,
}: {
  chamberId: string
  multiline?: boolean
  onSubmitted?: (text: string) => void
}) {
  const { t } = useI18n()
  const client = useAppStore((s) => s.client)
  const [draft, setDraft] = useState('')
  const [submitting, setSubmitting] = useState(false)
  const [sent, setSent] = useState(false)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    setDraft('')
    setSubmitting(false)
    setSent(false)
    setError(null)
  }, [chamberId])

  if (!client?.submitFeedback) return null

  const trimmed = draft.trim()
  const charCount = [...trimmed].length

  async function submit() {
    if (!client?.submitFeedback || submitting) return
    if (trimmed.length === 0) return
    if (charCount > MAX_VISITOR_FEEDBACK_CHARS) {
      setError(t('visitor.feedbackTooLong', { max: MAX_VISITOR_FEEDBACK_CHARS }))
      setSent(false)
      return
    }
    setSubmitting(true)
    setError(null)
    setSent(false)
    try {
      await client.submitFeedback(chamberId, trimmed)
      setDraft('')
      setSent(true)
      onSubmitted?.(trimmed)
    } catch (e) {
      if (isUnauthorized(e)) return
      setError(e instanceof ApiError && e.hubSaid ? e.message : t('visitor.feedbackError'))
    } finally {
      setSubmitting(false)
    }
  }

  function handleSubmit(e: FormEvent) {
    e.preventDefault()
    void submit()
  }

  function handleKeyDown(e: KeyboardEvent<HTMLTextAreaElement>) {
    if (e.key === 'Enter' && !e.shiftKey && !e.nativeEvent.isComposing && hasHardwareKeyboard()) {
      e.preventDefault()
      void submit()
    }
  }

  return (
    <form
      className={`visitor-feedback-form${multiline ? ' is-multiline' : ''}`}
      onSubmit={handleSubmit}
    >
      <div className="visitor-feedback-row">
        <textarea
          className="visitor-feedback-input"
          rows={multiline ? 3 : 1}
          value={draft}
          disabled={submitting}
          aria-label={t('visitor.feedbackLabel')}
          placeholder={t('visitor.feedbackPlaceholder')}
          onKeyDown={handleKeyDown}
          onChange={(e) => {
            setDraft(e.target.value)
            if (sent) setSent(false)
            if (error) setError(null)
          }}
        />
        <button
          type="submit"
          className="visitor-feedback-btn"
          disabled={submitting || trimmed.length === 0}
        >
          {submitting ? t('visitor.feedbackSending') : t('visitor.feedbackSubmit')}
        </button>
      </div>
      {sent && (
        <p className="visitor-feedback-notice" role="status">
          {t('visitor.feedbackSent')}
        </p>
      )}
      {error && (
        <p className="visitor-feedback-error" role="alert">
          {error}
        </p>
      )}
    </form>
  )
}
