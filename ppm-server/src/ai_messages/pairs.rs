//! The loop guard between two AI chats (a manager and another project's manager, or a manager and the Assistant).
//!
//! What it counts is a back-and-forth, not traffic (ppm/504): a message adds one only when it answers the other side —
//! the other chat sent the last message of the pair, within [`REPLY_WINDOW_MS`], about the same thing (`about.task`,
//! else `about.card`; a side that names nothing matches anything). A message in the same direction as the last one (a
//! report, a second report) leaves the count as it is; a message on another task, or after a longer gap, starts it
//! again from 0. Messages PPM passes on by itself (`route_failed`, `auto`, a blocked card's `needs`) never count.
//!
//! At the cap ([`limits`]: `ai_pair_cap`, `ai_pair_cap_assistant` for a pair with the Assistant) the pair is paused:
//! later messages between them are refused, held on the one card the user gets, and their senders are told. It
//! reopens when the user writes in either chat, presses the card's button ([`resume`]), or by itself after
//! `ai_pair_reopen_minutes` (0: only the user). Each sender of a held message is then told to send it again. The
//! sender's hourly cap (`guard`, `ai_messaging_per_hour`) stays the ceiling a real loop hits whatever reopens it.
use crate::{api, assistant::card_store, Server};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

/// The pause card and the ways a pause ends live in `pair_pause.rs`; callers keep reaching them through `pairs`.
pub(crate) use super::pair_pause::{file_pause_card, on_user_wrote, resume, start};

/// How the Assistant stands in a pair: its session ids change, its place does not.
pub(crate) const ASSISTANT: &str = "assistant";
/// The columns added to `ai_message_pairs` after it first shipped (`storage.rs` adds them to an older database).
pub(crate) const PAIR_COLUMNS: [&str; 2] = ["last_from", "last_subject"];

pub(crate) const CAP_KEY: &str = "ai_pair_cap";
pub(crate) const CAP_ASSISTANT_KEY: &str = "ai_pair_cap_assistant";
pub(crate) const REOPEN_KEY: &str = "ai_pair_reopen_minutes";
pub(crate) const CAP_DEFAULT: i64 = 8;
pub(crate) const CAP_ASSISTANT_DEFAULT: i64 = 16;
pub(crate) const CAP_MIN: i64 = 4;
pub(crate) const CAP_MAX: i64 = 40;
pub(crate) const REOPEN_DEFAULT: i64 = 60;
pub(crate) const REOPEN_MAX: i64 = 1440;
/// How soon an answer must follow to count as one: a loop is fast, a reply hours later is a new conversation.
pub(crate) const REPLY_WINDOW_MS: i64 = 30 * 60_000;
/// Held messages kept on a pause card, and how much of each.
pub(crate) const HELD_MAX: usize = 10;
pub(crate) const HELD_CHARS: usize = 300;
/// The label of the card's button, on every surface. No "continue": PPM refuses labels that read two ways.
pub(crate) const RESUME_LABEL: &str = "Let them keep talking";

pub(crate) const PAUSED_REFUSAL: &str = "Refused: you and that chat kept answering each other with no word from the user, so PPM paused you two in case it is a loop. PPM shows this message to the user on the pause card. When the user lets you keep talking (or the pause ends by itself), PPM tells you: send it again then. Until then, say what you need in your answer.";

/// The thresholds the user set, from the Assistant's settings row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Limits {
    pub cap: i64,
    pub cap_assistant: i64,
    /// Minutes until a paused pair reopens by itself; 0 = only the user reopens it.
    pub reopen_minutes: i64,
}

fn whole(v: &Value, min: i64, max: i64, default: i64) -> i64 {
    v.as_f64().filter(|n| n.is_finite() && n.fract() == 0.0).map(|n| (n as i64).clamp(min, max)).unwrap_or(default)
}

pub(crate) fn cap(assistant: &Value) -> i64 {
    whole(&assistant[CAP_KEY], CAP_MIN, CAP_MAX, CAP_DEFAULT)
}
pub(crate) fn cap_assistant(assistant: &Value) -> i64 {
    whole(&assistant[CAP_ASSISTANT_KEY], CAP_MIN, CAP_MAX, CAP_ASSISTANT_DEFAULT)
}
pub(crate) fn reopen_minutes(assistant: &Value) -> i64 {
    whole(&assistant[REOPEN_KEY], 0, REOPEN_MAX, REOPEN_DEFAULT)
}

pub(crate) fn limits(assistant: &Value) -> Limits {
    Limits { cap: cap(assistant), cap_assistant: cap_assistant(assistant), reopen_minutes: reopen_minutes(assistant) }
}

/// The limits for a connection: settings that cannot be read count as the defaults.
pub(crate) fn limits_of(db: &Connection) -> Limits {
    limits(&crate::assistant::settings::stored(db).unwrap_or(Value::Null))
}

