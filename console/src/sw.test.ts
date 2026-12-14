import { viewFromHash } from './lib/hashRoute'
// The exact bytes that ship as /sw.js — `?raw` keeps this test pinned to the
// deployed file rather than a copy that could drift.
import SOURCE from '../public/sw.js?raw'

/**
 * The production service worker is plain JS shipped verbatim from public/, so
 * there is nothing to import normally. This loads the real file's source into a
 * sandbox with a mocked `self`/`caches`/`fetch`, captures the listeners it
 * registers, and drives them — the same code the browser runs, with the storage
 * layer observable.
 */

const HASH = 'abcd1234'
const CACHE = `agent-console-${HASH}`
const MANIFEST = { hash: HASH, files: ['/index.html', '/manifest.webmanifest', '/assets/index-abc.js'] }

interface FakeResponse {
  ok: boolean
  status: number
  clone: () => FakeResponse
  body?: string
}
function res(status = 200, body = 'net'): FakeResponse {
  const r: FakeResponse = { ok: status >= 200 && status < 300, status, body, clone: () => r }
  return r
}

interface FetchEvent {
  request: { url: string; method: string; mode: string }
  respondWith: ReturnType<typeof vi.fn>
}

const key = (req: { url: string } | string) => (typeof req === 'string' ? req : req.url)

function loadWorker(opts: {
  existingCaches?: string[]
  network?: (input: unknown) => Promise<FakeResponse>
  precache?: () => Promise<FakeResponse>
  /** Contents of the current build's cache. */
  cached?: Record<string, FakeResponse>
  /** Every cache, oldest first — what the global `caches.match` scans. */
  stores?: Record<string, Record<string, FakeResponse>>
} = {}) {
  const listeners: Record<string, (e: unknown) => void> = {}
  // One store per cache name, so a read can be attributed to the cache it came
  // from — the whole point of name-scoping reads.
  const stores: Record<string, Record<string, FakeResponse>> =
    opts.stores ?? { [CACHE]: { ...(opts.cached ?? {}) } }
  const entries: Record<string, ReturnType<typeof makeEntry>> = {}
  function makeEntry(name: string) {
    return {
      put: vi.fn(async (req: { url: string } | string, r: FakeResponse) => {
        stores[name][key(req)] = r
      }),
      addAll: vi.fn(async () => {}),
      match: vi.fn(async (req: { url: string } | string) => stores[name][key(req)]),
      delete: vi.fn(async (req: { url: string } | string) => {
        const k = key(req)
        const existed = k in stores[name]
        delete stores[name][k]
        return existed
      }),
    }
  }
  function open(name: string) {
    stores[name] ??= {}
    entries[name] ??= makeEntry(name)
    return entries[name]
  }
  const entry = open(CACHE)
  const caches = {
    open: vi.fn(async (name: string) => open(name)),
    match: vi.fn(async (req: { url: string } | string) => {
      for (const name of Object.keys(stores)) {
        const hit = stores[name][key(req)]
        if (hit) return hit
      }
      return undefined
    }),
    keys: vi.fn(async () => opts.existingCaches ?? Object.keys(stores)),
    delete: vi.fn(async (name: string) => {
      delete stores[name]
      return true
    }),
  }
  // `opts.network` models how the *app's* requests are answered (offline, 404).
  // /precache.json is written by the build and served by default, so a test's
  // override does not have to know about it — `opts.precache` overrides it
  // separately for the cases where the manifest itself is unreachable.
  const app = opts.network ?? (async () => res(200))
  const manifest =
    opts.precache ??
    (async () => {
      const r = res(200) as FakeResponse & { json: () => Promise<unknown> }
      r.json = async () => MANIFEST
      return r
    })
  const network = vi.fn(async (input: unknown) => {
    const url = typeof input === 'string' ? input : (input as { url: string }).url
    return url.endsWith('/precache.json') ? manifest() : app(input)
  })
  const self = {
    addEventListener: (type: string, fn: (e: unknown) => void) => {
      listeners[type] = fn
    },
    skipWaiting: vi.fn(),
    clients: {
      claim: vi.fn(async () => {}),
      matchAll: vi.fn(
        async () =>
          [] as Array<{
            url: string
            focused?: boolean
            focus: () => Promise<void>
            postMessage: (m: unknown) => void
          }>,
      ),
      openWindow: vi.fn(async () => null),
    },
    registration: {
      showNotification: vi.fn(async () => {}),
      getNotifications: vi.fn(
        async () => [] as Array<{ tag?: string; data?: Record<string, unknown>; close: () => void }>,
      ),
    },
    location: { origin: 'https://app.example' },
  }
  const Request = function (this: { url: string; init?: unknown }, url: string, init?: unknown) {
    this.url = url
    this.init = init
  } as unknown as typeof globalThis.Request
  class MockResponse {
    body: string
    ok = true
    status = 200
    constructor(body = '') {
      this.body = body
    }
    clone() {
      return new MockResponse(this.body)
    }
    async json() {
      return JSON.parse(this.body)
    }
    static error() {
      return { error: true }
    }
  }
  new Function('self', 'caches', 'fetch', 'URL', 'Response', 'Request', SOURCE)(
    self,
    caches,
    network,
    URL,
    MockResponse,
    Request,
  )
  return { listeners, caches, entry, entryFor: open, network, self, stores }
}

