//! Extended snapshot importers for the 10 cutover families (schedules, tasks, journal, org,
//! manager, assistant, clawbot, vault, notifications, design share links).
//!
//! Each family owns an isolated submodule with `import_db(src, tx)` (runs inside the destination
//! SQLite transaction so any failure rolls back completely) and, where on-disk key/attachment
//! artifacts exist, `stage_files(src_home, stage_root)` which writes into the offline staging
//! directory (`<dest>.importing-*`) before `import::run_import` publishes `<dest>` with a single
//! `rename()` and cleans up the staging dir on any failure.
//!
//! Secret values (tokens, private keys, encrypted blobs, key files) are copied raw via SQL
//! bindings or file streams and are never decrypted, inspected, or logged.

pub(crate) mod assistant;
pub(crate) mod clawbot;
pub(crate) mod design_share;
pub(crate) mod journal;
pub(crate) mod manager;
pub(crate) mod notifications;
pub(crate) mod org;
pub(crate) mod schedules;
pub(crate) mod tasks;
pub(crate) mod vault;

use crate::{
    import::{ImportCtx, ImportReport},
    storage::{platform_win, Result},
};
use rusqlite::{types::Value as SqlValue, Connection};
use std::{
    collections::HashSet,
    fs,
    io::{Read, Write},
    path::Path,
};

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct ImportSummary {
    pub schedules: schedules::Counts,
    pub tasks: tasks::Counts,
    pub journal: journal::Counts,
    pub org: org::Counts,
    pub manager: manager::Counts,
    pub assistant: assistant::Counts,
    pub clawbot: clawbot::Counts,
    pub vault: vault::Counts,
    pub notifications: notifications::Counts,
    pub design_share: design_share::Counts,
}

/// Stages extension on-disk artifacts (`design-share.key`, `assistant/`, `card-files/`,
/// `vault-files/`) into `stage_root` (`<dest>.importing-*`) so `import::run_import` can publish
/// the complete destination with a single `rename()` and discard the temp dir on any error.
pub(crate) fn stage_files(
    source_home: Option<&Path>,
    stage_root: &Path,
    report: &mut ImportReport,
) -> Result<()> {
    let Some(src_home) = source_home else {
        return Ok(());
    };
    if design_share::stage_files(src_home, stage_root)? {
        report.copied_files.push("design-share.key".into());
    }
    for dir in assistant::stage_files(src_home, stage_root)? {
        report.copied_dirs.push(dir);
    }
    if let Some(dir) = vault::stage_files(src_home, stage_root)? {
        report.copied_dirs.push(dir);
    }
    Ok(())
}

