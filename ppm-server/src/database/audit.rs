use super::*;
use axum::{
    http::{HeaderMap, HeaderValue},
    response::Response,
};
use rusqlite::params;
use std::time::Duration;

/// Who the entry is about: a saved connection (id, name, engine) or a database file (its path, "sqlite").
pub(super) struct Subject<'a> {
    pub id: Option<i64>,
    pub name: &'a str,
    pub db_type: &'a str,
}
impl<'a> Subject<'a> {
    pub(super) fn file(path: &'a str) -> Self {
        Self { id: None, name: path, db_type: "sqlite" }
    }
}

/// Who made a request, read once: a script is logged long after its request was answered.
#[derive(Clone)]
pub(super) struct Caller {
    pub(super) actor: &'static str,
    ip: Option<String>,
    ua: Option<String>,
}
impl Caller {
    pub(super) fn of(headers: &HeaderMap) -> Self {
        let header = |k: &str| headers.get(k).and_then(|v| v.to_str().ok());
        Self {
            actor: if header("x-ppm-client") == Some("web") { "human" } else { "agent" },
            ip: header("x-forwarded-for").and_then(|v| v.split(',').next()).map(|s| s.trim().to_string()),
            ua: header("user-agent").map(str::to_string),
        }
    }

    /// `ppm db`: no HTTP identity, so no address and no user agent.
    pub(super) fn cli() -> Self {
        Self { actor: "cli", ip: None, ua: None }
    }

