//! Post-turn transcript redaction (`transcript-redactor.ts`).
//!
//! After a turn in which an AI was handed secure or sealed vault values, rewrites the
//! provider's JSONL transcript/rollout files atomically (private 0o600 temp + rename,
//! verifying size/mtime unchanged before replacing) so those values become `[vault:<name>]`.
use super::scrubber::{loose_pattern, secret_fragments, HOLD_MS};
use regex::Regex;
use serde_json::{Map, Value};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, OpenOptions},
    io::{BufRead, BufReader, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const SETTLE_MS: u64 = 3_000;
const STABLE_MS: u64 = 1_000;
const MAX_TRIES: usize = 8;

static NEXT_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Clone)]
struct RedactItem {
    name: String,
    patterns: Vec<Regex>,
}

fn compile_items(values: &[(String, String)]) -> Vec<RedactItem> {
    let mut out = Vec::new();
    for (name, value) in values {
        let non_ws_len = value.chars().filter(|c| !c.is_whitespace()).count();
        if non_ws_len < 4 {
            continue;
        }
        let mut patterns = Vec::new();
        for frag in secret_fragments(value) {
            if let Some(p) = loose_pattern(&frag) {
                patterns.push(p);
            }
            if let Ok(encoded) = serde_json::to_string(&frag) {
                let inner = &encoded[1..encoded.len().saturating_sub(1)];
                if inner != frag {
                    if let Some(p) = loose_pattern(inner) {
                        patterns.push(p);
                    }
                }
            }
        }
        if !patterns.is_empty() {
            out.push(RedactItem {
                name: name.clone(),
                patterns,
            });
        }
    }
    out
}

fn mentions(line: &str, items: &[RedactItem]) -> bool {
    items
        .iter()
        .any(|it| it.patterns.iter().any(|p| p.is_match(line)))
}

fn rewrite_strings(v: Value, items: &[RedactItem], depth: usize) -> Value {
    if depth > 64 {
        return v;
    }
    match v {
        Value::String(mut s) => {
            for it in items {
                let clean: String = it.name.chars().filter(|c| *c != '[' && *c != ']').collect();
                let tag = format!("[vault:{clean}]");
                for p in &it.patterns {
                    if p.is_match(&s) {
                        s = p.replace_all(&s, regex::NoExpand(tag.as_str())).into_owned();
                    }
                }
            }
            Value::String(s)
        }
        Value::Array(arr) => Value::Array(
            arr.into_iter()
                .map(|c| rewrite_strings(c, items, depth + 1))
                .collect(),
        ),
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, c) in map {
                out.insert(k, rewrite_strings(c, items, depth + 1));
            }
            Value::Object(out)
        }
        other => other,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum RedactOutcome {
    Changed,
    Clean,
    Busy,
    Missing,
}

/// Rewrites one JSONL file in place via a 0o600 temp file + atomic rename, touching only lines
/// that contain a held vault value. Returns `Busy` if the file changed size or mtime while read.
pub fn redact_jsonl_file(path: &Path, values: &[(String, String)]) -> RedactOutcome {
    let items = compile_items(values);
    if items.is_empty() {
        return RedactOutcome::Clean;
    }
    let Ok(before) = fs::metadata(path) else {
        return RedactOutcome::Missing;
    };
    let before_len = before.len();
    let before_mtime = before.modified().ok();

    let seq = NEXT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or("jsonl");
    let tmp = path.with_file_name(format!(".{fname}.vault-{}-{seq}.tmp", std::process::id()));

    let Ok(src) = fs::File::open(path) else {
        return RedactOutcome::Missing;
    };
    let Ok(mut dst) = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
    else {
        return RedactOutcome::Busy;
    };

    let mut changed_lines = 0usize;
    let mut reader = BufReader::new(src);
    let mut line_buf = String::new();
    loop {
        line_buf.clear();
        match reader.read_line(&mut line_buf) {
            Ok(0) => break,
            Ok(_) => {
                let has_nl = line_buf.ends_with('\n');
                let trimmed_nl = if has_nl {
                    &line_buf[..line_buf.len() - 1]
                } else {
                    &line_buf[..]
                };
                let (core, cr) = if let Some(stripped) = trimmed_nl.strip_suffix('\r') {
                    (stripped, "\r")
                } else {
                    (trimmed_nl, "")
                };
                let mut out_line = core.to_owned();
                if !core.is_empty() && mentions(core, &items) {
                    if let Ok(parsed) = serde_json::from_str::<Value>(core) {
                        let rewritten = rewrite_strings(parsed, &items, 0).to_string();
                        if rewritten != core {
                            out_line = rewritten;
                            changed_lines += 1;
                        }
                    }
                }
                if dst.write_all(out_line.as_bytes()).is_err()
                    || dst.write_all(cr.as_bytes()).is_err()
                    || (has_nl && dst.write_all(b"\n").is_err())
                {
                    drop(dst);
                    let _ = fs::remove_file(&tmp);
                    return RedactOutcome::Busy;
                }
            }
            Err(_) => {
                drop(dst);
                let _ = fs::remove_file(&tmp);
                return RedactOutcome::Busy;
            }
        }
    }
    drop(dst);

    if changed_lines == 0 {
        let _ = fs::remove_file(&tmp);
        return RedactOutcome::Clean;
    }

    let Ok(after) = fs::metadata(path) else {
        let _ = fs::remove_file(&tmp);
        return RedactOutcome::Missing;
    };
    if after.len() != before_len || after.modified().ok() != before_mtime {
        let _ = fs::remove_file(&tmp);
        return RedactOutcome::Busy;
    }
    if fs::rename(&tmp, path).is_err() {
        let _ = fs::remove_file(&tmp);
        return RedactOutcome::Busy;
    }
    RedactOutcome::Changed
}

