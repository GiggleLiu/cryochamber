import { isTauri } from './env'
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
): Promise<void> {
  if (!isTauri()) return
  const targets: MonitorHubTarget[] = enabled
    ? hubs
        .filter((h) => roleByHub[h.id] === 'owner')
        .map((h) => ({
          hub_id: h.id,
          base_url: h.url,
          token: h.token,
          pin_sha256: h.trust?.kind === 'pinned' ? h.trust.sha256 : null,
        }))
    : []
  await tauriInvoke('configure_background_monitor', {
    enabled: enabled && targets.length > 0,
    targets,
  })
}

export function cancelAndroidCallNotification(requestId: string): void {
  if (!isTauri() || !requestId) return
  void tauriInvoke('cancel_call_notification', { requestId }).catch(() => {})
}

export async function testAndroidRingNotification(): Promise<void> {
  if (!isTauri()) return
  await tauriInvoke('trigger_test_ring_notification')
}
