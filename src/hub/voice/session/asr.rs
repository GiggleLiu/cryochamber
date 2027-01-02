//! Streaming ASR transcript deduplication, revision detection, and turn
//! accumulation for live voice sessions.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use chrono::Local;

use crate::hub::voice::context::truncate_chars;
use crate::hub::voice::summary::{CallRecord, TranscriptTurn};

const MAX_TRANSCRIPT_TURNS: usize = 250;
const MAX_TRANSCRIPT_CHARS: usize = 64_000;
const MAX_PENDING_USER_CHARS: usize = 4_000;
const LATE_FINAL_WINDOW: Duration = Duration::from_secs(4);

pub(super) fn normalize_asr_chars(text: &str) -> Vec<char> {
    text.chars()
        .filter(|c| {
            !c.is_whitespace()
                && *c != '\u{FEFF}'
                && !matches!(
                    c,
                    '，' | '。'
                        | '！'
                        | '？'
                        | ','
                        | '.'
                        | '!'
                        | '?'
                        | '、'
                        | '；'
                        | ';'
                        | '：'
                        | ':'
                        | '「'
                        | '」'
                        | '『'
                        | '』'
                        | '"'
                        | '\''
                        | '“'
                        | '”'
                        | '‘'
                        | '’'
                        | '('
                        | ')'
                        | '（'
                        | '）'
                        | '【'
                        | '】'
                        | '['
                        | ']'
                )
        })
        .flat_map(|c| match c {
            '零' | '〇' => '0'.to_lowercase(),
            '一' => '1'.to_lowercase(),
            '二' | '两' => '2'.to_lowercase(),
            '三' => '3'.to_lowercase(),
            '四' => '4'.to_lowercase(),
            '五' => '5'.to_lowercase(),
            '六' => '6'.to_lowercase(),
            '七' => '7'.to_lowercase(),
            '八' => '8'.to_lowercase(),
            '九' => '9'.to_lowercase(),
            other => other.to_lowercase(),
        })
        .collect()
}

fn lcs_char_len(a: &[char], b: &[char]) -> usize {
    if a.is_empty() || b.is_empty() {
        return 0;
    }
    // Cap both inputs to their trailing 200 Unicode scalar values (matching
    // `voiceCaptions.ts`) so long transcripts inspect the actual tail consistently.
    let s1 = if a.len() > 200 {
        &a[a.len() - 200..]
    } else {
        a
    };
    let s2 = if b.len() > 200 {
        &b[b.len() - 200..]
    } else {
        b
    };
    let mut prev = vec![0usize; s2.len() + 1];
    let mut curr = vec![0usize; s2.len() + 1];
    for &ca in s1 {
        for (j, &cb) in s2.iter().enumerate() {
            curr[j + 1] = if ca == cb {
                prev[j] + 1
            } else {
                prev[j + 1].max(curr[j])
            };
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[s2.len()]
}

fn is_echo_prefix_trimmed_revision_chars(a: &[char], b: &[char]) -> bool {
    if b.len() < 6 || a.len() < b.len() + 3 {
        return false;
    }
    let tail_start = a.len().saturating_sub(b.len() + 4);
    let a_tail = &a[tail_start..];
    let b_cmp = if b.len() > 200 {
        &b[b.len() - 200..]
    } else {
        b
    };
    lcs_char_len(a_tail, b_cmp) * 100 >= b_cmp.len() * 85
}

/// Extract an ordered sequence of polarity-bearing tokens (English negation
/// words/contractions, CJK negation chars, and CJK action/polarity bigrams) so
/// strict cross-turn matching rejects both single-term flips (`启用` <-> `停用`)
/// and swapped compound instructions (`开启A，关闭B` <-> `关闭A，开启B`).
fn polarity_sequence(text: &str) -> Vec<&'static str> {
    let mut seq: Vec<&'static str> = Vec::new();
    let mut ascii_word = String::new();
    let flush_word = |word: &mut String, out: &mut Vec<&'static str>| {
        if word.is_empty() {
            return;
        }
        let is_neg = word.ends_with("n't")
            || matches!(
                word.as_str(),
                "no" | "not"
                    | "never"
                    | "none"
                    | "nothing"
                    | "neither"
                    | "nor"
                    | "without"
                    | "dont"
                    | "cant"
                    | "cannot"
                    | "wont"
                    | "mustnt"
                    | "neednt"
                    | "mightnt"
                    | "shant"
                    | "oughtnt"
                    | "darent"
                    | "aint"
                    | "shouldnt"
                    | "wouldnt"
                    | "couldnt"
                    | "isnt"
                    | "arent"
                    | "wasnt"
                    | "werent"
                    | "didnt"
                    | "doesnt"
                    | "havent"
                    | "hasnt"
                    | "hadnt"
            );
        if is_neg {
            out.push("NEG");
        }
        word.clear();
    };
    let mut prev_char: Option<char> = None;
    for c in text.chars() {
        if c.is_ascii_alphanumeric() || c == '\'' || c == '’' {
            let mapped = if c == '’' { '\'' } else { c };
            for lc in mapped.to_lowercase() {
                ascii_word.push(lc);
            }
        } else {
            flush_word(&mut ascii_word, &mut seq);
            if matches!(c, '不' | '别' | '没' | '莫' | '勿' | '非' | '未') {
                seq.push("CJK_NEG");
            }
            if let Some(p) = prev_char {
                if let Some(tag) = match (p, c) {
                    // Positive / initiate action bigrams
                    ('开', '启') => Some("开启"),
                    ('开', '始') => Some("开始"),
                    ('启', '用') => Some("启用"),
                    ('启', '动') => Some("启动"),
                    ('打', '开') => Some("打开"),
                    ('允', '许') => Some("允许"),
                    ('同', '意') => Some("同意"),
                    ('批', '准') => Some("批准"),
                    ('继', '续') => Some("继续"),
                    ('保', '留') => Some("保留"),
                    ('上', '线') => Some("上线"),
                    ('部', '署') => Some("部署"),
                    ('发', '布') => Some("发布"),
                    ('合', '并') => Some("合并"),
                    ('通', '过') => Some("通过"),
                    // Negative / stop / reverse action bigrams
                    ('关', '闭') => Some("关闭"),
                    ('关', '掉') => Some("关掉"),
                    ('停', '止') => Some("停止"),
                    ('停', '用') => Some("停用"),
                    ('终', '止') => Some("终止"),
                    ('禁', '用') => Some("禁用"),
                    ('禁', '止') => Some("禁止"),
                    ('取', '消') => Some("取消"),
                    ('删', '除') => Some("删除"),
                    ('拒', '绝') => Some("拒绝"),
                    ('暂', '停') => Some("暂停"),
                    ('撤', '销') => Some("撤销"),
                    ('撤', '回') => Some("撤回"),
                    ('回', '滚') => Some("回滚"),
                    ('下', '线') => Some("下线"),
                    ('废', '弃') => Some("废弃"),
                    _ => None,
                } {
                    seq.push(tag);
                }
            }
        }
        prev_char = Some(c);
    }
    flush_word(&mut ascii_word, &mut seq);
    seq
}