function fetchEvent(url: string, method = 'GET', mode = 'cors'): FetchEvent {
  return { request: { url, method, mode }, respondWith: vi.fn() }
}

async function drive(listeners: Record<string, (e: unknown) => void>, type: string) {
  let waited: Promise<unknown> = Promise.resolve()
  listeners[type]({ waitUntil: (p: Promise<unknown>) => (waited = p) })
  await waited
}

describe('install', () => {
  test('precaches every file in precache.json under the hash-named cache', async () => {
    const { listeners, caches, entry, network } = loadWorker()
    await drive(listeners, 'install')
    expect(network).toHaveBeenCalledWith('/precache.json', { cache: 'reload' })
    expect(caches.open).toHaveBeenCalledWith(CACHE)
    const [urls] = entry.addAll.mock.calls[0] as unknown as [
      Array<{ url: string; init: { cache: string } }>,
    ]
    expect(urls.map((r) => r.url)).toEqual(MANIFEST.files)
    // `cache: 'reload'` — precaching must read the network, not the HTTP cache
    // the just-superseded build populated.
    expect(urls.map((r) => r.init)).toEqual(MANIFEST.files.map(() => ({ cache: 'reload' })))
  })

  test('a build whose files cannot all be fetched fails to install', async () => {
    const { listeners, entry } = loadWorker()
    entry.addAll.mockRejectedValueOnce(new TypeError('failed to fetch'))
    // The waitUntil promise rejects, so the browser discards this worker rather
    // than activating one with a half-populated cache.
    await expect(drive(listeners, 'install')).rejects.toThrow('failed to fetch')
  })

  test('does not skip waiting on its own — the page decides when to update', async () => {
    const { listeners, self } = loadWorker()
    await drive(listeners, 'install')
    expect(self.skipWaiting).not.toHaveBeenCalled()
  })

  test('the hash-named cache scheme leaves no hardcoded version behind', () => {
    expect(SOURCE).not.toMatch(/agent-console-v\d/)
    expect(SOURCE).not.toContain('servers.json')
  })
})

test('activate deletes every cache but the current one, then claims clients', async () => {
  const { listeners, caches, self } = loadWorker({ existingCaches: ['agent-console-old', CACHE, 'other'] })
  await drive(listeners, 'install')
  await drive(listeners, 'activate')
  expect(caches.delete).toHaveBeenCalledWith('agent-console-old')
  expect(caches.delete).toHaveBeenCalledWith('other')
  expect(caches.delete).not.toHaveBeenCalledWith(CACHE)
  expect(self.clients.claim).toHaveBeenCalled()
})

