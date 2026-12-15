//! A chat's own model and effort picks (TS `session_metadata.model` / `effort`): `set_model`, `set_effort` and a
//! message's `model`/`effort` keep them for the chat, every greeting and `session_state` shows them
//! (`resolveSessionModel`/`resolveSessionEffort`), and every turn of the chat runs on them (`entry.model`,
//! `getSessionEffort`). Kept for any id, as TS upserts, and dropped with the chat (`deleteSessionMetadata`).
use rusqlite::{Connection, OptionalExtension};
use serde_json::Value;

/// TS `VALID_EFFORT_VALUES`.
pub(crate) use crate::assistant::persona::EFFORT_LEVELS;

/// A message's or `set_effort`'s effort when it is one TS accepts (`"extra"`, the UI's label, is not).
pub(crate) fn valid_effort(v: &Value) -> Option<&str> {
    v.as_str().filter(|e| EFFORT_LEVELS.contains(e))
}

/// A message's model as TS keeps it (`if (parsed.model)`): a non-empty string.
pub(crate) fn given_model(v: &Value) -> Option<&str> {
    v.as_str().filter(|m| !m.is_empty())
}

/// TS `getSessionModel` and `getSessionEffort`.
pub(crate) fn stored(db: &Connection, id: &str) -> rusqlite::Result<(Option<String>, Option<String>)> {
    Ok(db
        .query_row("SELECT model,effort FROM chat_model_picks WHERE id=?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?
        .unwrap_or((None, None)))
}

/// TS `setSessionModel`.
pub(crate) fn store_model(db: &Connection, id: &str, model: &str) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO chat_model_picks(id,model) VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET model=excluded.model",
        [id, model],
    )?;
    Ok(())
}

/// What a caller asks of one pick: leave it, set it, or clear the chat's own pick so it runs on its provider's setting again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Pick {
    Keep,
    Set(String),
    Clear,
}

/// The chat's own model pick, changed as `pick` says.
pub(crate) fn apply_model(db: &Connection, id: &str, pick: &Pick) -> rusqlite::Result<()> {
    match pick {
        Pick::Keep => Ok(()),
        Pick::Set(model) => store_model(db, id, model),
        Pick::Clear => db.execute("UPDATE chat_model_picks SET model=NULL WHERE id=?1", [id]).map(|_| ()),
    }
}

/// The chat's own effort pick, changed as `pick` says.
pub(crate) fn apply_effort(db: &Connection, id: &str, pick: &Pick) -> rusqlite::Result<()> {
    match pick {
        Pick::Keep => Ok(()),
        Pick::Set(effort) => store_effort(db, id, effort),
        Pick::Clear => db.execute("UPDATE chat_model_picks SET effort=NULL WHERE id=?1", [id]).map(|_| ()),
    }
}

/// TS `setSessionEffort`.
pub(crate) fn store_effort(db: &Connection, id: &str, effort: &str) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO chat_model_picks(id,effort) VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET effort=excluded.effort",
        [id, effort],
    )?;
    Ok(())
}

/// What a message carries that TS keeps for the chat (`ws/chat.ts`, a message's `model`/`effort`/`thinking`).
pub(crate) fn store_from_message(db: &Connection, id: &str, msg: &Value) -> rusqlite::Result<()> {
    if let Some(model) = given_model(&msg["model"]) {
        store_model(db, id, model)?;
    }
    if let Some(effort) = valid_effort(&msg["effort"]) {
        store_effort(db, id, effort)?;
    }
    if let Some(on) = msg["thinking"].as_bool() {
        super::session_thinking::store(db, id, super::session_thinking::budget_of(on))?;
    }
    Ok(())
}

/// The turn runs on the chat's picks: its message's model, else the chat's (`entry.model`), and the chat's effort
/// only (`getSessionEffort(sessionId) ?? undefined`: a message's effort counts once it was kept).
pub(crate) fn apply_to_turn(msg: &mut Value, model: Option<String>, effort: Option<String>) {
    if given_model(&msg["model"]).is_none() {
        match model {
            Some(m) => msg["model"] = Value::String(m),
            None => {
                if let Some(o) = msg.as_object_mut() {
                    o.remove("model");
                }
            }
        }
    }
    match effort {
        Some(e) => msg["effort"] = Value::String(e),
        None => {
            if let Some(o) = msg.as_object_mut() {
                o.remove("effort");
            }
        }
    }
}

/// TS `deleteSessionMetadata`: the picks go with the chat.
pub(crate) fn forget(db: &Connection, id: &str) -> rusqlite::Result<()> {
    db.execute("DELETE FROM chat_model_picks WHERE id=?1", [id])?;
    super::session_thinking::forget(db, id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn picks_are_kept_for_any_id_and_a_turn_runs_on_them() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE chat_model_picks(id TEXT PRIMARY KEY,model TEXT,effort TEXT);
             CREATE TABLE chat_thinking_budgets(id TEXT PRIMARY KEY,budget INTEGER NOT NULL);",
        )
        .unwrap();
        store_from_message(&db, "draft", &json!({"model":"m1","effort":"extra","thinking":false})).unwrap();
        assert_eq!(stored(&db, "draft").unwrap(), (Some("m1".into()), None));
        store_from_message(&db, "draft", &json!({"model":"","effort":"max"})).unwrap();
        assert_eq!(stored(&db, "draft").unwrap(), (Some("m1".into()), Some("max".into())));
        assert_eq!(super::super::session_thinking::stored(&db, "draft").unwrap(), Some(0));
        let mut msg = json!({"model":"","effort":"extra"});
        let (m, e) = stored(&db, "draft").unwrap();
        apply_to_turn(&mut msg, m, e);
        assert_eq!(msg, json!({"model":"m1","effort":"max"}));
        let mut own = json!({"model":"m2","effort":"low"});
        apply_to_turn(&mut own, Some("m1".into()), None);
        assert_eq!(own, json!({"model":"m2"}));
        forget(&db, "draft").unwrap();
        assert_eq!(stored(&db, "draft").unwrap(), (None, None));
        assert_eq!(super::super::session_thinking::stored(&db, "draft").unwrap(), None);
    }
}
