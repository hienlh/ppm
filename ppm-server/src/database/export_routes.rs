//! The grid's Export ▸ on a saved PostgreSQL / MySQL connection, and the one-click `GET /export`.
//!
//! `POST /grid/export` opens the read — a cursor of its own on PostgreSQL, a streamed statement on MySQL, in a transaction that can
//! only read — and its first rows before answering, so a statement the database refuses is an error there and not a broken download.
//! The answer is a one-use ticket; `GET /api/db/grid-export/{ticket}` is the file, written as the rows come off the database and
//! sent as fast as the browser takes it. The export is audited once its download has ended, however it ended.
use super::{
    audit::{self, Caller, Entry, Subject},
    driver,
    changeset_routes::read_rows,
    cs_build::{self, CsTable},
    export_text::{export_file_name, my_x, pg_x, safe_file_name, writer, ExCol, Format, Out, XV},
    grid::{self, Dialect},
    grid_routes::{close, load_table, my_err, my_param, open, pg_err, Conn, DbErr, Fail, PgTyped},
    introspect_routes::{ready, Ready},
    ovalue::{OMap, OValue},
    readonly::is_read_only_query,
    server_routes::refuse,
    sqlsplit, *,
};
use axum::{
    body::{Body, Bytes},
    extract::Path as Param,
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use mysql_async::{prelude::Queryable, Params as MyParams};
use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    sync::{
        atomic::{AtomicUsize, Ordering},
        LazyLock, Mutex,
    },
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, oneshot};
use tokio_postgres::SimpleQueryMessage;

const READONLY_RAW_SQL: &str = "Connection is readonly — this SQL condition is not a plain read. Change this in PPM web UI.";
/// Exports open at once — waiting for their download or downloading.
const MAX_OPEN_EXPORTS: usize = 8;
const TICKET_TTL: Duration = Duration::from_secs(30);
const EXPORT_WRITE_TIMEOUT_SEC: u32 = 900;
const BATCH_ROWS: usize = 1_000;
const BATCH_BYTES: usize = 8 * 1024 * 1024;
const EDGE_ROWS: usize = 5;
const LEGACY_LIMIT: i64 = 10_000;

// ---------------------------------------------------------------------------------------------- slots and tickets

struct Slot;
static OPEN: AtomicUsize = AtomicUsize::new(0);

impl Slot {
    fn reserve() -> Option<Slot> {
        OPEN.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| (n < MAX_OPEN_EXPORTS).then_some(n + 1)).ok().map(|_| Slot)
    }
}
impl Drop for Slot {
    fn drop(&mut self) {
        OPEN.fetch_sub(1, Ordering::SeqCst);
    }
}

type Batch = Vec<Vec<XV>>;

/// What an audit entry needs, read when the export began: it is written long after its request was answered.
struct AuditCtx {
    home: PathBuf,
    id: Option<i64>,
    name: String,
    kind: String,
    caller: Caller,
    params: Value,
    sql: String,
    started: Instant,
}

struct ExportJob {
    rx: mpsc::Receiver<Result<Batch, String>>,
    task: tokio::task::AbortHandle,
    _slot: Slot,
    audit: AuditCtx,
    out: Box<dyn Out>,
    columns: Vec<String>,
    rows: u64,
    head: Vec<Vec<XV>>,
    tail: VecDeque<Vec<XV>>,
    opened: bool,
    ended: bool,
}

