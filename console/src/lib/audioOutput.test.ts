import { afterEach, describe, expect, it, vi } from 'vitest'
import {
  canSwitchAudioOutput,
  classifyWebAudioOutput,
  EMPTY_AUDIO_OUTPUT_STATE,
  isDirectSpeakerToggle,
  listNativeAudioOutputs,
  nextDirectSpeakerTarget,
  normalizeWebAudioOutputs,
  prepareNativeCallAudio,
  resetNativeAudioOutput,
  setNativeAudioOutput,
  type AudioOutputState,
} from './audioOutput'

declare global {
  interface Window {
    __TAURI_INTERNALS__?: unknown
    __TAURI__?: {
      core: {
        invoke: (cmd: string, args?: Record<string, unknown>) => Promise<unknown>
      }
    }
  }
}

const originalUa = navigator.userAgent

function mockAndroidTauri(invoke: (cmd: string, args?: Record<string, unknown>) => Promise<unknown>) {
  window.__TAURI_INTERNALS__ = {}
  window.__TAURI__ = { core: { invoke } }
  Object.defineProperty(navigator, 'userAgent', {
    value: 'Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36',
    configurable: true,
  })
}

afterEach(() => {
  delete window.__TAURI_INTERNALS__
  delete window.__TAURI__
  Object.defineProperty(navigator, 'userAgent', { value: originalUa, configurable: true })
})

describe('classifyWebAudioOutput', () => {
  it('classifies common desktop and mobile output labels', () => {
    expect(classifyWebAudioOutput('')).toBe('other')
    expect(classifyWebAudioOutput('AirPods Pro')).toBe('bluetooth')
    expect(classifyWebAudioOutput('Sony WH-1000XM5 (Bluetooth)')).toBe('bluetooth')
    expect(classifyWebAudioOutput('USB Audio Headphones')).toBe('wired')
    expect(classifyWebAudioOutput('Built-in Earpiece')).toBe('earpiece')
    expect(classifyWebAudioOutput('MacBook Pro Speakers')).toBe('speaker')
    expect(classifyWebAudioOutput('扬声器')).toBe('speaker')
    expect(classifyWebAudioOutput('Display Audio')).toBe('other')
  })
})

describe('normalizeWebAudioOutputs', () => {
  it('keeps default first, filters non-outputs, and deduplicates deviceIds', () => {
    const out = normalizeWebAudioOutputs([
      { deviceId: 'mic-1', kind: 'audioinput', label: 'Mic' },
      { deviceId: 'spk-1', kind: 'audiooutput', label: 'MacBook Pro Speakers' },
      { deviceId: 'default', kind: 'audiooutput', label: 'Default - AirPods Pro' },
      { deviceId: 'spk-1', kind: 'audiooutput', label: 'Duplicate' },
      { deviceId: '', kind: 'audiooutput', label: '' },
    ])
    expect(out).toEqual([
      { id: 'default', label: 'Default - AirPods Pro', kind: 'other', isDefault: true },
      { id: 'spk-1', label: 'MacBook Pro Speakers', kind: 'speaker' },
    ])
  })

  it('prepends synthetic system default when Safari/Firefox expose 2+ concrete devices without default', () => {
    const out = normalizeWebAudioOutputs([
      { deviceId: 'dev-a', kind: 'audiooutput', label: 'MacBook Pro Speakers' },
      { deviceId: 'dev-b', kind: 'audiooutput', label: 'AirPods Pro' },
    ])
    expect(out).toEqual([
      { id: '', label: '', kind: 'other', isDefault: true },
      { id: 'dev-a', label: 'MacBook Pro Speakers', kind: 'speaker' },
      { id: 'dev-b', label: 'AirPods Pro', kind: 'bluetooth' },
    ])
  })

  it('does not inflate a single concrete output with a synthetic default entry', () => {
    const out = normalizeWebAudioOutputs([
      { deviceId: 'dev-a', kind: 'audiooutput', label: 'MacBook Pro Speakers' },
    ])
    expect(out).toEqual([
      { id: 'dev-a', label: 'MacBook Pro Speakers', kind: 'speaker' },
    ])
  })
})

