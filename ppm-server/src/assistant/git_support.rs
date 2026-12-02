//! What the Assistant's git tools read that no PPM route answers: which of a repository's own hooks an operation would run,
//! exactly where a push goes, the staged content as one comparable string, which files a discard's journal would keep no copy
//! of, and the one filter every git error passes through before the agent sees it (`git-hooks-present.ts`,
//! `git-workflow.service.ts`, `git-discard-journal.service.ts`, `hide-remote-urls.ts`; pin `b22b8718`).
use regex::Regex;
use std::{
    path::{Component, Path, PathBuf},
    process::Stdio,
    sync::OnceLock,
};

// ---- remote URLs ----

fn url_like() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r#"(?i)(?-u:\b)[a-z][a-z0-9+.-]*://[^\s'"<>`]+"#).unwrap())
}
fn scp_like() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"(?-u:\b)[A-Za-z0-9_.+-]+@[A-Za-z0-9_.-]+:[A-Za-z0-9_./~+-]+").unwrap())
}

/// A remote's URL can carry a token (`https://user:token@host/…`) and git repeats it in its own errors, so anything that shows
/// a git error to an AI passes through here first.
pub(crate) fn hide_remote_urls(text: &str) -> String {
    let once = url_like().replace_all(text, "<remote URL hidden>");
    scp_like().replace_all(&once, "<remote URL hidden>").into_owned()
}

/// `name` as git takes a branch or tag name, or why not: no dash or plus first (a `+` would read as a forced refspec to a
/// later push), no range, nothing git forbids.
pub(crate) fn assert_ref(value: &str, label: &str) -> Result<String, String> {
    let s = value.trim();
    if s.is_empty() || s.starts_with(['-', '+']) || s.contains("..") || s.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f || "~^:?*[]\\".contains(c)) {
        return Err(format!("Invalid git ref for {label}: \"{s}\""));
    }
    Ok(s.to_owned())
}

// ---- running git ----

struct Ran {
    ok: bool,
    stdout: String,
}
async fn run(repo: &Path, args: &[&str], env: &[(&str, &str)]) -> Option<Ran> {
    let mut cmd = tokio::process::Command::new("git");
    cmd.args(args).env("GIT_TERMINAL_PROMPT", "0").env("LC_ALL", "C").current_dir(repo).stdin(Stdio::null()).kill_on_drop(true);
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd.output().await.ok()?;
    Some(Ran { ok: out.status.success(), stdout: String::from_utf8_lossy(&out.stdout).into_owned() })
}
async fn git(repo: &Path, args: &[&str]) -> Result<String, String> {
    let mut cmd = tokio::process::Command::new("git");
    cmd.args(args).env("GIT_TERMINAL_PROMPT", "0").env("LC_ALL", "C").current_dir(repo).stdin(Stdio::null()).kill_on_drop(true);
    let out = cmd.output().await.map_err(|e| e.to_string())?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(if err.is_empty() { format!("git {} exited with {}", args.first().copied().unwrap_or(""), out.status.code().unwrap_or(-1)) } else { err });
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

// ---- hooks ----

/// The hooks an operation can run, and where they live.
#[derive(Debug, PartialEq)]
pub(crate) struct Present {
    /// The hooks that exist, in the order asked for.
    pub hooks: Vec<String>,
    /// Relative to the repository when inside it (`.husky`, `.git/hooks`), else absolute.
    pub where_: String,
    /// Hooks the incoming commit adds to a tracked hooks folder: `None` = not asked, `Some(None)` = git could not list it.
    pub incoming: Option<Option<Vec<String>>>,
}

fn is_file(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file())
}

