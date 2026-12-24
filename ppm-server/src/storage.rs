#[path = "platform_win.rs"]
pub(crate) mod platform_win;
pub(crate) mod busy_wait;
pub(crate) mod write_guard;
pub(crate) mod keep_language_and_business_only;
mod keep_running_choices;
pub(crate) mod once;

use rusqlite::Connection;
use std::{
    env, fs, io,
    path::{Component, Path, PathBuf},
    sync::OnceLock,
    time::Duration,
};

const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_millis(5000);
// Bump whenever `open_known` adds tables, columns, indexes, triggers, or data migrations. The merged schema starts at
// `once::MERGED_SCHEMA_FIRST` (20), above the 0.28 line's 12 and `rust-rewrite`'s 13, whose numbers 5 to 12 meant
// different changes; data migrations are decided by name in `once`, never by comparing this number.
// 21: the learn and overnight tables (`run_outcomes`, `learn_*`, `overnight_*`, ppm/154, ppm/162).
// 22: `antigravity_accounts.usage_caps` (per-account usage caps for Antigravity, ppm/227) and
//     `antigravity_accounts.daily_guard_enabled` (the Daily guard for Antigravity, ppm/232).
pub const SCHEMA_VERSION: i64 = once::MERGED_SCHEMA_FIRST + 2;
// `None` = unset (fall back to `PPM_PROFILE`); `Some(None)` = explicit default (`ppm-rs.db`);
// `Some(Some(name))` = explicit named profile (`ppm.<name>.db`).
static DB_PROFILE: OnceLock<Option<String>> = OnceLock::new();

pub(crate) use crate::import::adopt as ts_adopt;

pub type Error = Box<dyn std::error::Error + Send + Sync>;
pub type Result<T> = std::result::Result<T, Error>;

/// Validate and normalize a raw DB profile name via the single CLI profile parser
/// (`cli::profile_argv::resolve_cli_profile`, matching TS `profile-argv.ts`).
pub fn resolve_profile_name(profile: Option<&str>) -> Result<Option<String>> {
    crate::cli::profile_argv::resolve_cli_profile(profile, None).map_err(Into::into)
}

/// Set the explicit DB profile for this server process (`Some("dev")` -> `ppm.dev.db`,
/// `Some("default")`/`Some("")`/`None` -> explicit default `ppm-rs.db`, overriding `PPM_PROFILE`).
pub fn set_db_profile(profile: Option<&str>) -> Result<()> {
    let resolved = resolve_profile_name(profile)?;
    let _ = DB_PROFILE.set(resolved);
    Ok(())
}

/// Effective raw profile selection: explicit `set_db_profile` wins (even when explicit default),
/// otherwise falls back to raw `PPM_PROFILE` (validated by `resolve_profile_name`).
pub fn active_profile_resolved() -> Result<Option<String>> {
    if let Some(explicit) = DB_PROFILE.get() {
        return Ok(explicit.clone());
    }
    let env_val = env::var("PPM_PROFILE").ok();
    resolve_profile_name(env_val.as_deref())
}

/// Raw `PPM_PROFILE` env value (if present and non-empty), for CLI resolution helpers.
pub fn env_profile_raw() -> Option<String> {
    env::var("PPM_PROFILE").ok().filter(|v| !v.is_empty())
}

/// Which kind of folder holds this process's data, decided once by `data_home_path` from the environment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HomeKind {
    /// `PPM_RS_HOME` is set: a folder only ppm-rs uses (this machine's `~/.ppm-rs`). Every name is as it always was:
    /// `ppm-rs.db` by default, `ppm.<profile>.db` for a profile.
    RsHome,
    /// `PPM_HOME`, else `~/.ppm`: the folder TS PPM 0.26/0.27 used. ppm-rs keeps its own database there under names
    /// TS never uses (`ppm-rs.db`, `ppm-rs.<profile>.db`), and adopts TS's `ppm.db` once (`ts_adopt`).
    TsHome,
}

static HOME_KIND: OnceLock<HomeKind> = OnceLock::new();

/// The kind of data folder this process runs in, resolved from the environment on first use. In tests, and when the
/// environment names no valid folder, `RsHome`: the names every caller had before `TsHome` existed.
pub fn home_kind() -> HomeKind {
    #[cfg(not(test))]
    if HOME_KIND.get().is_none() {
        if let Ok((_, kind)) = resolve_data_home() {
            let _ = HOME_KIND.set(kind);
        }
    }
    HOME_KIND.get().copied().unwrap_or(HomeKind::RsHome)
}

/// Database filename for `profile` in a folder of `kind`: `ppm-rs.db` by default (including `"default"`); for a
/// profile `ppm.<profile>.db` in an `RsHome` and `ppm-rs.<profile>.db` in a `TsHome`, where `ppm.<profile>.db` is TS's.
pub fn db_file_name_in(kind: HomeKind, profile: Option<&str>) -> Result<String> {
    match (resolve_profile_name(profile)?, kind) {
        (Some(p), HomeKind::RsHome) => Ok(format!("ppm.{p}.db")),
        (Some(p), HomeKind::TsHome) => Ok(format!("ppm-rs.{p}.db")),
        (None, _) => Ok("ppm-rs.db".into()),
    }
}

/// Database filename for `profile` in this process's data folder (`db_file_name_in(home_kind(), …)`).
pub fn db_file_name(profile: Option<&str>) -> Result<String> {
    db_file_name_in(home_kind(), profile)
}

/// The profile a ppm-rs database file name stands for (`ppm.dev.db` and `ppm-rs.dev.db` → `dev`; `ppm-rs.db` → none).
pub fn profile_of_db_file(db_file: &str) -> Option<&str> {
    let stem = db_file.strip_suffix(".db")?;
    stem.strip_prefix("ppm-rs.").or_else(|| stem.strip_prefix("ppm.")).filter(|s| !s.is_empty())
}

/// How a child ppm-rs process (an extension or memory host) is told the data folder: the variable this process was
/// given is set to `home`, and the other one removed, since an inherited environment could carry it and
/// `PPM_RS_HOME` wins over `PPM_HOME`.
pub fn child_home_env() -> (&'static str, &'static str) {
    match home_kind() {
        HomeKind::RsHome => ("PPM_RS_HOME", "PPM_HOME"),
        HomeKind::TsHome => ("PPM_HOME", "PPM_RS_HOME"),
    }
}

/// Full path of the database file for `profile` inside `home`.
pub fn db_path_for(home: &Path, profile: Option<&str>) -> Result<PathBuf> {
    Ok(home.join(db_file_name(profile)?))
}

/// Full path of the active database inside `home`.
pub fn db_path(home: &Path) -> Result<PathBuf> {
    let resolved = active_profile_resolved()?;
    db_path_for(home, resolved.as_deref())
}

/// Resolves and validates the data folder without creating it on disk, and records its kind (`home_kind`):
/// `PPM_RS_HOME` when set (an `RsHome`, refused anywhere under a `.ppm` folder or through a symlink, as before), else
/// `PPM_HOME`, else `~/.ppm` (a `TsHome`, where TS PPM keeps its data).
/// Used by `import-snapshot`, which builds into a temp dir and publishes atomically via `rename()`.
pub fn data_home_path() -> Result<PathBuf> {
    let (path, kind) = resolve_data_home()?;
    // Tests never fix the kind for the whole process: each passes its own folder and kind where it matters.
    #[cfg(not(test))]
    let _ = HOME_KIND.set(kind);
    #[cfg(test)]
    let _ = kind;
    Ok(path)
}

fn user_home() -> Result<PathBuf> {
    #[cfg(unix)]
    let home_env = env::var_os("HOME").ok_or("HOME is required")?;
    #[cfg(windows)]
    let home_env = windows_user_home().ok_or("HOME or USERPROFILE is required")?;
    let real = PathBuf::from(home_env).canonicalize()?;
    #[cfg(windows)]
    let real = without_verbatim_prefix(real);
    Ok(real)
}

/// True when `dir` holds a database of this build (`ppm-rs.db`, `ppm-rs.<profile>.db`).
pub(crate) fn has_rs_database(dir: &Path) -> bool {
    fs::read_dir(dir).is_ok_and(|entries| {
        entries.flatten().any(|e| {
            let name = e.file_name();
            let name = name.to_string_lossy();
            name.starts_with("ppm-rs") && name.ends_with(".db")
        })
    })
}

/// The folder the data folder hangs from on Windows (`<it>\.ppm`), and a line to log when the choice is worth saying.
///
/// PPM 0.27 used Node's `os.homedir()`, which on Windows is `USERPROFILE` whatever `HOME` says, and Git Bash and many
/// developer setups set `HOME` to another folder. A 0.27 user like that who upgrades must find their data where 0.27 kept
/// it, so `USERPROFILE` wins. The one exception keeps a Rust install that already lives under `HOME`: when only
/// `HOME\.ppm` holds a database of this build, it stays there (ppm/285). `PPM_HOME`/`PPM_RS_HOME` are decided before
/// this and always win.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn pick_windows_home(
    home: Option<PathBuf>,
    profile: Option<PathBuf>,
    has_rs_db: &dyn Fn(&Path) -> bool,
) -> Option<(PathBuf, Option<String>)> {
    let (home, profile) = match (home, profile) {
        (Some(h), Some(p)) => (h, p),
        (h, p) => return p.or(h).map(|base| (base, None)),
    };
    let comparable = |p: &Path| p.canonicalize().map(without_verbatim_prefix).unwrap_or_else(|_| p.to_path_buf());
    if same_path(&comparable(&home), &comparable(&profile)) {
        return Some((profile, None));
    }
    let (in_home, in_profile) = (home.join(".ppm"), profile.join(".ppm"));
    if has_rs_db(&in_home) && !has_rs_db(&in_profile) {
        let note = format!(
            "HOME ({}) differs from USERPROFILE ({}); keeping the data in {}, which already holds this build's database",
            home.display(),
            profile.display(),
            in_home.display()
        );
        return Some((home, Some(note)));
    }
    let note = format!(
        "HOME ({}) differs from USERPROFILE ({}); the data folder is {}, where PPM 0.27 kept it",
        home.display(),
        profile.display(),
        in_profile.display()
    );
    Some((profile, Some(note)))
}

/// `pick_windows_home` on this process's environment, its line logged once per process.
#[cfg(windows)]
pub(crate) fn windows_user_home() -> Option<PathBuf> {
    let var = |name: &str| env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let (base, note) = pick_windows_home(var("HOME"), var("USERPROFILE"), &has_rs_database)?;
    // Said only when HOME is kept (an existing Rust install there): following USERPROFILE is the ordinary case.
    if let Some(note) = note.filter(|n| n.contains("keeping the data")) {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| log_info!("storage", "{note}"));
    }
    Some(base)
}

