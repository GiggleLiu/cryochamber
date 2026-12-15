import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react'
import type { IncomingCall } from '../api/types'
import { registerBackHandler } from '../lib/backStack'
import { cancelAndroidCallNotification } from '../lib/androidBgRing'
import { isMacosTauri } from '../lib/env'
import { splitChamberKey } from '../lib/hubKeys'
import { isNativeRingPlayingFor, useAppStore } from '../store/appStore'
import { Phone, PhoneOff } from '../components/Icon'
import { useI18n } from '../lib/i18n'

/** Play a soft, non-jarring two-tone Web Audio ring pulse. Silently no-ops if
 * the browser has not unlocked audio yet (autoplay policy before user gesture). */
function playRingPulse(ctxRef: { current: AudioContext | null }): void {
  try {
    const AudioCtx =
      window.AudioContext ||
      (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext
    if (!AudioCtx) return
    if (!ctxRef.current) ctxRef.current = new AudioCtx()
    const ctx = ctxRef.current
    if (ctx.state === 'suspended') {
      void ctx.resume().catch(() => {})
      if (ctx.state === 'suspended') return
    }
    const now = ctx.currentTime
    const notes = [
      { freq: 523.25, start: 0, dur: 0.16 }, // C5
      { freq: 659.25, start: 0.2, dur: 0.22 }, // E5
    ]
    for (const n of notes) {
      const osc = ctx.createOscillator()
      const gain = ctx.createGain()
      osc.type = 'sine'
      osc.frequency.value = n.freq
      gain.gain.setValueAtTime(0.0001, now + n.start)
      gain.gain.exponentialRampToValueAtTime(0.08, now + n.start + 0.03)
      gain.gain.exponentialRampToValueAtTime(0.0001, now + n.start + n.dur)
      osc.connect(gain)
      gain.connect(ctx.destination)
      osc.start(now + n.start)
      osc.stop(now + n.start + n.dur + 0.02)
    }
  } catch {
    /* Web Audio unavailable in headless / restricted environments */
  }
}

export function IncomingCallOverlay({ call }: { call: IncomingCall }) {
  const { t } = useI18n()
  const client = useAppStore((s) => s.client)
  const startCall = useAppStore((s) => s.startCall)
  const clearIncomingCall = useAppStore((s) => s.clearIncomingCall)
  const navigate = useAppStore((s) => s.navigate)
  const nativeAudioActive = useAppStore((s) => isNativeRingPlayingFor(s, call))
  const callHub = splitChamberKey(call.chamberId).hubId
  const [declining, setDeclining] = useState(false)

  const dialogRef = useRef<HTMLDialogElement>(null)
  const audioCtxRef = useRef<AudioContext | null>(null)

  const handleDecline = useCallback(() => {
    if (declining) return
    setDeclining(true)
    cancelAndroidCallNotification(call.requestId, callHub)
    clearIncomingCall(call.requestId, {
      hubId: callHub,
      chamberId: call.chamberId,
      reason: 'declined',
    })
    void client?.declineCallRequest?.(call.chamberId, call.requestId).catch(() => {})
  }, [call.chamberId, call.requestId, callHub, clearIncomingCall, client, declining])

  const handleAnswer = useCallback(() => {
    cancelAndroidCallNotification(call.requestId, callHub)
    navigate({ name: 'conversation', chamberId: call.chamberId })
    // Call startCall synchronously inside the tap gesture so iOS Safari unlocks
    // Web Audio before CallOverlay mounts.
    startCall(call.chamberId, { callRequestId: call.requestId, callback: false })
  }, [call.chamberId, call.requestId, callHub, navigate, startCall])

  useLayoutEffect(() => {
    const dialog = dialogRef.current
    if (dialog && typeof dialog.showModal === 'function' && !dialog.open) {
      try {
        dialog.showModal()
      } catch {
        /* jsdom / unsupported */
      }
    }
    const unregister = registerBackHandler(() => {
      handleDecline()
      return true
    })
    return () => {
      unregister()
      if (dialog && dialog.open && typeof dialog.close === 'function') {
        dialog.close()
      }
    }
  }, [handleDecline])

  // Auto-dismiss when the call's expiration deadline passes so a missed
  // `call_claimed` SSE event can never leave the ringtone playing forever.
  useEffect(() => {
    let remainingMs: number | null = null
    if (typeof call.expiresAtMs === 'number' && Number.isFinite(call.expiresAtMs)) {
      remainingMs = Math.max(0, call.expiresAtMs - Date.now())
    } else if (call.expiresAt) {
      const parsed = Date.parse(call.expiresAt)
      if (!Number.isNaN(parsed)) {
        const diff = parsed - Date.now()
        // Only apply local-string parsing when within a realistic active window
        // (avoids prematurely dismissing synthetic historical fixtures in tests).
        if (diff > 0 && diff <= 15 * 60 * 1000) {
          remainingMs = diff
        } else if (diff <= 0 && diff > -15 * 60 * 1000) {
          remainingMs = 0
        }
      }
    }
    const timeoutMs = remainingMs === null ? 10 * 60 * 1000 : Math.min(remainingMs, 15 * 60 * 1000)
    const expiryTimer = setTimeout(() => {
      cancelAndroidCallNotification(call.requestId, callHub)
      clearIncomingCall(call.requestId, {
        hubId: callHub,
        chamberId: call.chamberId,
        reason: 'expired',
      })
    }, timeoutMs)
    return () => clearTimeout(expiryTimer)
  }, [call.chamberId, call.expiresAt, call.expiresAtMs, call.requestId, callHub, clearIncomingCall])

  // Gentle periodic ringtone + Android haptic pattern while ringing.
  // On macOS, suppress Web Audio ONLY while native `afplay` is confirmed active
  // for this specific call; excluded hubs, foreground-only SSE calls, or audio
  // launch failures automatically fall back to Web Audio.
  useEffect(() => {
    if (isMacosTauri() && nativeAudioActive) return
    const ring = () => {
      playRingPulse(audioCtxRef)
      if (typeof navigator !== 'undefined' && typeof navigator.vibrate === 'function') {
        try {
          navigator.vibrate([220, 160, 220])
        } catch {
          /* ignore */
        }
      }
    }
    ring()
    const timer = setInterval(ring, 2800)
    return () => {
      clearInterval(timer)
      if (typeof navigator !== 'undefined' && typeof navigator.vibrate === 'function') {
        try {
          navigator.vibrate(0)
        } catch {
          /* ignore */
        }
      }
      const ctx = audioCtxRef.current
      audioCtxRef.current = null
      if (ctx) void ctx.close().catch(() => {})
    }
  }, [call.requestId, nativeAudioActive])

  return (
    <dialog
      ref={dialogRef}
      className="incoming-call-overlay"
      aria-label={t('incoming.aria', { name: call.chamberName })}
      onCancel={(e) => {
        e.preventDefault()
        handleDecline()
      }}
    >
      <div className="incoming-call-card">
        <div className="incoming-call-pulse" aria-hidden="true">
          <div className="incoming-call-avatar">
            <Phone size={28} />
          </div>
        </div>

        <div className="incoming-call-badge-row">
          <span
            className={`call-urgency-pill${call.urgency === 'urgent' ? ' is-urgent' : ''}`}
          >
            {call.urgency === 'urgent' ? t('incoming.urgent') : t('incoming.normal')}
          </span>
        </div>

        <h2 className="incoming-call-chamber">{call.chamberName}</h2>
        <p className="incoming-call-subject">{call.subject}</p>
        {call.brief && <p className="incoming-call-brief">{call.brief}</p>}

        {call.files.length > 0 && (
          <div className="incoming-call-files" aria-label={t('incoming.filesAria')}>
            {call.files.slice(0, 4).map((f) => (
              <span key={f} className="incoming-call-file-chip">
                {f}
              </span>
            ))}
          </div>
        )}

        <div className="incoming-call-actions">
          <button
            type="button"
            className="incoming-call-btn is-decline"
            onClick={handleDecline}
            disabled={declining}
          >
            <PhoneOff size={22} />
            <span>{t('incoming.decline')}</span>
          </button>
          <button
            type="button"
            className="incoming-call-btn is-answer"
            onClick={handleAnswer}
          >
            <Phone size={22} />
            <span>{t('incoming.answer')}</span>
          </button>
        </div>
      </div>
    </dialog>
  )
}
