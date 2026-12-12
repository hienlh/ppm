use crate::api::{bad, Failure};
use axum::http::StatusCode;
#[cfg(unix)]
use rustix::fs::{self, Mode, OFlags};
#[cfg(target_os = "linux")]
use rustix::fs::ResolveFlags;
#[cfg(unix)]
use std::os::{fd::AsRawFd, unix::fs::MetadataExt};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Read},
    path::{Component, Path, PathBuf},
};

type Result<T> = std::result::Result<T, Failure>;

fn forbidden(name: &str) -> Failure {
    Failure(StatusCode::FORBIDDEN, format!("Access denied: {name}"))
}

pub(crate) fn denied_part(name: &OsStr) -> bool {
    const DENIED: [&str; 5] = [
        ".ppm",
        ".ppm-rs",
        ".ppm-backups",
        ".ppm-rs-backups",
        ".cloudflared",
    ];
    #[cfg(windows)]
    {
        name.to_str()
            .is_some_and(|s| DENIED.iter().any(|v| s.eq_ignore_ascii_case(v)))
    }
    #[cfg(not(windows))]
    {
        DENIED.iter().any(|v| name == OsStr::new(v))
    }
}

/// A card file's view copy that cannot be opened: missing is a 404, anything else (a link on the way, not a
/// regular file) is refused.
fn view_error(e: io::Error, name: &str) -> Failure {
    if e.kind() == io::ErrorKind::NotFound {
        io_error(e, name)
    } else {
        forbidden(name)
    }
}

fn io_error(e: io::Error, name: &str) -> Failure {
    let code = match e.kind() {
        io::ErrorKind::NotFound => StatusCode::NOT_FOUND,
        io::ErrorKind::PermissionDenied => StatusCode::FORBIDDEN,
        io::ErrorKind::AlreadyExists => StatusCode::CONFLICT,
        _ => StatusCode::BAD_REQUEST,
    };
    let message = if code == StatusCode::NOT_FOUND {
        format!("File not found: {name}")
    } else {
        e.to_string()
    };
    Failure(code, message)
}

/// Strips a Windows extended-length prefix (`\\?\UNC\server\share` -> `\\server\share`,
/// `\\?\C:\foo` -> `C:\foo`). No-op on plain paths.
#[allow(dead_code)]
pub(crate) fn strip_windows_verbatim(raw: &str) -> String {
    crate::platform::strip_windows_verbatim(raw)
}

/// True when a single path segment names a Windows reserved DOS device (`CON`, `PRN`, `AUX`,
/// `NUL`, `COM1`..=`COM9`, `COM¹`..=`COM³`, `LPT1`..=`LPT9`, `LPT¹`..=`LPT³`),
/// case-insensitively, including with any extension (`CON.txt`, `COM¹.txt`), spaces before `.`/`:`
/// (`CON .txt`), NTFS alternate data stream (`CON:stream`), or trailing dots/spaces (`NUL. `).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn is_windows_reserved_name(component: &str) -> bool {
    crate::platform::is_windows_reserved_device_name(component)
}

/// Refuses any path containing a Windows reserved DOS device name segment with HTTP 400.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn check_windows_reserved_path(path: &str) -> Result<()> {
    for seg in path.split(['/', '\\']) {
        if !seg.is_empty() && is_windows_reserved_name(seg) {
            return Err(bad(format!("Invalid reserved Windows filename: {seg}")));
        }
    }
    Ok(())
}

/// Case-insensitive, component-wise containment check for Windows paths.
/// Rejects prefix collisions (`C:\proj` vs `C:\proj2`), `..` segments, and UNC/drive cross-matches.
#[allow(dead_code)]
pub(crate) fn windows_path_within_root(real: &str, root: &str) -> bool {
    let norm = |s: &str| -> Option<Vec<String>> {
        let stripped = strip_windows_verbatim(s);
        let trimmed = stripped.trim_end_matches(['\\', '/']);
        let parts: Vec<String> = trimmed
            .split(['\\', '/'])
            .filter(|p| !p.is_empty())
            .map(|p| p.to_ascii_lowercase())
            .collect();
        if parts.is_empty() || parts.iter().any(|p| p == "..") {
            return None;
        }
        let is_unc = stripped.starts_with(r"\\");
        let mut keyed = Vec::with_capacity(parts.len() + 1);
        keyed.push(if is_unc { r"\\unc".into() } else { "local".into() });
        keyed.extend(parts);
        Some(keyed)
    };
    let (Some(r), Some(b)) = (norm(real), norm(root)) else {
        return false;
    };
    r.len() >= b.len() && r[..b.len()] == b[..]
}

// ---- Linux implementation (byte-for-byte original openat2 / renameat_with / /proc/self/fd behavior)

#[cfg(target_os = "linux")]
fn opened(parent: &File, path: &Path, flags: OFlags, name: &str) -> Result<File> {
    fs::openat2(
        parent,
        path,
        flags | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
        ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS,
    )
    .map(File::from)
    .map_err(|err| io_error(err.into(), name))
}

#[cfg(target_os = "linux")]
pub struct Project {
    root: File,
    pub path: PathBuf,
    private: PathBuf,
    protected: std::sync::Arc<crate::protected::Protected>,
    project_scope: bool,
    confine_targets: bool,
}

#[cfg(target_os = "linux")]
impl Project {
    pub fn open(
        path: PathBuf,
        private: &Path,
        name: &str,
        protected: std::sync::Arc<crate::protected::Protected>,
    ) -> Result<Self> {
        if !path.is_absolute()
            || path.starts_with(private)
            || path
                .components()
                .any(|p| denied_part(p.as_os_str()) || p == Component::ParentDir)
        {
            return Err(forbidden(name));
        }
        let slash = File::open("/").map_err(|e| io_error(e, name))?;
        let rel = path.strip_prefix("/").map_err(|_| forbidden(name))?;
        let root = opened(
            &slash,
            if rel.as_os_str().is_empty() {
                Path::new(".")
            } else {
                rel
            },
            OFlags::DIRECTORY | OFlags::RDONLY,
            name,
        )?;
        Ok(Self {
            root,
            path,
            private: private.into(),
            protected,
            project_scope: true,
            confine_targets: false,
        })
    }
    pub fn system(
        private: &Path,
        guard: std::sync::Arc<crate::protected::Protected>,
    ) -> Result<Self> {
        let mut root = Self::open(PathBuf::from("/"), private, "/", guard)?;
        root.project_scope = false;
        Ok(root)
    }
    pub(super) fn relative(&self, name: &str) -> Result<PathBuf> {
        let p = Path::new(name);
        let p = if p.is_absolute() {
            p.strip_prefix(&self.path).map_err(|_| forbidden(name))?
        } else {
            p
        };
        if self.path.join(p).starts_with(&self.private)
            || p.components().any(|c| {
                c == Component::ParentDir
                    || denied_part(c.as_os_str())
                    || (self.project_scope
                        && matches!(c.as_os_str().to_str(), Some(".git" | "node_modules")))
            })
        {
            return Err(forbidden(name));
        }
        Ok(if p.as_os_str().is_empty() {
            PathBuf::from(".")
        } else {
            p.to_owned()
        })
    }
    // Resolve through an O_PATH descriptor before opening the verified object for I/O.
    fn followed(&self, parent: &File, path: &Path, flags: OFlags, name: &str) -> Result<File> {
        let fd = fs::openat2(
            parent,
            path,
            OFlags::PATH | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::NO_MAGICLINKS,
        )
        .map_err(|e| io_error(e.into(), name))?;
        let pinned = File::from(fd);
        let handle = descriptor_path(&pinned);
        let real = std::fs::read_link(&handle).map_err(|e| io_error(e, name))?;
        let meta = pinned.metadata().map_err(|e| io_error(e, name))?;
        if self.confine_targets && !real.starts_with(&self.path) {
            return Err(Failure(StatusCode::FORBIDDEN, "outside the project".into()));
        }
        if real.starts_with(&self.private)
            || real.components().any(|c| denied_part(c.as_os_str()))
            || self.protected.refuses(&meta).map_err(|_| forbidden(name))?
            || !(meta.is_file() || meta.is_dir())
        {
            return Err(forbidden(name));
        }
        fs::open(
            &handle,
            flags | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::empty(),
        )
        .map(File::from)
        .map_err(|e| io_error(e.into(), name))
    }
    pub fn confined(mut self) -> Self {
        self.confine_targets = true;
        self
    }
    /// The card file view copy `name` spells, on the system root only (`card_view.rs`).
    pub(crate) fn card_view(&self, name: &str) -> Option<super::card_view::CardView> {
        (!self.project_scope).then(|| super::card_view::card_view(&self.private, name)).flatten()
    }
    pub fn file(&self, name: &str) -> Result<File> {
        if let Some(view) = self.card_view(name) {
            let f = view.file().map_err(|e| view_error(e, name))?;
            let meta = f.metadata().map_err(|e| io_error(e, name))?;
            if self.protected.refuses(&meta).map_err(|_| forbidden(name))? {
                return Err(forbidden(name));
            }
            return Ok(f);
        }
        let f = self.followed(&self.root, &self.relative(name)?, OFlags::RDONLY, name)?;
        let meta = f.metadata().map_err(|e| io_error(e, name))?;
        if meta.is_dir() {
            return Err(bad("Cannot read a directory"));
        }
        if !meta.is_file() || self.protected.refuses(&meta).map_err(|_| forbidden(name))? {
            return Err(forbidden(name));
        }
        Ok(f)
    }
    pub fn bytes(&self, name: &str) -> Result<Vec<u8>> {
        let mut buf = Vec::new();
        const LIMIT: u64 = 50 * 1024 * 1024;
        self.file(name)?
            .take(LIMIT + 1)
            .read_to_end(&mut buf)
            .map_err(|e| io_error(e, name))?;
        if buf.len() as u64 > LIMIT {
            return Err(Failure(
                StatusCode::PAYLOAD_TOO_LARGE,
                "File too large (>50MB)".into(),
            ));
        }
        Ok(buf)
    }
    pub fn directory(&self, name: &str) -> Result<File> {
        self.followed(
            &self.root,
            &self.relative(name)?,
            OFlags::DIRECTORY | OFlags::RDONLY,
            name,
        )
    }
    pub fn visible(&self, rel: &Path) -> bool {
        !self.path.join(rel).starts_with(&self.private)
            && !rel.components().any(|c| denied_part(c.as_os_str()))
    }
    pub(super) fn entry(&self, name: &str) -> Result<(File, PathBuf, std::fs::Metadata)> {
        let rel = self.relative(name)?;
        let (dir, leaf) = if rel == Path::new(".") {
            (self.directory("")?, OsString::from("."))
        } else {
            self.parent(name, false)?
        };
        let path = descriptor_path(&dir).join(leaf);
        let m = std::fs::symlink_metadata(&path).map_err(|e| io_error(e, name))?;
        if self.protected.refuses(&m).map_err(|_| forbidden(name))? {
            return Err(forbidden(name));
        }
        Ok((dir, path, m))
    }
    pub(super) fn parent(&self, name: &str, create: bool) -> Result<(File, OsString)> {
        let p = self.relative(name)?;
        let leaf = p.file_name().ok_or_else(|| forbidden(name))?.to_owned();
        let mut dir = self.root.try_clone().map_err(|e| io_error(e, name))?;
        for part in p.parent().into_iter().flat_map(Path::components) {
            let Component::Normal(part) = part else {
                continue;
            };
            if create {
                match fs::mkdirat(&dir, part, Mode::from_raw_mode(0o755)) {
                    Ok(()) | Err(rustix::io::Errno::EXIST) => (),
                    Err(e) => return Err(io_error(e.into(), name)),
                }
            }
            dir = self.followed(
                &dir,
                Path::new(part),
                OFlags::DIRECTORY | OFlags::RDONLY,
                name,
            )?;
        }
        Ok((dir, leaf))
    }
    pub fn create(&self, name: &str, directory: bool) -> Result<()> {
        let (parent, leaf) = self.parent(name, true)?;
        let res = if directory {
            fs::mkdirat(&parent, &leaf, Mode::from_raw_mode(0o755))
        } else {
            fs::openat(
                &parent,
                &leaf,
                OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::CLOEXEC,
                Mode::from_raw_mode(0o644),
            )
            .map(drop)
        };
        match res {
            Err(rustix::io::Errno::EXIST) => Err(bad(format!("Already exists: {name}"))),
            other => other.map_err(|e| io_error(e.into(), name)),
        }
    }
    pub fn write(&self, name: &str, mut content: impl Read) -> Result<()> {
        if let Some(view) = self.card_view(name) {
            return view
                .replace(content, |f| self.protected.refuses(&f.metadata()?))
                .map_err(|e| view_error(e, name));
        }
        let (parent, leaf) = self.parent(name, true)?;
        let is_link = fs::statat(&parent, &leaf, fs::AtFlags::SYMLINK_NOFOLLOW)
            .is_ok_and(|st| fs::FileType::from_raw_mode(st.st_mode) == fs::FileType::Symlink);
        let existing = match self.followed(&parent, Path::new(&leaf), OFlags::WRONLY, name) {
            Ok(mut f) => {
                let meta = f.metadata().map_err(|e| io_error(e, name))?;
                if !meta.is_file() || self.protected.refuses(&meta).map_err(|_| forbidden(name))? {
                    return Err(forbidden(name));
                }
                if is_link || meta.nlink() > 1 {
                    // Write the verified descriptor so all ordinary links retain their inode.
                    let mut stage = tempfile::tempfile().map_err(|e| io_error(e, name))?;
                    io::copy(&mut content, &mut stage).map_err(|e| io_error(e, name))?;
                    std::io::Seek::rewind(&mut stage).map_err(|e| io_error(e, name))?;
                    if self.protected.refuses(&meta).map_err(|_| forbidden(name))? {
                        return Err(forbidden(name));
                    }
                    f.set_len(0).map_err(|e| io_error(e, name))?;
                    io::copy(&mut stage, &mut f).map_err(|e| io_error(e, name))?;
                    return Ok(());
                }
                Some(meta.permissions())
            }
            Err(Failure(StatusCode::NOT_FOUND, _)) if !is_link => None,
            Err(e) => return Err(e),
        };
        let dir = descriptor_path(&parent);
        let mut tmp = tempfile::NamedTempFile::new_in(&dir).map_err(|e| io_error(e, name))?;
        io::copy(&mut content, &mut tmp).map_err(|e| io_error(e, name))?;
        if let Some(mode) = existing {
            tmp.as_file()
                .set_permissions(mode)
                .map_err(|e| io_error(e, name))?;
        }
        tmp.persist(dir.join(leaf))
            .map_err(|e| io_error(e.error, name))?;
        Ok(())
    }
    fn source(&self, name: &str) -> Result<(File, OsString)> {
        let checked = (|| {
            let pair = self.parent(name, false)?;
            fs::statat(&pair.0, &pair.1, fs::AtFlags::SYMLINK_NOFOLLOW)
                .map_err(|e| io_error(e.into(), name))?;
            Ok(pair)
        })();
        checked.map_err(|e: Failure| {
            if e.0 == StatusCode::NOT_FOUND {
                Failure(e.0, format!("Not found: {name}"))
            } else {
                e
            }
        })
    }
    fn check_destination(&self, from: &str, to: &str) -> Result<()> {
        let src = self.relative(from)?;
        let dst = self.relative(to)?;
        if self.private.starts_with(self.path.join(&src)) {
            return Err(forbidden(from));
        }
        if src != dst && dst.starts_with(&src) {
            return Err(bad(format!(
                "Cannot place {} inside itself",
                self.path.join(src).display()
            )));
        }
        Ok(())
    }
    pub fn copy(&self, from: &str, to: &str) -> Result<()> {
        self.source(from)?;
        self.check_destination(from, to)?;
        let (dst, leaf) = self.parent(to, true)?;
        let dst_dir = descriptor_path(&dst);
        if std::fs::symlink_metadata(dst_dir.join(&leaf)).is_ok() {
            return Err(bad(format!("Already exists: {to}")));
        }
        let stage = tempfile::tempdir_in(&dst_dir).map_err(|e| io_error(e, to))?;
        let item = stage.path().join("entry");
        self.copy_into(&self.relative(from)?, &item)?;
        fs::renameat_with(fs::CWD, &item, &dst, &leaf, fs::RenameFlags::NOREPLACE).map_err(|e| {
            if e == rustix::io::Errno::EXIST {
                bad(format!("Already exists: {to}"))
            } else {
                io_error(e.into(), to)
            }
        })
    }
    fn copy_into(&self, rel: &Path, dst: &Path) -> Result<()> {
        let name = rel.to_string_lossy();
        let (parent, leaf) = self.parent(&name, false)?;
        let stat = fs::statat(&parent, &leaf, fs::AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|e| io_error(e.into(), &name))?;
        let copied = match fs::FileType::from_raw_mode(stat.st_mode) {
            fs::FileType::Symlink => {
                let target = std::fs::read_link(descriptor_path(&parent).join(leaf))
                    .map_err(|e| io_error(e, &name))?;
                std::os::unix::fs::symlink(target, dst)
            }
            fs::FileType::Directory => {
                let dir = self.directory(&name)?;
                std::fs::create_dir(dst).map_err(|e| io_error(e, &name))?;
                for entry in
                    std::fs::read_dir(descriptor_path(&dir)).map_err(|e| io_error(e, &name))?
                {
                    let child = entry.map_err(|e| io_error(e, &name))?.file_name();
                    self.copy_into(&rel.join(&child), &dst.join(child))?;
                }
                std::fs::set_permissions(
                    dst,
                    dir.metadata()
                        .map_err(|e| io_error(e, &name))?
                        .permissions(),
                )
            }
            fs::FileType::RegularFile => {
                let mut src = self.file(&name)?;
                let mut file = File::create_new(dst).map_err(|e| io_error(e, &name))?;
                io::copy(&mut src, &mut file).map_err(|e| io_error(e, &name))?;
                file.set_permissions(
                    src.metadata()
                        .map_err(|e| io_error(e, &name))?
                        .permissions(),
                )
            }
            _ => return Err(forbidden(&name)),
        };
        copied.map_err(|e| io_error(e, &name))
    }
    pub(crate) fn replace_reviewed_file(&self, name: &str, bytes: Option<&[u8]>) -> Result<()> {
        use std::io::Write;
        let (parent, leaf) = self.parent(name, bytes.is_some())?;
        let entry = descriptor_path(&parent).join(&leaf);
        match std::fs::symlink_metadata(&entry) {
            Ok(meta) if meta.is_symlink() => {
                return Err(bad("This is a symbolic link, so it can only be reverted by hand."))
            }
            Ok(meta) if !meta.is_file() || self.protected.refuses(&meta).map_err(|_| forbidden(name))? => {
                return Err(forbidden(name))
            }
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(io_error(e, name)),
            _ => {}
        }
        if let Some(content) = bytes {
            let mut tmp =
                tempfile::NamedTempFile::new_in(descriptor_path(&parent)).map_err(|e| io_error(e, name))?;
            tmp.write_all(content).map_err(|e| io_error(e, name))?;
            if let Ok(meta) = std::fs::symlink_metadata(&entry) {
                tmp.as_file()
                    .set_permissions(meta.permissions())
                    .map_err(|e| io_error(e, name))?;
            }
            tmp.persist(entry).map_err(|e| io_error(e.error, name))?;
        } else if let Err(e) = std::fs::remove_file(entry) {
            if e.kind() != io::ErrorKind::NotFound {
                return Err(io_error(e, name));
            }
        }
        Ok(())
    }

