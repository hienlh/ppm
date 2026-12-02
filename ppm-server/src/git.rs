pub(crate) mod message;
mod blame;
mod blob;
mod branch;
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
}

type Params = HashMap<String, String>;

async fn repo(s: Server, name: String, params: &Params) -> Result<PathBuf, Failure> {
    let root = PathBuf::from(api::db(s, move |db| api::project_path(db, &name)).await?);
    let Some(path) = params.get("repo").filter(|r| !r.is_empty()) else {
        return Ok(root);
    };
    let path = PathBuf::from(path);
    let root = root
        .canonicalize()
        .map(|p| crate::platform::strip_windows_verbatim_path(&p))
        .unwrap_or(root);
    let path = path
        .canonicalize()
        .map(|p| crate::platform::strip_windows_verbatim_path(&p))
        .unwrap_or(path);
    if !path.starts_with(&root) {
        return Err(bad("repo is outside the project"));
    }
    if !path.join(".git").exists() {
        return Err(bad("repo is not a git repository"));
    }
    Ok(path)
}

pub(crate) async fn git(repo: &std::path::Path, args: &[&str]) -> Result<String, Failure> {
    let output = tokio::process::Command::new("git")
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .current_dir(repo)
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
        .send(json!({"type":"git:changed","projectName":name,"repo":path}).to_string());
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
        .send(json!({"type":"git:changed","projectName":name,"repo":path}).to_string());
    result.map(api::ok)
}
