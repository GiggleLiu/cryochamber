import { ThreadReplies } from '../components/ThreadReplies'
import type { ChamberMessage, ThreadSummary } from '../api/types'
import { accountKey } from '../lib/account'
import {
  Fragment,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from 'react'
import {
  ACCESS_REVOKED_NOTICE,
  selfNameFor,
  useAppStore,
  useCanAct,
  useIsOwner,
  useVoiceEnabled,
} from '../store/appStore'
import { sortByKey } from '../api/hubClient'
import { ApiError, isUnauthorized } from '../api/types'
import { splitChamberKey } from '../lib/hubKeys'
import { MessageBody } from '../components/MessageBody'
import { Composer } from '../components/Composer'
import { Sheet } from '../components/Sheet'
import {
  AlertCircle,
  ArrowDown,
  ChevronLeft,
  Dots,
  Message,
  Phone,
  UserPlus,
} from '../components/Icon'
import { StatusDot } from '../components/StatusDot'
import { exactTimestamp, initial, messageSeconds, separatorLabel, tileColor } from '../lib/format'
import { retryOutboxItem } from '../lib/outbox'
import { InviteSheet, inviteScopeFor } from './InviteSheet'
import { ControlsSheet } from './ControlsSheet'

/** Messages this far apart start a new time-stamped block. */
const GAP_SECONDS = 300
/** How far from the bottom still counts as "reading the newest messages". */
const PIN_SLACK_PX = 80
const PAGE = 100

function hasFinePointer(): boolean {
  return (
    typeof window.matchMedia === 'function' &&
    window.matchMedia('(hover: hover) and (pointer: fine)').matches
  )
}

function formatCallDuration(secs: number): string {
  const m = Math.floor(secs / 60)
  const s = secs % 60
  if (m === 0) return `${s}s`
  if (s === 0) return `${m}m`
  return `${m}m ${s}s`
}

/** True when the message carries genuinely wide block content (code, tables,
 * display math) that a hugging chat bubble would clip. Images, quotes, and
 * headings stay ordinary bubbles — they fit, and users expect the avatar and
 * alignment to stay put.
 *
 * Messages are markdown source, so the question is asked of the source: a
 * fence, a table row, or a display-math block. Every detector is anchored to a
 * line start, which is what keeps inline code, a pipe in prose, and "$5 and
 * $10" out of it. */
export function isRichMessage(content: string): boolean {
  return (
    /^\s{0,3}(```|~~~)/m.test(content) ||
    /^\s{0,3}\|/m.test(content) ||
    /^\s{0,3}\$\$/m.test(content)
  )
}

/** Mirrors the real message rows so nothing shifts when the stream arrives. */
function SkeletonThread() {
  return (
    <div className="skeleton-thread" aria-hidden="true">
      {(['w-1', 'w-3'] as const).map((w, i) => (
        <div className="skeleton-msg" key={i}>
          <div className="skeleton skeleton-avatar" />
          <div className={`skeleton skeleton-bubble ${w}`} />
        </div>
      ))}
      <div className="skeleton-msg skeleton-msg-self">
        <div className="skeleton skeleton-bubble w-2" />
      </div>
    </div>
  )
}

export function ConversationView({ chamberId }: { chamberId: string }) {
  const chamber = useAppStore((s) => s.chambers.find((c) => c.id === chamberId))
  const messages = useAppStore((s) => s.messagesByChamber[chamberId])
  const outbox = useAppStore((s) => s.outboxByChamber[chamberId])
  const loadedChambers = useAppStore((s) => s.loadedChambers)
  const selfName = useAppStore((s) => selfNameFor(s, chamberId))
  const client = useAppStore((s) => s.client)
  const mode = useAppStore((s) => s.mode)
  const navigate = useAppStore((s) => s.navigate)
  const startCall = useAppStore((s) => s.startCall)
  const isOwner = useIsOwner(chamberId)
  const canAct = useCanAct(chamberId)
  const voiceEnabled = useVoiceEnabled(chamberId)
  const [sheet, setSheet] = useState<'invite' | 'controls' | null>(null)
  const [transcriptSheet, setTranscriptSheet] = useState<{
    title: string
    body: string | null
    error: string | null
  } | null>(null)

  const fetchBlob = useMemo(
    () => (client ? (url: string) => client.fetchBlobFor(chamberId, url) : undefined),
    [client, chamberId],
  )
  const hubChamberId = useMemo(
    () => (mode === 'app' ? splitChamberKey(chamberId).chamberId : chamberId),
    [mode, chamberId],
  )
  const hubs = useAppStore((s) => s.hubs)
  const inviteScope = useMemo(
    () => inviteScopeFor({ mode, client, hubs }, chamberId),
    [mode, client, hubs, chamberId],
  )
  const [loadError, setLoadError] = useState<string | null>(null)
  const [retryToken, setRetryToken] = useState(0)
  const [showJump, setShowJump] = useState(false)
  const [hasNew, setHasNew] = useState(false)
  const [copiedMessageId, setCopiedMessageId] = useState<string | null>(null)
  const [canCopy] = useState(hasFinePointer)
  const [visibleCount, setVisibleCount] = useState(PAGE)
  const [nextPage, setNextPage] = useState<string | null>(null)
  const [loadingEarlier, setLoadingEarlier] = useState(false)
  const pageLoaded = useRef<string | null>(null)
  const activeChamber = useRef(chamberId)
  activeChamber.current = chamberId
  const scrollRef = useRef<HTMLDivElement>(null)
  const copyTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null)
  const prependHeightRef = useRef<number | null>(null)
  const transcriptReqRef = useRef(0)
  const pinnedRef = useRef(true)
  const loaded = messages !== undefined
  const historyLoaded = loadedChambers.includes(chamberId)
  const messageCount = messages?.length ?? 0

  const [threadState, setThreadState] = useState<{
    chamberId: string
    summaries: ThreadSummary[]
    available: boolean
  }>({ chamberId, summaries: [], available: false })
  const [threadError, setThreadError] = useState('')
  const [threadRetry, setThreadRetry] = useState(0)
  const [threadView, setThreadView] = useState<{
    chamberId: string
    root: ChamberMessage
  } | null>(null)
  const openThread = threadView?.chamberId === chamberId ? threadView.root : null
  const [readRevision, setReadRevision] = useState(0)
  const creds = useAppStore((s) => s.creds)
  const threadReadPrefix = `agent-console.thread-read.${creds ? accountKey(creds) : 'app'}.${chamberId}.`
  const summaries = threadState.chamberId === chamberId ? threadState.summaries : []
  const threadsAvailable = threadState.chamberId === chamberId && threadState.available

  useEffect(() => {
    setThreadView(null)
    setThreadError('')
  }, [chamberId])

  useEffect(() => {
    if (!client?.getThreads) return
    let active = true
    const timer = setTimeout(() => {
      void client.getThreads!(chamberId).then(
        (nextSummaries) => {
          if (active) {
            setThreadState({ chamberId, summaries: nextSummaries, available: true })
            setThreadError('')
          }
        },
        (e: unknown) => {
          if (active && !isUnauthorized(e) && !(e instanceof ApiError && e.status === 404)) {
            setThreadError('Could not refresh thread activity.')
          }
        },
      )
    }, 200)
    return () => {
      active = false
      clearTimeout(timer)
    }
  }, [client, chamberId, messages, threadRetry, historyLoaded])

  // Top-level room stream: keep call summaries and stream messages, keep thread
  // replies inside their thread sheet (so shared copies never duplicate them),
  // and ensure roots referenced by thread summaries remain openable.
  const streamMessages = useMemo(() => {
    const rows = new Map((messages ?? []).filter((m) => !m.threadId).map((m) => [m.id, m]))
    for (const summary of threadState.chamberId === chamberId ? threadState.summaries : []) {
      if (!rows.has(summary.root.id)) rows.set(summary.root.id, summary.root)
    }
    return sortByKey([...rows.values()])
  }, [messages, threadState, chamberId])
  const firstVisible = Math.max(0, streamMessages.length - visibleCount)
  const visibleMessages = streamMessages.slice(firstVisible)
  const unreadThreads = useMemo(
    () =>
      summaries.filter(
        (s) => s.latest > (localStorage.getItem(threadReadPrefix + s.root.id) ?? ''),
      ),
    [summaries, threadReadPrefix, readRevision],
  )
  const markThreadRead = useCallback(
    (latest: string) => {
      if (!openThread) return
      const key = threadReadPrefix + openThread.id
      if (latest > (localStorage.getItem(key) ?? '')) {
        localStorage.setItem(key, latest)
        setReadRevision((n) => n + 1)
      }
    },
    [openThread, threadReadPrefix],
  )
  function revealThread(id: string) {
    const root = streamMessages.find((m) => m.id === id)
    if (root) setThreadView({ chamberId, root })
  }
  function closeThread() {
    setThreadView(null)
    requestAnimationFrame(() => {
      if (document.activeElement === document.body) {
        scrollRef.current
          ?.closest('.conversation')
          ?.querySelector<HTMLTextAreaElement>('.composer textarea')
          ?.focus({ preventScroll: true })
      }
    })
  }

  const scrollToLatest = useCallback((behavior: ScrollBehavior = 'smooth') => {
    const el = scrollRef.current
    if (!el) return
    if (typeof el.scrollTo === 'function') {
      el.scrollTo({ top: el.scrollHeight, behavior })
    } else {
      el.scrollTop = el.scrollHeight
    }
    pinnedRef.current = true
    setShowJump(false)
    setHasNew(false)
  }, [])

  function onScroll() {
    const el = scrollRef.current
    if (!el) return
    const distance = el.scrollHeight - el.scrollTop - el.clientHeight
    const pinned = distance <= PIN_SLACK_PX
    pinnedRef.current = pinned
    setShowJump(!pinned)
    if (pinned) setHasNew(false)
  }

  async function revealEarlier() {
    const el = scrollRef.current
    if (firstVisible > 0) {
      if (el) prependHeightRef.current = el.scrollHeight
      setVisibleCount((count) => Math.min(streamMessages.length, count + PAGE))
      return
    }
    if (!client?.getMessagePage || !nextPage || loadingEarlier) return
    setLoadingEarlier(true)
    setLoadError(null)
    try {
      const page = await client.getMessagePage(chamberId, nextPage)
      if (activeChamber.current !== chamberId) return
      pinnedRef.current = false
      if (el) prependHeightRef.current = el.scrollHeight
      const current = useAppStore.getState().messagesByChamber[chamberId] ?? []
      useAppStore.getState().setMessages(chamberId, sortByKey([...page.messages, ...current]))
      setVisibleCount((count) => count + page.messages.length)
      setNextPage(page.next)
    } catch (error) {
      if (activeChamber.current !== chamberId) return
      if (error instanceof ApiError && (error.status === 403 || error.status === 404)) {
        useAppStore.getState().pruneChamber(chamberId, ACCESS_REVOKED_NOTICE)
      } else if (!isUnauthorized(error)) {
        setLoadError('Could not load earlier messages. Check your connection and try again.')
      }
    } finally {
      if (activeChamber.current === chamberId) setLoadingEarlier(false)
    }
  }

  function closeTranscript() {
    transcriptReqRef.current += 1
    setTranscriptSheet(null)
  }

  async function openTranscript(title: string, relPath: string) {
    if (!client) return
    const reqId = ++transcriptReqRef.current
    setTranscriptSheet({ title, body: null, error: null })
    const url = `/api/chambers/${encodeURIComponent(hubChamberId)}/file?path=${encodeURIComponent(relPath)}`
    try {
      const text = client.fetchTextFor
        ? await client.fetchTextFor(chamberId, url)
        : await (await client.fetchBlobFor(chamberId, url)).text()
      if (transcriptReqRef.current !== reqId || activeChamber.current !== chamberId) return
      setTranscriptSheet({ title, body: text, error: null })
    } catch (err) {
      if (transcriptReqRef.current !== reqId || activeChamber.current !== chamberId) return
      if (isUnauthorized(err)) return
      setTranscriptSheet({
        title,
        body: null,
        error: 'Could not load the call transcript. Check your connection and try again.',
      })
    }
  }

  useLayoutEffect(() => {
    const before = prependHeightRef.current
    const el = scrollRef.current
    if (before === null || !el) return
    el.scrollTop += el.scrollHeight - before
    prependHeightRef.current = null
  }, [visibleCount])

  useEffect(() => {
    prependHeightRef.current = null
    setVisibleCount(PAGE)
    setNextPage(null)
    pageLoaded.current = null
    setLoadingEarlier(false)
    transcriptReqRef.current += 1
    setTranscriptSheet(null)
  }, [chamberId])

  async function copyMessage(id: string, body: string) {
    if (!navigator.clipboard) return
    try {
      await navigator.clipboard.writeText(body)
      setCopiedMessageId(id)
      if (copyTimerRef.current !== null) clearTimeout(copyTimerRef.current)
      copyTimerRef.current = setTimeout(() => setCopiedMessageId(null), 1500)
    } catch {
      // Clipboard permission can be denied.
    }
  }

  useEffect(
    () => () => {
      if (copyTimerRef.current !== null) clearTimeout(copyTimerRef.current)
    },
    [],
  )

  useEffect(() => {
    pinnedRef.current = true
    setShowJump(false)
    setHasNew(false)
    scrollToLatest('auto')
  }, [chamberId, scrollToLatest])

  useEffect(() => {
    if (messageCount === 0) return
    if (pinnedRef.current) {
      scrollToLatest('auto')
    } else {
      setHasNew(true)
    }
  }, [messageCount, scrollToLatest])

  useEffect(() => {
    const el = scrollRef.current
    if (!el || typeof ResizeObserver === 'undefined') return
    const observer = new ResizeObserver(() => {
      if (pinnedRef.current) scrollToLatest('auto')
    })
    observer.observe(el)
    for (const child of Array.from(el.children)) observer.observe(child)
    return () => observer.disconnect()
  }, [messageCount, scrollToLatest])

  useEffect(() => {
    if (!client || !chamber || (historyLoaded && !client.getMessagePage)) return
    if (historyLoaded && pageLoaded.current === chamberId) return
    let cancelled = false
    setLoadError(null)
    const fetchPage = client.getMessagePage
      ? client.getMessagePage(chamberId)
      : client.getMessages(chamberId).then((msgs) => ({ messages: msgs, next: null }))
    fetchPage
      .then((page) => {
        if (cancelled) return
        pageLoaded.current = chamberId
        useAppStore.getState().setMessages(chamberId, page.messages)
        setNextPage(page.next)
      })
      .catch((e) => {
        if (cancelled) return
        if (isUnauthorized(e)) return
        if (e instanceof ApiError && (e.status === 403 || e.status === 404)) {
          useAppStore.getState().pruneChamber(chamberId, ACCESS_REVOKED_NOTICE)
          return
        }
        setLoadError(
          e instanceof ApiError && e.hubSaid
            ? e.message
            : 'Check your connection and try again.',
        )
      })
    return () => {
      cancelled = true
    }
  }, [client, chamber, historyLoaded, chamberId, retryToken])

  useEffect(() => {
    if (loaded) useAppStore.getState().markRead(chamberId)
  }, [chamberId, loaded, messageCount])

  useEffect(() => {
    if (chamber) return
    const current = useAppStore.getState().view
    if (current.name === 'conversation' && current.chamberId === chamberId) {
      navigate({ name: 'projects' }, { replace: true })
    }
  }, [chamber, chamberId, navigate])

  if (!chamber) return null

  return (
    <div className="conversation">
      <header className="topbar">
        <button
          className="icon-btn bar-start"
          aria-label="Back"
          onClick={() => navigate({ name: 'projects' })}
        >
          <ChevronLeft />
        </button>
        <h1>
          <StatusDot running={chamber.running} agentRunning={chamber.agentRunning} />
          <span className="topbar-title-text">{chamber.name}</span>
        </h1>
        <div className="topbar-actions">
          {voiceEnabled && (
            <button
              className="icon-btn topbar-call-btn"
              aria-label="Call project agent"
              onClick={() => startCall(chamberId)}
            >
              <Phone size={20} />
            </button>
          )}
          {isOwner && (
            <>
              <button className="icon-btn" aria-label="Invite" onClick={() => setSheet('invite')}>
                <UserPlus />
              </button>
              <button
                className="icon-btn"
                aria-label="Chamber controls"
                onClick={() => setSheet('controls')}
              >
                <Dots />
              </button>
            </>
          )}
        </div>
      </header>

      <div className="thread">
        <div className="message-scroll" ref={scrollRef} onScroll={onScroll}>
          {loadError && (
            <div className="alert" role="alert">
              <AlertCircle size={18} />
              <div className="alert-body">
                <strong>Couldn’t load this conversation.</strong>
                <p className="alert-detail">{loadError}</p>
                <button className="alert-action" onClick={() => setRetryToken((n) => n + 1)}>
                  Try again
                </button>
              </div>
            </div>
          )}

          {!loaded && !loadError && <SkeletonThread />}

          {loaded && messages.length === 0 && !loadError && (
            <div className="empty-state">
              {voiceEnabled ? <Phone size={40} /> : <Message size={40} />}
              <h2>{voiceEnabled ? `Talk to ${chamber.name}` : 'No messages yet'}</h2>
              <p>
                {voiceEnabled
                  ? canAct
                    ? 'Tap Call to discuss technical details by voice, or send a text instruction below.'
                    : 'Tap Call below to start a live voice call about this project.'
                  : 'Send the first instruction and this project’s agent picks it up.'}
              </p>
            </div>
          )}

          {(firstVisible > 0 || nextPage !== null) && (
            <button
              type="button"
              className="stream-reveal"
              onClick={revealEarlier}
              disabled={loadingEarlier}
            >
              {loadingEarlier
                ? 'Loading earlier messages…'
                : firstVisible > 0
                  ? `Earlier messages (${firstVisible})`
                  : 'Earlier messages'}
            </button>
          )}

          {threadError && (
            <p className="alert" role="alert">
              {threadError}{' '}
              <button onClick={() => setThreadRetry((n) => n + 1)}>Retry</button>
            </p>
          )}
          {unreadThreads.length > 0 && (
            <nav className="thread-activity" aria-label="New thread replies">
              <span>New replies</span>
              {unreadThreads.map((s) => (
                <button key={s.root.id} onClick={() => revealThread(s.root.id)}>
                  {s.root.subject || s.root.body.slice(0, 60)} · {s.count}
                </button>
              ))}
            </nav>
          )}

          {visibleMessages.map((m, i) => {
            const prev = visibleMessages[i - 1]
            const seconds = messageSeconds(m)
            const gap = !prev || seconds - messageSeconds(prev) >= GAP_SECONDS
            const isCallSummary = m.kind === 'call_summary'
            const isSelf = !isCallSummary && m.sender === selfName
            const grouped =
              !isCallSummary &&
              !gap &&
              !!prev &&
              prev.kind !== 'call_summary' &&
              prev.sender === m.sender
            const rich = isRichMessage(m.body)
            return (
              <Fragment key={m.id}>
                {gap && (
                  <div className="time-pill">
                    {separatorLabel(seconds, undefined, prev ? messageSeconds(prev) : undefined)}
                  </div>
                )}
                {isCallSummary ? (
                  <article className="call-summary-card" title={exactTimestamp(m)}>
                    <header className="call-summary-head">
                      <span className="call-summary-icon">
                        <Phone size={15} />
                      </span>
                      <div className="call-summary-meta">
                        <strong>
                          Voice call with {m.callMeta?.caller ?? m.sender}
                        </strong>
                        {m.callMeta && (
                          <span className="call-summary-duration">
                            {formatCallDuration(m.callMeta.duration_secs)}
                          </span>
                        )}
                      </div>
                      {m.callMeta?.transcript && (
                        <button
                          type="button"
                          className="call-summary-transcript-btn"
                          onClick={() =>
                            void openTranscript(
                              `Call with ${m.callMeta!.caller}`,
                              m.callMeta!.transcript!,
                            )
                          }
                        >
                          Transcript
                        </button>
                      )}
                    </header>
                    <div className="call-summary-body">
                      <MessageBody source={m.body} fetchBlob={fetchBlob} chamberId={hubChamberId} />
                    </div>
                  </article>
                ) : (
                  <div
                    id={`thread-${m.id}`}
                    className={
                      `msg-row ${isSelf ? 'msg-self' : 'msg-other'}` +
                      (grouped ? ' msg-grouped' : '') +
                      (rich ? ' msg-rich' : '')
                    }
                  >
                    <div
                      className={`avatar${grouped ? ' avatar-hidden' : ''}`}
                      style={{ background: tileColor(m.sender) }}
                      aria-hidden="true"
                    >
                      {initial(m.sender)}
                    </div>
                    <div className="msg-col">
                      {!isSelf && !grouped && <div className="sender-label">{m.sender}</div>}
                      <div className="bubble" title={exactTimestamp(m)}>
                        {canCopy && (
                          <button
                            type="button"
                            className="bubble-copy"
                            onClick={() => void copyMessage(m.id, m.body)}
                          >
                            {copiedMessageId === m.id ? 'Copied' : 'Copy'}
                          </button>
                        )}
                        {m.sharedFrom && (
                          <button
                            className="message-action shared-origin"
                            onClick={() => revealThread(m.sharedFrom!)}
                          >
                            Shared from thread ↗
                          </button>
                        )}
                        <MessageBody source={m.body} fetchBlob={fetchBlob} chamberId={hubChamberId} />
                      </div>
                      {threadsAvailable &&
                        !m.sharedFrom &&
                        (canAct || summaries.some((s) => s.root.id === m.id)) && (
                          <button
                            type="button"
                            className="message-action thread-toggle"
                            aria-haspopup="dialog"
                            onClick={() => revealThread(m.id)}
                          >
                            {summaries.some((s) => s.root.id === m.id)
                              ? `${summaries.find((s) => s.root.id === m.id)!.count} replies${
                                  unreadThreads.some((s) => s.root.id === m.id) ? ' · new' : ''
                                }`
                              : 'Reply in thread'}
                          </button>
                        )}
                    </div>
                  </div>
                )}
              </Fragment>
            )
          })}

          {(outbox ?? [])
            .filter((o) => !o.threadId)
            .map((o) => (
            <div className="msg-row msg-self msg-pending" key={o.clientId}>
              <div className="msg-col">
                <div className="bubble">
                  <MessageBody source={o.body} chamberId={hubChamberId} />
                </div>
                {o.state === 'sending' ? (
                  <div className="send-state">Sending…</div>
                ) : o.state === 'sent' ? (
                  <div className="send-state">Sent</div>
                ) : (
                  <button
                    className="send-state send-failed"
                    onClick={() => retryOutboxItem(o)}
                  >
                    Failed — tap to retry{o.error ? ` · ${o.error}` : ''}
                  </button>
                )}
              </div>
            </div>
          ))}
        </div>

        {showJump && (
          <button
            className={`jump-latest${hasNew ? ' has-new' : ''}`}
            onClick={() => scrollToLatest()}
          >
            <ArrowDown size={16} />
            {hasNew ? 'New messages' : 'Latest'}
          </button>
        )}
      </div>

      {canAct ? (
        <>
          {chamber.running === false ? (
            <p className="asleep-note is-stopped" role="status">
              Chamber is not running — messages will wait in its inbox until it is started
            </p>
          ) : !chamber.agentRunning ? (
            <p className="asleep-note" role="status">
              {`Agent is asleep — messages will be read at the next wake${
                chamber.nextWakeDisplay ? ` · ${chamber.nextWakeDisplay}` : ''
              }`}
            </p>
          ) : null}
          <Composer
            chamberId={chamberId}
            onCall={voiceEnabled ? () => startCall(chamberId) : undefined}
          />
        </>
      ) : (
        <div className="visitor-call-dock">
          {voiceEnabled ? (
            <button
              type="button"
              className="visitor-call-hero"
              onClick={() => startCall(chamberId)}
            >
              <Phone size={20} />
              <span>Call {chamber.name}</span>
            </button>
          ) : (
            <p className="visitor-readonly-note" role="status">
              Discuss-only link — voice calls are not enabled on this hub yet.
            </p>
          )}
        </div>
      )}

      {openThread && (
        <ThreadReplies
          key={`${chamberId}:${openThread.id}`}
          chamberId={chamberId}
          hubChamberId={hubChamberId}
          root={openThread}
          revision={`${summaries.find((s) => s.root.id === openThread.id)?.count ?? 0}:${summaries.find((s) => s.root.id === openThread.id)?.latest ?? ''}`}
          onRead={markThreadRead}
          onClose={closeThread}
        />
      )}

      {transcriptSheet && (
        <Sheet
          title={transcriptSheet.title}
          label="Call transcript"
          onClose={closeTranscript}
        >
          {transcriptSheet.error ? (
            <p className="alert" role="alert">
              <AlertCircle size={18} />
              <span className="alert-body">{transcriptSheet.error}</span>
            </p>
          ) : transcriptSheet.body === null ? (
            <p className="tab-empty">Loading transcript…</p>
          ) : (
            <div className="transcript-sheet-body">
              <MessageBody
                source={transcriptSheet.body}
                fetchBlob={fetchBlob}
                chamberId={hubChamberId}
              />
            </div>
          )}
        </Sheet>
      )}

      {sheet === 'invite' && (
        <InviteSheet
          chamberId={chamberId}
          chamberName={chamber.name}
          hub={inviteScope.hub}
          inviteBase={inviteScope.inviteBase}
          onClose={() => setSheet(null)}
        />
      )}

      {sheet === 'controls' && (
        <ControlsSheet
          chamberId={chamberId}
          chamberName={chamber.name}
          archived={chamber.archived}
          onClose={() => setSheet(null)}
        />
      )}
    </div>
  )
}
