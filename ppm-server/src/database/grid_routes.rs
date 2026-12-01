//! The data grid's reads on a saved PostgreSQL / MySQL connection: `POST /grid` (one page), `/grid/count` and `/grid/values`
//! — what the pinned `database-grid.ts` and `grid.service.ts` answer, audited the way they audit. The SQL comes from
//! `grid.rs`; a value reaches the server as a parameter (MySQL: prepared and bound; PostgreSQL: see `pg_rows`).
use super::{
    audit::{self, Caller, Entry},
    driver,
    grid::{self, Bind, Built, Dialect, GridColumn, GridRequestError, ValuesRequest, GRID_VALUES_LIMIT},
    introspect_routes::{ready, Ready},
    readonly::is_read_only_query,
    rows::{my_value, pg_literal, pg_scalar_grid},
    server_routes::refuse,
    sqlsplit,
    *,
};
use axum::{
    body::Bytes,
    extract::Path as Param,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use mysql_async::{prelude::Queryable, Params as MyParams, Value as MyValue};
use std::time::{Duration, Instant};
use tokio_postgres::{types::Type, SimpleQueryMessage};

const READONLY_RAW_SQL: &str = "Connection is readonly — this SQL condition is not a plain read. Change this in PPM web UI.";
const COUNT_TIMEOUT_MS: u64 = 10_000;
const EXACT_COUNT_TIMEOUT_MS: u64 = 300_000;
const READ_ONLY_SQL_TRANSACTION: &str = "25006";
const QUERY_CANCELED: &str = "57014";
const ER_QUERY_INTERRUPTED: u16 = 1317;

/// A failure of the database, with what the status mapping reads of it.
#[derive(Debug)]
pub(super) struct DbErr {
    pub message: String,
    pub state: String,
    pub errno: u16,
}

pub(super) enum Fail {
    Request(String),
    NotFound(String),
    Db(DbErr),
}
impl From<GridRequestError> for Fail {
    fn from(e: GridRequestError) -> Self {
        Fail::Request(e.0)
    }
}
impl From<DbErr> for Fail {
    fn from(e: DbErr) -> Self {
        Fail::Db(e)
    }
}
impl Fail {
    /// `errorStatus` and the message that goes with it.
    pub(super) fn answer(&self) -> (StatusCode, String) {
        match self {
            Fail::Request(m) => (StatusCode::BAD_REQUEST, m.clone()),
            Fail::NotFound(m) => (StatusCode::NOT_FOUND, m.clone()),
            Fail::Db(e) if e.state == READ_ONLY_SQL_TRANSACTION => (StatusCode::FORBIDDEN, format!("Connection is readonly — the database refused a write: {}", e.message)),
            Fail::Db(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.message.clone()),
        }
    }
}

pub(super) fn pg_err(e: &tokio_postgres::Error) -> DbErr {
    let d = driver::pg_error(e, "");
    DbErr { message: d.message, state: d.sqlstate.unwrap_or_default(), errno: 0 }
}
pub(super) fn my_err(e: &mysql_async::Error) -> DbErr {
    let d = driver::my_error(e, "");
    let errno = if let mysql_async::Error::Server(s) = e { s.code } else { 0 };
    DbErr { message: d.message, state: d.sqlstate.unwrap_or_default(), errno }
}
fn driver_err(e: driver::DriverError) -> DbErr {
    DbErr { message: e.message, state: e.sqlstate.unwrap_or_default(), errno: 0 }
}

pub(super) enum Conn {
    Pg(tokio_postgres::Client),
    My(mysql_async::Conn),
    Sqlite(rusqlite::Connection),
}

fn sqlite_err(e: impl Into<Failure>) -> DbErr {
    let Failure(_, message) = e.into();
    DbErr { message, state: String::new(), errno: 0 }
}

pub(super) async fn open(r: &Ready) -> Result<Conn, DbErr> {
    if let Some(t) = &r.sqlite {
        return tokio::task::block_in_place(|| t.open(false)).map(Conn::Sqlite).map_err(sqlite_err);
    }
    if r.postgres {
        driver::connect_pg_session(&r.cfg, r.readonly).await.map(|(c, _)| Conn::Pg(c)).map_err(driver_err)
    } else {
        driver::connect_my_session(&r.cfg, r.readonly).await.map(Conn::My).map_err(driver_err)
    }
}

pub(super) async fn close(conn: Conn) {
    if let Conn::My(c) = conn {
        let _ = c.disconnect().await;
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn js_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => grid::js_number(n),
        Value::Bool(b) => b.to_string(),
        other => other.to_string(),
    }
}

/// A value as postgres.js sends it for a parameter the server described as `oid`, written as a literal of that text
/// (the pinned server leaves date/time text untouched; bool, json and bytea have serializers; the rest is `'' + x`).
fn pg_typed_literal(oid: u32, v: &Value) -> String {
    if v.is_null() {
        return "NULL".into();
    }
    let text = match oid {
        16 => if *v == Value::Bool(true) { "t".to_string() } else { "f".to_string() },
        114 | 3802 => match v {
            Value::Number(n) => grid::js_number(n),
            other => other.to_string(),
        },
        17 => format!("\\x{}", hex(js_text(v).as_bytes())),
        _ => js_text(v),
    };
    pg_literal(&text)
}

pub(super) struct PgTyped {
    pub(super) types: Vec<Type>,
    pub(super) next: usize,
}
impl Bind for PgTyped {
    fn bind(&mut self, v: &Value) -> String {
        let oid = self.types.get(self.next).map_or(25, Type::oid);
        self.next += 1;
        pg_typed_literal(oid, v)
    }
}

/// mysql2 adopts the type the server describes for a placeholder when the value is a safe integer that fits it (a `LIMIT ?` is
/// described as an integer, and MySQL refuses a DOUBLE there); every other number goes as a DOUBLE.
pub(super) fn my_param(v: &Value, described: Option<&mysql_async::Column>) -> MyValue {
    use mysql_async::consts::{ColumnFlags, ColumnType::*};
    if let (Value::Number(n), Some(c)) = (v, described) {
        let bits = match c.column_type() {
            MYSQL_TYPE_TINY => 8,
            MYSQL_TYPE_SHORT => 16,
            MYSQL_TYPE_LONG => 32,
            MYSQL_TYPE_LONGLONG => 64,
            _ => 0,
        };
        let unsigned = c.flags().contains(ColumnFlags::UNSIGNED_FLAG);
        let int = n.as_i64().or_else(|| n.as_f64().filter(|f| f.fract() == 0.0 && f.abs() <= 9_007_199_254_740_991.0).map(|f| f as i64));
        if let (true, Some(i)) = (bits > 0, int) {
            let fits = if unsigned { i >= 0 && (bits == 64 || (i as u64) < (1u64 << bits)) } else { bits == 64 || (i >= -(1i64 << (bits - 1)) && i < (1i64 << (bits - 1))) };
            if fits {
                return MyValue::Int(i);
            }
        }
    }
    match v {
        Value::Null => MyValue::NULL,
        Value::Bool(b) => MyValue::Int(*b as i64),
        Value::Number(n) => MyValue::Double(n.as_f64().unwrap_or(f64::NAN)),
        Value::String(s) => MyValue::Bytes(s.clone().into_bytes()),
        other => MyValue::Bytes(other.to_string().into_bytes()),
    }
}

/// One statement, prepared (so a second statement is refused the way the pinned server's prepared reads refuse it), with its
/// values bound, every value converted as the Query tab converts it.
pub(super) async fn my_rows(conn: &mut mysql_async::Conn, sql: &str, params: &[Value]) -> Result<Vec<Vec<Value>>, DbErr> {
    let stmt = conn.prep(sql).await.map_err(|e| my_err(&e))?;
    let bound = if params.is_empty() { MyParams::Empty } else { MyParams::Positional(params.iter().enumerate().map(|(i, v)| my_param(v, stmt.params().get(i))).collect()) };
    let out = async {
        let mut result = conn.exec_iter(stmt.clone(), bound).await?;
        let cols = result.columns().unwrap_or_else(|| std::sync::Arc::from(Vec::new()));
        let raw = result.collect::<mysql_async::Row>().await?;
        Ok::<_, mysql_async::Error>(raw.into_iter().map(|row| row.unwrap().into_iter().enumerate().map(|(i, v)| my_value(v, &cols[i])).collect::<Vec<_>>()).collect::<Vec<_>>())
    }
    .await
    .map_err(|e| my_err(&e));
    let _ = conn.close(stmt).await;
    out
}

/// The statement is prepared to learn what each parameter is and what each column is, then written again with its values
/// typed the way postgres.js would have sent them and run as text, so every value comes back as the text the server prints
/// (the `rows` module converts by column type) — and a second statement is refused by `prepare`.
pub(super) async fn pg_rows(client: &tokio_postgres::Client, built: &Built) -> Result<Vec<Vec<Value>>, DbErr> {
    let stmt = client.prepare(&built.sql).await.map_err(|e| pg_err(&e))?;
    let types: Vec<Type> = stmt.columns().iter().map(|c| c.type_().clone()).collect();
    let mut binder = PgTyped { types: stmt.params().to_vec(), next: 0 };
    let sql = (built.rebuild)(&mut binder).map_err(|e| DbErr { message: e.0, state: String::new(), errno: 0 })?;
    let mut out = Vec::new();
    for message in client.simple_query(&sql).await.map_err(|e| pg_err(&e))? {
        if let SimpleQueryMessage::Row(row) = message {
            out.push(types.iter().enumerate().map(|(i, ty)| row.get(i).map(|t| pg_scalar_grid(ty, t)).unwrap_or(Value::Null)).collect());
        }
    }
    Ok(out)
}

async fn select(conn: &mut Conn, built: &Built) -> Result<Vec<Vec<Value>>, DbErr> {
    match conn {
        Conn::Sqlite(db) => tokio::task::block_in_place(|| super::sqlite_run::select_rows(db, &built.sql, &built.params)).map_err(sqlite_err),
        Conn::Pg(c) => pg_rows(c, built).await,
        Conn::My(c) => my_rows(c, &built.sql, &built.params).await,
    }
}

pub(super) struct Loaded {
    pub columns: Vec<GridColumn>,
    pub row_key: Vec<String>,
    /// The rowid alias a SQLite table without a primary key is addressed by.
    pub rowid: Option<String>,
    pub rowid_aliases: Vec<String>,
}

fn int_of(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

/// `loadGridTable`: the table's columns in order with their declared types, and its primary key in key order.
pub(super) async fn load_table(conn: &mut Conn, table: &str, schema: Option<&str>) -> Result<Loaded, Fail> {
    let mut found: Vec<(String, String, Option<i64>)> = Vec::new();
    if let Conn::Sqlite(db) = conn {
        let described = tokio::task::block_in_place(|| super::sqlite_catalog::describe_table(db, table)).map_err(sqlite_err)?;
        return match described {
            Some(d) if !d.columns.is_empty() => Ok(Loaded {
                columns: d.columns.into_iter().map(|(name, ty)| GridColumn { kind: grid::classify_sqlite(&ty), name, ty }).collect(),
                row_key: d.row_key,
                rowid: d.rowid,
                rowid_aliases: d.rowid_aliases,
            }),
            _ => Err(Fail::NotFound(match schema.filter(|s| !s.is_empty()) {
                Some(s) => format!("Table \"{s}.{table}\" not found"),
                None => format!("Table \"{table}\" not found"),
            })),
        };
    }
    match conn {
        Conn::Pg(c) => {
            let sql = format!(
                "SELECT a.attname AS name, format_type(a.atttypid, a.atttypmod) AS type, array_position(pk.conkey, a.attnum) AS pk \
                 FROM pg_catalog.pg_attribute a JOIN pg_catalog.pg_class c ON c.oid = a.attrelid JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
                 LEFT JOIN pg_catalog.pg_constraint pk ON pk.conrelid = c.oid AND pk.contype = 'p' \
                 WHERE n.nspname = {} AND c.relname = {} AND c.relkind IN ('r', 'p', 'v', 'm', 'f') AND a.attnum > 0 AND NOT a.attisdropped ORDER BY a.attnum",
                pg_literal(schema.unwrap_or("public")),
                pg_literal(table)
            );
            for message in c.simple_query(&sql).await.map_err(|e| pg_err(&e))? {
                if let SimpleQueryMessage::Row(row) = message {
                    found.push((row.get(0).unwrap_or("").to_string(), row.get(1).unwrap_or("").to_string(), row.get(2).and_then(|t| t.parse().ok())));
                }
            }
        }
        Conn::Sqlite(_) => {}
        Conn::My(c) => {
            let sql = "SELECT c.COLUMN_NAME AS name, c.COLUMN_TYPE AS col_type, k.ORDINAL_POSITION AS pk FROM information_schema.COLUMNS c \
                       LEFT JOIN information_schema.KEY_COLUMN_USAGE k ON k.TABLE_SCHEMA = c.TABLE_SCHEMA AND k.TABLE_NAME = c.TABLE_NAME AND k.COLUMN_NAME = c.COLUMN_NAME AND k.CONSTRAINT_NAME = 'PRIMARY' \
                       WHERE c.TABLE_SCHEMA = COALESCE(?, DATABASE()) AND c.TABLE_NAME = ? ORDER BY c.ORDINAL_POSITION";
            let params = [schema.map_or(Value::Null, |s| json!(s)), json!(table)];
            for row in my_rows(c, sql, &params).await? {
                let text = |v: &Value| v.as_str().unwrap_or("").to_string();
                found.push((text(&row[0]), text(&row[1]), int_of(&row[2])));
            }
        }
    }
    if found.is_empty() {
        return Err(Fail::NotFound(match schema.filter(|s| !s.is_empty()) {
            Some(s) => format!("Table \"{s}.{table}\" not found"),
            None => format!("Table \"{table}\" not found"),
        }));
    }
    let postgres = matches!(conn, Conn::Pg(_));
    let mut key: Vec<(i64, String)> = found.iter().filter_map(|(n, _, pk)| pk.map(|p| (p, n.clone()))).collect();
    key.sort_by_key(|(p, _)| *p);
    Ok(Loaded {
        columns: found
            .into_iter()
            .map(|(name, ty, _)| {
                let kind = if postgres { grid::classify_postgres(&ty) } else { grid::classify_mysql(&ty) };
                GridColumn { name, ty, kind }
            })
            .collect(),
        row_key: key.into_iter().map(|(_, n)| n).collect(),
        rowid: None,
        rowid_aliases: Vec::new(),
    })
}

fn float_of(v: Option<&str>) -> Option<f64> {
    v.and_then(|t| t.parse::<f64>().ok())
}

/// The estimate the database keeps of a table's rows; none when it has not got one or the read fails.
async fn estimate(conn: &mut Conn, table: &str, schema: Option<&str>) -> Option<i64> {
    let value = match conn {
        // SQLite keeps no row statistics unless ANALYZE ran, and even then only per index.
        Conn::Sqlite(_) => return None,
        Conn::Pg(c) => {
            let sql = format!(
                "SELECT c.reltuples::float8 AS estimate FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = {} AND c.relname = {}",
                pg_literal(schema.unwrap_or("public")),
                pg_literal(table)
            );
            let messages = c.simple_query(&sql).await.ok()?;
            messages.into_iter().find_map(|m| if let SimpleQueryMessage::Row(r) = m { Some(float_of(r.get(0))) } else { None }).flatten()
        }
        Conn::My(c) => {
            let sql = "SELECT TABLE_ROWS AS row_estimate FROM information_schema.TABLES WHERE TABLE_SCHEMA = COALESCE(?, DATABASE()) AND TABLE_NAME = ?";
            let rows = my_rows(c, sql, &[schema.map_or(Value::Null, |s| json!(s)), json!(table)]).await.ok()?;
            rows.first().and_then(|r| match &r[0] {
                Value::Number(n) => n.as_f64(),
                Value::String(s) => s.parse().ok(),
                _ => None,
            })
        }
    };
    value.filter(|e| e.is_finite() && *e >= 0.0).map(|e| e.round() as i64)
}

fn count_of(rows: &[Vec<Value>]) -> i64 {
    rows.first().and_then(|r| r.first()).and_then(int_of).unwrap_or(0)
}

/// COUNT(*) within `timeout`; none when the database stopped it for taking longer.
async fn count(conn: &mut Conn, r: &Ready, built: &Built, timeout: Duration) -> Result<Option<i64>, DbErr> {
    match conn {
        // bun:sqlite cannot interrupt a running statement, so no timeout applies.
        Conn::Sqlite(db) => Ok(Some(count_of(&tokio::task::block_in_place(|| super::sqlite_run::select_rows(db, &built.sql, &built.params)).map_err(sqlite_err)?))),
        Conn::Pg(c) => {
            c.simple_query("BEGIN").await.map_err(|e| pg_err(&e))?;
            let run = async {
                c.simple_query(&format!("SET LOCAL statement_timeout = {}", timeout.as_millis().max(1))).await.map_err(|e| pg_err(&e))?;
                pg_rows(c, built).await
            }
            .await;
            let _ = c.simple_query("ROLLBACK").await;
            match run {
                Ok(rows) => Ok(Some(count_of(&rows))),
                Err(e) if e.state == QUERY_CANCELED => Ok(None),
                Err(e) => Err(e),
            }
        }
        Conn::My(c) => {
            let thread = c.id();
            let run = my_rows(c, &built.sql, &built.params);
            tokio::pin!(run);
            let result = tokio::select! {
                result = &mut run => result,
                _ = tokio::time::sleep(timeout) => {
                    // KILL QUERY from a session of its own: the one way to stop a statement that both servers share.
                    if let Ok(mut killer) = driver::connect_my_session(&r.cfg, false).await {
                        let _ = killer.query_drop(format!("KILL QUERY {thread}")).await;
                        let _ = killer.disconnect().await;
                    }
                    run.await
                }
            };
            match result {
                Ok(rows) => Ok(Some(count_of(&rows))),
                Err(e) if e.errno == ER_QUERY_INTERRUPTED => Ok(None),
                Err(e) => Err(e),
            }
        }
    }
}

// ---- routes ----------------------------------------------------------------------------------------------------

fn dialect_of(r: &Ready) -> Dialect {
    Dialect { postgres: r.postgres, sqlite: r.sqlite.is_some() }
}
fn sql_dialect(r: &Ready) -> sqlsplit::Dialect {
    if r.sqlite.is_some() {
        sqlsplit::Dialect::Sqlite
    } else if r.postgres { sqlsplit::Dialect::Postgres } else { sqlsplit::Dialect::Mysql }
}

fn blocks_raw_sql(r: &Ready, filters: &[grid::Group]) -> bool {
    r.readonly && grid::raw_sql_conditions(filters).iter().any(|sql| !is_read_only_query(&format!("SELECT 1 WHERE {sql}"), sql_dialect(r)))
}

/// The statement a blocked request would have run, for the audit log.
fn blocked_sql(r: &Ready, scope: &grid::Scope) -> String {
    let attempted: Vec<String> = grid::raw_sql_conditions(&scope.filters).into_iter().map(|s| format!("({s})")).collect();
    format!("SELECT * FROM {} WHERE {}", dialect_of(r).qualify(&scope.table, scope.schema.as_deref()), attempted.join(" AND "))
}

fn default_schema(r: &Ready) -> Option<&'static str> {
    r.postgres.then_some("public")
}

fn read_body(body: &Bytes) -> Result<Value, Response> {
    serde_json::from_slice(body).map_err(|_| refuse(StatusCode::BAD_REQUEST, "Request body must be JSON"))
}

fn database_param(q: &Params) -> Option<Value> {
    q.get("database").filter(|d| !d.is_empty()).map(|d| json!(d))
}

fn scope_params(q: &Params, scope: &grid::Scope) -> serde_json::Map<String, Value> {
    let mut p = serde_json::Map::new();
    if let Some(d) = database_param(q) {
        p.insert("database".into(), d);
    }
    p.insert("table".into(), json!(scope.table));
    // An absent schema is left out, as `JSON.stringify` leaves out an undefined one.
    if let Some(schema) = &scope.schema {
        p.insert("schema".into(), json!(schema));
    }
    p
}

fn groups_json(groups: &[grid::Group]) -> Value {
    Value::Array(groups.iter().map(grid::Group::to_json).collect())
}

fn log(s: &Server, r: &Ready, caller: &Caller, entry: &Entry) -> Option<String> {
    audit::insert(&s.home, &r.subject(), caller, entry).err().map(|f| f.1)
}

fn finish(mut response: Response, failed: Option<String>) -> Response {
    if let Some(v) = failed.and_then(|m| audit::audit_error_header(&Failure(StatusCode::OK, m))) {
        response.headers_mut().insert("x-ppm-audit-error", v);
    }
    response
}

fn json_ok(data: Value) -> Response {
    (StatusCode::OK, Json(json!({"ok": true, "data": data}))).into_response()
}

fn fail_response(f: &Fail) -> Response {
    let (status, message) = f.answer();
    refuse(status, &message)
}

fn grid_columns_json(columns: &[GridColumn]) -> Vec<Value> {
    columns.iter().map(|c| json!({"name": c.name, "type": c.ty})).collect()
}

/// `POST /connections/:id/grid` — one page, filtered and sorted by the server.
pub(super) async fn page(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>, headers: HeaderMap, body: Bytes) -> Result<Response, Failure> {
    let r = match ready(&s, id, &q, true).await {
        Ok(r) => r,
        Err(resp) => return Ok(resp),
    };
    page_with(s, r, q, headers, body).await
}

pub(super) async fn page_with(s: Server, r: Ready, q: Params, headers: HeaderMap, body: Bytes) -> Result<Response, Failure> {
    let started = Instant::now();
    let body = match read_body(&body) {
        Ok(b) => b,
        Err(resp) => return Ok(resp),
    };
    let req = match grid::parse_page(&body, default_schema(&r), false) {
        Ok(req) => req,
        Err(e) => return Ok(fail_response(&e.into())),
    };
    let d = dialect_of(&r);
    let scope = &req.scope;
    let filtered = !scope.filters.is_empty() || !scope.any_column.is_empty();
    let database = q.get("database").map(|d| d.trim()).filter(|d| !d.is_empty());
    let agent_opened = r.sqlite.as_ref().is_none_or(|t| t.saved.is_some()) && s.table_opens.take(r.id, database, scope.schema.as_deref(), &scope.table);
    let audited = filtered || agent_opened;
    let mut caller = Caller::of(&headers);
    if agent_opened {
        caller.actor = "agent";
    }
    let mut params = scope_params(&q, scope);
    params.insert("filters".into(), groups_json(&scope.filters));
    params.insert("anyColumn".into(), groups_json(&scope.any_column));
    params.insert("sort".into(), Value::Array(req.sort.iter().map(|s| json!({"column": s.column, "dir": if s.desc {"DESC"} else {"ASC"}})).collect()));
    params.insert("offset".into(), json!(req.offset));
    params.insert("limit".into(), json!(req.limit));
    let params = Value::Object(params);
    let entry = |sql: &str, status: &'static str, error: Option<&str>, count: Option<u64>, result: Option<&Value>| {
        let e = Entry { sql, source: if filtered { "filter" } else { "grid" }, operation: "select", params: Some(params.clone()), status, error, count, duration: started.elapsed().as_millis(), result };
        log(&s, &r, &caller, &e)
    };

    if blocks_raw_sql(&r, &scope.filters) {
        let failed = entry(&blocked_sql(&r, scope), "blocked", Some(READONLY_RAW_SQL), None, None);
        return Ok(finish(refuse(StatusCode::FORBIDDEN, READONLY_RAW_SQL), failed));
    }

    let result = async {
        let mut conn = open(&r).await?;
        let out = async {
            let table = load_table(&mut conn, &scope.table, scope.schema.as_deref()).await?;
            // One row past the page answers "is there more?" without a COUNT(*).
            let built = grid::build_select(d, &table.columns, &req, req.limit + 1, table.rowid.as_deref())?;
            let mut rows = select(&mut conn, &built).await?;
            Ok::<_, Fail>((table, built, { let more = rows.len() as i64 > req.limit; rows.truncate(req.limit as usize); (rows, more) }))
        }
        .await;
        close(conn).await;
        out
    }
    .await;

    match result {
        Ok((table, built, (rows, has_more))) => {
            let mut columns = grid_columns_json(&table.columns);
            if let Some(rowid) = &table.rowid {
                columns.push(json!({"name": rowid, "type": "INTEGER"}));
            }
            if audited {
                let sql = format!("{}\n{}", built.display_sql, d.limit_offset(&(req.limit + 1).to_string(), &req.offset.to_string()));
                let sample = json!({"columns": columns, "rows": rows});
                let failed = entry(&sql, "ok", None, Some(rows.len() as u64), Some(&sample));
                return Ok(finish(json_ok(json!({"columns": columns, "rows": rows, "hasMore": has_more, "sql": built.display_sql, "rowKey": table.row_key})), failed));
            }
            Ok(json_ok(json!({"columns": columns, "rows": rows, "hasMore": has_more, "sql": built.display_sql, "rowKey": table.row_key})))
        }
        Err(f) => {
            let (status, message) = f.answer();
            let mut failed = None;
            if audited && (status == StatusCode::INTERNAL_SERVER_ERROR || status == StatusCode::FORBIDDEN) {
                let sql = format!("SELECT * FROM {} WHERE …", d.qualify(&scope.table, scope.schema.as_deref()));
                failed = entry(&sql, if status == StatusCode::FORBIDDEN { "blocked" } else { "error" }, Some(&message), None, None);
            }
            Ok(finish(refuse(status, &message), failed))
        }
    }
}

