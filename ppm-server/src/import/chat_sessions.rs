//! Chat sessions importer: maps TS `session_metadata` (including `migrated_to`
//! alias folding), `session_titles`, `session_pins`, `session_branches`,
//! `chat_drafts`, `session_archive`, and `session_bookmarks` into Rust's chat
//! tables without duplicating migrated threads or leaking orphaned projects into
//! `__assistant__`.
use super::{column_exists, table_exists, ImportCtx, ImportReport};
use crate::storage::Result;
use rusqlite::params;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone)]
struct MetaRow {
    session_id: String,
    project_name: Option<String>,
    project_path: Option<String>,
    created_at: String,
    tag_id: Option<i64>,
    unread_count: i64,
    unread_type: Option<String>,
    provider_id: Option<String>,
    codex_account_id: Option<String>,
    account_id: Option<String>,
    migrated_to: Option<String>,
    design_slug: Option<String>,
    permission_mode: Option<String>,
    spawned_by: Option<String>,
    assistant: bool,
    /// TS `thinking_budget`: the chat's own thinking pick (-1 on, 0 off).
    thinking_budget: Option<i64>,
    /// TS `model` / `effort`: the chat's own model and effort picks.
    model: Option<String>,
    effort: Option<String>,
}

/// Normalizes SQLite `YYYY-MM-DD HH:MM:SS` UTC timestamps into ISO-8601
/// `YYYY-MM-DDTHH:MM:SS.000Z` to match Rust's `chat_sessions.created` format.
fn normalize_created_at(raw: Option<String>) -> String {
    let Some(s) = raw.map(|v| v.trim().to_string()).filter(|v| !v.is_empty()) else {
        return "1970-01-01T00:00:00.000Z".into();
    };
    if s.len() == 19 && s.as_bytes()[10] == b' ' {
        format!("{}T{}.000Z", &s[..10], &s[11..])
    } else {
        s
    }
}

fn canonical_provider(raw: Option<&str>) -> &str {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some("codex") => "codex",
        Some("antigravity") => "antigravity",
        Some("cursor") => "cursor",
        Some("mock") => "mock",
        Some("claude") | None => "claude",
        Some(other) => other,
    }
}

