//! What a saved PostgreSQL / MySQL connection holds: databases, objects, columns, structure, SQL of an object, the older
//! `/schema` and `/data`. Each route opens one session the way the pinned server's `connTarget` does (the held login
//! applied, `?database=` where the route takes it, the connection's read-only flag) and answers the pinned shapes.
use super::{
    catalog_my as my, catalog_pg as pg,
    config::{self, Cfg},
    driver::{self, Session},
    rows::{my_qualify, my_quote_ident, pg_quote_ident},
    server_routes::{opened as saved_opened, refuse},
    *,
};
use axum::{
    extract::Path as Param,
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use std::time::Duration;

/// A catalog read that has not answered by now is a connection that will not.
const STRUCTURE_TIMEOUT: Duration = Duration::from_secs(30);

pub(super) struct Ready {
    pub cfg: Cfg,
    pub readonly: bool,
    pub postgres: bool,
    pub id: i64,
    pub name: String,
    pub kind: String,
    /// A SQLite file or saved SQLite connection, already resolved: the routes then read it directly, not through `cfg`.
    pub sqlite: Option<std::sync::Arc<super::sqlite_target::Target>>,
}

impl Ready {
    pub(super) fn of_sqlite(t: super::sqlite_target::Target) -> Self {
        let (id, name) = match &t.saved {
            Some((id, name)) => (*id, name.clone()),
            None => (0, t.subject().name.to_owned()),
        };
        Self { cfg: Cfg(Vec::new()), readonly: t.readonly, postgres: false, id, name, kind: "sqlite".into(), sqlite: Some(std::sync::Arc::new(t)) }
    }

    /// Who the audit log names: a saved connection by id, a database file by its path.
    pub(super) fn subject(&self) -> audit::Subject<'_> {
        match &self.sqlite {
            Some(t) => t.subject(),
            None => audit::Subject { id: Some(self.id), name: &self.name, db_type: &self.kind },
        }
    }
}

fn failure(message: impl Into<String>) -> Response {
    refuse(StatusCode::INTERNAL_SERVER_ERROR, &message.into())
}
fn ok(data: Value) -> Response {
    (StatusCode::OK, Json(json!({"ok": true, "data": data}))).into_response()
}

/// The checks of `resolveTargetConn` and the config of `connTarget(conn, database?)`.
pub(super) async fn ready(s: &Server, id: String, q: &Params, with_database: bool) -> Result<Ready, Response> {
    let database = q.get("database").cloned();
    let o = saved_opened(s, id, database.clone(), false).await.map_err(|e| e.into_response())??;
    let Some(mut cfg) = o.cfg else {
        return Err(failure("A saved connection's config could not be decrypted"));
    };
    if with_database {
        if let Some(d) = config::read_database_param(database.as_deref()).map_err(|m| refuse(StatusCode::BAD_REQUEST, &m))? {
            cfg = config::with_database(&cfg, &d).map_err(|m| refuse(StatusCode::BAD_REQUEST, &m))?;
        }
    }
    Ok(Ready { postgres: o.row.kind == "postgres", readonly: o.row.readonly != 0, cfg, id: o.row.id, name: o.row.name.clone(), kind: o.row.kind.clone(), sqlite: None })
}

/// Opens the session and runs `body` under the structure timeout; a failure is the 500 the pinned routes answer.
async fn with_session<F, Fut>(r: &Ready, body: F) -> Response
where
    F: FnOnce(Session) -> Fut,
    Fut: std::future::Future<Output = Result<Value, String>>,
{
    let session = match driver::connect(&r.cfg, r.readonly).await {
        Ok(s) => s,
        Err(e) => return failure(e.message),
    };
    match tokio::time::timeout(STRUCTURE_TIMEOUT, body(session)).await {
        Ok(Ok(v)) => ok(v),
        Ok(Err(m)) => failure(m),
        Err(_) => failure("Connection timed out"),
    }
}

