//! "Always-ask limits also in Bypass" toggle stored in `settings(key='hard_limits_in_bypass')`.
//! Exact port of `src/services/smart-approval/hard-limits-in-bypass.ts` (TS `76b70b9d1`).

use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};

const KEY: &str = "hard_limits_in_bypass";

pub(crate) fn hard_limits_in_bypass(db: &Connection) -> bool {
    let raw: Option<String> = db
        .query_row("SELECT value FROM settings WHERE key=?1", [KEY], |r| r.get(0))
        .optional()
        .ok()
        .flatten();
    raw.and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .is_some_and(|v| v == Value::Bool(true))
}

pub(crate) fn set_hard_limits_in_bypass(db: &Connection, on: bool) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        rusqlite::params![KEY, json!(on).to_string()],
    )?;
    Ok(())
}
