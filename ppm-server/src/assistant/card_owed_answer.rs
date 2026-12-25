//! The answer a reply is owed. A user's typed reply takes its card out of "Waiting on you"; what comes back is the manager's
//! answer in a **new card**, linked to the old one (`payload.replyTo`). Whether the manager writes that card depends on the
//! model, so PPM keeps the promise itself: when the turn that took the reply ends and no card answers it, PPM files exactly
//! one report card holding the manager's final text (or saying the turn was stopped, wrote nothing, or never came back).
//!
//! - **Linked, not filed**: a card the manager made while answering (the tracker's `new_cards`, or `report_reply`'s
//!   `result_card`) is tagged with `replyTo` and PPM files nothing. The first link is kept.
//! - **Filed once**: the owed card is keyed by the reply and the event (`answersEvent`), read back from the cards
//!   themselves, so a second delivery, a replayed turn end or a restart cannot file a second one.
//! - **Always a report**: a typed reply is the user's answer, so the original card is closed for good and the filed card
//!   never carries its choices, draft or OK over: it is a `done` report (`failed` when the turn was stopped, wrote nothing
//!   or never came back), read and dismissed, never decided. Choices appear only on a card the manager itself files.
//! - **Never another reply's answer**: the card carries `filedByPpm`, which the follow-up tracker does not count as an
//!   answer to whatever reply it is following at that moment.
use super::{card_followup_tracker::NewCard, card_reply_requests as requests, card_store};
use crate::Server;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde_json::{json, Map, Value};

/// What the owed card is about: the manager's words, or why there are none.
#[derive(Clone, Debug, PartialEq)]
pub enum Why {
    /// The manager's final text; `cut` when more was said than is kept.
    Text { text: String, cut: bool },
    /// A `report_reply` that says the manager is blocked.
    Blocked { text: String },
    /// The turn was stopped or failed before it answered.
    Stopped { error: Option<String> },
    /// The turn ended and wrote nothing.
    NoAnswer,
    /// The reply was never answered and PPM stopped waiting.
    Expired,
}

/// The card to file, before it is stored.
#[derive(Clone, Debug, PartialEq)]
pub struct OwedCard {
    pub kind: &'static str,
    pub title: String,
    pub body: String,
    pub payload: Value,
}

/// What `settle_in` did: the card it filed, and the manager's cards it linked, for the caller to announce.
#[derive(Clone, Debug, Default)]
pub struct Settled {
    pub filed: Option<Value>,
    pub tagged: Vec<Value>,
}

const TITLE_MAX: usize = 200;
/// The words the filed card carries to say who filed it; the web and Telegram show them under the title.
pub const FILED_BY_PPM: &str = "Filed by PPM for the manager";
/// The longest title a filed card takes from the manager's own words.
const ANSWER_TITLE_MAX: usize = 120;

fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

/// `title` without any run of leading "Answer: ", "No answer: " or "Blocked: " (this module's own prefixes), so a card
/// filed for an answer card, and again for that one, never reads "Answer: Answer: …".
pub fn strip_filed_prefixes(title: &str) -> &str {
    let mut rest = title.trim();
    loop {
        let lower = rest.to_ascii_lowercase();
        let Some(prefix) = ["answer:", "no answer:", "blocked:"].into_iter().find(|p| lower.starts_with(p)) else { return rest };
        rest = rest[prefix.len()..].trim_start();
    }
}

/// The first sentence of the manager's answer as a card title: Markdown marks and a leading list dash dropped, cut at the
/// first full stop, `!`, `?` or line break, and to `ANSWER_TITLE_MAX` characters. Empty when there is nothing to say.
fn first_sentence(text: &str) -> String {
    let line = text.lines().map(|l| l.trim().trim_start_matches(['#', '>', '*', '-', '•', ' ', '`']).trim()).find(|l| !l.is_empty()).unwrap_or("");
    let line = line.replace(['*', '`', '_'], "");
    let end = line.char_indices().find(|(i, c)| matches!(c, '.' | '!' | '?') && line[i + c.len_utf8()..].starts_with(char::is_whitespace)).map(|(i, c)| i + c.len_utf8()).unwrap_or(line.len());
    short(line[..end].trim_end_matches(['.', ':', ' ']), ANSWER_TITLE_MAX)
}

fn short(text: &str, max: usize) -> String {
    let one: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() <= max {
        one
    } else {
        format!("{}…", one.chars().take(max).collect::<String>().trim_end())
    }
}

