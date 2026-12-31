import { beforeEach, describe, expect, test } from 'vitest'
import type { VoiceAgentInfo } from '../api/types'
import {
  clearAllVoiceAgentPrefs,
  clearVoiceAgentPref,
  clearVoiceAgentPrefsForHub,
  formatVoiceAgentLanguage,
  formatVoiceAgentLanguages,
  formatVoiceAgentOptionLabel,
  loadAllVoiceAgentPrefs,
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

  test('persists preferences per chamber and clears cleanly', () => {
    expect(loadVoiceAgentPref('cham-a')).toBe('')
    saveVoiceAgentPref('cham-a', 'qwen-en')
    saveVoiceAgentPref('cham-b', 'doubao-zh')
    saveVoiceAgentPref('deadbeef:cham-a', 'cantonese')
    saveVoiceAgentPref('deadbeef:cham-b', 'qwen-en')
    saveVoiceAgentPref('cafebabe:cham-a', 'doubao-zh')

    expect(loadVoiceAgentPref('cham-a')).toBe('qwen-en')
    expect(loadVoiceAgentPref('cham-b')).toBe('doubao-zh')
    expect(loadVoiceAgentPref('deadbeef:cham-a')).toBe('cantonese')
    expect(loadVoiceAgentPref('deadbeef:cham-b')).toBe('qwen-en')
    expect(loadVoiceAgentPref('cafebabe:cham-a')).toBe('doubao-zh')
    expect(loadAllVoiceAgentPrefs()).toEqual({ 'cham-a': 'qwen-en', 'cham-b': 'doubao-zh' })
    expect(loadAllVoiceAgentPrefs(['deadbeef'])).toEqual({
      'deadbeef:cham-a': 'cantonese',
      'deadbeef:cham-b': 'qwen-en',
    })

    saveVoiceAgentPref('cham-a', '')
    expect(loadVoiceAgentPref('cham-a')).toBe('')
    expect(loadVoiceAgentPref('cham-b')).toBe('doubao-zh')

    clearVoiceAgentPref('cham-b')
    expect(loadVoiceAgentPref('cham-b')).toBe('')

    clearVoiceAgentPrefsForHub('deadbeef')
    expect(loadVoiceAgentPref('deadbeef:cham-a')).toBe('')
    expect(loadVoiceAgentPref('deadbeef:cham-b')).toBe('')
    expect(loadVoiceAgentPref('cafebabe:cham-a')).toBe('doubao-zh')

    clearAllVoiceAgentPrefs()
    expect(loadVoiceAgentPref('cafebabe:cham-a')).toBe('')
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
