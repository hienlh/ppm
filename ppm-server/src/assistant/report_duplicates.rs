//! The duplicate guard of `report_to_assistant`. A manager that files a card about a matter another of its cards is
//! still waiting on used to leave the user two cards (and, an hour later, five) to read: PPM told it about its open
//! cards in a note, and nothing made it act. Now a card that looks like an open one of the same manager is not filed
//! until the call says what it is to the old one: `supersedes` it, `update` it, or `distinct` from it with a reason.
//!
//! Runs inside the filing transaction (`report_tools::execute_report_tx`), so two filings at once cannot both pass, and
//! asks no model: the decision is SQL plus the rules below, the same for every provider.
//!
//! A candidate is an open card of the same project that the manager owns (not the Assistant's, not PPM's own answer
//! cards, nothing the user answered) of the same class: `needs_decision` and `urgent` are one class, `done` and `failed`
//! the other. A `done` about a task is news about a pending decision on it, not a copy of it.
//!
//! The card matches a candidate when it has the same task, the same chat, or a ticket/PR token in common; two titles
//! that name different tickets never match on words. Otherwise the titles match when they share at least two content
//! words and the share of all their words reaches the threshold (25% unless Settings say otherwise).
//!
//! Never a deadlock: the third identical refusal (same manager, same cards) is filed with a note, as the button check
//! does, because "never hold back a decision" outranks tidiness.
use super::{
    card_button_check::{forget_refusals, note_refusal, refusals, PASS_AFTER_REFUSALS},
    report_tools::{age_text, open_cards_of_manager, ManagerRow},
    telegram::card_format::prefix,
};
use regex::Regex;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::{
    collections::{BTreeSet, HashSet},
    sync::LazyLock,
};

/// The title similarity, in percent, a pair needs when the setting was never saved.
pub const DEFAULT_TITLE_PERCENT: i64 = 25;
/// The range the setting takes. The ceiling is what keeps a high number from being a way to switch the guard off.
pub const TITLE_PERCENT_MIN: i64 = 15;
pub const TITLE_PERCENT_MAX: i64 = 60;
/// Related cards a refusal lists.
pub const MATCHES_SHOWN: usize = 5;
/// What `distinct_reason` may hold.
pub const DISTINCT_REASON_MIN: usize = 12;
pub const DISTINCT_REASON_MAX: usize = 200;
/// A related card's title as the refusal quotes it.
const TITLE_SHOWN: usize = 80;

const STOP_WORDS: &[&str] = &[
    "của", "và", "là", "cho", "để", "đã", "được", "không", "có", "anh", "em", "cần", "chưa", "thì", "này", "đó", "một", "các", "những",
    "với", "trong", "khi", "nhưng", "the", "an", "of", "to", "for", "and", "is", "are", "in", "on", "with", "not", "no", "it", "this", "that",
];

/// `NX-1234`, `owner/repo#12`, `ppm/165`, `#206`: what a title names when it is about one ticket, PR or task.
static TICKET_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b[A-Z]{2,6}-\d{1,6}\b|\b[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+#\d+\b|\b[A-Za-z][A-Za-z0-9_-]*/\d{1,6}\b|#\d{1,6}\b").unwrap()
});

/// Whether the guard is on (Settings → PPM Assistant); on unless switched off.
pub fn enabled(assistant_settings: &Value) -> bool {
    assistant_settings["duplicate_card_guard"].as_bool().unwrap_or(true)
}

/// The title similarity a pair needs, as a fraction: the saved percent when it is a whole number in range.
pub fn title_threshold(assistant_settings: &Value) -> f64 {
    let pct = assistant_settings["duplicate_title_percent"]
        .as_i64()
        .filter(|p| (TITLE_PERCENT_MIN..=TITLE_PERCENT_MAX).contains(p))
        .unwrap_or(DEFAULT_TITLE_PERCENT);
    pct as f64 / 100.0
}

/// The class a kind is compared within, or `None` for a kind the guard never looks at.
pub fn class_of(kind: &str) -> Option<&'static str> {
    match kind {
        "needs_decision" | "urgent" => Some("decision"),
        "done" | "failed" => Some("report"),
        _ => None,
    }
}

/// What the card being filed says about itself.
pub struct NewCard<'a> {
    pub class: &'static str,
    pub title: &'a str,
    /// `payload.aboutTask` as the report resolved it: `{ taskId, ref, title }`.
    pub task: Option<&'a Value>,
    /// The chat the card is about, once resolved to a session id of this project.
    pub chat: Option<&'a str>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Why {
    Task(String),
    Chat,
    Ticket(String),
    /// Title similarity, in percent.
    Title(u32),
}

