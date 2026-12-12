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
    /// Exact `(dev, ino)` / `(volume_serial, file_index)` captured before approval when pinning a saved SQLite file.
    expected_identity: Option<(u64, u64)>,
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
            expected_identity: None,
            held: None,
            guard: s.protected.clone(),
            home: s.home.as_ref().clone(),
        }
    }

    /// Saved SQLite target pinned to its exact native canonical `PathBuf` and file identity
    /// (preserving non-UTF-8 bytes end to end and rejecting same-path replacements).
    pub(super) fn saved_target_native(
        s: &Server,
        id: i64,
        name: &str,
        written: &str,
        native_path: PathBuf,
        expected_identity: Option<(u64, u64)>,
        readonly: bool,
    ) -> Self {
        Self {
            saved: Some((id, name.to_owned())),
            readonly,
            project: false,
            written: written.to_owned(),
            native_path: Some(native_path),
            expected_identity,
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
        self.open_as_inner(read_only, honour_flag, None, None)
    }

    #[cfg(test)]
    pub(super) fn open_as_after_judge(
        &self,
        read_only: bool,
        honour_flag: bool,
        hook: impl FnOnce(),
    ) -> Result<Connection, Failure> {
        self.open_as_inner(read_only, honour_flag, Some(Box::new(hook)), None)
    }

    #[cfg(all(test, unix))]
    pub(super) fn open_as_with_sqlite_opener(
        &self,
        read_only: bool,
        honour_flag: bool,
        opener: impl FnOnce(&Path, OpenFlags) -> rusqlite::Result<Connection>,
    ) -> Result<Connection, Failure> {
        self.open_as_inner(read_only, honour_flag, None, Some(Box::new(opener)))
    }

    fn open_as_inner(
        &self,
        read_only: bool,
        honour_flag: bool,
        after_judge: Option<Box<dyn FnOnce() + '_>>,
        sqlite_opener: Option<Box<dyn FnOnce(&Path, OpenFlags) -> rusqlite::Result<Connection> + '_>>,
    ) -> Result<Connection, Failure> {
        let held;
        let file: &File = match &self.held {
            Some(f) => f,
            None => {
                held = self.judge_saved()?;
                &held
            }
        };
        if let Some(hook) = after_judge {
            hook();
        }
        let read_only = read_only || (honour_flag && self.readonly);
        let flags = if read_only { OpenFlags::SQLITE_OPEN_READ_ONLY } else { OpenFlags::SQLITE_OPEN_READ_WRITE };
        let db = if let Some(native) = &self.native_path {
            self.open_pinned_sqlite(file, native, flags, sqlite_opener)?
        } else {
            let open_path = descriptor_path(file);
            let db = match sqlite_opener {
                Some(open_fn) => open_fn(&open_path, flags)?,
                None => Connection::open_with_flags(&open_path, flags)?,
            };
            #[cfg(all(unix, ppm_bundled_sqlite))]
            {
                use std::os::fd::AsRawFd;
                let fail = || Failure(StatusCode::INTERNAL_SERVER_ERROR, "unable to open database file".into());
                let (checked_dev, checked_ino, _) =
                    crate::storage::platform_win::file_identity_handle(file).map_err(|_| fail())?;
                let (sql_dev, sql_ino, sql_nlink) =
                    unix_sqlite_fd_identity(&db, Some(file.as_raw_fd())).map_err(|_| fail())?;
                if (self.saved.is_some() && sql_nlink == 0) || (sql_dev, sql_ino) != (checked_dev, checked_ino) {
                    drop(db);
                    return Err(fail());
                }
            }
            #[cfg(all(unix, not(ppm_bundled_sqlite)))]
            {
                let fail = || Failure(StatusCode::INTERNAL_SERVER_ERROR, "unable to open database file".into());
                if self.saved.is_some() && !matches!(unix_sqlite_has_moved(&db), Ok(false)) {
                    drop(db);
                    return Err(fail());
                }
            }
            db
        };
        // `held` stays alive through `PRAGMA journal_mode = WAL` and `PRAGMA foreign_keys = ON`
        // (keeping Windows non-`FILE_SHARE_DELETE` pinning active across initial write-mode setup).
        if !read_only && self.saved.is_some() {
            db.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))?;
            db.execute_batch("PRAGMA foreign_keys = ON")?;
        }
        Ok(db)
    }

    /// Opens SQLite bound to the already-judged `file` handle and `native` canonical path,
    /// failing closed before any `PRAGMA` or SQL runs if identity or path binding cannot be
    /// verified across SQLite's open.
    fn open_pinned_sqlite(
        &self,
        file: &File,
        native: &Path,
        flags: OpenFlags,
        sqlite_opener: Option<Box<dyn FnOnce(&Path, OpenFlags) -> rusqlite::Result<Connection> + '_>>,
    ) -> Result<Connection, Failure> {
        let fail = || Failure(StatusCode::INTERNAL_SERVER_ERROR, "unable to open database file".into());
        let (checked_dev, checked_ino, checked_nlink) =
            crate::storage::platform_win::file_identity_handle(file).map_err(|_| fail())?;
        if checked_nlink == 0 {
            return Err(fail());
        }
        if let Some(expected) = self.expected_identity {
            if (checked_dev, checked_ino) != expected {
                return Err(fail());
            }
        }

        #[cfg(windows)]
        {
            let _ = sqlite_opener;
            // `file` was opened without `FILE_SHARE_DELETE` (and with `FILE_FLAG_OPEN_REPARSE_POINT`),
            // so the Windows kernel prevents renaming, deleting, or replacing `native` (and every
            // ancestor directory) for as long as `file` remains open.
            let final_native = windows_final_path_exact_native(file).map_err(|_| fail())?;
            if final_native != *native {
                return Err(fail());
            }
            let exact = final_native.to_str().ok_or_else(fail)?;
            let open_path = PathBuf::from(crate::platform::strip_windows_verbatim(exact));
            let db = Connection::open_with_flags(&open_path, flags)?;
            let (after_dev, after_ino, after_nlink) =
                crate::storage::platform_win::file_identity_path(&open_path, false).map_err(|_| fail())?;
            if after_nlink == 0 || (after_dev, after_ino) != (checked_dev, checked_ino) {
                drop(db);
                return Err(fail());
            }
            Ok(db)
        }

        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;
            let fd_link = format!("/proc/self/fd/{}", file.as_raw_fd());
            let live_before = fs::read_link(&fd_link).map_err(|_| fail())?;
            if live_before != *native {
                return Err(fail());
            }
            let (path_dev, path_ino, path_nlink) =
                crate::storage::platform_win::file_identity_path(native, false).map_err(|_| fail())?;
            if path_nlink == 0 || (path_dev, path_ino) != (checked_dev, checked_ino) {
                return Err(fail());
            }
            let db = match sqlite_opener {
                Some(open_fn) => open_fn(Path::new(&fd_link), flags)?,
                None => Connection::open_with_flags(&fd_link, flags)?,
            };
            // Inspect SQLite's own open file descriptor directly when compiled against the
            // audited bundled amalgamation; otherwise fall back to public `SQLITE_FCNTL_HAS_MOVED`
            // without touching private SQLite struct layout.
            #[cfg(ppm_bundled_sqlite)]
            {
                let (sql_dev, sql_ino, sql_nlink) =
                    match unix_sqlite_fd_identity(&db, Some(file.as_raw_fd())) {
                        Ok(id) => id,
                        Err(_) => {
                            drop(db);
                            return Err(fail());
                        }
                    };
                if sql_nlink == 0 || (sql_dev, sql_ino) != (checked_dev, checked_ino) {
                    drop(db);
                    return Err(fail());
                }
            }
            if !matches!(unix_sqlite_has_moved(&db), Ok(false)) {
                drop(db);
                return Err(fail());
            }
            let live_after = fs::read_link(&fd_link).map_err(|_| fail())?;
            let (_, _, handle_nlink) =
                crate::storage::platform_win::file_identity_handle(file).map_err(|_| fail())?;
            let (after_dev, after_ino, after_nlink) =
                crate::storage::platform_win::file_identity_path(native, false).map_err(|_| fail())?;
            if live_after != *native
                || handle_nlink == 0
                || after_nlink == 0
                || (after_dev, after_ino) != (checked_dev, checked_ino)
            {
                drop(db);
                return Err(fail());
            }
            if let Some(native_utf8) = native.to_str() {
                if db.path() != Some(native_utf8) {
                    drop(db);
                    return Err(fail());
                }
            }
            Ok(db)
        }

        #[cfg(all(unix, not(target_os = "linux")))]
        {
            let check_unix_binding = || -> Result<(), Failure> {
                let (_, _, handle_nlink) =
                    crate::storage::platform_win::file_identity_handle(file).map_err(|_| fail())?;
                if handle_nlink == 0 {
                    return Err(fail());
                }
                #[cfg(target_os = "macos")]
                {
                    use std::ffi::OsString;
                    use std::os::unix::ffi::OsStringExt;
                    let cstr = rustix::fs::getpath(file).map_err(|_| fail())?;
                    if PathBuf::from(OsString::from_vec(cstr.into_bytes())) != *native {
                        return Err(fail());
                    }
                }
                let (path_dev, path_ino, path_nlink) =
                    crate::storage::platform_win::file_identity_path(native, false).map_err(|_| fail())?;
                if path_nlink == 0 || (path_dev, path_ino) != (checked_dev, checked_ino) {
                    return Err(fail());
                }
                Ok(())
            };
            check_unix_binding()?;
            let open_flags = flags | OpenFlags::SQLITE_OPEN_NOFOLLOW;
            let db = match sqlite_opener {
                Some(open_fn) => open_fn(native, open_flags)?,
                None => Connection::open_with_flags(native, open_flags)?,
            };
            #[cfg(ppm_bundled_sqlite)]
            {
                use std::os::fd::AsRawFd;
                let (sql_dev, sql_ino, sql_nlink) =
                    match unix_sqlite_fd_identity(&db, Some(file.as_raw_fd())) {
                        Ok(id) => id,
                        Err(_) => {
                            drop(db);
                            return Err(fail());
                        }
                    };
                if sql_nlink == 0 || (sql_dev, sql_ino) != (checked_dev, checked_ino) {
                    drop(db);
                    return Err(fail());
                }
            }
            if !matches!(unix_sqlite_has_moved(&db), Ok(false))
                || check_unix_binding().is_err()
            {
                drop(db);
                return Err(fail());
            }
            Ok(db)
        }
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
            open_saved_pinned(native).map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, open_error(&e)))?
        } else {
            let full = system::resolve(self.written.trim()).map_err(|e| e)?;
            File::open(&full).map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, open_error(&e)))?
        };
        let meta = file.metadata().map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, open_error(&e)))?;
        if !meta.is_file()
            || crate::storage::platform_win::is_symlink_or_reparse(&meta)
            || self.guard.refuses_file(&file).unwrap_or(true)
        {
            return Err(Failure(StatusCode::INTERNAL_SERVER_ERROR, "unable to open database file".into()));
        }
        if let Some(native) = &self.native_path {
            let (dev, ino, nlink) = crate::storage::platform_win::file_identity_handle(&file)
                .map_err(|_| Failure(StatusCode::INTERNAL_SERVER_ERROR, "unable to open database file".into()))?;
            if nlink == 0 || self.expected_identity.is_some_and(|exp| (dev, ino) != exp) {
                return Err(Failure(StatusCode::INTERNAL_SERVER_ERROR, "unable to open database file".into()));
            }
            #[cfg(windows)]
            {
                let final_native = windows_final_path_exact_native(&file)
                    .map_err(|_| Failure(StatusCode::INTERNAL_SERVER_ERROR, "unable to open database file".into()))?;
                if final_native != *native || final_native.to_str().is_none() {
                    return Err(Failure(StatusCode::INTERNAL_SERVER_ERROR, "unable to open database file".into()));
                }
            }
            #[cfg(not(windows))]
            let _ = native;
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

fn open_saved_pinned(native: &Path) -> std::io::Result<File> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 0x0000_0001;
        const FILE_SHARE_WRITE: u32 = 0x0000_0002;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        // Omit `FILE_SHARE_DELETE`: SQLite's Windows VFS opens with `FILE_SHARE_READ | FILE_SHARE_WRITE`
        // (never requesting `DELETE`), while any concurrent delete/rename/replace fails with
        // `ERROR_SHARING_VIOLATION` until this pinned handle is dropped.
        fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(native)
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .read(true)
            .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
            .open(native)
    }
}

