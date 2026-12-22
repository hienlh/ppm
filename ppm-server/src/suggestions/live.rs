//! The one live suggestion service, wired to the running server (TS `next-message-suggestions-runtime.ts`). The main
//! process starts it once; the chat socket hands it Claude's own suggestions, the greeting reads [`current`], the
//! Telegram bridge listens to its news.
use super::budget::{Budget, FileStore};
use super::pricing::ModelOption;
use super::service::{Deps, LiveFacts, Service};
use super::target::{OneShotError, OneShotInput, OneShotResult, Provider};
use super::Settings;
use crate::assistant::telegram::ports::{self, BoxFut};
use crate::{api, Server};
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

static SERVICE: Mutex<Option<Arc<Service>>> = Mutex::new(None);
static LISTENER: Mutex<Option<tokio::task::JoinHandle<()>>> = Mutex::new(None);

/// The running service, or `None` before the server started it (CLI, most tests).
pub(crate) fn service() -> Option<Arc<Service>> {
    SERVICE.lock().unwrap().clone()
}

/// TS `suggestionBudgetPath`.
pub(crate) fn budget_path(s: &Server) -> PathBuf {
    s.home.join("next-message-suggestions").join("budget.json")
}

fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

/// The `ai` settings row as stored (no defaults filled in).
fn stored_ai(db: &rusqlite::Connection) -> rusqlite::Result<Value> {
    let raw: Option<String> = db.query_row("SELECT value FROM settings WHERE key='ai'", [], |r| r.get(0)).optional()?;
    Ok(raw.and_then(|r| serde_json::from_str(&r).ok()).unwrap_or(Value::Null))
}

/// TS `suggestionSettings`.
pub(crate) async fn settings(s: &Server) -> Settings {
    api::db(s.clone(), |db| Ok(stored_ai(db)?)).await.map(|ai| super::from_ai(&ai)).unwrap_or_default()
}

/// TS `suggestionSettings` for code outside a request (the Telegram button); `None` when the database cannot be read.
pub(crate) fn settings_now(s: &Server) -> Option<Settings> {
    let db = crate::storage::open_known(&s.home, Some(s.db_id)).ok()?;
    stored_ai(&db).ok().map(|ai| super::from_ai(&ai))
}

/// TS `suggestionSpentToday`: what suggestions spent today, read from the store so it is right in any process.
pub(crate) fn spent_today(s: &Server) -> f64 {
    super::budget::spent_today_in(budget_path(s), now_ms())
}

/// Starts the service once; later calls return the running one.
pub(crate) fn start(s: Server) -> Arc<Service> {
    let mut slot = SERVICE.lock().unwrap();
    if let Some(running) = slot.as_ref() {
        return running.clone();
    }
    let budget = Budget::new(Box::new(FileStore(budget_path(&s))), now_ms());
    let svc = Service::new(Arc::new(LiveDeps(s)), budget);
    *slot = Some(svc.clone());
    drop(slot);
    if let Some(p) = ports::get() {
        let (svc, mut rx) = (svc.clone(), p.lifecycle.subscribe());
        *LISTENER.lock().unwrap() = Some(tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(event) => svc.on_event(&event).await,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                        log_warn!("suggestions", "missed {n} chat events");
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                }
            }
        }));
    }
    svc
}

/// The suggestion a (re)connecting browser should show, only while the chat is idle (TS `suggestionForGreeting`).
pub(crate) fn for_greeting(session_id: &str, idle: bool) -> Value {
    if !idle {
        return Value::Null;
    }
    let Some(s) = service().and_then(|svc| svc.current(session_id)) else { return Value::Null };
    let mut out = json!({"id": s.id});
    if let Some(turn) = s.turn_id {
        out["turnId"] = json!(turn);
    }
    out["text"] = json!(s.text);
    out
}

/// A `suggestion_feedback` message from a browser: `used` or `dismissed`.
pub(crate) fn feedback(msg: &Value) {
    let (Some(id), Some(action)) = (msg["id"].as_str(), msg["action"].as_str()) else { return };
    if matches!(action, "used" | "dismissed") {
        if let Some(svc) = service() {
            svc.feedback(id, action == "used");
        }
    }
}

/// Claude's own suggestion (`prompt_suggestion`) for a chat: only the service decides whether anyone sees it.
pub(crate) fn native(session_id: &str, text: &str) {
    #[cfg(test)]
    NATIVE_SEEN.lock().unwrap().push((session_id.to_owned(), text.to_owned()));
    if let Some(svc) = service() {
        svc.native_suggestion(session_id, text);
    }
}

/// Every Claude suggestion the chat socket handed over, by session, for the socket's tests.
#[cfg(test)]
pub(crate) static NATIVE_SEEN: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// Whether new Claude chat subprocesses start with Claude's own suggestions on (TS `claudeNativeSuggestionsOn`).
pub(crate) fn claude_native_on(ai: &Value) -> bool {
    let s = super::from_ai(ai);
    s.enabled && s.claude_native
}

