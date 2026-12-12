//! Rows of `schedules` and `schedule_runs` as the API's JSON, and the writes the routes and the
//! scheduler make. A row is a `serde_json::Value` keyed by column name, as the reference's rows are.
use rusqlite::{types::Value as Sql, types::ValueRef, Connection, OptionalExtension, Row};
use serde_json::{json, Map, Value};

pub fn row_json(r: &Row) -> rusqlite::Result<Value> {
    let mut m = Map::new();
    for (i, name) in r.as_ref().column_names().into_iter().enumerate() {
        m.insert(name.to_owned(), match r.get_ref(i)? {
            ValueRef::Null | ValueRef::Blob(_) => Value::Null,
            ValueRef::Integer(n) => json!(n),
            ValueRef::Real(f) => json!(f),
            ValueRef::Text(t) => json!(String::from_utf8_lossy(t)),
        });
    }
    Ok(Value::Object(m))
}

pub fn query(db: &Connection, sql: &str, params: impl rusqlite::Params) -> rusqlite::Result<Vec<Value>> {
    db.prepare(sql)?.query_map(params, row_json)?.collect()
}

pub fn get(db: &Connection, id: i64) -> rusqlite::Result<Option<Value>> {
    db.query_row("SELECT * FROM schedules WHERE id=?", [id], row_json).optional()
}

/// `updateSchedule`: the named columns, and `updated_at`, in one statement.
pub fn update(db: &Connection, id: i64, fields: &[(&str, Sql)]) -> rusqlite::Result<()> {
    if fields.is_empty() {
        return Ok(());
    }
    let sets: Vec<String> = fields.iter().map(|(k, _)| format!("{k}=?")).collect();
    let mut params: Vec<Sql> = fields.iter().map(|(_, v)| v.clone()).collect();
    params.push(Sql::Integer(id));
    db.execute(
        &format!("UPDATE schedules SET {}, updated_at=datetime('now') WHERE id=?", sets.join(", ")),
        rusqlite::params_from_iter(params),
    )?;
    Ok(())
}

/// A run recorded as the reference's `insertScheduleRun` does (`started_at` by the column default).
pub fn insert_run(db: &Connection, schedule: i64, session: Option<&str>, status: &str) -> rusqlite::Result<i64> {
    db.execute("INSERT INTO schedule_runs(schedule_id,session_id,status) VALUES(?,?,?)", rusqlite::params![schedule, session, status])?;
    Ok(db.last_insert_rowid())
}

/// The provider named the turn a run opened (`recordRunTurn`): the Schedules window opens the run there.
pub fn set_run_turn(db: &Connection, run: i64, turn_id: &str) -> rusqlite::Result<()> {
    db.execute("UPDATE schedule_runs SET turn_id=? WHERE id=?", rusqlite::params![turn_id, run])?;
    Ok(())
}

/// One run of one schedule: `None` when the run is not there or belongs to another schedule.
pub fn run_of(db: &Connection, schedule: i64, run: i64) -> rusqlite::Result<Option<Value>> {
    db.query_row("SELECT * FROM schedule_runs WHERE id=? AND schedule_id=?", rusqlite::params![run, schedule], row_json).optional()
}

pub fn runs(db: &Connection, schedule: i64, limit: i64) -> rusqlite::Result<Vec<Value>> {
    query(db, "SELECT * FROM schedule_runs WHERE schedule_id=? ORDER BY started_at DESC, id DESC LIMIT ?", rusqlite::params![schedule, limit])
}

/// Each schedule's newest run that did something: a skipped tick is not one.
pub fn last_run(db: &Connection, id: i64) -> rusqlite::Result<Option<Value>> {
    db.query_row(
        "SELECT id,status,started_at,ended_at,error,COALESCE(rotated_to_session_id,session_id) AS session_id FROM schedule_runs WHERE schedule_id=? AND status!='skipped' ORDER BY started_at DESC, id DESC LIMIT 1",
        [id],
        row_json,
    )
    .optional()
}

pub fn iso_now() -> String {
    super::cron::to_iso(chrono::Utc::now())
}

/// `insertFinishedRun`: a run recorded once it is over — a script tick, which keeps a row only when it
/// has something to show. `started_at` in SQLite's own format, as the column's default writes it.
pub fn insert_finished_run(db: &Connection, schedule: i64, status: &str, started_ms: i64, output: &str, error: Option<&str>, cost: Option<f64>) -> rusqlite::Result<i64> {
    let started = chrono::DateTime::from_timestamp_millis(started_ms).unwrap_or_default().format("%Y-%m-%d %H:%M:%S").to_string();
    db.execute(
        "INSERT INTO schedule_runs(schedule_id,status,output_truncated,error,cost_usd,started_at,ended_at) VALUES(?,?,?,?,?,?,?)",
        rusqlite::params![schedule, status, (!output.is_empty()).then_some(output), error, cost, started, iso_now()],
    )?;
    Ok(db.last_insert_rowid())
}
