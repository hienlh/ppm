//! Extended snapshot importers for the 10 cutover families.
pub(crate) mod journal;
pub(crate) mod manager;
pub(crate) mod org;
pub(crate) mod schedules;
pub(crate) mod tasks;

use crate::{
    import::{ImportCtx, ImportReport},
    storage::Result,
};
use rusqlite::{types::Value as SqlValue, Connection};
use std::{collections::HashSet, path::Path};

pub(crate) fn stage_files(
    _source_home: Option<&Path>,
    _stage_root: &Path,
    _report: &mut ImportReport,
) -> Result<()> {
    Ok(())
}

pub(crate) fn run(ctx: &ImportCtx<'_>, report: &mut ImportReport) -> Result<()> {
    let s = schedules::import_db(ctx.source, ctx.tx)?;
    report.add_count("schedules", s.schedules);
    report.add_count("schedule_runs", s.runs);
    report.add_count("schedule_chats", s.chats);
    report.add_count("schedule_ai_turns", s.ai_turns);
    report.add_count("schedule_runtime", s.runtime);
    let t = tasks::import_db(ctx.source, ctx.tx)?;
    report.add_count("task_projects", t.projects);
    report.add_count("task_statuses", t.statuses);
    report.add_count("task_members", t.members);
    report.add_count("task_field_defs", t.field_defs);
    report.add_count("tasks", t.tasks);
    report.add_count("task_links", t.links);
    report.add_count("task_link_state", t.link_state);
    report.add_count("task_child_checks", t.child_checks);
    report.add_count("task_history", t.history);
    report.add_count("task_settings", t.settings);
    let j = journal::import_db(ctx.source, ctx.tx)?;
    report.add_count("journal_pages", j.pages);
    report.add_count("journal_history", j.history);
    report.add_count("journal_runs", j.runs);
    let o = org::import_db(ctx.source, ctx.tx)?;
    report.add_count("org_departments", o.departments);
    report.add_count("org_members", o.members);
    report.add_count("org_rules", o.rules);
    report.add_count("org_rules_history", o.rules_history);
    report.add_count("org_settings", o.settings);
    let m = manager::import_db(ctx.source, ctx.tx)?;
    report.add_count("manager_chats", m.chats);
    report.add_count("manager_approvals", m.approvals);
    report.add_count("manager_project_settings", m.project_settings);
    Ok(())
}

pub(crate) fn table_exists(conn: &Connection, table: &str) -> Result<bool> {
    let exists: i64 = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        [table],
        |r| r.get(0),
    )?;
    Ok(exists != 0)
}

pub(crate) fn table_columns(conn: &Connection, table: &str) -> Result<HashSet<String>> {
    debug_assert!(
        table.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
        "table name must be a static SQL identifier"
    );
    let mut stmt = conn.prepare(&format!("PRAGMA table_info(\"{table}\")"))?;
    let mut rows = stmt.query([])?;
    let mut cols = HashSet::new();
    while let Some(r) = rows.next()? {
        cols.insert(r.get::<_, String>(1)?);
    }
    Ok(cols)
}

/// Copies rows from `src.<table>` into `tx.<table>` by explicit column name intersection.
///
/// - Missing source table -> `Ok(0)` (supports older snapshots).
/// - Extra source-only columns are ignored; missing optional columns fall back to Rust DDL defaults.
/// - Values travel as raw `rusqlite::types::Value` (preserving TEXT/INTEGER/REAL/BLOB/NULL verbatim).
pub(crate) fn copy_table(
    src: &Connection,
    tx: &Connection,
    table: &str,
    dest_cols: &[&str],
) -> Result<usize> {
    if !table_exists(src, table)? {
        return Ok(0);
    }
    let src_cols = table_columns(src, table)?;
    let present: Vec<&str> = dest_cols
        .iter()
        .copied()
        .filter(|c| src_cols.contains(*c))
        .collect();
    if present.is_empty() {
        return Ok(0);
    }
    let col_list = present.join(", ");
    let placeholders = (1..=present.len())
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let select_sql = format!("SELECT {col_list} FROM \"{table}\"");
    let insert_sql = format!("INSERT INTO \"{table}\" ({col_list}) VALUES ({placeholders})");
    let mut select = src.prepare(&select_sql)?;
    let mut insert = tx.prepare(&insert_sql)?;
    let mut rows = select.query([])?;
    let mut count = 0usize;
    let mut values = Vec::with_capacity(present.len());
    while let Some(r) = rows.next()? {
        values.clear();
        for i in 0..present.len() {
            values.push(r.get::<_, SqlValue>(i)?);
        }
        insert.execute(rusqlite::params_from_iter(values.iter()))?;
        count += 1;
    }
    Ok(count)
}

/// Copies named JSON/text rows verbatim from TS `config` into Rust `settings` without logging values.
pub(crate) fn copy_config_keys(
    src: &Connection,
    tx: &Connection,
    keys: &[&str],
) -> Result<usize> {
    if !table_exists(src, "config")? {
        return Ok(0);
    }
    let mut select = src.prepare("SELECT value FROM config WHERE key=?1")?;
    let mut upsert = tx.prepare(
        "INSERT INTO settings(key, value) VALUES(?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
    )?;
    let mut count = 0usize;
    for &key in keys {
        let mut rows = select.query([key])?;
        if let Some(r) = rows.next()? {
            let raw: String = r.get(0)?;
            upsert.execute(rusqlite::params![key, raw])?;
            count += 1;
        }
    }
    Ok(count)
}

#[cfg(test)]
use std::io::{Read, Write};
#[cfg(test)]
/// Copies a secret/key file from `src_path` to `dst_path` with 0600/private permissions if present.
///
/// - Refuses symlinks/reparse points on both source and destination.
/// - Skips silently if a regular `dst_path` already exists.
/// - Writes atomically via a private temp file + `sync_all` + rename.
pub(crate) fn copy_private_file(
    src_path: &Path,
    dst_path: &Path,
    max_bytes: u64,
    validate: impl FnOnce(&[u8]) -> Result<()>,
) -> Result<bool> {
    match std::fs::symlink_metadata(dst_path) {
        Ok(dst_meta) => {
            if crate::storage::platform_win::is_symlink_or_reparse(&dst_meta) {
                return Err(
                    format!("refusing symlinked destination {}", dst_path.display()).into(),
                );
            }
            return Ok(false);
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let meta = match std::fs::symlink_metadata(src_path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    if crate::storage::platform_win::is_symlink_or_reparse(&meta) || !meta.is_file() {
        return Err(format!("refusing non-regular file {}", src_path.display()).into());
    }
    if meta.len() > max_bytes {
        return Err(format!("source file {} exceeds size limit", src_path.display()).into());
    }
    let file = crate::platform::open_regular_nofollow(src_path)?;
    let mut buf = Vec::with_capacity(meta.len() as usize);
    file.take(max_bytes + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > max_bytes {
        return Err(format!("source file {} exceeds size limit", src_path.display()).into());
    }
    validate(&buf)?;

    if let Some(parent) = dst_path.parent() {
        crate::storage::platform_win::create_private_dir_all(parent)?;
    }
    let file_name = dst_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("key");
    let tmp = dst_path.with_file_name(format!(".{file_name}.{}.tmp", uuid::Uuid::new_v4()));
    let wrote = crate::storage::platform_win::open_private_create_new(&tmp)
        .and_then(|mut f| f.write_all(&buf).and_then(|_| f.sync_all()));
    if let Err(e) = wrote {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    if let Err(e) = std::fs::rename(&tmp, dst_path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(true)
}

