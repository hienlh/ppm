//! VieNeu's text front end (plan 261216 §2.2): raw text → chunks of at most ~256 characters with the kind of pause
//! after each, then each chunk → phonemes. A port of vieneu 3.8.7's `normalize_to_chunks_v3_with_gaps`,
//! `phonemize_text_with_emotions` and the helpers in `vieneu_utils/core_utils.py`; the normaliser and the G2P are
//! sea-g2p 0.11.0 itself (`vendor/sea-g2p`), called the way the reference calls it.
//!
//! One deliberate difference: an inline emotion cue VieNeu recognises (`[cười]`, `[sigh]`, `<|emotion_2|>`) is removed
//! rather than turned into the emotion checkpoint's token ([`strip_cues`]), so nothing below ever sees one.
//!
//! Lengths are counted in characters (code points) and "whitespace" is Python's `str.isspace()`, as in the reference.
//! `tests/fixtures/tts/vieneu_text_golden.json` holds the reference's answers.
use regex::Regex;
use sea_g2p_rs::g2p::G2PEngine;
use sea_g2p_rs::lang::vi::Normalizer;
use std::path::Path;
use std::sync::LazyLock;

/// The reference's chunk ceiling and the length under which a chunk is merged into a neighbour.
pub(crate) const MAX_CHARS: usize = 256;
pub(crate) const MIN_CHUNK_CHARS: usize = 20;

/// The boundary after a chunk, which decides the pause before the next one (`V3_GAP_SILENCE`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Gap {
    /// A new paragraph (a line break in the text).
    Para,
    /// The chunk ends a sentence (`.!?`).
    Sentence,
    /// A break inside a sentence (`,;:` or a forced cut).
    Minor,
}

impl Gap {
    /// The shortest pause, in seconds, the joined audio keeps at this boundary (`gaps_to_silence`).
    pub(crate) fn silence_s(self) -> f64 {
        match self {
            Gap::Para => 0.70,
            Gap::Sentence => 0.50,
            Gap::Minor => 0.30,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Gap::Para => "para",
            Gap::Sentence => "sentence",
            Gap::Minor => "minor",
        }
    }
}

/// Python's `str.isspace()`: Rust's whitespace plus the four information separators.
fn py_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

fn py_strip(s: &str) -> &str {
    s.trim_matches(py_space)
}

fn char_len(s: &str) -> usize {
    s.chars().count()
}

static CUE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[[^\]]+\]|<\|emotion_\d+\|>").unwrap());

/// The bracketed cues VieNeu's emotion checkpoint knows (`_EMOTION_TAG_TO_K`).
const CUE_NAMES: &[&str] = &["chuckle", "cười", "cuoi", "sigh", "thở dài", "tho dai", "clear throat", "hắng giọng", "hang giong"];

/// The text with every emotion cue VieNeu recognises replaced by one space. Any other bracketed span stays for the
/// normaliser, which reads its words and drops the brackets.
pub(crate) fn strip_cues(text: &str) -> String {
    CUE.replace_all(text, |caps: &regex::Captures| {
        let tag = &caps[0];
        let known = tag.starts_with("<|") || CUE_NAMES.contains(&py_strip(&tag[1..tag.len() - 1]).to_lowercase().as_str());
        if known { " ".to_owned() } else { tag.to_owned() }
    })
    .into_owned()
}

/// Paragraphs (split at line breaks) of raw sentences, empty ones dropped (`_normalized_sentences_by_para`).
pub(crate) fn paragraphs(text: &str) -> Vec<Vec<String>> {
    text.split(['\r', '\n']).filter(|p| !py_strip(p).is_empty()).map(split_into_sentences).filter(|s| !s.is_empty()).collect()
}

fn opener(c: char) -> bool {
    matches!(c, '(' | '[' | '{' | '“' | '‘' | '«' | '‹' | '「' | '『')
}

fn closer(c: char) -> bool {
    matches!(c, ')' | ']' | '}' | '”' | '’' | '»' | '›' | '」' | '』')
}

fn sentence_end(c: char) -> bool {
    matches!(c, '.' | '!' | '?' | '…')
}