#[cfg(windows)]
fn windows_final_path_exact_native(file: &File) -> std::io::Result<PathBuf> {
    use std::ffi::{c_void, OsString};
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::AsRawHandle;

    const VOLUME_NAME_DOS: u32 = 0x0;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetFinalPathNameByHandleW(
            hFile: *mut c_void,
            lpszFilePath: *mut u16,
            cchFilePath: u32,
            dwFlags: u32,
        ) -> u32;
    }

    let handle = file.as_raw_handle();
    let mut cap = unsafe { GetFinalPathNameByHandleW(handle, std::ptr::null_mut(), 0, VOLUME_NAME_DOS) };
    if cap == 0 {
        return Err(std::io::Error::last_os_error());
    }
    for _ in 0..2 {
        let mut buf = vec![0u16; cap as usize + 1];
        let written = unsafe {
            GetFinalPathNameByHandleW(handle, buf.as_mut_ptr(), buf.len() as u32, VOLUME_NAME_DOS)
        };
        if written == 0 {
            return Err(std::io::Error::last_os_error());
        }
        if (written as usize) < buf.len() {
            return Ok(PathBuf::from(OsString::from_wide(&buf[..written as usize])));
        }
        cap = written;
    }
    Err(std::io::Error::other("final path changed during query"))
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
        Ok(Some(Target { saved: Some((id, name)), readonly: readonly != 0, project: false, written: path, native_path: None, expected_identity: None, held: None, guard: guard.clone(), home: home.clone() }))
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
    Ok(Target { saved: None, readonly: false, project, written, native_path: None, expected_identity: None, held: Some(held), guard: s.protected.clone(), home: s.home.as_ref().clone() })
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

