use serde_json::{json, Value};
use std::{fs, path::Path};

const IGNORE: &[&str] = &[
    ".git",
    ".ppm",
    ".ppm-rs",
    "node_modules",
    "bower_components",
    "vendor",
    "target",
    "__pycache__",
    ".venv",
    "venv",
    ".tox",
    ".gradle",
    ".m2",
    ".cargo",
    ".rustup",
    ".cache",
    ".npm",
    ".pnpm",
    ".yarn",
    ".bun",
    ".next",
    ".nuxt",
    ".svelte-kit",
    ".terraform",
    ".idea",
    ".vscode",
    ".Trash",
];

/// A `.git` file is one line (`gitdir: …`); anything larger is not one.
const MAX_DOT_GIT_FILE_BYTES: u64 = 4096;

/// True when `dir` is the working tree of a repository, worktree or submodule (`isGitRepo`).
///
/// The test git itself makes, not merely "a `.git` exists". A `.git` folder left by an interrupted
/// `git init`, or copied in from a template, can hold `hooks/` and `description` and nothing else;
/// git calls that "not a git repository", and counting it as one made every git surface ask git
/// about it every few seconds and get a failure back each time. It also hid the real repositories
/// below it, because a root that "is" a repository is never walked.
///
/// A `.git` directory needs `HEAD`, `objects` and `refs` (git's `is_git_directory`). A `.git` file
/// (a linked worktree or a submodule) has to name a git directory that is still there: a worktree
/// whose main checkout was deleted leaves exactly such a file behind.
pub(crate) fn is_git_repo(dir: &Path) -> bool {
    let dot_git = dir.join(".git");
    let Ok(meta) = fs::metadata(&dot_git) else {
        return false;
    };
    if meta.is_dir() {
        return ["HEAD", "objects", "refs"].iter().all(|entry| dot_git.join(entry).exists());
    }
    if !meta.is_file() || meta.len() > MAX_DOT_GIT_FILE_BYTES {
        return false;
    }
    let Ok(text) = fs::read_to_string(&dot_git) else {
        return false;
    };
    // `^gitdir:\s*(.+?)\s*$` on any line; a relative `gitdir:` (a submodule's `../.git/modules/x`)
    // is relative to the file's folder.
    text.lines()
        .find_map(|line| line.strip_prefix("gitdir:"))
        .map(str::trim)
        .filter(|target| !target.is_empty())
        .is_some_and(|target| dir.join(target).join("HEAD").exists())
}

pub fn list(root: &Path) -> Value {
    list_with_display_and_limit(root, root, 20_000)
}

/// Scans `scan_root` on disk (already validated/canonicalized) while projecting reported `root`
/// and child `path` values onto `display_root` (the registered spelling). Never follows or
/// re-opens `display_root` during the walk.
pub(crate) fn list_with_display(scan_root: &Path, display_root: &Path) -> Value {
    list_with_display_and_limit(scan_root, display_root, 20_000)
}

pub(crate) fn list_with_limit(root: &Path, remaining: usize) -> Value {
    list_with_display_and_limit(root, root, remaining)
}

pub(crate) fn list_with_display_and_limit(
    scan_root: &Path,
    display_root: &Path,
    mut remaining: usize,
) -> Value {
    let display_root = crate::platform::strip_windows_verbatim_path(display_root);
    let mut repos = Vec::new();
    let is_repo = is_git_repo(scan_root);

    if is_repo {
        repos.push(json!({"path":&display_root,"name":display_root.file_name().unwrap_or(display_root.as_os_str()).to_string_lossy(),"relative":"."}));
    } else {
        walk(scan_root, &display_root, scan_root, 1, &mut remaining, &mut repos);
        repos.sort_by_key(|v| {
            let rel = v["relative"].as_str().unwrap_or("");
            (rel.matches('/').count(), rel.to_lowercase())
        });
    }
    let mut result = json!({"root":display_root,"rootIsRepo":is_repo,"repos":repos});
    if remaining == 0 {
        result["truncated"] = json!(true);
    }
    result
}