/// Whether `before` → `after` lets AI chats talk more: a higher cap. Used by the settings catalog (a card asks).
pub(crate) fn cap_raised(before: &Value, after: &Value) -> bool {
    matches!((before.as_f64(), after.as_f64()), (Some(b), Some(a)) if a > b)
}
/// Whether `before` → `after` lets a pause end sooner: from "only the user" to a time, or a shorter time.
pub(crate) fn reopen_loosened(before: &Value, after: &Value) -> bool {
    let b = before.as_f64().unwrap_or(REOPEN_DEFAULT as f64);
    matches!(after.as_f64(), Some(a) if a > 0.0 && (b <= 0.0 || a < b))
}

impl Limits {
    /// The cap of the pair `a`–`b`: the Assistant's own when it is one of them.
    pub(crate) fn cap_for(&self, a: &str, b: &str) -> i64 {
        if a == ASSISTANT || b == ASSISTANT { self.cap_assistant } else { self.cap }
    }
}

pub(crate) fn key(a: &str, b: &str) -> String {
    if a < b { format!("{a}|{b}") } else { format!("{b}|{a}") }
}

/// What a message is about, for "the same thing": its task (case aside), else its card.
pub(crate) fn subject(about: Option<&Value>) -> Option<String> {
    let about = about?;
    about["task"].as_str().map(|t| format!("task:{}", t.trim().to_lowercase()))
        .or_else(|| about["card"].as_str().map(|c| format!("card:{}", c.trim())))
}

/// Whether a message sent through `via` counts at all: PPM's own passes are not two AIs answering each other.
pub(crate) fn counts_via(via: &str) -> bool {
    !matches!(via, "route_failed" | "auto" | "blocked_card")
}

fn same_subject(a: Option<&str>, b: Option<&str>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    }
}

/// Whether the pair is paused now. A pause older than `ai_pair_reopen_minutes` is not: [`reopen_expired`] lifts it.
pub(crate) fn is_paused(db: &Connection, a: &str, b: &str, now: i64) -> rusqlite::Result<bool> {
    let closed: Option<Option<i64>> = db
        .query_row("SELECT closed_at FROM ai_message_pairs WHERE pair_key=?1", [key(a, b)], |r| r.get(0))
        .optional()?;
    let Some(at) = closed.flatten() else { return Ok(false) };
    let minutes = limits_of(db).reopen_minutes;
    Ok(minutes == 0 || now - at < minutes * 60_000)
}

/// Counts one message delivered from `from` to `to`, about `subject`. `true` when it reached the cap and the pair is
/// now paused (the caller files the card).
pub(crate) fn count(db: &Connection, from: &str, to: &str, subject: Option<&str>, now: i64) -> rusqlite::Result<bool> {
    count_with(db, from, to, subject, now, limits_of(db))
}

