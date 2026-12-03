//! Database execution, connection lookup, URL secret checks, and AI SQLite path guards used by the
//! PPM Assistant's database tools (`assistant/db_tools.rs`, `assistant/db_write_old_rows.rs`,
//! `assistant/db_connection_tools.rs`).
//!
//! Lives inside `database` so it reuses the exact same saved-connection schema, SQLite authorizer,
//! `QuerySession`, `readonly::is_read_only_query`, `audit::insert`, `config::normalize`, and
//! `sqlite_target::refusal` that the HTTP routes and `ppm-db` MCP endpoint use.
use super::{
    assistant_proof::table::dialect_of,
    audit::{self, Caller, Entry, Subject},
    config, introspect_routes, query,
    query_session::{self, QuerySession},
    readonly::{self, READONLY_MESSAGE},
    servers, sqlite_run,
    sqlite_target::{self, Target},
    url::{self, Engine, Parse},
    *,
};
use crate::assistant::private_paths::{self, Places};
use regex::Regex;
use rusqlite::{
    hooks::{AuthAction, AuthContext, Authorization},
    OptionalExtension,
};
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, OnceLock,
    },
    time::{Duration, Instant},
};

pub(crate) const READ_ONLY_RUN_MESSAGE: &str = "Only a plain read runs here — this statement may change data.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SavedConnectionInfo {
    pub id: i64,
    pub name: String,
    pub kind: String,
    pub group_name: Option<String>,
    pub color: Option<String>,
    pub readonly: bool,
    pub ai_access: bool,
    pub path: Option<String>,
    /// Native canonical filesystem path captured when reading a SQLite row (preserves non-UTF-8 bytes and detects symlink retargeting).
    pub real_path: Option<PathBuf>,
    /// Native file identity `(dev, ino)` / `(volume_serial, file_index)` captured alongside `real_path` (detects same-path file replacement).
    pub file_id: Option<(u64, u64)>,
    /// Sealed `saved_servers.config` blob (changes on any URL/host/port/db/user/password/SSH/SSL update).
    pub server_config: Option<String>,
    pub updated_at: String,
    pub sort_order: i64,
}

impl SavedConnectionInfo {
    /// Whether `current` still names the exact same target and revision approved by a `db_query` card.
    pub(crate) fn same_approved_target(&self, current: &Self) -> bool {
        self.id == current.id
            && self.kind == current.kind
            && self.name == current.name
            && self.path == current.path
            && self.real_path == current.real_path
            && self.file_id == current.file_id
            && self.server_config == current.server_config
            && self.updated_at == current.updated_at
    }

    /// Whether `current` is unchanged across every configurable field (used to guard `db_connection_delete` / `edit`).
    pub(crate) fn same_snapshot(&self, current: &Self) -> bool {
        self.same_approved_target(current)
            && self.group_name == current.group_name
            && self.color == current.color
            && self.readonly == current.readonly
            && self.ai_access == current.ai_access
    }
}

fn sqlite_row(r: &rusqlite::Row) -> rusqlite::Result<SavedConnectionInfo> {
    let path: String = r.get(6)?;
    let real_path = sqlite_real_path_native(&path, None);
    let file_id = crate::storage::platform_win::file_identity_path(&real_path, false)
        .ok()
        .map(|(dev, ino, _)| (dev, ino));
    Ok(SavedConnectionInfo {
        id: r.get(0)?,
        name: r.get(1)?,
        kind: "sqlite".into(),
        group_name: r.get(2)?,
        color: r.get(3)?,
        readonly: r.get::<_, i64>(4)? != 0,
        ai_access: r.get::<_, i64>(5)? != 0,
        path: Some(path),
        real_path: Some(real_path),
        file_id,
        server_config: None,
        sort_order: r.get(7)?,
        updated_at: r.get(8)?,
    })
}

fn server_row(r: &rusqlite::Row) -> rusqlite::Result<SavedConnectionInfo> {
    Ok(SavedConnectionInfo {
        id: r.get(0)?,
        kind: r.get(1)?,
        name: r.get(2)?,
        group_name: r.get(3)?,
        color: r.get(4)?,
        readonly: r.get::<_, i64>(5)? != 0,
        ai_access: r.get::<_, i64>(6)? != 0,
        path: None,
        real_path: None,
        file_id: None,
        server_config: Some(r.get(8)?),
        sort_order: r.get(7)?,
        updated_at: r.get(9)?,
    })
}

fn server_info_from_row(r: &servers::Row) -> SavedConnectionInfo {
    SavedConnectionInfo {
        id: r.id,
        kind: r.kind.clone(),
        name: r.name.clone(),
        group_name: r.group_name.clone(),
        color: r.color.clone(),
        readonly: r.readonly != 0,
        ai_access: r.ai_access != 0,
        path: None,
        real_path: None,
        file_id: None,
        server_config: Some(r.config.clone()),
        updated_at: r.updated_at.clone(),
        sort_order: r.sort_order,
    }
}

