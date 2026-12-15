import { renderHook } from '@testing-library/react'
import { waitFor } from '@testing-library/react'
import {
  useEventLoop,
  sleep,
  foregroundReconnectMs,
  DESKTOP_FOREGROUND_RECONNECT_MS,
  MOBILE_FOREGROUND_RECONNECT_MS,
  SILENT_RECONNECT_GRACE_MS,
} from './useEventLoop'
import { useAppStore, resetAppStore } from '../store/appStore'
import { HubClient } from '../api/hubClient'
import { makeHubAccount, MemoryHubsBackend } from '../store/hubs'
import { chamberKey } from '../lib/hubKeys'
import type { Credentials } from '../api/types'

const creds: Credentials = { token: 'tok', name: 'Alice', role: 'owner' }

/** A live SSE response: chunks are delivered, then the stream stays open the
 * way a real connection does (closing it would make the loop re-register). */
function liveStream(chunks: string[]): Response {
  const stream = new ReadableStream({
    start(controller) {
      for (const c of chunks) controller.enqueue(new TextEncoder().encode(c))
    },
  })
  return new Response(stream, { status: 200 })
}

beforeEach(() => {
  resetAppStore()
  useAppStore.setState({ creds })
})

afterEach(() => vi.unstubAllGlobals())

test('lists chambers and applies SSE message events under the hub id', async () => {
  const payload = JSON.stringify({
    id: 'outbox/1.md', chamber_id: 'cham-a', direction: 'outbox', from: 'agent', subject: '',
    body: 'done', timestamp: '2026-08-15T10:00:00', is_question: false,
  })
  const fetchMock = vi.fn(async (url: string) =>
    String(url).includes('/api/events')
      ? liveStream([`event: message\ndata: ${payload}\n\n`])
      : new Response(JSON.stringify([{ id: 'cham-a', name: 'alpha' }]), { status: 200 }),
  )
  vi.stubGlobal('fetch', fetchMock)
  useAppStore.setState({ client: new HubClient({ token: creds.token }) })
  const { unmount } = renderHook(() => useEventLoop())
  await waitFor(() => expect(useAppStore.getState().chambers).toHaveLength(1))
  expect(useAppStore.getState().chambers[0].id).toBe('cham-a')
  await waitFor(() =>
    expect(useAppStore.getState().messagesByChamber['cham-a']?.[0]?.body).toBe('done'),
  )
  expect(useAppStore.getState().messagesByChamber['cham-a'][0].id).toBe('outbox/1.md')
  expect(useAppStore.getState().connection).toBe('live')
  // The token rides in the header, never in the events URL.
  const eventsCall = fetchMock.mock.calls.find(([u]) => String(u).includes('/api/events'))!
  expect(String(eventsCall[0])).toBe('/api/events')
  unmount()
})

test('a message for a chamber outside our scope is dropped', async () => {
  const payload = JSON.stringify({
    id: 'outbox/1.md', chamber_id: 'cham-zzz', direction: 'outbox', from: 'agent', subject: '',
    body: 'not ours', timestamp: '2026-08-15T10:00:00', is_question: false,
  })
  const fetchMock = vi.fn(async (url: string) =>
    String(url).includes('/api/events')
      ? liveStream([`event: message\ndata: ${payload}\n\n`])
      : new Response(JSON.stringify([{ id: 'cham-a', name: 'alpha' }]), { status: 200 }),
  )
  vi.stubGlobal('fetch', fetchMock)
  useAppStore.setState({ client: new HubClient({ token: creds.token }) })
  const { unmount } = renderHook(() => useEventLoop())
  await waitFor(() => expect(useAppStore.getState().connection).toBe('live'))
  await new Promise((r) => setTimeout(r, 20))
  expect(useAppStore.getState().messagesByChamber).toEqual({})
  unmount()
})

test('a status event refreshes chamber liveness into the store', async () => {
  let indexReads = 0
  const fetchMock = vi.fn(async (url: string) => {
    if (String(url).includes('/api/events')) {
      return liveStream(['event: status\ndata: {"chamber_id":"cham-a"}\n\n'])
    }
    indexReads += 1
    // Awake at register; asleep by the time the status event lands.
    return new Response(
      JSON.stringify([
        { id: 'cham-a', name: 'alpha', running: true, agent_running: indexReads === 1, next_wake_display: 'in 2 h' },
      ]),
      { status: 200 },
    )
  })
  vi.stubGlobal('fetch', fetchMock)
  useAppStore.setState({ client: new HubClient({ token: creds.token }) })
  const { unmount } = renderHook(() => useEventLoop())
  // The banner would otherwise keep claiming the agent is awake until the next
  // register, which can be minutes away.
  await waitFor(() => expect(useAppStore.getState().chambers[0]?.agentRunning).toBe(false))
  expect(useAppStore.getState().chambers[0]).toMatchObject({
    name: 'alpha',
    nextWakeDisplay: 'in 2 h',
  })
  expect(indexReads).toBeGreaterThan(1)
  unmount()
})

test('a failed status refresh is swallowed and leaves the loop running', async () => {
  const fetchMock = vi.fn(async (url: string) => {
    if (String(url).includes('/api/events')) {
      return liveStream(['event: status\ndata: {"chamber_id":"cham-a"}\n\n'])
    }
    // Register succeeds once; the status refresh behind it fails.
    return fetchMock.mock.calls.filter(([u]) => !String(u).includes('/api/events')).length > 1
      ? new Response('', { status: 500 })
      : new Response(JSON.stringify([{ id: 'cham-a', name: 'alpha', running: true, agent_running: true }]), { status: 200 })
  })
  vi.stubGlobal('fetch', fetchMock)
  useAppStore.setState({ client: new HubClient({ token: creds.token }) })
  const { unmount } = renderHook(() => useEventLoop())
  await waitFor(() => expect(useAppStore.getState().chambers[0]?.agentRunning).toBe(true))
  // The stale value survives, and the connection is not torn down.
  await new Promise((resolve) => setTimeout(resolve, 20))
  expect(useAppStore.getState().chambers[0].agentRunning).toBe(true)
  expect(useAppStore.getState().creds).not.toBeNull()
  unmount()
})

