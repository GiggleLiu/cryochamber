import { messageKey, type Chamber, type ChamberMessage } from '../api/types'
import { chamberKey, legacyHubIdFor, splitChamberKey } from '../lib/hubKeys'
import type { CachedState } from './cache'
import type { HubAccount } from './hubs'
import { type AppState, type Connection, type OutboxItem } from './types'

export function byKey(a: ChamberMessage, b: ChamberMessage): number {
  const ka = messageKey(a)
  const kb = messageKey(b)
  return ka < kb ? -1 : ka > kb ? 1 : 0
}

/** Dedupe by id, order by messageKey. */
export function mergeMessages(...lists: ChamberMessage[][]): ChamberMessage[] {
  const byId = new Map<string, ChamberMessage>()
  for (const list of lists) for (const m of list) if (!byId.has(m.id)) byId.set(m.id, m)
  return [...byId.values()].sort(byKey)
}

/** The name that makes a bubble "mine" in this chamber: the hub the chamber
 * lives on names our token, and two hubs can name the same person differently.
 * Browser mode splits to `''`, which no hub ever fills, so the answer is the
 * one `selfName` the session signed in with. */
export function selfNameFor(
  s: Pick<AppState, 'selfName' | 'selfNameByHub'>,
  chamberId: string,
): string {
  return s.selfNameByHub[splitChamberKey(chamberId).hubId] ?? s.selfName
}

/** Unread = messages above this chamber's read watermark from anyone but us.
 * No watermark means the chamber was never opened on this device: only what
 * arrived live since (the cached list) counts, which is what a cold boot showed
 * before too. */
export function unreadCount(
  s: Pick<AppState, 'messagesByChamber' | 'lastReadByChamber' | 'selfName' | 'selfNameByHub'>,
  chamberId: string,
): number {
  const mark = s.lastReadByChamber[chamberId] ?? ''
  const me = selfNameFor(s, chamberId)
  let n = 0
  for (const m of s.messagesByChamber[chamberId] ?? []) {
    if (m.sender !== me && messageKey(m) > mark) n += 1
  }
  return n
}

/** Which hub a row belongs to, and the only place that answer is spelled out:
 * `c.hubId ?? splitChamberKey(c.id).hubId`. A row the router stamped says so
 * itself; a browser row (and every row a pre-multi-hub cache holds) says
 * nothing, and its key carries no hub prefix either — both answer `''`.
 * Anything grouping or filtering chambers by hub must come through here rather
 * than read `hubId` directly, which is what keeps the field safely optional. */
export function hubIdOf(c: Chamber): string {
  return c.hubId ?? splitChamberKey(c.id).hubId
}

/** The app is as connected as its best hub: one live hub still shows live
 * chambers, and only every hub being down is an offline app. */
export function aggregateConnection(byHub: Record<string, Connection>): Connection {
  const values = Object.values(byHub)
  if (values.includes('live')) return 'live'
  if (values.includes('connecting')) return 'connecting'
  return values.length === 0 ? 'connecting' : 'offline'
}

/** Return a shallow copy of `map` with `key` omitted (or `map` unchanged when absent). */
export function withoutKey<T>(map: Record<string, T>, key: string): Record<string, T> {
  if (!(key in map)) return map
  const next = { ...map }
  delete next[key]
  return next
}

/** Drop every entry whose chamber key belongs to `hubId`. */
export function withoutHub<T>(map: Record<string, T>, hubId: string): Record<string, T> {
  return Object.fromEntries(
    Object.entries(map).filter(([key]) => splitChamberKey(key).hubId !== hubId),
  )
}

/** Drop every message, watermark, pagination, and outbox record belonging to `hubId`.
 * Works for both app-mode hub IDs and browser mode (`hubId === ''`). */
