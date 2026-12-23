//! One spelling of a project's key on Windows (ppm/284).
//!
//! In this database a project's key IS its `projects.path`, letter for letter: every join is `p.path = x.project_key`.
//! TypeScript PPM keys the same rows by `resolve(path)`, lower-cased on Windows (`src/services/project-key.ts`), and the
//! import copies its rows as they are. So on Windows an upgraded install's managers, tasks, journal and rules match no
//! project: they look gone, and setting a manager again makes a second row beside the old one.
//!
//! [`rekey`] moves such rows to the key this database uses, joining them with rows made since. It runs on an import, when
//! the server starts, and when a project is added or moved. Off Windows it does nothing: both products use one spelling.
use crate::api::Failure;
use axum::http::StatusCode;
use rusqlite::{params, Connection, Transaction, TransactionBehavior};
use serde_json::Value;
use std::{collections::BTreeSet, path::PathBuf};

mod rows;
#[cfg(test)]
mod tests;

type R<T> = Result<T, Failure>;

/// `path.win32.resolve` of an absolute path, as text: one separator, no `.`, `..` or trailing one. Unchanged off Windows.
pub(crate) fn resolve(path: &str, windows: bool) -> String {
    if !windows {
        return path.to_owned();
    }
    let path = path.replace('/', "\\");
    let bytes = path.as_bytes();
    let (root, rest) = if let Some(unc) = path.strip_prefix("\\\\") {
        let mut parts = unc.splitn(3, '\\');
        let (server, share) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
        (format!("\\\\{server}\\{share}\\"), parts.next().unwrap_or(""))
    } else if bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\' {
        (path[..3].to_owned(), &path[3..])
    } else {
        (String::new(), path.as_str())
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in rest.split('\\') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    format!("{root}{}", parts.join("\\"))
}

/// The key TypeScript PPM gives a folder: two spellings of one Windows folder fold to the same text.
///
/// Why not one of the folder keys that exist: `schedules::view::folder_key` keeps the case, `chat::internal::folder_key`
/// reads the disk and folds on macOS too, and the CLI's `norm_path` pair folds ASCII letters only (`D:\Đồ Án` would not
/// match). They also go through `std::path`, which reads a Windows path only on Windows, so no test here could cover them.
pub(crate) fn fold(path: &str, windows: bool) -> String {
    if windows { resolve(path, true).to_lowercase() } else { path.to_owned() }
}

/// Tables keyed by a project's folder that keep TypeScript PPM's lower-cased spelling on purpose: a remembered approval
/// is looked up by `remembered_approvals::project_key`, which folds the folder as TS does, so the paired contracts and an
/// install that goes back to TS read the same rows. [`rekey`] never moves them.
pub(crate) const LOWER_CASED_KEY_TABLES: [&str; 3] = ["approval_rules", "approval_rules_removed", "approval_pattern_tallies"];

/// What a [`rekey`] did.
#[derive(Default)]
pub(crate) struct Report {
    /// Old keys moved.
    pub moved: usize,
    /// What the user may want to know, one line each, for the log.
    pub notes: Vec<String>,
    /// Projects whose live manager now has other rules than before: `.ppm/manager.md` has to follow.
    pub new_rules: Vec<String>,
}

/// Moves every row keyed by another spelling of a registered project's folder to that project's key. With `join` off, a
/// project that already has rows under its own key is left alone: joining the two loses the line between them, so it
/// waits for [`repair_at_start`], which takes a snapshot first. Rows of a folder no project is registered at stay.
pub(crate) fn rekey(tx: &Transaction<'_>, windows: bool, join: bool) -> R<Report> {
    let mut report = Report::default();
    if !windows {
        return Ok(report);
    }
    let now = jiff::Timestamp::now().as_millisecond();
    let projects: Vec<String> =
        tx.prepare("SELECT path FROM projects ORDER BY sort_order,rowid")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    for (old, new) in moves(tx, rows::PROJECT_ROWS, &projects, str::to_owned, &mut report.notes)? {
        if join || !holds(tx, rows::PROJECT_ROWS, &new)? {
            rows::move_project(tx, &old, &new, now, &mut report)?;
            report.moved += 1;
        }
    }
    // Remembered approvals are not moved: they keep TypeScript's lower-cased key on purpose
    // ([`LOWER_CASED_KEY_TABLES`]).
    Ok(report)
}

/// [`rekey`] for a project just added or moved, inside the change's own transaction. An error leaves the rows as they were
/// and the change stands: rows of some other project must not keep this one from being saved, and the next start repairs.
pub(crate) fn rekey_after_change(tx: &Transaction<'_>, windows: bool) -> R<()> {
    if !windows {
        return Ok(());
    }
    tx.execute_batch("SAVEPOINT project_keys")?;
    if let Err(e) = rekey(tx, windows, false) {
        tx.execute_batch("ROLLBACK TO project_keys")?;
        log_warn!("projects", "Project keys from an older PPM could not be moved now; tried again at the next start: {}", e.1);
    }
    tx.execute_batch("RELEASE project_keys")?;
    Ok(())
}