/// `Number.prototype.toLocaleString("en-US")` of a whole number.
pub(super) fn with_commas(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

impl ExportJob {
    fn count(&mut self, batch: &Batch) {
        self.rows += batch.len() as u64;
        for row in batch {
            // One past the edge, so the stored sample says rows were left out between head and tail.
            if self.head.len() <= EDGE_ROWS {
                self.head.push(row.clone());
            } else {
                self.tail.push_back(row.clone());
                if self.tail.len() > EDGE_ROWS {
                    self.tail.pop_front();
                }
            }
        }
    }

    /// Audits the export once; `error` is why it did not complete.
    fn end(&mut self, error: Option<String>) {
        if self.ended {
            return;
        }
        self.ended = true;
        self.task.abort();
        let sample = json!({
            "columns": self.columns.iter().map(|c| json!({"name": c})).collect::<Vec<_>>(),
            "rows": self.head.iter().chain(self.tail.iter()).map(|row| Value::Array(row.iter().map(XV::sample).collect())).collect::<Vec<_>>(),
        });
        let a = &self.audit;
        let entry = Entry {
            sql: &a.sql,
            source: "export",
            operation: "select",
            params: Some(a.params.clone()),
            status: if error.is_none() { "ok" } else { "error" },
            error: error.as_deref(),
            count: Some(self.rows),
            duration: a.started.elapsed().as_millis(),
            result: Some(&sample),
        };
        let _ = audit::insert(&a.home, &Subject { id: a.id, name: &a.name, db_type: &a.kind }, &a.caller, &entry);
    }
}

impl Drop for ExportJob {
    fn drop(&mut self) {
        let why = if self.opened { format!("The download was stopped after {} rows", with_commas(self.rows)) } else { "The download never started".into() };
        self.end(Some(why));
    }
}

enum Payload {
    File(tokio::fs::File),
    Export(Box<ExportJob>),
    Cell(Vec<u8>, Slot),
}

struct Download {
    file_name: String,
    content_type: &'static str,
    payload: Payload,
}

pub(super) fn file_ticket(file: tokio::fs::File, file_name: String, content_type: &'static str) -> String {
    issue(Download { file_name, content_type, payload: Payload::File(file) })
}

static WAITING: LazyLock<Mutex<HashMap<String, Download>>> = LazyLock::new(Default::default);

fn ticket_shape(ticket: &str) -> bool {
    ticket.len() == 43 && ticket.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn new_ticket() -> String {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    use ring::rand::SecureRandom;
    let mut bytes = [0u8; 32];
    ring::rand::SystemRandom::new().fill(&mut bytes).expect("the system has random bytes");
    URL_SAFE_NO_PAD.encode(bytes)
}

/// A ticket for `download`, let go of unless it is claimed within the time to live.
fn issue(download: Download) -> String {
    let ticket = new_ticket();
    WAITING.lock().unwrap().insert(ticket.clone(), download);
    let expired = ticket.clone();
    tokio::spawn(async move {
        tokio::time::sleep(TICKET_TTL).await;
        let gone = WAITING.lock().unwrap().remove(&expired);
        drop(gone);
    });
    ticket
}

/// Whether the ticket would be claimed now — what the auth middleware asks, without spending it.
pub(crate) fn valid_ticket(ticket: &str) -> bool {
    ticket_shape(ticket) && WAITING.lock().unwrap().contains_key(ticket)
}

fn claim(ticket: &str) -> Option<Download> {
    if !ticket_shape(ticket) {
        return None;
    }
    WAITING.lock().unwrap().remove(ticket)
}

fn attachment(name: &str) -> String {
    let mut encoded = String::new();
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~".contains(&b) {
            encoded.push(b as char);
        } else {
            encoded.push_str(&format!("%{b:02X}"));
        }
    }
    format!("attachment; filename*=UTF-8''{encoded}")
}

fn stream_of(job: ExportJob) -> Body {
    let mut job = job;
    job.opened = true;
    let stream = futures_util::stream::unfold((Some(job), false), |(state, started)| async move {
        let mut job = state?;
        if !started {
            let head = job.out.start();
            if !head.is_empty() {
                return Some((Ok::<Bytes, std::io::Error>(Bytes::from(head)), (Some(job), true)));
            }
        }
        loop {
            match job.rx.recv().await {
                Some(Ok(batch)) => {
                    job.count(&batch);
                    let bytes = job.out.batch(&batch);
                    if !bytes.is_empty() {
                        return Some((Ok(Bytes::from(bytes)), (Some(job), true)));
                    }
                }
                Some(Err(message)) => {
                    job.end(Some(message.clone()));
                    return Some((Err(std::io::Error::other(message)), (None, true)));
                }
                None => {
                    let tail = job.out.finish();
                    job.end(None);
                    return Some((Ok(Bytes::from(tail)), (None, true)));
                }
            }
        }
    });
    Body::from_stream(stream)
}

fn cell_stream(bytes: Vec<u8>, slot: Slot) -> Body {
    let stream = futures_util::stream::unfold((bytes, 0usize, slot), |(bytes, at, slot)| async move {
        if at >= bytes.len() {
            return None;
        }
        let end = (at + 1024 * 1024).min(bytes.len());
        let chunk = Bytes::copy_from_slice(&bytes[at..end]);
        Some((Ok::<Bytes, std::io::Error>(chunk), (bytes, end, slot)))
    });
    Body::from_stream(stream)
}

/// An error body with `ok` before `error`, the order the pinned server writes its keys in, which this route's text is compared by.
fn refusal(status: StatusCode, message: &str) -> Response {
    let body = format!("{{\"ok\":false,\"error\":{}}}", Value::String(message.into()));
    (status, [(header::CONTENT_TYPE, "application/json")], body).into_response()
}