/// One pass of `_scan_sentences`: cut after `.!?…` (and the run of them, and closing marks stuck to it) when followed by
/// whitespace or the end, but not inside brackets or straight double quotes when `quote_aware`. Also answers whether
/// every bracket and quote was closed.
fn scan_sentences(chars: &[char], quote_aware: bool) -> (Vec<String>, bool) {
    let n = chars.len();
    let (mut start, mut i, mut depth, mut in_quote) = (0, 0, 0usize, false);
    let mut out = Vec::new();
    while i < n {
        let ch = chars[i];
        if quote_aware && ch == '"' {
            in_quote = !in_quote;
        } else if quote_aware && opener(ch) {
            depth += 1;
        } else if quote_aware && closer(ch) {
            depth = depth.saturating_sub(1);
        } else if sentence_end(ch) && depth == 0 && !in_quote {
            let mut j = i + 1;
            while j < n && sentence_end(chars[j]) {
                j += 1;
            }
            while j < n && (closer(chars[j]) || matches!(chars[j], '"' | '\'' | '’' | '”')) {
                j += 1;
            }
            // Only a boundary before whitespace or the end, so "3.5 triệu" and "8.30 sáng" stay whole.
            if j >= n || py_space(chars[j]) {
                out.push(chars[start..j].iter().collect::<String>());
                start = j;
            }
            i = j;
            continue;
        }
        i += 1;
    }
    if start < n {
        out.push(chars[start..].iter().collect());
    }
    let out = out.iter().map(|s| py_strip(s)).filter(|s| !s.is_empty()).map(str::to_owned).collect();
    (out, depth == 0 && !in_quote)
}

/// `split_into_sentences`: sentences of raw text, never cut inside brackets or quotes; text with an unclosed bracket or
/// quote is scanned again ignoring them, so one stray quote cannot swallow the rest.
pub(crate) fn split_into_sentences(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let (sentences, balanced) = scan_sentences(&chars, true);
    if balanced { sentences } else { scan_sentences(&chars, false).0 }
}

/// `RE_MINOR_PUNCT.split`: cut at every run of whitespace that follows `,;:-–—`, dropping the run.
fn split_minor(s: &str) -> Vec<String> {
    let chars: Vec<char> = s.chars().collect();
    let mut parts = Vec::new();
    let (mut start, mut i) = (0, 0);
    while i < chars.len() {
        if py_space(chars[i]) && i > 0 && matches!(chars[i - 1], ',' | ';' | ':' | '-' | '–' | '—') {
            let mut j = i;
            while j < chars.len() && py_space(chars[j]) {
                j += 1;
            }
            parts.push(chars[start..i].iter().collect());
            start = j;
            i = j;
        } else {
            i += 1;
        }
    }
    parts.push(chars[start..].iter().collect());
    parts
}

fn starts_with_ci(chars: &[char], at: usize, pat: &str) -> bool {
    let mut k = at;
    for p in pat.chars() {
        match chars.get(k) {
            Some(c) if c.to_ascii_lowercase() == p => k += 1,
            _ => return false,
        }
    }
    true
}

/// `_tokenize_keep_en`: whitespace-separated words, each `<en>…</en>` span one word however many spaces it holds.
fn words_keep_en(s: &str) -> Vec<String> {
    let chars: Vec<char> = s.chars().collect();
    let mut words = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if py_space(chars[i]) {
            i += 1;
            continue;
        }
        if starts_with_ci(&chars, i, "<en>") {
            if let Some(k) = (i + 4..chars.len()).find(|&k| starts_with_ci(&chars, k, "</en>")) {
                words.push(chars[i..k + 5].iter().collect());
                i = k + 5;
                continue;
            }
        }
        let start = i;
        while i < chars.len() && !py_space(chars[i]) {
            i += 1;
        }
        words.push(chars[start..i].iter().collect());
    }
    words
}

/// A word's key for the connective and number tables (`_conn_key`).
fn conn_key(word: &str) -> String {
    word.trim_matches(|c| "\"'“”‘’()[]«»…".contains(c)).to_lowercase()
}

const CONN_WORDS: &[&str] = &["và", "nhưng", "hoặc", "song", "rồi", "nên", "vì", "nếu", "khi", "để", "do", "bởi"];

