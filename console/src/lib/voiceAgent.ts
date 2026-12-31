/**
 * Client-side voice agent discovery parsing, BCP-47 language matching,
 * self-identifying language formatting, and per-chamber preference persistence.
 */

import type { VoiceAgentInfo } from '../api/types'
import { splitChamberKey } from './hubKeys'
import type { LanguagePref } from './i18n'

export const VOICE_AGENT_PREF_PREFIX = 'agent-console.voice-agent.chamber.'
const LEGACY_VOICE_AGENT_PREF_PREFIX = 'agent-console.voice-agent.'

function prefStorageKey(chamberId: string): string {
  return `${VOICE_AGENT_PREF_PREFIX}${chamberId.trim() || 'default'}`
}

export function loadVoiceAgentPref(chamberId: string): string {
  try {
    return (localStorage.getItem(prefStorageKey(chamberId)) ?? '').trim()
  } catch {
    return ''
  }
}

/** Hydrate persisted per-chamber voice model preferences once at session/hub
 * boot. Pass `hubIds` in app mode to load only chambers belonging to those
 * hubs; omit in browser mode to load only single-hub chamber keys. */
export function loadAllVoiceAgentPrefs(hubIds?: readonly string[]): Record<string, string> {
  const out: Record<string, string> = {}
  const allowedHubs = hubIds ? new Set(hubIds) : null
  try {
    for (const key of Object.keys(localStorage)) {
      if (!key.startsWith(VOICE_AGENT_PREF_PREFIX)) continue
      const chamberId = key.slice(VOICE_AGENT_PREF_PREFIX.length)
      if (!chamberId || chamberId === 'default') continue
      const hubId = splitChamberKey(chamberId).hubId
      if (allowedHubs ? !allowedHubs.has(hubId) : hubId !== '') continue
      const value = (localStorage.getItem(key) ?? '').trim()
      if (value) out[chamberId] = value
    }
  } catch {
    /* storage unavailable */
  }
  return out
}

export function saveVoiceAgentPref(chamberId: string, agentId: string): void {
  const trimmed = agentId.trim()
  try {
    if (trimmed) localStorage.setItem(prefStorageKey(chamberId), trimmed)
    else localStorage.removeItem(prefStorageKey(chamberId))
  } catch {
    /* storage unavailable: preference still applies for this session */
  }
}

export function clearVoiceAgentPref(chamberId: string): void {
  try {
    localStorage.removeItem(prefStorageKey(chamberId))
  } catch {
    /* storage unavailable */
  }
}

export function clearVoiceAgentPrefsForHub(hubId: string): void {
  if (!hubId) return
  const prefix = `${VOICE_AGENT_PREF_PREFIX}${hubId}:`
  try {
    for (const key of Object.keys(localStorage)) {
      if (key.startsWith(prefix)) localStorage.removeItem(key)
    }
  } catch {
    /* storage unavailable */
  }
}

export function clearAllVoiceAgentPrefs(): void {
  try {
    for (const key of Object.keys(localStorage)) {
      if (key.startsWith(LEGACY_VOICE_AGENT_PREF_PREFIX)) localStorage.removeItem(key)
    }
  } catch {
    /* storage unavailable */
  }
}

export function parseVoiceAgent(raw: unknown): VoiceAgentInfo | null {
  if (!raw || typeof raw !== 'object') return null
  const r = raw as Record<string, unknown>
  const id = typeof r.id === 'string' ? r.id.trim() : ''
  if (!id) return null
  const name = typeof r.name === 'string' && r.name.trim() ? r.name.trim() : id
  const provider = typeof r.provider === 'string' ? r.provider.trim() : ''
  const languages = Array.isArray(r.languages)
    ? r.languages
        .filter((l): l is string => typeof l === 'string')
        .map((l) => l.trim())
        .filter(Boolean)
    : []
  return {
    id,
    name,
    provider,
    languages,
    default: r.default === true,
  }
}

export function parseVoiceAgents(raw: unknown): VoiceAgentInfo[] {
  if (!Array.isArray(raw)) return []
  const seen = new Set<string>()
  const out: VoiceAgentInfo[] = []
  for (const item of raw) {
    const parsed = parseVoiceAgent(item)
    if (!parsed || seen.has(parsed.id)) continue
    seen.add(parsed.id)
    out.push(parsed)
  }
  return out
}

function normLangTag(tag: string): string {
  return tag.trim().toLowerCase().replace(/_/g, '-')
}

function primarySubtag(tag: string): string {
  const norm = normLangTag(tag)
  if (!norm) return ''
  const primary = norm.split('-')[0]
  if (primary === 'chinese') return 'zh'
  if (primary === 'english') return 'en'
  return primary
}

