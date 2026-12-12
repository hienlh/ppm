//! `ppm db history <name>` (ppm-rs's own, docs/deviations.md): the statements PPM recorded for one saved connection in
//! `query-audit.db` (the editor's, the AI chat's, the CLI's), newest first. Read-only: the file is opened read-only with
//! `busy_timeout` set first, since the running server writes it, and never created. SQL and errors have their secrets
//! masked as `ppm logs` masks its lines. A connection the user made unavailable to the AI chat is not shown in one.

use super::data::{find, hidden_from_ai, hidden_from_ai_message, load_or_fail};
use crate::cli::{
    client::CliClient,
    slice_c::project_ctx::{fail, C_DIM, C_GREEN, C_RED, C_RESET},
    slice_d::cmdr::Matches,
};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use std::{path::Path, time::Duration};

const MAX_LIMIT: i64 = 500;
/// What is read of a statement or an error, in characters: SQLite cuts it.
const TEXT_HEAD: i64 = 4000;
const LINE_SQL: usize = 200;

pub(super) fn history(client: &mut CliClient, m: &Matches) {
    let raw = m.value("--limit").unwrap_or("20");
    let n = crate::cli::slice_c::schedule::js_num(raw);
    if !(n.fract() == 0.0 && (1.0..=MAX_LIMIT as f64).contains(&n)) {
        fail(&format!("--limit takes a whole number from 1 to {MAX_LIMIT} (got \"{raw}\")"));
    }
    let list = load_or_fail(client);
    let conn = find(&list, m.arg(0).unwrap_or_default());
    if hidden_from_ai(conn) {
        fail(&hidden_from_ai_message(conn));
    }
    let rows = read_history(&client.context().home.join("query-audit.db"), conn.id, n as i64, m.value("--search")).unwrap_or_else(|e| fail(&format!("Could not read the query audit log: {e}")));
    if m.flag("--json") {
        println!("{}", serde_json::to_string_pretty(&Value::Array(rows)).unwrap_or_default());
    } else {
        print!("{}", history_text(&conn.name, &rows));
    }
}

