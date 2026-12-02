use super::{answers, record_name, Failure, Session};
use crate::files::project::Project;
use serde_json::{json, Value};
use similar::{ChangeTag, TextDiff};
use std::{
    collections::HashSet,
    fs,
    io::{BufRead, BufReader, Read},
    os::unix::fs::MetadataExt,
    path::Path,
    time::Duration,
};

struct Run {
    before: Option<String>,
    after: Option<String>,
    created: bool,
    deleted: bool,
    end: usize,
}
struct Plan {
    file: Value,
    before: Option<Vec<u8>>,
    after: Option<Vec<u8>>,
}

pub(super) fn replay(previous: Option<&str>, entry: &Value, last_hash: &Value) -> Option<String> {
    if entry.get("k").is_some() {
        return None;
    }
    if entry["h"].is_null() {
        return Some(String::new());
    }
    if let Some(full) = entry["f"].as_str() {
        return Some(full.to_owned());
    }
    let previous = previous?;
    if let Some(delta) = entry["d"].as_array() {
        let lines: Vec<_> = previous.split_inclusive('\n').collect();
        let mut at = 0usize;
        let mut text = String::new();
        for op in delta {
            if let Some(s) = op.as_str() {
                text.push_str(s);
            } else {
                let n = op.as_i64()?;
                let end = at.checked_add(n.unsigned_abs() as usize)?;
                let span = lines.get(at..end)?;
                if n > 0 {
                    for l in span {
                        text.push_str(l);
                    }
                }
                at = end;
            }
        }
        return (at == lines.len()).then_some(text);
    }
    (&entry["h"] == last_hash).then(|| previous.to_owned())
}

fn read_runs(path: &Path, calls: &HashSet<&str>) -> Option<(String, Vec<Run>)> {
    let file = fs::File::open(path).ok()?;
    let mut lines = BufReader::new(file).lines();
    let header: Value = serde_json::from_str(&lines.next()?.ok()?).ok()?;
    let name = header["path"].as_str()?;
    if !Path::new(name).is_absolute()
        || path.file_stem() != Path::new(&record_name(name)).file_stem()
    {
        return None;
    }
    let mut runs: Vec<Run> = Vec::new();
    let mut active = false;
    let mut text = Some(String::new());
    let mut last = Value::Null;
    for (index, line) in lines.map_while(Result::ok).enumerate() {
        let Ok(e) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let Some(call) = e["c"].as_str() else {
            continue;
        };
        if e["p"] != "a" && e["p"] != "b" {
            continue;
        }
        let next = replay(text.as_deref(), &e, &last["h"]);
        if e["p"] == "a" && last["p"] == "b" && last["c"] == call && calls.contains(call) {
            if !active {
                runs.push(Run {
                    before: text.clone(),
                    after: None,
                    created: last["h"].is_null(),
                    deleted: false,
                    end: index,
                });
            }
            let run = runs.last_mut()?;
            run.after = next.clone();
            run.deleted = e["h"].is_null();
            run.end = index;
            if next.is_none() {
                run.before = None;
            }
            active = true;
        } else if last["h"] != e["h"] {
            active = false;
        }
        text = next;
        last = e;
    }
    (!runs.is_empty()).then(|| (name.into(), runs))
}

fn locations(from: &str, to: &str) -> Vec<Option<usize>> {
    let mut map = vec![None; from.split_inclusive('\n').count()];
    for c in TextDiff::configure()
        .timeout(Duration::from_secs(1))
        .diff_lines(from, to)
        .iter_all_changes()
    {
        if c.tag() == ChangeTag::Equal {
            map[c.old_index().unwrap()] = c.new_index();
        }
    }
    map
}

fn changed_by(log: &Path, run: &Run, span: std::ops::Range<usize>, disk: &str) -> Vec<String> {
    let mut text = run.after.clone().unwrap_or_default();
    let count = text.split_inclusive('\n').count();
    let mut owned: Vec<bool> = (0..count)
        .map(|i| span.contains(&i) || span.is_empty() && (i + 1 == span.start || i == span.start))
        .collect();
    let mut labels = Vec::new();
    let mut step = |next: &str, label: &str| {
        if text == next {
            return;
        }
        let mut next_owned = Vec::new();
        let mut cursor = 0;
        let mut touched = false;
        for c in TextDiff::configure()
            .timeout(Duration::from_secs(1))
            .diff_lines(text.as_str(), next)
            .iter_all_changes()
        {
            match c.tag() {
                ChangeTag::Equal => {
                    next_owned.push(owned[cursor]);
                    cursor += 1;
                }
                ChangeTag::Delete => {
                    touched |= owned[cursor];
                    cursor += 1;
                }
                ChangeTag::Insert => {
                    let left = cursor
                        .checked_sub(1)
                        .map_or(span.is_empty() && span.start == 0, |i| owned[i]);
                    let right = owned
                        .get(cursor)
                        .copied()
                        .unwrap_or(span.is_empty() && span.start == count);
                    touched |= left && right;
                    next_owned.push(false);
                }
            }
        }
        if touched && !labels.iter().any(|s| s == label) {
            labels.push(label.to_owned());
        }
        text = next.to_owned();
        owned = next_owned;
    };
    let mut prev = run.after.clone();
    let mut last = Value::Null;
    if let Ok(f) = fs::File::open(log) {
        for (i, line) in BufReader::new(f)
            .lines()
            .skip(1)
            .map_while(Result::ok)
            .enumerate()
            .skip(run.end)
        {
            let Ok(e) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if i > run.end && e["c"].is_string() {
                prev = replay(prev.as_deref(), &e, &last["h"]);
                if let Some(ref next) = prev {
                    step(
                        next,
                        if e["p"] == "a" && last["p"] == "b" && last["c"] == e["c"] {
                            e["c"].as_str().unwrap()
                        } else {
                            ""
                        },
                    );
                }
            }
            last = e;
        }
    }
    step(disk, "");
    labels
}

