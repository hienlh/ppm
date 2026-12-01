//! Saving grid edits on a saved PostgreSQL / MySQL connection: `POST /changeset/preview`, `POST /changeset/apply` and the older
//! one-change endpoints (`PUT /cell`, `DELETE /row`, `POST /rows/delete`, `POST /row`), which run as changesets. What the pinned
//! `database-changeset.ts`, `changeset.service.ts` and the two adapters' `applyChangeset` answer, audited as they audit.
use super::{
    audit::{self, Caller, Entry},
    catalog_my, catalog_pg,
    cs_build::{self, Built, CsTable, Fk, Param, Stmt, StmtKind, ValidChangeset},
    grid::{Dialect, GridColumn, Kind},
    grid_routes::{close, load_table, my_err, my_param, open, pg_err, Conn, DbErr, Fail},
    introspect_routes::{ready, Ready},
    ovalue::{OMap, OValue},
    rows::pg_literal,
    server_routes::refuse,
    *,
};
use axum::{
    body::Bytes,
    extract::Path as Param_,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use mysql_async::{prelude::Queryable, Params as MyParams, Value as MyValue};
use std::time::Instant;
use tokio_postgres::{types::Type, SimpleQueryMessage};

pub(super) const READONLY_SAVE: &str = "Connection is readonly — saving changes is disabled. Change this in PPM web UI.";
const READ_ONLY_SQL_TRANSACTION: &str = "25006";
const ISOLATION_LEVELS: [&str; 4] = ["READ UNCOMMITTED", "READ COMMITTED", "REPEATABLE READ", "SERIALIZABLE"];

fn dialect_of(r: &Ready) -> Dialect {
    Dialect { postgres: r.postgres, sqlite: r.sqlite.is_some() }
}
fn default_schema(r: &Ready) -> Option<&'static str> {
    r.postgres.then_some("public")
}
fn database_param(q: &Params) -> Option<Value> {
    q.get("database").filter(|d| !d.is_empty()).map(|d| json!(d))
}

// ---- running a changeset ---------------------------------------------------------------------------------------

/// A statement of an applied changeset failed, or hit a number of rows other than one; nothing was written.
struct StatementError {
    /// Position in the statement list; none when the COMMIT itself failed (a deferred constraint).
    index: Option<usize>,
    db: Option<DbErr>,
    affected: Option<u64>,
}
enum Applied {
    Counts(Vec<u64>),
    Statement(StatementError),
    Other(DbErr),
}