/// `GET /api/db/grid-export/{ticket}` — the file, once. The ticket stands in for the Authorization header a download cannot send.
pub(super) async fn download(Param(ticket): Param<String>, method: Method) -> Response {
    // A HEAD answered with the GET handler would spend the ticket and leave the read open with nothing to take its rows.
    if method != Method::GET {
        let mut response = refusal(StatusCode::METHOD_NOT_ALLOWED, "Download the export with GET");
        response.headers_mut().insert(header::ALLOW, HeaderValue::from_static("GET"));
        return response;
    }
    let Some(download) = claim(&ticket) else {
        return refusal(StatusCode::NOT_FOUND, "This export has been downloaded already, or waited too long. Export again.");
    };
    let Download { file_name, content_type, payload } = download;
    let body = match payload {
        Payload::File(file) => Body::from_stream(futures_util::stream::try_unfold(file, |mut file| async move {
            use tokio::io::AsyncReadExt;
            let mut buf = vec![0; 64 * 1024];
            let n = file.read(&mut buf).await?;
            buf.truncate(n);
            Ok::<_,std::io::Error>((n != 0).then_some((buf,file)))
        })),
        Payload::Export(job) => stream_of(*job),
        Payload::Cell(bytes, slot) => cell_stream(bytes, slot),
    };
    let mut response = Response::new(body);
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    if let Ok(v) = HeaderValue::from_str(&attachment(&file_name)) {
        headers.insert(header::CONTENT_DISPOSITION, v);
    }
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    response
}

// ---------------------------------------------------------------------------------------------- the readers

/// Waits for the first batch (or the end, or a failure) of a read that goes on in a task of its own.
pub(super) struct Reading {
    pub(super) columns: Vec<ExCol>,
    pub(super) rx: mpsc::Receiver<Result<Batch, String>>,
    pub(super) task: tokio::task::AbortHandle,
}

struct Sender {
    tx: mpsc::Sender<Result<Batch, String>>,
    ready: Option<oneshot::Sender<Result<Vec<ExCol>, DbErr>>>,
    columns: Vec<ExCol>,
}

impl Sender {
    /// Hands a batch over; the first one also tells the request the read works. `false` when nobody is reading any more.
    async fn send(&mut self, batch: Batch) -> bool {
        let sent = self.tx.send(Ok(batch)).await.is_ok();
        if let Some(ready) = self.ready.take() {
            let _ = ready.send(Ok(std::mem::take(&mut self.columns)));
        }
        sent
    }
    async fn fail(&mut self, e: DbErr) {
        match self.ready.take() {
            Some(ready) => {
                let _ = ready.send(Err(e));
            }
            None => {
                let _ = self.tx.send(Err(e.message)).await;
            }
        }
    }
    fn send_blocking(&mut self, batch: Batch) -> bool {
        let sent = self.tx.blocking_send(Ok(batch)).is_ok();
        if let Some(ready) = self.ready.take() {
            let _ = ready.send(Ok(std::mem::take(&mut self.columns)));
        }
        sent
    }
    fn fail_blocking(&mut self, e: DbErr) {
        match self.ready.take() {
            Some(ready) => {
                let _ = ready.send(Err(e));
            }
            None => {
                let _ = self.tx.blocking_send(Err(e.message));
            }
        }
    }
    /// The read ended without a failure; a request still waiting hears it works.
    fn done(&mut self) {
        if let Some(ready) = self.ready.take() {
            let _ = ready.send(Ok(std::mem::take(&mut self.columns)));
        }
    }
}

async fn run_pg(cfg: &config::Cfg, readonly: bool, built: &grid::Built, out: &mut Sender) -> Result<(), DbErr> {
    let (client, _) = driver::connect_pg_session(cfg, readonly).await.map_err(|e| DbErr { message: e.message, state: e.sqlstate.unwrap_or_default(), errno: 0 })?;
    client.batch_execute("BEGIN READ ONLY").await.map_err(|e| pg_err(&e))?;
    client.batch_execute("SET LOCAL cursor_tuple_fraction = 1").await.map_err(|e| pg_err(&e))?;
    let stmt = client.prepare(&built.sql).await.map_err(|e| pg_err(&e))?;
    out.columns = stmt.columns().iter().map(|c| ExCol { name: c.name().into(), kind: grid::classify_postgres(&super::rows::pg_type_name(c.type_())) }).collect();
    let types: Vec<tokio_postgres::types::Type> = stmt.columns().iter().map(|c| c.type_().clone()).collect();
    let mut binder = PgTyped { types: stmt.params().to_vec(), next: 0 };
    let sql = (built.rebuild)(&mut binder).map_err(|e| DbErr { message: e.0, state: String::new(), errno: 0 })?;
    client.batch_execute(&format!("DECLARE ppm_export NO SCROLL CURSOR FOR {sql}")).await.map_err(|e| pg_err(&e))?;
    let mut count = 1usize;
    loop {
        let mut rows: Batch = Vec::new();
        let mut widest = 0usize;
        for message in client.simple_query(&format!("FETCH FORWARD {count} FROM ppm_export")).await.map_err(|e| pg_err(&e))? {
            if let SimpleQueryMessage::Row(row) = message {
                let values: Vec<XV> = types.iter().enumerate().map(|(i, ty)| row.get(i).map(|t| pg_x(ty, t)).unwrap_or(XV::Null)).collect();
                widest = widest.max(values.iter().map(XV::weight).sum());
                rows.push(values);
            }
        }
        let got = rows.len();
        if got > 0 && !out.send(rows).await {
            return Ok(());
        }
        if got < count {
            return Ok(());
        }
        count = 1.max(BATCH_ROWS.min(2 * count).min(BATCH_BYTES / widest.max(1)));
    }
}

