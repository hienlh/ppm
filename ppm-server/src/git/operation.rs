use super::*;
use std::path::Path as Dir;

pub(super) async fn current(path: &Dir) -> Option<Value> {
    let dir = PathBuf::from(
        git(path, &["rev-parse", "--absolute-git-dir"])
            .await
            .ok()?
            .trim(),
    );
    for (folder, step, total) in [
        ("rebase-merge", "msgnum", "end"),
        ("rebase-apply", "next", "last"),
    ] {
        let root = dir.join(folder);
        if root.is_dir() {
            let mut v = json!({"kind":if root.join("applying").exists(){"am"}else{"rebase"}});
            if let Ok(name) = std::fs::read_to_string(root.join("head-name")) {
                v["name"] = json!(name.trim().trim_start_matches("refs/heads/"))
            }
            for (field, file) in [("step", step), ("total", total)] {
                if let Some(n) = std::fs::read_to_string(root.join(file))
                    .ok()
                    .and_then(|s| s.trim().parse::<usize>().ok())
                {
                    v[field] = json!(n)
                }
            }
            return Some(v);
        }
    }
    for (marker, kind) in [
        ("MERGE_HEAD", "merge"),
        ("CHERRY_PICK_HEAD", "cherry-pick"),
        ("REVERT_HEAD", "revert"),
    ] {
        if let Ok(h) = std::fs::read_to_string(dir.join(marker)) {
            let mut v = json!({"kind":kind,"head":h.trim().chars().take(7).collect::<String>()});
            if kind == "merge" {
                let msg = std::fs::read_to_string(dir.join("MERGE_MSG")).unwrap_or_default();
                let re = regex::Regex::new(
                    r"^Merge (?:remote-tracking branch|branch|tag|commit) '([^']+)'",
                )
                .unwrap();
                if let Some(m) = re.captures(&msg) {
                    v["name"] = json!(&m[1])
                }
            }
            return Some(v);
        }
    }
    None
}
pub(super) async fn change(
    State(s): State<Server>,
    Path(name): Path<String>,
    Query(q): Query<Params>,
    OriginalUri(uri): OriginalUri,
) -> Reply {
    let path = repo(s.clone(), name.clone(), &q).await?;
    let action = uri.path().rsplit('/').next().unwrap();
    let conflict = |msg: String| Failure(StatusCode::CONFLICT, msg);
    let result = async {
        let op = current(&path).await.ok_or_else(|| {
            conflict(format!(
                "There is no merge, rebase or cherry-pick to {action}."
            ))
        })?;
        let kind = op["kind"].as_str().unwrap();
        if action == "continue" && !git(&path, &["ls-files", "--unmerged"]).await?.is_empty() {
            return Err(conflict(
                "Resolve every conflict and stage the result first.".into(),
            ));
        }
        let cwd = subprocess_cwd(&path)?;
        let output = tokio::process::Command::new("git")
            .current_dir(&cwd)
            .env("GIT_EDITOR", ":")
            .args([kind, &format!("--{action}")])
            .kill_on_drop(true)
            .output()
            .await
            .map_err(|e| conflict(e.to_string()))?;
        if !output.status.success() {
            return Err(conflict(
                String::from_utf8_lossy(&output.stderr).trim().into(),
            ));
        }
        Ok(api::ok(json!({"kind":kind})))
    }
    .await;
    let _ = s
        .events
        .send(json!({"type":"git:changed","projectName":name,"repo":repo_display(&path)}).to_string());
    result
}