    pub fn remove(&self, name: &str) -> Result<()> {
        let (dir, leaf) = self.source(name)?;
        let rel = self.relative(name)?;
        self.check_tree(&rel)?;
        let entry = descriptor_path(&dir).join(leaf);
        let meta = std::fs::symlink_metadata(&entry).map_err(|e| io_error(e, name))?;
        if meta.is_dir() {
            std::fs::remove_dir_all(entry)
        } else {
            std::fs::remove_file(entry)
        }
        .map_err(|e| io_error(e, name))
    }
    pub(super) fn check_tree(&self, rel: &Path) -> Result<()> {
        let mut pending = vec![rel.to_owned()];
        while let Some(path) = pending.pop() {
            let name = path.to_string_lossy();
            let (parent, leaf) = self.parent(&name, false)?;
            if self.private.starts_with(self.path.join(&path)) {
                return Err(forbidden(&name));
            }
            let meta = std::fs::symlink_metadata(descriptor_path(&parent).join(leaf))
                .map_err(|e| io_error(e, &name))?;
            if self
                .protected
                .refuses(&meta)
                .map_err(|_| forbidden(&name))?
            {
                return Err(forbidden(&name));
            }
            if meta.is_dir() {
                let dir = self.directory(&name)?;
                for item in
                    std::fs::read_dir(descriptor_path(&dir)).map_err(|e| io_error(e, &name))?
                {
                    let entry = item.map_err(|e| io_error(e, &name))?;
                    let child = path.join(entry.file_name());
                    if !self.visible(&child) {
                        return Err(forbidden(&child.to_string_lossy()));
                    }
                    pending.push(child);
                }
            }
        }
        Ok(())
    }
    pub fn rename(&self, from: &str, to: &str) -> Result<()> {
        let (src, src_name) = self.source(from)?;
        self.check_tree(&self.relative(from)?)?;
        self.check_destination(from, to)?;
        let (dst, dst_name) = self.parent(to, true)?;
        fs::renameat_with(src, src_name, dst, dst_name, fs::RenameFlags::NOREPLACE).map_err(|e| {
            if e == rustix::io::Errno::EXIST {
                bad(format!("Already exists: {to}"))
            } else {
                io_error(e.into(), from)
            }
        })
    }
}

#[cfg(target_os = "linux")]
pub fn descriptor_path(f: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", f.as_raw_fd()))
}

// ---- Non-Linux Unix implementation (macOS: openat + F_GETPATH + O_NOFOLLOW + renameatx_np;
//      other Unix: openat + O_NOFOLLOW + canonicalize/dev-ino verification)

#[cfg(all(unix, not(target_os = "linux")))]
fn fd_real_path_unix(fd: &File, fallback_candidate: Option<&Path>) -> io::Result<PathBuf> {
    let meta = fd.metadata()?;
    if meta.nlink() == 0 {
        return Err(io::Error::new(io::ErrorKind::NotFound, "unlinked descriptor"));
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStringExt;
        let _ = fallback_candidate;
        let cstr = rustix::fs::getpath(fd).map_err(io::Error::from)?;
        Ok(PathBuf::from(OsString::from_vec(cstr.into_bytes())))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let candidate = fallback_candidate
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing candidate path"))?;
        let post = std::fs::canonicalize(candidate)?;
        let post_meta = std::fs::metadata(&post)?;
        if meta.dev() != post_meta.dev() || meta.ino() != post_meta.ino() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "path changed during open",
            ));
        }
        Ok(post)
    }
}

#[cfg(all(unix, not(target_os = "linux")))]
fn opened_no_symlinks(parent: &File, path: &Path, flags: OFlags, name: &str) -> Result<File> {
    let parts: Vec<&OsStr> = path
        .components()
        .filter_map(|c| match c {
            Component::CurDir => None,
            Component::Normal(p) => Some(Ok(p)),
            _ => Some(Err(forbidden(name))),
        })
        .collect::<Result<Vec<_>>>()?;
    if parts.is_empty() {
        return fs::openat(
            parent,
            ".",
            flags | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::empty(),
        )
        .map(File::from)
        .map_err(|e| io_error(e.into(), name));
    }
    let mut cur = parent.try_clone().map_err(|e| io_error(e, name))?;
    for (idx, part) in parts.iter().enumerate() {
        let is_last = idx + 1 == parts.len();
        let step_flags = if is_last {
            flags | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK
        } else {
            OFlags::DIRECTORY | OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC
        };
        cur = fs::openat(&cur, *part, step_flags, Mode::empty())
            .map(File::from)
            .map_err(|e| io_error(e.into(), name))?;
    }
    Ok(cur)
}

