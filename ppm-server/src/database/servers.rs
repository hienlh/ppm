//! Saved PostgreSQL / MySQL / MariaDB connections: the store (`saved_servers`, configs sealed with the connection key),
//! the routes that edit them and the Test / Log in / Disconnect operations. SQLite rows stay in `saved_sqlite`, untouched;
//! ids come from one counter so a server row and a file row never share or reuse an id.
use super::{
    config::{self, Cfg, ConfigError, J},
    driver::{self, DriverError},
    ppm_password, saved, secret_box, ssh_tunnel,
    url::{self, Engine, Parse},
    *,
};
use axum::{
    extract::Path as Param,
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use rusqlite::{params, OptionalExtension};
use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
    time::Instant,
};

const COLS: &str = "id,type,name,config,group_name,color,readonly,ai_access,sort_order,created_at,updated_at";
const DB_TYPES: &str = "postgres, mysql, mariadb, sqlite";

pub(super) struct Row {
    pub id: i64,
    pub kind: String,
    pub name: String,
    pub config: String,
    pub group_name: Option<String>,
    pub color: Option<String>,
    pub readonly: i64,
    pub ai_access: i64,
    pub sort_order: i64,
    pub created_at: String,
    pub updated_at: String,
}
fn row(r: &rusqlite::Row) -> rusqlite::Result<Row> {
    Ok(Row {
        id: r.get(0)?,
        kind: r.get(1)?,
        name: r.get(2)?,
        config: r.get(3)?,
        group_name: r.get(4)?,
        color: r.get(5)?,
        readonly: r.get(6)?,
        ai_access: r.get(7)?,
        sort_order: r.get(8)?,
        created_at: r.get(9)?,
        updated_at: r.get(10)?,
    })
}

pub(super) fn schema(db: &Connection) -> Result<(), Failure> {
    saved::schema(db)?;
    db.execute_batch("CREATE TABLE IF NOT EXISTS saved_sqlite_imports(connection_id INTEGER PRIMARY KEY REFERENCES saved_sqlite(id) ON DELETE CASCADE, config TEXT NOT NULL)")?;
    db.execute_batch("CREATE TABLE IF NOT EXISTS saved_servers(id INTEGER PRIMARY KEY,type TEXT NOT NULL CHECK(type IN ('postgres','mysql','mariadb')),name TEXT NOT NULL UNIQUE,config TEXT NOT NULL,group_name TEXT,color TEXT,readonly INTEGER NOT NULL DEFAULT 1,ai_access INTEGER NOT NULL DEFAULT 1,sort_order INTEGER NOT NULL,created_at TEXT DEFAULT CURRENT_TIMESTAMP,updated_at TEXT DEFAULT CURRENT_TIMESTAMP)")?;
    db.execute_batch("CREATE TABLE IF NOT EXISTS saved_server_tables(connection_id INTEGER NOT NULL,schema_name TEXT NOT NULL,table_name TEXT NOT NULL,row_count INTEGER NOT NULL,cached_at TEXT DEFAULT CURRENT_TIMESTAMP,PRIMARY KEY(connection_id,schema_name,table_name))")?;
    db.execute_batch("CREATE TABLE IF NOT EXISTS saved_driver_state(id TEXT PRIMARY KEY,removed INTEGER NOT NULL)")?;
    Ok(())
}

fn fail500(e: impl ToString) -> Failure {
    Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}
pub(super) fn key(s: &Server) -> Result<[u8; 32], Failure> {
    secret_box::load_key(&s.home, &s.protected).map_err(|e| fail500(format!("The saved connections' key cannot be used: {e}")))
}
pub(super) fn raw(key: &[u8;32], sealed: &str) -> Result<J,Failure> {
    let plain=secret_box::open(key,sealed).map_err(|e|fail500(format!("A saved connection's config could not be decrypted: {e}")))?;
    Ok(serde_json::from_str(&plain)?)
}
pub(super) fn open(key: &[u8;32], r: &Row) -> Result<Cfg,Failure> {
    Ok(imported::properties(&raw(key,&r.config)?))
}
fn seal(key: &[u8; 32], cfg: &Cfg) -> Result<String, Failure> {
    secret_box::seal(key, &cfg.json()).map_err(fail500)
}
fn out(status: StatusCode, body: Value) -> Response {
    (status, Json(body)).into_response()
}
fn refuse(status: StatusCode, message: &str) -> Response {
    out(status, json!({"ok":false,"error":message}))
}
fn field(status: StatusCode, name: &str, message: &str) -> Response {
    out(status, json!({"ok":false,"error":message,"field":name}))
}
fn config_error(e: ConfigError) -> Response {
    field(StatusCode::BAD_REQUEST, e.field, &e.message)
}

// ---- logins held in memory ---------------------------------------------------------------------------------------

type Held = HashMap<i64, (Option<String>, String)>;
fn held() -> std::sync::MutexGuard<'static, Held> {
    static HELD: OnceLock<Mutex<Held>> = OnceLock::new();
    HELD.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}
fn forget_login(id: i64) {
    held().remove(&id);
}

// ---- reads -------------------------------------------------------------------------------------------------------

pub(super) fn find(db: &Connection, id: &str) -> Result<Option<Row>, Failure> {
    Ok(db
        .query_row(&format!("SELECT {COLS} FROM saved_servers WHERE id=?1 OR name=?1 ORDER BY id=?1 DESC LIMIT 1"), [id], row)
        .optional()?)
}
pub(super) fn find_by_id_strict(db: &Connection, id: i64) -> Result<Option<Row>, Failure> {
    Ok(db.query_row(&format!("SELECT {COLS} FROM saved_servers WHERE id=?1"), [id], row).optional()?)
}
pub(super) fn all(db: &Connection) -> Result<Vec<Row>, Failure> {
    let mut st = db.prepare(&format!("SELECT {COLS} FROM saved_servers ORDER BY sort_order,id"))?;
    let rows = st.query_map([], row)?.collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}
fn by_id(db: &Connection, id: i64) -> Result<Row, Failure> {
    find(db, &id.to_string())?.ok_or_else(|| Failure(StatusCode::NOT_FOUND, "Connection not found".into()))
}
pub(super) fn name_taken(db: &Connection, name: &str, except: i64) -> Result<bool, Failure> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM saved_sqlite WHERE name=?1 AND id!=?2) OR EXISTS(SELECT 1 FROM saved_servers WHERE name=?1 AND id!=?2)",
        params![name, except],
        |r| r.get(0),
    )?)
}

