/**
 * Full-duplex voice call engine bridging browser/Tauri AudioWorklet PCM
 * streams to Cryohub's `/api/chambers/{id}/voice` WebSocket gateway.
 */

import type { VoiceAgentInfo } from '../api/types'
import type { HubAccount } from '../store/hubs'
import { parseVoiceAgent, parseVoiceAgents } from './voiceAgent'
import {
  EMPTY_AUDIO_OUTPUT_STATE,
  listNativeAudioOutputs,
  normalizeWebAudioOutputs,
  prepareNativeCallAudio,
  resetNativeAudioOutput,
  setNativeAudioOutput,
  supportsAudioContextSinkId,
  supportsMediaElementSinkId,
  supportsSelectAudioOutput,
  type AudioOutputBackend,
  type AudioOutputState,
} from './audioOutput'
import { isAndroidTauri, isTauri } from './env'
import { tauriChannel, tauriInvoke } from './tauri'

export type VoicePhase = 'connecting' | 'listening' | 'thinking' | 'speaking' | 'ending' | 'ended'

export interface VoiceCaption {
  id: string
  speaker: 'user' | 'agent'
  text: string
  final: boolean
  interrupted?: boolean
  /** Provider-assigned utterance/item ID linking deltas and final revisions. */
  utteranceId?: string
  /** True when the caption came from an explicit caller-pasted text note
   * rather than live ASR (never eligible for ASR revision merging). */
  isNote?: boolean
  /** Internal lifecycle marker: set when `speaking` begins so returning to
   * `listening` finalizes this user utterance even if the response emitted no
   * agent text (e.g. audio-only or cancelled response), without closing a
   * newer barge-in partial started during speech. */
  closeOnListen?: boolean
  /** Internal lifecycle marker: set when a user partial was closed solely by
   * a `listening` phase transition (never finalized by the provider), allowing
   * a delayed `input_audio_transcription.completed` event for that same
   * utterance to refine it in place instead of appending a duplicate bubble. */
  autoClosed?: boolean
  /** Wall-clock timestamp (ms) when `autoClosed` was set, bounding unidentified
   * cross-turn revision matching to a short window. */
  autoClosedAtMs?: number
  /** Immutable baseline text captured when the turn was locked on `speaking` or
   * `autoClosed`, preventing multi-step partial updates from drifting into a
   * distinct instruction. */
  strictBaseline?: string
}

export interface VoiceCard {
  id: string
  kind: 'code' | 'markdown' | 'links' | 'delegated' | string
  title: string
  body: string
  source?: string | null
}

export interface VoiceCallbacks {
  onPhase(phase: VoicePhase, detail?: string): void
  /** Reports whether audible downlink speech playback is currently active
   * (independent of server `phase` so caption turn boundaries are never masked
   * while bursty audio drains and Interrupt stays available across `listening`
   * and `thinking`). */
  onPlaybackChange?(playing: boolean): void
  /** Reports available audio output routes and the currently active route. */
  onAudioOutputsChange?(state: AudioOutputState): void
  onReady(info: {
    callId: string
    canAct: boolean
    recorded: boolean
    privateHistory?: boolean
    maxSecs: number | null
    provider: string
    agent?: VoiceAgentInfo | null
    voiceAgents?: VoiceAgentInfo[]
  }): void
  onCaption(
    speaker: 'user' | 'agent',
    text: string,
    isFinal: boolean,
    isNote?: boolean,
    utteranceId?: string,
  ): void
  onBargeIn?(): void
  onCard(card: VoiceCard): void
  onLevel(source: 'mic' | 'agent', level: number): void
  onWarning(message: string): void
  onError(message: string): void
  onSummaryReady(messageId: string, reason?: string, privateHistory?: boolean): void
  onClosed(): void
}

/** Pre-warmed AudioContext created synchronously inside the user's Call tap
 * gesture so iOS Safari allows audio capture and playback once CallOverlay mounts. */
let prewarmedAudioCtx: AudioContext | null = null

export function prewarmVoiceAudio(): AudioContext | null {
  if (typeof window === 'undefined') return null
  const AudioCtx =
    window.AudioContext ||
    (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext
  if (!AudioCtx) return null
  if (prewarmedAudioCtx && prewarmedAudioCtx.state !== 'closed') {
    if (prewarmedAudioCtx.state === 'suspended') {
      void prewarmedAudioCtx.resume().catch(() => {})
    }
    return prewarmedAudioCtx
  }
  try {
    const ctx = new AudioCtx()
    if (ctx.state === 'suspended') {
      void ctx.resume().catch(() => {})
    }
    prewarmedAudioCtx = ctx
    return ctx
  } catch {
    return null
  }
}

export function consumePrewarmedVoiceAudio(): AudioContext | null {
  const ctx = prewarmedAudioCtx
  prewarmedAudioCtx = null
  if (!ctx || ctx.state === 'closed') return null
  return ctx
}

export function discardPrewarmedVoiceAudio(): void {
  const ctx = prewarmedAudioCtx
  prewarmedAudioCtx = null
  if (ctx && ctx.state !== 'closed') {
    void ctx.close().catch(() => {})
  }
}

/** Platform-aware recovery hint when microphone access is denied. */
export function microphoneDeniedGuidance(): string {
  const ua = typeof navigator !== 'undefined' ? navigator.userAgent : ''
  if (isTauri() && /Android/i.test(ua)) {
    return 'Microphone permission was denied. Enable Microphone for Cryochamber in Android Settings → Apps → Cryochamber → Permissions, then try again.'
  }
  if (/iPhone|iPad|iPod/i.test(ua)) {
    return 'Microphone permission was denied. Tap the address bar settings icon (aA) → Website Settings → Microphone → Allow, then try again.'
  }
  return 'Microphone permission was denied. Allow microphone access for this site in your browser settings, then try again.'
}

export class AudioActivationRequiredError extends Error {
  constructor() {
    super('Tap Connect to enable microphone and speaker audio.')
    this.name = 'AudioActivationRequiredError'
  }
}

const AUDIO_RESUME_TIMEOUT_MS = 500
// Two attempts + retry delay (12s + 0.35s + 12s = 24.35s) fit inside the
// server's 30-second single-use voice ticket lifetime.
const WS_CONNECT_TIMEOUT_MS = 12_000
const WS_RETRY_DELAY_MS = 350

class WsPreOpenError extends Error {
  constructor(
    message: string,
    readonly retryable: boolean,
  ) {
    super(message)
    this.name = 'WsPreOpenError'
  }
}

interface Transport {
  sendBinary(buffer: ArrayBuffer): void
  sendText(text: string): void
  sendTextChecked?(text: string): Promise<boolean>
  close(): void
}

function toBase64(bytes: Uint8Array): string {
  let bin = ''
  for (let i = 0; i < bytes.length; i++) bin += String.fromCharCode(bytes[i])
  return btoa(bin)
}

function fromBase64(b64: string): ArrayBuffer {
  const bin = atob(b64)
  const out = new Uint8Array(bin.length)
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i)
  return out.buffer
}