/// Extract canonical lowercase ASCII alphanumeric words (mapping CJK digits to
/// ASCII digits and expanding common English `n't` contractions) so strict
/// cross-turn matching rejects word substitutions such as
/// `"Start automatic deployment"` -> `"Stop automatic deployment"` or
/// `"Deploy v1"` -> `"Deploy v2"`, while still accepting punctuation/casing/
/// contraction refinements and CJK digit equivalences (`2` <-> `二`).
fn canonical_alnum_words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let flush = |buf: &mut String, out: &mut Vec<String>| {
        let trimmed = buf.trim_matches('\'');
        if trimmed.is_empty() {
            buf.clear();
            return;
        }
        match trimmed {
            "dont" | "don't" => {
                out.push("do".into());
                out.push("not".into());
            }
            "doesnt" | "doesn't" => {
                out.push("does".into());
                out.push("not".into());
            }
            "didnt" | "didn't" => {
                out.push("did".into());
                out.push("not".into());
            }
            "cant" | "can't" | "cannot" => {
                out.push("can".into());
                out.push("not".into());
            }
            "wont" | "won't" => {
                out.push("will".into());
                out.push("not".into());
            }
            "shant" | "shan't" => {
                out.push("shall".into());
                out.push("not".into());
            }
            "shouldnt" | "shouldn't" => {
                out.push("should".into());
                out.push("not".into());
            }
            "wouldnt" | "wouldn't" => {
                out.push("would".into());
                out.push("not".into());
            }
            "couldnt" | "couldn't" => {
                out.push("could".into());
                out.push("not".into());
            }
            "isnt" | "isn't" => {
                out.push("is".into());
                out.push("not".into());
            }
            "arent" | "aren't" => {
                out.push("are".into());
                out.push("not".into());
            }
            "wasnt" | "wasn't" => {
                out.push("was".into());
                out.push("not".into());
            }
            "werent" | "weren't" => {
                out.push("were".into());
                out.push("not".into());
            }
            "havent" | "haven't" => {
                out.push("have".into());
                out.push("not".into());
            }
            "hasnt" | "hasn't" => {
                out.push("has".into());
                out.push("not".into());
            }
            "hadnt" | "hadn't" => {
                out.push("had".into());
                out.push("not".into());
            }
            "mustnt" | "mustn't" => {
                out.push("must".into());
                out.push("not".into());
            }
            "neednt" | "needn't" => {
                out.push("need".into());
                out.push("not".into());
            }
            "mightnt" | "mightn't" => {
                out.push("might".into());
                out.push("not".into());
            }
            "oughtnt" | "oughtn't" => {
                out.push("ought".into());
                out.push("not".into());
            }
            "darent" | "daren't" => {
                out.push("dare".into());
                out.push("not".into());
            }
            "aint" | "ain't" => {
                out.push("am".into());
                out.push("not".into());
            }
            other => {
                if let Some(stem) = other.strip_suffix("n't") {
                    let clean: String = stem.chars().filter(|&ch| ch != '\'').collect();
                    if !clean.is_empty() {
                        out.push(clean);
                    }
                    out.push("not".into());
                } else {
                    let clean: String = other.chars().filter(|&ch| ch != '\'').collect();
                    if !clean.is_empty() {
                        out.push(clean);
                    }
                }
            }
        }
        buf.clear();
    };
    for c in text.chars() {
        let mapped = match c {
            '’' => '\'',
            '零' | '〇' => '0',
            '一' => '1',
            '二' | '两' => '2',
            '三' => '3',
            '四' => '4',
            '五' => '5',
            '六' => '6',
            '七' => '7',
            '八' => '8',
            '九' => '9',
            _ => c,
        };
        if mapped.is_ascii_alphanumeric() || mapped == '\'' {
            current.push(mapped.to_ascii_lowercase());
        } else {
            flush(&mut current, &mut words);
        }
    }
    flush(&mut current, &mut words);
    words
}