fn pg_msg(e: tokio_postgres::Error) -> String {
    driver::pg_error(&e, "").message
}
fn my_msg(e: mysql_async::Error) -> String {
    driver::my_error(&e, "").message
}

fn bad_request(message: &str) -> Response {
    refuse(StatusCode::BAD_REQUEST, message)
}

fn default_schema(postgres: bool) -> Option<String> {
    postgres.then(|| "public".to_string())
}
fn schema_param(q: &Params, postgres: bool) -> Option<String> {
    q.get("schema").filter(|s| !s.is_empty()).cloned().or_else(|| default_schema(postgres))
}

macro_rules! prep {
    ($s:expr, $id:expr, $q:expr, $db:expr) => {
        match ready(&$s, $id, &$q, $db).await {
            Ok(r) => r,
            Err(resp) => return Ok(resp),
        }
    };
}

pub(super) async fn databases(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>) -> Result<Response, Failure> {
    let r = prep!(s, id, q, false);
    Ok(with_session(&r, |session| async move {
        match session {
            Session::Pg(c) => Ok(json!(pg::list_databases(&c).await.map_err(pg_msg)?)),
            Session::My(mut c) => {
                let v = my::list_databases(&mut c).await.map_err(my_msg)?;
                let _ = c.disconnect().await;
                Ok(json!(v))
            }
        }
    })
    .await)
}

pub(super) async fn objects(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>) -> Result<Response, Failure> {
    let r = prep!(s, id, q, true);
    Ok(with_session(&r, |session| async move {
        match session {
            Session::Pg(c) => {
                let v = pg::version(&c).await.map_err(pg_msg)?;
                pg::list_objects(&c, v).await.map_err(pg_msg)
            }
            Session::My(mut c) => {
                let info = my::info(&mut c).await.map_err(my_msg)?;
                let out = my::list_objects(&mut c, &info).await.map_err(my_msg);
                let _ = c.disconnect().await;
                out
            }
        }
    })
    .await)
}

pub(super) async fn columns(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>) -> Result<Response, Failure> {
    let r = prep!(s, id, q, true);
    Ok(with_session(&r, |session| async move {
        match session {
            Session::Pg(c) => pg::list_columns(&c).await.map_err(pg_msg),
            Session::My(mut c) => {
                let info = my::info(&mut c).await.map_err(my_msg)?;
                let out = my::list_columns(&mut c, &info).await.map_err(my_msg);
                let _ = c.disconnect().await;
                out
            }
        }
    })
    .await)
}

/// The structure of one table or view, or `None` when there is none by that name.
pub(super) async fn structure_of(session: Session, schema: Option<&str>, table: &str) -> Result<Option<Value>, String> {
    match session {
        Session::Pg(c) => {
            let v = pg::version(&c).await.map_err(pg_msg)?;
            pg::get_structure(&c, v, schema.unwrap_or("public"), table).await.map_err(pg_msg)
        }
        Session::My(mut c) => {
            let info = my::info(&mut c).await.map_err(my_msg)?;
            let out = my::get_structure(&mut c, &info, schema, table).await.map_err(my_msg);
            let _ = c.disconnect().await;
            out
        }
    }
}

pub(super) async fn structure(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>) -> Result<Response, Failure> {
    let r = prep!(s, id, q, true);
    let Some(table) = q.get("table").filter(|t| !t.is_empty()).cloned() else {
        return Ok(bad_request("table query param required"));
    };
    let schema = schema_param(&q, r.postgres);
    let missing = match &schema {
        Some(sc) => format!("Table \"{sc}.{table}\" not found"),
        None => format!("Table \"{table}\" not found"),
    };
    let out = with_session(&r, |session| async move { structure_of(session, schema.as_deref(), &table).await.map(|v| v.unwrap_or(Value::Null)) }).await;
    // A `null` answer is the 404; any other body is the structure.
    Ok(null_is_not_found(out, &missing).await)
}

