//! A chat's Claude CLI as a query on the SDK host (docs/design/sdk-host.md §6, step 4), behind the same
//! `claude::Connection` the turn loop reads: the frames Rust writes become host ops, and the host's events become the
//! frames the CLI would have written. Every decision in `chat/socket.rs` (approvals, hooks, policy) stays where it
//! is; only the transport changes (inventory A17: "decisions stay in Rust; only transport changes").
//!
//! | Rust writes (CLI stdin frame)                         | host op                                             |
//! |-------------------------------------------------------|-----------------------------------------------------|
//! | `{"type":"user",…}`                                   | `query.send {message}` (TS pushes it on the channel) |
//! | `control_request` `initialize`                        | `query.control initializationResult`                |
//! | `control_request` `interrupt`                         | `query.interrupt`                                   |
//! | `control_request` `background_tasks`                  | `query.control backgroundTasks [tool_use_id]`       |
//! | `control_request` `get_context_usage`                 | `query.control getContextUsage [{…}]`               |
//! | `control_request` `side_question`                     | `query.control askSideQuestion [question, {history}]` |
//! | `control_request` `set_permission_mode`               | `query.control setPermissionMode [mode]`            |
//! | `control_request` `stop_task`                         | `query.control stopTask [task_id]`                  |
//! | `control_request` `cancel_async_message`              | `query.control cancelAsyncMessage [message_uuid]`   |
//! | `control_response` (to a `can_use_tool`/`hook_callback`) | `reply` to the host's `call`                     |
//! | end of input                                          | `query.endInput`                                    |
//!
//! | host event                  | frame Rust reads                                                          |
//! |-----------------------------|---------------------------------------------------------------------------|
//! | `message`                   | the SDK message, as the CLI wrote it                                      |
//! | `call` `canUseTool`         | `control_request` `can_use_tool` (the CLI's field names)                  |
//! | `call` `hook`               | `control_request` `hook_callback` with `callback_id` = the hook's name    |
//! | `cancel`                    | `control_cancel_request`                                                  |
//! | `exit` / host death         | end of output                                                             |

use ppm_sdk_host::{HostError, QueryEvent, SdkHost};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};
use tokio::sync::watch;

/// How much of a frame the in-process pipes hold before a writer waits.
const PIPE_BYTES: usize = 1 << 20;

#[derive(Debug)]
struct StartupTimeout(String);
impl std::fmt::Display for StartupTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { self.0.fmt(f) }
}
impl std::error::Error for StartupTimeout {}
pub(crate) fn is_startup_timeout(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|cause|cause.is::<StartupTimeout>())
}
fn open_error(error: HostError) -> io::Error {
    match error {
        HostError::Op{code,message} if code=="startup_timeout" => io::Error::new(io::ErrorKind::TimedOut,StartupTimeout(message)),
        error => io::Error::other(format!("Claude is unavailable: {error}")),
    }
}

#[cfg(test)]
#[test]
fn startup_timeout_is_typed_independently_of_its_message() {
    let error=open_error(HostError::Op{code:"startup_timeout".into(),message:"different wording".into()});
    assert!(is_startup_timeout(&error));
    assert_eq!(error.kind(),io::ErrorKind::TimedOut);
    assert!(!is_startup_timeout(&open_error(HostError::Unavailable("startup_timeout".into()))));
}

/// A closed CLI's grace before the host SIGKILLs its group, counted from `query.close`: the SDK's own schedule, which
/// is all TS gives a closed CLI. `close()` ends the CLI's input, SIGTERMs it 2 s later and SIGKILLs it 5 s after
/// that (`sdk.mjs`, `jXe=2000`), so the group is never killed before the SDK has given up on the CLI itself.
const CANCEL_GRACE_MS: u64 = 7000;

/// When the host SIGTERMs a CLI a Stop or a dropped link closed, counted from `query.close`, where the SDK waits 2 s.
/// Measured with the real CLI (docs/design/sdk-host-stop-measure.md): it leaves the same transcript, and the message
/// after a Stop waits 0.1–0.2 s instead of 2. [`CANCEL_GRACE_MS`] stays the SDK's 7 s: a CLI that ignores SIGTERM is
/// still killed then, and one that honours it now has 6.9 s to write the end of its turn instead of 5.
const STOP_SIGTERM_MS: u64 = 100;

/// How long an open waits for its session's previous CLI to finish closing before the no-overlap rule kills it.
/// Just past the grace: only a CLI the grace kill ends makes the open wait this long. Measured (real CLI 2.1.322): an
/// idle CLI exits within 15 ms of its input closing, one stopped mid-turn ~10 ms after its SIGTERM (~120 ms with a tool
/// running), which [`STOP_SIGTERM_MS`] now sends at 100 ms.
const CLOSING_WAIT: std::time::Duration = std::time::Duration::from_millis(CANCEL_GRACE_MS + 1000);

/// Sessions whose CLI was sent `query.close` and has not been seen to exit yet: `Some(exited)` once the close is
/// answered, `exited` saying whether the host saw the CLI exit (`close_exited`).
static CLOSING: std::sync::LazyLock<Mutex<HashMap<String, watch::Receiver<Option<bool>>>>> = std::sync::LazyLock::new(Default::default);

/// How each session's last answered close ended, until `wait_for_confirmed_close` reads it: a fast close is answered
/// and gone from [`CLOSING`] before its caller gets to wait on it.
static CLOSED: std::sync::LazyLock<Mutex<HashMap<String, bool>>> = std::sync::LazyLock::new(Default::default);

/// Whether `query.close`'s answer says the CLI exited. An error, or `exited: false` (the host stopped waiting a second
/// after its kill, `queries.ts` `close`), does not: that CLI may still be writing its transcript.
fn close_exited<E>(answer: &Result<Value, E>) -> bool {
    matches!(answer, Ok(v) if v["exited"] == true)
}

/// Sends `query.close` without waiting for it, and lets the session's next open wait for it instead: a CLI left to
/// exit on SIGTERM writes the end of its transcript (TS's next query never kills the previous CLI), where the
/// no-overlap rule would SIGKILL it the moment the next message opens the session again.
fn close_in_background(host: SdkHost, session: String, q: String, args: Value, forget: bool) {
    let (done, rx) = watch::channel(None::<bool>);
    CLOSING.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(session.clone(), rx.clone());
    let spawn = async move {
        let exited = close_exited(&host.request("query.close", args).await);
        if forget {
            host.forget_query(&q);
        }
        CLOSED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(session.clone(), exited);
        let _ = done.send(Some(exited));
        let mut closing = CLOSING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if closing.get(&session).is_some_and(|r| r.same_channel(&rx)) {
            closing.remove(&session);
        }
    };
    if let Ok(rt) = tokio::runtime::Handle::try_current() {
        rt.spawn(spawn);
    }
}

/// Waits (at most [`CLOSING_WAIT`]) for a close sent for `session` to be answered.
pub(crate) async fn wait_for_close(session: &str) {
    let rx = CLOSING.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(session).cloned();
    if let Some(mut rx) = rx {
        let _ = tokio::time::timeout(CLOSING_WAIT, rx.wait_for(Option::is_some)).await;
    }
}

/// Waits (at most [`CLOSING_WAIT`]) for the close just sent for `session` and answers whether its CLI was seen to
/// exit. False when the host answered with an error or `exited: false`, when no answer came in time, or when no close
/// was sent: a caller about to rewrite that CLI's transcript must then leave it alone.
pub(crate) async fn wait_for_confirmed_close(session: &str) -> bool {
    confirmed_close_within(session, CLOSING_WAIT).await
}

async fn confirmed_close_within(session: &str, limit: std::time::Duration) -> bool {
    let rx = CLOSING.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(session).cloned();
    let Some(mut rx) = rx else {
        return CLOSED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(session).unwrap_or(false);
    };
    let answered = match tokio::time::timeout(limit, rx.wait_for(Option::is_some)).await {
        Ok(Ok(outcome)) => *outcome,
        _ => None,
    };
    if answered.is_some() {
        CLOSED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(session);
    }
    answered.unwrap_or(false)
}

