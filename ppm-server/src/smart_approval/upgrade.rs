//! One-shot upgrade when the user answers "Turn on" to `smart-approvals-2026-11`.
//! Exact port of `src/services/smart-approval/smart-approvals-upgrade.ts` (TS `76b70b9d1`).

use crate::api;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};

/// Moves every non-assistant Ask (`default`) chat to Smart (`acceptEdits`), sets Smart as every
/// provider's default in `ai.providers`, switches on `remembered_approvals`, and records
/// `smart_approvals = {"enabled": true}`. Returns the session ids moved to Smart.
pub(crate) fn apply_smart_approvals_upgrade(db: &Connection) -> Result<Vec<String>, api::Failure> {
    let mut stmt = db.prepare(
        "SELECT m.id FROM chat_permission_modes m
         WHERE m.mode = 'default'
           AND NOT EXISTS (SELECT 1 FROM assistant_sessions a WHERE a.id = m.id)
           AND NOT EXISTS (SELECT 1 FROM chat_sessions s WHERE s.id = m.id AND s.project IS NULL)",
    )?;
    let ids: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for id in &ids {
        db.execute(
            "UPDATE chat_permission_modes SET mode = 'acceptEdits' WHERE id = ?1",
            [id],
        )?;
    }

    let mut ai = crate::chat::prepare::config(db)?;
    if let Some(providers) = ai.get_mut("providers").and_then(Value::as_object_mut) {
        for p in providers.values_mut() {
            if let Some(obj) = p.as_object_mut() {
                obj.insert("permission_mode".into(), json!("acceptEdits"));
            }
        }
    }
    db.execute(
        "INSERT INTO settings(key,value) VALUES('ai',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        [ai.to_string()],
    )?;

    let raw_rem: Option<String> = db
        .query_row(
            "SELECT value FROM settings WHERE key='remembered_approvals'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let mut rem: Value = raw_rem
        .and_then(|t| serde_json::from_str(&t).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    rem["enabled"] = json!(true);
    db.execute(
        "INSERT INTO settings(key,value) VALUES('remembered_approvals',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        [rem.to_string()],
    )?;

    db.execute(
        "INSERT INTO settings(key,value) VALUES('smart_approvals',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        [json!({ "enabled": true }).to_string()],
    )?;

    Ok(ids)
}
