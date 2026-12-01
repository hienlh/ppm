//! One statement of the Query tab on SQLite (`openQuerySession` of the pinned `sqlite.service.ts`): prepared alone, its rows
//! cut at the run's limit, a statement without result columns reporting the rows it wrote.
use super::{
    query::cell,
    query_session::{Outcome, ResultSet, StmtError},
    rows::Col,
    sqlsplit::{self, Dialect, LexOptions},
    Failure,
};
use rusqlite::{types::ValueRef, Connection};

const ATTACH_REFUSAL: &str = "ATTACH and DETACH are not allowed";

/// What bun:sqlite calls a value's type when a column declares none.
pub(super) fn runtime_type(v: ValueRef<'_>) -> &'static str {
    match v {
        ValueRef::Null => "NULL",
        ValueRef::Integer(_) => "INTEGER",
        ValueRef::Real(_) => "FLOAT",
        ValueRef::Text(_) => "TEXT",
        ValueRef::Blob(_) => "BLOB",
    }
}

/// A failed statement with where SQLite points: its byte offset as the 1-based character the other engines report.
pub(super) fn statement_error(e: rusqlite::Error, text: &str) -> StmtError {
    let position = match &e {
        rusqlite::Error::SqlInputError { offset, .. } if *offset >= 0 => {
            let upto = &text.as_bytes()[..(*offset as usize).min(text.len())];
            Some(String::from_utf8_lossy(upto).chars().count() + 1)
        }
        _ => None,
    };
    let Failure(_, message) = Failure::from(e);
    let message = if message == "not authorized" { ATTACH_REFUSAL.to_string() } else { message };
    StmtError { message, position, ..Default::default() }
}

/// The first statement of `text` (bun:sqlite prepares that one and silently drops the rest), and whether a rest was dropped.
pub(super) fn prepare_first<'a>(db: &'a Connection, text: &str) -> rusqlite::Result<(rusqlite::Statement<'a>, bool)> {
    use rusqlite::fallible_iterator::FallibleIterator;
    match db.prepare(text) {
        Ok(stmt) => Ok((stmt, false)),
        Err(rusqlite::Error::MultipleStatement) => rusqlite::Batch::new(db, text).next()?.map(|stmt| (stmt, true)).ok_or(rusqlite::Error::MultipleStatement),
        Err(e) => Err(e),
    }
}

pub(super) fn run_statement(db: &Connection, text: &str, max_rows: usize, cap: Option<usize>) -> Result<Outcome, StmtError> {
    let (mut stmt, _) = prepare_first(db, text).map_err(|e| statement_error(e, text))?;
    if stmt.column_count() == 0 {
        // bun:sqlite's `changes` is the total change count's movement, so rows a foreign key action set off count too.
        let before = db.total_changes();
        stmt.raw_execute().map_err(|e| statement_error(e, text))?;
        let changes = db.total_changes() - before;
        let code = sqlsplit::sql_code(text, Dialect::Sqlite, LexOptions::default());
        let wrote = regex::Regex::new(r"(?i)^\s*(insert|update|delete|replace|with)\b").unwrap().is_match(&code);
        return Ok(Outcome { rows_affected: wrote.then_some(changes), ..Default::default() });
    }
    let limit = max_rows.min(cap.unwrap_or(usize::MAX));
    let journal_mode = text.trim_start().to_ascii_lowercase().starts_with("pragma journal_mode");
    let mut cols: Vec<Col> = stmt.columns().map(|c| Col { name: c.name().to_string(), type_name: c.decl_type().unwrap_or("").to_string() }).collect();
    let mut rows: Vec<Vec<serde_json::Value>> = Vec::new();
    let mut truncated = false;
    let mut cursor = stmt.raw_query();
    while let Some(row) = cursor.next().map_err(|e| statement_error(e, text))? {
        if rows.len() == limit {
            truncated = true;
            break;
        }
        let mut values = Vec::with_capacity(cols.len());
        for (i, col) in cols.iter_mut().enumerate() {
            let v = row.get_ref(i).map_err(|e| statement_error(e, text))?;
            if rows.is_empty() && col.type_name.is_empty() && !journal_mode {
                col.type_name = runtime_type(v).to_string();
            }
            values.push(cell(v));
        }
        rows.push(values);
    }
    Ok(Outcome { sets: vec![ResultSet { cols, rows, truncated }], ..Default::default() })
}

/// A value as bun:sqlite binds it: a JavaScript number is an INTEGER when it is a safe whole number (not -0), else a REAL.
pub(super) fn bind(v: &serde_json::Value) -> rusqlite::types::Value {
    use rusqlite::types::Value as V;
    match v {
        serde_json::Value::Null => V::Null,
        serde_json::Value::Bool(b) => V::Integer(*b as i64),
        serde_json::Value::Number(n) => {
            let f = n.as_f64().unwrap_or(f64::NAN);
            if f.is_finite() && f.fract() == 0.0 && f.abs() < 9_007_199_254_740_992.0 && !(f == 0.0 && f.is_sign_negative()) {
                V::Integer(f as i64)
            } else {
                V::Real(f)
            }
        }
        serde_json::Value::String(s) => V::Text(s.clone()),
        other => V::Text(other.to_string()),
    }
}

/// A grid read: one statement, its values bound, every row as JSON values.
pub(super) fn select_rows(db: &Connection, sql: &str, params: &[serde_json::Value]) -> rusqlite::Result<Vec<Vec<serde_json::Value>>> {
    let mut stmt = db.prepare(sql)?;
    let count = stmt.column_count();
    let bound: Vec<rusqlite::types::Value> = params.iter().map(bind).collect();
    let mut cursor = stmt.query(rusqlite::params_from_iter(bound))?;
    let mut out = Vec::new();
    while let Some(row) = cursor.next()? {
        out.push((0..count).map(|i| row.get_ref(i).map(cell)).collect::<rusqlite::Result<Vec<_>>>()?);
    }
    Ok(out)
}

/// A value as the export writers take it: whole numbers past 2^53 stay text (bun:sqlite reads them as bigint).
pub(super) fn export_value(v: ValueRef<'_>) -> super::export_text::XV {
    use super::export_text::XV;
    match v {
        ValueRef::Null => XV::Null,
        ValueRef::Integer(n) if n.unsigned_abs() > 9_007_199_254_740_991 => XV::Text(n.to_string()),
        ValueRef::Integer(n) => XV::Num(n as f64),
        ValueRef::Real(n) => XV::Num(n),
        ValueRef::Text(t) => XV::Text(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Blob(b) => XV::Bytes(b.to_vec()),
    }
}
