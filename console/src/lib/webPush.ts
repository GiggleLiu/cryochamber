import type { HubClient } from '../api/hubClient'

export type WebPushSupport = 'ready' | 'ios-needs-pwa' | 'denied' | 'unsupported'

export function urlBase64ToUint8Array(base64Url: string): Uint8Array<ArrayBuffer> {
  const padded = base64Url + '='.repeat((4 - (base64Url.length % 4)) % 4)
  const base64 = padded.replace(/-/g, '+').replace(/_/g, '/')
  const raw = atob(base64)
  const buffer = new ArrayBuffer(raw.length)
  const out = new Uint8Array(buffer)
  for (let i = 0; i < raw.length; i += 1) {
    out[i] = raw.charCodeAt(i)
  }
  return out
}

function isIosSafariBrowserTab(): boolean {
  if (typeof navigator === 'undefined' || typeof window === 'undefined') return false
  const ua = navigator.userAgent || ''
  const isIos =
    /iPad|iPhone|iPod/i.test(ua) ||
    (navigator.platform === 'MacIntel' && navigator.maxTouchPoints > 1)
  if (!isIos) return false
  const standalone =
    (navigator as unknown as { standalone?: boolean }).standalone === true ||
    window.matchMedia?.('(display-mode: standalone)').matches === true
  return !standalone
}

export function getWebPushSupport(): WebPushSupport {
  if (isIosSafariBrowserTab()) return 'ios-needs-pwa'
  if (
    typeof window === 'undefined' ||
    !('serviceWorker' in navigator) ||
    !('PushManager' in window) ||
    !('Notification' in window)
  ) {
    return 'unsupported'
  }
  if (Notification.permission === 'denied') return 'denied'
  return 'ready'
}

export async function getActiveWebPushSubscription(): Promise<PushSubscription | null> {
  if (getWebPushSupport() === 'unsupported' || getWebPushSupport() === 'ios-needs-pwa') {
    return null
  }
  try {
    const reg = await navigator.serviceWorker.ready
    return await reg.pushManager.getSubscription()
  } catch {
    return null
  }
}

export async function enableWebPush(client: HubClient, label?: string): Promise<void> {
  const support = getWebPushSupport()
  if (support === 'ios-needs-pwa') {
    throw new Error('On iPhone, tap Share → Add to Home Screen first, then open Cryochamber from your Home Screen to enable background calls.')
  }
  if (support === 'unsupported') {
    throw new Error('This browser does not support background Web Push notifications.')
  }
  const perm = await Notification.requestPermission()
  if (perm !== 'granted') {
    throw new Error('Notification permission was denied. Enable notifications in your browser settings.')
  }
  const { public_key } = await client.getVapidKey()
  const reg = await navigator.serviceWorker.ready
  let sub = await reg.pushManager.getSubscription()
  if (!sub) {
    sub = await reg.pushManager.subscribe({
      userVisibleOnly: true,
      applicationServerKey: urlBase64ToUint8Array(public_key),
    })
  }
  const json = sub.toJSON()
  if (!json.endpoint || !json.keys?.p256dh || !json.keys?.auth) {
    throw new Error('Browser returned an incomplete push subscription.')
  }
  const deviceLabel =
    label ||
    (typeof navigator !== 'undefined' && /Android/i.test(navigator.userAgent)
      ? 'Android Browser'
      : /iPhone|iPad/i.test(navigator.userAgent ?? '')
        ? 'iPhone PWA'
        : 'Browser')
  await client.subscribePush({
    endpoint: json.endpoint,
    keys: { p256dh: json.keys.p256dh, auth: json.keys.auth },
    label: deviceLabel,
  })
}

export async function disableWebPush(client: HubClient): Promise<void> {
  const sub = await getActiveWebPushSubscription()
  if (!sub) return
  const endpoint = sub.endpoint
  try {
    await sub.unsubscribe()
  } catch {
    /* still remove server-side */
  }
  await client.unsubscribePush(endpoint)
}
