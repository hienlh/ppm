pub(crate) mod message;
mod blame;
mod blob;
mod branch;
mod branch_worktree;
pub(crate) use branch::{branch_diff, reference as checked_ref};
mod changes;
mod discard;
mod draft;
mod hunks;
mod operation;
mod refs;
mod remote;
mod stash;
use crate::{
    api::{self, bad, Failure, Reply},
    Server,
};
use axum::{
    extract::{OriginalUri, Path, Query, State},
    http::StatusCode,
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};
use std::{collections::HashMap, path::PathBuf};

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/project/{name}/git/commit-message", post(message::generate))
        .route("/api/project/{name}/git/discards", get(discard::list))
        .route("/api/project/{name}/git/discard", post(discard::discard))
        .route(
            "/api/project/{name}/git/discard-hunks",
            post(discard::discard),
        )
        .route("/api/project/{name}/git/discard/undo", post(discard::undo))
        .route("/api/project/{name}/git/file-diff", get(blob::file_diff))
        .merge(changes::routes())
        .route(
            "/api/project/{name}/git/operation/abort",
            post(operation::change),
        )
        .route(
            "/api/project/{name}/git/operation/continue",
            post(operation::change),
        )
        .route("/api/project/{name}/git/commit/undo", post(draft::undo))
        .route("/api/projects/git/clone", post(remote::clone_project))
        .route("/api/project/{name}/git/branch-diff", get(branch::compare))
        .route("/api/project/{name}/git/graph", get(refs::graph))
        .route("/api/project/{name}/git/pr-url", get(refs::pr_url))
        .route("/api/project/{name}/git/blame", get(blame::blame))
        .route("/api/project/{name}/git/commit-line", get(blame::detail))
        .route("/api/project/{name}/git/hunks", get(hunks::list))
        .route("/api/project/{name}/git/stage-hunks", post(hunks::apply))
        .route("/api/project/{name}/git/unstage-hunks", post(hunks::apply))
        .route("/api/project/{name}/git/index-base", get(blob::index_base))
        .route("/api/project/{name}/git/branches", get(refs::branches))
        .route("/api/project/{name}/git/refs", get(refs::refs))
        .route("/api/project/{name}/git/file-blob", get(blob::raw))
        .route("/api/project/{name}/git/file-full-diff", get(blob::full))
        .route(
            "/api/project/{name}/git/commit-draft",
            get(draft::get_draft).put(draft::put_draft),
        )
        .route("/api/project/{name}/git/commit", post(draft::commit))
        .route(
            "/api/project/{name}/git/worktree/add",
            post(worktree_action),
        )
        .route(
            "/api/project/{name}/git/worktree/remove",
            post(worktree_action),
        )
        .route(
            "/api/project/{name}/git/worktree/prune",
            post(worktree_action),
        )
        .route("/api/project/{name}/git/stashes", get(stash::get_list))
        .route("/api/project/{name}/git/stash", post(stash::change))
        .route("/api/project/{name}/git/stash/pop", post(stash::change))
        .route("/api/project/{name}/git/stash/apply", post(stash::change))
        .route("/api/project/{name}/git/stash/drop", post(stash::change))
        .route(
            "/api/project/{name}/git/branch/create",
            post(branch::change),
        )
        .route("/api/project/{name}/git/checkout", post(branch::change))
        .route(
            "/api/project/{name}/git/branch/delete",
            post(branch::change),
        )
        .route("/api/project/{name}/git/merge", post(branch::change))
        .route("/api/project/{name}/git/cherry-pick", post(branch::change))
        .route("/api/project/{name}/git/revert", post(branch::change))
        .route("/api/project/{name}/git/tag", post(branch::change))
        .route("/api/project/{name}/git/fetch", post(remote::handle))
        .route("/api/project/{name}/git/push", post(remote::handle))
        .route("/api/project/{name}/git/pull", post(remote::handle))
        .route("/api/project/{name}/git/publish", post(remote::handle))
        .route("/api/project/{name}/git/status", get(status))
        .route("/api/project/{name}/git/worktrees", get(worktrees))
        .route("/api/project/{name}/git/diff", get(diff))
        .route("/api/project/{name}/git/diff-stat", get(diff))
        .route("/api/project/{name}/git/stage", post(stage))
        .route("/api/project/{name}/git/unstage", post(stage))
        .layer(axum::middleware::from_fn(not_a_git_repo_answer))
}

