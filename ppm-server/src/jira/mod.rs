//! `/api/jira/*` — all 32 Jira config, watcher, results, debug, search, ticket, and metadata routes.
pub mod client;
pub mod db;
pub mod debug;
pub mod watcher;

use crate::{api, Server};
use axum::{
    body::Bytes,
    extract::{Path, RawQuery, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, patch, post},
    Json, Router,
};
use serde_json::{json, Value};

pub const JIRA_CONFIG_CHANGED_EVENT: &str = "jira:config_changed";
pub const JIRA_WATCHERS_CHANGED_EVENT: &str = "jira:watchers_changed";

#[derive(Clone, Default)]
pub struct JiraState {
    pub rate_limits: client::RateLimitStore,
    pub watchers: watcher::JiraWatcherManager,
    pub debug: debug::JiraDebugManager,
}

pub fn routes() -> Router<Server> {
    Router::new()
        // Config routes (6)
        .route("/api/jira/config/projects", get(get_config_projects))
        .route("/api/jira/config", get(get_all_configs))
        .route(
            "/api/jira/config/{projectId}",
            get(get_config).put(put_config).delete(delete_config),
        )
        .route("/api/jira/config/{projectId}/test", post(post_test_config))
        // Watcher routes (8)
        .route("/api/jira/watchers", get(get_watchers).post(post_watcher))
        .route("/api/jira/watchers/test-jql", post(post_test_jql))
        .route("/api/jira/watchers/pull-all", post(post_pull_all))
        .route(
            "/api/jira/watchers/{id}",
            get(get_watcher).put(put_watcher).delete(delete_watcher),
        )
        .route("/api/jira/watchers/{id}/pull", post(post_pull_watcher))
        // Result & debug routes (10)
        .route("/api/jira/results", get(get_results))
        .route("/api/jira/results/stats", get(get_results_stats))
        .route("/api/jira/results/unread-count", get(get_unread_count))
        .route("/api/jira/results/manual", post(post_manual_result))
        .route(
            "/api/jira/results/{id}",
            get(get_result).delete(delete_result),
        )
        .route("/api/jira/results/{id}/debug", post(post_debug_result))
        .route("/api/jira/results/{id}/resume", post(post_resume_result))
        .route("/api/jira/results/{id}/cancel", post(post_cancel_result))
        .route("/api/jira/results/{id}/read", patch(patch_read_result))
        // Search, ticket proxy & metadata routes (8)
        .route("/api/jira/search/{configId}", get(get_search))
        .route(
            "/api/jira/ticket/{configId}/{issueKey}",
            get(get_ticket).put(put_ticket),
        )
        .route(
            "/api/jira/ticket/{configId}/{issueKey}/transitions",
            get(get_ticket_transitions),
        )
        .route(
            "/api/jira/ticket/{configId}/{issueKey}/transition",
            post(post_ticket_transition),
        )
        .route(
            "/api/jira/metadata/{configId}/projects",
            get(get_metadata_projects),
        )
        .route(
            "/api/jira/metadata/{configId}/assignees",
            get(get_metadata_assignees),
        )
        .route(
            "/api/jira/metadata/{configId}/{field}",
            get(get_metadata_field),
        )
}

fn broadcast(s: &Server, event_type: &str) {
    let _ = s.events.send(json!({ "type": event_type }).to_string());
}

fn ok_resp(data: Value) -> Response {
    (StatusCode::OK, Json(json!({ "ok": true, "data": data }))).into_response()
}

fn created_resp(data: Value) -> Response {
    (StatusCode::CREATED, Json(json!({ "ok": true, "data": data }))).into_response()
}

fn err_resp(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(json!({ "ok": false, "error": msg.into() }))).into_response()
}

fn fail_resp(f: api::Failure) -> Response {
    err_resp(f.0, f.1)
}

fn parse_js_int(s: &str) -> Option<i64> {
    crate::basic::parse_int_prefix(s)
}

fn is_valid_issue_key(key: &str) -> bool {
    let Some((prefix, num)) = key.rsplit_once('-') else {
        return false;
    };
    if prefix.len() < 2 || num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let bytes = prefix.as_bytes();
    bytes[0].is_ascii_alphabetic()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'_')
}

