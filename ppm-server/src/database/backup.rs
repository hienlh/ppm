//! Automatic SQLite database snapshots, Grandfather-Father-Son retention, vault file
//! archiving, and safe restore (`src/services/db-backup/` in TS `b22b8718`).
//!
//! Snapshots live outside the live PPM home (`~/.ppm-backups` for default `~/.ppm-rs` /
//! `~/.ppm`, or `<home>/backups` under an isolated `PPM_RS_HOME` so tests never touch the
//! user's real home). Every snapshot is written with `VACUUM INTO` under a `.partial` name,
//! verified with `PRAGMA integrity_check`, and published atomically by rename.
use crate::{
    network::supervisor_state,
    platform,
    storage::platform_win,
    vault::files as vault_files,
};
use chrono::{DateTime, Datelike, NaiveDateTime, Utc};
use rusqlite::{Connection, OpenFlags};
use serde_json::json;
use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub(crate) const DB_BACKUP_INTERVAL_MS: u64 = 3_600_000;
pub(crate) const DB_BACKUP_START_DELAY_MS: u64 = 30_000;
pub(crate) const DB_BACKUP_STALE_WARN_MS: i64 = 21_600_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupReason {
    Hourly,
    Premigrate,
    Start,
    Manual,
}

impl BackupReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hourly => "hourly",
            Self::Premigrate => "premigrate",
            Self::Start => "start",
            Self::Manual => "manual",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "hourly" => Some(Self::Hourly),
            "premigrate" => Some(Self::Premigrate),
            "start" => Some(Self::Start),
            "manual" => Some(Self::Manual),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedBackupName {
    pub db_stem: String,
    pub date: DateTime<Utc>,
    pub reason: BackupReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetentionPolicy {
    pub recent: usize,
    pub daily: usize,
    pub weekly: usize,
}

pub const DEFAULT_RETENTION: RetentionPolicy = RetentionPolicy {
    recent: 6,
    daily: 7,
    weekly: 4,
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VaultFilesResult {
    pub kept: usize,
    pub missing: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct BackupResult {
    pub path: PathBuf,
    pub bytes: u64,
    pub ms: u64,
    pub pruned: Vec<String>,
    pub vault_files: Option<(usize, usize)>,
}

#[derive(Debug, Clone)]
pub struct BackupEntry {
    pub name: String,
    pub path: PathBuf,
    pub bytes: u64,
    pub date: DateTime<Utc>,
    pub reason: BackupReason,
}

pub struct BackupOptions<'a> {
    pub source_db: Option<&'a Connection>,
    pub db_path: &'a Path,
    pub backups_dir: Option<&'a Path>,
    pub retention: RetentionPolicy,
    pub now: Option<DateTime<Utc>>,
}

impl<'a> BackupOptions<'a> {
    pub fn for_path(db_path: &'a Path) -> Self {
        Self {
            source_db: None,
            db_path,
            backups_dir: None,
            retention: DEFAULT_RETENTION,
            now: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RestoreResult {
    pub restored_from: PathBuf,
    pub db_path: PathBuf,
    pub archived_to: Option<PathBuf>,
    pub bytes: u64,
    pub vault_files: Option<(usize, usize)>,
}

// ---------------------------------------------------------------------------
// Paths & naming (`db-backup-paths.ts`)
// ---------------------------------------------------------------------------

fn paths_equal(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        let canon = fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        #[cfg(windows)]
        {
            let s = canon.to_string_lossy();
            s.strip_prefix(r"\\?\").unwrap_or(&s).to_ascii_lowercase()
        }
        #[cfg(not(windows))]
        {
            canon.to_string_lossy().into_owned()
        }
    };
    norm(a) == norm(b)
}

pub(crate) fn backups_dir_with_user_home(home: &Path, user_home: Option<&Path>) -> PathBuf {
    let is_default_prod = user_home.is_some_and(|uh| {
        paths_equal(home, &uh.join(".ppm-rs")) || paths_equal(home, &uh.join(".ppm"))
    });
    if is_default_prod {
        user_home.unwrap().join(".ppm-backups")
    } else {
        home.join("backups")
    }
}

/// Outside `~/.ppm-rs` / `~/.ppm` in production (`~/.ppm-backups`), inside `<home>/backups`
/// under any isolated `PPM_RS_HOME` (tests).
pub(crate) fn backups_dir(home: &Path) -> PathBuf {
    let uh = platform::user_home_dir();
    backups_dir_with_user_home(home, uh.as_deref())
}

pub fn format_backup_stamp(dt: DateTime<Utc>) -> String {
    dt.format("%Y%m%dT%H%M%SZ").to_string()
}

pub fn db_stem(db_path: &Path) -> String {
    let base = db_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("ppm-rs.db");
    base.strip_suffix(".db").unwrap_or(base).to_owned()
}

pub fn backup_file_name(db_file: &str, dt: DateTime<Utc>, reason: BackupReason) -> String {
    let base = Path::new(db_file)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(db_file);
    let stem = base.strip_suffix(".db").unwrap_or(base);
    format!("{stem}-{}-{}.db", format_backup_stamp(dt), reason.as_str())
}

/// Inverse of `backup_file_name`. Returns `None` for `.partial` or any foreign file.
pub fn parse_backup_name(name: &str) -> Option<ParsedBackupName> {
    let stem_all = name.strip_suffix(".db")?;
    let (before_reason, reason_str) = stem_all.rsplit_once('-')?;
    let reason = BackupReason::parse(reason_str)?;
    let (db_stem, stamp) = before_reason.rsplit_once('-')?;
    if db_stem.is_empty() || stamp.len() != 16 {
        return None;
    }
    let b = stamp.as_bytes();
    if b[8] != b'T' || b[15] != b'Z' {
        return None;
    }
    if !b[0..8].iter().all(u8::is_ascii_digit) || !b[9..15].iter().all(u8::is_ascii_digit) {
        return None;
    }
    let naive = NaiveDateTime::parse_from_str(stamp, "%Y%m%dT%H%M%SZ").ok()?;
    let date = DateTime::<Utc>::from_naive_utc_and_offset(naive, Utc);
    Some(ParsedBackupName {
        db_stem: db_stem.to_owned(),
        date,
        reason,
    })
}

// ---------------------------------------------------------------------------
// Grandfather-father-son retention (`db-backup-retention.ts`)
// ---------------------------------------------------------------------------

fn day_key(d: DateTime<Utc>) -> String {
    d.format("%Y-%m-%d").to_string()
}

fn week_key(d: DateTime<Utc>) -> String {
    let iso = d.iso_week();
    format!("{:04}-W{:02}", iso.year(), iso.week())
}

fn parse_and_sort(names: &[String], target_stem: &str) -> Vec<(String, ParsedBackupName)> {
    let mut parsed: Vec<(String, ParsedBackupName)> = names
        .iter()
        .filter_map(|n| {
            let p = parse_backup_name(n)?;
            (p.db_stem == target_stem).then(|| (n.clone(), p))
        })
        .collect();
    // Newest-first; tie-break deterministically by filename descending.
    parsed.sort_by(|a, b| b.1.date.cmp(&a.1.date).then_with(|| b.0.cmp(&a.0)));
    parsed
}

/// The snapshots the GFS policy keeps, newest-first.
pub fn select_backups_to_keep(
    names: &[String],
    target_stem: &str,
    policy: RetentionPolicy,
) -> Vec<String> {
    let sorted = parse_and_sort(names, target_stem);
    let mut keep: HashSet<String> = HashSet::new();

    for (name, _) in sorted.iter().take(policy.recent) {
        keep.insert(name.clone());
    }

    let mut take_newest_per_bucket = |key_fn: fn(DateTime<Utc>) -> String, limit: usize| {
        let mut seen: HashSet<String> = HashSet::new();
        for (name, parsed) in &sorted {
            let k = key_fn(parsed.date);
            if seen.len() >= limit && !seen.contains(&k) {
                continue;
            }
            if seen.contains(&k) {
                continue;
            }
            seen.insert(k);
            keep.insert(name.clone());
        }
    };
    take_newest_per_bucket(day_key, policy.daily);
    take_newest_per_bucket(week_key, policy.weekly);

    sorted
        .into_iter()
        .filter(|(name, _)| keep.contains(name))
        .map(|(name, _)| name)
        .collect()
}

/// The snapshots the GFS policy discards (never touches unparseable files or other stems).
pub fn select_backups_to_delete(
    names: &[String],
    target_stem: &str,
    policy: RetentionPolicy,
) -> Vec<String> {
    let keep: HashSet<String> = select_backups_to_keep(names, target_stem, policy)
        .into_iter()
        .collect();
    parse_and_sort(names, target_stem)
        .into_iter()
        .filter(|(name, _)| !keep.contains(name))
        .map(|(name, _)| name)
        .collect()
}

// ---------------------------------------------------------------------------
// Vault file pool beside snapshots (`db-backup-vault-files.ts`)
// ---------------------------------------------------------------------------

fn is_valid_vault_file_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// `vault-files/` beside `ppm-rs.db` / `ppm.db`, `vault-files.<profile>/` beside profiled DBs.
pub fn vault_files_dir_for(db_path: &Path) -> PathBuf {
    let stem = db_stem(db_path);
    let profile = if stem == "ppm" || stem == "ppm-rs" {
        ""
    } else if let Some(rest) = stem.strip_prefix("ppm-rs.") {
        rest
    } else if let Some(rest) = stem.strip_prefix("ppm.") {
        rest
    } else {
        &stem
    };
    let dir_name = if profile.is_empty() {
        "vault-files".to_owned()
    } else {
        format!("vault-files.{profile}")
    };
    db_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(dir_name)
}

/// This build's vault file pool beside its snapshots: `vault-files.ppm-rs/` (`vault-files.ppm-rs.<profile>/`). Never
/// the name PPM 0.27 uses (`vault-files/`, `vault-files.<profile>/`): both builds keep their snapshots in
/// `~/.ppm-backups`, and each prunes its pool of every file its own snapshots do not name, so one shared pool would lose
/// the files of the other build's snapshots (ppm/100).
pub fn backup_vault_files_dir(backups_dir: &Path, db_file: &str) -> PathBuf {
    let stem = db_stem(Path::new(db_file));
    let profile = match stem.as_str() {
        "ppm-rs" | "ppm" => None,
        s => Some(s.strip_prefix("ppm-rs.").or_else(|| s.strip_prefix("ppm.")).unwrap_or(s)),
    };
    backups_dir.join(match profile {
        None => "vault-files.ppm-rs".to_owned(),
        Some(p) => format!("vault-files.ppm-rs.{p}"),
    })
}

/// The pool this build shared with PPM 0.27 before it had its own (`backup_vault_files_dir`): read for the files of
/// snapshots taken then, never written or pruned (0.27 prunes it).
fn legacy_backup_vault_files_dir(backups_dir: &Path, db_file: &str) -> PathBuf {
    let base = Path::new(db_file)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(db_file);
    vault_files_dir_for(&backups_dir.join(base))
}

/// Creates this build's pool when it does not exist yet, with hard links to the files its own snapshots name that the
/// shared pool of earlier versions still holds. Runs once: afterwards the pool exists.
fn ensure_pool(backups_dir: &Path, db_file: &str) -> io::Result<PathBuf> {
    let pool = backup_vault_files_dir(backups_dir, db_file);
    if pool.exists() {
        return Ok(pool);
    }
    platform_win::create_private_dir_all(&pool)?;
    let legacy = legacy_backup_vault_files_dir(backups_dir, db_file);
    if !legacy.is_dir() {
        return Ok(pool);
    }
    let stem = db_stem(Path::new(db_file));
    for entry in fs::read_dir(backups_dir)?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if parse_backup_name(&name).is_none_or(|p| p.db_stem != stem) {
            continue;
        }
        let ids = match snapshot_vault_file_ids(&entry.path(), false) {
            Ok(ids) => ids,
            Err(e) => {
                // The pool is made once: this snapshot's files stay only in the shared pool, which 0.27 may prune.
                log_warn!("backup", "vault files of {name} not linked into {}: {e}", pool.display());
                continue;
            }
        };
        for id in ids {
            let file = format!("{id}.bin");
            let (from, to) = (legacy.join(&file), pool.join(&file));
            if from.is_file() && !to.exists() {
                let _ = link_or_copy(&from, &to);
            }
        }
    }
    Ok(pool)
}

fn copy_sidecars(src_db: &Path, dst_db: &Path) -> io::Result<()> {
    for suffix in ["-wal", "-shm"] {
        let s = PathBuf::from(format!("{}{}", src_db.display(), suffix));
        if s.exists() {
            let d = PathBuf::from(format!("{}{}", dst_db.display(), suffix));
            fs::copy(&s, &d)?;
        }
    }
    Ok(())
}

/// Reads all valid `file_id`s from `vault_attachments` (empty when the table does not exist).
/// With `with_log`, copies the DB + WAL/SHM into a temp dir so live WAL is never checkpointed.
pub fn snapshot_vault_file_ids(
    db_file_path: &Path,
    with_log: bool,
) -> Result<Vec<String>, String> {
    let _tmp_guard;
    let conn = if with_log {
        let dir = tempfile::Builder::new()
            .prefix("ppm-vault-ids-")
            .tempdir()
            .map_err(|e| e.to_string())?;
        let copy = dir.path().join("db.sqlite");
        fs::copy(db_file_path, &copy).map_err(|e| e.to_string())?;
        copy_sidecars(db_file_path, &copy).map_err(|e| e.to_string())?;
        _tmp_guard = Some(dir);
        Connection::open(&copy).map_err(|e| e.to_string())?
    } else {
        _tmp_guard = None;
        let c = Connection::open_with_flags(db_file_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|e| e.to_string())?;
        let _ = c.execute_batch("PRAGMA query_only=ON;");
        c
    };
    let has_table: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='vault_attachments')",
            [],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    if !has_table {
        return Ok(Vec::new());
    }
    let mut stmt = conn
        .prepare("SELECT file_id FROM vault_attachments")
        .map_err(|e| e.to_string())?;
    let ids = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|e| e.to_string())?
        .filter_map(|r| r.ok())
        .filter(|id| is_valid_vault_file_id(id))
        .collect();
    Ok(ids)
}

fn link_or_copy(from: &Path, to: &Path) -> io::Result<()> {
    match fs::hard_link(from, to) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(_) => {
            fs::copy(from, to)?;
            Ok(())
        }
    }
}

pub fn archived_databases(db_path: &Path) -> Vec<PathBuf> {
    let Some(dir) = db_path.parent() else {
        return Vec::new();
    };
    let Some(base) = db_path.file_name().and_then(|n| n.to_str()) else {
        return Vec::new();
    };
    let prefix = format!("{base}.replaced-");
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with(&prefix) && !name.ends_with("-wal") && !name.ends_with("-shm") {
                Some(e.path())
            } else {
                None
            }
        })
        .collect()
}

