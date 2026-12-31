import { useState } from 'react'
import { isV2ChamberStatus, type ChamberStatus } from '../../api/hubClient'
import { AgentSelect } from '../../components/AgentSelect'
import {
  useAppStore,
  useVoiceAgentPref,
  useVoiceAgents,
  useWorkerAgents,
} from '../../store/appStore'
import { isUnauthorized } from '../../api/types'
import { renderUiMessage, useI18n, useLanguagePref, type UiMessage } from '../../lib/i18n'
import {
  formatVoiceAgentOptionLabel,
  pickSuitedVoiceAgent,
  preferredClientLanguages,
} from '../../lib/voiceAgent'

/**
 * Per-chamber Voice model picker row. Hidden when the hub configures <= 1
 * voice agent so single-model hubs stay completely uncluttered.
 */
export function VoiceModelRow({ chamberId }: { chamberId: string }) {
  const { t } = useI18n()
  const languagePref = useLanguagePref()
  const voiceAgents = useVoiceAgents(chamberId)
  const voiceAgentPref = useVoiceAgentPref(chamberId)
  const setVoiceAgentPref = useAppStore((s) => s.setVoiceAgentPref)

  if (voiceAgents.length <= 1) return null

  const effectiveVoiceValue = voiceAgents.some((a) => a.id === voiceAgentPref)
    ? voiceAgentPref
    : ''
  const autoPicked = pickSuitedVoiceAgent(voiceAgents, preferredClientLanguages(languagePref))

  return (
    <label className="row">
      {t('controls.voiceModel')}
      <select
        className="row-input is-select"
        aria-label={t('controls.voiceModel')}
        value={effectiveVoiceValue}
        onChange={(e) => setVoiceAgentPref(chamberId, e.target.value)}
      >
        <option value="">
          {autoPicked ? t('voice.agentAutoOption', { name: autoPicked.name }) : t('voice.agentAuto')}
        </option>
        {voiceAgents.map((va) => (
          <option key={va.id} value={va.id}>
            {formatVoiceAgentOptionLabel(va)}
          </option>
        ))}
      </select>
    </label>
  )
}

/**
 * Collapsible `Agent settings` disclosure inside the Top Status menu:
 * - Owners get `Worker agent` (when `status.has_config`), `Voice model` (when
 *   `>= 2` voice agents exist), and `Diagnostics (agent.log)`.
 * - Collaborators get only `Voice model` when `>= 2` voice agents exist (hidden
 *   completely otherwise).
 */
export function AgentSettingsFold({
  chamberId,
  isOwner,
  status,
  onAgentChanged,
  onOpenDiagnostics,
}: {
  chamberId: string
  isOwner: boolean
  status: ChamberStatus | null
  onAgentChanged?: () => void
  onOpenDiagnostics?: () => void
}) {
  const { locale, t } = useI18n()
  const client = useAppStore((s) => s.client)
  const workerAgents = useWorkerAgents(chamberId)
  const voiceAgents = useVoiceAgents(chamberId)
  const configAgent = status?.config_agent ?? ''
  const [agent, setAgent] = useState(configAgent)
  const [seen, setSeen] = useState(configAgent)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<UiMessage | null>(null)
  const [saved, setSaved] = useState<{ restart: boolean; override: boolean } | null>(null)

  if (configAgent !== seen) {
    setSeen(configAgent)
    setAgent(configAgent)
  }

  async function chooseAgent(next: string) {
    const previous = agent
    if (!client || busy || next === previous) return
    setAgent(next)
    setBusy(true)
    setError(null)
    setSaved(null)
    const stale = () => useAppStore.getState().client !== client
    try {
      const result = await client.setChamberAgent(chamberId, next)
      if (stale()) return
      setAgent(result.agent)
      setSaved({ restart: result.restart_required, override: result.override_active })
      onAgentChanged?.()
    } catch (e) {
      if (stale()) return
      setAgent(previous)
      if (isUnauthorized(e)) return
      setError(e instanceof Error ? { raw: e.message } : { key: 'chamberSettings.saveError' })
    } finally {
      setBusy(false)
    }
  }

  if (!isOwner) {
    if (voiceAgents.length <= 1) return null
    return (
      <details className="group group-spaced settings-disclosure">
        <summary className="row">{t('controls.agentSettings')}</summary>
        <VoiceModelRow chamberId={chamberId} />
      </details>
    )
  }

  if (status === null) return null

  const showWorker = status.has_config
  const showVoice = voiceAgents.length > 1
  const showDiagnostics = Boolean(onOpenDiagnostics)
  if (!showWorker && !showVoice && !showDiagnostics) return null

  const isV2 = isV2ChamberStatus(status)

  return (
    <>
      <details className="group group-spaced settings-disclosure">
        <summary className="row">{t('controls.agentSettings')}</summary>
        {showWorker && (
          <AgentSelect
            label={t('controls.workerAgent')}
            value={agent}
            agents={workerAgents}
            disabled={!client || busy}
            onChange={chooseAgent}
          />
        )}
        <VoiceModelRow chamberId={chamberId} />
        {onOpenDiagnostics && (
          <button type="button" className="row row-nav" onClick={onOpenDiagnostics}>
            {t(isV2 ? 'controls.diagnostics' : 'controls.diagnosticsV1')}
            <span className="row-chevron" aria-hidden="true">
              ›
            </span>
          </button>
        )}
      </details>
      {error ? (
        <p className="group-hint" role="alert">
          {renderUiMessage(error, locale)}
        </p>
      ) : saved?.override ? (
        <p className="group-hint" role="status">
          {t('chamberSettings.savedOverrideBefore')} <code>cryo.toml</code>
          {t('chamberSettings.savedOverrideBetween')}{' '}
          <code>cryo start --agent {status.agent}</code>
          {t('chamberSettings.savedOverrideAfter')}
        </p>
      ) : saved?.restart ? (
        <p className="group-hint" role="status">
          {t('chamberSettings.savedRestartBefore')} <code>cryo.toml</code>{' '}
          {t('chamberSettings.savedRestartAfter')}
        </p>
      ) : null}
    </>
  )
}
