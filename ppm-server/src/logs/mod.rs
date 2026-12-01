//! The Logs window's server side (`routes/logs.ts` + `services/logs/`): the log records with their filters, and the old bug report's
//! tail at `/api/logs/recent`. Every route is behind the login. Reads are GETs on purpose (the access log keeps those at DEBUG).
pub mod browser;
pub mod fingerprint;
pub mod index;
pub mod issues;
pub mod jsutil;
pub mod live;
pub mod redact;
pub mod report;
pub mod store;

use crate::{
    api::{bad, db, ok, Failure, Reply},
    basic::{appearance::js_trim, system_procs::redact_secrets},
    session_trace::js_number,
    Server,
};
use axum::{
    body::Bytes,
    extract::{OriginalUri, Path as UrlPath, RawQuery, State},
    http::{HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Router,
};
use regex::Regex;
use serde_json::{json, Value};
use std::{collections::HashMap, io::{Read, Seek, SeekFrom}, sync::LazyLock};
use store::LogQuery;

async fn unmatched(
    method: Method,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Response {
    if method == Method::GET {
        return crate::app_shell(uri, headers).await;
    }
    (StatusCode::NOT_FOUND, "404 Not Found").into_response()
}

pub fn routes() -> Router<Server> {
    let logs = Router::new()
        .route("/", get(query))
        .route("/around", get(around))
        .route("/recent", get(recent))
        .route("/issues", get(issues_list))
        .route("/issues/summary", get(issues_summary))
        .route("/issues/analyze", post(issues_analyze))
        .route("/issues/auto", post(issues_auto))
        .route("/issues/undismiss-all", post(issues_undismiss_all))
        .route("/issues/{id}/dismiss", post(issue_dismiss))
        .route("/issues/{id}/undismiss", post(issue_undismiss))
        .route("/report/draft", post(report_draft))
        .route("/environment", get(environment))
        .route("/github/labels", get(github_labels))
        .route("/github/duplicates", get(github_duplicates))
        .fallback(unmatched)
        .method_not_allowed_fallback(unmatched);
    Router::new().nest("/api/logs", logs)
}

fn blocking_failure(e: tokio::task::JoinError) -> Failure {
    Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

/// `await c.req.json().catch(() => fallback)`.
fn json_or(body: &Bytes, fallback: Value) -> Value {
    serde_json::from_slice(body).unwrap_or(fallback)
}

async fn issues_list(State(s): State<Server>) -> Reply {
    issues::init(&s);
    tokio::task::spawn_blocking(move || ok(issues::get_issues(&s))).await.map_err(blocking_failure)
}

async fn issues_summary(State(s): State<Server>) -> Reply {
    issues::init(&s);
    tokio::task::spawn_blocking(move || ok(issues::get_summary(&s))).await.map_err(blocking_failure)
}

/// Starts a run and answers at once; the window hears the result as `logs:issues-changed`.
async fn issues_analyze(State(s): State<Server>, body: Bytes) -> Reply {
    issues::init(&s);
    let full = json_or(&body, json!({}))["full"] == true;
    tokio::task::spawn_blocking(move || issues::start_analyze(s, full)).await.map_err(blocking_failure)?;
    Ok(ok(json!({"started": true})))
}

async fn issues_auto(State(s): State<Server>, body: Bytes) -> Reply {
    issues::init(&s);
    let Some(on) = json_or(&body, json!({}))["on"].as_bool() else { return Err(bad("on must be true or false")) };
    let home = s.home.clone();
    tokio::task::spawn_blocking(move || issues::set_auto(&home, on)).await.map_err(blocking_failure)?;
    Ok(ok(json!({"auto": on})))
}

async fn issues_undismiss_all(State(s): State<Server>) -> Reply {
    issues::init(&s);
    let home = s.home.clone();
    tokio::task::spawn_blocking(move || issues::undismiss_all(&home)).await.map_err(blocking_failure)?;
    Ok(ok(json!({})))
}

async fn dismiss(s: Server, id: String, dismissed: bool) -> Reply {
    issues::init(&s);
    let home = s.home.clone();
    let found = tokio::task::spawn_blocking(move || issues::set_dismissed(&home, &id, dismissed)).await.map_err(blocking_failure)?;
    if found {
        Ok(ok(json!({})))
    } else {
        Err(Failure(StatusCode::NOT_FOUND, "No such issue".into()))
    }
}

async fn issue_dismiss(State(s): State<Server>, UrlPath(id): UrlPath<String>) -> Reply {
    dismiss(s, id, true).await
}

async fn issue_undismiss(State(s): State<Server>, UrlPath(id): UrlPath<String>) -> Reply {
    dismiss(s, id, false).await
}

async fn report_draft(State(s): State<Server>, body: Bytes) -> Reply {
    let req = match report::parse_draft_request(&json_or(&body, Value::Null)) {
        Ok(req) => req,
        Err(message) => return Err(bad(message)),
    };
    match report::draft_with_claude(&s, &req).await {
        Ok(draft) => Ok(ok(draft)),
        Err(message) => Err(Failure(StatusCode::BAD_GATEWAY, message)),
    }
}

async fn environment(State(s): State<Server>) -> Reply {
    let home = s.home.clone();
    let tunnel = db(s, |c| Ok(crate::basic::settings_store::get(c, "tunnel")?)).await?;
    Ok(ok(report::environment(&home, tunnel.as_ref()).await))
}

async fn github_labels() -> Reply {
    Ok(ok(json!(report::repo_labels().await)))
}

async fn github_duplicates(RawQuery(raw): RawQuery) -> Reply {
    let q = first_params(raw).remove("q").unwrap_or_default();
    match report::search_duplicates(&q).await {
        Ok(found) => Ok(ok(found)),
        Err(message) => Err(Failure(StatusCode::BAD_GATEWAY, message)),
    }
}

/// The first value of each parameter, decoded the way a URL query is (`+` is a space).
pub(crate) fn first_params(raw: Option<String>) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for (k, v) in url::form_urlencoded::parse(raw.unwrap_or_default().as_bytes()) {
        out.entry(k.into_owned()).or_insert(v.into_owned());
    }
    out
}

/// `Number(value) || fallback`.
fn number_or(value: Option<&String>, fallback: f64) -> f64 {
    let n = value.map(|v| js_number(v)).unwrap_or(f64::NAN);
    if n.is_nan() || n == 0.0 {
        fallback
    } else {
        n
    }
}

fn source_param(v: Option<&String>) -> Option<u8> {
    v.and_then(|v| index::SOURCES.iter().position(|s| s == v)).map(|i| i as u8)
}

/// `?src=ai&lv=error,warn&off=ai:sdk&q=…&re=1&cs=1&chat=<id>&range=1h&from=<ms>&before=<id>&reach=<id>&limit=500`
pub(crate) fn parse_log_query(q: &HashMap<String, String>) -> LogQuery {
    let levels = match q.get("lv") {
        None => [false, true, true, true],
        Some(lv) => {
            let set: Vec<&str> = lv.split(',').filter(|s| !s.is_empty()).collect();
            ["debug", "info", "warn", "error"].map(|name| set.contains(&name))
        }
    };
    let range = q.get("range").filter(|r| ["15m", "1h", "restart", "today", "all"].contains(&r.as_str())).cloned().unwrap_or_else(|| "1h".into());
    LogQuery {
        src: source_param(q.get("src")),
        levels,
        tags_off: q.get("off").map(|o| o.split(',').filter(|t| t.contains(':')).take(200).map(str::to_string).collect()).unwrap_or_default(),
        q: store::clip_query(q.get("q").map(String::as_str).unwrap_or("")),
        regex: q.get("re").is_some_and(|v| v == "1"),
        case_sensitive: q.get("cs").is_some_and(|v| v == "1"),
        chat: q.get("chat").filter(|c| !c.is_empty()).cloned(),
        range,
        from: number_or(q.get("from"), 0.0),
        before: q.get("before").filter(|c| !c.is_empty()).cloned(),
        reach: q.get("reach").filter(|c| !c.is_empty()).cloned(),
        limit: number_or(q.get("limit"), 500.0),
    }
}

/// `getSessionTitles`: the names the person gave chats, for the ids asked about.
pub(crate) fn session_titles(c: &rusqlite::Connection, ids: &[String]) -> HashMap<String, String> {
    if ids.is_empty() {
        return HashMap::new();
    }
    let marks = vec!["?"; ids.len()].join(", ");
    let Ok(mut stmt) = c.prepare(&format!("SELECT session_id, title FROM session_titles WHERE session_id IN ({marks})")) else { return HashMap::new() };
    stmt.query_map(rusqlite::params_from_iter(ids.iter()), |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map(|rows| rows.flatten().collect())
        .unwrap_or_default()
}

fn retention_days(c: &rusqlite::Connection) -> Value {
    crate::basic::settings_store::get(c, "session_trace").ok().flatten().and_then(|v| v.get("retention_days").cloned()).filter(|v| !v.is_null()).unwrap_or(json!(30))
}

async fn query(State(s): State<Server>, RawQuery(raw): RawQuery) -> Reply {
    let params = parse_log_query(&first_params(raw));
    let home = s.home.clone();
    db(s, move |c| {
        let retention = retention_days(c);
        let c = &*c;
        Ok(ok(store::query(&home, &params, &|ids| session_titles(c, ids), &retention)))
    })
    .await
}

/// `?ids=<id>,<id>&n=5&src=ai` — records around a selection, for a report's context lines.
async fn around(State(s): State<Server>, RawQuery(raw): RawQuery) -> Reply {
    let q = first_params(raw);
    let ids: Vec<String> = q.get("ids").map(|i| i.split(',').filter(|x| !x.is_empty()).take(2000).map(str::to_string).collect()).unwrap_or_default();
    let n = number_or(q.get("n"), 0.0).min(50.0).max(0.0);
    let src = source_param(q.get("src"));
    let home = s.home.clone();
    tokio::task::spawn_blocking(move || {
        let (before, after) = store::read_around(&home, &ids, n, src);
        ok(json!({"before": before.iter().map(index::Entry::json).collect::<Vec<_>>(), "after": after.iter().map(index::Entry::json).collect::<Vec<_>>()}))
    })
    .await
    .map_err(|e| Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

const TAIL_BYTES: u64 = 64 * 1024;

static RECORD_PREFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\[[^\]]*\] \[(DEBUG|INFO|WARN|ERROR|FATAL)\] ").unwrap());
static TUNNEL_HOST: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?-u:\b)[a-z0-9-]+\.trycloudflare\.com(?-u:\b)").unwrap());

/// The last `count` lines out of a slice taken from the end of a file (`lastLinesFromTail`).
fn last_lines(tail: &str, count: usize, started_mid_file: bool) -> String {
    let mut lines: Vec<&str> = tail.split('\n').collect();
    if started_mid_file && !lines.is_empty() {
        lines.remove(0);
    }
    if lines.last() == Some(&"") {
        lines.pop();
    }
    let from = lines.len().saturating_sub(count);
    js_trim(&lines[from..].join("\n")).to_string()
}

/// The tail of `ppm.log` for the old bug report: never DEBUG (it can hold tool output), the last 30 lines, redacted.
fn recent_text(path: &std::path::Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let size = file.metadata()?.len();
    if size == 0 {
        return Ok(String::new());
    }
    let start = size.saturating_sub(TAIL_BYTES);
    file.seek(SeekFrom::Start(start))?;
    let mut buf = vec![];
    file.read_to_end(&mut buf)?;
    let tail = last_lines(&String::from_utf8_lossy(&buf), 400, start > 0);
    let mut keep = false;
    let kept: Vec<&str> = tail
        .split('\n')
        .filter(|line| {
            if let Some(m) = RECORD_PREFIX.captures(line) {
                keep = matches!(&m[1], "INFO" | "WARN" | "ERROR" | "FATAL");
            }
            keep
        })
        .collect();
    let lines = kept[kept.len().saturating_sub(30)..].join("\n");
    Ok(TUNNEL_HOST.replace_all(&redact_secrets(&lines), "[tunnel].trycloudflare.com").into_owned())
}

async fn recent(State(s): State<Server>) -> Reply {
    let path = store::ppm_log_path(&s.home);
    if !path.exists() {
        return Ok(ok(json!({"logs": ""})));
    }
    match tokio::task::spawn_blocking(move || recent_text(&path)).await {
        Ok(Ok(logs)) => Ok(ok(json!({"logs": logs}))),
        Ok(Err(e)) => Err(Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())),
        Err(e) => Err(Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())),
    }
}