fn plan(reader: &Project, path: &str, runs: &[Run], log: &Path, calls: &HashSet<&str>) -> Plan {
    let mut version = String::new();
    let mut original = None;
    let mut error = None;
    match reader.file(path) {
        Ok(f) => match f.metadata() {
            Ok(m) => {
                version = format!(
                    "{}:{}",
                    m.len(),
                    m.mtime() as f64 * 1000.0 + m.mtime_nsec() as f64 / 1e6
                );
                let mut buf = Vec::new();
                if m.len() > 5 * 1024 * 1024 {
                    error = Some("This file is too large to revert by lines.".into());
                } else if let Err(e) = f.take(5 * 1024 * 1024 + 1).read_to_end(&mut buf) {
                    error = Some(e.to_string());
                } else if buf.iter().take(8000).any(|b| *b == 0) {
                    error = Some("A binary file cannot be reverted by lines.".into());
                } else {
                    original = Some(buf);
                }
            }
            Err(e) => error = Some(e.to_string()),
        },
        Err(Failure(axum::http::StatusCode::NOT_FOUND, _)) => (),
        Err(e) => error = Some(e.1),
    }
    let mut file = json!({"path":path,"version":version,"action":"none","changes":0,"added":0,"removed":0,"skipped":[]});
    let mut working = String::from_utf8_lossy(original.as_deref().unwrap_or_default()).into_owned();
    let mut exists = original.is_some();
    let mut changes = 0;
    let mut added = 0;
    let mut removed = 0;
    let mut skipped = Vec::new();
    for run in runs.iter().rev() {
        if error.is_some() {
            break;
        }
        let (Some(old), Some(new)) = (&run.before, &run.after) else {
            error = Some("This turn left the file binary or too large to revert by lines.".into());
            break;
        };
        if [old, new, &working].iter().any(|v| v.contains('\u{fffd}')) {
            error = Some(
                "This file is not plain UTF-8 text, so it can only be reverted by hand.".into(),
            );
            break;
        }
        let at = locations(new, &working);
        let was = locations(old, &working);
        let mut lines: Vec<_> = working.split_inclusive('\n').collect();
        let count = lines.len();
        let before: Vec<_> = old.split_inclusive('\n').collect();
        let diff = TextDiff::configure()
            .timeout(Duration::from_secs(1))
            .diff_lines(old, new);
        let mut held = false;
        for op in diff.ops().iter().rev() {
            if op.tag() == similar::DiffTag::Equal {
                continue;
            }
            let o = op.old_range();
            let n = op.new_range();
            let start = if o.start == 0 {
                Some(0)
            } else {
                was[o.start - 1].map(|i| i + 1)
            };
            if start.is_some_and(|s| {
                o.clone().enumerate().all(|(j, i)| was[i] == Some(s + j))
                    && was.get(o.end).copied().unwrap_or(Some(count)) == Some(s + o.len())
            }) {
                continue;
            }
            let place = if n.is_empty() {
                let prev = if n.start == 0 {
                    Some(0)
                } else {
                    at[n.start - 1].map(|i| i + 1)
                };
                let next = at.get(n.end).copied().unwrap_or(Some(count));
                match (prev, next) {
                    (Some(p), Some(q)) if p != q => None,
                    (p, q) => p.or(q),
                }
            } else {
                at[n.start].filter(|s| n.clone().enumerate().all(|(j, i)| at[i] == Some(*s + j)))
            };
            if let Some(p) = place {
                lines.splice(p..p + n.len(), before[o.clone()].iter().copied());
                changes += 1;
                added += n.len();
                removed += o.len();
            } else {
                held = true;
                let line = at
                    .iter()
                    .take(n.start + 1)
                    .enumerate()
                    .rev()
                    .find_map(|(i, pos)| pos.map(|p| p + if i < n.start { 2 } else { 1 }))
                    .unwrap_or(1);
                let mut by = changed_by(
                    log,
                    run,
                    n.clone(),
                    &String::from_utf8_lossy(original.as_deref().unwrap_or_default()),
                );
                let had_labels = !by.is_empty();
                by.retain(|c| !calls.contains(c.as_str()));
                if !had_labels || !by.is_empty() {
                    skipped.push(json!({"line":line,"by":by}));
                }
            }
        }
        working = lines.concat();
        if run.deleted && !exists {
            exists = !run.created;
        } else if run.created && exists && working.is_empty() && !held {
            exists = false;
        }
    }
    if let Some(e) = error {
        file["error"] = json!(e);
        return Plan {
            file,
            before: None,
            after: None,
        };
    }
    let after = exists.then(|| working.into_bytes());
    let action = match (original.is_some(), exists) {
        (true, false) => "delete",
        (false, true) => "restore",
        _ if original != after => "edit",
        _ => "none",
    };
    skipped.sort_by_key(|s| s["line"].as_u64());
    file["action"] = json!(action);
    file["changes"] = json!(changes);
    file["added"] = json!(added);
    file["removed"] = json!(removed);
    file["skipped"] = json!(skipped);
    Plan {
        file,
        before: original,
        after,
    }
}

