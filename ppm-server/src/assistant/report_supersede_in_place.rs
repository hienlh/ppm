//! A report whose `supersedes` names a card of the same chat still waiting on the user, of the same kind, rewrites that
//! card in place (`report_update`) instead of filing a new card and withdrawing the old one.
//!
//! Managers answered "this replaces that" by filing a new card: in the two weeks to 24/12/2026, 1,150 of 3,077 decision
//! cards replaced an earlier card, against 28 updates in place, so the user got a new card (and a new ring) for a matter
//! they already had in front of them (ppm/343). Now the card keeps its id and place, its version goes up by one, its
//! Telegram copies are edited and ring once, and a press on the old buttons is refused, as `report_update` does.
//!
//! Only when nothing would be lost: the new report carries no draft, images, files, chat link or task, and the card it
//! replaces carries none either, so the rewrite is the whole card. Anything else, or a card the user already answered or
//! that was withdrawn, keeps the old way: a new card, and the old ones withdrawn as replaced by it. When `supersedes`
//! names several cards, the newest one that qualifies is rewritten and the others are withdrawn as replaced by it.
use super::{
    card_store,
    report_tools::{find_card_any_state, owns_card_as_manager, withdraw_refs, ManagerRow, UPDATE_DEFAULT_REASON},
};
use rusqlite::Connection;
use serde_json::{Map, Value};

/// Kinds `report_update` rewrites.
const KINDS: [&str; 2] = ["needs_decision", "urgent"];
/// The fields a report may carry and still be a rewrite of a card: what `report_update` changes, and `supersedes`.
const FIELDS: [&str; 11] = ["kind", "title", "body", "options", "does", "irreversible", "multiple", "min", "max", "effects", "supersedes"];
/// What a card's payload may hold that a rewrite would keep without the new report naming it (a report's `chat` and
/// `task` are stored as `aboutChat` and `aboutTask`).
const KEPT_BY_A_REWRITE: [&str; 5] = ["draft", "images", "files", "aboutChat", "aboutTask"];
/// The reason the user reads under a card rewritten this way.
pub(crate) const REASON: &str = UPDATE_DEFAULT_REASON;

/// The card to rewrite in place and the other cards `supersedes` names, or `None` when the report must be filed anew.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct InPlace {
    pub target: String,
    pub others: Vec<String>,
}

/// Whether the report itself can be a rewrite: a decision or urgent card naming only what a rewrite changes.
pub(crate) fn report_qualifies(args: &Map<String, Value>) -> bool {
    KINDS.contains(&args.get("kind").and_then(Value::as_str).unwrap_or(""))
        && args.contains_key("supersedes")
        && args.keys().all(|k| FIELDS.contains(&k.as_str()))
}

/// Whether `card` is one this report can rewrite: the caller's project, still open, the same kind, holding nothing a
/// rewrite would carry over unasked, and asking the same way (choices or an OK, one choice or several). A rewrite keeps
/// what the report leaves out, so a report that turns choices into an OK, or drops the OK's settings changes, is filed
/// anew instead.
fn card_qualifies(card: &Value, project_key: &str, args: &Map<String, Value>) -> bool {
    let payload = &card["payload"];
    let held = |v: &Value| !(v.is_null() || v.as_array().is_some_and(Vec::is_empty));
    let has_options = |v: Option<&Value>| v.and_then(Value::as_array).is_some_and(|o| !o.is_empty());
    owns_card_as_manager(project_key, card)
        && card["status"] == "open"
        && card["kind"] == args.get("kind").cloned().unwrap_or(Value::Null)
        && payload["queued"] != true
        && KEPT_BY_A_REWRITE.iter().all(|k| payload.get(*k).is_none_or(|v| !held(v)))
        && has_options(payload.get("options")) == has_options(args.get("options"))
        && (payload["multiple"] == true) == (args.get("multiple") == Some(&Value::Bool(true)))
        && (!held(&payload["effects"]) || args.contains_key("effects"))
}