/// What `query.open` is sent.
pub(crate) struct Open {
    pub(crate) host: SdkHost,
    /// The Claude session the CLI runs (`sessionId` or `resume`), for the no-overlap rule.
    pub(crate) session: String,
    /// TS `buildQueryOptions`' object (`claude_spawn::host_options`).
    pub(crate) options: Value,
    /// A chat's: the `initialize` request `capture::hooks` builds, whose `hooks` become `query.open`'s, with
    /// `canUseTool`. `None` for a prompt-less query (TS `openMcpControlQuery`, `supportedCommands`), which TS starts
    /// with neither hooks nor `canUseTool`.
    pub(crate) hooks_init: Option<Value>,
    /// A one-shot's or a proxy turn's prompt as a string (`query({prompt: string})`, `claude-complete-once.ts`,
    /// `proxy-sdk-bridge.ts`): the SDK writes it as the one user message itself. `None` for a streaming-input query.
    pub(crate) prompt: Option<String>,
}

/// How the query ended: `None` while it runs.
type Ended = Option<Result<(), String>>;

/// How long a reader that hit the end of the output waits for the reason the query ended.
const END_REASON_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// A death's message with the CLI's last stderr line after it, unless it already says it.
pub(crate) fn with_last_stderr(message: String, stderr: Option<&str>) -> String {
    match stderr {
        Some(line) if !message.contains(line) => format!("{message}: {line}"),
        _ => message,
    }
}

/// The host side of a connection: which query, its CLI's pid, how it ended.
pub(crate) struct HostLink {
    host: SdkHost,
    q: String,
    session: String,
    pid: Option<u32>,
    ended: watch::Receiver<Ended>,
    /// The host ended on purpose (an idle recycle, the server's own shutdown): PPM did it, nothing failed.
    on_purpose: Arc<AtomicBool>,
    /// `query.close` was sent (or need not be): dropping the link does not send it again.
    closed: bool,
    /// The CLI the query runs, and whether it went refusing one of PPM's flags.
    pub(crate) cli: std::path::PathBuf,
    pub(crate) refused: Arc<AtomicBool>,
}

impl HostLink {
    pub(crate) fn pid(&self) -> Option<u32> {
        self.pid
    }

    /// The query has ended (its CLI exited, or the host died).
    pub(crate) fn has_ended(&self) -> bool {
        self.ended.borrow().is_some()
    }

    /// The query ended because PPM ended the host on purpose, not because anything failed.
    pub(crate) fn ended_on_purpose(&self) -> bool {
        self.on_purpose.load(Ordering::SeqCst)
    }

    /// How the query ended, once its output has: the CLI's exit (code or signal, and its last stderr line) or why the
    /// host went. `None` when nothing is said within [`END_REASON_WAIT`].
    pub(crate) async fn end_reason(&self) -> Option<Result<(), String>> {
        let mut ended = self.ended.clone();
        let wait = async {
            loop {
                if let Some(result) = ended.borrow_and_update().clone() {
                    return Some(result);
                }
                if ended.changed().await.is_err() {
                    return None;
                }
            }
        };
        tokio::time::timeout(END_REASON_WAIT, wait).await.ok().flatten()
    }

    /// A Stop: TS `abortQuery` (`controller.done()`, `query.close()`) returns at once, so this sends `query.close`
    /// and does not wait for its answer. The host SIGTERMs the CLI at [`STOP_SIGTERM_MS`] (the SDK would at 2 s),
    /// the SDK SIGKILLs it at 7 s and the host SIGKILLs the group at [`CANCEL_GRACE_MS`], the same 7 s, not the 20 s
    /// it gives an exited CLI's group.
    pub(crate) fn close(&mut self) {
        if std::mem::replace(&mut self.closed, true) {
            return;
        }
        let args = json!({"q": self.q, "groupGraceMs": CANCEL_GRACE_MS, "sigtermAfterMs": STOP_SIGTERM_MS});
        close_in_background(self.host.clone(), self.session.clone(), self.q.clone(), args, false);
    }

    /// After the input ended: waits for the CLI to exit, as `child.wait()` does, and says how it went.
    pub(crate) async fn finish(mut self) -> io::Result<()> {
        let mut ended = self.ended.clone();
        let result = loop {
            if let Some(result) = ended.borrow_and_update().clone() {
                break result;
            }
            if ended.changed().await.is_err() {
                break Err("Claude exited unsuccessfully".to_owned());
            }
        };
        self.closed = true;
        let _ = self.host.request("query.close", json!({"q": self.q})).await;
        result.map_err(io::Error::other)
    }
}

impl Drop for HostLink {
    /// A connection dropped without `cancel`/`finish` (a warm CLI evicted, a turn's task cut) ends its query, as
    /// `kill_on_drop` ends a child, with a Stop's 7 s grace: the session's next open waits for this close.
    fn drop(&mut self) {
        if self.closed {
            return;
        }
        let args = json!({"q": self.q, "groupGraceMs": CANCEL_GRACE_MS, "sigtermAfterMs": STOP_SIGTERM_MS});
        close_in_background(self.host.clone(), self.session.clone(), self.q.clone(), args, true);
    }
}

/// `capture::hooks`' `initialize` request as `query.open`'s `hooks`: each matcher's `hookCallbackIds` become the
/// names the host calls back with, so Rust sees the same `callback_id`s it registered.
pub(crate) fn host_hooks(hooks_init: &Value) -> Value {
    let mut out = serde_json::Map::new();
    for (event, matchers) in hooks_init["hooks"].as_object().into_iter().flatten() {
        let list: Vec<Value> = matchers
            .as_array()
            .into_iter()
            .flatten()
            .map(|m| {
                let mut spec = serde_json::Map::new();
                if let Some(matcher) = m.get("matcher") {
                    spec.insert("matcher".into(), matcher.clone());
                }
                if let Some(timeout) = m.get("timeout") {
                    spec.insert("timeout".into(), timeout.clone());
                }
                spec.insert("callbacks".into(), m["hookCallbackIds"].clone());
                Value::Object(spec)
            })
            .collect();
        out.insert(event.clone(), Value::Array(list));
    }
    // TS `buildToolHooks`' `UserPromptSubmit: [{ hooks: [userPromptSubmit] }]`: the CLI names each turn it starts
    // (design step 5, `chat/prompt_turn_binder.rs`).
    out.insert("UserPromptSubmit".into(), json!([{"callbacks": [PROMPT_TURN_HOOK]}]));
    Value::Object(out)
}

/// The callback name the `UserPromptSubmit` hook comes back to Rust under (`socket.rs`).
pub(crate) const PROMPT_TURN_HOOK: &str = "prompt-turn";

/// A `call` as the control request the CLI writes for it (the SDK's mapping, read backwards).
fn call_frame(id: &str, call: &Value) -> Value {
    match call["kind"].as_str() {
        Some("hook") => json!({"type": "control_request", "request_id": id, "request": {
            "subtype": "hook_callback", "callback_id": call["name"], "input": call["input"], "tool_use_id": call["toolUseID"]}}),
        _ => {
            let ctx = &call["ctx"];
            let mut request = json!({"subtype": "can_use_tool", "tool_name": call["tool"], "input": call["input"]});
            for (from, to) in [
                ("toolUseID", "tool_use_id"),
                ("suggestions", "permission_suggestions"),
                ("blockedPath", "blocked_path"),
                ("decisionReason", "decision_reason"),
                ("agentID", "agent_id"),
                ("title", "title"),
                ("displayName", "display_name"),
                ("description", "description"),
            ] {
                if let Some(v) = ctx.get(from).filter(|v| !v.is_null()) {
                    request[to] = v.clone();
                }
            }
            json!({"type": "control_request", "request_id": id, "request": request})
        }
    }
}

