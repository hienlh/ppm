#[path = "platform_win.rs"]
pub(crate) mod platform_win;

use rusqlite::Connection;
use std::{
    env, fs, io,
    path::{Component, Path, PathBuf},
    sync::OnceLock,
    time::Duration,
};

const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_millis(5000);
// Bump whenever `open_known` adds tables, columns, indexes, triggers, or data migrations.
const SCHEMA_VERSION: i64 = 3;
// `None` = unset (fall back to `PPM_PROFILE`); `Some(None)` = explicit default (`ppm-rs.db`);
// `Some(Some(name))` = explicit named profile (`ppm.<name>.db`).
static DB_PROFILE: OnceLock<Option<String>> = OnceLock::new();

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

/// Database filename for `profile`: `ppm-rs.db` by default (including `"default"`), `ppm.<profile>.db` otherwise.
pub fn db_file_name(profile: Option<&str>) -> Result<String> {
    match resolve_profile_name(profile)? {
        Some(p) => Ok(format!("ppm.{p}.db")),
        None => Ok("ppm-rs.db".into()),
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

/// The data folder an environment variable asks for: `PPM_RS_HOME`, else `PPM_HOME`.
///
/// TS 0.27 reads only `PPM_HOME`, and its scripts and tests set it to point a run at a scratch folder.
/// Ignoring it here would send such a run to the real `~/.ppm-rs`, so it is honoured when `PPM_RS_HOME`
/// is not set. A `PPM_HOME` that is TS's own live folder (the real `~/.ppm`, or `PPM_LIVE_HOME`, or
/// anything inside either) is not a folder this program may write to, and is ignored: the default
/// `~/.ppm-rs` stays in use. A scratch folder that merely has a `.ppm` component (`/tmp/x/.ppm`, which
/// TS's own tests use) is isolation and is returned; `data_home_path` then refuses it like any `.ppm`
/// folder, so such a run stops with an error rather than reaching real data.
pub fn home_override() -> Option<std::ffi::OsString> {
    home_override_from(&|name| env::var_os(name))
}

/// `path` with its longest existing ancestor resolved through symlinks (a folder not created yet
/// still compares by where it will be), lower-cased on Windows.
fn resolve_loosely(path: &Path) -> PathBuf {
    // `..` first, lexically, so `<home>/x/../.ppm` is seen as `<home>/.ppm` even before it exists.
    let mut lexical = PathBuf::new();
    for c in path.components() {
        match c {
            Component::ParentDir => {
                lexical.pop();
            }
            Component::CurDir => {}
            other => lexical.push(other.as_os_str()),
        }
    }
    let mut rest = Vec::new();
    let mut at = lexical.as_path();
    let mut resolved = loop {
        if let Ok(real) = at.canonicalize() {
            break real;
        }
        match (at.parent(), at.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_owned());
                at = parent;
            }
            _ => break at.to_path_buf(),
        }
    };
    resolved.extend(rest.iter().rev());
    #[cfg(windows)]
    {
        let s = resolved.to_string_lossy();
        return PathBuf::from(s.strip_prefix(r"\\?\").unwrap_or(&s).to_ascii_lowercase());
    }
    #[cfg(not(windows))]
    resolved
}

fn is_inside(path: &Path, root: &Path) -> bool {
    resolve_loosely(path).starts_with(resolve_loosely(root))
}

fn home_override_from(get: &dyn Fn(&str) -> Option<std::ffi::OsString>) -> Option<std::ffi::OsString> {
    let set = |name: &str| get(name).filter(|v| !v.is_empty());
    if let Some(own) = set("PPM_RS_HOME") {
        return Some(own);
    }
    let ppm_home = set("PPM_HOME")?;
    let candidate = Path::new(&ppm_home);
    let user_home = set("HOME").or_else(|| set("USERPROFILE"));
    let live_roots = user_home
        .map(|h| PathBuf::from(h).join(".ppm"))
        .into_iter()
        .chain(set("PPM_LIVE_HOME").map(PathBuf::from));
    if live_roots.into_iter().any(|root| is_inside(candidate, &root)) {
        return None;
    }
    Some(ppm_home)
}

/// Resolves and validates the `PPM_RS_HOME` (or `PPM_HOME`) path without creating it on disk.
/// Used by `import-snapshot`, which builds into a temp dir and publishes atomically via `rename()`.
pub fn data_home_path() -> Result<PathBuf> {
    #[cfg(unix)]
    let home_env = env::var_os("HOME").ok_or("HOME is required")?;
    #[cfg(windows)]
    let home_env = env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
        .ok_or("HOME or USERPROFILE is required")?;
    let home = PathBuf::from(home_env).canonicalize()?;
    let path = home_override()
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".ppm-rs"));
    let same_as_home = {
        #[cfg(windows)]
        {
            let norm = |p: &Path| {
                let s = p.to_string_lossy();
                s.strip_prefix(r"\\?\").unwrap_or(&s).to_ascii_lowercase()
            };
            norm(&path) == norm(&home)
        }
        #[cfg(not(windows))]
        {
            path == home
        }
    };
    if !path.is_absolute()
        || path.components().any(|c| c == Component::ParentDir)
        || same_as_home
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
    let db = Connection::open(path)?;
    // Set busy_timeout before any pragma or statement so concurrent openers never fail in 0 ms.
    db.busy_timeout(SQLITE_BUSY_TIMEOUT)?;
    let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if known_match && version >= SCHEMA_VERSION {
        // Initial open already switched the file to WAL, ran schema init, and seeded auth.
        // Keeping subsequent handles to connection-local pragmas avoids taking a write lock on reads.
        db.execute_batch("PRAGMA foreign_keys=ON;")?;
        return Ok(db);
    }
    crate::database::backup::backup_before_migrations(&db, path, version, SCHEMA_VERSION);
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
    db.execute_batch(include_str!("vault/schema.sql"))?;
    db.execute_batch(include_str!("proxy/schema.sql"))?;
    db.execute_batch(include_str!("jira/schema.sql"))?;
    db.execute_batch(include_str!("tasks/schema.sql"))?;
    if !db.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('manager_chats') WHERE name='approves')", [], |r| r.get::<_,bool>(0))? {
        db.execute("ALTER TABLE manager_chats ADD COLUMN approves INTEGER NOT NULL DEFAULT 0", [])?;
    }
    db.execute_batch(include_str!("group_chat/schema.sql"))?;
    db.execute_batch(include_str!("schedules/schema.sql"))?;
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
    if version < SCHEMA_VERSION {
        db.execute_batch(&format!("PRAGMA user_version={SCHEMA_VERSION};"))?;
    }
    Ok(db)
}

