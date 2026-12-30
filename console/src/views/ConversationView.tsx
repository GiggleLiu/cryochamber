import {
  Fragment,
  memo,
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
  useAccessState,
  useAppStore,
  useIsOwner,
  useVoiceAgentPref,
  useVoiceAgents,
  useVoiceEnabled,
  useVoiceUnavailableReason,
  type VoiceUnavailableReason,
} from '../store/appStore'
import { sortByKey } from '../api/hubClient'
import { ApiError, isUnauthorized, messageKey, type ChamberMessage } from '../api/types'
import { rawChamberId, splitChamberKey } from '../lib/hubKeys'
import { MessageBody } from '../components/MessageBody'
import { CallThreadItem } from '../components/CallThreadItem'
import { buildCallFollowUpDraft } from '../components/CallSummaryCard'
import {
  Composer,
  hasSavedDraft,
  type ComposerTextMode,
  type VoiceDockProps,
} from '../components/Composer'
import { isSystemNoticeMessage, SystemNoticeRow } from '../components/SystemNoticeRow'
import { NoticeBanner } from '../components/NoticeBanner'
import { TranscriptSheet, type TranscriptState } from '../components/TranscriptSheet'
import {
  ArrowDown,
  Check,
  ChevronDown,
  ChevronLeft,
  Dots,
  Phone,
  Refresh,
  UserPlus,
} from '../components/Icon'
import { Sheet } from '../components/Sheet'
import { MAX_VISITOR_FEEDBACK_CHARS, useVisitorStream } from '../hooks/useVisitorStream'
import { StatusDot } from '../components/StatusDot'
import { exactTimestamp, initial, messageSeconds, separatorLabel, tileColor } from '../lib/format'
import { retryOutboxItem } from '../lib/outbox'
import { InviteSheet, inviteScopeFor } from './InviteSheet'
import { ChamberSettingsSheet, ChamberStatusSheet } from './ControlsSheet'
import { renderUiMessage, useI18n, useLanguagePref, type UiMessage } from '../lib/i18n'
import {
  formatVoiceAgentLanguages,
  preferredClientLanguages,
  resolveVoiceAgent,
} from '../lib/voiceAgent'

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
    /^\s{0,3}(?:\$\$|\\\[|\\begin\{)/m.test(content)
  )
}

/** Memoized chat message bubble row so scrolling, sheet toggles, copy state,
 * or unrelated chamber status updates never re-render untouched rows. */
const ChatMessageRow = memo(function ChatMessageRow({
  message,
  isSelf,
  grouped,
  hasNextGrouped,
  showTime,
  canCopy,
  isCopied,
  fetchBlob,
  hubChamberId,
  onCopy,
}: {
  message: ChamberMessage
  isSelf: boolean
  grouped: boolean
  hasNextGrouped: boolean
  showTime: boolean
  canCopy: boolean
  isCopied: boolean
  fetchBlob?: (url: string) => Promise<Blob>
  hubChamberId: string
  onCopy: (id: string, body: string) => void
}) {
  const { t } = useI18n()
  const rich = useMemo(() => isRichMessage(message.body), [message.body])
  const title = useMemo(() => exactTimestamp(message), [message])
  const bg = useMemo(() => tileColor(message.sender), [message.sender])
  const avatarText = useMemo(() => initial(message.sender), [message.sender])

  const shortTime = useMemo(() => {
    const match = /\b(\d{2}:\d{2})$/.exec(title)
    return match ? match[1] : ''
  }, [title])

  if (!isSelf) {
    return (
      <div
        id={`thread-${message.id}`}
        className={
          'msg-row msg-other' +
          (grouped ? ' msg-grouped' : '') +
          (hasNextGrouped ? ' msg-has-next' : '') +
          (rich ? ' msg-rich' : '')
        }
      >
        <div className={`msg-header${grouped ? ' is-grouped' : ''}`}>
          <div
            className={`avatar${grouped ? ' avatar-hidden' : ''}`}
            style={{ background: bg }}
            aria-hidden="true"
          >
            {avatarText}
          </div>
          {!grouped && <div className="sender-label">{message.sender}</div>}
          {!grouped && showTime && shortTime && (
            <time className="msg-time" dateTime={title}>
              {shortTime}
            </time>
          )}
        </div>
        <div className="msg-col">
          <div className="bubble" title={title}>
            <MessageBody source={message.body} fetchBlob={fetchBlob} chamberId={hubChamberId} />
          </div>
          {canCopy && (
            <div className="msg-actions">
              <button
                type="button"
                className={`bubble-copy${isCopied ? ' is-copied' : ''}`}
                onClick={() => onCopy(message.id, message.body)}
              >
                {isCopied ? t('common.copied') : t('common.copy')}
              </button>
            </div>
          )}
        </div>
      </div>
    )
  }

  return (
    <div
      id={`thread-${message.id}`}
      className={
        'msg-row msg-self' +
        (grouped ? ' msg-grouped' : '') +
        (hasNextGrouped ? ' msg-has-next' : '') +
        (rich ? ' msg-rich' : '')
      }
    >
      <div className="msg-col">
        <div className="bubble" title={title}>
          <MessageBody source={message.body} fetchBlob={fetchBlob} chamberId={hubChamberId} />
        </div>
        {canCopy && (
          <div className="msg-actions">
            <button
              type="button"
              className={`bubble-copy${isCopied ? ' is-copied' : ''}`}
              onClick={() => onCopy(message.id, message.body)}
            >
              {isCopied ? t('common.copied') : t('common.copy')}
            </button>
          </div>
        )}
      </div>
    </div>
  )
})

