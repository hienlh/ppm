//! What a PPM Assistant card says on Telegram, per kind and per project detail level, and which of its buttons may be
//! offered (TS `assistant-telegram-card-kinds.ts`). Allow/OK is a promise that the person saw what they agree to: a
//! button is offered only when the whole decision is shown, nothing in it was hidden as a secret, and it fits one
//! message. `cardOkOffered` (`assistant/card_ok.rs`) asks this module what the Telegram copy would carry, so PPM and
//! Telegram never disagree. Every manager-written string is redacted, escaped and has its hidden characters made
//! visible. The card is the JSON the card routes answer with, so the same value drives both.
use super::markdown::{markdown_to_telegram_html, split_telegram_html};
use super::redact::redact_secrets;
use crate::notifications::format::{escape_html, truncate_text};
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

/// The most a card's own text may take as Telegram counts it, leaving room under 4096 for the link and the end line.
pub const TELEGRAM_CARD_ROOM: usize = 3800;
/// The most the deciding part may take, in visible characters, for a button to be offered.
pub const REVIEW_FIT_MAX: usize = 3500;
pub const TOO_LONG_NOTE: &str = "Too long to review here — open it in PPM to decide.";
pub const CHOICES_IN_PPM_NOTE: &str = "Too long to choose from with a button, or a part was hidden — reply with your choice in your own words.";
pub const REPLY_HINT: &str = "Reply to this message to answer in your own words.";
/// A decision card with no manager chat to take an answer (ppm/121): no button can answer it, and a reply goes to the
/// Assistant as an ordinary message (`forward_user_words`), so this line replaces the too-long notes and [`REPLY_HINT`].
pub const NO_MANAGER_HINT: &str = "This project has no manager chat, so no button answers this card. Reply to this message to tell the Assistant.";
const RULES_IN_PPM_NOTE: &str = "Not the whole change, or too long to review here — open it in PPM to see it whole and approve it.";
const RULES_IN_PPM_LINK: &str = "Open the whole change in PPM";
const PREVIEW_MAX: usize = 1200;
const BODY_MAX: usize = 1500;
const DIGEST_TELEGRAM_MAX: usize = 3200;
const TELEGRAM_UPLOAD_MAX_BYTES: u64 = 50 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Detail {
    Full,
    Title,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Op {
    Ok,
    Choose,
    /// A button on a multi-select card that ticks or unticks its option (the card stays open).
    Toggle,
    /// The multi-select card's "Send (N)": sends what is ticked.
    SendChoices,
    Approve,
    Revert,
    /// A lesson card's Save, to the target the reviewer picked (ppm/154).
    LessonSave,
    /// A lesson card's Not useful, or Dismiss on a blocked one.
    LessonReject,
    /// A retire card's Remove: the lesson taken out through its undo path (ppm/154 phase C).
    LessonRemove,
    /// A retire card's Keep: nothing changes.
    LessonKeep,
    /// A retire card's Lock: kept, and never asked about again.
    LessonLock,
    /// The "Lessons today" card's Save all (ppm/154 phase D3).
    LessonsSaveAll,
    /// The "Lessons today" card's Review each: a card per lesson.
    LessonsReviewEach,
    /// A pause card between two AI chats: "Let them keep talking" (`ai_messages::pairs::resume`).
    ResumePair,
}

/// The tick a toggle button shows, and the text of the Send button for `n` ticked options.
pub const TICK_ON: &str = "☑";
pub const TICK_OFF: &str = "☐";
pub fn send_choices_text(n: usize) -> String {
    format!("Send ({n})")
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Button {
    pub text: String,
    pub op: Op,
    pub option_id: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Formatted {
    pub html: String,
    pub buttons: Vec<Button>,
}

/// The card as the formatter reads it: the card routes' JSON, with the `okOffered` it should be judged under and the
/// address a file's link starts from (`notificationLink`; none when it is not known).
#[derive(Clone, Copy)]
pub struct CardView<'a> {
    pub card: &'a Value,
    pub ok_offered: bool,
    pub file_link_base: Option<&'a str>,
    /// A decision card with no manager chat to forward an answer to (`!replies_to_manager`); the TS corpus has none.
    pub no_manager: bool,
}

fn look(kind: &str) -> (&'static str, &'static str) {
    match kind {
        "needs_decision" => ("🔔", "Needs your decision"),
        "urgent" => ("⚠️", "Urgent"),
        "approval" => ("🔐", "Needs your approval"),
        "question" => ("❓", "Needs your answer"),
        "done" => ("✅", "Done"),
        "failed" => ("❌", "Failed"),
        "digest" => ("☕", "Morning digest"),
        "rules_note" => ("📝", "Rules updated"),
        "rules_change" => ("📝", "Rules change waiting"),
        "budget" => ("⏸", "Assistant paused messaging"),
        "lesson" => ("💡", "PPM learned something"),
        _ => ("🔔", ""),
    }
}

/// The icon a card of this kind leads with, as its line on the pinned card desk shows it too.
pub fn card_icon(kind: &str) -> &'static str {
    look(kind).0
}

pub(crate) fn units(s: &str) -> usize {
    s.encode_utf16().count()
}

/// JavaScript's whitespace (`\s`, `trim`): wider than `char::is_whitespace` (it holds U+FEFF).
pub(crate) fn js_space(c: char) -> bool {
    matches!(c, '\u{9}'..='\u{d}' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
}

/// The longest prefix of `s` that is at most `n` UTF-16 units.
pub(crate) fn prefix(s: &str, n: usize) -> &str {
    let mut used = 0;
    for (at, c) in s.char_indices() {
        used += c.len_utf16();
        if used > n {
            return &s[..at];
        }
    }
    s
}

pub(crate) fn one_line(s: &str) -> String {
    s.split(js_space).filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ")
}

static HIDDEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[[\p{Cc}\p{Cf}\p{Default_Ignorable_Code_Point}\x{2028}\x{2029}]--[\t\n]]").unwrap());

/// `text` with every character that draws nothing, or reorders what does, shown as `⟨U+XXXX⟩`.
pub fn escape_hidden_characters(text: &str) -> String {
    HIDDEN.replace_all(text, |c: &regex::Captures| format!("⟨U+{:04X}⟩", c[0].chars().next().map_or(0, |c| c as u32))).into_owned()
}

/// What Telegram counts of `html`: tags gone, an entity one character.
pub fn visible_length(html: &str) -> usize {
    static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]*>").unwrap());
    static ENTITY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"&(?:amp|lt|gt|quot|#39|#x27);").unwrap());
    units(&ENTITY.replace_all(&TAG.replace_all(html, ""), "x"))
}

/// A manager-written line: hidden characters revealed, secrets hidden (counted), then escaped.
pub fn clean(text: &str, hidden: &mut usize) -> String {
    let (redacted, n) = redact_secrets(&escape_hidden_characters(text));
    *hidden += n;
    escape_html(&redacted)
}

/// A draft's recipient as Telegram HTML, the place it replies into as a link (`draftToHtml`). The address is escaped for
/// the attribute; one that redaction would touch stays plain text, so a secret in a URL never reaches Telegram inside a
/// link either.
pub fn draft_to_html(draft: &Value, hidden: &mut usize) -> String {
    let to = one_line(s(draft, "to"));
    crate::assistant::card_draft_link::draft_to_parts(&to, draft["link"].as_str())
        .into_iter()
        .map(|part| {
            let text = clean(&part.text, hidden);
            match part.href {
                Some(href) if redact_secrets(&href).1 == 0 => format!("<a href=\"{}\">{text}</a>", escape_html(&href)),
                _ => text,
            }
        })
        .collect()
}

fn body_html(text: &str, hidden: &mut usize) -> String {
    body_html_within(text, BODY_MAX, hidden)
}

/// The body as Telegram HTML, cut to `max` visible characters.
fn body_html_within(text: &str, max: usize, hidden: &mut usize) -> String {
    let (redacted, n) = redact_secrets(&truncate_text(&escape_hidden_characters(text), max));
    *hidden += n;
    let html = markdown_to_telegram_html(&redacted);
    if visible_length(&html) <= max {
        return html;
    }
    format!("{}\n…", split_telegram_html(&html, max).first().cloned().unwrap_or_default())
}