impl Why {
    fn strength(&self) -> u8 {
        match self {
            Why::Task(_) => 4,
            Why::Chat => 3,
            Why::Ticket(_) => 2,
            Why::Title(_) => 1,
        }
    }
    fn text(&self) -> String {
        match self {
            Why::Task(r) if r.is_empty() => "same task".into(),
            Why::Task(r) => format!("same task {r}"),
            Why::Chat => "same chat".into(),
            Why::Ticket(t) => format!("both name {t}"),
            Why::Title(p) => format!("titles {p}% alike"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Related {
    pub card: Value,
    pub why: Why,
}

impl Related {
    fn id(&self) -> &str {
        self.card["id"].as_str().unwrap_or("")
    }
}

fn tickets(title: &str) -> BTreeSet<String> {
    TICKET_RE.find_iter(title).map(|m| m.as_str().to_lowercase()).collect()
}

fn words(title: &str) -> HashSet<String> {
    title
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() > 1 && !STOP_WORDS.contains(w) && !w.chars().all(char::is_numeric))
        .map(str::to_owned)
        .collect()
}

/// How alike two titles' words are, from 0 to 1, as the guard measures it (stop words and numbers left out); 0 when
/// they share fewer than two words.
pub fn title_likeness(a: &str, b: &str) -> f64 {
    let (wa, wb) = (words(a), words(b));
    // The same words, however few ("Ship it?" twice), are the same title.
    if !wa.is_empty() && wa == wb {
        return 1.0;
    }
    let shared = wa.intersection(&wb).count();
    if shared < 2 {
        return 0.0;
    }
    shared as f64 / wa.union(&wb).count() as f64
}

/// Whether the new card and this open card are about one matter, and why. `None` when they are not.
pub fn related(new: &NewCard<'_>, other: &Value, threshold: f64) -> Option<Why> {
    let payload = &other["payload"];
    if let (Some(a), Some(b)) = (new.task.and_then(|t| t["taskId"].as_str()), payload["aboutTask"]["taskId"].as_str()) {
        if a == b {
            return Some(Why::Task(new.task.and_then(|t| t["ref"].as_str()).unwrap_or("").to_owned()));
        }
    }
    if let (Some(a), Some(b)) = (new.chat, payload["aboutChat"]["sessionId"].as_str()) {
        if a == b {
            return Some(Why::Chat);
        }
    }
    let other_title = other["title"].as_str().unwrap_or("");
    let (ta, tb) = (tickets(new.title), tickets(other_title));
    if let Some(shared) = ta.intersection(&tb).next() {
        return Some(Why::Ticket(shared.clone()));
    }
    // Both name tickets and none is the same one: two matters, however alike the words.
    if !ta.is_empty() && !tb.is_empty() {
        return None;
    }
    let (wa, wb) = (words(new.title), words(other_title));
    let shared = wa.intersection(&wb).count();
    if shared < 2 {
        return None;
    }
    let share = shared as f64 / wa.union(&wb).count() as f64;
    (share >= threshold).then(|| Why::Title((share * 100.0).round() as u32))
}

/// Whether an open card can be what a new one duplicates: the manager's own report, not answered, not PPM's, and not
/// an answer to a user's reply (`replyTo` / `answersCard`, which ppm/364 puts on the card that answers a reply: it
/// continues a conversation about the card the reply answered, it does not repeat another card).
pub fn is_candidate(card: &Value) -> bool {
    let payload = &card["payload"];
    card["status"] == "open"
        && card["answer"].is_null()
        && payload["byAssistant"] != true
        && payload["filedByPpm"] != true
        && payload["replyTo"].is_null()
        && payload["answersCard"].is_null()
}

/// The cards that look like `new`, strongest reason first and the newest first among equals.
pub fn find_related(cards: &[Value], new: &NewCard<'_>, threshold: f64) -> Vec<Related> {
    let mut found: Vec<Related> = cards
        .iter()
        .filter(|c| is_candidate(c) && class_of(c["kind"].as_str().unwrap_or("")) == Some(new.class))
        .filter_map(|c| related(new, c, threshold).map(|why| Related { card: c.clone(), why }))
        .collect();
    found.sort_by(|a, b| b.why.strength().cmp(&a.why.strength()).then(b.card["createdAt"].as_i64().cmp(&a.card["createdAt"].as_i64())));
    found
}

/// What the call asked: filed against its open siblings.
pub struct Request<'a> {
    /// An open card left out of the comparison: the card of the series this one joins the line behind (`card_queue`).
    pub except: Option<&'a str>,
    pub kind: &'a str,
    pub title: &'a str,
    pub task: Option<&'a Value>,
    pub chat: Option<&'a str>,
    /// The card ids `supersedes` names (whole, or their first characters).
    pub supersedes: &'a [String],
    /// The reason that came with `distinct: true`, when it did.
    pub distinct_reason: Option<&'a str>,
    pub now: i64,
}

#[derive(Debug, PartialEq)]
pub enum Verdict {
    /// File it. `note` goes back to the manager, `check` is stored on the card as `payload.duplicateCheck`.
    Pass { note: Option<String>, check: Option<Value> },
    /// Not filed: send this back.
    Refuse(String),
}

fn names(card_id: &str, refs: &[String]) -> bool {
    let id = card_id.to_lowercase();
    refs.iter().any(|r| r.len() >= 8 && id.starts_with(&r.to_lowercase()))
}

fn matches_json(found: &[Related]) -> Value {
    Value::Array(
        found
            .iter()
            .map(|r| json!({"id": r.id(), "title": prefix(r.card["title"].as_str().unwrap_or(""), TITLE_SHOWN), "why": r.why.text()}))
            .collect(),
    )
}

fn lines(found: &[&Related], now: i64) -> String {
    let mut out: Vec<String> = found
        .iter()
        .take(MATCHES_SHOWN)
        .map(|r| {
            format!(
                "- {} [{}] \"{}\" ({} old; {})",
                prefix(r.id(), 8),
                r.card["kind"].as_str().unwrap_or(""),
                prefix(r.card["title"].as_str().unwrap_or(""), TITLE_SHOWN),
                age_text(now - r.card["createdAt"].as_i64().unwrap_or(now)),
                r.why.text()
            )
        })
        .collect();
    if found.len() > MATCHES_SHOWN {
        out.push(format!("…and {} more.", found.len() - MATCHES_SHOWN));
    }
    out.join("\n")
}

fn refusal_text(found: &[&Related], now: i64, named_unrelated: bool) -> String {
    let first = prefix(found[0].id(), 8);
    let head = if named_unrelated {
        "Not filed: `supersedes` names none of the cards this one looks like, and the user should not have to read both."
    } else {
        "Not filed: this card looks like another of your cards still waiting on the user, and the user should not have to read both."
    };
    format!(
        "{head}\n{}\nCall again with exactly one of:\n\
         - `supersedes: \"{first}\"` when this card replaces it (it is withdrawn and shown on this card as the previous card);\n\
         - `update: \"{first}\"`, with the new `title` and whichever of `body`, `options` or `does` changed, to rewrite that card in place when this is the same question with news (the user is told once);\n\
         - `distinct: true` with `distinct_reason` ({DISTINCT_REASON_MIN} to {DISTINCT_REASON_MAX} characters) when this is a different matter that needs a card of its own.",
        lines(found, now)
    )
}

/// Decides whether the card is filed. Reads the manager's open cards in `db`; call it inside the filing transaction.
pub fn evaluate(db: &Connection, caller: &ManagerRow, assistant_settings: &Value, req: &Request<'_>) -> rusqlite::Result<Verdict> {
    let pass = || Ok(Verdict::Pass { note: None, check: None });
    if !enabled(assistant_settings) {
        return pass();
    }
    let Some(class) = class_of(req.kind) else { return pass() };
    let new = NewCard { class, title: req.title, task: req.task, chat: req.chat };
    let found = find_related(&open_cards_of_manager(db, &caller.project_key, req.except)?, &new, title_threshold(assistant_settings));
    if found.is_empty() {
        return pass();
    }
    let key = format!("dup\n{}\n{}", caller.session_id, found.iter().map(Related::id).collect::<BTreeSet<_>>().into_iter().collect::<Vec<_>>().join(","));
    if let Some(reason) = req.distinct_reason {
        forget_refusals(&key);
        return Ok(Verdict::Pass { note: None, check: Some(json!({"matches": matches_json(&found), "distinctReason": reason})) });
    }
    let (covered, rest): (Vec<&Related>, Vec<&Related>) = found.iter().partition(|r| names(r.id(), req.supersedes));
    if !covered.is_empty() {
        forget_refusals(&key);
        let note = (!rest.is_empty()).then(|| {
            format!(
                "Still open and related to this card:\n{}\nIf this card replaces them too, withdraw them with `report_withdraw` (`superseded_by` this card).",
                lines(&rest, req.now)
            )
        });
        return Ok(Verdict::Pass { note, check: None });
    }
    let all: Vec<&Related> = found.iter().collect();
    if refusals(&key, req.now) >= PASS_AFTER_REFUSALS {
        forget_refusals(&key);
        let note = format!(
            "Filed although it looks like these open cards, because PPM already refused it {PASS_AFTER_REFUSALS} times and the user must not be kept waiting. Next time say what it is to them with `supersedes`, `update` or `distinct`:\n{}",
            lines(&all, req.now)
        );
        return Ok(Verdict::Pass { note: Some(note), check: Some(json!({"matches": matches_json(&found), "overridden": true})) });
    }
    note_refusal(&key, req.now);
    Ok(Verdict::Refuse(refusal_text(&all, req.now, !req.supersedes.is_empty())))
}

#[cfg(test)]
#[path = "report_duplicates_tests.rs"]
mod tests;
