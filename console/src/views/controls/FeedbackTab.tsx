import { useCallback, useEffect, useRef, useState } from 'react'
import type { FeedbackItem } from '../../api/hubClient'
import { useAppStore } from '../../store/appStore'
import { subscribeChamberEvents } from '../../store/chamberEvents'
import { ApiError, isUnauthorized } from '../../api/types'
import { AlertCircle } from '../../components/Icon'
import { useI18n, type MessageKey } from '../../lib/i18n'

/**
 * Open items first (newest-first), then reviewed (`promoted` / `dismissed`)
 * items newest-first so the owner triages incoming visitor notes at the top.
 * Items in `feedback.json` are appended chronologically, so reversing preserves
 * newest-first order deterministically with opaque unique IDs.
 */
export function partitionFeedback(items: FeedbackItem[]): {
  open: FeedbackItem[]
  reviewed: FeedbackItem[]
} {
  const open = items.filter((i) => i.status === 'open').reverse()
  const reviewed = items.filter((i) => i.status !== 'open').reverse()
  return { open, reviewed }
}

function formatCreated(raw: string): string {
  return raw.replace('T', ' ').slice(0, 16)
}

/** Owner Workspace Feedback tab: review visitor suggestions from voice calls
 * or the Discuss text box, and promote them to scheduled TODOs or dismiss. */
export function FeedbackTab({ chamberId }: { chamberId: string }) {
  const { t } = useI18n()
  const client = useAppStore((s) => s.client)
  const [items, setItems] = useState<FeedbackItem[] | null>(null)
  const [loadErrorKey, setLoadErrorKey] = useState<MessageKey | null>(null)
  const [actionError, setActionError] = useState<string | null>(null)
  const [busyById, setBusyById] = useState<Record<string, 'promote' | 'dismiss'>>({})
  // Monotonic sequence guard: bumped on every fetch start and every triage
  // action so an older in-flight GET can never overwrite a newer response or a
  // just-promoted/dismissed item.
  const seqRef = useRef(0)

  const load = useCallback(async () => {
    if (!client?.chamberFeedback) return
    const seq = ++seqRef.current
    try {
      const next = await client.chamberFeedback(chamberId)
      if (seq !== seqRef.current) return
      setItems(next)
      setLoadErrorKey(null)
    } catch (e) {
      if (seq !== seqRef.current) return
      if (isUnauthorized(e)) return
      setLoadErrorKey('feedback.loadError')
    }
  }, [client, chamberId])

  useEffect(() => {
    setItems(null)
    setLoadErrorKey(null)
    setActionError(null)
    setBusyById({})
    void load()
  }, [load])

  useEffect(
    () =>
      subscribeChamberEvents(chamberId, (ev) => {
        if (ev.type === 'status') void load()
      }),
    [chamberId, load],
  )

  async function handleAction(item: FeedbackItem, kind: 'promote' | 'dismiss') {
    if (!client || busyById[item.id]) return
    if (kind === 'promote' && !client.promoteFeedback) return
    if (kind === 'dismiss' && !client.dismissFeedback) return
    // Invalidate any older in-flight GET before mutating.
    seqRef.current += 1
    setBusyById((prev) => ({ ...prev, [item.id]: kind }))
    setActionError(null)
    try {
      const updated =
        kind === 'promote'
          ? (await client.promoteFeedback!(chamberId, item.id)).item
          : await client.dismissFeedback!(chamberId, item.id)
      // Invalidate any GET started before our authoritative mutation settled,
      // merge the updated item immediately for responsive UI, then kick off a
      // fresh refresh so any new visitor feedback submitted during the mutation
      // is never lost.
      seqRef.current += 1
      setItems((prev) =>
        prev ? prev.map((existing) => (existing.id === updated.id ? updated : existing)) : [updated],
      )
      void load()
    } catch (e) {
      if (isUnauthorized(e)) return
      setActionError(e instanceof ApiError && e.hubSaid ? e.message : t('feedback.actionError'))
    } finally {
      setBusyById((prev) => {
        const next = { ...prev }
        delete next[item.id]
        return next
      })
    }
  }

  const errorText = actionError ?? (loadErrorKey ? t(loadErrorKey) : null)
  const alert = errorText ? (
    <p className="alert" role="alert">
      <AlertCircle size={18} />
      <span className="alert-body">{errorText}</span>
    </p>
  ) : null

  if (items === null) return alert ?? <p className="tab-empty">{t('common.loading')}</p>
  if (items.length === 0) {
    return (
      <>
        {alert}
        <p className="tab-empty">{t('feedback.empty')}</p>
      </>
    )
  }

  const { open, reviewed } = partitionFeedback(items)

  const renderItem = (item: FeedbackItem) => {
    const busy = busyById[item.id]
    const sourceLabel =
      item.source === 'voice' ? t('feedback.source.voice') : t('feedback.source.text')
    return (
      <li
        className={`feedback-row${item.status !== 'open' ? ' is-reviewed' : ''}`}
        key={item.id}
      >
        <div className="feedback-meta">
          <span className="feedback-author">{item.author}</span>
          <span className="feedback-badge">{sourceLabel}</span>
          <span className="feedback-when">{formatCreated(item.created)}</span>
          {item.status === 'promoted' && (
            <>
              <span className="feedback-badge is-promoted">
                {t('feedback.promotedBadge', { id: item.promoted_todo_id ?? 0 })}
              </span>
              {item.promoted_at && (
                <span className="feedback-when">{formatCreated(item.promoted_at)}</span>
              )}
            </>
          )}
          {item.status === 'dismissed' && (
            <span className="feedback-badge is-dismissed">{t('feedback.dismissedBadge')}</span>
          )}
        </div>
        <p className="feedback-text">{item.text}</p>
        {item.status === 'open' && (
          <div className="feedback-actions">
            <button
              type="button"
              className="row-action feedback-promote-btn"
              disabled={Boolean(busy)}
              onClick={() => void handleAction(item, 'promote')}
            >
              {busy === 'promote' ? t('feedback.promoting') : t('feedback.promote')}
            </button>
            <button
              type="button"
              className="row-action"
              disabled={Boolean(busy)}
              onClick={() => void handleAction(item, 'dismiss')}
            >
              {busy === 'dismiss' ? t('feedback.dismissing') : t('feedback.dismiss')}
            </button>
          </div>
        )}
      </li>
    )
  }

  return (
    <>
      {alert}
      {open.length > 0 && <ul className="feedback-list">{open.map(renderItem)}</ul>}
      {reviewed.length > 0 && (
        <details className="todo-history feedback-history" open={open.length === 0}>
          <summary>{t('feedback.reviewedHistory', { count: reviewed.length })}</summary>
          <ul className="feedback-list">{reviewed.map(renderItem)}</ul>
        </details>
      )}
    </>
  )
}
