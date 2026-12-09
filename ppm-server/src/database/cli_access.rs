//! What `ppm db list | tables | schema | data | query | run` need from the database layer, in the
//! CLI's own process (`76b70b9d1:src/cli/commands/db-cmd.ts` and the legacy services it calls:
//! `sqlite.service.ts`, `postgres.service.ts`, `mysql.service.ts`). The command's text and exit codes
//! live in `cli/slice_c/db/data.rs`; this module is the saved-connection reads, the older
//! SQLite/server shapes (`{columns, rows, total, page, limit}` with rows as objects), and the audit
//! rows a command writes (`source: "cli"`, `actor: "cli"`).
use super::{
    assistant_exec,
    audit::{self, Caller, Entry, Subject},
    catalog_my, catalog_pg,
    config::{self, Cfg},
    driver::{self, Session},
    query_session,
    sqlite_run::prepare_first,
    sqlite_target, servers,
    sqlsplit::{self, Dialect, LexOptions},
    Failure,
};
use rusqlite::{types::ValueRef, Connection, OpenFlags};
use serde_json::{json, Map, Value};
use std::path::Path;

/// What a saved connection opens: a file, or a server (its stored config, which holds the URL).
pub(crate) type ServerConfig = Cfg;
pub(crate) use super::sqlsplit::Dialect as SqlDialect;

/// `dialectNameOf(type)`.
pub(crate) fn dialect_name(kind: &str) -> SqlDialect {
    match kind {
        "postgres" => SqlDialect::Postgres,
        "sqlite" => SqlDialect::Sqlite,
        _ => SqlDialect::Mysql,
    }
}

/// `isReadOnlyQuery(sql, dialect)`.
pub(crate) fn is_read_only(sql: &str, dialect: SqlDialect) -> bool {
    super::readonly::is_read_only_query(sql, dialect)
}

pub(crate) enum Target {
    File(String),
    Server(Cfg),
}

pub(crate) struct Conn {
    pub id: i64,
    pub name: String,
    pub kind: String,
    pub group: Option<String>,
    pub readonly: bool,
    pub ai_access: bool,
    /// `Err` when the stored config cannot be read: the command that needs it says why.
    pub target: Result<Target, String>,
}

impl Conn {
    /// `cfg.connectionString ?? cfg.path ?? null`, as `ppm db list` shows it.
    pub(crate) fn shown_target(&self) -> Result<Option<(bool, String)>, String> {
        match &self.target {
            Err(e) => Err(e.clone()),
            Ok(Target::File(path)) => Ok(Some((false, path.clone()))),
            Ok(Target::Server(cfg)) => Ok(cfg.text("connectionString").map(|u| (true, u.to_owned()))),
        }
    }
}

fn message(f: Failure) -> String {
    f.1
}

/// `getConnections()`: every saved connection in the sidebar's `(sort_order, id)` order.
pub(crate) fn load(home: &Path, db_file: &str) -> Result<Vec<Conn>, String> {
    let (s, _) = crate::open_offline_server(home, db_file)?;
    let db = crate::storage::open_db_file(&s.home, &s.db_file, Some(s.db_id)).map_err(|e| e.to_string())?;
    let infos = assistant_exec::list_connections_for_assistant(&db).map_err(message)?;
    let rows = servers::all(&db).map_err(message)?;
    let key = if rows.is_empty() { None } else { Some(servers::key(&s).map_err(message)) };
    let mut out = Vec::with_capacity(infos.len());
    for info in infos {
        let target = if info.kind == "sqlite" {
            Ok(Target::File(info.path.clone().unwrap_or_default()))
        } else {
            match (&key, rows.iter().find(|r| r.id == info.id)) {
                (Some(Ok(key)), Some(row)) => servers::open(key, row).map(Target::Server).map_err(message),
                (Some(Err(e)), _) => Err(e.clone()),
                _ => Err("The saved connection's config is missing".to_owned()),
            }
        };
        out.push(Conn {
            id: info.id,
            name: info.name,
            kind: info.kind,
            group: info.group_name,
            readonly: info.readonly,
            ai_access: info.ai_access,
            target,
        });
    }
    Ok(out)
}