/// `POST /connections/:id/grid/count` — the total under the same filters, and the database's estimate.
pub(super) async fn count_rows(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>, body: Bytes) -> Result<Response, Failure> {
    let r = match ready(&s, id, &q, true).await {
        Ok(r) => r,
        Err(resp) => return Ok(resp),
    };
    count_rows_with(r, body).await
}

pub(super) async fn count_rows_with(r: Ready, body: Bytes) -> Result<Response, Failure> {
    let body = match read_body(&body) {
        Ok(b) => b,
        Err(resp) => return Ok(resp),
    };
    let req = match grid::parse_page(&body, default_schema(&r), true) {
        Ok(req) => req,
        Err(e) => return Ok(fail_response(&e.into())),
    };
    if blocks_raw_sql(&r, &req.scope.filters) {
        return Ok(refuse(StatusCode::FORBIDDEN, READONLY_RAW_SQL));
    }
    let timeout = Duration::from_millis(if req.exact { EXACT_COUNT_TIMEOUT_MS } else { COUNT_TIMEOUT_MS });
    let scope = &req.scope;
    let result = async {
        let mut conn = open(&r).await?;
        let out = async {
            let table = load_table(&mut conn, &scope.table, scope.schema.as_deref()).await?;
            let built = grid::build_count(dialect_of(&r), &table.columns, &req)?;
            // Statistics describe the whole table; with filters on they would mislead.
            let est = if scope.filters.is_empty() && scope.any_column.is_empty() { estimate(&mut conn, &scope.table, scope.schema.as_deref()).await } else { None };
            let n = count(&mut conn, &r, &built, timeout).await?;
            Ok::<_, Fail>((n, est))
        }
        .await;
        close(conn).await;
        out
    }
    .await;
    Ok(match result {
        Ok((n, est)) => json_ok(json!({"count": n, "estimate": est, "timedOut": n.is_none()})),
        Err(f) => fail_response(&f),
    })
}

