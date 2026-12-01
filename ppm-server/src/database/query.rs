use super::{
    audit::Subject,
    readonly::{is_read_only_query, READONLY_MESSAGE},
    sqlite_target::Target,
    sqlsplit::Dialect,
    *,
};
use super::server_routes::refuse;
use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use std::time::Instant;

pub(super) fn cell(value: ValueRef<'_>) -> Value {
    match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(n) if n.unsigned_abs() > 9_007_199_254_740_991 => json!(n.to_string()),
        ValueRef::Integer(n) => json!(n),
        ValueRef::Real(n) if n.is_infinite() => json!(if n.is_sign_positive() {
            "Infinity"
        } else {
            "-Infinity"
        }),
        ValueRef::Real(n) => json!(n),
        ValueRef::Text(s) => json!(String::from_utf8_lossy(s)),
        ValueRef::Blob(b) => {
            let mut value =
                json!({"$binary":STANDARD.encode(&b[..b.len().min(65536)]),"size":b.len()});
            if b.len() > 65536 {
                value["truncated"] = json!(true);
            }
            value
        }
    }
}

/// `POST /connections/:id/query` on a SQLite file or a saved SQLite connection (`runConnectionQuery`): a read-only connection
/// refuses anything that is not a plain read before the file is touched and again through SQLite itself.
pub(super) async fn execute(
    s: Server,
    t: Target,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, Failure> {
    let home = s.home.clone();
    let body: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return Ok(refuse(StatusCode::INTERNAL_SERVER_ERROR, &super::query_routes::json_error(&body, &e))),
    };
    let Some(sql) = body["sql"].as_str().filter(|s| !s.is_empty()).map(str::to_owned) else {
        return Ok(refuse(StatusCode::BAD_REQUEST, "sql is required"));
    };
    let source = if body["source"] == "filter" { "filter" } else { "editor" };
    if t.readonly && !is_read_only_query(&sql, Dialect::Sqlite) {
        let mut response = refuse(StatusCode::FORBIDDEN, READONLY_MESSAGE);
        let started = Instant::now();
        let name = t.subject().name.to_owned();
        let subject = Subject { id: t.subject().id, name: &name, db_type: "sqlite" };
        audit::record(&home, &subject, &headers, audit::Entry {
            sql: &sql, source, operation: audit::operation(&sql), params: None, status: "blocked",
            error: Some(READONLY_MESSAGE), count: None, duration: started.elapsed().as_millis(), result: None,
        }, &mut response);
        return Ok(response);
    }
    super::sqlite_target::with_file(t, false, move |db, t| {
        db.execute_batch("PRAGMA foreign_keys=ON")?;
        db.authorizer(Some(|ctx: AuthContext<'_>| match ctx.action {
            AuthAction::Attach { .. } | AuthAction::Detach { .. } => Authorization::Deny,
            _ => Authorization::Allow,
        }))?;
        let started = Instant::now();
        let cap = t.row_cap().unwrap_or(usize::MAX);
        let journal_mode = sql.trim_start().to_ascii_lowercase().starts_with("pragma journal_mode");
        let run = || -> Result<Value, Failure> {
            let (mut stmt, more) = super::sqlite_run::prepare_first(db, &sql)?;
            let mut columns: Vec<_> = stmt.columns().map(|col| json!({"name":col.name(),"type":col.decl_type().unwrap_or("")})).collect();
            let mut rows = Vec::new();
            let select = !columns.is_empty();
            let mut truncated = false;
            let changed = if select {
                let mut cursor = stmt.raw_query();
                while let Some(row) = cursor.next()? {
                    if rows.len() == cap {
                        truncated = true;
                        break;
                    }
                    let mut values = Vec::with_capacity(columns.len());
                    for (i, column) in columns.iter_mut().enumerate() {
                        let v = row.get_ref(i)?;
                        // bun:sqlite reports no type for `PRAGMA journal_mode`, whatever the value is.
                        if rows.is_empty() && column["type"] == "" && !journal_mode {
                            column["type"] = json!(match v {
                                ValueRef::Null => "NULL",
                                ValueRef::Integer(_) => "INTEGER",
                                ValueRef::Real(_) => "FLOAT",
                                ValueRef::Text(_) => "TEXT",
                                ValueRef::Blob(_) => "BLOB",
                            });
                        }
                        values.push(cell(v));
                    }
                    rows.push(values);
                }
                0
            } else {
                let before = db.total_changes();
                if more {
                    // A first statement that returns no rows: `run` executes every statement in the text.
                    drop(stmt);
                    db.execute_batch(&sql)?;
                } else {
                    stmt.raw_execute()?;
                }
                (db.total_changes() - before) as usize
            };
            let mut data = json!({"columns":columns,"rows":rows,"rowsAffected":changed,"changeType":if select {"select"} else {"modify"},"executionTimeMs":started.elapsed().as_millis()});
            if truncated {
                data["truncated"] = json!(true);
            }
            Ok(data)
        };
        let outcome = run();
        let read_only_refused = matches!(&outcome, Err(e) if e.1.contains("readonly database"));
        let error = outcome.as_ref().err().map(|e| e.1.as_str());
        let data = outcome.as_ref().ok();
        let attach_refused = matches!(&outcome, Err(e) if e.1 == "not authorized");
        let blocked_message = error.filter(|_| read_only_refused).map(|m| format!("Connection is readonly — the database refused a write: {m}"));
        let mut response = match &outcome {
            Ok(v) => api::ok(v.clone()).into_response(),
            Err(_) if blocked_message.is_some() => refuse(StatusCode::FORBIDDEN, blocked_message.as_deref().unwrap_or("")),
            Err(e) if e.1 == "not authorized" => (StatusCode::BAD_REQUEST, Json(json!({"ok":false,"error":"ATTACH and DETACH are not allowed","code":"EINVAL"}))).into_response(),
            Err(e) => Failure(e.0, e.1.clone()).into_response(),
        };
        let status = if blocked_message.is_some() { "blocked" } else if error.is_some() { "error" } else { "ok" };
        let name = t.file_name(db).to_owned();
        let subject = Subject { id: t.subject().id, name: &name, db_type: "sqlite" };
        audit::record(&home, &subject, &headers, audit::Entry {
            sql: &sql, source, operation: audit::operation(&sql), params: None, status,
            error: blocked_message.as_deref().or(if attach_refused { Some("ATTACH and DETACH are not allowed") } else { error }),
            count: data.and_then(|v| if v["changeType"] == "select" { Some(v["rows"].as_array()?.len() as u64) } else { v["rowsAffected"].as_u64() }),
            duration: started.elapsed().as_millis(), result: data,
        }, &mut response);
        Ok(response)
    })
    .await
}
