//! `db_list_connections` and `db_query` on the Assistant's MCP endpoint (`assistant-db-tools.ts`,
//! `assistant-write-tools.ts`, `dbWriteSummary` of `assistant-approval-summary.ts`, pin `b22b8718`).
//!
//! Reuses `database::assistant_proof` for SQL read-only proof and catalog reach checks,
//! `database::assistant_exec` for audited query execution and connection lookup, and
//! `approval_broker::request` (passing `connection_id` so `full_mode::hard_limit` enforces
//! `db_write_connections`).
use super::approval_broker::{self as broker, Ask, Verdict};
use super::card_summary::fact;
use super::db_write_old_rows::{old_rows_reachable, plan_old_rows, run_write_with_old_rows, OldRowsPlan, OldRowsRun};
use super::sql_write_target::is_update_or_delete;
use crate::{
    api,
    database::{
        assistant_exec::{self, QueryOutcome, RunQueryResult, SavedConnectionInfo},
        assistant_proof::{
            assistant_sql_safety,
            reach::{assistant_sql_reach_safety, CatalogReader},
            table::dialect_of,
            Safety,
        },
        mcp::catalog_reader,
        readonly::{is_read_only_query, READONLY_MESSAGE},
        sqlsplit::{split_sql_statements, Dialect, LexOptions},
    },
    Server,
};
use serde_json::{json, Map, Value};
use std::collections::HashSet;

pub(crate) const LIST: &str = "db_list_connections";
pub(crate) const QUERY: &str = "db_query";
pub(crate) const TOOLS: &[&str] = &[LIST, QUERY];

pub(crate) const MAX_QUERY_ROWS: usize = 200;
pub(crate) const MAX_CELL_CHARS: usize = 500;
const MAX_SQL_CHARS: usize = 100_000;
pub(crate) const UNASKED_READ_TIMEOUT_MS: u64 = 60_000;

/// `text` cut to `max` UTF-16 code units, matching TS `clip` (`assistant-tool-output.ts`).
pub(crate) fn clip(text: &str, max: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    if units.len() <= max {
        return text.to_owned();
    }
    let prefix = String::from_utf16_lossy(&units[..max]);
    format!("{prefix}… [{} more characters cut]", units.len() - max)
}

/// A cell as JSON can carry it, long values cut (`agentCell` of `assistant-db-tools.ts`).
pub(crate) fn agent_cell(value: &Value) -> Value {
    match value {
        Value::Null => Value::Null,
        Value::Bool(_) | Value::Number(_) => value.clone(),
        Value::String(s) => Value::String(clip(s, MAX_CELL_CHARS)),
        Value::Array(_) | Value::Object(_) => Value::String(clip(&value.to_string(), MAX_CELL_CHARS)),
    }
}

/// What `db_query` shows on its approval card (`dbWriteSummary` of `assistant-approval-summary.ts`).
pub(crate) fn db_write_summary(conn: &SavedConnectionInfo, dialect: Dialect, sql: &str) -> Value {
    let statement_count = split_sql_statements(sql, dialect, LexOptions::default()).len().max(1);
    let statements = if statement_count == 1 {
        "1 SQL statement".to_owned()
    } else {
        format!("{statement_count} SQL statements")
    };
    let headline = if conn.readonly {
        format!(
            "Run {statements} PPM cannot prove only read, on the read-only connection \"{}\"",
            conn.name
        )
    } else {
        format!("Run {statements} that may change data on \"{}\"", conn.name)
    };
    let mut facts = vec![fact("Connection", &format!("{} ({})", conn.name, conn.kind), None)];
    if let Some(folder) = conn.group_name.as_deref().filter(|f| !f.is_empty()) {
        facts.push(fact("Folder", folder, None));
    }
    facts.push(fact(
        "Writes",
        if conn.readonly {
            "Refused by the connection (it is read-only)"
        } else {
            "Allowed — this connection is writable"
        },
        (!conn.readonly).then_some("warning"),
    ));
    json!({
        "headline": headline,
        "facts": facts,
        "body": { "label": "SQL", "text": sql, "format": "sql" },
        "statementCount": statement_count,
    })
}