type ReadBack = fn(Value) -> Value;

fn as_is(v: Value) -> Value {
    v
}
fn value(v: Value) -> Value {
    v["value"].clone()
}
/// `backgroundTasks(id)` answers `response.backgrounded ?? true`.
fn backgrounded(v: Value) -> Value {
    json!({"backgrounded": v["value"]})
}
/// `askSideQuestion` answers null for the CLI's `response: null`, else `{response, synthetic, …}`.
fn side_answer(v: Value) -> Value {
    if v["value"].is_null() {
        json!({"response": null})
    } else {
        v["value"].clone()
    }
}

/// `mcpServerStatus()` answers the CLI's `response.mcpServers`; Rust reads the CLI's `{mcpServers}`.
fn mcp_servers(v: Value) -> Value {
    json!({"mcpServers": v["value"]})
}
/// `supportedCommands()` answers the commands; Rust reads them as the `initialize` answer's `commands`.
fn commands(v: Value) -> Value {
    json!({"commands": v["value"]})
}
/// `cancelAsyncMessage(uuid)` answers the CLI's `response.cancelled`; Rust reads the CLI's `{cancelled}`.
fn cancelled(v: Value) -> Value {
    json!({"cancelled": v["value"]})
}
/// `reconnectMcpServer()` answers nothing; the CLI answered an empty success.
fn nothing(_: Value) -> Value {
    json!({})
}

/// A control request Rust sends the CLI, as the host op TS's `Query` method makes, and how its answer reads back.
fn control_op(q: &str, request: &Value) -> Option<(&'static str, Value, ReadBack)> {
    Some(match request["subtype"].as_str()? {
        "initialize" => ("query.control", json!({"q": q, "method": "initializationResult"}), value as ReadBack),
        "interrupt" => ("query.interrupt", json!({"q": q}), as_is as ReadBack),
        "background_tasks" => (
            "query.control",
            json!({"q": q, "method": "backgroundTasks", "args": request.get("tool_use_id").filter(|v| !v.is_null()).into_iter().collect::<Vec<_>>()}),
            backgrounded as ReadBack,
        ),
        // TS `setLivePermissionMode`: `setPermissionMode(mode)` switches the running CLI, a turn in progress included; it
        // answers nothing, and a CLI that refuses (a switch to Bypass it was not started allowing) fails the call.
        "set_permission_mode" => ("query.control", json!({"q": q, "method": "setPermissionMode", "args": [request["mode"]]}), nothing as ReadBack),
        // TS `stopBackgroundTask`: `stopTask(taskId)`, which answers nothing; the CLI reports the task's end itself.
        "stop_task" => ("query.control", json!({"q": q, "method": "stopTask", "args": [request["task_id"]]}), nothing as ReadBack),
        // TS `cancelQueuedMessage`: `cancelAsyncMessage(queueId)`, true only when the CLI had not started reading it.
        "cancel_async_message" => (
            "query.control",
            json!({"q": q, "method": "cancelAsyncMessage", "args": [request["message_uuid"]]}),
            cancelled as ReadBack,
        ),
        // TS `readEffortStatus`: `getSettings()`, the effort the CLI really sends and the settings sources it read.
        "get_settings" => ("query.control", json!({"q": q, "method": "getSettings"}), value as ReadBack),
        "get_context_usage" => {
            let mut opts = request.clone();
            if let Some(o) = opts.as_object_mut() {
                o.remove("subtype");
            }
            ("query.control", json!({"q": q, "method": "getContextUsage", "args": [opts]}), value as ReadBack)
        }
        "side_question" => (
            "query.control",
            json!({"q": q, "method": "askSideQuestion", "args": [request["question"], {"history": request.get("history").cloned().unwrap_or(json!([]))}]}),
            side_answer as ReadBack,
        ),
        // Step 6, slash discovery (`sdk-commands.ts`): `supportedCommands()`, which no CLI request names; Rust sends this
        // made-up subtype only to a query on the host.
        "supported_commands" => ("query.control", json!({"q": q, "method": "supportedCommands"}), commands as ReadBack),
        // Step 6, `mcp-control-query.ts`: the MCP sign-in and status calls TS makes on a prompt-less query.
        "mcp_status" => ("query.control", json!({"q": q, "method": "mcpServerStatus"}), mcp_servers as ReadBack),
        "mcp_reconnect" => ("query.control", json!({"q": q, "method": "reconnectMcpServer", "args": [request["serverName"]]}), nothing as ReadBack),
        "mcp_authenticate" => {
            // `mcpAuthenticate(serverName, redirectUri)`: TS passes `undefined` when there is no custom redirect.
            let mut args = vec![request["serverName"].clone()];
            if let Some(redirect) = request.get("redirectUri").filter(|v| !v.is_null()) {
                args.push(redirect.clone());
            }
            ("query.control", json!({"q": q, "method": "mcpAuthenticate", "args": args}), value as ReadBack)
        }
        "mcp_oauth_callback_url" => (
            "query.control",
            json!({"q": q, "method": "mcpSubmitOAuthCallbackUrl", "args": [request["serverName"], request["callbackUrl"]]}),
            value as ReadBack,
        ),
        _ => return None,
    })
}

/// Opens the query and starts the pump between Rust's frames and the host. Returns the link, the writer Rust sends
/// CLI frames into and the reader it reads CLI frames from.
pub(crate) async fn open(open: Open) -> io::Result<(HostLink, DuplexStream, DuplexStream)> {
    let Open { host, session, options, hooks_init, prompt } = open;
    // A Stop or a dropped link left its CLI exiting on SIGTERM: let it finish before the no-overlap rule below.
    wait_for_close(&session).await;
    // §3, "No two CLIs on one session": the session's last CLI must be gone before another opens it.
    host.ensure_session_free(&session).await.map_err(|e| io::Error::other(e.to_string()))?;
    let cli = std::path::PathBuf::from(options["pathToClaudeCodeExecutable"].as_str().unwrap_or("claude"));
    let q = uuid::Uuid::new_v4().to_string();
    let events = host.watch_query(&q, Some(&session));
    let mut ask = json!({"q": q, "options": options, "stderr": true});
    if let Some(prompt) = prompt {
        ask["prompt"] = Value::from(prompt);
    }
    if let Some(init) = &hooks_init {
        ask["hooks"] = host_hooks(init);
        ask["canUseTool"] = json!(true);
    }
    let opened = host.request("query.open", ask).await;
    let opened = match opened {
        Ok(v) => v,
        Err(e) => {
            host.forget_query(&q);
            return Err(open_error(e));
        }
    };
    let pid = opened["pid"].as_u64().and_then(|p| u32::try_from(p).ok());
    Ok(link_up(host, q, session, pid, cli, events))
}

/// The pump between the host's events and the frames Rust reads and writes, with the link that says how it ended.
fn link_up(
    host: SdkHost,
    q: String,
    session: String,
    pid: Option<u32>,
    cli: std::path::PathBuf,
    events: tokio::sync::mpsc::UnboundedReceiver<QueryEvent>,
) -> (HostLink, DuplexStream, DuplexStream) {
    let (rust_in, pump_in) = tokio::io::duplex(PIPE_BYTES);
    let (pump_out, rust_out) = tokio::io::duplex(PIPE_BYTES);
    let (ended_tx, ended) = watch::channel(None);
    let on_purpose = Arc::new(AtomicBool::new(false));
    let refused = Arc::new(AtomicBool::new(false));
    let pump = Pump { host: host.clone(), q: q.clone(), gens: Arc::new(Mutex::new(HashMap::new())), on_purpose: on_purpose.clone(), refused: refused.clone() };
    tokio::spawn(pump.run(events, pump_in, pump_out, ended_tx));
    (HostLink { host, q, session, pid, ended, on_purpose, closed: false, cli, refused }, rust_in, rust_out)
}

