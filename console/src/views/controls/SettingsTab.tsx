import type { ChamberStatus } from '../../api/hubClient'
import { useI18n } from '../../lib/i18n'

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
 * Room/storage settings inside `⋯` Chamber Settings: attached project folders
 * (read-only) and non-default `cryo.toml` config details. Agent runner, Voice
 * model, and Diagnostics (`agent.log`) live under the Top Status menu's
 * `Agent settings` fold instead.
 */
export function SettingsTab({ status }: { status: ChamberStatus }) {
  const { t } = useI18n()

  if (!status.has_config) {
    return <p className="tab-empty">{t('chamberSettings.noConfig')}</p>
  }

  const projectDirs = (status.project_dirs ?? []).filter((d) => d.trim().length > 0)
  const rows = status.settings_rows.filter(isVisibleConfigRow)

  return (
    <>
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
