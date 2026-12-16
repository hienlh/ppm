//! "What's contributing to your limits usage?" (ppm/180, after Claude Code's Account and usage popover): over the last day or
//! week of Claude chats run by this PPM, the share of usage that went to turns run with a full context, to turns that had to
//! write the whole context again after the chat sat idle past its cache window, and to carrying each MCP server's output in
//! context. Read from `turn_usage` (each turn's own cost, as `turn_usage::own_parts` reads it from the running totals) and the
//! session trace (when each turn started and ended, which account ran it, MCP results and compactions). Nothing is written.
//!
//! Every figure is approximate and the shares overlap (a turn can be both heavy and cold), as in Claude Code. Usage is weighed
//! by cost, which is how the limits weigh the models against one another. A turn whose account is known nowhere is left out
//! of an account's figures and counted on its own.
//!
//! A `turn_usage` row keeps whole seconds, so it is paired with its own `done` in the trace (the event emitted right after
//! the row is written, carrying `usage`), and everything else is placed against that `done` by `seq`, never by time.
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
/// How far after a row's `recorded_at` (cut to its second) the turn's `done` may land: within that second, or just past it
/// when the insert ran at the end of one.
const DONE_MATCH_WINDOW_MS: i64 = 2_000;

pub fn routes() -> Router<Server> {
    Router::new().route("/api/usage/contributing", get(contributing))
}

/// One turn of a Claude chat: its own part of the chat's totals and what it ran with.
#[derive(Clone, Debug)]
pub(crate) struct Turn {
    pub(crate) session: String,
    /// `turn_usage.recorded_at`, whole seconds, in ms.
    pub(crate) recorded_ms: i64,
    pub(crate) part: Totals,
    pub(crate) context_tokens: Option<i64>,
    pub(crate) cache_ttl_ms: Option<i64>,
    /// The cache window the chat's previous turn reported: how long the cache it left behind stays warm.
    pub(crate) prev_cache_ttl_ms: Option<i64>,
    /// The account that ran it: `turn_usage.account_id` when the row has one, else the trace's last `account_info` before
    /// the turn's `done`; None when neither names one.
    pub(crate) account: Option<String>,
    /// The `seq` of the turn's `done` in its trace: the events before it were in context when the turn ran. Without a
    /// `done`, the seq just past the last event of an earlier second than the row's. None when the trace holds nothing for it.
    pub(crate) end_seq: Option<i64>,
    /// How long the chat sat between the end of the turn before (its `done` or abort) and this turn's start, read from the
    /// trace; None when the trace does not show both.
    pub(crate) idle_ms: Option<i64>,
}

/// Something that changed what a chat's context carries: an MCP tool result, or a compaction that cleared them all.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ContextEvent {
    Mcp { seq: i64, server: String, tokens: f64 },
    Compacted { seq: i64 },
}

impl ContextEvent {
    fn seq(&self) -> i64 {
        match self {
            ContextEvent::Mcp { seq, .. } | ContextEvent::Compacted { seq } => *seq,
        }
    }
}

/// The MCP server a tool belongs to: `mcp__slack-relia-mcp__conversations_history` → `slack-relia-mcp`.
pub(crate) fn mcp_server(tool: &str) -> Option<&str> {
    let rest = tool.strip_prefix("mcp__")?;
    let server = rest.split("__").next()?;
    (!server.is_empty() && rest.len() > server.len()).then_some(server)
}

/// What a tool result costs in context, from its output as the trace keeps it (`jsonl_parse::tool_result_output`): plain
/// text, or a block array as JSON whose images were already turned into `[image · 12 KB]` text (an older trace may still
/// hold the image blocks). Text by its length, each image at about what one costs. `full_length` is the output's length
/// before the trace cut it.
pub(crate) fn result_tokens(output: &str, full_length: Option<i64>) -> f64 {
    let placeholder = |text: &str| text == "[image]" || (text.starts_with("[image \u{b7} ") && text.ends_with(']'));
    if let Ok(Value::Array(blocks)) = serde_json::from_str::<Value>(output) {
        let (mut chars, mut images) = (0usize, 0usize);
        for b in &blocks {
            match b["text"].as_str() {
                _ if b["type"] == "image" => images += 1,
                Some(text) if placeholder(text) => images += 1,
                Some(text) => chars += text.chars().count(),
                None => chars += b.to_string().chars().count(),
            }
        }
        return chars as f64 / CHARS_PER_TOKEN + images as f64 * TOKENS_PER_IMAGE;
    }
    if placeholder(output) {
        return TOKENS_PER_IMAGE;
    }
    // Plain text, or a block array the trace cut short: its full length, and the image placeholders still in view.
    let images = output.matches("\"text\":\"[image").count();
    let chars = full_length.map(|n| n.max(0) as usize).unwrap_or_else(|| output.encode_utf16().count());
    chars as f64 / CHARS_PER_TOKEN + images as f64 * TOKENS_PER_IMAGE
}

