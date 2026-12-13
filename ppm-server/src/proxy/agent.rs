//! Provider-scoped agent proxy turns, Claude SDK bridges, model listing, and image bridges.
use super::format::{
    anthropic_error, anthropic_sse, build_prompt_from_anthropic, build_prompt_from_openai,
    completion_response, decode_image_payload, extract_image_payloads,
    has_unsupported_anthropic_blocks, has_unsupported_openai_blocks, json_response,
    message_response, now_ms, now_secs, openai_chunk_sse, openai_error, sse_response,
    with_retry_after,
};
use super::upstream::{on_rate_limit, on_success, ProxyAccount};
use crate::Server;
use axum::{body::Body, http::StatusCode, response::Response};
use base64::{engine::general_purpose::STANDARD, Engine};
use bytes::Bytes;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

pub const MAX_CONCURRENT_PROXY_TURNS: usize = 4;
pub(super) const BUSY_RETRY_AFTER_S: u64 = 5;
const FIRST_EVENT_TIMEOUT_SECS: u64 = 90;
const IDLE_TIMEOUT_SECS: u64 = 300;
const MAX_CLAUDE_STDERR_BYTES: usize = 4096;

/// One place under a concurrency cap; the place is given back when the slot is dropped.
pub(super) struct TurnSlot {
    counter: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl Drop for TurnSlot {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Takes one of `max` places on `counter`, or answers the busy message the caller turns into a 429.
pub(super) fn acquire_slot_in(
    counter: &std::sync::Arc<std::sync::atomic::AtomicUsize>,
    max: usize,
) -> Result<TurnSlot, String> {
    let mut cur = counter.load(Ordering::SeqCst);
    loop {
        if cur >= max {
            return Err(format!(
                "Proxy busy: {max} requests are already running. Retry in {BUSY_RETRY_AFTER_S}s."
            ));
        }
        match counter.compare_exchange(cur, cur + 1, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => return Ok(TurnSlot { counter: counter.clone() }),
            Err(next) => cur = next,
        }
    }
}

/// A place for a bridge or agent turn: each one starts a Claude CLI, a query or a chat on this machine.
fn acquire_slot(s: &Server) -> Result<TurnSlot, String> {
    acquire_slot_in(&s.proxy.active_turns, MAX_CONCURRENT_PROXY_TURNS)
}

/// The providers PPM registered, in TS `bootstrapProviders` order (claude is always registered), as the proxy serves
/// them (TS `proxyableProviderIds`: the registry's list without `mock`).
pub fn proxyable_provider_ids() -> Vec<String> {
    proxyable_ids_from(&crate::chat::prepare::available())
}

fn proxyable_ids_from(registered: &Value) -> Vec<String> {
    let mut ids = vec!["claude".to_string()];
    for row in registered.as_array().into_iter().flatten() {
        if let Some(id) = row["id"].as_str().filter(|id| *id != "claude" && *id != "mock") {
            ids.push(id.to_string());
        }
    }
    ids
}

pub fn is_proxyable_provider(id: &str) -> bool {
    if id == "mock" {
        return false;
    }
    proxyable_provider_ids().iter().any(|p| p == id)
}

/// How a proxy turn for a registered provider runs: on the chat actor like any browser chat of that provider (TS
/// `provider.createSession` + `sendMessage`), or on Codex's own app-server door.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Route {
    Actor(&'static str),
    Codex,
}

fn route_of(provider_id: &str) -> Option<Route> {
    match provider_id {
        "claude" => Some(Route::Actor("claude")),
        "cursor" => Some(Route::Actor("cursor")),
        "antigravity" => Some(Route::Actor("antigravity")),
        "codex" => Some(Route::Codex),
        _ => None,
    }
}

/// Providers whose agent can make images, through their own tool (TS `IMAGE_CAPABLE`).
const IMAGE_CAPABLE: &[&str] = &["codex"];

pub async fn list_provider_models(s: &Server, provider_id: &str) -> Response {
    if !is_proxyable_provider(provider_id) {
        return openai_error(
            StatusCode::NOT_FOUND,
            format!("Unknown provider \"{provider_id}\""),
        );
    }
    // TS `CodexProvider.loadModels` starts its app-server in `process.cwd()`; no project is involved here.
    let cwd = std::env::current_dir().unwrap_or_else(|_| s.home.to_path_buf());
    provider_models_response(s, provider_id, &cwd).await
}

async fn provider_models_response(s: &Server, provider_id: &str, cwd: &Path) -> Response {
    // TS `provider.listModels()`; a model is `{ value, label }` for every provider.
    let raw: Vec<Value> = match provider_id {
        "claude" => serde_json::from_str(include_str!("../basic/claude-models.json")).unwrap_or_default(),
        "cursor" => crate::cursor::list_models().await,
        "antigravity" => crate::antigravity::models::fetch_models_live(s, None).await,
        "codex" => crate::chat::codex_catalog::model_rows(s, cwd).await,
        _ => vec![],
    };
    let models: Vec<Value> = raw
        .iter()
        .filter_map(|m| m["value"].as_str())
        .map(|id| json!({ "id": id, "object": "model", "owned_by": provider_id }))
        .collect();
    json_response(
        StatusCode::OK,
        json!({
            "object": "list",
            "data": models,
        }),
    )
}

fn map_model_to_sdk(model: &str) -> &'static str {
    if model.contains("opus") {
        "opus"
    } else if model.contains("haiku") {
        "haiku"
    } else {
        "sonnet"
    }
}

fn proxy_workspace(home: &Path) -> PathBuf {
    let dir = home.join("proxy-agent-workspace");
    let _ = fs::create_dir_all(&dir);
    dir
}

/// A proxy turn's Claude: its own CLI, or (the OAuth bridges, `ai.claude_sdk_host` on) a query on the SDK host.
/// Both are read as the CLI's stream-json lines.
enum ClaudeRun {
    Cli(tokio::process::Child, BufReader<tokio::process::ChildStdout>),
    Host(Option<crate::claude::Connection>),
}

impl ClaudeRun {
    /// One line, as `read_line`: 0 at the end of the output.
    async fn read_line(&mut self, line: &mut String) -> std::io::Result<usize> {
        match self {
            ClaudeRun::Cli(_, reader) => reader.read_line(line).await,
            ClaudeRun::Host(conn) => {
                let Some(conn) = conn.as_mut() else { return Ok(0) };
                match conn.receive().await {
                    Ok(frame) => {
                        let text = format!("{frame}\n");
                        line.push_str(&text);
                        Ok(text.len())
                    }
                    // The output closed: the query ended.
                    Err(_) => Ok(0),
                }
            }
        }
    }

    async fn kill(&mut self) {
        match self {
            ClaudeRun::Cli(child, _) => {
                let _ = child.kill().await;
            }
            ClaudeRun::Host(conn) => {
                if let Some(conn) = conn.take() {
                    let _ = conn.cancel().await;
                }
            }
        }
    }

