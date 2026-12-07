//! Spec mode importer: TS keeps each spec's state in
//! `<home>/specs/<sha256(projectPath)[..16]>/<slug>.json` — the same layout
//! `specs::state_dir` reads — and which chat runs which spec (or which task of
//! it) in `<home>/specs/sessions.json`, which Rust keeps in
//! `spec_session_bindings` instead.
use super::{copy_dir_recursive, table_exists, ImportCtx, ImportReport};
use crate::storage::{platform_win, Result};
use rusqlite::{params, OptionalExtension};
use serde_json::Value;
use std::{fs, path::Path};

/// Copies every per-project state folder under `<source>/specs/`, leaving
/// `sessions.json` to [`run`].
pub(crate) fn stage(
    source_home: Option<&Path>,
    stage_root: &Path,
    report: &mut ImportReport,
) -> Result<()> {
    let Some(sh) = source_home else {
        return Ok(());
    };
    let src = sh.join("specs");
    let Ok(meta) = fs::symlink_metadata(&src) else {
        return Ok(());
    };
    if platform_win::is_symlink_or_reparse(&meta) || !meta.is_dir() {
        return Ok(());
    }
    let mut files = 0usize;
    for entry in fs::read_dir(&src)? {
        let entry = entry?;
        let child = fs::symlink_metadata(entry.path())?;
        if platform_win::is_symlink_or_reparse(&child) || !child.is_dir() {
            continue;
        }
        files += copy_dir_recursive(
            &entry.path(),
            &stage_root.join("specs").join(entry.file_name()),
            false,
        )?;
    }
    if files > 0 {
        report.copied_dirs.push("specs".into());
        report.add_count("spec_state_files", files);
    }
    Ok(())
}

/// Maps `sessions.json` (`{sessionId: {projectPath, slug, taskId?}}`) onto
/// `spec_session_bindings`. A chat is bound under the id Rust stores it by, not
/// its provider's id (Codex thread, agy acp, cursor cli); a binding whose project
/// was not imported is skipped.
pub(crate) fn run(ctx: &ImportCtx<'_>, report: &mut ImportReport) -> Result<()> {
    let Some(sh) = ctx.source_home else {
        return Ok(());
    };
    let path = sh.join("specs").join("sessions.json");
    let Ok(meta) = fs::symlink_metadata(&path) else {
        return Ok(());
    };
    if platform_win::is_symlink_or_reparse(&meta) || !meta.is_file() {
        return Ok(());
    }
    let parsed: Value = match serde_json::from_slice(&fs::read(&path)?) {
        Ok(v) => v,
        Err(e) => {
            report.warn(format!(
                "specs/sessions.json is not valid JSON, no spec bindings imported: {e}"
            ));
            return Ok(());
        }
    };
    let Some(entries) = parsed.as_object() else {
        return Ok(());
    };
    let mut maps = Vec::new();
    for (table, column) in crate::basic::sessions::PROVIDER_ID_MAPS {
        if table_exists(ctx.tx, table)? {
            maps.push((table, column));
        }
    }
    let (mut bound, mut skipped) = (0usize, 0usize);
    for (session, entry) in entries {
        let (Some(project_path), Some(slug)) =
            (entry["projectPath"].as_str(), entry["slug"].as_str())
        else {
            skipped += 1;
            continue;
        };
        let task_id = entry["taskId"].as_str();
        let project: Option<String> = ctx
            .tx
            .query_row(
                "SELECT name FROM projects WHERE path=?1",
                [project_path],
                |r| r.get(0),
            )
            .optional()?;
        let Some(project) = project else {
            skipped += 1;
            continue;
        };
        // The id Rust stores the chat by (`sessionIdAliases`): a provider's own id
        // (Codex thread, agy acp, cursor cli) maps back to its row.
        let mut session_id = session.clone();
        for (table, column) in &maps {
            let row: Option<String> = ctx
                .tx
                .query_row(
                    &format!("SELECT id FROM {table} WHERE {column}=?1"),
                    [session],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(row) = row {
                session_id = row;
                break;
            }
        }
        bound += ctx.tx.execute(
            "INSERT OR IGNORE INTO spec_session_bindings(session_id, project, slug, task_id) VALUES(?1, ?2, ?3, ?4)",
            params![session_id, project, slug, task_id],
        )?;
    }
    report.add_count("spec_session_bindings", bound);
    report.add_skipped("spec_session_bindings", skipped);
    Ok(())
}