/// A connection as the browser sees it: the row without its config, plus what the sidebar needs from the config.
pub(super) fn json_of(key: &[u8; 32], r: &Row) -> Value {
    let mut v = json!({"id":r.id,"type":r.kind,"name":r.name,"group_name":r.group_name,"color":r.color,"readonly":r.readonly,"ai_access":r.ai_access,"sort_order":r.sort_order,"created_at":r.created_at,"updated_at":r.updated_at,
        "password_mode":"save","logged_in":held().contains_key(&r.id),"allowed_databases":[],"allowed_databases_regex":null,"default_database":null,"single_database":false,"server":null,"user":null});
    if let Ok(cfg) = raw(key,&r.config) { imported::listing(&mut v,&cfg); }
    v
}

// ---- writes ------------------------------------------------------------------------------------------------------

fn next_id(db: &Connection) -> Result<i64, Failure> {
    let seq: i64 = db.query_row("SELECT COALESCE((SELECT seq FROM sqlite_sequence WHERE name='saved_sqlite'),0)", [], |r| r.get(0))?;
    let a: i64 = db.query_row("SELECT COALESCE(MAX(id),0) FROM saved_servers", [], |r| r.get(0))?;
    let b: i64 = db.query_row("SELECT COALESCE(MAX(id),0) FROM saved_sqlite", [], |r| r.get(0))?;
    let id = seq.max(a).max(b) + 1;
    // The file table's own counter must never hand this id out later.
    if db.execute("UPDATE sqlite_sequence SET seq=?1 WHERE name='saved_sqlite'", [id])? == 0 {
        db.execute("INSERT INTO sqlite_sequence(name,seq) VALUES('saved_sqlite',?1)", [id])?;
    }
    Ok(id)
}
pub(super) fn next_sort(db: &Connection) -> Result<i64, Failure> {
    Ok(db.query_row("SELECT MAX(COALESCE((SELECT MAX(sort_order) FROM saved_sqlite),-1),COALESCE((SELECT MAX(sort_order) FROM saved_servers),-1))+1", [], |r| r.get(0))?)
}
fn insert(
    db: &Connection,
    kind: &str,
    name: &str,
    ciphertext: &str,
    group: Option<&str>,
    color: Option<&str>,
    readonly: Option<i64>,
    ai: Option<i64>,
) -> Result<i64, Failure> {
    let id = next_id(db)?;
    let sort = next_sort(db)?;
    db.execute(
        "INSERT INTO saved_servers(id,type,name,config,group_name,color,readonly,ai_access,sort_order) VALUES(?1,?2,?3,?4,?5,?6,COALESCE(?7,1),COALESCE(?8,1),?9)",
        params![id, kind, name, ciphertext, group, color, readonly, ai, sort],
    )?;
    Ok(id)
}
/// A checkbox sent as a boolean or as 1/0; left out is no change.
fn flag(v: Option<&Value>) -> Option<i64> {
    v.map(|v| match v {
        Value::Null | Value::Bool(false) => 0,
        Value::Number(n) => (n.as_f64() != Some(0.0)) as i64,
        Value::String(s) => (!s.is_empty()) as i64,
        _ => 1,
    })
}
pub(super) fn announce(s: &Server) {
    let _ = s.events.send(json!({"type":"db:connections_changed"}).to_string());
}
fn valid_hex(c: &str) -> bool {
    c.strip_prefix('#').is_some_and(|h| matches!(h.len(), 3 | 6) && h.bytes().all(|b| b.is_ascii_hexdigit()))
}
fn color_bad(v: Option<&Value>) -> Option<Response> {
    let c = v?.as_str().filter(|c| !c.is_empty())?;
    (!valid_hex(c)).then(|| refuse(StatusCode::BAD_REQUEST, "color must be a valid hex color (e.g. #3b82f6)"))
}
fn js_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "null".into(),
        Value::Object(_) => "[object Object]".into(),
        other => other.to_string(),
    }
}

pub(super) fn create(s: &Server, db: &mut Connection, body: &Value, name: &str, engine: Engine) -> Result<Response, Failure> {
    let key = key(s)?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    if name_taken(&tx, name, -1)? {
        return Ok(field(StatusCode::CONFLICT, "name", &format!("A connection named \"{name}\" already exists")));
    }
    let cfg = match config::normalize(engine, &body["connectionConfig"], None) {
        Ok(c) => c,
        Err(e) => return Ok(config_error(e)),
    };
    let id = insert(&tx, engine.name(), name, &seal(&key,&cfg)?, body["groupName"].as_str(), body["color"].as_str(), flag(body.get("readonly")), flag(body.get("aiAccess")))?;
    let saved = by_id(&tx, id)?;
    tx.commit()?;
    announce(s);
    Ok(out(StatusCode::CREATED, json!({"ok":true,"data":json_of(&key, &saved)})))
}

