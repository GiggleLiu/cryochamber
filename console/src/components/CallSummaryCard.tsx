import { memo, useEffect, useMemo, useRef, useState } from 'react'
import type { CallSummaryMeta, ChamberMessage } from '../api/types'
import { exactTimestamp, messageSeconds } from '../lib/format'
import { t as tr, useI18n, type Locale } from '../lib/i18n'
import { MessageBody } from './MessageBody'
import { ChevronDown, Phone } from './Icon'

export function formatCallDuration(secs: number): string {
  const m = Math.floor(secs / 60)
  const s = secs % 60
  if (m === 0) return `${s}s`
  if (s === 0) return `${m}m`
  return `${m}m ${s}s`
}

function classifySectionHeader(line: string): 'todos' | 'delegated' | 'other' | null {
  const mdHeading = /^#{1,4}\s+(.+)$/.exec(line)
  const boldHeading = /^\*\*([^*]+?)\*\*:?$/.exec(line)
  const raw = mdHeading?.[1] ?? boldHeading?.[1]
  if (!raw) return null
  const h = raw.replace(/:$/, '').trim().toLowerCase()
  if (h.includes('new todo') || h.includes('待办')) return 'todos'
  if (h.includes('delegat') || h.includes('派发') || h.includes('转交')) return 'delegated'
  return 'other'
}

/** Count structured TODO and delegated-task counts recorded on a call.
 * Prefers authoritative server-supplied `callMeta` counts when present, falling
 * back cleanly to Markdown section parsing (both `#` headings and `**bold:**`
 * fallback summary labels) for older hubs. `loggedTodoCount` only counts
 * confirmed scheduled TODOs (authoritative metadata or `#<id>` checklist rows),
 * never unscheduled prose action bullets from an LLM summary. */
export function extractCallSummaryHighlights(
  body: string,
  callMeta?: CallSummaryMeta,
): {
  todoCount: number
  loggedTodoCount: number
  delegatedCount: number
} {
  let section: 'none' | 'todos' | 'delegated' = 'none'
  let parsedTodos = 0
  let parsedLoggedTodos = 0
  let parsedDelegated = 0
  for (const rawLine of body.split(/\r?\n/)) {
    const line = rawLine.trim()
    const header = classifySectionHeader(line)
    if (header !== null) {
      section = header === 'other' ? 'none' : header
      continue
    }
    if (/^[-*+]\s+\S/.test(line) || /^\d+\.\s+\S/.test(line)) {
      if (section === 'todos') {
        parsedTodos += 1
        if (/^[-*+]\s+\[[ x~]\]\s+#\d+/i.test(line)) {
          parsedLoggedTodos += 1
        }
      } else if (section === 'delegated') {
        parsedDelegated += 1
      }
    }
  }
  const hasAuthoritativeTodos = typeof callMeta?.created_todos_count === 'number'
  const hasAuthoritativeDelegated = typeof callMeta?.delegated_tasks_count === 'number'
  return {
    todoCount: hasAuthoritativeTodos ? callMeta!.created_todos_count! : parsedTodos,
    loggedTodoCount: hasAuthoritativeTodos ? callMeta!.created_todos_count! : parsedLoggedTodos,
    delegatedCount: hasAuthoritativeDelegated ? callMeta!.delegated_tasks_count! : parsedDelegated,
  }
}

function formatCallReferenceStamp(message: ChamberMessage): string {
  const raw = message.callMeta?.started_at || message.timestamp
  const m = /^(\d{4}-\d{2}-\d{2})[T ](\d{2}:\d{2})/.exec(raw)
  if (m) return `${m[1]} ${m[2]}`
  const secs = messageSeconds(message)
  if (!Number.isFinite(secs) || secs <= 0) {
    return message.callMeta?.call_id ? `#${message.callMeta.call_id.slice(0, 8)}` : ''
  }
  const dt = new Date(secs * 1000)
  const yyyy = dt.getFullYear()
  const mo = String(dt.getMonth() + 1).padStart(2, '0')
  const dd = String(dt.getDate()).padStart(2, '0')
  const hh = String(dt.getHours()).padStart(2, '0')
  const mm = String(dt.getMinutes()).padStart(2, '0')
  return `${yyyy}-${mo}-${dd} ${hh}:${mm}`
}

function extractAgentCallTopic(subject?: string): string | null {
  if (!subject) return null
  const match = /^Agent call:\s*(.+?)(?:\s*\([^)]*\))?$/i.exec(subject.trim())
  const topic = match?.[1]?.trim()
  return topic ? topic : null
}

function isSameCaller(caller: string, selfName?: string): boolean {
  if (!selfName) return false
  return caller.trim().toLowerCase() === selfName.trim().toLowerCase()
}

export function callDisplayTitle(
  message: ChamberMessage,
  locale: Locale,
  selfName?: string,
): string {
  const topic = extractAgentCallTopic(message.subject)
  if (topic) return topic
  const caller = message.callMeta?.caller ?? message.sender
  if (isSameCaller(caller, selfName)) {
    return tr('callCard.voiceCall', undefined, locale)
  }
  return tr('callCard.voiceCallWith', { caller }, locale)
}

/** Build an editable Chat starter referencing a recorded call without auto-sending,
 * including the call date & start timestamp so different days never collide,
 * and only claiming TODOs were already logged when confirmed. */
