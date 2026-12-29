//! ppm/336: checks a citation a chat gives for a memory, `commit:<hash>`, `tag:<name>` or `file:<path>` in its project. Only
//! fixed git arguments and a file lookup run: nothing taken from the memory's text is ever executed.
use std::{
    path::{Component, Path},
    process::{Command, Stdio},
};

fn git(project: &Path, args: &[&str]) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(project)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Whether what `cited` names exists in the project.
pub(crate) fn found(project: &Path, cited: &str) -> bool {
    let Some((kind, name)) = cited.split_once(':') else { return false };
    if name.is_empty() || name.len() > 300 || name.chars().any(char::is_control) {
        return false;
    }
    match kind {
        "commit" => (7..=64).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_hexdigit()) && git(project, &["cat-file", "-e", &format!("{name}^{{commit}}")]),
        // `show-ref --verify` takes the full ref name literally: no `~`, `^` or option can slip through.
        "tag" => git(project, &["show-ref", "--verify", "--quiet", &format!("refs/tags/{name}")]),
        "file" => {
            let path = Path::new(name);
            path.components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
                && match (project.canonicalize(), project.join(path).canonicalize()) {
                    (Ok(root), Ok(file)) => file.starts_with(&root) && file.is_file(),
                    _ => false,
                }
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_commit_tag_or_file_that_exists_in_the_project_is_found() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        std::fs::write(p.join("a.txt"), "x").unwrap();
        for args in [&["init", "-q"][..], &["add", "a.txt"], &["-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-q", "-m", "c"], &["tag", "v1"]] {
            assert!(git(p, args), "{args:?}");
        }
        let head = Command::new("git").arg("-C").arg(p).args(["rev-parse", "HEAD"]).output().unwrap();
        let head = String::from_utf8(head.stdout).unwrap().trim().to_owned();
        for yes in [format!("commit:{}", &head[..10]), "tag:v1".into(), "file:a.txt".into()] {
            assert!(found(p, &yes), "{yes}");
        }
        let outside = tempfile::NamedTempFile::new().unwrap();
        std::os::unix::fs::symlink(outside.path(), p.join("out")).unwrap();
        for no in ["commit:0000000000", "commit:HEAD", "tag:v2", "tag:v1^{commit}", "file:b.txt", "file:../a.txt", "file:out", "file:/etc/hostname", "run:ls", "v1"] {
            assert!(!found(p, no), "{no}");
        }
    }
}
