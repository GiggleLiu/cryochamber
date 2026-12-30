import { describe, expect, it, vi } from 'vitest'
import { VoiceSession, type VoiceCaption, type VoicePhase } from './voiceSession'
import { applyVoiceCaption, applyVoicePhaseToCaptions } from './voiceCaptions'

interface StubPort {
  onmessage: ((ev: { data: unknown }) => void) | null
  posted: unknown[]
  postMessage: (msg: unknown) => void
}

function makeStubPort(): StubPort {
  const port: StubPort = {
    onmessage: null,
    posted: [],
    postMessage(msg: unknown) {
      port.posted.push(msg)
    },
  }
  return port
}

/** Drive VoiceSession's real internal handlers without browser AudioWorklet globals. */
function makeWiredSession() {
  const phases: Array<{ phase: VoicePhase; detail?: string }> = []
  const playbackStates: boolean[] = []
  const sentBin: ArrayBuffer[] = []
  const sentText: string[] = []
  const trackStop = vi.fn()
  const capturePort = makeStubPort()
  const playbackPort = makeStubPort()

  const session = new VoiceSession({
    onPhase: (phase, detail) => phases.push({ phase, detail }),
    onPlaybackChange: (playing) => playbackStates.push(playing),
    onReady: () => {},
    onCaption: () => {},
    onCard: () => {},
    onLevel: () => {},
    onWarning: () => {},
    onError: () => {},
    onSummaryReady: () => {},
    onClosed: () => {},
  })

  const s = session as unknown as {
    transport: {
      sendBinary(buf: ArrayBuffer): void
      sendText(text: string): void
      close(): void
    }
    captureNode: { port: StubPort; disconnect(): void }
    playbackNode: { port: StubPort; disconnect(): void }
    stream: { getTracks(): Array<{ stop(): void }> }
    handleServerText(raw: string): void
    handleServerBinary(buf: ArrayBuffer): void
    handleCaptureMessage(data: unknown): void
    handlePlaybackMessage(data: unknown): void
  }

  s.transport = {
    sendBinary: (buf) => sentBin.push(buf),
    sendText: (text) => sentText.push(text),
    close: () => {},
  }
  s.captureNode = { port: capturePort, disconnect: () => {} }
  s.playbackNode = { port: playbackPort, disconnect: () => {} }
  s.stream = { getTracks: () => [{ stop: trackStop }] }

  capturePort.onmessage = (event) => s.handleCaptureMessage(event.data)
  playbackPort.onmessage = (event) => s.handlePlaybackMessage(event.data)
  const deliverBinary = (buf: ArrayBuffer) => s.handleServerBinary(buf)

  return {
    session,
    s,
    phases,
    playbackStates,
    sentBin,
    sentText,
    trackStop,
    capturePort,
    playbackPort,
    deliverBinary,
  }
}

