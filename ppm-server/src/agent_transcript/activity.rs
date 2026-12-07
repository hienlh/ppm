//! "Who is running right now" for one session (`agent-transcript-activity.ts`): decided from transcript
//! write times on disk, never from chat state in memory.
use super::{
    now_ms,
    ownership::{is_codex_rollout, Owned},
    sources::cached_index,
    tail::{mtime_ms, read_range},
    Provider,
};
use crate::basic::appearance::js_trim;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

const ACTIVITY_WINDOW_MS: f64 = 90_000.0;
const TAIL_BYTES: u64 = 256 * 1024;
const HEAD_BYTES: u64 = 64 * 1024;

fn records(chunk: &[u8], drop_first_partial: bool) -> Vec<Value> {
    let text = String::from_utf8_lossy(chunk);
    text.split('\n')
        .skip(usize::from(drop_first_partial))
        .filter_map(|line| {
            let t = js_trim(line);
            if t.is_empty() {
                None
            } else {
                serde_json::from_str(t).ok()
            }
        })
        .collect()
}

/// `s.split("\n")[0].slice(0, max)` — `slice` counts UTF-16 units.
fn first_line(s: &str, max: usize) -> String {
    let line = s.split('\n').next().unwrap_or("");
    let mut out = String::new();
    let mut units = 0;
    for c in line.chars() {
        units += c.len_utf16();
        if units > max {
            break;
        }
        out.push(c);
    }
    out
}

/// TS `summarizeTranscriptTail`, reduced to the label the running bar shows: the latest prose, else the
/// latest tool's name. Reads the first 64 KB, or the last 256 KB of a bigger file.
pub(super) fn last_step(path: &Path) -> Option<String> {
    let size = std::fs::metadata(path).ok()?.len();
    let recs = if size <= HEAD_BYTES {
        records(&read_range(path, 0, size).unwrap_or_default(), false)
    } else {
        let start = size.saturating_sub(TAIL_BYTES);
        records(&read_range(path, start, size - start).unwrap_or_default(), start > 0)
    };
    let mut tool: Option<String> = None;
    let mut narrative: Option<String> = None;
    for rec in &recs {
        let Some(content) = rec["message"]["content"].as_array() else { continue };
        for block in content {
            if block["type"] == "tool_use" {
                if let Some(name) = block["name"].as_str() {
                    tool = Some(name.to_owned());
                }
            } else if block["type"] == "text" {
                if let Some(text) = block["text"].as_str() {
                    let t = js_trim(text);
                    if !t.is_empty() {
                        narrative = Some(first_line(t, 200));
                    }
                }
            }
        }
    }
    narrative.or(tool)
}

fn entry(card_id: Option<&str>, member: Option<&str>, last_write_at: f64, step: Option<String>) -> Value {
    let mut v = serde_json::Map::new();
    if let Some(c) = card_id {
        v.insert("cardId".into(), json!(c));
    }
    if let Some(m) = member {
        v.insert("memberName".into(), json!(m));
    }
    v.insert("lastWriteAt".into(), json!(last_write_at));
    if let Some(s) = step {
        v.insert("lastStep".into(), json!(s));
    }
    Value::Object(v)
}

fn claude(owned: &Owned, now: f64) -> Vec<Value> {
    let Some(dir) = owned.claude_session_dir.as_ref() else { return Vec::new() };
    let index = cached_index(&dir.join("subagents"));
    let mut out = Vec::new();
    let mut in_card = HashSet::new();
    for (card_id, entries) in &index.groups {
        let mut newest = &entries[0];
        for e in entries {
            in_card.insert(e.0.transcript_path.clone());
            if e.1 > newest.1 {
                newest = e;
            }
        }
        if now - newest.1 > ACTIVITY_WINDOW_MS {
            continue;
        }
        // entries[0] is the agent the card spawned; a name makes it a teammate as well.
        let member = entries[0].0.name.as_deref().filter(|n| !n.is_empty());
        out.push(entry(Some(card_id), member, newest.1, last_step(&newest.0.transcript_path)));
    }
    // A named agent the session spawned was listed with its card; only a teammate with none is left.
    for (name, (e, m)) in &index.by_member {
        if in_card.contains(&e.transcript_path) || e.size_bytes == 0 || now - m > ACTIVITY_WINDOW_MS {
            continue;
        }
        out.push(entry(None, Some(name), *m, last_step(&e.transcript_path)));
    }
    out
}

