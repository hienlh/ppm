//! Reads Claude's transcripts (`<projects root>/<slug>/<session>.jsonl`, plus `<session>/subagents/*.jsonl`) and
//! adds up the `usage` of every assistant message sent inside a time window, per session and model.
//!
//! The files are streamed line by line (a long chat's transcript is over a gigabyte), a file whose mtime is older
//! than the window is never opened, and only a line that carries a `usage` is parsed. A message appears once per
//! content block in the transcript, so each message id is counted once, keeping its largest output count.
use super::tokens::Tokens;
use serde_json::Value;
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    time::{Instant, SystemTime},
};

/// How deep under a session's own folder a subagent transcript may sit.
const MAX_SUBDIR_DEPTH: usize = 4;
/// A line longer than this is a pasted blob; it cannot hold a usage object worth parsing.
const MAX_LINE_BYTES: usize = 64 * 1024 * 1024;

/// What one session used inside the window.
#[derive(Clone, Debug, Default)]
pub(crate) struct SessionUsage {
    pub session_id: String,
    /// The transcript folder's name, which encodes the project path.
    pub slug: String,
    /// The working folder the transcript recorded.
    pub cwd: Option<String>,
    /// The title the transcript itself carries, when PPM has none.
    pub title: Option<String>,
    pub per_model: HashMap<String, Tokens>,
    /// Distinct assistant messages counted.
    pub messages: u64,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Scan {
    pub sessions: Vec<SessionUsage>,
    pub files_read: usize,
    pub files_skipped_old: usize,
    pub elapsed_ms: u128,
}

#[derive(Default)]
struct Acc {
    cwd: Option<String>,
    title: Option<String>,
    /// message id -> (model, tokens)
    messages: HashMap<String, (String, Tokens)>,
}

/// The first 19 characters of the line's `"timestamp":"` value (`2026-12-18T00:19:03`), which compare as text.
fn line_time(line: &str) -> Option<&str> {
    const KEY: &str = "\"timestamp\":\"";
    let at = line.find(KEY)? + KEY.len();
    line.get(at..at + 19)
}

fn number(v: &Value) -> u64 {
    v.as_u64().unwrap_or(0)
}

fn read_file(path: &Path, cutoff: &str, main_file: bool, acc: &mut Acc) {
    let Ok(file) = File::open(path) else { return };
    let mut reader = BufReader::with_capacity(1 << 20, file);
    let mut buf: Vec<u8> = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        if buf.len() > MAX_LINE_BYTES {
            continue;
        }
        let Ok(line) = std::str::from_utf8(&buf) else { continue };
        if main_file && line.contains("\"type\":\"ai-title\"") {
            if let Ok(o) = serde_json::from_str::<Value>(line) {
                if let Some(t) = o["aiTitle"].as_str().filter(|t| !t.is_empty()) {
                    acc.title = Some(t.to_owned());
                }
            }
            continue;
        }
        if !line.contains("\"usage\"") || !line.contains("\"type\":\"assistant\"") {
            continue;
        }
        if line_time(line).is_none_or(|t| t < cutoff) {
            continue;
        }
        let Ok(o) = serde_json::from_str::<Value>(line) else { continue };
        if o["type"] != "assistant" {
            continue;
        }
        let m = &o["message"];
        let model = m["model"].as_str().unwrap_or("");
        if model.is_empty() || model.starts_with("<synthetic") {
            continue;
        }
        let Some(key) = m["id"].as_str().or_else(|| o["uuid"].as_str()) else { continue };
        let u = &m["usage"];
        let t = Tokens {
            input: number(&u["input_tokens"]),
            output: number(&u["output_tokens"]),
            cache_read: number(&u["cache_read_input_tokens"]),
            cache_write: number(&u["cache_creation_input_tokens"]),
        };
        if acc.cwd.is_none() {
            acc.cwd = o["cwd"].as_str().filter(|c| !c.is_empty()).map(str::to_owned);
        }
        match acc.messages.get_mut(key) {
            Some(prev) if prev.1.output >= t.output => {}
            Some(prev) => *prev = (model.to_owned(), t),
            None => {
                acc.messages.insert(key.to_owned(), (model.to_owned(), t));
            }
        }
    }
}

/// Every `.jsonl` below a session's own folder (its subagents' transcripts). Links are not followed.
fn jsonl_below(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > MAX_SUBDIR_DEPTH {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let Ok(kind) = e.file_type() else { continue };
        let path = e.path();
        if kind.is_dir() {
            jsonl_below(&path, depth + 1, out);
        } else if kind.is_file() && path.extension().is_some_and(|x| x == "jsonl") {
            out.push(path);
        }
    }
}

/// `(slug, session id, main file?, path)` of every transcript under `root`.
fn transcript_files(root: &Path) -> Vec<(String, String, bool, PathBuf)> {
    let mut found = Vec::new();
    let Ok(slugs) = fs::read_dir(root) else { return found };
    for slug in slugs.flatten() {
        if !slug.file_type().is_ok_and(|k| k.is_dir()) {
            continue;
        }
        let slug_name = slug.file_name().to_string_lossy().into_owned();
        let Ok(entries) = fs::read_dir(slug.path()) else { continue };
        for e in entries.flatten() {
            let Ok(kind) = e.file_type() else { continue };
            let path = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if kind.is_file() {
                if let Some(id) = name.strip_suffix(".jsonl") {
                    found.push((slug_name.clone(), id.to_owned(), true, path));
                }
            } else if kind.is_dir() {
                let mut below = Vec::new();
                jsonl_below(&path, 0, &mut below);
                found.extend(below.into_iter().map(|p| (slug_name.clone(), name.clone(), false, p)));
            }
        }
    }
    found
}

/// The usage inside `[cutoff, now]`, where `cutoff` is `YYYY-MM-DDTHH:MM:SS` in UTC and `cutoff_time` the same moment.
pub(crate) fn scan(root: &Path, cutoff: &str, cutoff_time: SystemTime) -> Scan {
    let started = Instant::now();
    let mut result = Scan::default();
    let mut by_session: HashMap<(String, String), Acc> = HashMap::new();
    for (slug, id, main_file, path) in transcript_files(root) {
        let recent = fs::metadata(&path).and_then(|m| m.modified()).is_ok_and(|t| t >= cutoff_time);
        if !recent {
            result.files_skipped_old += 1;
            continue;
        }
        result.files_read += 1;
        read_file(&path, cutoff, main_file, by_session.entry((slug, id)).or_default());
    }
    for ((slug, session_id), acc) in by_session {
        if acc.messages.is_empty() {
            continue;
        }
        let mut s = SessionUsage { session_id, slug, cwd: acc.cwd, title: acc.title, messages: acc.messages.len() as u64, ..Default::default() };
        for (model, t) in acc.messages.into_values() {
            s.per_model.entry(model).or_default().add(&t);
        }
        result.sessions.push(s);
    }
    result.elapsed_ms = started.elapsed().as_millis();
    result
}
