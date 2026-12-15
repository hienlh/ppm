//! Writing one setting through its pane's route, and undoing a change the Assistant made. Shared by the tools (which
//! ask first), the Changes tab and Telegram (where the user's own press is the approval). Every write is
//! compare-and-set: what was shown is read again just before, and a value that moved in between is left alone.
use super::settings_catalog::{check_value, format_value, same_value, Lookup, Spec, WriteCall};
use super::settings_entries::lookup;
use super::settings_log::{self as log, NewChange};
use super::settings_route::{CallRoute, RouteResult};
use crate::api::{self, Failure};
use crate::Server;
use rusqlite::Connection;
use serde_json::{json, Value};

/// The route call that stores `value` for `key`, as the pane makes it.
pub fn write_call(db: &Connection, key: &str, value: &Value) -> Result<WriteCall, Failure> {
    match lookup(db, key) {
        Lookup::Setting(entry) => Ok((entry.write)(db, value)),
        _ => Err(api::bad(format!("\"{key}\" is not a setting the Assistant changes"))),
    }
}

/// Calls the route that stores `value`. A GET or DELETE carries no body.
pub async fn call(route: &CallRoute, call: WriteCall) -> RouteResult {
    let bodyless = call.method == "GET" || call.method == "DELETE";
    route(call.method, call.path, if bodyless { None } else { Some(call.body) }).await
}

/// Why `row` cannot be undone now, or None when it can.
pub fn undo_block_for(db: &Connection, row: &Value) -> Option<Value> {
    let not_undoable = |detail: &str| Some(json!({"reason":"not_undoable","detail":detail}));
    if !row["undoneAt"].is_null() {
        return Some(json!({"reason":"undone"}));
    }
    if !row["undoes"].is_null() {
        return not_undoable("It put an earlier change back; change the setting again instead.");
    }
    if crate::org::rules::assistant_log::is_rules(row) {
        return crate::org::rules::assistant_log::undo_block(db, row);
    }
    match row["kind"].as_str() {
        Some("install") => return not_undoable("Remove it with Uninstall instead."),
        Some("action") => return not_undoable("It was a one-off action; running it again does not put anything back."),
        Some("uninstall") => return not_undoable("Install it again instead."),
        _ => {}
    }
    let Lookup::Setting(entry) = lookup(db, row["key"].as_str().unwrap_or("")) else {
        return not_undoable("This setting can no longer be changed from here.");
    };
    // "Not set here" is a value an optional number goes back to (a project's own limit dropped again).
    if row["before"].is_null() && !matches!(entry.spec, Spec::OptionalInt { .. } | Spec::Decimal { unset: Some(_), .. }) {
        return not_undoable("It had no value before this change.");
    }
    if let Some(why) = entry.never.and_then(|never| never(&row["before"])) {
        return not_undoable(format!("{why} {}", super::settings_catalog::offer_user(entry.category, &entry.key)).as_str());
    }
    if check_value(&entry, &row["before"]).is_err() {
        return not_undoable("The old value is no longer a valid one.");
    }
    let current = (entry.read)(db);
    if !same_value(&current, &row["after"]) {
        return Some(json!({"reason":"moved","current":format_value(&entry, &current)}));
    }
    None
}

pub fn undo_block_text(block: &Value) -> String {
    match block["reason"].as_str() {
        Some("undone") => "That change was already undone.".into(),
        Some("moved") => format!("It was changed again since (now {}), so it is left as it is.", block["current"].as_str().unwrap_or("")),
        _ => block["detail"].as_str().unwrap_or("It cannot be undone.").to_owned(),
    }
}

pub struct UndoOpts {
    /// `full`, `card` or `user` (the user's own Undo button).
    pub approval: &'static str,
    /// `ppm` or `telegram`.
    pub origin: &'static str,
    pub session_id: Option<String>,
}

pub enum UndoOutcome {
    Done { row: Value, undone: Value },
    /// `block` is set when the change cannot be undone as things stand (moved, already undone, not undoable).
    Failed { error: String, block: Option<Value> },
}

/// What the first step of an undo decided, found inside one database call.
enum Claimed {
    Failed(UndoOutcome),
    Ready { row: Value, write: WriteCall },
}

