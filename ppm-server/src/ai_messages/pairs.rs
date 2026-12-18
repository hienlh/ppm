//! The loop guard between two AI chats: every AI message between a pair (a manager and another project's manager, or a
//! manager and the Assistant) counts, and a message the user writes in either chat sets the count back to 0. At
//! [`PAIR_CAP`] the pair is paused: later messages between them are refused and the user gets one card. Only the user
//! reopens it, by writing in either chat (the same rule as the Assistant's own send pause); no AI call can.
use crate::{api, assistant::card_store, Server};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::json;

/// Consecutive messages a pair may exchange with no message from the user in between.
pub(crate) const PAIR_CAP: i64 = 8;
/// How the Assistant stands in a pair: its session ids change, its place does not.
pub(crate) const ASSISTANT: &str = "assistant";

pub(crate) const PAUSED_REFUSAL: &str = "Refused: you and that chat have sent each other 8 messages in a row with no word from the user, so PPM paused you two. Only the user can reopen it, by writing in either chat. Tell the user what you need in your answer.";

pub(crate) fn key(a: &str, b: &str) -> String {
    if a < b { format!("{a}|{b}") } else { format!("{b}|{a}") }
}

pub(crate) fn is_paused(db: &Connection, a: &str, b: &str) -> rusqlite::Result<bool> {
    let closed: Option<Option<i64>> = db
        .query_row("SELECT closed_at FROM ai_message_pairs WHERE pair_key=?1", [key(a, b)], |r| r.get(0))
        .optional()?;
    Ok(closed.flatten().is_some())
}

/// Counts one message delivered between `a` and `b`. `true` when it reached the cap and the pair is now paused.
pub(crate) fn count(db: &Connection, a: &str, b: &str, now: i64) -> rusqlite::Result<bool> {
    let k = key(a, b);
    db.execute(
        "INSERT INTO ai_message_pairs(pair_key,a,b,consecutive,last_at) VALUES(?1,?2,?3,1,?4)
         ON CONFLICT(pair_key) DO UPDATE SET consecutive=consecutive+1, last_at=excluded.last_at",
        params![k, a.min(b), a.max(b), now],
    )?;
    let n: i64 = db.query_row("SELECT consecutive FROM ai_message_pairs WHERE pair_key=?1", [&k], |r| r.get(0))?;
    if n >= PAIR_CAP {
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
        db.execute("UPDATE ai_message_pairs SET consecutive=0, closed_at=NULL, card_id=NULL WHERE (a=?1 OR b=?1) AND (consecutive>0 OR closed_at IS NOT NULL)", [id])?;
    }
    Ok(cards)
}

/// The chat socket's hook: the user wrote in a chat (`ids`; the Assistant's chats stand as [`ASSISTANT`]). Off the
/// caller's thread; a pause card it lifts is resolved and announced.
pub(crate) fn on_user_wrote(s: &Server, ids: Vec<String>) {
    let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
    let s = s.clone();
    rt.spawn(async move {
        let now = crate::assistant::startup::now_ms();
        let answer = json!({"by":"user","channel":"ppm","at":now,"note":"Reopened when you wrote"});
        let moved = api::db(s.clone(), move |db| {
            let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
            let mut out = Vec::new();
            for card in user_wrote(db, &refs)? {
                let m = card_store::cas(db, &card, "open", "resolved", Some(&answer), now)?;
                if let (true, Some(c)) = (m.ok, m.card) {
                    out.push((c, m.waiting_moved));
                }
            }
            Ok(out)
        })
        .await;
        for (card, waiting_moved) in moved.unwrap_or_default() {
            card_store::announce(&s, &card, waiting_moved, "changed").await;
        }
    });
}

/// Files the one card that tells the user a pair was paused (kind `budget`, which waits on the user like the
/// Assistant's own pause, with `payload.aiPair`), and remembers it on the pair so writing reopens it.
pub(crate) async fn file_pause_card(s: &Server, a: (&str, &str), b: (&str, &str)) {
    let (k, a_title, b_title) = (key(a.0, b.0), a.1.to_owned(), b.1.to_owned());
    let (a_id, b_id) = (a.0.to_owned(), b.0.to_owned());
    let now = crate::assistant::startup::now_ms();
    let created = api::db(s.clone(), move |db| {
        let id = uuid::Uuid::new_v4().to_string();
        let title: String = crate::schedules::neutralize_ppm_tags(&format!("{a_title} and {b_title} paused talking")).chars().take(120).collect();
        let body = format!(
            "They sent each other {PAIR_CAP} messages in a row without a word from you, so PPM paused them. To let them go on, write a message in either chat. Nothing else reopens it."
        );
        let payload = json!({"aiPair": {"key": k, "a": a_id, "b": b_id,
            "aTitle": crate::schedules::neutralize_ppm_tags(&a_title), "bTitle": crate::schedules::neutralize_ppm_tags(&b_title)}});
        db.execute(
            "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,outbound,created_at,updated_at)
             VALUES(?1,'budget',NULL,NULL,?2,?3,?4,'open','pending',?5,?5)",
            params![id, title, body, payload.to_string(), now],
        )?;
        db.execute("UPDATE ai_message_pairs SET card_id=?2 WHERE pair_key=?1", params![k, id])?;
        Ok(card_store::read(db, &id)?)
    })
    .await;
    if let Ok(Some(card)) = created {
        card_store::announce(s, &card, true, "created").await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(include_str!("../assistant/schema.sql")).unwrap();
        db
    }

    #[test]
    fn the_cap_pauses_and_only_a_user_message_reopens() {
        let db = db();
        for i in 1..PAIR_CAP {
            assert!(!count(&db, "m1", "m2", i).unwrap(), "message {i} is under the cap");
        }
        assert!(!is_paused(&db, "m2", "m1").unwrap());
        assert!(count(&db, "m2", "m1", 99).unwrap(), "the 8th message pauses the pair");
        assert!(is_paused(&db, "m1", "m2").unwrap());
        assert!(!count(&db, "m1", "m2", 100).unwrap(), "already paused: no second card");
        db.execute("UPDATE ai_message_pairs SET card_id='c1'", []).unwrap();
        assert!(!is_paused(&db, "m1", ASSISTANT).unwrap(), "another pair is not paused");
        assert_eq!(user_wrote(&db, &["m2"]).unwrap(), vec!["c1".to_owned()]);
        assert!(!is_paused(&db, "m1", "m2").unwrap());
        assert!(!count(&db, "m1", "m2", 101).unwrap(), "counting starts again from 0");
    }

    #[test]
    fn a_user_message_resets_the_count_of_every_pair_of_that_chat() {
        let db = db();
        for i in 0..PAIR_CAP - 1 {
            count(&db, "m1", ASSISTANT, i).unwrap();
            count(&db, "m1", "m3", i).unwrap();
        }
        user_wrote(&db, &["m1"]).unwrap();
        assert!(!count(&db, "m1", ASSISTANT, 50).unwrap());
        assert!(!count(&db, "m3", "m1", 50).unwrap());
    }
}