const MAX_DESCENDANT_DEPTH: usize = 8;
const MAX_DESCENDANTS: usize = 64;
const LOOKUP_TTL_MS: f64 = 2000.0;
const MAX_LOOKUPS: usize = 1000;

/// `cachedFindRolloutByThreadId`: one sessions folder's answer for a thread, kept 2 s (the folder walk is not cheap).
fn cached_find(dir: &Path, thread: &str, project: &str) -> Option<PathBuf> {
    static CACHE: OnceLock<Mutex<HashMap<(PathBuf, String), (f64, Option<PathBuf>)>>> = OnceLock::new();
    let now = now_ms();
    let key = (dir.to_owned(), thread.to_owned());
    {
        let mut cache = CACHE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
        if let Some((expires, hit)) = cache.get(&key) {
            if *expires > now {
                return hit.clone();
            }
        }
        if cache.len() >= MAX_LOOKUPS {
            cache.retain(|_, (expires, _)| *expires > now);
        }
        if cache.len() >= MAX_LOOKUPS {
            cache.clear();
        }
    }
    let found = crate::chat::codex_history::find_rollout(dir, thread, project);
    CACHE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner()).insert(key, (now + LOOKUP_TTL_MS, found.clone()));
    found
}

/// `readTailText`: the last 256 KB, from the first whole line when the read began mid-file.
fn tail_text(path: &Path) -> Option<String> {
    let size = std::fs::metadata(path).ok()?.len();
    let start = size.saturating_sub(TAIL_BYTES);
    let text = String::from_utf8_lossy(&read_range(path, start, size - start).ok()?).into_owned();
    if start == 0 {
        return Some(text);
    }
    Some(match text.find('\n') {
        Some(i) => text[i + 1..].to_owned(),
        None => text,
    })
}

struct Descendant {
    thread: String,
    path: PathBuf,
    last_write_at: f64,
    last_step: Option<String>,
}

/// `directDescendants`: the threads a rollout's tail says it spawned, each found in the rollout's own folder or the session's.
fn direct(owned: &Owned, rollout: &Path, dirs: &[PathBuf]) -> Vec<Descendant> {
    let Some(text) = tail_text(rollout) else { return Vec::new() };
    let mut search = vec![rollout.parent().map(Path::to_path_buf).unwrap_or_default()];
    search.extend(dirs.iter().cloned());
    let mut out = Vec::new();
    for (thread, _done) in crate::chat::codex_history::tail_subagents(&text) {
        let Some(file) = search
            .iter()
            .filter_map(|d| cached_find(d, &thread, &owned.project_path))
            .find(|f| is_codex_rollout(f, &owned.home))
        else {
            continue;
        };
        let last_step = tail_text(&file).and_then(|t| crate::chat::codex_history::tail_last_step(&t));
        out.push(Descendant { thread, last_write_at: mtime_ms(&file).unwrap_or(0.0), path: file, last_step });
    }
    out
}

/// TS `codexActivity` over `scanCodexDescendants`: every spawned thread, breadth first, 8 levels and 64 threads at most; one counts
/// as running on staleness alone (a child that crashed never writes a completed record).
fn codex(owned: &Owned, now: f64) -> Vec<Value> {
    let Some(c) = owned.codex.as_ref() else { return Vec::new() };
    let mut seen: Vec<Descendant> = Vec::new();
    let mut frontier = vec![c.path.clone()];
    let mut depth = 0;
    while depth < MAX_DESCENDANT_DEPTH && !frontier.is_empty() && seen.len() < MAX_DESCENDANTS {
        let mut next = Vec::new();
        for path in &frontier {
            for d in direct(owned, path, &c.dirs) {
                if seen.iter().any(|s| s.thread == d.thread) || seen.len() >= MAX_DESCENDANTS {
                    continue;
                }
                next.push(d.path.clone());
                seen.push(d);
            }
        }
        frontier = next;
        depth += 1;
    }
    seen.into_iter()
        .filter(|d| now - d.last_write_at <= ACTIVITY_WINDOW_MS)
        .map(|d| entry(Some(&format!("subagent-{}", d.thread)), None, d.last_write_at, d.last_step))
        .collect()
}

/// TS `computeRunningAgents`.
pub(super) fn running(owned: &Owned, now: f64) -> Vec<Value> {
    match owned.provider {
        Provider::Claude => claude(owned, now),
        Provider::Codex => codex(owned, now),
        Provider::Antigravity => Vec::new(),
    }
}
