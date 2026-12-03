//! Snapshot importer: maps a read-only TypeScript `ppm.db` backup (and optional
//! `--source-home` directory) into a `ppm-rs` home directory inside a single
//! atomic SQLite transaction.
//!
//! Safety invariants:
//! - Never modifies the source database or `--source-home` (copies the snapshot
//!   into a private temp dir and opens it `SQLITE_OPEN_READ_ONLY` with
//!   `PRAGMA query_only=ON; PRAGMA trusted_schema=OFF;`).
//! - Refuses a non-empty destination unless `--force` is explicitly passed.
//! - Never prints tokens, passwords, keys, or other secrets in reports or logs.
//! - Rewrites `<source-home>/...` paths to `<dest-home>/...` when copying
//!   per-home directories.
mod accounts;
mod chat_sessions;
mod connections_mcp;
mod core_projects;
mod disk_dirs;
mod settings_config;

use crate::storage::{self, platform_win, Result};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, Transaction};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone)]
pub struct ImportOptions {
    pub source_db: PathBuf,
    pub source_home: Option<PathBuf>,
    pub dest_home: PathBuf,
    pub force: bool,
    pub json: bool,
    pub include_large_dbs: bool,
}

pub struct ImportCtx<'a> {
    pub source: &'a Connection,
    pub tx: &'a Transaction<'a>,
    pub source_home: Option<&'a Path>,
    pub dest_home: &'a Path,
}

#[derive(Debug, Default, Serialize)]
pub struct ImportReport {
    pub counts: BTreeMap<String, usize>,
    pub skipped: BTreeMap<String, usize>,
    pub copied_dirs: Vec<String>,
    pub copied_files: Vec<String>,
    pub warnings: Vec<String>,
}

impl ImportReport {
    pub fn add_count(&mut self, name: impl Into<String>, count: usize) {
        if count > 0 {
            *self.counts.entry(name.into()).or_insert(0) += count;
        }
    }

    pub fn add_skipped(&mut self, name: impl Into<String>, count: usize) {
        if count > 0 {
            *self.skipped.entry(name.into()).or_insert(0) += count;
        }
    }

    pub fn warn(&mut self, msg: impl Into<String>) {
        self.warnings.push(msg.into());
    }
}

// ---------------------------------------------------------------------------
// CLI entry point
// ---------------------------------------------------------------------------

pub fn parse_cli_args(args: &[String], home: &Path) -> Result<ImportOptions> {
    let mut from: Option<PathBuf> = None;
    let mut source_home: Option<PathBuf> = None;
    let mut force = false;
    let mut json_out = false;
    let mut include_large_dbs = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--from" => {
                i += 1;
                let v = args.get(i).ok_or("--from requires a path")?;
                from = Some(PathBuf::from(v));
            }
            "--source-home" => {
                i += 1;
                let v = args.get(i).ok_or("--source-home requires a directory")?;
                source_home = Some(PathBuf::from(v));
            }
            "--force" => force = true,
            "--json" => json_out = true,
            "--include-large-dbs" => include_large_dbs = true,
            other => {
                return Err(format!(
                    "unknown import-snapshot argument: {other}\nusage: ppm-server import-snapshot [--from <snapshot.db>] [--source-home <dir>] [--force] [--json] [--include-large-dbs]"
                )
                .into());
            }
        }
        i += 1;
    }

    let source_db = match from {
        Some(p) => p,
        None => {
            let backups = PathBuf::from(std::env::var_os("HOME").ok_or("HOME required")?)
                .join(".ppm-backups");
            find_newest_db(&backups)?
        }
    };

    if let Some(ref sh) = source_home {
        let meta = fs::metadata(sh)
            .map_err(|e| format!("cannot read --source-home {}: {e}", sh.display()))?;
        if !meta.is_dir() {
            return Err(format!("--source-home is not a directory: {}", sh.display()).into());
        }
    }

    Ok(ImportOptions {
        source_db,
        source_home,
        dest_home: home.to_path_buf(),
        force,
        json: json_out,
        include_large_dbs,
    })
}

pub fn run_cli(args: &[String], home: &Path) -> Result<()> {
    let opts = parse_cli_args(args, home)?;
    let json_out = opts.json;
    let report = run_import(&opts)?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        let projects = report.counts.get("projects").copied().unwrap_or(0);
        println!("Imported {projects} projects");
        for (k, v) in &report.counts {
            if k != "projects" {
                println!("  {k}: {v}");
            }
        }
        if !report.skipped.is_empty() {
            println!("Skipped:");
            for (k, v) in &report.skipped {
                println!("  {k}: {v}");
            }
        }
        if !report.copied_files.is_empty() {
            println!("Copied files: {}", report.copied_files.join(", "));
        }
        if !report.copied_dirs.is_empty() {
            println!("Copied dirs: {}", report.copied_dirs.join(", "));
        }
        for w in &report.warnings {
            eprintln!("Warning: {w}");
        }
    }
    Ok(())
}