/// What share of a turn's cost paid for reading its context rather than writing its answer, by the price ratios every Claude
/// model shares: input 1, cache read 0.1, cache write 1.25 (2 on a one-hour cache), output 5.
fn input_share(t: &Turn) -> f64 {
    let write_price = if t.cache_ttl_ms.unwrap_or(DEFAULT_CACHE_TTL_MS) >= HOUR_TTL_MS { 2.0 } else { 1.25 };
    let input = t.part.input + 0.1 * t.part.cache_read + write_price * t.part.cache_write;
    let output = 5.0 * t.part.output;
    if input + output <= 0.0 { 0.0 } else { input / (input + output) }
}

/// The idle rule: the trace shows the chat sat longer than the previous turn's cache window between that turn's end and this
/// one's start, and this turn wrote a large cache again. A turn that only ran long, or with no such evidence, is not idle.
fn after_idle(t: &Turn) -> bool {
    let ttl = t.prev_cache_ttl_ms.filter(|ms| *ms > 0).unwrap_or(DEFAULT_CACHE_TTL_MS);
    t.idle_ms.is_some_and(|gap| gap > ttl) && t.part.cache_write >= IDLE_REWRITE_TOKENS
}

/// The summary the popover shows. `account` keeps only that account's turns (and counts those with none); None keeps every
/// turn. `turns` holds each chat's turns in the order they ran; `events` each chat's context events, any order.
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
    for (session, list) in by_session {
        let mut evs: Vec<&ContextEvent> = events.get(session).map(|v| v.iter().collect()).unwrap_or_default();
        evs.sort_by_key(|e| e.seq());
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
            while next < evs.len() && t.end_seq.is_some_and(|end| evs[next].seq() < end) {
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

/// Every Claude chat's turns that ended at or after `since_ms`, each with its own part of the chat's running totals, in the
/// order they ran. The trace fields are left for `read_trace`.
pub(crate) fn load_turns(c: &Connection, since_ms: i64) -> rusqlite::Result<Vec<Turn>> {
    let sessions: Vec<String> = c
        .prepare("SELECT DISTINCT session_id FROM turn_usage WHERE recorded_at >= datetime(?1 / 1000, 'unixepoch')")?
        .query_map([since_ms], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut rows_of = c.prepare(
        "SELECT coalesce(CAST(strftime('%s', recorded_at) AS INTEGER), 0) * 1000, coalesce(cost_usd, 0), input_tokens, output_tokens,
           cache_read_tokens, cache_write_tokens, context_tokens, cache_ttl_ms, nullif(account_id, '')
         FROM turn_usage WHERE session_id=?1 ORDER BY id",
    )?;
    type Row = (i64, Totals, Option<i64>, Option<i64>, Option<String>);
    let mut out = Vec::new();
    for session in sessions {
        // Only Claude chats: the limits these figures explain are Claude's.
        if !session_runs_totals(c, &session) {
            continue;
        }
        let rows: Vec<Row> = rows_of
            .query_map([&session], |r| {
                let n = |i: usize| r.get::<_, i64>(i).map(|n| n as f64);
                let totals = Totals { cost: r.get(1)?, input: n(2)?, output: n(3)?, cache_read: n(4)?, cache_write: n(5)? };
                Ok((r.get(0)?, totals, r.get(6)?, r.get(7)?, r.get(8)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let totals: Vec<Totals> = rows.iter().map(|r| r.1).collect();
        let mut prev_ttl = None;
        for ((at, _, context_tokens, cache_ttl_ms, account), part) in rows.into_iter().zip(own_parts(true, &totals)) {
            if at >= since_ms {
                out.push(Turn {
                    session: session.clone(),
                    recorded_ms: at,
                    part,
                    context_tokens,
                    cache_ttl_ms,
                    prev_cache_ttl_ms: prev_ttl,
                    account,
                    end_seq: None,
                    idle_ms: None,
                });
            }
            prev_ttl = cache_ttl_ms;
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

/// The trace events that start and end turns.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Bound {
    /// `usage` when PPM recorded the turn's tokens: the `done` a `turn_usage` row pairs with.
    Done { usage: bool },
    Aborted,
    Started,
}

/// How long the chat sat before the turn ending at `done_seq`: from the end of the turn before (its `done` or abort) to the
/// first `turn_started` after it. None when the trace does not show both.
fn idle_before(bounds: &[(i64, i64, Bound)], done_seq: i64) -> Option<i64> {
    let i = bounds.iter().position(|b| b.0 == done_seq)?;
    let earlier = &bounds[..i];
    let end = earlier.iter().rposition(|b| matches!(b.2, Bound::Done { .. } | Bound::Aborted))?;
    let start = earlier[end + 1..].iter().find(|b| b.2 == Bound::Started)?;
    Some((start.1 - earlier[end].1).max(0))
}

/// Pairs each turn with its `done` (its end, its idle time before it and, when the row has none, its account) and gathers
/// each chat's context events from the last compaction before `since_ms` on. A subagent's tool results stay in the
/// subagent's context, so they are left out.
pub(crate) fn read_trace(t: &Connection, turns: &mut [Turn], since_ms: i64) -> rusqlite::Result<HashMap<String, Vec<ContextEvent>>> {
    let mut sessions: Vec<String> = turns.iter().map(|t| t.session.clone()).collect();
    sessions.sort();
    sessions.dedup();
    let mut bounds_of = t.prepare(
        "SELECT seq, ts, type, json_extract(payload_json, '$.usage') IS NOT NULL FROM session_events
         WHERE trace_id=?1 AND type IN ('done', 'turn_aborted', 'turn_started') ORDER BY seq",
    )?;
    let mut before = t.prepare("SELECT max(seq) + 1 FROM session_events WHERE trace_id=?1 AND ts < ?2")?;
    let mut accounts_of = t.prepare(
        "SELECT seq, json_extract(payload_json, '$.accountId') FROM session_events WHERE trace_id=?1 AND type='account_info' ORDER BY seq",
    )?;
    let mut last_compaction = t.prepare(
        "SELECT max(seq) FROM session_events WHERE trace_id=?1 AND type='system' AND ts < ?2
           AND json_extract(payload_json, '$.subtype')='compact_done'",
    )?;
    let mut uses = t.prepare(
        "SELECT json_extract(payload_json, '$.toolUseId'), json_extract(payload_json, '$.tool') FROM session_events
         WHERE trace_id=?1 AND type='tool_use' AND seq >= ?2 AND json_extract(payload_json, '$.tool') LIKE 'mcp\\_\\_%' ESCAPE '\\'
           AND json_extract(payload_json, '$.parentToolUseId') IS NULL",
    )?;
    let mut results = t.prepare(
        "SELECT seq, json_extract(payload_json, '$.toolUseId'), json_extract(payload_json, '$.output'),
           json_extract(payload_json, '$.outputLength')
         FROM session_events WHERE trace_id=?1 AND type='tool_result' AND seq >= ?2
           AND json_extract(payload_json, '$.parentToolUseId') IS NULL",
    )?;
    let mut compactions = t.prepare(
        "SELECT seq FROM session_events WHERE trace_id=?1 AND type='system' AND seq >= ?2
           AND json_extract(payload_json, '$.subtype')='compact_done'",
    )?;

    let mut events = HashMap::new();
    for session in sessions {
        let trace = trace_of(t, &session)?;
        let bounds: Vec<(i64, i64, Bound)> = bounds_of
            .query_map([&trace], |r| {
                let kind = match r.get::<_, String>(2)?.as_str() {
                    "done" => Bound::Done { usage: r.get(3)? },
                    "turn_aborted" => Bound::Aborted,
                    _ => Bound::Started,
                };
                Ok((r.get(0)?, r.get(1)?, kind))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let dones: Vec<(i64, i64)> = bounds.iter().filter(|b| b.2 == Bound::Done { usage: true }).map(|b| (b.0, b.1)).collect();
        let named: Vec<(i64, Option<String>)> =
            accounts_of.query_map([&trace], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        let mut k = 0usize;
        for turn in turns.iter_mut().filter(|x| x.session == session) {
            while k < dones.len() && dones[k].1 < turn.recorded_ms {
                k += 1;
            }
            if k < dones.len() && dones[k].1 < turn.recorded_ms + DONE_MATCH_WINDOW_MS {
                turn.end_seq = Some(dones[k].0);
                turn.idle_ms = idle_before(&bounds, dones[k].0);
                k += 1;
            } else {
                // No `done` to pair it with: only what the trace holds from the seconds before the row's.
                turn.end_seq = before.query_row(rusqlite::params![trace, turn.recorded_ms], |r| r.get::<_, Option<i64>>(0))?;
            }
            if turn.account.is_none() {
                if let Some(end) = turn.end_seq {
                    turn.account = named.iter().rev().find(|(seq, _)| *seq < end).and_then(|(_, id)| id.clone());
                }
            }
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
            type Row = (i64, Option<String>, Option<String>, Option<i64>);
            let rows: Vec<Row> = results
                .query_map(rusqlite::params![trace, from], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                .collect::<rusqlite::Result<_>>()?;
            for (seq, id, output, full_length) in rows {
                let Some(server) = id.and_then(|id| servers.get(&id).cloned()) else { continue };
                let tokens = result_tokens(output.as_deref().unwrap_or(""), full_length);
                list.push(ContextEvent::Mcp { seq, server, tokens });
            }
        }
        for seq in compactions.query_map(rusqlite::params![trace, from], |r| r.get::<_, i64>(0))? {
            list.push(ContextEvent::Compacted { seq: seq? });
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

    /// A turn that ended at trace `seq` `end`.
    fn turn(session: &str, end: i64, part: Totals, context: i64, account: Option<&str>) -> Turn {
        Turn {
            session: session.into(),
            recorded_ms: 0,
            part,
            context_tokens: Some(context),
            cache_ttl_ms: Some(DEFAULT_CACHE_TTL_MS),
            prev_cache_ttl_ms: Some(DEFAULT_CACHE_TTL_MS),
            account: account.map(str::to_owned),
            end_seq: Some(end),
            idle_ms: Some(0),
        }
    }

    fn idle_turn(idle_ms: Option<i64>, prev_ttl: Option<i64>, write: f64) -> Turn {
        let mut t = turn("s", 10, part(4.0, 0.0, 100.0, 0.0, write), 60_000, None);
        t.idle_ms = idle_ms;
        t.prev_cache_ttl_ms = prev_ttl;
        t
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
        let mut cold = turn("s", 3, part(4.0, 0.0, 100.0, 0.0, 200_000.0), 200_000, a);
        // Back after 20 minutes (past the 5-minute cache), the whole 200k written again: heavy and idle at once.
        cold.idle_ms = Some(20 * MIN);
        let mut cold_but_small = turn("t", 1, part(3.0, 0.0, 100.0, 0.0, 10_000.0), 10_000, a);
        // Idle as long, but nothing much to write again: not counted as idle.
        cold_but_small.idle_ms = Some(30 * MIN);
        let turns = vec![
            // Light and warm.
            turn("s", 1, part(1.0, 0.0, 100.0, 10_000.0, 1_000.0), 40_000, a),
            // 150k+ in context, warm.
            turn("s", 2, part(2.0, 0.0, 100.0, 160_000.0, 1_000.0), 160_000, a),
            cold,
            cold_but_small,
        ];
        let v = summarize(&turns, &HashMap::new(), None);
        assert_eq!(v["turns"], 4);
        assert!(close(share(&v, "context"), 6.0 / 10.0));
        assert!(close(share(&v, "idle"), 4.0 / 10.0));
        assert_eq!(v["contextThresholdTokens"], CONTEXT_HEAVY_TOKENS);
    }

    /// Sent a second after the turn before, ran six minutes and wrote 60k: a long turn, not a chat left idle.
    #[test]
    fn idle_is_the_pause_before_a_turn_against_the_previous_cache_never_how_long_the_turn_ran() {
        let idle = |t: Turn| share(&summarize(&[t], &HashMap::new(), None), "idle");
        assert!(close(idle(idle_turn(Some(1_000), Some(DEFAULT_CACHE_TTL_MS), 60_000.0)), 0.0));
        // A real pause of ten minutes past a five-minute cache.
        assert!(close(idle(idle_turn(Some(10 * MIN), Some(DEFAULT_CACHE_TTL_MS), 60_000.0)), 1.0));
        // The previous turn's one-hour cache outlives twenty minutes.
        assert!(close(idle(idle_turn(Some(20 * MIN), Some(HOUR_TTL_MS), 200_000.0)), 0.0));
        // No evidence of a pause in the trace: never counted.
        assert!(close(idle(idle_turn(None, Some(DEFAULT_CACHE_TTL_MS), 200_000.0)), 0.0));
    }

    #[test]
    fn an_accounts_figures_leave_out_other_accounts_and_count_turns_with_no_account_apart() {
        let turns = vec![
            turn("s", 1, part(1.0, 0.0, 0.0, 200_000.0, 0.0), 200_000, Some("mine")),
            turn("s", 2, part(1.0, 0.0, 0.0, 10_000.0, 0.0), 10_000, Some("mine")),
            turn("o", 1, part(50.0, 0.0, 0.0, 300_000.0, 0.0), 300_000, Some("other")),
            turn("u", 1, part(50.0, 0.0, 0.0, 300_000.0, 0.0), 300_000, None),
            turn("u", 2, part(50.0, 0.0, 0.0, 300_000.0, 0.0), 300_000, None),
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
        let turns = vec![turn("s", 10, p, 100_000, None), turn("s", 20, p, 100_000, None), turn("s", 30, p, 100_000, None), turn("s", 40, p, 100_000, None)];
        let events = HashMap::from([(
            "s".to_owned(),
            vec![
                // Arrives during the second turn: 25k of its 100k context from then on.
                ContextEvent::Mcp { seq: 15, server: "slack".into(), tokens: 25_000.0 },
                ContextEvent::Mcp { seq: 25, server: "ppm-tabs".into(), tokens: 10_000.0 },
                // Compacted before the last turn: nothing carried any more.
                ContextEvent::Compacted { seq: 35 },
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
        let turns = vec![turn("s", 10, p, 1_000, None)];
        let events = HashMap::from([(
            "s".to_owned(),
            vec![
                ContextEvent::Mcp { seq: 1, server: "a".into(), tokens: 1_500.0 },
                ContextEvent::Mcp { seq: 2, server: "b".into(), tokens: 500.0 },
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

    /// The output the trace really keeps, built by the chat's own `tool_result_output`: text by its length, an image by its
    /// count (its base64 is gone before the trace sees it), and a cut output by the length it had.
    #[test]
    fn a_results_tokens_come_from_the_output_the_trace_keeps() {
        let block = json!({"type": "tool_result", "tool_use_id": "u", "content": [
            {"type": "text", "text": "a".repeat(400)},
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "QUJD".repeat(5_000)}},
        ]});
        let output = crate::basic::jsonl_parse::tool_result_output(&block);
        assert!(!output.contains("QUJD"), "the base64 never reaches the trace");
        assert!(close(result_tokens(&output, None), 100.0 + TOKENS_PER_IMAGE));
        let text = crate::basic::jsonl_parse::tool_result_output(&json!({"type": "tool_result", "content": "x".repeat(800)}));
        assert!(close(result_tokens(&text, None), 200.0));
        // Cut by the trace: the length it had before.
        assert!(close(result_tokens(&"y".repeat(100), Some(40_000)), 10_000.0));
        // An older trace that still holds the image block itself.
        let raw = json!([{"type": "image", "source": {"type": "base64", "data": "A".repeat(50_000)}}]).to_string();
        assert!(close(result_tokens(&raw, None), TOKENS_PER_IMAGE));
    }

    /// The loaders against real tables, with everything at the end of a turn landing in the same second as its `done`: a
    /// Claude chat's running totals become each turn's own part, a Codex chat is left out, the stored account wins, and the
    /// trace is placed against each turn's `done` by `seq` (the next turn's account in that second is not this turn's, the
    /// compaction and MCP result just before it are), with a subagent's MCP results left out.
    #[test]
    fn the_loaders_pair_each_turn_with_its_done_by_seq() {
        let tmp = tempfile::tempdir().unwrap();
        let db = crate::storage::open(tmp.path()).unwrap();
        for id in ["c1", "c2", "c3", "x1"] {
            db.execute("INSERT INTO chat_sessions(id, project, title, created) VALUES(?1, NULL, 't', '2026-12-01')", [id]).unwrap();
        }
        db.execute("INSERT INTO codex_sessions(id, thread_id) VALUES('x1', 'thread-x1')", []).unwrap();
        let row = |id: &str, at: &str, cost: f64, write: i64, context: i64, ttl: i64, account: Option<&str>| {
            db.execute(
                "INSERT INTO turn_usage(session_id, model, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, cost_usd, context_tokens, cache_ttl_ms, account_id, recorded_at)
                 VALUES(?1, 'claude-opus-5-5', 0, 0, 0, ?2, ?3, ?4, ?5, ?6, ?7)",
                rusqlite::params![id, write, cost, context, ttl, account, at],
            )
            .unwrap();
        };
        // Running totals: $1 then $3 then $6 → parts 1, 2, 3; the first is before the window and left a one-hour cache.
        row("c1", "2026-12-15 10:00:00", 1.0, 1_000, 10_000, HOUR_TTL_MS, None);
        row("c1", "2026-12-16 12:00:00", 3.0, 61_000, 200_000, DEFAULT_CACHE_TTL_MS, None);
        row("c1", "2026-12-16 12:06:00", 6.0, 121_000, 20_000, DEFAULT_CACHE_TTL_MS, None);
        row("c2", "2026-12-16 12:00:00", 1.0, 0, 1_000, DEFAULT_CACHE_TTL_MS, Some("acct-stored"));
        row("c3", "2026-12-16 13:00:00", 1.0, 0, 1_000, DEFAULT_CACHE_TTL_MS, None);
        row("x1", "2026-12-16 10:00:00", 9.0, 9_000, 300_000, DEFAULT_CACHE_TTL_MS, None);
        let since = "2026-12-16T00:00:00Z".parse::<jiff::Timestamp>().unwrap().as_millisecond();
        let mut turns = load_turns(&db, since).unwrap();
        assert_eq!(turns.iter().map(|t| t.session.as_str()).collect::<Vec<_>>(), vec!["c1", "c1", "c2", "c3"]);
        assert_eq!(turns.iter().map(|t| t.part.cost).collect::<Vec<_>>(), vec![2.0, 3.0, 1.0, 1.0]);
        assert_eq!(turns[0].prev_cache_ttl_ms, Some(HOUR_TTL_MS));

        let trace = crate::session_trace::open(tmp.path()).unwrap();
        let ms = |at: &str| at.parse::<jiff::Timestamp>().unwrap().as_millisecond();
        let noon = ms("2026-12-16T12:00:00Z");
        let ev = |trace_id: &str, seq: i64, ts: i64, payload: Value| {
            trace
                .execute(
                    "INSERT INTO session_events(trace_id, seq, ts, source, origin, provider_id, type, payload_json) VALUES(?1, ?2, ?3, 'agent', 'x', 'claude', ?4, ?5)",
                    rusqlite::params![trace_id, seq, ts, payload["type"].as_str().unwrap(), payload.to_string()],
                )
                .unwrap();
        };
        let done = json!({"type": "done", "usage": {"outputTokens": 1}});
        let started = json!({"type": "turn_started"});
        let image = crate::basic::jsonl_parse::tool_result_output(&json!({"content": [
            {"type": "text", "text": "z".repeat(40)},
            {"type": "image", "source": {"type": "base64", "data": "A".repeat(50_000)}},
        ]}));
        ev("c1", 1, ms("2026-12-15T10:00:00.200Z"), done.clone());
        ev("c1", 2, noon - 5_000, json!({"type": "account_info", "accountId": "acct-a"}));
        // Started 26 hours after the turn before: a real pause.
        ev("c1", 3, noon + 100, started.clone());
        ev("c1", 4, noon + 200, json!({"type": "tool_use", "tool": "mcp__slack__history", "toolUseId": "u0"}));
        ev("c1", 5, noon + 300, json!({"type": "tool_result", "toolUseId": "u0", "output": "w".repeat(4_000)}));
        // Compacted at .450 and an MCP result at .500 of the second the row was stamped with, before the turn's done at .900.
        ev("c1", 6, noon + 450, json!({"type": "system", "subtype": "compact_done"}));
        ev("c1", 7, noon + 480, json!({"type": "tool_use", "tool": "mcp__slack__history", "toolUseId": "u1"}));
        ev("c1", 8, noon + 500, json!({"type": "tool_result", "toolUseId": "u1", "output": "x".repeat(4_000)}));
        ev("c1", 9, noon + 510, json!({"type": "tool_use", "tool": "Bash", "toolUseId": "u2"}));
        ev("c1", 10, noon + 520, json!({"type": "tool_result", "toolUseId": "u2", "output": "y".repeat(8_000)}));
        ev("c1", 11, noon + 530, json!({"type": "tool_use", "tool": "mcp__shots__take", "toolUseId": "u3"}));
        ev("c1", 12, noon + 540, json!({"type": "tool_result", "toolUseId": "u3", "output": image}));
        // A subagent's MCP call: its output sits in the subagent's context, not this chat's.
        ev("c1", 13, noon + 550, json!({"type": "tool_use", "tool": "mcp__slack__search", "toolUseId": "u4", "parentToolUseId": "agent-1"}));
        ev("c1", 14, noon + 560, json!({"type": "tool_result", "toolUseId": "u4", "output": "s".repeat(40_000), "parentToolUseId": "agent-1"}));
        ev("c1", 15, noon + 900, done.clone());
        // The next turn's account, in the same second as the done above.
        ev("c1", 16, noon + 950, json!({"type": "account_info", "accountId": "acct-b"}));
        // Sent 60 ms after, then ran for six minutes: no pause.
        ev("c1", 17, noon + 960, started.clone());
        ev("c1", 18, noon + 6 * MIN + 300, done.clone());
        // c3: no done at all, and an account named in the row's own second that cannot be placed before it.
        ev("c3", 1, ms("2026-12-16T12:59:59.500Z"), json!({"type": "account_info", "accountId": "acct-early"}));
        ev("c3", 2, ms("2026-12-16T13:00:00.400Z"), json!({"type": "account_info", "accountId": "acct-late"}));

        let events = read_trace(&trace, &mut turns, since).unwrap();
        assert_eq!((turns[0].end_seq, turns[0].account.as_deref()), (Some(15), Some("acct-a")));
        assert_eq!(turns[0].idle_ms, Some(noon + 100 - ms("2026-12-15T10:00:00.200Z")));
        assert_eq!((turns[1].end_seq, turns[1].account.as_deref(), turns[1].idle_ms), (Some(18), Some("acct-b"), Some(60)));
        assert_eq!(turns[2].account.as_deref(), Some("acct-stored"));
        assert_eq!((turns[3].end_seq, turns[3].account.as_deref(), turns[3].idle_ms), (Some(2), Some("acct-early"), None));
        let list = &events["c1"];
        assert_eq!(
            list,
            &vec![
                ContextEvent::Mcp { seq: 5, server: "slack".into(), tokens: 1_000.0 },
                ContextEvent::Mcp { seq: 8, server: "slack".into(), tokens: 1_000.0 },
                ContextEvent::Mcp { seq: 12, server: "shots".into(), tokens: 10.0 + TOKENS_PER_IMAGE },
                ContextEvent::Compacted { seq: 6 },
            ]
        );

        // The first turn carries only what came after the compaction: 1000 + 1610 of its 200k context.
        let c1: Vec<Turn> = turns.iter().filter(|t| t.session == "c1").cloned().collect();
        let v = summarize(&c1, &events, None);
        let shots = v["mcp"].as_array().unwrap().iter().find(|m| m["server"] == "shots").unwrap()["share"].as_f64().unwrap();
        let slack = v["mcp"].as_array().unwrap().iter().find(|m| m["server"] == "slack").unwrap()["share"].as_f64().unwrap();
        assert!(close(slack / shots, 1_000.0 / (10.0 + TOKENS_PER_IMAGE)));
        // The first turn wrote 60k after 26 hours away; the second wrote 60k too but had no pause.
        assert!(close(share(&v, "idle"), 2.0 / 5.0));
    }
}
