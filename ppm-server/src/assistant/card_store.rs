//! Compare-and-set changes to a card's status, and telling every screen about them (TS `assistant-cards.service.ts` +
//! `assistant-cards-db.ts` + `assistant-cards-announce.ts`). Every change is compare-and-set on the status the caller
//! read, so of two surfaces answering one card only the first changes it and the second is told who won.
//!
//! The functions take a `Connection`, so a test runs them on an in-memory database and the routes on the server's.
use super::{cards::render, managers, waiting_counts};
use crate::{api::Failure, Server};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use std::sync::OnceLock;
use tokio::sync::broadcast;

/// Kinds that wait on the user while open: the waiting counts are made of these.
pub const WAITING_CARD_KINDS: [&str; 6] = ["needs_decision", "urgent", "approval", "question", "rules_change", "budget"];

const SELECT: &str = "SELECT c.*,p.name AS project_name FROM assistant_cards c LEFT JOIN projects p ON p.path=c.project_key";

/// One change of a card, as the card listeners (the wake queue, the Telegram relay) hear it: `created`, `changed`,
/// `shown` (a queued approval reached the front), `overdue`, or `restored` (the user brought back a withdrawn card).
#[derive(Clone, Debug)]
pub struct CardChange {
    pub card: Value,
    pub change: &'static str,
}

pub fn changes() -> &'static broadcast::Sender<CardChange> {
    static CHANGES: OnceLock<broadcast::Sender<CardChange>> = OnceLock::new();
    CHANGES.get_or_init(|| broadcast::channel(256).0)
}

/// What a compare-and-set did: whether this caller changed the card, the card as it is now, and whether the waiting
/// counts moved (the card waited before).
pub struct Moved {
    pub ok: bool,
    pub card: Option<Value>,
    pub waiting_moved: bool,
}

/// JavaScript truthiness of a stored value: the pinned service tests `answer.withdrawn` that way, so a hand-written `true`
/// counts as a withdrawal just as the real object does.
pub(crate) fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

/// A card waits on the user while it is open and of a waiting kind.
pub fn is_waiting(card: &Value) -> bool {
    card["status"] == "open" && card["kind"].as_str().is_some_and(|k| WAITING_CARD_KINDS.contains(&k))
}

pub fn read(db: &Connection, id: &str) -> rusqlite::Result<Option<Value>> {
    db.query_row(&format!("{SELECT} WHERE c.id=?"), [id], render).optional()
}

/// Moves a card from `from` to `to`, storing `answer` (null clears it).
pub fn cas(db: &mut Connection, id: &str, from: &str, to: &str, answer: Option<&Value>, now: i64) -> rusqlite::Result<Moved> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let moved = cas_in(&tx, id, from, to, answer, now)?;
    tx.commit()?;
    Ok(moved)
}

pub(crate) fn cas_in(tx: &rusqlite::Transaction<'_>, id: &str, from: &str, to: &str, answer: Option<&Value>, now: i64) -> rusqlite::Result<Moved> {
    let Some(before) = read(&tx, id)? else { return Ok(Moved { ok: false, card: None, waiting_moved: false }) };
    let changed = tx.execute(
        "UPDATE assistant_cards SET status=?,answer_json=?,updated_at=? WHERE id=? AND status=?",
        params![to, answer.map(Value::to_string), now, id, from],
    )?;
    if changed == 0 {
        return Ok(Moved { ok: false, card: read(&tx, id)?, waiting_moved: false });
    }
    let after = read(&tx, id)?;
    Ok(Moved { ok: true, card: after, waiting_moved: is_waiting(&before) })
}

/// Puts a card this caller just answered back to open: what the answer had to do (forward the user's words) did not
/// happen, so the card still waits. Only from `answered`. An open card keeps a note only to say why it waits again.
pub fn reopen(db: &mut Connection, id: &str, note: Option<&str>, now: i64) -> rusqlite::Result<Moved> {
    let answer = note.map(|n| json!({"by":"ppm","channel":"ppm","at":now,"note":n}));
    let mut moved = cas(db, id, "answered", "open", answer.as_ref(), now)?;
    if let Some(card) = moved.card.as_ref().filter(|_| moved.ok) {
        moved.waiting_moved = is_waiting(card);
    }
    Ok(moved)
}