pub(crate) fn run(ctx: &ImportCtx<'_>, report: &mut ImportReport) -> Result<()> {
    // Build known project maps from destination `projects` (already imported by core_projects).
    let mut known_projects: HashSet<String> = HashSet::new();
    let mut path_to_project: HashMap<String, String> = HashMap::new();
    let mut project_to_path: HashMap<String, String> = HashMap::new();
    {
        let mut stmt = ctx.tx.prepare("SELECT name, path FROM projects")?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let name: String = r.get(0)?;
            let path: String = r.get(1)?;
            known_projects.insert(name.clone());
            project_to_path.insert(name.clone(), path.clone());
            path_to_project.insert(path, name);
        }
    }

    // Build known tag set (tag_id -> project_name) from destination `project_tags`.
    let mut tag_to_project: HashMap<i64, String> = HashMap::new();
    {
        let mut stmt = ctx.tx.prepare("SELECT id, project FROM project_tags")?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            tag_to_project.insert(r.get(0)?, r.get(1)?);
        }
    }

    // Preload TS session_titles so we can both populate `session_titles` AND
    // give `chat_sessions.title` the real title.
    let mut ts_titles: HashMap<String, String> = HashMap::new();
    if table_exists(ctx.source, "session_titles")? {
        let mut stmt = ctx
            .source
            .prepare("SELECT session_id, title FROM session_titles")?;
        let mut rows = stmt.query([])?;
        let mut count = 0usize;
        while let Some(r) = rows.next()? {
            let sid: String = r.get(0)?;
            let title: String = r.get(1)?;
            ctx.tx.execute(
                "INSERT OR REPLACE INTO session_titles(session_id, title) VALUES(?1, ?2)",
                params![sid, title],
            )?;
            ts_titles.insert(sid, title);
            count += 1;
        }
        report.add_count("session_titles", count);
    }

    // 1. session_metadata -> chat_sessions + provider/alias/child tables
    if table_exists(ctx.source, "session_metadata")? {
        let col = |name: &str| -> Result<String> {
            Ok(if column_exists(ctx.source, "session_metadata", name)? {
                name.to_string()
            } else {
                "NULL".to_string()
            })
        };
        let sql = format!(
            "SELECT session_id, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {} FROM session_metadata ORDER BY rowid",
            col("project_name")?,
            col("project_path")?,
            col("created_at")?,
            col("tag_id")?,
            col("unread_count")?,
            col("unread_type")?,
            col("provider_id")?,
            col("codex_account_id")?,
            col("account_id")?,
            col("migrated_to")?,
            col("design_slug")?,
            col("permission_mode")?,
            col("spawned_by")?,
            col("assistant")?,
            col("thinking_budget")?,
            col("model")?,
            col("effort")?,
        );
        let mut stmt = ctx.source.prepare(&sql)?;
        let mut rows = stmt.query([])?;
        let mut all_rows: Vec<MetaRow> = Vec::new();
        while let Some(r) = rows.next()? {
            let assistant_int: i64 = r.get::<_, Option<i64>>(14)?.unwrap_or(0);
            all_rows.push(MetaRow {
                session_id: r.get(0)?,
                project_name: r.get(1)?,
                project_path: r.get(2)?,
                created_at: normalize_created_at(r.get(3)?),
                tag_id: r.get(4)?,
                unread_count: r.get::<_, Option<i64>>(5)?.unwrap_or(0),
                unread_type: r.get(6)?,
                provider_id: r.get(7)?,
                codex_account_id: r.get(8)?,
                account_id: r.get(9)?,
                migrated_to: r.get::<_, Option<String>>(10)?.filter(|s| !s.is_empty()),
                design_slug: r.get::<_, Option<String>>(11)?.filter(|s| !s.is_empty()),
                permission_mode: r.get::<_, Option<String>>(12)?.filter(|s| !s.is_empty()),
                spawned_by: r.get::<_, Option<String>>(13)?.filter(|s| !s.is_empty()),
                assistant: assistant_int != 0,
                thinking_budget: r.get(15)?,
                model: r.get::<_, Option<String>>(16)?.filter(|s| !s.is_empty()),
                effort: r.get::<_, Option<String>>(17)?.filter(|s| !s.is_empty()),
            });
        }

        // Index by session_id and fold `migrated_to` chains (`old -> live`).
        let mut by_id: HashMap<String, usize> = HashMap::new();
        for (idx, row) in all_rows.iter().enumerate() {
            by_id.insert(row.session_id.clone(), idx);
        }

        // Map live_id -> original row_id (first alias pointing to it) so each migrated
        // pair becomes ONE `chat_sessions` row with provider alias mapping.
        let mut live_to_orig: HashMap<String, String> = HashMap::new();
        let mut alias_to_live: HashMap<String, String> = HashMap::new();
        let mut folded_old_ids: HashSet<String> = HashSet::new();
        for row in &all_rows {
            if let Some(ref target) = row.migrated_to {
                // Follow chain safely (max 8 hops).
                let mut cur = target.clone();
                for _ in 0..8 {
                    if let Some(&idx) = by_id.get(&cur) {
                        if let Some(ref next) = all_rows[idx].migrated_to {
                            if next != &cur {
                                cur = next.clone();
                                continue;
                            }
                        }
                    }
                    break;
                }
                if cur != row.session_id {
                    alias_to_live.insert(row.session_id.clone(), cur.clone());
                    live_to_orig.entry(cur).or_insert_with(|| row.session_id.clone());
                    folded_old_ids.insert(row.session_id.clone());
                }
            }
        }

        // Helper: resolve project name (or None for __assistant__, or Err(()) for orphan deleted project).
        let resolve_project = |primary: &MetaRow, fallback: Option<&MetaRow>| -> std::result::Result<Option<String>, ()> {
            let is_asst = primary.assistant
                || primary.project_name.as_deref() == Some("__assistant__")
                || fallback.is_some_and(|f| f.assistant || f.project_name.as_deref() == Some("__assistant__"));
            if is_asst {
                return Ok(None);
            }
            for cand in [Some(primary), fallback].into_iter().flatten() {
                if let Some(ref name) = cand.project_name {
                    if known_projects.contains(name) {
                        return Ok(Some(name.clone()));
                    }
                }
                if let Some(ref path) = cand.project_path {
                    if let Some(name) = path_to_project.get(path) {
                        return Ok(Some(name.clone()));
                    }
                }
            }
            Err(())
        };

        // Track live_id -> row_id for resolving `spawned_by` parents cleanly.
        let mut live_to_row_id: HashMap<String, String> = HashMap::new();
        let mut pending_spawns: Vec<(String, String)> = Vec::new();
        let mut sessions_count = 0usize;
        let mut orphan_count = 0usize;
        let mut perm_count = 0usize;
        let mut thinking_count = 0usize;
        let mut picks_count = 0usize;
        let mut design_count = 0usize;
        let mut tag_count = 0usize;
        let mut unread_count_total = 0usize;
        let mut acct_bind_count = 0usize;
        let mut codex_rollouts: Option<HashMap<String, std::path::PathBuf>> = None;
        let mut ag_brain_dirs: Option<Vec<std::path::PathBuf>> = None;

        for row in &all_rows {
            // Skip source alias rows whose live target exists; they get folded onto the target below.
            if folded_old_ids.contains(&row.session_id) {
                if let Some(ref target) = row.migrated_to {
                    if by_id.contains_key(target) {
                        continue;
                    }
                }
            }

            let orig = live_to_orig
                .get(&row.session_id)
                .and_then(|oid| by_id.get(oid))
                .map(|&idx| &all_rows[idx]);

            let Ok(project) = resolve_project(row, orig) else {
                orphan_count += 1;
                continue;
            };

            let provider = canonical_provider(
                row.provider_id
                    .as_deref()
                    .or_else(|| orig.and_then(|o| o.provider_id.as_deref())),
            );
            let has_mapping_table = matches!(provider, "codex" | "antigravity" | "cursor");

            // Mapped providers (`codex`, `antigravity`, `cursor`) keep `orig` as `row_id` and
            // store `orig -> live` in their provider mapping table.
            // Unmapped providers (especially `claude`) have no provider mapping table, so their
            // `chat_sessions.id` must preserve `live_id` across import, list, transcript lookup,
            // and Assistant main resolution.
            let (row_id, live_id) = if let Some(o) = orig {
                if has_mapping_table {
                    (o.session_id.clone(), row.session_id.clone())
                } else {
                    (row.session_id.clone(), row.session_id.clone())
                }
            } else if let Some(ref target) = row.migrated_to {
                if has_mapping_table {
                    (row.session_id.clone(), target.clone())
                } else {
                    (target.clone(), target.clone())
                }
            } else {
                (row.session_id.clone(), row.session_id.clone())
            };

            // Title precedence (matches TS): ts_titles[live_id] → on-disk transcript/rollout title
            // → provider default. Never `last_known_title`, never the pre-migration `orig` title.
            let explicit_title = ts_titles
                .get(&live_id)
                .map(|s| crate::chat::sessions::session_title_without_context(s))
                .filter(|s| !s.trim().is_empty());

            let title = if let Some(t) = explicit_title {
                t
            } else {
                let disk = match provider {
                    "codex" => {
                        let rollouts = codex_rollouts.get_or_insert_with(|| {
                            crate::chat::rollout::index_all_rollouts(ctx.work_home)
                        });
                        rollouts
                            .get(&live_id)
                            .and_then(|p| crate::chat::rollout::read_rollout_title(p))
                    }
                    "antigravity" => {
                        let dirs = ag_brain_dirs.get_or_insert_with(|| {
                            crate::antigravity::connection::resolve_paths(None, Some(ctx.work_home))
                                .brain_dirs
                        });
                        crate::antigravity::history::extract_session_title_from_dirs(dirs, &live_id)
                    }
                    "claude" => {
                        let mut candidates: Vec<String> = Vec::new();
                        match project.as_deref() {
                            None => {
                                if let Some(ref p) = row.project_path {
                                    candidates.push(p.clone());
                                }
                                if let Some(p) = orig.and_then(|o| o.project_path.as_ref()) {
                                    candidates.push(p.clone());
                                }
                                if let Some(sh) = ctx.source_home {
                                    candidates.push(
                                        crate::api::assistant_work_dir(sh)
                                            .to_string_lossy()
                                            .into_owned(),
                                    );
                                }
                                candidates.push(
                                    crate::api::assistant_work_dir(ctx.dest_home)
                                        .to_string_lossy()
                                        .into_owned(),
                                );
                            }
                            Some(pname) => {
                                if let Some(p) = project_to_path.get(pname) {
                                    candidates.push(p.clone());
                                }
                                if let Some(ref p) = row.project_path {
                                    candidates.push(p.clone());
                                }
                                if let Some(p) = orig.and_then(|o| o.project_path.as_ref()) {
                                    candidates.push(p.clone());
                                }
                            }
                        }
                        candidates
                            .iter()
                            .filter_map(|p| Some((p, crate::chat::history::transcript_path(p, &live_id).ok()?)))
                            .find(|(_, f)| f.is_file())
                            .and_then(|(p, f)| crate::chat::history::claude_transcript_title(Some(p), &f))
                    }
                    _ => None,
                };
                disk.map(|s| crate::chat::sessions::session_title_without_context(&s))
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| match provider {
                        "codex" => "Codex session".into(),
                        "antigravity" => crate::chat::sessions::antigravity_default_title(&live_id),
                        "claude" => "Chat".into(),
                        _ => "New Chat".into(),
                    })
            };

            let created = orig
                .map(|o| o.created_at.clone())
                .filter(|s| s != "1970-01-01T00:00:00.000Z")
                .unwrap_or_else(|| row.created_at.clone());

            ctx.tx.execute(
                "INSERT OR IGNORE INTO chat_sessions(id, project, title, created) VALUES(?1, ?2, ?3, ?4)",
                params![row_id, project, title, created],
            )?;
            // Preserve the historical backing directory for imported `__assistant__` sessions
            // so Claude `.jsonl` directories and copied Codex rollout `cwd`s remain resolvable
            // when `dest_home` differs from `source_home`.
            if project.is_none() {
                let backing = row
                    .project_path
                    .as_deref()
                    .filter(|p| !p.trim().is_empty())
                    .or_else(|| {
                        orig.and_then(|o| o.project_path.as_deref())
                            .filter(|p| !p.trim().is_empty())
                    })
                    .map(str::to_owned)
                    .or_else(|| {
                        ctx.source_home.map(|sh| {
                            crate::api::assistant_work_dir(sh)
                                .to_string_lossy()
                                .into_owned()
                        })
                    });
                if let Some(bp) = backing {
                    ctx.tx.execute(
                        "INSERT OR REPLACE INTO chat_session_backing_paths(id, path) VALUES(?1, ?2)",
                        params![row_id, bp],
                    )?;
                }
            }
            live_to_row_id.insert(live_id.clone(), row_id.clone());
            live_to_row_id
                .entry(row.session_id.clone())
                .or_insert_with(|| row_id.clone());
            if let Some(o) = orig {
                live_to_row_id
                    .entry(o.session_id.clone())
                    .or_insert_with(|| row_id.clone());
            }
            sessions_count += 1;

            // Provider mapping tables (matches `chat/sessions.rs` and `basic/sessions.rs`)
            match provider {
                "codex" => {
                    ctx.tx.execute(
                        "INSERT OR IGNORE INTO codex_sessions(id, thread_id) VALUES(?1, ?2)",
                        params![row_id, live_id],
                    )?;
                }
                "antigravity" => {
                    ctx.tx.execute(
                        "INSERT OR REPLACE INTO other_chat_providers(id, provider) VALUES(?1, 'antigravity')",
                        [&row_id],
                    )?;
                    ctx.tx.execute(
                        "INSERT OR IGNORE INTO antigravity_sessions(id, acp_id) VALUES(?1, ?2)",
                        params![row_id, live_id],
                    )?;
                }
                "cursor" => {
                    ctx.tx.execute(
                        "INSERT OR REPLACE INTO other_chat_providers(id, provider) VALUES(?1, 'cursor')",
                        [&row_id],
                    )?;
                    ctx.tx.execute(
                        "INSERT OR IGNORE INTO cursor_sessions(id, cli_id) VALUES(?1, ?2)",
                        params![row_id, live_id],
                    )?;
                }
                "claude" => {}
                other => {
                    ctx.tx.execute(
                        "INSERT OR REPLACE INTO other_chat_providers(id, provider) VALUES(?1, ?2)",
                        params![row_id, other],
                    )?;
                }
            }

            // Permission mode (FK -> chat_sessions.id = row_id)
            if let Some(mode) = row
                .permission_mode
                .as_deref()
                .or_else(|| orig.and_then(|o| o.permission_mode.as_deref()))
            {
                ctx.tx.execute(
                    "INSERT OR REPLACE INTO chat_permission_modes(id, mode) VALUES(?1, ?2)",
                    params![row_id, mode],
                )?;
                perm_count += 1;
            }

            // The chat's thinking pick (FK -> chat_sessions.id = row_id); TS's migration copy keeps the live row's first.
            if let Some(budget) = row.thinking_budget.or_else(|| orig.and_then(|o| o.thinking_budget)) {
                ctx.tx.execute(
                    "INSERT OR REPLACE INTO chat_thinking_budgets(id, budget) VALUES(?1, ?2)",
                    params![row_id, budget],
                )?;
                thinking_count += 1;
            }

            // The chat's model and effort picks, the live row's first as above.
            let model = row.model.as_deref().or_else(|| orig.and_then(|o| o.model.as_deref()));
            let effort = row.effort.as_deref().or_else(|| orig.and_then(|o| o.effort.as_deref()));
            if model.is_some() || effort.is_some() {
                ctx.tx.execute(
                    "INSERT OR REPLACE INTO chat_model_picks(id, model, effort) VALUES(?1, ?2, ?3)",
                    params![row_id, model, effort],
                )?;
                picks_count += 1;
            }

            // Design slug (store under both row_id and live_id when distinct so every caller finds it)
            if let Some(slug) = row
                .design_slug
                .as_deref()
                .or_else(|| orig.and_then(|o| o.design_slug.as_deref()))
            {
                ctx.tx.execute(
                    "INSERT OR REPLACE INTO session_designs(session_id, design_slug) VALUES(?1, ?2)",
                    params![row_id, slug],
                )?;
                if live_id != row_id {
                    ctx.tx.execute(
                        "INSERT OR REPLACE INTO session_designs(session_id, design_slug) VALUES(?1, ?2)",
                        params![live_id, slug],
                    )?;
                }
                design_count += 1;
            }

            // Session tag (queried by live_id in `chat/sessions.rs:113`)
            if let Some(tid) = row.tag_id.or_else(|| orig.and_then(|o| o.tag_id)) {
                if let Some(tag_proj) = tag_to_project.get(&tid) {
                    if project.as_deref() == Some(tag_proj.as_str()) {
                        ctx.tx.execute(
                            "INSERT OR REPLACE INTO session_tags(session_id, tag_id, project) VALUES(?1, ?2, ?3)",
                            params![live_id, tid, tag_proj],
                        )?;
                        tag_count += 1;
                    }
                }
            }

            // Session unread
            let unread = row.unread_count.max(orig.map_or(0, |o| o.unread_count));
            if unread > 0 {
                let utype = row
                    .unread_type
                    .as_deref()
                    .or_else(|| orig.and_then(|o| o.unread_type.as_deref()));
                ctx.tx.execute(
                    "INSERT OR REPLACE INTO session_unread(session_id, count, type, project, title) VALUES(?1, ?2, ?3, ?4, ?5)",
                    params![
                        live_id,
                        unread,
                        utype,
                        project.as_deref().unwrap_or("__assistant__"),
                        title
                    ],
                )?;
                unread_count_total += 1;
            }

            // Account bindings
            if let Some(acct) = row
                .account_id
                .as_deref()
                .or_else(|| orig.and_then(|o| o.account_id.as_deref()))
                .filter(|s| !s.is_empty())
            {
                let bind_provider = if provider == "antigravity" {
                    "antigravity"
                } else {
                    "claude"
                };
                ctx.tx.execute(
                    "INSERT OR REPLACE INTO managed_session_accounts(session, provider, account) VALUES(?1, ?2, ?3)",
                    params![row_id, bind_provider, acct],
                )?;
                if bind_provider == "antigravity" && live_id != row_id {
                    ctx.tx.execute(
                        "INSERT OR REPLACE INTO managed_session_accounts(session, provider, account) VALUES(?1, ?2, ?3)",
                        params![live_id, bind_provider, acct],
                    )?;
                }
                acct_bind_count += 1;
            }
            if let Some(cacct) = row
                .codex_account_id
                .as_deref()
                .or_else(|| orig.and_then(|o| o.codex_account_id.as_deref()))
                .filter(|s| !s.is_empty())
            {
                ctx.tx.execute(
                    "INSERT OR REPLACE INTO managed_session_accounts(session, provider, account) VALUES(?1, 'codex', ?2)",
                    params![row_id, cacct],
                )?;
                acct_bind_count += 1;
            }

            // Spawn parent
            if let Some(parent) = row
                .spawned_by
                .as_deref()
                .or_else(|| orig.and_then(|o| o.spawned_by.as_deref()))
            {
                pending_spawns.push((row_id.clone(), parent.to_string()));
            }
        }

        // Populate chat_spawns after all sessions are known so parent aliases resolve cleanly.
        let mut spawn_count = 0usize;
        for (child_row, parent_id) in pending_spawns {
            let resolved_parent = live_to_row_id
                .get(&parent_id)
                .or_else(|| alias_to_live.get(&parent_id).and_then(|l| live_to_row_id.get(l)))
                .cloned()
                .unwrap_or(parent_id);
            ctx.tx.execute(
                "INSERT OR REPLACE INTO chat_spawns(child, parent) VALUES(?1, ?2)",
                params![child_row, resolved_parent],
            )?;
            spawn_count += 1;
        }

        report.add_count("chat_sessions", sessions_count);
        report.add_skipped("orphan_sessions", orphan_count);
        report.add_count("chat_permission_modes", perm_count);
        report.add_count("chat_thinking_budgets", thinking_count);
        report.add_count("chat_model_picks", picks_count);
        report.add_count("session_designs", design_count);
        report.add_count("session_tags", tag_count);
        report.add_count("session_unread", unread_count_total);
        report.add_count("managed_session_accounts", acct_bind_count);
        report.add_count("chat_spawns", spawn_count);
    }

    // 2. session_pins
    if table_exists(ctx.source, "session_pins")? {
        let mut stmt = ctx
            .source
            .prepare("SELECT session_id, pinned_at FROM session_pins")?;
        let mut rows = stmt.query([])?;
        let mut count = 0usize;
        while let Some(r) = rows.next()? {
            ctx.tx.execute(
                "INSERT OR REPLACE INTO session_pins(session_id, pinned_at) VALUES(?1, ?2)",
                params![
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?
                        .unwrap_or_else(|| "1970-01-01 00:00:00".into()),
                ],
            )?;
            count += 1;
        }
        report.add_count("session_pins", count);
    }

    // 3. session_branches -> chat_branches. The edit-version tree needs every column: the divergent message's user ordinal
    // pairs the versions, `kind` says which rows collapse in the list (a row with none is a fork), and `created_at` + row
    // order is the order a version group lists them in. `fork_ordinal` and `kind` are later additions to the source.
    if table_exists(ctx.source, "session_branches")? {
        let pick = |name: &str| -> rusqlite::Result<String> {
            Ok(if column_exists(ctx.source, "session_branches", name)? { name.to_owned() } else { "NULL".to_owned() })
        };
        let sql = format!(
            "SELECT child_id, parent_id, {}, {}, {}, {}, {} FROM session_branches ORDER BY rowid",
            pick("fork_msg_id")?, pick("fork_ordinal")?, pick("root_id")?, pick("kind")?, pick("created_at")?
        );
        let mut stmt = ctx.source.prepare(&sql)?;
        let mut rows = stmt.query([])?;
        let mut count = 0usize;
        while let Some(r) = rows.next()? {
            ctx.tx.execute(
                "INSERT OR REPLACE INTO chat_branches(child, parent, fork_msg_id, fork_ordinal, root_id, kind, created_at) \
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, coalesce(?7, datetime('now')))",
                params![
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<i64>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, Option<String>>(6)?,
                ],
            )?;
            count += 1;
        }
        report.add_count("chat_branches", count);
    }

    // 4. chat_drafts
    if table_exists(ctx.source, "chat_drafts")? {
        let has_voice = column_exists(ctx.source, "chat_drafts", "voice")?;
        let sql = format!(
            "SELECT project_path, session_id, content, attachments, {}, updated_at FROM chat_drafts",
            if has_voice { "voice" } else { "NULL" },
        );
        let mut stmt = ctx.source.prepare(&sql)?;
        let mut rows = stmt.query([])?;
        let mut count = 0usize;
        while let Some(r) = rows.next()? {
            ctx.tx.execute(
                "INSERT OR REPLACE INTO chat_drafts(project_path, session_id, content, attachments, voice, updated_at)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                    r.get::<_, Option<String>>(3)?.unwrap_or_else(|| "[]".into()),
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, Option<String>>(5)?
                        .unwrap_or_else(|| "1970-01-01 00:00:00".into()),
                ],
            )?;
            count += 1;
        }
        report.add_count("chat_drafts", count);
    }

    // 5. session_archive
    if table_exists(ctx.source, "session_archive")? {
        let mut stmt = ctx
            .source
            .prepare("SELECT session_id, state, changed_at FROM session_archive")?;
        let mut rows = stmt.query([])?;
        let mut count = 0usize;
        while let Some(r) = rows.next()? {
            let state: String = r.get(1)?;
            if state != "archived" && state != "kept" {
                continue;
            }
            ctx.tx.execute(
                "INSERT OR REPLACE INTO session_archive(session_id, state, changed_at) VALUES(?1, ?2, ?3)",
                params![
                    r.get::<_, String>(0)?,
                    state,
                    r.get::<_, Option<String>>(2)?
                        .unwrap_or_else(|| "1970-01-01 00:00:00".into()),
                ],
            )?;
            count += 1;
        }
        report.add_count("session_archive", count);
    }

    // 6. session_bookmarks
    if table_exists(ctx.source, "session_bookmarks")? {
        let mut stmt = ctx.source.prepare(
            "SELECT session_id, turn_id, turn_n, label, created_at FROM session_bookmarks",
        )?;
        let mut rows = stmt.query([])?;
        let mut count = 0usize;
        while let Some(r) = rows.next()? {
            ctx.tx.execute(
                "INSERT OR REPLACE INTO session_bookmarks(session_id, turn_id, turn_n, label, created_at)
                 VALUES(?1, ?2, ?3, ?4, ?5)",
                params![
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<String>>(4)?
                        .unwrap_or_else(|| "1970-01-01 00:00:00".into()),
                ],
            )?;
            count += 1;
        }
        report.add_count("session_bookmarks", count);
    }

    Ok(())
}