    /// Waits for the CLI to exit: `Err` with how, when it did not succeed.
    async fn wait(&mut self) -> Result<(), String> {
        match self {
            ClaudeRun::Cli(child, _) => {
                let status = child.wait().await.map_err(|e| e.to_string())?;
                if status.success() { Ok(()) } else { Err(status.to_string()) }
            }
            ClaudeRun::Host(conn) => match conn.take() {
                Some(conn) => conn.finish().await.map_err(|e| e.to_string()),
                None => Ok(()),
            },
        }
    }
}

/// TS `forwardViaSdk` / `forwardOpenAiViaSdk` (`proxy-sdk-bridge.ts`, `proxy-openai-bridge.ts`):
/// `query({prompt, options: {maxTurns: 1, model, env, systemPrompt?, includePartialMessages?}})`, with
/// `buildSdkEnv`'s env (the server's, the account's credential by its kind, no base URL). No `cwd` and no CLI path:
/// TS passes neither, so the SDK finds its own CLI and runs it in the host's folder.
pub(crate) fn sdk_bridge_options(prompt_model: &str, system_prompt: Option<&str>, token: &str, include_partials: bool) -> Value {
    // TS `buildSdkEnv` (`proxy-openai-bridge.ts`): an OAuth token goes in `CLAUDE_CODE_OAUTH_TOKEN`, an API key in
    // `ANTHROPIC_API_KEY`; `forwardOpenAi` takes any account. The Messages bridge only ever gets OAuth tokens, for
    // which this is its own env (`proxy-sdk-bridge.ts`).
    let is_oauth = token.starts_with("sk-ant-oat");
    let mut env: HashMap<String, String> = std::env::vars().collect();
    env.insert("ANTHROPIC_API_KEY".into(), if is_oauth { String::new() } else { token.to_owned() });
    env.insert("CLAUDE_CODE_OAUTH_TOKEN".into(), if is_oauth { token.to_owned() } else { String::new() });
    env.insert("ANTHROPIC_BASE_URL".into(), String::new());
    let env = crate::chat_session_processes::cli_env_map(env, None);
    let mut o = json!({"maxTurns": 1, "model": prompt_model, "env": env});
    if let Some(system) = system_prompt.filter(|s| !s.is_empty()) {
        o["systemPrompt"] = Value::from(system);
    }
    if include_partials {
        o["includePartialMessages"] = Value::from(true);
    }
    o
}

/// Spawn a single-turn read-only Claude CLI process (`--permission-mode plan`) and return
/// its stdout lines + child handle.
async fn spawn_claude_cli(
    cwd: &Path,
    prompt: &str,
    system_prompt: Option<&str>,
    model: Option<&str>,
    token: Option<&str>,
    clear_base_url: bool,
    include_partials: bool,
    max_turns: Option<u32>,
) -> Result<ClaudeRun, String> {
    // Only the OAuth bridges (`forward_via_sdk`, `forward_openai_via_sdk`) clear the base URL and ask for one turn;
    // the agent proxy turns (`forward_agent_*`) stay on their own CLI with the switch either way: TS runs them as chat
    // turns (docs/design/sdk-host-step7.md).
    if let (true, Some(1), Some(token), Some(model)) = (clear_base_url, max_turns, token, model) {
        if crate::chat::sdk_host::enabled() {
            let host = crate::chat::sdk_host::host()?;
            let options = sdk_bridge_options(model, system_prompt, token, include_partials);
            let session = format!("proxy:{}", uuid::Uuid::new_v4());
            let conn = crate::claude::Connection::open_host(crate::claude_host::Open {
                host,
                session,
                options,
                hooks_init: None,
                prompt: Some(prompt.to_owned()),
            })
            .await
            .map_err(|e| format!("Failed to start claude: {e}"))?;
            return Ok(ClaudeRun::Host(Some(conn)));
        }
    }
    // A test's fake CLI for this folder, looked up as chats look up theirs.
    #[cfg(test)]
    let cli = crate::chat::socket::test_cli_for(cwd).unwrap_or_else(crate::app_files::claude_cli);
    #[cfg(not(test))]
    let cli = crate::app_files::claude_cli();
    let mut cmd = Command::new(cli);
    crate::claude::strip_claude_child_env(&mut cmd, false);
    cmd.current_dir(cwd)
        .args([
            "-p",
            "--output-format",
            "stream-json",
            "--verbose",
            "--input-format",
            "stream-json",
            "--permission-mode",
            "plan",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(mt) = max_turns {
        cmd.args(["--max-turns", &mt.to_string()]);
    }
    if let Some(m) = model.filter(|m| !m.is_empty()) {
        cmd.args(["--model", m]);
    }
    if let Some(sp) = system_prompt.filter(|s| !s.is_empty()) {
        cmd.args(["--system-prompt", sp]);
    }
    if include_partials {
        cmd.arg("--include-partial-messages");
    }
    if let Some(tok) = token {
        let is_oauth = tok.starts_with("sk-ant-oat");
        cmd.env("ANTHROPIC_API_KEY", if is_oauth { "" } else { tok });
        cmd.env("CLAUDE_CODE_OAUTH_TOKEN", if is_oauth { tok } else { "" });
    }
    if clear_base_url {
        cmd.env("ANTHROPIC_BASE_URL", "");
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to start claude: {e}"))?;
    // Drain stderr concurrently (keeping only a bounded tail) so a verbose child can never block on a full OS pipe.
    if let Some(mut stderr) = child.stderr.take() {
        tokio::spawn(async move {
            let mut kept = Vec::with_capacity(MAX_CLAUDE_STDERR_BYTES);
            let mut buf = [0u8; 4096];
            while let Ok(n) = stderr.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                if kept.len() < MAX_CLAUDE_STDERR_BYTES {
                    let room = MAX_CLAUDE_STDERR_BYTES - kept.len();
                    kept.extend_from_slice(&buf[..n.min(room)]);
                }
            }
        });
    }
    let mut stdin = child.stdin.take().unwrap();
    let msg = json!({
        "type": "user",
        "message": { "role": "user", "content": prompt },
    });
    let line = format!("{msg}\n");
    let _ = stdin.write_all(line.as_bytes()).await;
    drop(stdin);
    let stdout = child.stdout.take().unwrap();
    Ok(ClaudeRun::Cli(child, BufReader::new(stdout)))
}

async fn run_claude_turn_collect(
    cwd: &Path,
    prompt: &str,
    system_prompt: Option<&str>,
    model: Option<&str>,
    token: Option<&str>,
    clear_base_url: bool,
    max_turns: Option<u32>,
) -> Result<(String, i64, i64), String> {
    let mut run = spawn_claude_cli(
        cwd,
        prompt,
        system_prompt,
        model,
        token,
        clear_base_url,
        false,
        max_turns,
    )
    .await?;
    let mut full_text = String::new();
    let mut input_tokens = 0i64;
    let mut output_tokens = 0i64;
    let mut started = false;
    loop {
        let mut line = String::new();
        let timeout_s = if started {
            IDLE_TIMEOUT_SECS
        } else {
            FIRST_EVENT_TIMEOUT_SECS
        };
        let read = tokio::time::timeout(Duration::from_secs(timeout_s), run.read_line(&mut line))
            .await
            .map_err(|_| {
                if started {
                    format!("Agent stalled for {timeout_s}s mid-answer")
                } else {
                    format!("Agent produced no output within {timeout_s}s — check the provider's account is still signed in")
                }
            })?
            .map_err(|e| e.to_string())?;
        if read == 0 {
            break;
        }
        let Ok(v) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        started = true;
        match v["type"].as_str() {
            Some("assistant") => {
                for b in v["message"]["content"].as_array().into_iter().flatten() {
                    if b["type"] == "text" {
                        if let Some(t) = b["text"].as_str() {
                            full_text.push_str(t);
                        }
                    }
                }
            }
            Some("result") => {
                if v["is_error"] == true {
                    let msg = v["result"]
                        .as_str()
                        .unwrap_or("Claude execution failed")
                        .to_string();
                    run.kill().await;
                    return Err(msg);
                }
                if let Some(u) = v.get("usage") {
                    input_tokens = u["input_tokens"].as_i64().unwrap_or(0)
                        + u["cache_read_input_tokens"].as_i64().unwrap_or(0)
                        + u["cache_creation_input_tokens"].as_i64().unwrap_or(0);
                    output_tokens = u["output_tokens"].as_i64().unwrap_or(0);
                }
                break;
            }
            _ => {}
        }
    }
    if let Err(status) = run.wait().await {
        if full_text.is_empty() {
            return Err(format!("claude exited with status {status}"));
        }
    }
    Ok((full_text, input_tokens, output_tokens))
}

/// Forward Anthropic `/proxy/v1/messages` for OAuth accounts via Claude CLI bridge.
pub async fn forward_via_sdk(s: &Server, body: &Value, account: &ProxyAccount) -> Response {
    let model_name = body["model"].as_str().unwrap_or("sonnet");
    let sdk_model = map_model_to_sdk(model_name);
    let stream = body["stream"].as_bool().unwrap_or(true);
    let (prompt, system_prompt) = build_prompt_from_anthropic(body);
    let cwd = proxy_workspace(&s.home);

    if !stream {
        match run_claude_turn_collect(
            &cwd,
            &prompt,
            system_prompt.as_deref(),
            Some(sdk_model),
            Some(&account.access_token),
            true,
            Some(1),
        )
        .await
        {
            Ok((text, _, _)) => {
                on_success(s, &account.id).await;
                json_response(
                    StatusCode::OK,
                    json!({
                        "id": format!("msg_{}", now_ms()),
                        "type": "message",
                        "role": "assistant",
                        "content": [{ "type": "text", "text": text }],
                        "model": body.get("model").cloned().unwrap_or(Value::Null),
                        "stop_reason": "end_turn",
                        "usage": { "input_tokens": 0, "output_tokens": 0 },
                    }),
                )
            }
            Err(e) => {
                on_rate_limit(s, &account.id).await;
                anthropic_error(StatusCode::BAD_GATEWAY, e)
            }
        }
    } else {
        stream_anthropic_from_claude(
            s.clone(),
            cwd,
            prompt,
            system_prompt,
            Some(sdk_model.to_string()),
            model_name.to_string(),
            Some(account.clone()),
            true,
            Some(1),
            None,
        )
        .await
    }
}

/// Forward OpenAI `/proxy/v1/chat/completions` via Claude CLI bridge.
pub async fn forward_openai_via_sdk(s: &Server, body: &Value, account: &ProxyAccount) -> Response {
    let model_name = body["model"]
        .as_str()
        .filter(|m| !m.is_empty())
        .unwrap_or("claude-sonnet-4-6");
    let sdk_model = map_model_to_sdk(body["model"].as_str().unwrap_or("sonnet"));
    let stream = body["stream"].as_bool().unwrap_or(false);
    let (prompt, system_prompt) = build_prompt_from_openai(body);
    let cwd = proxy_workspace(&s.home);

    if !stream {
        match run_claude_turn_collect(
            &cwd,
            &prompt,
            system_prompt.as_deref(),
            Some(sdk_model),
            Some(&account.access_token),
            true,
            Some(1),
        )
        .await
        {
            Ok((text, _, _)) => {
                on_success(s, &account.id).await;
                completion_response(&text, model_name, 0, 0)
            }
            Err(e) => {
                on_rate_limit(s, &account.id).await;
                openai_error(StatusCode::BAD_GATEWAY, e)
            }
        }
    } else {
        stream_openai_from_claude(
            s.clone(),
            cwd,
            prompt,
            system_prompt,
            Some(sdk_model.to_string()),
            model_name.to_string(),
            Some(account.clone()),
            true,
            Some(1),
            None,
        )
        .await
    }
}

#[allow(clippy::too_many_arguments)]
async fn stream_anthropic_from_claude(
    s: Server,
    cwd: PathBuf,
    prompt: String,
    system_prompt: Option<String>,
    cli_model: Option<String>,
    response_model: String,
    account: Option<ProxyAccount>,
    clear_base_url: bool,
    max_turns: Option<u32>,
    slot: Option<TurnSlot>,
) -> Response {
    let mut run = match spawn_claude_cli(
        &cwd,
        &prompt,
        system_prompt.as_deref(),
        cli_model.as_deref(),
        account.as_ref().map(|a| a.access_token.as_str()),
        clear_base_url,
        true,
        max_turns,
    )
    .await
    {
        Ok(v) => v,
        Err(e) => {
            if let Some(a) = &account {
                on_rate_limit(&s, &a.id).await;
            }
            drop(slot);
            return anthropic_error(StatusCode::BAD_GATEWAY, e);
        }
    };

    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(32);
    tokio::spawn(async move {
        let _slot = slot;
        let msg_id = format!("msg_{}", now_ms());
        let mut opened = false;
        let mut streamed_raw = false;
        let mut out_tokens = 0i64;
        let mut skip_indices: HashSet<i64> = HashSet::new();
        let is_agent_bridge = account.is_none();

        let send_str = |tx: &tokio::sync::mpsc::Sender<Result<Bytes, std::io::Error>>, text: String| {
            let tx = tx.clone();
            async move { tx.send(Ok(Bytes::from(text))).await.is_ok() }
        };

        if is_agent_bridge {
            opened = true;
            let _ = send_str(
                &tx,
                anthropic_sse(
                    "message_start",
                    json!({
                        "type": "message_start",
                        "message": {
                            "id": msg_id, "type": "message", "role": "assistant",
                            "model": response_model, "content": [],
                            "stop_reason": null, "stop_sequence": null,
                            "usage": { "input_tokens": 0, "output_tokens": 0 },
                        }
                    }),
                ),
            )
            .await;
            let _ = send_str(
                &tx,
                anthropic_sse(
                    "content_block_start",
                    json!({
                        "type": "content_block_start",
                        "index": 0,
                        "content_block": { "type": "text", "text": "" }
                    }),
                ),
            )
            .await;
        }

        loop {
            let mut line = String::new();
            match tokio::time::timeout(Duration::from_secs(IDLE_TIMEOUT_SECS), run.read_line(&mut line)).await {
                Ok(Ok(0)) => break,
                Ok(Ok(_)) => {
                    let Ok(v) = serde_json::from_str::<Value>(line.trim()) else {
                        continue;
                    };
                    match v["type"].as_str() {
                        Some("stream_event") => {
                            let ev = &v["event"];
                            let ev_type = ev["type"].as_str().unwrap_or("");
                            let idx = ev["index"].as_i64();
                            if ev_type == "content_block_start"
                                && ev["content_block"]["type"] == "tool_use"
                            {
                                if let Some(i) = idx {
                                    skip_indices.insert(i);
                                }
                                continue;
                            }
                            if idx.is_some_and(|i| skip_indices.contains(&i)) {
                                continue;
                            }
                            streamed_raw = true;
                            if is_agent_bridge {
                                if ev_type == "content_block_delta" && ev["delta"]["type"] == "text_delta" {
                                    if let Some(t) = ev["delta"]["text"].as_str().filter(|s| !s.is_empty()) {
                                        if !send_str(
                                            &tx,
                                            anthropic_sse(
                                                "content_block_delta",
                                                json!({
                                                    "type": "content_block_delta",
                                                    "index": 0,
                                                    "delta": { "type": "text_delta", "text": t }
                                                }),
                                            ),
                                        )
                                        .await
                                        {
                                            run.kill().await;
                                            return;
                                        }
                                    }
                                }
                            } else {
                                let data = if ev_type == "message_delta" {
                                    let mut patched = ev.clone();
                                    patched["delta"]["stop_reason"] = json!("end_turn");
                                    if patched.get("usage").is_none() {
                                        patched["usage"] = json!({ "output_tokens": 0 });
                                    }
                                    patched
                                } else {
                                    ev.clone()
                                };
                                if !send_str(&tx, anthropic_sse(ev_type, data)).await {
                                    run.kill().await;
                                    return;
                                }
                            }
                        }
                        Some("assistant") if !streamed_raw => {
                            let mut text = String::new();
                            for b in v["message"]["content"].as_array().into_iter().flatten() {
                                if b["type"] == "text" {
                                    if let Some(t) = b["text"].as_str() {
                                        text.push_str(t);
                                    }
                                }
                            }
                            if !text.is_empty() {
                                if !opened {
                                    opened = true;
                                    let _ = send_str(
                                        &tx,
                                        anthropic_sse(
                                            "message_start",
                                            json!({
                                                "type": "message_start",
                                                "message": {
                                                    "id": msg_id, "type": "message", "role": "assistant",
                                                    "model": response_model, "content": [],
                                                    "stop_reason": null, "stop_sequence": null,
                                                    "usage": { "input_tokens": 0, "output_tokens": 0 },
                                                }
                                            }),
                                        ),
                                    )
                                    .await;
                                    let _ = send_str(
                                        &tx,
                                        anthropic_sse(
                                            "content_block_start",
                                            json!({
                                                "type": "content_block_start",
                                                "index": 0,
                                                "content_block": { "type": "text", "text": "" }
                                            }),
                                        ),
                                    )
                                    .await;
                                }
                                let _ = send_str(
                                    &tx,
                                    anthropic_sse(
                                        "content_block_delta",
                                        json!({
                                            "type": "content_block_delta",
                                            "index": 0,
                                            "delta": { "type": "text_delta", "text": text }
                                        }),
                                    ),
                                )
                                .await;
                            }
                        }
                        Some("result") => {
                            out_tokens = v["usage"]["output_tokens"].as_i64().unwrap_or(0);
                            break;
                        }
                        _ => {}
                    }
                }
                _ => {
                    run.kill().await;
                    break;
                }
            }
        }
        if is_agent_bridge || !streamed_raw {
            if !opened {
                let _ = send_str(
                    &tx,
                    anthropic_sse(
                        "message_start",
                        json!({
                            "type": "message_start",
                            "message": {
                                "id": msg_id, "type": "message", "role": "assistant",
                                "model": response_model, "content": [],
                                "stop_reason": null, "stop_sequence": null,
                                "usage": { "input_tokens": 0, "output_tokens": 0 },
                            }
                        }),
                    ),
                )
                .await;
                let _ = send_str(
                    &tx,
                    anthropic_sse(
                        "content_block_start",
                        json!({
                            "type": "content_block_start",
                            "index": 0,
                            "content_block": { "type": "text", "text": "" }
                        }),
                    ),
                )
                .await;
            }
            let _ = send_str(
                &tx,
                anthropic_sse("content_block_stop", json!({ "type": "content_block_stop", "index": 0 })),
            )
            .await;
            let _ = send_str(
                &tx,
                anthropic_sse(
                    "message_delta",
                    json!({
                        "type": "message_delta",
                        "delta": { "stop_reason": "end_turn", "stop_sequence": null },
                        "usage": { "output_tokens": out_tokens }
                    }),
                ),
            )
            .await;
            let _ = send_str(&tx, anthropic_sse("message_stop", json!({ "type": "message_stop" }))).await;
        }
        let _ = run.wait().await;
        if let Some(a) = &account {
            on_success(&s, &a.id).await;
        }
    });

    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });
    sse_response(Body::from_stream(stream))
}

#[allow(clippy::too_many_arguments)]
async fn stream_openai_from_claude(
    s: Server,
    cwd: PathBuf,
    prompt: String,
    system_prompt: Option<String>,
    cli_model: Option<String>,
    response_model: String,
    account: Option<ProxyAccount>,
    clear_base_url: bool,
    max_turns: Option<u32>,
    slot: Option<TurnSlot>,
) -> Response {
    let mut run = match spawn_claude_cli(
        &cwd,
        &prompt,
        system_prompt.as_deref(),
        cli_model.as_deref(),
        account.as_ref().map(|a| a.access_token.as_str()),
        clear_base_url,
        true,
        max_turns,
    )
    .await
    {
        Ok(v) => v,
        Err(e) => {
            if let Some(a) = &account {
                on_rate_limit(&s, &a.id).await;
            }
            drop(slot);
            return openai_error(StatusCode::BAD_GATEWAY, e);
        }
    };

    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(32);
    tokio::spawn(async move {
        let _slot = slot;
        let chat_id = format!("chatcmpl-{}", now_ms());
        let created = now_secs();
        let mut streamed_raw = false;
        let mut skip_indices: HashSet<i64> = HashSet::new();

        let _ = tx
            .send(Ok(Bytes::from(openai_chunk_sse(
                &chat_id,
                created,
                &response_model,
                json!({ "role": "assistant", "content": "" }),
                None,
            ))))
            .await;

        let is_agent_bridge = account.is_none();
        let mut sent_stop = false;
        loop {
            let mut line = String::new();
            match tokio::time::timeout(Duration::from_secs(IDLE_TIMEOUT_SECS), run.read_line(&mut line)).await {
                Ok(Ok(0)) => break,
                Ok(Ok(_)) => {
                    let Ok(v) = serde_json::from_str::<Value>(line.trim()) else {
                        continue;
                    };
                    match v["type"].as_str() {
                        Some("stream_event") => {
                            let ev = &v["event"];
                            let ev_type = ev["type"].as_str().unwrap_or("");
                            let idx = ev["index"].as_i64();
                            if ev_type == "content_block_start"
                                && ev["content_block"]["type"] == "tool_use"
                            {
                                if let Some(i) = idx {
                                    skip_indices.insert(i);
                                }
                                continue;
                            }
                            if idx.is_some_and(|i| skip_indices.contains(&i)) {
                                continue;
                            }
                            streamed_raw = true;
                            if ev_type == "content_block_delta" && ev["delta"]["type"] == "text_delta" {
                                if let Some(t) = ev["delta"]["text"].as_str().filter(|s| !s.is_empty()) {
                                    if tx
                                        .send(Ok(Bytes::from(openai_chunk_sse(
                                            &chat_id,
                                            created,
                                            &response_model,
                                            json!({ "content": t }),
                                            None,
                                        ))))
                                        .await
                                        .is_err()
                                    {
                                        run.kill().await;
                                        return;
                                    }
                                }
                            }
                            if !is_agent_bridge && ev_type == "message_stop" {
                                sent_stop = true;
                                let _ = tx
                                    .send(Ok(Bytes::from(openai_chunk_sse(
                                        &chat_id,
                                        created,
                                        &response_model,
                                        json!({}),
                                        Some("stop"),
                                    ))))
                                    .await;
                            }
                        }
                        Some("assistant") if !streamed_raw => {
                            let mut text = String::new();
                            for b in v["message"]["content"].as_array().into_iter().flatten() {
                                if b["type"] == "text" {
                                    if let Some(t) = b["text"].as_str() {
                                        text.push_str(t);
                                    }
                                }
                            }
                            if !text.is_empty() {
                                let _ = tx
                                    .send(Ok(Bytes::from(openai_chunk_sse(
                                        &chat_id,
                                        created,
                                        &response_model,
                                        json!({ "content": text }),
                                        None,
                                    ))))
                                    .await;
                            }
                        }
                        Some("result") => break,
                        _ => {}
                    }
                }
                _ => {
                    run.kill().await;
                    break;
                }
            }
        }
        if is_agent_bridge || (!streamed_raw && !sent_stop) {
            let _ = tx
                .send(Ok(Bytes::from(openai_chunk_sse(
                    &chat_id,
                    created,
                    &response_model,
                    json!({}),
                    Some("stop"),
                ))))
                .await;
        }
        let _ = tx.send(Ok(Bytes::from("data: [DONE]\n\n"))).await;
        let _ = run.wait().await;
        if let Some(a) = &account {
            on_success(&s, &a.id).await;
        }
    });

    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });
    sse_response(Body::from_stream(stream))
}