/// A card's OK, when it says what it does: the line the user reads before pressing, and the toast-sized warning
/// repeated by the second press of an irreversible one. A draft card's OK sends the draft.
pub fn ok_does_text(card: &Value) -> Option<String> {
    let payload = &card["payload"];
    if let Some(does) = payload["does"].as_str().filter(|d| !d.trim().is_empty()) {
        return Some(one_line(does));
    }
    let draft = &payload["draft"];
    draft.is_object().then(|| format!("Sends this message to {}.", one_line(s(draft, "to"))))
}

/// Whether the card's OK cannot be undone (`irreversible` on a card with no choices).
pub fn ok_irreversible(card: &Value) -> bool {
    card["payload"]["irreversible"] == true && card["payload"]["options"].as_array().is_none_or(|o| o.is_empty())
}

/// The mark an irreversible button and its line carry, on Telegram and in the confirm message.
pub const IRREVERSIBLE_MARK: &str = "⚠️";
/// Said under a card whose body was cut so that every button's `does` stays whole.
pub const BODY_CUT_NOTE: &str = "Details cut to fit Telegram; every choice is shown whole. The whole card is in PPM.";

/// The start of a text too long to show whole, measured as it will be shown (hidden characters revealed first).
fn preview(text: &str) -> String {
    let shown = escape_hidden_characters(text);
    if units(&shown) > PREVIEW_MAX {
        format!("{}\n…", prefix(&shown, PREVIEW_MAX).trim_end_matches(js_space))
    } else {
        shown
    }
}

/// `27.4 MB`, `812 KB`, `90 B`: sizes as a card shows them (a tie rounds up, as JavaScript's `toFixed` does).
pub fn format_file_size(bytes: u64) -> String {
    let fixed = |x: f64, digits: i32| {
        let scale = 10f64.powi(digits);
        format!("{:.*}", digits as usize, (x * scale + 0.5).floor() / scale)
    };
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{} KB", (bytes as f64 / 1024.0 + 0.5).floor())
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{} MB", fixed(bytes as f64 / (1024.0 * 1024.0), 1))
    } else {
        format!("{} GB", fixed(bytes as f64 / (1024.0 * 1024.0 * 1024.0), 2))
    }
}

fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}

