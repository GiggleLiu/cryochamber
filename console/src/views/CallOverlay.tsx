import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import { HubClient } from '../api/hubClient'
import { HubRouter } from '../api/hubRouter'
import { isUnauthorized } from '../api/types'
import { isTopBackHandler, registerBackHandler } from '../lib/backStack'
import { registerActiveCallBarControls } from '../lib/activeCallBar'
import { splitChamberKey } from '../lib/hubKeys'
import { MiniCallBar } from '../components/MiniCallBar'
import { CallTimer, formatCallTimer } from '../components/CallTimer'
import {
  applyVoiceBargeIn,
  applyVoiceCaption,
  applyVoicePhaseToCaptions,
} from '../lib/voiceCaptions'
import {
  AudioActivationRequiredError,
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
  ChevronDown,
  Close,
  Layers,
  Message,
  Mic,
  MicOff,
  PhoneOff,
  StopCircle,
} from '../components/Icon'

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
  const hubs = useAppStore((s) => s.hubs)
  const endCall = useAppStore((s) => s.endCall)
  const minimized = useAppStore((s) => s.callMinimized)
  const setMinimized = useAppStore((s) => s.setCallMinimized)
  const setActiveCallBarState = useAppStore((s) => s.setActiveCallBarState)
  const callRequestId = useAppStore((s) => s.activeCallRequestId)
  const callCallback = useAppStore((s) => s.activeCallCallback)
  const isOwner = useIsOwner(chamberId)

  const [attempt, setAttempt] = useState(0)
  const [phase, setPhase] = useState<VoicePhase>('connecting')
  const [detail, setDetail] = useState<string | undefined>('Preparing microphone…')
  const [muted, setMuted] = useState(false)
  const [startedAtMs, setStartedAtMs] = useState<number | null>(null)
  const [endedElapsed, setEndedElapsed] = useState<number | null>(null)
  const [maxSecs, setMaxSecs] = useState<number | null>(null)
  const [canAct, setCanAct] = useState(false)
  const [audioPlaying, setAudioPlaying] = useState(false)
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
  const [handoffNote, setHandoffNote] = useState<string | null>(null)
  const [needsAudioActivation, setNeedsAudioActivation] = useState(false)
  const [confirmEnd, setConfirmEnd] = useState(false)
  const clientRef = useRef(client)
  clientRef.current = client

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
  const hubLabel = useMemo(() => {
    if (mode !== 'app' || hubs.length <= 1) return undefined
    const hid = splitChamberKey(chamberId).hubId
    return hubs.find((h) => h.id === hid)?.label || undefined
  }, [mode, hubs, chamberId])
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
    const dialog = dialogRef.current
    if (minimized) {
      if (dialog?.open && typeof dialog.close === 'function') dialog.close()
      return
    }
    const restoreTo = document.activeElement
    if (dialog && typeof dialog.showModal === 'function' && !dialog.open) {
      dialog.showModal()
    }
    const unregister = registerBackHandler(handleBackAction)
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Escape' || e.defaultPrevented) return
      if (!isTopBackHandler(handleBackAction)) return
      e.preventDefault()
      handleBackAction()
    }
    document.addEventListener('keydown', onKey)
    return () => {
      unregister()
      document.removeEventListener('keydown', onKey)
      if (dialog?.open && typeof dialog.close === 'function') dialog.close()
      if (restoreTo instanceof HTMLElement && document.contains(restoreTo)) restoreTo.focus()
    }
  }, [minimized, handleBackAction])

  // Auto-expand if the call needs attention (autoplay activation, error, or time limit).
  useEffect(() => {
    if (minimized && (needsAudioActivation || error || notice)) {
      setMinimized(false)
    }
  }, [minimized, needsAudioActivation, error, notice, setMinimized])

  // Auto-clear transient delegation handoff chip.
  useEffect(() => {
    if (!handoffNote) return
    const t = setTimeout(() => setHandoffNote(null), 6000)
    return () => clearTimeout(t)
  }, [handoffNote])

  useEffect(() => {
    const activeClient = clientRef.current
    if (!activeClient?.createVoiceTicket) {
      setError('This hub client does not support voice calls.')
      setPhase('ended')
      return
    }

    let cancelled = false
    let callStartedAt: number | null = null
    const freezeElapsed = () => {
      if (callStartedAt !== null) {
        setEndedElapsed(Math.max(0, Math.floor((Date.now() - callStartedAt) / 1000)))
      }
    }
    userHungUpRef.current = false
    hasErrorRef.current = false
    setMuted(false)
    setPhase('connecting')
    setDetail('Preparing microphone…')
    setStartedAtMs(null)
    setEndedElapsed(null)
    setWarning(null)
    setNotice(null)
    setError(null)
    setNeedsAudioActivation(false)
    setConfirmEnd(false)
    setAudioPlaying(false)

    const session = new VoiceSession({
      onPhase: (nextPhase, nextDetail) => {
        if (cancelled) return
        setPhase(nextPhase)
        setDetail(nextDetail)
        setCaptions((prev) => applyVoicePhaseToCaptions(prev, nextPhase))
      },
      onPlaybackChange: (playing) => {
        if (!cancelled) setAudioPlaying(playing)
      },
      onReady: (info) => {
        if (cancelled) return
        setCanAct(info.canAct)
        setMaxSecs(info.maxSecs)
        callStartedAt = Date.now()
        setStartedAtMs(callStartedAt)
      },
      onCaption: (speaker, text, isFinal, isNote, utteranceId) => {
        if (cancelled) return
        setCaptions((prev) =>
          applyVoiceCaption(prev, speaker, text, isFinal, undefined, isNote, utteranceId),
        )
      },
      onBargeIn: () => {
        if (cancelled) return
        setCaptions((prev) => applyVoiceBargeIn(prev))
      },
      onCard: (card) => {
        if (cancelled) return
        setCards((prev) => [card, ...prev])
        if (!cardsOpenRef.current) setUnreadCards((n) => n + 1)
        if (card.kind === 'delegated' || card.kind === 'delegation') {
          setHandoffNote(card.title || 'Handed off to chamber agent')
        }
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
        freezeElapsed()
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
        freezeElapsed()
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
          activeClient instanceof HubClient
            ? activeClient.baseUrl()
            : activeClient instanceof HubRouter
              ? activeClient.hubForChamber(chamberId)?.url ?? ''
              : ''
        const hub = activeClient instanceof HubRouter ? activeClient.hubForChamber(chamberId) : undefined
        // Prepare microphone & AudioContext first so the 30s voice ticket is
        // minted only after permission is granted, immediately before connecting.
        await session.start(async () => {
          const ticket = await activeClient.createVoiceTicket!(
            chamberId,
            callRequestId
              ? { callRequestId, callback: callCallback || attempt > 0 }
              : undefined,
          )
          if (cancelled) return ''
          if (callRequestId) {
            useAppStore.getState().confirmCallRequestClaimed(chamberId, callRequestId)
          }
          return buildVoiceWsUrl(baseUrl, ticket.ws_path)
        }, hub)
      } catch (err) {
        session.dispose()
        if (cancelled) return
        if (isUnauthorized(err)) {
          endCall()
          return
        }
        if (err instanceof AudioActivationRequiredError) {
          setNeedsAudioActivation(true)
          setPhase('connecting')
          setDetail('Tap Connect to enable call audio')
          return
        }
        hasErrorRef.current = true
        setError(err instanceof Error ? err.message : 'Could not start voice call.')
        setPhase('ended')
      }
    })()

    return () => {
      cancelled = true
      session.dispose()
      sessionRef.current = null
    }
    // Intentionally omit `client` so updating an unrelated hub in app mode
    // never tears down and restarts an active voice call.
  }, [chamberId, endCall, attempt, callRequestId, callCallback])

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

  async function submitNote() {
    const text = noteText.trim()
    if (!text) return
    if (phase === 'connecting' || phase === 'ending' || phase === 'ended') {
      setWarning('Wait until the voice call is connected before sending a note.')
      return
    }
    const ok = await sessionRef.current?.sendNote(text)
    if (!ok) {
      setWarning('Could not send note — voice connection is not ready.')
      return
    }
    setNoteText('')
    setNoteOpen(false)
  }

  function retryCall() {
    prewarmVoiceAudio()
    setMuted(false)
    setNeedsAudioActivation(false)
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
  const orbPhase: VoicePhase = phase === 'listening' && audioPlaying ? 'speaking' : phase
  const canInterrupt =
    (phase === 'speaking' || audioPlaying) &&
    phase !== 'connecting' &&
    phase !== 'ending' &&
    phase !== 'ended'
  const statusText =
    muted && phase === 'listening' && !audioPlaying
      ? 'Muted'
      : phase === 'listening' && audioPlaying
        ? phaseLabel('speaking')
        : phaseLabel(phase, detail)
  const canMinimize = !needsAudioActivation && !error && !notice && phase !== 'ended'

  const barActionsRef = useRef({ toggleMute, handleHangup })
  barActionsRef.current = { toggleMute, handleHangup }

  useEffect(() => {
    return registerActiveCallBarControls({
      toggleMute: () => barActionsRef.current.toggleMute(),
      hangup: () => barActionsRef.current.handleHangup(),
    })
  }, [])

  useEffect(() => {
    setActiveCallBarState({
      chamberId,
      chamberName: chamber?.name ?? 'Project call',
      hubLabel,
      phase,
      statusText,
      startedAtMs,
      endedElapsed,
      muted,
      warning,
      handoffNote,
    })
  }, [
    chamberId,
    chamber?.name,
    hubLabel,
    phase,
    statusText,
    startedAtMs,
    endedElapsed,
    muted,
    warning,
    handoffNote,
    setActiveCallBarState,
  ])

  useEffect(() => {
    return () => setActiveCallBarState(null)
  }, [setActiveCallBarState])

  return (
    <>
      {minimized && <MiniCallBar />}
      <dialog
        ref={dialogRef}
        hidden={minimized}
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
          <button
            type="button"
            className="call-header-icon-btn"
            aria-label="Minimize call"
            onClick={() => setMinimized(true)}
            disabled={!canMinimize}
          >
            <ChevronDown size={22} />
          </button>
          <div className="call-title-block">
            <strong className="call-room-name">{chamber?.name ?? 'Project call'}</strong>
            <div className="call-meta">
              <CallTimer className="call-timer" startedAtMs={startedAtMs} frozenSecs={endedElapsed} />
              {maxSecs !== null && (
                <span className="call-cap"> / {formatCallTimer(maxSecs)}</span>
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

      {needsAudioActivation && !error && (
        <div className="call-banner call-banner-info" role="status">
          <span>Your browser paused audio until you tap to connect.</span>
          <div className="call-banner-actions">
            <button type="button" className="call-chip-btn is-on" onClick={retryCall}>
              Tap to connect
            </button>
            <button type="button" className="call-chip-btn" onClick={handleHangup}>
              Cancel
            </button>
          </div>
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
        <div className={`call-orb-wrap is-${orbPhase}`}>
          <div ref={haloRef} className="call-orb-halo" />
          <div ref={orbRef} className="call-orb" />
        </div>

        <p className="call-status" role="status">
          {statusText}
        </p>

        {handoffNote && (
          <div className="call-handoff-chip" role="status">
            <span className="voice-live-dot" aria-hidden="true" />
            <span>Handed off to chamber agent · {handoffNote}</span>
          </div>
        )}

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
          <button
            type="button"
            className="call-chip-btn is-on"
            onClick={() => void submitNote()}
            disabled={
              !noteText.trim() || phase === 'connecting' || phase === 'ending' || phase === 'ended'
            }
          >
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
          disabled={phase === 'connecting' || phase === 'ending' || phase === 'ended'}
        >
          <Message size={20} />
          <span>Note</span>
        </button>

        <button
          type="button"
          className="call-ctrl-btn"
          aria-label="Interrupt agent"
          onClick={() => sessionRef.current?.interrupt()}
          disabled={!canInterrupt}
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
    </>
  )
}
