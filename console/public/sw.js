/**
 * Agent Console service worker.
 *
 * Cache name = `agent-console-<hash>` where <hash> comes from /precache.json,
 * written by the build. A new build ⇒ new hash ⇒ new cache; `activate`
 * deletes every other one, so old assets never pile up.
 *
 * Update policy: install does NOT skipWaiting. The page notices the waiting
 * worker (main.tsx) and shows "Update available · Reload"; only when the user
 * taps does it post SKIP_WAITING, and the resulting controllerchange reloads
 * the page once. Swapping code under a live session is what broke lazy chunks.
 *
 * Fetch policy:
 *   /api/*        never touched — answered per bearer identity, cannot be
 *                 replayed to another token, and /api/events is a stream.
 *   /assets/*     cache-first: hashed names, so a hit is always the right bytes.
 *   navigations   network-first, cached /index.html as the offline shell.
 *   everything    network-first with cache fallback.
 * Nothing is stored unless the response is ok: a cached 404 or the hub's
 * "not installed" 503 would otherwise replay as the app while offline.
 */
const PREFIX = 'agent-console-'
const PENDING_ACTION_CACHE = 'agent-console-pending-actions'
const PENDING_ACTION_KEY = '/__cryo_pending_call_action__'
const PENDING_ACTION_TTL_MS = 5 * 60 * 1000

function isConsoleClient(client) {
  if (!client || typeof client.url !== 'string') return false
  try {
    const u = new URL(client.url)
    return u.origin === self.location.origin && (u.pathname === '/' || u.pathname === '/index.html')
  } catch {
    return false
  }
}

async function storePendingCallAction(entry) {
  try {
    const cache = await caches.open(PENDING_ACTION_CACHE)
    const payload = JSON.stringify({ ...entry, createdAt: Date.now() })
    await cache.put(
      PENDING_ACTION_KEY,
      new Response(payload, { headers: { 'Content-Type': 'application/json' } }),
    )
  } catch {
    /* Cache API unavailable */
  }
}

async function drainPendingCallAction() {
  try {
    const cache = await caches.open(PENDING_ACTION_CACHE)
    const hit = await cache.match(PENDING_ACTION_KEY)
    if (!hit) return null
    await cache.delete(PENDING_ACTION_KEY)
    const data = await hit.json()
    if (!data || typeof data.createdAt !== 'number') return null
    if (Date.now() - data.createdAt > PENDING_ACTION_TTL_MS) return null
    return data
  } catch {
    return null
  }
}

async function closeCallNotifications(requestId) {
  try {
    if (!self.registration || typeof self.registration.getNotifications !== 'function') return
    const all = await self.registration.getNotifications()
    for (const n of all) {
      const tag = typeof n.tag === 'string' ? n.tag : ''
      if (!tag.startsWith('cryo-call')) continue
      if (!requestId || tag === `cryo-call-${requestId}` || n.data?.requestId === requestId) {
        n.close()
      }
    }
  } catch {
    /* ignore */
  }
}

/**
 * The current cache name, resolved once per worker from the build manifest.
 *
 * A failed lookup is *not* memoized: a rejected `activate` still activates, so a
 * worker that restarted while offline would otherwise never learn its cache name
 * again — old caches would survive forever and the global `caches.match` (oldest
 * first) would keep serving the previous build's shell. Clearing the memo lets
 * the next request retry the fetch.
 */
let cacheNamePromise = null
function cacheName() {
  cacheNamePromise ??= fetch('/precache.json', { cache: 'reload' })
    .then((r) => r.json())
    .then((m) => ({ name: PREFIX + m.hash, files: m.files }))
    .catch((e) => {
      cacheNamePromise = null
      throw e
    })
  return cacheNamePromise
}

/**
 * Read `req` from *this build's* cache first, then from any cache.
 *
 * Preferring the named cache keeps `/index.html` matched to the running build:
 * the global lookup scans oldest-first, so it would hand back a stale shell left
 * behind by an activate that could not resolve the manifest.
 *
 * Falling back on a miss matters because the name is derived from the *live*
 * manifest, not from the bytes this worker shipped. Once a new build is
 * installed and waiting, a restarted old controller resolves the new hash and
 * would miss its own `/assets/*` chunks, which still live under the old one.
 * Hashed asset names are content-addressed, so whichever cache holds them the
 * bytes are right. Same fallback when the name cannot be resolved at all:
 * offline, a possibly-old shell beats nothing.
 */
function matchCurrent(req) {
  return cacheName()
    .then(({ name }) => caches.open(name).then((c) => c.match(req)))
    .catch(() => undefined)
    .then((hit) => hit || caches.match(req))
}

self.addEventListener('install', (e) => {
  e.waitUntil(
    cacheName().then(({ name, files }) =>
      caches
        .open(name)
        .then((c) => c.addAll(files.map((f) => new Request(f, { cache: 'reload' })))),
    ),
  )
})

self.addEventListener('activate', (e) => {
  e.waitUntil(
    cacheName()
      .then(({ name }) =>
        caches
          .keys()
          .then((keys) =>
            Promise.all(
              keys
                .filter((k) => k !== name && k !== PENDING_ACTION_CACHE)
                .map((k) => caches.delete(k)),
            ),
          ),
      )
      .then(() => self.clients.claim()),
  )
})