const SQLITE_SELECT: &str =
    "SELECT id,name,group_name,color,readonly,ai_access,path,sort_order,COALESCE(updated_at,'') FROM saved_sqlite";
const SERVER_SELECT: &str =
    "SELECT id,type,name,group_name,color,readonly,ai_access,sort_order,config,COALESCE(updated_at,'') FROM saved_servers";

/// Every saved connection (both SQLite and server), in the sidebar's `(sort_order, id)` order.
pub(crate) fn list_connections_for_assistant(db: &Connection) -> Result<Vec<SavedConnectionInfo>, Failure> {
    servers::schema(db)?;
    let mut out = Vec::new();
    let mut st = db.prepare(SQLITE_SELECT)?;
    for r in st.query_map([], sqlite_row)? {
        out.push(r?);
    }
    let mut st = db.prepare(SERVER_SELECT)?;
    for r in st.query_map([], server_row)? {
        out.push(r?);
    }
    out.sort_by_key(|c| (c.sort_order, c.id));
    Ok(out)
}

fn find_sqlite_by_id(db: &Connection, id: i64) -> Result<Option<SavedConnectionInfo>, Failure> {
    Ok(db.query_row(&format!("{SQLITE_SELECT} WHERE id=?1"), [id], sqlite_row).optional()?)
}

pub(crate) fn find_connection_by_id(db: &Connection, id: i64) -> Result<Option<SavedConnectionInfo>, Failure> {
    servers::schema(db)?;
    if let Some(c) = db.query_row(&format!("{SERVER_SELECT} WHERE id=?1"), [id], server_row).optional()? {
        return Ok(Some(c));
    }
    find_sqlite_by_id(db, id)
}

fn find_connection_by_name(db: &Connection, name: &str) -> Result<Option<SavedConnectionInfo>, Failure> {
    servers::schema(db)?;
    if let Some(c) = db.query_row(&format!("{SERVER_SELECT} WHERE name=?1"), [name], server_row).optional()? {
        return Ok(Some(c));
    }
    Ok(db.query_row(&format!("{SQLITE_SELECT} WHERE name=?1"), [name], sqlite_row).optional()?)
}

fn json_integer(v: &Value) -> Option<i64> {
    let n = v.as_f64()?;
    (n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0).then_some(n as i64)
}

/// Finds a saved connection by id or name and verifies `ai_access != 0`, matching TS `findAiConnection`.
pub(crate) fn find_ai_connection_full(db: &Connection, reference: &Value) -> Result<SavedConnectionInfo, String> {
    let found = if reference.is_number() {
        json_integer(reference).and_then(|id| find_connection_by_id(db, id).ok().flatten())
    } else if let Some(raw) = reference.as_str() {
        let trimmed = js_trim(raw);
        if trimmed.is_empty() {
            None
        } else if trimmed.bytes().all(|b| b.is_ascii_digit()) {
            trimmed
                .parse::<i64>()
                .ok()
                .and_then(|id| find_connection_by_id(db, id).ok().flatten())
                .or_else(|| find_connection_by_name(db, trimmed).ok().flatten())
        } else {
            find_connection_by_name(db, trimmed).ok().flatten()
        }
    } else {
        None
    };
    let Some(conn) = found else {
        return Err("No saved connection has that id or name. Call db_list_connections for the list.".into());
    };
    if !conn.ai_access {
        return Err(format!(
            "Connection \"{}\" is not available to the AI: \"Available to the AI chat\" is off in its settings in PPM. Ask the user to do this themselves, or to turn that setting on.",
            conn.name
        ));
    }
    Ok(conn)
}

// ---- Query execution & audit -------------------------------------------------------------------------------------

pub(crate) struct QueryOutcome {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
    pub rows_affected: u64,
    pub change_type: &'static str,
    pub truncated: bool,
    pub execution_time_ms: u64,
}

pub(crate) enum RunQueryResult {
    Ok(QueryOutcome),
    Blocked(String),
    Failed(String),
}

pub(crate) fn audit_blocked(home: &Path, conn: &SavedConnectionInfo, sql: &str, ua: &str, error: &str) {
    let subject = Subject { id: Some(conn.id), name: &conn.name, db_type: &conn.kind };
    let caller = Caller::agent(ua);
    let entry = Entry {
        sql,
        source: "editor",
        operation: audit::operation(sql),
        params: None,
        status: "blocked",
        error: Some(error),
        count: None,
        duration: 0,
        result: None,
    };
    let _ = audit::insert(home, &subject, &caller, &entry);
}

pub(crate) fn audit_write_tx(
    home: &Path,
    conn: &SavedConnectionInfo,
    sql: &str,
    ua: &str,
    status: &'static str,
    error: Option<&str>,
    row_count: Option<u64>,
    duration: u128,
) {
    let subject = Subject { id: Some(conn.id), name: &conn.name, db_type: &conn.kind };
    let caller = Caller::agent(ua);
    let entry = Entry {
        sql,
        source: "editor",
        operation: audit::operation(sql),
        params: None,
        status,
        error,
        count: row_count,
        duration,
        result: None,
    };
    let _ = audit::insert(home, &subject, &caller, &entry);
}