test('a SKIP_WAITING message activates the waiting worker', () => {
  const { listeners, self } = loadWorker()
  listeners.message({ data: { type: 'SKIP_WAITING' } })
  expect(self.skipWaiting).toHaveBeenCalledTimes(1)
  listeners.message({ data: { type: 'something-else' } })
  expect(self.skipWaiting).toHaveBeenCalledTimes(1)
})

describe('authenticated requests are passed through uncached', () => {
  test.each([
    ['hub identity', 'https://app.example/api/whoami'],
    ['hub chamber list', 'https://app.example/api/chambers'],
    ['hub messages', 'https://app.example/api/chambers/cham-a/messages'],
    ['hub attachment', 'https://app.example/api/chambers/cham-a/files/report.pdf'],
    ['hub SSE stream', 'https://app.example/api/events'],
  ])('%s', async (_name, url) => {
    const { listeners, caches, entry } = loadWorker()
    const e = fetchEvent(url)
    listeners.fetch(e)
    await Promise.resolve()
    expect(e.respondWith).not.toHaveBeenCalled()
    expect(caches.open).not.toHaveBeenCalled()
    expect(caches.match).not.toHaveBeenCalled()
    expect(entry.put).not.toHaveBeenCalled()
  })
})

test('non-GET requests are never intercepted', () => {
  const { listeners } = loadWorker()
  const e = fetchEvent('https://app.example/assets/index-abc.js', 'POST')
  listeners.fetch(e)
  expect(e.respondWith).not.toHaveBeenCalled()
})

describe('/assets/* is cache-first', () => {
  test('a cached asset is served without touching the network', async () => {
    const hit = res(200, 'cached')
    const { listeners, network, caches, entry } = loadWorker({
      cached: { 'https://app.example/assets/index-abc.js': hit },
    })
    await drive(listeners, 'install')
    const e = fetchEvent('https://app.example/assets/index-abc.js')
    listeners.fetch(e)
    expect(await e.respondWith.mock.calls[0][0]).toBe(hit)
    // Read from *this build's* cache by name. The global `caches.match` scans
    // every cache oldest-first, so a stale one left behind by a failed activate
    // would win there.
    expect(caches.open).toHaveBeenCalledWith(CACHE)
    expect(entry.match).toHaveBeenCalled()
    expect(caches.match).not.toHaveBeenCalled()
    expect(network).not.toHaveBeenCalledWith(expect.objectContaining({ url: 'https://app.example/assets/index-abc.js' }))
  })

  test('a miss goes to the network and is cached when ok', async () => {
    const { listeners, entry } = loadWorker()
    await drive(listeners, 'install')
    const e = fetchEvent('https://app.example/assets/new-def.js')
    listeners.fetch(e)
    const out = (await e.respondWith.mock.calls[0][0]) as FakeResponse
    expect(out.ok).toBe(true)
    await vi.waitFor(() => expect(entry.put).toHaveBeenCalled())
  })
})

describe('never caches a response that is not ok', () => {
  test.each([404, 503])('a %s is returned but not stored', async (status) => {
    const { listeners, entry } = loadWorker({ network: async () => res(status) })
    const e = fetchEvent('https://app.example/assets/gone-123.js')
    listeners.fetch(e)
    const out = (await e.respondWith.mock.calls[0][0]) as FakeResponse
    expect(out.status).toBe(status)
    await Promise.resolve()
    expect(entry.put).not.toHaveBeenCalled()
  })
})