async fn null_is_not_found(resp: Response, message: &str) -> Response {
    if resp.status() != StatusCode::OK {
        return resp;
    }
    let (parts, body) = resp.into_parts();
    let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap_or_default();
    if serde_json::from_slice::<Value>(&bytes).ok().is_some_and(|v| v.get("data").is_some_and(Value::is_null)) {
        return refuse(StatusCode::NOT_FOUND, message);
    }
    Response::from_parts(parts, axum::body::Body::from(bytes))
}

const OBJECT_KINDS: [&str; 7] = ["table", "view", "matview", "function", "procedure", "trigger", "sequence"];

fn qualify(postgres: bool, name: &str, schema: Option<&str>) -> String {
    if postgres {
        format!("{}.{}", pg_quote_ident(schema.filter(|s| !s.is_empty()).unwrap_or("public")), pg_quote_ident(name))
    } else {
        my_qualify(name, schema)
    }
}
fn quote(postgres: bool, name: &str) -> String {
    if postgres { pg_quote_ident(name) } else { my_quote_ident(name) }
}

fn select_script(postgres: bool, t: &Value) -> String {
    let cols: Vec<String> = t["columns"].as_array().map(|a| a.iter().map(|c| quote(postgres, c["name"].as_str().unwrap_or(""))).collect()).unwrap_or_default();
    let list = if cols.is_empty() { "*".to_string() } else { cols.join(", ") };
    format!("SELECT {list}\nFROM {};", qualify(postgres, t["name"].as_str().unwrap_or(""), t["schema"].as_str()))
}

fn insert_script(postgres: bool, t: &Value) -> String {
    let target = qualify(postgres, t["name"].as_str().unwrap_or(""), t["schema"].as_str());
    let cols: Vec<&Value> = t["columns"].as_array().map(|a| a.iter().filter(|c| c["autoIncrement"] != json!(true) && c["generated"] != json!(true)).collect()).unwrap_or_default();
    if cols.is_empty() {
        return if postgres { format!("INSERT INTO {target} DEFAULT VALUES;") } else { format!("INSERT INTO {target} () VALUES ();") };
    }
    let names = cols.iter().map(|c| quote(postgres, c["name"].as_str().unwrap_or(""))).collect::<Vec<_>>().join(", ");
    let marks = cols.iter().map(|_| "?").collect::<Vec<_>>().join(", ");
    format!("INSERT INTO {target} ({names})\nVALUES ({marks});")
}

pub(super) async fn object_sql(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>) -> Result<Response, Failure> {
    let r = prep!(s, id, q, true);
    let (Some(kind), Some(name)) = (q.get("kind").filter(|k| OBJECT_KINDS.contains(&k.as_str())).cloned(), q.get("name").filter(|n| !n.is_empty()).cloned()) else {
        return Ok(bad_request("kind and name query params required"));
    };
    let schema = schema_param(&q, r.postgres);
    let args = q.get("args").cloned();
    let table = q.get("table").filter(|t| !t.is_empty()).cloned();
    let postgres = r.postgres;
    let not_found = format!("{}{name} not found", schema.as_ref().map(|s| format!("{s}.")).unwrap_or_default());
    let out = with_session(&r, |session| async move {
        let relational = matches!(kind.as_str(), "table" | "view" | "matview");
        match session {
            Session::Pg(c) => {
                let v = pg::version(&c).await.map_err(pg_msg)?;
                let sc = schema.clone().unwrap_or_else(|| "public".into());
                let relation = if relational { pg::get_structure(&c, v, &sc, &name).await.map_err(pg_msg)? } else { None };
                let actual = match relation.as_ref().and_then(|r| r["kind"].as_str()) {
                    Some("foreign") => "table".to_string(),
                    Some(k) => k.to_string(),
                    None => kind.clone(),
                };
                let create = pg::object_sql(&c, v, &pg::ObjectRef { schema: &sc, name: &name, kind: &actual, args: args.as_deref(), table: table.as_deref() }).await.map_err(pg_msg)?;
                scripts(postgres, actual, create, relation)
            }
            Session::My(mut c) => {
                let info = my::info(&mut c).await.map_err(my_msg)?;
                let relation = if relational { my::get_structure(&mut c, &info, schema.as_deref(), &name).await.map_err(my_msg)? } else { None };
                let actual = match relation.as_ref().and_then(|r| r["kind"].as_str()) {
                    Some(k) => k.to_string(),
                    None => kind.clone(),
                };
                let created = my::object_sql(&mut c, info.database.as_deref(), schema.as_deref(), &actual, &name).await.map_err(my_msg);
                let _ = c.disconnect().await;
                match created? {
                    Ok(create) => scripts(postgres, actual, create, relation),
                    Err(()) => Err(format!("The server did not return the definition of {name}; the login may lack the privilege to read it")),
                }
            }
        }
    })
    .await;
    Ok(null_is_not_found(out, &not_found).await)
}

