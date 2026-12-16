//! Durable result delivery. A claimed Telegram send is never replayed after an uncertain crash.
use super::{
    card_followup::{CardFollowupDelivery, CardFollowupSink, SINK},
    card_followup_tracker::{FollowupResult, NewCard, Origin},
    card_reply_requests as store, card_store,
};
use crate::Server;
use rusqlite::{params, Connection};
use serde_json::json;

pub fn claim(db: &Connection, event: &str, chat: &str) -> rusqlite::Result<bool> {
    db.execute(
        "INSERT OR IGNORE INTO assistant_reply_deliveries(event_id,chat_id) VALUES(?,?)",
        params![event, chat],
    )
    .map(|n| n == 1)
}
/// Recheck immediately before sending, including after queue delays or retries.
pub fn current(db: &Connection, event: &str) -> rusqlite::Result<bool> {
    db.query_row("SELECT EXISTS(SELECT 1 FROM assistant_reply_outbox o JOIN assistant_card_replies r ON r.id=o.reply_id WHERE o.id=? AND r.state!='closed' AND r.revision=o.revision AND (o.kind!='overdue' OR (r.state!='result' AND NOT EXISTS(SELECT 1 FROM assistant_cards c WHERE c.id=r.card_id AND c.status='dismissed' AND json_extract(c.answer_json,'$.withdrawn') IS NOT NULL))))",[event],|r|r.get(0))
}
pub fn finish(s: &Server, event: &str, chat: &str, message: Option<i64>) {
    if let Ok(db) = crate::storage::open_known(&s.home, Some(s.db_id)) {
        let _ = db.execute(
            "UPDATE assistant_reply_deliveries SET state=?3,message_id=?4 WHERE event_id=?1 AND chat_id=?2",
            params![event, chat, if message.is_some() { "sent" } else { "uncertain" }, message],
        );
    }
}
/// Notifications older than a day expire even while the bridge is disabled. Card results remain durable.
pub fn expire(db: &Connection, now: i64) -> rusqlite::Result<usize> {
    db.execute(
        "UPDATE assistant_reply_outbox SET dispatched=1 WHERE dispatched=0 AND created_at<=?",
        [now.saturating_sub(24 * 60 * 60_000)],
    )
}
pub async fn tick(s: &Server) {
    let now = jiff::Timestamp::now().as_millisecond();
    let _ = crate::api::db(s.clone(), move |db| Ok(expire(db, now)?)).await;
    let Some(sink) = SINK.lock().unwrap().clone() else { return };
    tick_with_sink(s, sink.as_ref(), now).await;
}
pub(crate) async fn tick_with_sink(s: &Server, sink: &dyn CardFollowupSink, now: i64) {
    let events = crate::api::db(s.clone(), move |db| {
        let mut query = db.prepare(
            "SELECT o.id,o.reply_id,r.card_id,o.kind,o.revision FROM assistant_reply_outbox o
            JOIN assistant_card_replies r ON r.id=o.reply_id WHERE o.dispatched=0 AND o.next_attempt_at<=? ORDER BY o.next_attempt_at,o.created_at LIMIT 50",
        )?;
        let rows = query
            .query_map([now], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
    .await
    .unwrap_or_default();
    for (event, reply, card_id, kind, revision) in events {
        let (rid, cid) = (reply.clone(), card_id.clone());
        let result_event = kind == "result";
        let Ok((Some(request), Some(card), new_cards)) = crate::api::db(s.clone(), move |db| {
            let request = store::get(db, &cid, &rid)?;
            let linked = request.as_ref().filter(|_| result_event).and_then(|r| r["resultCard"].as_str());
            let new_cards = match linked {
                Some(id) => card_store::read(db, id)?
                    .filter(|card| {
                        card["createdAt"].as_i64().unwrap_or(i64::MIN)
                            >= request.as_ref().and_then(|r| r["createdAt"].as_i64()).unwrap_or(i64::MAX)
                    })
                    .map(|card| NewCard {
                        id: id.to_owned(),
                        title: card["title"].as_str().unwrap_or_default().to_owned(),
                    })
                    .into_iter()
                    .collect(),
                None => Vec::new(),
            };
            Ok((request, card_store::read(db, &cid)?, new_cards))
        })
        .await
        else {
            continue;
        };
        // A newer result supersedes an unsent notice; closing never resurrects reminders.
        let stale = request["state"] == "closed"
            || request["revision"].as_i64() != Some(revision)
            || (kind == "overdue" && (request["state"] == "result" || (card["status"] == "dismissed" && card_store::truthy(&card["answer"]["withdrawn"]))));
        let sent = if stale {
            true
        } else {
            let text = if kind == "overdue" {
                "Your request is still waiting for the manager's result. PPM has stopped automatic reminders; you can retry or close it on the card.".to_owned()
            } else {
                request["result"].as_str().unwrap_or_default().to_owned()
            };
            let result = FollowupResult {
                card_id: card_id.clone(),
                client_message_id: Some(reply),
                origin: Origin::from_value(&request["origin"]).unwrap_or(Origin::Ppm),
                session_id: request["sessionId"].as_str().unwrap_or_default().to_owned(),
                text: text.clone(),
                stopped: request["outcome"] == "stopped",
                error: None,
                overflow: false,
                new_cards,
                replied_at: request["createdAt"].as_i64().unwrap_or(0),
                reply: None,
            };
            sink.send_durable(
                s,
                &event,
                CardFollowupDelivery {
                    result,
                    card,
                    stored: json!({"text":text,"reply":request["reply"]}),
                },
            )
        };
        if sent {
            let _ = crate::api::db(s.clone(), move |db| {
                db.execute("UPDATE assistant_reply_outbox SET dispatched=1 WHERE id=?", [event])?;
                Ok(())
            })
            .await;
        } else {
            // Quiet hours or no authorized destination: retain the event without starving later events.
            let _ = crate::api::db(s.clone(), move |db| {
                db.execute(
                    "UPDATE assistant_reply_outbox SET next_attempt_at=?2 WHERE id=?1",
                    params![event, now + 60_000],
                )?;
                Ok(())
            })
            .await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn old_events_expire_even_without_a_bridge_and_never_reappear() {
        let temp = tempfile::tempdir().unwrap();
        let s = crate::test_server(temp.path());
        let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
        db.execute("INSERT INTO assistant_cards(id,kind,title,body,payload_json,status,created_at,updated_at) VALUES('c','done','Done','','{}','answered',0,0)",[]).unwrap();
        store::create(&db, "c", "r", "manager", &json!({}), "Check", 0).unwrap();
        store::enqueue(&db, "r", "result", 1, 0).unwrap();
        assert_eq!(expire(&db, 86_399_999).unwrap(), 0);
        // tick expires before asking for the bridge, including while no sink exists.
        tick(&s).await;
        assert_eq!(
            db.query_row("SELECT dispatched FROM assistant_reply_outbox", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
        drop(db);
        let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
        assert_eq!(expire(&db, i64::MAX / 2).unwrap(), 0);
        assert_eq!(store::get(&db, "c", "r").unwrap().unwrap()["state"], "pending");
    }
    #[test]
    fn two_pumps_and_restart_cannot_claim_the_same_destination_twice() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("outbox.db");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(include_str!("schema.sql")).unwrap();
        db.execute("INSERT INTO assistant_cards(id,kind,title,body,payload_json,status,created_at,updated_at) VALUES('c','needs_decision','Review','','{}','answered',0,0)",[]).unwrap();
        db.execute("INSERT INTO assistant_card_replies(id,card_id,session_id,origin_json,reply,created_at,updated_at,due_at) VALUES('r','c','m','{}','x',0,0,0)",[]).unwrap();
        store::enqueue(&db, "r", "result", 1, 0).unwrap();
        assert!(claim(&db, "r:result:1", "phone").unwrap());
        assert!(!claim(&db, "r:result:1", "phone").unwrap());
        assert!(claim(&db, "r:result:1", "second-phone").unwrap());
        drop(db);
        let db = Connection::open(path).unwrap();
        assert!(!claim(&db, "r:result:1", "phone").unwrap());
    }
}
