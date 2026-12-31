import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import type { Chamber } from '../api/types'
import { accessStateFor, useAppStore } from '../store/appStore'
import { isAndroidTauri } from '../lib/env'
import {
  discardAndroidShareBatch,
  drainPendingAndroidShares,
  materializeAndroidShareBatch,
  shareBatchWarning,
  type AndroidSharedBatch,
} from '../lib/androidShare'
import { dedupeChambers } from '../views/ProjectsView'
import type { UiMessage } from '../lib/i18n'

export interface PendingShareDelivery {
  id: number
  chamberId: string
  text: string
  files: File[]
  notice: UiMessage | null
}

/** True only once every reachable hub has completed its initial chamber index
 * AND resolved its `/api/whoami` access tier, so cold-start Android shares are
 * never prematurely discarded or auto-routed to the first responding hub. */
export function areShareDestinationsReady(opts: {
  mode: 'browser' | 'app'
  chambersLoaded: boolean
  hubAccessPending: boolean
  hubs: Array<{ id: string }>
  hubEpochByHub: Record<string, number>
  accessPendingHubs: string[]
  connectionByHub: Record<string, string>
  authFailedHubs: string[]
  pinFailedHubs: string[]
}): boolean {
  if (opts.mode !== 'app') {
    return opts.chambersLoaded && !opts.hubAccessPending
  }
  if (opts.hubs.length === 0) return false
  return opts.hubs.every((h) => {
    const unreachable =
      opts.authFailedHubs.includes(h.id) ||
      opts.pinFailedHubs.includes(h.id) ||
      opts.connectionByHub[h.id] === 'offline'
    if (unreachable) return true
    return (opts.hubEpochByHub[h.id] ?? 0) > 0 && !opts.accessPendingHubs.includes(h.id)
  })
}

/** Writable chambers eligible to receive Android shared files/text, sorted
 * with the currently open conversation first and non-archived preferred. */
export function selectWritableShareTargets(
  chambers: Chamber[],
  opts: {
    mode: 'browser' | 'app'
    hubs: Array<{ id: string; url: string }>
    roleByHub: Record<string, 'owner' | 'invite'>
    accessByHub: Record<string, 'owner' | 'collaborator' | 'visitor'>
    hubRole: 'owner' | 'invite' | null
    hubAccess: 'owner' | 'collaborator' | 'visitor' | null
    hubAccessPending: boolean
    accessPendingHubs: string[]
    activeChamberId: string | null
  },
): Chamber[] {
  const visible =
    opts.mode === 'app'
      ? dedupeChambers(chambers, opts.hubs, opts.roleByHub, opts.accessByHub)
      : chambers
  const writable = visible.filter((c) => {
    const access = accessStateFor(opts, c.id)
    return access === 'owner' || access === 'collaborator'
  })
  const nonArchived = writable.filter((c) => !c.archived)
  const pool = nonArchived.length > 0 ? nonArchived : writable
  if (!opts.activeChamberId) return pool
  return [...pool].sort((a, b) => {
    if (a.id === opts.activeChamberId) return -1
    if (b.id === opts.activeChamberId) return 1
    return 0
  })
}

