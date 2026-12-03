use super::{
    connection::{agy_command, apply_agy_env},
    history::map_tool_call,
    models::AgyModels,
};
#[cfg(not(windows))]
use crate::platform::{kill_pid, terminate_pid, ProcessId};
use crate::provider_input::ProviderInput;
#[cfg(test)]
use tokio::process::ChildStdin;
use regex::Regex;
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    process::Stdio,
    sync::{
        atomic::{AtomicI64, Ordering},
        Arc, LazyLock, Mutex,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Child,
    sync::{mpsc, oneshot},
};

pub const ACP_CONTROL_TIMEOUT_MS: u64 = 30_000;
pub const ACP_LOAD_TIMEOUT_MS: u64 = 120_000;
pub const CANCEL_GRACE_MS: u64 = 3_000;
const SHARED_STORE_SCHEMA_VERSION: i64 = 3;
const CLI_STORE: &str = "antigravity-cli";

pub fn agy_store_args(home: &Path, existing_brain_dir: Option<&Path>) -> Vec<String> {
    let store_dir = match existing_brain_dir {
        Some(b) => b.parent().unwrap_or(b).to_path_buf(),
        None => home.join(".gemini").join("antigravity"),
    };
    let store = store_dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    if store == CLI_STORE || store.is_empty() {
        return vec![];
    }
    let db_path = store_dir.join("conversation_summaries.db");
    if existing_brain_dir.is_none() && !db_path.is_file() {
        return vec![];
    }
    let version = Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .ok()
        .and_then(|conn| {
            conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
                .ok()
        });
    if version == Some(SHARED_STORE_SCHEMA_VERSION) {
        vec!["--app-data-dir".into(), store.to_owned()]
    } else {
        vec![]
    }
}

#[allow(dead_code)]
pub fn agy_mcp_servers(servers: &[(&str, &str, &str)]) -> Vec<Value> {
    servers
        .iter()
        .map(|(name, url, token)| {
            json!({
                "type": "http",
                "name": name,
                "url": url,
                "headers": [{"name": "Authorization", "value": format!("Bearer {token}")}],
            })
        })
        .collect()
}

#[derive(Debug)]
pub enum AcpIncoming {
    Notification {
        method: String,
        params: Value,
    },
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    Closed {
        code: Option<i32>,
        last_stderr: String,
    },
}

#[derive(Clone)]
pub struct AcpRpc {
    stdin: ProviderInput,
    pending: Arc<Mutex<HashMap<i64, oneshot::Sender<Result<Value, String>>>>>,
    next_id: Arc<AtomicI64>,
    closed: Arc<std::sync::atomic::AtomicBool>,
}

impl AcpRpc {
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }

    async fn write_line(&self, msg: &Value) -> Result<(), String> {
        if self.closed.load(Ordering::Relaxed) {
            return Err("agy is not running".into());
        }
        // `write_all` and `flush` both: on Windows the flush is what waits for the bytes and reports their failure.
        self.stdin.send_detailed(msg).await.map_err(|e| match e {
            crate::provider_input::WriteError::Closed => "agy is not running".to_owned(),
            crate::provider_input::WriteError::Write(e) => format!("agy write failed: {e}"),
            crate::provider_input::WriteError::Flush(e) => format!("agy flush failed: {e}"),
        })
    }

    pub async fn request(
        &self,
        method: &str,
        params: Value,
        timeout_ms: Option<u64>,
    ) -> Result<Value, String> {
        if self.closed.load(Ordering::Relaxed) {
            return Err("agy is not running".into());
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        if let Err(e) = self
            .write_line(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await
        {
            self.pending.lock().unwrap().remove(&id);
            return Err(e);
        }
        let res = match timeout_ms {
            Some(ms) => match tokio::time::timeout(Duration::from_millis(ms), rx).await {
                Ok(inner) => inner,
                Err(_) => {
                    self.pending.lock().unwrap().remove(&id);
                    return Err(format!(
                        "{method} got no answer within {}s",
                        (ms + 500) / 1000
                    ));
                }
            },
            None => rx.await,
        };
        res.unwrap_or_else(|_| Err("agy exited".into()))
    }

    pub async fn notify(&self, method: &str, params: Value) {
        let _ = self
            .write_line(&json!({"jsonrpc": "2.0", "method": method, "params": params}))
            .await;
    }

    pub async fn respond(&self, id: Value, result: Value) -> Result<(), String> {
        self.write_line(&json!({"jsonrpc": "2.0", "id": id, "result": result}))
            .await
    }

    /// `respond` as an owned future: a task that runs it finishes the write and the flush whoever started it.
    pub(crate) fn respond_owned(&self, id: Value, result: Value) -> impl std::future::Future<Output = Result<(), String>> + Send + 'static {
        let rpc = self.clone();
        async move { rpc.respond(id, result).await }
    }

    #[cfg(test)]
    pub(crate) fn from_stdin_for_test(stdin: Option<ChildStdin>, closed: bool) -> Self {
        Self::from_writer_for_test(stdin.map(ProviderInput::new).unwrap_or_else(ProviderInput::closed), closed)
    }

    #[cfg(test)]
    pub(crate) fn from_writer_for_test(stdin: ProviderInput, closed: bool) -> Self {
        Self {
            stdin,
            pending: Default::default(),
            next_id: Arc::new(AtomicI64::new(1)),
            closed: Arc::new(std::sync::atomic::AtomicBool::new(closed)),
        }
    }

    pub async fn respond_error(&self, id: Value, code: i64, message: &str) {
        let _ = self
            .write_line(&json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}))
            .await;
    }

    pub async fn close_stdin(&self) {
        self.stdin.close().await;
    }
}