#[cfg(target_os = "macos")]
fn renameat_noreplace_unix(
    src_dir: &File,
    src_name: &OsStr,
    dst_dir: &File,
    dst_name: &OsStr,
) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    const RENAME_EXCL: std::ffi::c_uint = 0x0000_0004;
    extern "C" {
        fn renameatx_np(
            fromfd: std::ffi::c_int,
            from: *const std::ffi::c_char,
            tofd: std::ffi::c_int,
            to: *const std::ffi::c_char,
            flags: std::ffi::c_uint,
        ) -> std::ffi::c_int;
    }
    let from_c = CString::new(src_name.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in path"))?;
    let to_c = CString::new(dst_name.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in path"))?;
    let rc = unsafe {
        renameatx_np(
            src_dir.as_raw_fd(),
            from_c.as_ptr(),
            dst_dir.as_raw_fd(),
            to_c.as_ptr(),
            RENAME_EXCL,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(all(unix, not(target_os = "linux"), not(target_os = "macos")))]
fn renameat_noreplace_unix(
    src_dir: &File,
    src_name: &OsStr,
    dst_dir: &File,
    dst_name: &OsStr,
) -> io::Result<()> {
    match fs::statat(dst_dir, dst_name, fs::AtFlags::SYMLINK_NOFOLLOW) {
        Ok(_) => return Err(io::Error::new(io::ErrorKind::AlreadyExists, "Already exists")),
        Err(rustix::io::Errno::NOENT) => {}
        Err(e) => return Err(e.into()),
    }
    fs::renameat(src_dir, src_name, dst_dir, dst_name).map_err(Into::into)
}

#[cfg(all(unix, not(target_os = "linux")))]
pub struct Project {
    root: File,
    pub path: PathBuf,
    canonical: PathBuf,
    private: PathBuf,
    private_canonical: PathBuf,
    protected: std::sync::Arc<crate::protected::Protected>,
    project_scope: bool,
    confine_targets: bool,
}

#[cfg(all(unix, not(target_os = "linux")))]
impl Project {
    fn is_private(&self, p: &Path) -> bool {
        p.starts_with(&self.private) || p.starts_with(&self.private_canonical)
    }

    pub fn open(
        path: PathBuf,
        private: &Path,
        name: &str,
        protected: std::sync::Arc<crate::protected::Protected>,
    ) -> Result<Self> {
        let private_canonical = std::fs::canonicalize(private).unwrap_or_else(|_| private.into());
        if !path.is_absolute()
            || path.starts_with(private)
            || path.starts_with(&private_canonical)
            || path
                .components()
                .any(|p| denied_part(p.as_os_str()) || p == Component::ParentDir)
        {
            return Err(forbidden(name));
        }
        let rel = path.strip_prefix("/").map_err(|_| forbidden(name))?;
        // On macOS, /tmp, /var and /etc are system symlinks to /private/{tmp,var,etc}.
        // Start the O_NOFOLLOW walk at /private for those prefixes so temp-dir projects work
        // while still rejecting any symlink inside the tree.
        #[cfg(target_os = "macos")]
        let base_dir = {
            let is_darwin_root_link = matches!(
                rel.components().next(),
                Some(Component::Normal(first))
                    if first == OsStr::new("tmp")
                        || first == OsStr::new("var")
                        || first == OsStr::new("etc")
            );
            if is_darwin_root_link {
                File::open("/private").map_err(|e| io_error(e, name))?
            } else {
                File::open("/").map_err(|e| io_error(e, name))?
            }
        };
        #[cfg(not(target_os = "macos"))]
        let base_dir = File::open("/").map_err(|e| io_error(e, name))?;
        let root = opened_no_symlinks(
            &base_dir,
            if rel.as_os_str().is_empty() {
                Path::new(".")
            } else {
                rel
            },
            OFlags::DIRECTORY | OFlags::RDONLY,
            name,
        )?;
        let canonical = fd_real_path_unix(&root, Some(&path)).map_err(|e| io_error(e, name))?;
        if canonical.starts_with(private)
            || canonical.starts_with(&private_canonical)
            || canonical.components().any(|c| denied_part(c.as_os_str()))
        {
            return Err(forbidden(name));
        }
        Ok(Self {
            root,
            path,
            canonical,
            private: private.into(),
            private_canonical,
            protected,
            project_scope: true,
            confine_targets: false,
        })
    }
    pub fn system(
        private: &Path,
        guard: std::sync::Arc<crate::protected::Protected>,
    ) -> Result<Self> {
        let mut root = Self::open(PathBuf::from("/"), private, "/", guard)?;
        root.project_scope = false;
        Ok(root)
    }
    pub(super) fn relative(&self, name: &str) -> Result<PathBuf> {
        let p = Path::new(name);
        let p = if p.is_absolute() {
            p.strip_prefix(&self.path)
                .or_else(|_| p.strip_prefix(&self.canonical))
                .map_err(|_| forbidden(name))?
        } else {
            p
        };
        if self.is_private(&self.path.join(p))
            || self.is_private(&self.canonical.join(p))
            || p.components().any(|c| {
                c == Component::ParentDir
                    || denied_part(c.as_os_str())
                    || (self.project_scope
                        && matches!(c.as_os_str().to_str(), Some(".git" | "node_modules")))
            })
        {
            return Err(forbidden(name));
        }
        Ok(if p.as_os_str().is_empty() {
            PathBuf::from(".")
        } else {
            p.to_owned()
        })
    }
    fn followed(&self, parent: &File, path: &Path, flags: OFlags, name: &str) -> Result<File> {
        // Verify target type via fd-relative statat before opening so FIFOs and device nodes are
        // never opened, then open strictly relative to `parent`'s fd and verify real path via
        // F_GETPATH (macOS) or canonicalize + (dev, ino) (other Unix).
        let at_flags = if flags.contains(OFlags::NOFOLLOW) {
            fs::AtFlags::SYMLINK_NOFOLLOW
        } else {
            fs::AtFlags::empty()
        };
        let st = fs::statat(parent, path, at_flags)
            .map_err(|e| io_error(e.into(), name))?;
        let ft = fs::FileType::from_raw_mode(st.st_mode);
        if !matches!(ft, fs::FileType::RegularFile | fs::FileType::Directory) {
            return Err(forbidden(name));
        }
        let file = fs::openat(
            parent,
            path,
            flags | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::empty(),
        )
        .map(File::from)
        .map_err(|e| io_error(e.into(), name))?;
        let meta = file.metadata().map_err(|e| io_error(e, name))?;
        #[cfg(target_os = "macos")]
        let real = fd_real_path_unix(&file, None).map_err(|e| io_error(e, name))?;
        #[cfg(not(target_os = "macos"))]
        let real = {
            let parent_path = descriptor_path(parent);
            let candidate = if path == Path::new(".") {
                parent_path
            } else {
                parent_path.join(path)
            };
            fd_real_path_unix(&file, Some(&candidate)).map_err(|e| io_error(e, name))?
        };
        if self.confine_targets
            && !real.starts_with(&self.canonical)
            && !real.starts_with(&self.path)
        {
            return Err(Failure(StatusCode::FORBIDDEN, "outside the project".into()));
        }
        if self.is_private(&real)
            || real.components().any(|c| denied_part(c.as_os_str()))
            || self.protected.refuses(&meta).map_err(|_| forbidden(name))?
            || !(meta.is_file() || meta.is_dir())
        {
            return Err(forbidden(name));
        }
        Ok(file)
    }
    pub fn confined(mut self) -> Self {
        self.confine_targets = true;
        self
    }
    /// The card file view copy `name` spells, on the system root only (`card_view.rs`).
    pub(crate) fn card_view(&self, name: &str) -> Option<super::card_view::CardView> {
        (!self.project_scope).then(|| super::card_view::card_view(&self.private, name)).flatten()
    }
    pub fn file(&self, name: &str) -> Result<File> {
        if let Some(view) = self.card_view(name) {
            let f = view.file().map_err(|e| view_error(e, name))?;
            let meta = f.metadata().map_err(|e| io_error(e, name))?;
            if self.protected.refuses(&meta).map_err(|_| forbidden(name))? {
                return Err(forbidden(name));
            }
            return Ok(f);
        }
        let f = self.followed(&self.root, &self.relative(name)?, OFlags::RDONLY, name)?;
        let meta = f.metadata().map_err(|e| io_error(e, name))?;
        if meta.is_dir() {
            return Err(bad("Cannot read a directory"));
        }
        if !meta.is_file() || self.protected.refuses(&meta).map_err(|_| forbidden(name))? {
            return Err(forbidden(name));
        }
        Ok(f)
    }
    pub fn bytes(&self, name: &str) -> Result<Vec<u8>> {
        let mut buf = Vec::new();
        const LIMIT: u64 = 50 * 1024 * 1024;
        self.file(name)?
            .take(LIMIT + 1)
            .read_to_end(&mut buf)
            .map_err(|e| io_error(e, name))?;
        if buf.len() as u64 > LIMIT {
            return Err(Failure(
                StatusCode::PAYLOAD_TOO_LARGE,
                "File too large (>50MB)".into(),
            ));
        }
        Ok(buf)
    }
    pub fn directory(&self, name: &str) -> Result<File> {
        self.followed(
            &self.root,
            &self.relative(name)?,
            OFlags::DIRECTORY | OFlags::RDONLY,
            name,
        )
    }
    pub fn visible(&self, rel: &Path) -> bool {
        !self.is_private(&self.path.join(rel))
            && !self.is_private(&self.canonical.join(rel))
            && !rel.components().any(|c| denied_part(c.as_os_str()))
    }
    pub(super) fn entry(&self, name: &str) -> Result<(File, PathBuf, std::fs::Metadata)> {
        let rel = self.relative(name)?;
        let (dir, leaf) = if rel == Path::new(".") {
            (self.directory("")?, OsString::from("."))
        } else {
            self.parent(name, false)?
        };
        let path = descriptor_path(&dir).join(&leaf);
        let st = fs::statat(&dir, &leaf, fs::AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|e| io_error(e.into(), name))?;
        let m = if fs::FileType::from_raw_mode(st.st_mode) == fs::FileType::Symlink {
            let m = std::fs::symlink_metadata(&path).map_err(|e| io_error(e, name))?;
            if !m.is_symlink() || m.dev() != st.st_dev as u64 || m.ino() != st.st_ino as u64 {
                return Err(forbidden(name));
            }
            m
        } else {
            let f = fs::openat(
                &dir,
                &leaf,
                OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map(File::from)
            .map_err(|e| io_error(e.into(), name))?;
            f.metadata().map_err(|e| io_error(e, name))?
        };
        if self.protected.refuses(&m).map_err(|_| forbidden(name))? {
            return Err(forbidden(name));
        }
        Ok((dir, path, m))
    }
    pub(super) fn parent(&self, name: &str, create: bool) -> Result<(File, OsString)> {
        let p = self.relative(name)?;
        let leaf = p.file_name().ok_or_else(|| forbidden(name))?.to_owned();
        let mut dir = self.root.try_clone().map_err(|e| io_error(e, name))?;
        for part in p.parent().into_iter().flat_map(Path::components) {
            let Component::Normal(part) = part else {
                continue;
            };
            if create {
                match fs::mkdirat(&dir, part, Mode::from_raw_mode(0o755)) {
                    Ok(()) | Err(rustix::io::Errno::EXIST) => (),
                    Err(e) => return Err(io_error(e.into(), name)),
                }
            }
            dir = self.followed(
                &dir,
                Path::new(part),
                OFlags::DIRECTORY | OFlags::RDONLY,
                name,
            )?;
        }
        Ok((dir, leaf))
    }
    pub fn create(&self, name: &str, directory: bool) -> Result<()> {
        let (parent, leaf) = self.parent(name, true)?;
        let res = if directory {
            fs::mkdirat(&parent, &leaf, Mode::from_raw_mode(0o755))
        } else {
            fs::openat(
                &parent,
                &leaf,
                OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::CLOEXEC,
                Mode::from_raw_mode(0o644),
            )
            .map(drop)
        };
        match res {
            Err(rustix::io::Errno::EXIST) => Err(bad(format!("Already exists: {name}"))),
            other => other.map_err(|e| io_error(e.into(), name)),
        }
    }
    pub fn write(&self, name: &str, mut content: impl Read) -> Result<()> {
        if let Some(view) = self.card_view(name) {
            return view
                .replace(content, |f| self.protected.refuses(&f.metadata()?))
                .map_err(|e| view_error(e, name));
        }
        let (parent, leaf) = self.parent(name, true)?;
        let is_link = fs::statat(&parent, &leaf, fs::AtFlags::SYMLINK_NOFOLLOW)
            .is_ok_and(|st| fs::FileType::from_raw_mode(st.st_mode) == fs::FileType::Symlink);
        let existing = match self.followed(&parent, Path::new(&leaf), OFlags::WRONLY, name) {
            Ok(mut f) => {
                let meta = f.metadata().map_err(|e| io_error(e, name))?;
                if !meta.is_file() || self.protected.refuses(&meta).map_err(|_| forbidden(name))? {
                    return Err(forbidden(name));
                }
                if is_link || meta.nlink() > 1 {
                    let mut stage = tempfile::tempfile().map_err(|e| io_error(e, name))?;
                    io::copy(&mut content, &mut stage).map_err(|e| io_error(e, name))?;
                    std::io::Seek::rewind(&mut stage).map_err(|e| io_error(e, name))?;
                    if self.protected.refuses(&meta).map_err(|_| forbidden(name))? {
                        return Err(forbidden(name));
                    }
                    f.set_len(0).map_err(|e| io_error(e, name))?;
                    io::copy(&mut stage, &mut f).map_err(|e| io_error(e, name))?;
                    return Ok(());
                }
                Some(meta.permissions())
            }
            Err(Failure(StatusCode::NOT_FOUND, _)) if !is_link => None,
            Err(e) => return Err(e),
        };
        // Create sibling temp file and rename strictly relative to `parent`'s fd (never resolves parent path).
        let tmp_name = format!(".ppm-tmp-{}", uuid::Uuid::new_v4().simple());
        let mut tmp = fs::openat(
            &parent,
            &tmp_name,
            OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o644),
        )
        .map(File::from)
        .map_err(|e| io_error(e.into(), name))?;
        let res = (|| -> io::Result<()> {
            io::copy(&mut content, &mut tmp)?;
            if let Some(mode) = existing {
                tmp.set_permissions(mode)?;
            }
            drop(tmp);
            fs::renameat(&parent, &tmp_name, &parent, &leaf).map_err(Into::into)
        })();
        if let Err(e) = res {
            let _ = fs::unlinkat(&parent, &tmp_name, fs::AtFlags::empty());
            return Err(io_error(e, name));
        }
        Ok(())
    }
    fn source(&self, name: &str) -> Result<(File, OsString)> {
        let checked = (|| {
            let pair = self.parent(name, false)?;
            fs::statat(&pair.0, &pair.1, fs::AtFlags::SYMLINK_NOFOLLOW)
                .map_err(|e| io_error(e.into(), name))?;
            Ok(pair)
        })();
        checked.map_err(|e: Failure| {
            if e.0 == StatusCode::NOT_FOUND {
                Failure(e.0, format!("Not found: {name}"))
            } else {
                e
            }
        })
    }
    fn check_destination(&self, from: &str, to: &str) -> Result<()> {
        let src = self.relative(from)?;
        let dst = self.relative(to)?;
        if self.private.starts_with(self.path.join(&src))
            || self.private_canonical.starts_with(self.canonical.join(&src))
        {
            return Err(forbidden(from));
        }
        if src != dst && dst.starts_with(&src) {
            return Err(bad(format!(
                "Cannot place {} inside itself",
                self.path.join(src).display()
            )));
        }
        Ok(())
    }
    pub fn copy(&self, from: &str, to: &str) -> Result<()> {
        struct StageCleanup<'a>(&'a File, String);
        impl Drop for StageCleanup<'_> {
            fn drop(&mut self) {
                let _ = crate::platform::remove_dir_all_at(self.0, &self.1);
            }
        }
        let (src_parent, src_leaf) = self.source(from)?;
        self.check_destination(from, to)?;
        let (dst, leaf) = self.parent(to, true)?;
        if fs::statat(&dst, &leaf, fs::AtFlags::SYMLINK_NOFOLLOW).is_ok() {
            return Err(bad(format!("Already exists: {to}")));
        }
        let stage_name = format!(".ppm-copy-{}", uuid::Uuid::new_v4().simple());
        fs::mkdirat(&dst, &stage_name, Mode::from_raw_mode(0o700))
            .map_err(|e| io_error(e.into(), to))?;
        let _cleanup = StageCleanup(&dst, stage_name.clone());
        let stage_fd = fs::openat(
            &dst,
            &stage_name,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map(File::from)
        .map_err(|e| io_error(e.into(), to))?;
        self.copy_into_at(
            &src_parent,
            &src_leaf,
            &self.relative(from)?,
            &stage_fd,
            OsStr::new("entry"),
        )?;
        renameat_noreplace_unix(&stage_fd, OsStr::new("entry"), &dst, &leaf).map_err(|e| {
            if e.kind() == io::ErrorKind::AlreadyExists {
                bad(format!("Already exists: {to}"))
            } else {
                io_error(e, to)
            }
        })
    }
    fn copy_into_at(
        &self,
        src_parent: &File,
        src_leaf: &OsStr,
        rel: &Path,
        dst_parent: &File,
        dst_leaf: &OsStr,
    ) -> Result<()> {
        use std::os::unix::ffi::OsStringExt;
        let name = rel.to_string_lossy();
        let stat = fs::statat(src_parent, src_leaf, fs::AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|e| io_error(e.into(), &name))?;
        match fs::FileType::from_raw_mode(stat.st_mode) {
            fs::FileType::Symlink => {
                let target = fs::readlinkat(src_parent, src_leaf, Vec::new())
                    .map_err(|e| io_error(e.into(), &name))?;
                let target_os = OsString::from_vec(target.into_bytes());
                fs::symlinkat(target_os, dst_parent, dst_leaf)
                    .map_err(|e| io_error(e.into(), &name))
            }
            fs::FileType::Directory => {
                let src_dir = self.followed(
                    src_parent,
                    Path::new(src_leaf),
                    OFlags::DIRECTORY | OFlags::RDONLY | OFlags::NOFOLLOW,
                    &name,
                )?;
                let src_perms = src_dir
                    .metadata()
                    .map_err(|e| io_error(e, &name))?
                    .permissions();
                fs::mkdirat(dst_parent, dst_leaf, Mode::from_raw_mode(0o755))
                    .map_err(|e| io_error(e.into(), &name))?;
                let dst_dir = fs::openat(
                    dst_parent,
                    dst_leaf,
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .map(File::from)
                .map_err(|e| io_error(e.into(), &name))?;
                for (child, _) in crate::platform::read_dir_entries_at(&src_dir)
                    .map_err(|e| io_error(e, &name))?
                {
                    let child_rel = rel.join(&child);
                    if !self.visible(&child_rel) {
                        return Err(forbidden(&child_rel.to_string_lossy()));
                    }
                    self.copy_into_at(
                        &src_dir,
                        OsStr::new(&child),
                        &child_rel,
                        &dst_dir,
                        OsStr::new(&child),
                    )?;
                }
                dst_dir
                    .set_permissions(src_perms)
                    .map_err(|e| io_error(e, &name))
            }
            fs::FileType::RegularFile => {
                let mut src = self.followed(
                    src_parent,
                    Path::new(src_leaf),
                    OFlags::RDONLY | OFlags::NOFOLLOW,
                    &name,
                )?;
                let src_meta = src.metadata().map_err(|e| io_error(e, &name))?;
                if !src_meta.is_file()
                    || self.protected.refuses(&src_meta).map_err(|_| forbidden(&name))?
                {
                    return Err(forbidden(&name));
                }
                let mut dst = fs::openat(
                    dst_parent,
                    dst_leaf,
                    OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::CLOEXEC,
                    Mode::from_raw_mode(0o644),
                )
                .map(File::from)
                .map_err(|e| io_error(e.into(), &name))?;
                io::copy(&mut src, &mut dst).map_err(|e| io_error(e, &name))?;
                dst.set_permissions(src_meta.permissions())
                    .map_err(|e| io_error(e, &name))
            }
            _ => Err(forbidden(&name)),
        }
    }
    pub(crate) fn replace_reviewed_file(&self, name: &str, bytes: Option<&[u8]>) -> Result<()> {
        use std::io::Write;
        let (parent, leaf) = self.parent(name, bytes.is_some())?;
        let existing_perms = match fs::statat(&parent, &leaf, fs::AtFlags::SYMLINK_NOFOLLOW) {
            Ok(st) => match fs::FileType::from_raw_mode(st.st_mode) {
                fs::FileType::Symlink => {
                    return Err(bad("This is a symbolic link, so it can only be reverted by hand."));
                }
                fs::FileType::RegularFile => {
                    let f = fs::openat(
                        &parent,
                        &leaf,
                        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                        Mode::empty(),
                    )
                    .map(File::from)
                    .map_err(|e| io_error(e.into(), name))?;
                    let meta = f.metadata().map_err(|e| io_error(e, name))?;
                    if !meta.is_file()
                        || self
                            .protected
                            .refuses_file(&f)
                            .map_err(|_| forbidden(name))?
                    {
                        return Err(forbidden(name));
                    }
                    Some(meta.permissions())
                }
                _ => return Err(forbidden(name)),
            },
            Err(rustix::io::Errno::NOENT) => None,
            Err(e) => return Err(io_error(e.into(), name)),
        };
        if let Some(content) = bytes {
            let tmp_name = format!(".ppm-rev-{}", uuid::Uuid::new_v4().simple());
            let mut tmp = fs::openat(
                &parent,
                &tmp_name,
                OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::CLOEXEC,
                Mode::from_raw_mode(0o644),
            )
            .map(File::from)
            .map_err(|e| io_error(e.into(), name))?;
            let res = (|| -> io::Result<()> {
                tmp.write_all(content)?;
                if let Some(perms) = existing_perms {
                    tmp.set_permissions(perms)?;
                }
                drop(tmp);
                fs::renameat(&parent, &tmp_name, &parent, &leaf).map_err(Into::into)
            })();
            if let Err(e) = res {
                let _ = fs::unlinkat(&parent, &tmp_name, fs::AtFlags::empty());
                return Err(io_error(e, name));
            }
        } else if let Err(e) = fs::unlinkat(&parent, &leaf, fs::AtFlags::empty()) {
            if e != rustix::io::Errno::NOENT {
                return Err(io_error(e.into(), name));
            }
        }
        Ok(())
    }
    pub fn remove(&self, name: &str) -> Result<()> {
        let (dir, leaf) = self.source(name)?;
        let rel = self.relative(name)?;
        self.check_tree_at(&dir, &leaf, &rel)?;
        self.remove_at(&dir, &leaf, &rel)
    }
    fn remove_at(&self, parent: &File, leaf: &OsStr, rel: &Path) -> Result<()> {
        let name = rel.to_string_lossy();
        if self.private.starts_with(self.path.join(rel))
            || self.private_canonical.starts_with(self.canonical.join(rel))
            || !self.visible(rel)
        {
            return Err(forbidden(&name));
        }
        let st = fs::statat(parent, leaf, fs::AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|e| io_error(e.into(), &name))?;
        match fs::FileType::from_raw_mode(st.st_mode) {
            fs::FileType::Directory => {
                let sub = fs::openat(
                    parent,
                    leaf,
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .map(File::from)
                .map_err(|e| io_error(e.into(), &name))?;
                let meta = sub.metadata().map_err(|e| io_error(e, &name))?;
                if self.protected.refuses(&meta).map_err(|_| forbidden(&name))? {
                    return Err(forbidden(&name));
                }
                for (child, _) in crate::platform::read_dir_entries_at(&sub)
                    .map_err(|e| io_error(e, &name))?
                {
                    let child_rel = rel.join(&child);
                    if !self.visible(&child_rel) {
                        return Err(forbidden(&child_rel.to_string_lossy()));
                    }
                    self.remove_at(&sub, OsStr::new(&child), &child_rel)?;
                }
                drop(sub);
                fs::unlinkat(parent, leaf, fs::AtFlags::REMOVEDIR)
                    .map_err(|e| io_error(e.into(), &name))
            }
            fs::FileType::RegularFile => {
                let f = fs::openat(
                    parent,
                    leaf,
                    OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .map(File::from)
                .map_err(|e| io_error(e.into(), &name))?;
                let meta = f.metadata().map_err(|e| io_error(e, &name))?;
                if self.protected.refuses(&meta).map_err(|_| forbidden(&name))? {
                    return Err(forbidden(&name));
                }
                drop(f);
                fs::unlinkat(parent, leaf, fs::AtFlags::empty())
                    .map_err(|e| io_error(e.into(), &name))
            }
            _ => fs::unlinkat(parent, leaf, fs::AtFlags::empty())
                .map_err(|e| io_error(e.into(), &name)),
        }
    }
    pub(super) fn check_tree(&self, rel: &Path) -> Result<()> {
        let name = rel.to_string_lossy();
        let (parent, leaf) = self.parent(&name, false)?;
        self.check_tree_at(&parent, &leaf, rel)
    }
    fn check_tree_at(&self, parent: &File, leaf: &OsStr, rel: &Path) -> Result<()> {
        let name = rel.to_string_lossy();
        if self.private.starts_with(self.path.join(rel))
            || self.private_canonical.starts_with(self.canonical.join(rel))
            || !self.visible(rel)
        {
            return Err(forbidden(&name));
        }
        let st = fs::statat(parent, leaf, fs::AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|e| io_error(e.into(), &name))?;
        match fs::FileType::from_raw_mode(st.st_mode) {
            fs::FileType::Directory => {
                let sub = fs::openat(
                    parent,
                    leaf,
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .map(File::from)
                .map_err(|e| io_error(e.into(), &name))?;
                let meta = sub.metadata().map_err(|e| io_error(e, &name))?;
                if self.protected.refuses(&meta).map_err(|_| forbidden(&name))? {
                    return Err(forbidden(&name));
                }
                for (child, _) in crate::platform::read_dir_entries_at(&sub)
                    .map_err(|e| io_error(e, &name))?
                {
                    let child_rel = rel.join(&child);
                    if !self.visible(&child_rel) {
                        return Err(forbidden(&child_rel.to_string_lossy()));
                    }
                    self.check_tree_at(&sub, OsStr::new(&child), &child_rel)?;
                }
                Ok(())
            }
            fs::FileType::RegularFile => {
                let f = fs::openat(
                    parent,
                    leaf,
                    OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .map(File::from)
                .map_err(|e| io_error(e.into(), &name))?;
                let meta = f.metadata().map_err(|e| io_error(e, &name))?;
                if self.protected.refuses(&meta).map_err(|_| forbidden(&name))? {
                    return Err(forbidden(&name));
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
    pub fn rename(&self, from: &str, to: &str) -> Result<()> {
        let (src, src_name) = self.source(from)?;
        self.check_tree_at(&src, &src_name, &self.relative(from)?)?;
        self.check_destination(from, to)?;
        let (dst, dst_name) = self.parent(to, true)?;
        renameat_noreplace_unix(&src, &src_name, &dst, &dst_name).map_err(|e| {
            if e.kind() == io::ErrorKind::AlreadyExists {
                bad(format!("Already exists: {to}"))
            } else {
                io_error(e, from)
            }
        })
    }
}

#[cfg(target_os = "macos")]
pub fn descriptor_path(f: &File) -> PathBuf {
    use std::os::unix::ffi::OsStringExt;
    rustix::fs::getpath(f)
        .map(|cstr| PathBuf::from(OsString::from_vec(cstr.into_bytes())))
        .unwrap_or_else(|_| PathBuf::from(format!("/dev/fd/{}", f.as_raw_fd())))
}

#[cfg(all(unix, not(target_os = "linux"), not(target_os = "macos")))]
pub fn descriptor_path(f: &File) -> PathBuf {
    PathBuf::from(format!("/dev/fd/{}", f.as_raw_fd()))
}

// ---- Windows implementation (handle-relative NT NtCreateFile / NtSetInformationFile +
//      GetFinalPathNameByHandleW + FILE_OPEN_REPARSE_POINT; never re-uses parent pathnames)

#[cfg(windows)]
mod win {
    use super::*;
    use std::ffi::c_void;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};

    pub const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;
    const FILE_SHARE_ALL: u32 = 0x1 | 0x2 | 0x4;

    const NT_FILE_LIST_DIRECTORY: u32 = 0x0000_0001;
    const NT_FILE_READ_DATA: u32 = 0x0000_0001;
    const NT_FILE_WRITE_DATA: u32 = 0x0000_0002;
    const NT_FILE_APPEND_DATA: u32 = 0x0000_0004;
    const NT_FILE_READ_EA: u32 = 0x0000_0008;
    const NT_FILE_WRITE_EA: u32 = 0x0000_0010;
    const NT_FILE_TRAVERSE: u32 = 0x0000_0020;
    const NT_FILE_READ_ATTRIBUTES: u32 = 0x0000_0080;
    const NT_FILE_WRITE_ATTRIBUTES: u32 = 0x0000_0100;
    const NT_DELETE: u32 = 0x0001_0000;
    const NT_READ_CONTROL: u32 = 0x0002_0000;
    const NT_SYNCHRONIZE: u32 = 0x0010_0000;

    const NT_FILE_OPEN: u32 = 1;
    const NT_FILE_CREATE: u32 = 2;

    const NT_FILE_DIRECTORY_FILE: u32 = 0x0000_0001;
    const NT_FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x0000_0020;
    const NT_FILE_NON_DIRECTORY_FILE: u32 = 0x0000_0040;
    const NT_FILE_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const NT_OBJ_CASE_INSENSITIVE: u32 = 0x0000_0040;

    const NT_FILE_RENAME_INFORMATION: u32 = 10;
    const NT_FILE_DISPOSITION_INFORMATION: u32 = 13;
    const NT_FILE_DISPOSITION_INFORMATION_EX: u32 = 64;
    const NT_FILE_RENAME_INFORMATION_EX: u32 = 65;

    const NT_FILE_DISPOSITION_DELETE: u32 = 0x0000_0001;
    const NT_FILE_DISPOSITION_POSIX_SEMANTICS: u32 = 0x0000_0002;
    const NT_FILE_RENAME_REPLACE_IF_EXISTS: u32 = 0x0000_0001;
    const NT_FILE_RENAME_POSIX_SEMANTICS: u32 = 0x0000_0002;

    const NT_STATUS_INVALID_INFO_CLASS: i32 = 0xC000_0003u32 as i32;
    const NT_STATUS_INVALID_PARAMETER: i32 = 0xC000_000Du32 as i32;
    const NT_STATUS_OBJECT_NAME_COLLISION: i32 = 0xC000_0035u32 as i32;
    const NT_STATUS_FILE_IS_A_DIRECTORY: i32 = 0xC000_00BAu32 as i32;
    const NT_STATUS_NOT_SUPPORTED: i32 = 0xC000_00BBu32 as i32;
    const NT_STATUS_NOT_A_DIRECTORY: i32 = 0xC000_0103u32 as i32;

    const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;
    const FSCTL_GET_REPARSE_POINT: u32 = 0x0009_00A8;
    const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
    const IO_REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;

    #[repr(C)]
    struct UnicodeString {
        length: u16,
        maximum_length: u16,
        buffer: *mut u16,
    }

    #[repr(C)]
    struct ObjectAttributes {
        length: u32,
        root_directory: *mut c_void,
        object_name: *mut UnicodeString,
        attributes: u32,
        security_descriptor: *mut c_void,
        security_quality_of_service: *mut c_void,
    }

    #[repr(C)]
    struct IoStatusBlock {
        status_or_pointer: usize,
        information: usize,
    }

    #[repr(C)]
    struct FileRenameInfo {
        flags: u32,
        root_directory: *mut c_void,
        file_name_length: u32,
        file_name: [u16; 1],
    }

    #[link(name = "ntdll")]
    extern "system" {
        fn RtlNtStatusToDosError(status: i32) -> u32;
        fn NtCreateFile(
            file_handle: *mut *mut c_void,
            desired_access: u32,
            object_attributes: *mut ObjectAttributes,
            io_status_block: *mut IoStatusBlock,
            allocation_size: *mut i64,
            file_attributes: u32,
            share_access: u32,
            create_disposition: u32,
            create_options: u32,
            ea_buffer: *mut c_void,
            ea_length: u32,
        ) -> i32;
        fn NtSetInformationFile(
            file_handle: *mut c_void,
            io_status_block: *mut IoStatusBlock,
            file_information: *mut c_void,
            length: u32,
            file_information_class: u32,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn DeviceIoControl(
            h_device: *mut c_void,
            dw_io_control_code: u32,
            lp_in_buffer: *const c_void,
            n_in_buffer_size: u32,
            lp_out_buffer: *mut c_void,
            n_out_buffer_size: u32,
            lp_bytes_returned: *mut u32,
            lp_overlapped: *mut c_void,
        ) -> i32;
    }

    fn ntstatus_to_io_error(status: i32) -> io::Result<()> {
        if status >= 0 {
            return Ok(());
        }
        if status == NT_STATUS_OBJECT_NAME_COLLISION {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "object already exists",
            ));
        }
        if status == NT_STATUS_FILE_IS_A_DIRECTORY {
            return Err(io::Error::new(io::ErrorKind::IsADirectory, "is a directory"));
        }
        if status == NT_STATUS_NOT_A_DIRECTORY {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                "not a directory",
            ));
        }
        const ERROR_MR_MID_NOT_FOUND: u32 = 317;
        let dos = unsafe { RtlNtStatusToDosError(status) };
        if dos == 0 || dos == ERROR_MR_MID_NOT_FOUND {
            Err(io::Error::other(format!("NTSTATUS 0x{:08x}", status as u32)))
        } else {
            Err(io::Error::from_raw_os_error(dos as i32))
        }
    }

    fn nt_create_relative(
        parent: &File,
        name: &str,
        desired_access: u32,
        file_attributes: u32,
        create_disposition: u32,
        create_options: u32,
    ) -> io::Result<File> {
        if !crate::platform::is_single_normal_component(name) || name.contains(':') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid Windows filename component",
            ));
        }
        let name_w: Vec<u16> = name.encode_utf16().collect();
        let byte_len = name_w
            .len()
            .checked_mul(2)
            .and_then(|n| u16::try_from(n).ok())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "filename too long"))?;
        if byte_len == 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty filename"));
        }
        let mut uname = UnicodeString {
            length: byte_len,
            maximum_length: byte_len,
            buffer: name_w.as_ptr() as *mut u16,
        };
        let mut oa = ObjectAttributes {
            length: std::mem::size_of::<ObjectAttributes>() as u32,
            root_directory: parent.as_raw_handle(),
            object_name: &mut uname,
            attributes: NT_OBJ_CASE_INSENSITIVE,
            security_descriptor: std::ptr::null_mut(),
            security_quality_of_service: std::ptr::null_mut(),
        };
        let mut iosb = IoStatusBlock {
            status_or_pointer: 0,
            information: 0,
        };
        let mut handle: *mut c_void = std::ptr::null_mut();
        let status = unsafe {
            NtCreateFile(
                &mut handle,
                desired_access,
                &mut oa,
                &mut iosb,
                std::ptr::null_mut(),
                file_attributes,
                FILE_SHARE_ALL,
                create_disposition,
                create_options,
                std::ptr::null_mut(),
                0,
            )
        };
        drop(name_w);
        ntstatus_to_io_error(status)?;
        if handle.is_null() || handle == (-1isize as *mut c_void) {
            return Err(io::Error::other("NtCreateFile returned invalid handle"));
        }
        Ok(unsafe { File::from_raw_handle(handle) })
    }

    pub fn is_reparse_point(meta: &std::fs::Metadata) -> bool {
        crate::platform::is_symlink_or_reparse(meta)
    }

    pub fn nt_open_inspect_nofollow(parent: &File, name: &str) -> io::Result<File> {
        nt_create_relative(
            parent,
            name,
            NT_FILE_READ_ATTRIBUTES | NT_READ_CONTROL | NT_SYNCHRONIZE,
            0,
            NT_FILE_OPEN,
            NT_FILE_OPEN_REPARSE_POINT | NT_FILE_SYNCHRONOUS_IO_NONALERT,
        )
    }

    pub fn nt_open_for_delete_nofollow(parent: &File, name: &str) -> io::Result<File> {
        nt_create_relative(
            parent,
            name,
            NT_DELETE | NT_FILE_READ_ATTRIBUTES | NT_READ_CONTROL | NT_SYNCHRONIZE,
            0,
            NT_FILE_OPEN,
            NT_FILE_OPEN_REPARSE_POINT | NT_FILE_SYNCHRONOUS_IO_NONALERT,
        )
    }

    pub fn nt_open_dir_for_delete_nofollow(parent: &File, name: &str) -> io::Result<File> {
        nt_create_relative(
            parent,
            name,
            NT_FILE_LIST_DIRECTORY
                | NT_FILE_TRAVERSE
                | NT_DELETE
                | NT_FILE_READ_ATTRIBUTES
                | NT_READ_CONTROL
                | NT_SYNCHRONIZE,
            0,
            NT_FILE_OPEN,
            NT_FILE_DIRECTORY_FILE | NT_FILE_OPEN_REPARSE_POINT | NT_FILE_SYNCHRONOUS_IO_NONALERT,
        )
    }

    pub fn nt_open_dir_rw_attrs_nofollow(parent: &File, name: &str) -> io::Result<File> {
        nt_create_relative(
            parent,
            name,
            NT_FILE_LIST_DIRECTORY
                | NT_FILE_TRAVERSE
                | NT_FILE_READ_ATTRIBUTES
                | NT_FILE_WRITE_ATTRIBUTES
                | NT_READ_CONTROL
                | NT_SYNCHRONIZE,
            0,
            NT_FILE_OPEN,
            NT_FILE_DIRECTORY_FILE | NT_FILE_OPEN_REPARSE_POINT | NT_FILE_SYNCHRONOUS_IO_NONALERT,
        )
    }

    pub fn nt_open_for_rename(parent: &File, name: &str) -> io::Result<File> {
        nt_create_relative(
            parent,
            name,
            NT_DELETE | NT_SYNCHRONIZE,
            0,
            NT_FILE_OPEN,
            NT_FILE_OPEN_REPARSE_POINT | NT_FILE_SYNCHRONOUS_IO_NONALERT,
        )
    }

    pub fn nt_open_followed_probe(parent: &File, name: &str, dir: bool) -> io::Result<File> {
        let options = if dir {
            NT_FILE_DIRECTORY_FILE | NT_FILE_SYNCHRONOUS_IO_NONALERT
        } else {
            NT_FILE_SYNCHRONOUS_IO_NONALERT
        };
        nt_create_relative(
            parent,
            name,
            NT_FILE_READ_ATTRIBUTES | NT_READ_CONTROL | NT_SYNCHRONIZE,
            0,
            NT_FILE_OPEN,
            options,
        )
    }

    pub fn nt_open_followed_io(
        parent: &File,
        name: &str,
        write: bool,
        dir: bool,
    ) -> io::Result<File> {
        let (access, options) = if dir {
            (
                NT_FILE_LIST_DIRECTORY
                    | NT_FILE_TRAVERSE
                    | NT_FILE_READ_ATTRIBUTES
                    | NT_READ_CONTROL
                    | NT_SYNCHRONIZE,
                NT_FILE_DIRECTORY_FILE | NT_FILE_SYNCHRONOUS_IO_NONALERT,
            )
        } else if write {
            (
                NT_FILE_WRITE_DATA
                    | NT_FILE_APPEND_DATA
                    | NT_FILE_READ_ATTRIBUTES
                    | NT_FILE_WRITE_ATTRIBUTES
                    | NT_READ_CONTROL
                    | NT_SYNCHRONIZE,
                NT_FILE_NON_DIRECTORY_FILE | NT_FILE_SYNCHRONOUS_IO_NONALERT,
            )
        } else {
            (
                NT_FILE_READ_DATA
                    | NT_FILE_READ_ATTRIBUTES
                    | NT_FILE_READ_EA
                    | NT_READ_CONTROL
                    | NT_SYNCHRONIZE,
                NT_FILE_SYNCHRONOUS_IO_NONALERT,
            )
        };
        nt_create_relative(parent, name, access, 0, NT_FILE_OPEN, options)
    }

    pub fn nt_create_temp_in(parent: &File, name: &str) -> io::Result<File> {
        nt_create_relative(
            parent,
            name,
            NT_FILE_WRITE_DATA
                | NT_FILE_APPEND_DATA
                | NT_FILE_WRITE_ATTRIBUTES
                | NT_FILE_WRITE_EA
                | NT_FILE_READ_ATTRIBUTES
                | NT_DELETE
                | NT_READ_CONTROL
                | NT_SYNCHRONIZE,
            FILE_ATTRIBUTE_NORMAL,
            NT_FILE_CREATE,
            NT_FILE_NON_DIRECTORY_FILE
                | NT_FILE_OPEN_REPARSE_POINT
                | NT_FILE_SYNCHRONOUS_IO_NONALERT,
        )
    }

    pub fn nt_delete_open_handle(file: &File) -> io::Result<()> {
        let mut iosb = IoStatusBlock {
            status_or_pointer: 0,
            information: 0,
        };
        let mut flags: u32 = NT_FILE_DISPOSITION_DELETE | NT_FILE_DISPOSITION_POSIX_SEMANTICS;
        let mut status = unsafe {
            NtSetInformationFile(
                file.as_raw_handle(),
                &mut iosb,
                &mut flags as *mut u32 as *mut c_void,
                std::mem::size_of::<u32>() as u32,
                NT_FILE_DISPOSITION_INFORMATION_EX,
            )
        };
        if matches!(
            status,
            NT_STATUS_INVALID_INFO_CLASS | NT_STATUS_NOT_SUPPORTED | NT_STATUS_INVALID_PARAMETER
        ) {
            let mut del: u8 = 1;
            status = unsafe {
                NtSetInformationFile(
                    file.as_raw_handle(),
                    &mut iosb,
                    &mut del as *mut u8 as *mut c_void,
                    std::mem::size_of::<u8>() as u32,
                    NT_FILE_DISPOSITION_INFORMATION,
                )
            };
        }
        ntstatus_to_io_error(status)
    }

    pub fn nt_rename_relative(
        file: &File,
        dst_parent: &File,
        target_name: &str,
        replace_if_exists: bool,
    ) -> io::Result<()> {
        if !crate::platform::is_single_normal_component(target_name) || target_name.contains(':') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid Windows target name",
            ));
        }
        let name_w: Vec<u16> = target_name.encode_utf16().collect();
        let name_bytes = name_w
            .len()
            .checked_mul(2)
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "target name too long"))?;
        if name_bytes == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "empty target name",
            ));
        }

        let name_offset = std::mem::offset_of!(FileRenameInfo, file_name);
        let total_bytes =
            (name_offset + name_bytes as usize).max(std::mem::size_of::<FileRenameInfo>());
        let total_u32 = u32::try_from(total_bytes)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "rename info too large"))?;
        let words = total_bytes.div_ceil(std::mem::size_of::<usize>());
        let mut buf = vec![0usize; words];
        let base = buf.as_mut_ptr() as *mut u8;

        let write_header = |flags: u32, base_ptr: *mut u8| unsafe {
            let info = base_ptr as *mut FileRenameInfo;
            std::ptr::addr_of_mut!((*info).flags).write(flags);
            std::ptr::addr_of_mut!((*info).root_directory).write(dst_parent.as_raw_handle());
            std::ptr::addr_of_mut!((*info).file_name_length).write(name_bytes);
            let dst = base_ptr.add(name_offset);
            std::ptr::copy_nonoverlapping(name_w.as_ptr() as *const u8, dst, name_bytes as usize);
        };

        let mut iosb = IoStatusBlock {
            status_or_pointer: 0,
            information: 0,
        };
        let ex_flags = if replace_if_exists {
            NT_FILE_RENAME_REPLACE_IF_EXISTS | NT_FILE_RENAME_POSIX_SEMANTICS
        } else {
            0
        };
        write_header(ex_flags, base);
        let mut status = unsafe {
            NtSetInformationFile(
                file.as_raw_handle(),
                &mut iosb,
                base as *mut c_void,
                total_u32,
                NT_FILE_RENAME_INFORMATION_EX,
            )
        };
        if matches!(
            status,
            NT_STATUS_INVALID_INFO_CLASS | NT_STATUS_NOT_SUPPORTED | NT_STATUS_INVALID_PARAMETER
        ) {
            write_header(u32::from(replace_if_exists), base);
            status = unsafe {
                NtSetInformationFile(
                    file.as_raw_handle(),
                    &mut iosb,
                    base as *mut c_void,
                    total_u32,
                    NT_FILE_RENAME_INFORMATION,
                )
            };
        }
        ntstatus_to_io_error(status)
    }

    pub fn nt_copy_reparse_point_at(
        src_reparse: &File,
        is_dir: bool,
        dst_parent: &File,
        dst_name: &str,
    ) -> io::Result<()> {
        let mut buf = vec![0u8; 16 * 1024];
        let mut returned: u32 = 0;
        let ok = unsafe {
            DeviceIoControl(
                src_reparse.as_raw_handle(),
                FSCTL_GET_REPARSE_POINT,
                std::ptr::null(),
                0,
                buf.as_mut_ptr() as *mut c_void,
                buf.len() as u32,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let returned_len = returned as usize;
        if returned_len < 8 || returned_len > buf.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid reparse point buffer",
            ));
        }
        let tag = u32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]);
        let data_len = u16::from_ne_bytes([buf[4], buf[5]]) as usize;
        let payload_len = 8usize.saturating_add(data_len);
        if !matches!(tag, IO_REPARSE_TAG_SYMLINK | IO_REPARSE_TAG_MOUNT_POINT)
            || payload_len > returned_len
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unsupported reparse point tag",
            ));
        }
        let (attrs, opts) = if is_dir {
            (
                FILE_ATTRIBUTE_DIRECTORY,
                NT_FILE_DIRECTORY_FILE
                    | NT_FILE_OPEN_REPARSE_POINT
                    | NT_FILE_SYNCHRONOUS_IO_NONALERT,
            )
        } else {
            (
                FILE_ATTRIBUTE_NORMAL,
                NT_FILE_NON_DIRECTORY_FILE
                    | NT_FILE_OPEN_REPARSE_POINT
                    | NT_FILE_SYNCHRONOUS_IO_NONALERT,
            )
        };
        let dst = nt_create_relative(
            dst_parent,
            dst_name,
            NT_FILE_WRITE_ATTRIBUTES | NT_DELETE | NT_SYNCHRONIZE,
            attrs,
            NT_FILE_CREATE,
            opts,
        )?;
        let mut out_bytes: u32 = 0;
        let set_ok = unsafe {
            DeviceIoControl(
                dst.as_raw_handle(),
                FSCTL_SET_REPARSE_POINT,
                buf.as_ptr() as *const c_void,
                payload_len as u32,
                std::ptr::null_mut(),
                0,
                &mut out_bytes,
                std::ptr::null_mut(),
            )
        };
        if set_ok == 0 {
            let err = io::Error::last_os_error();
            let _ = nt_delete_open_handle(&dst);
            return Err(err);
        }
        Ok(())
    }

    pub fn open_path_root(path: &Path) -> io::Result<(File, Vec<OsString>)> {
        let mut root_path = PathBuf::new();
        let mut has_prefix = false;
        let mut has_root = false;
        let mut parts = Vec::new();
        for comp in path.components() {
            match comp {
                Component::Prefix(p) => {
                    has_prefix = true;
                    root_path.push(p.as_os_str());
                }
                Component::RootDir => {
                    has_root = true;
                    root_path.push(comp.as_os_str());
                }
                Component::CurDir => {}
                Component::Normal(seg) => parts.push(seg.to_owned()),
                Component::ParentDir => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "parent traversal not allowed",
                    ));
                }
            }
        }
        if !has_prefix || !has_root {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "absolute path with drive or UNC root required",
            ));
        }
        let root_handle = crate::platform::open_dir_readonly(&root_path)?;
        Ok((root_handle, parts))
    }

    pub fn strip_prefix_ci(full: &Path, base: &Path) -> Option<PathBuf> {
        let full_s = strip_windows_verbatim(&full.to_string_lossy());
        let base_s = strip_windows_verbatim(&base.to_string_lossy());
        if !windows_path_within_root(&full_s, &base_s) {
            return None;
        }
        let f_parts: Vec<&str> = full_s.split(['\\', '/']).filter(|p| !p.is_empty()).collect();
        let b_parts: Vec<&str> = base_s.split(['\\', '/']).filter(|p| !p.is_empty()).collect();
        let mut rel = PathBuf::new();
        for seg in &f_parts[b_parts.len()..] {
            rel.push(seg);
        }
        Some(rel)
    }
}

