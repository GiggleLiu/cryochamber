import { useEffect } from 'react'
import { HubClient, toIncomingCall } from '../api/hubClient'
import { useAppStore } from '../store/appStore'
import { chamberKey } from '../lib/hubKeys'
import { isAndroidTauri, isTauri, supportsNativeBgRing } from '../lib/env'
import {
  ackAndroidCallAction,
  cancelAndroidCallNotification,
  drainPendingAndroidCallActions,
  syncAndroidBackgroundMonitor,
} from '../lib/androidBgRing'
import { reconcileWebPush } from '../lib/webPush'
import { tauriListen } from '../lib/tauri'

/**
 * Keeps native Android/macOS background call monitors, browser Web Push
 * subscriptions, Service Worker notification actions, and native Tauri
 * background call ring/claim events synchronized with the store.
 */
export function useNativeCallBridge(isAuthenticated: boolean): void {
  const mode = useAppStore((s) => s.mode)
  const creds = useAppStore((s) => s.creds)
  const hubRole = useAppStore((s) => s.hubRole)
  const client = useAppStore((s) => s.client)
  const bgRingPref = useAppStore((s) => s.bgRingPref)
  const hubs = useAppStore((s) => s.hubs)
  const roleByHub = useAppStore((s) => s.roleByHub)
  const authFailedHubs = useAppStore((s) => s.authFailedHubs)
  const pinFailedHubs = useAppStore((s) => s.pinFailedHubs)

  useEffect(() => {
    if (!supportsNativeBgRing() || mode !== 'app') return
    const sync = () => {
      const enabled = useAppStore.getState().bgRingPref
      void syncAndroidBackgroundMonitor(enabled, hubs, roleByHub, {
        authFailedHubs,
        pinFailedHubs,
      }).catch(() => {})
    }
    sync()
    const onVis = () => {
      if (document.visibilityState === 'visible') sync()
    }
    document.addEventListener('visibilitychange', onVis)
    return () => document.removeEventListener('visibilitychange', onVis)
  }, [mode, bgRingPref, hubs, roleByHub, authFailedHubs, pinFailedHubs])

  useEffect(() => {
    if (isTauri() || !creds || hubRole !== 'owner' || !(client instanceof HubClient)) return
    void reconcileWebPush(client).catch(() => {})
  }, [creds, hubRole, client])

  useEffect(() => {
    const handleCallAction = (payload: {
      id?: string
      action?: string
      hubId?: string
      chamberId?: string
      requestId?: string
    }): boolean => {
      const store = useAppStore.getState()
      const authed = store.mode === 'app' ? store.hubs.length > 0 : Boolean(store.creds)
      if (!authed) return false

      const hubId = payload.hubId ?? ''
      const rawChamberId = payload.chamberId ?? ''
      if (store.mode === 'app' && hubId && !store.hubs.some((h) => h.id === hubId)) {
        return true
      }
      const scopedChamberId =
        hubId && rawChamberId ? chamberKey(hubId, rawChamberId) : rawChamberId
      const requestId = payload.requestId ?? ''
      if (requestId) cancelAndroidCallNotification(requestId, hubId)

      if (payload.action === 'decline') {
        store.clearIncomingCall(requestId || undefined, {
          hubId: store.mode === 'app' ? hubId : '',
          chamberId: scopedChamberId || undefined,
          reason: 'declined',
        })
        if (scopedChamberId && requestId) {
          void store.client?.declineCallRequest?.(scopedChamberId, requestId).catch(() => {})
        }
        return true
      }
      if (payload.action === 'answer' && scopedChamberId) {
        const started = store.startCall(
          scopedChamberId,
          requestId ? { callRequestId: requestId, callback: false } : undefined,
        )
        if (started) {
          store.navigate({ name: 'conversation', chamberId: scopedChamberId })
        }
        return true
      }
      if (scopedChamberId) {
        store.navigate({ name: 'conversation', chamberId: scopedChamberId })
      }
      return true
    }

    const drainAndroidActions = () => {
      if (!isAndroidTauri()) return
      void drainPendingAndroidCallActions().then((actions) => {
        for (const item of actions) {
          if (handleCallAction(item)) ackAndroidCallAction(item.id)
        }
      })
    }

    if (isAuthenticated) {
      drainAndroidActions()
      if (!isTauri()) {
        try {
          navigator.serviceWorker?.controller?.postMessage({ type: 'CRYO_DRAIN_PENDING_ACTIONS' })
        } catch {
          /* ignore */
        }
      }
    }

    const onSwMessage = (event: MessageEvent) => {
      const data = event.data as {
        type?: string
        action?: string
        chamberId?: string
        requestId?: string
      } | null
      if (data?.type === 'CRYO_CALL_ACTION') {
        handleCallAction(data)
      } else if (data?.type === 'CRYO_PUSH_SUBSCRIPTION_CHANGED') {
        const s = useAppStore.getState()
        if (s.creds && s.hubRole === 'owner' && s.client instanceof HubClient) {
          void reconcileWebPush(s.client).catch(() => {})
        }
      }
    }
    const onNativeAction = (event: Event) => {
      const detail = (
        event as CustomEvent<{
          action?: string
          hubId?: string
          chamberId?: string
          requestId?: string
        }>
      ).detail
      if (detail) handleCallAction(detail)
    }

    navigator.serviceWorker?.addEventListener?.('message', onSwMessage)
    window.addEventListener('cryo:call-action-pending', drainAndroidActions)
    window.addEventListener('cryo:call-action', onNativeAction)

    let disposed = false
    const unlisteners: Array<() => void> = []
    const registerTauri = <T,>(event: string, handler: (payload: T) => void) => {
      void tauriListen<T>(event, (ev) => handler(ev.payload))
        .then((unlisten) => {
          if (disposed) unlisten()
          else unlisteners.push(unlisten)
        })
        .catch(() => {})
    }

    if (supportsNativeBgRing()) {
      try {
        registerTauri<Record<string, unknown>>('cryo-bg-call-ring', (raw) => {
          const hubId = typeof raw.hub_id === 'string' ? raw.hub_id : ''
          const store = useAppStore.getState()
          if (hubId && !store.hubs.some((h) => h.id === hubId)) return
          const call = toIncomingCall(raw)
          if (!call) return
          if (raw.native_audio === true) store.setNativeRingPlaying(call.requestId, true, hubId)
          store.setIncomingCall(
            {
              ...call,
              chamberId: hubId ? chamberKey(hubId, call.chamberId) : call.chamberId,
            },
            { live: true },
          )
        })
        registerTauri<{ request_id?: string }>('cryo-native-ring-stopped', (payload) => {
          useAppStore.getState().setNativeRingPlaying(payload?.request_id ?? '', false)
        })
        registerTauri<{
          hub_id?: string
          chamber_id?: string
          request_id?: string
          reason?: string
        }>('cryo-bg-call-claimed', (payload) => {
          const hubId = payload?.hub_id ?? ''
          const rawChamber = payload?.chamber_id ?? ''
          const chamberId = hubId && rawChamber ? chamberKey(hubId, rawChamber) : rawChamber
          useAppStore.getState().clearIncomingCall(payload?.request_id, {
            hubId,
            chamberId: chamberId || undefined,
            reason: payload?.reason,
          })
        })
      } catch {
        /* non-tauri / test */
      }
    }

    return () => {
      disposed = true
      navigator.serviceWorker?.removeEventListener?.('message', onSwMessage)
      window.removeEventListener('cryo:call-action-pending', drainAndroidActions)
      window.removeEventListener('cryo:call-action', onNativeAction)
      for (const un of unlisteners) un()
    }
  }, [isAuthenticated])
}
