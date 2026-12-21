import type { ChamberMessage, IncomingCall, MissedCallSummary } from '../api/types'
import { splitChamberKey } from '../lib/hubKeys'

export const RESOLVED_CALL_TTL_MS = 15 * 60 * 1000

export function callHubId(call: Pick<IncomingCall, 'chamberId'>): string {
  return splitChamberKey(call.chamberId).hubId
}

export function scopedCallKey(hubId: string, requestId: string): string {
  return `${hubId}::${requestId}`
}

export function sortIncomingCalls(list: IncomingCall[]): IncomingCall[] {
  return [...list].sort((a, b) => {
    if (a.urgency !== b.urgency) return a.urgency === 'urgent' ? -1 : 1
    return (a.createdAt || '').localeCompare(b.createdAt || '') || a.requestId.localeCompare(b.requestId)
  })
}

export function pruneResolvedCallIds(
  map: Record<string, number>,
  now = Date.now(),
): Record<string, number> {
  const next: Record<string, number> = {}
  for (const [k, ts] of Object.entries(map)) {
    if (now - ts < RESOLVED_CALL_TTL_MS) next[k] = ts
  }
  return next
}

export function statusFromClaimReason(
  reason?: string,
): 'claimed' | 'completed' | 'declined' | 'missed' | null {
  switch (reason) {
    case 'answered':
    case 'claimed':
      return 'claimed'
    case 'completed':
      return 'completed'
    case 'declined':
      return 'declined'
    case 'expired':
    case 'missed':
      return 'missed'
    default:
      return null
  }
}

export function patchCallRequestStatus(
  messagesByChamber: Record<string, ChamberMessage[]>,
  requestId: string,
  status: 'ringing' | 'claimed' | 'completed' | 'declined' | 'missed',
  chamberId?: string,
): Record<string, ChamberMessage[]> {
  if (!requestId) return messagesByChamber
  const targets = chamberId
    ? messagesByChamber[chamberId]
      ? [chamberId]
      : []
    : Object.keys(messagesByChamber)
  let updated: Record<string, ChamberMessage[]> | null = null
  for (const cid of targets) {
    const list = messagesByChamber[cid]
    if (!list) continue
    let changed = false
    const nextList = list.map((m) => {
      if (m.callRequest?.request_id !== requestId) return m
      if (m.callRequest.status === status) return m
      changed = true
      return { ...m, callRequest: { ...m.callRequest, status } }
    })
    if (changed) {
      if (!updated) updated = { ...messagesByChamber }
      updated[cid] = nextList
    }
  }
  return updated ?? messagesByChamber
}

export function sameMissedCall(
  a: MissedCallSummary | null | undefined,
  b: MissedCallSummary | null | undefined,
): boolean {
  if (!a && !b) return true
  if (!a || !b) return false
  return (
    a.requestId === b.requestId &&
    a.subject === b.subject &&
    a.urgency === b.urgency &&
    a.createdAt === b.createdAt
  )
}

export function reconcileCallRequestStatuses(
  chamberId: string,
  list: ChamberMessage[],
  known: Record<string, 'claimed' | 'completed' | 'declined' | 'missed'>,
): ChamberMessage[] {
  const hubId = splitChamberKey(chamberId).hubId
  let changed = false
  const next = list.map((m) => {
    const cr = m.callRequest
    if (!cr?.request_id) return m
    const override = known[scopedCallKey(hubId, cr.request_id)]
    if (!override) return m
    // Never let a stale history fetch revert a terminal status back to ringing/claimed.
    if (cr.status === 'ringing' || (cr.status === 'claimed' && override !== 'claimed')) {
      changed = true
      return { ...m, callRequest: { ...cr, status: override } }
    }
    return m
  })
  return changed ? next : list
}
