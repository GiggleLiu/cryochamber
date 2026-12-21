import { useState } from 'react'
import { isV2ChamberStatus, type ChamberStatus } from '../../api/hubClient'
import { AgentSelect } from '../../components/AgentSelect'
import { useAppStore } from '../../store/appStore'
import { isUnauthorized } from '../../api/types'
import { renderUiMessage, useI18n, type UiMessage } from '../../lib/i18n'

const HIDDEN_SETTINGS_KEYS = new Set([
  'agent',
  'project_dirs',
  'watch_dirs',
  'zulip_poll_interval', // Ignored legacy config key.
])

function isVisibleConfigRow(row: { key: string; value: string }): boolean {
  if (HIDDEN_SETTINGS_KEYS.has(row.key)) return false
  if (row.key === 'max_session_duration' && row.value.trim() === '3600') return false
  return true
}

/**
 * `cryo.toml` — the agent runner is editable; attached project folders are
 * shown read-only (configured on the host or cloned at chamber creation), and
 * internal and retired settings stay hidden.
 */
export function SettingsTab({
  status,
  chamberId,
  onAgentChanged,
  onOpenInstructions,
  onOpenDiagnostics,
}: {
  status: ChamberStatus
  chamberId: string
  /** Refetch the status so the rows below the dropdown catch up. */
  onAgentChanged: () => void
  /** Navigate to the standing instructions (`AGENTS.md`) editor sub-view. */
  onOpenInstructions?: () => void
  /** Navigate to the maintainer diagnostics (`agent.log`) sub-view. */
  onOpenDiagnostics?: () => void
}) {
  const { locale, t } = useI18n()
  const client = useAppStore((s) => s.client)
  // What `cryo.toml` says, which is what this dropdown writes back — never
  // `status.agent`, which is the CLI override when one is in force.
  const [agent, setAgent] = useState(status.config_agent)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<UiMessage | null>(null)
  const [saved, setSaved] = useState<{ restart: boolean; override: boolean } | null>(null)

  // The hub emits `status` every few seconds while a session runs, and the file
  // can also be edited on the host, so the dropdown has to follow it. Keyed on
  // the prop *changing* rather than on every render: the poll that lands
  // between a save and its refetch still carries the old runner, and re-reading
  // it unconditionally would snap the dropdown back to the value the operator
  // just replaced.
  const [seen, setSeen] = useState(status.config_agent)
  if (status.config_agent !== seen) {
    setSeen(status.config_agent)
    setAgent(status.config_agent)
  }

  /** Saves on change, and shows the chosen runner straight away: a select that
   * snapped back mid-request would read as the hub having refused it. A real
   * refusal restores the runner the chamber still has, next to the reason. */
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
      onAgentChanged()
    } catch (e) {
      if (stale()) return
      setAgent(previous)
      if (isUnauthorized(e)) return
      setError(e instanceof Error ? { raw: e.message } : { key: 'chamberSettings.saveError' })
    } finally {
      setBusy(false)
    }
  }

  const isV2 = isV2ChamberStatus(status)
  const maintainerSection =
    onOpenInstructions || onOpenDiagnostics ? (
      <>
        <p className="group-label">{t('chamberSettings.maintainer')}</p>
        <div className="group">
          {onOpenInstructions && (
            <button type="button" className="row row-nav" onClick={onOpenInstructions}>
              {t(isV2 ? 'controls.instructions' : 'controls.instructionsV1')}
              <span className="row-chevron" aria-hidden="true">
                ›
              </span>
            </button>
          )}
          {onOpenDiagnostics && (
            <button type="button" className="row row-nav" onClick={onOpenDiagnostics}>
              {t(isV2 ? 'controls.diagnostics' : 'controls.diagnosticsV1')}
              <span className="row-chevron" aria-hidden="true">
                ›
              </span>
            </button>
          )}
        </div>
      </>
    ) : null

  if (!status.has_config) {
    return (
      <>
        {maintainerSection}
        <p className="tab-empty">{t('chamberSettings.noConfig')}</p>
      </>
    )
  }
  const projectDirs = (status.project_dirs ?? []).filter((d) => d.trim().length > 0)
  const rows = status.settings_rows.filter(isVisibleConfigRow)
  return (
    <>
      <p className="group-label">{t('chamberSettings.agent')}</p>
      <div className="group">
        <AgentSelect
          label={t('chamberSettings.agent')}
          value={agent}
          disabled={!client || busy}
          onChange={chooseAgent}
        />
      </div>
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

      {projectDirs.length > 0 && (
        <>
          <p className="group-label">{t('chamberSettings.projectFolders')}</p>
          <ul className="group disclosure-list" aria-label={t('chamberSettings.projectFolders')}>
            {projectDirs.map((dir) => (
              <li key={dir}>
                <div className="row">
                  <span className="project-dir-path">{dir}</span>
                </div>
              </li>
            ))}
          </ul>
          <p className="group-hint">
            {t('chamberSettings.projectFoldersHintBefore')} <code>cryo.toml</code>{' '}
            {t('chamberSettings.projectFoldersHintAfter')}
          </p>
        </>
      )}

      {maintainerSection}

      {status.settings_rows.length === 0 ? (
        <p className="tab-empty">{t('chamberSettings.parseError')}</p>
      ) : (
        rows.length > 0 && (
          <details className="group group-spaced settings-disclosure">
            <summary className="row">{t('chamberSettings.configDetails')}</summary>
            <ul className="disclosure-list">
              {rows.map((row) => (
                <li key={row.key}>
                  <div className="row">
                    <span className="row-key">{row.key}</span>
                    <span className={`row-value is-wrap${row.kind === 'scalar' ? ' is-mono' : ''}`}>
                      {row.value}
                    </span>
                  </div>
                </li>
              ))}
            </ul>
          </details>
        )
      )}
    </>
  )
}