pub fn collect_vault_files(
    naming_db_path: &Path,
    db_path: &Path,
    pool_dir: Option<&Path>,
    with_log: bool,
) -> Result<VaultFilesResult, String> {
    let ids = snapshot_vault_file_ids(naming_db_path, with_log)?;
    let mut result = VaultFilesResult::default();
    if ids.is_empty() {
        return Ok(result);
    }
    let live = vault_files_dir_for(db_path);
    let db_file = db_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("ppm-rs.db");
    let default_pool = match pool_dir {
        Some(_) => PathBuf::new(),
        None => ensure_pool(naming_db_path.parent().unwrap_or_else(|| Path::new(".")), db_file)
            .map_err(|e| e.to_string())?,
    };
    let pool = pool_dir.unwrap_or(&default_pool);
    if !pool.exists() {
        platform_win::create_private_dir_all(pool).map_err(|e| e.to_string())?;
    }
    for id in ids {
        let name = format!("{id}.bin");
        let target = pool.join(&name);
        if target.exists() {
            result.kept += 1;
            continue;
        }
        let primary = live.join(&name);
        let retired = live.join(vault_files::RETIRED_DIR_NAME).join(&name);
        let source = if primary.exists() {
            Some(primary)
        } else if retired.exists() {
            Some(retired)
        } else {
            None
        };
        let Some(src) = source else {
            result.missing.push(id);
            continue;
        };
        match link_or_copy(&src, &target) {
            Ok(()) => result.kept += 1,
            Err(_) => result.missing.push(id),
        }
    }
    Ok(result)
}