/// Husky 9 points `core.hooksPath` at `.husky/_`, which holds a stub for every hook name plus the `h` runner; each stub runs
/// `.husky/<name>` only when that file exists, so the parent folder is what counts.
pub(crate) fn effective_hooks_dir(dir: &Path) -> PathBuf {
    if dir.file_name().is_some_and(|n| n == "_") && is_file(&dir.join("h")) {
        return dir.parent().map(Path::to_path_buf).unwrap_or_else(|| dir.to_path_buf());
    }
    dir.to_path_buf()
}
pub(crate) fn hooks_in(dir: &Path, names: &[&str]) -> Vec<String> {
    let dir = effective_hooks_dir(dir);
    names.iter().filter(|n| is_file(&dir.join(n))).map(|n| (*n).to_owned()).collect()
}
/// The folder git takes hooks from: `core.hooksPath` when set, else the repository's `hooks` folder.
async fn hooks_dir(repo: &Path) -> Option<PathBuf> {
    let r = run(repo, &["rev-parse", "--git-path", "hooks"], &[]).await?;
    let out = r.stdout.trim();
    if !r.ok || out.is_empty() {
        return None;
    }
    let p = PathBuf::from(out);
    Some(if p.is_absolute() { p } else { repo.join(p) })
}
fn lexical(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}
/// The hooks of `names` this repository has, and where; None when git could not say where its hooks live (the card then says
/// they may run).
pub(crate) async fn hooks_present(repo: &Path, names: &[&str]) -> Option<Present> {
    let dir = hooks_dir(repo).await?;
    let real = lexical(&effective_hooks_dir(&dir));
    let root = lexical(repo);
    let where_ = match real.strip_prefix(&root) {
        Ok(rel) if !rel.as_os_str().is_empty() => rel.to_string_lossy().replace('\\', "/"),
        _ => real.to_string_lossy().into_owned(),
    };
    Some(Present { hooks: hooks_in(&dir, names), where_, incoming: None })
}
/// Of `names`, the hooks any of `commits` holds in the tracked hooks folder `where_`, read from the commits' trees. An
/// absolute folder is outside the repository, so no commit can bring a hook there. None when git could not list a commit's folder.
pub(crate) async fn hooks_in_commits(repo: &Path, commits: &[String], names: &[&str], where_: &str) -> Option<Vec<String>> {
    if where_.is_empty() || Path::new(where_).is_absolute() || where_.starts_with("..") || where_ == ".git" || where_.starts_with(".git/") {
        return Some(vec![]);
    }
    let mut found: Vec<String> = vec![];
    let spec = format!("{where_}/");
    for commit in commits {
        let r = run(repo, &["ls-tree", "--name-only", commit, "--", &spec], &[("GIT_LITERAL_PATHSPECS", "1")]).await?;
        if !r.ok {
            return None;
        }
        for line in r.stdout.lines() {
            if let Some(name) = line.trim().rsplit('/').next().filter(|n| !n.is_empty()) {
                found.push(name.to_owned());
            }
        }
    }
    Some(names.iter().filter(|n| found.iter().any(|f| f == *n)).map(|n| (*n).to_owned()).collect())
}

// ---- where a push goes ----

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PushTarget {
    pub branch: String,
    pub remote: String,
    pub remote_branch: String,
    /// `refs/heads/<branch>:refs/heads/<remoteBranch>`, exactly as git receives it.
    pub refspec: String,
}
const HEADS: &str = "refs/heads/";

/// HEAD's full ref, or None when HEAD is detached.
async fn current_branch_ref(repo: &Path) -> Option<String> {
    let r = run(repo, &["symbolic-ref", "-q", "HEAD"], &[]).await?;
    let out = r.stdout.trim().to_owned();
    (r.ok && out.starts_with(HEADS) && out.len() > HEADS.len()).then_some(out)
}
async fn config_value(repo: &Path, key: &str) -> String {
    match run(repo, &["config", "--get", key], &[]).await {
        Some(r) if r.ok => r.stdout.trim().to_owned(),
        _ => String::new(),
    }
}
/// The configured remotes, less any whose name git would read as an option.
async fn remote_names(repo: &Path) -> Result<Vec<String>, String> {
    Ok(git(repo, &["remote"]).await?.lines().map(str::trim).filter(|r| !r.is_empty() && !r.starts_with('-')).map(str::to_owned).collect())
}

/// Where pushing the current branch to its upstream goes: the upstream's own remote and branch. Refused when HEAD is detached,
/// there is no upstream, or the upstream is not a branch of a named remote.
pub(crate) async fn upstream_push_target(repo: &Path) -> Result<PushTarget, String> {
    let Some(r) = current_branch_ref(repo).await else { return Err("HEAD is detached: check out a branch to push it.".into()) };
    let branch = r[HEADS.len()..].to_owned();
    let remote = config_value(repo, &format!("branch.{branch}.remote")).await;
    let merge = config_value(repo, &format!("branch.{branch}.merge")).await;
    if remote.is_empty() || merge.is_empty() {
        return Err(format!("{branch} has no upstream to push to."));
    }
    if remote == "." {
        return Err(format!("{branch}'s upstream is a local branch, not a remote one."));
    }
    if !remote_names(repo).await?.contains(&remote) {
        return Err(format!("{branch}'s upstream remote \"{remote}\" is not a configured remote."));
    }
    if !merge.starts_with(HEADS) || merge.len() == HEADS.len() {
        return Err(format!("{branch}'s upstream ({merge}) is not a branch."));
    }
    Ok(PushTarget { remote_branch: merge[HEADS.len()..].to_owned(), refspec: format!("{r}:{merge}"), branch, remote })
}

