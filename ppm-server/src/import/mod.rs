//! Snapshot importer: builds a complete `ppm-rs` home directory offline in a
//! sibling temporary directory (`<dest>.importing-<pid>-<rand>`) and publishes
//! it atomically with a single `rename()` onto `<dest>`.
//!
//! Safety invariants:
//! - Never modifies the source database or `--source-home` (copies the snapshot
//!   into a private temp dir, opens it `SQLITE_OPEN_READ_ONLY` with
//!   `PRAGMA query_only=ON; PRAGMA trusted_schema=OFF;`, and reads `account.key`
//!   strictly read-only).
//! - Validates a supported TypeScript `ppm.db` schema and rejects overlapping
//!   canonical source/destination paths before taking locks or writing anything.
//! - Refuses any destination `<dest>` that already exists: nothing is ever
//!   written into an existing home.
//! - Serializes concurrent imports per destination via an exclusive lock on
//!   `<dest>.lock` (`flock` on Unix, exclusive share mode on Windows).
//! - Builds DB (checkpointed and switched to `journal_mode=DELETE` so no WAL
//!   sidecars remain), keys, and all copied dirs inside `<dest>.importing-*` on
//!   the same filesystem, fsyncs, then performs a single `rename()` onto `<dest>`
//!   and fsyncs the parent directory.
//! - On any failure, or when finding a stale `<dest>.importing-*` left by a
//!   previously killed run, removes only that temp directory.
//! - Never prints tokens, passwords, keys, or other secrets in reports or logs.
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
    pub json: bool,
    pub include_large_dbs: bool,
}

pub struct ImportCtx<'a> {
    pub source: &'a Connection,
    pub tx: &'a Transaction<'a>,
    pub source_home: Option<&'a Path>,
    /// Final destination home path (use for rewriting persisted paths in DB rows).
    pub dest_home: &'a Path,
    /// Offline staging directory where DB, keys, and files are being built before `rename()`.
    pub work_home: &'a Path,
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
            "--json" => json_out = true,
            "--include-large-dbs" => include_large_dbs = true,
            other => {
                return Err(format!(
                    "unknown import-snapshot argument: {other}\nusage: ppm-server import-snapshot [--from <snapshot.db>] [--source-home <dir>] [--json] [--include-large-dbs]"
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
/// `src`. Returns count of copied files.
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
            fs::copy(&child_src, &child_dst)?;
            #[cfg(unix)]
            if private_dirs {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&child_dst, fs::Permissions::from_mode(0o600))?;
            }
            copied += 1;
        }
    }
    Ok(copied)
}

/// Decrypts a TS `account-crypto.ts` ciphertext (`iv:tag:ct` hex) using an
/// EXISTING `<home>/account.key` strictly read-only. NEVER creates `account.key`
/// when absent (unlike `schedules::secrets::decrypt`, which auto-generates a key).
pub(crate) fn decrypt_with_readonly_key(home: &Path, encoded: &str) -> Result<String> {
    use aes_gcm::{aead::Aead, Aes256Gcm, KeyInit, Nonce};

    fn unhex(text: &str) -> Option<Vec<u8>> {
        if text.len() % 2 != 0 {
            return None;
        }
        (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok())
            .collect()
    }

    let key_path = home.join("account.key");
    let meta = fs::symlink_metadata(&key_path)?;
    if platform_win::is_symlink_or_reparse(&meta) || !meta.is_file() {
        return Err("account.key is not a regular file".into());
    }
    let key_text = fs::read_to_string(&key_path)?;
    let key_bytes: [u8; 32] = unhex(key_text.trim())
        .ok_or("account.key is not valid hex")?
        .try_into()
        .map_err(|_| "account.key is not 32 bytes")?;

    let parts: Vec<&str> = encoded.split(':').collect();
    let [iv_hex, tag_hex, ct_hex] = parts[..] else {
        return Err("invalid encrypted format".into());
    };
    let iv = unhex(iv_hex).ok_or("bad iv")?;
    let tag = unhex(tag_hex).ok_or("bad tag")?;
    let mut sealed = unhex(ct_hex).ok_or("bad ciphertext")?;
    if iv.len() != 12 || tag.len() != 16 {
        return Err("bad iv or tag length".into());
    }
    sealed.extend_from_slice(&tag);
    let cipher = Aes256Gcm::new_from_slice(&key_bytes).map_err(|e| e.to_string())?;
    let plain = cipher
        .decrypt(Nonce::from_slice(&iv), sealed.as_slice())
        .map_err(|_| "decryption failed")?;
    Ok(String::from_utf8(plain)?)
}

/// Copies `<source_home>/account.key` (mode 0600) into `<dest_home>/account.key`
/// if missing. Kept `pub(crate)` for standalone `import_ext` unit tests.
#[allow(dead_code)]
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
// Pre-flight validation (runs before taking locks or writing anything)
// ---------------------------------------------------------------------------

