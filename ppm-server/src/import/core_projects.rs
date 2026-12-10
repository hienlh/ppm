//! Core project importer: `projects`, `project_settings`, `workspace`,
//! `project_tags`, `slash_recents`, `approval_rules`, `approval_pattern_tallies`,
//! `themes`, `extensions` (`extension_catalog` enabled flags) and `extension_storage`
//! (`extension_state`, what an extension saved through `context.globalState`/`workspaceState`).
use super::{column_exists, table_exists, ImportCtx, ImportReport};
use crate::storage::Result;
use rusqlite::params;
use serde_json::{json, Value};
use std::collections::HashMap;

fn valid_avatar_name(raw: Option<String>) -> Option<String> {
    raw.filter(|s| {
        s.strip_suffix(".webp")
            .is_some_and(|v| v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit()))
    })
}

pub(crate) fn run(ctx: &ImportCtx<'_>, report: &mut ImportReport) -> Result<()> {
    let mut path_to_name: HashMap<String, String> = HashMap::new();
    let mut default_tags: Vec<(String, i64)> = Vec::new();

    // 1. projects (+ project_settings extra JSON)
    if table_exists(ctx.source, "projects")? {
        let has_color = column_exists(ctx.source, "projects", "color")?;
        let has_image = column_exists(ctx.source, "projects", "image")?;
        let has_settings = column_exists(ctx.source, "projects", "settings")?;
        let has_default_tag = column_exists(ctx.source, "projects", "default_tag_id")?;
        let sql = format!(
            "SELECT name, path, sort_order, {}, {}, {}, {} FROM projects ORDER BY sort_order, id",
            if has_color { "color" } else { "NULL" },
            if has_image { "image" } else { "NULL" },
            if has_settings { "settings" } else { "NULL" },
            if has_default_tag { "default_tag_id" } else { "NULL" },
        );
        let mut stmt = ctx.source.prepare(&sql)?;
        let mut rows = stmt.query([])?;
        let mut count = 0usize;
        let mut extra_count = 0usize;
        while let Some(r) = rows.next()? {
            let name: String = r.get(0)?;
            let path: String = r.get(1)?;
            let sort_order: i64 = r.get::<_, Option<i64>>(2)?.unwrap_or(0);
            let color: Option<String> = r.get(3)?;
            let image = valid_avatar_name(r.get(4)?);
            let raw_settings: Option<String> = r.get(5)?;
            let default_tag_id: Option<i64> = r.get(6)?;

            let mut parsed: Value = raw_settings
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or_else(|| json!({}));

            let filters_str = if let Some(obj) = parsed.as_object_mut() {
                obj.remove("files").map(|v| v.to_string())
            } else {
                None
            };

            ctx.tx.execute(
                "INSERT INTO projects(name, path, sort_order, color, image, filters) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
                params![name, path, sort_order, color, image, filters_str],
            )?;

            if parsed.as_object().is_some_and(|m| !m.is_empty()) {
                ctx.tx.execute(
                    "INSERT INTO project_settings(name, extra) VALUES(?1, ?2) ON CONFLICT(name) DO UPDATE SET extra=excluded.extra",
                    params![name, parsed.to_string()],
                )?;
                extra_count += 1;
            }

            if let Some(tid) = default_tag_id {
                default_tags.push((name.clone(), tid));
            }
            path_to_name.insert(path, name);
            count += 1;
        }
        report.add_count("projects", count);
        report.add_count("project_settings", extra_count);
    }

    // 2. workspace_state -> workspace (preserve full layout_json without stripping tab metadata)
    if table_exists(ctx.source, "workspace_state")? {
        let mut stmt = ctx
            .source
            .prepare("SELECT project_name, layout_json, updated_at FROM workspace_state")?;
        let mut rows = stmt.query([])?;
        let mut count = 0usize;
        let mut orphan = 0usize;
        while let Some(r) = rows.next()? {
            let project_name: String = r.get(0)?;
            let raw_layout: String = r.get(1)?;
            let updated_at: String = r.get(2)?;
            let parsed: Value = serde_json::from_str(&raw_layout)?;
            let inserted = ctx.tx.execute(
                "INSERT OR REPLACE INTO workspace(project, layout, updated) SELECT name, ?2, ?3 FROM projects WHERE name=?1",
                params![project_name, parsed.to_string(), updated_at],
            )?;
            if inserted > 0 {
                count += inserted;
            } else {
                orphan += 1;
            }
        }
        report.add_count("workspace", count);
        report.add_skipped("orphan_workspace_state", orphan);
    }

    // 3. project_tags (preserve exact tag IDs for session_tags & projects.default_tag_id)
    if table_exists(ctx.source, "project_tags")? {
        let mut stmt = ctx.source.prepare(
            "SELECT id, project_path, name, color, sort_order FROM project_tags ORDER BY sort_order, id",
        )?;
        let mut rows = stmt.query([])?;
        let mut count = 0usize;
        let mut orphan = 0usize;
        let mut max_id = 0i64;
        while let Some(r) = rows.next()? {
            let id: i64 = r.get(0)?;
            let project_path: String = r.get(1)?;
            let name: String = r.get(2)?;
            let color: String = r.get(3)?;
            let sort_order: i64 = r.get::<_, Option<i64>>(4)?.unwrap_or(0);

            let Some(project_name) = path_to_name.get(&project_path) else {
                orphan += 1;
                continue;
            };
            let inserted = ctx.tx.execute(
                "INSERT OR IGNORE INTO project_tags(id, project, name, color, position) VALUES(?1, ?2, ?3, ?4, ?5)",
                params![id, project_name, name, color, sort_order],
            )?;
            if inserted > 0 {
                max_id = max_id.max(id);
                count += inserted;
            }
        }
        if max_id > 0 {
            if ctx
                .tx
                .execute(
                    "UPDATE sqlite_sequence SET seq=max(seq, ?1) WHERE name='project_tags'",
                    [max_id],
                )?
                == 0
            {
                ctx.tx.execute(
                    "INSERT INTO sqlite_sequence(name, seq) VALUES('project_tags', ?1)",
                    [max_id],
                )?;
            }
        }
        report.add_count("project_tags", count);
        report.add_skipped("orphan_project_tags", orphan);
    }

    // Wire projects.default_tag_id now that project_tags are populated.
    for (project_name, tag_id) in default_tags {
        ctx.tx.execute(
            "UPDATE projects SET default_tag_id=?1 WHERE name=?2 AND EXISTS(SELECT 1 FROM project_tags WHERE id=?1 AND project=?2)",
            params![tag_id, project_name],
        )?;
    }

    // 4. slash_recents (TS PK is (project_path, item_name, item_type); Rust PK is (project, name))
    if table_exists(ctx.source, "slash_recents")? {
        let mut stmt = ctx
            .source
            .prepare("SELECT project_path, item_name, used_at FROM slash_recents")?;
        let mut rows = stmt.query([])?;
        let mut count = 0usize;
        let mut orphan = 0usize;
        while let Some(r) = rows.next()? {
            let project_path: String = r.get(0)?;
            let item_name: String = r.get(1)?;
            let used_at: i64 = r.get(2)?;
            let Some(project_name) = path_to_name.get(&project_path) else {
                orphan += 1;
                continue;
            };
            ctx.tx.execute(
                "INSERT INTO slash_recents(project, name, used) VALUES(?1, ?2, ?3) ON CONFLICT(project, name) DO UPDATE SET used=max(used, excluded.used)",
                params![project_name, item_name, used_at],
            )?;
            count += 1;
        }
        report.add_count("slash_recents", count);
        report.add_skipped("orphan_slash_recents", orphan);
    }

    // 5. approval_rules
    if table_exists(ctx.source, "approval_rules")? {
        let mut stmt = ctx.source.prepare(
            "SELECT id, project_key, project_name, kind, pattern, label, created_at, created_via, last_used_at, use_count FROM approval_rules",
        )?;
        let mut rows = stmt.query([])?;
        let mut count = 0usize;
        while let Some(r) = rows.next()? {
            ctx.tx.execute(
                "INSERT OR REPLACE INTO approval_rules(id, project_key, project_name, kind, pattern, label, created_at, created_via, last_used_at, use_count)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, i64>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, Option<i64>>(8)?,
                    r.get::<_, i64>(9)?,
                ],
            )?;
            count += 1;
        }
        report.add_count("approval_rules", count);
    }

    // 6. approval_pattern_tallies
    if table_exists(ctx.source, "approval_pattern_tallies")? {
        let mut stmt = ctx.source.prepare(
            "SELECT project_key, kind, pattern, approvals, last_at FROM approval_pattern_tallies",
        )?;
        let mut rows = stmt.query([])?;
        let mut count = 0usize;
        while let Some(r) = rows.next()? {
            ctx.tx.execute(
                "INSERT OR REPLACE INTO approval_pattern_tallies(project_key, kind, pattern, approvals, last_at)
                 VALUES(?1, ?2, ?3, ?4, ?5)",
                params![
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                ],
            )?;
            count += 1;
        }
        report.add_count("approval_pattern_tallies", count);
    }

    // 7. themes
    if table_exists(ctx.source, "themes")? {
        let mut stmt = ctx.source.prepare(
            "SELECT id, name, mode, source, data_json, created_at, updated_at FROM themes",
        )?;
        let mut rows = stmt.query([])?;
        let mut count = 0usize;
        while let Some(r) = rows.next()? {
            ctx.tx.execute(
                "INSERT OR REPLACE INTO themes(id, name, mode, source, data_json, created_at, updated_at)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, i64>(6)?,
                ],
            )?;
            count += 1;
        }
        report.add_count("themes", count);
    }

    // 8. extensions -> seed built-in catalog and apply enabled state from TS extensions
    crate::extensions::catalog::seed(ctx.tx)?;
    if table_exists(ctx.source, "extensions")? {
        let mut stmt = ctx
            .source
            .prepare("SELECT id, enabled, manifest FROM extensions")?;
        let mut rows = stmt.query([])?;
        let mut count = 0usize;
        while let Some(r) = rows.next()? {
            let id: String = r.get(0)?;
            let enabled: i64 = r.get::<_, Option<i64>>(1)?.unwrap_or(1);
            let manifest: Option<String> = r.get(2)?;
            let updated = ctx.tx.execute(
                "UPDATE extension_catalog SET enabled=?1 WHERE id=?2",
                params![enabled, id],
            )?;
            if updated > 0 {
                count += 1;
            } else if let Some(m) = manifest.filter(|s| serde_json::from_str::<Value>(s).is_ok()) {
                // Non-bundled user extension installed under <dest_home>/extensions/node_modules/<id>
                let folder = ctx
                    .dest_home
                    .join("extensions")
                    .join("node_modules")
                    .join(&id);
                ctx.tx.execute(
                    "INSERT OR REPLACE INTO extension_catalog(id, folder, manifest, enabled) VALUES(?1, ?2, ?3, ?4)",
                    params![id, folder.to_string_lossy().as_ref(), m, enabled],
                )?;
                count += 1;
            }
        }
        report.add_count("extensions", count);
    }

    // 9. extension_storage -> extension_state (same columns; `ext_id` is `id` here). A row whose
    //    extension did not reach the catalog has nothing to belong to and is skipped, said so.
    if table_exists(ctx.source, "extension_storage")? {
        let mut stmt = ctx
            .source
            .prepare("SELECT ext_id, scope, key, value FROM extension_storage")?;
        let mut rows = stmt.query([])?;
        let (mut count, mut orphans) = (0usize, 0usize);
        while let Some(r) = rows.next()? {
            let id: String = r.get(0)?;
            let known: bool = ctx.tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM extension_catalog WHERE id=?1)",
                [&id],
                |row| row.get(0),
            )?;
            if !known {
                orphans += 1;
                continue;
            }
            ctx.tx.execute(
                "INSERT OR REPLACE INTO extension_state(id, scope, key, value) VALUES(?1, ?2, ?3, ?4)",
                params![id, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<String>>(3)?],
            )?;
            count += 1;
        }
        report.add_count("extension_state", count);
        report.add_skipped("extension_storage", orphans);
        if orphans > 0 {
            report.warn(format!(
                "{orphans} extension storage value(s) belong to no installed extension and were not imported"
            ));
        }
    }

    Ok(())
}