async fn response_error_message(resp: axum::response::Response) -> String {
    let status = resp.status().as_u16();
    let bytes = axum::body::to_bytes(resp.into_body(), 65536).await.unwrap_or_default();
    serde_json::from_slice::<Value>(&bytes)
        .ok()
        .and_then(|v| v["error"].as_str().map(str::to_owned))
        .unwrap_or_else(|| format!("Connection unavailable (HTTP {status})"))
}

/// Runs one query on a saved connection and audits it as the Assistant (`runConnectionQuery`).
pub(crate) async fn run_connection_query(
    s: &Server,
    conn: &SavedConnectionInfo,
    sql: &str,
    ua: &str,
    force_readonly: bool,
    timeout_ms: Option<u64>,
) -> RunQueryResult {
    let started = Instant::now();
    let dialect = dialect_of(&conn.kind).0;
    let readonly = conn.readonly || force_readonly;
    let subject_name = conn.name.clone();
    let subject_kind = conn.kind.clone();
    let subject_id = conn.id;
    let home = s.home.clone();
    let log = |status: &'static str, error: Option<&str>, count: Option<u64>, sample: Option<&Value>| {
        let subject = Subject { id: Some(subject_id), name: &subject_name, db_type: &subject_kind };
        let caller = Caller::agent(ua);
        let entry = Entry {
            sql,
            source: "editor",
            operation: audit::operation(sql),
            params: None,
            status,
            error,
            count,
            duration: started.elapsed().as_millis(),
            result: sample,
        };
        let _ = audit::insert(&home, &subject, &caller, &entry);
    };

    if readonly && !readonly::is_read_only_query(sql, dialect) {
        let msg = if conn.readonly { READONLY_MESSAGE } else { READ_ONLY_RUN_MESSAGE };
        log("blocked", Some(msg), None, None);
        return RunQueryResult::Blocked(msg.to_owned());
    }

    if conn.kind == "sqlite" {
        let path = conn.path.clone().unwrap_or_default();
        let target = match &conn.real_path {
            Some(real) => Target::saved_target_native(s, conn.id, &conn.name, &path, real.clone(), conn.file_id, conn.readonly),
            None => Target::saved_target(s, conn.id, &conn.name, &path, conn.readonly),
        };
        let sql_owned = sql.to_owned();
        let res = tokio::task::spawn_blocking(move || run_sqlite_blocking(target, readonly, &sql_owned, timeout_ms)).await;
        match res {
            Ok(Ok(out)) => {
                let cols_json: Vec<Value> = out.columns.iter().map(|n| json!({"name": n})).collect();
                let sample = json!({"columns": cols_json, "rows": out.rows});
                let count = if out.change_type == "select" { out.rows.len() as u64 } else { out.rows_affected };
                log("ok", None, Some(count), Some(&sample));
                RunQueryResult::Ok(out)
            }
            Ok(Err(SqliteErr::Blocked(msg))) => {
                log("blocked", Some(&msg), None, None);
                RunQueryResult::Blocked(msg)
            }
            Ok(Err(SqliteErr::Failed(msg))) => {
                log("error", Some(&msg), None, None);
                RunQueryResult::Failed(msg)
            }
            Err(e) => {
                let msg = e.to_string();
                log("error", Some(&msg), None, None);
                RunQueryResult::Failed(msg)
            }
        }
    } else {
        let ready = match introspect_routes::ready(s, conn.id.to_string(), &Params::new(), true).await {
            Ok(r) => r,
            Err(resp) => {
                let msg = response_error_message(resp).await;
                log("error", Some(&msg), None, None);
                return RunQueryResult::Failed(msg);
            }
        };
        match query_session::run_query_with_timeout(&ready.cfg, readonly, sql, timeout_ms).await {
            Ok(r) => {
                let columns: Vec<String> = r.cols.iter().map(|c| c.name.clone()).collect();
                let cols_json: Vec<Value> = columns.iter().map(|n| json!({"name": n})).collect();
                let sample = json!({"columns": cols_json, "rows": r.rows});
                let change_type = if r.select { "select" } else { "modify" };
                let count = if r.select { r.rows.len() as u64 } else { r.rows_affected };
                log("ok", None, Some(count), Some(&sample));
                RunQueryResult::Ok(QueryOutcome {
                    columns,
                    rows: r.rows,
                    rows_affected: r.rows_affected,
                    change_type,
                    truncated: false,
                    execution_time_ms: r.millis as u64,
                })
            }
            Err(e) if e.refusal => {
                let msg = if e.message == READONLY_MESSAGE {
                    e.message
                } else {
                    format!("Connection is readonly — the database refused a write: {}", e.message)
                };
                log("blocked", Some(&msg), None, None);
                RunQueryResult::Blocked(msg)
            }
            Err(e) => {
                log("error", Some(&e.message), None, None);
                RunQueryResult::Failed(e.message)
            }
        }
    }
}

enum SqliteErr {
    Blocked(String),
    Failed(String),
}

