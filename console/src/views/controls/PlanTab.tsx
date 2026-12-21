import { useEffect, useRef, useState } from 'react'
import { isV2ChamberStatus, type ChamberStatus } from '../../api/hubClient'
import { useAppStore } from '../../store/appStore'
import { isUnauthorized } from '../../api/types'
import { HtmlTab } from './HtmlTab'
import { renderUiMessage, useI18n, type UiMessage } from '../../lib/i18n'

/**
 * `plan.md` — read as rendered markdown, edited as its source.
 *
 * The plan is the operator's brief and the one chamber file they are meant to
 * write, so it is editable here while `NOTES.md` (the agent's own memory) stays
 * read-only. No restart is involved: the agent is told to read `plan.md` at the
 * top of every session, so the next wake picks the new brief up.
 *
 * Editing opens on the source the last status fetch carried; last write wins.
 * A revision token would be the honest answer to two writers, but the other
 * writer is an agent instructed to keep its state in `NOTES.md`, and pretending
 * otherwise would cost the operator a conflict dialog they would never hit.
 */
export function PlanTab({
  status,
  chamberId,
  onSaved,
  onDirtyChange,
  closeAttempt = 0,
  onDiscardAndClose,
}: {
  status: ChamberStatus
  chamberId: string
  /** Refetch the status so the rendered plan catches up with the source. */
  onSaved: () => void
  onDirtyChange?: (dirty: boolean) => void
  /** Incremented by the enclosing sheet when the user tries to close while dirty. */
  closeAttempt?: number
  onDiscardAndClose?: () => void
}) {
  const { locale, t } = useI18n()
  const client = useAppStore((s) => s.client)
  const [draft, setDraft] = useState<string | null>(null)
  const [editingChamberId, setEditingChamberId] = useState<string | null>(null)
  const [confirmDiscard, setConfirmDiscard] = useState(false)
  const [closeAfterDiscard, setCloseAfterDiscard] = useState(false)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<UiMessage | null>(null)
  const lastCloseAttemptRef = useRef(closeAttempt)

  const isV2 = isV2ChamberStatus(status)
  const uneditable = status.instructions_editable === false
  const sourceContent = status.instructions_content ?? status.plan_content
  const renderedHtml = status.instructions_html ?? status.plan_html
  const dirty = draft !== null && draft !== sourceContent

  useEffect(() => {
    onDirtyChange?.(dirty)
    return () => onDirtyChange?.(false)
  }, [dirty, onDirtyChange])

  // If chamberId ever changes without an unmount, immediately drop the stale
  // draft so chamber A's text can never be written into chamber B.
  useEffect(() => {
    if (editingChamberId !== null && editingChamberId !== chamberId) {
      setDraft(null)
      setEditingChamberId(null)
      setConfirmDiscard(false)
      setCloseAfterDiscard(false)
    }
  }, [chamberId, editingChamberId])

  useEffect(() => {
    if (closeAttempt !== lastCloseAttemptRef.current) {
      lastCloseAttemptRef.current = closeAttempt
      if (dirty) {
        setCloseAfterDiscard(true)
        setConfirmDiscard(true)
      }
    }
  }, [closeAttempt, dirty])

  async function save() {
    if (!client || busy || draft === null) return
    const targetChamberId = editingChamberId ?? chamberId
    if (targetChamberId !== chamberId) return
    setBusy(true)
    setError(null)
    setConfirmDiscard(false)
    setCloseAfterDiscard(false)
    const stale = () => useAppStore.getState().client !== client
    try {
      if (client.setChamberInstructions) {
        await client.setChamberInstructions(targetChamberId, draft)
      } else {
        await client.setChamberPlan(targetChamberId, draft)
      }
      if (stale()) return
      setDraft(null)
      setEditingChamberId(null)
      onSaved()
    } catch (e) {
      if (stale()) return
      if (isUnauthorized(e)) return
      setError(e instanceof Error ? { raw: e.message } : { key: 'plan.saveError' })
    } finally {
      setBusy(false)
    }
  }

  function handleCancel() {
    if (dirty) {
      setCloseAfterDiscard(false)
      setConfirmDiscard(true)
      return
    }
    setDraft(null)
    setEditingChamberId(null)
  }

  if (draft === null) {
    if (uneditable) {
      return (
        <p className="alert" role="alert">
          {status.instructions_error || t('plan.uneditableFallback')}
        </p>
      )
    }
    return (
      <>
        {client && (
          <div className="group">
            <button
              className="row"
              onClick={() => {
                setConfirmDiscard(false)
                setCloseAfterDiscard(false)
                setEditingChamberId(chamberId)
                setDraft(sourceContent)
              }}
            >
              {t('plan.edit')}
              <span className="row-value" aria-hidden="true">
                {t('plan.markdown')}
              </span>
            </button>
          </div>
        )}
        <HtmlTab html={renderedHtml} empty={t(isV2 ? 'plan.empty' : 'plan.emptyV1')} />
      </>
    )
  }

  return (
    <>
      <textarea
        className="tab-editor"
        aria-label={t('plan.editorLabel')}
        value={draft}
        disabled={busy}
        spellCheck={false}
        onChange={(e) => {
          setConfirmDiscard(false)
          setDraft(e.target.value)
        }}
      />
      <div className="group">
        <button className="row" onClick={save} disabled={busy}>
          {t('plan.save')}
          <span className="row-value" aria-hidden="true">
            {busy ? t('plan.saving') : t('plan.appliesNextWake')}
          </span>
        </button>
        {confirmDiscard ? (
          <div className="row confirm-row">
            <span className="confirm-question">
              {t(isV2 ? 'plan.confirmDiscard' : 'plan.confirmDiscardV1')}
            </span>
            <button className="row-action" onClick={() => setConfirmDiscard(false)}>
              {t('plan.keepEditing')}
            </button>
            <button
              className="row-action row-action-danger"
              onClick={() => {
                const shouldClose = closeAfterDiscard
                setConfirmDiscard(false)
                setCloseAfterDiscard(false)
                setDraft(null)
                setEditingChamberId(null)
                if (shouldClose) onDiscardAndClose?.()
              }}
            >
              {t('plan.discard')}
            </button>
          </div>
        ) : (
          <button className="row" onClick={handleCancel} disabled={busy}>
            {t('common.cancel')}
          </button>
        )}
      </div>
      {error && (
        <p className="group-hint" role="alert">
          {renderUiMessage(error, locale)}
        </p>
      )}
    </>
  )
}