/// `POST /connections/:id/grid/values` — one column's distinct values under the filters, for "Choose value".
pub(super) async fn values(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>, headers: HeaderMap, body: Bytes) -> Result<Response, Failure> {
    let r = match ready(&s, id, &q, true).await {
        Ok(r) => r,
        Err(resp) => return Ok(resp),
    };
    values_with(s, r, q, headers, body).await
}

pub(super) async fn values_with(s: Server, r: Ready, q: Params, headers: HeaderMap, body: Bytes) -> Result<Response, Failure> {
    let started = Instant::now();
    let body = match read_body(&body) {
        Ok(b) => b,
        Err(resp) => return Ok(resp),
    };
    let req: ValuesRequest = match grid::parse_values(&body, default_schema(&r)) {
        Ok(req) => req,
        Err(e) => return Ok(fail_response(&e.into())),
    };
    let d = dialect_of(&r);
    let scope = &req.scope;
    let audited = !scope.filters.is_empty() || !scope.any_column.is_empty() || !req.search.is_empty();
    let caller = Caller::of(&headers);
    let mut params = scope_params(&q, scope);
    params.insert("column".into(), json!(req.column));
    params.insert("search".into(), json!(req.search));
    params.insert("filters".into(), groups_json(&scope.filters));
    params.insert("anyColumn".into(), groups_json(&scope.any_column));
    let params = Value::Object(params);
    let entry = |sql: &str, status: &'static str, error: Option<&str>, count: Option<u64>| {
        let e = Entry { sql, source: "filter", operation: "select", params: Some(params.clone()), status, error, count, duration: started.elapsed().as_millis(), result: None };
        log(&s, &r, &caller, &e)
    };

    if blocks_raw_sql(&r, &scope.filters) {
        let failed = entry(&blocked_sql(&r, scope), "blocked", Some(READONLY_RAW_SQL), None);
        return Ok(finish(refuse(StatusCode::FORBIDDEN, READONLY_RAW_SQL), failed));
    }

    let result = async {
        let mut conn = open(&r).await?;
        let out = async {
            let table = load_table(&mut conn, &scope.table, scope.schema.as_deref()).await?;
            let built = grid::build_distinct_values(d, &table.columns, &req, GRID_VALUES_LIMIT as i64 + 1)?;
            let rows = select(&mut conn, &built).await?;
            Ok::<_, Fail>((built, rows))
        }
        .await;
        close(conn).await;
        out
    }
    .await;

    match result {
        Ok((built, rows)) => {
            let more = rows.len() > GRID_VALUES_LIMIT;
            let values: Vec<Value> = rows.into_iter().take(GRID_VALUES_LIMIT).map(|mut row| row.swap_remove(0)).collect();
            let failed = if audited { entry(&built.display_sql, "ok", None, Some(values.len() as u64)) } else { None };
            Ok(finish(json_ok(json!({"values": values, "hasMore": more, "sql": built.display_sql})), failed))
        }
        Err(f) => {
            let (status, message) = f.answer();
            let mut failed = None;
            if audited && (status == StatusCode::INTERNAL_SERVER_ERROR || status == StatusCode::FORBIDDEN) {
                let sql = format!("SELECT DISTINCT … FROM {} WHERE …", d.qualify(&scope.table, scope.schema.as_deref()));
                failed = entry(&sql, if status == StatusCode::FORBIDDEN { "blocked" } else { "error" }, Some(&message), None);
            }
            Ok(finish(refuse(status, &message), failed))
        }
    }
}