pub struct AcpClient {
    pub rpc: AcpRpc,
    pub incoming: mpsc::UnboundedReceiver<AcpIncoming>,
    #[cfg(not(windows))]
    child_pid: Option<u32>,
    #[cfg(windows)]
    tree: Arc<Mutex<crate::win_proc_tree::CliProcessTree>>,
    #[cfg(windows)]
    closing: Arc<std::sync::atomic::AtomicBool>,
    #[cfg(windows)]
    exit_notify: Arc<tokio::sync::Notify>,
    _child_task: tokio::task::JoinHandle<()>,
}

impl AcpClient {
    pub fn spawn(
        cwd: &Path,
        home: Option<&Path>,
        account_home: bool,
        store_args: &[String],
    ) -> Result<Self, String> {
        Self::spawn_with_exe(None, cwd, home, account_home, store_args)
    }

    pub fn spawn_with_exe(
        exe_override: Option<&Path>,
        cwd: &Path,
        home: Option<&Path>,
        account_home: bool,
        store_args: &[String],
    ) -> Result<Self, String> {
        Self::spawn_with_env(exe_override, cwd, home, account_home, store_args, &[])
    }

    pub fn spawn_with_env(
        exe_override: Option<&Path>,
        cwd: &Path,
        home: Option<&Path>,
        account_home: bool,
        store_args: &[String],
        extra_env: &[(&str, String)],
    ) -> Result<Self, String> {
        let mut cmd = match exe_override {
            Some(exe) => {
                let mut c = tokio::process::Command::new(exe);
                apply_agy_env(&mut c, home, account_home);
                c
            }
            None => agy_command(home, account_home).ok_or_else(|| {
                "Antigravity's command-line tool (agy) was not found. Install it and sign in with `agy acp --login`, then send the message again.".to_string()
            })?,
        };
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        cmd.arg("acp")
            .args(store_args)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child: Child = cmd.spawn().map_err(|e| e.to_string())?;
        #[cfg(not(windows))]
        let child_pid = child.id();
        #[cfg(windows)]
        let tree = Arc::new(Mutex::new(crate::win_proc_tree::CliProcessTree::attach(
            child.id(),
        )));
        #[cfg(windows)]
        let closing = Arc::new(std::sync::atomic::AtomicBool::new(false));
        #[cfg(windows)]
        let exit_notify = Arc::new(tokio::sync::Notify::new());
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();

        let pending: Arc<Mutex<HashMap<i64, oneshot::Sender<Result<Value, String>>>>> =
            Default::default();
        let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let last_stderr = Arc::new(Mutex::new(String::new()));
        let (tx, incoming) = mpsc::unbounded_channel();

        let stderr_buf = last_stderr.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let s = line.trim();
                if !s.is_empty() {
                    *stderr_buf.lock().unwrap() = s.chars().take(200).collect();
                }
            }
        });

        let pending_read = pending.clone();
        let tx_read = tx.clone();
        let stdout_task = tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let t = line.trim();
                if t.is_empty() {
                    continue;
                }
                let Ok(msg) = serde_json::from_str::<Value>(t) else {
                    continue;
                };
                let id = msg.get("id").filter(|v| v.is_number() || v.is_string());
                let method = msg.get("method").and_then(Value::as_str);
                match (id, method) {
                    (Some(id_val), None) => {
                        if let Some(num) = id_val.as_i64() {
                            if let Some(waiter) = pending_read.lock().unwrap().remove(&num) {
                                if let Some(err) = msg.get("error").filter(|v| v.is_object()) {
                                    let message = err
                                        .get("message")
                                        .and_then(Value::as_str)
                                        .unwrap_or("agy returned an error")
                                        .to_owned();
                                    let _ = waiter.send(Err(message));
                                } else {
                                    let _ = waiter
                                        .send(Ok(msg.get("result").cloned().unwrap_or(Value::Null)));
                                }
                            }
                        }
                    }
                    (Some(id_val), Some(m)) => {
                        let _ = tx_read.send(AcpIncoming::Request {
                            id: id_val.clone(),
                            method: m.to_owned(),
                            params: msg.get("params").cloned().unwrap_or(Value::Null),
                        });
                    }
                    (None, Some(m)) => {
                        let _ = tx_read.send(AcpIncoming::Notification {
                            method: m.to_owned(),
                            params: msg.get("params").cloned().unwrap_or(Value::Null),
                        });
                    }
                    _ => {}
                }
            }
        });

        let closed_exit = closed.clone();
        let pending_exit = pending.clone();
        let stderr_exit = last_stderr.clone();
        #[cfg(windows)]
        let tree_exit = tree.clone();
        #[cfg(windows)]
        let closing_exit = closing.clone();
        #[cfg(windows)]
        let exit_notify_exit = exit_notify.clone();
        let child_task = tokio::spawn(async move {
            let status = child.wait().await.ok();
            let _ = stdout_task.await;
            closed_exit.store(true, Ordering::Release);
            #[cfg(windows)]
            {
                exit_notify_exit.notify_waiters();
                if !closing_exit.load(Ordering::Acquire) {
                    let mut guard = tree_exit.lock().unwrap();
                    let leftovers = guard.snapshot_leftovers();
                    guard.finish_and_reap("agy-acp", leftovers);
                }
            }
            for (_, waiter) in pending_exit.lock().unwrap().drain() {
                let _ = waiter.send(Err("agy exited".into()));
            }
            let last = stderr_exit.lock().unwrap().clone();
            let _ = tx.send(AcpIncoming::Closed {
                code: status.and_then(|s| s.code()),
                last_stderr: last,
            });
        });

        Ok(Self {
            rpc: AcpRpc {
                stdin: stdin.map(ProviderInput::new).unwrap_or_else(ProviderInput::closed),
                pending,
                next_id: Arc::new(AtomicI64::new(1)),
                closed,
            },
            incoming,
            #[cfg(not(windows))]
            child_pid,
            #[cfg(windows)]
            tree,
            #[cfg(windows)]
            closing,
            #[cfg(windows)]
            exit_notify,
            _child_task: child_task,
        })
    }

    pub async fn close(self) {
        #[cfg(windows)]
        {
            let leftovers = self.tree.lock().unwrap().snapshot_leftovers();
            self.rpc.close_stdin().await;
            // Arm `closing` only after the last `.await` so dropping this future mid-close
            // still triggers `Drop` -> `terminate()` instead of leaking the child tree.
            self.closing.store(true, Ordering::Release);
            let closed = self.rpc.closed.clone();
            let tree = self.tree.clone();
            let exit_notify = self.exit_notify.clone();
            tokio::spawn(async move {
                if !closed.load(Ordering::Acquire) {
                    let notified = exit_notify.notified();
                    tokio::pin!(notified);
                    notified.as_mut().enable();
                    if !closed.load(Ordering::Acquire) {
                        let _ = tokio::time::timeout(Duration::from_secs(1), notified).await;
                    }
                }
                let mut guard = tree.lock().unwrap();
                if closed.load(Ordering::Acquire) {
                    guard.finish_and_reap("agy-acp", leftovers);
                } else {
                    guard.terminate();
                }
            });
        }
        #[cfg(not(windows))]
        {
            self.rpc.close_stdin().await;
            let pid = self.child_pid.and_then(ProcessId::from_u32);
            let closed = self.rpc.closed.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(1)).await;
                if !closed.load(Ordering::Relaxed) {
                    if let Some(p) = pid {
                        let _ = terminate_pid(p);
                    }
                    tokio::time::sleep(Duration::from_secs(3)).await;
                    if !closed.load(Ordering::Relaxed) {
                        if let Some(p) = pid {
                            let _ = kill_pid(p);
                        }
                    }
                }
            });
        }
    }
}