/// The card to rewrite: the newest card `supersedes` names that qualifies, the rest of the names kept for withdrawal.
pub(crate) fn plan(db: &Connection, caller: &ManagerRow, args: &Map<String, Value>) -> Option<InPlace> {
    if !report_qualifies(args) {
        return None;
    }
    let refs = withdraw_refs(args.get("supersedes"), "supersedes").ok()?;
    // A name no card has is refused with the cards that do wait, on the old way.
    if refs.iter().any(|r| find_card_any_state(db, r).is_err()) {
        return None;
    }
    let target = refs
        .iter()
        .filter_map(|r| find_card_any_state(db, r).ok())
        .filter(|card| card_qualifies(card, &caller.project_key, args))
        .max_by_key(|card| card["createdAt"].as_i64().unwrap_or(0))?;
    let id = target["id"].as_str()?.to_owned();
    let others = refs
        .into_iter()
        .filter(|r| find_card_any_state(db, r).ok().and_then(|c| c["id"].as_str().map(str::to_owned)).as_deref() != Some(id.as_str()))
        .collect();
    Some(InPlace { target: id, others })
}

/// The `report_update` call that rewrites `target` with the report's fields. The body is always named (empty when the
/// report has none) and so is an OK's `irreversible`, so nothing of the old card's words stays under the new title.
pub(crate) fn update_call(target: &str, args: &Map<String, Value>) -> Value {
    let mut update = Map::new();
    update.insert("card".into(), Value::String(target.to_owned()));
    update.insert("reason".into(), Value::String(REASON.to_owned()));
    for key in ["title", "body", "options", "does", "irreversible", "multiple", "min", "max", "effects"] {
        if let Some(v) = args.get(key) {
            update.insert(key.into(), v.clone());
        }
    }
    update.entry("body").or_insert_with(|| Value::String(String::new()));
    if !args.contains_key("options") {
        update.entry("irreversible").or_insert(Value::Bool(false));
    }
    Value::Object(update)
}

/// Whether the card is still open: a rewrite refused because the user answered meanwhile falls back to filing anew.
pub(crate) fn still_open(db: &Connection, id: &str) -> bool {
    card_store::read(db, id).ok().flatten().is_some_and(|c| c["status"] == "open")
}

