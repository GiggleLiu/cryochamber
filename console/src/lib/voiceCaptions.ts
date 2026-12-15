import type { VoiceCaption, VoicePhase } from './voiceSession'

export const MAX_VOICE_CAPTIONS = 60

function isLikelyAsrContinuation(existing: string, incoming: string): boolean {
  const a = existing.replace(/[\s，。！？,.!?、；;：:]/g, '').toLowerCase()
  const b = incoming.replace(/[\s，。！？,.!?、；;：:]/g, '').toLowerCase()
  if (!a || !b) return false
  if (b.startsWith(a) || a.startsWith(b)) return true
  const prefixLen = Math.min(4, a.length, b.length)
  if (prefixLen >= 2 && a.slice(0, prefixLen) === b.slice(0, prefixLen)) return true
  // Tolerate leading ASR homophone corrections (e.g. "您给我..." -> "你给我...")
  // via character multiset overlap over the shorter utterance.
  const counts = new Map<string, number>()
  for (const ch of b) counts.set(ch, (counts.get(ch) ?? 0) + 1)
  let shared = 0
  for (const ch of a) {
    const left = counts.get(ch) ?? 0
    if (left > 0) {
      shared += 1
      counts.set(ch, left - 1)
    }
  }
  const minLen = Math.min(a.length, b.length)
  return minLen >= 3 && shared / minLen >= 0.5
}

/**
 * Pure reducer for live Voice Room captions.
 *
 * Realtime voice providers (e.g. Doubao) frequently emit a finalized user ASR
 * event *after* the agent has already started streaming its reply, or emit a
 * barge-in slightly after the user's new partial transcript. Updating the
 * matching open turn in place (instead of checking only the tail element)
 * prevents split half-sentence agent bubbles and duplicated user/agent turns.
 */
export function applyVoiceCaption(
  prev: VoiceCaption[],
  speaker: 'user' | 'agent',
  text: string,
  isFinal: boolean,
  nextId: () => string = () => crypto.randomUUID(),
): VoiceCaption[] {
  const lastIdx = prev.length - 1
  const last = prev[lastIdx]

  // 1. Fast path: tail entry belongs to the same speaker and is still open.
  if (last && last.speaker === speaker && !last.final) {
    const nextText = isFinal ? text : speaker === 'agent' ? last.text + text : text
    return [...prev.slice(0, -1), { ...last, text: nextText, final: isFinal }]
  }

  // 2. Interleaved update: the immediately preceding turn (index `lastIdx - 1`)
  // belongs to `speaker` and is still open while the other speaker has one
  // turn at the tail.
  const prevIdx = lastIdx - 1
  const prior = prevIdx >= 0 ? prev[prevIdx] : undefined
  if (prior && prior.speaker === speaker && !prior.final) {
    if (speaker === 'user') {
      // Late user ASR finalization or cumulative refinement arriving while the
      // agent is already answering that utterance.
      if (isLikelyAsrContinuation(prior.text, text)) {
        const next = prev.slice()
        next[prevIdx] = { ...prior, text, final: isFinal }
        return next
      }
      // Otherwise the user started a brand-new utterance (e.g. barge-in):
      // close the stale open user caption and append a fresh turn at the end.
      const next = prev.slice()
      next[prevIdx] = { ...prior, final: true }
      return [
        ...next.slice(-(MAX_VOICE_CAPTIONS - 1)),
        { id: nextId(), speaker, text, final: isFinal },
      ]
    }

    // `speaker === 'agent'` continuing while a user caption (e.g. pasted note
    // or barge-in partial) sat at the tail.
    const nextText = isFinal ? text : prior.text + text
    const next = prev.slice()
    next[prevIdx] = { ...prior, text: nextText, final: isFinal }
    return next
  }

  // 3. Guard against exact duplicate final frame for the immediately preceding
  // finalized caption from the same speaker.
  if (isFinal && last && last.speaker === speaker && last.final && last.text.trim() === text.trim()) {
    return prev
  }

  return [
    ...prev.slice(-(MAX_VOICE_CAPTIONS - 1)),
    { id: nextId(), speaker, text, final: isFinal },
  ]
}

/**
 * Mark the most recent open agent caption (at the tail, or right before a
 * trailing user barge-in partial) as final and interrupted.
 */
export function applyVoiceBargeIn(prev: VoiceCaption[]): VoiceCaption[] {
  const minIdx = Math.max(0, prev.length - 2)
  for (let i = prev.length - 1; i >= minIdx; i -= 1) {
    const item = prev[i]
    if (item.speaker === 'agent' && !item.final) {
      const next = prev.slice()
      next[i] = { ...item, final: true, interrupted: true }
      return next
    }
  }
  return prev
}

/**
 * Keep open caption boundaries aligned with server turn lifecycle:
 * - Entering `speaking` closes any previous open `agent` caption so two agent
 *   turns never concatenate (while keeping an open `user` caption open for
 *   late ASR finalization).
 * - Returning to `listening` closes any open `agent` caption AND any open
 *   `user` caption that came *before* an agent reply (so Turn 1's user caption
 *   never absorbs Turn 2 if ASR omitted `completed`), while leaving a trailing
 *   user barge-in partial at the very end open.
 */
export function applyVoicePhaseToCaptions(prev: VoiceCaption[], nextPhase: VoicePhase): VoiceCaption[] {
  if (prev.length === 0) return prev

  if (nextPhase === 'speaking') {
    let changed = false
    const next = prev.map((c) => {
      if (c.speaker === 'agent' && !c.final) {
        changed = true
        return { ...c, final: true }
      }
      return c
    })
    return changed ? next : prev
  }

  if (nextPhase === 'listening') {
    let lastAgentIdx = -1
    for (let i = prev.length - 1; i >= 0; i -= 1) {
      if (prev[i].speaker === 'agent') {
        lastAgentIdx = i
        break
      }
    }
    let changed = false
    const next = prev.map((c, idx) => {
      if (!c.final && (c.speaker === 'agent' || idx < lastAgentIdx)) {
        changed = true
        return { ...c, final: true }
      }
      return c
    })
    return changed ? next : prev
  }

  return prev
}