/// Exact locked bundled SQLite amalgamation audited for `UnixFilePrefix`
/// (`libsqlite3-sys 0.40.0` `sqlite3/sqlite3.c`: `pMethod`, `pVfs`, `pInode`, `h`).
/// Any future `libsqlite3-sys` bump fails this compile-time check until the new bundled
/// `struct unixFile` prefix is re-audited and these constants are updated.
#[cfg(all(unix, ppm_bundled_sqlite))]
const AUDITED_SQLITE_VERSION_NUMBER: i32 = 3_054_001;
#[cfg(all(unix, ppm_bundled_sqlite))]
const AUDITED_SQLITE_SOURCE_ID: &std::ffi::CStr =
    c"2026-10-16 14:45:20 555e07ef33f69a0957d24d8e555b702464a131d6f1607f4c3c1e4551e8e6ca76";

#[cfg(all(unix, ppm_bundled_sqlite))]
const _: () = {
    assert!(rusqlite::ffi::SQLITE_VERSION_NUMBER == AUDITED_SQLITE_VERSION_NUMBER);
    let expected = AUDITED_SQLITE_SOURCE_ID.to_bytes();
    let actual = rusqlite::ffi::SQLITE_SOURCE_ID.to_bytes();
    assert!(expected.len() == actual.len());
    let mut i = 0;
    while i < expected.len() {
        assert!(expected[i] == actual[i]);
        i += 1;
    }
};

