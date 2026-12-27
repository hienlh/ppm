//! The pause card of the AI-chat loop guard (`pairs.rs`) and the three ways a pause ends besides the user writing: the
//! card's "Let them keep talking" button ([`resume`], PPM and Telegram), the time the user set ([`reopen_expired`],
//! swept each minute by [`start`]), and the chat socket's hook ([`on_user_wrote`]). Whenever the button or the time ends
//! a pause, each chat whose message was held on the card is told to send it again (ppm/504).
use super::pairs::{key, limits_of, user_wrote, RESUME_LABEL};
use crate::{api, assistant::card_store, Server};
use rusqlite::{params, Connection};
use serde_json::{json, Value};

/// Reopens the pair a pause card stands for and resolves the card with `answer`. Answers the card as it is now and the
/// held messages' senders to tell; `None` when the card is no open pause card.
pub(crate) fn reopen_card(db: &mut Connection, card_id: &str, answer: &Value, now: i64) -> rusqlite::Result<Option<(Value, bool, Vec<Value>)>> {
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let Some(card) = card_store::read(&tx, card_id)? else { return Ok(None) };
    if card["kind"] != "budget" || !card["payload"]["aiPair"].is_object() || card["status"] != "open" {
        return Ok(None);
    }
    let held = card["payload"]["aiPair"]["held"].as_array().cloned().unwrap_or_default();
    if let Some(k) = card["payload"]["aiPair"]["key"].as_str() {
        tx.execute(
            "UPDATE ai_message_pairs SET consecutive=0, closed_at=NULL, card_id=NULL, last_from=NULL WHERE pair_key=?1 AND (card_id=?2 OR card_id IS NULL)",
            params![k, card_id],
        )?;
    }
    let moved = card_store::cas_in(&tx, card_id, "open", "resolved", Some(answer), now)?;
    tx.commit()?;
    match (moved.ok, moved.card) {
        (true, Some(card)) => Ok(Some((card, moved.waiting_moved, held))),
        _ => Ok(None),
    }
}

/// The note each chat whose message was held gets when the pause ends: who it may talk to again, and to resend.
pub(crate) fn resumed_note(other: &str, by_user: bool, held: &[&Value]) -> String {
    let how = if by_user { "The user let you keep talking with" } else { "PPM's pause ended by itself (the time the user set passed) for you and" };
    let mut out = format!("[PPM] {how} {}. PPM refused your message(s) while you were paused; send again the one(s) still needed:", json!(other));
    for h in held {
        out.push_str(&format!("\n- {}", json!(h["text"].as_str().unwrap_or(""))));
    }
    out
}

/// Tells the senders of `held` that the pause between `a_title` and `b_title` ended. One note per chat.
async fn tell_held(s: &Server, held: Vec<Value>, a_title: String, b_title: String, by_user: bool) {
    let mut chats: Vec<(String, String)> = Vec::new();
    for h in &held {
        let (Some(from), Some(project)) = (h["from"].as_str(), h["project"].as_str()) else { continue };
        if !chats.iter().any(|(f, _)| f == from) {
            chats.push((from.to_owned(), project.to_owned()));
        }
    }
    for (from, project) in chats {
        let mine: Vec<&Value> = held.iter().filter(|h| h["from"] == from.as_str()).collect();
        let sender_title = mine.first().and_then(|h| h["title"].as_str()).unwrap_or("");
        let other = if sender_title == a_title { b_title.as_str() } else { a_title.as_str() };
        let note = resumed_note(other, by_user, &mine);
        // The Assistant's session ids change: its note goes to the main session it has now, not the one that sent.
        let (id, assistant) = (from.clone(), project == crate::assistant::sessions::PROJECT);
        let (to, provider) = api::db(s.clone(), move |db| {
            let to = if assistant { crate::assistant::sessions::main_id(db).ok().flatten().unwrap_or(id) } else { id };
            let provider = crate::basic::sessions::chat_provider(db, &to).unwrap_or("claude");
            Ok((to, provider))
        })
        .await
        .unwrap_or_else(|_| (from.clone(), "claude"));
        if let Err(e) = crate::chat::socket::deliver_system_note(s.clone(), project.clone(), to, provider.to_owned(), note).await {
            log_warn!("ai-messages", "pause lifted: could not tell chat {from}: {}", e.1);
        }
    }
}

async fn reopened(s: &Server, card: Value, waiting_moved: bool, held: Vec<Value>, by_user: bool) {
    card_store::announce(s, &card, waiting_moved, "changed").await;
    let pair = &card["payload"]["aiPair"];
    let (a, b) = (pair["aTitle"].as_str().unwrap_or("").to_owned(), pair["bTitle"].as_str().unwrap_or("").to_owned());
    tell_held(s, held, a, b, by_user).await;
}

