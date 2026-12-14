//! Per-turn token accounting for one chat: recorded when a Claude or Codex turn ends, listed by
//! `GET .../sessions/:id/usage`, read back for the prompt-cache clock (`last_cache_state`).
use crate::api::{chat_project_path, db, ok, Failure, Reply};
use crate::Server;
use axum::{
    extract::{Path, RawQuery, State},
    http::StatusCode,
    routing::get,
    Router,
};
use rusqlite::Connection;
use serde_json::{json, Value};

pub fn routes() -> Router<Server> {
    Router::new().route("/api/project/{name}/chat/sessions/{id}/usage", get(list))
}

/// What a turn's usage carries beyond `modelUsage` (TS `buildTurnUsage`'s options): why its CLI started cold, the
/// account that served it, and the prompt-cache facts measured from the turn's own top-level API calls.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct TurnFacts {
    pub(crate) cold_reason: Option<String>,
    /// The prompt cache is scoped per account: a cold prefix after a move between accounts has its own cause.
    pub(crate) account_id: Option<String>,
    pub(crate) account_label: Option<String>,
    /// The context the last top-level call held (`TurnUsage.contextTokens`), never a figure summed over calls.
    pub(crate) context_tokens: Option<i64>,
    /// The cache window the API reported, when it reported one.
    pub(crate) cache_ttl_ms: Option<i64>,
    /// A compaction nothing re-cached after, which left the session's cache gone.
    pub(crate) compacted_at: Option<i64>,
}

/// Keeps the turn's split of tokens from the result's `modelUsage`: summed over the models, labelled by the one
/// holding the largest prefix (TS `buildTurnUsage`). A result with no usage records nothing.
pub(crate) fn record(c: &Connection, session: &str, result: &Value, facts: &TurnFacts) -> rusqlite::Result<Option<Value>> {
    let Some(out) = usage_of(result, facts) else { return Ok(None) };
    insert(c, session, &out)?;
    Ok(Some(out))
}

/// The `done` event's `usage` for a Claude result (TS `buildTurnUsage`), or None when it reported no `modelUsage`.
pub(crate) fn usage_of(result: &Value, facts: &TurnFacts) -> Option<Value> {
    let usage = if result["modelUsage"].is_object() { &result["modelUsage"] } else { &result["model_usage"] };
    let models = usage.as_object().filter(|m| !m.is_empty())?;
    let (mut input, mut output, mut read, mut write, mut cost) = (0i64, 0i64, 0i64, 0i64, 0f64);
    let (mut model, mut window, mut top) = (String::new(), 0i64, -1i64);
    for (name, u) in models {
        let n = |key: &str| u[key].as_f64().unwrap_or(0.0) as i64;
        let (i, r, w) = (n("inputTokens"), n("cacheReadInputTokens"), n("cacheCreationInputTokens"));
        input += i;
        output += n("outputTokens");
        read += r;
        write += w;
        cost += u["costUSD"].as_f64().unwrap_or(0.0);
        if i + r + w > top {
            top = i + r + w;
            model = name.clone();
            window = n("contextWindow");
        }
    }
    let cold_reason = facts.cold_reason.as_deref().filter(|r| !r.is_empty());
    let prefix = input + read + write;
    let mut out = json!({
        "model": model,
        "inputTokens": input,
        "outputTokens": output,
        "cacheReadTokens": read,
        "cacheWriteTokens": write,
        "contextWindow": window,
        "costUsd": cost,
        "cacheHitRate": if prefix > 0 { read as f64 / prefix as f64 } else { 0.0 },
        "coldStart": cold_reason.is_some(),
    });
    // Non-empty strings only, as `buildTurnUsage` spreads them; the numbers whenever they were measured.
    for (key, value) in [("coldReason", cold_reason), ("accountId", facts.account_id.as_deref()), ("accountLabel", facts.account_label.as_deref())] {
        if let Some(v) = value.filter(|v| !v.is_empty()) {
            out[key] = json!(v);
        }
    }
    for (key, value) in [("contextTokens", facts.context_tokens), ("cacheTtlMs", facts.cache_ttl_ms), ("compactedAt", facts.compacted_at)] {
        if let Some(v) = value {
            out[key] = json!(v);
        }
    }
    Some(out)
}