/// Where publishing the current branch goes: `origin` if the repository has it, otherwise its first remote, under the
/// branch's own name.
pub(crate) async fn publish_target(repo: &Path) -> Result<PushTarget, String> {
    let Some(r) = current_branch_ref(repo).await else { return Err("HEAD is detached: check out a branch to publish it.".into()) };
    let remotes = remote_names(repo).await?;
    let remote = if remotes.iter().any(|x| x == "origin") { "origin".to_owned() } else { remotes.first().cloned().ok_or("This repository has no remote to publish to.")? };
    let branch = r[HEADS.len()..].to_owned();
    Ok(PushTarget { remote_branch: branch.clone(), refspec: format!("{r}:{r}"), branch, remote })
}

/// The staged content itself, as one comparable string: every staged path with the mode and blob id the index holds for it.
/// Line counts alone cannot tell content restaged with the same counts, or any change to a binary file, from what was staged.
pub(crate) async fn staged_index_signature(repo: &Path) -> Result<String, String> {
    git_with_env(repo, &["diff", "--cached", "--raw", "-z", "--no-abbrev", "--no-renames"], &[("GIT_OPTIONAL_LOCKS", "0")]).await
}
async fn git_with_env(repo: &Path, args: &[&str], env: &[(&str, &str)]) -> Result<String, String> {
    let r = run(repo, args, env).await.ok_or_else(|| "git could not be started".to_owned())?;
    if r.ok {
        Ok(r.stdout)
    } else {
        Err(format!("git {} failed", args.first().copied().unwrap_or("")))
    }
}

// ---- the discard journal ----

const MAX_FILE_BYTES: u64 = 20 * 1024 * 1024;
const MAX_ENTRY_BYTES: u64 = 100 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NotKept {
    NotAFile,
    TooLarge,
    OverTotal,
}
fn not_kept_reason(is_file: bool, size: u64, total: u64) -> Option<NotKept> {
    if !is_file {
        return Some(NotKept::NotAFile);
    }
    if size > MAX_FILE_BYTES {
        return Some(NotKept::TooLarge);
    }
    (total + size > MAX_ENTRY_BYTES).then_some(NotKept::OverTotal)
}