/// `Number(text)` as `resolveConnection` reads it: the id it names, when it is an integer.
fn js_integer(text: &str) -> Option<f64> {
    let t = crate::basic::appearance::js_trim(text);
    let n = if t.is_empty() {
        0.0
    } else if let Some((radix, digits)) = [("0x", 16), ("0X", 16), ("0o", 8), ("0O", 8), ("0b", 2), ("0B", 2)]
        .iter()
        .find_map(|(p, r)| t.strip_prefix(p).map(|d| (*r, d)))
    {
        u64::from_str_radix(digits, radix).ok()? as f64
    } else if t.bytes().any(|b| b.is_ascii_alphabetic() && b != b'e' && b != b'E') {
        return None;
    } else {
        t.parse::<f64>().ok()?
    };
    (n.is_finite() && n.fract() == 0.0).then_some(n)
}

/// `resolveConnection`: a number names an id first and then a name; anything else, a name.
pub(crate) fn resolve<'a>(list: &'a [Conn], name_or_id: &str) -> Option<&'a Conn> {
    if let Some(id) = js_integer(name_or_id) {
        if let Some(found) = list.iter().find(|c| c.id as f64 == id) {
            return Some(found);
        }
    }
    list.iter().find(|c| c.name == name_or_id)
}

pub(crate) fn url_has_password(url: &str) -> bool {
    assistant_exec::url_has_password(url)
}

pub(crate) fn url_redact(url: &str) -> String {
    assistant_exec::url_redact(url)
}

/// `sqlitePathRefusal(abs, inAiChat() ? { aiTool: { projectRoots: [] } } : {})`.
pub(crate) fn sqlite_path_refusal(home: &Path, db_file: &str, abs: &str, ai: bool) -> Option<String> {
    let (s, _) = crate::open_offline_server(home, db_file).ok()?;
    if ai {
        assistant_exec::sqlite_path_refusal_ai(&s, abs, &[], None)
    } else {
        sqlite_target::refusal(&s.home, &s.protected, abs)
    }
}

/// `ppmToolOn(savedAiSettings(), tool)`: the stored `ai` settings, `{}` when unreadable.
pub(crate) fn ai_tool_on(home: &Path, db_file: &str, tool: &str) -> bool {
    let ai = (|| {
        let (s, _) = crate::open_offline_server(home, db_file).ok()?;
        let db = crate::storage::open_db_file(&s.home, &s.db_file, Some(s.db_id)).ok()?;
        crate::chat::prepare::config(&db).ok().filter(Value::is_object)
    })()
    .unwrap_or_else(|| json!({}));
    crate::assistant::settings_entries::ppm_tool_on(&ai, tool)
}

// ---- the login a connection asks for ------------------------------------------------------------------------------

/// `asksForPassword(config.passwordMode)`.
pub(crate) fn asks_for_password(cfg: &Cfg) -> bool {
    cfg.asks_for_login()
}

/// `config.passwordMode === "askUser"`.
pub(crate) fn asks_for_user(cfg: &Cfg) -> bool {
    cfg.password_mode() == "askUser"
}

/// `savedLoginUser(config) || DEFAULT_USER[type]`: who a prompt says the password is for.
pub(crate) fn login_name(cfg: &Cfg, typed: Option<&str>, kind: &str) -> String {
    if let Some(user) = typed.filter(|u| !u.is_empty()) {
        return user.to_owned();
    }
    let saved = config::saved_login_user(cfg);
    if !saved.is_empty() {
        return saved;
    }
    if kind == "postgres" { "postgres" } else { "root" }.to_owned()
}

pub(crate) fn with_login(cfg: &Cfg, user: Option<&str>, password: &str) -> Result<Cfg, String> {
    config::with_login(cfg, user, Some(password)).map_err(|e| e.message)
}

// ---- audit --------------------------------------------------------------------------------------------------------

pub(crate) struct Audit<'a> {
    pub home: &'a Path,
    pub conn: &'a Conn,
    pub operation: &'a str,
    pub sql: &'a str,
    pub params: Option<Value>,
}

