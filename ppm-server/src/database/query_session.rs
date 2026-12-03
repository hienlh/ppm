//! The Query tab's session (the pinned `DbQuerySession`): one connection of its own for a run, so a `SET`, a temporary
//! table or an open transaction holds from one statement to the next, and one statement at a time with its rows cut at
//! the run's limit. Also the one-shot runs behind `POST /query` (`run_query`).
use super::{
    config::Cfg,
    driver::{self, Canceller, DriverError, Notices},
    readonly::{is_read_only_query, READONLY_MESSAGE},
    rows::{self, Col},
    sqlsplit::{self, Dialect, LexOptions},
};
use mysql_async::prelude::Queryable;
use serde_json::Value;
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Instant,
};
use tokio_postgres::SimpleQueryMessage;

pub(crate) const COPY_REFUSAL: &str = "COPY … FROM STDIN and COPY … TO STDOUT need a client that sends or takes the rows: use Import or Export instead";
pub(crate) const OPEN_TRANSACTION: &str = "These statements started a transaction and did not end it, so it was rolled back. End it with COMMIT to keep the changes.";

pub(crate) struct ResultSet {
    pub cols: Vec<Col>,
    pub rows: Vec<Vec<Value>>,
    pub truncated: bool,
}

#[derive(Default)]
pub(crate) struct Outcome {
    pub sets: Vec<ResultSet>,
    pub rows_affected: Option<u64>,
    pub command: Option<String>,
    pub notices: Vec<String>,
}

/// A statement that failed: the database's message, where it points (a 1-based character for PostgreSQL, a line for MySQL),
/// whether it was a refusal of a write on a readonly connection, and whether the session itself is gone.
#[derive(Debug, Default)]
pub(crate) struct StmtError {
    pub message: String,
    pub position: Option<usize>,
    pub line: Option<usize>,
    pub refusal: bool,
    pub fatal: bool,
}
impl StmtError {
    pub(crate) fn plain(message: impl Into<String>) -> Self {
        Self { message: message.into(), ..Default::default() }
    }
    fn readonly() -> Self {
        Self { message: READONLY_MESSAGE.into(), refusal: true, ..Default::default() }
    }
}

const READ_ONLY_SQL_TRANSACTION: &str = "25006";

fn pg_stmt_error(e: &tokio_postgres::Error) -> StmtError {
    match e.as_db_error() {
        Some(db) => StmtError {
            message: db.message().to_string(),
            position: match db.position() {
                Some(tokio_postgres::error::ErrorPosition::Original(n)) => Some(*n as usize),
                _ => None,
            },
            refusal: db.code().code() == READ_ONLY_SQL_TRANSACTION,
            ..Default::default()
        },
        None => StmtError { message: e.to_string(), fatal: e.is_closed(), ..Default::default() },
    }
}

fn my_stmt_error(e: &mysql_async::Error) -> StmtError {
    match e {
        mysql_async::Error::Server(s) => {
            let line = regex::Regex::new(r" at line (\d+)$").unwrap().captures(&s.message).and_then(|c| c[1].parse::<usize>().ok()).filter(|n| *n > 0);
            StmtError { message: s.message.clone(), line, refusal: s.state == READ_ONLY_SQL_TRANSACTION, ..Default::default() }
        }
        other => StmtError { message: driver::my_error(other, "").message, fatal: true, ..Default::default() },
    }
}

/// How to stop the statement a session is running, from another task.
#[derive(Clone)]
pub(crate) enum Stopper {
    Pg(Canceller, Arc<AtomicBool>),
    My(Cfg, u32, Arc<AtomicBool>),
    /// A SQLite statement runs on this thread and cannot be interrupted: a Stop lands between two.
    Sqlite,
}
impl Stopper {
    /// Only a statement that is running is stopped: a cancel that arrives between two would land in the next.
    pub(crate) async fn cancel(&self) {
        match self {
            Stopper::Sqlite => {}
            Stopper::Pg(c, running) => {
                if running.load(Ordering::SeqCst) {
                    c.cancel().await;
                }
            }
            Stopper::My(cfg, thread, running) => {
                if running.load(Ordering::SeqCst) {
                    if let Ok(mut conn) = driver::connect_my_session(cfg, false).await {
                        let _ = conn.query_drop(format!("KILL QUERY {thread}")).await;
                        let _ = conn.disconnect().await;
                    }
                }
            }
        }
    }
}