test('a 401 on the status refresh reaches the client\'s logout hook', async () => {
  // The refresh can be the first authenticated call after a revocation —
  // swallowing it like a transient failure would leave a signed-in UI
  // behind a dead token.
  const onAuthFailure = vi.fn()
  const fetchMock = vi.fn(async (url: string) => {
    if (String(url).includes('/api/events')) {
      return liveStream(['event: status\ndata: {"chamber_id":"cham-a"}\n\n'])
    }
    return fetchMock.mock.calls.filter(([u]) => !String(u).includes('/api/events')).length > 1
      ? new Response('', { status: 401 })
      : new Response(JSON.stringify([{ id: 'cham-a', name: 'alpha', running: true, agent_running: true }]), { status: 200 })
  })
  vi.stubGlobal('fetch', fetchMock)
  useAppStore.setState({ client: new HubClient({ token: creds.token, onAuthFailure }) })
  const { unmount } = renderHook(() => useEventLoop())
  await waitFor(() => expect(onAuthFailure).toHaveBeenCalledTimes(1))
  unmount()
})

test('a 401 on the chamber index stops the loop instead of retrying a dead token', async () => {
  const onAuthFailure = vi.fn()
  const fetchMock = vi.fn(async () => new Response('', { status: 401 }))
  vi.stubGlobal('fetch', fetchMock)
  useAppStore.setState({ client: new HubClient({ token: creds.token, onAuthFailure }) })
  const { unmount } = renderHook(() => useEventLoop())
  await waitFor(() => expect(onAuthFailure).toHaveBeenCalledTimes(1))
  const attempts = fetchMock.mock.calls.length
  await new Promise((r) => setTimeout(r, 50))
  expect(fetchMock.mock.calls.length).toBe(attempts)
  unmount()
})

test('a 401 on the event stream ends the loop; signing out is the client\'s job', async () => {
  // The loop must not own logout — it stops, and the hook the client already
  // ran is what clears the session. A loop that retried would hammer a dead
  // token; a loop that logged out would double up with the client.
  const onAuthFailure = vi.fn()
  const logout = vi.spyOn(useAppStore.getState(), 'logout')
  let streams = 0
  const fetchMock = vi.fn(async (url: string) => {
    if (String(url).includes('/api/events')) {
      streams += 1
      return new Response('', { status: 401 })
    }
    return new Response(JSON.stringify([{ id: 'cham-a', name: 'alpha' }]), { status: 200 })
  })
  vi.stubGlobal('fetch', fetchMock)
  useAppStore.setState({ client: new HubClient({ token: creds.token, onAuthFailure }) })
  const { unmount } = renderHook(() => useEventLoop())
  await waitFor(() => expect(onAuthFailure).toHaveBeenCalledTimes(1))
  await new Promise((r) => setTimeout(r, 50))
  expect(streams).toBe(1)
  expect(logout).not.toHaveBeenCalled()
  logout.mockRestore()
  unmount()
})

test.each(['index', 'resync'])(
  "a %s event re-reads the index so a changed chamber scope is picked up",
  async (event) => {
    let reads = 0
    const fetchMock = vi.fn(async (url: string) => {
      if (String(url).includes('/api/events')) {
        // First connection nudges us to re-read; the second stays open.
        return reads === 1 ? liveStream([`event: ${event}\ndata: changed\n\n`]) : liveStream([])
      }
      reads += 1
      return new Response(JSON.stringify([{ id: 'cham-a', name: 'alpha' }]), { status: 200 })
    })
    vi.stubGlobal('fetch', fetchMock)
    useAppStore.setState({ client: new HubClient({ token: creds.token }) })
    const { unmount } = renderHook(() => useEventLoop())
    await waitFor(() => expect(reads).toBe(2))
    // Re-registering resets the loaded set, which is what makes an open
    // conversation refetch its history.
    expect(useAppStore.getState().loadedChambers).toEqual([])
    unmount()
  },
)

test('a hub that keeps asking for a re-read cannot tight-loop the client', async () => {
  vi.useFakeTimers()
  try {
    let reads = 0
    const fetchMock = vi.fn(async (url: string) => {
      // The first three connections immediately ask for a re-read; the fourth
      // stays open. Without a floor the loop would burn through all of them in
      // one microtask drain, which is exactly the spin being guarded against.
      if (String(url).includes('/api/events')) {
        return reads <= 3 ? liveStream(['event: resync\ndata: changed\n\n']) : liveStream([])
      }
      reads += 1
      return new Response(JSON.stringify([{ id: 'cham-a', name: 'alpha' }]), { status: 200 })
    })
    vi.stubGlobal('fetch', fetchMock)
    useAppStore.setState({ client: new HubClient({ token: creds.token }) })
    const { unmount } = renderHook(() => useEventLoop())

    // Drain everything that does not need the clock: one registration, one
    // resync, and then the loop parks on the floor.
    await vi.advanceTimersByTimeAsync(0)
    expect(reads).toBe(1)
    await vi.advanceTimersByTimeAsync(499)
    expect(reads).toBe(1)
    await vi.advanceTimersByTimeAsync(1)
    expect(reads).toBe(2)
    await vi.advanceTimersByTimeAsync(500)
    expect(reads).toBe(3)
    unmount()
  } finally {
    vi.useRealTimers()
  }
})

test('an immediately-closed stream backs off instead of spinning', async () => {
  let reads = 0
  const fetchMock = vi.fn(async (url: string) => {
    if (String(url).includes('/api/events')) {
      const stream = new ReadableStream({ start: (c) => c.close() })
      return new Response(stream, { status: 200 })
    }
    reads += 1
    return new Response(JSON.stringify([{ id: 'cham-a', name: 'alpha' }]), { status: 200 })
  })
  vi.stubGlobal('fetch', fetchMock)
  useAppStore.setState({ client: new HubClient({ token: creds.token }) })
  const { unmount } = renderHook(() => useEventLoop())
  await waitFor(() => expect(reads).toBe(1))
  // Well inside the 1s backoff: a spinning loop would have re-registered many
  // times by now.
  await new Promise((resolve) => setTimeout(resolve, 50))
  expect(reads).toBe(1)
  unmount()
})

test('the reconnect gap is reported, not hidden behind a live banner', async () => {
  const fetchMock = vi.fn(async (url: string) => {
    if (String(url).includes('/api/events')) {
      return new Response(new ReadableStream({ start: (c) => c.close() }), { status: 200 })
    }
    return new Response(JSON.stringify([{ id: 'cham-a', name: 'alpha' }]), { status: 200 })
  })
  vi.stubGlobal('fetch', fetchMock)
  useAppStore.setState({ client: new HubClient({ token: creds.token }) })
  const { unmount } = renderHook(() => useEventLoop())
  // A clean EOF used to sleep with the connection still marked 'live', so the
  // user saw no reconnecting banner during the gap.
  await waitFor(() => expect(useAppStore.getState().connection).toBe('offline'))
  unmount()
})