#[cfg(test)]
mod tests {

    fn override_with(vars: &[(&str, &str)]) -> Option<String> {
        let vars: Vec<(String, String)> = vars.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
        home_override_from(&|name| vars.iter().find(|(k, _)| k == name).map(|(_, v)| v.into()))
            .map(|v| v.to_string_lossy().into_owned())
    }

    #[test]
    fn ppm_home_isolates_a_run_when_ppm_rs_home_is_not_set() {
        assert_eq!(override_with(&[]), None);
        assert_eq!(override_with(&[("PPM_HOME", "/tmp/scratch")]), Some("/tmp/scratch".into()));
        // The variable ppm-rs owns wins, and an empty one is not set.
        assert_eq!(
            override_with(&[("PPM_HOME", "/tmp/a"), ("PPM_RS_HOME", "/tmp/b")]),
            Some("/tmp/b".into())
        );
        assert_eq!(
            override_with(&[("PPM_HOME", "/tmp/a"), ("PPM_RS_HOME", "")]),
            Some("/tmp/a".into())
        );
        assert_eq!(override_with(&[("PPM_HOME", "")]), None);
    }

    #[test]
    fn ppm_home_naming_ts_own_live_folder_is_ignored() {
        let home = ("HOME", "/home/u");
        assert_eq!(override_with(&[home, ("PPM_HOME", "/home/u/.ppm")]), None);
        assert_eq!(override_with(&[home, ("PPM_HOME", "/home/u/.ppm/sub")]), None);
        assert_eq!(override_with(&[home, ("PPM_HOME", "/home/u/.ppm/../.ppm/x")]), None);
        assert_eq!(override_with(&[home, ("PPM_HOME", "/home/u/foo/../.ppm")]), None);
        // `.ppm-rs` and look-alikes are other folders.
        assert_eq!(override_with(&[home, ("PPM_HOME", "/home/u/.ppm-rs")]), Some("/home/u/.ppm-rs".into()));
        assert_eq!(override_with(&[home, ("PPM_HOME", "/srv/ppm")]), Some("/srv/ppm".into()));
        // The running instance's folder, wherever it is, is not isolation either.
        let live = [home, ("PPM_LIVE_HOME", "/srv/live")];
        assert_eq!(override_with(&[live[0], live[1], ("PPM_HOME", "/srv/live/a")]), None);
    }

    #[test]
    fn a_scratch_folder_with_a_ppm_component_is_still_isolation() {
        // TS's own tests point PPM_HOME at `<tmp>/.ppm`; ignoring that would aim the run at the real folder.
        let home = ("HOME", "/home/u");
        assert_eq!(override_with(&[home, ("PPM_HOME", "/tmp/x/.ppm")]), Some("/tmp/x/.ppm".into()));
        assert_eq!(override_with(&[home, ("PPM_HOME", "/tmp/x/.ppm/sub")]), Some("/tmp/x/.ppm/sub".into()));
    }
    use super::*;
    use std::sync::{Arc, Barrier};

    #[test]
    fn open_sets_busy_timeout_wal_and_foreign_keys() {
        let dir = tempfile::tempdir().unwrap();
        let db = open(dir.path()).unwrap();
        let timeout: i64 = db.query_row("PRAGMA busy_timeout", [], |r| r.get(0)).unwrap();
        let journal: String = db.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
        let fk: i64 = db.query_row("PRAGMA foreign_keys", [], |r| r.get(0)).unwrap();
        assert_eq!(timeout, 5000);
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
        let timeout: i64 = other.query_row("PRAGMA busy_timeout", [], |r| r.get(0)).unwrap();
        assert_eq!((fk, timeout), (1, 5000));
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
        let timeout: i64 = reader.query_row("PRAGMA busy_timeout", [], |r| r.get(0)).unwrap();
        let fk: i64 = reader.query_row("PRAGMA foreign_keys", [], |r| r.get(0)).unwrap();
        let seen: String = reader.query_row("SELECT token FROM auth", [], |r| r.get(0)).unwrap();
        assert_eq!(timeout, 5000);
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
