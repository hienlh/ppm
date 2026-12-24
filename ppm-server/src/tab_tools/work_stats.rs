//! `work_stats` (`journal/work-stats.ts` and `liveWorkStats` of the pinned reference): facts about one project's work over a day or a
//! range, read only from what PPM already stores, never a transcript. Per chat that ran (the session trace): turns, active minutes
//! (each turn from its start to its end, capped), the user's stops, errors, limit hits, and cost and tokens from `turn_usage` where
//! recorded. The project's tasks: open ones by status, overdue, stuck, waiting and reopened.
use super::journal::{add_days, chat_of, is_assistant, range_args, scrub_text, NO_PROJECT};
use crate::{assistant::project_scope::Listed, basic::sessions::{live_id, row_of_provider_id}, Server};
use regex::Regex;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::sync::LazyLock;

/// A turn counted longer than this is cut to it: a turn left open by a crash is not a day's work.
const MAX_TURN_MS: i64 = 3 * 60 * 60_000;
const MAX_CHATS_LISTED: usize = 40;
const MAX_TASKS_LISTED: usize = 25;
const MAX_DAYS: i64 = 31;
const DAY_MS: i64 = 24 * 60 * 60_000;

const TRACES_SQL: &str = "SELECT trace_id, MIN(ts), MAX(ts) FROM session_events WHERE ts >= ?1 AND ts < ?2 AND type IN ('user_message', 'turn_started') GROUP BY trace_id ORDER BY MIN(ts) LIMIT 500";
const EVENTS_SQL: &str = "SELECT ts, type,
    CASE WHEN type = 'done' THEN json_extract(payload_json, '$.resultSubtype') END,
    CASE WHEN type IN ('error', 'run_failed') THEN substr(json_extract(payload_json, '$.message'), 1, 300) END,
    CASE WHEN type = 'turn_aborted' THEN json_extract(payload_json, '$.reason') END
  FROM session_events WHERE trace_id = ?1 AND ts >= ?2 AND ts < ?3
    AND type IN ('turn_started', 'user_message', 'done', 'run_failed', 'error', 'turn_aborted', 'account_retry')
    AND json_extract(payload_json, '$.parentToolUseId') IS NULL ORDER BY seq";