pub fn prune_vault_file_pool(
    backups_dir: &Path,
    db_file: &str,
    also_naming: &[PathBuf],
) -> usize {
    let Ok(pool) = ensure_pool(backups_dir, db_file) else {
        return 0;
    };
    let stem = db_stem(Path::new(db_file));
    let mut named: HashSet<String> = HashSet::new();
    let Ok(entries) = fs::read_dir(backups_dir) else {
        return 0;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(parsed) = parse_backup_name(&name) else {
            continue;
        };
        if parsed.db_stem != stem {
            continue;
        }
        match snapshot_vault_file_ids(&entry.path(), false) {
            Ok(ids) => named.extend(ids),
            Err(_) => return 0, // fail safe: keep everything when a snapshot is unreadable
        }
    }
    for path in also_naming {
        match snapshot_vault_file_ids(path, false) {
            Ok(ids) => named.extend(ids),
            Err(_) => return 0,
        }
    }
    let Ok(pool_entries) = fs::read_dir(&pool) else {
        return 0;
    };
    let mut removed = 0usize;
    for entry in pool_entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(id) = name.strip_suffix(".bin") else {
            continue;
        };
        if !is_valid_vault_file_id(id) || named.contains(id) {
            continue;
        }
        if fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

pub fn restore_vault_files(
    snapshot_path: &Path,
    db_path: &Path,
) -> Result<VaultFilesResult, String> {
    let ids = snapshot_vault_file_ids(db_path, false)?;
    let mut result = VaultFilesResult::default();
    if ids.is_empty() {
        return Ok(result);
    }
    let live = vault_files_dir_for(db_path);
    let db_file = db_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("ppm-rs.db");
    let backups = snapshot_path.parent().unwrap_or_else(|| Path::new("."));
    let pool = backup_vault_files_dir(backups, db_file);
    let legacy = legacy_backup_vault_files_dir(backups, db_file);
    if !live.exists() {
        platform_win::create_private_dir_all(&live).map_err(|e| e.to_string())?;
    }
    for id in ids {
        let name = format!("{id}.bin");
        let target = live.join(&name);
        if target.exists() {
            result.kept += 1;
            continue;
        }
        let in_pool = pool.join(&name);
        let in_legacy = legacy.join(&name);
        let in_retired = live.join(vault_files::RETIRED_DIR_NAME).join(&name);
        let source = if in_pool.exists() {
            Some(in_pool)
        } else if in_legacy.exists() {
            Some(in_legacy)
        } else if in_retired.exists() {
            Some(in_retired)
        } else {
            None
        };
        let Some(src) = source else {
            result.missing.push(id);
            continue;
        };
        // Copy (not hard-link) so the backup pool outlives changes to the live folder.
        match fs::copy(&src, &target) {
            Ok(_) => result.kept += 1,
            Err(_) => result.missing.push(id),
        }
    }
    Ok(result)
}

// ---------------------------------------------------------------------------
// Synchronous verified VACUUM INTO core (`db-backup-sync.ts`)
// ---------------------------------------------------------------------------

/// Runs a full `PRAGMA integrity_check` read-only on `path`.
pub fn verify_backup_file(path: &Path) -> Result<(), String> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|e| e.to_string())?;
    let _ = conn.execute_batch("PRAGMA query_only=ON;");
    let mut stmt = conn
        .prepare("PRAGMA integrity_check")
        .map_err(|e| e.to_string())?;
    let rows: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|e| e.to_string())?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|e| e.to_string())?;
    if rows.len() == 1 && rows[0] == "ok" {
        Ok(())
    } else if rows.is_empty() {
        Err("no result".into())
    } else {
        Err(rows.join("; "))
    }
}

/// Replace `to` with `from` in one OS replacement call, preserving `to` untouched on failure.
///
/// On Unix, POSIX `rename(2)` is atomic and never removes `to` on error.
/// On Windows, `MoveFileExW(..., MOVEFILE_REPLACE_EXISTING)` performs a single replacement call
/// without pre-deleting `to`, so a failing install leaves the existing database intact.
fn replace_file(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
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
        let src_w = to_wide(from);
        let dst_w = to_wide(to);
        let ok = unsafe { MoveFileExW(src_w.as_ptr(), dst_w.as_ptr(), MOVEFILE_REPLACE_EXISTING) };
        if ok != 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
    #[cfg(not(windows))]
    {
        fs::rename(from, to)
    }
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Write one verified `VACUUM INTO` snapshot, collect its vault files, and apply GFS retention.
pub fn backup_db_sync(reason: BackupReason, opts: BackupOptions<'_>) -> Result<BackupResult, String> {
    let db_path = opts.db_path;
    if !db_path.exists() {
        return Err(format!("No database to back up at {}", db_path.display()));
    }
    let home = db_path.parent().unwrap_or_else(|| Path::new("."));
    let owned_dir;
    let dir = match opts.backups_dir {
        Some(d) => d,
        None => {
            owned_dir = backups_dir(home);
            &owned_dir
        }
    };
    if !dir.exists() {
        platform_win::create_private_dir_all(dir).map_err(|e| e.to_string())?;
    }

    let db_file = db_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("ppm-rs.db");
    let now = opts.now.unwrap_or_else(Utc::now);
    let final_path = dir.join(backup_file_name(db_file, now, reason));
    let partial_path = PathBuf::from(format!("{}.partial", final_path.display()));
    let _ = fs::remove_file(&partial_path);

    let started_epoch_ms = now_epoch_ms();
    let started_inst = Instant::now();

    // Read-write open when no handle is provided: a read-only open cannot recover a hot WAL
    // when it is the sole connection. `VACUUM INTO` never modifies the source database.
    let owned_conn = match opts.source_db {
        Some(_) => None,
        None => {
            let c = Connection::open(db_path).map_err(|e| e.to_string())?;
            c.busy_timeout(Duration::from_secs(5))
                .map_err(|e| e.to_string())?;
            Some(c)
        }
    };
    let source = opts.source_db.unwrap_or_else(|| owned_conn.as_ref().unwrap());
    let escaped = partial_path.to_string_lossy().replace('\'', "''");
    if let Err(e) = source.execute_batch(&format!("VACUUM INTO '{escaped}'")) {
        let _ = fs::remove_file(&partial_path);
        return Err(e.to_string());
    }
    drop(owned_conn);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&partial_path, fs::Permissions::from_mode(0o600));
    }

    if let Err(detail) = verify_backup_file(&partial_path) {
        let _ = fs::remove_file(&partial_path);
        return Err(format!(
            "Snapshot failed integrity_check ({detail}) — discarded, no backup written"
        ));
    }

    replace_file(&partial_path, &final_path).map_err(|e| {
        let _ = fs::remove_file(&partial_path);
        e.to_string()
    })?;

    // Collect vault files best-effort after the verified DB snapshot is safely published.
    let vault_res = match collect_vault_files(&final_path, db_path, None, false) {
        Ok(r) => {
            if !r.missing.is_empty() {
                log_warn!("backup", "{} vault file(s) named by {} were not found to keep",
                    r.missing.len(),
                    final_path.file_name().and_then(|n| n.to_str()).unwrap_or("")
                );
            }
            Some(r)
        }
        Err(e) => {
            log_warn!("backup", "vault files for {} not kept: {e}", final_path.display());
            None
        }
    };
    let ms = started_inst.elapsed().as_millis() as u64;

    // Apply GFS retention for this database stem only.
    let mut pruned = Vec::new();
    if let Ok(entries) = fs::read_dir(dir) {
        let names: Vec<String> = entries
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        let stem = db_stem(db_path);
        for name in select_backups_to_delete(&names, &stem, opts.retention) {
            if fs::remove_file(dir.join(&name)).is_ok() {
                pruned.push(name);
            }
        }
    }

    let _ = prune_vault_file_pool(dir, db_file, &archived_databases(db_path));
    if vault_res.is_some() {
        let _ = vault_files::purge_retired(
            started_epoch_ms,
            &vault_files_dir_for(db_path),
            now_epoch_ms(),
        );
    }

    let bytes = fs::metadata(&final_path).map(|m| m.len()).unwrap_or(0);
    Ok(BackupResult {
        path: final_path,
        bytes,
        ms,
        pruned,
        vault_files: vault_res.map(|r| (r.kept, r.missing.len())),
    })
}

/// Best-effort synchronous snapshot before running schema migrations (TS `backupBeforeMigrations`).
/// Skips brand-new (`user_version == 0`) or already-current databases.
pub(crate) fn backup_before_migrations(
    source_db: &Connection,
    db_path: &Path,
    current_version: i64,
    target_version: i64,
) {
    if current_version <= 0 || current_version >= target_version {
        return;
    }
    let mut opts = BackupOptions::for_path(db_path);
    opts.source_db = Some(source_db);
    match backup_db_sync(BackupReason::Premigrate, opts) {
        Ok(res) => {
            let mb = res.bytes as f64 / 1_048_576.0;
            log_info!("db", "Pre-migration snapshot: {} ({mb:.1} MB)",
                res.path.display()
            );
        }
        Err(e) => {
            log_error!("db", "Pre-migration snapshot FAILED (continuing): {e}");
        }
    }
}

// ---------------------------------------------------------------------------
// Listing & staleness (`db-backup.service.ts`)
// ---------------------------------------------------------------------------

