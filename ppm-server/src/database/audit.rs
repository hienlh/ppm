use super::*;
use axum::{
    http::{HeaderMap, HeaderValue},
    response::Response,
};
use rusqlite::params;
use std::{fs, os::unix::fs::MetadataExt, time::Duration};

pub(super) struct Entry<'a> {
    pub sql: &'a str,
    pub source: &'a str,
    pub operation: &'a str,
    pub params: Option<Value>,
    pub status: &'a str,
    pub error: Option<&'a str>,
    pub count: Option<u64>,
    pub duration: u128,
    pub result: Option<&'a Value>,
}
fn open(home: &Path) -> Result<Connection, Failure> {
    for suffix in ["", "-shm", "-wal", "-journal"] {
        match fs::symlink_metadata(home.join(format!("query-audit.db{suffix}"))) {
            Ok(m) if !m.is_file() || m.nlink() != 1 => {
                return Err(bad("Unsafe audit database path"))
            }
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(bad(e.to_string())),
            _ => {}
        }
    }
    let db = Connection::open_with_flags(
        home.join("query-audit.db"),
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.busy_timeout(Duration::from_secs(2))?;
    db.execute_batch("PRAGMA auto_vacuum=INCREMENTAL; PRAGMA journal_mode=WAL;
        CREATE TABLE IF NOT EXISTS query_log(id INTEGER PRIMARY KEY AUTOINCREMENT,connection_id INTEGER,connection_name TEXT,db_type TEXT,source TEXT NOT NULL,actor TEXT NOT NULL,operation TEXT NOT NULL,sql TEXT NOT NULL,params_json TEXT,status TEXT NOT NULL,error TEXT,row_count INTEGER,duration_ms INTEGER,bytes INTEGER,result_head TEXT,result_tail TEXT,result_truncated INTEGER DEFAULT 0,caller_ip TEXT,caller_ua TEXT,created_at TEXT DEFAULT(datetime('now')));
        CREATE INDEX IF NOT EXISTS idx_query_log_conn ON query_log(connection_id,created_at);
        CREATE INDEX IF NOT EXISTS idx_query_log_created ON query_log(created_at);")?;
    Ok(db)
}
pub(super) fn operation(sql: &str) -> &'static str {
    match sql
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "select" | "with" | "show" | "explain" | "pragma" => "select",
        "update" => "update",
        "insert" => "insert",
        "delete" => "delete",
        _ => "other",
    }
}
fn cap(text: &str, size: usize) -> String {
    String::from_utf8_lossy(&text.as_bytes()[..text.len().min(size)]).into_owned()
}
fn sample(result: Option<&Value>) -> (Option<String>, Option<String>, bool) {
    let Some(rows) = result
        .and_then(|v| v["rows"].as_array())
        .filter(|r| !r.is_empty())
    else {
        return (None, None, false);
    };
    let columns = result.unwrap()["columns"].as_array().unwrap();
    let many = rows.len() > 10;
    let encode = |rows: &[Value]| {
        let records = rows
            .iter()
            .map(|row| {
                Value::Object(
                    columns
                        .iter()
                        .enumerate()
                        .map(|(i, col)| {
                            (
                                col["name"].as_str().unwrap_or("").to_owned(),
                                row[i].clone(),
                            )
                        })
                        .collect(),
                )
            })
            .collect::<Vec<_>>();
        serde_json::to_string(&records).unwrap_or_default()
    };
    let head = encode(if many { &rows[..5] } else { rows });
    let tail = many.then(|| encode(&rows[rows.len() - 5..]));
    let budget = if many { 8192 } else { 16384 };
    (
        Some(cap(&head, budget)),
        tail.as_deref().map(|s| cap(s, budget)),
        many || head.len() > budget,
    )
}
pub(super) fn record(
    home: &Path,
    path: &str,
    headers: &HeaderMap,
    e: Entry,
    response: &mut Response,
) {
    let write = || -> Result<(), Failure> {
        let db = open(home)?;
        let header = |k: &str| headers.get(k).and_then(|v| v.to_str().ok());
        let actor = if header("x-ppm-client") == Some("web") {
            "human"
        } else {
            "agent"
        };
        let (head, tail, truncated) = sample(e.result);
        let bytes = head.as_ref().map_or(0, String::len) + tail.as_ref().map_or(0, String::len);
        db.execute("INSERT INTO query_log(connection_name,db_type,source,actor,operation,sql,params_json,status,error,row_count,duration_ms,bytes,result_head,result_tail,result_truncated,caller_ip,caller_ua) VALUES(?,'sqlite',?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",params![path,e.source,actor,e.operation,cap(e.sql,16384),e.params.map(|v|cap(&v.to_string(),16384)),e.status,e.error,e.count.map(|n|n as i64),e.duration as i64,bytes as i64,head,tail,truncated,header("x-forwarded-for").and_then(|v|v.split(',').next()).map(str::trim),header("user-agent")])?;
        Ok(())
    };
    if let Err(e) = write() {
        let msg: String =
            e.1.chars()
                .filter(|c| c.is_ascii_graphic() || *c == ' ')
                .take(200)
                .collect();
        if let Ok(value) = HeaderValue::from_str(&msg) {
            response.headers_mut().insert("x-ppm-audit-error", value);
        }
    }
}

