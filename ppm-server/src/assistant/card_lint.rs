//! A fixed-rule look at a decision card before it is filed: what made the user write back "là sao?" instead of
//! answering. Measured on two weeks of real manager cards, the user replied with a question to about one card in four,
//! and the cards that drew questions most were those whose title did not say what the user was to do, titles over
//! about 110 characters, cards pointing at "step 2" or "option B" without saying what that is, and cards of a numbered
//! series ("3/8") that could not be read alone. Length itself mattered much less than these.
//!
//! The rules are plain text checks, so they run in microseconds and never time out the way an AI check can. A card
//! that breaks one is refused back to the manager with the exact fix; after `PASS_AFTER_REFUSALS` refusals in a row
//! the next try is filed anyway, so a manager that cannot satisfy a rule never keeps a decision from the user. An urgent
//! card is never sent back: an alarm must not wait a round trip, so it is filed at once and the manager is told what to
//! fix in place with `report_update`. Off when
//! the user turns off Settings → PPM Assistant → "Check that cards say what I need to do" (`assistant.card_lint`).
use super::telegram::card_format::units;
use regex::Regex;
use serde_json::{Map, Value};
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
};

/// The settings key, under the Assistant's settings.
pub const SETTING: &str = "card_lint";
/// The longest title the check lets through. The hard limit stays `REPORT_TITLE_MAX` (120).
pub const TITLE_SOFT_MAX: usize = 90;
/// How many refusals in a row before the next try is filed as written.
pub const PASS_AFTER_REFUSALS: u32 = 2;
/// How long a refusal counts towards the limit above.
const REFUSAL_MEMORY_MS: i64 = 30 * 60_000;
/// The shortest first line a numbered-series card may open with: enough to name what the series is about.
const SERIES_CONTEXT_MIN: usize = 25;

/// Whether the user left the check on (default on, like the button check).
pub fn enabled(assistant_settings: &Value) -> bool {
    assistant_settings[SETTING].as_bool().unwrap_or(true)
}

/// A title that says what the user is to do: a question, or a verb addressed to them, in Vietnamese or English.
static ASKS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)\?",
        r"|\b(?:anh|you)\s+(?:\w+\s+){0,2}?(?:chọn|duyệt|quyết|bấm|xem|ok|trả lời|đăng nhập|gửi|nhận|kiểm|đọc|nghe|thử",
        r"|cài|bật|tắt|tạo|dán|nhập|ký|xác nhận|đồng ý|chốt|cho ý kiến|login|đổi|mở|reset|lấy|tải|chạy|xoá|xóa|đăng|quét|sửa|cấp)\b",
        r"|\b(?:cần|nhờ|chờ|đợi) anh\b|\bxin (?:ok|duyệt|phép|anh)\b|\banh ok\b",
        r"|\bok (?:đăng|gửi|merge|chạy|làm|xoá|xóa|cài)\b|\bduyệt\b|\bchọn\b|\bchốt\b",
        r"|\blà gì\b|\blà sao\b|\bcó nên\b|\bhay không\b|\bhay chưa\b|\bđược không\b|\b(?:không|chưa|nào|gì|sao)\s*$",
        r"|\b(?:approve|choose|pick|decide|confirm|review|sign in|log in|reply|answer|okay|go ahead)\b",
        r"|\bok to\b|\bneeds? you\b|\byour (?:call|ok|approval|go-ahead)\b|\bshould (?:we|i)\b",
    ))
    .unwrap()
});

/// "bước 2", "cách B", "câu 4", "Control 1", "option A", "mục #12": a pointer at an item listed somewhere else. The
/// letter form is case-sensitive so ordinary words are not taken for an item letter.
static ITEM_REF: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i:\b(bước|câu|mục|cách|phương án|nguyên tắc|control|step|option|question|point))\s+#?(\d{1,2}|[A-D])\b").unwrap()
});

