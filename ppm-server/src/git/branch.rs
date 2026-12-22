use super::*;
use super::branch_worktree as worktree;

fn required<'a>(body: &'a Value, key: &str) -> Result<&'a str, Failure> {
    body[key]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| bad(format!("Missing: {key}")))
}
pub(crate) fn reference<'a>(v: &'a str, key: &str, status: StatusCode) -> Result<&'a str, Failure> {
    let v = v.trim();
    if v.is_empty()
        || v.starts_with(['-', '+'])
        || v.contains("..")
        || v.bytes()
            .any(|b| b.is_ascii_control() || br"~^:?*[]\".contains(&b))
    {
        return Err(Failure(
            status,
            format!("Invalid git ref for {key}: \"{v}\""),
        ));
    }
    Ok(v)
}
fn hash(v: &str) -> Result<&str, Failure> {
    let v = v.trim();
    if !(4..=64).contains(&v.len()) || !v.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(bad(format!("Invalid commit hash for hash: \"{v}\"")));
    }
    Ok(v)
}
async fn apply(repo: &std::path::Path, action: &str, b: &Value) -> Result<Value, Failure> {
    let (args, result) = match action {
        "create" => {
            let raw = required(b, "name")?;
            let name = reference(raw, "name", StatusCode::INTERNAL_SERVER_ERROR)?;
            let from = reference(
                b["from"]
                    .as_str()
                    .filter(|v| !v.is_empty())
                    .unwrap_or("HEAD"),
                "from",
                StatusCode::INTERNAL_SERVER_ERROR,
            )?;
            (vec!["checkout", "-b", name, from], json!({"created":raw}))
        }
        "checkout" => {
            let raw = required(b, "ref")?;
            let mut args = vec!["checkout"];
            match b["mode"].as_str().unwrap_or("checkout") {
                "track" => args.push("-t"),
                "detach" => args.push("--detach"),
                "checkout" | "" => {}
                mode => return Err(bad(format!("Unknown checkout mode: \"{mode}\""))),
            }
            args.extend([
                reference(raw, "ref", StatusCode::INTERNAL_SERVER_ERROR)?,
                "--",
            ]);
            (args, json!({"checkedOut":raw}))
        }
        "delete" => {
            let name = reference(required(b, "name")?, "name", StatusCode::BAD_REQUEST)?;
            (
                vec!["branch", if b["force"] == true { "-D" } else { "-d" }, name],
                json!({"deleted":name}),
            )
        }
        "merge" => {
            let src = reference(required(b, "source")?, "source", StatusCode::BAD_REQUEST)?;
            (vec!["merge", src], json!({"merged":src}))
        }
        "cherry-pick" => {
            let h = hash(required(b, "hash")?)?;
            (vec!["cherry-pick", h], json!({"cherryPicked":h}))
        }
        "revert" => {
            let h = hash(required(b, "hash")?)?;
            (vec!["revert", "--no-edit", h], json!({"reverted":h}))
        }
        "tag" => {
            let tag = reference(required(b, "name")?, "name", StatusCode::BAD_REQUEST)?;
            let mut args = vec!["tag", tag];
            if let Some(v) = b["hash"].as_str().filter(|v| !v.is_empty()) {
                args.push(hash(v)?)
            }
            (args, json!({"tagged":tag}))
        }
        _ => unreachable!(),
    };
    if args[0] == "merge" {
        git_merge(repo, &args).await?;
    } else {
        git(repo, &args).await?;
    }
    Ok(result)
}

pub(super) async fn change(
    State(s): State<Server>,
    Path(name): Path<String>,
    Query(q): Query<Params>,
    OriginalUri(uri): OriginalUri,
    crate::body::Body(b, _): crate::body::Body<Value, crate::body::Caught500>,
) -> Reply {
    let path = repo(s.clone(), name.clone(), &q).await?;
    let result = apply(&path, uri.path().rsplit('/').next().unwrap(), &b).await;
    let _ = s
        .events
        .send(json!({"type":"git:changed","projectName":name,"repo":repo_display(&path)}).to_string());
    result.map(api::ok)
}

