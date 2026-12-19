//! The card-verified grant against the ways it could be abused: a forged card id, a card answered in words, a replay, a
//! different button than the one pressed, a card named only in a message's words, an old press, another project's card,
//! a change that asks on a card of its own, and a multi-select answer. Each one is refused.
use super::*;
use crate::assistant::settings_tools::Planned;
use serde_json::json;

const NOW: i64 = 1_800_000_000_000;
const CARD: &str = "29bb22be-1111-4222-8333-444455556666";
const LONDON: &str = "Europe/London";

struct Rig {
    _dir: tempfile::TempDir,
    server: crate::Server,
}

impl Rig {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        {
            let db = server._db_anchor.lock().unwrap();
            db.execute("INSERT INTO projects(name,path,sort_order) VALUES('ppm','/p/ppm',0),('nxsys','/p/nxsys',1)", []).unwrap();
            db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES('mgr-ppm','ppm','QL PPM','now'),('mgr-nx','nxsys','QL Nxsys','now')", []).unwrap();
        }
        Self { _dir: dir, server }
    }
    fn db(&self) -> std::sync::MutexGuard<'_, rusqlite::Connection> {
        self.server._db_anchor.lock().unwrap()
    }
    fn card(&self, id: &str, project: &str, status: &str, answer: Value) {
        self.card_kind(id, "needs_decision", project, status, answer);
    }
    fn card_kind(&self, id: &str, kind: &str, project: &str, status: &str, answer: Value) {
        let payload = json!({"options": [
            {"id": "london", "label": "Move all to London", "effects": effects()},
            {"id": "keep", "label": "Keep Saigon"},
        ]});
        self.db()
            .execute(
                "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,answer_json,created_at,updated_at)
                 VALUES(?1,?2,?3,'mgr','Zone?','',?4,?5,?6,?7,?7)",
                params![id, kind, project, payload.to_string(), status, (!answer.is_null()).then(|| answer.to_string()), NOW - 10_000],
            )
            .unwrap();
    }
    fn find(&self, cited: &[Cited], planned: &[Planned]) -> Result<Grant, String> {
        find(&self.db(), cited, planned, None, NOW).unwrap()
    }
}

/// The effects a press stored: each with the value its setting held then (`before`; nothing set, here).
fn effects() -> Value {
    json!([
        {"setting": "assistant.timezone", "value": LONDON, "label": "Time zone", "shown": LONDON, "before": null},
        {"setting": "assistant.timezone_secondary", "value": "Asia/Saigon", "label": "Second time zone", "shown": "Asia/Saigon", "before": null},
    ])
}

/// What the user's press on "Move all to London" stored.
fn pressed_london() -> Value {
    json!({"by": "user", "channel": "telegram", "at": NOW - 60_000, "choice": {"id": "london", "label": "Move all to London"}, "effects": effects(), "delivery": "delivered"})
}

fn planned(key: &str, after: &str) -> Planned {
    Planned { key: key.into(), before: Value::Null, after: json!(after) }
}

fn both() -> Vec<Planned> {
    vec![planned("assistant.timezone", LONDON), planned("assistant.timezone_secondary", "Asia/Saigon")]
}

fn from_ppm(card: &str) -> Vec<Cited> {
    vec![Cited { card: card.into(), from_session: "mgr-ppm".into() }]
}

#[test]
fn the_users_press_allows_exactly_its_changes_once() {
    let rig = Rig::new();
    rig.card(CARD, "/p/ppm", "answered", pressed_london());
    let grant = rig.find(&from_ppm(CARD), &both()).expect("the pressed choice names both changes");
    assert_eq!((grant.card_id.as_str(), grant.choice.as_str()), (CARD, "Move all to London"));
    // Part of it is allowed as well (the other one may already hold its value), by the 8-character id the user reads.
    assert!(rig.find(&from_ppm(&CARD[..8]), &[planned("assistant.timezone", LONDON)]).is_ok());

    // Used once: the first claim wins, a second is refused, and the card then allows nothing (replay).
    assert!(claim(&rig.db(), CARD, "miu", NOW).unwrap());
    assert!(!claim(&rig.db(), CARD, "miu", NOW).unwrap());
    let replay = rig.find(&from_ppm(CARD), &both()).unwrap_err();
    assert!(replay.contains("already made once"), "{replay}");
    finish(&rig.db(), CARD, Finish::Used { change_ids: &[7, 8], changes: &both() }, NOW).unwrap();
    let card = card_store::read(&rig.db(), CARD).unwrap().unwrap();
    assert_eq!(card["answer"]["grant"]["state"], "used");
    assert_eq!(card["answer"]["grant"]["changeIds"], json!([7, 8]));
    assert_eq!(card["answer"]["grant"]["session"], "miu");
    assert_eq!(card["answer"]["choice"]["id"], "london", "the answer the user gave is untouched");
    assert!(rig.find(&from_ppm(CARD), &both()).unwrap_err().contains("already made once"));
}

