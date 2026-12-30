import type { VoiceCaption, VoicePhase } from './voiceSession'

export const MAX_VOICE_CAPTIONS = 60
export const LATE_FINAL_WINDOW_MS = 4_000

const CJK_DIGIT_MAP: Record<string, string> = {
  零: '0',
  〇: '0',
  一: '1',
  二: '2',
  两: '2',
  三: '3',
  四: '4',
  五: '5',
  六: '6',
  七: '7',
  八: '8',
  九: '9',
}

/** Normalize text into lowercase Unicode scalar values (matching server-side
 * `normalize_asr_chars` in `src/hub/voice/session.rs` character-for-character,
 * lowercasing per scalar value so contextual forms like Greek final sigma do
 * not diverge between JS and Rust). */
function normalizeAsrChars(text: string): string[] {
  const cleaned = text.replace(/[\s\uFEFF，。！？,.!?、；;：:「」『』""''“”‘’()（）【】[\]]/g, '')
  const out: string[] = []
  for (const ch of Array.from(cleaned)) {
    const mapped = CJK_DIGIT_MAP[ch]
    if (mapped) {
      out.push(mapped)
    } else {
      for (const lower of Array.from(ch.toLowerCase())) {
        out.push(lower)
      }
    }
  }
  return out
}

function charsEqual(a: string[], b: string[]): boolean {
  if (a.length !== b.length) return false
  for (let i = 0; i < a.length; i += 1) {
    if (a[i] !== b[i]) return false
  }
  return true
}

function charsStartsWith(haystack: string[], prefix: string[]): boolean {
  if (prefix.length > haystack.length) return false
  for (let i = 0; i < prefix.length; i += 1) {
    if (haystack[i] !== prefix[i]) return false
  }
  return true
}

function charsEndsWith(haystack: string[], suffix: string[]): boolean {
  if (suffix.length > haystack.length) return false
  const offset = haystack.length - suffix.length
  for (let i = 0; i < suffix.length; i += 1) {
    if (haystack[offset + i] !== suffix[i]) return false
  }
  return true
}

function lcsCharLength(a: string[], b: string[]): number {
  if (a.length === 0 || b.length === 0) return 0
  // Cap both inputs to their trailing 200 Unicode scalar values (matching Rust).
  const s1 = a.length > 200 ? a.slice(a.length - 200) : a
  const s2 = b.length > 200 ? b.slice(b.length - 200) : b
  const prev = new Uint16Array(s2.length + 1)
  const curr = new Uint16Array(s2.length + 1)
  for (let i = 1; i <= s1.length; i += 1) {
    const ch1 = s1[i - 1]
    for (let j = 1; j <= s2.length; j += 1) {
      curr[j] = ch1 === s2[j - 1] ? prev[j - 1] + 1 : Math.max(prev[j], curr[j - 1])
    }
    prev.set(curr)
  }
  return prev[s2.length]
}

/** Detect an ASR revision on a *provisional* hypothesis that strips a leading
 * speaker-echo prefix (e.g. `"你好，我是 FUGU 项目的，你能看到我们之前对话吗"` ->
 * `"你能看到我们之前的对话吗？"`), while rejecting short barge-in words. */
function isEchoPrefixTrimmedRevision(a: string[], b: string[]): boolean {
  if (b.length < 6 || a.length < b.length + 3) return false
  const tailStart = Math.max(0, a.length - (b.length + 4))
  const aTail = a.slice(tailStart)
  const bCmp = b.length > 200 ? b.slice(b.length - 200) : b
  return lcsCharLength(aTail, bCmp) * 100 >= bCmp.length * 85
}

const NEGATION_WORDS = new Set([
  'no',
  'not',
  'never',
  'none',
  'nothing',
  'neither',
  'nor',
  'without',
  'dont',
  'cant',
  'cannot',
  'wont',
  'mustnt',
  'neednt',
  'mightnt',
  'shant',
  'oughtnt',
  'darent',
  'aint',
  'shouldnt',
  'wouldnt',
  'couldnt',
  'isnt',
  'arent',
  'wasnt',
  'werent',
  'didnt',
  'doesnt',
  'havent',
  'hasnt',
  'hadnt',
])

