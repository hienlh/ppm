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
    Ok(api::ok(json!(rows)))
}