#[cfg(windows)]
impl Drop for AcpClient {
    fn drop(&mut self) {
        if !self.closing.load(Ordering::Acquire) {
            self.tree.lock().unwrap().terminate();
        }
    }
}

// ── Event mapper (acp-event-mapper.ts) ──

#[derive(Default)]
pub struct AcpToolState {
    pub started: HashSet<String>,
    pub finished: HashSet<String>,
}

pub fn acp_tool_card(call: &Value) -> (String, Value) {
    let synthetic = json!({
        "id": call.get("toolCallId"),
        "name": call.get("name").or_else(|| call.get("title")),
        "args": call.get("args").or_else(|| call.get("rawInput")),
    });
    let mapped = map_tool_call(&synthetic, 0, 0);
    (mapped.tool, mapped.input)
}

fn text_of(content: Option<&Value>) -> Option<&str> {
    let obj = content?.as_object()?;
    if obj.get("type").and_then(Value::as_str) == Some("text") {
        obj.get("text").and_then(Value::as_str).filter(|s| !s.is_empty())
    } else {
        None
    }
}

fn tool_output(update: &Value) -> (String, Option<i64>) {
    let raw = update.get("rawOutput");
    let exit_code = raw.and_then(|r| r.get("exit_code")).and_then(Value::as_i64);
    if let Some(s) = raw.and_then(|r| r.get("output")).and_then(Value::as_str) {
        return (s.to_owned(), exit_code);
    }
    if let Some(arr) = update.get("content").and_then(Value::as_array) {
        let parts: Vec<&str> = arr
            .iter()
            .filter_map(|c| text_of(c.get("content")))
            .collect();
        if !parts.is_empty() {
            return (parts.join("\n"), exit_code);
        }
    }
    if let Some(r) = raw.filter(|v| !v.is_null()) {
        let s = match r.as_str() {
            Some(s) => s.to_owned(),
            None => r.to_string(),
        };
        return (s, exit_code);
    }
    (String::new(), exit_code)
}