/// Which of `paths` the discard journal would keep no copy of, in the order the route hands it the files, without reading any
/// file. A path that is gone needs no copy; one that cannot be resolved is listed too, since nothing could be kept of it.
pub(crate) fn predict_not_kept(repo: &Path, paths: &[String]) -> Result<Vec<(String, NotKept)>, String> {
    let root = std::fs::canonicalize(repo).unwrap_or_else(|_| repo.to_path_buf());
    let mut out = vec![];
    let mut total = 0u64;
    for path in paths {
        if path.is_empty() || path.contains('\0') || path.split(['/', '\\']).any(|s| s == "..") || Path::new(path).is_absolute() {
            return Err(format!("\"{path}\" is not a path inside the repository."));
        }
        if path.split(['/', '\\']).next() == Some(".git") {
            return Err(format!("Refusing to touch \"{path}\"."));
        }
        let abs = root.join(path);
        let parent_real = match abs.parent().map(std::fs::canonicalize) {
            Some(Ok(p)) => p,
            // A directory that is gone: nothing there to copy.
            _ => continue,
        };
        if !crate::storage::platform_win::path_starts_with(&parent_real, &root)
            || crate::storage::platform_win::path_starts_with(&parent_real, &root.join(".git"))
        {
            return Err(format!("\"{path}\" is outside the repository."));
        }
        let meta = match std::fs::symlink_metadata(&abs) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                out.push((path.clone(), NotKept::NotAFile));
                continue;
            }
        };
        if crate::storage::platform_win::is_symlink_or_reparse(&meta) {
            continue;
        }
        match not_kept_reason(meta.is_file(), meta.len(), total) {
            Some(r) => out.push((path.clone(), r)),
            None => total += meta.len(),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_remote_url_never_reaches_the_agent() {
        assert_eq!(hide_remote_urls("fatal: https://user:ghp_secret@github.com/o/r.git/ not found"), "fatal: <remote URL hidden> not found");
        assert_eq!(hide_remote_urls("ssh://git@host:22/r and git@github.com:owner/repo.git"), "<remote URL hidden> and <remote URL hidden>");
        assert_eq!(hide_remote_urls("nothing to hide: a@b"), "nothing to hide: a@b");
        assert_eq!(hide_remote_urls("HTTP://x.example/p"), "<remote URL hidden>");
    }

    #[test]
    fn refs_are_checked_the_way_git_and_the_route_check_them() {
        assert_eq!(assert_ref(" feature/x ", "name").unwrap(), "feature/x");
        for bad in ["", " ", "-f", "+main", "a..b", "a\nb", "a~1", "a^", "a:b", "a?b", "a*b", "a[b", "a\\b", "a\u{7f}b"] {
            assert!(assert_ref(bad, "name").is_err(), "{bad:?}");
        }
        assert_eq!(assert_ref("+x", "from").unwrap_err(), "Invalid git ref for from: \"+x\"");
    }

    #[test]
    fn the_discard_journal_keeps_what_it_can_and_the_card_can_say_so() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("d")).unwrap();
        std::fs::write(root.join("a.txt"), "x").unwrap();
        std::fs::write(root.join("d/b.txt"), vec![0u8; 30]).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc", root.join("link")).unwrap();
        let big = std::fs::File::create(root.join("big.bin")).unwrap();
        big.set_len(MAX_FILE_BYTES + 1).unwrap();
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut paths: Vec<String> = ["a.txt", "gone.txt", "gone/dir.txt", "big.bin", "d", "d/b.txt"]
            .map(str::to_owned)
            .to_vec();
        #[cfg(unix)]
        paths.push("link".into());
        let got = predict_not_kept(&root, &paths).unwrap();
        assert_eq!(got, vec![("big.bin".into(), NotKept::TooLarge), ("d".into(), NotKept::NotAFile)]);
        // The total cap counts what earlier files would take.
        assert_eq!(not_kept_reason(true, 10, MAX_ENTRY_BYTES - 5), Some(NotKept::OverTotal));
        assert_eq!(not_kept_reason(true, 5, MAX_ENTRY_BYTES - 5), None);
        for bad in ["../x", "a/../../x", "/etc/passwd", ".git/config", ""] {
            assert!(predict_not_kept(&root, &[bad.into()]).is_err(), "{bad}");
        }
        #[cfg(unix)]
        {
            std::fs::create_dir_all(root.join("real")).unwrap();
            std::os::unix::fs::symlink("/etc", root.join("real/escape")).unwrap();
            assert!(predict_not_kept(&root, &["real/escape/passwd".into()]).unwrap_err().contains("outside the repository"));
        }
    }

    #[test]
    fn husky_stubs_say_nothing_and_the_tracked_folder_is_what_counts() {
        let tmp = tempfile::tempdir().unwrap();
        let hooks = tmp.path().join(".husky/_");
        std::fs::create_dir_all(&hooks).unwrap();
        std::fs::write(hooks.join("h"), "").unwrap();
        std::fs::write(hooks.join("pre-commit"), "").unwrap();
        std::fs::write(tmp.path().join(".husky/commit-msg"), "").unwrap();
        assert_eq!(effective_hooks_dir(&hooks), tmp.path().join(".husky"));
        assert_eq!(hooks_in(&hooks, &["pre-commit", "commit-msg", "post-commit"]), vec!["commit-msg".to_owned()]);
        let plain = tmp.path().join(".git/hooks");
        std::fs::create_dir_all(&plain).unwrap();
        std::fs::write(plain.join("pre-commit"), "").unwrap();
        std::fs::write(plain.join("pre-commit.sample"), "").unwrap();
        assert_eq!(hooks_in(&plain, &["pre-commit", "pre-push"]), vec!["pre-commit".to_owned()]);
    }

    async fn repo_with_remote() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().canonicalize().unwrap().join("r");
        std::fs::create_dir_all(&repo).unwrap();
        for args in [
            vec!["init", "-q", "-b", "main"],
            vec!["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "one"],
            vec!["remote", "add", "up", "https://example.invalid/r.git"],
        ] {
            git(&repo, &args).await.unwrap();
        }
        (tmp, repo)
    }

    #[tokio::test]
    async fn a_push_names_the_remote_and_the_full_refspec() {
        let (_tmp, repo) = repo_with_remote().await;
        let t = publish_target(&repo).await.unwrap();
        assert_eq!((t.remote.as_str(), t.branch.as_str(), t.remote_branch.as_str(), t.refspec.as_str()), ("up", "main", "main", "refs/heads/main:refs/heads/main"));
        assert_eq!(upstream_push_target(&repo).await.unwrap_err(), "main has no upstream to push to.");
        git(&repo, &["remote", "add", "origin", "https://example.invalid/o.git"]).await.unwrap();
        assert_eq!(publish_target(&repo).await.unwrap().remote, "origin");
        git(&repo, &["config", "branch.main.remote", "up"]).await.unwrap();
        git(&repo, &["config", "branch.main.merge", "refs/heads/release"]).await.unwrap();
        let t = upstream_push_target(&repo).await.unwrap();
        assert_eq!((t.remote.as_str(), t.refspec.as_str()), ("up", "refs/heads/main:refs/heads/release"));
        git(&repo, &["config", "branch.main.remote", "."]).await.unwrap();
        assert_eq!(upstream_push_target(&repo).await.unwrap_err(), "main's upstream is a local branch, not a remote one.");
        git(&repo, &["config", "branch.main.remote", "gone"]).await.unwrap();
        assert!(upstream_push_target(&repo).await.unwrap_err().contains("is not a configured remote"));
        git(&repo, &["checkout", "-q", "--detach"]).await.unwrap();
        assert_eq!(publish_target(&repo).await.unwrap_err(), "HEAD is detached: check out a branch to publish it.");
        assert_eq!(upstream_push_target(&repo).await.unwrap_err(), "HEAD is detached: check out a branch to push it.");
    }

    #[tokio::test]
    async fn hooks_are_found_where_git_says_and_a_commit_can_bring_one() {
        let (_tmp, repo) = repo_with_remote().await;
        std::fs::write(repo.join(".git/hooks/pre-commit"), "").unwrap();
        let p = hooks_present(&repo, &["pre-commit", "commit-msg"]).await.unwrap();
        assert_eq!((p.hooks, p.where_.as_str()), (vec!["pre-commit".to_owned()], ".git/hooks"));
        git(&repo, &["config", "core.hooksPath", ".husky"]).await.unwrap();
        std::fs::create_dir_all(repo.join(".husky")).unwrap();
        std::fs::write(repo.join(".husky/commit-msg"), "").unwrap();
        git(&repo, &["add", "-f", ".husky/commit-msg"]).await.unwrap();
        git(&repo, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-m", "hooks"]).await.unwrap();
        let p = hooks_present(&repo, &["pre-commit", "commit-msg"]).await.unwrap();
        assert_eq!((p.hooks.clone(), p.where_.as_str()), (vec!["commit-msg".to_owned()], ".husky"));
        assert_eq!(hooks_in_commits(&repo, &["HEAD".into()], &["pre-commit", "commit-msg"], &p.where_).await, Some(vec!["commit-msg".to_owned()]));
        assert_eq!(hooks_in_commits(&repo, &["HEAD".into()], &["commit-msg"], "/abs/hooks").await, Some(vec![]));
        assert_eq!(hooks_in_commits(&repo, &["HEAD".into()], &["commit-msg"], ".git/hooks").await, Some(vec![]));
        assert_eq!(hooks_in_commits(&repo, &["nosuchcommit".into()], &["commit-msg"], ".husky").await, None);
    }

    #[tokio::test]
    async fn the_staged_signature_follows_the_content_not_the_line_counts() {
        let (_tmp, repo) = repo_with_remote().await;
        std::fs::write(repo.join("f"), "aaa\n").unwrap();
        git(&repo, &["add", "f"]).await.unwrap();
        let before = staged_index_signature(&repo).await.unwrap();
        std::fs::write(repo.join("f"), "bbb\n").unwrap();
        git(&repo, &["add", "f"]).await.unwrap();
        assert_ne!(staged_index_signature(&repo).await.unwrap(), before, "same counts, other content");
    }
}