/// The direct CLI's `initialize` request with Claude's own suggestions asked for when they are on (the SDK sends
/// `promptSuggestions` there from its options). The host reads only the request's hooks.
pub(crate) fn with_native_suggestions(mut init: Value, ai: &Value) -> Value {
    if claude_native_on(ai) {
        init["promptSuggestions"] = json!(true);
    }
    init
}

pub(crate) struct LiveDeps(pub(crate) Server);

impl Deps for LiveDeps {
    fn settings(&self) -> BoxFut<Settings> {
        let s = self.0.clone();
        Box::pin(async move { settings(&s).await })
    }
    fn live_state(&self, session_id: &str) -> Option<LiveFacts> {
        self.0.chats.suggestion_live(session_id).map(|(facts, _, _)| facts)
    }
    fn has_background_work(&self, session_id: &str) -> bool {
        self.0.chats.suggestion_live(session_id).is_some_and(|(_, background, _)| background)
    }
    fn session_facts(&self, session_id: &str) -> BoxFut<(bool, bool)> {
        let plan = self.0.chats.suggestion_live(session_id).and_then(|(_, _, mode)| mode).is_some_and(|m| m == "plan");
        let (s, id) = (self.0.clone(), session_id.to_owned());
        Box::pin(async move {
            let design = api::db(s, move |db| {
                Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM session_designs WHERE session_id=?1)", [&id], |r| r.get::<_, bool>(0))?)
            })
            .await
            .unwrap_or(false);
            (plan, design)
        })
    }
    fn provider(&self, id: &str) -> Option<Arc<dyn Provider>> {
        match id {
            "claude" => Some(Arc::new(ClaudeOneShot(self.0.clone()))),
            "codex" => Some(Arc::new(CodexOneShot(self.0.clone()))),
            // Cursor, Antigravity and the rest have no one-shot.
            _ => None,
        }
    }
    fn publish(&self, session_id: &str, event: Value) {
        self.0.chats.publish_unbuffered(session_id, event);
    }
    fn scrub(&self, text: &str, session_id: &str) -> String {
        // Vault values held for the chat first, then anything shaped like a secret, a home path or an email.
        crate::logs::redact::redact_log_text_keeping_chats(&self.0.vault.scrubber.scrub(text, Some(session_id)))
    }
    fn held_secret_in(&self, text: &str, session_id: &str) -> bool {
        self.0.vault.scrubber.find(text, Some(session_id)).is_some()
    }
    fn memory_short(&self) -> BoxFut<bool> {
        let s = self.0.clone();
        Box::pin(async move {
            let block = api::db(s, |db| Ok(stored_ai(db)?))
                .await
                .map(|ai| crate::memory_guard::config::memory_guard_settings(&ai).block_free_gb)
                .unwrap_or(crate::memory_guard::config::DEFAULT_MEMORY_BLOCK_FREE_GB);
            let free = tokio::task::spawn_blocking(|| crate::metrics::read_system_commit().map(|c| c.free_mb)).await.ok().flatten();
            free.is_some_and(|mb| crate::memory_guard::config::below_free_gb(mb, block))
        })
    }
    fn now(&self) -> i64 {
        now_ms()
    }
    fn new_id(&self) -> String {
        uuid::Uuid::new_v4().to_string()
    }
}

fn request(input: &OneShotInput) -> Value {
    json!({"model":input.model,"prompt":input.prompt,"system":input.system_prompt,"effort":input.effort,
        "noThinking":input.no_thinking,"timeoutMs":input.timeout_ms})
}

fn result_of(v: &Value) -> OneShotResult {
    OneShotResult {
        text: v["text"].as_str().unwrap_or("").to_owned(),
        input_tokens: v["inputTokens"].as_u64().unwrap_or(0),
        output_tokens: v["outputTokens"].as_u64().unwrap_or(0),
        cost_usd: v["costUsd"].as_f64(),
    }
}

/// Claude's one-shot as a provider, for PPM's other small jobs (ppm/154's reflector).
pub(crate) fn claude_one_shot(s: Server) -> Arc<dyn Provider> {
    Arc::new(ClaudeOneShot(s))
}

/// Claude's one-shot on the router's next account (TS `claudeCompleteOnce` with no `accountId`), the outcome recorded
/// against that account; an account problem is `NO_ACCOUNT` (sign-in) or `RATE_LIMITED` (any other), as TS classifies.
struct ClaudeOneShot(Server);