/// The `code` on a git route's error body when git found no repository there (`NOT_A_GIT_REPO_CODE`).
pub(crate) const NOT_A_GIT_REPO_CODE: &str = "NOT_A_GIT_REPO";
/// What the response says instead of git's own `fatal: …` line (`NOT_A_GIT_REPO_MESSAGE`).
const NOT_A_GIT_REPO_MESSAGE: &str = "This folder is not a git repository.";
/// The `?repo=` guard's refusal, which keeps its 400 but carries the code too.
const REPO_NOT_A_GIT_REPO: &str = "repo is not a git repository";

/// True only for git's "found no repository at all" wording (`isNotAGitRepoMessage`): `fatal: not a
/// git repository (or any of the parent directories): .git`, or `(or any parent up to mount point …)`
/// when the search stopped at a filesystem boundary. Not the bare phrase: a valid repository whose
/// submodule lost its git directory fails `git status` with `fatal: not a git repository:
/// s/../.git/modules/s`, and that repository still answers `git log` and `git blame`. Git runs with
/// `LC_ALL=C` here, so its wording is always the English one.
pub(crate) fn is_not_a_git_repo_message(message: &str) -> bool {
    use std::sync::OnceLock;
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| {
        regex::Regex::new(r"(?i)not a git repository \(or any (?:of the parent directories|parent up to mount point)")
            .expect("not-a-git-repo regex")
    })
    .is_match(message)
}

/// How a git route answers when the git command behind it failed (`gitFailure`). Git finding no
/// repository is not a server fault: the folder is simply not one, and saying so with a 500 turned
/// the UI's status poll into a stream of server errors (one project produced over two thousand a
/// day). That case becomes a 409 with a `code` the browser recognises and stops asking on, `detail`
/// keeping git's own words; the `?repo=` guard's 400 gets the same `code`. Every other response
/// passes through untouched. Main 8c79795b3 (ppm/160).
async fn not_a_git_repo_answer(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let response = next.run(req).await;
    let status = response.status();
    if status != StatusCode::INTERNAL_SERVER_ERROR && status != StatusCode::BAD_REQUEST {
        return response;
    }
    let (parts, body) = response.into_parts();
    // Error bodies are a short JSON envelope; anything bigger is not one of ours to rewrite.
    let Ok(bytes) = axum::body::to_bytes(body, 1 << 20).await else {
        return (parts.status, parts.headers, "").into_response();
    };
    let error = serde_json::from_slice::<Value>(&bytes)
        .ok()
        .and_then(|v| v["error"].as_str().map(str::to_owned));
    match error {
        Some(message) if status == StatusCode::INTERNAL_SERVER_ERROR && is_not_a_git_repo_message(&message) => (
            StatusCode::CONFLICT,
            Json(json!({"ok":false,"error":NOT_A_GIT_REPO_MESSAGE,"code":NOT_A_GIT_REPO_CODE,"detail":message.trim()})),
        )
            .into_response(),
        Some(message) if status == StatusCode::BAD_REQUEST && message == REPO_NOT_A_GIT_REPO => (
            StatusCode::BAD_REQUEST,
            Json(json!({"ok":false,"error":REPO_NOT_A_GIT_REPO,"code":NOT_A_GIT_REPO_CODE})),
        )
            .into_response(),
        _ => axum::response::Response::from_parts(parts, axum::body::Body::from(bytes)),
    }
}

type Params = HashMap<String, String>;

async fn repo(s: Server, name: String, params: &Params) -> Result<PathBuf, Failure> {
    let root = PathBuf::from(api::db(s, move |db| api::project_path(db, &name)).await?);
    let Some(path) = params.get("repo").filter(|r| !r.is_empty()) else {
        return Ok(root);
    };
    let path = PathBuf::from(path);
    let root = root.canonicalize().unwrap_or(root);
    let path = path.canonicalize().unwrap_or(path);
    if !crate::platform::path_starts_with_root(&path, &root) {
        return Err(bad("repo is outside the project"));
    }
    if !crate::git_repos::is_git_repo(&path) {
        return Err(bad(REPO_NOT_A_GIT_REPO));
    }
    Ok(path)
}