enum Inner {
    Pg { client: tokio_postgres::Client, notices: Notices, cancel: Canceller, tx: TxState },
    My { conn: mysql_async::Conn, cfg: Cfg, select_limit: u64 },
    Sqlite { db: rusqlite::Connection, cap: Option<usize> },
}

pub(crate) struct QuerySession {
    inner: Inner,
    readonly: bool,
    running: Arc<AtomicBool>,
    pub split: LexOptions,
}

fn is_copy_through_client(statement: &str) -> bool {
    let code = sqlsplit::sql_code(statement, Dialect::Postgres, LexOptions::default());
    let lower = code.to_ascii_lowercase();
    let starts = lower.trim_start_matches(sqlsplit::js_ws).starts_with("copy") && lower.trim_start_matches(sqlsplit::js_ws)[4..].chars().next().map_or(true, |c| !(c.is_ascii_alphanumeric() || c == '_'));
    starts && regex::Regex::new(r"\b(stdin|stdout)\b").unwrap().is_match(&lower)
}

/// The command tag PostgreSQL answers with, which `tokio-postgres` does not hand over, read from the statement: what it
/// would have been for the statements people type in a Query tab.
pub(crate) fn command_tag(statement: &str) -> Option<String> {
    let code = sqlsplit::sql_code(statement, Dialect::Postgres, LexOptions::default());
    let words: Vec<String> = code.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).filter(|w| !w.is_empty()).map(|w| w.to_ascii_uppercase()).collect();
    let first = words.first()?.as_str();
    let tag = |s: &str| Some(s.to_string());
    match first {
        "SELECT" => {
            // SELECT … INTO creates a table.
            if has_top_level_into(&code) {
                tag("SELECT INTO")
            } else {
                tag("SELECT")
            }
        }
        "VALUES" | "TABLE" => tag("SELECT"),
        "WITH" => main_verb_after_ctes(&code).and_then(|v| match v.as_str() {
            "SELECT" | "VALUES" | "TABLE" => tag("SELECT"),
            "INSERT" | "UPDATE" | "DELETE" | "MERGE" => Some(v),
            _ => None,
        }),
        "INSERT" | "UPDATE" | "DELETE" | "MERGE" | "SET" | "SHOW" | "DO" | "EXPLAIN" | "COMMIT" | "ROLLBACK" | "SAVEPOINT" | "RELEASE" | "COPY" | "CALL" | "VACUUM"
        | "ANALYZE" | "CHECKPOINT" | "LISTEN" | "UNLISTEN" | "NOTIFY" | "PREPARE" | "EXECUTE" | "DEALLOCATE" | "FETCH" | "MOVE" | "CLOSE" | "REINDEX" | "CLUSTER"
        | "COMMENT" | "GRANT" | "REVOKE" | "SECURITY" | "IMPORT" | "LOAD" | "DECLARE" | "DISCARD" | "RESET" | "REASSIGN" => tag(first),
        "BEGIN" => tag("BEGIN"),
        "END" => tag("COMMIT"),
        "ABORT" => tag("ROLLBACK"),
        "START" => tag("START TRANSACTION"),
        "LOCK" => tag("LOCK TABLE"),
        "TRUNCATE" => tag("TRUNCATE TABLE"),
        "REFRESH" => tag("REFRESH MATERIALIZED VIEW"),
        "CREATE" | "ALTER" | "DROP" => {
            let skip = ["OR", "REPLACE", "UNIQUE", "TEMP", "TEMPORARY", "UNLOGGED", "GLOBAL", "LOCAL", "CONCURRENTLY", "IF", "NOT", "EXISTS", "RECURSIVE"];
            let rest: Vec<&String> = words[1..].iter().filter(|w| !skip.contains(&w.as_str())).collect();
            let object = rest.first().map(|s| s.as_str()).unwrap_or("");
            let object = match object {
                "MATERIALIZED" => "MATERIALIZED VIEW".to_string(),
                "FOREIGN" => format!("FOREIGN {}", rest.get(1).map(|s| s.as_str()).unwrap_or("TABLE")),
                "EVENT" => "EVENT TRIGGER".to_string(),
                "TEXT" => "TEXT SEARCH".to_string(),
                "ACCESS" => "ACCESS METHOD".to_string(),
                "USER" if rest.get(1).is_some_and(|s| s.as_str() == "MAPPING") => "USER MAPPING".to_string(),
                "TABLE" if first == "CREATE" && has_top_level_as(&code) => "CREATE TABLE AS".to_string(),
                other => other.to_string(),
            };
            if object == "CREATE TABLE AS" {
                tag(&object)
            } else {
                Some(format!("{first} {object}"))
            }
        }
        other => tag(other),
    }
}

