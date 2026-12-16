//! "What's contributing to your limits usage?" (ppm/180, after Claude Code's Account and usage popover): over the last day or
//! week of Claude chats run by this PPM, the share of usage that went to turns run with a full context, to turns that had to
//! write the whole context again after the chat sat idle past its cache window, and to carrying each MCP server's output in
//! context. Read from `turn_usage` (each turn's own cost, as `turn_usage::own_parts` reads it from the running totals) and the
//! session trace (which account ran the chat, MCP results and compactions). Nothing is written.
//!
//! Every figure is approximate and the shares overlap (a turn can be both heavy and cold), as in Claude Code. Usage is weighed
//! by cost, which is how the limits weigh the models against one another. A turn whose account the trace never named is left
//! out of an account's figures and counted on its own.
use crate::api::{bad, ok, Failure, Reply};
use crate::Server;
use axum::{
    extract::{RawQuery, State},
    routing::get,
    Router,
};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};

use super::turn_usage::{own_parts, session_runs_totals, Totals};

/// A turn run with at least this much in context counts as "context filling up".
pub(crate) const CONTEXT_HEAVY_TOKENS: i64 = 150_000;
/// A cold turn counts as "not compacting before stepping away" only when it had to write at least this much cache again.
pub(crate) const IDLE_REWRITE_TOKENS: f64 = 50_000.0;
/// The cache window when a turn did not report one (Anthropic's default).
const DEFAULT_CACHE_TTL_MS: i64 = 5 * 60 * 1000;
/// A one-hour cache window: its writes cost 2x input rather than 1.25x.
const HOUR_TTL_MS: i64 = 60 * 60 * 1000;
/// About what an image in a tool result costs in context.
const TOKENS_PER_IMAGE: f64 = 1_600.0;
const CHARS_PER_TOKEN: f64 = 4.0;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

pub fn routes() -> Router<Server> {
    Router::new().route("/api/usage/contributing", get(contributing))
}

/// One turn of a Claude chat: its own part of the chat's totals and what it ran with.
#[derive(Clone, Debug)]
pub(crate) struct Turn {
    pub(crate) session: String,
    /// When the turn ended (its row was recorded), in ms.
    pub(crate) at_ms: i64,
    /// When the chat's previous turn ended, if it had one.
    pub(crate) prev_at_ms: Option<i64>,
    pub(crate) part: Totals,
    pub(crate) context_tokens: Option<i64>,
    pub(crate) cache_ttl_ms: Option<i64>,
    /// The account that ran it, as the trace named it; None when it never did.
    pub(crate) account: Option<String>,
}

/// Something that changed what a chat's context carries: an MCP tool result, or a compaction that cleared them all.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ContextEvent {
    Mcp { at_ms: i64, server: String, tokens: f64 },
    Compacted { at_ms: i64 },
}

impl ContextEvent {
    fn at(&self) -> i64 {
        match self {
            ContextEvent::Mcp { at_ms, .. } | ContextEvent::Compacted { at_ms } => *at_ms,
        }
    }
}

/// The MCP server a tool belongs to: `mcp__slack-relia-mcp__conversations_history` → `slack-relia-mcp`.
pub(crate) fn mcp_server(tool: &str) -> Option<&str> {
    let rest = tool.strip_prefix("mcp__")?;
    let server = rest.split("__").next()?;
    (!server.is_empty() && rest.len() > server.len()).then_some(server)
}

/// What share of a turn's cost paid for reading its context rather than writing its answer, by the price ratios every Claude
/// model shares: input 1, cache read 0.1, cache write 1.25 (2 on a one-hour cache), output 5.
fn input_share(t: &Turn) -> f64 {
    let write_price = if t.cache_ttl_ms.unwrap_or(DEFAULT_CACHE_TTL_MS) >= HOUR_TTL_MS { 2.0 } else { 1.25 };
    let input = t.part.input + 0.1 * t.part.cache_read + write_price * t.part.cache_write;
    let output = 5.0 * t.part.output;
    if input + output <= 0.0 { 0.0 } else { input / (input + output) }
}

