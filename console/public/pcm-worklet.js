/**
 * AudioWorklet processors for low-latency mobile voice calls:
 * - `pcm-capture-processor`: resamples hardware mic rate -> 16 kHz mono s16le
 *   in 20 ms (320-sample / 640-byte) packets and reports mic RMS level.
 * - `pcm-playback-processor`: plays 24 kHz mono s16le downlink PCM resampled
 *   to hardware output rate with instant ring-buffer flush on barge-in.
 */

const TARGET_CAPTURE_RATE = 16000
const CAPTURE_FRAME_SAMPLES = 320 // 20 ms @ 16 kHz
const SOURCE_PLAYBACK_RATE = 24000

class PcmCaptureProcessor extends AudioWorkletProcessor {
  constructor() {
    super()
    this.ratio = sampleRate / TARGET_CAPTURE_RATE
    this.phase = 0
    this.prevSample = 0
    this.frame = new Int16Array(CAPTURE_FRAME_SAMPLES)
    this.framePos = 0
    this.muted = false
    this.energyAcc = 0
    this.energyCount = 0

    this.port.onmessage = (event) => {
      const msg = event.data
      if (msg && msg.type === 'mute') {
        this.muted = Boolean(msg.muted)
        this.framePos = 0
      }
    }
  }

  process(inputs) {
    const input = inputs[0]
    if (!input || input.length === 0) return true
    const ch = input[0]
    if (!ch || ch.length === 0) return true

    if (this.muted) {
      this.energyAcc = 0
      this.energyCount = 0
      return true
    }

    let sumSq = 0
    for (let i = 0; i < ch.length; i++) {
      sumSq += ch[i] * ch[i]
    }
    this.energyAcc += sumSq
    this.energyCount += ch.length

    // Linear resampling from hardware sampleRate to 16 kHz
    let pos = this.phase
    const len = ch.length
    while (pos < len) {
      const idx = Math.floor(pos)
      const frac = pos - idx
      const s0 = idx === 0 ? this.prevSample : ch[idx - 1]
      const s1 = ch[idx]
      const sample = s0 + (s1 - s0) * frac
      const clamped = Math.max(-1, Math.min(1, sample))
      this.frame[this.framePos++] = clamped < 0 ? Math.round(clamped * 32768) : Math.round(clamped * 32767)

      if (this.framePos >= CAPTURE_FRAME_SAMPLES) {
        const out = new Int16Array(this.frame)
        const rms = this.energyCount > 0 ? Math.sqrt(this.energyAcc / this.energyCount) : 0
        this.energyAcc = 0
        this.energyCount = 0
        this.port.postMessage({ type: 'pcm', buffer: out.buffer, level: Math.min(1, rms * 4) }, [out.buffer])
        this.framePos = 0
      }
      pos += this.ratio
    }

    this.phase = pos - len
    this.prevSample = ch[len - 1]
    return true
  }
}

class PcmPlaybackProcessor extends AudioWorkletProcessor {
  constructor() {
    super()
    // ~12 seconds of 24 kHz mono samples
    this.capacity = SOURCE_PLAYBACK_RATE * 12
    this.ring = new Float32Array(this.capacity)
    this.readIdx = 0
    this.writeIdx = 0
    this.buffered = 0
    this.step = SOURCE_PLAYBACK_RATE / sampleRate
    this.fracPos = 0
    this.curSample = 0
    this.nextSample = 0
    this.primed = false
    this.levelCounter = 0

    this.port.onmessage = (event) => {
      const msg = event.data
      if (!msg) return
      if (msg.type === 'clear') {
        this.readIdx = 0
        this.writeIdx = 0
        this.buffered = 0
        this.fracPos = 0
        this.curSample = 0
        this.nextSample = 0
        this.primed = false
        return
      }
      if (msg.type === 'pcm' && msg.buffer) {
        const view = new Int16Array(msg.buffer)
        for (let i = 0; i < view.length; i++) {
          if (this.buffered >= this.capacity) {
            // Drop oldest sample on overflow rather than stalling
            this.readIdx = (this.readIdx + 1) % this.capacity
            this.buffered--
          }
          this.ring[this.writeIdx] = view[i] / 32768
          this.writeIdx = (this.writeIdx + 1) % this.capacity
          this.buffered++
        }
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

  process(_inputs, outputs) {
    const output = outputs[0]
    if (!output || output.length === 0) return true
    const ch = output[0]
    if (!ch) return true

    // Wait for ~40ms of jitter buffer on initial burst before starting playback
    if (!this.primed) {
      if (this.buffered < 960) {
        ch.fill(0)
        return true
      }
      this.curSample = this.popSample()
      this.nextSample = this.popSample()
      this.fracPos = 0
      this.primed = true
    }

    let sumSq = 0
    for (let i = 0; i < ch.length; i++) {
      if (this.buffered <= 0 && this.fracPos >= 1) {
        ch[i] = 0
        this.primed = false
        continue
      }
      while (this.fracPos >= 1 && this.buffered > 0) {
        this.curSample = this.nextSample
        this.nextSample = this.popSample()
        this.fracPos -= 1
      }
      const val = this.curSample + (this.nextSample - this.curSample) * Math.min(1, this.fracPos)
      ch[i] = val
      sumSq += val * val
      this.fracPos += this.step
    }

    // Mirror mono output across any extra channels (stereo headphones/speakers)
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
