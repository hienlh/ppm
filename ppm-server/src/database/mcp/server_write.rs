use super::super::{
    query_session::{Outcome, QuerySession},
    sqlsplit::{self, Dialect, LexOptions},
};
use super::*;
use std::time::{Duration, Instant};

fn dialect(conn: &Value) -> Dialect {
    if conn["type"] == "postgres" {
        Dialect::Postgres
    } else {
        Dialect::Mysql
    }
}

fn control(sql: &str, dialect: Dialect, lex: LexOptions) -> Option<String> {
    let transaction=regex::Regex::new(r"(?i)^\s*(begin|start\s+transaction|commit|end|rollback|abort|savepoint|release|prepare\s+transaction)\b").unwrap();
    sqlsplit::split_sql_script(sql, dialect, lex)
        .into_iter()
        .find(|s| transaction.is_match(&sqlsplit::sql_code(&s.sql, dialect, lex)))
        .map(|s| {
            s.sql
                .split_whitespace()
                .take(3)
                .collect::<Vec<_>>()
                .join(" ")
        })
}

pub(super) fn validate(conn: &Value, sql: &str) -> Result<(), Failure> {
    if let Some(c) = control(sql, dialect(conn), LexOptions::default()) {
        return Err(bad(format!("Take `{c}` out of the script: PPM runs the whole script in one transaction it opens and ends itself.")));
    }
    Ok(())
}

fn label(from: usize, to: usize) -> String {
    if from == to {
        format!("statement {from}")
    } else {
        format!("statements {from}–{to}")
    }
}

struct WriteReport {
    details: server_query::Report,
    changed: u64,
    ran: usize,
    kept: usize,
    uncertain: bool,
}

impl WriteReport {
    fn rollback_reason(&self, cause: &str) -> String {
        if self.uncertain {
            return format!("{cause}; the database connection was lost, so what it kept could not be confirmed.");
        }
        if self.kept == 0 {
            return format!("{cause}, so the transaction was rolled back and nothing changed.");
        }
        let why="MySQL and MariaDB commit a CREATE, ALTER, DROP or TRUNCATE by itself, with everything before it";
        let kept = format!(
            "{} {} kept",
            label(1, self.kept),
            if self.kept == 1 { "was" } else { "were" }
        );
        if self.ran <= self.kept {
            return format!("{cause}, but nothing could be rolled back: {kept}, because {why}.");
        }
        format!(
            "{cause}, so {} {} rolled back, but {kept}, because {why}.",
            label(self.kept + 1, self.ran),
            if self.ran - self.kept == 1 {
                "was"
            } else {
                "were"
            }
        )
    }
}

async fn timed_statement(
    session: &mut QuerySession,
    sql: &str,
    timeout: Duration,
) -> Result<Outcome, String> {
    let stopper = session.stopper();
    let request = session.run(sql, 100);
    tokio::pin!(request);
    tokio::select! {
        done=&mut request=>done.map_err(|e|e.message),
        _=tokio::time::sleep(timeout)=>{
            stopper.cancel().await;
            let reason=request.await.err().map(|e|e.message).unwrap_or_else(||"Timed out".into());
            Err(format!("Stopped after {} s: {reason}",timeout.as_secs()))
        }
    }
}