/// Puts row `id`'s old value back, as the user (a button) or after a card the caller already got through. Records the
/// undo as its own row and marks the original; a failed write gives the claim back.
pub async fn undo_setting_change(s: &Server, route: &CallRoute, id: i64, opts: UndoOpts) -> Result<UndoOutcome, Failure> {
    let rules = api::db(s.clone(), move |db| Ok(log::get(db, id)?.is_some_and(|r| crate::org::rules::assistant_log::is_rules(&r)))).await?;
    if rules { return crate::org::rules::assistant_log::undo(s, id, opts).await; }
    let claimed = api::db(s.clone(), move |db| {
        let Some(row) = log::get(db, id)? else {
            return Ok(Claimed::Failed(UndoOutcome::Failed { error: "There is no such change.".into(), block: None }));
        };
        if let Some(block) = undo_block_for(db, &row) {
            return Ok(Claimed::Failed(UndoOutcome::Failed { error: undo_block_text(&block), block: Some(block) }));
        }
        let write = write_call(db, row["key"].as_str().unwrap_or(""), &row["before"])?;
        // Claimed first, so a second press (the chat card and Telegram at once) does nothing.
        if !log::claim_undo(db, id, crate::notifications::now_ms())? {
            let block = json!({"reason":"undone"});
            return Ok(Claimed::Failed(UndoOutcome::Failed { error: undo_block_text(&block), block: Some(block) }));
        }
        Ok(Claimed::Ready { row, write })
    })
    .await?;
    let (row, write) = match claimed {
        Claimed::Failed(outcome) => return Ok(outcome),
        Claimed::Ready { row, write } => (row, write),
    };
    let result = call(route, write).await;
    let events = s.clone();
    api::db(s.clone(), move |db| {
        if !result.ok {
            log::release_undo(db, id)?;
            return Ok(UndoOutcome::Failed { error: format!("It was not undone: {}", result.error_text()), block: None });
        }
        let now = crate::notifications::now_ms();
        let undo = log::record(
            db,
            &NewChange {
                session_id: opts.session_id, origin: opts.origin, approval: opts.approval, kind: "setting", key: row["key"].as_str().unwrap_or("").into(),
                label: row["label"].as_str().unwrap_or("").into(), before: row["after"].clone(), after: row["before"].clone(),
                before_text: row["afterText"].as_str().map(str::to_owned), after_text: row["beforeText"].as_str().map(str::to_owned), note: None, undoes: Some(id),
            },
            now,
        )?;
        log::mark_undone(db, id, undo["id"].as_i64().unwrap_or(0), now)?;
        log::announce(&events);
        let mut undone = row;
        undone["undoneAt"] = undo["at"].clone();
        undone["undoneBy"] = undo["id"].clone();
        Ok(UndoOutcome::Done { row: undo, undone })
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::settings_log::tests::scratch;

    fn put_row(db: &Connection, key: &str, value: Value) {
        db.execute("INSERT OR REPLACE INTO settings(key,value) VALUES(?1,?2)", rusqlite::params![key, value.to_string()]).unwrap();
    }
    fn setting_change(db: &Connection, key: &str, before: Value, after: Value) -> Value {
        log::record(
            db,
            &NewChange {
                session_id: None, origin: "ppm", approval: "full", kind: "setting", key: key.into(), label: "L".into(), before, after, before_text: None, after_text: None,
                note: None, undoes: None,
            },
            1,
        )
        .unwrap()
    }

    #[test]
    fn an_undo_is_blocked_unless_the_setting_still_holds_what_the_change_wrote() {
        let db = scratch();
        db.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);").unwrap();
        put_row(&db, "device_name", json!("New"));
        let row = setting_change(&db, "device_name", json!("Old"), json!("New"));
        assert_eq!(undo_block_for(&db, &row), None);

        put_row(&db, "device_name", json!("Third"));
        let moved = undo_block_for(&db, &row).unwrap();
        assert_eq!(moved, json!({"reason":"moved","current":"Third"}));
        assert_eq!(undo_block_text(&moved), "It was changed again since (now Third), so it is left as it is.");

        // A value the catalog would refuse now, a setting no longer offered, a row with no old value, an undo row.
        put_row(&db, "device_name", json!("New"));
        let invalid = setting_change(&db, "device_name", json!("x".repeat(101)), json!("New"));
        assert_eq!(undo_block_for(&db, &invalid).unwrap()["detail"], "The old value is no longer a valid one.");
        let gone = setting_change(&db, "auth.token", json!("a"), json!("b"));
        assert_eq!(undo_block_for(&db, &gone).unwrap()["detail"], "This setting can no longer be changed from here.");
        let unset = setting_change(&db, "device_name", Value::Null, json!("New"));
        assert_eq!(undo_block_for(&db, &unset).unwrap()["detail"], "It had no value before this change.");
        let mut undo = row.clone();
        undo["undoes"] = json!(1);
        assert!(undo_block_for(&db, &undo).unwrap()["detail"].as_str().unwrap().starts_with("It put an earlier change back"));
        let mut done = row.clone();
        done["undoneAt"] = json!(5);
        assert_eq!(undo_block_for(&db, &done), Some(json!({"reason":"undone"})));
        let mut install = row;
        install["kind"] = json!("install");
        assert_eq!(undo_block_for(&db, &install).unwrap()["detail"], "Remove it with Uninstall instead.");
    }
}