/** Build the WebSocket URL for a hub base URL (or current browser origin) and
 * the `ws_path` returned by `POST /api/chambers/{id}/voice/ticket`. */
export function buildVoiceWsUrl(baseUrl: string, wsPath: string): string {
  const origin = baseUrl ? baseUrl.replace(/\/+$/, '') : window.location.origin
  const wsOrigin = origin.replace(/^https:/i, 'wss:').replace(/^http:/i, 'ws:')
  return wsOrigin + (wsPath.startsWith('/') ? wsPath : '/' + wsPath)
}

interface NativeWsEvent {
  open?: boolean
  text?: string
  bin_b64?: string
  error?: string
  closed?: boolean
}

async function openTransport(
  wsUrl: string,
  hub: HubAccount | undefined,
  handlers: {
    onOpen(): void
    onText(text: string): void
    onBinary(buf: ArrayBuffer): void
    onError(msg: string): void
    onClose(): void
  },
  signal?: AbortSignal,
): Promise<Transport> {
  if (signal?.aborted) {
    throw new WsPreOpenError('Voice call canceled before connecting.', false)
  }
  // Inside the native Tauri shell, the WebView CSP deliberately withholds
  // external hub origins from `connect-src`, so every voice WebSocket rides
  // the Rust bridge (enforcing pinned fingerprints for self-signed hubs,
  // system roots for standard HTTPS hubs, and explicit opt-in for plain HTTP).
  if (isTauri()) {
    const id = `ws_${crypto.randomUUID()}`
    const sha256 = hub && hub.trust.kind === 'pinned' ? hub.trust.sha256 : null
    const allowInsecure = hub?.trust.kind === 'plain-http'
    const channel = tauriChannel<NativeWsEvent>((ev) => {
      if (ev.open) handlers.onOpen()
      else if (typeof ev.text === 'string') handlers.onText(ev.text)
      else if (typeof ev.bin_b64 === 'string') handlers.onBinary(fromBase64(ev.bin_b64))
      else if (typeof ev.error === 'string') handlers.onError(ev.error)
      else if (ev.closed) handlers.onClose()
    })
    await tauriInvoke('pinned_ws_connect', {
      id,
      url: wsUrl,
      sha256,
      allowInsecure,
      onEvent: channel,
    })
    return {
      sendBinary(buffer: ArrayBuffer) {
        void tauriInvoke('pinned_ws_send_bin', {
          id,
          dataB64: toBase64(new Uint8Array(buffer)),
        }).catch(() => {})
      },
      sendText(text: string) {
        void tauriInvoke('pinned_ws_send_text', { id, text }).catch(() => {})
      },
      async sendTextChecked(text: string): Promise<boolean> {
        try {
          await tauriInvoke('pinned_ws_send_text', { id, text })
          return true
        } catch {
          return false
        }
      },
      close() {
        void tauriInvoke('pinned_ws_close', { id }).catch(() => {})
      },
    }
  }

  try {
    return await openBrowserWebSocket(wsUrl, handlers, signal)
  } catch (err) {
    // On mobile/cellular networks, the brand-new TCP+TLS handshake for a
    // WebSocket upgrade can drop once (`code 1006`) before reaching cryohub,
    // leaving the single-use ticket unconsumed. Retry once cleanly before
    // surfacing an error so an incoming call answer isn't lost to one hiccup.
    if (err instanceof WsPreOpenError && err.retryable && !signal?.aborted) {
      const waited = await abortableDelay(WS_RETRY_DELAY_MS, signal)
      if (waited && !signal?.aborted) {
        return await openBrowserWebSocket(wsUrl, handlers, signal)
      }
    }
    throw err
  }
}

function abortableDelay(ms: number, signal?: AbortSignal): Promise<boolean> {
  if (signal?.aborted) return Promise.resolve(false)
  return new Promise<boolean>((resolve) => {
    const onAbort = () => {
      clearTimeout(timer)
      resolve(false)
    }
    const timer = setTimeout(() => {
      signal?.removeEventListener('abort', onAbort)
      resolve(true)
    }, ms)
    signal?.addEventListener('abort', onAbort, { once: true })
  })
}

function matchesWsOrigin(blockedUri: string, wsUrl: string): boolean {
  if (!blockedUri) return true
  if (blockedUri === 'ws' || blockedUri === 'wss' || blockedUri === 'ws:' || blockedUri === 'wss:') {
    return true
  }
  try {
    const target = new URL(wsUrl)
    const blocked = new URL(blockedUri)
    return blocked.protocol === target.protocol && blocked.host === target.host
  } catch {
    return blockedUri.startsWith('ws:') || blockedUri.startsWith('wss:')
  }
}

