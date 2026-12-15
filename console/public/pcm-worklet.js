/**
 * AudioWorklet processors for low-latency voice calls:
 * - `pcm-capture-processor`: 4th-order Butterworth anti-aliasing low-pass
 *   filtering + resampling from hardware mic rate to 16 kHz mono s16le in
 *   20 ms (320-sample / 640-byte) packets, gated by an explicit `activate`
 *   generation token so pre-ready mic samples never leak onto the wire.
 * - `pcm-playback-processor`: plays 24 kHz mono s16le downlink PCM with a
 *   120 s burst-tolerant ring buffer, 4th-order Butterworth anti-aliasing when
 *   downsampling to 8/16 kHz HFP outputs, 4-point Catmull-Rom cubic
 *   interpolation with full terminal-sample drainage, click-free fade-in /
 *   fade-out ramps, odd-byte stream carryover, and playback-active reporting.
 */

const TARGET_CAPTURE_RATE = 16000
const CAPTURE_FRAME_SAMPLES = 320 // 20 ms @ 16 kHz
const SOURCE_PLAYBACK_RATE = 24000
const PLAYBACK_RING_SECONDS = 120
const PLAYBACK_PRIME_SAMPLES = 1920 // 80 ms @ 24 kHz jitter buffer

// Exact 4th-order Butterworth pole 1/Q values: 2*cos(pi/8) and 2*cos(3*pi/8).
const BW4_INV_Q1 = 2 * Math.cos(Math.PI / 8)
const BW4_INV_Q2 = 2 * Math.cos((3 * Math.PI) / 8)

function makeBiquadSection(fc, fs, invQ) {
  const k = Math.tan((Math.PI * fc) / fs)
  const k2 = k * k
  const norm = 1 / (1 + k * invQ + k2)
  const b0 = k2 * norm
  return {
    b0,
    b1: 2 * b0,
    b2: b0,
    a1: 2 * (k2 - 1) * norm,
    a2: (1 - k * invQ + k2) * norm,
    z1: 0,
    z2: 0,
  }
}

function resetBiquad(s) {
  if (!s) return
  s.z1 = 0
  s.z2 = 0
}

function stepButterworth4(s1, s2, x) {
  const y1 = s1.b0 * x + s1.z1
  s1.z1 = s1.b1 * x - s1.a1 * y1 + s1.z2
  s1.z2 = s1.b2 * x - s1.a2 * y1
  const y2 = s2.b0 * y1 + s2.z1
  s2.z1 = s2.b1 * y1 - s2.a1 * y2 + s2.z2
  s2.z2 = s2.b2 * y1 - s2.a2 * y2
  return y2
}

class PcmCaptureProcessor extends AudioWorkletProcessor {
  constructor(options) {
    super()
    this.ratio = sampleRate / TARGET_CAPTURE_RATE
    this.phase = 0
    this.prevSample = 0
    this.frame = new Int16Array(CAPTURE_FRAME_SAMPLES)
    this.framePos = 0
    // Default to active for backward compatibility with older cached Console
    // bundles that do not send `{ type: 'activate' }`; new VoiceSession passes
    // `{ processorOptions: { waitForActivate: true } }` to hold mic capture
    // until server `ready`.
    this.active = !options?.processorOptions?.waitForActivate
    this.muted = false
    this.gen = 0
    this.energyAcc = 0
    this.energyCount = 0

    // 4th-order Butterworth low-pass at 6.4 kHz (0.40 * 16 kHz, -24 dB/oct)
    // when downsampling from >16 kHz hardware rates to strongly attenuate
    // above-Nyquist energy before 16 kHz decimation.
    this.useLowPass = sampleRate > TARGET_CAPTURE_RATE * 1.05
    if (this.useLowPass) {
      const fc = TARGET_CAPTURE_RATE * 0.4
      this.lp1 = makeBiquadSection(fc, sampleRate, BW4_INV_Q1)
      this.lp2 = makeBiquadSection(fc, sampleRate, BW4_INV_Q2)
    } else {
      this.lp1 = null
      this.lp2 = null
    }
    this.filtered = new Float32Array(128)

    this.port.onmessage = (event) => {
      const msg = event.data
      if (!msg) return
      if (msg.type === 'activate') {
        this.active = Boolean(msg.active)
        if (typeof msg.gen === 'number') this.gen = msg.gen
        this.resetState()
        return
      }
      if (msg.type === 'mute') {
        this.muted = Boolean(msg.muted)
        this.resetState()
      }
    }
  }

