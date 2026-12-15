//! One git worktree per night item, outside the project folder, and PPM's own checkpoint commits in it
//! (ppm/162 design §5.3).
//!
//! Outside the project so the project's file index, watchers and search never walk a second copy (with its own
//! `node_modules`). Commits are PPM's, not the agent's: after every run, and before the night ends. They respect
//! `.gitignore`, run the repository's hooks (no `--no-verify`), and leave out large files and anything named like a
//! secret, reporting what they left out.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Below this much free space on the worktree's disk, no new worktree is made (`/home` is btrfs on this host and has
/// run out of metadata twice).
#[cfg(not(test))]
pub(crate) const MIN_FREE_BYTES: u64 = 20 * 1024 * 1024 * 1024;
/// A test's temporary disk is not the one a night runs on.
#[cfg(test)]
pub(crate) const MIN_FREE_BYTES: u64 = 0;
/// Files larger than this are left out of a checkpoint.
pub(crate) const MAX_FILE_BYTES: u64 = 5 * 1024 * 1024;
pub(crate) const BRANCH_PREFIX: &str = "overnight/";

pub(crate) fn root(home: &Path) -> PathBuf {
    home.join("overnight")
}

pub(crate) fn item_dir(home: &Path, project: &str, night: &str, slug: &str) -> PathBuf {
    root(home).join(safe(project)).join(night).join(safe(slug))
}

pub(crate) fn branch_name(night: &str, slug: &str) -> String {
    format!("{BRANCH_PREFIX}{}/{}", night.replace('-', ""), safe(slug))
}

/// A slug: lowercase ASCII letters, digits and dashes, at most 40.
pub(crate) fn safe(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
        if out.len() >= 40 {
            break;
        }
    }
    let out = out.trim_matches('-').to_owned();
    if out.is_empty() { "item".into() } else { out }
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map_err(|e| format!("git did not start: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    } else {
        Err(format!("git {}: {}", args.first().unwrap_or(&""), String::from_utf8_lossy(&out.stderr).trim()))
    }
}

/// Free bytes on the disk holding `dir` (or its nearest existing parent).
pub(crate) fn free_bytes(dir: &Path) -> Option<u64> {
    let mut d = dir;
    while !d.exists() {
        d = d.parent()?;
    }
    let out = Command::new("df").args(["--output=avail", "-B1"]).arg(d).output().ok()?;
    String::from_utf8_lossy(&out.stdout).lines().nth(1)?.trim().parse().ok()
}

/// Makes the item's worktree on a new branch off `base` (a ref or SHA of `repo`); answers the base SHA.
pub(crate) fn create(repo: &Path, dir: &Path, branch: &str, base: &str, min_free: u64) -> Result<String, String> {
    if let Some(free) = free_bytes(dir) {
        if free < min_free {
            return Err(format!("only {} GB free on the worktree disk (needs 20)", free / 1_000_000_000));
        }
    }
    let sha = git(repo, &["rev-parse", "--verify", &format!("{base}^{{commit}}")])?;
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("cannot make {}: {e}", parent.display()))?;
    }
    git(repo, &["worktree", "add", "-b", branch, &dir.to_string_lossy(), &sha])?;
    Ok(sha)
}