pub fn jira_endpoint_changed(
    existing_base_url: &str,
    existing_email: &str,
    base_url: &str,
    email: &str,
) -> bool {
    fn url_host(raw: &str) -> String {
        match url::Url::parse(raw) {
            Ok(u) => {
                let host = u.host_str().unwrap_or("").to_ascii_lowercase();
                match u.port() {
                    Some(p) => format!("{host}:{p}"),
                    None => host,
                }
            }
            Err(_) => raw.trim().to_ascii_lowercase(),
        }
    }
    url_host(existing_base_url) != url_host(base_url)
        || existing_email.trim().to_ascii_lowercase() != email.trim().to_ascii_lowercase()
}

fn parse_json_or_empty(body: &Bytes) -> Value {
    serde_json::from_slice::<Value>(body).unwrap_or_else(|_| json!({}))
}

async fn load_creds_or_err(
    s: &Server,
    config_id: i64,
) -> Result<client::JiraCredentials, Response> {
    let home = s.home.clone();
    let res = api::db(s.clone(), move |c| {
        if let Some(creds) = db::get_decrypted_credentials(c, &home, config_id) {
            Ok(Ok(creds))
        } else {
            Ok(Err(db::credentials_problem(c, config_id)))
        }
    })
    .await;
    match res {
        Ok(Ok(creds)) => Ok(creds),
        Ok(Err(msg)) => Err(err_resp(StatusCode::NOT_FOUND, msg)),
        Err(f) => Err(fail_resp(f)),
    }
}

// ── Config handlers ───────────────────────────────────────────────────

async fn get_config_projects(State(s): State<Server>) -> Response {
    match api::db(s, |c| db::list_projects_with_ids(c)).await {
        Ok(rows) => ok_resp(Value::Array(rows)),
        Err(f) => fail_resp(f),
    }
}

async fn get_all_configs(State(s): State<Server>) -> Response {
    match api::db(s, |c| db::get_all_configs(c)).await {
        Ok(rows) => ok_resp(Value::Array(rows.into_iter().map(|r| r.to_api()).collect())),
        Err(f) => fail_resp(f),
    }
}

async fn get_config(State(s): State<Server>, Path(pid_raw): Path<String>) -> Response {
    let Some(pid) = parse_js_int(&pid_raw) else {
        return err_resp(StatusCode::BAD_REQUEST, "Invalid projectId");
    };
    match api::db(s, move |c| db::get_config_by_project_id(c, pid)).await {
        Ok(Some(row)) => ok_resp(row.to_api()),
        Ok(None) => err_resp(StatusCode::NOT_FOUND, "No Jira config for this project"),
        Err(f) => fail_resp(f),
    }
}

async fn put_config(
    State(s): State<Server>,
    Path(pid_raw): Path<String>,
    body: Bytes,
) -> Response {
    let Some(pid) = parse_js_int(&pid_raw) else {
        return err_resp(StatusCode::BAD_REQUEST, "Invalid projectId");
    };
    let b = parse_json_or_empty(&body);
    let base_url = b["baseUrl"].as_str().unwrap_or("").to_string();
    let email = b["email"].as_str().unwrap_or("").to_string();
    let token = b["token"]
        .as_str()
        .filter(|t| !t.is_empty())
        .map(str::to_string);

    if base_url.is_empty() || email.is_empty() {
        return err_resp(StatusCode::BAD_REQUEST, "baseUrl and email are required");
    }
    if !base_url.starts_with("https://") {
        return err_resp(StatusCode::BAD_REQUEST, "baseUrl must start with https://");
    }
    if url::Url::parse(&base_url).is_err() {
        return err_resp(StatusCode::BAD_REQUEST, "baseUrl is not a valid URL");
    }

    let home = s.home.clone();
    let res = api::db(s.clone(), move |c| {
        let existing = db::get_config_by_project_id(c, pid)?;
        if existing.is_none() && token.is_none() {
            return Err(api::Failure(
                StatusCode::BAD_REQUEST,
                "token is required for new configs".into(),
            ));
        }
        let token_cleared = token.is_none()
            && existing
                .as_ref()
                .is_some_and(|e| !e.api_token_encrypted.is_empty())
            && existing
                .as_ref()
                .is_some_and(|e| jira_endpoint_changed(&e.base_url, &e.email, &base_url, &email));
        let action = match token.as_deref() {
            Some(t) => db::TokenAction::Replace(t),
            None if token_cleared => db::TokenAction::Clear,
            None => db::TokenAction::Keep,
        };
        let saved = db::upsert_config(c, &home, pid, &base_url, &email, action)?;
        let mut api_val = saved.to_api();
        if token_cleared {
            api_val["tokenCleared"] = json!(true);
        }
        Ok(api_val)
    })
    .await;

    match res {
        Ok(data) => {
            broadcast(&s, JIRA_CONFIG_CHANGED_EVENT);
            ok_resp(data)
        }
        Err(f) => fail_resp(f),
    }
}