  resetState() {
    this.framePos = 0
    this.phase = 0
    this.prevSample = 0
    this.energyAcc = 0
    this.energyCount = 0
    resetBiquad(this.lp1)
    resetBiquad(this.lp2)
  }

  process(inputs) {
    const input = inputs[0]
    if (!input || input.length === 0) return true
    const ch = input[0]
    if (!ch || ch.length === 0) return true

    if (!this.active || this.muted) {
      this.energyAcc = 0
      this.energyCount = 0
      return true
    }

    const len = ch.length
    let src = ch
    let sumSq = 0
    if (this.useLowPass && this.lp1 && this.lp2) {
      if (this.filtered.length < len) {
        this.filtered = new Float32Array(len)
      }
      for (let i = 0; i < len; i++) {
        const x = ch[i]
        sumSq += x * x
        this.filtered[i] = stepButterworth4(this.lp1, this.lp2, x)
      }
      src = this.filtered
    } else {
      for (let i = 0; i < len; i++) {
        sumSq += ch[i] * ch[i]
      }
    }
    this.energyAcc += sumSq
    this.energyCount += len

    // Linear resampling of anti-aliased signal from hardware rate to 16 kHz.
    let pos = this.phase
    while (pos < len) {
      const idx = Math.floor(pos)
      const frac = pos - idx
      const s0 = idx === 0 ? this.prevSample : src[idx - 1]
      const s1 = src[idx]
      const sample = s0 + (s1 - s0) * frac
      const clamped = Math.max(-1, Math.min(1, sample))
      this.frame[this.framePos++] =
        clamped < 0 ? Math.round(clamped * 32768) : Math.round(clamped * 32767)

      if (this.framePos >= CAPTURE_FRAME_SAMPLES) {
        const out = new Int16Array(this.frame)
        const rms = this.energyCount > 0 ? Math.sqrt(this.energyAcc / this.energyCount) : 0
        this.energyAcc = 0
        this.energyCount = 0
        this.port.postMessage(
          { type: 'pcm', buffer: out.buffer, level: Math.min(1, rms * 4), gen: this.gen },
          [out.buffer],
        )
        this.framePos = 0
      }
      pos += this.ratio
    }

    this.phase = pos - len
    this.prevSample = src[len - 1]
    return true
  }
}

class PcmPlaybackProcessor extends AudioWorkletProcessor {
  constructor() {
    super()
    // 120 seconds of 24 kHz mono samples (~11.5 MB) absorbs 10-15x real-time
    // TTS bursts from long replies without overwriting active audio.
    this.capacity = SOURCE_PLAYBACK_RATE * PLAYBACK_RING_SECONDS
    this.ring = new Float32Array(this.capacity)
    this.readIdx = 0
    this.writeIdx = 0
    this.buffered = 0
    this.step = SOURCE_PLAYBACK_RATE / sampleRate
    this.fracPos = 0
    this.s0 = 0
    this.s1 = 0
    this.s2 = 0
    this.s3 = 0
    this.tailSamples = 0
    this.primed = false
    this.flushRequested = false
    this.isPlaying = false
    this.pendingOddByte = -1
    this.fadeSamples = Math.max(64, Math.round(sampleRate * 0.005)) // ~5 ms de-click ramp
    this.fadeInRemaining = 0
    this.fadeOutVal = 0
    this.fadeOutRemaining = 0
    this.lastOut = 0
    this.levelCounter = 0

    // When hardware output is below 24 kHz (e.g. 8/16 kHz Bluetooth HFP),
    // filter 24 kHz source samples with a 4th-order Butterworth low-pass at
    // 0.40 * sampleRate before decimation to prevent folding artifacts.
    this.useDownsampleFilter = sampleRate < SOURCE_PLAYBACK_RATE * 0.98
    if (this.useDownsampleFilter) {
      const fc = sampleRate * 0.4
      this.dsLp1 = makeBiquadSection(fc, SOURCE_PLAYBACK_RATE, BW4_INV_Q1)
      this.dsLp2 = makeBiquadSection(fc, SOURCE_PLAYBACK_RATE, BW4_INV_Q2)
    } else {
      this.dsLp1 = null
      this.dsLp2 = null
    }

    this.port.onmessage = (event) => {
      const msg = event.data
      if (!msg) return
      if (msg.type === 'clear') {
        this.readIdx = 0
        this.writeIdx = 0
        this.buffered = 0
        this.fracPos = 0
        this.s0 = 0
        this.s1 = 0
        this.s2 = 0
        this.s3 = 0
        this.tailSamples = 0
        this.primed = false
        this.flushRequested = false
        this.pendingOddByte = -1
        this.fadeInRemaining = 0
        resetBiquad(this.dsLp1)
        resetBiquad(this.dsLp2)
        this.beginFadeOut()
        this.setPlaying(false)
        return
      }
      if (msg.type === 'flush') {
        if (!this.primed && this.buffered > 0) {
          this.flushRequested = true
        }
        return
      }
      if (msg.type === 'pcm' && msg.buffer) {
        this.enqueueBytes(new Uint8Array(msg.buffer))
      }
    }
  }

