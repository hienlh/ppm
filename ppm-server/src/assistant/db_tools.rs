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
        assistant_exec::{self, ApprovedTarget, QueryOutcome, RunQueryResult, SavedConnectionInfo, TargetCheckErr},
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

async fn resolve_target_or_refuse(
    s: &Server,
    approved: &SavedConnectionInfo,
    sql: &str,
    ua: &str,
) -> Result<ApprovedTarget, String> {
    match assistant_exec::resolve_approved_target(s, approved, sql).await {
        Ok(target) => Ok(target),
        Err(TargetCheckErr::Hidden(current)) => {
            let message = format!("Not run: \"{}\" is no longer available to the AI.", approved.name);
            assistant_exec::audit_blocked(&s.home, &current, sql, ua, &message);
            Err(message)
        }
        Err(TargetCheckErr::MadeReadonly(current)) => {
            assistant_exec::audit_blocked(&s.home, &current, sql, ua, READONLY_MESSAGE);
            Err(format!("Not run: \"{}\" was made read-only while the approval waited.", current.name))
        }
        Err(TargetCheckErr::Changed(current)) => {
            let message = format!(
                "Not run: \"{}\" changed while the approval waited. Read db_list_connections and ask again.",
                approved.name
            );
            assistant_exec::audit_blocked(&s.home, &current, sql, ua, &message);
            Err(message)
        }
        Err(TargetCheckErr::Unavailable(err)) => Err(query_failed(approved, &err)),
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

    // Re-check connection state AND bind the approved identity/target/revision to the target actually opened.
    let mut target = resolve_target_or_refuse(s, conn, sql, ua).await?;
    let now_dialect = dialect_of(&target.info().kind).0;

    let mut not_captured: Option<String> = None;
    if !target.info().readonly && is_update_or_delete(sql, now_dialect) {
        match write_with_old_rows(s, conn, &target, sql, ua, reader).await {
            Ok(OldRowsRun::Done(result)) => return Ok((result, Some("oldRows"))),
            Ok(OldRowsRun::Failed(err)) => return Err(query_failed(target.info(), &err)),
            Ok(OldRowsRun::NotRead(reason)) => {
                not_captured = Some(reason);
                // Re-verify before fallback write in case the connection changed during old-rows planning.
                target = resolve_target_or_refuse(s, conn, sql, ua).await?;
            }
            Err(stale_err) => return Err(stale_err),
        }
    }

    let now = target.info().clone();
    match assistant_exec::run_approved_target_query(s, &target, sql, ua, now.readonly, None).await {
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
    approved: &SavedConnectionInfo,
    target: &ApprovedTarget,
    sql: &str,
    ua: &str,
    reader: &CatalogReader,
) -> Result<OldRowsRun, String> {
    let dialect = dialect_of(&target.info().kind).0;
    let (select_sql, called) = match plan_old_rows(sql, dialect) {
        OldRowsPlan::Ok { select_sql, called } => (select_sql, called),
        OldRowsPlan::Err(reason) => return Ok(OldRowsRun::NotRead(reason)),
    };
    if let Err(reason) = old_rows_reachable(&select_sql, &called, dialect, reader).await {
        return Ok(OldRowsRun::NotRead(reason));
    }
    // Re-bind right before opening the write transaction so a retarget during catalog reach cannot slip in.
    let pinned = resolve_target_or_refuse(s, approved, sql, ua).await?;
    Ok(run_write_with_old_rows(s, &pinned, sql, &select_sql, ua).await)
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
            color: None,
            readonly: true,
            ai_access: true,
            path: None,
            real_path: None,
            file_id: None,
            server_config: None,
            updated_at: String::new(),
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

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn retargeting_while_db_query_approval_waits_refuses_write_on_both_targets() {
        let dir = tempfile::tempdir().unwrap();
        let ppm_home = dir.path().join("ppm");
        std::fs::create_dir_all(&ppm_home).unwrap();
        let db_a = dir.path().join("db_a.sqlite");
        let db_b = dir.path().join("db_b.sqlite");
        for (p, label) in [(&db_a, "orig-a"), (&db_b, "orig-b")] {
            let db = rusqlite::Connection::open(p).unwrap();
            db.execute_batch(&format!(
                "CREATE TABLE items(id INTEGER PRIMARY KEY, label TEXT); INSERT INTO items VALUES(1, '{label}');"
            ))
            .unwrap();
        }
        let s = crate::test_server(&ppm_home);
        let route = super::super::route_call::caller(s.clone(), super::super::db_connection_tools::DB_CONNECTION_ROUTES);

        // 1. Two disposable SQLite DBs: retarget connection id from db_a -> db_b while approval is pending.
        let r_sql = route(
            "POST",
            "/api/db/connections".into(),
            Some(json!({
                "type": "sqlite",
                "name": "swap-rw",
                "connectionConfig": { "type": "sqlite", "path": db_a.to_string_lossy() },
                "readonly": false,
                "aiAccess": true
            })),
        )
        .await;
        assert!(r_sql.ok, "seed swap-rw: {r_sql:?}");
        let sql_id = r_sql.data.unwrap()["id"].as_i64().unwrap();

        let sess = "sess-retarget-sql";
        s.chats.set_test_origin(
            super::super::ASSISTANT_PROJECT,
            sess,
            Some(crate::assistant::full_mode::TurnOrigin::Ws),
        );
        let approver = tokio::spawn({
            let s = s.clone();
            let route = route.clone();
            let db_b_str = db_b.to_string_lossy().into_owned();
            async move {
                for _ in 0..200 {
                    let ids = s.assistant_approvals.pending_ids(sess);
                    if let Some(req_id) = ids.first() {
                        // Retarget the SAME id/name to db_b while the approval card waits!
                        let upd = route(
                            "PUT",
                            format!("/api/db/connections/{sql_id}"),
                            Some(json!({ "connectionConfig": { "type": "sqlite", "path": db_b_str } })),
                        )
                        .await;
                        assert!(upd.ok, "retarget swap-rw: {upd:?}");
                        assert!(s.assistant_approvals.settle(sess, req_id, true));
                        return true;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
                false
            }
        });

        let err = call(
            &s,
            sess,
            QUERY,
            &json!({"connectionId": sql_id, "sql": "UPDATE items SET label = 'hijacked' WHERE id = 1"}),
        )
        .await
        .unwrap_err();
        assert!(approver.await.unwrap(), "approval card should have been presented");
        assert!(err.contains("changed while the approval waited"), "unexpected err: {err}");

        // Neither db_a nor db_b may have received the write!
        let a_label: String = rusqlite::Connection::open(&db_a)
            .unwrap()
            .query_row("SELECT label FROM items WHERE id=1", [], |r| r.get(0))
            .unwrap();
        let b_label: String = rusqlite::Connection::open(&db_b)
            .unwrap()
            .query_row("SELECT label FROM items WHERE id=1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(a_label, "orig-a", "original DB must remain untouched");
        assert_eq!(b_label, "orig-b", "replacement DB must NOT receive the stale write");

        // 2. Server endpoint retarget under same id while approval waits: refused BEFORE connecting.
        let r_pg = route(
            "POST",
            "/api/db/connections".into(),
            Some(json!({
                "type": "postgres",
                "name": "swap-pg",
                "connectionConfig": { "type": "postgres", "connectionString": "postgres://app@127.0.0.1:1/db_one" },
                "readonly": false,
                "aiAccess": true
            })),
        )
        .await;
        assert!(r_pg.ok, "seed swap-pg: {r_pg:?}");
        let pg_id = r_pg.data.unwrap()["id"].as_i64().unwrap();

        let sess_pg = "sess-retarget-pg";
        s.chats.set_test_origin(
            super::super::ASSISTANT_PROJECT,
            sess_pg,
            Some(crate::assistant::full_mode::TurnOrigin::Ws),
        );
        let approver_pg = tokio::spawn({
            let s = s.clone();
            let route = route.clone();
            async move {
                for _ in 0..200 {
                    let ids = s.assistant_approvals.pending_ids(sess_pg);
                    if let Some(req_id) = ids.first() {
                        let upd = route(
                            "PUT",
                            format!("/api/db/connections/{pg_id}"),
                            Some(json!({
                                "connectionConfig": {
                                    "type": "postgres",
                                    "connectionString": "postgres://app@127.0.0.1:2/db_two"
                                }
                            })),
                        )
                        .await;
                        assert!(upd.ok, "retarget swap-pg: {upd:?}");
                        assert!(s.assistant_approvals.settle(sess_pg, req_id, true));
                        return true;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
                false
            }
        });
        let pg_err = call(
            &s,
            sess_pg,
            QUERY,
            &json!({"connectionId": pg_id, "sql": "INSERT INTO items VALUES(2, 'hijacked')"}),
        )
        .await
        .unwrap_err();
        assert!(approver_pg.await.unwrap(), "pg approval card should have been presented");
        assert!(pg_err.contains("changed while the approval waited"), "unexpected pg err: {pg_err}");

        // 3. Unix symlink repoint on disk while approval waits (without touching PPM's DB at all!).
        #[cfg(unix)]
        {
            let link_path = dir.path().join("link.sqlite");
            std::os::unix::fs::symlink(&db_a, &link_path).unwrap();
            let r_sym = route(
                "POST",
                "/api/db/connections".into(),
                Some(json!({
                    "type": "sqlite",
                    "name": "sym-rw",
                    "connectionConfig": { "type": "sqlite", "path": link_path.to_string_lossy() },
                    "readonly": false,
                    "aiAccess": true
                })),
            )
            .await;
            assert!(r_sym.ok, "seed sym-rw: {r_sym:?}");
            let sym_id = r_sym.data.unwrap()["id"].as_i64().unwrap();

            let sess_sym = "sess-retarget-sym";
            s.chats.set_test_origin(
                super::super::ASSISTANT_PROJECT,
                sess_sym,
                Some(crate::assistant::full_mode::TurnOrigin::Ws),
            );
            let approver_sym = tokio::spawn({
                let s = s.clone();
                let link_clone = link_path.clone();
                let db_b_clone = db_b.clone();
                async move {
                    for _ in 0..200 {
                        let ids = s.assistant_approvals.pending_ids(sess_sym);
                        if let Some(req_id) = ids.first() {
                            std::fs::remove_file(&link_clone).unwrap();
                            std::os::unix::fs::symlink(&db_b_clone, &link_clone).unwrap();
                            assert!(s.assistant_approvals.settle(sess_sym, req_id, true));
                            return true;
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                    }
                    false
                }
            });
            let sym_err = call(
                &s,
                sess_sym,
                QUERY,
                &json!({"connectionId": sym_id, "sql": "UPDATE items SET label = 'sym-hijacked' WHERE id = 1"}),
            )
            .await
            .unwrap_err();
            assert!(approver_sym.await.unwrap(), "symlink approval card should have been presented");
            assert!(sym_err.contains("changed while the approval waited"), "unexpected sym err: {sym_err}");

            let a_after: String = rusqlite::Connection::open(&db_a)
                .unwrap()
                .query_row("SELECT label FROM items WHERE id=1", [], |r| r.get(0))
                .unwrap();
            let b_after: String = rusqlite::Connection::open(&db_b)
                .unwrap()
                .query_row("SELECT label FROM items WHERE id=1", [], |r| r.get(0))
                .unwrap();
            assert_eq!(a_after, "orig-a");
            assert_eq!(b_after, "orig-b");
        }
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn non_utf8_canonical_sqlite_target_never_collides_with_fffd_decoy() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        let dir = tempfile::tempdir().unwrap();
        let ppm_home = dir.path().join("ppm");
        std::fs::create_dir_all(&ppm_home).unwrap();

        // Two distinct files whose to_string_lossy() spellings are IDENTICAL:
        //  - real_target: raw non-UTF-8 byte 0xFF
        //  - fffd_decoy:  literal UTF-8 U+FFFD replacement character
        let real_target = dir.path().join(OsString::from_vec(b"target_\xff.sqlite".to_vec()));
        let fffd_decoy = dir.path().join("target_\u{fffd}.sqlite");
        assert_ne!(real_target.as_os_str(), fffd_decoy.as_os_str());
        assert_eq!(real_target.to_string_lossy(), fffd_decoy.to_string_lossy());
        assert!(
            assistant_exec::sqlite_canonical_to_storage_utf8(real_target.clone()).is_err(),
            "pure non-UTF-8 storage refusal must run on every Unix host"
        );

        // Pre-create with std::fs before rusqlite so macOS APFS EILSEQ (92) is cleanly distinguished
        // while Linux and every non-APFS Unix filesystem run the full two-file regression strictly.
        if let Err(err) = std::fs::File::create(&real_target) {
            #[cfg(target_os = "macos")]
            if err.raw_os_error() == Some(92) {
                return;
            }
            panic!("failed to create non-UTF-8 SQLite fixture file: {err}");
        }

        for (p, label, price) in [(&real_target, "real-only", 100), (&fffd_decoy, "decoy-secret", 999)] {
            let db = rusqlite::Connection::open(p).unwrap();
            db.execute_batch(&format!(
                "CREATE TABLE items(id INTEGER PRIMARY KEY, label TEXT, price INTEGER); \
                 INSERT INTO items VALUES(1, '{label}', {price});"
            ))
            .unwrap();
        }

        // UTF-8 symlink saved in saved_sqlite pointing at the non-UTF-8 canonical target.
        let utf8_link = dir.path().join("utf8_link.sqlite");
        std::os::unix::fs::symlink(&real_target, &utf8_link).unwrap();

        let s = crate::test_server(&ppm_home);
        let route = super::super::route_call::caller(s.clone(), super::super::db_connection_tools::DB_CONNECTION_ROUTES);
        let r_seed = route(
            "POST",
            "/api/db/connections".into(),
            Some(json!({
                "type": "sqlite",
                "name": "nonutf8-rw",
                "connectionConfig": { "type": "sqlite", "path": utf8_link.to_str().unwrap() },
                "readonly": false,
                "aiAccess": true
            })),
        )
        .await;
        assert!(r_seed.ok, "seed nonutf8-rw: {r_seed:?}");
        let conn_id = r_seed.data.unwrap()["id"].as_i64().unwrap();

        // 1. Proven SELECT must read real_target, NEVER fffd_decoy.
        let (sel, _) = call(&s, "sess-read", QUERY, &json!({"connectionId": conn_id, "sql": "SELECT label, price FROM items WHERE id = 1"}))
            .await
            .unwrap();
        assert_eq!(sel["rows"], json!([["real-only", 100]]), "read must hit real non-UTF-8 file, not U+FFFD decoy");

        // 2. Approved UPDATE must write real_target with real oldRows, leaving fffd_decoy untouched.
        let sess_ok = "sess-nonutf8-ok";
        s.chats.set_test_origin(
            super::super::ASSISTANT_PROJECT,
            sess_ok,
            Some(crate::assistant::full_mode::TurnOrigin::Ws),
        );
        let approver_ok = tokio::spawn({
            let s = s.clone();
            async move {
                for _ in 0..200 {
                    let ids = s.assistant_approvals.pending_ids(sess_ok);
                    if let Some(req_id) = ids.first() {
                        assert!(s.assistant_approvals.settle(sess_ok, req_id, true));
                        return true;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
                false
            }
        });
        let (upd, _) = call(&s, sess_ok, QUERY, &json!({"connectionId": conn_id, "sql": "UPDATE items SET price = 200 WHERE id = 1"}))
            .await
            .unwrap();
        assert!(approver_ok.await.unwrap());
        assert_eq!(upd["rowsAffected"], 1);
        assert_eq!(upd["oldRows"], json!([[1, "real-only", 100]]), "oldRows must come from real_target, not decoy");

        let real_price: i64 = rusqlite::Connection::open(&real_target)
            .unwrap()
            .query_row("SELECT price FROM items WHERE id=1", [], |r| r.get(0))
            .unwrap();
        let decoy_row: (String, i64) = rusqlite::Connection::open(&fffd_decoy)
            .unwrap()
            .query_row("SELECT label, price FROM items WHERE id=1", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!(real_price, 200);
        assert_eq!(decoy_row, ("decoy-secret".into(), 999), "decoy DB must never be written");

        // 3. Swapping utf8_link from real_target -> fffd_decoy while approval waits MUST be detected as stale!
        let sess_swap = "sess-nonutf8-swap";
        s.chats.set_test_origin(
            super::super::ASSISTANT_PROJECT,
            sess_swap,
            Some(crate::assistant::full_mode::TurnOrigin::Ws),
        );
        let approver_swap = tokio::spawn({
            let s = s.clone();
            let link_c = utf8_link.clone();
            let decoy_c = fffd_decoy.clone();
            async move {
                for _ in 0..200 {
                    let ids = s.assistant_approvals.pending_ids(sess_swap);
                    if let Some(req_id) = ids.first() {
                        std::fs::remove_file(&link_c).unwrap();
                        std::os::unix::fs::symlink(&decoy_c, &link_c).unwrap();
                        assert!(s.assistant_approvals.settle(sess_swap, req_id, true));
                        return true;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
                false
            }
        });
        let swap_err = call(&s, sess_swap, QUERY, &json!({"connectionId": conn_id, "sql": "UPDATE items SET price = 777 WHERE id = 1"}))
            .await
            .unwrap_err();
        assert!(approver_swap.await.unwrap());
        assert!(swap_err.contains("changed while the approval waited"), "expected stale refusal on swap to U+FFFD decoy, got: {swap_err}");

        let real_after: i64 = rusqlite::Connection::open(&real_target)
            .unwrap()
            .query_row("SELECT price FROM items WHERE id=1", [], |r| r.get(0))
            .unwrap();
        let decoy_after: i64 = rusqlite::Connection::open(&fffd_decoy)
            .unwrap()
            .query_row("SELECT price FROM items WHERE id=1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(real_after, 200, "real target must stay untouched after stale swap");
        assert_eq!(decoy_after, 999, "decoy must stay untouched after stale swap");

        // 4. db_connection_save refuses a UTF-8 symlink whose canonical target is non-UTF-8 rather than saving the U+FFFD decoy!
        std::fs::remove_file(&utf8_link).unwrap();
        std::os::unix::fs::symlink(&real_target, &utf8_link).unwrap();
        let save_res = super::super::db_connection_tools::call(
            &s,
            "sess-save-nonutf8",
            super::super::db_connection_tools::SAVE,
            json!({"name": "bad-nonutf8", "type": "sqlite", "file": utf8_link.to_str().unwrap()}),
        )
        .await;
        assert!(
            matches!(save_res, Err(super::super::settings_write::Refusal::Text(m)) if m.contains("UTF-8")),
            "db_connection_save must refuse non-UTF-8 canonical target instead of saving U+FFFD decoy"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn same_path_file_replacement_while_approval_waits_refuses_write_on_both_dbs() {
        let dir = tempfile::tempdir().unwrap();
        let ppm_home = dir.path().join("ppm");
        std::fs::create_dir_all(&ppm_home).unwrap();
        let db_slot = dir.path().join("slot.sqlite");
        let db_aside = dir.path().join("slot_orig.sqlite");
        let db_decoy = dir.path().join("decoy.sqlite");
        for (p, label) in [(&db_slot, "orig-slot"), (&db_decoy, "orig-decoy")] {
            let db = rusqlite::Connection::open(p).unwrap();
            db.execute_batch(&format!(
                "PRAGMA journal_mode = DELETE; \
                 CREATE TABLE items(id INTEGER PRIMARY KEY, label TEXT); \
                 INSERT INTO items VALUES(1, '{label}');"
            ))
            .unwrap();
        }
        let s = crate::test_server(&ppm_home);
        let route = super::super::route_call::caller(s.clone(), super::super::db_connection_tools::DB_CONNECTION_ROUTES);
        let r = route(
            "POST",
            "/api/db/connections".into(),
            Some(json!({
                "type": "sqlite",
                "name": "samepath-rw",
                "connectionConfig": { "type": "sqlite", "path": db_slot.to_string_lossy() },
                "readonly": false,
                "aiAccess": true
            })),
        )
        .await;
        assert!(r.ok, "seed samepath-rw: {r:?}");
        let conn_id = r.data.unwrap()["id"].as_i64().unwrap();

        let sess = "sess-samepath-swap";
        s.chats.set_test_origin(
            super::super::ASSISTANT_PROJECT,
            sess,
            Some(crate::assistant::full_mode::TurnOrigin::Ws),
        );
        let approver = tokio::spawn({
            let s = s.clone();
            let slot_c = db_slot.clone();
            let aside_c = db_aside.clone();
            let decoy_c = db_decoy.clone();
            async move {
                for _ in 0..200 {
                    let ids = s.assistant_approvals.pending_ids(sess);
                    if let Some(req_id) = ids.first() {
                        // Replace db_slot on disk at the EXACT same pathname (no DB edit, no symlink!).
                        std::fs::rename(&slot_c, &aside_c).unwrap();
                        std::fs::rename(&decoy_c, &slot_c).unwrap();
                        assert!(s.assistant_approvals.settle(sess, req_id, true));
                        return true;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
                false
            }
        });
        let err = call(
            &s,
            sess,
            QUERY,
            &json!({"connectionId": conn_id, "sql": "UPDATE items SET label = 'hijacked' WHERE id = 1"}),
        )
        .await
        .unwrap_err();
        assert!(approver.await.unwrap(), "approval card should have been presented");
        assert!(err.contains("changed while the approval waited"), "unexpected err: {err}");

        for (p, expected_label) in [(&db_aside, "orig-slot"), (&db_slot, "orig-decoy")] {
            let db = rusqlite::Connection::open_with_flags(p, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
            let mode: String = db.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
            let label: String = db.query_row("SELECT label FROM items WHERE id=1", [], |r| r.get(0)).unwrap();
            assert_eq!(label, expected_label, "neither DB may receive the write");
            assert_eq!(mode.to_lowercase(), "delete", "neither DB may be switched to WAL");
        }
    }
}
