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
use crate::storage::{self, platform_win, Result};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, Transaction};
use serde::Serialize;
use serde_json::{json, Value};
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
}

#[allow(dead_code)]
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

    #[allow(dead_code)]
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
            other => {
                return Err(format!(
                    "unknown import-snapshot argument: {other}\nusage: ppm-server import-snapshot [--from <snapshot.db>] [--source-home <dir>] [--force] [--json]"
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

#[allow(dead_code)]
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

#[allow(dead_code)]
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

#[allow(dead_code)]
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
#[allow(dead_code)]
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
/// symlinks. Never modifies `src`. Overwrites existing regular files in `dst`
/// so repeated `--force` imports stay idempotent. Returns count of copied files.
#[allow(dead_code)]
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
            if private_dirs {
                let bytes = fs::read(&child_src)?;
                let _ = fs::remove_file(&child_dst);
                let mut f = platform_win::open_private_create_new(&child_dst)?;
                f.write_all(&bytes)?;
            } else {
                fs::copy(&child_src, &child_dst)?;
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
    // Ensure database saved-connections tables exist inside dest before empty check / import.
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

    // Baseline core import (being replaced by per-family submodules on p15-cutover).
    import_baseline(&ctx, &mut report)?;

    // Peer extension families (owned by ppm-server/src/import_ext/ on p15-cutover-b).
    crate::import_ext::run(&ctx, &mut report)?;

    record_intentionally_skipped(ctx.source, &mut report)?;

    // Verify no deferred foreign-key violation before committing.
    let fk_errors: i64 = tx.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| r.get(0))?;
    if fk_errors > 0 {
        return Err(format!("import aborted: {fk_errors} foreign key constraint violation(s)").into());
    }

    tx.commit()?;
    Ok(report)
}

// ---------------------------------------------------------------------------
// Baseline core import (preserved from original import.rs until core families land)
// ---------------------------------------------------------------------------

fn select(v: &Value, keys: &[&str]) -> Value {
    let mut out = json!({});
    for key in keys {
        if let Some(x) = v.get(key) {
            if x.is_string() || x.is_boolean() || x.is_number() {
                out[key] = x.clone();
            }
        }
    }
    out
}

fn strings(v: &Value) -> Value {
    Value::Array(
        v.as_array()
            .into_iter()
            .flatten()
            .filter(|x| x.is_string())
            .cloned()
            .collect(),
    )
}

fn filters(v: &Value) -> Value {
    let mut out = select(v, &["useIgnoreFiles"]);
    for k in ["filesExclude", "searchExclude"] {
        if v[k].is_array() {
            out[k] = strings(&v[k]);
        }
    }
    out
}

fn panel(v: &Value) -> Value {
    let mut p = select(v, &["id", "activeTabId"]);
    if p.get("activeTabId").is_none() {
        p["activeTabId"] = Value::Null;
    }
    p["tabHistory"] = strings(&v["tabHistory"]);
    p["tabs"] = Value::Array(
        v["tabs"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|t| {
                let mut tab = select(
                    t,
                    &["id", "type", "title", "projectId", "closable", "pinned"],
                );
                tab["metadata"] = select(
                    &t["metadata"],
                    &["filePath", "path", "sessionId", "projectName", "language"],
                );
                tab
            })
            .collect(),
    );
    p
}

fn layout(v: &Value) -> Value {
    let mut out = select(v, &["focusedPanelId"]);
    out["grid"] = Value::Array(
        v["grid"]
            .as_array()
            .into_iter()
            .flatten()
            .map(strings)
            .collect(),
    );
    out["panels"] = json!({});
    if let Some(panels) = v["panels"].as_object() {
        for (id, p) in panels {
            out["panels"][id] = panel(p);
        }
    }
    if v["dock"].is_object() {
        out["dock"] = select(&v["dock"], &["visible", "height"]);
    }
    if v["dockPanel"].is_object() {
        out["dockPanel"] = panel(&v["dockPanel"]);
    }
    out
}

fn import_baseline(ctx: &ImportCtx<'_>, report: &mut ImportReport) -> Result<()> {
    if table_exists(ctx.source, "projects")? {
        let mut stmt = ctx.source.prepare(
            "SELECT name,path,sort_order,image,settings FROM projects ORDER BY sort_order,id",
        )?;
        let mut rows = stmt.query([])?;
        let mut count = 0;
        while let Some(r) = rows.next()? {
            let raw = r
                .get::<_, Option<String>>(4)?
                .unwrap_or_else(|| "{}".into());
            let settings: Value = serde_json::from_str(&raw)?;
            let f = filters(&settings["files"]);
            let image = r.get::<_, Option<String>>(3)?.filter(|s| {
                s.strip_suffix(".webp")
                    .is_some_and(|v| v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit()))
            });
            ctx.tx.execute(
                "INSERT INTO projects(name,path,sort_order,image,filters) VALUES(?1,?2,?3,?4,?5)",
                params![
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    image,
                    f.to_string()
                ],
            )?;
            count += 1;
        }
        report.add_count("projects", count);
    }

    if table_exists(ctx.source, "workspace_state")? {
        let mut stmt = ctx
            .source
            .prepare("SELECT project_name,layout_json,updated_at FROM workspace_state")?;
        let mut rows = stmt.query([])?;
        let mut count = 0;
        while let Some(r) = rows.next()? {
            let v = layout(&serde_json::from_str(&r.get::<_, String>(1)?)?);
            let n = ctx.tx.execute(
                "INSERT INTO workspace SELECT name,?2,?3 FROM projects WHERE name=?1",
                params![
                    r.get::<_, String>(0)?,
                    v.to_string(),
                    r.get::<_, String>(2)?
                ],
            )?;
            count += n;
        }
        report.add_count("workspace", count);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_source_db(path: &Path) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE projects(id INTEGER PRIMARY KEY, name TEXT, path TEXT, sort_order INTEGER, image TEXT, settings TEXT);
             CREATE TABLE workspace_state(project_name TEXT PRIMARY KEY, layout_json TEXT, updated_at TEXT);
             CREATE TABLE config(key TEXT PRIMARY KEY, value TEXT);
             CREATE TABLE turn_usage(id INTEGER PRIMARY KEY);
             INSERT INTO projects VALUES(1, 'demo', '/tmp/demo', 0, NULL, '{}');
             INSERT INTO workspace_state VALUES('demo', '{\"grid\":[],\"panels\":{}}', '2026-12-03T00:00:00Z');
             INSERT INTO turn_usage VALUES(1), (2);",
        )
        .unwrap();
    }

    #[test]
    fn import_refuses_non_empty_without_force_and_succeeds_with_force() {
        let tmp = tempfile::tempdir().unwrap();
        let src_db = tmp.path().join("src.db");
        let dest_home = tmp.path().join("dest");
        fs::create_dir_all(&dest_home).unwrap();
        make_source_db(&src_db);

        let opts = ImportOptions {
            source_db: src_db.clone(),
            source_home: None,
            dest_home: dest_home.clone(),
            force: false,
            json: false,
        };
        let first = run_import(&opts).expect("first import succeeds");
        assert_eq!(first.counts.get("projects"), Some(&1));
        assert_eq!(first.counts.get("workspace"), Some(&1));
        assert_eq!(first.skipped.get("turn_usage"), Some(&2));

        let err = run_import(&opts).unwrap_err().to_string();
        assert!(err.contains("empty destination"), "unexpected error: {err}");

        let forced = run_import(&ImportOptions { force: true, ..opts }).expect("--force succeeds");
        assert_eq!(forced.counts.get("projects"), Some(&1));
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
        ];
        let opts = parse_cli_args(&args, tmp.path()).unwrap();
        assert_eq!(opts.source_db, PathBuf::from("/tmp/a.db"));
        assert_eq!(opts.source_home, Some(sh));
        assert!(opts.force);
        assert!(opts.json);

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
