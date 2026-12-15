import { useAppStore } from '../store/appStore'
import {
  triggerActiveCallHangup,
  triggerActiveCallMuteToggle,
} from '../lib/activeCallBar'
import { useI18n } from '../lib/i18n'
import { CallTimer } from './CallTimer'
import { Mic, MicOff, PhoneOff } from './Icon'

/**
 * Persistent slim top bar displayed whenever a live voice call is minimized.
 * Rendered at the top of the app shell AND inside any open modal `<Sheet>` so
 * mute, hangup, elapsed time, and time-limit warnings stay reachable while
 * browsing transcripts, plans, or settings.
 */
export function MiniCallBar() {
  const { t } = useI18n()
  const bar = useAppStore((s) => s.activeCallBarState)
  const minimized = useAppStore((s) => s.callMinimized)
  const setCallMinimized = useAppStore((s) => s.setCallMinimized)

  if (!minimized || !bar) return null

  const title = bar.hubLabel ? `${bar.chamberName} · ${bar.hubLabel}` : bar.chamberName

  return (
    <div
      className={`call-mini-bar is-${bar.phase}${bar.muted ? ' is-muted' : ''}${bar.warning ? ' is-warning' : ''}`}
      role="region"
      aria-label={t('call.miniRegion')}
    >
      <button
        type="button"
        className="call-mini-main"
        aria-label={t('call.miniReturn', { title })}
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
            {bar.warning ? (
              bar.warning
            ) : (
              <>
                {bar.handoffNote ? t('call.delegated') : bar.statusText} ·{' '}
                <CallTimer startedAtMs={bar.startedAtMs} frozenSecs={bar.endedElapsed} />
              </>
            )}
          </span>
        </span>
      </button>
      <div className="call-mini-actions">
        <button
          type="button"
          className={`call-mini-btn${bar.muted ? ' is-active' : ''}`}
          aria-label={bar.muted ? t('call.unmuteAria') : t('call.muteAria')}
          onClick={triggerActiveCallMuteToggle}
          disabled={bar.phase === 'ending' || bar.phase === 'ended'}
        >
          {bar.muted ? <MicOff size={18} /> : <Mic size={18} />}
        </button>
        <button
          type="button"
          className="call-mini-btn is-danger"
          aria-label={t('call.endCall')}
          onClick={triggerActiveCallHangup}
        >
          <PhoneOff size={18} />
        </button>
      </div>
    </div>
  )
}
