//! The Query tab on a saved PostgreSQL / MySQL connection: `POST /query` (one typed run), `POST /query/script` (the NDJSON
//! runner on a session of its own) and `POST /query/cancel`, answering what the pinned `database.ts` and
//! `database-query.ts` answer, audited the way they audit.
use super::{
    audit::{self, Caller, Entry, Subject},
    introspect_routes::{ready, Ready},
    ppm_password,
    query_session::{self, QuerySession},
    readonly::{is_read_only_query, READONLY_MESSAGE},
    script_run::{self, Control},
    server_routes::refuse,
    sqlsplit::{self, Dialect, LexOptions},
    *,
};
use axum::{
    body::{Body, Bytes},
    extract::Path as Param,
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use std::{
    collections::HashMap,
    convert::Infallible,
    sync::{Arc, Mutex},
    time::Instant,
};
use tokio::sync::mpsc;

const WRONG_PASSWORD: &str = "Wrong password";
const DEFAULT_ROWS: usize = 1000;
const MAX_ROWS: usize = 100_000;

static RUNS: Mutex<Option<HashMap<String, Arc<Control>>>> = Mutex::new(None);

pub(super) fn runs<T>(f: impl FnOnce(&mut HashMap<String, Arc<Control>>) -> T) -> T {
    let mut guard = RUNS.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(HashMap::new))
}

pub(super) fn valid_run_id(id: &str) -> bool {
    (1..=100).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// `queryRowLimit`: the rows a run keeps, brought within the limits.
pub(super) fn row_limit(asked: Option<&Value>) -> usize {
    match asked.and_then(Value::as_f64) {
        Some(n) if n.is_finite() => (n.floor().max(1.0).min(MAX_ROWS as f64)) as usize,
        _ => DEFAULT_ROWS,
    }
}

fn dialect_of(r: &Ready) -> Dialect {
    if r.postgres {
        Dialect::Postgres
    } else {
        Dialect::Mysql
    }
}

pub(super) fn error(status: StatusCode, message: &str) -> Response {
    refuse(status, message)
}

pub(super) fn database_param(q: &Params) -> Option<Value> {
    q.get("database").filter(|d| !d.is_empty()).map(|d| json!(d))
}

fn query_timeout_ms(cfg: &config::Cfg) -> Option<u64> {
    match cfg.get("queryTimeoutSec") {
        Some(config::J::Num(n)) => n.as_f64().filter(|s| s.is_finite() && *s > 0.0).map(|s| (s * 1000.0) as u64),
        _ => None,
    }
}

fn log(home: &std::path::Path, r: &Ready, caller: &Caller, entry: &Entry) -> Option<String> {
    let subject = Subject { id: Some(r.id), name: &r.name, db_type: &r.kind };
    audit::insert(home, &subject, caller, entry).err().map(|f| f.1)
}

pub(super) fn operation_of(sql: &str, dialect: Dialect) -> &'static str {
    audit::operation(sqlsplit::js_trim(&sqlsplit::sql_code(sql, dialect, LexOptions::default())))
}