/// `C:\Users\PC` for the `\\?\C:\Users\PC` that `canonicalize` answers on Windows (and `\\server\share` for
/// `\\?\UNC\server\share`). The data folder is built from the user's home, and with the prefix every path under it
/// carried it too: Bun cannot import a module named `\\?\C:\…\script-….mjs`, so every script schedule failed with
/// "Cannot find module" on a machine whose data folder came from the home (no `PPM_HOME`). Anything else is returned
/// as it is: a verbatim path whose plain form would mean something else (`\\?\C:\a\..\b`, a device path) is kept.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn without_verbatim_prefix(path: PathBuf) -> PathBuf {
    let Some(s) = path.to_str() else { return path };
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    match s.strip_prefix(r"\\?\") {
        Some(rest)
            if rest.len() >= 3
                && rest.as_bytes()[0].is_ascii_alphabetic()
                && &rest[1..3] == r":\"
                && !rest.split('\\').any(|part| part == "." || part == "..") =>
        {
            PathBuf::from(rest)
        }
        _ => path,
    }
}

/// `path` with its folder replaced by the folder's real path and its file name kept as written, for a file opened with
/// `SQLITE_OPEN_NOFOLLOW`. SQLite refuses that flag for a path through *any* symlinked folder (macOS `/tmp` and
/// `/var/folders` are links into `/private`, a data folder may sit on a linked volume), while the guard it stands for is
/// about the file itself being a link. Resolving the folder first keeps that guard: the file name is not followed, so
/// a link in the file's place is still refused. On Windows (no such SQLite check, and `canonicalize` answers verbatim
/// `\\?\` paths) and for a folder that cannot be resolved, `path` is returned as it is.
pub(crate) fn with_resolved_parent(path: &Path) -> PathBuf {
    #[cfg(unix)]
    if let (Some(dir), Some(name)) = (path.parent(), path.file_name()) {
        if !dir.as_os_str().is_empty() {
            if let Ok(real) = fs::canonicalize(dir) {
                return real.join(name);
            }
        }
    }
    path.to_path_buf()
}

fn same_path(a: &Path, b: &Path) -> bool {
    #[cfg(windows)]
    {
        let norm = |p: &Path| {
            let s = p.to_string_lossy();
            s.strip_prefix(r"\\?\").unwrap_or(&s).to_ascii_lowercase()
        };
        norm(a) == norm(b)
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

/// The data folder and its kind, from the environment (`data_home_path` without recording the kind).
pub fn resolve_data_home() -> Result<(PathBuf, HomeKind)> {
    let (rs_home, ppm_home) = (env::var_os("PPM_RS_HOME"), env::var_os("PPM_HOME"));
    let resolved = resolve_data_home_from(rs_home.clone(), ppm_home.clone(), &user_home()?)?;
    // Under `cargo test` the folder must be a scratch one the run named, never the user's real or live one.
    #[cfg(test)]
    crate::live_home_guard::check_test_home(&resolved.0, rs_home.as_ref(), ppm_home.as_ref())?;
    #[cfg(not(test))]
    let _ = (rs_home, ppm_home);
    Ok(resolved)
}

/// `resolve_data_home` from the two variables' values and the user's (canonical) home folder.
pub fn resolve_data_home_from(
    rs_home: Option<std::ffi::OsString>,
    ppm_home: Option<std::ffi::OsString>,
    home: &Path,
) -> Result<(PathBuf, HomeKind)> {
    if let Some(raw) = rs_home.filter(|v| !v.is_empty()) {
        return Ok((validate_rs_home(PathBuf::from(raw), home)?, HomeKind::RsHome));
    }
    let path = match ppm_home.filter(|v| !v.is_empty()) {
        Some(raw) => PathBuf::from(raw),
        None => home.join(".ppm"),
    };
    if !path.is_absolute() || path.components().any(|c| c == Component::ParentDir) || path.parent().is_none() {
        return Err("PPM_HOME must be an absolute path".into());
    }
    if same_path(&path, home) {
        return Err("PPM_HOME must not be your home folder itself".into());
    }
    // TS takes the folder as given; ppm-rs refuses only a data folder that is itself a symlink, as it refuses a
    // symlinked database file (`validate_db_path`). Symlinked ancestors (macOS `/var` → `/private/var`) are fine.
    if fs::symlink_metadata(&path).is_ok_and(|m| platform_win::is_symlink_or_reparse(&m)) {
        return Err("the PPM data folder must not be a symlink".into());
    }
    Ok((path, HomeKind::TsHome))
}

fn validate_rs_home(path: PathBuf, home: &Path) -> Result<PathBuf> {
    if !path.is_absolute()
        || path.components().any(|c| c == Component::ParentDir)
        || same_path(&path, home)
        || path.parent().is_none()
    {
        return Err("choose an absolute, dedicated PPM_RS_HOME".into());
    }
    for p in path.ancestors() {
        if p.file_name().is_some_and(|part| part == ".ppm")
            || fs::symlink_metadata(p).is_ok_and(|m| platform_win::is_symlink_or_reparse(&m))
        {
            return Err("live and symlinked data paths are forbidden".into());
        }
    }
    Ok(path)
}

pub fn data_home() -> Result<PathBuf> {
    let path = data_home_path()?;
    platform_win::create_private_dir_all(&path)?;
    Ok(path)
}

pub fn open(home: &Path) -> Result<Db> {
    open_known(home, None)
}
pub fn open_known(home: &Path, known: Option<(u64, u64)>) -> Result<Db> {
    let path = db_path(home)?;
    open_at(&path, known)
}

fn validate_db_path(path: &Path, known: Option<(u64, u64)>) -> Result<bool> {
    let home = path.parent().ok_or("database path must have a parent directory")?;
    let base = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("invalid database filename")?;
    let sidecars = [
        base.to_owned(),
        format!("{base}-wal"),
        format!("{base}-shm"),
        format!("{base}-journal"),
    ];
    let mut known_match = false;
    for name in &sidecars {
        let candidate = home.join(name);
        match platform_win::file_stat_nofollow(&candidate) {
            Ok(st) => {
                if !st.is_file || st.is_reparse {
                    return Err("unsafe database file".into());
                }
                if st.nlink != 1 && !(name == base && known == Some((st.dev, st.ino))) {
                    return Err("unsafe database file".into());
                }
                if name == base && known == Some((st.dev, st.ino)) {
                    known_match = true;
                }
            }
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
            _ => (),
        }
    }
    Ok(known_match)
}

fn db_file_path(home: &Path, db_file: &str) -> Result<PathBuf> {
    if db_file.is_empty()
        || db_file == "."
        || db_file == ".."
        || db_file.contains(['/', '\\', '\0'])
    {
        return Err("unsafe database file".into());
    }
    Ok(home.join(db_file))
}

fn validate_db_file(home: &Path, db_file: &str, known: Option<(u64, u64)>) -> Result<(PathBuf, bool)> {
    let path = db_file_path(home, db_file)?;
    let known_match = validate_db_path(&path, known)?;
    Ok((path, known_match))
}

/// Opens an existing SQLite database strictly read-only without switching journal mode, creating
/// tables, running migrations, seeding auth, or modifying `user_version`.
pub fn open_db_file_readonly(home: &Path, db_file: &str) -> Result<Connection> {
    let (path, _) = validate_db_file(home, db_file, None)?;
    let db = Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(SQLITE_BUSY_TIMEOUT)?;
    db.execute_batch("PRAGMA query_only=ON;")?;
    Ok(db)
}

pub fn open_db_file(home: &Path, db_file: &str, known: Option<(u64, u64)>) -> Result<Db> {
    open_at(&db_file_path(home, db_file)?, known)
}

/// Idle connections kept per database file. TS keeps one handle (`getDb()`) on one thread; requests here run on many,
/// so a few are kept to let reads run beside a write. A checkout never waits: with none idle it opens one, so code that
/// opens the database while it already holds a handle cannot deadlock, and the extra handle is closed on return.
const POOL_IDLE_MAX: usize = 8;

type PoolKey = (PathBuf, u64, u64);
struct Pool {
    idle: std::sync::Mutex<Vec<Connection>>,
}
static POOLS: OnceLock<std::sync::Mutex<std::collections::HashMap<PoolKey, std::sync::Arc<Pool>>>> = OnceLock::new();

/// The pool of the known file at `path`. A new pool first drops every pool whose path no longer names its file (a
/// test's deleted temp dir, a replaced database), so their idle handles do not outlive it.
fn pool_for(path: &Path, (dev, ino): (u64, u64)) -> std::sync::Arc<Pool> {
    let mut pools = POOLS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    let key = (path.to_path_buf(), dev, ino);
    if let Some(pool) = pools.get(&key) {
        return pool.clone();
    }
    pools.retain(|(p, d, i), _| platform_win::file_stat_nofollow(p).is_ok_and(|st| st.dev == *d && st.ino == *i));
    pools.entry(key).or_insert_with(|| std::sync::Arc::new(Pool { idle: Default::default() })).clone()
}

#[cfg(test)]
pub(crate) fn drop_idle_handles(path: &Path) {
    let pools = POOLS.get_or_init(Default::default).lock().unwrap();
    for ((p, _, _), pool) in pools.iter() {
        if p == path {
            pool.idle.lock().unwrap().clear();
        }
    }
}

/// A connection to a PPM database. Opened for the server's own file (`known`), it goes back to that file's pool when
/// dropped, unless it is still inside a transaction (closing it rolls that back); any other is closed.
pub struct Db {
    conn: Option<Connection>,
    pool: Option<std::sync::Arc<Pool>>,
}
impl Db {
    /// The connection itself, kept out of the pool (a handle held for the server's life).
    pub fn detach(mut self) -> Connection {
        self.pool = None;
        self.conn.take().expect("connection present until drop")
    }
}
impl From<Connection> for Db {
    /// A handle opened elsewhere (a test's own file), closed when dropped.
    fn from(conn: Connection) -> Self {
        Self { conn: Some(conn), pool: None }
    }
}
impl std::ops::Deref for Db {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        self.conn.as_ref().expect("connection present until drop")
    }
}
impl std::ops::DerefMut for Db {
    fn deref_mut(&mut self) -> &mut Connection {
        self.conn.as_mut().expect("connection present until drop")
    }
}
impl Drop for Db {
    fn drop(&mut self) {
        let (Some(conn), Some(pool)) = (self.conn.take(), self.pool.take()) else { return };
        if !conn.is_autocommit() {
            return;
        }
        let mut idle = pool.idle.lock().unwrap_or_else(|e| e.into_inner());
        if idle.len() < POOL_IDLE_MAX {
            idle.push(conn);
        }
    }
}

pub fn open_at(path: &Path, known: Option<(u64, u64)>) -> Result<Db> {
    // In TS's folder, an open never imports (ppm/262: only `ppm start` and its supervisor do): it refuses before
    // SQLite creates an empty database beside TS's unadopted one, and when TS's database is back beside an adopted
    // one (`ts_adopt`). Two `stat`s once adopted.
    if home_kind() == HomeKind::TsHome {
        if let (Some(home), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str())) {
            ts_adopt::refuse_unless_adopted(home, name)?;
        }
    }
    let known_match = validate_db_path(path, known)?;
    let pool = match known {
        Some(id) if known_match => Some(pool_for(path, id)),
        _ => None,
    };
    if let Some(pool) = &pool {
        loop {
            let idle = pool.idle.lock().unwrap_or_else(|e| e.into_inner()).pop();
            let Some(conn) = idle else { break };
            // An older schema (another program lowered `user_version`) takes the full open below, as a new handle did.
            if conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).is_ok_and(|v| v >= SCHEMA_VERSION) {
                return Ok(Db { conn: Some(conn), pool: Some(pool.clone()) });
            }
        }
    }
    Ok(Db { conn: Some(open_new(path, known_match)?), pool })
}