#[cfg(windows)]
pub struct Project {
    root: Option<File>,
    pub path: PathBuf,
    private: PathBuf,
    private_canonical: PathBuf,
    protected: std::sync::Arc<crate::protected::Protected>,
    project_scope: bool,
    confine_targets: bool,
}

#[cfg(windows)]
impl Project {
    fn is_private(&self, candidate: &str) -> bool {
        windows_path_within_root(candidate, &self.private.to_string_lossy())
            || windows_path_within_root(candidate, &self.private_canonical.to_string_lossy())
    }

    fn verify_handle(&self, file: &File, dir: bool, name: &str) -> Result<std::fs::Metadata> {
        let real = crate::platform::fd_real_path(file).map_err(|e| io_error(e, name))?;
        let meta = file.metadata().map_err(|e| io_error(e, name))?;
        if dir && !meta.is_dir() {
            return Err(io_error(
                io::Error::new(io::ErrorKind::NotADirectory, "Not a directory"),
                name,
            ));
        }
        let real_str = real.to_string_lossy();
        if self.confine_targets
            && !windows_path_within_root(&real_str, &self.path.to_string_lossy())
        {
            return Err(Failure(StatusCode::FORBIDDEN, "outside the project".into()));
        }
        if self.is_private(&real_str)
            || real.components().any(|c| denied_part(c.as_os_str()))
            || self
                .protected
                .refuses_file(file)
                .map_err(|_| forbidden(name))?
            || !(meta.is_file() || meta.is_dir())
        {
            return Err(forbidden(name));
        }
        Ok(meta)
    }

