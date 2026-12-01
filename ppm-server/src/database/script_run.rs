//! The Query tab's run (the pinned `QueryScriptRun`): a script split the way the server reads it, run statement by
//! statement on one session, what each statement did handed over as it ends. Events are the pinned NDJSON lines.
use super::{
    query_session::{Outcome, QuerySession, Stopper, StmtError},
    rows::Col,
    sqlsplit::{self, Dialect, Statement},
};
use serde_json::{json, Value};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

pub(crate) const ROLLED_BACK_OPEN_TRANSACTION: &str =
    "The script began a transaction and did not end it, so it was rolled back. Run the whole transaction at once, ending it with COMMIT.";

pub(crate) struct Options {
    pub sql: String,
    pub dialect: Dialect,
    pub max_rows: usize,
    pub continue_on_error: bool,
    pub explain: bool,
    pub timeout_ms: Option<u64>,
}

pub(crate) struct Summary {
    pub status: &'static str,
    pub error: Option<String>,
    pub row_count: u64,
    pub last: Option<(Vec<Col>, Vec<Vec<Value>>)>,
}

/// Shared between the run and whoever stops it: Stop reaches a statement still running and one not yet begun.
#[derive(Default)]
pub(crate) struct Control {
    stop: AtomicBool,
    done: AtomicBool,
    stopper: Mutex<Option<Stopper>>,
}
impl Control {
    pub(crate) fn stop(self: &Arc<Self>) {
        self.stop.store(true, Ordering::SeqCst);
        self.cancel_until_done();
    }
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }
    /// Cancels the running statement, and again until the run is over: a cancel that lands between two statements does nothing.
    fn cancel_until_done(self: &Arc<Self>) {
        let control = self.clone();
        tokio::spawn(async move {
            while !control.done.load(Ordering::SeqCst) {
                let stopper = control.stopper.lock().ok().and_then(|s| s.clone());
                if let Some(stopper) = stopper {
                    stopper.cancel().await;
                } else if control.stopped() {
                    // No session yet: execute() looks at the flag before its first statement.
                    return;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        });
    }
}

fn error_line(statement: &Statement, e: &StmtError, prefix: usize) -> Option<usize> {
    if let Some(position) = e.position {
        let position = position as i64 - prefix as i64;
        return (position >= 1).then(|| sqlsplit::line_of_position(statement, position as usize));
    }
    e.line.map(|line| (statement.first_line + line - 1).min(statement.end_line))
}

fn set_json(cols: &[Col], rows: &[Vec<Value>], truncated: bool) -> Value {
    let mut set = json!({"columns": cols.iter().map(|c| json!({"name": c.name, "type": c.type_name})).collect::<Vec<_>>(), "rows": rows});
    if truncated {
        set["truncated"] = json!(true);
    }
    set
}

fn not_explainable(code: &str) -> bool {
    regex::Regex::new(r"(?i)^\s*(explain|analy[sz]e|describe|desc)(?-u:\b)").unwrap().is_match(code)
}

/// Runs the script on `session` and closes it. Never fails: what went wrong is in the events and the summary.
pub(crate) async fn execute(o: Options, control: Arc<Control>, mut session: QuerySession, emit: impl Fn(Value)) -> Summary {
    let started = Instant::now();
    let mut summary = Summary { status: "ok", error: None, row_count: 0, last: None };
    let mut fail = |summary: &mut Summary, status: &'static str, message: &str| {
        if summary.status != "blocked" {
            summary.status = status;
        }
        summary.error.get_or_insert_with(|| message.to_string());
    };
    if let Ok(mut s) = control.stopper.lock() {
        *s = Some(session.stopper());
    }
    let statements = sqlsplit::split_sql_script(&o.sql, o.dialect, session.split);
    emit(json!({"type": "start", "statements": statements.iter().map(|s| json!({"startLine": s.start_line, "endLine": s.end_line})).collect::<Vec<_>>()}));
    let mut connection_lost = false;
    for (index, statement) in statements.iter().enumerate() {
        if control.stopped() {
            break;
        }
        emit(json!({"type": "running", "index": index}));
        let (result, refused, fatal, sets_last, rows_total) = run_one(&o, &control, &mut session, statement, index).await;
        emit(json!({"type": "statement", "result": result}));
        summary.row_count += rows_total;
        if let Some(last) = sets_last {
            summary.last = Some(last);
        }
        if let Some(error) = result["error"].as_str() {
            fail(&mut summary, if refused { "blocked" } else { "error" }, error);
        } else if let Some(stopped) = result["stopped"].as_str() {
            fail(&mut summary, "error", if stopped == "user" { "Stopped" } else { "Timed out" });
        }
        if fatal {
            connection_lost = true;
            break;
        }
        if control.stopped() {
            break;
        }
        if (result["error"].is_string() || result["stopped"].is_string()) && !o.continue_on_error {
            break;
        }
    }
    if !connection_lost && session.rollback_open_transaction().await {
        emit(json!({"type": "message", "level": "error", "text": ROLLED_BACK_OPEN_TRANSACTION}));
        fail(&mut summary, "error", ROLLED_BACK_OPEN_TRANSACTION);
    }
    control.done.store(true, Ordering::SeqCst);
    session.close().await;
    emit(json!({"type": "done", "durationMs": started.elapsed().as_millis() as u64}));
    summary
}