const CONN_PAIRS: &[(&str, &str)] = &[
    ("sau", "khi"),
    ("trước", "khi"),
    ("trong", "khi"),
    ("mỗi", "khi"),
    ("đến", "khi"),
    ("tới", "khi"),
    ("cho", "nên"),
    ("cho", "đến"),
    ("bởi", "vì"),
    ("nếu", "như"),
    ("tuy", "nhiên"),
    ("thế", "nhưng"),
    ("vì", "vậy"),
    ("vì", "thế"),
    ("do", "đó"),
    ("sau", "đó"),
];

/// The words the normaliser reads numbers with: a cut between two of them splits a number.
const NUMBER_WORDS: &[&str] = &[
    "không", "một", "mốt", "hai", "ba", "bốn", "tư", "năm", "lăm", "sáu", "bảy", "tám", "chín", "mười", "mươi", "trăm", "nghìn",
    "ngàn", "triệu", "tỷ", "tỉ", "linh", "lẻ", "phẩy", "chấm",
];

fn is_pair(a: &str, b: &str) -> bool {
    CONN_PAIRS.iter().any(|(x, y)| *x == a && *y == b)
}

/// `_is_number_word`. Python's `isdigit` is approximated by `char::is_numeric`; normalised text has no digits left.
fn is_number_word(word: &str) -> bool {
    let key = conn_key(word);
    NUMBER_WORDS.contains(&key.as_str()) || (!key.is_empty() && key.chars().all(char::is_numeric))
}

/// How far past the ceiling a short tail may still join the chunk before it (`_tail_slack`).
fn tail_slack(max_chars: usize) -> usize {
    15.min(max_chars / 8)
}

/// `_fits`: whether `add_len` characters, joined by a space, still fit after `cur_len`.
fn fits(cur_len: usize, add_len: usize, max_chars: usize) -> bool {
    let total = if cur_len > 0 { cur_len + 1 + add_len } else { add_len };
    let slack = tail_slack(max_chars);
    total <= max_chars || (add_len <= slack && total <= max_chars + slack)
}

/// The length of `words[start..end].join(" ")`.
fn span_len(lens: &[usize], start: usize, end: usize) -> usize {
    if end <= start { 0 } else { lens[start..end].iter().sum::<usize>() + (end - start - 1) }
}

/// `_balanced_cut`: the end of the piece starting at `start` that fits `max_chars` and comes closest to `target`,
/// preferring a cut before a connective (left piece at least `min_left`), else any word boundary that neither splits a
/// connective pair nor a number, else the ceiling itself, backed out of a pair.
fn balanced_cut(words: &[String], lens: &[usize], start: usize, target: f64, max_chars: usize, min_left: usize) -> usize {
    let mut best_nat: Option<(f64, usize)> = None;
    let mut best_plain: Option<(f64, usize)> = None;
    let mut end_cap = start + 1;
    for j in start + 1..words.len() {
        let left = span_len(lens, start, j);
        if left > max_chars {
            break;
        }
        end_cap = j;
        let (key, prev) = (conn_key(&words[j]), conn_key(&words[j - 1]));
        let next = words.get(j + 1).map(|w| conn_key(w)).unwrap_or_default();
        let d = (left as f64 - target).abs();
        let inside_pair = is_pair(&prev, &key);
        let natural = (CONN_WORDS.contains(&key.as_str()) || is_pair(&key, &next)) && !CONN_WORDS.contains(&prev.as_str());
        if natural && !inside_pair && left >= min_left && best_nat.is_none_or(|(b, _)| d < b) {
            best_nat = Some((d, j));
        }
        let plain_ok = !inside_pair && !(is_number_word(&words[j - 1]) && is_number_word(&words[j]));
        if plain_ok && best_plain.is_none_or(|(b, _)| d < b) {
            best_plain = Some((d, j));
        }
    }
    if let Some((_, j)) = best_nat.or(best_plain) {
        return j;
    }
    let mut end = end_cap;
    while end > start + 1 && end < words.len() && is_pair(&conn_key(&words[end - 1]), &conn_key(&words[end])) {
        end -= 1;
    }
    end
}