pub(super) async fn compare(
    State(s): State<Server>,
    Path(name): Path<String>,
    Query(q): Query<Params>,
) -> Reply {
    let path = repo(s, name, &q).await?;
    let param = |k: &str| q.get(k).map(String::as_str).unwrap_or("");
    let base = reference(param("base"), "base", StatusCode::BAD_REQUEST)?;
    let head = reference(param("head"), "head", StatusCode::BAD_REQUEST)?;
    let mode = if param("mode") == "two-dot" {
        "two-dot"
    } else {
        "three-dot"
    };
    // `uncommitted` is echoed whenever it is sent, so a client can tell this server from one that ignores it.
    let asked = q.get("uncommitted");
    if asked.is_some_and(|v| v == "1") && mode == "three-dot" {
        if let Some(answer) = worktree::compare(&path, base, head).await? {
            return Ok(api::ok(answer));
        }
    }
    let mut answer = branch_diff(&path, base, head, mode).await?;
    if asked.is_some() {
        answer["uncommitted"] = json!(false);
    }
    Ok(api::ok(answer))
}

/// The comparison `GET /git/branch-diff` answers, for a caller that already holds a checked repository (the AI's `open_branch_review`).
pub(crate) async fn branch_diff(path: &std::path::Path, base: &str, head: &str, mode: &str) -> Result<Value, Failure> {
    let merge_base = if mode == "three-dot" {
        git(&path, &["merge-base", base, head])
            .await
            .map_err(|_| {
                bad(format!(
                    "\"{base}\" and \"{head}\" have no common ancestor."
                ))
            })?
            .trim()
            .to_owned()
    } else {
        base.to_owned()
    };
    let head_commit = git(&path, &["rev-parse", head])
        .await
        .map_err(|e| bad(e.1))?;
    let head_commit = head_commit.trim();
    let stats = git(
        &path,
        &["diff", "--numstat", "-z", "-M", &merge_base, head_commit],
    )
    .await
    .map_err(|e| bad(e.1))?;
    let raw = git(
        &path,
        &[
            "diff",
            "--raw",
            "-z",
            "-M",
            "--no-abbrev",
            &merge_base,
            head_commit,
        ],
    )
    .await
    .map_err(|e| bad(e.1))?;
    let mut rows = rows(&stats, &raw);
    let omitted = sort_and_cap(&mut rows)?;
    Ok(json!({"base":base,"head":head,"mode":mode,"mergeBase":merge_base,"headCommit":head_commit,"omitted":omitted,"files":rows}))
}

/// One row per file, from `git diff --numstat -z` and `git diff --raw -z --no-abbrev` of the same comparison.
pub(super) fn rows(stats: &str, raw: &str) -> Vec<Value> {
    let mut counts = HashMap::new();
    let mut fields = stats.split_terminator('\0');
    while let Some(record) = fields.next() {
        let parts = record.splitn(3, '\t').collect::<Vec<_>>();
        if parts.len() != 3 {
            continue;
        }
        let name = if parts[2].is_empty() {
            fields.next();
            fields.next().unwrap_or("")
        } else {
            parts[2]
        };
        counts.insert(
            name,
            (
                parts[0].parse::<u64>().unwrap_or(0),
                parts[1].parse::<u64>().unwrap_or(0),
                parts[0] == "-" && parts[1] == "-",
            ),
        );
    }
    let mut rows = vec![];
    let mut fields = raw.split_terminator('\0');
    while let Some(record) = fields.next() {
        let info = record.split_whitespace().collect::<Vec<_>>();
        if info.len() < 5 {
            break;
        }
        let status = info[4].get(..1).unwrap_or("M");
        let Some(first) = fields.next() else { break };
        let name = if matches!(status, "R" | "C") {
            fields.next().unwrap_or(first)
        } else {
            first
        };
        let (add, del, binary) = counts.get(name).copied().unwrap_or_default();
        let mut row = json!({"path":name,"status":status,"blob":info[3],"additions":add,"deletions":del,"binary":binary});
        if matches!(status, "R" | "C") {
            row["oldPath"] = json!(first)
        }
        rows.push(row);
    }
    rows
}

/// Path order, and the 2000 files the tab lists. Answers how many were left out.
pub(super) fn sort_and_cap(rows: &mut Vec<Value>) -> Result<usize, Failure> {
    let collator = icu_collator::Collator::try_new(Default::default(), Default::default())
        .map_err(|e| bad(e.to_string()))?;
    rows.sort_by(|a, b| {
        collator.compare(
            a["path"].as_str().unwrap_or(""),
            b["path"].as_str().unwrap_or(""),
        )
    });
    let omitted = rows.len().saturating_sub(2000);
    rows.truncate(2000);
    Ok(omitted)
}
