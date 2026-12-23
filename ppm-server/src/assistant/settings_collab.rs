//! The catalog rows for the limit on automatic messages between two chats (`crate::collab::pair_limit`): its switch,
//! the number every pair gets, a number per registered project and one per pair of chats that has talked or has a
//! number set. Each writes through `PUT /api/settings/ai`, as the Tools pane does.
//!
//! Protection: a change that loosens the limit (switching it off, raising a number, 0 = no limit, or dropping a
//! project's or pair's number when what it falls back to is looser) asks with a card even in Full mode; a change that
//! tightens it is made without one in Full mode and asks in Ask mode.
use super::settings_catalog::{Entry, Spec};
use super::settings_entries::{ai, put, Base};
use crate::collab::pair_limit::{self, rank, MAX};
use rusqlite::Connection;
use serde_json::{json, Value};

const CATEGORY: &str = "tools";
const PREFIX: &str = "Tools → Session collaboration → ";
const LOOSER: &str = "It lets chats send each other more messages without asking you";
const LOOSER_WHEN: &str = "when it loosens the limit";
const OPENS_CHATS: &str = "It lets chats open and run more chats without asking you";

fn raised(before: &Value, after: &Value) -> bool {
    matches!((before.as_i64(), after.as_i64()), (Some(b), Some(a)) if a > b)
}
const TITLE_CHARS: usize = 40;

/// A project's or pair's number as a limit: `null` takes `inherited`, 0 is no limit.
fn effective(v: &Value, inherited: Option<i64>) -> Option<i64> {
    match v.as_i64() {
        None => inherited,
        Some(0) => None,
        Some(n) => Some(n),
    }
}

/// The card rule of a project or pair row: asks when what applies after is looser than what applies before.
fn looser_than(inherited: Option<i64>) -> impl Fn(&Value, &Value) -> bool + Send + Sync + 'static {
    move |before, after| rank(effective(after, inherited)) > rank(effective(before, inherited))
}

/// The global number every pair gets (`None` would mean the switch is off, which the rows below do not look at).
fn global(ai: &Value) -> Option<i64> {
    Some(crate::collab::collab_setting(ai, "maxAutoMessagesPerPair"))
}

fn optional_number(unset: &'static str) -> Spec {
    Spec::OptionalInt { min: 0, max: MAX, unit: Some("messages (0 = no limit)"), unset }
}

fn short(title: &str) -> String {
    let t = title.trim();
    if t.chars().count() <= TITLE_CHARS { t.to_owned() } else { format!("{}…", t.chars().take(TITLE_CHARS).collect::<String>()) }
}