/// The note the manager reads when its report became a rewrite.
pub(crate) fn note(target: &str, replaced: Option<&str>) -> String {
    let mut note = format!(
        "Filed as a new version of card {target}, which `supersedes` named and which still waited on the user: the user sees one card for this matter, with these words and buttons, and was told once. Its id stays {target}."
    );
    if let Some(list) = replaced {
        note.push_str(&format!("\n\nOther cards it replaces:\n{list}"));
    }
    note
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn args(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn only_a_decision_or_urgent_report_naming_what_a_rewrite_changes_qualifies() {
        let base = json!({"kind":"needs_decision","title":"Pick a host","options":[{"id":"a","label":"A","does":"Uses A now"},{"id":"b","label":"B","does":"Uses B now"}],"supersedes":["c1"]});
        assert!(report_qualifies(&args(base.clone())));
        let mut urgent = base.clone();
        urgent["kind"] = json!("urgent");
        assert!(report_qualifies(&args(urgent)));
        for (key, value) in [("kind", json!("done")), ("draft", json!({"to":"#x","text":"y"})), ("images", json!(["i"])), ("files", json!(["f"])), ("chat", json!("s1")), ("task", json!("ppm/1"))] {
            let mut v = base.clone();
            v[key] = value;
            assert!(!report_qualifies(&args(v)), "{key}");
        }
        let mut none = base;
        none.as_object_mut().unwrap().remove("supersedes");
        assert!(!report_qualifies(&args(none)));
    }

    #[test]
    fn a_card_holding_what_a_rewrite_would_keep_is_not_rewritten() {
        let card = |payload: Value| json!({"id":"c1","kind":"needs_decision","status":"open","projectKey":"/p","sessionId":"mgr","payload":payload});
        let ok = args(json!({"kind":"needs_decision","title":"T","does":"Merges now","supersedes":["c1"]}));
        let choices = args(json!({"kind":"needs_decision","title":"T","options":[{"id":"a","label":"A","does":"A now"},{"id":"b","label":"B","does":"B now"}],"supersedes":["c1"]}));
        let two = json!([{"id":"x","label":"X"},{"id":"y","label":"Y"}]);
        assert!(card_qualifies(&card(json!({"projectName":"demo"})), "/p", &ok));
        assert!(card_qualifies(&card(json!({"images":[]})), "/p", &ok), "an empty list holds nothing");
        assert!(!card_qualifies(&card(json!({"draft":{"to":"a","text":"b"}})), "/p", &ok));
        assert!(!card_qualifies(&card(json!({"files":[{"id":"f"}]})), "/p", &ok));
        assert!(!card_qualifies(&card(json!({"aboutTask":{"number":1}})), "/p", &ok));
        assert!(!card_qualifies(&card(json!({"aboutChat":{"sessionId":"s"}})), "/p", &ok));
        assert!(!card_qualifies(&card(json!({"queued":true})), "/p", &ok));
        let mut urgent = ok.clone();
        urgent.insert("kind".into(), json!("urgent"));
        assert!(!card_qualifies(&card(json!({})), "/p", &urgent), "another kind");
        assert!(!card_qualifies(&card(json!({})), "/other", &ok), "another project's card");
        assert!(!card_qualifies(&card(json!({"byAssistant":true})), "/p", &ok), "the Assistant's own card");
        let mut answered = card(json!({}));
        answered["status"] = json!("answered");
        assert!(!card_qualifies(&answered, "/p", &ok));
        // Asking the same way: choices for choices, an OK for an OK, several for several.
        assert!(card_qualifies(&card(json!({"options": two})), "/p", &choices));
        assert!(!card_qualifies(&card(json!({"options": two})), "/p", &ok), "choices turned into an OK are filed anew");
        assert!(!card_qualifies(&card(json!({"does":"Old"})), "/p", &choices), "an OK turned into choices too");
        assert!(!card_qualifies(&card(json!({"options": two, "multiple": true, "min": 1, "max": 2})), "/p", &choices));
        // An OK that changes settings is not rewritten by a report that drops them.
        assert!(!card_qualifies(&card(json!({"does":"Old","effects":[{"key":"k"}]})), "/p", &ok));
    }

    const OLD: &str = "00000000-0000-4000-8000-0000000000a1";
    const OLDER: &str = "00000000-0000-4000-8000-0000000000a0";

    fn rig() -> (tempfile::TempDir, crate::Server) {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        let db = crate::storage::open_db_file(&s.home, &s.db_file, Some(s.db_id)).unwrap();
        db.execute_batch(
            "INSERT INTO projects(path,name,sort_order) VALUES('/p/demo','demo',0);
             INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at)
                 VALUES('/p/demo','/p/demo','mgr-1','claude','user',1);",
        )
        .unwrap();
        (dir, s)
    }

    /// One of the manager's decision cards, with the old words and an OK that does one thing.
    fn seed(s: &crate::Server, id: &str, answered: bool, created: i64) {
        let db = crate::storage::open_db_file(&s.home, &s.db_file, Some(s.db_id)).unwrap();
        let (status, answer) = if answered { ("answered", Some(r#"{"by":"user","channel":"ppm","at":1,"text":"OK"}"#)) } else { ("open", None) };
        db.execute(
            "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,answer_json,wake,created_at,updated_at)
             VALUES(?1,'needs_decision','/p/demo','mgr-1','Host for the demo?','Old words','{\"projectName\":\"demo\",\"does\":\"Uses the old host now.\"}',?2,?3,'none',?4,?4)",
            rusqlite::params![id, status, answer, created],
        )
        .unwrap();
    }

    fn card(s: &crate::Server, id: &str) -> Value {
        let db = crate::storage::open_db_file(&s.home, &s.db_file, Some(s.db_id)).unwrap();
        card_store::read(&db, id).unwrap().unwrap()
    }

    fn cards(s: &crate::Server) -> i64 {
        let db = crate::storage::open_db_file(&s.home, &s.db_file, Some(s.db_id)).unwrap();
        db.query_row("SELECT count(*) FROM assistant_cards", [], |r| r.get(0)).unwrap()
    }

    async fn report(s: &crate::Server, supersedes: &str) -> Value {
        let args = json!({"kind":"needs_decision","title":"Host for the demo: Fly","body":"New words",
            "does":"Moves the demo to Fly today.", "supersedes": supersedes});
        let out = crate::assistant::report_tools::call_report(s.clone(), "mgr-1".into(), args).await.unwrap();
        assert_ne!(out["isError"], true, "{out}");
        serde_json::from_str(out["content"][0]["text"].as_str().unwrap()).unwrap()
    }

    /// A report replacing one waiting card rewrites it: same id, one card, version one up, the new words and buttons,
    /// and the change the Telegram relay edits its copies from ("updated", which rings once).
    #[tokio::test]
    async fn a_report_replacing_a_waiting_card_rewrites_it_in_place() {
        let (_dir, s) = rig();
        seed(&s, OLD, false, 100);
        let mut changes = card_store::changes().subscribe();
        let answer = report(&s, OLD).await;
        assert_eq!(answer["cardId"], OLD, "{answer}");
        assert!(answer["note"].as_str().unwrap().contains("Filed as a new version of card"), "{answer}");
        assert_eq!(cards(&s), 1, "no second card");
        let after = card(&s, OLD);
        assert_eq!((after["status"].as_str(), after["title"].as_str(), after["body"].as_str()), (Some("open"), Some("Host for the demo: Fly"), Some("New words")));
        assert_eq!(after["payload"]["rev"], 1);
        assert_eq!(after["payload"]["updateNote"], REASON);
        assert_eq!(after["payload"]["does"], "Moves the demo to Fly today.", "the OK does the new thing");
        let mut updated = false;
        while let Ok(change) = changes.try_recv() {
            updated |= change.change == "updated" && change.card["id"] == OLD;
        }
        assert!(updated, "the relay is told the card changed in place");
    }

    /// `supersedes` naming several waiting cards: the newest is rewritten, the others are withdrawn as replaced by it and
    /// listed on it.
    #[tokio::test]
    async fn a_report_replacing_a_chain_rewrites_the_newest_and_withdraws_the_rest() {
        let (_dir, s) = rig();
        seed(&s, OLDER, false, 100);
        seed(&s, OLD, false, 200);
        let answer = report(&s, &format!("{OLDER}, {OLD}")).await;
        assert_eq!(answer["cardId"], OLD, "{answer}");
        assert!(answer["note"].as_str().unwrap().contains("Other cards it replaces:"), "{answer}");
        assert_eq!(cards(&s), 2);
        let older = card(&s, OLDER);
        assert_eq!(older["status"], "dismissed");
        assert_eq!(older["answer"]["withdrawn"]["supersededBy"]["id"], OLD);
        let after = card(&s, OLD);
        assert_eq!((after["status"].as_str(), after["payload"]["rev"].as_i64()), (Some("open"), Some(1)));
        assert_eq!(after["payload"]["supersedes"][0]["id"], OLDER);
    }

    /// A card the user already answered is not rewritten: the report is a new card, as before, and the answer stays.
    #[tokio::test]
    async fn a_report_replacing_an_answered_card_is_filed_as_a_new_card() {
        let (_dir, s) = rig();
        seed(&s, OLD, true, 100);
        let answer = report(&s, OLD).await;
        let new_id = answer["cardId"].as_str().unwrap();
        assert_ne!(new_id, OLD, "{answer}");
        assert_eq!(cards(&s), 2);
        assert_eq!(card(&s, OLD)["status"], "answered");
        assert_eq!(card(&s, new_id)["title"], "Host for the demo: Fly");
    }

    #[test]
    fn the_update_carries_the_reports_words_and_a_reason() {
        let call = update_call("c1", &args(json!({"kind":"needs_decision","title":"T","body":"B","does":"Merges now","supersedes":["c1"]})));
        assert_eq!(call, json!({"card":"c1","reason":REASON,"title":"T","body":"B","does":"Merges now","irreversible":false}));
        // No body: the old one does not stay under the new title. Choices: no OK setting is added.
        let call = update_call("c1", &args(json!({"kind":"needs_decision","title":"T","options":[],"supersedes":["c1"]})));
        assert_eq!(call["body"], "");
        assert!(call.get("irreversible").is_none());
        assert!(note("c1", Some("- c0 \"Old\": withdrawn.")).contains("Other cards it replaces:\n- c0"));
    }
}