/// A number right after an item pointer that is a quantity, not an item ("mỗi câu 64 ký tự").
static QUANTITY_AFTER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^\s*(?:ký tự|chữ|giây|phút|ngày|giờ|lần|người|%|gb|mb|characters?|seconds?|minutes?|days?)").unwrap());

/// One card of a numbered series, only in a form that cannot be a date: a series word in front ("mục 3/8", "câu 2/5",
/// "Q11/11"), brackets ("(1/3)", "[2/4]"), or a colon right after the counter ("1/3: …"). A bare "10/12 …" or "10/12
/// 14:30" is a day and month, never a series.
static SERIES_WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(?:mục|câu|phần|bước|việc|thẻ|item|part|q)\s*(\d{1,2})\s*/\s*(\d{1,2})\b").unwrap());
static SERIES_BRACKET: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[(\[]\s*(\d{1,2})\s*/\s*(\d{1,2})\s*[)\]]").unwrap());
static SERIES_COLON: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:^|\s)(\d{1,2})\s*/\s*(\d{1,2})\s*:").unwrap());
/// The longest run counted as a series: more is a total of something else, or a date.
const SERIES_MAX: u32 = 20;

/// A first line that opens with the manager's recommendation or why it asks.
static RECOMMENDS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)đề xuất|khuyên|\bnên\b|gợi ý|em chọn|em sẽ|vì sao hỏi|tại sao hỏi|recommend|suggest|propose|\bshould\b|\bi'd\b|why i ask").unwrap()
});

/// What the check found: `refuse` sends the card back, `advise` only rides on the filed card's answer.
#[derive(Debug, Default, PartialEq)]
pub struct Findings {
    pub refuse: Vec<String>,
    pub advise: Vec<String>,
}

/// The parts of a report the rules read.
pub struct CardText<'a> {
    pub kind: &'a str,
    pub title: &'a str,
    pub body: &'a str,
    pub option_labels: Vec<&'a str>,
    pub has_draft: bool,
    /// The OK says what it does (`does`): pressing it is the thing to do.
    pub ok_does: bool,
}

impl<'a> CardText<'a> {
    pub fn from_args(args: &'a Map<String, Value>) -> Self {
        let option_labels = args
            .get("options")
            .and_then(Value::as_array)
            .map(|opts| opts.iter().filter_map(|o| o.get("label").and_then(Value::as_str)).collect())
            .unwrap_or_default();
        CardText {
            kind: args.get("kind").and_then(Value::as_str).unwrap_or(""),
            title: args.get("title").and_then(Value::as_str).unwrap_or(""),
            body: args.get("body").and_then(Value::as_str).unwrap_or(""),
            option_labels,
            has_draft: args.get("draft").is_some_and(|d| !d.is_null()),
            ok_does: args.get("does").and_then(Value::as_str).is_some_and(|d| !d.trim().is_empty()),
        }
    }
}

/// Whether the title says what the user is to do. Buttons, a draft to send and an OK that says what it does say it
/// themselves, so such a card passes whatever its title ("Merge PR #512 vào main" with its OK's `does`).
fn says_what_to_do(card: &CardText<'_>) -> bool {
    card.option_labels.len() >= 2 || card.has_draft || card.ok_does || ASKS.is_match(card.title.trim())
}

/// True when the byte offset sits inside an open bracket: "(mục 09 của luật dự án)" cites a document, it does not
/// point at a list the user should know.
fn inside_brackets(text: &str, at: usize) -> bool {
    let before = &text[..at];
    match (before.rfind('('), before.rfind(')')) {
        (Some(open), Some(close)) => open > close,
        (Some(_), None) => true,
        _ => false,
    }
}

