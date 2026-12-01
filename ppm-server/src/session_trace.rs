//! Session trace over HTTP (`routes/trace.ts` + `session-trace/`): browser logs coming in at `POST /api/trace`, a session's
//! timeline going out at `GET /api/trace/sessions/:id`. The rows live in `session-trace.db` beside the main database, with the
//! schema the reference creates (`session_events`, `trace_aliases`, `trace_devices`, version 2), so the file means the same
//! thing to both servers. Both routes are behind the login.
//!
//! The agent half of the trace (a provider's stream, PPM's own inputs and outcomes) is not written by this server yet; a
//! timeline therefore holds the browser rows and whatever else the file already carries.
use crate::{
    api::{bad, ok, Failure, Reply},
    basic::system_procs::redact_secrets,
    Server,
};
use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use regex::Regex;
use rusqlite::{params, Connection, TransactionBehavior};
use serde_json::{json, Map, Value};
use std::{
    collections::HashMap,
    path::Path as FsPath,
    sync::{LazyLock, Mutex},
    time::Duration,
};

const SCHEMA_VERSION: i64 = 2;
const MAX_BATCH: usize = 50;
const MAX_PAYLOAD_BYTES: usize = 16 * 1024;
const MAX_BODY_BYTES: usize = MAX_BATCH * MAX_PAYLOAD_BYTES + 64 * 1024;
const MAX_TIMELINE_ROWS: f64 = 20_000.0;
const MAX_BACKDATE_MS: i64 = 30 * 24 * 60 * 60 * 1000;
const DEVICE_REWRITE_MS: i64 = 60 * 60 * 1000;
const BROWSER_TYPES: [&str; 11] = [
    "console_log", "console_info", "console_debug", "console_warn", "console_error", "browser_error", "unhandled_rejection",
    "render_error", "chunk_error", "entry_never_ran", "console_dropped",
];

pub fn routes() -> Router<Server> {
    Router::new().route("/api/trace", post(ingest)).route("/api/trace/sessions/{id}", get(timeline))
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// The trace database, created and migrated when missing. The pragmas are in the reference's order, `busy_timeout` first.
pub fn open(home: &FsPath) -> rusqlite::Result<Connection> {
    let db = Connection::open(home.join("session-trace.db"))?;
    db.busy_timeout(Duration::from_millis(2000))?;
    db.query_row("PRAGMA auto_vacuum = INCREMENTAL", [], |_| Ok(())).ok();
    db.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))?;
    db.execute_batch("PRAGMA synchronous = NORMAL")?;
    migrate(&db)?;
    Ok(db)
}

fn migrate(db: &Connection) -> rusqlite::Result<()> {
    let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version < 1 {
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS session_events (
               trace_id TEXT NOT NULL, seq INTEGER NOT NULL, turn_id TEXT, ts INTEGER NOT NULL, source TEXT NOT NULL,
               origin TEXT NOT NULL, provider_id TEXT, ref_id TEXT, type TEXT NOT NULL, payload_json TEXT NOT NULL,
               PRIMARY KEY (trace_id, seq));
             CREATE INDEX IF NOT EXISTS idx_session_events_ref ON session_events(ref_id, ts) WHERE ref_id IS NOT NULL;
             CREATE INDEX IF NOT EXISTS idx_session_events_ts ON session_events(ts);
             CREATE TABLE IF NOT EXISTS trace_aliases (alias_id TEXT PRIMARY KEY, trace_id TEXT NOT NULL, ts INTEGER NOT NULL);
             PRAGMA user_version = 1;",
        )?;
    }
    if version < 2 {
        db.execute_batch(&format!(
            "CREATE TABLE IF NOT EXISTS trace_devices (device_id TEXT PRIMARY KEY, user_agent TEXT NOT NULL, last_seen INTEGER NOT NULL);
             PRAGMA user_version = {SCHEMA_VERSION};"
        ))?;
    }
    Ok(())
}

// ---- what a browser may send

struct Entry {
    ts: f64,
    kind: String,
    ref_id: Option<String>,
    payload: Map<String, Value>,
}

struct Batch {
    device_id: String,
    sent_at: f64,
    entries: Vec<Entry>,
}