fn isolation(r: &Ready) -> Result<Option<String>, DbErr> {
    let Some(level) = r.cfg.isolation().filter(|l| !l.is_empty()) else { return Ok(None) };
    let upper = level.to_uppercase();
    if ISOLATION_LEVELS.contains(&upper.as_str()) {
        Ok(Some(upper))
    } else {
        Err(DbErr { message: format!("Unknown isolation level \"{level}\" — use {}", ISOLATION_LEVELS.join(", ")), state: String::new(), errno: 0 })
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A parameter as postgres.js sends it for the type the server described, written as a literal of that text.
fn pg_literal_for(oid: u32, p: &Param) -> String {
    if *p == Param::Null {
        return "NULL".into();
    }
    let as_text = |p: &Param| match p {
        Param::Str(s) => s.clone(),
        Param::Num(n) => super::grid::js_number(n),
        Param::Bool(b) => b.to_string(),
        Param::Bytes(b) => b.iter().map(u8::to_string).collect::<Vec<_>>().join(","),
        Param::Other(OValue::Array(a)) => cs_build::pg_array_text(a),
        Param::Other(v) => v.stringify(),
        Param::Null => String::new(),
    };
    let text = match oid {
        16 => if *p == Param::Bool(true) { "t".to_string() } else { "f".to_string() },
        114 | 3802 => match p {
            Param::Str(s) => Value::String(s.clone()).to_string(),
            Param::Other(v) => v.stringify(),
            other => as_text(other),
        },
        17 => match p {
            Param::Bytes(b) => format!("\\x{}", hex(b)),
            other => format!("\\x{}", hex(as_text(other).as_bytes())),
        },
        _ => as_text(p),
    };
    pg_literal(&text)
}

fn my_value_of(p: &Param, described: Option<&mysql_async::Column>) -> MyValue {
    match p {
        Param::Null => MyValue::NULL,
        Param::Bool(b) => my_param(&Value::Bool(*b), described),
        Param::Num(n) => my_param(&Value::Number(n.clone()), described),
        Param::Str(s) => MyValue::Bytes(s.clone().into_bytes()),
        Param::Bytes(b) => MyValue::Bytes(b.clone()),
        Param::Other(v) => MyValue::Bytes(v.stringify().into_bytes()),
    }
}

async fn pg_apply(client: &tokio_postgres::Client, statements: &[Stmt], level: Option<&str>) -> Applied {
    let begin = match level {
        Some(l) => format!("BEGIN ISOLATION LEVEL {}", l.to_lowercase()),
        None => "BEGIN".to_string(),
    };
    if let Err(e) = client.simple_query(&begin).await {
        return Applied::Other(pg_err(&e));
    }
    let mut counts = Vec::new();
    for (i, s) in statements.iter().enumerate() {
        let sql = s.sql(Dialect { postgres: true, sqlite: false });
        let run = async {
            let prepared = client.prepare(&sql).await?;
            let types: Vec<Type> = prepared.params().to_vec();
            let literal = s.render(|n| pg_literal_for(types.get(n - 1).map_or(25, Type::oid), &s.params[n - 1]));
            let mut affected = 0u64;
            for message in client.simple_query(&literal).await? {
                if let SimpleQueryMessage::CommandComplete(n) = message {
                    affected = n;
                }
            }
            Ok::<_, tokio_postgres::Error>(affected)
        }
        .await;
        match run {
            Err(e) => {
                let _ = client.simple_query("ROLLBACK").await;
                return Applied::Statement(StatementError { index: Some(i), db: Some(pg_err(&e)), affected: None });
            }
            Ok(n) if s.expect_one && n != 1 => {
                let _ = client.simple_query("ROLLBACK").await;
                return Applied::Statement(StatementError { index: Some(i), db: None, affected: Some(n) });
            }
            Ok(n) => counts.push(n),
        }
    }
    if let Err(e) = client.simple_query("COMMIT").await {
        let _ = client.simple_query("ROLLBACK").await;
        return Applied::Statement(StatementError { index: None, db: Some(pg_err(&e)), affected: None });
    }
    Applied::Counts(counts)
}

/// A parameter as bun:sqlite binds it.
fn sqlite_param(p: &Param) -> rusqlite::types::Value {
    use rusqlite::types::Value as V;
    match p {
        Param::Null => V::Null,
        Param::Bool(b) => V::Integer(*b as i64),
        Param::Num(n) => super::sqlite_run::bind(&Value::Number(n.clone())),
        Param::Str(s) => V::Text(s.clone()),
        Param::Bytes(b) => V::Blob(b.clone()),
        Param::Other(v) => V::Text(v.stringify()),
    }
}

/// `applyChangeset` of the pinned `sqlite.service.ts`: one transaction, in order; a change count is what the statement and the
/// foreign keys it set off changed, which is how bun:sqlite counts.
fn sqlite_apply(db: &rusqlite::Connection, statements: &[Stmt]) -> Applied {
    let message = |e: rusqlite::Error| DbErr { message: Failure::from(e).1, state: String::new(), errno: 0 };
    if let Err(e) = db.execute_batch("BEGIN") {
        return Applied::Other(message(e));
    }
    let mut counts = Vec::new();
    for (i, s) in statements.iter().enumerate() {
        let bound: Vec<rusqlite::types::Value> = s.params.iter().map(sqlite_param).collect();
        let before = db.total_changes();
        let run = db.prepare(&s.sql(Dialect { postgres: false, sqlite: true })).and_then(|mut stmt| stmt.execute(rusqlite::params_from_iter(bound)));
        match run {
            Err(e) => {
                let _ = db.execute_batch("ROLLBACK");
                return Applied::Statement(StatementError { index: Some(i), db: Some(message(e)), affected: None });
            }
            Ok(_) => {
                let n = db.total_changes() - before;
                if s.expect_one && n != 1 {
                    let _ = db.execute_batch("ROLLBACK");
                    return Applied::Statement(StatementError { index: Some(i), db: None, affected: Some(n) });
                }
                counts.push(n);
            }
        }
    }
    if let Err(e) = db.execute_batch("COMMIT") {
        if !db.is_autocommit() {
            let _ = db.execute_batch("ROLLBACK");
        }
        return Applied::Statement(StatementError { index: None, db: Some(message(e)), affected: None });
    }
    Applied::Counts(counts)
}

async fn my_run(conn: &mut mysql_async::Conn, s: &Stmt) -> Result<u64, mysql_async::Error> {
    let stmt = conn.prep(s.sql(Dialect { postgres: false, sqlite: false })).await?;
    let params = if s.params.is_empty() { MyParams::Empty } else { MyParams::Positional(s.params.iter().enumerate().map(|(i, p)| my_value_of(p, stmt.params().get(i))).collect()) };
    let out = async {
        let result = conn.exec_iter(stmt.clone(), params).await?;
        let n = result.affected_rows();
        result.drop_result().await?;
        Ok::<_, mysql_async::Error>(n)
    }
    .await;
    let _ = conn.close(stmt).await;
    out
}

/// The rows (two at most) a read statement answers, as the driver hands them to a writer: Save cell to file's read.
pub(super) async fn read_rows(conn: &mut Conn, s: &Stmt) -> Result<Vec<Vec<super::export_text::XV>>, DbErr> {
    use super::export_text::{my_x, pg_x, XV};
    match conn {
        Conn::Sqlite(db) => {
            let bound: Vec<rusqlite::types::Value> = s.params.iter().map(sqlite_param).collect();
            let sql = s.sql(Dialect { postgres: false, sqlite: true });
            tokio::task::block_in_place(|| -> rusqlite::Result<Vec<Vec<XV>>> {
                let mut stmt = db.prepare(&sql)?;
                let count = stmt.column_count();
                let mut cursor = stmt.query(rusqlite::params_from_iter(bound))?;
                let mut out = Vec::new();
                while let Some(row) = cursor.next()? {
                    out.push((0..count).map(|i| row.get_ref(i).map(super::sqlite_run::export_value)).collect::<rusqlite::Result<Vec<_>>>()?);
                }
                Ok(out)
            })
            .map_err(|e| DbErr { message: Failure::from(e).1, state: String::new(), errno: 0 })
        }
        Conn::Pg(c) => {
            let prepared = c.prepare(&s.sql(Dialect { postgres: true, sqlite: false })).await.map_err(|e| pg_err(&e))?;
            let types: Vec<Type> = prepared.params().to_vec();
            let columns: Vec<Type> = prepared.columns().iter().map(|c| c.type_().clone()).collect();
            let literal = s.render(|n| pg_literal_for(types.get(n - 1).map_or(25, Type::oid), &s.params[n - 1]));
            let mut out = Vec::new();
            for message in c.simple_query(&literal).await.map_err(|e| pg_err(&e))? {
                if let SimpleQueryMessage::Row(row) = message {
                    out.push(columns.iter().enumerate().map(|(i, ty)| row.get(i).map(|t| pg_x(ty, t)).unwrap_or(XV::Null)).collect());
                }
            }
            Ok(out)
        }
        Conn::My(c) => {
            let stmt = c.prep(s.sql(Dialect { postgres: false, sqlite: false })).await.map_err(|e| my_err(&e))?;
            let params = if s.params.is_empty() { MyParams::Empty } else { MyParams::Positional(s.params.iter().enumerate().map(|(i, p)| my_value_of(p, stmt.params().get(i))).collect()) };
            let out = async {
                let mut result = c.exec_iter(stmt.clone(), params).await?;
                let columns = result.columns().unwrap_or_else(|| std::sync::Arc::from(Vec::new()));
                let mut rows = Vec::new();
                while let Some(row) = result.next().await? {
                    rows.push(row.unwrap().into_iter().enumerate().map(|(i, v)| my_x(v, &columns[i])).collect::<Vec<_>>());
                }
                Ok::<_, mysql_async::Error>(rows)
            }
            .await
            .map_err(|e| my_err(&e));
            let _ = c.close(stmt).await;
            out
        }
    }
}

async fn my_apply(conn: &mut mysql_async::Conn, statements: &[Stmt], level: Option<&str>) -> Applied {
    // Without SESSION or GLOBAL it applies to the next transaction only.
    if let Some(l) = level {
        if let Err(e) = conn.query_drop(format!("SET TRANSACTION ISOLATION LEVEL {l}")).await {
            return Applied::Other(my_err(&e));
        }
    }
    if let Err(e) = conn.query_drop("START TRANSACTION").await {
        return Applied::Other(my_err(&e));
    }
    let mut counts = Vec::new();
    for (i, s) in statements.iter().enumerate() {
        match my_run(conn, s).await {
            Err(e) => {
                let _ = conn.query_drop("ROLLBACK").await;
                return Applied::Statement(StatementError { index: Some(i), db: Some(my_err(&e)), affected: None });
            }
            Ok(n) if s.expect_one && n != 1 => {
                let _ = conn.query_drop("ROLLBACK").await;
                return Applied::Statement(StatementError { index: Some(i), db: None, affected: Some(n) });
            }
            Ok(n) => counts.push(n),
        }
    }
    if let Err(e) = conn.query_drop("COMMIT").await {
        let _ = conn.query_drop("ROLLBACK").await;
        return Applied::Statement(StatementError { index: None, db: Some(my_err(&e)), affected: None });
    }
    Applied::Counts(counts)
}

// ---- preparing -------------------------------------------------------------------------------------------------

enum Prep {
    Request(String),
    NotFound(String),
    Db(String),
}
impl Prep {
    fn response(&self) -> Response {
        match self {
            Prep::Request(m) => refuse(StatusCode::BAD_REQUEST, m),
            Prep::NotFound(m) => refuse(StatusCode::NOT_FOUND, m),
            Prep::Db(m) => refuse(StatusCode::INTERNAL_SERVER_ERROR, m),
        }
    }
}

async fn foreign_keys(conn: &mut Conn) -> Result<Vec<Fk>, String> {
    let list = match conn {
        Conn::Sqlite(db) => tokio::task::block_in_place(|| super::sqlite_catalog::list_foreign_keys(db)).map_err(|e| Failure::from(e).1)?,
        Conn::Pg(c) => {
            let version = catalog_pg::version(c).await.map_err(|e| pg_err(&e).message)?;
            catalog_pg::list_foreign_keys(c, version).await.map_err(|e| pg_err(&e).message)?
        }
        Conn::My(c) => catalog_my::list_foreign_keys(c).await.map_err(|e| my_err(&e).message)?,
    };
    Ok(list.iter().map(Fk::from_json).collect())
}

/// Check a changeset against the table's catalog and build its statements.
async fn prepare(conn: &mut Conn, d: Dialect, cs: &ValidChangeset) -> Result<(CsTable, Built), Prep> {
    let loaded = load_table(conn, &cs.table, cs.schema.as_deref()).await.map_err(|f| match f {
        Fail::NotFound(m) => Prep::NotFound(m),
        Fail::Request(m) => Prep::Request(m),
        Fail::Db(e) => Prep::Db(e.message),
    })?;
    let table = CsTable { schema: cs.schema.clone(), name: cs.table.clone(), columns: loaded.columns, rowid_aliases: loaded.rowid_aliases };
    let fks = if cs.deletes.is_empty() { vec![] } else { foreign_keys(conn).await.map_err(Prep::Db)? };
    let built = cs_build::build_changeset(d, &table, cs, &fks).map_err(|e| Prep::Request(e.0))?;
    Ok((table, built))
}

/// The script a refused save would have run, for the audit log: from the catalog when it can be read, else from the names the
/// request gives, which is still what was attempted.
async fn attempted_script(r: &Ready, cs: &ValidChangeset) -> String {
    let d = dialect_of(r);
    if let Ok(mut conn) = open(r).await {
        let built = prepare(&mut conn, d, cs).await;
        close(conn).await;
        if let Ok((_, built)) = built {
            return cs_build::script(&built.statements);
        }
    }
    let mut names: Vec<String> = Vec::new();
    let mut add = |m: &OMap| {
        for (k, _) in &m.0 {
            if !names.contains(k) {
                names.push(k.clone());
            }
        }
    };
    for row in &cs.inserts {
        add(row);
    }
    for u in &cs.updates {
        add(&u.key);
        add(&u.set);
    }
    for k in &cs.deletes {
        add(k);
    }
    let table = CsTable { schema: cs.schema.clone(), name: cs.table.clone(), columns: names.into_iter().map(|name| GridColumn { name, ty: String::new(), kind: Kind::Other }).collect(), rowid_aliases: Vec::new() };
    let without_cascade = ValidChangeset { cascade: vec![], ..cs.clone() };
    match cs_build::build_changeset(d, &table, &without_cascade, &[]) {
        Ok(b) => cs_build::script(&b.statements),
        Err(_) => format!("-- {} change(s) to {}", cs.inserts.len() + cs.updates.len() + cs.deletes.len(), d.qualify(&cs.table, cs.schema.as_deref())),
    }
}

// ---- audit and answers -----------------------------------------------------------------------------------------

fn log(s: &Server, r: &Ready, caller: &Caller, entry: &Entry) -> Option<String> {
    audit::insert(&s.home, &r.subject(), caller, entry).err().map(|f| f.1)
}

fn finish(mut response: Response, failed: Option<String>) -> Response {
    if let Some(v) = failed.and_then(|m| audit::audit_error_header(&Failure(StatusCode::OK, m))) {
        response.headers_mut().insert("x-ppm-audit-error", v);
    }
    response
}

fn json_ok(data: Value, status: StatusCode) -> Response {
    (status, Json(json!({"ok": true, "data": data}))).into_response()
}

pub(super) struct Counts {
    inserted: u64,
    updated: u64,
    deleted: u64,
    cascaded: u64,
    millis: u128,
}
impl Counts {
    fn json(&self) -> Value {
        json!({"inserted": self.inserted, "updated": self.updated, "deleted": self.deleted, "cascaded": self.cascaded, "executionTimeMs": self.millis as u64})
    }
}

enum Outcome {
    Ok(Counts, Option<String>),
    Failed(Response),
}

/// What a person reads after a failed save, and where the Save dialog should point.
fn describe_failure(e: &StatementError, statements: &[Stmt]) -> (String, Value) {
    let total = statements.len();
    let mut data = json!({"statementCount": total});
    let message = match e.affected {
        Some(0) => "The row was changed or deleted by someone else since it was loaded".to_string(),
        Some(n) => format!("The key matched {n} rows instead of one"),
        None => e.db.as_ref().map(|d| d.message.clone()).unwrap_or_default(),
    };
    let Some(index) = e.index else {
        return (format!("The commit failed: {message}. Nothing was saved."), data);
    };
    let sql = statements[index].display.clone();
    data["statementIndex"] = json!(index);
    data["sql"] = json!(sql);
    if let Some(n) = e.affected {
        data["affected"] = json!(n);
    }
    let hint = if e.affected == Some(0) { " Reload to see its current values." } else { "" };
    (format!("Statement {} of {total} failed: {message}. Nothing was saved.{hint}\n{sql}", index + 1), data)
}

/// Runs a prepared changeset and logs it as one entry (`applyAndAudit`).
async fn apply_and_audit(s: &Server, r: &Ready, caller: &Caller, built: &Built, operation: &'static str, params: &Value, started: Instant) -> Outcome {
    let statements = &built.statements;
    let script = cs_build::script(statements);
    let entry = |status: &'static str, error: Option<&str>, count: Option<u64>| {
        let e = Entry { sql: &script, source: "grid", operation, params: Some(params.clone()), status, error, count, duration: started.elapsed().as_millis(), result: None };
        log(s, r, caller, &e)
    };
    let applied = async {
        let level = isolation(r)?;
        let mut conn = open(r).await?;
        let out = match &mut conn {
            Conn::Sqlite(db) => tokio::task::block_in_place(|| sqlite_apply(db, statements)),
            Conn::Pg(c) => pg_apply(c, statements, level.as_deref()).await,
            Conn::My(c) => my_apply(c, statements, level.as_deref()).await,
        };
        close(conn).await;
        Ok::<_, DbErr>(out)
    }
    .await;
    let applied = applied.unwrap_or_else(Applied::Other);
    match applied {
        Applied::Counts(counts) => {
            let mut result = Counts { inserted: 0, updated: 0, deleted: 0, cascaded: 0, millis: 0 };
            for (st, n) in statements.iter().zip(counts) {
                match st.kind {
                    StmtKind::Insert => result.inserted += n,
                    StmtKind::Update => result.updated += n,
                    StmtKind::Delete => result.deleted += n,
                    StmtKind::Cascade => result.cascaded += n,
                    StmtKind::Select => {}
                }
            }
            result.millis = started.elapsed().as_millis();
            let failed = entry("ok", None, Some(result.inserted + result.updated + result.deleted + result.cascaded));
            Outcome::Ok(result, failed)
        }
        Applied::Statement(e) => {
            let (message, data) = describe_failure(&e, statements);
            let refused = e.db.as_ref().is_some_and(|d| d.state == READ_ONLY_SQL_TRANSACTION);
            let (status, label) = if refused {
                (StatusCode::FORBIDDEN, "blocked")
            } else if e.affected.is_some() {
                (StatusCode::CONFLICT, "error")
            } else {
                (StatusCode::BAD_REQUEST, "error")
            };
            let failed = entry(label, Some(&message), None);
            Outcome::Failed(finish((status, Json(json!({"ok": false, "error": message, "data": data}))).into_response(), failed))
        }
        Applied::Other(e) => {
            let refused = e.state == READ_ONLY_SQL_TRANSACTION;
            let failed = entry(if refused { "blocked" } else { "error" }, Some(&e.message), None);
            let status = if refused { StatusCode::FORBIDDEN } else { StatusCode::INTERNAL_SERVER_ERROR };
            Outcome::Failed(finish(refuse(status, &e.message), failed))
        }
    }
}

fn parse_body(body: &Bytes) -> Result<OValue, Response> {
    serde_json::from_slice::<OValue>(body).map_err(|_| refuse(StatusCode::BAD_REQUEST, "Request body must be JSON"))
}

fn read_changeset(r: &Ready, body: &Bytes) -> Result<ValidChangeset, Response> {
    let body = parse_body(body)?;
    cs_build::parse_changeset(&body, default_schema(r)).map_err(|e| refuse(StatusCode::BAD_REQUEST, &e.0))
}

fn changeset_params(q: &Params, cs: &ValidChangeset) -> Value {
    let mut p = serde_json::Map::new();
    if let Some(d) = database_param(q) {
        p.insert("database".into(), d);
    }
    p.insert("table".into(), json!(cs.table));
    if let Some(schema) = &cs.schema {
        p.insert("schema".into(), json!(schema));
    }
    p.insert("inserts".into(), json!(cs.inserts.len()));
    p.insert("updates".into(), json!(cs.updates.len()));
    p.insert("deletes".into(), json!(cs.deletes.len()));
    if !cs.cascade.is_empty() {
        p.insert("cascade".into(), Value::Array(cs.cascade.iter().map(cs_build::TableRef::json).collect()));
    }
    Value::Object(p)
}

// ---- routes ----------------------------------------------------------------------------------------------------

/// `POST /connections/:id/changeset/preview` — the script, and the tables pointing at deleted rows.
pub(super) async fn preview(State(s): State<Server>, Param_(id): Param_<String>, Query(q): Query<Params>, body: Bytes) -> Result<Response, Failure> {
    let r = match ready(&s, id, &q, true).await {
        Ok(r) => r,
        Err(resp) => return Ok(resp),
    };
    preview_with(r, body).await
}

pub(super) async fn preview_with(r: Ready, body: Bytes) -> Result<Response, Failure> {
    let cs = match read_changeset(&r, &body) {
        Ok(cs) => cs,
        Err(resp) => return Ok(resp),
    };
    let mut conn = match open(&r).await {
        Ok(c) => c,
        Err(e) => return Ok(refuse(StatusCode::INTERNAL_SERVER_ERROR, &e.message)),
    };
    let prepared = prepare(&mut conn, dialect_of(&r), &cs).await;
    close(conn).await;
    Ok(match prepared {
        Ok((_, built)) => {
            let statements: Vec<&Stmt> = built.statements.iter().filter(|s| s.kind != StmtKind::Cascade).collect();
            let script = statements.iter().map(|s| format!("{};", s.display)).collect::<Vec<_>>().join("\n");
            json_ok(json!({"script": script, "statementCount": statements.len(), "references": built.references}), StatusCode::OK)
        }
        Err(p) => p.response(),
    })
}

/// `POST /connections/:id/changeset/apply` — every statement in one transaction, or none.
pub(super) async fn apply(State(s): State<Server>, Param_(id): Param_<String>, Query(q): Query<Params>, headers: HeaderMap, body: Bytes) -> Result<Response, Failure> {
    let r = match ready(&s, id, &q, true).await {
        Ok(r) => r,
        Err(resp) => return Ok(resp),
    };
    apply_with(s, r, q, headers, body).await
}

pub(super) async fn apply_with(s: Server, r: Ready, q: Params, headers: HeaderMap, body: Bytes) -> Result<Response, Failure> {
    let started = Instant::now();
    let cs = match read_changeset(&r, &body) {
        Ok(cs) => cs,
        Err(resp) => return Ok(resp),
    };
    let caller = Caller::of(&headers);
    let params = changeset_params(&q, &cs);
    let operation = cs_build::operation(&cs);
    if r.readonly {
        let sql = attempted_script(&r, &cs).await;
        let failed = log(&s, &r, &caller, &Entry { sql: &sql, source: "grid", operation, params: Some(params), status: "blocked", error: Some(READONLY_SAVE), count: None, duration: started.elapsed().as_millis(), result: None });
        return Ok(finish(refuse(StatusCode::FORBIDDEN, READONLY_SAVE), failed));
    }
    Ok(run(&s, &r, &caller, &cs, operation, &params, started, StatusCode::OK, |c| c.json()).await)
}

/// Prepares and applies; `ok` shapes the success answer.
#[allow(clippy::too_many_arguments)]
async fn run(s: &Server, r: &Ready, caller: &Caller, cs: &ValidChangeset, operation: &'static str, params: &Value, started: Instant, status: StatusCode, ok: impl FnOnce(&Counts) -> Value) -> Response {
    let mut conn = match open(r).await {
        Ok(c) => c,
        Err(e) => return refuse(StatusCode::INTERNAL_SERVER_ERROR, &e.message),
    };
    let prepared = prepare(&mut conn, dialect_of(r), cs).await;
    close(conn).await;
    let built = match prepared {
        Ok((_, built)) => built,
        Err(p) => return p.response(),
    };
    if built.statements.is_empty() {
        return json_ok(Counts { inserted: 0, updated: 0, deleted: 0, cascaded: 0, millis: 0 }.json(), StatusCode::OK);
    }
    match apply_and_audit(s, r, caller, &built, operation, params, started).await {
        Outcome::Ok(counts, failed) => finish(json_ok(ok(&counts), status), failed),
        Outcome::Failed(resp) => resp,
    }
}

// ---- the older single-change endpoints -------------------------------------------------------------------------

/// The body of a legacy endpoint, leniently: what is not an object is an empty one.
fn lenient(body: &Bytes) -> OMap {
    match serde_json::from_slice::<OValue>(body) {
        Ok(OValue::Object(m)) => m,
        _ => OMap::default(),
    }
}

fn truthy(v: Option<&OValue>) -> bool {
    match v {
        None | Some(OValue::Null) => false,
        Some(OValue::Bool(b)) => *b,
        Some(OValue::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(OValue::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// The row a legacy body names: a `key` of every key column, or one `pkColumn` and its value.
fn legacy_key(body: &OMap) -> Option<OMap> {
    if let Some(OValue::Object(k)) = body.get("key") {
        return Some(k.clone());
    }
    match body.get("pkColumn") {
        Some(OValue::String(c)) if !c.is_empty() => {
            let mut k = OMap::default();
            k.set(c, body.get("pkValue").cloned().unwrap_or(OValue::Null));
            Some(k)
        }
        _ => None,
    }
}

struct Legacy {
    operation: &'static str,
    /// Audit params, with what the body left out dropped as `JSON.stringify` drops `undefined`.
    params: Vec<(&'static str, Option<OValue>)>,
    missing: Option<&'static str>,
    readonly_message: &'static str,
}

fn named(body: &OMap, keys: &[&'static str]) -> Vec<(&'static str, Option<OValue>)> {
    keys.iter().map(|k| (*k, body.get(k).cloned())).collect()
}

fn changeset_body(body: &OMap, parts: Vec<(&str, OValue)>) -> OValue {
    let mut m = OMap::default();
    m.set("table", match body.get("table") {
        None | Some(OValue::Null) => OValue::String(String::new()),
        Some(t) => t.clone(),
    });
    if let Some(schema) = body.get("schema") {
        m.set("schema", schema.clone());
    }
    for (k, v) in parts {
        m.set(k, v);
    }
    OValue::Object(m)
}

fn key_entry(key: OMap) -> OValue {
    let mut m = OMap::default();
    m.set("key", OValue::Object(key));
    OValue::Object(m)
}

async fn legacy_write(s: &Server, r: &Ready, q: &Params, headers: &HeaderMap, body: &OMap, changeset: OValue, opts: Legacy, started: Instant, status: StatusCode, ok: impl FnOnce(&Counts) -> Value) -> Response {
    let caller = Caller::of(headers);
    let mut p = serde_json::Map::new();
    if let Some(d) = database_param(q) {
        p.insert("database".into(), d);
    }
    for (k, v) in &opts.params {
        if let Some(v) = v {
            p.insert((*k).to_string(), v.to_value());
        }
    }
    let params = Value::Object(p);
    let mut invalid = opts.missing.map(str::to_string);
    let cs = match cs_build::parse_changeset(&changeset, default_schema(r)) {
        Ok(cs) => Some(cs),
        Err(e) => {
            invalid.get_or_insert(e.0);
            None
        }
    };
    if r.readonly {
        let sql = match &cs {
            Some(cs) => attempted_script(r, cs).await,
            None => {
                let table = match body.get("table") {
                    Some(OValue::Null) | None => String::new(),
                    Some(t) => t.js_text(),
                };
                let schema = body.get("schema").and_then(OValue::str).filter(|s| !s.is_empty());
                format!("-- {} on {}", opts.operation, dialect_of(r).qualify(&table, schema))
            }
        };
        let failed = log(s, r, &caller, &Entry { sql: &sql, source: "grid", operation: opts.operation, params: Some(params), status: "blocked", error: Some(opts.readonly_message), count: None, duration: started.elapsed().as_millis(), result: None });
        return finish(refuse(StatusCode::FORBIDDEN, opts.readonly_message), failed);
    }
    let Some(cs) = cs.filter(|_| invalid.is_none()) else {
        return refuse(StatusCode::BAD_REQUEST, invalid.as_deref().unwrap_or("Invalid request"));
    };
    run(s, r, &caller, &cs, opts.operation, &params, started, status, ok).await
}

/// `PUT /connections/:id/cell` — body: `{ table, schema?, pkColumn, pkValue | key, column, value }`; 409 when no row has that key.
pub(super) async fn cell(State(s): State<Server>, Param_(id): Param_<String>, Query(q): Query<Params>, headers: HeaderMap, body: Bytes) -> Result<Response, Failure> {
    let r = match ready(&s, id, &q, true).await {
        Ok(r) => r,
        Err(resp) => return Ok(resp),
    };
    cell_with(s, r, q, headers, body).await
}

pub(super) async fn cell_with(s: Server, r: Ready, q: Params, headers: HeaderMap, body: Bytes) -> Result<Response, Failure> {
    let started = Instant::now();
    let b = lenient(&body);
    let key = legacy_key(&b);
    let column = b.get("column").filter(|c| truthy(Some(c))).map(OValue::js_text);
    let updates = match (&key, &column) {
        (Some(key), Some(column)) => {
            let mut set = OMap::default();
            set.set(column, match b.get("value") {
                None | Some(OValue::Null) => OValue::Null,
                Some(v) => v.clone(),
            });
            let mut u = OMap::default();
            u.set("key", OValue::Object(key.clone()));
            u.set("set", OValue::Object(set));
            vec![OValue::Object(u)]
        }
        _ => vec![],
    };
    let changeset = changeset_body(&b, vec![("updates", OValue::Array(updates))]);
    let missing = (!truthy(b.get("table")) || key.is_none() || column.is_none()).then_some("table, pkColumn (or key), and column are required");
    let mut params = named(&b, &["table", "schema", "column", "pkColumn", "pkValue"]);
    params.push(("key", b.get("key").filter(|k| truthy(Some(k))).cloned()));
    let opts = Legacy { operation: "update", params, missing, readonly_message: "Connection is readonly — cell editing is disabled. Change this in PPM web UI." };
    Ok(legacy_write(&s, &r, &q, &headers, &b, changeset, opts, started, StatusCode::OK, |_| json!({"updated": true})).await)
}

/// `DELETE /connections/:id/row` — body: `{ table, schema?, pkColumn, pkValue | key }`.
pub(super) async fn delete_row(State(s): State<Server>, Param_(id): Param_<String>, Query(q): Query<Params>, headers: HeaderMap, body: Bytes) -> Result<Response, Failure> {
    let r = match ready(&s, id, &q, true).await {
        Ok(r) => r,
        Err(resp) => return Ok(resp),
    };
    delete_row_with(s, r, q, headers, body).await
}

pub(super) async fn delete_row_with(s: Server, r: Ready, q: Params, headers: HeaderMap, body: Bytes) -> Result<Response, Failure> {
    let started = Instant::now();
    let b = lenient(&body);
    let wanted = truthy(b.get("key")) || !matches!(b.get("pkValue"), None | Some(OValue::Null));
    let key = if wanted { legacy_key(&b) } else { None };
    let changeset = changeset_body(&b, vec![("deletes", OValue::Array(key.iter().cloned().map(key_entry).collect()))]);
    let missing = (!truthy(b.get("table")) || key.is_none()).then_some("table, pkColumn, and pkValue (or key) are required");
    let mut params = named(&b, &["table", "schema", "pkColumn", "pkValue"]);
    params.push(("key", b.get("key").filter(|k| truthy(Some(k))).cloned()));
    let opts = Legacy { operation: "delete", params, missing, readonly_message: "Connection is readonly — row deletion is disabled. Change this in PPM web UI." };
    Ok(legacy_write(&s, &r, &q, &headers, &b, changeset, opts, started, StatusCode::OK, |_| json!({"deleted": true})).await)
}

/// `POST /connections/:id/rows/delete` — all rows or none; body: `{ table, schema?, pkColumn, pkValues[] | keys[] }`.
pub(super) async fn delete_rows(State(s): State<Server>, Param_(id): Param_<String>, Query(q): Query<Params>, headers: HeaderMap, body: Bytes) -> Result<Response, Failure> {
    let r = match ready(&s, id, &q, true).await {
        Ok(r) => r,
        Err(resp) => return Ok(resp),
    };
    delete_rows_with(s, r, q, headers, body).await
}

pub(super) async fn delete_rows_with(s: Server, r: Ready, q: Params, headers: HeaderMap, body: Bytes) -> Result<Response, Failure> {
    let started = Instant::now();
    let b = lenient(&body);
    let keys: Vec<OValue> = match (b.get("keys"), b.get("pkValues"), b.get("pkColumn")) {
        (Some(OValue::Array(k)), _, _) => k.clone(),
        (_, Some(OValue::Array(values)), column) if truthy(column) => {
            let column = column.map(OValue::js_text).unwrap_or_default();
            values
                .iter()
                .map(|v| {
                    let mut m = OMap::default();
                    m.set(&column, v.clone());
                    OValue::Object(m)
                })
                .collect()
        }
        _ => vec![],
    };
    let missing = (!truthy(b.get("table")) || keys.is_empty()).then_some("table, pkColumn, and pkValues[] (or keys[]) are required");
    let changeset = changeset_body(&b, vec![("deletes", OValue::Array(keys.into_iter().map(|key| {
        let mut m = OMap::default();
        m.set("key", key);
        OValue::Object(m)
    }).collect()))]);
    let mut params = named(&b, &["table", "schema", "pkColumn", "pkValues"]);
    params.push(("keys", b.get("keys").filter(|k| truthy(Some(k))).cloned()));
    let opts = Legacy { operation: "delete", params, missing, readonly_message: "Connection is readonly — bulk delete is disabled." };
    Ok(legacy_write(&s, &r, &q, &headers, &b, changeset, opts, started, StatusCode::OK, |c| json!({"deleted": c.deleted})).await)
}

/// `POST /connections/:id/row` — insert a new row; body: `{ table, schema?, values }`.
pub(super) async fn insert_row(State(s): State<Server>, Param_(id): Param_<String>, Query(q): Query<Params>, headers: HeaderMap, body: Bytes) -> Result<Response, Failure> {
    let r = match ready(&s, id, &q, true).await {
        Ok(r) => r,
        Err(resp) => return Ok(resp),
    };
    insert_row_with(s, r, q, headers, body).await
}

pub(super) async fn insert_row_with(s: Server, r: Ready, q: Params, headers: HeaderMap, body: Bytes) -> Result<Response, Failure> {
    let started = Instant::now();
    let b = lenient(&body);
    let values = match b.get("values") {
        Some(OValue::Object(m)) => m.clone(),
        _ => OMap::default(),
    };
    let missing = (!truthy(b.get("table")) || values.is_empty()).then_some("table and values are required");
    let columns = OValue::Array(values.0.iter().map(|(k, _)| OValue::String(k.clone())).collect());
    let changeset = changeset_body(&b, vec![("inserts", OValue::Array(vec![OValue::Object(values)]))]);
    let mut params = named(&b, &["table", "schema"]);
    params.push(("columns", Some(columns)));
    let opts = Legacy { operation: "insert", params, missing, readonly_message: "Connection is readonly — insert is disabled." };
    Ok(legacy_write(&s, &r, &q, &headers, &b, changeset, opts, started, StatusCode::CREATED, |_| json!({"inserted": true})).await)
}