/// Confirms at runtime that the linked SQLite library is the exact audited bundled amalgamation
/// before any `UnixFilePrefix` access is attempted.
#[cfg(all(unix, ppm_bundled_sqlite))]
fn is_verified_audited_sqlite() -> bool {
    use rusqlite::ffi;
    use std::ffi::CStr;
    unsafe {
        if ffi::sqlite3_libversion_number() != AUDITED_SQLITE_VERSION_NUMBER {
            return false;
        }
        let src = ffi::sqlite3_sourceid();
        !src.is_null() && CStr::from_ptr(src) == AUDITED_SQLITE_SOURCE_ID
    }
}

/// Prefix of SQLite's Unix `unixFile` struct in the locked bundled `libsqlite3-sys 0.40.0`
/// amalgamation (`sqlite3/sqlite3.c`: `pMethod`, `pVfs`, `pInode`, `h`).
/// Compiled and used ONLY under `ppm_bundled_sqlite` (never against an external system `libsqlite3`),
/// and gated at runtime by exact `sqlite3_libversion_number()` + `sqlite3_sourceid()`, VFS identity
/// `"unix"`, `szOsFile`, alignment, non-null `pMethod`, matching `pVfs`, non-negative `h` distinct
/// from `exclude_fd`, and `fstat(h)` as a regular file.
/// (`p_inode` is intentionally not required to be non-null because macOS non-POSIX locking
/// styles such as flock/AFP/dotlock leave `pInode == NULL` while still setting `h`.)
#[cfg(all(unix, ppm_bundled_sqlite))]
#[repr(C)]
struct UnixFilePrefix {
    p_method: *const rusqlite::ffi::sqlite3_io_methods,
    p_vfs: *const rusqlite::ffi::sqlite3_vfs,
    p_inode: *const std::ffi::c_void,
    h: std::ffi::c_int,
}

/// Returns whether SQLite reports `SQLITE_FCNTL_HAS_MOVED` on `"main"` (100% public C API).
#[cfg(unix)]
fn unix_sqlite_has_moved(db: &Connection) -> std::io::Result<bool> {
    use rusqlite::ffi;
    use std::{ffi::c_void, io};

    let mut moved: std::ffi::c_int = 1;
    let rc = unsafe {
        ffi::sqlite3_file_control(
            db.handle(),
            c"main".as_ptr(),
            ffi::SQLITE_FCNTL_HAS_MOVED,
            (&mut moved as *mut std::ffi::c_int).cast::<c_void>(),
        )
    };
    if rc != ffi::SQLITE_OK {
        return Err(io::Error::other("sqlite HAS_MOVED check failed"));
    }
    Ok(moved != 0)
}

