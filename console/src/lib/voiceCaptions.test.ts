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

/** Strip internal reducer lifecycle markers when asserting visible caption state. */
function visibleCaptions(caps: VoiceCaption[]) {
  return caps.map(
    ({ closeOnListen: _cl, autoClosed: _ac, autoClosedAtMs: _at, strictBaseline: _sb, ...rest }) =>
      rest,
  )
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
    expect(visibleCaptions(caps2)).toEqual([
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

    expect(visibleCaptions(caps)).toEqual([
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

    expect(visibleCaptions(caps)).toEqual([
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

    expect(visibleCaptions(caps)).toEqual([
      { id: 'cap-1', speaker: 'user', text: 'tell me about this', final: true },
      { id: 'cap-2', speaker: 'user', text: 'stop now', final: true },
    ])
  })

  it('refines auto-closed user caption in place when Doubao final arrives after listening (exact MQDT race)', () => {
    const id = seqIds()
    let caps: VoiceCaption[] = []

    caps = applyVoiceCaption(caps, 'agent', 'fugu里MQDT分两种用法：适合二价原子比如88Sr。', true, id)
    caps = applyVoiceCaption(caps, 'user', '而是和2价原子，对吧？OK', false, id)
    caps = applyVoicePhaseToCaptions(caps, 'speaking')
    caps = applyVoiceCaption(
      caps,
      'agent',
      '那你要不要我直接跑一条二价Sr的MQDT示例，看和文献能级的吻合度？',
      true,
      id,
    )
    // Fast 12x realtime TTS burst sends `listening` BEFORE Doubao's ASR completed arrives:
    caps = applyVoicePhaseToCaptions(caps, 'listening')
    caps = applyVoiceCaption(caps, 'user', '是是核二价原子，对吧？OK。', true, id)

    expect(caps).toEqual([
      { id: 'cap-1', speaker: 'agent', text: 'fugu里MQDT分两种用法：适合二价原子比如88Sr。', final: true },
      { id: 'cap-2', speaker: 'user', text: '是是核二价原子，对吧？OK。', final: true },
      {
        id: 'cap-3',
        speaker: 'agent',
        text: '那你要不要我直接跑一条二价Sr的MQDT示例，看和文献能级的吻合度？',
        final: true,
      },
    ])
  })

  it('collapses greeting echo-prefix-trimmed ASR revision when provisional or utteranceId-bound, without destroying distinct finals', () => {
    const id = seqIds()

    // 1. Provisional hypothesis refined by echo-prefix-trimmed final -> updates in place.
    let caps: VoiceCaption[] = []
    caps = applyVoiceCaption(
      caps,
      'user',
      '你好，我是 FUGU 项目的，你能看到我们之前对话吗',
      false,
      id,
    )
    caps = applyVoiceCaption(caps, 'user', '你能看到我们之前的对话吗？', true, id)
    caps = applyVoiceCaption(caps, 'agent', '能看到，咱们之前几次通话记录都在。', true, id)
    expect(caps).toEqual([
      { id: 'cap-1', speaker: 'user', text: '你能看到我们之前的对话吗？', final: true },
      { id: 'cap-2', speaker: 'agent', text: '能看到，咱们之前几次通话记录都在。', final: true },
    ])

    // 2. Finalized revision sharing the *same* provider `utteranceId` -> updates in place.
    let capsById: VoiceCaption[] = []
    capsById = applyVoiceCaption(
      capsById,
      'user',
      '你好，我是 FUGU 项目的，你能看到我们之前对话吗',
      true,
      id,
      false,
      'utt-1',
    )
    capsById = applyVoiceCaption(
      capsById,
      'user',
      '你能看到我们之前的对话吗？',
      true,
      id,
      false,
      'utt-1',
    )
    expect(capsById).toEqual([
      {
        id: 'cap-3',
        speaker: 'user',
        text: '你能看到我们之前的对话吗？',
        final: true,
        utteranceId: 'utt-1',
      },
    ])

    // 3. P0-1: Distinct unidentified already-finalized caller statements MUST NEVER overwrite each other.
    let capsDistinct: VoiceCaption[] = []
    capsDistinct = applyVoiceCaption(capsDistinct, 'user', 'Do not deploy.', true, id)
    capsDistinct = applyVoiceCaption(capsDistinct, 'user', 'Deploy!', true, id)
    expect(capsDistinct).toEqual([
      { id: 'cap-4', speaker: 'user', text: 'Do not deploy.', final: true },
      { id: 'cap-5', speaker: 'user', text: 'Deploy!', final: true },
    ])

    let capsDistinct2: VoiceCaption[] = []
    capsDistinct2 = applyVoiceCaption(
      capsDistinct2,
      'user',
      'Please merge the two branches',
      true,
      id,
    )
    capsDistinct2 = applyVoiceCaption(capsDistinct2, 'user', 'the two branches', true, id)
    expect(capsDistinct2).toEqual([
      { id: 'cap-6', speaker: 'user', text: 'Please merge the two branches', final: true },
      { id: 'cap-7', speaker: 'user', text: 'the two branches', final: true },
    ])
  })

  it('prevents cross-turn autoClosed overwrites on similar-prefix or expired follow-ups (P0-2)', () => {
    const id = seqIds()
    const t0 = 10_000

    // "Show logs" -> Agent "Which logs?" -> listening -> "Show costs" must stay distinct.
    let caps: VoiceCaption[] = []
    caps = applyVoiceCaption(caps, 'user', 'Show logs', false, id, false, undefined, t0)
    caps = applyVoicePhaseToCaptions(caps, 'speaking', t0 + 100)
    caps = applyVoiceCaption(caps, 'agent', 'Which logs?', true, id, false, undefined, t0 + 200)
    caps = applyVoicePhaseToCaptions(caps, 'listening', t0 + 300)
    caps = applyVoiceCaption(caps, 'user', 'Show costs', true, id, false, undefined, t0 + 500)
    expect(visibleCaptions(caps)).toEqual([
      { id: 'cap-1', speaker: 'user', text: 'Show logs', final: true },
      { id: 'cap-2', speaker: 'agent', text: 'Which logs?', final: true },
      { id: 'cap-3', speaker: 'user', text: 'Show costs', final: true },
    ])

    // "No" -> Agent -> listening -> "Now show me the test results" must stay distinct.
    let caps2: VoiceCaption[] = []
    caps2 = applyVoiceCaption(caps2, 'user', 'No', false, id, false, undefined, t0)
    caps2 = applyVoicePhaseToCaptions(caps2, 'speaking', t0 + 100)
    caps2 = applyVoiceCaption(caps2, 'agent', 'Understood.', true, id, false, undefined, t0 + 200)
    caps2 = applyVoicePhaseToCaptions(caps2, 'listening', t0 + 300)
    caps2 = applyVoiceCaption(
      caps2,
      'user',
      'Now show me the test results',
      true,
      id,
      false,
      undefined,
      t0 + 500,
    )
    expect(caps2).toHaveLength(3)
    expect(caps2[0].text).toBe('No')
    expect(caps2[2].text).toBe('Now show me the test results')

    // Provisional "Do not deploy to prod" -> Agent -> listening -> "Deploy to prod!" within 4 s must NOT overwrite.
    let capsDnd: VoiceCaption[] = []
    capsDnd = applyVoiceCaption(capsDnd, 'user', 'Do not deploy to prod', false, id, false, undefined, t0)
    capsDnd = applyVoicePhaseToCaptions(capsDnd, 'speaking', t0 + 100)
    capsDnd = applyVoiceCaption(capsDnd, 'agent', 'Holding off.', true, id, false, undefined, t0 + 200)
    capsDnd = applyVoicePhaseToCaptions(capsDnd, 'listening', t0 + 300)
    capsDnd = applyVoiceCaption(capsDnd, 'user', 'Deploy to prod!', true, id, false, undefined, t0 + 500)
    expect(capsDnd).toHaveLength(3)
    expect(capsDnd[0].text).toBe('Do not deploy to prod')
    expect(capsDnd[2].text).toBe('Deploy to prod!')

    // Negation flip: "Do not deploy to prod" -> Agent -> listening -> "Do deploy to prod!" must NOT overwrite.
    let capsFlip: VoiceCaption[] = []
    capsFlip = applyVoiceCaption(capsFlip, 'user', 'Do not deploy to prod', false, id, false, undefined, t0)
    capsFlip = applyVoicePhaseToCaptions(capsFlip, 'speaking', t0 + 100)
    capsFlip = applyVoiceCaption(capsFlip, 'agent', 'Holding off.', true, id, false, undefined, t0 + 200)
    capsFlip = applyVoicePhaseToCaptions(capsFlip, 'listening', t0 + 300)
    capsFlip = applyVoiceCaption(capsFlip, 'user', 'Do deploy to prod!', true, id, false, undefined, t0 + 500)
    expect(capsFlip).toHaveLength(3)
    expect(capsFlip[0].text).toBe('Do not deploy to prod')
    expect(capsFlip[2].text).toBe('Do deploy to prod!')

    // Negation contraction flip ("You mustn't deploy to prod" -> "You must deploy to prod!") rejected,
    // while polarity-preserving contraction ("Do not deploy" -> "Don't deploy") refines in place.
    let capsMustnt: VoiceCaption[] = []
    capsMustnt = applyVoiceCaption(capsMustnt, 'user', "You mustn't deploy to prod", false, id, false, undefined, t0)
    capsMustnt = applyVoicePhaseToCaptions(capsMustnt, 'speaking', t0 + 100)
    capsMustnt = applyVoiceCaption(capsMustnt, 'agent', 'Got it.', true, id, false, undefined, t0 + 200)
    capsMustnt = applyVoicePhaseToCaptions(capsMustnt, 'listening', t0 + 300)
    capsMustnt = applyVoiceCaption(capsMustnt, 'user', 'You must deploy to prod!', true, id, false, undefined, t0 + 500)
    expect(capsMustnt).toHaveLength(3)
    expect(capsMustnt[0].text).toBe("You mustn't deploy to prod")
    expect(capsMustnt[2].text).toBe('You must deploy to prod!')

    let capsContraction: VoiceCaption[] = []
    capsContraction = applyVoiceCaption(capsContraction, 'user', 'Do not deploy', false, id, false, undefined, t0)
    capsContraction = applyVoicePhaseToCaptions(capsContraction, 'speaking', t0 + 100)
    capsContraction = applyVoiceCaption(capsContraction, 'agent', 'Holding off.', true, id, false, undefined, t0 + 200)
    capsContraction = applyVoicePhaseToCaptions(capsContraction, 'listening', t0 + 300)
    capsContraction = applyVoiceCaption(capsContraction, 'user', "Don't deploy", true, id, false, undefined, t0 + 500)
    expect(capsContraction).toHaveLength(2)
    expect(capsContraction[0].text).toBe("Don't deploy")

    // Mixed identified + unidentified: both [A, undefined] and [undefined, B] preserve [A, B].
    let capsMixed: VoiceCaption[] = []
    capsMixed = applyVoiceCaption(capsMixed, 'user', 'Deploy to prod', false, id, false, 'A', t0)
    capsMixed = applyVoiceCaption(capsMixed, 'user', 'Cancel that.', true, id, false, undefined, t0 + 50)
    capsMixed = applyVoiceCaption(capsMixed, 'user', 'Deploy to prod.', true, id, false, 'A', t0 + 100)
    expect(capsMixed.map((c) => [c.utteranceId, c.text])).toEqual([
      ['A', 'Deploy to prod.'],
      [undefined, 'Cancel that.'],
    ])

    let capsMixed2: VoiceCaption[] = []
    capsMixed2 = applyVoiceCaption(capsMixed2, 'user', 'Deploy to prod', false, id, false, undefined, t0)
    capsMixed2 = applyVoiceCaption(capsMixed2, 'user', 'Do not deploy to prod!', true, id, false, 'B', t0 + 50)
    capsMixed2 = applyVoiceCaption(capsMixed2, 'user', 'Deploy to prod.', true, id, false, undefined, t0 + 100)
    expect(capsMixed2.map((c) => [c.utteranceId, c.text])).toEqual([
      [undefined, 'Deploy to prod.'],
      ['B', 'Do not deploy to prod!'],
    ])

    // Mixed-ID antonymous instructions ("Enable" vs "Disable") never merge or reverse order.
    let capsMixedAntonym: VoiceCaption[] = []
    capsMixedAntonym = applyVoiceCaption(capsMixedAntonym, 'user', 'Enable automatic deployment', false, id, false, undefined, t0)
    capsMixedAntonym = applyVoiceCaption(capsMixedAntonym, 'user', 'Disable automatic deployment', true, id, false, 'B', t0 + 50)
    capsMixedAntonym = applyVoiceCaption(capsMixedAntonym, 'user', 'Enable automatic deployment.', true, id, false, undefined, t0 + 100)
    expect(capsMixedAntonym.map((c) => [c.utteranceId, c.text])).toEqual([
      [undefined, 'Enable automatic deployment.'],
      ['B', 'Disable automatic deployment'],
    ])

    let capsMixedAntonym2: VoiceCaption[] = []
    capsMixedAntonym2 = applyVoiceCaption(capsMixedAntonym2, 'user', 'Enable automatic deployment', false, id, false, 'A', t0)
    capsMixedAntonym2 = applyVoicePhaseToCaptions(capsMixedAntonym2, 'speaking', t0 + 50)
    capsMixedAntonym2 = applyVoiceCaption(capsMixedAntonym2, 'agent', 'Enabled.', true, id, false, undefined, t0 + 100)
    capsMixedAntonym2 = applyVoicePhaseToCaptions(capsMixedAntonym2, 'listening', t0 + 150)
    capsMixedAntonym2 = applyVoiceCaption(capsMixedAntonym2, 'user', 'Disable automatic deployment', true, id, false, undefined, t0 + 200)
    capsMixedAntonym2 = applyVoiceCaption(capsMixedAntonym2, 'user', 'Enable automatic deployment.', true, id, false, 'A', t0 + 250)
    expect(capsMixedAntonym2.map((c) => [c.speaker, c.utteranceId, c.text])).toEqual([
      ['user', 'A', 'Enable automatic deployment.'],
      ['agent', undefined, 'Enabled.'],
      ['user', undefined, 'Disable automatic deployment'],
    ])

    // Delayed Turn-0 final arriving AFTER a barge-in cancellation final (unidentified or identified)
    // must refine Turn 0 in place rather than replaying "Deploy to prod." after "Cancel that.".
    for (const cancelId of [undefined, 'B'] as const) {
      let capsCancel: VoiceCaption[] = []
      capsCancel = applyVoiceCaption(capsCancel, 'user', 'Deploy to prod', false, id, false, undefined, t0)
      capsCancel = applyVoicePhaseToCaptions(capsCancel, 'speaking', t0 + 50)
      capsCancel = applyVoiceCaption(capsCancel, 'agent', 'Deploying...', false, id, false, undefined, t0 + 100)
      capsCancel = applyVoiceCaption(capsCancel, 'user', 'Cancel that', false, id, false, cancelId, t0 + 150)
      capsCancel = applyVoiceBargeIn(capsCancel)
      capsCancel = applyVoicePhaseToCaptions(capsCancel, 'listening', t0 + 200)
      capsCancel = applyVoiceCaption(capsCancel, 'user', 'Cancel that.', true, id, false, cancelId, t0 + 250)
      capsCancel = applyVoiceCaption(capsCancel, 'user', 'Deploy to prod.', true, id, false, undefined, t0 + 300)
      expect(capsCancel.map((c) => [c.speaker, c.text])).toEqual([
        ['user', 'Deploy to prod.'],
        ['agent', 'Deploying...'],
        ['user', 'Cancel that.'],
      ])
    }

    // Reverse final order after barge-in: Turn 0 delayed final arrives while "Cancel that" partial is still open.
    let capsCancelRev: VoiceCaption[] = []
    capsCancelRev = applyVoiceCaption(capsCancelRev, 'user', 'Deploy to prod', false, id, false, undefined, t0)
    capsCancelRev = applyVoicePhaseToCaptions(capsCancelRev, 'speaking', t0 + 50)
    capsCancelRev = applyVoiceCaption(capsCancelRev, 'agent', 'Deploying...', false, id, false, undefined, t0 + 100)
    capsCancelRev = applyVoiceCaption(capsCancelRev, 'user', 'Cancel that', false, id, false, undefined, t0 + 150)
    capsCancelRev = applyVoiceBargeIn(capsCancelRev)
    capsCancelRev = applyVoicePhaseToCaptions(capsCancelRev, 'listening', t0 + 200)
    capsCancelRev = applyVoiceCaption(capsCancelRev, 'user', 'Deploy to prod.', true, id, false, undefined, t0 + 250)
    capsCancelRev = applyVoiceCaption(capsCancelRev, 'user', 'Cancel that.', true, id, false, undefined, t0 + 300)
    expect(capsCancelRev.map((c) => [c.speaker, c.text])).toEqual([
      ['user', 'Deploy to prod.'],
      ['agent', 'Deploying...'],
      ['user', 'Cancel that.'],
    ])

    // Unidentified action-verb cancellation ("Start automatic deployment" -> "Stop automatic deployment")
    // must stay distinct and keep [Start, Stop] order when Start's delayed final arrives later.
    let capsStartStop: VoiceCaption[] = []
    capsStartStop = applyVoiceCaption(capsStartStop, 'user', 'Start automatic deployment', false, id, false, undefined, t0)
    capsStartStop = applyVoicePhaseToCaptions(capsStartStop, 'speaking', t0 + 50)
    capsStartStop = applyVoiceCaption(capsStartStop, 'agent', 'Starting...', false, id, false, undefined, t0 + 100)
    capsStartStop = applyVoiceCaption(capsStartStop, 'user', 'Stop automatic deployment', true, id, false, undefined, t0 + 150)
    capsStartStop = applyVoiceBargeIn(capsStartStop)
    capsStartStop = applyVoicePhaseToCaptions(capsStartStop, 'listening', t0 + 200)
    capsStartStop = applyVoiceCaption(capsStartStop, 'user', 'Start automatic deployment.', true, id, false, undefined, t0 + 250)
    expect(capsStartStop.map((c) => [c.speaker, c.text])).toEqual([
      ['user', 'Start automatic deployment.'],
      ['agent', 'Starting...'],
      ['user', 'Stop automatic deployment'],
    ])

    // Dotted version numbers ("Deploy v1.2" vs "Deploy v12"), CJK polarity flips/swaps,
    // and CJK target swaps ("开启测试...关闭生产" vs "开启生产...关闭测试") must stay distinct across turns.
    for (const [first, second] of [
      ['Deploy v1.2', 'Deploy v12'],
      ['启用生产环境自动部署', '停用生产环境自动部署'],
      ['开启测试环境，关闭生产环境', '关闭测试环境，开启生产环境'],
      ['开启测试环境的自动部署，关闭生产环境的自动部署', '开启生产环境的自动部署，关闭测试环境的自动部署'],
      ['部署到测试环境的自动化流水线', '部署到生产环境的自动化流水线'],
      ['请把前门打开然后把后门关闭', '请把后门打开然后把前门关闭'],
    ] as const) {
      let capsPair: VoiceCaption[] = []
      capsPair = applyVoiceCaption(capsPair, 'user', first, false, id, false, undefined, t0)
      capsPair = applyVoicePhaseToCaptions(capsPair, 'speaking', t0 + 50)
      capsPair = applyVoiceCaption(capsPair, 'agent', 'OK.', true, id, false, undefined, t0 + 100)
      capsPair = applyVoicePhaseToCaptions(capsPair, 'listening', t0 + 150)
      capsPair = applyVoiceCaption(capsPair, 'user', second, true, id, false, undefined, t0 + 200)
      expect(capsPair.map((c) => c.text)).toEqual([first, 'OK.', second])
    }

    // Multi-step intermediate ASR partial stepping stones ("改为测试" -> "好的。" ->
    // partial "改为" -> final "改为生产", or 1-char "改为甲" -> partial "改为" -> final "改为乙")
    // must NEVER overwrite Turn 0 or drift its immutable baseline.
    for (const [turn0, mid, turn2] of [
      ['请把默认部署环境改为测试', '请把默认部署环境改为', '请把默认部署环境改为生产'],
      ['请把默认部署环境改为甲', '请把默认部署环境改为', '请把默认部署环境改为乙'],
    ] as const) {
      let capsStep: VoiceCaption[] = []
      capsStep = applyVoiceCaption(capsStep, 'user', turn0, false, id, false, undefined, t0)
      capsStep = applyVoicePhaseToCaptions(capsStep, 'speaking', t0 + 50)
      capsStep = applyVoiceCaption(capsStep, 'agent', '好的。', true, id, false, undefined, t0 + 100)
      capsStep = applyVoicePhaseToCaptions(capsStep, 'listening', t0 + 150)
      capsStep = applyVoiceCaption(capsStep, 'user', mid, false, id, false, undefined, t0 + 200)
      capsStep = applyVoiceCaption(capsStep, 'user', turn2, true, id, false, undefined, t0 + 250)
      expect(capsStep.map((c) => c.text)).toEqual([turn0, '好的。', turn2])
    }

    // Interleaved pasted note after Turn 2 partial must still preserve Turn 2 priority
    // while retaining the exact-normalized Turn 0 exception.
    let capsNoteTurn2: VoiceCaption[] = []
    capsNoteTurn2 = applyVoiceCaption(capsNoteTurn2, 'user', '请把默认部署环境改为甲', false, id, false, undefined, t0)
    capsNoteTurn2 = applyVoicePhaseToCaptions(capsNoteTurn2, 'speaking', t0 + 50)
    capsNoteTurn2 = applyVoiceCaption(capsNoteTurn2, 'agent', '好的。', true, id, false, undefined, t0 + 100)
    capsNoteTurn2 = applyVoicePhaseToCaptions(capsNoteTurn2, 'listening', t0 + 150)
    capsNoteTurn2 = applyVoiceCaption(capsNoteTurn2, 'user', '请把默认部署环境改', false, id, false, undefined, t0 + 200)
    capsNoteTurn2 = applyVoiceCaption(capsNoteTurn2, 'user', 'Cargo.toml', true, id, true, undefined, t0 + 220)
    capsNoteTurn2 = applyVoiceCaption(capsNoteTurn2, 'user', '请把默认部署环境改为甲。', true, id, false, undefined, t0 + 240)
    capsNoteTurn2 = applyVoiceCaption(capsNoteTurn2, 'user', '请把默认部署环境改为乙', true, id, false, undefined, t0 + 260)
    expect(capsNoteTurn2.map((c) => [c.speaker, c.text, c.final])).toEqual([
      ['user', '请把默认部署环境改为甲。', true],
      ['agent', '好的。', true],
      ['user', '请把默认部署环境改为乙', true],
      ['user', 'Cargo.toml', true],
    ])

    let capsNoteTurn2Only: VoiceCaption[] = []
    capsNoteTurn2Only = applyVoiceCaption(capsNoteTurn2Only, 'user', '请把默认部署环境改为甲', false, id, false, undefined, t0)
    capsNoteTurn2Only = applyVoicePhaseToCaptions(capsNoteTurn2Only, 'speaking', t0 + 50)
    capsNoteTurn2Only = applyVoiceCaption(capsNoteTurn2Only, 'agent', '好的。', true, id, false, undefined, t0 + 100)
    capsNoteTurn2Only = applyVoicePhaseToCaptions(capsNoteTurn2Only, 'listening', t0 + 150)
    capsNoteTurn2Only = applyVoiceCaption(capsNoteTurn2Only, 'user', '请把默认部署环境改', false, id, false, undefined, t0 + 200)
    capsNoteTurn2Only = applyVoiceCaption(capsNoteTurn2Only, 'user', 'Cargo.toml', true, id, true, undefined, t0 + 220)
    capsNoteTurn2Only = applyVoiceCaption(capsNoteTurn2Only, 'user', '请把默认部署环境改为乙', true, id, false, undefined, t0 + 260)
    expect(capsNoteTurn2Only.map((c) => [c.speaker, c.text, c.final])).toEqual([
      ['user', '请把默认部署环境改为甲', true],
      ['agent', '好的。', true],
      ['user', '请把默认部署环境改为乙', true],
      ['user', 'Cargo.toml', true],
    ])

    // During active speech (`closeOnListen`), multi-step partial truncation + replacement
    // must also preserve Turn 0 against its immutable `strictBaseline`.
    let capsSpeakStep: VoiceCaption[] = []
    capsSpeakStep = applyVoiceCaption(capsSpeakStep, 'user', '请把默认部署环境改为测试', false, id, false, undefined, t0)
    capsSpeakStep = applyVoicePhaseToCaptions(capsSpeakStep, 'speaking', t0 + 50)
    capsSpeakStep = applyVoiceCaption(capsSpeakStep, 'agent', '好的。', false, id, false, undefined, t0 + 100)
    capsSpeakStep = applyVoiceCaption(capsSpeakStep, 'user', '请把默认部署环境改为测', false, id, false, undefined, t0 + 120)
    capsSpeakStep = applyVoiceCaption(capsSpeakStep, 'user', '请把默认部署环境改为', false, id, false, undefined, t0 + 140)
    capsSpeakStep = applyVoiceCaption(capsSpeakStep, 'user', '请把默认部署环境改为生产', true, id, false, undefined, t0 + 160)
    expect(capsSpeakStep.map((c) => c.text)).toEqual([
      '请把默认部署环境改为测试',
      '好的。',
      '请把默认部署环境改为生产',
    ])

    // Evicting old identified drafts past MAX_VOICE_CAPTIONS (including >573 drafts)
    // must NOT let a late final for an evicted ID replay at the bottom after newer turns.
    let capsEvict: VoiceCaption[] = []
    for (let i = 0; i < 600; i += 1) {
      capsEvict = applyVoiceCaption(capsEvict, 'user', `draft-${i}`, false, id, false, `id-${i}`, t0 + i)
    }
    capsEvict = applyVoiceCaption(capsEvict, 'user', 'final-599', true, id, false, 'id-599', t0 + 700)
    capsEvict = applyVoiceCaption(capsEvict, 'user', 'final-0', true, id, false, 'id-0', t0 + 710)
    expect(capsEvict.at(-1)?.utteranceId).toBe('id-599')
    expect(capsEvict.at(-1)?.text).toBe('final-599')
    expect(capsEvict.some((c) => c.utteranceId === 'id-0')).toBe(false)

    // Barge-in negation: "Do not deploy" -> speaking -> partial "Deploy!" -> barge-in -> final "Deploy!" must NOT overwrite Turn 0.
    let capsBargeNeg: VoiceCaption[] = []
    capsBargeNeg = applyVoiceCaption(capsBargeNeg, 'user', 'Do not deploy', false, id, false, undefined, t0)
    capsBargeNeg = applyVoicePhaseToCaptions(capsBargeNeg, 'speaking', t0 + 100)
    capsBargeNeg = applyVoiceCaption(capsBargeNeg, 'agent', 'Understood', false, id, false, undefined, t0 + 150)
    capsBargeNeg = applyVoiceCaption(capsBargeNeg, 'user', 'Deploy!', false, id, false, undefined, t0 + 200)
    capsBargeNeg = applyVoiceBargeIn(capsBargeNeg)
    capsBargeNeg = applyVoicePhaseToCaptions(capsBargeNeg, 'listening', t0 + 250)
    capsBargeNeg = applyVoiceCaption(capsBargeNeg, 'user', 'Deploy!', true, id, false, undefined, t0 + 300)
    expect(capsBargeNeg).toHaveLength(3)
    expect(capsBargeNeg[0].text).toBe('Do not deploy')
    expect(capsBargeNeg[1].interrupted).toBe(true)
    expect(capsBargeNeg[2].text).toBe('Deploy!')

    // Expired autoClosed (>4s later) does not rewrite earlier turn even with matching text.
    let caps3: VoiceCaption[] = []
    caps3 = applyVoiceCaption(caps3, 'user', '介绍一下项目', false, id, false, undefined, t0)
    caps3 = applyVoicePhaseToCaptions(caps3, 'speaking', t0 + 100)
    caps3 = applyVoiceCaption(caps3, 'agent', '好的。', true, id, false, undefined, t0 + 200)
    caps3 = applyVoicePhaseToCaptions(caps3, 'listening', t0 + 300)
    caps3 = applyVoiceCaption(
      caps3,
      'user',
      '介绍一下项目。',
      true,
      id,
      false,
      undefined,
      t0 + 5_000,
    )
    expect(caps3).toHaveLength(3)
    expect(caps3[0].text).toBe('介绍一下项目')
    expect(caps3[2].text).toBe('介绍一下项目。')
  })

  it('fully isolates pasted notes from spoken ASR duplicates and in-flight partials (P1-7)', () => {
    const id = seqIds()

    // 1. Distinct pasted notes never merge even when one is a suffix of the previous.
    let caps: VoiceCaption[] = []
    caps = applyVoiceCaption(caps, 'user', 'src/hub/voice/session.rs', true, id, true)
    caps = applyVoiceCaption(caps, 'user', 'session.rs', true, id, true)
    expect(caps).toEqual([
      { id: 'cap-1', speaker: 'user', text: 'src/hub/voice/session.rs', final: true, isNote: true },
      { id: 'cap-2', speaker: 'user', text: 'session.rs', final: true, isNote: true },
    ])

    // 2. Pasted `Cargo.toml` followed by spoken `Cargo.toml` keeps both entries.
    let caps2: VoiceCaption[] = []
    caps2 = applyVoiceCaption(caps2, 'user', 'Cargo.toml', true, id, true)
    caps2 = applyVoiceCaption(caps2, 'user', 'Cargo.toml', true, id, false)
    expect(caps2).toEqual([
      { id: 'cap-3', speaker: 'user', text: 'Cargo.toml', final: true, isNote: true },
      { id: 'cap-4', speaker: 'user', text: 'Cargo.toml', final: true },
    ])

    // 3. Partial `show me` -> pasted note `Cargo.toml` -> final `show me this file` produces 2 entries.
    let caps3: VoiceCaption[] = []
    caps3 = applyVoiceCaption(caps3, 'user', 'show me', false, id, false)
    caps3 = applyVoiceCaption(caps3, 'user', 'Cargo.toml', true, id, true)
    caps3 = applyVoiceCaption(caps3, 'user', 'show me this file', true, id, false)
    expect(caps3).toEqual([
      { id: 'cap-5', speaker: 'user', text: 'show me this file', final: true },
      { id: 'cap-6', speaker: 'user', text: 'Cargo.toml', final: true, isNote: true },
    ])

    // 4. Substantive pre-speech refinement across pasted note: `ice` -> note -> `eyes` produces 2 entries.
    let caps4: VoiceCaption[] = []
    caps4 = applyVoiceCaption(caps4, 'user', 'ice', false, id, false)
    caps4 = applyVoiceCaption(caps4, 'user', 'Cargo.toml', true, id, true)
    caps4 = applyVoiceCaption(caps4, 'user', 'eyes', true, id, false)
    expect(caps4).toEqual([
      { id: 'cap-7', speaker: 'user', text: 'eyes', final: true },
      { id: 'cap-8', speaker: 'user', text: 'Cargo.toml', final: true, isNote: true },
    ])
  })

  it('handles >200-char Unicode/emoji and Greek final sigma consistently with server normalization (P2-6)', () => {
    const id = seqIds()
    const longPrefix = '😀'.repeat(210)
    let caps: VoiceCaption[] = []
    caps = applyVoiceCaption(
      caps,
      'user',
      `${longPrefix}\uFEFF 你能看到我们之前对话吗`,
      false,
      id,
    )
    caps = applyVoiceCaption(caps, 'user', '你能看到我们之前的对话吗？', true, id)
    expect(caps).toEqual([
      { id: 'cap-1', speaker: 'user', text: '你能看到我们之前的对话吗？', final: true },
    ])

    // Per-scalar lowercasing maps `ΟΣ` -> `οσ` (matching Rust, not final sigma `ος`).
    let greek: VoiceCaption[] = []
    greek = applyVoiceCaption(greek, 'user', 'ΟΣ', false, id)
    greek = applyVoicePhaseToCaptions(greek, 'speaking')
    greek = applyVoiceCaption(greek, 'agent', 'OK', true, id)
    greek = applyVoicePhaseToCaptions(greek, 'listening')
    greek = applyVoiceCaption(greek, 'user', 'οσ', true, id)
    expect(greek).toHaveLength(2)
    expect(greek[0].text).toBe('οσ')
  })
})
