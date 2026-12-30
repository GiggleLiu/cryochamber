import { beforeEach, describe, expect, test } from 'vitest'
import type { VoiceAgentInfo } from '../api/types'
import {
  clearAllVoiceAgentPrefs,
  formatVoiceAgentLanguage,
  formatVoiceAgentLanguages,
  formatVoiceAgentOptionLabel,
  loadVoiceAgentPref,
  parseVoiceAgents,
  pickSuitedVoiceAgent,
  preferredClientLanguages,
  resolveVoiceAgent,
  saveVoiceAgentPref,
} from './voiceAgent'

const AGENTS: VoiceAgentInfo[] = [
  {
    id: 'doubao-zh',
    name: 'Doubao',
    provider: 'doubao-seed-realtime',
    languages: ['zh-CN', 'zh'],
    default: true,
  },
  {
    id: 'qwen-en',
    name: 'Jennifer',
    provider: 'qwen-omni-realtime',
    languages: ['en'],
    default: false,
  },
  {
    id: 'cantonese',
    name: 'Cantonese',
    provider: 'qwen-omni-realtime',
    languages: ['zh-HK'],
    default: false,
  },
]

beforeEach(() => {
  localStorage.clear()
})

describe('voiceAgent language matching & preferences', () => {
  test('picks exact regional tag, bare primary tag, shared primary subtag, and falls back to server default', () => {
    expect(pickSuitedVoiceAgent(AGENTS, ['zh-HK'])?.id).toBe('cantonese')
    expect(pickSuitedVoiceAgent(AGENTS, ['en-US'])?.id).toBe('qwen-en')
    expect(pickSuitedVoiceAgent(AGENTS, ['zh-TW', 'en-US'])?.id).toBe('doubao-zh')
    expect(pickSuitedVoiceAgent(AGENTS, ['ja-JP', 'en-GB'])?.id).toBe('qwen-en')
    // Unmatched language falls back to the server's default agent.
    expect(pickSuitedVoiceAgent(AGENTS, ['fr-FR'])?.id).toBe('doubao-zh')
    expect(pickSuitedVoiceAgent(AGENTS, [])?.id).toBe('doubao-zh')
  })

  test('explicit Console language preference takes priority over navigator languages', () => {
    const langs = preferredClientLanguages('en', ['zh-CN', 'en-US'])
    expect(langs).toEqual(['en', 'zh-CN', 'en-US'])
    expect(pickSuitedVoiceAgent(AGENTS, langs)?.id).toBe('qwen-en')

    // Auto languagePref does not inject synthetic fallback languages.
    expect(preferredClientLanguages('', ['ja-JP'])).toEqual(['ja-JP'])
    expect(pickSuitedVoiceAgent(AGENTS, preferredClientLanguages('', ['ja-JP']))?.id).toBe(
      'doubao-zh',
    )
  })

  test('resolveVoiceAgent honors explicit preference and falls back to Auto on stale ID', () => {
    const explicit = resolveVoiceAgent(AGENTS, 'qwen-en', ['zh-CN'])
    expect(explicit.isAuto).toBe(false)
    expect(explicit.agent?.id).toBe('qwen-en')
    expect(explicit.autoAgent?.id).toBe('doubao-zh')

    const auto = resolveVoiceAgent(AGENTS, '', ['en-US'])
    expect(auto.isAuto).toBe(true)
    expect(auto.agent?.id).toBe('qwen-en')

    const stale = resolveVoiceAgent(AGENTS, 'deleted-agent', ['en-US'])
    expect(stale.isAuto).toBe(true)
    expect(stale.agent?.id).toBe('qwen-en')
  })

  test('persists preferences per hub and clears cleanly', () => {
    expect(loadVoiceAgentPref('')).toBe('')
    saveVoiceAgentPref('', 'qwen-en')
    saveVoiceAgentPref('hub-1', 'doubao-zh')
    expect(loadVoiceAgentPref('')).toBe('qwen-en')
    expect(loadVoiceAgentPref('hub-1')).toBe('doubao-zh')

    saveVoiceAgentPref('', '')
    expect(loadVoiceAgentPref('')).toBe('')
    expect(loadVoiceAgentPref('hub-1')).toBe('doubao-zh')

    clearAllVoiceAgentPrefs()
    expect(loadVoiceAgentPref('hub-1')).toBe('')
  })

  test('parses wire voice agents safely and formats native language badges', () => {
    const parsed = parseVoiceAgents([
      { id: 'a1', name: 'A1', provider: 'qwen', languages: ['en', 'zh-CN'], default: true },
      { id: 'a1', name: 'Dup', provider: 'qwen', languages: ['en'] },
      { id: '', name: 'Bad' },
      null,
    ])
    expect(parsed).toEqual([
      { id: 'a1', name: 'A1', provider: 'qwen', languages: ['en', 'zh-CN'], default: true },
    ])
    expect(formatVoiceAgentLanguage('zh-CN')).toBe('中文')
    expect(formatVoiceAgentLanguage('zh-HK')).toBe('粵語')
    expect(formatVoiceAgentLanguage('en-US')).toBe('English')
    expect(formatVoiceAgentLanguages(['zh-CN', 'zh', 'en-US'])).toBe('中文 / English')
    expect(formatVoiceAgentOptionLabel(AGENTS[1])).toBe('Jennifer (English)')
  })
})