test('repeated SSE failures grow the wait instead of retrying at one second', async () => {
  vi.useFakeTimers()
  try {
    // Backoff sleeps only: the 10s SSE health timer is not one of them.
    const sleeps: number[] = []
    const realTimeout = globalThis.setTimeout
    vi.spyOn(globalThis, 'setTimeout').mockImplementation(((fn: () => void, ms?: number) => {
      if (ms !== undefined && ms >= 1000 && ms < 10_000) sleeps.push(ms)
      return realTimeout(fn, ms)
    }) as typeof setTimeout)

    const fetchMock = vi.fn(async (url: string) => {
      // Every stream dies the instant it opens: the connection never proves
      // healthy, so the backoff must keep widening.
      if (String(url).includes('/api/events')) {
        return new Response(new ReadableStream({ start: (c) => c.close() }), { status: 200 })
      }
      return new Response(JSON.stringify([{ id: 'cham-a', name: 'alpha' }]), { status: 200 })
    })
    vi.stubGlobal('fetch', fetchMock)
    useAppStore.setState({ client: new HubClient({ token: creds.token }) })
    const { unmount } = renderHook(() => useEventLoop())

    for (const expected of [1000, 2000, 4000]) {
      await vi.waitFor(() => expect(sleeps.at(-1)).toBe(expected))
      await vi.advanceTimersByTimeAsync(expected)
    }
    expect(sleeps.slice(0, 3)).toEqual([1000, 2000, 4000])
    unmount()
  } finally {
    vi.restoreAllMocks()
    vi.useRealTimers()
  }
})

test('a stream that delivers an event resets the wait to its floor', async () => {
  vi.useFakeTimers()
  try {
    const sleeps: number[] = []
    const realTimeout = globalThis.setTimeout
    vi.spyOn(globalThis, 'setTimeout').mockImplementation(((fn: () => void, ms?: number) => {
      if (ms !== undefined && ms >= 1000 && ms < 10_000) sleeps.push(ms)
      return realTimeout(fn, ms)
    }) as typeof setTimeout)

    const payload = JSON.stringify({
      chamber_id: 'cham-a', from: 'agent', subject: '', body: 'done',
      timestamp: '2026-08-15T10:00:00', is_question: false,
    })
    let opens = 0
    const fetchMock = vi.fn(async (url: string) => {
      if (String(url).includes('/api/events')) {
        opens += 1
        // First two die empty (backoff climbs), the third delivers.
        const body =
          opens >= 3
            ? new ReadableStream({
                start(c) {
                  c.enqueue(new TextEncoder().encode(`event: message\ndata: ${payload}\n\n`))
                  c.close()
                },
              })
            : new ReadableStream({ start: (c) => c.close() })
        return new Response(body, { status: 200 })
      }
      return new Response(JSON.stringify([{ id: 'cham-a', name: 'alpha' }]), { status: 200 })
    })
    vi.stubGlobal('fetch', fetchMock)
    useAppStore.setState({ client: new HubClient({ token: creds.token }) })
    const { unmount } = renderHook(() => useEventLoop())

    for (const expected of [1000, 2000]) {
      await vi.waitFor(() => expect(sleeps.at(-1)).toBe(expected))
      await vi.advanceTimersByTimeAsync(expected)
    }
    // The third connection actually carried a message, which is the proof the
    // reset waits for.
    await vi.waitFor(() => expect(sleeps.length).toBe(3))
    expect(sleeps[2]).toBe(1000)
    unmount()
  } finally {
    vi.restoreAllMocks()
    vi.useRealTimers()
  }
})

test('status and log events reach a per-chamber subscriber', async () => {
  const { subscribeChamberEvents, resetChamberEvents } = await import('../store/chamberEvents')
  resetChamberEvents()
  const heard: unknown[] = []
  subscribeChamberEvents('cham-a', (ev) => heard.push(ev))
  const fetchMock = vi.fn(async (url: string) =>
    String(url).includes('/api/events')
      ? liveStream([
          'event: status\ndata: {"chamber_id":"cham-a"}\n\n',
          'event: log\ndata: {"chamber_id":"cham-a","line":"session 5 started"}\n\n',
        ])
      : new Response(JSON.stringify([{ id: 'cham-a', name: 'alpha' }]), { status: 200 }),
  )
  vi.stubGlobal('fetch', fetchMock)
  useAppStore.setState({ client: new HubClient({ token: creds.token }) })
  const { unmount } = renderHook(() => useEventLoop())
  await waitFor(() => expect(heard).toHaveLength(2))
  expect(heard[0]).toEqual({ type: 'status', chamberId: 'cham-a' })
  expect(heard[1]).toEqual({ type: 'log', chamberId: 'cham-a', line: 'session 5 started' })
  unmount()
})

test('a malformed log payload is skipped without killing the stream', async () => {
  const { subscribeChamberEvents, resetChamberEvents } = await import('../store/chamberEvents')
  resetChamberEvents()
  const heard: unknown[] = []
  subscribeChamberEvents('cham-a', (ev) => heard.push(ev))
  const fetchMock = vi.fn(async (url: string) =>
    String(url).includes('/api/events')
      ? liveStream([
          'event: log\ndata: not json\n\n',
          'event: log\ndata: {"chamber_id":"cham-a","line":"ok"}\n\n',
        ])
      : new Response(JSON.stringify([{ id: 'cham-a', name: 'alpha' }]), { status: 200 }),
  )
  vi.stubGlobal('fetch', fetchMock)
  useAppStore.setState({ client: new HubClient({ token: creds.token }) })
  const { unmount } = renderHook(() => useEventLoop())
  await waitFor(() => expect(heard).toHaveLength(1))
  expect(heard[0]).toEqual({ type: 'log', chamberId: 'cham-a', line: 'ok' })
  unmount()
})