pub(super) fn update(s: &Server, db: &mut Connection, saved: Row, body: &Value) -> Result<Response, Failure> {
    let key = key(s)?;
    if let Some(r) = color_bad(body.get("color")) {
        return Ok(r);
    }
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let mut name: Option<String> = None;
    if let Some(n) = body.get("name") {
        let n = js_string(n).trim().to_string();
        if n.is_empty() {
            return Ok(field(StatusCode::BAD_REQUEST, "name", "Give the connection a name"));
        }
        if name_taken(&tx, &n, saved.id)? {
            return Ok(field(StatusCode::CONFLICT, "name", &format!("A connection named \"{n}\" already exists")));
        }
        name = Some(n);
    }
    let engine = Engine::from_type(&saved.kind).ok_or_else(|| fail500("Unknown connection type"))?;
    let before = open(&key, &saved)?;
    let mut cleared: Vec<&'static str> = vec![];
    let mut sealed: Option<String> = None;
    if let Some(input) = body.get("connectionConfig") {
        let normalized = match config::normalize(engine, input, Some(&before)) {
            Ok(c) => c,
            Err(e) => return Ok(config_error(e)),
        };
        let (cfg, gone) = config::drop_carried_secrets(&before, normalized, input);
        cleared = gone;
        // A held login belongs to the config it was typed for, and a tunnel to the settings it was opened with.
        forget_login(saved.id);
        if let Some(old) = ssh_tunnel::Settings::of(&before) {
            ssh_tunnel::close_settings_later(old);
        }
        sealed = Some(seal(&key, &cfg)?);
    }
    let mut sets: Vec<&str> = vec![];
    let mut vals: Vec<rusqlite::types::Value> = vec![];
    let mut add = |col: &'static str, v: rusqlite::types::Value| {
        sets.push(col);
        vals.push(v);
    };
    use rusqlite::types::Value as Sql;
    let text = |v: &Value| match v {
        Value::Null => Sql::Null,
        Value::String(t) => Sql::Text(t.clone()),
        other => Sql::Text(js_string(other)),
    };
    if let Some(n) = &name {
        add("name=?", Sql::Text(n.clone()));
    }
    if let Some(c) = sealed {
        add("config=?", Sql::Text(c));
    }
    if let Some(v) = body.get("groupName") {
        add("group_name=?", text(v));
    }
    if let Some(v) = body.get("color") {
        add("color=?", text(v));
    }
    if let Some(v) = flag(body.get("readonly")) {
        add("readonly=?", Sql::Integer(v));
    }
    if let Some(v) = flag(body.get("aiAccess")) {
        add("ai_access=?", Sql::Integer(v));
    }
    if !sets.is_empty() {
        vals.push(Sql::Integer(saved.id));
        tx.execute(&format!("UPDATE saved_servers SET {},updated_at=CURRENT_TIMESTAMP WHERE id=?", sets.join(",")), rusqlite::params_from_iter(vals))?;
    }
    let updated = by_id(&tx, saved.id)?;
    tx.commit()?;
    announce(s);
    let mut data = json_of(&key, &updated);
    if !cleared.is_empty() {
        data["secretsCleared"] = json!(cleared);
    }
    Ok(out(StatusCode::OK, json!({"ok":true,"data":data})))
}

pub(super) fn remove_in_tx(s: &Server, tx: &rusqlite::Transaction<'_>, saved: &Row) -> Result<(), Failure> {
    forget_login(saved.id);
    if let Some(old) = key(s).ok().and_then(|k| open(&k, saved).ok()).and_then(|c| ssh_tunnel::Settings::of(&c)) {
        ssh_tunnel::close_settings_later(old);
    }
    tx.execute("DELETE FROM saved_server_tables WHERE connection_id=?", [saved.id])?;
    tx.execute("DELETE FROM saved_servers WHERE id=?", [saved.id])?;
    Ok(())
}

pub(super) fn remove(s: &Server, db: &mut Connection, saved: Row) -> Result<Response, Failure> {
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    remove_in_tx(s, &tx, &saved)?;
    tx.commit()?;
    announce(s);
    Ok(out(StatusCode::OK, json!({"ok":true,"data":{"deleted":true}})))
}

pub(super) fn editable(s: &Server, saved: &Row) -> Result<Value, Failure> {
    imported::editable(&raw(&key(s)?, &saved.config)?)
}

pub(super) fn duplicate(s: &Server, db: &mut Connection, saved: Row) -> Result<Response, Failure> {
    let key = key(s)?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let mut n = 1;
    let name = loop {
        let candidate = if n == 1 { format!("{} (copy)", saved.name) } else { format!("{} (copy {n})", saved.name) };
        if !name_taken(&tx, &candidate, -1)? {
            break candidate;
        }
        n += 1;
    };
    let id = insert(&tx, &saved.kind, &name, &saved.config, saved.group_name.as_deref(), saved.color.as_deref(), Some(saved.readonly), Some(saved.ai_access))?;
    let copy = by_id(&tx, id)?;
    tx.commit()?;
    announce(s);
    Ok(out(StatusCode::CREATED, json!({"ok":true,"data":json_of(&key, &copy)})))
}

pub(super) fn move_folder(db: &Connection, from: &str, to: Option<&str>) -> Result<usize, Failure> {
    Ok(db.execute("UPDATE saved_servers SET group_name=?1,updated_at=datetime('now') WHERE group_name=?2", params![to, from])?)
}

// ---- export / import ---------------------------------------------------------------------------------------------

pub(super) fn export_rows(s: &Server, db: &Connection, body: &Value) -> Result<Response, Failure> {
    let required = crate::api::auth_enabled_in(db);
    if let Some((status, message)) = ppm_password::refusal_when(body.get("ppmPassword"), &s.token.get(), required) {
        return Ok(refuse(StatusCode::from_u16(status).unwrap_or(StatusCode::FORBIDDEN), &message));
    }
    let key = key(s)?;
    let mut items: Vec<(i64, i64, Value)> = vec![];
    for r in all(db)? {
        let cfg = raw(&key, &r.config)?;
        items.push((
            r.sort_order,
            r.id,
            json!({"type":r.kind,"name":r.name,"group_name":r.group_name,"color":r.color,"readonly":r.readonly,"ai_access":r.ai_access,"connection_config":serde_json::to_string(&cfg)?}),
        ));
    }
    let mut files = db.prepare("SELECT s.id,name,path,group_name,color,readonly,ai_access,sort_order,i.config FROM saved_sqlite s LEFT JOIN saved_sqlite_imports i ON i.connection_id=s.id")?;
    let mut rows = files.query([])?;
    while let Some(r) = rows.next()? {
        let config = match r.get::<_,Option<String>>(8)? {
            Some(ciphertext) => secret_box::open(&key, &ciphertext).map_err(fail500)?,
            None => Cfg(vec![("type".into(), J::str("sqlite")), ("path".into(), J::Str(r.get(2)?))]).json(),
        };
        items.push((
            r.get::<_, i64>(7)?,
            r.get::<_, i64>(0)?,
            json!({"type":"sqlite","name":r.get::<_,String>(1)?,"group_name":r.get::<_,Option<String>>(3)?,"color":r.get::<_,Option<String>>(4)?,"readonly":r.get::<_,i64>(5)?,"ai_access":r.get::<_,i64>(6)?,
                "connection_config":config}),
        ));
    }
    items.sort_by_key(|(sort, id, _)| (*sort, *id));
    let exported_at = jiff::Timestamp::now().strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
    Ok(out(
        StatusCode::OK,
        json!({"ok":true,"data":{"version":1,"exported_at":exported_at,"connections":items.into_iter().map(|(_, _, v)| v).collect::<Vec<_>>()}}),
    ))
}