/** Ordered BCP-47 language preferences for automatic voice agent selection.
 * An explicit Console UI language (`'en'` or `'zh'`) takes top priority ahead
 * of browser/OS `navigator.languages`. Auto (`''`) uses only actual browser/OS
 * languages so unmatched locales fall back to the hub's default agent. */
export function preferredClientLanguages(
  languagePref: LanguagePref,
  navLanguages?: readonly string[],
): string[] {
  const browser =
    navLanguages !== undefined
      ? [...navLanguages]
      : typeof navigator !== 'undefined'
        ? navigator.languages && navigator.languages.length > 0
          ? [...navigator.languages]
          : navigator.language
            ? [navigator.language]
            : []
        : []
  const raw = languagePref === 'en' || languagePref === 'zh' ? [languagePref, ...browser] : browser
  const seen = new Set<string>()
  const out: string[] = []
  for (const lang of raw) {
    const norm = normLangTag(lang)
    if (!norm || seen.has(norm)) continue
    seen.add(norm)
    out.push(lang.trim())
  }
  return out
}

function pickBestCandidate(matches: readonly VoiceAgentInfo[]): VoiceAgentInfo {
  return matches.find((a) => a.default === true) ?? matches[0]
}

/** Pick the most suitable voice agent from `agents` for `preferredLangs`.
 * Precedence for each preferred user language in priority order:
 * 1. Exact full BCP-47 tag match (e.g. `zh-hk` === `zh-hk`)
 * 2. Agent bare primary language match (e.g. user `en-US` → agent `en`)
 * 3. Shared primary language subtag (e.g. user `en-US` → agent `en-GB`)
 * Ties prefer the server's `default` agent, then config order.
 * If no language matches, returns the server's `default` agent or `agents[0]`. */
export function pickSuitedVoiceAgent(
  agents: readonly VoiceAgentInfo[],
  preferredLangs: readonly string[],
): VoiceAgentInfo | null {
  if (agents.length === 0) return null
  if (agents.length === 1) return agents[0]

  for (const userLang of preferredLangs) {
    const uNorm = normLangTag(userLang)
    const uPrimary = primarySubtag(userLang)
    if (!uNorm || !uPrimary) continue

    const exact = agents.filter((a) => a.languages.some((l) => normLangTag(l) === uNorm))
    if (exact.length > 0) return pickBestCandidate(exact)

    const barePrimary = agents.filter((a) => a.languages.some((l) => normLangTag(l) === uPrimary))
    if (barePrimary.length > 0) return pickBestCandidate(barePrimary)

    const sharedPrimary = agents.filter((a) =>
      a.languages.some((l) => primarySubtag(l) === uPrimary),
    )
    if (sharedPrimary.length > 0) return pickBestCandidate(sharedPrimary)
  }

  return pickBestCandidate(agents)
}

/** Resolve the effective voice agent for a hub given an optional explicit user
 * preference (`prefAgentId`, empty string for Auto) and client languages. */
export function resolveVoiceAgent(
  agents: readonly VoiceAgentInfo[],
  prefAgentId: string,
  preferredLangs: readonly string[],
): {
  agent: VoiceAgentInfo | null
  autoAgent: VoiceAgentInfo | null
  isAuto: boolean
} {
  const autoAgent = pickSuitedVoiceAgent(agents, preferredLangs)
  const trimmedPref = prefAgentId.trim()
  if (trimmedPref) {
    const explicit = agents.find((a) => a.id === trimmedPref)
    if (explicit) {
      return { agent: explicit, autoAgent, isAuto: false }
    }
  }
  return { agent: autoAgent, autoAgent, isAuto: true }
}

/** Self-identifying native language label legible across UI locales. */
export function formatVoiceAgentLanguage(tag: string): string {
  const norm = normLangTag(tag)
  if (!norm) return ''
  if (norm === 'zh-hk' || norm === 'yue' || norm.startsWith('yue-')) return '粵語'
  if (norm === 'zh-tw' || norm.startsWith('zh-hant')) return '繁中'
  if (norm === 'zh' || norm.startsWith('zh-')) return '中文'
  if (norm === 'en' || norm.startsWith('en-')) return 'English'
  if (norm === 'ja' || norm.startsWith('ja-')) return '日本語'
  if (norm === 'ko' || norm.startsWith('ko-')) return '한국어'
  return tag.trim().toUpperCase()
}

export function formatVoiceAgentLanguages(languages: readonly string[]): string {
  const labels: string[] = []
  for (const tag of languages) {
    const label = formatVoiceAgentLanguage(tag)
    if (label && !labels.includes(label)) labels.push(label)
  }
  return labels.join(' / ')
}

export function formatVoiceAgentOptionLabel(agent: VoiceAgentInfo): string {
  const langs = formatVoiceAgentLanguages(agent.languages)
  return langs ? `${agent.name} (${langs})` : agent.name
}