async fn run_my(cfg: &config::Cfg, readonly: bool, built: &grid::Built, out: &mut Sender) -> Result<(), DbErr> {
    let mut conn = driver::connect_my_session(cfg, readonly).await.map_err(|e| DbErr { message: e.message, state: e.sqlstate.unwrap_or_default(), errno: 0 })?;
    let result = async {
        conn.query_drop(format!("SET SESSION net_write_timeout = {EXPORT_WRITE_TIMEOUT_SEC}")).await.map_err(|e| my_err(&e))?;
        conn.query_drop("START TRANSACTION READ ONLY").await.map_err(|e| my_err(&e))?;
        let stmt = conn.prep(&built.sql).await.map_err(|e| my_err(&e))?;
        let bound = if built.params.is_empty() { MyParams::Empty } else { MyParams::Positional(built.params.iter().enumerate().map(|(i, v)| my_param(v, stmt.params().get(i))).collect()) };
        let mut result = conn.exec_iter(stmt, bound).await.map_err(|e| my_err(&e))?;
        let columns = result.columns().unwrap_or_else(|| std::sync::Arc::from(Vec::new()));
        out.columns = columns.iter().map(|c| ExCol { name: c.name_str().into_owned(), kind: grid::classify_mysql(&super::rows::my_type_name(c)) }).collect();
        let mut batch: Batch = Vec::new();
        let mut bytes = 0usize;
        while let Some(row) = result.next().await.map_err(|e| my_err(&e))? {
            let values: Vec<XV> = row.unwrap().into_iter().enumerate().map(|(i, v)| my_x(v, &columns[i])).collect();
            bytes += values.iter().map(XV::weight).sum::<usize>();
            batch.push(values);
            if batch.len() >= BATCH_ROWS || bytes >= BATCH_BYTES {
                if !out.send(std::mem::take(&mut batch)).await {
                    return Ok(());
                }
                bytes = 0;
            }
        }
        if !batch.is_empty() {
            out.send(batch).await;
        }
        Ok(())
    }
    .await;
    let _ = conn.disconnect().await;
    result
}

/// SQLite's read: a read-only handle of its own, closed with the rows, batches by the same limits as the others.
fn run_sqlite(t: &super::sqlite_target::Target, built: &grid::Built, out: &mut Sender) -> Result<(), DbErr> {
    let db = t.open(true).map_err(|f| DbErr { message: f.1, state: String::new(), errno: 0 })?;
    let err = |e: rusqlite::Error| DbErr { message: Failure::from(e).1, state: String::new(), errno: 0 };
    let mut stmt = db.prepare(&built.sql).map_err(err)?;
    out.columns = stmt.columns().map(|c| ExCol { name: c.name().into(), kind: grid::classify_sqlite(c.decl_type().unwrap_or("")) }).collect();
    let count = stmt.column_count();
    let bound: Vec<rusqlite::types::Value> = built.params.iter().map(super::sqlite_run::bind).collect();
    let mut cursor = stmt.query(rusqlite::params_from_iter(bound)).map_err(err)?;
    let mut batch: Batch = Vec::new();
    let mut bytes = 0usize;
    while let Some(row) = cursor.next().map_err(err)? {
        let values: Vec<XV> = (0..count).map(|i| row.get_ref(i).map(super::sqlite_run::export_value)).collect::<Result<_, _>>().map_err(err)?;
        bytes += values.iter().map(XV::weight).sum::<usize>();
        batch.push(values);
        if batch.len() >= BATCH_ROWS || bytes >= BATCH_BYTES {
            if !out.send_blocking(std::mem::take(&mut batch)) {
                return Ok(());
            }
            bytes = 0;
        }
    }
    if !batch.is_empty() {
        out.send_blocking(batch);
    }
    Ok(())
}

