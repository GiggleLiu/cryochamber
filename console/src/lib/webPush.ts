import type { HubClient } from '../api/hubClient'

export type WebPushSupport = 'ready' | 'ios-needs-pwa' | 'denied' | 'unsupported'

const ACK_STORAGE_KEY = 'agent-console.web-push-ack'
const SW_READY_TIMEOUT_MS = 8_000

interface AckRecord {
  endpoint: string
  vapidKey: string
}

function readAckRecord(): AckRecord | null {
  try {
    const raw = localStorage.getItem(ACK_STORAGE_KEY)
    if (!raw) return null
    const parsed = JSON.parse(raw) as Partial<AckRecord>
    if (typeof parsed.endpoint === 'string' && typeof parsed.vapidKey === 'string') {
      return { endpoint: parsed.endpoint, vapidKey: parsed.vapidKey }
    }
    return null
  } catch {
    return null
  }
}

function writeAckRecord(rec: AckRecord | null): void {
  try {
    if (!rec) localStorage.removeItem(ACK_STORAGE_KEY)
    else localStorage.setItem(ACK_STORAGE_KEY, JSON.stringify(rec))
  } catch {
    /* storage unavailable */
  }
}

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

function bytesEqual(a: Uint8Array, b: Uint8Array): boolean {
  if (a.length !== b.length) return false
  for (let i = 0; i < a.length; i += 1) {
    if (a[i] !== b[i]) return false
  }
  return true
}

function subscriptionKeyMatches(sub: PushSubscription, expectedVapidB64: string): boolean {
  const rawKey = sub.options?.applicationServerKey
  if (!rawKey) return false
  const actual = new Uint8Array(rawKey)
  const expected = urlBase64ToUint8Array(expectedVapidB64)
  return bytesEqual(actual, expected)
}