/// The card to file for `why`, answering `request` on `original`. Pure: the caller stores it.
pub fn build(original: &Value, request: &Value, why: &Why, event: &str, scrub: &dyn Fn(&str) -> String) -> OwedCard {
    let answered = matches!(why, Why::Text { text, .. } if !text.trim().is_empty());
    let original_title = scrub(original["title"].as_str().unwrap_or("a card"));
    let subject = strip_filed_prefixes(&original_title);
    let subject = if subject.is_empty() { "a card" } else { subject };
    // An answer is titled by its own first sentence (the old card's title is one tap away under "Previous card"); a card
    // that says nothing was answered names what it was about, with this module's prefix once, whatever the title held.
    let title: String = match why {
        Why::Text { text, .. } if answered && !first_sentence(&scrub(text.trim())).is_empty() => first_sentence(&scrub(text.trim())),
        // Words with no sentence in them ("...") still answered; only blank text is "no answer".
        Why::Text { .. } if answered => format!("Answer: {}", short(subject, TITLE_MAX)),
        Why::Blocked { .. } => format!("Blocked: {}", short(subject, TITLE_MAX)),
        _ => format!("No answer: {}", short(subject, TITLE_MAX)),
    };
    let body = match why {
        Why::Text { text, cut } if answered => {
            let mut body = scrub(text.trim());
            if *cut {
                body.push_str("\n\nThe rest is in the manager chat.");
            }
            body
        }
        Why::Text { .. } | Why::NoAnswer => "The manager's turn ended without writing an answer to your reply. Open the manager chat to see what it did.".to_owned(),
        Why::Blocked { text } => scrub(text.trim()),
        Why::Stopped { error } => {
            let mut body = "The manager's turn was stopped before it answered your reply.".to_owned();
            if let Some(error) = error.as_deref().map(|e| short(&scrub(e), 300)).filter(|e| !e.is_empty()) {
                body.push_str(&format!("\n\nWhat it reported: {error}"));
            }
            body
        }
        Why::Expired => "The manager did not answer your reply within 12 hours. Open the manager chat to see where it stands.".to_owned(),
    };
    // Always a report: read and dismissed. The original's choices, draft and OK never come along, even for a decision.
    let kind = if answered { "done" } else { "failed" };
    let mut payload = Map::new();
    if let Some(project) = original["projectName"].as_str().filter(|p| !p.is_empty()) {
        payload.insert("projectName".into(), json!(project));
    }
    payload.insert("filedByPpm".into(), json!(true));
    if matches!(why, Why::Blocked { .. }) {
        payload.insert("blocked".into(), json!(true));
    }
    payload.insert("answersEvent".into(), json!(event));
    payload.insert("replyTo".into(), reply_to_of(original, request));
    OwedCard { kind, title, body, payload: Value::Object(payload) }
}

/// The link a card answering `request` carries: the card it replies to, the reply, and what a surface needs to show it
/// before loading anything (the old card's title, and where and when the user replied).
pub fn reply_to_of(original: &Value, request: &Value) -> Value {
    let mut link = json!({
        "cardId": request["cardId"],
        "replyId": request["id"],
        "title": short(original["title"].as_str().unwrap_or(""), TITLE_MAX),
        "at": request["createdAt"],
    });
    if request["origin"]["channel"] == "telegram" {
        link["channel"] = json!("telegram");
        link["chatId"] = request["origin"]["chatId"].clone();
    }
    link
}

/// Tags `card_id` as an answer to a reply. The first link is kept: a card already linked is left alone (and `None` is
/// answered), so linking twice, or from two places, changes nothing. A card that is gone is `None` too.
pub fn link(db: &Connection, card_id: &str, reply_to: &Value, now: i64) -> rusqlite::Result<Option<Value>> {
    let stored: Option<Option<String>> = db.query_row("SELECT payload_json FROM assistant_cards WHERE id=?", [card_id], |r| r.get(0)).optional()?;
    let Some(stored) = stored else { return Ok(None) };
    let mut payload: Value = stored.and_then(|s| serde_json::from_str::<Value>(&s).ok()).filter(Value::is_object).unwrap_or_else(|| json!({}));
    if !payload["replyTo"].is_null() {
        return Ok(None);
    }
    payload["replyTo"] = reply_to.clone();
    // `rev` is not touched: it marks a change of what the user is asked, and a press made on the card as drawn must still land.
    db.execute("UPDATE assistant_cards SET payload_json=?2,updated_at=?3 WHERE id=?1", params![card_id, payload.to_string(), now])?;
    card_store::read(db, card_id)
}