describe('a waiting build does not strand the running one', () => {
  // v2 is installed and waiting by design, so its cache exists and /precache.json
  // already advertises h2 — but the page still running v1 asks for v1's chunks.
  // A restarted v1 worker re-derives the name from the live manifest, so a
  // name-scoped read alone would miss its own hashed assets.
  const H1 = 'agent-console-h1'

  test('offline: a hashed asset missing from the current cache is found in the older one', async () => {
    const chunk = res(200, 'lazy chunk')
    const { listeners, caches, entryFor } = loadWorker({
      stores: { [H1]: { 'https://app.example/assets/x.js': chunk }, [CACHE]: {} },
      network: async () => {
        throw new TypeError('offline')
      },
    })
    const e = fetchEvent('https://app.example/assets/x.js')
    listeners.fetch(e)
    // Hashed names are content-addressed: whichever cache holds them, the bytes
    // are right, so a miss falls through to the global lookup.
    expect(await e.respondWith.mock.calls[0][0]).toBe(chunk)
    expect(entryFor(CACHE).match).toHaveBeenCalled()
    expect(caches.match).toHaveBeenCalled()
  })

  test('the shell is taken from the current build when both caches have one', async () => {
    const oldShell = res(200, 'old shell')
    const newShell = res(200, 'new shell')
    const { listeners, caches } = loadWorker({
      stores: { [H1]: { '/index.html': oldShell }, [CACHE]: { '/index.html': newShell } },
      network: async () => {
        throw new TypeError('offline')
      },
    })
    const e = fetchEvent('https://app.example/c/cham-a', 'GET', 'navigate')
    listeners.fetch(e)
    // /index.html is not content-addressed; the global scan is oldest-first, so
    // only a name-scoped read gets the shell that matches the running build.
    expect(await e.respondWith.mock.calls[0][0]).toBe(newShell)
    expect(caches.match).not.toHaveBeenCalled()
  })
})

test('a failing cache write is swallowed, not left as an unhandled rejection', async () => {
  const { listeners, entry } = loadWorker()
  entry.put.mockRejectedValueOnce(new Error('QuotaExceededError'))
  const e = fetchEvent('https://app.example/icons/icon-192.png')
  listeners.fetch(e)
  // The response was already handed to the page; the write is fire-and-forget,
  // so its failure must terminate quietly (vitest fails the run otherwise).
  expect((await e.respondWith.mock.calls[0][0]).ok).toBe(true)
  await vi.waitFor(() => expect(entry.put).toHaveBeenCalled())
})

describe('navigations are network-first', () => {
  test('online: the network answer wins', async () => {
    const fresh = res(200, 'fresh')
    const { listeners } = loadWorker({ network: async () => fresh })
    const e = fetchEvent('https://app.example/c/cham-a', 'GET', 'navigate')
    listeners.fetch(e)
    expect(await e.respondWith.mock.calls[0][0]).toBe(fresh)
  })

  test('offline: falls back to the cached app shell', async () => {
    const shell = res(200, 'shell')
    const { listeners, caches, entry } = loadWorker({
      network: async () => {
        throw new TypeError('offline')
      },
      cached: { '/index.html': shell },
    })
    const e = fetchEvent('https://app.example/c/cham-a', 'GET', 'navigate')
    listeners.fetch(e)
    expect(await e.respondWith.mock.calls[0][0]).toBe(shell)
    expect(entry.match).toHaveBeenCalledWith('/index.html')
    expect(caches.match).not.toHaveBeenCalled()
  })

  test('offline before the manifest was ever read: the shell still comes from cache', async () => {
    const shell = res(200, 'shell')
    const offline = async () => {
      throw new TypeError('offline')
    }
    const { listeners, caches, network } = loadWorker({
      network: offline,
      precache: offline,
      cached: { '/index.html': shell },
    })
    // No cache name is knowable, so the read degrades to the global lookup
    // instead of throwing — a cold start with no network still gets the app.
    const first = fetchEvent('https://app.example/', 'GET', 'navigate')
    listeners.fetch(first)
    await first.respondWith.mock.calls[0][0]
    const e = fetchEvent('https://app.example/c/cham-a', 'GET', 'navigate')
    listeners.fetch(e)
    expect(await e.respondWith.mock.calls[0][0]).toBe(shell)
    expect(caches.match).toHaveBeenCalledWith('/index.html')
    // The failure is not memoized: once it settles the next request retries the
    // manifest, so the worker recovers its cache name as soon as the network is
    // back. (Requests that overlap a still-pending lookup share it.)
    expect(network.mock.calls.filter(([u]) => u === '/precache.json')).toHaveLength(2)
  })
})

