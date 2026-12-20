//! `usage_breakdown`: where Claude tokens went over the last hours, by project, chat, model or account.
//!
//! One answer for three doors: the `usage_breakdown` tool on the tab-tools server (`tab_tools/mod.rs`), the `ppm usage`
//! command and `GET /api/usage/breakdown`. Counts come from Claude's own transcripts (`scan.rs`), never from `turn_usage`;
//! the database only supplies each chat's project, title and managed account (`facts.rs`). Everything is read-only, the
//! scan runs on the blocking pool, and one scan is shared for five minutes.
mod facts;
mod group;
mod scan;
mod tokens;

use crate::{api, Server};
use axum::{extract::{Query, State}, routing::get, Json, Router};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    time::{Duration, Instant, SystemTime},
};
use tokio::sync::Mutex;

use group::By;

const DEFAULT_HOURS: u64 = 48;
const MAX_HOURS: u64 = 168;
const DEFAULT_TOP: u64 = 10;
const MAX_TOP: u64 = 50;
/// How long a scan is reused.
const CACHE_FOR: Duration = Duration::from_secs(300);
const MAX_CACHED: usize = 8;

type Cache = Mutex<HashMap<(PathBuf, u64), (Instant, Arc<scan::Scan>)>>;

fn cache() -> &'static Cache {
    static CACHE: OnceLock<Cache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn whole(v: &Value, name: &str, default: u64, max: u64) -> Result<u64, String> {
    match v {
        Value::Null => Ok(default),
        Value::Number(n) => n.as_u64().filter(|n| (1..=max).contains(n)).ok_or_else(|| format!("`{name}` must be a whole number from 1 to {max}.")),
        _ => Err(format!("`{name}` must be a whole number from 1 to {max}.")),
    }
}

/// `(hours, group_by, top)` from the tool's arguments.
fn parse(args: &Value) -> Result<(u64, By, usize), String> {
    let hours = whole(&args["hours"], "hours", DEFAULT_HOURS, MAX_HOURS)?;
    let top = whole(&args["top"], "top", DEFAULT_TOP, MAX_TOP)? as usize;
    let by = match &args["group_by"] {
        Value::Null => By::Project,
        Value::String(s) => By::parse(s).ok_or("`group_by` must be one of project, chat, model, account.")?,
        _ => return Err("`group_by` must be one of project, chat, model, account.".into()),
    };
    Ok((hours, by, top))
}

/// Claude Code's transcripts folder, `<config dir>/projects`.
fn transcripts_root() -> Option<PathBuf> {
    crate::platform::claude_config_dir().map(|d| d.join("projects"))
}

/// The scan for the last `hours` hours of `root`: the cached one when it is under five minutes old. The lock is held across the
/// scan, so callers that arrive together share one run instead of each reading the files.
async fn scanned(root: &Path, hours: u64) -> (Arc<scan::Scan>, Option<u64>) {
    let mut guard = cache().lock().await;
    let key = (root.to_owned(), hours);
    if let Some((at, found)) = guard.get(&key) {
        if at.elapsed() < CACHE_FOR {
            return (found.clone(), Some(at.elapsed().as_secs()));
        }
    }
    let now = chrono::Utc::now();
    let cutoff = now - chrono::Duration::hours(hours as i64);
    let cutoff_text = cutoff.format("%Y-%m-%dT%H:%M:%S").to_string();
    let cutoff_time = SystemTime::now() - Duration::from_secs(hours * 3600);
    let root = root.to_owned();
    let done = tokio::task::spawn_blocking(move || scan::scan(&root, &cutoff_text, cutoff_time)).await.unwrap_or_default();
    let done = Arc::new(done);
    guard.retain(|_, (at, _)| at.elapsed() < CACHE_FOR);
    if guard.len() >= MAX_CACHED {
        guard.clear();
    }
    guard.insert(key, (Instant::now(), done.clone()));
    (done, None)
}

