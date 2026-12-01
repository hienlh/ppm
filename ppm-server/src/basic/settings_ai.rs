//! Settings → Design and Settings → AI Provider's read and probe routes.
use super::{appearance::js_trim, json_body, settings_store as store};
use crate::api::{bad, db, ok, Failure, Reply};
use crate::Server;
use axum::{
    body::Bytes,
    extract::{Path, RawQuery, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
    Router,
};
use serde_json::{json, Value};
use std::sync::Mutex;

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/settings/design", get(design).put(set_design))
        .route("/api/settings/design/skill", post(install_skill))
        .route("/api/settings/ai/providers/status", get(status))
        .route("/api/settings/ai/providers/antigravity/account", get(antigravity))
        .route("/api/settings/ai/providers/{id}/probe", post(probe))
        .route("/api/settings/ai/providers/{id}/models", get(models))
        .route("/api/settings/ai/providers/{id}/effort-status", get(effort))
}

// ---- design

const MAX_BYTES: usize = 8 * 1024;

fn instructions(c: &rusqlite::Connection) -> rusqlite::Result<String> {
    Ok(store::get(c, "design.instructions")?.and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default())
}

/// The skills a Claude chat can load: what disk discovery finds in the folders Claude itself reads.
fn claude_skills(s: &Server, project: &std::path::Path) -> Vec<Value> {
    let config_dir = std::env::var_os("CLAUDE_CONFIG_DIR").map(std::path::PathBuf::from);
    crate::chat::definitions::discover_detailed(project, &s.home, &s.protected)
        .into_iter()
        .filter(|item| matches!(item["type"].as_str(), Some("skill" | "command")))
        .filter(|item| match item["source"].as_str() {
            Some("project-claude" | "user-claude" | "user-plugin") => true,
            Some("env-var") => config_dir.as_ref().zip(item["rootPath"].as_str()).is_some_and(|(dir, root)| std::path::Path::new(root).starts_with(super::resolve(&dir.to_string_lossy()))),
            _ => false,
        })
        .map(|mut item| {
            let map = item.as_object_mut().unwrap();
            for key in ["source", "rootPath", "filePath", "readOnly"] {
                map.remove(key);
            }
            item
        })
        .collect()
}

async fn design(State(s): State<Server>, RawQuery(query): RawQuery) -> Reply {
    let wanted = super::query_first(query.as_deref()).get("project").cloned().filter(|p| !p.is_empty());
    let registered = match wanted {
        Some(name) => db(s.clone(), move |c| Ok(c.query_row("SELECT path FROM projects WHERE name=?1", [&name], |r| r.get::<_, String>(0)).ok())).await?,
        None => None,
    };
    let project = registered.map(|p| super::resolve(&p)).unwrap_or_else(|| std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()));
    let mut providers = Vec::new();
    let known = crate::chat::prepare::available();
    for row in known.as_array().into_iter().flatten().filter(|r| r["supportsDesignInstructions"] == true) {
        let id = row["id"].as_str().unwrap_or("");
        if id == "codex" {
            let items = crate::chat::codex_catalog::skills(&project, &s).await;
            providers.push(json!({"id": id, "name": row["name"], "runtime": "codex", "available": !items.is_empty(), "items": items}));
        } else {
            let (server, path) = (s.clone(), project.clone());
            let items = tokio::task::spawn_blocking(move || claude_skills(&server, &path)).await.unwrap_or_default();
            providers.push(json!({"id": id, "name": row["name"], "runtime": "claude", "items": items, "available": true}));
        }
    }
    let text = db(s, |c| Ok(instructions(c)?)).await?;
    Ok(ok(json!({"instructions": text, "maxBytes": MAX_BYTES, "providers": providers})))
}

async fn set_design(State(s): State<Server>, headers: HeaderMap, body: Bytes) -> Reply {
    let Ok(body) = json_body(&body) else { return Err(bad("Body must be JSON")) };
    let Some(text) = body.get("instructions").and_then(Value::as_str) else { return Err(bad("instructions must be a string")) };
    if text.contains('\u{0}') {
        return Err(bad("instructions must not contain NUL characters"));
    }
    let text = js_trim(&text.replace("\r\n", "\n").replace('\r', "\n")).to_string();
    if text.len() > MAX_BYTES {
        return Err(bad("instructions must be 8 KB or less"));
    }
    let (events, kept) = (s.clone(), text.clone());
    let reply = db(s, move |c| {
        store::put(c, "design.instructions", &json!(kept))?;
        Ok(ok(json!({"instructions": kept})))
    })
    .await?;
    store::announce(&events, &headers, "design");
    Ok(reply)
}