#[derive(Clone)]
struct Pump {
    host: SdkHost,
    q: String,
    /// The generation of each call Rust has not answered yet, by its id.
    gens: Arc<Mutex<HashMap<String, u64>>>,
    /// Set before the output ends when the host went on purpose: [`HostLink::ended_on_purpose`].
    on_purpose: Arc<AtomicBool>,
    /// Set before the output ends: [`HostLink::refused`].
    refused: Arc<AtomicBool>,
}

impl Pump {
    async fn run(
        self,
        mut events: tokio::sync::mpsc::UnboundedReceiver<QueryEvent>,
        input: DuplexStream,
        output: DuplexStream,
        ended: watch::Sender<Ended>,
    ) {
        let out = Arc::new(tokio::sync::Mutex::new(Some(output)));
        let reader = tokio::spawn(self.clone().read_rust(input, out.clone()));
        let mut end_error: Option<String> = None;
        // The CLI's last stderr line: what a death says when the exit code does not.
        let mut last_stderr: Option<String> = None;
        // On Unix the CLI's exit can arrive before the SDK's iterator has handed over the last messages it read; the
        // output ends once both the stream and the process have ended (or a short while after the exit).
        let (mut stream_ended, mut exited): (bool, Option<Result<(), String>>) = (false, None);
        let mut after_exit: Option<std::pin::Pin<Box<tokio::time::Sleep>>> = None;
        loop {
            let event = tokio::select! {
                event = events.recv() => match event { Some(event) => event, None => break },
                _ = async { after_exit.as_mut().expect("armed").await }, if after_exit.is_some() => break,
            };
            match event {
                QueryEvent::Message(msg) => write_frame(&out, &msg).await,
                QueryEvent::Call { gen, id, call } => {
                    self.gens.lock().unwrap().insert(id.clone(), gen);
                    write_frame(&out, &call_frame(&id, &call)).await;
                }
                QueryEvent::Cancel { id, .. } => {
                    self.gens.lock().unwrap().remove(&id);
                    write_frame(&out, &json!({"type": "control_cancel_request", "request_id": id})).await;
                }
                QueryEvent::End { error } => {
                    end_error = error.and_then(|e| e.as_str().map(str::to_owned));
                    stream_ended = true;
                    if exited.is_some() {
                        break;
                    }
                }
                QueryEvent::Exit { code, signal } => {
                    exited = Some(if code == Some(0) {
                        Ok(())
                    } else {
                        Err(match (code, signal) {
                            (Some(code), _) => format!("Claude exited unsuccessfully (exit {code})"),
                            (None, Some(signal)) => format!("Claude exited unsuccessfully ({signal})"),
                            _ => "Claude exited unsuccessfully".to_owned(),
                        })
                    });
                    if stream_ended {
                        break;
                    }
                    after_exit = Some(Box::pin(tokio::time::sleep(std::time::Duration::from_secs(5))));
                }
                QueryEvent::HostDied { message, .. } => {
                    self.on_purpose.store(ppm_sdk_host::host_ended_on_purpose(&message), Ordering::SeqCst);
                    let _ = ended.send(Some(Err(message)));
                    break;
                }
                QueryEvent::TooLarge => {
                    log_warn!("sdk-host", "a Claude message over 1 GiB was dropped (q {})", self.q);
                }
                QueryEvent::Stderr(line) => {
                    let line = crate::claude::refusal_text(&crate::chat::background_wake::strip_ansi(&line));
                    if !line.is_empty() && !crate::claude::is_suggestion(&line) {
                        last_stderr = Some(line);
                    }
                }
                QueryEvent::Spawned { .. } => {}
            }
        }
        if let Some(result) = exited {
            if result.is_err() && last_stderr.as_deref().is_some_and(crate::claude::refused_an_option) {
                self.refused.store(true, Ordering::SeqCst);
            }
            let _ = ended.send(Some(result.map_err(|e| with_last_stderr(end_error.clone().unwrap_or(e), last_stderr.as_deref()))));
        }
        // The output ends: Rust reads "Claude closed its output", as from a CLI that exited.
        out.lock().await.take();
        reader.abort();
        self.host.forget_query(&self.q);
        let _ = ended.send_if_modified(|e| {
            if e.is_none() {
                *e = Some(Err("Claude exited unsuccessfully".to_owned()));
                true
            } else {
                false
            }
        });
    }

    /// Rust's CLI frames, as host ops.
    async fn read_rust(self, input: DuplexStream, out: Arc<tokio::sync::Mutex<Option<DuplexStream>>>) {
        let mut lines = BufReader::new(input).lines();
        loop {
            let line = match lines.next_line().await {
                Ok(Some(line)) => line,
                _ => break,
            };
            let Ok(frame) = serde_json::from_str::<Value>(&line) else { continue };
            match frame["type"].as_str() {
                Some("user") => {
                    if let Err(e) = self.host.request("query.send", json!({"q": self.q, "message": frame})).await {
                        log_warn!("sdk-host", "a message to Claude was not delivered: {e}");
                    }
                }
                Some("control_response") => {
                    let response = &frame["response"];
                    let Some(id) = response["request_id"].as_str() else { continue };
                    let Some(gen) = self.gens.lock().unwrap().remove(id) else { continue };
                    let result = if response["subtype"] == "error" {
                        Err(response["error"].as_str().unwrap_or("Claude refused the request").to_owned())
                    } else {
                        Ok(response["response"].clone())
                    };
                    // A reply for a dead generation is never sent (`Stale`): its card was withdrawn with the host.
                    let _ = self.host.reply(gen, &self.q, id, result);
                }
                Some("control_request") => {
                    let id = frame["request_id"].clone();
                    let this = self.clone();
                    let out = out.clone();
                    // Each answered on its own, so a slow `/context` never holds up a message behind it.
                    tokio::spawn(async move {
                        let answer = match control_op(&this.q, &frame["request"]) {
                            None => json!({"subtype": "error", "request_id": id, "error": "Unsupported control request"}),
                            Some((op, mut args, read)) => match {
                                // Named so a `control_cancel_request` for it can abort it (`query.abortControl`).
                                args["abortId"] = id.clone();
                                this.host.request(op, args).await
                            } {
                                Ok(v) => json!({"subtype": "success", "request_id": id, "response": read(v)}),
                                Err(e) => json!({"subtype": "error", "request_id": id, "error": op_message(e)}),
                            },
                        };
                        write_frame(&out, &json!({"type": "control_response", "response": answer})).await;
                    });
                }
                // Rust gave up on a request: abort its SDK call, whose signal makes the SDK send the CLI its own
                // `control_cancel_request` (TS aborts `askSideQuestion` the same way). Only `/btw` takes a signal.
                Some("control_cancel_request") => {
                    let host = self.host.clone();
                    let args = json!({"q": self.q, "abortId": frame["request_id"]});
                    tokio::spawn(async move {
                        let _ = host.request("query.abortControl", args).await;
                    });
                }
                _ => {}
            }
        }
        // Rust closed the input (`finish`): `controller.done()`.
        let _ = self.host.request("query.endInput", json!({"q": self.q})).await;
    }
}

fn op_message(e: HostError) -> String {
    match e {
        HostError::Op { message, .. } => message,
        other => other.to_string(),
    }
}

