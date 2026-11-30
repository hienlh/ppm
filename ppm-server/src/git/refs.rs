use super::*;
fn pair<'a>(raw: &'a [&'a str], i: usize) -> &'a str {
    if raw[i + 1].is_empty() {
        raw[i]
    } else {
        raw[i + 1]
    }
}
pub(super) async fn refs(
    State(s): State<Server>,
    Path(name): Path<String>,
    Query(q): Query<Params>,
) -> Reply {
    let path = repo(s, name, &q).await?;
    let fields = [
        "refname",
        "objectname",
        "*objectname",
        "HEAD",
        "upstream:short",
        "upstream:track",
        "authorname",
        "*authorname",
        "committerdate:iso-strict",
        "*committerdate:iso-strict",
        "contents:subject",
        "*contents:subject",
    ];
    let format = format!("--format={}", fields.map(|f| format!("%({f})")).join("%00"));
    let raw = git(
        &path,
        &[
            "for-each-ref",
            &format,
            "refs/heads",
            "refs/remotes",
            "refs/tags",
        ],
    )
    .await?;
    let counter = regex::Regex::new(r"(ahead|behind) (\d+)").unwrap();
    let mut rows = Vec::new();
    for line in raw.lines() {
        let f: Vec<_> = line.split('\0').collect();
        if f.len() < 12 {
            continue;
        }
        let Some((prefix, kind)) = [
            ("refs/heads/", "branch"),
            ("refs/remotes/", "remote"),
            ("refs/tags/", "tag"),
        ]
        .into_iter()
        .find(|(prefix, _)| f[0].starts_with(prefix)) else {
            continue;
        };
        if kind == "remote" && f[0].ends_with("/HEAD") {
            continue;
        }
        let hash = pair(&f, 1);
        let date = pair(&f, 8);
        let mut row = json!({"refName":f[0],"name":&f[0][prefix.len()..],"type":kind,"current":f[3]=="*","hash":hash,"shortHash":hash.get(..7).unwrap_or(hash),"subject":pair(&f,10),"author":pair(&f,6),"date":date,"upstream":(!f[4].is_empty()).then_some(f[4]),"ahead":0,"behind":0,"gone":f[5].contains("gone")});
        for m in counter.captures_iter(f[5]) {
            row[&m[1]] = json!(m[2].parse::<u64>().unwrap_or(0))
        }
        rows.push((date.parse::<jiff::Timestamp>().ok(), row));
    }
    rows.sort_by(|a, b| match (a.0, b.0) {
        (Some(a), Some(b)) => b.cmp(&a),
        _ => a.1["name"].as_str().cmp(&b.1["name"].as_str()),
    });
    Ok(api::ok(json!(rows
        .into_iter()
        .map(|(_, r)| r)
        .collect::<Vec<_>>())))
}
pub(super) async fn branches(
    State(s): State<Server>,
    Path(name): Path<String>,
    Query(q): Query<Params>,
) -> Reply {
    let path = repo(s, name, &q).await?;
    Ok(api::ok(json!(branch_rows(&path).await?)))
}
async fn branch_rows(path: &std::path::Path) -> Result<Vec<Value>, Failure> {
    let raw = git(
        &path,
        &[
            "branch",
            "-a",
            "--format=%(HEAD)%00%(refname)%00%(objectname:short)%00%(symref:short)",
        ],
    )
    .await?;
    let mut rows = Vec::new();
    for line in raw.lines() {
        let f: Vec<_> = line.split('\0').collect();
        if f.len() != 4 {
            continue;
        }
        let branch = f[1]
            .strip_prefix("refs/heads/")
            .or_else(|| f[1].strip_prefix("refs/"))
            .unwrap_or(f[1]);
        rows.push(json!({"name":branch,"current":f[0]=="*","remote":branch.starts_with("remotes/"),"commitHash":f[2],"ahead":0,"behind":0,"remotes":[]}));
    }
    Ok(rows)
}
pub(super) async fn graph(
    State(s): State<Server>,
    Path(name): Path<String>,
    Query(q): Query<Params>,
) -> Reply {
    let path = repo(s, name, &q).await?;
    let max = q
        .get("max")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(200);
    let skip = q
        .get("skip")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let raw = git(
        &path,
        &[
            "log",
            "--all",
            &format!("--max-count={max}"),
            &format!("--skip={skip}"),
            "-z",
            "--format=%H%x00%aI%x00%s%x00%D%x00%b%x00%aN%x00%aE%x00%P",
        ],
    )
    .await?;
    let mut commits = Vec::new();
    let mut fields = raw.split_terminator('\0');
    while let Some(hash) = fields.next() {
        let f = fields.by_ref().take(7).collect::<Vec<_>>();
        if f.len() != 7 {
            break;
        }
        commits.push(json!({"hash":hash,"abbreviatedHash":hash.get(..7).unwrap_or(hash),"subject":f[1],"body":f[3],"authorName":f[4],"authorEmail":f[5],"authorDate":f[0],"parents":f[6].split_whitespace().collect::<Vec<_>>(),"refs":f[2].split(", ").filter(|s|!s.is_empty()).collect::<Vec<_>>()}));
    }
    let mut branches = branch_rows(&path).await?;
    let names = branches
        .iter()
        .filter_map(|b| {
            b["name"]
                .as_str()?
                .strip_prefix("remotes/")?
                .split_once('/')
        })
        .map(|(r, b)| (r.to_owned(), b.to_owned()))
        .collect::<Vec<_>>();
    for branch in &mut branches {
        if let Some(short) = branch["commitHash"].as_str() {
            if let Some(full) = commits
                .iter()
                .filter_map(|c| c["hash"].as_str())
                .find(|h| h.starts_with(short))
            {
                branch["commitHash"] = json!(full)
            }
        }
        if branch["remote"] == false {
            branch["remotes"] = json!(names
                .iter()
                .filter(|(_, b)| branch["name"] == b.as_str())
                .map(|(r, _)| r)
                .collect::<Vec<_>>())
        }
    }
    let head = git(&path, &["rev-parse", "HEAD"]).await.unwrap_or_default();
    Ok(api::ok(
        json!({"commits":commits,"branches":branches,"head":head.trim()}),
    ))
}
pub(super) async fn pr_url(
    State(s): State<Server>,
    Path(name): Path<String>,
    Query(q): Query<Params>,
) -> Reply {
    let path = repo(s, name, &q).await?;
    let branch = q
        .get("branch")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| bad("Missing query: branch"))?;
    let raw = git(&path, &["remote", "get-url", "--push", "origin"])
        .await
        .unwrap_or_default();
    let parser = regex::Regex::new(
        r"^(?:git@([^:]+):|https?://(?:[^/@]+@)?([^/]+)/)([^/]+)/(.+?)(?:\.git)?$",
    )
    .unwrap();
    let url=parser.captures(raw.trim()).and_then(|m|{
        let host=m.get(1).or_else(||m.get(2))?.as_str();let owner=&m[3];let repo=&m[4];
        let encoded=branch.bytes().map(|b|if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b){(b as char).to_string()}else{format!("%{b:02X}")}).collect::<String>();
        if host.contains("github"){Some(format!("https://{host}/{owner}/{repo}/compare/{encoded}?expand=1"))}
        else if host.contains("gitlab"){Some(format!("https://{host}/{owner}/{repo}/-/merge_requests/new?merge_request[source_branch]={encoded}"))}else{None}
    });
    Ok(api::ok(json!({"url":url})))
}