const CJK_NEGATION_CHARS = new Set(['不', '别', '没', '莫', '勿', '非', '未'])

const CJK_POLARITY_BIGRAMS = new Set([
  // Positive / initiate action bigrams
  '开启',
  '开始',
  '启用',
  '启动',
  '打开',
  '允许',
  '同意',
  '批准',
  '继续',
  '保留',
  '上线',
  '部署',
  '发布',
  '合并',
  '通过',
  // Negative / stop / reverse action bigrams
  '关闭',
  '关掉',
  '停止',
  '停用',
  '终止',
  '禁用',
  '禁止',
  '取消',
  '删除',
  '拒绝',
  '暂停',
  '撤销',
  '撤回',
  '回滚',
  '下线',
  '废弃',
])

const NEGATION_CONTRACTIONS: Record<string, [string, string]> = {
  dont: ['do', 'not'],
  "don't": ['do', 'not'],
  doesnt: ['does', 'not'],
  "doesn't": ['does', 'not'],
  didnt: ['did', 'not'],
  "didn't": ['did', 'not'],
  cant: ['can', 'not'],
  "can't": ['can', 'not'],
  cannot: ['can', 'not'],
  wont: ['will', 'not'],
  "won't": ['will', 'not'],
  shant: ['shall', 'not'],
  "shan't": ['shall', 'not'],
  shouldnt: ['should', 'not'],
  "shouldn't": ['should', 'not'],
  wouldnt: ['would', 'not'],
  "wouldn't": ['would', 'not'],
  couldnt: ['could', 'not'],
  "couldn't": ['could', 'not'],
  isnt: ['is', 'not'],
  "isn't": ['is', 'not'],
  arent: ['are', 'not'],
  "aren't": ['are', 'not'],
  wasnt: ['was', 'not'],
  "wasn't": ['was', 'not'],
  werent: ['were', 'not'],
  "weren't": ['were', 'not'],
  havent: ['have', 'not'],
  "haven't": ['have', 'not'],
  hasnt: ['has', 'not'],
  "hasn't": ['has', 'not'],
  hadnt: ['had', 'not'],
  "hadn't": ['had', 'not'],
  mustnt: ['must', 'not'],
  "mustn't": ['must', 'not'],
  neednt: ['need', 'not'],
  "needn't": ['need', 'not'],
  mightnt: ['might', 'not'],
  "mightn't": ['might', 'not'],
  oughtnt: ['ought', 'not'],
  "oughtn't": ['ought', 'not'],
  darent: ['dare', 'not'],
  "daren't": ['dare', 'not'],
  aint: ['am', 'not'],
  "ain't": ['am', 'not'],
}

/** Extract an ordered sequence of polarity-bearing tokens (English negation
 * words/contractions, CJK negation chars, and CJK action/polarity bigrams) so
 * strict cross-turn matching rejects both single-term flips (`启用` <-> `停用`)
 * and swapped compound instructions (`开启A，关闭B` <-> `关闭A，开启B`), matching
 * Rust `polarity_sequence`. */
