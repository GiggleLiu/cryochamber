import { describe, it, expect, afterEach, vi } from 'vitest'
import { TauriHubsBackend, makeTauriRuntime, probeHub } from './tauriRuntime'
import type { HubAccount } from '../store/hubs'

afterEach(() => {
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  delete (window as any).__TAURI__
})

function hub(url: string, trust: HubAccount['trust']): HubAccount {
  return {
    id: `id-${url}`,
    url,
    label: 'hub',
    token: 'deadbeef',
    name: 'human',
    role: 'owner',
    trust,
  }
}

/** A fake store plugin: records every call so a test can assert both what was
 * written and in which order it reached the store. */
function fakeStore(initial?: unknown) {
  let credentials: string | null = null
  const invoke = vi.fn(async (cmd: string, args?: { value: string }) => {
    if (cmd === "load_credentials") return credentials
    if (cmd === "save_credentials") { credentials = args!.value; return }
  })
  const calls: string[] = []
  const values = new Map<string, unknown>()
  if (initial !== undefined) values.set('hubs', initial)
  const store = {
    get: vi.fn(async (key: string) => {
      calls.push(`get:${key}`)
      return values.get(key) ?? null
    }),
    set: vi.fn(async (key: string, value: unknown) => {
      calls.push(`set:${key}`)
      values.set(key, value)
    }),
    save: vi.fn(async () => {
      calls.push('save')
    }),
  }
  const load = vi.fn(async (file: string) => {
    calls.push(`load:${file}`)
    return store
  })
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  ;(window as any).__TAURI__ = {
    core: { invoke },
    http: { fetch: vi.fn(async () => new Response('{}')) },
    store: { load },
  }
  return { calls, values, store, load, invoke, credentials: () => credentials }
}

describe('TauriHubsBackend', () => {
  it('loads hubs from the hubs.json store', async () => {
    const f = fakeStore([
      { url: 'https://a.example', token: 't1', label: 'A', name: 'me', role: 'owner', trust: { kind: 'https' } },
    ])
    const hubs = await new TauriHubsBackend().load()
    expect(f.load).toHaveBeenCalledWith('hubs.json')
    expect(f.store.get).toHaveBeenCalledWith('hubs')
    expect(hubs).toHaveLength(1)
    expect(hubs[0].url).toBe('https://a.example')
  })

  it('migrates legacy tokens only after a verified protected write', async () => {
    const account = hub('https://a.example', { kind: 'https' })
    const f = fakeStore([account])
    const backend = new TauriHubsBackend()
    const loaded = await backend.load()
    expect(loaded[0].token).toBe('deadbeef')
    expect(JSON.stringify(f.values.get('hubs'))).not.toContain('deadbeef')
    expect(f.credentials()).toContain('deadbeef')
    await expect(backend.load()).resolves.toEqual(loaded)
  })

  it('preserves plaintext migration input when protected storage fails', async () => {
    const account = hub('https://a.example', { kind: 'https' })
    const f = fakeStore([account])
    f.invoke.mockRejectedValueOnce(new Error('Keychain locked'))
    await expect(new TauriHubsBackend().load()).rejects.toThrow('Keychain locked')
    expect(f.values.get('hubs')).toEqual([account])
    expect(f.store.set).not.toHaveBeenCalled()
  })

  it('does not delete old credentials if the metadata save fails', async () => {
    const f = fakeStore()
    const backend = new TauriHubsBackend()
    const account = hub('https://a.example', { kind: 'https' })
    await backend.save([account])
    f.store.save.mockRejectedValueOnce(new Error('disk full'))
    await expect(backend.save([])).rejects.toThrow('disk full')
    expect(f.credentials()).toContain('deadbeef')
  })

  it('returns an empty list when nothing is stored yet', async () => {
    fakeStore()
    await expect(new TauriHubsBackend().load()).resolves.toEqual([])
  })

  it('drops malformed stored entries', async () => {
    fakeStore([{ url: 'https://a.example' }, 'nonsense'])
    await expect(new TauriHubsBackend().load()).resolves.toEqual([])
  })

  it('round-trips accounts through set + save', async () => {
    const f = fakeStore()
    const backend = new TauriHubsBackend()
    const account = hub('https://a.example', { kind: 'https' })
    await backend.save([account])
    const { token: _token, ...metadata } = account
    expect(f.store.set).toHaveBeenCalledWith('hubs', [metadata])
    expect(f.store.save).toHaveBeenCalledOnce()
    expect(f.calls).toEqual(['load:hubs.json', 'set:hubs', 'save'])
    await expect(backend.load()).resolves.toHaveLength(1)
    // One handle for the life of the backend: a second would race the first
    // handle's in-memory copy of the file.
    expect(f.load).toHaveBeenCalledOnce()
  })

  it('retries the store load after a failed one instead of caching the failure', async () => {
    const f = fakeStore([
      { url: 'https://a.example', token: 't1', label: 'A', name: 'me', role: 'owner', trust: { kind: 'https' } },
    ])
    f.load.mockRejectedValueOnce(new Error('store permission denied'))
    const backend = new TauriHubsBackend()
    await expect(backend.load()).rejects.toThrow('store permission denied')
    // A cached rejection would fail every later call for the process lifetime.
    await expect(backend.load()).resolves.toHaveLength(1)
    await expect(backend.save([hub('https://b.example', { kind: 'https' })])).resolves.toBeUndefined()
  })

  it('awaits the store save before resolving', async () => {
    const f = fakeStore()
    let flushed = false
    f.store.save.mockImplementation(async () => {
      await Promise.resolve()
      flushed = true
    })
    await new TauriHubsBackend().save([hub('https://a.example', { kind: 'https' })])
    expect(flushed).toBe(true)
  })

  it('serializes writes so two rapid saves land in call order', async () => {
    const f = fakeStore()
    let release: () => void = () => {}
    const gate = new Promise<void>((resolve) => {
      release = resolve
    })
    let first = true
    f.store.set.mockImplementation(async (key: string, value: unknown) => {
      if (first) {
        first = false
        f.calls.push(`set:${key}:first`)
        await gate
        return
      }
      f.calls.push(`set:${key}:second`)
      f.values.set(key, value)
    })

    const backend = new TauriHubsBackend()
    const a = backend.save([hub('https://a.example', { kind: 'https' })])
    const b = backend.save([hub('https://b.example', { kind: 'https' })])

    // The second write must not have touched the store while the first is
    // still in flight — that is what serialization means here.
    await Promise.resolve()
    await Promise.resolve()
    expect(f.calls).not.toContain('set:hubs:second')

    release()
    await Promise.all([a, b])
    expect(f.calls).toEqual([
      'load:hubs.json',
      'set:hubs:first',
      'save',
      'set:hubs:second',
      'save',
    ])
    expect((f.values.get('hubs') as HubAccount[])[0].url).toBe('https://b.example')
  })

  it('keeps the queue running after a failed write', async () => {
    const f = fakeStore()
    f.store.set.mockRejectedValueOnce(new Error('disk full'))
    const backend = new TauriHubsBackend()
    await expect(backend.save([hub('https://a.example', { kind: 'https' })])).rejects.toThrow(
      'disk full',
    )
    await expect(backend.save([hub('https://b.example', { kind: 'https' })])).resolves.toBeUndefined()
  })
})

