//! What a turn PPM started on its own may change because the user pressed a card: a card-verified grant.
//!
//! Such a turn refuses everything that changes data or asks for approval: it carries other AIs' words, and a card shown
//! there is the shortest road from injected text to an action. One narrow door stays open. When a manager's message
//! (`message_assistant`) carried into the turn names a card in its `about.card`, PPM reads that card from its own store,
//! never from anybody's text, and lets `settings_set` make exactly the changes the user's own press on it named:
//!
//! - the card is a decision card of the project whose manager chat wrote the message;
//! - the user answered it by pressing a choice or its OK (words are never a press), within [`GRANT_WINDOW_MS`];
//! - the pressed answer carries `effects` (`card_effects`, copied into the answer at the press);
//! - every planned change equals one of them, setting and value, and runs without a card (`direct`) as things stand;
//! - the grant was not used before: [`claim`] marks it in the card's answer in one statement, so it is used once.
//!
//! Nothing else in the turn is unlocked. Card-tier and refused settings stay refused, and so does every other tool.
use super::card_store;
use super::settings_catalog::same_value;
use super::settings_tools::Planned;
use crate::ai_messages::message_assistant::chat_project;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

/// How long after the user's press the card still allows its changes.
pub const GRANT_WINDOW_MS: i64 = 24 * 60 * 60_000;
/// A press time later than now by more than this is not believed.
const CLOCK_SLACK_MS: i64 = 60_000;
const REF_MIN: usize = 8;
const REF_MAX: usize = 64;

/// A card a manager's message carried into this turn (`about.card`), and the manager chat that wrote the message.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Cited {
    pub card: String,
    pub from_session: String,
}

/// What the user's press on a card allows: its card, the button's label, when it was pressed and the stored effects.
#[derive(Clone, Debug)]
pub(crate) struct Grant {
    pub card_id: String,
    pub choice: String,
    pub at: i64,
    pub effects: Vec<Value>,
}

/// The first 8 characters of a card id, as cards are named to the user.
pub(crate) fn short(id: &str) -> String {
    id.chars().take(REF_MIN).collect()
}

/// The cards the messages carried into a turn name, from the structured `about.card` of each manager message (the wake
/// queue's notices), once each. A card named only in a message's words is not one of them.
pub(crate) fn cited(news: &[Value]) -> Vec<Cited> {
    let mut out: Vec<Cited> = vec![];
    for n in news.iter().filter(|n| n["kind"] == "ai_message") {
        let (Some(card), Some(from)) = (n["about"]["card"].as_str().map(str::trim), n["sessionId"].as_str()) else { continue };
        let c = Cited { card: card.to_owned(), from_session: from.to_owned() };
        if !card.is_empty() && !from.is_empty() && !out.contains(&c) {
            out.push(c);
        }
    }
    out
}