fn has_top_level_into(code: &str) -> bool {
    let mut depth = 0;
    let mut word = String::new();
    for c in code.chars().chain(std::iter::once(' ')) {
        if c == '(' {
            depth += 1;
        } else if c == ')' {
            depth -= 1;
        }
        if c.is_ascii_alphanumeric() || c == '_' {
            word.push(c);
        } else {
            if depth == 0 && word.eq_ignore_ascii_case("into") {
                return true;
            }
            word.clear();
        }
    }
    false
}

fn has_top_level_as(code: &str) -> bool {
    let mut depth = 0;
    let mut word = String::new();
    for c in code.chars().chain(std::iter::once(' ')) {
        if c == '(' {
            depth += 1;
        } else if c == ')' {
            depth -= 1;
        }
        if c.is_ascii_alphanumeric() || c == '_' {
            word.push(c);
        } else {
            if depth == 0 && word.eq_ignore_ascii_case("as") {
                return true;
            }
            word.clear();
        }
    }
    false
}

/// The verb of a `WITH` statement: the first word after the common table expressions, which are balanced parentheses.
fn main_verb_after_ctes(code: &str) -> Option<String> {
    let mut depth = 0;
    let mut word = String::new();
    let mut seen_close = false;
    let mut after_comma = false;
    for c in code.chars().chain(std::iter::once(' ')) {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    seen_close = true;
                    after_comma = false;
                    word.clear();
                    continue;
                }
            }
            _ => {}
        }
        if depth != 0 {
            continue;
        }
        if c.is_ascii_alphanumeric() || c == '_' {
            word.push(c);
        } else {
            if seen_close && !word.is_empty() && !after_comma {
                let w = word.to_ascii_uppercase();
                if matches!(w.as_str(), "SELECT" | "VALUES" | "TABLE" | "INSERT" | "UPDATE" | "DELETE" | "MERGE") {
                    return Some(w);
                }
            }
            if c == ',' {
                after_comma = true;
                seen_close = false;
            }
            word.clear();
        }
    }
    None
}

/// Where a PostgreSQL session stands in a transaction, which the driver does not report. A COMMIT of a transaction that a failed
/// statement aborted is answered `ROLLBACK`, so the tag has to know.
#[derive(Default)]
struct TxState {
    open: bool,
    aborted: bool,
}

impl TxState {
    /// `command` is the answered statement's tag when it succeeded.
    fn after(&mut self, text: &str, command: Option<&mut Option<String>>) {
        let code = sqlsplit::sql_code(text, Dialect::Postgres, LexOptions::default()).to_ascii_uppercase();
        let words: Vec<&str> = code.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).filter(|w| !w.is_empty()).collect();
        let first = words.first().copied().unwrap_or("");
        let begins = matches!(first, "BEGIN" | "START");
        let ends = matches!(first, "COMMIT" | "END" | "ROLLBACK" | "ABORT") && !(first == "ROLLBACK" && words.contains(&"TO"));
        let rolls_back_to = first == "ROLLBACK" && words.contains(&"TO");
        match command {
            None => {
                if self.open {
                    self.aborted = true;
                }
            }
            Some(tag) => {
                if begins {
                    self.open = true;
                } else if ends {
                    if self.aborted && matches!(first, "COMMIT" | "END") {
                        *tag = Some("ROLLBACK".to_string());
                    }
                    self.open = false;
                    self.aborted = false;
                } else if rolls_back_to {
                    self.aborted = false;
                }
            }
        }
    }
}

fn write_command(tag: &str) -> bool {
    matches!(tag, "INSERT" | "UPDATE" | "DELETE" | "MERGE" | "COPY")
}

fn notice_text(n: &driver::Notice) -> String {
    if n.severity.is_empty() {
        n.message.clone()
    } else {
        format!("{}: {}", n.severity, n.message)
    }
}

