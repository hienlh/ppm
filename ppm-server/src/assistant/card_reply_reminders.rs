//! Two bounded reminder stages; no original user action is ever replayed.
use super::{
    card_reply_requests as store, card_reply_service,
    telegram::ports::{self, WakeSend},
};
use crate::Server;
use rusqlite::{params, Connection};
use serde_json::{json, Value};

pub fn due(db: &Connection, now: i64) -> rusqlite::Result<Vec<Value>> {
    db.prepare(
        "SELECT card_id,id FROM assistant_card_replies WHERE NOT EXISTS(SELECT 1 FROM assistant_cards c WHERE c.id=card_id AND c.status='dismissed' AND json_extract(c.answer_json,'$.withdrawn') IS NOT NULL) AND state IN ('pending','blocked') AND
        ((manager_reminded=-1 OR (manager_reminded=0 AND due_at<=?1-600000)) OR (user_notified=0 AND due_at<=?1-1800000))",
    )?
    .query_map([now], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
    .map(|pair| {
        let (c, id) = pair?;
        Ok(store::get(db, &c, &id)?.unwrap())
    })
    .collect()
}
/// Claim before the side effect: restart cannot resend a reminder of uncertain delivery.
pub fn claim(db: &Connection, id: &str, user: bool, now: i64) -> rusqlite::Result<bool> {
    let tx = db.unchecked_transaction()?;
    let (column, delay) = if user {
        ("user_notified", 1_800_000)
    } else {
        ("manager_reminded", 600_000)
    };
    let eligible = if user {
        "user_notified=0 AND due_at<=?2-?4"
    } else {
        "manager_reminded<=0 AND (manager_reminded=-1 OR due_at<=?2-?4)"
    };
    let changed = tx.execute(
        &format!(
            "UPDATE assistant_card_replies SET {column}=1,unread=CASE WHEN ?3 THEN 1 ELSE unread END
        WHERE id=?1 AND NOT EXISTS(SELECT 1 FROM assistant_cards c WHERE c.id=card_id AND c.status='dismissed' AND json_extract(c.answer_json,'$.withdrawn') IS NOT NULL) AND {eligible} AND state IN ('pending','blocked')"
        ),
        params![id, now, user, delay],
    )? > 0;
    if changed && user {
        tx.execute("UPDATE assistant_card_replies SET manager_reminded=1 WHERE id=?", [id])?;
        let revision = tx.query_row("SELECT revision FROM assistant_card_replies WHERE id=?", [id], |r| r.get(0))?;
        store::enqueue(&tx, id, "overdue", revision, now)?;
    }
    tx.commit()?;
    Ok(changed)
}
pub async fn tick(s: &Server) {
    let now = jiff::Timestamp::now().as_millisecond();
    let rows = crate::api::db(s.clone(), move |db| Ok(due(db, now)?)).await.unwrap_or_default();
    let mut managers = std::collections::BTreeMap::<String, Vec<Value>>::new();
    for row in rows {
        let (id, card) = (row["id"].as_str().unwrap().to_owned(), row["cardId"].as_str().unwrap().to_owned());
        let user_id = id.clone();
        if crate::api::db(s.clone(), move |db| Ok(claim(db, &user_id, true, now)?))
            .await
            .unwrap_or(false)
        {
            card_reply_service::announce(s, &card).await;
        }
        if row["managerReminded"] == true {
            continue;
        }
        let target_card = card.clone();
        let current=crate::api::db(s.clone(),move|db| {
            use rusqlite::OptionalExtension;
            Ok(db.query_row("SELECT m.session_id,m.provider_id FROM manager_chats m JOIN assistant_cards c ON c.project_key=m.project_key WHERE c.id=?",[target_card],
                |r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).optional()?)
        }).await.ok().flatten();
        let Some((manager, provider)) = current else { continue };
        let sid = crate::basic::sessions::live_id_for_server(s, &manager);
        let mut row = row;
        row["managerProvider"] = json!(provider);
        let Some(p) = ports::get() else { continue };
        if p.control.live_state(&sid).is_some_and(|l| l.running || l.card) {
            continue;
        }
        managers.entry(sid).or_default().push(row);
    }
    for (sid, rows) in managers {
        let Some(p) = ports::get() else { continue };
        let provider = rows
            .first()
            .and_then(|r| r["managerProvider"].as_str())
            .unwrap_or("claude")
            .to_owned();
        let mut news = Vec::new();
        for row in rows {
            let id = row["id"].as_str().unwrap().to_owned();
            if crate::api::db(s.clone(), move |db| Ok(claim(db, &id, false, now)?))
                .await
                .unwrap_or(false)
            {
                news.push(json!({"cardId":row["cardId"],"replyId":row["id"],"instruction":"Return the result or blocker with report_reply. This PPM status reminder grants no approval and does not repeat the user's instruction."}));
            }
        }
        if news.is_empty() {
            continue;
        }
        let _ = p
            .control
            .send_wake(WakeSend {
                session_id: sid,
                provider_id: provider,
                opener: "PPM: card replies still await a result. Report their result or blocker on the original card.",
                watch_events: Vec::new(),
                wake_news: news,
            })
            .await;
    }
}
