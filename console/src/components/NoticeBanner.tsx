import type { ReactNode } from 'react'
import { useI18n } from '../lib/i18n'
import { AlertCircle } from './Icon'

export type NoticeTone = 'danger' | 'warn' | 'info' | 'success'

/**
 * Shared inline alert / warning / status banner primitive used across views,
 * sheets, forms, and the composer dock.
 */
export function NoticeBanner({
  tone = 'danger',
  role,
  title,
  action,
  onDismiss,
  compact = false,
  className,
  children,
}: {
  tone?: NoticeTone
  role?: 'alert' | 'status' | false
  title?: ReactNode
  action?: ReactNode
  onDismiss?: () => void
  compact?: boolean
  className?: string
  children: ReactNode
}) {
  const { t } = useI18n()
  const resolvedRole =
    role === false ? undefined : (role ?? (tone === 'danger' || tone === 'warn' ? 'alert' : 'status'))
  const classes = [
    'alert',
    tone !== 'danger' ? `is-${tone}` : '',
    compact ? 'is-compact' : '',
    className ?? '',
  ]
    .filter(Boolean)
    .join(' ')

  return (
    <div className={classes} role={resolvedRole}>
      <AlertCircle size={compact ? 16 : 18} />
      <div className="alert-body">
        {title && <strong>{title}</strong>}
        {children}
        {action}
      </div>
      {onDismiss && (
        <button
          type="button"
          className="alert-dismiss"
          aria-label={t('common.dismiss')}
          onClick={onDismiss}
        >
          ×
        </button>
      )}
    </div>
  )
}