function openBrowserWebSocket(
  wsUrl: string,
  handlers: {
    onOpen(): void
    onText(text: string): void
    onBinary(buf: ArrayBuffer): void
    onError(msg: string): void
    onClose(): void
  },
  signal?: AbortSignal,
): Promise<Transport> {
  return new Promise<Transport>((resolve, reject) => {
    if (signal?.aborted) {
      reject(new WsPreOpenError('Voice call canceled before connecting.', false))
      return
    }
    let cspBlockedDirective: string | null = null
    const onCspViolation = (ev: Event) => {
      const violation = ev as SecurityPolicyViolationEvent
      if (violation.disposition && violation.disposition !== 'enforce') return
      const directive = violation.effectiveDirective || violation.violatedDirective || ''
      const blocked = violation.blockedURI || ''
      if (directive.startsWith('connect-src') && matchesWsOrigin(blocked, wsUrl)) {
        cspBlockedDirective = directive
      }
    }
    if (typeof window !== 'undefined' && typeof window.addEventListener === 'function') {
      window.addEventListener('securitypolicyviolation', onCspViolation)
    }
    const stopCspWatch = () => {
      if (typeof window !== 'undefined' && typeof window.removeEventListener === 'function') {
        window.removeEventListener('securitypolicyviolation', onCspViolation)
      }
    }

    let ws: WebSocket
    try {
      ws = new WebSocket(wsUrl)
    } catch (err) {
      stopCspWatch()
      const detail = err instanceof Error ? err.message : String(err)
      reject(new WsPreOpenError(`Voice WebSocket blocked by browser (${detail}).`, false))
      return
    }
    ws.binaryType = 'arraybuffer'
    // Keep `opened` distinct from `settled` and detach handlers on failed/aborted
    // sockets so a delayed `onerror`/`onclose` from attempt #1 can NEVER kill a
    // healthy replacement socket from attempt #2.
    let settled = false
    let opened = false
    let errorTimer: ReturnType<typeof setTimeout> | null = null

    const detachSocket = () => {
      ws.onopen = null
      ws.onmessage = null
      ws.onerror = null
      ws.onclose = null
    }

    const cleanupConnect = () => {
      clearTimeout(connectTimer)
      if (errorTimer !== null) {
        clearTimeout(errorTimer)
        errorTimer = null
      }
      stopCspWatch()
      signal?.removeEventListener('abort', onAbort)
    }

    const failPreOpen = (message: string, retryable: boolean) => {
      if (settled) return
      settled = true
      cleanupConnect()
      detachSocket()
      try {
        if (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING) {
          ws.close()
        }
      } catch {
        /* ignore */
      }
      if (cspBlockedDirective) {
        reject(
          new WsPreOpenError(
            `Voice WebSocket blocked by page CSP (${cspBlockedDirective}) — reload the page to update.`,
            false,
          ),
        )
      } else {
        reject(new WsPreOpenError(message, retryable))
      }
    }

    const onAbort = () => {
      failPreOpen('Voice call canceled before connecting.', false)
    }
    signal?.addEventListener('abort', onAbort, { once: true })

    const connectTimer = setTimeout(() => {
      failPreOpen('Timed out connecting to voice room.', true)
    }, WS_CONNECT_TIMEOUT_MS)

    ws.onopen = () => {
      if (settled) return
      settled = true
      opened = true
      cleanupConnect()
      resolve({
        sendBinary(buffer: ArrayBuffer) {
          if (ws.readyState === WebSocket.OPEN) ws.send(buffer)
        },
        sendText(text: string) {
          if (ws.readyState === WebSocket.OPEN) ws.send(text)
        },
        async sendTextChecked(text: string): Promise<boolean> {
          if (ws.readyState !== WebSocket.OPEN) return false
          ws.send(text)
          return true
        },
        close() {
          if (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING) {
            ws.close()
          }
        },
      })
      handlers.onOpen()
    }

    ws.onmessage = (event) => {
      if (!opened) return
      if (typeof event.data === 'string') {
        handlers.onText(event.data)
      } else if (event.data instanceof ArrayBuffer) {
        handlers.onBinary(event.data)
      } else if (event.data instanceof Blob) {
        void event.data.arrayBuffer().then((buf) => handlers.onBinary(buf))
      }
    }

    ws.onerror = () => {
      if (opened) {
        handlers.onError('Voice WebSocket connection failed.')
        return
      }
      if (settled) return
      clearTimeout(connectTimer)
      // Give the immediately-following `close` event a beat to deliver its
      // close code / reason before rejecting with the generic fallback.
      if (errorTimer === null) {
        errorTimer = setTimeout(() => {
          errorTimer = null
          failPreOpen('Voice WebSocket connection failed.', true)
        }, 200)
      }
    }

    ws.onclose = (event) => {
      if (opened) {
        handlers.onClose()
        return
      }
      if (settled) return
      const code = typeof event?.code === 'number' && event.code > 0 ? event.code : 0
      const codePart = code > 0 ? ` (code ${code})` : ''
      const reasonPart = event?.reason ? `: ${event.reason}` : ''
      failPreOpen(
        `Voice WebSocket connection failed${codePart}${reasonPart}.`,
        code === 0 || code === 1006,
      )
    }
  })
}

/** Friendly microphone availability message (especially for mobile browsers on
 * plain HTTP where `navigator.mediaDevices` is withheld by the browser). */
export function microphoneUnavailableReason(): string | null {
  if (typeof navigator === 'undefined' || !navigator.mediaDevices?.getUserMedia) {
    if (typeof window !== 'undefined' && !window.isSecureContext) {
      return 'Microphone access requires HTTPS on mobile browsers. Open this hub over HTTPS (or use the Cryochamber app).'
    }
    return 'Microphone is not supported in this browser.'
  }
  return null
}