fn iso(ms: i64) -> String {
    jiff::Timestamp::from_millisecond(ms).map_or_else(|_| String::new(), |t| t.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
}

fn sql_time(ms: i64) -> String {
    iso(ms).replace('T', " ").chars().take(19).collect()
}

/// `text.slice(0, n)` in UTF-16 units.
fn slice(text: &str, n: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().take(n).collect();
    String::from_utf16_lossy(&units)
}

/// `Math.round` (halves go up).
fn round(x: f64) -> i64 {
    (x + 0.5).floor() as i64
}

struct Chat {
    session: String,
    aliases: Vec<String>,
    project_path: Option<String>,
    title: Option<String>,
    provider: Option<String>,
    skip: bool,
}

/// What PPM knows of the chat a trace belongs to: its current id (a Codex chat is renamed on its first turn), every id it has gone by,
/// its project, title and provider, and whether it is no work chat (the Assistant's own, or a design's).
fn chat_facts(db: &Connection, trace: &str) -> rusqlite::Result<Chat> {
    // The row behind a provider's id (a Codex thread, an Antigravity ACP session, a Cursor CLI session) and the id the chat goes by now:
    // the same maps the chat list and the restart news read.
    let row_id = row_of_provider_id(db, trace).unwrap_or_else(|| trace.to_owned());
    let row = db
        .query_row("SELECT s.id, s.project, s.title FROM chat_sessions s WHERE s.id = ?1", [&row_id], |r| {
            Ok((r.get::<_, String>(0)?, live_id(db, &row_id), r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?))
        })
        .optional()?;
    let Some((original, current, project, own_title)) = row else {
        return Ok(Chat { session: trace.to_owned(), aliases: vec![trace.to_owned()], project_path: None, title: None, provider: None, skip: false });
    };
    let named: Option<String> = db
        .query_row("SELECT title FROM session_titles WHERE session_id IN (?1, ?2) AND title <> '' LIMIT 1", [&current, &original], |r| r.get(0))
        .optional()?;
    let project = project.unwrap_or_default();
    let design = db.query_row("SELECT EXISTS(SELECT 1 FROM session_designs WHERE session_id IN (?1, ?2))", [&current, &original], |r| r.get::<_, bool>(0))?;
    // An internal chat (`chat::internal`) is no work chat either: PPM's own runs in a folder that is no project.
    let internal = crate::chat::internal::is_internal(db, &original)?;
    let skip = project == crate::assistant::ASSISTANT_PROJECT || is_assistant(db, &current) || design || internal;
    let project_path = db.query_row("SELECT path FROM projects WHERE name = ?1", [&project], |r| r.get::<_, String>(0)).optional()?;
    let mut aliases = vec![current.clone()];
    if original != current {
        aliases.push(original.clone());
    }
    Ok(Chat {
        provider: chat_of(db, &current).1,
        session: current,
        aliases,
        project_path,
        title: named.or(own_title).filter(|t| !t.is_empty()),
        skip,
    })
}

fn chat_stats(db: &Connection, trace_db: &Connection, scrub: &dyn Fn(&str) -> String, key: &str, start: i64, end: i64) -> rusqlite::Result<Value> {
    static LIMIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\b(usage limit|rate limit|rate_limit|limit reached|overloaded|429|quota)\b").unwrap());
    let traces: Vec<(String, i64, i64)> = trace_db
        .prepare(TRACES_SQL)?
        .query_map(params![start, end], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let has_usage = db.query_row("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'turn_usage'", [], |_| Ok(())).optional()?.is_some();
    let mut stats: Vec<(i64, Value)> = vec![];
    for (trace, first_ts, last_ts) in traces {
        let chat = chat_facts(db, &trace)?;
        if chat.project_path.as_deref() != Some(key) || chat.skip {
            continue;
        }
        type Row = (i64, String, Option<String>, Option<String>, Option<String>);
        let rows: Vec<Row> = trace_db
            .prepare(EVENTS_SQL)?
            .query_map(params![trace, start, end], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let (mut turns, mut active_ms, mut stops, mut errors, mut limit_hits) = (0i64, 0i64, 0i64, 0i64, 0i64);
        let mut open: Option<i64> = None;
        let close = |open: &mut Option<i64>, ts: i64, active: &mut i64| {
            if let Some(from) = open.take() {
                *active += (ts - from).max(0).min(MAX_TURN_MS);
            }
        };
        let has_turn_started = rows.iter().any(|r| r.1 == "turn_started");
        for (ts, kind, subtype, message, reason) in &rows {
            let starts = if has_turn_started { kind == "turn_started" } else { kind == "user_message" };
            if starts {
                close(&mut open, *ts, &mut active_ms);
                open = Some(*ts);
                turns += 1;
                continue;
            }
            match kind.as_str() {
                "account_retry" => limit_hits += 1,
                "done" => {
                    if subtype.as_deref().is_some_and(|s| !s.is_empty() && s != "success") {
                        errors += 1;
                    }
                    close(&mut open, *ts, &mut active_ms);
                }
                "turn_aborted" => {
                    if open.is_some() && reason.as_deref() == Some("ws_cancel") {
                        stops += 1;
                    }
                    close(&mut open, *ts, &mut active_ms);
                }
                "error" | "run_failed" => {
                    errors += 1;
                    if message.as_deref().is_some_and(|m| LIMIT.is_match(m)) {
                        limit_hits += 1;
                    }
                    if kind == "run_failed" {
                        close(&mut open, *ts, &mut active_ms);
                    }
                }
                _ => {}
            }
        }
        // A turn with no end in the range ran until the chat's last event there (then the cap applies).
        if open.is_some() {
            let last: Option<i64> = trace_db.query_row("SELECT MAX(ts) FROM session_events WHERE trace_id = ?1 AND ts >= ?2 AND ts < ?3", params![trace, start, end], |r| r.get(0))?;
            close(&mut open, last.unwrap_or(last_ts), &mut active_ms);
        }
        let (mut cost, mut input, mut output) = (Value::Null, Value::Null, Value::Null);
        if has_usage {
            let mut ids: Vec<String> = vec![chat.session.clone(), trace.clone()];
            ids.extend(chat.aliases.iter().cloned());
            let mut seen = std::collections::HashSet::new();
            ids.retain(|i| seen.insert(i.clone()));
            // The rows hold Claude's running totals: a turn's own part is taken over the whole chat, then the parts recorded in
            // the range are added up. A chat's ids (its session, trace and aliases) are separate series of totals.
            let (from, to) = (sql_time(start), sql_time(end));
            let (mut c, mut i, mut o, mut n) = (0.0, 0.0, 0.0, 0i64);
            // Whether the rows are totals follows the chat's provider, not the rows' model names.
            let running = crate::basic::turn_usage::runs_totals(chat.provider.as_deref());
            for id in &ids {
                for (at, part) in crate::basic::turn_usage::session_turn_parts(db, id, running)? {
                    if at.as_deref().is_some_and(|at| at >= from.as_str() && at < to.as_str()) {
                        c += part.cost;
                        i += part.input + part.cache_read + part.cache_write;
                        o += part.output;
                        n += 1;
                    }
                }
            }
            if n > 0 {
                cost = number(round(c * 100.0) as f64 / 100.0);
                input = json!(i.round() as i64);
                output = json!(o.round() as i64);
            }
        }
        if turns == 0 && errors == 0 {
            continue;
        }
        let active_minutes = round(active_ms as f64 / 60_000.0);
        let title = chat.title.clone().unwrap_or_else(|| format!("Chat {}", chat.session.chars().take(8).collect::<String>()));
        stats.push((
            active_minutes,
            json!({
                "sessionId": chat.session, "title": slice(&scrub(&title), 100), "provider": chat.provider, "turns": turns, "activeMinutes": active_minutes,
                "stops": stops, "errors": errors, "limitHits": limit_hits, "costUsd": cost, "inputTokens": input, "outputTokens": output,
                "firstAt": iso(first_ts), "lastAt": iso(last_ts),
            }),
        ));
    }
    stats.sort_by_key(|s| std::cmp::Reverse(s.0));
    let more = stats.len().saturating_sub(MAX_CHATS_LISTED);
    let chats: Vec<Value> = stats.into_iter().take(MAX_CHATS_LISTED).map(|s| s.1).collect();
    Ok(json!({"chats": chats, "more": more}))
}

/// A JavaScript number: a whole one prints without a fraction.
fn number(x: f64) -> Value {
    if x.fract() == 0.0 && x.abs() < 1e15 { json!(x as i64) } else { json!(x) }
}

fn has_table(db: &Connection, name: &str) -> bool {
    db.query_row("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1", [name], |_| Ok(())).optional().ok().flatten().is_some()
}

struct Open {
    number: i64,
    title: String,
    due: Option<String>,
    updated: i64,
    waiting_on: Option<String>,
    waiting_since: Option<i64>,
    status: String,
    group: String,
}

fn task_health(db: &Connection, scrub: &dyn Fn(&str) -> String, key: &str, now: i64, today: &str, stuck_days: i64, start: i64, end: i64) -> rusqlite::Result<Value> {
    let empty = json!({"enabled": false, "openByStatus": [], "overdue": [], "stuck": [], "waiting": [], "reopened": []});
    if !has_table(db, "tasks") || !has_table(db, "task_statuses") {
        return Ok(empty);
    }
    let enabled = has_table(db, "task_projects")
        && db.query_row("SELECT enabled FROM task_projects WHERE project_key = ?1", [key], |r| r.get::<_, i64>(0)).optional()? == Some(1);
    if !enabled {
        return Ok(empty);
    }
    let open: Vec<Open> = db
        .prepare(
            "SELECT t.number, t.title, t.due_date, t.updated_at, t.waiting_on_member_id, t.waiting_since, s.name, s.base_group \
             FROM tasks t JOIN task_statuses s ON s.id = t.status_id WHERE t.project_key = ?1 AND t.deleted_at IS NULL AND t.closed_at IS NULL",
        )?
        .query_map([key], |r| Ok(Open { number: r.get(0)?, title: r.get(1)?, due: r.get(2)?, updated: r.get(3)?, waiting_on: r.get(4)?, waiting_since: r.get(5)?, status: r.get(6)?, group: r.get(7)? }))?
        .collect::<rusqlite::Result<_>>()?;
    let task_ref = |number: i64, title: &str| json!({"task": format!("#{number}"), "title": slice(&scrub(title), 100)});
    let with = |base: Value, extra: Value| {
        let mut base = base;
        for (k, v) in extra.as_object().into_iter().flatten() {
            base[k] = v.clone();
        }
        base
    };
    let mut by_status: Vec<(String, String, i64)> = vec![];
    for r in &open {
        match by_status.iter_mut().find(|s| s.0 == r.status) {
            Some(s) => s.2 += 1,
            None => by_status.push((r.status.clone(), r.group.clone(), 1)),
        }
    }
    by_status.sort_by_key(|s| std::cmp::Reverse(s.2));
    let members: std::collections::HashMap<String, String> = if has_table(db, "task_members") {
        db.prepare("SELECT id, name FROM task_members WHERE project_key = ?1")?.query_map([key], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?
    } else {
        Default::default()
    };
    let reopened: Vec<(i64, String, i64, String)> = if has_table(db, "task_history") {
        db.prepare(
            "SELECT h.at, h.actor_label, t.number, t.title FROM task_history h JOIN tasks t ON t.id = h.task_id \
             WHERE h.project_key = ?1 AND h.kind = 'reopened' AND h.at >= ?2 AND h.at < ?3 ORDER BY h.id LIMIT ?4",
        )?
        .query_map(params![key, start, end, MAX_TASKS_LISTED as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<rusqlite::Result<_>>()?
    } else {
        vec![]
    };
    let mut overdue: Vec<&Open> = open.iter().filter(|r| r.due.as_deref().is_some_and(|d| d < today)).collect();
    overdue.sort_by(|a, b| a.due.cmp(&b.due));
    let mut stuck: Vec<&Open> = open.iter().filter(|r| now - r.updated >= stuck_days * DAY_MS).collect();
    stuck.sort_by_key(|r| r.updated);
    let mut waiting: Vec<&Open> = open.iter().filter(|r| r.waiting_on.as_deref().is_some_and(|w| !w.is_empty())).collect();
    waiting.sort_by_key(|r| r.waiting_since.unwrap_or(0));
    Ok(json!({
        "enabled": true,
        "openByStatus": by_status.iter().map(|(status, group, count)| json!({"status": status, "group": group, "count": count})).collect::<Vec<_>>(),
        "overdue": overdue.iter().take(MAX_TASKS_LISTED).map(|r| with(task_ref(r.number, &r.title), json!({"due": r.due}))).collect::<Vec<_>>(),
        "stuck": stuck.iter().take(MAX_TASKS_LISTED).map(|r| with(task_ref(r.number, &r.title), json!({"status": r.status, "unchangedDays": (now - r.updated).div_euclid(DAY_MS)}))).collect::<Vec<_>>(),
        "waiting": waiting.iter().take(MAX_TASKS_LISTED).map(|r| {
            let who = r.waiting_on.as_deref().unwrap_or("");
            let on = if who == "me" { "You".to_owned() } else { members.get(who).cloned().unwrap_or_else(|| "someone".into()) };
            let days = r.waiting_since.filter(|s| *s != 0).map_or(Value::Null, |s| json!((now - s).div_euclid(DAY_MS)));
            with(task_ref(r.number, &r.title), json!({"on": on, "days": days}))
        }).collect::<Vec<_>>(),
        "reopened": reopened.iter().map(|(at, by, number, title)| with(task_ref(*number, title), json!({"at": iso(*at), "by": slice(&scrub(by), 60)}))).collect::<Vec<_>>(),
    }))
}

/// The instants a range of days covers, `[start, end)`: from local midnight of the first day to local midnight after the last, or to now
/// when that is earlier. The days are the server's own calendar, never UTC's.
fn window(first: &str, last: &str, now: i64, zone: &str) -> (i64, i64) {
    let start = crate::assistant::digest::instant_of(first, "00:00", zone);
    let end = add_days(last, 1).map_or(now, |next| now.min(crate::assistant::digest::instant_of(&next, "00:00", zone)));
    (start, end)
}

/// The tool's answer text (`stats` of `journal-tools.ts`), or the refusal.
pub(super) fn answer(s: &Server, db: &Connection, project: Option<&Listed>, args: &Value) -> Result<String, String> {
    let project = project.ok_or(NO_PROJECT)?;
    let zone = crate::assistant::digest::server_time_zone();
    let now = jiff::Timestamp::now().as_millisecond();
    let today = crate::assistant::digest::local_date(now, &zone);
    let (first, last) = range_args(args, &today, MAX_DAYS)?;
    let stuck = match &args["stuck_days"] {
        Value::Null => 7,
        Value::Number(n) if n.as_f64().is_some_and(|v| v.fract() == 0.0 && (1.0..=90.0).contains(&v)) => n.as_f64().unwrap() as i64,
        _ => return Err("`stuck_days` must be a whole number from 1 to 90.".into()),
    };
    let (start, end) = window(&first, &last, now, &zone);
    let scrub = |text: &str| scrub_text(s, text);
    let chats = match crate::session_trace::open(&s.home).and_then(|trace| chat_stats(db, &trace, &scrub, &project.path, start, end)) {
        Ok(chats) => chats,
        Err(e) => json!({"error": format!("The session trace could not be read: {e}")}),
    };
    let tasks = task_health(db, &scrub, &project.path, now, &today, stuck, start, end).map_err(|e| format!("The journal could not be read: {e}"))?;
    let out = json!({"project": project.name, "from": first, "to": last, "chats": chats, "tasks": tasks});
    Ok(crate::assistant::family::pretty1(&out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(rfc: &str) -> i64 {
        rfc.parse::<jiff::Timestamp>().unwrap().as_millisecond()
    }

    fn traces(c: &Connection, start: i64, end: i64) -> Vec<String> {
        c.prepare(TRACES_SQL).unwrap().query_map(params![start, end], |r| r.get::<_, String>(0)).unwrap().collect::<Result<_, _>>().unwrap()
    }

    #[test]
    fn a_day_runs_from_local_midnight_to_local_midnight() {
        // UTC+14: Dec 2 there began at 10:00 UTC on Dec 1.
        let (start, end) = window("2026-12-02", "2026-12-02", ms("2026-12-05T00:00:00Z"), "Pacific/Kiritimati");
        assert_eq!(start, ms("2026-12-01T10:00:00Z"));
        assert_eq!(end, ms("2026-12-02T10:00:00Z"));
        // UTC-12: Dec 1 there ends at 12:00 UTC on Dec 2.
        let (start, end) = window("2026-12-01", "2026-12-01", ms("2026-12-05T00:00:00Z"), "Etc/GMT+12");
        assert_eq!((start, end), (ms("2026-12-01T12:00:00Z"), ms("2026-12-02T12:00:00Z")));
        // A range ends with its last day, and today's ends now.
        let now = ms("2026-12-02T03:00:00Z");
        assert_eq!(window("2026-11-30", "2026-12-01", now, "Etc/GMT+12").1, now);
        // A day of 23 hours (the clocks go forward in New York on 2026-03-08) and one of 25 (back on 2026-11-01).
        let (a, b) = window("2026-03-08", "2026-03-08", ms("2026-12-05T00:00:00Z"), "America/New_York");
        assert_eq!(b - a, 23 * 3_600_000);
        let (a, b) = window("2026-11-01", "2026-11-01", ms("2026-12-05T00:00:00Z"), "America/New_York");
        assert_eq!(b - a, 25 * 3_600_000);
    }

    fn chat_db() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE chat_sessions (id TEXT PRIMARY KEY, project TEXT, title TEXT, created TEXT);
             CREATE TABLE internal_chats (id TEXT PRIMARY KEY, folder TEXT NOT NULL);
             CREATE TABLE codex_sessions (id TEXT PRIMARY KEY, thread_id TEXT);
             CREATE TABLE antigravity_sessions (id TEXT PRIMARY KEY, acp_id TEXT);
             CREATE TABLE cursor_sessions (id TEXT PRIMARY KEY, cli_id TEXT);
             CREATE TABLE other_chat_providers (id TEXT, provider TEXT);
             CREATE TABLE session_titles (session_id TEXT, title TEXT);
             CREATE TABLE session_designs (session_id TEXT, design_slug TEXT);
             CREATE TABLE assistant_sessions (id TEXT);
             CREATE TABLE projects (name TEXT, path TEXT);
             CREATE TABLE turn_usage (session_id TEXT, input_tokens INTEGER, output_tokens INTEGER, cache_read_tokens INTEGER, cache_write_tokens INTEGER, cost_usd REAL, recorded_at TEXT, model TEXT);
             INSERT INTO projects VALUES ('p', '/p');
             INSERT INTO chat_sessions VALUES ('c1', 'p', 'Plan', '2026-12-01');",
        )
        .unwrap();
        c
    }

    #[test]
    fn a_chats_turns_stops_errors_limit_hits_and_open_turn_are_counted_as_the_reference_counts_them() {
        let (db, trace) = (chat_db(), Connection::open_in_memory().unwrap());
        trace.execute_batch("CREATE TABLE session_events (trace_id TEXT, seq INTEGER, ts INTEGER, type TEXT, payload_json TEXT)").unwrap();
        let mut seq = 0;
        let mut ev = |ts: i64, kind: &str, payload: Value| {
            seq += 1;
            trace.execute("INSERT INTO session_events VALUES ('c1', ?1, ?2, ?3, ?4)", params![seq, ts * 1000, kind, payload.to_string()]).unwrap();
        };
        ev(0, "turn_started", json!({}));
        ev(5, "turn_started", json!({"parentToolUseId": "toolu_1"})); // a subagent's: not counted
        ev(100, "done", json!({"resultSubtype": "success"}));
        ev(200, "turn_started", json!({}));
        ev(210, "error", json!({"message": "429 rate limit hit"}));
        ev(260, "done", json!({"resultSubtype": "error_max_turns"}));
        ev(300, "turn_started", json!({}));
        ev(320, "turn_aborted", json!({"reason": "ws_cancel"}));
        ev(400, "turn_started", json!({})); // never ends: it runs to the chat's last event
        ev(410, "account_retry", json!({}));
        db.execute("INSERT INTO turn_usage VALUES ('c1', 100, 50, 10, 5, 0.014, '2026-12-01 00:00:10', 'claude-opus-5-5'), ('c1', 100, 50, 10, 5, 0.014, '2026-12-01 00:00:20', 'claude-opus-5-5')", []).unwrap();
        let out = chat_stats(&db, &trace, &|t| t.to_owned(), "/p", 0, 1_000_000).unwrap();
        let chat = &out["chats"][0];
        assert_eq!((chat["turns"].as_i64(), chat["stops"].as_i64(), chat["errors"].as_i64(), chat["limitHits"].as_i64()), (Some(4), Some(1), Some(2), Some(2)));
        // 100 s + 60 s + 20 s + the open turn's 10 s to the last event = 190 s.
        assert_eq!(chat["activeMinutes"], 3);
        assert_eq!(chat["title"], "Plan");
        // The usage rows are stamped far from this window, so none counts; the two tokens columns stay null.
        assert!(chat["inputTokens"].is_null());
        assert_eq!(out["more"], 0);
    }

    #[test]
    fn a_renamed_chat_is_one_chat_under_its_first_id_and_under_the_id_its_provider_gave_it() {
        // Codex (thread), Antigravity (ACP session) and Cursor (CLI session) each rename a chat; the chat list and the restart news read one map.
        for (table, column) in crate::basic::sessions::PROVIDER_ID_MAPS {
            let (db, trace) = (chat_db(), Connection::open_in_memory().unwrap());
            db.execute_batch(&format!(
                "DELETE FROM {table}; INSERT INTO {table}(id, {column}) VALUES ('c1', 'new-id');
                 INSERT INTO turn_usage VALUES ('c1', 10, 5, 0, 0, 0.5, '2026-12-01 00:00:10', 'claude-opus-5-5'), ('new-id', 20, 7, 0, 0, 0.25, '2026-12-01 00:00:20', 'claude-opus-5-5');"
            ))
            .unwrap();
            trace.execute_batch("CREATE TABLE session_events (trace_id TEXT, seq INTEGER, ts INTEGER, type TEXT, payload_json TEXT)").unwrap();
            let start = ms("2026-12-01T00:00:00Z");
            // Turns were traced under the old id, then under the new one.
            for (trace_id, seq, at) in [("c1", 1, 1_000), ("new-id", 2, 2_000)] {
                trace.execute("INSERT INTO session_events VALUES (?1, ?2, ?3, 'turn_started', '{}')", params![trace_id, seq, start + at]).unwrap();
            }
            for id in ["c1", "new-id"] {
                let chat = chat_facts(&db, id).unwrap();
                assert_eq!((chat.session.as_str(), chat.project_path.as_deref()), ("new-id", Some("/p")), "{table}: looked up as {id}");
                assert_eq!(chat.aliases, vec!["new-id".to_owned(), "c1".to_owned()], "{table}: looked up as {id}");
            }
            let out = chat_stats(&db, &trace, &|t| t.to_owned(), "/p", start, start + 86_400_000).unwrap();
            let chats = out["chats"].as_array().unwrap();
            assert_eq!(chats.len(), 2, "{table}: each trace id is read as it was traced");
            assert!(chats.iter().all(|c| c["sessionId"] == "new-id"), "{table}: the chat is named by its provider's id");
            assert!(chats.iter().all(|c| c["inputTokens"] == 30 && c["outputTokens"] == 12 && c["costUsd"] == 0.75), "{table}: usage under either id counts");
        }
    }

    #[test]
    fn an_event_at_midnight_belongs_to_the_day_it_begins_and_one_a_millisecond_before_to_the_day_before() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE session_events (trace_id TEXT, seq INTEGER, ts INTEGER, type TEXT, payload_json TEXT)").unwrap();
        let midnight = ms("2026-12-01T10:00:00Z");
        for (trace, ts) in [("before", midnight - 1), ("at", midnight), ("last", midnight + 86_400_000 - 1), ("next", midnight + 86_400_000)] {
            c.execute("INSERT INTO session_events VALUES (?1, 1, ?2, 'turn_started', '{}')", params![trace, ts]).unwrap();
        }
        let (start, end) = window("2026-12-02", "2026-12-02", ms("2026-12-05T00:00:00Z"), "Pacific/Kiritimati");
        assert_eq!(traces(&c, start, end), vec!["at", "last"]);
    }

    /// `turn_usage` rows hold Claude's running totals, so a range adds up each turn's own part, not the totals.
    #[test]
    fn a_range_sums_the_parts_of_the_turns_recorded_in_it_not_their_running_totals() {
        let (db, trace) = (chat_db(), Connection::open_in_memory().unwrap());
        trace.execute_batch("CREATE TABLE session_events (trace_id TEXT, seq INTEGER, ts INTEGER, type TEXT, payload_json TEXT)").unwrap();
        let start = ms("2026-12-01T00:00:00Z");
        trace.execute("INSERT INTO session_events VALUES ('c1', 1, ?1, 'turn_started', '{}')", params![start + 1_000]).unwrap();
        // input, output, cache read, cache write, cost, time: the chat had spent $20 and 91k tokens before the day began; the
        // 02:00 row is a restarted CLI that restored a lower total than the 01:00 one had reached.
        for (input, output, read, write, cost, at) in [
            (1000, 100, 90_000, 500, 20.0, "2026-11-30 12:00:00"),
            (1010, 130, 91_000, 520, 20.5, "2026-12-01 01:00:00"),
            (1005, 110, 90_100, 503, 20.25, "2026-12-01 02:00:00"),
            (1015, 150, 91_500, 530, 20.75, "2026-12-01 03:00:00"),
        ] {
            db.execute("INSERT INTO turn_usage VALUES ('c1', ?1, ?2, ?3, ?4, ?5, ?6, 'claude-opus-5-5')", params![input, output, read, write, cost, at]).unwrap();
        }
        let out = chat_stats(&db, &trace, &|t| t.to_owned(), "/p", start, start + 86_400_000).unwrap();
        let chat = &out["chats"][0];
        // Parts: 0.5 + 0.25 + 0.5 dollars; prefix (10+1000+20) + (5+100+3) + (10+1400+27); output 30 + 10 + 40.
        assert_eq!(chat["costUsd"], 1.25);
        assert_eq!(chat["inputTokens"], 2_575);
        assert_eq!(chat["outputTokens"], 80);
    }
}

#[cfg(test)]
mod internal_reader_tests {
    /// `work_stats` (and the journal it feeds) counts no internal chat (`chat::internal`) as work.
    #[test]
    fn an_internal_chat_is_no_work_chat() {
        let f = crate::chat::internal::fixture::new();
        let db = f.db();
        for id in f.internal() {
            assert!(super::chat_facts(&db, id).unwrap().skip, "{id}");
        }
        assert!(!super::chat_facts(&db, &f.project_chat).unwrap().skip);
    }
}