    pub fn open(
        path: PathBuf,
        private: &Path,
        name: &str,
        protected: std::sync::Arc<crate::protected::Protected>,
    ) -> Result<Self> {
        let path_str = strip_windows_verbatim(&path.to_string_lossy());
        let clean_path = PathBuf::from(&path_str);
        let priv_str = strip_windows_verbatim(&private.to_string_lossy());
        let priv_canon_str = std::fs::canonicalize(private)
            .map(|p| strip_windows_verbatim(&p.to_string_lossy()))
            .unwrap_or_else(|_| priv_str.clone());
        if !clean_path.is_absolute()
            || windows_path_within_root(&path_str, &priv_str)
            || windows_path_within_root(&path_str, &priv_canon_str)
            || clean_path
                .components()
                .any(|p| denied_part(p.as_os_str()) || p == Component::ParentDir)
        {
            return Err(forbidden(name));
        }
        // Walk each component strictly handle-relatively from the volume/share root,
        // rejecting every reparse point (matches Linux openat2 NO_SYMLINKS).
        let (mut root, parts) = win::open_path_root(&clean_path).map_err(|e| io_error(e, name))?;
        for seg in parts {
            let seg_str = seg.to_str().ok_or_else(|| forbidden(name))?;
            root = crate::platform::openat_dir_nofollow(&root, seg_str).map_err(|e| {
                if crate::platform::is_eloop_or_notdir(&e) {
                    forbidden(name)
                } else {
                    io_error(e, name)
                }
            })?;
        }
        let real = crate::platform::fd_real_path(&root).map_err(|e| io_error(e, name))?;
        let real_s = real.to_string_lossy();
        if windows_path_within_root(&real_s, &priv_str)
            || windows_path_within_root(&real_s, &priv_canon_str)
            || real.components().any(|c| denied_part(c.as_os_str()))
        {
            return Err(forbidden(name));
        }
        Ok(Self {
            root: Some(root),
            path: real,
            private: PathBuf::from(priv_str),
            private_canonical: PathBuf::from(priv_canon_str),
            protected,
            project_scope: true,
            confine_targets: false,
        })
    }

