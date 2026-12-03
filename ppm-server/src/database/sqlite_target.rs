//! Which SQLite file a request means, and who it is for the audit log.
//!
//! Two doors lead to the same SQLite code, and neither lends its permissions to the other:
//! * `file` — a database file the request names (`?path=`, `?project=`), judged by the filesystem door's rules on every
//!   request, writable, capped at 1000 rows outside a project, audited by its path;
//! * a saved connection by id or name — the path, the read-only flag and the audit identity of its row, judged by
//!   `refusal` (PPM's data folder, the snapshot folders, `~/.cloudflared`, hard links to their files) at every open.
use super::{audit::Subject, *};
use crate::{
    files::{
        project::{descriptor_path, Project},
        system,
    },
    protected::Protected,
};
use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    sync::Arc,
};

const PLACE_PPM: &str = "PPM's own data folder";
const PLACE_BACKUPS: &str = "PPM's database snapshots";
const PLACE_CLOUDFLARED: &str = "the Cloudflare login folder";

/// The rows a query typed against a file outside every project may return.
pub(super) const FILE_MAX_ROWS: usize = 1000;

pub(super) struct Target {
    /// A saved connection: its id and name. `None` for a database file.
    pub saved: Option<(i64, String)>,
    pub readonly: bool,
    /// A file named with `?project=`.
    pub project: bool,
    /// The file as the request wrote it (a saved path may start with `~`).
    written: String,
    /// Native canonical path pinned for an Assistant saved SQLite open (never lossily converted through UTF-8).
    native_path: Option<PathBuf>,
    /// A file connection's file, opened and judged when the request was resolved.
    held: Option<File>,
    guard: Arc<Protected>,
    home: PathBuf,
}

impl Target {
    pub(super) fn saved_target(s: &Server, id: i64, name: &str, written: &str, readonly: bool) -> Self {
        Self {
            saved: Some((id, name.to_owned())),
            readonly,
            project: false,
            written: written.to_owned(),
            native_path: None,
            held: None,
            guard: s.protected.clone(),
            home: s.home.as_ref().clone(),
        }
    }

    /// Saved SQLite target pinned to its exact native canonical `PathBuf` (preserving non-UTF-8 bytes end to end).
    pub(super) fn saved_target_native(
        s: &Server,
        id: i64,
        name: &str,
        written: &str,
        native_path: PathBuf,
        readonly: bool,
    ) -> Self {
        Self {
            saved: Some((id, name.to_owned())),
            readonly,
            project: false,
            written: written.to_owned(),
            native_path: Some(native_path),
            held: None,
            guard: s.protected.clone(),
            home: s.home.as_ref().clone(),
        }
    }