fn matches(pattern: &'static str, text: &str) -> bool {
    static CACHE: LazyLock<Mutex<HashMap<&'static str, Regex>>> = LazyLock::new(Mutex::default);
    let mut cache = CACHE.lock().unwrap();
    cache.entry(pattern).or_insert_with(|| Regex::new(pattern).expect("pattern")).is_match(text)
}

/// `parseBrowserBatch`: refuses a batch whose envelope is wrong, drops the entries that do not fit.
fn parse_batch(raw: &Value) -> Result<(Batch, usize), String> {
    let Some(raw) = raw.as_object() else { return Err("body must be an object".into()) };
    let device_id = match raw.get("deviceId").and_then(Value::as_str) {
        Some(id) if matches(r"^[A-Za-z0-9-]{8,64}$", id) => id.to_owned(),
        _ => return Err("invalid deviceId".into()),
    };
    let Some(sent_at) = raw.get("sentAt").and_then(Value::as_f64) else { return Err("invalid sentAt".into()) };
    let Some(entries) = raw.get("entries").and_then(Value::as_array) else { return Err("entries must be an array".into()) };
    if entries.len() > MAX_BATCH {
        return Err(format!("at most {MAX_BATCH} entries per batch"));
    }
    let mut kept = Vec::new();
    for entry in entries {
        let Some(entry) = entry.as_object() else { continue };
        let Some(kind) = entry.get("type").and_then(Value::as_str).filter(|t| BROWSER_TYPES.contains(t)) else { continue };
        let Some(ts) = entry.get("ts").and_then(Value::as_f64) else { continue };
        let ref_id = match entry.get("refId") {
            None | Some(Value::Null) => None,
            Some(Value::String(id)) if matches(r"^[A-Za-z0-9._:-]{1,128}$", id) => Some(id.clone()),
            Some(_) => continue,
        };
        let Some(payload) = entry.get("payload").and_then(Value::as_object) else { continue };
        if serde_json::to_string(payload).map(|s| s.len()).unwrap_or(usize::MAX) > MAX_PAYLOAD_BYTES {
            continue;
        }
        kept.push(Entry { ts, kind: kind.to_owned(), ref_id, payload: payload.clone() });
    }
    let dropped = entries.len() - kept.len();
    Ok((Batch { device_id, sent_at, entries: kept }, dropped))
}

/// Every string inside a value redacted on its own (redacting the serialised JSON could eat a closing quote). Past depth
/// 8 a value is left as it is, as in the reference.
fn redact_deep(value: &Value, depth: usize) -> Value {
    match value {
        Value::String(s) => Value::String(redact_secrets(s)),
        _ if depth > 8 => value.clone(),
        Value::Array(items) => Value::Array(items.iter().map(|v| redact_deep(v, depth + 1)).collect()),
        Value::Object(map) => Value::Object(map.iter().map(|(k, v)| (k.clone(), redact_deep(v, depth + 1))).collect()),
        other => other.clone(),
    }
}

struct Row {
    trace_id: String,
    ts: i64,
    ref_id: Option<String>,
    kind: String,
    payload_json: String,
}

/// `browserRows`: timestamps are moved onto this server's clock by the offset the batch itself reveals.
fn browser_rows(batch: &Batch, now: i64, scrubber: Option<&crate::vault::scrubber::TurnSecretScrubber>) -> Vec<Row> {
    let offset = now as f64 - batch.sent_at;
    let scrub_on = scrubber.is_some_and(|s| s.any());
    batch
        .entries
        .iter()
        .map(|entry| {
            let moved = (entry.ts + offset).max((now - MAX_BACKDATE_MS) as f64).min(now as f64);
            // Math.round: halves go up.
            let ts = (moved + 0.5).floor() as i64;
            // `{ type, ...payload }`: a payload key of the same name replaces the value, not the position.
            let mut object = Map::new();
            object.insert("type".into(), json!(entry.kind));
            let base = Value::Object(entry.payload.clone());
            let filtered = if scrub_on {
                scrubber.unwrap().scrub_in(&base, entry.ref_id.as_deref())
            } else {
                base
            };
            if let Value::Object(redacted) = redact_deep(&filtered, 0) {
                for (k, v) in redacted {
                    object.insert(k, v);
                }
            }
            Row { trace_id: format!("browser:{}", batch.device_id), ts, ref_id: entry.ref_id.clone(), kind: entry.kind.clone(), payload_json: Value::Object(object).to_string() }
        })
        .collect()
}

