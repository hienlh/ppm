//! Old-values capture for an approved UPDATE or DELETE (`assistant-write-old-rows.ts`, pin `b22b8718`).
//!
//! Reads the rows about to be changed with a SELECT of the same table and WHERE inside the same
//! transaction immediately before the write, reusing `database::assistant_proof` to verify both the
//! SELECT's text and what the catalog says it reaches.
use super::db_tools::{agent_cell, clip};
use super::sql_write_target::{write_target_select, WriteTarget};
use crate::{
    database::{
        assistant_exec::{self, ApprovedTarget},
        assistant_proof::{
            assistant_sql_safety,
            reach::{assistant_sql_reach_safety, CatalogReader},
            table::dialect_of,
            Safety,
        },
        sqlsplit::{sql_code, Dialect, LexOptions},
    },
    Server,
};
use serde_json::{json, Map, Value};
use std::{collections::HashSet, time::Instant};

pub(crate) const MAX_OLD_ROWS: usize = 200;

const VARIES: &[&str] = &[
    "random", "rand", "clock_timestamp", "statement_timestamp", "timeofday", "sysdate",
    "utc_timestamp", "utc_date", "utc_time", "curdate", "curtime", "unix_timestamp", "unixepoch",
];

const CLOCK: &[&str] = &[
    "now", "current_timestamp", "current_date", "current_time", "localtime", "localtimestamp", "transaction_timestamp",
];

pub(crate) enum OldRowsPlan {
    Ok { select_sql: String, called: HashSet<String> },
    Err(String),
}

fn begin_for(dialect: Dialect) -> &'static str {
    match dialect {
        Dialect::Postgres => "BEGIN",
        Dialect::Mysql => "START TRANSACTION",
        Dialect::Sqlite => "BEGIN IMMEDIATE",
    }
}

fn extract_ascii_words_lower(code: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let bytes = code.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$') {
                i += 1;
            }
            let word = code[start..i].to_ascii_lowercase();
            if seen.insert(word.clone()) {
                out.push(word);
            }
        } else {
            i += 1;
        }
    }
    out
}

fn contains_sqlite_now_literal(sql: &str) -> bool {
    sql.to_ascii_lowercase().contains("'now'")
}

/// Whether the old values of `sql` can be captured, judged by its text: the SELECT that names them, or why not.
pub(crate) fn plan_old_rows(sql: &str, dialect: Dialect) -> OldRowsPlan {
    let select_sql = match write_target_select(sql, dialect) {
        WriteTarget::Ok { select_sql, .. } => select_sql,
        WriteTarget::NotIdentifiable(reason) => return OldRowsPlan::Err(reason),
    };
    let mut called = HashSet::new();
    if let Safety::Unproven(reason) = assistant_sql_safety(&select_sql, dialect, Some(&mut called)) {
        return OldRowsPlan::Err(format!("reading them first would not be a plain read: {reason}"));
    }
    let code = sql_code(&select_sql, dialect, LexOptions::default());
    for w in extract_ascii_words_lower(&code) {
        if VARIES.contains(&w.as_str()) || (dialect != Dialect::Postgres && CLOCK.contains(&w.as_str())) {
            return OldRowsPlan::Err(format!(
                "its WHERE uses {w}, which may answer differently for the write than for a read just before it"
            ));
        }
    }
    if dialect == Dialect::Sqlite && contains_sqlite_now_literal(&select_sql) {
        return OldRowsPlan::Err("its WHERE reads the clock ('now'), which moves between two statements".into());
    }
    OldRowsPlan::Ok { select_sql, called }
}

/// Whether the planned SELECT also reaches nothing beyond plain tables on this database.
pub(crate) async fn old_rows_reachable(
    select_sql: &str,
    called: &HashSet<String>,
    dialect: Dialect,
    read: &CatalogReader,
) -> Result<(), String> {
    match assistant_sql_reach_safety(select_sql, dialect, called, read).await {
        Safety::Proven => Ok(()),
        Safety::Unproven(reason) => Err(format!("reading them first could run more than a plain read: {reason}")),
    }
}

pub(crate) enum OldRowsRun {
    /// Committed with old rows captured; caller sends `(value, Some("oldRows"))`.
    Done(Value),
    /// Nothing was written; caller falls back to running the write alone with this note.
    NotRead(String),
    /// The write or commit itself failed (rolled back and audited).
    Failed(String),
}