/// Whether the card itself says what "<word> <id>" is: "cách B: …", "Bước 2 xong: …", "câu 4 (…)", "option A is …",
/// or a button named after it.
fn explained(word: &str, id: &str, text: &str, option_labels: &[&str]) -> bool {
    let head = format!(r"(?i)\b{}\s+#?{}", regex::escape(word), regex::escape(id));
    let defined = Regex::new(&format!(
        r"{head}(?:\*\*)?\s*(?:\*\*)?\s*(?:[:=(—–]|-\s|là\b|is\b|means\b|xong\b|done\b|đã\b|đang\b|gồm\b)"
    ));
    if defined.is_ok_and(|re| re.is_match(text)) {
        return true;
    }
    let named = Regex::new(&format!(r"{head}\b"));
    named.is_ok_and(|re| option_labels.iter().any(|label| re.is_match(label)))
}

/// The first item pointer the card does not explain, as written ("cách B").
fn dangling_reference(card: &CardText<'_>) -> Option<String> {
    let text = format!("{}\n{}", card.title, card.body);
    for m in ITEM_REF.captures_iter(&text) {
        let whole = m.get(0).unwrap();
        let (word, id) = (&m[1], &m[2]);
        if id.parse::<u32>().is_ok_and(|n| !(1..=20).contains(&n)) {
            continue;
        }
        let after = &text[whole.end()..];
        // "mục 6/8" is a series counter, which the series rule reads; a bracket cites a document.
        if after.starts_with('/') || inside_brackets(&text, whole.start()) || QUANTITY_AFTER.is_match(after) {
            continue;
        }
        // "Bước 2 cần anh login." opens a sentence that says what the step is.
        let opens_sentence = text[..whole.start()].trim_end().chars().last().is_none_or(|c| matches!(c, '.' | '\n' | ':' | '-' | '•' | '*' | ';'));
        if !opens_sentence && !explained(word, id, &text, &card.option_labels) {
            return Some(whole.as_str().to_owned());
        }
    }
    None
}

/// "N/M" when the title is one card of a numbered series.
pub fn series_position(title: &str) -> Option<(u32, u32)> {
    series_match(title).map(|(_, n, total)| (n, total))
}

/// Where a numbered series' counter starts in the title (a byte offset), with N and M.
pub fn series_match(title: &str) -> Option<(usize, u32, u32)> {
    [&*SERIES_WORD, &*SERIES_BRACKET, &*SERIES_COLON]
        .into_iter()
        .flat_map(|re| re.captures_iter(title).collect::<Vec<_>>())
        .filter_map(|m| {
            let (n, total) = (m[1].parse::<u32>().ok()?, m[2].parse::<u32>().ok()?);
            ((1..=total).contains(&n) && (2..=SERIES_MAX).contains(&total)).then(|| (m.get(1).unwrap().start(), n, total))
        })
        .min_by_key(|(at, _, _)| *at)
}

fn first_line(body: &str) -> &str {
    body.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("")
}

/// Whether a series card opens with a line that stands on its own (not a bullet, long enough to name the matter).
fn series_card_stands_alone(body: &str) -> bool {
    let line = first_line(body);
    let bullet = line.starts_with(['-', '*', '•', '+']) || line.split_once(". ").is_some_and(|(n, _)| n.parse::<u32>().is_ok());
    units(line) >= SERIES_CONTEXT_MIN && !bullet
}

/// Runs every rule on a decision or urgent card. Other kinds are never checked.
pub fn check(card: &CardText<'_>) -> Findings {
    let mut found = Findings::default();
    if !matches!(card.kind, "needs_decision" | "urgent") {
        return found;
    }
    if !says_what_to_do(card) {
        found.refuse.push(
            "The title does not say what the user is to do. Say it in the title (\"…: OK to send?\", \"Choose X or Y?\", \"anh duyệt … không?\"), or give the choices as `options`."
                .into(),
        );
    }
    let length = units(card.title.trim());
    if length > TITLE_SOFT_MAX {
        found.refuse.push(format!(
            "The title is {length} characters: keep it to {TITLE_SOFT_MAX}. The user reads it first, often on a phone; move the detail into the body."
        ));
    }
    if let Some(item) = dangling_reference(card) {
        found.refuse.push(format!(
            "\"{item}\" points at something this card does not explain. Say in a few words what it is (\"{item}: …\") or leave it out: the user cannot see your earlier cards or files from here."
        ));
    }
    if let Some((n, total)) = series_position(card.title) {
        if !series_card_stands_alone(card.body) {
            found.refuse.push(format!(
                "This is card {n}/{total} of a series: open the body with one line saying what the whole series is about, so the user can answer this card on its own."
            ));
        }
    }
    let decision = card.kind == "needs_decision" && card.option_labels.len() >= 2 && !card.has_draft;
    if decision && !RECOMMENDS.is_match(first_line(card.body)) {
        found.advise.push("Next time open the body with your recommendation and why, in one line, then the details.".into());
    }
    found
}