/// `_split_long_part`: a piece longer than `max_chars` with no punctuation left, cut by words into
/// `ceil(len / max_chars)` pieces of about equal length; a tail within the slack joins the piece before it.
fn split_long_part(part: &str, max_chars: usize) -> Vec<String> {
    let words = words_keep_en(part);
    let lens: Vec<usize> = words.iter().map(|w| char_len(w)).collect();
    let min_left = max_chars / 3;
    let mut pieces = Vec::new();
    let mut start = 0;
    while start < words.len() {
        let rest = span_len(&lens, start, words.len());
        if rest <= max_chars {
            pieces.push(words[start..].join(" "));
            break;
        }
        let mut full = start + 1;
        while full < words.len() && span_len(&lens, start, full + 1) <= max_chars {
            full += 1;
        }
        if fits(span_len(&lens, start, full), span_len(&lens, full, words.len()), max_chars) {
            pieces.push(words[start..].join(" "));
            break;
        }
        let n_pieces = rest.div_ceil(max_chars);
        let end = balanced_cut(&words, &lens, start, rest as f64 / n_pieces as f64, max_chars, min_left);
        pieces.push(words[start..end].join(" "));
        start = end;
    }
    pieces
}

fn join_onto(buffer: &mut String, part: &str) {
    if !buffer.is_empty() {
        buffer.push(' ');
    }
    buffer.push_str(part);
}

/// `pack_sentences_into_chunks`: sentences packed greedily, in order, into chunks of about `max_chars`. Only a sentence
/// longer than the ceiling is cut: at `,;:-` first, then by words.
pub(crate) fn pack_sentences_into_chunks(sentences: &[String], max_chars: usize) -> Vec<String> {
    let mut chunks: Vec<String> = Vec::new();
    let mut buffer = String::new();
    for sentence in sentences {
        let sentence = py_strip(sentence);
        if sentence.is_empty() {
            continue;
        }
        let len = char_len(sentence);
        if len > max_chars {
            if !buffer.is_empty() {
                chunks.push(std::mem::take(&mut buffer));
            }
            for part in split_minor(sentence) {
                let part = py_strip(&part);
                if part.is_empty() {
                    continue;
                }
                if fits(char_len(&buffer), char_len(part), max_chars) {
                    join_onto(&mut buffer, part);
                } else {
                    if !buffer.is_empty() {
                        chunks.push(std::mem::take(&mut buffer));
                    }
                    buffer = part.to_owned();
                    if char_len(&buffer) > max_chars {
                        let mut pieces = split_long_part(&buffer, max_chars);
                        buffer = pieces.pop().unwrap_or_default();
                        chunks.extend(pieces);
                    }
                }
            }
        } else if !buffer.is_empty() && !fits(char_len(&buffer), len, max_chars) {
            chunks.push(std::mem::replace(&mut buffer, sentence.to_owned()));
        } else {
            join_onto(&mut buffer, sentence);
        }
    }
    if !buffer.is_empty() {
        chunks.push(buffer);
    }
    chunks.iter().map(|c| py_strip(c)).filter(|c| !c.is_empty()).map(str::to_owned).collect()
}

/// `_classify_gap`: the boundary after a chunk, from its last mark.
fn classify_gap(chunk: &str) -> Gap {
    match chunk.trim_end_matches(py_space).chars().last() {
        Some('.' | '!' | '?') => Gap::Sentence,
        _ => Gap::Minor,
    }
}