pub fn find_newest_db(backup_dir: &Path) -> Result<PathBuf> {
    let mut newest = None;
    for entry in fs::read_dir(backup_dir)? {
        let e = entry?;
        if e.file_type()?.is_file() && e.path().extension().is_some_and(|x| x == "db") {
            let key = (e.metadata()?.modified()?, e.path());
            if newest.as_ref().is_none_or(|last| &key > last) {
                newest = Some(key);
            }
        }
    }
    let (_, path) = newest.ok_or("no database snapshots found")?;
    Ok(path)
}

#[allow(dead_code)]
pub fn newest(backup_dir: &Path, home: &Path) -> Result<usize> {
    let source_db = find_newest_db(backup_dir)?;
    let report = run_import(&ImportOptions {
        source_db,
        source_home: None,
        dest_home: home.to_path_buf(),
        force: false,
        json: false,
        include_large_dbs: false,
    })?;
    Ok(report.counts.get("projects").copied().unwrap_or(0))
}

// ---------------------------------------------------------------------------
// Shared helpers for core and import_ext submodules
// ---------------------------------------------------------------------------

pub(crate) fn table_exists(conn: &Connection, table: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        [table],
        |r| r.get(0),
    )
}

pub(crate) fn column_exists(conn: &Connection, table: &str, col: &str) -> rusqlite::Result<bool> {
    if !table_exists(conn, table)? {
        return Ok(false);
    }
    let mut stmt = conn.prepare(&format!("PRAGMA table_info(\"{}\")", table.replace('"', "\"\"")))?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        if r.get::<_, String>(1)?.eq_ignore_ascii_case(col) {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn source_config_raw(source: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
    if !table_exists(source, "config")? {
        return Ok(None);
    }
    source
        .query_row("SELECT value FROM config WHERE key=?1", [key], |r| r.get(0))
        .optional()
}

#[allow(dead_code)]
pub(crate) fn source_config_json(source: &Connection, key: &str) -> Result<Option<Value>> {
    match source_config_raw(source, key)? {
        Some(raw) => Ok(Some(serde_json::from_str(&raw)?)),
        None => Ok(None),
    }
}

pub(crate) fn put_setting_raw(tx: &Transaction<'_>, key: &str, value: &str) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![key, value],
    )?;
    Ok(())
}

#[allow(dead_code)]
pub(crate) fn put_setting_json(
    tx: &Transaction<'_>,
    key: &str,
    value: &Value,
) -> rusqlite::Result<()> {
    put_setting_raw(tx, key, &value.to_string())
}

/// Rewrites a path prefix `<source_home>/...` (or exact `<source_home>`) to
/// `<dest_home>/...`. Leaves unrelated paths untouched.
pub(crate) fn rewrite_home_path(
    raw: &str,
    source_home: Option<&Path>,
    dest_home: &Path,
) -> String {
    let Some(src_home) = source_home else {
        return raw.to_string();
    };
    let raw_path = Path::new(raw);
    if let Ok(rel) = raw_path.strip_prefix(src_home) {
        return if rel.as_os_str().is_empty() {
            dest_home.to_string_lossy().into_owned()
        } else {
            dest_home.join(rel).to_string_lossy().into_owned()
        };
    }
    if let Ok(canon_src) = fs::canonicalize(src_home) {
        if let Ok(rel) = raw_path.strip_prefix(&canon_src) {
            return if rel.as_os_str().is_empty() {
                dest_home.to_string_lossy().into_owned()
            } else {
                dest_home.join(rel).to_string_lossy().into_owned()
            };
        }
    }
    raw.to_string()
}

/// Copies a regular file from `src` to `dst` if `src` exists and `dst` does not.
/// Refuses symlinks on either side. When `private` is true, creates `dst` with
/// mode 0600 on Unix / private DACL on Windows.
pub(crate) fn copy_file_if_missing(src: &Path, dst: &Path, private: bool) -> Result<bool> {
    let meta = match fs::symlink_metadata(src) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    if platform_win::is_symlink_or_reparse(&meta) || !meta.is_file() {
        return Err(format!("refusing to copy non-regular file: {}", src.display()).into());
    }
    match fs::symlink_metadata(dst) {
        Ok(dst_meta) => {
            if platform_win::is_symlink_or_reparse(&dst_meta) {
                return Err(format!("refusing to use symlinked destination: {}", dst.display()).into());
            }
            return Ok(false);
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    if let Some(parent) = dst.parent() {
        if private {
            platform_win::create_private_dir_all(parent)?;
        } else {
            fs::create_dir_all(parent)?;
        }
    }
    let bytes = fs::read(src)?;
    if private {
        let mut f = platform_win::open_private_create_new(dst)?;
        f.write_all(&bytes)?;
    } else {
        fs::write(dst, &bytes)?;
    }
    Ok(true)
}

/// Recursively copies regular files from `src` into `dst` without following
/// symlinks. Uses `std::fs::copy` (kernel `copy_file_range` / Btrfs CoW
/// reflink) so large account/cache files never buffer into RAM. Never modifies
/// `src`. Overwrites existing regular files in `dst` so repeated `--force`
/// imports stay idempotent. Returns count of copied files.
pub(crate) fn copy_dir_recursive(
    src: &Path,
    dst: &Path,
    private_dirs: bool,
) -> Result<usize> {
    let meta = match fs::symlink_metadata(src) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e.into()),
    };
    if platform_win::is_symlink_or_reparse(&meta) || !meta.is_dir() {
        return Ok(0);
    }
    if private_dirs {
        platform_win::create_private_dir_all(dst)?;
    } else {
        fs::create_dir_all(dst)?;
    }
    let mut copied = 0usize;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let child_src = entry.path();
        let child_meta = fs::symlink_metadata(&child_src)?;
        if platform_win::is_symlink_or_reparse(&child_meta) {
            continue;
        }
        let child_dst = dst.join(entry.file_name());
        if child_meta.is_dir() {
            copied += copy_dir_recursive(&child_src, &child_dst, private_dirs)?;
        } else if child_meta.is_file() {
            if let Ok(dst_meta) = fs::symlink_metadata(&child_dst) {
                if platform_win::is_symlink_or_reparse(&dst_meta) {
                    continue;
                }
            }
            // Directory is already 0700 when `private_dirs` is true; `fs::copy` uses
            // streaming kernel copy / Btrfs CoW without loading large files into RAM.
            fs::copy(&child_src, &child_dst)?;
            #[cfg(unix)]
            if private_dirs {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&child_dst, fs::Permissions::from_mode(0o600));
            }
            copied += 1;
        }
    }
    Ok(copied)
}