/// The card's button ("Let them keep talking", PPM or Telegram): reopens the pair, resolves the card, and tells each
/// chat whose message was held to send it again. `Err` with the reason the surface shows.
pub(crate) async fn resume(s: &Server, card_id: &str, channel: &str) -> Result<Value, String> {
    let (id, channel_owned) = (card_id.to_owned(), channel.to_owned());
    let now = crate::assistant::startup::now_ms();
    let answer = json!({"by": "user", "channel": channel_owned, "at": now, "note": RESUME_LABEL});
    let out = api::db(s.clone(), move |db| Ok(reopen_card(db, &id, &answer, now)?)).await.map_err(|e| e.1)?;
    let Some((card, moved, held)) = out else { return Err("This card is no open pause between two AI chats.".into()) };
    reopened(s, card.clone(), moved, held, true).await;
    plog!(Info, "ai-messages", "", "pause card {card_id} lifted by the user ({channel})");
    Ok(card)
}

/// Lifts every pause older than `ai_pair_reopen_minutes` (after a restart, or when the timer was lost).
pub(crate) async fn reopen_expired(s: &Server) {
    let now = crate::assistant::startup::now_ms();
    let answer = json!({"by": "ppm", "channel": "ppm", "at": now, "note": "Reopened by itself after the time you set"});
    let out = api::db(s.clone(), move |db| {
        let minutes = limits_of(db).reopen_minutes;
        if minutes == 0 {
            return Ok(Vec::new());
        }
        let cards: Vec<String> = db
            .prepare("SELECT card_id FROM ai_message_pairs WHERE closed_at IS NOT NULL AND closed_at<=?1 AND card_id IS NOT NULL")?
            .query_map([now - minutes * 60_000], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut done = Vec::new();
        for card in cards {
            if let Some(v) = reopen_card(db, &card, &answer, now)? {
                done.push(v);
            }
        }
        // A pause whose card was not open (it could not be filed, or the user dismissed it) lifts too.
        db.execute(
            "UPDATE ai_message_pairs SET consecutive=0, closed_at=NULL, card_id=NULL, last_from=NULL WHERE closed_at IS NOT NULL AND closed_at<=?1",
            [now - minutes * 60_000],
        )?;
        Ok(done)
    })
    .await
    .unwrap_or_default();
    for (card, moved, held) in out {
        reopened(s, card, moved, held, false).await;
    }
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
        // The chats whose messages were held are told to resend, as when the card's button is pressed.
        for (card, waiting_moved) in moved.unwrap_or_default() {
            let held = card["payload"]["aiPair"]["held"].as_array().cloned().unwrap_or_default();
            reopened(&s, card, waiting_moved, held, true).await;
        }
    });
}

/// The card's words: what happened, in plain words, and the three ways it ends.
pub(crate) fn pause_text(a_title: &str, b_title: &str, cap: i64, reopen_minutes: i64) -> (String, String) {
    let title: String = crate::schedules::neutralize_ppm_tags(&format!("PPM paused {a_title} and {b_title}: they kept answering each other"))
        .chars()
        .take(120)
        .collect();
    let by_itself = if reopen_minutes > 0 { format!(" PPM also lets them go on by itself after {reopen_minutes} minutes.") } else { String::new() };
    let body = format!(
        "These two AI chats answered each other {cap} times in a row without you, so PPM stopped them in case they are stuck in a loop. Nothing is lost: what they try to send meanwhile is listed on this card, and PPM tells them to send it again when they may go on. Press \"{RESUME_LABEL}\" to let them go on, or write in either chat.{by_itself}"
    );
    (title, body)
}

/// Files the one card that tells the user a pair was paused (kind `budget`, which waits on the user like the
/// Assistant's own pause, with `payload.aiPair`), remembers it on the pair, and lifts the pause by itself after
/// `ai_pair_reopen_minutes` when that is set.
pub(crate) async fn file_pause_card(s: &Server, a: (&str, &str), b: (&str, &str)) {
    let (k, a_title, b_title) = (key(a.0, b.0), a.1.to_owned(), b.1.to_owned());
    let (a_id, b_id) = (a.0.to_owned(), b.0.to_owned());
    let now = crate::assistant::startup::now_ms();
    let created = api::db(s.clone(), move |db| {
        let limits = limits_of(db);
        let id = uuid::Uuid::new_v4().to_string();
        let (title, body) = pause_text(&a_title, &b_title, limits.cap_for(&a_id, &b_id), limits.reopen_minutes);
        let payload = json!({"aiPair": {"key": k, "a": a_id, "b": b_id,
            "aTitle": crate::schedules::neutralize_ppm_tags(&a_title), "bTitle": crate::schedules::neutralize_ppm_tags(&b_title),
            "reopenMinutes": limits.reopen_minutes, "held": []}});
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

/// How often [`start`] looks for pauses whose time has passed.
const SWEEP_EVERY: std::time::Duration = std::time::Duration::from_secs(60);

/// Lifts pauses whose `ai_pair_reopen_minutes` passed, once a minute (a restart loses nothing: the times are stored).
pub(crate) fn start(s: Server) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(SWEEP_EVERY);
        loop {
            tick.tick().await;
            reopen_expired(&s).await;
        }
    });
}