self.addEventListener('message', (e) => {
  const data = e.data
  if (!data || typeof data !== 'object') return
  if (data.type === 'SKIP_WAITING') {
    self.skipWaiting()
    return
  }
  if (data.type === 'CRYO_CLOSE_CALL_NOTIFICATIONS') {
    e.waitUntil(closeCallNotifications(data.requestId || ''))
    return
  }
  if (data.type === 'CRYO_DRAIN_PENDING_ACTIONS') {
    e.waitUntil(
      drainPendingCallAction().then((pending) => {
        if (!pending) return
        if (e.ports && e.ports[0]) {
          e.ports[0].postMessage({ type: 'CRYO_PENDING_ACTION', action: pending })
        } else if (e.source && typeof e.source.postMessage === 'function') {
          e.source.postMessage({ type: 'CRYO_CALL_ACTION', ...pending })
        }
      }),
    )
  }
})

self.addEventListener('pushsubscriptionchange', (e) => {
  e.waitUntil(
    self.clients.matchAll({ type: 'window', includeUncontrolled: false }).then((list) => {
      for (const client of list) {
        if (isConsoleClient(client) && typeof client.postMessage === 'function') {
          client.postMessage({ type: 'CRYO_PUSH_SUBSCRIPTION_CHANGED' })
        }
      }
    }),
  )
})

self.addEventListener('push', (e) => {
  let payload = {}
  try {
    payload = e.data ? e.data.json() : {}
  } catch {
    const text = e.data ? e.data.text() : ''
    payload = { subject: text || 'Incoming agent call' }
  }
  const kind = payload.type || 'call_ring'
  const chamberName = payload.chamber_name || 'Cryochamber'
  const chamberId = payload.chamber_id || ''
  const requestId = payload.request_id || ''
  const urgent = payload.urgency === 'urgent'
  const title =
    kind === 'test'
      ? `${chamberName} · Test ring`
      : urgent
        ? `Urgent call · ${chamberName}`
        : `Incoming call · ${chamberName}`
  const subject = payload.subject || 'Agent is calling'
  const body = payload.brief ? `${subject} — ${payload.brief}` : subject
  const url = chamberId ? `/#/chamber/${chamberId}` : '/#/'
  const options = {
    body,
    icon: '/icons/icon-192.png',
    badge: '/icons/icon-192.png',
    tag: requestId ? `cryo-call-${requestId}` : 'cryo-call',
    renotify: true,
    requireInteraction: kind !== 'test',
    vibrate: [300, 160, 300, 160, 300],
    data: { kind, chamberId, requestId, url, expiresAtMs: payload.expires_at_ms || 0 },
    ...(kind === 'call_ring'
      ? {
          actions: [
            { action: 'answer', title: 'Answer' },
            { action: 'decline', title: 'Decline' },
          ],
        }
      : {}),
  }
  e.waitUntil(self.registration.showNotification(title, options))
})

self.addEventListener('notificationclick', (e) => {
  e.notification.close()
  const data = (e.notification && e.notification.data) || {}
  const action = e.action || 'open'
  const chamberId = data.chamberId || ''
  const requestId = data.requestId || ''
  const targetUrl = data.url || (chamberId ? `/#/chamber/${chamberId}` : '/#/')
  const pendingEntry = { action, chamberId, requestId }

  e.waitUntil(
    self.clients
      .matchAll({ type: 'window', includeUncontrolled: true })
      .then(async (list) => {
        const consoleClients = list.filter((c) => isConsoleClient(c) && 'focus' in c)
        const existing = consoleClients.find((c) => c.focused) || consoleClients[0]
        if (existing) {
          if (typeof existing.postMessage === 'function') {
            existing.postMessage({
              type: 'CRYO_CALL_ACTION',
              action,
              chamberId,
              requestId,
            })
          }
          return existing.focus()
        }
        // Cold-start handoff: persist the pending action (answer/decline/open)
        // in Cache storage so the newly opened console window drains it once
        // authenticated, rather than putting unchecked actions in the URL.
        if (requestId && data.kind !== 'test') {
          await storePendingCallAction(pendingEntry)
        }
        if (typeof self.clients.openWindow === 'function') {
          return self.clients.openWindow(targetUrl)
        }
        return undefined
      }),
  )
})

function isPrivate(pathname) {
  return pathname === '/api' || pathname.startsWith('/api/')
}

/** Store `res` under the current cache iff it is a successful response. */
function storeIfOk(request, res) {
  if (!res || !res.ok) return res
  const copy = res.clone()
  // Fire-and-forget: a cache write that fails (quota, unknown name) must not
  // reject into nowhere — the response has already been handed to the page.
  cacheName()
    .then(({ name }) => caches.open(name).then((c) => c.put(request, copy)))
    .catch(() => {})
  return res
}

self.addEventListener('fetch', (e) => {
  const req = e.request
  if (req.method !== 'GET') return
  const url = new URL(req.url)
  if (isPrivate(url.pathname)) return

  if (url.pathname.startsWith('/assets/')) {
    e.respondWith(
      matchCurrent(req).then((hit) => hit || fetch(req).then((res) => storeIfOk(req, res))),
    )
    return
  }

  if (req.mode === 'navigate') {
    e.respondWith(
      fetch(req)
        .then((res) => storeIfOk(req, res))
        .catch(() => matchCurrent('/index.html').then((hit) => hit || Response.error())),
    )
    return
  }

  e.respondWith(
    fetch(req)
      .then((res) => storeIfOk(req, res))
      .catch(() => matchCurrent(req).then((hit) => hit || Response.error())),
  )
})