    pub fn system(
        private: &Path,
        guard: std::sync::Arc<crate::protected::Protected>,
    ) -> Result<Self> {
        let priv_str = strip_windows_verbatim(&private.to_string_lossy());
        let priv_canon_str = std::fs::canonicalize(private)
            .map(|p| strip_windows_verbatim(&p.to_string_lossy()))
            .unwrap_or_else(|_| priv_str.clone());
        Ok(Self {
            root: None,
            path: PathBuf::new(),
            private: PathBuf::from(priv_str),
            private_canonical: PathBuf::from(priv_canon_str),
            protected: guard,
            project_scope: false,
            confine_targets: false,
        })
    }

    pub(super) fn relative(&self, name: &str) -> Result<PathBuf> {
        let p = Path::new(name);
        if !self.project_scope {
            if !p.is_absolute() {
                return Err(forbidden(name));
            }
            let p_str = strip_windows_verbatim(&p.to_string_lossy());
            if self.is_private(&p_str)
                || p.components()
                    .any(|c| c == Component::ParentDir || denied_part(c.as_os_str()))
            {
                return Err(forbidden(name));
            }
            return Ok(PathBuf::from(p_str));
        }
        let rel = if p.is_absolute() {
            win::strip_prefix_ci(p, &self.path).ok_or_else(|| forbidden(name))?
        } else {
            p.to_owned()
        };
        let joined = self.path.join(&rel);
        if self.is_private(&joined.to_string_lossy())
            || rel.components().any(|c| {
                c == Component::ParentDir
                    || denied_part(c.as_os_str())
                    || (self.project_scope
                        && c.as_os_str().to_str().is_some_and(|s| {
                            s.eq_ignore_ascii_case(".git") || s.eq_ignore_ascii_case("node_modules")
                        }))
            })
        {
            return Err(forbidden(name));
        }
        Ok(if rel.as_os_str().is_empty() {
            PathBuf::from(".")
        } else {
            rel
        })
    }

    /// Resolves a single child component relative to `parent`'s open NT handle (following in-scope
    /// symlinks/junctions), probing with `FILE_READ_ATTRIBUTES` before acquiring an I/O handle and
    /// verifying identity + `GetFinalPathNameByHandleW` + `protected.refuses` on both handles.
    fn followed_component(
        &self,
        parent: &File,
        comp: &str,
        write: bool,
        dir: bool,
        name: &str,
    ) -> Result<File> {
        let probe = win::nt_open_followed_probe(parent, comp, dir).map_err(|e| io_error(e, name))?;
        let probe_meta = self.verify_handle(&probe, dir, name)?;
        if write && !dir && !probe_meta.is_file() {
            return Err(forbidden(name));
        }
        let probe_id = crate::platform::file_identity(&probe).map_err(|e| io_error(e, name))?;

        let file =
            win::nt_open_followed_io(parent, comp, write, dir).map_err(|e| io_error(e, name))?;
        let _meta = self.verify_handle(&file, dir, name)?;
        let file_id = crate::platform::file_identity(&file).map_err(|e| io_error(e, name))?;
        if file_id != probe_id {
            return Err(forbidden(name));
        }
        Ok(file)
    }

    fn followed(
        &self,
        parent: Option<&File>,
        path: &Path,
        write: bool,
        dir: bool,
        name: &str,
    ) -> Result<File> {
        let (mut cur, parts) = if path.is_absolute() {
            win::open_path_root(path).map_err(|e| io_error(e, name))?
        } else {
            let base = parent
                .or(self.root.as_ref())
                .ok_or_else(|| forbidden(name))?
                .try_clone()
                .map_err(|e| io_error(e, name))?;
            let mut segs = Vec::new();
            for comp in path.components() {
                match comp {
                    Component::CurDir => {}
                    Component::Normal(seg) => segs.push(seg.to_owned()),
                    _ => return Err(forbidden(name)),
                }
            }
            (base, segs)
        };
        if parts.is_empty() {
            self.verify_handle(&cur, dir, name)?;
            return Ok(cur);
        }
        let last_idx = parts.len() - 1;
        for (idx, seg) in parts.into_iter().enumerate() {
            let seg_str = seg.to_str().ok_or_else(|| forbidden(name))?;
            let is_last = idx == last_idx;
            cur = self.followed_component(
                &cur,
                seg_str,
                if is_last { write } else { false },
                if is_last { dir } else { true },
                name,
            )?;
        }
        Ok(cur)
    }

    pub fn confined(mut self) -> Self {
        self.confine_targets = true;
        self
    }

    /// The card file view copy `name` spells, on the system root only (`card_view.rs`).
    pub(crate) fn card_view(&self, name: &str) -> Option<super::card_view::CardView> {
        (!self.project_scope).then(|| super::card_view::card_view(&self.private, name)).flatten()
    }
    pub fn file(&self, name: &str) -> Result<File> {
        if let Some(view) = self.card_view(name) {
            let f = view.file().map_err(|e| view_error(e, name))?;
            if self.protected.refuses_file(&f).map_err(|_| forbidden(name))? {
                return Err(forbidden(name));
            }
            return Ok(f);
        }
        let f = self.followed(self.root.as_ref(), &self.relative(name)?, false, false, name)?;
        let meta = f.metadata().map_err(|e| io_error(e, name))?;
        if meta.is_dir() {
            return Err(bad("Cannot read a directory"));
        }
        if !meta.is_file() || self.protected.refuses_file(&f).map_err(|_| forbidden(name))? {
            return Err(forbidden(name));
        }
        Ok(f)
    }

    pub fn bytes(&self, name: &str) -> Result<Vec<u8>> {
        let mut buf = Vec::new();
        const LIMIT: u64 = 50 * 1024 * 1024;
        self.file(name)?
            .take(LIMIT + 1)
            .read_to_end(&mut buf)
            .map_err(|e| io_error(e, name))?;
        if buf.len() as u64 > LIMIT {
            return Err(Failure(
                StatusCode::PAYLOAD_TOO_LARGE,
                "File too large (>50MB)".into(),
            ));
        }
        Ok(buf)
    }

    pub fn directory(&self, name: &str) -> Result<File> {
        self.followed(self.root.as_ref(), &self.relative(name)?, false, true, name)
    }

    pub fn visible(&self, rel: &Path) -> bool {
        let joined = self.path.join(rel);
        !self.is_private(&joined.to_string_lossy())
            && !rel.components().any(|c| denied_part(c.as_os_str()))
    }

    pub(super) fn entry(&self, name: &str) -> Result<(File, PathBuf, std::fs::Metadata)> {
        let rel = self.relative(name)?;
        let (dir, leaf) = if rel == Path::new(".") {
            (self.directory("")?, OsString::from("."))
        } else {
            self.parent(name, false)?
        };
        let m = if leaf == OsStr::new(".") {
            if self
                .protected
                .refuses_file(&dir)
                .map_err(|_| forbidden(name))?
            {
                return Err(forbidden(name));
            }
            dir.metadata().map_err(|e| io_error(e, name))?
        } else {
            let leaf_str = leaf.to_str().ok_or_else(|| forbidden(name))?;
            let h = win::nt_open_inspect_nofollow(&dir, leaf_str).map_err(|e| io_error(e, name))?;
            if self
                .protected
                .refuses_file(&h)
                .map_err(|_| forbidden(name))?
            {
                return Err(forbidden(name));
            }
            h.metadata().map_err(|e| io_error(e, name))?
        };
        let path = if leaf == OsStr::new(".") {
            descriptor_path(&dir)
        } else {
            descriptor_path(&dir).join(&leaf)
        };
        Ok((dir, path, m))
    }