export function useAndroidShareTarget({
  isAuthenticated,
  chambersLoaded,
  onNotice,
}: {
  isAuthenticated: boolean
  chambersLoaded: boolean
  onNotice: (msg: UiMessage) => void
}) {
  const mode = useAppStore((s) => s.mode)
  const hubs = useAppStore((s) => s.hubs)
  const chambers = useAppStore((s) => s.chambers)
  const view = useAppStore((s) => s.view)
  const roleByHub = useAppStore((s) => s.roleByHub)
  const accessByHub = useAppStore((s) => s.accessByHub)
  const hubRole = useAppStore((s) => s.hubRole)
  const hubAccess = useAppStore((s) => s.hubAccess)
  const hubAccessPending = useAppStore((s) => s.hubAccessPending)
  const accessPendingHubs = useAppStore((s) => s.accessPendingHubs)
  const hubEpochByHub = useAppStore((s) => s.hubEpochByHub)
  const connectionByHub = useAppStore((s) => s.connectionByHub)
  const authFailedHubs = useAppStore((s) => s.authFailedHubs)
  const pinFailedHubs = useAppStore((s) => s.pinFailedHubs)

  const [pickerBatch, setPickerBatch] = useState<AndroidSharedBatch | null>(null)
  const [busy, setBusy] = useState(false)
  const [pendingShare, setPendingShare] = useState<PendingShareDelivery | null>(null)
  const shareSeqRef = useRef(0)
  const drainingRef = useRef(false)
  const activeBatchIdRef = useRef<string | null>(null)
  const pendingShareRef = useRef<PendingShareDelivery | null>(null)
  pendingShareRef.current = pendingShare

  const destinationsReady = useMemo(
    () =>
      isAuthenticated &&
      areShareDestinationsReady({
        mode,
        chambersLoaded,
        hubAccessPending,
        hubs,
        hubEpochByHub,
        accessPendingHubs,
        connectionByHub,
        authFailedHubs,
        pinFailedHubs,
      }),
    [
      isAuthenticated,
      mode,
      chambersLoaded,
      hubAccessPending,
      hubs,
      hubEpochByHub,
      accessPendingHubs,
      connectionByHub,
      authFailedHubs,
      pinFailedHubs,
    ],
  )

  const activeChamberId = view.name === 'conversation' ? view.chamberId : null
  const targets = useMemo(
    () =>
      selectWritableShareTargets(chambers, {
        mode,
        hubs,
        roleByHub,
        accessByHub,
        hubRole,
        hubAccess,
        hubAccessPending,
        accessPendingHubs,
        activeChamberId,
      }),
    [
      chambers,
      mode,
      hubs,
      roleByHub,
      accessByHub,
      hubRole,
      hubAccess,
      hubAccessPending,
      accessPendingHubs,
      activeChamberId,
    ],
  )
  const targetsRef = useRef(targets)
  targetsRef.current = targets

  const deliverBatchToChamber = useCallback(
    async (batch: AndroidSharedBatch, chamberId: string) => {
      setBusy(true)
      try {
        const materialized = await materializeAndroidShareBatch(batch)
        setPickerBatch(null)
        activeBatchIdRef.current = null
        const delivery: PendingShareDelivery = {
          id: ++shareSeqRef.current,
          chamberId,
          ...materialized,
        }
        pendingShareRef.current = delivery
        setPendingShare(delivery)
        useAppStore.getState().navigate({ name: 'conversation', chamberId })
      } catch {
        setPickerBatch(null)
        activeBatchIdRef.current = null
        onNotice({ key: 'share.failed' })
      } finally {
        setBusy(false)
      }
    },
    [onNotice],
  )

  const drainNext = useCallback(async () => {
    if (!destinationsReady || !isAndroidTauri()) return
    if (drainingRef.current || activeBatchIdRef.current || pendingShareRef.current) return
    drainingRef.current = true
    let scheduleAnother = false
    try {
      const batches = await drainPendingAndroidShares()
      const batch = batches[0]
      if (!batch) return
      // All-failed / all-oversized batch with no deliverable text or files:
      // discard immediately and surface the warning directly instead of opening
      // a pointless chamber picker.
      if (batch.files.length === 0 && !batch.text.trim()) {
        await discardAndroidShareBatch(batch.batchId)
        onNotice(shareBatchWarning(batch) ?? { key: 'share.failed' })
        scheduleAnother = batches.length > 1
        return
      }
      const candidates = targetsRef.current
      if (candidates.length === 0) {
        await discardAndroidShareBatch(batch.batchId)
        onNotice({ key: 'share.noWritableChamber' })
        scheduleAnother = batches.length > 1
        return
      }
      activeBatchIdRef.current = batch.batchId
      // Require explicit user confirmation for ACTION_VIEW (`source === 'view'`)
      // even when only 1 writable chamber exists, since staging immediately
      // uploads files to the chosen hub.
      if (candidates.length === 1 && batch.source !== 'view') {
        await deliverBatchToChamber(batch, candidates[0].id)
        return
      }
      setPickerBatch(batch)
    } finally {
      drainingRef.current = false
      if (scheduleAnother) queueMicrotask(() => void drainNext())
    }
  }, [destinationsReady, deliverBatchToChamber, onNotice])

  useEffect(() => {
    if (!destinationsReady || !isAndroidTauri()) return
    void drainNext()
    const onPending = () => {
      void drainNext()
    }
    window.addEventListener('cryo:shared-items-pending', onPending)
    return () => window.removeEventListener('cryo:shared-items-pending', onPending)
  }, [destinationsReady, drainNext])

  const chooseChamber = useCallback(
    (chamberId: string) => {
      if (!pickerBatch || busy) return
      void deliverBatchToChamber(pickerBatch, chamberId)
    },
    [pickerBatch, busy, deliverBatchToChamber],
  )

  const cancelPicker = useCallback(() => {
    if (busy || !pickerBatch) return
    const id = pickerBatch.batchId
    setPickerBatch(null)
    activeBatchIdRef.current = null
    void discardAndroidShareBatch(id).then(() => {
      void drainNext()
    })
  }, [busy, pickerBatch, drainNext])

  const consumeShare = useCallback(
    (id: number) => {
      if (pendingShareRef.current?.id === id) {
        pendingShareRef.current = null
      }
      setPendingShare((cur) => (cur?.id === id ? null : cur))
      // Drain any subsequent queued share batches only AFTER ConversationView
      // has accepted the current one so successive shares never overwrite each other.
      queueMicrotask(() => {
        void drainNext()
      })
    },
    [drainNext],
  )

  return {
    pickerBatch,
    pickerTargets: targets,
    pickerBusy: busy,
    pendingShare,
    chooseChamber,
    cancelPicker,
    consumeShare,
  }
}