/// Imports all 10 extension families inside `ctx.tx` and validates required staged companion
/// artifacts in `ctx.work_home` before `run_import` commits and publishes `dest_home`.
pub(crate) fn run(ctx: &ImportCtx<'_>, report: &mut ImportReport) -> Result<()> {
    let summary = import_db(ctx.source, ctx.tx)?;
    schedules::validate_companions(ctx.tx, ctx.work_home)?;
    vault::validate_companions(ctx.tx, ctx.work_home)?;
    design_share::validate_companions(ctx.tx, ctx.work_home)?;

    report.add_count("schedules", summary.schedules.schedules);
    report.add_count("schedule_runs", summary.schedules.runs);
    report.add_count("schedule_chats", summary.schedules.chats);
    report.add_count("schedule_ai_turns", summary.schedules.ai_turns);
    report.add_count("schedule_runtime", summary.schedules.runtime);

    report.add_count("task_projects", summary.tasks.projects);
    report.add_count("task_statuses", summary.tasks.statuses);
    report.add_count("task_members", summary.tasks.members);
    report.add_count("task_field_defs", summary.tasks.field_defs);
    report.add_count("tasks", summary.tasks.tasks);
    report.add_count("task_links", summary.tasks.links);
    report.add_count("task_link_state", summary.tasks.link_state);
    report.add_count("task_child_checks", summary.tasks.child_checks);
    report.add_count("task_history", summary.tasks.history);
    report.add_count("task_settings", summary.tasks.settings);

    report.add_count("journal_pages", summary.journal.pages);
    report.add_count("journal_history", summary.journal.history);
    report.add_count("journal_runs", summary.journal.runs);

    report.add_count("org_departments", summary.org.departments);
    report.add_count("org_members", summary.org.members);
    report.add_count("org_rules", summary.org.rules);
    report.add_count("org_rules_history", summary.org.rules_history);
    if let Some(stored) = &summary.org.unapplied_switch {
        // TS drops this row at every start (`assembleConfig`), so the chart has been off; the import keeps it off.
        report.add_skipped("agent_org", 1);
        report.warn(format!(
            "agent_org not applied ({stored}): the agent org chart stays off, as it has been running in TS; \
             its rules, members and history were imported unchanged, turn the chart on in Settings"
        ));
    }

    report.add_count("manager_chats", summary.manager.chats);
    report.add_count("manager_approvals", summary.manager.approvals);
    report.add_count("manager_project_settings", summary.manager.project_settings);

    report.add_count("assistant_cards", summary.assistant.cards);
    report.add_count("assistant_notes", summary.assistant.notes);
    report.add_count("assistant_watches", summary.assistant.watches);
    report.add_count(
        "assistant_telegram_bindings",
        summary.assistant.telegram_bindings,
    );
    report.add_count(
        "assistant_setting_changes",
        summary.assistant.setting_changes,
    );
    report.add_count("assistant_sessions", summary.assistant.sessions);
    if summary.assistant.main_session {
        report.add_count("assistant_main", 1);
    }
    report.add_count("assistant_settings", summary.assistant.settings);

    report.add_count("clawbot_paired_chats", summary.clawbot.paired_chats);
    report.add_count("clawbot_memories", summary.clawbot.memories);
    report.add_count("clawbot_settings", summary.clawbot.settings);

    report.add_count("vault_keys", summary.vault.keys);
    report.add_count("vault_items", summary.vault.items);
    report.add_count("vault_attachments", summary.vault.attachments);

    report.add_count("notification_feed", summary.notifications.feed);
    report.add_count("notification_settings", summary.notifications.settings);

    report.add_count("design_share_links", summary.design_share.links);
    Ok(())
}

