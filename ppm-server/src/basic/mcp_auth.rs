//! MCP sign-in (OAuth) for servers that report `needs-auth`.
//!
//! Each sign-in holds one prompt-less Claude process (the CLI's control channel) open: the CLI keeps the OAuth listener and the
//! pending state, this module only asks it questions (`mcp_status`, `mcp_authenticate`, `mcp_oauth_callback_url`, `mcp_reconnect`)
//! and keeps what the page needs to show. Everything is behind the login except the redirect target, which can only finish a flow an
//! authenticated user started: it matches the redirect's single-use `state` to a waiting flow.
use super::{json_body, not_found};
use crate::api::{db, ok, project_path, Failure};
use crate::claude::Connection;
use crate::Server;
use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::watch;

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/mcp-auth/status", get(status))
        .route("/api/mcp-auth/start", post(start))
        .route("/api/mcp-auth/flows/{id}", get(flow).delete(cancel))
        .route("/api/mcp-auth/flows/{id}/callback", post(submit))
        .route("/api/mcp-auth/flows/{id}/confirm", post(confirm))
}

const CALLBACK_PATH: &str = "/api/mcp-auth/callback";
const FLOW_TTL: Duration = Duration::from_secs(600);
const POLL: Duration = Duration::from_secs(2);
const RETENTION: Duration = Duration::from_secs(300);
const START_TIMEOUT: Duration = Duration::from_secs(60);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(45);
const STATUS_CACHE: Duration = Duration::from_secs(300);
const STATUS_SETTLE: Duration = Duration::from_secs(5);
const STATUS_READ: Duration = Duration::from_secs(30);

// ---- the CLI's control channel

type Control = Arc<tokio::sync::Mutex<Option<Connection>>>;

fn cli() -> std::ffi::OsString {
    std::env::var_os("PPM_RS_CLAUDE_CLI").unwrap_or_else(|| "claude".into())
}