pub fn list_backups(backups_dir: &Path, target_stem: Option<&str>) -> Vec<BackupEntry> {
    let Ok(entries) = fs::read_dir(backups_dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(parsed) = parse_backup_name(&name) else {
            continue;
        };
        if target_stem.is_some_and(|s| parsed.db_stem != s) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        out.push(BackupEntry {
            name,
            path,
            bytes: meta.len(),
            date: parsed.date,
            reason: parsed.reason,
        });
    }
    out.sort_by(|a, b| b.date.cmp(&a.date).then_with(|| b.name.cmp(&a.name)));
    out
}

pub fn newest_backup_age_ms(
    backups_dir: &Path,
    target_stem: &str,
    now: DateTime<Utc>,
) -> Option<i64> {
    let newest = list_backups(backups_dir, Some(target_stem)).into_iter().next()?;
    Some((now - newest.date).num_milliseconds())
}

// ---------------------------------------------------------------------------
// Safe restore (`db-backup-restore.ts`)
// ---------------------------------------------------------------------------

fn sidecars(db_path: &Path) -> [PathBuf; 2] {
    [
        PathBuf::from(format!("{}-wal", db_path.display())),
        PathBuf::from(format!("{}-shm", db_path.display())),
    ]
}

fn keep_as_archive(db_path: &Path, archived_to: &Path) -> io::Result<()> {
    match fs::hard_link(db_path, archived_to) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(e),
        Err(_) => {
            if let Err(e) = fs::copy(db_path, archived_to) {
                let _ = fs::remove_file(archived_to);
                return Err(e);
            }
            Ok(())
        }
    }
}

/// PID of a live supervisor from `status.json`, or `None`.
pub fn live_supervisor_pid(home: &Path) -> Option<i64> {
    let status = supervisor_state::read_status(home);
    let pid = status
        .get("supervisorPid")
        .and_then(supervisor_state::parse_positive_pid)?;
    supervisor_state::pid_alive(pid).then_some(pid.as_raw_nonzero().get() as i64)
}

/// Name and PID of a live server's endpoint file for `db_path` (`server-endpoint.<db>.<pid>.json`
/// in the database's folder), or `None`. A server run straight from systemd (`__serve__`) has no
/// supervisor and no `status.json`; its endpoint file is the only thing that says it is using the
/// database. The PID is only a claim: a crash leaves the file behind and the PID may be reused.
pub fn live_server_endpoint(db_path: &Path) -> Option<(String, u32)> {
    let home = db_path.parent().unwrap_or_else(|| Path::new("."));
    let db_file = db_path.file_name()?.to_str()?;
    let entry = crate::ops::endpoint_file::read_server_endpoints(db_file, home)
        .into_iter()
        .find(|e| e.alive)?;
    let name = entry.file.file_name()?.to_string_lossy().into_owned();
    Some((name, entry.endpoint.pid))
}

/// Resolve a user-supplied backup argument: direct path, or bare filename inside `backups_dir`.
pub fn resolve_backup_arg(arg: &str, backups_dir: &Path) -> Result<PathBuf, String> {
    let direct = Path::new(arg);
    if direct.exists() {
        return Ok(fs::canonicalize(direct).unwrap_or_else(|_| direct.to_path_buf()));
    }
    let in_dir = backups_dir.join(arg);
    if in_dir.exists() {
        return Ok(fs::canonicalize(&in_dir).unwrap_or(in_dir));
    }
    Err(format!("Backup not found: {arg}"))
}

/// Advisory AI-chat mark (`PPM_AI_CHAT` set and not `"0"`), matching TS `ai-chat-env.ts`.
pub fn in_ai_chat() -> bool {
    std::env::var("PPM_AI_CHAT")
        .ok()
        .is_some_and(|v| !v.is_empty() && v != "0")
}

/// Restores a verified snapshot over `db_path` while preserving the replaced DB as an archive
/// and clearing stale WAL/SHM sidecars.
pub fn restore_db(
    backup_path: &Path,
    db_path: &Path,
    backups_root: Option<&Path>,
    force: bool,
    now: Option<DateTime<Utc>>,
) -> Result<RestoreResult, String> {
    restore_db_with(backup_path, db_path, backups_root, force, now, replace_file)
}

fn restore_db_with<F>(
    backup_path: &Path,
    db_path: &Path,
    backups_root: Option<&Path>,
    force: bool,
    now: Option<DateTime<Utc>>,
    replace: F,
) -> Result<RestoreResult, String>
where
    F: FnOnce(&Path, &Path) -> io::Result<()>,
{
    if !backup_path.exists() {
        return Err(format!("Backup not found: {}", backup_path.display()));
    }
    verify_backup_file(backup_path)
        .map_err(|d| format!("Refusing to restore: backup failed integrity_check ({d})"))?;

    let home = db_path.parent().unwrap_or_else(|| Path::new("."));
    if !force {
        if let Some(pid) = live_supervisor_pid(home) {
            return Err(format!(
                "PPM is running (supervisor PID {pid}). Run `ppm stop` first, or pass --force to restore anyway."
            ));
        }
        if let Some((file, pid)) = live_server_endpoint(db_path) {
            return Err(format!(
                "PPM looks to be running: {file} names PID {pid}. Stop that server first (the service that runs it, if it was not started with `ppm start`). If PID {pid} is not PPM, the file was left by a crash: delete it and try again. --force restores anyway."
            ));
        }
    }

    let stamp = format_backup_stamp(now.unwrap_or_else(Utc::now));
    let staging = PathBuf::from(format!("{}.restoring-{stamp}", db_path.display()));
    let clear_staging = || {
        let _ = fs::remove_file(&staging);
        for s in sidecars(&staging) {
            let _ = fs::remove_file(s);
        }
    };

    if let Err(e) = fs::copy(backup_path, &staging) {
        clear_staging();
        return Err(format!(
            "copying {} to {} failed: {e}; current database untouched",
            backup_path.display(),
            staging.display()
        ));
    }
    if let Err(d) = verify_backup_file(&staging) {
        clear_staging();
        return Err(format!(
            "Staged file failed integrity_check ({d}). Current database at {} was not touched.",
            db_path.display()
        ));
    }

    let owned_dir;
    let bdir = match backups_root {
        Some(d) => d,
        None => {
            owned_dir = backups_dir(home);
            &owned_dir
        }
    };
    let db_file = db_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("ppm-rs.db");

    if db_path.exists() {
        let pool = backup_vault_files_dir(bdir, db_file);
        if let Err(e) = collect_vault_files(db_path, db_path, Some(&pool), true) {
            log_warn!("backup", "vault files of replaced database not kept: {e}");
        }
    }

    let mut archived_to = None;
    if db_path.exists() {
        let arch = PathBuf::from(format!("{}.replaced-{stamp}", db_path.display()));
        if let Err(e) = keep_as_archive(db_path, &arch) {
            clear_staging();
            return Err(format!(
                "Could not keep current database as {} ({e}). Nothing was changed.",
                arch.display()
            ));
        }
        for (src_side, dst_side) in sidecars(db_path).into_iter().zip(sidecars(&arch)) {
            if src_side.exists() && fs::rename(&src_side, &dst_side).is_err() {
                let _ = fs::remove_file(&src_side);
            }
        }
        archived_to = Some(arch);
    }
    for s in sidecars(db_path) {
        let _ = fs::remove_file(s);
    }

    if let Err(e) = replace(&staging, db_path) {
        if let Some(ref arch) = archived_to {
            let mut stranded = false;
            for (src_side, dst_side) in sidecars(arch).into_iter().zip(sidecars(db_path)) {
                if src_side.exists() && fs::rename(&src_side, &dst_side).is_err() {
                    stranded = true;
                }
            }
            // Only remove the archive link when the live DB is confirmed still in place and all sidecars returned.
            if !stranded && db_path.exists() {
                let _ = fs::remove_file(arch);
            }
        }
        clear_staging();
        return Err(format!(
            "Installing restored database at {} failed ({e}). Current database was not changed.",
            db_path.display()
        ));
    }
    clear_staging();

    let bytes = fs::metadata(db_path).map(|m| m.len()).unwrap_or(0);
    let vault_files = match restore_vault_files(backup_path, db_path) {
        Ok(r) => Some((r.kept, r.missing.len())),
        Err(e) => {
            log_warn!("backup", "vault files not restored: {e}");
            None
        }
    };
    Ok(RestoreResult {
        restored_from: backup_path.to_path_buf(),
        db_path: db_path.to_path_buf(),
        archived_to,
        bytes,
        vault_files,
    })
}

