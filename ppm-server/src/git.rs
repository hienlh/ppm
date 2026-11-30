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
    let root = root.canonicalize().unwrap_or(root);
    let path = path.canonicalize().unwrap_or(path);
    if !path.starts_with(&root) {
        return Err(bad("repo is outside the project"));
    }
    if !path.join(".git").exists() {
        return Err(bad("repo is not a git repository"));
    }
    Ok(path)
}

async fn git(repo: &std::path::Path, args: &[&str]) -> Result<String, Failure> {
    let output = tokio::process::Command::new("git")
        .args(args)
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
    Json(body): Json<Value>,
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