/// Writes one turn's usage as its `done` event names it (for Codex, the provider's usage with its account added):
/// every column of the row, the five the prompt-cache clock and the account choice read back included (TS
/// `insertTurnUsage`).
pub(crate) fn insert(c: &Connection, session: &str, usage: &Value) -> rusqlite::Result<()> {
    let int = |key: &str| usage[key].as_f64().filter(|v| v.is_finite()).map(|v| v as i64);
    let text = |key: &str| usage[key].as_str().filter(|v| !v.is_empty()).map(str::to_owned);
    c.execute(
        "INSERT INTO turn_usage(session_id, model, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, context_window, cost_usd, cold_start, cold_reason, account_id, account_label, context_tokens, cache_ttl_ms, compacted_at) \
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)",
        rusqlite::params![
            session,
            usage["model"].as_str(),
            int("inputTokens").unwrap_or(0),
            int("outputTokens").unwrap_or(0),
            int("cacheReadTokens").unwrap_or(0),
            int("cacheWriteTokens").unwrap_or(0),
            int("contextWindow"),
            usage["costUsd"].as_f64(),
            i64::from(usage["coldStart"] == true),
            text("coldReason"),
            text("accountId"),
            text("accountLabel"),
            int("contextTokens"),
            int("cacheTtlMs"),
            int("compactedAt"),
        ],
    )?;
    Ok(())
}

/// When a chat last wrote its prompt cache, and what writing it again would cost (TS `getLastTurnCacheState`): its
/// last `turn_usage` row. Memory forgets a chat long before the hour its cache lives is over; this row does not.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LastTurnCache {
    pub(crate) ended_at_ms: i64,
    pub(crate) prefix_tokens: i64,
    pub(crate) context_tokens: Option<i64>,
    pub(crate) cache_ttl_ms: Option<i64>,
    pub(crate) compacted_at: Option<i64>,
    /// The account that cache was written on.
    pub(crate) account_id: Option<String>,
}

pub(crate) fn last_cache_state(c: &Connection, session: &str) -> rusqlite::Result<Option<LastTurnCache>> {
    use rusqlite::OptionalExtension;
    let row = c
        .query_row(
            "SELECT input_tokens, cache_read_tokens, cache_write_tokens, context_tokens, cache_ttl_ms, compacted_at, account_id, recorded_at \
             FROM turn_usage WHERE session_id = ?1 ORDER BY id DESC LIMIT 1",
            [session],
            |r| {
                let n = |i: usize| r.get::<_, Option<i64>>(i).map(Option::unwrap_or_default);
                Ok((
                    n(0)? + n(1)? + n(2)?,
                    r.get::<_, Option<i64>>(3)?,
                    r.get::<_, Option<i64>>(4)?,
                    r.get::<_, Option<i64>>(5)?,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, Option<String>>(7)?,
                ))
            },
        )
        .optional()?;
    let Some((prefix_tokens, context_tokens, cache_ttl_ms, compacted_at, account_id, recorded_at)) = row else { return Ok(None) };
    // `datetime('now')` is UTC with no zone written: read as local time it would be hours adrift.
    let Some(ended_at_ms) = recorded_at.as_deref().and_then(sqlite_utc_ms) else { return Ok(None) };
    Ok(Some(LastTurnCache { ended_at_ms, prefix_tokens, context_tokens, cache_ttl_ms, compacted_at, account_id: account_id.filter(|a| !a.is_empty()) }))
}

/// `YYYY-MM-DD HH:MM:SS` (SQLite's `datetime('now')`, UTC) as milliseconds since the epoch.
fn sqlite_utc_ms(text: &str) -> Option<i64> {
    format!("{}Z", text.trim().replacen(' ', "T", 1)).parse::<jiff::Timestamp>().ok().map(|t| t.as_millisecond())
}