    pub(super) fn subject(&self) -> Subject<'_> {
        match &self.saved {
            Some((id, name)) => Subject { id: Some(*id), name, db_type: "sqlite" },
            None => Subject::file(&self.written),
        }
    }

    /// The rows a typed query keeps: a file outside a project is cut at 1000, nothing else is.
    pub(super) fn row_cap(&self) -> Option<usize> {
        (self.saved.is_none() && !self.project).then_some(FILE_MAX_ROWS)
    }

    /// What the log calls a file connection: where it really is, as SQLite reports it.
    pub(super) fn file_name<'a>(&'a self, db: &'a Connection) -> &'a str {
        match &self.saved {
            Some((_, name)) => name,
            None => db.path().unwrap_or(&self.written),
        }
    }

    /// Opens the file. A read-only connection (or `read_only`) opens it read-only, so SQLite itself refuses writes; a
    /// writable one never creates a missing file, runs in WAL and enforces foreign keys, as the pinned service does.
    pub(super) fn open(&self, read_only: bool) -> Result<Connection, Failure> {
        self.open_as(read_only, true)
    }

    /// `honour_flag` false opens a read-only saved connection writable: "Run with write access (once)".
    pub(super) fn open_as(&self, read_only: bool, honour_flag: bool) -> Result<Connection, Failure> {
        let held;
        let file: &File = match &self.held {
            Some(f) => f,
            None => {
                held = self.judge_saved()?;
                &held
            }
        };
        let read_only = read_only || (honour_flag && self.readonly);
        let flags = if read_only { OpenFlags::SQLITE_OPEN_READ_ONLY } else { OpenFlags::SQLITE_OPEN_READ_WRITE };
        #[cfg(windows)]
        let open_path = match &self.native_path {
            Some(native) => {
                // Windows SQLite opens by UTF-8 path; never fall through a lossy handle path
                // that could turn an unpaired UTF-16 surrogate into a U+FFFD sibling.
                let exact = native.to_str().ok_or_else(|| {
                    Failure(StatusCode::INTERNAL_SERVER_ERROR, "unable to open database file".into())
                })?;
                PathBuf::from(crate::platform::strip_windows_verbatim(exact))
            }
            None => descriptor_path(file),
        };
        #[cfg(not(windows))]
        let open_path = descriptor_path(file);
        let db = Connection::open_with_flags(open_path, flags)?;
        if !read_only && self.saved.is_some() {
            db.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))?;
            db.execute_batch("PRAGMA foreign_keys = ON")?;
        }
        Ok(db)
    }

    /// The saved file, judged again: refused places first, then opened and compared by identity to every protected file.
    fn judge_saved(&self) -> Result<File, Failure> {
        if let Some(message) = refusal(&self.home, &self.guard, &self.written) {
            return Err(Failure(StatusCode::INTERNAL_SERVER_ERROR, message));
        }
        let file = if let Some(native) = &self.native_path {
            if let Some(message) = refusal_for_path(&self.home, current_user_home().as_deref(), &self.guard, native) {
                return Err(Failure(StatusCode::INTERNAL_SERVER_ERROR, message));
            }
            File::open(native).map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, open_error(&e)))?
        } else {
            let full = system::resolve(self.written.trim()).map_err(|e| e)?;
            File::open(&full).map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, open_error(&e)))?
        };
        let meta = file.metadata().map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, open_error(&e)))?;
        if !meta.is_file() || self.guard.refuses_file(&file).unwrap_or(true) {
            return Err(Failure(StatusCode::INTERNAL_SERVER_ERROR, "unable to open database file".into()));
        }
        Ok(file)
    }

    /// `adapter.testConnection` of a saved connection: the message a Test shows when the file cannot be read, else `None`.
    /// The file is looked for first, then judged, as the pinned adapter does.
    pub(super) fn test_failure(&self) -> Option<String> {
        probe(&self.home, &self.guard, &self.written, false).err().map(|e| e.message)
    }
}

pub(super) struct ProbeFailure {
    pub message: String,
    /// What bun:sqlite's `error.code` says, shown as `Code: …` under Details.
    pub code: Option<&'static str>,
}

fn sqlite_code(e: &rusqlite::Error) -> Option<&'static str> {
    use rusqlite::ErrorCode as C;
    let rusqlite::Error::SqliteFailure(f, _) = e else { return None };
    Some(match f.code {
        C::NotADatabase => "SQLITE_NOTADB",
        C::CannotOpen => "SQLITE_CANTOPEN",
        C::ReadOnly => "SQLITE_READONLY",
        C::DatabaseCorrupt => "SQLITE_CORRUPT",
        C::PermissionDenied => "SQLITE_PERM",
        C::DatabaseBusy => "SQLITE_BUSY",
        C::DatabaseLocked => "SQLITE_LOCKED",
        _ => return None,
    })
}

/// The form's Test of a SQLite file (`sqliteAdapter.probe`) or a saved connection's (`testConnection`): `guard_first` puts the
/// credential-store check before the missing-file check, as the form's probe does. Answers the version line.
pub(super) fn probe(home: &Path, guard: &Protected, file: &str, guard_first: bool) -> Result<String, ProbeFailure> {
    let plain = |message: String| ProbeFailure { message, code: None };
    let refused = |message: String| ProbeFailure { message, code: Some("EPROTECTED") };
    let full = system::resolve(file.trim()).map_err(|e| plain(e.1))?;
    let missing = || plain(format!("File not found: {file}"));
    if guard_first {
        if let Some(m) = refusal(home, guard, file) {
            return Err(refused(m));
        }
        if !full.exists() {
            return Err(missing());
        }
    } else {
        if !full.exists() {
            return Err(missing());
        }
        if let Some(m) = refusal(home, guard, file) {
            return Err(plain(m));
        }
    }
    let db = Connection::open_with_flags(&full, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e| ProbeFailure { code: sqlite_code(&e), message: e.to_string() })?;
    let read = db.query_row("SELECT count(*) FROM sqlite_master", [], |_| Ok(())).and_then(|_| db.query_row("SELECT sqlite_version()", [], |r| r.get::<_, String>(0)));
    read.map(|v| format!("SQLite {v}")).map_err(|e| ProbeFailure { code: sqlite_code(&e), message: e.to_string() })
}

