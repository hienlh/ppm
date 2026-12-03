//! `POST /connections/:id/query/script` and `/query/cancel` on a SQLite file or a saved SQLite connection: the pinned
//! `database-query.ts` with `openQuerySession` of `sqlite.service.ts`. The run, its events and its audit are the ones of
//! PostgreSQL / MySQL; only the session differs.
use super::{
    audit::{self, Caller, Entry, Subject},
    ppm_password,
    query_routes::{database_param, error, operation_of, row_limit, runs, valid_run_id},
    query_session::QuerySession,
    readonly::{is_read_only_query, READONLY_MESSAGE},
    script_run::{self, Control},
    sqlite_target::Target,
    sqlsplit::{self, Dialect, LexOptions},
    *,
};
use axum::{
    body::{Body, Bytes},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use std::{convert::Infallible, sync::Arc, time::Instant};
use tokio::sync::mpsc;

const WRONG_PASSWORD: &str = "Wrong password";

/// The run table's key (`runKey`): a file by its path, a saved connection by id.
fn key_of(t: &Target, run_id: &str) -> String {
    let subject = t.subject();
    match subject.id {
        Some(id) => format!("{id}\n{run_id}"),
        None => format!("file:{}\n{run_id}", subject.name),
    }
}

pub(super) async fn script(s: Server, q: Params, t: Target, headers: HeaderMap, body: Bytes) -> Result<Response, Failure> {
    let started = Instant::now();
    let body: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => Value::Null,
    };
    let Some(sql) = body["sql"].as_str().filter(|s| !sqlsplit::js_trim(s).is_empty()).map(str::to_string) else {
        return Ok(error(StatusCode::BAD_REQUEST, "sql is required"));
    };
    let Some(run_id) = body["runId"].as_str().filter(|id| valid_run_id(id)).map(str::to_string) else {
        return Ok(error(StatusCode::BAD_REQUEST, "runId is required: letters, digits, - and _"));
    };
    let explain = body["explain"] == true;
    let statements = sqlsplit::split_sql_script(&sql, Dialect::Sqlite, LexOptions::default());
    if statements.is_empty() {
        return Ok(error(StatusCode::BAD_REQUEST, "The script has no statements to run"));
    }
    let operation = if statements.len() > 1 {
        "script"
    } else {
        operation_of(&statements[0].sql, Dialect::Sqlite)
    };
    // "Run with write access (once)" belongs to a saved connection, never to a file.
    let write_once = !body["writeOnce"].is_null() && body["writeOnce"] != false && t.readonly && t.saved.is_some();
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
    let (subject_id, subject_name) = {
        let subject = t.subject();
        (subject.id, subject.name.to_owned())
    };
    let log = |entry: &Entry| -> Option<String> {
        let subject = Subject { id: subject_id, name: &subject_name, db_type: "sqlite" };
        audit::insert(&home, &subject, &caller, entry).err().map(|f| f.1)
    };
    let refused = |status: StatusCode, message: &str, failed: Option<String>| {
        let mut response = error(status, message);
        if let Some(v) = failed.and_then(|m| audit::audit_error_header(&Failure(StatusCode::OK, m))) {
            response.headers_mut().insert("x-ppm-audit-error", v);
        }
        response
    };
    let blocked = |message: &str| log(&Entry { sql: &sql, source: "editor", operation, params: params.clone(), status: "blocked", error: Some(message), count: None, duration: started.elapsed().as_millis(), result: None });
    if write_once {
        let required = crate::api::auth_enabled(&s).await;
        if let Some((status, message)) = ppm_password::refusal_when(body["writeOnce"].get("password"), &s.token.get(), required) {
            let message = if status == 429 { message } else { WRONG_PASSWORD.to_string() };
            let failed = blocked(&message);
            return Ok(refused(StatusCode::from_u16(status).unwrap_or(StatusCode::FORBIDDEN), &message, failed));
        }
    } else if t.readonly && !is_read_only_query(&sql, Dialect::Sqlite) {
        let failed = blocked(READONLY_MESSAGE);
        return Ok(refused(StatusCode::FORBIDDEN, READONLY_MESSAGE, failed));
    }

    let key = key_of(&t, &run_id);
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
    let readonly = t.readonly && !write_once;
    let opened = tokio::task::block_in_place(|| t.open_as(readonly, !write_once).map_err(|f| f.1).and_then(|db| QuerySession::open_sqlite(db, readonly, t.row_cap()).map_err(|e| Failure::from(e).1)));
    let session = match opened {
        Ok(session) => session,
        Err(message) => {
            runs(|m| m.remove(&key));
            let failed = log(&Entry { sql: &sql, source: "editor", operation, params: params.clone(), status: "error", error: Some(&message), count: None, duration: started.elapsed().as_millis(), result: None });
            return Ok(refused(StatusCode::INTERNAL_SERVER_ERROR, &message, failed));
        }
    };
    let (tx, rx) = mpsc::unbounded_channel::<Bytes>();
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
    {
        let tx = tx.clone();
        let control = control.clone();
        tokio::spawn(async move {
            tokio::select! { _ = tx.closed() => control.stop(), _ = done_rx => {} }
        });
    }
    let options = script_run::Options { sql: sql.clone(), dialect: Dialect::Sqlite, max_rows: row_limit(body.get("maxRows")), continue_on_error: body["continueOnError"] == true, explain, timeout_ms: None };
    tokio::spawn(async move {
        let emit = |event: Value| {
            let mut line = event.to_string();
            line.push('\n');
            let _ = tx.send(Bytes::from(line));
        };
        let summary = script_run::execute(options, control, session, emit).await;
        runs(|m| m.remove(&key));
        let last = summary.last.as_ref().map(|(cols, rows)| json!({"columns": cols.iter().map(|c| json!({"name": c.name, "type": c.type_name})).collect::<Vec<_>>(), "rows": rows}));
        let subject = Subject { id: subject_id, name: &subject_name, db_type: "sqlite" };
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

pub(super) fn cancel(t: &Target, body: &Bytes) -> Response {
    let body: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let Some(run_id) = body["runId"].as_str().filter(|id| valid_run_id(id)) else {
        return error(StatusCode::BAD_REQUEST, "runId is required");
    };
    let control = runs(|m| m.get(&key_of(t, run_id)).cloned());
    if let Some(control) = &control {
        control.stop();
    }
    (StatusCode::OK, Json(json!({"ok": true, "data": {"stopped": control.is_some()}}))).into_response()
}
