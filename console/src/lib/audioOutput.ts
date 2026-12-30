/**
 * Unified audio output device enumeration and routing abstraction for Voice Rooms.
 *
 * - Android Tauri shell: bridges to native `AudioManager` via Rust IPC
 *   (`prepare_call_audio`, `list_audio_outputs`, `set_audio_output`, `reset_audio_output`)
 *   because Android WebView does not implement Web `setSinkId()`.
 * - Desktop browsers & macOS Tauri WKWebView: uses `MediaDevices.enumerateDevices()`
 *   plus direct `AudioContext.setSinkId()` (Chrome/Edge) or a
 *   `MediaStreamAudioDestinationNode` → `<audio>.setSinkId()` fallback
 *   (Safari 18.4+ / macOS WKWebView / Firefox 116+).
 */

import { isAndroidTauri } from './env'
import { tauriInvoke } from './tauri'

export type AudioOutputKind = 'earpiece' | 'speaker' | 'wired' | 'bluetooth' | 'other'

export type AudioOutputBackend =
  | 'android-native'
  | 'web-audiocontext'
  | 'web-media-element'
  | 'none'

export interface AudioOutputDevice {
  id: string
  label: string
  kind: AudioOutputKind
  isDefault?: boolean
}

export interface AudioOutputState {
  supported: boolean
  backend: AudioOutputBackend
  devices: AudioOutputDevice[]
  activeId: string
  canPromptSystemPicker: boolean
  needsBluetoothPermission?: boolean
}

export const EMPTY_AUDIO_OUTPUT_STATE: AudioOutputState = {
  supported: false,
  backend: 'none',
  devices: [],
  activeId: '',
  canPromptSystemPicker: false,
}

const VALID_KINDS = new Set<AudioOutputKind>([
  'earpiece',
  'speaker',
  'wired',
  'bluetooth',
  'other',
])

function normalizeKind(raw: unknown): AudioOutputKind {
  return typeof raw === 'string' && VALID_KINDS.has(raw as AudioOutputKind)
    ? (raw as AudioOutputKind)
    : 'other'
}

export function supportsAudioContextSinkId(ctx: AudioContext | null | undefined): boolean {
  if (!ctx) return false
  return typeof (ctx as AudioContext & { setSinkId?: unknown }).setSinkId === 'function'
}

export function supportsMediaElementSinkId(): boolean {
  if (typeof document === 'undefined' || typeof document.createElement !== 'function') {
    return false
  }
  const el = document.createElement('audio') as HTMLAudioElement & { setSinkId?: unknown }
  return typeof el.setSinkId === 'function'
}

export function supportsSelectAudioOutput(): boolean {
  if (typeof navigator === 'undefined' || !navigator.mediaDevices) return false
  return (
    typeof (
      navigator.mediaDevices as MediaDevices & { selectAudioOutput?: unknown }
    ).selectAudioOutput === 'function'
  )
}

/** Best-effort icon/category classification for Web `MediaDeviceInfo.label`. */
export function classifyWebAudioOutput(label: string): AudioOutputKind {
  const lower = label.toLowerCase()
  if (!lower.trim()) return 'other'
  if (
    /bluetooth|airpods|buds|headset|beats|wf-|wh-|bose|jabra|sony|hands-free|hfp|sco|le audio|蓝牙|耳机/i.test(
      lower,
    )
  ) {
    if (/headphone|wired|usb|3\.5|aux|jack|有线/i.test(lower) && !/bluetooth|airpods|蓝牙/i.test(lower)) {
      return 'wired'
    }
    return 'bluetooth'
  }
  if (/headphone|earphone|earbud|wired|usb|line out|aux|hdmi|displayport|有线/i.test(lower)) {
    return 'wired'
  }
  if (/earpiece|receiver|handset|听筒/i.test(lower)) {
    return 'earpiece'
  }
  if (/speaker|macbook|imac|built-in|internal|揚聲器|扬声器|喇叭/i.test(lower)) {
    return 'speaker'
  }
  return 'other'
}

/** Normalize browser `enumerateDevices()` results into deduplicated `audiooutput` entries. */
export function normalizeWebAudioOutputs(
  raw: ReadonlyArray<Pick<MediaDeviceInfo, 'deviceId' | 'kind' | 'label'>>,
): AudioOutputDevice[] {
  const filtered = raw.filter((d) => d.kind === 'audiooutput')
  const seen = new Set<string>()
  const hasExplicitDefault = filtered.some((d) => d.deviceId === 'default')
  const hasNamedOrNonEmpty = filtered.some((d) => Boolean(d.deviceId))

  const result: AudioOutputDevice[] = []
  for (const d of filtered) {
    if (!d.deviceId && (hasExplicitDefault || hasNamedOrNonEmpty)) continue
    if (seen.has(d.deviceId)) continue
    seen.add(d.deviceId)
    const isDefault = d.deviceId === 'default' || d.deviceId === ''
    const label = d.label?.trim() || ''
    result.push({
      id: d.deviceId,
      label,
      kind: isDefault ? 'other' : classifyWebAudioOutput(label),
      ...(isDefault ? { isDefault: true } : {}),
    })
  }

  // Keep `default` pinned first when present.
  result.sort((a, b) => {
    if (a.isDefault && !b.isDefault) return -1
    if (!a.isDefault && b.isDefault) return 1
    return 0
  })

  // Safari 18.4+ and Firefox omit a synthetic `'default'` device entry. When
  // two or more concrete devices are visible, prepend a System Default entry so
  // users can always return to OS-managed routing.
  if (result.length >= 2 && !result.some((d) => d.isDefault)) {
    result.unshift({ id: '', label: '', kind: 'other', isDefault: true })
  }

  return result
}

