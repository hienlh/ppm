//! Turns a model's answer into a suggestion worth showing, or nothing (TS `suggestion-filter.ts`). Every rejection has a
//! reason so the trace can say why a turn got no suggestion.
//!
//! The rules mirror the prompt's: one line a person would type, not code, not a question, not the assistant talking, not
//! praise. A suggestion that contains a held vault value or anything shaped like a secret is dropped whole — the
//! scrubber's `[vault:name]` replacement is no message to offer.
//!
//! The patterns are TS's JavaScript ones, run by `regress` so `\b`, `\s` and the `i` flag mean what they mean there.
use std::sync::LazyLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Rejection {
    Empty,
    Code,
    MultiLine,
    Question,
    AssistantVoice,
    Evaluative,
    Placeholder,
    TooLong,
    Secret,
    Markup,
}

fn js(pattern: &str, flags: &str) -> regress::Regex {
    regress::Regex::with_flags(pattern, flags).unwrap_or_else(|e| panic!("{pattern}: {e}"))
}

// `\b` only knows ASCII letters, so the Vietnamese phrases end at a space, punctuation or the end.
const VI_END: &str = r"(?=[\s,.!:;]|$)";
static AI_VOICE: LazyLock<regress::Regex> = LazyLock::new(|| {
    js(&format!(r"^(?:i(?:'ll| will| can| would|'m going to| have| 've)\b|let me\b|here(?:'s| is| are)\b|sure\b|certainly\b|of course\b|okay,? i\b|great,? i\b|(?:tôi sẽ|để tôi|dưới đây|đây là|mình sẽ|em sẽ|vâng|dạ){VI_END})"), "i")
});
static EVALUATIVE: LazyLock<regress::Regex> = LazyLock::new(|| {
    js(&format!(r"^(?:thanks?\b|thank you\b|thx\b|looks? good\b|lgtm\b|great\b|perfect\b|nice\b|awesome\b|good job\b|well done\b|(?:cảm ơn|cám ơn|tốt lắm|hay quá|tuyệt|ok cảm ơn){VI_END})"), "i")
});
static PLACEHOLDER: LazyLock<regress::Regex> =
    LazyLock::new(|| js(r"^(?:none|nothing|n\/a|null|no suggestion|no message|\(.*\)|_\(.*\)_|-+|\.\.\.|…)$", "i"));
static NEXT: LazyLock<regress::Regex> = LazyLock::new(|| js(r"<next>([\s\S]*?)<\/next>", "i"));
static MARKUP: LazyLock<regress::Regex> = LazyLock::new(|| js(r"<\/?[a-z][\w-]*[^>]*>", "i"));
static QUESTION: LazyLock<regress::Regex> = LazyLock::new(|| js(r"[?？]\s*$", ""));
static CODE_LINE: LazyLock<regress::Regex> =
    LazyLock::new(|| js(r"[{};]\s*$|^\s*(?:const|let|var|import|export|function|def|class|return)\b|=>", ""));
static VAULT_MARK: LazyLock<regress::Regex> = LazyLock::new(|| js(r"\[vault:[^\]]*\]", "i"));
static WS: LazyLock<regress::Regex> = LazyLock::new(|| js(r"\s+", ""));

/// The text inside `<next>…</next>` when present; otherwise the answer as given.
fn unwrap(raw: &str) -> &str {
    match NEXT.find(raw).and_then(|m| m.group(1)) {
        Some(r) => &raw[r],
        None => raw,
    }
}

fn count_words(s: &str) -> usize {
    let mut words = 0;
    let mut last = 0;
    for m in WS.find_iter(s) {
        if m.start() > last {
            words += 1;
        }
        last = m.end();
    }
    if s.len() > last {
        words += 1;
    }
    words
}

/// Quotes the model put around the whole message are not part of it; a backtick is (`ppm pull`).
fn unquote(text: &str) -> &str {
    let mut chars = text.chars();
    let (Some(first), Some(last)) = (chars.next(), chars.next_back()) else { return text };
    // The same straight quote at both ends, or a matching curly pair.
    if matches!((first, last), ('"', '"') | ('\'', '\'') | ('“', '”') | ('‘', '’')) {
        crate::basic::appearance::js_trim(&text[first.len_utf8()..text.len() - last.len_utf8()])
    } else {
        text
    }
}

/// TS `cleanSuggestion`. `held_secret` says whether the text repeats a vault value held for the chat.
pub(crate) fn clean(raw: &str, held_secret: &dyn Fn(&str) -> bool) -> Result<String, Rejection> {
    let inner = unwrap(raw);
    if inner.contains("```") {
        return Err(Rejection::Code);
    }
    let mut text = crate::basic::appearance::js_trim(inner);
    if text.is_empty() {
        return Err(Rejection::Empty);
    }
    if text.contains('\n') {
        return Err(Rejection::MultiLine);
    }
    text = unquote(text);
    if text.is_empty() {
        return Err(Rejection::Empty);
    }
    if PLACEHOLDER.find(text).is_some() {
        return Err(Rejection::Placeholder);
    }
    if MARKUP.find(text).is_some() {
        return Err(Rejection::Markup);
    }
    if QUESTION.find(text).is_some() {
        return Err(Rejection::Question);
    }
    if AI_VOICE.find(text).is_some() {
        return Err(Rejection::AssistantVoice);
    }
    if EVALUATIVE.find(text).is_some() && count_words(text) <= 4 {
        return Err(Rejection::Evaluative);
    }
    // A line that reads as code rather than words: an assignment, a call ending the line, braces.
    if CODE_LINE.find(text).is_some() {
        return Err(Rejection::Code);
    }
    if super::utf16_len(text) > super::MAX_CHARS || count_words(text) > 25 {
        return Err(Rejection::TooLong);
    }
    if crate::logs::redact::holds_secret(text) || VAULT_MARK.find(text).is_some() || held_secret(text) {
        return Err(Rejection::Secret);
    }
    Ok(text.to_owned())
}