fn open_new(path: &Path, known_match: bool) -> Result<Connection> {
    let mut db = Connection::open(path)?;
    // The busy handler goes on before any pragma or statement so concurrent openers never fail in 0 ms.
    busy_wait::install(&mut db)?;
    // In WAL, NORMAL syncs at checkpoints rather than at every commit. A commit then holds the write lock only while
    // it writes, not while Windows flushes the file to disk (seconds when the machine is paging), and the database
    // cannot be corrupted by it: only the last commits before a power cut or an OS crash can be lost.
    db.execute_batch("PRAGMA synchronous=NORMAL;")?;
    let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if known_match && version >= SCHEMA_VERSION {
        // Initial open already switched the file to WAL, ran schema init, and seeded auth.
        // Keeping subsequent handles to connection-local pragmas avoids taking a write lock on reads.
        db.execute_batch("PRAGMA foreign_keys=ON;")?;
        return Ok(db);
    }
    crate::database::backup::backup_before_migrations(&db, path, version, SCHEMA_VERSION);
    // Before anything is created: the merged schema makes the table that tells the lines apart on every database.
    let line = once::Line::of(&db, version)?;
    db.query_row("PRAGMA journal_mode=WAL;", [], |_| Ok(()))?;
    db.execute_batch("PRAGMA foreign_keys=ON;
        CREATE TABLE IF NOT EXISTS projects(name TEXT PRIMARY KEY, path TEXT NOT NULL UNIQUE, sort_order INTEGER NOT NULL, image TEXT, filters TEXT);
        CREATE TABLE IF NOT EXISTS project_settings(name TEXT PRIMARY KEY REFERENCES projects(name) ON DELETE CASCADE ON UPDATE CASCADE, extra TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS workspace(project TEXT PRIMARY KEY REFERENCES projects(name) ON UPDATE CASCADE ON DELETE CASCADE, layout TEXT NOT NULL, updated TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY,value TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS managed_accounts(
            provider TEXT NOT NULL, id TEXT NOT NULL, metadata TEXT NOT NULL,
            credentials TEXT NOT NULL, PRIMARY KEY(provider,id)
        );
        CREATE TABLE IF NOT EXISTS managed_usage(id INTEGER PRIMARY KEY, account_id TEXT NOT NULL, recorded_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, usage TEXT NOT NULL);
        CREATE INDEX IF NOT EXISTS managed_usage_account ON managed_usage(account_id, id);
        CREATE TABLE IF NOT EXISTS managed_session_accounts(session TEXT NOT NULL,provider TEXT NOT NULL,account TEXT NOT NULL,PRIMARY KEY(session,provider));
        CREATE TABLE IF NOT EXISTS project_tags(id INTEGER PRIMARY KEY AUTOINCREMENT, project TEXT NOT NULL REFERENCES projects(name) ON UPDATE CASCADE ON DELETE CASCADE, name TEXT NOT NULL, color TEXT NOT NULL, position INTEGER NOT NULL, UNIQUE(project,name));
        CREATE TABLE IF NOT EXISTS spec_session_bindings(session_id TEXT PRIMARY KEY,project TEXT NOT NULL REFERENCES projects(name) ON UPDATE CASCADE ON DELETE CASCADE,slug TEXT NOT NULL,task_id TEXT);
        CREATE TABLE IF NOT EXISTS chat_spawns(child TEXT PRIMARY KEY,parent TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS collab_directions(sender TEXT NOT NULL,target TEXT NOT NULL,asked_at INTEGER,approved_mode TEXT,PRIMARY KEY(sender,target));
        CREATE TABLE IF NOT EXISTS collab_create_grants(session TEXT PRIMARY KEY REFERENCES chat_sessions(id) ON DELETE CASCADE);
        CREATE TABLE IF NOT EXISTS collab_budget(first TEXT NOT NULL,second TEXT NOT NULL,used INTEGER NOT NULL DEFAULT 0,extra INTEGER NOT NULL DEFAULT 0,PRIMARY KEY(first,second));
        CREATE TABLE IF NOT EXISTS collab_pair_task_grants(first TEXT NOT NULL,second TEXT NOT NULL,task_id TEXT NOT NULL,granted_at INTEGER NOT NULL,PRIMARY KEY(first,second,task_id));
        CREATE TABLE IF NOT EXISTS chat_pairs(first TEXT NOT NULL,second TEXT NOT NULL,last_at INTEGER NOT NULL,CHECK(first<second),PRIMARY KEY(first,second));
        CREATE TABLE IF NOT EXISTS chat_drafts(project_path TEXT NOT NULL,session_id TEXT NOT NULL,content TEXT NOT NULL,attachments TEXT NOT NULL,voice TEXT,updated_at TEXT NOT NULL,PRIMARY KEY(project_path,session_id));
        CREATE TABLE IF NOT EXISTS slash_recents(project TEXT NOT NULL,name TEXT NOT NULL,used INTEGER NOT NULL,PRIMARY KEY(project,name));
        CREATE TABLE IF NOT EXISTS codex_sessions(id TEXT PRIMARY KEY REFERENCES chat_sessions(id) ON DELETE CASCADE,thread_id TEXT UNIQUE);
        CREATE TABLE IF NOT EXISTS antigravity_sessions(id TEXT PRIMARY KEY REFERENCES chat_sessions(id) ON DELETE CASCADE,acp_id TEXT UNIQUE);
        CREATE TABLE IF NOT EXISTS cursor_sessions(id TEXT PRIMARY KEY REFERENCES chat_sessions(id) ON DELETE CASCADE,cli_id TEXT UNIQUE);
        CREATE TABLE IF NOT EXISTS chat_receipts(project TEXT NOT NULL,session TEXT NOT NULL,client_id TEXT NOT NULL,content TEXT NOT NULL,PRIMARY KEY(project,session,client_id));
        CREATE TABLE IF NOT EXISTS chat_recovery_turns(session TEXT NOT NULL REFERENCES chat_sessions(id) ON DELETE CASCADE,turn TEXT NOT NULL,user TEXT NOT NULL,answer TEXT NOT NULL,tools TEXT NOT NULL,UNIQUE(session,turn));
        CREATE TABLE IF NOT EXISTS chat_branches(child TEXT PRIMARY KEY,parent TEXT NOT NULL,fork_msg_id TEXT,fork_ordinal INTEGER,root_id TEXT,kind TEXT,created_at TEXT NOT NULL DEFAULT (datetime('now')));
        CREATE TABLE IF NOT EXISTS session_designs(session_id TEXT PRIMARY KEY,design_slug TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS chat_sessions(id TEXT PRIMARY KEY,project TEXT REFERENCES projects(name) ON UPDATE CASCADE ON DELETE CASCADE,title TEXT NOT NULL,created TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS internal_chats(id TEXT PRIMARY KEY REFERENCES chat_sessions(id) ON DELETE CASCADE,folder TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS chat_session_backing_paths(id TEXT PRIMARY KEY REFERENCES chat_sessions(id) ON DELETE CASCADE,path TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS other_chat_providers(id TEXT PRIMARY KEY REFERENCES chat_sessions(id) ON DELETE CASCADE,provider TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS chat_turn_stops(id TEXT PRIMARY KEY REFERENCES chat_sessions(id) ON DELETE CASCADE,stop TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS chat_permission_modes(id TEXT PRIMARY KEY REFERENCES chat_sessions(id) ON DELETE CASCADE,mode TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS chat_work_kinds(id TEXT PRIMARY KEY REFERENCES chat_sessions(id) ON DELETE CASCADE,kind TEXT NOT NULL,origin TEXT NOT NULL,reason TEXT);
        CREATE TABLE IF NOT EXISTS chat_thinking_budgets(id TEXT PRIMARY KEY,budget INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS chat_model_picks(id TEXT PRIMARY KEY,model TEXT,effort TEXT);
        CREATE TABLE IF NOT EXISTS claude_started_sessions(id TEXT PRIMARY KEY REFERENCES chat_sessions(id) ON DELETE CASCADE);
        CREATE TABLE IF NOT EXISTS session_bookmarks(session_id TEXT NOT NULL,turn_id TEXT NOT NULL,turn_n INTEGER,label TEXT NOT NULL,created_at TEXT NOT NULL,PRIMARY KEY(session_id,turn_id));
        CREATE TABLE IF NOT EXISTS git_discards(repo TEXT NOT NULL,id TEXT NOT NULL,at INTEGER NOT NULL,entry TEXT NOT NULL,PRIMARY KEY(repo,id));
        CREATE TABLE IF NOT EXISTS git_commit_drafts(repo TEXT PRIMARY KEY,message TEXT NOT NULL,updated TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS extension_sessions(id TEXT PRIMARY KEY REFERENCES chat_sessions(id) ON DELETE CASCADE,owner TEXT NOT NULL,bindable INTEGER NOT NULL,binding TEXT NOT NULL,closed INTEGER NOT NULL DEFAULT 0);
        CREATE TABLE IF NOT EXISTS extension_toolsets(owner TEXT REFERENCES extension_catalog(id) ON DELETE CASCADE,id TEXT NOT NULL,definition TEXT NOT NULL,handle TEXT,generation TEXT,PRIMARY KEY(owner,id));
        CREATE TABLE IF NOT EXISTS extension_state(id TEXT NOT NULL REFERENCES extension_catalog(id) ON DELETE CASCADE, scope TEXT NOT NULL,key TEXT NOT NULL,value TEXT,PRIMARY KEY(id,scope,key));
        CREATE TABLE IF NOT EXISTS extension_catalog(id TEXT PRIMARY KEY,folder TEXT NOT NULL,manifest TEXT NOT NULL,enabled INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS journal_runs(day TEXT PRIMARY KEY,ran_at INTEGER NOT NULL,projects INTEGER NOT NULL,error TEXT);
        CREATE TABLE IF NOT EXISTS journal_pages(project TEXT NOT NULL,day TEXT NOT NULL,body TEXT NOT NULL,revision INTEGER NOT NULL,updated INTEGER NOT NULL,actor TEXT NOT NULL,PRIMARY KEY(project,day));
        CREATE TABLE IF NOT EXISTS journal_history(id INTEGER PRIMARY KEY,project TEXT NOT NULL,day TEXT NOT NULL,previous TEXT NOT NULL,revision INTEGER NOT NULL,at INTEGER NOT NULL,actor TEXT NOT NULL,kind TEXT NOT NULL,undo_of INTEGER,undone_by INTEGER);
        CREATE INDEX IF NOT EXISTS journal_history_page ON journal_history(project,day,id);
        CREATE TABLE IF NOT EXISTS auth(token TEXT NOT NULL);")?;
    if !db.prepare("SELECT 1 FROM auth")?.exists([])? {
        let tx = db.unchecked_transaction()?;
        let created = tx.execute(
            "INSERT INTO auth SELECT lower(hex(randomblob(32))) WHERE NOT EXISTS(SELECT 1 FROM auth)",
            [],
        )?;
        if created == 1 {
            // A new install (TS `createDefault`) starts with Smart approvals and remembered approvals on, so
            // neither question is asked; an install that existed before is asked once (`FEATURE_INTROS`).
            tx.execute_batch(
                r#"INSERT OR IGNORE INTO settings(key,value) VALUES('remembered_approvals','{"enabled":true}');
                   INSERT OR IGNORE INTO settings(key,value) VALUES('smart_approvals','{"enabled":true}');"#,
            )?;
        }
        tx.commit()?;
    }
    if !db.prepare("SELECT 1 FROM pragma_table_info('projects') WHERE name='color'")?.exists([])? {
        db.execute_batch("ALTER TABLE projects ADD COLUMN color TEXT;")?;
    }
    crate::basic::schema::ensure(&db)?;
    if db.query_row("SELECT [notnull] FROM pragma_table_info('chat_sessions') WHERE name='project'", [], |r| r.get::<_,bool>(0))? {
        // Preserve dependent tables and the schedules delete trigger while replacing the parent.
        db.execute_batch("PRAGMA foreign_keys=OFF; PRAGMA legacy_alter_table=ON; BEGIN IMMEDIATE")?;
        let objects = db.prepare("SELECT sql FROM sqlite_schema WHERE tbl_name='chat_sessions' AND type IN ('trigger','index') AND sql IS NOT NULL")?
            .query_map([], |r| r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        db.execute_batch("CREATE TABLE chat_sessions_new(id TEXT PRIMARY KEY,project TEXT REFERENCES projects(name) ON UPDATE CASCADE ON DELETE CASCADE,title TEXT NOT NULL,created TEXT NOT NULL);
            INSERT INTO chat_sessions_new SELECT id,project,title,created FROM chat_sessions;
            DROP TABLE chat_sessions;
            ALTER TABLE chat_sessions_new RENAME TO chat_sessions")?;
        for sql in objects { db.execute_batch(&sql)?; }
        db.execute_batch("COMMIT; PRAGMA legacy_alter_table=OFF; PRAGMA foreign_keys=ON")?;
    }
    // Facts that must outlive the rows they were learned from (TS migration 89). `first_chat` is written the first time a chat is
    // recorded and never removed: deleting every chat must not make the install look new to the feature-intros settle.
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS install_milestones(name TEXT PRIMARY KEY, at TEXT NOT NULL);
         CREATE TRIGGER IF NOT EXISTS install_milestone_first_chat AFTER INSERT ON chat_sessions BEGIN
           INSERT OR IGNORE INTO install_milestones(name, at) VALUES('first_chat', datetime('now'));
         END;
         INSERT OR IGNORE INTO install_milestones(name, at) SELECT 'first_chat', datetime('now') WHERE EXISTS(SELECT 1 FROM chat_sessions);",
    )?;
    // `chat_branches` began as (child, parent); the edit-version tree needs the rest. A row from before them keeps NULLs:
    // no `kind` reads as an explicit fork (never collapsed) and no `fork_ordinal` is skipped by the version map, as in the reference.
    for (column, definition) in [("fork_msg_id", "TEXT"), ("fork_ordinal", "INTEGER"), ("root_id", "TEXT"), ("kind", "TEXT"), ("created_at", "TEXT")] {
        if !db.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('chat_branches') WHERE name=?1)", [column], |r| r.get::<_, bool>(0))? {
            db.execute(&format!("ALTER TABLE chat_branches ADD COLUMN {column} {definition}"), [])?;
        }
    }
    db.execute_batch("CREATE INDEX IF NOT EXISTS idx_chat_branches_root ON chat_branches(root_id); CREATE INDEX IF NOT EXISTS idx_chat_branches_parent_ord ON chat_branches(parent, fork_ordinal);")?;
    db.execute_batch(include_str!("org/schema.sql"))?;
    db.execute_batch(include_str!("assistant/schema.sql"))?;
    if !db.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('assistant_cards') WHERE name='outbound_error')", [], |r| r.get::<_, bool>(0))? {
        db.execute("ALTER TABLE assistant_cards ADD COLUMN outbound_error TEXT", [])?;
    }
    crate::learn::schema::ensure(&db)?;
    db.execute_batch(include_str!("vault/schema.sql"))?;
    db.execute_batch(include_str!("proxy/schema.sql"))?;
    db.execute_batch(include_str!("jira/schema.sql"))?;
    db.execute_batch(include_str!("tasks/schema.sql"))?;
    crate::learn::ensure_schema(&db)?;
    crate::overnight::ensure_schema(&db)?;
    if !db.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('manager_chats') WHERE name='approves')", [], |r| r.get::<_,bool>(0))? {
        db.execute("ALTER TABLE manager_chats ADD COLUMN approves INTEGER NOT NULL DEFAULT 0", [])?;
    }
    db.execute_batch(include_str!("group_chat/schema.sql"))?;
    db.execute_batch(include_str!("schedules/schema.sql"))?;
    // Which turn of its chat a schedule run was (`turn_started`'s id), so the Schedules window can open the run where
    // it is in the chat. Older runs keep NULL and open the chat at its end.
    if !db.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('schedule_runs') WHERE name='turn_id')", [], |r| r.get::<_, bool>(0))? {
        db.execute("ALTER TABLE schedule_runs ADD COLUMN turn_id TEXT", [])?;
    }
    // The task time a schedule wakes a chat for (`schedules::task_milestones`): removed when that time changes.
    if !db.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('schedules') WHERE name='milestone_id')", [], |r| r.get::<_, bool>(0))? {
        db.execute("ALTER TABLE schedules ADD COLUMN milestone_id TEXT", [])?;
    }
    // Pair-limit counts run per time window (`collab::pair_limit`): a row from before starts a new window.
    if !db.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('collab_budget') WHERE name='window_start')", [], |r| r.get::<_, bool>(0))? {
        db.execute("ALTER TABLE collab_budget ADD COLUMN window_start INTEGER NOT NULL DEFAULT 0", [])?;
    }
    // TS `setSessionThinking` upserts for any id, with no chat row required: the first build of this table
    // referenced `chat_sessions`, so a database created then is rebuilt without that reference (ppm/31).
    if db.query_row("SELECT EXISTS(SELECT 1 FROM pragma_foreign_key_list('chat_thinking_budgets'))", [], |r| r.get::<_, bool>(0))? {
        db.execute_batch(
            "BEGIN;
             CREATE TABLE chat_thinking_budgets_ppm31(id TEXT PRIMARY KEY,budget INTEGER NOT NULL);
             INSERT INTO chat_thinking_budgets_ppm31(id,budget) SELECT id,budget FROM chat_thinking_budgets;
             DROP TABLE chat_thinking_budgets;
             ALTER TABLE chat_thinking_budgets_ppm31 RENAME TO chat_thinking_budgets;
             COMMIT;",
        )?;
    }
    once::ensure_table(&db)?;
    run_once_migrations(&db, line)?;
    crate::antigravity::ensure_accounts_table(&db)?;
    if version < SCHEMA_VERSION {
        db.execute_batch(&format!("PRAGMA user_version={SCHEMA_VERSION};"))?;
    }
    Ok(db)
}

/// The one-time data migrations, each decided once per database (`once`). Which of them a database needs depends on the
/// line it came from: the 0.28 line's own numbers as before, and for a `rust-rewrite` database every 0.28-line fix its
/// build never had and whose old behaviour it also ran on (see each arm). A merged database needs none of them.
fn run_once_migrations(db: &Connection, line: once::Line) -> Result<()> {
    use once::Line::{Line028, Merged, Rewrite};
    // 0.28 line's version 5: a Windows database imported from TS keyed its projects in TS's lower-cased spelling.
    // `rust-rewrite` never had this fix, so its databases need it too.
    let applies = match line { Line028(v) => v < 5, Rewrite => true, Merged => false };
    once::decide(db, "normalize_project_keys", applies, || -> Result<()> {
        let changed = normalize_project_keys(db)?;
        if changed > 0 {
            log_info!("storage", "{changed} row(s) keyed by a lower-cased project folder now use the project's own path");
        }
        Ok(())
    })?;
    // 0.28 line's version 9: decision cards wrongly closed by a text reply open again. `rust-rewrite` has no card
    // replies table, so on its databases this finds nothing; it is run for the same answer either way.
    let applies = match line { Line028(v) => v < 9, Rewrite => true, Merged => false };
    once::decide(db, "card_reply_repair", applies, || -> Result<()> {
        crate::assistant::card_reply_migration::repair_text_answers(db, jiff::Timestamp::now().as_millisecond())?;
        Ok(())
    })?;
    // 0.28 line's version 11: the unattended budget off and the fixed 15/10 GB memory floors stay for a database that ran
    // on them. `rust-rewrite` has no unattended budget and fixed 15/10 GB floors, so its databases ran on them too.
    let applies = match line { Line028(v) => v == keep_running_choices::FROM_VERSION, Rewrite => true, Merged => false };
    once::decide(db, "keep_running_choices", applies, || -> Result<()> { Ok(keep_running_choices::keep(db)?) })?;
    // 0.28 line's version 12, first half: recordings stay Vietnamese. `rust-rewrite` sends `vi` when none is named.
    let applies = match line { Line028(v) => keep_language_and_business_only::applies(v), Rewrite => true, Merged => false };
    once::decide(db, "keep_voice_language", applies, || -> Result<()> {
        Ok(keep_language_and_business_only::keep_voice_language(db)?)
    })?;
    // Second half: Nxsys projects stay Business-only. `rust-rewrite` never had the built-in Nxsys rule, but the rule is
    // the user's own, so a database from it is given the flag as every existing 0.28-line database was.
    let applies = match line { Line028(v) => keep_language_and_business_only::applies(v), Rewrite => true, Merged => false };
    once::decide(db, "keep_business_only", applies, || -> Result<()> { Ok(keep_language_and_business_only::keep_business_only(db)?) })?;
    Ok(())
}

/// Tables keyed by `project_key` that hold TS's lower-cased spelling on purpose (`remembered_approvals::project_key`).
const LOWER_CASED_KEY_TABLES: [&str; 2] = ["approval_rules", "approval_pattern_tallies"];

/// TS keys a project by its folder lower-cased on Windows (`projectKey`); this server keys it by the project's path as
/// registered, and compares `project_key` with that path everywhere. A Windows database imported from TS therefore
/// matched nothing: the manager chat read as no manager chat, its tasks and Tasks switch were not found, and cards named
/// the project by its folder. Every such key that is some registered project's path lower-cased becomes that path. A
/// row whose new key would collide with one already there is left as it was. Off Windows nothing is lower-cased, so
/// nothing changes. Answers how many rows changed.
pub(crate) fn normalize_project_keys(db: &Connection) -> rusqlite::Result<usize> {
    normalize_project_keys_for(db, cfg!(windows))
}

pub(crate) fn normalize_project_keys_for(db: &Connection, windows: bool) -> rusqlite::Result<usize> {
    if !windows {
        return Ok(0);
    }
    let tables: Vec<String> = db
        .prepare(
            "SELECT m.name FROM sqlite_master m WHERE m.type='table'
               AND EXISTS(SELECT 1 FROM pragma_table_info(m.name) WHERE name='project_key')",
        )?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut changed = 0;
    for table in tables.iter().filter(|t| !LOWER_CASED_KEY_TABLES.contains(&t.as_str())) {
        let t = table.replace('"', "\"\"");
        changed += db.execute(
            &format!(
                "UPDATE OR IGNORE \"{t}\" SET project_key=(SELECT p.path FROM projects p WHERE lower(p.path)=\"{t}\".project_key)
                  WHERE project_key NOT IN (SELECT path FROM projects)
                    AND EXISTS(SELECT 1 FROM projects p WHERE lower(p.path)=\"{t}\".project_key)"
            ),
            [],
        )?;
    }
    if tables.iter().any(|t| t == "task_projects") {
        changed += merge_task_project_rows(db)?;
    }
    for table in tables.iter().filter(|t| !LOWER_CASED_KEY_TABLES.contains(&t.as_str())) {
        let t = table.replace('"', "\"\"");
        let left: i64 = db.query_row(
            &format!("SELECT count(*) FROM \"{t}\" WHERE project_key NOT IN (SELECT path FROM projects) AND EXISTS(SELECT 1 FROM projects p WHERE lower(p.path)=\"{t}\".project_key)"),
            [],
            |r| r.get(0),
        )?;
        if left > 0 {
            log_warn!("storage", "{left} row(s) of {table} keep a lower-cased project folder: a row under the project's path was already there");
        }
    }
    Ok(changed)
}

/// A project's Tasks row imported from TS (lower-cased key) beside the one this server wrote under the project's path
/// after the switch: left apart, the project kept the second, whose switch is off and whose numbering starts again at 1,
/// so a manager chat had no `ppm_task_*` tools and a new task could take an old one's number. The path row takes the
/// switch if either had it on and the higher next number; the imported row then goes.
fn merge_task_project_rows(db: &Connection) -> rusqlite::Result<usize> {
    let merged = db.execute(
        "UPDATE task_projects AS t SET
            enabled_by=CASE WHEN t.enabled=0 AND l.enabled=1 THEN l.enabled_by ELSE t.enabled_by END,
            enabled_changed_at=CASE WHEN t.enabled=0 AND l.enabled=1 THEN l.enabled_changed_at ELSE t.enabled_changed_at END,
            enabled=max(t.enabled,l.enabled),
            next_number=max(t.next_number,l.next_number)
          FROM task_projects AS l JOIN projects p ON lower(p.path)=l.project_key
          WHERE t.project_key=p.path AND l.project_key<>p.path",
        [],
    )?;
    db.execute(
        "DELETE FROM task_projects WHERE project_key NOT IN (SELECT path FROM projects)
           AND EXISTS(SELECT 1 FROM projects p JOIN task_projects k ON k.project_key=p.path WHERE lower(p.path)=task_projects.project_key)",
        [],
    )?;
    Ok(merged)
}

#[cfg(test)]
mod tests {
    /// Windows: the data folder hangs from USERPROFILE as 0.27's did, unless only HOME\.ppm already holds this build's
    /// database (an existing Rust install there); with one of the two unset, the other; with both the same, no note.
    #[test]
    fn the_windows_data_folder_follows_0_27_unless_a_rust_install_lives_under_home() {
        let tmp = tempfile::tempdir().unwrap();
        let (home, profile) = (tmp.path().join("home"), tmp.path().join("profile"));
        std::fs::create_dir_all(home.join(".ppm")).unwrap();
        std::fs::create_dir_all(profile.join(".ppm")).unwrap();
        let pick = |h: Option<&Path>, p: Option<&Path>| {
            pick_windows_home(h.map(Path::to_path_buf), p.map(Path::to_path_buf), &has_rs_database)
        };

        // Different folders, no Rust database anywhere (a 0.27 user upgrading): USERPROFILE, said once.
        std::fs::write(home.join(".ppm/ppm.db"), "").unwrap();
        let (base, note) = pick(Some(&home), Some(&profile)).unwrap();
        assert_eq!(base, profile);
        assert!(note.unwrap().contains("where PPM 0.27 kept it"));

        // Only HOME\.ppm holds a Rust database: that install stays where it is.
        std::fs::write(home.join(".ppm/ppm-rs.db"), "").unwrap();
        let (base, note) = pick(Some(&home), Some(&profile)).unwrap();
        assert_eq!(base, home);
        assert!(note.unwrap().contains("already holds this build's database"));

        // Both hold one: USERPROFILE, as 0.27.
        std::fs::write(profile.join(".ppm/ppm-rs.dev.db"), "").unwrap();
        assert_eq!(pick(Some(&home), Some(&profile)).unwrap().0, profile);

        // The same folder (HOME set to USERPROFILE, as HIEN-PC has it): no note.
        assert_eq!(pick(Some(&profile), Some(&profile)), Some((profile.clone(), None)));
        // One of them unset: the other; neither: none.
        assert_eq!(pick(Some(&home), None), Some((home.clone(), None)));
        assert_eq!(pick(None, Some(&profile)), Some((profile.clone(), None)));
        assert_eq!(pick(None, None), None::<(PathBuf, Option<String>)>);
    }

    /// A manager chat, a task and a Tasks switch imported from TS on Windows keyed `c:\users\pc\ppm` now carry the
    /// project's path; a remembered approval keeps TS's spelling, and a key naming no project is left alone.
    #[test]
    fn windows_keys_imported_from_ts_become_the_project_path() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch(
            r"CREATE TABLE projects(name TEXT, path TEXT);
              CREATE TABLE manager_chats(project_key TEXT PRIMARY KEY, session_id TEXT);
              CREATE TABLE task_projects(project_key TEXT PRIMARY KEY, enabled INTEGER, enabled_by TEXT, enabled_changed_at INTEGER, next_number INTEGER);
              CREATE TABLE approval_rules(id TEXT, project_key TEXT);
              INSERT INTO projects VALUES('ppm','C:\Users\PC\ppm'),('web','C:\Web');
              INSERT INTO manager_chats VALUES('c:\users\pc\ppm','mgr'),('c:\gone','old');
              INSERT INTO task_projects VALUES('c:\users\pc\ppm',1,'manager_assign',5,42),('C:\Users\PC\ppm',0,NULL,NULL,1),('c:\web',1,'user',7,3);
              INSERT INTO approval_rules VALUES('r','c:\users\pc\ppm');",
        )
        .unwrap();
        assert_eq!(super::normalize_project_keys_for(&db, false).unwrap(), 0);
        // The manager row and web's Tasks row move; ppm's imported Tasks row merges into the one already there.
        assert_eq!(super::normalize_project_keys_for(&db, true).unwrap(), 3);
        let one = |sql: &str| db.query_row(sql, [], |r| r.get::<_, String>(0)).unwrap();
        assert_eq!(one("SELECT project_key FROM manager_chats WHERE session_id='mgr'"), r"C:\Users\PC\ppm");
        assert_eq!(one("SELECT project_key FROM manager_chats WHERE session_id='old'"), r"c:\gone");
        // The row this server wrote under the path since the switch keeps the imported switch and numbering.
        assert_eq!(one("SELECT group_concat(project_key || '|' || enabled || '|' || enabled_by || '|' || enabled_changed_at || '|' || next_number, ';') FROM (SELECT * FROM task_projects ORDER BY project_key)"),
            r"C:\Users\PC\ppm|1|manager_assign|5|42;C:\Web|1|user|7|3");
        assert_eq!(one("SELECT project_key FROM approval_rules"), r"c:\users\pc\ppm");
        assert_eq!(super::normalize_project_keys_for(&db, true).unwrap(), 0, "running again changes nothing");
    }


    #[test]
    fn a_verbatim_drive_or_unc_path_loses_its_prefix_and_nothing_else_changes() {
        use super::without_verbatim_prefix as plain;
        use std::path::PathBuf;
        let p = |s: &str| PathBuf::from(s);
        assert_eq!(plain(p(r"\\?\C:\Users\PC")), p(r"C:\Users\PC"));
        assert_eq!(plain(p(r"\\?\d:\ppm-rs-trial\home")), p(r"d:\ppm-rs-trial\home"));
        assert_eq!(plain(p(r"\\?\UNC\nas\share\ppm")), p(r"\\nas\share\ppm"));
        // Kept: already plain, a device path, or a verbatim path whose plain form would be read differently.
        assert_eq!(plain(p(r"C:\Users\PC")), p(r"C:\Users\PC"));
        assert_eq!(plain(p(r"\\?\Volume{1234}\x")), p(r"\\?\Volume{1234}\x"));
        assert_eq!(plain(p(r"\\?\C:\a\..\b")), p(r"\\?\C:\a\..\b"));
        assert_eq!(plain(p("/home/pc")), p("/home/pc"));
    }

    /// Antigravity's usage caps are a column of its accounts table: a `rust-rewrite` database at 11 had no such column,
    /// so it gets it at its next open, with its accounts kept.
    #[test]
    fn a_version_11_database_gains_antigravity_usage_caps_and_keeps_its_accounts() {
        let dir = tempfile::tempdir().unwrap();
        let has_column = |c: &rusqlite::Connection| -> bool {
            c.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('antigravity_accounts') WHERE name='usage_caps')", [], |r| r.get(0)).unwrap()
        };
        {
            let db = super::open(dir.path()).unwrap().detach();
            assert!(has_column(&db), "a new database has the column");
            db.execute("INSERT INTO antigravity_accounts(id,label,home) VALUES('a1','Lan','/homes/a1')", []).unwrap();
            db.execute_batch("ALTER TABLE antigravity_accounts DROP COLUMN usage_caps;").unwrap();
            super::once::make_pre_merge(&db, 11, true);
            assert!(!has_column(&db));
        }
        let db = super::open(dir.path()).unwrap().detach();
        assert!(has_column(&db), "a version 11 database gets the column at its next open");
        assert_eq!(db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), super::SCHEMA_VERSION);
        assert_eq!(db.query_row("SELECT label FROM antigravity_accounts WHERE id='a1'", [], |r| r.get::<_, String>(0)).unwrap(), "Lan");
        assert!(db.query_row("SELECT usage_caps IS NULL FROM antigravity_accounts WHERE id='a1'", [], |r| r.get::<_, bool>(0)).unwrap());
    }

    /// The Daily guard switch (ppm/232) is a column too: a `rust-rewrite` database at 12 gets it at its next open, its
    /// accounts kept and the guard off (NULL) for each of them.
    #[test]
    fn a_version_12_database_gains_the_antigravity_daily_guard_switch_and_keeps_its_accounts() {
        let dir = tempfile::tempdir().unwrap();
        let has_column = |c: &rusqlite::Connection| -> bool {
            c.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('antigravity_accounts') WHERE name='daily_guard_enabled')", [], |r| r.get(0)).unwrap()
        };
        {
            let db = super::open(dir.path()).unwrap().detach();
            assert!(has_column(&db), "a new database has the column");
            db.execute("INSERT INTO antigravity_accounts(id,label,home) VALUES('a1','Lan','/homes/a1')", []).unwrap();
            db.execute_batch("ALTER TABLE antigravity_accounts DROP COLUMN daily_guard_enabled;").unwrap();
            super::once::make_pre_merge(&db, 12, true);
            assert!(!has_column(&db));
        }
        let db = super::open(dir.path()).unwrap().detach();
        assert!(has_column(&db), "a version 12 database gets the column at its next open");
        assert_eq!(db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), super::SCHEMA_VERSION);
        assert_eq!(db.query_row("SELECT label FROM antigravity_accounts WHERE id='a1'", [], |r| r.get::<_, String>(0)).unwrap(), "Lan");
        assert!(db.query_row("SELECT daily_guard_enabled IS NULL FROM antigravity_accounts WHERE id='a1'", [], |r| r.get::<_, bool>(0)).unwrap());
    }

    #[test]
    fn overnight_tables_reach_a_database_at_versions_6_7_8_and_9() {
        // `rust-rewrite` numbered these itself: 6 `run_outcomes`, 7 and 8 ppm/154 B's and C's `learn_*`, 9 ppm/162's
        // `overnight_*` (10 is ppm/154 D's `learn_items.replaces_item`). A database that line left at any of them gets
        // every learn and overnight table, with every column this build has, at its next open, and ends at the current
        // version. The older database is built the way `once` tells the lines apart: no decisions recorded, marker kept.
        let tables = |db: &rusqlite::Connection| -> Vec<(String, Vec<String>)> {
            let names: Vec<String> = db
                .prepare("SELECT name FROM sqlite_master WHERE type='table' AND (substr(name,1,6)='learn_' OR substr(name,1,10)='overnight_') ORDER BY name")
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            names
                .into_iter()
                .map(|table| {
                    let columns = db
                        .prepare("SELECT name FROM pragma_table_info(?1) ORDER BY cid")
                        .unwrap()
                        .query_map([&table], |r| r.get(0))
                        .unwrap()
                        .collect::<rusqlite::Result<Vec<String>>>()
                        .unwrap();
                    (table, columns)
                })
                .collect()
        };
        for older in [6, 7, 8, 9] {
            let dir = tempfile::tempdir().unwrap();
            let made = {
                let db = super::open(dir.path()).unwrap().detach();
                let made = tables(&db);
                for table in ["learn_items", "learn_effects", "overnight_settings", "overnight_nights", "overnight_items", "overnight_events"] {
                    assert!(made.iter().any(|(t, _)| t == table), "a new database has {table}");
                }
                db.execute_batch("PRAGMA foreign_keys=OFF").unwrap();
                for (table, _) in &made {
                    db.execute_batch(&format!("DROP TABLE {table}")).unwrap();
                }
                db.execute_batch("PRAGMA foreign_keys=ON").unwrap();
                super::once::make_pre_merge(&db, older, true);
                assert!(tables(&db).is_empty(), "the learn and overnight tables are gone before the open that must create them again");
                made
            };
            let db = super::open(dir.path()).unwrap().detach();
            assert_eq!(tables(&db), made, "a database at version {older} has every learn and overnight table after its next open");
            assert_eq!(db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), super::SCHEMA_VERSION);
        }
    }

    #[test]
    fn ppm_home_is_always_the_folder_a_run_uses_and_ppm_rs_home_wins_over_it() {
        // ppm/98 ignored a PPM_HOME naming the real `~/.ppm` or PPM_LIVE_HOME, to keep this build in `~/.ppm-rs`.
        // Since ppm/100 the build without PPM_RS_HOME *is* the one that runs in TS's folder, so neither is ignored.
        let user = tempfile::tempdir().unwrap();
        // The home folder by its real path, as `user_home` answers it: macOS's temp folder sits behind `/var`, a link,
        // and PPM_RS_HOME refuses any linked folder on purpose.
        let real = without_verbatim_prefix(fs::canonicalize(user.path()).unwrap());
        let u = real.as_path();
        let os = |p: &Path| Some(p.as_os_str().to_owned());
        assert_eq!(resolve_data_home_from(None, os(&u.join(".ppm")), u).unwrap(), (u.join(".ppm"), HomeKind::TsHome));
        assert_eq!(resolve_data_home_from(None, None, u).unwrap(), (u.join(".ppm"), HomeKind::TsHome));
        let sub = u.join(".ppm").join("sub");
        assert_eq!(resolve_data_home_from(None, os(&sub), u).unwrap(), (sub, HomeKind::TsHome));
        // `..` is refused rather than resolved, so a path can never mean one folder here and another to TS.
        assert!(resolve_data_home_from(None, os(&u.join("x/../.ppm")), u).is_err());
        // The variable ppm-rs owns wins; an empty one is not set.
        let own = u.join("own");
        assert_eq!(resolve_data_home_from(os(&own), os(&u.join(".ppm")), u).unwrap(), (own, HomeKind::RsHome));
        assert_eq!(resolve_data_home_from(Some("".into()), os(&u.join("a")), u).unwrap(), (u.join("a"), HomeKind::TsHome));
        // ...and keeps its old rule: never under a `.ppm`.
        assert!(resolve_data_home_from(os(&u.join(".ppm/rs")), None, u).is_err());
    }
    use super::*;
    use std::sync::{Arc, Barrier};

    #[test]
    fn the_data_folder_is_ppm_rs_home_else_ppm_home_else_dot_ppm_and_names_follow_its_kind() {
        let user = tempfile::tempdir().unwrap();
        // The real path, as `user_home` answers it (macOS's temp folder sits behind `/var`, a link).
        let real = without_verbatim_prefix(fs::canonicalize(user.path()).unwrap());
        let u = real.as_path();
        let os = |p: &Path| Some(p.as_os_str().to_owned());
        // PPM_RS_HOME wins and keeps every name as it was; it may still never sit under a `.ppm`.
        let rs = u.join(".ppm-rs");
        assert_eq!(resolve_data_home_from(os(&rs), os(&u.join("x")), u).unwrap(), (rs.clone(), HomeKind::RsHome));
        assert!(resolve_data_home_from(os(&u.join(".ppm/rs")), None, u).is_err());
        // Then PPM_HOME, then ~/.ppm: TS's folder.
        let tmp = u.join("scratch");
        assert_eq!(resolve_data_home_from(None, os(&tmp), u).unwrap(), (tmp, HomeKind::TsHome));
        assert_eq!(resolve_data_home_from(Some("".into()), None, u).unwrap(), (u.join(".ppm"), HomeKind::TsHome));
        // A scratch `<tmp>/.ppm` (TS's own tests use one) is TS's folder like any other: it is where this run goes.
        let dot = u.join("scratch").join(".ppm");
        assert_eq!(resolve_data_home_from(None, os(&dot), u).unwrap(), (dot.clone(), HomeKind::TsHome));
        // PPM_RS_HOME keeps a run away from every `.ppm`, whatever PPM_HOME says.
        let own = u.join("own");
        assert_eq!(resolve_data_home_from(os(&own), os(&dot), u).unwrap(), (own.clone(), HomeKind::RsHome));
        assert_eq!(resolve_data_home_from(os(&own), None, u).unwrap(), (own, HomeKind::RsHome));
        assert!(resolve_data_home_from(None, Some("relative".into()), u).is_err());
        assert!(resolve_data_home_from(None, os(u), u).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(u.join("scratch"), u.join("link")).unwrap();
            assert!(resolve_data_home_from(None, os(&u.join("link")), u).is_err());
        }
        // Names: never TS's `ppm.db` / `ppm.<profile>.db` in TS's folder.
        assert_eq!(db_file_name_in(HomeKind::RsHome, None).unwrap(), "ppm-rs.db");
        assert_eq!(db_file_name_in(HomeKind::RsHome, Some("dev")).unwrap(), "ppm.dev.db");
        assert_eq!(db_file_name_in(HomeKind::TsHome, None).unwrap(), "ppm-rs.db");
        assert_eq!(db_file_name_in(HomeKind::TsHome, Some("default")).unwrap(), "ppm-rs.db");
        assert_eq!(db_file_name_in(HomeKind::TsHome, Some("dev")).unwrap(), "ppm-rs.dev.db");
        assert_eq!(profile_of_db_file("ppm-rs.dev.db"), Some("dev"));
        assert_eq!(profile_of_db_file("ppm.dev.db"), Some("dev"));
        assert_eq!(profile_of_db_file("ppm-rs.db"), None);
        // Tests never fix the process's kind.
        assert_eq!(home_kind(), HomeKind::RsHome);
    }

    /// A file under a linked folder is named through the folder's real path; a link in the file's own place is kept as
    /// written, so `SQLITE_OPEN_NOFOLLOW` still refuses it.
    #[cfg(unix)]
    #[test]
    fn a_linked_folder_is_resolved_and_a_linked_file_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let real = fs::canonicalize(dir.path()).unwrap().join("real");
        fs::create_dir(&real).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(with_resolved_parent(&link.join("a.db")), real.join("a.db"));
        fs::write(real.join("target.db"), b"").unwrap();
        std::os::unix::fs::symlink(real.join("target.db"), real.join("leaf.db")).unwrap();
        assert_eq!(with_resolved_parent(&link.join("leaf.db")), real.join("leaf.db"), "the file name is not followed");
        assert_eq!(with_resolved_parent(&dir.path().join("missing/a.db")), dir.path().join("missing/a.db"));
    }

    #[test]
    fn open_sets_wal_normal_sync_and_foreign_keys() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(dir.path()).unwrap();
        // The busy handler is PPM's own (`busy_wait`), so SQLite's `busy_timeout` reads 0.
        let sync: i64 = db.query_row("PRAGMA synchronous", [], |r| r.get(0)).unwrap();
        let journal: String = db.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
        let fk: i64 = db.query_row("PRAGMA foreign_keys", [], |r| r.get(0)).unwrap();
        assert_eq!(sync, 1, "synchronous=NORMAL");
        assert_eq!(journal.to_ascii_lowercase(), "wal");
        assert_eq!(fk, 1);
    }

    #[test]
    fn a_new_install_starts_with_smart_and_remembered_approvals_on_and_an_old_one_keeps_its_choice() {
        use rusqlite::OptionalExtension;
        let dir = tempfile::tempdir().unwrap();
        let db = open(dir.path()).unwrap();
        let read = |db: &Connection, key: &str| -> Option<String> {
            db.query_row("SELECT value FROM settings WHERE key=?1", [key], |r| r.get(0)).optional().unwrap()
        };
        assert_eq!(read(&db, "smart_approvals").as_deref(), Some(r#"{"enabled":true}"#));
        assert_eq!(read(&db, "remembered_approvals").as_deref(), Some(r#"{"enabled":true}"#));
        // An install that exists (it has its token) is never given them again.
        db.execute("DELETE FROM settings WHERE key IN ('smart_approvals','remembered_approvals')", []).unwrap();
        drop(db);
        let again = open(dir.path()).unwrap();
        assert_eq!(read(&again, "smart_approvals"), None);
        assert_eq!(read(&again, "remembered_approvals"), None);
    }

    #[test]
    fn the_known_file_reuses_its_handles_but_never_one_left_in_a_transaction() {
        let dir = tempfile::tempdir().unwrap();
        drop(open(dir.path()).unwrap());
        let (dev, ino, _) = platform_win::file_identity_path(&dir.path().join("ppm-rs.db"), true).unwrap();
        let known = Some((dev, ino));
        // A temp table lives on one connection only, so seeing it again means the same handle came back.
        let seen = |db: &Connection| db.prepare("SELECT 1 FROM temp.sqlite_master WHERE name='mark'").unwrap().exists([]).unwrap();
        let first = open_known(dir.path(), known).unwrap();
        first.execute_batch("CREATE TEMP TABLE mark(v)").unwrap();
        drop(first);
        let again = open_known(dir.path(), known).unwrap();
        assert!(seen(&again), "an idle handle is reused");
        // Held while another is asked for: the second is a new handle, not a wait.
        let other = open_known(dir.path(), known).unwrap();
        assert!(!seen(&other));
        let fk: i64 = other.query_row("PRAGMA foreign_keys", [], |r| r.get(0)).unwrap();
        let sync: i64 = other.query_row("PRAGMA synchronous", [], |r| r.get(0)).unwrap();
        assert_eq!((fk, sync), (1, 1));
        drop(other);
        // Dropped inside a transaction: closed (rolled back), never handed out again.
        again.execute_batch("BEGIN; INSERT INTO settings(key,value) VALUES('half','1');").unwrap();
        drop(again);
        for _ in 0..POOL_IDLE_MAX + 1 {
            let db = open_known(dir.path(), known).unwrap();
            assert!(!seen(&db) && db.is_autocommit());
            let half: bool = db.prepare("SELECT 1 FROM settings WHERE key='half'").unwrap().exists([]).unwrap();
            assert!(!half, "the open transaction was rolled back");
        }
        // Without the file's identity (the CLI, a first open) nothing is pooled.
        let plain = open(dir.path()).unwrap();
        plain.execute_batch("CREATE TEMP TABLE mark(v)").unwrap();
        drop(plain);
        assert!(!seen(&open(dir.path()).unwrap()));
    }

    #[test]
    fn open_known_fast_path_reads_concurrently_without_taking_write_lock() {
        let dir = tempfile::tempdir().unwrap();
        let init = open(dir.path()).unwrap();
        let token: String = init.query_row("SELECT token FROM auth", [], |r| r.get(0)).unwrap();
        drop(init);
        let (dev, ino, _) = platform_win::file_identity_path(&dir.path().join("ppm-rs.db"), true).unwrap();
        let db_id = (dev, ino);

        // Hold an active WAL write transaction from an external connection (simulating a fixture seed).
        let writer = Connection::open(dir.path().join("ppm-rs.db")).unwrap();
        writer.execute_batch("BEGIN IMMEDIATE; INSERT INTO settings(key,value) VALUES('probe','1');").unwrap();

        // Opening an initialized server handle must succeed immediately without colliding on DDL or auth writes.
        let reader = open_known(dir.path(), Some(db_id)).expect("open_known while external writer active");
        let sync: i64 = reader.query_row("PRAGMA synchronous", [], |r| r.get(0)).unwrap();
        let fk: i64 = reader.query_row("PRAGMA foreign_keys", [], |r| r.get(0)).unwrap();
        let seen: String = reader.query_row("SELECT token FROM auth", [], |r| r.get(0)).unwrap();
        assert_eq!(sync, 1);
        assert_eq!(fk, 1);
        assert_eq!(seen, token);

        writer.execute_batch("COMMIT;").unwrap();
    }

    #[test]
    fn open_waits_for_transient_exclusive_lock_via_busy_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("ppm-rs.db");
        // Seed a DELETE-mode database so switching to WAL in `open` requires the exclusive lock;
        // if `busy_timeout` were missing or set after `journal_mode=WAL`, `open` would fail in 0 ms.
        {
            let seed = Connection::open(&db_path).unwrap();
            seed.execute_batch("CREATE TABLE pre_lock(v TEXT);").unwrap();
        }
        let locked = Arc::new(Barrier::new(2));
        let locked_bg = locked.clone();
        let handle = std::thread::spawn(move || {
            let holder = Connection::open(&db_path).unwrap();
            holder
                .execute_batch("BEGIN EXCLUSIVE; INSERT INTO pre_lock VALUES('1');")
                .unwrap();
            locked_bg.wait();
            std::thread::sleep(Duration::from_millis(150));
            holder.execute_batch("COMMIT;").unwrap();
        });

        locked.wait();
        let started = std::time::Instant::now();
        let reopened = open(dir.path()).expect("open should wait on busy_timeout instead of failing immediately");
        assert!(started.elapsed() >= Duration::from_millis(100));
        let val: String = reopened
            .query_row("SELECT v FROM pre_lock", [], |r| r.get(0))
            .unwrap();
        assert_eq!(val, "1");
        let journal: String = reopened
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        assert_eq!(journal.to_ascii_lowercase(), "wal");
        handle.join().unwrap();
    }

    #[test]
    fn wal_anchor_keeps_wal_alive_across_short_lived_writes_without_blocking_prepare() {
        let dir = tempfile::tempdir().unwrap();
        let anchor = open(dir.path()).unwrap();
        let db_path = dir.path().join("ppm-rs.db");
        let (dev, ino, _) = platform_win::file_identity_path(&db_path, true).unwrap();
        let db_id = (dev, ino);

        // Short-lived write connections opening and closing must not trigger walClose()
        // unlink/exclusive lock while the server's idle anchor connection is held.
        let home_bg = dir.path().to_path_buf();
        let start = Arc::new(Barrier::new(2));
        let start_bg = start.clone();
        let writer = std::thread::spawn(move || {
            start_bg.wait();
            for i in 0..50 {
                let conn = open_known(&home_bg, Some(db_id)).unwrap();
                conn.execute(
                    "INSERT INTO settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                    rusqlite::params![format!("k{i}"), "v"],
                )
                .unwrap();
            }
        });

        start.wait();
        for _ in 0..50 {
            // External connection with default busy_timeout = 0 preparing a statement,
            // matching p8-assistant.mjs's direct bun:sqlite opens.
            let ext = Connection::open(&db_path).unwrap();
            ext.prepare("INSERT INTO settings(key,value) VALUES(?,?)")
                .expect("prepare with busy_timeout=0 must not hit SQLITE_BUSY from walClose()");
        }
        writer.join().unwrap();

        assert!(dir.path().join("ppm-rs.db-wal").exists());
        assert!(dir.path().join("ppm-rs.db-shm").exists());
        let (busy, log, checkpointed): (i64, i64, i64) = anchor
            .query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap();
        assert_eq!(busy, 0);
        assert_eq!(checkpointed, log);

        // The writer's handles went back to the file's pool; once those are closed too, the last close removes the WAL.
        drop_idle_handles(&db_path);
        drop(anchor);
        assert!(!dir.path().join("ppm-rs.db-wal").exists());
    }

    #[test]
    fn version_8_repairs_text_cards_but_version_9_skips_repair() {
        let dir = tempfile::tempdir().unwrap();
        let now = jiff::Timestamp::now().as_millisecond();
        {
            let db = open_known(dir.path(), None).unwrap();
            db.execute_batch("INSERT INTO projects(name,path,sort_order) VALUES('repair','/repair',0);
                INSERT INTO chat_sessions(id,project,title,created) VALUES('manager','repair','Manager','2026-12-16');
                INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at)
                VALUES('/repair','/repair','manager','codex','user',1);").unwrap();
            db.execute("INSERT INTO assistant_cards(id,kind,project_key,session_id,title,status,answer_json,created_at,updated_at,outbound)
                VALUES('repair','needs_decision','/repair','manager','Choose','answered',?1,?2,?2,'sent')",
                rusqlite::params![serde_json::json!({"by":"user","note":"You replied in PPM"}).to_string(),now]).unwrap();
            crate::assistant::card_reply_requests::create(&db,"repair","reply","manager",&serde_json::json!({"channel":"ppm"}),"Why?",now).unwrap();
            once::make_pre_merge(&db, 8, false);
        }
        {
            let db=open_known(dir.path(),None).unwrap();
            let card=crate::assistant::card_store::read(&db,"repair").unwrap().unwrap();
            assert_eq!(card["status"],"open");
            assert_eq!(card["outbound"],"sent");
            assert_eq!(db.query_row("PRAGMA user_version",[],|r|r.get::<_,i64>(0)).unwrap(),SCHEMA_VERSION);
            // A newly seeded eligible marker at v9 must not cause the migration to run again.
            db.execute("UPDATE assistant_cards SET status='answered',answer_json=?1 WHERE id='repair'",
                [serde_json::json!({"by":"user","note":"You replied in PPM"}).to_string()]).unwrap();
        }
        let db=open_known(dir.path(),None).unwrap();
        assert_eq!(crate::assistant::card_store::read(&db,"repair").unwrap().unwrap()["status"],"answered");
    }

    /// A version-6 database (before the waiting-task reminders) gets `task_wait_nudges` on its next open, and keeps
    /// its tasks: the copy of a real older database is built by opening a current one and taking the table away.
    #[test]
    fn version_6_database_gains_task_wait_nudges_and_keeps_its_tasks() {
        let dir = tempfile::tempdir().unwrap();
        {
            let db = open_known(dir.path(), None).unwrap();
            db.execute_batch(
                "INSERT INTO projects(name, path, sort_order) VALUES('demo', '/tmp/demo', 0);
                 INSERT INTO task_projects(project_key, project_path, enabled) VALUES('/tmp/demo', '/tmp/demo', 1);
                 INSERT INTO tasks(id, project_key, number, title, status_id, urgency, importance, waiting_on_member_id, created_at, updated_at)
                   VALUES('t1', '/tmp/demo', 1, 'Kept', 's', 'week', 'should', 'me', 1, 1);
                 DROP TABLE task_wait_nudges;
                 PRAGMA user_version = 6;",
            )
            .unwrap();
        }
        let db_path = dir.path().join("ppm-rs.db");
        let (dev, ino, _) = platform_win::file_identity_path(&db_path, true).unwrap();
        let upgraded = open_known(dir.path(), Some((dev, ino))).expect("upgrade a version-6 database");
        let version: i64 = upgraded.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        let title: String = upgraded.query_row("SELECT title FROM tasks WHERE id='t1'", [], |r| r.get(0)).unwrap();
        assert_eq!(title, "Kept");
        upgraded
            .execute("INSERT INTO task_wait_nudges(task_id, project_key, nudges, last_at, waiting_key) VALUES('t1', '/tmp/demo', 1, 5, 'k')", [])
            .unwrap();
        upgraded.execute("DELETE FROM tasks WHERE id='t1'", []).unwrap();
        let left: i64 = upgraded.query_row("SELECT count(*) FROM task_wait_nudges", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 0, "a reminder row goes with its task");
        // A database from before the work-kind table gains it, empty, and a chat's row goes with the chat.
        upgraded.execute("INSERT INTO chat_sessions(id,title,created) VALUES('c1','t','now')", []).unwrap();
        upgraded.execute("INSERT INTO chat_work_kinds(id,kind,origin) VALUES('c1','code','ai')", []).unwrap();
        upgraded.execute("DELETE FROM chat_sessions WHERE id='c1'", []).unwrap();
        let kinds: i64 = upgraded.query_row("SELECT count(*) FROM chat_work_kinds", [], |r| r.get(0)).unwrap();
        assert_eq!(kinds, 0, "a work-kind row goes with its chat");
    }

    #[test]
    fn open_known_migrates_older_schema_db_before_taking_fast_path() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("ppm-rs.db");
        // Simulate an older ppm-rs build's database (user_version = 0, missing newer columns/tables).
        {
            let old = Connection::open(&db_path).unwrap();
            old.execute_batch(
                "CREATE TABLE projects(name TEXT PRIMARY KEY, path TEXT NOT NULL UNIQUE, sort_order INTEGER NOT NULL, image TEXT, filters TEXT);
                 CREATE TABLE chat_sessions(id TEXT PRIMARY KEY, project TEXT NOT NULL REFERENCES projects(name), title TEXT NOT NULL, created TEXT NOT NULL);
                 INSERT INTO projects(name, path, sort_order) VALUES('demo', '/tmp/demo', 0);
                 INSERT INTO chat_sessions(id, project, title, created) VALUES('s1', 'demo', 'Old chat', '2026-01-01');
                 PRAGMA user_version = 0;",
            )
            .unwrap();
        }
        let (dev, ino, _) = platform_win::file_identity_path(&db_path, true).unwrap();
        let db_id = (dev, ino);

        // Even with a matching (dev, ino), user_version < SCHEMA_VERSION must run full DDL + migrations.
        let upgraded = open_known(dir.path(), Some(db_id)).expect("upgrade older schema db");
        let version: i64 = upgraded.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        let journal: String = upgraded.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
        let has_color: bool = upgraded
            .prepare("SELECT 1 FROM pragma_table_info('projects') WHERE name='color'")
            .unwrap()
            .exists([])
            .unwrap();
        let project_notnull: bool = upgraded
            .query_row(
                "SELECT [notnull] FROM pragma_table_info('chat_sessions') WHERE name='project'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let has_approves: bool = upgraded
            .prepare("SELECT 1 FROM pragma_table_info('manager_chats') WHERE name='approves'")
            .unwrap()
            .exists([])
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        assert_eq!(journal.to_ascii_lowercase(), "wal");
        assert!(has_color);
        assert!(!project_notnull);
        assert!(has_approves);

        // Now that user_version >= SCHEMA_VERSION, open_known takes the fast path even while a writer is active.
        let writer = Connection::open(&db_path).unwrap();
        writer
            .execute_batch("BEGIN IMMEDIATE; INSERT INTO settings(key,value) VALUES('migrated','1');")
            .unwrap();
        let fast = open_known(dir.path(), Some(db_id)).expect("fast path after migration");
        let title: String = fast
            .query_row("SELECT title FROM chat_sessions WHERE id='s1'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(title, "Old chat");
        writer.execute_batch("COMMIT;").unwrap();
    }

    #[test]
    fn open_known_adds_assistant_cards_outbound_error_idempotently() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("ppm-rs.db");
        {
            let old = Connection::open(&db_path).unwrap();
            old.execute_batch(
                "CREATE TABLE assistant_cards (
                    id TEXT PRIMARY KEY,
                    kind TEXT NOT NULL,
                    project_key TEXT,
                    session_id TEXT,
                    title TEXT NOT NULL,
                    body TEXT NOT NULL DEFAULT '',
                    payload_json TEXT,
                    status TEXT NOT NULL,
                    answer_json TEXT,
                    outbound TEXT NOT NULL DEFAULT 'pending',
                    wake TEXT NOT NULL DEFAULT 'none',
                    telegram_refs_json TEXT,
                    created_at INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL
                 );
                 INSERT INTO assistant_cards(id,kind,title,status,created_at,updated_at) VALUES('c-old','needs_decision','Legacy','open',1,1);
                 PRAGMA user_version = 1;",
            )
            .unwrap();
        }
        let (dev, ino, _) = platform_win::file_identity_path(&db_path, true).unwrap();
        let db_id = (dev, ino);

        // Existing user_version = 1 DB missing outbound_error gets the column and preserves rows.
        let upgraded = open_known(dir.path(), Some(db_id)).expect("upgrade v1 db missing outbound_error");
        let has_col: bool = upgraded
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('assistant_cards') WHERE name='outbound_error')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(has_col);
        let version: i64 = upgraded.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        upgraded
            .execute("UPDATE assistant_cards SET outbound_error='400 Bad Request' WHERE id='c-old'", [])
            .unwrap();
        drop(upgraded);

        // Re-running schema init on a DB that already holds outbound_error (e.g. from TS) is idempotent.
        {
            let reset = Connection::open(&db_path).unwrap();
            reset.execute_batch("PRAGMA user_version = 0;").unwrap();
        }
        let reopened = open_known(dir.path(), Some(db_id)).expect("reopen db already holding outbound_error");
        let kept: Option<String> = reopened
            .query_row("SELECT outbound_error FROM assistant_cards WHERE id='c-old'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(kept.as_deref(), Some("400 Bad Request"));
    }

    #[test]
    fn open_known_gives_an_old_chat_branches_table_the_edit_tree_columns_and_keeps_its_rows() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("ppm-rs.db");
        {
            let old = Connection::open(&db_path).unwrap();
            old.execute_batch(
                "CREATE TABLE chat_branches(child TEXT PRIMARY KEY,parent TEXT NOT NULL);
                 INSERT INTO chat_branches VALUES('child-1','parent-1');
                 PRAGMA user_version = 2;",
            )
            .unwrap();
        }
        let upgraded = open(dir.path()).expect("upgrade a database with the two-column chat_branches");
        let row: (String, String, Option<i64>, Option<String>, Option<String>, Option<String>) = upgraded
            .query_row("SELECT child,parent,fork_ordinal,root_id,kind,fork_msg_id FROM chat_branches", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
            })
            .unwrap();
        assert_eq!(row, ("child-1".into(), "parent-1".into(), None, None, None, None));
        // and a row recorded afterwards is complete, creation time included, which an ALTERed column cannot default
        crate::chat::branches::record_branch(&upgraded, "child-2", "parent-1", "m", 2, "edit").unwrap();
        let created: Option<String> = upgraded.query_row("SELECT created_at FROM chat_branches WHERE child='child-2'", [], |r| r.get(0)).unwrap();
        assert!(created.is_some_and(|c| !c.is_empty()));
        drop(upgraded);
        // a second open (columns already there) is a no-op
        open(dir.path()).expect("reopen");
    }

    #[test]
    fn open_rebuilds_a_chat_thinking_budgets_table_that_referenced_chat_sessions_and_keeps_its_rows() {
        let dir = tempfile::tempdir().unwrap();
        {
            let db = open(dir.path()).unwrap();
            // The table as the first build of the thinking pick made it (ppm/30).
            db.execute_batch(
                "DROP TABLE chat_thinking_budgets;
                 CREATE TABLE chat_thinking_budgets(id TEXT PRIMARY KEY REFERENCES chat_sessions(id) ON DELETE CASCADE,budget INTEGER NOT NULL);
                 INSERT INTO chat_sessions(id,project,title,created) VALUES('c1',NULL,'Chat','2026-12-06T00:00:00Z');
                 INSERT INTO chat_thinking_budgets VALUES('c1',-1);",
            )
            .unwrap();
        }
        let db = open(dir.path()).unwrap();
        let fks: i64 = db.query_row("SELECT count(*) FROM pragma_foreign_key_list('chat_thinking_budgets')", [], |r| r.get(0)).unwrap();
        assert_eq!(fks, 0);
        assert_eq!(crate::chat::session_thinking::stored(&db, "c1").unwrap(), Some(-1));
        // TS `setSessionThinking` keeps a pick for an id with no chat row (a draft chat), and replaces one.
        crate::chat::session_thinking::store(&db, "draft", 0).unwrap();
        crate::chat::session_thinking::store(&db, "c1", 0).unwrap();
        assert_eq!(crate::chat::session_thinking::stored(&db, "draft").unwrap(), Some(0));
        assert_eq!(crate::chat::session_thinking::stored(&db, "c1").unwrap(), Some(0));
        drop(db);
        open(dir.path()).expect("reopen");
    }

    #[test]
    fn open_db_file_readonly_leaves_old_db_unmodified_and_rejects_corrupt() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("ppm.old.db");
        {
            let old = Connection::open(&db_path).unwrap();
            old.execute_batch(
                "CREATE TABLE legacy(v TEXT);
                 INSERT INTO legacy VALUES('untouched');
                 PRAGMA user_version = 0;",
            )
            .unwrap();
        }
        let ro = open_db_file_readonly(dir.path(), "ppm.old.db").expect("readonly open");
        let val: String = ro.query_row("SELECT v FROM legacy", [], |r| r.get(0)).unwrap();
        assert_eq!(val, "untouched");
        let uv: i64 = ro.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        let jm: String = ro.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
        let tables: Vec<String> = ro
            .prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(uv, 0);
        assert_eq!(jm.to_ascii_lowercase(), "delete");
        assert_eq!(tables, vec!["legacy"]);
        assert!(!dir.path().join("ppm.old.db-wal").exists());
        drop(ro);

        // Corrupt file fails when queried (not silently initialized).
        fs::write(dir.path().join("ppm.corrupt.db"), b"not a sqlite database").unwrap();
        let corrupt_res = open_db_file_readonly(dir.path(), "ppm.corrupt.db").and_then(|c| {
            c.query_row("SELECT 1 FROM sqlite_master LIMIT 1", [], |r| r.get::<_, i64>(0))
                .map_err(Into::into)
        });
        assert!(corrupt_res.is_err());

        // Path traversal is rejected.
        assert!(open_db_file_readonly(dir.path(), "../evil.db").is_err());
    }
}
