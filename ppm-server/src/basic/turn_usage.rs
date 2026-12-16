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
    // The row keeps the chat's running totals (the rule that reads a turn's part needs them); what `done` carries, and what
    // the turn's cost notice shows, is this turn's own part.
    let row = c.last_insert_rowid();
    let now = Totals { cost, input: input as f64, output: output as f64, cache_read: read as f64, cache_write: write as f64 };
    // Only a Claude `result` reaches here (`chat/socket.rs`), so its rows are running totals whatever the model is called.
    let earlier: Vec<Totals> = session_totals(c, session, Some(row))?.into_iter().map(|r| r.1).collect();
    let part = turn_part(&earlier, now);
    let [input, output, read, write] = [part.input, part.output, part.cache_read, part.cache_write].map(|n| n.round() as i64);
    let cost = part.cost;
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

/// Every turn's part of a chat's totals, oldest first (`turn_part` of each row against the rows before it). The rows that
/// come from a table go through `own_parts`, which also leaves the rows of other providers as they are.
pub(crate) fn turn_parts(rows: &[Totals]) -> Vec<Totals> {
    (0..rows.len()).map(|k| turn_part(&rows[..k], rows[k])).collect()
}

/// Whether a chat's `turn_usage` rows hold running totals, decided by the chat's provider and never by a row's model name
/// (a Claude chat can run any model; a Codex chat imported from the TS server holds `gpt-…` rows). Only Claude's
/// `modelUsage` and `total_cost_usd` count the chat's whole life; every other provider's rows hold each turn's own figures,
/// and a part taken from those would subtract one turn from another. A chat the database cannot place is not read as
/// Claude's (`UNKNOWN_PROVIDER` rule of `basic::sessions`). The one place that tells the two apart.
pub(crate) fn runs_totals(provider: Option<&str>) -> bool {
    // provider-lint: allow(only Claude reports running totals; every other provider reports the turn's own)
    provider == Some("claude")
}

/// `runs_totals` for the chat `session` names (its row id or its provider's own id).
pub(crate) fn session_runs_totals(c: &Connection, session: &str) -> bool {
    runs_totals(super::sessions::chat_provider(c, session))
}

/// Every row's own part, oldest first: a chat of a provider that keeps running totals (`running`) has each row read against
/// the rows before it (`turn_part`); any other chat's rows already are the turn's own.
pub(crate) fn own_parts(running: bool, rows: &[Totals]) -> Vec<Totals> {
    if running { turn_parts(rows) } else { rows.to_vec() }
}

/// `session`'s rows, oldest first: when each was recorded and what it holds; `before` leaves out that row and the ones
/// after it.
fn session_totals(c: &Connection, session: &str, before: Option<i64>) -> rusqlite::Result<Vec<(Option<String>, Totals)>> {
    let mut st = c.prepare_cached(
        "SELECT recorded_at, coalesce(cost_usd, 0), input_tokens, output_tokens, cache_read_tokens, cache_write_tokens
         FROM turn_usage WHERE session_id=?1 AND (?2 IS NULL OR rowid<?2) ORDER BY rowid",
    )?;
    let rows = st.query_map(rusqlite::params![session, before], |r| {
        let n = |i: usize| r.get::<_, i64>(i).map(|n| n as f64);
        Ok((r.get(0)?, Totals { cost: r.get(1)?, input: n(2)?, output: n(3)?, cache_read: n(4)?, cache_write: n(5)? }))
    })?;
    rows.collect()
}