  setPlaying(next) {
    if (this.isPlaying !== next) {
      this.isPlaying = next
      this.port.postMessage({ type: 'playback', playing: next })
    }
  }

  /** Always overwrite both fade-out fields so repeated clears/overflows never
   * resurrect a stale crossfade amplitude. */
  beginFadeOut() {
    if (Math.abs(this.lastOut) > 1e-4) {
      this.fadeOutVal = this.lastOut
      this.fadeOutRemaining = this.fadeSamples
    } else {
      this.fadeOutVal = 0
      this.fadeOutRemaining = 0
    }
  }

  pushFloatSample(sample) {
    let val = sample
    if (this.useDownsampleFilter && this.dsLp1 && this.dsLp2) {
      val = stepButterworth4(this.dsLp1, this.dsLp2, val)
    }
    let overflowed = false
    if (this.buffered >= this.capacity) {
      this.readIdx = (this.readIdx + 1) % this.capacity
      this.buffered--
      overflowed = true
    }
    this.ring[this.writeIdx] = val
    this.writeIdx = (this.writeIdx + 1) % this.capacity
    this.buffered++
    return overflowed
  }

  enqueueBytes(bytes) {
    if (bytes.length === 0) return
    let offset = 0
    let overflowed = false

    // Carry over a single trailing odd byte from the previous chunk so
    // mid-sample stream splits stay lossless.
    if (this.pendingOddByte >= 0) {
      const lo = this.pendingOddByte
      const hi = bytes[0]
      this.pendingOddByte = -1
      offset = 1
      let s16 = (hi << 8) | lo
      if (s16 >= 0x8000) s16 -= 0x10000
      if (this.pushFloatSample(s16 / 32768)) overflowed = true
    }

    const remaining = bytes.length - offset
    const evenBytes = remaining & ~1
    const end = offset + evenBytes
    for (let i = offset; i < end; i += 2) {
      let s16 = (bytes[i + 1] << 8) | bytes[i]
      if (s16 >= 0x8000) s16 -= 0x10000
      if (this.pushFloatSample(s16 / 32768)) overflowed = true
    }
    if (end < bytes.length) {
      this.pendingOddByte = bytes[end]
    }

    if (overflowed && this.primed) {
      this.beginFadeOut()
      this.primeFromRing()
    } else if (this.primed) {
      // Seamlessly refill lookahead slots if new PCM arrived while draining the tail.
      if (this.tailSamples === 0 && this.buffered > 0) {
        this.s2 = this.popSample()
        this.s3 = this.s2
        this.tailSamples = 1
      }
      if (this.tailSamples === 1 && this.buffered > 0) {
        this.s3 = this.popSample()
        this.tailSamples = 2
      }
    }
  }

  popSample() {
    if (this.buffered <= 0) return 0
    const s = this.ring[this.readIdx]
    this.readIdx = (this.readIdx + 1) % this.capacity
    this.buffered--
    return s
  }