async fn delete_config(State(s): State<Server>, Path(pid_raw): Path<String>) -> Response {
    let Some(pid) = parse_js_int(&pid_raw) else {
        return err_resp(StatusCode::BAD_REQUEST, "Invalid projectId");
    };
    let res = api::db(s.clone(), move |c| db::delete_config(c, pid)).await;
    match res {
        Ok((true, watcher_ids)) => {
            s.jira.watchers.stop_many(&watcher_ids);
            broadcast(&s, JIRA_CONFIG_CHANGED_EVENT);
            ok_resp(json!({ "deleted": true }))
        }
        Ok((false, _)) => err_resp(StatusCode::NOT_FOUND, "Config not found"),
        Err(f) => fail_resp(f),
    }
}

async fn post_test_config(State(s): State<Server>, Path(pid_raw): Path<String>) -> Response {
    let Some(pid) = parse_js_int(&pid_raw) else {
        return err_resp(StatusCode::BAD_REQUEST, "Invalid projectId");
    };
    let home = s.home.clone();
    let cfg = api::db(s.clone(), move |c| {
        let Some(row) = db::get_config_by_project_id(c, pid)? else {
            return Ok(None);
        };
        let has_token = !row.api_token_encrypted.is_empty();
        let creds = if has_token {
            db::get_decrypted_credentials(c, &home, row.id)
        } else {
            None
        };
        Ok(Some((has_token, creds)))
    })
    .await;

    let (has_token, creds) = match cfg {
        Ok(Some(v)) => v,
        Ok(None) => return err_resp(StatusCode::NOT_FOUND, "No Jira config for this project"),
        Err(f) => return fail_resp(f),
    };
    if !has_token {
        return err_resp(StatusCode::BAD_REQUEST, db::JIRA_NO_TOKEN_MESSAGE);
    }
    let Some(creds) = creds else {
        return err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to decrypt credentials",
        );
    };
    match client::test_connection(&s.jira.rate_limits, &creds).await {
        Ok(()) => ok_resp(json!({ "connected": true })),
        Err(e) => err_resp(
            StatusCode::BAD_GATEWAY,
            format!("Connection failed: {}", e.message),
        ),
    }
}

// ── Watcher handlers ──────────────────────────────────────────────────

async fn get_watchers(State(s): State<Server>, RawQuery(raw): RawQuery) -> Response {
    let q = crate::basic::query_first(raw.as_deref());
    let Some(cid_str) = q.get("configId").filter(|v| !v.is_empty()) else {
        return err_resp(StatusCode::BAD_REQUEST, "configId query param required");
    };
    let cid = parse_js_int(cid_str).unwrap_or(-1);
    match api::db(s, move |c| db::get_watchers_by_config_id(c, cid)).await {
        Ok(rows) => ok_resp(Value::Array(rows.into_iter().map(|r| r.to_api()).collect())),
        Err(f) => fail_resp(f),
    }
}

async fn get_watcher(State(s): State<Server>, Path(id_raw): Path<String>) -> Response {
    if id_raw.is_empty() || !id_raw.bytes().all(|b| b.is_ascii_digit()) {
        return (StatusCode::NOT_FOUND, "404 Not Found").into_response();
    }
    let id = id_raw.parse::<i64>().unwrap_or(-1);
    match api::db(s, move |c| db::get_watcher_by_id(c, id)).await {
        Ok(Some(row)) => ok_resp(row.to_api()),
        Ok(None) => err_resp(StatusCode::NOT_FOUND, "Watcher not found"),
        Err(f) => fail_resp(f),
    }
}

