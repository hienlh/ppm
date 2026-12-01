use super::*;
use std::{
    fs,
    io::{self, Read, Write},
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawFd,
    },
    path::{Path, PathBuf},
    process::Stdio,
};

pub(super) const RULES_FILE_MAX_BYTES: usize = 16 * 1024;
const READ_CAP_BYTES: usize = 256 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum FileRead {
    Missing,
    File(String),
    TooLarge { text: Option<String> },
    Unsafe { reason: &'static str, replaceable: bool },
}

fn replace(dir: &Path, name: &str, text: &str) -> io::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(text.as_bytes())?;
    file.persist(dir.join(name))?;
    Ok(())
}

fn pin_existing_dir(project: &Path) -> io::Result<Option<fs::File>> {
    let dir = project.join(".ppm");
    let st = match fs::symlink_metadata(&dir) {
        Ok(st) => st,
        Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => {
            return Ok(None);
        }
        Err(e) => return Err(e),
    };
    if st.file_type().is_symlink() || !st.is_dir() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "dir_unsafe"));
    }
    fs::OpenOptions::new()
        .read(true)
        .custom_flags((rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::NOFOLLOW).bits() as i32)
        .open(dir)
        .map(Some)
}

fn ensure_pinned_dir(project: &Path) -> io::Result<fs::File> {
    let dir = project.join(".ppm");
    match fs::create_dir(&dir) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e),
    }
    // A pinned directory descriptor keeps both renames inside the checked directory.
    fs::OpenOptions::new()
        .read(true)
        .custom_flags((rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::NOFOLLOW).bits() as i32)
        .open(dir)
}

fn ensure_gitignore_in(pinned: &Path) -> io::Result<()> {
    let path = pinned.join(".gitignore");
    let mut contents = String::new();
    match fs::symlink_metadata(&path) {
        Ok(st) if st.file_type().is_symlink() || !st.is_file() => return Ok(()),
        Ok(_) => {
            let f = fs::OpenOptions::new()
                .read(true)
                .custom_flags(
                    (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32,
                )
                .open(&path)?;
            if !f.metadata()?.is_file() {
                return Ok(());
            }
            f.take((READ_CAP_BYTES + 1) as u64).read_to_string(&mut contents)?;
            if contents.len() > READ_CAP_BYTES {
                return Err(io::Error::other("oversize rules gitignore"));
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e),
    }
    let mut changed = false;
    for line in ["/manager.md", "/.gitignore"] {
        if !contents.lines().any(|v| v.trim() == line) {
            if !contents.is_empty() && !contents.ends_with('\n') {
                contents.push('\n');
            }
            contents.push_str(line);
            contents.push('\n');
            changed = true;
        }
    }
    if changed {
        replace(pinned, ".gitignore", &contents)?;
    }
    Ok(())
}

pub(super) fn read_rules_file(project: &Path) -> io::Result<FileRead> {
    let dir_fd = match pin_existing_dir(project) {
        Ok(Some(fd)) => fd,
        Ok(None) => return Ok(FileRead::Missing),
        Err(e) if e.kind() == io::ErrorKind::InvalidInput => {
            return Ok(FileRead::Unsafe {
                reason: "dir_unsafe",
                replaceable: false,
            });
        }
        Err(e) if e.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error())
            || e.raw_os_error() == Some(rustix::io::Errno::NOTDIR.raw_os_error()) =>
        {
            return Ok(FileRead::Unsafe {
                reason: "dir_unsafe",
                replaceable: false,
            });
        }
        Err(e) => return Err(e),
    };
    let pinned = PathBuf::from(format!("/proc/self/fd/{}", dir_fd.as_raw_fd()));
    let path = pinned.join("manager.md");
    let st = match fs::symlink_metadata(&path) {
        Ok(st) => st,
        Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => {
            return Ok(FileRead::Missing);
        }
        Err(e) => return Err(e),
    };
    if st.file_type().is_symlink() {
        return Ok(FileRead::Unsafe {
            reason: "symlink",
            replaceable: true,
        });
    }
    if !st.is_file() {
        return Ok(FileRead::Unsafe {
            reason: "not_a_file",
            replaceable: false,
        });
    }
    if st.nlink() > 1 {
        return Ok(FileRead::Unsafe {
            reason: "hardlink",
            replaceable: true,
        });
    }
    if st.len() > READ_CAP_BYTES as u64 {
        return Ok(FileRead::TooLarge { text: None });
    }
    let file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(&path)
    {
        Ok(f) => f,
        Err(e) if e.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) => {
            return Ok(FileRead::Unsafe {
                reason: "symlink",
                replaceable: true,
            });
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(FileRead::Missing),
        Err(e) => return Err(e),
    };
    let fmeta = file.metadata()?;
    if !fmeta.is_file() {
        return Ok(FileRead::Unsafe {
            reason: "not_a_file",
            replaceable: false,
        });
    }
    if fmeta.nlink() > 1 {
        return Ok(FileRead::Unsafe {
            reason: "hardlink",
            replaceable: true,
        });
    }
    let mut bytes = Vec::new();
    file.take((READ_CAP_BYTES + 1) as u64).read_to_end(&mut bytes)?;
    if bytes.len() > READ_CAP_BYTES {
        return Ok(FileRead::TooLarge { text: None });
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    if bytes.len() > RULES_FILE_MAX_BYTES {
        return Ok(FileRead::TooLarge { text: Some(text) });
    }
    Ok(FileRead::File(text))
}

pub(super) fn write_rules_file(project: &Path, text: &str) -> io::Result<()> {
    let fd = ensure_pinned_dir(project)?;
    let pinned = PathBuf::from(format!("/proc/self/fd/{}", fd.as_raw_fd()));
    replace(&pinned, "manager.md", text)?;
    ensure_gitignore_in(&pinned)
}

pub(super) fn ensure_gitignore(project: &Path) -> io::Result<()> {
    let fd = ensure_pinned_dir(project)?;
    let pinned = PathBuf::from(format!("/proc/self/fd/{}", fd.as_raw_fd()));
    ensure_gitignore_in(&pinned)
}

pub(super) async fn tracked_status(project: &str) -> &'static str {
    let mut cmd = tokio::process::Command::new("git");
    cmd.args(["ls-files", "--error-unmatch", "--", ".ppm/manager.md"])
        .current_dir(project)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(_) => return "untracked",
    };
    match tokio::time::timeout(std::time::Duration::from_secs(5), child.wait()).await {
        Ok(Ok(status)) => {
            if status.success() {
                "tracked"
            } else {
                "untracked"
            }
        }
        Ok(Err(_)) => "untracked",
        Err(_) => {
            let _ = child.kill().await;
            "unknown"
        }
    }
}

pub(super) fn update(project: &str, text: &str, change: &str) -> Result<(), Failure> {
    let status = tokio::runtime::Handle::current().block_on(tracked_status(project));
    if status != "untracked" {
        return if change == "declined" {
            Ok(())
        } else {
            Err(api::bad(
                "Untrack .ppm/manager.md (git rm --cached) to use it as manager rules",
            ))
        };
    }
    if let Err(e) = write_rules_file(Path::new(project), text) {
        if change == "user_edit" {
            return Err(Failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not write .ppm/manager.md".into(),
            ));
        }
        eprintln!("Could not synchronize manager rules file: {e}");
    }
    Ok(())
}