fn walk(
    scan_root: &Path,
    display_root: &Path,
    dir: &Path,
    depth: u8,
    remaining: &mut usize,
    repos: &mut Vec<Value>,
) {
    if depth > 2 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if *remaining == 0 {
            return;
        }
        *remaining -= 1;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if IGNORE.contains(&name.as_ref()) || !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let path = entry.path();
        if is_git_repo(&path) {
            let rel = path.strip_prefix(scan_root).unwrap_or(&path);
            let display_path = display_root.join(rel);
            repos.push(json!({"path":display_path,"name":name,"relative":rel}));
        } else {
            walk(scan_root, display_root, &path, depth + 1, remaining, repos);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn list_strips_windows_verbatim_prefix_from_root() {
        let out = list(Path::new(r"\\?\C:\Users\ppm\proj"));
        assert_eq!(out["root"], r"C:\Users\ppm\proj");
        let unicode = list(Path::new(r"\\?\C:\Đồ án\proj"));
        assert_eq!(unicode["root"], r"C:\Đồ án\proj");
        let unc = list(Path::new(r"\\?\UNC\srv\share\proj"));
        assert_eq!(unc["root"], r"\\srv\share\proj");
        let vol = r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\";
        assert_eq!(list(Path::new(vol))["root"], vol);
    }

    fn git_dir(at: &Path) {
        fs::create_dir_all(at.join("objects")).unwrap();
        fs::create_dir_all(at.join("refs")).unwrap();
        fs::write(at.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    }

    /// `git-repo-discovery.test.ts` (TS 8c79795b3): the test git makes, not "a `.git` exists".
    #[test]
    fn a_repository_is_what_git_calls_one() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        // A `.git` folder with only hooks and a description (an interrupted `git init`) is not one.
        let stub = root.join("stub");
        fs::create_dir_all(stub.join(".git").join("hooks")).unwrap();
        fs::write(stub.join(".git").join("description"), "x").unwrap();
        assert!(!is_git_repo(&stub));

        let real = root.join("real");
        git_dir(&real.join(".git"));
        assert!(is_git_repo(&real));

        // A linked worktree's `.git` file counts only while the git directory it names exists.
        let linked = root.join("linked");
        fs::create_dir_all(&linked).unwrap();
        let worktree_git = real.join(".git").join("worktrees").join("linked");
        fs::create_dir_all(&worktree_git).unwrap();
        fs::write(worktree_git.join("HEAD"), "x").unwrap();
        fs::write(linked.join(".git"), format!("gitdir: {}\n", worktree_git.display())).unwrap();
        assert!(is_git_repo(&linked));
        fs::remove_dir_all(&worktree_git).unwrap();
        assert!(!is_git_repo(&linked));

        // A submodule's relative `gitdir:` is relative to the `.git` file's folder.
        let sub = real.join("sub");
        fs::create_dir_all(&sub).unwrap();
        git_dir(&real.join(".git").join("modules").join("sub"));
        fs::write(sub.join(".git"), "gitdir: ../.git/modules/sub\n").unwrap();
        assert!(is_git_repo(&sub));

        // A `.git` file that is not a `gitdir:` line, or is far too big, is not one.
        let junk = root.join("junk");
        fs::create_dir_all(&junk).unwrap();
        fs::write(junk.join(".git"), "hello\n").unwrap();
        assert!(!is_git_repo(&junk));
        fs::write(junk.join(".git"), format!("gitdir: {}\n{}", worktree_git.display(), "x".repeat(5000))).unwrap();
        assert!(!is_git_repo(&junk));

        // Discovery walks past the stub root to the repositories below it.
        let listed = list(root);
        assert_eq!(listed["rootIsRepo"], false);
        let names: Vec<_> = listed["repos"].as_array().unwrap().iter().map(|r| r["name"].as_str().unwrap().to_owned()).collect();
        assert!(names.contains(&"real".to_owned()) && !names.contains(&"stub".to_owned()), "{names:?}");
    }
}