/// `detectOperation`: the leading keyword, so history can be filtered by intent.
pub(crate) fn detect_operation(sql: &str) -> &'static str {
    let first = crate::basic::appearance::js_trim(sql).split_whitespace().next().unwrap_or("").to_lowercase();
    match first.as_str() {
        "select" | "with" | "show" | "explain" | "pragma" => "select",
        "insert" => "insert",
        "update" => "update",
        "delete" => "delete",
        _ => "other",
    }
}

/// `logCliQuery`: never throws and never exits — a failed audit write is told on stderr.
pub(crate) fn log_query(
    a: &Audit,
    status: &str,
    error: Option<&str>,
    sample: Option<(&[String], &[Map<String, Value>])>,
    row_count: Option<u64>,
    duration_ms: u128,
) {
    let subject = Subject { id: Some(a.conn.id), name: &a.conn.name, db_type: &a.conn.kind };
    let result = sample.map(|(columns, rows)| {
        json!({
            "columns": columns.iter().map(|c| json!({ "name": c })).collect::<Vec<_>>(),
            "rows": rows.iter().map(|r| columns.iter().map(|c| r.get(c).cloned().unwrap_or(Value::Null)).collect::<Vec<_>>()).collect::<Vec<_>>(),
        })
    });
    let entry = Entry {
        sql: a.sql,
        source: "cli",
        operation: a.operation,
        params: a.params.clone(),
        status,
        error,
        count: row_count,
        duration: duration_ms,
        result: result.as_ref(),
    };
    if let Err(Failure(_, why)) = audit::insert(a.home, &subject, &Caller::cli(), &entry) {
        log_error!("query-audit", "failed to write audit log: {why}");
    }
}

// ---- SQLite (`sqlite.service.ts`) ---------------------------------------------------------------------------------

/// A JSON number as JavaScript would write it: a whole value without a fraction.
pub(super) fn number(n: f64) -> Value {
    if !n.is_finite() {
        return Value::Null;
    }
    if n.fract() == 0.0 && n.abs() < 18446744073709551616.0 {
        // JavaScript writes the shortest digits that read back as the double, then zeros (2^62 is 4611686018427388000).
        let text = crate::cli::slice_d::js_number_string(n);
        if let Ok(i) = text.parse::<i64>() {
            return Value::from(i);
        }
        if let Ok(u) = text.parse::<u64>() {
            return Value::from(u);
        }
    }
    serde_json::Number::from_f64(n).map_or(Value::Null, Value::Number)
}

/// A column value as bun:sqlite hands it over: numbers, text, null, and a BLOB as a `Uint8Array`
/// (written as JSON, an object keyed by index).
fn cell(v: ValueRef<'_>) -> Value {
    match v {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(n) => number(n as f64),
        ValueRef::Real(n) => number(n),
        ValueRef::Text(t) => Value::String(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Blob(b) => Value::Object(b.iter().enumerate().map(|(i, x)| (i.to_string(), json!(x))).collect()),
    }
}

fn row_object(names: &[String], row: &rusqlite::Row<'_>) -> rusqlite::Result<Map<String, Value>> {
    let mut object = Map::new();
    for (i, name) in names.iter().enumerate() {
        // A repeated name collapses into one key holding the last value, as in the reference.
        object.insert(name.clone(), cell(row.get_ref(i)?));
    }
    Ok(object)
}

fn rows_of(db: &Connection, sql: &str, params: &[rusqlite::types::Value]) -> rusqlite::Result<Vec<Map<String, Value>>> {
    let mut st = db.prepare(sql)?;
    let names: Vec<String> = st.column_names().into_iter().map(str::to_owned).collect();
    let rows = st.query_map(rusqlite::params_from_iter(params.iter()), |r| row_object(&names, r))?;
    rows.collect()
}

fn db_message(e: rusqlite::Error) -> String {
    message(Failure::from(e))
}

/// `"name"` with the quote doubled.
fn double_quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// `sqliteService` and `readonlySqliteService`: one file, opened the way `open()` does.
pub(crate) struct Sqlite {
    db: Connection,
    readonly: bool,
}

pub(crate) struct QueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Map<String, Value>>,
    pub rows_affected: i64,
    pub select: bool,
    pub execution_time_ms: u64,
    /// The columns whose cells are a Node `Buffer` (PostgreSQL `bytea`): only the driver's type tells one from JSON
    /// that merely looks like it, so the text output asks here.
    pub buffers: Vec<String>,
}