/// `_merge_short_chunks`: while more than one chunk is left and one is shorter than `min_chars`, the shortest joins a
/// neighbour: preferably across a boundary that is not a paragraph, then the shorter neighbour, then the right one.
/// (`_effective_len` discounts emotion tokens, which [`strip_cues`] has already removed.)
fn merge_short_chunks(mut chunks: Vec<String>, mut gaps: Vec<Gap>, min_chars: usize) -> (Vec<String>, Vec<Gap>) {
    let effective = |c: &str| char_len(py_strip(c));
    while chunks.len() > 1 {
        let Some(i) = (0..chunks.len()).filter(|&k| effective(&chunks[k]) < min_chars).min_by_key(|&k| effective(&chunks[k])) else {
            break;
        };
        let key = |gap: Gap, neighbour: &str| (gap != Gap::Para, -(char_len(neighbour) as i64));
        let right = (i + 1 < chunks.len()).then(|| key(gaps[i], &chunks[i + 1]));
        let left = (i > 0).then(|| key(gaps[i - 1], &chunks[i - 1]));
        let take_right = match (right, left) {
            (Some(r), Some(l)) => r >= l,
            (r, _) => r.is_some(),
        };
        if take_right {
            let next = chunks.remove(i + 1);
            chunks[i] = format!("{} {next}", chunks[i]);
            gaps.remove(i);
        } else {
            let this = chunks.remove(i);
            chunks[i - 1] = format!("{} {this}", chunks[i - 1]);
            gaps.remove(i - 1);
        }
    }
    (chunks, gaps)
}

/// Chunks and the boundaries between them from paragraphs of normalised sentences: each paragraph packed, every chunk's
/// last mark settled by sea-g2p's `punc_norm`, the inner boundaries read from the settled marks, short chunks merged.
pub(crate) fn chunks_from_normalized(paragraphs: &[Vec<String>], max_chars: usize, min_chunk_chars: usize) -> (Vec<String>, Vec<Gap>) {
    let mut chunks: Vec<String> = Vec::new();
    let mut paras: Vec<bool> = Vec::new();
    for sentences in paragraphs {
        let packed = pack_sentences_into_chunks(sentences, max_chars);
        for (j, chunk) in packed.into_iter().enumerate() {
            if !chunks.is_empty() {
                paras.push(j == 0);
            }
            chunks.push(chunk);
        }
    }
    let chunks: Vec<String> = chunks.iter().map(|c| sea_g2p_rs::punc::apply_punc_norm(c)).collect();
    let gaps = paras.iter().enumerate().map(|(i, &para)| if para { Gap::Para } else { classify_gap(&chunks[i]) }).collect();
    merge_short_chunks(chunks, gaps, min_chunk_chars)
}

/// sea-g2p's normaliser and G2P over its phoneme dictionary (the `sea-g2p-dict` component's `sea_g2p.bin`).
pub(crate) struct Frontend {
    normalizer: Normalizer,
    g2p: G2PEngine,
}

impl Frontend {
    pub(crate) fn load(dict: &Path) -> Result<Frontend, String> {
        let path = dict.to_str().ok_or_else(|| format!("{} is not UTF-8", dict.display()))?;
        let g2p = G2PEngine::new(path).map_err(|e| format!("{}: {e}", dict.display()))?;
        // The normaliser maps the dictionary a second time, into a process-wide copy of its own (the first load wins).
        Ok(Frontend { normalizer: Normalizer::new("vi", Some(path)), g2p })
    }

    /// One sentence normalised for packing: its last mark left alone, settled only once per chunk.
    pub(crate) fn normalize_sentence(&self, sentence: &str) -> String {
        self.normalizer.normalize(sentence, false)
    }

    /// `normalize_to_chunks_v3_with_gaps` (cues removed): sentences are cut on the raw text, then normalised, so a
    /// quoted `?` is not a boundary; the chunk lengths are measured after normalisation.
    pub(crate) fn chunks(&self, text: &str) -> (Vec<String>, Vec<Gap>) {
        let normalized: Vec<Vec<String>> =
            paragraphs(&strip_cues(text)).iter().map(|sentences| sentences.iter().map(|s| self.normalize_sentence(s)).collect()).collect();
        chunks_from_normalized(&normalized, MAX_CHARS, MIN_CHUNK_CHARS)
    }

    /// A chunk's phonemes, as `phonemize_text_with_emotions` gives them for text without cues: normalised again with
    /// `punc_norm`, then G2P.
    pub(crate) fn phonemize(&self, chunk: &str) -> String {
        if chunk.is_empty() {
            return String::new();
        }
        self.g2p.phonemize(&self.normalizer.normalize(chunk, true))
    }
}

static FRAME_MARKUP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<\|emotion_\d+\|>|</?en>").unwrap());

const IPA_VOWELS: &str = "aeiouyæɐɑɒɔəɘɛɜɤɯɵøœʉʊʌɪɨɚɝᵻᵿ";

