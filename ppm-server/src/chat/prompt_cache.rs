//! What a reconnecting tab needs to say whether a Claude chat's prompt cache is still warm: the `promptCache` of the
//! greeting and of `ready`/`resync` (TS `promptCacheSnapshot` in `ws/chat.ts`, `getLastTurnCacheState` in `db.service.ts`).
//!
//! The chat's memory (`LastTurn`, filled from each turn's `done`) wins; a chat with no turn in this process (reopened the
//! next morning, or after a restart) answers from the `turn_usage` row its last turn wrote, which holds the same facts.

use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};

/// What this process saw of the chat's last completed turn (the `lastTurn*` fields of TS's `SessionEntry`).
#[derive(Default, Clone, Debug, PartialEq)]
pub(crate) struct LastTurn {
    ended_ms: Option<i64>,
    prefix_tokens: Option<i64>,
    context_tokens: Option<i64>,
    ttl_ms: Option<i64>,
    compacted_at: Option<i64>,
}

fn int(v: &Value) -> Option<i64> {
    v.as_f64().filter(|n| n.is_finite()).map(|n| n as i64)
}

impl LastTurn {
    /// Whether this process saw a turn of the chat end.
    pub(crate) fn has_turn(&self) -> bool {
        self.ended_ms.is_some()
    }

    /// A turn's `done`. The cache was just written, which is what the retention window is measured from. The prefix and the
    /// compaction are assigned whenever the turn reported usage (the compaction clears when an API call re-cached); the
    /// context and the window only when named, since a turn that only read the cache says nothing about either.
    pub(crate) fn done(&mut self, done: &Value, now_ms: i64) {
        self.ended_ms = Some(now_ms);
        let usage = &done["usage"];
        if !usage.is_object() {
            return;
        }
        let n = |key: &str| int(&usage[key]).unwrap_or(0);
        self.prefix_tokens = Some(n("inputTokens") + n("cacheReadTokens") + n("cacheWriteTokens"));
        if let Some(c) = int(&usage["contextTokens"]) {
            self.context_tokens = Some(c);
        }
        if let Some(t) = int(&usage["cacheTtlMs"]) {
            self.ttl_ms = Some(t);
        }
        self.compacted_at = int(&usage["compactedAt"]);
    }
}

/// The chat's last `turn_usage` row (`getLastTurnCacheState`); None when there is none or its time cannot be read.
#[derive(Debug, PartialEq)]
pub(crate) struct Persisted {
    ended_ms: i64,
    prefix_tokens: i64,
    context_tokens: Option<i64>,
    ttl_ms: Option<i64>,
    compacted_at: Option<i64>,
}

pub(crate) fn read_persisted(db: &Connection, session: &str) -> rusqlite::Result<Option<Persisted>> {
    // `recorded_at` is `datetime('now')`: UTC text with no zone.
    db.query_row(
        "SELECT input_tokens + cache_read_tokens + cache_write_tokens, context_tokens, cache_ttl_ms, compacted_at,
                CAST(strftime('%s', recorded_at) AS INTEGER) * 1000
           FROM turn_usage WHERE session_id = ?1 ORDER BY id DESC LIMIT 1",
        [session],
        |r| {
            let ended: Option<i64> = r.get(4)?;
            Ok(ended.map(|ended_ms| Persisted {
                ended_ms,
                prefix_tokens: r.get(0).unwrap_or(0),
                context_tokens: r.get(1).unwrap_or(None),
                ttl_ms: r.get(2).unwrap_or(None),
                compacted_at: r.get(3).unwrap_or(None),
            }))
        },
    )
    .optional()
    .map(Option::flatten)
}

/// The window the chat's credential implies (`promptCacheTtlMs`): the settings' `api_key` or `base_url` first, then the
/// account the chat is bound to (read, never picked), then the shell.
pub(crate) fn declared_ttl_ms(db: &Connection, home: &std::path::Path, session: &str) -> i64 {
    let provider = super::prepare::config(db).map(|c| c["providers"]["claude"].clone()).unwrap_or(Value::Null);
    let bound: Option<String> = db
        .query_row("SELECT account FROM managed_session_accounts WHERE provider='claude' AND session=?1", [session], |r| r.get(0))
        .optional()
        .ok()
        .flatten();
    let token = bound
        .and_then(|id| crate::accounts::store::tokens(db, home, "claude", &id).ok().flatten())
        .and_then(|t| t["accessToken"].as_str().map(str::to_owned));
    super::claude_warm::credential_cache_ttl_ms(&provider, token.as_deref())
}