fn open_error(e: &std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::NotFound || e.kind() == std::io::ErrorKind::PermissionDenied {
        "unable to open database file".into()
    } else {
        e.to_string()
    }
}

fn current_user_home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| cfg!(windows).then(|| std::env::var_os("USERPROFILE")).flatten())
        .map(PathBuf::from)
}

/// `sqlitePathRefusal`: why `file` may not be opened as a database, or `None` when it may.
pub(super) fn refusal(home: &Path, guard: &Protected, file: &str) -> Option<String> {
    refusal_with_user_home(home, current_user_home().as_deref(), guard, file)
}

pub(super) fn refusal_with_user_home(
    home: &Path,
    user_home: Option<&Path>,
    guard: &Protected,
    file: &str,
) -> Option<String> {
    let full = system::resolve(file.trim()).ok()?;
    refusal_for_path(home, user_home, guard, &full)
}

fn refusal_for_path(
    home: &Path,
    user_home: Option<&Path>,
    guard: &Protected,
    full: &Path,
) -> Option<String> {
    let real = real_path(full);
    let real_display = real
        .to_str()
        .map(|s| PathBuf::from(crate::platform::strip_windows_verbatim(s)))
        .unwrap_or_else(|| real.clone());
    let shown = if real_display == full {
        full.display().to_string()
    } else {
        format!("{} (really {})", full.display(), real_display.display())
    };
    let home_real = real_path(home);
    let backups = user_home.map(|h| h.join(".ppm-rs-backups"));
    let backups_real = backups.as_deref().map(real_path);
    let cloudflared = user_home.map(|h| h.join(".cloudflared"));
    let cloudflared_real = cloudflared.as_deref().map(real_path);
    let under = |p: &Path, raw: &Path, canon: &Path| {
        crate::storage::platform_win::path_starts_with(p, raw)
            || crate::storage::platform_win::path_starts_with(p, canon)
    };
    let place = |p: &Path| -> Option<&'static str> {
        if under(p, home, &home_real) {
            Some(PLACE_PPM)
        } else if backups
            .as_deref()
            .zip(backups_real.as_deref())
            .is_some_and(|(raw, canon)| under(p, raw, canon))
        {
            Some(PLACE_BACKUPS)
        } else if cloudflared
            .as_deref()
            .zip(cloudflared_real.as_deref())
            .is_some_and(|(raw, canon)| under(p, raw, canon))
        {
            Some(PLACE_CLOUDFLARED)
        } else {
            None
        }
    };
    if let Some(place) = place(full).or_else(|| place(&real)) {
        return Some(format!("{shown} is in a protected location: {place}. PPM does not open it as a database."));
    }
    if let Some((other, place)) = linked_as(home, backups.as_deref(), cloudflared.as_deref(), &real) {
        return Some(format!(
            "{shown} is another name (a hard link) for {}, in a protected location: {place}. PPM does not open it as a database.",
            other.display()
        ));
    }
    // The identity check of the filesystem door covers what the lists above cannot name (a copy of a rotated credential).
    if fs::metadata(&real).is_ok_and(|m| m.is_file()) && guard.refuses_path(&real).unwrap_or(true) {
        return Some(format!("{shown} is in a protected location: {PLACE_PPM}. PPM does not open it as a database."));
    }
    None
}

/// Where `file` really is: its own real path, or its parent's with the name kept for a file that is not there yet.
fn real_path(full: &Path) -> PathBuf {
    if let Ok(real) = fs::canonicalize(full) {
        return real;
    }
    match (
        full.parent().and_then(|p| fs::canonicalize(p).ok()),
        full.file_name(),
    ) {
        (Some(parent), Some(name)) => parent.join(name),
        _ => full.to_path_buf(),
    }
}

