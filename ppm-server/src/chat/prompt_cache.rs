//! The composer's prompt-cache clock and the "cache gone cold" notice (TS `promptCacheSnapshot` in `ws/chat.ts`, read
//! by `src/shared/prompt-cache-idle.ts`), and the facts a Claude turn measures for it (`claude-agent-sdk.ts`:
//! `lastContextTokens`, `lastCacheTtlMs`, `compactedAt`).
//!
//! Three facts are only known on the server: when the cache was last written, how long this install's caches live, and
//! how much transcript would be re-sent. A tab reopened the next morning has none of them, so the greeting carries them.

use crate::basic::turn_usage::LastTurnCache;
use serde_json::{json, Value};

/// What one CLI's top-level API calls said about the cache. Kept across that CLI's turns, and carried with it while it
/// waits parked, as TS keeps them across one query's turns: a turn that only reads the cache names no window, and a
/// context does not shrink between turns, so silence is no change.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct CallFacts {
    context_tokens: Option<i64>,
    cache_ttl_ms: Option<i64>,
    compacted_at: Option<i64>,
}

impl CallFacts {
    /// A top-level assistant frame: one API call's own input side and the cache window it wrote into. A call that
    /// carried an input side cached the post-compaction prefix, so a compaction before it no longer says anything.
    pub(crate) fn saw_call(&mut self, frame: &Value) {
        let context = super::context_meter::context_tokens(&frame["message"]["usage"]);
        if let Some(tokens) = context {
            self.context_tokens = Some(tokens as i64);
            self.compacted_at = None;
        }
        if let Some(ttl) = super::claude_warm::reported_cache_ttl_ms(frame) {
            self.cache_ttl_ms = Some(ttl);
        }
    }

    /// A `compact_boundary`: the conversation was replaced by a summary, so the cached prefix matches nothing now.
    pub(crate) fn compacted(&mut self, now_ms: i64) {
        self.compacted_at = Some(now_ms);
    }

    pub(crate) fn context_tokens(&self) -> Option<i64> {
        self.context_tokens
    }

    pub(crate) fn cache_ttl_ms(&self) -> Option<i64> {
        self.cache_ttl_ms
    }

    pub(crate) fn compacted_at(&self) -> Option<i64> {
        self.compacted_at
    }
}

/// The chat's last turn as this process saw it (TS `SessionEntry.lastTurn*`), set by every `done`.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Memory {
    ended_at: Option<i64>,
    prefix_tokens: Option<i64>,
    context_tokens: Option<i64>,
    cache_ttl_ms: Option<i64>,
    compacted_at: Option<i64>,
}

fn int(v: &Value) -> Option<i64> {
    v.as_f64().filter(|n| n.is_finite()).map(|n| n as i64)
}

impl Memory {
    /// A turn ended (`done`), with the usage it reported if any.
    pub(crate) fn on_done(&mut self, usage: Option<&Value>, now_ms: i64) {
        self.ended_at = Some(now_ms);
        let Some(usage) = usage.filter(|u| u.is_object()) else { return };
        let n = |key: &str| int(&usage[key]).unwrap_or(0);
        self.prefix_tokens = Some(n("inputTokens") + n("cacheReadTokens") + n("cacheWriteTokens"));
        if let Some(tokens) = int(&usage["contextTokens"]) {
            self.context_tokens = Some(tokens);
        }
        if let Some(ttl) = int(&usage["cacheTtlMs"]) {
            self.cache_ttl_ms = Some(ttl);
        }
        // Assigned whatever it says: a turn that re-cached after a compaction reports none, and that is what clears it.
        self.compacted_at = int(&usage["compactedAt"]);
    }

    /// Whether this process saw a turn end; when not, the snapshot answers from the chat's last `turn_usage` row.
    pub(crate) fn has_turn(&self) -> bool {
        self.ended_at.is_some()
    }
}

