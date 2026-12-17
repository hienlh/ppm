//! The daily "Lessons today" card (ppm/154 phase D3): with `daily_card` on (default), a lesson the reviewer proposes on
//! its own waits on one card per day instead of raising a card each, beside what PPM's auto-save kept today (each
//! with Undo) and the lessons nobody used for 30 days (offered for archive). No tokens.
//!
//! - **Save all** saves every lesson waiting there to the place the reviewer picked (a rules lesson as a held change
//!   with its own card, as one Save does). One that cannot be saved as it stands (its place is full, its skill
//!   changed) gets its own card to decide.
//! - **Review each** raises each waiting lesson's own card.
//! - The card is rebuilt whenever what it shows changes ([`refresh`]); yesterday's open card is closed and what it
//!   still held moves to today's. With nothing left to show it is closed ("All reviewed").
//! - "Learn from this turn" and Restore are a person asking, so they still raise their card at once.

use super::{cards, items, ledger, settings};
use crate::assistant::card_store;
use crate::{api, Server};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

/// Lessons listed on the card at most (all of them are saved by Save all; the rest are named by count).
const SHOWN: usize = 12;
const KIND_FILTER: &str = "kind='lesson' AND json_extract(payload_json,'$.daily.day') IS NOT NULL";

fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

/// The local day a card is for.
pub(crate) fn day() -> String {
    jiff::Zoned::now().date().to_string()
}

/// Lessons the reviewer proposed on its own that wait on the daily card: no card of their own, not saved to rules.
pub(crate) fn queued(db: &Connection) -> rusqlite::Result<Vec<Value>> {
    Ok(items::list(db, None, &["proposed", "blocked"], 500)?
        .into_iter()
        .filter(|i| i["cardId"].is_null() && i["baseRevision"].is_null())
        .collect())
}

/// What PPM's auto-save kept today and has not been undone.
fn auto_saved(db: &Connection, since: i64) -> rusqlite::Result<Vec<Value>> {
    Ok(ledger::list(db, None, Some(since), 200)?
        .into_iter()
        .filter(|e| e["by"] == "auto" && e["action"] == "saved" && e["undoneAt"].is_null())
        .collect())
}

fn start_of_today() -> i64 {
    jiff::Zoned::now().start_of_day().map(|z| z.timestamp().as_millisecond()).unwrap_or_else(|_| now_ms() - ledger::DAY_MS)
}

/// The card's content now: its payload, body and whether anything is left to show.
pub(crate) fn content(db: &Connection, day: &str) -> rusqlite::Result<(Value, String, bool)> {
    let waiting = queued(db)?;
    let auto = auto_saved(db, start_of_today())?;
    let unused = if settings::read(db).archive_offers { ledger::unused(db, now_ms())? } else { Vec::new() };
    let lesson = |i: &Value| {
        json!({
            "id": i["id"], "project": i["project"], "cue": i["cue"], "lesson": i["lesson"], "target": i["target"],
            "targets": cards::item_targets(db, i), "status": i["status"], "skill": i["skill"], "patchOld": i["patchOld"],
            "replacesLesson": i["replacesLesson"],
        })
    };
    let payload = json!({
        "daily": {
            "day": day,
            "waiting": waiting.iter().take(SHOWN).map(lesson).collect::<Vec<_>>(),
            "waitingCount": waiting.len(),
            "saveable": waiting.iter().filter(|i| i["status"] == "proposed").count(),
            "autoSaved": auto.iter().take(SHOWN).map(|e| json!({
                "ledgerId": e["id"], "itemId": e["itemId"], "project": e["project"], "place": e["place"],
                "lesson": ledger_text(e), "canUndo": e["canUndo"],
            })).collect::<Vec<_>>(),
            "unused": unused.iter().take(SHOWN).map(|i| json!({"id": i["id"], "project": i["project"], "lesson": i["lesson"], "target": i["target"], "skill": i["skill"]})).collect::<Vec<_>>(),
            "unusedCount": unused.len(),
        },
    });
    let mut lines = Vec::new();
    for i in waiting.iter().take(SHOWN) {
        let blocked = if i["status"] == "blocked" { " (blocked)" } else { "" };
        lines.push(format!("• [{}] {}{blocked}", i["project"].as_str().unwrap_or(""), i["lesson"].as_str().unwrap_or("")));
    }
    if waiting.len() > SHOWN {
        lines.push(format!("…and {} more", waiting.len() - SHOWN));
    }
    for e in auto.iter().take(SHOWN) {
        lines.push(format!("✓ PPM saved: {} (Undo in PPM)", ledger_text(e)));
    }
    if !unused.is_empty() {
        lines.push(format!("{} lesson{} nobody used for 30 days: archive them in PPM.", unused.len(), if unused.len() == 1 { "" } else { "s" }));
    }
    let any = !waiting.is_empty() || !auto.is_empty() || !unused.is_empty();
    Ok((payload, lines.join("\n"), any))
}