  primeFromRing() {
    const first = this.popSample()
    let tail = 0
    let second = first
    let third = first
    if (this.buffered > 0) {
      second = this.popSample()
      tail = 1
      if (this.buffered > 0) {
        third = this.popSample()
        tail = 2
      } else {
        third = second
      }
    }
    this.s0 = first
    this.s1 = first
    this.s2 = second
    this.s3 = third
    this.tailSamples = tail
    this.fracPos = 0
    this.primed = true
    this.flushRequested = false
    this.fadeInRemaining = this.fadeSamples
    this.setPlaying(true)
  }

  advanceWindow() {
    if (this.buffered > 0) {
      this.s0 = this.s1
      this.s1 = this.s2
      this.s2 = this.s3
      this.s3 = this.popSample()
      return true
    }
    if (this.tailSamples > 0) {
      // Drain remaining valid lookahead samples (`s2`, then `s3`) using
      // constant endpoint extension before declaring underrun.
      this.s0 = this.s1
      this.s1 = this.s2
      this.s2 = this.s3
      this.tailSamples--
      return true
    }
    return false
  }

  nextSilenceSample() {
    if (this.fadeOutRemaining > 0) {
      this.fadeOutRemaining--
      const val = this.fadeOutVal * (this.fadeOutRemaining / this.fadeSamples)
      this.lastOut = val
      return val
    }
    this.lastOut = 0
    this.setPlaying(false)
    return 0
  }

  process(_inputs, outputs) {
    const output = outputs[0]
    if (!output || output.length === 0) return true
    const ch = output[0]
    if (!ch) return true

    if (!this.primed) {
      const minNeeded = this.flushRequested ? 1 : PLAYBACK_PRIME_SAMPLES
      if (this.buffered >= minNeeded) {
        this.primeFromRing()
      }
    }

    let sumSq = 0
    for (let i = 0; i < ch.length; i++) {
      if (!this.primed) {
        const val = this.nextSilenceSample()
        ch[i] = val
        sumSq += val * val
        continue
      }

      let drained = false
      while (this.fracPos >= 1) {
        if (!this.advanceWindow()) {
          drained = true
          break
        }
        this.fracPos -= 1
      }
      if (drained) {
        this.primed = false
        this.flushRequested = false
        this.fadeInRemaining = 0
        this.beginFadeOut()
        const val = this.nextSilenceSample()
        ch[i] = val
        sumSq += val * val
        continue
      }

      // 4-point Catmull-Rom cubic interpolation for clean resampling.
      const t = this.fracPos
      const c0 = this.s1
      const c1 = 0.5 * (this.s2 - this.s0)
      const c2 = this.s0 - 2.5 * this.s1 + 2.0 * this.s2 - 0.5 * this.s3
      const c3 = 0.5 * (this.s3 - this.s0) + 1.5 * (this.s1 - this.s2)
      let val = ((c3 * t + c2) * t + c1) * t + c0
      if (val > 1) val = 1
      else if (val < -1) val = -1

      if (this.fadeInRemaining > 0) {
        val *= 1 - this.fadeInRemaining / this.fadeSamples
        this.fadeInRemaining--
      }
      if (this.fadeOutRemaining > 0) {
        this.fadeOutRemaining--
        val += this.fadeOutVal * (this.fadeOutRemaining / this.fadeSamples)
        if (val > 1) val = 1
        else if (val < -1) val = -1
      }

      ch[i] = val
      this.lastOut = val
      sumSq += val * val
      this.fracPos += this.step
    }

    // Mirror mono output across any extra channels (stereo headphones/speakers).
    for (let c = 1; c < output.length; c++) {
      output[c].set(ch)
    }

    this.levelCounter++
    if (this.levelCounter >= 12) {
      this.levelCounter = 0
      const rms = Math.sqrt(sumSq / ch.length)
      this.port.postMessage({ type: 'level', level: Math.min(1, rms * 3.5) })
    }
    return true
  }
}

registerProcessor('pcm-capture-processor', PcmCaptureProcessor)
registerProcessor('pcm-playback-processor', PcmPlaybackProcessor)
