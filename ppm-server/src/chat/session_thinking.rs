//! A chat's own thinking pick (TS `session_metadata.thinking_budget`): the chat's thinking toggle (`set_thinking`), a
//! message's `thinking` and a prewarm's set it, on = adaptive (-1), off = 0, and it wins over the provider's
//! `thinking_budget_tokens` for every turn of that chat (`getSessionThinking`, `resolveSessionThinkingEnabled`).
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};

/// TS `THINKING_ADAPTIVE`: thinking on, the model picks how much.
pub(crate) const ADAPTIVE: i64 = -1;

/// The budget a thinking pick stores (`parsed.thinking ? THINKING_ADAPTIVE : 0`).
pub(crate) fn budget_of(enabled: bool) -> i64 {
    if enabled { ADAPTIVE } else { 0 }
}

/// TS `getSessionThinking`.
pub(crate) fn stored(db: &Connection, id: &str) -> rusqlite::Result<Option<i64>> {
    db.query_row("SELECT budget FROM chat_thinking_budgets WHERE id=?1", [id], |r| r.get(0)).optional()
}

/// TS `setSessionThinking`: an upsert for any id, whether or not the chat has a row yet.
pub(crate) fn store(db: &Connection, id: &str, budget: i64) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO chat_thinking_budgets(id,budget) VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET budget=excluded.budget",
        rusqlite::params![id, budget],
    )?;
    Ok(())
}

/// TS `deleteSessionMetadata`: the pick goes with the chat (the table no longer cascades from `chat_sessions`).
pub(crate) fn forget(db: &Connection, id: &str) -> rusqlite::Result<()> {
    db.execute("DELETE FROM chat_thinking_budgets WHERE id=?1", [id])?;
    Ok(())
}

/// TS `isThinkingEnabled(session, config)`: the chat's pick, else the provider's budget; nothing set is on, 0 is off.
pub(crate) fn enabled(session: Option<i64>, provider: &Value) -> bool {
    match session {
        Some(b) => b != 0,
        None => provider["thinking_budget_tokens"].as_f64().is_none_or(|b| b != 0.0),
    }
}

/// This turn's copy of the AI settings with the chat's pick standing in for the provider's budget (TS
/// `opts.thinkingBudget ?? config.thinking_budget_tokens`).
pub(crate) fn apply(ai: &mut Value, provider: &str, session: Option<i64>) {
    if let Some(b) = session {
        ai["providers"][provider]["thinking_budget_tokens"] = json!(b);
    }
}