pub(super) async fn start_reading(r: &Ready, built: grid::Built) -> Result<Reading, DbErr> {
    let (tx, rx) = mpsc::channel(2);
    let (ready_tx, ready_rx) = oneshot::channel();
    let (cfg, readonly, postgres) = (r.cfg.clone(), r.readonly, r.postgres);
    let task = if let Some(t) = r.sqlite.clone() {
        tokio::task::spawn_blocking(move || {
            let mut out = Sender { tx, ready: Some(ready_tx), columns: Vec::new() };
            match run_sqlite(&t, &built, &mut out) {
                Ok(()) => out.done(),
                Err(e) => out.fail_blocking(e),
            }
        })
    } else {
        tokio::spawn(async move {
        let mut out = Sender { tx, ready: Some(ready_tx), columns: Vec::new() };
        let finished = if postgres { run_pg(&cfg, readonly, &built, &mut out).await } else { run_my(&cfg, readonly, &built, &mut out).await };
        match finished {
            Ok(()) => out.done(),
            Err(e) => out.fail(e).await,
        }
        })
    };
    match ready_rx.await {
        Ok(Ok(columns)) => Ok(Reading { rx, task: task.abort_handle(), columns }),
        Ok(Err(e)) => Err(e),
        Err(_) => Err(DbErr { message: "The export's read stopped".into(), state: String::new(), errno: 0 }),
    }
}

// ---------------------------------------------------------------------------------------------- POST /grid/export

fn dialect_of(r: &Ready) -> Dialect {
    Dialect { postgres: r.postgres, sqlite: r.sqlite.is_some() }
}

fn default_schema(r: &Ready) -> Option<&'static str> {
    r.postgres.then_some("public")
}

fn sql_dialect(r: &Ready) -> sqlsplit::Dialect {
    if r.sqlite.is_some() {
        sqlsplit::Dialect::Sqlite
    } else if r.postgres { sqlsplit::Dialect::Postgres } else { sqlsplit::Dialect::Mysql }
}

fn blocks_raw_sql(r: &Ready, filters: &[grid::Group]) -> bool {
    r.readonly && grid::raw_sql_conditions(filters).iter().any(|sql| !is_read_only_query(&format!("SELECT 1 WHERE {sql}"), sql_dialect(r)))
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

fn groups_json(groups: &[grid::Group]) -> Value {
    Value::Array(groups.iter().map(grid::Group::to_json).collect())
}

/// `POST /connections/:id/grid/export` — every row the grid's filters leave, in its sort, as one file behind a ticket.
pub(super) async fn export(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>, headers: HeaderMap, body: Bytes) -> Result<Response, Failure> {
    let r = match ready(&s, id, &q, true).await {
        Ok(r) => r,
        Err(resp) => return Ok(resp),
    };
    export_with(s, r, q, headers, body).await
}

pub(super) async fn export_with(s: Server, r: Ready, q: Params, headers: HeaderMap, body: Bytes) -> Result<Response, Failure> {
    let started = Instant::now();
    let body: Value = match serde_json::from_slice(&body) {
        Ok(b) => b,
        Err(_) => return Ok(refuse(StatusCode::BAD_REQUEST, "Request body must be JSON")),
    };
    let req = match grid::parse_export(&body, default_schema(&r), |f| Format::parse(f).is_some()) {
        Ok(req) => req,
        Err(e) => return Ok(refuse(StatusCode::BAD_REQUEST, &e.0)),
    };
    let format = Format::parse(&req.format).expect("the format was checked");
    let d = dialect_of(&r);
    let scope = &req.scope;
    let caller = Caller::of(&headers);
    let mut params = serde_json::Map::new();
    if let Some(db) = q.get("database").filter(|d| !d.is_empty()) {
        params.insert("database".into(), json!(db));
    }
    params.insert("table".into(), json!(scope.table));
    if let Some(schema) = &scope.schema {
        params.insert("schema".into(), json!(schema));
    }
    params.insert("filters".into(), groups_json(&scope.filters));
    params.insert("anyColumn".into(), groups_json(&scope.any_column));
    params.insert("sort".into(), Value::Array(req.sort.iter().map(|s| json!({"column": s.column, "dir": if s.desc {"DESC"} else {"ASC"}})).collect()));
    params.insert("columns".into(), json!(req.columns));
    params.insert("format".into(), json!(req.format));
    let params = Value::Object(params);
    let entry = |sql: &str, status: &'static str, error: Option<&str>| {
        let e = Entry { sql, source: "export", operation: "select", params: Some(params.clone()), status, error, count: None, duration: started.elapsed().as_millis(), result: None };
        log(&s, &r, &caller, &e)
    };

    if blocks_raw_sql(&r, &scope.filters) {
        let attempted: Vec<String> = grid::raw_sql_conditions(&scope.filters).into_iter().map(|sql| format!("({sql})")).collect();
        let sql = format!("SELECT * FROM {} WHERE {}", d.qualify(&scope.table, scope.schema.as_deref()), attempted.join(" AND "));
        let failed = entry(&sql, "blocked", Some(READONLY_RAW_SQL));
        return Ok(finish(refuse(StatusCode::FORBIDDEN, READONLY_RAW_SQL), failed));
    }

    let Some(slot) = Slot::reserve() else {
        return Ok(refuse(StatusCode::TOO_MANY_REQUESTS, &format!("{MAX_OPEN_EXPORTS} exports are already running. Export again once one has finished.")));
    };

    let opened = async {
        let mut conn = open(&r).await?;
        let table = load_table(&mut conn, &scope.table, scope.schema.as_deref()).await;
        close(conn).await;
        let table = table?;
        let (built, chosen) = grid::build_export_select(d, &table.columns, &req)?;
        let display = built.display_sql.clone();
        let reading = start_reading(&r, built).await?;
        Ok::<_, Fail>((display, chosen, reading))
    }
    .await;

    let (display, chosen, reading) = match opened {
        Ok(v) => v,
        Err(f) => {
            drop(slot);
            let (status, message) = f.answer();
            let mut failed = None;
            if status == StatusCode::INTERNAL_SERVER_ERROR || status == StatusCode::FORBIDDEN {
                let sql = format!("SELECT … FROM {}", d.qualify(&scope.table, scope.schema.as_deref()));
                failed = entry(&sql, if status == StatusCode::FORBIDDEN { "blocked" } else { "error" }, Some(&message));
            }
            return Ok(finish(refuse(status, &message), failed));
        }
    };

    let file_name = export_file_name(&scope.table, format);
    let columns: Vec<ExCol> = chosen.iter().map(|c| ExCol { name: c.name.clone(), kind: c.kind }).collect();
    let job = ExportJob {
        rx: reading.rx,
        task: reading.task,
        _slot: slot,
        audit: AuditCtx { home: s.home.to_path_buf(), id: r.subject().id, name: r.subject().name.to_owned(), kind: r.kind.clone(), caller: caller.clone(), params: params.clone(), sql: display, started },
        out: writer(format, d, &scope.table, columns),
        columns: chosen.iter().map(|c| c.name.clone()).collect(),
        rows: 0,
        head: Vec::new(),
        tail: VecDeque::new(),
        opened: false,
        ended: false,
    };
    let ticket = issue(Download { file_name: file_name.clone(), content_type: format.content_type(), payload: Payload::Export(Box::new(job)) });
    Ok((StatusCode::OK, Json(json!({"ok": true, "data": {"ticket": ticket, "fileName": file_name}}))).into_response())
}