/// Verifies `source` looks like a genuine TypeScript `ppm.db` schema rather than
/// an unrelated SQLite file or a `ppm-rs.db`.
fn validate_source_schema(source: &Connection) -> Result<()> {
    let has_projects = table_exists(source, "projects")?
        && column_exists(source, "projects", "name")?
        && column_exists(source, "projects", "path")?;
    let has_config = table_exists(source, "config")?
        && column_exists(source, "config", "key")?
        && column_exists(source, "config", "value")?;
    if !has_projects || !has_config {
        return Err(
            "source database is not a supported TypeScript ppm.db snapshot (missing required projects/config tables)"
                .into(),
        );
    }
    let looks_like_ppm_rs = (table_exists(source, "managed_accounts")?
        && !table_exists(source, "accounts")?)
        || (table_exists(source, "saved_servers")? && !table_exists(source, "connections")?);
    if looks_like_ppm_rs {
        return Err(
            "source database appears to be a ppm-rs.db rather than a TypeScript ppm.db snapshot"
                .into(),
        );
    }
    Ok(())
}

/// Canonicalizes `path`, or its deepest existing ancestor + remaining tail when
/// `path` does not exist yet.
fn canonicalize_best_effort(path: &Path) -> Result<PathBuf> {
    if path.exists() {
        return Ok(fs::canonicalize(path)?);
    }
    let mut cur = path.to_path_buf();
    let mut tail = Vec::new();
    while !cur.exists() {
        let Some(name) = cur.file_name() else {
            break;
        };
        tail.push(name.to_os_string());
        let Some(parent) = cur.parent() else {
            break;
        };
        cur = parent.to_path_buf();
    }
    let mut base = if cur.exists() {
        fs::canonicalize(&cur)?
    } else {
        cur
    };
    for part in tail.into_iter().rev() {
        base.push(part);
    }
    Ok(base)
}