impl QueryResult {
    pub(crate) fn json(&self) -> Value {
        json!({
            "columns": self.columns,
            "rows": self.rows,
            "rowsAffected": self.rows_affected,
            "changeType": if self.select { "select" } else { "modify" },
            "executionTimeMs": self.execution_time_ms,
        })
    }
}

impl Sqlite {
    /// `resolvePath` + `open`. A path that is not absolute is outside "the project" (which, for a
    /// saved connection, is the file's own path), and the PPM folder and its kin are refused.
    pub(crate) fn open(home: &Path, db_file: &str, path: &str, readonly: bool) -> Result<Self, String> {
        let absolute = {
            let b = path.as_bytes();
            path.starts_with('/') || (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'/' || b[2] == b'\\'))
        };
        if !absolute {
            return Err("Access denied: path outside project".to_owned());
        }
        let (s, _) = crate::open_offline_server(home, db_file)?;
        if let Some(refusal) = sqlite_target::refusal(&s.home, &s.protected, path) {
            return Err(refusal);
        }
        let flags = if readonly {
            OpenFlags::SQLITE_OPEN_READ_ONLY
        } else {
            OpenFlags::SQLITE_OPEN_READ_WRITE
        } | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_URI;
        let db = Connection::open_with_flags(path, flags).map_err(db_message)?;
        if !readonly {
            db.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(())).map_err(db_message)?;
            db.execute_batch("PRAGMA foreign_keys = ON").map_err(db_message)?;
        }
        Ok(Self { db, readonly })
    }

    /// `assertReadable`: a read-only file still takes `VACUUM INTO '<path>'`, so the SQL must read as a read.
    fn assert_readable(&self, sql: &str) -> Result<(), ReadonlyRefused> {
        if self.readonly && !super::readonly::is_read_only_query(sql, Dialect::Sqlite) {
            return Err(ReadonlyRefused(
                "Connection is readonly — only SELECT queries allowed. Change this in PPM web UI.".to_owned(),
            ));
        }
        Ok(())
    }

    pub(crate) fn tables(&self) -> Result<Vec<(String, i64)>, String> {
        let names: Vec<String> = {
            let mut st = self
                .db
                .prepare("SELECT name FROM sqlite_schema WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
                .map_err(db_message)?;
            let rows = st.query_map([], |r| r.get::<_, String>(0)).map_err(db_message)?;
            rows.collect::<Result<_, _>>().map_err(db_message)?
        };
        names
            .into_iter()
            .map(|name| {
                // The name is put between quotes as it stands, as the reference does.
                let count: i64 = self
                    .db
                    .query_row(&format!("SELECT COUNT(*) as cnt FROM \"{name}\""), [], |r| r.get(0))
                    .map_err(db_message)?;
                Ok((name, count))
            })
            .collect()
    }

    /// `getTableSchema`: `PRAGMA table_info` plus each column's foreign key and whether it is the rowid alias.
    pub(crate) fn table_schema(&self, table: &str) -> Result<Vec<Value>, String> {
        let cols = rows_of(&self.db, &format!("PRAGMA table_info(\"{table}\")"), &[]).map_err(db_message)?;
        let fks = rows_of(&self.db, &format!("PRAGMA foreign_key_list(\"{table}\")"), &[]).map_err(db_message)?;
        let mut fk_by: Vec<(String, Value)> = Vec::new();
        for fk in &fks {
            let from = fk.get("from").and_then(Value::as_str).unwrap_or("").to_owned();
            let value = json!({ "table": fk["table"], "column": fk["to"] });
            match fk_by.iter_mut().find(|(k, _)| *k == from) {
                Some(slot) => slot.1 = value,
                None => fk_by.push((from, value)),
            }
        }
        let rowid = self.rowid_alias(table).map_err(db_message)?;
        Ok(cols
            .into_iter()
            .map(|mut c| {
                let name = c.get("name").and_then(Value::as_str).unwrap_or("").to_owned();
                c.insert("fk".into(), fk_by.iter().find(|(k, _)| *k == name).map(|(_, v)| v.clone()).unwrap_or(Value::Null));
                c.insert("autoIncrement".into(), json!(rowid.as_deref() == Some(name.as_str())));
                Value::Object(c)
            })
            .collect())
    }

    /// `sqliteRowidAlias`: the single `INTEGER PRIMARY KEY` column, which is the rowid.
    fn rowid_alias(&self, table: &str) -> rusqlite::Result<Option<String>> {
        use rusqlite::OptionalExtension;
        let key: Option<String> = self
            .db
            .query_row("SELECT name FROM pragma_table_info(?1) WHERE pk > 0", [table], |r| r.get(0))
            .optional()?;
        let Some(key) = key else { return Ok(None) };
        let indexed: Option<i64> = self
            .db
            .query_row("SELECT 1 FROM pragma_index_list(?1) WHERE origin = 'pk'", [table], |r| r.get(0))
            .optional()?;
        Ok(indexed.is_none().then_some(key))
    }

    /// `getTableData`. A page or limit that is not a number reaches SQLite as NULL, which it refuses.
    pub(crate) fn table_data(
        &self,
        table: &str,
        page: Option<f64>,
        limit: Option<f64>,
        order_by: Option<&str>,
        desc: bool,
    ) -> Result<Value, String> {
        let from = double_quote(table);
        let total: i64 = self
            .db
            .query_row(&format!("SELECT COUNT(*) as cnt FROM {from}"), [], |r| r.get(0))
            .map_err(db_message)?;
        // JavaScript arithmetic on doubles, as the reference does it.
        let offset = page.zip(limit).map(|(p, l)| (p - 1.0) * l);
        let order = order_by
            .filter(|o| !o.is_empty())
            .map(|o| format!("ORDER BY {} {}", double_quote(o), if desc { "DESC" } else { "ASC" }))
            .unwrap_or_default();
        // bun:sqlite binds a whole number that fits 64 bits as an integer and any other double as a REAL, which LIMIT and
        // OFFSET refuse ("datatype mismatch"); NaN is stored as NULL.
        let bind = |v: Option<f64>| match v {
            Some(n) if n.is_nan() => rusqlite::types::Value::Null,
            Some(n) if n.fract() == 0.0 && n.abs() < 9223372036854775808.0 => rusqlite::types::Value::Integer(n as i64),
            Some(n) => rusqlite::types::Value::Real(n),
            None => rusqlite::types::Value::Null,
        };
        let rows = rows_of(
            &self.db,
            &format!("SELECT rowid, * FROM {from} {order} LIMIT ?1 OFFSET ?2"),
            &[bind(limit), bind(offset)],
        )
        .map_err(db_message)?;
        let schema = rows_of(&self.db, &format!("PRAGMA table_info({from})"), &[]).map_err(db_message)?;
        let mut columns = vec![json!("rowid")];
        columns.extend(schema.iter().map(|c| c["name"].clone()));
        Ok(json!({
            "columns": columns,
            "rows": rows,
            "total": total,
            "page": page.map_or(Value::Null, number),
            "limit": limit.map_or(Value::Null, number),
        }))
    }

    /// `executeQuery`: a read answers its rows, anything else the changes it made.
    pub(crate) fn execute_query(&self, sql: &str) -> Result<QueryResult, QueryFailure> {
        refuse_attach(sql).map_err(QueryFailure::Plain)?;
        self.assert_readable(sql).map_err(QueryFailure::Readonly)?;
        let trimmed = crate::basic::appearance::js_trim(sql).to_uppercase();
        let select = ["SELECT", "WITH", "PRAGMA", "EXPLAIN"].iter().any(|k| trimmed.starts_with(k));
        let started = std::time::Instant::now();
        if select {
            let (mut st, _) = prepare_first(&self.db, sql).map_err(|e| QueryFailure::Plain(db_message(e)))?;
            let names: Vec<String> = st.column_names().into_iter().map(str::to_owned).collect();
            let rows: Vec<Map<String, Value>> = st
                .query_map([], |r| row_object(&names, r))
                .and_then(|rows| rows.collect())
                .map_err(|e| QueryFailure::from_sqlite(e))?;
            let columns = rows.first().map(|r| r.keys().cloned().collect()).unwrap_or_default();
            return Ok(QueryResult {
                buffers: Vec::new(),
                columns,
                rows,
                rows_affected: 0,
                select: true,
                execution_time_ms: started.elapsed().as_millis() as u64,
            });
        }
        // `db.run`: every statement of the text, and the changes they made together.
        let before = self.db.total_changes();
        self.db.execute_batch(sql).map_err(QueryFailure::from_sqlite)?;
        Ok(QueryResult {
            buffers: Vec::new(),
            columns: vec![],
            rows: vec![],
            rows_affected: (self.db.total_changes() - before) as i64,
            select: false,
            execution_time_ms: started.elapsed().as_millis() as u64,
        })
    }

    /// `executeScript`: the whole file at once.
    pub(crate) fn execute_script(&self, sql: &str) -> Result<u64, QueryFailure> {
        refuse_attach(sql).map_err(QueryFailure::Plain)?;
        self.assert_readable(sql).map_err(QueryFailure::Readonly)?;
        let started = std::time::Instant::now();
        self.db.execute_batch(sql).map_err(QueryFailure::from_sqlite)?;
        Ok(started.elapsed().as_millis() as u64)
    }
}