/// Copies `<source_home>/account.key` (mode 0600) into `<dest_home>/account.key`
/// before any family runs so accounts, connections, and schedules can decrypt/encrypt.
pub(crate) fn ensure_account_key(
    source_home: Option<&Path>,
    dest_home: &Path,
    report: &mut ImportReport,
) -> Result<bool> {
    let Some(sh) = source_home else {
        return Ok(false);
    };
    let copied = copy_file_if_missing(&sh.join("account.key"), &dest_home.join("account.key"), true)?;
    if copied {
        report.copied_files.push("account.key".into());
    }
    Ok(copied)
}

// ---------------------------------------------------------------------------
// Orchestrator
// ---------------------------------------------------------------------------

const DEST_NON_EMPTY_CHECK_TABLES: &[&str] = &[
    "projects",
    "settings",
    "config",
    "chat_sessions",
    "managed_accounts",
    "antigravity_accounts",
    "saved_sqlite",
    "saved_servers",
    "mcp_servers",
    "schedules",
    "tasks",
    "task_projects",
    "journal_pages",
    "org_rules",
    "manager_chats",
    "assistant_sessions",
    "assistant_cards",
    "vault_items",
    "design_share_links",
    "notification_feed",
    "clawbot_paired_chats",
];

fn destination_has_data(tx: &Transaction<'_>) -> rusqlite::Result<bool> {
    for &table in DEST_NON_EMPTY_CHECK_TABLES {
        if !table_exists(tx, table)? {
            continue;
        }
        let count: i64 = tx.query_row(&format!("SELECT count(*) FROM \"{table}\""), [], |r| {
            r.get(0)
        })?;
        if count > 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

fn wipe_destination_tables(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch("PRAGMA defer_foreign_keys = ON;")?;
    let mut stmt = tx.prepare(
        "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' AND name != 'auth'",
    )?;
    let tables: Vec<String> = stmt
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(stmt);
    for table in tables {
        tx.execute(&format!("DELETE FROM \"{}\"", table.replace('"', "\"\"")), [])?;
    }
    if table_exists(tx, "sqlite_sequence")? {
        tx.execute("DELETE FROM sqlite_sequence", [])?;
    }
    Ok(())
}

fn record_intentionally_skipped(source: &Connection, report: &mut ImportReport) -> rusqlite::Result<()> {
    for table in ["turn_usage", "claude_limit_snapshots"] {
        if table_exists(source, table)? {
            let count: i64 =
                source.query_row(&format!("SELECT count(*) FROM \"{table}\""), [], |r| r.get(0))?;
            if count > 0 {
                report.add_skipped(table, count as usize);
            }
        }
    }
    Ok(())
}

pub fn run_import(opts: &ImportOptions) -> Result<ImportReport> {
    let src_meta = fs::symlink_metadata(&opts.source_db)
        .map_err(|e| format!("cannot read snapshot {}: {e}", opts.source_db.display()))?;
    if !src_meta.is_file() || platform_win::is_symlink_or_reparse(&src_meta) {
        return Err(format!(
            "snapshot must be a regular file: {}",
            opts.source_db.display()
        )
        .into());
    }

    let temporary = tempfile::tempdir()?;
    let copy = temporary.path().join("snapshot.db");
    fs::copy(&opts.source_db, &copy)?;
    let source = Connection::open_with_flags(&copy, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    source.execute_batch("PRAGMA query_only=ON; PRAGMA trusted_schema=OFF;")?;

    let mut report = ImportReport::default();

    // Copy account.key before opening/importing encrypted rows.
    ensure_account_key(opts.source_home.as_deref(), &opts.dest_home, &mut report)?;

    let mut dest = storage::open(&opts.dest_home)?;
    crate::database::ensure_schema_for_import(&dest)?;

    let tx = dest.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    if destination_has_data(&tx)? {
        if opts.force {
            wipe_destination_tables(&tx)?;
        } else {
            return Err("import requires an empty destination (pass --force to replace existing data)".into());
        }
    }

    let ctx = ImportCtx {
        source: &source,
        tx: &tx,
        source_home: opts.source_home.as_deref(),
        dest_home: &opts.dest_home,
    };

    // Core families (in FK dependency order)
    core_projects::run(&ctx, &mut report)?;
    settings_config::run(&ctx, &mut report)?;
    chat_sessions::run(&ctx, &mut report)?;
    accounts::run(&ctx, &mut report)?;
    connections_mcp::run(&ctx, &mut report)?;

    // Peer extension families (owned by ppm-server/src/import_ext/ on p15-cutover-b)
    crate::import_ext::run(&ctx, &mut report)?;

    record_intentionally_skipped(ctx.source, &mut report)?;

    // Verify no deferred foreign-key violation before committing.
    let fk_errors: i64 =
        tx.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| r.get(0))?;
    if fk_errors > 0 {
        return Err(format!("import aborted: {fk_errors} foreign key constraint violation(s)").into());
    }

    tx.commit()?;

    // Copy on-disk account & runtime directories only after the DB transaction commits cleanly.
    accounts::copy_dirs(opts.source_home.as_deref(), &opts.dest_home, &mut report)?;
    disk_dirs::run(
        opts.source_home.as_deref(),
        &opts.dest_home,
        opts.include_large_dbs,
        &mut report,
    )?;

    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{database::secret_box, protected::Protected, schedules::secrets};
    use serde_json::json;

    fn make_full_source(src_db: &Path, src_home: &Path) {
        fs::create_dir_all(src_home.join("codex-accounts/cx-1")).unwrap();
        fs::create_dir_all(src_home.join("memory/global")).unwrap();
        fs::create_dir_all(src_home.join("avatars")).unwrap();
        fs::write(src_home.join("codex-accounts/cx-1/auth.json"), "{\"ok\":true}").unwrap();
        fs::write(src_home.join("memory/global/m1.md"), "# mem\n").unwrap();
        fs::write(src_home.join("approval-rules.json"), "{}").unwrap();

        // Companion query-audit.db
        {
            let qdb = Connection::open(src_home.join("query-audit.db")).unwrap();
            qdb.execute_batch(
                "PRAGMA journal_mode=WAL;
                 CREATE TABLE query_log(id INTEGER PRIMARY KEY, sql TEXT);
                 INSERT INTO query_log VALUES(1, 'SELECT 1');",
            )
            .unwrap();
        }

        // Encrypt tokens/configs using TS account-crypto format (`account.key` in src_home)
        let enc_access = secrets::encrypt(src_home, "sk-ant-oat-secret-access").unwrap();
        let enc_refresh = secrets::encrypt(src_home, "sk-ant-ort-secret-refresh").unwrap();
        let enc_empty_refresh = secrets::encrypt(src_home, "").unwrap();
        let enc_pg = secrets::encrypt(
            src_home,
            &json!({"type":"postgres","host":"db.example.internal","port":5432,"database":"app","user":"ro","password":"pg-secret-pw"}).to_string(),
        )
        .unwrap();
        let enc_sqlite = secrets::encrypt(
            src_home,
            &json!({"type":"sqlite","path":"/tmp/local.db"}).to_string(),
        )
        .unwrap();

        let conn = Connection::open(src_db).unwrap();
        let codex_home = src_home.join("codex-accounts/cx-1");
        conn.execute_batch(
            "CREATE TABLE projects(id INTEGER PRIMARY KEY, path TEXT, name TEXT, color TEXT, sort_order INTEGER, created_at TEXT, default_tag_id INTEGER, settings TEXT, image TEXT);
             CREATE TABLE workspace_state(project_name TEXT PRIMARY KEY, layout_json TEXT, updated_at TEXT);
             CREATE TABLE project_tags(id INTEGER PRIMARY KEY, project_path TEXT, name TEXT, color TEXT, sort_order INTEGER, created_at TEXT);
             CREATE TABLE slash_recents(project_path TEXT, item_name TEXT, item_type TEXT, used_at INTEGER, use_count INTEGER);
             CREATE TABLE approval_rules(id TEXT PRIMARY KEY, project_key TEXT, project_name TEXT, kind TEXT, pattern TEXT, label TEXT, created_at INTEGER, created_via TEXT, last_used_at INTEGER, use_count INTEGER);
             CREATE TABLE approval_pattern_tallies(project_key TEXT, kind TEXT, pattern TEXT, approvals INTEGER, last_at INTEGER);
             CREATE TABLE themes(id TEXT PRIMARY KEY, name TEXT, mode TEXT, source TEXT, data_json TEXT, created_at INTEGER, updated_at INTEGER);
             CREATE TABLE extensions(id TEXT PRIMARY KEY, version TEXT, display_name TEXT, description TEXT, icon TEXT, enabled INTEGER, manifest TEXT, installed_at TEXT, updated_at TEXT);
             CREATE TABLE config(key TEXT PRIMARY KEY, value TEXT);
             CREATE TABLE session_metadata(session_id TEXT PRIMARY KEY, project_name TEXT, project_path TEXT, created_at TEXT, tag_id INTEGER, unread_count INTEGER, unread_type TEXT, last_known_title TEXT, model TEXT, provider_id TEXT, codex_account_id TEXT, effort TEXT, thinking_budget INTEGER, cleared_from TEXT, account_id TEXT, migrated_to TEXT, design_slug TEXT, permission_mode TEXT, spawned_by TEXT, spawn_depth INTEGER, assistant INTEGER, created_by_extension TEXT);
             CREATE TABLE session_titles(session_id TEXT PRIMARY KEY, title TEXT, updated_at TEXT);
             CREATE TABLE session_pins(session_id TEXT PRIMARY KEY, pinned_at TEXT);
             CREATE TABLE session_branches(child_id TEXT PRIMARY KEY, parent_id TEXT, fork_msg_id TEXT, root_id TEXT, created_at TEXT, fork_ordinal INTEGER, kind TEXT);
             CREATE TABLE chat_drafts(project_path TEXT, session_id TEXT, content TEXT, attachments TEXT, updated_at TEXT, voice TEXT);
             CREATE TABLE accounts(id TEXT PRIMARY KEY, label TEXT, email TEXT, access_token TEXT, refresh_token TEXT, expires_at INTEGER, status TEXT, cooldown_until INTEGER, priority INTEGER, total_requests INTEGER, last_used_at INTEGER, created_at INTEGER, profile_json TEXT, granted_at INTEGER, refresh_expires_at INTEGER, reauth_required INTEGER);
             CREATE TABLE codex_accounts(id TEXT PRIMARY KEY, label TEXT, type TEXT, home TEXT, plan_type TEXT, creds_enc TEXT, added_at TEXT, status TEXT, daily_guard_enabled INTEGER);
             CREATE TABLE antigravity_accounts(id TEXT PRIMARY KEY, label TEXT, email TEXT, plan_type TEXT, home TEXT, status TEXT, added_at TEXT);
             CREATE TABLE connections(id INTEGER PRIMARY KEY, type TEXT, name TEXT, connection_config TEXT, group_name TEXT, color TEXT, sort_order INTEGER, created_at TEXT, updated_at TEXT, readonly INTEGER, ai_access INTEGER);
             CREATE TABLE connection_table_cache(id INTEGER PRIMARY KEY, connection_id INTEGER, table_name TEXT, schema_name TEXT, row_count INTEGER, cached_at TEXT);
             CREATE TABLE mcp_servers(name TEXT PRIMARY KEY, transport TEXT, config TEXT, created_at TEXT, updated_at TEXT);
             CREATE TABLE turn_usage(id INTEGER PRIMARY KEY);
             CREATE TABLE claude_limit_snapshots(id INTEGER PRIMARY KEY);",
        )
        .unwrap();

        conn.execute(
            "INSERT INTO projects VALUES(1, '/work/demo', 'demo', '#3b82f6', 0, '2026-12-01', 10, '{\"files\":{\"useIgnoreFiles\":false},\"taskJiraSite\":\"acme\"}', NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO workspace_state VALUES('demo', '{\"grid\":[[\"p1\"]],\"panels\":{\"p1\":{\"tabs\":[{\"id\":\"t1\",\"type\":\"chat\",\"metadata\":{\"providerId\":\"codex\",\"sessionId\":\"cx-live\"}}]}}}', '2026-12-03T00:00:00Z')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO workspace_state VALUES('deleted-proj', '{\"grid\":[],\"panels\":{}}', '2026-12-01')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO project_tags VALUES(10, '/work/demo', 'Backend', '#22c55e', 0, '2026-12-01')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO project_tags VALUES(11, '/work/deleted', 'Ghost', '#111111', 0, '2026-12-01')",
            [],
        )
        .unwrap();
        // Duplicate (project_path, item_name) with different item_type
        conn.execute("INSERT INTO slash_recents VALUES('/work/demo', 'plan', 'cmd', 100, 1)", []).unwrap();
        conn.execute("INSERT INTO slash_recents VALUES('/work/demo', 'plan', 'skill', 250, 2)", []).unwrap();
        conn.execute(
            "INSERT INTO approval_rules VALUES('11111111-1111-4111-8111-111111111111','/work/demo','demo','bash','git status','git status',1700,'ui',1800,3)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO approval_pattern_tallies VALUES('/work/demo','bash','git status',5,1800)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO extensions VALUES('@ppm/ext-git-graph','1.0.0','Git Graph',NULL,NULL,1,'{}','2026-12-01','2026-12-01')",
            [],
        )
        .unwrap();

        // Config keys: auth, ai (with journal), raw string account_strategy, proxy, obsolete
        conn.execute("INSERT INTO config VALUES('auth', '{\"enabled\":true,\"token\":\"super-secret-auth-tok\"}')", []).unwrap();
        conn.execute("INSERT INTO config VALUES('ai', '{\"default_provider\":\"claude\",\"journal\":{\"daily_summary\":true,\"summary_time\":\"23:00\"}}')", []).unwrap();
        conn.execute("INSERT INTO config VALUES('account_strategy', 'round-robin')", []).unwrap();
        conn.execute("INSERT INTO config VALUES('port', '3210')", []).unwrap();
        conn.execute("INSERT INTO config VALUES('proxy_enabled', 'true')", []).unwrap();
        conn.execute("INSERT INTO config VALUES('ppmbot_migrated', '{\"done\":true}')", []).unwrap();

        // Chat sessions: Claude, migrated Codex pair (cx-old -> cx-live), orphan project, assistant
        conn.execute(
            "INSERT INTO session_metadata VALUES('cl-1','demo','/work/demo','2026-12-01 10:00:00',10,0,NULL,'Claude Chat',NULL,'claude',NULL,NULL,NULL,NULL,'acc-1',NULL,'my-design','bypassPermissions',NULL,0,0,NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_metadata VALUES('cx-old','demo','/work/demo','2026-12-02 09:00:00',NULL,0,NULL,NULL,NULL,'codex','cx-1',NULL,NULL,NULL,NULL,'cx-live',NULL,'default','cl-1',1,0,NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_metadata VALUES('cx-live',NULL,'/work/demo','2026-12-02 09:00:05',10,2,'done','Codex Live',NULL,'codex','cx-1',NULL,NULL,NULL,NULL,NULL,NULL,'default',NULL,0,0,NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_metadata VALUES('orphan-1','deleted-proj','/work/deleted','2026-12-01 01:00:00',NULL,0,NULL,'Orphan',NULL,'claude',NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,0,0,NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_metadata VALUES('asst-1','__assistant__',NULL,'2026-12-02 08:00:00',NULL,0,NULL,'Assistant Desk',NULL,'claude',NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,0,1,NULL)",
            [],
        )
        .unwrap();
        conn.execute("INSERT INTO session_titles VALUES('cx-live','Renamed Codex','2026-12-02')", []).unwrap();
        conn.execute("INSERT INTO session_pins VALUES('cx-live','2026-12-02 10:00:00')", []).unwrap();
        conn.execute("INSERT INTO session_branches VALUES('fork-1','cl-1','m1','cl-1','2026-12-02',1,'fork')", []).unwrap();
        conn.execute("INSERT INTO chat_drafts VALUES('/work/demo','cl-1','draft text','[]','2026-12-02',NULL)", []).unwrap();

        // Accounts (one with refresh token, one setup-token with encrypted empty refresh_token)
        conn.execute(
            "INSERT INTO accounts VALUES('acc-1','Main','u@example.com',?1,?2,1900000000,'active',NULL,0,42,1800000000,1700000000,'{\"account\":{\"email\":\"u@example.com\"}}',1700000000,1950000000,0)",
            params![enc_access, enc_refresh],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO accounts VALUES('acc-2','Setup','s@example.com',?1,?2,NULL,'active',NULL,0,1,NULL,1700000001,NULL,NULL,NULL,0)",
            params![enc_access, enc_empty_refresh],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO codex_accounts VALUES('cx-1','Codex Pro','chatgpt',?1,'plus',NULL,'2026-12-01 00:00:00','active',1)",
            params![codex_home.to_string_lossy().as_ref()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO antigravity_accounts VALUES('default','Default AG','ag@example.com','pro','','active','2026-12-01 00:00:00')",
            [],
        )
        .unwrap();

        // Connections + cache + MCP
        conn.execute(
            "INSERT INTO connections VALUES(4,'postgres','Prod PG',?1,'Prod','#ef4444',0,'2026-12-01','2026-12-01',1,1)",
            params![enc_pg],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO connections VALUES(7,'sqlite','Local DB',?1,'Local',NULL,1,'2026-12-01','2026-12-01',1,1)",
            params![enc_sqlite],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO connection_table_cache VALUES(1, 4, 'users', 'public', 120, '2026-12-02')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO mcp_servers VALUES('github','stdio','{\"command\":\"npx\"}','2026-12-01','2026-12-01')",
            [],
        )
        .unwrap();
        conn.execute("INSERT INTO turn_usage VALUES(1), (2)", []).unwrap();
        conn.execute("INSERT INTO claude_limit_snapshots VALUES(1)", []).unwrap();
    }

    #[test]
    fn full_core_import_maps_all_six_families_and_is_idempotent_with_force() {
        let tmp = tempfile::tempdir().unwrap();
        let src_db = tmp.path().join("src.db");
        let src_home = tmp.path().join("src-home");
        let dest_home = tmp.path().join("dest-home");
        fs::create_dir_all(&dest_home).unwrap();
        make_full_source(&src_db, &src_home);

        let opts = ImportOptions {
            source_db: src_db.clone(),
            source_home: Some(src_home.clone()),
            dest_home: dest_home.clone(),
            force: false,
            json: false,
            include_large_dbs: false,
        };
        let report = run_import(&opts).expect("full core import succeeds");

        // Report must never contain any secret values
        let report_json = serde_json::to_string(&report).unwrap();
        assert!(!report_json.contains("super-secret-auth-tok"));
        assert!(!report_json.contains("sk-ant-oat-secret-access"));
        assert!(!report_json.contains("pg-secret-pw"));

        let db = storage::open(&dest_home).unwrap();

        // 1. Auth & config/settings
        let token: String = db.query_row("SELECT token FROM auth", [], |r| r.get(0)).unwrap();
        assert_eq!(token, "super-secret-auth-tok");
        let strategy: Value = crate::basic::settings_store::get(&db, "account_strategy")
            .unwrap()
            .unwrap();
        assert_eq!(strategy, json!("round-robin"));
        let ai: Value = crate::basic::settings_store::get(&db, "ai").unwrap().unwrap();
        assert_eq!(ai["journal"]["daily_summary"], json!(true));
        let proxy_en: String = db
            .query_row("SELECT value FROM config WHERE key='proxy_enabled'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(proxy_en, "true");

        // 2. Projects, project_settings, workspace, tags, slash_recents, approvals
        let (color, default_tag): (Option<String>, Option<i64>) = db
            .query_row(
                "SELECT color, default_tag_id FROM projects WHERE name='demo'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(color.as_deref(), Some("#3b82f6"));
        assert_eq!(default_tag, Some(10));
        let extra: String = db
            .query_row("SELECT extra FROM project_settings WHERE name='demo'", [], |r| r.get(0))
            .unwrap();
        assert!(extra.contains("taskJiraSite"));
        let ws: String = db
            .query_row("SELECT layout FROM workspace WHERE project='demo'", [], |r| r.get(0))
            .unwrap();
        assert!(ws.contains("providerId"), "workspace metadata preserved");
        let used: i64 = db
            .query_row("SELECT used FROM slash_recents WHERE project='demo' AND name='plan'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(used, 250);

        // 3. Chat sessions: migrated pair folded into 1 row, orphan NOT leaked into __assistant__
        let total_sessions: i64 = db
            .query_row("SELECT count(*) FROM chat_sessions", [], |r| r.get(0))
            .unwrap();
        assert_eq!(total_sessions, 3); // cl-1, cx-old(->cx-live), asst-1
        let asst_sessions: i64 = db
            .query_row("SELECT count(*) FROM chat_sessions WHERE project IS NULL", [], |r| r.get(0))
            .unwrap();
        assert_eq!(asst_sessions, 1); // ONLY asst-1, never orphan-1!
        let cx_thread: String = db
            .query_row("SELECT thread_id FROM codex_sessions WHERE id='cx-old'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(cx_thread, "cx-live");
        let cx_title: String = db
            .query_row("SELECT title FROM chat_sessions WHERE id='cx-old'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(cx_title, "Renamed Codex");
        assert_eq!(report.skipped.get("orphan_sessions"), Some(&1));

        // 4. Accounts + path rewriting + dir copy
        let claude_creds_enc: String = db
            .query_row(
                "SELECT credentials FROM managed_accounts WHERE provider='claude' AND id='acc-1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let claude_creds: Value =
            serde_json::from_str(&secrets::decrypt(&dest_home, &claude_creds_enc).unwrap()).unwrap();
        assert_eq!(claude_creds["accessToken"], json!("sk-ant-oat-secret-access"));
        assert_eq!(claude_creds["refreshToken"], json!("sk-ant-ort-secret-refresh"));

        let setup_creds_enc: String = db
            .query_row(
                "SELECT credentials FROM managed_accounts WHERE provider='claude' AND id='acc-2'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let setup_creds: Value =
            serde_json::from_str(&secrets::decrypt(&dest_home, &setup_creds_enc).unwrap()).unwrap();
        assert_eq!(setup_creds["refreshToken"], json!(""));

        let codex_meta: Value = serde_json::from_str(
            &db.query_row(
                "SELECT metadata FROM managed_accounts WHERE provider='codex' AND id='cx-1'",
                [],
                |r| r.get::<_, String>(0),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            codex_meta["home"],
            json!(dest_home.join("codex-accounts/cx-1").to_string_lossy())
        );
        assert!(dest_home.join("codex-accounts/cx-1/auth.json").is_file());
        // Source untouched
        assert!(src_home.join("codex-accounts/cx-1/auth.json").is_file());

        // 5. DB connections re-sealed with secret_box + sqlite_sequence synced + MCP
        let sealed_pg: String = db
            .query_row("SELECT config FROM saved_servers WHERE id=4", [], |r| r.get(0))
            .unwrap();
        assert!(sealed_pg.starts_with("ppmrs1:"));
        let user_home = crate::platform::user_home_dir().unwrap();
        let guard = Protected::new(&dest_home, &user_home).unwrap();
        let db_key = secret_box::load_key(&dest_home, &guard).unwrap();
        let plain_pg: Value =
            serde_json::from_str(&secret_box::open(&db_key, &sealed_pg).unwrap()).unwrap();
        assert_eq!(plain_pg["password"], json!("pg-secret-pw"));
        let seq: i64 = db
            .query_row("SELECT seq FROM sqlite_sequence WHERE name='saved_sqlite'", [], |r| r.get(0))
            .unwrap();
        assert!(seq >= 7);
        let cached_tables: i64 = db
            .query_row("SELECT count(*) FROM saved_server_tables WHERE connection_id=4", [], |r| r.get(0))
            .unwrap();
        assert_eq!(cached_tables, 1);
        let mcp_count: i64 = db
            .query_row("SELECT count(*) FROM mcp_servers WHERE name='github'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mcp_count, 1);

        // 6. On-disk dirs & query-audit.db snapshot
        assert!(dest_home.join("memory/global/m1.md").is_file());
        assert!(dest_home.join("approval-rules.json").is_file());
        assert!(dest_home.join("query-audit.db").is_file());
        let qdb = Connection::open(dest_home.join("query-audit.db")).unwrap();
        let qcount: i64 = qdb.query_row("SELECT count(*) FROM query_log", [], |r| r.get(0)).unwrap();
        assert_eq!(qcount, 1);

        // Refusal without --force, idempotent re-run with --force
        assert!(run_import(&opts).is_err());
        let forced = run_import(&ImportOptions { force: true, ..opts }).expect("--force succeeds");
        assert_eq!(forced.counts.get("projects"), Some(&1));
        assert_eq!(forced.counts.get("chat_sessions"), Some(&3));
        assert_eq!(forced.skipped.get("turn_usage"), Some(&2));
        assert_eq!(forced.skipped.get("claude_limit_snapshots"), Some(&1));
    }

    #[test]
    fn parse_cli_args_flags_and_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let sh = tmp.path().join("src-home");
        fs::create_dir_all(&sh).unwrap();
        let args = vec![
            "--from".into(),
            "/tmp/a.db".into(),
            "--source-home".into(),
            sh.to_string_lossy().into_owned(),
            "--force".into(),
            "--json".into(),
            "--include-large-dbs".into(),
        ];
        let opts = parse_cli_args(&args, tmp.path()).unwrap();
        assert_eq!(opts.source_db, PathBuf::from("/tmp/a.db"));
        assert_eq!(opts.source_home, Some(sh));
        assert!(opts.force);
        assert!(opts.json);
        assert!(opts.include_large_dbs);

        let bad = parse_cli_args(&["--bogus".into()], tmp.path());
        assert!(bad.is_err());
    }

    #[test]
    fn rewrite_home_path_and_copy_helpers() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("old-home");
        let dst = tmp.path().join("new-home");
        fs::create_dir_all(src.join("codex-accounts/a1")).unwrap();
        fs::write(src.join("account.key"), "0".repeat(64)).unwrap();
        fs::write(src.join("codex-accounts/a1/auth.json"), "{}").unwrap();

        let rewritten = rewrite_home_path(
            &src.join("codex-accounts/a1").to_string_lossy(),
            Some(&src),
            &dst,
        );
        assert_eq!(rewritten, dst.join("codex-accounts/a1").to_string_lossy());
        assert_eq!(rewrite_home_path("/elsewhere/x", Some(&src), &dst), "/elsewhere/x");

        let mut report = ImportReport::default();
        assert!(ensure_account_key(Some(&src), &dst, &mut report).unwrap());
        assert!(!ensure_account_key(Some(&src), &dst, &mut report).unwrap());
        assert_eq!(report.copied_files, vec!["account.key"]);

        let n = copy_dir_recursive(&src.join("codex-accounts"), &dst.join("codex-accounts"), true).unwrap();
        assert_eq!(n, 1);
        assert!(dst.join("codex-accounts/a1/auth.json").is_file());
    }
}