fn ledger_text(e: &Value) -> String {
    ["text", "line"].iter().find_map(|k| e["after"][*k].as_str()).unwrap_or("").to_owned()
}

fn title(payload: &Value) -> String {
    let n = payload["daily"]["waitingCount"].as_u64().unwrap_or(0);
    match n {
        0 => "Lessons today".into(),
        1 => "Lessons today: PPM suggested 1 lesson".into(),
        n => format!("Lessons today: PPM suggested {n} lessons"),
    }
}

/// The newest daily card still open, of any day: yesterday's is closed and carried over.
fn open_card(db: &Connection) -> rusqlite::Result<Option<(String, String)>> {
    db.query_row(
        &format!("SELECT id, json_extract(payload_json,'$.daily.day') FROM assistant_cards WHERE {KIND_FILTER} AND status='open' ORDER BY created_at DESC LIMIT 1"),
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
}

/// The card of `day` in any status (one a day: answered, it is opened again rather than a second one made).
fn card_of_day(db: &Connection, day: &str) -> rusqlite::Result<Option<(String, String)>> {
    db.query_row(
        &format!("SELECT id, status FROM assistant_cards WHERE {KIND_FILTER} AND json_extract(payload_json,'$.daily.day')=?1 ORDER BY created_at DESC LIMIT 1"),
        [day],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
}

/// How long until the next refresh given the seconds since local midnight (ppm/196): an hour, or until just after
/// midnight when that comes first, so yesterday's card closes ("Carried to today's card") as the day turns.
pub(crate) fn refresh_delay_ms(secs_into_day: i64) -> i64 {
    (24 * 3600 - secs_into_day + 30).min(3600) * 1000
}

/// Keeps the day's card current on its own clock (it used to ride on the effects job's loop): a minute after start,
/// then every [`refresh_delay_ms`].
pub(crate) fn start(s: Server) {
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
        loop {
            refresh(&s).await;
            let now = jiff::Zoned::now();
            let secs = i64::from(now.hour()) * 3600 + i64::from(now.minute()) * 60 + i64::from(now.second());
            tokio::time::sleep(std::time::Duration::from_millis(refresh_delay_ms(secs) as u64)).await;
        }
    });
}