/// The newest `limit` statements of connection `id` (optionally holding `search`, any case), secrets masked. A missing file
/// is no statements; a link in its place is refused, as the server refuses it.
pub(super) fn read_history(path: &Path, id: i64, limit: i64, search: Option<&str>) -> Result<Vec<Value>, String> {
    // Its folder by its real path, as the server writes it: NOFOLLOW refuses a path through any linked folder.
    let path = &crate::storage::with_resolved_parent(path);
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.to_string()),
        Ok(meta) if !meta.file_type().is_file() => return Err("Unsafe audit database path".into()),
        Ok(_) => {}
    }
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW)
        .map_err(|e| e.to_string())?;
    db.busy_timeout(Duration::from_secs(2)).map_err(|e| e.to_string())?;
    db.execute_batch("PRAGMA query_only=ON;").map_err(|e| e.to_string())?;
    let has_log: bool = db
        .query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='query_log')", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    if !has_log {
        return Ok(Vec::new());
    }
    let pattern = search.map(|s| format!("%{}%", s.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")));
    let mut st = db
        .prepare(
            "SELECT id, replace(created_at, ' ', 'T') || 'Z', source, actor, operation, status, substr(error, 1, ?3), row_count, duration_ms,
                    substr(sql, 1, ?3), length(sql)
             FROM query_log WHERE connection_id = ?1 AND (?4 IS NULL OR sql LIKE ?4 ESCAPE '\\')
             ORDER BY created_at DESC, id DESC LIMIT ?2",
        )
        .map_err(|e| e.to_string())?;
    let redact = crate::logs::redact::redact_secrets_only;
    let rows = st
        .query_map(rusqlite::params![id, limit, TEXT_HEAD, pattern], |r| {
            Ok(json!({
                "id": r.get::<_, i64>(0)?,
                "ranAt": r.get::<_, String>(1)?,
                "source": r.get::<_, String>(2)?,
                "actor": r.get::<_, String>(3)?,
                "operation": r.get::<_, String>(4)?,
                "status": r.get::<_, String>(5)?,
                "error": r.get::<_, Option<String>>(6)?.map(|e| redact(&e)),
                "rowCount": r.get::<_, Option<i64>>(7)?,
                "durationMs": r.get::<_, Option<i64>>(8)?,
                "sql": redact(&r.get::<_, String>(9)?),
                "sqlChars": r.get::<_, i64>(10)?,
            }))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows)
}

pub(super) fn history_text(name: &str, rows: &[Value]) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    if rows.is_empty() {
        let _ = writeln!(out, "{C_DIM}No statements recorded for {name}.{C_RESET}");
        return out;
    }
    for r in rows {
        let ok = r["status"] == "ok";
        let status = if ok { format!("{C_GREEN}{}{C_RESET}", r["status"].as_str().unwrap_or("")) } else { format!("{C_RED}{}{C_RESET}", r["status"].as_str().unwrap_or("")) };
        let rows_n = r["rowCount"].as_i64().map(|n| format!(" {n} rows")).unwrap_or_default();
        let ms = r["durationMs"].as_i64().map(|n| format!(" {n} ms")).unwrap_or_default();
        let sql: String = r["sql"].as_str().unwrap_or("").split_whitespace().collect::<Vec<_>>().join(" ");
        let cut = sql.chars().count() > LINE_SQL || r["sqlChars"].as_i64().unwrap_or(0) > TEXT_HEAD;
        let mut sql: String = sql.chars().take(LINE_SQL).collect();
        if cut {
            sql.push('…');
        }
        let by = format!("{}/{}", r["source"].as_str().unwrap_or(""), r["actor"].as_str().unwrap_or(""));
        let _ = writeln!(out, "{C_DIM}{} #{} {by}{C_RESET} {status}{rows_n}{ms}  {sql}", r["ranAt"].as_str().unwrap_or(""), r["id"]);
        if let Some(e) = r["error"].as_str().filter(|e| !e.is_empty()) {
            let _ = writeln!(out, "  {C_RED}error: {}{C_RESET}", e.split_whitespace().collect::<Vec<_>>().join(" "));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strip_ansi(s: &str) -> String {
        regex::Regex::new("\x1b\\[[0-9;]*m").unwrap().replace_all(s, "").into_owned()
    }

    fn seeded() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let db = Connection::open(dir.path().join("query-audit.db")).unwrap();
        db.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE query_log(id INTEGER PRIMARY KEY AUTOINCREMENT,connection_id INTEGER,connection_name TEXT,db_type TEXT,source TEXT NOT NULL,actor TEXT NOT NULL,operation TEXT NOT NULL,sql TEXT NOT NULL,params_json TEXT,status TEXT NOT NULL,error TEXT,row_count INTEGER,duration_ms INTEGER,bytes INTEGER,result_head TEXT,result_tail TEXT,result_truncated INTEGER DEFAULT 0,caller_ip TEXT,caller_ua TEXT,created_at TEXT DEFAULT(datetime('now')));").unwrap();
        for (conn, source, actor, sql, status, error, at) in [
            (7, "editor", "user", "SELECT * FROM users", "ok", None, "2026-12-09 04:00:00"),
            (7, "ai", "agent", "UPDATE users SET password='hunter2' WHERE id=1", "error", Some("permission denied for password=hunter2"), "2026-12-09 04:01:00"),
            (8, "editor", "user", "SELECT 1", "ok", None, "2026-12-09 04:02:00"),
            (7, "cli", "user", "SELECT count(*) FROM orders_2026", "ok", None, "2026-12-09 04:03:00"),
        ] {
            db.execute(
                "INSERT INTO query_log(connection_id,connection_name,db_type,source,actor,operation,sql,status,error,row_count,duration_ms,created_at) VALUES(?1,'main','postgres',?2,?3,'select',?4,?5,?6,3,12,?7)",
                rusqlite::params![conn, source, actor, sql, status, error, at],
            )
            .unwrap();
        }
        dir
    }

    #[test]
    fn a_connections_statements_newest_first_with_their_secrets_masked() {
        let dir = seeded();
        let path = dir.path().join("query-audit.db");
        let rows = read_history(&path, 7, 20, None).unwrap();
        assert_eq!(rows.iter().map(|r| r["source"].as_str().unwrap()).collect::<Vec<_>>(), ["cli", "ai", "editor"], "only connection 7, newest first");
        assert_eq!(rows[0]["ranAt"], "2026-12-09T04:03:00Z");
        assert_eq!(read_history(&path, 7, 1, None).unwrap().len(), 1);
        let text = strip_ansi(&history_text("main", &rows));
        assert!(!text.contains("hunter2"), "{text}");
        assert!(text.contains("2026-12-09T04:01:00Z #2 ai/agent error 3 rows 12 ms  UPDATE users SET password='[REDACTED]' WHERE id=1\n"), "{text}");
        assert!(text.contains("\n  error: permission denied for password=[REDACTED]\n"), "{text}");
        // --search is literal, any case; % and _ are letters there.
        assert_eq!(read_history(&path, 7, 20, Some("ORDERS_")).unwrap().len(), 1);
        assert!(read_history(&path, 7, 20, Some("orders%")).unwrap().is_empty());
    }

    /// A PPM folder reached through a link (`PPM_HOME` under macOS's `/tmp`, a linked volume) is read, while a link
    /// in the log's own place is still refused.
    #[cfg(unix)]
    #[test]
    fn the_log_is_read_through_a_linked_folder() {
        let seeded = seeded();
        let outer = tempfile::tempdir().unwrap();
        let link = outer.path().join("ppm-link");
        std::os::unix::fs::symlink(seeded.path(), &link).unwrap();
        assert_eq!(read_history(&link.join("query-audit.db"), 7, 20, None).unwrap().len(), 3);
    }

    #[test]
    fn a_missing_log_is_no_statements_and_is_not_created() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("query-audit.db");
        assert!(read_history(&path, 1, 20, None).unwrap().is_empty());
        assert!(!path.exists());
        assert_eq!(strip_ansi(&history_text("main", &[])), "No statements recorded for main.\n");
        #[cfg(unix)]
        {
            let seeded = seeded();
            std::os::unix::fs::symlink(seeded.path().join("query-audit.db"), &path).unwrap();
            assert_eq!(read_history(&path, 7, 20, None).unwrap_err(), "Unsafe audit database path");
        }
    }
}