// ---------------------------------------------------------------------------------------------- POST /grid/cell

struct CellRequest {
    table: String,
    schema: Option<String>,
    column: String,
    key: OMap,
    file_name: String,
}

/// `parseGridCellRequest`.
fn parse_cell(body: &OValue, default_schema: Option<&str>) -> Result<CellRequest, String> {
    let Some(object) = body.object() else {
        return Err("Request body must be an object".into());
    };
    let table = match object.get("table") {
        Some(OValue::String(t)) if !t.is_empty() => t.clone(),
        _ => return Err("table is required".into()),
    };
    match object.get("schema") {
        None | Some(OValue::Null) | Some(OValue::String(_)) => {}
        _ => return Err("schema must be text".into()),
    }
    let column = match object.get("column") {
        Some(OValue::String(c)) if !c.is_empty() => c.clone(),
        _ => return Err("column is required".into()),
    };
    let key = match object.get("key") {
        Some(OValue::Object(k)) if !k.is_empty() => k.clone(),
        _ => return Err("key must name the row".into()),
    };
    let file_name = match object.get("fileName") {
        Some(OValue::String(f)) if f.encode_utf16().count() <= 255 => f.clone(),
        _ => return Err("fileName must be text of at most 255 characters".into()),
    };
    let schema = match object.get("schema") {
        Some(OValue::String(s)) if !s.is_empty() => Some(s.clone()),
        _ => default_schema.map(str::to_string),
    };
    Ok(CellRequest { table, schema, column, key, file_name: safe_file_name(&file_name, "cell.bin") })
}

/// `POST /connections/:id/grid/cell` — Save cell to file for bytes the grid has only the start of: the row found again by its key, the
/// value read whole, and the file downloaded by ticket as an export's is, taking one of the same slots while it waits. Not audited.
pub(super) async fn cell(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>, body: Bytes) -> Result<Response, Failure> {
    let r = match ready(&s, id, &q, true).await {
        Ok(r) => r,
        Err(resp) => return Ok(resp),
    };
    cell_with(r, body).await
}