#[derive(Clone)]
struct Noted {
    values: Vec<(String, String)>,
    until: i64,
}

#[derive(Clone, Default)]
pub struct TranscriptRedactor {
    noted: Arc<Mutex<HashMap<String, Noted>>>,
    working: Arc<Mutex<HashSet<String>>>,
    again: Arc<Mutex<HashSet<String>>>,
}

impl TranscriptRedactor {
    pub fn note(&self, session_id: &str, items: &[(String, String)]) {
        let now = now_ms();
        let mut map = self.noted.lock().unwrap();
        map.retain(|_, n| n.until > now);
        let entry = map.entry(session_id.to_owned()).or_insert(Noted {
            values: Vec::new(),
            until: 0,
        });
        for (name, val) in items {
            if val.chars().filter(|c| !c.is_whitespace()).count() < 4 {
                continue;
            }
            if !entry.values.iter().any(|(n, v)| n == name && v == val) {
                entry.values.push((name.clone(), val.clone()));
            }
        }
        entry.until = now + HOLD_MS;
        if entry.values.is_empty() {
            map.remove(session_id);
        }
    }

    pub fn values_for(&self, session_id: &str) -> Vec<(String, String)> {
        let now = now_ms();
        let mut map = self.noted.lock().unwrap();
        map.retain(|_, n| n.until > now);
        map.get(session_id)
            .map(|n| n.values.clone())
            .unwrap_or_default()
    }

    pub fn forget(&self, session_id: &str) {
        self.noted.lock().unwrap().remove(session_id);
    }

    pub fn rekey(&self, old_id: &str, new_id: &str) {
        if old_id == new_id {
            return;
        }
        let mut map = self.noted.lock().unwrap();
        let Some(old) = map.remove(old_id) else {
            return;
        };
        let entry = map.entry(new_id.to_owned()).or_insert(Noted {
            values: Vec::new(),
            until: 0,
        });
        for (n, v) in old.values {
            if !entry.values.iter().any(|(en, ev)| en == &n && ev == &v) {
                entry.values.push((n, v));
            }
        }
        entry.until = entry.until.max(old.until);
    }

    /// Collects the main Claude JSONL transcript and any `subagents/*.jsonl` beside it.
    pub fn claude_files(main: &Path) -> Vec<PathBuf> {
        let mut out = vec![main.to_path_buf()];
        let sub_dir = main.with_extension("").join("subagents");
        if let Ok(entries) = fs::read_dir(&sub_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                    out.push(p);
                }
            }
        }
        out
    }

    /// Redacts the transcript files produced by `collect_files` after settling + stability check,
    /// matching TS `transcript-redactor.ts` (`SETTLE_MS=3000`, `STABLE_MS=1000`, `MAX_TRIES=8`).
    pub fn schedule_turn_ended<F>(&self, session_id: String, collect_files: F)
    where
        F: Fn() -> Vec<PathBuf> + Send + Sync + 'static,
    {
        if self.values_for(&session_id).is_empty() {
            return;
        }
        {
            let mut working = self.working.lock().unwrap();
            if working.contains(&session_id) {
                self.again.lock().unwrap().insert(session_id);
                return;
            }
            working.insert(session_id.clone());
        }
        let me = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(SETTLE_MS)).await;
                for attempt in 0..MAX_TRIES {
                    let values = me.values_for(&session_id);
                    if values.is_empty() {
                        break;
                    }
                    let files = collect_files();
                    if files.is_empty() {
                        break;
                    }
                    let mut all_done = true;
                    for file in files {
                        if !file.exists() {
                            continue;
                        }
                        let Ok(a) = fs::metadata(&file) else {
                            continue;
                        };
                        tokio::time::sleep(Duration::from_millis(STABLE_MS)).await;
                        let Ok(b) = fs::metadata(&file) else {
                            continue;
                        };
                        if a.len() != b.len() || a.modified().ok() != b.modified().ok() {
                            all_done = false;
                            continue;
                        }
                        let vals = values.clone();
                        let f = file.clone();
                        let res = tokio::task::spawn_blocking(move || redact_jsonl_file(&f, &vals))
                            .await
                            .ok();
                        if res == Some(RedactOutcome::Busy) {
                            all_done = false;
                        }
                    }
                    if all_done || attempt + 1 == MAX_TRIES {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(STABLE_MS)).await;
                }
                let run_again = me.again.lock().unwrap().remove(&session_id);
                if !run_again {
                    me.working.lock().unwrap().remove(&session_id);
                    break;
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_matching_jsonl_lines_and_preserves_unmatched_lines_verbatim() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("session.jsonl");
        let untouched = "{\"type\":\"meta\",\"id\":\"abc\",\"kept\":  true}";
        let leaked = "{\"type\":\"assistant\",\"text\":\"NI is QQ123456C\"}";
        fs::write(&p, format!("{untouched}\n{leaked}\n")).unwrap();

        let out = redact_jsonl_file(&p, &[("NI".into(), "QQ 12 34 56 C".into())]);
        assert_eq!(out, RedactOutcome::Changed);

        let after = fs::read_to_string(&p).unwrap();
        let lines: Vec<&str> = after.lines().collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0], untouched, "untouched lines are copied byte-for-byte");
        let parsed: Value = serde_json::from_str(lines[1]).unwrap();
        assert_eq!(parsed["text"], Value::String("NI is [vault:NI]".into()));
    }
}
