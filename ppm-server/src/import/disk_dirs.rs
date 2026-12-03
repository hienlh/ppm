//! On-disk directory & companion-file importer (read-only copy from
//! `--source-home` into `<dest-home>`, never moving or modifying source).
//!
//! Peer `import_ext` owns: `assistant/`, `card-files/`, `schedule-runs/`,
//! `vault-files/`, `design-share.key`.
//! `accounts.rs` owns: `codex-accounts/`, `antigravity-accounts/`.
//! `import/mod.rs` pre-step owns: `account.key`.
use super::{copy_dir_recursive, copy_file_if_missing, ImportReport};
use crate::storage::{platform_win, Result};
use rusqlite::{Connection, OpenFlags};
use std::{fs, path::Path};

/// Directories copied recursively with standard permissions (preserves `+x`
/// for downloaded binaries in `lsp-servers/`, `whisper/`, `mediamtx/`).
const CORE_STANDARD_DIRS: &[&str] = &[
    "memory",
    "memory-embed",
    "memory-pulse",
    "avatars",
    "uploads",
    "session-baselines",
    "extensions",
    "extension-data",
    "lsp-servers",
    "whisper",
    "mediamtx",
    "web-browser",
    "remote-desktop",
    "android",
    "design-shots",
];

/// Directories copied recursively with private 0700/0600 permissions.
const CORE_PRIVATE_DIRS: &[&str] = &["session-turn-grants"];

/// Small standalone files copied into `<dest-home>`.
const CORE_FILES: &[(&str, bool)] = &[
    ("approval-rules.json", true),
    ("android-ownership.json", false),
];

/// Safely snapshots a read-only SQLite WAL database into `dst` using SQLite's
/// `VACUUM INTO` so live WAL writers on `src` never cause torn pages.
fn snapshot_sqlite_file(src: &Path, dst: &Path) -> Result<bool> {
    let meta = match fs::symlink_metadata(src) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    if platform_win::is_symlink_or_reparse(&meta) || !meta.is_file() {
        return Ok(false);
    }
    if dst.exists() {
        let _ = fs::remove_file(dst);
        let _ = fs::remove_file(format!("{}-wal", dst.display()));
        let _ = fs::remove_file(format!("{}-shm", dst.display()));
    }
    let conn = Connection::open_with_flags(src, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    conn.execute_batch("PRAGMA trusted_schema=OFF;")?;
    conn.execute("VACUUM INTO ?1", [dst.to_string_lossy().as_ref()])?;
    Ok(true)
}

/// Stages all core on-disk directories, companion files, and SQLite snapshots into
/// `stage_root` before DB commit. Returns top-level entry names staged for atomic publish.
pub(crate) fn stage(
    source_home: Option<&Path>,
    stage_root: &Path,
    include_large_dbs: bool,
    report: &mut ImportReport,
) -> Result<Vec<String>> {
    let Some(sh) = source_home else {
        return Ok(Vec::new());
    };
    let mut staged = Vec::new();

    for &dir_name in CORE_PRIVATE_DIRS {
        let src_dir = sh.join(dir_name);
        if let Ok(meta) = fs::symlink_metadata(&src_dir) {
            if !platform_win::is_symlink_or_reparse(&meta) && meta.is_dir() {
                let dst_dir = stage_root.join(dir_name);
                let _files = copy_dir_recursive(&src_dir, &dst_dir, true)?;
                staged.push(dir_name.into());
                report.copied_dirs.push(dir_name.into());
            }
        }
    }

    for &dir_name in CORE_STANDARD_DIRS {
        let src_dir = sh.join(dir_name);
        if let Ok(meta) = fs::symlink_metadata(&src_dir) {
            if !platform_win::is_symlink_or_reparse(&meta) && meta.is_dir() {
                let dst_dir = stage_root.join(dir_name);
                let _files = copy_dir_recursive(&src_dir, &dst_dir, false)?;
                staged.push(dir_name.into());
                report.copied_dirs.push(dir_name.into());
            }
        }
    }

    for &(file_name, private) in CORE_FILES {
        let src_file = sh.join(file_name);
        let dst_file = stage_root.join(file_name);
        if copy_file_if_missing(&src_file, &dst_file, private)? {
            staged.push(file_name.into());
            report.copied_files.push(file_name.into());
        }
    }

    // Compatible companion SQLite DBs:
    // - `query-audit.db` is small (~1 MB), snapshot automatically via VACUUM INTO.
    if snapshot_sqlite_file(&sh.join("query-audit.db"), &stage_root.join("query-audit.db"))? {
        staged.push("query-audit.db".into());
        report.copied_files.push("query-audit.db".into());
    }

    // - `search-index-v3.db` (~1 GB) and `session-trace.db` (~500 MB) are schema-compatible
    //   and snapshotted on opt-in `--include-large-dbs` (otherwise search-index rebuilds lazily).
    if include_large_dbs {
        for db_name in ["search-index-v3.db", "session-trace.db"] {
            if snapshot_sqlite_file(&sh.join(db_name), &stage_root.join(db_name))? {
                staged.push(db_name.into());
                report.copied_files.push(db_name.into());
            }
        }
    }

    Ok(staged)
}

/// Returns all top-level entry names that core staging may publish into `dest_home`.
pub(crate) fn planned_dest_entries(include_large_dbs: bool) -> Vec<&'static str> {
    let mut entries: Vec<&'static str> = vec!["account.key", "codex-accounts", "antigravity-accounts"];
    entries.extend_from_slice(CORE_PRIVATE_DIRS);
    entries.extend_from_slice(CORE_STANDARD_DIRS);
    for &(f, _) in CORE_FILES {
        entries.push(f);
    }
    entries.push("query-audit.db");
    if include_large_dbs {
        entries.push("search-index-v3.db");
        entries.push("session-trace.db");
    }
    entries
}
