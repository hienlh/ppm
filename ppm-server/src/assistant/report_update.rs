//! `report_update`: a manager rewrites one of its own decision cards still waiting on the user, instead of filing another
//! card about the same matter. During an incident each "reminder" used to be a new urgent card, and the user had to read
//! them all to find the one in force.
//!
//! The card keeps its id, kind and place; what the call names (title, body, options, the OK's `does`) is replaced and the
//! rest kept. Its version (`payload.rev`) goes up by one, so a press on a button drawn for the old version is refused
//! (`card_actions::stale_press`); the Telegram copies are edited in place with fresh buttons and one short line under them
//! rings once (`card_relay::Relay::updated`). The same field rules and button check as `report_to_assistant` apply.
use super::{
    card_store,
    report_tools::{
        assistant_settings, button_check, clean_card_body, with_note, ButtonCheck, clean_card_title, collapse_ws, field_error, find_card_any_state,
        manager_for_session, owns_card_as_manager, stored_multiple, stored_options, CARD_OPTION_DOES_MAX, NOT_A_MANAGER, REPORT_BODY_MAX,
    },
    telegram::card_format::{js_space, prefix, units},
};
use crate::{
    api::{self, Failure},
    mcp_http::text_result,
    Server,
};
use rusqlite::params;
use serde_json::{json, Map, Value};

pub const REPORT_UPDATE_TOOL: &str = "report_update";
pub const UPDATE_REASON_MAX: usize = 200;
const UPDATABLE_KINDS: [&str; 2] = ["needs_decision", "urgent"];
const CHANGEABLE: [&str; 9] = ["title", "body", "options", "does", "irreversible", "multiple", "min", "max", "effects"];

/// Why the call is refused before any card is looked at, or `None`.
pub fn update_args_error(args: &Map<String, Value>) -> Option<String> {
    if let Some(extra) = args.keys().find(|k| !matches!(k.as_str(), "card" | "reason") && !CHANGEABLE.contains(&k.as_str())) {
        return Some(format!("Unknown field `{}`.", prefix(extra, 40)));
    }
    if !args.get("card").and_then(Value::as_str).is_some_and(|c| !c.trim_matches(js_space).is_empty()) {
        return Some("`card` is the id of your open card to update (the whole id, or its first 8 characters).".into());
    }
    if !args
        .get("reason")
        .and_then(Value::as_str)
        .is_some_and(|r| !r.trim_matches(js_space).is_empty() && units(r) <= UPDATE_REASON_MAX)
    {
        return Some(format!(
            "`reason` is required: what changed, in a few words the user reads under the card (at most {UPDATE_REASON_MAX} characters)."
        ));
    }
    if !CHANGEABLE.iter().any(|k| args.contains_key(*k)) {
        return Some("Name at least one of `title`, `body`, `options`, `does` or `irreversible` to change.".into());
    }
    None
}

/// The card's report fields as `report_to_assistant` would take them, with the update's laid over: the whole card the
/// update leaves, checked by the same `field_error`.
pub fn merged_report(card: &Value, update: &Map<String, Value>) -> Map<String, Value> {
    let payload = &card["payload"];
    let mut args = Map::new();
    args.insert("kind".into(), card["kind"].clone());
    args.insert("title".into(), card["title"].clone());
    if card["body"].as_str().is_some_and(|b| !b.is_empty()) {
        args.insert("body".into(), card["body"].clone());
    }
    if let Some(d) = payload["draft"].as_object() {
        args.insert("draft".into(), json!({"to": d.get("to").cloned().unwrap_or(Value::Null), "text": d.get("text").cloned().unwrap_or(Value::Null)}));
    }
    if let Some(options) = payload["options"].as_array().filter(|o| !o.is_empty()) {
        let list: Vec<Value> = options
            .iter()
            .map(|o| {
                let mut item = json!({"id": o["id"], "label": o["label"]});
                if let Some(d) = o["description"].as_str() {
                    item["does"] = json!(d);
                }
                if o["irreversible"] == true {
                    item["irreversible"] = json!(true);
                }
                // Kept as the manager named them, and checked again against the settings as they are now.
                if let Some(effects) = super::card_effects::as_args(&o["effects"]) {
                    item["effects"] = effects;
                }
                item
            })
            .collect();
        args.insert("options".into(), Value::Array(list));
        // A multi-select card stays one unless the update says otherwise: new options without `multiple` keep the limits only
        // when `min`/`max` still fit, which `field_error` then checks on the merged card.
        if payload["multiple"] == true {
            args.insert("multiple".into(), json!(true));
            args.insert("min".into(), payload["min"].clone());
            args.insert("max".into(), payload["max"].clone());
        }
    } else {
        if let Some(does) = payload["does"].as_str() {
            args.insert("does".into(), json!(does));
        }
        if payload["irreversible"] == true {
            args.insert("irreversible".into(), json!(true));
        }
        if let Some(effects) = super::card_effects::as_args(&payload["effects"]) {
            args.insert("effects".into(), effects);
        }
    }
    for key in CHANGEABLE {
        if let Some(v) = update.get(key) {
            args.insert(key.into(), v.clone());
        }
    }
    // Turning `multiple` off drops the limits the card carried (limits the update itself names are left to be refused).
    if args.get("multiple") != Some(&json!(true)) {
        for key in ["min", "max"] {
            if !update.contains_key(key) {
                args.remove(key);
            }
        }
    }
    // New options take the place of the OK: what the old OK did no longer applies.
    if update.contains_key("options") && !update.contains_key("effects") {
        args.remove("effects");
    }
    if update.contains_key("options") && !update.contains_key("does") {
        args.remove("does");
        if !update.contains_key("irreversible") {
            args.remove("irreversible");
        }
    }
    args
}