fn query_result_json(
    conn: &SavedConnectionInfo,
    outcome: QueryOutcome,
    extra: Option<(&str, Value, &str, Value)>,
) -> (Value, Option<&'static str>) {
    if outcome.change_type == "modify" && outcome.columns.is_empty() {
        let mut out = Map::new();
        out.insert("connection".into(), json!(conn.name));
        out.insert("rowsAffected".into(), json!(outcome.rows_affected));
        if let Some((k1, v1, k2, v2)) = extra {
            out.insert(k1.into(), v1);
            out.insert(k2.into(), v2);
        }
        out.insert("executionTimeMs".into(), json!(outcome.execution_time_ms));
        return (Value::Object(out), None);
    }

    let total_rows = outcome.rows.len();
    let rows: Vec<Value> = outcome
        .rows
        .iter()
        .take(MAX_QUERY_ROWS)
        .map(|r| Value::Array(r.iter().map(agent_cell).collect()))
        .collect();
    let cut = total_rows > MAX_QUERY_ROWS || outcome.truncated;

    let mut out = Map::new();
    out.insert("connection".into(), json!(conn.name));
    out.insert("columns".into(), json!(outcome.columns));
    let shown_len = rows.len();
    out.insert("rows".into(), Value::Array(rows));
    out.insert("rowCount".into(), json!(total_rows));
    if outcome.change_type == "modify" {
        out.insert("rowsAffected".into(), json!(outcome.rows_affected));
    }
    if cut {
        out.insert(
            "truncated".into(),
            json!(format!(
                "Only the first {shown_len} rows are shown{}; add a LIMIT or narrow the query.",
                if outcome.truncated { " (the result was already cut short)" } else { "" }
            )),
        );
    }
    if let Some((k1, v1, k2, v2)) = extra {
        out.insert(k1.into(), v1);
        out.insert(k2.into(), v2);
    }
    out.insert("executionTimeMs".into(), json!(outcome.execution_time_ms));
    (Value::Object(out), Some("rows"))
}

fn query_failed(conn: &SavedConnectionInfo, err: &str) -> String {
    format!("The query failed on \"{}\": {}", conn.name, clip(err, 1_000))
}

/// Dispatches `db_list_connections` and `db_query`. Returns `Ok((json, list_key))` or `Err(error_text)`.
pub(crate) async fn call(
    s: &Server,
    session: &str,
    tool: &str,
    args: &Value,
) -> Result<(Value, Option<&'static str>), String> {
    match tool {
        LIST => db_list_connections(s).await,
        QUERY => db_query(s, session, args, None).await,
        _ => Err(format!("Unknown database tool: {tool}")),
    }
}

pub(crate) async fn db_list_connections(s: &Server) -> Result<(Value, Option<&'static str>), String> {
    let saved = api::db(s.clone(), |db| assistant_exec::list_connections_for_assistant(db))
        .await
        .map_err(|e| e.1)?;
    let mut connections = Vec::new();
    for c in &saved {
        if !c.ai_access {
            continue;
        }
        let mut item = Map::new();
        item.insert("id".into(), json!(c.id));
        item.insert("name".into(), json!(c.name));
        item.insert("type".into(), json!(c.kind));
        if let Some(folder) = c.group_name.as_deref().filter(|f| !f.is_empty()) {
            item.insert("folder".into(), json!(folder));
        }
        item.insert("readonly".into(), json!(c.readonly));
        connections.push(Value::Object(item));
    }
    let hidden = saved.len() - connections.len();
    let mut out = Map::new();
    out.insert("connections".into(), Value::Array(connections));
    if hidden > 0 {
        out.insert(
            "note".into(),
            json!(format!(
                "{hidden} more saved connection{} not available to the AI.",
                if hidden == 1 { " is" } else { "s are" }
            )),
        );
    }
    Ok((Value::Object(out), Some("connections")))
}

