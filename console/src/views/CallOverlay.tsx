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
import { renderUiMessage, t as tr, useI18n, type Locale, type UiMessage } from '../lib/i18n'
import {
  AlertCircle,
  ChevronDown,
  Close,
  FileText,
  FileTextOff,
  Layers,
  Message,
  Mic,
  MicOff,
  PhoneOff,
} from '../components/Icon'

function phaseLabel(
  phase: VoicePhase,
  detail: UiMessage | null | undefined,
  locale: Locale,
  recorded: boolean,
): string {
  const detailText = renderUiMessage(detail, locale)
  if (detailText) return detailText
  switch (phase) {
    case 'connecting':
      return tr('call.phase.connecting', undefined, locale)
    case 'listening':
      return tr('call.phase.listening', undefined, locale)
    case 'thinking':
      return tr('call.phase.thinking', undefined, locale)
    case 'speaking':
      return tr('call.phase.speaking', undefined, locale)
    case 'ending':
      return tr(recorded ? 'call.phase.ending' : 'call.phase.endingPrivate', undefined, locale)
    case 'ended':
      return tr('call.phase.ended', undefined, locale)
  }
}

function isDurationLimitReason(reason?: string): boolean {
  return Boolean(reason && /duration limit|time limit|max_secs|max duration/i.test(reason))
}

