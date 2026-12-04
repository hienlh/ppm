use super::*;
use std::path::Path as Dir;

pub(super) async fn pushed(path: &Dir, hash: &str) -> Result<bool, Failure> {
    if let Ok(count) = git(
        path,
        &["rev-list", "--count", &format!("@{{upstream}}..{hash}")],
    )
    .await
    {
        if let Ok(ahead) = count.trim().parse::<u64>() {
            return Ok(ahead == 0);
        }
    }
    Ok(!git(
        path,
        &[
            "for-each-ref",
            "--count=1",
            "--contains",
            hash,
            "--format=%(refname)",
            "refs/remotes",
        ],
    )
    .await?
    .trim()
    .is_empty())
}
async fn last(path: &Dir, oid: &Value) -> Result<Value, Failure> {
    let Some(hash) = oid.as_str() else {
        return Ok(Value::Null);
    };
    let raw = git(
        path,
        &["log", "-1", "--format=%H%x00%P%x00%an%x00%aI%x00%s", hash],
    )
    .await?;
    let fields = raw.trim_end_matches('\n').split('\0').collect::<Vec<_>>();
    if fields.len() != 5 {
        return Ok(Value::Null);
    }
    Ok(
        json!({"hash":hash,"subject":fields[4],"author":fields[2],"date":fields[3],"pushed":pushed(path,hash).await?,"hasParent":!fields[1].is_empty()}),
    )
}

fn file_row(name: &str, xy: &str, untracked: bool, conflict: bool) -> Value {
    json!({"path":name,"x":&xy[..1],"y":&xy[1..2],"untracked":untracked,"conflict":conflict,"staged":null,"unstaged":null})
}

async fn review(
    State(s): State<Server>,
    Path(name): Path<String>,
    Query(q): Query<Params>,
    OriginalUri(uri): OriginalUri,
) -> Reply {
    let path = repo(s, name, &q).await?;
    let detail = uri.path().ends_with("/file");
    let mut args = vec![
        "--no-optional-locks",
        "--literal-pathspecs",
        "status",
        "--porcelain=v2",
        "-z",
        "--branch",
        "--untracked-files=all",
    ];
    let file = q.get("path").map(String::as_str).unwrap_or("");
    if detail {
        if file.is_empty() {
            return Err(bad("Missing: path"));
        }
        hunks::check_path(file)?;
        args.extend(["--", file]);
        if let Some(old) = q.get("oldPath").filter(|s| !s.is_empty()) {
            hunks::check_path(old)?;
            args.push(old)
        }
    }
    // TS reports git's stderr trimmed here (it spawns git itself, not through simple-git).
    let raw = git(&path, &args)
        .await
        .map_err(|Failure(code, message)| Failure(code, message.trim().to_owned()))?;
    let mut branch = json!({"head":null,"oid":null,"upstream":null,"upstreamGone":false,"ahead":0,"behind":0,"hasRemote":false});
    let mut compared = false;
    let mut entries = Vec::new();
    let mut records = raw.split_terminator('\0');
    while let Some(r) = records.next() {
        if let Some(header) = r.strip_prefix("# branch.") {
            if let Some((key, v)) = header.split_once(' ') {
                match key {
                    "head" if v != "(detached)" => branch["head"] = json!(v),
                    "oid" if v != "(initial)" => branch["oid"] = json!(v),
                    "upstream" => branch["upstream"] = json!(v),
                    "ab" => {
                        if let Some((a, b)) = v.trim_start_matches('+').split_once(" -") {
                            branch["ahead"] = json!(a.parse::<u64>().unwrap_or(0));
                            branch["behind"] = json!(b.parse::<u64>().unwrap_or(0));
                            compared = true
                        }
                    }
                    _ => {}
                }
            }
            continue;
        }
        if let Some(name) = r.strip_prefix("? ") {
            entries.push((file_row(name, "??", true, false), false));
            continue;
        }
        let parts = r
            .splitn(
                match r.as_bytes().first() {
                    Some(b'1') => 9,
                    Some(b'2') => 10,
                    Some(b'u') => 11,
                    _ => continue,
                },
                ' ',
            )
            .collect::<Vec<_>>();
        let mut row = file_row(parts.last().unwrap(), parts[1], false, parts[0] == "u");
        if parts[0] == "2" {
            row["oldPath"] = json!(records.next().unwrap_or(""))
        }
        entries.push((row, parts[2].starts_with('S')));
    }
    let truncated = entries.len() > 5000;
    entries.truncate(5000);
    let mut files = Vec::new();
    let mut untracked_count = 0;
    for (mut row, submodule) in entries {
        let filename = row["path"].as_str().unwrap().to_owned();
        if detail && filename != file {
            continue;
        }
        if row["conflict"] != true {
            for (side, key) in [("staged", "x"), ("unstaged", "y")] {
                let letter = row[key].as_str().unwrap_or(".");
                if letter == "." || (row["untracked"] == true && side == "staged") {
                    continue;
                }
                let mut reason = match letter {
                    "R" | "C" => Some("rename"),
                    "T" => Some("type"),
                    _ if submodule => Some("submodule"),
                    _ => None,
                };
                if row["untracked"] == true {
                    untracked_count += 1;
                    if filename.ends_with('/') || untracked_count > 400 {
                        reason = Some("unread")
                    } else if std::fs::symlink_metadata(path.join(&filename))
                        .is_ok_and(|m| m.is_file() && m.len() > 4 * 1024 * 1024)
                    {
                        reason = Some(if detail { "large" } else { "unread" })
                    }
                }
                let data = if let Some(why) = reason {
                    let mut v = hunks::whole(why, detail);
                    if why == "rename" && side == "staged" {
                        let stats = git(
                            &path,
                            &[
                                "--literal-pathspecs",
                                "diff",
                                "--cached",
                                "-M",
                                "--numstat",
                                "-z",
                                "--",
                                row["oldPath"].as_str().unwrap_or(""),
                                &filename,
                            ],
                        )
                        .await?;
                        let mut ns = stats.split('\t');
                        v["added"] =
                            json!(ns.next().and_then(|n| n.parse::<usize>().ok()).unwrap_or(0));
                        v["removed"] =
                            json!(ns.next().and_then(|n| n.parse::<usize>().ok()).unwrap_or(0))
                    }
                    v
                } else {
                    hunks::side(&path, &filename, side == "staged", detail).await?
                };
                row[side] = data;
            }
        }
        if detail {
            return Ok(api::ok(row));
        }
        files.push(row);
    }
    if detail {
        return Ok(api::ok(file_row(file, "..", false, false)));
    }
    branch["upstreamGone"] = json!(!branch["upstream"].is_null() && !compared);
    branch["hasRemote"] = json!(!git(&path, &["remote"]).await?.trim().is_empty());
    let last = last(&path, &branch["oid"]).await?;
    let stashes = git(
        &path,
        &["rev-list", "--walk-reflogs", "--count", "refs/stash"],
    )
    .await
    .unwrap_or_default()
    .trim()
    .parse::<usize>()
    .unwrap_or(0);
    Ok(api::ok(
        json!({"branch":branch,"operation":operation::current(&path).await,"files":files,"stashes":stashes,"lastCommit":last,"truncated":truncated}),
    ))
}
pub(super) fn routes() -> Router<Server> {
    Router::new()
        .route("/api/project/{name}/git/changes", get(review))
        .route("/api/project/{name}/git/changes/file", get(review))
}