fn run_sqlite_blocking(target: Target, readonly: bool, sql: &str, timeout_ms: Option<u64>) -> Result<QueryOutcome, SqliteErr> {
    let mut db = target.open(readonly).map_err(|f| SqliteErr::Failed(f.1))?;
    if !readonly {
        let _ = db.execute_batch("PRAGMA foreign_keys=ON");
    }
    db.authorizer(Some(|ctx: AuthContext<'_>| match ctx.action {
        AuthAction::Attach { .. } | AuthAction::Detach { .. } => Authorization::Deny,
        _ => Authorization::Allow,
    }))
    .map_err(|e| SqliteErr::Failed(Failure::from(e).1))?;

    let timed_out = Arc::new(AtomicBool::new(false));
    if let Some(ms) = timeout_ms.filter(|&m| m > 0) {
        let deadline = Instant::now() + Duration::from_millis(ms);
        let flag = timed_out.clone();
        let _ = db.progress_handler(
            10_000,
            Some(move || {
                if Instant::now() >= deadline {
                    flag.store(true, Ordering::Relaxed);
                    true
                } else {
                    false
                }
            }),
        );
    }

    let started = Instant::now();
    let run = || -> Result<QueryOutcome, Failure> {
        let (mut stmt, more) = sqlite_run::prepare_first(&db, sql)?;
        let columns: Vec<String> = stmt.columns().map(|col| col.name().to_owned()).collect();
        let select = !columns.is_empty();
        let mut rows = Vec::new();
        let rows_affected = if select {
            let mut cursor = stmt.raw_query();
            while let Some(row) = cursor.next()? {
                let mut values = Vec::with_capacity(columns.len());
                for i in 0..columns.len() {
                    values.push(query::cell(row.get_ref(i)?));
                }
                rows.push(values);
            }
            0u64
        } else {
            let before = db.total_changes();
            if more {
                drop(stmt);
                db.execute_batch(sql)?;
            } else {
                stmt.raw_execute()?;
            }
            db.total_changes() - before
        };
        Ok(QueryOutcome {
            columns,
            rows,
            rows_affected,
            change_type: if select { "select" } else { "modify" },
            truncated: false,
            execution_time_ms: started.elapsed().as_millis() as u64,
        })
    };

    match run() {
        Ok(out) => Ok(out),
        Err(f) => {
            if timed_out.load(Ordering::Relaxed) {
                return Err(SqliteErr::Failed(format!("Query timed out after {}ms", timeout_ms.unwrap_or(0))));
            }
            if f.1.contains("readonly database") {
                return Err(SqliteErr::Blocked(format!("Connection is readonly — the database refused a write: {}", f.1)));
            }
            if f.1 == "not authorized" {
                return Err(SqliteErr::Failed("ATTACH and DETACH are not allowed".into()));
            }
            Err(SqliteErr::Failed(f.1))
        }
    }
}

/// The concrete connection target bound to an approved `db_query` card: opening uses this pinned
/// target directly instead of re-querying the saved connection by id.
pub(crate) enum ApprovedTarget {
    Sqlite { info: SavedConnectionInfo, real_path: PathBuf, file_id: Option<(u64, u64)> },
    Server { info: SavedConnectionInfo, cfg: config::Cfg },
}

impl ApprovedTarget {
    pub(crate) fn info(&self) -> &SavedConnectionInfo {
        match self {
            Self::Sqlite { info, .. } | Self::Server { info, .. } => info,
        }
    }
}

pub(crate) enum TargetCheckErr {
    /// Connection was deleted or `ai_access` was turned off while the card waited.
    Hidden(SavedConnectionInfo),
    /// Connection was switched to read-only while a write card waited.
    MadeReadonly(SavedConnectionInfo),
    /// Same-id target/config/name/kind/revision changed while the card waited.
    Changed(SavedConnectionInfo),
    /// Approved target still matches, but its server login/driver/config is currently unavailable.
    Unavailable(String),
}

enum ResolvedInner {
    Target(ApprovedTarget),
    Err(TargetCheckErr),
    GuardResp(axum::response::Response),
}