/// Every turn of `session`, oldest first, with the time it was recorded and its own figures. `running` says whether the
/// chat's provider keeps running totals (`runs_totals`).
pub(crate) fn session_turn_parts(c: &Connection, session: &str, running: bool) -> rusqlite::Result<Vec<(Option<String>, Totals)>> {
    let rows = session_totals(c, session, None)?;
    let totals: Vec<Totals> = rows.iter().map(|r| r.1).collect();
    Ok(rows.into_iter().zip(own_parts(running, &totals)).map(|((at, _), part)| (at, part)).collect())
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

/// One `turn_usage` row: the chat's running totals when read, the turn's own part once `turns_of` has run.
struct Row {
    id: i64,
    recorded_at: Option<String>,
    model: String,
    context_window: i64,
    cold_start: bool,
    cold_reason: Option<String>,
    account_id: Option<String>,
    account_label: Option<String>,
    /// input, output, cache read, cache write.
    tokens: [i64; 4],
    cost: f64,
}

/// The chat's rows, oldest first, each with its own turn's tokens and cost in place of the running totals: the one call
/// into `own_parts`.
fn turns_of(rows: Vec<Row>, running: bool) -> Vec<Row> {
    let totals: Vec<Totals> = rows
        .iter()
        .map(|r| {
            let [input, output, cache_read, cache_write] = r.tokens.map(|n| n as f64);
            Totals { cost: r.cost, input, output, cache_read, cache_write }
        })
        .collect();
    rows.into_iter()
        .zip(own_parts(running, &totals))
        .map(|(mut r, p)| {
            r.tokens = [p.input, p.output, p.cache_read, p.cache_write].map(|n| n.round() as i64);
            r.cost = p.cost;
            r
        })
        .collect()
}

fn turn_json(r: &Row) -> Value {
    let [input, output, read, write] = r.tokens;
    let prefix = input + read + write;
    let mut usage = json!({
        "model": r.model,
        "inputTokens": input, "outputTokens": output, "cacheReadTokens": read, "cacheWriteTokens": write,
        "contextWindow": r.context_window, "costUsd": r.cost,
        "cacheHitRate": if prefix > 0 { read as f64 / prefix as f64 } else { 0.0 },
        "coldStart": r.cold_start,
    });
    for (key, value) in [("coldReason", &r.cold_reason), ("accountId", &r.account_id), ("accountLabel", &r.account_label)] {
        if let Some(v) = value.as_ref().filter(|v| !v.is_empty()) {
            usage[key] = json!(v);
        }
    }
    json!({"id": r.id, "recordedAt": r.recorded_at, "usage": usage})
}

/// The last `limit` turns of the chat, newest first (all of them for a negative `limit`), with their own cost and tokens.
fn recent_turns(c: &Connection, session: &str, limit: i64) -> rusqlite::Result<Vec<Value>> {
    // Every row of the chat, not just the page: a turn's part needs the totals before the page too.
    let mut st = c.prepare(
        "SELECT id, recorded_at, model, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, context_window, cost_usd, cold_start, cold_reason, account_id, account_label
         FROM turn_usage WHERE session_id=?1 ORDER BY id ASC",
    )?;
    let rows = st
        .query_map([session], |r| {
            Ok(Row {
                id: r.get(0)?,
                recorded_at: r.get(1)?,
                model: r.get::<_, Option<String>>(2)?.unwrap_or_else(|| "unknown".into()),
                tokens: [r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?],
                context_window: r.get::<_, Option<i64>>(7)?.unwrap_or(0),
                cost: r.get::<_, Option<f64>>(8)?.unwrap_or(0.0),
                cold_start: r.get::<_, i64>(9)? == 1,
                cold_reason: r.get(10)?,
                account_id: r.get(11)?,
                account_label: r.get(12)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let turns = turns_of(rows, session_runs_totals(c, session));
    // SQLite's `LIMIT -1` is no limit, and `LIMIT 0` none at all.
    let keep = if limit < 0 { turns.len() } else { (limit as usize).min(turns.len()) };
    Ok(turns.iter().rev().take(keep).map(turn_json).collect())
}

async fn list(State(s): State<Server>, Path((name, id)): Path<(String, String)>, RawQuery(raw): RawQuery) -> Reply {
    let q = super::query_first(raw.as_deref());
    let limit = limit_of(q.get("limit").map(String::as_str))?;
    let home = s.home.clone();
    db(s, move |c| {
        chat_project_path(c, &home, &name)?;
        Ok(ok(json!({ "turns": recent_turns(c, &id, limit)? })))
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

    /// A Claude `result` as the CLI sends it: `modelUsage` holds the chat's running totals, a subagent's model beside the main one.
    fn result(main: [i64; 4], cost: f64) -> Value {
        let [input, output, read, write] = main;
        json!({"type": "result", "subtype": "success", "total_cost_usd": cost, "modelUsage": {
            "claude-opus-5-5[1m]": {"inputTokens": input, "outputTokens": output, "cacheReadInputTokens": read, "cacheCreationInputTokens": write, "contextWindow": 1_000_000, "costUSD": cost - 0.5},
            "claude-haiku-5-5": {"inputTokens": 10, "outputTokens": 20, "cacheReadInputTokens": 0, "cacheCreationInputTokens": 0, "contextWindow": 200_000, "costUSD": 0.5},
        }})
    }

    /// A chat row for `id` (the provider is read from the chat, never from a row's model name); `codex` also gets its thread.
    fn chat(db: &Connection, id: &str, provider: &str) {
        db.execute("INSERT INTO chat_sessions(id, project, title, created) VALUES(?1, NULL, 't', '2026-12-01')", [id]).unwrap();
        if provider == "codex" {
            db.execute("INSERT INTO codex_sessions(id, thread_id) VALUES(?1, ?2)", [id, &format!("thread-{id}")]).unwrap();
        }
    }

    fn turns(db: &Connection, limit: i64) -> Vec<Value> {
        recent_turns(db, "s1", limit).unwrap()
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6
    }

    /// 36 turns of a long chat with two CLI restarts inside the 30 shown: an `options_changed` one at turn 18 and a resume
    /// onto another account at turn 27. Each came back with the chat's running totals restored to what they had been a few
    /// turns before (the live manager chat: $793.90 → $787.25), and the turn that followed added its own part to that.
    #[test]
    fn each_row_is_its_own_turn_and_the_header_is_their_sum_across_a_restart() {
        let tmp = tempfile::tempdir().unwrap();
        let db = crate::storage::open(tmp.path()).unwrap();
        chat(&db, "s1", "claude");
        // Totals before the first stored turn, as a chat older than the table has them.
        let mut total = ([1_588_000i64, 4_000_000, 2_300_000_000, 28_000_000], 780.0f64);
        let mut history = Vec::new(); // the totals after each turn
        let mut want: Vec<(f64, i64, i64)> = Vec::new(); // cost, prefix, output of each turn
        for n in 0..36usize {
            let (cold, restored_to) = match n {
                18 => (Some("options_changed"), Some(10)),
                27 => (Some("resume"), Some(20)),
                _ => (None, None),
            };
            if let Some(k) = restored_to {
                // The new CLI starts from the totals the chat had after turn k, lower than where the last one stopped.
                let at: &([i64; 4], f64) = &history[k];
                total = (at.0, at.1);
            }
            // A turn grows with the chat; the one a restarted CLI answers first is small, so it stays below the turns that
            // follow the totals it restored (the rule reads the restore as the newest earlier total not above it).
            let part = if restored_to.is_some() {
                ([1, 5, 100, 10], 0.17)
            } else {
                ([2 + n as i64, 1_000 + 10 * n as i64, 200_000 + 1_000 * n as i64, 800 + n as i64], 0.1 + 0.01 * n as f64)
            };
            for i in 0..4 {
                total.0[i] += part.0[i];
            }
            total.1 += part.1;
            history.push(total);
            record(&db, "s1", &result(total.0, total.1), cold, Extra::default()).unwrap();
            if n == 27 {
                db.execute("UPDATE turn_usage SET account_id='acct-b', account_label='Second' WHERE id=(SELECT max(id) FROM turn_usage)", []).unwrap();
            }
            want.push((part.1, part.0[0] + part.0[2] + part.0[3], part.0[1]));
        }
        // The window of 30 holds the restart; the totals before the window still count.
        let shown = turns(&db, 30);
        assert_eq!(shown.len(), 30);
        let (mut sum_cost, mut sum_uncached) = (0.0, 0);
        for (row, w) in shown.iter().rev().zip(want[6..].iter()) {
            let u = &row["usage"];
            let prefix = u["inputTokens"].as_i64().unwrap() + u["cacheReadTokens"].as_i64().unwrap() + u["cacheWriteTokens"].as_i64().unwrap();
            assert!(close(u["costUsd"].as_f64().unwrap(), w.0), "cost {} vs {}", u["costUsd"], w.0);
            assert_eq!(prefix, w.1, "prefix");
            assert_eq!(u["outputTokens"].as_i64().unwrap(), w.2, "output");
            assert!(u["costUsd"].as_f64().unwrap() < 5.0, "a turn is never the chat's lifetime cost");
            sum_cost += u["costUsd"].as_f64().unwrap();
            sum_uncached += u["inputTokens"].as_i64().unwrap() + u["cacheWriteTokens"].as_i64().unwrap();
        }
        assert!(close(sum_cost, want[6..].iter().map(|w| w.0).sum()), "header cost is the sum of the rows");
        assert!(sum_uncached < 1_000_000, "uncached re-send is a turn's own, not hundreds of millions: {sum_uncached}");
        // Cached share: each turn's own read over its own prefix.
        let first = &shown[shown.len() - 1]["usage"];
        assert!(first["cacheHitRate"].as_f64().unwrap() > 0.99);
        // Each restart row is flagged cold and costs its own turn, not the chat's lifetime and not a negative.
        for (reason, n) in [("options_changed", 18), ("resume", 27)] {
            let row = shown.iter().find(|r| r["usage"]["coldReason"] == reason).unwrap();
            assert!(close(row["usage"]["costUsd"].as_f64().unwrap(), want[n].0), "{reason}: {}", row["usage"]["costUsd"]);
        }
        let switched = shown.iter().find(|r| r["usage"]["accountId"] == "acct-b").unwrap();
        assert_eq!(switched["usage"]["coldReason"], "resume");
    }

    #[test]
    fn the_first_turn_of_a_chat_is_all_its_own_and_a_repeated_total_adds_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let db = crate::storage::open(tmp.path()).unwrap();
        chat(&db, "s1", "claude");
        record(&db, "s1", &result([100, 50, 1_000, 200], 2.0), None, Extra::default()).unwrap();
        record(&db, "s1", &result([100, 50, 1_000, 200], 2.0), None, Extra::default()).unwrap();
        record(&db, "s1", &result([130, 90, 1_900, 200], 2.75), None, Extra::default()).unwrap();
        // Another chat's totals never subtract from this one's.
        record(&db, "other", &result([9_000, 9_000, 9_000_000, 9_000], 90.0), None, Extra::default()).unwrap();
        let got: Vec<(f64, i64)> = turns(&db, 30).iter().map(|t| (t["usage"]["costUsd"].as_f64().unwrap(), t["usage"]["cacheReadTokens"].as_i64().unwrap())).collect();
        // Newest first: +0.75 and +900 read, then a turn that added nothing, then the first.
        assert!(close(got[0].0, 0.75) && got[0].1 == 900, "{got:?}");
        assert!(close(got[1].0, 0.0) && got[1].1 == 0, "{got:?}");
        assert!(close(got[2].0, 2.0) && got[2].1 == 1_000, "{got:?}");
        assert!(turns(&db, 0).is_empty());
        assert_eq!(turns(&db, 2).len(), 2);
        assert_eq!(turns(&db, -1).len(), 3);
    }

    /// `done.usage` is what the turn's cost notice shows: the turn's own part, while the row keeps the running totals.
    #[test]
    fn done_carries_the_turns_own_part_and_the_row_keeps_the_running_totals() {
        let tmp = tempfile::tempdir().unwrap();
        let db = crate::storage::open(tmp.path()).unwrap();
        let usage = |main: [i64; 4], cost: f64, cold: Option<&str>| record(&db, "s1", &result(main, cost), cold, Extra::default()).unwrap().unwrap();
        let first = usage([100, 50, 1_000, 200], 2.0, None);
        let second = usage([130, 90, 1_900, 200], 2.75, None);
        // A restarted CLI restored lower totals than it had reached, then the turn added its part to them.
        let third = usage([120, 60, 1_500, 210], 2.25, Some("resume"));
        let got = |u: &Value| (u["costUsd"].as_f64().unwrap(), u["inputTokens"].as_i64().unwrap(), u["outputTokens"].as_i64().unwrap(), u["cacheReadTokens"].as_i64().unwrap(), u["cacheWriteTokens"].as_i64().unwrap());
        // The subagent's 10 input and 20 output tokens are in every total; only the first turn has them as its own.
        assert_eq!(got(&first), (2.0, 110, 70, 1_000, 200));
        assert_eq!(got(&second), (0.75, 30, 40, 900, 0));
        assert_eq!(got(&third), (0.25, 20, 10, 500, 10));
        assert!(close(second["cacheHitRate"].as_f64().unwrap(), 900.0 / 930.0));
        assert_eq!(third["coldReason"], "resume");
        // The stored rows are still the totals, so the next turn can be read against them.
        let stored: f64 = db.query_row("SELECT cost_usd FROM turn_usage WHERE session_id='s1' ORDER BY id DESC LIMIT 1", [], |r| r.get(0)).unwrap();
        assert!(close(stored, 2.25));
    }

    /// Codex rows imported from the TS server hold each turn's own figures: they are shown as they are, whether the numbers
    /// go up or down, while Claude rows of the same table are still read as running totals. The chat's provider decides, never
    /// a row's model name: a Codex chat with a `claude-…` row is still its own figures, a Claude chat on a `gpt-…` model is
    /// still running totals.
    #[test]
    fn a_codex_chats_rows_are_its_turns_own_figures_and_never_subtracted() {
        let tmp = tempfile::tempdir().unwrap();
        let db = crate::storage::open(tmp.path()).unwrap();
        for (session, provider) in [("cx", "codex"), ("cx2", "codex"), ("cl", "claude"), ("cl2", "claude")] {
            chat(&db, session, provider);
        }
        for (session, model, input, cost) in [
            ("cx", "gpt-6.2-astra", 10, 0.10),
            ("cx", "gpt-6.2-astra", 12, 0.12),
            ("cx", "gpt-6.2-astra", 7, 0.07),
            ("cx2", "claude-opus-5-5", 10, 0.10),
            ("cx2", "claude-opus-5-5", 7, 0.07),
            ("cl", "claude-opus-5-5", 100, 1.0),
            ("cl", "claude-opus-5-5", 130, 1.5),
            ("cl2", "gpt-6.2-astra", 100, 1.0),
            ("cl2", "gpt-6.2-astra", 130, 1.5),
        ] {
            db.execute(
                "INSERT INTO turn_usage(session_id, model, input_tokens, cost_usd) VALUES(?1, ?2, ?3, ?4)",
                rusqlite::params![session, model, input, cost],
            )
            .unwrap();
        }
        let figures = |session: &str| -> Vec<(i64, f64)> {
            recent_turns(&db, session, 30).unwrap().iter().rev().map(|t| (t["usage"]["inputTokens"].as_i64().unwrap(), t["usage"]["costUsd"].as_f64().unwrap())).collect()
        };
        assert_eq!(figures("cx"), vec![(10, 0.10), (12, 0.12), (7, 0.07)]);
        assert_eq!(figures("cx2"), vec![(10, 0.10), (7, 0.07)], "a Codex chat's `claude-…` row is its own figures");
        for claude in [figures("cl"), figures("cl2")] {
            assert_eq!(claude[0].0, 100);
            assert_eq!(claude[1].0, 30);
            assert!(close(claude[1].1, 0.5));
        }
        assert!(!session_runs_totals(&db, "cx") && session_runs_totals(&db, "cl"));
        // A chat the database cannot place is not read as Claude's.
        assert!(!session_runs_totals(&db, "nobody"));
        // A Codex chat is also found by its thread id.
        assert!(!session_runs_totals(&db, "thread-cx"));
        assert_eq!(session_turn_parts(&db, "cx", false).unwrap().iter().map(|p| p.1.input as i64).collect::<Vec<_>>(), vec![10, 12, 7]);
        assert_eq!(session_turn_parts(&db, "cl", true).unwrap().iter().map(|p| p.1.input as i64).collect::<Vec<_>>(), vec![100, 30]);
    }
}