    pub(super) fn parent(&self, name: &str, create: bool) -> Result<(File, OsString)> {
        let p = self.relative(name)?;
        let (mut dir, parent_parts, leaf) = if !self.project_scope {
            let (root, mut parts) = win::open_path_root(&p).map_err(|e| io_error(e, name))?;
            let leaf = parts.pop().ok_or_else(|| forbidden(name))?;
            (root, parts, leaf)
        } else {
            let leaf = p.file_name().ok_or_else(|| forbidden(name))?.to_owned();
            let root = self
                .root
                .as_ref()
                .ok_or_else(|| forbidden(name))?
                .try_clone()
                .map_err(|e| io_error(e, name))?;
            let mut parts = Vec::new();
            for comp in p.parent().into_iter().flat_map(Path::components) {
                if let Component::Normal(seg) = comp {
                    parts.push(seg.to_owned());
                }
            }
            (root, parts, leaf)
        };
        for seg in parent_parts {
            let seg_str = seg.to_str().ok_or_else(|| forbidden(name))?;
            if create {
                match crate::platform::mkdirat_mode(&dir, seg_str, 0o755) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(io_error(e, name)),
                }
            }
            dir = self.followed_component(&dir, seg_str, false, true, name)?;
        }
        Ok((dir, leaf))
    }

    pub fn create(&self, name: &str, directory: bool) -> Result<()> {
        check_windows_reserved_path(name)?;
        let (parent, leaf) = self.parent(name, true)?;
        let leaf_str = leaf.to_str().ok_or_else(|| forbidden(name))?;
        let res = if directory {
            crate::platform::mkdirat_mode(&parent, leaf_str, 0o755)
        } else {
            crate::platform::create_new_file_at(&parent, leaf_str, 0o644).map(drop)
        };
        match res {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                Err(bad(format!("Already exists: {name}")))
            }
            other => other.map_err(|e| io_error(e, name)),
        }
    }

    pub fn write(&self, name: &str, mut content: impl Read) -> Result<()> {
        check_windows_reserved_path(name)?;
        if let Some(view) = self.card_view(name) {
            return view
                .replace(content, |f| self.protected.refuses_file(f))
                .map_err(|e| view_error(e, name));
        }
        let (parent, leaf) = self.parent(name, true)?;
        let leaf_str = leaf.to_str().ok_or_else(|| forbidden(name))?;
        let is_link = matches!(
            crate::platform::entry_kind_at(&parent, leaf_str),
            Ok(crate::platform::DirEntryKind::Symlink)
        );
        let existing = match self.followed_component(&parent, leaf_str, true, false, name) {
            Ok(mut f) => {
                let meta = f.metadata().map_err(|e| io_error(e, name))?;
                if !meta.is_file()
                    || self
                        .protected
                        .refuses_file(&f)
                        .map_err(|_| forbidden(name))?
                {
                    return Err(forbidden(name));
                }
                if is_link || crate::platform::file_nlink(&f).unwrap_or(1) > 1 {
                    let mut stage = tempfile::tempfile().map_err(|e| io_error(e, name))?;
                    io::copy(&mut content, &mut stage).map_err(|e| io_error(e, name))?;
                    std::io::Seek::rewind(&mut stage).map_err(|e| io_error(e, name))?;
                    if self
                        .protected
                        .refuses_file(&f)
                        .map_err(|_| forbidden(name))?
                    {
                        return Err(forbidden(name));
                    }
                    f.set_len(0).map_err(|e| io_error(e, name))?;
                    io::copy(&mut stage, &mut f).map_err(|e| io_error(e, name))?;
                    return Ok(());
                }
                Some(meta.permissions())
            }
            Err(Failure(StatusCode::NOT_FOUND, _)) if !is_link => None,
            Err(e) => return Err(e),
        };
        let tmp_name = format!(".ppm-tmp-{}", uuid::Uuid::new_v4().simple());
        let mut tmp = win::nt_create_temp_in(&parent, &tmp_name).map_err(|e| io_error(e, name))?;
        let res = (|| -> io::Result<()> {
            io::copy(&mut content, &mut tmp)?;
            if let Some(mode) = existing {
                tmp.set_permissions(mode)?;
            }
            win::nt_rename_relative(&tmp, &parent, leaf_str, true)
        })();
        if let Err(e) = res {
            let _ = win::nt_delete_open_handle(&tmp);
            return Err(io_error(e, name));
        }
        Ok(())
    }

    fn source(&self, name: &str) -> Result<(File, OsString)> {
        let checked = (|| {
            let pair = self.parent(name, false)?;
            let leaf_str = pair.1.to_str().ok_or_else(|| forbidden(name))?;
            crate::platform::entry_kind_at(&pair.0, leaf_str).map_err(|e| io_error(e, name))?;
            Ok(pair)
        })();
        checked.map_err(|e: Failure| {
            if e.0 == StatusCode::NOT_FOUND {
                Failure(e.0, format!("Not found: {name}"))
            } else {
                e
            }
        })
    }

    fn check_destination(&self, from: &str, to: &str) -> Result<()> {
        let src = self.relative(from)?;
        let dst = self.relative(to)?;
        let full_src = if src.is_absolute() {
            src.clone()
        } else {
            self.path.join(&src)
        };
        let full_dst = if dst.is_absolute() {
            dst.clone()
        } else {
            self.path.join(&dst)
        };
        if windows_path_within_root(&self.private.to_string_lossy(), &full_src.to_string_lossy()) {
            return Err(forbidden(from));
        }
        if !full_src
            .to_string_lossy()
            .eq_ignore_ascii_case(&full_dst.to_string_lossy())
            && windows_path_within_root(&full_dst.to_string_lossy(), &full_src.to_string_lossy())
        {
            return Err(bad(format!(
                "Cannot place {} inside itself",
                full_src.display()
            )));
        }
        Ok(())
    }

    pub fn copy(&self, from: &str, to: &str) -> Result<()> {
        check_windows_reserved_path(to)?;
        struct StageCleanup<'a>(&'a File, String);
        impl Drop for StageCleanup<'_> {
            fn drop(&mut self) {
                let _ = crate::platform::remove_dir_all_at(self.0, &self.1);
            }
        }
        let (src_parent, src_leaf) = self.source(from)?;
        self.check_destination(from, to)?;
        let (dst, leaf) = self.parent(to, true)?;
        let leaf_str = leaf.to_str().ok_or_else(|| forbidden(to))?;
        if crate::platform::entry_kind_at(&dst, leaf_str).is_ok() {
            return Err(bad(format!("Already exists: {to}")));
        }
        let stage_name = format!(".ppm-copy-{}", uuid::Uuid::new_v4().simple());
        crate::platform::mkdirat_mode(&dst, &stage_name, 0o700).map_err(|e| io_error(e, to))?;
        let _cleanup = StageCleanup(&dst, stage_name.clone());
        let stage_dir = crate::platform::openat_dir_nofollow(&dst, &stage_name)
            .map_err(|e| io_error(e, to))?;
        self.copy_into_at(
            &src_parent,
            &src_leaf,
            &self.relative(from)?,
            &stage_dir,
            OsStr::new("entry"),
        )?;
        let staged_entry =
            win::nt_open_for_rename(&stage_dir, "entry").map_err(|e| io_error(e, to))?;
        win::nt_rename_relative(&staged_entry, &dst, leaf_str, false).map_err(|e| {
            if e.kind() == io::ErrorKind::AlreadyExists {
                bad(format!("Already exists: {to}"))
            } else {
                io_error(e, to)
            }
        })
    }

    fn copy_into_at(
        &self,
        src_parent: &File,
        src_leaf: &OsStr,
        rel: &Path,
        dst_parent: &File,
        dst_leaf: &OsStr,
    ) -> Result<()> {
        use std::os::windows::fs::MetadataExt;
        let name = rel.to_string_lossy();
        let src_str = src_leaf.to_str().ok_or_else(|| forbidden(&name))?;
        let dst_str = dst_leaf.to_str().ok_or_else(|| forbidden(&name))?;
        let inspected =
            win::nt_open_inspect_nofollow(src_parent, src_str).map_err(|e| io_error(e, &name))?;
        let meta = inspected.metadata().map_err(|e| io_error(e, &name))?;
        if win::is_reparse_point(&meta) {
            let is_dir = (meta.file_attributes() & win::FILE_ATTRIBUTE_DIRECTORY) != 0;
            win::nt_copy_reparse_point_at(&inspected, is_dir, dst_parent, dst_str)
                .map_err(|e| io_error(e, &name))
        } else if meta.is_dir() {
            drop(inspected);
            let src_dir = crate::platform::openat_dir_nofollow(src_parent, src_str)
                .map_err(|e| io_error(e, &name))?;
            let src_meta = self.verify_handle(&src_dir, true, &name)?;
            crate::platform::mkdirat_mode(dst_parent, dst_str, 0o755)
                .map_err(|e| io_error(e, &name))?;
            let dst_dir = win::nt_open_dir_rw_attrs_nofollow(dst_parent, dst_str)
                .map_err(|e| io_error(e, &name))?;
            for (child, _) in
                crate::platform::read_dir_entries_at(&src_dir).map_err(|e| io_error(e, &name))?
            {
                let child_rel = rel.join(&child);
                if !self.visible(&child_rel) {
                    return Err(forbidden(&child_rel.to_string_lossy()));
                }
                self.copy_into_at(
                    &src_dir,
                    OsStr::new(&child),
                    &child_rel,
                    &dst_dir,
                    OsStr::new(&child),
                )?;
            }
            dst_dir
                .set_permissions(src_meta.permissions())
                .map_err(|e| io_error(e, &name))
        } else if meta.is_file() {
            drop(inspected);
            let mut src = crate::platform::openat_file_nofollow(src_parent, src_str)
                .map_err(|e| io_error(e, &name))?;
            let src_meta = self.verify_handle(&src, false, &name)?;
            if !src_meta.is_file() {
                return Err(forbidden(&name));
            }
            let mut dst = crate::platform::create_new_file_at(dst_parent, dst_str, 0o644)
                .map_err(|e| io_error(e, &name))?;
            io::copy(&mut src, &mut dst).map_err(|e| io_error(e, &name))?;
            dst.set_permissions(src_meta.permissions())
                .map_err(|e| io_error(e, &name))
        } else {
            Err(forbidden(&name))
        }
    }

    pub(crate) fn replace_reviewed_file(&self, name: &str, bytes: Option<&[u8]>) -> Result<()> {
        use std::io::Write;
        let (parent, leaf) = self.parent(name, bytes.is_some())?;
        let leaf_str = leaf.to_str().ok_or_else(|| forbidden(name))?;
        if let Some(content) = bytes {
            let existing_perms = match win::nt_open_inspect_nofollow(&parent, leaf_str) {
                Ok(f) => {
                    let meta = f.metadata().map_err(|e| io_error(e, name))?;
                    if win::is_reparse_point(&meta) {
                        return Err(bad(
                            "This is a symbolic link, so it can only be reverted by hand.",
                        ));
                    }
                    if !meta.is_file()
                        || self
                            .protected
                            .refuses_file(&f)
                            .map_err(|_| forbidden(name))?
                    {
                        return Err(forbidden(name));
                    }
                    Some(meta.permissions())
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(e) => return Err(io_error(e, name)),
            };
            let tmp_name = format!(".ppm-rev-{}", uuid::Uuid::new_v4().simple());
            let mut tmp =
                win::nt_create_temp_in(&parent, &tmp_name).map_err(|e| io_error(e, name))?;
            let res = (|| -> io::Result<()> {
                tmp.write_all(content)?;
                if let Some(perms) = existing_perms {
                    tmp.set_permissions(perms)?;
                }
                win::nt_rename_relative(&tmp, &parent, leaf_str, true)
            })();
            if let Err(e) = res {
                let _ = win::nt_delete_open_handle(&tmp);
                return Err(io_error(e, name));
            }
            Ok(())
        } else {
            // Open with DELETE + FILE_OPEN_REPARSE_POINT relative to `parent`, verify not a
            // symlink/directory/protected target, and delete that exact open handle.
            let target = match win::nt_open_for_delete_nofollow(&parent, leaf_str) {
                Ok(f) => f,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(e) => return Err(io_error(e, name)),
            };
            let meta = target.metadata().map_err(|e| io_error(e, name))?;
            if win::is_reparse_point(&meta) {
                return Err(bad(
                    "This is a symbolic link, so it can only be reverted by hand.",
                ));
            }
            if !meta.is_file()
                || self
                    .protected
                    .refuses_file(&target)
                    .map_err(|_| forbidden(name))?
            {
                return Err(forbidden(name));
            }
            win::nt_delete_open_handle(&target).map_err(|e| io_error(e, name))
        }
    }

    pub fn remove(&self, name: &str) -> Result<()> {
        let (dir, leaf) = self.source(name)?;
        let rel = self.relative(name)?;
        self.check_tree_at(&dir, &leaf, &rel)?;
        self.remove_at(&dir, &leaf, &rel)
    }

    fn remove_at(&self, parent: &File, leaf: &OsStr, rel: &Path) -> Result<()> {
        let name = rel.to_string_lossy();
        let full = if rel.is_absolute() {
            rel.to_owned()
        } else {
            self.path.join(rel)
        };
        if windows_path_within_root(&self.private.to_string_lossy(), &full.to_string_lossy())
            || windows_path_within_root(
                &self.private_canonical.to_string_lossy(),
                &full.to_string_lossy(),
            )
            || !self.visible(rel)
        {
            return Err(forbidden(&name));
        }
        let leaf_str = leaf.to_str().ok_or_else(|| forbidden(&name))?;
        let entry =
            win::nt_open_for_delete_nofollow(parent, leaf_str).map_err(|e| io_error(e, &name))?;
        let meta = entry.metadata().map_err(|e| io_error(e, &name))?;
        if self
            .protected
            .refuses_file(&entry)
            .map_err(|_| forbidden(&name))?
        {
            return Err(forbidden(&name));
        }
        if meta.is_dir() && !win::is_reparse_point(&meta) {
            drop(entry);
            let sub = win::nt_open_dir_for_delete_nofollow(parent, leaf_str)
                .map_err(|e| io_error(e, &name))?;
            let sub_meta = sub.metadata().map_err(|e| io_error(e, &name))?;
            if win::is_reparse_point(&sub_meta)
                || self
                    .protected
                    .refuses_file(&sub)
                    .map_err(|_| forbidden(&name))?
            {
                return Err(forbidden(&name));
            }
            for (child, _) in
                crate::platform::read_dir_entries_at(&sub).map_err(|e| io_error(e, &name))?
            {
                let child_rel = rel.join(&child);
                if !self.visible(&child_rel) {
                    return Err(forbidden(&child_rel.to_string_lossy()));
                }
                self.remove_at(&sub, OsStr::new(&child), &child_rel)?;
            }
            win::nt_delete_open_handle(&sub).map_err(|e| io_error(e, &name))
        } else {
            // Regular file or symlink/junction reparse point: delete the entry itself without
            // traversing into any reparse target.
            win::nt_delete_open_handle(&entry).map_err(|e| io_error(e, &name))
        }
    }

    pub(super) fn check_tree(&self, rel: &Path) -> Result<()> {
        let name = rel.to_string_lossy();
        let (parent, leaf) = self.parent(&name, false)?;
        self.check_tree_at(&parent, &leaf, rel)
    }

    fn check_tree_at(&self, parent: &File, leaf: &OsStr, rel: &Path) -> Result<()> {
        let name = rel.to_string_lossy();
        let full = if rel.is_absolute() {
            rel.to_owned()
        } else {
            self.path.join(rel)
        };
        if windows_path_within_root(&self.private.to_string_lossy(), &full.to_string_lossy())
            || windows_path_within_root(
                &self.private_canonical.to_string_lossy(),
                &full.to_string_lossy(),
            )
            || !self.visible(rel)
        {
            return Err(forbidden(&name));
        }
        let leaf_str = leaf.to_str().ok_or_else(|| forbidden(&name))?;
        let entry =
            win::nt_open_inspect_nofollow(parent, leaf_str).map_err(|e| io_error(e, &name))?;
        let meta = entry.metadata().map_err(|e| io_error(e, &name))?;
        if self
            .protected
            .refuses_file(&entry)
            .map_err(|_| forbidden(&name))?
        {
            return Err(forbidden(&name));
        }
        if meta.is_dir() && !win::is_reparse_point(&meta) {
            drop(entry);
            let sub = crate::platform::openat_dir_nofollow(parent, leaf_str)
                .map_err(|e| io_error(e, &name))?;
            if self
                .protected
                .refuses_file(&sub)
                .map_err(|_| forbidden(&name))?
            {
                return Err(forbidden(&name));
            }
            for (child, _) in
                crate::platform::read_dir_entries_at(&sub).map_err(|e| io_error(e, &name))?
            {
                let child_rel = rel.join(&child);
                if !self.visible(&child_rel) {
                    return Err(forbidden(&child_rel.to_string_lossy()));
                }
                self.check_tree_at(&sub, OsStr::new(&child), &child_rel)?;
            }
        }
        Ok(())
    }

    pub fn rename(&self, from: &str, to: &str) -> Result<()> {
        check_windows_reserved_path(to)?;
        let (src, src_name) = self.source(from)?;
        self.check_tree_at(&src, &src_name, &self.relative(from)?)?;
        self.check_destination(from, to)?;
        let (dst, dst_name) = self.parent(to, true)?;
        let src_str = src_name.to_str().ok_or_else(|| forbidden(from))?;
        let dst_str = dst_name.to_str().ok_or_else(|| forbidden(to))?;
        let handle = win::nt_open_for_rename(&src, src_str).map_err(|e| io_error(e, from))?;
        win::nt_rename_relative(&handle, &dst, dst_str, false).map_err(|e| {
            if e.kind() == io::ErrorKind::AlreadyExists {
                bad(format!("Already exists: {to}"))
            } else {
                io_error(e, from)
            }
        })
    }
}