impl QuerySession {
    pub(crate) async fn open(cfg: &Cfg, readonly: bool) -> Result<Self, DriverError> {
        let postgres = driver::Target::of(cfg)?.engine == super::url::Engine::Postgres;
        let running = Arc::new(AtomicBool::new(false));
        if postgres {
            let (client, extras) = driver::connect_pg_session(cfg, readonly).await?;
            Ok(Self { inner: Inner::Pg { client, notices: extras.notices, cancel: extras.cancel, tx: TxState::default() }, readonly, running, split: LexOptions::default() })
        } else {
            let mut conn = driver::connect_my_session(cfg, readonly).await?;
            // This session's own sql_mode decides how it reads a backslash in a string.
            let mode: Option<String> = conn.query_first("SELECT @@SESSION.sql_mode").await.map_err(|e| driver::my_error(&e, ""))?;
            let no_backslash = mode.is_some_and(|m| regex::Regex::new(r"(?i)\bNO_BACKSLASH_ESCAPES\b").unwrap().is_match(&m));
            Ok(Self { inner: Inner::My { conn, cfg: cfg.clone(), select_limit: 0 }, readonly, running, split: LexOptions { backslash_escapes: Some(!no_backslash) } })
        }
    }

    /// A saved or file SQLite connection: a handle of its own, closed with the run.
    pub(crate) fn open_sqlite(mut db: rusqlite::Connection, readonly: bool, cap: Option<usize>) -> Result<Self, rusqlite::Error> {
        if !readonly {
            db.execute_batch("PRAGMA foreign_keys = ON")?;
        }
        db.authorizer(Some(|ctx: rusqlite::hooks::AuthContext<'_>| match ctx.action {
            rusqlite::hooks::AuthAction::Attach { .. } | rusqlite::hooks::AuthAction::Detach { .. } => rusqlite::hooks::Authorization::Deny,
            _ => rusqlite::hooks::Authorization::Allow,
        }))?;
        Ok(Self { inner: Inner::Sqlite { db, cap }, readonly, running: Arc::new(AtomicBool::new(false)), split: LexOptions::default() })
    }

    pub(crate) fn dialect(&self) -> Dialect {
        match self.inner {
            Inner::Sqlite { .. } => Dialect::Sqlite,
            Inner::Pg { .. } => Dialect::Postgres,
            Inner::My { .. } => Dialect::Mysql,
        }
    }

    pub(crate) fn stopper(&self) -> Stopper {
        match &self.inner {
            Inner::Pg { cancel, .. } => Stopper::Pg(cancel.clone(), self.running.clone()),
            Inner::My { conn, cfg, .. } => Stopper::My(cfg.clone(), conn.id(), self.running.clone()),
            Inner::Sqlite { .. } => Stopper::Sqlite,
        }
    }

    /// One statement, its rows cut at `max_rows`.
    pub(crate) async fn run(&mut self, text: &str, max_rows: usize) -> Result<Outcome, StmtError> {
        if self.readonly && !is_read_only_query(text, self.dialect()) {
            return Err(StmtError::readonly());
        }
        self.running.store(true, Ordering::SeqCst);
        let out = match &mut self.inner {
            Inner::Pg { client, notices, tx, .. } => {
                let mut out = pg_statement(client, notices, self.readonly, text, max_rows).await;
                tx.after(text, out.as_mut().map(|o| &mut o.command).ok());
                out
            }
            Inner::My { conn, select_limit, .. } => my_statement(conn, select_limit, self.readonly, text, max_rows, self.split).await,
            Inner::Sqlite { db, cap } => tokio::task::block_in_place(|| super::sqlite_run::run_statement(db, text, max_rows, *cap)),
        };
        self.running.store(false, Ordering::SeqCst);
        out
    }

    pub(crate) async fn transaction_open(&mut self) -> Result<bool,String> {
        match &mut self.inner {
            Inner::Pg { .. } => Ok(true),
            Inner::My {conn,..} => my_transaction_open(conn).await.map_err(|e|e.to_string()),
            Inner::Sqlite { db, .. } => Ok(!db.is_autocommit()),
        }
    }

    /// Rolls back what a script left open; true when there was something to roll back.
    pub(crate) async fn rollback_open_transaction(&mut self) -> bool {
        match &mut self.inner {
            Inner::Pg { client, notices, .. } => {
                if let Ok(mut n) = notices.lock() {
                    n.clear();
                }
                if client.simple_query("ROLLBACK").await.is_err() {
                    return false;
                }
                !notices.lock().map(|n| n.iter().any(|x| x.code == "25P01")).unwrap_or(false)
            }
            Inner::Sqlite { db, .. } => {
                if db.is_autocommit() {
                    return false;
                }
                db.execute_batch("ROLLBACK").is_ok()
            }
            Inner::My { conn, .. } => {
                if !my_transaction_open(conn).await.unwrap_or(false) {
                    return false;
                }
                conn.query_drop("ROLLBACK").await.is_ok()
            }
        }
    }

    pub(crate) async fn close(self) {
        match self.inner {
            Inner::Pg { client, .. } => drop(client),
            Inner::My { conn, .. } => {
                let _ = conn.disconnect().await;
            }
            Inner::Sqlite { db, .. } => drop(db),
        }
    }
}