    pub(super) fn agent(ua: impl Into<String>) -> Self {
        Self { actor: "agent", ip: None, ua: Some(ua.into()) }
    }
}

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
pub(super) fn open(home: &Path) -> Result<Connection, Failure> {
    // The PPM folder by its real path: NOFOLLOW below is for the files, and a folder reached through a link
    // (`PPM_HOME` under macOS's `/tmp`) left the audit silently empty.
    let path = crate::storage::with_resolved_parent(&home.join("query-audit.db"));
    for suffix in ["", "-shm", "-wal", "-journal"] {
        let mut name = path.clone().into_os_string();
        name.push(suffix);
        let candidate = std::path::PathBuf::from(name);
        match crate::storage::platform_win::file_stat_nofollow(&candidate) {
            Ok(st) if !st.is_file || st.is_reparse || st.nlink != 1 => {
                return Err(bad("Unsafe audit database path"))
            }
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(bad(e.to_string())),
            _ => {}
        }
    }
    let db = Connection::open_with_flags(
        &path,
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
/// The pinned `uniqueColumnKeys`: a repeated name becomes `name (2)`, skipping any that is a real column's.
pub(super) fn unique_column_keys(names: &[String]) -> Vec<String> {
    let taken: std::collections::HashSet<&str> = names.iter().map(String::as_str).collect();
    let mut used: std::collections::HashSet<String> = Default::default();
    names
        .iter()
        .map(|name| {
            if used.insert(name.clone()) {
                return name.clone();
            }
            let mut n = 2;
            while used.contains(&format!("{name} ({n})")) || taken.contains(format!("{name} ({n})").as_str()) {
                n += 1;
            }
            let key = format!("{name} ({n})");
            used.insert(key.clone());
            key
        })
        .collect()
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
    let names: Vec<String> = result.unwrap()["columns"].as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap_or("").to_owned()).collect();
    let keys = unique_column_keys(&names);
    let many = rows.len() > 10;
    // Written by hand: a record keeps its columns in the order the query named them, which a sorted map would not.
    let encode = |rows: &[Value]| {
        let records: Vec<String> = rows
            .iter()
            .map(|row| {
                let fields: Vec<String> = keys.iter().enumerate().map(|(i, key)| format!("{}:{}", Value::String(key.clone()), row[i])).collect();
                format!("{{{}}}", fields.join(","))
            })
            .collect();
        format!("[{}]", records.join(","))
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
/// Writes the entry; the caller decides how to surface a failure (an audit that breaks must not break the query).
pub(super) fn insert(home: &Path, subject: &Subject, caller: &Caller, e: &Entry) -> Result<(), Failure> {
    let db = open(home)?;
    let (head, tail, truncated) = sample(e.result);
    let bytes = head.as_ref().map_or(0, String::len) + tail.as_ref().map_or(0, String::len);
    let params_json = e.params.as_ref().map(|v| cap(&v.to_string(), 16384));
    db.execute("INSERT INTO query_log(connection_id,connection_name,db_type,source,actor,operation,sql,params_json,status,error,row_count,duration_ms,bytes,result_head,result_tail,result_truncated,caller_ip,caller_ua) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",params![subject.id,subject.name,subject.db_type,e.source,caller.actor,e.operation,cap(e.sql,16384),params_json,e.status,e.error,e.count.map(|n|n as i64),e.duration as i64,bytes as i64,head,tail,truncated,caller.ip,caller.ua])?;
    Ok(())
}

pub(super) fn audit_error_header(failure: &Failure) -> Option<HeaderValue> {
    let msg: String = failure.1.chars().filter(|c| c.is_ascii_graphic() || *c == ' ').take(200).collect();
    HeaderValue::from_str(&msg).ok()
}

pub(super) fn record(home: &Path, subject: &Subject, headers: &HeaderMap, e: Entry, response: &mut Response) {
    if let Err(failure) = insert(home, subject, &Caller::of(headers), &e) {
        if let Some(value) = audit_error_header(&failure) {
            response.headers_mut().insert("x-ppm-audit-error", value);
        }
    }
}

pub(super) async fn history(s: Server, t: super::sqlite_target::Target, q: Params) -> Reply {
    let home = s.home.clone();
    let limits = api::db(s.clone(), |db| audit_retention::limits(db)).await?;
    // A file is logged by the path SQLite reports for it; a saved connection by its id.
    let (id, path) = match &t.saved {
        Some((id, _)) => (Some(*id), None),
        None => {
            let name = super::sqlite_target::with_file(t, true, |conn, t| Ok(t.file_name(conn).to_owned())).await?;
            (None, Some(name))
        }
    };
    history_page(&home, &q, id, path.as_deref(), limits)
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
        history_page(&home, &q, connection_id, None, audit_retention::limits(db)?)
    }).await
}

fn history_page(home: &Path, q: &Params, id: Option<i64>, path: Option<&str>, limits: audit_retention::Limits) -> Reply {
        let db=open(home)?;
        let find=q.get("search").map(|s|s.trim()).unwrap_or("");
        let offset=q.get("offset").and_then(|s|s.parse::<i64>().ok()).unwrap_or(0).max(0);
        let mut stmt=db.prepare("SELECT id,sql,status,error,row_count,duration_ms,replace(created_at,' ','T')||'Z',actor FROM query_log WHERE connection_id IS ? AND (? IS NULL OR connection_name=?) AND source IN ('editor','ai') AND sql LIKE ? ORDER BY created_at DESC,id DESC LIMIT 50 OFFSET ?")?;
        let items=stmt.query_map(params![id,path,path,format!("%{find}%"),offset],|r|Ok(json!({"id":r.get::<_,i64>(0)?,"sql":r.get::<_,String>(1)?,"status":r.get::<_,String>(2)?,"error":r.get::<_,Option<String>>(3)?,"rowCount":r.get::<_,Option<i64>>(4)?,"durationMs":r.get::<_,Option<i64>>(5)?,"ranAt":r.get::<_,String>(6)?,"byAgent":r.get::<_,String>(7)?=="agent"})))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(api::ok(json!({"items":items,"retentionDays":limits.days,"maxSizeMb":limits.mb})))
}

pub(super) fn record_saved(home:&Path,id:i64,name:&str,e:Entry)->Result<(),Failure>{
    record_ai(home,id,name,"sqlite",e)
}

pub(super) fn record_ai(home:&Path,id:i64,name:&str,kind:&str,e:Entry)->Result<(),Failure>{
    let caller=Caller{actor:"agent",ip:None,ua:Some("ppm-db-tools".into())};
    insert(home,&Subject{id:Some(id),name,db_type:kind},&caller,&e)
}

#[cfg(all(test, unix))]
mod linked_folder_tests {
    use super::*;

    fn entry() -> Entry<'static> {
        Entry { sql: "SELECT 1", source: "ai", operation: "select", params: None, status: "ok", error: None, count: Some(1), duration: 3, result: None }
    }

    /// A PPM folder reached through a link (`PPM_HOME` under macOS's `/tmp`, a folder on a linked volume) is audited
    /// in its real place: the agent's statement lands in `query_log` instead of nowhere.
    #[test]
    fn a_ppm_folder_behind_a_link_is_audited() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        record_ai(&link, 9, "main", "sqlite", entry()).unwrap();
        let db = Connection::open(real.join("query-audit.db")).unwrap();
        let n: i64 = db.query_row("SELECT count(*) FROM query_log WHERE actor='agent' AND connection_id=9", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
    }

    /// The log itself being a link is still refused, wherever the folder is.
    #[test]
    fn an_audit_file_that_is_a_link_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("elsewhere.db"), b"").unwrap();
        std::os::unix::fs::symlink(dir.path().join("elsewhere.db"), dir.path().join("query-audit.db")).unwrap();
        let err = open(dir.path()).err().expect("a linked audit file must be refused");
        assert_eq!(err.1, "Unsafe audit database path");
    }
}