function polaritySequence(text: string): string[] {
  const seq: string[] = []
  let asciiWord = ''
  const flushWord = () => {
    if (!asciiWord) return
    if (asciiWord.endsWith("n't") || NEGATION_WORDS.has(asciiWord)) {
      seq.push('NEG')
    }
    asciiWord = ''
  }
  let prevChar: string | null = null
  for (const ch of Array.from(text)) {
    if (/^[A-Za-z0-9'’]$/.test(ch)) {
      asciiWord += ch === '’' ? "'" : ch.toLowerCase()
    } else {
      flushWord()
      if (CJK_NEGATION_CHARS.has(ch)) seq.push('CJK_NEG')
      if (prevChar !== null) {
        const bigram = prevChar + ch
        if (CJK_POLARITY_BIGRAMS.has(bigram)) seq.push(bigram)
      }
    }
    prevChar = ch
  }
  flushWord()
  return seq
}

/** Extract canonical lowercase ASCII alphanumeric words (mapping CJK digits to
 * ASCII digits and expanding common English `n't` contractions) so strict
 * cross-turn matching rejects word substitutions such as
 * `"Start automatic deployment"` -> `"Stop automatic deployment"` or
 * `"Deploy v1"` -> `"Deploy v2"`, matching Rust `canonical_alnum_words`. */
function canonicalAlnumWords(text: string): string[] {
  const words: string[] = []
  let current = ''
  const flush = () => {
    const trimmed = current.replace(/^'+|'+$/g, '')
    current = ''
    if (!trimmed) return
    const expanded = NEGATION_CONTRACTIONS[trimmed]
    if (expanded) {
      words.push(expanded[0], expanded[1])
      return
    }
    if (trimmed.endsWith("n't") && trimmed.length > 3) {
      const clean = trimmed.slice(0, -3).replace(/'/g, '')
      if (clean) words.push(clean)
      words.push('not')
      return
    }
    const clean = trimmed.replace(/'/g, '')
    if (clean) words.push(clean)
  }
  for (const ch of Array.from(text)) {
    const mapped = ch === '’' ? "'" : (CJK_DIGIT_MAP[ch] ?? ch)
    if (/^[A-Za-z0-9']$/.test(mapped)) {
      current += mapped.toLowerCase()
    } else {
      flush()
    }
  }
  flush()
  return words
}

function wordsEqual(a: string[], b: string[]): boolean {
  if (a.length !== b.length) return false
  for (let i = 0; i < a.length; i += 1) {
    if (a[i] !== b[i]) return false
  }
  return true
}

/** Strict LCS edit check over the full diverging middle (after stripping common
 * prefix/suffix): requires `totalLcs / maxLen >= 0.80`, rejects contiguous
 * multi-character replacements (`del >= 2 && ins >= 2`, e.g. `测试` -> `生产`),
 * and rejects cross-hunk transpositions/swaps (`deleted ∩ inserted != ∅`, e.g.
 * `开启测试...关闭生产` <-> `开启生产...关闭测试`), matching Rust `strict_lcs_accepts`. */
function strictLcsAccepts(a: string[], b: string[]): boolean {
  const maxLen = Math.max(a.length, b.length)
  let prefix = 0
  while (prefix < a.length && prefix < b.length && a[prefix] === b[prefix]) {
    prefix += 1
  }
  let suffix = 0
  while (
    suffix < a.length - prefix &&
    suffix < b.length - prefix &&
    a[a.length - 1 - suffix] === b[b.length - 1 - suffix]
  ) {
    suffix += 1
  }
  const midA = a.slice(prefix, a.length - suffix)
  const midB = b.slice(prefix, b.length - suffix)
  if (midA.length === 0 && midB.length === 0) return true
  if (midA.length > 200 || midB.length > 200) return false

  const rows = midA.length + 1
  const cols = midB.length + 1
  const dp = new Uint16Array(rows * cols)
  for (let i = 1; i < rows; i += 1) {
    const ch1 = midA[i - 1]
    for (let j = 1; j < cols; j += 1) {
      dp[i * cols + j] =
        ch1 === midB[j - 1]
          ? dp[(i - 1) * cols + (j - 1)] + 1
          : Math.max(dp[(i - 1) * cols + j], dp[i * cols + (j - 1)])
    }
  }
  const totalLcs = prefix + suffix + dp[midA.length * cols + midB.length]
  if (totalLcs * 100 < maxLen * 80) return false

  let i = midA.length
  let j = midB.length
  let delRun = 0
  let insRun = 0
  const deleted = new Set<string>()
  const inserted = new Set<string>()
  while (i > 0 || j > 0) {
    if (
      i > 0 &&
      j > 0 &&
      midA[i - 1] === midB[j - 1] &&
      dp[i * cols + j] === dp[(i - 1) * cols + (j - 1)] + 1
    ) {
      if (delRun >= 2 || insRun >= 2) return false
      delRun = 0
      insRun = 0
      i -= 1
      j -= 1
    } else if (i > 0 && (j === 0 || dp[(i - 1) * cols + j] >= dp[i * cols + (j - 1)])) {
      deleted.add(midA[i - 1])
      delRun += 1
      i -= 1
    } else {
      inserted.add(midB[j - 1])
      insRun += 1
      j -= 1
    }
  }
  if (delRun >= 2 || insRun >= 2) return false
  for (const ch of deleted) {
    if (inserted.has(ch)) return false
  }
  return true
}

/**
 * Compare an existing provisional ASR hypothesis against an incoming update.
 *
 * When `strict` is `true` (cross-turn late completion after `listening`, or an
 * open hypothesis already tagged `closeOnListen`), reject negation flips,
 * Latin/digit word substitutions, multi-char CJK target replacements/swaps,
 * suffix deletions, and loose length ratios so distinct instructions cannot
 * overwrite one another.
 */
function isLikelyAsrContinuation(existing: string, incoming: string, strict = false): boolean {
  const a = normalizeAsrChars(existing)
  const b = normalizeAsrChars(incoming)
  if (a.length === 0 || b.length === 0) return false

  if (strict) {
    // Apply polarity and canonical word/number checks BEFORE normalized
    // equality so punctuation-separated versions (`Deploy v1.2` vs
    // `Deploy v12`) and swapped polarity terms (`开启A，关闭B` vs
    // `关闭A，开启B`) can never collapse.
    if (!wordsEqual(polaritySequence(existing), polaritySequence(incoming))) return false
    if (!wordsEqual(canonicalAlnumWords(existing), canonicalAlnumWords(incoming))) return false
    if (charsEqual(a, b)) return true
    const minLen = Math.min(a.length, b.length)
    const maxLen = Math.max(a.length, b.length)
    // Strict matching (used when `closeOnListen` is set or across a completed
    // agent turn): never accept a strict suffix deletion (`Do not deploy to prod`
    // -> `Deploy to prod!`) or strict prefix truncation (`改为测试` -> `改为`),
    // and reject multi-char replacements/insertions/deletions or target swaps.
    if (a.length > b.length && (charsEndsWith(a, b) || charsStartsWith(a, b))) return false
    if (minLen < 4 || minLen * 100 < maxLen * 80) return false
    return strictLcsAccepts(a, b)
  }

  if (charsEqual(a, b)) return true
  const minLen = Math.min(a.length, b.length)
  const maxLen = Math.max(a.length, b.length)

  // Cumulative extension (normal ASR progression within the same open turn).
  if (charsStartsWith(b, a)) return true
  // Minor trailing trim/punctuation edit on the same utterance.
  if (charsStartsWith(a, b)) return minLen >= 2 && minLen * 100 >= maxLen * 60
  // Leading speaker-echo prefix stripped by ASR post-processing.
  if (isEchoPrefixTrimmedRevision(a, b)) return true
  // Ordered subsequence match with length-ratio constraint (no unconditional
  // 4-char prefix match, so distinct utterances sharing a prefix don't merge).
  if (minLen < 3 || minLen * 100 < maxLen * 55) return false
  const cmpMin = Math.min(a.length, 200, b.length)
  return lcsCharLength(a, b) * 100 >= cmpMin * 80
}

/** Locate the most recent caption belonging to `speaker` (excluding pasted
 * notes when searching for voice ASR turns). */
function findLastSpeakerIndex(
  prev: VoiceCaption[],
  speaker: 'user' | 'agent',
  excludeNotes = false,
): number {
  for (let i = prev.length - 1; i >= 0; i -= 1) {
    if (prev[i].speaker === speaker && (!excludeNotes || !prev[i].isNote)) return i
  }
  return -1
}

/** Locate a caption by exact provider `utteranceId`. */
function findByUtteranceId(
  prev: VoiceCaption[],
  speaker: 'user' | 'agent',
  utteranceId: string,
): number {
  for (let i = prev.length - 1; i >= 0; i -= 1) {
    const c = prev[i]
    if (c.speaker === speaker && !c.isNote && c.utteranceId === utteranceId) return i
  }
  return -1
}

/** Locate the most recent open (unfinalized) voice caption belonging to `speaker`.
 * Stops at the most recent matching voice caption of `speaker`: if that turn is
 * already finalized, older turns cannot be reopened. When `skipIdentified` is
 * true, skips captions carrying an explicit `utteranceId` so unidentified
 * finals/deltas stay isolated from interleaved identified utterances. */
function findOpenSpeakerIndex(
  prev: VoiceCaption[],
  speaker: 'user' | 'agent',
  skipIdentified = false,
): number {
  for (let i = prev.length - 1; i >= 0; i -= 1) {
    const c = prev[i]
    if (c.speaker !== speaker) continue
    if (speaker === 'user' && c.isNote) continue
    if (speaker === 'user' && skipIdentified && c.utteranceId) continue
    return !c.final ? i : -1
  }
  return -1
}

function withoutLifecycleFlags(c: VoiceCaption): VoiceCaption {
  if (
    !c.closeOnListen &&
    !c.autoClosed &&
    c.autoClosedAtMs === undefined &&
    c.strictBaseline === undefined
  ) {
    return c
  }
  const {
    closeOnListen: _cl,
    autoClosed: _ac,
    autoClosedAtMs: _at,
    strictBaseline: _sb,
    ...rest
  } = c
  return rest
}

/** Locate an active unidentified `autoClosed` user caption within
 * `LATE_FINAL_WINDOW_MS` (and at most 1 agent turn back) that strictly matches
 * `text` against its immutable `strictBaseline`. Scanning past intervening user
 * turns ensures a delayed ASR final for Turn 0 refines Turn 0 in place instead
 * of replaying after a newer barge-in. */
function findMatchingAutoClosedUserIndex(
  prev: VoiceCaption[],
  text: string,
  nowMs: number,
): number {
  let agentTurnsAfter = 0
  for (let i = prev.length - 1; i >= 0; i -= 1) {
    const c = prev[i]
    if (c.speaker === 'agent') {
      agentTurnsAfter += 1
      if (agentTurnsAfter > 1) return -1
      continue
    }
    if (c.isNote || c.utteranceId || !c.autoClosed) continue
    const withinWindow =
      c.autoClosedAtMs === undefined || nowMs - c.autoClosedAtMs <= LATE_FINAL_WINDOW_MS
    const baseline = c.strictBaseline ?? c.text
    if (withinWindow && isLikelyAsrContinuation(baseline, text, true)) {
      return i
    }
  }
  return -1
}

const MAX_EVICTED_UTTERANCE_IDS = 4096

/** Pure per-state record of identified `utteranceId`s that already scrolled
 * off the top of the `MAX_VOICE_CAPTIONS` display window, so a late final for
 * an evicted utterance is never appended at the bottom after newer turns. */
const evictedIdsByList = new WeakMap<VoiceCaption[], ReadonlySet<string>>()

function propagateEvicted(
  prev: VoiceCaption[],
  next: VoiceCaption[],
  dropped?: VoiceCaption[],
): VoiceCaption[] {
  const prior = evictedIdsByList.get(prev)
  const newlyDropped: string[] = []
  if (dropped) {
    for (const c of dropped) {
      if (c.speaker === 'user' && !c.isNote && c.utteranceId) {
        newlyDropped.push(c.utteranceId)
      }
    }
  }
  if (newlyDropped.length === 0) {
    if (prior && next !== prev) evictedIdsByList.set(next, prior)
    return next
  }
  const merged = new Set<string>(prior)
  for (const uid of newlyDropped) {
    merged.add(uid)
  }
  while (merged.size > MAX_EVICTED_UTTERANCE_IDS) {
    const oldest = merged.values().next().value
    if (oldest === undefined) break
    merged.delete(oldest)
  }
  evictedIdsByList.set(next, merged)
  return next
}

function appendCapped(
  prev: VoiceCaption[],
  base: VoiceCaption[],
  entry: VoiceCaption,
): VoiceCaption[] {
  const overflow = base.length + 1 - MAX_VOICE_CAPTIONS
  if (overflow > 0) {
    const dropped = base.slice(0, overflow)
    const next = [...base.slice(overflow), entry]
    return propagateEvicted(prev, next, dropped)
  }
  return propagateEvicted(prev, [...base, entry])
}

function wasEvictedUtteranceId(prev: VoiceCaption[], utteranceId: string): boolean {
  const evicted = evictedIdsByList.get(prev)
  return Boolean(evicted && evicted.has(utteranceId))
}

function makeCaptionEntry(
  id: string,
  speaker: 'user' | 'agent',
  text: string,
  isFinal: boolean,
  isNote: boolean,
  utteranceId?: string,
): VoiceCaption {
  const entry: VoiceCaption = { id, speaker, text, final: isFinal }
  if (isNote) entry.isNote = true
  if (!isNote && utteranceId) entry.utteranceId = utteranceId
  return entry
}

/**
 * Pure reducer for live Voice Room captions.
 *
 * Realtime voice providers (e.g. Doubao) frequently emit a finalized user ASR
 * event *after* the agent has already started streaming — or even finished —
 * its reply (10-15x realtime TTS bursts), or emit a barge-in slightly after
 * the user's new partial transcript. When `utteranceId` is present, revisions
 * bind strictly by identity; without IDs, unidentified finalized utterances are
 * never overwritten and cross-turn `autoClosed` revisions are strictly bounded.
 */
export function applyVoiceCaption(
  prev: VoiceCaption[],
  speaker: 'user' | 'agent',
  text: string,
  isFinal: boolean,
  nextId: () => string = () => crypto.randomUUID(),
  isNote = false,
  utteranceId?: string,
  nowMs: number = Date.now(),
): VoiceCaption[] {
  // 0. Explicit caller-pasted text notes are completely isolated from live ASR
  // state: never merge into or prematurely close an in-flight ASR hypothesis.
  if (speaker === 'user' && isNote) {
    return appendCapped(prev, prev, makeCaptionEntry(nextId(), speaker, text, isFinal, true))
  }

  // 1. Identified user ASR (`utteranceId` present): strictly isolated by exact
  // identity — updates the matching entry in place or appends a fresh entry
  // without merging into or disturbing unidentified turns (matching server
  // `PendingUserTranscript` isolation). If this ID already scrolled off the top
  // of the rolling window, ignore the late revision rather than replaying old
  // history at the bottom after newer turns.
  if (speaker === 'user' && utteranceId) {
    const idIdx = findByUtteranceId(prev, 'user', utteranceId)
    if (idIdx >= 0) {
      const prior = prev[idIdx]
      const next = prev.slice()
      const base = isFinal ? withoutLifecycleFlags(prior) : prior
      next[idIdx] = { ...base, text, final: isFinal, utteranceId }
      return propagateEvicted(prev, next)
    }
    if (wasEvictedUtteranceId(prev, utteranceId)) {
      return prev
    }
    return appendCapped(
      prev,
      prev,
      makeCaptionEntry(nextId(), speaker, text, isFinal, false, utteranceId),
    )
  }

  const lastIdx = prev.length - 1
  const last = prev[lastIdx]

  // 2. Delayed user ASR *final* arriving shortly after an earlier unidentified
  // turn was `autoClosed` (e.g. fast 12x TTS `response.done` beating
  // `input_audio_transcription.completed`). Only finalized completions match
  // `autoClosed` turns — never non-final partials — and an in-progress Turn 2
  // partial (even with an interleaved pasted note or identified turn after it)
  // keeps priority unless the incoming final is an exact normalized match of
  // Turn 0's immutable baseline.
  if (speaker === 'user' && isFinal) {
    const openTurn2Idx = findOpenSpeakerIndex(prev, 'user', true)
    const openTurn2Matches =
      openTurn2Idx >= 0 &&
      !prev[openTurn2Idx].closeOnListen &&
      isLikelyAsrContinuation(prev[openTurn2Idx].text, text, false)
    const lateIdx = findMatchingAutoClosedUserIndex(prev, text, nowMs)
    if (lateIdx >= 0) {
      const prior = prev[lateIdx]
      const baseline = prior.strictBaseline ?? prior.text
      const exactNormalized = charsEqual(normalizeAsrChars(baseline), normalizeAsrChars(text))
      if (!openTurn2Matches || exactNormalized) {
        const next = prev.slice()
        next[lateIdx] = { ...withoutLifecycleFlags(prior), text, final: true }
        return propagateEvicted(prev, next)
      }
    }
  }

  // 3. Fast path: tail entry belongs to the same speaker and is still open
  // (and not a pasted note, nor an identified turn when incoming is unidentified),
  // unless tagged `closeOnListen`.
  if (
    last &&
    last.speaker === speaker &&
    !last.isNote &&
    !last.final &&
    !last.closeOnListen &&
    !(speaker === 'user' && last.utteranceId)
  ) {
    const nextText = isFinal ? text : speaker === 'agent' ? last.text + text : text
    const base = isFinal ? withoutLifecycleFlags(last) : last
    const updated: VoiceCaption = { ...base, text: nextText, final: isFinal }
    return propagateEvicted(prev, [...prev.slice(0, -1), updated])
  }

  // 4. Interleaved update: find the most recent open voice caption for `speaker`
  // even when agent replies, pasted notes, or other identified turns sit after it.
  const openIdx = findOpenSpeakerIndex(prev, speaker, speaker === 'user')
  if (openIdx >= 0) {
    const prior = prev[openIdx]
    if (speaker === 'user') {
      const hasAgentAfter = prev.slice(openIdx + 1).some((c) => c.speaker === 'agent')
      // When only pasted notes or other identified turns sit after `openIdx` and
      // the agent has not begun answering (`!closeOnListen && !hasAgentAfter`),
      // this is still the active pre-speech ASR hypothesis (e.g. `ice` -> note -> `eyes`).
      const stillPreSpeech = !prior.closeOnListen && !hasAgentAfter
      const baseline = prior.strictBaseline ?? prior.text
      if (stillPreSpeech || isLikelyAsrContinuation(baseline, text, true)) {
        const next = prev.slice()
        const base = isFinal
          ? withoutLifecycleFlags(prior)
          : stillPreSpeech
            ? prior
            : { ...prior, strictBaseline: baseline }
        next[openIdx] = { ...base, text, final: isFinal }
        return propagateEvicted(prev, next)
      }
      // Otherwise the user started a brand-new utterance (e.g. barge-in):
      // close the stale open user caption as `autoClosed` (within the late-final
      // window, preserving its immutable `strictBaseline`) so its delayed ASR
      // final still refines it in place instead of replaying after the barge-in,
      // then append the fresh turn at the tail.
      const next = prev.slice()
      next[openIdx] = {
        ...withoutLifecycleFlags(prior),
        final: true,
        autoClosed: true,
        autoClosedAtMs: nowMs,
        strictBaseline: baseline,
      }
      return appendCapped(prev, next, makeCaptionEntry(nextId(), speaker, text, isFinal, false))
    }

    // `speaker === 'agent'` continuing while user captions (pasted notes or
    // barge-in partials) sit at the tail.
    const nextText = isFinal ? text : prior.text + text
    const next = prev.slice()
    next[openIdx] = { ...prior, text: nextText, final: isFinal }
    return propagateEvicted(prev, next)
  }

  // 5. Guard against duplicate late final frame for an already-finalized voice
  // caption in the *current* exchange (excluding pasted notes and identified
  // turns). Distinct turns separated by a finalized agent reply are never suppressed.
  if (isFinal) {
    const trimmed = text.trim()
    const lastVoiceIdx = findLastSpeakerIndex(prev, speaker, speaker === 'user')
    if (
      lastVoiceIdx === lastIdx &&
      last &&
      !last.isNote &&
      last.final &&
      !(speaker === 'user' && last.utteranceId) &&
      last.text.trim() === trimmed
    ) {
      return prev
    }
    if (
      speaker === 'user' &&
      last &&
      last.speaker === 'agent' &&
      !last.final &&
      lastIdx >= 1 &&
      prev[lastIdx - 1].speaker === 'user' &&
      !prev[lastIdx - 1].isNote &&
      prev[lastIdx - 1].final &&
      !prev[lastIdx - 1].utteranceId &&
      prev[lastIdx - 1].text.trim() === trimmed
    ) {
      return prev
    }
  }

  return appendCapped(prev, prev, makeCaptionEntry(nextId(), speaker, text, isFinal, false))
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
  return propagateEvicted(prev, next)
}

/**
 * Keep open caption boundaries aligned with server turn lifecycle:
 * - Entering `speaking` closes any previous open `agent` caption, expires any
 *   stale unidentified `autoClosed` user caption (so it cannot span two agent
 *   exchanges), and tags any currently open `user` caption with `closeOnListen`.
 * - Returning to `listening` closes any open `agent` caption AND any open
 *   `user` caption that was tagged `closeOnListen` or precedes an agent reply
 *   (marking it `autoClosed` with a timestamp so a delayed provider final for
 *   that same utterance can still refine it in place within `LATE_FINAL_WINDOW_MS`).
 */
export function applyVoicePhaseToCaptions(
  prev: VoiceCaption[],
  nextPhase: VoicePhase,
  nowMs: number = Date.now(),
): VoiceCaption[] {
  if (prev.length === 0) return prev

  if (nextPhase === 'connecting') {
    // Switching voice providers mid-call seals every caption from the previous
    // provider session and isolates utterance IDs so the replacement provider's
    // ASR deltas or reused provider-local IDs can never overwrite earlier turns.
    let changed = false
    const next = prev.map((c) => {
      const needsSeal =
        !c.final ||
        c.closeOnListen ||
        c.autoClosed ||
        c.autoClosedAtMs !== undefined ||
        c.strictBaseline !== undefined ||
        (Boolean(c.utteranceId) && !c.utteranceId!.startsWith('sealed:'))
      if (!needsSeal) return c
      changed = true
      const {
        closeOnListen: _cl,
        autoClosed: _ac,
        autoClosedAtMs: _at,
        strictBaseline: _sb,
        ...rest
      } = c
      return {
        ...rest,
        final: true,
        ...(rest.utteranceId
          ? {
              utteranceId: rest.utteranceId.startsWith('sealed:')
                ? rest.utteranceId
                : `sealed:${rest.utteranceId}`,
            }
          : {}),
      }
    })
    return changed ? propagateEvicted(prev, next) : prev
  }

  if (nextPhase === 'speaking') {
    let changed = false
    const next = prev.map((c) => {
      if (c.speaker === 'agent' && !c.final) {
        changed = true
        return { ...c, final: true }
      }
      if (c.speaker === 'user' && c.autoClosed && !c.utteranceId) {
        changed = true
        const { autoClosed: _ac, autoClosedAtMs: _at, strictBaseline: _sb, ...rest } = c
        return rest
      }
      if (c.speaker === 'user' && !c.isNote && !c.final && !c.closeOnListen) {
        changed = true
        return { ...c, closeOnListen: true, strictBaseline: c.strictBaseline ?? c.text }
      }
      return c
    })
    return changed ? propagateEvicted(prev, next) : prev
  }

  if (nextPhase === 'listening') {
    const lastAgentIdx = findLastSpeakerIndex(prev, 'agent')
    let changed = false
    const next = prev.map((c, idx) => {
      if (!c.final && (c.speaker === 'agent' || c.closeOnListen || idx < lastAgentIdx)) {
        changed = true
        const { closeOnListen: _cl, ...clean } = c
        return c.speaker === 'user' && !c.isNote
          ? {
              ...clean,
              final: true,
              autoClosed: true,
              autoClosedAtMs: nowMs,
              strictBaseline: c.strictBaseline ?? c.text,
            }
          : { ...clean, final: true }
      }
      return c
    })
    return changed ? propagateEvicted(prev, next) : prev
  }

  return prev
}
