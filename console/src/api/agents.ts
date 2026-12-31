import type { WorkerAgentInfo } from './types'

/**
 * Fallback agent commands the Console offers in its runner dropdowns when
 * talking to an older hub that does not advertise `worker_agents`. Mirrors
 * the built-in runners `resolve_agent` in `src/agent.rs` knows how to launch,
 * minus `mock`.
 */
export const AGENT_CHOICES = ['pi', 'agy', 'opencode', 'codex', 'kimi'] as const

export interface AgentSelectOption {
  value: string
  label: string
}

/**
 * Parse a hub's `worker_agents` discovery list safely, dropping malformed or
 * duplicate entries.
 */
export function parseWorkerAgents(raw: unknown): WorkerAgentInfo[] {
  if (!Array.isArray(raw)) return []
  const out: WorkerAgentInfo[] = []
  const seen = new Set<string>()
  for (const item of raw) {
    if (!item || typeof item !== 'object') continue
    const obj = item as Record<string, unknown>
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
      configured: obj.configured === true,
    })
  }
  return out
}

/**
 * The dropdown's options for a field currently holding `current` (legacy
 * bare-string helper).
 */
export function agentOptions(current: string): string[] {
  const value = current.trim()
  const known: string[] = [...AGENT_CHOICES]
  if (value === '' || known.includes(value)) return known
  return [value, ...known]
}

/**
 * Build labeled `<select>` options from server-advertised `worker_agents` (or
 * fall back to `AGENT_CHOICES` when talking to an older hub), always keeping a
 * custom saved command selectable at the top.
 */
export function workerAgentSelectOptions(
  current: string,
  profiles?: WorkerAgentInfo[],
): AgentSelectOption[] {
  const value = current.trim()
  const base: AgentSelectOption[] =
    profiles && profiles.length > 0
      ? profiles.map((p) => ({
          value: p.id,
          label: p.configured && p.name && p.name !== p.id ? p.name : p.id,
        }))
      : AGENT_CHOICES.map((agent) => ({ value: agent, label: agent }))

  if (value === '' || base.some((opt) => opt.value === value)) return base
  return [{ value, label: value }, ...base]
}
