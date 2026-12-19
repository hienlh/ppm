use super::*;
use std::{
    fs,
    io::{self, Read},
    path::Path,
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

fn replace_at(dir: &fs::File, name: &str, text: &str) -> io::Result<()> {
    crate::platform::atomic_replace_file_at(dir, name, text.as_bytes(), Some(0o644), false)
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
    if crate::platform::is_symlink_or_reparse(&st) || !st.is_dir() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "dir_unsafe"));
    }
    crate::platform::open_dir_nofollow(&dir).map(Some)
}

fn ensure_pinned_dir(project: &Path) -> io::Result<fs::File> {
    let dir = project.join(".ppm");
    match fs::create_dir(&dir) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e),
    }
    // A pinned directory handle keeps both writes/renames inside the checked directory.
    crate::platform::open_dir_nofollow(&dir)
}

fn ensure_gitignore_at(dir: &fs::File) -> io::Result<()> {
    let mut contents = String::new();
    match crate::platform::entry_kind_at(dir, ".gitignore") {
        Ok(crate::platform::DirEntryKind::File) => {
            let f = crate::platform::openat_file_nofollow(dir, ".gitignore")?;
            if !f.metadata()?.is_file() {
                return Ok(());
            }
            f.take((READ_CAP_BYTES + 1) as u64).read_to_string(&mut contents)?;
            if contents.len() > READ_CAP_BYTES {
                return Err(io::Error::other("oversize rules gitignore"));
            }
        }
        Ok(_) => return Ok(()),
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
        replace_at(dir, ".gitignore", &contents)?;
    }
    Ok(())
}

pub(super) fn read_rules_file(project: &Path) -> io::Result<FileRead> {
    let dir_fd = match pin_existing_dir(project) {
        Ok(Some(fd)) => fd,
        Ok(None) => return Ok(FileRead::Missing),
        Err(e) if e.kind() == io::ErrorKind::InvalidInput || crate::platform::is_eloop_or_notdir(&e) => {
            return Ok(FileRead::Unsafe {
                reason: "dir_unsafe",
                replaceable: false,
            });
        }
        Err(e) => return Err(e),
    };
    match crate::platform::entry_kind_at(&dir_fd, "manager.md") {
        Ok(crate::platform::DirEntryKind::File) => (),
        Ok(crate::platform::DirEntryKind::Symlink) => {
            return Ok(FileRead::Unsafe {
                reason: "symlink",
                replaceable: true,
            });
        }
        Ok(_) => {
            return Ok(FileRead::Unsafe {
                reason: "not_a_file",
                replaceable: false,
            });
        }
        Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => {
            return Ok(FileRead::Missing);
        }
        Err(e) => return Err(e),
    }
    let file = match crate::platform::openat_file_nofollow(&dir_fd, "manager.md") {
        Ok(f) => f,
        Err(e) if crate::platform::is_eloop_or_notdir(&e) => {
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
    if crate::platform::file_nlink(&file)? > 1 {
        return Ok(FileRead::Unsafe {
            reason: "hardlink",
            replaceable: true,
        });
    }
    if fmeta.len() > READ_CAP_BYTES as u64 {
        return Ok(FileRead::TooLarge { text: None });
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
    replace_at(&fd, "manager.md", text)?;
    ensure_gitignore_at(&fd)
}

pub(super) fn ensure_gitignore(project: &Path) -> io::Result<()> {
    let fd = ensure_pinned_dir(project)?;
    ensure_gitignore_at(&fd)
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

/// `known` is `tracked_status(project)` asked before the caller opened its database transaction: git can take up to
/// 5 s, and every other write in PPM would wait behind it. Without it git is asked here.
pub(super) fn update(project: &str, text: &str, change: &str, known: Option<&'static str>) -> Result<(), Failure> {
    let status = match known {
        Some(status) => status,
        None => tokio::runtime::Handle::current().block_on(tracked_status(project)),
    };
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
        plog!(Warn, "org-rules", "", "Could not synchronize manager rules file: {e}");
    }
    Ok(())
}
