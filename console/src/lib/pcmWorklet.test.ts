import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { describe, expect, it } from 'vitest'

interface WorkletInstance {
  port: {
    onmessage: ((event: { data: unknown }) => void) | null
    postMessage: (msg: unknown, transfer?: unknown[]) => void
  }
  process(inputs: Float32Array[][], outputs: Float32Array[][]): boolean
  buffered?: number
}

const ALL_SAMPLE_RATES = [8000, 16000, 24000, 44100, 48000, 96000] as const

function loadWorkletProcessors(sampleRate: number) {
  const src = readFileSync(resolve(process.cwd(), 'public/pcm-worklet.js'), 'utf8')
  const registry = new Map<string, new (options?: { processorOptions?: Record<string, unknown> }) => WorkletInstance>()
  const messages: Record<string, unknown[]> = {}

  class FakeAudioWorkletProcessor {
    port = {
      onmessage: null as ((event: { data: unknown }) => void) | null,
      postMessage: (msg: unknown) => {
        const key = this.constructor.name
        ;(messages[key] ??= []).push(msg)
      },
    }
  }

  const registerProcessor = (
    name: string,
    ctor: new (options?: { processorOptions?: Record<string, unknown> }) => WorkletInstance,
  ) => {
    registry.set(name, ctor)
  }

  const factory = new Function(
    'AudioWorkletProcessor',
    'registerProcessor',
    'sampleRate',
    src,
  ) as (
    base: typeof FakeAudioWorkletProcessor,
    reg: typeof registerProcessor,
    rate: number,
  ) => void

  factory(FakeAudioWorkletProcessor, registerProcessor, sampleRate)
  return { registry, messages }
}

function renderUntilSilent(proc: WorkletInstance, maxQuanta: number): Float32Array {
  const chunks: Float32Array[] = []
  let quietRun = 0
  for (let q = 0; q < maxQuanta; q++) {
    const out = new Float32Array(128)
    proc.process([], [[out]])
    chunks.push(out)
    const maxAbs = out.reduce((m, v) => Math.max(m, Math.abs(v)), 0)
    if (maxAbs < 1e-6 && (proc.buffered ?? 0) === 0) {
      quietRun += 1
      if (quietRun >= 4) break
    } else {
      quietRun = 0
    }
  }
  const total = new Float32Array(chunks.length * 128)
  chunks.forEach((c, i) => total.set(c, i * 128))
  return total
}