pub(super) async fn cell_with(r: Ready, body: Bytes) -> Result<Response, Failure> {
    let body: OValue = match serde_json::from_slice(&body) {
        Ok(b) => b,
        Err(_) => return Ok(refuse(StatusCode::BAD_REQUEST, "Request body must be JSON")),
    };
    let req = match parse_cell(&body, default_schema(&r)) {
        Ok(req) => req,
        Err(message) => return Ok(refuse(StatusCode::BAD_REQUEST, &message)),
    };
    let Some(slot) = Slot::reserve() else {
        return Ok(refuse(StatusCode::TOO_MANY_REQUESTS, &format!("{MAX_OPEN_EXPORTS} exports are already running. Export again once one has finished.")));
    };
    let read = async {
        let mut conn = open(&r).await?;
        let out = async {
            let loaded = load_table(&mut conn, &req.table, req.schema.as_deref()).await?;
            let table = CsTable { schema: req.schema.clone(), name: req.table.clone(), columns: loaded.columns, rowid_aliases: loaded.rowid_aliases };
            let statement = cs_build::select_cell(dialect_of(&r), &table, &req.column, &req.key).map_err(|e| Fail::Request(e.0))?;
            match &mut conn {
                Conn::Pg(client) => client.batch_execute("BEGIN READ ONLY").await.map_err(|e| pg_err(&e))?,
                Conn::My(client) => client.query_drop("START TRANSACTION READ ONLY").await.map_err(|e| my_err(&e))?,
                // A statement that only reads leaves no transaction behind.
                Conn::Sqlite(_) => {}
            }
            // This connection is dedicated to one download. Closing it ends the read transaction.
            Ok::<_, Fail>(read_rows(&mut conn, &statement).await?)
        }
        .await;
        close(conn).await;
        out
    }
    .await;
    let rows = match read {
        Ok(rows) => rows,
        Err(f) => return Ok(fail_response(&f)),
    };
    let bytes = match rows.as_slice() {
        [] => return Ok(refuse(StatusCode::NOT_FOUND, "The row is no longer there: refresh the table to see it")),
        [_, _, ..] => return Ok(refuse(StatusCode::CONFLICT, "More than one row has this key, so its cell cannot be told apart")),
        [row] => match row.first() {
            Some(XV::Bytes(b)) => b.clone(),
            Some(XV::Text(t)) => t.clone().into_bytes(),
            _ => return Ok(refuse(StatusCode::CONFLICT, "The cell no longer holds bytes or text: refresh the table to see what it holds")),
        },
    };
    let ticket = issue(Download { file_name: req.file_name.clone(), content_type: "application/octet-stream", payload: Payload::Cell(bytes, slot) });
    Ok((StatusCode::OK, Json(json!({"ok": true, "data": {"ticket": ticket, "fileName": req.file_name}}))).into_response())
}

fn fail_response(f: &Fail) -> Response {
    let (status, message) = f.answer();
    refuse(status, &message)
}

// ---------------------------------------------------------------------------------------------- GET /export (one click)

fn js_string(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => grid::js_number(n),
        Value::Array(a) => a.iter().map(js_string).collect::<Vec<_>>().join(","),
        Value::Object(m) => match (m.get("type"), m.get("data")) {
            (Some(Value::String(t)), Some(Value::Array(data))) if t == "Buffer" => {
                String::from_utf8_lossy(&data.iter().map(|b| b.as_u64().unwrap_or(0) as u8).collect::<Vec<_>>()).into_owned()
            }
            _ => "[object Object]".into(),
        },
    }
}

fn legacy_csv_field(text: &str) -> String {
    if text.contains(',') || text.contains('"') || text.contains('\n') { format!("\"{}\"", text.replace('"', "\"\"")) } else { text.to_string() }
}

/// `JSON.stringify(value, null, 2)` for a value whose own key order does not matter.
fn pretty(v: &Value, depth: usize, out: &mut String) {
    let pad = |n: usize| "  ".repeat(n);
    match v {
        Value::Array(a) if !a.is_empty() => {
            out.push_str("[\n");
            for (i, x) in a.iter().enumerate() {
                out.push_str(&pad(depth + 1));
                pretty(x, depth + 1, out);
                out.push_str(if i + 1 < a.len() { ",\n" } else { "\n" });
            }
            out.push_str(&pad(depth));
            out.push(']');
        }
        Value::Object(m) if !m.is_empty() => {
            out.push_str("{\n");
            let n = m.len();
            for (i, (k, x)) in m.iter().enumerate() {
                out.push_str(&format!("{}{}: ", pad(depth + 1), Value::String(k.clone())));
                pretty(x, depth + 1, out);
                out.push_str(if i + 1 < n { ",\n" } else { "\n" });
            }
            out.push_str(&pad(depth));
            out.push('}');
        }
        Value::Number(n) => out.push_str(&grid::js_number(n)),
        other => out.push_str(&other.to_string()),
    }
}

// Keep the database's JSON text until it can be written in JavaScript property order.
fn pg_legacy_json(ty: &tokio_postgres::types::Type, text: &str) -> Value {
    match ty.oid() {
        114 | 3802 => Value::String(text.into()),
        _ => super::rows::pg_scalar(ty, text),
    }
}