describe('direct speaker toggle and visibility helpers', () => {
  it('enables 1-tap toggle only for Android earpiece + speaker pair without pending BT permission', () => {
    const pair: AudioOutputState = {
      supported: true,
      backend: 'android-native',
      devices: [
        { id: 'android:1', label: '', kind: 'earpiece' },
        { id: 'android:2', label: '', kind: 'speaker' },
      ],
      activeId: 'android:1',
      canPromptSystemPicker: false,
      needsBluetoothPermission: false,
    }
    expect(isDirectSpeakerToggle(pair)).toBe(true)
    expect(nextDirectSpeakerTarget(pair)).toBe('android:2')
    expect(nextDirectSpeakerTarget({ ...pair, activeId: '' })).toBeNull()
    expect(canSwitchAudioOutput(pair)).toBe(true)

    const onSpeaker: AudioOutputState = { ...pair, activeId: 'android:2' }
    expect(nextDirectSpeakerTarget(onSpeaker)).toBe('android:1')

    const needsBt: AudioOutputState = { ...pair, needsBluetoothPermission: true }
    expect(isDirectSpeakerToggle(needsBt)).toBe(false)
    expect(canSwitchAudioOutput(needsBt)).toBe(true)

    const withBt: AudioOutputState = {
      ...pair,
      devices: [...pair.devices, { id: 'android:9', label: 'Pixel Buds', kind: 'bluetooth' }],
    }
    expect(isDirectSpeakerToggle(withBt)).toBe(false)
    expect(canSwitchAudioOutput(withBt)).toBe(true)

    expect(canSwitchAudioOutput(EMPTY_AUDIO_OUTPUT_STATE)).toBe(false)
    expect(
      canSwitchAudioOutput({
        supported: true,
        backend: 'web-media-element',
        devices: [{ id: 'only', label: 'Speaker', kind: 'speaker' }],
        activeId: 'only',
        canPromptSystemPicker: true,
      }),
    ).toBe(true)
  })
})

describe('native Android audio output IPC wrappers', () => {
  it('returns empty state outside Android Tauri', async () => {
    expect(await prepareNativeCallAudio()).toEqual(EMPTY_AUDIO_OUTPUT_STATE)
    expect(await listNativeAudioOutputs()).toEqual(EMPTY_AUDIO_OUTPUT_STATE)
    await expect(setNativeAudioOutput('android:1')).rejects.toThrow(/only available on Android/i)
    await expect(resetNativeAudioOutput()).resolves.toBeUndefined()
  })

  it('normalizes snapshots and forwards IPC arguments on Android Tauri', async () => {
    const invoke = vi.fn(async (cmd: string) => {
      if (cmd === 'prepare_call_audio' || cmd === 'list_audio_outputs' || cmd === 'set_audio_output') {
        return {
          supported: true,
          devices: [
            { id: 'android:5', label: ' Buds ', kind: 'bluetooth' },
            { id: 'android:2', label: '', kind: 'unknown-kind' },
          ],
          activeId: 'android:5',
          needsBluetoothPermission: true,
        }
      }
      return null
    })
    mockAndroidTauri(invoke)

    const prepared = await prepareNativeCallAudio()
    expect(prepared).toEqual({
      supported: true,
      backend: 'android-native',
      devices: [
        { id: 'android:5', label: 'Buds', kind: 'bluetooth' },
        { id: 'android:2', label: '', kind: 'other' },
      ],
      activeId: 'android:5',
      canPromptSystemPicker: false,
      needsBluetoothPermission: true,
    })
    expect(invoke).toHaveBeenCalledWith('prepare_call_audio', undefined)

    await listNativeAudioOutputs(true)
    expect(invoke).toHaveBeenCalledWith('list_audio_outputs', {
      requestBluetoothPermission: true,
    })

    await setNativeAudioOutput('android:5')
    expect(invoke).toHaveBeenCalledWith('set_audio_output', { deviceId: 'android:5' })

    await resetNativeAudioOutput()
    expect(invoke).toHaveBeenCalledWith('reset_audio_output', undefined)
  })

  it('finishes teardown before a new call can take ownership of Android routing', async () => {
    const calls: string[] = []
    let finish!: () => void
    const pending = new Promise<void>((resolve) => { finish = resolve })
    mockAndroidTauri(async (cmd) => {
      calls.push(cmd)
      if (calls.length === 1) await pending
      return { supported: true, devices: [] }
    })
    const first = prepareNativeCallAudio()
    const reset = resetNativeAudioOutput()
    const next = prepareNativeCallAudio()
    await Promise.resolve()
    expect(calls).toEqual(['prepare_call_audio'])
    finish()
    await Promise.all([first, reset, next])
    expect(calls).toEqual(['prepare_call_audio', 'reset_audio_output', 'prepare_call_audio'])
  })

  it('degrades cleanly on older shells missing prepare/list commands, while rethrowing set errors', async () => {
    const invoke = vi.fn(async () => {
      throw new Error('Command prepare_call_audio not found')
    })
    mockAndroidTauri(invoke)

    expect(await prepareNativeCallAudio()).toEqual(EMPTY_AUDIO_OUTPUT_STATE)
    expect(await listNativeAudioOutputs()).toEqual(EMPTY_AUDIO_OUTPUT_STATE)
    await expect(setNativeAudioOutput('android:1')).rejects.toThrow(/not found/)
  })
})