/// The folder chat the proxy opens in its workspace. The one place this file builds `OpenPolicy::Folder`
/// (`folder_policy_is_built_only_there` counts such lines).
fn proxy_folder(cwd: &Path) -> crate::chat::socket::OpenPolicy {
    crate::chat::socket::OpenPolicy::Folder(cwd.to_path_buf())
}

/// D-d's message: plan mode, the request's model, no PPM tools, and the prompt as the client sent it.
fn agent_request(prompt: &str, model: Option<&str>) -> crate::chat::internal_turn::Request {
    use crate::chat::internal_turn::{Origin, Request};
    let mut request = Request::new(prompt, Origin::Proxy);
    request.mode = Some("plan".into());
    request.model = model.filter(|m| !m.is_empty()).map(str::to_owned);
    request.no_ppm_tools = true;
    // A proxied request names any model a client asks for; it never gets the 1M window added (`claude_spawn::cli_model`).
    request.one_m_context = Some(false);
    request
}

/// D-d: one agent proxy turn for Claude, as a chat turn in `~/.ppm/proxy-agent-workspace` (TS `forwardAgentMessages` →
/// `chatService.sendMessage`; `docs/design/sdk-host-turns-b.md` → D-d). The chat is PPM's own (`__internal__`), runs in
/// `plan` with the request's model and no PPM tools or shared context, and is stopped and deleted afterwards (TS
/// `abortQuery` + `deleteSession`), which also settles a waiting card as denied. Answers the text and the token split.
async fn agent_chat_turn(
    s: &Server,
    provider: &str,
    prompt: &str,
    model: Option<&str>,
    mut on_text: impl FnMut(&str),
    stop: impl std::future::Future<Output = ()>,
) -> Result<(String, i64, i64), String> {
    use crate::chat::internal_turn::{self, Limits};
    let cwd = proxy_workspace(&s.home);
    let session = uuid::Uuid::new_v4().to_string();
    let folder = proxy_folder(&cwd);
    let chat = crate::chat::socket::open_in_folder_for(s.clone(), session.clone(), folder, "Agent proxy".into(), provider)
        .await
        .map_err(|e| e.1)?;
    // The system prompt is already in front of the prompt, and its block markers are left as sent.
    let request = agent_request(prompt, model);
    let limits = Limits {
        total: Duration::from_secs(24 * 3600),
        first_event: Some(Duration::from_secs(FIRST_EVENT_TIMEOUT_SECS)),
        idle: Some(Duration::from_secs(IDLE_TIMEOUT_SECS)),
    };
    let mut full = String::new();
    let out = internal_turn::run(&chat, &request, limits, |t| {
        full.push_str(t);
        on_text(t);
    }, stop)
    .await;
    let path = cwd.to_string_lossy().into_owned();
    if let Err(e) = crate::basic::sessions::delete_owned_chat(s, crate::chat::internal::PROJECT, &path, &session).await {
        log_warn!("proxy", "WARN agent chat {session} was not deleted: {}", e.1);
    }
    if !out.ok {
        let name = match provider {
            "claude" => "Claude",
            "cursor" => "Cursor",
            "antigravity" => "Antigravity",
            other => other,
        };
        return Err(out.error.unwrap_or_else(|| format!("{name} execution failed")));
    }
    let n = |k: &str| out.usage.as_ref().and_then(|u| u[k].as_i64()).unwrap_or(0);
    Ok((full, n("inputTokens") + n("cacheReadTokens") + n("cacheWriteTokens"), n("outputTokens")))
}

