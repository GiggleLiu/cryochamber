import { describe, it, expect } from 'vitest'
import { HubRouter } from './hubRouter'
import { HubClient } from './hubClient'
import { makeHubAccount } from '../store/hubs'
import { chamberKey } from '../lib/hubKeys'

function fakeHub(url: string, chambers: string[]) {
  const hub = makeHubAccount({ url, token: `tok-${url}`, trust: { kind: 'https' } })
  const calls: string[] = []
  const fetchFn = (async (input: RequestInfo | URL) => {
    const u = String(input)
    calls.push(u)
    if (u.endsWith('/api/chambers')) {
      return new Response(JSON.stringify(chambers.map((id) => ({ id, name: id }))), { status: 200 })
    }
    if (/\/messages$/.test(u)) {
      return new Response(
        JSON.stringify([{ id: 'inbox/1.md', direction: 'inbox', from: 'agent', body: 'hi', timestamp: '2026-08-26T10:00:00' }]),
        { status: 200 },
      )
    }
    return new Response(JSON.stringify({}), { status: 200 })
  }) as typeof fetch
  const client = new HubClient({ token: hub.token, baseUrl: hub.url, fetch: fetchFn })
  return { hub, client, calls }
}

describe('HubRouter', () => {
  it('lists chambers per hub with composite ids', async () => {
    const a = fakeHub('http://a.local:1', ['alpha'])
    const router = new HubRouter([{ hub: a.hub, client: a.client }])
    const chambers = await router.listChambersFor(a.hub.id)
    expect(chambers.map((c) => c.id)).toEqual([chamberKey(a.hub.id, 'alpha')])
  })

  it('stamps each row with its hub, which is what the store filters a refresh on', async () => {
    const a = fakeHub('http://a.local:1', ['alpha'])
    const router = new HubRouter([{ hub: a.hub, client: a.client }])
    expect((await router.listChambersFor(a.hub.id)).map((c) => c.hubId)).toEqual([a.hub.id])
  })

  it('routes per-chamber calls to the owning hub and remaps message keys', async () => {
    const a = fakeHub('http://a.local:1', ['alpha'])
    const b = fakeHub('http://b.local:2', ['beta'])
    const router = new HubRouter([
      { hub: a.hub, client: a.client },
      { hub: b.hub, client: b.client },
    ])
    const msgs = await router.getMessages(chamberKey(b.hub.id, 'beta'))
    expect(msgs[0].chamberId).toBe(chamberKey(b.hub.id, 'beta'))
    expect(b.calls.some((u) => u.includes('/api/chambers/beta/messages'))).toBe(true)
    expect(a.calls.every((u) => !u.includes('/messages'))).toBe(true)
  })

  it('rejects calls for an unknown hub', async () => {
    const a = fakeHub('http://a.local:1', [])
    const router = new HubRouter([{ hub: a.hub, client: a.client }])
    await expect(router.getMessages('ffffffff:ghost')).rejects.toThrow('Unknown hub')
  })

  // A Promise-declared method must *reject*, never throw synchronously: the
  // outbox calls `client.sendMessage(...).then(ok, err)`, so a synchronous
  // throw would skip `err`, strand the queued item and escape the handler.
  it('rejects rather than throws for an unknown hub on every routed method', async () => {
    const a = fakeHub('http://a.local:1', [])
    const router = new HubRouter([{ hub: a.hub, client: a.client }])
    await expect(router.lifecycle('ffffffff:ghost', 'start')).rejects.toThrow('Unknown hub')
    let seen: unknown = null
    await router.sendMessage('ffffffff:ghost', 'hi').then(
      () => {},
      (e) => {
        seen = e
      },
    )
    expect(String(seen)).toContain('Unknown hub')
  })

  it('remaps SSE message payloads to composite keys', () => {
    const a = fakeHub('http://a.local:1', ['alpha'])
    const router = new HubRouter([{ hub: a.hub, client: a.client }])
    const m = router.toEventMessageFor(a.hub.id, {
      chamber_id: 'alpha', id: 'inbox/2.md', direction: 'inbox', from: 'agent',
      body: 'x', timestamp: '2026-08-26T10:01:00',
    })
    expect(m?.chamberId).toBe(chamberKey(a.hub.id, 'alpha'))
  })

  it('forwards visitor feedback calls to the owning hub', async () => {
    const sample = {
      id: 'fb-0001',
      author: 'guest',
      text: 'Nice plot',
      source: 'text',
      status: 'open',
      created: '2026-12-21T10:00:00',
    }
    const hub = makeHubAccount({ url: 'http://fb.local:1', token: 'tok', trust: { kind: 'https' } })
    const calls: string[] = []
    const fetchFn = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const u = String(input)
      calls.push(`${init?.method ?? 'GET'} ${u}`)
      if (u.endsWith('/feedback') && !init?.method) {
        return new Response(JSON.stringify([sample]), { status: 200 })
      }
      if (u.endsWith('/feedback') && init?.method === 'POST') {
        return new Response(JSON.stringify({ ok: true, item: sample }), { status: 201 })
      }
      if (u.endsWith('/promote')) {
        return new Response(
          JSON.stringify({ ok: true, item: { ...sample, status: 'promoted', promoted_todo_id: 2 }, todo_id: 2, at: '2026-12-21T11:00', via_daemon: false }),
          { status: 200 },
        )
      }
      return new Response(JSON.stringify({ ok: true, item: { ...sample, status: 'dismissed' } }), { status: 200 })
    }) as typeof fetch
    const client = new HubClient({ token: hub.token, baseUrl: hub.url, fetch: fetchFn })
    const router = new HubRouter([{ hub, client }])
    const key = chamberKey(hub.id, 'alpha')
    expect(await router.chamberFeedback(key)).toEqual([sample])
    expect(await router.submitFeedback(key, 'Nice plot')).toEqual(sample)
    expect((await router.promoteFeedback(key, 'fb-0001')).todo_id).toBe(2)
    expect((await router.dismissFeedback(key, 'fb-0001')).status).toBe('dismissed')
    expect(calls).toEqual([
      'GET http://fb.local:1/api/chambers/alpha/feedback',
      'POST http://fb.local:1/api/chambers/alpha/feedback',
      'POST http://fb.local:1/api/chambers/alpha/feedback/fb-0001/promote',
      'POST http://fb.local:1/api/chambers/alpha/feedback/fb-0001/dismiss',
    ])
  })
})