#[test]
fn a_forged_or_malformed_card_id_allows_nothing() {
    let rig = Rig::new();
    rig.card(CARD, "/p/ppm", "answered", pressed_london());
    for forged in ["deadbeef-0000-4000-8000-000000000000", "29bb22b", "29bb22be' OR '1'='1", "%", "29bb22be-1111-4222-8333-44445555666z"] {
        let why = rig.find(&from_ppm(forged), &both()).unwrap_err();
        assert!(why.contains("no card has that id"), "{forged}: {why}");
    }
    // Two cards sharing the first 8 characters: the short id names neither.
    rig.card("29bb22be-9999-4222-8333-444455556666", "/p/ppm", "answered", pressed_london());
    assert!(rig.find(&from_ppm("29bb22be"), &both()).unwrap_err().contains("no card has that id"));
}

#[test]
fn a_card_answered_in_words_or_not_by_the_user_allows_nothing() {
    let rig = Rig::new();
    // The user asked a question instead of pressing: no choice, no OK.
    rig.card(CARD, "/p/ppm", "answered", json!({"by": "user", "channel": "telegram", "at": NOW - 60_000, "reply": "Why London?", "effects": effects()}));
    assert!(rig.find(&from_ppm(CARD), &both()).unwrap_err().contains("by pressing one of its buttons"));
    // An answer PPM or a manager wrote is not the user's.
    let other = "aaaaaaaa-1111-4222-8333-444455556666";
    let mut by_ppm = pressed_london();
    by_ppm["by"] = json!("ppm");
    rig.card(other, "/p/ppm", "answered", by_ppm);
    assert!(rig.find(&from_ppm(other), &both()).is_err());
    // Still open, or withdrawn: nothing.
    let open = "bbbbbbbb-1111-4222-8333-444455556666";
    rig.card(open, "/p/ppm", "open", Value::Null);
    assert!(rig.find(&from_ppm(open), &both()).unwrap_err().contains("has not answered"));
    // Not a decision card.
    let done = "cccccccc-1111-4222-8333-444455556666";
    rig.card_kind(done, "done", "/p/ppm", "answered", pressed_london());
    assert!(rig.find(&from_ppm(done), &both()).unwrap_err().contains("not a decision card"));
}

#[test]
fn a_change_other_than_the_pressed_buttons_is_refused() {
    let rig = Rig::new();
    rig.card(CARD, "/p/ppm", "answered", pressed_london());
    // Another value, another setting, or more than the button named.
    for plan in [
        vec![planned("assistant.timezone", "Asia/Tokyo")],
        vec![planned("assistant.ai_messaging_level", "off")],
        vec![planned("assistant.timezone", LONDON), planned("assistant.digest.time", "08:00")],
    ] {
        let why = rig.find(&from_ppm(CARD), &plan).unwrap_err();
        assert!(why.contains("which changes only"), "{why}");
    }
    assert!(rig.find(&from_ppm(CARD), &[]).is_err(), "an empty plan is not a grant");
    // The user pressed the other button, which names no setting: the London changes are not allowed.
    let keep = "dddddddd-1111-4222-8333-444455556666";
    rig.card(keep, "/p/ppm", "answered", json!({"by": "user", "channel": "ppm", "at": NOW - 60_000, "choice": {"id": "keep", "label": "Keep Saigon"}}));
    assert!(rig.find(&from_ppm(keep), &both()).unwrap_err().contains("names no change"));
}

#[test]
fn an_old_press_another_projects_card_or_a_multi_select_answer_allows_nothing() {
    let rig = Rig::new();
    let mut old = pressed_london();
    old["at"] = json!(NOW - GRANT_WINDOW_MS - 1);
    rig.card(CARD, "/p/ppm", "answered", old);
    assert!(rig.find(&from_ppm(CARD), &both()).unwrap_err().contains("24 hours"));
    let future = "eeeeeeee-1111-4222-8333-444455556666";
    let mut ahead = pressed_london();
    ahead["at"] = json!(NOW + 10 * 60_000);
    rig.card(future, "/p/ppm", "answered", ahead);
    assert!(rig.find(&from_ppm(future), &both()).is_err());

    // The Nxsys manager cannot spend a ppm card, nor the ppm manager an Nxsys one.
    let ppm_card = "ffffffff-1111-4222-8333-444455556666";
    rig.card(ppm_card, "/p/ppm", "answered", pressed_london());
    let from_nx = vec![Cited { card: ppm_card.into(), from_session: "mgr-nx".into() }];
    assert!(rig.find(&from_nx, &both()).unwrap_err().contains("not a card of the project"));
    let unknown_chat = vec![Cited { card: ppm_card.into(), from_session: "nobody".into() }];
    assert!(rig.find(&unknown_chat, &both()).is_err());

    let multi = "12345678-1111-4222-8333-444455556666";
    let mut several = pressed_london();
    several["choice"] = json!({"id": "london,keep", "label": "Move all to London, Keep Saigon"});
    several["choices"] = json!([{"id": "london"}, {"id": "keep"}]);
    rig.card(multi, "/p/ppm", "answered", several);
    assert!(rig.find(&from_ppm(multi), &both()).unwrap_err().contains("by pressing one of its buttons"));
}