fn files_under(dir: &Path, depth: u32, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_file() {
            out.push(entry.path());
        } else if kind.is_dir() && depth > 0 {
            files_under(&entry.path(), depth - 1, out);
        }
    }
}

/// `protectedFileLinkedAs`: the protected file `real` is another name for. Only a file with several links can be one.
fn linked_as(home: &Path, backups: Option<&Path>, cloudflared: Option<&Path>, real: &Path) -> Option<(PathBuf, &'static str)> {
    let st = crate::storage::platform_win::file_stat_follow(real)
        .ok()
        .filter(|s| s.is_file && s.nlink > 1 && s.ino != 0)?;
    let mut candidates: Vec<(PathBuf, &'static str)> = Vec::new();
    let mut add = |dir: &Path, depth: u32, place: &'static str| {
        let mut found = Vec::new();
        files_under(dir, depth, &mut found);
        candidates.extend(found.into_iter().map(|p| (p, place)));
    };
    add(home, 0, PLACE_PPM);
    if let Some(b) = backups {
        add(b, 2, PLACE_BACKUPS);
    }
    if let Some(c) = cloudflared {
        add(c, 0, PLACE_CLOUDFLARED);
    }
    candidates.into_iter().find(|(p, _)| {
        crate::storage::platform_win::file_stat_follow(p)
            .is_ok_and(|o| o.dev == st.dev && o.ino == st.ino)
    })
}

/// The target of `id` for a request, or `None` when `id` is not a SQLite connection at all (the server connections' routes
/// take it from there). `?database=` is refused here: a SQLite file holds no other databases.
pub(super) async fn resolve(s: &Server, id: &str, q: &Params, cached: bool) -> Result<Option<Target>, Response> {
    let (home, guard) = (s.home.as_ref().clone(), s.protected.clone());
    let (state, id, q) = (s.clone(), id.to_string(), q.clone());
    let out = api::db(s.clone(), move |db| {
        servers::schema(db)?;
        if id == "file" {
            if q.contains_key("database") {
                return Err(bad("A database file holds no other databases"));
            }
            return match file_target(db, &state, &q) {
                Ok(t) => Ok(Some(t)),
                Err(f) => Err(Failure(f.0, format!("\u{1}{}", f.1))),
            };
        }
        // The data routes know a connection by its id only (`resolveConn` reads a leading integer), never by its name.
        let Some(number) = leading_integer(&id) else { return Ok(None) };
        let row = db
            .query_row(
                "SELECT id,name,path,readonly FROM saved_sqlite WHERE id=?1",
                [number],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?)),
            )
            .optional()?;
        let Some((id, name, path, readonly)) = row else { return Ok(None) };
        // `cached` marks the routes whose middleware never reads `?database=` (cached tables, history); an empty value is none.
        if let Some(database) = q.get("database").filter(|_| !cached) {
            match config::read_database_param(Some(database)) {
                Err(m) => return Err(bad(m)),
                Ok(Some(_)) => return Err(bad("A SQLite connection is a single database.")),
                Ok(None) => {}
            }
        }
        Ok(Some(Target { saved: Some((id, name)), readonly: readonly != 0, project: false, written: path, native_path: None, held: None, guard: guard.clone(), home: home.clone() }))
    })
    .await;
    // A failure marked \u{1} came from the filesystem door and answers with its code.
    out.map_err(|f| match f.1.strip_prefix('\u{1}') {
        Some(message) => file_door_response(Failure(f.0, message.to_string())),
        None => f.into_response(),
    })
}

fn file_target(store: &Connection, s: &Server, q: &Params) -> Result<Target, Failure> {
    let (written, held, project) = file_of(store, s, q)?;
    Ok(Target { saved: None, readonly: false, project, written, native_path: None, held: Some(held), guard: s.protected.clone(), home: s.home.as_ref().clone() })
}

/// The file at `path`, opened through the filesystem door like a `file` connection (the AI tools' saved SQLite files).
pub(super) async fn with_path<T: Send + 'static>(
    s: Server,
    path: String,
    write: bool,
    action: impl FnOnce(&mut Connection) -> Result<T, Failure> + Send + 'static,
) -> Result<T, Failure> {
    let q = Params::from([("path".to_string(), path)]);
    let state = s.clone();
    let t = api::db(s, move |db| file_target(db, &state, &q)).await?;
    with_file(t, !write, move |db, _| action(db)).await
}