describe('makeTauriRuntime', () => {
  it('uses the store-backed backend', () => {
    fakeStore()
    expect(makeTauriRuntime().backend).toBeInstanceOf(TauriHubsBackend)
  })

  it('routes https and plain-http hubs through the plugin fetch', async () => {
    const f = fakeStore()
    const rt = makeTauriRuntime()
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    const pluginFetch = (window as any).__TAURI__.http.fetch
    await rt.transportFor(hub('https://a.example', { kind: 'https' }))('https://a.example/api/whoami')
    await rt.transportFor(hub('http://b.example', { kind: 'plain-http' }))('http://b.example/api/whoami')
    expect(pluginFetch).toHaveBeenCalledTimes(2)
    expect(f.load).not.toHaveBeenCalled()
  })

  it('routes unpinned /api/events through native_sse instead of plugin fetch', async () => {
    fakeStore()
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    const t = (window as any).__TAURI__
    t.core.Channel = class {
      onmessage: ((msg: unknown) => void) | undefined
    }
    t.core.invoke.mockImplementation((cmd: string, args: { onEvent?: { onmessage?: (m: unknown) => void } }) => {
      if (cmd === 'native_sse') {
        args.onEvent?.onmessage?.({ status: 200 })
        args.onEvent?.onmessage?.({ done: true })
      }
      return Promise.resolve()
    })
    const rt = makeTauriRuntime()
    const res = await rt.transportFor(hub('https://a.example', { kind: 'https' }))(
      'https://a.example/api/events',
      { headers: { Authorization: 'Bearer deadbeef' } },
    )
    expect(res.status).toBe(200)
    expect(t.core.invoke).toHaveBeenCalledWith(
      'native_sse',
      expect.objectContaining({ url: 'https://a.example/api/events' }),
    )
    expect(t.http.fetch).not.toHaveBeenCalled()
  })

  it('routes a pinned hub through the pinned transport, not the plugin fetch', async () => {
    const f = fakeStore()
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    const t = (window as any).__TAURI__
    t.core.Channel = class {
      onmessage: ((msg: unknown) => void) | undefined
    }
    t.core.invoke.mockResolvedValueOnce({ status: 200, headers: [], body_b64: '' })
    const rt = makeTauriRuntime()
    const pinned = hub('https://c.example', { kind: 'pinned', sha256: 'a'.repeat(64) })
    // Building the transport must not reach the shell: `bootApp` builds one
    // per hub before anything is fetched, and a throw here would take the
    // whole boot down with it.
    const transport = rt.transportFor(pinned)
    expect(t.http.fetch).not.toHaveBeenCalled()

    await transport('https://c.example/api/whoami')
    expect(t.core.invoke).toHaveBeenCalledWith('pinned_fetch', {
      req: expect.objectContaining({
        url: 'https://c.example/api/whoami',
        method: 'GET',
        sha256: 'a'.repeat(64),
      }),
    })
    // The certificate the user pinned is the whole point; the plugin fetch,
    // which trusts the system store, must never see this hub.
    expect(t.http.fetch).not.toHaveBeenCalled()
    expect(f.load).not.toHaveBeenCalled()
  })
})

describe('probeHub', () => {
  it('asks the shell to look at one hub certificate', async () => {
    const f = fakeStore()
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    const invoke = (window as any).__TAURI__.core.invoke
    invoke.mockResolvedValueOnce({ https_valid: false, fingerprint: 'ab'.repeat(32) })
    await expect(probeHub('https://a.example')).resolves.toEqual({
      https_valid: false,
      fingerprint: 'ab'.repeat(32),
    })
    expect(invoke).toHaveBeenCalledWith('probe_hub', { url: 'https://a.example' })
    // Looking at a certificate has nothing to do with the stored hub list.
    expect(f.load).not.toHaveBeenCalled()
  })
})
