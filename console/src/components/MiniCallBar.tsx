import { useAppStore } from '../store/appStore'
import {
  triggerActiveCallHangup,
  triggerActiveCallMuteToggle,
} from '../lib/activeCallBar'
import { Mic, MicOff, PhoneOff } from './Icon'

function formatTimer(secs: number): string {
  const m = Math.floor(secs / 60)
  const s = secs % 60
  return `${String(m).padStart(2, '0')}:${String(s).padStart(2, '0')}`
}

/**
 * Persistent slim top bar displayed whenever a live voice call is minimized.
 * Rendered at the top of the app shell AND inside any open modal `<Sheet>` so
 * mute, hangup, elapsed time, and time-limit warnings stay reachable while
 * browsing transcripts, plans, or settings.
 */
export function MiniCallBar() {
  const bar = useAppStore((s) => s.activeCallBarState)
  const minimized = useAppStore((s) => s.callMinimized)
  const setCallMinimized = useAppStore((s) => s.setCallMinimized)

  if (!minimized || !bar) return null

  const title = bar.hubLabel ? `${bar.chamberName} · ${bar.hubLabel}` : bar.chamberName
  const sub = bar.warning
    ? bar.warning
    : bar.handoffNote
      ? `Delegated · ${formatTimer(bar.elapsed)}`
      : `${bar.statusText} · ${formatTimer(bar.elapsed)}`

  return (
    <div
      className={`call-mini-bar is-${bar.phase}${bar.muted ? ' is-muted' : ''}${bar.warning ? ' is-warning' : ''}`}
      role="region"
      aria-label="Active voice call"
    >
      <button
        type="button"
        className="call-mini-main"
        aria-label={`Return to call with ${title}`}
        onClick={() => setCallMinimized(false)}
      >
        <span className="call-mini-dot" aria-hidden="true" />
        <span className="call-mini-info">
          <strong className="call-mini-title">{title}</strong>
          <span
            className="call-mini-sub"
            role={bar.warning ? 'status' : undefined}
            aria-live={bar.warning ? 'polite' : undefined}
          >
            {sub}
          </span>
        </span>
      </button>
      <div className="call-mini-actions">
        <button
          type="button"
          className={`call-mini-btn${bar.muted ? ' is-active' : ''}`}
          aria-label={bar.muted ? 'Unmute microphone' : 'Mute microphone'}
          onClick={triggerActiveCallMuteToggle}
          disabled={bar.phase === 'ending' || bar.phase === 'ended'}
        >
          {bar.muted ? <MicOff size={18} /> : <Mic size={18} />}
        </button>
        <button
          type="button"
          className="call-mini-btn is-danger"
          aria-label="End call"
          onClick={triggerActiveCallHangup}
        >
          <PhoneOff size={18} />
        </button>
      </div>
    </div>
  )
}