describe('VoiceSession audio lifecycle and interruption guarantees', () => {
  it('separates server phase from audible playback and brackets PCM with ordered audio_start/audio_end across interrupts', () => {
    const { session, s, phases, playbackStates, sentText, playbackPort, deliverBinary } =
      makeWiredSession()

    s.handleServerText(
      JSON.stringify({ type: 'ready', call_id: 'c1', can_act: true, audio_end_supported: true }),
    )
    s.handleServerText(JSON.stringify({ type: 'state', state: 'speaking', gen: 1 }))
    s.handleServerText(JSON.stringify({ type: 'audio_start', gen: 1 }))
    deliverBinary(new ArrayBuffer(4096))
    playbackPort.onmessage?.({ data: { type: 'playback', playing: true } })

    // Server enters `listening` and `thinking`: server phase propagates immediately
    // for captions while audible playback keeps Interrupt enabled.
    s.handleServerText(JSON.stringify({ type: 'state', state: 'listening' }))
    expect(phases[phases.length - 1]?.phase).toBe('listening')
    expect(playbackStates[playbackStates.length - 1]).toBe(true)

    s.handleServerText(JSON.stringify({ type: 'state', state: 'thinking', detail: 'Reading file' }))
    expect(phases[phases.length - 1]?.phase).toBe('thinking')
    expect(playbackStates[playbackStates.length - 1]).toBe(true)

    // Caller interrupts gen=1 while gen=1 PCM is still draining, AND gen=2's
    // `state: speaking` overtakes gen=1's remaining PCM on the control queue:
    const countBeforeInterrupt = playbackPort.posted.length
    session.interrupt()
    expect(sentText.some((t) => t.includes('"interrupt"'))).toBe(true)
    expect(playbackStates[playbackStates.length - 1]).toBe(false)

    s.handleServerText(JSON.stringify({ type: 'state', state: 'speaking', gen: 2 }))
    // Remaining gen=1 PCM arriving before `audio_start(2)` MUST still be dropped!
    deliverBinary(new ArrayBuffer(6000))
    s.handleServerText(JSON.stringify({ type: 'audio_end', gen: 1 }))
    const pcmAfterInterruptBeforeGen2 = playbackPort.posted
      .slice(countBeforeInterrupt)
      .filter((m) => (m as { type?: string }).type === 'pcm')
    expect(pcmAfterInterruptBeforeGen2).toHaveLength(0)

    // Once ordered `audio_start(2)` arrives, gen=2 PCM plays cleanly through `audio_end(2)`.
    s.handleServerText(JSON.stringify({ type: 'audio_start', gen: 2 }))
    deliverBinary(new ArrayBuffer(1024))
    playbackPort.onmessage?.({ data: { type: 'playback', playing: true } })
    s.handleServerText(JSON.stringify({ type: 'audio_end', gen: 2 }))
    expect(playbackPort.posted).toContainEqual({ type: 'flush' })
    expect(playbackStates[playbackStates.length - 1]).toBe(true)
    playbackPort.onmessage?.({ data: { type: 'playback', playing: false } })
    expect(playbackStates[playbackStates.length - 1]).toBe(false)
  })

  it('remains backward-compatible with older hubs (late 60 ms clip after listening) and cached worklets (level-based playback & pre-ready frame guard)', () => {
    vi.useFakeTimers()
    try {
      const { s, playbackStates, sentBin, capturePort, playbackPort, deliverBinary } =
        makeWiredSession()

      // Older hub omits `audio_end_supported`:
      s.handleServerText(JSON.stringify({ type: 'ready', call_id: 'old-hub', can_act: true }))
      // Legacy cached worklet without `gen`: frame assembled across pre-ready boundary
      // (<25 ms after ready) is dropped; subsequent frame forwards cleanly.
      capturePort.onmessage?.({ data: { type: 'pcm', buffer: new ArrayBuffer(640) } })
      expect(sentBin).toHaveLength(0)
      vi.advanceTimersByTime(30)
      capturePort.onmessage?.({ data: { type: 'pcm', buffer: new ArrayBuffer(640) } })
      expect(sentBin).toHaveLength(1)

      // Older hub sends `state: listening` BEFORE a 60 ms clip's binary PCM arrives:
      s.handleServerText(JSON.stringify({ type: 'state', state: 'speaking' }))
      s.handleServerText(JSON.stringify({ type: 'state', state: 'listening' }))
      deliverBinary(new ArrayBuffer(2880)) // 60 ms @ 24 kHz
      expect(playbackPort.posted).toContainEqual({ type: 'flush' })

      // Cached old worklet only emits `level` (no `playback` event): non-zero level
      // keeps Interrupt enabled until audible output settles to silence.
      playbackPort.onmessage?.({ data: { type: 'level', level: 0.35 } })
      expect(playbackStates[playbackStates.length - 1]).toBe(true)
      vi.advanceTimersByTime(400)
      expect(playbackStates[playbackStates.length - 1]).toBe(false)
    } finally {
      vi.useRealTimers()
    }
  })

  it('blocks pre-ready stale capture packets and irreversibly silences audio/mic/phase on hangup', () => {
    const {
      session,
      s,
      phases,
      playbackStates,
      sentBin,
      trackStop,
      capturePort,
      playbackPort,
      deliverBinary,
    } = makeWiredSession()

    // Pre-ready capture packet with gen=0 is dropped.
    capturePort.onmessage?.({ data: { type: 'pcm', buffer: new ArrayBuffer(640), gen: 0 } })
    expect(sentBin).toHaveLength(0)

    // `ready` activates capture with gen=1; stale gen=0 packet is still dropped, gen=1 forwards.
    s.handleServerText(JSON.stringify({ type: 'ready', call_id: 'c2', can_act: true }))
    expect(capturePort.posted).toContainEqual({ type: 'activate', active: true, gen: 1 })
    capturePort.onmessage?.({ data: { type: 'pcm', buffer: new ArrayBuffer(640), gen: 0 } })
    expect(sentBin).toHaveLength(0)
    capturePort.onmessage?.({ data: { type: 'pcm', buffer: new ArrayBuffer(640), gen: 1 } })
    expect(sentBin).toHaveLength(1)

    // Hangup synchronously stops mic tracks, blocks late PCM, blocks queued mic packets,
    // and rejects late `listening` phase overrides.
    const postedBeforeHangup = playbackPort.posted.length
    session.hangup()
    expect(trackStop).toHaveBeenCalledTimes(1)
    expect(phases[phases.length - 1]?.phase).toBe('ending')
    expect(playbackStates[playbackStates.length - 1] ?? false).toBe(false)

    capturePort.onmessage?.({ data: { type: 'pcm', buffer: new ArrayBuffer(640), gen: 1 } })
    expect(sentBin).toHaveLength(1)

    deliverBinary(new ArrayBuffer(4096))
    const pcmAfterHangup = playbackPort.posted
      .slice(postedBeforeHangup)
      .filter((m) => (m as { type?: string }).type === 'pcm')
    expect(pcmAfterHangup).toHaveLength(0)

    s.handleServerText(JSON.stringify({ type: 'state', state: 'listening' }))
    expect(phases[phases.length - 1]?.phase).toBe('ending')
  })

  it('switches voice agent mid-call: flushes playback, pauses capture on connecting, and resumes on replacement ready', () => {
    const readyInfos: Array<{ provider: string; agentId?: string }> = []
    const phases: Array<{ phase: VoicePhase; detail?: string }> = []
    const sentBin: ArrayBuffer[] = []
    const sentText: string[] = []
    const capturePort = makeStubPort()
    const playbackPort = makeStubPort()

    const session = new VoiceSession({
      onPhase: (phase, detail) => phases.push({ phase, detail }),
      onReady: (info) => readyInfos.push({ provider: info.provider, agentId: info.agent?.id }),
      onCaption: () => {},
      onCard: () => {},
      onLevel: () => {},
      onWarning: () => {},
      onError: () => {},
      onSummaryReady: () => {},
      onClosed: () => {},
    })

    const s = session as unknown as {
      transport: {
        sendBinary(buf: ArrayBuffer): void
        sendText(text: string): void
        close(): void
      }
      captureNode: { port: StubPort; disconnect(): void }
      playbackNode: { port: StubPort; disconnect(): void }
      stream: { getTracks(): Array<{ stop(): void }> }
      handleServerText(raw: string): void
      handleCaptureMessage(data: unknown): void
    }
    s.transport = {
      sendBinary: (buf) => sentBin.push(buf),
      sendText: (text) => sentText.push(text),
      close: () => {},
    }
    s.captureNode = { port: capturePort, disconnect: () => {} }
    s.playbackNode = { port: playbackPort, disconnect: () => {} }
    s.stream = { getTracks: () => [{ stop: vi.fn() }] }
    capturePort.onmessage = (event) => s.handleCaptureMessage(event.data)

    // Initial ready on doubao-zh (gen=1)
    s.handleServerText(
      JSON.stringify({
        type: 'ready',
        call_id: 'c-switch',
        provider: 'doubao-seed-realtime',
        can_act: true,
        agent: { id: 'doubao-zh', name: 'Doubao', provider: 'doubao-seed-realtime', languages: ['zh'], default: true },
      }),
    )
    expect(readyInfos[0]).toEqual({ provider: 'doubao-seed-realtime', agentId: 'doubao-zh' })
    capturePort.onmessage?.({ data: { type: 'pcm', buffer: new ArrayBuffer(640), gen: 1 } })
    expect(sentBin).toHaveLength(1)

    // Request switch to invalid agent: server warns without `state: connecting`, so capture stays active.
    expect(session.switchAgent('bad-id')).toBe(true)
    expect(sentText).toContain(JSON.stringify({ type: 'switch_agent', agent_id: 'bad-id' }))
    expect(playbackPort.posted).toContainEqual({ type: 'clear' })
    s.handleServerText(JSON.stringify({ type: 'warning', message: 'Could not switch voice agent' }))
    capturePort.onmessage?.({ data: { type: 'pcm', buffer: new ArrayBuffer(640), gen: 1 } })
    expect(sentBin).toHaveLength(2)

    // Request valid switch: server sends `state: connecting` (pausing capture), then `ready` (gen=3).
    expect(session.switchAgent('qwen-en')).toBe(true)
    s.handleServerText(
      JSON.stringify({ type: 'state', state: 'connecting', detail: 'Switching voice agent…' }),
    )
    expect(phases[phases.length - 1]).toEqual({
      phase: 'connecting',
      detail: 'Switching voice agent…',
    })
    capturePort.onmessage?.({ data: { type: 'pcm', buffer: new ArrayBuffer(640), gen: 1 } })
    expect(sentBin).toHaveLength(2)

    s.handleServerText(
      JSON.stringify({
        type: 'ready',
        call_id: 'c-switch',
        provider: 'qwen-omni-realtime',
        can_act: true,
        agent: { id: 'qwen-en', name: 'Jennifer', provider: 'qwen-omni-realtime', languages: ['en'], default: false },
      }),
    )
    expect(readyInfos[1]).toEqual({ provider: 'qwen-omni-realtime', agentId: 'qwen-en' })
    expect(capturePort.posted).toContainEqual({ type: 'activate', active: true, gen: 3 })
    capturePort.onmessage?.({ data: { type: 'pcm', buffer: new ArrayBuffer(640), gen: 3 } })
    expect(sentBin).toHaveLength(3)
  })
})

