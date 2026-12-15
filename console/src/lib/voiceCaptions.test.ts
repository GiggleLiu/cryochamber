import { describe, it, expect } from 'vitest'
import {
  applyVoiceBargeIn,
  applyVoiceCaption,
  applyVoicePhaseToCaptions,
} from './voiceCaptions'
import type { VoiceCaption } from './voiceSession'

function seqIds() {
  let n = 0
  return () => `cap-${++n}`
}

describe('voiceCaptions reducer', () => {
  it('merges late user ASR final in place while agent is streaming without duplicating either turn', () => {
    const id = seqIds()
    let caps: VoiceCaption[] = []

    // Exact interleaved Doubao sequence reported in production:
    caps = applyVoiceCaption(caps, 'user', '你给我大概简单介绍一下。这个项目', false, id)
    caps = applyVoicePhaseToCaptions(caps, 'speaking')
    caps = applyVoiceCaption(
      caps,
      'agent',
      '简单说，它专门给里德堡原子阵列科研用，自带 28 种',
      false,
      id,
    )
    // Late user final arrives mid-sentence while agent is still streaming:
    caps = applyVoiceCaption(caps, 'user', '你给我大概简单介绍一下这个项目。', true, id)
    // Agent finishes streaming and sends final:
    caps = applyVoiceCaption(
      caps,
      'agent',
      '简单说，它专门给里德堡原子阵列科研用，自带 28 种原子离子的数据库。',
      true,
      id,
    )
    caps = applyVoicePhaseToCaptions(caps, 'listening')

    expect(caps).toEqual([
      {
        id: 'cap-1',
        speaker: 'user',
        text: '你给我大概简单介绍一下这个项目。',
        final: true,
      },
      {
        id: 'cap-2',
        speaker: 'agent',
        text: '简单说，它专门给里德堡原子阵列科研用，自带 28 种原子离子的数据库。',
        final: true,
      },
    ])
  })

  it('closes unfinalized Turn 1 user caption on listening so Turn 2 never overwrites Turn 1', () => {
    const id = seqIds()
    let caps: VoiceCaption[] = []

    caps = applyVoiceCaption(caps, 'user', '介绍一下项目', false, id)
    caps = applyVoicePhaseToCaptions(caps, 'speaking')
    caps = applyVoiceCaption(caps, 'agent', '好的，这是一个原子结构计算工具。', true, id)
    // Doubao omits UserTranscript final for Turn 1 and transitions back to listening:
    caps = applyVoicePhaseToCaptions(caps, 'listening')

    // Turn 2 starts:
    caps = applyVoiceCaption(caps, 'user', '一分钟之后给我打电话。', false, id)

    expect(caps).toHaveLength(3)
    expect(caps[0]).toMatchObject({ speaker: 'user', text: '介绍一下项目', final: true })
    expect(caps[1]).toMatchObject({
      speaker: 'agent',
      text: '好的，这是一个原子结构计算工具。',
      final: true,
    })
    expect(caps[2]).toMatchObject({
      speaker: 'user',
      text: '一分钟之后给我打电话。',
      final: false,
    })
  })

  it('marks agent interrupted on barge-in even if new user partial arrived first, and keeps barge-in partial open', () => {
    const id = seqIds()
    let caps: VoiceCaption[] = []

    caps = applyVoiceCaption(caps, 'user', '介绍一下', true, id)
    caps = applyVoiceCaption(caps, 'agent', '它是一个纯 Rust 写的', false, id)
    // User barges in and ASR partial arrives slightly ahead of barge_in + listening:
    caps = applyVoiceCaption(caps, 'user', '等一下', false, id)
    caps = applyVoiceBargeIn(caps)
    caps = applyVoicePhaseToCaptions(caps, 'listening')
    caps = applyVoiceCaption(caps, 'user', '等一下，直接说重点。', true, id)

    expect(caps).toEqual([
      { id: 'cap-1', speaker: 'user', text: '介绍一下', final: true },
      {
        id: 'cap-2',
        speaker: 'agent',
        text: '它是一个纯 Rust 写的',
        final: true,
        interrupted: true,
      },
      { id: 'cap-3', speaker: 'user', text: '等一下，直接说重点。', final: true },
    ])
  })

  it('keeps agent caption intact when a pasted user note arrives mid-speech', () => {
    const id = seqIds()
    let caps: VoiceCaption[] = []

    caps = applyVoiceCaption(caps, 'agent', '前半句', false, id)
    caps = applyVoiceCaption(caps, 'user', 'src/lib.rs', true, id)
    caps = applyVoiceCaption(caps, 'agent', '，后半句。', false, id)
    caps = applyVoiceCaption(caps, 'agent', '前半句，后半句。', true, id)

    expect(caps).toEqual([
      { id: 'cap-1', speaker: 'agent', text: '前半句，后半句。', final: true },
      { id: 'cap-2', speaker: 'user', text: 'src/lib.rs', final: true },
    ])
  })

  it('distinguishes leading-char ASR correction from an unrelated barge-in final', () => {
    const id = seqIds()
    let caps: VoiceCaption[] = []

    // Leading homophone correction ("您给我..." -> "你给我...") still updates in place:
    caps = applyVoiceCaption(caps, 'user', '您给我介绍一下项目', false, id)
    caps = applyVoiceCaption(caps, 'agent', '好的，', false, id)
    caps = applyVoiceCaption(caps, 'user', '你给我介绍一下项目。', true, id)
    expect(caps).toEqual([
      { id: 'cap-1', speaker: 'user', text: '你给我介绍一下项目。', final: true },
      { id: 'cap-2', speaker: 'agent', text: '好的，', final: false },
    ])

    // Unrelated short barge-in final while prior user caption is still open appends a new bubble:
    let caps2: VoiceCaption[] = []
    caps2 = applyVoiceCaption(caps2, 'user', '介绍一下项目', false, id)
    caps2 = applyVoiceCaption(caps2, 'agent', '好的，这是一个', false, id)
    caps2 = applyVoiceCaption(caps2, 'user', '停', true, id)
    expect(caps2).toEqual([
      { id: 'cap-3', speaker: 'user', text: '介绍一下项目', final: true },
      { id: 'cap-4', speaker: 'agent', text: '好的，这是一个', final: false },
      { id: 'cap-5', speaker: 'user', text: '停', final: true },
    ])
  })

  it('does not let an unrelated English barge-in word overwrite a preceding user sentence', () => {
    const id = seqIds()
    let caps: VoiceCaption[] = []

    caps = applyVoiceCaption(caps, 'user', 'please explain the project', false, id)
    caps = applyVoicePhaseToCaptions(caps, 'speaking')
    caps = applyVoiceCaption(caps, 'agent', 'let me start', false, id)
    caps = applyVoiceCaption(caps, 'user', 'stop', false, id)
    caps = applyVoiceBargeIn(caps)
    caps = applyVoicePhaseToCaptions(caps, 'listening')
    caps = applyVoiceCaption(caps, 'user', 'stop now', true, id)

    expect(caps).toEqual([
      { id: 'cap-1', speaker: 'user', text: 'please explain the project', final: true },
      { id: 'cap-2', speaker: 'agent', text: 'let me start', final: true, interrupted: true },
      { id: 'cap-3', speaker: 'user', text: 'stop now', final: true },
    ])
  })

  it('keeps an open agent bubble unified across multiple pasted notes', () => {
    const id = seqIds()
    let caps: VoiceCaption[] = []

    caps = applyVoiceCaption(caps, 'agent', 'First part', false, id)
    caps = applyVoiceCaption(caps, 'user', 'note-1.md', true, id)
    caps = applyVoiceCaption(caps, 'user', 'note-2.md', true, id)
    caps = applyVoiceCaption(caps, 'agent', ' and second part.', false, id)
    caps = applyVoiceCaption(caps, 'agent', 'First part and second part.', true, id)

    expect(caps).toEqual([
      { id: 'cap-1', speaker: 'agent', text: 'First part and second part.', final: true },
      { id: 'cap-2', speaker: 'user', text: 'note-1.md', final: true },
      { id: 'cap-3', speaker: 'user', text: 'note-2.md', final: true },
    ])
  })

  it('closes an open user turn after a speaking->listening cycle even without agent text', () => {
    const id = seqIds()
    let caps: VoiceCaption[] = []

    caps = applyVoiceCaption(caps, 'user', 'first question', false, id)
    caps = applyVoicePhaseToCaptions(caps, 'speaking')
    caps = applyVoicePhaseToCaptions(caps, 'listening')
    caps = applyVoiceCaption(caps, 'user', 'second question', true, id)

    expect(caps).toEqual([
      { id: 'cap-1', speaker: 'user', text: 'first question', final: true },
      { id: 'cap-2', speaker: 'user', text: 'second question', final: true },
    ])
  })

  it('does not let a user barge-in overwrite an open user caption during audio-only agent speech', () => {
    const id = seqIds()
    let caps: VoiceCaption[] = []

    caps = applyVoiceCaption(caps, 'user', 'tell me about this', false, id)
    caps = applyVoicePhaseToCaptions(caps, 'speaking')
    caps = applyVoiceCaption(caps, 'user', 'stop', false, id)
    caps = applyVoiceBargeIn(caps)
    caps = applyVoicePhaseToCaptions(caps, 'listening')
    caps = applyVoiceCaption(caps, 'user', 'stop now', true, id)

    expect(caps).toEqual([
      { id: 'cap-1', speaker: 'user', text: 'tell me about this', final: true },
      { id: 'cap-2', speaker: 'user', text: 'stop now', final: true },
    ])
  })
})
