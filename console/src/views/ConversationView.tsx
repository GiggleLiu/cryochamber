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
  useVoiceCallable,
  useVoiceEnabled,
} from '../store/appStore'
import { sortByKey } from '../api/hubClient'
import { ApiError, isUnauthorized } from '../api/types'
import { splitChamberKey } from '../lib/hubKeys'
import { MessageBody } from '../components/MessageBody'
import { CallRequestCard } from '../components/CallRequestCard'
import { CallSummaryCard } from '../components/CallSummaryCard'
import { Composer, hasSavedDraft } from '../components/Composer'
import { TranscriptSheet, type TranscriptState } from '../components/TranscriptSheet'
import {
  AlertCircle,
  ArrowDown,
  ChevronLeft,
  Dots,
  Keyboard,
  Message,
  Mic,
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
  const activeCallChamberId = useAppStore((s) => s.activeCallChamberId)
  const incomingCalls = useAppStore((s) => s.incomingCalls)
  const setCallMinimized = useAppStore((s) => s.setCallMinimized)
  const creds = useAppStore((s) => s.creds)
  const isOwner = useIsOwner(chamberId)
  const canAct = useCanAct(chamberId)
  const voiceEnabled = useVoiceEnabled(chamberId)
  const voiceCallable = useVoiceCallable(chamberId)
  const [composerOpen, setComposerOpen] = useState(() => hasSavedDraft(creds, chamberId))
  const [hasPendingUploads, setHasPendingUploads] = useState(false)
  const typeBtnRef = useRef<HTMLButtonElement>(null)
  const restoreTypeFocusRef = useRef(false)
  const [sheet, setSheet] = useState<'invite' | 'controls' | null>(null)
  const [transcriptSheet, setTranscriptSheet] = useState<TranscriptState | null>(null)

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
  const loadedOlderRef = useRef(false)
  const newestIdRef = useRef<string | null>(null)
  const prevOutboxCountRef = useRef(0)
  const loaded = messages !== undefined
  const historyLoaded = loadedChambers.includes(chamberId)
  const messageCount = messages?.length ?? 0
  const outboxCount = outbox?.length ?? 0

  // Flat room stream: sort messages chronologically; legacy thread replies (if
  // any exist in older mailboxes) still appear inline in time order.
  const streamMessages = useMemo(() => sortByKey([...(messages ?? [])]), [messages])
  const newestMessageId = streamMessages.at(-1)?.id ?? null
  const firstVisible = Math.max(0, streamMessages.length - visibleCount)
  const visibleMessages = streamMessages.slice(firstVisible)
  const activeCallHere = activeCallChamberId === chamberId

  // Derive active Answer strictly from the live incoming-call queue so stale
  // history snapshots can never resurrect an already-resolved ring.
  const activeRingHere = useMemo(
    () => incomingCalls.find((c) => c.chamberId === chamberId) ?? null,
    [incomingCalls, chamberId],
  )

  // Prefer the hub's authoritative `latestMissedCall` metadata; fall back to
  // loaded messages only when speaking to an older hub that omits it.
  const latestMissedCall = useMemo(() => {
    if (!chamber?.hasMissedCall || !isOwner) return null
    if (chamber.latestMissedCall?.requestId) {
      return {
        requestId: chamber.latestMissedCall.requestId,
        subject: chamber.latestMissedCall.subject,
      }
    }
    for (let i = streamMessages.length - 1; i >= 0; i -= 1) {
      const cr = streamMessages[i].callRequest
      if (cr && (cr.status === 'missed' || cr.status === 'declined')) {
        return { requestId: cr.request_id, subject: cr.subject }
      }
    }
    return null
  }, [chamber?.hasMissedCall, chamber?.latestMissedCall, isOwner, streamMessages])

  const handlePrimaryTalk = useCallback(() => {
    if (activeCallHere) {
      setCallMinimized(false)
      return
    }
    if (!voiceCallable) return
    if (activeRingHere && isOwner) {
      startCall(chamberId, { callRequestId: activeRingHere.requestId, callback: false })
      return
    }
    if (latestMissedCall && isOwner) {
      startCall(chamberId, { callRequestId: latestMissedCall.requestId, callback: true })
      return
    }
    startCall(chamberId)
  }, [
    activeCallHere,
    activeRingHere,
    chamberId,
    isOwner,
    latestMissedCall,
    setCallMinimized,
    startCall,
    voiceCallable,
  ])

  const handleComposerUserActivity = useCallback(() => {
    setComposerOpen(true)
  }, [])

  const collapseComposer = useCallback(() => {
    restoreTypeFocusRef.current = true
    setComposerOpen(false)
  }, [])

  useEffect(() => {
    if (!composerOpen && restoreTypeFocusRef.current) {
      restoreTypeFocusRef.current = false
      typeBtnRef.current?.focus()
    }
  }, [composerOpen])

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
      loadedOlderRef.current = true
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
    loadedOlderRef.current = false
    newestIdRef.current = null
    prevOutboxCountRef.current = 0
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
    if (messageCount === 0 || !newestMessageId) return
    const prevNewest = newestIdRef.current
    newestIdRef.current = newestMessageId
    // Only an append at the bottom (new latest message) should scroll or raise
    // the "New messages" pill — loading older pages at the top leaves it alone.
    if (prevNewest === newestMessageId) return
    if (pinnedRef.current) {
      scrollToLatest('auto')
    } else if (prevNewest !== null) {
      setHasNew(true)
    }
  }, [messageCount, newestMessageId, scrollToLatest])

  // Sending a new outbox message pins the user to the bottom so they see their
  // pending bubble immediately even if scrolled slightly up.
  useEffect(() => {
    const prev = prevOutboxCountRef.current
    prevOutboxCountRef.current = outboxCount
    if (outboxCount > prev) scrollToLatest('auto')
  }, [outboxCount, scrollToLatest])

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
        const preserveOlder = loadedOlderRef.current
        const preserved = useAppStore
          .getState()
          .setMessages(chamberId, page.messages, { preserveOlder })
        if (!preserveOlder || !preserved) {
          loadedOlderRef.current = false
          setNextPage(page.next)
        }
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
        <div className="topbar-title-group">
          <h1>
            <StatusDot running={chamber.running} agentRunning={chamber.agentRunning} />
            <span className="topbar-title-text">{chamber.name}</span>
          </h1>
          {voiceEnabled && (
            <span className="topbar-sub">
              {activeCallHere
                ? 'Live call in progress'
                : !voiceCallable
                  ? 'Offline — voice unavailable'
                  : chamber.agentRunning
                    ? 'Agent working · Voice ready'
                    : 'Voice ready 24/7'}
            </span>
          )}
        </div>
        <div className="topbar-actions">
          {voiceEnabled && (
            <button
              className={`icon-btn topbar-call-btn${activeCallHere ? ' is-live' : ''}`}
              aria-label={activeCallHere ? 'Return to call' : 'Call project agent'}
              disabled={!activeCallHere && !voiceCallable}
              onClick={handlePrimaryTalk}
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
              {voiceEnabled ? (
                <button
                  type="button"
                  className="empty-voice-orb"
                  aria-label={`Talk to ${chamber.name}`}
                  disabled={!activeCallHere && !voiceCallable}
                  onClick={handlePrimaryTalk}
                >
                  <Mic size={30} />
                </button>
              ) : (
                <Message size={40} />
              )}
              <h2>{voiceEnabled ? `Talk to ${chamber.name}` : 'No messages yet'}</h2>
              <p>
                {voiceEnabled
                  ? canAct
                    ? 'Start a live voice call about this project — or tap the keyboard below to send an async note.'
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

          {visibleMessages.map((m, i) => {
            const prev = visibleMessages[i - 1]
            const seconds = messageSeconds(m)
            const gap = !prev || seconds - messageSeconds(prev) >= GAP_SECONDS
            const isCallSummary = m.kind === 'call_summary'
            const isCallRequest = m.kind === 'call_request'
            const isCard = isCallSummary || isCallRequest
            const isSelf = !isCard && m.sender === selfName
            const grouped =
              !isCard &&
              !gap &&
              !!prev &&
              prev.kind !== 'call_summary' &&
              prev.kind !== 'call_request' &&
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
                  <CallSummaryCard
                    message={m}
                    fetchBlob={fetchBlob}
                    hubChamberId={hubChamberId}
                    onOpenTranscript={(title, relPath) => void openTranscript(title, relPath)}
                  />
                ) : isCallRequest ? (
                  <CallRequestCard
                    message={m}
                    fetchBlob={fetchBlob}
                    hubChamberId={hubChamberId}
                    canCallBack={voiceCallable && isOwner}
                    onCallBack={(requestId, callback) =>
                      startCall(chamberId, { callRequestId: requestId, callback })
                    }
                  />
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
                        <MessageBody source={m.body} fetchBlob={fetchBlob} chamberId={hubChamberId} />
                      </div>
                    </div>
                  </div>
                )}
              </Fragment>
            )
          })}

          {(outbox ?? []).map((o) => (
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
          {voiceEnabled && !composerOpen && (
            <div className="voice-room-dock">
              <button
                type="button"
                className={`voice-talk-hero${
                  activeCallHere
                    ? ' is-live'
                    : (activeRingHere || latestMissedCall) && isOwner
                      ? ' is-urgent'
                      : ''
                }`}
                disabled={!activeCallHere && !voiceCallable}
                onClick={handlePrimaryTalk}
              >
                {activeCallHere ? (
                  <>
                    <span className="voice-live-dot" aria-hidden="true" />
                    <span className="voice-talk-label">Return to call</span>
                  </>
                ) : activeRingHere && isOwner ? (
                  <>
                    <Phone size={20} />
                    <span className="voice-talk-label">Answer {chamber.name}</span>
                  </>
                ) : latestMissedCall && isOwner ? (
                  <>
                    <Phone size={20} />
                    <span className="voice-talk-label">Call back {chamber.name}</span>
                  </>
                ) : (
                  <>
                    <Mic size={20} />
                    <span className="voice-talk-label">Talk to {chamber.name}</span>
                  </>
                )}
              </button>
              <button
                ref={typeBtnRef}
                type="button"
                className={`voice-dock-secondary${hasPendingUploads ? ' has-pending' : ''}`}
                aria-label="Type a message"
                onClick={() => setComposerOpen(true)}
              >
                <Keyboard size={20} />
              </button>
            </div>
          )}
          {(!voiceEnabled || composerOpen) &&
            (chamber.running === false ? (
              <p className="asleep-note is-stopped" role="status">
                Chamber is not running — messages will wait in its inbox until it is started
              </p>
            ) : !chamber.agentRunning ? (
              <p className="asleep-note" role="status">
                {`Agent is asleep — messages will be read at the next wake${
                  chamber.nextWakeDisplay ? ` · ${chamber.nextWakeDisplay}` : ''
                }`}
              </p>
            ) : null)}
          {/* Keep Composer mounted while collapsed so in-flight uploads, queued
              attachments, and failed-upload Retry controls are never lost. */}
          <div className="composer-slot" hidden={voiceEnabled && !composerOpen}>
            <Composer
              chamberId={chamberId}
              onCall={voiceEnabled && (activeCallHere || voiceCallable) ? handlePrimaryTalk : undefined}
              onCollapse={voiceEnabled ? collapseComposer : undefined}
              autoFocus={voiceEnabled && composerOpen}
              visible={!voiceEnabled || composerOpen}
              onUserActivity={handleComposerUserActivity}
              onPendingUploadsChange={setHasPendingUploads}
            />
          </div>
        </>
      ) : (
        <div className="visitor-call-dock">
          {voiceEnabled ? (
            <button
              type="button"
              className={`visitor-call-hero${activeCallHere ? ' is-live' : ''}`}
              disabled={!activeCallHere && !voiceCallable}
              onClick={handlePrimaryTalk}
            >
              {activeCallHere ? (
                <>
                  <span className="voice-live-dot" aria-hidden="true" />
                  <span className="voice-talk-label">Return to call</span>
                </>
              ) : (
                <>
                  <Phone size={20} />
                  <span className="voice-talk-label">Call {chamber.name}</span>
                </>
              )}
            </button>
          ) : (
            <p className="visitor-readonly-note" role="status">
              Discuss-only link — voice calls are not enabled on this hub yet.
            </p>
          )}
        </div>
      )}

      {transcriptSheet && (
        <TranscriptSheet
          transcript={transcriptSheet}
          fetchBlob={fetchBlob}
          hubChamberId={hubChamberId}
          onClose={closeTranscript}
        />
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