/// Records one server/agent event into `session-trace.db`, filtering held vault values and
/// withholding locked `vault_read` / `vault_propose` payloads before writing. Best-effort.
pub fn record_server_event(
    s: &Server,
    session_id: &str,
    turn_id: Option<&str>,
    source: &str,
    origin: &str,
    provider_id: Option<&str>,
    kind: &str,
    payload: &Value,
) {
    let vault_names: Vec<String> = crate::storage::open_known(&s.home, Some(s.db_id))
        .ok()
        .and_then(|db| {
            let mut stmt = db.prepare("SELECT name FROM vault_items").ok()?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .ok()?
                .collect::<Result<Vec<_>, _>>()
                .ok()?;
            Some(rows)
        })
        .unwrap_or_default();
    let filtered = crate::vault::scrubber::filter_vault_trace_record(
        Some(session_id),
        payload,
        &s.vault.scrubber,
        &vault_names,
    );
    let redacted = redact_deep(&filtered, 0);
    let payload_json = redacted.to_string();
    let home = s.home.clone();
    let session = session_id.to_owned();
    let turn = turn_id.map(str::to_owned);
    let source = source.to_owned();
    let origin = origin.to_owned();
    let provider = provider_id.map(str::to_owned);
    let kind = kind.to_owned();
    let ts = now_ms();
    let write = move || {
        let Ok(mut db) = open(&home) else { return };
        let Ok(tx) = db.transaction_with_behavior(TransactionBehavior::Immediate) else { return };
        let trace_id: String = tx
            .query_row("SELECT trace_id FROM trace_aliases WHERE alias_id = ?", [&session], |r| r.get(0))
            .unwrap_or(session);
        let _ = tx.execute(
            "INSERT INTO session_events (trace_id, seq, turn_id, ts, source, origin, provider_id, ref_id, type, payload_json)
             SELECT ?1, COALESCE(MAX(seq), 0) + 1, ?2, ?3, ?4, ?5, ?6, NULL, ?7, ?8 FROM session_events WHERE trace_id = ?1",
            params![trace_id, turn, ts, source, origin, provider, kind, payload_json],
        );
        let _ = tx.commit();
    };
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        let _ = handle.spawn_blocking(write);
    } else {
        write();
    }
}

// ---- rate limit: a fixed window per device id, never per address

struct Window {
    start: i64,
    requests: u32,
    entries: usize,
}

static WINDOWS: LazyLock<Mutex<HashMap<String, Window>>> = LazyLock::new(Mutex::default);

/// Counts a request, or says how many milliseconds until this device may send again.
fn take(device: &str, entries: usize, now: i64) -> Result<(), i64> {
    const WINDOW_MS: i64 = 60_000;
    let mut windows = WINDOWS.lock().unwrap();
    if windows.get(device).is_none_or(|w| now - w.start >= WINDOW_MS) {
        windows.insert(device.to_owned(), Window { start: now, requests: 0, entries: 0 });
        if windows.len() > 1_000 {
            windows.retain(|_, w| now - w.start < WINDOW_MS);
        }
    }
    let w = windows.get_mut(device).expect("just inserted");
    if w.requests + 1 > 60 || w.entries + entries > 1_000 {
        return Err((w.start + WINDOW_MS - now).max(1));
    }
    w.requests += 1;
    w.entries += entries;
    Ok(())
}

// ---- the two routes

fn failure(status: StatusCode, message: &str) -> Failure {
    Failure(status, message.to_owned())
}

fn append(home: &FsPath, rows: &[Row]) -> rusqlite::Result<()> {
    let mut db = open(home)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    {
        // One statement, so the MAX and the insert cannot be split by another writer.
        let mut insert = tx.prepare(
            "INSERT INTO session_events (trace_id, seq, turn_id, ts, source, origin, provider_id, ref_id, type, payload_json)
             SELECT ?1, COALESCE(MAX(seq), 0) + 1, NULL, ?2, 'browser', 'browser', NULL, ?3, ?4, ?5 FROM session_events WHERE trace_id = ?1",
        )?;
        for r in rows {
            insert.execute(params![r.trace_id, r.ts, r.ref_id, r.kind, r.payload_json])?;
        }
    }
    tx.commit()
}