pub(crate) fn import_db(src: &Connection, tx: &Connection) -> Result<ImportSummary> {
    let schedules = schedules::import_db(src, tx)?;
    let tasks = tasks::import_db(src, tx)?;
    let journal = journal::import_db(src, tx)?;
    let org = org::import_db(src, tx)?;
    let manager = manager::import_db(src, tx)?;
    let assistant = assistant::import_db(src, tx)?;
    let clawbot = clawbot::import_db(src, tx)?;
    let vault = vault::import_db(src, tx)?;
    let notifications = notifications::import_db(src, tx)?;
    let design_share = design_share::import_db(src, tx)?;
    Ok(ImportSummary {
        schedules,
        tasks,
        journal,
        org,
        manager,
        assistant,
        clawbot,
        vault,
        notifications,
        design_share,
    })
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
    match fs::symlink_metadata(dst_path) {
        Ok(dst_meta) => {
            if platform_win::is_symlink_or_reparse(&dst_meta) {
                return Err(
                    format!("refusing symlinked destination {}", dst_path.display()).into(),
                );
            }
            return Ok(false);
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let meta = match fs::symlink_metadata(src_path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    if platform_win::is_symlink_or_reparse(&meta) || !meta.is_file() {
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
        platform_win::create_private_dir_all(parent)?;
    }
    let file_name = dst_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("key");
    let tmp = dst_path.with_file_name(format!(".{file_name}.{}.tmp", uuid::Uuid::new_v4()));
    let wrote = platform_win::open_private_create_new(&tmp)
        .and_then(|mut f| f.write_all(&buf).and_then(|_| f.sync_all()));
    if let Err(e) = wrote {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    if let Err(e) = fs::rename(&tmp, dst_path) {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(true)
}

/// Copies regular non-symlink files recursively from `src_dir` to `dst_dir`.
pub(crate) fn copy_dir_files(src_dir: &Path, dst_dir: &Path, private: bool) -> Result<usize> {
    let meta = match fs::symlink_metadata(src_dir) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e.into()),
    };
    if platform_win::is_symlink_or_reparse(&meta) || !meta.is_dir() {
        return Ok(0);
    }
    match fs::symlink_metadata(dst_dir) {
        Ok(dst_meta) => {
            if platform_win::is_symlink_or_reparse(&dst_meta) || !dst_meta.is_dir() {
                return Err(format!(
                    "refusing non-directory or symlinked destination {}",
                    dst_dir.display()
                )
                .into());
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if private {
                platform_win::create_private_dir_all(dst_dir)?;
            } else {
                fs::create_dir_all(dst_dir)?;
            }
        }
        Err(e) => return Err(e.into()),
    }
    let mut copied = 0usize;
    for entry in fs::read_dir(src_dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let src_child = entry.path();
        let dst_child = dst_dir.join(&name);
        let child_meta = fs::symlink_metadata(&src_child)?;
        if platform_win::is_symlink_or_reparse(&child_meta) {
            continue;
        }
        if child_meta.is_dir() {
            copied += copy_dir_files(&src_child, &dst_child, private)?;
        } else if child_meta.is_file() {
            match fs::symlink_metadata(&dst_child) {
                Ok(_) => continue,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
            let mut src_file = crate::platform::open_regular_nofollow(&src_child)?;
            let tmp = dst_dir.join(format!(
                ".{}.{}.tmp",
                name.to_string_lossy(),
                uuid::Uuid::new_v4()
            ));
            let res = if private {
                platform_win::open_private_create_new(&tmp)
            } else {
                fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&tmp)
            }
            .and_then(|mut dst_file| {
                std::io::copy(&mut src_file, &mut dst_file)?;
                dst_file.sync_all()
            });
            if let Err(e) = res {
                let _ = fs::remove_file(&tmp);
                return Err(e.into());
            }
            if let Err(e) = fs::rename(&tmp, &dst_child) {
                let _ = fs::remove_file(&tmp);
                return Err(e.into());
            }
            copied += 1;
        }
    }
    Ok(copied)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage;

    fn seed_ten_family_source(src_home: &Path, design_key: &[u8]) -> std::path::PathBuf {
        fs::create_dir_all(src_home.join("card-files")).unwrap();
        fs::create_dir_all(src_home.join("vault-files")).unwrap();
        fs::create_dir_all(src_home.join("assistant/ppm")).unwrap();

        fs::write(src_home.join("account.key"), "a".repeat(64)).unwrap();
        fs::write(src_home.join("design-share.key"), design_key).unwrap();
        fs::write(src_home.join("card-files/f1.bin"), b"img").unwrap();
        fs::write(
            src_home.join("vault-files/0123456789abcdef0123456789abcdef.bin"),
            b"enc",
        )
        .unwrap();
        fs::write(src_home.join("assistant/ppm/memo.txt"), b"hi").unwrap();

        let src_db = src_home.join("ppm.db");
        let src = Connection::open(&src_db).unwrap();
        src.execute_batch(
            "CREATE TABLE projects(id INTEGER PRIMARY KEY, name TEXT, path TEXT, sort_order INTEGER, image TEXT, settings TEXT);
             CREATE TABLE workspace_state(project_name TEXT PRIMARY KEY, layout_json TEXT, updated_at TEXT);
             CREATE TABLE config(key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE chat_sessions(id TEXT PRIMARY KEY);
             CREATE TABLE session_metadata(session_id TEXT PRIMARY KEY, project_name TEXT, project_path TEXT, created_at TEXT, last_known_title TEXT, provider_id TEXT, migrated_to TEXT, assistant INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE journal_runs(day TEXT PRIMARY KEY, ran_at INTEGER NOT NULL, projects INTEGER NOT NULL, error TEXT);
             CREATE TABLE journal_pages(project_key TEXT NOT NULL, project_path TEXT, day TEXT NOT NULL, body TEXT NOT NULL, revision INTEGER NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, updated_by_kind TEXT NOT NULL, updated_by_session TEXT, updated_by_label TEXT NOT NULL, PRIMARY KEY(project_key, day));
             CREATE TABLE journal_history(id INTEGER PRIMARY KEY AUTOINCREMENT, project_key TEXT NOT NULL, day TEXT NOT NULL, at INTEGER NOT NULL, actor_kind TEXT NOT NULL, actor_session_id TEXT, actor_label TEXT NOT NULL, kind TEXT NOT NULL, previous_body TEXT NOT NULL, revision INTEGER NOT NULL, undo_of INTEGER, undone_by INTEGER);
             CREATE TABLE design_share_links(id TEXT PRIMARY KEY, code_hash TEXT NOT NULL UNIQUE, code_version INTEGER NOT NULL DEFAULT 1, project_path TEXT NOT NULL, project_key TEXT NOT NULL, slug TEXT NOT NULL, snapshot_id TEXT NOT NULL, label TEXT NOT NULL DEFAULT '', created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, expires_at INTEGER, revoked_at INTEGER);",
        )
        .unwrap();
        src.execute_batch(include_str!("../schedules/schema.sql")).unwrap();
        src.execute_batch(include_str!("../tasks/schema.sql")).unwrap();
        src.execute_batch(include_str!("../org/schema.sql")).unwrap();
        src.execute_batch(include_str!("../assistant/schema.sql")).unwrap();
        src.execute_batch(include_str!("../vault/schema.sql")).unwrap();
        src.execute_batch("ALTER TABLE manager_chats ADD COLUMN approves INTEGER NOT NULL DEFAULT 0;")
            .unwrap();
        crate::notifications::feed::ensure(&src).unwrap();

        src.execute("INSERT INTO projects VALUES(1,'ppm','/proj',0,NULL,'{}')", []).unwrap();
        src.execute("INSERT INTO schedules(id,name,cron_expr,provider_id,project_path,prompt) VALUES(1,'s1','0 9 * * *','claude','/proj','hi')", []).unwrap();
        src.execute("INSERT INTO schedule_runtime(schedule_id,pid,token,restarts) VALUES(1,4242,'tok',1)", []).unwrap();
        src.execute("INSERT INTO task_projects(project_key,project_path,enabled) VALUES('/proj','/proj',1)", []).unwrap();
        src.execute("INSERT INTO tasks(id,project_key,number,title,status_id,urgency,importance,created_at,updated_at) VALUES('t1','/proj',1,'Do it','st1','now','must',1,1)", []).unwrap();
        src.execute("INSERT INTO journal_pages VALUES('/proj','/proj','2026-12-03','body',1,1,2,'user',NULL,'You')", []).unwrap();
        src.execute("INSERT INTO org_rules VALUES('global','*','r','r',NULL,NULL,1,2)", []).unwrap();
        src.execute("INSERT INTO manager_chats VALUES('/proj','/proj','mgr-1','claude',1,'full',NULL,NULL,NULL,NULL,NULL,'user',1,1)", []).unwrap();
        src.execute("INSERT INTO session_metadata VALUES('asst-1','__assistant__','/a','2026-12-01 00:00:00','Main','claude',NULL,1)", []).unwrap();
        src.execute("INSERT INTO assistant_notes VALUES(1,'note','user',0,1,1)", []).unwrap();
        src.execute("INSERT INTO clawbot_paired_chats VALUES(1,'501','501','Thang',NULL,'approved',1,1)", []).unwrap();
        src.execute("INSERT INTO vault_items VALUES('v1','public','k','other','v',NULL,NULL,1,1)", []).unwrap();
        src.execute("INSERT INTO notification_feed VALUES(1,'done','ppm',NULL,NULL,'Done','',1,NULL)", []).unwrap();
        let share_hash = if let Ok(k) = <[u8; 32]>::try_from(design_key) {
            design_share::compute_code_hash(&k, "sh1", 1)
        } else {
            "h1".to_owned()
        };
        src.execute(
            "INSERT INTO design_share_links VALUES('sh1',?1,1,'/proj','/proj','slug','20261201-000000-abcd','',1,1,NULL,NULL)",
            [&share_hash],
        )
        .unwrap();
        src.execute("INSERT INTO config VALUES('assistant','{\"main_session\":{\"provider_id\":\"claude\",\"session_id\":\"asst-1\"}}')", []).unwrap();
        src.execute("INSERT INTO config VALUES('agent_org','{\"enabled\":true}')", []).unwrap();
        src.execute("INSERT INTO config VALUES('clawbot','{\"enabled\":false}')", []).unwrap();
        src.execute("INSERT INTO config VALUES('notifications','{\"delay_seconds\":30}')", []).unwrap();
        src_db
    }

    #[test]
    fn empty_legacy_source_db_imports_cleanly_with_zero_counts() {
        let src = Connection::open_in_memory().unwrap();
        let dst_dir = tempfile::tempdir().unwrap();
        let mut dst = storage::open(dst_dir.path()).unwrap();
        let tx = dst.transaction().unwrap();
        let summary = import_db(&src, &tx).unwrap();
        tx.commit().unwrap();
        assert_eq!(summary, ImportSummary::default());
        let mut report = ImportReport::default();
        stage_files(None, dst_dir.path(), &mut report).unwrap();
        assert!(report.copied_files.is_empty());
        assert!(report.copied_dirs.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlink_key_files_and_skips_symlink_entries_in_dirs() {
        use std::os::unix::fs::symlink;

        let src_dir = tempfile::tempdir().unwrap();
        let dst_dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("outside.key");
        fs::write(&secret, [0x11u8; 32]).unwrap();
        symlink(&secret, src_dir.path().join("design-share.key")).unwrap();

        assert!(design_share::stage_files(src_dir.path(), dst_dir.path()).is_err());
        assert!(!dst_dir.path().join("design-share.key").exists());

        let src_cards = src_dir.path().join("card-files");
        fs::create_dir_all(&src_cards).unwrap();
        fs::write(src_cards.join("real.bin"), b"ok").unwrap();
        symlink(&secret, src_cards.join("link.bin")).unwrap();

        let copied =
            copy_dir_files(&src_cards, &dst_dir.path().join("card-files"), false).unwrap();
        assert_eq!(copied, 1);
        assert!(dst_dir.path().join("card-files/real.bin").is_file());
        assert!(!dst_dir.path().join("card-files/link.bin").exists());

        // Destination directory that is itself a symlink must be refused.
        let dst_link = dst_dir.path().join("symlink-dst");
        symlink(outside.path(), &dst_link).unwrap();
        assert!(copy_dir_files(&src_cards, &dst_link, false).is_err());
    }

    fn has_importing_temp_dir(parent: &Path, dest_name: &str) -> bool {
        let prefix = format!("{dest_name}.importing-");
        fs::read_dir(parent)
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| e.file_name().to_string_lossy().starts_with(&prefix))
    }

    #[test]
    fn end_to_end_run_import_populates_all_ten_families_and_refuses_existing_dest() {
        use crate::import::{run_import, ImportOptions};

        let tmp = tempfile::tempdir().unwrap();
        let src_home = tmp.path().join("src-home");
        let dst_home = tmp.path().join("dst-home");

        let real_key = [0x5au8; 32];
        let src_db = seed_ten_family_source(&src_home, &real_key);

        let opts = ImportOptions {
            source_db: src_db,
            source_home: Some(src_home),
            dest_home: dst_home.clone(),
            json: false,
            include_large_dbs: false,
        };
        let report = run_import(&opts).unwrap();
        assert_eq!(report.counts.get("schedules"), Some(&1));
        assert_eq!(report.counts.get("tasks"), Some(&1));
        assert_eq!(report.counts.get("journal_pages"), Some(&1));
        assert_eq!(report.counts.get("org_rules"), Some(&1));
        assert_eq!(report.counts.get("manager_chats"), Some(&1));
        assert_eq!(report.counts.get("assistant_main"), Some(&1));
        assert_eq!(report.counts.get("clawbot_paired_chats"), Some(&1));
        assert_eq!(report.counts.get("vault_items"), Some(&1));
        assert_eq!(report.counts.get("notification_feed"), Some(&1));
        assert_eq!(report.counts.get("design_share_links"), Some(&1));
        assert!(report.copied_files.contains(&"account.key".to_string()));
        assert!(report.copied_files.contains(&"design-share.key".to_string()));
        assert!(report.copied_dirs.contains(&"card-files".to_string()));
        assert!(report.copied_dirs.contains(&"vault-files".to_string()));
        assert!(report.copied_dirs.contains(&"assistant".to_string()));
        assert_eq!(fs::read(dst_home.join("design-share.key")).unwrap(), real_key);
        assert!(dst_home.join("card-files/f1.bin").is_file());
        assert!(dst_home
            .join("vault-files/0123456789abcdef0123456789abcdef.bin")
            .is_file());
        assert!(dst_home.join("assistant/ppm/memo.txt").is_file());
        assert!(!has_importing_temp_dir(tmp.path(), "dst-home"));

        // Second run against existing destination must be refused without mutating it.
        let err = run_import(&opts);
        assert!(err.is_err());
        assert_eq!(fs::read(dst_home.join("design-share.key")).unwrap(), real_key);
    }

    #[test]
    fn invalid_design_share_key_aborts_without_creating_dest_or_leaving_temp_dir() {
        use crate::import::{run_import, ImportOptions};

        let tmp = tempfile::tempdir().unwrap();
        let src_home = tmp.path().join("src-home");
        let dst_home = tmp.path().join("dst-home");

        // Source has a corrupt 9-byte design-share.key.
        let src_db = seed_ten_family_source(&src_home, b"too-short");

        let err = run_import(&ImportOptions {
            source_db: src_db,
            source_home: Some(src_home),
            dest_home: dst_home.clone(),
            json: false,
            include_large_dbs: false,
        });
        assert!(err.is_err());

        // Destination must never be created and offline staging dir must be removed.
        assert!(!dst_home.exists());
        assert!(!has_importing_temp_dir(tmp.path(), "dst-home"));
    }

    #[test]
    fn db_import_failure_aborts_without_creating_dest_or_leaving_temp_dir() {
        use crate::import::{run_import, ImportOptions};

        let tmp = tempfile::tempdir().unwrap();
        let src_home = tmp.path().join("src-home");
        let dst_home = tmp.path().join("dst-home");

        let src_db = seed_ten_family_source(&src_home, &[0x77u8; 32]);
        // Corrupt source DB with an orphan schedule_runs FK row so DB import fails after staging.
        {
            let src = Connection::open(&src_db).unwrap();
            src.execute("PRAGMA foreign_keys=OFF", []).unwrap();
            src.execute(
                "INSERT INTO schedule_runs(id,schedule_id,status,started_at) VALUES(99,999,'done','2026-12-01 00:00:00')",
                [],
            )
            .unwrap();
        }

        let err = run_import(&ImportOptions {
            source_db: src_db,
            source_home: Some(src_home),
            dest_home: dst_home.clone(),
            json: false,
            include_large_dbs: false,
        });
        assert!(err.is_err());

        // Offline build failure must leave neither dest_home nor its staging temp dir behind.
        assert!(!dst_home.exists());
        assert!(!has_importing_temp_dir(tmp.path(), "dst-home"));
    }

    fn seed_minimal_ts_db(src_home: &Path) -> std::path::PathBuf {
        fs::create_dir_all(src_home).unwrap();
        let src_db = src_home.join("ppm.db");
        let src = Connection::open(&src_db).unwrap();
        src.execute_batch(
            "CREATE TABLE projects(id INTEGER PRIMARY KEY, name TEXT, path TEXT, sort_order INTEGER, image TEXT, settings TEXT);
             CREATE TABLE config(key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE chat_sessions(id TEXT PRIMARY KEY);
             CREATE TABLE design_share_links(id TEXT PRIMARY KEY, code_hash TEXT NOT NULL UNIQUE, code_version INTEGER NOT NULL DEFAULT 1, project_path TEXT NOT NULL, project_key TEXT NOT NULL, slug TEXT NOT NULL, snapshot_id TEXT NOT NULL, label TEXT NOT NULL DEFAULT '', created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, expires_at INTEGER, revoked_at INTEGER);",
        )
        .unwrap();
        src.execute_batch(include_str!("../schedules/schema.sql")).unwrap();
        src.execute_batch(include_str!("../vault/schema.sql")).unwrap();
        src.execute("INSERT INTO projects VALUES(1,'ppm','/proj',0,NULL,'{}')", []).unwrap();
        src_db
    }

    #[test]
    fn vault_missing_or_symlinked_payload_fails_redacted_with_absent_dest() {
        use crate::import::{run_import, ImportOptions};

        let tmp = tempfile::tempdir().unwrap();
        let src_home = tmp.path().join("src-home");
        let dst_home = tmp.path().join("dst-home");
        let src_db = seed_minimal_ts_db(&src_home);

        let fid_missing = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let fid_second = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let canary_label = "SYNTHETIC_VAULT_LABEL_CANARY";
        {
            let src = Connection::open(&src_db).unwrap();
            src.execute(
                "INSERT INTO vault_items VALUES('i1','secure','Secret','other',NULL,?1,?2,1,1)",
                rusqlite::params![&[1u8, 2, 3][..], &[4u8; 12][..]],
            )
            .unwrap();
            src.execute(
                "INSERT INTO vault_attachments VALUES('a1','i1','secure',?1,'image/png',16,?2,?3,?4,1,1)",
                rusqlite::params![canary_label, fid_missing, &[5u8; 12][..], &[6u8; 8][..]],
            )
            .unwrap();
            src.execute(
                "INSERT INTO vault_attachments VALUES('a2','i1','secure','Other','image/png',16,?1,?2,?3,1,1)",
                rusqlite::params![fid_second, &[7u8; 12][..], &[8u8; 8][..]],
            )
            .unwrap();
        }

        // Case 1: vault-files directory completely missing -> 2 attachments missing.
        let err = run_import(&ImportOptions {
            source_db: src_db.clone(),
            source_home: Some(src_home.clone()),
            dest_home: dst_home.clone(),
            json: false,
            include_large_dbs: false,
        })
        .unwrap_err()
        .to_string();
        assert!(err.contains("vault:") && err.contains("2 attachments"), "unexpected error: {err}");
        assert!(!err.contains(canary_label) && !err.contains(fid_missing) && !err.contains(fid_second));
        assert!(!dst_home.exists());
        assert!(!has_importing_temp_dir(tmp.path(), "dst-home"));

        // Case 2: vault-files exists with 1 valid file and 1 missing (or skipped symlink on Unix).
        let vf = src_home.join("vault-files");
        fs::create_dir_all(&vf).unwrap();
        fs::write(vf.join(format!("{fid_missing}.bin")), b"enc-ok").unwrap();
        #[cfg(unix)]
        {
            let outside = tmp.path().join("outside.bin");
            fs::write(&outside, b"outside").unwrap();
            std::os::unix::fs::symlink(&outside, vf.join(format!("{fid_second}.bin"))).unwrap();
        }
        let err2 = run_import(&ImportOptions {
            source_db: src_db,
            source_home: Some(src_home),
            dest_home: dst_home.clone(),
            json: false,
            include_large_dbs: false,
        })
        .unwrap_err()
        .to_string();
        assert!(err2.contains("vault:") && err2.contains("1 attachment"), "unexpected error: {err2}");
        assert!(!err2.contains(canary_label) && !err2.contains(fid_second));
        assert!(!dst_home.exists());
        assert!(!has_importing_temp_dir(tmp.path(), "dst-home"));
    }

    #[test]
    fn schedules_missing_or_wrong_account_key_fails_redacted_with_absent_dest() {
        use crate::{
            import::{run_import, ImportOptions},
            schedules::secrets,
        };
        use serde_json::json;

        let tmp = tempfile::tempdir().unwrap();
        let key_home = tmp.path().join("key-home");
        fs::create_dir_all(&key_home).unwrap();
        let canary_secret = "SYNTHETIC_SCHED_SECRET_CANARY_999";
        let sealed = secrets::seal(
            &key_home,
            &json!({"apiToken": canary_secret}).as_object().unwrap().clone(),
        )
        .unwrap()
        .unwrap();

        let src_home = tmp.path().join("src-home");
        let dst_home = tmp.path().join("dst-home");
        let src_db = seed_minimal_ts_db(&src_home);
        // No managed accounts at all — only a schedule with secrets_enc.
        {
            let src = Connection::open(&src_db).unwrap();
            src.execute(
                "INSERT INTO schedules(id,name,cron_expr,provider_id,project_path,prompt,kind,secrets_enc)
                 VALUES(1,'secret-watch','0 9 * * *','claude','/proj','','script',?1)",
                [&sealed],
            )
            .unwrap();
        }

        // Case 1: missing account.key in source_home -> fails redacted, never creates source key.
        let err_missing = run_import(&ImportOptions {
            source_db: src_db.clone(),
            source_home: Some(src_home.clone()),
            dest_home: dst_home.clone(),
            json: false,
            include_large_dbs: false,
        })
        .unwrap_err()
        .to_string();
        assert!(
            err_missing.contains("schedules:") && err_missing.contains("1 schedule"),
            "unexpected error: {err_missing}"
        );
        assert!(!err_missing.contains(canary_secret) && !err_missing.contains(&sealed));
        assert!(!src_home.join("account.key").exists());
        assert!(!dst_home.exists());
        assert!(!has_importing_temp_dir(tmp.path(), "dst-home"));

        // Case 2: wrong 64-hex account.key -> fails authentication, redacted, absent destination.
        let wrong_key_hex = "f".repeat(64);
        fs::write(src_home.join("account.key"), &wrong_key_hex).unwrap();
        let err_wrong = run_import(&ImportOptions {
            source_db: src_db,
            source_home: Some(src_home),
            dest_home: dst_home.clone(),
            json: false,
            include_large_dbs: false,
        })
        .unwrap_err()
        .to_string();
        assert!(
            err_wrong.contains("schedules:") && err_wrong.contains("1 schedule"),
            "unexpected error: {err_wrong}"
        );
        assert!(
            !err_wrong.contains(canary_secret)
                && !err_wrong.contains(&sealed)
                && !err_wrong.contains(&wrong_key_hex)
        );
        assert!(!dst_home.exists());
        assert!(!has_importing_temp_dir(tmp.path(), "dst-home"));
    }

    #[test]
    fn design_share_active_link_missing_or_wrong_key_fails_redacted_with_absent_dest() {
        use crate::import::{run_import, ImportOptions};

        let tmp = tempfile::tempdir().unwrap();
        let src_home = tmp.path().join("src-home");
        let dst_home = tmp.path().join("dst-home");
        let src_db = seed_minimal_ts_db(&src_home);

        let real_key = [0x33u8; 32];
        let code_hash = design_share::compute_code_hash(&real_key, "sh-live", 1);
        let canary_label = "SYNTHETIC_SHARE_LABEL_CANARY";
        {
            let src = Connection::open(&src_db).unwrap();
            src.execute(
                "INSERT INTO design_share_links VALUES('sh-live',?1,1,'/proj','/proj','slug','20261201-000000-abcd',?2,1,1,NULL,NULL)",
                rusqlite::params![&code_hash, canary_label],
            )
            .unwrap();
        }

        // Case 1: missing design-share.key with active link -> fails redacted, absent dest.
        let err_missing = run_import(&ImportOptions {
            source_db: src_db.clone(),
            source_home: Some(src_home.clone()),
            dest_home: dst_home.clone(),
            json: false,
            include_large_dbs: false,
        })
        .unwrap_err()
        .to_string();
        assert!(
            err_missing.contains("design_share:") && err_missing.contains("1 active link"),
            "unexpected error: {err_missing}"
        );
        assert!(!err_missing.contains(&code_hash) && !err_missing.contains(canary_label));
        assert!(!dst_home.exists());
        assert!(!has_importing_temp_dir(tmp.path(), "dst-home"));

        // Case 2: wrong 32-byte design-share.key with active link -> fails verification, redacted.
        fs::write(src_home.join("design-share.key"), [0x44u8; 32]).unwrap();
        let err_wrong = run_import(&ImportOptions {
            source_db: src_db,
            source_home: Some(src_home),
            dest_home: dst_home.clone(),
            json: false,
            include_large_dbs: false,
        })
        .unwrap_err()
        .to_string();
        assert!(
            err_wrong.contains("design_share:") && err_wrong.contains("1 active link"),
            "unexpected error: {err_wrong}"
        );
        assert!(!err_wrong.contains(&code_hash) && !err_wrong.contains(canary_label));
        assert!(!dst_home.exists());
        assert!(!has_importing_temp_dir(tmp.path(), "dst-home"));
    }

    #[test]
    fn optional_families_absent_or_expired_succeed_without_companion_files() {
        use crate::import::{run_import, ImportOptions};

        let tmp = tempfile::tempdir().unwrap();
        let src_home = tmp.path().join("src-home");
        let dst_home = tmp.path().join("dst-home");
        let src_db = seed_minimal_ts_db(&src_home);
        {
            let src = Connection::open(&src_db).unwrap();
            // Plain schedule without secrets_enc.
            src.execute(
                "INSERT INTO schedules(id,name,cron_expr,provider_id,project_path,prompt) VALUES(1,'plain','0 9 * * *','claude','/proj','hi')",
                [],
            )
            .unwrap();
            // Expired and revoked design share links only (zero active links).
            src.execute(
                "INSERT INTO design_share_links VALUES('sh-exp','h-exp',1,'/proj','/proj','slug','20261201-000000-abcd','',1,1,1000,NULL)",
                [],
            )
            .unwrap();
            src.execute(
                "INSERT INTO design_share_links VALUES('sh-rev','h-rev',1,'/proj','/proj','slug','20261201-000000-abcd','',1,1,NULL,2000)",
                [],
            )
            .unwrap();
        }
        // No account.key, no design-share.key, no vault-files/ at all.
        let report = run_import(&ImportOptions {
            source_db: src_db,
            source_home: Some(src_home),
            dest_home: dst_home.clone(),
            json: false,
            include_large_dbs: false,
        })
        .unwrap();
        assert_eq!(report.counts.get("schedules"), Some(&1));
        assert_eq!(report.counts.get("design_share_links"), Some(&2));
        assert!(dst_home.join("ppm-rs.db").is_file());
        assert!(!dst_home.join("account.key").exists());
        assert!(!dst_home.join("design-share.key").exists());
    }
}