describe('VoiceSession audio output routing', () => {
  const originalMediaDevices = navigator.mediaDevices
  const originalUa = navigator.userAgent
  const originalCreateElement = document.createElement.bind(document)

  afterEach(() => {
    Object.defineProperty(navigator, 'mediaDevices', {
      configurable: true,
      value: originalMediaDevices,
    })
    Object.defineProperty(navigator, 'userAgent', {
      configurable: true,
      value: originalUa,
    })
    document.createElement = originalCreateElement
    delete (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__
    delete (window as unknown as { __TAURI__?: unknown }).__TAURI__
  })

  it('enumerates and switches sinks via AudioContext.setSinkId and recovers on device removal', async () => {
    const deviceChangeListeners: Array<() => void> = []
    let devices: Array<{ deviceId: string; kind: MediaDeviceKind; label: string }> = [
      { deviceId: 'default', kind: 'audiooutput', label: 'Default - Speakers' },
      { deviceId: 'usb-1', kind: 'audiooutput', label: 'USB Headphones' },
    ]
    const setSinkId = vi.fn(async () => {})
    const outputs: Array<{ activeId: string; devices: Array<{ id: string }> }> = []

    Object.defineProperty(navigator, 'mediaDevices', {
      configurable: true,
      value: {
        getUserMedia: vi.fn(async () => ({ getTracks: () => [{ stop: vi.fn() }] })),
        enumerateDevices: vi.fn(async () => devices),
        addEventListener: vi.fn((type: string, cb: () => void) => {
          if (type === 'devicechange') deviceChangeListeners.push(cb)
        }),
        removeEventListener: vi.fn(),
      },
    })

    const session = new VoiceSession({
      onPhase: () => {},
      onAudioOutputsChange: (state) => outputs.push({ activeId: state.activeId, devices: state.devices }),
      onReady: () => {},
      onCaption: () => {},
      onCard: () => {},
      onLevel: () => {},
      onWarning: () => {},
      onError: () => {},
      onSummaryReady: () => {},
      onClosed: () => {},
    })

    const s = session as unknown as {
      audioCtx: { setSinkId: (id: string) => Promise<void>; close: () => Promise<void> }
      playbackNode: { connect: () => void; disconnect: () => void }
      initAudioOutputs(): Promise<void>
    }
    s.audioCtx = { setSinkId, close: vi.fn(async () => {}) }
    s.playbackNode = { connect: vi.fn(), disconnect: vi.fn() }

    await s.initAudioOutputs()
    expect(outputs[outputs.length - 1]?.activeId).toBe('default')
    expect(outputs[outputs.length - 1]?.devices).toHaveLength(2)

    await session.setAudioOutput('usb-1')
    expect(setSinkId).toHaveBeenCalledWith('usb-1')
    expect(outputs[outputs.length - 1]?.activeId).toBe('usb-1')

    await session.setAudioOutput('default')
    expect(setSinkId).toHaveBeenCalledWith('')
    expect(outputs[outputs.length - 1]?.activeId).toBe('default')

    // A stale devicechange snapshot must not roll back the user's later choice.
    let finish!: (snapshot: typeof devices) => void
    const stale = new Promise<typeof devices>((resolve) => { finish = resolve })
    vi.mocked(navigator.mediaDevices.enumerateDevices).mockImplementationOnce(
      () => stale as Promise<MediaDeviceInfo[]>,
    )
    const refreshing = session.refreshAudioOutputs()
    await session.setAudioOutput('usb-1')
    finish(devices.slice(0, 1))
    await refreshing
    expect(session.getAudioOutputState().activeId).toBe('usb-1')
    expect(setSinkId).toHaveBeenLastCalledWith('usb-1')

    // Retain the last confirmed route if recovery fails. Retry on devicechange.
    setSinkId.mockRejectedValueOnce(new Error('temporarily unavailable'))
    devices = devices.slice(0, 1)
    await session.refreshAudioOutputs()
    expect(session.getAudioOutputState().activeId).toBe('usb-1')
    setSinkId.mockClear()
    devices = [{ deviceId: 'default', kind: 'audiooutput', label: 'Default - Speakers' }]
    for (const cb of deviceChangeListeners) cb()
    await new Promise((r) => setTimeout(r, 10))
    expect(setSinkId).toHaveBeenCalledWith('')
    expect(outputs[outputs.length - 1]?.activeId).toBe('default')

    session.dispose()
  })

  it('falls back to MediaStreamAudioDestinationNode + <audio>.setSinkId and rolls back on failure', async () => {
    const devices = [
      { deviceId: 'spk', kind: 'audiooutput' as MediaDeviceKind, label: 'MacBook Pro Speakers' },
      { deviceId: 'bt-1', kind: 'audiooutput' as MediaDeviceKind, label: 'AirPods Pro' },
    ]
    Object.defineProperty(navigator, 'mediaDevices', {
      configurable: true,
      value: {
        enumerateDevices: vi.fn(async () => devices),
        addEventListener: vi.fn(),
        removeEventListener: vi.fn(),
      },
    })

    const elSetSinkId = vi.fn(async () => {})
    const elPlay = vi.fn(async () => {})
    const elPause = vi.fn()
    const createdEls: Array<{ srcObject: unknown }> = []
    document.createElement = ((tag: string) => {
      if (tag === 'audio') {
        const el = {
          autoplay: false,
          playsInline: false,
          srcObject: null as unknown,
          setSinkId: elSetSinkId,
          play: elPlay,
          pause: elPause,
        }
        createdEls.push(el)
        return el as unknown as HTMLElement
      }
      return originalCreateElement(tag)
    }) as typeof document.createElement

    const dest = { stream: { id: 'mock-stream' }, disconnect: vi.fn() }
    const destination = { id: 'ctx-dest' }
    const playbackNode = { connect: vi.fn(), disconnect: vi.fn() }

    const session = new VoiceSession({
      onPhase: () => {},
      onReady: () => {},
      onCaption: () => {},
      onCard: () => {},
      onLevel: () => {},
      onWarning: () => {},
      onError: () => {},
      onSummaryReady: () => {},
      onClosed: () => {},
    })
    const s = session as unknown as {
      audioCtx: {
        destination: unknown
        createMediaStreamDestination: () => typeof dest
        close: () => Promise<void>
      }
      playbackNode: typeof playbackNode
      initAudioOutputs(): Promise<void>
    }
    s.audioCtx = {
      destination,
      createMediaStreamDestination: vi.fn(() => dest),
      close: vi.fn(async () => {}),
    }
    s.playbackNode = playbackNode

    await s.initAudioOutputs()

    // Failing setSinkId must NOT disconnect playbackNode from ctx.destination.
    elSetSinkId.mockRejectedValueOnce(new Error('sink unavailable'))
    await expect(session.setAudioOutput('bt-1')).rejects.toThrow('sink unavailable')
    expect(playbackNode.disconnect).not.toHaveBeenCalled()
    expect(dest.disconnect).toHaveBeenCalledTimes(1)

    // Succeeding setSinkId routes playbackNode to MediaStreamAudioDestinationNode.
    await session.setAudioOutput('bt-1')
    expect(elPause).toHaveBeenCalled()
    expect(elSetSinkId).toHaveBeenCalledWith('bt-1')
    expect(elPlay).toHaveBeenCalled()
    expect(playbackNode.connect).toHaveBeenCalledWith(dest)

    const active = createdEls.find((el) => el.srcObject === dest.stream)!
    expect(active).toBeDefined()
    elSetSinkId.mockRejectedValueOnce(new Error('second sink unavailable'))
    await expect(session.setAudioOutput('spk')).rejects.toThrow('second sink unavailable')
    elPlay.mockRejectedValueOnce(new Error('play denied'))
    await expect(session.setAudioOutput('spk')).rejects.toThrow('play denied')
    expect(active.srcObject).toBe(dest.stream)
    expect(playbackNode.disconnect).toHaveBeenCalledTimes(1)
    expect(session.getAudioOutputState().activeId).toBe('bt-1')

    // Switching back to System Default reconnects to ctx.destination and tears down element.
    await session.setAudioOutput('')
    expect(playbackNode.connect).toHaveBeenLastCalledWith(destination)
    expect(createdEls[createdEls.length - 1]?.srcObject).toBeNull()

    session.dispose()
  })

  it('uses Android native AudioManager IPC commands and resets routing on dispose', async () => {
    const invoke = vi.fn(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === 'prepare_call_audio' || cmd === 'list_audio_outputs') {
        return {
          supported: true,
          devices: [
            { id: 'android:1', label: '', kind: 'earpiece' },
            { id: 'android:2', label: '', kind: 'speaker' },
          ],
          activeId: 'android:1',
          needsBluetoothPermission: false,
        }
      }
      if (cmd === 'set_audio_output') {
        return {
          supported: true,
          devices: [
            { id: 'android:1', label: '', kind: 'earpiece' },
            { id: 'android:2', label: '', kind: 'speaker' },
          ],
          activeId: String(args?.deviceId ?? ''),
          needsBluetoothPermission: false,
        }
      }
      return null
    })
    ;(window as unknown as { __TAURI_INTERNALS__: unknown }).__TAURI_INTERNALS__ = {}
    ;(window as unknown as { __TAURI__: unknown }).__TAURI__ = { core: { invoke } }
    Object.defineProperty(navigator, 'userAgent', {
      configurable: true,
      value: 'Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36',
    })

    const states: Array<{ activeId: string }> = []
    const session = new VoiceSession({
      onPhase: () => {},
      onAudioOutputsChange: (state) => states.push({ activeId: state.activeId }),
      onReady: () => {},
      onCaption: () => {},
      onCard: () => {},
      onLevel: () => {},
      onWarning: () => {},
      onError: () => {},
      onSummaryReady: () => {},
      onClosed: () => {},
    })

    await (session as unknown as { initAudioOutputs(): Promise<void> }).initAudioOutputs()
    expect(invoke).toHaveBeenCalledWith('prepare_call_audio', undefined)
    expect(states[states.length - 1]?.activeId).toBe('android:1')

    await session.setAudioOutput('android:2')
    expect(invoke).toHaveBeenCalledWith('set_audio_output', { deviceId: 'android:2' })
    expect(states[states.length - 1]?.activeId).toBe('android:2')

    window.dispatchEvent(new CustomEvent('cryo:audio-outputs-changed'))
    await new Promise((r) => setTimeout(r, 10))
    expect(invoke).toHaveBeenCalledWith('list_audio_outputs', {
      requestBluetoothPermission: false,
    })

    session.dispose()
    await vi.waitFor(() => expect(invoke).toHaveBeenCalledWith('reset_audio_output', undefined))
  })

  it('seals pre-switch captions and isolates utterance IDs when entering connecting phase', () => {
    let captions: VoiceCaption[] = []
    captions = applyVoiceCaption(captions, 'user', 'First identified', true, undefined, false, 'u1')
    captions = applyVoiceCaption(captions, 'user', 'Unfinished partial', false)

    // Mid-call agent switch transitions to `connecting`.
    captions = applyVoicePhaseToCaptions(captions, 'connecting')
    expect(captions).toHaveLength(2)
    expect(captions[1].final).toBe(true)

    // Replacement provider emits unidentified delta AND reuses utterance_id "u1":
    // neither may overwrite the sealed pre-switch captions.
    captions = applyVoiceCaption(captions, 'user', 'Brand new after switch', true)
    captions = applyVoiceCaption(
      captions,
      'user',
      'Replacement reused u1',
      true,
      undefined,
      false,
      'u1',
    )

    expect(captions.map((c) => c.text)).toEqual([
      'First identified',
      'Unfinished partial',
      'Brand new after switch',
      'Replacement reused u1',
    ])
  })
})
