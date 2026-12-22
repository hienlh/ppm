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
use regex::Regex;
use serde_json::{json, Map, Value};
use std::future::Future;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::watch;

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

/// Kick off the initial Codex CLI probe + background retry ladder at server boot (non-blocking).
pub fn bootstrap_codex_probe(server: Server) {
    let mgr = codex_probe_manager();
    tokio::spawn(async move {
        let _ = mgr.probe_now(Some(persist_codex_cb(server))).await;
    });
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
        let rt = if row["id"].as_str() == Some("codex") { "codex" } else { "claude" }; // provider-lint: allow(TS design-settings.ts:104 a design chat runs on two skill runtimes only: a provider with its own skill list is codex's, any other Claude's)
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

const CODEX_PROBE_TIMEOUT: Duration = Duration::from_secs(30);
const CODEX_BACKOFF_SECS: [u64; 5] = [30, 60, 120, 300, 900];

#[derive(Clone, Debug, PartialEq, Eq)]
struct ProviderProbeStatus {
    id: &'static str,
    registered: bool,
    reason: Option<String>,
    attempts: u64,
    last_probe_at: chrono::DateTime<chrono::Utc>,
    next_probe_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl ProviderProbeStatus {
    fn to_json(&self) -> Value {
        let mut o = Map::new();
        o.insert("id".into(), json!(self.id));
        o.insert("registered".into(), json!(self.registered));
        if let Some(reason) = &self.reason {
            o.insert("reason".into(), json!(reason));
        }
        o.insert("attempts".into(), json!(self.attempts));
        o.insert("lastProbeAt".into(), json!(iso(self.last_probe_at)));
        if let Some(next) = self.next_probe_at {
            o.insert("nextProbeAt".into(), json!(iso(next)));
        }
        Value::Object(o)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ProbeOutcome {
    Ok,
    Failed { reason: String, retryable: bool },
}

type BoxFut<T> = Pin<Box<dyn Future<Output = T> + Send>>;
type ProbeRunner = dyn Fn() -> BoxFut<ProbeOutcome> + Send + Sync;
type OnRegistered = Arc<dyn Fn() -> BoxFut<Result<(), String>> + Send + Sync>;

/// The one line of a failed probe's stderr worth showing a user (`src/providers/provider-probe.ts`).
fn stderr_reason(stderr: &str) -> String {
    let lines: Vec<&str> = stderr
        .split('\n')
        .map(js_trim)
        .filter(|line| !line.is_empty())
        .collect();
    if let Some(err_line) = lines
        .iter()
        .find(|line| line.to_ascii_lowercase().starts_with("error:"))
    {
        return (*err_line).to_string();
    }
    lines.last().copied().unwrap_or("").to_string()
}

/// Redact credential patterns and cap to `max_units` UTF-16 code units (`codex-redact.ts`).
fn redact_truncate(input: &str, max_units: usize) -> String {
    static SK_RE: OnceLock<Regex> = OnceLock::new();
    static GH_RE: OnceLock<Regex> = OnceLock::new();
    static AWS_RE: OnceLock<Regex> = OnceLock::new();
    static JWT_RE: OnceLock<Regex> = OnceLock::new();
    static KV_RE: OnceLock<Regex> = OnceLock::new();

    let s = SK_RE
        .get_or_init(|| Regex::new(r"\bsk-[A-Za-z0-9_-]{16,}\b").expect("sk regex"))
        .replace_all(input, "sk-***");
    let s = GH_RE
        .get_or_init(|| Regex::new(r"\bgh[pousr]_[A-Za-z0-9]{20,}\b").expect("gh regex"))
        .replace_all(&s, "gh_***");
    let s = AWS_RE
        .get_or_init(|| Regex::new(r"\bAKIA[0-9A-Z]{16}\b").expect("aws regex"))
        .replace_all(&s, "AKIA***");
    let s = JWT_RE
        .get_or_init(|| {
            Regex::new(r"\beyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\b")
                .expect("jwt regex")
        })
        .replace_all(&s, "jwt-***");
    let text = KV_RE
        .get_or_init(|| {
            Regex::new(
                r#"(?i)(authorization|api[_-]?key|token|secret|password)(["'\s:=]{1,4})([A-Za-z0-9._\-]{12,})"#,
            )
            .expect("kv regex")
        })
        .replace_all(&s, "${1}${2}***");

    let total_units: usize = text.chars().map(char::len_utf16).sum();
    if total_units <= max_units {
        return text.into_owned();
    }
    let mut kept = String::new();
    let mut units = 0;
    for ch in text.chars() {
        let len = ch.len_utf16();
        if units + len > max_units {
            break;
        }
        kept.push(ch);
        units += len;
    }
    let truncated = total_units - units;
    format!("{kept}… [truncated {truncated} chars]")
}

fn codex_cli_command() -> std::io::Result<std::ffi::OsString> {
    crate::codex::cli::cli()
}

async fn run_codex_version_probe(cmd: &std::ffi::OsStr, timeout: Duration) -> ProbeOutcome {
    if cmd.is_empty() {
        return ProbeOutcome::Failed {
            reason: "codex CLI command is empty".into(),
            retryable: false,
        };
    }
    let display = cmd.to_string_lossy();
    let mut command = tokio::process::Command::new(cmd);
    command
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let child = match command.spawn() {
        Ok(child) => child,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let reason = if display == "codex" {
                "codex was not found on PATH".into()
            } else {
                format!("{display} was not found on PATH")
            };
            return ProbeOutcome::Failed {
                reason,
                retryable: true,
            };
        }
        Err(e) => {
            return ProbeOutcome::Failed {
                reason: redact_truncate(&e.to_string(), 200),
                retryable: true,
            };
        }
    };
    match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(Ok(out)) => {
            if out.status.success() {
                ProbeOutcome::Ok
            } else {
                let stderr = String::from_utf8_lossy(&out.stderr);
                let line = redact_truncate(&stderr_reason(&stderr), 200);
                let reason = if !line.is_empty() {
                    line
                } else {
                    match out.status.code() {
                        Some(code) => format!("`{display} --version` exited {code}"),
                        None => format!("`{display} --version` terminated by signal"),
                    }
                };
                ProbeOutcome::Failed {
                    reason,
                    retryable: true,
                }
            }
        }
        Ok(Err(e)) => ProbeOutcome::Failed {
            reason: redact_truncate(&e.to_string(), 200),
            retryable: true,
        },
        Err(_) => ProbeOutcome::Failed {
            reason: format!("`{display} --version` timed out after {}s", timeout.as_secs()),
            retryable: true,
        },
    }
}

#[derive(Default)]
struct ProbeInner {
    status: Option<ProviderProbeStatus>,
    in_flight: Option<watch::Receiver<Option<ProviderProbeStatus>>>,
    retry_timer: Option<tokio::task::AbortHandle>,
}

struct InFlightCleanup {
    inner: Arc<Mutex<ProbeInner>>,
    armed: bool,
}

impl Drop for InFlightCleanup {
    fn drop(&mut self) {
        if self.armed {
            self.inner.lock().unwrap().in_flight = None;
        }
    }
}

struct CodexProbeManager {
    inner: Arc<Mutex<ProbeInner>>,
    runner: Arc<ProbeRunner>,
    backoff: [Duration; 5],
}

impl Drop for CodexProbeManager {
    fn drop(&mut self) {
        if let Some(handle) = self.inner.lock().unwrap().retry_timer.take() {
            handle.abort();
        }
    }
}

impl CodexProbeManager {
    fn new(runner: Arc<ProbeRunner>, backoff: [Duration; 5]) -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::new(Mutex::new(ProbeInner::default())),
            runner,
            backoff,
        })
    }

    fn delay_for(&self, failed_attempts: u64) -> Duration {
        self.backoff[(failed_attempts.clamp(1, 5) - 1) as usize]
    }

    fn cached_status(&self) -> Option<ProviderProbeStatus> {
        self.inner.lock().unwrap().status.clone()
    }

    async fn current_or_probe(
        self: &Arc<Self>,
        on_registered: Option<OnRegistered>,
    ) -> ProviderProbeStatus {
        let existing = {
            let g = self.inner.lock().unwrap();
            if let Some(st) = g.status.clone() {
                return st;
            }
            g.in_flight.clone()
        };
        if let Some(rx) = existing {
            if let Some(st) = await_watch(rx).await {
                return st;
            }
        }
        self.probe_now(on_registered).await
    }

    fn probe_now(
        self: &Arc<Self>,
        on_registered: Option<OnRegistered>,
    ) -> BoxFut<ProviderProbeStatus> {
        let this = Arc::clone(self);
        Box::pin(async move {
            let mut rx = {
                let mut g = this.inner.lock().unwrap();
                if let Some(st) = g.status.clone().filter(|s| s.registered) {
                    return st;
                }
                if let Some(existing) = g.in_flight.clone() {
                    existing
                } else {
                    if let Some(timer) = g.retry_timer.take() {
                        timer.abort();
                    }
                    let (tx, rx) = watch::channel::<Option<ProviderProbeStatus>>(None);
                    g.in_flight = Some(rx.clone());
                    let attempts = g.status.as_ref().map_or(0, |s| s.attempts) + 1;
                    let mgr = Arc::clone(&this);
                    let runner = Arc::clone(&this.runner);
                    tokio::spawn(async move {
                        let mut cleanup = InFlightCleanup {
                            inner: Arc::clone(&mgr.inner),
                            armed: true,
                        };
                        let last_probe_at = chrono::Utc::now();
                        let outcome = match runner().await {
                            ProbeOutcome::Ok => {
                                if let Some(cb) = &on_registered {
                                    match cb().await {
                                        Ok(()) => ProbeOutcome::Ok,
                                        Err(e) => ProbeOutcome::Failed {
                                            reason: e,
                                            retryable: true,
                                        },
                                    }
                                } else {
                                    ProbeOutcome::Ok
                                }
                            }
                            failed => failed,
                        };
                        let status = match outcome {
                            ProbeOutcome::Ok => ProviderProbeStatus {
                                id: "codex",
                                registered: true,
                                reason: None,
                                attempts,
                                last_probe_at,
                                next_probe_at: None,
                            },
                            ProbeOutcome::Failed { reason, retryable } => {
                                // Compute nextProbeAt from scheduling/completion time (matching TS
                                // `scheduleCodexRetry`), not from `last_probe_at` before the probe ran.
                                let scheduled_at = chrono::Utc::now();
                                let delay = retryable.then(|| mgr.delay_for(attempts));
                                let next_probe_at = delay.and_then(|d| {
                                    chrono::Duration::from_std(d)
                                        .ok()
                                        .map(|cd| scheduled_at + cd)
                                });
                                ProviderProbeStatus {
                                    id: "codex",
                                    registered: false,
                                    reason: Some(reason),
                                    attempts,
                                    last_probe_at,
                                    next_probe_at,
                                }
                            }
                        };
                        {
                            let mut g = mgr.inner.lock().unwrap();
                            g.status = Some(status.clone());
                            g.in_flight = None;
                            cleanup.armed = false;
                            if !status.registered && status.next_probe_at.is_some() {
                                let delay = mgr.delay_for(attempts);
                                let weak = Arc::downgrade(&mgr);
                                let cb_next = on_registered.clone();
                                let timer = tokio::spawn(async move {
                                    tokio::time::sleep(delay).await;
                                    if let Some(strong) = weak.upgrade() {
                                        let _ = strong.probe_now(cb_next).await;
                                    }
                                });
                                if let Some(prev) = g.retry_timer.replace(timer.abort_handle()) {
                                    prev.abort();
                                }
                            }
                        }
                        let _ = tx.send(Some(status));
                    });
                    rx
                }
            };
            if let Some(st) = await_watch(rx.clone()).await {
                return st;
            }
            // Fallback only if the background task panicked before sending.
            let _ = rx.changed().await;
            this.cached_status().unwrap_or_else(|| ProviderProbeStatus {
                id: "codex",
                registered: false,
                reason: Some("Codex probe aborted".into()),
                attempts: 1,
                last_probe_at: chrono::Utc::now(),
                next_probe_at: None,
            })
        })
    }
}