fn pg_columns(statement: &tokio_postgres::Statement) -> (Vec<Col>, Vec<tokio_postgres::types::Type>) {
    (
        statement.columns().iter().map(|c| Col { name: c.name().to_string(), type_name: rows::pg_type_name(c.type_()) }).collect(),
        statement.columns().iter().map(|c| c.type_().clone()).collect(),
    )
}

fn pg_row(types: &[tokio_postgres::types::Type], row: &tokio_postgres::SimpleQueryRow) -> Vec<Value> {
    types.iter().enumerate().map(|(i, ty)| row.get(i).map(|t| rows::pg_scalar_grid(ty, t)).unwrap_or(Value::Null)).collect()
}

async fn pg_statement(client: &tokio_postgres::Client, notices: &Notices, readonly: bool, text: &str, max_rows: usize) -> Result<Outcome, StmtError> {
    if readonly {
        client.simple_query("BEGIN READ ONLY").await.map_err(|e| pg_stmt_error(&e))?;
    }
    let out = pg_statement_inner(client, notices, text, max_rows).await;
    if readonly {
        let _ = client.simple_query("ROLLBACK").await;
    }
    out
}

async fn pg_statement_inner(client: &tokio_postgres::Client, notices: &Notices, text: &str, max_rows: usize) -> Result<Outcome, StmtError> {
    use futures_util::StreamExt;
    if is_copy_through_client(text) {
        return Err(StmtError::plain(COPY_REFUSAL));
    }
    if let Ok(mut n) = notices.lock() {
        n.clear();
    }
    // Prepared first for the columns' types, and so that a second statement in the text is refused, not run.
    let statement = client.prepare(text).await.map_err(|e| pg_stmt_error(&e))?;
    let (cols, types) = pg_columns(&statement);
    let stream = client.simple_query_raw(text).await.map_err(|e| pg_stmt_error(&e))?;
    let mut stream = std::pin::pin!(stream);
    let mut data: Vec<Vec<Value>> = Vec::new();
    let mut truncated = false;
    let mut count: Option<u64> = None;
    while let Some(message) = stream.next().await {
        match message.map_err(|e| pg_stmt_error(&e))? {
            SimpleQueryMessage::Row(row) => {
                if data.len() == max_rows {
                    truncated = true;
                    break;
                }
                data.push(pg_row(&types, &row));
            }
            SimpleQueryMessage::CommandComplete(n) => count = Some(n),
            _ => {}
        }
    }
    drop(stream);
    let command = if truncated { None } else { command_tag(text) };
    let heard: Vec<String> = notices.lock().map(|n| n.iter().map(notice_text).collect()).unwrap_or_default();
    let mut outcome = Outcome { notices: heard, ..Default::default() };
    if !cols.is_empty() {
        outcome.sets.push(ResultSet { cols, rows: data, truncated });
    }
    if let Some(tag) = &command {
        if write_command(tag) && count.is_some() {
            outcome.rows_affected = count;
        }
    }
    outcome.command = command;
    Ok(outcome)
}

async fn my_statement(conn: &mut mysql_async::Conn, select_limit: &mut u64, readonly: bool, text: &str, max_rows: usize, split: LexOptions) -> Result<Outcome, StmtError> {
    let want = max_rows as u64 + 1;
    if *select_limit != want {
        conn.query_drop(format!("SET SESSION sql_select_limit = {want}")).await.map_err(|e| my_stmt_error(&e))?;
        *select_limit = want;
    }
    if readonly {
        conn.query_drop("START TRANSACTION READ ONLY").await.map_err(|e| my_stmt_error(&e))?;
    }
    let answer = my_answer(conn, text).await;
    if readonly {
        let _ = conn.query_drop("ROLLBACK").await;
    }
    let (sets, affected) = answer.map_err(|e| my_stmt_error(&e))?;
    let sets: Vec<ResultSet> = sets
        .into_iter()
        .map(|(cols, mut data)| {
            let truncated = data.len() > max_rows;
            data.truncate(max_rows);
            ResultSet { cols, rows: data, truncated }
        })
        .collect();
    let code = sqlsplit::sql_code(text, Dialect::Mysql, split);
    let wrote = sets.is_empty() && regex::Regex::new(r"(?i)^\s*(insert|update|delete|replace|with)(?-u:\b)").unwrap().is_match(&code);
    Ok(Outcome { sets, rows_affected: wrote.then_some(affected), ..Default::default() })
}