/// The card's new title, body and payload: the merged report applied to what the card already holds (draft, images,
/// files, links stay), its version one up.
fn rewritten(card: &Value, merged: &Map<String, Value>, reason: &str, now: i64) -> (String, String, Value) {
    let title = clean_card_title(merged.get("title").and_then(Value::as_str).unwrap_or(""), "Report");
    let body = merged.get("body").and_then(Value::as_str).map(|b| clean_card_body(b, REPORT_BODY_MAX)).unwrap_or_default();
    let mut payload = card["payload"].as_object().cloned().unwrap_or_default();
    payload.remove("options");
    payload.remove("does");
    payload.remove("irreversible");
    payload.remove("multiple");
    payload.remove("min");
    payload.remove("max");
    if let Some(options) = merged.get("options").and_then(Value::as_array) {
        payload.insert("options".into(), Value::Array(stored_options(options.as_slice())));
        if let Some((min, max)) = stored_multiple(merged, options.len()) {
            payload.insert("multiple".into(), json!(true));
            payload.insert("min".into(), json!(min));
            payload.insert("max".into(), json!(max));
        }
    } else {
        if let Some(does) = merged.get("does").and_then(Value::as_str) {
            let does = clean_card_body(&collapse_ws(does), CARD_OPTION_DOES_MAX);
            if !does.is_empty() {
                payload.insert("does".into(), json!(does));
            }
        }
        if merged.get("irreversible") == Some(&json!(true)) {
            payload.insert("irreversible".into(), json!(true));
        }
    }
    let rev = payload.get("rev").and_then(Value::as_i64).unwrap_or(0) + 1;
    payload.insert("rev".into(), json!(rev));
    payload.insert("updatedAt".into(), json!(now));
    payload.insert("updateNote".into(), json!(clean_card_body(&collapse_ws(reason), UPDATE_REASON_MAX)));
    (title, body, Value::Object(payload))
}

/// `report_update`, with one log line saying what came of it.
pub(crate) async fn call_update(s: Server, session_id: String, raw_args: Value) -> Result<Value, Failure> {
    let out = call_update_inner(s, session_id.clone(), raw_args).await;
    match &out {
        Ok(v) if v["isError"] == true => plog!(Info, "assistant-cards", &session_id, "report_update refused: {}", crate::mcp_http::outcome_line(v)),
        Ok(v) => plog!(Info, "assistant-cards", &session_id, "report_update: {}", crate::mcp_http::outcome_line(v)),
        Err(e) => plog!(Warn, "assistant-cards", &session_id, "report_update failed: {}", e.1),
    }
    out
}

enum Found {
    Refused(String),
    Card(Box<Value>, Map<String, Value>, String),
}

