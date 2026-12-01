use crate::api::{bad, Failure};
use axum::http::StatusCode;
use rustix::fs::{self, Mode, OFlags, ResolveFlags};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Read},
    os::fd::AsRawFd,
    os::unix::fs::MetadataExt,
    path::{Component, Path, PathBuf},
};

type Result<T> = std::result::Result<T, Failure>;
fn forbidden(name: &str) -> Failure {
    Failure(StatusCode::FORBIDDEN, format!("Access denied: {name}"))
}
fn denied_part(name: &OsStr) -> bool {
    [
        ".ppm",
        ".ppm-rs",
        ".ppm-backups",
        ".ppm-rs-backups",
        ".cloudflared",
    ]
    .iter()
    .any(|v| name == OsStr::new(v))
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
pub struct Project {
    root: File,
    pub path: PathBuf,
    private: PathBuf,
    protected: std::sync::Arc<crate::protected::Protected>,
    project_scope: bool,
    confine_targets: bool,
}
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
    pub fn file(&self, name: &str) -> Result<File> {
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
    pub(crate) fn replace_reviewed_file(&self,name:&str,bytes:Option<&[u8]>) -> Result<()> {
        use std::io::Write;
        let (parent,leaf) = self.parent(name,bytes.is_some())?;
        let entry = descriptor_path(&parent).join(&leaf);
        match std::fs::symlink_metadata(&entry) {
            Ok(meta) if meta.is_symlink() => return Err(bad("This is a symbolic link, so it can only be reverted by hand.")),
            Ok(meta) if !meta.is_file() || self.protected.refuses(&meta).map_err(|_|forbidden(name))? => return Err(forbidden(name)),
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(io_error(e,name)),
            _ => {}
        }
        if let Some(content) = bytes {
            let mut tmp = tempfile::NamedTempFile::new_in(descriptor_path(&parent)).map_err(|e|io_error(e,name))?;
            tmp.write_all(content).map_err(|e|io_error(e,name))?;
            if let Ok(meta) = std::fs::symlink_metadata(&entry) {
                tmp.as_file().set_permissions(meta.permissions()).map_err(|e|io_error(e,name))?;
            }
            tmp.persist(entry).map_err(|e|io_error(e.error,name))?;
        } else if let Err(e) = std::fs::remove_file(entry) {
            if e.kind() != io::ErrorKind::NotFound { return Err(io_error(e,name)); }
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
pub fn descriptor_path(f: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", f.as_raw_fd()))
}