fn home_dir() -> String {
    std::env::var("HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| crate::platform::user_home_dir().map(|p| p.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "/root".into())
}

/// Exact port of `validateMcpConfig` (`src/types/mcp.ts`).
fn validate_mcp_config(config: &Value) -> Vec<String> {
    let Some(obj) = config.as_object() else {
        return vec!["Config must be an object".into()];
    };
    let kind = match obj.get("type") {
        None | Some(Value::Null) => Some("stdio"),
        Some(Value::String(s)) => Some(s.as_str()),
        Some(_) => None,
    };
    let mut errors = Vec::new();
    match kind {
        Some("stdio") => {
            if !obj
                .get("command")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
            {
                errors.push("command is required for stdio".into());
            }
        }
        Some(t @ ("http" | "sse")) => {
            let url = obj
                .get("url")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            if url.is_none() {
                errors.push(format!("url is required for {t}"));
            }
            if let Some(u) = url {
                let ok_http = u
                    .strip_prefix("http://")
                    .or_else(|| u.strip_prefix("https://"))
                    .is_some_and(|rest| {
                        rest.chars()
                            .next()
                            .is_some_and(|ch| !matches!(ch, '\n' | '\r' | '\u{2028}' | '\u{2029}'))
                    });
                if !ok_http {
                    errors.push("url must be HTTP(S)".into());
                }
            }
        }
        _ => {
            errors.push("type must be stdio, http, or sse".into());
        }
    }
    errors
}

fn merge_mcp_servers(
    claude_json: Option<&Value>,
    cwd: &str,
    inherit_claude_mcp: bool,
    ppm_rows: &[(String, String)],
) -> Value {
    let mut out = serde_json::Map::new();
    if inherit_claude_mcp {
        if let Some(data) = claude_json {
            let normal = |p: &str| p.replace('\\', "/").trim_end_matches('/').to_string();
            let mut add = |servers: &Value| {
                for (name, cfg) in servers.as_object().into_iter().flatten() {
                    if validate_mcp_config(cfg).is_empty() {
                        out.insert(name.clone(), cfg.clone());
                    }
                }
            };
            add(&data["mcpServers"]);
            if let Some(projects) = data["projects"].as_object() {
                if let Some((_, project)) = projects.iter().find(|(key, _)| normal(key) == normal(cwd)) {
                    add(&project["mcpServers"]);
                }
            }
        }
    }
    for (name, config) in ppm_rows {
        if let Ok(cfg) = serde_json::from_str::<Value>(config) {
            out.insert(name.clone(), cfg);
        }
    }
    Value::Object(out)
}

/// The servers a chat in `cwd` would be given: those Claude Code keeps in `~/.claude.json` (when
/// `ai.providers.claude.inherit_claude_mcp !== false`, user scope + matching project), and over
/// them PPM's own (Settings → MCP), which win on a name. The CLI sees them all as `dynamic`.
pub(crate) async fn servers_for(s: &Server, cwd: &str) -> Value {
    let (inherit, rows) = db(s.clone(), |c| {
        use rusqlite::OptionalExtension;
        let ai_raw: Option<String> = c
            .query_row("SELECT value FROM settings WHERE key='ai'", [], |r| r.get(0))
            .optional()?;
        let inherit = ai_raw
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
            .and_then(|v| v["providers"]["claude"]["inherit_claude_mcp"].as_bool())
            .unwrap_or(true);
        let mut stmt = c.prepare("SELECT name, config FROM mcp_servers ORDER BY name")?;
        let rows: Vec<(String, String)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        Ok((inherit, rows))
    })
    .await
    .unwrap_or_else(|_| (true, Vec::new()));

    let claude_json = if inherit {
        let path = std::path::PathBuf::from(home_dir()).join(".claude.json");
        std::fs::read_to_string(path)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
    } else {
        None
    };
    merge_mcp_servers(claude_json.as_ref(), cwd, inherit, &rows)
}

async fn open_control(s: &Server, cwd: &str) -> Result<Control, String> {
    let servers = servers_for(s, cwd).await;
    if crate::chat::sdk_host::enabled() {
        // TS `openMcpControlQuery`: the SDK writes the servers to a file of its own (the host, §5).
        let ai = db(s.clone(), |c| {
            use rusqlite::OptionalExtension;
            let raw: Option<String> = c.query_row("SELECT value FROM settings WHERE key='ai'", [], |r| r.get(0)).optional()?;
            Ok(raw.and_then(|r| serde_json::from_str::<Value>(&r).ok()).unwrap_or_else(|| json!({})))
        })
        .await
        .unwrap_or_else(|_| json!({}));
        let options = crate::chat::sdk_host::mcp_control_options(s, &ai, &cli(), cwd, &servers);
        let mut conn = crate::chat::sdk_host::open_prompt_less(options).await.map_err(|e| e.to_string())?;
        return match tokio::time::timeout(Duration::from_secs(30), conn.initialize()).await {
            Ok(Ok(_)) => Ok(Arc::new(tokio::sync::Mutex::new(Some(conn)))),
            Ok(Err(e)) => Err(e.to_string()),
            Err(_) => Err("Claude did not start".into()),
        };
    }
    let mut file = tempfile::NamedTempFile::new_in(&*s.home).map_err(|e| e.to_string())?;
    serde_json::to_writer(&mut file, &json!({"mcpServers": servers})).map_err(|e| e.to_string())?;
    let path = file.path().to_string_lossy().into_owned();
    let mut conn = Connection::spawn(cli().as_ref(), std::path::Path::new(cwd), &Default::default(), &["--setting-sources", "user,project", "--max-turns", "1", "--no-session-persistence", "--mcp-config", &path]).map_err(|e| e.to_string())?;
    let started = tokio::time::timeout(Duration::from_secs(30), conn.initialize()).await;
    // The CLI keeps the configuration in memory once it has answered its first request.
    drop(file);
    match started {
        Ok(Ok(_)) => Ok(Arc::new(tokio::sync::Mutex::new(Some(conn)))),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err("Claude did not start".into()),
    }
}

/// One control request and its answer; frames that are not the answer are skipped. The reference rejects with the CLI's own text.
async fn request(control: &Control, request: Value) -> Result<Value, String> {
    let mut guard = control.lock().await;
    let conn = guard.as_mut().ok_or("The control channel is closed")?;
    let id = uuid::Uuid::new_v4().to_string();
    conn.send(&json!({"type": "control_request", "request_id": id, "request": request})).await.map_err(|e| e.to_string())?;
    loop {
        let frame = conn.receive().await.map_err(|e| e.to_string())?;
        match frame["type"].as_str() {
            Some("control_response") if frame["response"]["request_id"] == id => {
                return if frame["response"]["subtype"] == "success" { Ok(frame["response"]["response"].clone()) } else { Err(frame["response"]["error"].as_str().unwrap_or("Control request failed").to_string()) };
            }
            Some("control_request") => {
                let _ = conn.send(&json!({"type": "control_response", "response": {"request_id": frame["request_id"], "subtype": "error", "error": "Unsupported control request"}})).await;
            }
            _ => {}
        }
    }
}

async fn timed(control: &Control, what: Value, limit: Duration, on_timeout: String) -> Result<Value, String> {
    match tokio::time::timeout(limit, request(control, what)).await {
        Ok(answer) => answer,
        Err(_) => Err(on_timeout),
    }
}

fn close(control: Control) {
    tokio::spawn(async move {
        if let Some(conn) = control.lock().await.take() {
            let _ = conn.cancel().await;
        }
    });
}

async fn server_states(control: &Control, limit: Duration) -> Result<Vec<Value>, String> {
    let all = timed(control, json!({"subtype": "mcp_status"}), limit, "Claude did not report MCP status".into()).await?;
    Ok(all["mcpServers"].as_array().cloned().unwrap_or_default())
}

// ---- status of every server

type StatusResult = Result<Vec<Value>, String>;
type StatusWaiter = watch::Receiver<Option<StatusResult>>;

struct InFlightGuard {
    in_flight: Arc<Mutex<HashMap<String, StatusWaiter>>>,
    cwd: String,
    armed: bool,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if self.armed {
            self.in_flight.lock().unwrap().remove(&self.cwd);
        }
    }
}