/// Which browser a device id is, rewritten at most once an hour while it does not change.
fn record_device(home: &FsPath, device: &str, user_agent: &str, now: i64) -> rusqlite::Result<()> {
    static SEEN: LazyLock<Mutex<HashMap<String, (String, i64)>>> = LazyLock::new(Mutex::default);
    let ua: String = user_agent.chars().take(512).collect();
    if SEEN.lock().unwrap().get(device).is_some_and(|(seen, at)| *seen == ua && now - at < DEVICE_REWRITE_MS) {
        return Ok(());
    }
    open(home)?.execute(
        "INSERT INTO trace_devices (device_id, user_agent, last_seen) VALUES (?, ?, ?)
         ON CONFLICT(device_id) DO UPDATE SET user_agent = excluded.user_agent, last_seen = excluded.last_seen",
        params![device, ua, now],
    )?;
    SEEN.lock().unwrap().insert(device.to_owned(), (ua, now));
    Ok(())
}

async fn ingest(State(s): State<Server>, headers: HeaderMap, body: Bytes) -> Result<Response, Failure> {
    let declared: u64 = headers.get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse().ok()).unwrap_or(0);
    if declared > MAX_BODY_BYTES as u64 || body.len() > MAX_BODY_BYTES {
        return Err(bad("batch too large"));
    }
    let raw: Value = serde_json::from_slice(&body).map_err(|_| bad("body must be JSON"))?;
    let (batch, dropped) = parse_batch(&raw).map_err(bad)?;
    let now = now_ms();
    if let Err(wait) = take(&batch.device_id, batch.entries.len(), now) {
        let mut reply = failure(StatusCode::TOO_MANY_REQUESTS, "too many trace entries from this device").into_response();
        reply.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_str(&((wait + 999) / 1000).to_string()).expect("digits"));
        return Ok(reply);
    }
    let rows = browser_rows(&batch, now, Some(&s.vault.scrubber));
    let user_agent = headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()).filter(|v| !v.is_empty()).map(str::to_owned);
    let home = s.home.clone();
    let device = batch.device_id.clone();
    let stored = tokio::task::spawn_blocking(move || -> rusqlite::Result<()> {
        append(&home, &rows)?;
        if let Some(ua) = user_agent {
            record_device(&home, &device, &ua, now)?;
        }
        Ok(())
    })
    .await;
    match stored {
        Ok(Ok(())) => Ok(ok(json!({"accepted": batch.entries.len(), "dropped": dropped})).into_response()),
        // 503 rather than 500: the client keeps the batch and tries again later.
        _ => Err(failure(StatusCode::SERVICE_UNAVAILABLE, "trace store unavailable")),
    }
}

/// `Number(text)` as JavaScript reads it: surrounding space ignored, empty is 0, `0x` hex, `Infinity`; anything else NaN.
pub(crate) fn js_number(text: &str) -> f64 {
    let t = text.trim();
    if t.is_empty() {
        return 0.0;
    }
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        return u64::from_str_radix(hex, 16).map(|n| n as f64).unwrap_or(f64::NAN);
    }
    match t {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    if t.chars().any(|c| c.is_ascii_alphabetic() && c != 'e' && c != 'E') {
        return f64::NAN;
    }
    t.parse().unwrap_or(f64::NAN)
}

fn event(r: &rusqlite::Row) -> rusqlite::Result<Value> {
    let payload_json: String = r.get("payload_json")?;
    let payload = serde_json::from_str(&payload_json).unwrap_or(Value::String(payload_json));
    Ok(json!({
        "traceId": r.get::<_, String>("trace_id")?, "seq": r.get::<_, i64>("seq")?, "turnId": r.get::<_, Option<String>>("turn_id")?,
        "ts": r.get::<_, i64>("ts")?, "source": r.get::<_, String>("source")?, "origin": r.get::<_, String>("origin")?,
        "providerId": r.get::<_, Option<String>>("provider_id")?, "refId": r.get::<_, Option<String>>("ref_id")?,
        "type": r.get::<_, String>("type")?, "payload": payload,
    }))
}