/// Whether the session is inside a transaction. The server's status flags say so, but the driver keeps them to itself;
/// a server refuses to change the next transaction's characteristics (error 1568) exactly while one is open. The session
/// is closed right after, so what a successful `SET` leaves for "the next transaction" is never used.
async fn my_transaction_open(conn: &mut mysql_async::Conn) -> Result<bool, mysql_async::Error> {
    match conn.query_drop("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ").await {
        Ok(()) => Ok(false),
        Err(mysql_async::Error::Server(e)) if e.code == 1568 => Ok(true),
        Err(e) => Err(e),
    }
}

/// Every result of one statement (a `CALL` answers with several): its row sets, and the rows the rest wrote.
async fn my_answer(conn: &mut mysql_async::Conn, text: &str) -> Result<(Vec<(Vec<Col>, Vec<Vec<Value>>)>, u64), mysql_async::Error> {
    let mut result = conn.query_iter(text).await?;
    let mut sets = Vec::new();
    let mut affected = 0u64;
    loop {
        let columns = result.columns().unwrap_or_else(|| Arc::from(Vec::new()));
        if columns.is_empty() {
            affected += result.affected_rows();
            result.collect::<mysql_async::Row>().await?;
        } else {
            let raw = result.collect::<mysql_async::Row>().await?;
            let data = raw.into_iter().map(|row| row.unwrap().into_iter().enumerate().map(|(i, v)| rows::my_value(v, &columns[i])).collect()).collect();
            sets.push((columns.iter().map(|c| Col { name: c.name_str().into_owned(), type_name: rows::my_type_name(c) }).collect(), data));
        }
        if result.is_empty() {
            break;
        }
    }
    Ok((sets, affected))
}

/// What `POST /query` answers: the last result that had columns, every row of it, and the rows the rest wrote.
pub(crate) struct RunResult {
    pub cols: Vec<Col>,
    pub rows: Vec<Vec<Value>>,
    pub rows_affected: u64,
    pub select: bool,
    pub millis: u128,
}

/// The pinned `runQuery` of each service. `Err` carries the message; `refusal` marks a write the connection refused.
pub(crate) async fn run_query(cfg: &Cfg, readonly: bool, sql: &str) -> Result<RunResult, StmtError> {
    run_query_with_timeout(cfg, readonly, sql, None).await
}

/// Like `run_query`, with an optional execution timeout (`timeout_ms`) enforced both on the database server and client-side.
pub(crate) async fn run_query_with_timeout(cfg: &Cfg, readonly: bool, sql: &str, timeout_ms: Option<u64>) -> Result<RunResult, StmtError> {
    let started = Instant::now();
    let run = async {
        let session = driver::connect(cfg, readonly).await.map_err(|e| StmtError::plain(e.message))?;
        let (mut found, affected) = match session {
            driver::Session::Pg(client) => {
                if let Some(ms) = timeout_ms.filter(|&m| m > 0) {
                    let _ = client.simple_query(&format!("SET statement_timeout = {ms}")).await;
                }
                pg_run_query(&client, readonly, sql).await?
            }
            driver::Session::My(mut conn) => {
                if let Some(ms) = timeout_ms.filter(|&m| m > 0) {
                    if conn.query_drop(format!("SET SESSION max_execution_time = {ms}")).await.is_err() {
                        let secs = (ms as f64 / 1000.0).max(0.001);
                        let _ = conn.query_drop(format!("SET SESSION max_statement_time = {secs}")).await;
                    }
                }
                let out = my_run_query(&mut conn, readonly, sql).await;
                let _ = conn.disconnect().await;
                out?
            }
        };
        let millis = started.elapsed().as_millis();
        match found.pop() {
            Some((cols, rows)) => Ok(RunResult { cols, rows, rows_affected: affected, select: true, millis }),
            None => Ok(RunResult { cols: vec![], rows: vec![], rows_affected: affected, select: false, millis }),
        }
    };
    match timeout_ms.filter(|&m| m > 0) {
        Some(ms) => match tokio::time::timeout(std::time::Duration::from_millis(ms), run).await {
            Ok(res) => res,
            Err(_) => Err(StmtError::plain(format!("Query timed out after {ms}ms"))),
        },
        None => run.await,
    }
}