/// The idle rule: the chat sat longer than its cache window since its previous turn, and this one wrote a large cache again.
fn after_idle(t: &Turn) -> bool {
    let ttl = t.cache_ttl_ms.filter(|ms| *ms > 0).unwrap_or(DEFAULT_CACHE_TTL_MS);
    matches!(t.prev_at_ms, Some(prev) if t.at_ms - prev > ttl) && t.part.cache_write >= IDLE_REWRITE_TOKENS
}

/// The summary the popover shows. `account` keeps only that account's turns (and counts those with none); None keeps every
/// turn. `events` holds each chat's context events, any order.
pub(crate) fn summarize(turns: &[Turn], events: &HashMap<String, Vec<ContextEvent>>, account: Option<&str>) -> Value {
    let mut unknown = 0usize;
    let mut counted: Vec<&Turn> = Vec::new();
    for t in turns {
        match (account, t.account.as_deref()) {
            (Some(_), None) => unknown += 1,
            (Some(want), Some(got)) if want != got => {}
            _ => counted.push(t),
        }
    }
    let total: f64 = counted.iter().map(|t| t.part.cost.max(0.0)).sum();
    let (mut heavy, mut idle) = (0.0f64, 0.0f64);
    let mut mcp: BTreeMap<String, f64> = BTreeMap::new();

    let mut by_session: BTreeMap<&str, Vec<&Turn>> = BTreeMap::new();
    for t in &counted {
        by_session.entry(t.session.as_str()).or_default().push(t);
    }
    for (session, mut list) in by_session {
        list.sort_by_key(|t| t.at_ms);
        let mut evs: Vec<&ContextEvent> = events.get(session).map(|v| v.iter().collect()).unwrap_or_default();
        evs.sort_by_key(|e| e.at());
        let (mut next, mut alive) = (0usize, BTreeMap::<&str, f64>::new());
        for t in list {
            let cost = t.part.cost.max(0.0);
            if cost == 0.0 {
                continue;
            }
            if t.context_tokens.unwrap_or(0) >= CONTEXT_HEAVY_TOKENS {
                heavy += cost;
            }
            if after_idle(t) {
                idle += cost;
            }
            while next < evs.len() && evs[next].at() <= t.at_ms {
                let event: &ContextEvent = evs[next];
                match event {
                    ContextEvent::Mcp { server, tokens, .. } => *alive.entry(server.as_str()).or_default() += tokens,
                    ContextEvent::Compacted { .. } => alive.clear(),
                }
                next += 1;
            }
            let context = t.context_tokens.unwrap_or(0) as f64;
            let carried: f64 = alive.values().sum();
            if context <= 0.0 || carried <= 0.0 {
                continue;
            }
            // Old tool output can be cleared from context without a compaction: never let it claim more than the context.
            let scale = if carried > context { context / carried } else { 1.0 };
            let reading = cost * input_share(t);
            for (server, tokens) in &alive {
                *mcp.entry((*server).to_owned()).or_default() += reading * tokens * scale / context;
            }
        }
    }

    let share = |part: f64| if total > 0.0 { part / total } else { 0.0 };
    let mut servers: Vec<(String, f64)> = mcp.into_iter().map(|(s, c)| (s, share(c))).collect();
    servers.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    json!({
        "turns": counted.len(),
        "unknownAccountTurns": unknown,
        "contextThresholdTokens": CONTEXT_HEAVY_TOKENS,
        "causes": [
            {"key": "context", "share": share(heavy)},
            {"key": "idle", "share": share(idle)},
        ],
        "mcp": servers.into_iter().map(|(server, share)| json!({"server": server, "share": share})).collect::<Vec<_>>(),
    })
}

