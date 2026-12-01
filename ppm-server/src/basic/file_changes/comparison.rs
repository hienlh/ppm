use super::{record_name, Failure, Session};
use crate::files::project::Project;
use axum::http::StatusCode;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use similar::{ChangeTag, TextDiff};
use std::{fs, io::Read, os::unix::fs::MetadataExt, path::Path, process::Command, time::{Duration, Instant}};

const LIMIT: usize = 5 * 1024 * 1024;

#[derive(Default)]
struct Side {
    exists: bool,
    text: Option<String>,
    binary: bool,
    large: bool,
    version: String,
    hash: Option<String>,
}

impl Side {
    fn bytes(bytes: &[u8]) -> Self {
        let large = bytes.len() > LIMIT;
        let binary = !large && bytes.iter().take(8000).any(|b| *b == 0);
        Self { exists: true, text: (!binary && !large).then(|| String::from_utf8_lossy(bytes).into_owned()), binary, large, ..Self::default() }
    }

    fn lines(&self) -> Option<&str> {
        if self.exists { self.text.as_deref() } else { Some("") }
    }
}

fn snapshot(s: &Session, path: &str) -> Option<Side> {
    let name = record_name(path);
    s.chain.iter().find_map(|id| {
        let file = fs::File::open(s.home.join("session-baselines").join(id).join(&name)).ok()?;
        let v: Value = serde_json::from_reader(file.take((LIMIT * 6 + 65536) as u64)).ok()?;
        if v["path"].as_str() != Some(path) { return None; }
        Some(Side { exists: v["existed"].as_bool()?, text: v["content"].as_str().map(str::to_owned),
            binary: v["binary"] == true, large: v["tooLarge"] == true, ..Side::default() })
    })
}

fn head(path: &Path) -> Option<Side> {
    let dir = path.ancestors().skip(1).find(|p| p.is_dir())?;
    let root = Command::new("git").current_dir(dir).args(["rev-parse","--show-toplevel"]).output().ok()?;
    if !root.status.success() { return None; }
    let root = std::str::from_utf8(&root.stdout).ok()?.trim_end_matches('\n');
    let rel = path.strip_prefix(root).ok()?.to_str()?;
    let git = |args: &[&str]| Command::new("git").current_dir(root).arg("--literal-pathspecs").args(args).output().ok();
    let listing = git(&["ls-tree","-z","HEAD","--",rel])?;
    let Some(entry) = listing.stdout.split(|b| *b == 0).find(|e| e.splitn(2,|b| *b == b'\t').nth(1) == Some(rel.as_bytes())) else { return Some(Side::default()); };
    if !(entry.starts_with(b"100644 blob ") || entry.starts_with(b"100755 blob ")) { return None; }
    let oid = std::str::from_utf8(entry.split(|b| *b == b'\t').next()?).ok()?.split_whitespace().nth(2)?;
    let size = git(&["cat-file","-s",oid])?;
    if std::str::from_utf8(&size.stdout).ok()?.trim().parse::<usize>().ok()? > LIMIT {
        return Some(Side { exists:true, large:true, ..Side::default() });
    }
    let blob = git(&["cat-file","blob",oid])?;
    blob.status.success().then(|| Side::bytes(&blob.stdout))
}

fn hash53(text: &str) -> String {
    let (mut a, mut b) = (0xdeadbeefu32, 0x41c6ce57u32);
    for unit in text.encode_utf16().map(u32::from) {
        a = (a ^ unit).wrapping_mul(2654435761);
        b = (b ^ unit).wrapping_mul(1597334677);
    }
    a = (a ^ (a >> 16)).wrapping_mul(2246822507) ^ (b ^ (b >> 13)).wrapping_mul(3266489909);
    b = (b ^ (b >> 16)).wrapping_mul(2246822507) ^ (a ^ (a >> 13)).wrapping_mul(3266489909);
    let mut n = (u64::from(b & 2097151) << 32) | u64::from(a);
    let mut digits = Vec::new();
    loop {
        digits.push(char::from_digit((n % 36) as u32, 36).unwrap());
        n /= 36;
        if n == 0 { break; }
    }
    digits.into_iter().rev().collect()
}

fn blocks(change: &mut Value, before: &str, after: &str) {
    let timeout = Duration::from_millis(200);
    let start = Instant::now();
    let diff = TextDiff::configure().timeout(timeout).diff_lines(before,after);
    if start.elapsed() >= timeout { return; }
    let (mut additions, mut deletions) = (0, 0);
    let mut blocks = Vec::new();
    for group in diff.grouped_ops(3) {
        let offset = group[0].old_range().start;
        let (mut added, mut removed) = (0,0);
        let mut content = String::new();
        for op in group {
            for line in diff.iter_changes(&op) {
                let prefix = match line.tag() {
                    ChangeTag::Equal => ' ',
                    ChangeTag::Delete => { removed += 1; '-' },
                    ChangeTag::Insert => { added += 1; '+' },
                };
                content.push(prefix);
                content.push_str(line.value());
            }
        }
        additions += added;
        deletions += removed;
        blocks.push(json!({"key":format!("{offset}.{}",hash53(&content)),"added":added,"removed":removed}));
    }
    change["additions"] = json!(additions);
    change["deletions"] = json!(deletions);
    change["base"] = json!(&format!("{:x}",Sha256::digest(before))[..16]);
    change["blocks"] = json!(blocks);
}