/// The id of the card `reference` names: the whole id, or a prefix of at least 8 characters only one card has.
fn resolve(db: &Connection, reference: &str) -> rusqlite::Result<Option<String>> {
    let shaped = (REF_MIN..=REF_MAX).contains(&reference.len()) && reference.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
    if !shaped {
        return Ok(None);
    }
    if let Some(id) = db.query_row("SELECT id FROM assistant_cards WHERE id=?1", [reference], |r| r.get::<_, String>(0)).optional()? {
        return Ok(Some(id));
    }
    let mut stmt = db.prepare("SELECT id FROM assistant_cards WHERE substr(id,1,length(?1))=?1 LIMIT 2")?;
    let ids: Vec<String> = stmt.query_map([reference], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    Ok((ids.len() == 1).then(|| ids[0].clone()))
}

/// The grant the cited card carries now, or why it carries none (worded for the Assistant).
pub(crate) fn of_card(db: &Connection, c: &Cited, now: i64) -> rusqlite::Result<Result<Grant, String>> {
    let Some(id) = resolve(db, &c.card)? else { return Ok(Err("no card has that id".into())) };
    let Some(card) = card_store::read(db, &id)? else { return Ok(Err("no card has that id".into())) };
    if !matches!(card["kind"].as_str(), Some("needs_decision" | "urgent")) {
        return Ok(Err("it is not a decision card".into()));
    }
    if card["status"] != "answered" {
        return Ok(Err(format!("the user has not answered it (it is {})", card["status"].as_str().unwrap_or("unknown"))));
    }
    let from_project = chat_project_key(db, &c.from_session)?;
    if card["projectKey"].as_str().is_none() || card["projectKey"].as_str() != from_project.as_deref() {
        return Ok(Err("it is not a card of the project whose manager chat wrote the message".into()));
    }
    let answer = &card["answer"];
    if answer["by"] != "user" {
        return Ok(Err("the user did not answer it".into()));
    }
    const NOT_ONE_PRESS: &str = "the user did not answer it by pressing one of its buttons (a reply in words, or several ticked at once)";
    // Several ticked at once is refused whatever else the answer says, not only because filing refuses such cards.
    if answer.get("choices").is_some() || answer["choice"]["id"].as_str().is_some_and(|id| id.contains(',')) {
        return Ok(Err(NOT_ONE_PRESS.into()));
    }
    let choice = if answer["ok"] == true {
        "OK".to_owned()
    } else {
        match answer["choice"]["id"].as_str() {
            Some(_) => answer["choice"]["label"].as_str().unwrap_or("").to_owned(),
            None => return Ok(Err(NOT_ONE_PRESS.into())),
        }
    };
    let Some(effects) = answer["effects"].as_array().filter(|e| !e.is_empty()) else {
        return Ok(Err("the answer the user pressed names no change to Settings".into()));
    };
    let at = answer["at"].as_i64().unwrap_or(0);
    if at <= 0 || now - at > GRANT_WINDOW_MS || at - now > CLOCK_SLACK_MS {
        return Ok(Err("the user answered it more than 24 hours ago".into()));
    }
    if answer.get("grant").is_some_and(|g| !g.is_null()) {
        return Ok(Err(format!("its changes were already made once ({})", answer["grant"]["state"].as_str().unwrap_or("used"))));
    }
    Ok(Ok(Grant { card_id: id, choice, at, effects: effects.clone() }))
}

/// The path of the project a chat (or a Codex thread) belongs to, as cards store it (`project_key`).
fn chat_project_key(db: &Connection, chat: &str) -> rusqlite::Result<Option<String>> {
    let Some(name) = chat_project(db, chat)? else { return Ok(None) };
    db.query_row("SELECT path FROM projects WHERE name=?1", [name], |r| r.get(0)).optional()
}

/// Whether every planned change is one the effects name, setting and value.
fn covers(effects: &[Value], planned: &[Planned]) -> bool {
    !planned.is_empty() && planned.iter().all(|p| effects.iter().any(|e| e["setting"] == p.key.as_str() && same_value(&e["value"], &p.after)))
}

/// Why a planned change no longer matches what the user saw, or `None`: each setting must still hold the value it had
/// when the user pressed (`before`, recorded at the press). A setting changed since (by hand, say) cancels the press for
/// it: the user's later choice wins.
fn moved_since_press(effects: &[Value], planned: &[Planned]) -> Option<String> {
    for p in planned {
        let e = effects.iter().find(|e| e["setting"] == p.key.as_str())?;
        let label = e["label"].as_str().unwrap_or(&p.key);
        match e.get("before") {
            None => return Some(format!("PPM did not record what {label} held when the user pressed, so it cannot tell whether it changed since")),
            Some(was) if !same_value(was, &p.before) => {
                return Some(format!("{label} changed since the user pressed (it held {}, it holds {} now), and the later change stands", one(was), one(&p.before)));
            }
            Some(_) => {}
        }
    }
    None
}

fn one(v: &Value) -> String {
    match v {
        Value::Null => "nothing".into(),
        Value::String(s) => format!("\u{201c}{}\u{201d}", s.chars().take(60).collect::<String>()),
        other => other.to_string().chars().take(60).collect(),
    }
}

fn names(effects: &[Value]) -> String {
    effects.iter().map(|e| format!("{} → {}", e["label"].as_str().unwrap_or(""), e["shown"].as_str().unwrap_or(""))).collect::<Vec<_>>().join("; ")
}

/// For a `settings_set` plan in a turn PPM started: the first cited card whose pressed answer names every planned change,
/// or why none does. `always_ask` is the plan's (Some when a change asks on a card of its own: never granted).
pub(crate) fn find(db: &Connection, cited: &[Cited], planned: &[Planned], always_ask: Option<&str>, now: i64) -> rusqlite::Result<Result<Grant, String>> {
    if let Some(why) = always_ask {
        return Ok(Err(format!("this change asks the user on a card of its own ({why}), which no earlier choice replaces")));
    }
    let mut whys = vec![];
    for c in cited {
        match of_card(db, c, now)? {
            Ok(g) if covers(&g.effects, planned) => match moved_since_press(&g.effects, planned) {
                None => return Ok(Ok(g)),
                Some(why) => whys.push(format!("card {}: {why}", short(&g.card_id))),
            },
            Ok(g) => whys.push(format!("card {}: the user chose \u{201c}{}\u{201d}, which changes only {}", short(&g.card_id), g.choice, names(&g.effects))),
            Err(why) => whys.push(format!("card {}: {why}", short(&c.card))),
        }
    }
    Ok(Err(if whys.is_empty() { "no manager message in this turn names a card".into() } else { whys.join("; ") }))
}

/// Marks the card's grant as being used by `session`, in one statement that succeeds only for a grant never used: false
/// when another call took it first.
pub(crate) fn claim(db: &Connection, card_id: &str, session: &str, now: i64) -> rusqlite::Result<bool> {
    let grant = json!({"state": "claimed", "at": now, "session": session});
    Ok(db.execute(
        "UPDATE assistant_cards SET answer_json=json_set(answer_json,'$.grant',json(?1)),updated_at=?2
          WHERE id=?3 AND status='answered' AND json_extract(answer_json,'$.grant') IS NULL",
        params![grant.to_string(), now, card_id],
    )? == 1)
}

/// How a claimed grant ended.
pub(crate) enum Finish<'a> {
    /// The changes were made: their settings-history ids.
    Used { change_ids: &'a [i64], changes: &'a [Planned] },
    /// Nothing was written (a value moved meanwhile): the user's choice stays available.
    Release,
    /// A write failed part way: the grant stays spent, so nothing is applied twice. The changes that landed before it.
    Failed { note: &'a str, change_ids: &'a [i64] },
}

