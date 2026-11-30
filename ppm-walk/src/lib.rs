use flate2::{write::GzEncoder, Compression};
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use regex::Regex;
use std::fs;

use std::io::Write;
use std::path::Path;

pub const MAX_INDEX_ENTRIES: usize = 300_000;
const REMOTE_FILE_SEARCH_FROM_ENTRIES: usize = 50_000;
const INDEX_SAMPLE_ENTRIES: usize = 20_000;

pub struct Entry {
    pub path: String,
    pub name: String,
    pub dir: bool,
    pub ignored: bool,
}

/// `globPatternToRegex` from `src/services/file-glob.ts`, character for character.
pub fn glob_to_regex(pattern: &str) -> Regex {
    let mut p = pattern.replace('\\', "/");
    if let Some(rest) = p.strip_prefix("./") {
        p = rest.to_string();
    }
    let starstar = p.starts_with("**/");
    if starstar {
        p = p[3..].to_string();
    }
    let mut escaped = String::new();
    let chars: Vec<char> = p.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '.' | '+' | '^' | '$' | '{' | '}' | '(' | ')' | '|' | '[' | ']' => {
                escaped.push('\\');
                escaped.push(c);
            }
            '*' if i + 1 < chars.len() && chars[i + 1] == '*' => {
                escaped.push_str(".*");
                i += 1;
            }
            '*' => escaped.push_str("[^/]*"),
            '?' => escaped.push_str("[^/]"),
            _ => escaped.push(c),
        }
        i += 1;
    }
    let re = if !starstar && p.contains('/') {
        format!("^{escaped}(/|$)")
    } else {
        format!("(^|/){escaped}(/|$)")
    };
    Regex::new(&re).expect("glob regex")
}

pub fn walk(
    root: &Path,
    exclude: &[Regex],
    gi: Option<&Gitignore>,
    cap: usize,
) -> (Vec<Entry>, bool) {
    walk_with(root, exclude, gi, cap, |p| fs::read_dir(p), |_| true)
}

/// A server can open each directory relative to its project descriptor.
pub fn walk_with(
    root: &Path,
    exclude: &[Regex],
    gi: Option<&Gitignore>,
    cap: usize,
    read_dir: impl Fn(&Path) -> std::io::Result<fs::ReadDir>,
    visible: impl Fn(&Path) -> bool,
) -> (Vec<Entry>, bool) {
    let mut results: Vec<(Entry, Vec<u32>)> = Vec::new();
    let mut queue: Vec<(std::path::PathBuf, String, Vec<u32>)> =
        vec![(root.to_path_buf(), String::new(), vec![])];
    let mut truncated = false;
    let mut head = 0;
    'walk: while head < queue.len() {
        let (dir_path, rel_dir, order) = std::mem::take(&mut queue[head]);
        head += 1;
        let Ok(rd) = read_dir(&dir_path) else {
            continue;
        };
        let mut index: u32 = 0;
        for de in rd {
            let Ok(de) = de else { continue };
            if results.len() >= cap {
                truncated = true;
                break 'walk;
            }
            let name = de.file_name().to_string_lossy().into_owned();
            let child = dir_path.join(de.file_name());
            if !visible(&child) {
                continue;
            }
            let normalized_name = name.replace('\\', "/");
            let rel = if rel_dir.is_empty() {
                normalized_name.clone()
            } else {
                format!("{rel_dir}/{normalized_name}")
            };
            let my_index = index;
            index += 1;
            if exclude
                .iter()
                .any(|re| re.is_match(&rel) || re.is_match(&normalized_name))
            {
                continue;
            }
            let is_dir = de.file_type().map(|t| t.is_dir()).unwrap_or(false);
            let mut child_order = order.clone();
            child_order.push(my_index);
            if is_dir {
                queue.push((child, rel.clone(), child_order.clone()));
                results.push((
                    Entry {
                        path: rel,
                        name,
                        dir: true,
                        ignored: false,
                    },
                    child_order,
                ));
            } else {
                let ignored = gi
                    .map(|g| g.matched_path_or_any_parents(&rel, false).is_ignore())
                    .unwrap_or(false);
                results.push((
                    Entry {
                        path: rel,
                        name,
                        dir: false,
                        ignored,
                    },
                    child_order,
                ));
            }
        }
    }
    results.sort_by(|a, b| a.1.cmp(&b.1));
    (results.into_iter().map(|r| r.0).collect(), truncated)
}

fn serialize(entries: &[Entry]) -> Vec<u8> {
    let mut out = Vec::with_capacity(entries.len() * 64);
    out.extend_from_slice(b"{\"ok\":true,\"data\":[");
    for (i, e) in entries.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        out.extend_from_slice(b"{\"path\":");
        serde_json::to_writer(&mut out, &e.path).unwrap();
        out.extend_from_slice(b",\"name\":");
        serde_json::to_writer(&mut out, &e.name).unwrap();
        out.extend_from_slice(if e.dir {
            b",\"type\":\"directory\"}" as &[u8]
        } else if e.ignored {
            b",\"type\":\"file\",\"isIgnored\":true}"
        } else {
            b",\"type\":\"file\"}"
        });
    }
    out.extend_from_slice(b"]}");
    out
}

pub fn compact(entries: &[Entry]) -> Vec<u8> {
    let mut out = Vec::with_capacity(entries.len() * 48);
    for (i, e) in entries.iter().enumerate() {
        if i > 0 {
            out.push(0);
        }
        out.push(if e.dir {
            b'd'
        } else if e.ignored {
            b'i'
        } else {
            b'f'
        });
        out.extend_from_slice(e.path.as_bytes());
    }
    out
}

pub struct Build {
    pub json: Vec<u8>,
    pub gzip: Vec<u8>,
    pub compact: Vec<u8>,
    pub count: usize,
    pub large: bool,
    pub truncated: bool,
}
pub fn build(root: &Path, req: &serde_json::Value) -> Build {
    let exclude: Vec<Regex> = req["filter"]["exclude"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| glob_to_regex(p.as_str().unwrap()))
        .collect();
    let gi = if req["filter"]["useIgnoreFiles"].as_bool().unwrap_or(false) {
        let mut b = GitignoreBuilder::new(root);
        b.case_insensitive(true).unwrap();
        let gp = root.join(".gitignore");
        if gp.exists() {
            b.add(gp);
        }
        b.build().ok()
    } else {
        None
    };
    let (entries, truncated) = walk(root, &exclude, gi.as_ref(), MAX_INDEX_ENTRIES);
    pack(&entries, truncated)
}

pub fn pack(entries: &[Entry], truncated: bool) -> Build {
    let large = entries.len() >= REMOTE_FILE_SEARCH_FROM_ENTRIES;
    let (json, compact_bytes) = if large {
        let c = compact(&entries);
        (serialize(&entries[..INDEX_SAMPLE_ENTRIES]), c)
    } else {
        let j = serialize(&entries);
        (j, Vec::new())
    };
    let gzip = if large {
        Vec::new()
    } else {
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&json).unwrap();
        enc.finish().unwrap()
    };
    Build {
        json,
        gzip,
        compact: compact_bytes,
        count: entries.len(),
        large,
        truncated,
    }
}