/// Brings back a card its author withdrew: only from `dismissed`, only when it was withdrawn rather than dismissed by the
/// user, and compare-and-set, so two presses bring it back once. The answer is cleared: nobody answered it.
pub fn restore(db: &mut Connection, id: &str, now: i64) -> rusqlite::Result<Moved> {
    let Some(before) = read(db, id)? else { return Ok(Moved { ok: false, card: None, waiting_moved: false }) };
    if before["status"] != "dismissed" || !truthy(&before["answer"]["withdrawn"]) {
        return Ok(Moved { ok: false, card: Some(before), waiting_moved: false });
    }
    let mut moved = cas(db, id, "dismissed", "open", None, now)?;
    if let Some(card) = moved.card.as_ref().filter(|_| moved.ok) {
        moved.waiting_moved = is_waiting(card);
    }
    Ok(moved)
}

/// Adds to the answer of a card still answered (how its words were delivered); false otherwise. Nobody is told: nothing
/// about whether the card waits changed.
pub fn amend_answer(db: &Connection, id: &str, patch: &Value, now: i64) -> rusqlite::Result<bool> {
    let stored: Option<Option<String>> = db.query_row("SELECT answer_json FROM assistant_cards WHERE id=? AND status='answered'", [id], |r| r.get(0)).optional()?;
    let Some(Some(text)) = stored else { return Ok(false) };
    let Some(mut answer) = serde_json::from_str::<Value>(&text).ok().filter(|a| a["by"].is_string()) else { return Ok(false) };
    if let (Some(into), Some(from)) = (answer.as_object_mut(), patch.as_object()) {
        into.extend(from.iter().map(|(k, v)| (k.clone(), v.clone())));
    }
    Ok(db.execute("UPDATE assistant_cards SET answer_json=?,updated_at=? WHERE id=? AND status='answered'", params![answer.to_string(), now, id])? > 0)
}

/// Tells every PPM screen about a card: `assistant:card` with the card as it is now, then `assistant:waiting_changed`
/// with the counts, and — when the waiting counts moved — the manager list again, whose rows carry each project's count.
/// The card listeners hear it as `change`.
pub async fn announce(s: &Server, card: &Value, waiting_moved: bool, change: &'static str) {
    announce_screens(s, card, waiting_moved).await;
    let _ = changes().send(CardChange { card: card.clone(), change });
}

/// Puts the manager's answer to a reply under a card that no longer waits — answered by that reply, or closed before it and
/// replied to anyway. A card with no answer (a done report) gets the follow-up alone: no answer is made up for it. False for
/// an open card or one that is gone.
pub fn set_follow_up(db: &Connection, id: &str, follow_up: &Value, now: i64) -> rusqlite::Result<bool> {
    Ok(db.execute(
        "UPDATE assistant_cards SET answer_json=json_set(COALESCE(answer_json,'{}'),'$.followUp',json(?)),updated_at=? WHERE id=? AND status!='open'",
        params![follow_up.to_string(), now, id],
    )? > 0)
}

/// What `announce` tells every PPM screen, without the card listeners: a follow-up changes nothing about whether the card
/// waits, and its Telegram copies were answered in place by the follow-up itself.
pub async fn announce_screens(s: &Server, card: &Value, waiting_moved: bool) {
    let counts = crate::api::db(s.clone(), {
        let s = s.clone();
        move |db| {
            let counts = waiting_counts(db)?;
            let managers = if waiting_moved { Some(managers::summaries(db, &s)?) } else { None };
            Ok((counts, managers))
        }
    })
    .await;
    let events = &s.events;
    let _ = events.send(json!({"type":"assistant:card","card":card}).to_string());
    if let Ok((counts, managers)) = counts {
        let _ = events.send(json!({"type":"assistant:waiting_changed","total":counts["total"],"byProject":counts["byProject"]}).to_string());
        if let Some(list) = managers {
            let _ = events.send(json!({"type":"assistant:managers_changed","managers":list}).to_string());
        }
    }
}

pub(crate) fn failure(e: rusqlite::Error) -> Failure {
    e.into()
}

#[cfg(test)]
pub(crate) fn memory_db() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("CREATE TABLE projects(name TEXT, path TEXT);").unwrap();
    db.execute_batch(include_str!("schema.sql")).unwrap();
    db
}