pub(super) fn collab_rows(db: &Connection) -> Vec<Entry> {
    let settings = ai(db);
    let mut out = vec![
        Base::direct("collab.pair_limit_on", CATEGORY, format!("{PREFIX}Limit automatic messages between two chats"), Spec::Boolean)
            .with(
                |db| json!(pair_limit::limit_on(&ai(db))),
                |_, v| put("/api/settings/ai", json!({"session_collab":{"pairLimitOn":v}})),
            )
            .when(|_, after| after == &json!(false), "when it switches the limit off")
            .reason(LOOSER)
            .noted("Off: no pair of chats is ever stopped, whatever number a project or pair has."),
        Base::direct("collab.max_auto_messages_per_pair", CATEGORY, format!("{PREFIX}Automatic messages per pair of chats"), Spec::Int { min: 1, max: MAX, unit: Some("messages") })
            .with(
                |db| json!(crate::collab::collab_setting(&ai(db), "maxAutoMessagesPerPair")),
                |_, v| put("/api/settings/ai", json!({"session_collab":{"maxAutoMessagesPerPair":v}})),
            )
            .when(|before, after| matches!((before.as_i64(), after.as_i64()), (Some(b), Some(a)) if a > b), "when it raises the number")
            .reason(LOOSER)
            .noted("Applies to every pair whose project or pair has no number of its own."),
        Base::direct("collab.pair_limit_window_minutes", CATEGORY, format!("{PREFIX}Window the per-pair count runs over"), Spec::Int { min: 5, max: 1440, unit: Some("minutes") })
            .with(
                |db| json!(pair_limit::window_minutes(&ai(db))),
                |_, v| put("/api/settings/ai", json!({"session_collab":{"pairLimitWindowMinutes":v}})),
            )
            .when(|before, after| matches!((before.as_i64(), after.as_i64()), (Some(b), Some(a)) if a < b), "when it shortens the window")
            .reason(LOOSER)
            .noted("A pair's count starts again once this much time has passed since its first message; a shorter window lets more messages through."),
        Base::direct("collab.ask_before_create", CATEGORY, format!("{PREFIX}Ask before a chat opens another chat"), Spec::Boolean)
            .with(
                |db| json!(ai(db)["session_collab"]["askBeforeCreate"] != false),
                |_, v| put("/api/settings/ai", json!({"session_collab":{"askBeforeCreate":v}})),
            )
            .when(|_, after| after == &json!(false), "when it stops asking")
            .reason(OPENS_CHATS),
        Base::direct("collab.ask_before_manager_create", CATEGORY, format!("{PREFIX}Ask before a project's manager chat opens a chat"), Spec::Boolean)
            .with(
                |db| json!(ai(db)["session_collab"]["askBeforeManagerCreate"] != false),
                |_, v| put("/api/settings/ai", json!({"session_collab":{"askBeforeManagerCreate":v}})),
            )
            .when(|_, after| after == &json!(false), "when it stops asking")
            .reason(OPENS_CHATS)
            .noted("Off: only a project's manager chat stops asking; a chat that would get more rights than the manager still asks. No effect while collab.ask_before_create is off."),
        Base::direct("collab.max_depth", CATEGORY, format!("{PREFIX}How deep chats may open chats"), Spec::Int { min: 1, max: 5, unit: Some("levels") })
            .with(|db| json!(crate::collab::collab_setting(&ai(db), "maxDepth")), |_, v| put("/api/settings/ai", json!({"session_collab":{"maxDepth":v}})))
            .when(raised, "when it raises the number")
            .reason(OPENS_CHATS),
        Base::direct("collab.max_running_spawned", CATEGORY, format!("{PREFIX}Chats one chat may have running at once"), Spec::Int { min: 1, max: 20, unit: Some("chats") })
            .with(|db| json!(crate::collab::collab_setting(&ai(db), "maxRunningSpawned")), |_, v| put("/api/settings/ai", json!({"session_collab":{"maxRunningSpawned":v}})))
            .when(raised, "when it raises the number")
            .reason(OPENS_CHATS),
        Base::direct("collab.wait_timeout_minutes", CATEGORY, format!("{PREFIX}How long a chat waits for another's reply"), Spec::Int { min: 1, max: 60, unit: Some("minutes") })
            .with(|db| json!(crate::collab::collab_setting(&ai(db), "waitTimeoutMinutes")), |_, v| put("/api/settings/ai", json!({"session_collab":{"waitTimeoutMinutes":v}}))),
    ];
    let global_now = global(&settings);
    let projects: Vec<String> = db
        .prepare("SELECT name FROM projects ORDER BY sort_order, name")
        .and_then(|mut st| st.query_map([], |r| r.get::<_, String>(0))?.collect())
        .unwrap_or_default();
    for name in projects {
        let read_name = name.clone();
        let write_name = name.clone();
        out.push(
            Base::direct(format!("collab.projects.{name}.max_auto_messages_per_pair"), CATEGORY, format!("{PREFIX}Automatic messages per pair in project \"{}\"", short(&name)), optional_number("Same as the global number"))
                .with(
                    move |db| pair_limit::project_override(&ai(db), &read_name).map(Value::from).unwrap_or(Value::Null),
                    move |_, v| put("/api/settings/ai", json!({"session_collab":{"projectPairLimits":{write_name.clone():v}}})),
                )
                .when(looser_than(global_now), LOOSER_WHEN)
                .reason(LOOSER),
        );
    }
    for (key, project, title_a, title_b) in pair_limit::listed_pairs(db, &settings) {
        let inherited = pair_limit::project_override(&settings, &project).map(|n| (n > 0).then_some(n)).unwrap_or(global_now);
        let (read_key, write_key) = (key.clone(), key.clone());
        out.push(
            Base::direct(
                format!("collab.pairs.{key}.max_auto_messages_per_pair"),
                CATEGORY,
                format!("{PREFIX}Automatic messages between \"{}\" and \"{}\"", short(&title_a), short(&title_b)),
                optional_number("Same as its project's number"),
            )
            .with(
                move |db| pair_limit::pair_override(&ai(db), &read_key).map(Value::from).unwrap_or(Value::Null),
                move |_, v| put("/api/settings/ai", json!({"session_collab":{"pairLimits":{write_key.clone():v}}})),
            )
            .when(looser_than(inherited), LOOSER_WHEN)
            .reason(LOOSER),
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::settings_catalog::{change_tier, Tier};
    use crate::assistant::settings_entries::lookup;
    use crate::assistant::settings_catalog::Lookup;

    fn scratch(ai: Value) -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE projects(name TEXT, path TEXT, sort_order INTEGER);
             CREATE TABLE chat_sessions(id TEXT PRIMARY KEY, project TEXT, title TEXT);
             CREATE TABLE session_titles(session_id TEXT PRIMARY KEY, title TEXT);
             CREATE TABLE collab_budget(first TEXT NOT NULL,second TEXT NOT NULL,used INTEGER NOT NULL DEFAULT 0,extra INTEGER NOT NULL DEFAULT 0,PRIMARY KEY(first,second));
             INSERT INTO projects VALUES('web','/w',0);
             INSERT INTO chat_sessions VALUES('a','web','Builder'),('b','web','Reviewer');
             INSERT INTO collab_budget(first,second,used) VALUES('a','b',7);",
        )
        .unwrap();
        db.execute("INSERT INTO settings(key,value) VALUES('ai',?1)", [ai.to_string()]).unwrap();
        db
    }

    fn entry(db: &Connection, key: &str) -> Box<Entry> {
        match lookup(db, key) {
            Lookup::Setting(e) => e,
            _ => panic!("{key} is not a setting"),
        }
    }

    #[test]
    fn the_rows_read_and_write_what_the_tools_pane_stores() {
        let db = scratch(json!({"session_collab":{"maxAutoMessagesPerPair":20,"projectPairLimits":{"web":5}}}));
        assert_eq!((entry(&db, "collab.pair_limit_on").read)(&db), json!(true));
        assert_eq!((entry(&db, "collab.max_auto_messages_per_pair").read)(&db), json!(20));
        let project = entry(&db, "collab.projects.web.max_auto_messages_per_pair");
        assert_eq!((project.read)(&db), json!(5));
        assert_eq!((project.write)(&db, &Value::Null).body, json!({"session_collab":{"projectPairLimits":{"web":null}}}));
        let pair = entry(&db, "collab.pairs.a|b.max_auto_messages_per_pair");
        assert_eq!(pair.label, "Tools → Session collaboration → Automatic messages between \"Builder\" and \"Reviewer\"");
        assert_eq!((pair.read)(&db), Value::Null);
        assert_eq!((pair.write)(&db, &json!(3)).path, "/api/settings/ai");
        assert!(matches!(lookup(&db, "collab.pairs.x|y.max_auto_messages_per_pair"), Lookup::Unknown), "a pair that never talked is not listed");
    }

    /// Project rule: a setting the Settings pane offers is one the Assistant can read and change, with a protection level.
    #[test]
    fn every_session_collab_setting_has_a_catalog_row() {
        let db = scratch(json!({}));
        let row_for = |key: &str| match key {
            "pairLimitOn" => "collab.pair_limit_on",
            "maxAutoMessagesPerPair" => "collab.max_auto_messages_per_pair",
            "pairLimitWindowMinutes" => "collab.pair_limit_window_minutes",
            "askBeforeCreate" => "collab.ask_before_create",
            "askBeforeManagerCreate" => "collab.ask_before_manager_create",
            "maxDepth" => "collab.max_depth",
            "maxRunningSpawned" => "collab.max_running_spawned",
            "waitTimeoutMinutes" => "collab.wait_timeout_minutes",
            other => panic!("ai.session_collab.{other} has no settings_get/settings_set row: add one to collab_rows"),
        };
        for key in crate::collab::SETTING_KEYS {
            assert!(matches!(lookup(&db, row_for(key)), Lookup::Setting(_)), "{key}");
        }
    }

    #[test]
    fn loosening_asks_with_a_card_and_tightening_does_not() {
        let db = scratch(json!({"session_collab":{"maxAutoMessagesPerPair":20,"projectPairLimits":{"web":5}}}));
        let switch = entry(&db, "collab.pair_limit_on");
        assert_eq!(change_tier(&switch, &json!(true), &json!(false)), Tier::Card);
        assert_eq!(change_tier(&switch, &json!(false), &json!(true)), Tier::Direct);
        let global = entry(&db, "collab.max_auto_messages_per_pair");
        assert_eq!(change_tier(&global, &json!(20), &json!(30)), Tier::Card);
        assert_eq!(change_tier(&global, &json!(20), &json!(10)), Tier::Direct);
        let project = entry(&db, "collab.projects.web.max_auto_messages_per_pair");
        assert_eq!(change_tier(&project, &json!(5), &json!(3)), Tier::Direct);
        assert_eq!(change_tier(&project, &json!(5), &json!(0)), Tier::Card, "0 is no limit");
        assert_eq!(change_tier(&project, &json!(5), &Value::Null), Tier::Card, "back to the global 20 is looser than 5");
        assert_eq!(change_tier(&project, &Value::Null, &json!(30)), Tier::Card, "30 is looser than the global 20");
        assert_eq!(change_tier(&project, &Value::Null, &json!(10)), Tier::Direct);
        assert_eq!(change_tier(&project, &json!(0), &json!(50)), Tier::Direct, "any number is tighter than none");
        // The pair falls back to its project's 5.
        let pair = entry(&db, "collab.pairs.a|b.max_auto_messages_per_pair");
        assert_eq!(change_tier(&pair, &Value::Null, &json!(8)), Tier::Card);
        assert_eq!(change_tier(&pair, &Value::Null, &json!(2)), Tier::Direct);
        assert_eq!(change_tier(&pair, &json!(2), &Value::Null), Tier::Card);
        // The rest of the block: anything that lets chats open more chats unasked asks with a card.
        for (key, stored) in [("collab.ask_before_create", "askBeforeCreate"), ("collab.ask_before_manager_create", "askBeforeManagerCreate")] {
            let ask = entry(&db, key);
            assert_eq!((ask.read)(&db), json!(true), "{key}");
            assert_eq!((ask.write)(&db, &json!(false)).body, json!({"session_collab":{stored:false}}), "{key}");
            assert_eq!(change_tier(&ask, &json!(true), &json!(false)), Tier::Card, "{key}");
            assert_eq!(change_tier(&ask, &json!(false), &json!(true)), Tier::Direct, "{key}");
        }
        for key in ["collab.max_depth", "collab.max_running_spawned"] {
            let e = entry(&db, key);
            assert_eq!(change_tier(&e, &json!(2), &json!(3)), Tier::Card, "{key}");
            assert_eq!(change_tier(&e, &json!(3), &json!(2)), Tier::Direct, "{key}");
        }
        // The count window: a shorter one lets more messages through, so it asks; a longer one does not.
        let window = entry(&db, "collab.pair_limit_window_minutes");
        assert_eq!((window.read)(&db), json!(60));
        assert_eq!((window.write)(&db, &json!(120)).body, json!({"session_collab":{"pairLimitWindowMinutes":120}}));
        assert_eq!(change_tier(&window, &json!(60), &json!(30)), Tier::Card);
        assert_eq!(change_tier(&window, &json!(60), &json!(120)), Tier::Direct);
        let wait = entry(&db, "collab.wait_timeout_minutes");
        assert_eq!((wait.read)(&db), json!(10));
        assert_eq!(change_tier(&wait, &json!(10), &json!(60)), Tier::Direct);
        assert_eq!((wait.write)(&db, &json!(15)).body, json!({"session_collab":{"waitTimeoutMinutes":15}}));
    }
}
