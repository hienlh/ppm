//! Per-turn token accounting for one chat: recorded when a Claude turn ends, listed by `GET .../sessions/:id/usage`.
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

/// What a turn's `done` also carries beside the token split (TS `buildTurnUsage`'s options): the context the last API call
/// held, the cache window the API reported, and when the chat was compacted if no call has re-cached since. Absent when the
/// turn measured none.
#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct Extra {
    pub(crate) context_tokens: Option<i64>,
    pub(crate) cache_ttl_ms: Option<i64>,
    pub(crate) compacted_at: Option<i64>,
}

/// Keeps the turn's split of tokens from the result's `modelUsage`: summed over the models, labelled by the one
/// holding the largest prefix. A result with no usage records nothing.
pub(crate) fn record(
    c: &Connection,
    session: &str,
    result: &Value,
    cold_reason: Option<&str>,
    extra: Extra,
) -> rusqlite::Result<Option<Value>> {
    let usage = if result["modelUsage"].is_object() { &result["modelUsage"] } else { &result["model_usage"] };
    let Some(models) = usage.as_object().filter(|m| !m.is_empty()) else { return Ok(None) };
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
    let cold_reason = cold_reason.filter(|r| !r.is_empty());
    let cold_start: i64 = if cold_reason.is_some() { 1 } else { 0 };
    c.execute(
        "INSERT INTO turn_usage(session_id, model, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, context_window, cost_usd, cold_start, cold_reason, context_tokens, cache_ttl_ms, compacted_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
        rusqlite::params![session, model, input, output, read, write, window, cost, cold_start, cold_reason, extra.context_tokens, extra.cache_ttl_ms, extra.compacted_at],
    )?;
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
        "coldStart": cold_start == 1,
    });
    if let Some(reason) = cold_reason {
        out["coldReason"] = json!(reason);
    }
    for (key, value) in [("contextTokens", extra.context_tokens), ("cacheTtlMs", extra.cache_ttl_ms), ("compactedAt", extra.compacted_at)] {
        if let Some(v) = value {
            out[key] = json!(v);
        }
    }
    Ok(Some(out))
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
