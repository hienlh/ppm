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
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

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

/// Copies a SQLite database and its `-wal` side by side into `dir` (never the `-shm`), so a reader of the copy sees
/// everything committed while the source folder is left exactly as it was: even a read-only open of a WAL database
/// creates `-wal` and `-shm` beside it, and writes read marks into an `-shm` that is there. A copy taken while either
/// file changed is taken again (three times, half a second apart), then refused, since something is writing.
fn copy_with_wal(src: &Path, dir: &Path) -> std::result::Result<PathBuf, String> {
    fn stamp(path: &Path) -> Option<(u64, SystemTime)> {
        let meta = fs::metadata(path).ok()?;
        Some((meta.len(), meta.modified().ok()?))
    }
    let name = src.file_name().ok_or_else(|| format!("not a file: {}", src.display()))?;
    let mut wal_name = name.to_os_string();
    wal_name.push("-wal");
    let wal = src.with_file_name(&wal_name);
    let dst = dir.join(name);
    let dst_wal = dir.join(&wal_name);
    for attempt in 0..3 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(500));
        }
        let before = (stamp(src), stamp(&wal));
        fs::copy(src, &dst).map_err(|e| format!("cannot copy {}: {e}", src.display()))?;
        let _ = fs::remove_file(&dst_wal);
        if before.1.is_some() {
            fs::copy(&wal, &dst_wal).map_err(|e| format!("cannot copy {}: {e}", wal.display()))?;
        }
        if (stamp(src), stamp(&wal)) == before {
            return Ok(dst);
        }
    }
    Err(format!("{} kept changing while it was copied; something is writing to it", src.display()))
}

/// Snapshots a SQLite WAL database into `dst` with SQLite's `VACUUM INTO`, read from a copy (`copy_with_wal`) so the
/// source folder gains no `-shm`/`-wal`. Only when the source keeps changing — a live writer, whose `-wal` and `-shm`
/// are there already — is it read in place, where `VACUUM INTO` still never sees a torn page.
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
    let scratch = tempfile::tempdir()?;
    let read_from = copy_with_wal(src, scratch.path()).unwrap_or_else(|_| src.to_path_buf());
    let conn = Connection::open_with_flags(&read_from, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    conn.execute_batch("PRAGMA trusted_schema=OFF;")?;
    conn.execute("VACUUM INTO ?1", [dst.to_string_lossy().as_ref()])?;
    Ok(true)
}

/// Stages all core on-disk directories, companion files, and SQLite snapshots into
/// `stage_root` (offline temp home) before single-`rename()` publish.
pub(crate) fn stage(
    source_home: Option<&Path>,
    stage_root: &Path,
    include_large_dbs: bool,
    report: &mut ImportReport,
) -> Result<()> {
    let Some(sh) = source_home else {
        return Ok(());
    };

    for &dir_name in CORE_PRIVATE_DIRS {
        let src_dir = sh.join(dir_name);
        if let Ok(meta) = fs::symlink_metadata(&src_dir) {
            if !platform_win::is_symlink_or_reparse(&meta) && meta.is_dir() {
                let dst_dir = stage_root.join(dir_name);
                let _files = copy_dir_recursive(&src_dir, &dst_dir, true)?;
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
                report.copied_dirs.push(dir_name.into());
            }
        }
    }

    for &(file_name, private) in CORE_FILES {
        let src_file = sh.join(file_name);
        let dst_file = stage_root.join(file_name);
        if copy_file_if_missing(&src_file, &dst_file, private)? {
            report.copied_files.push(file_name.into());
        }
    }

    // Compatible companion SQLite DBs:
    // - `query-audit.db` is small (~1 MB), snapshot automatically via VACUUM INTO.
    if snapshot_sqlite_file(&sh.join("query-audit.db"), &stage_root.join("query-audit.db"))? {
        report.copied_files.push("query-audit.db".into());
    }

    // - `search-index-v3.db` (~1 GB) and `session-trace.db` (~500 MB) are schema-compatible
    //   and snapshotted on opt-in `--include-large-dbs` (otherwise search-index rebuilds lazily).
    if include_large_dbs {
        for db_name in ["search-index-v3.db", "session-trace.db"] {
            if snapshot_sqlite_file(&sh.join(db_name), &stage_root.join(db_name))? {
                report.copied_files.push(db_name.into());
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every file under `dir` with its bytes and modification time.
    fn files_of(dir: &Path) -> Vec<(PathBuf, Vec<u8>, Option<SystemTime>)> {
        let mut out: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| {
                let p = e.unwrap().path();
                let mtime = fs::metadata(&p).unwrap().modified().ok();
                (p.clone(), fs::read(&p).unwrap(), mtime)
            })
            .collect();
        out.sort();
        out
    }

    fn read_v(db: &Path) -> String {
        let c = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        c.query_row("SELECT v FROM t", [], |r| r.get(0)).unwrap()
    }

    /// A WAL database closed cleanly is one file; reading it in place, even read-only, used to leave `-wal` and
    /// `-shm` beside it in the source home.
    #[test]
    fn a_snapshot_adds_no_wal_or_shm_beside_a_closed_wal_database() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        fs::create_dir(&src).unwrap();
        let db = src.join("query-audit.db");
        Connection::open(&db)
            .unwrap()
            .execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE t(v TEXT); INSERT INTO t VALUES('closed');")
            .unwrap();
        let before = files_of(&src);
        assert_eq!(before.len(), 1);
        let dst = tmp.path().join("query-audit.db");
        assert!(snapshot_sqlite_file(&db, &dst).unwrap());
        assert_eq!(files_of(&src), before);
        assert_eq!(read_v(&dst), "closed");
    }

    /// A process killed with its last writes still in the WAL (its handle kept open here, so SQLite never
    /// checkpoints): the snapshot carries them, and not a byte beside the source changes, `-shm` included.
    #[test]
    fn a_snapshot_carries_what_only_the_wal_holds_and_leaves_the_source_as_it_was() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        fs::create_dir(&src).unwrap();
        let db = src.join("ppm.db");
        let writer = Connection::open(&db).unwrap();
        writer
            .execute_batch(
                "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
                 CREATE TABLE t(v TEXT); INSERT INTO t VALUES('in the wal');",
            )
            .unwrap();
        assert!(src.join("ppm.db-wal").metadata().unwrap().len() > 0);
        let before = files_of(&src);
        let dst = tmp.path().join("ppm.db");
        assert!(snapshot_sqlite_file(&db, &dst).unwrap());
        assert_eq!(files_of(&src), before);
        assert_eq!(read_v(&dst), "in the wal");
        std::mem::forget(writer);
    }
}