/// The snapshot: `memory` over `persisted` over the declared window (`promptCacheSnapshot`).
pub(crate) fn snapshot(declared_ttl_ms: i64, memory: &LastTurn, persisted: Option<&Persisted>) -> Value {
    // Memory is the short-lived half: it is dropped with the entry, well inside the hour the cache lives.
    let persisted = if memory.ended_ms.is_none() { persisted } else { None };
    let ended = memory.ended_ms.or(persisted.map(|p| p.ended_ms));
    let prefix = memory.prefix_tokens.or(persisted.map(|p| p.prefix_tokens));
    let context = memory.context_tokens.or(persisted.and_then(|p| p.context_tokens));
    let ttl = memory.ttl_ms.or(persisted.and_then(|p| p.ttl_ms)).unwrap_or(declared_ttl_ms);
    // Memory first again, in the other direction: a live chat that has re-cached since holds nothing, which beats the stale
    // compaction on the row its last turn wrote.
    let compacted = if memory.ended_ms.is_some() { memory.compacted_at } else { persisted.and_then(|p| p.compacted_at) };
    let mut out = json!({ "ttlMs": ttl });
    for (key, value) in [("lastTurnEndedAt", ended), ("billedPrefixTokens", prefix), ("contextTokens", context), ("compactedAt", compacted)] {
        if let Some(v) = value {
            out[key] = json!(v);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: i64 = 3_600_000;
    const FIVE: i64 = 300_000;

    fn done(usage: Value) -> Value {
        json!({"type":"done","usage":usage})
    }

    #[test]
    fn a_chat_with_no_turn_answers_with_its_window_alone() {
        assert_eq!(snapshot(HOUR, &LastTurn::default(), None), json!({"ttlMs": HOUR}));
    }

    #[test]
    fn a_done_with_usage_sets_what_it_names_and_a_later_one_keeps_the_rest() {
        let mut last = LastTurn::default();
        last.done(&done(json!({"inputTokens": 10, "cacheReadTokens": 200, "cacheWriteTokens": 5, "contextTokens": 215, "cacheTtlMs": FIVE, "compactedAt": 99})), 1_000);
        assert_eq!(
            snapshot(HOUR, &last, None),
            json!({"ttlMs": FIVE, "lastTurnEndedAt": 1_000, "billedPrefixTokens": 215, "contextTokens": 215, "compactedAt": 99})
        );
        // The next turn re-cached: no compaction, no new window or context named — those two stay, the compaction goes.
        last.done(&done(json!({"inputTokens": 1, "cacheReadTokens": 2, "cacheWriteTokens": 3})), 2_000);
        assert_eq!(
            snapshot(HOUR, &last, None),
            json!({"ttlMs": FIVE, "lastTurnEndedAt": 2_000, "billedPrefixTokens": 6, "contextTokens": 215})
        );
    }

    #[test]
    fn a_done_without_usage_only_moves_the_time() {
        let mut last = LastTurn::default();
        last.done(&done(json!({"inputTokens": 1, "cacheReadTokens": 2, "cacheWriteTokens": 3, "compactedAt": 7})), 1_000);
        last.done(&json!({"type": "done"}), 5_000);
        assert_eq!(snapshot(HOUR, &last, None), json!({"ttlMs": HOUR, "lastTurnEndedAt": 5_000, "billedPrefixTokens": 6, "compactedAt": 7}));
    }

    #[test]
    fn the_stored_row_answers_only_while_memory_holds_no_turn() {
        let row = Persisted { ended_ms: 500, prefix_tokens: 40, context_tokens: Some(30), ttl_ms: Some(FIVE), compacted_at: Some(400) };
        assert_eq!(
            snapshot(HOUR, &LastTurn::default(), Some(&row)),
            json!({"ttlMs": FIVE, "lastTurnEndedAt": 500, "billedPrefixTokens": 40, "contextTokens": 30, "compactedAt": 400})
        );
        let mut last = LastTurn::default();
        last.done(&done(json!({"inputTokens": 1})), 9_000);
        assert_eq!(
            snapshot(HOUR, &last, Some(&row)),
            json!({"ttlMs": HOUR, "lastTurnEndedAt": 9_000, "billedPrefixTokens": 1}),
            "a live chat that re-cached has no compaction, whatever the stale row says"
        );
    }

    #[test]
    fn the_stored_row_is_read_with_its_utc_time_and_a_chat_with_none_has_none() {
        let tmp = tempfile::tempdir().unwrap();
        let server = crate::test_server(tmp.path());
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        assert_eq!(read_persisted(&db, "s").unwrap(), None);
        db.execute(
            "INSERT INTO turn_usage(session_id, input_tokens, cache_read_tokens, cache_write_tokens, context_tokens, cache_ttl_ms, recorded_at)
             VALUES('s', 1, 20, 300, 321, ?1, '2026-12-13 09:00:00')",
            [HOUR],
        )
        .unwrap();
        db.execute("INSERT INTO turn_usage(session_id, input_tokens, recorded_at) VALUES('other', 9, '2026-12-13 10:00:00')", []).unwrap();
        let row = read_persisted(&db, "s").unwrap().unwrap();
        assert_eq!(row, Persisted { ended_ms: 1_797_152_400_000, prefix_tokens: 321, context_tokens: Some(321), ttl_ms: Some(HOUR), compacted_at: None });
    }
}