pub(super) async fn history(State(s): State<Server>, Query(q): Query<Params>) -> Reply {
    let home = s.home.clone();
    with_connection(s,q,OpenFlags::SQLITE_OPEN_READ_ONLY,move|conn,q|{
        history_page(&home, q, None, conn.path())
    }).await
}

pub(super) async fn saved_history(
    State(s): State<Server>,
    axum::extract::Path(id): axum::extract::Path<String>,
    Query(q): Query<Params>,
) -> Reply {
    let home = s.home.clone();
    api::db(s, move |db| {
        servers::schema(db)?;
        let connection_id = match servers::find(db, &id)? {
            Some(server) => Some(server.id),
            None => saved::one(db, &id)?["id"].as_i64(),
        };
        history_page(&home, &q, connection_id, None)
    }).await
}

fn history_page(home: &Path, q: &Params, id: Option<i64>, path: Option<&str>) -> Reply {
        let db=open(home)?;
        let find=q.get("search").map(|s|s.trim()).unwrap_or("");
        let offset=q.get("offset").and_then(|s|s.parse::<i64>().ok()).unwrap_or(0).max(0);
        let mut stmt=db.prepare("SELECT id,sql,status,error,row_count,duration_ms,replace(created_at,' ','T')||'Z',actor FROM query_log WHERE connection_id IS ? AND (? IS NULL OR connection_name=?) AND source IN ('editor','ai') AND sql LIKE ? ORDER BY created_at DESC,id DESC LIMIT 50 OFFSET ?")?;
        let items=stmt.query_map(params![id,path,path,format!("%{find}%"),offset],|r|Ok(json!({"id":r.get::<_,i64>(0)?,"sql":r.get::<_,String>(1)?,"status":r.get::<_,String>(2)?,"error":r.get::<_,Option<String>>(3)?,"rowCount":r.get::<_,Option<i64>>(4)?,"durationMs":r.get::<_,Option<i64>>(5)?,"ranAt":r.get::<_,String>(6)?,"byAgent":r.get::<_,String>(7)?=="agent"})))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(api::ok(json!({"items":items,"retentionDays":30,"maxSizeMb":500})))
}

pub(super) fn record_saved(home:&Path,id:i64,name:&str,e:Entry)->Result<(),Failure>{
    let (head,tail,truncated)=sample(e.result);
    let bytes=head.as_ref().map_or(0,String::len)+tail.as_ref().map_or(0,String::len);
    open(home)?.execute("INSERT INTO query_log(connection_id,connection_name,db_type,source,actor,operation,sql,params_json,status,error,row_count,duration_ms,bytes,result_head,result_tail,result_truncated,caller_ua) VALUES(?,?,'sqlite',?,'agent',?,?,?,?,?,?,?,?,?,?,?,'ppm-db-tools')",
        params![id,name,e.source,e.operation,cap(e.sql,16384),e.params.map(|v|cap(&v.to_string(),16384)),e.status,e.error,e.count.map(|n|n as i64),e.duration as i64,bytes as i64,head,tail,truncated])?;
    Ok(())
}