// ---------------------------------------------------------------------------
// CLI subcommands (`ppm backup` / `ppm restore`, TS `backup-cmd.ts`)
// ---------------------------------------------------------------------------

/// What `ppm restore` was given, already parsed: the action never re-reads argv, so an operand
/// that looks like a flag (`restore -- --list`) stays a file name.
#[derive(Debug, Default, Clone)]
pub(crate) struct RestoreCliArgs {
    pub list: bool,
    pub force: bool,
    pub json: bool,
    pub backup: Option<String>,
}

pub(crate) fn run_backup_cli(as_json: bool, db_path: &Path) -> Result<BackupResult, String> {
    let result = backup_db_sync(BackupReason::Manual, BackupOptions::for_path(db_path))?;
    if as_json {
        let mut obj = json!({
            "path": result.path.to_string_lossy(),
            "bytes": result.bytes,
            "ms": result.ms,
            "pruned": result.pruned,
        });
        if let Some((kept, missing)) = result.vault_files {
            obj["vaultFiles"] = json!({ "kept": kept, "missing": missing });
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&obj).unwrap_or_else(|_| obj.to_string())
        );
        return Ok(result);
    }
    let mb = result.bytes as f64 / 1_048_576.0;
    println!("Snapshot written {}", result.path.display());
    println!("  {mb:.1} MB in {}ms, integrity verified", result.ms);
    if !result.pruned.is_empty() {
        println!(
            "  pruned {} older snapshot(s) per retention policy",
            result.pruned.len()
        );
    }
    Ok(result)
}

pub(crate) fn run_restore_cli(
    args: &RestoreCliArgs,
    db_path: &Path,
) -> Result<Option<RestoreResult>, String> {
    run_restore_cli_with(args, db_path, in_ai_chat())
}

fn run_restore_cli_with(
    args: &RestoreCliArgs,
    db_path: &Path,
    ai_chat: bool,
) -> Result<Option<RestoreResult>, String> {
    let list_only = args.list;
    let force = args.force;
    let as_json = args.json;
    let backup_arg = args.backup.as_deref();

    if !list_only && ai_chat {
        return Err(
            "Restore refused: ppm restore replaces PPM's whole database, so it is refused here from an AI chat. Give the user the command to run at their own terminal (`ppm restore --list` shows the snapshots)."
                .into(),
        );
    }

    let home = db_path.parent().unwrap_or_else(|| Path::new("."));
    let bdir = backups_dir(home);
    let stem = db_stem(db_path);
    let entries = list_backups(&bdir, Some(&stem));

    if list_only {
        if as_json {
            let arr: Vec<_> = entries
                .iter()
                .map(|e| {
                    json!({
                        "name": e.name,
                        "path": e.path.to_string_lossy(),
                        "bytes": e.bytes,
                        "date": e.date.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                        "reason": e.reason.as_str(),
                    })
                })
                .collect();
            println!(
                "{}",
                serde_json::to_string_pretty(&arr).unwrap_or_else(|_| "[]".into())
            );
            return Ok(None);
        }
        if entries.is_empty() {
            println!("No snapshots in {}", bdir.display());
            return Ok(None);
        }
        println!("Snapshots in {}", bdir.display());
        for e in entries {
            let mb = e.bytes as f64 / 1_048_576.0;
            println!("  {}  {mb:.1} MB  {}", e.name, e.reason.as_str());
        }
        return Ok(None);
    }

    let target = match backup_arg {
        Some(arg) => resolve_backup_arg(arg, &bdir)?,
        None => entries
            .first()
            .map(|e| e.path.clone())
            .ok_or_else(|| format!("No snapshot to restore — nothing in {}", bdir.display()))?,
    };

    let result = restore_db(&target, db_path, Some(&bdir), force, None)?;
    if as_json {
        let mut obj = json!({
            "restoredFrom": result.restored_from.to_string_lossy(),
            "dbPath": result.db_path.to_string_lossy(),
            "archivedTo": result.archived_to.as_ref().map(|p| p.to_string_lossy().into_owned()),
            "bytes": result.bytes,
        });
        if let Some((restored, missing)) = result.vault_files {
            obj["vaultFiles"] = json!({ "restored": restored, "missing": missing });
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&obj).unwrap_or_else(|_| obj.to_string())
        );
        return Ok(Some(result));
    }
    let mb = result.bytes as f64 / 1_048_576.0;
    println!("Restored {} ({mb:.1} MB)", result.db_path.display());
    println!("  from {}", result.restored_from.display());
    if let Some(ref arch) = result.archived_to {
        println!("  previous database kept at {}", arch.display());
    }
    Ok(Some(result))
}

// ---------------------------------------------------------------------------
// Periodic server scheduler (`start` + `hourly`, TS `supervisor.ts:1540`)
// ---------------------------------------------------------------------------

async fn run_backup_tick(db_path: PathBuf, reason: BackupReason) {
    let home = db_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let stem = db_stem(&db_path);
    let bdir = backups_dir(&home);
    let tick_dir = bdir.clone();
    let res = tokio::task::spawn_blocking(move || {
        let mut opts = BackupOptions::for_path(&db_path);
        opts.backups_dir = Some(&tick_dir);
        backup_db_sync(reason, opts)
    })
    .await;
    match res {
        Ok(Ok(r)) => {
            let mb = r.bytes as f64 / 1_048_576.0;
            let pruned = if r.pruned.is_empty() {
                String::new()
            } else {
                format!(", pruned {}", r.pruned.len())
            };
            log_info!("backup", "DB snapshot ({}): {} {mb:.1}MB in {}ms{pruned}",
                reason.as_str(),
                r.path.display(),
                r.ms
            );
        }
        Ok(Err(e)) => log_error!("backup", "DB snapshot ({}) failed: {e}", reason.as_str()),
        Err(e) => log_error!("backup", "DB snapshot ({}) panicked: {e}", reason.as_str()),
    }

    let age = tokio::task::spawn_blocking(move || newest_backup_age_ms(&bdir, &stem, Utc::now()))
        .await
        .ok()
        .flatten();
    match age {
        None => log_warn!("backup", "WARN: no backups exist yet — the database is currently unrecoverable"
        ),
        Some(ms) if ms > DB_BACKUP_STALE_WARN_MS => log_warn!("backup", "WARN: newest backup is {}h old — recovery point is degraded",
            (ms as f64 / 3_600_000.0).round() as i64
        ),
        Some(_) => {}
    }
}

fn env_ms(var: &str, default: u64) -> Duration {
    std::env::var(var)
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .map(Duration::from_millis)
        .unwrap_or_else(|| Duration::from_millis(default))
}

async fn schedule_with(db_path: PathBuf, start_delay: Duration, interval: Duration) {
    tokio::time::sleep(start_delay).await;
    run_backup_tick(db_path.clone(), BackupReason::Start).await;
    loop {
        tokio::time::sleep(interval).await;
        run_backup_tick(db_path.clone(), BackupReason::Hourly).await;
    }
}