async function waitForServiceWorkerReady(
  timeoutMs = SW_READY_TIMEOUT_MS,
): Promise<ServiceWorkerRegistration> {
  if (typeof navigator === 'undefined' || !('serviceWorker' in navigator)) {
    throw new Error('Service Worker is not available in this browser.')
  }
  let timer: ReturnType<typeof setTimeout> | null = null
  try {
    return await Promise.race([
      navigator.serviceWorker.ready,
      new Promise<never>((_, reject) => {
        timer = setTimeout(
          () => reject(new Error('Service Worker did not become ready. Reload and try again.')),
          timeoutMs,
        )
      }),
    ])
  } finally {
    if (timer !== null) clearTimeout(timer)
  }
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

/**
 * Return the active browser PushSubscription ONLY when it has been
 * acknowledged by the hub. Prevents a browser-side subscription whose hub
 * `POST /api/push/subscribe` failed from appearing "enabled" in Settings.
 */
export async function getActiveWebPushSubscription(): Promise<PushSubscription | null> {
  if (getWebPushSupport() === 'unsupported' || getWebPushSupport() === 'ios-needs-pwa') {
    return null
  }
  try {
    const reg = await waitForServiceWorkerReady()
    const sub = await reg.pushManager.getSubscription()
    if (!sub) return null
    const ack = readAckRecord()
    if (!ack || ack.endpoint !== sub.endpoint) return null
    return sub
  } catch {
    return null
  }
}

function defaultDeviceLabel(): string {
  if (typeof navigator === 'undefined') return 'Browser'
  if (/Android/i.test(navigator.userAgent)) return 'Android Browser'
  if (/iPhone|iPad/i.test(navigator.userAgent ?? '')) return 'iPhone PWA'
  return 'Browser'
}

export async function enableWebPush(client: HubClient, label?: string): Promise<void> {
  const support = getWebPushSupport()
  if (support === 'ios-needs-pwa') {
    throw new Error(
      'On iPhone, tap Share → Add to Home Screen first, then open Cryochamber from your Home Screen to enable background calls.',
    )
  }
  if (support === 'unsupported') {
    throw new Error('This browser does not support background Web Push notifications.')
  }
  const perm = await Notification.requestPermission()
  if (perm !== 'granted') {
    throw new Error(
      'Notification permission was denied. Enable notifications in your browser settings.',
    )
  }
  const { public_key } = await client.getVapidKey()
  const reg = await waitForServiceWorkerReady()
  let sub = await reg.pushManager.getSubscription()
  // Replace an existing subscription if its VAPID applicationServerKey does
  // not match the hub's current VAPID key.
  if (sub && !subscriptionKeyMatches(sub, public_key)) {
    try {
      await sub.unsubscribe()
    } catch {
      /* proceed with fresh subscribe */
    }
    sub = null
  }
  const createdFresh = !sub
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
  try {
    await client.subscribePush({
      endpoint: json.endpoint,
      keys: { p256dh: json.keys.p256dh, auth: json.keys.auth },
      label: label || defaultDeviceLabel(),
    })
    writeAckRecord({ endpoint: json.endpoint, vapidKey: public_key })
  } catch (err) {
    writeAckRecord(null)
    if (createdFresh) {
      await sub.unsubscribe().catch(() => {})
    }
    throw err
  }
}

export async function disableWebPush(client: HubClient): Promise<void> {
  writeAckRecord(null)
  if (getWebPushSupport() === 'unsupported' || getWebPushSupport() === 'ios-needs-pwa') {
    return
  }
  let sub: PushSubscription | null = null
  try {
    const reg = await waitForServiceWorkerReady()
    sub = await reg.pushManager.getSubscription()
  } catch {
    return
  }
  if (!sub) return
  const endpoint = sub.endpoint
  try {
    await sub.unsubscribe()
  } catch {
    /* still remove server-side */
  }
  await client.unsubscribePush(endpoint)
}

/**
 * Reconcile an existing Web Push subscription on authenticated owner startup or
 * after a `pushsubscriptionchange` event: verify VAPID key match and ensure the
 * hub has the current endpoint registered.
 */
export async function reconcileWebPush(client: HubClient): Promise<boolean> {
  if (getWebPushSupport() !== 'ready') return false
  if (typeof Notification === 'undefined' || Notification.permission !== 'granted') return false
  try {
    const reg = await waitForServiceWorkerReady()
    let sub = await reg.pushManager.getSubscription()
    if (!sub) {
      writeAckRecord(null)
      return false
    }
    const { public_key } = await client.getVapidKey()
    if (!subscriptionKeyMatches(sub, public_key)) {
      await sub.unsubscribe().catch(() => {})
      sub = await reg.pushManager.subscribe({
        userVisibleOnly: true,
        applicationServerKey: urlBase64ToUint8Array(public_key),
      })
    }
    const json = sub.toJSON()
    if (!json.endpoint || !json.keys?.p256dh || !json.keys?.auth) return false
    await client.subscribePush({
      endpoint: json.endpoint,
      keys: { p256dh: json.keys.p256dh, auth: json.keys.auth },
      label: defaultDeviceLabel(),
    })
    writeAckRecord({ endpoint: json.endpoint, vapidKey: public_key })
    return true
  } catch {
    return false
  }
}

/** Close active Service Worker call notifications (all when `requestId` is omitted). */
export function closeSwCallNotifications(requestId?: string): void {
  try {
    navigator.serviceWorker?.controller?.postMessage({
      type: 'CRYO_CLOSE_CALL_NOTIFICATIONS',
      requestId: requestId ?? '',
    })
  } catch {
    /* ignore */
  }
}

/**
 * Best-effort cleanup on browser logout: remove the subscription from the hub
 * when reachable, always unsubscribe locally, clear local ack, and close any
 * open call notifications so private call info never persists after sign-out.
 */
export async function cleanupWebPushOnLogout(client?: HubClient | null): Promise<void> {
  writeAckRecord(null)
  closeSwCallNotifications()
  if (getWebPushSupport() === 'unsupported' || getWebPushSupport() === 'ios-needs-pwa') {
    return
  }
  try {
    const reg = await waitForServiceWorkerReady(3_000)
    const sub = await reg.pushManager.getSubscription()
    if (!sub) return
    const endpoint = sub.endpoint
    if (client) {
      await client.unsubscribePush(endpoint).catch(() => {})
    }
    await sub.unsubscribe().catch(() => {})
  } catch {
    /* logout cleanup is best-effort */
  }
}
