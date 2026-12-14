import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import { HubClient } from '../api/hubClient'
import { HubRouter } from '../api/hubRouter'
import { isUnauthorized } from '../api/types'
import { registerBackHandler } from '../lib/backStack'
import { splitChamberKey } from '../lib/hubKeys'
import {
  buildVoiceWsUrl,
  prewarmVoiceAudio,
  VoiceSession,
  type VoiceCaption,
  type VoiceCard,
  type VoicePhase,
} from '../lib/voiceSession'
import { useAppStore, useIsOwner } from '../store/appStore'
import { MessageBody } from '../components/MessageBody'
import {
  AlertCircle,
  Close,
  Layers,
  Message,
  Mic,
  MicOff,
  PhoneOff,
  StopCircle,
} from '../components/Icon'

const MAX_CAPTIONS = 60

function formatTimer(secs: number): string {
  const m = Math.floor(secs / 60)
  const s = secs % 60
  return `${String(m).padStart(2, '0')}:${String(s).padStart(2, '0')}`
}

function phaseLabel(phase: VoicePhase, detail?: string): string {
  if (detail) return detail
  switch (phase) {
    case 'connecting':
      return 'Connecting…'
    case 'listening':
      return 'Listening'
    case 'thinking':
      return 'Looking it up…'
    case 'speaking':
      return 'Speaking'
    case 'ending':
      return 'Saving call summary…'
    case 'ended':
      return 'Call ended'
  }
}

function isDurationLimitReason(reason?: string): boolean {
  return Boolean(reason && /duration limit|time limit|max_secs|max duration/i.test(reason))
}