/// Re-verifies `approved` against the live `saved_sqlite` / `saved_servers` row inside one DB read
/// and binds the exact target (`real_path` for SQLite, decrypted `Cfg` for server) that will be opened.
pub(crate) async fn resolve_approved_target(
    s: &Server,
    approved: &SavedConnectionInfo,
    sql: &str,
) -> Result<ApprovedTarget, TargetCheckErr> {
    let state = s.clone();
    let expected = approved.clone();
    let sql_owned = sql.to_owned();
    let resolved = api::db(s.clone(), move |db| {
        servers::schema(db)?;
        if expected.kind == "sqlite" {
            let Some(now) = find_sqlite_by_id(db, expected.id)? else {
                if let Some(other) = servers::find_by_id_strict(db, expected.id)? {
                    return Ok(ResolvedInner::Err(TargetCheckErr::Changed(server_info_from_row(&other))));
                }
                return Ok(ResolvedInner::Err(TargetCheckErr::Hidden(expected)));
            };
            if !now.ai_access {
                return Ok(ResolvedInner::Err(TargetCheckErr::Hidden(now)));
            }
            if now.readonly && !readonly::is_read_only_query(&sql_owned, super::sqlsplit::Dialect::Sqlite) {
                return Ok(ResolvedInner::Err(TargetCheckErr::MadeReadonly(now)));
            }
            if !expected.same_approved_target(&now) {
                return Ok(ResolvedInner::Err(TargetCheckErr::Changed(now)));
            }
            let real_path = now.real_path.clone().unwrap_or_default();
            let file_id = now.file_id;
            return Ok(ResolvedInner::Target(ApprovedTarget::Sqlite { info: now, real_path, file_id }));
        }

        let Some(row) = servers::find_by_id_strict(db, expected.id)? else {
            if let Some(other) = find_sqlite_by_id(db, expected.id)? {
                return Ok(ResolvedInner::Err(TargetCheckErr::Changed(other)));
            }
            return Ok(ResolvedInner::Err(TargetCheckErr::Hidden(expected)));
        };
        let now = server_info_from_row(&row);
        if !now.ai_access {
            return Ok(ResolvedInner::Err(TargetCheckErr::Hidden(now)));
        }
        let dialect = dialect_of(&now.kind).0;
        if now.readonly && !readonly::is_read_only_query(&sql_owned, dialect) {
            return Ok(ResolvedInner::Err(TargetCheckErr::MadeReadonly(now)));
        }
        if !expected.same_approved_target(&now) {
            return Ok(ResolvedInner::Err(TargetCheckErr::Changed(now)));
        }
        match servers::guard(&state, db, row, None, false) {
            Err(resp) => Ok(ResolvedInner::GuardResp(resp)),
            Ok(opened) => match opened.cfg {
                Some(cfg) => Ok(ResolvedInner::Target(ApprovedTarget::Server { info: now, cfg })),
                None => Ok(ResolvedInner::Err(TargetCheckErr::Unavailable(
                    "A saved connection's config could not be decrypted".into(),
                ))),
            },
        }
    })
    .await
    .map_err(|e| TargetCheckErr::Unavailable(e.1))?;

    match resolved {
        ResolvedInner::Target(t) => Ok(t),
        ResolvedInner::Err(e) => Err(e),
        ResolvedInner::GuardResp(resp) => Err(TargetCheckErr::Unavailable(response_error_message(resp).await)),
    }
}

/// Runs one query strictly against an already-verified `ApprovedTarget` (no second DB lookup by id).
pub(crate) async fn run_approved_target_query(
    s: &Server,
    target: &ApprovedTarget,
    sql: &str,
    ua: &str,
    force_readonly: bool,
    timeout_ms: Option<u64>,
) -> RunQueryResult {
    let conn = target.info();
    let started = Instant::now();
    let dialect = dialect_of(&conn.kind).0;
    let readonly = conn.readonly || force_readonly;
    let subject_name = conn.name.clone();
    let subject_kind = conn.kind.clone();
    let subject_id = conn.id;
    let home = s.home.clone();
    let log = |status: &'static str, error: Option<&str>, count: Option<u64>, sample: Option<&Value>| {
        let subject = Subject { id: Some(subject_id), name: &subject_name, db_type: &subject_kind };
        let caller = Caller::agent(ua);
        let entry = Entry {
            sql,
            source: "editor",
            operation: audit::operation(sql),
            params: None,
            status,
            error,
            count,
            duration: started.elapsed().as_millis(),
            result: sample,
        };
        let _ = audit::insert(&home, &subject, &caller, &entry);
    };

    if readonly && !readonly::is_read_only_query(sql, dialect) {
        let msg = if conn.readonly { READONLY_MESSAGE } else { READ_ONLY_RUN_MESSAGE };
        log("blocked", Some(msg), None, None);
        return RunQueryResult::Blocked(msg.to_owned());
    }

    match target {
        ApprovedTarget::Sqlite { info, real_path, file_id } => {
            let cur_id = crate::storage::platform_win::file_identity_path(real_path, false)
                .ok()
                .map(|(dev, ino, _)| (dev, ino));
            if info.path.as_deref().is_some_and(|p| sqlite_real_path_native(p, None) != *real_path)
                || cur_id != *file_id
            {
                let msg = format!(
                    "\"{}\" changed while the approval waited. Read db_list_connections and ask again.",
                    info.name
                );
                log("blocked", Some(&msg), None, None);
                return RunQueryResult::Blocked(msg);
            }
            let raw_path = info.path.as_deref().unwrap_or("");
            let target = Target::saved_target_native(s, info.id, &info.name, raw_path, real_path.clone(), *file_id, info.readonly);
            let sql_owned = sql.to_owned();
            let res = tokio::task::spawn_blocking(move || run_sqlite_blocking(target, readonly, &sql_owned, timeout_ms)).await;
            match res {
                Ok(Ok(out)) => {
                    let cols_json: Vec<Value> = out.columns.iter().map(|n| json!({"name": n})).collect();
                    let sample = json!({"columns": cols_json, "rows": out.rows});
                    let count = if out.change_type == "select" { out.rows.len() as u64 } else { out.rows_affected };
                    log("ok", None, Some(count), Some(&sample));
                    RunQueryResult::Ok(out)
                }
                Ok(Err(SqliteErr::Blocked(msg))) => {
                    log("blocked", Some(&msg), None, None);
                    RunQueryResult::Blocked(msg)
                }
                Ok(Err(SqliteErr::Failed(msg))) => {
                    log("error", Some(&msg), None, None);
                    RunQueryResult::Failed(msg)
                }
                Err(e) => {
                    let msg = e.to_string();
                    log("error", Some(&msg), None, None);
                    RunQueryResult::Failed(msg)
                }
            }
        }
        ApprovedTarget::Server { cfg, .. } => {
            match query_session::run_query_with_timeout(cfg, readonly, sql, timeout_ms).await {
                Ok(r) => {
                    let columns: Vec<String> = r.cols.iter().map(|c| c.name.clone()).collect();
                    let cols_json: Vec<Value> = columns.iter().map(|n| json!({"name": n})).collect();
                    let sample = json!({"columns": cols_json, "rows": r.rows});
                    let change_type = if r.select { "select" } else { "modify" };
                    let count = if r.select { r.rows.len() as u64 } else { r.rows_affected };
                    log("ok", None, Some(count), Some(&sample));
                    RunQueryResult::Ok(QueryOutcome {
                        columns,
                        rows: r.rows,
                        rows_affected: r.rows_affected,
                        change_type,
                        truncated: false,
                        execution_time_ms: r.millis as u64,
                    })
                }
                Err(e) if e.refusal => {
                    let msg = if e.message == READONLY_MESSAGE {
                        e.message
                    } else {
                        format!("Connection is readonly — the database refused a write: {}", e.message)
                    };
                    log("blocked", Some(&msg), None, None);
                    RunQueryResult::Blocked(msg)
                }
                Err(e) => {
                    log("error", Some(&e.message), None, None);
                    RunQueryResult::Failed(e.message)
                }
            }
        }
    }
}