pub(super) fn import_rows(s: &Server, db: &mut Connection, body: &Value) -> Result<Response, Failure> {
    let Some(entries) = body.get("connections").and_then(Value::as_array) else {
        return Ok(refuse(StatusCode::BAD_REQUEST, "connections array is required"));
    };
    let key = key(s)?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let mut names: std::collections::HashSet<String> = {
        let mut set = std::collections::HashSet::new();
        for table in ["saved_sqlite", "saved_servers"] {
            let mut st = tx.prepare(&format!("SELECT name FROM {table}"))?;
            for n in st.query_map([], |r| r.get::<_, String>(0))? {
                set.insert(n?);
            }
        }
        set
    };
    let mut created: Vec<Value> = vec![];
    let mut errors: Vec<String> = vec![];
    let truthy = |v: &Value| !matches!(v, Value::Null | Value::Bool(false) | Value::String(_) if v.as_str().is_none_or(str::is_empty)) && v.as_f64() != Some(0.0);
    for entry in entries {
        let kind = entry.get("type").filter(|v| truthy(v));
        let name_v = entry.get("name").filter(|v| truthy(v));
        let config_v = entry.get("connection_config").filter(|v| truthy(v));
        let (Some(kind), Some(name_v), Some(config_v)) = (kind, name_v, config_v) else {
            errors.push("Skipped: missing type/name/connection_config".into());
            continue;
        };
        let name0 = js_string(name_v);
        let kind = js_string(kind);
        if !["postgres", "mysql", "mariadb", "sqlite"].contains(&kind.as_str()) {
            errors.push(format!("Skipped \"{name0}\": invalid type \"{kind}\""));
            continue;
        }
        let Ok(raw) = serde_json::from_str::<J>(&js_string(config_v)) else {
            errors.push(format!("Skipped \"{name0}\": invalid connection_config JSON"));
            continue;
        };
        let mut name = name0.clone();
        let mut suffix = 2;
        while names.contains(&name) {
            name = format!("{name0} ({suffix})");
            suffix += 1;
        }
        let cfg=imported::properties(&raw);
        let path=cfg.text("path").unwrap_or("");
        if !path.trim().is_empty() {
            // The reference words it as `sqlitePathRefusal` does, which `ppm db import` prints as it stands.
            if let Some(why) = super::sqlite_target::refusal(&s.home, &s.protected, path) {
                errors.push(format!("Skipped \"{name0}\": {why}"));
                continue;
            }
        }
        let ciphertext=secret_box::seal(&key,&serde_json::to_string(&raw)?).map_err(fail500)?;
        if kind == "sqlite" {
            let path=if cfg.kind()=="sqlite" {path} else {""};
            let sort = next_sort(&tx)?;
            let id = next_id(&tx)?;
            tx.execute(
                "INSERT INTO saved_sqlite(id,name,path,group_name,color,readonly,ai_access,sort_order) VALUES(?1,?2,?3,?4,?5,COALESCE(?6,1),COALESCE(?7,1),?8)",
                params![id, name, path, entry["group_name"].as_str(), entry["color"].as_str(), (entry.get("readonly").and_then(Value::as_i64) == Some(0)).then_some(0), (entry.get("ai_access").and_then(Value::as_i64) == Some(0)).then_some(0), sort],
            )?;
            tx.execute("INSERT INTO saved_sqlite_imports(connection_id,config) VALUES(?,?)",params![id,ciphertext])?;
            names.insert(name);
            created.push(imported::file_listing(s,&tx,saved::json_by_id(&tx, id)?)?);
            continue;
        }
        let zero = |k: &str| (entry.get(k).and_then(Value::as_i64) == Some(0)).then_some(0);
        let id = insert(&tx, &kind, &name, &ciphertext, entry["group_name"].as_str(), entry["color"].as_str(), zero("readonly"), zero("ai_access"))?;
        names.insert(name);
        created.push(json_of(&key, &by_id(&tx, id)?));
    }
    tx.commit()?;
    announce(s);
    Ok(out(
        StatusCode::CREATED,
        json!({"ok":true,"data":{"imported":created.len(),"skipped":errors.len(),"errors":errors,"connections":created}}),
    ))
}

// ---- drivers -----------------------------------------------------------------------------------------------------

fn driver_removed(db: &Connection, id: &str) -> bool {
    db.query_row("SELECT removed FROM saved_driver_state WHERE id=?", [id], |r| r.get::<_, i64>(0)).optional().ok().flatten().unwrap_or(0) == 1
}
/// Whether the SSH tunnel driver has been installed (Settings → Database Drivers, or `ppm db driver install ssh`). Unlike the MySQL
/// driver it starts out missing, as in the pinned server: the row exists only after an install.
fn ssh_installed(db: &Connection) -> bool {
    db.query_row("SELECT removed FROM saved_driver_state WHERE id='ssh'", [], |r| r.get::<_, i64>(0)).optional().ok().flatten() == Some(0)
}
fn driver_status(db: &Connection, id: &str) -> Value {
    if id == "mysql" {
        let installed = !driver_removed(db, "mysql");
        json!({"id":"mysql","displayName":"MySQL / MariaDB","engines":["mysql","mariadb"],"usedFor":"MySQL and MariaDB connections","package":"mysql_async","version":"0.37.1","license":"MIT/Apache-2.0",
            "homepage":"https://github.com/blackbeam/mysql_async","state":if installed {"installed"} else {"missing"},
            "installed":if installed {json!({"version":"0.37.1","installedAt":"built in","bytes":0,"sha256":"","builtIn":true})} else {Value::Null},"installing":false,"removing":false})
    } else {
        let installed = ssh_installed(db);
        json!({"id":"ssh","displayName":"SSH tunnel","engines":[],"usedFor":"connections through an SSH tunnel","package":"russh","version":"0.65.4","license":"Apache-2.0",
            "homepage":"https://github.com/Eugeny/russh","state":if installed {"installed"} else {"missing"},
            "installed":if installed {json!({"version":"0.65.4","installedAt":"built in","bytes":0,"sha256":"","builtIn":true})} else {Value::Null},"installing":false,"removing":false})
    }
}
pub(crate) fn list_drivers(db: &Connection) -> Result<Vec<Value>, Failure> {
    schema(db)?;
    Ok(vec![driver_status(db, "mysql"), driver_status(db, "ssh")])
}
pub(super) async fn drivers(State(s): State<Server>) -> Reply {
    api::db(s, |db| Ok(api::ok(json!(list_drivers(db)?)))).await
}
pub(super) async fn uninstall_driver(State(s): State<Server>, Param(id): Param<String>) -> Result<Response, Failure> {
    api::db(s, move |db| {
        schema(db)?;
        if id != "mysql" && id != "ssh" {
            return Ok(refuse(StatusCode::NOT_FOUND, &format!("Unknown database driver: {id}")));
        }
        db.execute("INSERT INTO saved_driver_state(id,removed) VALUES(?1,1) ON CONFLICT(id) DO UPDATE SET removed=1", [&id])?;
        if id == "ssh" {
            // Removing the driver ends every tunnel it carries.
            ssh_tunnel::close_all_later();
        }
        Ok(out(StatusCode::OK, json!({"ok":true,"data":driver_status(db, &id)})))
    })
    .await
}
pub(super) async fn install_driver(State(s): State<Server>, Param(id): Param<String>) -> Result<Response, Failure> {
    api::db(s, move |db| {
        schema(db)?;
        match id.as_str() {
            "mysql" => {
                db.execute("INSERT INTO saved_driver_state(id,removed) VALUES('mysql',0) ON CONFLICT(id) DO UPDATE SET removed=0", [])?;
                Ok(out(StatusCode::OK, json!({"ok":true,"data":driver_status(db, "mysql")})))
            }
            "ssh" => {
                db.execute("INSERT INTO saved_driver_state(id,removed) VALUES('ssh',0) ON CONFLICT(id) DO UPDATE SET removed=0", [])?;
                Ok(out(StatusCode::OK, json!({"ok":true,"data":driver_status(db, "ssh")})))
            }
            _ => Ok(refuse(StatusCode::NOT_FOUND, &format!("Unknown database driver: {id}"))),
        }
    })
    .await
}