describe('pcm-worklet AudioWorklet processors', () => {
  it('absorbs a 35-second burst without dropping samples and renders finite audio across all 6 sample rates', () => {
    for (const rate of ALL_SAMPLE_RATES) {
      const { registry, messages } = loadWorkletProcessors(rate)
      const PlaybackCtor = registry.get('pcm-playback-processor')!
      const proc = new PlaybackCtor()

      // Non-zero burst of 84 chunks x 10,000 samples = 35.0 s @ 24 kHz.
      const chunkSamples = 10_000
      const chunks = 84
      for (let c = 0; c < chunks; c++) {
        const pcm = new Int16Array(chunkSamples)
        const val = Math.round(((c % 2 === 0 ? 1 : -1) * 12000))
        pcm.fill(val)
        proc.port.onmessage?.({ data: { type: 'pcm', buffer: pcm.buffer } })
      }
      expect(proc.buffered).toBe(chunkSamples * chunks)

      // Render past the 5 ms fade-in and verify playback-active event + bounded output.
      const left = new Float32Array(128)
      const right = new Float32Array(128)
      for (let q = 0; q < 8; q++) {
        proc.process([], [[left, right]])
      }
      for (let i = 0; i < 128; i++) {
        expect(Number.isFinite(left[i])).toBe(true)
        expect(left[i]).toBeGreaterThanOrEqual(-1)
        expect(left[i]).toBeLessThanOrEqual(1)
        expect(right[i]).toBe(left[i])
      }
      const playbackEvents = (messages['PcmPlaybackProcessor'] ?? []).filter(
        (m) => (m as { type?: string }).type === 'playback',
      ) as Array<{ playing: boolean }>
      expect(playbackEvents.some((e) => e.playing)).toBe(true)
    }
  })

  it('flushes short 60 ms clips cleanly at all 6 sample rates and emits playback drained (P1-1, P1-2)', () => {
    for (const rate of ALL_SAMPLE_RATES) {
      const { registry, messages } = loadWorkletProcessors(rate)
      const PlaybackCtor = registry.get('pcm-playback-processor')!
      const proc = new PlaybackCtor()

      // 60 ms @ 24 kHz = 1,440 samples (< 80 ms prime threshold).
      const clip = new Int16Array(1440).fill(16384)
      proc.port.onmessage?.({ data: { type: 'pcm', buffer: clip.buffer } })
      // Before ordered `audio_end` -> `flush`, clip stays waiting in jitter buffer.
      const pre = new Float32Array(128)
      proc.process([], [[pre]])
      expect(pre.every((v) => v === 0)).toBe(true)

      proc.port.onmessage?.({ data: { type: 'flush' } })
      const rendered = renderUntilSilent(proc, Math.ceil((rate * 0.3) / 128) + 10)
      expect(proc.buffered).toBe(0)
      expect(rendered.some((v) => v > 0.25)).toBe(true)

      const playbackEvents = (messages['PcmPlaybackProcessor'] ?? []).filter(
        (m) => (m as { type?: string }).type === 'playback',
      ) as Array<{ playing: boolean }>
      expect(playbackEvents[0]?.playing).toBe(true)
      expect(playbackEvents[playbackEvents.length - 1]?.playing).toBe(false)
    }
  })

  it('preserves terminal lookahead samples and carries over split odd bytes losslessly (P2-2, P2-5)', () => {
    // 1. At 24 kHz, an impulse strictly on the very last sample must appear in rendered output.
    const { registry } = loadWorkletProcessors(24000)
    const PlaybackCtor = registry.get('pcm-playback-processor')!
    const proc = new PlaybackCtor()

    const impulse = new Int16Array(2000)
    impulse[1999] = 28000 // last sample only!
    proc.port.onmessage?.({ data: { type: 'pcm', buffer: impulse.buffer } })
    const rendered = renderUntilSilent(proc, 40)
    const peak = rendered.reduce((m, v) => Math.max(m, v), 0)
    expect(peak).toBeGreaterThan(0.75)

    // 2. Odd-byte carryover: [01 02 03] + [04 05 06] -> 3 exact int16 samples.
    const proc2 = new PlaybackCtor()
    const a = new Uint8Array([0x00, 0x20, 0x00]) // sample 0 = 0x2000, trailing lo byte 0x00
    const b = new Uint8Array([0x40, 0x00, 0x60]) // sample 1 = 0x4000, sample 2 = 0x6000
    proc2.port.onmessage?.({ data: { type: 'pcm', buffer: a.buffer } })
    expect(proc2.buffered).toBe(1)
    proc2.port.onmessage?.({ data: { type: 'pcm', buffer: b.buffer } })
    expect(proc2.buffered).toBe(3)
  })

  it('never clicks or resurrects stale fade-out on repeated clear mid-crossfade (P2-3)', () => {
    const { registry } = loadWorkletProcessors(48000)
    const PlaybackCtor = registry.get('pcm-playback-processor')!
    const proc = new PlaybackCtor()

    const loud = new Int16Array(4800).fill(16384)
    proc.port.onmessage?.({ data: { type: 'pcm', buffer: loud.buffer } })
    const out = new Float32Array(128)
    for (let q = 0; q < 6; q++) proc.process([], [[out]])
    expect(out[127]).toBeGreaterThan(0.4)

    // First clear starts fade-out; feed new low audio so crossfade crosses near zero, then clear again!
    proc.port.onmessage?.({ data: { type: 'clear' } })
    const silent = new Int16Array(2400).fill(0)
    proc.port.onmessage?.({ data: { type: 'pcm', buffer: silent.buffer } })
    proc.process([], [[out]])
    const beforeSecondClear = out[127]
    proc.port.onmessage?.({ data: { type: 'clear' } })

    const afterSecondClear = new Float32Array(128)
    proc.process([], [[afterSecondClear]])
    // Must not jump discontinuously on the first sample after second clear.
    expect(Math.abs(afterSecondClear[0] - beforeSecondClear)).toBeLessThan(0.05)

    // Also test clear when lastOut is effectively zero after a mid-fade reset.
    for (let q = 0; q < 4; q++) proc.process([], [[afterSecondClear]])
    proc.port.onmessage?.({ data: { type: 'clear' } })
    proc.process([], [[afterSecondClear]])
    expect(afterSecondClear.every((v) => Math.abs(v) < 1e-4)).toBe(true)
  })

  it('handles actual >120 s ring-buffer overflow cleanly without NaN or unbounded clicks', () => {
    const { registry } = loadWorkletProcessors(48000)
    const PlaybackCtor = registry.get('pcm-playback-processor')!
    const proc = new PlaybackCtor()

    // Start playing first (so overflow occurs while primed).
    const initial = new Int16Array(4800).fill(12000)
    proc.port.onmessage?.({ data: { type: 'pcm', buffer: initial.buffer } })
    const out = new Float32Array(128)
    for (let q = 0; q < 6; q++) proc.process([], [[out]])

    // Push 122 seconds of 24 kHz audio (2,928,000 samples > 2,880,000 capacity).
    const chunk = new Int16Array(24_000).fill(-12000)
    for (let s = 0; s < 122; s++) {
      proc.port.onmessage?.({ data: { type: 'pcm', buffer: chunk.buffer.slice(0) } })
    }
    expect(proc.buffered).toBeLessThanOrEqual(24000 * 120)

    const prevSample = out[127]
    proc.process([], [[out]])
    expect(Number.isFinite(out[0])).toBe(true)
    // Crossfade prevents an instant +0.36 -> -0.36 step discontinuity.
    expect(Math.abs(out[0] - prevSample)).toBeLessThan(0.05)
  })

  it('strongly rejects aliasing when downsampling 24 kHz playback to 8 kHz and 16 kHz HFP rates (P1-8)', () => {
    const measureTone = (outRate: number, freqHz: number): number => {
      const { registry } = loadWorkletProcessors(outRate)
      const PlaybackCtor = registry.get('pcm-playback-processor')!
      const proc = new PlaybackCtor()
      const pcm = new Int16Array(24000) // 1 s @ 24 kHz
      for (let i = 0; i < pcm.length; i++) {
        pcm[i] = Math.round(0.5 * Math.sin((2 * Math.PI * freqHz * i) / 24000) * 32767)
      }
      proc.port.onmessage?.({ data: { type: 'pcm', buffer: pcm.buffer } })
      const block = new Float32Array(128)
      // Advance into steady state (~300 ms).
      const steadyQuanta = Math.ceil((outRate * 0.3) / 128)
      for (let q = 0; q < steadyQuanta; q++) proc.process([], [[block]])
      let sumSq = 0
      for (let i = 0; i < block.length; i++) sumSq += block[i] * block[i]
      return Math.sqrt(sumSq / block.length)
    }

    // 8 kHz HFP: 7 kHz tone would alias to 1 kHz at 0 dB without filter; must be attenuated >20 dB.
    const pass8k = measureTone(8000, 1000)
    const alias8k = measureTone(8000, 7000)
    expect(pass8k).toBeGreaterThan(0.3)
    expect(alias8k).toBeLessThan(pass8k * 0.1)

    // 16 kHz HFP: 10 kHz tone would alias to 6 kHz at -3 dB without filter; must be attenuated >20 dB.
    const pass16k = measureTone(16000, 1000)
    const alias16k = measureTone(16000, 10000)
    expect(pass16k).toBeGreaterThan(0.3)
    expect(alias16k).toBeLessThan(pass16k * 0.1)
  })

  it('gates capture until activated when waitForActivate is set, defaults active for legacy clients, and attenuates high frequencies (P1-5, P2-1)', () => {
    // 0. Legacy client without `processorOptions` starts active immediately (mixed-version safe).
    {
      const { registry, messages } = loadWorkletProcessors(48000)
      const CaptureCtor = registry.get('pcm-capture-processor')!
      const legacy = new CaptureCtor()
      const block = new Float32Array(128).fill(0.25)
      for (let q = 0; q < 10; q++) legacy.process([[block]], [])
      expect((messages['PcmCaptureProcessor'] ?? []).length).toBeGreaterThanOrEqual(1)
    }

    // 1. Pre-ready capture with `waitForActivate: true` stays completely silent until activated.
    {
      const { registry, messages } = loadWorkletProcessors(48000)
      const CaptureCtor = registry.get('pcm-capture-processor')!
      const proc = new CaptureCtor({ processorOptions: { waitForActivate: true } })
      const loudBlock = new Float32Array(128).fill(0.8)
      for (let q = 0; q < 20; q++) proc.process([[loudBlock]], [])
      expect((messages['PcmCaptureProcessor'] ?? []).length).toBe(0)

      // Activate with gen=7: first emitted frame must carry gen=7 and contain ONLY post-activate audio.
      proc.port.onmessage?.({ data: { type: 'activate', active: true, gen: 7 } })
      const quietBlock = new Float32Array(128).fill(0.0)
      for (let q = 0; q < 10; q++) proc.process([[quietBlock]], [])
      const emitted = (messages['PcmCaptureProcessor'] ?? []) as Array<{
        buffer: ArrayBuffer
        gen: number
      }>
      expect(emitted.length).toBeGreaterThanOrEqual(1)
      expect(emitted[0].gen).toBe(7)
      const firstPcm = new Int16Array(emitted[0].buffer)
      expect(firstPcm.every((s) => s === 0)).toBe(true)
    }

    // 2. 4th-order Butterworth stopband attenuation across all capture downsampling rates.
    for (const rate of [24000, 44100, 48000, 96000] as const) {
      const { registry, messages } = loadWorkletProcessors(rate)
      const CaptureCtor = registry.get('pcm-capture-processor')!

      const runTone = (freqHz: number): number => {
        const proc = new CaptureCtor()
        const key = proc.constructor.name
        messages[key] = []
        proc.port.onmessage?.({ data: { type: 'activate', active: true, gen: 1 } })
        const totalSamples = Math.ceil(rate * 0.15)
        for (let offset = 0; offset < totalSamples; offset += 128) {
          const block = new Float32Array(128)
          for (let i = 0; i < 128; i++) {
            block[i] = 0.5 * Math.sin((2 * Math.PI * freqHz * (offset + i)) / rate)
          }
          proc.process([[block]], [])
        }
        const emitted = (messages[key] ?? []) as Array<{ buffer: ArrayBuffer }>
        expect(emitted.length).toBeGreaterThanOrEqual(3)
        const lastPcm = new Int16Array(emitted[emitted.length - 1].buffer)
        let sumSq = 0
        for (let i = 0; i < lastPcm.length; i++) {
          const s = lastPcm[i] / 32768
          sumSq += s * s
        }
        return Math.sqrt(sumSq / lastPcm.length)
      }

      const speechRms = runTone(1000)
      const nearNyquistRms = runTone(Math.min(10_000, rate * 0.45))
      expect(speechRms).toBeGreaterThan(0.3)
      // 4th-order Butterworth achieves >15 dB rejection at 10 kHz across all downsampling rates.
      expect(nearNyquistRms).toBeLessThan(speechRms * 0.18)
    }
  })
})
