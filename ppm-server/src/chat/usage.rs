use crate::{accounts::CliLogin, api, claude::Connection, Server};
use axum::{
    extract::{Path, Query, State},
    routing::get,
    Router,
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tokio::sync::Mutex as AsyncMutex;

#[derive(Clone, Default)]
pub struct Usage {
    codex: Arc<Mutex<Value>>,
    cost: Arc<Mutex<f64>>,
    cached: Arc<Mutex<Value>>,
    refresh: Arc<AsyncMutex<()>>,
}
impl Usage {
    pub fn add_cost(&self, cost: Option<f64>) {
        if let Some(n) = cost.filter(|n| n.is_finite() && *n > 0.0) {
            *self.cost.lock().unwrap() += n
        }
    }
}

pub fn routes() -> Router<Server> {
    Router::new().route("/api/project/{name}/chat/usage", get(read))
}
fn snapshot(limits: &Value) -> Value {
    let mut v = json!({});
    let now = jiff::Timestamp::now();
    for (key, name, hours) in [
        ("five_hour", "session", 5),
        ("seven_day", "weekly", 168),
        ("seven_day_opus", "weeklyOpus", 168),
        ("seven_day_sonnet", "weeklySonnet", 168),
    ] {
        let item = &limits[key];
        if !item.is_object() {
            continue;
        }
        let utilization = item["utilization"].as_f64().unwrap_or(0.0) / 100.0;
        let resets = item["resets_at"].as_str().unwrap_or("");
        let millis = resets
            .parse::<jiff::Timestamp>()
            .ok()
            .map(|t| (t.as_millisecond() - now.as_millisecond()).max(0))
            .unwrap_or(0);
        let minutes = (millis + 59999) / 60000;
        v[name] = json!({"utilization":utilization,"resetsAt":resets,"windowHours":hours,"resetsInMinutes":(hours==5).then_some(minutes),"resetsInHours":(hours>5).then_some((minutes as f64/60.0*100.0).round()/100.0)});
        if key == "five_hour" || key == "seven_day" {
            let prefix = if hours == 5 { "fiveHour" } else { "sevenDay" };
            v[prefix] = json!(utilization);
            v[format!("{prefix}ResetsAt")] = json!(resets);
        }
        v["lastFetchedAt"] = json!(now.to_string());
    }
    v
}
async fn refresh(s: &Server) -> std::io::Result<()> {
    let _lock = s.usage.refresh.lock().await;
    let cli = std::env::var_os("PPM_RS_CLAUDE_CLI").unwrap_or_else(|| "claude".into());
    let cwd = s.home.join("one-shot");
    std::fs::create_dir_all(&cwd)?;
    let mut conn = Connection::spawn(
        cli.as_ref(),
        &cwd,
        &CliLogin::default(),
        &[
            "--tools",
            "",
            "--strict-mcp-config",
            "--no-session-persistence",
            "--setting-sources",
            "",
        ],
    )?;
    conn.initialize().await?;
    let data = conn
        .initialize_with(json!({"subtype":"get_usage","skip_behaviors":true}))
        .await?;
    if data["rate_limits_available"] == true {
        *s.usage.cached.lock().unwrap() = snapshot(&data["rate_limits"]);
    }
    conn.finish().await
}
async fn read(
    State(s): State<Server>,
    Path(project): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> api::Reply {
    let home = s.home.clone();
    api::db(s.clone(), move |db| api::chat_project_path(db, &home, &project)).await?;
    if q.get("providerId").is_some_and(|v| v == "codex") {
        let forced = q.get("refresh").is_some_and(|v| !v.is_empty());
        let _guard = s.usage.refresh.lock().await;
        if forced || s.usage.codex.lock().unwrap().is_null() {
            let cwd = s.home.join("one-shot");
            std::fs::create_dir_all(&cwd).map_err(|e| api::bad(&e.to_string()))?;
            if let Ok(mut cli) = crate::codex::Client::open(&cwd).await {
                if let Ok(result) = cli.request("account/rateLimits/read", json!({})).await {
                    *s.usage.codex.lock().unwrap() = super::codex_usage::quota(&result);
                }
                cli.close().await;
            }
        }
        let value = s.usage.codex.lock().unwrap().clone();
        return Ok(api::ok(if value.is_object() { value } else { json!({}) }));
    }
    if q.get("providerId").is_some_and(|v| v == "antigravity") {
        let refresh = q.get("refresh").is_some_and(|v| !v.is_empty());
        let session = q.get("session").map(String::as_str).filter(|v| !v.is_empty());
        let account = q.get("accountId").map(String::as_str).filter(|v| !v.is_empty());
        return Ok(api::ok(
            crate::antigravity::panel_usage(&s, session, account, refresh).await,
        ));
    }
    if q.get("providerId").is_some_and(|v| v != "claude") {
        return Ok(api::ok(json!({})));
    }
    if q.get("refresh").is_some_and(|v| !v.is_empty()) {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(10), refresh(&s)).await;
    }
    let mut result = s.usage.cached.lock().unwrap().clone();
    if !result.is_object() {
        result = json!({});
    }
    let cost = *s.usage.cost.lock().unwrap();
    if cost > 0.0 {
        result["totalCostUsd"] = json!(cost);
    }
    if !q.contains_key("session") {
        if let Some(id) = q.get("accountId").filter(|v| !v.is_empty()) {
            result["activeAccountId"] = json!(id);
        }
    }
    Ok(api::ok(result))
}