async fn transaction(
    session: &mut QuerySession,
    dialect: Dialect,
    sql: &str,
    expected: Option<u64>,
    timeout: Duration,
    r: &mut WriteReport,
) -> Result<(), String> {
    let statements = sqlsplit::split_sql_script(sql, dialect, session.split);
    if let Some(c) = control(sql, dialect, session.split) {
        return Err(format!("Take `{c}` out of the script: PPM runs the whole script in one transaction it opens and ends itself."));
    }
    let begin = if dialect == Dialect::Postgres {
        "BEGIN"
    } else {
        "START TRANSACTION"
    };
    session
        .run(begin, 1)
        .await
        .map_err(|e| format!("The transaction could not be started: {}", e.message))?;
    r.details.event(
        json!({"type":"start","statements":vec![();statements.len()]}),
        100,
    );
    for (i, st) in statements.iter().enumerate() {
        let mut detail = json!({"index":i,"startLine":st.start_line,"endLine":st.end_line});
        let outcome = timed_statement(session, &st.sql, timeout).await;
        match &outcome {
            Ok(o) => {
                r.ran += 1;
                r.changed += o.rows_affected.unwrap_or(0);
                detail["command"] = json!(o.command);
                detail["notices"] = json!(o.notices);
                detail["rowsAffected"] = json!(o.rows_affected);
                detail["resultSets"]=json!(o.sets.iter().map(|set|json!({"columns":set.cols.iter().map(|c|json!({"name":c.name})).collect::<Vec<_>>(),"rows":set.rows,"truncated":set.truncated})).collect::<Vec<_>>());
            }
            Err(e) => detail["error"] = json!(e),
        }
        r.details
            .event(json!({"type":"statement","result":detail}), 100);
        let open = session.transaction_open().await;
        if matches!(open, Ok(false)) {
            r.kept = r.ran;
        }
        if open.is_err() {
            r.uncertain = true;
        }
        if outcome.is_err() {
            return Err(r.rollback_reason(&format!("Statement {} failed", i + 1)));
        }
        if let Err(e) = open {
            return Err(r.rollback_reason(&format!("The run broke off ({e})")));
        }
        if matches!(open, Ok(false)) && i + 1 < statements.len() {
            session
                .run(begin, 1)
                .await
                .map_err(|e| r.rollback_reason(&format!("The run broke off ({})", e.message)))?;
        }
    }
    if let Some(n) = expected.filter(|n| *n != r.changed) {
        return Err(r.rollback_reason(&format!(
            "The script changed {} {} in all, not the {n} expected",
            r.changed,
            if r.changed == 1 { "row" } else { "rows" }
        )));
    }
    session
        .run("COMMIT", 1)
        .await
        .map_err(|e| r.rollback_reason(&format!("COMMIT failed ({})", e.message)))?;
    Ok(())
}

pub(super) async fn execute(
    s: &Server,
    conn: &Value,
    cfg: config::Cfg,
    database: Option<&str>,
    sql: &str,
    expected: Option<u64>,
    mut params: Value,
) -> Result<Value, Failure> {
    let start = Instant::now();
    let name = conn["name"].as_str().unwrap();
    let mut report = WriteReport {
        details: Default::default(),
        changed: 0,
        ran: 0,
        kept: 0,
        uncertain: false,
    };
    let opened = async {
        let limit = cfg
            .timeout_sec()
            .filter(|n| *n > 0)
            .unwrap_or(1800)
            .min(1800);
        let session = QuerySession::open(&cfg, false)
            .await
            .map_err(|e| e.message)?;
        Ok::<_, String>((session, Duration::from_secs(limit)))
    }
    .await;
    let (error, count, text) = match opened {
        Err(e) => (
            Some(e.clone()),
            None,
            format!("The user approved, but {name} could not be opened, so nothing ran: {e}"),
        ),
        Ok((mut session, timeout)) => {
            let result = transaction(
                &mut session,
                dialect(conn),
                sql,
                expected,
                timeout,
                &mut report,
            )
            .await;
            if result.is_err() {
                session.rollback_open_transaction().await;
            }
            session.close().await;
            params["committed"] = json!(result.is_ok());
            let head = if let Err(e) = &result {
                let kept = if report.kept > 0 {
                    "only part of it was kept"
                } else if report.uncertain {
                    "part of it may have been kept"
                } else {
                    "it was not kept"
                };
                format!("The user approved the change, but {kept}. {e}")
            } else {
                let target = database
                    .map(|d| format!("{name} (database {d})"))
                    .unwrap_or_else(|| name.to_owned());
                format!("The user approved the change. It ran on {target} in one transaction and was committed: {} {} changed in all.",report.changed,if report.changed==1{"row"}else{"rows"})
            };
            (
                result.err(),
                Some(report.changed),
                format!("{head}\n\n{}", report.details.text())
                    .trim_end()
                    .to_owned(),
            )
        }
    };
    let entry = audit::Entry {
        sql,
        source: "ai",
        operation: audit::operation(sql),
        params: Some(params),
        status: if error.is_some() { "error" } else { "ok" },
        error: error.as_deref(),
        count,
        duration: start.elapsed().as_millis(),
        result: None,
    };
    if let Err(e) = audit::record_ai(
        &s.home,
        conn["id"].as_i64().unwrap(),
        name,
        conn["type"].as_str().unwrap(),
        entry,
    ) {
        plog!(Warn, "db-ai-tools", "", "Database tool audit write failed: {}", e.1);
    }
    Ok(text_result(&text, error.is_some()))
}