/// JavaScript's `parseInt(text, 10)`: blanks, a sign, digits, and whatever follows is ignored; `None` is NaN.
pub(super) fn leading_integer(text: &str) -> Option<i64> {
    let t = text.trim_start();
    let (sign, rest) = match t.strip_prefix('-') {
        Some(r) => (-1, r),
        None => (1, t.strip_prefix('+').unwrap_or(t)),
    };
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse::<i64>().ok().map(|n| sign * n)
}

/// The file a `file` request names, opened and judged by the filesystem door (`openFileDatabase`): out of bounds, then a
/// credential store, then what stat says, each in the wording the pinned server uses.
fn file_of(store: &Connection, s: &Server, q: &Params) -> Result<(String, File, bool), Failure> {
    let name = q
        .get("path")
        .map(|p| p.trim())
        .filter(|p| !p.is_empty())
        .ok_or_else(|| bad("Missing query parameter: path"))?;
    let private = s.home.clone();
    let guard = s.protected.clone();
    let in_project = q.get("project").map(|p| p.trim()).filter(|p| !p.is_empty());
    let (full, project_root) = match in_project {
        Some(project) => {
            let root = PathBuf::from(api::project_path(store, project)?);
            let full = system::resolve(&root.join(name).to_string_lossy())?;
            if !crate::storage::platform_win::path_starts_with(&full, &root) {
                return Err(Failure(StatusCode::FORBIDDEN, "Access denied: path outside project".into()));
            }
            (full, Some(root))
        }
        None => {
            if !Path::new(name).is_absolute() && !name.starts_with("~/") && !name.starts_with("~\\") && name != "~" {
                return Err(bad("A database file outside a project needs an absolute path"));
            }
            (system::resolve(name)?, None)
        }
    };
    if refusal(&private, &guard, &full.to_string_lossy()).is_some() {
        return Err(Failure(StatusCode::FORBIDDEN, format!("Refusing to operate on a credential directory: {}", full.display())));
    }
    // Node refuses a path holding a NUL before it asks the disk anything, and the door passes that on as a 500.
    if full.to_string_lossy().contains('\0') {
        let shown = full.to_string_lossy().replace('\0', "\\u0000");
        return Err(Failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("The argument 'path' must be a string, Uint8Array, or URL without null bytes. Received \"{shown}\""),
        ));
    }
    match fs::metadata(&full) {
        Ok(m) if !m.is_file() => return Err(bad("Not a database file")),
        Ok(_) => (),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(Failure(StatusCode::NOT_FOUND, format!("ENOENT: no such file or directory, statx '{}'", full.display())));
        }
        Err(e) => return Err(bad(e.to_string())),
    }
    if let Some(root) = project_root {
        let file = Project::open(root.into(), &private, name, guard)?.confined().file(name)?;
        return Ok((name.to_string(), file, true));
    }
    let file = Project::system(&private, guard)?.file(full.to_str().ok_or_else(|| bad("Invalid file path"))?)?;
    Ok((full.to_string_lossy().into_owned(), file, false))
}

/// What a refused `file` request answers: the filesystem door's body, with its `code`.
fn file_door_response(f: Failure) -> Response {
    let code = match f.0 {
        StatusCode::NOT_FOUND => "ENOENT",
        StatusCode::INTERNAL_SERVER_ERROR => "ERR_INVALID_ARG_VALUE",
        StatusCode::FORBIDDEN if f.1.starts_with("Refusing to operate on a credential directory") => "EPROTECTED",
        StatusCode::FORBIDDEN => "EDENIED",
        _ => "EINVAL",
    };
    (f.0, axum::Json(json!({"ok":false,"error":f.1,"code":code}))).into_response()
}

