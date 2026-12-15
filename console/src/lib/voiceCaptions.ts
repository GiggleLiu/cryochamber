import type { VoiceCaption, VoicePhase } from './voiceSession'

export const MAX_VOICE_CAPTIONS = 60

function lcsLength(a: string, b: string): number {
  const s1 = a.length > 200 ? a.slice(0, 200) : a
  const s2 = b.length > 200 ? b.slice(0, 200) : b
  const prev = new Uint16Array(s2.length + 1)
  const curr = new Uint16Array(s2.length + 1)
  for (let i = 1; i <= s1.length; i += 1) {
    const ch1 = s1.charCodeAt(i - 1)
    for (let j = 1; j <= s2.length; j += 1) {
      curr[j] =
        ch1 === s2.charCodeAt(j - 1) ? prev[j - 1] + 1 : Math.max(prev[j], curr[j - 1])
    }
    prev.set(curr)
  }
  return prev[s2.length]
}

function isLikelyAsrContinuation(existing: string, incoming: string): boolean {
  const a = existing.replace(/[\s，。！？,.!?、；;：:]/g, '').toLowerCase()
  const b = incoming.replace(/[\s，。！？,.!?、；;：:]/g, '').toLowerCase()
  if (!a || !b) return false
  const minLen = Math.min(a.length, b.length)
  const maxLen = Math.max(a.length, b.length)
  // Cumulative extension (normal ASR progression).
  if (b.startsWith(a)) return true
  // Minor trailing trim/punctuation edit on the same utterance (never a short
  // interruption word like "stop" overwriting a long sentence).
  if (a.startsWith(b)) return minLen >= 2 && minLen / maxLen >= 0.6
  // Ordered subsequence match with length-ratio constraint: tolerates leading
  // homophone corrections (e.g. "您给我..." -> "你给我...") without matching
  // unrelated short English barge-in words sharing common letters.
  if (minLen < 3 || minLen / maxLen < 0.55) return false
  const prefixLen = Math.min(4, minLen)
  if (prefixLen >= 2 && a.slice(0, prefixLen) === b.slice(0, prefixLen)) return true
  return lcsLength(a, b) / minLen >= 0.75
}

/** Locate the most recent open (unfinalized) caption belonging to `speaker`.
 * Stops at the most recent caption of `speaker`: if that turn is already
 * finalized, older turns cannot be reopened. */
function findOpenSpeakerIndex(prev: VoiceCaption[], speaker: 'user' | 'agent'): number {
  for (let i = prev.length - 1; i >= 0; i -= 1) {
    if (prev[i].speaker === speaker) {
      return !prev[i].final ? i : -1
    }
  }
  return -1
}