pub(crate) async fn db_query(
    s: &Server,
    session: &str,
    args: &Value,
    catalog_override: Option<CatalogReader>,
) -> Result<(Value, Option<&'static str>), String> {
    let reference = args.get("connectionId").cloned().unwrap_or(Value::Null);
    let conn = api::db(s.clone(), move |db| Ok(assistant_exec::find_ai_connection_full(db, &reference)))
        .await
        .map_err(|e| e.1)??;

    let Some(sql) = args.get("sql").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) else {
        return Err("`sql` is required: the query to run.".into());
    };
    if sql.encode_utf16().count() > MAX_SQL_CHARS {
        return Err(format!("`sql` is longer than {MAX_SQL_CHARS} characters."));
    }

    let dialect = dialect_of(&conn.kind).0;
    let mut called = HashSet::new();
    let text_safety = assistant_sql_safety(sql, dialect, Some(&mut called));
    let reader = catalog_override
        .clone()
        .unwrap_or_else(|| catalog_reader(s.clone(), conn.id, conn.name.clone(), None));
    let safety = match text_safety {
        Safety::Proven => assistant_sql_reach_safety(sql, dialect, &called, &reader).await,
        unproven => unproven,
    };
    let ua = format!("PPM Assistant (session {session})");

    if let Safety::Unproven(why) = safety {
        return run_approved_query(s, session, &conn, sql, &why, &ua, &reader).await;
    }

    match assistant_exec::run_connection_query(s, &conn, sql, &ua, true, Some(UNASKED_READ_TIMEOUT_MS)).await {
        RunQueryResult::Ok(outcome) => Ok(query_result_json(&conn, outcome, None)),
        RunQueryResult::Blocked(msg) => Err(format!("Not run: {msg}")),
        RunQueryResult::Failed(err) => Err(query_failed(&conn, &err)),
    }
}

async fn run_approved_query(
    s: &Server,
    session: &str,
    conn: &SavedConnectionInfo,
    sql: &str,
    why: &str,
    ua: &str,
    reader: &CatalogReader,
) -> Result<(Value, Option<&'static str>), String> {
    let dialect = dialect_of(&conn.kind).0;
    if conn.readonly && !is_read_only_query(sql, dialect) {
        let message = format!(
            "Not run: \"{}\" is a read-only connection and this statement may change data ({why}). \
             PPM never writes through a read-only connection; the user can change that setting in PPM themselves.",
            conn.name
        );
        assistant_exec::audit_blocked(&s.home, conn, sql, ua, &message);
        return Err(message);
    }

    let ask = Ask {
        tool: QUERY,
        input: json!({ "connection": conn.name, "sql": sql }),
        summary: db_write_summary(conn, dialect, sql),
        connection_id: Some(conn.id),
        touches_private: false,
        always_ask: None,
    };
    let verdict = broker::request(s, super::ASSISTANT_PROJECT, session, ask).await;
    if !matches!(verdict, Verdict::Approved { .. }) {
        let message = format!(
            "Not run: this query may change data or the server's state ({why}), and the user's approval was not given — {}",
            verdict.reason()
        );
        assistant_exec::audit_blocked(&s.home, conn, sql, ua, &message);
        return Err(message);
    }

    // Re-check connection state after waiting for approval.
    let conn_id = conn.id;
    let now_row = api::db(s.clone(), move |db| assistant_exec::find_connection_by_id(db, conn_id))
        .await
        .map_err(|e| e.1)?;
    let Some(now) = now_row.as_ref().filter(|c| c.ai_access).cloned() else {
        let message = format!("Not run: \"{}\" is no longer available to the AI.", conn.name);
        assistant_exec::audit_blocked(&s.home, now_row.as_ref().unwrap_or(conn), sql, ua, &message);
        return Err(message);
    };
    let now_dialect = dialect_of(&now.kind).0;
    if now.readonly && !is_read_only_query(sql, now_dialect) {
        assistant_exec::audit_blocked(&s.home, &now, sql, ua, READONLY_MESSAGE);
        return Err(format!("Not run: \"{}\" was made read-only while the approval waited.", now.name));
    }

    let mut not_captured: Option<String> = None;
    if !now.readonly && is_update_or_delete(sql, now_dialect) {
        match write_with_old_rows(s, &now, sql, ua, reader).await {
            OldRowsRun::Done(result) => return Ok((result, Some("oldRows"))),
            OldRowsRun::Failed(err) => return Err(query_failed(&now, &err)),
            OldRowsRun::NotRead(reason) => not_captured = Some(reason),
        }
    }

    match assistant_exec::run_connection_query(s, &now, sql, ua, now.readonly, None).await {
        RunQueryResult::Ok(outcome) => {
            let extra = not_captured.map(|reason| {
                ("oldRows", Value::Null, "oldRowsNote", json!(format!("Old values were not captured: {reason}.")))
            });
            Ok(query_result_json(&now, outcome, extra))
        }
        RunQueryResult::Blocked(msg) => Err(format!("Not run: {msg}")),
        RunQueryResult::Failed(err) => Err(query_failed(&now, &err)),
    }
}