/// `POST /connections/:id/query` — one run, readonly enforced, every row.
pub(super) async fn query(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>, headers: HeaderMap, body: Bytes) -> Result<Response, Failure> {
    let r = match ready(&s, id, &q, true).await {
        Ok(r) => r,
        Err(resp) => return Ok(resp),
    };
    let body: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return Ok(error(StatusCode::INTERNAL_SERVER_ERROR, &json_error(&body, &e))),
    };
    let Some(sql) = body["sql"].as_str().filter(|s| !s.is_empty()) else {
        return Ok(error(StatusCode::BAD_REQUEST, "sql is required"));
    };
    let source = if body["source"] == "filter" { "filter" } else { "editor" };
    let started = Instant::now();
    let caller = Caller::of(&headers);
    let params = database_param(&q).map(|d| json!({"database": d}));
    let operation = audit::operation(sql);
    let entry = |status: &'static str, error: Option<&str>, count: Option<u64>, result: Option<&Value>| {
        let e = Entry { sql, source, operation, params: params.clone(), status, error, count, duration: started.elapsed().as_millis(), result };
        log(&s.home, &r, &caller, &e)
    };
    let respond = |mut response: Response, failed: Option<String>| {
        if let Some(message) = failed {
            let failure = Failure(StatusCode::OK, message);
            if let Some(v) = audit::audit_error_header(&failure) {
                response.headers_mut().insert("x-ppm-audit-error", v);
            }
        }
        Ok(response)
    };
    if r.readonly && !is_read_only_query(sql, dialect_of(&r)) {
        let audit_failed = entry("blocked", Some(READONLY_MESSAGE), None, None);
        return respond(error(StatusCode::FORBIDDEN, READONLY_MESSAGE), audit_failed);
    }
    match query_session::run_query(&r.cfg, r.readonly, sql).await {
        Ok(result) => {
            let columns: Vec<Value> = result.cols.iter().map(|c| json!({"name": c.name, "type": c.type_name})).collect();
            let sample = json!({"columns": columns, "rows": result.rows});
            let count = if result.select { result.rows.len() as u64 } else { result.rows_affected };
            let audit_failed = entry("ok", None, Some(count), Some(&sample));
            let data = json!({"columns": columns, "rows": result.rows, "rowsAffected": result.rows_affected, "changeType": if result.select {"select"} else {"modify"}, "executionTimeMs": result.millis as u64});
            respond((StatusCode::OK, Json(json!({"ok": true, "data": data}))).into_response(), audit_failed)
        }
        Err(e) if e.refusal => {
            let message = if e.message == READONLY_MESSAGE { e.message.clone() } else { format!("Connection is readonly — the database refused a write: {}", e.message) };
            let audit_failed = entry("blocked", Some(&message), None, None);
            respond(error(StatusCode::FORBIDDEN, &message), audit_failed)
        }
        Err(e) => {
            let audit_failed = entry("error", Some(&e.message), None, None);
            respond(error(StatusCode::INTERNAL_SERVER_ERROR, &e.message), audit_failed)
        }
    }
}

pub(super) fn json_error(body: &[u8], e: &serde_json::Error) -> String {
    if body.iter().all(u8::is_ascii_whitespace) {
        "Unexpected end of JSON input".into()
    } else {
        format!("JSON Parse error: {e}")
    }
}