fn plural(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

/// "3 tasks waiting, 1 on you".
fn waiting_summary(p: &Value) -> String {
    let list = p["waiting"].as_array().map_or(&[][..], |a| a.as_slice());
    let total = list.len() + p["waitingMore"].as_u64().unwrap_or(0) as usize;
    let mine = p["waitingMine"].as_u64().map_or_else(|| list.iter().filter(|w| w["mine"] == true).count(), |n| n as usize);
    format!("{} waiting{}", plural(total, "task"), if mine > 0 { format!(", {mine} on you") } else { String::new() })
}

fn digest_waiting_lines(p: &Value, hidden: &mut usize, count_only: bool) -> Vec<String> {
    let Some(waiting) = p["waiting"].as_array().filter(|w| !w.is_empty()) else { return vec![] };
    let title_only = p["titleOnly"] == true;
    if count_only && !title_only {
        return vec![format!("<i>⏳ {}; the list is on the card in PPM.</i>", waiting_summary(p))];
    }
    let head = format!("<i>⏳ {}{}</i>", waiting_summary(p), if title_only { "; the details stay in PPM." } else { ":" });
    if title_only {
        return vec![head];
    }
    let mut lines = vec![head];
    for w in waiting {
        let label = if w["mine"] == true { format!("<b>{}</b>", clean(&one_line(s(w, "label")), hidden)) } else { clean(&one_line(s(w, "label")), hidden) };
        let until = match w["until"].as_str().filter(|u| !u.is_empty()) {
            Some(u) => format!(" · {}", clean(&one_line(u), hidden)),
            None => String::new(),
        };
        lines.push(format!(
            "{} <code>{}</code> {} — {}{}",
            if w["mine"] == true { "✋" } else { "•" },
            clean(&one_line(s(w, "ref")), hidden),
            clean(&truncate_text(&one_line(s(w, "title")), 80), hidden),
            label,
            until
        ));
    }
    if let Some(more) = p["waitingMore"].as_u64().filter(|n| *n > 0) {
        lines.push(format!("<i>…and {more} more in PPM.</i>"));
    }
    lines
}

fn size_of(lines: &[String]) -> usize {
    lines.iter().map(|l| units(l) + 1).sum()
}

fn digest_voice_lines(words: &[Value], hidden: &mut usize) -> Vec<String> {
    if words.is_empty() {
        return vec![];
    }
    let shown = words.iter().take(20).map(|w| format!("{} ({})", clean(&one_line(s(w, "word")), hidden), clean(&one_line(s(w, "from")), hidden))).collect::<Vec<_>>().join(" · ");
    let more = if words.len() > 20 { format!(" <i>…and {} more in PPM.</i>", words.len() - 20) } else { String::new() };
    vec![format!("\n<b>🎙 {}</b>", voice_heading(words.len())), format!("{shown}{more}"), "<i>They are already in use. Undo any of them in PPM → Settings → Voice.</i>".into()]
}

fn voice_heading(count: usize) -> String {
    format!("Voice learned {count} word{} this week", if count == 1 { "" } else { "s" })
}

const JOURNAL_HEADING: &str = "Suggestions in yesterday's journal";

fn digest_journal_lines(items: &[Value], hidden: &mut usize) -> Vec<String> {
    if items.is_empty() {
        return vec![];
    }
    let mut lines = vec![format!("\n<b>📓 {JOURNAL_HEADING}</b>")];
    for item in items.iter().take(12) {
        let count = item["count"].as_u64().filter(|n| *n > 0).map_or(String::new(), |n| format!(" · {n} suggestion{}", if n == 1 { "" } else { "s" }));
        let preview = match item["preview"].as_str().filter(|p| !p.is_empty()) {
            Some(p) => format!(" · {}", clean(prefix(&one_line(p), 140), hidden)),
            None => String::new(),
        };
        lines.push(format!("• <b>{}</b>{count}{preview}", clean(&one_line(s(item, "project")), hidden)));
    }
    if items.len() > 12 {
        lines.push(format!("<i>…and {} more in PPM.</i>", items.len() - 12));
    }
    lines.push("<i>Open the Journal in PPM to read them.</i>".into());
    lines
}

fn digest_lines(payload: &Value, hidden: &mut usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut used = 0;
    let empty = vec![];
    let resurfaced = payload["resurfaced"].as_array().unwrap_or(&empty);
    if !resurfaced.is_empty() {
        let mut section = vec!["\n<b>💤 Back from snooze today</b>".to_owned()];
        for t in resurfaced.iter().take(12) {
            section.push(format!("• <code>{}</code> {}", clean(&one_line(s(t, "ref")), hidden), clean(prefix(&one_line(s(t, "title")), 120), hidden)));
        }
        if resurfaced.len() > 12 {
            section.push(format!("<i>…and {} more in PPM.</i>", resurfaced.len() - 12));
        }
        used += size_of(&section);
        out.extend(section);
    }
    for p in payload["projects"].as_array().unwrap_or(&empty) {
        let mut section = vec![format!("\n<b>{}</b>", clean(&one_line(s(p, "name")), hidden))];
        let items = p["items"].as_array().unwrap_or(&empty);
        if p["state"] == "no_answer" {
            section.push("<i>No answer yet (busy)</i>".into());
        } else if items.is_empty() {
            section.push("<i>Nothing new</i>".into());
        } else if p["titleOnly"] == true {
            section.push(format!("<i>{} item{}; the details stay in PPM for this project.</i>", items.len(), if items.len() == 1 { "" } else { "s" }));
        } else {
            for (i, item) in items.iter().take(12).enumerate() {
                section.push(format!("{}. {}", i + 1, clean(&one_line(item.as_str().unwrap_or("")), hidden)));
            }
        }
        let mut lines = section.clone();
        lines.extend(digest_waiting_lines(p, hidden, false));
        if used + size_of(&lines) > DIGEST_TELEGRAM_MAX {
            lines = section;
            lines.extend(digest_waiting_lines(p, &mut 0, true));
        }
        let size = size_of(&lines);
        if used + size > DIGEST_TELEGRAM_MAX {
            out.push("\n<i>The rest is on the card in PPM.</i>".into());
            break;
        }
        used += size;
        out.extend(lines);
    }
    let words = payload["voiceLearned"].as_array().unwrap_or(&empty);
    let voice = digest_voice_lines(words, hidden);
    let voice_size = size_of(&voice);
    if !voice.is_empty() && used + voice_size > DIGEST_TELEGRAM_MAX {
        out.push(format!("\n<b>🎙 {}</b> <i>— the list is on the card in PPM.</i>", voice_heading(words.len())));
    } else {
        out.extend(voice.clone());
    }
    if !voice.is_empty() {
        used += voice_size;
    }
    let suggestions = payload["journalSuggestions"].as_array().unwrap_or(&empty);
    let journal = digest_journal_lines(suggestions, hidden);
    if !journal.is_empty() && used + size_of(&journal) > DIGEST_TELEGRAM_MAX {
        out.push(format!("\n<b>📓 {JOURNAL_HEADING}</b> <i>— {} project{}; open the Journal in PPM.</i>", suggestions.len(), if suggestions.len() == 1 { "" } else { "s" }));
    } else {
        out.extend(journal);
    }
    if let Some(n) = payload["learning"]["waiting"].as_u64().filter(|n| *n > 0) {
        out.push(format!("\n<b>💡 Learning:</b> {n} lesson{} waiting — decide in PPM.", if n == 1 { "" } else { "s" }));
    }
    // Monday's figure for last week's decision cards: a line of PPM's own, not a project.
    if let Some(line) = payload["cardStats"]["line"].as_str().filter(|l| !l.is_empty()) {
        out.push(format!("\n📊 {}", escape_html(line)));
    }
    out
}

fn file_lines(files: &[Value], hidden: &mut usize, base: Option<&str>) -> Vec<String> {
    let lines: Vec<String> = files
        .iter()
        .map(|f| {
            let label = clean(&one_line(s(f, "name")), hidden);
            let size = f["size"].as_u64().unwrap_or(0);
            let name = match base {
                Some(base) => format!("<a href=\"{}\">{label}</a> · {}", escape_html(&format!("{}/card-file/{}", base.trim_end_matches('/'), s(f, "id"))), format_file_size(size)),
                None => format!("{label} · {}", format_file_size(size)),
            };
            if size <= TELEGRAM_UPLOAD_MAX_BYTES {
                format!("📎 {name}")
            } else if f["kind"] == "video" {
                format!("📎 {name} <i>(over Telegram's 50 MB limit: a compressed copy follows if PPM can make one; the original is in PPM)</i>")
            } else {
                format!("📎 {name} <i>(over Telegram's 50 MB limit: open it in PPM)</i>")
            }
        })
        .collect();
    let count = if files.len() == 1 { "1 file".to_owned() } else { format!("{} files", files.len()) };
    let head = if base.is_some() { format!("{count}: tap a name to watch the original in PPM. Copies follow this card.") } else { format!("{count} follow this card.") };
    let mut out = vec![format!("<i>{head}</i>")];
    out.extend(lines);
    out
}

/// The choices, each with what it does, whole: what a button does is never cut (the body is cut first when a card would not
/// fit one message). One that cannot be undone carries the warning mark and says it asks again.
fn choice_lines(options: &[Value], hidden: &mut usize, chosen: &[&str]) -> Vec<String> {
    options
        .iter()
        .enumerate()
        .map(|(i, o)| {
            // The one the user pressed is marked where it is listed, so a mis-tap shows at a glance.
            let mark = if o["id"].as_str().is_some_and(|id| chosen.contains(&id)) {
                "✅ ".to_owned()
            } else if o["irreversible"] == true {
                format!("{IRREVERSIBLE_MARK} ")
            } else {
                String::new()
            };
            let label = format!("{mark}<b>{}. {}</b>", i + 1, clean(&one_line(s(o, "label")), hidden));
            let warn = if o["irreversible"] == true { " <i>(cannot be undone: asks again)</i>" } else { "" };
            let line = match o["description"].as_str().filter(|d| !d.is_empty()) {
                Some(description) => format!("{label}: {}{warn}", clean(&one_line(description), hidden)),
                None => format!("{label}{warn}"),
            };
            // PPM's own line saying which settings this button changes, under the manager's words.
            match crate::assistant::card_effects::line_of(o) {
                Some(effects) => format!("{line}\n    <i>{}</i>", clean(&one_line(effects), hidden)),
                None => line,
            }
        })
        .collect()
}

/// The line under a multi-select card's options: how many may be ticked.
pub fn multiple_hint(payload: &Value, count: usize) -> String {
    let min = payload["min"].as_i64().unwrap_or(1).max(1);
    let max = payload["max"].as_i64().unwrap_or(count as i64);
    if min == max {
        format!("Tick exactly {min}, then press Send.")
    } else if min <= 1 && max >= count as i64 {
        "Tick one or more, then press Send.".to_owned()
    } else if min <= 1 {
        format!("Tick up to {max}, then press Send.")
    } else {
        format!("Tick {min} to {max}, then press Send.")
    }
}

/// The text of a choice's button: its number and label, marked when it cannot be undone.
pub fn choice_button_text(index: usize, option: &Value) -> String {
    let mark = if option["irreversible"] == true { format!("{IRREVERSIBLE_MARK} ") } else { String::new() };
    format!("{mark}{}. {}", index + 1, escape_hidden_characters(&one_line(s(option, "label"))))
}

/// How long the body may be, tried in turn when a card with choices would not fit one message: cut to a preview, then
/// left off. What every button does is never cut.
const BODY_CAPS: [usize; 3] = [PREVIEW_MAX, 400, 0];

fn render(view: CardView, detail: Detail, offer_whole: bool, body_cap: Option<usize>) -> Formatted {
    let card = view.card;
    let kind = s(card, "kind");
    let payload = &card["payload"];
    let (icon, label) = if kind == "rules_note" && payload["teamChange"].is_object() {
        ("👥", "Team changed")
    } else if kind == "budget" && payload["aiPair"].is_object() {
        // Two AI chats paused by their loop guard (`ai_messages::pairs`), not the Assistant's own pause.
        ("⏸", "AI chats paused")
    } else {
        look(kind)
    };
    let mut hidden = 0usize;
    let project = match card["projectName"].as_str() {
        Some(name) if !name.is_empty() => format!(" · {}", clean(&one_line(name), &mut hidden)),
        _ => String::new(),
    };
    let mut lines = vec![format!("{icon} <b>{label}</b>{project}")];
    if let Some(provenance) = card["provenance"].as_str().filter(|p| !p.is_empty()) {
        lines.push(format!("<i>{}</i>", escape_html(provenance)));
    }
    lines.push(format!("<b>{}</b>", clean(&one_line(s(card, "title")), &mut hidden)));
    // A card that answers a reply typed on an older card, in a chat that has no message of that card to thread under.
    if let Some(old) = payload["replyingTo"]["title"].as_str().filter(|t| !t.is_empty()) {
        let old = clean(&one_line(old), &mut hidden);
        lines.push(match payload["replyingTo"]["url"].as_str().filter(|u| !u.is_empty()) {
            Some(url) => format!("<i>Replies to: <a href=\"{}\">{old}</a></i>", escape_html(url)),
            None => format!("<i>Replies to: {old}</i>"),
        });
    }
    // A report sent after its task closed (held for the morning, say) says so, at every detail level.
    if let Some(closed) = crate::assistant::card_task_closure::card_task_closed_text(card) {
        lines.push(format!("<i>{}</i>", escape_html(&closed)));
    }
    let mut buttons: Vec<Button> = Vec::new();
    let full = detail == Detail::Full;
    let empty = vec![];
    if full && !s(card, "body").is_empty() {
        match body_cap {
            None => lines.push(body_html(s(card, "body"), &mut hidden)),
            Some(0) => lines.push(format!("<i>{}</i>", escape_html(BODY_CUT_NOTE))),
            Some(cap) => {
                lines.push(body_html_within(s(card, "body"), cap, &mut hidden));
                lines.push(format!("<i>{}</i>", escape_html(BODY_CUT_NOTE)));
            }
        }
    }
    let decision = kind == "needs_decision" || kind == "urgent";
    let options: &[Value] = if decision { payload["options"].as_array().unwrap_or(&empty) } else { &[] };
    if full && !options.is_empty() {
        lines.push(String::new());
        let by_user = s(card, "status") == "answered" && card["answer"]["by"] == "user";
        // A multi-select card marks every option that was sent.
        let mut chosen: Vec<&str> = Vec::new();
        if by_user {
            match card["answer"]["choices"].as_array() {
                Some(all) => chosen.extend(all.iter().filter_map(|c| c["id"].as_str())),
                None => chosen.extend(card["answer"]["choice"]["id"].as_str()),
            }
        }
        lines.extend(choice_lines(options, &mut hidden, &chosen));
        if payload["multiple"] == true && s(card, "status") == "open" {
            lines.push(format!("<i>{}</i>", escape_html(&multiple_hint(payload, options.len()))));
        }
    }
    let pictures = payload["images"].as_array().map_or(0, |a| a.len());
    if full && pictures > 0 {
        lines.push(format!("<i>🖼 {pictures} picture{} above, numbered as listed.</i>", if pictures == 1 { "" } else { "s" }));
    }
    if full {
        if let Some(files) = payload["files"].as_array().filter(|f| !f.is_empty()) {
            lines.extend(file_lines(files, &mut hidden, view.file_link_base));
        }
    }
    if decision {
        let draft = &payload["draft"];
        if full && draft.is_object() {
            let text = if view.ok_offered { s(draft, "text").to_owned() } else { preview(s(draft, "text")) };
            lines.push(format!("<b>To:</b> {}", draft_to_html(draft, &mut hidden)));
            lines.push(format!("<pre>{}</pre>", clean(&text, &mut hidden)));
            if !view.ok_offered && !view.no_manager {
                lines.push(format!("⚠️ {}", escape_html(TOO_LONG_NOTE)));
            }
        }
        // Said only beside an OK the user can press: without one the line would describe a button that is not there.
        if full && options.is_empty() && view.ok_offered {
            if let Some(does) = ok_does_text(card) {
                let mark = if ok_irreversible(card) { format!("{IRREVERSIBLE_MARK} ") } else { String::new() };
                let warn = if ok_irreversible(card) { " <i>(cannot be undone: asks again)</i>" } else { "" };
                lines.push(format!("{mark}<b>OK:</b> {}{warn}", clean(&does, &mut hidden)));
                if let Some(effects) = crate::assistant::card_effects::line_of(payload) {
                    lines.push(format!("    <i>{}</i>", clean(&one_line(effects), &mut hidden)));
                }
            }
        }
        if full && !options.is_empty() {
            if view.ok_offered && payload["multiple"] == true {
                // Each button ticks its option; "Send (N)" sends the ticked set.
                for (i, o) in options.iter().enumerate() {
                    buttons.push(Button { text: format!("{TICK_OFF} {}", choice_button_text(i, o)), op: Op::Toggle, option_id: Some(s(o, "id").to_owned()) });
                }
                buttons.push(Button { text: send_choices_text(0), op: Op::SendChoices, option_id: None });
            } else if view.ok_offered {
                for (i, o) in options.iter().enumerate() {
                    buttons.push(Button { text: choice_button_text(i, o), op: Op::Choose, option_id: Some(s(o, "id").to_owned()) });
                }
            } else if !view.no_manager {
                lines.push(format!("⚠️ {}", escape_html(CHOICES_IN_PPM_NOTE)));
            }
        }
        if payload["urgentCapped"] == true {
            lines.push("<i>Held for the morning: this manager already raised its urgent reports tonight.</i>".into());
        }
        if full && view.ok_offered && options.is_empty() {
            let ok = if draft.is_object() { "OK, send" } else { "OK" };
            let text = if ok_irreversible(card) { format!("{IRREVERSIBLE_MARK} {ok}") } else { ok.to_owned() };
            buttons.push(Button { text, op: Op::Ok, option_id: None });
        }
        if full {
            lines.push(format!("<i>{}</i>", if view.no_manager { NO_MANAGER_HINT } else { REPLY_HINT }));
        }
    } else if kind == "budget" && payload["aiPair"].is_object() && full {
        // A pause between two AI chats: what they tried to say meanwhile, and the button that lets them go on.
        // At most HELD_SHOWN lines of HELD_LINE characters, so the card stays well inside one Telegram message; PPM shows
        // every held message whole.
        const HELD_SHOWN: usize = 5;
        const HELD_LINE: usize = 160;
        let held = payload["aiPair"]["held"].as_array().unwrap_or(&empty);
        if !held.is_empty() {
            lines.push(String::new());
            lines.push("<i>Held while paused:</i>".into());
            let short = |t: &str, max: usize| -> String {
                let flat = one_line(t);
                if flat.chars().count() > max { format!("{}…", flat.chars().take(max).collect::<String>()) } else { flat }
            };
            for h in held.iter().take(HELD_SHOWN) {
                lines.push(format!("• <b>{}</b>: {}", clean(&short(s(h, "title"), 60), &mut hidden), clean(&short(s(h, "text"), HELD_LINE), &mut hidden)));
            }
            let more = held.len().saturating_sub(HELD_SHOWN) as i64 + payload["aiPair"]["heldMore"].as_i64().unwrap_or(0).max(0);
            if more > 0 {
                lines.push(format!("<i>…and {more} more (all of them in PPM)</i>"));
            }
        }
        if s(card, "status") == "open" {
            buttons.push(Button { text: crate::ai_messages::pairs::RESUME_LABEL.into(), op: Op::ResumePair, option_id: None });
        }
    } else if kind == "digest" && full {
        if payload["projects"].is_array() {
            lines.extend(digest_lines(payload, &mut hidden));
        } else {
            for item in payload["items"].as_array().unwrap_or(&empty).iter().take(12) {
                lines.push(format!("• {}", clean(&one_line(item.as_str().unwrap_or("")), &mut hidden)));
            }
        }
    } else if kind == "rules_note" && full {
        for f in payload["teamChange"]["facts"].as_array().unwrap_or(&empty) {
            let value = match f["from"].as_str() {
                None => clean(&one_line(s(f, "to")), &mut hidden),
                Some(from) => format!("{} → {}", clean(&one_line(from), &mut hidden), clean(&one_line(s(f, "to")), &mut hidden)),
            };
            lines.push(format!("{}: {value}", escape_html(s(f, "label"))));
        }
        let lines_of = |key: &str| payload[key].as_array().unwrap_or(&empty).iter().map(|l| l.as_str().unwrap_or("").to_owned()).collect::<Vec<_>>();
        let (added, removed) = (lines_of("added"), lines_of("removed"));
        if !removed.is_empty() {
            let diff = removed.iter().map(|l| format!("- {l}")).chain(added.iter().map(|l| format!("+ {l}"))).collect::<Vec<_>>().join("\n");
            lines.push(format!("<pre>{}</pre>", clean(&diff, &mut hidden)));
        } else if !added.is_empty() {
            lines.push(format!("<blockquote>{}</blockquote>", clean(&added.join("\n"), &mut hidden)));
        }
    } else if kind == "rules_change" {
        let diff = payload["changes"].as_array().unwrap_or(&empty).iter().map(|c| format!("{} {}", if c["op"] == "remove" { "-" } else { "+" }, s(c, "line"))).collect::<Vec<_>>().join("\n");
        let before = hidden;
        let whole = offer_whole && payload["rulesComplete"] == true && units(&diff) <= REVIEW_FIT_MAX;
        if full && !diff.is_empty() {
            lines.push(format!("<pre>{}</pre>", clean(&if whole { diff.clone() } else { preview(&diff) }, &mut hidden)));
        }
        if full && !whole {
            lines.push(format!("⚠️ {}", escape_html(RULES_IN_PPM_NOTE)));
            if let (Some(base), Some(id)) = (view.file_link_base.map(|b| b.trim_end_matches('/')), card["id"].as_str()) {
                lines.push(format!("<a href=\"{}\">{}</a>", escape_html(&format!("{base}/rules-change/{id}")), escape_html(RULES_IN_PPM_LINK)));
            }
        }
        if full && whole && hidden == before && payload["rulesHash"].as_str().is_some_and(|h| !h.is_empty()) {
            buttons.push(Button { text: "Approve change".into(), op: Op::Approve, option_id: None });
        }
        if payload["rulesHash"].as_str().is_some_and(|h| !h.is_empty()) {
            buttons.push(Button { text: "Revert".into(), op: Op::Revert, option_id: None });
        }
    }
    if kind == "lesson" && full && s(card, "status") == "open" && payload["daily"].is_object() {
        // The day's card: Save all and Review each when lessons wait; Undo and Archive are PPM's.
        let daily = &payload["daily"];
        if daily["waitingCount"].as_u64().unwrap_or(0) > 0 && hidden == 0 {
            if daily["saveable"].as_u64().unwrap_or(0) > 0 {
                buttons.push(Button { text: "Save all".into(), op: Op::LessonsSaveAll, option_id: None });
            }
            buttons.push(Button { text: "Review each".into(), op: Op::LessonsReviewEach, option_id: None });
        }
    } else if kind == "lesson" && full && s(card, "status") == "open" && payload["retire"].is_object() && payload["learnItem"].is_string() {
        // A retire card: what PPM measured, then the person decides. Nothing is removed without this press.
        if let Some(line) = payload["retire"]["line"].as_str().filter(|l| !l.is_empty()) {
            lines.push(format!("<i>{}</i>", clean(line, &mut hidden)));
        }
        buttons.push(Button { text: "Remove".into(), op: Op::LessonRemove, option_id: None });
        buttons.push(Button { text: "Keep".into(), op: Op::LessonKeep, option_id: None });
        buttons.push(Button { text: "Lock".into(), op: Op::LessonLock, option_id: None });
    } else if kind == "lesson" && full && s(card, "status") == "open" {
        // Save and Not useful only when the whole lesson was shown as written; editing or another target is PPM's.
        let learn = &payload["learn"];
        let whole = hidden == 0 && units(s(card, "body")) <= REVIEW_FIT_MAX;
        if learn["status"] == "blocked" {
            buttons.push(Button { text: "Dismiss".into(), op: Op::LessonReject, option_id: None });
        } else if whole && payload["learnItem"].is_string() {
            let skill;
            let target = match learn["target"].as_str() {
                Some("agent_rules") => "this agent's rules",
                Some("project_rules") => "project rules",
                Some("skill") => {
                    skill = format!("the {} skill", clean(learn["skill"].as_str().unwrap_or(""), &mut hidden));
                    skill.as_str()
                }
                _ => "memory",
            };
            lines.push(format!("<i>Keep it in: {target}. Edit it or keep it elsewhere in PPM.</i>"));
            buttons.push(Button { text: "Save".into(), op: Op::LessonSave, option_id: None });
            buttons.push(Button { text: "Not useful".into(), op: Op::LessonReject, option_id: None });
        } else {
            lines.push(format!("⚠️ {}", escape_html("Open PPM to read the whole lesson and decide.")));
        }
    }
    if hidden > 0 {
        lines.push(format!("<i>🔒 {hidden} secret-looking value{} hidden.</i>", if hidden == 1 { "" } else { "s" }));
    }
    if s(card, "status") == "open" {
        if let Some(note) = card["answer"]["note"].as_str().filter(|n| !n.is_empty()) {
            lines.push(format!("⚠️ <i>{}</i>", escape_html(note)));
        }
    }
    Formatted { html: lines.join("\n"), buttons }
}

/// A card's Telegram copy. A card with choices that would not fit in one message has its body cut (to a preview, then
/// left off), keeping every label, what each does and every button whole. Any other decision shown whole that would not
/// fit is sent as the preview instead, without the button that stood for the whole of it.
pub fn format_manager_card(view: CardView, detail: Detail) -> Formatted {
    let whole = render(view, detail, true, None);
    let decides = whole.buttons.iter().any(|b| b.op != Op::Revert);
    if !decides || visible_length(&whole.html) <= TELEGRAM_CARD_ROOM {
        return whole;
    }
    // "Task … was closed" is not part of the decision: it goes first, so closing a task never costs a card its whole
    // decision (and with it OK, here and in PPM, which measures with this function).
    if view.card["payload"].get("taskClosed").is_some_and(|v| !v.is_null()) {
        let mut without = view.card.clone();
        if let Some(payload) = without["payload"].as_object_mut() {
            payload.remove("taskClosed");
        }
        return format_manager_card(CardView { card: &without, ..view }, detail);
    }
    if whole.buttons.iter().any(|b| matches!(b.op, Op::Choose | Op::Toggle)) {
        for cap in BODY_CAPS {
            let cut = render(view, detail, true, Some(cap));
            if visible_length(&cut.html) <= TELEGRAM_CARD_ROOM {
                return cut;
            }
        }
    }
    render(CardView { ok_offered: false, ..view }, detail, false, None)
}

/// How the end line places the answer in time, and how much of the card the project shows on Telegram.
pub struct EndLineOptions<'a> {
    /// A caller that does not say gets the cautious level: a label never reaches a title-only phone by omission.
    pub detail: Detail,
    pub zone: Option<&'a str>,
    pub now: Option<i64>,
}

