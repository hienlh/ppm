//! A blocked card's `needs { from, ask }` (`report_to_assistant` kinds needs_decision/urgent/failed, `report_reply` with
//! outcome blocked): the manager names who can lift the blocker, the Assistant or another project, and PPM hands the ask
//! to the Assistant at once (it reaches another project's manager through the Assistant). PPM never guesses the target
//! from the text. The card still goes to the user; the hand-off is recorded on it as `payload.handedTo`.
use super::message_assistant::{hand_needs, needs_target_error, parse_needs};
use crate::{
    api::{self, Failure},
    assistant::report_tools::manager_for_session,
    mcp_http::text_result,
    Server,
};
use serde_json::{json, Value};

/// Report kinds a `needs` may ride on.
pub(crate) const NEEDS_KINDS: [&str; 3] = ["needs_decision", "urgent", "failed"];

/// `needs` checked before anything is filed: its shape, the kind it rides on, and its target (the Assistant, or a
/// registered project other than the caller's). `Ok(None)` when there is none.
pub(crate) async fn check(s: &Server, session: &str, raw: &Value, kind_ok: Result<(), String>) -> Result<Option<(String, String)>, String> {
    let Some((from, ask)) = parse_needs(raw.get("needs"))? else { return Ok(None) };
    kind_ok?;
    let (sid, target) = (session.to_owned(), from.clone());
    let err = api::db(s.clone(), move |db| {
        let Some(caller) = manager_for_session(db, &sid)? else { return Ok(None) };
        Ok(needs_target_error(db, &caller, &target)?)
    })
    .await
    .map_err(|e| e.1)?;
    match err {
        Some(e) => Err(e),
        None => Ok(Some((from, ask))),
    }
}

/// Hands `needs` over for `card` and records it on the card. A project is reached straight through its manager chat
/// when the user lets managers message each other, else through the Assistant; a manager that runs with more
/// permissions than the caller is reached through the Assistant too, so the hand-off never waits on a card. `urgent`
/// (an urgent card) lets it through quiet hours. Answers the `handedTo` value; never an error once the card is filed.
pub(crate) async fn hand(s: &Server, session: &str, card: &str, from: String, ask: String, urgent: bool, record_on_card: bool) -> Value {
    match hand_inner(s, session, card, from, ask, urgent, record_on_card).await {
        Ok(handed) => handed,
        Err(e) => json!({"state": "not_handed", "reason": format!("PPM could not hand it over: {}", e.1)}),
    }
}

async fn hand_inner(s: &Server, session: &str, card: &str, from: String, ask: String, urgent: bool, record_on_card: bool) -> Result<Value, Failure> {
    let (sid, card_id) = (session.to_owned(), card.to_owned());
    let now = crate::assistant::startup::now_ms();
    let to_project = !from.eq_ignore_ascii_case("assistant");
    let direct = to_project
        && api::db(s.clone(), |db| Ok(super::guard::settings(db).0 >= super::guard::Level::Managers)).await.unwrap_or(false);
    let mut handed = Value::Null;
    // A manager that runs with more permissions than the caller gets nothing from a hand-off, directly or through the
    // Assistant: the user decides on the card, which says why.
    if to_project {
        if let Some(title) = crate::collab::message_manager::outranks(s, session, &from).await {
            handed = json!({"kind": "manager", "project": from, "state": "not_handed",
                "reason": format!("\"{title}\" runs with more permissions than this chat, so only you can pass this on.")});
        }
    }
    if direct && handed.is_null() {
        let text = format!("Blocked on a card in my project: this needs your project. {ask}");
        let out = crate::collab::message_manager::send(s, session, &from, &text, Some(json!({"card": card})), "blocked_card", urgent, false).await?;
        let mut direct_handed = json!({"kind": "manager", "via": "direct", "project": from});
        match out["state"].as_str() {
            Some("started" | "queued" | "duplicate") => {
                direct_handed["state"] = json!("handed");
                direct_handed["messageId"] = out["id"].clone();
                direct_handed["sessionId"] = out["target"]["sessionId"].clone();
                handed = direct_handed;
            }
            // Only a card would let it through (the modes changed since `outranks`): not handed, the user decides.
            Some("needs_escalation") => {
                direct_handed["state"] = json!("not_handed");
                direct_handed["reason"] = json!("That manager runs with more permissions than this chat, so only you can pass this on.");
                handed = direct_handed;
            }
            _ => {
                direct_handed["state"] = json!("not_handed");
                direct_handed["reason"] = out["reason"].clone();
                handed = direct_handed;
            }
        }
    }
    if handed.is_null() {
        let (via_assistant, paused) = api::db(s.clone(), move |db| {
            let Some(caller) = manager_for_session(db, &sid)? else {
                return Ok((json!({"state": "not_handed", "reason": "not a manager chat"}), None));
            };
            let (handed, paused_now) = hand_needs(db, &caller, &card_id, &from, &ask, urgent, now)?;
            Ok((handed, paused_now.then(|| (caller.session_id.clone(), super::message_assistant::sender_title(db, &caller)))))
        })
        .await?;
        if let Some((sid, title)) = paused {
            super::pairs::file_pause_card(s, (&sid, &title), (super::pairs::ASSISTANT, "PPM Assistant")).await;
        }
        if via_assistant["state"] == "handed" {
            super::wake_source::schedule(s);
        }
        handed = via_assistant;
    }
    if record_on_card {
        let (card_id, value) = (card.to_owned(), handed.to_string());
        // The hand-off happened (or not) whatever this write does: a failure to note it on the card is logged only.
        if let Err(e) = api::db(s.clone(), move |db| {
            db.execute(
                "UPDATE assistant_cards SET payload_json=json_set(CASE WHEN json_valid(payload_json) THEN payload_json ELSE '{}' END,'$.handedTo',json(?2)) WHERE id=?1",
                rusqlite::params![card_id, value],
            )?;
            Ok(())
        })
        .await
        {
            log_warn!("ai-messages", "card {card}: the hand-off could not be noted on it: {}", e.1);
        }
    }
    if record_on_card {
        crate::assistant::card_reply_service::announce(s, card).await;
    }
    Ok(handed)
}

