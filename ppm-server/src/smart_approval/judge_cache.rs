//! The judge's verdicts, kept for a while per project, strictness and call, so work the agent
//! repeats is judged once. In memory only. "The same call" is the exact call: the whole command and
//! the folder it runs in, the edited files, a tool's every argument; a failed judgement is never kept.
//! Exact port of `src/services/smart-approval/judge-cache.ts` (TS `76b70b9d1`).

use super::{project_settings::ApprovalStrictness, smart_call::SmartCall};
use crate::{basic::appearance::js_trim, logs::jsutil::js_len};
use regex::Regex;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    sync::{LazyLock, Mutex},
};

pub(crate) const JUDGE_CACHE_TTL_MS: i64 = 30 * 60_000;
pub(crate) const JUDGE_CACHE_MAX: usize = 500;
/// Past this size a call is not kept: a heredoc or a large input is judged each time.
const MAX_KIND_LENGTH: usize = 16_000;

/// JavaScript's default sort order for strings: by UTF-16 code unit.
fn js_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

/// Object keys in a fixed order, so two equal inputs always read the same.
fn stable(value: &Value, depth: usize) -> Value {
    if depth > 8 {
        return value.clone();
    }
    match value {
        Value::Array(items) => Value::Array(items.iter().map(|v| stable(v, depth + 1)).collect()),
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_by(|a, b| js_cmp(a, b));
            let mut out = Map::with_capacity(map.len());
            for k in keys {
                out.insert(k.clone(), stable(&map[k], depth + 1));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

/// A key a JS object enumerates before the others: a canonical array index, `"0"` to 2^32 - 2.
fn index_key(k: &str) -> Option<u64> {
    let ok = !k.is_empty()
        && k.len() <= 10
        && k.bytes().all(|b| b.is_ascii_digit())
        && (k == "0" || !k.starts_with('0'));
    ok.then(|| k.parse::<u64>().ok()).flatten().filter(|n| *n < 4_294_967_295)
}

/// `JSON.stringify(value)` of a parsed JSON value: array-index keys first in ascending order, then
/// the rest as inserted (how a JS object enumerates), and numbers as `Number.prototype.toString`.
pub(crate) fn js_stringify(value: &Value) -> String {
    let mut out = String::new();
    write_js(value, &mut out);
    out
}

fn write_js(value: &Value, out: &mut String) {
    match value {
        Value::Number(n) => {
            out.push_str(&crate::design_crud::json::js_number(n.as_f64().unwrap_or(f64::NAN)));
        }
        Value::Array(items) => {
            out.push('[');
            for (i, v) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_js(v, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            // A stable sort keeps every other key where it was.
            keys.sort_by_key(|k| index_key(k).map_or((1, 0), |n| (0, n)));
            out.push('{');
            for (i, k) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(k.clone()).to_string());
                out.push(':');
                write_js(&map[k], out);
            }
            out.push('}');
        }
        other => out.push_str(&other.to_string()),
    }
}

fn is_absolute(p: &str) -> bool {
    if cfg!(windows) {
        p.starts_with(['/', '\\']) || super::shell_temp_paths::has_win_drive(p)
    } else {
        p.starts_with('/')
    }
}

/// Node's `path.resolve(root, p)` for a relative `p` under an absolute root.
fn resolve(root: &str, p: &str) -> String {
    if cfg!(windows) {
        return super::shell_temp_paths::lexical_resolve(&format!("{root}/{p}")).replace('/', "\\");
    }
    let mut parts: Vec<&str> = Vec::new();
    for seg in root.split('/').chain(p.split('/')) {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    format!("/{}", parts.join("/"))
}

/// The call as the cache compares it, or `None` when it is too large to keep.
pub(crate) fn call_kind(call: &SmartCall, project_root: Option<&str>) -> Option<String> {
    static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[ \t]+").unwrap());
    let kind = match call {
        SmartCall::Shell { tool, command, cwd } => {
            let command = SPACES.replace_all(js_trim(command), " ");
            json!(["shell", tool, command, cwd.as_deref().unwrap_or("")]).to_string()
        }
        SmartCall::Edit { tool, paths } => {
            if paths.is_empty() {
                return None;
            }
            let mut seen: Vec<String> = Vec::new();
            for p in paths {
                let path = match project_root.filter(|_| !is_absolute(p)) {
                    Some(root) => resolve(root, p),
                    None => p.clone(),
                };
                if !seen.contains(&path) {
                    seen.push(path);
                }
            }
            seen.sort_by(|a, b| js_cmp(a, b));
            json!(["edit", tool, seen]).to_string()
        }
        SmartCall::Tool { tool, input } => {
            js_stringify(&json!(["tool", tool, stable(&Value::Object(input.clone()), 0)]))
        }
    };
    (js_len(&kind) <= MAX_KIND_LENGTH).then_some(kind)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CachedVerdict {
    pub allow: bool,
    pub hard_limit: Option<String>,
    pub reason: String,
}

pub(crate) struct JudgeCache {
    ttl_ms: i64,
    max: usize,
    inner: Mutex<(HashMap<String, (CachedVerdict, i64)>, VecDeque<String>)>,
}

impl JudgeCache {
    pub(crate) fn new(ttl_ms: i64, max: usize) -> Self {
        Self { ttl_ms, max, inner: Mutex::new((HashMap::new(), VecDeque::new())) }
    }

    fn key_of(project_path: &str, strictness: ApprovalStrictness, kind: &str) -> String {
        let text = json!([project_path, strictness.as_str(), kind]).to_string();
        format!("{:x}", Sha256::digest(text.as_bytes()))
    }

    pub(crate) fn get(
        &self,
        project_path: &str,
        strictness: ApprovalStrictness,
        kind: Option<&str>,
        now_ms: i64,
    ) -> Option<CachedVerdict> {
        let key = Self::key_of(project_path, strictness, kind?);
        let mut guard = self.inner.lock().unwrap();
        let (entries, order) = &mut *guard;
        let (verdict, at) = entries.get(&key)?.clone();
        if now_ms - at > self.ttl_ms {
            entries.remove(&key);
            order.retain(|k| k != &key);
            return None;
        }
        Some(verdict)
    }

    pub(crate) fn set(
        &self,
        project_path: &str,
        strictness: ApprovalStrictness,
        kind: Option<&str>,
        verdict: CachedVerdict,
        now_ms: i64,
    ) {
        let Some(kind) = kind else { return };
        let key = Self::key_of(project_path, strictness, kind);
        let mut guard = self.inner.lock().unwrap();
        let (entries, order) = &mut *guard;
        if entries.remove(&key).is_some() {
            order.retain(|k| k != &key);
        }
        entries.insert(key.clone(), (verdict, now_ms));
        order.push_back(key);
        while entries.len() > self.max {
            let Some(oldest) = order.pop_front() else { break };
            entries.remove(&oldest);
        }
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.inner.lock().unwrap().0.len()
    }
}

#[allow(dead_code)] // Called by the chat socket from P1 family 3.
pub(crate) static JUDGE_CACHE: LazyLock<JudgeCache> =
    LazyLock::new(|| JudgeCache::new(JUDGE_CACHE_TTL_MS, JUDGE_CACHE_MAX));