async fn await_watch(mut rx: watch::Receiver<Option<ProviderProbeStatus>>) -> Option<ProviderProbeStatus> {
    if let Some(st) = rx.borrow().clone() {
        return Some(st);
    }
    while rx.changed().await.is_ok() {
        if let Some(st) = rx.borrow().clone() {
            return Some(st);
        }
    }
    None
}

fn codex_probe_manager() -> Arc<CodexProbeManager> {
    static MANAGER: OnceLock<Arc<CodexProbeManager>> = OnceLock::new();
    Arc::clone(MANAGER.get_or_init(|| {
        let runner: Arc<ProbeRunner> = Arc::new(|| {
            Box::pin(async move {
                match codex_cli_command() {
                    Ok(cmd) => run_codex_version_probe(&cmd, CODEX_PROBE_TIMEOUT).await,
                    Err(e) => ProbeOutcome::Failed { reason: e.to_string(), retryable: true },
                }
            })
        });
        CodexProbeManager::new(runner, CODEX_BACKOFF_SECS.map(Duration::from_secs))
    }))
}

fn merge_json(base: &mut Value, patch: &Value) {
    if let (Some(base), Some(patch)) = (base.as_object_mut(), patch.as_object()) {
        for (key, value) in patch {
            merge_json(base.entry(key).or_insert(Value::Null), value);
        }
    } else {
        *base = patch.clone();
    }
}