export class VoiceSession {
  private transport: Transport | null = null
  private audioCtx: AudioContext | null = null
  private stream: MediaStream | null = null
  private captureNode: AudioWorkletNode | null = null
  private playbackNode: AudioWorkletNode | null = null
  private wakeLock: { release(): Promise<void> } | null = null
  private keepaliveTimer: ReturnType<typeof setInterval> | null = null
  private hangupTimer: ReturnType<typeof setTimeout> | null = null
  private connectAbort: AbortController | null = null
  private disposed = false
  private ending = false
  private terminalDelivered = false
  private muted = false
  private sessionReady = false
  private readyAtMs = 0
  private captureGen = 0
  private serverSupportsAudioEnd = false
  /** Generation of the PCM frames currently arriving on the ordered audio wire
   * (updated ONLY by ordered `audio_start` / `barge_in`, never preempted by
   * priority `state: speaking` controls). */
  private activeWireAudioGen = 0
  /** Highest generation announced on `state: speaking` / `barge_in`. */
  private latestSpeakingGen = 0
  private suppressedAudioGen = -1
  private serverPhase: VoicePhase = 'connecting'
  private workletSupportsPlaybackEvents = false
  private legacyPlaybackTimer: ReturnType<typeof setTimeout> | null = null
  private playbackActive = false
  private audioStreamOpen = false
  private lastEmittedPlaying = false
  private audioOutputState: AudioOutputState = EMPTY_AUDIO_OUTPUT_STATE
  private androidAudioPrepared = false
  private activeWebSinkId = ''
  private sinkDestNode: MediaStreamAudioDestinationNode | null = null
  private sinkAudioEl: HTMLAudioElement | null = null
  private deviceChangeHandler: (() => void) | null = null
  private androidAudioChangeHandler: (() => void) | null = null
  private audioOutputOpGen = 0
  private audioOutputRefreshGen = 0

  constructor(
    private readonly cb: VoiceCallbacks,
    private readonly hangupTimeoutMs = 18_000,
  ) {}

  isConnected(): boolean {
    return this.transport !== null && !this.disposed
  }

  /** Prepare audio capture/playback first (within the user gesture and before
   * minting a 30-second voice ticket), then resolve the WebSocket URL and
   * connect. Every error or mid-startup cancellation releases mic & wake lock. */
  async start(resolveWsUrl: string | (() => Promise<string>), hub?: HubAccount): Promise<void> {
    const micErr = microphoneUnavailableReason()
    if (micErr) throw new Error(micErr)

    try {
      // Reuse the AudioContext unlocked synchronously in the user's tap gesture
      // (critical on iOS Safari), falling back to a fresh one if needed.
      const AudioCtx =
        window.AudioContext ||
        (window as unknown as { webkitAudioContext: typeof AudioContext }).webkitAudioContext
      const ctx = consumePrewarmedVoiceAudio() ?? new AudioCtx()
      this.audioCtx = ctx
      if (ctx.state === 'suspended') {
        // On autoplay-restricted browsers (e.g. iOS Safari / notification Answer
        // outside a document user gesture), AudioContext.resume() may stay
        // pending indefinitely. Bound the wait so CallOverlay can surface an
        // explicit "Tap to connect" activation button instead of hanging.
        let resumeTimer: ReturnType<typeof setTimeout> | null = null
        try {
          await Promise.race([
            ctx.resume(),
            new Promise<void>((resolve) => {
              resumeTimer = setTimeout(resolve, AUDIO_RESUME_TIMEOUT_MS)
            }),
          ])
        } finally {
          if (resumeTimer !== null) clearTimeout(resumeTimer)
        }
        if (ctx.state === 'suspended') {
          this.cleanupAudio()
          throw new AudioActivationRequiredError()
        }
      }
      if (this.disposed) {
        this.cleanupAudio()
        return
      }

      let stream: MediaStream
      try {
        stream = await navigator.mediaDevices.getUserMedia({
          audio: {
            echoCancellation: true,
            noiseSuppression: true,
            autoGainControl: true,
            channelCount: 1,
          },
        })
      } catch (err) {
        const name = err instanceof DOMException || err instanceof Error ? err.name : ''
        const msg = err instanceof Error ? err.message : 'Microphone permission denied'
        if (
          name === 'NotAllowedError' ||
          name === 'PermissionDeniedError' ||
          /denied|permission/i.test(msg)
        ) {
          throw new Error(microphoneDeniedGuidance())
        }
        throw new Error(`Could not access microphone: ${msg}`)
      }
      if (this.disposed) {
        stream.getTracks().forEach((t) => t.stop())
        this.cleanupAudio()
        return
      }
      this.stream = stream

      await ctx.audioWorklet.addModule('/pcm-worklet.js')
      if (this.disposed) {
        this.cleanupAudio()
        return
      }

      const source = ctx.createMediaStreamSource(stream)
      const captureNode = new AudioWorkletNode(ctx, 'pcm-capture-processor', {
        processorOptions: { waitForActivate: true },
      })
      const playbackNode = new AudioWorkletNode(ctx, 'pcm-playback-processor')
      this.captureNode = captureNode
      this.playbackNode = playbackNode

      // Keep the capture graph active without playing the mic back into speakers.
      const silentGain = ctx.createGain()
      silentGain.gain.value = 0
      source.connect(captureNode)
      captureNode.connect(silentGain)
      silentGain.connect(ctx.destination)

      playbackNode.connect(ctx.destination)

      captureNode.port.onmessage = (event) => this.handleCaptureMessage(event.data)

      playbackNode.port.onmessage = (event) => this.handlePlaybackMessage(event.data)

      // Enumerate/prepare audio output routing after getUserMedia succeeds so
      // browser device labels are unlocked and Android WebView has its audio path.
      // Device enumeration may wait for a visible page. Never hold up a call.
      void this.initAudioOutputs().catch(() => {})

      // Best-effort screen wake lock so phones don't dim/suspend audio mid-call.
      try {
        const wl = (
          navigator as unknown as {
            wakeLock?: { request(t: 'screen'): Promise<{ release(): Promise<void> }> }
          }
        ).wakeLock
        if (wl) {
          const sentinel = await wl.request('screen')
          if (this.disposed) {
            void sentinel.release().catch(() => {})
            this.cleanupAudio()
            return
          }
          this.wakeLock = sentinel
        }
      } catch {
        /* wake lock optional */
      }

      if (this.disposed) {
        this.cleanupAudio()
        return
      }

      this.cb.onPhase('connecting', 'Connecting to voice room…')
      const wsUrl = typeof resolveWsUrl === 'function' ? await resolveWsUrl() : resolveWsUrl
      if (this.disposed) {
        this.cleanupAudio()
        return
      }

      this.connectAbort = new AbortController()
      const transport = await openTransport(
        wsUrl,
        hub,
        {
          onOpen: () => {
            if (!this.disposed && !this.ending) {
              this.serverPhase = 'connecting'
              this.cb.onPhase('connecting', 'Starting voice session…')
            }
          },
          onText: (raw) => this.handleServerText(raw),
          onBinary: (buf) => this.handleServerBinary(buf),
          onError: (msg) => {
            if (!this.disposed) this.cb.onError(msg)
          },
          onClose: () => {
            this.clearHangupTimer()
            if (!this.disposed) {
              this.cleanupAudio()
              this.deliverClosedOnce()
            }
          },
        },
        this.connectAbort.signal,
      )
      this.connectAbort = null

      if (this.disposed) {
        transport.close()
        this.cleanupAudio()
        return
      }

      this.transport = transport

      // Periodic lightweight ping keeps reverse proxies and mobile NAT tables warm
      // during quiet listening or muted stretches.
      this.keepaliveTimer = setInterval(() => {
        if (!this.disposed) {
          this.transport?.sendText(JSON.stringify({ type: 'ping' }))
        }
      }, 20_000)
    } catch (err) {
      this.dispose()
      throw err
    }
  }