/// `(old key, the project's key)` of every key in `tables` that only another spelling of a project's folder explains.
fn moves(tx: &Transaction<'_>, tables: &[rows::Keyed], projects: &[String], key_of: impl Fn(&str) -> String, notes: &mut Vec<String>) -> R<Vec<(String, String)>> {
    let mut held = BTreeSet::new();
    for (table, column, only) in tables {
        let mut q = tx.prepare(&format!("SELECT DISTINCT {column} FROM {table} WHERE {column} IS NOT NULL AND {only}"))?;
        for key in q.query_map([], |r| r.get::<_, String>(0))? {
            held.insert(key?);
        }
    }
    let mut out = Vec::new();
    for old in held {
        if projects.iter().any(|p| key_of(p) == old) {
            continue;
        }
        let folded = fold(&old, true);
        let mut same = projects.iter().filter(|p| fold(p, true) == folded);
        let Some(project) = same.next() else { continue };
        if let Some(other) = same.next() {
            notes.push(format!("{project} and {other} are one folder to Windows: what was kept under {old} went to the first"));
        }
        out.push((old, key_of(project)));
    }
    Ok(out)
}

fn holds(tx: &Transaction<'_>, tables: &[rows::Keyed], key: &str) -> R<bool> {
    for (table, column, only) in tables {
        if tx.prepare(&format!("SELECT 1 FROM {table} WHERE {column}=? AND {only}"))?.exists([key])? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Repairs a database that was imported before keys were moved, at server start. All or nothing: `snapshot` copies the
/// file as it was before the change, and without that copy nothing is changed. It is asked for only once the change is
/// known to work, so an error that comes back at every start does not add a copy each time. Returns [`Report::new_rules`].
pub(crate) fn repair_at_start(db: &Connection, windows: bool, snapshot: impl FnOnce() -> Result<PathBuf, String>) -> Vec<String> {
    if !windows {
        return Vec::new();
    }
    let repair = || -> R<Report> {
        let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
        let report = rekey(&tx, windows, true)?;
        if report.moved > 0 {
            // Another connection reads the file as it stands: this transaction's changes are not in the copy.
            let copy = snapshot().map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, format!("no snapshot could be taken: {e}")))?;
            tx.commit()?;
            log_info!("projects", "{} project key(s) from an older PPM moved to this one's spelling; the database before that: {}", report.moved, copy.display());
        }
        Ok(report)
    };
    match repair() {
        Ok(report) => {
            for note in &report.notes {
                log_warn!("projects", "{note}");
            }
            report.new_rules
        }
        Err(e) => {
            log_error!("projects", "Project keys from an older PPM could not be moved, so nothing was changed; tried again at the next start: {}", e.1);
            Vec::new()
        }
    }
}

/// `name` with "(old)" after it, numbered when `taken` already has that one (names compare without case).
pub(crate) fn old_name(name: &str, taken: &[String]) -> String {
    let free = |n: &String| !taken.iter().any(|t| t.to_lowercase() == n.to_lowercase());
    std::iter::once(format!("{name} (old)")).chain((2..).map(|i| format!("{name} (old {i})"))).find(free).unwrap()
}

/// Rewrites every string (and object key) `to` answers a new text for.
pub(crate) fn rewrite(value: &mut Value, to: &impl Fn(&str) -> Option<String>) {
    match value {
        Value::String(s) => {
            if let Some(new) = to(s) {
                *s = new;
            }
        }
        Value::Array(list) => list.iter_mut().for_each(|v| rewrite(v, to)),
        Value::Object(map) => {
            for (key, mut v) in std::mem::take(map) {
                rewrite(&mut v, to);
                let key = to(&key).unwrap_or(key);
                match map.get_mut(&key) {
                    None => {
                        map.insert(key, v);
                    }
                    // Both spellings were counted: one list of times.
                    Some(Value::Array(have)) => have.extend(v.as_array().cloned().unwrap_or_default()),
                    Some(_) => {}
                }
            }
        }
        _ => {}
    }
}

/// Applies `change` to the JSON of `table.column` in the rows `only` picks (`?1` is `key`), and stores what changed.
pub(crate) fn update_json(tx: &Transaction<'_>, table: &str, column: &str, only: &str, key: &str, change: impl Fn(&mut Value)) -> R<()> {
    let found: Vec<(i64, String)> = tx
        .prepare(&format!("SELECT rowid,{column} FROM {table} WHERE {column} IS NOT NULL AND {only}"))?
        .query_map([key], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (row, raw) in found {
        let Ok(before) = serde_json::from_str::<Value>(&raw) else { continue };
        let mut after = before.clone();
        change(&mut after);
        if after != before {
            tx.execute(&format!("UPDATE {table} SET {column}=? WHERE rowid=?"), params![after.to_string(), row])?;
        }
    }
    Ok(())
}
