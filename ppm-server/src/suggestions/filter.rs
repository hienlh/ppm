//! Turns a model's answer into a suggestion worth showing, or nothing (TS `suggestion-filter.ts`). Every rejection has a
//! reason so the trace can say why a turn got no suggestion.
//!
//! The rules mirror the prompt's: one line a person would type, not code, not a question, not the assistant talking, not
//! praise. A suggestion that contains a held vault value or anything shaped like a secret is dropped whole: the
//! scrubber's `[vault:name]` replacement is no message to offer. The patterns are the reference's JavaScript ones, run by
//! `regress`, so `\b`, `\s` and the `i` flag mean what they meant there.
use super::prompt::{js_len, js_space};
use super::settings::MAX_CHARS;
use std::sync::LazyLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rejection {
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
static NEXT_TAG: LazyLock<regress::Regex> = LazyLock::new(|| js(r"<next>([\s\S]*?)<\/next>", "i"));
static QUOTED: LazyLock<regress::Regex> = LazyLock::new(|| js(r#"^(["'“‘])([\s\S]*)(["'”’])$"#, ""));
static MARKUP: LazyLock<regress::Regex> = LazyLock::new(|| js(r"<\/?[a-z][\w-]*[^>]*>", "i"));
static QUESTION: LazyLock<regress::Regex> = LazyLock::new(|| js(r"[?？]\s*$", ""));
static CODE_LINE: LazyLock<regress::Regex> =
    LazyLock::new(|| js(r"[{};]\s*$|^\s*(?:const|let|var|import|export|function|def|class|return)\b|=>", ""));
static VAULT_TAG: LazyLock<regress::Regex> = LazyLock::new(|| js(r"\[vault:[^\]]*\]", "i"));

fn count_words(s: &str) -> usize {
    s.split(js_space).filter(|w| !w.is_empty()).count()
}

fn js_trim(s: &str) -> &str {
    crate::basic::appearance::js_trim(s)
}

/// The text inside <next>…</next> when present; otherwise the answer as given.
fn unwrap(raw: &str) -> &str {
    match NEXT_TAG.find(raw).and_then(|m| m.group(1)) {
        Some(inner) => &raw[inner],
        None => raw,
    }
}

/// `cleanSuggestion`: the text to show, or why there is none. `held_secret` says whether the text holds a vault value
/// held for the chat.
pub fn clean(raw: &str, held_secret: &dyn Fn(&str) -> bool) -> Result<String, Rejection> {
    let inner = unwrap(raw);
    if inner.contains("```") {
        return Err(Rejection::Code);
    }
    let mut text = js_trim(inner).to_owned();
    if text.is_empty() {
        return Err(Rejection::Empty);
    }
    if text.contains('\n') {
        return Err(Rejection::MultiLine);
    }
    // Quotes the model put around the whole message are not part of it; a backtick is (`ppm pull`).
    if let Some(m) = QUOTED.find(&text) {
        let (open, close) = (&text[m.group(1).unwrap()], &text[m.group(3).unwrap()]);
        if open == close || (open == "“" && close == "”") || (open == "‘" && close == "’") {
            text = js_trim(&text[m.group(2).unwrap()]).to_owned();
        }
    }
    if text.is_empty() {
        return Err(Rejection::Empty);
    }
    if PLACEHOLDER.find(&text).is_some() {
        return Err(Rejection::Placeholder);
    }
    if MARKUP.find(&text).is_some() {
        return Err(Rejection::Markup);
    }
    if QUESTION.find(&text).is_some() {
        return Err(Rejection::Question);
    }
    if AI_VOICE.find(&text).is_some() {
        return Err(Rejection::AssistantVoice);
    }
    if EVALUATIVE.find(&text).is_some() && count_words(&text) <= 4 {
        return Err(Rejection::Evaluative);
    }
    // A line that reads as code rather than words: an assignment, a call ending the line, braces.
    if CODE_LINE.find(&text).is_some() {
        return Err(Rejection::Code);
    }
    if js_len(&text) > MAX_CHARS || count_words(&text) > 25 {
        return Err(Rejection::TooLong);
    }
    if crate::logs::redact::has_secret(&text) || VAULT_TAG.find(&text).is_some() || held_secret(&text) {
        return Err(Rejection::Secret);
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(raw: &str) -> Result<String, Rejection> {
        clean(raw, &|_| false)
    }

    #[test]
    fn takes_the_text_inside_next() {
        assert_eq!(ok("<next>run the tests</next>"), Ok("run the tests".into()));
        assert_eq!(ok("run the tests"), Ok("run the tests".into()));
        assert_eq!(ok("<next>\"commit this\"</next>"), Ok("commit this".into()));
    }

    #[test]
    fn keeps_backticks_the_person_would_type() {
        assert_eq!(ok("<next>rename it to `ppm pull`</next>"), Ok("rename it to `ppm pull`".into()));
    }

    #[test]
    fn rejects_what_no_person_would_send() {
        let long = format!("<next>{}</next>", "word ".repeat(30));
        for (raw, reason) in [
            ("<next></next>", Rejection::Empty),
            ("<next>(no suggestion)</next>", Rejection::Placeholder),
            ("```ts\nexpect(x).toBe(1)\n```", Rejection::Code),
            ("<next>const x = 1;</next>", Rejection::Code),
            ("<next>one\ntwo</next>", Rejection::MultiLine),
            ("<next>what about weeks?</next>", Rejection::Question),
            ("<next>I'll run the tests now</next>", Rejection::AssistantVoice),
            ("<next>Tôi sẽ chạy test</next>", Rejection::AssistantVoice),
            ("<next>thanks!</next>", Rejection::Evaluative),
            ("<next>cảm ơn</next>", Rejection::Evaluative),
            (long.as_str(), Rejection::TooLong),
            ("<next>use key sk-ant-api03-abcdefghijklmnopqrstuvwxyz123456</next>", Rejection::Secret),
            ("<next>paste [vault:bank] here</next>", Rejection::Secret),
            ("<next><signal type=\"empty\" /></next>", Rejection::Markup),
        ] {
            assert_eq!(ok(raw), Err(reason), "{raw}");
        }
    }

    #[test]
    fn a_held_vault_value_in_the_suggestion_drops_it() {
        assert_eq!(clean("<next>use 4111 2222 3333</next>", &|t| t.contains("4111")), Err(Rejection::Secret));
    }
}
