import { workerAgentSelectOptions } from '../api/agents'
import type { WorkerAgentInfo } from '../api/types'

/**
 * The runner dropdown, shared by the host-wide default in Settings, New
 * Chamber, and one chamber's own settings. Uses server-advertised
 * `worker_agents` profiles when provided (falling back to `AGENT_CHOICES` on
 * older hubs), while preserving any custom saved command.
 */
export function AgentSelect({
  label,
  value,
  agents,
  disabled,
  onChange,
}: {
  label: string
  value: string
  agents?: WorkerAgentInfo[]
  disabled?: boolean
  onChange: (agent: string) => void
}) {
  return (
    <label className="row">
      {label}
      <select
        className="row-input is-select"
        aria-label={label}
        value={value}
        disabled={disabled}
        onChange={(event) => onChange(event.target.value)}
      >
        {value === '' && <option value="">—</option>}
        {workerAgentSelectOptions(value, agents).map((opt) => (
          <option key={opt.value} value={opt.value}>
            {opt.label}
          </option>
        ))}
      </select>
    </label>
  )
}
