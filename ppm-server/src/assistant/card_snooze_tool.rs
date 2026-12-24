//! `card_snooze` on the PPM Assistant's MCP endpoint: snooze waiting cards for the user, or bring snoozed ones back.
//!
//! Protection:
//! - Snoozing: direct, only in a turn the user spoke in. A snooze answers nothing and Show now undoes it, so no card
//!   asks; but a turn PPM started on its own never hides the user's cards. A card that expires before the time is
//!   always refused: letting an approval expire unseen is the user's own choice, made on the card in PPM or Telegram.
//! - Bringing back (`unsnooze`): direct, in any turn: it only shows the user their cards again.
use super::card_snooze_service::{self, Ask};
use super::card_store;
use crate::Server;
use serde_json::{json, Value};

/// The tool's name on `/api/assistant-mcp`.
pub(crate) const TOOL: &str = "card_snooze";

/// The most cards one call takes.
const MAX_CARDS: usize = 20;

const NOT_USER_TURN: &str = "Only in a turn the user spoke in: PPM started this turn and the user has not written in it. Tell the user which cards wait and let them say when to be reminded.";

/// Whole ids, or their first 8 characters, as `chats_attention` and `card_lookup` show them.
fn card_refs(args: &Value) -> Result<Vec<String>, String> {
    let refs: Vec<String> = args["cards"]
        .as_array()
        .ok_or("`cards` is a list of card ids (whole, or their first 8 characters)")?
        .iter()
        .filter_map(|v| v.as_str().map(|s| s.trim().to_lowercase()))
        .filter(|s| !s.is_empty())
        .collect();
    if refs.is_empty() || refs.len() > MAX_CARDS {
        return Err(format!("Name 1 to {MAX_CARDS} cards in `cards`."));
    }
    Ok(refs)
}

/// `until` as an ISO 8601 time with an offset ("2026-12-25T19:00:00+00:00"), or ms.
fn until_of(args: &Value) -> Result<Option<i64>, String> {
    match &args["until"] {
        Value::Null => Ok(None),
        Value::Number(n) => n.as_i64().map(Some).ok_or_else(|| "`until` must be a time".into()),
        Value::String(s) => s
            .parse::<jiff::Timestamp>()
            .map(|t| Some(t.as_millisecond()))
            .map_err(|_| "`until` must be an ISO 8601 time with its offset, e.g. 2026-12-25T19:00:00+00:00".into()),
        _ => Err("`until` must be a time".into()),
    }
}

/// The one card a reference names.
async fn resolve(s: &Server, reference: &str) -> Result<String, String> {
    let r = reference.to_owned();
    let found = crate::api::db(s.clone(), move |db| Ok(card_store::list_with_id_prefix(db, &r, 2)?)).await.map_err(|e| e.1)?;
    match found.as_slice() {
        [one] => Ok(one["id"].as_str().unwrap_or_default().to_owned()),
        [] => Err(format!("No card starts with {reference}.")),
        _ => Err(format!("More than one card starts with {reference}; give more of its id.")),
    }
}

pub(crate) async fn call(s: &Server, caller: &str, args: &Value) -> Result<Value, String> {
    let refs = card_refs(args)?;
    let unsnooze = args["unsnooze"] == true;
    let until = until_of(args)?;
    let choice = args["choice"].as_str().filter(|c| !c.is_empty()).map(str::to_owned);
    if !unsnooze {
        let self_id = s.chats.assistant_canonical(caller);
        if !s.assistant_provenance.user_spoke_in_turn(&self_id) {
            return Err(NOT_USER_TURN.into());
        }
        if choice.is_some() == until.is_some() {
            // Show the times the first card is offered, so the next call can name one.
            let first = resolve(s, &refs[0]).await?;
            let offered = card_snooze_service::choices_for(s, &first).await.map(|(c, _, _)| c).unwrap_or_default();
            let list: Vec<String> = offered.iter().map(|c| format!("{} ({}, {})", c.id, c.label, c.detail)).collect();
            return Err(format!("Give `choice` or `until`, not both. Offered now: {}.", list.join("; ")));
        }
    }
    let (mut done, mut refused) = (Vec::new(), Vec::new());
    for reference in &refs {
        let id = match resolve(s, reference).await {
            Ok(id) => id,
            Err(error) => {
                refused.push(json!({"card": reference, "error": error}));
                continue;
            }
        };
        let result = if unsnooze {
            card_snooze_service::unsnooze_card(s, &id).await
        } else {
            let ask = Ask { choice: choice.clone(), until, rev: None, confirm_past_deadline: false, by: "assistant", channel: "chat" };
            card_snooze_service::snooze_card(s, &id, ask).await
        };
        match result {
            Ok(card) => done.push(row(&card)),
            Err(r) => {
                let error = match r.expires_at {
                    Some(at) => format!(
                        "It expires at {} (before that time) and is refused then. Snoozing past its deadline is the user's own choice: tell them, and they can do it on the card in PPM or on Telegram, or pick a time before (choice before_deadline).",
                        crate::design_crud::jsdate::iso(at)
                    ),
                    None => r.error,
                };
                refused.push(json!({"card": id, "error": error, "expiresAt": r.expires_at}));
            }
        }
    }
    let mut out = json!({
        "refused": refused,
        "note": if unsnooze {
            "Brought back cards wait in Waiting on you again, on top. Nothing rang on Telegram."
        } else {
            "Snoozed cards answer nothing: the chats that asked keep waiting. They leave Waiting on you and its counts, and come back on top at their time, ringing on Telegram again. The user can bring any back with Show now, or call card_snooze with unsnooze."
        },
    });
    out[if unsnooze { "broughtBack" } else { "snoozed" }] = json!(done);
    Ok(out)
}

/// A card as the answer names it, with its time read in the user's zone.
fn row(card: &Value) -> Value {
    let mut row = card_snooze_service::snoozed_row(card);
    if let Some(until) = card["snoozedUntil"].as_i64() {
        row["untilIso"] = json!(crate::design_crud::jsdate::iso(until));
    }
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_arguments_are_read_strictly() {
        assert!(card_refs(&json!({})).is_err());
        assert!(card_refs(&json!({"cards": []})).is_err());
        assert_eq!(card_refs(&json!({"cards": ["ABCDEF12", " "]})).unwrap(), ["abcdef12"]);
        assert_eq!(until_of(&json!({"until": "2026-12-25T19:00:00+00:00"})).unwrap(), Some(1_798_225_200_000));
        assert_eq!(until_of(&json!({"until": 5})).unwrap(), Some(5));
        assert!(until_of(&json!({"until": "tonight"})).is_err());
        assert_eq!(until_of(&json!({})).unwrap(), None);
    }
}