/** Mirrors the real message rows so nothing shifts when the stream arrives. */
function SkeletonThread() {
  return (
    <div className="skeleton-thread" aria-hidden="true">
      <div className="skeleton-msg skeleton-msg-other">
        <div className="skeleton-head">
          <div className="skeleton skeleton-avatar" />
          <div className="skeleton skeleton-name" />
        </div>
        <div className="skeleton skeleton-bubble w-3" />
      </div>
      <div className="skeleton-msg skeleton-msg-self">
        <div className="skeleton skeleton-bubble w-2" />
      </div>
      <div className="skeleton-msg skeleton-msg-other">
        <div className="skeleton-head">
          <div className="skeleton skeleton-avatar" />
          <div className="skeleton skeleton-name" />
        </div>
        <div className="skeleton skeleton-bubble w-1" />
      </div>
    </div>
  )
}

export function ConversationView({ chamberId }: { chamberId: string }) {
  const { locale, t } = useI18n()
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
  const updateChamberStatus = useAppStore((s) => s.updateChamberStatus)
  const creds = useAppStore((s) => s.creds)
  const isOwner = useIsOwner(chamberId)
  const accessState = useAccessState(chamberId)
  const isPendingAccess = accessState === 'pending'
  const isVisitor = accessState === 'visitor'
  const canAct = accessState === 'owner' || accessState === 'collaborator'
  const voiceEnabled = useVoiceEnabled(chamberId)
  const voiceUnavailableReason = useVoiceUnavailableReason(chamberId)
  const voiceAgents = useVoiceAgents(chamberId)
  const voiceAgentPref = useVoiceAgentPref(chamberId)
  const setVoiceAgentPref = useAppStore((s) => s.setVoiceAgentPref)
  const languagePref = useLanguagePref()
  const resolvedVoiceAgent = useMemo(
    () =>
      resolveVoiceAgent(voiceAgents, voiceAgentPref, preferredClientLanguages(languagePref)),
    [voiceAgents, voiceAgentPref, languagePref],
  )
  const [voiceWarning, setVoiceWarning] = useState<VoiceUnavailableReason | null>(null)
  const [composerOpen, setComposerOpen] = useState(() =>
    accessState === 'visitor' ? false : hasSavedDraft(creds, chamberId),
  )
  const [pendingDraftInsert, setPendingDraftInsert] = useState<{ id: number; text: string } | null>(
    null,
  )
  const draftInsertSeqRef = useRef(0)
  const [sheet, setSheet] = useState<'invite' | 'status' | 'settings' | 'voice-agent' | null>(null)
  const [transcriptSheet, setTranscriptSheet] = useState<TranscriptState | null>(null)

  const fetchBlob = useMemo(
    () => (client ? (url: string) => client.fetchBlobFor(chamberId, url) : undefined),
    [client, chamberId],
  )
  const hubChamberId = useMemo(
    () => rawChamberId(mode, chamberId),
    [mode, chamberId],
  )
  const hubs = useAppStore((s) => s.hubs)
  const inviteScope = useMemo(
    () => inviteScopeFor({ mode, client, hubs }, chamberId),
    [mode, client, hubs, chamberId],
  )
  const [loadError, setLoadError] = useState<UiMessage | null>(null)
  const [failedLoadKind, setFailedLoadKind] = useState<'initial' | 'earlier' | null>(null)
  const [retryToken, setRetryToken] = useState(0)
  const [reconcileToken, setReconcileToken] = useState(0)
  const [showJump, setShowJump] = useState(false)
  const [hasNew, setHasNew] = useState(false)
  const [copiedMessageId, setCopiedMessageId] = useState<string | null>(null)
  const [canCopy] = useState(hasFinePointer)
  const [visibleCount, setVisibleCount] = useState(PAGE)
  const [loadingEarlier, setLoadingEarlier] = useState(false)
  const nextPage = useAppStore((s) => s.nextPageByChamber[chamberId] ?? null)
  const chamberExists = chamber !== undefined
  const hubId = useMemo(() => splitChamberKey(chamberId).hubId, [chamberId])
  const hubEpoch = useAppStore((s) => s.hubEpochByHub[hubId] ?? 0)
  const fetchedCurrentEpoch = useAppStore(
    (s) => s.fetchedEpochByChamber[chamberId] === (s.hubEpochByHub[hubId] ?? 0),
  )
  const hasUnconfirmedSend = useAppStore(
    (s) => Object.keys(s.unconfirmedSentSeqByChamber[chamberId] ?? {}).length > 0,
  )
  const latestUnconfirmedSendSeq = useAppStore((s) => {
    const map = s.unconfirmedSentSeqByChamber[chamberId]
    if (!map) return 0
    let max = 0
    for (const seq of Object.values(map)) {
      if (seq > max) max = seq
    }
    return max
  })
  const mountedRef = useRef(true)
  const activeChamber = useRef(chamberId)
  activeChamber.current = chamberId
  const scrollRef = useRef<HTMLDivElement>(null)
  const resizeObserverRef = useRef<ResizeObserver | null>(null)
  const observedChildrenRef = useRef<Set<Element>>(new Set())
  const chamberRef = useRef(chamber)
  chamberRef.current = chamber
  const clientRef = useRef(client)
  clientRef.current = client
  const copyTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null)
  const prependHeightRef = useRef<number | null>(null)
  const earlierReqIdRef = useRef(0)
  const consumedRetryRef = useRef(0)
  const historyFetchInFlightRef = useRef(false)
  const lastTriggeredSendSeqRef = useRef(0)
  const transcriptReqRef = useRef(0)
  const pinnedRef = useRef(true)
  const newestIdRef = useRef<string | null>(null)
  const prevOutboxCountRef = useRef(0)
  const loaded = messages !== undefined
  const historyLoaded = loadedChambers.includes(chamberId)
  const hasUnresolvedSentOutbox = Boolean(outbox?.some((o) => o.state === 'sent'))
  const needsHistoryFetch = !historyLoaded || hasUnresolvedSentOutbox || hasUnconfirmedSend
  const messageCount = messages?.length ?? 0
  const outboxCount = outbox?.length ?? 0

  const activeCallHere = activeCallChamberId === chamberId
  const visitorStream = useVisitorStream({
    chamberId,
    enabled: isVisitor,
    activeCallHere,
    selfName,
  })

  // Flat room stream: messages from appStore are already sorted by messageKey;
  // check linearly before allocating/sorting so steady-state renders are O(n) zero-alloc.
  // Discuss Visitors receive ONLY their isolated private stream (own calls + own feedback).
  const streamMessages = useMemo(() => {
    if (isVisitor) return visitorStream.messages
    const list = messages ?? []
    for (let i = 1; i < list.length; i += 1) {
      if (messageKey(list[i - 1]) > messageKey(list[i])) {
        return sortByKey([...list])
      }
    }
    return list
  }, [isVisitor, messages, visitorStream.messages])
  const newestMessage = streamMessages.at(-1)
  const newestMessageId = newestMessage?.id ?? null
  const newestMessageKey = newestMessage ? messageKey(newestMessage) : ''
  const firstVisible = Math.max(0, streamMessages.length - visibleCount)
  const visibleMessages = useMemo(
    () => (firstVisible === 0 ? streamMessages : streamMessages.slice(firstVisible)),
    [streamMessages, firstVisible],
  )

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
      setVoiceWarning(null)
      setCallMinimized(false)
      return
    }
    if (voiceUnavailableReason) {
      setVoiceWarning(voiceUnavailableReason)
      return
    }
    setVoiceWarning(null)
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
    voiceUnavailableReason,
  ])

  const handleComposerUserActivity = useCallback(() => {
    setComposerOpen(true)
  }, [])

  const handleDockModeChange = useCallback((voiceMode: boolean) => {
    setComposerOpen(!voiceMode)
    if (!voiceMode) setVoiceWarning(null)
  }, [])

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
    if (pinned === pinnedRef.current) return
    pinnedRef.current = pinned
    setShowJump(!pinned)
    if (pinned) setHasNew(false)
  }

  async function fetchEarlierPage(opts?: { adjustScroll?: boolean }) {
    const reqClient = client
    const getMessagePage = reqClient?.getMessagePage
    if (!reqClient || !getMessagePage || !nextPage || loadingEarlier || !fetchedCurrentEpoch) return
    const adjustScroll = opts?.adjustScroll === true
    const el = adjustScroll ? scrollRef.current : null
    const reqChamberId = chamberId
    const reqCursor = nextPage
    const reqEpoch = useAppStore.getState().hubEpochByHub[hubId] ?? 0
    const reqId = ++earlierReqIdRef.current
    const isStaleEarlier = () => {
      const state = useAppStore.getState()
      return (
        !mountedRef.current ||
        activeChamber.current !== reqChamberId ||
        earlierReqIdRef.current !== reqId ||
        state.client !== reqClient ||
        (state.hubEpochByHub[hubId] ?? 0) !== reqEpoch ||
        state.fetchedEpochByChamber[reqChamberId] !== reqEpoch ||
        (state.nextPageByChamber[reqChamberId] ?? null) !== reqCursor
      )
    }
    setLoadingEarlier(true)
    setLoadError(null)
    setFailedLoadKind(null)
    try {
      const page = await getMessagePage.call(reqClient, reqChamberId, reqCursor)
      // Reject responses after unmount, navigation, logout/credential swap, or reconnect
      // BEFORE mutating scroll pin state or committing to the store.
      if (isStaleEarlier()) return
      if (el) prependHeightRef.current = el.scrollHeight
      const committed = useAppStore
        .getState()
        .prependOlderMessages(reqChamberId, page.messages, page.next, {
          hubEpoch: reqEpoch,
          cursor: reqCursor,
        })
      if (committed) {
        if (adjustScroll) {
          pinnedRef.current = false
          setVisibleCount((count) => count + page.messages.length)
        }
      } else {
        prependHeightRef.current = null
      }
    } catch (error) {
      if (isStaleEarlier()) return
      if (error instanceof ApiError && (error.status === 403 || error.status === 404)) {
        useAppStore.getState().pruneChamber(reqChamberId, ACCESS_REVOKED_NOTICE)
      } else if (!isUnauthorized(error)) {
        setFailedLoadKind('earlier')
        setLoadError({ key: 'conv.loadEarlierError' })
      }
    } finally {
      if (mountedRef.current && earlierReqIdRef.current === reqId) setLoadingEarlier(false)
    }
  }

  async function revealEarlier() {
    const el = scrollRef.current
    if (firstVisible > 0) {
      if (el) prependHeightRef.current = el.scrollHeight
      setVisibleCount((count) => Math.min(streamMessages.length, count + PAGE))
      return
    }
    await fetchEarlierPage({ adjustScroll: true })
  }

  function retryHistoryLoad() {
    if (failedLoadKind === 'earlier') {
      void fetchEarlierPage({ adjustScroll: sheet === null && firstVisible === 0 })
    } else {
      setRetryToken((n) => n + 1)
    }
  }

  function closeTranscript() {
    transcriptReqRef.current += 1
    setTranscriptSheet(null)
  }

  const openTranscriptUrl = useCallback(
    async (caller: string, url: string) => {
      const activeClient = clientRef.current
      if (!activeClient) return
      const reqId = ++transcriptReqRef.current
      const isSelfCaller =
        Boolean(selfName) &&
        caller.trim().toLowerCase() === selfName.trim().toLowerCase()
      setTranscriptSheet({ caller, isSelf: isSelfCaller, body: null, error: null })
      try {
        const text = activeClient.fetchTextFor
          ? await activeClient.fetchTextFor(chamberId, url)
          : await (await activeClient.fetchBlobFor(chamberId, url)).text()
        if (transcriptReqRef.current !== reqId || activeChamber.current !== chamberId) return
        setTranscriptSheet({ caller, isSelf: isSelfCaller, body: text, error: null })
      } catch (err) {
        if (transcriptReqRef.current !== reqId || activeChamber.current !== chamberId) return
        if (isUnauthorized(err)) return
        setTranscriptSheet({
          caller,
          isSelf: isSelfCaller,
          body: null,
          error: { key: 'conv.loadTranscriptError' },
        })
      }
    },
    [chamberId, selfName],
  )

  const handleOpenTranscript = useCallback(
    (caller: string, relPath: string) => {
      const url = `/api/chambers/${encodeURIComponent(hubChamberId)}/file?path=${encodeURIComponent(relPath)}`
      void openTranscriptUrl(caller, url)
    },
    [hubChamberId, openTranscriptUrl],
  )

  const handleOpenVisitorTranscript = useCallback(
    (caller: string, callId: string) => {
      const url = `/api/chambers/${encodeURIComponent(hubChamberId)}/my-calls/${encodeURIComponent(callId)}/transcript`
      void openTranscriptUrl(caller, url)
    },
    [hubChamberId, openTranscriptUrl],
  )

  const handleFollowUpCall = useCallback(
    (message: ChamberMessage) => {
      if (!canAct) return
      const text = buildCallFollowUpDraft(message, locale, selfName)
      setSheet(null)
      setComposerOpen(true)
      setPendingDraftInsert({ id: ++draftInsertSeqRef.current, text })
    },
    [canAct, locale, selfName],
  )

  const handleCallBack = useCallback(
    (requestId: string, callback: boolean) => {
      if (voiceUnavailableReason) {
        setSheet(null)
        setVoiceWarning(voiceUnavailableReason)
        return
      }
      setVoiceWarning(null)
      startCall(chamberId, { callRequestId: requestId, callback })
    },
    [chamberId, startCall, voiceUnavailableReason],
  )

  const handleDismissMissed = useCallback(
    (requestId: string) => {
      const current = chamberRef.current
      if (current) {
        updateChamberStatus([{ ...current, hasMissedCall: false, latestMissedCall: null }])
      }
      void clientRef.current?.dismissCallRequest?.(chamberId, requestId).catch(() => {})
    },
    [chamberId, updateChamberStatus],
  )

  useLayoutEffect(() => {
    const before = prependHeightRef.current
    const el = scrollRef.current
    if (before === null || !el) return
    el.scrollTop += el.scrollHeight - before
    prependHeightRef.current = null
  }, [visibleCount])

  useEffect(() => {
    mountedRef.current = true
    return () => {
      mountedRef.current = false
    }
  }, [])

  useEffect(() => {
    prependHeightRef.current = null
    newestIdRef.current = null
    prevOutboxCountRef.current = 0
    setVisibleCount(PAGE)
    setLoadingEarlier(false)
    setLoadError(null)
    setFailedLoadKind(null)
    transcriptReqRef.current += 1
    setTranscriptSheet(null)
    setPendingDraftInsert(null)
    setVoiceWarning(null)
    setComposerOpen(isVisitor ? false : hasSavedDraft(useAppStore.getState().creds, chamberId))
  }, [chamberId, isVisitor])

  useEffect(() => {
    if (voiceUnavailableReason === null) setVoiceWarning(null)
  }, [voiceUnavailableReason])

  const copyMessage = useCallback((id: string, body: string) => {
    if (!navigator.clipboard) return
    void navigator.clipboard
      .writeText(body)
      .then(() => {
        setCopiedMessageId(id)
        if (copyTimerRef.current !== null) clearTimeout(copyTimerRef.current)
        copyTimerRef.current = setTimeout(() => setCopiedMessageId(null), 1500)
      })
      .catch(() => {
        // Clipboard permission can be denied.
      })
  }, [])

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

  const displayedMessageCount = streamMessages.length

  useEffect(() => {
    if (isPendingAccess || displayedMessageCount === 0 || !newestMessageId) return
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
  }, [displayedMessageCount, newestMessageId, isPendingAccess, scrollToLatest])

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
    resizeObserverRef.current = observer
    observedChildrenRef.current = new Set()
    observer.observe(el)
    return () => {
      observer.disconnect()
      resizeObserverRef.current = null
      observedChildrenRef.current.clear()
    }
  }, [chamberId, isPendingAccess, scrollToLatest])

  useEffect(() => {
    const el = scrollRef.current
    const observer = resizeObserverRef.current
    if (!el || !observer) return
    const current = new Set(Array.from(el.children))
    const observed = observedChildrenRef.current
    for (const prev of Array.from(observed)) {
      if (!current.has(prev)) {
        observer.unobserve(prev)
        observed.delete(prev)
      }
    }
    for (const child of current) {
      if (!observed.has(child)) {
        observed.add(child)
        observer.observe(child)
      }
    }
  }, [visibleMessages, outbox, isPendingAccess])

  // Reset in-flight older-page loading state whenever the active chamber,
  // client, or hub registration generation changes.
  useEffect(() => {
    earlierReqIdRef.current += 1
    lastTriggeredSendSeqRef.current = 0
    setLoadingEarlier(false)
  }, [chamberId, client, hubEpoch])

  // Clear obsolete reconciliation errors once SSE confirms the pending outbox
  // item and no history fetch is still needed.
  useEffect(() => {
    if (failedLoadKind === 'initial' && !needsHistoryFetch) {
      setLoadError(null)
      setFailedLoadKind(null)
    }
  }, [failedLoadKind, needsHistoryFetch])

  useEffect(() => {
    const isExplicitRetry = retryToken !== consumedRetryRef.current
    if (!client || !chamberExists || !canAct || (!needsHistoryFetch && !isExplicitRetry)) return
    consumedRetryRef.current = retryToken
    let cancelled = false
    const reqClient = client
    const reqEpoch = hubEpoch
    const fetchStartedSeq = useAppStore.getState().liveMessageSeq
    const fetchStartedSendSeq = useAppStore.getState().sendAckSeq
    historyFetchInFlightRef.current = true
    lastTriggeredSendSeqRef.current = Math.max(
      lastTriggeredSendSeqRef.current,
      fetchStartedSendSeq,
    )
    const maxUnconfirmedSeq = () => {
      const map = useAppStore.getState().unconfirmedSentSeqByChamber[chamberId]
      if (!map) return 0
      let max = 0
      for (const seq of Object.values(map)) {
        if (seq > max) max = seq
      }
      return max
    }
    setLoadError(null)
    setFailedLoadKind(null)
    const fetchPage = reqClient.getMessagePage
      ? reqClient.getMessagePage(chamberId)
      : reqClient.getMessages(chamberId).then((msgs) => ({ messages: msgs, next: null }))
    fetchPage
      .then((page) => {
        if (
          cancelled ||
          !mountedRef.current ||
          useAppStore.getState().client !== reqClient ||
          (useAppStore.getState().hubEpochByHub[hubId] ?? 0) !== reqEpoch
        ) {
          return
        }
        historyFetchInFlightRef.current = false
        useAppStore.getState().setMessages(chamberId, page.messages, {
          preserveOlder: useAppStore.getState().loadedOlderChambers.includes(chamberId),
          nextPage: page.next,
          fetchStartedSeq,
          fetchStartedSendSeq,
        })
        // If another send was accepted while this snapshot was in flight and
        // still has not been confirmed by SSE or REST, run one trailing fetch.
        const nextSeq = maxUnconfirmedSeq()
        if (nextSeq > fetchStartedSendSeq) {
          lastTriggeredSendSeqRef.current = nextSeq
          setReconcileToken((n) => n + 1)
        }
      })
      .catch((e) => {
        if (
          cancelled ||
          !mountedRef.current ||
          useAppStore.getState().client !== reqClient ||
          (useAppStore.getState().hubEpochByHub[hubId] ?? 0) !== reqEpoch
        ) {
          return
        }
        historyFetchInFlightRef.current = false
        if (isUnauthorized(e)) return
        if (e instanceof ApiError && (e.status === 403 || e.status === 404)) {
          useAppStore.getState().pruneChamber(chamberId, ACCESS_REVOKED_NOTICE)
          return
        }
        // If a newer send was accepted while this failed fetch was in flight,
        // run one trailing reconciliation for it instead of stranding it.
        const nextSeq = maxUnconfirmedSeq()
        if (nextSeq > fetchStartedSendSeq) {
          lastTriggeredSendSeqRef.current = nextSeq
          setReconcileToken((n) => n + 1)
          return
        }
        setFailedLoadKind('initial')
        setLoadError(
          e instanceof ApiError && e.hubSaid
            ? { raw: e.message }
            : { key: 'conv.loadErrorDetail' },
        )
      })
    return () => {
      cancelled = true
      historyFetchInFlightRef.current = false
    }
  }, [
    client,
    chamberExists,
    canAct,
    needsHistoryFetch,
    hubId,
    hubEpoch,
    chamberId,
    retryToken,
    reconcileToken,
  ])

  // Must run AFTER the history fetch effect so a send that already triggered
  // the fetch via `needsHistoryFetch` sets `historyFetchInFlightRef` first;
  // only schedules a reconciliation when no fetch is running (e.g. REST loaded
  // while SSE is still connecting, so `needsHistoryFetch` was already true).
  useEffect(() => {
    if (latestUnconfirmedSendSeq <= lastTriggeredSendSeqRef.current) return
    if (historyFetchInFlightRef.current) return
    lastTriggeredSendSeqRef.current = latestUnconfirmedSendSeq
    setReconcileToken((n) => n + 1)
  }, [latestUnconfirmedSendSeq])

  useEffect(() => {
    if (canAct && loaded) useAppStore.getState().markRead(chamberId)
  }, [canAct, chamberId, loaded, messageCount, newestMessageKey])

  useEffect(() => {
    if (chamber) return
    const current = useAppStore.getState().view
    if (current.name === 'conversation' && current.chamberId === chamberId) {
      navigate({ name: 'projects' }, { replace: true })
    }
  }, [chamber, chamberId, navigate])

  const visitorTextMode = useMemo<ComposerTextMode | undefined>(() => {
    if (!isVisitor || !visitorStream.canSubmitFeedback) return undefined
    return {
      onSubmit: visitorStream.submitFeedback,
      maxChars: MAX_VISITOR_FEEDBACK_CHARS,
      inputLabel: t('visitor.feedbackLabel'),
      placeholder: t('visitor.feedbackPlaceholder'),
      submitLabel: t('visitor.feedbackSubmit'),
      allowAttachments: false,
      sentMessage: { key: 'visitor.feedbackSent' },
      tooLongMessage: {
        key: 'visitor.feedbackTooLong',
        vars: { max: MAX_VISITOR_FEEDBACK_CHARS },
      },
      errorFallbackMessage: { key: 'visitor.feedbackError' },
    }
  }, [isVisitor, t, visitorStream.canSubmitFeedback, visitorStream.submitFeedback])

  if (!chamber) return null

  const voiceDock: VoiceDockProps = {
    active: !composerOpen,
    label: activeCallHere
      ? t('conv.returnToCall')
      : activeRingHere && isOwner
        ? t('conv.answer')
        : latestMissedCall && isOwner
          ? t('conv.callBack')
          : t('conv.call'),
    ariaLabel: activeCallHere
      ? t('conv.returnToCall')
      : activeRingHere && isOwner
        ? t('conv.answerChamber', { name: chamber.name })
        : latestMissedCall && isOwner
          ? t('conv.callBackChamber', { name: chamber.name })
          : t('conv.callChamber', { name: chamber.name }),
    variant: activeCallHere
      ? 'live'
      : (activeRingHere || latestMissedCall) && isOwner
        ? 'urgent'
        : 'default',
    canSwitchToKeyboard: isVisitor ? visitorStream.canSubmitFeedback : true,
    warning: voiceWarning,
    onDismissWarning: () => setVoiceWarning(null),
    ...(voiceAgents.length > 1 && resolvedVoiceAgent.agent
      ? {
          voiceAgent: {
            label: resolvedVoiceAgent.agent.name,
            ariaLabel: t('voice.agentPickerAria', { name: resolvedVoiceAgent.agent.name }),
            onClick: () => setSheet('voice-agent'),
          },
        }
      : {}),
    onCall: handlePrimaryTalk,
    onModeChange: handleDockModeChange,
  }

  const streamLoaded = isVisitor
    ? !visitorStream.loading || visitorStream.messages.length > 0
    : loaded
  const streamError: UiMessage | null = isVisitor
    ? visitorStream.error
      ? { key: 'visitor.callsLoadError' }
      : null
    : loadError
  const retryStream = isVisitor ? () => void visitorStream.refresh() : retryHistoryLoad

  const openFeedbackCount = isOwner ? (chamber.openFeedbackCount ?? 0) : 0
  const topbarSubtext = !canAct
    ? activeCallHere
      ? t('conv.voiceInProgress')
      : voiceUnavailableReason === 'offline'
        ? t('conv.voiceOffline')
        : !voiceEnabled
          ? t('conv.voiceUnavailable')
          : t('conv.voiceReady')
    : activeCallHere
      ? t('conv.voiceInProgress')
      : voiceUnavailableReason === 'offline'
        ? t('conv.voiceOffline')
        : chamber.archived
          ? t('controls.state.Archived')
          : chamber.running === false
            ? t('controls.state.Stopped')
            : chamber.agentRunning
              ? voiceEnabled
                ? t('conv.voiceAgentWorking')
                : t('controls.state.Working')
              : voiceEnabled
                ? t('conv.voiceReady')
                : chamber.nextWakeDisplay
                  ? `${t('controls.state.Asleep')} · ${chamber.nextWakeDisplay}`
                  : t('controls.state.Asleep')

  return (
    <div className="conversation">
      <header className="topbar">
        <button
          className="icon-btn bar-start"
          aria-label={t('common.back')}
          onClick={() => navigate({ name: 'projects' })}
        >
          <ChevronLeft />
        </button>
        <h1 className="topbar-title-group">
          {canAct ? (
            <button
              type="button"
              className="topbar-status-btn"
              aria-label={
                openFeedbackCount > 0
                  ? t('conv.statusAriaWithFeedback', {
                      name: chamber.name,
                      count: openFeedbackCount,
                    })
                  : t('conv.statusAria', { name: chamber.name })
              }
              onClick={() => setSheet('status')}
            >
              <span className="topbar-title-row">
                <StatusDot running={chamber.running} agentRunning={chamber.agentRunning} />
                <span className="topbar-title-text">{chamber.name}</span>
                <ChevronDown size={14} className="topbar-status-chevron" />
                {openFeedbackCount > 0 && (
                  <span className="topbar-feedback-badge" aria-hidden="true">
                    {openFeedbackCount > 9 ? '9+' : openFeedbackCount}
                  </span>
                )}
              </span>
              <span className="topbar-sub">{topbarSubtext}</span>
            </button>
          ) : (
            <span className="topbar-status-static">
              <span className="topbar-title-row">
                <StatusDot running={chamber.running} agentRunning={chamber.agentRunning} />
                <span className="topbar-title-text">{chamber.name}</span>
              </span>
              <span className="topbar-sub">{topbarSubtext}</span>
            </span>
          )}
        </h1>
        <div className="topbar-actions">
          {isOwner && (
            <>
              <button className="icon-btn" aria-label={t('conv.invite')} onClick={() => setSheet('invite')}>
                <UserPlus />
              </button>
              <button
                className="icon-btn"
                aria-label={t('conv.settings')}
                onClick={() => setSheet('settings')}
              >
                <Dots />
              </button>
            </>
          )}
          {isVisitor && visitorStream.historySupported && (
            <button
              type="button"
              className="icon-btn"
              aria-label={t('visitor.callsRefresh')}
              disabled={visitorStream.loading}
              onClick={() => void visitorStream.refresh()}
            >
              <Refresh size={20} />
            </button>
          )}
        </div>
      </header>

      <div className="thread">
        {isPendingAccess ? (
          <div className="message-scroll">
            <SkeletonThread />
          </div>
        ) : (
          <>
            <div className="message-scroll" ref={scrollRef} onScroll={onScroll}>
              {streamError && (
                <NoticeBanner
                  title={isVisitor ? undefined : t('conv.loadErrorTitle')}
                  action={
                    <button type="button" className="alert-action" onClick={retryStream}>
                      {t('common.retry')}
                    </button>
                  }
                >
                  <p className={isVisitor ? undefined : 'alert-detail'}>
                    {renderUiMessage(streamError, locale)}
                  </p>
                </NoticeBanner>
              )}

              {!streamLoaded && !streamError && <SkeletonThread />}

              {streamLoaded && streamMessages.length === 0 && !streamError && (
                <div className="empty-state">
                  <Phone size={40} />
                  <h2>{t('conv.readyToTalk')}</h2>
                  <p>{isVisitor ? t('visitor.roomSubtitle') : t('conv.emptyVoiceCanAct')}</p>
                </div>
              )}

              {(firstVisible > 0 || (!isVisitor && nextPage !== null && fetchedCurrentEpoch)) && (
                <button
                  type="button"
                  className="stream-reveal"
                  onClick={revealEarlier}
                  disabled={loadingEarlier}
                >
                  {loadingEarlier
                    ? t('conv.loadingEarlier')
                    : firstVisible > 0
                      ? t('conv.earlierCount', { count: firstVisible })
                      : t('conv.earlier')}
                </button>
              )}

              {visibleMessages.map((m, i) => {
                const prev = visibleMessages[i - 1]
                const next = visibleMessages[i + 1]
                const seconds = messageSeconds(m)
                const gap = !prev || seconds - messageSeconds(prev) >= GAP_SECONDS
                const isCallSummary = m.kind === 'call_summary'
                const isCallRequest = m.kind === 'call_request'
                const isSystemNotice = isSystemNoticeMessage(m)
                const isCard = isCallSummary || isCallRequest || isSystemNotice
                const isSelf = !isCard && (isVisitor || m.sender === selfName)
                const grouped =
                  !isCard &&
                  !gap &&
                  !!prev &&
                  prev.kind !== 'call_summary' &&
                  prev.kind !== 'call_request' &&
                  !isSystemNoticeMessage(prev) &&
                  prev.sender === m.sender
                const nextIsCard =
                  !next ||
                  next.kind === 'call_summary' ||
                  next.kind === 'call_request' ||
                  isSystemNoticeMessage(next)
                const hasNextGrouped =
                  !isCard &&
                  !nextIsCard &&
                  messageSeconds(next) - seconds < GAP_SECONDS &&
                  next.sender === m.sender
                return (
                  <Fragment key={m.id}>
                    {gap && (
                      <div className="time-pill">
                        {separatorLabel(seconds, undefined, prev ? messageSeconds(prev) : undefined, locale)}
                      </div>
                    )}
                    {isCallSummary || isCallRequest ? (
                      <CallThreadItem
                        message={m}
                        selfName={selfName}
                        compact
                        fetchBlob={fetchBlob}
                        hubChamberId={hubChamberId}
                        canCallBack={isOwner}
                        isLatestMissed={Boolean(
                          chamber && latestMissedCall?.requestId === m.callRequest?.request_id,
                        )}
                        onOpenTranscript={isVisitor ? handleOpenVisitorTranscript : handleOpenTranscript}
                        onFollowUp={isVisitor ? undefined : handleFollowUpCall}
                        onCallBack={handleCallBack}
                        onDismissMissed={handleDismissMissed}
                      />
                    ) : isSystemNotice ? (
                      <SystemNoticeRow
                        message={m}
                        fetchBlob={fetchBlob}
                        hubChamberId={hubChamberId}
                      />
                    ) : (
                      <ChatMessageRow
                        message={m}
                        isSelf={isSelf}
                        grouped={grouped}
                        hasNextGrouped={hasNextGrouped}
                        showTime={!gap}
                        canCopy={canCopy}
                        isCopied={copiedMessageId === m.id}
                        fetchBlob={fetchBlob}
                        hubChamberId={hubChamberId}
                        onCopy={copyMessage}
                      />
                    )}
                  </Fragment>
                )
              })}

              {canAct && (outbox ?? []).map((o) => (
                <div className="msg-row msg-self msg-pending" key={o.clientId}>
                  <div className="msg-col">
                    <div className="bubble">
                      <MessageBody source={o.body} chamberId={hubChamberId} />
                    </div>
                    {o.state === 'sending' ? (
                      <div className="send-state">{t('conv.sending')}</div>
                    ) : o.state === 'sent' ? (
                      <div className="send-state">{t('conv.sent')}</div>
                    ) : (
                      <button
                        className="send-state send-failed"
                        onClick={() => retryOutboxItem(o)}
                      >
                        {t('conv.failedRetry')}
                        {o.error ? ` · ${o.error}` : ''}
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
                {hasNew ? t('conv.newMessages') : t('conv.latest')}
              </button>
            )}
          </>
        )}
      </div>

      {(canAct || isVisitor) && (
        <>
          {canAct && composerOpen && chamber.running === false && (
            <p className="asleep-note is-stopped" role="status">
              {t('conv.chamberStopped')}
            </p>
          )}
          <Composer
            key={isVisitor ? 'visitor' : 'chat'}
            chamberId={chamberId}
            voiceDock={voiceDock}
            textMode={visitorTextMode}
            allowAttachments={!isVisitor}
            pendingInsert={canAct ? pendingDraftInsert : null}
            onUserActivity={
              isVisitor && !visitorStream.canSubmitFeedback
                ? undefined
                : handleComposerUserActivity
            }
          />
        </>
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

      {sheet === 'status' && canAct && (
        <ChamberStatusSheet
          chamber={chamber}
          isOwner={isOwner}
          hubChamberId={hubChamberId}
          fetchBlob={fetchBlob}
          canCallBack={isOwner}
          latestMissedCallId={latestMissedCall?.requestId ?? null}
          historyLoading={!loaded && !loadError}
          historyError={loadError ? renderUiMessage(loadError, locale) : null}
          onRetryHistory={retryHistoryLoad}
          hasEarlier={nextPage !== null && fetchedCurrentEpoch}
          loadingEarlier={loadingEarlier}
          onLoadEarlier={() => void fetchEarlierPage()}
          onOpenTranscript={handleOpenTranscript}
          onFollowUp={handleFollowUpCall}
          onCallBack={handleCallBack}
          onDismissMissed={handleDismissMissed}
          onClose={() => setSheet(null)}
        />
      )}

      {sheet === 'settings' && isOwner && (
        <ChamberSettingsSheet
          chamberId={chamberId}
          chamberName={chamber.name}
          archived={chamber.archived}
          onClose={() => setSheet(null)}
        />
      )}

      {sheet === 'voice-agent' && voiceAgents.length > 1 && (
        <Sheet
          title={t('voice.agentTitle')}
          label={t('voice.agentTitle')}
          onClose={() => setSheet(null)}
        >
          <div className="group" role="radiogroup" aria-label={t('voice.agentTitle')}>
            <button
              type="button"
              role="radio"
              aria-checked={resolvedVoiceAgent.isAuto}
              className={`row voice-agent-sheet-row${resolvedVoiceAgent.isAuto ? ' is-selected' : ''}`}
              onClick={() => {
                setVoiceAgentPref(hubId, '')
                setSheet(null)
              }}
            >
              <span className="voice-agent-sheet-meta">
                <strong>{t('voice.agentAuto')}</strong>
                {resolvedVoiceAgent.autoAgent && (
                  <span className="voice-agent-sheet-sub">
                    {resolvedVoiceAgent.autoAgent.name}
                  </span>
                )}
              </span>
              {resolvedVoiceAgent.isAuto && <Check size={18} />}
            </button>
            {voiceAgents.map((agent) => {
              const selected = !resolvedVoiceAgent.isAuto && voiceAgentPref === agent.id
              const langs = formatVoiceAgentLanguages(agent.languages)
              return (
                <button
                  key={agent.id}
                  type="button"
                  role="radio"
                  aria-checked={selected}
                  className={`row voice-agent-sheet-row${selected ? ' is-selected' : ''}`}
                  onClick={() => {
                    setVoiceAgentPref(hubId, agent.id)
                    setSheet(null)
                  }}
                >
                  <span className="voice-agent-sheet-meta">
                    <strong>{agent.name}</strong>
                    {langs && <span className="voice-agent-sheet-sub">{langs}</span>}
                  </span>
                  {selected && <Check size={18} />}
                </button>
              )
            })}
          </div>
          <p className="group-hint">{t('voice.agentAutoHint')}</p>
        </Sheet>
      )}
    </div>
  )
}