describe('sleep', () => {
  afterEach(() => vi.useRealTimers())

  test('resolves after its delay', async () => {
    vi.useFakeTimers()
    let done = false
    void sleep(500).then(() => { done = true })
    await vi.advanceTimersByTimeAsync(499)
    expect(done).toBe(false)
    await vi.advanceTimersByTimeAsync(1)
    expect(done).toBe(true)
  })

  test('resolves early when the page becomes visible', async () => {
    vi.useFakeTimers()
    let done = false
    void sleep(30_000).then(() => { done = true })
    await vi.advanceTimersByTimeAsync(100)
    expect(done).toBe(false)
    // jsdom's visibilityState is 'visible'; the transition event is what we
    // listen for.
    document.dispatchEvent(new Event('visibilitychange'))
    await vi.advanceTimersByTimeAsync(0)
    expect(done).toBe(true)
  })

  test('ignores a transition to hidden', async () => {
    vi.useFakeTimers()
    const original = Object.getOwnPropertyDescriptor(Document.prototype, 'visibilityState')
    Object.defineProperty(document, 'visibilityState', { value: 'hidden', configurable: true })
    try {
      let done = false
      void sleep(30_000).then(() => { done = true })
      document.dispatchEvent(new Event('visibilitychange'))
      await vi.advanceTimersByTimeAsync(0)
      expect(done).toBe(false)
    } finally {
      delete (document as { visibilityState?: string }).visibilityState
      if (original) Object.defineProperty(Document.prototype, 'visibilityState', original)
    }
  })

  test('resolves at once when the signal is already aborted', async () => {
    // A signal that aborted before the call never fires an 'abort' event, so
    // a listener-only sleep would sit out the whole backoff after teardown.
    vi.useFakeTimers()
    const ac = new AbortController()
    ac.abort()
    let done = false
    void sleep(30_000, ac.signal).then(() => { done = true })
    await vi.advanceTimersByTimeAsync(0)
    expect(done).toBe(true)
  })

  test('resolves when the signal aborts', async () => {
    vi.useFakeTimers()
    const ac = new AbortController()
    let done = false
    void sleep(30_000, ac.signal).then(() => { done = true })
    ac.abort()
    await vi.advanceTimersByTimeAsync(0)
    expect(done).toBe(true)
  })
})

test('a stalled stream reconnects immediately, without a backoff sleep', async () => {
  vi.useFakeTimers()
  try {
    const sleeps: number[] = []
    const realTimeout = globalThis.setTimeout
    vi.spyOn(globalThis, 'setTimeout').mockImplementation(((fn: () => void, ms?: number) => {
      if (ms !== undefined && ms >= 1000 && ms < 10_000) sleeps.push(ms)
      return realTimeout(fn, ms)
    }) as typeof setTimeout)

    let registers = 0
    const fetchMock = vi.fn(async (url: string, init?: RequestInit) => {
      if (String(url).includes('/api/events')) {
        // One keepalive, then a connection that neither speaks nor closes.
        const body = new ReadableStream({
          start(c) {
            c.enqueue(new TextEncoder().encode(': keepalive\n'))
            init?.signal?.addEventListener('abort', () =>
              c.error(new DOMException('The operation was aborted.', 'AbortError')),
            )
          },
        })
        return new Response(body, { status: 200 })
      }
      registers += 1
      return new Response(JSON.stringify([{ id: 'cham-a', name: 'alpha' }]), { status: 200 })
    })
    vi.stubGlobal('fetch', fetchMock)
    useAppStore.setState({ client: new HubClient({ token: creds.token }) })
    const { unmount } = renderHook(() => useEventLoop())
    await vi.waitFor(() => expect(registers).toBe(1))
    // 30 s of silence trips the watchdog; the loop must be back on
    // register() right away, not after a 1 s (or longer) backoff.
    await vi.advanceTimersByTimeAsync(30_001)
    await vi.waitFor(() => expect(registers).toBe(2), { timeout: 500, interval: 10 })
    expect(sleeps).toEqual([])
    unmount()
  } finally {
    vi.restoreAllMocks()
    vi.useRealTimers()
  }
})

test('runs one loop per hub, and a dead hub does not stop the live one', async () => {
  const payload = JSON.stringify({
    id: 'outbox/1.md', chamber_id: 'cham-a', direction: 'outbox', from: 'agent', subject: '',
    body: 'from A', timestamp: '2026-08-15T10:00:00', is_question: false,
  })
  const aFetch = (async (url: RequestInfo | URL) =>
    String(url).includes('/api/events')
      ? liveStream([`event: message\ndata: ${payload}\n\n`])
      : new Response(JSON.stringify([{ id: 'cham-a', name: 'alpha' }]), { status: 200 })
  ) as typeof fetch
  // Hub B is unreachable: every call fails the way a refused connection does.
  const bFetch = (async () => {
    throw new TypeError('Failed to fetch')
  }) as typeof fetch
  const a = makeHubAccount({ url: 'http://a.local:1', token: 'ta', trust: { kind: 'plain-http' } })
  const b = makeHubAccount({ url: 'http://b.local:2', token: 'tb', trust: { kind: 'plain-http' } })
  useAppStore
    .getState()
    .initApp(
      [a, b],
      new MemoryHubsBackend(),
      (h) => new HubClient({ token: h.token, baseUrl: h.url, fetch: h.id === a.id ? aFetch : bFetch }),
    )
  const { unmount } = renderHook(() => useEventLoop())

  await waitFor(() => expect(useAppStore.getState().connectionByHub[b.id]).toBe('offline'))
  // B being down says nothing about A: its index read, its stream and its
  // messages all land, under keys that name the hub they came from.
  await waitFor(() =>
    expect(useAppStore.getState().chambers.map((c) => c.id)).toEqual([chamberKey(a.id, 'cham-a')]),
  )
  expect(useAppStore.getState().chambers[0].hubId).toBe(a.id)
  await waitFor(() =>
    expect(useAppStore.getState().messagesByChamber[chamberKey(a.id, 'cham-a')]?.[0]?.body).toBe(
      'from A',
    ),
  )
  expect(useAppStore.getState().connectionByHub[a.id]).toBe('live')
  // The chrome is as connected as the app's best hub.
  expect(useAppStore.getState().connection).toBe('live')
  unmount()
})

test('a status event on one hub carries that hub in the key its sheet listens on', async () => {
  const { subscribeChamberEvents, resetChamberEvents } = await import('../store/chamberEvents')
  resetChamberEvents()
  const a = makeHubAccount({ url: 'http://a.local:1', token: 'ta', trust: { kind: 'plain-http' } })
  const heard: unknown[] = []
  subscribeChamberEvents(chamberKey(a.id, 'cham-a'), (ev) => heard.push(ev))
  const aFetch = (async (url: RequestInfo | URL) =>
    String(url).includes('/api/events')
      ? liveStream([
          'event: status\ndata: {"chamber_id":"cham-a"}\n\n',
          'event: log\ndata: {"chamber_id":"cham-a","line":"session 5 started"}\n\n',
        ])
      : new Response(JSON.stringify([{ id: 'cham-a', name: 'alpha' }]), { status: 200 })
  ) as typeof fetch
  useAppStore
    .getState()
    .initApp(
      [a],
      new MemoryHubsBackend(),
      (h) => new HubClient({ token: h.token, baseUrl: h.url, fetch: aFetch }),
    )
  const { unmount } = renderHook(() => useEventLoop())
  await waitFor(() => expect(heard).toHaveLength(2))
  expect(heard[0]).toEqual({ type: 'status', chamberId: chamberKey(a.id, 'cham-a') })
  expect(heard[1]).toEqual({
    type: 'log', chamberId: chamberKey(a.id, 'cham-a'), line: 'session 5 started',
  })
  unmount()
})

