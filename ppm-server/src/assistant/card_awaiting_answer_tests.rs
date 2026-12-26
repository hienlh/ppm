//! The "Answered, waiting for the manager" list: a card answered in words stays in it until a card answers the reply, the
//! user closes the reply, or the card is withdrawn; it never counts as waiting on the user.
use super::card_awaiting_answer::list_awaiting;
use super::card_store::memory_db;
use super::report_cleanup::list_waiting;
use rusqlite::{params, Connection};
use serde_json::{json, Value};

const MIN: i64 = 60_000;
const NOW: i64 = 100 * 24 * 60 * MIN;

fn card(db: &Connection, id: &str, status: &str, payload: Value, answer: Option<Value>, age: i64) {
    db.execute(
        "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,answer_json,outbound,wake,created_at,updated_at)
         VALUES(?1,'needs_decision','/p/ppm','mgr',?2,'',?3,?4,?5,'sent','none',?6,?6)",
        params![id, format!("Card {id}"), payload.to_string(), status, answer.map(|a| a.to_string()), NOW - age],
    )
    .unwrap();
}

fn reply(db: &Connection, id: &str, card: &str, words: &str, age: i64) {
    db.execute(
        "INSERT INTO assistant_card_replies(id,card_id,session_id,origin_json,reply,created_at,updated_at,due_at) VALUES(?1,?2,'mgr','{\"channel\":\"ppm\"}',?3,?4,?4,?4)",
        params![id, card, words, NOW - age],
    )
    .unwrap();
}

fn ids(cards: &[Value]) -> Vec<&str> {
    cards.iter().map(|c| c["id"].as_str().unwrap()).collect()
}

#[test]
fn a_card_answered_in_words_waits_here_until_a_card_answers_it_and_is_never_counted() {
    let db = memory_db();
    let answered = json!({"by": "user", "channel": "ppm", "at": NOW, "note": "You replied in PPM"});
    card(&db, "a", "answered", json!({}), Some(answered.clone()), 30 * MIN);
    reply(&db, "ra", "a", "Ủa đợt này ko có new feature gì à?", 20 * MIN);
    card(&db, "b", "answered", json!({}), Some(answered.clone()), 40 * MIN);
    reply(&db, "rb", "b", "And the date?", 25 * MIN);
    // Pressed answers owe nothing: an answered card with no reply is not listed.
    card(&db, "ok", "answered", json!({}), Some(json!({"by": "user", "ok": true})), 10 * MIN);
    // An open card with a reply is in the waiting list already, not here.
    card(&db, "open", "open", json!({}), None, 5 * MIN);
    reply(&db, "ro", "open", "?", 4 * MIN);

    let listed = list_awaiting(&db).unwrap();
    assert_eq!(ids(&listed), ["b", "a"], "the oldest reply first");
    assert_eq!(listed[1]["replyRequests"][0]["reply"], "Ủa đợt này ko có new feature gì à?", "what the user typed, with its time");
    assert_eq!(listed[1]["replyRequests"][0]["createdAt"], NOW - 20 * MIN);
    assert!(list_waiting(&db, NOW, false).unwrap().iter().all(|c| c["id"] != "a" && c["id"] != "b"), "not counted as waiting on the user");

    // The manager answers "a" with a new card: "a" leaves the list.
    card(&db, "answer", "open", json!({"replyTo": {"cardId": "a", "replyId": "ra", "title": "Card a"}}), None, 0);
    assert_eq!(ids(&list_awaiting(&db).unwrap()), ["b"]);
    // The user closes the reply on "b": nothing is owed any more.
    db.execute("UPDATE assistant_card_replies SET state='closed' WHERE id='rb'", []).unwrap();
    assert!(list_awaiting(&db).unwrap().is_empty());
}

#[test]
fn a_blocked_reply_stays_listed_and_a_withdrawn_card_or_a_filed_result_does_not() {
    let db = memory_db();
    let answered = json!({"by": "user", "channel": "ppm", "at": NOW});
    card(&db, "blocked", "answered", json!({}), Some(answered.clone()), 30 * MIN);
    reply(&db, "rx", "blocked", "go?", 20 * MIN);
    db.execute("UPDATE assistant_card_replies SET state='blocked' WHERE id='rx'", []).unwrap();
    card(&db, "gone", "dismissed", json!({}), Some(json!({"by": "manager", "withdrawn": {"reason": "replaced"}})), 30 * MIN);
    reply(&db, "rg", "gone", "why?", 20 * MIN);
    card(&db, "filed", "answered", json!({}), Some(answered), 30 * MIN);
    reply(&db, "rf", "filed", "and?", 20 * MIN);
    db.execute("UPDATE assistant_card_replies SET result_card='somecard' WHERE id='rf'", []).unwrap();
    let listed = list_awaiting(&db).unwrap();
    assert_eq!(ids(&listed), ["blocked"]);
    assert_eq!(listed[0]["replyRequests"][0]["state"], "blocked");
}