pub fn map_acp_update(update: &Value, tools: &mut AcpToolState) -> Vec<Value> {
    match update.get("sessionUpdate").and_then(Value::as_str) {
        Some("agent_message_chunk") => match text_of(update.get("content")) {
            Some(text) => vec![json!({"type": "text", "content": text})],
            None => vec![],
        },
        Some("agent_thought_chunk") => match text_of(update.get("content")) {
            Some(text) => vec![json!({"type": "thinking", "content": text})],
            None => vec![],
        },
        Some("tool_call" | "tool_call_update") => {
            let Some(id) = update
                .get("toolCallId")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                return vec![];
            };
            let mut out = Vec::new();
            if tools.started.insert(id.to_owned()) {
                let (tool, input) = acp_tool_card(update);
                out.push(json!({
                    "type": "tool_use",
                    "tool": tool,
                    "input": input,
                    "toolUseId": id,
                }));
            }
            let status = update.get("status").and_then(Value::as_str);
            if matches!(status, Some("completed" | "failed"))
                && tools.finished.insert(id.to_owned())
            {
                let (output, exit_code) = tool_output(update);
                let mut ev = json!({
                    "type": "tool_result",
                    "toolUseId": id,
                    "output": output,
                });
                if status == Some("failed") {
                    ev["isError"] = json!(true);
                }
                if let Some(code) = exit_code {
                    ev["exitCode"] = json!(code);
                }
                out.push(ev);
            }
            out
        }
        _ => vec![],
    }
}

pub fn acp_prompt_blocks(message: &str, images: Option<&[Value]>) -> Vec<Value> {
    let mut blocks: Vec<Value> = images
        .into_iter()
        .flatten()
        .map(|img| {
            json!({
                "type": "image",
                "mimeType": img["mediaType"],
                "data": img["data"],
            })
        })
        .collect();
    blocks.push(json!({"type": "text", "text": message}));
    blocks
}