export function buildCallFollowUpDraft(
  message: ChamberMessage,
  locale: Locale,
  selfName?: string,
): string {
  const caller = message.callMeta?.caller ?? message.sender
  const time = formatCallReferenceStamp(message)
  const { loggedTodoCount } = extractCallSummaryHighlights(message.body, message.callMeta)
  const topic = extractAgentCallTopic(message.subject)
  const selfCall = !topic && isSameCaller(caller, selfName)

  if (topic) {
    return loggedTodoCount > 0
      ? tr('callCard.followUpDraftTopicWithTodos', { topic, time, count: loggedTodoCount }, locale)
      : tr('callCard.followUpDraftTopic', { topic, time }, locale)
  }
  if (selfCall) {
    return loggedTodoCount > 0
      ? tr('callCard.followUpDraftSelfWithTodos', { time, count: loggedTodoCount }, locale)
      : tr('callCard.followUpDraftSelf', { time }, locale)
  }
  if (loggedTodoCount > 0) {
    return tr(
      'callCard.followUpDraftWithTodos',
      { caller, time, count: loggedTodoCount },
      locale,
    )
  }
  return tr('callCard.followUpDraft', { caller, time }, locale)
}

export const CallSummaryCard = memo(function CallSummaryCard({
  message,
  selfName,
  compact = false,
  fetchBlob,
  hubChamberId,
  onOpenTranscript,
  onFollowUp,
}: {
  message: ChamberMessage
  /** Current user's display name (`selfName`) so calls with self render as
   * "Voice call" instead of "Voice call with human". */
  selfName?: string
  /** When true (in Chat timeline), collapses by default into a sleek 1-line pill
   * that expands inline on tap. Workspace → Calls renders expanded (`false`). */
  compact?: boolean
  fetchBlob?: (url: string) => Promise<Blob>
  hubChamberId: string
  onOpenTranscript: (caller: string, relPath: string) => void
  onFollowUp?: (message: ChamberMessage) => void
}) {
  const { locale, t } = useI18n()
  const [expanded, setExpanded] = useState(!compact)
  const toggleBtnRef = useRef<HTMLButtonElement>(null)
  const pendingFocusRef = useRef(false)
  const duration = message.callMeta ? formatCallDuration(message.callMeta.duration_secs) : null
  const displayTitle = callDisplayTitle(message, locale, selfName)
  const { todoCount, delegatedCount } = useMemo(
    () => extractCallSummaryHighlights(message.body, message.callMeta),
    [message.body, message.callMeta],
  )
  const title = useMemo(() => exactTimestamp(message), [message])

  useEffect(() => {
    if (!pendingFocusRef.current) return
    pendingFocusRef.current = false
    toggleBtnRef.current?.focus()
  }, [expanded])

  function toggleExpanded(next: boolean) {
    pendingFocusRef.current = true
    setExpanded(next)
  }

  if (compact && !expanded) {
    const badges: string[] = []
    if (duration) badges.push(duration)
    if (todoCount > 0) badges.push(t('callCard.pillTodos', { count: todoCount }))
    if (delegatedCount > 0) badges.push(t('callCard.pillDelegated', { count: delegatedCount }))

    return (
      <div className="call-pill-wrap" title={title}>
        <button
          ref={toggleBtnRef}
          type="button"
          className="call-pill"
          aria-expanded="false"
          aria-label={t('callCard.expandPillAria', { title: displayTitle })}
          onClick={() => toggleExpanded(true)}
        >
          <span className="call-pill-icon" aria-hidden="true">
            <Phone size={14} />
          </span>
          <span className="call-pill-title">{displayTitle}</span>
          {badges.length > 0 && <span className="call-pill-meta">{badges.join(' · ')}</span>}
          <ChevronDown size={15} className="call-pill-chevron" />
        </button>
      </div>
    )
  }

  return (
    <article className="call-summary-card" title={title}>
      <header className="call-summary-head">
        <span className="call-summary-icon">
          <Phone size={15} />
        </span>
        <div className="call-summary-meta">
          <strong>{displayTitle}</strong>
          {duration && <span className="call-summary-duration">{duration}</span>}
          {!compact && <span className="call-summary-time">{title}</span>}
        </div>
        <div className="call-summary-actions">
          {message.callMeta?.transcript && (
            <button
              type="button"
              className="call-summary-transcript-btn"
              onClick={() =>
                onOpenTranscript(message.callMeta!.caller, message.callMeta!.transcript!)
              }
            >
              {t('callCard.transcript')}
            </button>
          )}
          {compact && (
            <button
              ref={toggleBtnRef}
              type="button"
              className="call-summary-collapse-btn"
              aria-expanded="true"
              aria-label={t('callCard.collapsePillAria')}
              onClick={() => toggleExpanded(false)}
            >
              <ChevronDown size={15} className="is-rotated" />
            </button>
          )}
        </div>
      </header>
      <div className="call-summary-body">
        <MessageBody source={message.body} fetchBlob={fetchBlob} chamberId={hubChamberId} />
      </div>
      {onFollowUp && (
        <footer className="call-summary-foot">
          <button
            type="button"
            className="call-summary-followup-btn"
            onClick={() => onFollowUp(message)}
          >
            {t('callCard.followUpInChat')}
          </button>
        </footer>
      )}
    </article>
  )
})
