use super::*;
pub(super) async fn blame(
    State(s): State<Server>,
    Path(name): Path<String>,
    Query(q): Query<Params>,
) -> Reply {
    let path = repo(s, name, &q).await?;
    let file = q
        .get("path")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| bad("Missing: path"))?;
    hunks::check_path(file)?;
    let mut args = vec!["blame", "--porcelain", "-w"];
    if let Some(rev) = q.get("rev").filter(|s| !s.is_empty()) {
        args.push(blob::safe_rev(rev).map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.1))?)
    }
    args.extend(["--", file]);
    let mut commits = json!({});
    let mut rows = vec![];
    let raw = match git(&path, &args).await {
        Ok(s) => s,
        Err(e)
            if [
                "no such path",
                "does not have",
                "is outside repository",
                "no such file",
            ]
            .iter()
            .any(|m| e.1.to_lowercase().contains(m)) =>
        {
            String::new()
        }
        Err(e) => return Err(e),
    };
    let head = regex::Regex::new(r"^([a-f0-9]{40}) (\d+) (\d+)(?: \d+)?$").unwrap();
    let mut record = None;
    for line in raw.split('\n') {
        if let Some(cap) = head.captures(line) {
            let hash = cap.get(1).unwrap().as_str();
            if commits.get(hash).is_none() {
                let uncommitted = hash.bytes().all(|v| v == b'0');
                commits[hash] = json!({"hash":hash,"author":if uncommitted{"You"}else{""},"authorMail":"","authorTime":0,"summary":if uncommitted{"Uncommitted changes"}else{""}})
            }
            record = Some((
                hash,
                cap[2].parse::<u64>().unwrap_or(0),
                cap[3].parse::<u64>().unwrap_or(0),
            ));
        } else if let Some((hash, orig, end)) = record {
            if line.starts_with('\t') {
                rows.push(json!({"hash":hash,"finalLine":end,"origLine":orig}));
                record = None;
                continue;
            }
            let (key, value) = line.split_once(' ').unwrap_or((line, ""));
            match key {
                "author" | "summary" if !value.is_empty() => commits[hash][key] = json!(value),
                "author-mail" => {
                    commits[hash]["authorMail"] =
                        json!(value.trim_start_matches('<').trim_end_matches('>'))
                }
                "author-time" => {
                    commits[hash]["authorTime"] = json!(value.parse::<i64>().unwrap_or(0))
                }
                "filename" => commits[hash]["filename"] = json!(value),
                "previous" => commits[hash]["previous"] = json!(value.split(' ').next()),
                _ => {}
            }
        }
    }
    Ok(api::ok(json!({"lines":rows,"commits":commits})))
}

pub(super) async fn detail(
    State(s): State<Server>,
    Path(name): Path<String>,
    Query(q): Query<Params>,
) -> Reply {
    let path = repo(s, name, &q).await?;
    let hash = q
        .get("hash")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| bad("Missing: hash"))?;
    let file = q
        .get("path")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| bad("Missing: path"))?;
    let line = q
        .get("line")
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|&v| v >= 1)
        .ok_or_else(|| bad("Invalid: line"))?;
    if !(7..=40).contains(&hash.len())
        || !hash
            .bytes()
            .all(|v| v.is_ascii_digit() || (b'a'..=b'f').contains(&v))
    {
        return Err(Failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Invalid commit hash: \"{hash}\""),
        ));
    }
    hunks::check_path(file)?;
    let meta = match git(
        &path,
        &[
            "show",
            "--format=%H%x00%an%x00%ae%x00%at%x00%B%x00",
            "--no-patch",
            hash,
        ],
    )
    .await
    {
        Ok(v) => v,
        Err(e)
            if [
                "bad revision",
                "unknown revision",
                "bad object",
                "not a valid object name",
            ]
            .iter()
            .any(|m| e.1.contains(m)) =>
        {
            return Ok(api::ok(Value::Null))
        }
        Err(e) => return Err(e),
    };
    let fields: Vec<_> = meta.split('\0').collect();
    if fields.len() < 6 {
        return Ok(api::ok(Value::Null));
    }
    let patch = git(
        &path,
        &["show", "--format=", "--unified=0", hash, "--", file],
    )
    .await?;
    let re = regex::Regex::new(r"^@@ -\d+(?:,\d+)? \+(\d+)(?:,(\d+))? @@").unwrap();
    let mut target = None;
    let mut removed = vec![];
    let mut added = vec![];
    for raw in patch.split('\n') {
        if let Some(m) = re.captures(raw) {
            if target.is_some() {
                break;
            }
            let start = m[1].parse::<u64>().unwrap_or(0);
            let count = m
                .get(2)
                .and_then(|m| m.as_str().parse::<u64>().ok())
                .unwrap_or(1);
            if line >= start && line - start < count {
                target = Some((line - start) as usize)
            }
        } else if target.is_some() {
            if raw.starts_with("diff --git") {
                break;
            }
            if let Some(text) = raw.strip_prefix('-') {
                if removed.len() < 3 {
                    removed.push(text)
                }
            }
            if let Some(text) = raw.strip_prefix('+') {
                added.push(text)
            }
        }
    }
    let added = target
        .and_then(|n| added.get(n).or(added.first()))
        .into_iter()
        .collect::<Vec<_>>();
    Ok(api::ok(
        json!({"hash":fields[0],"author":fields[1],"authorMail":fields[2],"authorTime":fields[3].parse::<i64>().unwrap_or(0),"message":fields[4].trim_end(),"added":added,"removed":removed}),
    ))
}
