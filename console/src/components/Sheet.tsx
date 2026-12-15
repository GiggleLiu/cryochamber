import { useLayoutEffect, useRef, type ReactNode } from 'react'
import { isTopBackHandler, registerBackHandler } from '../lib/backStack'
import { useAppStore } from '../store/appStore'
import { MiniCallBar } from './MiniCallBar'
import { ChevronLeft, Close } from './Icon'
import { useI18n } from '../lib/i18n'

/**
 * The full-screen sheet every secondary surface uses: Settings, Invite,
 * Controls, New chamber. One shell means one close affordance, one dialog
 * role, and one scroll container — the three things each of them was
 * otherwise re-deriving slightly differently.
 */
export function Sheet({
  title,
  label,
  onClose,
  children,
  footer,
  backLabel,
}: {
  title: ReactNode
  /** Accessible name of the dialog itself, e.g. "Chamber controls". */
  label: string
  onClose: () => void
  children: ReactNode
  footer?: ReactNode
  backLabel?: string
}) {
  const { t } = useI18n()
  const rootRef = useRef<HTMLDialogElement>(null)
  const closeRef = useRef<HTMLButtonElement>(null)
  const hasMiniCall = useAppStore(
    (s) => Boolean(s.activeCallChamberId && s.callMinimized && s.activeCallBarState),
  )
  // The Escape handler must call whatever onClose the parent passed *last*,
  // while the effect below runs only once. Every caller passes an inline
  // lambda, and the conversation re-renders on each SSE status event; keying
  // the effect on onClose re-ran it each time and refocused the Close button
  // out from under whatever the user was typing in.
  const onCloseRef = useRef(onClose)
  useLayoutEffect(() => {
    onCloseRef.current = onClose
  })
  // aria-modal promises modal behaviour: focus lands inside on open, and
  // Escape dismisses. Without both, the attribute only hides the page from
  // assistive tech while keyboard users are still stranded behind it. Both
  // are on-open concerns, so this runs once per mount.
  // Open before child passive effects measure controls such as the composer.
  useLayoutEffect(() => {
    const restoreTo = document.activeElement
    const dialog = rootRef.current
    // Native modality keeps Tab and pointer input out of underlying sheets.
    dialog?.showModal()
    closeRef.current?.focus()
    const backHandler = () => {
      onCloseRef.current()
      return true
    }
    const unregisterBack = registerBackHandler(backHandler)
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Escape' || e.defaultPrevented) return
      // Route Escape strictly by LIFO modal open order so an auto-expanded
      // CallOverlay (or stacked sheet) consumes Escape even when DOM order differs.
      if (!isTopBackHandler(backHandler)) return
      e.preventDefault()
      onCloseRef.current()
    }
    document.addEventListener('keydown', onKey)
    return () => {
      unregisterBack()
      document.removeEventListener('keydown', onKey)
      dialog?.close()
      // Where the focus came from is where it belongs when this closes —
      // otherwise a keyboard user lands back at the top of the document.
      if (restoreTo instanceof HTMLElement && document.contains(restoreTo)) restoreTo.focus()
    }
  }, [])
  return (
    <dialog
      className={`sheet${hasMiniCall ? ' has-mini-call' : ''}`}
      ref={rootRef}
      role="dialog"
      aria-label={label}
      aria-modal="true"
      onCancel={e => {
        e.preventDefault()
        e.stopPropagation()
        onCloseRef.current()
      }}
    >
      {hasMiniCall && <MiniCallBar />}
      <header className="topbar">
        <h2>{title}</h2>
        <button
          ref={closeRef}
          type="button"
          className={`icon-btn ${backLabel ? 'bar-start' : 'bar-end'}`}
          aria-label={backLabel ?? t('common.close')}
          onClick={onClose}
        >
          {backLabel ? <ChevronLeft /> : <Close />}
        </button>
      </header>
      <div className="sheet-scroll">{children}</div>
      {footer}
    </dialog>
  )
}