  private handleCaptureMessage(data: unknown): void {
    const msg = data as {
      type?: string
      buffer?: ArrayBuffer
      level?: number
      gen?: number
    } | null
    if (!msg || msg.type !== 'pcm' || !msg.buffer) return
    if (this.ending || !this.sessionReady || this.muted) return
    if (msg.gen !== undefined) {
      if (msg.gen !== this.captureGen) return
    } else if (Date.now() - this.readyAtMs < 25) {
      // Legacy cached worklet without `gen`: drop any frame assembled across
      // the pre-ready boundary right after `ready` (20 ms capture packet).
      return
    }
    if (typeof msg.level === 'number') this.cb.onLevel('mic', msg.level)
    this.transport?.sendBinary(msg.buffer)
  }

  private handlePlaybackMessage(data: unknown): void {
    const msg = data as { type?: string; level?: number; playing?: boolean } | null
    if (msg?.type === 'playback' && typeof msg.playing === 'boolean') {
      this.workletSupportsPlaybackEvents = true
      this.clearLegacyPlaybackTimer()
      this.playbackActive = msg.playing
      this.emitPlaybackState()
    } else if (msg?.type === 'level' && typeof msg.level === 'number') {
      this.cb.onLevel('agent', msg.level)
      // Fallback for older cached worklets that emit `level` without `playback`
      // events: keep Interrupt enabled while audible output level is non-zero.
      if (!this.workletSupportsPlaybackEvents && !this.ending) {
        if (msg.level > 0.002) {
          this.playbackActive = true
          this.emitPlaybackState()
          this.clearLegacyPlaybackTimer()
          this.legacyPlaybackTimer = setTimeout(() => {
            this.legacyPlaybackTimer = null
            if (!this.workletSupportsPlaybackEvents && !this.disposed) {
              this.playbackActive = false
              this.emitPlaybackState()
            }
          }, 350)
        }
      }
    }
  }

  private handleServerBinary(buf: ArrayBuffer): void {
    if (this.disposed || this.ending || this.activeWireAudioGen <= this.suppressedAudioGen) return
    const lateLegacyTail = !this.serverSupportsAudioEnd && this.serverPhase === 'listening'
    if (!lateLegacyTail) {
      this.audioStreamOpen = true
    }
    this.playbackNode?.port.postMessage({ type: 'pcm', buffer: buf }, [buf])
    // On older hubs without `audio_end`, `state: listening` can arrive ahead of
    // a short <80 ms clip; flush immediately without stranding `audioStreamOpen`.
    if (lateLegacyTail) {
      this.playbackNode?.port.postMessage({ type: 'flush' })
    }
    this.emitPlaybackState()
  }

  private clearLegacyPlaybackTimer(): void {
    if (this.legacyPlaybackTimer !== null) {
      clearTimeout(this.legacyPlaybackTimer)
      this.legacyPlaybackTimer = null
    }
  }

  private emitPlaybackState(): void {
    if (this.disposed) return
    const nextPlaying = !this.ending && (this.playbackActive || this.audioStreamOpen)
    if (nextPlaying !== this.lastEmittedPlaying) {
      this.lastEmittedPlaying = nextPlaying
      this.cb.onPlaybackChange?.(nextPlaying)
    }
  }