/// Returns `(dev, ino, nlink)` for SQLite's own open file descriptor on `"main"` without
/// taking ownership, duplicating, or closing the descriptor (closing any dup on POSIX drops
/// `fcntl` advisory locks held on the inode).
/// Only compiled for the audited bundled SQLite amalgamation (`ppm_bundled_sqlite`).
#[cfg(all(unix, ppm_bundled_sqlite))]
fn unix_sqlite_fd_identity(
    db: &Connection,
    exclude_fd: Option<std::os::fd::RawFd>,
) -> std::io::Result<(u64, u64, u64)> {
    use rusqlite::ffi;
    use rustix::fs::{FileType, RawMode};
    use std::{
        ffi::{c_void, CStr},
        io,
        mem::{align_of, size_of},
        os::fd::BorrowedFd,
        ptr,
    };

    let err = |msg: &'static str| io::Error::other(msg);
    if !is_verified_audited_sqlite() {
        return Err(err("sqlite runtime does not match audited bundled amalgamation"));
    }
    let (file_ptr, vfs_ptr) = unsafe {
        let handle = db.handle();
        let mut file_ptr: *mut ffi::sqlite3_file = ptr::null_mut();
        let rc_file = ffi::sqlite3_file_control(
            handle,
            c"main".as_ptr(),
            ffi::SQLITE_FCNTL_FILE_POINTER,
            (&mut file_ptr as *mut *mut ffi::sqlite3_file).cast::<c_void>(),
        );
        if rc_file != ffi::SQLITE_OK || file_ptr.is_null() {
            return Err(err("sqlite file pointer unavailable"));
        }
        let mut vfs_ptr: *mut ffi::sqlite3_vfs = ptr::null_mut();
        let rc_vfs = ffi::sqlite3_file_control(
            handle,
            c"main".as_ptr(),
            ffi::SQLITE_FCNTL_VFS_POINTER,
            (&mut vfs_ptr as *mut *mut ffi::sqlite3_vfs).cast::<c_void>(),
        );
        if rc_vfs != ffi::SQLITE_OK || vfs_ptr.is_null() {
            return Err(err("sqlite vfs pointer unavailable"));
        }
        let unix_vfs = ffi::sqlite3_vfs_find(c"unix".as_ptr());
        if unix_vfs.is_null() || vfs_ptr != unix_vfs {
            return Err(err("sqlite connection is not using the standard unix VFS"));
        }
        let vfs_name = (*vfs_ptr).zName;
        if vfs_name.is_null() || CStr::from_ptr(vfs_name).to_bytes() != b"unix" {
            return Err(err("unexpected sqlite VFS name"));
        }
        if (*vfs_ptr).szOsFile < 0 || ((*vfs_ptr).szOsFile as usize) < size_of::<UnixFilePrefix>() {
            return Err(err("sqlite unix VFS file struct smaller than UnixFilePrefix"));
        }
        (file_ptr, vfs_ptr.cast_const())
    };

    if !(file_ptr as usize).is_multiple_of(align_of::<UnixFilePrefix>()) {
        return Err(err("misaligned sqlite file pointer"));
    }

    let fd = unsafe {
        let prefix = &*file_ptr.cast::<UnixFilePrefix>();
        if prefix.p_method.is_null() || prefix.p_vfs != vfs_ptr || prefix.h < 0 {
            return Err(err("sqlite unixFile header mismatch"));
        }
        prefix.h
    };
    if exclude_fd.is_some_and(|held_fd| fd == held_fd) {
        return Err(err("sqlite fd unexpectedly matched caller held descriptor"));
    }

    // Borrow SQLite's own descriptor for a single `fstat` without owning, duping, or closing it.
    let borrowed = unsafe { BorrowedFd::borrow_raw(fd) };
    let st = rustix::fs::fstat(borrowed).map_err(io::Error::from)?;
    if FileType::from_raw_mode(st.st_mode as RawMode) != FileType::RegularFile {
        return Err(err("sqlite descriptor is not a regular file"));
    }
    Ok((st.st_dev as u64, st.st_ino as u64, st.st_nlink as u64))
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

    fn seed_delete_mode_db(path: &Path, label: &str) {
        let db = Connection::open(path).unwrap();
        db.execute_batch(&format!(
            "PRAGMA journal_mode = DELETE; \
             CREATE TABLE items(id INTEGER PRIMARY KEY, label TEXT); \
             INSERT INTO items VALUES(1, '{label}');"
        ))
        .unwrap();
    }

    fn read_journal_and_label(path: &Path) -> (String, String) {
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let mode: String = db.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
        let label: String = db.query_row("SELECT label FROM items WHERE id=1", [], |r| r.get(0)).unwrap();
        (mode.to_lowercase(), label)
    }

    #[test]
    fn open_as_fails_closed_on_replacement_after_judge_and_never_sets_wal_on_decoy() {
        let dir = tempfile::tempdir().unwrap();
        let ppm_home = dir.path().join("ppm");
        fs::create_dir_all(&ppm_home).unwrap();
        let s = crate::test_server(&ppm_home);

        // Case A: unlink/replace `db_a` with `db_b` right after judge_saved, before SQLite open.
        let db_a = dir.path().join("case_a.sqlite");
        let db_b = dir.path().join("case_a_decoy.sqlite");
        seed_delete_mode_db(&db_a, "real-a");
        seed_delete_mode_db(&db_b, "decoy-b");
        let native_a = fs::canonicalize(&db_a).unwrap();
        let (dev_a, ino_a, _) = crate::storage::platform_win::file_identity_path(&native_a, false).unwrap();
        let target_a = Target::saved_target_native(
            &s,
            1,
            "race-a",
            &db_a.to_string_lossy(),
            native_a,
            Some((dev_a, ino_a)),
            false,
        );
        let db_a_c = db_a.clone();
        let db_b_c = db_b.clone();
        let mut rename_err = None;
        let res_a = target_a.open_as_after_judge(false, true, || {
            if let Err(e) = fs::rename(&db_b_c, &db_a_c) {
                rename_err = Some(e);
            }
        });
        if cfg!(windows) {
            // On Windows, holding the judged handle without FILE_SHARE_DELETE blocks replacement itself.
            assert!(rename_err.is_some(), "Windows pinned handle must block rename/replace");
            assert!(res_a.is_ok(), "original pinned target still opens cleanly when replacement is blocked");
            assert_eq!(read_journal_and_label(&db_b), ("delete".into(), "decoy-b".into()));
        } else {
            assert!(res_a.is_err(), "Unix must fail closed when target is replaced after judge_saved");
            assert_eq!(
                read_journal_and_label(&db_a),
                ("delete".into(), "decoy-b".into()),
                "decoy DB must never receive PRAGMA journal_mode=WAL"
            );
        }

        // Case B: rename `db_a` aside (not unlinked) and move `db_b` into `db_a`'s pathname.
        let db_c = dir.path().join("case_b.sqlite");
        let db_c_aside = dir.path().join("case_b_aside.sqlite");
        let db_d = dir.path().join("case_b_decoy.sqlite");
        seed_delete_mode_db(&db_c, "real-c");
        seed_delete_mode_db(&db_d, "decoy-d");
        let native_c = fs::canonicalize(&db_c).unwrap();
        let (dev_c, ino_c, _) = crate::storage::platform_win::file_identity_path(&native_c, false).unwrap();
        let target_c = Target::saved_target_native(
            &s,
            2,
            "race-b",
            &db_c.to_string_lossy(),
            native_c,
            Some((dev_c, ino_c)),
            false,
        );
        let db_c_1 = db_c.clone();
        let db_c_aside_1 = db_c_aside.clone();
        let db_d_1 = db_d.clone();
        let mut aside_err = None;
        let res_c = target_c.open_as_after_judge(false, true, || {
            if let Err(e) = fs::rename(&db_c_1, &db_c_aside_1) {
                aside_err = Some(e);
            } else {
                let _ = fs::rename(&db_d_1, &db_c_1);
            }
        });
        if cfg!(windows) {
            assert!(aside_err.is_some(), "Windows pinned handle must block rename-aside");
            assert!(res_c.is_ok());
            assert_eq!(read_journal_and_label(&db_d), ("delete".into(), "decoy-d".into()));
        } else {
            assert!(res_c.is_err(), "Unix must fail closed when target is renamed aside and replaced");
            assert_eq!(
                read_journal_and_label(&db_c),
                ("delete".into(), "decoy-d".into()),
                "replacement decoy must never receive PRAGMA journal_mode=WAL"
            );
            assert_eq!(
                read_journal_and_label(&db_c_aside),
                ("delete".into(), "real-c".into()),
                "renamed-aside original must not be mutated once binding failed"
            );
        }
    }

    #[test]
    fn concurrent_replacement_storm_never_writes_or_switches_wal_on_decoy() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let dir = tempfile::tempdir().unwrap();
        let ppm_home = dir.path().join("ppm");
        fs::create_dir_all(&ppm_home).unwrap();
        let s = crate::test_server(&ppm_home);

        let slot = dir.path().join("slot.sqlite");
        let aside = dir.path().join("slot_orig.sqlite");
        let decoy = dir.path().join("decoy.sqlite");
        seed_delete_mode_db(&slot, "real");
        seed_delete_mode_db(&decoy, "decoy");
        let native = fs::canonicalize(&slot).unwrap();
        let (dev, ino, _) = crate::storage::platform_win::file_identity_path(&native, false).unwrap();

        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = stop.clone();
        let slot_bg = slot.clone();
        let aside_bg = aside.clone();
        let decoy_bg = decoy.clone();
        let swapper = std::thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                if fs::rename(&slot_bg, &aside_bg).is_ok() {
                    let _ = fs::rename(&decoy_bg, &slot_bg);
                    std::thread::yield_now();
                    if fs::rename(&slot_bg, &decoy_bg).is_ok() {
                        let _ = fs::rename(&aside_bg, &slot_bg);
                    }
                }
            }
        });

        for _ in 0..40 {
            let target = Target::saved_target_native(
                &s,
                3,
                "storm",
                &slot.to_string_lossy(),
                native.clone(),
                Some((dev, ino)),
                false,
            );
            if let Ok(db) = target.open_as(false, true) {
                let _ = db.execute("UPDATE items SET label = 'written' WHERE id = 1", []);
            }
        }
        stop.store(true, Ordering::Relaxed);
        swapper.join().unwrap();

        // Whichever path currently holds decoy must still be in DELETE journal mode with 'decoy'.
        let decoy_path = if decoy.exists() { &decoy } else { &slot };
        let (mode, label) = read_journal_and_label(decoy_path);
        assert_eq!(label, "decoy", "decoy DB must never receive a write during concurrent replacement");
        assert_eq!(mode, "delete", "decoy DB must never receive PRAGMA journal_mode=WAL");
    }

    #[cfg(windows)]
    #[test]
    fn windows_pinned_handle_blocks_delete_and_rename_while_allowing_sqlite_open() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("pin.sqlite");
        seed_delete_mode_db(&db_path, "pinned");
        let native = fs::canonicalize(&db_path).unwrap();
        let held = open_saved_pinned(&native).unwrap();

        // While `held` is open without FILE_SHARE_DELETE, rename and delete MUST fail.
        assert!(fs::rename(&db_path, dir.path().join("moved.sqlite")).is_err());
        assert!(fs::remove_file(&db_path).is_err());

        // Exact native path matches canonical path without lossy conversion.
        assert_eq!(windows_final_path_exact_native(&held).unwrap(), native);

        // SQLite still opens the pinned DB read-write while `held` pins it.
        let db = Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_WRITE).unwrap();
        let label: String = db.query_row("SELECT label FROM items WHERE id=1", [], |r| r.get(0)).unwrap();
        assert_eq!(label, "pinned");
        drop(db);
        drop(held);
    }

    #[cfg(all(unix, ppm_bundled_sqlite))]
    #[test]
    fn unix_sqlite_fd_identity_matches_opened_file_and_distinguishes_siblings() {
        assert!(
            is_verified_audited_sqlite(),
            "bundled Unix build must link the exact audited SQLite amalgamation"
        );
        let dir = tempfile::tempdir().unwrap();
        let db_a = dir.path().join("a.sqlite");
        let db_b = dir.path().join("b.sqlite");
        let empty = dir.path().join("empty.sqlite");
        seed_delete_mode_db(&db_a, "a");
        seed_delete_mode_db(&db_b, "b");
        fs::write(&empty, b"").unwrap();

        let (dev_a, ino_a, _) = crate::storage::platform_win::file_identity_path(&db_a, false).unwrap();
        let (dev_b, ino_b, _) = crate::storage::platform_win::file_identity_path(&db_b, false).unwrap();
        let (dev_e, ino_e, _) = crate::storage::platform_win::file_identity_path(&empty, false).unwrap();
        assert_ne!((dev_a, ino_a), (dev_b, ino_b));

        let conn_a = Connection::open_with_flags(&db_a, OpenFlags::SQLITE_OPEN_READ_WRITE).unwrap();
        let conn_b = Connection::open_with_flags(&db_b, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let conn_e = Connection::open_with_flags(&empty, OpenFlags::SQLITE_OPEN_READ_WRITE).unwrap();
        let (got_dev_a, got_ino_a, nlink_a) = unix_sqlite_fd_identity(&conn_a, None).unwrap();
        let (got_dev_b, got_ino_b, nlink_b) = unix_sqlite_fd_identity(&conn_b, None).unwrap();
        let (got_dev_e, got_ino_e, nlink_e) = unix_sqlite_fd_identity(&conn_e, None).unwrap();
        assert_eq!((got_dev_a, got_ino_a), (dev_a, ino_a));
        assert_eq!((got_dev_b, got_ino_b), (dev_b, ino_b));
        assert_eq!((got_dev_e, got_ino_e), (dev_e, ino_e));
        assert!(nlink_a >= 1 && nlink_b >= 1 && nlink_e >= 1);
        assert_eq!(unix_sqlite_has_moved(&conn_a).unwrap(), false);

        // In-memory connections have no Unix file descriptor and must fail closed.
        let mem = Connection::open_in_memory().unwrap();
        assert!(unix_sqlite_fd_identity(&mem, None).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn unix_transient_swap_restored_before_post_open_check_is_rejected_by_sqlite_fd_identity() {
        let dir = tempfile::tempdir().unwrap();
        let ppm_home = dir.path().join("ppm");
        fs::create_dir_all(&ppm_home).unwrap();
        let s = crate::test_server(&ppm_home);

        // The swap below opens `slot` itself with the NOFOLLOW flags of a pinned open, which name the native (real)
        // path in production; through macOS's linked temp folder SQLite would refuse it before any swap happened.
        let base = fs::canonicalize(dir.path()).unwrap();
        let slot = base.join("slot.sqlite");
        let aside = base.join("slot_aside.sqlite");
        let decoy = base.join("decoy.sqlite");
        seed_delete_mode_db(&slot, "real");
        seed_delete_mode_db(&decoy, "decoy");
        let native = fs::canonicalize(&slot).unwrap();
        let (dev, ino, _) = crate::storage::platform_win::file_identity_path(&native, false).unwrap();

        // Positive control first: an unswapped open succeeds and reads `"real"` (ensuring
        // `unix_sqlite_fd_identity` actually passes on genuine opens rather than always failing).
        let target = Target::saved_target_native(
            &s,
            7,
            "transient",
            &slot.to_string_lossy(),
            native.clone(),
            Some((dev, ino)),
            false,
        );
        let ok_db = target.open_as(true, true).expect("unswapped pinned open must succeed");
        let ok_label: String = ok_db
            .query_row("SELECT label FROM items WHERE id=1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ok_label, "real");
        drop(ok_db);

        // Simulate a local adversary who swaps `decoy` into `slot` only while SQLite opens `slot`,
        // then restores `real` back to `slot` BEFORE the post-open checks run:
        // - `held` fd still points to `real` at `slot`
        // - `stat(slot)` sees `real`
        // - `db.path()` equals `slot`
        // Only inspecting SQLite's own file descriptor catches that SQLite opened `decoy`.
        let slot_swap = slot.clone();
        let aside_swap = aside.clone();
        let decoy_swap = decoy.clone();
        let res = target.open_as_with_sqlite_opener(false, true, |_open_path, flags| {
            fs::rename(&slot_swap, &aside_swap).unwrap();
            fs::rename(&decoy_swap, &slot_swap).unwrap();
            let db = Connection::open_with_flags(&slot_swap, flags)?;
            fs::rename(&slot_swap, &decoy_swap).unwrap();
            fs::rename(&aside_swap, &slot_swap).unwrap();
            Ok(db)
        });
        assert!(
            res.is_err(),
            "post-open SQLite fd identity check must reject a transiently swapped decoy even when path & held handle match"
        );
        assert_eq!(
            read_journal_and_label(&decoy),
            ("delete".into(), "decoy".into()),
            "decoy DB must never receive PRAGMA journal_mode=WAL"
        );
        assert_eq!(
            read_journal_and_label(&slot),
            ("delete".into(), "real".into()),
            "original DB must remain untouched when open fails closed"
        );

        // Also cover the non-pinned `descriptor_path(file)` door on Unix (positive control + swap).
        let target_unpinned = Target::saved_target(&s, 8, "transient-unpinned", &slot.to_string_lossy(), false);
        let ok_unpinned = target_unpinned.open_as(true, true).expect("unswapped non-pinned open must succeed");
        let ok_unpinned_label: String = ok_unpinned
            .query_row("SELECT label FROM items WHERE id=1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ok_unpinned_label, "real");
        drop(ok_unpinned);
        let slot_swap2 = slot.clone();
        let aside_swap2 = aside.clone();
        let decoy_swap2 = decoy.clone();
        let res_unpinned = target_unpinned.open_as_with_sqlite_opener(false, true, |_open_path, flags| {
            fs::rename(&slot_swap2, &aside_swap2).unwrap();
            fs::rename(&decoy_swap2, &slot_swap2).unwrap();
            let db = Connection::open_with_flags(&slot_swap2, flags)?;
            fs::rename(&slot_swap2, &decoy_swap2).unwrap();
            fs::rename(&aside_swap2, &slot_swap2).unwrap();
            Ok(db)
        });
        assert!(
            res_unpinned.is_err(),
            "non-pinned Unix SQLite open must also reject a transiently swapped decoy"
        );
        assert_eq!(
            read_journal_and_label(&decoy),
            ("delete".into(), "decoy".into()),
            "decoy DB must never receive PRAGMA journal_mode=WAL on non-pinned door"
        );
    }
}