/**
 * Pure reducer for live Voice Room captions.
 *
 * Realtime voice providers (e.g. Doubao) frequently emit a finalized user ASR
 * event *after* the agent has already started streaming its reply, or emit a
 * barge-in slightly after the user's new partial transcript. Scanning backwards
 * for the active open turn per speaker (instead of checking only the tail or a
 * fixed 2-item window) prevents split agent bubbles even across multiple pasted
 * notes and stops duplicated user/agent turns.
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

  // 1. Fast path: tail entry belongs to the same speaker and is still open,
  // unless it was marked `closeOnListen` (the agent already started speaking
  // audibly, so an unrelated user partial is a barge-in rather than a
  // continuation of the previous question).
  if (last && last.speaker === speaker && !last.final && !last.closeOnListen) {
    const nextText = isFinal ? text : speaker === 'agent' ? last.text + text : text
    return [
      ...prev.slice(0, -1),
      { ...last, text: nextText, final: isFinal, closeOnListen: isFinal ? undefined : last.closeOnListen },
    ]
  }

  // 2. Interleaved update: find the most recent open caption for `speaker`
  // even when one or more captions from the other speaker (e.g. agent reply
  // streaming or multiple pasted notes) sit after it.
  const openIdx = findOpenSpeakerIndex(prev, speaker)
  if (openIdx >= 0) {
    const prior = prev[openIdx]
    if (speaker === 'user') {
      // Late user ASR finalization or cumulative refinement arriving while the
      // agent is already answering that utterance.
      if (isLikelyAsrContinuation(prior.text, text)) {
        const next = prev.slice()
        next[openIdx] = {
          ...prior,
          text,
          final: isFinal,
          closeOnListen: isFinal ? undefined : prior.closeOnListen,
        }
        return next
      }
      // Otherwise the user started a brand-new utterance (e.g. barge-in):
      // close the stale open user caption and append a fresh turn at the end.
      const next = prev.slice()
      next[openIdx] = { ...prior, final: true, closeOnListen: undefined }
      return [
        ...next.slice(-(MAX_VOICE_CAPTIONS - 1)),
        { id: nextId(), speaker, text, final: isFinal },
      ]
    }

    // `speaker === 'agent'` continuing while one or more user captions (pasted
    // notes or barge-in partials) sit at the tail.
    const nextText = isFinal ? text : prior.text + text
    const next = prev.slice()
    next[openIdx] = { ...prior, text: nextText, final: isFinal }
    return next
  }

  // 3. Guard against duplicate late final frame for an already-finalized
  // caption in the *current* exchange (at the tail, or behind an open agent
  // caption for a late user final). Distinct turns separated by a finalized
  // reply from the other speaker are never suppressed.
  if (isFinal) {
    const trimmed = text.trim()
    if (last && last.speaker === speaker && last.final && last.text.trim() === trimmed) {
      return prev
    }
    if (
      speaker === 'user' &&
      last &&
      last.speaker === 'agent' &&
      !last.final &&
      lastIdx >= 1 &&
      prev[lastIdx - 1].speaker === 'user' &&
      prev[lastIdx - 1].final &&
      prev[lastIdx - 1].text.trim() === trimmed
    ) {
      return prev
    }
  }

  return [
    ...prev.slice(-(MAX_VOICE_CAPTIONS - 1)),
    { id: nextId(), speaker, text, final: isFinal },
  ]
}

/**
 * Mark the most recent open agent caption as final and interrupted, even when
 * one or more user captions (barge-in partials / notes) sit at the tail.
 */
export function applyVoiceBargeIn(prev: VoiceCaption[]): VoiceCaption[] {
  const openAgentIdx = findOpenSpeakerIndex(prev, 'agent')
  if (openAgentIdx < 0) return prev
  const next = prev.slice()
  next[openAgentIdx] = { ...next[openAgentIdx], final: true, interrupted: true }
  return next
}

/**
 * Keep open caption boundaries aligned with server turn lifecycle:
 * - Entering `speaking` closes any previous open `agent` caption AND tags any
 *   currently open `user` caption with `closeOnListen` so returning to
 *   `listening` closes it even when the response emitted no agent text.
 * - Returning to `listening` closes any open `agent` caption AND any open
 *   `user` caption that was tagged `closeOnListen` or precedes an agent reply,
 *   while preserving a brand-new barge-in user partial started *during* speech.
 */
export function applyVoicePhaseToCaptions(
  prev: VoiceCaption[],
  nextPhase: VoicePhase,
): VoiceCaption[] {
  if (prev.length === 0) return prev

  if (nextPhase === 'speaking') {
    let changed = false
    const next = prev.map((c) => {
      if (c.speaker === 'agent' && !c.final) {
        changed = true
        return { ...c, final: true }
      }
      if (c.speaker === 'user' && !c.final && !c.closeOnListen) {
        changed = true
        return { ...c, closeOnListen: true }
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
      if (!c.final && (c.speaker === 'agent' || c.closeOnListen || idx < lastAgentIdx)) {
        changed = true
        return { ...c, final: true, closeOnListen: undefined }
      }
      return c
    })
    return changed ? next : prev
  }

  return prev
}