/// TS `promptCacheTtlMs` for a Claude chat: how long its prompt cache lives when the API has not said, an hour only on a
/// Claude subscription. Read from the chat's bound account, as the turn that would run on it reads its credential.
pub(crate) fn declared_ttl_ms(db: &rusqlite::Connection, home: &std::path::Path, session: &str) -> Result<i64, crate::api::Failure> {
    use rusqlite::OptionalExtension;
    let raw: Option<String> = db.query_row("SELECT value FROM settings WHERE key='ai'", [], |r| r.get(0)).optional()?;
    let ai: Value = serde_json::from_str(raw.as_deref().unwrap_or("{}")).unwrap_or(Value::Null);
    let bound: Option<String> = db
        .query_row("SELECT account FROM managed_session_accounts WHERE provider='claude' AND session=?1", [session], |r| r.get(0))
        .optional()?;
    // An account whose credentials cannot be read is no credential at all: the shell's then decide.
    let token = match bound {
        Some(id) => crate::accounts::store::tokens(db, home, "claude", &id).ok().flatten().and_then(|t| t["accessToken"].as_str().map(str::to_owned)),
        None => None,
    };
    Ok(super::claude_warm::credential_cache_ttl_ms(&ai["providers"]["claude"], token.as_deref()))
}

/// TS `bindingOutlivedCache`: whether a Claude chat's account binding has outlived the prompt cache it exists to protect.
/// A binding is worth what the cache behind it is worth, so once that cache has lapsed the chat is routed like a new
/// one; holding it regardless kept chats started days earlier on whichever account they began on.
///
/// Two bindings hold whatever the clock says: one with no completed turn behind it (it has cached nothing yet), and one
/// that differs from the account the last turn ran on (it was set since, by a pick or a forced switch, for the next turn).
pub(crate) fn binding_outlived_cache(
    db: &rusqlite::Connection,
    home: &std::path::Path,
    session: &str,
    bound: &str,
    now_ms: i64,
) -> Result<bool, crate::api::Failure> {
    let Some(last) = crate::basic::turn_usage::last_cache_state(db, session)? else { return Ok(false) };
    if last.account_id.as_deref().is_some_and(|account| account != bound) {
        return Ok(false);
    }
    let ttl = match last.cache_ttl_ms {
        Some(ttl) => ttl,
        None => declared_ttl_ms(db, home, session)?,
    };
    Ok(now_ms - last.ended_at_ms >= ttl)
}