/// A 424 naming the driver a connection needs when it is not installed; None when the request can go ahead.
fn driver_missing(db: &Connection, kind: &str, cfg: Option<&Cfg>) -> Option<Response> {
    let body = |id: &str, name: &str| {
        out(
            StatusCode::FAILED_DEPENDENCY,
            json!({"ok":false,"error":format!("The {name} driver is not installed. Install it in Settings → Database Drivers, or run: ppm db driver install {id}"),"code":"DB_DRIVER_MISSING","driver":{"id":id,"displayName":name}}),
        )
    };
    if matches!(kind, "mysql" | "mariadb") && driver_removed(db, "mysql") {
        return Some(body("mysql", "MySQL / MariaDB"));
    }
    let ssh = cfg.and_then(|c| c.get("ssh")).is_some_and(|s| matches!(s, J::Obj(o) if o.iter().any(|(k, v)| k == "enabled" && *v == J::Bool(true))));
    (ssh && !ssh_installed(db)).then(|| body("ssh", "SSH tunnel"))
}

/// GET /api/db/ssh/agent: whether the PPM host has an SSH agent the agent method can use, and the login an empty one uses.
pub(super) async fn ssh_agent() -> Reply {
    let socket = ssh_tunnel::find_agent();
    Ok(api::ok(json!({"found":socket.is_some(),"socket":socket.map(|p| p.to_string_lossy().into_owned()),"user":ssh_tunnel::local_user()})))
}

// ---- login, test, tables -----------------------------------------------------------------------------------------

fn login_prompt(id: Option<i64>, name: &str, kind: &str, cfg: &Cfg) -> Value {
    let ask_user = cfg.password_mode() == "askUser";
    json!({"connectionId":id,"name":name,"type":kind,"user":if ask_user {String::new()} else {config::saved_login_user(cfg)},"askUser":ask_user})
}
fn login_required(prompt: Value) -> Response {
    let name = prompt["name"].as_str().filter(|n| !n.is_empty()).unwrap_or("this connection").to_string();
    out(StatusCode::PRECONDITION_REQUIRED, json!({"ok":false,"code":"DB_LOGIN_REQUIRED","error":format!("Log in to {name} to open it"),"login":prompt}))
}

pub(super) struct Opened {
    pub row: Row,
    pub saved: Option<Cfg>,
    /// The config to connect with: the held login applied.
    pub cfg: Option<Cfg>,
}

/// What every route below `/connections/:id/*` checks before it runs (the pinned server's middleware), in its order:
/// the `?database=` it names, the driver the engine needs, and the login a connection that asks for one must hold.
pub(super) fn guard(s: &Server, db: &Connection, row: Row, database: Option<&str>, is_login: bool) -> Result<Opened, Response> {
    let key = key(s).map_err(IntoResponse::into_response)?;
    let saved = open(&key, &row).ok();
    match config::read_database_param(database) {
        Err(m) => return Err(refuse(StatusCode::BAD_REQUEST, &m)),
        Ok(Some(d)) => {
            if let Some(cfg) = &saved {
                if let Err(m) = config::with_database(cfg, &d) {
                    return Err(refuse(StatusCode::BAD_REQUEST, &m));
                }
            }
        }
        Ok(None) => (),
    }
    if let Some(r) = driver_missing(db, &row.kind, saved.as_ref()) {
        return Err(r);
    }
    let mut effective = saved.clone();
    if !is_login {
        if let Some(cfg) = &saved {
            if cfg.asks_for_login() {
                let login = held().get(&row.id).cloned();
                match login {
                    None => return Err(login_required(login_prompt(Some(row.id), &row.name, &row.kind, cfg))),
                    Some((user, password)) => {
                        effective = Some(config::with_login(cfg, user.as_deref(), Some(&password)).map_err(config_error)?);
                    }
                }
            }
        }
    }
    Ok(Opened { row, saved, cfg: effective })
}

fn hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname").map(|h| h.trim().to_string()).unwrap_or_default()
}

fn redact(message: &str, cfg: &Cfg) -> String {
    let mut text = message.to_string();
    if let Some(cs) = cfg.text("connectionString").filter(|c| !c.is_empty()) {
        text = text.replace(cs, "<connection URL>");
        if let Parse::Url(p) = url::parse(cs) {
            if !p.password.is_empty() {
                for secret in [p.password.clone(), url::encode(&p.password)] {
                    text = text.replace(&format!(":{secret}@"), ":•••@");
                }
            }
        }
    }
    for (group, key) in [("ssh", "password"), ("ssh", "passphrase"), ("ssl", "keyPassword")] {
        if let Some(J::Obj(o)) = cfg.get(group) {
            if let Some(secret) = o.iter().find(|(k, _)| k == key).and_then(|(_, v)| v.as_str()).filter(|s| s.chars().count() >= 4) {
                text = text.replace(secret, "•••");
            }
        }
    }
    text
}