async fn post_watcher(State(s): State<Server>, body: Bytes) -> Response {
    let Ok(b) = serde_json::from_slice::<Value>(&body) else {
        return err_resp(StatusCode::BAD_REQUEST, "Invalid JSON");
    };
    let config_id = b["configId"].as_i64().filter(|&v| v != 0);
    let name = b["name"].as_str().filter(|v| !v.is_empty()).map(str::to_string);
    let jql = b["jql"].as_str().filter(|v| !v.is_empty()).map(str::to_string);
    let (Some(config_id), Some(name), Some(jql)) = (config_id, name, jql) else {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "configId, name, and jql are required",
        );
    };
    let mode = match b.get("mode").and_then(|v| v.as_str()).filter(|v| !v.is_empty()) {
        None => "debug".to_string(),
        Some("debug") => "debug".to_string(),
        Some("notify") => "notify".to_string(),
        Some(_) => return err_resp(StatusCode::BAD_REQUEST, "mode must be 'debug' or 'notify'"),
    };
    let interval_ms = b["intervalMs"]
        .as_i64()
        .filter(|&v| v != 0)
        .map(watcher::clamp_interval)
        .unwrap_or(120_000);
    let prompt_template = b["promptTemplate"].as_str().map(str::to_string);

    let res = api::db(s.clone(), move |c| {
        db::create_watcher(
            c,
            config_id,
            &name,
            &jql,
            prompt_template.as_deref(),
            interval_ms,
            &mode,
        )
    })
    .await;

    match res {
        Ok(row) => {
            s.jira
                .watchers
                .start_watcher(s.clone(), row.id, row.interval_ms);
            broadcast(&s, JIRA_WATCHERS_CHANGED_EVENT);
            created_resp(row.to_api())
        }
        Err(f) => fail_resp(f),
    }
}

async fn put_watcher(
    State(s): State<Server>,
    Path(id_raw): Path<String>,
    body: Bytes,
) -> Response {
    let id = parse_js_int(&id_raw).unwrap_or(-1);
    let Ok(b) = serde_json::from_slice::<Value>(&body) else {
        return err_resp(StatusCode::BAD_REQUEST, "Invalid JSON");
    };
    let mut patch = db::WatcherPatch::default();
    if let Some(v) = b.get("name").and_then(|x| x.as_str()) {
        patch.name = Some(v.to_string());
    }
    if let Some(v) = b.get("jql").and_then(|x| x.as_str()) {
        patch.jql = Some(v.to_string());
    }
    if let Some(v) = b.get("promptTemplate") {
        patch.prompt_template = Some(v.as_str().map(str::to_string));
    }
    if let Some(v) = b.get("intervalMs").and_then(|x| x.as_i64()) {
        patch.interval_ms = Some(watcher::clamp_interval(v));
    }
    if let Some(v) = b.get("enabled").and_then(|x| x.as_bool()) {
        patch.enabled = Some(v);
    }
    if let Some(v) = b.get("mode") {
        match v.as_str() {
            Some("debug") => patch.mode = Some("debug".into()),
            Some("notify") => patch.mode = Some("notify".into()),
            _ => return err_resp(StatusCode::BAD_REQUEST, "mode must be 'debug' or 'notify'"),
        }
    }

    match api::db(s.clone(), move |c| db::update_watcher(c, id, patch)).await {
        Ok(Some(row)) => {
            if row.enabled {
                s.jira
                    .watchers
                    .start_watcher(s.clone(), row.id, row.interval_ms);
            } else {
                s.jira.watchers.stop_watcher(row.id);
            }
            broadcast(&s, JIRA_WATCHERS_CHANGED_EVENT);
            ok_resp(row.to_api())
        }
        Ok(None) => err_resp(StatusCode::NOT_FOUND, "Watcher not found"),
        Err(f) => fail_resp(f),
    }
}

async fn delete_watcher(State(s): State<Server>, Path(id_raw): Path<String>) -> Response {
    let id = parse_js_int(&id_raw).unwrap_or(-1);
    s.jira.watchers.stop_watcher(id);
    match api::db(s.clone(), move |c| db::delete_watcher(c, id)).await {
        Ok(true) => {
            broadcast(&s, JIRA_WATCHERS_CHANGED_EVENT);
            ok_resp(json!({ "deleted": true }))
        }
        Ok(false) => err_resp(StatusCode::NOT_FOUND, "Watcher not found"),
        Err(f) => fail_resp(f),
    }
}

async fn post_test_jql(State(s): State<Server>, body: Bytes) -> Response {
    let Ok(b) = serde_json::from_slice::<Value>(&body) else {
        return err_resp(StatusCode::BAD_REQUEST, "Invalid JSON");
    };
    let config_id = b["configId"].as_i64().filter(|&v| v != 0);
    let jql = b["jql"].as_str().filter(|v| !v.is_empty());
    let (Some(config_id), Some(jql)) = (config_id, jql) else {
        return err_resp(StatusCode::BAD_REQUEST, "configId and jql required");
    };
    let creds = match load_creds_or_err(&s, config_id).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    match client::search_issues(&s.jira.rate_limits, &creds, jql, client::DEFAULT_FIELDS, 20, None)
        .await
    {
        Ok(resp) => ok_resp(json!({
            "issues": resp.get("issues").cloned().unwrap_or_else(|| json!([])),
            "total": resp.get("total").cloned().unwrap_or_else(|| json!(0)),
        })),
        Err(e) => err_resp(
            StatusCode::BAD_GATEWAY,
            format!("JQL search failed: {}", e.message),
        ),
    }
}