test('other same-origin GETs are network-first with cache fallback', async () => {
  const stale = res(200, 'stale')
  const { listeners } = loadWorker({
    network: async () => {
      throw new TypeError('offline')
    },
    cached: { 'https://app.example/icons/icon-192.png': stale },
  })
  const e = fetchEvent('https://app.example/icons/icon-192.png')
  listeners.fetch(e)
  expect(await e.respondWith.mock.calls[0][0]).toBe(stale)
})

describe('background call push notifications', () => {
  test('push event shows an interactive call notification with Answer/Decline actions', async () => {
    const { listeners, self } = loadWorker()
    const waitUntil = vi.fn()
    listeners.push({
      data: {
        json: () => ({
          type: 'call_ring',
          chamber_id: 'cham-a',
          chamber_name: 'Fugu',
          request_id: 'req-1',
          subject: 'Schema trade-off',
          brief: 'Pick A or B',
          urgency: 'urgent',
        }),
      },
      waitUntil,
    })
    await waitUntil.mock.calls[0][0]
    expect(self.registration.showNotification).toHaveBeenCalledWith(
      'Urgent call · Fugu',
      expect.objectContaining({
        body: 'Schema trade-off — Pick A or B',
        tag: 'cryo-call-req-1',
        requireInteraction: true,
        actions: [
          { action: 'answer', title: 'Answer' },
          { action: 'decline', title: 'Decline' },
        ],
      }),
    )
  })

  test('push event builds a #/chamber/ URL that viewFromHash parses cleanly', async () => {
    const { listeners, self } = loadWorker()
    const waitUntil = vi.fn()
    listeners.push({
      data: {
        json: () => ({
          type: 'call_ring',
          chamber_id: 'fugu-dev',
          chamber_name: 'Fugu',
          request_id: 'req-hash-1',
          subject: 'Check route',
          urgency: 'normal',
        }),
      },
      waitUntil,
    })
    await waitUntil.mock.calls[0][0]
    const [, options] = self.registration.showNotification.mock.calls[0] as unknown as [
      string,
      { data: { url: string } },
    ]
    expect(options.data.url).toBe('/#/chamber/fugu-dev')
    const parsed = viewFromHash(new URL(options.data.url, 'https://app.example').hash)
    expect(parsed).toEqual({ name: 'conversation', chamberId: 'fugu-dev' })
  })

  test('notificationclick focuses an open console client and posts CRYO_CALL_ACTION, or persists + opens on cold start', async () => {
    const { listeners, self } = loadWorker()
    const focus = vi.fn(async () => {})
    const postMessage = vi.fn()
    const nonConsoleFocus = vi.fn(async () => {})
    const nonConsolePost = vi.fn()
    self.clients.matchAll.mockResolvedValueOnce([
      { url: 'https://app.example/docs', focus: nonConsoleFocus, postMessage: nonConsolePost },
      { url: 'https://app.example/', focus, postMessage },
    ])
    const close = vi.fn()
    const waitUntil = vi.fn()
    listeners.notificationclick({
      action: 'answer',
      notification: {
        close,
        data: { chamberId: 'cham-a', requestId: 'req-1', url: '/#/chamber/cham-a' },
      },
      waitUntil,
    })
    await waitUntil.mock.calls[0][0]
    expect(close).toHaveBeenCalled()
    expect(nonConsoleFocus).not.toHaveBeenCalled()
    expect(nonConsolePost).not.toHaveBeenCalled()
    expect(postMessage).toHaveBeenCalledWith({
      type: 'CRYO_CALL_ACTION',
      action: 'answer',
      chamberId: 'cham-a',
      requestId: 'req-1',
    })
    expect(focus).toHaveBeenCalled()

    // When only non-console tabs (or no tabs) are open, persist the action for
    // cold-start handoff and open the console route.
    self.clients.matchAll.mockResolvedValueOnce([
      { url: 'https://app.example/docs', focus: nonConsoleFocus, postMessage: nonConsolePost },
    ])
    const waitUntil2 = vi.fn()
    listeners.notificationclick({
      action: 'answer',
      notification: {
        close: vi.fn(),
        data: { chamberId: 'cham-a', requestId: 'req-cold-1', url: '/#/chamber/cham-a' },
      },
      waitUntil: waitUntil2,
    })
    await waitUntil2.mock.calls[0][0]
    expect(self.clients.openWindow).toHaveBeenCalledWith('/#/chamber/cham-a')

    // Draining returns the stored action once, and clears it so a second drain is a no-op.
    const sourcePost = vi.fn()
    const waitDrain1 = vi.fn()
    listeners.message({
      data: { type: 'CRYO_DRAIN_PENDING_ACTIONS' },
      source: { postMessage: sourcePost },
      waitUntil: waitDrain1,
    })
    await waitDrain1.mock.calls[0][0]
    expect(sourcePost).toHaveBeenCalledWith(
      expect.objectContaining({
        type: 'CRYO_CALL_ACTION',
        action: 'answer',
        chamberId: 'cham-a',
        requestId: 'req-cold-1',
      }),
    )

    const sourcePost2 = vi.fn()
    const waitDrain2 = vi.fn()
    listeners.message({
      data: { type: 'CRYO_DRAIN_PENDING_ACTIONS' },
      source: { postMessage: sourcePost2 },
      waitUntil: waitDrain2,
    })
    await waitDrain2.mock.calls[0][0]
    expect(sourcePost2).not.toHaveBeenCalled()
  })

  test('CRYO_CLOSE_CALL_NOTIFICATIONS closes matching call notifications only', async () => {
    const { listeners, self } = loadWorker()
    const closeMatch = vi.fn()
    const closeOtherCall = vi.fn()
    const closeNonCall = vi.fn()
    self.registration.getNotifications.mockResolvedValueOnce([
      { tag: 'cryo-call-req-1', data: { requestId: 'req-1' }, close: closeMatch },
      { tag: 'cryo-call-req-2', data: { requestId: 'req-2' }, close: closeOtherCall },
      { tag: 'other-notif', data: {}, close: closeNonCall },
    ])
    const waitUntil = vi.fn()
    listeners.message({
      data: { type: 'CRYO_CLOSE_CALL_NOTIFICATIONS', requestId: 'req-1' },
      waitUntil,
    })
    await waitUntil.mock.calls[0][0]
    expect(closeMatch).toHaveBeenCalledTimes(1)
    expect(closeOtherCall).not.toHaveBeenCalled()
    expect(closeNonCall).not.toHaveBeenCalled()

    // Empty requestId closes all call notifications (e.g. on logout) but leaves unrelated ones.
    self.registration.getNotifications.mockResolvedValueOnce([
      { tag: 'cryo-call-req-2', data: { requestId: 'req-2' }, close: closeOtherCall },
      { tag: 'other-notif', data: {}, close: closeNonCall },
    ])
    const waitAll = vi.fn()
    listeners.message({
      data: { type: 'CRYO_CLOSE_CALL_NOTIFICATIONS', requestId: '' },
      waitUntil: waitAll,
    })
    await waitAll.mock.calls[0][0]
    expect(closeOtherCall).toHaveBeenCalledTimes(1)
    expect(closeNonCall).not.toHaveBeenCalled()
  })
})