fn pretty_rows(columns: &[String], rows: &[Value], pg_cols: &[super::rows::Col]) -> String {
    if rows.is_empty() {
        return "[]".into();
    }
    let mut out = String::from("[\n");
    for (i, row) in rows.iter().enumerate() {
        out.push_str("  {\n");
        for (j, c) in columns.iter().enumerate() {
            out.push_str(&format!("    {}: ", Value::String(c.clone())));
            let value = row.get(c).unwrap_or(&Value::Null);
            let ty = pg_cols.iter().find(|col| col.name == *c).map(|col| col.type_name.as_str());
            let document = if matches!(ty, Some("json" | "jsonb")) {
                value.as_str().and_then(crate::design_crud::json::parse)
            } else {
                None
            };
            if let Some(document) = document {
                crate::design_crud::json::write(&document, 2, &mut out);
            } else if ty == Some("bytea") && value.is_object() {
                out.push_str("{\n      \"type\": \"Buffer\",\n      \"data\": ");
                pretty(&value["data"], 3, &mut out);
                out.push_str("\n    }");
            } else {
                pretty(value, 2, &mut out);
            }
            out.push_str(if j + 1 < columns.len() { ",\n" } else { "\n" });
        }
        out.push_str(if i + 1 < rows.len() { "  },\n" } else { "  }\n" });
    }
    out.push(']');
    out
}

/// `GET /connections/:id/export?table&schema&format=csv|json&limit` — the table's first rows (at most 10,000) as one file.
pub(super) async fn legacy(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>) -> Result<Response, Failure> {
    let r = match ready(&s, id, &q, true).await {
        Ok(r) => r,
        Err(resp) => return Ok(resp),
    };
    let Some(table) = q.get("table").filter(|t| !t.is_empty()).cloned() else {
        return Ok(refuse(StatusCode::BAD_REQUEST, "table query param required"));
    };
    let schema = q.get("schema").filter(|s| !s.is_empty()).cloned();
    let as_json = q.get("format").is_some_and(|f| f == "json");
    let limit = q.get("limit").map_or(LEGACY_LIMIT, |l| l.trim().split(|c: char| !(c.is_ascii_digit() || c == '-')).next().and_then(|n| n.parse::<i64>().ok()).unwrap_or(LEGACY_LIMIT)).min(LEGACY_LIMIT);
    let data = match driver_session(&r).await {
        Ok(Session::Pg(c)) => super::catalog_pg::table_page(&c, &table, schema.as_deref().unwrap_or("public"), 1, limit, None, false, if as_json { pg_legacy_json } else { super::rows::pg_scalar }).await.map_err(|e| driver::pg_error(&e, "").message),
        Ok(Session::My(mut c)) => {
            let out = super::catalog_my::table_data(&mut c, &table, schema.as_deref(), 1, limit, None, false).await.map_err(|e| driver::my_error(&e, "").message);
            let _ = c.disconnect().await;
            out.map(|page| (page, Vec::new()))
        }
        Err(message) => Err(message),
    };
    let (data, pg_cols) = match data {
        Ok(d) => d,
        Err(message) => return Ok(refuse(StatusCode::INTERNAL_SERVER_ERROR, &message)),
    };
    let columns: Vec<String> = data["columns"].as_array().map(|a| a.iter().filter_map(|c| c.as_str().map(str::to_string)).collect()).unwrap_or_default();
    let rows: &[Value] = data["rows"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let (body, content_type, ext) = if as_json {
        (pretty_rows(&columns, rows, &pg_cols), "application/json", "json")
    } else {
        let mut lines = vec![columns.iter().map(|c| legacy_csv_field(c)).collect::<Vec<_>>().join(",")];
        for row in rows {
            lines.push(columns.iter().map(|c| legacy_csv_field(&js_string(row.get(c).unwrap_or(&Value::Null)))).collect::<Vec<_>>().join(","));
        }
        (lines.join("\n"), "text/csv", "csv")
    };
    let mut response = Response::new(Body::from(body));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{table}.{ext}\"")) {
        headers.insert(header::CONTENT_DISPOSITION, v);
    }
    Ok(response)
}

enum Session {
    Pg(tokio_postgres::Client),
    My(mysql_async::Conn),
}

async fn driver_session(r: &Ready) -> Result<Session, String> {
    match open(r).await {
        Ok(Conn::Pg(c)) => Ok(Session::Pg(c)),
        Ok(Conn::My(c)) => Ok(Session::My(c)),
        Ok(Conn::Sqlite(_)) => Err("A SQLite file is exported through its own route".into()),
        Err(e) => Err(e.message),
    }
}