async fn post_pull_watcher(State(s): State<Server>, Path(id_raw): Path<String>) -> Response {
    let id = parse_js_int(&id_raw).unwrap_or(-1);
    match watcher::poll_watcher(&s, id, "manual").await {
        Ok(count) => {
            broadcast(&s, JIRA_WATCHERS_CHANGED_EVENT);
            ok_resp(json!({ "polled": true, "newIssues": count }))
        }
        Err(e) => err_resp(StatusCode::BAD_GATEWAY, format!("Poll failed: {e}")),
    }
}

async fn post_pull_all(State(s): State<Server>) -> Response {
    let all = match api::db(s.clone(), |c| db::get_all_enabled_watchers(c)).await {
        Ok(v) => v,
        Err(f) => return err_resp(StatusCode::BAD_GATEWAY, format!("Pull failed: {}", f.1)),
    };
    let watcher_count = all.len();
    let mut total = 0usize;
    for w in all {
        if let Ok(n) = watcher::poll_watcher(&s, w.id, "manual").await {
            total += n;
        }
    }
    broadcast(&s, JIRA_WATCHERS_CHANGED_EVENT);
    ok_resp(json!({
        "polled": true,
        "watcherCount": watcher_count,
        "newIssues": total,
    }))
}

// ── Results & Debug handlers ──────────────────────────────────────────

async fn get_results(State(s): State<Server>, RawQuery(raw): RawQuery) -> Response {
    let q = crate::basic::query_first(raw.as_deref());
    let watcher_raw = q.get("watcherId").filter(|v| !v.is_empty());
    let watcher_id = watcher_raw.and_then(|v| parse_js_int(v));
    // TS: `watcherId ? parseInt(watcherId, 10) : undefined`. A text that is not a number is NaN,
    // which still filters: `watcher_id = NaN` is never true, so the list is empty.
    if watcher_raw.is_some() && watcher_id.is_none() {
        return ok_resp(Value::Array(Vec::new()));
    }
    let status = q.get("status").filter(|v| !v.is_empty()).cloned();
    let limit = q
        .get("limit")
        .and_then(|v| parse_js_int(v))
        .unwrap_or(50);
    let offset = q
        .get("offset")
        .and_then(|v| parse_js_int(v))
        .unwrap_or(0);
    match api::db(s, move |c| {
        db::get_results(c, watcher_id, status.as_deref(), limit, offset)
    })
    .await
    {
        Ok(rows) => ok_resp(Value::Array(rows.into_iter().map(|r| r.to_api()).collect())),
        Err(f) => fail_resp(f),
    }
}

async fn get_results_stats(State(s): State<Server>) -> Response {
    match api::db(s, |c| db::get_watcher_stats(c)).await {
        Ok(v) => ok_resp(v),
        Err(f) => fail_resp(f),
    }
}

async fn get_unread_count(State(s): State<Server>) -> Response {
    match api::db(s, |c| db::get_unread_count(c)).await {
        Ok(count) => ok_resp(json!({ "count": count })),
        Err(f) => fail_resp(f),
    }
}

async fn get_result(State(s): State<Server>, Path(id_raw): Path<String>) -> Response {
    let id = parse_js_int(&id_raw).unwrap_or(-1);
    match api::db(s, move |c| db::get_result_by_id(c, id)).await {
        Ok(Some(row)) => ok_resp(row.to_api()),
        Ok(None) => err_resp(StatusCode::NOT_FOUND, "Result not found"),
        Err(f) => fail_resp(f),
    }
}

async fn delete_result(State(s): State<Server>, Path(id_raw): Path<String>) -> Response {
    let id = parse_js_int(&id_raw).unwrap_or(-1);
    match api::db(s.clone(), move |c| db::soft_delete_result(c, id)).await {
        Ok(true) => {
            broadcast(&s, JIRA_WATCHERS_CHANGED_EVENT);
            ok_resp(json!({ "deleted": true }))
        }
        Ok(false) => err_resp(StatusCode::NOT_FOUND, "Result not found"),
        Err(f) => fail_resp(f),
    }
}