/// `POST /connections/:id/query/script` — NDJSON events as each statement ends.
pub(super) async fn script(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>, headers: HeaderMap, body: Bytes) -> Result<Response, Failure> {
    let started = Instant::now();
    let r = match ready(&s, id, &q, true).await {
        Ok(r) => r,
        Err(resp) => return Ok(resp),
    };
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let Some(sql) = body["sql"].as_str().filter(|s| !sqlsplit::js_trim(s).is_empty()).map(str::to_string) else {
        return Ok(error(StatusCode::BAD_REQUEST, "sql is required"));
    };
    let Some(run_id) = body["runId"].as_str().filter(|id| valid_run_id(id)).map(str::to_string) else {
        return Ok(error(StatusCode::BAD_REQUEST, "runId is required: letters, digits, - and _"));
    };
    let explain = body["explain"] == true;
    let dialect = dialect_of(&r);
    let statements = sqlsplit::split_sql_script(&sql, dialect, LexOptions::default());
    if statements.is_empty() {
        return Ok(error(StatusCode::BAD_REQUEST, "The script has no statements to run"));
    }
    let operation = if statements.len() > 1 { "script" } else { operation_of(&statements[0].sql, dialect) };
    // "Run with write access (once)": a readonly connection's run made writable, PPM's password typed again.
    let write_once = !body["writeOnce"].is_null() && body["writeOnce"] != false && r.readonly;
    let mut params = serde_json::Map::new();
    if let Some(d) = database_param(&q) {
        params.insert("database".into(), d);
    }
    if explain {
        params.insert("explain".into(), json!(true));
    }
    if write_once {
        params.insert("writeOnce".into(), json!(true));
    }
    let params = (!params.is_empty()).then(|| Value::Object(params));
    let caller = Caller::of(&headers);
    let home = s.home.clone();
    let blocked = |message: &str| -> Option<String> {
        log(&home, &r, &caller, &Entry { sql: &sql, source: "editor", operation, params: params.clone(), status: "blocked", error: Some(message), count: None, duration: started.elapsed().as_millis(), result: None })
    };
    let refused = |status: StatusCode, message: &str, failed: Option<String>| {
        let mut response = error(status, message);
        if let Some(v) = failed.and_then(|m| audit::audit_error_header(&Failure(StatusCode::OK, m))) {
            response.headers_mut().insert("x-ppm-audit-error", v);
        }
        response
    };
    if write_once {
        let required = crate::api::auth_enabled(&s).await;
        if let Some((status, message)) = ppm_password::refusal_when(body["writeOnce"].get("password"), &s.token.get(), required) {
            let message = if status == 429 { message } else { WRONG_PASSWORD.to_string() };
            let failed = blocked(&message);
            return Ok(refused(StatusCode::from_u16(status).unwrap_or(StatusCode::FORBIDDEN), &message, failed));
        }
    } else if r.readonly && !is_read_only_query(&sql, dialect) {
        let failed = blocked(READONLY_MESSAGE);
        return Ok(refused(StatusCode::FORBIDDEN, READONLY_MESSAGE, failed));
    }

    let key = format!("{}\n{}", r.id, run_id);
    let control = Arc::new(Control::default());
    let taken = runs(|m| {
        if m.contains_key(&key) {
            false
        } else {
            m.insert(key.clone(), control.clone());
            true
        }
    });
    if !taken {
        return Ok(error(StatusCode::CONFLICT, "A run with this id is already in progress"));
    }
    let timeout_ms = query_timeout_ms(&r.cfg);
    // Registered before the session opens, so a Stop pressed while it connects is not lost.
    let session = match QuerySession::open(&r.cfg, r.readonly && !write_once).await {
        Ok(session) => session,
        Err(e) => {
            runs(|m| m.remove(&key));
            let failed = log(&home, &r, &caller, &Entry { sql: &sql, source: "editor", operation, params: params.clone(), status: "error", error: Some(&e.message), count: None, duration: started.elapsed().as_millis(), result: None });
            return Ok(refused(StatusCode::INTERNAL_SERVER_ERROR, &e.message, failed));
        }
    };
    let (tx, rx) = mpsc::unbounded_channel::<Bytes>();
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
    // The browser closed the tab or lost its connection: nobody is left to read the rest.
    {
        let tx = tx.clone();
        let control = control.clone();
        tokio::spawn(async move {
            tokio::select! { _ = tx.closed() => control.stop(), _ = done_rx => {} }
        });
    }
    let options = script_run::Options { sql: sql.clone(), dialect, max_rows: row_limit(body.get("maxRows")), continue_on_error: body["continueOnError"] == true, explain, timeout_ms };
    let subject_id = r.id;
    let subject_name = r.name.clone();
    let subject_kind = r.kind.clone();
    tokio::spawn(async move {
        let emit = |event: Value| {
            let mut line = event.to_string();
            line.push('\n');
            let _ = tx.send(Bytes::from(line));
        };
        let summary = script_run::execute(options, control, session, emit).await;
        runs(|m| m.remove(&key));
        let last = summary.last.as_ref().map(|(cols, rows)| json!({"columns": cols.iter().map(|c| json!({"name": c.name, "type": c.type_name})).collect::<Vec<_>>(), "rows": rows}));
        let subject = Subject { id: Some(subject_id), name: &subject_name, db_type: &subject_kind };
        let entry = Entry { sql: &sql, source: "editor", operation, params, status: summary.status, error: summary.error.as_deref(), count: Some(summary.row_count), duration: started.elapsed().as_millis(), result: last.as_ref() };
        let _ = tokio::task::block_in_place(|| audit::insert(&home, &subject, &caller, &entry));
        let _ = done_tx.send(());
    });
    let stream = futures_util::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|bytes| (Ok::<_, Infallible>(bytes), rx)) });
    Ok((
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/x-ndjson"), (header::CACHE_CONTROL, "no-store"), (header::X_CONTENT_TYPE_OPTIONS, "nosniff")],
        Body::from_stream(stream),
    )
        .into_response())
}

/// `POST /connections/:id/query/cancel` — a run that has ended already is no error.
pub(super) async fn cancel(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>, body: Bytes) -> Result<Response, Failure> {
    let r = match ready(&s, id, &q, false).await {
        Ok(r) => r,
        Err(resp) => return Ok(resp),
    };
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let Some(run_id) = body["runId"].as_str().filter(|id| valid_run_id(id)) else {
        return Ok(error(StatusCode::BAD_REQUEST, "runId is required"));
    };
    let control = runs(|m| m.get(&format!("{}\n{}", r.id, run_id)).cloned());
    if let Some(control) = &control {
        control.stop();
    }
    Ok((StatusCode::OK, Json(json!({"ok": true, "data": {"stopped": control.is_some()}}))).into_response())
}