/// `assertNoAttachStatement`.
fn refuse_attach(sql: &str) -> Result<(), String> {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r"(?i)\b(?:ATTACH|DETACH)\b").unwrap());
    if re.is_match(&super::grid::strip_sql_noise(sql)) {
        return Err("ATTACH and DETACH are not allowed".to_owned());
    }
    Ok(())
}

/// A write a readonly connection refused: PPM's own check, or the database's.
pub(crate) struct ReadonlyRefused(pub String);

pub(crate) enum QueryFailure {
    Plain(String),
    /// `isReadonlyRefusal`, with the message `readonlyRefusalMessage` gives.
    Readonly(ReadonlyRefused),
}

impl QueryFailure {
    fn from_sqlite(e: rusqlite::Error) -> Self {
        let readonly = matches!(&e, rusqlite::Error::SqliteFailure(f, _) if f.code == rusqlite::ErrorCode::ReadOnly);
        let text = db_message(e);
        if readonly {
            QueryFailure::Readonly(ReadonlyRefused(format!("Connection is readonly — the database refused a write: {text}")))
        } else {
            QueryFailure::Plain(text)
        }
    }
}

// ---- PostgreSQL and MySQL (`postgres.service.ts`, `mysql.service.ts`) --------------------------------------------------

fn address_of(cfg: &Cfg) -> String {
    driver::Target::of(cfg).map(|t| t.address()).unwrap_or_default()
}

