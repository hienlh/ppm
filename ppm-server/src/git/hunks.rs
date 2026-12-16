use super::*;
use sha2::{Digest, Sha256};
use std::{path::Path as Dir, process::Stdio};
use tokio::io::AsyncWriteExt;

struct Line {
    kind: u8,
    text: Vec<u8>,
    no_newline: bool,
}
struct Hunk {
    old: i64,
    old_count: i64,
    new: i64,
    new_count: i64,
    heading: Vec<u8>,
    lines: Vec<Line>,
}
struct Diff {
    header: Vec<Vec<u8>>,
    hunks: Vec<Hunk>,
    binary: bool,
}
fn fail(message: impl Into<String>) -> Failure {
    Failure(StatusCode::INTERNAL_SERVER_ERROR, message.into())
}
fn range(txt: &[u8]) -> Option<(i64, i64)> {
    let s = std::str::from_utf8(txt).ok()?;
    let (start, len) = s.split_once(',').unwrap_or((s, "1"));
    Some((start.parse().ok()?, len.parse().ok()?))
}
fn parse(data: &[u8]) -> Diff {
    let mut diff = Diff {
        header: vec![],
        hunks: vec![],
        binary: false,
    };
    let data = data.strip_suffix(b"\n").unwrap_or(data);
    for line in data.split(|b| *b == b'\n') {
        if let Some(body) = line.strip_prefix(b"@@ -") {
            let mut fields = body.splitn(4, |b| *b == b' ');
            if let (Some((old, old_count)), Some((new, new_count)), Some(b"@@")) = (
                fields.next().and_then(range),
                fields.next().and_then(|x| range(x.strip_prefix(b"+")?)),
                fields.next(),
            ) {
                diff.hunks.push(Hunk {
                    old,
                    old_count,
                    new,
                    new_count,
                    heading: fields.next().unwrap_or_default().to_vec(),
                    lines: vec![],
                });
                continue;
            }
        }
        if let Some(h) = diff.hunks.last_mut() {
            match line.first().copied().unwrap_or(b' ') {
                b'\\' => {
                    if let Some(prev) = h.lines.last_mut() {
                        prev.no_newline = true
                    }
                }
                kind @ (b' ' | b'+' | b'-') => h.lines.push(Line {
                    kind,
                    text: line.get(1..).unwrap_or_default().to_vec(),
                    no_newline: false,
                }),
                _ => {}
            }
        } else {
            diff.binary |=
                line.starts_with(b"Binary files ") || line.starts_with(b"GIT binary patch");
            diff.header.push(line.to_vec());
        }
    }
    diff
}
impl Hunk {
    fn id(&self) -> String {
        let mut hash = Sha256::new();
        hash.update(format!("{} {} ", self.old_count, self.new_count));
        hash.update(&self.heading);
        for l in &self.lines {
            hash.update([b'\n', l.kind]);
            if l.no_newline {
                hash.update(b"\\")
            }
            hash.update(&l.text)
        }
        format!("{:x}", hash.finalize())[..32].to_owned()
    }
    fn display(&self) -> Value {
        let lines = self
            .lines
            .iter()
            .map(|l| {
                let mut v =
                    json!({"kind":char::from(l.kind),"text":String::from_utf8_lossy(&l.text)});
                if l.no_newline {
                    v["noNewline"] = json!(true)
                }
                v
            })
            .collect::<Vec<_>>();
        json!({"oldStart":self.old,"oldLines":self.old_count,"newStart":self.new,"newLines":self.new_count,"heading":String::from_utf8_lossy(&self.heading),"lines":lines,"id":self.id()})
    }
}
/// A leading `-` is a legal file name (`-.png`, `--output=x`), so it is not refused here:
/// every git command that takes one of these paths puts it after `--` (and under
/// `--literal-pathspecs`), which is what keeps it from being read as an option.
pub(super) fn check_path(file: &str) -> Result<(), Failure> {
    if file.is_empty() || file.starts_with('/') || file.bytes().any(|b| b.is_ascii_control()) {
        return Err(fail(format!("Invalid file path: \"{file}\"")));
    }
    let mut depth = 0;
    for s in file.split(['/', '\\']) {
        match s {
            "" | "." => {}
            ".." => depth -= 1,
            _ => depth += 1,
        }
        if depth < 0 {
            return Err(fail(format!(
                "File path escapes the repository: \"{file}\""
            )));
        }
    }
    Ok(())
}
async fn read(repo: &Dir, file: &str, index: bool) -> Result<Diff, Failure> {
    check_path(file)?;
    let cwd = subprocess_cwd(repo)?;
    let mut cmd = tokio::process::Command::new("git");
    cmd.current_dir(&cwd)
        .env("GIT_LITERAL_PATHSPECS", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .kill_on_drop(true);
    let mut scratch = None;
    if !index
        && git(
            repo,
            &[
                "--literal-pathspecs",
                "ls-files",
                "--error-unmatch",
                "--",
                file,
            ],
        )
        .await
        .is_err()
    {
        let dir = tempfile::tempdir().map_err(|e| fail(e.to_string()))?;
        let index_path = dir.path().join("index");
        let added = tokio::process::Command::new("git")
            .current_dir(&cwd)
            .env("GIT_INDEX_FILE", &index_path)
            .args(["--literal-pathspecs", "add", "-N", "--", file])
            .output()
            .await
            .map_err(|e| fail(e.to_string()))?;
        if !added.status.success() {
            return Err(fail(String::from_utf8_lossy(&added.stderr).trim()));
        }
        cmd.env("GIT_INDEX_FILE", index_path);
        scratch = Some(dir);
    }
    cmd.args([
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-renames",
        "--no-textconv",
        "--src-prefix=a/",
        "--dst-prefix=b/",
    ]);
    if index {
        cmd.arg("--cached");
    }
    let output = cmd
        .args(["--", file])
        .output()
        .await
        .map_err(|e| fail(e.to_string()))?;
    drop(scratch);
    if !output.status.success() {
        return Err(fail(String::from_utf8_lossy(&output.stderr).trim()));
    }
    Ok(parse(&output.stdout))
}
pub(super) async fn list(
    State(s): State<Server>,
    Path(name): Path<String>,
    Query(q): Query<Params>,
) -> Reply {
    let path = repo(s, name, &q).await?;
    let file = q
        .get("path")
        .filter(|v| !v.is_empty())
        .ok_or_else(|| bad("Missing: path"))?;
    let index = q.get("scope").is_some_and(|v| v == "index");
    let diff = read(&path, file, index).await?;
    Ok(api::ok(
        json!({"filePath":file,"scope":if index{"index"}else{"worktree"},"binary":diff.binary,"hunks":diff.hunks.iter().map(Hunk::display).collect::<Vec<_>>()}),
    ))
}
fn span(start: i64, count: i64) -> String {
    if count == 1 {
        start.to_string()
    } else {
        format!("{start},{count}")
    }
}
fn patch(
    diff: &Diff,
    requested: &[Value],
    reverse: bool,
    refuse_moved: bool,
) -> Result<Vec<u8>, Failure> {
    if diff.binary {
        return Err(fail(
            "A binary file cannot be staged by hunk — stage the whole file.",
        ));
    }
    if diff.hunks.is_empty() {
        return Err(fail("This file has no changes to apply."));
    }
    let ids = diff.hunks.iter().map(Hunk::id).collect::<Vec<_>>();
    let mut selected = std::collections::BTreeMap::new();
    for request in requested {
        let id = request["id"].as_str().unwrap_or("");
        let candidates = ids
            .iter()
            .enumerate()
            .filter(|(i, s)| s.as_str() == id && !selected.contains_key(i))
            .map(|(i, _)| i)
            .collect::<Vec<_>>();
        let hint = request["hunk"].as_u64().map(|v| v as usize);
        let at=hint.filter(|v|candidates.contains(v)).or_else(||candidates.first().copied()).ok_or_else(||fail("The file changed since these hunks were listed, so this selection no longer describes it. Reload and try again."))?;
        if refuse_moved && Some(at) != hint {
            return Err(fail("This change moved in the file since it was listed, and the same edit can appear more than once. Reload and pick it again."));
        }
        let lines = request["lines"].as_array();
        if let Some(lines) = lines {
            for n in lines {
                if n.as_u64()
                    .is_none_or(|i| i >= diff.hunks[at].lines.len() as u64)
                {
                    return Err(fail(format!("No line at index {n} in hunk {at}.")));
                }
            }
        }
        selected.insert(at, lines);
    }
    let (mut offset, mut total_old, mut total_new) = (0, 0, 0);
    let mut output = Vec::new();
    for (i, selection) in selected {
        let h = &diff.hunks[i];
        let mut body = Vec::new();
        let (mut old, mut new) = (0, 0);
        let mut changed = false;
        for (j, l) in h.lines.iter().enumerate() {
            let mut kind = l.kind;
            if kind != b' '
                && selection.is_some_and(|ns| !ns.iter().any(|n| n.as_u64() == Some(j as u64)))
            {
                if kind == if reverse { b'+' } else { b'-' } {
                    kind = b' '
                } else {
                    continue;
                }
            }
            old += i64::from(kind != b'+');
            new += i64::from(kind != b'-');
            changed |= kind != b' ';
            body.push(kind);
            body.extend(&l.text);
            body.push(b'\n');
            if l.no_newline {
                body.extend(b"\\ No newline at end of file\n")
            }
        }
        if !changed {
            continue;
        }
        let old_start = h.old + i64::from(h.old_count == 0 && old > 0);
        let new_start = (h.old + i64::from(h.old_count == 0) + offset - i64::from(new == 0)).max(0);
        output.extend(format!("@@ -{} +{} @@", span(old_start, old), span(new_start, new)).bytes());
        if !h.heading.is_empty() {
            output.push(b' ');
            output.extend(&h.heading)
        }
        output.push(b'\n');
        output.extend(body);
        offset += new - old;
        total_old += old;
        total_new += new;
    }
    if output.is_empty() {
        return Err(fail("The selection contains no actual change."));
    }
    let creates = total_old > 0 && diff.header.iter().any(|l| l.starts_with(b"new file mode"));
    let deletes = total_new > 0
        && diff
            .header
            .iter()
            .any(|l| l.starts_with(b"deleted file mode"));
    let named = diff.header.iter().find_map(|line| {
        if creates {
            line.strip_prefix(b"+++ b/")
        } else if deletes {
            line.strip_prefix(b"--- a/")
        } else {
            None
        }
    });
    let mut result = Vec::new();
    for line in &diff.header {
        if let Some(path) = named {
            if line.starts_with(b"index ")
                || line.starts_with(b"new file mode")
                || line.starts_with(b"deleted file mode")
            {
                continue;
            }
            if line == b"--- /dev/null" || line == b"+++ /dev/null" {
                result.extend(if creates { b"--- a/" } else { b"+++ b/" });
                result.extend(path);
                result.push(b'\n');
                continue;
            }
        }
        result.extend(line);
        result.push(b'\n');
    }
    result.extend(output);
    Ok(result)
}
pub(super) async fn apply(
    State(s): State<Server>,
    Path(name): Path<String>,
    Query(q): Query<Params>,
    OriginalUri(uri): OriginalUri,
    crate::body::Body(b, _): crate::body::Body<Value, crate::body::Caught500>,
) -> Reply {
    let path = repo(s.clone(), name.clone(), &q).await?;
    let result = async {
        let file = b["path"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| bad("Missing: path"))?;
        let hunks = b["hunks"]
            .as_array()
            .filter(|v| !v.is_empty())
            .ok_or_else(|| bad("Missing: hunks"))?;
        if hunks
            .iter()
            .any(|r| r["id"].as_str().is_none_or(str::is_empty))
        {
            return Err(bad("Each hunk needs the id it was listed with"));
        }
        let reverse = uri.path().ends_with("/unstage-hunks");
        let diff = read(&path, file, reverse).await?;
        let bytes = patch(&diff, hunks, reverse, false)?;
        apply_bytes(&path, &bytes, true, reverse).await?;
        Ok(api::ok(if reverse {
            json!({"unstaged":file})
        } else {
            json!({"staged":file})
        }))
    }
    .await;
    let _ = s
        .events
        .send(json!({"type":"git:changed","projectName":name,"repo":repo_display(&path)}).to_string());
    result
}

pub(super) fn whole(reason: &str, detail: bool) -> Value {
    json!({(if detail{"hunks"}else{"blocks"}):[],"added":0,"removed":0,"whole":reason})
}
pub(super) async fn side(
    repo: &Dir,
    file: &str,
    index: bool,
    detail: bool,
) -> Result<Value, Failure> {
    let diff = read(repo, file, index).await?;
    let mut added = 0;
    let mut removed = 0;
    let mut rows = vec![];
    for (i, h) in diff.hunks.iter().enumerate() {
        let plus = h.lines.iter().filter(|l| l.kind == b'+').count();
        let minus = h.lines.iter().filter(|l| l.kind == b'-').count();
        added += plus;
        removed += minus;
        // TS builds the block as id, index, the four counts, added, removed (then heading, lines).
        let mut block = json!({"id":h.id(),"index":i,"oldStart":h.old,"oldLines":h.old_count,"newStart":h.new,"newLines":h.new_count,"added":plus,"removed":minus});
        if detail {
            let shown = h.display();
            block["heading"] = shown["heading"].clone();
            block["lines"] = shown["lines"].clone();
        }
        rows.push(block)
    }
    let why = if diff.binary {
        Some("binary")
    } else if rows.len() > 400 || added + removed > 20000 {
        Some("large")
    } else if rows.is_empty() {
        if diff
            .header
            .iter()
            .any(|l| l.starts_with(b"new file mode") || l.starts_with(b"deleted file mode"))
        {
            Some("empty")
        } else if diff.header.iter().any(|l| l.starts_with(b"old mode")) {
            Some("mode")
        } else {
            Some("unread")
        }
    } else {
        None
    };
    let mut v = if let Some(why) = why {
        whole(why, detail)
    } else {
        json!({(if detail{"hunks"}else{"blocks"}):rows})
    };
    v["added"] = json!(added);
    v["removed"] = json!(removed);
    Ok(v)
}

pub(super) async fn apply_bytes(
    path: &Dir,
    bytes: &[u8],
    cached: bool,
    reverse: bool,
) -> Result<(), Failure> {
    let cwd = subprocess_cwd(path)?;
    let mut cmd = tokio::process::Command::new("git");
    cmd.current_dir(&cwd).arg("apply");
    if cached {
        cmd.arg("--cached");
    }
    if reverse {
        cmd.arg("--reverse");
    }
    let mut child = cmd
        .arg("-")
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| fail(e.to_string()))?;
    let mut stdin = child.stdin.take().unwrap();
    let (write, output) = tokio::join!(
        async move { stdin.write_all(bytes).await },
        child.wait_with_output()
    );
    let output = output.map_err(|e| fail(e.to_string()))?;
    if !output.status.success() {
        return Err(fail(String::from_utf8_lossy(&output.stderr).trim()));
    }
    write.map_err(|e| fail(e.to_string()))?;
    Ok(())
}

pub(super) async fn discard_patch(
    path: &Dir,
    file: &str,
    b: &Value,
) -> Result<(Vec<u8>, Value), Failure> {
    let hunks = b["hunks"]
        .as_array()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| bad("Missing: hunks"))?;
    if hunks
        .iter()
        .any(|r| r["id"].as_str().is_none_or(str::is_empty))
    {
        return Err(bad("Each hunk needs the id it was listed with"));
    }
    let bytes = patch(&read(path, file, false).await?, hunks, true, true)?;
    let data = parse(&bytes)
        .hunks
        .iter()
        .enumerate()
        .map(|(i, h)| {
            let mut v = h.display();
            v["index"] = json!(i);
            v["added"] = json!(h.lines.iter().filter(|l| l.kind == b'+').count());
            v["removed"] = json!(h.lines.iter().filter(|l| l.kind == b'-').count());
            v
        })
        .collect::<Vec<_>>();
    Ok((bytes, json!(data)))
}