pub(crate) fn count_with(db: &Connection, from: &str, to: &str, subject: Option<&str>, now: i64, limits: Limits) -> rusqlite::Result<bool> {
    let k = key(from, to);
    let last: Option<(i64, Option<i64>, Option<String>, Option<String>)> = db
        .query_row(
            "SELECT consecutive, last_at, last_from, last_subject FROM ai_message_pairs WHERE pair_key=?1",
            [&k],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let n = match &last {
        Some((n, Some(at), Some(last_from), last_subject)) if now - at <= REPLY_WINDOW_MS && same_subject(last_subject.as_deref(), subject) => {
            if last_from != from { n + 1 } else { *n }
        }
        _ => 0,
    };
    db.execute(
        "INSERT INTO ai_message_pairs(pair_key,a,b,consecutive,last_at,last_from,last_subject) VALUES(?1,?2,?3,?4,?5,?6,?7)
         ON CONFLICT(pair_key) DO UPDATE SET consecutive=excluded.consecutive, last_at=excluded.last_at,
           last_from=excluded.last_from, last_subject=excluded.last_subject",
        params![k, from.min(to), from.max(to), n, now, from, subject],
    )?;
    if n >= limits.cap_for(from, to) {
        let changed = db.execute("UPDATE ai_message_pairs SET closed_at=?2 WHERE pair_key=?1 AND closed_at IS NULL", params![k, now])?;
        return Ok(changed > 0);
    }
    Ok(false)
}

/// How a manager chat stands in its pairs: its id as `manager_chats` keeps it (what `message_assistant` and
/// `message_manager` count under), whichever of `ids` the caller knows it by; the first id when none is a manager's.
pub(crate) fn manager_member(db: &Connection, ids: &[&str]) -> rusqlite::Result<String> {
    for id in ids {
        let found: Option<String> = db.query_row("SELECT session_id FROM manager_chats WHERE session_id=?1", [id], |r| r.get(0)).optional()?;
        if let Some(found) = found {
            return Ok(found);
        }
    }
    Ok(ids.first().map(|s| s.to_string()).unwrap_or_default())
}

/// A message refused because its pair is paused: kept on the pause card (at most [`HELD_MAX`], each cut to
/// [`HELD_CHARS`]) so the user can read what they would say, with who to tell when the pause ends. `notify` is the chat
/// to tell (`project` `__assistant__` for the Assistant). Answers the card id when the card changed.
#[allow(clippy::too_many_arguments)]
pub(crate) fn hold(db: &Connection, a: &str, b: &str, notify: &str, project: &str, title: &str, text: &str, now: i64) -> rusqlite::Result<Option<String>> {
    let card: Option<Option<String>> = db.query_row("SELECT card_id FROM ai_message_pairs WHERE pair_key=?1", [key(a, b)], |r| r.get(0)).optional()?;
    let Some(card) = card.flatten() else { return Ok(None) };
    let payload: Option<String> = db
        .query_row("SELECT payload_json FROM assistant_cards WHERE id=?1 AND status='open'", [&card], |r| r.get(0))
        .optional()?;
    let Some(mut payload) = payload.and_then(|p| serde_json::from_str::<Value>(&p).ok()) else { return Ok(None) };
    if !payload["aiPair"].is_object() {
        return Ok(None);
    }
    let mut held = payload["aiPair"]["held"].as_array().cloned().unwrap_or_default();
    // A retry of the same words is held once.
    let cut_text = crate::schedules::neutralize_ppm_tags(&text.trim().chars().take(HELD_CHARS).collect::<String>());
    if held.iter().any(|h| h["from"] == notify && h["text"].as_str().is_some_and(|t| t.trim_end_matches('…') == cut_text)) {
        return Ok(None);
    }
    if held.len() >= HELD_MAX {
        payload["aiPair"]["heldMore"] = json!(payload["aiPair"]["heldMore"].as_i64().unwrap_or(0) + 1);
    } else {
        let cut: String = text.trim().chars().take(HELD_CHARS).collect();
        let cut = if text.trim().chars().count() > HELD_CHARS { format!("{cut}…") } else { cut };
        held.push(json!({
            "from": notify, "project": project, "title": crate::schedules::neutralize_ppm_tags(title),
            "text": crate::schedules::neutralize_ppm_tags(&cut), "at": now,
        }));
        payload["aiPair"]["held"] = Value::Array(held);
    }
    db.execute("UPDATE assistant_cards SET payload_json=?2, updated_at=?3 WHERE id=?1", params![card, payload.to_string(), now])?;
    Ok(Some(card))
}

/// The pause card of the pair `a`–`b`, when it has one.
pub(crate) fn card_of(db: &Connection, a: &str, b: &str) -> rusqlite::Result<Option<String>> {
    Ok(db.query_row("SELECT card_id FROM ai_message_pairs WHERE pair_key=?1", [key(a, b)], |r| r.get::<_, Option<String>>(0)).optional()?.flatten())
}

/// The pause card to announce after `outcome`: the pair's, when the message was refused because the pair is paused.
pub(crate) fn held_card_after(db: &Connection, outcome: &super::Outcome, a: &str, b: &str) -> rusqlite::Result<Option<String>> {
    match outcome {
        super::Outcome::Refused(reason) if reason == PAUSED_REFUSAL => card_of(db, a, b),
        _ => Ok(None),
    }
}

/// Tells the open surfaces a pause card changed (a message was held on it).
pub(crate) async fn announce_card(s: &Server, card: Option<String>) {
    let Some(id) = card else { return };
    if let Ok(Some(card)) = api::db(s.clone(), move |db| Ok(card_store::read(db, &id)?)).await {
        card_store::announce(s, &card, false, "changed").await;
    }
}

/// The user wrote in a chat that goes by `ids` (every id it went by is looked up too): every pair it is in starts
/// again from 0 and reopens. Answers the cards of the pairs that were paused.
pub(crate) fn user_wrote(db: &Connection, ids: &[&str]) -> rusqlite::Result<Vec<String>> {
    let mut all: Vec<String> = Vec::new();
    for id in ids.iter().filter(|i| !i.is_empty()) {
        if *id == ASSISTANT {
            all.push(ASSISTANT.to_owned());
            continue;
        }
        for known in crate::basic::sessions::identity_ids(db, id).unwrap_or_else(|_| vec![id.to_string()]) {
            if !all.contains(&known) {
                all.push(known);
            }
        }
        if !all.iter().any(|a| a == id) {
            all.push(id.to_string());
        }
    }
    let ids: Vec<&str> = all.iter().map(String::as_str).collect();
    let mut cards = Vec::new();
    for id in &ids {
        let mut q = db.prepare_cached("SELECT card_id FROM ai_message_pairs WHERE (a=?1 OR b=?1) AND closed_at IS NOT NULL AND card_id IS NOT NULL")?;
        let found: Vec<String> = q.query_map([id], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        cards.extend(found);
        db.execute(
            "UPDATE ai_message_pairs SET consecutive=0, closed_at=NULL, card_id=NULL, last_from=NULL WHERE (a=?1 OR b=?1) AND (consecutive>0 OR closed_at IS NOT NULL)",
            [id],
        )?;
    }
    Ok(cards)
}

#[cfg(test)]
#[path = "pairs_tests.rs"]
mod tests;
