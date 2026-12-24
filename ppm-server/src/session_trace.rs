//! Session trace over HTTP (`routes/trace.ts` + `session-trace/`): browser logs coming in at `POST /api/trace`, a session's
//! timeline going out at `GET /api/trace/sessions/:id`. The rows live in `session-trace.db` beside the main database, with the
//! schema the reference creates (`session_events`, `trace_aliases`, `trace_devices`, version 2), so the file means the same
//! thing to both servers. Both routes are behind the login.
//!
//! The agent half (`trace-recorder.ts`): each chat's runs write what opened a turn, every event the provider sent, the
//! decisions taken on its behalf and how it ended, through one batching writer thread (`trace-writer.ts`). See `Recorder`.
use crate::{
    api::{bad, ok, Failure},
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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct TraceCleanupResult {
    pub deleted_by_age: usize,
    pub deleted_by_size: usize,
    pub freed_bytes: u64,
}

pub(crate) fn trace_db_size_bytes(db: &Connection) -> u64 {
    let page_count: i64 = db
        .query_row("PRAGMA page_count", [], |r| r.get(0))
        .unwrap_or(0);
    let page_size: i64 = db
        .query_row("PRAGMA page_size", [], |r| r.get(0))
        .unwrap_or(0);
    (page_count.max(0) as u64).saturating_mul(page_size.max(0) as u64)
}

fn incremental_vacuum(db: &Connection) {
    // SQLite steps this pragma once per freed page.
    if let Ok(mut stmt) = db.prepare("PRAGMA incremental_vacuum") {
        if let Ok(mut rows) = stmt.query([]) {
            while rows.next().ok().flatten().is_some() {}
        }
    }
}

/// Prune `session-trace.db` by age then by size, oldest first (`session-trace-cleanup.ts`).
/// Returns `None` without creating the database when `session-trace.db` does not exist yet.
pub(crate) fn cleanup_at(
    home: &FsPath,
    retention_days: f64,
    max_size_mb: f64,
    now_epoch_ms: i64,
) -> Option<TraceCleanupResult> {
    if !home.join("session-trace.db").exists() {
        return None;
    }
    let db = open(home).ok()?;
    let size_before = trace_db_size_bytes(&db);
    let days = (retention_days.floor() as i64).max(1);
    let cutoff = now_epoch_ms.saturating_sub(days.saturating_mul(86_400_000));
    let deleted_by_age = db
        .execute("DELETE FROM session_events WHERE ts < ?1", [cutoff])
        .unwrap_or(0);
    incremental_vacuum(&db);

    let max_bytes = ((max_size_mb.max(1.0)) as u64).saturating_mul(1024 * 1024);
    let mut deleted_by_size = 0usize;
    for _ in 0..40 {
        let current_bytes = trace_db_size_bytes(&db);
        if current_bytes <= max_bytes {
            break;
        }
        let row_count: i64 = db
            .query_row("SELECT COUNT(*) FROM session_events", [], |r| r.get(0))
            .unwrap_or(0);
        if row_count <= 0 {
            break;
        }
        let avg = ((current_bytes as f64) / (row_count as f64)).max(1.0);
        let needed = (((current_bytes - max_bytes) as f64) / avg).ceil() as i64 + 1;
        let batch = needed.clamp(1, 2_000.min(row_count));
        let removed = db
            .execute(
                "DELETE FROM session_events WHERE rowid IN (SELECT rowid FROM session_events ORDER BY ts ASC LIMIT ?1)",
                [batch],
            )
            .unwrap_or(0);
        if removed == 0 {
            break;
        }
        deleted_by_size = deleted_by_size.saturating_add(removed);
        incremental_vacuum(&db);
    }
    let _ = db.execute(
        "DELETE FROM trace_aliases WHERE NOT EXISTS (SELECT 1 FROM session_events e WHERE e.trace_id = trace_aliases.trace_id)",
        [],
    );
    let freed_bytes = size_before.saturating_sub(trace_db_size_bytes(&db));
    Some(TraceCleanupResult {
        deleted_by_age,
        deleted_by_size,
        freed_bytes,
    })
}

async fn run_cleanup_once(s: &Server) {
    if !s.home.join("session-trace.db").exists() {
        return;
    }
    let limits = crate::api::db(s.clone(), |c| {
        let stored = crate::basic::settings_store::get(c, "session_trace")?;
        let days = stored
            .as_ref()
            .and_then(|v| v["retention_days"].as_f64())
            .unwrap_or(30.0);
        let mb = stored
            .as_ref()
            .and_then(|v| v["max_size_mb"].as_f64())
            .unwrap_or(500.0);
        Ok((days, mb))
    })
    .await;
    let (days, mb) = match limits {
        Ok(pair) => pair,
        Err(e) => {
            log_warn!("session-trace", "cleanup failed reading settings: {}", e.1);
            return;
        }
    };
    let home = s.home.clone();
    if let Ok(Some(res)) =
        tokio::task::spawn_blocking(move || cleanup_at(&home, days, mb, now_ms())).await
    {
        let removed = res.deleted_by_age + res.deleted_by_size;
        if removed > 0 {
            let freed_mb = res.freed_bytes as f64 / (1024.0 * 1024.0);
            log_info!("session-trace", "pruned {removed} rows ({freed_mb:.1} MB freed)");
        }
    }
}

/// Startup + 24-hour periodic retention prune (`src/server/index.ts:1138-1155`).
pub(crate) async fn schedule_cleanup(s: Server) {
    let interval_ms = std::env::var("PPM_SESSION_TRACE_CLEANUP_INTERVAL_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(86_400_000)
        .max(50);
    loop {
        run_cleanup_once(&s).await;
        tokio::time::sleep(Duration::from_millis(interval_ms)).await;
    }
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
    turn_id: Option<String>,
    ts: i64,
    source: &'static str,
    origin: String,
    provider_id: Option<String>,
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
            Row {
                trace_id: format!("browser:{}", batch.device_id),
                turn_id: None,
                ts,
                source: "browser",
                origin: "browser".into(),
                provider_id: None,
                ref_id: entry.ref_id.clone(),
                kind: entry.kind.clone(),
                payload_json: Value::Object(object).to_string(),
            }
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

fn append<'a>(home: &FsPath, rows: impl IntoIterator<Item = &'a Row>) -> rusqlite::Result<()> {
    let mut db = open(home)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    {
        // One statement, so the MAX and the insert cannot be split by another writer.
        let mut insert = tx.prepare(
            "INSERT INTO session_events (trace_id, seq, turn_id, ts, source, origin, provider_id, ref_id, type, payload_json)
             SELECT ?1, COALESCE(MAX(seq), 0) + 1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9 FROM session_events WHERE trace_id = ?1",
        )?;
        for r in rows {
            insert.execute(params![r.trace_id, r.turn_id, r.ts, r.source, r.origin, r.provider_id, r.ref_id, r.kind, r.payload_json])?;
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

/// A stored payload as `JSON.parse` reads it (`toEvent`). JSON that serde cannot hold in a `Value` but JavaScript reads
/// (an oversized row's head cut inside a surrogate pair ends in a lone `\udXXX`) goes out as stored, which is what the
/// reference's parse and stringify give back; text that is not JSON at all goes out as a string.
#[derive(serde::Serialize)]
#[serde(untagged)]
enum Payload {
    Parsed(Value),
    Stored(Box<serde_json::value::RawValue>),
}

impl Payload {
    fn read(stored: String) -> Self {
        match serde_json::from_str(&stored) {
            Ok(value) => Payload::Parsed(value),
            Err(_) => match serde_json::value::RawValue::from_string(stored.clone()) {
                Ok(raw) => Payload::Stored(raw),
                Err(_) => Payload::Parsed(Value::String(stored)),
            },
        }
    }
}

/// One timeline row, its fields in the reference's order.
#[derive(serde::Serialize)]
struct Event {
    #[serde(rename = "traceId")]
    trace_id: String,
    seq: i64,
    #[serde(rename = "turnId")]
    turn_id: Option<String>,
    ts: i64,
    source: String,
    origin: String,
    #[serde(rename = "providerId")]
    provider_id: Option<String>,
    #[serde(rename = "refId")]
    ref_id: Option<String>,
    #[serde(rename = "type")]
    kind: String,
    payload: Payload,
}

fn event(r: &rusqlite::Row) -> rusqlite::Result<Event> {
    Ok(Event {
        trace_id: r.get("trace_id")?,
        seq: r.get("seq")?,
        turn_id: r.get("turn_id")?,
        ts: r.get("ts")?,
        source: r.get("source")?,
        origin: r.get("origin")?,
        provider_id: r.get("provider_id")?,
        ref_id: r.get("ref_id")?,
        kind: r.get("type")?,
        payload: Payload::read(r.get("payload_json")?),
    })
}

/// Recover the top-level turn outcome for a watch whose listener missed the live event.
/// A long session keeps its newest "AI-approved" marks; an older one simply shows no mark.
const MAX_AI_APPROVED_MARKS: i64 = 500;

/// `readAiApprovedMarks`: the calls Smart's judge let run, by the tool call each belongs to, with the
/// judge's reason, oldest first. Nothing else keeps them (the provider's transcript has no record of
/// how a call was approved), so a reload or another device gets them from here, in the greeting.
///
/// Read only, without the schema step and with a short busy wait: a greeting never waits on a trace
/// file another process holds (a missing or locked file shows no marks).
pub(crate) fn ai_approved_marks(home: &FsPath, session: &str) -> rusqlite::Result<Vec<Value>> {
    use rusqlite::types::Value as Sql;
    let path = home.join("session-trace.db");
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    db.busy_timeout(Duration::from_millis(100))?;
    let mut stmt = db.prepare(
        "SELECT json_extract(payload_json,'$.toolUseId'),json_extract(payload_json,'$.tool'),
                json_extract(payload_json,'$.reason'),json_extract(payload_json,'$.requestId')
         FROM session_events
         WHERE trace_id=coalesce((SELECT trace_id FROM trace_aliases WHERE alias_id=?1),?1) AND type='ai_approved'
         ORDER BY seq DESC LIMIT ?2",
    )?;
    let rows: Vec<[Sql; 4]> = stmt
        .query_map(rusqlite::params![session, MAX_AI_APPROVED_MARKS], |r| Ok([r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?]))?
        .collect::<Result<_, _>>()?;
    let text = |v: &Sql| match v {
        Sql::Text(t) => Some(t.clone()),
        _ => None,
    };
    let mut marks = Vec::new();
    for [tool_use_id, tool, reason, request_id] in rows.iter().rev() {
        let (Some(tool_use_id), Some(tool)) = (text(tool_use_id).filter(|t| !t.is_empty()), text(tool)) else {
            continue;
        };
        marks.push(json!({
            "toolUseId": tool_use_id,
            "tool": tool,
            "reason": text(reason).unwrap_or_default(),
            "requestId": text(request_id).unwrap_or_else(|| tool_use_id.clone()),
        }));
    }
    Ok(marks)
}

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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TurnStop {
    pub message: String,
    pub subtype: Option<String>,
    pub at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TurnEnd {
    pub session_id: String,
    pub trace_id: String,
    pub provider_id: Option<String>,
    pub ended_at: i64,
    pub stop: Option<TurnStop>,
}

pub(crate) const MAX_TURN_ENDS: usize = 500;

/// Exact Rust twin of TS `turn-stop-reader.ts::lastTurnStop` over rows ordered newest-first.
pub(crate) fn last_turn_stop(rows: &[(String, i64, Option<String>, Option<String>)]) -> Option<TurnStop> {
    let mut end: Option<(&str, i64, Option<&str>)> = None;
    let mut stop: Option<TurnStop> = None;
    for (kind, ts, message, subtype) in rows {
        if end.is_none() {
            if kind == "turn_aborted" {
                continue;
            }
            if !matches!(kind.as_str(), "done" | "run_failed" | "error") {
                return None;
            }
            end = Some((kind.as_str(), *ts, subtype.as_deref()));
            if kind != "done" {
                let msg = message
                    .as_deref()
                    .filter(|m| !m.is_empty())
                    .unwrap_or("The turn ended with an error.")
                    .to_owned();
                stop = Some(TurnStop { message: msg, subtype: None, at: *ts });
            }
            continue;
        }
        if kind == "turn_aborted" {
            return None;
        }
        if kind == "user_message" || kind == "done" {
            break;
        }
        if stop.is_some() {
            continue;
        }
        if kind != "error" {
            return None;
        }
        let (_, end_ts, end_sub) = end.unwrap();
        let msg = message
            .as_deref()
            .filter(|m| !m.is_empty())
            .unwrap_or("The turn ended with an error.")
            .to_owned();
        stop = Some(TurnStop {
            message: msg,
            subtype: end_sub.filter(|s| !s.is_empty()).map(str::to_owned),
            at: end_ts,
        });
    }
    stop
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TurnStopRow {
    pub kind: String,
    pub ts: i64,
    pub message: Option<String>,
    pub subtype: Option<String>,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TraceTurnOutcome {
    Done { at: i64 },
    Cancelled { at: i64 },
    Error { at: i64, message: String, subtype: Option<String> },
    MaxTurns { at: i64, message: String, subtype: Option<String> },
    Unfinished { at: i64 },
}

impl TraceTurnOutcome {
    pub(crate) fn at(&self) -> i64 {
        match self {
            Self::Done { at }
            | Self::Cancelled { at }
            | Self::Error { at, .. }
            | Self::MaxTurns { at, .. }
            | Self::Unfinished { at } => *at,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub(crate) struct TraceTurnStatus {
    pub last: Option<TraceTurnOutcome>,
    pub last_answer_at: Option<i64>,
    pub last_user_message_at: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RecentTrace {
    pub trace_id: String,
    pub updated_at: i64,
    pub provider_id: Option<String>,
}

const USER_CANCEL_REASON: &str = "ws_cancel";

/// Exact Rust twin of TS `turn-stop-reader.ts::lastTurnOutcome` over newest-first `TurnStopRow`s.
pub(crate) fn last_turn_outcome(rows: &[TurnStopRow]) -> Option<TraceTurnOutcome> {
    if rows.is_empty() {
        return None;
    }
    let boundary = rows.iter().position(|r| r.kind == "user_message");
    let turn = match boundary {
        Some(idx) => &rows[..idx],
        None => rows,
    };
    if let Some(cancel_at) = turn
        .iter()
        .position(|r| r.kind == "turn_aborted" && r.reason.as_deref() == Some(USER_CANCEL_REASON))
    {
        let quiet_since = turn[..cancel_at]
            .iter()
            .all(|r| matches!(r.kind.as_str(), "done" | "error" | "run_failed" | "turn_aborted"));
        let finished_before = turn[cancel_at + 1..].iter().any(|r| r.kind == "done");
        if quiet_since && !finished_before {
            return Some(TraceTurnOutcome::Cancelled { at: turn[cancel_at].ts });
        }
    }
    let tuples: Vec<(String, i64, Option<String>, Option<String>)> = rows
        .iter()
        .map(|r| (r.kind.clone(), r.ts, r.message.clone(), r.subtype.clone()))
        .collect();
    if let Some(stop) = last_turn_stop(&tuples) {
        return Some(if stop.subtype.as_deref() == Some("error_max_turns") {
            TraceTurnOutcome::MaxTurns {
                at: stop.at,
                message: stop.message,
                subtype: stop.subtype,
            }
        } else {
            TraceTurnOutcome::Error {
                at: stop.at,
                message: stop.message,
                subtype: stop.subtype,
            }
        });
    }
    let newest = rows.iter().find(|r| r.kind != "turn_aborted");
    if let Some(row) = newest {
        if row.kind == "done" {
            return Some(TraceTurnOutcome::Done { at: row.ts });
        }
        return Some(TraceTurnOutcome::Unfinished { at: row.ts });
    }
    Some(TraceTurnOutcome::Unfinished { at: rows[0].ts })
}

/// Every non-browser trace with an event newer than `since_ms` (`chat-session-status-sources.ts::recentTraces`).
pub(crate) fn recent_traces(db: &Connection, since_ms: i64) -> rusqlite::Result<Vec<RecentTrace>> {
    let mut stmt = db.prepare(
        "SELECT trace_id, MAX(ts) AS updated_at, MAX(provider_id) AS provider_id
           FROM session_events
          WHERE ts > ?1 AND source != 'browser'
          GROUP BY trace_id",
    )?;
    let rows = stmt
        .query_map([since_ms], |r| {
            Ok(RecentTrace {
                trace_id: r.get(0)?,
                updated_at: r.get(1)?,
                provider_id: r.get(2)?,
            })
        })?
        .collect();
    rows
}

/// Exact Rust twin of TS `turn-stop-reader.ts::readTurnStatusForTrace`.
pub(crate) fn read_turn_status_for_trace(db: &Connection, trace_id: &str) -> rusqlite::Result<TraceTurnStatus> {
    use rusqlite::OptionalExtension;
    let mut stmt = db.prepare(
        "SELECT type, ts,
                CASE WHEN type IN ('error', 'run_failed') THEN json_extract(payload_json, '$.message') END AS message,
                CASE WHEN type = 'done' THEN json_extract(payload_json, '$.resultSubtype') END AS subtype,
                CASE WHEN type = 'turn_aborted' THEN json_extract(payload_json, '$.reason') END AS reason
           FROM session_events
          WHERE trace_id = ?1
            AND type IN ('user_message', 'done', 'run_failed', 'turn_aborted', 'error', 'text', 'thinking', 'tool_use')
            AND json_extract(payload_json, '$.parentToolUseId') IS NULL
          ORDER BY seq DESC
          LIMIT 64",
    )?;
    let rows: Vec<TurnStopRow> = stmt
        .query_map([trace_id], |r| {
            Ok(TurnStopRow {
                kind: r.get(0)?,
                ts: r.get(1)?,
                message: r.get(2)?,
                subtype: r.get(3)?,
                reason: r.get(4)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let newest_of = |kind: &str| -> rusqlite::Result<Option<i64>> {
        db.query_row(
            "SELECT ts FROM session_events
              WHERE trace_id = ?1 AND type = ?2 AND json_extract(payload_json, '$.parentToolUseId') IS NULL
              ORDER BY seq DESC
              LIMIT 1",
            params![trace_id, kind],
            |r| r.get(0),
        )
        .optional()
    };
    Ok(TraceTurnStatus {
        last: last_turn_outcome(&rows),
        last_answer_at: newest_of("done")?,
        last_user_message_at: newest_of("user_message")?,
    })
}

/// How a chat's newest turn failed, as its trace says (ppm/232): the words of the `run_failed` or `error` that ended it.
pub(crate) struct TraceLastError {
    pub message: String,
    /// When it was written, ms since the epoch.
    pub at: i64,
}

/// The failure that ended the newest turn of the chat under any of `trace_ids`, `None` when that turn ended well, was
/// cancelled or has not ended. Reads back from the newest end to the user message that opened the turn: a `done` that
/// is no error ends the search, and one that is an error (`error_*`) hands over to the `error` before it.
pub(crate) fn last_error_for_traces(db: &Connection, trace_ids: &[&str]) -> rusqlite::Result<Option<TraceLastError>> {
    const TOP: &str = "json_extract(payload_json, '$.parentToolUseId') IS NULL";
    let mut best: Option<TraceLastError> = None;
    let mut seen = Vec::new();
    for &trace_id in trace_ids {
        if trace_id.is_empty() || seen.contains(&trace_id) {
            continue;
        }
        seen.push(trace_id);
        let mut stmt = db.prepare(&format!(
            "SELECT type, ts, json_extract(payload_json, '$.message'), json_extract(payload_json, '$.resultSubtype')
               FROM session_events
              WHERE trace_id = ?1 AND type IN ('user_message', 'done', 'error', 'run_failed', 'turn_aborted') AND {TOP}
              ORDER BY seq DESC LIMIT 12"
        ))?;
        let rows = stmt.query_map([trace_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, Option<String>>(3)?))
        })?;
        for row in rows {
            let (kind, ts, message, subtype) = row?;
            match kind.as_str() {
                "user_message" | "turn_aborted" => break,
                "done" if !subtype.as_deref().is_some_and(|t| t.starts_with("error")) => break,
                "done" => {}
                _ => {
                    if let Some(message) = message.filter(|m| !m.trim().is_empty()) {
                        if best.as_ref().is_none_or(|b| ts > b.at) {
                            best = Some(TraceLastError { message, at: ts });
                        }
                    }
                    break;
                }
            }
        }
    }
    Ok(best)
}

/// What `session_status` shows of a chat this process holds no handle for (after a restart, or one nobody opened):
/// the text of the newest top-level turn that wrote any, in order, and when its newest turn ended. Read from the
/// trace, never from the transcript, so a chat whose transcript is hundreds of MB costs a few indexed rows.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct TraceLastAnswer {
    pub chunks: Vec<String>,
    pub ended_at: Option<i64>,
}

/// The text rows kept per answer: enough for the 300-unit preview however the deltas were coalesced.
const LAST_ANSWER_MAX_CHUNKS: usize = 64;

const LAST_ANSWER_MAX_BYTES: usize = 4096;

pub(crate) fn last_answer_for_traces(db: &Connection, trace_ids: &[&str]) -> rusqlite::Result<TraceLastAnswer> {
    use rusqlite::OptionalExtension;
    const TOP: &str = "json_extract(payload_json, '$.parentToolUseId') IS NULL";
    const ENDS: &str = "type IN ('done', 'error', 'run_failed', 'turn_aborted')";
    let mut best = TraceLastAnswer::default();
    let mut best_text_ts = i64::MIN;
    let mut seen = Vec::new();
    for &trace_id in trace_ids {
        if trace_id.is_empty() || seen.contains(&trace_id) {
            continue;
        }
        seen.push(trace_id);
        // The same end the chat list dates a chat by, so the two never disagree.
        let ended = turn_ends_of(db, &[trace_id])?.remove(trace_id);
        if ended > best.ended_at {
            best.ended_at = ended;
        }
        let newest_text: Option<(i64, i64)> = db
            .query_row(
                &format!("SELECT seq, ts FROM session_events WHERE trace_id = ?1 AND type = 'text' AND {TOP} ORDER BY seq DESC LIMIT 1"),
                [trace_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((text_seq, text_ts)) = newest_text else { continue };
        if text_ts <= best_text_ts {
            continue;
        }
        let start: i64 = db.query_row(
            &format!("SELECT coalesce(max(seq), -1) FROM session_events WHERE trace_id = ?1 AND {ENDS} AND {TOP} AND seq < ?2"),
            params![trace_id, text_seq],
            |r| r.get(0),
        )?;
        let mut stmt = db.prepare(&format!(
            "SELECT coalesce(json_extract(payload_json, '$.content'), json_extract(payload_json, '$.head'))
               FROM session_events
              WHERE trace_id = ?1 AND type = 'text' AND {TOP} AND seq > ?2 AND seq <= ?3
              ORDER BY seq
              LIMIT {LAST_ANSWER_MAX_CHUNKS}"
        ))?;
        let mut chunks = Vec::new();
        let mut bytes = 0;
        for chunk in stmt.query_map(params![trace_id, start, text_seq], |r| r.get::<_, Option<String>>(0))? {
            let Some(chunk) = chunk? else { continue };
            bytes += chunk.len();
            chunks.push(chunk);
            if bytes >= LAST_ANSWER_MAX_BYTES {
                break;
            }
        }
        best_text_ts = text_ts;
        best.chunks = chunks;
    }
    Ok(best)
}

/// A trace time in ms as both the chat list and `session_status` write it (`2026-12-15T06:54:35.770Z`).
pub(crate) fn iso_ms(ms: i64) -> Option<String> {
    chrono::DateTime::from_timestamp_millis(ms).map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
}

/// When each of `trace_ids`' newest top-level turn ended (done, error, failed run, or the user's Stop), for the chat
/// list and `session_status` alike: one statement, each id one backward walk of the `(trace_id, seq)` key from its
/// newest row. Ids with no ended turn are absent. Only the user's Stop (`ws_cancel`) counts among `turn_aborted`s, as
/// in `last_turn_outcome`: the warm CLI's idle close is no turn's end, and a turn cut by a restart never ended.
pub(crate) fn turn_ends_of(db: &Connection, trace_ids: &[&str]) -> rusqlite::Result<HashMap<String, i64>> {
    let ids = serde_json::to_string(trace_ids).unwrap_or_else(|_| "[]".into());
    let mut stmt = db.prepare(
        "SELECT j.value,
                (SELECT ts FROM session_events e
                  WHERE e.trace_id = j.value
                    AND (e.type IN ('done', 'error', 'run_failed')
                         OR (e.type = 'turn_aborted' AND json_extract(e.payload_json, '$.reason') = 'ws_cancel'))
                    AND json_extract(e.payload_json, '$.parentToolUseId') IS NULL
                  ORDER BY e.seq DESC
                  LIMIT 1)
           FROM json_each(?1) j",
    )?;
    let rows = stmt.query_map([ids], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?)))?;
    let mut out = HashMap::new();
    for row in rows {
        if let (id, Some(ts)) = row? {
            out.insert(id, ts);
        }
    }
    Ok(out)
}

/// Every chat whose turn ended at or after `since_ms`, newest first (`turn-ends-query.ts::turnEndsSince`).
pub(crate) fn turn_ends_since(
    home: &FsPath,
    main_db: &Connection,
    since_ms: i64,
    limit: usize,
) -> rusqlite::Result<Vec<TurnEnd>> {
    use rusqlite::OptionalExtension;
    let db = open(home)?;
    let clamped = limit.clamp(1, MAX_TURN_ENDS) as i64;
    let mut stmt = db.prepare(
        "SELECT trace_id, MAX(ts) AS ended_at, provider_id
           FROM session_events
          WHERE ts >= ?1
            AND type IN ('done', 'run_failed', 'error')
            AND json_extract(payload_json, '$.parentToolUseId') IS NULL
          GROUP BY trace_id
          ORDER BY ended_at DESC
          LIMIT ?2",
    )?;
    let heads: Vec<(String, i64, Option<String>)> = stmt
        .query_map(params![since_ms, clamped], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut last_stmt = db.prepare(
        "SELECT type, ts,
                CASE WHEN type IN ('error', 'run_failed') THEN json_extract(payload_json, '$.message') END AS message,
                CASE WHEN type = 'done' THEN json_extract(payload_json, '$.resultSubtype') END AS subtype
           FROM session_events
          WHERE trace_id = ?1
            AND type IN ('user_message', 'done', 'run_failed', 'turn_aborted', 'error', 'text', 'thinking', 'tool_use')
            AND json_extract(payload_json, '$.parentToolUseId') IS NULL
          ORDER BY seq DESC
          LIMIT 64",
    )?;
    let mut out = Vec::with_capacity(heads.len());
    for (trace_id, ended_at, provider_id) in heads {
        let rows: Vec<(String, i64, Option<String>, Option<String>)> = last_stmt
            .query_map([&trace_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let stop = last_turn_stop(&rows);
        let migrated: Option<String> = main_db
            .query_row(
                "SELECT thread_id FROM codex_sessions WHERE id=?1 AND thread_id IS NOT NULL",
                [&trace_id],
                |r| r.get(0),
            )
            .optional()?;
        let session_id = migrated.unwrap_or_else(|| trace_id.clone());
        out.push(TurnEnd {
            session_id,
            trace_id,
            provider_id,
            ended_at,
            stop,
        });
    }
    Ok(out)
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
fn read_timeline(home: &FsPath, session: &str, limit: i64) -> rusqlite::Result<Vec<Event>> {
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

async fn timeline(State(s): State<Server>, Path(id): Path<String>, Query(query): Query<HashMap<String, String>>) -> Result<Response, Failure> {
    let asked = js_number(query.get("limit").map(String::as_str).unwrap_or(""));
    let limit = if asked.is_nan() || asked == 0.0 { 5_000.0 } else { asked };
    let limit = limit.max(1.0).min(MAX_TIMELINE_ROWS).floor() as i64;
    let home = s.home.clone();
    match tokio::task::spawn_blocking(move || read_timeline(&home, &id, limit)).await {
        // Serialised as typed rows, never through `json!`: a stored payload must reach the wire as stored.
        Ok(Ok(events)) => {
            #[derive(serde::Serialize)]
            struct Data {
                events: Vec<Event>,
            }
            #[derive(serde::Serialize)]
            struct Body {
                ok: bool,
                data: Data,
            }
            Ok(Json(Body { ok: true, data: Data { events } }).into_response())
        }
        Ok(Err(e)) => Err(Failure::from(e)),
        Err(e) => Err(failure(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string())),
    }
}

// ---- the agent half: `trace-recorder.ts`, `trace-writer.ts`, `trace-coalescer.ts`, `trace-payload-trim.ts`

/// A row bigger than this is stored as its head plus its length: a log must not hold one 50 MB event.
const MAX_ROW_CHARS: usize = 1024 * 1024;
const TRUNCATED_HEAD_CHARS: usize = 64 * 1024;
/// Text longer than this (in UTF-16 units, as the reference counts) keeps its first and last 4 KB around a marker.
const TRACE_TEXT_LIMIT: usize = 8192;
const TRIM_KEEP: usize = 4096;
const MAX_TRIM_DEPTH: usize = 8;
const FLUSH_INTERVAL: Duration = Duration::from_millis(250);
const MAX_BUFFERED_ROWS: usize = 2_000;
/// What a text or thinking block keeps of its streamed content, in UTF-16 units. The reference stores a block whole up to
/// `MAX_ROW_CHARS` of JSON and past that only the JSON's first `TRUNCATED_HEAD_CHARS` and its length, so everything it can
/// store lies in the first 1 MiB; the 64 Ki over that leaves room for a vault value that crosses the 1 MiB mark to be
/// scrubbed whole. What streams past it is only counted, as the JSON it would have been.
const BLOCK_KEEP_UNITS: usize = MAX_ROW_CHARS + TRUNCATED_HEAD_CHARS;
/// Renames waiting for the writer, and the renames it remembers. A rename the waiting list has no room for is dropped and
/// counted like a row; the writer's memory is cleared when full and read back from the database as it is needed.
const MAX_PENDING_ALIASES: usize = 10_000;
const MAX_CACHED_ALIASES: usize = 4_096;

/// What the writer may hold, queued or buffered and not yet committed, before a new row is refused. The reference writes
/// synchronously, so a slow disk stalls its event loop instead; here a chat never waits on the disk, and a writer that
/// falls behind loses the rows past this backlog, counted and logged (docs/deviations.md, "Session trace, chat runs").
const MAX_BACKLOG_BYTES: usize = 64 * 1024 * 1024;
const MAX_BACKLOG_JOBS: usize = 20_000;

/// A row's `trace_id` is the id the run started under; the writer files it under that id's root (`resolveTraceId`), so
/// the lookup never runs on the chat's thread.
enum Job {
    Row(std::path::PathBuf, Row),
    Flush,
    /// Commit buffered rows and notify the caller so status readers see just-finished turns immediately.
    Sync(std::sync::mpsc::SyncSender<()>),
    /// Nothing to write: wakes the writer for a rename waiting beside the queue.
    Wake,
}

impl Job {
    /// What the job holds in memory, as the backlog counts it.
    fn size(&self) -> usize {
        match self {
            Job::Row(home, r) => {
                256 + home.as_os_str().len() + r.trace_id.len() + r.origin.len() + r.kind.len() + r.payload_json.len()
                    + r.turn_id.as_ref().map_or(0, String::len)
            }
            Job::Flush | Job::Sync(_) | Job::Wake => 0,
        }
    }
}

type Sink = Box<dyn FnMut(&FsPath, &[&Row]) -> rusqlite::Result<()> + Send>;

/// One thread owns every write, so rows reach SQLite in the order they were recorded and no chat ever waits on the disk.
/// The queue in front of it is bounded twice, by jobs and by bytes; a job that would pass either is dropped.
struct Writer {
    tx: std::sync::mpsc::SyncSender<Job>,
    backlog: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Renames (home, new id, the id it renames), taken before the next job so every row queued after a rename is filed
    /// by it. Kept beside the queue so a full queue cannot lose one.
    aliases: std::sync::Arc<Mutex<std::collections::VecDeque<(std::path::PathBuf, String, String)>>>,
    max_bytes: usize,
    dropped: std::sync::atomic::AtomicU64,
}

impl Writer {
    fn start(sink: Sink, max_bytes: usize, max_jobs: usize) -> Self {
        let (tx, rx) = std::sync::mpsc::sync_channel(max_jobs);
        let backlog = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let held = backlog.clone();
        let aliases: std::sync::Arc<Mutex<std::collections::VecDeque<_>>> = Default::default();
        let renames = aliases.clone();
        std::thread::Builder::new().name("session-trace".into()).spawn(move || write_loop(rx, sink, held, renames)).expect("session trace writer");
        Self { tx, backlog, aliases, max_bytes, dropped: Default::default() }
    }

    /// `recordTraceAlias`: `alias` now names the conversation `trace` belongs to. Never blocks.
    fn alias(&self, home: &FsPath, alias: &str, trace: &str) {
        {
            let mut waiting = self.aliases.lock().unwrap();
            if waiting.len() >= MAX_PENDING_ALIASES {
                drop(waiting);
                self.refuse();
                return;
            }
            waiting.push_back((home.to_path_buf(), alias.to_owned(), trace.to_owned()));
        }
        // A full queue means the writer is busy and takes the rename before its next job anyway.
        let _ = self.tx.try_send(Job::Wake);
    }

    /// Never blocks: a job the backlog has no room for is dropped and counted. Says whether it was taken.
    fn submit(&self, job: Job) -> bool {
        use std::sync::atomic::Ordering::SeqCst;
        let size = job.size();
        let counted = matches!(job, Job::Row(..));
        if self.backlog.fetch_add(size, SeqCst) + size > self.max_bytes {
            self.backlog.fetch_sub(size, SeqCst);
            if counted {
                self.refuse();
            }
            return false;
        }
        if self.tx.try_send(job).is_err() {
            self.backlog.fetch_sub(size, SeqCst);
            if counted {
                self.refuse();
            }
            return false;
        }
        true
    }

    fn refuse(&self) {
        let total = self.dropped.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        warn(&format!("the writer is behind: {total} row(s) dropped so far"));
    }

    #[cfg(test)]
    fn backlog(&self) -> usize {
        self.backlog.load(std::sync::atomic::Ordering::SeqCst)
    }
}

static WRITER: LazyLock<Writer> = LazyLock::new(|| {
    Writer::start(Box::new(|home, rows| append(home, rows.iter().copied())), MAX_BACKLOG_BYTES, MAX_BACKLOG_JOBS)
});

fn submit(job: Job) {
    WRITER.submit(job);
}

/// Wait briefly for the trace writer to commit all currently queued rows (best-effort, bounded timeout).
pub(crate) fn flush_sync() {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    if WRITER.tx.try_send(Job::Sync(tx)).is_ok() {
        let _ = rx.recv_timeout(Duration::from_secs(2));
    }
}

fn warn(message: &str) {
    // One broken disk must not print a line per streamed event.
    static LAST: Mutex<i64> = Mutex::new(0);
    let now = now_ms();
    let mut last = LAST.lock().unwrap();
    if now - *last >= 60_000 {
        *last = now;
        log_warn!("session-trace", "{message}");
    }
}

/// The roots the writer has looked up or stored, keyed by (home, id). Bounded: cleared when full, then read back from
/// `trace_aliases` as rows need them.
#[derive(Default)]
struct Roots(HashMap<(std::path::PathBuf, String), String>);

impl Roots {
    /// `resolveTraceId`: the root a session's rows are filed under, itself or the id it was first traced as.
    fn resolve(&mut self, home: &FsPath, id: &str) -> String {
        use rusqlite::OptionalExtension;
        let key = (home.to_path_buf(), id.to_owned());
        if let Some(root) = self.0.get(&key) {
            return root.clone();
        }
        match open(home).and_then(|db| db.query_row("SELECT trace_id FROM trace_aliases WHERE alias_id = ?", [id], |r| r.get::<_, String>(0)).optional()) {
            Ok(found) => {
                let root = found.unwrap_or_else(|| id.to_owned());
                self.remember(key, root.clone());
                root
            }
            // A file that cannot be read now is asked again for the next row, never remembered as having no rename.
            Err(_) => id.to_owned(),
        }
    }

    fn remember(&mut self, key: (std::path::PathBuf, String), root: String) {
        if self.0.len() >= MAX_CACHED_ALIASES {
            self.0.clear();
        }
        self.0.insert(key, root);
    }

    /// Stores a rename; from here on rows under `alias` are filed under `trace`'s root.
    fn record(&mut self, home: &FsPath, alias: &str, trace: &str) {
        let root = self.resolve(home, trace);
        if alias == root {
            return;
        }
        let stored = open(home).and_then(|db| {
            db.execute("INSERT OR IGNORE INTO trace_aliases (alias_id, trace_id, ts) VALUES (?, ?, ?)", params![alias, root, now_ms()])
        });
        if let Err(e) = stored {
            warn(&format!("alias failed: {e}"));
        }
        // Remembered even when the write failed: this process still files the renamed chat with its root.
        self.remember((home.to_path_buf(), alias.to_owned()), root);
    }
}

fn write_loop(
    rx: std::sync::mpsc::Receiver<Job>,
    mut sink: Sink,
    backlog: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    aliases: std::sync::Arc<Mutex<std::collections::VecDeque<(std::path::PathBuf, String, String)>>>,
) {
    use std::sync::mpsc::RecvTimeoutError;
    let mut roots = Roots::default();
    let renames = |roots: &mut Roots| loop {
        let Some((home, alias, trace)) = aliases.lock().unwrap().pop_front() else { break };
        roots.record(&home, &alias, &trace);
    };
    let mut buffer: Vec<(std::path::PathBuf, Row)> = Vec::new();
    let mut deadline: Option<std::time::Instant> = None;
    let mut commit = |buffer: &mut Vec<(std::path::PathBuf, Row)>| {
        let rows = std::mem::take(buffer);
        let mut start = 0;
        while start < rows.len() {
            let home = rows[start].0.clone();
            let end = rows[start..].iter().position(|(h, _)| *h != home).map_or(rows.len(), |n| start + n);
            let batch: Vec<&Row> = rows[start..end].iter().map(|(_, r)| r).collect();
            // A failed write is dropped with a warning, never raised.
            if let Err(e) = sink(&home, &batch) {
                warn(&format!("dropped {} row(s): {e}", end - start));
            }
            start = end;
        }
        let freed: usize = rows.into_iter().map(|(home, row)| Job::Row(home, row).size()).sum();
        backlog.fetch_sub(freed, std::sync::atomic::Ordering::SeqCst);
    };
    loop {
        let job = match deadline {
            None => match rx.recv() {
                Ok(job) => job,
                Err(_) => break,
            },
            Some(at) => match rx.recv_timeout(at.saturating_duration_since(std::time::Instant::now())) {
                Ok(job) => job,
                Err(RecvTimeoutError::Timeout) => {
                    renames(&mut roots);
                    commit(&mut buffer);
                    deadline = None;
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => break,
            },
        };
        renames(&mut roots);
        match job {
            Job::Row(home, mut row) => {
                row.trace_id = roots.resolve(&home, &row.trace_id);
                buffer.push((home, row));
                if buffer.len() >= MAX_BUFFERED_ROWS {
                    commit(&mut buffer);
                    deadline = None;
                } else if deadline.is_none() {
                    deadline = Some(std::time::Instant::now() + FLUSH_INTERVAL);
                }
            }
            Job::Wake => {}
            Job::Flush => {
                commit(&mut buffer);
                deadline = None;
            }
            Job::Sync(done) => {
                commit(&mut buffer);
                deadline = None;
                let _ = done.send(());
            }
        }
    }
    renames(&mut roots);
    commit(&mut buffer);
}

fn is_low_surrogate(unit: u16) -> bool {
    (0xdc00..=0xdfff).contains(&unit)
}

/// `trimTraceText`: the text itself when short enough, else its head and tail around a marker with the original length.
fn trim_text(text: &str) -> Option<String> {
    let units: Vec<u16> = text.encode_utf16().collect();
    if units.len() <= TRACE_TEXT_LIMIT {
        return None;
    }
    // Never between the two halves of a surrogate pair: the head gives up one unit there, the tail takes one more.
    let head_end = if is_low_surrogate(units[TRIM_KEEP]) { TRIM_KEEP - 1 } else { TRIM_KEEP };
    let tail_start = units.len() - TRIM_KEEP - usize::from(is_low_surrogate(units[units.len() - TRIM_KEEP]));
    Some(format!(
        "{}\n…[trimmed {} of {} chars]…\n{}",
        String::from_utf16_lossy(&units[..head_end]),
        tail_start - head_end,
        units.len(),
        String::from_utf16_lossy(&units[tail_start..])
    ))
}

fn trim_input(value: &Value, path: &str, lengths: &mut Map<String, Value>, depth: usize) -> Option<Value> {
    let child = |key: &str| if path.is_empty() { key.to_owned() } else { format!("{path}.{key}") };
    match value {
        Value::String(text) => {
            let trimmed = trim_text(text)?;
            lengths.insert(if path.is_empty() { "input".into() } else { path.to_owned() }, json!(text.encode_utf16().count()));
            Some(Value::String(trimmed))
        }
        _ if depth >= MAX_TRIM_DEPTH => None,
        Value::Array(items) => {
            let mut changed = false;
            let out = items
                .iter()
                .enumerate()
                .map(|(i, item)| trim_input(item, &child(&i.to_string()), lengths, depth + 1).inspect(|_| changed = true).unwrap_or_else(|| item.clone()))
                .collect();
            changed.then_some(Value::Array(out))
        }
        Value::Object(map) => {
            let mut changed = false;
            let out = map
                .iter()
                .map(|(k, item)| (k.clone(), trim_input(item, &child(k), lengths, depth + 1).inspect(|_| changed = true).unwrap_or_else(|| item.clone())))
                .collect();
            changed.then_some(Value::Object(out))
        }
        _ => None,
    }
}

/// `trimTracePayload`: long tool output and long strings in a tool call's input are cut; an error result is kept whole.
fn trim_payload(mut payload: Value) -> Value {
    match payload["type"].as_str() {
        Some("tool_result") if payload["isError"] != true => {
            if let Some(output) = payload["output"].as_str() {
                if let Some(trimmed) = trim_text(output) {
                    let length = output.encode_utf16().count();
                    payload["output"] = json!(trimmed);
                    payload["outputLength"] = json!(length);
                    payload["trimmed"] = json!(true);
                }
            }
        }
        Some("tool_use") => {
            let mut lengths = Map::new();
            if let Some(input) = trim_input(&payload["input"], "", &mut lengths, 0) {
                payload["input"] = input;
                payload["inputLengths"] = Value::Object(lengths);
                payload["trimmed"] = json!(true);
            }
        }
        _ => {}
    }
    payload
}

/// Trimmed and run through the vault's filter first (`vault-trace-filter.ts`, shared with the other trace doors): a locked
/// `vault_read` keeps only the item names, a `vault_propose` never its value, and any value held for the chat, wherever it
/// sits in the row, is stored as `[vault:<name>]`. Only then does the row leave for the writer.
///
/// `spilled` is the JSON length of block content streamed past `BLOCK_KEEP_UNITS` and not kept: such a row is always
/// over the limit, and its length is what the whole block's would have been.
fn serialise(payload: Value, session: &str, scrubber: &crate::vault::scrubber::TurnSecretScrubber, vault_names: &dyn Fn() -> Vec<String>, spilled: usize) -> String {
    let kind = payload["type"].clone();
    // The item names are read only for a result that can be a locked read.
    let names = if payload["type"] == "tool_result" && payload["output"].as_str().is_some_and(|o| o.contains("Vault items (")) { vault_names() } else { Vec::new() };
    let filtered = crate::vault::scrubber::filter_vault_trace_record(Some(session), &payload, scrubber, &names);
    let text = trim_payload(filtered).to_string();
    let chars = text.encode_utf16().count() + spilled;
    if chars <= MAX_ROW_CHARS && spilled == 0 {
        return text;
    }
    truncated_row(&kind, chars, &text)
}

/// The reference's oversized row: `json.slice(0, TRUNCATED_HEAD_CHARS)` counts UTF-16 units, and a cut through a
/// surrogate pair keeps its first half, which `JSON.stringify` writes as `\udXXX`; written here the same way.
fn truncated_row(kind: &Value, chars: usize, text: &str) -> String {
    let units: Vec<u16> = text.encode_utf16().take(TRUNCATED_HEAD_CHARS).collect();
    let lone = units.last().copied().filter(|u| (0xd800..=0xdbff).contains(u));
    let head = String::from_utf16_lossy(&units[..units.len() - usize::from(lone.is_some())]);
    let mut out = json!({"type": kind, "truncated": true, "originalChars": chars, "head": head}).to_string();
    if let Some(unit) = lone {
        // `head` is the last field: its closing quote and the brace end the row.
        out.insert_str(out.len() - 2, &format!("\\u{unit:04x}"));
    }
    out
}

/// What one character of a JSON string costs once escaped, in UTF-16 units (`JSON.stringify`, as serde writes it too).
fn json_units(c: char) -> usize {
    match c {
        '"' | '\\' | '\u{08}' | '\u{0c}' | '\n' | '\r' | '\t' => 2,
        c if (c as u32) < 0x20 => 6,
        c => c.len_utf16(),
    }
}

/// `userMessagePayload`: what was sent, images described by size and hash, never copied.
fn user_message_payload(msg: &Value) -> Value {
    use base64::Engine;
    use sha2::Digest;
    let mut payload = json!({"type": "user_message", "text": msg["content"].as_str().unwrap_or("")});
    let images: Vec<Value> = msg["images"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|img| {
            let bytes = base64::engine::general_purpose::STANDARD.decode(img["data"].as_str().unwrap_or("")).unwrap_or_default();
            json!({"mediaType": img["mediaType"], "bytes": bytes.len(), "sha256": format!("{:x}", sha2::Sha256::digest(&bytes))})
        })
        .collect();
    if !images.is_empty() {
        payload["images"] = json!(images);
    }
    if msg["imagePaths"].as_array().is_some_and(|p| !p.is_empty()) {
        payload["imagePaths"] = msg["imagePaths"].clone();
    }
    if msg["mediaPaths"].as_array().is_some_and(|p| !p.is_empty()) {
        payload["mediaPaths"] = msg["mediaPaths"].clone();
    }
    for key in ["permissionMode", "model", "effort"] {
        if msg[key].as_str().is_some_and(|v| !v.is_empty()) {
            payload[key] = msg[key].clone();
        }
    }
    for key in ["thinkingBudget", "maxTurns"] {
        if !msg[key].is_null() {
            payload[key] = msg[key].clone();
        }
    }
    if msg["priority"].as_str().is_some_and(|v| !v.is_empty()) {
        payload["priority"] = msg["priority"].clone();
    }
    payload
}

/// Text or thinking deltas of one author, folded into one row (`TraceCoalescer`). Holds at most `BLOCK_KEEP_UNITS` of
/// content however long the answer streams; the rest is counted.
struct Block {
    kind: String,
    parent: Option<String>,
    content: String,
    /// `content`'s length in UTF-16 units.
    units: usize,
    /// Content has passed the keep: nothing more is appended, only counted into `spilled`.
    full: bool,
    spilled: usize,
    ts: i64,
    signals: Map<String, Value>,
}

impl Block {
    fn new(kind: String, parent: Option<String>, ts: i64) -> Self {
        Block { kind, parent, content: String::new(), units: 0, full: false, spilled: 0, ts, signals: Map::new() }
    }

    fn push(&mut self, delta: &str) {
        if !self.full {
            let n = delta.encode_utf16().count();
            if self.units + n <= BLOCK_KEEP_UNITS {
                self.content.push_str(delta);
                self.units += n;
                return;
            }
        }
        for c in delta.chars() {
            if !self.full && self.units + c.len_utf16() <= BLOCK_KEEP_UNITS {
                self.content.push(c);
                self.units += c.len_utf16();
            } else {
                self.full = true;
                self.spilled += json_units(c);
            }
        }
    }
}

struct ActiveRun {
    home: std::path::PathBuf,
    ids: std::collections::HashSet<String>,
    active: bool,
}

static NEXT_RUN_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
static ACTIVE_RUNS: LazyLock<Mutex<HashMap<u64, ActiveRun>>> = LazyLock::new(Mutex::default);

/// Whether this process currently has an active traced turn for `id` (`trace-recorder.ts::isTurnRunning`).
pub(crate) fn is_turn_running(home: &FsPath, id: &str) -> bool {
    let runs = ACTIVE_RUNS.lock().unwrap();
    runs.values()
        .any(|r| r.active && r.home == home && r.ids.contains(id))
}

struct Run {
    run_id: u64,
    trace_id: String,
    origin: String,
    /// The turn the next provider event belongs to; `None` between turns.
    turn: Option<String>,
    /// The turn id most recently recorded by `user_message` (including a queued follow-up),
    /// so `context_added` attaches to the exact user message it rode on.
    last_user_turn: Option<String>,
    /// Follow-ups sent while a turn ran, each waiting for the one before it to end.
    pending: std::collections::VecDeque<String>,
    open: Option<Block>,
    /// The provider has sent something in this run, and has said `done` at least once.
    heard: bool,
    answered: bool,
    /// The running turn's scorecard (ppm/154), and the origin each queued follow-up came through.
    tally: Option<crate::learn::scorecard::Tally>,
    origins: HashMap<String, String>,
}

impl Run {
    fn sync_active(&self) {
        let is_active = self.turn.is_some() || !self.pending.is_empty();
        if let Some(entry) = ACTIVE_RUNS.lock().unwrap().get_mut(&self.run_id) {
            entry.active = is_active;
        }
    }

    fn add_active_id(&self, id: &str) {
        if let Some(entry) = ACTIVE_RUNS.lock().unwrap().get_mut(&self.run_id) {
            entry.ids.insert(id.to_owned());
        }
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        ACTIVE_RUNS.lock().unwrap().remove(&self.run_id);
    }
}

/// One chat's trace: the run its provider stream is (possibly many turns long), the turn now running, and the rows
/// written for both. Like the reference's `TraceRun`, it only observes: nothing here can fail or change a chat.
pub(crate) struct Recorder {
    home: std::path::PathBuf,
    session: String,
    provider: &'static str,
    scrubber: crate::vault::scrubber::TurnSecretScrubber,
    vault_names: Box<dyn Fn() -> Vec<String> + Send + Sync>,
    run: Option<Run>,
    /// Where finished turns are graded (the chat sets it; ppm/154). None: nothing is scored.
    scores: Option<crate::learn::scorecard::ScoreSink>,
    /// The last finished turn and when it ended, for a correction in the person's next message.
    last_done: Option<(String, i64)>,
}

impl Recorder {
    pub(crate) fn new(
        home: std::path::PathBuf,
        session: String,
        provider: &'static str,
        scrubber: crate::vault::scrubber::TurnSecretScrubber,
        vault_names: Box<dyn Fn() -> Vec<String> + Send + Sync>,
    ) -> Self {
        Self { home, session, provider, scrubber, vault_names, run: None, scores: None, last_done: None }
    }

    /// Finished turns go to `sink` from here on (ppm/154's scorecard).
    pub(crate) fn set_scores(&mut self, sink: crate::learn::scorecard::ScoreSink) {
        self.scores = Some(sink);
    }

    /// An approval this turn asked for was a hard limit.
    pub(crate) fn note_hard_limit(&mut self) {
        if let Some(t) = self.run.as_mut().and_then(|r| r.tally.as_mut()) {
            t.hard_limits += 1;
        }
    }

    /// Hands the running turn's tally to the sink as finished.
    fn finish_turn(&mut self, end_kind: &'static str) {
        let now = now_ms();
        let Some(run) = self.run.as_mut() else { return };
        let Some(tally) = run.tally.take() else { return };
        let turn = run.turn.clone();
        let outcome = tally.finish(turn.clone(), end_kind, now);
        if let Some(turn) = turn {
            self.last_done = Some((turn, now));
        }
        if let Some(sink) = &self.scores {
            sink(crate::learn::scorecard::ScoreEvent::Finished(outcome));
        }
    }

    fn row(&self, trace_id: &str, origin: &str, turn: Option<String>, source: &'static str, ts: i64, payload: Value) {
        self.row_spilled(trace_id, origin, turn, source, ts, payload, 0);
    }

    #[allow(clippy::too_many_arguments)]
    fn row_spilled(&self, trace_id: &str, origin: &str, turn: Option<String>, source: &'static str, ts: i64, payload: Value, spilled: usize) {
        let kind = payload["type"].as_str().unwrap_or("").to_owned();
        submit(Job::Row(
            self.home.clone(),
            Row {
                trace_id: trace_id.to_owned(),
                turn_id: turn,
                ts,
                source,
                origin: origin.to_owned(),
                provider_id: Some(self.provider.to_owned()),
                ref_id: None,
                kind,
                // The session the run started under: the vault follows its renames (`TurnSecretScrubber::rekey`).
                payload_json: serialise(payload, &self.session, &self.scrubber, &*self.vault_names, spilled),
            },
        ));
    }

    /// Close the text block in progress, so whatever comes next lands after what streamed before it.
    fn close_block(&mut self) {
        let Some(run) = self.run.as_mut() else { return };
        let Some(block) = run.open.take() else { return };
        let mut payload = json!({"type": block.kind, "content": block.content});
        if let Some(parent) = block.parent {
            payload["parentToolUseId"] = json!(parent);
        }
        if !block.signals.is_empty() {
            payload["signals"] = Value::Object(block.signals);
        }
        let (trace_id, origin, turn) = (run.trace_id.clone(), run.origin.clone(), run.turn.clone());
        self.row_spilled(&trace_id, &origin, turn, "agent", block.ts, payload, block.spilled);
    }

    /// A message reached the provider. With no run live it opens one (`new TraceRun`); otherwise it is a follow-up
    /// pushed into the live stream and opens a turn of its own (`traceFollowUp`). Says whether a run was opened.
    pub(crate) fn user_message(&mut self, msg: &Value, origin: &str) -> bool {
        let turn = uuid::Uuid::new_v4().to_string();
        // A correction (ppm/196). Only a person's message counts. While a turn runs it is about THAT turn, which is
        // marked on its own tally (and the turn finished before it is left alone); at an idle point it is about the
        // turn that just finished, one message later.
        if self.scores.is_some() && matches!(origin, "ws" | "telegram") {
            use crate::learn::scorecard::{is_correction, ScoreEvent, CORRECTION_WINDOW_MS};
            let correcting = is_correction(msg["content"].as_str().unwrap_or(""));
            if let Some(tally) = self.run.as_mut().filter(|r| r.turn.is_some()).and_then(|r| r.tally.as_mut()) {
                tally.corrected |= correcting;
            } else if let (Some(sink), Some((done, at))) = (&self.scores, self.last_done.take()) {
                if correcting && now_ms() - at <= CORRECTION_WINDOW_MS {
                    sink(ScoreEvent::Corrected { turn_id: done });
                }
            }
        }
        let mut payload = user_message_payload(msg);
        let opened = self.run.is_none();
        if opened {
            let run_id = NEXT_RUN_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let mut ids = std::collections::HashSet::new();
            ids.insert(self.session.clone());
            ACTIVE_RUNS.lock().unwrap().insert(
                run_id,
                ActiveRun {
                    home: self.home.clone(),
                    ids,
                    active: true,
                },
            );
            // The writer files it under its root: no lookup here, so a cold run never waits on the database.
            self.run = Some(Run {
                run_id,
                trace_id: self.session.clone(),
                origin: origin.to_owned(),
                turn: Some(turn.clone()),
                last_user_turn: Some(turn.clone()),
                pending: Default::default(),
                open: None,
                heard: false,
                answered: false,
                tally: Some(crate::learn::scorecard::Tally::new(now_ms(), origin)),
                origins: HashMap::new(),
            });
        } else {
            self.close_block();
            let run = self.run.as_mut().expect("live run");
            run.last_user_turn = Some(turn.clone());
            if run.turn.is_none() {
                run.turn = Some(turn.clone());
                // Queued ids still here at an idle point were merged into the turn that just ended.
                run.pending.clear();
                run.origins.clear();
                run.tally = Some(crate::learn::scorecard::Tally::new(now_ms(), origin));
            } else {
                run.pending.push_back(turn.clone());
                run.origins.insert(turn.clone(), origin.to_owned());
            }
            run.sync_active();
            if payload.get("priority").is_none() {
                payload["priority"] = json!("next");
            }
        }
        let trace_id = self.run.as_ref().expect("live run").trace_id.clone();
        self.row(&trace_id, origin, Some(turn), "server", now_ms(), payload);
        opened
    }

    /// Context PPM added to the message just recorded (`TraceRun.contextAdded` / `traceFollowUp`).
    pub(crate) fn context_added(&mut self, text: &str, via: &str, origin: &str) {
        if text.is_empty() {
            return;
        }
        let Some(run) = self.run.as_ref() else { return };
        let trace_id = run.trace_id.clone();
        let turn = run.last_user_turn.clone().or_else(|| run.turn.clone());
        let chars = text.encode_utf16().count();
        self.row(
            &trace_id,
            origin,
            turn,
            "server",
            now_ms(),
            json!({"type": "context_added", "via": via, "chars": chars, "text": text}),
        );
    }

    /// The provider has sent something in this run.
    pub(crate) fn heard(&mut self) {
        if let Some(run) = self.run.as_mut() {
            run.heard = true;
        }
    }

    /// One event the provider yielded, as the browser is sent it. Observes only.
    pub(crate) fn observe(&mut self, event: &Value) {
        let now = now_ms();
        let Some(run) = self.run.as_mut() else { return };
        if run.turn.is_none() && !run.pending.is_empty() {
            // Anything still open was written between turns; it is not the queued turn's.
            self.close_block();
            let run = self.run.as_mut().expect("live run");
            run.turn = run.pending.pop_front();
            let origin = run.turn.as_ref().and_then(|t| run.origins.remove(t)).unwrap_or_else(|| run.origin.clone());
            run.tally = Some(crate::learn::scorecard::Tally::new(now, &origin));
        }
        let run = self.run.as_mut().expect("live run");
        let kind = event["type"].as_str().unwrap_or("").to_owned();
        if let Some(tally) = run.tally.as_mut() {
            tally.see(event);
        }
        if kind == "thinking" && event["content"] == "" {
            return;
        }
        if matches!(kind.as_str(), "text" | "thinking") && event["content"].is_string() {
            let parent = event["parentToolUseId"].as_str().map(str::to_owned);
            let content = event["content"].as_str().unwrap_or("");
            if let Some(block) = run.open.as_mut().filter(|b| b.kind == kind && b.parent == parent) {
                block.push(content);
                return;
            }
            self.close_block();
            let mut block = Block::new(kind, parent, now);
            block.push(content);
            self.run.as_mut().expect("live run").open = Some(block);
            return;
        }
        let bare = kind == "system" && event["subtype"].is_string() && event.as_object().is_some_and(|o| o.iter().all(|(k, v)| k == "type" || k == "subtype" || v.is_null()));
        if bare {
            if let Some(block) = run.open.as_mut() {
                let subtype = event["subtype"].as_str().unwrap_or("").to_owned();
                let count = block.signals.get(&subtype).and_then(Value::as_u64).unwrap_or(0) + 1;
                block.signals.insert(subtype, json!(count));
                return;
            }
        }
        self.close_block();
        let run = self.run.as_mut().expect("live run");
        // What the reference's provider leaves undefined is absent from its row, not null.
        let mut payload = event.clone();
        if let Value::Object(map) = &mut payload {
            map.retain(|k, v| !v.is_null() && k != "streamSeq");
        }
        let (trace_id, origin, turn) = (run.trace_id.clone(), run.origin.clone(), run.turn.clone());
        self.row(&trace_id, &origin, turn, "agent", now, payload);
        let run = self.run.as_mut().expect("live run");
        if kind == "session_migrated" {
            if let Some(new) = event["newSessionId"].as_str() {
                // Follow-ups, aborts and the next run all arrive under the new id from here on.
                run.add_active_id(new);
                WRITER.alias(&self.home, new, &run.trace_id.clone());
            }
        } else if kind == "done" {
            self.finish_turn("done");
            let run = self.run.as_mut().expect("live run");
            run.turn = None;
            run.answered = true;
            run.sync_active();
            submit(Job::Flush);
        }
    }

    /// A row PPM writes about the session itself: an answer, an abort, a refusal (`traceServerEvent`).
    pub(crate) fn server(&mut self, payload: Value) {
        self.close_block();
        if payload["type"] == "turn_aborted" {
            if let Some(t) = self.run.as_mut().and_then(|r| r.tally.as_mut()) {
                t.cancelled = true;
            }
        }
        let (trace_id, origin, turn) = match &self.run {
            Some(run) => (run.trace_id.clone(), run.origin.clone(), run.turn.clone()),
            None => (self.session.clone(), "unknown".to_owned(), None),
        };
        self.row(&trace_id, &origin, turn, "server", now_ms(), payload);
    }

    /// `traceApproval`: the answer to an approval or a question, whoever gave it.
    pub(crate) fn approval(&mut self, request_id: &str, approved: bool, data: Option<&Value>) {
        let mut payload = json!({"type": "approval_resolved", "requestId": request_id, "approved": approved});
        if !approved {
            if let Some(t) = self.run.as_mut().and_then(|r| r.tally.as_mut()) {
                t.approvals_denied += 1;
            }
        }
        if let Some(data) = data.filter(|d| !d.is_null()) {
            payload["data"] = data.clone();
        }
        self.server(payload);
    }

    /// The provider failed: written down, and the run is over (`fail`, then `end("failed")`).
    pub(crate) fn fail(&mut self, message: &str) {
        if self.run.is_none() {
            return;
        }
        self.server(json!({"type": "run_failed", "message": message}));
        self.finish_turn("run_failed");
        self.run = None;
        submit(Job::Flush);
    }

    /// The stream is over. Only a turn left unanswered (the one running, or a follow-up queued behind it) gets a row:
    /// `no_done` when the provider returned mid-turn, `consumer_closed` when the reader stopped.
    pub(crate) fn end(&mut self, consumer_closed: bool) {
        self.close_block();
        if self.run.as_ref().is_some_and(|r| r.turn.is_some()) {
            self.finish_turn(if consumer_closed { "consumer_closed" } else { "no_done" });
        }
        let Some(run) = self.run.take() else { return };
        if let Some(turn) = run.turn.clone().or_else(|| run.pending.front().cloned()) {
            let reason = if consumer_closed { "consumer_closed" } else { "no_done" };
            self.row(&run.trace_id, &run.origin, Some(turn), "server", now_ms(), json!({"type": "run_closed", "reason": reason}));
        }
        submit(Job::Flush);
    }

    /// Close the run only if a turn is still open without `done` (e.g. provider exited mid-turn).
    pub(crate) fn end_if_unfinished(&mut self) {
        if self.run.as_ref().is_some_and(|r| r.turn.is_some() || !r.pending.is_empty()) {
            self.end(false);
        }
    }

    /// A Claude stream closed by a Stop. The reference's provider still finishes its stream: it says the CLI never
    /// answered when nothing came back at all, and closes a turn that never said `done`; then the run ends.
    pub(crate) fn claude_stopped(&mut self, session_id: &str) {
        let Some(run) = self.run.as_ref() else { return };
        let (heard, answered) = (run.heard, run.answered);
        if !heard {
            self.observe(&json!({"type": "error", "message": "Claude did not respond. Check that 'claude' CLI works in your terminal."}));
        }
        if !answered {
            self.observe(&json!({"type": "done", "sessionId": session_id}));
        }
        self.end(false);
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

    fn stored(home: &FsPath, want: usize) -> Vec<(i64, Option<String>, String, String, String, Value)> {
        for _ in 0..200 {
            if let Ok(db) = open(home) {
                let rows: Vec<_> = db
                    .prepare("SELECT seq, turn_id, source, origin, type, payload_json FROM session_events ORDER BY trace_id, seq")
                    .unwrap()
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, serde_json::from_str(&r.get::<_, String>(5)?).unwrap())))
                    .unwrap()
                    .map(Result::unwrap)
                    .collect();
                if rows.len() >= want {
                    return rows;
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("the writer never stored {want} rows");
    }

    /// (trace_id, payload_json as stored), once at least `want` rows are there.
    fn raw_rows(home: &FsPath, want: usize) -> Vec<(String, String)> {
        for _ in 0..300 {
            if let Ok(db) = open(home) {
                let rows: Vec<(String, String)> = db
                    .prepare("SELECT trace_id, payload_json FROM session_events ORDER BY trace_id, seq")
                    .unwrap()
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                    .unwrap()
                    .map(Result::unwrap)
                    .collect();
                if rows.len() >= want {
                    return rows;
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("the writer never stored {want} rows");
    }

    fn recorder(home: &FsPath, session: &str) -> Recorder {
        Recorder::new(home.to_path_buf(), session.into(), "claude", Default::default(), Box::new(|| vec!["db-password".into()]))
    }

    fn scored(trace: &mut Recorder) -> std::sync::Arc<Mutex<Vec<crate::learn::scorecard::ScoreEvent>>> {
        let seen = std::sync::Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        trace.set_scores(std::sync::Arc::new(move |e| sink.lock().unwrap().push(e)));
        seen
    }

    #[test]
    fn each_finished_turn_is_scored_and_a_correction_marks_the_one_before() {
        use crate::learn::scorecard::ScoreEvent;
        let dir = tempfile::tempdir().unwrap();
        let mut trace = recorder(dir.path(), "s-score");
        let seen = scored(&mut trace);
        trace.user_message(&json!({"content": "fix it"}), "ws");
        trace.observe(&json!({"type": "tool_result", "isError": true, "output": "boom"}));
        trace.approval("req-1", false, None);
        trace.note_hard_limit();
        trace.observe(&json!({"type": "done", "sessionId": "s-score", "resultSubtype": "success", "costUsd": 0.2}));
        let first = match seen.lock().unwrap().first().cloned() {
            Some(ScoreEvent::Finished(o)) => o,
            other => panic!("{other:?}"),
        };
        assert_eq!((first.end_kind, first.origin.as_str()), ("done", "ws"));
        assert_eq!((first.tally.tool_errors, first.tally.approvals_denied, first.tally.hard_limits), (1, 1, 1));
        assert_eq!(first.tally.cost_usd, Some(0.2));
        // A scheduler's message is no correction, whatever it says; a person's is.
        trace.user_message(&json!({"content": "sai rồi"}), "scheduler");
        trace.observe(&json!({"type": "done", "sessionId": "s-score", "resultSubtype": "success"}));
        assert_eq!(seen.lock().unwrap().len(), 2, "no correction from a schedule");
        trace.user_message(&json!({"content": "Sai rồi, file kia cơ"}), "ws");
        let turn = match &seen.lock().unwrap()[1] {
            ScoreEvent::Finished(o) => o.turn_id.clone().unwrap(),
            other => panic!("{other:?}"),
        };
        assert_eq!(seen.lock().unwrap()[2], ScoreEvent::Corrected { turn_id: turn });
        // A follow-up queued behind a running turn is its own turn, with its own origin.
        trace.user_message(&json!({"content": "and this"}), "telegram");
        trace.observe(&json!({"type": "done", "sessionId": "s-score", "resultSubtype": "success"}));
        trace.observe(&json!({"type": "text", "content": "next"}));
        trace.observe(&json!({"type": "done", "sessionId": "s-score", "resultSubtype": "error_max_turns"}));
        let events = seen.lock().unwrap().clone();
        let finished: Vec<_> = events.iter().filter_map(|e| match e { ScoreEvent::Finished(o) => Some(o.clone()), _ => None }).collect();
        assert_eq!(finished.len(), 4);
        assert_eq!(finished[3].origin, "telegram");
        assert_eq!(finished[3].tally.subtype.as_deref(), Some("error_max_turns"));
    }

    /// ppm/196: a person's message pushed into a turn that is running corrects THAT turn (its own tally), never also the
    /// one that finished before it, and says so on the row instead of waiting for a `last_done` that is not there.
    #[test]
    fn a_correction_written_while_a_turn_runs_marks_that_turn_and_no_other() {
        use crate::learn::scorecard::ScoreEvent;
        let finished = |events: &[ScoreEvent]| -> Vec<crate::learn::scorecard::Outcome> {
            events.iter().filter_map(|e| if let ScoreEvent::Finished(o) = e { Some(o.clone()) } else { None }).collect()
        };
        for origin in ["ws", "telegram"] {
            let dir = tempfile::tempdir().unwrap();
            let mut trace = recorder(dir.path(), "s-mid");
            let seen = scored(&mut trace);
            trace.user_message(&json!({"content": "build it"}), "ws");
            trace.observe(&json!({"type": "done", "sessionId": "s-mid", "resultSubtype": "success"}));
            // A schedule opens turn B at an idle point; turn A is still the last one finished.
            trace.user_message(&json!({"content": "run the nightly"}), "scheduler");
            trace.user_message(&json!({"content": "ko đúng rồi, làm lại"}), origin);
            trace.observe(&json!({"type": "done", "sessionId": "s-mid", "resultSubtype": "success"}));
            let events = seen.lock().unwrap().clone();
            let done = finished(&events);
            assert_eq!(done.len(), 2, "{origin}");
            assert_eq!((done[0].tally.corrected, done[1].tally.corrected), (false, true), "{origin}: only turn B, which was running");
            assert!(!events.iter().any(|e| matches!(e, ScoreEvent::Corrected { .. })), "{origin}: turn A is not marked as well");
            // The pushed message is a turn of its own, and the correction was not about it.
            trace.observe(&json!({"type": "done", "sessionId": "s-mid", "resultSubtype": "success"}));
            let done = finished(&seen.lock().unwrap());
            assert_eq!((done.len(), done[2].tally.corrected), (3, false), "{origin}");
        }
    }

    /// ppm/196: only a person's message uses up the chance to correct the turn before it.
    #[test]
    fn a_message_that_is_not_a_persons_leaves_the_last_finished_turn_alone() {
        let dir = tempfile::tempdir().unwrap();
        let mut trace = recorder(dir.path(), "s-keep");
        let _seen = scored(&mut trace);
        trace.user_message(&json!({"content": "build it"}), "ws");
        trace.observe(&json!({"type": "done", "sessionId": "s-keep", "resultSubtype": "success"}));
        let finished = trace.last_done.clone().expect("turn A is the last one finished");
        for origin in ["scheduler", "session", "ppm_ui"] {
            trace.user_message(&json!({"content": "fyi"}), origin);
            assert_eq!(trace.last_done.as_ref(), Some(&finished), "{origin}");
        }
    }

    #[test]
    fn a_message_pushed_into_a_running_turn_is_no_correction_unless_a_person_wrote_it_that_way() {
        use crate::learn::scorecard::ScoreEvent;
        for (origin, text) in [("scheduler", "sai rồi"), ("session", "sai rồi"), ("ppm_ui", "ko đúng"), ("ws", "ok em, làm tiếp đi")] {
            let dir = tempfile::tempdir().unwrap();
            let mut trace = recorder(dir.path(), "s-mid2");
            let seen = scored(&mut trace);
            trace.user_message(&json!({"content": "go"}), "ws");
            trace.user_message(&json!({"content": text}), origin);
            trace.observe(&json!({"type": "done", "sessionId": "s-mid2", "resultSubtype": "success"}));
            let events = seen.lock().unwrap().clone();
            match &events[0] {
                ScoreEvent::Finished(o) => assert!(!o.tally.corrected, "{origin}: {text}"),
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn a_stopped_or_failed_turn_is_scored_once() {
        use crate::learn::scorecard::ScoreEvent;
        let dir = tempfile::tempdir().unwrap();
        let mut trace = recorder(dir.path(), "s-stop");
        let seen = scored(&mut trace);
        trace.user_message(&json!({"content": "go"}), "ws");
        trace.heard();
        trace.server(json!({"type": "turn_aborted", "reason": "ws_cancel"}));
        trace.claude_stopped("s-stop");
        trace.user_message(&json!({"content": "again"}), "ws");
        trace.fail("CLI died");
        trace.user_message(&json!({"content": "third"}), "ws");
        trace.end(false);
        let kinds: Vec<_> = seen.lock().unwrap().iter().map(|e| match e {
            ScoreEvent::Finished(o) => (o.end_kind, o.tally.cancelled),
            other => panic!("{other:?}"),
        }).collect();
        assert_eq!(kinds, vec![("done", true), ("run_failed", false), ("no_done", false)]);
    }

    #[test]
    fn a_run_writes_its_message_its_coalesced_stream_and_its_end_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let mut trace = recorder(dir.path(), "s-1");
        assert!(trace.user_message(&json!({"content": "hi", "permissionMode": "default"}), "ws"));
        trace.heard();
        trace.observe(&json!({"type": "text", "content": "he"}));
        trace.observe(&json!({"type": "system", "subtype": "thinking_tokens"}));
        trace.observe(&json!({"type": "text", "content": "llo"}));
        trace.observe(&json!({"type": "text", "content": "sub", "parentToolUseId": "t-1"}));
        trace.observe(&json!({"type": "done", "sessionId": "s-1", "numTurns": null, "streamSeq": 4}));
        assert!(!trace.user_message(&json!({"content": "again"}), "ws"), "a live run takes a follow-up");
        trace.server(json!({"type": "turn_aborted", "reason": "ws_cancel"}));
        trace.claude_stopped("s-1");
        let rows = stored(dir.path(), 7);
        let kinds: Vec<_> = rows.iter().map(|r| r.4.as_str()).collect();
        // Stopped after the stream had answered once: no "did not respond", no closing done, and the follow-up is
        // written down as left unanswered.
        assert_eq!(kinds, ["user_message", "text", "text", "done", "user_message", "turn_aborted", "run_closed"]);
        assert_eq!(rows.iter().map(|r| r.0).collect::<Vec<_>>(), (1..=7).collect::<Vec<_>>());
        assert_eq!(rows[0].5, json!({"type": "user_message", "text": "hi", "permissionMode": "default"}));
        assert_eq!(rows[1].5, json!({"type": "text", "content": "hello", "signals": {"thinking_tokens": 1}}));
        assert_eq!(rows[2].5, json!({"type": "text", "content": "sub", "parentToolUseId": "t-1"}));
        assert_eq!(rows[3].5, json!({"type": "done", "sessionId": "s-1"}), "undefined fields are absent, never null");
        assert_eq!(rows[4].5["priority"], "next");
        assert_eq!(rows[6].5, json!({"type": "run_closed", "reason": "no_done"}));
        let (first, second) = (rows[0].1.clone().unwrap(), rows[4].1.clone().unwrap());
        assert!(rows[..4].iter().all(|r| r.1.as_deref() == Some(first.as_str())));
        assert!(rows[4..].iter().all(|r| r.1.as_deref() == Some(second.as_str())));
        assert_ne!(first, second);
        assert_eq!((rows[0].2.as_str(), rows[1].2.as_str(), rows[5].2.as_str(), rows[0].3.as_str()), ("server", "agent", "server", "ws"));
    }

    #[test]
    fn a_thinking_blocks_end_marker_writes_no_row() {
        let dir = tempfile::tempdir().unwrap();
        let mut trace = recorder(dir.path(), "s-mark");
        trace.user_message(&json!({"content": "hi"}), "ws");
        trace.observe(&json!({"type": "thinking", "content": "weighing it"}));
        // Another event closed the block before its marker came.
        trace.observe(&json!({"type": "tool_use", "tool": "Read", "input": {}, "toolUseId": "t1"}));
        trace.observe(&json!({"type": "thinking", "content": "", "end": true}));
        trace.observe(&json!({"type": "done", "sessionId": "s-mark"}));
        let rows = stored(dir.path(), 4);
        let kinds: Vec<_> = rows.iter().map(|r| r.4.as_str()).collect();
        assert_eq!(kinds, ["user_message", "thinking", "tool_use", "done"]);
    }

    #[test]
    fn a_stop_before_the_cli_answered_says_so_and_a_rename_files_the_new_id_under_the_old() {
        let dir = tempfile::tempdir().unwrap();
        let mut trace = recorder(dir.path(), "s-2");
        trace.user_message(&json!({"content": "x"}), "ws");
        trace.observe(&json!({"type": "session_migrated", "oldSessionId": "s-2", "newSessionId": "thread-2"}));
        trace.server(json!({"type": "turn_aborted", "reason": "ws_cancel"}));
        trace.claude_stopped("s-2");
        let rows = stored(dir.path(), 5);
        assert_eq!(rows.iter().map(|r| r.4.as_str()).collect::<Vec<_>>(), ["user_message", "session_migrated", "turn_aborted", "error", "done"]);
        assert_eq!(rows[3].5["message"], "Claude did not respond. Check that 'claude' CLI works in your terminal.");
        // The next run arrives under the new id and is filed by the writer under the first one.
        let mut next = recorder(dir.path(), "thread-2");
        next.user_message(&json!({"content": "again"}), "ws");
        next.end(false);
        let ids = raw_rows(dir.path(), 7).into_iter().map(|r| r.0).collect::<Vec<_>>();
        assert!(ids.iter().all(|id| id == "s-2"), "{ids:?}");
        for _ in 0..200 {
            let on_disk: Option<String> = open(dir.path()).unwrap().query_row("SELECT trace_id FROM trace_aliases WHERE alias_id='thread-2'", [], |r| r.get(0)).ok();
            if on_disk.is_some() {
                assert_eq!(on_disk.as_deref(), Some("s-2"));
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("the alias never reached the database");
    }

    #[test]
    fn ai_approved_marks_come_back_oldest_first_and_skip_a_row_naming_no_call() {
        let dir = tempfile::tempdir().unwrap();
        let mut trace = recorder(dir.path(), "s-ai");
        trace.user_message(&json!({"content": "x"}), "ws");
        trace.server(json!({"type": "ai_approved", "toolUseId": "tu-1", "tool": "Bash", "reason": "a build", "requestId": "q-1"}));
        trace.server(json!({"type": "ai_approved", "toolUseId": "", "tool": "Bash", "reason": "no call"}));
        trace.server(json!({"type": "ai_approved", "toolUseId": "tu-2", "tool": "Edit"}));
        stored(dir.path(), 4);
        assert_eq!(
            ai_approved_marks(dir.path(), "s-ai").unwrap(),
            vec![
                json!({"toolUseId": "tu-1", "tool": "Bash", "reason": "a build", "requestId": "q-1"}),
                json!({"toolUseId": "tu-2", "tool": "Edit", "reason": "", "requestId": "tu-2"}),
            ]
        );
        assert!(ai_approved_marks(dir.path(), "other").unwrap().is_empty());
        // A file another connection holds locked is read without waiting out its busy timeout.
        let lock = open(dir.path()).unwrap();
        lock.execute_batch("BEGIN EXCLUSIVE").unwrap();
        let started = std::time::Instant::now();
        let held = ai_approved_marks(dir.path(), "s-ai").map(|m| m.len()).unwrap_or(0);
        assert!(started.elapsed() < Duration::from_millis(1000), "{:?}", started.elapsed());
        assert!(held <= 2);
        lock.execute_batch("ROLLBACK").unwrap();
        assert!(ai_approved_marks(&dir.path().join("missing"), "s-ai").unwrap().is_empty());
    }

    #[test]
    fn long_tool_text_keeps_its_ends_and_an_error_or_a_short_one_is_kept_whole() {
        let long = format!("{}{}", "a".repeat(5000), "b".repeat(5000));
        let cut = trim_payload(json!({"type": "tool_result", "output": long, "isError": false}));
        assert_eq!(cut["outputLength"], 10_000);
        assert_eq!(cut["trimmed"], true);
        let text = cut["output"].as_str().unwrap();
        assert!(text.starts_with(&"a".repeat(4096)) && text.ends_with(&"b".repeat(4096)));
        assert!(text.contains("\n…[trimmed 1808 of 10000 chars]…\n"));
        let error = json!({"type": "tool_result", "output": long, "isError": true});
        assert_eq!(trim_payload(error.clone()), error);
        let short = json!({"type": "tool_result", "output": "ok"});
        assert_eq!(trim_payload(short.clone()), short);
        let call = trim_payload(json!({"type": "tool_use", "input": {"edits": [{"old_string": long, "n": 1}], "path": "x"}}));
        assert_eq!(call["inputLengths"], json!({"edits.0.old_string": 10_000}));
        assert_eq!(call["input"]["path"], "x");
        // A surrogate pair at the cut is never split.
        let emoji = format!("{}😀{}", "a".repeat(4095), "b".repeat(8000));
        let kept = trim_text(&emoji).unwrap();
        assert!(kept.starts_with(&"a".repeat(4095)) && !kept.contains('\u{fffd}'));
    }

    #[test]
    fn a_held_vault_value_never_reaches_the_queue_and_follows_the_chat_through_a_rename() {
        let dir = tempfile::tempdir().unwrap();
        let scrubber = crate::vault::scrubber::TurnSecretScrubber::default();
        scrubber.hold("orig-3", &[("NI number".into(), "SYNTH-HELD-7731".into())]);
        let mut trace = Recorder::new(dir.path().to_path_buf(), "orig-3".into(), "codex", scrubber.clone(), Box::new(|| vec!["NI number".into()]));
        trace.user_message(&json!({"content": "go"}), "ws");
        trace.observe(&json!({"type": "session_migrated", "oldSessionId": "orig-3", "newSessionId": "thread-3"}));
        // As `emit` does right after recording the rename.
        scrubber.rekey("orig-3", "thread-3");
        trace.observe(&json!({"type": "text", "content": "it is synth-held-7731, and the public tag SYNTH-PUB-1 stays"}));
        trace.observe(&json!({"type": "tool_use", "tool": "Bash", "input": {"command": "echo SYNTH-HELD-7731"}, "toolUseId": "t"}));
        trace.observe(&json!({"type": "tool_result", "output": "Vault items (secure tier)\n- NI number (ni_number): SYNTH-HELD-7731", "isError": false, "toolUseId": "t"}));
        trace.observe(&json!({"type": "tool_use", "tool": "mcp__ppm-sessions__vault_propose", "input": {"name": "k", "value": "s3cret-proposal"}}));
        trace.observe(&json!({"type": "done", "sessionId": "thread-3"}));
        let rows = stored(dir.path(), 7);
        let all: String = rows.iter().map(|r| r.5.to_string()).collect();
        assert!(!all.contains("7731") && !all.contains("s3cret-proposal"), "{all}");
        assert_eq!(rows[2].5["content"], "it is [vault:NI number], and the public tag SYNTH-PUB-1 stays");
        assert_eq!(rows[3].5["input"]["command"], "echo [vault:NI number]");
        assert_eq!(rows[4].5, json!({"type": "tool_result", "isError": false, "toolUseId": "t", "withheld": true, "tier": "secure", "items": ["NI number"]}));
        assert_eq!(rows[5].5["input"]["value"], "[withheld]");
    }

    #[test]
    fn a_stalled_writer_drops_what_its_backlog_cannot_hold_and_never_blocks_a_chat() {
        use std::sync::{atomic::{AtomicUsize, Ordering}, Arc};
        let (release, stalled) = std::sync::mpsc::channel::<()>();
        let committed = Arc::new(AtomicUsize::new(0));
        let seen = committed.clone();
        let writer = Writer::start(
            Box::new(move |_, rows| {
                // The disk never answers until the test lets it.
                let _ = stalled.recv();
                seen.fetch_add(rows.len(), Ordering::SeqCst);
                Ok(())
            }),
            1024 * 1024,
            1_000,
        );
        let row = |n: usize| {
            Job::Row(
                "/nonexistent".into(),
                Row { trace_id: "t".into(), turn_id: None, ts: 0, source: "agent", origin: "ws".into(), provider_id: None, ref_id: None, kind: "text".into(), payload_json: format!("{n:01024}") },
            )
        };
        assert!(writer.submit(row(0)));
        assert!(writer.submit(Job::Flush));
        std::thread::sleep(Duration::from_millis(50));
        // Pre-build jobs before timing so the bound measures non-blocking `submit()` latency rather
        // than unoptimized debug-build `format!` allocations under parallel test contention.
        let total = 10_000usize;
        let jobs: Vec<Job> = (1..=total).map(row).collect();
        let started = std::time::Instant::now();
        let taken: usize = jobs.into_iter().map(|job| usize::from(writer.submit(job))).sum();
        assert!(started.elapsed() < Duration::from_secs(2), "a full queue never blocks: {:?}", started.elapsed());
        assert!(taken > 0 && taken < 1_000, "taken {taken}");
        assert!(writer.backlog() <= 1024 * 1024, "the backlog stays under its cap: {}", writer.backlog());
        assert_eq!(writer.dropped.load(Ordering::SeqCst) as usize, total - taken);
        drop(release);
        for _ in 0..200 {
            if writer.backlog() == 0 {
                assert_eq!(committed.load(Ordering::SeqCst), 1 + taken, "everything taken is still written");
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("the writer never drained: {}", writer.backlog());
    }

    #[test]
    fn a_long_answer_streams_into_bounded_memory_and_is_stored_as_the_reference_stores_it() {
        let dir = tempfile::tempdir().unwrap();
        let scrubber = crate::vault::scrubber::TurnSecretScrubber::default();
        scrubber.hold("s-long", &[("Long key".into(), "SYNTH-LONG-4410".into())]);
        let mut trace = Recorder::new(dir.path().to_path_buf(), "s-long".into(), "claude", scrubber.clone(), Box::new(Vec::new));
        // 8 MiB of answer in 4 KiB deltas: a held value split across two deltas near the start, an emoji that the
        // reference's 64 Ki head cuts in half, quotes, newlines and control characters to escape.
        let mut full = String::new();
        full.push_str("the key is SYNTH-LO");
        full.push_str("NG-4410 \"quoted\"\n");
        // The row's JSON so far: 26 units of `{"type":"text","content":"`, 40 of the scrubbed and escaped prefix.
        full.push_str(&"a".repeat(65_535 - 26 - 40));
        full.push('😀');
        while full.len() < 8 * 1024 * 1024 {
            full.push_str("tail \"y\"\u{1}😀\n");
        }
        trace.user_message(&json!({"content": "long"}), "ws");
        let deltas: Vec<String> = full.chars().collect::<Vec<_>>().chunks(4096).map(|c| c.iter().collect()).collect();
        let mut most = 0;
        for delta in &deltas {
            trace.observe(&json!({"type": "text", "content": delta}));
            let block = trace.run.as_ref().unwrap().open.as_ref().unwrap();
            most = most.max(block.content.capacity());
            assert!(block.units <= BLOCK_KEEP_UNITS);
        }
        assert!(most <= 2 * BLOCK_KEEP_UNITS * 4, "the block held {most} bytes for an 8 MiB answer");
        trace.observe(&json!({"type": "done", "sessionId": "s-long"}));
        let rows = raw_rows(dir.path(), 3);
        // What the unbounded path (the reference's: whole block, filtered, then cut) writes for the same answer.
        let whole = serialise(json!({"type": "text", "content": full}), "s-long", &scrubber, &Vec::<String>::new, 0);
        assert_eq!(rows[1].1, whole);
        // Read back as the timeline route reads it: an object, the head as stored.
        let wire = serde_json::to_string(&Payload::read(rows[1].1.clone())).unwrap();
        assert_eq!(wire, rows[1].1);
        let chars: usize = rows[1].1.split(r#""originalChars":"#).nth(1).unwrap().split(',').next().unwrap().parse().unwrap();
        assert_eq!(chars, serde_json::to_string(&json!({"type": "text", "content": scrubber.scrub(&full, Some("s-long"))})).unwrap().encode_utf16().count());
        assert!(rows[1].1.contains(r#""head":"{\"type\":\"text\",\"content\":\"the key is [vault:Long key] \\\"quoted\\\"\\n"#));
        assert!(!rows[1].1.contains("4410"));
        assert!(rows[1].1.ends_with(r#"aaaa\ud83d"}"#), "the head is cut inside the emoji, as the reference cuts it");
    }

    #[test]
    fn an_oversized_row_cuts_its_head_where_the_reference_does_even_inside_a_surrogate_pair() {
        // From the reference: JSON.stringify of the same row is 65614 units and ends `aaaa\ud83d"}`; the whole row's
        // JSON was 1165539 units.
        let content = format!("{}😀{}", "a".repeat(65_535 - 26), "b".repeat(1_100_000));
        let out = serialise(json!({"type": "text", "content": content}), "s", &Default::default(), &Vec::<String>::new, 0);
        assert_eq!(out.encode_utf16().count(), 65_614);
        assert!(out.ends_with(r#"aaaa\ud83d"}"#), "{}", &out[out.len() - 20..]);
        assert!(out.starts_with(r#"{"type":"text","truncated":true,"originalChars":1165539,"head":"#));
        // Bounded or whole, the same row.
        let mut block = Block::new("text".into(), None, 0);
        block.push(&content);
        assert!(block.full);
        let kept = serialise(json!({"type": "text", "content": block.content}), "s", &Default::default(), &Vec::<String>::new, block.spilled);
        assert_eq!(kept, out);
    }

    #[test]
    fn the_timeline_reads_an_oversized_row_back_as_the_object_the_reference_returns() {
        let dir = tempfile::tempdir().unwrap();
        let mut trace = recorder(dir.path(), "s-wire");
        trace.user_message(&json!({"content": "long"}), "ws");
        trace.observe(&json!({"type": "text", "content": format!("{}😀{}", "a".repeat(65_535 - 26), "b".repeat(1_100_000))}));
        trace.observe(&json!({"type": "done", "sessionId": "s-wire"}));
        raw_rows(dir.path(), 3);
        let wire = serde_json::to_string(&read_timeline(dir.path(), "s-wire", 10).unwrap()).unwrap();
        // What the reference's `JSON.stringify(JSON.parse(stored))` sends: the payload an object, its head ending in
        // the lone half of the emoji, escaped.
        assert!(wire.contains(r#""type":"text","payload":{"type":"text","truncated":true,"originalChars":1165539,"head":"{\"type\":\"text\",\"content\":\"aaaa"#), "{}", &wire[..400]);
        assert!(wire.contains(r#"aaaa\ud83d"}}"#));
        assert!(!wire.contains(r#""payload":"{"#), "never the stored text as a string");
        // Text that is not JSON at all is still sent as a string, as `toEvent` falls back.
        assert_eq!(serde_json::to_string(&Payload::read("not json".into())).unwrap(), r#""not json""#);
    }

    #[test]
    fn a_cold_run_never_waits_on_a_locked_trace_file() {
        let dir = tempfile::tempdir().unwrap();
        drop(open(dir.path()).unwrap());
        let lock = Connection::open(dir.path().join("session-trace.db")).unwrap();
        lock.execute_batch("BEGIN EXCLUSIVE").unwrap();
        let mut trace = recorder(dir.path(), "s-cold");
        let started = std::time::Instant::now();
        assert!(trace.user_message(&json!({"content": "hi"}), "ws"));
        trace.observe(&json!({"type": "text", "content": "answer"}));
        trace.observe(&json!({"type": "done", "sessionId": "s-cold"}));
        let took = started.elapsed();
        assert!(took < Duration::from_millis(100), "the message waited {took:?} on the database");
        std::thread::sleep(Duration::from_millis(300));
        lock.execute_batch("ROLLBACK").unwrap();
        let rows = raw_rows(dir.path(), 3);
        assert!(rows.iter().all(|r| r.0 == "s-cold"));
    }

    #[test]
    fn a_message_is_described_and_its_images_are_hashed_never_copied() {
        let payload = user_message_payload(&json!({"content": "look", "images": [{"mediaType": "image/png", "data": "aGVsbG8="}], "model": "m", "maxTurns": 3, "effort": ""}));
        assert_eq!(payload, json!({"type": "user_message", "text": "look", "images": [{"mediaType": "image/png", "bytes": 5, "sha256": "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"}], "model": "m", "maxTurns": 3}));
    }

    #[test]
    fn cleanup_skips_missing_db_without_creating_it() {
        let dir = tempfile::tempdir().unwrap();
        assert!(cleanup_at(dir.path(), 30.0, 500.0, now_ms()).is_none());
        assert!(!dir.path().join("session-trace.db").exists());
    }

    #[test]
    fn cleanup_prunes_by_age_then_by_size_and_drops_orphan_aliases() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(dir.path()).unwrap();
        let now = 2_000_000_000_000i64;
        let old_ts = now - 40 * 86_400_000;
        let recent_ts = now - 1_000;

        // Seed an expired trace with an alias, plus enough large recent rows to exceed 1 MB.
        db.execute(
            "INSERT INTO session_events(trace_id,seq,turn_id,ts,source,origin,provider_id,ref_id,type,payload_json) VALUES('old-t',1,NULL,?1,'agent','ws','claude',NULL,'text','\"old\"')",
            [old_ts],
        )
        .unwrap();
        db.execute(
            "INSERT INTO trace_aliases(alias_id,trace_id,ts) VALUES('old-alias','old-t',?1)",
            [old_ts],
        )
        .unwrap();
        let blob = "x".repeat(12_000);
        for i in 0..150i64 {
            db.execute(
                "INSERT INTO session_events(trace_id,seq,turn_id,ts,source,origin,provider_id,ref_id,type,payload_json) VALUES('keep-t',?1,NULL,?2,'agent','ws','claude',NULL,'text',?3)",
                params![i + 1, recent_ts + i, blob],
            )
            .unwrap();
        }
        db.execute(
            "INSERT INTO trace_aliases(alias_id,trace_id,ts) VALUES('keep-alias','keep-t',?1)",
            [recent_ts],
        )
        .unwrap();
        assert!(trace_db_size_bytes(&db) > 1024 * 1024);
        drop(db);

        let res = cleanup_at(dir.path(), 30.0, 1.0, now).unwrap();
        assert_eq!(res.deleted_by_age, 1);
        assert!(res.deleted_by_size > 0);
        assert!(res.freed_bytes > 0);

        let db = open(dir.path()).unwrap();
        assert!(trace_db_size_bytes(&db) <= 1024 * 1024);
        let old_alias: i64 = db
            .query_row("SELECT COUNT(*) FROM trace_aliases WHERE alias_id='old-alias'", [], |r| r.get(0))
            .unwrap();
        let keep_alias: i64 = db
            .query_row("SELECT COUNT(*) FROM trace_aliases WHERE alias_id='keep-alias'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(old_alias, 0);
        assert_eq!(keep_alias, 1);
    }

    #[test]
    fn last_turn_outcome_matches_ts_all_cases() {
        fn make_rows(spec: &[(&str, Option<&str>, Option<&str>, Option<&str>)]) -> Vec<TurnStopRow> {
            let mut clock = 1_000i64;
            let mut out: Vec<TurnStopRow> = spec
                .iter()
                .map(|&(kind, msg, sub, reason)| {
                    let ts = clock;
                    clock += 1;
                    TurnStopRow {
                        kind: kind.into(),
                        ts,
                        message: msg.map(str::to_owned),
                        subtype: sub.map(str::to_owned),
                        reason: reason.map(str::to_owned),
                    }
                })
                .collect();
            out.reverse();
            out
        }

        // 1. empty
        assert_eq!(last_turn_outcome(&[]), None);
        // 2. done
        assert_eq!(
            last_turn_outcome(&make_rows(&[("user_message", None, None, None), ("text", None, None, None), ("done", None, None, None)])),
            Some(TraceTurnOutcome::Done { at: 1002 })
        );
        // 3. cancelled with done after
        assert_eq!(
            last_turn_outcome(&make_rows(&[
                ("user_message", None, None, None),
                ("text", None, None, None),
                ("tool_use", None, None, None),
                ("turn_aborted", None, None, Some("ws_cancel")),
                ("done", None, None, None),
            ])),
            Some(TraceTurnOutcome::Cancelled { at: 1003 })
        );
        // 4. cancelled with nothing after
        assert_eq!(
            last_turn_outcome(&make_rows(&[
                ("user_message", None, None, None),
                ("thinking", None, None, None),
                ("turn_aborted", None, None, Some("ws_cancel")),
            ])),
            Some(TraceTurnOutcome::Cancelled { at: 1002 })
        );
        // 5. done, not cancelled, when Stop pressed after done
        assert_eq!(
            last_turn_outcome(&make_rows(&[
                ("user_message", None, None, None),
                ("text", None, None, None),
                ("done", None, None, None),
                ("turn_aborted", None, None, Some("ws_cancel")),
            ])),
            Some(TraceTurnOutcome::Done { at: 1002 })
        );
        // 6. not cancelled when model kept producing after abort
        assert_eq!(
            last_turn_outcome(&make_rows(&[
                ("user_message", None, None, None),
                ("turn_aborted", None, None, Some("ws_cancel")),
                ("text", None, None, None),
                ("done", None, None, None),
            ])),
            Some(TraceTurnOutcome::Done { at: 1003 })
        );
        // 7. abort for another reason is not a cancel
        assert_eq!(
            last_turn_outcome(&make_rows(&[
                ("user_message", None, None, None),
                ("text", None, None, None),
                ("turn_aborted", None, None, Some("idle_timeout")),
                ("done", None, None, None),
            ])),
            Some(TraceTurnOutcome::Done { at: 1003 })
        );
        // 8. earlier turn cancel does not leak
        assert_eq!(
            last_turn_outcome(&make_rows(&[
                ("user_message", None, None, None),
                ("turn_aborted", None, None, Some("ws_cancel")),
                ("done", None, None, None),
                ("user_message", None, None, None),
                ("text", None, None, None),
                ("done", None, None, None),
            ])),
            Some(TraceTurnOutcome::Done { at: 1005 })
        );
        // 9. max_turns
        assert_eq!(
            last_turn_outcome(&make_rows(&[
                ("user_message", None, None, None),
                ("tool_use", None, None, None),
                ("error", Some("Reached maximum number of turns (500)"), None, None),
                ("done", None, Some("error_max_turns"), None),
            ])),
            Some(TraceTurnOutcome::MaxTurns {
                at: 1003,
                message: "Reached maximum number of turns (500)".into(),
                subtype: Some("error_max_turns".into()),
            })
        );
        // 10. run_failed error
        assert_eq!(
            last_turn_outcome(&make_rows(&[
                ("user_message", None, None, None),
                ("text", None, None, None),
                ("run_failed", Some("spawn ENOENT"), None, None),
            ])),
            Some(TraceTurnOutcome::Error {
                at: 1002,
                message: "spawn ENOENT".into(),
                subtype: None,
            })
        );
        // 11. unfinished
        assert_eq!(
            last_turn_outcome(&make_rows(&[
                ("user_message", None, None, None),
                ("text", None, None, None),
                ("tool_use", None, None, None),
            ])),
            Some(TraceTurnOutcome::Unfinished { at: 1002 })
        );
    }

    #[test]
    fn is_turn_running_tracks_active_migrated_and_dropped_runs_and_flush_sync_commits() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        assert!(!is_turn_running(home, "orig-run"));
        {
            let mut trace = Recorder::new(home.to_path_buf(), "orig-run".into(), "codex", Default::default(), Box::new(Vec::new));
            trace.user_message(&json!({"content": "hi"}), "ws");
            assert!(is_turn_running(home, "orig-run"));
            trace.observe(&json!({"type": "session_migrated", "oldSessionId": "orig-run", "newSessionId": "thread-run"}));
            assert!(is_turn_running(home, "orig-run"));
            assert!(is_turn_running(home, "thread-run"));
            trace.observe(&json!({"type": "done", "sessionId": "thread-run"}));
            assert!(!is_turn_running(home, "orig-run"));
            assert!(!is_turn_running(home, "thread-run"));
            // Start a second turn and drop without calling `end` — Drop must still clear ACTIVE_RUNS.
            trace.user_message(&json!({"content": "follow up"}), "ws");
            assert!(is_turn_running(home, "thread-run"));
        }
        assert!(!is_turn_running(home, "orig-run"));
        assert!(!is_turn_running(home, "thread-run"));
        flush_sync();
        let db = open(home).unwrap();
        let recent = recent_traces(&db, 0).unwrap();
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0].trace_id, "orig-run");
        assert_eq!(recent[0].provider_id.as_deref(), Some("codex"));
        let st = read_turn_status_for_trace(&db, "orig-run").unwrap();
        assert!(matches!(st.last, Some(TraceTurnOutcome::Unfinished { .. })));
        assert!(st.last_answer_at.is_some());
        assert!(st.last_user_message_at.unwrap() >= st.last_answer_at.unwrap());
    }


    /// ppm/232: how a chat's newest turn failed is read back from its trace, and only that turn's.
    #[test]
    fn the_last_error_is_the_newest_turns_and_only_when_it_failed() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(dir.path()).unwrap();
        let mut seq = 0;
        let mut put = |trace: &str, ts: i64, kind: &str, payload: serde_json::Value| {
            seq += 1;
            db.execute(
                "INSERT INTO session_events (trace_id, seq, turn_id, ts, source, origin, provider_id, ref_id, type, payload_json) VALUES (?1, ?2, NULL, ?3, 'server', 'session', 'codex', NULL, ?4, ?5)",
                params![trace, seq, ts, kind, payload.to_string()],
            )
            .unwrap();
        };
        // The 21/12 case: a message, then the run fails before anything starts.
        put("a", 10, "user_message", json!({"text": "review"}));
        put("a", 12, "run_failed", json!({"message": "Daily guard reached"}));
        // A refusal on a live chat: error, then a done that is an error.
        put("b", 10, "user_message", json!({}));
        put("b", 11, "error", json!({"message": "Daily guard reached"}));
        put("b", 12, "done", json!({"resultSubtype": "error_during_execution"}));
        // A turn that failed, then a new message: the old failure is no longer the newest turn's.
        put("c", 10, "user_message", json!({}));
        put("c", 11, "run_failed", json!({"message": "old"}));
        put("c", 20, "user_message", json!({}));
        // A turn that ended well after an error on the way, and one that was cancelled.
        put("d", 10, "user_message", json!({}));
        put("d", 11, "error", json!({"message": "retrying"}));
        put("d", 12, "done", json!({"resultSubtype": "success"}));
        put("e", 10, "user_message", json!({}));
        put("e", 11, "run_failed", json!({"message": "x"}));
        put("e", 12, "turn_aborted", json!({}));
        let read = |ids: &[&str]| last_error_for_traces(&db, ids).unwrap().map(|e| (e.message, e.at));
        assert_eq!(read(&["a"]), Some(("Daily guard reached".into(), 12)));
        assert_eq!(read(&["b"]), Some(("Daily guard reached".into(), 11)));
        assert_eq!(read(&["c"]), None);
        assert_eq!(read(&["d"]), None);
        assert_eq!(read(&["e"]), None);
        assert_eq!(read(&["nobody", ""]), None);
        assert_eq!(read(&["c", "a"]).map(|e| e.1), Some(12), "either id of a chat may hold the trace");
    }
}