/// Runs the planned SELECT and then `sql` in one transaction strictly on the pinned `target`
/// (writable, not read-only), audited as the agent's write.
pub(crate) async fn run_write_with_old_rows(
    s: &Server,
    target: &ApprovedTarget,
    sql: &str,
    select_sql: &str,
    ua: &str,
) -> OldRowsRun {
    let conn = target.info();
    let dialect = dialect_of(&conn.kind).0;
    let started = Instant::now();
    let mut session = match assistant_exec::open_approved_write_session(s, target).await {
        Ok(sess) => sess,
        Err(e) => {
            return OldRowsRun::NotRead(format!(
                "the transaction to read them in could not start: {}",
                clip(&e, 300)
            ));
        }
    };

    if let Err(e) = session.run(begin_for(dialect), MAX_OLD_ROWS).await {
        session.close().await;
        return OldRowsRun::NotRead(format!(
            "the transaction to read them in could not start: {}",
            clip(&e.message, 300)
        ));
    }

    let before = match session.run(select_sql, MAX_OLD_ROWS).await {
        Ok(outcome) => outcome,
        Err(e) => {
            let _ = session.rollback_open_transaction().await;
            session.close().await;
            return OldRowsRun::NotRead(format!("reading them first failed: {}", clip(&e.message, 300)));
        }
    };

    let wrote = match session.run(sql, MAX_OLD_ROWS).await {
        Ok(outcome) => outcome,
        Err(e) => {
            let _ = session.rollback_open_transaction().await;
            session.close().await;
            assistant_exec::audit_write_tx(&s.home, conn, sql, ua, "error", Some(&e.message), None, started.elapsed().as_millis());
            return OldRowsRun::Failed(e.message);
        }
    };

    if let Err(e) = session.run("COMMIT", MAX_OLD_ROWS).await {
        let _ = session.rollback_open_transaction().await;
        session.close().await;
        assistant_exec::audit_write_tx(&s.home, conn, sql, ua, "error", Some(&e.message), None, started.elapsed().as_millis());
        return OldRowsRun::Failed(e.message);
    }

    session.close().await;
    let rows_affected = wrote.rows_affected.unwrap_or(0);
    assistant_exec::audit_write_tx(&s.home, conn, sql, ua, "ok", None, Some(rows_affected), started.elapsed().as_millis());

    let set = before.sets.first();
    let columns: Vec<String> = set.map(|st| st.cols.iter().map(|c| c.name.clone()).collect()).unwrap_or_default();
    let old_rows: Vec<Value> = set
        .map(|st| st.rows.iter().map(|r| Value::Array(r.iter().map(agent_cell).collect())).collect())
        .unwrap_or_default();
    let capped = set.is_some_and(|st| st.truncated);

    // Exact key order matching TS `assistant-write-old-rows.ts:121-130`.
    let mut payload = Map::new();
    payload.insert("connection".into(), json!(conn.name));
    payload.insert("rowsAffected".into(), json!(rows_affected));
    payload.insert("oldRowsNote".into(), json!("The rows as they were just before the write, read in the same transaction."));
    payload.insert("columns".into(), json!(columns));
    payload.insert("oldRows".into(), Value::Array(old_rows));
    payload.insert("oldRowsCapped".into(), json!(capped));
    if capped {
        payload.insert(
            "oldRowsCappedNote".into(),
            json!(format!("Only the first {MAX_OLD_ROWS} changed rows are listed; the write changed {rows_affected}.")),
        );
    }
    payload.insert("executionTimeMs".into(), json!(started.elapsed().as_millis() as u64));
    OldRowsRun::Done(Value::Object(payload))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_old_rows_accepts_plain_and_refuses_volatile_where() {
        match plan_old_rows("UPDATE items SET name='b' WHERE id=1", Dialect::Sqlite) {
            OldRowsPlan::Ok { select_sql, .. } => assert_eq!(select_sql, "SELECT * FROM items WHERE id=1"),
            OldRowsPlan::Err(e) => panic!("unexpected err: {e}"),
        }
        assert!(matches!(plan_old_rows("DELETE FROM items WHERE random() > 0", Dialect::Sqlite), OldRowsPlan::Err(e) if e.contains("random")));
        assert!(matches!(plan_old_rows("DELETE FROM items WHERE created < datetime('now')", Dialect::Sqlite), OldRowsPlan::Err(e) if e.contains("'now'")));
        // Postgres fixes now() for the whole transaction, MySQL does not.
        assert!(matches!(plan_old_rows("DELETE FROM items WHERE created < now()", Dialect::Postgres), OldRowsPlan::Ok { .. }));
        assert!(matches!(plan_old_rows("DELETE FROM items WHERE created < now()", Dialect::Mysql), OldRowsPlan::Err(e) if e.contains("now")));
        // Unknown function in WHERE is refused by assistant_sql_safety.
        assert!(matches!(plan_old_rows("DELETE FROM items WHERE evil_fn(id) = 1", Dialect::Postgres), OldRowsPlan::Err(e) if e.contains("plain read")));
    }
}