#[derive(Clone, Copy)]
enum AgentDialect {
    Anthropic,
    OpenAi,
}

/// D-d streamed: the chat turn's text events go out as Anthropic or OpenAI SSE as they arrive. A client that goes away stops
/// the turn.
fn stream_agent_chat(
    s: Server,
    provider: &'static str,
    prompt: String,
    model: Option<String>,
    response_model: String,
    dialect: AgentDialect,
    slot: TurnSlot,
) -> Response {
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(32);
    tokio::spawn(async move {
        let _slot = slot;
        let send = |text: String| {
            let tx = tx.clone();
            async move { tx.send(Ok(Bytes::from(text))).await.is_ok() }
        };
        let (msg_id, chat_id, created) = (format!("msg_{}", now_ms()), format!("chatcmpl-{}", now_ms()), now_secs());
        let delta = |t: &str| match dialect {
            AgentDialect::Anthropic => anthropic_sse(
                "content_block_delta",
                json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":t}}),
            ),
            AgentDialect::OpenAi => openai_chunk_sse(&chat_id, created, &response_model, json!({"content": t}), None),
        };
        match dialect {
            AgentDialect::Anthropic => {
                send(anthropic_sse("message_start", json!({"type":"message_start","message":{"id":msg_id,"type":"message","role":"assistant","model":response_model,"content":[],"stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":0,"output_tokens":0}}}))).await;
                send(anthropic_sse("content_block_start", json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}))).await;
            }
            AgentDialect::OpenAi => {
                send(openai_chunk_sse(&chat_id, created, &response_model, json!({"role":"assistant","content":""}), None)).await;
            }
        }
        let (pieces_tx, mut pieces) = tokio::sync::mpsc::unbounded_channel::<String>();
        let gone = tx.clone();
        let turn = agent_chat_turn(&s, provider, &prompt, model.as_deref(), move |t| {
            let _ = pieces_tx.send(t.to_owned());
        }, async move { gone.closed().await });
        tokio::pin!(turn);
        let result = loop {
            tokio::select! {
                r = &mut turn => break r,
                Some(t) = pieces.recv() => { if !t.is_empty() { send(delta(&t)).await; } }
            }
        };
        while let Ok(t) = pieces.try_recv() {
            if !t.is_empty() {
                send(delta(&t)).await;
            }
        }
        let out_tokens = result.as_ref().map(|r| r.2).unwrap_or(0);
        match dialect {
            AgentDialect::Anthropic => {
                send(anthropic_sse("content_block_stop", json!({"type":"content_block_stop","index":0}))).await;
                send(anthropic_sse("message_delta", json!({"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":{"output_tokens":out_tokens}}))).await;
                send(anthropic_sse("message_stop", json!({"type":"message_stop"}))).await;
            }
            AgentDialect::OpenAi => {
                send(openai_chunk_sse(&chat_id, created, &response_model, json!({}), Some("stop"))).await;
                send("data: [DONE]\n\n".into()).await;
            }
        }
    });
    let stream = futures_util::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|item| (item, rx)) });
    sse_response(Body::from_stream(stream))
}

/// `POST /proxy/:provider/v1/messages`
pub async fn forward_agent_messages(s: &Server, provider_id: &str, body: &Value) -> Response {
    if !is_proxyable_provider(provider_id) {
        let avail = proxyable_provider_ids().join(", ");
        let avail = if avail.is_empty() { "none".into() } else { avail };
        return anthropic_error(
            StatusCode::NOT_FOUND,
            format!("Unknown provider \"{provider_id}\". Available: {avail}"),
        );
    }
    // The agent answers as a plan-mode PPM chat and never hands tool_use back, so a caller's own tools would be
    // dropped without a word. Say so instead, and name the route that passes tool requests through.
    if super::oauth_passthrough::has_client_tools(body) {
        return anthropic_error(
            StatusCode::BAD_REQUEST,
            format!("/proxy/{provider_id}/v1/messages answers as PPM's agent and does not take `tools`; send tool requests to /proxy/v1/messages, which passes them straight to Anthropic"),
        );
    }
    if has_unsupported_anthropic_blocks(body) {
        return anthropic_error(
            StatusCode::BAD_REQUEST,
            "This endpoint accepts text content blocks only; send images to /v1/chat/completions or /v1/images/edits",
        );
    }
    let (prompt, system_prompt) = build_prompt_from_anthropic(body);
    if prompt.trim().is_empty() {
        return anthropic_error(
            StatusCode::BAD_GATEWAY,
            "messages must contain at least one non-system message",
        );
    }
    let slot = match acquire_slot(s) {
        Ok(sl) => sl,
        Err(msg) => {
            return with_retry_after(
                anthropic_error(StatusCode::TOO_MANY_REQUESTS, msg),
                BUSY_RETRY_AFTER_S,
            );
        }
    };
    let full_prompt = match system_prompt {
        Some(ref sp) => format!("{sp}\n\n{prompt}"),
        None => prompt,
    };
    let model = body["model"]
        .as_str()
        .filter(|m| !m.is_empty())
        .map(str::to_string);
    let response_model = model
        .clone()
        .unwrap_or_else(|| provider_id.to_string());
    let cwd = proxy_workspace(&s.home);

    let route = route_of(provider_id).expect("checked by is_proxyable_provider");
    if body["stream"].as_bool() == Some(true) {
        if let Route::Actor(provider) = route {
            return stream_agent_chat(s.clone(), provider, full_prompt, model, response_model, AgentDialect::Anthropic, slot);
        }
        return stream_codex_sse(
            s.clone(),
            cwd,
            full_prompt,
            model,
            response_model,
            Vec::new(),
            None,
            slot,
            CodexSseDialect::Anthropic,
        )
        .await;
    } else {
        let res = match route {
            Route::Actor(provider) => {
                agent_chat_turn(s, provider, &full_prompt, model.as_deref(), |_| {}, std::future::pending()).await
            }
            Route::Codex => {
                let codex_home = resolve_codex_home(s).await;
                run_codex_turn(&cwd, codex_home.as_deref(), &full_prompt, model.as_deref(), &[]).await
            }
        };
        drop(slot);
        match res {
            Ok((text, in_tok, out_tok)) => message_response(&text, &response_model, in_tok, out_tok),
            Err(e) => anthropic_error(StatusCode::BAD_GATEWAY, e),
        }
    }
}