pub(super) fn revert_text(before:&str, after:&str, blocks:&[Value], keys:&[Value]) -> Option<String> {
    let diff = TextDiff::configure().timeout(Duration::from_millis(200)).diff_lines(before,after);
    let groups = diff.grouped_ops(3);
    if groups.len() != blocks.len() || keys.iter().filter_map(Value::as_str).any(|k|!blocks.iter().any(|b|b["key"]==k)) {return None;}
    let old: Vec<_> = before.split_inclusive('\n').collect();
    let mut new: Vec<_> = after.split_inclusive('\n').collect();
    for (group,block) in groups.iter().zip(blocks).rev() {
        if !keys.contains(&block["key"]) {continue;}
        let first = group.first()?;
        let last = group.last()?;
        let from = first.old_range().start..last.old_range().end;
        let to = first.new_range().start..last.new_range().end;
        new.splice(to,old[from].iter().copied());
    }
    Some(new.concat())
}

pub(super) fn compare(s: &Session, reader: &Project, path: &Path, include_text: bool) -> Result<Option<Value>, Failure> {
    evaluate(s, reader, path, include_text, None)
}

pub(super) fn evaluate(s: &Session, reader: &Project, path: &Path, include_text: bool, mark_record: Option<&mut Value>) -> Result<Option<Value>, Failure> {
    let name = path.to_string_lossy();
    let saved = snapshot(s, &name);
    let source = if saved.is_some() { "session" } else { "head" };
    let Some(before) = saved.or_else(|| super::inside(&s.project_path,path).then(|| head(path)).flatten()) else { return Ok(None); };
    let after = match reader.file(&name) {
        Ok(file) => {
            let io_failure = |e: std::io::Error| Failure(StatusCode::INTERNAL_SERVER_ERROR,e.to_string());
            let meta = file.metadata().map_err(io_failure)?;
            let mut bytes = Vec::new();
            if meta.len() <= LIMIT as u64 { file.take((LIMIT+1) as u64).read_to_end(&mut bytes).map_err(io_failure)?; }
            let mut side = if meta.len() > LIMIT as u64 { Side { exists:true, large:true, ..Side::default() } } else { Side::bytes(&bytes) };
            let ms = meta.mtime() as f64 * 1000.0 + meta.mtime_nsec() as f64 / 1e6;
            side.version = format!("{}:{ms}",meta.len());
            if !side.large { side.hash = Some(format!("{:x}",Sha256::digest(&bytes))); }
            side
        }
        Err(Failure(StatusCode::NOT_FOUND,_)) => Side::default(),
        Err(e) => return Err(e),
    };
    if !before.exists && !after.exists || before.exists && after.exists && before.text.is_some() && before.text == after.text { return Ok(None); }
    let status = if !before.exists { "added" } else if !after.exists { "deleted" } else { "modified" };
    let mut change = json!({"path":name,"status":status,"baseline":source,"version":after.version});
    if before.binary || after.binary { change["binary"] = json!(true); }
    if before.large || after.large { change["tooLarge"] = json!(true); }
    if let Some(record) = mark_record {
        *record = json!({"path":name, "existed":after.exists, "markedAt":super::now()});
        if after.exists {
            record["version"] = json!(after.version);
            if let Some(ref content) = after.text { record["content"] = json!(content); }
            if let Some(ref hash) = after.hash { record["hash"] = json!(hash); }
            if after.binary { record["binary"] = json!(true); }
            if after.large { record["tooLarge"] = json!(true); }
        }
    }
    let mark = s.chain.iter().find_map(|id| super::has_record_in(s,id,&name)).filter(|m| m["cleared"] != true);
    let marked = mark.as_ref().is_some_and(|m| {
        if !after.exists || m["existed"] != true { return !after.exists && m["existed"] == false; }
        match (m["hash"].as_str(),after.hash.as_deref()) {
            (Some(left),Some(right)) => left == right,
            _ => m["version"].as_str() == Some(&after.version),
        }
    });
    let base = if let Some(m) = mark.as_ref().filter(|_| !marked) {
        change["sinceReview"] = json!(true);
        if m["existed"] == false { Some("") } else { m["content"].as_str() }
    } else { before.lines() };
    if let (Some(old), Some(new)) = (base,after.lines()) { blocks(&mut change,old,new); }
    if marked {
        change["reviewed"] = json!(true);
        for block in change.get_mut("blocks").and_then(Value::as_array_mut).into_iter().flatten() {
            block["kept"] = json!(true);
        }
    } else if let Some(old) = base {
        let kept = super::answers::kept(s,&name,&format!("{:x}",Sha256::digest(old)));
        for block in change.get_mut("blocks").and_then(Value::as_array_mut).into_iter().flatten() {
            if block["key"].as_str().is_some_and(|k|kept.contains(k)) {block["kept"] = json!(true);}
        }
    }
    if include_text {
        change["original"] = json!(base.unwrap_or(""));
        change["modified"] = json!(after.lines().unwrap_or(""));
    }
    Ok(Some(change))
}