/// Whether a card already answers this reply: any card for the turn's own event, only a card of the same event otherwise.
fn already_answered(db: &Connection, reply: &str, event: &str) -> rusqlite::Result<bool> {
    if event == "turn" {
        return db.query_row("SELECT EXISTS(SELECT 1 FROM assistant_cards WHERE json_extract(payload_json,'$.replyTo.replyId')=?1)", [reply], |r| r.get(0));
    }
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM assistant_cards WHERE json_extract(payload_json,'$.replyTo.replyId')=?1 AND json_extract(payload_json,'$.answersEvent')=?2)",
        params![reply, event],
        |r| r.get(0),
    )
}

/// Links the manager's own cards and, when none answers `request` and `why` says there is something to tell, files the
/// owed one. All in one write transaction, so two callers cannot each file one.
pub fn settle_in(db: &Connection, request: &Value, linked: &[String], why: Option<&Why>, event: &str, scrub: &dyn Fn(&str) -> String, now: i64) -> rusqlite::Result<Settled> {
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    let reply = request["id"].as_str().unwrap_or_default();
    let Some(original) = card_store::read(&tx, request["cardId"].as_str().unwrap_or_default())? else { return Ok(Settled::default()) };
    let reply_to = reply_to_of(&original, request);
    let mut settled = Settled::default();
    let mut manager_cards: Vec<&str> = linked.iter().map(String::as_str).collect();
    if let Some(id) = request["resultCard"].as_str() {
        manager_cards.push(id);
    }
    for id in &manager_cards {
        if let Some(card) = link(&tx, id, &reply_to, now)? {
            settled.tagged.push(card);
        }
    }
    let answered_by_card = !manager_cards.is_empty();
    // A question the user asked on a card that still waits is answered under it, on that card: no card is filed for it
    // (`card_question_reply`).
    let answered_on_card = super::card_question_reply::asked_and_waiting(&original);
    // A request the user closed (or ended by deciding or dismissing) is not resurrected by a late answer.
    if answered_by_card || answered_on_card || why.is_none() || request["state"] == "closed" || already_answered(&tx, reply, event)? {
        tx.commit()?;
        return Ok(settled);
    }
    let owed = build(&original, request, why.unwrap(), event, scrub);
    let id = uuid::Uuid::new_v4().to_string();
    // A blocker is news for the PPM Assistant too: someone other than the manager may be able to lift it (ppm/373), unless
    // the user turned AI messages off. Every other owed answer only answers the user, so it wakes nobody.
    let wake = if matches!(why, Some(Why::Blocked { .. })) && crate::ai_messages::guard::settings(&tx).0 >= crate::ai_messages::guard::Level::Assistant {
        "pending"
    } else {
        "none"
    };
    tx.execute(
        "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,wake,created_at,updated_at)
         VALUES(?1,?2,?3,?4,?5,?6,?7,'open',?9,?8,?8)",
        params![id, owed.kind, original["projectKey"].as_str(), original["sessionId"].as_str(), owed.title, owed.body, owed.payload.to_string(), now, wake],
    )?;
    // A request that has its result now has its card: the notice about it goes to Telegram as that card, not as a second
    // message. One still pending (an acknowledgement, progress) keeps no link, so the result that comes later is not
    // taken to be answered already.
    if request["state"] != "pending" {
        tx.execute("UPDATE assistant_card_replies SET result_card=?3 WHERE card_id=?1 AND id=?2 AND result_card IS NULL", params![request["cardId"].as_str(), reply, id])?;
    }
    settled.filed = card_store::read(&tx, &id)?;
    tx.commit()?;
    Ok(settled)
}

/// Tells every screen and the card listeners about what `settle_in` did.
pub async fn announce(s: &Server, settled: &Settled) {
    if let Some(card) = &settled.filed {
        card_store::announce(s, card, card_store::is_waiting(card), "created").await;
    }
    for card in &settled.tagged {
        card_store::announce(s, card, false, "changed").await;
    }
}

fn spawn_announce(s: &Server, settled: Settled) {
    if settled.filed.is_none() && settled.tagged.is_empty() {
        return;
    }
    let (s, Ok(handle)) = (s.clone(), tokio::runtime::Handle::try_current()) else { return };
    handle.spawn(async move { announce(&s, &settled).await });
}

fn open(s: &Server) -> Option<crate::storage::Db> {
    crate::storage::open_known(&s.home, Some(s.db_id)).ok()
}

fn scrubber(s: &Server) -> impl Fn(&str) -> String + '_ {
    move |text| s.vault.scrubber.scrub(text, None)
}