fn failure_details(cfg: &Cfg, e: &DriverError) -> String {
    let mut lines: Vec<String> = vec![];
    lines.extend(e.hint.clone());
    lines.extend(e.code_line.clone());
    if let (Some(Parse::Url(p)), Some(engine)) = (cfg.text("connectionString").map(url::parse), cfg.engine()) {
        let tunnelled = matches!(cfg.get("ssh"), Some(J::Obj(o)) if o.iter().any(|(k, v)| k == "enabled" && *v == J::Bool(true)));
        lines.push(format!("Server: {} ({}){}", url::target(&p), engine.label(), if tunnelled { ", as the SSH server sees it" } else { "" }));
        lines.push(format!("User: {}", if p.user.is_empty() { format!("{} (default)", engine.default_user()) } else { p.user.clone() }));
        lines.push(format!("SSL: {}", match &p.ssl {
            Some((n, v)) => format!("{n}={v}"),
            None => "not set in the URL".into(),
        }));
        if let Some(J::Obj(files)) = cfg.get("ssl") {
            let named: Vec<String> = [("CA certificate", "ca"), ("certificate", "cert"), ("key file", "key")]
                .iter()
                .filter_map(|(what, k)| files.iter().find(|(n, _)| n == k).and_then(|(_, v)| v.as_str()).filter(|f| !f.is_empty()).map(|f| format!("{what} {f}")))
                .collect();
            if !named.is_empty() {
                lines.push(format!("SSL files: {}", named.join(", ")));
            }
        }
    }
    lines.extend(ssh_tunnel::detail_lines(cfg));
    lines.push(format!("Checked from the PPM host ({}).", hostname()));
    lines.join("\n")
}

/// The form's Test, run from the PPM host: the version and databases, or the driver's words and its details.
pub(super) async fn run_test(cfg: &Cfg) -> Value {
    let started = Instant::now();
    let elapsed = || started.elapsed().as_millis() as u64;
    // A test's tunnel is its own: it is closed again whatever happens, and never ends one a saved connection is using.
    let scope = uuid::Uuid::new_v4().to_string();
    let probe = ssh_tunnel::with_scope(scope.clone(), tokio::time::timeout(std::time::Duration::from_secs(20), driver::probe(cfg))).await;
    let hops = ssh_tunnel::hops_in_scope(&scope);
    ssh_tunnel::close_scope(&scope).await;
    match probe {
        Ok(Ok(p)) => {
            let target = match cfg.text("connectionString").map(url::parse) {
                Some(Parse::Url(parts)) => url::target(&parts),
                _ => String::new(),
            };
            let mut v = json!({"ok":true,"version":p.version,"databases":p.databases,"target":target,"elapsedMs":elapsed()});
            if let Some(hops) = hops {
                v["ssh"] = json!(hops.iter().map(|h| json!({"host":h.host,"fingerprint":h.fingerprint,"firstSeen":h.first_seen})).collect::<Vec<_>>());
            }
            if let Some(tls) = p.tls {
                v["tls"] = json!(tls);
            }
            v
        }
        other => {
            let e = match other {
                Ok(Err(e)) => e,
                _ => DriverError::plain("The server did not answer in time"),
            };
            json!({"ok":false,"error":redact(&e.message, cfg),"details":redact(&failure_details(cfg, &e), cfg),"elapsedMs":elapsed()})
        }
    }
}

fn is_login(v: &Value) -> bool {
    v.as_object().is_some_and(|o| ["user", "password"].iter().all(|k| o.get(*k).is_none_or(Value::is_string)))
}

enum Prep {
    Done(Response),
    Test(Cfg),
}

pub(super) async fn test_unsaved(State(s): State<Server>, body: Option<Json<Value>>) -> Result<Response, Failure> {
    let body = body.map(|b| b.0).unwrap_or(Value::Null);
    let prep = api::db(s.clone(), move |db| {
        schema(db)?;
        let kind = body.get("type").and_then(Value::as_str).filter(|t| !t.is_empty());
        let config_in = body.get("connectionConfig").filter(|c| !matches!(c, Value::Null | Value::Bool(false)));
        let (Some(kind), Some(input)) = (kind, config_in) else {
            return Ok(Prep::Done(refuse(StatusCode::BAD_REQUEST, "type and connectionConfig required")));
        };
        if kind == "sqlite" {
            return Ok(Prep::Done(sqlite_test(&s, db, &body, config_in)));
        }
        let Some(engine) = Engine::from_type(kind) else {
            return Ok(Prep::Done(refuse(StatusCode::BAD_REQUEST, &format!("type must be one of {DB_TYPES}"))));
        };
        let key = key(&s)?;
        let mut saved_row: Option<Row> = None;
        if let Some(id) = body.get("connectionId").filter(|v| !v.is_null()) {
            let id = js_string(id);
            let Some(r) = find(db, &id)? else { return Ok(Prep::Done(refuse(StatusCode::NOT_FOUND, "Connection not found"))) };
            if r.kind != kind {
                return Ok(Prep::Done(field(StatusCode::BAD_REQUEST, "type", "A saved connection keeps its type")));
            }
            saved_row = Some(r);
        }
        let previous = saved_row.as_ref().map(|r| open(&key, r)).transpose()?;
        let mut cfg = match config::normalize(engine, input, previous.as_ref()) {
            Ok(c) => c,
            Err(e) => return Ok(Prep::Done(config_error(e))),
        };
        if let Some(prev) = &previous {
            cfg = config::drop_carried_secrets(prev, cfg, input).0;
        }
        if cfg.asks_for_login() {
            let Some(login) = body.get("login").filter(|l| is_login(l)) else {
                let (id, name) = saved_row.as_ref().map(|r| (Some(r.id), r.name.as_str())).unwrap_or((None, ""));
                return Ok(Prep::Done(login_required(login_prompt(id, name, kind, &cfg))));
            };
            cfg = match config::with_login(&cfg, login.get("user").and_then(Value::as_str), login.get("password").and_then(Value::as_str)) {
                Ok(c) => c,
                Err(e) => return Ok(Prep::Done(config_error(e))),
            };
        }
        if let Some(r) = driver_missing(db, kind, Some(&cfg)) {
            return Ok(Prep::Done(r));
        }
        Ok(Prep::Test(cfg))
    })
    .await?;
    Ok(match prep {
        Prep::Done(r) => r,
        Prep::Test(cfg) => out(StatusCode::OK, json!({"ok":true,"data":run_test(&cfg).await})),
    })
}