/// Rejects existing destinations, symlinked destinations, overlapping canonical
/// source/destination roots, and `--from` paths inside destination.
fn validate_paths(
    source_db: &Path,
    source_home: Option<&Path>,
    dest_home: &Path,
) -> Result<(PathBuf, String)> {
    if fs::symlink_metadata(dest_home).is_ok() {
        return Err(format!(
            "destination home already exists: {} (remove it or choose a fresh path)",
            dest_home.display()
        )
        .into());
    }
    let parent = dest_home
        .parent()
        .ok_or_else(|| format!("destination home has no parent directory: {}", dest_home.display()))?;
    let name = dest_home
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .ok_or_else(|| format!("invalid destination home name: {}", dest_home.display()))?
        .to_string();

    if let Ok(pmeta) = fs::symlink_metadata(parent) {
        if platform_win::is_symlink_or_reparse(&pmeta) {
            return Err(format!(
                "destination parent directory must not be a symlink: {}",
                parent.display()
            )
            .into());
        }
    }

    let canon_dest = canonicalize_best_effort(dest_home)?;
    let canon_src_db = fs::canonicalize(source_db)?;
    if canon_src_db == canon_dest || canon_src_db.starts_with(&canon_dest) {
        return Err("snapshot --from must not reside inside the destination home directory".into());
    }

    if let Some(src_home) = source_home {
        let canon_src_home = fs::canonicalize(src_home)?;
        if canon_dest == canon_src_home
            || canon_dest.starts_with(&canon_src_home)
            || canon_src_home.starts_with(&canon_dest)
        {
            return Err(
                "--source-home and destination home must not overlap or alias each other".into(),
            );
        }
    }

    Ok((parent.to_path_buf(), name))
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

// ---------------------------------------------------------------------------
// Cross-process per-destination lock (`<dest>.lock`), stale cleanup & fsync
// ---------------------------------------------------------------------------

struct DestImportLock {
    #[cfg(unix)]
    _fd: rustix::fd::OwnedFd,
    #[cfg(not(unix))]
    _file: fs::File,
}

impl DestImportLock {
    fn acquire(lock_path: &Path) -> Result<Self> {
        #[cfg(unix)]
        {
            use rustix::fs::{flock, open, FlockOperation, Mode, OFlags};
            use rustix::io::Errno;
            let fd = open(
                lock_path,
                OFlags::CREATE | OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOFOLLOW,
                Mode::from_raw_mode(0o600),
            )
            .map_err(|e| format!("failed to open import lock {}: {e}", lock_path.display()))?;
            loop {
                match flock(&fd, FlockOperation::LockExclusive) {
                    Ok(()) => return Ok(Self { _fd: fd }),
                    Err(Errno::INTR) => continue,
                    Err(e) => {
                        return Err(
                            format!("failed to lock {}: {e}", lock_path.display()).into()
                        );
                    }
                }
            }
        }
        #[cfg(not(unix))]
        {
            #[cfg(windows)]
            use std::os::windows::fs::OpenOptionsExt;
            let mut opts = fs::OpenOptions::new();
            opts.read(true).write(true).create(true);
            #[cfg(windows)]
            opts.share_mode(0);
            let file = opts
                .open(lock_path)
                .map_err(|e| format!("failed to lock {}: {e}", lock_path.display()))?;
            Ok(Self { _file: file })
        }
    }
}

/// Deletes ONLY our own offline temp dir on drop unless `.disarm()` was called
/// after the single `rename()` succeeded.
struct TempImportDirGuard {
    path: PathBuf,
    armed: bool,
}

impl TempImportDirGuard {
    fn new(path: PathBuf) -> Result<Self> {
        platform_win::create_private_dir_all(&path)?;
        Ok(Self { path, armed: true })
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempImportDirGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

/// Removes any stale `<name>.importing-*` temp dirs left in `parent` by a
/// previously killed run (called while holding `<dest>.lock`).
fn cleanup_stale_temp_dirs(parent: &Path, dest_name: &str) -> Result<()> {
    let prefix = format!("{dest_name}.importing-");
    let Ok(entries) = fs::read_dir(parent) else {
        return Ok(());
    };
    for entry in entries {
        let entry = entry?;
        let fname = entry.file_name();
        if !fname.to_string_lossy().starts_with(&prefix) {
            continue;
        }
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if !platform_win::is_symlink_or_reparse(&meta) && meta.is_dir() {
            fs::remove_dir_all(&path)?;
        }
    }
    Ok(())
}

fn sync_dir(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        fs::File::open(dir)?.sync_all()?;
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
    Ok(())
}

/// Ensures every critical DB/key file and the offline temp dir itself are durable
/// on disk before `rename(&temp_dir, &dest)`.
fn sync_temp_dir(temp_dir: &Path) -> Result<()> {
    for rel in [
        "ppm-rs.db",
        "account.key",
        "design-share.key",
        "query-audit.db",
        "search-index-v3.db",
        "session-trace.db",
        "secrets/db-connections.key",
    ] {
        let p = temp_dir.join(rel);
        if p.is_file() {
            #[cfg(unix)]
            {
                fs::File::open(&p)?.sync_all()?;
            }
            #[cfg(not(unix))]
            {
                fs::OpenOptions::new().read(true).write(true).open(&p)?.sync_all()?;
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        let dir_file = fs::File::open(temp_dir)?;
        let _ = rustix::fs::syncfs(&dir_file);
        dir_file.sync_all()?;
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        sync_dir(temp_dir)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Orchestrator
// ---------------------------------------------------------------------------

pub fn run_import(opts: &ImportOptions) -> Result<ImportReport> {
    run_import_with_publisher(opts, |temp_dir, dest| {
        fs::rename(temp_dir, dest)?;
        Ok(())
    })
}

fn run_import_with_publisher<FPublish>(
    opts: &ImportOptions,
    publish: FPublish,
) -> Result<ImportReport>
where
    FPublish: FnOnce(&Path, &Path) -> Result<()>,
{
    // 1. Validate & copy source DB read-only (zero writes to dest or parent).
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

    // 2. Validate TS source schema & path invariants BEFORE locking or creating anything.
    validate_source_schema(&source)?;
    let (parent, dest_name) = validate_paths(
        &opts.source_db,
        opts.source_home.as_deref(),
        &opts.dest_home,
    )?;

    fs::create_dir_all(&parent)?;
    // Re-check overlap now that `parent` exists canonically.
    let _ = validate_paths(
        &opts.source_db,
        opts.source_home.as_deref(),
        &opts.dest_home,
    )?;

    // 3. Serialize per destination with an exclusive lock on `<dest>.lock`.
    let lock_path = parent.join(format!("{dest_name}.lock"));
    let _lock = DestImportLock::acquire(&lock_path)?;

    // 4. Clean up any stale `<dest>.importing-*` left by a previously killed run,
    //    then re-check under the lock that `<dest>` does not exist.
    cleanup_stale_temp_dirs(&parent, &dest_name)?;
    if fs::symlink_metadata(&opts.dest_home).is_ok() {
        return Err(format!(
            "destination home already exists: {} (remove it or choose a fresh path)",
            opts.dest_home.display()
        )
        .into());
    }

    // 5. Build EVERYTHING offline inside `<parent>/<dest_name>.importing-<pid>-<rand>`.
    let temp_dir = parent.join(format!(
        "{dest_name}.importing-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    let mut temp_guard = TempImportDirGuard::new(temp_dir.clone())?;
    let mut report = ImportReport::default();

    // Stage account.key and all on-disk files/dirs directly into `temp_dir`.
    if let Some(ref sh) = opts.source_home {
        if copy_file_if_missing(
            &sh.join("account.key"),
            &temp_dir.join("account.key"),
            true,
        )? {
            report.copied_files.push("account.key".into());
        }
    }
    accounts::stage_dirs(opts.source_home.as_deref(), &temp_dir, &mut report)?;
    disk_dirs::stage(
        opts.source_home.as_deref(),
        &temp_dir,
        opts.include_large_dbs,
        &mut report,
    )?;
    crate::import_ext::stage_files(opts.source_home.as_deref(), &temp_dir, &mut report)?;

    // Build and commit `ppm-rs.db` offline inside `temp_dir`, then checkpoint and
    // switch to `journal_mode=DELETE` so no WAL/SHM sidecars remain when closed.
    {
        let mut dest_db = storage::open(&temp_dir)?;
        crate::database::ensure_schema_for_import(&dest_db)?;
        let tx = dest_db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let ctx = ImportCtx {
            source: &source,
            tx: &tx,
            source_home: opts.source_home.as_deref(),
            dest_home: &opts.dest_home,
            work_home: &temp_dir,
        };

        core_projects::run(&ctx, &mut report)?;
        settings_config::run(&ctx, &mut report)?;
        chat_sessions::run(&ctx, &mut report)?;
        accounts::run(&ctx, &mut report)?;
        connections_mcp::run(&ctx, &mut report)?;
        crate::import_ext::run(&ctx, &mut report)?;
        record_intentionally_skipped(ctx.source, &mut report)?;

        let fk_errors: i64 =
            tx.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| r.get(0))?;
        if fk_errors > 0 {
            return Err(
                format!("import aborted: {fk_errors} foreign key constraint violation(s)").into(),
            );
        }
        tx.commit()?;
        dest_db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA journal_mode=DELETE;")?;
    }

    // 6. Fsync the complete offline temp dir, publish with ONE `rename()`, fsync parent.
    sync_temp_dir(&temp_dir)?;
    publish(&temp_dir, &opts.dest_home)?;
    temp_guard.disarm();
    sync_dir(&parent)?;

    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{database::secret_box, protected::Protected, schedules::secrets};
    use serde_json::json;
    use std::sync::{Arc, Barrier};

    fn make_full_source(src_db: &Path, src_home: &Path) {
        fs::create_dir_all(src_home.join("codex-accounts/cx-1")).unwrap();
        fs::create_dir_all(src_home.join("memory/global")).unwrap();
        fs::create_dir_all(src_home.join("avatars")).unwrap();
        fs::write(src_home.join("codex-accounts/cx-1/auth.json"), "{\"ok\":true}").unwrap();
        fs::write(src_home.join("memory/global/m1.md"), "# mem\n").unwrap();
        fs::write(src_home.join("approval-rules.json"), "{}").unwrap();

        {
            let qdb = Connection::open(src_home.join("query-audit.db")).unwrap();
            qdb.execute_batch(
                "PRAGMA journal_mode=WAL;
                 CREATE TABLE query_log(id INTEGER PRIMARY KEY, sql TEXT);
                 INSERT INTO query_log VALUES(1, 'SELECT 1');",
            )
            .unwrap();
        }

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

        conn.execute("INSERT INTO config VALUES('auth', '{\"enabled\":true,\"token\":\"super-secret-auth-tok\"}')", []).unwrap();
        conn.execute("INSERT INTO config VALUES('ai', '{\"default_provider\":\"claude\",\"journal\":{\"daily_summary\":true,\"summary_time\":\"23:00\"}}')", []).unwrap();
        conn.execute("INSERT INTO config VALUES('account_strategy', 'round-robin')", []).unwrap();
        conn.execute("INSERT INTO config VALUES('port', '3210')", []).unwrap();
        conn.execute("INSERT INTO config VALUES('proxy_enabled', 'true')", []).unwrap();
        conn.execute("INSERT INTO config VALUES('ppmbot_migrated', '{\"done\":true}')", []).unwrap();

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

    fn importing_leftovers(parent: &Path) -> Vec<String> {
        fs::read_dir(parent)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".importing-"))
            .collect()
    }

    #[test]
    fn full_core_import_maps_all_six_families_and_refuses_existing_dest() {
        let tmp = tempfile::tempdir().unwrap();
        let src_db = tmp.path().join("src.db");
        let src_home = tmp.path().join("src-home");
        let dest_home = tmp.path().join("dest-home"); // MUST NOT exist beforehand
        make_full_source(&src_db, &src_home);

        let opts = ImportOptions {
            source_db: src_db.clone(),
            source_home: Some(src_home.clone()),
            dest_home: dest_home.clone(),
            json: false,
            include_large_dbs: false,
        };
        let report = run_import(&opts).expect("full core import succeeds");

        // Published DB must have no leftover WAL/SHM sidecars before first server open
        assert!(!dest_home.join("ppm-rs.db-wal").exists());
        assert!(!dest_home.join("ppm-rs.db-shm").exists());
        assert!(importing_leftovers(tmp.path()).is_empty());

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

        // 2. Projects, project_settings, workspace, tags, slash_recents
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
        assert!(ws.contains("providerId"));
        let used: i64 = db
            .query_row("SELECT used FROM slash_recents WHERE project='demo' AND name='plan'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(used, 250);

        // 3. Chat sessions: migrated pair folded into 1 row, orphan NOT leaked into __assistant__
        let total_sessions: i64 = db.query_row("SELECT count(*) FROM chat_sessions", [], |r| r.get(0)).unwrap();
        assert_eq!(total_sessions, 3);
        let asst_sessions: i64 = db.query_row("SELECT count(*) FROM chat_sessions WHERE project IS NULL", [], |r| r.get(0)).unwrap();
        assert_eq!(asst_sessions, 1);
        let cx_thread: String = db.query_row("SELECT thread_id FROM codex_sessions WHERE id='cx-old'", [], |r| r.get(0)).unwrap();
        assert_eq!(cx_thread, "cx-live");
        let cx_title: String = db.query_row("SELECT title FROM chat_sessions WHERE id='cx-old'", [], |r| r.get(0)).unwrap();
        assert_eq!(cx_title, "Renamed Codex");
        assert_eq!(report.skipped.get("orphan_sessions"), Some(&1));

        // 4. Accounts + path rewriting (to final dest_home, NOT temp dir!) + empty AES-GCM refresh_token
        let claude_creds_enc: String = db
            .query_row("SELECT credentials FROM managed_accounts WHERE provider='claude' AND id='acc-1'", [], |r| r.get(0))
            .unwrap();
        let claude_creds: Value =
            serde_json::from_str(&decrypt_with_readonly_key(&dest_home, &claude_creds_enc).unwrap()).unwrap();
        assert_eq!(claude_creds["accessToken"], json!("sk-ant-oat-secret-access"));
        assert_eq!(claude_creds["refreshToken"], json!("sk-ant-ort-secret-refresh"));

        let setup_creds_enc: String = db
            .query_row("SELECT credentials FROM managed_accounts WHERE provider='claude' AND id='acc-2'", [], |r| r.get(0))
            .unwrap();
        let setup_creds: Value =
            serde_json::from_str(&decrypt_with_readonly_key(&dest_home, &setup_creds_enc).unwrap()).unwrap();
        assert_eq!(setup_creds["refreshToken"], json!(""));

        let codex_meta: Value = serde_json::from_str(
            &db.query_row("SELECT metadata FROM managed_accounts WHERE provider='codex' AND id='cx-1'", [], |r| r.get::<_, String>(0))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            codex_meta["home"],
            json!(dest_home.join("codex-accounts/cx-1").to_string_lossy())
        );
        assert!(dest_home.join("codex-accounts/cx-1/auth.json").is_file());
        assert!(src_home.join("codex-accounts/cx-1/auth.json").is_file());

        // 5. DB connections re-sealed with secret_box + sqlite_sequence synced + MCP
        let sealed_pg: String = db.query_row("SELECT config FROM saved_servers WHERE id=4", [], |r| r.get(0)).unwrap();
        assert!(sealed_pg.starts_with("ppmrs1:"));
        let user_home = crate::platform::user_home_dir().unwrap();
        let guard = Protected::new(&dest_home, &user_home).unwrap();
        let db_key = secret_box::load_key(&dest_home, &guard).unwrap();
        let plain_pg: Value =
            serde_json::from_str(&secret_box::open(&db_key, &sealed_pg).unwrap()).unwrap();
        assert_eq!(plain_pg["password"], json!("pg-secret-pw"));
        let seq: i64 = db.query_row("SELECT seq FROM sqlite_sequence WHERE name='saved_sqlite'", [], |r| r.get(0)).unwrap();
        assert!(seq >= 7);
        assert_eq!(db.query_row::<i64, _, _>("SELECT count(*) FROM saved_server_tables WHERE connection_id=4", [], |r| r.get(0)).unwrap(), 1);
        assert_eq!(db.query_row::<i64, _, _>("SELECT count(*) FROM mcp_servers WHERE name='github'", [], |r| r.get(0)).unwrap(), 1);

        // 6. On-disk dirs & query-audit.db snapshot
        assert!(dest_home.join("memory/global/m1.md").is_file());
        assert!(dest_home.join("approval-rules.json").is_file());
        assert!(dest_home.join("query-audit.db").is_file());
        let qdb = Connection::open(dest_home.join("query-audit.db")).unwrap();
        assert_eq!(qdb.query_row::<i64, _, _>("SELECT count(*) FROM query_log", [], |r| r.get(0)).unwrap(), 1);
        assert_eq!(report.skipped.get("turn_usage"), Some(&2));
        assert_eq!(report.skipped.get("claude_limit_snapshots"), Some(&1));

        // Second run against the now-existing dest_home MUST be refused cleanly
        let err = run_import(&opts).unwrap_err().to_string();
        assert!(err.contains("already exists"), "unexpected err: {err}");
        assert!(importing_leftovers(tmp.path()).is_empty());
    }

    #[test]
    fn sentinel_concurrent_imports_one_wins_loser_leaves_nothing_behind() {
        let tmp = tempfile::tempdir().unwrap();
        let src_db = tmp.path().join("src.db");
        let src_home = tmp.path().join("src-home");
        let dest_home = tmp.path().join("race-dest");
        make_full_source(&src_db, &src_home);

        let barrier = Arc::new(Barrier::new(2));
        let mut handles = Vec::new();
        for _ in 0..2 {
            let b = barrier.clone();
            let opts = ImportOptions {
                source_db: src_db.clone(),
                source_home: Some(src_home.clone()),
                dest_home: dest_home.clone(),
                json: false,
                include_large_dbs: false,
            };
            handles.push(std::thread::spawn(move || {
                b.wait();
                run_import(&opts)
            }));
        }

        let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        let ok_count = results.iter().filter(|r| r.is_ok()).count();
        let err_count = results.iter().filter(|r| r.is_err()).count();
        assert_eq!((ok_count, err_count), (1, 1), "expected 1 winner + 1 loser");
        let err_msg = results
            .iter()
            .find_map(|r| r.as_ref().err())
            .unwrap()
            .to_string();
        assert!(err_msg.contains("already exists"), "unexpected loser error: {err_msg}");

        // Winner's keys, files, and DB MUST remain 100% intact, and ZERO temp dirs left!
        assert!(dest_home.join("account.key").is_file());
        assert!(secret_box::key_path(&dest_home).is_file());
        assert!(dest_home.join("codex-accounts/cx-1/auth.json").is_file());
        assert!(importing_leftovers(tmp.path()).is_empty());

        let db = storage::open(&dest_home).unwrap();
        let sealed_pg: String = db.query_row("SELECT config FROM saved_servers WHERE id=4", [], |r| r.get(0)).unwrap();
        let user_home = crate::platform::user_home_dir().unwrap();
        let guard = Protected::new(&dest_home, &user_home).unwrap();
        let db_key = secret_box::load_key(&dest_home, &guard).unwrap();
        let plain_pg: Value = serde_json::from_str(&secret_box::open(&db_key, &sealed_pg).unwrap()).unwrap();
        assert_eq!(plain_pg["password"], json!("pg-secret-pw"));
    }

    #[test]
    fn sentinel_rename_failure_cleans_temp_dir_and_leaves_dest_absent() {
        let tmp = tempfile::tempdir().unwrap();
        let src_db = tmp.path().join("src.db");
        let src_home = tmp.path().join("src-home");
        let dest_home = tmp.path().join("rename-fail-dest");
        make_full_source(&src_db, &src_home);

        let opts = ImportOptions {
            source_db: src_db,
            source_home: Some(src_home),
            dest_home: dest_home.clone(),
            json: false,
            include_large_dbs: false,
        };
        let err = run_import_with_publisher(&opts, |temp_dir, _dest| {
            // Complete offline staging exists right before rename fails
            assert!(temp_dir.join("ppm-rs.db").is_file());
            assert!(temp_dir.join("account.key").is_file());
            Err("injected rename failure (EXDEV/EACCES)".into())
        })
        .unwrap_err()
        .to_string();
        assert!(err.contains("injected rename failure"));
        assert!(!dest_home.exists(), "dest must remain absent on rename failure");
        assert!(importing_leftovers(tmp.path()).is_empty(), "temp dir must be cleaned up");
    }

    #[test]
    fn sentinel_killed_before_publish_dest_absent_and_next_run_succeeds() {
        let tmp = tempfile::tempdir().unwrap();
        let src_db = tmp.path().join("src.db");
        let src_home = tmp.path().join("src-home");
        let dest_home = tmp.path().join("killed-dest");
        make_full_source(&src_db, &src_home);

        // Simulate SIGKILL right before rename(): stale `<dest>.importing-*` left on disk,
        // Drop never ran, `<dest>` does not exist.
        let stale_dir = tmp.path().join("killed-dest.importing-999999-deadbeef");
        fs::create_dir_all(&stale_dir).unwrap();
        fs::write(stale_dir.join("ppm-rs.db"), b"partial-dead-run").unwrap();
        fs::write(stale_dir.join("account.key"), "0".repeat(64)).unwrap();
        assert!(!dest_home.exists());
        assert_eq!(importing_leftovers(tmp.path()).len(), 1);

        // Next run cleans up the stale temp dir under `<dest>.lock` and publishes cleanly!
        let report = run_import(&ImportOptions {
            source_db: src_db,
            source_home: Some(src_home),
            dest_home: dest_home.clone(),
            json: false,
            include_large_dbs: false,
        })
        .expect("next run after killed import succeeds");

        assert_eq!(report.counts.get("projects"), Some(&1));
        assert!(dest_home.join("ppm-rs.db").is_file());
        assert!(dest_home.join("account.key").is_file());
        assert!(!stale_dir.exists(), "stale .importing-* dir must be cleaned up");
        assert!(importing_leftovers(tmp.path()).is_empty());
    }

    #[test]
    fn sentinel_rejects_invalid_source_db() {
        let tmp = tempfile::tempdir().unwrap();
        let bogus_db = tmp.path().join("unrelated.db");
        {
            let c = Connection::open(&bogus_db).unwrap();
            c.execute_batch("CREATE TABLE unrelated(id INTEGER PRIMARY KEY);").unwrap();
        }
        let dest_home = tmp.path().join("bogus-dest");
        let err = run_import(&ImportOptions {
            source_db: bogus_db,
            source_home: None,
            dest_home: dest_home.clone(),
            json: false,
            include_large_dbs: false,
        })
        .unwrap_err()
        .to_string();
        assert!(err.contains("not a supported TypeScript ppm.db"), "unexpected err: {err}");
        assert!(!dest_home.exists());
        assert!(importing_leftovers(tmp.path()).is_empty());

        // Reject importing a ppm-rs.db as source
        let rs_home = tmp.path().join("existing-rs");
        fs::create_dir_all(&rs_home).unwrap();
        let _ = storage::open(&rs_home).unwrap();
        let rs_copy = tmp.path().join("ppm-rs-copy.db");
        fs::copy(rs_home.join("ppm-rs.db"), &rs_copy).unwrap();
        let dest2 = tmp.path().join("rs-dest2");
        let err2 = run_import(&ImportOptions {
            source_db: rs_copy,
            source_home: None,
            dest_home: dest2.clone(),
            json: false,
            include_large_dbs: false,
        })
        .unwrap_err()
        .to_string();
        assert!(err2.contains("ppm-rs.db"), "unexpected err2: {err2}");
        assert!(!dest2.exists());
    }

    #[test]
    fn sentinel_rejects_overlapping_or_aliased_source_and_dest_homes() {
        let tmp = tempfile::tempdir().unwrap();
        let src_db = tmp.path().join("src.db");
        let src_home = tmp.path().join("src-home");
        make_full_source(&src_db, &src_home);

        // (a) source_home == dest_home
        let err_same = run_import(&ImportOptions {
            source_db: src_db.clone(),
            source_home: Some(src_home.clone()),
            dest_home: src_home.clone(),
            json: false,
            include_large_dbs: false,
        })
        .unwrap_err()
        .to_string();
        assert!(err_same.contains("already exists") || err_same.contains("overlap"), "err: {err_same}");
        let qdb = Connection::open(src_home.join("query-audit.db")).unwrap();
        assert_eq!(qdb.query_row::<i64, _, _>("SELECT count(*) FROM query_log", [], |r| r.get(0)).unwrap(), 1);

        // (b) non-existent dest_home nested inside source_home
        let nested_dest = src_home.join("nested-dest");
        let err_nested = run_import(&ImportOptions {
            source_db: src_db.clone(),
            source_home: Some(src_home.clone()),
            dest_home: nested_dest.clone(),
            json: false,
            include_large_dbs: false,
        })
        .unwrap_err()
        .to_string();
        assert!(err_nested.contains("overlap"), "unexpected err: {err_nested}");
        assert!(!src_home.join("nested-dest.lock").exists(), "must not create lock inside source_home");

        // (c) Symlinked dest_home or symlinked parent pointing into source_home
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let sym_dest = tmp.path().join("sym-dest");
            symlink(&src_home, &sym_dest).unwrap();
            let err_sym = run_import(&ImportOptions {
                source_db: src_db.clone(),
                source_home: Some(src_home.clone()),
                dest_home: sym_dest,
                json: false,
                include_large_dbs: false,
            })
            .unwrap_err()
            .to_string();
            assert!(err_sym.contains("already exists"), "unexpected err: {err_sym}");

            let sym_parent = tmp.path().join("sym-parent");
            symlink(&src_home, &sym_parent).unwrap();
            let err_sp = run_import(&ImportOptions {
                source_db: src_db,
                source_home: Some(src_home),
                dest_home: sym_parent.join("child-dest"),
                json: false,
                include_large_dbs: false,
            })
            .unwrap_err()
            .to_string();
            assert!(err_sp.contains("symlink") || err_sp.contains("overlap"), "unexpected err: {err_sp}");
        }
    }

    #[test]
    fn sentinel_refuses_existing_dest_including_approval_rules_or_themes_only() {
        let tmp = tempfile::tempdir().unwrap();
        let src_db = tmp.path().join("src.db");
        let src_home = tmp.path().join("src-home");
        make_full_source(&src_db, &src_home);

        // Existing dest containing only 1 row in approval_rules
        let dest_ar = tmp.path().join("dest-approval-only");
        fs::create_dir_all(&dest_ar).unwrap();
        {
            let db = storage::open(&dest_ar).unwrap();
            db.execute(
                "INSERT INTO approval_rules(id,project_key,project_name,kind,pattern,label,created_at,created_via,use_count)
                 VALUES('bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb','/p','p','bash','ls','ls',1,'ui',1)",
                [],
            )
            .unwrap();
        }
        let err = run_import(&ImportOptions {
            source_db: src_db.clone(),
            source_home: Some(src_home.clone()),
            dest_home: dest_ar.clone(),
            json: false,
            include_large_dbs: false,
        })
        .unwrap_err()
        .to_string();
        assert!(err.contains("already exists"), "unexpected err: {err}");
        assert!(!dest_ar.join("account.key").exists());

        // Existing dest containing only 1 row in themes
        let dest_th = tmp.path().join("dest-themes-only");
        fs::create_dir_all(&dest_th).unwrap();
        {
            let db = storage::open(&dest_th).unwrap();
            db.execute(
                "INSERT INTO themes(id,name,mode,source,data_json,created_at,updated_at)
                 VALUES('custom-1','Custom','dark',NULL,'{}',1,1)",
                [],
            )
            .unwrap();
        }
        let err2 = run_import(&ImportOptions {
            source_db: src_db,
            source_home: Some(src_home),
            dest_home: dest_th.clone(),
            json: false,
            include_large_dbs: false,
        })
        .unwrap_err()
        .to_string();
        assert!(err2.contains("already exists"), "unexpected err2: {err2}");
        assert!(!dest_th.join("account.key").exists());
    }

    #[test]
    fn sentinel_missing_source_key_never_writes_source_and_leaves_dest_absent() {
        let tmp = tempfile::tempdir().unwrap();
        let key_maker = tmp.path().join("key-maker");
        fs::create_dir_all(&key_maker).unwrap();
        let enc_access = secrets::encrypt(&key_maker, "sk-ant-oat-missing-key-test").unwrap();
        let enc_pg = secrets::encrypt(
            &key_maker,
            &json!({"type":"postgres","host":"db.local","port":5432,"database":"d","user":"u","password":"pw"}).to_string(),
        )
        .unwrap();

        let src_home = tmp.path().join("src-no-key");
        fs::create_dir_all(&src_home).unwrap();

        // Sub-case 1: encrypted Claude account with missing source key
        let src_db1 = tmp.path().join("src-acct.db");
        {
            let c = Connection::open(&src_db1).unwrap();
            c.execute_batch(
                "CREATE TABLE projects(id INTEGER PRIMARY KEY, path TEXT, name TEXT, sort_order INTEGER);
                 CREATE TABLE config(key TEXT PRIMARY KEY, value TEXT);
                 CREATE TABLE accounts(id TEXT PRIMARY KEY, label TEXT, email TEXT, access_token TEXT, refresh_token TEXT, expires_at INTEGER, status TEXT, cooldown_until INTEGER, priority INTEGER, total_requests INTEGER, last_used_at INTEGER, created_at INTEGER);",
            )
            .unwrap();
            c.execute(
                "INSERT INTO accounts VALUES('a1','A','a@x.test',?1,'',NULL,'active',NULL,0,0,NULL,1)",
                params![enc_access],
            )
            .unwrap();
        }
        let dest1 = tmp.path().join("dest-no-key-1");
        let err1 = run_import(&ImportOptions {
            source_db: src_db1,
            source_home: Some(src_home.clone()),
            dest_home: dest1.clone(),
            json: false,
            include_large_dbs: false,
        })
        .unwrap_err()
        .to_string();
        assert!(err1.contains("cannot decrypt"), "unexpected err1: {err1}");
        assert!(!src_home.join("account.key").exists(), "MUST NEVER create account.key in source_home!");
        assert!(!dest1.exists());
        assert!(importing_leftovers(tmp.path()).is_empty());

        // Sub-case 2: encrypted DB connection with missing source key
        let src_db2 = tmp.path().join("src-conn.db");
        {
            let c = Connection::open(&src_db2).unwrap();
            c.execute_batch(
                "CREATE TABLE projects(id INTEGER PRIMARY KEY, path TEXT, name TEXT, sort_order INTEGER);
                 CREATE TABLE config(key TEXT PRIMARY KEY, value TEXT);
                 CREATE TABLE connections(id INTEGER PRIMARY KEY, type TEXT, name TEXT, connection_config TEXT, group_name TEXT, color TEXT, sort_order INTEGER, created_at TEXT, updated_at TEXT, readonly INTEGER, ai_access INTEGER);",
            )
            .unwrap();
            c.execute(
                "INSERT INTO connections VALUES(1,'postgres','PG',?1,NULL,NULL,0,'2026-12-01','2026-12-01',1,1)",
                params![enc_pg],
            )
            .unwrap();
        }
        let dest2 = tmp.path().join("dest-no-key-2");
        let err2 = run_import(&ImportOptions {
            source_db: src_db2,
            source_home: Some(src_home.clone()),
            dest_home: dest2.clone(),
            json: false,
            include_large_dbs: false,
        })
        .unwrap_err()
        .to_string();
        assert!(err2.contains("cannot decrypt connection"), "unexpected err2: {err2}");
        assert!(!src_home.join("account.key").exists(), "connections_mcp MUST NEVER create account.key in source_home!");
        assert!(!dest2.exists());
        assert!(importing_leftovers(tmp.path()).is_empty());
    }

    #[test]
    fn sentinel_rejects_invalid_codex_creds_payload_with_redacted_error() {
        let tmp = tempfile::tempdir().unwrap();
        let src_home = tmp.path().join("src-bad-codex");
        fs::create_dir_all(&src_home).unwrap();
        let secret_garbage = "not-json-secret-codex-payload-999";
        let enc_bad = secrets::encrypt(&src_home, secret_garbage).unwrap();

        let src_db = tmp.path().join("src-bad-codex.db");
        {
            let c = Connection::open(&src_db).unwrap();
            c.execute_batch(
                "CREATE TABLE projects(id INTEGER PRIMARY KEY, path TEXT, name TEXT, sort_order INTEGER);
                 CREATE TABLE config(key TEXT PRIMARY KEY, value TEXT);
                 CREATE TABLE codex_accounts(id TEXT PRIMARY KEY, label TEXT, type TEXT, home TEXT, plan_type TEXT, creds_enc TEXT, added_at TEXT, status TEXT, daily_guard_enabled INTEGER);",
            )
            .unwrap();
            c.execute(
                "INSERT INTO codex_accounts VALUES('cx-bad','Bad','apiKey','/h','plus',?1,'2026-12-01','active',1)",
                params![enc_bad],
            )
            .unwrap();
        }

        let dest_home = tmp.path().join("dest-bad-codex");
        let err = run_import(&ImportOptions {
            source_db: src_db,
            source_home: Some(src_home),
            dest_home: dest_home.clone(),
            json: false,
            include_large_dbs: false,
        })
        .unwrap_err()
        .to_string();
        assert!(err.contains("invalid JSON credentials payload for Codex account cx-bad"), "unexpected err: {err}");
        assert!(!err.contains(secret_garbage), "error must redact invalid payload!");
        assert!(!dest_home.exists());
        assert!(importing_leftovers(tmp.path()).is_empty());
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
            "--json".into(),
            "--include-large-dbs".into(),
        ];
        let opts = parse_cli_args(&args, tmp.path()).unwrap();
        assert_eq!(opts.source_db, PathBuf::from("/tmp/a.db"));
        assert_eq!(opts.source_home, Some(sh));
        assert!(opts.json);
        assert!(opts.include_large_dbs);

        assert!(parse_cli_args(&["--bogus".into()], tmp.path()).is_err());
        assert!(parse_cli_args(&["--force".into()], tmp.path()).is_err());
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