export function purgeHubMessages(
  state: Pick<
    AppState,
    | 'messagesByChamber'
    | 'lastReadByChamber'
    | 'outboxByChamber'
    | 'loadedChambers'
    | 'nextPageByChamber'
    | 'loadedOlderChambers'
    | 'verifiedHistoryIdsByChamber'
    | 'liveMsgSeqByChamber'
    | 'unconfirmedSentSeqByChamber'
  >,
  hubId: string,
) {
  const keep = (key: string) => splitChamberKey(key).hubId !== hubId
  return {
    messagesByChamber: withoutHub(state.messagesByChamber, hubId),
    lastReadByChamber: withoutHub(state.lastReadByChamber, hubId),
    outboxByChamber: withoutHub(state.outboxByChamber, hubId),
    loadedChambers: state.loadedChambers.filter(keep),
    nextPageByChamber: withoutHub(state.nextPageByChamber, hubId),
    loadedOlderChambers: state.loadedOlderChambers.filter(keep),
    verifiedHistoryIdsByChamber: withoutHub(state.verifiedHistoryIdsByChamber, hubId),
    liveMsgSeqByChamber: withoutHub(state.liveMsgSeqByChamber, hubId),
    unconfirmedSentSeqByChamber: withoutHub(state.unconfirmedSentSeqByChamber, hubId),
  }
}

/** Keep only the entries whose chamber key belongs to one of `hubIds`. */
export function onlyHubs<T>(
  map: Record<string, T>,
  hubIds: ReadonlySet<string>,
): Record<string, T> {
  return Object.fromEntries(
    Object.entries(map).filter(([key]) => hubIds.has(splitChamberKey(key).hubId)),
  )
}

/** Cache records are keyed by token, so they survive the access-id migration
 * from URL-only to URL+token. Re-scope every embedded chamber key to the id the
 * current account now uses; otherwise the first fresh index cannot replace the
 * legacy rows and they look like chambers from a hub that no longer exists. */
export function scopeCachedState(hubs: HubAccount[], cached: CachedState): CachedState {
  const migratedIds = new Map(hubs.map((hub) => [legacyHubIdFor(hub.url), hub.id]))
  const scoped = (key: string) => {
    const { hubId, chamberId } = splitChamberKey(key)
    const migrated = migratedIds.get(hubId)
    return migrated ? chamberKey(migrated, chamberId) : key
  }
  return {
    chambers: cached.chambers.map((c) => {
      const id = scoped(c.id)
      return { ...c, id, hubId: splitChamberKey(id).hubId }
    }),
    messagesByChamber: Object.fromEntries(
      Object.entries(cached.messagesByChamber).map(([key, messages]) => {
        const id = scoped(key)
        return [id, messages.map((m) => ({ ...m, chamberId: id }))]
      }),
    ),
    lastReadByChamber: Object.fromEntries(
      Object.entries(cached.lastReadByChamber).map(([key, mark]) => [scoped(key), mark]),
    ),
  }
}

/** Shared by failOutbox/retryOutbox: the target state and the reason to carry
 * with it (a retry is a fresh attempt, so it clears the old reason). */
export function setOutboxState(
  chamberId: string,
  clientId: number,
  next: OutboxItem['state'],
  error: string | null,
) {
  return (state: AppState) => ({
    outboxByChamber: {
      ...state.outboxByChamber,
      [chamberId]: (state.outboxByChamber[chamberId] ?? []).map((o) =>
        o.clientId === clientId ? { ...o, state: next, error } : o,
      ),
    },
  })
}

/** Match the hub's `MessageStore::page` cursor ordering (`"{filename}|{mailbox}"`)
 * for pagination boundary checks, while keeping `messageKey` for display sorting. */
export function serverCursorKey(id: string): string {
  const slash = id.indexOf('/')
  if (slash <= 0) return id
  return `${id.slice(slash + 1)}|${id.slice(0, slash)}`
}

/** Retire any `sent` outbox items whose server IDs now appear in `merged`. */
export function retireConfirmedOutbox(
  outboxByChamber: Record<string, OutboxItem[]>,
  chamberId: string,
  merged: ChamberMessage[],
): Record<string, OutboxItem[]> {
  const pending = outboxByChamber[chamberId]
  if (!pending?.length) return outboxByChamber
  const ids = new Set(merged.map((m) => m.id))
  if (!pending.some((o) => o.serverId !== null && ids.has(o.serverId))) {
    return outboxByChamber
  }
  return {
    ...outboxByChamber,
    [chamberId]: pending.filter((o) => o.serverId === null || !ids.has(o.serverId)),
  }
}
