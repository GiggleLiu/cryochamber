import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import { HubClient, type VoiceTicketOptions } from '../api/hubClient'
import { HubRouter } from '../api/hubRouter'
import { ApiError, isUnauthorized, type VoiceAgentInfo } from '../api/types'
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
  formatVoiceAgentLanguages,
  parseVoiceAgent,
  parseVoiceAgents,
  preferredClientLanguages,
  resolveVoiceAgent,
} from '../lib/voiceAgent'
import {
  canSwitchAudioOutput,
  EMPTY_AUDIO_OUTPUT_STATE,
  isDirectSpeakerToggle,
  nextDirectSpeakerTarget,
  type AudioOutputDevice,
  type AudioOutputKind,
  type AudioOutputState,
} from '../lib/audioOutput'
import {
  AudioActivationRequiredError,
  buildVoiceWsUrl,
  prewarmVoiceAudio,
  VoiceSession,
  type VoiceCaption,
  type VoiceCard,
  type VoicePhase,
} from '../lib/voiceSession'
import {
  useAppStore,
  useIsOwner,
  useVoiceAgentPref,
  useVoiceAgents,
} from '../store/appStore'
import { MessageBody } from '../components/MessageBody'
import {
  renderUiMessage,
  t as tr,
  useI18n,
  useLanguagePref,
  type Locale,
  type UiMessage,
} from '../lib/i18n'
import {
  AlertCircle,
  Bluetooth,
  Check,
  ChevronDown,
  Close,
  Headphones,
  Layers,
  Message,
  Mic,
  MicOff,
  PhoneOff,
  Volume1,
  Volume2,
} from '../components/Icon'

function renderOutputKindIcon(kind: AudioOutputKind, size = 20) {
  switch (kind) {
    case 'speaker':
      return <Volume2 size={size} />
    case 'earpiece':
      return <Volume1 size={size} />
    case 'wired':
      return <Headphones size={size} />
    case 'bluetooth':
      return <Bluetooth size={size} />
    default:
      return <Volume2 size={size} />
  }
}

function outputShortLabelKey(kind: AudioOutputKind) {
  switch (kind) {
    case 'speaker':
      return 'call.audioOutputShort.speaker' as const
    case 'earpiece':
      return 'call.audioOutputShort.earpiece' as const
    case 'wired':
      return 'call.audioOutputShort.wired' as const
    case 'bluetooth':
      return 'call.audioOutputShort.bluetooth' as const
    default:
      return 'call.audioOutputShort.other' as const
  }
}