/// `POST /proxy/:provider/v1/chat/completions`
pub async fn forward_agent_chat(s: &Server, provider_id: &str, body: &Value) -> Response {
    if !is_proxyable_provider(provider_id) {
        let avail = proxyable_provider_ids().join(", ");
        let avail = if avail.is_empty() { "none".into() } else { avail };
        return openai_error(
            StatusCode::NOT_FOUND,
            format!("Unknown provider \"{provider_id}\". Available: {avail}"),
        );
    }
    if has_unsupported_openai_blocks(body) {
        return openai_error(
            StatusCode::BAD_REQUEST,
            "Only text and image_url content blocks are supported",
        );
    }
    let (data_urls, remote_urls) = extract_image_payloads(body);
    if remote_urls > 0 {
        return openai_error(
            StatusCode::BAD_REQUEST,
            "image_url must be a data: URL; remote URLs are not fetched",
        );
    }
    let (prompt, system_prompt) = build_prompt_from_openai(body);
    if prompt.trim().is_empty() {
        return openai_error(
            StatusCode::BAD_GATEWAY,
            "messages must contain at least one non-system message",
        );
    }
    let slot = match acquire_slot(s) {
        Ok(sl) => sl,
        Err(msg) => {
            return with_retry_after(
                openai_error(StatusCode::TOO_MANY_REQUESTS, msg),
                BUSY_RETRY_AFTER_S,
            );
        }
    };

    // Stage any data: images to a scratch directory cleaned up on drop.
    let mut staged_dir = None;
    let mut image_paths = Vec::new();
    if !data_urls.is_empty() {
        if let Ok(dir) = tempfile::Builder::new().prefix("ppm-chat-img-").tempdir() {
            for (i, url) in data_urls.iter().enumerate() {
                let (bytes, ext) = decode_image_payload(url);
                let p = dir.path().join(format!("image-{i}{ext}"));
                if fs::write(&p, &bytes).is_ok() {
                    image_paths.push(p.to_string_lossy().into_owned());
                }
            }
            staged_dir = Some(dir);
        }
    }

    let full_prompt = match system_prompt {
        Some(ref sp) => format!("{sp}\n\n{prompt}"),
        None => prompt,
    };
    let model = body["model"]
        .as_str()
        .filter(|m| !m.is_empty())
        .map(str::to_string);
    let response_model = model
        .clone()
        .unwrap_or_else(|| provider_id.to_string());
    let cwd = proxy_workspace(&s.home);

    let route = route_of(provider_id).expect("checked by is_proxyable_provider");
    if body["stream"].as_bool() == Some(true) {
        if let Route::Actor(provider) = route {
            // TS reads `imagePaths` in the Codex provider only: no other provider is passed the staged images.
            drop(staged_dir);
            return stream_agent_chat(s.clone(), provider, full_prompt, model, response_model, AgentDialect::OpenAi, slot);
        }
        return stream_codex_sse(
            s.clone(),
            cwd,
            full_prompt,
            model,
            response_model,
            image_paths,
            staged_dir,
            slot,
            CodexSseDialect::OpenAi,
        )
        .await;
    } else {
        let res = match route {
            Route::Actor(provider) => {
                agent_chat_turn(s, provider, &full_prompt, model.as_deref(), |_| {}, std::future::pending()).await
            }
            Route::Codex => {
                let codex_home = resolve_codex_home(s).await;
                run_codex_turn(
                    &cwd,
                    codex_home.as_deref(),
                    &full_prompt,
                    model.as_deref(),
                    &image_paths,
                )
                .await
            }
        };
        drop(staged_dir);
        drop(slot);
        match res {
            Ok((text, in_tok, out_tok)) => completion_response(&text, &response_model, in_tok, out_tok),
            Err(e) => openai_error(StatusCode::BAD_GATEWAY, e),
        }
    }
}

#[derive(Clone, Copy)]
enum CodexSseDialect {
    Anthropic,
    OpenAi,
}

async fn start_codex_rpc(
    cwd: &Path,
    codex_home: Option<&Path>,
    prompt: &str,
    model: Option<&str>,
    image_paths: &[String],
) -> Result<crate::codex::Client, String> {
    let mut rpc = crate::codex::Client::open_scoped(
        cwd,
        codex_home,
        None,
        None,
        None,
        None,
        None,
    )
    .await
    .map_err(|e| e.to_string())?;
    let mut start_params = json!({ "cwd": cwd.to_string_lossy(), "approvalPolicy": "never", "sandbox": "read-only" });
    if let Some(m) = model.filter(|m| !m.is_empty()) {
        start_params["model"] = json!(m);
    }
    let started = rpc
        .request("thread/start", start_params)
        .await
        .map_err(|e| e.to_string())?;
    let thread_id = started["thread"]["id"]
        .as_str()
        .ok_or_else(|| "Codex thread/start returned no thread id".to_string())?
        .to_string();
    let mut input_items = vec![json!({ "type": "text", "text": prompt })];
    for p in image_paths {
        input_items.push(json!({ "type": "localImage", "path": p }));
    }
    rpc.request(
        "turn/start",
        json!({ "threadId": thread_id, "input": input_items }),
    )
    .await
    .map_err(|e| e.to_string())?;
    Ok(rpc)
}

/// Stream a Codex agent turn incrementally as Anthropic or OpenAI SSE, closing the Codex child
/// immediately if the HTTP client disconnects and emitting `\n\nError: <msg>` + closing frames on
/// mid-stream provider errors (matching TS `proxy-agent-anthropic-bridge.ts` / `proxy-agent-bridge.ts`).
#[allow(clippy::too_many_arguments)]
async fn stream_codex_sse(
    s: Server,
    cwd: PathBuf,
    prompt: String,
    model: Option<String>,
    response_model: String,
    image_paths: Vec<String>,
    staged_dir: Option<tempfile::TempDir>,
    slot: TurnSlot,
    dialect: CodexSseDialect,
) -> Response {
    let codex_home = resolve_codex_home(&s).await;
    let mut rpc = match start_codex_rpc(
        &cwd,
        codex_home.as_deref(),
        &prompt,
        model.as_deref(),
        &image_paths,
    )
    .await
    {
        Ok(c) => c,
        Err(e) => {
            drop(staged_dir);
            drop(slot);
            return match dialect {
                CodexSseDialect::Anthropic => anthropic_error(StatusCode::BAD_GATEWAY, e),
                CodexSseDialect::OpenAi => openai_error(StatusCode::BAD_GATEWAY, e),
            };
        }
    };

    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(32);
    tokio::spawn(async move {
        let _slot = slot;
        let _staged = staged_dir;
        let msg_id = format!("msg_{}", now_ms());
        let chat_id = format!("chatcmpl-{}", now_ms());
        let created = now_secs();

        let send_text = |tx: &tokio::sync::mpsc::Sender<Result<Bytes, std::io::Error>>,
                         text: String,
                         chat_id: &str,
                         response_model: &str| {
            let frame = match dialect {
                CodexSseDialect::Anthropic => anthropic_sse(
                    "content_block_delta",
                    json!({
                        "type": "content_block_delta",
                        "index": 0,
                        "delta": { "type": "text_delta", "text": text }
                    }),
                ),
                CodexSseDialect::OpenAi => openai_chunk_sse(
                    chat_id,
                    created,
                    response_model,
                    json!({ "content": text }),
                    None,
                ),
            };
            let tx = tx.clone();
            async move { tx.send(Ok(Bytes::from(frame))).await.is_ok() }
        };

        // Opening frame(s), matching TS `MessageStreamWriter.open()` / `ChunkWriter.open()`.
        let opened = match dialect {
            CodexSseDialect::Anthropic => {
                let f1 = anthropic_sse(
                    "message_start",
                    json!({
                        "type": "message_start",
                        "message": {
                            "id": msg_id, "type": "message", "role": "assistant",
                            "model": response_model, "content": [],
                            "stop_reason": null, "stop_sequence": null,
                            "usage": { "input_tokens": 0, "output_tokens": 0 },
                        }
                    }),
                );
                let f2 = anthropic_sse(
                    "content_block_start",
                    json!({
                        "type": "content_block_start",
                        "index": 0,
                        "content_block": { "type": "text", "text": "" }
                    }),
                );
                tx.send(Ok(Bytes::from(f1))).await.is_ok()
                    && tx.send(Ok(Bytes::from(f2))).await.is_ok()
            }
            CodexSseDialect::OpenAi => tx
                .send(Ok(Bytes::from(openai_chunk_sse(
                    &chat_id,
                    created,
                    &response_model,
                    json!({ "role": "assistant", "content": "" }),
                    None,
                ))))
                .await
                .is_ok(),
        };
        if !opened {
            rpc.close().await;
            return;
        }

        let mut started_ev = false;
        let mut out_tokens: i64 = 0;
        let mut mid_error: Option<String> = None;

        loop {
            let timeout_s = if started_ev {
                IDLE_TIMEOUT_SECS
            } else {
                FIRST_EVENT_TIMEOUT_SECS
            };
            let next = tokio::select! {
                biased;
                _ = tx.closed() => {
                    rpc.close().await;
                    return;
                }
                res = tokio::time::timeout(Duration::from_secs(timeout_s), rpc.read()) => res,
            };
            let msg = match next {
                Ok(Ok(v)) => v,
                Ok(Err(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
                Ok(Err(e)) => {
                    mid_error = Some(e.to_string());
                    break;
                }
                Err(_) => {
                    mid_error = Some(if started_ev {
                        format!("Agent stalled for {timeout_s}s mid-answer")
                    } else {
                        format!("Agent produced no output within {timeout_s}s — check the provider's account is still signed in")
                    });
                    break;
                }
            };
            started_ev = true;
            let method = msg["method"].as_str().unwrap_or("");
            match method {
                "item/agentMessage/delta" => {
                    if let Some(d) = msg["params"]["delta"].as_str().filter(|s| !s.is_empty()) {
                        if !send_text(&tx, d.to_string(), &chat_id, &response_model).await {
                            rpc.close().await;
                            return;
                        }
                    }
                }
                "turn/completed" => {
                    if let Some(ot) = msg["params"]["turn"]["usage"]["outputTokens"]
                        .as_i64()
                        .or_else(|| msg["params"]["turn"]["usage"]["output_tokens"].as_i64())
                    {
                        out_tokens = ot;
                    }
                    if msg["params"]["turn"]["status"] == "failed" {
                        let em = msg["params"]["turn"]["error"]["message"]
                            .as_str()
                            .unwrap_or("Codex turn failed");
                        mid_error = Some(em.to_string());
                    }
                    break;
                }
                "error" => {
                    let will_retry = msg["params"]["willRetry"].as_bool() == Some(true);
                    if !will_retry {
                        let em = msg["params"]["error"]["message"]
                            .as_str()
                            .unwrap_or("Codex error");
                        mid_error = Some(em.to_string());
                        break;
                    }
                }
                _ => {}
            }
        }

        if let Some(em) = mid_error {
            let _ = send_text(&tx, format!("\n\nError: {em}"), &chat_id, &response_model).await;
        }

        // Closing frame(s), matching TS `MessageStreamWriter.close()` / `ChunkWriter.close()`.
        match dialect {
            CodexSseDialect::Anthropic => {
                let _ = tx
                    .send(Ok(Bytes::from(anthropic_sse(
                        "content_block_stop",
                        json!({ "type": "content_block_stop", "index": 0 }),
                    ))))
                    .await;
                let _ = tx
                    .send(Ok(Bytes::from(anthropic_sse(
                        "message_delta",
                        json!({
                            "type": "message_delta",
                            "delta": { "stop_reason": "end_turn", "stop_sequence": null },
                            "usage": { "output_tokens": out_tokens }
                        }),
                    ))))
                    .await;
                let _ = tx
                    .send(Ok(Bytes::from(anthropic_sse(
                        "message_stop",
                        json!({ "type": "message_stop" }),
                    ))))
                    .await;
            }
            CodexSseDialect::OpenAi => {
                let _ = tx
                    .send(Ok(Bytes::from(openai_chunk_sse(
                        &chat_id,
                        created,
                        &response_model,
                        json!({}),
                        Some("stop"),
                    ))))
                    .await;
                let _ = tx.send(Ok(Bytes::from("data: [DONE]\n\n"))).await;
            }
        }
        rpc.close().await;
    });

    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });
    sse_response(Body::from_stream(stream))
}