struct McpStatusProbe {
    cache: Arc<Mutex<HashMap<String, (Instant, Vec<Value>)>>>,
    in_flight: Arc<Mutex<HashMap<String, StatusWaiter>>>,
    ttl: Duration,
}

impl McpStatusProbe {
    fn new(ttl: Duration) -> Self {
        Self {
            cache: Arc::new(Mutex::new(HashMap::new())),
            in_flight: Arc::new(Mutex::new(HashMap::new())),
            ttl,
        }
    }

    fn invalidate(&self) {
        self.cache.lock().unwrap().clear();
    }

    async fn status_with<F, Fut>(&self, cwd: &str, fresh: bool, run: F) -> StatusResult
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = StatusResult> + Send + 'static,
    {
        if !fresh {
            if let Some((at, servers)) = self.cache.lock().unwrap().get(cwd) {
                if at.elapsed() < self.ttl {
                    return Ok(servers.clone());
                }
            }
        }
        let mut rx = {
            let mut map = self.in_flight.lock().unwrap();
            if let Some(existing) = map.get(cwd).cloned() {
                existing
            } else {
                let (tx, rx) = watch::channel::<Option<StatusResult>>(None);
                map.insert(cwd.to_string(), rx.clone());
                let cache = Arc::clone(&self.cache);
                let in_flight = Arc::clone(&self.in_flight);
                let key = cwd.to_string();
                tokio::spawn(async move {
                    let mut guard = InFlightGuard {
                        in_flight: Arc::clone(&in_flight),
                        cwd: key.clone(),
                        armed: true,
                    };
                    let outcome = run().await;
                    if let Ok(ref slim) = outcome {
                        cache.lock().unwrap().insert(key.clone(), (Instant::now(), slim.clone()));
                    }
                    in_flight.lock().unwrap().remove(&key);
                    guard.armed = false;
                    let _ = tx.send(Some(outcome));
                });
                rx
            }
        };
        if let Some(res) = rx.borrow().clone() {
            return res;
        }
        while rx.changed().await.is_ok() {
            if let Some(res) = rx.borrow().clone() {
                return res;
            }
        }
        Err("MCP status probe ended unexpectedly".into())
    }
}

fn status_probe() -> &'static McpStatusProbe {
    static PROBE: OnceLock<McpStatusProbe> = OnceLock::new();
    PROBE.get_or_init(|| McpStatusProbe::new(STATUS_CACHE))
}

async fn probe_once(s: &Server, cwd: &str) -> Result<Vec<Value>, String> {
    let control = open_control(s, cwd).await?;
    let outcome = async {
        let deadline = Instant::now() + STATUS_SETTLE;
        let mut servers = server_states(&control, STATUS_READ).await?;
        while servers.iter().any(|s| s["status"] == "pending") && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(500)).await;
            servers = server_states(&control, STATUS_READ).await?;
        }
        Ok::<_, String>(servers)
    }
    .await;
    close(control);
    let slim: Vec<Value> = outcome?
        .into_iter()
        .map(|s| {
            let mut out = json!({"name": s["name"], "status": s["status"]});
            for key in ["error", "scope", "source"] {
                if s[key].as_str().is_some_and(|v| !v.is_empty()) {
                    out[key] = s[key].clone();
                }
            }
            out
        })
        .collect();
    Ok(slim)
}

/// The directory whose MCP configuration applies: the project's, or the home directory.
async fn cwd_for(s: &Server, project: Option<&str>) -> Result<String, Failure> {
    let Some(name) = project.filter(|p| !p.is_empty()) else { return Ok(home_dir()) };
    if name == "__assistant__" {
        return Err(not_found(format!("Project not found: {name}")));
    }
    let name = name.to_string();
    db(s.clone(), move |c| {
        if let Ok(path) = project_path(c, &name) {
            return Ok(path);
        }
        // A path inside a registered project is accepted too.
        let abs = std::path::absolute(&name).map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| name.clone());
        let mut stmt = c.prepare("SELECT path FROM projects")?;
        let roots: Vec<String> = stmt.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
        if roots.iter().any(|r| abs == *r || abs.starts_with(&format!("{}/", r.trim_end_matches('/')))) {
            return Ok(abs);
        }
        Err(not_found(format!("Project not found: {name}")))
    })
    .await
}