/// `POST /test` for a SQLite file: the path is the whole configuration, and the probe judges it.
fn sqlite_test(s: &Server, db: &Connection, body: &Value, input: Option<&Value>) -> Response {
    if let Some(id) = body.get("connectionId").filter(|v| !v.is_null()) {
        let id = js_string(id);
        let known = match db.query_row("SELECT 1 FROM saved_sqlite WHERE id=?1 OR name=?1", [&id], |_| Ok(())).optional() {
            Ok(k) => k.is_some(),
            Err(e) => return refuse(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
        };
        if !known {
            return match find(db, &id) {
                Ok(Some(_)) => field(StatusCode::BAD_REQUEST, "type", "A saved connection keeps its type"),
                _ => refuse(StatusCode::NOT_FOUND, "Connection not found"),
            };
        }
    }
    let Some(object) = input.and_then(Value::as_object) else {
        return field(StatusCode::BAD_REQUEST, "type", "connectionConfig must be an object");
    };
    if let Some(t) = object.get("type").filter(|t| !t.is_null()) {
        if t != "sqlite" {
            return field(StatusCode::BAD_REQUEST, "type", &format!("connectionConfig.type is \"{}\" but the connection is \"sqlite\"", js_string(t)));
        }
    }
    let Some(path) = object.get("path").and_then(Value::as_str).filter(|p| !p.trim().is_empty()) else {
        return field(StatusCode::BAD_REQUEST, "path", "Choose the database file");
    };
    let started = Instant::now();
    let result = match sqlite_target::probe(&s.home, &s.protected, path, true) {
        Ok(version) => json!({"ok":true,"version":version,"databases":[],"target":path,"elapsedMs":started.elapsed().as_millis() as u64}),
        Err(e) => {
            let mut lines: Vec<String> = Vec::new();
            if let Some(code) = e.code {
                lines.push(format!("Code: {code}"));
            }
            lines.push(format!("File: {path}"));
            lines.push(format!("Checked from the PPM host ({}).", hostname()));
            json!({"ok":false,"error":e.message,"details":lines.join("\n"),"elapsedMs":started.elapsed().as_millis() as u64})
        }
    };
    out(StatusCode::OK, json!({"ok":true,"data":result}))
}

pub(super) async fn login(s: Server, db_row: Row, body: Value, cfg_saved: Cfg) -> Response {
    if !is_login(&body) {
        return refuse(StatusCode::BAD_REQUEST, "user and password must be text");
    }
    if !cfg_saved.asks_for_login() {
        return refuse(StatusCode::BAD_REQUEST, "This connection saves its password: there is no login to give it");
    }
    let user = body.get("user").and_then(Value::as_str).map(|u| u.trim().to_string()).filter(|u| !u.is_empty());
    let password = body.get("password").and_then(Value::as_str).unwrap_or("").to_string();
    if cfg_saved.password_mode() == "askUser" && user.is_none() {
        return field(StatusCode::BAD_REQUEST, "user", "Enter the user name");
    }
    let with = match config::with_login(&cfg_saved, user.as_deref(), Some(&password)) {
        Ok(c) => c,
        Err(e) => return config_error(e),
    };
    let result = run_test(&with).await;
    if result["ok"] == json!(true) {
        held().insert(db_row.id, (user, password));
    }
    let _ = s;
    out(StatusCode::OK, json!({"ok":true,"data":result}))
}

pub(super) fn disconnect(row: &Row, body: &Value) -> Response {
    // The tree's Reconnect keeps a held login; Disconnect forgets it. There are no pools to close: every call opens its own session.
    if body.get("keepLogin") != Some(&Value::Bool(true)) {
        forget_login(row.id);
    }
    out(StatusCode::OK, json!({"ok":true,"data":{"disconnected":true}}))
}

pub(super) async fn saved_test(cfg: &Cfg, readonly: bool) -> Response {
    let result = tokio::time::timeout(std::time::Duration::from_secs(15), async {
        match driver::connect(cfg, readonly).await? {
            driver::Session::Pg(c) => c.simple_query("SELECT 1").await.map(|_| ()).map_err(|e| driver::pg_error(&e, "")),
            driver::Session::My(mut c) => {
                use mysql_async::prelude::Queryable;
                c.query_drop("SELECT 1").await.map_err(|e| driver::my_error(&e, ""))
            }
        }
    })
    .await;
    match result {
        Ok(Ok(())) => out(StatusCode::OK, json!({"ok":true,"data":{"ok":true}})),
        Ok(Err(e)) => out(StatusCode::OK, json!({"ok":true,"data":{"ok":false,"error":e.message}})),
        Err(_) => refuse(StatusCode::INTERNAL_SERVER_ERROR, "Connection timed out"),
    }
}

pub(super) fn cached_tables(db: &Connection, id: i64) -> Result<Value, Failure> {
    let mut st = db.prepare("SELECT table_name,schema_name,row_count FROM saved_server_tables WHERE connection_id=? ORDER BY schema_name,table_name")?;
    let rows = st
        .query_map([id], |r| Ok(json!({"name":r.get::<_,String>(0)?,"schema":r.get::<_,String>(1)?,"rowCount":r.get::<_,i64>(2)?})))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!(rows))
}

pub(super) async fn live_tables(s: &Server, id: i64, cfg: Cfg, readonly: bool) -> Response {
    let timeout = std::time::Duration::from_secs(15);
    let tables = match tokio::time::timeout(timeout, driver::list_tables(&cfg, readonly)).await {
        Ok(Ok(t)) => t,
        Ok(Err(e)) => return refuse(StatusCode::INTERNAL_SERVER_ERROR, &e.message),
        Err(_) => return refuse(StatusCode::INTERNAL_SERVER_ERROR, "Connection timed out"),
    };
    let list: Vec<Value> = tables
        .iter()
        .map(|t| json!({"name":t.name,"schema":if t.schema.is_empty() {"main"} else {&t.schema},"rowCount":t.row_count}))
        .collect();
    let rows: Vec<(String, String, i64)> = tables.into_iter().map(|t| (t.name, if t.schema.is_empty() { "main".into() } else { t.schema }, t.row_count)).collect();
    let stored = store_tables(s, id, rows).await;
    match stored {
        Ok(()) => out(StatusCode::OK, json!({"ok":true,"data":list})),
        Err(Failure(status, m)) => refuse(status, &m),
    }
}