/// Opens a writable `QuerySession` strictly on `target` (bound to the approved target, never re-reading by id).
pub(crate) async fn open_approved_write_session(s: &Server, target: &ApprovedTarget) -> Result<QuerySession, String> {
    match target {
        ApprovedTarget::Sqlite { info, real_path, file_id } => {
            let cur_id = crate::storage::platform_win::file_identity_path(real_path, false)
                .ok()
                .map(|(dev, ino, _)| (dev, ino));
            if info.path.as_deref().is_some_and(|p| sqlite_real_path_native(p, None) != *real_path)
                || cur_id != *file_id
            {
                return Err(format!("\"{}\" changed while the approval waited", info.name));
            }
            let raw_path = info.path.as_deref().unwrap_or("");
            let target = Target::saved_target_native(s, info.id, &info.name, raw_path, real_path.clone(), *file_id, false);
            let db = tokio::task::spawn_blocking(move || target.open(false))
                .await
                .map_err(|e| e.to_string())?
                .map_err(|f| f.1)?;
            QuerySession::open_sqlite(db, false, None).map_err(|e| Failure::from(e).1)
        }
        ApprovedTarget::Server { cfg, .. } => QuerySession::open(cfg, false).await.map_err(|e| e.message),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DeleteGuarded {
    Deleted,
    Stale,
}

/// Atomically deletes the saved connection only if its current row inside a `BEGIN IMMEDIATE`
/// transaction still matches `expected` across every configurable field and `ai_access` is still on.
pub(crate) async fn delete_connection_if_unchanged(
    s: &Server,
    expected: &SavedConnectionInfo,
) -> Result<DeleteGuarded, Failure> {
    let state = s.clone();
    let snap = expected.clone();
    api::db(s.clone(), move |db| {
        servers::schema(db)?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if snap.kind == "sqlite" {
            let Some(current) = find_sqlite_by_id(&tx, snap.id)? else {
                return Ok(DeleteGuarded::Stale);
            };
            if !current.ai_access || !snap.same_snapshot(&current) {
                return Ok(DeleteGuarded::Stale);
            }
            tx.execute("DELETE FROM saved_server_tables WHERE connection_id=?", [snap.id])?;
            tx.execute("DELETE FROM saved_sqlite WHERE id=?", [snap.id])?;
            tx.commit()?;
            servers::announce(&state);
            return Ok(DeleteGuarded::Deleted);
        }
        let Some(row) = servers::find_by_id_strict(&tx, snap.id)? else {
            return Ok(DeleteGuarded::Stale);
        };
        let current = server_info_from_row(&row);
        if !current.ai_access || !snap.same_snapshot(&current) {
            return Ok(DeleteGuarded::Stale);
        }
        servers::remove_in_tx(&state, &tx, &row)?;
        tx.commit()?;
        servers::announce(&state);
        Ok(DeleteGuarded::Deleted)
    })
    .await
}

// ---- URL helpers & SQLite AI path guard --------------------------------------------------------------------------

pub(crate) fn url_has_password(raw: &str) -> bool {
    config::has_password(raw)
}

/// Exact port of TS `redactUrl` (`src/shared/db-url-secret.ts`).
pub(crate) fn url_redact(raw: &str) -> String {
    if !config::has_password(raw) {
        return js_trim(raw).to_owned();
    }
    match url::parse(raw) {
        Parse::Url(mut parts) => {
            if !parts.password.is_empty() {
                parts.password = "***".into();
            }
            for (name, val) in &mut parts.params {
                if (name.eq_ignore_ascii_case("pass") || name.eq_ignore_ascii_case("password")) && !val.is_empty() {
                    *val = "***".into();
                }
            }
            url::build(&parts, true)
        }
        _ => {
            static RE: OnceLock<Regex> = OnceLock::new();
            let re = RE.get_or_init(|| Regex::new(r"(://[^/?#:]*:)[^/?#]*(@)").unwrap());
            re.replace(js_trim(raw), "${1}***${2}").into_owned()
        }
    }
}

/// Exact port of TS `urlEndpoint` (`src/services/database/connection-endpoint-reset.ts`).
pub(crate) fn url_endpoint_of(raw: Option<&str>) -> Option<String> {
    raw.map(config::url_endpoint)
}

pub(crate) fn validate_server_url(kind: &str, raw: &str) -> Result<(), String> {
    let engine = Engine::from_type(kind).ok_or_else(|| format!("Unknown connection type: {kind}"))?;
    config::normalize(engine, &json!({"type": kind, "connectionString": raw}), None)
        .map(|_| ())
        .map_err(|e| e.message)
}

fn is_windows_non_drive_path(target: &str, win32: bool) -> bool {
    if !win32 {
        return false;
    }
    let bytes = target.as_bytes();
    !(bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && matches!(bytes[2], b'\\' | b'/'))
}

fn user_home_dir(home_override: Option<&Path>) -> PathBuf {
    if let Some(h) = home_override {
        return h.to_path_buf();
    }
    std::env::var_os("HOME")
        .or_else(|| cfg!(windows).then(|| std::env::var_os("USERPROFILE")).flatten())
        .map(PathBuf::from)
        .unwrap_or_default()
}

/// `sqliteFullPath`: expands `~` against `home` and resolves lexically.
pub(crate) fn sqlite_full_path(file: &str, home_override: Option<&Path>) -> PathBuf {
    let trimmed = file.trim();
    if trimmed == "~" || trimmed.starts_with("~/") || trimmed.starts_with("~\\") {
        let rest = if trimmed.len() > 2 { &trimmed[2..] } else { "" };
        return private_paths::resolve(&user_home_dir(home_override).join(rest));
    }
    private_paths::resolve(Path::new(trimmed))
}

/// `sqliteRealPath` preserving the exact native canonical `PathBuf` (never lossily converted
/// through UTF-8 or rebuilt via `strip_windows_verbatim_path`).
pub(crate) fn sqlite_real_path_native(file: &str, home_override: Option<&Path>) -> PathBuf {
    let full = sqlite_full_path(file, home_override);
    if is_windows_non_drive_path(&full.to_string_lossy(), cfg!(windows)) {
        return full;
    }
    private_paths::real_or_self(&full)
}

/// Validates that a native canonical SQLite path is exact UTF-8 *before* stripping any
/// Windows `\\?\` verbatim prefix for storage, so neither Unix non-UTF-8 bytes nor Windows
/// unpaired UTF-16 surrogates can collapse into `U+FFFD`.
pub(crate) fn sqlite_canonical_to_storage_utf8(native: PathBuf) -> Result<String, String> {
    let exact = native.into_os_string().into_string().map_err(|_| {
        "The database file's real path contains non-UTF-8 characters and cannot be saved safely.".to_owned()
    })?;
    Ok(crate::platform::strip_windows_verbatim(&exact))
}

/// `sqlitePathRefusal(file, { aiTool: { projectRoots, home } })`: checks Windows non-drive paths,
/// PPM's credential/snapshot dirs & hard links, and the Assistant's private roots + home app-state area.
pub(crate) fn sqlite_path_refusal_ai(
    s: &Server,
    file: &str,
    project_roots: &[PathBuf],
    home_override: Option<&Path>,
) -> Option<String> {
    sqlite_path_refusal_ai_with(s, file, project_roots, home_override, cfg!(windows))
}

pub(crate) fn sqlite_path_refusal_ai_with(
    s: &Server,
    file: &str,
    project_roots: &[PathBuf],
    home_override: Option<&Path>,
    win32: bool,
) -> Option<String> {
    let home = user_home_dir(home_override);
    let full = sqlite_full_path(file, Some(&home));
    let full_str = full.to_string_lossy().into_owned();
    if is_windows_non_drive_path(&full_str, win32) {
        return Some(format!(
            "{full_str} is not a path on a local drive. PPM opens a SQLite file only by its drive path (like C:\\data\\app.db)."
        ));
    }
    let real = private_paths::real_or_self(&full);
    let real_str = real
        .to_str()
        .map(crate::platform::strip_windows_verbatim)
        .unwrap_or_else(|| real.to_string_lossy().into_owned());
    let shown = if real_str == full_str {
        full_str.clone()
    } else {
        format!("{full_str} (really {real_str})")
    };

    // 1. Standard PPM SQLite credential/snapshot/hard-link refusal.
    if let Some(msg) = sqlite_target::refusal_with_user_home(&s.home, Some(&home), &s.protected, file) {
        return Some(msg);
    }
    // Also cover TS's `~/.ppm-backups` snapshot directory alongside `.ppm-rs-backups`.
    let ts_backups = home.join(".ppm-backups");
    let ts_backups_real = private_paths::real_or_self(&ts_backups);
    if crate::storage::platform_win::path_starts_with(&full, &ts_backups)
        || crate::storage::platform_win::path_starts_with(&real, &ts_backups)
        || crate::storage::platform_win::path_starts_with(&real, &ts_backups_real)
    {
        return Some(format!(
            "{shown} is in a protected location: PPM's database snapshots. PPM does not open it as a database."
        ));
    }

    // 2. Assistant private stores & home application-state area outside registered projects.
    let mut places = Places::live(&s.home);
    if let Some(h) = home_override {
        places.home = h.to_path_buf();
        places.backups = vec![h.join(".ppm-backups"), h.join(".ppm-rs-backups"), s.home.join("backups")];
    }
    let mut roots = Vec::with_capacity(project_roots.len() + 1);
    roots.push(home);
    roots.extend(project_roots.iter().cloned());
    if private_paths::is_private_path(&full, &places, &roots)
        || private_paths::is_private_path(&real, &places, &roots)
    {
        return Some(format!(
            "{shown} is in a protected location, where logins and keys are kept. The Assistant does not open it; the user can add it themselves in PPM."
        ));
    }
    None
}

#[cfg(test)]
mod path_tests {
    use super::*;

    #[test]
    fn sqlite_canonical_to_storage_utf8_strips_valid_verbatim_drive_prefix() {
        assert_eq!(
            sqlite_canonical_to_storage_utf8(PathBuf::from(r"\\?\C:\work\app.sqlite")).unwrap(),
            r"C:\work\app.sqlite"
        );
    }

    #[cfg(unix)]
    #[test]
    fn sqlite_canonical_to_storage_utf8_rejects_unix_non_utf8_bytes() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        let bad = PathBuf::from(OsString::from_vec(b"/tmp/target_\xff.sqlite".to_vec()));
        let err = sqlite_canonical_to_storage_utf8(bad).unwrap_err();
        assert!(err.contains("UTF-8"), "unexpected error: {err}");
    }

    #[cfg(windows)]
    #[test]
    fn windows_verbatim_unpaired_surrogate_preserves_native_identity_and_refuses_storage() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;

        // `\\?\C:\work\target_<U+D800>.sqlite` vs literal `\\?\C:\work\target_<U+FFFD>.sqlite`
        let mut surrogate_units: Vec<u16> = r"\\?\C:\work\target_".encode_utf16().collect();
        surrogate_units.push(0xD800);
        surrogate_units.extend(".sqlite".encode_utf16());
        let native_surrogate = PathBuf::from(OsString::from_wide(&surrogate_units));
        let native_decoy = PathBuf::from("\\\\?\\C:\\work\\target_\u{fffd}.sqlite");

        // Exact native paths stay distinct even though to_string_lossy() collides.
        assert_ne!(native_surrogate, native_decoy);
        assert_eq!(native_surrogate.to_string_lossy(), native_decoy.to_string_lossy());

        // Rejecting unrepresentable native paths happens BEFORE any verbatim strip.
        let err = sqlite_canonical_to_storage_utf8(native_surrogate.clone()).unwrap_err();
        assert!(err.contains("UTF-8"), "unexpected error: {err}");

        // Valid UTF-8 verbatim drive path strips `\\?\` cleanly for storage.
        assert_eq!(
            sqlite_canonical_to_storage_utf8(PathBuf::from(r"\\?\C:\work\app.sqlite")).unwrap(),
            r"C:\work\app.sqlite"
        );

        // SavedConnectionInfo target comparison distinguishes native surrogate from U+FFFD decoy.
        let base = SavedConnectionInfo {
            id: 1,
            name: "db".into(),
            kind: "sqlite".into(),
            group_name: None,
            color: None,
            readonly: false,
            ai_access: true,
            path: Some(r"C:\work\link.sqlite".into()),
            real_path: Some(native_surrogate),
            file_id: None,
            server_config: None,
            updated_at: "2026-01-01".into(),
            sort_order: 0,
        };
        let mut swapped = base.clone();
        swapped.real_path = Some(native_decoy);
        assert!(!base.same_approved_target(&swapped));
    }
}