/// Display/event/DB-key spelling for a repository path: converts `\\?\` only when the ordinary
/// Win32 path has identical semantics, preserving `\\?\Volume{GUID}\...`, trailing dot/space
/// components (`\\?\C:\proj\repo.`), reserved names, etc. so distinct repos never collide.
pub(super) fn repo_display(native: &std::path::Path) -> PathBuf {
    crate::platform::strip_windows_verbatim_path(native)
}

/// Collision-free DB key for a repository path (canonicalized once while keeping distinct
/// verbatim spellings for paths whose ordinary Win32 form would alter their target).
pub(super) fn repo_key(native: &std::path::Path) -> String {
    let canon = native.canonicalize().unwrap_or_else(|_| native.to_path_buf());
    repo_display(&canon).to_string_lossy().into_owned()
}

/// Pure Win32 subprocess-spelling gate: if `raw` is a verbatim (`\\?\...`) path, strips `\\?\`
/// only when `strip_windows_verbatim` guarantees identical Win32 semantics; otherwise fails closed
/// so `git` never runs in a sibling directory (e.g. `repo.` resolving to `repo`).
#[cfg(any(windows, test))]
fn validate_windows_subprocess_spelling(raw: &str) -> Result<String, &'static str> {
    if !raw.starts_with(r"\\?\") {
        return Ok(raw.to_owned());
    }
    let candidate = crate::platform::strip_windows_verbatim(raw);
    if candidate.starts_with(r"\\?\") {
        return Err("Repository path cannot be safely resolved as a Windows Git working directory");
    }
    Ok(candidate)
}

/// Resolves a verified working directory for spawning `git` without ever silently redirecting a
/// verbatim Windows repository (e.g. `\\?\C:\proj\repo.`) onto a sibling ordinary directory (`repo`).
pub(super) fn subprocess_cwd(native: &std::path::Path) -> Result<PathBuf, Failure> {
    #[cfg(windows)]
    {
        let raw = native.to_string_lossy();
        if !raw.starts_with(r"\\?\") {
            return Ok(native.to_path_buf());
        }
        let candidate = PathBuf::from(validate_windows_subprocess_spelling(&raw).map_err(bad)?);
        let err = || {
            bad("Repository path cannot be safely resolved as a Windows Git working directory")
        };
        let native_dir = crate::platform::open_dir_readonly(native).map_err(|_| err())?;
        let cand_dir = crate::platform::open_dir_readonly(&candidate).map_err(|_| err())?;
        let native_id = crate::platform::file_identity(&native_dir).map_err(|_| err())?;
        let cand_id = crate::platform::file_identity(&cand_dir).map_err(|_| err())?;
        if native_id != cand_id {
            return Err(bad(
                "Repository path resolves to a different directory under Windows Git",
            ));
        }
        Ok(candidate)
    }
    #[cfg(not(windows))]
    {
        Ok(native.to_path_buf())
    }
}

