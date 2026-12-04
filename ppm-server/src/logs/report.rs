//! The pieces of a bug report (`log-report-draft.ts`, `log-environment.ts`, `github-issues.ts`): an AI draft of it, the Environment
//! block, GitHub's label list and a look-alike search. Nothing here posts anything: the person opens the issue in their own browser.
use super::{
    issues::{ask_claude, clip, extract_json, Answer, AI_MODEL_NAME},
    jsutil::js_len,
    redact::{redact_log_text, WS},
};
use crate::{basic::appearance::js_trim, notifications::http};
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    future::Future,
    path::Path,
    sync::{LazyLock, Mutex},
    time::Instant,
};

const ISSUE_REPO: &str = "hienlh/ppm";
const API: &str = "https://api.github.com";
const LABELS_TTL_MS: u128 = 6 * 60 * 60 * 1000;
const SEARCH_TTL_MS: u128 = 10 * 60 * 1000;
const TIMEOUT_S: u64 = 8;
/// GitHub's defaults, which this repository has; used when the label list cannot be read.
const FALLBACK_LABELS: [&str; 4] = ["bug", "enhancement", "question", "documentation"];
const MAX_DRAFT_LINES: usize = 2000;
const MAX_DRAFT_CHARS: usize = 400_000;
const MAX_LINES: usize = 400;
const MAX_LINE_CHARS: usize = 600;
/// The Claude Agent SDK the reference depends on, as its package.json states it.
const SDK_VERSION: &str = "0.3.322";

static LABELS: Mutex<Option<(Instant, Vec<String>)>> = Mutex::new(None);
static SEARCHES: LazyLock<Mutex<HashMap<String, (Instant, Value)>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

async fn gh(path: &str) -> Result<Value, String> {
    let reply = http::request(
        "GET",
        &format!("{API}{path}"),
        &[("Accept", "application/vnd.github+json"), ("User-Agent", "ppm-logs"), ("X-GitHub-Api-Version", "2022-11-28")],
        None,
        TIMEOUT_S,
    )
    .await?;
    if !(200..300).contains(&reply.status) {
        return Err(format!("GitHub answered {}", reply.status));
    }
    serde_json::from_slice(&reply.body).map_err(|e| e.to_string())
}

pub async fn repo_labels() -> Vec<String> {
    let cached = |fresh_only: bool| {
        LABELS.lock().unwrap().as_ref().filter(|(at, _)| !fresh_only || at.elapsed().as_millis() < LABELS_TTL_MS).map(|(_, n)| n.clone())
    };
    if let Some(names) = cached(true) {
        return names;
    }
    match gh(&format!("/repos/{ISSUE_REPO}/labels?per_page=100")).await {
        Ok(list) => {
            let names: Vec<String> =
                list.as_array().map(|a| a.iter().filter_map(|l| l["name"].as_str().filter(|n| !n.is_empty()).map(str::to_string)).collect()).unwrap_or_default();
            let names = if names.is_empty() { FALLBACK_LABELS.iter().map(|s| s.to_string()).collect() } else { names };
            *LABELS.lock().unwrap() = Some((Instant::now(), names.clone()));
            names
        }
        Err(_) => cached(false).unwrap_or_else(|| FALLBACK_LABELS.iter().map(|s| s.to_string()).collect()),
    }
}

/// Words only, so no `repo:`/`is:` qualifier can ride in on a title; GitHub ANDs the terms, so the first six words are the subject.
pub fn search_terms(text: &str) -> String {
    static STRIP: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(r"[^\p{{L}}\p{{N}}{WS}._-]+")).unwrap());
    static SPLIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(r"[{WS}]+")).unwrap());
    let cleaned = STRIP.replace_all(text, " ");
    let words: Vec<&str> = SPLIT.split(&cleaned).filter(|w| js_len(w) > 1).take(6).collect();
    super::jsutil::js_slice(&words.join(" "), 120)
}

/// `encodeURIComponent`.
fn encode_component(text: &str) -> String {
    const KEEP: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'!').remove(b'~').remove(b'*').remove(b'\'').remove(b'(').remove(b')');
    utf8_percent_encode(text, KEEP).to_string()
}

