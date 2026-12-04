use super::*;

fn ref_name(value: &str) -> Result<(), Failure> {
    if value.trim().is_empty()
        || value.starts_with(['-', '+'])
        || value.contains("..")
        || value
            .bytes()
            .any(|b| b.is_ascii_control() || br"~^:?*[]\".contains(&b))
    {
        return Err(bad(format!(
            "Invalid git ref for branch: \"{}\"",
            value.trim()
        )));
    }
    Ok(())
}

async fn execute(path: &std::path::Path, action: &str, body: &Value) -> Result<Value, Failure> {
    match action {
        "fetch" => {
            let mut args = vec!["fetch"];
            if body["prune"] == true {
                args.push("--prune")
            }
            match body.get("remote") {
                None => args.push("--all"),
                Some(v) => {
                    let remote = v.as_str().filter(|r| !r.starts_with('-')).ok_or_else(|| {
                        bad(format!(
                            "Invalid remote: \"{}\"",
                            v.as_str()
                                .map(str::to_owned)
                                .unwrap_or_else(|| v.to_string())
                        ))
                    })?;
                    if remote.is_empty() {
                        args.push("--all")
                    } else {
                        args.push(remote)
                    }
                }
            }
            git_simple(path, &args).await?;
            Ok(json!({"fetched":true}))
        }
        "pull" => {
            let mut args = vec!["pull"];
            if body["rebase"] == true {
                args.push("--rebase")
            } else {
                let branch = git(path, &["symbolic-ref", "--short", "-q", "HEAD"])
                    .await
                    .unwrap_or_default();
                let branch_key = format!("branch.{}.rebase", branch.trim());
                let mut configured = false;
                for key in ["pull.rebase", "pull.ff", &branch_key] {
                    if git(path, &["config", "--get", key])
                        .await
                        .is_ok_and(|v| !v.trim().is_empty())
                    {
                        configured = true;
                        break;
                    }
                }
                if !configured {
                    args.push("--no-rebase")
                }
            }
            git_simple(path, &args).await?;
            Ok(json!({"pulled":true}))
        }
        "push" => {
            // simple-git appends --verbose --porcelain, which is why its push errors open with
            // "Pushing to <url>".
            let mut args = vec!["push", "--verbose", "--porcelain"];
            if let Some(v) = body.get("remote") {
                let remotes = git(path, &["remote"]).await?;
                let known = remotes.lines().collect::<Vec<_>>();
                let remote = v.as_str().unwrap_or("");
                if remote.starts_with('-') || !known.contains(&remote) {
                    let list = if known.is_empty() {
                        "none".into()
                    } else {
                        known.join(", ")
                    };
                    return Err(bad(format!(
                        "Invalid remote: \"{remote}\" (this repository's remotes: {list})"
                    )));
                }
                args.push("--");
                args.push(remote);
            }
            if let Some(v) = body.get("branch") {
                if body.get("remote").is_none() {
                    return Err(bad("Invalid branch: a branch is pushed to a named remote"));
                }
                let branch = v
                    .as_str()
                    .ok_or_else(|| bad("Invalid branch: expected a name"))?;
                if branch.contains(':') {
                    let sides = branch.split(':').collect::<Vec<_>>();
                    if sides.len() != 2
                        || !sides
                            .iter()
                            .all(|s| s.strip_prefix("refs/heads/").is_some_and(|n| !n.is_empty()))
                    {
                        return Err(bad(format!("Invalid branch: \"{branch}\" (a branch name, or refs/heads/<branch>:refs/heads/<branch>)")));
                    }
                    for side in sides {
                        ref_name(side)?
                    }
                } else {
                    ref_name(branch)?
                }
                args.push(branch);
            }
            git_simple(path, &args).await?;
            Ok(json!({"pushed":true}))
        }
        "publish" => {
            let full = git(path, &["symbolic-ref", "-q", "HEAD"])
                .await
                .unwrap_or_default();
            let full = full.trim();
            let branch = full.strip_prefix("refs/heads/").ok_or_else(|| {
                Failure(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "HEAD is detached: check out a branch to publish it.".into(),
                )
            })?;
            let remotes = git(path, &["remote"]).await?;
            let remote = remotes
                .lines()
                .find(|r| *r == "origin")
                .or_else(|| remotes.lines().next())
                .ok_or_else(|| {
                    Failure(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "This repository has no remote to publish to.".into(),
                    )
                })?;
            git(
                path,
                &["push", "-u", "--", remote, &format!("{full}:{full}")],
            )
            .await?;
            Ok(json!({"remote":remote,"branch":branch}))
        }
        _ => unreachable!(),
    }
}
pub(super) async fn handle(
    State(s): State<Server>,
    Path(name): Path<String>,
    Query(q): Query<Params>,
    OriginalUri(uri): OriginalUri,
    crate::body::Body(body, _): crate::body::Body<Value, crate::body::Caught500>,
) -> Reply {
    let path = repo(s.clone(), name.clone(), &q).await?;
    let action = uri.path().rsplit('/').next().unwrap();
    let result = execute(&path, action, &body).await;
    let _ = s
        .events
        .send(json!({"type":"git:changed","projectName":name,"repo":repo_display(&path)}).to_string());
    result.map(api::ok)
}

pub(super) async fn clone_project(
    State(s): State<Server>,
    crate::body::Body(v, _): crate::body::Body<Value, crate::body::Caught500>,
) -> Result<(StatusCode, Json<Value>), Failure> {
    let url = v["url"]
        .as_str()
        .filter(|x| !x.is_empty())
        .ok_or_else(|| bad("Missing: url"))?;
    let target = v["targetDir"]
        .as_str()
        .filter(|x| !x.is_empty())
        .ok_or_else(|| bad("Missing: targetDir"))?;
    let parent = crate::files::system::resolve(target)?;
    let parsed = url
        .trim_end()
        .rsplit(['/', ':'])
        .next()
        .filter(|x| !x.is_empty())
        .map(|x| x.strip_suffix(".git").unwrap_or(x));
    let name = v["name"]
        .as_str()
        .filter(|v| !v.is_empty())
        .or(parsed)
        .ok_or_else(|| {
            Failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Cannot determine repo name from URL".into(),
            )
        })?;
    let path = parent.join(name);
    let path = path.to_str().ok_or_else(|| bad("Invalid project path"))?;
    git(std::path::Path::new("."), &["clone", "--", url, path]).await?;
    let (_, project) = api::add(State(s.clone()), crate::body::Body(json!({"path":path}), std::marker::PhantomData))
        .await
        .map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.1))?;
    let value = json!(target).to_string();
    api::db(s,move|db|{db.execute("INSERT INTO settings(key,value) VALUES('lastCloneDir',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",[value])?;Ok(())}).await?;
    Ok((
        StatusCode::CREATED,
        api::ok(json!({"path":path,"project":project.0["data"]})),
    ))
}
