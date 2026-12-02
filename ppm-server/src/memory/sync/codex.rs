use super::{codex_homes, index, Copies, Result};
use rusqlite::{params_from_iter, Connection, OpenFlags};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};
fn newest(home: &Path, names: &[String], prefix: &str) -> Option<PathBuf> {
    names
        .iter()
        .filter_map(|n| {
            Some((
                n.strip_prefix(prefix)?
                    .strip_suffix(".sqlite")?
                    .parse::<u32>()
                    .ok()?,
                n,
            ))
        })
        .max()
        .map(|(_, n)| home.join(n))
}
fn columns(db: &Connection, table: &str) -> rusqlite::Result<HashSet<String>> {
    let mut q = db.prepare("SELECT name FROM pragma_table_info(?)")?;
    let result = q.query_map([table], |r| r.get(0))?.collect();
    result
}
fn load(home: &Path, project: &str, copies: &mut Copies<'_>) -> Result<()> {
    let Ok(entries) = fs::read_dir(home) else {
        return Ok(());
    };
    let names = entries
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .collect::<Vec<_>>();
    let state = newest(home, &names, "state_");
    let mut memories = ["memories_v2_", "memories_"]
        .into_iter()
        .filter_map(|p| newest(home, &names, p))
        .collect::<Vec<_>>();
    let Some(state) = state else {
        if memories.is_empty() {
            return Ok(());
        }
        return Err(format!(
            "{}: no state_*.sqlite to match threads to projects",
            home.display()
        )
        .into());
    };
    let db = Connection::open_with_flags(&state, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    if memories.is_empty() {
        if columns(&db, "stage1_outputs")?.is_empty() {
            return Ok(());
        }
        memories.push(state);
    }
    let cols = columns(&db, "threads")?;
    if !cols.contains("id") || !cols.contains("cwd") {
        return Err("no threads table with id and cwd".into());
    }
    let enabled = if cols.contains("memory_mode") {
        " AND coalesce(memory_mode,'')!='disabled'"
    } else {
        ""
    };
    let mut q = db.prepare(&format!(
        "SELECT id FROM threads WHERE rtrim(replace(cwd,char(92),'/'),'/')=?{enabled}"
    ))?;
    let ids = q
        .query_map([project], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    for path in memories {
        let stage = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let cols = columns(&stage, "stage1_outputs")?;
        if !["thread_id", "raw_memory"]
            .iter()
            .all(|c| cols.contains(*c))
        {
            return Err("no stage1_outputs table with thread_id and raw_memory".into());
        }
        let optional = ["rollout_summary", "rollout_slug", "source_updated_at"]
            .map(|k| if cols.contains(k) { k } else { "NULL" })
            .join(",");
        let order = if cols.contains("generated_at") {
            " ORDER BY generated_at DESC"
        } else {
            ""
        };
        for chunk in ids.chunks(100) {
            let binds = vec!["?"; chunk.len()].join(",");
            let mut q=stage.prepare(&format!("SELECT thread_id,raw_memory,{optional} FROM stage1_outputs WHERE thread_id IN ({binds}){order}"))?;
            let mut rows = q.query(params_from_iter(chunk))?;
            while let Some(row) = rows.next()? {
                let thread: String = row.get(0)?;
                let raw = row.get::<_, Option<String>>(1)?.unwrap_or_default();
                let summary = row.get::<_, Option<String>>(2)?.unwrap_or_default();
                let slug = row.get::<_, Option<String>>(3)?.unwrap_or_default();
                let origin = format!("codex:{thread}");
                let body = if raw.trim().is_empty() {
                    summary.trim()
                } else {
                    raw.trim()
                };
                if body.is_empty() || body.contains('\0') {
                    copies.skipped.push(format!(
                        "{origin}: {}",
                        if body.is_empty() {
                            "no raw_memory or rollout_summary"
                        } else {
                            "binary content"
                        }
                    ));
                    continue;
                }
                let short = thread.chars().take(8).collect::<String>();
                let id = format!("codex-{short}");
                let name = summary
                    .lines()
                    .find_map(|l| {
                        l.strip_prefix('#')?
                            .trim_start_matches('#')
                            .strip_prefix(' ')
                    })
                    .map(|s| s.trim().trim_end_matches('#').trim_end())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(slug.trim());
                let name = if name.is_empty() {
                    format!("Codex thread {short}")
                } else {
                    name.into()
                };
                let record = index::parse(raw.trim(), &id).0;
                let description = record["description"].as_str().unwrap_or("").trim();
                let hash = format!(
                    "{:x}",
                    Sha256::digest(json!([raw, summary, slug]).to_string())
                );
                let updated = row
                    .get::<_, Option<i64>>(4)?
                    .filter(|v| *v > 0)
                    .and_then(|n| jiff::Timestamp::from_second(n).ok())
                    .map(|t| t.to_string());
                copies.put(&id,json!({"name":name,"description":if description.is_empty(){&name}else{description},"type":"project"}),body,&hash,&origin,updated.as_deref().unwrap_or(copies.now))?;
            }
        }
    }
    Ok(())
}
pub(super) fn project(copies: &mut Copies<'_>, project: &str) -> Result<()> {
    let canonical = fs::canonicalize(project)
        .map(|p| crate::platform::strip_windows_verbatim_path(&p))
        .unwrap_or_else(|_| PathBuf::from(project));
    let mut errors = Vec::new();
    for home in codex_homes()? {
        if let Err(e) = load(
            &home,
            canonical.to_string_lossy().trim_end_matches('/'),
            copies,
        ) {
            errors.push(format!("{}: {e}", home.display()));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; ").into())
    }
}