/// Rebuilds the day's card from what waits now: created, changed, or closed when nothing is left. Off with
/// `daily_card` off, except that an open card is still closed or kept current so nothing waits unseen.
pub(crate) async fn refresh(s: &Server) {
    let today = day();
    let done = api::db(s.clone(), move |db| {
        // One writer at a time from the read to the write: refresh is called from several places at once, each on a
        // connection of its own, and two reads of "no card yet" must not make two cards.
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let on = settings::read(&tx).daily_card;
        let now = now_ms();
        let mut changed: Vec<(String, &'static str, bool)> = Vec::new();
        // Yesterday's card: closed, and what it still held is on today's.
        if let Some((id, _)) = open_card(&tx)?.filter(|(_, d)| *d != today) {
            let answer = json!({"by": "ppm", "channel": "ppm", "at": now, "note": "Carried to today's card"});
            if let card_store::Moved { ok: true, waiting_moved, .. } = card_store::cas_in(&tx, &id, "open", "answered", Some(&answer), now)? {
                changed.push((id, "changed", waiting_moved));
            }
        }
        let (payload, body, any) = content(&tx, &today)?;
        // What auto-save kept is shown with its Undo whatever the switch says (phase D4).
        let auto = payload["daily"]["autoSaved"].as_array().is_some_and(|a| !a.is_empty());
        let waits = payload["daily"]["waitingCount"].as_u64().unwrap_or(0) > 0;
        match (card_of_day(&tx, &today)?, any && (on || auto)) {
            (Some((id, status)), true) => {
                // Answered earlier today and something new since: the same card again, open while anything waits.
                let mut moved = false;
                if status != "open" && waits {
                    moved = card_store::cas_in(&tx, &id, &status, "open", None, now)?.ok;
                }
                tx.execute(
                    "UPDATE assistant_cards SET title=?2, body=?3, payload_json=?4, updated_at=?5 WHERE id=?1",
                    params![id, title(&payload), body, payload.to_string(), now],
                )?;
                // Nothing waits (only what auto-save kept): an open card is closed, as with nothing at all.
                if !waits && (status == "open" || moved) {
                    let answer = json!({"by": "ppm", "channel": "ppm", "at": now, "note": "All reviewed"});
                    moved = card_store::cas_in(&tx, &id, "open", "answered", Some(&answer), now)?.waiting_moved || moved;
                }
                changed.push((id, "changed", moved));
            }
            (Some((id, status)), false) => {
                if status == "open" {
                    let answer = json!({"by": "ppm", "channel": "ppm", "at": now, "note": "All reviewed"});
                    if let card_store::Moved { ok: true, waiting_moved, .. } = card_store::cas_in(&tx, &id, "open", "answered", Some(&answer), now)? {
                        changed.push((id, "changed", waiting_moved));
                    }
                }
            }
            (None, true) => {
                let id = card_store::insert(
                    &tx,
                    &card_store::NewCardRow {
                        kind: "lesson", project_key: None, session_id: None, title: &title(&payload), body: &body, payload: &payload,
                        wake: "none", at: now,
                    },
                )?;
                if !waits {
                    let answer = json!({"by": "ppm", "channel": "ppm", "at": now, "note": "All reviewed"});
                    card_store::cas_in(&tx, &id, "open", "answered", Some(&answer), now)?;
                }
                changed.push((id, "created", true));
            }
            (None, false) => {}
        }
        tx.commit()?;
        let mut out = Vec::new();
        for (id, change, moved) in changed {
            if let Some(card) = card_store::read(db, &id)? {
                out.push((card, change, moved));
            }
        }
        Ok(out)
    })
    .await;
    match done {
        Ok(list) => {
            for (card, change, moved) in list {
                let waiting = if change == "created" { card_store::is_waiting(&card) } else { moved };
                card_store::announce(s, &card, waiting, change).await;
            }
        }
        Err(e) => log_warn!("learn", "daily card not refreshed: {}", e.1),
    }
}

/// A lesson the reviewer proposed on its own: on the daily card with it on, else its own card as before.
pub(crate) async fn queue(s: &Server, item: &Value) {
    let on = api::db(s.clone(), |db| Ok(settings::read(db).daily_card)).await.unwrap_or(true);
    if on {
        refresh(s).await;
        super::announce(s, item["project"].as_str().unwrap_or(""));
    } else {
        cards::raise(s, item).await;
    }
}

/// Save all: every proposed lesson waiting on the card, to the place the reviewer picked. Answers what to say.
pub(crate) async fn save_all(s: &Server, channel: &str) -> Result<String, api::Failure> {
    let waiting = api::db(s.clone(), |db| Ok(queued(db)?)).await?;
    let (mut saved, mut held, mut asked) = (0, 0, 0);
    for it in waiting.iter().filter(|i| i["status"] == "proposed") {
        let id = it["id"].as_str().unwrap_or("");
        let target = it["target"].as_str().unwrap_or("memory");
        match super::adopt::save(s, id, target, None, channel).await {
            Ok(done) if done["status"] == "adopted" => saved += 1,
            Ok(_) => held += 1,
            Err(e) => {
                log_info!("learn", "save all: {id} needs a person's choice: {}", e.1);
                // Its own card, so the person picks what Save all could not.
                if let Ok(Some(fresh)) = api::db(s.clone(), {
                    let id = id.to_owned();
                    move |db| Ok(items::get(db, &id)?)
                })
                .await
                {
                    cards::raise(s, &fresh).await;
                }
                asked += 1;
            }
        }
    }
    refresh(s).await;
    for p in waiting.iter().filter_map(|i| i["project"].as_str()).collect::<std::collections::BTreeSet<_>>() {
        super::announce(s, p);
    }
    let mut said = vec![format!("Saved {saved}.")];
    if held > 0 {
        said.push(format!("{held} wait{} for the rules change to be approved.", if held == 1 { "s" } else { "" }));
    }
    if asked > 0 {
        said.push(format!("{asked} need{} your choice: see {} card.", if asked == 1 { "s" } else { "" }, if asked == 1 { "its" } else { "their" }));
    }
    Ok(said.join(" "))
}

/// Review each: every lesson waiting on the card gets its own card.
pub(crate) async fn review_each(s: &Server) -> Result<String, api::Failure> {
    let waiting = api::db(s.clone(), |db| Ok(queued(db)?)).await?;
    for it in &waiting {
        cards::raise(s, it).await;
    }
    refresh(s).await;
    Ok(match waiting.len() {
        0 => "Nothing waits.".into(),
        1 => "1 card raised.".into(),
        n => format!("{n} cards raised."),
    })
}

/// The line under a chat (phase D3): how many lessons PPM suggested from it that wait, and what it saved on its own
/// from it today, each with Undo. No tokens.
pub(crate) fn for_session(db: &Connection, ids: &[&str]) -> rusqlite::Result<Value> {
    let mut suggested = Vec::new();
    for it in items::list(db, None, &["proposed", "blocked"], 500)? {
        if ids.iter().any(|id| it["sourceSession"] == *id) && !(it["status"] == "proposed" && it["baseRevision"].is_string()) {
            suggested.push(it["id"].clone());
        }
    }
    let mut learned = Vec::new();
    for e in auto_saved(db, now_ms() - ledger::DAY_MS)? {
        let it = items::get(db, e["itemId"].as_str().unwrap_or(""))?;
        if it.is_some_and(|i| ids.iter().any(|id| i["sourceSession"] == *id) && i["status"] == "adopted") {
            learned.push(json!({"ledgerId": e["id"], "itemId": e["itemId"], "lesson": ledger_text(&e), "place": e["place"], "canUndo": e["canUndo"]}));
        }
    }
    Ok(json!({"suggested": suggested.len(), "items": suggested, "learned": learned}))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ppm/196 (b): the card changes day on its own clock, not on whatever the effects job happens to do.
    #[test]
    fn the_card_is_refreshed_every_hour_and_just_after_midnight() {
        let h = 3600;
        assert_eq!(refresh_delay_ms(12 * h), 3_600_000, "an ordinary time of day: an hour");
        assert_eq!(refresh_delay_ms(10), 3_600_000, "just after midnight: the next hour");
        assert_eq!(refresh_delay_ms(23 * h + 59 * 60), 90_000, "a minute before midnight: 30 s after it");
        assert_eq!(refresh_delay_ms(23 * h + 30 * 60), 1_830_000, "half an hour before: 30 s after midnight");
        assert_eq!(refresh_delay_ms(24 * h), 30_000, "at the stroke");
    }

    fn proposed(db: &Connection, cue: &str, session: &str) -> String {
        let lesson = super::super::reflect::Lesson {
            cue: cue.into(), lesson: format!("Lesson for {cue}."), evidence: "e".into(), confidence: "high".into(), target: super::super::reflect::Target::Memory,
        };
        items::insert(db, &items::NewItem {
            project: "alpha", scope_kind: "project", scope_id: "alpha", lesson: &lesson, status: "proposed", lint: &[],
            source_session: session, source_turns: &[], cost_usd: None, now: 1,
        })
        .unwrap()
    }

    fn daily_cards(db: &Connection) -> Vec<(String, String, Value)> {
        db.prepare(&format!("SELECT id, status, payload_json FROM assistant_cards WHERE {KIND_FILTER} ORDER BY created_at"))
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, serde_json::from_str(&r.get::<_, String>(2)?).unwrap())))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    fn seed() -> (tempfile::TempDir, Server, crate::storage::Db) {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        let db = crate::storage::open(tmp.path()).unwrap();
        let project = tmp.path().join("alpha");
        std::fs::create_dir_all(&project).unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('alpha',?1,0)", [project.to_string_lossy()]).unwrap();
        (tmp, s, db)
    }

    /// One card a day collects the lessons the reviewer proposed on its own; Save all keeps them, and the card closes
    /// once nothing is left on it.
    #[tokio::test]
    async fn one_card_a_day_and_save_all_keeps_what_waits() {
        let (_tmp, s, db) = seed();
        let a = proposed(&db, "running cargo", "chat-1");
        queue(&s, &items::get(&db, &a).unwrap().unwrap()).await;
        let b = proposed(&db, "pushing a branch", "chat-2");
        queue(&s, &items::get(&db, &b).unwrap().unwrap()).await;
        let list = daily_cards(&db);
        assert_eq!(list.len(), 1, "one card for the day, updated");
        assert_eq!(list[0].2["daily"]["waitingCount"], 2);
        assert!(items::get(&db, &a).unwrap().unwrap()["cardId"].is_null(), "no card of its own");
        assert_eq!(for_session(&db, &["chat-1"]).unwrap()["suggested"], 1, "the line under chat-1");

        let said = save_all(&s, "ppm").await.unwrap();
        assert_eq!(said, "Saved 2.");
        for id in [&a, &b] {
            assert_eq!(items::get(&db, id).unwrap().unwrap()["status"], "adopted");
        }
        let list = daily_cards(&db);
        assert_eq!((list[0].1.as_str(), list.len()), ("answered", 1), "nothing left: closed");
        assert_eq!(for_session(&db, &["chat-1"]).unwrap()["suggested"], 0);
    }

    #[tokio::test]
    async fn review_each_raises_their_own_cards_and_off_means_a_card_each() {
        let (_tmp, s, db) = seed();
        let a = proposed(&db, "running cargo", "chat-1");
        queue(&s, &items::get(&db, &a).unwrap().unwrap()).await;
        assert_eq!(review_each(&s).await.unwrap(), "1 card raised.");
        assert!(items::get(&db, &a).unwrap().unwrap()["cardId"].is_string());
        assert_eq!(daily_cards(&db)[0].1, "answered", "nothing waits on it any more");

        crate::basic::settings_store::put(&db, "learn", &json!({"daily_card": false})).unwrap();
        let b = proposed(&db, "pushing a branch", "chat-2");
        queue(&s, &items::get(&db, &b).unwrap().unwrap()).await;
        assert!(items::get(&db, &b).unwrap().unwrap()["cardId"].is_string(), "off: its own card at once");
        assert_eq!(daily_cards(&db).len(), 1, "no new daily card");
    }

    #[tokio::test]
    async fn yesterdays_card_hands_over_to_todays() {
        let (_tmp, s, db) = seed();
        let a = proposed(&db, "running cargo", "chat-1");
        queue(&s, &items::get(&db, &a).unwrap().unwrap()).await;
        db.execute(&format!("UPDATE assistant_cards SET payload_json=json_set(payload_json,'$.daily.day','2000-01-01') WHERE {KIND_FILTER}"), []).unwrap();
        refresh(&s).await;
        let list = daily_cards(&db);
        assert_eq!(list.len(), 2);
        assert_eq!((list[0].1.as_str(), list[1].1.as_str()), ("answered", "open"));
        assert_eq!(list[1].2["daily"]["day"], day());
        assert_eq!(list[1].2["daily"]["waiting"][0]["id"], a.as_str());
    }

    /// Refresh runs from several places at once, each on its own connection: still one card for the day.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn refreshes_at_once_make_one_card() {
        let (_tmp, s, db) = seed();
        proposed(&db, "running cargo", "chat-1");
        let runs: Vec<_> = (0..8).map(|_| tokio::spawn({ let s = s.clone(); async move { refresh(&s).await } })).collect();
        for r in runs {
            r.await.unwrap();
        }
        let list = daily_cards(&db);
        assert_eq!(list.len(), 1, "{list:?}");
        assert_eq!(list[0].1, "open");
    }

    /// A person answered today's card, then the reviewer proposed another lesson: the same card opens again.
    #[tokio::test]
    async fn an_answered_card_opens_again_for_a_new_lesson() {
        let (_tmp, s, mut db) = seed();
        let a = proposed(&db, "running cargo", "chat-1");
        queue(&s, &items::get(&db, &a).unwrap().unwrap()).await;
        let first = daily_cards(&db)[0].0.clone();
        let answer = json!({"by": "person", "channel": "ppm", "at": 1});
        assert!(card_store::cas(&mut db, &first, "open", "answered", Some(&answer), 2).unwrap().ok);
        let b = proposed(&db, "pushing a branch", "chat-2");
        queue(&s, &items::get(&db, &b).unwrap().unwrap()).await;
        let list = daily_cards(&db);
        assert_eq!(list.len(), 1, "no second card for the day: {list:?}");
        assert_eq!((list[0].0.as_str(), list[0].1.as_str()), (first.as_str(), "open"));
        assert_eq!(list[0].2["daily"]["waitingCount"], 2);
    }
}
