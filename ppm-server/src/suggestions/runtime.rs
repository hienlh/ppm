//! The one live suggestion service, wired to the running server (TS `next-message-suggestions-runtime.ts`), and the
//! settings routes (`GET/PUT /api/settings/next-message-suggestions`).
//!
//! The one-shot runs on the configured provider, and when that one cannot answer, on the chat's own provider: Claude
//! through the CLI's one-shot on the account the router picks (as every PPM one-shot does), Codex through its app-server
//! on the least-used account. Cursor and Antigravity have no one-shot, so their chats use the configured provider only.
use super::{
    budget::{local_day, Budget, BudgetStore, FileStore},
    settings::{validate_patch, Settings},
    ErrorCode, LiveFacts, OneShot, OneShotError, OneShotRequest, OneShotResult, Port, Service,
};
use crate::assistant::telegram::ports::{self, BoxFut};
use crate::{api, Server};
use axum::{body::Bytes, extract::State, routing::get, Router};
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

pub fn budget_path(home: &Path) -> PathBuf {
    home.join("next-message-suggestions").join("budget.json")
}

fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

/// The stored `ai` settings row.
fn read_ai(db: &rusqlite::Connection) -> Result<Value, api::Failure> {
    let raw: Option<String> = db.query_row("SELECT value FROM settings WHERE key='ai'", [], |r| r.get(0)).optional()?;
    Ok(serde_json::from_str(raw.as_deref().unwrap_or("{}")).unwrap_or(Value::Null))
}

/// What suggestions spent today, read from the store so it is right in any process.
pub fn spent_today(home: &Path) -> f64 {
    FileStore(budget_path(home)).load().filter(|s| s.day == local_day(now_ms())).map_or(0.0, |s| s.spent_usd)
}

/// The stored settings, resolved; the defaults when the database cannot be read.
pub fn settings_of(s: &Server) -> Settings {
    crate::storage::open_known(&s.home, Some(s.db_id))
        .ok()
        .and_then(|db| read_ai(&db).ok())
        .map(|ai| Settings::of_ai(&ai))
        .unwrap_or_default()
}

struct LivePort(Weak<Server>);

/// The suggestions' port on the running server, for the next-step box's fallback (`next_step::live`), which reads the
/// same live facts and runs the same one-shots.
pub(crate) fn live_port(s: &Server) -> Arc<dyn Port> {
    Arc::new(LivePort(s.weak.clone()))
}

impl LivePort {
    fn server(&self) -> Option<Arc<Server>> {
        self.0.upgrade()
    }
}

impl Port for LivePort {
    fn settings(&self) -> Settings {
        self.server().map(|s| settings_of(&s)).unwrap_or_default()
    }
    fn live(&self, session_id: &str) -> Option<LiveFacts> {
        self.server()?.chats.suggestion_live(session_id)
    }
    fn session_facts(&self, session_id: &str) -> (bool, bool) {
        let Some(s) = self.server() else { return (false, false) };
        let plan = s.chats.suggestion_live(session_id).and_then(|l| l.live_mode).as_deref() == Some("plan");
        let design = crate::storage::open_known(&s.home, Some(s.db_id))
            .ok()
            .and_then(|db| db.query_row("SELECT EXISTS(SELECT 1 FROM session_designs WHERE session_id=?)", [session_id], |r| r.get::<_, bool>(0)).ok())
            .unwrap_or(false);
        (plan, design)
    }
    fn publish(&self, session_id: &str, event: Value) {
        if let Some(s) = self.server() {
            s.chats.publish_unbuffered(session_id, event);
        }
    }
    fn scrub(&self, text: &str, session_id: &str) -> String {
        // Vault values held for the chat first, then anything shaped like a secret, a home path or an email.
        let held = self.server().map_or_else(|| text.to_owned(), |s| s.vault.scrubber.scrub(text, Some(session_id)));
        crate::logs::redact::redact_log_text_keep_chats(&held)
    }
    fn held_secret_in(&self, text: &str, session_id: &str) -> bool {
        self.server().is_some_and(|s| s.vault.scrubber.find(text, Some(session_id)).is_some())
    }
    fn memory_short(&self) -> BoxFut<bool> {
        let server = self.server();
        Box::pin(async move {
            let Some(s) = server else { return false };
            let block = api::db((*s).clone(), |db| Ok(crate::memory_guard::config::memory_guard_settings(&read_ai(db)?).block_free_gb))
                .await
                .unwrap_or(crate::memory_guard::config::DEFAULT_MEMORY_BLOCK_FREE_GB);
            let free = tokio::task::spawn_blocking(|| crate::metrics::read_system_commit().map(|c| c.free_mb)).await.ok().flatten();
            free.is_some_and(|mb| crate::memory_guard::config::below_free_gb(mb, block))
        })
    }
    fn one_shot(&self, provider_id: &str) -> Option<Arc<dyn OneShot>> {
        match provider_id { // provider-lint: allow(only Claude and Codex have a one-shot runner; any other provider gets no suggestion)
            "claude" => Some(Arc::new(ClaudeOneShot(self.0.clone()))),
            "codex" => Some(Arc::new(CodexOneShot(self.0.clone()))),
            _ => None,
        }
    }
}

