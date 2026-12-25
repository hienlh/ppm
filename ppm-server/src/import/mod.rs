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
//!   the same filesystem, fsyncs every file and directory bottom-up (propagating
//!   all flush errors), then publishes atomically with no-replace semantics
//!   (`renameat2(RENAME_NOREPLACE)` on Linux, `renamex_np`/`RENAME_EXCL` on
//!   macOS, `MoveFileExW(..., 0)` on Windows) and fsyncs the parent directory.
//! - On any failure (including publish `EEXIST`), `TempImportDirGuard` removes
//!   only our own temp dir and clears `<dest>.lock`. On a subsequent run after
//!   a killed process, only the exact temp dir name recorded in `<dest>.lock`
//!   (and carrying `.ppm-rs-import-owner`, disjoint from all source inputs) is
//!   removed.
//! - Never prints tokens, passwords, keys, or other secrets in reports or logs.
pub(crate) mod adopt;
mod accounts;
mod both_databases_message;
mod chat_sessions;
mod connections_mcp;
mod core_projects;
mod disk_dirs;
mod settings_config;
mod specs;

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
                    "unknown import-snapshot argument: {other}\nusage: ppm-server import-snapshot [--from <snapshot.db>] [--source-home <dir>] [--json] [--include-large-dbs]\n  --from a live ppm.db: stop PPM 0.27 first (a copy taken while it writes is refused)"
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
///
/// A symlink is kept only when it is safe and still useful: its target text is
/// relative, never climbs above the tree's root (so it means the same thing in
/// the copy, wherever that is), and it resolves to something that exists *inside* the copied tree
/// (a shared library's `libX.so.1 -> libX.so.1.2.3`, an npm `.bin/tsc ->
/// ../typescript/bin/tsc`). On Unix it is recreated as a symlink with the same
/// target text; on Windows the target file is copied instead. Absolute links,
/// links leaving the tree and dangling links are skipped.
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
    let root = fs::canonicalize(src)?;
    copy_dir_inner(src, dst, private_dirs, &root, 0)
}

/// The target of the symlink `link`, which sits `depth` directories below the tree's root, when it may be carried
/// into the copy: relative text that never climbs above the root, and the real path it resolves to exists, is a
/// regular file and lies inside `root`. `None` otherwise.
///
/// The text is copied to the destination unchanged, so what it names must be inside the tree *as text*, not just
/// where it happens to land in the source: `../whisper/lib` at the root resolves inside `<src>/whisper` but, once
/// copied to a folder with another name or place, points out of the copy (back into the source, say).
fn symlink_target_inside(link: &Path, root: &Path, depth: usize) -> Option<(PathBuf, PathBuf)> {
    use std::path::Component;
    let target = fs::read_link(link).ok()?;
    let mut level = depth as i64;
    for c in target.components() {
        match c {
            Component::Normal(_) => level += 1,
            Component::ParentDir => level -= 1,
            Component::CurDir => {}
            _ => return None,
        }
        if level < 0 {
            return None;
        }
    }
    let real = fs::canonicalize(link).ok()?;
    if !real.starts_with(root) || !fs::metadata(&real).ok()?.is_file() {
        return None;
    }
    Some((target, real))
}

fn copy_dir_inner(src: &Path, dst: &Path, private_dirs: bool, root: &Path, depth: usize) -> Result<usize> {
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
        let child_dst = dst.join(entry.file_name());
        if platform_win::is_symlink_or_reparse(&child_meta) {
            let Some((target, real)) = symlink_target_inside(&child_src, root, depth) else {
                continue;
            };
            if let Ok(dst_meta) = fs::symlink_metadata(&child_dst) {
                // Only a stale symlink of ours is replaced; a real file or directory is never clobbered.
                if !platform_win::is_symlink_or_reparse(&dst_meta) {
                    continue;
                }
                fs::remove_file(&child_dst)?;
            }
            #[cfg(unix)]
            {
                let _ = &real;
                std::os::unix::fs::symlink(&target, &child_dst)?;
            }
            #[cfg(not(unix))]
            {
                let _ = &target;
                fs::copy(&real, &child_dst)?;
            }
            copied += 1;
            continue;
        }
        if child_meta.is_dir() {
            copied += copy_dir_inner(&child_src, &child_dst, private_dirs, root, depth + 1)?;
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
pub(crate) fn validate_source_schema(source: &Connection) -> Result<()> {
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
    let canon_lock = canon_dest.with_file_name(format!("{name}.lock"));
    let canon_src_db = fs::canonicalize(source_db)?;
    if paths_overlap(&canon_src_db, &canon_dest) || paths_overlap(&canon_src_db, &canon_lock) {
        return Err("snapshot --from must not overlap the destination home or its lock file".into());
    }

    if let Some(src_home) = source_home {
        let canon_src_home = fs::canonicalize(src_home)?;
        if paths_overlap(&canon_dest, &canon_src_home)
            || paths_overlap(&canon_lock, &canon_src_home)
        {
            return Err(
                "--source-home and destination home (or its lock file) must not overlap or alias each other".into(),
            );
        }
    }

    Ok((parent.to_path_buf(), name))
}

/// What TS reads back and shows from `turn_usage` (`work_stats`, the per-chat usage list) and from
/// `claude_limit_snapshots` (the usage meters' latest reading per account), copied row for row with their ids so the
/// `AUTOINCREMENT` counters carry on. A TS database from before a column was added falls back to the Rust default.
const TURN_USAGE_COLS: &[&str] = &[
    "id", "session_id", "model", "input_tokens", "output_tokens", "cache_read_tokens", "cache_write_tokens",
    "context_window", "cost_usd", "cold_start", "cold_reason", "account_id", "account_label", "context_tokens",
    "cache_ttl_ms", "compacted_at", "recorded_at",
];

const LIMIT_SNAPSHOT_COLS: &[&str] = &[
    "id", "provider", "account_id", "five_hour_util", "five_hour_resets_at", "weekly_util", "weekly_resets_at",
    "weekly_opus_util", "weekly_opus_resets_at", "weekly_sonnet_util", "weekly_sonnet_resets_at", "extra_json",
    "recorded_at",
];

fn import_usage_history(ctx: &ImportCtx<'_>, report: &mut ImportReport) -> Result<()> {
    let turns = crate::import_ext::copy_table(ctx.source, ctx.tx, "turn_usage", TURN_USAGE_COLS)?;
    report.add_count("turn_usage", turns);
    // Created on first use by the usage meters, so the importer makes it the way they do.
    crate::antigravity::usage::ensure_snapshots_table(ctx.tx)?;
    let snapshots =
        crate::import_ext::copy_table(ctx.source, ctx.tx, "claude_limit_snapshots", LIMIT_SNAPSHOT_COLS)?;
    report.add_count("claude_limit_snapshots", snapshots);
    Ok(())
}

// ---------------------------------------------------------------------------
// Cross-process per-destination lock (`<dest>.lock`), stale cleanup & fsync
// ---------------------------------------------------------------------------

const OWNER_MARKER: &str = ".ppm-rs-import-owner";

struct DestImportLock {
    file: fs::File,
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
                    Ok(()) => return Ok(Self { file: fs::File::from(fd) }),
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
            Ok(Self { file })
        }
    }

    fn read_recorded_temp_name(&mut self) -> Result<Option<String>> {
        use std::io::{Read, Seek, SeekFrom};
        self.file.seek(SeekFrom::Start(0))?;
        let mut buf = String::new();
        self.file.read_to_string(&mut buf)?;
        let trimmed = buf.trim();
        if trimmed.is_empty() {
            Ok(None)
        } else {
            Ok(Some(trimmed.to_string()))
        }
    }

    fn record_temp_name(&mut self, name: &str) -> Result<()> {
        use std::io::{Seek, SeekFrom};
        self.file.seek(SeekFrom::Start(0))?;
        self.file.set_len(0)?;
        self.file.write_all(name.as_bytes())?;
        self.file.write_all(b"\n")?;
        self.file.sync_all()?;
        Ok(())
    }

    fn clear_temp_name(&mut self) -> Result<()> {
        use std::io::{Seek, SeekFrom};
        self.file.seek(SeekFrom::Start(0))?;
        self.file.set_len(0)?;
        self.file.sync_all()?;
        Ok(())
    }
}

