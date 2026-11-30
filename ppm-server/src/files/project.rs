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
    [".ppm", ".ppm-rs", ".ppm-backups", ".cloudflared"]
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
}
impl Project {
    pub fn open(path: PathBuf, private: &Path, name: &str) -> Result<Self> {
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
        })
    }
    fn relative(&self, name: &str) -> Result<PathBuf> {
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
                    || matches!(c.as_os_str().to_str(), Some(".git" | "node_modules"))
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
    pub fn file(&self, name: &str) -> Result<File> {
        let f = opened(&self.root, &self.relative(name)?, OFlags::RDONLY, name)?;
        let meta = f.metadata().map_err(|e| io_error(e, name))?;
        if meta.is_dir() {
            return Err(bad("Cannot read a directory"));
        }
        if !meta.is_file() || meta.nlink() != 1 {
            return Err(forbidden(name));
        }
        Ok(f)
    }
    pub fn bytes(&self, name: &str) -> Result<Vec<u8>> {
        let mut buf = Vec::new();
        self.file(name)?
            .read_to_end(&mut buf)
            .map_err(|e| io_error(e, name))?;
        Ok(buf)
    }
    pub fn directory(&self, name: &str) -> Result<File> {
        opened(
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
    fn parent(&self, name: &str, create: bool) -> Result<(File, OsString)> {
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
            dir = opened(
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
        let existing = match opened(&parent, Path::new(&leaf), OFlags::WRONLY, name) {
            Ok(f) => {
                let meta = f.metadata().map_err(|e| io_error(e, name))?;
                if !meta.is_file() || meta.nlink() != 1 {
                    return Err(forbidden(name));
                }
                Some(meta.permissions())
            }
            Err(Failure(StatusCode::NOT_FOUND, _)) => None,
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
    pub fn rename(&self, from: &str, to: &str) -> Result<()> {
        let (src, src_name) = self.parent(from, false)?;
        let (dst, dst_name) = self.parent(to, false)?;
        fs::renameat_with(src, src_name, dst, dst_name, fs::RenameFlags::NOREPLACE)
            .map_err(|e| io_error(e.into(), from))
    }
}
pub fn descriptor_path(f: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", f.as_raw_fd()))
}
