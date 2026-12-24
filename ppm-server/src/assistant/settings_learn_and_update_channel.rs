//! Two more areas the PPM Assistant reaches: the update channel (Settings → General → Updates, `PUT
//! /api/upgrade/channel`) and Learning (the Learning app's settings, `PUT /api/settings/learn`).
//!
//! Protection:
//! - Update channel: moving to beta asks with a card (this machine is then offered releases a few days before they are
//!   called stable); moving back to stable is direct (it never downgrades: a machine on a beta keeps it).
//! - Learning: switching on what works unattended asks — learning from rough runs (spends tokens with nobody watching),
//!   saving a lesson without a card, archiving lessons without asking — and so does raising the daily budget. Switching
//!   those off and lowering the budget are direct; the other switches are direct both ways.
use super::settings_catalog::{Entry, Spec};
use super::settings_entries::{put, Base};
use rusqlite::Connection;
use serde_json::{json, Value};

const LEARN_ROUTE: &str = "/api/settings/learn";
pub(crate) const CHANNEL_ROUTE: &str = "/api/upgrade/channel";

fn learn(db: &Connection) -> Value {
    crate::learn::settings::read(db).to_json()
}
fn switched_on(_: &Value, after: &Value) -> bool {
    after == &json!(true)
}
fn raised(before: &Value, after: &Value) -> bool {
    matches!((before.as_f64(), after.as_f64()), (Some(b), Some(a)) if a > b)
}

fn learn_row(field: &'static str, label: &str, spec: Spec) -> Entry {
    Base::direct(format!("learning.{field}"), "learning", format!("Learning → {label}"), spec)
        .with(move |db| learn(db)[field].clone(), move |_, v| put(LEARN_ROUTE, json!({ field: v })))
}

pub(super) fn rows(_db: &Connection) -> Vec<Entry> {
    let bool_spec = || Spec::Boolean;
    let mut out = vec![Base::direct("general.update_channel", "general", "General → Update channel", Spec::Enum {
        values: vec!["stable".into(), "beta".into()],
        labels: &[("stable", "Stable"), ("beta", "Beta")],
    })
    .with(|db| json!(crate::ops::upgrade::read_update_channel_from_db(db).as_str()), |_, v| put(CHANNEL_ROUTE, json!({"channel": v})))
    .when(|_, after| after == &json!("beta"), "when it moves this machine to beta")
    .reason("This machine is then offered releases before they are called stable")
    .noted("Moving back to stable never downgrades: a machine on a beta keeps it until a stable release passes it.")];
    out.push(learn_row("reflector", "Learn from rough runs", bool_spec()).when(switched_on, "when it switches it on").reason("It spends tokens after rough runs with nobody watching"));
    out.push(learn_row("auto_save", "Save a sure lesson without a card", bool_spec()).when(switched_on, "when it switches it on").reason("Lessons are then saved with no card to read first"));
    out.push(learn_row("auto_archive", "Archive unused lessons without asking", bool_spec()).when(switched_on, "when it switches it on").reason("Lessons are then archived with no card to read first"));
    out.push(
        learn_row("daily_usd", "Daily budget", Spec::Decimal { min: 0.0, max: 20.0, unit: Some("USD a day"), unset: None })
            .when(raised, "when it raises the budget")
            .reason("It lets learning spend more each day"),
    );
    for (field, label) in [
        ("scorecard", "Scorecard"),
        ("effects", "Check what a lesson changed"),
        ("daily_card", "One \"Lessons today\" card a day"),
        ("archive_offers", "Offer unused lessons for archive"),
    ] {
        out.push(learn_row(field, label, bool_spec()));
    }
    out.push(learn_row("model", "Model", Spec::Text { max_length: 64, multiline: false }).validates(|_, v, _| {
        let ok = v.as_str().is_some_and(|m| m.starts_with("claude-") && m.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_')));
        (!ok).then(|| "learning.model must be a Claude model id".to_owned())
    }));
    out
}

#[cfg(test)]
mod tests {
    use crate::assistant::settings_catalog::{change_tier, Entry, Lookup, Tier};
    use crate::assistant::settings_entries::lookup;
    use rusqlite::Connection;
    use serde_json::json;

    fn scratch() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL); CREATE TABLE config(key TEXT PRIMARY KEY, value TEXT NOT NULL);").unwrap();
        db
    }
    fn entry(db: &Connection, key: &str) -> Box<Entry> {
        match lookup(db, key) {
            Lookup::Setting(e) => e,
            _ => panic!("{key} is not a setting"),
        }
    }

    #[test]
    fn beta_asks_and_stable_does_not() {
        let db = scratch();
        let channel = entry(&db, "general.update_channel");
        assert_eq!((channel.read)(&db), json!("stable"), "stable until set");
        assert_eq!(change_tier(&channel, &json!("stable"), &json!("beta")), Tier::Card);
        assert_eq!(change_tier(&channel, &json!("beta"), &json!("stable")), Tier::Direct);
        let write = (channel.write)(&db, &json!("beta"));
        assert_eq!((write.method, write.path.as_str(), write.body), ("PUT", "/api/upgrade/channel", json!({"channel": "beta"})));
        crate::basic::settings_store::put(&db, "update_channel", &json!("beta")).unwrap();
        assert_eq!((channel.read)(&db), json!("beta"));
    }

    #[test]
    fn learning_asks_to_work_unattended_or_spend_more_and_never_to_stop() {
        let db = scratch();
        for key in ["learning.reflector", "learning.auto_save", "learning.auto_archive"] {
            let row = entry(&db, key);
            assert_eq!((row.read)(&db), json!(false), "{key} is off until set");
            assert_eq!(change_tier(&row, &json!(false), &json!(true)), Tier::Card, "{key} on");
            assert_eq!(change_tier(&row, &json!(true), &json!(false)), Tier::Direct, "{key} off");
        }
        let budget = entry(&db, "learning.daily_usd");
        assert_eq!((budget.read)(&db), json!(0.5));
        assert_eq!(change_tier(&budget, &json!(0.5), &json!(2.0)), Tier::Card);
        assert_eq!(change_tier(&budget, &json!(2.0), &json!(0.25)), Tier::Direct);
        for key in ["learning.scorecard", "learning.daily_card", "learning.archive_offers", "learning.effects"] {
            let row = entry(&db, key);
            assert_eq!(change_tier(&row, &json!(true), &json!(false)), Tier::Direct, "{key}");
            assert_eq!(change_tier(&row, &json!(false), &json!(true)), Tier::Direct, "{key}");
        }
        let write = (entry(&db, "learning.reflector").write)(&db, &json!(true));
        assert_eq!((write.path.as_str(), write.body), ("/api/settings/learn", json!({"reflector": true})));
        let model = entry(&db, "learning.model");
        assert_eq!((model.read)(&db), json!("claude-haiku-5-5"));
        let check = model.validate.as_ref().unwrap();
        assert!(check(&db, &json!("gpt-5"), &json!("claude-haiku-5-5")).is_some());
        assert!(check(&db, &json!("claude-sonnet-5-6"), &json!("claude-haiku-5-5")).is_none());
    }
}