/// Runs `action` on the opened file on a blocking thread.
pub(super) async fn with_file<T: Send + 'static>(
    t: Target,
    read_only: bool,
    action: impl FnOnce(&mut Connection, &Target) -> Result<T, Failure> + Send + 'static,
) -> Result<T, Failure> {
    tokio::task::spawn_blocking(move || {
        let mut db = t.open(read_only)?;
        action(&mut db, &t)
    })
    .await
    .map_err(|e| bad(e.to_string()))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusal_blocks_unregistered_db_under_protected_roots_and_allows_similar_siblings() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let user_home = root.join("home");
        let ppm_home = user_home.join(".ppm");
        let backups = user_home.join(".ppm-rs-backups");
        let cloudflared = user_home.join(".cloudflared");
        let ppm_sibling = user_home.join(".ppm-sibling");
        let backups_sibling = user_home.join(".ppm-rs-backups-sibling");
        let cloudflared_sibling = user_home.join(".cloudflared-sibling");
        for d in [
            &ppm_home,
            &backups,
            &cloudflared,
            &ppm_sibling,
            &backups_sibling,
            &cloudflared_sibling,
        ] {
            fs::create_dir_all(d).unwrap();
        }
        // Single-link, unregistered SQLite files: neither Protected nor linked_as covers them;
        // only protected-root prefix refusal does.
        let inside_ppm = ppm_home.join("unregistered-custom.db");
        let inside_backups = backups.join("unregistered-snap.db");
        let inside_cf = cloudflared.join("unregistered-cf.db");
        let allowed_ppm_sib = ppm_sibling.join("app.db");
        let allowed_backups_sib = backups_sibling.join("app.db");
        let allowed_cf_sib = cloudflared_sibling.join("app.db");
        for f in [
            &inside_ppm,
            &inside_backups,
            &inside_cf,
            &allowed_ppm_sib,
            &allowed_backups_sib,
            &allowed_cf_sib,
        ] {
            let conn = Connection::open(f).unwrap();
            conn.execute_batch("CREATE TABLE t(x INTEGER); INSERT INTO t VALUES(1);")
                .unwrap();
        }
        let guard = Protected::new(&ppm_home, &user_home).unwrap();

        let r_ppm = refusal_with_user_home(&ppm_home, Some(&user_home), &guard, &inside_ppm.to_string_lossy());
        assert!(r_ppm.as_deref().is_some_and(|m| m.contains(PLACE_PPM)), "got {r_ppm:?}");
        let r_bak = refusal_with_user_home(&ppm_home, Some(&user_home), &guard, &inside_backups.to_string_lossy());
        assert!(r_bak.as_deref().is_some_and(|m| m.contains(PLACE_BACKUPS)), "got {r_bak:?}");
        let r_cf = refusal_with_user_home(&ppm_home, Some(&user_home), &guard, &inside_cf.to_string_lossy());
        assert!(r_cf.as_deref().is_some_and(|m| m.contains(PLACE_CLOUDFLARED)), "got {r_cf:?}");

        // Similarly named siblings must stay allowed.
        assert_eq!(
            refusal_with_user_home(&ppm_home, Some(&user_home), &guard, &allowed_ppm_sib.to_string_lossy()),
            None
        );
        assert_eq!(
            refusal_with_user_home(&ppm_home, Some(&user_home), &guard, &allowed_backups_sib.to_string_lossy()),
            None
        );
        assert_eq!(
            refusal_with_user_home(&ppm_home, Some(&user_home), &guard, &allowed_cf_sib.to_string_lossy()),
            None
        );

        #[cfg(windows)]
        {
            // Case variant + canonical \\?\ verbatim prefix must still refuse inside protected root
            // and allow the sibling.
            let upper_inside = inside_ppm.to_string_lossy().to_uppercase();
            assert!(
                refusal_with_user_home(&ppm_home, Some(&user_home), &guard, &upper_inside)
                    .as_deref()
                    .is_some_and(|m| m.contains(PLACE_PPM))
            );
            let verbatim_inside = fs::canonicalize(&inside_ppm).unwrap();
            assert!(
                refusal_with_user_home(&ppm_home, Some(&user_home), &guard, &verbatim_inside.to_string_lossy())
                    .as_deref()
                    .is_some_and(|m| m.contains(PLACE_PPM))
            );
            let verbatim_sib = fs::canonicalize(&allowed_ppm_sib).unwrap();
            assert_eq!(
                refusal_with_user_home(&ppm_home, Some(&user_home), &guard, &verbatim_sib.to_string_lossy()),
                None
            );
        }
    }
}
