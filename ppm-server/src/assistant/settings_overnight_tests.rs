use super::*;
use crate::assistant::settings_catalog::{change_tier, Lookup, Tier};
use crate::assistant::settings_entries::lookup;

fn scratch() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
         CREATE TABLE config(key TEXT PRIMARY KEY, value TEXT NOT NULL);
         CREATE TABLE projects(name TEXT, path TEXT, sort_order INTEGER, filters TEXT);
         INSERT INTO projects VALUES('web','/w',0,NULL);",
    )
    .unwrap();
    crate::overnight::store::ensure_schema(&db).unwrap();
    db
}
fn entry(db: &Connection, key: &str) -> Box<Entry> {
    match lookup(db, &format!("overnight.projects.web.{key}")) {
        Lookup::Setting(e) => e,
        _ => panic!("{key} is not a setting"),
    }
}
fn tier(db: &Connection, key: &str, before: Value, after: Value) -> Tier {
    change_tier(&entry(db, key), &before, &after)
}

#[test]
fn every_field_reads_the_projects_settings() {
    let db = scratch();
    assert_eq!((entry(&db, "enabled").read)(&db), json!(false));
    assert_eq!((entry(&db, "autonomy").read)(&db), json!("off"));
    assert_eq!((entry(&db, "max_items").read)(&db), json!(3));
    assert_eq!((entry(&db, "wake_at").read)(&db), json!("07:30"));
    assert_eq!((entry(&db, "providers").read)(&db), json!(["claude"]));
    assert_eq!((entry(&db, "dangerous.extra_commands").read)(&db), json!([]));
    assert_eq!((entry(&db, "dangerous.off").read)(&db), json!([]));
}

/// One card only, Overnight's own: no Assistant card in either direction. The raise stops at the route
/// (`settings_overnight_raise_tests.rs` proves it through `settings_set`'s real path).
#[test]
fn every_overnight_change_is_direct_here_so_the_only_card_is_overnights_own() {
    let db = scratch();
    for (key, less, more) in [
        ("enabled", json!(false), json!(true)),
        ("autonomy", json!("off"), json!("manager_decides")),
        ("max_items", json!(3), json!(5)),
        ("max_children", json!(1), json!(2)),
        ("weekly_cap", json!(25.0), json!(50.0)),
        ("five_hour_stop", json!(80.0), json!(95.0)),
        ("morning_reserve", json!(30.0), json!(10.0)),
        ("wake_at", json!("07:00"), json!("07:45")),
        ("start_at", json!("23:30"), json!("22:30")),
        ("dangerous.extra_commands", json!(["terraform", "rm"]), json!(["terraform"])),
        ("dangerous.extra_paths", json!(["/etc"]), json!([])),
    ] {
        assert_eq!(tier(&db, key, less.clone(), more.clone()), Tier::Direct, "{key}: more");
        assert_eq!(tier(&db, key, more, less), Tier::Direct, "{key}: less");
        assert!(entry(&db, key).note.unwrap().contains("Overnight raises its own card"), "{key} says where a raise goes");
    }
    assert_eq!(tier(&db, "dangerous.off", json!(["push"]), json!([])), Tier::Direct, "a category switched back on");
}

#[test]
fn no_limits_and_switching_a_category_off_are_the_users_to_type() {
    let db = scratch();
    let level = entry(&db, "autonomy");
    let check = level.validate.as_ref().unwrap();
    assert!(check(&db, &json!("no_limits"), &json!("manager_decides")).unwrap().contains("typed in Settings"));
    assert!(check(&db, &json!("manager_decides"), &json!("no_limits")).is_none(), "lowering it is fine");
    let off = entry(&db, "dangerous.off");
    let check = off.validate.as_ref().unwrap();
    assert!(check(&db, &json!(["push"]), &json!([])).is_some());
    assert!(check(&db, &json!([]), &json!(["push"])).is_none());
}

#[test]
fn a_write_sends_the_whole_settings_with_one_field_changed_and_never_the_typed_name() {
    let db = scratch();
    let write = (entry(&db, "max_items").write)(&db, &json!(2));
    assert_eq!((write.method, write.path.as_str()), ("PUT", "/api/overnight/projects/web/settings"));
    assert_eq!(write.body["maxItems"], json!(2));
    assert_eq!(write.body["wakeAt"], json!("07:30"), "the other fields as stored");
    assert!(write.body.get("levelSet").is_none() && write.body.get("confirm").is_none());
    let write = (entry(&db, "dangerous.extra_paths").write)(&db, &json!(["/srv"]));
    assert_eq!(write.body["dangerous"]["extraPaths"], json!(["/srv"]));
    assert!(route_allowed("PUT", "/api/overnight/projects/web/settings"));
    for (method, path) in [("POST", "/api/overnight/projects/web/settings"), ("PUT", "/api/overnight/projects/a/b/settings"), ("PUT", "/api/overnight/nights/x/stop")] {
        assert!(!route_allowed(method, path), "{method} {path}");
    }
    assert!(body_refusal("/api/overnight/projects/web/settings", &json!({"enabled": false, "confirm": "web"})).is_some());
    assert!(body_refusal("/api/overnight/projects/web/settings", &write.body).is_none());
}
