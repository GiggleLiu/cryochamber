import { useEffect, useMemo, useRef, useState } from 'react'
import { HubClient } from '../api/hubClient'
import { HubRouter } from '../api/hubRouter'
import { isUnauthorized } from '../api/types'
import { splitChamberKey } from '../lib/hubKeys'
import {
  buildVoiceWsUrl,
  VoiceSession,
  type VoiceCaption,
  type VoiceCard,
  type VoicePhase,
} from '../lib/voiceSession'
import { useAppStore } from '../store/appStore'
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

export function CallOverlay({ chamberId }: { chamberId: string }) {
  const chamber = useAppStore((s) => s.chambers.find((c) => c.id === chamberId))
  const client = useAppStore((s) => s.client)
  const mode = useAppStore((s) => s.mode)
  const endCall = useAppStore((s) => s.endCall)

  const [phase, setPhase] = useState<VoicePhase>('connecting')
  const [detail, setDetail] = useState<string | undefined>('Preparing microphone…')
  const [muted, setMuted] = useState(false)
  const [elapsed, setElapsed] = useState(0)
  const [maxSecs, setMaxSecs] = useState<number | null>(null)
  const [canAct, setCanAct] = useState(false)
  const [level, setLevel] = useState(0)
  const [showCaptions, setShowCaptions] = useState(true)
  const [captions, setCaptions] = useState<VoiceCaption[]>([])
  const [cards, setCards] = useState<VoiceCard[]>([])
  const [cardsOpen, setCardsOpen] = useState(false)
  const [unreadCards, setUnreadCards] = useState(0)
  const [noteOpen, setNoteOpen] = useState(false)
  const [noteText, setNoteText] = useState('')
  const [warning, setWarning] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)

  const sessionRef = useRef<VoiceSession | null>(null)
  const userHungUpRef = useRef(false)
  const hasErrorRef = useRef(false)
  const cardsOpenRef = useRef(cardsOpen)
  cardsOpenRef.current = cardsOpen
  const hubChamberId = useMemo(
    () => (mode === 'app' ? splitChamberKey(chamberId).chamberId : chamberId),
    [mode, chamberId],
  )
  const fetchBlob = useMemo(
    () => (client ? (url: string) => client.fetchBlobFor(chamberId, url) : undefined),
    [client, chamberId],
  )

  useEffect(() => {
    if (!client?.createVoiceTicket) {
      setError('This hub client does not support voice calls.')
      setPhase('ended')
      return
    }

    let cancelled = false
    let timer: ReturnType<typeof setInterval> | null = null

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
          return [...prev.slice(-11), { id: crypto.randomUUID(), speaker, text, final: isFinal }]
        })
      },
      onCard: (card) => {
        if (cancelled) return
        setCards((prev) => [card, ...prev])
        if (!cardsOpenRef.current) setUnreadCards((n) => n + 1)
      },
      onLevel: (_source, lvl) => {
        if (!cancelled) setLevel(lvl)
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
        // Unexpected server/provider disconnect: keep the overlay up with the
        // reason so the caller sees why the call ended instead of a silent drop.
        setPhase('ended')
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
          const ticket = await client.createVoiceTicket!(chamberId)
          return buildVoiceWsUrl(baseUrl, ticket.ws_path)
        }, hub)
      } catch (err) {
        session.dispose()
        if (cancelled) return
        if (isUnauthorized(err)) {
          endCall()
          return
        }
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
  }, [chamberId, client, endCall])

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

  function handleHangup() {
    userHungUpRef.current = true
    const session = sessionRef.current
    if (
      phase === 'connecting' ||
      phase === 'ending' ||
      phase === 'ended' ||
      error ||
      !session?.isConnected()
    ) {
      session?.dispose()
      endCall()
      return
    }
    session.hangup()
  }

  const orbScale = 1 + Math.min(0.28, level * 0.28)
  const latestCard = cards[0] ?? null
  const recentCaptions = captions.slice(-2)

  return (
    <div className="call-overlay" role="dialog" aria-modal="true" aria-label="Voice call">
      <header className="call-header">
        <div className="call-title-block">
          <strong className="call-room-name">{chamber?.name ?? 'Project call'}</strong>
          <div className="call-meta">
            <span className="call-timer">{formatTimer(elapsed)}</span>
            {maxSecs !== null && (
              <span className="call-cap"> / {formatTimer(maxSecs)}</span>
            )}
            <span className="call-badge">{canAct ? 'Collaborator' : 'Discuss'}</span>
          </div>
        </div>
        <button
          type="button"
          className={`call-chip-btn${showCaptions ? ' is-on' : ''}`}
          onClick={() => setShowCaptions((v) => !v)}
        >
          CC
        </button>
      </header>

      {warning && (
        <div className="call-banner call-banner-warn" role="status">
          {warning}
        </div>
      )}

      {error && (
        <div className="call-banner call-banner-error" role="alert">
          <AlertCircle size={18} />
          <span>{error}</span>
          <button type="button" className="call-chip-btn" onClick={handleHangup}>
            Close
          </button>
        </div>
      )}

      <main className="call-stage">
        <div className={`call-orb-wrap is-${phase}`}>
          <div
            className="call-orb-halo"
            style={{ transform: `scale(${orbScale.toFixed(3)})` }}
          />
          <div
            className="call-orb"
            style={{ transform: `scale(${(1 + (orbScale - 1) * 0.45).toFixed(3)})` }}
          />
        </div>

        <p className="call-status" role="status">
          {muted && phase === 'listening' ? 'Muted' : phaseLabel(phase, detail)}
        </p>

        {showCaptions && recentCaptions.length > 0 && (
          <div className="call-captions" aria-live="polite">
            {recentCaptions.map((c) => (
              <p key={c.id} className={`call-caption is-${c.speaker}`}>
                <span className="call-caption-who">{c.speaker === 'user' ? 'You' : 'Agent'}:</span>{' '}
                {c.text}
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
      </main>

      {cardsOpen && (
        <section className="call-drawer" aria-label="Shared technical cards">
          <div className="call-drawer-head">
            <strong>Shared during call ({cards.length})</strong>
            <button type="button" className="icon-btn" aria-label="Close cards" onClick={toggleCards}>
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
          {muted ? <MicOff size={22} /> : <Mic size={22} />}
          <span>{muted ? 'Unmute' : 'Mute'}</span>
        </button>

        <button
          type="button"
          className={`call-ctrl-btn${noteOpen ? ' is-active' : ''}`}
          aria-label="Paste note or link"
          onClick={() => setNoteOpen((v) => !v)}
          disabled={phase === 'ending' || phase === 'ended'}
        >
          <Message size={22} />
          <span>Note</span>
        </button>

        <button
          type="button"
          className="call-ctrl-btn"
          aria-label="Interrupt agent"
          onClick={() => sessionRef.current?.interrupt()}
          disabled={phase !== 'speaking'}
        >
          <StopCircle size={22} />
          <span>Interrupt</span>
        </button>

        <button
          type="button"
          className={`call-ctrl-btn${cardsOpen ? ' is-active' : ''}`}
          aria-label="Toggle visual cards"
          onClick={toggleCards}
        >
          <Layers size={22} />
          <span>Cards{unreadCards > 0 ? ` (${unreadCards})` : ''}</span>
        </button>

        <button
          type="button"
          className="call-hangup-btn"
          aria-label="End call"
          onClick={handleHangup}
        >
          <PhoneOff size={24} />
        </button>
      </footer>
    </div>
  )
}