function formatDeviceLabel(
  device: AudioOutputDevice,
  index: number,
  locale: Locale,
): string {
  if (device.label) return device.label
  if (device.isDefault) return tr('call.audioOutputDefault', undefined, locale)
  switch (device.kind) {
    case 'earpiece':
      return tr('call.audioOutputEarpiece', undefined, locale)
    case 'speaker':
      return tr('call.audioOutputSpeaker', undefined, locale)
    case 'wired':
      return tr('call.audioOutputWired', undefined, locale)
    case 'bluetooth':
      return tr('call.audioOutputBluetooth', undefined, locale)
    default:
      return tr('call.audioOutputFallback', { index: index + 1 }, locale)
  }
}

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
  const languagePref = useLanguagePref()
  const chamber = useAppStore((s) => s.chambers.find((c) => c.id === chamberId))
  const client = useAppStore((s) => s.client)
  const mode = useAppStore((s) => s.mode)
  const hubs = useAppStore((s) => s.hubs)
  const endCall = useAppStore((s) => s.endCall)
  const minimized = useAppStore((s) => s.callMinimized)
  const setMinimized = useAppStore((s) => s.setCallMinimized)
  const setActiveCallBarState = useAppStore((s) => s.setActiveCallBarState)
  const setVoiceAgentPref = useAppStore((s) => s.setVoiceAgentPref)
  const callRequestId = useAppStore((s) => s.activeCallRequestId)
  const callCallback = useAppStore((s) => s.activeCallCallback)
  const isOwner = useIsOwner(chamberId)
  const storeVoiceAgents = useVoiceAgents(chamberId)
  const voiceAgentPref = useVoiceAgentPref(chamberId)
  const hubId = useMemo(() => splitChamberKey(chamberId).hubId, [chamberId])

  const [liveVoiceAgents, setLiveVoiceAgents] = useState<VoiceAgentInfo[] | null>(null)
  const availableAgents = liveVoiceAgents !== null ? liveVoiceAgents : storeVoiceAgents
  const preferredLangs = useMemo(() => preferredClientLanguages(languagePref), [languagePref])
  const resolvedPrefAgent = useMemo(
    () => resolveVoiceAgent(availableAgents, voiceAgentPref, preferredLangs),
    [availableAgents, voiceAgentPref, preferredLangs],
  )
  const [activeAgent, setActiveAgent] = useState<VoiceAgentInfo | null>(
    () => resolvedPrefAgent.agent,
  )
  const [agentPickerOpen, setAgentPickerOpen] = useState(false)

  const [attempt, setAttempt] = useState(0)
  const [phase, setPhase] = useState<VoicePhase>('connecting')
  const [detail, setDetail] = useState<UiMessage | null>({ key: 'call.preparingMic' })
  const [muted, setMuted] = useState(false)
  const [startedAtMs, setStartedAtMs] = useState<number | null>(null)
  const [endedElapsed, setEndedElapsed] = useState<number | null>(null)
  const [maxSecs, setMaxSecs] = useState<number | null>(null)
  const [canAct, setCanAct] = useState(false)
  const [recorded, setRecorded] = useState(true)
  const [privateHistory, setPrivateHistory] = useState(false)
  const [audioPlaying, setAudioPlaying] = useState(false)
  const [showCaptions, setShowCaptions] = useState(true)
  const [captions, setCaptions] = useState<VoiceCaption[]>([])
  const [cards, setCards] = useState<VoiceCard[]>([])
  const [cardsOpen, setCardsOpen] = useState(false)
  const [unreadCards, setUnreadCards] = useState(0)
  const [noteOpen, setNoteOpen] = useState(false)
  const [noteText, setNoteText] = useState('')
  const [audioOutput, setAudioOutput] = useState<AudioOutputState>(EMPTY_AUDIO_OUTPUT_STATE)
  const [outputPickerOpen, setOutputPickerOpen] = useState(false)
  const [switchingOutput, setSwitchingOutput] = useState(false)
  const [warning, setWarning] = useState<UiMessage | null>(null)
  const [notice, setNotice] = useState<UiMessage | null>(null)
  const [error, setError] = useState<UiMessage | null>(null)
  const [handoffNote, setHandoffNote] = useState<UiMessage | null>(null)
  const [needsAudioActivation, setNeedsAudioActivation] = useState(false)
  const [confirmEnd, setConfirmEnd] = useState(false)
  const clientRef = useRef(client)
  clientRef.current = client
  const availableAgentsRef = useRef(availableAgents)
  availableAgentsRef.current = availableAgents
  const voiceAgentPrefRef = useRef(voiceAgentPref)
  voiceAgentPrefRef.current = voiceAgentPref
  const preferredLangsRef = useRef(preferredLangs)
  preferredLangsRef.current = preferredLangs
  const desiredAgentIdRef = useRef<string | null>(resolvedPrefAgent.agent?.id ?? null)
  const lastConfirmedAgentRef = useRef<VoiceAgentInfo | null>(resolvedPrefAgent.agent)
  const pendingSwitchRef = useRef<{
    targetAgent: VoiceAgentInfo
    nextPref: string
    previousPref: string
    sent: boolean
  } | null>(null)
  if (!pendingSwitchRef.current) {
    desiredAgentIdRef.current = resolvedPrefAgent.agent?.id ?? null
  }

  const syncHubVoiceAgents = useCallback(
    (agents: VoiceAgentInfo[], allowEmpty = false) => {
      if (agents.length === 0 && !allowEmpty) return
      setLiveVoiceAgents(agents)
      if (hubId === '') {
        useAppStore.getState().setVoiceAgents(agents)
      } else {
        useAppStore.setState((s) => ({
          voiceAgentsByHub: { ...s.voiceAgentsByHub, [hubId]: agents },
        }))
      }
    },
    [hubId],
  )

  const refreshHubVoiceCatalog = useCallback(async (): Promise<VoiceAgentInfo[] | null> => {
    const activeClient = clientRef.current
    const targetClient =
      activeClient instanceof HubClient
        ? activeClient
        : activeClient instanceof HubRouter
          ? activeClient.forHub(hubId)
          : null
    if (!targetClient) return null
    try {
      const who = await targetClient.whoami()
      const fresh = parseVoiceAgents(who.voice_agents)
      syncHubVoiceAgents(fresh, true)
      return fresh
    } catch {
      return null
    }
  }, [hubId, syncHubVoiceAgents])

  const dialogRef = useRef<HTMLDialogElement>(null)
  const haloRef = useRef<HTMLDivElement>(null)
  const orbRef = useRef<HTMLDivElement>(null)
  const captionsRef = useRef<HTMLDivElement>(null)
  const captionsPinnedRef = useRef(true)
  const sessionRef = useRef<VoiceSession | null>(null)
  const userHungUpRef = useRef(false)
  const hasErrorRef = useRef(false)
  const privateHistoryRef = useRef(false)
  const btPermAskedRef = useRef(false)
  const cardsOpenRef = useRef(cardsOpen)
  cardsOpenRef.current = cardsOpen
  const stateRef = useRef({
    noteOpen,
    cardsOpen,
    outputPickerOpen,
    agentPickerOpen,
    phase,
    error,
    notice,
    confirmEnd,
  })
  stateRef.current = {
    noteOpen,
    cardsOpen,
    outputPickerOpen,
    agentPickerOpen,
    phase,
    error,
    notice,
    confirmEnd,
  }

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
    if (cur.outputPickerOpen) {
      setOutputPickerOpen(false)
      return true
    }
    if (cur.agentPickerOpen) {
      setAgentPickerOpen(false)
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
    privateHistoryRef.current = false
    btPermAskedRef.current = false
    pendingSwitchRef.current = null
    setMuted(false)
    setRecorded(true)
    setPrivateHistory(false)
    setAudioOutput(EMPTY_AUDIO_OUTPUT_STATE)
    setOutputPickerOpen(false)
    setAgentPickerOpen(false)
    setSwitchingOutput(false)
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
      onAudioOutputsChange: (next) => {
        if (cancelled) return
        setAudioOutput(next)
        if (!canSwitchAudioOutput(next)) {
          setOutputPickerOpen(false)
        }
      },
      onReady: (info) => {
        if (cancelled) return
        setCanAct(info.canAct)
        setRecorded(info.recorded)
        privateHistoryRef.current = info.privateHistory === true
        setPrivateHistory(info.privateHistory === true)
        setMaxSecs(info.maxSecs)
        if (info.voiceAgents && info.voiceAgents.length > 0) {
          syncHubVoiceAgents(info.voiceAgents)
        }
        if (info.agent) {
          lastConfirmedAgentRef.current = info.agent
        }
        const pending = pendingSwitchRef.current
        if (pending && info.agent && info.agent.id !== pending.targetAgent.id) {
          if (!pending.sent && session.isConnected()) {
            pending.sent = session.switchAgent(pending.targetAgent.id)
          }
          setActiveAgent(pending.targetAgent)
        } else {
          pendingSwitchRef.current = null
          if (info.agent) {
            setActiveAgent(info.agent)
          }
        }
        if (callStartedAt === null) {
          callStartedAt = Date.now()
          setStartedAtMs(callStartedAt)
        }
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
        if (cancelled) return
        if (pendingSwitchRef.current && /switch voice agent/i.test(msg)) {
          const { previousPref } = pendingSwitchRef.current
          pendingSwitchRef.current = null
          useAppStore.getState().setVoiceAgentPref(hubId, previousPref)
          desiredAgentIdRef.current = lastConfirmedAgentRef.current?.id ?? null
          setActiveAgent(lastConfirmedAgentRef.current)
          void refreshHubVoiceCatalog()
        }
        setWarning({ raw: msg })
      },
      onError: (msg) => {
        if (cancelled) return
        hasErrorRef.current = true
        setError({ raw: msg })
      },
      onSummaryReady: (messageId, reason, summaryPrivate) => {
        if (cancelled) return
        freezeElapsed()
        session.dispose()
        if (userHungUpRef.current && !hasErrorRef.current) {
          endCall()
          return
        }
        setPhase('ended')
        const savedSummary = messageId !== ''
        const isPrivate = summaryPrivate === true || privateHistoryRef.current
        if (isDurationLimitReason(reason) && !hasErrorRef.current) {
          setNotice({
            key: savedSummary
              ? isPrivate
                ? 'call.timeLimitSavedPrivate'
                : 'call.timeLimitNotice'
              : 'call.timeLimitPrivate',
          })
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
                    ? isPrivate
                      ? 'call.disconnectedSavedPrivateWithReason'
                      : 'call.disconnectedWithReason'
                    : 'call.disconnectedPrivateWithReason',
                  vars: { reason },
                }
              : {
                  key: savedSummary
                    ? isPrivate
                      ? 'call.disconnectedSavedPrivateUnexpected'
                      : 'call.disconnectedUnexpected'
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
          const buildTicketOpts = (agentId?: string | null): VoiceTicketOptions => {
            const opts: VoiceTicketOptions = {}
            if (callRequestId) {
              opts.callRequestId = callRequestId
              opts.callback = callCallback || attempt > 0
            }
            if (agentId) {
              opts.agentId = agentId
            }
            return opts
          }
          // Omit `agentId` for Auto on a single-agent/empty catalog so hot-swapping
          // a single server provider never sends an obsolete cached agent ID.
          const shouldSendExplicitAgent =
            Boolean(desiredAgentIdRef.current) &&
            (Boolean(voiceAgentPrefRef.current) || availableAgentsRef.current.length > 1)
          const requestedAgentId = shouldSendExplicitAgent ? desiredAgentIdRef.current : null
          const initialOpts = buildTicketOpts(requestedAgentId)
          let ticket
          try {
            ticket = await activeClient.createVoiceTicket!(
              chamberId,
              Object.keys(initialOpts).length > 0 ? initialOpts : undefined,
            )
          } catch (err) {
            if (!(err instanceof ApiError) || err.status !== 400 || !requestedAgentId) {
              throw err
            }
            const errBodyAgents = parseVoiceAgents(
              (err.body as { voice_agents?: unknown } | null | undefined)?.voice_agents,
            )
            const freshCatalog =
              errBodyAgents.length > 0
                ? (syncHubVoiceAgents(errBodyAgents, true), errBodyAgents)
                : await refreshHubVoiceCatalog()
            if (cancelled) return ''
            if (!freshCatalog || freshCatalog.some((a) => a.id === requestedAgentId)) {
              throw err
            }
            const currentPref = voiceAgentPrefRef.current
            const nextPref =
              currentPref && !freshCatalog.some((a) => a.id === currentPref) ? '' : currentPref
            if (nextPref !== currentPref) {
              useAppStore.getState().setVoiceAgentPref(hubId, nextPref)
            }
            const fallback = resolveVoiceAgent(
              freshCatalog,
              nextPref,
              preferredLangsRef.current,
            ).agent
            desiredAgentIdRef.current = fallback?.id ?? null
            if (!pendingSwitchRef.current) {
              setActiveAgent(fallback)
            }
            const retryAgentId =
              fallback && fallback.id !== requestedAgentId && freshCatalog.length > 1
                ? fallback.id
                : null
            const retryOpts = buildTicketOpts(retryAgentId)
            ticket = await activeClient.createVoiceTicket!(
              chamberId,
              Object.keys(retryOpts).length > 0 ? retryOpts : undefined,
            )
          }
          if (cancelled) return ''
          const ticketAgent = parseVoiceAgent(ticket.agent)
          if (ticketAgent) {
            lastConfirmedAgentRef.current = ticketAgent
            if (
              !pendingSwitchRef.current ||
              pendingSwitchRef.current.targetAgent.id === ticketAgent.id
            ) {
              pendingSwitchRef.current = null
              setActiveAgent(ticketAgent)
            }
          }
          const ticketAgents = parseVoiceAgents(ticket.voice_agents)
          if (ticketAgents.length > 0) {
            syncHubVoiceAgents(ticketAgents)
          }
          if (callRequestId) {
            useAppStore.getState().confirmCallRequestClaimed(chamberId, callRequestId)
          }
          return buildVoiceWsUrl(baseUrl, ticket.ws_path)
        }, hub)
        if (!cancelled && pendingSwitchRef.current && !pendingSwitchRef.current.sent) {
          const queued = pendingSwitchRef.current
          if (queued.targetAgent.id === lastConfirmedAgentRef.current?.id) {
            pendingSwitchRef.current = null
          } else if (session.isConnected()) {
            queued.sent = session.switchAgent(queued.targetAgent.id)
          }
        }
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
      pendingSwitchRef.current = null
      session.dispose()
      sessionRef.current = null
    }
    // Intentionally omit `client` and `voiceAgentPref` so updating an unrelated
    // hub in app mode or switching voice agents mid-call never tears down and
    // restarts an active voice session.
  }, [
    chamberId,
    endCall,
    attempt,
    callRequestId,
    callCallback,
    hubId,
    syncHubVoiceAgents,
    refreshHubVoiceCatalog,
  ])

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

  useEffect(() => {
    if (phase === 'ending' || phase === 'ended') {
      setOutputPickerOpen(false)
    }
    if (phase === 'ending') {
      setAgentPickerOpen(false)
    }
  }, [phase])

  function toggleMute() {
    const next = !muted
    setMuted(next)
    sessionRef.current?.setMuted(next)
  }

  function toggleCards() {
    const next = !cardsOpen
    setCardsOpen(next)
    if (next) {
      setUnreadCards(0)
      setOutputPickerOpen(false)
      setAgentPickerOpen(false)
      setNoteOpen(false)
    }
  }

  function toggleNote() {
    setNoteOpen(!noteOpen)
    if (!noteOpen) {
      setOutputPickerOpen(false)
      setAgentPickerOpen(false)
      setCardsOpen(false)
    }
  }

  function showOutputPicker(open: boolean) {
    setOutputPickerOpen(open)
    if (open) {
      setAgentPickerOpen(false)
      setCardsOpen(false)
      setNoteOpen(false)
    }
  }

  function toggleAgentPicker() {
    const next = !agentPickerOpen
    setAgentPickerOpen(next)
    if (next) {
      setOutputPickerOpen(false)
      setCardsOpen(false)
      setNoteOpen(false)
    }
  }

  function chooseVoiceAgent(nextPref: string) {
    const previousPref = pendingSwitchRef.current?.previousPref ?? voiceAgentPrefRef.current
    const { agent: targetAgent } = resolveVoiceAgent(availableAgents, nextPref, preferredLangs)
    desiredAgentIdRef.current = targetAgent?.id ?? null
    setAgentPickerOpen(false)
    if (!targetAgent) {
      setVoiceAgentPref(hubId, nextPref)
      return
    }

    const currentId = activeAgent?.id ?? lastConfirmedAgentRef.current?.id ?? null
    if (phase === 'ended' || Boolean(error) || Boolean(notice)) {
      pendingSwitchRef.current = null
      setVoiceAgentPref(hubId, nextPref)
      setActiveAgent(targetAgent)
      if (targetAgent.id !== currentId) {
        retryCall()
      }
      return
    }
    setVoiceAgentPref(hubId, nextPref)
    if (targetAgent.id === currentId && !pendingSwitchRef.current) {
      return
    }
    if (
      pendingSwitchRef.current &&
      !pendingSwitchRef.current.sent &&
      targetAgent.id === lastConfirmedAgentRef.current?.id
    ) {
      pendingSwitchRef.current = null
      setActiveAgent(targetAgent)
      return
    }
    setActiveAgent(targetAgent)
    const sent = sessionRef.current?.isConnected()
      ? sessionRef.current.switchAgent(targetAgent.id)
      : false
    pendingSwitchRef.current = {
      targetAgent,
      nextPref,
      previousPref,
      sent,
    }
  }

  async function changeOutput(
    action: (session: VoiceSession) => Promise<AudioOutputState>,
    showChoices = false,
  ) {
    const session = sessionRef.current
    if (!session || switchingOutput) return
    setSwitchingOutput(true)
    try {
      const next = await action(session)
      if (session !== sessionRef.current) return
      // The session reports changes via onAudioOutputsChange. A permission
      // grant authorizes discovery only, even if the headset disappeared.
      showOutputPicker(showChoices && canSwitchAudioOutput(next))
      setWarning((current) =>
        current && 'key' in current && current.key.startsWith('call.audioOutput') ? null : current,
      )
    } catch (err) {
      if (session !== sessionRef.current) return
      const msg = err instanceof Error ? err.message : String(err ?? '')
      setWarning({
        key: /bluetooth.*permission|SecurityException/i.test(msg)
          ? 'call.audioOutputBluetoothDenied'
          : 'call.audioOutputSwitchFailed',
      })
    } finally {
      if (session === sessionRef.current) setSwitchingOutput(false)
    }
  }

  function selectAudioOutput(deviceId: string) {
    return changeOutput((session) => session.setAudioOutput(deviceId))
  }

  function promptSystemAudioOutput() {
    return changeOutput((session) => session.promptWebAudioOutput())
  }

  function handleAudioOutputClick() {
    if (switchingOutput) return
    if (outputPickerOpen) {
      showOutputPicker(false)
      return
    }
    if (audioOutput.needsBluetoothPermission && !btPermAskedRef.current) {
      btPermAskedRef.current = true
      return changeOutput(
        (session) => session.refreshAudioOutputs({ requestBluetoothPermission: true }),
        true,
      )
    }
    const target = nextDirectSpeakerTarget(audioOutput)
    if (target) return selectAudioOutput(target)
    if (audioOutput.devices.length < 2 && audioOutput.canPromptSystemPicker) {
      return promptSystemAudioOutput()
    }
    showOutputPicker(true)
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
    pendingSwitchRef.current = null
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
  const showAudioOutputBtn = canSwitchAudioOutput(audioOutput)
  const directToggle = !outputPickerOpen && isDirectSpeakerToggle(audioOutput)
  const activeOutputDevice =
    audioOutput.devices.find((d) => d.id === audioOutput.activeId)
  const activeOutputKind: AudioOutputKind = activeOutputDevice?.kind ?? 'other'
  const outputBtnActive = outputPickerOpen || (directToggle && activeOutputKind === 'speaker')
  const outputBtnAria = directToggle
    ? activeOutputKind === 'speaker'
      ? t('call.toggleToEarpieceAria')
      : t('call.toggleToSpeakerAria')
    : t('call.audioOutputAria')
  const outputBtnLabel = t(outputShortLabelKey(activeOutputKind))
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
          <div className="call-header-actions">
            {availableAgents.length > 1 && (
              <button
                type="button"
                className={`call-chip-btn call-agent-chip${agentPickerOpen ? ' is-on' : ''}`}
                aria-label={t('call.voiceAgentAria', {
                  name: activeAgent?.name ?? resolvedPrefAgent.agent?.name ?? t('voice.agentTitle'),
                })}
                aria-expanded={agentPickerOpen}
                disabled={phase === 'ending'}
                onClick={toggleAgentPicker}
              >
                <span className="call-agent-chip-label">
                  {activeAgent?.name ?? resolvedPrefAgent.agent?.name ?? t('voice.agentTitle')}
                </span>
                <ChevronDown size={14} />
              </button>
            )}
            <button
              type="button"
              className={`call-chip-btn${showCaptions ? ' is-on' : ''}`}
              aria-pressed={showCaptions}
              onClick={() => setShowCaptions((v) => !v)}
            >
              CC
            </button>
          </div>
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

        {(privateHistory || !recorded) &&
          startedAtMs !== null &&
          phase !== 'ended' &&
          !renderedError &&
          !renderedNotice && (
            <p className="call-private-note" role="status">
              {privateHistory ? t('call.visitorPrivateHistoryNotice') : t('call.visitorPrivateNotice')}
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

        {agentPickerOpen && availableAgents.length > 1 && (
          <section
            className="call-drawer call-output-drawer"
            role="region"
            aria-label={t('call.voiceAgentDrawerLabel')}
          >
            <div className="call-drawer-head">
              <strong>{t('voice.agentTitle')}</strong>
              <button
                type="button"
                className="icon-btn"
                aria-label={t('call.closeVoiceAgent')}
                onClick={() => setAgentPickerOpen(false)}
              >
                <Close size={20} />
              </button>
            </div>
            <div className="call-drawer-body">
              <div
                className="call-output-list"
                role="radiogroup"
                aria-label={t('voice.agentTitle')}
              >
                <button
                  type="button"
                  role="radio"
                  aria-checked={resolvedPrefAgent.isAuto}
                  className={`call-output-option${resolvedPrefAgent.isAuto ? ' is-active' : ''}`}
                  onClick={() => chooseVoiceAgent('')}
                >
                  <span className="call-output-option-text">
                    <span className="call-output-option-label">{t('voice.agentAuto')}</span>
                    {resolvedPrefAgent.autoAgent && (
                      <span className="call-output-option-langs">
                        {resolvedPrefAgent.autoAgent.name}
                      </span>
                    )}
                  </span>
                  {resolvedPrefAgent.isAuto && (
                    <span className="call-output-option-check" aria-hidden="true">
                      <Check size={18} />
                    </span>
                  )}
                </button>
                {availableAgents.map((agent) => {
                  const isSelected = !resolvedPrefAgent.isAuto && voiceAgentPref === agent.id
                  const langs = formatVoiceAgentLanguages(agent.languages)
                  return (
                    <button
                      key={agent.id}
                      type="button"
                      role="radio"
                      aria-checked={isSelected}
                      className={`call-output-option${isSelected ? ' is-active' : ''}`}
                      onClick={() => chooseVoiceAgent(agent.id)}
                    >
                      <span className="call-output-option-text">
                        <span className="call-output-option-label">{agent.name}</span>
                        {langs && <span className="call-output-option-langs">{langs}</span>}
                      </span>
                      {isSelected && (
                        <span className="call-output-option-check" aria-hidden="true">
                          <Check size={18} />
                        </span>
                      )}
                    </button>
                  )
                })}
              </div>
            </div>
          </section>
        )}

        {outputPickerOpen && (
          <section
            className="call-drawer call-output-drawer"
            role="region"
            aria-label={t('call.audioOutputDrawerLabel')}
          >
            <div className="call-drawer-head">
              <strong>{t('call.audioOutputTitle')}</strong>
              <button
                type="button"
                className="icon-btn"
                aria-label={t('call.closeAudioOutput')}
                onClick={() => setOutputPickerOpen(false)}
              >
                <Close size={20} />
              </button>
            </div>
            <div className="call-drawer-body">
              {audioOutput.devices.length === 0 ? (
                <p className="call-drawer-empty">{t('call.audioOutputEmpty')}</p>
              ) : (
                <div className="call-output-list" role="radiogroup" aria-label={t('call.audioOutputTitle')}>
                  {audioOutput.devices.map((device, index) => {
                    const isActive = device.id === audioOutput.activeId
                    return (
                      <button
                        key={device.id || '__system_default__'}
                        type="button"
                        role="radio"
                        aria-checked={isActive}
                        className={`call-output-option${isActive ? ' is-active' : ''}`}
                        disabled={switchingOutput}
                        onClick={() => void selectAudioOutput(device.id)}
                      >
                        <span className="call-output-option-icon" aria-hidden="true">
                          {renderOutputKindIcon(device.kind, 18)}
                        </span>
                        <span className="call-output-option-label">
                          {formatDeviceLabel(device, index, locale)}
                        </span>
                        {isActive && (
                          <span className="call-output-option-check" aria-hidden="true">
                            <Check size={18} />
                          </span>
                        )}
                      </button>
                    )
                  })}
                </div>
              )}
              {audioOutput.canPromptSystemPicker && (
                <button
                  type="button"
                  className="call-output-more-btn"
                  disabled={switchingOutput}
                  onClick={() => void promptSystemAudioOutput()}
                >
                  {t('call.audioOutputChooseAnother')}
                </button>
              )}
            </div>
          </section>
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

        {showAudioOutputBtn && (
          <button
            type="button"
            className={`call-ctrl-btn${outputBtnActive ? ' is-active' : ''}`}
            aria-label={outputBtnAria}
            aria-pressed={directToggle ? activeOutputKind === 'speaker' : undefined}
            aria-expanded={!directToggle && audioOutput.devices.length >= 2 ? outputPickerOpen : undefined}
            onClick={() => void handleAudioOutputClick()}
            disabled={switchingOutput || phase === 'ending' || phase === 'ended'}
          >
            {renderOutputKindIcon(activeOutputKind, 20)}
            <span>{outputBtnLabel}</span>
          </button>
        )}

        <button
          type="button"
          className={`call-ctrl-btn${noteOpen ? ' is-active' : ''}`}
          aria-label={t('call.noteAria')}
          onClick={toggleNote}
          disabled={phase === 'connecting' || phase === 'ending' || phase === 'ended'}
        >
          <Message size={20} />
          <span>{t('call.note')}</span>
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