/// The branch checked out in the project's own folder, else its HEAD SHA: what a night's items start from.
pub(crate) fn current_base(repo: &Path) -> Result<String, String> {
    match git(repo, &["symbolic-ref", "--short", "-q", "HEAD"]) {
        Ok(b) if !b.is_empty() => Ok(b),
        _ => git(repo, &["rev-parse", "HEAD"]),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Checkpoint {
    Saved { sha: String, left_out: Vec<String> },
    NothingNew,
    Failed(String),
}

fn secret_name(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_lowercase();
    name.starts_with(".env")
        || name.ends_with(".pem")
        || name.ends_with(".key")
        || name.ends_with(".p12")
        || name.ends_with(".pfx")
        || name == "id_rsa"
        || name == "id_ed25519"
        || name.contains("credentials")
        || name.contains("secret")
}

/// Commits everything new in the worktree as PPM, leaving out large files and secret-looking names. Only on the
/// item's own `branch`: a chat that checked out a commit (detached HEAD) or another branch gets nothing committed,
/// so a checkpoint never lands where no branch keeps it or on a branch the night did not make.
pub(crate) fn checkpoint(dir: &Path, branch: &str, message: &str) -> Checkpoint {
    match git(dir, &["symbolic-ref", "-q", "--short", "HEAD"]) {
        Ok(head) if head == branch => {}
        Ok(head) => return Checkpoint::Failed(format!("the worktree is on {head}, not {branch}; nothing was committed")),
        Err(_) => return Checkpoint::Failed(format!("the worktree's HEAD is detached from {branch}; nothing was committed")),
    }
    if let Err(e) = git(dir, &["add", "-A"]) {
        return Checkpoint::Failed(e);
    }
    let staged = match git(dir, &["diff", "--cached", "--name-only", "-z", "--diff-filter=AM"]) {
        Ok(s) => s,
        Err(e) => return Checkpoint::Failed(e),
    };
    let mut left_out = Vec::new();
    for f in staged.split('\0').filter(|f| !f.is_empty()) {
        let big = std::fs::metadata(dir.join(f)).map(|m| m.len() > MAX_FILE_BYTES).unwrap_or(false);
        if big || secret_name(f) {
            let _ = git(dir, &["rm", "--cached", "-q", "--", f]);
            left_out.push(f.to_owned());
        }
    }
    if git(dir, &["diff", "--cached", "--quiet"]).is_ok() {
        return if left_out.is_empty() { Checkpoint::NothingNew } else { Checkpoint::Saved { sha: String::new(), left_out } };
    }
    match git(dir, &["-c", "user.name=PPM Overnight", "-c", "user.email=overnight@ppm.local", "commit", "-q", "-m", message]) {
        Ok(_) => Checkpoint::Saved { sha: git(dir, &["rev-parse", "HEAD"]).unwrap_or_default(), left_out },
        Err(e) => Checkpoint::Failed(e),
    }
}

/// `N files changed, +A −D` between the base and the branch.
pub(crate) fn diff_stat(dir: &Path, base: &str) -> String {
    git(dir, &["diff", "--shortstat", &format!("{base}..HEAD")]).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        let g = |a: &[&str]| assert!(Command::new("git").arg("-C").arg(d.path()).args(a).output().unwrap().status.success(), "{a:?}");
        g(&["init", "-q", "-b", "main"]);
        std::fs::write(d.path().join("a.txt"), "a\n").unwrap();
        std::fs::write(d.path().join(".gitignore"), "target/\n").unwrap();
        g(&["add", "-A"]);
        g(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-m", "init"]);
        d
    }

    #[test]
    fn names_are_safe() {
        assert_eq!(safe("Fix invoice rounding (export)!"), "fix-invoice-rounding-export");
        assert_eq!(safe("../../etc"), "etc");
        assert_eq!(safe("ü"), "item");
        assert_eq!(branch_name("2026-12-15", "Fix X"), "overnight/20261215/fix-x");
        let p = item_dir(Path::new("/h"), "nesku", "2026-12-15", "a/b");
        assert_eq!(p, Path::new("/h/overnight/nesku/2026-12-15/a-b"));
    }

    #[test]
    fn worktree_and_checkpoints() {
        let r = repo();
        let outer = tempfile::tempdir().unwrap();
        let dir = outer.path().join("nesku/2026-12-15/fix");
        assert_eq!(current_base(r.path()).unwrap(), "main");
        let sha = create(r.path(), &dir, "overnight/20261215/fix", "main", 0).unwrap();
        assert_eq!(sha.len(), 40);
        assert_eq!(checkpoint(&dir, "overnight/20261215/fix", "nothing"), Checkpoint::NothingNew);
        std::fs::write(dir.join("b.txt"), "b\n").unwrap();
        std::fs::write(dir.join(".env.local"), "TOKEN=x\n").unwrap();
        std::fs::create_dir_all(dir.join("target")).unwrap();
        std::fs::write(dir.join("target/out"), "ignored\n").unwrap();
        std::fs::write(dir.join("big.bin"), vec![0u8; (MAX_FILE_BYTES + 1) as usize]).unwrap();
        match checkpoint(&dir, "overnight/20261215/fix", "overnight: run 1") {
            Checkpoint::Saved { sha, mut left_out } => {
                assert_eq!(sha.len(), 40);
                left_out.sort();
                assert_eq!(left_out, vec![".env.local".to_owned(), "big.bin".to_owned()]);
            }
            c => panic!("{c:?}"),
        }
        let files = git(&dir, &["show", "--name-only", "--format=", "HEAD"]).unwrap();
        assert_eq!(files, "b.txt");
        assert_eq!(git(&dir, &["log", "-1", "--format=%an"]).unwrap(), "PPM Overnight");
        assert!(diff_stat(&dir, &sha).contains("1 file changed"));
        // The main checkout is untouched and still on main.
        assert_eq!(git(r.path(), &["symbolic-ref", "--short", "HEAD"]).unwrap(), "main");
        assert!(!r.path().join("b.txt").exists());
        // The same branch twice is refused by git, not overwritten.
        assert!(create(r.path(), &outer.path().join("again"), "overnight/20261215/fix", "main", 0).is_err());

        // A chat that detaches HEAD (`git checkout <sha>`) or moves to another branch gets no checkpoint (review nit).
        let tip = git(&dir, &["rev-parse", "HEAD"]).unwrap();
        git(&dir, &["checkout", "-q", &sha]).unwrap();
        std::fs::write(dir.join("c.txt"), "c\n").unwrap();
        assert!(matches!(checkpoint(&dir, "overnight/20261215/fix", "run 2"), Checkpoint::Failed(e) if e.contains("detached")));
        git(&dir, &["checkout", "-q", "-b", "elsewhere"]).unwrap();
        assert!(matches!(checkpoint(&dir, "overnight/20261215/fix", "run 2"), Checkpoint::Failed(e) if e.contains("elsewhere")));
        assert_eq!(git(&dir, &["rev-parse", "overnight/20261215/fix"]).unwrap(), tip, "the night's branch did not move");
        assert_eq!(git(&dir, &["rev-parse", "HEAD"]).unwrap(), sha, "nothing was committed anywhere");
    }
}