type Sets = Vec<(Vec<Col>, Vec<Vec<Value>>)>;

fn tx_control(statement: &str) -> bool {
    regex::Regex::new(r"(?i)^(BEGIN|COMMIT|ROLLBACK|END)(;|\s|$)").unwrap().is_match(js_trim(statement))
}
fn js_trim(s: &str) -> &str {
    sqlsplit::js_trim(s)
}

async fn pg_run_query(client: &tokio_postgres::Client, readonly: bool, sql: &str) -> Result<(Sets, u64), StmtError> {
    if readonly {
        if !is_read_only_query(sql, Dialect::Postgres) {
            return Err(StmtError::readonly());
        }
        let statements = sqlsplit::split_sql_statements(js_trim(sql), Dialect::Postgres, LexOptions::default());
        client.simple_query("BEGIN READ ONLY").await.map_err(|e| pg_stmt_error(&e))?;
        let mut out: Result<(Sets, u64), StmtError> = Ok((vec![], 0));
        for statement in &statements {
            match pg_read_one(client, statement).await {
                Ok((Some(set), _)) => {
                    if let Ok((sets, _)) = &mut out {
                        sets.push(set);
                    }
                }
                Ok((None, n)) => {
                    if let Ok((_, affected)) = &mut out {
                        *affected += n;
                    }
                }
                Err(e) => {
                    out = Err(e);
                    break;
                }
            }
        }
        let _ = client.simple_query("ROLLBACK").await;
        return out;
    }
    let statements = sqlsplit::split_sql_statements(js_trim(sql), Dialect::Postgres, LexOptions::default());
    if statements.iter().any(|s| tx_control(s)) {
        // postgres.js refuses a raw BEGIN on a pool: the statements run as one transaction of the service's own.
        let real: Vec<&String> = statements.iter().filter(|s| !tx_control(s)).collect();
        if real.is_empty() {
            return Ok((vec![], 0));
        }
        client.simple_query("BEGIN").await.map_err(|e| pg_stmt_error(&e))?;
        for statement in &real {
            if let Err(e) = client.simple_query(statement).await {
                let _ = client.simple_query("ROLLBACK").await;
                return Err(pg_stmt_error(&e));
            }
        }
        client.simple_query("COMMIT").await.map_err(|e| pg_stmt_error(&e))?;
        return Ok((vec![], real.len() as u64));
    }
    if statements.len() <= 1 {
        let (set, n) = pg_read_one(client, sql).await?;
        return Ok((set.into_iter().collect(), n));
    }
    // Several statements travel as one simple query (one implicit transaction); a statement's column types are asked
    // from a prepare of its own, and a value is text where one cannot be.
    let mut described: Vec<Option<(Vec<Col>, Vec<tokio_postgres::types::Type>)>> = Vec::new();
    for statement in &statements {
        described.push(client.prepare(statement).await.ok().map(|s| pg_columns(&s)));
    }
    let with_columns: Vec<&(Vec<Col>, Vec<tokio_postgres::types::Type>)> = described.iter().flatten().filter(|d| !d.0.is_empty()).collect();
    let messages = client.simple_query(sql).await.map_err(|e| pg_stmt_error(&e))?;
    let mut sets: Sets = Vec::new();
    let mut affected = 0u64;
    let mut current: Option<(Vec<Col>, Vec<tokio_postgres::types::Type>, Vec<Vec<Value>>)> = None;
    let mut set_index = 0;
    let aligned = with_columns.len() == messages.iter().filter(|m| matches!(m, SimpleQueryMessage::RowDescription(_))).count();
    for message in messages {
        match message {
            SimpleQueryMessage::RowDescription(columns) => {
                let (cols, types) = match with_columns.get(set_index).filter(|_| aligned) {
                    Some((c, t)) => (c.clone(), t.clone()),
                    None => (
                        columns.iter().map(|c| Col { name: c.name().to_string(), type_name: "text".into() }).collect(),
                        columns.iter().map(|_| tokio_postgres::types::Type::TEXT).collect(),
                    ),
                };
                set_index += 1;
                current = Some((cols, types, Vec::new()));
            }
            SimpleQueryMessage::Row(row) => {
                if let Some((_, types, data)) = &mut current {
                    data.push(pg_row(types, &row));
                }
            }
            SimpleQueryMessage::CommandComplete(n) => match current.take() {
                Some((cols, _, data)) => sets.push((cols, data)),
                None => affected += n,
            },
            _ => {}
        }
    }
    Ok((sets, affected))
}