async fn write_with_old_rows(
    s: &Server,
    conn: &SavedConnectionInfo,
    sql: &str,
    ua: &str,
    reader: &CatalogReader,
) -> OldRowsRun {
    let dialect = dialect_of(&conn.kind).0;
    let (select_sql, called) = match plan_old_rows(sql, dialect) {
        OldRowsPlan::Ok { select_sql, called } => (select_sql, called),
        OldRowsPlan::Err(reason) => return OldRowsRun::NotRead(reason),
    };
    if let Err(reason) = old_rows_reachable(&select_sql, &called, dialect, reader).await {
        return OldRowsRun::NotRead(reason);
    }
    run_write_with_old_rows(s, conn, sql, &select_sql, ua).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::full_mode::{hard_limit, FullModeAction};

    #[test]
    fn clip_and_agent_cell_handle_utf16_and_objects() {
        assert_eq!(clip("abc", 3), "abc");
        assert_eq!(clip("abcdef", 3), "abc… [3 more characters cut]");
        assert_eq!(agent_cell(&Value::Null), Value::Null);
        assert_eq!(agent_cell(&json!(42)), json!(42));
        assert_eq!(agent_cell(&json!(true)), json!(true));
        let long = "a".repeat(MAX_CELL_CHARS + 5);
        assert_eq!(
            agent_cell(&json!(long)),
            json!(format!("{}… [5 more characters cut]", "a".repeat(MAX_CELL_CHARS)))
        );
        assert_eq!(agent_cell(&json!({"$binary": "AA==", "size": 1})), json!(r#"{"$binary":"AA==","size":1}"#));
    }

    #[test]
    fn db_write_summary_matches_readonly_and_writable_connections() {
        let ro = SavedConnectionInfo {
            id: 1,
            name: "prod".into(),
            kind: "postgres".into(),
            group_name: Some("Prod".into()),
            readonly: true,
            ai_access: true,
            path: None,
            sort_order: 0,
        };
        let s_ro = db_write_summary(&ro, Dialect::Postgres, "SELECT custom_fn()");
        assert_eq!(
            s_ro["headline"],
            r#"Run 1 SQL statement PPM cannot prove only read, on the read-only connection "prod""#
        );
        assert_eq!(s_ro["statementCount"], 1);
        assert_eq!(s_ro["facts"][0], json!({"label": "Connection", "value": "prod (postgres)"}));
        assert_eq!(s_ro["facts"][1], json!({"label": "Folder", "value": "Prod"}));
        assert_eq!(s_ro["facts"][2], json!({"label": "Writes", "value": "Refused by the connection (it is read-only)"}));

        let rw = SavedConnectionInfo { readonly: false, group_name: None, ..ro };
        let s_rw = db_write_summary(&rw, Dialect::Postgres, "UPDATE t SET a=1; DELETE FROM t");
        assert_eq!(s_rw["headline"], r#"Run 2 SQL statements that may change data on "prod""#);
        assert_eq!(s_rw["statementCount"], 2);
        assert_eq!(
            s_rw["facts"][1],
            json!({"label": "Writes", "value": "Allowed — this connection is writable", "tone": "warning"})
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn db_list_and_query_enforce_ai_access_readonly_and_full_mode_hard_limits() {
        let dir = tempfile::tempdir().unwrap();
        let ppm_home = dir.path().join("ppm");
        let work = dir.path().join("work");
        std::fs::create_dir_all(&ppm_home).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        let db_file = work.join("shop.db");
        {
            let conn = rusqlite::Connection::open(&db_file).unwrap();
            conn.execute_batch(
                "CREATE TABLE items(id INTEGER PRIMARY KEY, name TEXT, price INTEGER);
                 INSERT INTO items VALUES (1,'apple',10),(2,'banana',20);",
            )
            .unwrap();
        }
        let s = crate::test_server(&ppm_home);
        let db_path_str = db_file.to_string_lossy().into_owned();

        let (ro_id, rw_id, hid_id) = api::db(s.clone(), move |db| {
            db.execute_batch(
                "CREATE TABLE IF NOT EXISTS saved_sqlite(id INTEGER PRIMARY KEY AUTOINCREMENT,name TEXT NOT NULL UNIQUE,path TEXT NOT NULL,group_name TEXT,color TEXT,readonly INTEGER NOT NULL,ai_access INTEGER NOT NULL,sort_order INTEGER NOT NULL,created_at TEXT DEFAULT CURRENT_TIMESTAMP,updated_at TEXT DEFAULT CURRENT_TIMESTAMP)",
            )?;
            db.execute(
                "INSERT INTO saved_sqlite(name,path,group_name,readonly,ai_access,sort_order) VALUES('shop-ro',?1,'Prod',1,1,0)",
                [&db_path_str],
            )?;
            let ro = db.last_insert_rowid();
            db.execute(
                "INSERT INTO saved_sqlite(name,path,group_name,readonly,ai_access,sort_order) VALUES('shop-rw',?1,'Dev',0,1,1)",
                [&db_path_str],
            )?;
            let rw = db.last_insert_rowid();
            db.execute(
                "INSERT INTO saved_sqlite(name,path,group_name,readonly,ai_access,sort_order) VALUES('hidden',?1,NULL,0,0,2)",
                [&db_path_str],
            )?;
            let hid = db.last_insert_rowid();
            Ok((ro, rw, hid))
        })
        .await
        .unwrap();

        // 1. db_list_connections hides ai_access=0 and leaks no file path.
        let (listed, key) = db_list_connections(&s).await.unwrap();
        assert_eq!(key, Some("connections"));
        assert_eq!(listed["connections"].as_array().unwrap().len(), 2);
        assert_eq!(listed["note"], "1 more saved connection is not available to the AI.");
        assert!(!listed.to_string().contains("shop.db"));

        // 2. Proven SELECT runs unasked and writes an agent audit entry.
        let (res, rkey) = call(&s, "sess-1", QUERY, &json!({"connectionId": ro_id, "sql": "SELECT id, name FROM items ORDER BY id"})).await.unwrap();
        assert_eq!(rkey, Some("rows"));
        assert_eq!(res["connection"], "shop-ro");
        assert_eq!(res["columns"], json!(["id", "name"]));
        assert_eq!(res["rows"], json!([[1, "apple"], [2, "banana"]]));
        assert_eq!(res["rowCount"], 2);

        // 3. ai_access=0 refused.
        let hid_err = call(&s, "sess-1", QUERY, &json!({"connectionId": hid_id, "sql": "SELECT 1"})).await.unwrap_err();
        assert!(hid_err.contains("is not available to the AI"));

        // 4. Write on readonly connection refused before asking (even with no WS socket).
        let ro_err = call(&s, "sess-1", QUERY, &json!({"connectionId": ro_id, "sql": "UPDATE items SET price = 99 WHERE id = 1"})).await.unwrap_err();
        assert!(ro_err.contains("is a read-only connection"));

        // 5. Full mode hard limit: unlisted connection STILL asks (and fails unavailable without a socket);
        //    listed connection auto-approves, runs UPDATE with oldRows capture, and mutates DB.
        let writable_empty = HashSet::new();
        assert!(hard_limit(
            &FullModeAction {
                tool: QUERY,
                input: &json!({"connection": "shop-rw", "sql": "UPDATE items SET price=15 WHERE id=1"}),
                connection_id: Some(rw_id),
                touches_private: false,
                always_ask: None,
            },
            &writable_empty,
        )
        .is_some());
        let writable_with_rw = HashSet::from([rw_id]);
        assert_eq!(
            hard_limit(
                &FullModeAction {
                    tool: QUERY,
                    input: &json!({"connection": "shop-rw", "sql": "UPDATE items SET price=15 WHERE id=1"}),
                    connection_id: Some(rw_id),
                    touches_private: false,
                    always_ask: None,
                },
                &writable_with_rw,
            ),
            None
        );

        // Drive db_query in Full mode through approval_broker:
        //  - unlisted connection MUST still offer an approval card (hard limit);
        //  - listed connection in db_write_connections auto-approves, captures oldRows, and mutates DB.
        let sess_full = "sess-full-1";
        s.chats.set_test_origin(
            super::super::ASSISTANT_PROJECT,
            sess_full,
            Some(crate::assistant::full_mode::TurnOrigin::Ws),
        );
        api::db(s.clone(), move |db| {
            let val = json!({"permission_mode": "full", "db_write_connections": []}).to_string();
            db.execute("INSERT INTO settings(key,value) VALUES('assistant',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value", [val])?;
            Ok(())
        })
        .await
        .unwrap();
        let watcher = tokio::spawn({
            let s = s.clone();
            async move {
                for _ in 0..100 {
                    if s.assistant_approvals.pending_for(sess_full) == 1 {
                        return s.assistant_approvals.withdraw_session(sess_full, "card-shown");
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
                0
            }
        });
        let unlisted_err = call(&s, sess_full, QUERY, &json!({"connectionId": rw_id, "sql": "UPDATE items SET price = 15 WHERE id = 1"})).await.unwrap_err();
        assert_eq!(watcher.await.unwrap(), 1, "unlisted Full-mode db_query write must offer an approval card");
        assert!(unlisted_err.contains("card-shown"), "got: {unlisted_err}");

        api::db(s.clone(), move |db| {
            let val = json!({"permission_mode": "full", "db_write_connections": [rw_id]}).to_string();
            db.execute("INSERT INTO settings(key,value) VALUES('assistant',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value", [val])?;
            Ok(())
        })
        .await
        .unwrap();
        let (upd, ukey) = call(&s, sess_full, QUERY, &json!({"connectionId": rw_id, "sql": "UPDATE items SET price = 15 WHERE id = 1"})).await.unwrap();
        assert_eq!(ukey, Some("oldRows"));
        assert_eq!(upd["rowsAffected"], 1);
        assert_eq!(upd["oldRows"], json!([[1, "apple", 10]]));
        assert_eq!(upd["oldRowsCapped"], false);

        // Confirm DB actually changed and query-audit.db recorded agent entries.
        let price: i64 = rusqlite::Connection::open(&db_file)
            .unwrap()
            .query_row("SELECT price FROM items WHERE id=1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(price, 15);
        let audit_db = rusqlite::Connection::open(ppm_home.join("query-audit.db")).unwrap();
        let audited: i64 = audit_db.query_row("SELECT COUNT(*) FROM query_log WHERE actor='agent'", [], |r| r.get(0)).unwrap();
        assert!(audited >= 3, "expected >=3 audit rows, got {audited}");
    }
}