/// The card id a successful `report_to_assistant` answered, read from its text result.
pub(crate) fn card_id_of(result: &Value) -> Option<String> {
    let text = result["content"][0]["text"].as_str()?;
    let v: Value = serde_json::from_str(text).ok()?;
    v["cardId"].as_str().map(str::to_owned)
}

/// The tool result with `handedTo` added to its JSON text (a text that is not JSON gets a second line).
pub(crate) fn with_handed(mut result: Value, handed: &Value) -> Value {
    let Some(text) = result["content"][0]["text"].as_str().map(str::to_owned) else { return result };
    let new_text = match serde_json::from_str::<Value>(&text) {
        Ok(mut v) if v.is_object() => {
            v["handedTo"] = handed.clone();
            v.to_string()
        }
        _ => format!("{text}\nhandedTo: {handed}"),
    };
    result["content"][0]["text"] = json!(new_text);
    result
}

/// `report_to_assistant` with `needs`: checked first, filed, then handed over.
pub(crate) async fn report_to_assistant(s: Server, session: String, raw: Value) -> Result<Value, Failure> {
    let kind = raw["kind"].as_str().unwrap_or("").to_owned();
    let kind_ok = if !NEEDS_KINDS.contains(&kind.as_str()) {
        Err("`needs` goes only with needs_decision, urgent or failed".to_owned())
    } else if raw.get("update").is_some_and(|u| !u.is_null()) {
        Err("`needs` does not go with `update`; file it on a new card or with report_reply".to_owned())
    } else {
        Ok(())
    };
    let needs = match check(&s, &session, &raw, kind_ok).await {
        Ok(n) => n,
        Err(e) => return Ok(text_result(&e, true)),
    };
    let mut args = raw;
    if let Some(o) = args.as_object_mut() {
        o.remove("needs");
    }
    // The hand-off names the card, so a report that carries one is never held in the series queue.
    let out = if needs.is_some() {
        crate::assistant::report_tools::call_report_now(s.clone(), session.clone(), args).await?
    } else {
        crate::assistant::report_tools::call_report(s.clone(), session.clone(), args).await?
    };
    let (Some((from, ask)), false) = (needs, out["isError"] == true) else { return Ok(out) };
    let Some(card) = card_id_of(&out) else { return Ok(out) };
    let handed = hand(&s, &session, &card, from, ask, kind == "urgent", true).await;
    Ok(with_handed(out, &handed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handed_to_joins_the_json_text_of_a_result() {
        let r = json!({"content":[{"type":"text","text":"{\"cardId\":\"c1\",\"kind\":\"failed\"}"}]});
        assert_eq!(card_id_of(&r).as_deref(), Some("c1"));
        let out = with_handed(r, &json!({"state":"handed"}));
        let v: Value = serde_json::from_str(out["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(v["handedTo"]["state"], "handed");
        assert_eq!(v["cardId"], "c1");
        let plain = with_handed(json!({"content":[{"type":"text","text":"filed"}]}), &json!({"state":"handed"}));
        assert!(plain["content"][0]["text"].as_str().unwrap().starts_with("filed\nhandedTo:"));
        assert_eq!(card_id_of(&json!({"content":[{"text":"no"}]})), None);
    }
}