fn project_arg(val: &Value) -> Result<Option<&str>, Failure> {
    match val {
        Value::Null | Value::Bool(false) => Ok(None),
        Value::Number(n) if n.as_f64() == Some(0.0) => Ok(None),
        Value::String(s) if s.is_empty() => Ok(None),
        Value::String(s) => Ok(Some(s.as_str())),
        Value::Bool(true) => Err(not_found("The \"paths[0]\" property must be of type string, got boolean")),
        Value::Number(_) => Err(not_found("The \"paths[0]\" property must be of type string, got number")),
        Value::Array(_) => Err(not_found("The \"paths[0]\" property must be of type string, got array")),
        Value::Object(_) => Err(not_found("The \"paths[0]\" property must be of type string, got object")),
    }
}

fn refuse(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({"ok": false, "error": message.into()}))).into_response()
}

fn crash() -> Response {
    (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response()
}

async fn status(State(s): State<Server>, Query(q): Query<HashMap<String, String>>) -> Response {
    let cwd = match cwd_for(&s, q.get("project").map(String::as_str)).await {
        Ok(cwd) => cwd,
        Err(f) => return refuse(StatusCode::NOT_FOUND, f.1),
    };
    let fresh = q.get("fresh").is_some_and(|v| v == "1");
    let server = s.clone();
    let cwd_owned = cwd.clone();
    match status_probe()
        .status_with(&cwd, fresh, move || async move {
            probe_once(&server, &cwd_owned).await
        })
        .await
    {
        Ok(servers) => ok(json!(servers)).into_response(),
        Err(e) => refuse(StatusCode::INTERNAL_SERVER_ERROR, format!("Could not read MCP status: {e}")),
    }
}

// ---- the flows

struct Flow {
    id: String,
    server: String,
    status: &'static str,
    auth_url: Option<String>,
    callback_expected: bool,
    redirect_scheme: Option<String>,
    error: Option<String>,
    state: Option<String>,
    redirect_uri: Option<String>,
    control: Option<Control>,
    tasks: Vec<tokio::task::AbortHandle>,
}

fn flows() -> &'static Mutex<HashMap<String, Flow>> {
    static FLOWS: OnceLock<Mutex<HashMap<String, Flow>>> = OnceLock::new();
    FLOWS.get_or_init(Default::default)
}

fn is_open(status: &str) -> bool {
    status == "waiting" || status == "completing"
}

fn view(f: &Flow) -> Value {
    let mut out = json!({"id": f.id, "serverName": f.server, "status": f.status, "callbackExpected": f.callback_expected});
    if let Some(url) = f.auth_url.as_ref().filter(|u| !u.is_empty() && is_open(f.status)) {
        out["authUrl"] = json!(url);
    }
    if let Some(scheme) = f.redirect_scheme.as_ref().filter(|s| !s.is_empty()) {
        out["redirectScheme"] = json!(scheme);
    }
    if let Some(error) = f.error.as_ref().filter(|e| !e.is_empty()) {
        out["error"] = json!(error);
    }
    out
}

fn view_of(id: &str) -> Option<Value> {
    flows().lock().unwrap().get(id).map(view)
}

/// `mcpOAuthFlows.onAuthorized`: the name of each server a sign-in finished for.
fn authorized() -> &'static tokio::sync::broadcast::Sender<String> {
    static AUTHORIZED: OnceLock<tokio::sync::broadcast::Sender<String>> = OnceLock::new();
    AUTHORIZED.get_or_init(|| tokio::sync::broadcast::channel(64).0)
}

/// The MCP servers a chat in `cwd` would see (`mcpStatusProbe.status`, cached five minutes).
pub(crate) async fn servers_in(s: &Server, cwd: &str) -> Result<Vec<Value>, String> {
    let (server, cwd_owned) = (s.clone(), cwd.to_owned());
    status_probe().status_with(cwd, false, move || async move { probe_once(&server, &cwd_owned).await }).await
}

