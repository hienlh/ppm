//! The Assistant's way into Overnight, end to end against the real schema and routes (`plan_set`, then `apply_set`
//! through `settings_route::in_process`, as `settings_set` does after Full mode or the user's OK): a change that lets the
//! nights do more always stops at Overnight's own card (`overnight::raise`), which names the project and the field's old
//! and new value; nothing is written and no history row is kept. No body or flag gets past that card. A change that
//! makes the nights do less is saved at once, with its history row.
use super::*;
use crate::assistant::settings_route::in_process;
use crate::assistant::settings_tools::{apply_set, plan_set, SetPlan, ToolContext};
use crate::overnight::settings::{Actor, Settings};
use crate::overnight::store;
use crate::Server;
use std::collections::HashSet;

const PROJECT: &str = "demo";

fn open(s: &Server) -> crate::storage::Db {
    crate::storage::open_db_file(&s.home, &s.db_file, Some(s.db_id)).unwrap()
}

fn base() -> Settings {
    let mut b = Settings::default();
    b.dangerous.extra_commands.push("make release".into());
    b.dangerous.extra_paths.push("deploy/".into());
    b.dangerous.off.push(crate::overnight::danger::Category::Push);
    b
}

fn demo() -> (tempfile::TempDir, Server) {
    let tmp = tempfile::tempdir().unwrap();
    let s = crate::test_server(tmp.path().join("home"));
    let db = open(&s);
    db.execute("INSERT INTO projects(name,path,sort_order) VALUES(?1,?2,0)", rusqlite::params![PROJECT, tmp.path().to_string_lossy()]).unwrap();
    store::save_settings(&db, PROJECT, base(), Actor::Person, true, "user", None, 0).unwrap().unwrap();
    (tmp, s)
}