fn gone() -> OneShotError {
    OneShotError { code: ErrorCode::ProviderUnavailable, message: "PPM is stopping".into() }
}

fn one_shot_dir(s: &Server) -> PathBuf {
    let cwd = s.home.join("one-shot");
    let _ = std::fs::create_dir_all(&cwd);
    cwd
}

struct ClaudeOneShot(Weak<Server>);

/// Claude's one-shot for PPM's other small jobs (learning's reviewer, `learn::one_shot`).
pub(crate) fn claude_one_shot(s: &Server) -> Arc<dyn OneShot> {
    Arc::new(ClaudeOneShot(s.weak.clone()))
}

impl OneShot for ClaudeOneShot {
    fn id(&self) -> &str {
        "claude"
    }
    fn complete(&self, r: OneShotRequest) -> BoxFut<Result<OneShotResult, OneShotError>> {
        let server = self.0.upgrade();
        Box::pin(async move {
            let s = (*server.ok_or_else(gone)?).clone();
            let account = crate::accounts::claude_one_shot_login(s.clone())
                .await
                .map_err(|message| OneShotError { code: ErrorCode::NoAccount, message })?;
            let login = crate::accounts::CliLogin { token: account.as_ref().map(|(_, token)| token.clone()), ..Default::default() };
            let request = json!({"model": r.model, "noThinking": true, "effort": "low", "system": r.system, "prompt": r.prompt, "timeoutMs": r.timeout_ms});
            let cli = crate::app_files::claude_cli();
            match crate::claude::one_shot_completion(Path::new(&cli), &one_shot_dir(&s), &login, &request).await {
                Ok(v) => {
                    if let Some((id, _)) = account {
                        crate::accounts::record_claude_success(s.clone(), id).await;
                    }
                    Ok(OneShotResult {
                        text: v["text"].as_str().unwrap_or("").to_owned(),
                        input_tokens: v["inputTokens"].as_u64().unwrap_or(0),
                        output_tokens: v["outputTokens"].as_u64().unwrap_or(0),
                        cost_usd: v.get("costUsd").and_then(Value::as_f64),
                    })
                }
                Err((message, problem)) => {
                    use crate::accounts::retry::Failure;
                    let code = match &problem {
                        Some(Failure::Auth) => ErrorCode::NoAccount,
                        Some(Failure::Limit(..)) => ErrorCode::RateLimited,
                        Some(Failure::Overloaded | Failure::Transient) => ErrorCode::ProviderUnavailable,
                        Some(Failure::LongContext) => ErrorCode::Other,
                        None => ErrorCode::Other,
                    };
                    if let (Some((id, _)), Some(failure)) = (account, problem) {
                        crate::accounts::record_claude_problem(s.clone(), id, failure).await;
                    }
                    Err(OneShotError { code, message })
                }
            }
        })
    }
    fn list_models(&self) -> BoxFut<Vec<Value>> {
        Box::pin(async { Vec::new() })
    }
}

struct CodexOneShot(Weak<Server>);

impl OneShot for CodexOneShot {
    fn id(&self) -> &str {
        "codex"
    }
    fn complete(&self, r: OneShotRequest) -> BoxFut<Result<OneShotResult, OneShotError>> {
        let server = self.0.upgrade();
        Box::pin(async move {
            let s = (*server.ok_or_else(gone)?).clone();
            let picked = crate::accounts::codex_one_shot_pick(s.clone(), None).await.map_err(|e| OneShotError {
                code: if e.code == "NO_ACCOUNT" { ErrorCode::NoAccount } else { ErrorCode::Other },
                message: e.message,
            })?;
            let cli = crate::codex::cli::cli().map_err(|e| OneShotError { code: ErrorCode::ProviderUnavailable, message: e.to_string() })?;
            let request = json!({"model": r.model, "system": r.system, "prompt": r.prompt, "timeoutMs": r.timeout_ms});
            let home = picked.as_ref().map(|(_, home)| PathBuf::from(home));
            let v = crate::codex::extension_completion_with_cli(&cli, &one_shot_dir(&s), home.as_deref(), &request)
                .await
                .map_err(|e| OneShotError { code: ErrorCode::Other, message: e.to_string() })?;
            Ok(OneShotResult {
                text: v["text"].as_str().unwrap_or("").to_owned(),
                input_tokens: v["inputTokens"].as_u64().unwrap_or(0),
                output_tokens: v["outputTokens"].as_u64().unwrap_or(0),
                cost_usd: None,
            })
        })
    }
    fn list_models(&self) -> BoxFut<Vec<Value>> {
        let server = self.0.upgrade();
        Box::pin(async move {
            let Some(s) = server else { return Vec::new() };
            let cwd = one_shot_dir(&s);
            crate::chat::codex_catalog::model_rows(&s, &cwd).await
        })
    }
}