/// Strict LCS edit check over the full diverging middle (after stripping common
/// prefix/suffix): requires `total_lcs / max_len >= 0.80`, rejects contiguous
/// multi-character replacements (`del >= 2 && ins >= 2`, e.g. `测试` -> `生产`),
/// and rejects cross-hunk transpositions/swaps (`deleted ∩ inserted != ∅`, e.g.
/// `开启测试...关闭生产` <-> `开启生产...关闭测试` or `前门...后门` <-> `后门...前门`),
/// while still accepting 1-char CJK homophone/contraction refinements.
fn strict_lcs_accepts(a: &[char], b: &[char]) -> bool {
    let max_len = a.len().max(b.len());
    let mut prefix = 0usize;
    while prefix < a.len() && prefix < b.len() && a[prefix] == b[prefix] {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < a.len() - prefix
        && suffix < b.len() - prefix
        && a[a.len() - 1 - suffix] == b[b.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let mid_a = &a[prefix..a.len() - suffix];
    let mid_b = &b[prefix..b.len() - suffix];
    if mid_a.is_empty() && mid_b.is_empty() {
        return true;
    }
    if mid_a.len() > 200 || mid_b.len() > 200 {
        return false;
    }
    let rows = mid_a.len() + 1;
    let cols = mid_b.len() + 1;
    let mut dp = vec![0u16; rows * cols];
    for i in 1..rows {
        let ch1 = mid_a[i - 1];
        for j in 1..cols {
            dp[i * cols + j] = if ch1 == mid_b[j - 1] {
                dp[(i - 1) * cols + (j - 1)] + 1
            } else {
                dp[(i - 1) * cols + j].max(dp[i * cols + (j - 1)])
            };
        }
    }
    let total_lcs = prefix + suffix + dp[mid_a.len() * cols + mid_b.len()] as usize;
    if total_lcs * 100 < max_len * 80 {
        return false;
    }
    let mut i = mid_a.len();
    let mut j = mid_b.len();
    let mut del_run = 0usize;
    let mut ins_run = 0usize;
    let mut deleted: std::collections::HashSet<char> = std::collections::HashSet::new();
    let mut inserted: std::collections::HashSet<char> = std::collections::HashSet::new();
    while i > 0 || j > 0 {
        if i > 0
            && j > 0
            && mid_a[i - 1] == mid_b[j - 1]
            && dp[i * cols + j] == dp[(i - 1) * cols + (j - 1)] + 1
        {
            if del_run >= 2 || ins_run >= 2 {
                return false;
            }
            del_run = 0;
            ins_run = 0;
            i -= 1;
            j -= 1;
        } else if i > 0 && (j == 0 || dp[(i - 1) * cols + j] >= dp[i * cols + (j - 1)]) {
            deleted.insert(mid_a[i - 1]);
            del_run += 1;
            i -= 1;
        } else {
            inserted.insert(mid_b[j - 1]);
            ins_run += 1;
            j -= 1;
        }
    }
    if del_run >= 2 || ins_run >= 2 {
        return false;
    }
    if deleted.iter().any(|ch| inserted.contains(ch)) {
        return false;
    }
    true
}

/// Compare an existing provisional ASR hypothesis against an incoming event.
///
/// When `strict` is `true` (active agent speech or cross-turn late completion
/// after `SpeakingDone`), reject polarity/negation flips, Latin/digit word
/// substitutions, multi-char CJK target replacements/swaps, suffix deletions,
/// and loose length ratios so distinct instructions can never overwrite one another.
pub(super) fn is_likely_asr_revision(existing: &str, incoming: &str, strict: bool) -> bool {
    let a = normalize_asr_chars(existing);
    let b = normalize_asr_chars(incoming);
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if strict {
        // Apply polarity and canonical word/number checks BEFORE normalized
        // equality so punctuation-separated versions (`Deploy v1.2` vs
        // `Deploy v12`) and swapped polarity terms (`开启A，关闭B` vs
        // `关闭A，开启B`) can never collapse.
        if polarity_sequence(existing) != polarity_sequence(incoming) {
            return false;
        }
        if canonical_alnum_words(existing) != canonical_alnum_words(incoming) {
            return false;
        }
        if a == b {
            return true;
        }
        let min_len = a.len().min(b.len());
        let max_len = a.len().max(b.len());
        // Strict matching (used during active agent speech or across a
        // completed agent turn):
        // - Never accept a strict suffix deletion (`a.ends_with(&b)`) or strict
        //   prefix truncation (`a.starts_with(&b)`), which could strip leading
        //   negation or step-delete a target noun ("改为测试" -> "改为").
        // - Measure LCS against `max_len` and reject multi-char edits or
        //   target swaps (`开启测试...关闭生产` <-> `开启生产...关闭测试`).
        if a.len() > b.len() && (a.ends_with(&b) || a.starts_with(&b)) {
            return false;
        }
        if min_len < 4 || min_len * 100 < max_len * 80 {
            return false;
        }
        return strict_lcs_accepts(&a, &b);
    }
    if a == b {
        return true;
    }
    let min_len = a.len().min(b.len());
    let max_len = a.len().max(b.len());

    if b.starts_with(&a) {
        return true;
    }
    if a.starts_with(&b) {
        return min_len >= 2 && min_len * 100 >= max_len * 60;
    }
    if is_echo_prefix_trimmed_revision_chars(&a, &b) {
        return true;
    }
    if min_len < 3 || min_len * 100 < max_len * 55 {
        return false;
    }
    let cmp_min = a.len().min(200).min(b.len().min(200));
    lcs_char_len(&a, &b) * 100 >= cmp_min * 80
}

#[derive(Default)]
pub(super) struct PendingUserTranscript {
    /// Per-utterance-ID pending deltas (isolated so interleaved IDs never clobber
    /// each other's drafts or late-final turn indices).
    id_drafts: HashMap<String, String>,
    /// Unified arrival order across identified (`Some(uid)`) and unidentified
    /// (`None`) pending drafts so mixed-ID interleaving preserves chronology.
    draft_order: VecDeque<Option<String>>,
    /// Mapping from provider `utterance_id` -> index in `record.turns`.
    id_turns: HashMap<String, usize>,
    /// Latest unidentified non-final ASR hypothesis.
    draft: String,
    /// Index in `record.turns` if an unidentified `draft` was flushed proactively.
    flushed_turn_idx: Option<usize>,
    /// True once `SpeakingStarted` began answering `flushed_turn_idx`, so an
    /// unrelated barge-in delta (e.g. `"Stop"`) cannot hijack or overwrite it.
    /// False when flushed pre-speech (e.g. `ToolCalls` or pasted note).
    flushed_locked_on_speaking: bool,
    /// Immutable baseline text captured when `flushed_turn_idx` was locked on
    /// `SpeakingStarted`, preventing multi-step partial updates from drifting
    /// into a distinct instruction.
    flushed_baseline: Option<String>,
    /// Retained unidentified flushed turn index right after `SpeakingDone` /
    /// `SpeakingCanceled`, bounded by `LATE_FINAL_WINDOW`, so a delayed
    /// `input_audio_transcription.completed` refines that turn in place.
    late_final_turn_idx: Option<usize>,
    late_final_at: Option<Instant>,
    /// Immutable baseline text for `late_final_turn_idx`.
    late_final_baseline: Option<String>,
}

impl PendingUserTranscript {
    pub(super) fn has_pending(&self) -> bool {
        !self.draft.trim().is_empty() || !self.id_drafts.is_empty()
    }

    fn clear_late_final(&mut self) {
        self.late_final_turn_idx = None;
        self.late_final_at = None;
        self.late_final_baseline = None;
    }

    fn record_id_turn(&mut self, uid: &str, idx: usize) {
        if self.id_turns.len() >= 256 && !self.id_turns.contains_key(uid) {
            self.id_turns.clear();
        }
        self.id_turns.insert(uid.to_string(), idx);
    }

    fn record_unidentified_draft(&mut self, trimmed: &str) {
        self.draft = truncate_chars(trimmed, MAX_PENDING_USER_CHARS);
        if !self.draft.is_empty() && !self.draft_order.iter().any(|e| e.is_none()) {
            self.draft_order.push_back(None);
        }
    }

    fn remove_id_draft_marker(&mut self, uid: &str) {
        self.draft_order.retain(|e| e.as_deref() != Some(uid));
    }

    fn remove_unidentified_draft_marker(&mut self) {
        self.draft_order.retain(|e| e.is_some());
    }

    fn flush_unidentified_draft(
        &mut self,
        record: &mut CallRecord,
        retained_chars: &mut usize,
        speaker: &str,
    ) -> bool {
        let draft = std::mem::take(&mut self.draft);
        let trimmed = draft.trim();
        if trimmed.is_empty() {
            return false;
        }
        if let Some(idx) = self.flushed_turn_idx {
            if !self.flushed_locked_on_speaking
                && Self::update_turn_in_place(record, retained_chars, idx, speaker, trimmed)
            {
                return true;
            }
        }
        let before_len = record.turns.len();
        push_turn(record, retained_chars, speaker.to_string(), trimmed);
        if record.turns.len() > before_len {
            self.flushed_turn_idx = Some(before_len);
            self.flushed_locked_on_speaking = false;
            true
        } else {
            false
        }
    }

    fn flush_draft_entry(
        &mut self,
        entry: Option<String>,
        record: &mut CallRecord,
        retained_chars: &mut usize,
        speaker: &str,
    ) -> bool {
        match entry {
            Some(uid) => {
                let Some(raw) = self.id_drafts.remove(&uid) else {
                    return false;
                };
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    return false;
                }
                if let Some(&idx) = self.id_turns.get(&uid) {
                    if Self::update_turn_in_place(record, retained_chars, idx, speaker, trimmed) {
                        return true;
                    }
                }
                let before_len = record.turns.len();
                push_turn(record, retained_chars, speaker.to_string(), trimmed);
                if record.turns.len() > before_len {
                    self.record_id_turn(&uid, before_len);
                    true
                } else {
                    false
                }
            }
            None => self.flush_unidentified_draft(record, retained_chars, speaker),
        }
    }

    fn flush_draft_order_before(
        &mut self,
        target: Option<&str>,
        record: &mut CallRecord,
        retained_chars: &mut usize,
        speaker: &str,
    ) {
        let target_pos = self.draft_order.iter().position(|e| e.as_deref() == target);
        let flush_count = target_pos.unwrap_or(self.draft_order.len());
        for _ in 0..flush_count {
            if let Some(entry) = self.draft_order.pop_front() {
                let _ = self.flush_draft_entry(entry, record, retained_chars, speaker);
            }
        }
        if target_pos.is_some()
            && self
                .draft_order
                .front()
                .is_some_and(|e| e.as_deref() == target)
        {
            let _ = self.draft_order.pop_front();
        }
    }

    pub(super) fn on_delta(
        &mut self,
        record: &mut CallRecord,
        retained_chars: &mut usize,
        speaker: &str,
        text: &str,
        utterance_id: Option<&str>,
    ) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        // 1. Identified utterance: isolated per `utterance_id`.
        if let Some(uid) = utterance_id {
            if let Some(&idx) = self.id_turns.get(uid) {
                let _ = Self::update_turn_in_place(record, retained_chars, idx, speaker, trimmed);
                self.id_drafts.remove(uid);
                self.remove_id_draft_marker(uid);
                return;
            }
            if !self.id_drafts.contains_key(uid) {
                // Flush oldest pending drafts in unified arrival order before
                // accepting a 65th concurrent identified draft so evicted IDs
                // keep their turn slot in `id_turns` and preserve chronology.
                while self.id_drafts.len() >= 64 {
                    let Some(oldest) = self.draft_order.pop_front() else {
                        self.id_drafts.clear();
                        break;
                    };
                    let _ = self.flush_draft_entry(oldest, record, retained_chars, speaker);
                }
                self.draft_order.push_back(Some(uid.to_string()));
            }
            self.id_drafts.insert(
                uid.to_string(),
                truncate_chars(trimmed, MAX_PENDING_USER_CHARS),
            );
            return;
        }

        // 2. Unidentified utterance.
        // Expire stale `late_final_turn_idx`. Only allow a non-final delta to
        // refine `late_final_turn_idx` on an *exact* normalized match against
        // its immutable baseline (e.g. punctuation refinement `"Deploy to prod"`
        // -> `"Deploy to prod!"`), so a Turn 2 partial prefix (e.g.
        // `"请把默认部署环境改为"`) can never drift or corrupt Turn 0.
        let late_matches = if let Some(late_idx) = self.late_final_turn_idx {
            let within_window = self
                .late_final_at
                .is_some_and(|t| t.elapsed() <= LATE_FINAL_WINDOW);
            if !within_window {
                self.clear_late_final();
                None
            } else if record.turns.get(late_idx).is_some_and(|t| {
                let baseline = self
                    .late_final_baseline
                    .as_deref()
                    .unwrap_or(t.text.as_str());
                t.speaker == speaker
                    && is_likely_asr_revision(baseline, trimmed, true)
                    && normalize_asr_chars(baseline) == normalize_asr_chars(trimmed)
            }) {
                Some(late_idx)
            } else {
                None
            }
        } else {
            None
        };

        if let Some(idx) = self.flushed_turn_idx {
            let flushed_strict_match = record.turns.get(idx).is_some_and(|t| {
                let baseline = if self.flushed_locked_on_speaking {
                    self.flushed_baseline.as_deref().unwrap_or(t.text.as_str())
                } else {
                    t.text.as_str()
                };
                t.speaker == speaker && is_likely_asr_revision(baseline, trimmed, true)
            });
            if let Some(late_idx) = late_matches.filter(|_| !flushed_strict_match) {
                let _ =
                    Self::update_turn_in_place(record, retained_chars, late_idx, speaker, trimmed);
                return;
            }
            if !self.flushed_locked_on_speaking {
                // Pre-speech flush (e.g. ToolCalls or pasted note): still the
                // active utterance, so refine the flushed turn directly.
                let _ = Self::update_turn_in_place(record, retained_chars, idx, speaker, trimmed);
                return;
            }
            if flushed_strict_match {
                let _ = Self::update_turn_in_place(record, retained_chars, idx, speaker, trimmed);
                return;
            }
            // Unrelated delta arriving after `SpeakingStarted` is a barge-in:
            // preserve the earlier flushed turn (and its immutable baseline)
            // for any delayed final while tracking the barge-in in `self.draft`.
            self.flushed_turn_idx = None;
            self.flushed_locked_on_speaking = false;
            let baseline = self
                .flushed_baseline
                .take()
                .or_else(|| record.turns.get(idx).map(|t| t.text.clone()));
            self.late_final_turn_idx = Some(idx);
            self.late_final_at = Some(Instant::now());
            self.late_final_baseline = baseline;
            self.record_unidentified_draft(trimmed);
            return;
        }

        if let Some(late_idx) = late_matches {
            let _ = Self::update_turn_in_place(record, retained_chars, late_idx, speaker, trimmed);
            return;
        }

        self.record_unidentified_draft(trimmed);
    }

    fn update_turn_in_place(
        record: &mut CallRecord,
        retained_chars: &mut usize,
        idx: usize,
        speaker: &str,
        new_text: &str,
    ) -> bool {
        let Some(turn) = record.turns.get_mut(idx) else {
            return false;
        };
        if turn.speaker != speaker {
            return false;
        }
        let old_len = turn.text.chars().count();
        *retained_chars = retained_chars.saturating_sub(old_len);
        let remaining = MAX_TRANSCRIPT_CHARS.saturating_sub(*retained_chars);
        if remaining > 0 {
            let bounded = if new_text.chars().count() > remaining {
                truncate_chars(new_text, remaining)
            } else {
                new_text.to_string()
            };
            *retained_chars += bounded.chars().count();
            turn.text = bounded;
        }
        true
    }

    pub(super) fn on_final(
        &mut self,
        record: &mut CallRecord,
        retained_chars: &mut usize,
        speaker: String,
        text: &str,
        utterance_id: Option<&str>,
    ) -> bool {
        // 1. Identified utterance: resolve strictly by `utterance_id` without
        // disturbing any other utterance's draft or turn, while preserving
        // arrival chronology if an earlier utterance's draft is still pending.
        if let Some(uid) = utterance_id {
            let own_draft = self.id_drafts.remove(uid).unwrap_or_default();
            let final_text = if !text.trim().is_empty() {
                text.trim()
            } else {
                own_draft.trim()
            };
            if final_text.is_empty() {
                self.remove_id_draft_marker(uid);
                return false;
            }
            if let Some(&idx) = self.id_turns.get(uid) {
                if Self::update_turn_in_place(record, retained_chars, idx, &speaker, final_text) {
                    self.remove_id_draft_marker(uid);
                    return true;
                }
            }
            // Flush only drafts that arrived *before* `uid` (identified or
            // unidentified), leaving any later pending drafts untouched so both
            // `A partial -> B partial -> A final -> B final` and
            // `A partial -> B partial -> B final -> A final` preserve `[A, B]`.
            self.flush_draft_order_before(Some(uid), record, retained_chars, &speaker);
            let before_len = record.turns.len();
            push_turn(record, retained_chars, speaker, final_text);
            if record.turns.len() > before_len {
                self.record_id_turn(uid, before_len);
            }
            return true;
        }

        // 2. Unidentified utterance.
        let draft = std::mem::take(&mut self.draft);
        let final_text = if !text.trim().is_empty() {
            text.trim()
        } else {
            draft.trim()
        };
        if final_text.is_empty() {
            self.remove_unidentified_draft_marker();
            self.flushed_turn_idx = None;
            self.flushed_locked_on_speaking = false;
            self.flushed_baseline = None;
            return false;
        }

        // Expire stale `late_final_turn_idx` if past `LATE_FINAL_WINDOW`, but
        // do not clear an active window merely because a newer barge-in finalized
        // first — otherwise Turn 0's delayed final would replay after the barge-in.
        // Always compare against the immutable `late_final_baseline`.
        let draft_continues_turn2 =
            !draft.is_empty() && is_likely_asr_revision(&draft, final_text, false);
        let late_matches: Option<(usize, bool)> = if let Some(late_idx) = self.late_final_turn_idx {
            let within_window = self
                .late_final_at
                .is_some_and(|t| t.elapsed() <= LATE_FINAL_WINDOW);
            if !within_window {
                self.clear_late_final();
                None
            } else if record.turns.get(late_idx).is_some_and(|t| {
                let baseline = self
                    .late_final_baseline
                    .as_deref()
                    .unwrap_or(t.text.as_str());
                let exact_norm = normalize_asr_chars(baseline) == normalize_asr_chars(final_text);
                t.speaker == speaker
                    && is_likely_asr_revision(baseline, final_text, true)
                    && (!draft_continues_turn2 || exact_norm)
            }) {
                let exact_norm = record.turns.get(late_idx).is_some_and(|t| {
                    let baseline = self
                        .late_final_baseline
                        .as_deref()
                        .unwrap_or(t.text.as_str());
                    normalize_asr_chars(baseline) == normalize_asr_chars(final_text)
                });
                Some((late_idx, exact_norm))
            } else {
                None
            }
        } else {
            None
        };

        // 2a. Active proactively-flushed turn (`ToolCalls`, pasted note, or `SpeakingStarted`).
        if let Some(idx) = self.flushed_turn_idx {
            let flushed_matches_turn = record.turns.get(idx).is_some_and(|t| {
                if self.flushed_locked_on_speaking {
                    let baseline = self.flushed_baseline.as_deref().unwrap_or(t.text.as_str());
                    t.speaker == speaker && is_likely_asr_revision(baseline, final_text, true)
                } else {
                    // Pre-speech flushed Turn 2 (e.g. ahead of a pasted note):
                    // non-strict continuation check preserves Turn 2 priority
                    // across multi-char extensions like `改为` -> `改为乙`.
                    t.speaker == speaker && is_likely_asr_revision(&t.text, final_text, false)
                }
            });
            // If an earlier `late_final_turn_idx` strictly matches this final
            // and either the newer flushed turn does NOT continue it OR this
            // final is an exact normalized match of Turn 0's baseline, update
            // Turn 0 in place and keep `flushed_turn_idx` intact for Turn 2.
            if let Some((late_idx, _)) =
                late_matches.filter(|&(_, exact_norm)| !flushed_matches_turn || exact_norm)
            {
                self.clear_late_final();
                if Self::update_turn_in_place(
                    record,
                    retained_chars,
                    late_idx,
                    &speaker,
                    final_text,
                ) {
                    if !draft.is_empty() && !is_likely_asr_revision(&draft, final_text, true) {
                        self.draft = draft;
                    } else {
                        self.remove_unidentified_draft_marker();
                    }
                    return true;
                }
            }
            self.flushed_turn_idx = None;
            let locked = std::mem::replace(&mut self.flushed_locked_on_speaking, false);
            let locked_baseline = self.flushed_baseline.take();
            let matches_prior = if !locked {
                // Pre-speech flush (before `SpeakingStarted`): refine unconditionally.
                record.turns.get(idx).is_some_and(|t| t.speaker == speaker)
            } else {
                // Post-`SpeakingStarted`: compare strictly against the immutable
                // baseline captured on `SpeakingStarted`.
                flushed_matches_turn
            };
            if matches_prior
                && Self::update_turn_in_place(record, retained_chars, idx, &speaker, final_text)
            {
                if !draft.is_empty() && !is_likely_asr_revision(&draft, final_text, false) {
                    self.draft = draft;
                } else {
                    self.remove_unidentified_draft_marker();
                }
                return true;
            }
            if locked {
                // Final-only barge-in while `idx` was already being answered:
                // keep `idx` (and its immutable baseline) in `late_final_turn_idx`
                // so its delayed final still refines `idx` in place instead of
                // replaying after this barge-in.
                self.late_final_turn_idx = Some(idx);
                self.late_final_at = Some(Instant::now());
                self.late_final_baseline =
                    locked_baseline.or_else(|| record.turns.get(idx).map(|t| t.text.clone()));
            }
        } else if let Some((late_idx, _)) = late_matches {
            // 2b. Delayed `completed` arriving shortly after `SpeakingDone` / `SpeakingCanceled`.
            self.clear_late_final();
            if Self::update_turn_in_place(record, retained_chars, late_idx, &speaker, final_text) {
                // Preserve any unrelated barge-in `draft` still awaiting its own final.
                if !draft.is_empty() && !is_likely_asr_revision(&draft, final_text, true) {
                    self.draft = draft;
                } else {
                    self.remove_unidentified_draft_marker();
                }
                return true;
            }
        }

        // Flush only drafts that arrived *before* this unidentified utterance
        // (or all pending drafts if this final arrived with no prior partial),
        // leaving later identified drafts untouched so mixed-ID sequences
        // preserve exact arrival chronology.
        self.flush_draft_order_before(None, record, retained_chars, &speaker);

        push_turn(record, retained_chars, speaker, final_text);
        true
    }

    pub(super) fn on_speaking_started(
        &mut self,
        record: &mut CallRecord,
        retained_chars: &mut usize,
        speaker: String,
    ) -> bool {
        // Expire any unidentified cross-turn `late_final_turn_idx` once a new
        // agent response begins so it can never span multiple exchanges.
        self.clear_late_final();
        let flushed = self.flush_if_pending(record, retained_chars, speaker);
        if let Some(idx) = self.flushed_turn_idx {
            self.flushed_locked_on_speaking = true;
            self.flushed_baseline = record.turns.get(idx).map(|t| t.text.clone());
        }
        flushed
    }

    pub(super) fn flush_if_pending(
        &mut self,
        record: &mut CallRecord,
        retained_chars: &mut usize,
        speaker: String,
    ) -> bool {
        let mut flushed_any = false;

        // Flush all pending identified and unidentified drafts in unified arrival order.
        while let Some(entry) = self.draft_order.pop_front() {
            if self.flush_draft_entry(entry, record, retained_chars, &speaker) {
                flushed_any = true;
            }
        }

        // Defensive fallback if an unidentified draft ever lacked a queue marker.
        if !self.draft.trim().is_empty()
            && self.flush_unidentified_draft(record, retained_chars, &speaker)
        {
            flushed_any = true;
        }

        flushed_any
    }

    pub(super) fn on_agent_turn_finished(&mut self) {
        // Only transition `flushed_turn_idx` into `late_final_turn_idx` when it
        // was actually the turn being answered (`flushed_locked_on_speaking`).
        // A pre-speech flushed barge-in (e.g. flushed ahead of a pasted note or
        // tool call) stays in `flushed_turn_idx` and never clobbers Turn 0's
        // active `late_final_turn_idx`.
        if self.flushed_locked_on_speaking {
            if let Some(idx) = self.flushed_turn_idx.take() {
                self.flushed_locked_on_speaking = false;
                self.late_final_turn_idx = Some(idx);
                self.late_final_at = Some(Instant::now());
                self.late_final_baseline = self.flushed_baseline.take();
            }
        }
    }
}

pub(super) fn push_turn(
    record: &mut CallRecord,
    retained_chars: &mut usize,
    speaker: String,
    text: &str,
) {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return;
    }
    if record.turns.len() >= MAX_TRANSCRIPT_TURNS || *retained_chars >= MAX_TRANSCRIPT_CHARS {
        return;
    }
    let remaining = MAX_TRANSCRIPT_CHARS - *retained_chars;
    let char_len = trimmed.chars().count();
    let bounded = if char_len > remaining {
        truncate_chars(trimmed, remaining)
    } else {
        trimmed.to_string()
    };
    *retained_chars += bounded.chars().count();
    record.turns.push(TranscriptTurn {
        speaker,
        text: bounded,
        timestamp: Local::now().naive_local(),
    });
}