/// `Math.min(Number(text) || 30, 200)`: the reference's reading of `?limit=`, which lets a negative number through.
fn limit_of(text: Option<&str>) -> Result<i64, Failure> {
    let number = match text.map(str::trim) {
        None => 0.0,
        Some("") => 0.0,
        Some(t) => {
            if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
                i64::from_str_radix(hex, 16).map(|n| n as f64).unwrap_or(f64::NAN)
            } else if let Some(bin) = t.strip_prefix("0b").or_else(|| t.strip_prefix("0B")) {
                i64::from_str_radix(bin, 2).map(|n| n as f64).unwrap_or(f64::NAN)
            } else if let Some(oct) = t.strip_prefix("0o").or_else(|| t.strip_prefix("0O")) {
                i64::from_str_radix(oct, 8).map(|n| n as f64).unwrap_or(f64::NAN)
            } else {
                match t {
                    "Infinity" | "+Infinity" => f64::INFINITY,
                    "-Infinity" => f64::NEG_INFINITY,
                    _ if t.eq_ignore_ascii_case("inf") || t.eq_ignore_ascii_case("nan") || t.eq_ignore_ascii_case("infinity") => f64::NAN,
                    _ => t.parse::<f64>().unwrap_or(f64::NAN),
                }
            }
        }
    };
    let n = if number.is_nan() || number == 0.0 { 30.0 } else { number };
    let n = n.min(200.0);
    if n.is_infinite() {
        return Ok(-1);
    }
    if n.fract() != 0.0 {
        return Err(Failure(StatusCode::INTERNAL_SERVER_ERROR, "datatype mismatch".into()));
    }
    Ok(n as i64)
}

