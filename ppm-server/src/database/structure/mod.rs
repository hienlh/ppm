mod model;
mod objects;
mod rebuild;
use super::{
    audit, driver,
    grid::Dialect,
    introspect_routes::{self, Ready},
    sqlite_catalog, sqlite_target, Params,
};
use crate::{
    api::{self, Failure},
    Server,
};
use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use objects::Plan;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

fn error(status: StatusCode, msg: impl Into<String>) -> Failure {
    Failure(status, msg.into())
}
fn server(msg: impl Into<String>) -> Failure {
    error(StatusCode::INTERNAL_SERVER_ERROR, msg)
}
fn required<'a>(v: &'a Value, key: &str) -> Result<&'a str, Failure> {
    let value = v[key]
        .as_str()
        .ok_or_else(|| api::bad(format!("change.{key} must be a string")))?;
    if value.trim().is_empty() {
        return Err(api::bad(format!("change.{key} is required")));
    }
    Ok(value)
}
async fn lookup(r: &Ready, schema: Option<&str>, table: &str) -> Result<Option<Value>, Failure> {
    if let Some(target) = r.sqlite.clone() {
        let table = table.to_owned();
        return tokio::task::spawn_blocking(move || {
            sqlite_catalog::get_structure(&target.open(true)?, &table).map_err(Failure::from)
        })
        .await
        .map_err(|e| server(e.to_string()))?;
    }
    tokio::time::timeout(Duration::from_secs(30), async {
        let session = driver::connect(&r.cfg, r.readonly)
            .await
            .map_err(|e| server(e.message))?;
        introspect_routes::structure_of(session, schema, table)
            .await
            .map_err(server)
    })
    .await
    .map_err(|_| server("Structure request timed out"))?
}
struct ApplyError(Failure, Option<Value>);

impl From<Failure> for ApplyError {
    fn from(e: Failure) -> Self {
        Self(e, None)
    }
}

fn failed(
    statements: &[String],
    at: Option<usize>,
    reason: String,
    mysql: bool,
    readonly: bool,
) -> ApplyError {
    let total = statements.len();
    let applied = if mysql { at.unwrap_or(0) } else { 0 };
    let message = if let Some(i) = at {
        let prefix = format!("Statement {} of {total} failed: {reason}.", i + 1);
        if mysql {
            let before = match applied {
                0 => "Nothing before it ran".into(),
                1 => "The statement before it stays applied, since MySQL commits each DDL statement".into(),
                n => format!("The {n} statements before it stay applied, since MySQL commits each DDL statement"),
            };
            let after = match total - i - 1 {
                0 => "it was the last one".into(),
                1 => "the one after it did not run".into(),
                n => format!("the {n} after it did not run"),
            };
            format!("{prefix} {before}; {after}.")
        } else {
            format!("{prefix} Nothing was saved.")
        }
    } else {
        format!("The commit failed: {reason}. Nothing was saved.")
    };
    let data = json!({"statement":at.map_or("COMMIT", |i| &statements[i]), "index":at.map_or(-1, |i| i as i64),"applied":applied,"total":total});
    ApplyError(
        error(
            if readonly {
                StatusCode::FORBIDDEN
            } else {
                StatusCode::BAD_REQUEST
            },
            message,
        ),
        Some(data),
    )
}