async fn install_skill(State(s): State<Server>) -> Reply {
    let mut runtimes: Vec<String> = Vec::new();
    for row in crate::chat::prepare::available()
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["supportsDesignInstructions"] == true)
    {
        let rt = if row["id"].as_str() == Some("codex") {
            "codex"
        } else {
            "claude"
        };
        if !runtimes.iter().any(|x| x == rt) {
            runtimes.push(rt.to_string());
        }
    }
    if runtimes.is_empty() {
        return Err(bad("No configured provider can run design chats"));
    }
    match super::design_skill::install_design_skill(&s.home, runtimes).await {
        Ok(results) => Ok(ok(json!({
            "results": results,
            "python": super::design_skill::has_python_on_path(),
        }))),
        Err(msg) => Err(Failure(StatusCode::INTERNAL_SERVER_ERROR, msg)),
    }
}

// ---- providers

struct Probe {
    attempts: u64,
    last: chrono::DateTime<chrono::Utc>,
}

/// What the last probe of codex concluded, kept for the life of the process like the reference's.
static CODEX_PROBE: Mutex<Option<Probe>> = Mutex::new(None);

fn codex_registered() -> bool {
    crate::chat::prepare::available().as_array().is_some_and(|rows| rows.iter().any(|r| r["id"] == "codex"))
}

fn iso(at: chrono::DateTime<chrono::Utc>) -> String {
    at.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// Probes 30 s, 1 min, 2 min, 5 min apart, then every 15 minutes.
fn backoff(attempts: u64) -> chrono::Duration {
    chrono::Duration::seconds([30, 60, 120, 300, 900][(attempts.clamp(1, 5) - 1) as usize])
}

fn codex_status(retry: bool) -> Value {
    let mut guard = CODEX_PROBE.lock().unwrap();
    let probe = guard.get_or_insert(Probe { attempts: 0, last: chrono::Utc::now() });
    if retry || probe.attempts == 0 {
        probe.attempts += 1;
        probe.last = chrono::Utc::now();
    }
    if codex_registered() {
        return json!({"id": "codex", "registered": true, "attempts": probe.attempts, "lastProbeAt": iso(probe.last)});
    }
    json!({"id": "codex", "registered": false, "attempts": probe.attempts, "lastProbeAt": iso(probe.last),
        "reason": "codex was not found on PATH", "nextProbeAt": iso(probe.last + backoff(probe.attempts))})
}

async fn status() -> Reply {
    Ok(ok(json!([codex_status(false)])))
}

async fn probe(Path(id): Path<String>) -> Reply {
    if id != "codex" {
        return Err(bad(format!("Provider \"{id}\" has no retryable probe")));
    }
    Ok(ok(codex_status(!codex_registered())))
}

/// Registered here: Claude and the test provider always, Codex/Cursor/Antigravity once found.
fn registered(s: &Server, id: &str) -> bool {
    matches!(id, "claude" | "mock")
        || (id == "codex" && codex_registered())
        || (id == "cursor" && crate::cursor::is_available())
        || (id == "antigravity" && crate::antigravity::connection::is_available(Some(&s.home)))
}

fn unknown(id: &str) -> Failure {
    Failure(StatusCode::NOT_FOUND, format!("Provider \"{id}\" not found"))
}

async fn models(State(s): State<Server>, Path(id): Path<String>) -> Reply {
    if !registered(&s, &id) {
        return Err(unknown(&id));
    }
    if id == "claude" {
        return Ok(ok(serde_json::from_str(include_str!("claude-models.json")).unwrap_or(Value::Null)));
    }
    if id == "cursor" {
        return Ok(ok(json!(crate::cursor::list_models().await)));
    }
    if id == "antigravity" {
        return Ok(ok(json!(crate::antigravity::models::fetch_models_live(&s, None).await)));
    }
    Ok(ok(json!([])))
}

async fn effort(State(s): State<Server>, Path(id): Path<String>, RawQuery(query): RawQuery) -> Reply {
    if !registered(&s, &id) {
        return Err(unknown(&id));
    }
    if id != "claude" {
        return Ok(ok(json!({"status": null})));
    }
    let model = super::query_first(query.as_deref()).get("model").cloned().filter(|m| !m.is_empty());
    Ok(ok(crate::chat::effort::claude_status(&s, None, model.as_deref())?))
}

async fn antigravity() -> Reply {
    Ok(ok(crate::antigravity::account_status_json(None).await))
}