export function CallOverlay({ chamberId }: { chamberId: string }) {
  const chamber = useAppStore((s) => s.chambers.find((c) => c.id === chamberId))
  const client = useAppStore((s) => s.client)
  const mode = useAppStore((s) => s.mode)
  const endCall = useAppStore((s) => s.endCall)
  const callRequestId = useAppStore((s) => s.activeCallRequestId)
  const callCallback = useAppStore((s) => s.activeCallCallback)
  const isOwner = useIsOwner(chamberId)

  const [attempt, setAttempt] = useState(0)
  const [phase, setPhase] = useState<VoicePhase>('connecting')
  const [detail, setDetail] = useState<string | undefined>('Preparing microphone…')
  const [muted, setMuted] = useState(false)
  const [elapsed, setElapsed] = useState(0)
  const [maxSecs, setMaxSecs] = useState<number | null>(null)
  const [canAct, setCanAct] = useState(false)
  const [showCaptions, setShowCaptions] = useState(true)
  const [captions, setCaptions] = useState<VoiceCaption[]>([])
  const [cards, setCards] = useState<VoiceCard[]>([])
  const [cardsOpen, setCardsOpen] = useState(false)
  const [unreadCards, setUnreadCards] = useState(0)
  const [noteOpen, setNoteOpen] = useState(false)
  const [noteText, setNoteText] = useState('')
  const [warning, setWarning] = useState<string | null>(null)
  const [notice, setNotice] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [confirmEnd, setConfirmEnd] = useState(false)

  const dialogRef = useRef<HTMLDialogElement>(null)
  const haloRef = useRef<HTMLDivElement>(null)
  const orbRef = useRef<HTMLDivElement>(null)
  const captionsRef = useRef<HTMLDivElement>(null)
  const captionsPinnedRef = useRef(true)
  const sessionRef = useRef<VoiceSession | null>(null)
  const userHungUpRef = useRef(false)
  const hasErrorRef = useRef(false)
  const cardsOpenRef = useRef(cardsOpen)
  cardsOpenRef.current = cardsOpen
  const stateRef = useRef({ noteOpen, cardsOpen, phase, error, notice, confirmEnd })
  stateRef.current = { noteOpen, cardsOpen, phase, error, notice, confirmEnd }

  const hubChamberId = useMemo(
    () => (mode === 'app' ? splitChamberKey(chamberId).chamberId : chamberId),
    [mode, chamberId],
  )
  const fetchBlob = useMemo(
    () => (client ? (url: string) => client.fetchBlobFor(chamberId, url) : undefined),
    [client, chamberId],
  )

  // Mount CallOverlay in the browser's top layer so no background Sheet can
  // cover an active call, and register LIFO back handling for Android Back / Escape.
  const handleBackAction = useCallback((): boolean => {
    const cur = stateRef.current
    if (cur.noteOpen) {
      setNoteOpen(false)
      return true
    }
    if (cur.cardsOpen) {
      setCardsOpen(false)
      return true
    }
    if (cur.phase === 'ended' || cur.error || cur.notice) {
      sessionRef.current?.dispose()
      endCall()
      return true
    }
    if (cur.confirmEnd) {
      setConfirmEnd(false)
      return true
    }
    setConfirmEnd(true)
    return true
  }, [endCall])

  useLayoutEffect(() => {
    const restoreTo = document.activeElement
    const dialog = dialogRef.current
    if (dialog && typeof dialog.showModal === 'function' && !dialog.open) {
      dialog.showModal()
    }
    const unregister = registerBackHandler(handleBackAction)
    return () => {
      unregister()
      if (dialog?.open && typeof dialog.close === 'function') dialog.close()
      if (restoreTo instanceof HTMLElement && document.contains(restoreTo)) restoreTo.focus()
    }
  }, [handleBackAction])

  useEffect(() => {
    if (!client?.createVoiceTicket) {
      setError('This hub client does not support voice calls.')
      setPhase('ended')
      return
    }

    let cancelled = false
    let timer: ReturnType<typeof setInterval> | null = null
    userHungUpRef.current = false
    hasErrorRef.current = false
    setPhase('connecting')
    setDetail('Preparing microphone…')
    setElapsed(0)
    setWarning(null)
    setNotice(null)
    setError(null)
    setConfirmEnd(false)

    const session = new VoiceSession({
      onPhase: (nextPhase, nextDetail) => {
        if (cancelled) return
        setPhase(nextPhase)
        setDetail(nextDetail)
      },
      onReady: (info) => {
        if (cancelled) return
        setCanAct(info.canAct)
        setMaxSecs(info.maxSecs)
        timer = setInterval(() => setElapsed((n) => n + 1), 1000)
      },
      onCaption: (speaker, text, isFinal) => {
        if (cancelled) return
        setCaptions((prev) => {
          const last = prev[prev.length - 1]
          if (last && last.speaker === speaker && !last.final) {
            const nextText = isFinal ? text : speaker === 'agent' ? last.text + text : text
            return [...prev.slice(0, -1), { ...last, text: nextText, final: isFinal }]
          }
          return [
            ...prev.slice(-(MAX_CAPTIONS - 1)),
            { id: crypto.randomUUID(), speaker, text, final: isFinal },
          ]
        })
      },
      onBargeIn: () => {
        if (cancelled) return
        setCaptions((prev) => {
          const last = prev[prev.length - 1]
          if (!last || last.speaker !== 'agent' || last.final) return prev
          return [...prev.slice(0, -1), { ...last, final: true, interrupted: true }]
        })
      },
      onCard: (card) => {
        if (cancelled) return
        setCards((prev) => [card, ...prev])
        if (!cardsOpenRef.current) setUnreadCards((n) => n + 1)
      },
      // Animate audio-reactive orb scales directly on the DOM refs instead of
      // calling React setState at ~80 Hz.
      onLevel: (_source, lvl) => {
        if (cancelled) return
        const orbScale = 1 + Math.min(0.28, lvl * 0.28)
        if (haloRef.current) {
          haloRef.current.style.transform = `scale(${orbScale.toFixed(3)})`
        }
        if (orbRef.current) {
          orbRef.current.style.transform = `scale(${(1 + (orbScale - 1) * 0.45).toFixed(3)})`
        }
      },
      onWarning: (msg) => {
        if (!cancelled) setWarning(msg)
      },
      onError: (msg) => {
        if (cancelled) return
        hasErrorRef.current = true
        setError(msg)
      },
      onSummaryReady: (_messageId, reason) => {
        if (cancelled) return
        if (timer) clearInterval(timer)
        session.dispose()
        if (userHungUpRef.current && !hasErrorRef.current) {
          endCall()
          return
        }
        setPhase('ended')
        if (isDurationLimitReason(reason) && !hasErrorRef.current) {
          setNotice('Call reached the session time limit. Summary saved to the room.')
          return
        }
        // Unexpected server/provider disconnect: keep the overlay up with the
        // reason so the caller sees why the call ended instead of a silent drop.
        if (!hasErrorRef.current) {
          hasErrorRef.current = true
          setError(
            reason && reason !== 'client hangup'
              ? `Call disconnected (${reason}). Summary saved to the room.`
              : 'Call disconnected unexpectedly. Summary saved to the room.',
          )
        }
      },
      onClosed: () => {
        if (cancelled) return
        if (timer) clearInterval(timer)
        setPhase('ended')
        if (userHungUpRef.current && !hasErrorRef.current) {
          endCall()
          return
        }
        if (!hasErrorRef.current) {
          hasErrorRef.current = true
          setError('Voice connection dropped unexpectedly.')
        }
      },
    })
    sessionRef.current = session

    void (async () => {
      try {
        const baseUrl =
          client instanceof HubClient
            ? client.baseUrl()
            : client instanceof HubRouter
              ? client.hubForChamber(chamberId)?.url ?? ''
              : ''
        const hub = client instanceof HubRouter ? client.hubForChamber(chamberId) : undefined
        // Prepare microphone & AudioContext first so the 30s voice ticket is
        // minted only after permission is granted, immediately before connecting.
        await session.start(async () => {
          const ticket = await client.createVoiceTicket!(
            chamberId,
            callRequestId
              ? { callRequestId, callback: callCallback || attempt > 0 }
              : undefined,
          )
          return buildVoiceWsUrl(baseUrl, ticket.ws_path)
        }, hub)
      } catch (err) {
        session.dispose()
        if (cancelled) return
        if (isUnauthorized(err)) {
          endCall()
          return
        }
        hasErrorRef.current = true
        setError(err instanceof Error ? err.message : 'Could not start voice call.')
        setPhase('ended')
      }
    })()

    return () => {
      cancelled = true
      if (timer) clearInterval(timer)
      session.dispose()
      sessionRef.current = null
    }
  }, [chamberId, client, endCall, attempt, callRequestId, callCallback])

  // Auto-scroll live captions when pinned near the bottom, stopping if the user
  // scrolls up to re-read an earlier turn.
  useEffect(() => {
    const el = captionsRef.current
    if (!el || !captionsPinnedRef.current) return
    el.scrollTop = el.scrollHeight
  }, [captions, showCaptions])

  function onCaptionsScroll() {
    const el = captionsRef.current
    if (!el) return
    captionsPinnedRef.current = el.scrollHeight - el.scrollTop - el.clientHeight <= 24
  }

  function toggleMute() {
    const next = !muted
    setMuted(next)
    sessionRef.current?.setMuted(next)
  }

  function toggleCards() {
    const next = !cardsOpen
    setCardsOpen(next)
    if (next) setUnreadCards(0)
  }

  function submitNote() {
    const text = noteText.trim()
    if (!text) return
    sessionRef.current?.sendNote(text)
    setNoteText('')
    setNoteOpen(false)
  }

  function retryCall() {
    prewarmVoiceAudio()
    setMuted(false)
    setAttempt((n) => n + 1)
  }

  function handleHangup() {
    setConfirmEnd(false)
    userHungUpRef.current = true
    const session = sessionRef.current
    if (
      phase === 'connecting' ||
      phase === 'ending' ||
      phase === 'ended' ||
      error ||
      notice ||
      !session?.isConnected()
    ) {
      session?.dispose()
      endCall()
      return
    }
    session.hangup()
  }

  const latestCard = cards[0] ?? null
  const roleBadge = isOwner ? 'Owner' : canAct ? 'Collaborator' : 'Discuss'

  return (
    <dialog
      ref={dialogRef}
      className="call-overlay"
      role="dialog"
      aria-modal="true"
      aria-label="Voice call"
      onCancel={(e) => {
        e.preventDefault()
        e.stopPropagation()
        handleBackAction()
      }}
    >
      <header className="call-header">
        <div className="call-title-block">
          <strong className="call-room-name">{chamber?.name ?? 'Project call'}</strong>
          <div className="call-meta">
            <span className="call-timer">{formatTimer(elapsed)}</span>
            {maxSecs !== null && (
              <span className="call-cap"> / {formatTimer(maxSecs)}</span>
            )}
            <span className="call-badge">{roleBadge}</span>
          </div>
        </div>
        <button
          type="button"
          className={`call-chip-btn${showCaptions ? ' is-on' : ''}`}
          aria-pressed={showCaptions}
          onClick={() => setShowCaptions((v) => !v)}
        >
          CC
        </button>
      </header>

      {confirmEnd && phase !== 'ended' && !error && !notice && (
        <div className="call-banner call-banner-info" role="status">
          <span>End this voice call?</span>
          <div className="call-banner-actions">
            <button type="button" className="call-chip-btn" onClick={() => setConfirmEnd(false)}>
              Stay
            </button>
            <button type="button" className="call-chip-btn is-danger" onClick={handleHangup}>
              End call
            </button>
          </div>
        </div>
      )}

      {warning && (
        <div className="call-banner call-banner-warn" role="status">
          <span>{warning}</span>
        </div>
      )}

      {notice && !error && (
        <div className="call-banner call-banner-info" role="status">
          <span>{notice}</span>
          <div className="call-banner-actions">
            <button type="button" className="call-chip-btn is-on" onClick={retryCall}>
              Call again
            </button>
            <button type="button" className="call-chip-btn" onClick={handleHangup}>
              Done
            </button>
          </div>
        </div>
      )}

      {error && (
        <div className="call-banner call-banner-error" role="alert">
          <AlertCircle size={18} />
          <span className="call-banner-text">{error}</span>
          <div className="call-banner-actions">
            <button type="button" className="call-chip-btn is-on" onClick={retryCall}>
              Try again
            </button>
            <button type="button" className="call-chip-btn" onClick={handleHangup}>
              Close
            </button>
          </div>
        </div>
      )}

      <main className="call-stage">
        <div className={`call-orb-wrap is-${phase}`}>
          <div ref={haloRef} className="call-orb-halo" />
          <div ref={orbRef} className="call-orb" />
        </div>

        <p className="call-status" role="status">
          {muted && phase === 'listening' ? 'Muted' : phaseLabel(phase, detail)}
        </p>

        {showCaptions && captions.length > 0 && (
          <div
            ref={captionsRef}
            className="call-captions"
            aria-live="polite"
            onScroll={onCaptionsScroll}
          >
            {captions.map((c) => (
              <p key={c.id} className={`call-caption is-${c.speaker}`}>
                <span className="call-caption-who">{c.speaker === 'user' ? 'You' : 'Agent'}:</span>{' '}
                {c.text}
                {c.interrupted && <span className="call-caption-cut"> [interrupted]</span>}
              </p>
            ))}
          </div>
        )}

        {!cardsOpen && latestCard && (
          <button type="button" className="call-card-peek" onClick={toggleCards}>
            <Layers size={16} />
            <span className="call-card-peek-title">{latestCard.title}</span>
            <span className="call-card-peek-count">
              {cards.length === 1 ? 'View' : `${cards.length} cards`}
            </span>
          </button>
        )}

        {cardsOpen && (
          <section className="call-drawer" aria-label="Shared technical cards">
            <div className="call-drawer-head">
              <strong>Shared during call ({cards.length})</strong>
              <button
                type="button"
                className="icon-btn"
                aria-label="Close cards"
                onClick={toggleCards}
              >
                <Close size={20} />
              </button>
            </div>
            <div className="call-drawer-body">
              {cards.length === 0 ? (
                <p className="call-drawer-empty">
                  Code snippets, web citations, and delegated tasks appear here while you talk.
                </p>
              ) : (
                cards.map((card) => (
                  <article key={card.id} className={`call-card is-${card.kind}`}>
                    <header className="call-card-head">
                      <span className="call-card-kind">{card.kind}</span>
                      <h3>{card.title}</h3>
                    </header>
                    {card.source && <div className="call-card-source">{card.source}</div>}
                    <div className="call-card-body">
                      <MessageBody source={card.body} fetchBlob={fetchBlob} chamberId={hubChamberId} />
                    </div>
                  </article>
                ))
              )}
            </div>
          </section>
        )}
      </main>

      {noteOpen && (
        <div className="call-note-bar">
          <input
            type="text"
            className="call-note-input"
            placeholder="Paste a URL, filename, or note into the call…"
            value={noteText}
            onChange={(e) => setNoteText(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter') submitNote()
            }}
            autoFocus
          />
          <button type="button" className="call-chip-btn is-on" onClick={submitNote}>
            Send
          </button>
          <button
            type="button"
            className="icon-btn"
            aria-label="Cancel note"
            onClick={() => setNoteOpen(false)}
          >
            <Close size={18} />
          </button>
        </div>
      )}

      <footer className="call-controls">
        <button
          type="button"
          className={`call-ctrl-btn${muted ? ' is-active' : ''}`}
          aria-label={muted ? 'Unmute microphone' : 'Mute microphone'}
          onClick={toggleMute}
          disabled={phase === 'ending' || phase === 'ended'}
        >
          {muted ? <MicOff size={20} /> : <Mic size={20} />}
          <span>{muted ? 'Unmute' : 'Mute'}</span>
        </button>

        <button
          type="button"
          className={`call-ctrl-btn${noteOpen ? ' is-active' : ''}`}
          aria-label="Paste note or link"
          onClick={() => setNoteOpen((v) => !v)}
          disabled={phase === 'ending' || phase === 'ended'}
        >
          <Message size={20} />
          <span>Note</span>
        </button>

        <button
          type="button"
          className="call-ctrl-btn"
          aria-label="Interrupt agent"
          onClick={() => sessionRef.current?.interrupt()}
          disabled={phase !== 'speaking'}
        >
          <StopCircle size={20} />
          <span>Interrupt</span>
        </button>

        <button
          type="button"
          className={`call-ctrl-btn${cardsOpen ? ' is-active' : ''}`}
          aria-label="Toggle visual cards"
          onClick={toggleCards}
        >
          <Layers size={20} />
          <span>Cards{unreadCards > 0 ? ` (${unreadCards})` : ''}</span>
        </button>

        <button
          type="button"
          className="call-hangup-btn"
          aria-label="End call"
          onClick={handleHangup}
        >
          <PhoneOff size={22} />
        </button>
      </footer>
    </dialog>
  )
}