async fn execute(r: &Ready, plan: &Plan) -> Result<(), ApplyError> {
    if let Some(target) = r.sqlite.clone() {
        let statements = plan.statements.clone();
        let rebuilt = plan.rebuild.clone();
        return tokio::task::spawn_blocking(move || {
            let mut db = target.open(false)?;
            if let Some(table) = rebuilt {
                return rebuild::apply(&mut db, &table, &statements);
            }
            let tx = db
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(Failure::from)?;
            let failure = |e: rusqlite::Error, at| {
                let readonly = e.sqlite_error_code() == Some(rusqlite::ErrorCode::ReadOnly);
                failed(&statements, at, Failure::from(e).1, false, readonly)
            };
            for (i, sql) in statements.iter().enumerate() {
                tx.execute(sql, []).map_err(|e| failure(e, Some(i)))?;
            }
            tx.commit().map_err(|e| failure(e, None))
        })
        .await
        .map_err(|e| server(e.to_string()))?;
    }
    match driver::connect(&r.cfg, false)
        .await
        .map_err(|e| server(e.message))?
    {
        driver::Session::Pg(mut client) => {
            let tx = client
                .transaction()
                .await
                .map_err(|e| server(e.to_string()))?;
            let failure = |e: tokio_postgres::Error, at| {
                let db = e.as_db_error();
                let mut reason = driver::pg_error(&e, "").message;
                if let Some(detail) = db
                    .and_then(|d| d.detail())
                    .map(str::trim)
                    .filter(|d| !d.is_empty())
                {
                    reason.push_str(". ");
                    reason.push_str(detail);
                }
                failed(
                    &plan.statements,
                    at,
                    reason,
                    false,
                    db.is_some_and(|d| d.code().code() == "25006"),
                )
            };
            for (i, sql) in plan.statements.iter().enumerate() {
                tx.execute(sql, &[])
                    .await
                    .map_err(|e| failure(e, Some(i)))?;
            }
            tx.commit().await.map_err(|e| failure(e, None))
        }
        driver::Session::My(mut client) => {
            use mysql_async::prelude::Queryable;
            for (i, sql) in plan.statements.iter().enumerate() {
                client.query_drop(sql).await.map_err(|e| {
                    let err = driver::my_error(&e, "");
                    failed(
                        &plan.statements,
                        Some(i),
                        err.message,
                        true,
                        err.sqlstate.as_deref() == Some("25006"),
                    )
                })?;
            }
            let _ = client.disconnect().await;
            Ok(())
        }
    }
}
async fn route(
    s: Server,
    id: String,
    q: Params,
    headers: HeaderMap,
    body: Bytes,
    apply: bool,
) -> Result<Response, Failure> {
    let r = match sqlite_target::resolve(&s, &id, &q, false).await {
        Err(response) => return Ok(response),
        Ok(Some(t)) => Ready::of_sqlite(t),
        Ok(None) => match introspect_routes::ready(&s, id, &q, true).await {
            Ok(r) => r,
            Err(response) => return Ok(response),
        },
    };
    const READONLY: &str =
        "Connection is readonly — changing the structure is disabled. Change this in PPM web UI.";
    if r.readonly && !apply {
        return Err(error(StatusCode::FORBIDDEN, READONLY));
    }
    let request: Value =
        serde_json::from_slice(&body).map_err(|_| api::bad("Request body must be JSON"))?;
    if !request.is_object() {
        return Err(api::bad("request must be an object"));
    }
    let change = &request["change"];
    if !change.is_object() {
        return Err(api::bad("change must be an object"));
    }
    let kind = change["kind"].as_str().unwrap_or("");
    match kind {
        "alter" | "create" | "backup-table" | "drop-table" | "truncate-table" | "rename-table"
        | "rename-column" | "drop-column" => {}
        _ => return Err(api::bad("change.kind is not a structure change PPM knows")),
    }
    let source = if kind == "alter" {
        model::validate(&change["base"], "change.base").map_err(api::bad)?;
        model::validate(&change["current"], "change.current").map_err(api::bad)?;
        &change["base"]
    } else if kind == "create" {
        model::validate(&change["current"], "change.current").map_err(api::bad)?;
        &change["current"]
    } else {
        change
    };
    let schema = match source.get("schema") {
        None | Some(Value::Null) => None,
        Some(Value::String(v)) => Some(v.as_str()),
        _ => return Err(api::bad("change.schema must be a string")),
    };
    let table = if matches!(kind, "create" | "alter") {
        source["name"].as_str().unwrap()
    } else {
        required(change, "table")?
    };
    let column = if matches!(kind, "rename-column" | "drop-column") {
        Some(required(change, "column")?)
    } else {
        None
    };
    let new = if matches!(kind, "backup-table" | "rename-table" | "rename-column") {
        required(change, "newName")?.trim()
    } else {
        ""
    };
    if request
        .get("allowRecreate")
        .is_some_and(|v| !v.is_boolean())
    {
        return Err(api::bad("allowRecreate must be true or false"));
    }
    if request.get("sql").is_some_and(|v| !v.is_string()) {
        return Err(api::bad("sql must be a string"));
    }
    let started = Instant::now();
    let dialect = Dialect {
        postgres: r.postgres,
        sqlite: r.sqlite.is_some(),
    };
    let qualify = |name: &str| {
        schema
            .filter(|s| !s.is_empty())
            .map_or_else(|| name.to_owned(), |s| format!("{s}.{name}"))
    };
    let prepare = async {
        if kind=="create" {
            let plan=model::create(dialect,source).map_err(api::bad)?;
            if lookup(&r,schema,table).await?.is_some(){
                return Err(error(StatusCode::CONFLICT,format!("There is already a table or view named {}",qualify(table))));
            }
            return Ok(plan);
        }
        let live = lookup(&r, schema, table).await?.ok_or_else(|| {
            error(
                StatusCode::NOT_FOUND,
                format!("Table {} not found", qualify(table)),
            )
        })?;
        if live["kind"] != "table" {
            return Err(api::bad(format!(
                "{} is a {}, not a table",
                qualify(table),
                if live["kind"] == "foreign" {
                    "foreign table"
                } else {
                    "view"
                }
            )));
        }
        if kind=="alter"{
            if model::canonical(source)!=model::from_live(&live,dialect){
                return Err(error(StatusCode::CONFLICT,format!("{} has changed since the editor read it. Reload the structure and make the change again.",qualify(table))));
            }
            if let Some(target)=r.sqlite.clone(){
                if let Some(reason)=rebuild::reason(source,&change["current"]){
                    let base=source.clone();let current=change["current"].clone();
                    return tokio::task::spawn_blocking(move||rebuild::plan(&mut target.open(false)?,&base,&current,reason)).await.map_err(|e|server(e.to_string()))?;
                }
            }
            return model::alter(dialect,source,&change["current"],&live).map_err(api::bad);
        }
        if let Some(column) = column {
            let columns = live["columns"].as_array().ok_or_else(||server("Expected table columns"))?;
            if !columns.iter().any(|c|c["name"].as_str()==Some(column)) {
                return Err(error(StatusCode::NOT_FOUND,format!("Column {column} not found in {}",qualify(table))));
            }
            if kind=="rename-column" {
                if new==column { return Err(api::bad(format!("{column} already has that name"))); }
                if columns.iter().filter_map(|c|c["name"].as_str()).any(|name|name!=column && (name==new || (!dialect.postgres && name.eq_ignore_ascii_case(new)))) {
                    return Err(api::bad(format!("There is already a column named {new}")));
                }
            } else if columns.len()==1 {
                return Err(api::bad("A table needs at least one column"));
            }
            let base=model::from_live(&live,dialect);
            let current=model::column_change(&base,column,(kind=="rename-column").then_some(new));
            if let Some(target)=r.sqlite.clone(){
                if let Some(reason)=rebuild::reason(&base,&current){
                    return tokio::task::spawn_blocking(move||rebuild::plan(&mut target.open(false)?,&base,&current,reason)).await.map_err(|e|server(e.to_string()))?;
                }
            }
            return model::alter(dialect,&base,&current,&live).map_err(api::bad);
        }
        if kind=="backup-table" {
            if lookup(&r,schema,new).await?.is_some(){return Err(error(StatusCode::CONFLICT,format!("There is already a table or view named {}",qualify(new))))}
            return model::backup(dialect,&live,new).map_err(api::bad);
        }
        if kind == "rename-table" {
            let old = live["name"].as_str().unwrap_or(table);
            if new == old {
                return Err(api::bad(format!("{old} already has that name")));
            }
            if (dialect.postgres || new.to_lowercase() != old.to_lowercase())
                && lookup(&r, schema, new).await?.is_some()
            {
                return Err(error(
                    StatusCode::CONFLICT,
                    format!("There is already a table or view named {}", qualify(new)),
                ));
            }
        }
        objects::table_command(dialect, &live, kind, new).map_err(api::bad)
    }
    .await;
    let mut params = json!({"schema":schema,"kind":kind,"table":table});
    if let Some(col) = column {
        params["column"] = json!(col)
    }
    if prepare.as_ref().is_ok_and(|p| p.rebuild.is_some()) && apply && !r.readonly {
        params["recreate"] = json!(true)
    }
    if let Some(v) = change.get("newName") {
        params["newName"] = v.clone();
    }
    if let Some(d) = q.get("database").filter(|s| !s.is_empty()) {
        params["database"] = json!(d);
    }
    let caller = audit::Caller::of(&headers);
    let log = |sql: &str, status: &str, message: Option<&str>, steps: usize| {
        audit::insert(
            &s.home,
            &r.subject(),
            &caller,
            &audit::Entry {
                sql,
                params: Some(params.clone()),
                source: "structure",
                operation: if steps == 1 {
                    audit::operation(sql)
                } else {
                    "script"
                },
                status,
                error: message,
                count: None,
                result: None,
                duration: started.elapsed().as_millis(),
            },
        )
    };
    let script = |plan: &Plan| {
        plan.statements
            .iter()
            .map(|s| {
                if s.starts_with("--") {
                    s.clone()
                } else {
                    format!("{s};")
                }
            })
            .collect::<Vec<_>>()
    };
    if r.readonly {
        let (attempt, n) = prepare
            .as_ref()
            .map(|p| (script(p).join("\n"), p.statements.len()))
            .unwrap_or_else(|_| (format!("-- {kind} {}", qualify(table)), 1));
        log(&attempt, "blocked", Some(READONLY), n)?;
        return Err(error(StatusCode::FORBIDDEN, READONLY));
    }
    let plan = prepare?;
    let statements = script(&plan);
    let sql = statements.join("\n");
    let preview = json!({"sql":sql,"statements":statements.iter().map(|s|match s.as_str(){
        "PRAGMA foreign_keys = OFF;"=>json!({"sql":s,"phase":"before"}),"PRAGMA foreign_keys = ON;"=>json!({"sql":s,"phase":"after"}),_=>json!({"sql":s})
    }).collect::<Vec<_>>(),"transactional":dialect.postgres||dialect.sqlite,"recreate":plan.rebuild.is_some(),"warnings":plan.warnings});
    if !apply {
        return Ok(api::ok(preview).into_response());
    }
    if request["sql"].as_str().is_some_and(|v| v != sql) {
        return Ok((StatusCode::CONFLICT,Json(json!({"ok":false,"error":"The table has changed since this script was made. Review the new script and save again.","data":preview}))).into_response());
    }
    if plan.rebuild.is_some() && request["allowRecreate"] != true {
        return Err(api::bad(
            "This change rebuilds the table. Tick Allow recreate to run it.",
        ));
    }
    if plan.statements.is_empty() {
        return Ok(api::ok(json!({"executionTimeMs":0})).into_response());
    }
    let began = Instant::now();
    if let Err(ApplyError(e, data)) = execute(&r, &plan).await {
        log(
            &sql,
            if e.0 == StatusCode::FORBIDDEN {
                "blocked"
            } else {
                "error"
            },
            Some(&e.1),
            statements.len(),
        )?;
        return match data {
            Some(data) => {
                Ok((e.0, Json(json!({"ok":false,"error":e.1,"data":data}))).into_response())
            }
            None => Err(e),
        };
    }
    let ms = began.elapsed().as_millis();
    log(&sql, "ok", None, statements.len())?;
    Ok(api::ok(json!({"executionTimeMs":ms})).into_response())
}
pub(super) async fn preview(
    State(s): State<Server>,
    Path(id): Path<String>,
    Query(q): Query<Params>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, Failure> {
    route(s, id, q, headers, body, false).await
}
pub(super) async fn apply(
    State(s): State<Server>,
    Path(id): Path<String>,
    Query(q): Query<Params>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, Failure> {
    route(s, id, q, headers, body, true).await
}