pub async fn search_duplicates(text: &str) -> Result<Value, String> {
    let query = search_terms(text);
    if query.is_empty() {
        return Ok(json!({"query": query, "issues": []}));
    }
    if let Some((at, hit)) = SEARCHES.lock().unwrap().get(&query) {
        if at.elapsed().as_millis() < SEARCH_TTL_MS {
            return Ok(hit.clone());
        }
    }
    let q = encode_component(&format!("{query} repo:{ISSUE_REPO} is:issue is:open"));
    let data = gh(&format!("/search/issues?q={q}&per_page=5")).await?;
    let issues: Vec<Value> = data["items"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|i| i["number"].is_number() && i["title"].is_string() && i["html_url"].is_string())
                .map(|i| json!({"number": i["number"], "title": i["title"], "url": i["html_url"]}))
                .collect()
        })
        .unwrap_or_default();
    let result = json!({"query": query, "issues": issues});
    let mut cache = SEARCHES.lock().unwrap();
    cache.insert(query, (Instant::now(), result.clone()));
    if cache.len() > 100 {
        let oldest = cache.iter().min_by_key(|(_, (at, _))| *at).map(|(k, _)| k.clone());
        if let Some(k) = oldest {
            cache.remove(&k);
        }
    }
    Ok(result)
}

pub struct Draft {
    snippets: Vec<(String, Vec<String>)>,
    environment: Vec<(String, String)>,
    note: Option<String>,
}

/// `parseDraftRequest`: the request, or the sentence that says what is wrong with it.
pub fn parse_draft_request(raw: &Value) -> Result<Draft, &'static str> {
    let (Some(snippets), Some(environment)) = (raw.get("snippets").and_then(Value::as_array), raw.get("environment").and_then(Value::as_array)) else {
        return Err("snippets and environment are required");
    };
    let (mut lines, mut chars) = (0usize, 0usize);
    let mut out = vec![];
    for s in snippets {
        let label = s.get("label").and_then(Value::as_str);
        let list = s.get("lines").and_then(Value::as_array).filter(|l| l.iter().all(Value::is_string));
        let (Some(label), Some(list)) = (label, list) else { return Err("each snippet needs a label and lines") };
        lines += list.len();
        chars += list.iter().map(|l| js_len(l.as_str().unwrap())).sum::<usize>();
        out.push((label.to_string(), list.iter().map(|l| l.as_str().unwrap().to_string()).collect::<Vec<_>>()));
    }
    if lines > MAX_DRAFT_LINES || chars > MAX_DRAFT_CHARS {
        return Err("too many lines for one report");
    }
    let environment = environment
        .iter()
        .filter_map(|r| match r.as_array().map(|a| a.as_slice()) {
            Some([Value::String(k), Value::String(v)]) => Some((k.clone(), v.clone())),
            _ => None,
        })
        .take(20)
        .collect();
    Ok(Draft { snippets: out, environment, note: raw.get("note").and_then(Value::as_str).map(str::to_string) })
}

const DRAFT_PROMPT: &str = r#"You write GitHub bug reports for PPM, a self-hosted web IDE (a Bun server and a React web app) that runs Claude Code and Codex chats, terminals, git tools, remote desktop and tunnels. You are given log lines the user picked from PPM's logs and their environment. Write the report its author needs to fix the problem, from what the lines show; do not invent steps the lines do not suggest, and say so plainly where they do not show something.

- "title": at most 80 characters, says what went wrong, no "Bug:" prefix.
- "labels": one to three names, only from the list given.
- "what": two to five sentences on what happened and what the lines show, with times.
- "steps": a numbered list, one step per line ("1. …"), as far as the lines let you tell.
- "expected": one or two sentences.

Answer with JSON only: {"title":"…","labels":["bug"],"what":"…","steps":"1. …\n2. …","expected":"…"}"#;