pub fn acp_system_prompt_append(
    additional: Option<&str>,
    shared_context: Option<&str>,
    extension_cli_hint: Option<&str>,
) -> Option<String> {
    let wrapped = shared_context
        .filter(|s| !s.is_empty())
        .map(|ctx| crate::chat::shared_context::with_shared_context("", Some(ctx)));
    let parts: Vec<&str> = [additional, extension_cli_hint, wrapped.as_deref()]
        .into_iter()
        .flatten()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

pub fn is_compact_command(message: &str) -> bool {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*/compact(\s|$)").unwrap());
    RE.is_match(message)
}

pub fn acp_turn_usage(usage: Option<&Value>, model: &str) -> Option<Value> {
    let u = usage?.as_object()?;
    let input = u.get("inputTokens").and_then(Value::as_u64).unwrap_or(0);
    let output = u.get("outputTokens").and_then(Value::as_u64).unwrap_or(0);
    let cache_read = u
        .get("cachedReadTokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_write = u
        .get("cachedWriteTokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let prefix = input + cache_read + cache_write;
    Some(json!({
        "model": model,
        "inputTokens": input,
        "outputTokens": output,
        "cacheReadTokens": cache_read,
        "cacheWriteTokens": cache_write,
        "contextWindow": 0,
        "costUsd": 0,
        "cacheHitRate": if prefix > 0 { cache_read as f64 / prefix as f64 } else { 0.0 },
        "coldStart": false,
    }))
}

pub fn stop_reason_events(
    stop_reason: Option<&str>,
    session_id: &str,
    usage: Option<&Value>,
) -> Vec<Value> {
    let make_done = |subtype: &str| {
        let mut done = json!({
            "type": "done",
            "sessionId": session_id,
            "resultSubtype": subtype,
        });
        if let Some(u) = usage {
            done["usage"] = u.clone();
        }
        done
    };
    match stop_reason {
        Some("cancelled") => vec![make_done("error_during_execution")],
        Some("max_tokens") => vec![
            json!({"type": "error", "message": "Antigravity stopped: the reply reached its length limit."}),
            make_done("error_during_execution"),
        ],
        Some("max_turn_requests") => vec![
            json!({"type": "error", "message": "Antigravity stopped: the turn reached its step limit."}),
            make_done("error_max_turns"),
        ],
        Some("refusal") => vec![
            json!({"type": "error", "message": "Antigravity declined to continue this request."}),
            make_done("error_during_execution"),
        ],
        _ => vec![make_done("success")],
    }
}

pub fn permission_outcome(options: &[Value], approved: bool) -> Value {
    let kinds: &[&str] = if approved {
        &["allow_once", "allow_always"]
    } else {
        &["reject_once", "reject_always"]
    };
    for kind in kinds {
        if let Some(opt) = options
            .iter()
            .find(|o| o.get("kind").and_then(Value::as_str) == Some(*kind))
        {
            if let Some(option_id) = opt.get("optionId").and_then(Value::as_str) {
                return json!({"outcome": {"outcome": "selected", "optionId": option_id}});
            }
        }
    }
    json!({"outcome": {"outcome": "cancelled"}})
}

pub fn acp_mode_for(permission_mode: Option<&str>) -> &'static str {
    match permission_mode {
        Some("acceptEdits") => "accept-edits",
        Some("plan") => "plan",
        _ => "default",
    }
}

pub struct LiveAcp {
    pub client: AcpClient,
    pub acp_session_id: String,
    pub model_id: Option<String>,
    pub agy_models: Option<AgyModels>,
    pub mode_id: Option<String>,
    pub permission_mode: Option<String>,
    pub context_in_system_prompt: bool,
    pub opened_at_ms: i64,
    pub out_of_turn: Vec<Value>,
    pub out_of_turn_tools: AcpToolState,
    pub out_of_turn_deadline: Option<tokio::time::Instant>,
    pub continue_asked: bool,
    pub task_watch: Option<crate::antigravity::background_watch::BackgroundTaskWatch>,
    pub _spec_access: Option<crate::specs::mcp::Access>,
    pub _db_access: Option<crate::database::mcp::Access>,
    pub _tab_access: Option<crate::tab_tools::Access>,
}