pub(crate) async fn schedule(db_path: PathBuf) {
    let start_delay = env_ms("PPM_DB_BACKUP_START_DELAY_MS", DB_BACKUP_START_DELAY_MS);
    let interval = env_ms("PPM_DB_BACKUP_INTERVAL_MS", DB_BACKUP_INTERVAL_MS)
        .max(Duration::from_millis(50));
    schedule_with(db_path, start_delay, interval).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn backups_dir_is_sibling_for_prod_and_inside_for_isolated() {
        let tmp = tempfile::tempdir().unwrap();
        let fake_home = tmp.path();
        let prod_rs = fake_home.join(".ppm-rs");
        let prod_ts = fake_home.join(".ppm");
        let iso = fake_home.join("scratch-test-home");
        fs::create_dir_all(&prod_rs).unwrap();
        fs::create_dir_all(&prod_ts).unwrap();
        fs::create_dir_all(&iso).unwrap();

        assert_eq!(
            backups_dir_with_user_home(&prod_rs, Some(fake_home)),
            fake_home.join(".ppm-backups")
        );
        assert_eq!(
            backups_dir_with_user_home(&prod_ts, Some(fake_home)),
            fake_home.join(".ppm-backups")
        );
        assert_eq!(
            backups_dir_with_user_home(&iso, Some(fake_home)),
            iso.join("backups")
        );
    }

    #[test]
    fn parse_and_format_backup_names_and_reject_partial() {
        let dt = Utc.with_ymd_and_hms(2026, 9, 6, 15, 46, 0).unwrap();
        let name = backup_file_name("ppm-rs.db", dt, BackupReason::Hourly);
        assert_eq!(name, "ppm-rs-20260906T154600Z-hourly.db");
        let parsed = parse_backup_name(&name).unwrap();
        assert_eq!(parsed.db_stem, "ppm-rs");
        assert_eq!(parsed.date, dt);
        assert_eq!(parsed.reason, BackupReason::Hourly);

        assert!(parse_backup_name(&format!("{name}.partial")).is_none());
        assert!(parse_backup_name("ppm-rs-20260906T154600Z-bogus.db").is_none());
        assert!(parse_backup_name("random.db").is_none());

        let dev = parse_backup_name("ppm.dev-20260906T154600Z-premigrate.db").unwrap();
        assert_eq!(dev.db_stem, "ppm.dev");
        assert_eq!(dev.reason, BackupReason::Premigrate);
    }

    #[test]
    fn gfs_retention_unions_recent_daily_weekly_and_ignores_other_stems() {
        let mut names = Vec::new();
        // 2 snapshots per day across 25 days = 50 snapshots for ppm-rs
        let base = Utc.with_ymd_and_hms(2026, 10, 1, 10, 0, 0).unwrap();
        for day in 0..25 {
            for hour in [10, 18] {
                let dt = base + chrono::Duration::days(day) + chrono::Duration::hours(hour - 10);
                names.push(backup_file_name("ppm-rs.db", dt, BackupReason::Hourly));
            }
        }
        // Foreign stem & unparseable file must never be proposed for deletion
        names.push("ppm.dev-20261001T100000Z-hourly.db".into());
        names.push("ppm-rs-20261001T100000Z-hourly.db.partial".into());
        names.push("notes.txt".into());

        let keep = select_backups_to_keep(&names, "ppm-rs", DEFAULT_RETENTION);
        let del = select_backups_to_delete(&names, "ppm-rs", DEFAULT_RETENTION);

        assert!(!del.iter().any(|n| n.starts_with("ppm.dev-")));
        assert!(!del.iter().any(|n| n.ends_with(".partial")));
        assert!(!del.iter().any(|n| n == "notes.txt"));
        assert_eq!(keep.len() + del.len(), 50);

        // 6 newest must all be kept (last 3 days × 2 snapshots)
        for day in 22..25 {
            for hour in [10, 18] {
                let dt = base + chrono::Duration::days(day) + chrono::Duration::hours(hour - 10);
                let n = backup_file_name("ppm-rs.db", dt, BackupReason::Hourly);
                assert!(keep.contains(&n), "missing recent {n}");
            }
        }
        // Days 18..21 newest (18:00) kept by daily=7; 10:00 on day 18 pruned
        let day18_18 = backup_file_name("ppm-rs.db", base + chrono::Duration::days(18) + chrono::Duration::hours(8), BackupReason::Hourly);
        let day18_10 = backup_file_name("ppm-rs.db", base + chrono::Duration::days(18), BackupReason::Hourly);
        assert!(keep.contains(&day18_18));
        assert!(del.contains(&day18_10));

        // Weekly=4 keeps newest of 4 distinct ISO weeks (25 days spans 4 weeks)
        let distinct_weeks: HashSet<String> = keep
            .iter()
            .map(|n| week_key(parse_backup_name(n).unwrap().date))
            .collect();
        assert_eq!(distinct_weeks.len(), 4);
    }

    /// PPM 0.27 keeps its snapshots in the same `~/.ppm-backups` and prunes `vault-files/` by its own snapshots, so
    /// this build's pool is `vault-files.ppm-rs/`: created once with what its earlier snapshots left in the shared pool,
    /// pruned by its own snapshots only, and the shared pool is never written.
    #[test]
    fn the_vault_pool_is_this_builds_own_beside_ppm_0_27s_snapshots() {
        let t = tempfile::tempdir().unwrap();
        let bdir = t.path();
        let snapshot = |name: &str, ids: &[&str]| {
            let c = Connection::open(bdir.join(name)).unwrap();
            c.execute_batch("CREATE TABLE vault_attachments(file_id TEXT)").unwrap();
            for id in ids {
                c.execute("INSERT INTO vault_attachments(file_id) VALUES(?1)", [id]).unwrap();
            }
        };
        let (ts_id, old_id, gone_id) =
            ("a".repeat(32), "b".repeat(32), "c".repeat(32));
        snapshot("ppm-20261101T100000Z-start.db", &[&ts_id]);
        snapshot("ppm-rs-20261101T110000Z-hourly.db", &[&old_id]);
        let legacy = bdir.join("vault-files");
        fs::create_dir_all(&legacy).unwrap();
        for id in [&ts_id, &old_id, &gone_id] {
            fs::write(legacy.join(format!("{id}.bin")), id.as_bytes()).unwrap();
        }
        let before: Vec<_> = {
            let mut v: Vec<_> = fs::read_dir(&legacy).unwrap().map(|e| e.unwrap().file_name()).collect();
            v.sort();
            v
        };

        assert_eq!(prune_vault_file_pool(bdir, "ppm-rs.db", &[]), 0);
        let pool = bdir.join("vault-files.ppm-rs");
        assert!(pool.join(format!("{old_id}.bin")).is_file(), "its own earlier snapshot's file is adopted");
        assert!(!pool.join(format!("{ts_id}.bin")).exists(), "0.27's are not");
        assert!(!pool.join(format!("{gone_id}.bin")).exists());
        let after: Vec<_> = {
            let mut v: Vec<_> = fs::read_dir(&legacy).unwrap().map(|e| e.unwrap().file_name()).collect();
            v.sort();
            v
        };
        assert_eq!(after, before, "0.27's pool is not touched");

        // Pruned by this build's snapshots only: once its snapshot goes, so does the file, in its own pool alone.
        fs::remove_file(bdir.join("ppm-rs-20261101T110000Z-hourly.db")).unwrap();
        assert_eq!(prune_vault_file_pool(bdir, "ppm-rs.db", &[]), 1);
        assert!(legacy.join(format!("{old_id}.bin")).is_file());

        for (db, name) in [
            ("ppm-rs.db", "vault-files.ppm-rs"),
            ("ppm.db", "vault-files.ppm-rs"),
            ("ppm-rs.dev.db", "vault-files.ppm-rs.dev"),
            ("ppm.dev.db", "vault-files.ppm-rs.dev"),
        ] {
            assert_eq!(backup_vault_files_dir(bdir, db), bdir.join(name), "{db}");
        }
    }

    #[test]
    fn vacuum_into_backup_verifies_collects_vault_files_prunes_and_restores() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("iso-home");
        fs::create_dir_all(&home).unwrap();
        let db = crate::storage::open(&home).unwrap();
        db.execute(
            "INSERT INTO settings(key,value) VALUES('theme','\"dark\"')",
            [],
        )
        .unwrap();
        let fid = "0123456789abcdef0123456789abcdef";
        db.execute(
            "INSERT INTO vault_items(id,tier,name,kind,value_plain,created_at,updated_at) VALUES('v1','public','k','other','val',1,1)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO vault_attachments(id,item_id,tier,label,mime,size,file_id,meta_nonce,meta_ciphertext,created_at,updated_at) VALUES('a1','v1','secure','a.png','image/png',4,?1,X'01',X'02',1,1)",
            [fid],
        )
        .unwrap();
        let vdir = vault_files_dir_for(&home.join("ppm-rs.db"));
        fs::create_dir_all(&vdir).unwrap();
        fs::write(vdir.join(format!("{fid}.bin")), b"cipher-bytes").unwrap();
        drop(db);

        let db_path = home.join("ppm-rs.db");
        let bdir = backups_dir(&home);
        assert_eq!(bdir, home.join("backups"));

        let t1 = Utc.with_ymd_and_hms(2026, 11, 1, 10, 0, 0).unwrap();
        let mut opts = BackupOptions::for_path(&db_path);
        opts.now = Some(t1);
        let res = backup_db_sync(BackupReason::Start, opts).unwrap();
        assert!(res.path.exists());
        assert!(res.bytes > 0);
        assert!(verify_backup_file(&res.path).is_ok());
        assert_eq!(res.vault_files, Some((1, 0)));
        assert!(bdir.join("vault-files.ppm-rs").join(format!("{fid}.bin")).exists());
        assert!(!bdir.join("vault-files").exists(), "never the pool PPM 0.27 prunes");

        // Mutate live DB and remove live vault file, then restore from snapshot
        {
            let live = crate::storage::open(&home).unwrap();
            live.execute(
                "UPDATE settings SET value='\"light\"' WHERE key='theme'",
                [],
            )
            .unwrap();
        }
        fs::remove_file(vdir.join(format!("{fid}.bin"))).unwrap();

        let restored = restore_db(
            &res.path,
            &db_path,
            Some(&bdir),
            false,
            Some(t1 + chrono::Duration::minutes(5)),
        )
        .unwrap();
        assert!(restored.archived_to.as_ref().unwrap().exists());
        assert_eq!(restored.vault_files, Some((1, 0)));
        assert_eq!(fs::read(vdir.join(format!("{fid}.bin"))).unwrap(), b"cipher-bytes");

        let reopened = crate::storage::open(&home).unwrap();
        let theme: String = reopened
            .query_row("SELECT value FROM settings WHERE key='theme'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(theme, "\"dark\"");
    }

    #[test]
    fn premigrate_snapshot_runs_only_when_upgrading_existing_schema() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("iso-premig");
        fs::create_dir_all(&home).unwrap();
        let db = crate::storage::open(&home).unwrap();
        let db_path = home.join("ppm-rs.db");
        let bdir = backups_dir(&home);

        // Brand-new (0) or already-current (>= target) -> no snapshot
        backup_before_migrations(&db, &db_path, 0, 2);
        backup_before_migrations(&db, &db_path, 2, 2);
        assert!(list_backups(&bdir, Some("ppm-rs")).is_empty());

        // Upgrading 1 -> 2 -> creates verified premigrate snapshot
        backup_before_migrations(&db, &db_path, 1, 2);
        let list = list_backups(&bdir, Some("ppm-rs"));
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].reason, BackupReason::Premigrate);
        assert!(verify_backup_file(&list[0].path).is_ok());
    }

    #[test]
    fn verify_backup_file_rejects_corrupt_file() {
        let dir = tempfile::tempdir().unwrap();
        let bad = dir.path().join("corrupt.db");
        fs::write(&bad, b"not a valid sqlite database").unwrap();
        assert!(verify_backup_file(&bad).is_err());
    }

    #[test]
    fn restore_refuses_when_live_supervisor_is_running_unless_forced() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("iso-live-sup");
        fs::create_dir_all(&home).unwrap();
        let db = crate::storage::open(&home).unwrap();
        drop(db);
        let db_path = home.join("ppm-rs.db");
        let bdir = backups_dir(&home);
        let snap = backup_db_sync(BackupReason::Manual, BackupOptions::for_path(&db_path)).unwrap();

        // Point status.json at our own alive PID.
        let pid = std::process::id();
        fs::write(
            home.join("status.json"),
            json!({ "supervisorPid": pid }).to_string(),
        )
        .unwrap();
        assert_eq!(live_supervisor_pid(&home), Some(pid as i64));

        let err = restore_db(&snap.path, &db_path, Some(&bdir), false, None).unwrap_err();
        assert!(err.contains("PPM is running"), "unexpected err: {err}");

        let ok = restore_db(&snap.path, &db_path, Some(&bdir), true, None).unwrap();
        assert!(ok.bytes > 0);
        assert_eq!(
            resolve_backup_arg(
                snap.path.file_name().unwrap().to_str().unwrap(),
                &bdir
            )
            .unwrap(),
            fs::canonicalize(&snap.path).unwrap()
        );
    }

    fn publish_test_endpoint(home: &Path, pid: u32, db_file: &str) -> crate::ops::endpoint_file::EndpointGuard {
        crate::ops::endpoint_file::publish_server_endpoint_for_pid(
            home,
            pid,
            &crate::ops::endpoint_file::PublishEndpointInfo {
                port: 8303,
                host: "127.0.0.1",
                db_file,
                version: "0.0.0-test",
                instance_id: "inst-p208",
                hello_port: None,
            },
        )
        .unwrap()
    }

    // ppm/208: a server started as `ppm-server __serve__` straight from systemd has no supervisor and no
    // status.json; its endpoint file is the only trace that it holds the database.
    #[test]
    fn restore_refuses_when_a_server_without_supervisor_holds_the_db_unless_forced() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("iso-live-serve");
        fs::create_dir_all(&home).unwrap();
        let db = crate::storage::open(&home).unwrap();
        drop(db);
        let db_path = home.join("ppm-rs.db");
        let bdir = backups_dir(&home);
        let snap = backup_db_sync(BackupReason::Manual, BackupOptions::for_path(&db_path)).unwrap();
        assert!(!home.join("status.json").exists());
        let before = fs::read(&db_path).unwrap();

        let _guard = publish_test_endpoint(&home, std::process::id(), "ppm-rs.db");

        let err = restore_db(&snap.path, &db_path, Some(&bdir), false, None).unwrap_err();
        let pid = std::process::id();
        let file = format!("server-endpoint.ppm-rs.db.{pid}.json");
        assert!(err.contains("PPM looks to be running"), "unexpected err: {err}");
        assert!(err.contains(&file), "names the endpoint file {file}: {err}");
        assert!(err.contains(&format!("PID {pid}")), "names the server pid: {err}");
        assert_eq!(fs::read(&db_path).unwrap(), before, "refused restore must leave the DB untouched");

        let ok = restore_db(&snap.path, &db_path, Some(&bdir), true, None).unwrap();
        assert!(ok.bytes > 0, "--force keeps its old meaning");
    }

    #[test]
    fn restore_ignores_dead_servers_and_servers_holding_another_db() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("iso-other-serve");
        fs::create_dir_all(&home).unwrap();
        let db = crate::storage::open(&home).unwrap();
        drop(db);
        let db_path = home.join("ppm-rs.db");
        let bdir = backups_dir(&home);
        let snap = backup_db_sync(BackupReason::Manual, BackupOptions::for_path(&db_path)).unwrap();

        // Another database's server (this pid is alive) and a dead server of this database.
        let _other = publish_test_endpoint(&home, std::process::id(), "ppm-rs.dev.db");
        let dead = 999_999u32;
        assert!(!crate::supervisor::is_pid_running(dead));
        let _dead = publish_test_endpoint(&home, dead, "ppm-rs.db");

        assert!(restore_db(&snap.path, &db_path, Some(&bdir), false, None).is_ok());
    }

    #[tokio::test]
    async fn scheduler_writes_verified_start_and_hourly_snapshots_with_no_partials() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("iso-sched");
        fs::create_dir_all(&home).unwrap();
        let db = crate::storage::open(&home).unwrap();
        drop(db);

        let handle = tokio::spawn(schedule_with(
            home.join("ppm-rs.db"),
            Duration::from_millis(20),
            Duration::from_millis(1050),
        ));
        // Wait for start snapshot + at least 1 hourly snapshot (timestamps have 1s granularity).
        let bdir = backups_dir(&home);
        let mut saw_both = false;
        for _ in 0..40 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let entries = list_backups(&bdir, Some("ppm-rs"));
            let has_start = entries.iter().any(|e| e.reason == BackupReason::Start);
            let has_hourly = entries.iter().any(|e| e.reason == BackupReason::Hourly);
            if has_start && has_hourly {
                saw_both = true;
                break;
            }
        }
        handle.abort();
        assert!(saw_both, "expected both start and hourly snapshots");

        let entries = list_backups(&bdir, Some("ppm-rs"));
        assert!(entries.len() >= 2);
        for e in &entries {
            assert!(verify_backup_file(&e.path).is_ok());
        }
        let partials: Vec<_> = fs::read_dir(&bdir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".partial"))
            .collect();
        assert!(partials.is_empty(), "leftover .partial files: {partials:?}");
    }

    fn read_sentinel(db_path: &Path) -> String {
        let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        conn.query_row("SELECT value FROM settings WHERE key='sentinel'", [], |r| {
            r.get(0)
        })
        .unwrap()
    }

    #[test]
    fn restore_install_failure_preserves_original_db_rows_and_archive_guard() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("iso-fail-install");
        fs::create_dir_all(&home).unwrap();
        let db_path = home.join("ppm-rs.db");
        {
            let db = crate::storage::open_at(&db_path, None).unwrap();
            db.execute(
                "INSERT INTO settings(key,value) VALUES('sentinel','\"old-backup\"')",
                [],
            )
            .unwrap();
        }
        let bdir = backups_dir(&home);
        let snap =
            backup_db_sync(BackupReason::Manual, BackupOptions::for_path(&db_path)).unwrap();
        {
            let db = crate::storage::open_at(&db_path, None).unwrap();
            db.execute(
                "UPDATE settings SET value='\"live-intact\"' WHERE key='sentinel'",
                [],
            )
            .unwrap();
        }

        // Case 1: Single replacement call fails without removing destination (Windows MoveFileExW / POSIX rename).
        let err = restore_db_with(&snap.path, &db_path, Some(&bdir), false, None, |_, _| {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "injected install failure",
            ))
        })
        .unwrap_err();
        assert!(
            err.contains("Current database was not changed"),
            "unexpected err: {err}"
        );
        assert_eq!(read_sentinel(&db_path), "\"live-intact\"");
        let stray: Vec<_> = fs::read_dir(&home)
            .unwrap()
            .flatten()
            .filter(|e| {
                let n = e.file_name().to_string_lossy().into_owned();
                n.contains(".restoring-") || n.contains(".replaced-")
            })
            .collect();
        assert!(stray.is_empty(), "unexpected stray files: {stray:?}");

        // Case 2: Real replace_file with missing source preserves destination untouched.
        let missing_src = home.join("does-not-exist.partial");
        assert!(replace_file(&missing_src, &db_path).is_err());
        assert_eq!(read_sentinel(&db_path), "\"live-intact\"");

        // Case 3: Belt-and-suspenders — if a failing hook somehow removed db_path, rollback keeps the archive.
        let t2 = Utc.with_ymd_and_hms(2026, 12, 3, 10, 0, 0).unwrap();
        let err2 =
            restore_db_with(&snap.path, &db_path, Some(&bdir), false, Some(t2), |_, to| {
                let _ = fs::remove_file(to);
                Err(io::Error::other("simulated broken fs"))
            })
            .unwrap_err();
        assert!(err2.contains("Installing restored database"));
        let arch = PathBuf::from(format!(
            "{}.replaced-{}",
            db_path.display(),
            format_backup_stamp(t2)
        ));
        assert!(arch.exists(), "archive must be preserved when db_path is missing");
        assert_eq!(read_sentinel(&arch), "\"live-intact\"");
    }

    #[tokio::test]
    async fn profile_isolation_for_backup_list_restore_and_scheduled_ticks() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("iso-profiles");
        fs::create_dir_all(&home).unwrap();
        let default_db = crate::storage::db_path_for(&home, None).unwrap();
        let dev_db = crate::storage::db_path_for(&home, Some("dev")).unwrap();
        assert_eq!(default_db, home.join("ppm-rs.db"));
        assert_eq!(dev_db, home.join("ppm.dev.db"));

        // Seed contrasting sentinel rows in default vs dev databases inside the same home.
        {
            let db = crate::storage::open_at(&default_db, None).unwrap();
            db.execute(
                "INSERT INTO settings(key,value) VALUES('sentinel','\"default-sentinel\"')",
                [],
            )
            .unwrap();
        }
        {
            let db = crate::storage::open_at(&dev_db, None).unwrap();
            db.execute(
                "INSERT INTO settings(key,value) VALUES('sentinel','\"dev-sentinel\"')",
                [],
            )
            .unwrap();
        }

        // Manual CLI backup for each profile writes to its own stem with its own sentinel.
        let def_res = run_backup_cli(false, &default_db).unwrap();
        let dev_res = run_backup_cli(false, &dev_db).unwrap();
        assert!(def_res
            .path
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("ppm-rs-"));
        assert!(dev_res
            .path
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("ppm.dev-"));
        assert_eq!(read_sentinel(&def_res.path), "\"default-sentinel\"");
        assert_eq!(read_sentinel(&dev_res.path), "\"dev-sentinel\"");

        // Listing by stem keeps default and dev snapshots strictly separated.
        let bdir = backups_dir(&home);
        let def_list = list_backups(&bdir, Some(&db_stem(&default_db)));
        let dev_list = list_backups(&bdir, Some(&db_stem(&dev_db)));
        assert_eq!(def_list.len(), 1);
        assert_eq!(dev_list.len(), 1);
        assert_eq!(def_list[0].path, def_res.path);
        assert_eq!(dev_list[0].path, dev_res.path);

        // Mutate both live DBs, then restore ONLY dev via run_restore_cli_with.
        {
            let db = crate::storage::open_at(&default_db, None).unwrap();
            db.execute(
                "UPDATE settings SET value='\"default-mutated\"' WHERE key='sentinel'",
                [],
            )
            .unwrap();
        }
        {
            let db = crate::storage::open_at(&dev_db, None).unwrap();
            db.execute(
                "UPDATE settings SET value='\"dev-mutated\"' WHERE key='sentinel'",
                [],
            )
            .unwrap();
        }
        assert!(run_restore_cli_with(&RestoreCliArgs { list: true, ..Default::default() }, &dev_db, true).is_ok());
        assert!(run_restore_cli_with(&RestoreCliArgs::default(), &dev_db, true).is_err());
        let restored = run_restore_cli_with(&RestoreCliArgs::default(), &dev_db, false)
            .unwrap()
            .unwrap();
        assert_eq!(restored.db_path, dev_db);
        assert_eq!(read_sentinel(&dev_db), "\"dev-sentinel\"");
        // Default DB must be completely untouched by a dev restore.
        assert_eq!(read_sentinel(&default_db), "\"default-mutated\"");

        // Scheduled ticks for dev_db back up ONLY ppm.dev.db (dev-sentinel), never ppm-rs.db.
        let handle = tokio::spawn(schedule_with(
            dev_db.clone(),
            Duration::from_millis(20),
            Duration::from_millis(1050),
        ));
        let mut saw_dev_ticks = false;
        for _ in 0..40 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let entries = list_backups(&bdir, Some("ppm.dev"));
            let has_start = entries.iter().any(|e| e.reason == BackupReason::Start);
            let has_hourly = entries.iter().any(|e| e.reason == BackupReason::Hourly);
            if has_start && has_hourly {
                saw_dev_ticks = true;
                break;
            }
        }
        handle.abort();
        assert!(saw_dev_ticks, "expected scheduled start + hourly snapshots for dev DB");

        // Default stem still has only its original 1 manual snapshot; dev ticks hold dev-sentinel.
        assert_eq!(list_backups(&bdir, Some("ppm-rs")).len(), 1);
        for e in list_backups(&bdir, Some("ppm.dev")) {
            assert_eq!(read_sentinel(&e.path), "\"dev-sentinel\"");
        }
    }

    #[test]
    fn global_cli_profile_dispatch_and_default_profile_semantics() {
        use crate::cli::profile_argv::{extract_profile_argv, resolve_command_profile};

        let argv: Vec<String> = ["ppm-server", "--profile", "dev", "backup", "--json"]
            .into_iter()
            .map(String::from)
            .collect();
        let parsed = extract_profile_argv(&argv).unwrap();
        assert_eq!(parsed.argv, vec!["ppm-server", "backup", "--json"]);
        assert_eq!(parsed.profile.as_deref(), Some("dev"));

        // Global `--profile=default` overrides `PPM_PROFILE=dev` and selects `ppm-rs.db`.
        let argv_def: Vec<String> = ["ppm-server", "--profile=default", "restore", "--list"]
            .into_iter()
            .map(String::from)
            .collect();
        let parsed_def = extract_profile_argv(&argv_def).unwrap();
        assert_eq!(parsed_def.argv, vec!["ppm-server", "restore", "--list"]);
        assert_eq!(parsed_def.profile.as_deref(), Some("default"));
        assert_eq!(
            resolve_command_profile(parsed_def.profile.as_deref(), None, Some("dev")).unwrap(),
            None
        );

        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            crate::storage::db_path_for(dir.path(), Some("default")).unwrap(),
            dir.path().join("ppm-rs.db")
        );
        assert_eq!(
            crate::storage::db_path_for(dir.path(), Some("")).unwrap(),
            dir.path().join("ppm-rs.db")
        );
        assert_eq!(
            crate::storage::db_path_for(dir.path(), Some("dev")).unwrap(),
            dir.path().join("ppm.dev.db")
        );

        // Conflicting global/env vs subcommand profile is rejected; invalid and whitespace-padded names are rejected.
        assert!(resolve_command_profile(Some("dev"), Some("prod"), None).is_err());
        assert!(resolve_command_profile(None, Some("default"), Some("dev")).is_err());
        assert!(resolve_command_profile(Some("../evil"), None, None).is_err());
        assert!(resolve_command_profile(Some("   "), None, None).is_err());
        assert!(resolve_command_profile(Some(" dev "), None, None).is_err());
        assert!(resolve_command_profile(None, Some("   "), None).is_err());
        assert!(resolve_command_profile(None, Some(" dev "), None).is_err());
        assert!(resolve_command_profile(None, None, Some("   ")).is_err());
        assert!(resolve_command_profile(None, None, Some(" dev ")).is_err());
        assert!(crate::storage::resolve_profile_name(Some("   ")).is_err());
        assert!(crate::storage::resolve_profile_name(Some(" dev ")).is_err());
        assert!(extract_profile_argv(&["ppm".into(), "--profile".into(), "--json".into()]).is_err());
    }
}