/// Validates that `name` has the exact importer-generated shape
/// `<dest_name>.importing-<digits>-<32hex>` with no path separators.
fn is_valid_importer_temp_name(name: &str, dest_name: &str) -> bool {
    if name.contains('/') || name.contains('\\') || name == "." || name == ".." {
        return false;
    }
    let prefix = format!("{dest_name}.importing-");
    let Some(rest) = name.strip_prefix(&prefix) else {
        return false;
    };
    let Some((pid_part, rand_part)) = rest.split_once('-') else {
        return false;
    };
    !pid_part.is_empty()
        && pid_part.bytes().all(|b| b.is_ascii_digit())
        && rand_part.len() == 32
        && rand_part.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Deletes ONLY our own offline temp dir on drop unless `.disarm()` was called
/// after atomic no-replace publication succeeded.
struct TempImportDirGuard {
    path: PathBuf,
    armed: bool,
}

impl TempImportDirGuard {
    fn new(path: PathBuf) -> Result<Self> {
        platform_win::create_private_dir_all(&path)?;
        let marker = path.join(OWNER_MARKER);
        let mut f = platform_win::open_private_create_new(&marker)?;
        f.write_all(b"ppm-rs-import-owner\n")?;
        f.sync_all()?;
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

fn paths_overlap(a: &Path, b: &Path) -> bool {
    a == b || a.starts_with(b) || b.starts_with(a)
}

/// Removes ONLY the exact stale temp dir recorded in `<dest>.lock` by a
/// previously killed run, and ONLY if it matches `<dest>.importing-<pid>-<rand>`,
/// contains `.ppm-rs-import-owner`, and does not overlap any source input.
/// Never scans `parent` by prefix.
fn cleanup_recorded_stale_temp_dir(
    lock: &mut DestImportLock,
    parent: &Path,
    dest_name: &str,
    canon_src_db: &Path,
    canon_src_home: Option<&Path>,
) -> Result<()> {
    let Some(recorded) = lock.read_recorded_temp_name()? else {
        return Ok(());
    };
    if !is_valid_importer_temp_name(&recorded, dest_name) {
        lock.clear_temp_name()?;
        return Ok(());
    }
    let candidate = parent.join(&recorded);
    let meta = match fs::symlink_metadata(&candidate) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            lock.clear_temp_name()?;
            return Ok(());
        }
        Err(e) => return Err(e.into()),
    };
    if platform_win::is_symlink_or_reparse(&meta) || !meta.is_dir() {
        lock.clear_temp_name()?;
        return Ok(());
    }
    let marker_meta = match fs::symlink_metadata(candidate.join(OWNER_MARKER)) {
        Ok(m) => m,
        Err(_) => {
            lock.clear_temp_name()?;
            return Ok(());
        }
    };
    if platform_win::is_symlink_or_reparse(&marker_meta) || !marker_meta.is_file() {
        lock.clear_temp_name()?;
        return Ok(());
    }
    let canon_cand = fs::canonicalize(&candidate)?;
    if paths_overlap(&canon_cand, canon_src_db)
        || canon_src_home.is_some_and(|sh| paths_overlap(&canon_cand, sh))
    {
        return Err(format!(
            "refusing to remove stale dir {} because it overlaps a source input",
            candidate.display()
        )
        .into());
    }
    fs::remove_dir_all(&candidate)?;
    lock.clear_temp_name()?;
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

/// Fsyncs every regular file and subdirectory bottom-up inside `dir`, then
/// fsyncs `dir` itself. Propagates every flush error before publication.
fn sync_tree(dir: &Path) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if platform_win::is_symlink_or_reparse(&meta) {
            continue;
        }
        if meta.is_dir() {
            sync_tree(&path)?;
        } else if meta.is_file() {
            #[cfg(unix)]
            {
                fs::File::open(&path)?.sync_all()?;
            }
            #[cfg(not(unix))]
            {
                fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&path)?
                    .sync_all()?;
            }
        }
    }
    sync_dir(dir)
}

/// Publishes `temp_name` onto `dest_name` inside `parent` with atomic no-replace
/// semantics so a destination directory created after the absence check is NEVER
/// replaced.
fn publish_dir_noreplace(parent: &Path, temp_name: &str, dest_name: &str) -> Result<()> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use rustix::fs::{open, renameat_with, Mode, OFlags, RenameFlags};
        use rustix::io::Errno;
        let parent_fd = open(
            parent,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::empty(),
        )
        .map_err(|e| format!("failed to open parent dir {}: {e}", parent.display()))?;
        match renameat_with(
            &parent_fd,
            temp_name,
            &parent_fd,
            dest_name,
            RenameFlags::NOREPLACE,
        ) {
            Ok(()) => Ok(()),
            Err(Errno::EXIST | Errno::NOTEMPTY) => Err(format!(
                "destination home appeared before publish: {}",
                parent.join(dest_name).display()
            )
            .into()),
            Err(e) => Err(format!(
                "failed to publish {} -> {}: {e}",
                parent.join(temp_name).display(),
                parent.join(dest_name).display()
            )
            .into()),
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        extern "system" {
            fn MoveFileExW(
                lp_existing_file_name: *const u16,
                lp_new_file_name: *const u16,
                dw_flags: u32,
            ) -> i32;
        }
        let to_wide = |p: &Path| -> Vec<u16> {
            p.as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect()
        };
        let src = parent.join(temp_name);
        let dst = parent.join(dest_name);
        let src_w = to_wide(&src);
        let dst_w = to_wide(&dst);
        // flags = 0 (no MOVEFILE_REPLACE_EXISTING) fails atomically if dst exists.
        let ok = unsafe { MoveFileExW(src_w.as_ptr(), dst_w.as_ptr(), 0) };
        if ok != 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::AlreadyExists {
            Err(format!("destination home appeared before publish: {}", dst.display()).into())
        } else {
            Err(format!("failed to publish {} -> {}: {err}", src.display(), dst.display()).into())
        }
    }
    #[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
    {
        let _ = (parent, temp_name, dest_name);
        Err("atomic no-replace directory rename is unsupported on this Unix platform".into())
    }
}

// ---------------------------------------------------------------------------
// Orchestrator
// ---------------------------------------------------------------------------

/// Builds and commits the ppm-rs database at `dest_db` (a file that does not exist yet) from the TS `source`, then
/// checkpoints it and switches it to `journal_mode=DELETE` so no WAL/SHM sidecars remain when it is closed.
/// `dest_home` is where the data will live (for paths written into rows); `work_home` holds the staged companions
/// (`account.key`, `vault-files/`, `design-share.key`) the families check before the commit.
pub(crate) fn build_db(
    source: &Connection,
    dest_db: &Path,
    source_home: Option<&Path>,
    dest_home: &Path,
    work_home: &Path,
    report: &mut ImportReport,
) -> Result<()> {
    let mut dest = storage::open_at(dest_db, None)?;
    crate::database::ensure_schema_for_import(&dest)?;
    let tx = dest.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let ctx = ImportCtx { source, tx: &tx, source_home, dest_home, work_home };

    core_projects::run(&ctx, report)?;
    settings_config::run(&ctx, report)?;
    chat_sessions::run(&ctx, report)?;
    specs::run(&ctx, report)?;
    accounts::run(&ctx, report)?;
    connections_mcp::run(&ctx, report)?;
    crate::import_ext::run(&ctx, report)?;
    import_usage_history(&ctx, report)?;
    // TypeScript PPM's keys are lower-cased on Windows; this database's are `projects.path` (ppm/284).
    report.warnings.extend(crate::project_key::rekey(&tx, cfg!(windows), true).map_err(|e| e.1)?.notes);
    // 0.27 listened for Vietnamese when Voice Input named no language; the imported install keeps doing so.
    storage::keep_language_and_business_only::keep_voice_language(&tx)?;

    let fk_errors: i64 = tx.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| r.get(0))?;
    if fk_errors > 0 {
        return Err(format!("import aborted: {fk_errors} foreign key constraint violation(s)").into());
    }
    tx.commit()?;
    dest.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA journal_mode=DELETE;")?;
    Ok(())
}