/// Replaces what the table cache holds for connection `id` (the sidebar and the table search read it).
pub(super) async fn store_tables(s: &Server, id: i64, rows: Vec<(String, String, i64)>) -> Result<(), Failure> {
    api::db(s.clone(), move |db| {
        let tx = db.transaction()?;
        tx.execute("DELETE FROM saved_server_tables WHERE connection_id=?", [id])?;
        for (name, schema, n) in rows {
            tx.execute(
                "INSERT INTO saved_server_tables(connection_id,schema_name,table_name,row_count) VALUES(?1,?2,?3,?4) ON CONFLICT(connection_id,schema_name,table_name) DO UPDATE SET row_count=excluded.row_count,cached_at=CURRENT_TIMESTAMP",
                params![id, schema, name, n],
            )?;
        }
        tx.commit()?;
        Ok(())
    })
    .await
}

pub(super) fn search(db: &Connection, q: &str) -> Result<Value, Failure> {
    if q.chars().count() < 2 {
        return Ok(json!([]));
    }
    let words: Vec<&str> = q.split_whitespace().collect();
    if words.is_empty() {
        return Ok(json!([]));
    }
    let escaped: Vec<String> = words.iter().map(|w| w.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")).collect();
    let like: Vec<String> = escaped.iter().map(|w| format!("%{w}%")).collect();
    let wheres = like.iter().map(|_| "tc.table_name LIKE ? ESCAPE '\\'").collect::<Vec<_>>().join(" AND ");
    let exact = words.join("_").to_lowercase();
    let prefix = format!("{}%", escaped[0]);
    let sql = format!(
        "SELECT tc.connection_id,c.name,c.type,c.color,tc.table_name,tc.schema_name FROM saved_server_tables tc JOIN (SELECT id,name,type,color FROM saved_servers UNION ALL SELECT id,name,'sqlite',color FROM saved_sqlite) c ON tc.connection_id=c.id \
         WHERE {wheres} ORDER BY (CASE WHEN LOWER(tc.table_name)=? THEN 0 WHEN LOWER(tc.table_name) LIKE ? ESCAPE '\\' THEN 1 ELSE 2 END),LENGTH(tc.table_name),tc.table_name,c.name LIMIT 50"
    );
    let mut args: Vec<String> = like;
    args.push(exact);
    args.push(prefix);
    let mut st = db.prepare(&sql)?;
    let rows = st
        .query_map(rusqlite::params_from_iter(args.iter()), |r| {
            Ok(json!({"connectionId":r.get::<_,i64>(0)?,"connectionName":r.get::<_,String>(1)?,"connectionType":r.get::<_,String>(2)?,"connectionColor":r.get::<_,Option<String>>(3)?,"tableName":r.get::<_,String>(4)?,"schemaName":r.get::<_,String>(5)?}))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!(rows))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ok<T>(r: Result<T, Failure>) -> T {
        match r {
            Ok(v) => v,
            Err(Failure(_, m)) => panic!("{m}"),
        }
    }
    fn fresh() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        ok(schema(&db));
        db
    }
    fn file_row(db: &Connection, name: &str) -> i64 {
        db.execute("INSERT INTO saved_sqlite(name,path,readonly,ai_access,sort_order) VALUES(?1,'/x',1,1,0)", [name]).unwrap();
        db.last_insert_rowid()
    }
    fn server_row(db: &Connection, name: &str) -> i64 {
        let id = ok(next_id(db));
        db.execute("INSERT INTO saved_servers(id,type,name,config,sort_order) VALUES(?1,'postgres',?2,'x',0)", params![id, name]).unwrap();
        id
    }
    #[test]
    fn file_and_server_rows_share_one_id_sequence_and_never_reuse_an_id() {
        let db = fresh();
        assert_eq!((file_row(&db, "a"), file_row(&db, "b")), (1, 2));
        let s = server_row(&db, "s");
        assert_eq!(s, 3);
        // The file table's own counter was moved past the server row's id.
        assert_eq!(file_row(&db, "c"), 4);
        db.execute("DELETE FROM saved_servers WHERE id=3", []).unwrap();
        db.execute("DELETE FROM saved_sqlite WHERE id=4", []).unwrap();
        assert_eq!(server_row(&db, "t"), 5);
        assert_eq!(file_row(&db, "d"), 6);
    }
    #[test]
    fn the_file_table_keeps_its_schema() {
        let db = fresh();
        let sql: String = db.query_row("SELECT sql FROM sqlite_schema WHERE name='saved_sqlite'", [], |r| r.get(0)).unwrap();
        assert!(sql.contains("id INTEGER PRIMARY KEY AUTOINCREMENT") && sql.contains("path TEXT NOT NULL"));
        assert!(!ok(name_taken(&db, "nobody", -1)));
    }
    #[test]
    fn a_name_is_unique_across_both_tables() {
        let db = fresh();
        file_row(&db, "one");
        server_row(&db, "two");
        assert!(ok(name_taken(&db, "one", -1)) && ok(name_taken(&db, "two", -1)));
        assert!(!ok(name_taken(&db, "two", 2)));
    }

    #[test]
    fn a_saved_config_is_sealed_at_rest_and_opens_back_to_the_same_text() {
        let db = fresh();
        let key = [9u8; 32];
        let cfg = ok(Ok(config::normalize(Engine::Postgres, &json!({"connectionString":"postgres://app:hunter2@h/d"}), None).unwrap()));
        let id = ok(insert(&db, "postgres", "n", &ok(seal(&key,&cfg)), None, None, None, None));
        let stored: String = db.query_row("SELECT config FROM saved_servers WHERE id=?", [id], |r| r.get(0)).unwrap();
        assert!(stored.starts_with("ppmrs1:") && !stored.contains("hunter2") && !stored.contains("postgres://"));
        let row = ok(by_id(&db, id));
        assert_eq!(ok(open(&key, &row)).json(), cfg.json());
        assert!(open(&[1u8; 32], &row).is_err());
        let listed = json_of(&key, &row);
        assert!(!listed.to_string().contains("hunter2"));
    }
}