/** True when Android exposes exactly Earpiece and Speaker (ideal for 1-tap toggling). */
export function isDirectSpeakerToggle(state: AudioOutputState): boolean {
  if (
    state.backend !== 'android-native' ||
    state.needsBluetoothPermission ||
    !state.devices.some((device) => device.id === state.activeId) ||
    state.devices.length !== 2
  ) {
    return false
  }
  const kinds = new Set(state.devices.map((d) => d.kind))
  return kinds.has('earpiece') && kinds.has('speaker')
}

export function nextDirectSpeakerTarget(state: AudioOutputState): string | null {
  if (!isDirectSpeakerToggle(state)) return null
  const active = state.devices.find((d) => d.id === state.activeId)
  const targetKind: AudioOutputKind = active?.kind === 'speaker' ? 'earpiece' : 'speaker'
  return state.devices.find((d) => d.kind === targetKind)?.id ?? null
}

export function canSwitchAudioOutput(state: AudioOutputState): boolean {
  return (
    state.supported &&
    (state.devices.length >= 2 ||
      state.canPromptSystemPicker ||
      state.needsBluetoothPermission === true)
  )
}

interface NativeAudioOutputListRaw {
  supported?: boolean
  devices?: Array<{ id?: unknown; label?: unknown; kind?: unknown }>
  activeId?: unknown
  needsBluetoothPermission?: unknown
}

function parseNativeAudioOutputList(raw: NativeAudioOutputListRaw | null | undefined): AudioOutputState {
  if (!raw || raw.supported !== true) return EMPTY_AUDIO_OUTPUT_STATE
  const devices: AudioOutputDevice[] = Array.isArray(raw.devices)
    ? raw.devices
        .filter((d): d is { id: string; label?: unknown; kind?: unknown } =>
          Boolean(d && typeof d.id === 'string' && d.id.length > 0),
        )
        .map((d) => ({
          id: d.id,
          label: typeof d.label === 'string' ? d.label.trim() : '',
          kind: normalizeKind(d.kind),
        }))
    : []
  const activeId = typeof raw.activeId === 'string' ? raw.activeId : ''
  return {
    supported: true,
    backend: 'android-native',
    devices,
    activeId,
    canPromptSystemPicker: false,
    needsBluetoothPermission: raw.needsBluetoothPermission === true,
  }
}

// Android's AudioManager is process-wide. Queue mutations in call order so
// a slow prepare or switch from a previous call can never outlive its reset.
// Permission prompts and read-only snapshots do not block teardown.
let nativeChanges = Promise.resolve()

function changeNativeAudio<T>(operation: () => Promise<T>): Promise<T> {
  const result = nativeChanges.then(operation)
  nativeChanges = result.then(() => undefined, () => undefined)
  return result
}

export async function prepareNativeCallAudio(): Promise<AudioOutputState> {
  if (!isAndroidTauri()) return EMPTY_AUDIO_OUTPUT_STATE
  try {
    return parseNativeAudioOutputList(await changeNativeAudio(() =>
      tauriInvoke<NativeAudioOutputListRaw>('prepare_call_audio'),
    ))
  } catch {
    return EMPTY_AUDIO_OUTPUT_STATE
  }
}

export async function listNativeAudioOutputs(
  requestBluetoothPermission = false,
): Promise<AudioOutputState> {
  if (!isAndroidTauri()) return EMPTY_AUDIO_OUTPUT_STATE
  try {
    const raw = await tauriInvoke<NativeAudioOutputListRaw>('list_audio_outputs', {
      requestBluetoothPermission,
    })
    return parseNativeAudioOutputList(raw)
  } catch {
    return EMPTY_AUDIO_OUTPUT_STATE
  }
}

export async function setNativeAudioOutput(deviceId: string): Promise<AudioOutputState> {
  if (!isAndroidTauri()) {
    throw new Error('Native audio output switching is only available on Android.')
  }
  const raw = await changeNativeAudio(() =>
    tauriInvoke<NativeAudioOutputListRaw>('set_audio_output', { deviceId }),
  )
  return parseNativeAudioOutputList(raw)
}

export async function resetNativeAudioOutput(): Promise<void> {
  if (!isAndroidTauri()) return
  try {
    await changeNativeAudio(() => tauriInvoke('reset_audio_output'))
  } catch {
    /* ignore older shells or teardown failures */
  }
}