test('browser mode still runs the single anonymous-hub loop', async () => {
  const fetchMock = vi.fn(async (url: string) =>
    String(url).includes('/api/events')
      ? liveStream([])
      : new Response(JSON.stringify([{ id: 'cham-a', name: 'alpha' }]), { status: 200 }),
  )
  vi.stubGlobal('fetch', fetchMock)
  useAppStore.setState({ client: new HubClient({ token: creds.token }) })
  const { unmount } = renderHook(() => useEventLoop())
  await waitFor(() => expect(useAppStore.getState().connection).toBe('live'))
  // One hub, the anonymous one — so keys stay raw and no other hub is tracked.
  expect(useAppStore.getState().connectionByHub).toEqual({ '': 'live' })
  expect(useAppStore.getState().chambers.map((c) => c.id)).toEqual(['cham-a'])
  await new Promise((r) => setTimeout(r, 20))
  expect(fetchMock.mock.calls.filter(([u]) => String(u).includes('/api/events'))).toHaveLength(1)
  unmount()
})

test('coming back to the foreground cuts the reconnect wait short', async () => {
  vi.useFakeTimers()
  try {
    let registers = 0
    const fetchMock = vi.fn(async (url: string) => {
      if (String(url).includes('/api/events')) {
        // Every stream closes at once, so the loop is always in its backoff.
        return new Response(new ReadableStream({ start: (c) => c.close() }), { status: 200 })
      }
      registers += 1
      return new Response(JSON.stringify([{ id: 'cham-a', name: 'alpha' }]), { status: 200 })
    })
    vi.stubGlobal('fetch', fetchMock)
    useAppStore.setState({ client: new HubClient({ token: creds.token }) })
    const { unmount } = renderHook(() => useEventLoop())
    await vi.waitFor(() => expect(useAppStore.getState().connection).toBe('offline'))
    expect(registers).toBe(1)
    document.dispatchEvent(new Event('visibilitychange'))
    // waitFor advances fake time by `interval` per check: 500 ms in total is
    // well inside the 1 s backoff, so only the visibility cut can get us here.
    await vi.waitFor(() => expect(registers).toBe(2), { timeout: 500, interval: 10 })
    unmount()
  } finally {
    vi.useRealTimers()
  }
})

test('call_ring sets incomingCall and call_claimed clears it', async () => {
  let push!: (chunk: string) => void
  const stream = new ReadableStream({
    start(controller) {
      push = (chunk) => controller.enqueue(new TextEncoder().encode(chunk))
    },
  })
  const fetchMock = vi.fn(async (url: string) =>
    String(url).includes('/api/events')
      ? new Response(stream, { status: 200 })
      : new Response(JSON.stringify([{ id: 'cham-a', name: 'alpha' }]), { status: 200 }),
  )
  vi.stubGlobal('fetch', fetchMock)
  useAppStore.setState({ client: new HubClient({ token: creds.token }) })
  const { unmount } = renderHook(() => useEventLoop())
  await waitFor(() => expect(useAppStore.getState().connection).toBe('live'))

  const ringPayload = JSON.stringify({
    chamber_id: 'cham-a',
    chamber_name: 'alpha',
    request_id: 'req-sse-1',
    subject: 'Decision needed',
    brief: 'Quick sync on schema',
    files: ['src/db.rs'],
    urgency: 'urgent',
    created_at: '2026-06-01T10:00:00',
    expires_at: '2026-06-01T10:01:30',
  })
  push(`event: call_ring\ndata: ${ringPayload}\n\n`)
  await waitFor(() => expect(useAppStore.getState().incomingCall?.requestId).toBe('req-sse-1'))
  expect(useAppStore.getState().incomingCall?.subject).toBe('Decision needed')

  push(`event: call_claimed\ndata: ${JSON.stringify({ chamber_id: 'cham-a', request_id: 'req-sse-1', reason: 'answered' })}\n\n`)
  await waitFor(() => expect(useAppStore.getState().incomingCall).toBeNull())
  unmount()
})

test('burst of status SSE events coalesces into at most one trailing chambers fetch', async () => {
  let push!: (chunk: string) => void
  const stream = new ReadableStream({
    start(controller) {
      push = (chunk) => controller.enqueue(new TextEncoder().encode(chunk))
    },
  })
  let chambersCalls = 0
  let releaseSecond!: () => void
  const secondGate = new Promise<void>((resolve) => {
    releaseSecond = resolve
  })
  const fetchMock = vi.fn(async (url: string) => {
    if (String(url).includes('/api/events')) return new Response(stream, { status: 200 })
    chambersCalls += 1
    if (chambersCalls === 2) {
      await secondGate
    }
    return new Response(
      JSON.stringify([{ id: 'cham-a', name: 'alpha', running: true, agent_running: chambersCalls >= 3 }]),
      { status: 200 },
    )
  })
  vi.stubGlobal('fetch', fetchMock)
  useAppStore.setState({ client: new HubClient({ token: creds.token }) })
  const { unmount } = renderHook(() => useEventLoop())
  await waitFor(() => expect(useAppStore.getState().connection).toBe('live'))
  expect(chambersCalls).toBe(1)

  // Fire 5 status events rapidly while the first status refresh is in flight.
  for (let i = 0; i < 5; i += 1) {
    push('event: status\ndata: {"chamber_id":"cham-a"}\n\n')
  }
  await waitFor(() => expect(chambersCalls).toBe(2))
  // Still only 1 in-flight refresh despite 5 SSE events.
  await new Promise((r) => setTimeout(r, 20))
  expect(chambersCalls).toBe(2)

  releaseSecond()
  // Exactly one trailing follow-up runs to pick up the newest status.
  await waitFor(() => expect(useAppStore.getState().chambers[0]?.agentRunning).toBe(true))
  expect(chambersCalls).toBe(3)
  unmount()
})