  private handleServerText(raw: string): void {
    let msg: Record<string, unknown>
    try {
      msg = JSON.parse(raw) as Record<string, unknown>
    } catch {
      return
    }
    const type = typeof msg.type === 'string' ? msg.type : ''
    if (this.ending && type !== 'summary_ready' && type !== 'error') {
      return
    }
    switch (type) {
      case 'ready': {
        this.sessionReady = true
        this.readyAtMs = Date.now()
        this.serverSupportsAudioEnd = msg.audio_end_supported === true
        this.audioStreamOpen = false
        this.playbackActive = false
        this.emitPlaybackState()
        this.captureGen += 1
        // Reset legacy cached worklet's partial capture frame before unmuting,
        // and explicitly activate updated worklets with the new generation token.
        this.captureNode?.port.postMessage({ type: 'mute', muted: true })
        this.captureNode?.port.postMessage({ type: 'mute', muted: this.muted })
        this.captureNode?.port.postMessage({
          type: 'activate',
          active: true,
          gen: this.captureGen,
        })
        const voiceAgents = Array.isArray(msg.voice_agents)
          ? parseVoiceAgents(msg.voice_agents)
          : undefined
        this.cb.onReady({
          callId: String(msg.call_id ?? ''),
          canAct: msg.can_act === true,
          recorded: msg.recorded !== false,
          privateHistory: msg.private_history === true,
          maxSecs: typeof msg.max_secs === 'number' ? msg.max_secs : null,
          provider: String(msg.provider ?? ''),
          agent: parseVoiceAgent(msg.agent),
          ...(voiceAgents !== undefined ? { voiceAgents } : {}),
        })
        break
      }
      case 'state': {
        const st = String(msg.state ?? 'listening') as VoicePhase
        const detail = typeof msg.detail === 'string' ? msg.detail : undefined
        this.serverPhase = st
        if (st === 'connecting' && this.sessionReady) {
          // Server accepted a mid-call `switch_agent` and is dialing the
          // replacement provider: pause mic uplink until the next `ready` frame.
          this.sessionReady = false
          this.captureGen += 1
          this.captureNode?.port.postMessage({
            type: 'activate',
            active: false,
            gen: this.captureGen,
          })
        }
        if (st === 'speaking') {
          const gen = typeof msg.gen === 'number' ? msg.gen : this.latestSpeakingGen + 1
          this.latestSpeakingGen = Math.max(this.latestSpeakingGen, gen)
          // For older hubs that do not send ordered `audio_start`, advance wire
          // generation on `speaking` so post-interrupt responses play cleanly.
          if (!this.serverSupportsAudioEnd) {
            this.activeWireAudioGen = Math.max(this.activeWireAudioGen, gen)
          }
        } else if (st === 'listening' && !this.serverSupportsAudioEnd) {
          // Compatibility fallback for older hubs that do not emit `audio_end`.
          this.audioStreamOpen = false
          this.playbackNode?.port.postMessage({ type: 'flush' })
          this.emitPlaybackState()
        }
        this.cb.onPhase(st, detail)
        break
      }
      case 'audio_start': {
        this.serverSupportsAudioEnd = true
        const gen = typeof msg.gen === 'number' ? msg.gen : this.activeWireAudioGen + 1
        this.activeWireAudioGen = Math.max(this.activeWireAudioGen, gen)
        this.latestSpeakingGen = Math.max(this.latestSpeakingGen, gen)
        break
      }
      case 'audio_end': {
        this.serverSupportsAudioEnd = true
        const gen = typeof msg.gen === 'number' ? msg.gen : this.activeWireAudioGen
        // Ignore stale `audio_end` markers from an earlier response so they can
        // never flush or clear state for a newer response.
        if (gen < this.activeWireAudioGen) break
        this.audioStreamOpen = false
        if (gen > this.suppressedAudioGen) {
          this.playbackNode?.port.postMessage({ type: 'flush' })
        }
        this.emitPlaybackState()
        break
      }
      case 'barge_in': {
        const gen = typeof msg.gen === 'number' ? msg.gen : this.latestSpeakingGen
        this.activeWireAudioGen = Math.max(this.activeWireAudioGen, gen)
        this.latestSpeakingGen = Math.max(this.latestSpeakingGen, gen)
        this.clearLegacyPlaybackTimer()
        this.audioStreamOpen = false
        this.playbackActive = false
        this.playbackNode?.port.postMessage({ type: 'clear' })
        this.cb.onBargeIn?.()
        this.emitPlaybackState()
        break
      }
      case 'caption': {
        const speaker = msg.speaker === 'user' ? 'user' : 'agent'
        const text = typeof msg.text === 'string' ? msg.text : ''
        const isNote = msg.source === 'note'
        const utteranceId =
          typeof msg.utterance_id === 'string' && msg.utterance_id.trim()
            ? msg.utterance_id
            : undefined
        if (text) this.cb.onCaption(speaker, text, msg.final === true, isNote, utteranceId)
        break
      }
      case 'card':
        this.cb.onCard({
          id: String(msg.id ?? crypto.randomUUID()),
          kind: String(msg.kind ?? 'markdown'),
          title: String(msg.title ?? 'Reference'),
          body: String(msg.body ?? ''),
          source: typeof msg.source === 'string' ? msg.source : null,
        })
        break
      case 'warning':
        if (typeof msg.message === 'string') this.cb.onWarning(msg.message)
        break
      case 'error':
        if (typeof msg.message === 'string') this.cb.onError(msg.message)
        break
      case 'summary_ready':
        if (typeof msg.message_id === 'string') {
          this.clearHangupTimer()
          if (!this.terminalDelivered) {
            this.terminalDelivered = true
            this.cb.onSummaryReady(
              msg.message_id,
              typeof msg.reason === 'string' ? msg.reason : undefined,
              msg.private_history === true,
            )
          }
        }
        break
    }
  }

  setMuted(muted: boolean): void {
    this.muted = muted
    this.captureNode?.port.postMessage({ type: 'mute', muted })
    if (!this.ending) {
      this.transport?.sendText(JSON.stringify({ type: muted ? 'mute' : 'unmute' }))
    }
  }

  interrupt(): void {
    if (this.disposed || this.ending) return
    const hadActiveStream = this.audioStreamOpen || this.serverPhase === 'speaking'
    this.clearLegacyPlaybackTimer()
    this.playbackNode?.port.postMessage({ type: 'clear' })
    this.playbackActive = false
    this.audioStreamOpen = false
    if (hadActiveStream) {
      this.suppressedAudioGen = Math.max(
        this.suppressedAudioGen,
        this.activeWireAudioGen,
        this.latestSpeakingGen,
      )
      this.transport?.sendText(JSON.stringify({ type: 'interrupt' }))
    }
    this.emitPlaybackState()
  }

  switchAgent(agentId: string): boolean {
    const trimmed = agentId.trim()
    if (!trimmed || !this.transport || this.disposed || this.ending) return false
    this.clearLegacyPlaybackTimer()
    this.playbackNode?.port.postMessage({ type: 'clear' })
    this.playbackActive = false
    this.audioStreamOpen = false
    this.suppressedAudioGen = Math.max(
      this.suppressedAudioGen,
      this.activeWireAudioGen,
      this.latestSpeakingGen,
    )
    this.emitPlaybackState()
    this.transport.sendText(JSON.stringify({ type: 'switch_agent', agent_id: trimmed }))
    return true
  }

  async sendNote(text: string): Promise<boolean> {
    const trimmed = text.trim()
    if (!trimmed || !this.transport || this.disposed || this.ending) return false
    const payload = JSON.stringify({ type: 'note', text: trimmed })
    if (this.transport.sendTextChecked) {
      return this.transport.sendTextChecked(payload)
    }
    this.transport.sendText(payload)
    return true
  }