pub(crate) struct ServerTable {
    pub schema: String,
    pub name: String,
    pub row_count: i64,
}

pub(crate) async fn server_tables(cfg: &Cfg, readonly: bool) -> Result<Vec<ServerTable>, String> {
    let tables = driver::list_tables(cfg, readonly).await.map_err(|e| e.message)?;
    Ok(tables.into_iter().map(|t| ServerTable { schema: t.schema, name: t.name, row_count: t.row_count }).collect())
}

pub(crate) async fn server_schema(cfg: &Cfg, readonly: bool, table: &str, schema: Option<&str>) -> Result<Value, String> {
    let address = address_of(cfg);
    match driver::connect(cfg, readonly).await.map_err(|e| e.message)? {
        Session::Pg(client) => catalog_pg::table_schema(&client, table, schema.unwrap_or("public"))
            .await
            .map_err(|e| driver::pg_error(&e, &address).message),
        Session::My(mut conn) => {
            let out = catalog_my::table_schema(&mut conn, table, schema).await.map_err(|e| driver::my_error(&e, &address).message);
            let _ = conn.disconnect().await;
            out
        }
    }
}

/// `getTableData` on a server, with the columns whose cells are a Node `Buffer` (see `QueryResult::buffers`).
pub(crate) async fn server_data(
    cfg: &Cfg,
    readonly: bool,
    table: &str,
    schema: Option<&str>,
    page: f64,
    limit: f64,
    order_by: Option<&str>,
    desc: bool,
) -> Result<(Value, Vec<String>), String> {
    let address = address_of(cfg);
    match driver::connect(cfg, readonly).await.map_err(|e| e.message)? {
        Session::Pg(client) => {
            let (data, cols) = catalog_pg::table_page_js(&client, table, schema.unwrap_or("public"), page, limit, order_by, desc, super::rows::pg_scalar)
                .await
                .map_err(|e| driver::pg_error(&e, &address).message)?;
            Ok((data, cols.into_iter().filter(|c| c.type_name == "bytea").map(|c| c.name).collect()))
        }
        Session::My(mut conn) => {
            let out = catalog_my::table_data_js(&mut conn, table, schema, page, limit, order_by, desc)
                .await
                .map_err(|e| driver::my_error(&e, &address).message);
            let _ = conn.disconnect().await;
            out.map(|data| (data, Vec::new()))
        }
    }
}