/// Persist `ai.providers.codex` once Codex registers, only if absent (`ensureCodexConfigEntry`).
/// Preserves TS `bootstrapProviders` key order (`claude`, `cursor`, `antigravity`, `codex`) so
/// `GET /api/settings/ai` keeps `providers` in the exact registration order.
pub(crate) fn ensure_codex_config_entry_db(
    c: &mut rusqlite::Connection,
    has_cursor: bool,
    has_antigravity: bool,
) -> rusqlite::Result<bool> {
    use rusqlite::OptionalExtension;
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let mut ai = json!({
        "default_provider": "claude",
        "new_chat_provider_mode": "follow-focus",
        "share_provider_context": true,
        "providers": {
            "claude": {
                "type": "agent-sdk",
                "model": "claude-opus-5-5",
                "effort": "high",
                "max_turns": 1000,
                "permission_mode": "acceptEdits",
                "inherit_claude_mcp": true
            }
        },
        "session_collab": {
            "askBeforeCreate": true,
            "maxDepth": 3,
            "maxAutoMessagesPerPair": 20,
            "maxRunningSpawned": 5,
            "waitTimeoutMinutes": 10
        }
    });
    if let Some(raw) = tx
        .query_row("SELECT value FROM settings WHERE key='ai'", [], |r| r.get::<_, String>(0))
        .optional()?
    {
        if let Ok(parsed) = serde_json::from_str::<Value>(&raw) {
            merge_json(&mut ai, &parsed);
        }
    }
    if !ai["providers"]["codex"].is_null() {
        return Ok(false);
    }
    if has_cursor && ai["providers"]["cursor"].is_null() {
        ai["providers"]["cursor"] = json!({
            "type": "cli",
            "cli_command": "cursor-agent",
            "permission_mode": "bypassPermissions"
        });
    }
    if has_antigravity && ai["providers"]["antigravity"].is_null() {
        ai["providers"]["antigravity"] = json!({
            "type": "cli",
            "cli_command": "agy",
            "permission_mode": "bypassPermissions"
        });
    }
    ai["providers"]["codex"] = json!({
        "type": "cli",
        "cli_command": "codex",
        "permission_mode": "bypassPermissions"
    });
    tx.execute(
        "INSERT INTO settings(key, value) VALUES('ai', ?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        [ai.to_string()],
    )?;
    tx.commit()?;
    Ok(true)
}