/// `syllable_count`: syllables in a sea-g2p phoneme string. A Vietnamese word is one; an English word counts its vowel
/// groups, a stress mark after a vowel group starting a new one.
pub(crate) fn syllable_count(phonemes: &str) -> usize {
    let stripped = FRAME_MARKUP.replace_all(phonemes, "");
    let mut total = 0;
    for tok in stripped.split(py_space).filter(|t| !t.is_empty()) {
        let (mut groups, mut in_v, mut consonant_seen) = (0, false, true);
        for ch in tok.chars() {
            if IPA_VOWELS.contains(ch) {
                if !in_v && consonant_seen {
                    groups += 1;
                }
                in_v = true;
                consonant_seen = false;
            } else if matches!(ch, 'ː' | 'ˈ' | 'ˌ') || ch.is_numeric() {
                if matches!(ch, 'ˈ' | 'ˌ') && groups > 0 {
                    in_v = false;
                    consonant_seen = true;
                } else {
                    in_v = false;
                }
            } else {
                in_v = false;
                consonant_seen = true;
            }
        }
        if tok.chars().any(char::is_alphabetic) {
            total += groups.max(1);
        }
    }
    total
}

/// `is_cue_only`: phonemes holding an emotion cue and no letter at all.
pub(crate) fn is_cue_only(phonemes: &str) -> bool {
    phonemes.contains("<|emotion_") && !FRAME_MARKUP.replace_all(phonemes, "").chars().any(char::is_alphabetic)
}