pub(crate) async fn git(repo: &std::path::Path, args: &[&str]) -> Result<String, Failure> {
    let cwd = subprocess_cwd(repo)?;
    let output = tokio::process::Command::new("git")
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .current_dir(&cwd)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if !output.status.success() {
        return Err(Failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Runs `git` the way simple-git does: stdout, stderr and whether it exited zero.
pub(crate) async fn git_streams(
    repo: &std::path::Path,
    args: &[&str],
) -> Result<(String, String, bool), Failure> {
    let cwd = subprocess_cwd(repo)?;
    let output = tokio::process::Command::new("git")
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .current_dir(&cwd)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok((
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
        output.status.success(),
    ))
}

/// What a command that exited non-zero reports: git's stdout then stderr, as simple-git words
/// it, so `fetch --all` keeps its "Fetching <remote>" lines. Unlike simple-git, which treats a
/// non-zero exit with an empty stderr as success (`isTaskError` needs stderr), every unsuccessful
/// exit is a failure here: a push or merge that was killed, or that only wrote to stdout, must not
/// answer `pushed: true`. With nothing printed at all the message says so.
fn unsuccessful(out: &str, err: &str) -> Failure {
    let text = format!("{out}{err}");
    let text = if text.trim().is_empty() { "git exited without success and printed nothing".to_owned() } else { text };
    Failure(StatusCode::INTERNAL_SERVER_ERROR, text)
}

/// A plain command (fetch, pull, push) with simple-git's error text; see [`unsuccessful`].
pub(crate) async fn git_simple(repo: &std::path::Path, args: &[&str]) -> Result<String, Failure> {
    let (out, err, ok) = git_streams(repo, args).await?;
    if !ok {
        return Err(unsuccessful(&out, &err));
    }
    Ok(out)
}

/// `git merge` as simple-git reports it: conflicts read from stdout, first matching rule per
/// line, become `CONFLICTS: <file>:<reason>, ...` whatever the exit status; any other
/// unsuccessful exit fails as [`unsuccessful`] says.
pub(crate) async fn git_merge(repo: &std::path::Path, args: &[&str]) -> Result<String, Failure> {
    use std::sync::OnceLock;
    static RULES: OnceLock<[regex::Regex; 3]> = OnceLock::new();
    let [with_file, delete, bare] = RULES.get_or_init(|| {
        [
            regex::Regex::new(r"^CONFLICT\s+\((.+)\): Merge conflict in (.+)$").expect("regex"),
            regex::Regex::new(r"^CONFLICT\s+\((.+/delete)\): (.+) deleted in (.+) and").expect("regex"),
            regex::Regex::new(r"^CONFLICT\s+\((.+)\):").expect("regex"),
        ]
    });
    let (out, err, ok) = git_streams(repo, args).await?;
    let mut conflicts: Vec<String> = Vec::new();
    for line in out.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if let Some(c) = with_file.captures(line) {
            conflicts.push(format!("{}:{}", &c[2], &c[1]));
        } else if let Some(c) = delete.captures(line) {
            conflicts.push(format!("{}:{}", &c[2], &c[1]));
        } else if let Some(c) = bare.captures(line) {
            conflicts.push(format!("null:{}", &c[1]));
        }
    }
    if !conflicts.is_empty() {
        return Err(Failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("CONFLICTS: {}", conflicts.join(", ")),
        ));
    }
    if !ok {
        return Err(unsuccessful(&out, &err));
    }
    Ok(out)
}

async fn diff(
    State(s): State<Server>,
    Path(name): Path<String>,
    Query(q): Query<Params>,
    OriginalUri(uri): OriginalUri,
) -> Reply {
    let path = repo(s, name, &q).await?;
    let stat = uri.path().ends_with("/diff-stat");
    let mut args = vec!["diff"];
    if stat {
        args.push("--numstat")
    }
    for key in ["ref1", "ref2"] {
        if let Some(rev) = q.get(key).filter(|s| !s.is_empty()) {
            if rev.starts_with('-')
                || rev.contains("..")
                || rev
                    .bytes()
                    .any(|b| b.is_ascii_control() || br":?*[]\ ".contains(&b))
            {
                return Err(bad(format!("Invalid revision: \"{rev}\"")));
            }
            args.push(rev);
        }
    }
    let raw = git(&path, &args).await?;
    if !stat {
        return Ok(api::ok(json!({"diff":raw})));
    }
    let rows = raw
        .lines()
        .filter_map(|line| {
            let mut fields = line.split('\t');
            let additions = fields.next()?.parse::<u64>().unwrap_or(0);
            let deletions = fields.next()?.parse::<u64>().unwrap_or(0);
            Some(json!({"path":fields.next()?,"additions":additions,"deletions":deletions}))
        })
        .collect::<Vec<_>>();
    Ok(api::ok(json!(rows)))
}

async fn stage(
    State(s): State<Server>,
    Path(name): Path<String>,
    Query(q): Query<Params>,
    OriginalUri(uri): OriginalUri,
    crate::body::Body(body, _): crate::body::Body<Value, crate::body::Caught500>,
) -> Reply {
    let path = repo(s.clone(), name.clone(), &q).await?;
    let result = async {
        let files = body["files"]
            .as_array()
            .filter(|a| !a.is_empty())
            .ok_or_else(|| bad("Missing: files"))?;
        let staging = uri.path().ends_with("/stage");
        let mut args = if staging {
            vec!["--literal-pathspecs", "add", "--"]
        } else {
            vec!["--literal-pathspecs", "reset", "HEAD", "--"]
        };
        for file in files {
            args.push(file.as_str().ok_or_else(|| bad("Invalid file path"))?)
        }
        git(&path, &args).await?;
        Ok(api::ok(if staging {
            json!({"staged":files})
        } else {
            json!({"unstaged":files})
        }))
    }
    .await;
    let _ = s
        .events
        .send(json!({"type":"git:changed","projectName":name,"repo":repo_display(&path)}).to_string());
    result
}

async fn worktrees(
    State(s): State<Server>,
    Path(name): Path<String>,
    Query(q): Query<Params>,
) -> Reply {
    let repo = repo(s, name, &q).await?;
    Ok(api::ok(json!(tree_list(&repo).await?)))
}
async fn tree_list(repo: &std::path::Path) -> Result<Vec<Value>, Failure> {
    let raw = git(repo, &["worktree", "list", "--porcelain"]).await?;
    let mut rows = Vec::new();
    for (index, block) in raw.trim_end().split("\n\n").enumerate() {
        let mut row = json!({"path":"","branch":"","head":"","isMain":index==0,"isBare":false,"isDetached":false,"locked":false,"prunable":false});
        for line in block.lines() {
            let (key, v) = line.split_once(' ').unwrap_or((line, ""));
            match key {
                "worktree" => row["path"] = json!(v),
                "branch" => row["branch"] = json!(v.strip_prefix("refs/heads/").unwrap_or(v)),
                "HEAD" => row["head"] = json!(v),
                "bare" => row["isBare"] = json!(true),
                "detached" => row["isDetached"] = json!(true),
                "prunable" => row["prunable"] = json!(true),
                "locked" => {
                    row["locked"] = json!(true);
                    if !v.is_empty() {
                        row["lockReason"] = json!(v)
                    }
                }
                _ => {}
            }
        }
        if row["path"] != "" {
            rows.push(row)
        }
    }
    Ok(rows)
}

fn changed_paths(raw: &str) -> Vec<Value> {
    raw.lines()
        .filter_map(|line| {
            let mut parts = line.split('\t');
            let status = parts.next()?.chars().next()?;
            let path = parts.next()?;
            Some(if status == 'R' {
                json!({"status":"R","oldPath":path,"path":parts.next().unwrap_or(path)})
            } else {
                json!({"status":status,"path":path})
            })
        })
        .collect()
}

async fn status(
    State(s): State<Server>,
    Path(name): Path<String>,
    Query(q): Query<Params>,
) -> Reply {
    let repo = repo(s, name, &q).await?;
    let porcelain = git(&repo, &["status", "--porcelain=v2", "--branch", "-z"]).await?;
    let mut current = None;
    let mut tracking = None;
    let (mut ahead, mut behind) = (0u64, 0u64);
    let mut untracked = Vec::new();
    let mut records = porcelain.split('\0');
    while let Some(record) = records.next() {
        if let Some(v) = record.strip_prefix("# branch.head ") {
            current = Some(if v == "(detached)" { "HEAD" } else { v })
        } else if let Some(v) = record.strip_prefix("# branch.upstream ") {
            tracking = Some(v)
        } else if let Some(v) = record.strip_prefix("# branch.ab +") {
            if let Some((a, b)) = v.split_once(" -") {
                ahead = a.parse().unwrap_or(0);
                behind = b.parse().unwrap_or(0)
            }
        } else if let Some(path) = record.strip_prefix("? ") {
            untracked.push(path)
        } else if record.starts_with("2 ") {
            records.next();
        }
    }
    let staged = changed_paths(&git(&repo, &["diff", "--cached", "--name-status"]).await?);
    let unstaged = changed_paths(&git(&repo, &["diff", "--name-status"]).await?);
    Ok(api::ok(
        json!({ "current":current,"tracking":tracking,"ahead":ahead,"behind":behind,"staged":staged,"unstaged":unstaged,"untracked":untracked }),
    ))
}

async fn worktree_action(
    State(s): State<Server>,
    Path(name): Path<String>,
    Query(q): Query<Params>,
    OriginalUri(uri): OriginalUri,
    req: axum::extract::Request,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    // Prune reads no body; add and remove read it with no catch of their own, after the project.
    let body = if uri.path().ends_with("/prune") {
        Value::Null
    } else {
        if let Err(refused) = repo(s.clone(), name.clone(), &q).await {
            return refused.into_response();
        }
        let bytes = match crate::body::read(req).await {
            Ok(b) => b,
            Err(refusal) => return refusal.into_response(),
        };
        match crate::body::parse::<crate::body::Caught500>(&bytes) {
            Ok(v) => v,
            Err(refusal) => return refusal,
        }
    };
    worktree_run(s, name, q, uri, body).await.into_response()
}

async fn worktree_run(s: Server, name: String, q: Params, uri: axum::http::Uri, body: Value) -> Reply {
    let path = repo(s.clone(), name.clone(), &q).await?;
    let action = uri.path().rsplit('/').next().unwrap();
    let result = async {
        if action == "prune" {
            git(&path, &["worktree", "prune"]).await?;
            return Ok(json!({"pruned":true}));
        }
        let target = body["path"]
            .as_str()
            .filter(|v| !v.is_empty())
            .ok_or_else(|| bad("Missing: path"))?;
        let absolute = std::path::absolute(target).map_err(|e| bad(e.to_string()))?;
        if action == "remove" {
            let trees = tree_list(&path).await?;
            let listed = trees.iter().find(|t| {
                t["isMain"] == false
                    && t["path"]
                        .as_str()
                        .is_some_and(|v| std::path::Path::new(v) == absolute)
            });
            let listed = listed.and_then(|t| t["path"].as_str()).ok_or_else(|| {
                bad(format!(
                    "Invalid path: \"{target}\" is not a linked worktree of this repository"
                ))
            })?;
            let mut args = vec!["worktree", "remove"];
            if body["force"] == true {
                args.push("-f")
            }
            args.push(listed);
            git(&path, &args).await?;
            return Ok(json!({"removed":target}));
        }
        let parent = path
            .parent()
            .ok_or_else(|| bad("Missing repository parent"))?;
        if !absolute.starts_with(parent) {
            return Err(Failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Worktree path must be within: {}", parent.display()),
            ));
        }
        let raw = absolute
            .to_str()
            .ok_or_else(|| bad("Invalid worktree path"))?;
        if raw.contains("..") {
            return Err(Failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Worktree path must not contain '..'".into(),
            ));
        }
        let mut args = vec!["worktree", "add"];
        if let Some(new) = body["newBranch"].as_str().filter(|v| !v.is_empty()) {
            args.extend([
                "-b",
                branch::reference(new, "newBranch", StatusCode::BAD_REQUEST)?,
            ])
        }
        args.push(raw);
        if let Some(base) = body["branch"].as_str().filter(|v| !v.is_empty()) {
            args.push(branch::reference(base, "branch", StatusCode::BAD_REQUEST)?)
        }
        git(&path, &args).await?;
        Ok(json!({"added":target}))
    }
    .await;
    let _ = s
        .events
        .send(json!({"type":"git:changed","projectName":name,"repo":repo_display(&path)}).to_string());
    result.map(api::ok)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    /// `git-not-a-repo-routes.test.ts` (TS 8c79795b3): only git's "no repository at all" wording.
    #[test]
    fn only_no_repository_at_all_is_not_a_git_repo() {
        assert!(is_not_a_git_repo_message("fatal: not a git repository (or any of the parent directories): .git\n"));
        assert!(is_not_a_git_repo_message(
            "fatal: not a git repository (or any parent up to mount point /mnt)\nStopping at filesystem boundary"
        ));
        // A repository whose submodule lost its git directory is still a repository.
        assert!(!is_not_a_git_repo_message("fatal: not a git repository: s/../.git/modules/s"));
        assert!(!is_not_a_git_repo_message("fatal: bad revision 'nope'"));
    }

    async fn answer(failure: Failure) -> (StatusCode, Value) {
        use tower::ServiceExt;
        let Failure(status, message) = failure;
        let app: Router = Router::new()
            .route(
                "/x",
                get(move || {
                    let message = message.clone();
                    async move { Err::<Json<Value>, _>(Failure(status, message)) }
                }),
            )
            .layer(axum::middleware::from_fn(not_a_git_repo_answer));
        let resp = app
            .oneshot(axum::extract::Request::get("/x").body(axum::body::Body::empty()).unwrap())
            .await
            .unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    /// A git command in a folder git does not recognise answers 409 with `NOT_A_GIT_REPO` and git's
    /// own words in `detail`; every other failure keeps its status and body.
    #[tokio::test]
    async fn a_folder_that_is_not_a_repository_answers_409() {
        let dir = tempfile::tempdir().unwrap();
        // The real git error from a fresh folder under the system temp, which is normally in no
        // repository; a host whose temp folder sits inside one cannot run this case.
        let failure = git(dir.path(), &["status", "--porcelain"]).await.unwrap_err();
        if !is_not_a_git_repo_message(&failure.1) {
            eprintln!("skipped: the temp folder is inside a repository ({})", failure.1.trim());
            return;
        }
        let (status, body) = answer(failure).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["ok"], false);
        assert_eq!(body["code"], NOT_A_GIT_REPO_CODE);
        assert_eq!(body["error"], NOT_A_GIT_REPO_MESSAGE);
        assert!(body["detail"].as_str().unwrap().starts_with("fatal: not a git repository"), "{body}");

        let (status, body) = answer(bad(REPO_NOT_A_GIT_REPO)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body, json!({"ok":false,"error":REPO_NOT_A_GIT_REPO,"code":NOT_A_GIT_REPO_CODE}));

        let (status, body) = answer(Failure(StatusCode::INTERNAL_SERVER_ERROR, "fatal: bad revision 'x'".into())).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(body, json!({"ok":false,"error":"fatal: bad revision 'x'"}));

        let (status, body) = answer(bad("repo is outside the project")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body, json!({"ok":false,"error":"repo is outside the project"}));
    }

    fn changed_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| {
            let ok = std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(args)
                .current_dir(dir.path())
                .output()
                .unwrap()
                .status
                .success();
            assert!(ok, "git {args:?}");
        };
        run(&["init", "-q"]);
        std::fs::write(dir.path().join("a.txt"), "one\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "first"]);
        std::fs::write(dir.path().join("a.txt"), "two\n").unwrap();
        dir
    }

    #[tokio::test]
    async fn an_unsuccessful_exit_with_stdout_only_is_a_failure_carrying_that_output() {
        let dir = changed_repo();
        // `git diff --exit-code` exits 1 with the diff on stdout and nothing on stderr.
        let args = ["diff", "--exit-code"];
        let Err(Failure(_, text)) = git_simple(dir.path(), &args).await else { panic!("a failed exit must be a failure") };
        assert!(text.contains("-one") && text.contains("+two"), "{text}");
        let Err(Failure(_, text)) = git_merge(dir.path(), &args).await else { panic!("a failed exit must be a failure") };
        assert!(text.contains("+two"), "{text}");
    }

    #[tokio::test]
    async fn an_unsuccessful_exit_that_printed_nothing_is_still_a_failure() {
        let dir = changed_repo();
        // `git diff --quiet` exits 1 and prints nothing at all.
        let args = ["diff", "--quiet"];
        let Err(Failure(_, text)) = git_simple(dir.path(), &args).await else { panic!("a failed exit must be a failure") };
        assert_eq!(text, "git exited without success and printed nothing");
        assert!(git_merge(dir.path(), &args).await.is_err());
        // And a command that worked stays Ok.
        assert!(git_simple(dir.path(), &["status", "--short"]).await.is_ok());
    }

    #[test]
    fn windows_repo_keys_and_subprocess_cwd_keep_trailing_dot_repos_distinct_and_fail_closed() {
        let plain = Path::new(r"\\?\C:\proj\repo");
        let dotted = Path::new(r"\\?\C:\proj\repo.");
        let spaced = Path::new(r"\\?\C:\proj\repo ");
        let reserved = Path::new(r"\\?\C:\proj\CON");
        let volume = Path::new(r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\repo");

        // Undo/draft keys for distinct native repos never collide.
        assert_eq!(repo_display(plain), Path::new(r"C:\proj\repo"));
        assert_eq!(repo_display(dotted), dotted);
        assert_eq!(repo_display(spaced), spaced);
        assert_eq!(repo_display(reserved), reserved);
        assert_eq!(repo_display(volume), volume);
        assert_ne!(repo_display(plain), repo_display(dotted));
        assert_ne!(repo_display(plain), repo_display(spaced));

        // Subprocess cwd spelling accepts ordinary drive/UNC paths (including non-ASCII)
        // and fails closed on any verbatim-only path that would change meaning in Win32.
        assert_eq!(
            validate_windows_subprocess_spelling(r"\\?\C:\proj\repo"),
            Ok(r"C:\proj\repo".to_owned())
        );
        assert_eq!(
            validate_windows_subprocess_spelling(r"\\?\C:\Đồ án\repo"),
            Ok(r"C:\Đồ án\repo".to_owned())
        );
        assert_eq!(
            validate_windows_subprocess_spelling(r"\\?\UNC\srv\share\repo"),
            Ok(r"\\srv\share\repo".to_owned())
        );
        assert!(validate_windows_subprocess_spelling(r"\\?\C:\proj\repo.").is_err());
        assert!(validate_windows_subprocess_spelling(r"\\?\C:\proj\repo ").is_err());
        assert!(validate_windows_subprocess_spelling(r"\\?\C:\proj\CON").is_err());
        assert!(
            validate_windows_subprocess_spelling(
                r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\repo"
            )
            .is_err()
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_distinct_trailing_dot_scratch_repo_refuses_subprocess_cwd_without_touching_sibling() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let plain = root.join("repo");
        let dotted = PathBuf::from(format!(r"{}\repo.", root.display()));
        std::fs::create_dir_all(&plain).unwrap();
        std::fs::create_dir_all(&dotted).unwrap();
        std::fs::write(plain.join("marker.txt"), "PLAIN").unwrap();
        std::fs::write(dotted.join("marker.txt"), "DOTTED").unwrap();

        let plain_id =
            crate::platform::file_identity(&crate::platform::open_dir_readonly(&plain).unwrap())
                .unwrap();
        let dotted_id =
            crate::platform::file_identity(&crate::platform::open_dir_readonly(&dotted).unwrap())
                .unwrap();
        assert_ne!(plain_id, dotted_id, "NTFS must create two distinct dirs");

        // Distinct DB/undo keys.
        assert_ne!(repo_key(&plain), repo_key(&dotted));
        assert_eq!(repo_display(&dotted), dotted);

        // Plain repo resolves to ordinary Win32 spelling with matching NTFS identity.
        let plain_cwd = subprocess_cwd(&plain).expect("ordinary repo cwd succeeds");
        let cwd_id =
            crate::platform::file_identity(&crate::platform::open_dir_readonly(&plain_cwd).unwrap())
                .unwrap();
        assert_eq!(cwd_id, plain_id);

        // Trailing-dot repo fails closed before spawning git or mutating sibling `repo`.
        let err = subprocess_cwd(&dotted).expect_err("trailing-dot repo must fail closed");
        assert_eq!(err.0, StatusCode::BAD_REQUEST);
        assert_eq!(std::fs::read_to_string(plain.join("marker.txt")).unwrap(), "PLAIN");
        assert_eq!(std::fs::read_to_string(dotted.join("marker.txt")).unwrap(), "DOTTED");

        let _ = std::fs::remove_dir_all(&dotted);
    }
}