/// `registerMcpSignInSync`: every sign-in that finishes is reconnected in the open chats that list the server, and its
/// sign-in notices are settled. Also starts the notices' sweep (`mcp_sign_in_notice::start`).
pub fn start_chat_sync(server: Server) {
    let mut done = authorized().subscribe();
    crate::assistant::mcp_sign_in_notice::start(server.clone());
    tokio::spawn(async move {
        loop {
            match done.recv().await {
                Ok(name) => {
                    server.chats.mcp_signed_in(&name);
                    crate::assistant::mcp_sign_in_notice::signed_in(&server, &name).await;
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
            }
        }
    });
}

/// An open flow ends: its timers stop, its CLI is closed, its state forgotten (single-use), and the record goes after five minutes.
fn settle(id: &str, status: &'static str, error: Option<String>) {
    let (control, server) = {
        let mut map = flows().lock().unwrap();
        let Some(flow) = map.get_mut(id) else { return };
        if !is_open(flow.status) {
            return;
        }
        flow.status = status;
        flow.error = error;
        for task in flow.tasks.drain(..) {
            task.abort();
        }
        flow.state = None;
        (flow.control.take(), flow.server.clone())
    };
    if let Some(control) = control {
        close(control);
    }
    if status == "done" {
        status_probe().invalidate();
        // Sent after the flow's CLI is closed, as TS notifies its listeners.
        let _ = authorized().send(server);
    }
    let id = id.to_string();
    tokio::spawn(async move {
        tokio::time::sleep(RETENTION).await;
        flows().lock().unwrap().remove(&id);
    });
}

/// `customRedirectUri`: an https origin that is one of the hosts this request came to.
fn custom_redirect(origin: Option<&str>, hosts: &[Option<&str>]) -> Option<String> {
    let url = url::Url::parse(origin?).ok()?;
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let host = match url.port() {
        Some(p) => format!("{}:{p}", url.host_str()?),
        None => url.host_str()?.to_string(),
    }
    .to_lowercase();
    let allowed = hosts.iter().flatten().flat_map(|h| h.split(',')).map(|h| h.trim().to_lowercase()).filter(|h| !h.is_empty()).any(|h| h == host);
    allowed.then(|| format!("{}{CALLBACK_PATH}", url.origin().ascii_serialization()))
}

async fn start_flow(s: &Server, server: &str, cwd: &str, redirect: Option<String>) -> Result<Value, String> {
    let stale: Vec<String> = flows().lock().unwrap().values().filter(|f| f.server == server && is_open(f.status)).map(|f| f.id.clone()).collect();
    for id in stale {
        settle(&id, "cancelled", None);
    }
    let control = open_control(s, cwd).await?;
    let id = uuid::Uuid::new_v4().to_string();
    flows().lock().unwrap().insert(id.clone(), Flow { id: id.clone(), server: server.into(), status: "waiting", auth_url: None, callback_expected: false, redirect_scheme: None, error: None, state: None, redirect_uri: None, control: Some(control.clone()), tasks: vec![] });
    let mut ask = json!({"subtype": "mcp_authenticate", "serverName": server});
    if let Some(r) = &redirect {
        ask["redirectUri"] = json!(r);
    }
    let answer = timed(&control, ask, START_TIMEOUT, format!("{server} did not return a sign-in link. Try again.")).await;
    let res = match answer {
        Ok(res) => res,
        Err(e) => {
            settle(&id, "failed", Some(e));
            return Ok(view_of(&id).unwrap_or(Value::Null));
        }
    };
    {
        let map = flows().lock().unwrap();
        // A newer sign-in for this server may have cancelled this one while the CLI answered.
        if !map.get(&id).is_some_and(|f| is_open(f.status)) {
            return Ok(map.get(&id).map(view).unwrap_or(Value::Null));
        }
    }
    if !res["requiresUserAction"].as_bool().unwrap_or(false) {
        settle(&id, "done", None);
        return Ok(view_of(&id).unwrap_or(Value::Null));
    }
    let scheme = res["redirectScheme"].as_str().map(str::to_string);
    let expected = res["callbackExpected"].as_bool().unwrap_or(false);
    {
        let mut map = flows().lock().unwrap();
        if let Some(flow) = map.get_mut(&id) {
            flow.auth_url = res["authUrl"].as_str().map(str::to_string);
            flow.callback_expected = expected;
            flow.redirect_scheme = scheme.clone();
            flow.state = res["state"].as_str().map(str::to_string);
            if scheme.as_deref() == Some("custom") {
                flow.redirect_uri = redirect.clone();
            }
        }
    }
    let mut tasks = Vec::new();
    let expiry = id.clone();
    tasks.push(tokio::spawn(async move {
        tokio::time::sleep(FLOW_TTL).await;
        settle(&expiry, "expired", Some("The sign-in link expired. Start again.".into()));
    }).abort_handle());
    // The CLI's own listener receives the code without telling anyone, so the only way to see it finish is to watch the status.
    if expected && scheme.as_deref() == Some("localhost") {
        let watched = id.clone();
        tasks.push(tokio::spawn(async move {
            loop {
                tokio::time::sleep(POLL).await;
                let control = flows().lock().unwrap().get(&watched).filter(|f| f.status == "waiting").and_then(|f| f.control.clone());
                let Some(control) = control else { return };
                if server_state(&control, &watched).await.as_deref() == Some("connected") {
                    settle(&watched, "done", None);
                    return;
                }
            }
        }).abort_handle());
    }
    if let Some(flow) = flows().lock().unwrap().get_mut(&id) {
        flow.tasks.extend(tasks);
    }
    Ok(view_of(&id).unwrap_or(Value::Null))
}

async fn server_state(control: &Control, id: &str) -> Option<String> {
    let name = flows().lock().unwrap().get(id)?.server.clone();
    let all = server_states(control, REQUEST_TIMEOUT).await.ok()?;
    all.iter().find(|s| s["name"] == name.as_str()).and_then(|s| s["status"].as_str().map(str::to_string))
}

const GONE: &str = "This sign-in is no longer active. Start again.";

async fn submit_callback(id: &str, url: &str) -> Result<Value, String> {
    let (control, server) = {
        let mut map = flows().lock().unwrap();
        let flow = map.get_mut(id).ok_or(GONE)?;
        if flow.status != "waiting" || flow.control.is_none() {
            return Ok(view(flow));
        }
        flow.status = "completing";
        flow.error = None;
        (flow.control.clone().expect("checked"), flow.server.clone())
    };
    let outcome = timed(&control, json!({"subtype": "mcp_oauth_callback_url", "serverName": server, "callbackUrl": url}), REQUEST_TIMEOUT, format!("{server} did not confirm the sign-in in time. Check the server's status, or start again.")).await;
    match outcome {
        Ok(_) => settle(id, "done", None),
        Err(e) => {
            // A mistyped or foreign URL leaves the CLI's flow open, so the user can try again.
            let mut map = flows().lock().unwrap();
            if let Some(flow) = map.get_mut(id).filter(|f| is_open(f.status)) {
                flow.status = "waiting";
                flow.error = Some(e);
            }
        }
    }
    view_of(id).ok_or_else(|| GONE.to_string())
}

async fn flow(Path(id): Path<String>) -> Response {
    match view_of(&id) {
        Some(v) => ok(v).into_response(),
        None => refuse(StatusCode::NOT_FOUND, GONE),
    }
}

async fn cancel(Path(id): Path<String>) -> Response {
    if !flows().lock().unwrap().contains_key(&id) {
        return refuse(StatusCode::NOT_FOUND, "Sign-in not found");
    }
    settle(&id, "cancelled", None);
    ok(view_of(&id).unwrap_or(Value::Null)).into_response()
}

async fn confirm(Path(id): Path<String>) -> Response {
    let found = flows().lock().unwrap().get(&id).map(|f| (f.status, f.control.clone(), f.server.clone()));
    let Some((state, control, server)) = found else { return refuse(StatusCode::NOT_FOUND, GONE) };
    let (true, Some(control)) = (state == "waiting", control) else { return ok(view_of(&id).unwrap_or(Value::Null)).into_response() };
    let _ = timed(&control, json!({"subtype": "mcp_reconnect", "serverName": server}), REQUEST_TIMEOUT, "reconnect timed out".into()).await;
    if server_state(&control, &id).await.as_deref() == Some("connected") {
        settle(&id, "done", None);
    } else if let Some(flow) = flows().lock().unwrap().get_mut(&id) {
        flow.error = Some("The server still needs a sign-in. Finish granting access, then try again.".into());
    }
    ok(view_of(&id).unwrap_or(Value::Null)).into_response()
}

// ---- the bodies

/// `await c.req.json().catch(() => ({}))`: whatever parses, else an empty object. A null body is a crash on the first property read.
fn lenient(bytes: &Bytes) -> Result<Value, Response> {
    match json_body(bytes) {
        Ok(Value::Null) => Err(crash()),
        Ok(v) => Ok(v),
        Err(_) => Ok(json!({})),
    }
}

async fn start(State(s): State<Server>, headers: HeaderMap, body: Bytes) -> Response {
    let body = match lenient(&body) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let Some(server) = body["server"].as_str().filter(|v| !v.is_empty()) else { return refuse(StatusCode::BAD_REQUEST, "Missing required field: server") };
    let project = match project_arg(&body["project"]) {
        Ok(p) => p,
        Err(f) => return refuse(StatusCode::NOT_FOUND, f.1),
    };
    let cwd = match cwd_for(&s, project).await {
        Ok(cwd) => cwd,
        Err(f) => return refuse(StatusCode::NOT_FOUND, f.1),
    };
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    let redirect = custom_redirect(body["origin"].as_str(), &[header("x-forwarded-host"), header("host")]);
    match start_flow(&s, server, &cwd, redirect).await {
        Ok(v) => ok(v).into_response(),
        Err(e) => refuse(StatusCode::INTERNAL_SERVER_ERROR, format!("Could not start the sign-in: {e}")),
    }
}

async fn submit(Path(id): Path<String>, body: Bytes) -> Response {
    let body = match lenient(&body) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let Some(url) = body["url"].as_str().filter(|u| !u.is_empty() && u.encode_utf16().count() <= 16_384) else {
        return refuse(StatusCode::BAD_REQUEST, "Paste the full address from the browser after signing in.");
    };
    match submit_callback(&id, super::appearance::js_trim(url)).await {
        Ok(v) => ok(v).into_response(),
        Err(e) if e == GONE => refuse(StatusCode::NOT_FOUND, e),
        Err(e) => refuse(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

// ---- the redirect target (public)

fn page(title: &str, message: &str, close_soon: bool) -> String {
    let escape = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;");
    let script = if close_soon { "<script>setTimeout(function(){window.close()},1500)</script>" } else { "" };
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>{t}</title><style>body{{font-family:system-ui,sans-serif;max-width:32rem;margin:15vh auto;padding:0 1.5rem;line-height:1.5;color-scheme:light dark}}</style></head><body><h1>{t}</h1><p>{m}</p>{script}</body></html>",
        t = escape(title),
        m = escape(message)
    )
}

fn html(status: StatusCode, body: String) -> Response {
    (status, [(header::CONTENT_TYPE, "text/html; charset=UTF-8")], body).into_response()
}

pub async fn callback(uri: axum::http::Uri) -> Response {
    let query = uri.query().unwrap_or("").to_string();
    let state = url::form_urlencoded::parse(query.as_bytes()).find(|(k, _)| k == "state").map(|(_, v)| v.into_owned());
    let found = state.filter(|s| !s.is_empty()).and_then(|state| flows().lock().unwrap().values().find(|f| f.state.as_deref() == Some(state.as_str()) && f.status == "waiting").map(|f| (f.id.clone(), f.server.clone(), f.redirect_uri.clone())));
    // A flow with no redirect URI uses the CLI's own localhost listener: its state arriving here is a replay.
    let Some((id, server, Some(redirect))) = found else {
        return html(StatusCode::NOT_FOUND, page("Sign-in not found", "This sign-in link is no longer active. Start the sign-in again from PPM.", false));
    };
    let target = if query.is_empty() { redirect } else { format!("{redirect}?{query}") };
    let result = submit_callback(&id, &target).await.unwrap_or(Value::Null);
    if result["status"] == "done" {
        return html(StatusCode::OK, page("Signed in", &format!("{server} is connected. You can close this tab and return to PPM."), true));
    }
    let message = result["error"].as_str().map(str::to_string).unwrap_or_else(|| format!("Could not finish signing in to {server}."));
    html(StatusCode::BAD_REQUEST, page("Sign-in failed", &message, false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn validate_mcp_config_matches_ts_rules() {
        assert!(validate_mcp_config(&json!({"command": "npx"})).is_empty());
        assert!(validate_mcp_config(&json!({"type": "stdio", "command": "node"})).is_empty());
        assert!(validate_mcp_config(&json!({"type": null, "command": "node"})).is_empty());
        assert!(validate_mcp_config(&json!({"type": "http", "url": "https://mcp.example/v1"})).is_empty());
        assert!(validate_mcp_config(&json!({"type": "sse", "url": "http://127.0.0.1:8080/sse"})).is_empty());

        assert_eq!(validate_mcp_config(&json!("nope")), vec!["Config must be an object"]);
        assert_eq!(validate_mcp_config(&json!({"type": "stdio", "command": ""})), vec!["command is required for stdio"]);
        assert_eq!(validate_mcp_config(&json!({"type": "stdio", "url": "https://a.com"})), vec!["command is required for stdio"]);
        assert_eq!(validate_mcp_config(&json!({"type": "http", "command": "node"})), vec!["url is required for http"]);
        assert_eq!(validate_mcp_config(&json!({"type": "http", "url": "ftp://example.com"})), vec!["url must be HTTP(S)"]);
        assert_eq!(validate_mcp_config(&json!({"type": "sse", "url": "http://"})), vec!["url must be HTTP(S)"]);
        assert_eq!(validate_mcp_config(&json!({"type": "sse", "url": "http://\nfoo"})), vec!["url must be HTTP(S)"]);
        assert_eq!(validate_mcp_config(&json!({"type": "ws", "url": "https://a.com"})), vec!["type must be stdio, http, or sse"]);
        assert_eq!(validate_mcp_config(&json!({"type": 123, "command": "node"})), vec!["type must be stdio, http, or sse"]);
        assert_eq!(validate_mcp_config(&json!({"type": "", "command": "node"})), vec!["type must be stdio, http, or sse"]);
    }

    #[test]
    fn merge_mcp_servers_respects_inherit_setting_and_validates_entries() {
        let claude = json!({
            "mcpServers": {
                "good-global": {"type": "http", "url": "https://global.example/mcp"},
                "bad-url": {"type": "http", "url": "ftp://bad.example"},
                "shared": {"command": "global-cmd"}
            },
            "projects": {
                "/work/repo/": {
                    "mcpServers": {
                        "shared": {"command": "project-cmd"},
                        "bad-stdio": {"type": "stdio", "command": ""},
                        "proj-only": {"type": "sse", "url": "https://proj.example/sse"}
                    }
                }
            }
        });
        let ppm = vec![
            ("shared".into(), json!({"command": "ppm-cmd"}).to_string()),
            ("ppm-only".into(), json!({"type": "http", "url": "https://ppm.example"}).to_string()),
        ];

        // inherit_claude_mcp = true: valid global + project merged, invalid skipped, PPM wins on conflict.
        let with_inherit = merge_mcp_servers(Some(&claude), "\\work\\repo", true, &ppm);
        let obj = with_inherit.as_object().unwrap();
        assert_eq!(obj.len(), 4);
        assert_eq!(obj["good-global"]["url"], "https://global.example/mcp");
        assert_eq!(obj["proj-only"]["url"], "https://proj.example/sse");
        assert_eq!(obj["shared"]["command"], "ppm-cmd");
        assert_eq!(obj["ppm-only"]["url"], "https://ppm.example");
        assert!(!obj.contains_key("bad-url"));
        assert!(!obj.contains_key("bad-stdio"));

        // inherit_claude_mcp = false: ~/.claude.json skipped completely.
        let without_inherit = merge_mcp_servers(Some(&claude), "/work/repo", false, &ppm);
        let obj2 = without_inherit.as_object().unwrap();
        assert_eq!(obj2.len(), 2);
        assert!(obj2.contains_key("shared"));
        assert!(obj2.contains_key("ppm-only"));
    }

    #[test]
    fn project_arg_matches_ts_truthy_non_string_and_falsy_behavior() {
        assert_eq!(project_arg(&Value::Null).unwrap(), None);
        assert_eq!(project_arg(&json!(false)).unwrap(), None);
        assert_eq!(project_arg(&json!(0)).unwrap(), None);
        assert_eq!(project_arg(&json!("")).unwrap(), None);
        assert_eq!(project_arg(&json!("demo")).unwrap(), Some("demo"));

        assert_eq!(
            project_arg(&json!(123)).unwrap_err().1,
            "The \"paths[0]\" property must be of type string, got number"
        );
        assert_eq!(
            project_arg(&json!(true)).unwrap_err().1,
            "The \"paths[0]\" property must be of type string, got boolean"
        );
        assert_eq!(
            project_arg(&json!({})).unwrap_err().1,
            "The \"paths[0]\" property must be of type string, got object"
        );
        assert_eq!(
            project_arg(&json!([])).unwrap_err().1,
            "The \"paths[0]\" property must be of type string, got array"
        );
    }

    #[tokio::test]
    async fn status_probe_dedupes_concurrent_calls_and_cleans_up_on_error() {
        let probe = Arc::new(McpStatusProbe::new(Duration::from_secs(60)));
        let calls = Arc::new(AtomicUsize::new(0));
        let (gate_tx, gate_rx) = watch::channel(false);

        // Two concurrent callers on the same cwd (one with fresh=true) share one probe.
        let p1 = Arc::clone(&probe);
        let p2 = Arc::clone(&probe);
        let c1 = Arc::clone(&calls);
        let c2 = Arc::clone(&calls);
        let rx1 = gate_rx.clone();
        let rx2 = gate_rx.clone();

        let t1 = tokio::spawn(async move {
            p1.status_with("/proj/a", false, move || async move {
                c1.fetch_add(1, Ordering::SeqCst);
                let mut r = rx1;
                let _ = r.wait_for(|v| *v).await;
                Ok(vec![json!({"name": "srv", "status": "connected"})])
            })
            .await
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        let t2 = tokio::spawn(async move {
            p2.status_with("/proj/a", true, move || async move {
                c2.fetch_add(1, Ordering::SeqCst);
                let mut r = rx2;
                let _ = r.wait_for(|v| *v).await;
                Ok(vec![json!({"name": "second", "status": "connected"})])
            })
            .await
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        let _ = gate_tx.send(true);
        let (r1, r2) = (t1.await.unwrap().unwrap(), t2.await.unwrap().unwrap());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(r1, r2);
        assert_eq!(r1[0]["name"], "srv");

        // Cached hit skips the runner.
        let cached = probe
            .status_with("/proj/a", false, {
                let c = Arc::clone(&calls);
                move || async move {
                    c.fetch_add(1, Ordering::SeqCst);
                    Ok(vec![])
                }
            })
            .await
            .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(cached[0]["name"], "srv");

        // Invalidate + failing probe clears in_flight so next call retries cleanly.
        probe.invalidate();
        let err = probe
            .status_with("/proj/a", false, {
                let c = Arc::clone(&calls);
                move || async move {
                    c.fetch_add(1, Ordering::SeqCst);
                    Err("boom".into())
                }
            })
            .await
            .unwrap_err();
        assert_eq!(err, "boom");
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        let recovered = probe
            .status_with("/proj/a", false, {
                let c = Arc::clone(&calls);
                move || async move {
                    c.fetch_add(1, Ordering::SeqCst);
                    Ok(vec![json!({"name": "recovered", "status": "connected"})])
                }
            })
            .await
            .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert_eq!(recovered[0]["name"], "recovered");
    }
}