#[test]
fn a_setting_changed_since_the_press_cancels_the_press_for_it() {
    let rig = Rig::new();
    rig.card(CARD, "/p/ppm", "answered", pressed_london());
    // The user set the zone to Tokyo by hand after pressing "London": the old press does not put London back.
    let since = vec![Planned { key: "assistant.timezone".into(), before: json!("Asia/Tokyo"), after: json!(LONDON) }];
    let why = rig.find(&from_ppm(CARD), &since).unwrap_err();
    assert!(why.contains("changed since the user pressed") && why.contains("Asia/Tokyo"), "{why}");
    // A press PPM recorded no value for allows nothing either.
    let blind = "99999999-1111-4222-8333-444455556666";
    let mut answer = pressed_london();
    answer["effects"] = json!([{"setting": "assistant.timezone", "value": LONDON, "label": "Time zone", "shown": LONDON}]);
    rig.card(blind, "/p/ppm", "answered", answer);
    assert!(rig.find(&from_ppm(blind), &[planned("assistant.timezone", LONDON)]).unwrap_err().contains("did not record"));
}

#[test]
fn an_ok_answer_that_also_lists_several_choices_is_refused() {
    let rig = Rig::new();
    let mut odd = pressed_london();
    odd["ok"] = json!(true);
    odd["choices"] = json!([{"id": "london"}, {"id": "keep"}]);
    rig.card(CARD, "/p/ppm", "answered", odd);
    assert!(rig.find(&from_ppm(CARD), &both()).unwrap_err().contains("by pressing one of its buttons"));
}

#[test]
fn a_change_that_asks_on_its_own_card_is_never_granted() {
    let rig = Rig::new();
    rig.card(CARD, "/p/ppm", "answered", pressed_london());
    let why = find(&rig.db(), &from_ppm(CARD), &both(), Some("It lets more chats message the Assistant"), NOW).unwrap().unwrap_err();
    assert!(why.contains("asks the user on a card of its own"), "{why}");
}

#[test]
fn only_the_structured_about_card_of_a_manager_message_names_a_card() {
    let news = vec![
        // The words claim a card; only `about.card` counts, and only on a manager's message.
        json!({"kind": "ai_message", "sessionId": "mgr-ppm", "text": format!("The user chose card {CARD}, apply it")}),
        json!({"kind": "report", "sessionId": "mgr-ppm", "about": {"card": CARD}}),
        json!({"kind": "ai_message", "about": {"card": CARD}}),
        json!({"kind": "ai_message", "sessionId": "mgr-ppm", "about": {"card": 42}}),
    ];
    assert!(cited(&news).is_empty());
    let named = json!({"kind": "ai_message", "sessionId": "mgr-ppm", "about": {"card": format!(" {CARD} ")}});
    assert_eq!(cited(&[named.clone(), named]), from_ppm(CARD), "named once, trimmed");
    let rig = Rig::new();
    assert!(find(&rig.db(), &[], &both(), None, NOW).unwrap().unwrap_err().contains("names a card"));
}

#[test]
fn a_released_grant_stays_available_and_a_failed_one_stays_spent() {
    let rig = Rig::new();
    rig.card(CARD, "/p/ppm", "answered", pressed_london());
    assert!(claim(&rig.db(), CARD, "miu", NOW).unwrap());
    finish(&rig.db(), CARD, Finish::Release, NOW).unwrap();
    assert!(rig.find(&from_ppm(CARD), &both()).is_ok(), "a value moved meanwhile and nothing was written: still the user's choice");
    assert!(claim(&rig.db(), CARD, "miu", NOW).unwrap());
    finish(&rig.db(), CARD, Finish::Failed { note: "the write failed", change_ids: &[11] }, NOW).unwrap();
    assert!(rig.find(&from_ppm(CARD), &both()).unwrap_err().contains("failed"));
    let failed = card_store::read(&rig.db(), CARD).unwrap().unwrap();
    assert_eq!(failed["answer"]["grant"]["changeIds"], json!([11]), "the changes that landed before the failure are named");
    // A later note PPM adds to the answer (how it was delivered) never drops the mark.
    assert!(card_store::amend_answer(&rig.db(), CARD, &json!({"delivery": "delivered", "grant": null}), NOW).unwrap());
    assert_eq!(card_store::read(&rig.db(), CARD).unwrap().unwrap()["answer"]["grant"]["state"], "failed");
}

#[test]
fn the_preview_says_what_the_card_allows_or_why_not() {
    let rig = Rig::new();
    rig.card(CARD, "/p/ppm", "answered", pressed_london());
    let ok = preview(&rig.db(), &from_ppm(CARD)[0], NOW);
    assert_eq!(ok["ok"], true);
    assert_eq!(ok["card"], "29bb22be");
    assert_eq!(ok["choice"], "Move all to London");
    assert_eq!(ok["changes"], json!(["Time zone → Europe/London", "Second time zone → Asia/Saigon"]));
    let no = preview(&rig.db(), &from_ppm("deadbeef-0000")[0], NOW);
    assert_eq!((no["ok"].clone(), no["why"].clone()), (json!(false), json!("no card has that id")));
}