/// `PRAGMA quick_check` on the private copy of the snapshot (with its `-wal`); anything but `ok` refuses the import.
fn check_copy_consistent(copy: &Connection, source_db: &Path) -> Result<()> {
    let first: std::result::Result<String, rusqlite::Error> =
        copy.query_row("PRAGMA quick_check", [], |r| r.get(0));
    match first {
        Ok(answer) if answer == "ok" => Ok(()),
        Ok(answer) => Err(not_consistent(source_db, &answer)),
        Err(e) => Err(not_consistent(source_db, &e.to_string())),
    }
}

fn not_consistent(source_db: &Path, why: &str) -> Box<dyn std::error::Error + Send + Sync> {
    format!(
        "the copy of {} is not consistent ({why}): it was probably written while it was copied. \
         Stop PPM 0.27 and run this again; nothing was changed",
        source_db.display()
    )
    .into()
}

pub fn run_import(opts: &ImportOptions) -> Result<ImportReport> {
    run_import_with_hooks(opts, sync_tree, |_| Ok(()), publish_dir_noreplace)
}

fn run_import_with_hooks<FSync, FBeforePublish, FPublish>(
    opts: &ImportOptions,
    sync_fn: FSync,
    before_publish: FBeforePublish,
    publish: FPublish,
) -> Result<ImportReport>
where
    FSync: FnOnce(&Path) -> Result<()>,
    FBeforePublish: FnOnce(&Path) -> Result<()>,
    FPublish: FnOnce(&Path, &str, &str) -> Result<()>,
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
    // A snapshot from `VACUUM INTO` has no WAL, but `--from` may name a TS `ppm.db` whose latest rows are still
    // in `ppm.db-wal`: copied without it they would be missing from the import with nothing said. The copy is
    // private, so it is opened read-write — SQLite cannot read a WAL without its `-shm` from a read-only handle.
    let mut wal_name = opts.source_db.as_os_str().to_owned();
    wal_name.push("-wal");
    let has_wal = match fs::symlink_metadata(&wal_name) {
        Ok(meta) if meta.is_file() && !platform_win::is_symlink_or_reparse(&meta) => true,
        Ok(_) => return Err(format!("snapshot's -wal must be a regular file: {}", Path::new(&wal_name).display()).into()),
        Err(_) => false,
    };
    if has_wal {
        fs::copy(&wal_name, temporary.path().join("snapshot.db-wal"))?;
    }
    let flags = if has_wal { OpenFlags::SQLITE_OPEN_READ_WRITE } else { OpenFlags::SQLITE_OPEN_READ_ONLY };
    let source = Connection::open_with_flags(&copy, flags)?;
    source.execute_batch("PRAGMA query_only=ON; PRAGMA trusted_schema=OFF;")?;
    // The two copies above are not one atomic read: a PPM 0.27 still running can checkpoint between them, and its
    // newer -wal applied over the older file reads as a database that is merely damaged. Refuse rather than import it.
    check_copy_consistent(&source, &opts.source_db)?;

    // 2. Validate TS source schema & path invariants BEFORE locking or creating anything.
    validate_source_schema(&source)?;
    let (parent, dest_name) = validate_paths(
        &opts.source_db,
        opts.source_home.as_deref(),
        &opts.dest_home,
    )?;

    fs::create_dir_all(&parent)?;
    let _ = validate_paths(
        &opts.source_db,
        opts.source_home.as_deref(),
        &opts.dest_home,
    )?;
    let canon_src_db = fs::canonicalize(&opts.source_db)?;
    let canon_src_home = opts
        .source_home
        .as_deref()
        .map(fs::canonicalize)
        .transpose()?;

    // 3. Serialize per destination with an exclusive lock on `<dest>.lock`.
    let lock_path = parent.join(format!("{dest_name}.lock"));
    let mut lock = DestImportLock::acquire(&lock_path)?;

    // 4. Clean up ONLY the exact importer-owned stale temp dir recorded in `<dest>.lock`,
    //    then re-check under the lock that `<dest>` does not exist.
    cleanup_recorded_stale_temp_dir(
        &mut lock,
        &parent,
        &dest_name,
        &canon_src_db,
        canon_src_home.as_deref(),
    )?;
    if fs::symlink_metadata(&opts.dest_home).is_ok() {
        return Err(format!(
            "destination home already exists: {} (remove it or choose a fresh path)",
            opts.dest_home.display()
        )
        .into());
    }

    // 5. Build EVERYTHING offline inside `<parent>/<dest_name>.importing-<pid>-<rand>`.
    let temp_name = format!(
        "{dest_name}.importing-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    );
    let temp_dir = parent.join(&temp_name);
    lock.record_temp_name(&temp_name)?;
    let mut temp_guard = TempImportDirGuard::new(temp_dir.clone())?;
    let mut report = ImportReport::default();

    let result: Result<()> = (|| {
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
        specs::stage(opts.source_home.as_deref(), &temp_dir, &mut report)?;

        // Build and commit `ppm-rs.db` offline inside `temp_dir` (pinned regardless of `PPM_PROFILE`).
        build_db(&source, &temp_dir.join("ppm-rs.db"), opts.source_home.as_deref(), &opts.dest_home, &temp_dir, &mut report)?;

        // 6. Fsync every file & dir bottom-up (propagating all errors), then publish with
        //    atomic no-replace rename and fsync parent. Keep OWNER_MARKER in temp_dir until
        //    after publish so a SIGKILL at any point before publish still proves ownership.
        sync_fn(&temp_dir)?;
        before_publish(&opts.dest_home)?;
        publish(&parent, &temp_name, &dest_name)?;
        temp_guard.disarm();
        let _ = fs::remove_file(opts.dest_home.join(OWNER_MARKER));
        sync_dir(&parent)?;
        Ok(())
    })();

    if result.is_err() {
        // Explicit drop cleans temp_dir; clear recorded name in `<dest>.lock` only once removed.
        drop(temp_guard);
        if fs::symlink_metadata(&temp_dir).is_err() {
            let _ = lock.clear_temp_name();
        }
        result?;
    }
    let _ = lock.clear_temp_name();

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
             CREATE TABLE turn_usage(id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL, model TEXT, input_tokens INTEGER NOT NULL DEFAULT 0, output_tokens INTEGER NOT NULL DEFAULT 0, cache_read_tokens INTEGER NOT NULL DEFAULT 0, cache_write_tokens INTEGER NOT NULL DEFAULT 0, context_window INTEGER, cost_usd REAL, cold_start INTEGER NOT NULL DEFAULT 0, cold_reason TEXT, recorded_at TEXT DEFAULT (datetime('now')), account_id TEXT, account_label TEXT, context_tokens INTEGER, cache_ttl_ms INTEGER, compacted_at INTEGER);
             CREATE TABLE claude_limit_snapshots(id INTEGER PRIMARY KEY AUTOINCREMENT, five_hour_util REAL, five_hour_resets_at TEXT, weekly_util REAL, weekly_resets_at TEXT, weekly_opus_util REAL, weekly_opus_resets_at TEXT, weekly_sonnet_util REAL, weekly_sonnet_resets_at TEXT, recorded_at TEXT DEFAULT (datetime('now')), account_id TEXT, provider TEXT NOT NULL DEFAULT 'claude', extra_json TEXT);",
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
        conn.execute(
            "INSERT INTO turn_usage(id, session_id, model, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, context_window, cost_usd, cold_start, cold_reason, recorded_at, account_id, account_label, context_tokens, cache_ttl_ms, compacted_at) VALUES(7, 'sess-a', 'claude-opus', 10, 20, 30, 40, 200000, 0.5, 1, 'resume', '2026-12-01 10:00:00', 'acct-1', 'Main', 55, 300000, 1796100000000), (9, 'sess-a', NULL, 1, 2, 3, 4, NULL, NULL, 0, NULL, '2026-12-01 10:05:00', NULL, NULL, NULL, NULL, NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO claude_limit_snapshots(id, five_hour_util, five_hour_resets_at, weekly_util, weekly_resets_at, recorded_at, account_id, provider, extra_json) VALUES(4, 0.25, '2026-12-01T15:00:00Z', 0.5, '2026-12-05T00:00:00Z', '2026-12-01 10:00:00', 'acct-1', 'codex', '{\"x\":1}')",
            [],
        )
        .unwrap();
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
    fn spec_state_files_and_session_bindings_are_imported() {
        let tmp = tempfile::tempdir().unwrap();
        let src_db = tmp.path().join("src.db");
        let src_home = tmp.path().join("src-home");
        let dest_home = tmp.path().join("dest-home");
        make_full_source(&src_db, &src_home);
        // An agy chat TS knows by its acp id, which Rust keeps in `antigravity_sessions`.
        Connection::open(&src_db)
            .unwrap()
            .execute(
                "INSERT INTO session_metadata VALUES('ag-1','demo','/work/demo','2026-12-02 10:00:00',NULL,0,NULL,'Agy',NULL,'antigravity',NULL,NULL,NULL,NULL,NULL,'ag-acp',NULL,'default',NULL,0,0,NULL)",
                [],
            )
            .unwrap();
        let hash = "0123456789abcdef";
        fs::create_dir_all(src_home.join("specs").join(hash)).unwrap();
        fs::write(src_home.join("specs").join(hash).join("s1.json"), "{\"slug\":\"s1\",\"tasks\":{\"1\":{}}}").unwrap();
        fs::write(
            src_home.join("specs/sessions.json"),
            json!({
                "cl-1": {"projectPath": "/work/demo", "slug": "s1"},
                "cx-live": {"projectPath": "/work/demo", "slug": "s1", "taskId": "1"},
                "ag-acp": {"projectPath": "/work/demo", "slug": "s1", "taskId": "2"},
                "gone": {"projectPath": "/work/deleted", "slug": "s9"},
                "bad": {"slug": "s1"}
            })
            .to_string(),
        )
        .unwrap();

        let report = run_import(&ImportOptions {
            source_db: src_db,
            source_home: Some(src_home.clone()),
            dest_home: dest_home.clone(),
            json: false,
            include_large_dbs: false,
        })
        .unwrap();

        assert_eq!(
            fs::read(dest_home.join("specs").join(hash).join("s1.json")).unwrap(),
            fs::read(src_home.join("specs").join(hash).join("s1.json")).unwrap()
        );
        assert!(!dest_home.join("specs/sessions.json").exists());
        assert_eq!(report.counts.get("spec_session_bindings"), Some(&3));
        assert_eq!(report.skipped.get("spec_session_bindings"), Some(&2));

        let db = storage::open(&dest_home).unwrap();
        let cx_id: String = db
            .query_row("SELECT id FROM codex_sessions WHERE thread_id='cx-live'", [], |r| r.get(0))
            .unwrap();
        let mut rows: Vec<(String, String, String, Option<String>)> = db
            .prepare("SELECT session_id, project, slug, task_id FROM spec_session_bindings ORDER BY task_id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        rows.sort();
        let mut want = vec![
            ("cl-1".to_string(), "demo".to_string(), "s1".to_string(), None),
            (cx_id, "demo".to_string(), "s1".to_string(), Some("1".to_string())),
            ("ag-1".to_string(), "demo".to_string(), "s1".to_string(), Some("2".to_string())),
        ];
        want.sort();
        assert_eq!(rows, want);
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
        // The source never answered either question, so the import keeps them unanswered rather than
        // leaving the new-install defaults its fresh destination was opened with.
        for key in ["smart_approvals", "remembered_approvals"] {
            assert_eq!(crate::basic::settings_store::get(&db, key).unwrap(), None, "{key}");
        }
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
        // the whole branch row comes across: the edit tree needs its ordinal, root and kind, not only child and parent
        let branch: (String, String, Option<String>, Option<i64>, Option<String>, Option<String>, String) = db
            .query_row("SELECT child,parent,fork_msg_id,fork_ordinal,root_id,kind,created_at FROM chat_branches", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?))
            })
            .unwrap();
        assert_eq!(
            branch,
            ("fork-1".into(), "cl-1".into(), Some("m1".into()), Some(1), Some("cl-1".into()), Some("fork".into()), "2026-12-02".into())
        );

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
        // The usage history comes across row for row, ids and all, and the counters carry on after the last one.
        assert_eq!(report.counts.get("turn_usage"), Some(&2));
        assert_eq!(report.counts.get("claude_limit_snapshots"), Some(&1));
        assert!(!report.skipped.contains_key("turn_usage") && !report.skipped.contains_key("claude_limit_snapshots"));
        let ddb = Connection::open(dest_home.join("ppm-rs.db")).unwrap();
        let row: String = ddb
            .query_row(
                "SELECT json_array(id, session_id, model, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, context_window, cost_usd, cold_start, cold_reason, recorded_at, account_id, account_label, context_tokens, cache_ttl_ms, compacted_at) FROM turn_usage WHERE id=7",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            row,
            r#"[7,"sess-a","claude-opus",10,20,30,40,200000,0.5,1,"resume","2026-12-01 10:00:00","acct-1","Main",55,300000,1796100000000]"#
        );
        ddb.execute("INSERT INTO turn_usage(session_id) VALUES('later')", []).unwrap();
        let next: i64 = ddb.query_row("SELECT max(id) FROM turn_usage", [], |r| r.get(0)).unwrap();
        assert_eq!(next, 10, "the AUTOINCREMENT counter continues after the highest imported id");
        let snap: (i64, String, Option<String>, f64, Option<String>, String) = ddb
            .query_row(
                "SELECT id, provider, account_id, weekly_util, extra_json, recorded_at FROM claude_limit_snapshots",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .unwrap();
        assert_eq!(snap, (4, "codex".into(), Some("acct-1".into()), 0.5, Some("{\"x\":1}".into()), "2026-12-01 10:00:00".into()));

        // Second run against the now-existing dest_home MUST be refused cleanly
        let err = run_import(&opts).unwrap_err().to_string();
        assert!(err.contains("already exists"), "unexpected err: {err}");
        assert!(importing_leftovers(tmp.path()).is_empty());
    }

    /// What an extension saved (`extension_storage`) crosses with it, and `--from` a TS `ppm.db` reads the rows
    /// still in its `-wal` — PPM 0.27 keeps its newest writes there, and the copy used to leave them behind.
    #[test]
    fn extension_storage_and_rows_still_in_the_sources_wal_are_imported() {
        let tmp = tempfile::tempdir().unwrap();
        let build = tmp.path().join("build");
        fs::create_dir_all(&build).unwrap();
        let src_home = tmp.path().join("src-home");
        make_full_source(&build.join("ppm.db"), &src_home);
        let conn = Connection::open(build.join("ppm.db")).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA wal_checkpoint(TRUNCATE); PRAGMA wal_autocheckpoint=0;
             CREATE TABLE extension_storage(ext_id TEXT NOT NULL, scope TEXT NOT NULL, key TEXT NOT NULL, value TEXT,
                 PRIMARY KEY (ext_id, scope, key));
             INSERT INTO extension_storage VALUES('@ppm/ext-git-graph','global','lastRepo','\"/work/demo\"');
             INSERT INTO extension_storage VALUES('@ppm/ext-git-graph','workspace','zoom','2');
             INSERT INTO extension_storage VALUES('@gone/ext','global','k','1');",
        )
        .unwrap();
        // Copied while the writer is open, so the rows above are in the -wal and not in the main file.
        let src_db = tmp.path().join("ppm.db");
        fs::copy(build.join("ppm.db"), &src_db).unwrap();
        fs::copy(build.join("ppm.db-wal"), tmp.path().join("ppm.db-wal")).unwrap();
        drop(conn);
        let probe_dir = tmp.path().join("probe");
        fs::create_dir_all(&probe_dir).unwrap();
        fs::copy(&src_db, probe_dir.join("main.db")).unwrap();
        let main_only: bool = Connection::open(probe_dir.join("main.db"))
            .unwrap()
            .query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='extension_storage')", [], |r| r.get(0))
            .unwrap();

        let dest_home = tmp.path().join("dest-home");
        let opts = ImportOptions {
            source_db: src_db.clone(),
            source_home: Some(src_home),
            dest_home: dest_home.clone(),
            json: false,
            include_large_dbs: false,
        };
        let report = run_import(&opts).expect("import succeeds");
        assert!(!main_only, "the fixture's rows must live only in the -wal");
        assert_eq!(report.counts.get("extension_state"), Some(&2));
        assert_eq!(report.skipped.get("extension_storage"), Some(&1));
        assert!(report.warnings.iter().any(|w| w.contains("1 extension storage value")), "{:?}", report.warnings);

        let db = storage::open(&dest_home).unwrap();
        let state = crate::extensions::worker_api::state(&db, "@ppm/ext-git-graph").unwrap();
        assert_eq!(state, json!({"global": {"lastRepo": "\"/work/demo\""}, "workspace": {"zoom": "2"}}));
        let orphans: i64 = db
            .query_row("SELECT count(*) FROM extension_state WHERE id='@gone/ext'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(orphans, 0);
    }

    /// `--from` a `ppm.db` that PPM 0.27 checkpointed between the copy of the file and the copy of its `-wal`: the
    /// newer WAL over the older file is a damaged database, and the import refuses it, saying what to do.
    #[test]
    fn a_copy_taken_while_ppm_0_27_checkpoints_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let build = tmp.path().join("build");
        fs::create_dir_all(&build).unwrap();
        let conn = Connection::open(build.join("ppm.db")).unwrap();
        let fill = |from: i64, to: i64| {
            conn.execute(
                "WITH RECURSIVE n(i) AS (SELECT ?1 UNION ALL SELECT i+1 FROM n WHERE i < ?2)
                 INSERT INTO t(id, v) SELECT i, printf('%0200d', i) FROM n",
                params![from, to],
            )
            .unwrap();
        };
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
             CREATE TABLE t(id INTEGER PRIMARY KEY, v TEXT); CREATE INDEX t_v ON t(v);",
        )
        .unwrap();
        fill(1, 500);
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").unwrap();
        let src_db = tmp.path().join("ppm.db");
        fs::copy(build.join("ppm.db"), &src_db).unwrap(); // the file, read first
        fill(501, 3000);
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").unwrap(); // 0.27 checkpoints meanwhile
        fill(3001, 3010);
        fs::copy(build.join("ppm.db-wal"), tmp.path().join("ppm.db-wal")).unwrap(); // then its -wal
        drop(conn);
        let before: Vec<Vec<u8>> = ["ppm.db", "ppm.db-wal"].iter().map(|f| fs::read(tmp.path().join(f)).unwrap()).collect();

        let dest_home = tmp.path().join("dest-home");
        let opts = ImportOptions {
            source_db: src_db,
            source_home: None,
            dest_home: dest_home.clone(),
            json: false,
            include_large_dbs: false,
        };
        let err = run_import(&opts).unwrap_err().to_string();
        assert!(err.contains("is not consistent") && err.contains("Stop PPM 0.27 and run this again"), "{err}");
        assert!(!dest_home.exists());
        assert!(importing_leftovers(tmp.path()).is_empty());
        let after: Vec<Vec<u8>> = ["ppm.db", "ppm.db-wal"].iter().map(|f| fs::read(tmp.path().join(f)).unwrap()).collect();
        assert!(before == after, "the source was changed");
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
        let err = run_import_with_hooks(
            &opts,
            sync_tree,
            |_| Ok(()),
            |parent, temp_name, _dest_name| {
                let temp_dir = parent.join(temp_name);
                assert!(temp_dir.join("ppm-rs.db").is_file());
                assert!(temp_dir.join("account.key").is_file());
                Err("injected rename failure (EXDEV/EACCES)".into())
            },
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("injected rename failure"));
        assert!(!dest_home.exists(), "dest must remain absent on rename failure");
        assert!(importing_leftovers(tmp.path()).is_empty(), "temp dir must be cleaned up");
    }

    #[test]
    fn sentinel_noreplace_preserves_preexisting_empty_dest_inode() {
        let tmp = tempfile::tempdir().unwrap();
        let src_db = tmp.path().join("src.db");
        let src_home = tmp.path().join("src-home");
        let dest_home = tmp.path().join("race-empty-dest");
        make_full_source(&src_db, &src_home);

        let opts = ImportOptions {
            source_db: src_db,
            source_home: Some(src_home),
            dest_home: dest_home.clone(),
            json: false,
            include_large_dbs: false,
        };

        let mut pre_existing_id: Option<(u64, u64)> = None;
        let err = run_import_with_hooks(
            &opts,
            sync_tree,
            |dest| {
                // Simulate another process (e.g. ppm-server startup without the import lock)
                // creating an empty destination directory AFTER our absence check!
                fs::create_dir(dest)?;
                pre_existing_id = Some(crate::platform::file_identity_from_path(dest)?);
                Ok(())
            },
            publish_dir_noreplace,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("appeared before publish"), "unexpected err: {err}");

        // The pre-existing empty directory MUST preserve its exact inode and remain empty!
        let after_id = crate::platform::file_identity_from_path(&dest_home).unwrap();
        assert_eq!(Some(after_id), pre_existing_id, "pre-existing dest dir inode must be preserved!");
        assert_eq!(fs::read_dir(&dest_home).unwrap().count(), 0);
        assert!(importing_leftovers(tmp.path()).is_empty());
    }

    #[test]
    fn sentinel_flush_failure_aborts_before_publish_and_cleans_temp_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let src_db = tmp.path().join("src.db");
        let src_home = tmp.path().join("src-home");
        let dest_home = tmp.path().join("flush-fail-dest");
        make_full_source(&src_db, &src_home);

        let opts = ImportOptions {
            source_db: src_db,
            source_home: Some(src_home),
            dest_home: dest_home.clone(),
            json: false,
            include_large_dbs: false,
        };
        let mut publish_called = false;
        let err = run_import_with_hooks(
            &opts,
            |_| Err("injected fsync EIO".into()),
            |_| Ok(()),
            |_, _, _| {
                publish_called = true;
                Ok(())
            },
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("injected fsync EIO"));
        assert!(!publish_called, "publish must never run after flush error");
        assert!(!dest_home.exists());
        assert!(importing_leftovers(tmp.path()).is_empty());
    }

    #[test]
    fn sentinel_killed_before_publish_cleans_only_recorded_owner_and_preserves_prefix_source_home() {
        let tmp = tempfile::tempdir().unwrap();
        let src_db = tmp.path().join("src.db");
        // Sibling --source-home deliberately named with the `<dest>.importing-` prefix!
        let dest_home = tmp.path().join("killed-dest");
        let prefix_src_home = tmp.path().join("killed-dest.importing-backup");
        make_full_source(&src_db, &prefix_src_home);

        // Also an unrelated sibling matching the exact regex shape WITHOUT `.ppm-rs-import-owner`
        let unowned_sibling = tmp
            .path()
            .join("killed-dest.importing-12345-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        fs::create_dir_all(&unowned_sibling).unwrap();
        fs::write(unowned_sibling.join("keep.txt"), "do-not-delete").unwrap();

        // Simulate SIGKILL right before rename(): exact importer-owned stale temp dir WITH
        // `.ppm-rs-import-owner` AND recorded in `<dest>.lock`; `<dest>` does not exist.
        let stale_name = "killed-dest.importing-999999-deadbeef0123456789abcdef01234567";
        let stale_dir = tmp.path().join(stale_name);
        fs::create_dir_all(&stale_dir).unwrap();
        fs::write(stale_dir.join(OWNER_MARKER), b"ppm-rs-import-owner\n").unwrap();
        fs::write(stale_dir.join("ppm-rs.db"), b"partial-dead-run").unwrap();
        fs::write(tmp.path().join("killed-dest.lock"), format!("{stale_name}\n")).unwrap();
        assert!(!dest_home.exists());

        // Next run removes ONLY the recorded importer-owned stale dir and publishes cleanly!
        let report = run_import(&ImportOptions {
            source_db: src_db,
            source_home: Some(prefix_src_home.clone()),
            dest_home: dest_home.clone(),
            json: false,
            include_large_dbs: false,
        })
        .expect("next run after killed import succeeds");

        assert_eq!(report.counts.get("projects"), Some(&1));
        assert!(dest_home.join("ppm-rs.db").is_file());
        assert!(dest_home.join("account.key").is_file());
        assert!(!stale_dir.exists(), "recorded importer-owned stale dir must be removed");
        // Prefix-matching `--source-home` and unowned sibling MUST both survive untouched!
        assert!(prefix_src_home.join("account.key").is_file(), "source-home named <dest>.importing-backup must survive!");
        assert!(prefix_src_home.join("codex-accounts/cx-1/auth.json").is_file());
        assert_eq!(fs::read_to_string(unowned_sibling.join("keep.txt")).unwrap(), "do-not-delete");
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

    #[cfg(unix)]
    #[test]
    fn copy_dir_recursive_recreates_relative_symlinks_that_stay_inside_the_tree() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src/whisper");
        let dst = tmp.path().join("dst/whisper");
        fs::create_dir_all(src.join("bin/v1")).unwrap();
        fs::create_dir_all(src.join("node_modules/typescript/bin")).unwrap();
        fs::create_dir_all(src.join("node_modules/.bin")).unwrap();
        fs::write(src.join("bin/v1/libwhisper.so.1.9.4"), b"lib").unwrap();
        fs::write(src.join("node_modules/typescript/bin/tsc"), b"tsc").unwrap();
        // a chain, as in a shared library's soname links
        symlink("libwhisper.so.1.9.4", src.join("bin/v1/libwhisper.so.1")).unwrap();
        symlink("libwhisper.so.1", src.join("bin/v1/libwhisper.so")).unwrap();
        // up and over, as npm's .bin
        symlink("../typescript/bin/tsc", src.join("node_modules/.bin/tsc")).unwrap();

        let n = copy_dir_recursive(&src, &dst, false).unwrap();
        assert_eq!(n, 5);
        for (link, target) in [
            ("bin/v1/libwhisper.so.1", "libwhisper.so.1.9.4"),
            ("bin/v1/libwhisper.so", "libwhisper.so.1"),
            ("node_modules/.bin/tsc", "../typescript/bin/tsc"),
        ] {
            let p = dst.join(link);
            assert!(fs::symlink_metadata(&p).unwrap().file_type().is_symlink(), "{link} is a symlink");
            assert_eq!(fs::read_link(&p).unwrap(), Path::new(target));
        }
        assert_eq!(fs::read(dst.join("bin/v1/libwhisper.so")).unwrap(), b"lib");
        assert_eq!(fs::read(dst.join("node_modules/.bin/tsc")).unwrap(), b"tsc");
        // the source is untouched
        assert_eq!(fs::read_link(src.join("bin/v1/libwhisper.so")).unwrap(), Path::new("libwhisper.so.1"));

        // a second run over the same destination succeeds and changes nothing
        assert_eq!(copy_dir_recursive(&src, &dst, false).unwrap(), 5);
        assert_eq!(fs::read(dst.join("bin/v1/libwhisper.so")).unwrap(), b"lib");
    }

    #[cfg(unix)]
    #[test]
    fn copy_dir_recursive_skips_unsafe_symlinks() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret"), b"secret").unwrap();
        let src = tmp.path().join("src/tree");
        let dst = tmp.path().join("dst/tree");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("real"), b"real").unwrap();
        symlink(outside.join("secret"), src.join("absolute")).unwrap();
        symlink("../../../outside/secret", src.join("sub/escapes")).unwrap();
        symlink("missing", src.join("dangling")).unwrap();
        symlink("sub", src.join("to-dir")).unwrap();
        // a link inside the tree whose chain ends outside it
        symlink("escapes-via", src.join("chain")).unwrap();
        symlink(outside.join("secret"), src.join("escapes-via")).unwrap();
        // a directory link that leads outside, then a name under it
        symlink(&outside, src.join("outdir")).unwrap();
        symlink("outdir/secret", src.join("via-outdir")).unwrap();

        let n = copy_dir_recursive(&src, &dst, false).unwrap();
        assert_eq!(n, 1, "only the regular file is copied");
        assert_eq!(fs::read(dst.join("real")).unwrap(), b"real");
        for name in ["absolute", "sub/escapes", "dangling", "to-dir", "chain", "escapes-via", "outdir", "via-outdir"] {
            assert!(fs::symlink_metadata(dst.join(name)).is_err(), "{name} was not carried over");
        }
    }

    #[cfg(unix)]
    #[test]
    fn copy_dir_recursive_skips_a_link_that_leaves_the_tree_and_comes_back_by_name() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("a/whisper");
        let dst = tmp.path().join("b/whisper-new");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("lib"), b"lib").unwrap();
        fs::write(src.join("sub/inner"), b"inner").unwrap();
        // resolves inside the source, but is only right while the root is still called "whisper"
        symlink("../whisper/lib", src.join("climbs-and-returns")).unwrap();
        symlink("../../whisper/lib", src.join("sub/climbs-and-returns")).unwrap();
        // goes up to the root and no further: means the same in any copy
        symlink("../lib", src.join("sub/to-root-file")).unwrap();
        symlink("./inner", src.join("sub/same-dir")).unwrap();

        let n = copy_dir_recursive(&src, &dst, false).unwrap();
        assert_eq!(n, 4, "lib, sub/inner and the two links that stay in the tree");
        assert!(fs::symlink_metadata(dst.join("climbs-and-returns")).is_err());
        assert!(fs::symlink_metadata(dst.join("sub/climbs-and-returns")).is_err());
        assert_eq!(fs::read_link(dst.join("sub/to-root-file")).unwrap(), Path::new("../lib"));
        assert_eq!(fs::read(dst.join("sub/to-root-file")).unwrap(), b"lib");
        assert_eq!(fs::read(dst.join("sub/same-dir")).unwrap(), b"inner");
    }

    #[cfg(unix)]
    #[test]
    fn copy_dir_recursive_never_replaces_a_real_file_with_a_symlink() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        let dst = tmp.path().join("dst");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dst).unwrap();
        fs::write(src.join("a"), b"a").unwrap();
        symlink("a", src.join("b")).unwrap();
        fs::write(dst.join("b"), b"mine").unwrap();
        copy_dir_recursive(&src, &dst, false).unwrap();
        assert_eq!(fs::read(dst.join("b")).unwrap(), b"mine");
        assert!(!fs::symlink_metadata(dst.join("b")).unwrap().file_type().is_symlink());
    }

    #[test]
    fn chat_sessions_import_ignores_last_known_title_and_orig_title_and_reads_disk_titles() {
        let tmp = tempfile::tempdir().unwrap();
        let src_db = tmp.path().join("src.db");
        let src_home = tmp.path().join("src-home");
        let dest_home = tmp.path().join("dest-home");
        fs::create_dir_all(src_home.join("codex-accounts/acct1/sessions/2026/12/01")).unwrap();
        fs::create_dir_all(
            src_home.join("antigravity-accounts/ag1/.gemini/antigravity/brain/ag-live-1234/.system_generated/logs"),
        )
        .unwrap();

        let cx_live_id = "11111111-2222-4333-8444-555555555555";
        let cx_no_rollout_id = "66666666-7777-4888-8999-aaaaaaaaaaaa";
        let ag_live_id = "ag-live-1234";
        let ag_missing_id = "ag-miss-9999";

        // Rollout on disk for cx_live_id
        fs::write(
            src_home.join(format!(
                "codex-accounts/acct1/sessions/2026/12/01/rollout-2026-12-01T00-00-00-{cx_live_id}.jsonl"
            )),
            format!(
                "{}\n{}\n",
                serde_json::json!({"type":"session_meta","payload":{"id":cx_live_id,"cwd":"/work/demo"}}),
                serde_json::json!({"type":"event_msg","payload":{"type":"user_message","message":"<ppm-shared-context>\nctx\n</ppm-shared-context>\n\nRollout Real Prompt"}}),
            ),
        )
        .unwrap();

        // Antigravity transcript on disk for ag_live_id
        fs::write(
            src_home.join(format!(
                "antigravity-accounts/ag1/.gemini/antigravity/brain/{ag_live_id}/.system_generated/logs/transcript.jsonl"
            )),
            format!(
                "{}\n",
                serde_json::json!({"step_index":0,"type":"USER_INPUT","content":"<USER_REQUEST>\nAG Disk Title\n</USER_REQUEST>"}),
            ),
        )
        .unwrap();

        let conn = Connection::open(&src_db).unwrap();
        conn.execute_batch(
            "CREATE TABLE projects(id INTEGER PRIMARY KEY, name TEXT UNIQUE NOT NULL, path TEXT NOT NULL, sort_order INTEGER DEFAULT 0);
             CREATE TABLE config(key TEXT PRIMARY KEY, value TEXT);
             CREATE TABLE session_metadata(session_id TEXT PRIMARY KEY, project_name TEXT, project_path TEXT, created_at TEXT, tag_id INTEGER, unread_count INTEGER, unread_type TEXT, last_known_title TEXT, provider_id TEXT, codex_account_id TEXT, account_id TEXT, migrated_to TEXT, design_slug TEXT, permission_mode TEXT, spawned_by TEXT, assistant INTEGER);
             CREATE TABLE session_titles(session_id TEXT PRIMARY KEY, title TEXT);",
        )
        .unwrap();
        conn.execute("INSERT INTO projects(id,name,path,sort_order) VALUES(1,'demo','/work/demo',0)", []).unwrap();
        // Migrated codex with stale orig title in session_titles AND stale last_known_title
        conn.execute(
            "INSERT INTO session_metadata VALUES('cx-orig','demo','/work/demo','2026-12-01 00:00:00',NULL,0,NULL,'Stale Last Known','codex',NULL,NULL,?1,NULL,NULL,NULL,0)",
            [cx_live_id],
        ).unwrap();
        conn.execute(
            "INSERT INTO session_metadata VALUES(?1,'demo','/work/demo','2026-12-01 00:00:05',NULL,0,NULL,'Stale Live Last Known','codex',NULL,NULL,NULL,NULL,NULL,NULL,0)",
            [cx_live_id],
        ).unwrap();
        conn.execute("INSERT INTO session_titles VALUES('cx-orig','Stale Orig Placeholder')", []).unwrap();

        // Codex with no rollout and stale last_known_title -> provider default "Codex session"
        conn.execute(
            "INSERT INTO session_metadata VALUES(?1,'demo','/work/demo','2026-12-01 00:01:00',NULL,0,NULL,'Must Ignore Last Known','codex',NULL,NULL,NULL,NULL,NULL,NULL,0)",
            [cx_no_rollout_id],
        ).unwrap();

        // Antigravity with disk transcript & stale orig title
        conn.execute(
            "INSERT INTO session_metadata VALUES('ag-orig','demo','/work/demo','2026-12-01 00:02:00',NULL,0,NULL,'Stale AG','antigravity',NULL,NULL,?1,NULL,NULL,NULL,0)",
            [ag_live_id],
        ).unwrap();
        conn.execute(
            "INSERT INTO session_metadata VALUES(?1,'demo','/work/demo','2026-12-01 00:02:05',NULL,0,NULL,'Stale AG Live','antigravity',NULL,NULL,NULL,NULL,NULL,NULL,0)",
            [ag_live_id],
        ).unwrap();
        conn.execute("INSERT INTO session_titles VALUES('ag-orig','Stale AG Orig Title')", []).unwrap();

        // Antigravity without transcript -> "Antigravity <id[:8]>" (including multibyte char at byte 8)
        let ag_utf8_id = "1234567éx";
        conn.execute(
            "INSERT INTO session_metadata VALUES(?1,'demo','/work/demo','2026-12-01 00:03:00',NULL,0,NULL,'Ignore AG Last Known','antigravity',NULL,NULL,NULL,NULL,NULL,NULL,0)",
            [ag_missing_id],
        ).unwrap();
        conn.execute(
            "INSERT INTO session_metadata VALUES(?1,'demo','/work/demo','2026-12-01 00:03:30',NULL,0,NULL,'Ignore AG UTF8','antigravity',NULL,NULL,NULL,NULL,NULL,NULL,0)",
            [ag_utf8_id],
        ).unwrap();

        // Live session_titles with shared-context wrapper -> stripped (including leading BOM U+FEFF)
        conn.execute(
            "INSERT INTO session_metadata VALUES('cx-ctx','demo','/work/demo','2026-12-01 00:04:00',NULL,0,NULL,'Ignored','codex',NULL,NULL,NULL,NULL,NULL,NULL,0)",
            [],
        ).unwrap();
        conn.execute(
            "INSERT INTO session_titles VALUES('cx-ctx','\u{FEFF}<ppm-shared-context>\nsecret\n</ppm-shared-context>\n\nClean Live Title')",
            [],
        ).unwrap();
        drop(conn);

        run_import(&ImportOptions {
            source_db: src_db,
            source_home: Some(src_home),
            dest_home: dest_home.clone(),
            json: false,
            include_large_dbs: false,
        })
        .unwrap();

        let db = storage::open(&dest_home).unwrap();
        let title_of = |id: &str| -> String {
            db.query_row("SELECT title FROM chat_sessions WHERE id=?1", [id], |r| r.get(0)).unwrap()
        };
        assert_eq!(title_of("cx-orig"), "Rollout Real Prompt");
        assert_eq!(title_of(cx_no_rollout_id), "Codex session");
        assert_eq!(title_of("ag-orig"), "AG Disk Title");
        assert_eq!(title_of(ag_missing_id), "Antigravity ag-miss-");
        assert_eq!(title_of(ag_utf8_id), "Antigravity 1234567é");
        assert_eq!(title_of("cx-ctx"), "Clean Live Title");
    }

    #[test]
    fn orphan_migrated_claude_parent_resolves_child_spawned_by_to_live_id() {
        let tmp = tempfile::tempdir().unwrap();
        let src_db = tmp.path().join("src.db");
        let src_home = tmp.path().join("src-home");
        let dest_home = tmp.path().join("dest-home");
        fs::create_dir_all(&src_home).unwrap();

        let cl_orig = "11111111-1111-4111-8111-111111111111";
        let cl_live = "22222222-2222-4222-8222-222222222222";
        let cl_child = "33333333-3333-4333-8333-333333333333";

        let conn = Connection::open(&src_db).unwrap();
        conn.execute_batch(
            "CREATE TABLE projects(id INTEGER PRIMARY KEY, name TEXT UNIQUE NOT NULL, path TEXT NOT NULL, sort_order INTEGER DEFAULT 0);
             CREATE TABLE config(key TEXT PRIMARY KEY, value TEXT);
             CREATE TABLE session_metadata(session_id TEXT PRIMARY KEY, project_name TEXT, project_path TEXT, created_at TEXT, tag_id INTEGER, unread_count INTEGER, unread_type TEXT, last_known_title TEXT, provider_id TEXT, codex_account_id TEXT, account_id TEXT, migrated_to TEXT, design_slug TEXT, permission_mode TEXT, spawned_by TEXT, assistant INTEGER);
             CREATE TABLE session_titles(session_id TEXT PRIMARY KEY, title TEXT);",
        )
        .unwrap();
        conn.execute("INSERT INTO projects VALUES(1,'demo','/work/demo',0)", [])
            .unwrap();
        // Only `cl_orig` exists in session_metadata (migrated_to = cl_live; no separate cl_live row).
        conn.execute(
            "INSERT INTO session_metadata VALUES(?1,'demo','/work/demo','2026-12-01 00:01:00',NULL,0,NULL,'Parent','claude',NULL,NULL,?2,NULL,NULL,NULL,0)",
            rusqlite::params![cl_orig, cl_live],
        )
        .unwrap();
        // Child's spawned_by points at `cl_orig`.
        conn.execute(
            "INSERT INTO session_metadata VALUES(?1,'demo','/work/demo','2026-12-01 00:02:00',NULL,0,NULL,'Child','claude',NULL,NULL,NULL,NULL,NULL,?2,0)",
            rusqlite::params![cl_child, cl_orig],
        )
        .unwrap();
        drop(conn);

        run_import(&ImportOptions {
            source_db: src_db,
            source_home: Some(src_home),
            dest_home: dest_home.clone(),
            json: false,
            include_large_dbs: false,
        })
        .unwrap();

        let db = storage::open(&dest_home).unwrap();
        let has_live: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM chat_sessions WHERE id=?1)",
                [cl_live],
                |r| r.get(0),
            )
            .unwrap();
        let has_orig: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM chat_sessions WHERE id=?1)",
                [cl_orig],
                |r| r.get(0),
            )
            .unwrap();
        assert!(has_live, "migrated Claude parent must be imported under live ID");
        assert!(!has_orig, "migrated Claude parent must not be stored under orig ID");

        let stored_parent: String = db
            .query_row(
                "SELECT parent FROM chat_spawns WHERE child=?1",
                [cl_child],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            stored_parent, cl_live,
            "child spawned_by=orig must resolve to imported parent live ID"
        );
    }

    /// A database made by TS before 62e0cb35c never holds a `smart_approvals` or `remembered_approvals` row unless the
    /// user changed the switch: that TS turns both on for a new install in memory only (`createDefault`, absent from
    /// `CONFIG_TABLE_KEYS`) and forgets them at its first restart. The imported install must read as TS reads that database — both off — and ask
    /// again only what TS still asks: nothing once the question was answered, both when it never was.
    #[test]
    fn an_imported_ts_database_without_the_switch_rows_reads_both_off_and_asks_only_what_ts_asks() {
        const IDS: [&str; 2] = ["smart-approvals-2026-11", "remembered-approvals-2026-11"];
        // TS records both questions as answered "on" at its first `/api/feature-intros` read on a new install.
        let answered = json!({
            "smart-approvals-2026-11": {"skips": 0, "via": "settings", "answeredAt": "2026-12-01T00:00:00.000Z", "answer": "on"},
            "remembered-approvals-2026-11": {"skips": 0, "via": "settings", "answeredAt": "2026-12-01T00:00:00.000Z", "answer": "on"},
        });
        for (label, intros, asked) in [("answered", Some(answered), vec![]), ("never asked", None, IDS.to_vec())] {
            let tmp = tempfile::tempdir().unwrap();
            let (src_db, src_home, dest_home) = (tmp.path().join("src.db"), tmp.path().join("src-home"), tmp.path().join("dest-home"));
            make_full_source(&src_db, &src_home);
            {
                let conn = Connection::open(&src_db).unwrap();
                let rows: i64 = conn
                    .query_row("SELECT count(*) FROM config WHERE key IN ('smart_approvals','remembered_approvals')", [], |r| r.get(0))
                    .unwrap();
                assert_eq!(rows, 0, "{label}: the source holds neither switch row");
                if let Some(intros) = &intros {
                    conn.execute("INSERT INTO config VALUES('feature_intros', ?1)", [intros.to_string()]).unwrap();
                }
            }
            let opts = ImportOptions { source_db: src_db, source_home: Some(src_home), dest_home: dest_home.clone(), json: false, include_large_dbs: false };
            run_import(&opts).expect("import succeeds");

            let mut db = storage::open(&dest_home).unwrap();
            for key in ["smart_approvals", "remembered_approvals"] {
                assert_eq!(crate::basic::settings_store::get(&db, key).unwrap(), None, "{label}: {key} reads off");
            }
            let view = crate::bootstrap::choices::view_in(&mut db).unwrap();
            let mut pending: Vec<&str> = view["pending"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|i| i["id"].as_str())
                .filter(|id| IDS.contains(id))
                .collect();
            pending.sort();
            let mut asked = asked;
            asked.sort();
            assert_eq!(pending, asked, "{label}: the questions still asked");
            // Reading the view settles nothing for a switch with no row: both stay off.
            for key in ["smart_approvals", "remembered_approvals"] {
                assert_eq!(crate::basic::settings_store::get(&db, key).unwrap(), None, "{label}: {key} still off");
            }
        }
    }

    /// The six keys of TS `PpmConfig` that have no `DEFAULT_CONFIG` entry, which TS read back only from
    /// 62e0cb35c on, come across as stored, and Rust reads each back from its own home after a restart.
    #[test]
    fn the_six_optional_config_switches_cross_the_import_and_survive_a_restart() {
        let rows = [
            ("agent_org", json!({"enabled": true, "managerOnlyAnnounced": ["/proj"]})),
            ("smart_approvals", json!({"enabled": false})),
            ("remembered_approvals", json!({"enabled": true})),
            ("hard_limits_in_bypass", json!(true)),
            ("android", json!({"sdk_root": "/opt/android-sdk", "max_concurrent": 2})),
            ("cloud_url", json!("https://cloud.example.test")),
        ];
        let tmp = tempfile::tempdir().unwrap();
        let (src_db, src_home, dest_home) = (tmp.path().join("src.db"), tmp.path().join("src-home"), tmp.path().join("dest-home"));
        make_full_source(&src_db, &src_home);
        {
            let conn = Connection::open(&src_db).unwrap();
            for (key, value) in &rows {
                conn.execute("INSERT OR REPLACE INTO config VALUES(?1, ?2)", rusqlite::params![key, value.to_string()]).unwrap();
            }
        }
        let opts = ImportOptions { source_db: src_db, source_home: Some(src_home), dest_home: dest_home.clone(), json: false, include_large_dbs: false };
        let report = run_import(&opts).expect("import succeeds");
        assert!(!report.warnings.iter().any(|w| w.contains("agent_org")), "no agent_org warning: {:?}", report.warnings);

        for pass in ["after the import", "after a restart"] {
            let db = storage::open(&dest_home).unwrap();
            for (key, value) in &rows {
                assert_eq!(crate::basic::settings_store::get(&db, key).unwrap().as_ref(), Some(value), "{pass}: {key}");
            }
            assert!(crate::org::enabled(&db).unwrap(), "{pass}: the org chart reads on");
            assert!(crate::smart_approval::hard_limits_in_bypass::hard_limits_in_bypass(&db), "{pass}: hard limits in Bypass");
            assert_eq!(crate::bootstrap::choices::read(&db, "android").unwrap()["max_concurrent"], 2, "{pass}: android");
        }
    }
}