/// Recover the top-level turn outcome for a watch whose listener missed the live event.
pub(crate) fn turn_end_since(home: &FsPath, session: &str, since: i64) -> rusqlite::Result<Option<crate::assistant::watch::TraceTurnEnd>> {
    let db = open(home)?;
    let mut stmt = db.prepare("SELECT type,ts,json_extract(payload_json,'$.message'),json_extract(payload_json,'$.resultSubtype')
        FROM session_events WHERE trace_id=coalesce((SELECT trace_id FROM trace_aliases WHERE alias_id=?1),?1)
        AND type IN ('user_message','done','run_failed','turn_aborted','error','text','thinking','tool_use')
        AND json_extract(payload_json,'$.parentToolUseId') IS NULL ORDER BY seq DESC LIMIT 64")?;
    let mut rows = stmt.query([session])?;
    let mut end = None;
    let mut error = None;
    let mut subtype: Option<String> = None;
    while let Some(row) = rows.next()? {
        let kind: String = row.get(0)?;
        if end.is_none() {
            if kind == "turn_aborted" { continue; }
            let ts: i64 = row.get(1)?;
            if ts < since || !matches!(kind.as_str(), "done" | "run_failed" | "error") { return Ok(None); }
            end = Some(ts);
            if kind == "done" {
                subtype = row.get(3)?;
                continue;
            }
        } else {
            if kind == "turn_aborted" { error = None; break; }
            if matches!(kind.as_str(), "user_message" | "done") { break; }
            if error.is_some() { continue; }
            if kind != "error" { break; }
        }
        let message: Option<String> = row.get(2)?;
        error = Some(message.filter(|m| !m.is_empty()).unwrap_or_else(|| "The turn ended with an error.".into()));
    }
    Ok(end.map(|at| crate::assistant::watch::TraceTurnEnd {
        kind: if error.is_some() { "stopped" } else { "done" },
        at,
        stop_reason: error.map(|message| describe_stop(&message, subtype.as_deref())),
    }))
}

fn describe_stop(message: &str, subtype: Option<&str>) -> String {
    if subtype == Some("error_max_turns") {
        let limit = regex::Regex::new(r"(?i)maximum number of turns \(([0-9]+)\)").unwrap();
        let title = limit.captures(message).map(|c| format!("Stopped after {} steps (Max Turns)", &c[1]))
            .unwrap_or_else(|| "Stopped at the Max Turns limit".into());
        return format!("{title} — That is the step limit for one message, set in Settings → AI Provider.");
    }
    let mut lines = message.lines().map(str::trim).filter(|line| !line.is_empty());
    let first = lines.next();
    let title = match (subtype, first) {
        (Some("error_session_missing"), _) => "Claude Code no longer has this chat's history".to_owned(),
        (_, Some(line)) => format!("Stopped: {}", line.strip_suffix('.').unwrap_or(line)),
        _ => "Stopped by an error".to_owned(),
    };
    let detail = lines.collect::<Vec<_>>().join(" ");
    if detail.is_empty() { title } else { format!("{title} — {detail}") }
}

/// The session's own trace plus every browser row filed against it, under any id the session has had, oldest first.
fn read_timeline(home: &FsPath, session: &str, limit: i64) -> rusqlite::Result<Vec<Value>> {
    let db = open(home)?;
    let trace_id: String = db
        .query_row("SELECT trace_id FROM trace_aliases WHERE alias_id = ?", [session], |r| r.get(0))
        .unwrap_or_else(|_| session.to_owned());
    let mut ids = vec![trace_id.clone()];
    let mut aliases = db.prepare("SELECT alias_id FROM trace_aliases WHERE trace_id = ?")?;
    ids.extend(aliases.query_map([&trace_id], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?);
    let marks = vec!["?"; ids.len()].join(", ");
    let mut query = db.prepare(&format!(
        "SELECT * FROM (SELECT * FROM session_events WHERE trace_id = ? OR ref_id IN ({marks}) ORDER BY ts DESC, seq DESC LIMIT ?) ORDER BY ts, seq"
    ))?;
    let mut args: Vec<rusqlite::types::Value> = vec![trace_id.into()];
    args.extend(ids.into_iter().map(Into::into));
    args.push(limit.into());
    let rows = query.query_map(rusqlite::params_from_iter(args), event)?.collect();
    rows
}

async fn timeline(State(s): State<Server>, Path(id): Path<String>, Query(query): Query<HashMap<String, String>>) -> Reply {
    let asked = js_number(query.get("limit").map(String::as_str).unwrap_or(""));
    let limit = if asked.is_nan() || asked == 0.0 { 5_000.0 } else { asked };
    let limit = limit.max(1.0).min(MAX_TIMELINE_ROWS).floor() as i64;
    let home = s.home.clone();
    match tokio::task::spawn_blocking(move || read_timeline(&home, &id, limit)).await {
        Ok(Ok(events)) => Ok(Json(json!({"ok": true, "data": {"events": events}}))),
        Ok(Err(e)) => Err(Failure::from(e)),
        Err(e) => Err(failure(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn batch(entries: Value) -> Value {
        json!({"deviceId": "device-0001", "sentAt": 1000, "entries": entries})
    }

    #[test]
    fn a_batch_is_refused_whole_for_its_envelope_and_dropped_entry_by_entry() {
        assert_eq!(parse_batch(&json!([])).err().as_deref(), Some("body must be an object"));
        assert_eq!(parse_batch(&json!({"deviceId": "short", "sentAt": 1, "entries": []})).err().as_deref(), Some("invalid deviceId"));
        assert_eq!(parse_batch(&json!({"deviceId": "device-0001", "sentAt": "1", "entries": []})).err().as_deref(), Some("invalid sentAt"));
        assert_eq!(parse_batch(&json!({"deviceId": "device-0001", "sentAt": 1})).err().as_deref(), Some("entries must be an array"));
        let (kept, dropped) = parse_batch(&batch(json!([
            {"ts": 1, "type": "console_log", "payload": {}},
            {"ts": 1, "type": "nope", "payload": {}},
            {"ts": 1, "type": "console_log", "refId": "bad id", "payload": {}},
            {"ts": 1, "type": "console_log", "refId": "s-1", "payload": []},
            {"type": "console_log", "payload": {}},
            "x",
        ])))
        .unwrap();
        assert_eq!((kept.entries.len(), dropped), (1, 5));
    }

    #[test]
    fn timestamps_move_onto_the_server_clock_and_never_past_now_or_thirty_days_back() {
        let (b, _) = parse_batch(&batch(json!([
            {"ts": 900, "type": "console_error", "payload": {"a": 1}},
            {"ts": 5000, "type": "console_error", "payload": {}},
            {"ts": -1.0e12, "type": "console_error", "payload": {}},
        ])))
        .unwrap();
        let rows = browser_rows(&b, 10_000_000_000, None);
        assert_eq!(rows[0].ts, 10_000_000_000 - 100);
        assert_eq!(rows[1].ts, 10_000_000_000, "a future stamp is held at now");
        assert_eq!(rows[2].ts, 10_000_000_000 - MAX_BACKDATE_MS);
        assert_eq!(rows[0].payload_json, r#"{"type":"console_error","a":1}"#);
    }

    #[test]
    fn strings_are_redacted_one_by_one_and_a_payload_type_keeps_the_first_position() {
        let (b, _) = parse_batch(&batch(json!([{"ts": 1, "type": "console_log", "payload": {"msg": "Bearer abc123", "type": "mine", "n": ["token=zzz"]}}]))).unwrap();
        let rows = browser_rows(&b, 1000, None);
        assert_eq!(rows[0].payload_json, r#"{"type":"mine","msg":"Bearer [REDACTED]","n":["token=[REDACTED]"]}"#);
    }

    #[test]
    fn javascript_numbers() {
        assert_eq!(js_number(""), 0.0);
        assert_eq!(js_number(" 12 "), 12.0);
        assert_eq!(js_number("0x10"), 16.0);
        assert_eq!(js_number("1e3"), 1000.0);
        assert!(js_number("abc").is_nan() && js_number("1 2").is_nan() && js_number("inf").is_nan() && js_number("nan").is_nan());
        assert_eq!(js_number("Infinity"), f64::INFINITY);
    }

    #[test]
    fn a_device_gets_sixty_requests_and_a_thousand_entries_a_minute() {
        for _ in 0..60 {
            assert!(take("rate-device-a", 1, 5_000_000).is_ok());
        }
        assert_eq!(take("rate-device-a", 1, 5_000_000 + 10_000), Err(50_000));
        assert!(take("rate-device-a", 1, 5_000_000 + 60_000).is_ok());
        assert!(take("rate-device-b", 1_001, 5_000_000).is_err());
    }
}
