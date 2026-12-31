import { useEffect, useRef } from 'react'
import { HubClient, type WhoAmI } from '../api/hubClient'
import { HubRouter } from '../api/hubRouter'
import { useAppStore } from '../store/appStore'
import { saveCredentials } from '../store/auth'
import { isTauri } from '../lib/env'
import { commitBrowserWhoami } from '../lib/hubSignIn'
import {
  isHubIdentityProbeInFlight,
  isHubIdentitySynced,
  refreshAppHubIdentity,
} from '../lib/appBoot'

function applyBrowserWhoamiRefresh(who: WhoAmI): void {
  commitBrowserWhoami(who)
  const s = useAppStore.getState()
  if (!s.creds) return
  if (s.creds.role === who.role && (!who.name || s.creds.name === who.name)) return
  const next = { ...s.creds, role: who.role, name: who.name ?? s.creds.name }
  saveCredentials(next)
  useAppStore.setState({ creds: next, selfName: next.name })
}

/**
 * Unified `/api/whoami` sync for both browser mode (`''`) and app mode (`hubs`):
 * refreshes identity, access tier, capabilities, and agent catalogs on boot
 * (browser mode), on failed-boot-to-live recovery, and after any offline gap.
 */
export function useWhoamiSync(): void {
  const mode = useAppStore((s) => s.mode)
  const client = useAppStore((s) => s.client)
  const hubs = useAppStore((s) => s.hubs)
  const connection = useAppStore((s) => s.connection)
  const connectionByHub = useAppStore((s) => s.connectionByHub)
  const hubAccessPending = useAppStore((s) => s.hubAccessPending)
  const authFailedHubs = useAppStore((s) => s.authFailedHubs)
  const pinFailedHubs = useAppStore((s) => s.pinFailedHubs)

  const syncRef = useRef({
    bootedClient: null as HubClient | null,
    seq: 0,
    sawOffline: new Set<string>(),
    failed: new Set<string>(),
    lastEpoch: new Map<string, number>(),
    inflight: new Map<string, number>(),
  })

  useEffect(() => {
    const sync = syncRef.current
    const storeState = useAppStore.getState()

    if (mode === 'app' && client instanceof HubRouter) {
      const liveIds = new Set(hubs.map((h) => h.id))
      for (const id of Array.from(sync.sawOffline)) {
        if (!liveIds.has(id)) sync.sawOffline.delete(id)
      }
      for (const id of Array.from(sync.lastEpoch.keys())) {
        if (!liveIds.has(id)) sync.lastEpoch.delete(id)
      }
      for (const hub of hubs) {
        const conn = connectionByHub[hub.id]
        if (conn === 'offline') {
          sync.sawOffline.add(hub.id)
          continue
        }
        if (
          conn !== 'live' ||
          authFailedHubs.includes(hub.id) ||
          pinFailedHubs.includes(hub.id)
        ) {
          continue
        }
        const recovered = sync.sawOffline.delete(hub.id)
        const epoch = storeState.hubEpochByHub[hub.id] ?? 0
        if (
          !recovered &&
          (isHubIdentitySynced(hub) ||
            isHubIdentityProbeInFlight(hub) ||
            sync.lastEpoch.get(hub.id) === epoch)
        ) {
          continue
        }
        const hubClient = client.forHub(hub.id)
        if (!hubClient) continue
        sync.lastEpoch.set(hub.id, epoch)
        void refreshAppHubIdentity(hub, hubClient)
      }
      return
    }

    if (isTauri() || !(client instanceof HubClient)) {
      sync.bootedClient = null
      sync.sawOffline.clear()
      sync.failed.clear()
      sync.lastEpoch.clear()
      sync.inflight.clear()
      return
    }

    const probeBrowser = (reqClient: HubClient, epoch: number | null) => {
      const token = ++sync.seq
      sync.inflight.set('', token)
      if (epoch !== null) sync.lastEpoch.set('', epoch)
      void reqClient
        .whoami()
        .then((who) => {
          if (sync.inflight.get('') !== token || useAppStore.getState().client !== reqClient) {
            return
          }
          sync.inflight.delete('')
          sync.failed.delete('')
          applyBrowserWhoamiRefresh(who)
        })
        .catch(() => {
          if (sync.inflight.get('') !== token || useAppStore.getState().client !== reqClient) {
            return
          }
          sync.inflight.delete('')
          sync.failed.add('')
          const now = useAppStore.getState()
          const curEpoch = now.hubEpochByHub[''] ?? 0
          if (now.connection === 'live' && sync.lastEpoch.get('') !== curEpoch) {
            probeBrowser(reqClient, curEpoch)
          }
        })
    }

    if (sync.bootedClient !== client) {
      sync.bootedClient = client
      sync.sawOffline.delete('')
      sync.failed.delete('')
      sync.lastEpoch.delete('')
      probeBrowser(client, null)
      return
    }

    if (connection === 'offline') {
      sync.sawOffline.add('')
      return
    }
    if (connection !== 'live') return
    const recovered = sync.sawOffline.delete('')
    const epoch = storeState.hubEpochByHub[''] ?? 0
    if (!recovered && !hubAccessPending && !sync.failed.has('')) return
    if (!recovered && (sync.inflight.has('') || sync.lastEpoch.get('') === epoch)) return
    probeBrowser(client, epoch)
  }, [
    mode,
    client,
    hubs,
    connection,
    connectionByHub,
    hubAccessPending,
    authFailedHubs,
    pinFailedHubs,
  ])
}