/// The Query tab hands a binary value over as `{"$binary", "size"}`; the older `executeQuery` returned a
/// Node `Buffer`, which JSON writes as `{"type": "Buffer", "data": [...]}`.
fn buffer_of(value: &Value, mysql: bool) -> Value {
    use base64::{engine::general_purpose::STANDARD, Engine};
    match value.get("$binary").and_then(Value::as_str).and_then(|b| STANDARD.decode(b).ok()) {
        // mysql2 hands the driver's own marker through untouched: `{"$binary": <base64>, "size": <bytes>}`.
        Some(bytes) if mysql => json!({ "$binary": value["$binary"], "size": bytes.len() }),
        Some(bytes) => json!({ "type": "Buffer", "data": bytes }),
        None => value.clone(),
    }
}

/// `executeQuery` on a server: the last result that had columns, with rows as objects.
pub(crate) async fn server_query(cfg: &Cfg, readonly: bool, sql: &str) -> Result<QueryResult, QueryFailure> {
    match query_session::run_query(cfg, readonly, sql).await {
        Ok(r) => {
            let names: Vec<String> = r.cols.iter().map(|c| c.name.clone()).collect();
            // mysql2 answers the column list itself, with a repeated name made unique (`a (2)`); postgres.js
            // answers rows only, so its list is the first row's keys and a repeated name collapses.
            let mysql = cfg.kind() != "postgres";
            let names = if mysql { audit::unique_column_keys(&names) } else { names };
            let rows: Vec<Map<String, Value>> = r
                .rows
                .iter()
                .map(|row| {
                    let mut object = Map::new();
                    for (name, value) in names.iter().zip(row) {
                        object.insert(name.clone(), buffer_of(value, mysql));
                    }
                    object
                })
                .collect();
            let columns = if mysql && r.select {
                names.clone()
            } else {
                rows.first().map(|r| r.keys().cloned().collect()).unwrap_or_default()
            };
            // A repeated name keeps the last column's value, so it keeps the last column's type too.
            let buffers: Vec<String> = if mysql {
                Vec::new()
            } else {
                let mut last: Vec<(&String, bool)> = Vec::new();
                for (name, col) in names.iter().zip(&r.cols) {
                    match last.iter_mut().find(|(n, _)| *n == name) {
                        Some(entry) => entry.1 = col.type_name == "bytea",
                        None => last.push((name, col.type_name == "bytea")),
                    }
                }
                last.into_iter().filter(|(_, bytes)| *bytes).map(|(n, _)| n.clone()).collect()
            };
            Ok(QueryResult {
                buffers,
                columns,
                rows,
                rows_affected: if r.select { 0 } else { r.rows_affected as i64 },
                select: r.select,
                execution_time_ms: r.millis as u64,
            })
        }
        Err(e) if e.refusal => {
            let text = if e.message.starts_with("Connection is readonly") {
                e.message
            } else {
                format!("Connection is readonly — the database refused a write: {}", e.message)
            };
            Err(QueryFailure::Readonly(ReadonlyRefused(text)))
        }
        Err(e) => Err(QueryFailure::Plain(e.message)),
    }
}

