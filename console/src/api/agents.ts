import type { WorkerAgentInfo } from './types'

export interface AgentSelectOption {
  value: string
  label: string
}

/**
 * Parse a hub's `worker_agents` discovery list safely, keeping ONLY explicitly
 * server-configured profiles (`configured === true`) so older hubs' auto-scanned
 * PATH runners never leak into the switcher dropdown.
 */
export function parseWorkerAgents(raw: unknown): WorkerAgentInfo[] {
  if (!Array.isArray(raw)) return []
  const out: WorkerAgentInfo[] = []
  const seen = new Set<string>()
  for (const item of raw) {
    if (!item || typeof item !== 'object') continue
    const obj = item as Record<string, unknown>
    if (obj.configured !== true) continue
    const id = typeof obj.id === 'string' ? obj.id.trim() : ''
    if (!id || seen.has(id)) continue
    seen.add(id)
    const name = typeof obj.name === 'string' && obj.name.trim() ? obj.name.trim() : id
    const runner = typeof obj.runner === 'string' && obj.runner.trim() ? obj.runner.trim() : id
    out.push({
      id,
      name,
      runner,
      default: obj.default === true,
      configured: true,
    })
  }
  return out
}

/** Return only explicitly server-configured worker profiles. */
export function configuredWorkerAgents(profiles?: WorkerAgentInfo[]): WorkerAgentInfo[] {
  return (profiles ?? []).filter((p) => p.configured)
}

/** Human-readable display label for a saved chamber worker agent spec or
 * configured `profile:<id>` entry. */
export function formatWorkerAgentLabel(value: string, profiles?: WorkerAgentInfo[]): string {
  const trimmed = value.trim()
  if (!trimmed) return '—'
  const match = configuredWorkerAgents(profiles).find((p) => p.id === trimmed)
  if (match) return match.name && match.name !== match.id ? match.name : match.id
  if (trimmed.startsWith('profile:')) return trimmed.slice('profile:'.length) || trimmed
  return trimmed
}

/**
 * Build labeled `<select>` options strictly from server-configured
 * `worker_agents` profiles, keeping a chamber's existing custom/legacy command
 * selectable at the top when it is not yet one of the configured profiles.
 */
export function workerAgentSelectOptions(
  current: string,
  profiles?: WorkerAgentInfo[],
): AgentSelectOption[] {
  const value = current.trim()
  const configured = configuredWorkerAgents(profiles)
  const base: AgentSelectOption[] = configured.map((p) => ({
    value: p.id,
    label: p.name && p.name !== p.id ? p.name : p.id,
  }))

  if (value === '' || base.some((opt) => opt.value === value)) return base
  return [{ value, label: formatWorkerAgentLabel(value, configured) }, ...base]
}