async fn run_codex_turn(
    cwd: &Path,
    codex_home: Option<&Path>,
    prompt: &str,
    model: Option<&str>,
    image_paths: &[String],
) -> Result<(String, i64, i64), String> {
    let mut rpc = start_codex_rpc(cwd, codex_home, prompt, model, image_paths).await?;

    let mut content = String::new();
    let mut started_ev = false;
    let res: Result<(String, i64, i64), String> = loop {
        let timeout_s = if started_ev {
            IDLE_TIMEOUT_SECS
        } else {
            FIRST_EVENT_TIMEOUT_SECS
        };
        let next = match tokio::time::timeout(Duration::from_secs(timeout_s), rpc.read()).await {
            Ok(v) => v,
            Err(_) => {
                break Err(if started_ev {
                    format!("Agent stalled for {timeout_s}s mid-answer")
                } else {
                    format!("Agent produced no output within {timeout_s}s — check the provider's account is still signed in")
                });
            }
        };
        let msg = match next {
            Ok(v) => v,
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break Ok((content, 0, 0)),
            Err(e) => break Err(e.to_string()),
        };
        started_ev = true;
        let method = msg["method"].as_str().unwrap_or("");
        match method {
            "item/agentMessage/delta" => {
                if let Some(d) = msg["params"]["delta"].as_str() {
                    content.push_str(d);
                }
            }
            "turn/completed" => {
                if msg["params"]["turn"]["status"] == "failed" {
                    let em = msg["params"]["turn"]["error"]["message"]
                        .as_str()
                        .unwrap_or("Codex turn failed");
                    break Err(em.to_string());
                }
                break Ok((content, 0, 0));
            }
            "error" => {
                if msg["params"]["willRetry"].as_bool() != Some(true) {
                    let em = msg["params"]["error"]["message"]
                        .as_str()
                        .unwrap_or("Codex error");
                    break Err(em.to_string());
                }
            }
            _ => {}
        }
    };
    rpc.close().await;
    res
}

async fn resolve_codex_home(s: &Server) -> Option<PathBuf> {
    if let Ok(picked) = crate::accounts::pick_account(s.clone(), "codex").await {
        if let Some(id) = picked["id"].as_str() {
            let id = id.to_string();
            if let Ok(Some(home)) = crate::api::db(s.clone(), move |db| {
                let acct = crate::accounts::store::account(db, "codex", &id)?.unwrap_or_default();
                Ok(acct["home"].as_str().map(PathBuf::from))
            })
            .await
            {
                return Some(home);
            }
        }
    }
    std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".codex")))
}

fn refuse_image_provider(provider_id: &str) -> Option<Response> {
    if !is_proxyable_provider(provider_id) {
        return Some(openai_error(
            StatusCode::NOT_FOUND,
            format!("Unknown provider \"{provider_id}\""),
        ));
    }
    if !IMAGE_CAPABLE.contains(&provider_id) {
        return Some(openai_error(
            StatusCode::BAD_REQUEST,
            format!("Provider \"{provider_id}\" cannot generate images. Supported: {}", IMAGE_CAPABLE.join(", ")),
        ));
    }
    None
}

fn list_images(root: &Path) -> HashMap<PathBuf, SystemTime> {
    let mut found = HashMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            let Ok(meta) = fs::metadata(&p) else {
                continue;
            };
            if meta.is_dir() {
                stack.push(p);
            } else if let Some(ext) = p.extension().and_then(|e| e.to_str()) {
                if matches!(
                    ext.to_ascii_lowercase().as_str(),
                    "png" | "jpg" | "jpeg" | "webp" | "gif"
                ) {
                    if let Ok(mtime) = meta.modified() {
                        found.insert(p, mtime);
                    }
                }
            }
        }
    }
    found
}

async fn run_image_turn(
    s: &Server,
    prompt: &str,
    model: Option<&str>,
    image_paths: &[String],
) -> Result<Vec<PathBuf>, Response> {
    let slot = acquire_slot(s).map_err(|msg| {
        with_retry_after(
            openai_error(StatusCode::TOO_MANY_REQUESTS, msg),
            BUSY_RETRY_AFTER_S,
        )
    })?;
    // Pin ONE Codex account home through the entire request (snapshot -> turn -> diff) so
    // round-robin never watches one account's `generated_images` while Codex writes to another.
    // A per-directory mutex guarantees two overlapping calls that land on the same `CODEX_HOME`
    // attribute their outputs cleanly, while two calls on different accounts run concurrently.
    let codex_home = resolve_codex_home(s).await;
    let root = codex_home
        .clone()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("generated_images");
    let dir_lock = s.proxy.image_dir_lock(&root);
    let _dir_guard = dir_lock.lock().await;
    let _ = fs::create_dir_all(&root);
    let before = list_images(&root);
    let cwd = proxy_workspace(&s.home);
    let res = run_codex_turn(&cwd, codex_home.as_deref(), prompt, model, image_paths).await;
    let (said, _, _) = match res {
        Ok(v) => v,
        Err(e) => {
            drop(_dir_guard);
            drop(slot);
            return Err(openai_error(StatusCode::BAD_GATEWAY, e));
        }
    };
    let mut produced: Vec<(PathBuf, SystemTime)> = list_images(&root)
        .into_iter()
        .filter(|(p, m)| before.get(p) != Some(m))
        .collect();
    produced.sort_by(|a, b| b.1.cmp(&a.1));
    drop(_dir_guard);
    drop(slot);
    if produced.is_empty() {
        let snippet: String = said.trim().chars().take(400).collect();
        let display = if snippet.is_empty() {
            "(nothing)"
        } else {
            &snippet
        };
        return Err(openai_error(
            StatusCode::BAD_GATEWAY,
            format!("The agent produced no image. It replied: {display}"),
        ));
    }
    Ok(produced.into_iter().map(|(p, _)| p).collect())
}

fn images_response(paths: &[PathBuf]) -> Response {
    let data: Vec<Value> = paths
        .iter()
        .filter_map(|p| fs::read(p).ok())
        .map(|b| json!({ "b64_json": STANDARD.encode(b) }))
        .collect();
    json_response(
        StatusCode::OK,
        json!({
            "created": now_secs(),
            "data": data,
        }),
    )
}

pub async fn forward_image_generation(s: &Server, provider_id: &str, body: &Value) -> Response {
    if let Some(r) = refuse_image_provider(provider_id) {
        return r;
    }
    let prompt_text = body["prompt"].as_str().map(str::trim).unwrap_or("");
    if prompt_text.is_empty() {
        return openai_error(StatusCode::BAD_REQUEST, "prompt is required");
    }
    let count = body["n"].as_i64().unwrap_or(1).clamp(1, 4) as usize;
    let mut lines = vec![format!(
        "Generate {count} image{} using your built-in image generation tool.",
        if count > 1 { "s" } else { "" }
    )];
    if let Some(size) = body["size"].as_str().filter(|s| !s.is_empty()) {
        lines.push(format!("Target size: {size}."));
    }
    lines.push(format!("Subject: {}", body["prompt"].as_str().unwrap_or("")));
    lines.push(
        "Do not write any files yourself and do not run shell commands. Reply with only the word DONE."
            .to_string(),
    );
    match run_image_turn(s, &lines.join("\n"), body["model"].as_str(), &[]).await {
        Ok(paths) => images_response(&paths[..paths.len().min(count)]),
        Err(resp) => resp,
    }
}

pub async fn forward_image_edit(s: &Server, provider_id: &str, body: &Value) -> Response {
    if let Some(r) = refuse_image_provider(provider_id) {
        return r;
    }
    let image = body["image"].as_str().unwrap_or("");
    if image.is_empty() {
        return openai_error(StatusCode::BAD_REQUEST, "image is required");
    }
    let prompt_text = body["prompt"].as_str().map(str::trim).unwrap_or("");
    if prompt_text.is_empty() {
        return openai_error(StatusCode::BAD_REQUEST, "prompt is required");
    }
    let count = body["n"].as_i64().unwrap_or(1).clamp(1, 4) as usize;
    let (bytes, ext) = decode_image_payload(image);
    if bytes.is_empty() {
        return openai_error(StatusCode::BAD_REQUEST, "image is not valid base64");
    }
    let Ok(dir) = tempfile::Builder::new().prefix("ppm-img-in-").tempdir() else {
        return openai_error(StatusCode::BAD_GATEWAY, "Failed to create temp directory");
    };
    let in_path = dir.path().join(format!("input{ext}"));
    if fs::write(&in_path, &bytes).is_err() {
        return openai_error(StatusCode::BAD_GATEWAY, "Failed to stage image");
    }
    let prompt = format!(
        "Edit the attached image using your built-in image generation tool.\nRequested change: {}\nPreserve everything the request does not ask you to change.\nDo not write any files yourself and do not run shell commands. Reply with only the word DONE.",
        body["prompt"].as_str().unwrap_or("")
    );
    let in_str = in_path.to_string_lossy().into_owned();
    let res = run_image_turn(s, &prompt, body["model"].as_str(), &[in_str]).await;
    drop(dir);
    match res {
        Ok(paths) => images_response(&paths[..paths.len().min(count)]),
        Err(resp) => resp,
    }
}