pub(crate) fn finish(db: &Connection, card_id: &str, how: Finish, now: i64) -> rusqlite::Result<()> {
    const CLAIMED: &str = "id=?3 AND json_extract(answer_json,'$.grant.state')='claimed'";
    let set = |grant: Value| {
        db.execute(&format!("UPDATE assistant_cards SET answer_json=json_set(answer_json,'$.grant',json(?1)),updated_at=?2 WHERE {CLAIMED}"), params![grant.to_string(), now, card_id])
    };
    match how {
        Finish::Used { change_ids, changes } => {
            let session: Option<String> = db.query_row("SELECT json_extract(answer_json,'$.grant.session') FROM assistant_cards WHERE id=?1", [card_id], |r| r.get(0)).optional()?.flatten();
            let changes: Vec<Value> = changes.iter().map(|p| json!({"setting": p.key, "value": p.after})).collect();
            set(json!({"state": "used", "usedAt": now, "session": session, "changeIds": change_ids, "changes": changes}))?;
        }
        Finish::Release => {
            db.execute(
                &format!("UPDATE assistant_cards SET answer_json=json_remove(answer_json,'$.grant'),updated_at=?1 WHERE {}", CLAIMED.replace("?3", "?2")),
                params![now, card_id],
            )?;
        }
        Finish::Failed { note, change_ids } => {
            set(json!({"state": "failed", "at": now, "note": note, "changeIds": change_ids}))?;
        }
    }
    Ok(())
}

/// What the cited card allows, as the turn's context tells the Assistant before it acts: the changes it may make, or why
/// the card allows nothing.
pub(crate) fn preview(db: &Connection, c: &Cited, now: i64) -> Value {
    match of_card(db, c, now) {
        Ok(Ok(g)) => json!({
            "card": short(&g.card_id), "ok": true, "choice": g.choice, "at": g.at,
            "changes": g.effects.iter().map(|e| format!("{} → {}", e["label"].as_str().unwrap_or(""), e["shown"].as_str().unwrap_or(""))).collect::<Vec<_>>(),
            "settings": g.effects.iter().map(|e| json!({"setting": e["setting"], "value": e["value"]})).collect::<Vec<_>>(),
        }),
        Ok(Err(why)) => json!({"card": short(&c.card), "ok": false, "why": why}),
        Err(_) => json!({"card": short(&c.card), "ok": false, "why": "PPM could not read it"}),
    }
}

#[cfg(test)]
#[path = "card_grant_tests.rs"]
mod tests;