/// Builds the answer from a scan and the facts PPM holds. Split out so a test can feed it a scan of its own.
fn assemble(rows: &[group::Row], by: By, top: usize, hours: u64, scan: &scan::Scan, cached_for: Option<u64>) -> Value {
    let mut v = group::breakdown(rows, by, top);
    let now = chrono::Utc::now();
    v["estimate"] = json!(true);
    v["note"] = json!(format!(
        "Estimate. Counted from this machine's Claude transcripts over the last {hours} hours; Codex and Antigravity chats are not included. \
         Weighted cost uses the relative weights below, not prices. The account is known only for chats PPM bound to a managed account \
         (otherwise \"{}\"). A chat that ran partly before the window counts only what fell inside it.",
        facts::NO_ACCOUNT
    ));
    v["window"] = json!({
        "hours": hours,
        "from": (now - chrono::Duration::hours(hours as i64)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        "to": now.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    });
    v["group_by"] = json!(by.name());
    v["top"] = json!(top);
    v["weights"] = tokens::describe();
    v["scan"] = json!({"files_read": scan.files_read, "files_skipped_old": scan.files_skipped_old, "ms": scan.elapsed_ms as u64, "cached": cached_for.is_some(), "cache_age_s": cached_for});
    v
}

/// Whose chats the caller may see by name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Scope {
    /// Every project's chats: the user at a terminal or in the API, and the PPM Assistant.
    All,
    /// One project's chats. Another project's chats are counted in one line for that project, with no title or session id.
    Project(String),
}

/// What the chat behind a tab-tools token may see: the PPM Assistant sees everything; any other chat sees its own project; a chat
/// PPM has no project for sees no chat by name at all.
pub(crate) async fn scope_for_session(s: &Server, session: &str) -> Scope {
    let id = session.to_owned();
    let project = api::db(s.clone(), move |db| Ok(facts::project_of_chat(db, &id))).await.ok().flatten();
    match project {
        Some(p) if p == crate::assistant::ASSISTANT_PROJECT => Scope::All,
        Some(p) => Scope::Project(p),
        None => Scope::Project(String::new()),
    }
}

/// The answer for `args` (`hours`, `group_by`, `top`) as `scope` may see it, or the reason it was refused.
pub(crate) async fn answer(s: &Server, args: &Value, scope: &Scope) -> Result<Value, String> {
    let root = transcripts_root().ok_or("Claude's transcripts folder could not be found on this machine.")?;
    answer_at(s, &root, args, scope).await
}

/// `answer` for the transcripts under `root`.
async fn answer_at(s: &Server, root: &Path, args: &Value, scope: &Scope) -> Result<Value, String> {
    let (hours, by, top) = parse(args)?;
    let (scan, cached_for) = scanned(root, hours).await;
    let ids: Vec<String> = scan.sessions.iter().map(|x| x.session_id.clone()).collect();
    let lookup = api::db(s.clone(), move |db| Ok(facts::lookup(db, &ids))).await.map_err(|_| "PPM's database could not be read just now.".to_owned())?;
    let mut rows = facts::rows(&scan, &lookup, &|t| crate::memory::redact_secrets(&s.vault.scrubber.scrub(t, None)));
    if let Scope::Project(mine) = scope {
        for r in rows.iter_mut().filter(|r| &r.project != mine) {
            r.hidden = true;
            r.title = None;
        }
    }
    Ok(assemble(&rows, by, top, hours, &scan, cached_for))
}

/// `GET /api/usage/breakdown?hours=&by=&top=`, which `ppm usage` calls.
async fn read(State(s): State<Server>, Query(q): Query<HashMap<String, String>>) -> api::Reply {
    let number = |key: &str| -> Result<Value, api::Failure> {
        match q.get(key).filter(|v| !v.is_empty()) {
            None => Ok(Value::Null),
            Some(v) => v.parse::<u64>().map(|n| json!(n)).map_err(|_| api::bad(format!("`{key}` must be a whole number."))),
        }
    };
    let args = json!({"hours": number("hours")?, "top": number("top")?, "group_by": q.get("by").map_or(Value::Null, |b| json!(b))});
    // The user's own API and CLI: every project.
    answer(&s, &args, &Scope::All).await.map(Json).map_err(api::bad)
}

pub fn routes() -> Router<Server> {
    Router::new().route("/api/usage/breakdown", get(read))
}

#[cfg(test)]
mod tests;