async fn run_one(o: &Options, control: &Arc<Control>, session: &mut QuerySession, statement: &Statement, index: usize) -> (Value, bool, bool, Option<(Vec<Col>, Vec<Vec<Value>>)>, u64) {
    let prefix = if !o.explain { "" } else if o.dialect == Dialect::Sqlite { "EXPLAIN QUERY PLAN " } else { "EXPLAIN " };
    let mut base = json!({"index": index, "startLine": statement.start_line, "endLine": statement.end_line, "sql": statement.sql});
    let started = Instant::now();
    let timed_out = Arc::new(AtomicBool::new(false));
    let timer = o.timeout_ms.map(|ms| {
        let flag = timed_out.clone();
        let control = control.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(ms)).await;
            flag.store(true, Ordering::SeqCst);
            control.cancel_until_done();
        })
    });
    let outcome: Result<Outcome, StmtError> = if o.explain && not_explainable(&sqlsplit::sql_code(&statement.sql, o.dialect, session.split)) {
        Err(StmtError::plain("This statement is already an EXPLAIN, ANALYZE or DESCRIBE: run it instead"))
    } else {
        session.run(&format!("{prefix}{}", statement.sql), o.max_rows).await
    };
    if let Some(t) = timer {
        t.abort();
    }
    let millis = started.elapsed().as_millis() as u64;
    let stopped = if timed_out.load(Ordering::SeqCst) {
        Some("timeout")
    } else if control.stopped() {
        Some("user")
    } else {
        None
    };
    match outcome {
        Err(e) => {
            let message = if e.refusal {
                if e.message == super::readonly::READONLY_MESSAGE { e.message.clone() } else { format!("Connection is readonly — the database refused a write: {}", e.message) }
            } else if stopped == Some("timeout") {
                format!("Stopped after the connection's query timeout ({} s): {}", seconds(o.timeout_ms.unwrap_or(0)), e.message)
            } else {
                e.message.clone()
            };
            base["resultSets"] = json!([]);
            base["durationMs"] = json!(millis);
            base["error"] = json!(message);
            if let Some(line) = error_line(statement, &e, prefix.len()) {
                base["errorLine"] = json!(line);
            }
            if let Some(s) = stopped {
                base["stopped"] = json!(s);
            }
            (base, e.refusal, e.fatal, None, 0)
        }
        Ok(out) => {
            if let Some(c) = &out.command {
                base["command"] = json!(c);
            }
            base["resultSets"] = Value::Array(out.sets.iter().map(|s| set_json(&s.cols, &s.rows, s.truncated)).collect());
            if let Some(n) = out.rows_affected {
                base["rowsAffected"] = json!(n);
            }
            if !out.notices.is_empty() {
                base["notices"] = json!(out.notices);
            }
            base["durationMs"] = json!(millis);
            if let Some(s) = stopped {
                base["stopped"] = json!(s);
            }
            let total: u64 = out.sets.iter().map(|s| s.rows.len() as u64).sum::<u64>() + out.rows_affected.unwrap_or(0);
            let last = out.sets.into_iter().last().map(|s| (s.cols, s.rows));
            (base, false, false, last, total)
        }
    }
}

/// `timeoutMs / 1000` as JavaScript prints it.
fn seconds(ms: u64) -> String {
    let v = ms as f64 / 1000.0;
    if v.fract() == 0.0 {
        format!("{}", v as u64)
    } else {
        format!("{v}")
    }
}
