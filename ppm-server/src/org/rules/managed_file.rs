use super::*;
use std::{
    fs,
    io::{self, Read, Write},
    path::Path,
    process::Stdio,
};

fn replace(dir: &Path, name: &str, text: &str) -> io::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(text.as_bytes())?;
    file.persist(dir.join(name))?;
    Ok(())
}

fn write(project: &Path, text: &str) -> io::Result<()> {
    use std::os::unix::{fs::OpenOptionsExt, io::AsRawFd};
    let dir = project.join(".ppm");
    match fs::create_dir(&dir) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e),
    }
    // A pinned directory descriptor keeps both renames inside the checked directory.
    let fd = fs::OpenOptions::new()
        .read(true)
        .custom_flags((rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::NOFOLLOW).bits() as i32)
        .open(dir)?;
    let pinned = std::path::PathBuf::from(format!("/proc/self/fd/{}", fd.as_raw_fd()));
    replace(&pinned, "manager.md", text)?;
    let path = pinned.join(".gitignore");
    let mut contents = String::new();
    match fs::symlink_metadata(&path) {
        Ok(st) if !st.is_file() => return Ok(()),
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
            f.take(262145).read_to_string(&mut contents)?;
            if contents.len() > 262144 {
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
        replace(&pinned, ".gitignore", &contents)?;
    }
    Ok(())
}

pub(super) fn update(project: &str, text: &str, change: &str) -> Result<(), Failure> {
    let tracked = tokio::runtime::Handle::current().block_on(async {
        let mut cmd = tokio::process::Command::new("git");
        cmd.args(["ls-files", "--error-unmatch", "--", ".ppm/manager.md"])
            .current_dir(project)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        match tokio::time::timeout(std::time::Duration::from_secs(5), cmd.status()).await {
            Ok(Ok(status)) => status.success(),
            _ => true,
        }
    });
    if tracked {
        return if change == "declined" {
            Ok(())
        } else {
            Err(api::bad(
                "Untrack .ppm/manager.md (git rm --cached) to use it as manager rules",
            ))
        };
    }
    if let Err(e) = write(Path::new(project), text) {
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