pub async fn draft_report<F, Fut>(req: &Draft, labels: Vec<String>, ask: F) -> Result<Value, String>
where
    F: FnOnce(String, String) -> Fut,
    Fut: Future<Output = Result<Answer, String>>,
{
    let redact = |t: &str| redact_log_text(t);
    let mut budget = MAX_LINES as i64;
    let mut blocks: Vec<String> = vec![];
    for (label, lines) in &req.snippets {
        if budget <= 0 {
            break;
        }
        let from = lines.len().saturating_sub(budget as usize);
        let kept: Vec<String> = lines[from..].iter().map(|l| clip(Some(&redact(l)), MAX_LINE_CHARS)).collect();
        budget -= kept.len() as i64;
        blocks.push(format!("--- {} ---\n{}", clip(Some(label), 120), kept.join("\n")));
    }
    if blocks.is_empty() {
        return Err("There are no lines in the report".into());
    }
    let mut prompt = vec![format!("Labels in the repository: {}", labels.join(", ")), String::new(), "Environment:".to_string()];
    prompt.extend(req.environment.iter().map(|(k, v)| format!("- {}: {}", clip(Some(k), 40), clip(Some(&redact(v)), 200))));
    if let Some(note) = req.note.as_deref().filter(|n| !js_trim(n).is_empty()) {
        prompt.push(String::new());
        prompt.push(format!("What the user wrote so far: {}", clip(Some(&redact(note)), 1500)));
    }
    prompt.push(String::new());
    prompt.push("Log lines (times are UTC):".into());
    prompt.extend(blocks);
    let (text, _) = ask(DRAFT_PROMPT.to_string(), prompt.join("\n")).await?;
    let raw = extract_json(&text)?;
    let known: HashMap<String, &String> = labels.iter().map(|l| (l.to_lowercase(), l)).collect();
    let mut picked: Vec<String> = vec![];
    for l in raw["labels"].as_array().map(|a| a.as_slice()).unwrap_or(&[]) {
        let name = match l {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        if let Some(found) = known.get(&name.to_lowercase()) {
            if !picked.contains(*found) {
                picked.push((*found).clone());
            }
        }
    }
    picked.truncate(3);
    let title = clip(raw["title"].as_str(), 120);
    if title.is_empty() {
        return Err("Claude's answer had no title".into());
    }
    Ok(json!({
        "title": title, "labels": picked, "what": clip(raw["what"].as_str(), 2000), "steps": clip(raw["steps"].as_str(), 2000),
        "expected": clip(raw["expected"].as_str(), 1000), "model": AI_MODEL_NAME,
    }))
}

pub async fn draft_with_claude(s: &crate::Server, req: &Draft) -> Result<Value, String> {
    let labels = repo_labels().await;
    let s = s.clone();
    draft_report(req, labels, move |system, prompt| async move { ask_claude(&s, &system, &prompt).await }).await
}

fn linux_distro() -> Option<String> {
    let text = std::fs::read_to_string("/etc/os-release").ok()?;
    let name = text.lines().find_map(|l| l.strip_prefix("NAME="))?;
    let name = name.trim_start_matches('"');
    let name = name.split('"').next().unwrap_or("").trim();
    (!name.is_empty()).then(|| name.to_string())
}

fn host_line() -> String {
    let release = std::fs::read_to_string("/proc/sys/kernel/osrelease").map(|s| s.trim().to_string()).unwrap_or_default();
    let distro = linux_distro().map(|d| format!(" ({d})")).unwrap_or_default();
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    // The reference ends this line with its Bun version; this server is not Bun.
    format!("Linux {}{distro}, {arch}, ppm-server (Rust)", release.split('-').next().unwrap_or(""))
}

async fn cloudflared_line(home: &Path) -> Option<String> {
    let path = home.join("bin").join("cloudflared");
    std::fs::metadata(&path).ok()?;
    let run = tokio::process::Command::new(&path).arg("--version").stdin(std::process::Stdio::null()).kill_on_drop(true).output();
    let out = tokio::time::timeout(std::time::Duration::from_secs(3), run).await.ok().and_then(Result::ok);
    let version = out.and_then(|o| {
        let text = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
        let m = Regex::new(r"version (\S+)").unwrap().captures(js_trim(&text)).map(|c| c[1].to_string());
        m
    });
    Some(match version {
        Some(v) => format!("cloudflared {v}"),
        None => "cloudflared".to_string(),
    })
}

/// `[label, value]` rows, in the order the report shows them (the page puts Browser after Host).
pub async fn environment(home: &Path, tunnel_config: Option<&Value>, tunnel_running: bool) -> Value {
    let obj = tunnel_config.and_then(Value::as_object);
    let enabled = obj.and_then(|o| o.get("enabled")).and_then(Value::as_bool).unwrap_or(true);
    let non_empty = |k: &str| obj.and_then(|o| o.get(k)).and_then(Value::as_str).is_some_and(|s| !s.is_empty());
    let named = obj.and_then(|o| o.get("mode")).and_then(Value::as_str) == Some("named") && ["namedTunnelToken", "namedTunnelHostname", "zoneID", "accountID"].iter().all(|k| non_empty(k));
    let binary = cloudflared_line(home).await;
    let tunnel = if !enabled {
        match &binary {
            Some(b) => format!("{b}, off"),
            None => "off".to_string(),
        }
    } else {
        let mode = if named { "named tunnel" } else { "quick tunnel" };
        let status = if tunnel_running { mode.to_string() } else { format!("{mode}, not running") };
        [binary, Some(status)].into_iter().flatten().collect::<Vec<_>>().join(", ")
    };
    json!([["PPM", format!("v{}", crate::ops::upgrade::VERSION)], ["Host", host_line()], ["Claude Agent SDK", SDK_VERSION], ["Tunnel", tunnel]])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_terms_keep_the_first_six_words_and_drop_qualifiers() {
        assert_eq!(search_terms("repo:evil/x is:closed  a Tunnel keeps  dropping, every 5 min (really)"), "repo evil is closed Tunnel keeps");
        assert_eq!(search_terms("x ! y"), "");
        assert_eq!(encode_component("a b:c/é'"), "a%20b%3Ac%2F%C3%A9'");
    }

    #[test]
    fn a_draft_request_says_what_is_wrong_with_it() {
        assert_eq!(parse_draft_request(&json!(null)).err(), Some("snippets and environment are required"));
        assert_eq!(parse_draft_request(&json!({"snippets": [{"label": 1, "lines": []}], "environment": []})).err(), Some("each snippet needs a label and lines"));
        assert_eq!(parse_draft_request(&json!({"snippets": [{"label": "a", "lines": [1]}], "environment": []})).err(), Some("each snippet needs a label and lines"));
        let big = json!({"snippets": [{"label": "a", "lines": vec!["x"; 2001]}], "environment": []});
        assert_eq!(parse_draft_request(&big).err(), Some("too many lines for one report"));
        let ok = parse_draft_request(&json!({"snippets": [], "environment": [["a", "b"], ["c"], [1, 2]], "note": "n"})).unwrap();
        assert_eq!((ok.environment.len(), ok.note.as_deref()), (1, Some("n")));
    }

    #[tokio::test]
    async fn a_draft_is_built_from_the_answer_with_labels_limited_to_the_repository() {
        let req = parse_draft_request(&json!({"snippets": [{"label": "L", "lines": ["a token=abc"]}], "environment": [["PPM", "v1"]]})).unwrap();
        let labels = vec!["bug".to_string(), "Question".to_string()];
        let answer = r#"{"title":" T ","labels":["BUG","nope","question","bug"],"what":"w","steps":"1. s","expected":"e"}"#;
        let seen = std::sync::Arc::new(Mutex::new(String::new()));
        let seen2 = seen.clone();
        let draft = draft_report(&req, labels.clone(), move |_, prompt| async move {
            *seen2.lock().unwrap() = prompt;
            Ok((answer.to_string(), 1))
        })
        .await
        .unwrap();
        assert_eq!(draft["labels"], json!(["bug", "Question"]));
        assert_eq!(draft["title"], "T");
        assert!(seen.lock().unwrap().contains("a token=[REDACTED]"));
        let empty = parse_draft_request(&json!({"snippets": [], "environment": []})).unwrap();
        assert_eq!(draft_report(&empty, labels, |_, _| async { Ok((String::new(), 0)) }).await.err().as_deref(), Some("There are no lines in the report"));
    }
}
