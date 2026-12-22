import { memo, useMemo, useState } from 'react'
import type { ChamberMessage } from '../api/types'
import { exactTimestamp } from '../lib/format'
import { useI18n } from '../lib/i18n'
import { MessageBody } from './MessageBody'
import { ChevronDown } from './Icon'

const MARKDOWN_LINK_RE = /\[[^\]]+\]\([^)]+\)/
const SYSTEM_NOTICE_KINDS = new Set(['fallback', 'notice', 'system'])

/** Identify chamber-authored system notices safely:
 * - Never matches inbound human messages (even if a human is named `cryochamber`).
 * - Prefers explicit server `kind` (`fallback`, `notice`, `system`) on outbox rows.
 * - Falls back to legacy v1 outbox rows with `from: cryochamber` only when no
 *   rich attachment/link markup would be hidden. */
export function isSystemNoticeMessage(message: ChamberMessage): boolean {
  if (message.direction !== 'outbox') return false
  if (message.kind === 'call_summary' || message.kind === 'call_request') return false
  if (message.kind) return SYSTEM_NOTICE_KINDS.has(message.kind)
  return message.sender === 'cryochamber' && !MARKDOWN_LINK_RE.test(message.body)
}

function firstLinePreview(source: string): { line: string; expandable: boolean } {
  const lines = source
    .split(/\r?\n/)
    .map((l) => l.trim())
    .filter(Boolean)
  const rawFirst = lines[0] ?? ''
  const cleaned = rawFirst.replace(/^#{1,6}\s+/, '').replace(/^[-*]\s+/, '').trim()
  const truncated = cleaned.length > 120 ? `${cleaned.slice(0, 119).trimEnd()}…` : cleaned
  const hasLinks = MARKDOWN_LINK_RE.test(source)
  return {
    line: truncated,
    expandable: lines.length > 1 || cleaned.length > 120 || hasLinks,
  }
}

/**
 * Compact muted timeline event row for chamber-authored system notices
 * (`fallback` / `notice` outbox rows), keeping crash/retry notices informative
 * without competing visually with real human ↔ agent conversation bubbles.
 */
export const SystemNoticeRow = memo(function SystemNoticeRow({
  message,
  fetchBlob,
  hubChamberId,
}: {
  message: ChamberMessage
  fetchBlob?: (url: string) => Promise<Blob>
  hubChamberId: string
}) {
  const { t } = useI18n()
  const [expanded, setExpanded] = useState(false)
  const title = useMemo(() => exactTimestamp(message), [message])
  const { line, expandable } = useMemo(() => firstLinePreview(message.body), [message.body])

  if (!expandable) {
    return (
      <div id={`thread-${message.id}`} className="system-notice-row" title={title}>
        <span className="system-notice-text">{line}</span>
      </div>
    )
  }

  return (
    <div
      id={`thread-${message.id}`}
      className={`system-notice-row is-expandable${expanded ? ' is-expanded' : ''}`}
      title={title}
    >
      <button
        type="button"
        className="system-notice-toggle"
        aria-expanded={expanded}
        aria-label={expanded ? t('conv.collapseSystemNotice') : t('conv.expandSystemNotice')}
        onClick={() => setExpanded((v) => !v)}
      >
        <span className="system-notice-text">{line}</span>
        <ChevronDown size={14} className="system-notice-chevron" />
      </button>
      {expanded && (
        <div className="system-notice-detail">
          <MessageBody source={message.body} fetchBlob={fetchBlob} chamberId={hubChamberId} />
        </div>
      )}
    </div>
  )
})