impl Default for EndLineOptions<'_> {
    fn default() -> Self {
        Self { detail: Detail::Title, zone: None, now: None }
    }
}

/// The user's own press (OK or a choice), said plainly under the card: what was chosen, where and when, so a mis-tap is
/// obvious at once. `None` for any other ending. A project that shows titles only on Telegram gets no label or draft
/// recipient here either.
fn pressed_line(card: &Value, opts: &EndLineOptions) -> Option<String> {
    let a = &card["answer"];
    let truthy = crate::assistant::card_store::truthy;
    if s(card, "status") != "answered" || !truthy(a) || a["by"] != "user" || (!truthy(&a["ok"]) && !truthy(&a["choice"])) {
        return None;
    }
    let mut hidden = 0usize;
    let full = opts.detail == Detail::Full;
    let place = match s(a, "channel") {
        "telegram" => "on Telegram",
        "chat" => "in the manager chat",
        _ => "in PPM",
    };
    let now = opts.now.unwrap_or_else(|| jiff::Timestamp::now().as_millisecond());
    let when = format!("<i>{place} · {}</i>", escape_html(&crate::assistant::card_actions::card_time_text(a["at"].as_i64().unwrap_or(0), now, opts.zone)));
    let what = if truthy(&a["choice"]) {
        let id = a["choice"]["id"].as_str();
        let n = card["payload"]["options"].as_array().and_then(|o| o.iter().position(|o| o["id"].as_str() == id));
        if full {
            format!("<b>You chose: {}{}</b>", n.map(|n| format!("{}. ", n + 1)).unwrap_or_default(), clean(&one_line(s(&a["choice"], "label")), &mut hidden))
        } else {
            "<b>You chose one of its choices</b>".to_owned()
        }
    } else if truthy(&card["payload"]["draft"]) {
        if full {
            format!("<b>You gave your OK:</b> send this draft to {}", clean(&one_line(s(&card["payload"]["draft"], "to")), &mut hidden))
        } else {
            "<b>You gave your OK on its draft</b>".to_owned()
        }
    } else {
        format!("<b>You gave your OK:</b> {}", clean(&one_line(s(card, "title")), &mut hidden))
    };
    Some(format!("✅ {what}\n{when}"))
}