fn persist_codex_cb(server: Server) -> OnRegistered {
    Arc::new(move || {
        let s = server.clone();
        Box::pin(async move {
            let has_cursor = crate::cursor::is_available();
            let has_antigravity = crate::antigravity::connection::is_available(None);
            db(s, move |c| Ok(ensure_codex_config_entry_db(c, has_cursor, has_antigravity)?))
                .await
                .map(|_| ())
                .map_err(|f| f.1)
        })
    })
}

fn codex_registered() -> bool {
    if let Some(st) = codex_probe_manager().cached_status() {
        return st.registered;
    }
    crate::chat::prepare::available()
        .as_array()
        .is_some_and(|rows| rows.iter().any(|r| r["id"] == "codex"))
}

fn iso(at: chrono::DateTime<chrono::Utc>) -> String {
    at.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

async fn status(State(s): State<Server>) -> Reply {
    let st = codex_probe_manager()
        .current_or_probe(Some(persist_codex_cb(s)))
        .await;
    Ok(ok(json!([st.to_json()])))
}

async fn probe(State(s): State<Server>, Path(id): Path<String>) -> Reply {
    if id != "codex" {
        return Err(bad(format!("Provider \"{id}\" has no retryable probe")));
    }
    let st = codex_probe_manager()
        .probe_now(Some(persist_codex_cb(s)))
        .await;
    Ok(ok(st.to_json()))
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
    model_list(&s, &id).await
}

/// The models of a registered provider (the Settings → AI Provider model picker).
async fn model_list(s: &Server, id: &str) -> Reply {
    if id == "claude" {
        return Ok(ok(json!(crate::chat::claude_models::list(&s.home))));
    }
    if id == "cursor" {
        return Ok(ok(json!(crate::cursor::list_models().await)));
    }
    if id == "antigravity" {
        return Ok(ok(json!(crate::antigravity::models::fetch_models_live(s, None).await)));
    }
    if id == "codex" {
        // TS `CodexProvider.loadModels` starts its app-server in `process.cwd()`; no project is involved here.
        let cwd = std::env::current_dir().unwrap_or_else(|_| s.home.to_path_buf());
        return Ok(ok(json!(crate::chat::codex_catalog::model_rows(s, &cwd).await)));
    }
    if id == "codex" {
        return Ok(ok(json!(codex_models(&s).await)));
    }
    Ok(ok(json!([])))
}

/// The Codex models Settings offers (the PPM Assistant's Codex model among them). No project here: the list is read
/// where the server runs (TS `listModels`, `process.cwd()`) and shares the chat picker's five-minute cache, which is
/// one list for the whole server.
async fn codex_models(s: &Server) -> Vec<Value> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| s.home.to_path_buf());
    crate::chat::codex_catalog::model_rows(s, &cwd).await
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// p123: Settings → AI Provider → Codex → Model showed only "Auto (default)" because this route answered `[]` for
    /// Codex, while the chat's model chip (`/api/project/<p>/chat/providers/codex/models`) listed the models. Both read
    /// the one cached `model/list` result (TS `CodexProvider.listModels`).
    #[tokio::test]
    async fn settings_lists_the_codex_models_the_chat_model_chip_lists() {
        use crate::chat::codex_catalog::Loaded;
        let home = tempfile::tempdir().unwrap();
        let s = crate::test_server(home.path());
        let rows = vec![
            json!({"value": "gpt-6.2-sol", "label": "GPT-6.2-Sol", "isDefault": true}),
            json!({"value": "gpt-6.2-astra", "label": "GPT-6.2-Astra"}),
        ];
        let seeded = rows.clone();
        s.codex_models.list(move || async move { Loaded::Read(seeded) }).await;

        let reply = model_list(&s, "codex").await.unwrap();
        assert_eq!(reply.0["data"], json!(rows));
    }

    /// ppm/235: the Claude model picker lists the 5.6 models from the table and, after a CLI has started, what it reported.
    #[tokio::test]
    async fn settings_lists_claude_5_6_and_the_models_the_cli_reported() {
        let home = tempfile::tempdir().unwrap();
        let s = crate::test_server(home.path());
        let ids = |reply: &Reply| -> Vec<String> { reply.as_ref().unwrap().0["data"].as_array().unwrap().iter().map(|m| m["value"].as_str().unwrap().to_owned()).collect() };
        let before = ids(&model_list(&s, "claude").await);
        assert!(before.contains(&"claude-opus-5-6".to_owned()) && before.contains(&"claude-sonnet-5-6".to_owned()));
        assert!(!before.contains(&"claude-opus-5-7".to_owned()));
        crate::chat::claude_models::remember(&s.home, &json!([{"value": "claude-opus-5-7", "displayName": "Opus 5.7", "supportedEffortLevels": ["low", "high"]}]));
        let after = model_list(&s, "claude").await.unwrap().0["data"].clone();
        let row = after.as_array().unwrap().iter().find(|m| m["value"] == "claude-opus-5-7").unwrap();
        assert_eq!(*row, json!({"value": "claude-opus-5-7", "label": "Opus 5.7", "supportedEfforts": ["low", "high"]}));
    }

    #[test]
    fn stderr_reason_picks_error_line_or_last_and_redacts_secrets() {
        let stderr = "Resolving dependencies\nResolved [6]\nerror: ConnectionRefused api_key=sk-1234567890abcdefghij\nstack trace\n";
        let picked = stderr_reason(stderr);
        assert_eq!(
            picked,
            "error: ConnectionRefused api_key=sk-1234567890abcdefghij"
        );
        let redacted = redact_truncate(&picked, 200);
        assert_eq!(redacted, "error: ConnectionRefused api_key=sk-***");

        assert_eq!(stderr_reason("first line\n  last non-empty  \n\n"), "last non-empty");
        assert_eq!(stderr_reason("   \n\n"), "");

        let long = "a".repeat(250);
        assert_eq!(
            redact_truncate(&long, 200),
            format!("{}… [truncated 50 chars]", "a".repeat(200))
        );
    }

    /// Settings → PPM Assistant → Codex model lists what the chat picker lists, from the same cache, instead of nothing.
    #[tokio::test]
    async fn settings_offers_the_codex_models_the_chat_picker_has() {
        use crate::chat::codex_catalog::Loaded;
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        let rows = vec![json!({"value": "gpt-6.1-sol", "label": "GPT-6.1-Sol", "isDefault": true, "supportedEfforts": ["low", "medium", "high", "xhigh", "max"]})];
        let seeded = rows.clone();
        s.codex_models.list(move || async move { Loaded::Read(seeded) }).await;
        assert_eq!(codex_models(&s).await, rows);
    }

    #[tokio::test]
    async fn codex_probe_dedupes_in_flight_retries_on_backoff_and_stays_sticky_once_registered() {
        let calls = Arc::new(AtomicUsize::new(0));
        let registered_cb_calls = Arc::new(AtomicUsize::new(0));
        let (gate_tx, gate_rx) = watch::channel(false);
        let calls_r = Arc::clone(&calls);
        let runner: Arc<ProbeRunner> = Arc::new(move || {
            let n = calls_r.fetch_add(1, Ordering::SeqCst) + 1;
            let mut rx = gate_rx.clone();
            Box::pin(async move {
                if n == 1 {
                    let _ = rx.wait_for(|v| *v).await;
                    ProbeOutcome::Failed {
                        reason: "error: offline".into(),
                        retryable: true,
                    }
                } else {
                    ProbeOutcome::Ok
                }
            })
        });
        let cb_calls = Arc::clone(&registered_cb_calls);
        let cb: OnRegistered = Arc::new(move || {
            let c = Arc::clone(&cb_calls);
            Box::pin(async move {
                c.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        });

        let mgr = CodexProbeManager::new(
            runner,
            [
                Duration::from_millis(60),
                Duration::from_millis(120),
                Duration::from_millis(240),
                Duration::from_millis(480),
                Duration::from_millis(960),
            ],
        );

        // Two concurrent probes share one execution and increment attempts only once.
        let m1 = Arc::clone(&mgr);
        let m2 = Arc::clone(&mgr);
        let c1 = Arc::clone(&cb);
        let c2 = Arc::clone(&cb);
        let t1 = tokio::spawn(async move { m1.probe_now(Some(c1)).await });
        let t2 = tokio::spawn(async move { m2.probe_now(Some(c2)).await });
        tokio::time::sleep(Duration::from_millis(20)).await;
        let _ = gate_tx.send(true);
        let (r1, r2) = (t1.await.unwrap(), t2.await.unwrap());
        assert_eq!(r1.attempts, 1);
        assert_eq!(r2.attempts, 1);
        assert!(!r1.registered);
        assert_eq!(r1.reason.as_deref(), Some("error: offline"));
        assert!(r1.next_probe_at.is_some());
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Background retry timer fires after 60ms and registers Codex automatically.
        tokio::time::sleep(Duration::from_millis(120)).await;
        let st = mgr.current_or_probe(Some(Arc::clone(&cb))).await;
        assert!(st.registered, "expected background retry to register codex: {st:?}");
        assert_eq!(st.attempts, 2);
        assert!(st.reason.is_none());
        assert!(st.next_probe_at.is_none());
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(registered_cb_calls.load(Ordering::SeqCst), 1);

        // Once registered, subsequent probes return cached status without re-probing.
        let again = mgr.probe_now(Some(Arc::clone(&cb))).await;
        assert_eq!(again, st);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(registered_cb_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn non_retryable_failure_omits_next_probe_at_and_arms_no_timer() {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_r = Arc::clone(&calls);
        let runner: Arc<ProbeRunner> = Arc::new(move || {
            calls_r.fetch_add(1, Ordering::SeqCst);
            Box::pin(async {
                ProbeOutcome::Failed {
                    reason: "host unsupported".into(),
                    retryable: false,
                }
            })
        });
        let mgr = CodexProbeManager::new(runner, [Duration::from_millis(30); 5]);
        let st = mgr.probe_now(None).await;
        assert!(!st.registered);
        assert!(st.next_probe_at.is_none());
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn real_subprocess_probe_parses_version_stderr_and_timeout() {
        let dir = tempfile::tempdir().unwrap();

        let ok_bin = dir.path().join("codex-ok");
        crate::test_fake_script::write_fake_script(&ok_bin, &"#!/bin/sh\necho 'codex 0.1.0'\nexit 0\n");
        assert_eq!(
            run_codex_version_probe(ok_bin.as_os_str(), Duration::from_secs(5)).await,
            ProbeOutcome::Ok
        );

        let err_bin = dir.path().join("codex-err");
        crate::test_fake_script::write_fake_script(&err_bin, &"#!/bin/sh\necho 'Resolving...' >&2\necho 'error: ConnectionRefused token=abcdefghijkl1234' >&2\nexit 1\n");
        assert_eq!(
            run_codex_version_probe(err_bin.as_os_str(), Duration::from_secs(5)).await,
            ProbeOutcome::Failed {
                reason: "error: ConnectionRefused token=***".into(),
                retryable: true,
            }
        );

        let slow_bin = dir.path().join("codex-slow");
        crate::test_fake_script::write_fake_script(&slow_bin, &"#!/bin/sh\nexec sleep 10\n");
        match run_codex_version_probe(slow_bin.as_os_str(), Duration::from_millis(100)).await {
            ProbeOutcome::Failed { reason, retryable } => {
                assert!(retryable);
                assert!(reason.contains("timed out"), "unexpected reason: {reason}");
            }
            other => panic!("expected timeout failure, got {other:?}"),
        }
    }

    #[test]
    fn ensure_codex_config_entry_inserts_only_when_absent() {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute("CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL)", [])
            .unwrap();
        assert!(ensure_codex_config_entry_db(&mut conn, false, true).unwrap());
        let raw: String = conn
            .query_row("SELECT value FROM settings WHERE key='ai'", [], |r| r.get(0))
            .unwrap();
        let val: Value = serde_json::from_str(&raw).unwrap();
        let keys: Vec<&str> = val["providers"].as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(keys, vec!["claude", "antigravity", "codex"]);
        assert_eq!(val["providers"]["codex"]["type"], "cli");
        assert_eq!(val["providers"]["codex"]["cli_command"], "codex");
        assert_eq!(val["providers"]["codex"]["permission_mode"], "bypassPermissions");
        assert!(val["providers"]["codex"].get("model").is_none());

        // Customizing codex config (e.g. different permission_mode, no model) is preserved.
        let mut custom = val.clone();
        custom["providers"]["codex"]["permission_mode"] = json!("default");
        conn.execute(
            "UPDATE settings SET value=?1 WHERE key='ai'",
            [custom.to_string()],
        )
        .unwrap();
        assert!(!ensure_codex_config_entry_db(&mut conn, true, true).unwrap());
        let after: String = conn
            .query_row("SELECT value FROM settings WHERE key='ai'", [], |r| r.get(0))
            .unwrap();
        let after_val: Value = serde_json::from_str(&after).unwrap();
        assert_eq!(after_val["providers"]["codex"]["permission_mode"], "default");
    }

    #[tokio::test]
    async fn slow_failed_probe_schedules_next_probe_at_from_completion_time() {
        let runner: Arc<ProbeRunner> = Arc::new(|| {
            Box::pin(async {
                tokio::time::sleep(Duration::from_millis(120)).await;
                ProbeOutcome::Failed {
                    reason: "timed out".into(),
                    retryable: true,
                }
            })
        });
        let backoff = Duration::from_millis(200);
        let mgr = CodexProbeManager::new(runner, [backoff; 5]);
        let st = mgr.probe_now(None).await;
        let finished = chrono::Utc::now();
        assert!(!st.registered);
        let next = st.next_probe_at.expect("retryable failure must set nextProbeAt");
        let since_start_ms = (next - st.last_probe_at).num_milliseconds();
        assert!(
            since_start_ms >= 300,
            "expected nextProbeAt >= lastProbeAt + 120ms probe + 200ms backoff (~320ms), got {since_start_ms}ms"
        );
        let from_finish_ms = (next - finished).num_milliseconds();
        assert!(
            (150..=250).contains(&from_finish_ms),
            "expected nextProbeAt ~200ms after completion, got {from_finish_ms}ms"
        );
    }

    #[tokio::test]
    async fn failed_codex_persistence_stays_retryable_and_recovers_on_retry() {
        let probe_calls = Arc::new(AtomicUsize::new(0));
        let persist_calls = Arc::new(AtomicUsize::new(0));
        let pc = Arc::clone(&probe_calls);
        let runner: Arc<ProbeRunner> = Arc::new(move || {
            pc.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { ProbeOutcome::Ok })
        });
        let dbc = Arc::clone(&persist_calls);
        let cb: OnRegistered = Arc::new(move || {
            let n = dbc.fetch_add(1, Ordering::SeqCst) + 1;
            Box::pin(async move {
                if n == 1 {
                    Err("database is locked".into())
                } else {
                    Ok(())
                }
            })
        });
        let mgr = CodexProbeManager::new(runner, [Duration::from_millis(60); 5]);

        // Attempt 1: CLI probe succeeds, but DB persistence fails -> retryable failure, NOT registered.
        let first = mgr.probe_now(Some(Arc::clone(&cb))).await;
        assert!(!first.registered, "DB error must prevent caching registered=true");
        assert_eq!(first.attempts, 1);
        assert_eq!(first.reason.as_deref(), Some("database is locked"));
        assert!(first.next_probe_at.is_some());
        assert_eq!(probe_calls.load(Ordering::SeqCst), 1);
        assert_eq!(persist_calls.load(Ordering::SeqCst), 1);

        // Background retry fires after 60ms, persistence succeeds -> now registered and sticky.
        tokio::time::sleep(Duration::from_millis(130)).await;
        let second = mgr.current_or_probe(Some(Arc::clone(&cb))).await;
        assert!(second.registered, "expected recovery after retry: {second:?}");
        assert_eq!(second.attempts, 2);
        assert!(second.reason.is_none());
        assert!(second.next_probe_at.is_none());
        assert_eq!(probe_calls.load(Ordering::SeqCst), 2);
        assert_eq!(persist_calls.load(Ordering::SeqCst), 2);

        // Sticky once persisted cleanly.
        let third = mgr.probe_now(Some(Arc::clone(&cb))).await;
        assert_eq!(third, second);
        assert_eq!(probe_calls.load(Ordering::SeqCst), 2);
        assert_eq!(persist_calls.load(Ordering::SeqCst), 2);
    }
}
