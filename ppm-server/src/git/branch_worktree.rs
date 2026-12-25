//! Branch Review with uncommitted changes (`GET /git/branch-diff?uncommitted=1`): the merge base against the working tree, so staged,
//! unstaged and untracked files are reviewed with what the branch committed. Ignored files never show.
//!
//! `git diff <commit>` reads tracked files from disk but does not know untracked ones. They are added with intent-to-add to a **copy**
//! of the index, so the user's index is never written and no untracked content enters the object database (`add -N` writes only the
//! empty blob).
use super::*;
use std::{
    ffi::OsString,
    fs::FileTimes,
    path::Path as Dir,
    process::Stdio,
    time::Duration,
};
use tokio::io::AsyncWriteExt;

/// One deadline for the whole comparison, its retry included. It is under the 30 s the web client waits for an answer, so the
/// message below reaches the tab.
const DEADLINE: Duration = Duration::from_secs(25);
/// Past this many untracked files the comparison is refused: it would take too long to repeat on every change.
const MAX_UNTRACKED: usize = 10_000;
/// `git add` calls one comparison may spend narrowing down a path it cannot add.
const MAX_ADD_CALLS: usize = 64;

struct Ran {
    ok: bool,
    stdout: Vec<u8>,
    stderr: String,
}

fn internal(message: impl ToString) -> Failure {
    Failure(StatusCode::INTERNAL_SERVER_ERROR, message.to_string())
}

