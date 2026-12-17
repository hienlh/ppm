//! Live entry points shared by the user routes, manager tool and automatic capture.
use super::{card_followup_tracker::FollowupResult, card_reply_requests as store, card_store};
use crate::{
    api::{self, Failure, Reply},
    Server,
};
use axum::{
    extract::{Path, State},
    routing::post,
    Router,
};
use serde_json::{json, Value};

#[cfg(test)]
#[path = "card_reply_capture_tests.rs"]
mod tests;

pub fn routes() -> Router<Server> {
    Router::new().route("/api/assistant/cards/{card}/replies/{reply}/{action}", post(change))
}
async fn change(State(s): State<Server>, Path((card, reply, action)): Path<(String, String, String)>) -> Reply {
    control(s, &card, &reply, &action).await.map(api::ok)
}
pub async fn announce(s: &Server, card: &str) {
    let id = card.to_owned();
    if let Ok(Some(card)) = api::db(s.clone(), move |db| Ok(card_store::read(db, &id)?)).await {
        card_store::announce_screens(s, &card, true).await;
    }
}
pub async fn answer(s: Server, card: &str, reply: &str, body: &str, outcome: &str, result_card: Option<&str>) -> Result<Value, Failure> {
    if !matches!(outcome, "progress" | "result" | "blocked") {
        return Err(api::bad("Invalid reply outcome"));
    }
    let (id, rid, text, kind, linked) = (
        card.to_owned(),
        reply.to_owned(),
        s.vault.scrubber.scrub(body, None),
        outcome.to_owned(),
        result_card.map(str::to_owned),
    );
    let out = api::db(s.clone(), move |db| {
        let Some(old) = store::get(db, &id, &rid)? else {
            return Err(api::bad("No such reply on this card"));
        };
        // A call with no `result_card` keeps the card an earlier one linked (the manager's, or the one PPM filed): it only
        // ever adds a link, so the same call twice is still no change.
        let linked = linked.or_else(|| old["resultCard"].as_str().map(str::to_owned));
        let changed = store::answer(
            db,
            &id,
            &rid,
            &text,
            &kind,
            linked.as_deref(),
            jiff::Timestamp::now().as_millisecond(),
        )?;
        Ok(json!({"cardId":id,"reply":store::get(db,&id,&rid)?,"changed":changed}))
    })
    .await?;
    // A result or a blocker is answered with a card: the one the manager linked is tagged, or PPM files it. Only when this
    // call changed something, so an identical retry files nothing more.
    if out["changed"] == true {
        super::card_owed_answer::reported(&s, card, reply, outcome, body).await;
    }
    announce(&s, card).await;
    Ok(out)
}
pub async fn control(s: Server, card: &str, reply: &str, action: &str) -> Result<Value, Failure> {
    if !matches!(action, "close" | "retry" | "read") {
        return Err(api::bad("Use close, retry or read"));
    }
    let closing = action == "close";
    let (id, rid, action) = (card.to_owned(), reply.to_owned(), action.to_owned());
    let out = api::db(s.clone(), move |db| {
        if store::get(db, &id, &rid)?.is_none() {
            return Err(api::bad("No such reply on this card"));
        }
        let changed = store::control(db, &id, &rid, &action, jiff::Timestamp::now().as_millisecond())?;
        Ok(json!({"card":card_store::read(db,&id)?,"changed":changed}))
    })
    .await?;
    if closing && out["changed"] == true && out["card"]["status"] == "dismissed" {
        card_store::announce(&s, &out["card"], true, "changed").await;
    } else {
        announce(&s, card).await;
    }
    Ok(out)
}
/// Correlation is exact when only one live request belongs to this turn. Acknowledgements stay pending.
pub fn capture(s: &Server, result: &FollowupResult) -> bool {
    let Some(reply) = result.client_message_id.as_deref() else {
        return false;
    };
    let Ok(db) = crate::storage::open_known(&s.home, Some(s.db_id)) else {
        return false;
    };
    let Ok(Some(current)) = store::get(&db, &result.card_id, reply) else {
        return false;
    };
    // A tool has already provided an explicit result. The final chat line must not overwrite it.
    if current["state"] == "result"
        || current["state"] == "closed"
        || (current["state"] == "blocked" && current["revision"].as_i64().unwrap_or(0) > 0)
    {
        return true;
    }
    let mut text = s.vault.scrubber.scrub(&result.text, None);
    if result.overflow {
        text.push_str("\n\nThis automatic excerpt was shortened. The manager can return the full result with report_reply.");
    }
    let active: i64 = db
        .query_row(
            "SELECT count(*) FROM assistant_card_replies WHERE session_id=? AND state='pending' AND delivery!='failed'",
            [&result.session_id],
            |r| r.get(0),
        )
        .unwrap_or(2);
    let linked = if active == 1 && !result.stopped && result.new_cards.len() == 1 {
        result.new_cards.first()
    } else {
        None
    };
    // A card already linked to this reply (a `report_reply` with `result_card`, or the one PPM filed) stays linked.
    let kept_link = current["resultCard"].as_str();
    let (body, outcome) = if result.stopped {
        ("The manager's turn stopped before a result was returned.".to_owned(), "stopped")
    } else if active > 1 {
        (
            format!(
                "The manager replied while several requests were pending. Waiting for an explicit result link.\n\n{}",
                text
            ),
            "progress",
        )
    } else if let Some(card) = linked {
        (
            if text.trim().is_empty() {
                format!("Result: {}", card.title)
            } else {
                text.clone()
            },
            "result",
        )
    } else if text.trim().is_empty() {
        ("The manager has not returned a result to this card yet.".to_owned(), "progress")
    } else {
        (
            text.clone(),
            if active == 1 && result.new_cards.is_empty() && !acknowledgement(&text) {
                "result"
            } else {
                "progress"
            },
        )
    };
    if store::answer(
        &db,
        &result.card_id,
        reply,
        &body,
        outcome,
        linked.map(|card| card.id.as_str()).or(kept_link),
        jiff::Timestamp::now().as_millisecond(),
    )
    .is_ok()
    {
        let (s, id) = (s.clone(), result.card_id.clone());
        tokio::spawn(async move {
            announce(&s, &id).await;
        });
    }
    true
}
fn acknowledgement(text: &str) -> bool {
    let lower = text.trim().to_lowercase();
    let short = lower.split_whitespace().count() <= 6;
    if let Some(rest) = phrase_rest(&lower, "ok") {
        let rest = phrase_rest(rest, "anh").unwrap_or(rest);
        // A short greeting alone is an acknowledgement; short completed answers are still results.
        return (short && rest.is_empty()) || promise_starter(rest) || let_me_acknowledgement(rest);
    }
    promise_starter(&lower) || let_me_acknowledgement(&lower)
}
fn let_me_acknowledgement(text: &str) -> bool {
    phrase_rest(text, "let me")
        .is_some_and(|rest| phrase_rest(rest, "know").is_none() && (text.split_whitespace().count() <= 6 || promise_starter(rest)))
}
fn phrase_rest<'a>(text: &'a str, starter: &str) -> Option<&'a str> {
    let rest = text.strip_prefix(starter)?;
    if rest.chars().next().is_some_and(char::is_alphanumeric) {
        return None;
    }
    Some(rest.trim_start_matches(|c: char| !c.is_alphanumeric()))
}
fn promise_starter(text: &str) -> bool {
    [
        "on it",
        "em làm",
        "em đang",
        "đang làm",
        "i'll ",
        "i will ",
        "will look",
        "will check",
        "để em",
        "em sẽ",
        "đang kiểm",
        "sẽ kiểm",
        "sẽ làm",
    ]
    .iter()
    .any(|s| phrase_rest(text, s.trim_end()).is_some())
}