fn stored(s: &Server) -> Value {
    let mut v = serde_json::to_value(store::load_settings(&open(s), PROJECT).unwrap()).unwrap();
    v.as_object_mut().unwrap().remove("levelSet");
    v
}
fn history_rows(s: &Server) -> i64 {
    open(s).query_row("SELECT COUNT(*) FROM assistant_setting_changes", [], |r| r.get(0)).unwrap()
}
/// Every Overnight raise card of the project: id → (title, body, status).
fn raise_cards(s: &Server) -> Vec<(String, String, String, String)> {
    let db = open(s);
    let mut st = db
        .prepare("SELECT id,title,body,status FROM assistant_cards WHERE json_extract(payload_json,'$.raise.project')=?1")
        .unwrap();
    let cards = st.query_map([PROJECT], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap().map(Result::unwrap).collect();
    cards
}
fn plan(s: &Server, field: &str, value: Value) -> Result<SetPlan, String> {
    plan_set(&open(s), &json!({"changes": [{"key": format!("overnight.projects.{PROJECT}.{field}"), "value": value}]}))
}
fn ctx() -> ToolContext {
    ToolContext { session_id: Some("miu".into()), origin: "ppm" }
}

#[tokio::test]
async fn every_raise_stops_at_overnights_own_card_naming_the_old_and_new_value() {
    let (_tmp, s) = demo();
    let was = stored(&s);
    for (field, value, line) in [
        ("enabled", json!(true), "Overnight for this project: Off → On."),
        ("autonomy", json!("manager_decides"), "Level [Off] → [Manager decides]"),
        ("max_items", json!(5), "Items a night: 3 → 5."),
        ("max_children", json!(3), "Chats per item: 2 → 3."),
        ("weekly_cap", json!(60.0), "Budget: 25% → 60% of the week."),
        ("five_hour_stop", json!(95.0), "Stop at this share of the 5-hour window: 90% → 95%."),
        ("morning_reserve", json!(5.0), "Morning reserve: 20% → 5%."),
        ("start_at", json!("22:30"), "The night: 23:30–07:30 → 22:30–07:30."),
        ("wake_at", json!("07:45"), "The night: 23:30–07:30 → 23:30–07:45."),
        ("dangerous.extra_commands", json!([]), "No longer on the dangerous list: make release."),
        ("dangerous.extra_paths", json!([]), "No longer on the dangerous list: deploy/."),
    ] {
        let before: HashSet<String> = raise_cards(&s).into_iter().map(|c| c.0).collect();
        let rows = history_rows(&s);
        let Ok(SetPlan::Ready(p)) = plan(&s, field, value.clone()) else { panic!("{field}: a plan") };
        assert_eq!(p.always_ask, None, "{field}: no Assistant card, the only card is Overnight's own");
        let out = apply_set(&s, &in_process(s.clone()), &ctx(), &p, true).await.unwrap_or_else(|e| panic!("{field}: {e}"));
        assert_eq!(out["outcome"], "pending", "{field}: {out}");
        assert_eq!(out["changes"], json!([]), "{field}: nothing changed");
        assert!(out["note"].as_str().unwrap().contains("Overnight raised its own card"), "{field}: {out}");
        assert_eq!(stored(&s), was, "{field}: the settings are as they were");
        assert_eq!(history_rows(&s), rows, "{field}: no history row, so no Undo of a change that did not happen");
        let new: Vec<_> = raise_cards(&s).into_iter().filter(|c| !before.contains(&c.0)).collect();
        assert_eq!(new.len(), 1, "{field}: exactly one new card");
        let (id, title, body, status) = &new[0];
        assert_eq!(status, "open", "{field}");
        assert!(out["note"].as_str().unwrap().contains(id.as_str()), "{field}: the answer names the card");
        assert!(title.contains(PROJECT) && body.contains(PROJECT), "{field}: the card names the project: {title} / {body}");
        assert!(body.contains(line), "{field}: the card says {line:?}:\n{body}");
    }
}

/// No Limits and switching a dangerous category off need the project's name typed in Settings: refused before any
/// card, and a provider without a fence is refused by the route. Nothing is written in any of them.
#[tokio::test]
async fn what_needs_the_typed_name_or_is_never_allowed_is_refused_before_any_card() {
    let (_tmp, s) = demo();
    let was = stored(&s);
    for (field, value) in [("autonomy", json!("no_limits")), ("dangerous.off", json!(["push", "deploy"]))] {
        let Err(refused) = plan(&s, field, value) else { panic!("{field}: refused") };
        assert!(refused.contains("typed in Settings"), "{field}: {refused}");
    }
    let Ok(SetPlan::Ready(p)) = plan(&s, "providers", json!(["claude", "codex"])) else { panic!("a plan") };
    let err = apply_set(&s, &in_process(s.clone()), &ctx(), &p, true).await.unwrap_err();
    assert!(err.contains("providers must be claude"), "{err}");
    assert_eq!(stored(&s), was);
    assert!(raise_cards(&s).is_empty(), "no card for any of them");
}

/// Nothing the Assistant can send gets past the card: not the typed name, not a level said to be the user's, not
/// another method, and not a press on the card itself.
#[tokio::test]
async fn no_body_or_flag_gets_past_the_card() {
    let (_tmp, s) = demo();
    let was = stored(&s);
    let route = in_process(s.clone());
    let path = format!("/api/overnight/projects/{PROJECT}/settings");
    let with = |f: &dyn Fn(&mut Value)| {
        let mut v = was.clone();
        f(&mut v);
        v
    };
    for body in [
        with(&|v| {
            v["autonomy"] = json!("no_limits");
            v["confirm"] = json!(PROJECT);
        }),
        with(&|v| {
            v["enabled"] = json!(true);
            v["confirm"] = json!(PROJECT);
        }),
    ] {
        let refused = route("PUT", path.clone(), Some(body.clone())).await;
        assert_eq!((refused.status, refused.code.as_deref()), (403, Some(crate::assistant::settings_route::ROUTE_NOT_ALLOWED)), "{body}");
    }
    // A level written as set by the user is the server's to write: still a card, and nothing changes.
    let said_user = with(&|v| {
        v["enabled"] = json!(true);
        v["levelSet"] = json!({"by": "user", "at": 1, "via": "telegram"});
    });
    let answer = route("PUT", path.clone(), Some(said_user)).await;
    assert!(answer.ok, "{answer:?}");
    let card = answer.data.as_ref().and_then(|d| d["pending"]["cardId"].as_str()).expect("a raise card").to_owned();
    assert_eq!(stored(&s), was);
    // The Assistant cannot press that card, nor reach Overnight any other way.
    for (method, p) in [
        ("POST", format!("/api/assistant/cards/{card}/choose")),
        ("POST", path.clone()),
        ("PATCH", path.clone()),
        ("POST", "/api/overnight/nights/n1/stop".to_owned()),
    ] {
        let refused = route(method, p.clone(), Some(json!({"optionId": crate::overnight::raise::ALLOW}))).await;
        assert_eq!(refused.status, 403, "{method} {p}");
    }
    assert_eq!(stored(&s), was);
    assert_eq!(raise_cards(&s).iter().find(|c| c.0 == card).map(|c| c.3.as_str()), Some("open"), "the card still waits for a person");
}

#[tokio::test]
async fn lowering_is_saved_at_once_with_its_history_row_and_no_card() {
    let (_tmp, s) = demo();
    for (field, value, pointer) in [
        ("weekly_cap", json!(10.0), "/weeklyCap"),
        ("max_items", json!(1), "/maxItems"),
        ("wake_at", json!("07:00"), "/wakeAt"),
        ("morning_reserve", json!(40.0), "/morningReserve"),
        ("dangerous.off", json!([]), "/dangerous/off"),
        ("dangerous.extra_commands", json!(["make release", "kubectl"]), "/dangerous/extraCommands"),
    ] {
        let rows = history_rows(&s);
        let Ok(SetPlan::Ready(p)) = plan(&s, field, value.clone()) else { panic!("{field}: a plan") };
        assert_eq!(p.always_ask, None, "{field}");
        let out = apply_set(&s, &in_process(s.clone()), &ctx(), &p, true).await.unwrap_or_else(|e| panic!("{field}: {e}"));
        assert_eq!(out["outcome"], "changed", "{field}: {out}");
        assert_eq!(stored(&s).pointer(pointer), Some(&value), "{field}");
        assert_eq!(history_rows(&s), rows + 1, "{field}: one history row");
    }
    assert!(raise_cards(&s).is_empty(), "lowering never raises a card");
}