/// Starts the service once and feeds it every chat's lifecycle events; a server with no chat engine starts none.
pub fn start(server: Server) {
    let Some(p) = ports::get() else { return };
    if server.suggestions.get().is_some() {
        return;
    }
    let store: Arc<dyn BudgetStore> = Arc::new(FileStore(budget_path(&server.home)));
    let now: Arc<dyn Fn() -> i64 + Send + Sync> = Arc::new(now_ms);
    let service = Service::new(
        Arc::new(LivePort(server.weak.clone())),
        Budget::new(store, now.clone()),
        now,
        Arc::new(|| uuid::Uuid::new_v4().to_string()),
    );
    server.suggestions.set(service.clone());
    let mut rx = p.lifecycle.subscribe();
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(ev) => service.on_lifecycle(&ev),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => log_warn!("suggestions", "missed {n} chat events"),
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
            }
        }
    });
}

pub fn routes() -> Router<Server> {
    Router::new().route("/api/settings/next-message-suggestions", get(get_settings).put(put_settings))
}

fn view(home: &Path, ai: &Value) -> Value {
    json!({"settings": Settings::of_ai(ai).to_json(), "spentTodayUsd": spent_today(home)})
}

/// The settings and what suggestions spent today.
async fn get_settings(State(s): State<Server>) -> api::Reply {
    let home = s.home.clone();
    api::db(s, move |db| Ok(api::ok(view(&home, &read_ai(db)?)))).await
}

/// Any subset of the settings; unknown fields are refused. Stored as the fields someone set, not resolved: a saved budget
/// must not write `enabled: false`, which the feature introduction would read as the user's answer to its question.
async fn put_settings(State(s): State<Server>, body: Bytes) -> api::Reply {
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let patch = validate_patch(&body).map_err(api::bad)?;
    let home = s.home.clone();
    api::db(s, move |db| {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut ai = read_ai(&tx)?;
        if !ai.is_object() {
            ai = json!({});
        }
        let mut stored = ai["next_message_suggestions"].as_object().cloned().unwrap_or_default();
        stored.extend(patch);
        ai["next_message_suggestions"] = Value::Object(stored);
        tx.execute("INSERT INTO settings(key,value) VALUES('ai',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value", [ai.to_string()])?;
        tx.commit()?;
        Ok(api::ok(view(&home, &ai)))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    async fn call(app: &Router, method: &str, body: &str) -> (u16, Value) {
        let req = Request::builder().method(method).uri("/api/settings/next-message-suggestions").header("content-type", "application/json").body(Body::from(body.to_owned())).unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        let status = res.status().as_u16();
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    #[tokio::test]
    async fn the_settings_route_stores_only_what_was_set_and_answers_resolved() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        let app = routes().with_state(server.clone());
        let (status, got) = call(&app, "GET", "").await;
        assert_eq!(status, 200);
        assert_eq!(got["data"]["settings"]["enabled"], false);
        assert_eq!(got["data"]["settings"]["model"], "claude-haiku-5-5");
        assert_eq!(got["data"]["spentTodayUsd"], 0.0);

        let (status, got) = call(&app, "PUT", r#"{"daily_budget_usd": 1}"#).await;
        assert_eq!(status, 200, "{got}");
        assert_eq!(got["data"]["settings"]["daily_budget_usd"], 1.0);
        let stored = crate::storage::open_known(&server.home, Some(server.db_id)).map(|db| read_ai(&db).unwrap()).unwrap();
        assert_eq!(stored["next_message_suggestions"], json!({"daily_budget_usd": 1}), "a saved budget writes no enabled: false");

        let (status, got) = call(&app, "PUT", r#"{"nope": true}"#).await;
        assert_eq!((status, got["error"].as_str()), (400, Some("Unknown setting: nope")));
        let (status, _) = call(&app, "PUT", "not json").await;
        assert_eq!(status, 400);
    }
}