test('a delayed status refresh from a prior SSE stream cannot overwrite a newer index registration', async () => {
  let pushFirst!: (chunk: string) => void
  const firstStream = new ReadableStream({
    start(controller) {
      pushFirst = (chunk) => controller.enqueue(new TextEncoder().encode(chunk))
    },
  })
  const secondStream = new ReadableStream({
    start() {
      /* stays open */
    },
  })
  let eventStreams = 0
  let chambersCalls = 0
  let releaseStaleStatus!: () => void
  const staleGate = new Promise<void>((resolve) => {
    releaseStaleStatus = resolve
  })
  const fetchMock = vi.fn(async (url: string) => {
    if (String(url).includes('/api/events')) {
      eventStreams += 1
      return new Response(eventStreams === 1 ? firstStream : secondStream, { status: 200 })
    }
    chambersCalls += 1
    if (chambersCalls === 1) {
      return new Response(JSON.stringify([{ id: 'cham-a', name: 'alpha', running: false }]), { status: 200 })
    }
    if (chambersCalls === 2) {
      // Delayed status refresh from stream #1 carrying stale `running: false`.
      await staleGate
      return new Response(JSON.stringify([{ id: 'cham-a', name: 'alpha', running: false }]), { status: 200 })
    }
    // Fresh index registration after `index` event carrying `running: true`.
    return new Response(JSON.stringify([{ id: 'cham-a', name: 'alpha', running: true }]), { status: 200 })
  })
  vi.stubGlobal('fetch', fetchMock)
  useAppStore.setState({ client: new HubClient({ token: creds.token }) })
  const { unmount } = renderHook(() => useEventLoop())
  await waitFor(() => expect(eventStreams).toBe(1))

  // Trigger a status refresh and immediately an `index` reregister.
  pushFirst('event: status\ndata: {"chamber_id":"cham-a"}\n\nevent: index\ndata: changed\n\n')
  await waitFor(() => expect(useAppStore.getState().chambers[0]?.running).toBe(true), { timeout: 2000 })
  expect(eventStreams).toBe(2)

  // Now resolve the stale status fetch from stream #1; it must be ignored.
  releaseStaleStatus()
  await new Promise((r) => setTimeout(r, 30))
  expect(useAppStore.getState().chambers[0]?.running).toBe(true)
  unmount()
})

test('history fetched before SSE opens is invalidated once /api/events subscribes', async () => {
  let openSse!: (res: Response) => void
  const fetchMock = vi.fn(async (url: string) => {
    if (String(url).includes('/api/events')) {
      return new Promise<Response>((resolve) => {
        openSse = resolve
      })
    }
    return new Response(JSON.stringify([{ id: 'cham-a', name: 'alpha' }]), { status: 200 })
  })
  vi.stubGlobal('fetch', fetchMock)
  useAppStore.setState({ client: new HubClient({ token: creds.token }) })
  const { unmount } = renderHook(() => useEventLoop())
  await waitFor(() => expect(useAppStore.getState().chambers).toHaveLength(1))
  // SSE has not responded 200 yet: the chamber index is live, while sseReady
  // stays false so a pre-SSE fetch renders without entering the 0-RTT cache.
  expect(useAppStore.getState().connection).toBe('live')
  expect(useAppStore.getState().sseReadyByHub['']).toBe(false)
  const epochBeforeOpen = useAppStore.getState().hubEpochByHub[''] ?? 0
  useAppStore.getState().setMessages('cham-a', [
    {
      id: 'outbox/1.md',
      chamberId: 'cham-a',
      direction: 'outbox',
      sender: 'agent',
      subject: '',
      body: 'pre-sse',
      timestamp: '2026-08-15T10:00:00',
      session: 1,
      isQuestion: false,
    },
  ])
  expect(useAppStore.getState().loadedChambers).toEqual([])

  // Once /api/events returns 200 (after server subscribe), sseReady flips true
  // and hubEpoch advances so an open view reconciles any gap messages.
  openSse(liveStream([]))
  await waitFor(() => expect(useAppStore.getState().sseReadyByHub['']).toBe(true))
  expect(useAppStore.getState().hubEpochByHub['']).toBeGreaterThan(epochBeforeOpen)
  unmount()
})

test('a delayed ringing-call reconciliation from a replaced stream cannot suppress a new call', async () => {
  let pushFirst!: (chunk: string) => void
  let pushSecond!: (chunk: string) => void
  const firstStream = new ReadableStream({
    start(controller) {
      pushFirst = (chunk) => controller.enqueue(new TextEncoder().encode(chunk))
    },
  })
  const secondStream = new ReadableStream({
    start(controller) {
      pushSecond = (chunk) => controller.enqueue(new TextEncoder().encode(chunk))
    },
  })
  let eventStreams = 0
  const ringingResolvers: Array<(res: Response) => void> = []
  const fetchMock = vi.fn(async (url: string) => {
    if (String(url).includes('/api/events')) {
      eventStreams += 1
      return new Response(eventStreams === 1 ? firstStream : secondStream, { status: 200 })
    }
    if (String(url).includes('/api/calls/ringing')) {
      return new Promise<Response>((resolve) => {
        ringingResolvers.push(resolve)
      })
    }
    return new Response(JSON.stringify([{ id: 'cham-a', name: 'alpha' }]), { status: 200 })
  })
  vi.stubGlobal('fetch', fetchMock)
  // Seed a prior locally ringing call so stream #1 starts `/api/calls/ringing`.
  useAppStore.setState({
    client: new HubClient({ token: creds.token }),
    incomingCalls: [
      {
        requestId: 'req-old',
        chamberId: 'cham-a',
        chamberName: 'alpha',
        subject: 'Old',
        brief: 'old',
        files: [],
        urgency: 'normal',
        createdAt: '2026-08-15T10:00:00',
        expiresAt: '2099-01-01T00:00:00Z',
        expiresAtMs: Date.now() + 60_000,
      },
    ],
  })
  const { unmount } = renderHook(() => useEventLoop())
  await waitFor(() => expect(eventStreams).toBe(1))
  await waitFor(() => expect(ringingResolvers.length).toBe(1))

  // Stream #1 asks to reregister; stream #2 opens and receives a new live ring.
  pushFirst('event: index\ndata: changed\n\n')
  await waitFor(() => expect(eventStreams).toBe(2), { timeout: 2000 })
  const newCallPayload = JSON.stringify({
    request_id: 'req-new',
    chamber_id: 'cham-a',
    chamber_name: 'alpha',
    subject: 'Fresh',
    brief: 'fresh call',
    files: [],
    urgency: 'urgent',
    created_at: '2026-08-15T10:01:00',
    expires_at: '2099-01-01T00:00:00Z',
    expires_at_ms: Date.now() + 60_000,
  })
  pushSecond(`event: call_ring\ndata: ${newCallPayload}\n\n`)
  await waitFor(() =>
    expect(useAppStore.getState().incomingCalls.some((c) => c.requestId === 'req-new')).toBe(true),
  )

  // Now stream #1's delayed empty `/api/calls/ringing` specifically resolves;
  // it must NOT clear req-new (or req-old from stream #2).
  ringingResolvers[0](new Response(JSON.stringify({ calls: [] }), { status: 200 }))
  await new Promise((r) => setTimeout(r, 30))
  expect(useAppStore.getState().incomingCalls.some((c) => c.requestId === 'req-new')).toBe(true)
  expect(useAppStore.getState().resolvedCallIds['::req-new']).toBeUndefined()
  unmount()
})