pub(super) fn run(
    s: &Session,
    reader: &Project,
    calls: &HashSet<&str>,
    apply: Option<&Vec<Value>>,
) -> Result<Value, Failure> {
    let root = answers::dir(s);
    let mut plans = Vec::new();
    if let Ok(logs) = fs::read_dir(root.join("history")) {
        for log in logs.flatten() {
            if !log.file_type().is_ok_and(|t| t.is_file())
                || log.path().extension().is_none_or(|x| x != "jsonl")
            {
                continue;
            }
            if let Some((path, runs)) = read_runs(&log.path(), calls) {
                plans.push(plan(reader, &path, &runs, &log.path(), calls));
            }
        }
    }
    plans.sort_by(|a, b| a.file["path"].as_str().cmp(&b.file["path"].as_str()));
    let files = |plans: &[Plan]| plans.iter().map(|p| p.file.clone()).collect::<Vec<_>>();
    let Some(shown) = apply else {
        return Ok(json!({"files":files(&plans)}));
    };
    if plans.iter().any(|p| {
        shown
            .iter()
            .rev()
            .find(|f| f["path"] == p.file["path"])
            .is_none_or(|f| f["version"] != p.file["version"])
    }) {
        return Ok(json!({"files":files(&plans),"stale":true}));
    }
    let id = uuid::Uuid::new_v4().to_string();
    let dir = root.join("undo");
    let journal = dir.join(format!("{id}.json"));
    let mut entries = Vec::new();
    let mut blobs = Vec::new();
    let mut ok = true;
    for p in plans.iter().filter(|p| p.file["action"] != "none") {
        let index = entries.len();
        let path = p.file["path"].as_str().unwrap();
        let records = answers::records(s, path);
        for (suffix, bytes) in [("before", &p.before), ("after", &p.after)] {
            if let Some(bytes) = bytes {
                let blob = dir.join(format!("{id}.{index}.{suffix}"));
                ok &= answers::write(&blob, bytes).is_ok();
                blobs.push(blob);
            }
        }
        entries.push(json!({"path":path,"records":{"before":records,"after":records},"revert":{"blob":index,"before":p.before.is_some(),"after":p.after.is_some()}}));
    }
    if entries.is_empty() {
        return Ok(json!({"files":files(&plans)}));
    }
    let record =
        |entries: &[Value]| json!({"id":id,"createdAt":super::now(),"entries":entries}).to_string();
    ok = ok && answers::write(&journal, record(&entries).as_bytes()).is_ok();
    let mut written = Vec::new();
    for (p, e) in plans
        .iter_mut()
        .filter(|p| p.file["action"] != "none")
        .zip(&entries)
    {
        let name = e["path"].as_str().unwrap();
        let err = if !ok {
            Some("What Undo needs could not be saved, so nothing was written.".into())
        } else if answers::state(reader, name).ok().as_ref() != Some(&p.before) {
            Some(
                "This file changed while the turn was being reverted, so it was left as it is."
                    .into(),
            )
        } else {
            reader
                .replace_reviewed_file(name, p.after.as_deref())
                .err()
                .map(|e| e.1)
        };
        if let Some(e) = err {
            p.file["action"] = json!("none");
            p.file["error"] = json!(e);
        } else {
            written.push(e.clone());
        }
    }
    if written.is_empty() {
        let _ = fs::remove_file(journal);
        for b in blobs {
            let _ = fs::remove_file(b);
        }
        return Ok(json!({"files":files(&plans)}));
    }
    if entries.len() != written.len() {
        let _ = answers::write(&journal, record(&written).as_bytes());
    }
    Ok(json!({"files":files(&plans),"undoId":id}))
}