#[cfg(test)]
mod sdk_bridge_tests {
    use super::*;

    /// TS `buildSdkEnv` + the bridge's `query()` options (`proxy-sdk-bridge.ts`): one turn, the mapped model, the
    /// system prompt only when there is one, partial messages only when streaming, no cwd and no CLI path.
    #[test]
    fn sdk_bridge_options_are_ts_forward_via_sdk_s() {
        let o = sdk_bridge_options("haiku", Some(""), "sk-ant-oat01-x", false);
        let mut keys: Vec<&str> = o.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["env", "maxTurns", "model"]);
        assert_eq!((o["maxTurns"].clone(), o["model"].clone()), (json!(1), json!("haiku")));
        assert_eq!(o["env"]["CLAUDE_CODE_OAUTH_TOKEN"], "sk-ant-oat01-x");
        assert_eq!((o["env"]["ANTHROPIC_API_KEY"].clone(), o["env"]["ANTHROPIC_BASE_URL"].clone()), (json!(""), json!("")));
        // An API key account (the OpenAI bridge takes any): the key goes in `ANTHROPIC_API_KEY`, as TS `buildSdkEnv`.
        let k = sdk_bridge_options("sonnet", None, "sk-ant-api03-x", false);
        assert_eq!(k["env"]["ANTHROPIC_API_KEY"], "sk-ant-api03-x");
        assert_eq!((k["env"]["CLAUDE_CODE_OAUTH_TOKEN"].clone(), k["env"]["ANTHROPIC_BASE_URL"].clone()), (json!(""), json!("")));
        let s = sdk_bridge_options("opus", Some("Be terse."), "t", true);
        assert_eq!((s["systemPrompt"].clone(), s["includePartialMessages"].clone()), (json!("Be terse."), json!(true)));
    }
}

#[cfg(test)]
mod codex_models_tests {
    use super::*;
    use crate::accounts::{codex_login_for_listing, CodexListingLogin};
    use crate::chat::codex_catalog::Loaded;
    use axum::body::to_bytes;
    use axum::http::header;

    async fn read_json_response(resp: Response) -> (StatusCode, Option<String>, Option<String>, Value) {
        let status = resp.status();
        let content_type = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let acao = resp
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        let body = serde_json::from_slice(&bytes).unwrap();
        (status, content_type, acao, body)
    }

    fn seed_codex_account(s: &Server, id: &str, home: &str, daily_guard_enabled: bool) {
        let db = s._db_anchor.lock().unwrap();
        let acct = json!({
            "id": id,
            "label": id,
            "type": "chatgpt",
            "home": home,
            "status": "active",
            "dailyGuardEnabled": daily_guard_enabled,
        });
        db.execute(
            "INSERT INTO managed_accounts(provider,id,metadata,credentials) VALUES('codex',?1,?2,'')",
            rusqlite::params![id, acct.to_string()],
        )
        .unwrap();
    }

    async fn wait_refresh_idle(s: &Server) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while s.codex_models.has_pending() {
            assert!(tokio::time::Instant::now() < deadline, "background model refresh did not settle");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// ppm/128: `GET /proxy/codex/v1/models` reads the shared `codex_catalog` cache (`model_rows`) and returns
    /// TS's OpenAI list shape `{ object: "list", data: [{ id, object: "model", owned_by: "codex" }] }`.
    #[tokio::test]
    async fn codex_proxy_models_returns_cached_catalog_in_openai_list_shape() {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        let seeded = vec![
            json!({"value": "gpt-5.4", "label": "GPT-5.4", "isDefault": true}),
            json!({"value": "gpt-5.3-codex", "label": "GPT-5.3-Codex"}),
        ];
        s.codex_models
            .list(move || async move { Loaded::Read(seeded) })
            .await;

        let expected = json!({
            "object": "list",
            "data": [
                { "id": "gpt-5.4", "object": "model", "owned_by": "codex" },
                { "id": "gpt-5.3-codex", "object": "model", "owned_by": "codex" }
            ]
        });

        let (status, ct, acao, body) =
            read_json_response(provider_models_response(&s, "codex", tmp.path()).await).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(ct.as_deref(), Some("application/json"));
        assert_eq!(acao.as_deref(), Some("*"));
        assert_eq!(body, expected);

        // When codex is installed on this host, also exercise the full HTTP route `/proxy/codex/v1/models`.
        if is_proxyable_provider("codex") {
            use axum::http::Request;
            use tower::ServiceExt;
            {
                let db = s._db_anchor.lock().unwrap();
                db.execute(
                    "INSERT INTO config(key,value) VALUES('proxy_enabled','true'),('proxy_auth_key','test-key') ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                    [],
                )
                .unwrap();
            }
            let app = super::super::routes().with_state(s.clone());
            let req = Request::builder()
                .method("GET")
                .uri("/proxy/codex/v1/models")
                .header("authorization", "Bearer test-key")
                .body(Body::empty())
                .unwrap();
            let (status, ct, acao, body) = read_json_response(app.oneshot(req).await.unwrap()).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(ct.as_deref(), Some("application/json"));
            assert_eq!(acao.as_deref(), Some("*"));
            assert_eq!(body, expected);
        }
    }

    /// ppm/128: when `codex_login_for_listing` is `None` (all enabled accounts signed out, or all held back by
    /// their daily guard), TS answers `200 { object: "list", data: [] }` with no cached list, and keeps/returns
    /// the last cached list when one exists without spawning an app-server.
    #[tokio::test]
    async fn codex_proxy_models_when_listing_login_is_none_matches_ts() {
        // Case 1: every enabled account is signed out.
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        seed_codex_account(&s, "c0", "/homes/c0", false);
        s.account_codex.refuse("c0", None);
        assert_eq!(codex_login_for_listing(&s).await.unwrap(), CodexListingLogin::None);

        let (status, _, _, body) =
            read_json_response(provider_models_response(&s, "codex", tmp.path()).await).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!({ "object": "list", "data": [] }));

        // With a stale cached list, login `None` keeps and answers that list (TS `this.modelsCache.models`).
        let kept = vec![json!({"value": "gpt-5.4", "label": "GPT-5.4"})];
        s.codex_models
            .list(move || async move { Loaded::Read(kept) })
            .await;
        s.codex_models.expire();

        let expected = json!({
            "object": "list",
            "data": [{ "id": "gpt-5.4", "object": "model", "owned_by": "codex" }]
        });
        let (status, _, _, body) =
            read_json_response(provider_models_response(&s, "codex", tmp.path()).await).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, expected);
        wait_refresh_idle(&s).await;

        let (status, _, _, body) =
            read_json_response(provider_models_response(&s, "codex", tmp.path()).await).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, expected, "stale list stands after login-none refresh");
        wait_refresh_idle(&s).await;

        // Case 2: every enabled account is held back by its daily guard (Monday 2026-12-07 10:00Z, 30% > 20%).
        let tmp2 = tempfile::tempdir().unwrap();
        let s2 = crate::test_server(tmp2.path());
        s2.account_codex.set_clock(1_796_637_600_000);
        seed_codex_account(&s2, "c1", "/homes/c1", true);
        s2.account_codex.set_quota(
            "c1",
            json!({"sevenDay": 0.3, "weekly": {"utilization": 0.3, "windowHours": 168.0, "resetsAt": "2026-12-14T00:00:00Z"}}),
        );
        assert_eq!(codex_login_for_listing(&s2).await.unwrap(), CodexListingLogin::None);

        let (status, _, _, body) =
            read_json_response(provider_models_response(&s2, "codex", tmp2.path()).await).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!({ "object": "list", "data": [] }));
    }

    /// ppm/128: a failed or empty catalog read still answers 200 OpenAI list shape, empty when nothing is cached
    /// and the kept list when a stale cache exists (matching TS `CodexProvider.loadModels`).
    #[tokio::test]
    async fn codex_proxy_models_empty_and_failed_reads_match_ts() {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        // A nonexistent cwd guarantees `read_models` fails immediately before running any external CLI.
        let missing_cwd = tmp.path().join("no-such-dir");

        let (status, _, _, body) =
            read_json_response(provider_models_response(&s, "codex", &missing_cwd).await).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!({ "object": "list", "data": [] }));

        // An empty read is not cached and answers `[]`.
        assert!(s.codex_models.list(|| async { Loaded::Read(vec![]) }).await.is_empty());
        let (status, _, _, body) =
            read_json_response(provider_models_response(&s, "codex", &missing_cwd).await).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!({ "object": "list", "data": [] }));

        // With a stale cached list, a failed read preserves it.
        let kept = vec![json!({"value": "gpt-5.3-codex", "label": "GPT-5.3-Codex"})];
        s.codex_models
            .list(move || async move { Loaded::Read(kept) })
            .await;
        s.codex_models.expire();

        let expected = json!({
            "object": "list",
            "data": [{ "id": "gpt-5.3-codex", "object": "model", "owned_by": "codex" }]
        });
        let (status, _, _, body) =
            read_json_response(provider_models_response(&s, "codex", &missing_cwd).await).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, expected);
        wait_refresh_idle(&s).await;

        let (status, _, _, body) =
            read_json_response(provider_models_response(&s, "codex", &missing_cwd).await).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, expected, "stale list stands after failed refresh");
        wait_refresh_idle(&s).await;
    }
}

#[cfg(all(test, unix))]
mod agent_chat_tests {
    use super::*;