async fn patch_read_result(State(s): State<Server>, Path(id_raw): Path<String>) -> Response {
    let id = parse_js_int(&id_raw).unwrap_or(-1);
    match api::db(s.clone(), move |c| db::mark_result_read(c, id)).await {
        Ok(true) => {
            broadcast(&s, JIRA_WATCHERS_CHANGED_EVENT);
            ok_resp(json!({ "read": true }))
        }
        Ok(false) => err_resp(StatusCode::NOT_FOUND, "Result not found or already read"),
        Err(f) => fail_resp(f),
    }
}

async fn post_debug_result(
    State(s): State<Server>,
    Path(id_raw): Path<String>,
    body: Bytes,
) -> Response {
    let id = parse_js_int(&id_raw).unwrap_or(-1);
    let b = parse_json_or_empty(&body);
    let prompt = b["prompt"].as_str().map(str::to_string);
    let result = match api::db(s.clone(), move |c| db::get_result_by_id(c, id)).await {
        Ok(Some(r)) => r,
        Ok(None) => return err_resp(StatusCode::NOT_FOUND, "Result not found"),
        Err(f) => return fail_resp(f),
    };
    if result.status != "pending" && result.status != "failed" {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "Result must be pending or failed to debug",
        );
    }
    match s.jira.debug.enqueue(&s, id, prompt).await {
        Ok(()) => ok_resp(json!({ "queued": true })),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn post_resume_result(
    State(s): State<Server>,
    Path(id_raw): Path<String>,
    body: Bytes,
) -> Response {
    let id = parse_js_int(&id_raw).unwrap_or(-1);
    let b = parse_json_or_empty(&body);
    let prompt = b["prompt"].as_str().map(str::to_string);
    let result = match api::db(s.clone(), move |c| db::get_result_by_id(c, id)).await {
        Ok(Some(r)) => r,
        Ok(None) => return err_resp(StatusCode::NOT_FOUND, "Result not found"),
        Err(f) => return fail_resp(f),
    };
    if result.status != "failed" {
        return err_resp(StatusCode::BAD_REQUEST, "Only failed results can be resumed");
    }
    if result.session_id.is_none() {
        return err_resp(StatusCode::BAD_REQUEST, "No session to resume");
    }
    match s.jira.debug.resume_debug(&s, id, prompt).await {
        Ok(()) => ok_resp(json!({ "resumed": true })),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn post_cancel_result(State(s): State<Server>, Path(id_raw): Path<String>) -> Response {
    let id = parse_js_int(&id_raw).unwrap_or(-1);
    if !s.jira.debug.cancel_debug(&s, id).await {
        return err_resp(
            StatusCode::NOT_FOUND,
            "No active debug session for this result",
        );
    }
    ok_resp(json!({ "cancelled": true }))
}

async fn post_manual_result(State(s): State<Server>, body: Bytes) -> Response {
    let Ok(b) = serde_json::from_slice::<Value>(&body) else {
        return err_resp(StatusCode::BAD_REQUEST, "Invalid JSON");
    };
    let config_id = b["configId"].as_i64().filter(|&v| v != 0);
    let issue_key = b["issueKey"].as_str().filter(|v| !v.is_empty());
    let (Some(config_id), Some(issue_key)) = (config_id, issue_key) else {
        return err_resp(StatusCode::BAD_REQUEST, "configId and issueKey required");
    };
    if !is_valid_issue_key(issue_key) {
        return err_resp(StatusCode::BAD_REQUEST, "Invalid issueKey format");
    }
    let creds = match load_creds_or_err(&s, config_id).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let issue = match client::get_issue(&s.jira.rate_limits, &creds, issue_key, client::DEFAULT_FIELDS).await {
        Ok(v) => v,
        Err(e) => {
            return err_resp(
                StatusCode::BAD_GATEWAY,
                format!("Jira API error: {}", e.message),
            )
        }
    };
    let key = issue["key"].as_str().unwrap_or(issue_key).to_string();
    let summary = issue["fields"]["summary"].as_str().map(str::to_string);
    let updated = issue["fields"]["updated"].as_str().map(str::to_string);
    let key_c = key.clone();
    match api::db(s.clone(), move |c| {
        db::insert_result(
            c,
            None,
            &key_c,
            summary.as_deref(),
            updated.as_deref(),
            "manual",
            "auto",
        )
    })
    .await
    {
        Ok((true, result_id)) => {
            broadcast(&s, JIRA_WATCHERS_CHANGED_EVENT);
            created_resp(json!({ "resultId": result_id, "issueKey": key }))
        }
        Ok((false, _)) => err_resp(StatusCode::CONFLICT, "Issue already tracked"),
        Err(f) => fail_resp(f),
    }
}

// ── Search, Ticket proxy & Metadata handlers ──────────────────────────

async fn get_search(
    State(s): State<Server>,
    Path(cid_raw): Path<String>,
    RawQuery(raw): RawQuery,
) -> Response {
    let cid = parse_js_int(&cid_raw).unwrap_or(-1);
    let q_map = crate::basic::query_first(raw.as_deref());
    let q = q_map.get("q").map(String::as_str).unwrap_or("");
    if q.is_empty() {
        return err_resp(StatusCode::BAD_REQUEST, "q query param required");
    }
    let creds = match load_creds_or_err(&s, cid).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    match client::search_text(&s.jira.rate_limits, &creds, q, 20).await {
        Ok(v) => ok_resp(v),
        Err(e) => err_resp(
            StatusCode::BAD_GATEWAY,
            format!("Search failed: {}", e.message),
        ),
    }
}

async fn get_ticket(
    State(s): State<Server>,
    Path((cid_raw, issue_key)): Path<(String, String)>,
) -> Response {
    if !is_valid_issue_key(&issue_key) {
        return err_resp(StatusCode::BAD_REQUEST, "Invalid issueKey format");
    }
    let cid = parse_js_int(&cid_raw).unwrap_or(-1);
    let creds = match load_creds_or_err(&s, cid).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    match client::get_issue(&s.jira.rate_limits, &creds, &issue_key, client::DEFAULT_FIELDS).await {
        Ok(v) => ok_resp(v),
        Err(e) => err_resp(StatusCode::BAD_GATEWAY, format!("Jira error: {}", e.message)),
    }
}

async fn put_ticket(
    State(s): State<Server>,
    Path((cid_raw, issue_key)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    if !is_valid_issue_key(&issue_key) {
        return err_resp(StatusCode::BAD_REQUEST, "Invalid issueKey format");
    }
    let cid = parse_js_int(&cid_raw).unwrap_or(-1);
    let creds = match load_creds_or_err(&s, cid).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let Ok(b) = serde_json::from_slice::<Value>(&body) else {
        return err_resp(StatusCode::BAD_REQUEST, "Invalid JSON");
    };
    let fields = b.get("fields").unwrap_or(&b);
    match client::update_issue(&s.jira.rate_limits, &creds, &issue_key, fields).await {
        Ok(()) => ok_resp(json!({ "updated": true })),
        Err(e) => err_resp(StatusCode::BAD_GATEWAY, format!("Jira error: {}", e.message)),
    }
}

async fn get_ticket_transitions(
    State(s): State<Server>,
    Path((cid_raw, issue_key)): Path<(String, String)>,
) -> Response {
    if !is_valid_issue_key(&issue_key) {
        return err_resp(StatusCode::BAD_REQUEST, "Invalid issueKey format");
    }
    let cid = parse_js_int(&cid_raw).unwrap_or(-1);
    let creds = match load_creds_or_err(&s, cid).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    match client::get_transitions(&s.jira.rate_limits, &creds, &issue_key).await {
        Ok(v) => ok_resp(v),
        Err(e) => err_resp(StatusCode::BAD_GATEWAY, format!("Jira error: {}", e.message)),
    }
}

async fn post_ticket_transition(
    State(s): State<Server>,
    Path((cid_raw, issue_key)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    if !is_valid_issue_key(&issue_key) {
        return err_resp(StatusCode::BAD_REQUEST, "Invalid issueKey format");
    }
    let cid = parse_js_int(&cid_raw).unwrap_or(-1);
    let creds = match load_creds_or_err(&s, cid).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let Ok(b) = serde_json::from_slice::<Value>(&body) else {
        return err_resp(StatusCode::BAD_REQUEST, "Invalid JSON");
    };
    let Some(tid) = b["transitionId"].as_str().filter(|v| !v.is_empty()) else {
        return err_resp(StatusCode::BAD_REQUEST, "transitionId required");
    };
    match client::transition_issue(&s.jira.rate_limits, &creds, &issue_key, tid).await {
        Ok(()) => ok_resp(json!({ "transitioned": true })),
        Err(e) => err_resp(StatusCode::BAD_GATEWAY, format!("Jira error: {}", e.message)),
    }
}

async fn get_metadata_projects(
    State(s): State<Server>,
    Path(cid_raw): Path<String>,
) -> Response {
    let cid = parse_js_int(&cid_raw).unwrap_or(-1);
    let creds = match load_creds_or_err(&s, cid).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    match client::get_projects(&s.jira.rate_limits, &creds).await {
        Ok(v) => ok_resp(v),
        Err(e) => err_resp(StatusCode::BAD_GATEWAY, e.message),
    }
}

async fn get_metadata_assignees(
    State(s): State<Server>,
    Path(cid_raw): Path<String>,
) -> Response {
    let cid = parse_js_int(&cid_raw).unwrap_or(-1);
    let creds = match load_creds_or_err(&s, cid).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    match client::get_assignable_users(&s.jira.rate_limits, &creds).await {
        Ok(v) => ok_resp(v),
        Err(e) => err_resp(StatusCode::BAD_GATEWAY, e.message),
    }
}

async fn get_metadata_field(
    State(s): State<Server>,
    Path((cid_raw, field)): Path<(String, String)>,
) -> Response {
    let cid = parse_js_int(&cid_raw).unwrap_or(-1);
    let creds = match load_creds_or_err(&s, cid).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if !matches!(field.as_str(), "issuetype" | "priority" | "status") {
        return err_resp(StatusCode::BAD_REQUEST, "Invalid field");
    }
    match client::get_field_options(&s.jira.rate_limits, &creds, &field).await {
        Ok(v) => ok_resp(v),
        Err(e) => err_resp(StatusCode::BAD_GATEWAY, e.message),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jira_router_builds_without_conflicts() {
        let _r = routes();
    }

    #[test]
    fn issue_key_and_jql_escape_and_endpoint_change() {
        assert!(is_valid_issue_key("PROJ-123"));
        assert!(is_valid_issue_key("a_1-0"));
        assert!(!is_valid_issue_key("123-45"));
        assert!(!is_valid_issue_key("A-1"));
        assert!(!is_valid_issue_key("PROJ-abc"));

        assert_eq!(client::escape_jql("a\"b\\c\n+d"), "a\\\"b\\\\c\\+d");

        assert!(!jira_endpoint_changed(
            "https://site.atlassian.net/a",
            "User@Example.com",
            "https://site.atlassian.net/b",
            " user@example.com ",
        ));
        assert!(jira_endpoint_changed(
            "https://site.atlassian.net",
            "a@example.com",
            "https://other.atlassian.net",
            "a@example.com",
        ));
        assert!(jira_endpoint_changed(
            "https://site.atlassian.net",
            "a@example.com",
            "https://site.atlassian.net",
            "b@example.com",
        ));
        assert_eq!(watcher::clamp_interval(1_000), 30_000);
        assert_eq!(watcher::clamp_interval(9_000_000), 3_600_000);
    }

    #[test]
    fn jira_db_encrypt_and_soft_delete_resurrection() {
        let dir = tempfile::tempdir().unwrap();
        let conn = crate::storage::open(dir.path()).unwrap();
        conn.execute(
            "INSERT INTO projects(name, path, sort_order) VALUES('demo', '/tmp/demo', 0)",
            [],
        )
        .unwrap();
        let pid: i64 = conn
            .query_row("SELECT rowid FROM projects WHERE name='demo'", [], |r| r.get(0))
            .unwrap();
        let cfg = db::upsert_config(
            &conn,
            dir.path(),
            pid,
            "https://jira.example.invalid",
            "dev@example.invalid",
            db::TokenAction::Replace("SYNTH-JIRA-TOK-1"),
        )
        .unwrap();
        assert!(!cfg.api_token_encrypted.contains("SYNTH-JIRA-TOK-1"));
        let creds = db::get_decrypted_credentials(&conn, dir.path(), cfg.id).unwrap();
        assert_eq!(creds.token, "SYNTH-JIRA-TOK-1");

        let w = db::create_watcher(&conn, cfg.id, "Bugs", "project = PROJ", None, 60_000, "debug")
            .unwrap();
        let (ins1, id1) =
            db::insert_result(&conn, Some(w.id), "PROJ-1", Some("Bug"), Some("2026-01-01"), "watcher", "auto")
                .unwrap();
        assert!(ins1 && id1.is_some());
        let (ins2, _) =
            db::insert_result(&conn, Some(w.id), "PROJ-1", Some("Bug"), Some("2026-01-01"), "watcher", "auto")
                .unwrap();
        assert!(!ins2);
        assert!(db::soft_delete_result(&conn, id1.unwrap()).unwrap());
        let (ins3, id3) =
            db::insert_result(&conn, Some(w.id), "PROJ-1", Some("Bug"), Some("2026-01-01"), "watcher", "manual")
                .unwrap();
        assert!(ins3 && id3 == id1);
    }
}