  /** Clean hang-up: ask hub to finalize transcript & post shared summary, then
   * close once `summary_ready` arrives (or deliver a single terminal `onClosed`
   * fallback if the summarizer takes too long). */
  hangup(): void {
    if (this.disposed) {
      this.deliverClosedOnce()
      return
    }
    if (!this.transport) {
      this.dispose()
      this.deliverClosedOnce()
      return
    }
    if (this.ending) return
    this.ending = true
    this.sessionReady = false
    this.captureGen += 1
    this.playbackActive = false
    this.audioStreamOpen = false
    this.suppressedAudioGen = Number.MAX_SAFE_INTEGER
    this.emitPlaybackState()
    this.cb.onPhase('ending')
    this.playbackNode?.port.postMessage({ type: 'clear' })
    this.captureNode?.port.postMessage({ type: 'activate', active: false, gen: this.captureGen })
    this.captureNode?.port.postMessage({ type: 'mute', muted: true })
    if (this.stream) {
      this.stream.getTracks().forEach((t) => t.stop())
      this.stream = null
    }
    this.transport.sendText(JSON.stringify({ type: 'hangup' }))
    if (this.hangupTimer === null) {
      this.hangupTimer = setTimeout(() => {
        this.hangupTimer = null
        this.dispose()
        this.deliverClosedOnce()
      }, this.hangupTimeoutMs)
    }
  }

  dispose(): void {
    if (this.disposed) return
    this.disposed = true
    this.connectAbort?.abort()
    this.connectAbort = null
    this.clearHangupTimer()
    this.transport?.close()
    this.transport = null
    this.cleanupAudio()
  }

  private clearHangupTimer(): void {
    if (this.hangupTimer !== null) {
      clearTimeout(this.hangupTimer)
      this.hangupTimer = null
    }
  }

  private deliverClosedOnce(): void {
    if (this.terminalDelivered) return
    this.terminalDelivered = true
    this.cb.onClosed()
  }

  getAudioOutputState(): AudioOutputState {
    return this.audioOutputState
  }

  private setAudioOutputState(next: AudioOutputState): void {
    this.audioOutputState = next
    if (!this.disposed) {
      this.cb.onAudioOutputsChange?.(next)
    }
  }

  private detectWebAudioBackend(): AudioOutputBackend {
    if (supportsAudioContextSinkId(this.audioCtx)) return 'web-audiocontext'
    if (supportsMediaElementSinkId()) return 'web-media-element'
    return 'none'
  }

  private async initAudioOutputs(): Promise<void> {
    if (this.disposed) return
    if (isAndroidTauri()) {
      // Reserve cleanup before awaiting IPC, including hangup during prepare.
      this.androidAudioPrepared = true
      const state = await prepareNativeCallAudio()
      if (this.disposed || this.ending) return
      if (state.supported) {
        if (!this.androidAudioChangeHandler && typeof window !== 'undefined') {
          this.androidAudioChangeHandler = () => {
            if (!this.disposed && !this.ending) {
              void this.refreshAudioOutputs()
            }
          }
          window.addEventListener('cryo:audio-outputs-changed', this.androidAudioChangeHandler)
        }
        this.setAudioOutputState(state)
      } else {
        this.setAudioOutputState(EMPTY_AUDIO_OUTPUT_STATE)
      }
      return
    }

    const backend = this.detectWebAudioBackend()
    if (backend === 'none') {
      this.setAudioOutputState(EMPTY_AUDIO_OUTPUT_STATE)
      return
    }
    if (
      !this.deviceChangeHandler &&
      typeof navigator !== 'undefined' &&
      typeof navigator.mediaDevices?.addEventListener === 'function'
    ) {
      this.deviceChangeHandler = () => {
        if (!this.disposed && !this.ending) {
          void this.refreshAudioOutputs()
        }
      }
      navigator.mediaDevices.addEventListener('devicechange', this.deviceChangeHandler)
    }
    await this.refreshWebAudioOutputs(backend)
  }

  private async refreshWebAudioOutputs(backend: AudioOutputBackend): Promise<AudioOutputState> {
    const canPromptSystemPicker = supportsSelectAudioOutput()
    if (
      typeof navigator === 'undefined' ||
      typeof navigator.mediaDevices?.enumerateDevices !== 'function'
    ) {
      const fallback: AudioOutputState = {
        supported: canPromptSystemPicker,
        backend,
        devices: [],
        activeId: this.activeWebSinkId,
        canPromptSystemPicker,
      }
      this.setAudioOutputState(fallback)
      return fallback
    }

    const refresh = ++this.audioOutputRefreshGen
    const stale = () => this.disposed || this.ending || refresh !== this.audioOutputRefreshGen
    let raw: MediaDeviceInfo[] = []
    try {
      raw = await navigator.mediaDevices.enumerateDevices()
    } catch {
      if (this.audioOutputState.supported) return this.audioOutputState
    }
    if (stale()) return this.audioOutputState

    const devices = normalizeWebAudioOutputs(raw)
    const defaultDevice = devices.find((d) => d.isDefault)
    let activeId = this.activeWebSinkId

    // Auto-recover to OS default if a previously selected non-default output
    // disappears (e.g., Bluetooth or USB headphones unplugged mid-call).
    if (
      activeId &&
      activeId !== 'default' &&
      devices.length > 0 &&
      !devices.some((d) => d.id === activeId)
    ) {
      try {
        await this.applyWebAudioSink('')
      } catch {
        // Retain the last confirmed route and retry on the next device change.
        return this.audioOutputState
      }
      if (stale()) return this.audioOutputState
      activeId = defaultDevice?.id ?? ''
      this.activeWebSinkId = activeId
    } else if (!activeId || !devices.some((d) => d.id === activeId)) {
      activeId = defaultDevice?.id ?? devices[0]?.id ?? ''
    }

    const next: AudioOutputState = {
      supported: devices.length >= 2 || canPromptSystemPicker,
      backend,
      devices,
      activeId,
      canPromptSystemPicker,
    }
    this.setAudioOutputState(next)
    return next
  }