export function CallOverlay({ chamberId }: { chamberId: string }) {
  const { locale, t } = useI18n()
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
  const [detail, setDetail] = useState<UiMessage | null>({ key: 'call.preparingMic' })
  const [muted, setMuted] = useState(false)
  const [startedAtMs, setStartedAtMs] = useState<number | null>(null)
  const [endedElapsed, setEndedElapsed] = useState<number | null>(null)
  const [maxSecs, setMaxSecs] = useState<number | null>(null)
  const [canAct, setCanAct] = useState(false)
  const [recorded, setRecorded] = useState(true)
  const [recordingPending, setRecordingPending] = useState(false)
  const [audioPlaying, setAudioPlaying] = useState(false)
  const [showCaptions, setShowCaptions] = useState(true)
  const [captions, setCaptions] = useState<VoiceCaption[]>([])
  const [cards, setCards] = useState<VoiceCard[]>([])
  const [cardsOpen, setCardsOpen] = useState(false)
  const [unreadCards, setUnreadCards] = useState(0)
  const [noteOpen, setNoteOpen] = useState(false)
  const [noteText, setNoteText] = useState('')
  const [warning, setWarning] = useState<UiMessage | null>(null)
  const [notice, setNotice] = useState<UiMessage | null>(null)
  const [error, setError] = useState<UiMessage | null>(null)
  const [handoffNote, setHandoffNote] = useState<UiMessage | null>(null)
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
      setError({ key: 'call.unsupported' })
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
    setRecorded(true)
    setRecordingPending(false)
    setPhase('connecting')
    setDetail({ key: 'call.preparingMic' })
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
        setDetail(nextDetail ? { raw: nextDetail } : null)
        setCaptions((prev) => applyVoicePhaseToCaptions(prev, nextPhase))
      },
      onPlaybackChange: (playing) => {
        if (!cancelled) setAudioPlaying(playing)
      },
      onReady: (info) => {
        if (cancelled) return
        setCanAct(info.canAct)
        setRecorded(info.recorded)
        setRecordingPending(false)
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
          setHandoffNote(card.title ? { raw: card.title } : { key: 'call.handedOff' })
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
        if (!cancelled) setWarning({ raw: msg })
      },
      onRecordingChange: (next) => {
        if (cancelled) return
        setRecorded(next)
        setWarning((prev) =>
          prev && 'key' in prev && prev.key === 'call.recordingToggleFailed' ? null : prev,
        )
      },
      onError: (msg) => {
        if (cancelled) return
        hasErrorRef.current = true
        setError({ raw: msg })
      },
      onSummaryReady: (messageId, reason) => {
        if (cancelled) return
        freezeElapsed()
        session.dispose()
        if (userHungUpRef.current && !hasErrorRef.current) {
          endCall()
          return
        }
        setPhase('ended')
        const savedSummary = messageId !== ''
        if (isDurationLimitReason(reason) && !hasErrorRef.current) {
          setNotice({ key: savedSummary ? 'call.timeLimitNotice' : 'call.timeLimitPrivate' })
          return
        }
        // Unexpected server/provider disconnect: keep the overlay up with the
        // reason so the caller sees why the call ended instead of a silent drop.
        if (!hasErrorRef.current) {
          hasErrorRef.current = true
          setError(
            reason && reason !== 'client hangup'
              ? {
                  key: savedSummary
                    ? 'call.disconnectedWithReason'
                    : 'call.disconnectedPrivateWithReason',
                  vars: { reason },
                }
              : {
                  key: savedSummary
                    ? 'call.disconnectedUnexpected'
                    : 'call.disconnectedPrivateUnexpected',
                },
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
          setError({ key: 'call.connectionDropped' })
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
          setDetail({ key: 'call.tapToConnectDetail' })
          return
        }
        hasErrorRef.current = true
        setError(err instanceof Error ? { raw: err.message } : { key: 'call.startFailed' })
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

  async function toggleRecording() {
    if (
      !canAct ||
      recordingPending ||
      phase === 'connecting' ||
      phase === 'ending' ||
      phase === 'ended'
    ) {
      return
    }
    const next = !recorded
    setRecordingPending(true)
    try {
      const res = await sessionRef.current?.setRecording(next)
      if (!res || (!res.ok && res.reason !== 'cancelled')) {
        setWarning({ key: 'call.recordingToggleFailed' })
      }
    } finally {
      setRecordingPending(false)
    }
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
      setWarning({ key: 'call.noteWaitConnect' })
      return
    }
    const ok = await sessionRef.current?.sendNote(text)
    if (!ok) {
      setWarning({ key: 'call.noteNotReady' })
      return
    }
    setNoteText('')
    setNoteOpen(false)
  }

  function retryCall() {
    prewarmVoiceAudio()
    setMuted(false)
    setRecorded(true)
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
  const roleBadge = isOwner ? t('role.owner') : canAct ? t('role.collaborator') : t('role.discuss')
  const orbPhase: VoicePhase = phase === 'listening' && audioPlaying ? 'speaking' : phase
  const canInterrupt =
    (phase === 'speaking' || audioPlaying) &&
    phase !== 'connecting' &&
    phase !== 'ending' &&
    phase !== 'ended'
  const renderedWarning = renderUiMessage(warning, locale)
  const renderedNotice = renderUiMessage(notice, locale)
  const renderedError = renderUiMessage(error, locale)
  const renderedHandoffNote = renderUiMessage(handoffNote, locale)
  const statusText =
    muted && phase === 'listening' && !audioPlaying
      ? t('call.phase.muted')
      : phase === 'listening' && audioPlaying
        ? phaseLabel('speaking', null, locale, recorded)
        : phaseLabel(phase, detail, locale, recorded)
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
      chamberName: chamber?.name ?? t('call.projectCall'),
      hubLabel,
      phase,
      statusText,
      startedAtMs,
      endedElapsed,
      muted,
      warning: renderedWarning,
      handoffNote: renderedHandoffNote,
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
    renderedWarning,
    renderedHandoffNote,
    setActiveCallBarState,
    t,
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
        aria-label={t('call.dialogLabel')}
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
            aria-label={t('call.minimize')}
            onClick={() => setMinimized(true)}
            disabled={!canMinimize}
          >
            <ChevronDown size={22} />
          </button>
          <div className="call-title-block">
            <strong className="call-room-name">{chamber?.name ?? t('call.projectCall')}</strong>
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
          <span>{t('call.confirmEnd')}</span>
          <div className="call-banner-actions">
            <button type="button" className="call-chip-btn" onClick={() => setConfirmEnd(false)}>
              {t('call.stay')}
            </button>
            <button type="button" className="call-chip-btn is-danger" onClick={handleHangup}>
              {t('call.endCall')}
            </button>
          </div>
        </div>
      )}

      {renderedWarning && (
        <div className="call-banner call-banner-warn" role="status">
          <span>{renderedWarning}</span>
        </div>
      )}

      {needsAudioActivation && !error && (
        <div className="call-banner call-banner-info" role="status">
          <span>{t('call.autoplayBanner')}</span>
          <div className="call-banner-actions">
            <button type="button" className="call-chip-btn is-on" onClick={retryCall}>
              {t('call.tapToConnect')}
            </button>
            <button type="button" className="call-chip-btn" onClick={handleHangup}>
              {t('common.cancel')}
            </button>
          </div>
        </div>
      )}

      {renderedNotice && !renderedError && (
        <div className="call-banner call-banner-info" role="status">
          <span>{renderedNotice}</span>
          <div className="call-banner-actions">
            <button type="button" className="call-chip-btn is-on" onClick={retryCall}>
              {t('call.callAgain')}
            </button>
            <button type="button" className="call-chip-btn" onClick={handleHangup}>
              {t('common.done')}
            </button>
          </div>
        </div>
      )}

      {renderedError && (
        <div className="call-banner call-banner-error" role="alert">
          <AlertCircle size={18} />
          <span className="call-banner-text">{renderedError}</span>
          <div className="call-banner-actions">
            <button type="button" className="call-chip-btn is-on" onClick={retryCall}>
              {t('common.retry')}
            </button>
            <button type="button" className="call-chip-btn" onClick={handleHangup}>
              {t('common.close')}
            </button>
          </div>
        </div>
      )}

      <main className="call-stage">
        <button
          type="button"
          className={`call-orb-wrap is-${orbPhase}`}
          aria-label={t('call.interruptAria')}
          disabled={!canInterrupt}
          onClick={() => sessionRef.current?.interrupt()}
        >
          <div ref={haloRef} className="call-orb-halo" />
          <div ref={orbRef} className="call-orb" />
        </button>

        <p className="call-status" role="status">
          {statusText}
        </p>

        {!recorded && startedAtMs !== null && phase !== 'ended' && !renderedError && !renderedNotice && (
          <p className="call-private-note" role="status">
            {canAct ? t('call.noSummaryNotice') : t('call.visitorPrivateNotice')}
          </p>
        )}

        {renderedHandoffNote && (
          <div className="call-handoff-chip" role="status">
            <span className="voice-live-dot" aria-hidden="true" />
            <span>{t('call.handedOffChip', { note: renderedHandoffNote })}</span>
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
                <span className="call-caption-who">
                  {c.speaker === 'user' ? t('call.speakerYou') : t('call.speakerAgent')}:
                </span>{' '}
                {c.text}
                {c.interrupted && <span className="call-caption-cut">{t('call.interrupted')}</span>}
              </p>
            ))}
          </div>
        )}

        {!cardsOpen && latestCard && (
          <button type="button" className="call-card-peek" onClick={toggleCards}>
            <Layers size={16} />
            <span className="call-card-peek-title">{latestCard.title}</span>
            <span className="call-card-peek-count">
              {cards.length === 1 ? t('call.viewCard') : t('call.cardCount', { count: cards.length })}
            </span>
          </button>
        )}

        {cardsOpen && (
          <section className="call-drawer" aria-label={t('call.cardsDrawerLabel')}>
            <div className="call-drawer-head">
              <strong>{t('call.cardsDrawerTitle', { count: cards.length })}</strong>
              <button
                type="button"
                className="icon-btn"
                aria-label={t('call.closeCards')}
                onClick={toggleCards}
              >
                <Close size={20} />
              </button>
            </div>
            <div className="call-drawer-body">
              {cards.length === 0 ? (
                <p className="call-drawer-empty">{t('call.cardsEmpty')}</p>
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
            placeholder={t('call.notePlaceholder')}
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
            {t('common.send')}
          </button>
          <button
            type="button"
            className="icon-btn"
            aria-label={t('call.cancelNote')}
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
          aria-label={muted ? t('call.unmuteAria') : t('call.muteAria')}
          onClick={toggleMute}
          disabled={phase === 'ending' || phase === 'ended'}
        >
          {muted ? <MicOff size={20} /> : <Mic size={20} />}
          <span>{muted ? t('call.unmute') : t('call.mute')}</span>
        </button>

        <button
          type="button"
          className={`call-ctrl-btn${noteOpen ? ' is-active' : ''}`}
          aria-label={t('call.noteAria')}
          onClick={() => setNoteOpen((v) => !v)}
          disabled={phase === 'connecting' || phase === 'ending' || phase === 'ended'}
        >
          <Message size={20} />
          <span>{t('call.note')}</span>
        </button>

        <button
          type="button"
          className={`call-ctrl-btn${!recorded ? ' is-active' : ''}`}
          aria-label={recorded ? t('call.disableSummaryAria') : t('call.enableSummaryAria')}
          aria-pressed={!recorded}
          onClick={() => void toggleRecording()}
          disabled={
            !canAct ||
            recordingPending ||
            phase === 'connecting' ||
            phase === 'ending' ||
            phase === 'ended'
          }
        >
          {recorded ? <FileText size={20} /> : <FileTextOff size={20} />}
          <span>{recorded ? t('call.summary') : t('call.noSummary')}</span>
        </button>

        <button
          type="button"
          className={`call-ctrl-btn${cardsOpen ? ' is-active' : ''}`}
          aria-label={t('call.cardsAria')}
          onClick={toggleCards}
        >
          <Layers size={20} />
          <span>{unreadCards > 0 ? t('call.cardsUnread', { count: unreadCards }) : t('call.cards')}</span>
        </button>

        <button
          type="button"
          className="call-hangup-btn"
          aria-label={t('call.endCall')}
          onClick={handleHangup}
        >
          <PhoneOff size={22} />
        </button>
      </footer>
    </dialog>
    </>
  )
}