/// The line under a card's Telegram copy once it no longer waits, told how much the project shows on Telegram, the
/// user's time zone and the time.
pub fn card_end_line_with(card: &Value, opts: &EndLineOptions) -> String {
    if let Some(pressed) = pressed_line(card, opts) {
        return pressed;
    }
    let note = card["answer"]["note"].as_str();
    let withdrawn = (s(card, "status") == "dismissed").then(|| &card["answer"]["withdrawn"]).filter(|w| w.is_object());
    if let Some(w) = withdrawn {
        if w["supersededBy"].is_object() {
            return format!("↪️ <i>Replaced by: {}</i>", escape_html(s(&w["supersededBy"], "title")));
        }
        let who = if card["answer"]["by"] == "assistant" { "the Assistant" } else { "the manager" };
        return format!("<i>Withdrawn by {who}: {}</i>", escape_html(s(w, "reason")));
    }
    match s(card, "status") {
        "dismissed" => match note {
            Some(n) if card["answer"]["by"] == "ppm" => format!("<i>{}.</i>", escape_html(n)),
            _ => "<i>Dismissed.</i>".into(),
        },
        "gone" => "<i>No longer waiting.</i>".into(),
        status => format!("<i>{}</i>", escape_html(note.unwrap_or(if status == "answered" { "Answered." } else { "No longer waiting." }))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn view(card: &Value, ok: bool) -> CardView<'_> {
        CardView { card, ok_offered: ok, file_link_base: None, no_manager: false }
    }

    /// A pause between two AI chats on Telegram: what was held, and the button that lets them go on while it waits.
    #[test]
    fn a_pair_pause_card_lists_what_was_held_and_offers_its_button() {
        let card = json!({"id": "c", "kind": "budget", "status": "open", "title": "PPM paused QL PPM and QL Pex", "body": "b",
            "payload": {"aiPair": {"key": "a|b", "held": [{"title": "QL Pex", "text": "release <S59> done"}], "heldMore": 2}}});
        let out = format_manager_card(view(&card, false), Detail::Full);
        assert!(out.html.contains("AI chats paused") && out.html.contains("<b>QL Pex</b>: release &lt;S59&gt; done") && out.html.contains("…and 2 more"), "{}", out.html);
        // Ten long held messages stay inside one Telegram message: five lines, cut, and a count of the rest.
        let long: Vec<Value> = (0..10).map(|i| json!({"title": "QL Pex", "text": format!("{i} {}", "x".repeat(400))})).collect();
        let many = json!({"id": "c", "kind": "budget", "status": "open", "title": "t", "body": "b", "payload": {"aiPair": {"key": "a|b", "held": long, "heldMore": 3}}});
        let html = format_manager_card(view(&many, false), Detail::Full).html;
        assert!(html.contains("…and 8 more") && html.chars().count() < 1600, "{} chars: {html}", html.chars().count());
        assert_eq!(out.buttons.iter().map(|b| (b.op, b.text.as_str())).collect::<Vec<_>>(), vec![(Op::ResumePair, "Let them keep talking")]);
        let resolved = json!({"id": "c", "kind": "budget", "status": "resolved", "title": "t", "payload": {"aiPair": {"key": "a|b"}}});
        assert!(format_manager_card(view(&resolved, false), Detail::Full).buttons.is_empty(), "no button once it is lifted");
        let own = json!({"id": "c", "kind": "budget", "status": "open", "title": "t", "payload": {}});
        assert!(format_manager_card(view(&own, false), Detail::Full).buttons.is_empty(), "the Assistant's own pause has no such button");
    }

    #[test]
    fn the_weekly_card_figures_are_a_line_of_their_own() {
        let mut hidden = 0;
        let lines = digest_lines(&json!({"projects": [], "cardStats": {"line": "Cards last week: re-asks 19/100 <b>"}}), &mut hidden);
        assert!(lines.iter().any(|l| l == "\n📊 Cards last week: re-asks 19/100 &lt;b&gt;"), "{lines:?}");
        assert!(!digest_lines(&json!({"projects": []}), &mut hidden).iter().any(|l| l.contains("📊")));
    }

    #[test]
    fn hidden_characters_are_shown_and_tab_and_newline_are_left() {
        assert_eq!(escape_hidden_characters("a\u{202e}b\tc\nd\u{200b}"), "a⟨U+202E⟩b\tc\nd⟨U+200B⟩");
    }

    #[test]
    fn file_sizes_round_ties_up_like_to_fixed() {
        assert_eq!(format_file_size(90), "90 B");
        assert_eq!(format_file_size(812 * 1024), "812 KB");
        assert_eq!(format_file_size(1310720), "1.3 MB");
        assert_eq!(format_file_size(28_728_000), "27.4 MB");
    }

    #[test]
    fn a_decision_card_offers_ok_and_a_hidden_secret_is_counted() {
        let card = json!({"kind":"needs_decision","projectName":"ppm","provenance":"Written by the ppm manager AI","title":"Ship it?","body":"ready","payload":{}});
        let out = format_manager_card(view(&card, true), Detail::Full);
        assert_eq!(out.buttons.len(), 1);
        assert_eq!(out.buttons[0].op, Op::Ok);
        assert!(out.html.contains("🔔 <b>Needs your decision</b> · ppm"));
        let secret = json!({"kind":"needs_decision","title":"x","body":"key sk-ant-api03-abcdefghijklmnopqrstuvwx","payload":{}});
        assert!(format_manager_card(view(&secret, true), Detail::Full).html.contains("1 secret-looking value hidden"));
    }

    /// Phase D3: the day's card offers Save all and Review each while lessons wait, Review each alone when every one is
    /// blocked, and nothing once only PPM's own saves (Undo is in PPM) are left on it.
    #[test]
    fn the_daily_card_offers_save_all_and_review_each_while_lessons_wait() {
        let card = |waiting: u64, saveable: u64| json!({"kind":"lesson","status":"open","title":"Lessons today: PPM suggested 2 lessons",
            "body":"• [ppm] Take the lock.\n• [ppm] Push to the fork.",
            "payload":{"daily":{"day":"2026-12-15","waitingCount":waiting,"saveable":saveable,"waiting":[],"autoSaved":[],"unused":[]}}});
        let ops = |c: &Value| format_manager_card(view(c, true), Detail::Full).buttons.iter().map(|b| b.op).collect::<Vec<_>>();
        assert_eq!(ops(&card(2, 2)), vec![Op::LessonsSaveAll, Op::LessonsReviewEach]);
        assert_eq!(ops(&card(1, 0)), vec![Op::LessonsReviewEach], "a blocked lesson is never saved by Save all");
        assert!(ops(&card(0, 0)).is_empty());
    }

    #[test]
    fn a_retire_card_shows_its_effect_line_and_offers_remove_keep_lock() {
        let card = json!({"kind":"lesson","status":"open","title":"This lesson may not be helping","body":"\"Take the lock.\" · 30 runs since, rough 18% → 22%.",
            "payload":{"learnItem":"li-1","retire":{"verdict":"hurt","line":"Since Dec 1 · 30 runs · rough 18% → 22% · corrections 1 → 3 · probably hurt","lesson":"Take the lock.","target":"memory"}}});
        let out = format_manager_card(view(&card, true), Detail::Full);
        assert_eq!(out.buttons.iter().map(|b| b.op).collect::<Vec<_>>(), vec![Op::LessonRemove, Op::LessonKeep, Op::LessonLock]);
        assert!(out.html.contains("<i>Since Dec 1 · 30 runs · rough 18% → 22% · corrections 1 → 3 · probably hurt</i>"), "{}", out.html);
        assert!(!out.buttons.iter().any(|b| b.op == Op::LessonSave), "a retire card is not a proposal");
        let answered = json!({"kind":"lesson","status":"answered","title":"t","body":"b","payload":card["payload"].clone()});
        assert!(format_manager_card(view(&answered, true), Detail::Full).buttons.is_empty());
    }

    #[test]
    fn a_card_too_long_for_one_message_loses_its_ok() {
        let card = json!({"kind":"needs_decision","title":"x","body":"","payload":{"draft":{"to":"a","text":"w ".repeat(2500),"sha256":"0"}}});
        let out = format_manager_card(view(&card, true), Detail::Full);
        assert!(out.buttons.is_empty());
        assert!(out.html.contains(TOO_LONG_NOTE));
    }

    /// What a button does is never cut: a card too long for one message loses its body first (to a preview, then
    /// entirely), keeping every label, its `does` and its button. One that cannot be undone carries the warning mark.
    #[test]
    fn what_a_button_does_is_never_cut_the_body_goes_first() {
        // Longer than a real `does` (160) so that, with a full body, the card cannot fit one message whole.
        let does = |c: char| format!("{} then the site is down about thirty minutes", c.to_string().repeat(400));
        let options: Vec<Value> = ['a', 'b', 'c', 'd', 'e', 'f']
            .iter()
            .enumerate()
            .map(|(i, c)| json!({"id": format!("o{i}"), "label": format!("Choice {i}"), "description": does(*c), "irreversible": i == 0}))
            .collect();
        let card = json!({"kind":"urgent","title":"Which way?","body":"Context line. ".repeat(140),"payload":{"options":options}});
        let out = format_manager_card(view(&card, true), Detail::Full);
        assert!(visible_length(&out.html) <= TELEGRAM_CARD_ROOM, "{}", visible_length(&out.html));
        for c in ['a', 'b', 'c', 'd', 'e', 'f'] {
            assert!(out.html.contains(&escape_html(&does(c))), "does of {c} is whole");
        }
        assert!(out.html.contains(BODY_CUT_NOTE));
        assert_eq!(out.buttons.len(), 6);
        assert_eq!(out.buttons[0].text, "⚠️ 1. Choice 0");
        assert_eq!(out.buttons[1].text, "2. Choice 1");
        assert!(out.html.contains("⚠️ <b>1. Choice 0</b>: ") && out.html.contains("(cannot be undone: asks again)"));
        // A short card keeps its body whole.
        let short = json!({"kind":"urgent","title":"Which way?","body":"Two ways.","payload":{"options":[options[0].clone(), options[1].clone()]}});
        let whole = format_manager_card(view(&short, true), Detail::Full);
        assert!(whole.html.contains("Two ways.") && !whole.html.contains(BODY_CUT_NOTE));
    }

    #[test]
    fn an_ok_says_what_it_does_and_warns_when_it_cannot_be_undone() {
        let card = json!({"kind":"needs_decision","title":"Drop the old bucket?","body":"","payload":{"does":"Deletes it now; it cannot be restored.","irreversible":true}});
        let out = format_manager_card(view(&card, true), Detail::Full);
        assert!(out.html.contains("⚠️ <b>OK:</b> Deletes it now; it cannot be restored. <i>(cannot be undone: asks again)</i>"), "{}", out.html);
        assert_eq!(out.buttons[0].text, "⚠️ OK");
        let draft = json!({"kind":"needs_decision","title":"Reply?","body":"","payload":{"draft":{"to":"Jim","text":"Hi","sha256":"0"}}});
        let out = format_manager_card(view(&draft, true), Detail::Full);
        assert!(out.html.contains("<b>OK:</b> Sends this message to Jim."));
        assert_eq!(out.buttons[0].text, "OK, send");
        assert_eq!(ok_does_text(&json!({"payload":{}})), None);
        assert!(!ok_irreversible(&json!({"payload":{"irreversible":true,"options":[{"id":"a"}]}})));
    }

    #[test]
    fn a_decision_card_with_no_manager_chat_says_so_instead_of_the_too_long_notes() {
        // The handed-off work checker's card in a project with no manager chat (ppm/121): no OK, no choice buttons, and
        // neither "open it in PPM to decide" nor "reply with your choice" — a reply goes to the Assistant.
        let card = json!({"kind":"needs_decision","title":"1 handed-off task needs a look","body":"T-1 reports done.",
            "payload":{"draft":{"to":"a","text":"hi","sha256":"0"},"options":[{"id":"a","label":"Alpha"}]}});
        let lone = CardView { no_manager: true, ..view(&card, false) };
        let out = format_manager_card(lone, Detail::Full);
        assert!(out.buttons.is_empty());
        assert!(out.html.contains(NO_MANAGER_HINT));
        for note in [TOO_LONG_NOTE, CHOICES_IN_PPM_NOTE, REPLY_HINT] {
            assert!(!out.html.contains(note), "{note}");
        }
        // The same card with a manager chat keeps the usual notes.
        let usual = format_manager_card(view(&card, false), Detail::Full).html;
        assert!(usual.contains(TOO_LONG_NOTE) && usual.contains(CHOICES_IN_PPM_NOTE) && usual.contains(REPLY_HINT) && !usual.contains(NO_MANAGER_HINT));
    }

    #[test]
    fn title_detail_keeps_the_body_and_the_buttons_off_the_phone() {
        let card = json!({"kind":"needs_decision","title":"x","body":"secret plan","payload":{}});
        let out = format_manager_card(view(&card, true), Detail::Title);
        assert!(!out.html.contains("secret plan") && out.buttons.is_empty());
    }
}

#[cfg(test)]
mod pressed_tests {
    use super::*;
    use serde_json::json;

    // 2026-12-01T13:33:12Z
    const AT: i64 = 1_796_131_992_000;

    fn card(status: &str, payload: Value, answer: Value) -> Value {
        json!({"id": "3f1c2a9e-5b7d-4e21-9a0c-7d1e2f3a4b5c", "kind": "needs_decision", "projectName": "nxsys", "title": "Slack draft to Top",
            "body": "Pension <wrong> in period 32 & 33.", "status": status, "answer": answer,
            "provenance": "Written by the nxsys manager AI", "payload": payload})
    }

    fn draft() -> Value {
        json!({"draft": {"to": "#culi-devs", "text": "Fix is in PR #1301 — staging this afternoon.", "sha256": "a".repeat(64)}})
    }

    fn choices() -> Value {
        json!({"options": [{"id": "tonight", "label": "Ship tonight", "description": "Merge and release tonight"}, {"id": "wait", "label": "Wait <review>"}]})
    }

    fn opts(detail: Detail, now: i64) -> EndLineOptions<'static> {
        EndLineOptions { detail, zone: Some("Asia/Saigon"), now: Some(now) }
    }

    /// A multi-select card draws one toggle per option and a "Send (0)" button, says how many may be ticked, and once
    /// answered marks every option that was sent.
    #[test]
    fn a_multi_select_card_draws_toggles_a_send_button_and_marks_every_sent_option() {
        let mut payload = choices();
        payload["multiple"] = json!(true);
        payload["min"] = json!(1);
        payload["max"] = json!(2);
        let open = card("open", payload.clone(), Value::Null);
        fn view(c: &Value) -> CardView<'_> {
            CardView { card: c, ok_offered: true, file_link_base: None, no_manager: false }
        }
        let drawn = format_manager_card(view(&open), Detail::Full);
        let ops: Vec<(Op, &str)> = drawn.buttons.iter().map(|b| (b.op, b.text.as_str())).collect();
        assert_eq!(ops, vec![(Op::Toggle, "☐ 1. Ship tonight"), (Op::Toggle, "☐ 2. Wait <review>"), (Op::SendChoices, "Send (0)")]);
        assert_eq!(drawn.buttons[0].option_id.as_deref(), Some("tonight"));
        assert!(drawn.html.contains("Tick up to 2") == false && drawn.html.contains("Tick one or more, then press Send."), "{}", drawn.html);

        payload["max"] = json!(1);
        let exactly_one = card("open", payload.clone(), Value::Null);
        assert!(format_manager_card(view(&exactly_one), Detail::Full).html.contains("Tick exactly 1, then press Send."));

        // A phone that shows titles only gets no toggles (it cannot see what they are).
        assert!(format_manager_card(view(&open), Detail::Title).buttons.is_empty());

        // Sent: both options are marked on the card, and the line under it names them all.
        payload["max"] = json!(2);
        let sent = card("answered", payload, json!({"by": "user", "channel": "telegram", "at": AT,
            "choice": {"id": "tonight,wait", "label": "Ship tonight, Wait <review>"},
            "choices": [{"id": "tonight", "label": "Ship tonight"}, {"id": "wait", "label": "Wait <review>"}]}));
        let html = format_manager_card(view(&sent), Detail::Full).html;
        assert_eq!(html.matches("✅ ").count(), 2, "{html}");
        assert!(card_end_line_with(&sent, &opts(Detail::Full, AT + 60_000)).contains("You chose: Ship tonight, Wait &lt;review&gt;"));
    }

    #[test]
    fn says_plainly_which_choice_was_pressed_numbered_as_listed_with_where_and_when() {
        let pressed = card("answered", choices(), json!({"by": "user", "channel": "telegram", "at": AT, "choice": {"id": "wait", "label": "Wait <review>"}, "note": "x"}));
        assert_eq!(card_end_line_with(&pressed, &opts(Detail::Full, AT + 60_000)), "✅ <b>You chose: 2. Wait &lt;review&gt;</b>\n<i>on Telegram · 20:33</i>");
        // The list on the card marks it too.
        let listed = format_manager_card(CardView { card: &pressed, ok_offered: false, file_link_base: None, no_manager: false }, Detail::Full).html;
        assert!(listed.contains("✅ <b>2. Wait &lt;review&gt;</b>"), "{listed}");
        assert!(!listed.contains("✅ <b>1."));
    }

    /// `assistant-telegram-card-kinds.test.ts` "a card whose task was closed" (TS 660091e6e, 1ce028310).
    #[test]
    fn a_card_whose_task_was_closed_says_so_and_never_loses_its_ok() {
        let about = json!({"taskId": "t-530", "ref": "Nxsys/530"});
        let closed = json!({"aboutTask": about, "taskClosed": {"closedAs": "done", "at": 2}});
        let shown = |kind: &str, status: &str, payload: Value, detail: Detail| {
            let mut c = card(status, payload, Value::Null);
            c["kind"] = json!(kind);
            format_manager_card(CardView { card: &c, ok_offered: false, file_link_base: None, no_manager: false }, detail).html
        };
        assert!(shown("done", "open", closed.clone(), Detail::Full).contains("Task Nxsys/530 was closed (done)."));
        assert!(shown("failed", "open", closed.clone(), Detail::Title).contains("Task Nxsys/530 was closed"));
        assert!(!shown("done", "dismissed", closed.clone(), Detail::Full).contains("was closed"));
        assert!(!shown("done", "open", json!({"aboutTask": about}), Detail::Full).contains("was closed"));

        // The line is not part of what the user decides on: across every length up to the limit, a closed task never
        // takes OK away. Hidden characters count once toward the review limit but longer on Telegram, so the card
        // reaches Telegram's room while still under it.
        let hidden = "\u{200b}".repeat(60);
        let (mut offered, mut refused) = (false, false);
        for n in 2400..=3400 {
            let draft = json!({"to": "#culi-devs", "text": format!("{}{hidden}", "d".repeat(n)), "sha256": "a".repeat(64)});
            let open = card("open", json!({"draft": draft, "aboutTask": about}), Value::Null);
            let shut = card("open", json!({"draft": draft, "aboutTask": about, "taskClosed": {"closedAs": "done", "at": 2}}), Value::Null);
            let ok = crate::assistant::card_ok::card_ok_offered(&open);
            assert_eq!(crate::assistant::card_ok::card_ok_offered(&shut), ok, "{n}");
            offered |= ok;
            refused |= !ok;
        }
        // The range crosses the point where the card stops fitting, or the loop proves nothing.
        assert!(offered && refused);
    }

    /// `assistant-telegram-card-kinds.test.ts`: the place the draft replies into opens from the To line.
    #[test]
    fn the_to_line_links_the_place_the_draft_replies_into() {
        let to_line = |to: &str, link: Option<&str>| {
            let mut d = json!({"to": to, "text": "Fixed.", "sha256": "a".repeat(64)});
            if let Some(l) = link {
                d["link"] = json!(l);
            }
            let c = card("open", json!({"draft": d}), Value::Null);
            let html = format_manager_card(CardView { card: &c, ok_offered: true, file_link_base: None, no_manager: false }, Detail::Full).html;
            html.lines().find(|l| l.starts_with("<b>To:</b>")).unwrap().to_owned()
        };
        assert_eq!(
            to_line("#culi-devs <thread>", Some("https://nxsys.slack.com/archives/C01/p17?thread_ts=1.2&cid=C01")),
            r#"<b>To:</b> <a href="https://nxsys.slack.com/archives/C01/p17?thread_ts=1.2&amp;cid=C01">#culi-devs &lt;thread&gt;</a>"#
        );
        assert_eq!(
            to_line("PR https://github.com/o/r/pull/7", None),
            r#"<b>To:</b> PR <a href="https://github.com/o/r/pull/7">https://github.com/o/r/pull/7</a>"#
        );
        for (to, link) in [("#ops", Some("javascript:alert(1)")), ("see http://example.com", None), ("Jim", None)] {
            let line = to_line(to, link);
            assert!(!line.contains("<a ") && !line.contains("javascript"), "{line}");
        }
        // A link whose address looks like a secret stays off Telegram.
        assert_eq!(to_line("#ops", Some("https://hooks.slack.com/services/T/B/x?token=ghp_x")), "<b>To:</b> #ops");
    }

    #[test]
    fn says_what_an_ok_approved() {
        let ok = card("answered", draft(), json!({"by": "user", "channel": "ppm", "at": AT - 86_400_000, "ok": true, "note": "OK given in PPM"}));
        assert_eq!(card_end_line_with(&ok, &opts(Detail::Full, AT + 60_000)), "✅ <b>You gave your OK:</b> send this draft to #culi-devs\n<i>in PPM · 30 Nov 20:33</i>");
        let no_draft = card("answered", json!({}), json!({"by": "user", "channel": "telegram", "at": AT, "ok": true}));
        assert_eq!(card_end_line_with(&no_draft, &opts(Detail::Full, AT + 60_000)), "✅ <b>You gave your OK:</b> Slack draft to Top\n<i>on Telegram · 20:33</i>");
    }

    #[test]
    fn a_title_only_project_names_no_choice_or_recipient() {
        let pressed = card("answered", choices(), json!({"by": "user", "channel": "ppm", "at": AT, "choice": {"id": "tonight", "label": "Ship tonight"}}));
        assert_eq!(card_end_line_with(&pressed, &opts(Detail::Title, AT + 60_000)), "✅ <b>You chose one of its choices</b>\n<i>in PPM · 20:33</i>");
        let ok = card("answered", draft(), json!({"by": "user", "channel": "ppm", "at": AT, "ok": true}));
        assert_eq!(card_end_line_with(&ok, &opts(Detail::Title, AT + 60_000)), "✅ <b>You gave your OK on its draft</b>\n<i>in PPM · 20:33</i>");
    }

    #[test]
    fn a_caller_that_does_not_say_gets_the_cautious_level() {
        let pressed = card("answered", choices(), json!({"by": "user", "channel": "ppm", "at": AT, "choice": {"id": "tonight", "label": "Ship tonight"}}));
        let end = card_end_line_with(&pressed, &EndLineOptions { zone: Some("Asia/Saigon"), now: Some(AT), ..Default::default() });
        assert_eq!(end, "✅ <b>You chose one of its choices</b>\n<i>in PPM · 20:33</i>");
    }

    #[test]
    fn a_reply_a_dismissal_keep_the_old_ending() {
        let reply = card("answered", json!({}), json!({"by": "user", "channel": "telegram", "at": AT, "note": "You replied on Telegram"}));
        assert_eq!(card_end_line_with(&reply, &opts(Detail::Full, AT)), "<i>You replied on Telegram</i>");
        let dismissed = card("dismissed", json!({}), json!({"by": "user", "channel": "ppm", "at": AT}));
        assert_eq!(card_end_line_with(&dismissed, &opts(Detail::Full, AT)), "<i>Dismissed.</i>");
    }
}