/// One statement on the extended protocol's terms: its columns' types, then every row as text.
async fn pg_read_one(client: &tokio_postgres::Client, sql: &str) -> Result<(Option<(Vec<Col>, Vec<Vec<Value>>)>, u64), StmtError> {
    let statement = client.prepare(sql).await.map_err(|e| pg_stmt_error(&e))?;
    let (cols, types) = pg_columns(&statement);
    let mut data = Vec::new();
    let mut count = 0u64;
    for message in client.simple_query(sql).await.map_err(|e| pg_stmt_error(&e))? {
        match message {
            SimpleQueryMessage::Row(row) => data.push(pg_row(&types, &row)),
            SimpleQueryMessage::CommandComplete(n) => count = n,
            _ => {}
        }
    }
    Ok(if cols.is_empty() { (None, count) } else { (Some((cols, data)), 0) })
}

async fn my_run_query(conn: &mut mysql_async::Conn, readonly: bool, sql: &str) -> Result<(Sets, u64), StmtError> {
    if readonly && !is_read_only_query(sql, Dialect::Mysql) {
        return Err(StmtError::readonly());
    }
    let mode: Option<String> = conn.query_first("SELECT @@SESSION.sql_mode").await.map_err(|e| my_stmt_error(&e))?;
    let no_backslash = mode.is_some_and(|m| regex::Regex::new(r"(?i)\bNO_BACKSLASH_ESCAPES\b").unwrap().is_match(&m));
    let statements = sqlsplit::split_sql_statements(sql, Dialect::Mysql, LexOptions { backslash_escapes: Some(!no_backslash) });
    let mut sets: Sets = Vec::new();
    let mut affected = 0u64;
    let mut last: Option<(Vec<Col>, Vec<Vec<Value>>)> = None;
    for statement in &statements {
        if readonly {
            conn.query_drop("START TRANSACTION READ ONLY").await.map_err(|e| my_stmt_error(&e))?;
        }
        let answer = my_answer(conn, statement).await;
        if readonly {
            let _ = conn.query_drop("ROLLBACK").await;
        }
        let (parts, n) = answer.map_err(|e| my_stmt_error(&e))?;
        affected += n;
        if let Some(l) = parts.into_iter().last() {
            last = Some(l);
        }
    }
    // `DO 0` answers with the session's status flags, which say whether a transaction is still open.
    if my_transaction_open(conn).await.map_err(|e| my_stmt_error(&e))? {
        let _ = conn.query_drop("ROLLBACK").await;
        return Err(StmtError::plain(OPEN_TRANSACTION));
    }
    sets.extend(last);
    Ok((sets, affected))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn command_tags_follow_postgres() {
        let t = |s: &str| command_tag(s).unwrap();
        assert_eq!(t("SELECT 1"), "SELECT");
        assert_eq!(t("select * into t2 from t"), "SELECT INTO");
        assert_eq!(t("/* c */ update x set a=1"), "UPDATE");
        assert_eq!(t("create unique index i on t(a)"), "CREATE INDEX");
        assert_eq!(t("CREATE OR REPLACE FUNCTION f() returns int as $$ select 1 $$ language sql"), "CREATE FUNCTION");
        assert_eq!(t("create temp table x as select 1"), "CREATE TABLE AS");
        assert_eq!(t("drop table if exists x"), "DROP TABLE");
        assert_eq!(t("WITH a AS (SELECT 1), b AS (SELECT 2) SELECT * FROM a"), "SELECT");
        assert_eq!(t("with x as (select 1) delete from t"), "DELETE");
        assert_eq!(t("DO $$ begin end $$"), "DO");
        assert_eq!(t("values (1)"), "SELECT");
        assert_eq!(t("start transaction"), "START TRANSACTION");
        assert_eq!(t("alter table t add column c int"), "ALTER TABLE");
    }

    #[test]
    fn copy_through_the_client_is_recognised() {
        assert!(is_copy_through_client("COPY authors TO STDOUT"));
        assert!(!is_copy_through_client("COPY authors TO '/tmp/x'"));
        assert!(!is_copy_through_client("select 'copy stdin'"));
    }
}