/// `git` in `repo`, against `index` when one is given. Writes nothing on its own: optional locks are off.
async fn run(repo: &Dir, index: Option<&Dir>, args: &[&str], input: Option<Vec<u8>>) -> Result<Ran, Failure> {
    let cwd = subprocess_cwd(repo)?;
    let mut command = tokio::process::Command::new("git");
    command
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("LC_ALL", "C")
        .current_dir(&cwd)
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(index) = index {
        command.env("GIT_INDEX_FILE", index);
    }
    let mut child = command.spawn().map_err(internal)?;
    let stdin = child.stdin.take();
    // Written while the output is read: a long list of paths would otherwise fill both pipes and stop both sides.
    let write = async move {
        if let (Some(mut stdin), Some(input)) = (stdin, input) {
            // A git that stops reading has already failed, and its status says why.
            let _ = stdin.write_all(&input).await;
        }
    };
    let (_, output) = tokio::join!(write, child.wait_with_output());
    let output = output.map_err(internal)?;
    Ok(Ran {
        ok: output.status.success(),
        stdout: output.stdout,
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

/// The trimmed output of a call that has to succeed.
async fn text(repo: &Dir, index: Option<&Dir>, args: &[&str]) -> Result<String, Failure> {
    let ran = run(repo, index, args, None).await?;
    if !ran.ok {
        return Err(internal(ran.stderr.trim()));
    }
    Ok(String::from_utf8_lossy(&ran.stdout).into_owned())
}

/// Past `deadline` the work is dropped, which kills its git process and removes its scratch folder, and nothing is tried again.
async fn within<T>(deadline: Duration, work: impl std::future::Future<Output = Result<T, Failure>>) -> Result<T, Failure> {
    tokio::time::timeout(deadline, work)
        .await
        .unwrap_or_else(|_| Err(internal("git took longer than 25 seconds to compare the working tree.")))
}

/// The answer of `branch-diff` with `uncommitted=1`, or `None` when `head` is not what the working tree holds.
pub(super) async fn compare(repo: &Dir, base: &str, head: &str) -> Result<Option<Value>, Failure> {
    within(DEADLINE, async {
        if !available(repo, head).await? {
            return Ok(None);
        }
        diff(repo, base, head).await.map(Some)
    })
    .await
}

/// Whether `head` is what the working tree of `repo` holds: the branch checked out there, in a folder that is the top of that work
/// tree. A project folder inside a repository answers no, because git names files from the top and the viewer from the folder.
async fn available(repo: &Dir, head: &str) -> Result<bool, Failure> {
    let current = run(repo, None, &["symbolic-ref", "-q", "HEAD"], None).await?;
    let current = String::from_utf8_lossy(&current.stdout);
    if current.trim().strip_prefix("refs/heads/") != Some(head) {
        return Ok(false);
    }
    let top = run(repo, None, &["rev-parse", "--show-toplevel"], None).await?;
    if !top.ok {
        return Ok(false);
    }
    let top = String::from_utf8_lossy(&top.stdout);
    let top = Dir::new(top.trim_end_matches(['\n', '\r']));
    Ok(matches!((top.canonicalize(), repo.canonicalize()), (Ok(a), Ok(b)) if a == b))
}

/// Untracked files that are not ignored. A nested repository (listed as `dir/`) is left out.
async fn untracked(repo: &Dir) -> Result<Vec<Vec<u8>>, Failure> {
    let ran = run(repo, None, &["ls-files", "--others", "--exclude-standard", "-z"], None).await?;
    if !ran.ok {
        return Err(internal(ran.stderr.trim()));
    }
    let files: Vec<Vec<u8>> = ran
        .stdout
        .split(|&b| b == 0)
        .filter(|p| !p.is_empty() && !p.ends_with(b"/"))
        .map(<[u8]>::to_vec)
        .collect();
    if files.len() > MAX_UNTRACKED {
        return Err(bad(format!(
            "{} untracked files are too many to review. Add the generated ones to .gitignore, or turn off uncommitted changes.",
            files.len()
        )));
    }
    Ok(files)
}

/// A copy of the index of `repo` at `copy`, with the same modification time. Git compares that time with each file's to decide
/// whether to read the file again; a newer copy makes it miss an edit of the same size made just after a `git add`.
async fn copy_index(repo: &Dir, copy: &Dir) -> Result<(), Failure> {
    let path = text(repo, None, &["rev-parse", "--git-path", "index"]).await?;
    let source = repo.join(path.trim_end_matches(['\n', '\r']));
    let copy = copy.to_owned();
    tokio::task::spawn_blocking(move || {
        // The time is read before the bytes: an index replaced in between then looks older than it is, which only makes git
        // read more files.
        let modified = match std::fs::metadata(&source) {
            Ok(m) => m.modified()?,
            // A repository with no index yet: git reads a missing file as an empty one.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        std::fs::copy(&source, &copy)?;
        std::fs::File::options()
            .write(true)
            .open(&copy)?
            .set_times(FileTimes::new().set_modified(modified))
    })
    .await
    .map_err(internal)?
    .map_err(internal)
}

/// Adds `paths` to `index` with intent-to-add. One that vanished since it was listed fails the whole `git add`, so a failed list
/// is split until the others are in.
async fn intend_to_add(repo: &Dir, index: &Dir, paths: &[Vec<u8>]) -> Result<(), Failure> {
    let mut pending = vec![paths];
    let mut calls = 0;
    while let Some(part) = pending.pop() {
        if part.is_empty() {
            continue;
        }
        let mut input = part.join(&0);
        input.push(0);
        let ran = run(
            repo,
            Some(index),
            // A split index would write a shared index file into the repository's own `.git`.
            &["-c", "core.splitIndex=false", "--literal-pathspecs", "add", "-N", "--pathspec-from-file=-", "--pathspec-file-nul"],
            Some(input),
        )
        .await?;
        calls += 1;
        if ran.ok {
            continue;
        }
        if calls >= MAX_ADD_CALLS {
            return Err(internal(ran.stderr.trim()));
        }
        if part.len() > 1 {
            let (a, b) = part.split_at(part.len() / 2);
            pending.extend([a, b]);
        }
    }
    Ok(())
}

async fn hash_one(repo: &Dir, path: &str) -> Result<Option<String>, Failure> {
    let ran = run(repo, None, &["hash-object", "--", path], None).await?;
    Ok(ran.ok.then(|| String::from_utf8_lossy(&ran.stdout).trim().to_owned()))
}

/// Fills the blob git leaves as zeros for a file it has only on disk, so a "reviewed" tick can tell when that file changes. Nothing
/// is written to the object database. A file that cannot be read keeps its zeros.
async fn fill_blobs(repo: &Dir, rows: &mut [Value]) -> Result<(), Failure> {
    let mut listed: Vec<(usize, String)> = vec![];
    for (i, row) in rows.iter_mut().enumerate() {
        let unhashed = row["blob"].as_str().is_some_and(|b| b.bytes().all(|c| c == b'0'));
        if row["status"] == "D" || !unhashed {
            continue;
        }
        let Some(path) = row["path"].as_str().map(str::to_owned) else { continue };
        let full = repo.join(&path);
        let Ok(meta) = std::fs::symlink_metadata(&full) else { continue };
        if meta.is_symlink() {
            // Git stores a link as the text it points at; hashing the path would follow it.
            let Ok(target) = std::fs::read_link(&full) else { continue };
            let bytes = OsString::from(target).into_encoded_bytes();
            let ran = run(repo, None, &["hash-object", "--stdin"], Some(bytes)).await?;
            if ran.ok {
                row["blob"] = json!(String::from_utf8_lossy(&ran.stdout).trim());
            }
        } else if meta.is_file() {
            // `--stdin-paths` reads one path a line, and unquotes a line that starts with a quote.
            if path.contains(['\n', '\r']) || path.starts_with('"') {
                if let Some(hash) = hash_one(repo, &path).await? {
                    row["blob"] = json!(hash);
                }
            } else {
                listed.push((i, path));
            }
        }
    }
    if listed.is_empty() {
        return Ok(());
    }
    let input: String = listed.iter().map(|(_, p)| format!("{p}\n")).collect();
    let ran = run(repo, None, &["hash-object", "--stdin-paths"], Some(input.into_bytes())).await?;
    let out = String::from_utf8_lossy(&ran.stdout);
    let hashes: Vec<&str> = out.lines().collect();
    if ran.ok && hashes.len() == listed.len() {
        for ((i, _), hash) in listed.iter().zip(hashes) {
            rows[*i]["blob"] = json!(hash);
        }
    } else {
        // One file gone stops the batch; each is asked for alone so no hash can land on another row.
        for (i, path) in &listed {
            if let Some(hash) = hash_one(repo, path).await? {
                rows[*i]["blob"] = json!(hash);
            }
        }
    }
    Ok(())
}

async fn attempt(repo: &Dir, merge_base: &str) -> Result<(Vec<Value>, usize), Failure> {
    let others = untracked(repo).await?;
    // Removed when this returns, by any path, and when the request is dropped.
    let scratch = tempfile::tempdir().map_err(internal)?;
    let index = if others.is_empty() {
        None
    } else {
        let index = scratch.path().join("index");
        copy_index(repo, &index).await?;
        intend_to_add(repo, &index, &others).await?;
        Some(index)
    };
    let index = index.as_deref();
    let diff = ["-c", "core.splitIndex=false", "diff", "--no-ext-diff", "--no-textconv", "-z", "-M"];
    let stats = text(repo, index, &[&diff[..], &["--numstat", merge_base, "--"]].concat()).await?;
    let raw = text(repo, index, &[&diff[..], &["--raw", "--no-abbrev", merge_base, "--"]].concat()).await?;
    let mut rows = branch::rows(&stats, &raw);
    // A conflicted file can be listed as unmerged and as modified; it is one file to review.
    let mut seen = std::collections::HashSet::new();
    rows.reverse();
    rows.retain(|r| seen.insert(r["path"].as_str().unwrap_or_default().to_owned()));
    for row in &mut rows {
        if row["status"] == "U" {
            row["status"] = json!("M");
        }
    }
    let omitted = branch::sort_and_cap(&mut rows)?;
    fill_blobs(repo, &mut rows).await?;
    Ok((rows, omitted))
}

/// The comparison itself, for a `head` [`available`] accepted.
async fn diff(repo: &Dir, base: &str, head: &str) -> Result<Value, Failure> {
    let merge_base = run(repo, None, &["merge-base", base, "HEAD"], None).await?;
    if !merge_base.ok {
        return Err(bad(format!("\"{base}\" and \"{head}\" have no common ancestor.")));
    }
    let merge_base = String::from_utf8_lossy(&merge_base.stdout).trim().to_owned();
    let head_commit = text(repo, None, &["rev-parse", "HEAD"]).await?.trim().to_owned();
    // Once more when it fails: a file removed while git was reading it stops the whole diff.
    let (files, omitted) = match attempt(repo, &merge_base).await {
        Ok(done) => done,
        Err(e) if e.0 == StatusCode::BAD_REQUEST => return Err(e),
        Err(_) => attempt(repo, &merge_base).await?,
    };
    Ok(json!({"base":base,"head":head,"mode":"three-dot","mergeBase":merge_base,"headCommit":head_commit,"omitted":omitted,"files":files,"uncommitted":true}))
}

// The tests build their repository with symlinks and file names Windows cannot hold (a newline, a quote).
#[cfg(all(test, unix))]
#[path = "branch_worktree_tests.rs"]
mod tests;