  async refreshAudioOutputs(opts?: {
    requestBluetoothPermission?: boolean
  }): Promise<AudioOutputState> {
    if (this.disposed || this.ending) return this.audioOutputState
    if (isAndroidTauri()) {
      const refresh = ++this.audioOutputRefreshGen
      const state = await listNativeAudioOutputs(opts?.requestBluetoothPermission === true)
      if (state.supported && refresh === this.audioOutputRefreshGen && !this.disposed && !this.ending) {
        this.setAudioOutputState(state)
      }
      return this.audioOutputState
    }
    const backend = this.detectWebAudioBackend()
    if (backend === 'none') {
      this.setAudioOutputState(EMPTY_AUDIO_OUTPUT_STATE)
      return EMPTY_AUDIO_OUTPUT_STATE
    }
    return this.refreshWebAudioOutputs(backend)
  }

  private releaseSink(el: HTMLAudioElement | null, dest: MediaStreamAudioDestinationNode | null) {
    if (el) {
      el.pause()
      el.srcObject = null
    }
    dest?.stream.getTracks?.().forEach((track) => track.stop())
    dest?.disconnect()
  }

  private teardownSinkElement(): void {
    this.releaseSink(this.sinkAudioEl, this.sinkDestNode)
    this.sinkAudioEl = null
    this.sinkDestNode = null
  }

  private async applyWebAudioSink(deviceId: string, opGen = this.audioOutputOpGen): Promise<void> {
    const ctx = this.audioCtx
    const playbackNode = this.playbackNode
    if (!ctx || !playbackNode) return

    const sinkId = deviceId === 'default' ? '' : deviceId
    if (supportsAudioContextSinkId(ctx)) {
      await (ctx as AudioContext & { setSinkId: (id: string) => Promise<void> }).setSinkId(sinkId)
      return
    }
    if (!supportsMediaElementSinkId()) {
      throw new Error('Audio output switching is not supported in this browser.')
    }

    if (sinkId === '') {
      if (this.sinkDestNode) {
        playbackNode.disconnect()
        playbackNode.connect(ctx.destination)
        this.teardownSinkElement()
      }
      return
    }

    // Stage an unconnected stream. Until both setSinkId and play succeed,
    // playback stays on the previous route, even on a second headset switch.
    const dest = ctx.createMediaStreamDestination()
    const el = document.createElement('audio')
    try {
      el.srcObject = dest.stream
      await el.setSinkId(sinkId)
      if (this.disposed || this.ending || opGen !== this.audioOutputOpGen) return
      await el.play()
      if (this.disposed || this.ending || opGen !== this.audioOutputOpGen) return
      playbackNode.disconnect()
      playbackNode.connect(dest)
      this.teardownSinkElement()
      this.sinkAudioEl = el
      this.sinkDestNode = dest
    } finally {
      if (this.sinkAudioEl !== el) this.releaseSink(el, dest)
    }
  }

  async setAudioOutput(deviceId: string): Promise<AudioOutputState> {
    if (this.disposed || this.ending) return this.audioOutputState
    const opGen = ++this.audioOutputOpGen
    this.audioOutputRefreshGen++

    if (isAndroidTauri()) {
      const refresh = this.audioOutputRefreshGen
      const next = await setNativeAudioOutput(deviceId)
      if (refresh === this.audioOutputRefreshGen && !this.disposed && !this.ending && opGen === this.audioOutputOpGen) {
        this.setAudioOutputState(next)
      }
      return this.audioOutputState
    }

    const backend = this.detectWebAudioBackend()
    if (backend === 'none') {
      throw new Error('Audio output switching is not supported in this browser.')
    }
    await this.applyWebAudioSink(deviceId, opGen)
    if (this.disposed || this.ending || opGen !== this.audioOutputOpGen) {
      return this.audioOutputState
    }
    this.activeWebSinkId = deviceId
    return this.refreshWebAudioOutputs(backend)
  }

  async promptWebAudioOutput(): Promise<AudioOutputState> {
    if (this.disposed || this.ending || !supportsSelectAudioOutput()) {
      return this.audioOutputState
    }
    const picker = (
      navigator.mediaDevices as MediaDevices & {
        selectAudioOutput: () => Promise<MediaDeviceInfo>
      }
    ).selectAudioOutput.bind(navigator.mediaDevices)
    let chosen: MediaDeviceInfo
    try {
      chosen = await picker()
    } catch (err) {
      const name = err instanceof DOMException || err instanceof Error ? err.name : ''
      if (name === 'AbortError' || name === 'NotAllowedError') {
        return this.audioOutputState
      }
      throw err
    }
    if (!chosen?.deviceId) return this.audioOutputState
    return this.setAudioOutput(chosen.deviceId)
  }

  private cleanupAudio(): void {
    this.clearLegacyPlaybackTimer()
    this.audioOutputOpGen += 1
    this.audioOutputRefreshGen++
    if (
      this.deviceChangeHandler &&
      typeof navigator !== 'undefined' &&
      typeof navigator.mediaDevices?.removeEventListener === 'function'
    ) {
      navigator.mediaDevices.removeEventListener('devicechange', this.deviceChangeHandler)
    }
    this.deviceChangeHandler = null
    if (this.androidAudioChangeHandler && typeof window !== 'undefined') {
      window.removeEventListener('cryo:audio-outputs-changed', this.androidAudioChangeHandler)
    }
    this.androidAudioChangeHandler = null
    this.teardownSinkElement()
    this.activeWebSinkId = ''
    if (this.androidAudioPrepared) {
      this.androidAudioPrepared = false
      void resetNativeAudioOutput()
    }
    this.audioOutputState = EMPTY_AUDIO_OUTPUT_STATE
    this.sessionReady = false
    this.playbackActive = false
    this.audioStreamOpen = false
    this.lastEmittedPlaying = false
    this.captureGen += 1
    if (this.keepaliveTimer !== null) {
      clearInterval(this.keepaliveTimer)
      this.keepaliveTimer = null
    }
    if (this.stream) {
      this.stream.getTracks().forEach((t) => t.stop())
      this.stream = null
    }
    if (this.captureNode) {
      this.captureNode.disconnect()
      this.captureNode = null
    }
    if (this.playbackNode) {
      this.playbackNode.disconnect()
      this.playbackNode = null
    }
    if (this.audioCtx) {
      void this.audioCtx.close().catch(() => {})
      this.audioCtx = null
    }
    if (this.wakeLock) {
      void this.wakeLock.release().catch(() => {})
      this.wakeLock = null
    }
  }
}