async fn call_update_inner(s: Server, session_id: String, raw_args: Value) -> Result<Value, Failure> {
    let update = raw_args.as_object().cloned().unwrap_or_default();
    if let Some(err) = update_args_error(&update) {
        return Ok(text_result(&err, true));
    }
    let reference = update["card"].as_str().unwrap_or("").to_owned();
    let sid = session_id.clone();
    let upd = update.clone();
    let (found, assistant) = api::db(s.clone(), move |db| {
        let assistant = assistant_settings(db);
        let Some(caller) = manager_for_session(db, &sid)? else {
            return Ok((Found::Refused(NOT_A_MANAGER.into()), assistant));
        };
        let card = match find_card_any_state(db, &reference) {
            Ok(card) => card,
            Err("ambiguous") => return Ok((Found::Refused("Several of your cards start with those characters: pass the whole id.".into()), assistant)),
            Err(_) => return Ok((Found::Refused(format!("No card {} found.", prefix(&reference, 40))), assistant)),
        };
        if !owns_card_as_manager(&caller.project_key, &card) {
            return Ok((Found::Refused("That card is not one of this chat's reports.".into()), assistant));
        }
        if !UPDATABLE_KINDS.contains(&card["kind"].as_str().unwrap_or("")) {
            return Ok((Found::Refused("Only needs_decision and urgent cards are updated in place; report done or failed afresh.".into()), assistant));
        }
        if card["status"] != "open" {
            return Ok((Found::Refused("That card no longer waits (the user answered it, or it was dismissed or withdrawn): file a new report instead.".into()), assistant));
        }
        let merged = merged_report(&card, &upd);
        Ok((Found::Card(Box::new(card), merged, caller.project_key), assistant))
    })
    .await?;
    let (card, merged, project_key) = match found {
        Found::Refused(msg) => return Ok(text_result(&msg, true)),
        Found::Card(card, merged, key) => (*card, merged, key),
    };
    if let Some(err) = field_error(&merged) {
        return Ok(text_result(&format!("Not updated: {err}"), true));
    }
    // The fixed-rule card check a new card gets, on the card as it will read after the rewrite: a decision card can be
    // sent back, an urgent one is rewritten at once and the manager told what to fix.
    let lint_note = match super::card_lint::gate(&merged, &session_id, &assistant, jiff::Timestamp::now().as_millisecond()) {
        super::card_lint::Gate::Refuse(refusal) => return Ok(text_result(&refusal.replacen("Not filed:", "Not updated:", 1), true)),
        super::card_lint::Gate::File(note) => note,
    };
    let buttons_changed = ["options", "does", "irreversible", "title", "multiple", "min", "max"].iter().any(|k| update.contains_key(*k));
    let mut check_note = None;
    if buttons_changed {
        match button_check(&s, &merged, &project_key, &format!("update\n{}", card["id"].as_str().unwrap_or("")), &assistant).await {
            ButtonCheck::Refuse(refusal) => return Ok(text_result(&refusal, true)),
            ButtonCheck::FileWithNote(note) => check_note = Some(note),
            ButtonCheck::File => {}
        }
    }
    let reason = update["reason"].as_str().unwrap_or("").to_owned();
    let now = jiff::Timestamp::now().as_millisecond();
    let id = card["id"].as_str().unwrap_or("").to_owned();
    let (title, body, payload) = rewritten(&card, &merged, &reason, now);
    let rev = payload["rev"].as_i64().unwrap_or(1);
    let id_db = id.clone();
    let after = api::db(s.clone(), move |db| {
        // The settings a choice or the OK changes, checked again against the catalog as it is now.
        let mut payload = payload.as_object().cloned().unwrap_or_default();
        if let Err(refusal) = super::card_effects::attach(db, &merged, &mut payload) {
            return Ok(Err(refusal));
        }
        // Compare-and-set on the card still open: an answer that landed meanwhile wins, and nothing is rewritten.
        let changed = db.execute(
            "UPDATE assistant_cards SET title=?1, body=?2, payload_json=?3, updated_at=?4 WHERE id=?5 AND status='open'",
            params![title, body, Value::Object(payload).to_string(), now, id_db],
        )?;
        if changed != 1 {
            return Ok(Ok(None));
        }
        // An urgent card the user snoozed comes back with its new version: it rings again rather than staying hidden.
        let after = card_store::read(db, &id_db)?;
        if after.as_ref().is_some_and(super::card_snooze::wakes_on_update) {
            if let Some(back) = super::card_snooze::resurface_now(db, &id_db, now)? {
                return Ok(Ok(Some((back, true))));
            }
        }
        Ok(Ok(after.map(|a| (a, false))))
    })
    .await?;
    let after = match after {
        Ok(after) => after,
        Err(refusal) => return Ok(text_result(&format!("Not updated: {refusal}"), true)),
    };
    let Some((after, woke)) = after else {
        return Ok(text_result("Not updated: the user answered that card a moment ago. Read their answer before anything else.", true));
    };
    if woke {
        card_store::announce(&s, &after, true, "resurfaced").await;
    } else {
        card_store::announce(&s, &after, false, "updated").await;
    }
    let mut out = json!({"cardId": id, "rev": rev, "note": "Updated in place: the user sees one card for this matter, in its new version, and was told once. A press on the old buttons is refused."});
    if after["okOffered"] != true && (after["payload"]["options"].is_array() || after["payload"]["draft"].is_object()) {
        out["note"] = json!(format!("{} {}", out["note"].as_str().unwrap_or(""), super::report_tools::CHOICES_NOT_PRESSABLE_NOTE));
    }
    let mut body = out.to_string();
    for note in [check_note.as_deref(), lint_note.as_deref()].into_iter().flatten() {
        body = with_note(&body, note);
    }
    Ok(text_result(&body, false))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card() -> Value {
        json!({"id":"c1","kind":"urgent","title":"Site down","body":"Old","status":"open",
            "payload":{"options":[{"id":"back","label":"Restore yesterday's release","description":"Puts 1.4 back now; down ~30 min","irreversible":true},{"id":"wait","label":"Keep fixing forward","description":"Stays on 1.5; we patch within the hour"}],"images":["x"],"rev":2}})
    }

    #[test]
    fn refuses_calls_that_change_nothing_or_say_no_reason() {
        let a = |v: Value| update_args_error(v.as_object().unwrap());
        assert!(a(json!({"reason":"x","title":"t"})).unwrap().contains("`card`"));
        assert!(a(json!({"card":"c1","title":"t"})).unwrap().contains("`reason` is required"));
        assert!(a(json!({"card":"c1","reason":"x"})).unwrap().contains("at least one"));
        assert!(a(json!({"card":"c1","reason":"x","kind":"done"})).unwrap().contains("Unknown field `kind`"));
        assert_eq!(a(json!({"card":"c1","reason":"Status at 19:10","body":"New"})), None);
    }

    #[test]
    fn the_rewritten_card_is_checked_like_a_new_one() {
        use crate::assistant::card_lint::{gate, Gate};
        let decision = json!({"id":"c2","kind":"needs_decision","title":"Pex: bản Mac","body":"Old","status":"open","payload":{"rev":1}});
        // A decision card rewritten to a title that says nothing to do and has no buttons is sent back.
        let bad = merged_report(&decision, json!({"title":"Pex: cửa sổ WireGuard đang chặn team bấm chuột thử game"}).as_object().unwrap());
        assert!(matches!(gate(&bad, "update-lint-decision", &json!({}), 1_000), Gate::Refuse(_)));
        let good = merged_report(&decision, json!({"title":"Anh mở khoá màn hình máy test giúp em?"}).as_object().unwrap());
        assert_eq!(gate(&good, "update-lint-decision", &json!({}), 2_000), Gate::File(None));
        // An urgent card is rewritten at once, with what to fix.
        let urgent = json!({"id":"c3","kind":"urgent","title":"Prod chậm","body":"Old","status":"open","payload":{"rev":1}});
        let merged = merged_report(&urgent, json!({"title":"Prod DB đang chậm, em đang xem tiếp"}).as_object().unwrap());
        assert!(matches!(gate(&merged, "update-lint-urgent", &json!({}), 3_000), Gate::File(Some(note)) if note.contains("`report_update`")));
    }

    #[test]
    fn the_merged_card_keeps_what_the_update_leaves_and_passes_the_same_rules() {
        let merged = merged_report(&card(), json!({"body":"Now 19:10: DB restored"}).as_object().unwrap());
        assert_eq!(merged["kind"], "urgent");
        assert_eq!(merged["title"], "Site down");
        assert_eq!(merged["options"][0]["does"], "Puts 1.4 back now; down ~30 min");
        assert_eq!(merged["options"][0]["irreversible"], true);
        assert_eq!(field_error(&merged), None);
        // New options without `does` are refused like a new report.
        let bad = merged_report(&card(), json!({"options":[{"id":"a","label":"A"},{"id":"b","label":"B"}]}).as_object().unwrap());
        assert!(field_error(&bad).unwrap().contains("needs `does`"));
        // Options are replaced by another list, never by something else.
        let ok = merged_report(&card(), json!({"options":null}).as_object().unwrap());
        assert!(field_error(&ok).unwrap().contains("2 to 6 choices"));
    }

    #[test]
    fn the_rewrite_bumps_the_version_keeps_the_rest_and_records_why() {
        let merged = merged_report(&card(), json!({"title":"Site down: restoring","options":[{"id":"go","label":"Restore 1.4","does":"Puts 1.4 back now; down ~30 min","irreversible":true},{"id":"no","label":"Patch 1.5","does":"Keeps 1.5 up; patch by 20:00"}]}).as_object().unwrap());
        let (title, body, payload) = rewritten(&card(), &merged, " Restore ready  at 19:10 ", 5);
        assert_eq!(title, "Site down: restoring");
        assert_eq!(body, "Old");
        assert_eq!(payload["rev"], 3);
        assert_eq!(payload["updatedAt"], 5);
        assert_eq!(payload["updateNote"], "Restore ready at 19:10");
        assert_eq!(payload["images"], json!(["x"]), "what the update does not name stays");
        assert_eq!(payload["options"][0], json!({"id":"go","label":"Restore 1.4","description":"Puts 1.4 back now; down ~30 min","irreversible":true}));
        assert!(payload["options"][1].get("irreversible").is_none());
    }
}