impl Provider for ClaudeOneShot {
    fn id(&self) -> &str {
        "claude"
    }
    fn has_one_shot(&self) -> bool {
        true
    }
    fn complete_once(&self, input: OneShotInput) -> BoxFut<Result<OneShotResult, OneShotError>> {
        let s = self.0.clone();
        Box::pin(async move {
            let cwd = s.home.join("one-shot");
            std::fs::create_dir_all(&cwd).map_err(|e| OneShotError::new("PROVIDER_ERROR", e.to_string()))?;
            // TS throws a plain error here (no code), which the suggestions report rather than bench.
            let account = crate::accounts::claude_one_shot_login(s.clone()).await.map_err(|e| OneShotError::new("PROVIDER_ERROR", e))?;
            let cli = std::env::var_os("PPM_RS_CLAUDE_CLI").unwrap_or_else(|| "claude".into());
            let login = crate::accounts::CliLogin { token: account.as_ref().map(|(_, t)| t.clone()), ..Default::default() };
            match crate::claude::one_shot_completion(std::path::Path::new(&cli), &cwd, &login, &request(&input)).await {
                Ok(v) => {
                    if let Some((id, _)) = account {
                        crate::accounts::record_claude_success(s, id).await;
                    }
                    Ok(result_of(&v))
                }
                Err((msg, problem)) => {
                    let code = match &problem {
                        Some(crate::accounts::retry::Failure::Auth) => "NO_ACCOUNT",
                        Some(_) => "RATE_LIMITED",
                        None if msg == "Claude took too long to answer" => "TIMEOUT",
                        None => "PROVIDER_ERROR",
                    };
                    if let (Some((id, _)), Some(failure)) = (account, problem) {
                        crate::accounts::record_claude_problem(s, id, failure).await;
                    }
                    Err(OneShotError::new(code, msg))
                }
            }
        })
    }
    fn list_models(&self) -> BoxFut<Result<Vec<ModelOption>, String>> {
        let home = self.0.home.clone();
        Box::pin(async move { Ok(crate::chat::claude_models::ids(&home).into_iter().map(|value| ModelOption { value, is_default: false }).collect()) })
    }
}

/// Codex's one-shot on the account TS `pickOneShotAccount("codex")` picks, in that account's home.
struct CodexOneShot(Server);

impl Provider for CodexOneShot {
    fn id(&self) -> &str {
        "codex"
    }
    fn has_one_shot(&self) -> bool {
        true
    }
    fn complete_once(&self, input: OneShotInput) -> BoxFut<Result<OneShotResult, OneShotError>> {
        let s = self.0.clone();
        Box::pin(async move {
            let cwd = s.home.join("one-shot");
            std::fs::create_dir_all(&cwd).map_err(|e| OneShotError::new("PROVIDER_ERROR", e.to_string()))?;
            let picked = crate::accounts::codex_one_shot_pick(s.clone(), None).await.map_err(|e| OneShotError::new(e.code, e.message))?;
            let cli = crate::codex::cli::cli().map_err(|e| OneShotError::new("PROVIDER_UNAVAILABLE", e.to_string()))?;
            let home = picked.as_ref().map(|(_, home)| std::path::Path::new(home));
            match crate::codex::extension_completion_with_cli(&cli, &cwd, home, &request(&input)).await {
                Ok(v) => Ok(result_of(&v)),
                Err(e) if e.to_string() == "Codex took too long to answer" => Err(OneShotError::new("TIMEOUT", e.to_string())),
                Err(e) => Err(OneShotError::new("PROVIDER_ERROR", e.to_string())),
            }
        })
    }
    fn list_models(&self) -> BoxFut<Result<Vec<ModelOption>, String>> {
        let s = self.0.clone();
        Box::pin(async move {
            let cwd = s.home.join("one-shot");
            let rows = tokio::time::timeout(std::time::Duration::from_secs(20), crate::chat::codex_catalog::model_rows(&s, &cwd))
                .await
                .unwrap_or_default();
            Ok(rows
                .iter()
                .filter_map(|r| r["value"].as_str().map(|v| ModelOption { value: v.to_owned(), is_default: r["isDefault"] == true }))
                .collect())
        })
    }
}


#[cfg(test)]
mod claude_models_tests {
    use super::*;

    /// The fallback's model list is the merged one: the table with 5.6 and a model the CLI reported.
    #[tokio::test]
    async fn the_suggestions_claude_fallback_lists_5_6_and_what_the_cli_reported() {
        let home = tempfile::tempdir().unwrap();
        crate::chat::claude_models::remember(home.path(), &json!([{"value": "claude-opus-5-7"}]));
        let models = ClaudeOneShot(crate::test_server(home.path())).list_models().await.unwrap();
        let ids: Vec<&str> = models.iter().map(|m| m.value.as_str()).collect();
        for id in ["claude-opus-5-6", "claude-sonnet-5-6", "claude-opus-5-7"] {
            assert!(ids.contains(&id), "{id}");
        }
        assert!(models.iter().all(|m| !m.is_default));
    }
}