/// `{ kind, create, select?, insert? }`, or `null` (answered as 404) when the object has no definition.
fn scripts(postgres: bool, actual: String, create: Option<String>, relation: Option<Value>) -> Result<Value, String> {
    let Some(create) = create else { return Ok(Value::Null) };
    let mut out = json!({"kind": actual, "create": create});
    if let Some(rel) = relation {
        out["select"] = json!(select_script(postgres, &rel));
        if actual == "table" {
            out["insert"] = json!(insert_script(postgres, &rel));
        }
    }
    Ok(out)
}

pub(super) async fn schema(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>) -> Result<Response, Failure> {
    let r = prep!(s, id, q, true);
    let Some(table) = q.get("table").filter(|t| !t.is_empty()).cloned() else {
        return Ok(bad_request("table query param required"));
    };
    let schema = q.get("schema").filter(|s| !s.is_empty()).cloned();
    Ok(with_session(&r, |session| async move {
        match session {
            Session::Pg(c) => pg::table_schema(&c, &table, schema.as_deref().unwrap_or("public")).await.map_err(pg_msg),
            Session::My(mut c) => {
                let out = my::table_schema(&mut c, &table, schema.as_deref()).await.map_err(my_msg);
                let _ = c.disconnect().await;
                out
            }
        }
    })
    .await)
}

/// `parseInt(text, 10)`: the leading integer, or none.
fn parse_int(text: Option<&String>) -> Option<i64> {
    let t = text?.trim_start();
    let end = t.char_indices().take_while(|(i, c)| c.is_ascii_digit() || (*i == 0 && (*c == '-' || *c == '+'))).last().map(|(i, c)| i + c.len_utf8())?;
    t[..end].parse().ok()
}

pub(super) async fn data(State(s): State<Server>, Param(id): Param<String>, Query(q): Query<Params>) -> Result<Response, Failure> {
    let r = prep!(s, id, q, true);
    let Some(table) = q.get("table").filter(|t| !t.is_empty()).cloned() else {
        return Ok(bad_request("table query param required"));
    };
    let schema = q.get("schema").filter(|s| !s.is_empty()).cloned();
    let page = parse_int(q.get("page")).unwrap_or(1);
    let limit = parse_int(q.get("limit")).unwrap_or(100).clamp(1, 1000);
    let order_by = q.get("orderBy").filter(|o| !o.is_empty()).cloned();
    let desc = q.get("orderDir").is_some_and(|d| d == "DESC");
    Ok(with_session(&r, |session| async move {
        match session {
            Session::Pg(c) => pg::table_data(&c, &table, schema.as_deref().unwrap_or("public"), page, limit, order_by.as_deref(), desc).await.map_err(pg_msg),
            Session::My(mut c) => {
                let out = my::table_data(&mut c, &table, schema.as_deref(), page, limit, order_by.as_deref(), desc).await.map_err(my_msg);
                let _ = c.disconnect().await;
                out
            }
        }
    })
    .await)
}