/// `executeScript` on a server: PostgreSQL in one transaction (the script's own `BEGIN`/`COMMIT` are
/// dropped), MySQL statement by statement in autocommit. The statements run and how long it took.
pub(crate) async fn server_script(cfg: &Cfg, readonly: bool, sql: &str) -> Result<(u64, u64), QueryFailure> {
    let started = std::time::Instant::now();
    let postgres = cfg.kind() == "postgres";
    let dialect = if postgres { Dialect::Postgres } else { Dialect::Mysql };
    let tx_control = regex::Regex::new(r"(?i)^(BEGIN|COMMIT|ROLLBACK|END)(;|\s|$)").unwrap();
    let mut statements = sqlsplit::split_sql_statements(sql, dialect, LexOptions::default());
    if postgres {
        statements.retain(|s| !tx_control.is_match(s));
        if statements.is_empty() {
            return Ok((0, 0));
        }
    }
    let plain = |m: String| QueryFailure::Plain(m);
    let refused = |m: String| {
        if m.contains("read-only transaction") || m.contains("READ ONLY") {
            QueryFailure::Readonly(ReadonlyRefused(format!("Connection is readonly — the database refused a write: {m}")))
        } else {
            QueryFailure::Plain(m)
        }
    };
    let address = address_of(cfg);
    match driver::connect(cfg, readonly).await.map_err(|e| plain(e.message))? {
        Session::Pg(client) => {
            client.simple_query("BEGIN").await.map_err(|e| refused(driver::pg_error(&e, &address).message))?;
            for statement in &statements {
                if let Err(e) = client.simple_query(statement).await {
                    let _ = client.simple_query("ROLLBACK").await;
                    return Err(refused(driver::pg_error(&e, &address).message));
                }
            }
            client.simple_query("COMMIT").await.map_err(|e| refused(driver::pg_error(&e, &address).message))?;
        }
        Session::My(mut conn) => {
            use mysql_async::prelude::Queryable;
            for statement in &statements {
                if let Err(e) = conn.query_drop(statement).await {
                    let _ = conn.disconnect().await;
                    return Err(refused(driver::my_error(&e, &address).message));
                }
            }
            let _ = conn.disconnect().await;
        }
    }
    Ok((statements.len() as u64, started.elapsed().as_millis() as u64))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn(id: i64, name: &str) -> Conn {
        Conn { id, name: name.into(), kind: "sqlite".into(), group: None, readonly: true, ai_access: true, target: Ok(Target::File("/x".into())) }
    }

    #[test]
    fn a_number_names_an_id_first_and_then_a_name() {
        let list = vec![conn(1, "alpha"), conn(2, "7"), conn(7, "seven")];
        assert_eq!(resolve(&list, "1").map(|c| c.name.as_str()), Some("alpha"));
        assert_eq!(resolve(&list, " 7 ").map(|c| c.name.as_str()), Some("seven"));
        assert_eq!(resolve(&list, "0x2").map(|c| c.name.as_str()), Some("7"));
        assert_eq!(resolve(&list, "alpha").map(|c| c.name.as_str()), Some("alpha"));
        // `Number("")` is 0, which names no id, and the empty name is no connection either.
        assert!(resolve(&list, "").is_none());
        assert!(resolve(&list, "1.5").is_none());
        assert!(resolve(&list, "nope").is_none());
    }

    #[test]
    fn the_operation_is_the_leading_keyword() {
        assert_eq!(detect_operation("  SELECT 1"), "select");
        assert_eq!(detect_operation("with x as (select 1) select * from x"), "select");
        assert_eq!(detect_operation("pragma table_info(t)"), "select");
        assert_eq!(detect_operation("Insert into t values (1)"), "insert");
        assert_eq!(detect_operation("create table t(a)"), "other");
        assert_eq!(detect_operation(""), "other");
    }

    #[test]
    fn sqlite_numbers_come_back_as_javascript_writes_them() {
        assert_eq!(number(3.0), json!(3));
        assert_eq!(number(2.5), json!(2.5));
        assert_eq!(number(9007199254740993_i64 as f64), json!(9007199254740992_i64));
    }

    #[test]
    fn attach_is_refused_outside_literals_and_comments() {
        assert!(refuse_attach("ATTACH DATABASE 'x' AS y").is_err());
        assert!(refuse_attach("select /* x */ 1; detach y").is_err());
        assert!(refuse_attach("select 'attach'").is_ok());
        assert!(refuse_attach("select 1 -- attach").is_ok());
    }
}
