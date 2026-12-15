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

/// Claude's running totals after one turn: what `total_cost_usd` and the usage summed over the CLI's life said, as a
/// `turn_usage` row keeps them (cost summed over `modelUsage`, so a hair off `total_cost_usd` when several models ran).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Totals {
    pub(crate) cost: f64,
    pub(crate) input: f64,
    pub(crate) output: f64,
    pub(crate) cache_read: f64,
    pub(crate) cache_write: f64,
}

/// How far apart two readings of one running total may be and still be the same: summing `modelUsage[].costUSD` lands
/// ~1e-14 off `total_cost_usd`.
fn slack(total: f64) -> f64 {
    1e-6 + 1e-9 * total.abs()
}

/// What one turn spent, from Claude's running totals: `now` less the totals the turn started from, read off `earlier`
/// (the chat's turns before it, oldest first). The one place both the scorecard and the usage list take a turn's part.
///
/// The totals count from the CLI's start, so they never go down while one CLI lives: the newest earlier reading that is
/// not above `now` is then the turn just before, in the same CLI. A new CLI (a resume, an account switch, changed
/// options) starts from whatever it restores, often a little below where the last one stopped (793.90 → 787.25):
/// its first turn falls back to the newest earlier reading not above `now`, which is the nearest guess at that restore.
/// `cold_start` is not used: a chat's first turn after a server start reads as warm even though its CLI is new. Each
/// figure is taken on its own and never below 0; with nothing earlier the turn spent all of `now`.
pub(crate) fn turn_part(earlier: &[Totals], now: Totals) -> Totals {
    let part = |pick: fn(&Totals) -> f64| {
        let total = pick(&now);
        let from = earlier.iter().rev().map(pick).find(|v| *v <= total + slack(total)).unwrap_or(0.0);
        (total - from).max(0.0)
    };
    Totals {
        cost: part(|t| t.cost),
        input: part(|t| t.input),
        output: part(|t| t.output),
        cache_read: part(|t| t.cache_read),
        cache_write: part(|t| t.cache_write),
    }
}

/// Every turn's part of a chat's totals, oldest first (`turn_part` of each row against the rows before it).
#[allow(dead_code)] // The usage list's per-turn figures (ppm/168) read it; the scorecard reads `turn_part`.
pub(crate) fn turn_parts(rows: &[Totals]) -> Vec<Totals> {
    (0..rows.len()).map(|k| turn_part(&rows[..k], rows[k])).collect()
}

/// The totals `session`'s turns had reached before the turn that ran from `started_ms` to `ended_ms` and reported
/// `now` (each figure when known), oldest first. That turn's own row is written before its `done` and is left out: it
/// is the newest row recorded since the turn started whose total matches `now`; without one, only rows recorded before
/// the turn started count (`recorded_at` keeps whole seconds).
pub(crate) fn totals_before(
    c: &Connection,
    session: &str,
    started_ms: i64,
    ended_ms: i64,
    now: (Option<f64>, Option<f64>),
) -> rusqlite::Result<Vec<Totals>> {
    let mut st = c.prepare_cached(
        "SELECT coalesce(CAST(strftime('%s', recorded_at) AS INTEGER), 0) * 1000, coalesce(cost_usd, 0), input_tokens, output_tokens,
           cache_read_tokens, cache_write_tokens
         FROM turn_usage WHERE session_id=?1 ORDER BY id",
    )?;
    let rows: Vec<(i64, Totals)> = st
        .query_map([session], |r| {
            let n = |i: usize| r.get::<_, i64>(i).map(|n| n as f64);
            Ok((r.get(0)?, Totals { cost: r.get(1)?, input: n(2)?, output: n(3)?, cache_read: n(4)?, cache_write: n(5)? }))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let since = started_ms.div_euclid(1000) * 1000;
    let is_own = |t: &Totals| match now {
        (Some(cost), _) => (t.cost - cost).abs() <= slack(cost),
        (None, Some(input)) => t.input == input,
        (None, None) => false,
    };
    let own = rows.iter().rposition(|(at, t)| *at >= since && *at <= ended_ms + 2000 && is_own(t));
    Ok(match own {
        Some(k) => rows[..k].iter().map(|r| r.1).collect(),
        None => rows.iter().filter(|(at, _)| *at <= started_ms).map(|r| r.1).collect(),
    })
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

    fn t(cost: f64, input: f64) -> Totals {
        Totals { cost, input, ..Totals::default() }
    }

    #[test]
    fn a_turns_part_is_read_against_the_newest_total_not_above_it() {
        let rows = [t(1.0, 100.0), t(1.5, 160.0), t(3.0, 360.0), t(0.8, 40.0), t(1.2, 60.0), t(1.9, 95.0)];
        let got: Vec<(f64, f64)> = turn_parts(&rows).iter().map(|p| (p.cost, p.input)).collect();
        // The new CLI at 0.8 climbs past the old CLI's 1.5: 1.9 is 0.7 over its own 1.2, not 0.4 over 1.5.
        let want = [(1.0, 100.0), (0.5, 60.0), (1.5, 200.0), (0.8, 40.0), (0.4, 20.0), (0.7, 35.0)];
        for (g, w) in got.iter().zip(want) {
            assert!((g.0 - w.0).abs() < 1e-9 && g.1 == w.1, "{got:?}");
        }
        // The same total read twice (summed models land 1e-14 under it) is the same: nothing spent, never negative.
        assert!(turn_part(&[t(2.0 - 1e-14, 5.0)], t(2.0, 5.0)).cost < 1e-12);
        assert_eq!(turn_part(&[t(2.0, 5.0)], t(2.0 - 1e-14, 5.0)).cost, 0.0);
        assert_eq!(turn_part(&[], t(0.3, 7.0)), t(0.3, 7.0));
    }

    #[test]
    fn the_turns_own_row_and_rows_after_it_are_not_before_it() {
        let tmp = tempfile::tempdir().unwrap();
        let c = crate::storage::open(tmp.path()).unwrap();
        for (at, cost, input) in [(900, 9.5, 950), (1001, 10.0 - 1e-14, 1000), (1300, 9.9, 990)] {
            c.execute(
                "INSERT INTO turn_usage(session_id, input_tokens, cost_usd, recorded_at) VALUES('s', ?1, ?2, datetime(?3,'unixepoch'))",
                rusqlite::params![input, cost, at],
            )
            .unwrap();
        }
        let costs = |v: Vec<Totals>| v.iter().map(|t| t.cost).collect::<Vec<_>>();
        // Its own row matches the reported total; the later 9.9 is a later turn's.
        assert_eq!(costs(totals_before(&c, "s", 1_000_000, 1_001_500, (Some(10.0), Some(1000.0))).unwrap()), vec![9.5]);
        // By tokens when no cost came.
        assert_eq!(costs(totals_before(&c, "s", 1_000_000, 1_001_500, (None, Some(1000.0))).unwrap()), vec![9.5]);
        // No own row (the write failed): only what was recorded before the turn began.
        assert_eq!(costs(totals_before(&c, "s", 1_000_000, 1_001_500, (Some(10.5), None)).unwrap()), vec![9.5]);
        assert_eq!(costs(totals_before(&c, "other", 1_000_000, 1_001_500, (Some(1.0), None)).unwrap()), Vec::<f64>::new());
    }
}