fn settle_here(s: &Server, card_id: &str, reply: &str, linked: &[String], why: Option<Why>, event: &str) -> Option<NewCard> {
    let db = open(s)?;
    let request = requests::get(&db, card_id, reply).ok()??;
    match settle_in(&db, &request, linked, why.as_ref(), event, &scrubber(s), now_ms()) {
        Ok(settled) => {
            let filed = settled.filed.as_ref().map(|c| NewCard { id: c["id"].as_str().unwrap_or_default().to_owned(), title: c["title"].as_str().unwrap_or_default().to_owned() });
            spawn_announce(s, settled);
            filed
        }
        Err(e) => {
            log_warn!("assistant", "card {card_id}: the answer owed to reply {reply} was not filed: {e}");
            None
        }
    }
}

/// The manager's turn for a reply ended. Whatever card it made is linked to the reply; with none, PPM files the answer.
/// Returns the card PPM filed, if it did.
pub fn turn_ended(s: &Server, result: &super::card_followup_tracker::FollowupResult) -> Option<NewCard> {
    let reply = result.client_message_id.as_deref()?;
    let why = if result.stopped {
        Why::Stopped { error: result.error.clone() }
    } else if result.text.trim().is_empty() {
        Why::NoAnswer
    } else {
        Why::Text { text: result.text.clone(), cut: result.overflow }
    };
    let linked: Vec<String> = result.new_cards.iter().map(|c| c.id.clone()).collect();
    settle_here(s, &result.card_id, reply, &linked, Some(why), "turn")
}

/// A reply the tracker stopped following with no answer (the turn wrote nothing, or 12 hours passed).
pub fn gave_up(s: &Server, card_id: &str, reply: &str, expired: bool) {
    settle_here(s, card_id, reply, &[], Some(if expired { Why::Expired } else { Why::NoAnswer }), "turn");
}

/// The manager answered a reply with `report_reply`: the card it linked (`result_card`) is tagged, and a result or a blocker
/// with no card gets one filed by PPM. Progress files nothing. The event is the request's own revision, so the same call
/// twice files one card and a changed result files another.
pub async fn reported(s: &Server, card_id: &str, reply: &str, outcome: &str, body: &str) {
    let (s2, card, reply, outcome, body) = (s.clone(), card_id.to_owned(), reply.to_owned(), outcome.to_owned(), body.to_owned());
    let settled = crate::api::db(s2.clone(), move |db| {
        let Some(request) = requests::get(db, &card, &reply)? else { return Ok(Settled::default()) };
        let linked: Vec<String> = Vec::new();
        let why = match outcome.as_str() {
            "progress" => None,
            "blocked" => Some(Why::Blocked { text: body }),
            _ => Some(Why::Text { text: body, cut: false }),
        };
        let event = format!("revision:{}", request["revision"].as_i64().unwrap_or(0));
        Ok(settle_in(db, &request, &linked, why.as_ref(), &event, &|t: &str| s2.vault.scrubber.scrub(t, None), now_ms())?)
    })
    .await
    .unwrap_or_default();
    announce(s, &settled).await;
}

/// Reply requests the manager still owes an answer to, oldest first: at most `limit` rows, and how many there are.
pub fn owed(db: &Connection, project: Option<&str>, now: i64, limit: usize) -> rusqlite::Result<(Vec<Value>, usize)> {
    let mut stmt = db.prepare(
        "SELECT r.card_id,r.id,r.created_at,c.title,COALESCE(p.name,json_extract(c.payload_json,'$.projectName'))
         FROM assistant_card_replies r JOIN assistant_cards c ON c.id=r.card_id LEFT JOIN projects p ON p.path=c.project_key
         WHERE r.state IN ('pending','blocked') AND r.delivery!='failed'
           AND NOT (c.status='dismissed' AND json_extract(c.answer_json,'$.withdrawn') IS NOT NULL)
         ORDER BY r.created_at,r.id",
    )?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, String>(3)?, r.get::<_, Option<String>>(4)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let rows: Vec<_> = rows.into_iter().filter(|r| project.is_none_or(|p| r.4.as_deref() == Some(p))).collect();
    let total = rows.len();
    let items = rows
        .into_iter()
        .take(limit)
        .map(|(card, reply, at, title, project)| json!({"cardId":card,"replyId":reply,"title":short(&title, 120),"project":project,"repliedAt":at,"ageMinutes":((now - at).max(0)) / 60_000}))
        .collect();
    Ok((items, total))
}

#[cfg(test)]
#[path = "card_owed_answer_tests.rs"]
mod tests;