async fn list(State(s): State<Server>, Path((name, id)): Path<(String, String)>, RawQuery(raw): RawQuery) -> Reply {
    let q = super::query_first(raw.as_deref());
    let limit = limit_of(q.get("limit").map(String::as_str))?;
    let home = s.home.clone();
    db(s, move |c| {
        chat_project_path(c, &home, &name)?;
        let mut st = c.prepare(
            "SELECT id, recorded_at, model, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, context_window, cost_usd, cold_start, cold_reason, account_id, account_label
             FROM turn_usage WHERE session_id=?1 ORDER BY id DESC LIMIT ?2",
        )?;
        let turns = st
            .query_map(rusqlite::params![id, limit], |r| {
                let (input, read, write): (i64, i64, i64) = (r.get(3)?, r.get(5)?, r.get(6)?);
                let prefix = input + read + write;
                let mut usage = json!({
                    "model": r.get::<_, Option<String>>(2)?.unwrap_or_else(|| "unknown".into()),
                    "inputTokens": input, "outputTokens": r.get::<_, i64>(4)?, "cacheReadTokens": read, "cacheWriteTokens": write,
                    "contextWindow": r.get::<_, Option<i64>>(7)?.unwrap_or(0), "costUsd": r.get::<_, Option<f64>>(8)?.unwrap_or(0.0),
                    "cacheHitRate": if prefix > 0 { read as f64 / prefix as f64 } else { 0.0 },
                    "coldStart": r.get::<_, i64>(9)? == 1,
                });
                for (key, index) in [("coldReason", 10), ("accountId", 11), ("accountLabel", 12)] {
                    if let Some(v) = r.get::<_, Option<String>>(index)?.filter(|v| !v.is_empty()) {
                        usage[key] = json!(v);
                    }
                }
                Ok(json!({"id": r.get::<_, i64>(0)?, "recordedAt": r.get::<_, Option<String>>(1)?, "usage": usage}))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(ok(json!({ "turns": turns })))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        // `schema::ensure` upgrades the server's `projects` table, which the storage layer creates.
        c.execute_batch("CREATE TABLE projects(name TEXT PRIMARY KEY, path TEXT)").unwrap();
        crate::basic::schema::ensure(&c).unwrap();
        c
    }

    fn result() -> Value {
        json!({"modelUsage":{
            "claude-opus":{"inputTokens":10,"outputTokens":20,"cacheReadInputTokens":3000,"cacheCreationInputTokens":40,"contextWindow":200000,"costUSD":0.5},
            "claude-haiku":{"inputTokens":1,"outputTokens":2,"cacheReadInputTokens":0,"cacheCreationInputTokens":0,"contextWindow":200000,"costUSD":0.01}
        }})
    }

    #[test]
    fn a_claude_turn_writes_every_column_ts_writes() {
        let c = db();
        let facts = TurnFacts {
            cold_reason: Some("resume".into()),
            account_id: Some("acct-1".into()),
            account_label: Some("Main".into()),
            context_tokens: Some(3050),
            cache_ttl_ms: Some(3_600_000),
            compacted_at: Some(1_796_100_000_000),
        };
        let usage = record(&c, "s1", &result(), &facts).unwrap().unwrap();
        assert_eq!(usage["model"], "claude-opus");
        assert_eq!(usage["accountId"], "acct-1");
        assert_eq!(usage["accountLabel"], "Main");
        assert_eq!(usage["contextTokens"], 3050);
        assert_eq!(usage["cacheTtlMs"], 3_600_000);
        assert_eq!(usage["compactedAt"], 1_796_100_000_000i64);
        assert_eq!(usage["coldStart"], true);
        let row: Value = c
            .query_row(
                "SELECT json_array(model, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, context_window, cold_start, cold_reason, account_id, account_label, context_tokens, cache_ttl_ms, compacted_at) FROM turn_usage",
                [],
                |r| r.get::<_, String>(0),
            )
            .map(|t| serde_json::from_str(&t).unwrap())
            .unwrap();
        assert_eq!(row, json!(["claude-opus", 11, 22, 3000, 40, 200000, 1, "resume", "acct-1", "Main", 3050, 3_600_000, 1_796_100_000_000i64]));
    }

    #[test]
    fn what_was_not_measured_stays_null_and_out_of_the_done_usage() {
        let c = db();
        let usage = record(&c, "s1", &result(), &TurnFacts::default()).unwrap().unwrap();
        for key in ["coldReason", "accountId", "accountLabel", "contextTokens", "cacheTtlMs", "compactedAt"] {
            assert!(usage.get(key).is_none(), "{key}");
        }
        assert_eq!(usage["coldStart"], false);
        let nulls: i64 = c
            .query_row(
                "SELECT (cold_reason IS NULL) + (account_id IS NULL) + (account_label IS NULL) + (context_tokens IS NULL) + (cache_ttl_ms IS NULL) + (compacted_at IS NULL) FROM turn_usage",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(nulls, 6);
        assert_eq!(record(&c, "s1", &json!({"modelUsage":{}}), &TurnFacts::default()).unwrap(), None);
    }

    #[test]
    fn the_last_row_is_read_back_as_utc() {
        let c = db();
        assert_eq!(last_cache_state(&c, "s1").unwrap(), None);
        c.execute(
            "INSERT INTO turn_usage(session_id, input_tokens, cache_read_tokens, cache_write_tokens, account_id, cache_ttl_ms, recorded_at) VALUES('s1', 1, 2, 3, 'old', 300000, '2026-12-01 09:00:00')",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO turn_usage(session_id, input_tokens, cache_read_tokens, cache_write_tokens, context_tokens, cache_ttl_ms, compacted_at, account_id, recorded_at) VALUES('s1', 10, 2000, 30, 1500, 3600000, 7, 'acct-1', '2026-12-01 10:00:00')",
            [],
        )
        .unwrap();
        let last = last_cache_state(&c, "s1").unwrap().unwrap();
        assert_eq!(
            last,
            LastTurnCache {
                ended_at_ms: "2026-12-01T10:00:00Z".parse::<jiff::Timestamp>().unwrap().as_millisecond(),
                prefix_tokens: 2040,
                context_tokens: Some(1500),
                cache_ttl_ms: Some(3_600_000),
                compacted_at: Some(7),
                account_id: Some("acct-1".into()),
            }
        );
    }

    #[test]
    fn a_codex_usage_is_written_as_given_with_its_account() {
        let c = db();
        let mut usage = crate::chat::codex_usage::turn(&json!({"tokenUsage":{"last":{"inputTokens":1000,"cachedInputTokens":800,"outputTokens":50},"modelContextWindow":400000}}), "gpt-5").unwrap();
        usage["accountId"] = json!("cx-1");
        usage["accountLabel"] = json!("Work");
        insert(&c, "thread-1", &usage).unwrap();
        let row: String = c
            .query_row("SELECT json_array(model, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, context_window, cost_usd, cold_start, account_id, account_label) FROM turn_usage WHERE session_id='thread-1'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(serde_json::from_str::<Value>(&row).unwrap(), json!(["gpt-5", 200, 50, 800, 0, 400000, 0.0, 0, "cx-1", "Work"]));
    }
}
