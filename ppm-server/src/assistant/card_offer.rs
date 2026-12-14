//! `card_offer`: the PPM Assistant puts a waiting card back in front of the user on Telegram, with its real buttons and
//! one question of its own above it ("Anh muốn bấm: Restore 1.4?"). For when the user told the Assistant in words what
//! to do about a card: words passed on are never the user's OK (a manager acts only on a press), so instead of carrying
//! them the Assistant hands the user the card to press. The Assistant never answers the card itself.
use super::card_reply_pick::{offerable, picked_label};
use crate::notifications::escape_html;
use crate::Server;
use serde_json::{json, Value};

pub(crate) const TOOL: &str = "card_offer";
pub const QUESTION_MAX: usize = 200;
pub const NOT_SENT: &str = "Not sent: Telegram is not connected, or this card shows no buttons there (a project that shows titles only, or a decision too long for the phone). It waits in PPM under Waiting on you: tell the user to press it there.";

/// The line above the card: the Assistant's own question, or, with only a `choice`, which button it means.
pub fn head_html(question: Option<&str>, label: Option<&str>) -> String {
    match (question.map(str::trim).filter(|q| !q.is_empty()), label) {
        (Some(q), _) => format!("👉 <b>{}</b>", escape_html(q)),
        (None, Some(l)) => format!("👉 <b>Did you mean to press “{}”?</b>", escape_html(l)),
        (None, None) => "👉 <b>This card still waits for you.</b>".into(),
    }
}

/// Checks the call and finds the card; the card and the head line to send, or the refusal.
pub fn prepare(args: &Value, found: &[Value]) -> Result<(Value, String), String> {
    let question = match args.get("question") {
        None | Some(Value::Null) => None,
        Some(Value::String(q)) if q.chars().count() <= QUESTION_MAX => Some(q.as_str()),
        Some(_) => return Err(format!("`question` is one line of at most {QUESTION_MAX} characters, in the user's language.")),
    };
    let card = match found {
        [one] => one.clone(),
        [] => return Err("No card with that id.".into()),
        _ => return Err("Several cards start with those characters: give more of the id.".into()),
    };
    if !offerable(&card) {
        return Err("That card does not wait on a press: it was answered or closed, it is not a decision, or its choices cannot be pressed on the phone.".into());
    }
    let label = match args.get("choice").and_then(Value::as_str) {
        None => None,
        Some(choice) => Some(picked_label(&card, choice).ok_or_else(|| format!("`choice` must be one of the card's option ids{}.", if card["payload"]["options"].as_array().is_some_and(|o| !o.is_empty()) { "" } else { ", or `ok`" }))?),
    };
    Ok((card.clone(), head_html(question, label.as_deref())))
}

pub(crate) async fn call(s: &Server, _session_id: &str, args: &Value) -> Result<Value, String> {
    let reference = args["card"].as_str().map(str::trim).filter(|r| r.len() >= 4).ok_or("`card` is the card's id, or at least its first 4 characters.")?.to_lowercase();
    let found = crate::api::db(s.clone(), move |db| Ok(super::card_store::list_with_id_prefix(db, &reference, 2)?)).await.map_err(|e| e.1)?;
    let (card, head) = prepare(args, &found)?;
    let chats = super::telegram::bridge::offer_card(&card, &head);
    if chats.is_empty() {
        return Err(NOT_SENT.into());
    }
    Ok(json!({
        "cardId": card["id"],
        "sentTo": chats.len(),
        "note": "Sent to the user's Telegram with the card's own buttons. Only their press answers it: never answer it for them, and do not pass their words on as the answer."
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card() -> Value {
        json!({"id":"c1234567","status":"open","kind":"urgent","okOffered":true,"title":"Site down","payload":{"options":[
            {"id":"back","label":"Restore 1.4","description":"Puts 1.4 back now"},{"id":"wait","label":"Patch 1.5","description":"Patch by 20:00"}]}})
    }

    #[test]
    fn asks_with_the_assistants_question_or_names_the_button() {
        let (c, head) = prepare(&json!({"card":"c123","question":"Anh muốn bấm: Restore 1.4?"}), &[card()]).unwrap();
        assert_eq!(c["id"], "c1234567");
        assert_eq!(head, "👉 <b>Anh muốn bấm: Restore 1.4?</b>");
        assert_eq!(prepare(&json!({"card":"c123","choice":"wait"}), &[card()]).unwrap().1, "👉 <b>Did you mean to press “Patch 1.5”?</b>");
        assert!(prepare(&json!({"card":"c123","choice":"nope"}), &[card()]).unwrap_err().contains("option ids"));
        assert!(prepare(&json!({"card":"c123","question":"x".repeat(201)}), &[card()]).is_err());
    }

    #[test]
    fn only_one_waiting_pressable_card() {
        assert!(prepare(&json!({"card":"c123"}), &[]).unwrap_err().starts_with("No card"));
        assert!(prepare(&json!({"card":"c123"}), &[card(), card()]).unwrap_err().starts_with("Several"));
        let mut answered = card();
        answered["status"] = json!("answered");
        assert!(prepare(&json!({"card":"c123"}), &[answered]).unwrap_err().contains("does not wait"));
    }
}
