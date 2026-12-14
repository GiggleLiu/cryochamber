import { isAndroidTauri, supportsNativeBgRing } from './env'
import { tauriInvoke } from './tauri'
import type { HubAccount } from '../store/hubs'
import type { HubRole } from '../store/appStore'

const BG_RING_PREF_KEY = 'agent-console.android-bg-ring'

export interface MonitorHubTarget {
  hub_id: string
  base_url: string
  token: string
  pin_sha256: string | null
}

export interface BackgroundMonitorResult {
  supported: boolean
  active: boolean
  configuredHubs: number
  excludedHubs: string[]
  fgsRunning: boolean
  notificationsEnabled: boolean
  callChannelEnabled: boolean
  fullScreenAllowed: boolean
  warning?: string
}

export interface PendingAndroidCallAction {
  id: string
  action: 'answer' | 'decline' | 'open' | string
  hubId: string
  chamberId: string
  requestId: string
  createdAtMs: number
}

const UNSUPPORTED_RESULT: BackgroundMonitorResult = {
  supported: false,
  active: false,
  configuredHubs: 0,
  excludedHubs: [],
  fgsRunning: false,
  notificationsEnabled: false,
  callChannelEnabled: false,
  fullScreenAllowed: false,
}

export function loadAndroidBgRingPref(): boolean {
  try {
    return localStorage.getItem(BG_RING_PREF_KEY) === '1'
  } catch {
    return false
  }
}

export function saveAndroidBgRingPref(enabled: boolean): void {
  try {
    localStorage.setItem(BG_RING_PREF_KEY, enabled ? '1' : '0')
  } catch {
    /* storage unavailable */
  }
}

export function isAndroidUserAgent(): boolean {
  return typeof navigator !== 'undefined' && /Android/i.test(navigator.userAgent || '')
}

export async function syncAndroidBackgroundMonitor(
  enabled: boolean,
  hubs: HubAccount[],
  roleByHub: Record<string, HubRole>,
  options?: {
    requestPermission?: boolean
    authFailedHubs?: string[]
    pinFailedHubs?: string[]
  },
): Promise<BackgroundMonitorResult> {
  if (!supportsNativeBgRing()) return UNSUPPORTED_RESULT
  const blocked = new Set([...(options?.authFailedHubs ?? []), ...(options?.pinFailedHubs ?? [])])
  const targets: MonitorHubTarget[] = enabled
    ? hubs
        .filter((h) => roleByHub[h.id] === 'owner' && !blocked.has(h.id))
        .map((h) => ({
          hub_id: h.id,
          base_url: h.url,
          token: h.token,
          pin_sha256: h.trust?.kind === 'pinned' ? h.trust.sha256 : null,
        }))
    : []
  return tauriInvoke<BackgroundMonitorResult>('configure_background_monitor', {
    enabled: enabled && targets.length > 0,
    targets,
    requestPermission: options?.requestPermission === true,
  })
}

export async function getAndroidBackgroundMonitorStatus(): Promise<BackgroundMonitorResult> {
  if (!supportsNativeBgRing()) return UNSUPPORTED_RESULT
  return tauriInvoke<BackgroundMonitorResult>('get_background_monitor_status')
}

export async function openAndroidNotificationSettings(): Promise<void> {
  if (!isAndroidTauri()) return
  await tauriInvoke('open_notification_settings')
}

export function cancelAndroidCallNotification(requestId: string, hubId?: string): void {
  if (!supportsNativeBgRing()) return
  void tauriInvoke('cancel_call_notification', {
    hubId: hubId ?? '',
    requestId: requestId ?? '',
  }).catch(() => {})
}

export async function testAndroidRingNotification(): Promise<void> {
  if (!supportsNativeBgRing()) {
    throw new Error('Native background call notifications are only available on Android and macOS.')
  }
  await tauriInvoke('trigger_test_ring_notification')
}

export async function drainPendingAndroidCallActions(): Promise<PendingAndroidCallAction[]> {
  if (!isAndroidTauri()) return []
  try {
    return await tauriInvoke<PendingAndroidCallAction[]>('drain_pending_call_actions')
  } catch {
    return []
  }
}

export function ackAndroidCallAction(id: string): void {
  if (!isAndroidTauri() || !id) return
  void tauriInvoke('ack_call_action', { id }).catch(() => {})
}