/// `max_expected_frames`: the most frames a chunk with these phonemes reasonably takes, 24 + 2 per phoneme character,
/// and for one to four syllables 13 + 5 per extra syllable.
pub(crate) fn max_expected_frames(phonemes: &str) -> usize {
    let stripped = FRAME_MARKUP.replace_all(phonemes, "");
    let eff_len = char_len(&stripped);
    let cap = 24 + 2 * eff_len;
    if is_cue_only(phonemes) {
        return cap.min(13);
    }
    if !phonemes.contains("<|emotion_") {
        let syl = syllable_count(phonemes).max(1);
        if syl <= 4 && eff_len <= 24 * syl {
            return cap.min(13 + 5 * (syl - 1));
        }
    }
    cap
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn golden() -> Value {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/tts/vieneu_text_golden.json");
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    fn strings(v: &Value) -> Vec<String> {
        v.as_array().unwrap().iter().map(|s| s.as_str().unwrap().to_owned()).collect()
    }

    fn nested(v: &Value) -> Vec<Vec<String>> {
        v.as_array().unwrap().iter().map(strings).collect()
    }

    fn gaps(v: &Value) -> Vec<String> {
        strings(v)
    }

    fn names(g: &[Gap]) -> Vec<String> {
        g.iter().map(|g| g.name().to_owned()).collect()
    }

    #[test]
    fn the_text_becomes_the_chunks_and_pauses_the_python_reference_gives() {
        let g = golden();
        let cases = g["cases"].as_array().unwrap();
        assert!(cases.len() >= 36);
        for case in cases {
            let name = case["name"].as_str().unwrap();
            let stripped = strip_cues(case["text"].as_str().unwrap());
            assert_eq!(stripped, case["stripped"].as_str().unwrap(), "{name}: cues");
            assert_eq!(paragraphs(&stripped), nested(&case["sentences"]), "{name}: sentences");
            let (chunks, got) = chunks_from_normalized(&nested(&case["normalized"]), MAX_CHARS, MIN_CHUNK_CHARS);
            assert_eq!(chunks, strings(&case["chunks"]), "{name}: chunks");
            assert_eq!(names(&got), gaps(&case["gaps"]), "{name}: gaps");
            let silence: Vec<f64> = got.iter().map(|g| g.silence_s()).collect();
            let want: Vec<f64> = case["silence"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
            assert_eq!(silence, want, "{name}: silence");
            for (i, ph) in strings(&case["phonemes"]).iter().enumerate() {
                assert_eq!(syllable_count(ph) as u64, case["syllables"][i].as_u64().unwrap(), "{name}: syllables of {ph}");
                assert_eq!(max_expected_frames(ph) as u64, case["max_frames"][i].as_u64().unwrap(), "{name}: frame cap of {ph}");
            }
        }
        for (kind, secs) in g["gap_silence"].as_object().unwrap() {
            let gap = [Gap::Para, Gap::Sentence, Gap::Minor].into_iter().find(|g| g.name() == kind).unwrap();
            assert_eq!(gap.silence_s(), secs.as_f64().unwrap());
        }
    }

    #[test]
    fn sentences_pack_into_the_chunks_the_python_reference_gives_at_any_ceiling() {
        for case in golden()["pack"].as_array().unwrap() {
            let max = case["max_chars"].as_u64().unwrap() as usize;
            assert_eq!(pack_sentences_into_chunks(&strings(&case["sentences"]), max), strings(&case["chunks"]), "max {max}: {}", case["sentences"]);
        }
    }

    #[test]
    fn syllables_and_frame_caps_match_the_python_reference() {
        for case in golden()["syllables"].as_array().unwrap() {
            let ph = case["phonemes"].as_str().unwrap();
            assert_eq!(syllable_count(ph) as u64, case["syllables"].as_u64().unwrap(), "{ph:?}");
            assert_eq!(max_expected_frames(ph) as u64, case["max_frames"].as_u64().unwrap(), "{ph:?}");
        }
    }

    #[test]
    fn a_quoted_question_is_not_a_boundary_and_an_unclosed_quote_does_not_swallow_the_rest() {
        assert_eq!(split_into_sentences("Anh hỏi \"thật không?\" rồi đi. Xong."), ["Anh hỏi \"thật không?\" rồi đi.", "Xong."]);
        assert_eq!(split_into_sentences("Mở \"ngoặc. Câu hai? Ba."), ["Mở \"ngoặc.", "Câu hai?", "Ba."]);
        assert_eq!(split_into_sentences("Giá 3.5 triệu."), ["Giá 3.5 triệu."]);
        assert!(split_into_sentences("").is_empty());
    }

    #[test]
    fn only_the_cues_vieneu_knows_are_removed() {
        assert_eq!(strip_cues("a [Cười] b <|emotion_7|> c [ghi chú] d"), "a   b   c [ghi chú] d");
        assert_eq!(strip_cues("[ clear throat ]"), " ");
    }

    /// The normaliser and the G2P on the real dictionary. `PPM_RS_TTS_ASSETS` names a folder holding `sea_g2p.bin`
    /// (sea-g2p v0.11.0, 63 MB: the `sea-g2p-dict` component, or the reference venv's `site-packages/sea_g2p`).
    #[test]
    #[ignore = "needs sea-g2p's 63 MB dictionary in PPM_RS_TTS_ASSETS"]
    fn normalised_sentences_chunks_and_phonemes_match_the_python_reference() {
        let dir = std::path::PathBuf::from(std::env::var_os("PPM_RS_TTS_ASSETS").expect("set PPM_RS_TTS_ASSETS"));
        let t = std::time::Instant::now();
        let fe = Frontend::load(&dir.join("sea_g2p.bin")).unwrap();
        eprintln!("text: dictionary loaded in {} ms", t.elapsed().as_millis());
        let t = std::time::Instant::now();
        let g = golden();
        for case in g["cases"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let normalized: Vec<Vec<String>> = nested(&case["sentences"]).iter().map(|p| p.iter().map(|s| fe.normalize_sentence(s)).collect()).collect();
            assert_eq!(normalized, nested(&case["normalized"]), "{name}: normalised");
            let (chunks, got) = fe.chunks(case["text"].as_str().unwrap());
            assert_eq!(chunks, strings(&case["chunks"]), "{name}: chunks");
            assert_eq!(names(&got), gaps(&case["gaps"]), "{name}: gaps");
            let phonemes: Vec<String> = chunks.iter().map(|c| fe.phonemize(c)).collect();
            assert_eq!(phonemes, strings(&case["phonemes"]), "{name}: phonemes");
        }
        eprintln!("text: {} cases in {} ms", g["cases"].as_array().unwrap().len(), t.elapsed().as_millis());
    }
}