/// What becomes of a card after the check.
#[derive(Debug, PartialEq)]
pub enum Gate {
    /// File it, adding this to the manager's answer when there is something to say.
    File(Option<String>),
    /// Send this back instead of filing.
    Refuse(String),
}

/// Refusals per manager chat, with when the last one was. In memory: a restart only costs one more rewrite.
static REFUSALS: LazyLock<Mutex<HashMap<String, (u32, i64)>>> = LazyLock::new(Default::default);

fn refusals_now(session_id: &str, now: i64) -> u32 {
    let mut all = REFUSALS.lock().unwrap();
    all.retain(|_, (_, at)| now - *at < REFUSAL_MEMORY_MS);
    all.get(session_id).map_or(0, |(n, _)| *n)
}

fn note_refusal(session_id: &str, now: i64) {
    let mut all = REFUSALS.lock().unwrap();
    let entry = all.entry(session_id.to_owned()).or_insert((0, now));
    entry.0 += 1;
    entry.1 = now;
}

fn forget_refusals(session_id: &str) {
    REFUSALS.lock().unwrap().remove(session_id);
}

fn bullets(lines: &[String]) -> String {
    lines.iter().map(|l| format!("- {l}")).collect::<Vec<_>>().join("\n")
}

/// Checks a report before it is filed. Counted per manager chat rather than per title, because fixing a title changes
/// it: a manager refused twice in a row has its next card filed whatever it says.
pub fn gate(args: &Map<String, Value>, session_id: &str, assistant_settings: &Value, now: i64) -> Gate {
    if !enabled(assistant_settings) {
        return Gate::File(None);
    }
    let card = CardText::from_args(args);
    if !matches!(card.kind, "needs_decision" | "urgent") {
        // A report is not a card the check reads: it neither counts as a fixed card nor resets the count.
        return Gate::File(None);
    }
    let found = check(&card);
    let advice = (!found.advise.is_empty()).then(|| bullets(&found.advise));
    if card.kind == "urgent" {
        // An urgent card neither counts towards a decision card's refusals nor resets them.
        if found.refuse.is_empty() {
            return Gate::File(advice);
        }
        let mut lines = found.refuse;
        lines.extend(found.advise);
        return Gate::File(Some(format!(
            "Shown to the user at once (an urgent card is never held back), but PPM's card check found what makes it hard to answer without asking back:\n{}\nFix it in place now with `report_update`.",
            bullets(&lines)
        )));
    }
    if found.refuse.is_empty() {
        forget_refusals(session_id);
        return Gate::File(advice);
    }
    if refusals_now(session_id, now) >= PASS_AFTER_REFUSALS {
        forget_refusals(session_id);
        let mut lines = found.refuse;
        lines.extend(found.advise);
        return Gate::File(Some(format!(
            "Filed after PPM's card check refused your cards {PASS_AFTER_REFUSALS} times in a row, so the user is not kept waiting. It still found:\n{}\nFix it now with `report_update` if the user may misread it.",
            bullets(&lines)
        )));
    }
    note_refusal(session_id, now);
    Gate::Refuse(format!(
        "Not filed: PPM's card check found what makes cards like this hard for the user to answer without asking back.\n{}\nFix these and call again.",
        bullets(&found.refuse)
    ))
}

#[cfg(test)]
#[path = "card_lint_tests.rs"]
mod tests;