async fn write_frame(out: &tokio::sync::Mutex<Option<DuplexStream>>, frame: &Value) {
    let mut guard = out.lock().await;
    let Some(w) = guard.as_mut() else { return };
    let Ok(mut line) = serde_json::to_vec(frame) else { return };
    line.push(b'\n');
    if w.write_all(&line).await.is_err() {
        guard.take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A close for `session` as `close_in_background` registers it, answered by the test through the sender.
    fn pending_close(session: &str) -> watch::Sender<Option<bool>> {
        let (done, rx) = watch::channel(None);
        CLOSING.lock().unwrap().insert(session.to_owned(), rx);
        done
    }

    /// The close's answer as the spawned task gives it: recorded in `CLOSED`, sent, then dropped from `CLOSING`.
    fn answer_close(session: &str, done: &watch::Sender<Option<bool>>, exited: bool) {
        CLOSED.lock().unwrap().insert(session.to_owned(), exited);
        let _ = done.send(Some(exited));
        CLOSING.lock().unwrap().remove(session);
    }

    #[test]
    fn only_an_answer_saying_exited_confirms_a_close() {
        assert!(close_exited::<()>(&Ok(json!({"exited": true, "code": 0, "signal": null}))));
        // The host gave up a second after its kill: the CLI may still be alive.
        assert!(!close_exited::<()>(&Ok(json!({"exited": false, "code": null, "signal": null}))));
        assert!(!close_exited::<()>(&Ok(json!({}))));
        assert!(!close_exited(&Err::<Value, _>("host gone")));
    }

    #[tokio::test]
    async fn a_close_not_answered_in_time_is_not_confirmed() {
        let session = "ppm339-delayed-close";
        let done = pending_close(session);
        assert!(!confirmed_close_within(session, std::time::Duration::from_millis(50)).await, "no answer yet: not confirmed");
        // Answered later, within the wait: confirmed.
        let late = tokio::spawn({
            let session = session.to_owned();
            async move { confirmed_close_within(&session, std::time::Duration::from_secs(5)).await }
        });
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        answer_close(session, &done, true);
        assert!(late.await.unwrap());
    }

    #[tokio::test]
    async fn a_failed_close_is_not_confirmed_and_a_fast_one_is_read_once() {
        let failed = "ppm339-failed-close";
        let done = pending_close(failed);
        answer_close(failed, &done, false);
        assert!(!confirmed_close_within(failed, std::time::Duration::from_secs(1)).await, "exited: false is not an exit");
        // Answered before anyone waited: the outcome is read from CLOSED, once.
        let fast = "ppm339-fast-close";
        let done = pending_close(fast);
        answer_close(fast, &done, true);
        assert!(confirmed_close_within(fast, std::time::Duration::from_secs(1)).await);
        assert!(!confirmed_close_within(fast, std::time::Duration::from_secs(1)).await, "no close was sent since");
        // No close at all is not an exit either.
        assert!(!confirmed_close_within("ppm339-never-closed", std::time::Duration::from_millis(10)).await);
    }

    #[test]
    fn hooks_keep_rust_s_callback_names_matchers_and_timeouts() {
        // The same hooks in every mode: a chat's mode can change while its CLI runs, and the handlers ask the live mode.
        let init = crate::basic::file_changes::capture::hooks();
        let hooks = host_hooks(&init);
        assert_eq!(hooks["PreToolUse"][0], json!({"matcher": "Bash|PowerShell|Read|Write|Edit|MultiEdit|NotebookEdit|Grep", "callbacks": ["machine-guard"]}));
        assert_eq!(hooks["PreToolUse"][1], json!({"matcher": "Write|Edit|MultiEdit|NotebookEdit", "callbacks": ["capture-write"]}));
        assert_eq!(hooks["PreToolUse"][2]["callbacks"], json!(["heavy-gate"]));
        assert!(hooks["PreToolUse"][2]["timeout"].is_u64());
        assert_eq!(hooks["PreToolUse"][3], json!({"callbacks": ["approve-write"]}));
        assert_eq!(hooks["PreToolUse"][4]["callbacks"], json!(["hard-limit"]));
        // TS `buildToolHooks`: PostToolUse runs the shell hook, then the file-write hook.
        assert_eq!(hooks["PostToolUse"][0], json!({"matcher": "Bash|PowerShell", "callbacks": ["capture-shell"]}));
        assert_eq!(hooks["PostToolUse"][1]["callbacks"], json!(["capture-write"]));
        assert_eq!(hooks["PostToolUseFailure"], hooks["PostToolUse"]);
        assert_eq!(hooks["UserPromptSubmit"], json!([{"callbacks": ["prompt-turn"]}]), "TS buildToolHooks: no matcher");
    }

    #[test]
    fn calls_read_as_the_cli_s_control_requests() {
        let can = call_frame("c1", &json!({"kind": "canUseTool", "tool": "Bash", "input": {"command": "ls"},
            "ctx": {"toolUseID": "tu1", "suggestions": [{"type": "addRules"}], "blockedPath": null, "agentID": "a1"}}));
        assert_eq!(can, json!({"type": "control_request", "request_id": "c1", "request": {"subtype": "can_use_tool", "tool_name": "Bash",
            "input": {"command": "ls"}, "tool_use_id": "tu1", "permission_suggestions": [{"type": "addRules"}], "agent_id": "a1"}}));
        let hook = call_frame("c2", &json!({"kind": "hook", "event": "PreToolUse", "name": "approve-write",
            "input": {"hook_event_name": "PreToolUse", "tool_name": "Write"}, "toolUseID": "tu2"}));
        assert_eq!(hook["request"], json!({"subtype": "hook_callback", "callback_id": "approve-write",
            "input": {"hook_event_name": "PreToolUse", "tool_name": "Write"}, "tool_use_id": "tu2"}));
    }

    #[test]
    fn rust_s_control_requests_map_to_the_sdk_methods_and_read_back_as_the_cli_answered() {
        let (op, args, read) = control_op("q", &json!({"subtype": "background_tasks", "tool_use_id": "t"})).unwrap();
        assert_eq!((op, args["method"].as_str(), &args["args"]), ("query.control", Some("backgroundTasks"), &json!(["t"])));
        let (_, args, _) = control_op("q", &json!({"subtype": "background_tasks"})).unwrap();
        assert_eq!(args["args"], json!([]), "no id: TS calls backgroundTasks() with no argument");
        assert_eq!(read(json!({"value": false})), json!({"backgrounded": false}));
        let (_, args, read) = control_op("q", &json!({"subtype": "get_context_usage", "detail": "full"})).unwrap();
        assert_eq!(args["args"], json!([{"detail": "full"}]));
        assert_eq!(read(json!({"value": {"categories": []}})), json!({"categories": []}));
        let (op, args, read) = control_op("q", &json!({"subtype": "set_permission_mode", "mode": "bypassPermissions"})).unwrap();
        assert_eq!((op, args["method"].as_str(), &args["args"]), ("query.control", Some("setPermissionMode"), &json!(["bypassPermissions"])));
        assert_eq!(read(json!({"value": null})), json!({}), "the SDK answers nothing");
        let (op, args, read) = control_op("q", &json!({"subtype": "stop_task", "task_id": "bg-1"})).unwrap();
        assert_eq!((op, args["method"].as_str(), &args["args"]), ("query.control", Some("stopTask"), &json!(["bg-1"])));
        assert_eq!(read(json!({"value": null})), json!({}));
        let (op, args, read) = control_op("q", &json!({"subtype": "cancel_async_message", "message_uuid": "m-1"})).unwrap();
        assert_eq!((op, args["method"].as_str(), &args["args"]), ("query.control", Some("cancelAsyncMessage"), &json!(["m-1"])));
        assert_eq!(read(json!({"value": true})), json!({"cancelled": true}));
        assert_eq!(read(json!({"value": false})), json!({"cancelled": false}));
        let (_, args, read) = control_op("q", &json!({"subtype": "side_question", "question": "why"})).unwrap();
        assert_eq!(args["args"], json!(["why", {"history": []}]));
        assert_eq!(read(json!({"value": null})), json!({"response": null}));
        assert_eq!(read(json!({"value": {"response": "because", "synthetic": false}}))["response"], "because");
        let (op, _, _) = control_op("q", &json!({"subtype": "interrupt"})).unwrap();
        assert_eq!(op, "query.interrupt");
        let (_, args, read) = control_op("q", &json!({"subtype": "initialize", "hooks": {}})).unwrap();
        assert_eq!(args["method"], "initializationResult");
        assert_eq!(read(json!({"value": {"commands": []}})), json!({"commands": []}));
        assert!(control_op("q", &json!({"subtype": "get_usage"})).is_none(), "step 7 decides get_usage");
        let (_, args, read) = control_op("q", &json!({"subtype": "supported_commands"})).unwrap();
        assert_eq!(args, json!({"q": "q", "method": "supportedCommands"}));
        assert_eq!(read(json!({"value": [{"name": "compact"}]})), json!({"commands": [{"name": "compact"}]}));
        // Step 6: MCP sign-in and status, as `mcp-control-query.ts` calls them.
        let (_, args, read) = control_op("q", &json!({"subtype": "mcp_status"})).unwrap();
        assert_eq!(args, json!({"q": "q", "method": "mcpServerStatus"}));
        assert_eq!(read(json!({"value": [{"name": "a", "status": "connected"}]})), json!({"mcpServers": [{"name": "a", "status": "connected"}]}));
        let (_, args, read) = control_op("q", &json!({"subtype": "mcp_reconnect", "serverName": "a"})).unwrap();
        assert_eq!(args["args"], json!(["a"]));
        assert_eq!(read(json!({"value": null})), json!({}));
        let (_, args, read) = control_op("q", &json!({"subtype": "mcp_authenticate", "serverName": "a"})).unwrap();
        assert_eq!(args["args"], json!(["a"]), "no redirect: TS passes undefined");
        assert_eq!(read(json!({"value": {"requiresUserAction": false}})), json!({"requiresUserAction": false}));
        let (_, args, _) = control_op("q", &json!({"subtype": "mcp_authenticate", "serverName": "a", "redirectUri": "https://x/cb"})).unwrap();
        assert_eq!(args["args"], json!(["a", "https://x/cb"]));
        let (_, args, _) = control_op("q", &json!({"subtype": "mcp_oauth_callback_url", "serverName": "a", "callbackUrl": "https://x/cb?code=1"})).unwrap();
        assert_eq!(args, json!({"q": "q", "method": "mcpSubmitOAuthCallbackUrl", "args": ["a", "https://x/cb?code=1"]}));
    }

    /// A connection over a pump the test feeds by hand: what the host says is exactly what is sent. The host itself
    /// never starts (its script does not exist), which the pump does not need.
    fn hand_fed() -> (tokio::sync::mpsc::UnboundedSender<QueryEvent>, crate::claude::Connection, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let host = SdkHost::start(ppm_sdk_host::Config::new(dir.path().join("no-such-host.ts"), dir.path().to_path_buf()));
        let (tx, events) = tokio::sync::mpsc::unbounded_channel();
        let (link, input, output) = link_up(host, "q".into(), "session".into(), None, dir.path().join("cli"), events);
        (tx, crate::claude::Connection::from_host(link, input, output), dir)
    }

    /// ppm/287: the stderr line a death carries is read by the user, a log and a notification: secrets come out.
    #[tokio::test]
    async fn exit_reason_from_the_host_hides_secrets() {
        let (tx, mut conn, _dir) = hand_fed();
        tx.send(QueryEvent::Stderr("Error: bad key sk-ant-oat01-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into())).unwrap();
        tx.send(QueryEvent::Exit { code: Some(1), signal: None }).unwrap();
        tx.send(QueryEvent::End { error: None }).unwrap();
        let said = conn.receive().await.unwrap_err().to_string();
        assert!(said.starts_with("Claude exited unsuccessfully (exit 1): Error: bad key"), "{said}");
        assert!(!said.contains("AAAAAAAA"), "{said}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn exit_reason_from_the_host_tells_an_old_cli_to_update() {
        for (lines, said) in [
            (
                vec!["error: unknown option '--thinkin'", "(Did you mean --thinking?)"],
                "Claude exited unsuccessfully (exit 1): error: unknown option '--thinkin'. Claude Code on this machine is version 2.1.92, PPM needs at least 2.1.94: run `claude update`.",
            ),
            (vec!["hook said: error: unknown option '--x'"], "Claude exited unsuccessfully (exit 1): hook said: error: unknown option '--x'"),
        ] {
            let (tx, mut conn, dir) = hand_fed();
            crate::test_fake_script::write_fake_script(&dir.path().join("cli"), "#!/bin/sh\necho '2.1.92 (Claude Code)'\n");
            lines.iter().for_each(|line| tx.send(QueryEvent::Stderr((*line).into())).unwrap());
            tx.send(QueryEvent::Exit { code: Some(1), signal: None }).unwrap();
            tx.send(QueryEvent::End { error: None }).unwrap();
            assert_eq!(conn.receive().await.unwrap_err().to_string(), said);
        }
    }

    /// ppm/109: a CLI that dies says how (exit code or signal) and its last stderr line, not just that its output ended.
    #[tokio::test]
    async fn a_dead_cli_reads_its_exit_and_last_stderr_line() {
        let (tx, mut conn, _dir) = hand_fed();
        tx.send(QueryEvent::Stderr("first line".into())).unwrap();
        tx.send(QueryEvent::Stderr("  FATAL: out of memory \n".into())).unwrap();
        tx.send(QueryEvent::Exit { code: Some(137), signal: None }).unwrap();
        tx.send(QueryEvent::End { error: None }).unwrap();
        let err = conn.receive().await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(err.to_string(), "Claude exited unsuccessfully (exit 137): FATAL: out of memory");
        assert!(!conn.ended_on_purpose());

        let (tx, mut conn, _dir) = hand_fed();
        tx.send(QueryEvent::Exit { code: None, signal: Some("SIGKILL".into()) }).unwrap();
        tx.send(QueryEvent::End { error: None }).unwrap();
        let err = conn.receive().await.unwrap_err();
        assert_eq!(err.to_string(), "Claude exited unsuccessfully (SIGKILL)");
    }

    /// The SDK's own error for the end stays the message; the stderr line is added only when it does not say it already.
    #[tokio::test]
    async fn the_sdks_end_error_keeps_its_words_and_gains_the_stderr_line() {
        let (tx, mut conn, _dir) = hand_fed();
        tx.send(QueryEvent::Stderr("segfault".into())).unwrap();
        tx.send(QueryEvent::End { error: Some(json!("Claude Code process exited with code 139")) }).unwrap();
        tx.send(QueryEvent::Exit { code: Some(139), signal: None }).unwrap();
        let err = conn.receive().await.unwrap_err();
        assert_eq!(err.to_string(), "Claude Code process exited with code 139: segfault");
    }

    /// ppm/109, the case seen on 2026-12-10: the host stopped answering pings and was replaced, which cut every CLI on it.
    /// The turn's error names that, and it is a failure (the CLI's background work really died).
    #[tokio::test]
    async fn a_host_that_hung_is_named_and_is_a_failure() {
        let (tx, mut conn, _dir) = hand_fed();
        tx.send(QueryEvent::HostDied { gen: 1, message: "Claude host stopped, it stopped answering; this turn was cut".into() }).unwrap();
        let err = conn.receive().await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(err.to_string(), "Claude host stopped, it stopped answering; this turn was cut");
        assert!(!conn.ended_on_purpose());
    }

    /// ppm/109: a host PPM ended on purpose (the idle recycle, the server's shutdown) is not a failure.
    #[tokio::test]
    async fn a_host_ended_on_purpose_is_told_apart() {
        for message in [ppm_sdk_host::host::HOST_RECYCLED, ppm_sdk_host::host::HOST_SHUTDOWN] {
            let (tx, mut conn, _dir) = hand_fed();
            tx.send(QueryEvent::HostDied { gen: 1, message: message.into() }).unwrap();
            assert!(conn.receive().await.is_err());
            assert!(conn.ended_on_purpose(), "{message}");
        }
    }

    /// An output that ends with nothing said still reads as before, after the short wait for a reason.
    #[tokio::test]
    async fn an_end_with_no_reason_keeps_the_old_words() {
        let (tx, mut conn, _dir) = hand_fed();
        drop(tx);
        assert_eq!(conn.receive().await.unwrap_err().to_string(), "Claude exited unsuccessfully");
    }

    /// The real host and pinned SDK over `ppm-sdk-host`'s fake CLI (bun on PATH), in a temp folder.
    #[cfg(unix)]
    struct FakeCli {
        dir: tempfile::TempDir,
        host: SdkHost,
    }

    #[cfg(unix)]
    impl FakeCli {
        async fn start() -> Self {
            let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
            let dir = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(dir.path().join("ppm")).unwrap();
            std::fs::create_dir_all(dir.path().join("project")).unwrap();
            let fake = root.join("ppm-sdk-host/tests/fake-claude-cli.ts");
            crate::test_fakes::write_fake(&dir.path().join("claude"), &format!("#!/bin/sh\nexec bun '{}' \"$@\"\n", fake.display()));
            let host = SdkHost::start(ppm_sdk_host::Config::new(root.join("scripts/sdk-host/main.ts"), dir.path().join("ppm")));
            let mut states = host.states();
            tokio::time::timeout(std::time::Duration::from_secs(30), async {
                while !matches!(*states.borrow_and_update(), ppm_sdk_host::HostState::Ready { .. }) {
                    states.changed().await.unwrap();
                }
            })
            .await
            .expect("the host starts");
            FakeCli { dir, host }
        }

        fn log(&self) -> std::path::PathBuf {
            self.dir.path().join("cli.log")
        }

        fn records(&self) -> String {
            std::fs::read_to_string(self.log()).unwrap_or_default()
        }

        /// Opens `session` (resuming it when `resume`) with the CLI env `extra` adds, and answers its initialize.
        async fn open(&self, session: &str, resume: bool, extra: Value) -> HostLink {
            let mut env = json!({"PATH": std::env::var("PATH").unwrap(), "HOME": self.dir.path().join("ppm"), "FAKE_CLI_LOG": self.log(),
                "ANTHROPIC_API_KEY": "", "CLAUDE_CODE_OAUTH_TOKEN": "", "ANTHROPIC_BASE_URL": "", "ANTHROPIC_AUTH_TOKEN": ""});
            for (k, v) in extra.as_object().into_iter().flatten() {
                env[k] = v.clone();
            }
            let mut options = json!({"pathToClaudeCodeExecutable": self.dir.path().join("claude"), "cwd": self.dir.path().join("project"),
                "env": env, "settingSources": [], "permissionMode": "default"});
            options[if resume { "resume" } else { "sessionId" }] = json!(session);
            let (link, _input, _output) =
                open(Open { host: self.host.clone(), session: session.into(), options, hooks_init: Some(json!({})), prompt: None }).await.unwrap();
            self.host.request("query.control", json!({"q": link.q, "method": "initializationResult"})).await.unwrap();
            link
        }
    }

    /// Step 6: a prompt-less query (TS `openMcpControlQuery`, `supportedCommands`) is opened with no hooks and no
    /// `canUseTool`, and the MCP requests `mcp_auth.rs` writes reach the CLI as the SDK sends them and read back as the
    /// CLI answered.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_prompt_less_query_carries_mcp_sign_in_and_slash_commands() {
        let fake = FakeCli::start().await;
        let env = json!({"PATH": std::env::var("PATH").unwrap(), "HOME": fake.dir.path().join("ppm"), "FAKE_CLI_LOG": fake.log()});
        let options = json!({"pathToClaudeCodeExecutable": fake.dir.path().join("claude"), "cwd": fake.dir.path().join("project"),
            "env": env, "settingSources": ["user", "project"], "settings": {"permissions": {"allow": [], "deny": []}}});
        let open = Open { host: fake.host.clone(), session: "prompt-less:test".into(), options, hooks_init: None, prompt: None };
        let mut conn = crate::claude::Connection::open_host(open).await.unwrap();
        let status = conn.initialize_with(json!({"subtype": "mcp_status"})).await.unwrap();
        assert_eq!(status["mcpServers"][0]["status"], "needs-auth", "{status}");
        let auth = conn.initialize_with(json!({"subtype": "mcp_authenticate", "serverName": "fake-mcp"})).await.unwrap();
        assert_eq!((auth["redirectScheme"].as_str(), auth["state"].as_str()), (Some("localhost"), Some("fake-state")), "{auth}");
        let custom = conn.initialize_with(json!({"subtype": "mcp_authenticate", "serverName": "fake-mcp", "redirectUri": "https://ppm.example/cb"})).await.unwrap();
        assert_eq!(custom["redirectScheme"], "custom");
        conn.initialize_with(json!({"subtype": "mcp_oauth_callback_url", "serverName": "fake-mcp", "callbackUrl": "https://ppm.example/cb?code=c&state=fake-state"})).await.unwrap();
        conn.initialize_with(json!({"subtype": "mcp_reconnect", "serverName": "fake-mcp"})).await.unwrap();
        let commands = conn.initialize_with(json!({"subtype": "supported_commands"})).await.unwrap();
        assert_eq!(commands["commands"][0]["name"], "fake-command", "{commands}");
        conn.finish().await.unwrap();

        let records: Vec<Value> = fake.records().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        let argv: Vec<String> = serde_json::from_value(records.iter().find_map(|r| r.get("argv").cloned()).unwrap()).unwrap();
        assert!(!argv.iter().any(|a| a.starts_with("--permission-prompt-tool")), "no canUseTool: {argv:?}");
        let init = records.iter().find_map(|r| r.get("initialize")).unwrap();
        assert!(init.get("hooks").is_none_or(|h| h.as_object().is_none_or(|m| m.is_empty())), "no hooks: {init}");
        let mcp: Vec<&Value> = records.iter().filter_map(|r| r.get("mcp")).collect();
        let shape = |v: &Value| {
            let mut v = v.clone();
            v.as_object_mut().unwrap().retain(|_, x| !x.is_null());
            v
        };
        assert_eq!(shape(mcp[0]), json!({"subtype": "mcp_status"}));
        assert_eq!(shape(mcp[1]), json!({"subtype": "mcp_authenticate", "serverName": "fake-mcp"}));
        assert_eq!(shape(mcp[2]), json!({"subtype": "mcp_authenticate", "serverName": "fake-mcp", "redirectUri": "https://ppm.example/cb"}));
        assert_eq!(shape(mcp[3]), json!({"subtype": "mcp_oauth_callback_url", "serverName": "fake-mcp", "callbackUrl": "https://ppm.example/cb?code=c&state=fake-state"}));
        assert_eq!(shape(mcp[4]), json!({"subtype": "mcp_reconnect", "serverName": "fake-mcp"}));
        fake.host.shutdown().await;
    }

    /// Step 7, TS `claudeCompleteOnce`: the prompt goes to `query()` as a string, which the SDK writes as the one user
    /// message, with the one-shot options (`sdk_host::one_shot_options`) reaching the CLI as Rust's old argv did; the
    /// answer is read as before. Then the warm spare's shape (`claude-one-shot-spare.ts`): opened on the streaming
    /// input, the prompt sent and the input ended when it is taken.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_one_shot_passes_its_prompt_as_a_string_and_a_warm_one_its_prompt_when_taken() {
        use std::time::{Duration, Instant};
        let fake = FakeCli::start().await;
        let options = || {
            let env = json!({"PATH": std::env::var("PATH").unwrap(), "HOME": fake.dir.path().join("ppm"), "FAKE_CLI_LOG": fake.log(),
                "ANTHROPIC_API_KEY": "", "CLAUDE_CODE_OAUTH_TOKEN": "", "ANTHROPIC_BASE_URL": ""});
            json!({"pathToClaudeCodeExecutable": fake.dir.path().join("claude"), "cwd": fake.dir.path().join("project"), "env": env,
                "model": "claude-haiku-4-5", "systemPrompt": "Be brief.", "thinking": {"type": "disabled"}, "tools": [], "mcpServers": {},
                "strictMcpConfig": true, "settingSources": [], "persistSession": false, "maxTurns": 1})
        };
        let open_one = |prompt: Option<&str>| Open { host: fake.host.clone(), session: format!("one-shot:{}", uuid::Uuid::new_v4()), options: options(), hooks_init: None, prompt: prompt.map(str::to_owned) };

        let began = Instant::now();
        let conn = crate::claude::Connection::open_host(open_one(Some("cold prompt"))).await.unwrap();
        // Without the string prompt the CLI would wait for input that never comes.
        let answer = tokio::time::timeout(Duration::from_secs(10), crate::claude::read_one_shot(conn, "claude-haiku-4-5")).await.expect("answered").map_err(|e| e.0).unwrap();
        assert_eq!((answer["text"].as_str(), answer["provider"].as_str()), (Some("ok"), Some("claude")), "{answer}");
        assert!(began.elapsed() < Duration::from_secs(10), "{:?}", began.elapsed());

        let mut warm = crate::claude::Connection::open_host(open_one(None)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!warm.has_ended(), "a spare waits for its prompt");
        warm.send(&json!({"type": "user", "message": {"role": "user", "content": "warm prompt"}, "parent_tool_use_id": null, "session_id": ""})).await.unwrap();
        warm.end_input().await;
        let answer = crate::claude::read_one_shot(warm, "claude-haiku-4-5").await.map_err(|e| e.0).unwrap();
        assert_eq!(answer["text"], "ok", "{answer}");

        let records: Vec<Value> = fake.records().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        let users: Vec<&Value> = records.iter().filter_map(|r| r.get("user")).collect();
        assert_eq!(users[0]["message"]["content"], json!([{"type": "text", "text": "cold prompt"}]), "the SDK wrote the string prompt");
        assert_eq!(users[1]["message"]["content"], "warm prompt");
        let argv: Vec<String> = serde_json::from_value(records.iter().find_map(|r| r.get("argv").cloned()).unwrap()).unwrap();
        // The flags Rust's own spawn passed, as the SDK writes them.
        for flag in ["--max-turns=1", "--setting-sources=", "--model=claude-haiku-4-5", "--tools=", "--thinking=disabled", "--no-session-persistence", "--strict-mcp-config"] {
            assert!(argv.iter().any(|a| a == flag), "{flag}: {argv:?}");
        }
        assert!(!argv.iter().any(|a| a.starts_with("--permission-prompt-tool")), "no canUseTool: {argv:?}");
        // The SDK hands the system prompt over in `initialize`.
        let init = records.iter().find_map(|r| r.get("initialize")).unwrap();
        assert_eq!(init["systemPrompt"], json!(["Be brief."]), "{init}");
        fake.host.shutdown().await;
    }

    /// `promptSuggestions`: the pinned SDK hands the CLI's `prompt_suggestion`, written after the turn's `result`, to the
    /// stream the turn loop and the parked CLI read (`chat/socket.rs`), as TS's `for await` over the query gets it.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn the_sdk_passes_a_prompt_suggestion_after_the_result() {
        use std::time::Duration;
        let fake = FakeCli::start().await;
        let env = json!({"PATH": std::env::var("PATH").unwrap(), "HOME": fake.dir.path().join("ppm"), "FAKE_CLI_LOG": fake.log(),
            "FAKE_CLI_SUGGESTION": "Run the tests", "ANTHROPIC_API_KEY": "", "CLAUDE_CODE_OAUTH_TOKEN": "", "ANTHROPIC_BASE_URL": ""});
        let options = json!({"pathToClaudeCodeExecutable": fake.dir.path().join("claude"), "cwd": fake.dir.path().join("project"),
            "env": env, "settingSources": [], "permissionMode": "default", "promptSuggestions": true, "sessionId": uuid::Uuid::new_v4().to_string()});
        let open = Open { host: fake.host.clone(), session: format!("suggest:{}", uuid::Uuid::new_v4()), options, hooks_init: Some(json!({})), prompt: None };
        let mut conn = crate::claude::Connection::open_host(open).await.unwrap();
        conn.initialize().await.unwrap();
        conn.send(&json!({"type": "user", "message": {"role": "user", "content": "hi"}, "parent_tool_use_id": null, "session_id": ""})).await.unwrap();
        let mut types = Vec::new();
        let suggestion = loop {
            let frame = match tokio::time::timeout(Duration::from_secs(10), conn.receive()).await {
                Ok(frame) => frame.unwrap(),
                Err(_) => panic!("no prompt_suggestion after {types:?}"),
            };
            types.push(frame["type"].as_str().unwrap_or("").to_owned());
            if frame["type"] == "control_request" {
                // The turn's hook calls, answered as the chat's turn loop does.
                conn.send(&json!({"type": "control_response", "response": {"subtype": "success", "request_id": frame["request_id"], "response": {}}})).await.unwrap();
            }
            if frame["type"] == "prompt_suggestion" {
                break frame;
            }
        };
        assert_eq!(suggestion["suggestion"], "Run the tests", "{suggestion}");
        assert_eq!(types.iter().rev().nth(1).map(String::as_str), Some("result"), "right after the result: {types:?}");
        let _ = conn.finish().await;
        fake.host.shutdown().await;
    }

    /// A Stop returns at once, as TS `abortQuery` does, and a CLI that ignores SIGTERM is gone at the SDK's 7 s (its
    /// SIGKILL and the host's group kill), not the host's 20 s, and not before.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_stop_returns_at_once_and_kills_a_cli_ignoring_sigterm_at_the_sdk_s_seven_seconds() {
        use std::time::{Duration, Instant};
        let fake = FakeCli::start().await;
        let mut link = fake.open("77777777-7777-4777-8777-777777777777", false, json!({"FAKE_CLI_IGNORE_TERM": "1"})).await;
        let pid = link.pid().expect("the CLI's pid");

        let stopped = Instant::now();
        link.close();
        assert!(stopped.elapsed() < Duration::from_millis(500), "a Stop waits for nothing: {:?}", stopped.elapsed());
        let gone = loop {
            if ppm_sdk_host::proc::start_time(pid).is_none() {
                break stopped.elapsed();
            }
            assert!(stopped.elapsed() < Duration::from_secs(12), "the CLI outlived the grace");
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        assert!(gone >= Duration::from_millis(6500) && gone < Duration::from_millis(9000), "killed at the 7 s grace: {gone:?}\n{}", fake.records());
        fake.host.shutdown().await;
    }

    /// The message after a Stop resumes the chat at once, but the stopped CLI is left to exit on its SIGTERM (it is
    /// writing the end of the stopped turn into the transcript) rather than SIGKILLed by the no-overlap rule.
    ///
    /// Timing: the close ends the CLI's input and the host sends SIGTERM 100 ms later ([`STOP_SIGTERM_MS`]; the SDK's
    /// own would come at 2 s), and the group is killed at the 7 s grace. The fake takes 1.5 s to exit on SIGTERM, so
    /// it exits at ~1.6 s: before the SDK's 2 s, which pins the SIGTERM to the host's 100 ms. Without the wait the
    /// no-overlap rule SIGKILLs it at once, before any SIGTERM.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn the_next_open_lets_a_stopped_cli_finish_exiting() {
        use std::time::{Duration, Instant};
        let fake = FakeCli::start().await;
        let session = "88888888-8888-4888-8888-888888888888";
        let mut link = fake.open(session, false, json!({"FAKE_CLI_TERM_DELAY_MS": "1500"})).await;
        let pid = link.pid().expect("the CLI's pid");
        link.close();
        let reopened = Instant::now();
        let mut next = fake.open(session, true, json!({})).await;
        let records = fake.records();
        assert!(records.contains(&format!("{{\"exitedOnTerm\":{pid}}}")), "the stopped CLI exited on its own:\n{records}");
        let waited = reopened.elapsed();
        assert!(waited >= Duration::from_millis(1500) && waited < Duration::from_millis(1950), "the open waited for the CLI's own exit on the 100 ms SIGTERM: {waited:?}");
        next.close();
        fake.host.shutdown().await;
    }
}
