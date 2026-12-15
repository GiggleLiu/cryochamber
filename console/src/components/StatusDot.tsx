import { useI18n } from '../lib/i18n'

/**
 * Chamber liveness, in one glance: green while the agent is working, amber
 * while the chamber is up but the agent sleeps between wakes, gray when the
 * chamber is not running at all.
 *
 * When neither flag has arrived, a hollow ring says the status is unknown
 * without making the stronger claim that the chamber stopped. It is the same
 * dot everywhere the chamber is named, so liveness never requires opening the
 * controls sheet to read.
 */
export function StatusDot({ running, agentRunning }: { running?: boolean; agentRunning?: boolean }) {
  const { t } = useI18n()
  const unknown = running === undefined && agentRunning === undefined
  const state = unknown ? ' is-unknown' : agentRunning ? ' is-awake' : running ? ' is-running' : ''
  const label = unknown
    ? t('status.unknown')
    : agentRunning
      ? t('status.awake')
      : running
        ? t('status.running')
        : t('status.stopped')
  return <span className={`status-dot${state}`} role="img" aria-label={label} />
}