#[cfg(windows)]
pub fn descriptor_path(f: &File) -> PathBuf {
    crate::platform::fd_real_path(f).unwrap_or_default()
}

#[cfg(test)]
mod xplat_tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn windows_path_containment_rejects_prefix_collision_and_unc_mismatch() {
        assert_eq!(strip_windows_verbatim(r"\\?\C:\Users\me\proj"), r"C:\Users\me\proj");
        assert_eq!(strip_windows_verbatim(r"\\?\UNC\srv\share\a"), r"\\srv\share\a");
        assert!(windows_path_within_root(r"\\?\C:\Proj\Sub\a.txt", r"C:\proj"));
        assert!(!windows_path_within_root(r"C:\Proj2\a.txt", r"C:\proj"));
        assert!(!windows_path_within_root(r"C:\Proj\..\secret", r"C:\proj"));
        assert!(!windows_path_within_root(r"\\srv\share\a", r"C:\srv\share"));
    }

    #[test]
    fn handle_relative_ops_resist_parent_swap_to_outside_decoy() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("proj");
        let sub = proj.join("sub");
        let outside = tmp.path().join("outside_decoy");
        let outside_nested = outside.join("nested");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&outside_nested).unwrap();
        std::fs::write(outside.join("victim.txt"), "DO_NOT_TOUCH").unwrap();
        std::fs::write(outside_nested.join("keep.txt"), "KEEP_SUBTREE").unwrap();

        // Pin `sub` via an open directory handle BEFORE swapping workspace `proj/sub` for a
        // symlink pointing to the outside decoy directory.
        let parent = crate::platform::open_dir_nofollow(&sub).unwrap();
        let moved = tmp.path().join("moved_sub");
        std::fs::rename(&sub, &moved).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &sub).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(&outside, &sub).unwrap();

        // Sanity check: pathname resolution now lands inside `outside_decoy`.
        assert_eq!(
            std::fs::read_to_string(proj.join("sub/victim.txt")).unwrap(),
            "DO_NOT_TOUCH"
        );

        // Execute handle-relative create, atomic replace, mkdir, unlink, and recursive remove
        // against the pinned `parent` handle: every mutation must land in `moved_sub` and leave
        // `outside_decoy` untouched.
        let mut created = crate::platform::create_new_file_at(&parent, "created.txt", 0o644)
            .expect("create_new_file_at");
        created.write_all(b"created").unwrap();
        drop(created);

        crate::platform::atomic_replace_file_at(
            &parent,
            "victim.txt",
            b"replaced_in_original",
            None,
            false,
        )
        .expect("atomic_replace_file_at");

        crate::platform::mkdirat_mode(&parent, "nested", 0o755).expect("mkdirat_mode");
        let nested_fd = crate::platform::openat_dir_nofollow(&parent, "nested").unwrap();
        let mut inner =
            crate::platform::create_new_file_at(&nested_fd, "inner.txt", 0o644).unwrap();
        inner.write_all(b"inner").unwrap();
        drop(inner);
        drop(nested_fd);

        crate::platform::unlinkat_file(&parent, "created.txt").expect("unlinkat_file");
        crate::platform::remove_dir_all_at(&parent, "nested").expect("remove_dir_all_at");

        assert_eq!(
            std::fs::read_to_string(outside.join("victim.txt")).unwrap(),
            "DO_NOT_TOUCH",
            "outside decoy file must not be overwritten"
        );
        assert_eq!(
            std::fs::read_to_string(outside_nested.join("keep.txt")).unwrap(),
            "KEEP_SUBTREE",
            "outside decoy subtree must not be removed"
        );
        assert!(
            !outside.join("created.txt").exists(),
            "outside decoy must not receive newly created files"
        );
        assert_eq!(
            std::fs::read_to_string(moved.join("victim.txt")).unwrap(),
            "replaced_in_original"
        );
        assert!(!moved.join("created.txt").exists());
        assert!(!moved.join("nested").exists());
    }

    #[test]
    fn project_confined_refuses_swapped_parent_symlink_to_outside_decoy() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let ppm_home = tmp.path().join("ppm");
        let proj = tmp.path().join("proj");
        let sub = proj.join("sub");
        let outside = tmp.path().join("outside_decoy");
        let outside_dir = outside.join("dir");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&ppm_home).unwrap();
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&outside_dir).unwrap();
        std::fs::write(sub.join("real.txt"), "original").unwrap();
        std::fs::write(outside.join("victim.txt"), "DECOY_SECRET").unwrap();
        std::fs::write(outside_dir.join("keep.txt"), "DECOY_DIR").unwrap();

        let guard = std::sync::Arc::new(crate::protected::Protected::new(&ppm_home, &home).unwrap());
        let root = Project::open(proj.clone(), &ppm_home, "proj", guard)
            .unwrap()
            .confined();
        assert_eq!(root.bytes("sub/real.txt").unwrap(), b"original");

        // Swap workspace `proj/sub` with a symlink pointing to `outside_decoy`.
        let moved = tmp.path().join("moved_sub");
        std::fs::rename(&sub, &moved).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &sub).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(&outside, &sub).unwrap();

        let assert_forbidden = |res: Result<()>, op: &str| match res {
            Err(Failure(StatusCode::FORBIDDEN, _)) => {}
            other => panic!("{op} must return FORBIDDEN after parent swap, got {other:?}"),
        };

        assert_forbidden(root.file("sub/victim.txt").map(drop), "file");
        assert_forbidden(root.bytes("sub/victim.txt").map(drop), "bytes");
        assert_forbidden(root.create("sub/new.txt", false), "create file");
        assert_forbidden(root.create("sub/newdir", true), "create dir");
        assert_forbidden(root.write("sub/victim.txt", &b"pwned"[..]), "write");
        assert_forbidden(
            root.replace_reviewed_file("sub/victim.txt", Some(b"reverted")),
            "replace_reviewed_file write",
        );
        assert_forbidden(
            root.replace_reviewed_file("sub/victim.txt", None),
            "replace_reviewed_file delete",
        );
        assert_forbidden(root.remove("sub/victim.txt"), "remove file");
        assert_forbidden(root.remove("sub/dir"), "remove dir");
        assert_forbidden(root.copy("sub/victim.txt", "copied.txt"), "copy from swapped");
        assert_forbidden(root.rename("sub/victim.txt", "renamed.txt"), "rename from swapped");

        // Outside decoy must remain completely intact.
        assert_eq!(
            std::fs::read_to_string(outside.join("victim.txt")).unwrap(),
            "DECOY_SECRET"
        );
        assert_eq!(
            std::fs::read_to_string(outside_dir.join("keep.txt")).unwrap(),
            "DECOY_DIR"
        );
        assert!(!outside.join("new.txt").exists());
        assert!(!outside.join("newdir").exists());

        // Removing the symlink entry `sub` itself unlinks only the link, never the decoy target.
        root.remove("sub").expect("unlinking symlink itself should succeed");
        assert!(!sub.exists() && std::fs::symlink_metadata(&sub).is_err());
        assert_eq!(
            std::fs::read_to_string(outside.join("victim.txt")).unwrap(),
            "DECOY_SECRET"
        );
        assert_eq!(
            std::fs::read_to_string(outside_dir.join("keep.txt")).unwrap(),
            "DECOY_DIR"
        );
    }

    #[test]
    fn windows_reserved_device_names_refused_with_400_and_lookalikes_allowed() {
        for bad_path in [
            "CON",
            "con",
            "NUL",
            "PRN",
            "AUX",
            "COM1",
            "com9",
            "COM\u{00B9}",
            "com\u{00B2}",
            "COM\u{00B3}.txt",
            "LPT1",
            "lpt9",
            "LPT\u{00B9}",
            "lpt\u{00B2}.log",
            "LPT\u{00B3}:ads",
            "CON.txt",
            "CON .txt",
            "nul.tar.gz",
            "sub/CON.txt",
            r"sub\COM1.log",
            "CON/child.txt",
            "NUL. ",
            "AUX..",
            "CON:stream",
            "NUL :stream",
        ] {
            let err = check_windows_reserved_path(bad_path)
                .expect_err(&format!("expected 400 for {bad_path}"));
            assert_eq!(err.0, StatusCode::BAD_REQUEST, "path={bad_path}");
        }

        for ok_path in [
            "CONSOLE",
            "con_file.txt",
            "mycon.txt",
            "null.txt",
            "COM0",
            "COM10",
            "LPT0",
            "LPT10",
            "nested/renamed.txt",
            r"C:\Users\ppm\work\proj\notes.txt",
        ] {
            assert!(
                check_windows_reserved_path(ok_path).is_ok(),
                "expected allowed for {ok_path}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_project_write_create_rename_copy_refuse_reserved_names_with_400() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let guard = std::sync::Arc::new(crate::protected::Protected::new(&home, &home).unwrap());
        let root = Project::open(proj.clone(), &home, "", guard).unwrap();
        root.write("plain.txt", &b"hello"[..]).unwrap();

        for name in ["CON", "NUL", "COM1", "LPT1", "CON.txt", "sub/PRN.log"] {
            assert_eq!(root.write(name, &b"x"[..]).unwrap_err().0, StatusCode::BAD_REQUEST);
            assert_eq!(root.create(name, false).unwrap_err().0, StatusCode::BAD_REQUEST);
            assert_eq!(root.create(name, true).unwrap_err().0, StatusCode::BAD_REQUEST);
            assert_eq!(root.rename("plain.txt", name).unwrap_err().0, StatusCode::BAD_REQUEST);
            assert_eq!(root.copy("plain.txt", name).unwrap_err().0, StatusCode::BAD_REQUEST);
        }
    }
}