describe('silent foreground reconnect on macOS / desktop vs mobile', () => {
  const originalVisDesc = Object.getOwnPropertyDescriptor(Document.prototype, 'visibilityState')
  const originalUaDesc = Object.getOwnPropertyDescriptor(Navigator.prototype, 'userAgent')
  const originalPlatformDesc = Object.getOwnPropertyDescriptor(Navigator.prototype, 'platform')
  const originalTouchDesc = Object.getOwnPropertyDescriptor(Navigator.prototype, 'maxTouchPoints')

  function setVisibility(state: 'visible' | 'hidden') {
    Object.defineProperty(document, 'visibilityState', { value: state, configurable: true })
    document.dispatchEvent(new Event('visibilitychange'))
  }

  function setUserAgent(ua: string, opts?: { platform?: string; maxTouchPoints?: number }) {
    Object.defineProperty(navigator, 'userAgent', { value: ua, configurable: true })
    if (opts?.platform !== undefined) {
      Object.defineProperty(navigator, 'platform', { value: opts.platform, configurable: true })
    }
    if (opts?.maxTouchPoints !== undefined) {
      Object.defineProperty(navigator, 'maxTouchPoints', {
        value: opts.maxTouchPoints,
        configurable: true,
      })
    }
  }

  afterEach(() => {
    delete (document as { visibilityState?: string }).visibilityState
    if (originalVisDesc) Object.defineProperty(Document.prototype, 'visibilityState', originalVisDesc)
    delete (navigator as { userAgent?: string }).userAgent
    if (originalUaDesc) Object.defineProperty(Navigator.prototype, 'userAgent', originalUaDesc)
    delete (navigator as { platform?: string }).platform
    if (originalPlatformDesc) Object.defineProperty(Navigator.prototype, 'platform', originalPlatformDesc)
    delete (navigator as { maxTouchPoints?: number }).maxTouchPoints
    if (originalTouchDesc) {
      Object.defineProperty(Navigator.prototype, 'maxTouchPoints', originalTouchDesc)
    }
    vi.restoreAllMocks()
    vi.useRealTimers()
  })

  test('short desktop Space/window switch (< 30 s) keeps SSE open with zero reconnects', async () => {
    setUserAgent('Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15')
    let now = 1_000_000
    vi.spyOn(Date, 'now').mockImplementation(() => now)

    let eventStreams = 0
    const fetchMock = vi.fn(async (url: string, init?: RequestInit) => {
      if (String(url).includes('/api/events')) {
        eventStreams += 1
        const body = new ReadableStream({
          start(c) {
            init?.signal?.addEventListener('abort', () =>
              c.error(new DOMException('The operation was aborted.', 'AbortError')),
            )
          },
        })
        return new Response(body, { status: 200 })
      }
      return new Response(JSON.stringify([{ id: 'cham-a', name: 'alpha' }]), { status: 200 })
    })
    vi.stubGlobal('fetch', fetchMock)
    useAppStore.setState({ client: new HubClient({ token: creds.token }) })
    const { unmount } = renderHook(() => useEventLoop())
    await waitFor(() => expect(useAppStore.getState().sseReadyByHub['']).toBe(true))
    expect(eventStreams).toBe(1)

    // Switch away for 10 s (< DESKTOP_FOREGROUND_RECONNECT_MS = 30 s) and return.
    setVisibility('hidden')
    now += 10_000
    setVisibility('visible')
    await new Promise((r) => setTimeout(r, 30))

    expect(eventStreams).toBe(1)
    expect(useAppStore.getState().connection).toBe('live')
    unmount()
  })

  test('longer desktop return (>= 30 s) refreshes silently even when WebKit throws AbortError', async () => {
    setUserAgent('Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15')
    let now = 2_000_000
    vi.spyOn(Date, 'now').mockImplementation(() => now)

    let eventStreams = 0
    let chambersCalls = 0
    const fetchMock = vi.fn(async (url: string, init?: RequestInit) => {
      if (String(url).includes('/api/events')) {
        eventStreams += 1
        const body = new ReadableStream({
          start(c) {
            // Simulate Safari / macOS WKWebView throwing generic AbortError
            // instead of the custom WakeReconnectSignal AbortSignal.reason.
            init?.signal?.addEventListener('abort', () =>
              c.error(new DOMException('The operation was aborted.', 'AbortError')),
            )
          },
        })
        return new Response(body, { status: 200 })
      }
      chambersCalls += 1
      return new Response(JSON.stringify([{ id: 'cham-a', name: 'alpha' }]), { status: 200 })
    })
    vi.stubGlobal('fetch', fetchMock)
    useAppStore.setState({ client: new HubClient({ token: creds.token }) })
    const { unmount } = renderHook(() => useEventLoop())
    await waitFor(() => expect(useAppStore.getState().sseReadyByHub['']).toBe(true))

    const seenConnections: string[] = []
    const unsub = useAppStore.subscribe((s) => seenConnections.push(s.connection))

    setVisibility('hidden')
    now += DESKTOP_FOREGROUND_RECONNECT_MS + 500
    setVisibility('visible')

    await waitFor(() => expect(eventStreams).toBe(2))
    await waitFor(() => expect(useAppStore.getState().sseReadyByHub['']).toBe(true))
    expect(chambersCalls).toBe(2)
    // Never flashed 'connecting' or 'offline' across the proactive refresh.
    expect(seenConnections.every((c) => c === 'live')).toBe(true)
    unsub()
    unmount()
  })

  test('mobile foreground return (>= 3 s) triggers silent wake refresh promptly', async () => {
    setUserAgent('Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15')
    let now = 3_000_000
    vi.spyOn(Date, 'now').mockImplementation(() => now)

    let eventStreams = 0
    const fetchMock = vi.fn(async (url: string, init?: RequestInit) => {
      if (String(url).includes('/api/events')) {
        eventStreams += 1
        const body = new ReadableStream({
          start(c) {
            init?.signal?.addEventListener('abort', () =>
              c.error(new DOMException('The operation was aborted.', 'AbortError')),
            )
          },
        })
        return new Response(body, { status: 200 })
      }
      return new Response(JSON.stringify([{ id: 'cham-a', name: 'alpha' }]), { status: 200 })
    })
    vi.stubGlobal('fetch', fetchMock)
    useAppStore.setState({ client: new HubClient({ token: creds.token }) })
    const { unmount } = renderHook(() => useEventLoop())
    await waitFor(() => expect(useAppStore.getState().sseReadyByHub['']).toBe(true))

    const seenConnections: string[] = []
    const unsub = useAppStore.subscribe((s) => seenConnections.push(s.connection))

    setVisibility('hidden')
    now += MOBILE_FOREGROUND_RECONNECT_MS + 100
    setVisibility('visible')

    await waitFor(() => expect(eventStreams).toBe(2))
    expect(seenConnections.every((c) => c === 'live')).toBe(true)
    unsub()
    unmount()
  })

  test('a silent wake refresh that stalls past the grace window or fails still shows Reconnecting', async () => {
    vi.useFakeTimers()
    setUserAgent('Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15')
    let now = 4_000_000
    vi.spyOn(Date, 'now').mockImplementation(() => now)

    let chambersCalls = 0
    let rejectSecond!: (err: unknown) => void
    const fetchMock = vi.fn(async (url: string, init?: RequestInit) => {
      if (String(url).includes('/api/events')) {
        const body = new ReadableStream({
          start(c) {
            init?.signal?.addEventListener('abort', () =>
              c.error(new DOMException('The operation was aborted.', 'AbortError')),
            )
          },
        })
        return new Response(body, { status: 200 })
      }
      chambersCalls += 1
      if (chambersCalls === 1) {
        return new Response(JSON.stringify([{ id: 'cham-a', name: 'alpha' }]), { status: 200 })
      }
      return new Promise<Response>((_, reject) => {
        rejectSecond = reject
      })
    })
    vi.stubGlobal('fetch', fetchMock)
    useAppStore.setState({ client: new HubClient({ token: creds.token }) })
    const { unmount } = renderHook(() => useEventLoop())
    await vi.waitFor(() => expect(useAppStore.getState().sseReadyByHub['']).toBe(true))

    setVisibility('hidden')
    now += DESKTOP_FOREGROUND_RECONNECT_MS + 100
    setVisibility('visible')

    await vi.waitFor(() => expect(chambersCalls).toBe(2))
    // Before the grace window expires, connection stays 'live' while SSE is pending.
    expect(useAppStore.getState().connection).toBe('live')
    expect(useAppStore.getState().sseReadyByHub['']).toBe(false)

    // Once the probe stalls past SILENT_RECONNECT_GRACE_MS, surface 'connecting'.
    await vi.advanceTimersByTimeAsync(SILENT_RECONNECT_GRACE_MS + 10)
    expect(useAppStore.getState().connection).toBe('connecting')

    // When the stalled probe fails, transition to 'offline'.
    rejectSecond(new TypeError('Failed to fetch'))
    await vi.waitFor(() => expect(useAppStore.getState().connection).toBe('offline'))
    unmount()
  })

  test('desktop-class iPadOS Safari (MacIntel + maxTouchPoints > 1) uses the mobile 3 s threshold', () => {
    setUserAgent('Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15', {
      platform: 'MacIntel',
      maxTouchPoints: 5,
    })
    expect(foregroundReconnectMs()).toBe(MOBILE_FOREGROUND_RECONNECT_MS)

    setUserAgent('Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15', {
      platform: 'MacIntel',
      maxTouchPoints: 0,
    })
    expect(foregroundReconnectMs()).toBe(DESKTOP_FOREGROUND_RECONNECT_MS)
  })

  test('hidden time accrued while /api/chambers is in flight is preserved when returning to foreground', async () => {
    setUserAgent('Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15')
    let now = 5_000_000
    vi.spyOn(Date, 'now').mockImplementation(() => now)

    let chambersCalls = 0
    let resolveFirstChambers!: (res: Response) => void
    let eventStreams = 0
    const fetchMock = vi.fn(async (url: string, init?: RequestInit) => {
      if (String(url).includes('/api/events')) {
        eventStreams += 1
        const body = new ReadableStream({
          start(c) {
            init?.signal?.addEventListener('abort', () =>
              c.error(new DOMException('The operation was aborted.', 'AbortError')),
            )
          },
        })
        return new Response(body, { status: 200 })
      }
      chambersCalls += 1
      if (chambersCalls === 1) {
        return new Promise<Response>((resolve) => {
          resolveFirstChambers = resolve
        })
      }
      return new Response(JSON.stringify([{ id: 'cham-fresh', name: 'fresh' }]), { status: 200 })
    })
    vi.stubGlobal('fetch', fetchMock)
    useAppStore.setState({ client: new HubClient({ token: creds.token }) })
    const { unmount } = renderHook(() => useEventLoop())
    await waitFor(() => expect(chambersCalls).toBe(1))

    // User backgrounds phone while initial /api/chambers is still in flight;
    // response lands 11 s later, and user returns at 12 s.
    setVisibility('hidden')
    now += 11_000
    resolveFirstChambers(new Response(JSON.stringify([{ id: 'cham-stale', name: 'stale' }]), { status: 200 }))
    await waitFor(() => expect(eventStreams).toBe(1))

    now += 1_000
    setVisibility('visible')
    await waitFor(() => expect(chambersCalls).toBe(2))
    await waitFor(() =>
      expect(useAppStore.getState().chambers.map((c) => c.id)).toEqual(['cham-fresh']),
    )
    unmount()
  })

  test('unmounting while /api/chambers is still pending removes the visibility listener immediately', async () => {
    const addSpy = vi.spyOn(document, 'addEventListener')
    const removeSpy = vi.spyOn(document, 'removeEventListener')
    const fetchMock = vi.fn(() => new Promise<Response>(() => {}))
    vi.stubGlobal('fetch', fetchMock)
    useAppStore.setState({ client: new HubClient({ token: creds.token }) })

    const { unmount } = renderHook(() => useEventLoop())
    const visAdded = addSpy.mock.calls.filter(([type]) => type === 'visibilitychange')
    expect(visAdded.length).toBeGreaterThan(0)

    unmount()
    const visRemoved = removeSpy.mock.calls.filter(([type]) => type === 'visibilitychange')
    for (const [, handler] of visAdded) {
      expect(visRemoved.some(([, removed]) => removed === handler)).toBe(true)
    }
  })
})