/// Every Claude chat's turns that ended at or after `since_ms`, each with its own part of the chat's running totals.
pub(crate) fn load_turns(c: &Connection, since_ms: i64) -> rusqlite::Result<Vec<Turn>> {
    let sessions: Vec<String> = c
        .prepare("SELECT DISTINCT session_id FROM turn_usage WHERE recorded_at >= datetime(?1 / 1000, 'unixepoch')")?
        .query_map([since_ms], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut rows_of = c.prepare(
        "SELECT coalesce(CAST(strftime('%s', recorded_at) AS INTEGER), 0) * 1000, coalesce(cost_usd, 0), input_tokens, output_tokens,
           cache_read_tokens, cache_write_tokens, context_tokens, cache_ttl_ms
         FROM turn_usage WHERE session_id=?1 ORDER BY id",
    )?;
    let mut out = Vec::new();
    for session in sessions {
        // Only Claude chats: the limits these figures explain are Claude's.
        if !session_runs_totals(c, &session) {
            continue;
        }
        let rows: Vec<(i64, Totals, Option<i64>, Option<i64>)> = rows_of
            .query_map([&session], |r| {
                let n = |i: usize| r.get::<_, i64>(i).map(|n| n as f64);
                let totals = Totals { cost: r.get(1)?, input: n(2)?, output: n(3)?, cache_read: n(4)?, cache_write: n(5)? };
                Ok((r.get(0)?, totals, r.get(6)?, r.get(7)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let totals: Vec<Totals> = rows.iter().map(|r| r.1).collect();
        let mut prev = None;
        for ((at, _, context_tokens, cache_ttl_ms), part) in rows.into_iter().zip(own_parts(true, &totals)) {
            if at >= since_ms {
                out.push(Turn { session: session.clone(), at_ms: at, prev_at_ms: prev, part, context_tokens, cache_ttl_ms, account: None });
            }
            prev = Some(at);
        }
    }
    Ok(out)
}

/// The trace a chat's events are kept under.
fn trace_of(t: &Connection, session: &str) -> rusqlite::Result<String> {
    Ok(t.query_row("SELECT trace_id FROM trace_aliases WHERE alias_id=?1", [session], |r| r.get(0))
        .optional()?
        .unwrap_or_else(|| session.to_owned()))
}

/// Names each turn's account (the newest `account_info` of its chat up to the turn's end; `recorded_at` keeps whole seconds,
/// hence the second of slack) and gathers each chat's context events from the last compaction before `since_ms` on.
pub(crate) fn read_trace(t: &Connection, turns: &mut [Turn], since_ms: i64) -> rusqlite::Result<HashMap<String, Vec<ContextEvent>>> {
    let mut sessions: Vec<String> = turns.iter().map(|t| t.session.clone()).collect();
    sessions.sort();
    sessions.dedup();
    let mut accounts_of = t.prepare(
        "SELECT ts, json_extract(payload_json, '$.accountId') FROM session_events WHERE trace_id=?1 AND type='account_info' ORDER BY ts, seq",
    )?;
    let mut last_compaction = t.prepare(
        "SELECT max(ts) FROM session_events WHERE trace_id=?1 AND type='system' AND ts < ?2
           AND json_extract(payload_json, '$.subtype')='compact_done'",
    )?;
    let mut uses = t.prepare(
        "SELECT json_extract(payload_json, '$.toolUseId'), json_extract(payload_json, '$.tool') FROM session_events
         WHERE trace_id=?1 AND type='tool_use' AND ts >= ?2 AND json_extract(payload_json, '$.tool') LIKE 'mcp\\_\\_%' ESCAPE '\\'",
    )?;
    let mut results = t.prepare(
        "SELECT ts, json_extract(payload_json, '$.toolUseId'),
           coalesce(json_extract(payload_json, '$.outputLength'), length(json_extract(payload_json, '$.output')), 0),
           (length(payload_json) - length(replace(payload_json, '\"type\":\"image\"', ''))) / 14
         FROM session_events WHERE trace_id=?1 AND type='tool_result' AND ts >= ?2",
    )?;
    let mut compactions = t.prepare(
        "SELECT ts FROM session_events WHERE trace_id=?1 AND type='system' AND ts >= ?2
           AND json_extract(payload_json, '$.subtype')='compact_done'",
    )?;

    let mut events = HashMap::new();
    for session in sessions {
        let trace = trace_of(t, &session)?;
        let named: Vec<(i64, Option<String>)> =
            accounts_of.query_map([&trace], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        for turn in turns.iter_mut().filter(|x| x.session == session) {
            turn.account = named.iter().rev().find(|(ts, _)| *ts <= turn.at_ms + 1000).and_then(|(_, id)| id.clone());
        }

        let from: i64 = last_compaction.query_row(rusqlite::params![trace, since_ms], |r| r.get::<_, Option<i64>>(0))?.unwrap_or(0);
        let servers: HashMap<String, String> = uses
            .query_map(rusqlite::params![trace, from], |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?)))?
            .filter_map(|row| match row {
                Ok((Some(id), Some(tool))) => mcp_server(&tool).map(|s| Ok((id, s.to_owned()))),
                Ok(_) => None,
                Err(e) => Some(Err(e)),
            })
            .collect::<rusqlite::Result<_>>()?;
        let mut list = Vec::new();
        if !servers.is_empty() {
            let rows: Vec<(i64, Option<String>, i64, i64)> = results
                .query_map(rusqlite::params![trace, from], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                .collect::<rusqlite::Result<_>>()?;
            for (at_ms, id, chars, images) in rows {
                let Some(server) = id.and_then(|id| servers.get(&id).cloned()) else { continue };
                // An image's base64 is most of its result's length and none of its tokens.
                let tokens = if images > 0 { images as f64 * TOKENS_PER_IMAGE } else { chars as f64 / CHARS_PER_TOKEN };
                list.push(ContextEvent::Mcp { at_ms, server, tokens });
            }
        }
        for at_ms in compactions.query_map(rusqlite::params![trace, from], |r| r.get::<_, i64>(0))? {
            list.push(ContextEvent::Compacted { at_ms: at_ms? });
        }
        events.insert(session, list);
    }
    Ok(events)
}

async fn contributing(State(s): State<Server>, RawQuery(raw): RawQuery) -> Reply {
    let q = super::query_first(raw.as_deref());
    let days = match q.get("range").map(String::as_str) {
        None | Some("day") => 1,
        Some("week") => 7,
        Some(_) => return Err(bad("range must be day or week")),
    };
    let account = q.get("account").filter(|a| !a.is_empty()).cloned();
    let home = s.home.clone();
    let summary = crate::api::db(s, move |c| -> Result<Value, Failure> {
        crate::session_trace::flush_sync();
        let since = jiff::Timestamp::now().as_millisecond() - days * DAY_MS;
        let mut turns = load_turns(c, since)?;
        let trace = crate::session_trace::open(&home)?;
        let events = read_trace(&trace, &mut turns, since)?;
        let mut out = summarize(&turns, &events, account.as_deref());
        out["range"] = json!(if days == 1 { "day" } else { "week" });
        Ok(out)
    })
    .await?;
    Ok(ok(summary))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: i64 = 60_000;

    fn part(cost: f64, input: f64, output: f64, read: f64, write: f64) -> Totals {
        Totals { cost, input, output, cache_read: read, cache_write: write }
    }

    fn turn(session: &str, at_ms: i64, prev: Option<i64>, part: Totals, context: i64, account: Option<&str>) -> Turn {
        Turn {
            session: session.into(),
            at_ms,
            prev_at_ms: prev,
            part,
            context_tokens: Some(context),
            cache_ttl_ms: Some(DEFAULT_CACHE_TTL_MS),
            account: account.map(str::to_owned),
        }
    }

    fn share(v: &Value, key: &str) -> f64 {
        v["causes"].as_array().unwrap().iter().find(|c| c["key"] == key).unwrap()["share"].as_f64().unwrap()
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn an_mcp_tool_names_its_server_and_anything_else_names_none() {
        assert_eq!(mcp_server("mcp__slack-relia-mcp__conversations_history"), Some("slack-relia-mcp"));
        assert_eq!(mcp_server("mcp__ppm-tabs__memory_search"), Some("ppm-tabs"));
        assert_eq!(mcp_server("Bash"), None);
        assert_eq!(mcp_server("mcp__"), None);
        assert_eq!(mcp_server("mcp__lonely"), None);
    }

    #[test]
    fn heavy_context_and_idle_rewrites_are_shares_of_cost_and_may_overlap() {
        let a = Some("acct");
        let turns = vec![
            // Light and warm.
            turn("s", 10 * MIN, Some(9 * MIN), part(1.0, 0.0, 100.0, 10_000.0, 1_000.0), 40_000, a),
            // 150k+ in context, warm.
            turn("s", 12 * MIN, Some(10 * MIN), part(2.0, 0.0, 100.0, 160_000.0, 1_000.0), 160_000, a),
            // Back after 20 minutes (past the 5-minute cache), the whole 200k written again: heavy and idle at once.
            turn("s", 32 * MIN, Some(12 * MIN), part(4.0, 0.0, 100.0, 0.0, 200_000.0), 200_000, a),
            // Idle as long, but nothing much to write again: not counted as idle.
            turn("t", 60 * MIN, Some(30 * MIN), part(3.0, 0.0, 100.0, 0.0, 10_000.0), 10_000, a),
        ];
        let v = summarize(&turns, &HashMap::new(), None);
        assert_eq!(v["turns"], 4);
        assert!(close(share(&v, "context"), 6.0 / 10.0));
        assert!(close(share(&v, "idle"), 4.0 / 10.0));
        assert_eq!(v["contextThresholdTokens"], CONTEXT_HEAVY_TOKENS);
    }

    #[test]
    fn a_one_hour_cache_is_not_cold_after_twenty_minutes() {
        let mut t = turn("s", 32 * MIN, Some(12 * MIN), part(4.0, 0.0, 100.0, 0.0, 200_000.0), 200_000, None);
        t.cache_ttl_ms = Some(HOUR_TTL_MS);
        let v = summarize(&[t], &HashMap::new(), None);
        assert!(close(share(&v, "idle"), 0.0));
    }

    #[test]
    fn an_accounts_figures_leave_out_other_accounts_and_count_turns_with_no_account_apart() {
        let turns = vec![
            turn("s", MIN, None, part(1.0, 0.0, 0.0, 200_000.0, 0.0), 200_000, Some("mine")),
            turn("s", 2 * MIN, Some(MIN), part(1.0, 0.0, 0.0, 10_000.0, 0.0), 10_000, Some("mine")),
            turn("o", MIN, None, part(50.0, 0.0, 0.0, 300_000.0, 0.0), 300_000, Some("other")),
            turn("u", MIN, None, part(50.0, 0.0, 0.0, 300_000.0, 0.0), 300_000, None),
            turn("u", 2 * MIN, Some(MIN), part(50.0, 0.0, 0.0, 300_000.0, 0.0), 300_000, None),
        ];
        let v = summarize(&turns, &HashMap::new(), Some("mine"));
        assert_eq!(v["turns"], 2);
        assert_eq!(v["unknownAccountTurns"], 2);
        assert!(close(share(&v, "context"), 0.5));
        // With no account asked for, every turn counts and none is "unknown".
        let all = summarize(&turns, &HashMap::new(), None);
        assert_eq!(all["turns"], 5);
        assert_eq!(all["unknownAccountTurns"], 0);
    }

    #[test]
    fn an_mcp_result_costs_its_share_of_each_later_turns_reading_until_a_compaction() {
        // Output 0, so the whole cost is reading the context.
        let p = part(1.0, 0.0, 0.0, 100_000.0, 0.0);
        let turns = vec![
            turn("s", 10 * MIN, None, p, 100_000, None),
            turn("s", 20 * MIN, Some(10 * MIN), p, 100_000, None),
            turn("s", 30 * MIN, Some(20 * MIN), p, 100_000, None),
            turn("s", 40 * MIN, Some(30 * MIN), p, 100_000, None),
        ];
        let events = HashMap::from([(
            "s".to_owned(),
            vec![
                // Arrives during the second turn: 25k of its 100k context from then on.
                ContextEvent::Mcp { at_ms: 15 * MIN, server: "slack".into(), tokens: 25_000.0 },
                ContextEvent::Mcp { at_ms: 25 * MIN, server: "ppm-tabs".into(), tokens: 10_000.0 },
                // Compacted before the last turn: nothing carried any more.
                ContextEvent::Compacted { at_ms: 35 * MIN },
            ],
        )]);
        let v = summarize(&turns, &events, None);
        let mcp = v["mcp"].as_array().unwrap();
        assert_eq!(mcp[0]["server"], "slack");
        // Turns 2 and 3 each spend a quarter of $1 reading it, of $4 in all.
        assert!(close(mcp[0]["share"].as_f64().unwrap(), 0.5 / 4.0));
        assert_eq!(mcp[1]["server"], "ppm-tabs");
        assert!(close(mcp[1]["share"].as_f64().unwrap(), 0.1 / 4.0));
    }

    #[test]
    fn output_is_not_charged_to_mcp_and_carried_output_never_claims_more_than_the_context() {
        // 100 cache reads (10 units at 0.1) against 2 output tokens (10 units at 5): half the cost reads the context.
        let p = part(2.0, 0.0, 2.0, 100.0, 0.0);
        let turns = vec![turn("s", 10 * MIN, None, p, 1_000, None)];
        let events = HashMap::from([(
            "s".to_owned(),
            vec![
                ContextEvent::Mcp { at_ms: MIN, server: "a".into(), tokens: 1_500.0 },
                ContextEvent::Mcp { at_ms: MIN, server: "b".into(), tokens: 500.0 },
            ],
        )]);
        let v = summarize(&turns, &events, None);
        let mcp = v["mcp"].as_array().unwrap();
        // Half the cost is reading; 2000 carried in a 1000 context is scaled to fill it, 3:1.
        assert!(close(mcp[0]["share"].as_f64().unwrap(), 0.5 * 0.75));
        assert!(close(mcp[1]["share"].as_f64().unwrap(), 0.5 * 0.25));
    }

    #[test]
    fn no_turns_is_all_zero_and_no_division_by_zero() {
        let v = summarize(&[], &HashMap::new(), Some("x"));
        assert_eq!(v["turns"], 0);
        assert!(close(share(&v, "context"), 0.0));
        assert_eq!(v["mcp"], json!([]));
    }

    /// The loaders against real tables: a Claude chat's running totals become each turn's own part, a Codex chat is left
    /// out, and the trace names the account and the MCP output (an image by its count, not its base64).
    #[test]
    fn the_loaders_read_turn_parts_accounts_and_mcp_results() {
        let tmp = tempfile::tempdir().unwrap();
        let db = crate::storage::open(tmp.path()).unwrap();
        db.execute("INSERT INTO chat_sessions(id, project, title, created) VALUES('c1', NULL, 't', '2026-12-01')", []).unwrap();
        db.execute("INSERT INTO chat_sessions(id, project, title, created) VALUES('x1', NULL, 't', '2026-12-01')", []).unwrap();
        db.execute("INSERT INTO codex_sessions(id, thread_id) VALUES('x1', 'thread-x1')", []).unwrap();
        let row = |id: &str, at: &str, cost: f64, read: i64, context: i64| {
            db.execute(
                "INSERT INTO turn_usage(session_id, model, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, cost_usd, context_tokens, cache_ttl_ms, recorded_at)
                 VALUES(?1, 'claude-opus-5-5', 0, 0, ?2, 0, ?3, ?4, 300000, ?5)",
                rusqlite::params![id, read, cost, context, at],
            )
            .unwrap();
        };
        // Running totals: $1 then $3 then $6 → parts 1, 2, 3; the first is before the window.
        row("c1", "2026-12-15 10:00:00", 1.0, 1_000, 10_000);
        row("c1", "2026-12-16 10:00:00", 3.0, 3_000, 200_000);
        row("c1", "2026-12-16 10:01:00", 6.0, 6_000, 20_000);
        row("x1", "2026-12-16 10:00:00", 9.0, 9_000, 300_000);
        let since = "2026-12-16T00:00:00Z".parse::<jiff::Timestamp>().unwrap().as_millisecond();
        let mut turns = load_turns(&db, since).unwrap();
        assert_eq!(turns.len(), 2);
        assert!(turns.iter().all(|t| t.session == "c1"));
        assert_eq!(turns.iter().map(|t| t.part.cost).collect::<Vec<_>>(), vec![2.0, 3.0]);
        assert!(turns[0].prev_at_ms.is_some());

        let trace = crate::session_trace::open(tmp.path()).unwrap();
        let t0 = turns[0].at_ms;
        let ev = |seq: i64, ts: i64, kind: &str, payload: Value| {
            trace
                .execute(
                    "INSERT INTO session_events(trace_id, seq, ts, source, origin, provider_id, type, payload_json) VALUES('c1', ?1, ?2, 'agent', 'x', 'claude', ?3, ?4)",
                    rusqlite::params![seq, ts, kind, payload.to_string()],
                )
                .unwrap();
        };
        ev(1, t0 - 60_000, "account_info", json!({"type": "account_info", "accountId": "acct-a"}));
        ev(2, t0 - 50_000, "tool_use", json!({"type": "tool_use", "tool": "mcp__slack__history", "toolUseId": "u1"}));
        ev(3, t0 - 40_000, "tool_result", json!({"type": "tool_result", "toolUseId": "u1", "output": "x".repeat(4_000)}));
        ev(4, t0 - 30_000, "tool_use", json!({"type": "tool_use", "tool": "Bash", "toolUseId": "u2"}));
        ev(5, t0 - 20_000, "tool_result", json!({"type": "tool_result", "toolUseId": "u2", "output": "y".repeat(8_000)}));
        ev(6, t0 - 15_000, "tool_use", json!({"type": "tool_use", "tool": "mcp__shots__take", "toolUseId": "u3"}));
        ev(7, t0 - 10_000, "tool_result", json!({"type": "tool_result", "toolUseId": "u3", "output": [
            {"type": "image", "source": {"type": "base64", "data": "A".repeat(50_000)}},
            {"type": "image", "source": {"type": "base64", "data": "B".repeat(50_000)}},
        ]}));
        ev(8, t0 + 5_000, "account_info", json!({"type": "account_info", "accountId": "acct-b"}));
        ev(9, t0 + 10_000, "system", json!({"type": "system", "subtype": "compact_done"}));

        let events = read_trace(&trace, &mut turns, since).unwrap();
        assert_eq!(turns[0].account.as_deref(), Some("acct-a"));
        assert_eq!(turns[1].account.as_deref(), Some("acct-b"));
        let list = &events["c1"];
        assert!(list.contains(&ContextEvent::Mcp { at_ms: t0 - 40_000, server: "slack".into(), tokens: 1_000.0 }));
        assert!(list.contains(&ContextEvent::Mcp { at_ms: t0 - 10_000, server: "shots".into(), tokens: 2.0 * TOKENS_PER_IMAGE }));
        assert!(list.contains(&ContextEvent::Compacted { at_ms: t0 + 10_000 }));
        assert_eq!(list.len(), 3);
    }
}