/// The greeting's `promptCache` (TS `PromptCacheState`), or null for a provider with no prompt cache to warn about
/// (`declared_ttl_ms` None). Memory wins when it saw a turn: it is this process's own clock, with no SQLite text to
/// convert. `persisted` is read only when memory has no turn.
pub(crate) fn snapshot(memory: &Memory, persisted: Option<&LastTurnCache>, declared_ttl_ms: Option<i64>) -> Value {
    let Some(declared) = declared_ttl_ms else { return Value::Null };
    let persisted = persisted.filter(|_| !memory.has_turn());
    let ended_at = memory.ended_at.or(persisted.map(|p| p.ended_at_ms));
    let prefix = memory.prefix_tokens.or(persisted.map(|p| p.prefix_tokens));
    let context = memory.context_tokens.or(persisted.and_then(|p| p.context_tokens));
    // A window the API reported beats the guess made from the credential's shape.
    let ttl = memory.cache_ttl_ms.or(persisted.and_then(|p| p.cache_ttl_ms)).unwrap_or(declared);
    // Memory again when it saw a turn, even when that says none: a live chat that re-cached since must not be held
    // cold by the compaction its last row recorded.
    let compacted = if memory.has_turn() { memory.compacted_at } else { persisted.and_then(|p| p.compacted_at) };
    let mut out = json!({ "ttlMs": ttl });
    for (key, value) in [("lastTurnEndedAt", ended_at), ("billedPrefixTokens", prefix), ("contextTokens", context), ("compactedAt", compacted)] {
        if let Some(v) = value {
            out[key] = json!(v);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(input: u64, read: u64, write: u64, cache_creation: Value) -> Value {
        json!({"type":"assistant","message":{"usage":{"input_tokens":input,"cache_read_input_tokens":read,"cache_creation_input_tokens":write,"cache_creation":cache_creation}}})
    }

    #[test]
    fn a_call_measures_the_context_and_the_window_and_clears_a_compaction() {
        let mut f = CallFacts::default();
        f.saw_call(&call(10, 1000, 50, json!({"ephemeral_1h_input_tokens":50})));
        assert_eq!((f.context_tokens(), f.cache_ttl_ms(), f.compacted_at()), (Some(1060), Some(3_600_000), None));
        f.compacted(42);
        assert_eq!(f.compacted_at(), Some(42));
        // A frame with no input side cached nothing: the compaction stands, and the window read before stays.
        f.saw_call(&json!({"type":"assistant","message":{"usage":{"output_tokens":5}}}));
        assert_eq!((f.context_tokens(), f.cache_ttl_ms(), f.compacted_at()), (Some(1060), Some(3_600_000), Some(42)));
        // A cache read names no window: the one held stays. Its input side re-cached the summary.
        f.saw_call(&call(5, 900, 0, json!({})));
        assert_eq!((f.context_tokens(), f.cache_ttl_ms(), f.compacted_at()), (Some(905), Some(3_600_000), None));
    }

    #[test]
    fn no_declared_window_is_no_cache_to_warn_about() {
        let mut m = Memory::default();
        m.on_done(Some(&json!({"inputTokens":1})), 5);
        assert_eq!(snapshot(&m, None, None), Value::Null);
    }

    #[test]
    fn before_any_turn_only_the_window_is_sent() {
        assert_eq!(snapshot(&Memory::default(), None, Some(300_000)), json!({"ttlMs":300_000}));
    }

    #[test]
    fn a_chat_this_process_never_ran_answers_from_its_last_row() {
        let row = LastTurnCache { ended_at_ms: 1000, prefix_tokens: 50_000, context_tokens: Some(40_000), cache_ttl_ms: Some(3_600_000), compacted_at: Some(900), account_id: None };
        assert_eq!(
            snapshot(&Memory::default(), Some(&row), Some(300_000)),
            json!({"ttlMs":3_600_000,"lastTurnEndedAt":1000,"billedPrefixTokens":50_000,"contextTokens":40_000,"compactedAt":900})
        );
        // A row from before PPM read the window falls back on the credential's.
        let old = LastTurnCache { cache_ttl_ms: None, context_tokens: None, compacted_at: None, ..row };
        assert_eq!(snapshot(&Memory::default(), Some(&old), Some(300_000)), json!({"ttlMs":300_000,"lastTurnEndedAt":1000,"billedPrefixTokens":50_000}));
    }

    #[test]
    fn memory_wins_and_a_turn_that_re_cached_clears_the_rows_compaction() {
        let row = LastTurnCache { ended_at_ms: 1000, prefix_tokens: 50_000, context_tokens: Some(40_000), cache_ttl_ms: Some(3_600_000), compacted_at: Some(900), account_id: None };
        let mut m = Memory::default();
        m.on_done(Some(&json!({"inputTokens":10,"cacheReadTokens":60_000,"cacheWriteTokens":5,"contextTokens":61_000})), 2000);
        assert_eq!(snapshot(&m, Some(&row), Some(300_000)), json!({"ttlMs":300_000,"lastTurnEndedAt":2000,"billedPrefixTokens":60_015,"contextTokens":61_000}));
        // A turn with no usage moves only the clock; the figures of the turn before stay.
        m.on_done(None, 3000);
        assert_eq!(snapshot(&m, None, Some(3_600_000)), json!({"ttlMs":3_600_000,"lastTurnEndedAt":3000,"billedPrefixTokens":60_015,"contextTokens":61_000}));
        // A compaction the turn ended on is reported, and the next turn's silence clears it.
        m.on_done(Some(&json!({"inputTokens":1,"compactedAt":2500,"cacheTtlMs":3_600_000})), 4000);
        assert_eq!(snapshot(&m, None, Some(300_000))["compactedAt"], 2500);
        assert_eq!(snapshot(&m, None, Some(300_000))["ttlMs"], 3_600_000);
        m.on_done(Some(&json!({"inputTokens":1})), 5000);
        assert!(snapshot(&m, None, Some(300_000)).get("compactedAt").is_none());
    }
}