    const FAKE_CLI: &str = r#"#!/usr/bin/env python3
import json, os, sys
here = os.path.dirname(os.path.abspath(__file__))
open(os.path.join(here, "argv.log"), "a").write(json.dumps(sys.argv[1:]) + "\n")
def send(o):
    sys.stdout.write(json.dumps(o) + "\n"); sys.stdout.flush()
def read():
    line = sys.stdin.readline()
    if not line: sys.exit(0)
    return json.loads(line)
init = read()
send({"type": "control_response", "response": {"subtype": "success", "request_id": init["request_id"], "response": {}}})
while True:
    m = read()
    if m.get("type") != "user": continue
    open(os.path.join(here, "prompt.json"), "w").write(json.dumps(m["message"]["content"]))
    sid = m["session_id"]
    send({"type": "stream_event", "session_id": sid, "parent_tool_use_id": None,
          "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "proxied"}}})
    send({"type": "assistant", "session_id": sid, "parent_tool_use_id": None, "uuid": "a1",
          "message": {"id": "m1", "role": "assistant", "content": [{"type": "text", "text": "proxied"}]}})
    send({"type": "result", "subtype": "success", "session_id": sid, "is_error": False, "result": "proxied",
          "usage": {"input_tokens": 3, "output_tokens": 5, "cache_read_input_tokens": 7, "cache_creation_input_tokens": 11},
          "modelUsage": {"claude-test": {"inputTokens": 3, "outputTokens": 5, "cacheReadInputTokens": 7, "cacheCreationInputTokens": 11, "contextWindow": 200000}}})
"#;

    /// cursor-agent (`-p <message> --output-format stream-json`): writes its argv and prompt down, names its session and
    /// answers `third-provider`.
    const FAKE_CURSOR_ANSWERING: &str = r#"#!/usr/bin/env python3
import json, os, sys
here = os.path.dirname(os.path.abspath(__file__))
open(os.path.join(here, "argv.log"), "a").write(json.dumps(sys.argv[1:]) + "\n")
def send(o):
    sys.stdout.write(json.dumps(o) + "\n"); sys.stdout.flush()
send({"type": "system", "subtype": "init", "session_id": "cursor-cli-session-1"})
send({"type": "assistant", "message": {"content": [{"type": "text", "text": "third-provider"}]}})
send({"type": "result", "subtype": "success"})
"#;

    /// The agent proxy's chat of a provider that is not Claude is deleted with every row that provider wrote for it.
    fn assert_no_chat_left(s: &Server) {
        let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
        let count = |table: &str| -> i64 { db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0)).unwrap() };
        let left = (count("chat_sessions"), count("internal_chats"), count("cursor_sessions"), count("antigravity_sessions"), count("other_chat_providers"));
        assert_eq!(left, (0, 0, 0, 0, 0), "chat_sessions, internal_chats, cursor_sessions, antigravity_sessions, other_chat_providers");
        assert!(s.chats.list_live().is_empty() && s.chats.running(None).is_empty());
    }

    /// ppm/119: a provider the registry holds besides Claude and Codex (TS `resolveProvider`) runs its proxy turn on the
    /// chat actor of that provider, in plan (the model is the provider's own setting, as in TS for cursor).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_cursor_proxy_turn_runs_on_the_cursor_actor_and_leaves_nothing_behind() {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path().join("home"));
        let workspace = proxy_workspace(&s.home);
        let cli_dir = tmp.path().join("cli");
        std::fs::create_dir_all(&cli_dir).unwrap();
        let cli = cli_dir.join("fake-cursor-agent.py");
        crate::test_fake_script::write_fake_script(&cli, FAKE_CURSOR_ANSWERING);
        crate::chat::socket::set_test_cli(&workspace, cli.as_os_str());
        let mut streamed = String::new();
        let (text, _, _) = agent_chat_turn(&s, "cursor", "hello cursor", Some("auto"), |t| streamed.push_str(t), std::future::pending())
            .await
            .unwrap();
        assert_eq!((text.as_str(), streamed.as_str()), ("third-provider", "third-provider"));
        let argv = std::fs::read_to_string(cli_dir.join("argv.log")).unwrap();
        // TS `CliProviderBase` builds cursor-agent's `--model` from the provider's config alone, never the request's.
        assert!(argv.contains("hello cursor") && !argv.contains("\"auto\""), "the prompt, and not the request's model");
        assert!(!argv.contains("\"-f\""), "plan mode never forces writes");
        assert_no_chat_left(&s);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_antigravity_proxy_turn_runs_on_the_acp_actor_and_leaves_nothing_behind() {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path().join("home"));
        let workspace = proxy_workspace(&s.home);
        let cli_dir = tmp.path().join("cli");
        std::fs::create_dir_all(&cli_dir).unwrap();
        let cli = cli_dir.join("fake-agy.py");
        crate::test_fake_script::write_fake_script(&cli, include_str!("../../../tests/e2e/fixtures/send-now-fake-agy.py"));
        crate::chat::socket::set_test_cli(&workspace, cli.as_os_str());
        let (text, _, _) = agent_chat_turn(&s, "antigravity", "hello agy", None, |_| {}, std::future::pending()).await.unwrap();
        assert_eq!(text, "answer");
        let input: serde_json::Value = serde_json::from_str(std::fs::read_to_string(cli_dir.join("inputs.jsonl")).unwrap().lines().next().unwrap()).unwrap();
        assert!(input["text"].as_str().unwrap().contains("hello agy"));
        assert_no_chat_left(&s);
    }

    /// A provider name the proxy does not run on the actor is refused before any row is written.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_actor_opener_refuses_codex_and_unknown_providers_without_rows() {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path().join("home"));
        let folder = proxy_folder(&proxy_workspace(&s.home));
        for provider in ["codex", "mock", "nope"] {
            let id = uuid::Uuid::new_v4().to_string();
            assert!(crate::chat::socket::open_in_folder_for(s.clone(), id, folder.clone(), "x".into(), provider).await.is_err(), "{provider}");
        }
        assert_no_chat_left(&s);
    }

    /// TS `proxyableProviderIds`: the registered providers in registration order, `mock` never, Claude always.
    #[test]
    fn the_proxy_serves_every_registered_provider() {
        let rows = |ids: &[&str]| json!(ids.iter().map(|id| json!({"id": id})).collect::<Vec<_>>());
        assert_eq!(proxyable_ids_from(&rows(&["claude", "cursor", "antigravity", "codex"])), ["claude", "cursor", "antigravity", "codex"]);
        assert_eq!(proxyable_ids_from(&rows(&["antigravity", "codex", "mock"])), ["claude", "antigravity", "codex"]);
        assert_eq!(proxyable_ids_from(&rows(&[])), ["claude"]);
        for id in ["claude", "cursor", "antigravity", "codex"] {
            assert!(route_of(id).is_some(), "{id} has a route");
        }
        assert!(route_of("mock").is_none() && route_of("gemini").is_none());
        assert!(matches!(route_of("codex"), Some(Route::Codex)) && matches!(route_of("cursor"), Some(Route::Actor("cursor"))));
        assert_eq!(IMAGE_CAPABLE, ["codex"]);
    }

    #[test]
    fn an_agent_message_keeps_its_prompt_and_asks_for_no_ppm_tools() {
        let marker = "ask\n\n<ppm-assistant-provenance-v1>\nx\n</ppm-assistant-provenance-v1>";
        let m = agent_request(marker, Some("claude-opus-4-1")).message("c");
        assert_eq!((m["_internalOrigin"].as_str(), m["permissionMode"].as_str(), m["model"].as_str()), (Some("proxy"), Some("plan"), Some("claude-opus-4-1")));
        assert_eq!(m["_noPpmTools"], true);
        assert_eq!(m["content"], marker, "not neutralised");
        assert!(m.get("_maxTurns").is_none());
        assert_eq!(m["_oneMContext"], false, "a proxied model never gets [1m]");
        assert!(agent_request("x", Some("")).message("c").get("model").is_none());
    }

    /// D-d: the agent proxy's turn is a chat in its workspace, in plan with the request's model and no PPM tools, its prompt
    /// left as sent; the chat is deleted once the turn is over.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_agent_turn_runs_in_a_chat_of_its_own_and_deletes_it_after() {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path().join("home"));
        let workspace = proxy_workspace(&s.home);
        std::fs::create_dir_all(&workspace).unwrap();
        let cli_dir = tmp.path().join("cli");
        std::fs::create_dir_all(&cli_dir).unwrap();
        let cli = cli_dir.join("fake-claude.py");
        crate::test_fakes::write_fake(&cli, &FAKE_CLI);
        crate::chat::socket::set_test_cli(&workspace, cli.as_os_str());
        let marker = "ask\n\n<ppm-assistant-provenance-v1>\nkept\n</ppm-assistant-provenance-v1>";
        let mut streamed = String::new();
        let (text, input, output) = agent_chat_turn(&s, "claude", &format!("hello {marker}"), Some("claude-sonnet-4-5"), |t| streamed.push_str(t), std::future::pending())
            .await
            .unwrap();
        assert_eq!((text.as_str(), streamed.as_str()), ("proxied", "proxied"));
        assert_eq!((input, output), (3 + 7 + 11, 5));
        let sent: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(cli_dir.join("prompt.json")).unwrap()).unwrap();
        let prompt = match &sent {
            serde_json::Value::String(text) => text.clone(),
            blocks => blocks.as_array().into_iter().flatten().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join(""),
        };
        assert!(prompt.contains(marker), "the prompt is left as sent: {prompt}");
        assert!(!prompt.contains("ppm-shared-context"), "no shared context: {prompt}");
        let argv = std::fs::read_to_string(cli_dir.join("argv.log")).unwrap();
        // Asserted, never printed: a CLI's arguments can carry MCP tokens.
        assert!(argv.contains("\"--permission-mode\", \"plan\""), "plan mode");
        assert!(argv.contains("claude-sonnet-4-5"), "the request's model");
        assert!(!argv.contains("ppm-sessions") && !argv.contains("ppm-tabs"), "no PPM MCP servers");
        // Deleted afterwards: no row, no internal mark, no live chat.
        let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
        let left: i64 = db.query_row("SELECT count(*) FROM chat_sessions", [], |r| r.get(0)).unwrap();
        let marked: i64 = db.query_row("SELECT count(*) FROM internal_chats", [], |r| r.get(0)).unwrap();
        assert_eq!((left, marked), (0, 0));
        assert!(s.chats.list_live().is_empty() && s.chats.running(None).is_empty());
    }
}
