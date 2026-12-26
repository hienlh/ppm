//! Claude's session reads through the SDK host (docs/design/sdk-host.md §6, step 2), behind `ai.claude_sdk_host`.
//!
//! With the switch off (the default) nothing here runs: no host is started and every reader is the Rust port, as
//! before. With it on, a chat's history is the SDK's `getSessionMessages` (through the host's port of PPM's
//! `readSessionMessages`), and titles and the disk listing are the SDK's `getSessionInfo` / `listSessions`, called
//! with the arguments TS passes (`src/providers/claude-agent-sdk.ts` d9655127). The transcripts are read by path,
//! as TS reads them (anh, card 996503c4): no nofollow or protected-file check in front of these reads.
//!
//! The switch is read once per process, when the server (or a CLI command that reads Claude chats) starts; a change
//! takes effect at the next start. `PPM_RS_CLAUDE_SDK_HOST=1|0` overrides it, so the paired suites can run either way.

use ppm_sdk_host::{Config, SdkHost};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The setting as stored (`settings.ai.claude_sdk_host`, `true` only), unless the environment overrides it.
pub(crate) fn switch_in(db: &rusqlite::Connection) -> bool {
    if let Some(forced) = env_override() {
        return forced;
    }
    db.query_row("SELECT value FROM settings WHERE key='ai'", [], |r| r.get::<_, String>(0))
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .is_some_and(|ai| ai["claude_sdk_host"] == true)
}

fn env_override() -> Option<bool> {
    match std::env::var("PPM_RS_CLAUDE_SDK_HOST").ok()?.as_str() {
        "1" | "true" => Some(true),
        "0" | "false" => Some(false),
        _ => None,
    }
}

struct Setup {
    on: bool,
    /// The host's working folder: the PPM directory for the server; `<PPM dir>/sdk-host-cli` for a CLI command, so it
    /// never sweeps the server's `claude-mcp-config/`.
    home: PathBuf,
    /// The server's host: on Windows it records what its CLIs leave behind where the supervisor's stop and the next
    /// start reap it. A CLI command's host runs no queries, so it has nothing to record.
    #[cfg_attr(not(windows), allow(dead_code))]
    server: bool,
}

static SETUP: OnceLock<Setup> = OnceLock::new();

/// Records the switch for the server process. The first call wins.
pub(crate) fn init(on: bool, home: PathBuf) {
    let _ = SETUP.set(Setup { on, home, server: true });
}

/// For a CLI command: the switch from its database when it has one, else the environment's. `ppm_dir` is the
/// command's PPM directory.
pub(crate) fn init_cli(db: Option<&rusqlite::Connection>, ppm_dir: &Path) {
    let on = match db {
        Some(db) => switch_in(db),
        None => env_override().unwrap_or(false),
    };
    let _ = SETUP.set(Setup { on, home: cli_home(ppm_dir), server: false });
}

/// A CLI host's working folder: inside the user's own PPM directory, never a fixed path in a shared temporary folder
/// that another account could create first (and then own the host's `bunfig.toml` folder). Apart from the server's
/// host home (the PPM directory itself), so a CLI host's sweep never meets the server's MCP configs.
fn cli_home(ppm_dir: &Path) -> PathBuf {
    ppm_dir.join("sdk-host-cli")
}

pub(crate) fn enabled() -> bool {
    SETUP.get().is_some_and(|s| s.on)
}

struct Running {
    host: SdkHost,
    rt: tokio::runtime::Runtime,
}

static RUNNING: OnceLock<Running> = OnceLock::new();
static STARTING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// `cell`'s value, made by `make` at most once however many threads ask at the same time: the first caller makes it
/// while the others wait. A failed `make` leaves the cell empty, so a later call tries again.
fn start_once<'a, T>(cell: &'a OnceLock<T>, lock: &std::sync::Mutex<()>, make: impl FnOnce() -> Result<T, String>) -> Result<&'a T, String> {
    if let Some(v) = cell.get() {
        return Ok(v);
    }
    let _guard = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(v) = cell.get() {
        return Ok(v);
    }
    let v = make()?;
    Ok(cell.get_or_init(|| v))
}

/// The host, started on first use on a runtime of its own, so a blocking reader can wait on it from any thread
/// (a request handler's blocking closure, the CLI) without holding up the server's runtime. Started once: two hosts on
/// one home would each sweep the other's MCP configs when one of them stops (`after_death`).
fn running() -> Result<&'static Running, String> {
    let setup = SETUP.get().filter(|s| s.on).ok_or("the SDK host is off")?;
    start_once(&RUNNING, &STARTING, || start(setup))
}

fn start(setup: &Setup) -> Result<Running, String> {
    // Right after an upgrade from a 0.27 binary install the host's files (and Bun) may still be downloading: say so,
    // rather than "reinstall ppm".
    let script = crate::app_files::sdk_host_script().map_err(|e| crate::install_parts::pending_note().unwrap_or(e))?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("sdk-host")
        .enable_all()
        .build()
        .map_err(|e| format!("the SDK host's runtime did not start: {e}"))?;
    let mut config = Config::new(script, setup.home.clone());
    config.bun = crate::install_parts::bun_program().into();
    config.log = std::sync::Arc::new(|line: &str| sdk_host_stderr_line(line));
    // A server stopped or upgraded within the 3 s grace after a query closes (on Windows the supervisor always
    // hard-kills) would leave its CLI's MCP servers running for good: recorded first, they are reaped with the server's
    // other descendants (`reap_tracked_descendants`, at the supervisor's stop and the server's next start).
    #[cfg(windows)]
    if setup.server {
        let home = setup.home.clone();
        config.track_leftovers = Some(std::sync::Arc::new(move |leftovers: &[ppm_sdk_host::proc::Leftover]| {
            let extra: Vec<(u32, u64)> = leftovers.iter().map(|l| (l.pid, l.created)).collect();
            crate::win_proc_tree::lineage::track_sdk_host_leftovers(&home, &extra);
        }));
    }
    let host = {
        let _entered = rt.enter();
        SdkHost::start(config)
    };
    Ok(Running { host, rt })
}

/// Starts the host in the background when the switch is on (server start, §3), so the first read does not wait.
pub(crate) fn start_if_on() {
    if enabled() {
        std::thread::spawn(|| {
            if let Err(e) = running() {
                log_warn!("sdk-host", "{e}");
            }
        });
    }
}

/// The host itself, for a chat turn's query (`claude::Connection::open_host`): its requests and query events are
/// awaited on the caller's runtime, while the host's own tasks stay on the host's.
pub(crate) fn host() -> Result<SdkHost, String> {
    Ok(running()?.host.clone())
}

/// One op, waited for on the calling thread.
pub(crate) fn request(op: &str, args: Value) -> Result<Value, String> {
    let r = running()?;
    let (tx, rx) = std::sync::mpsc::channel();
    let op = op.to_owned();
    r.rt.spawn(async move {
        // An SDK call that threw answers with its own message, as TS's `(e as Error).message` reads it.
        let _ = tx.send(r.host.request(&op, args).await.map_err(|e| match e {
            ppm_sdk_host::HostError::Op { message, .. } => message,
            other => other.to_string(),
        }));
    });
    rx.recv().map_err(|_| "the SDK host stopped".to_owned())?
}

/// TS `readSessionMessages(sessionId, transcriptPath)`: the SDK's messages and where its range starts.
pub(crate) fn session_messages(session_id: &str, transcript: Option<&Path>) -> Result<(Vec<Value>, u64), String> {
    let path = transcript.map(|p| p.to_string_lossy().into_owned());
    let mut answer = request("session.messages", json!({"sessionId": session_id, "path": path}))?;
    let tail = answer["tailStart"].as_u64().unwrap_or(0);
    match answer["messages"].take() {
        Value::Array(messages) => Ok((messages, tail)),
        _ => Err("the SDK host answered no messages".into()),
    }
}

/// TS `sdkGetSessionInfo(sessionId, { dir })`; `None` when the SDK does not find the session.
pub(crate) fn session_info(session_id: &str, dir: Option<&str>) -> Result<Option<Value>, String> {
    let mut answer = request("session.info", json!({"sessionId": session_id, "dir": dir}))?;
    Ok(Some(answer["info"].take()).filter(|v| v.is_object()))
}

/// TS `sdkListSessions({ dir, limit, offset })`.
pub(crate) fn list_sessions(dir: Option<&str>, limit: u64, offset: u64) -> Result<Vec<Value>, String> {
    let mut answer = request("session.list", json!({"dir": dir, "limit": limit, "offset": offset}))?;
    match answer["sessions"].take() {
        Value::Array(sessions) => Ok(sessions),
        _ => Err("the SDK host answered no sessions".into()),
    }
}

/// TS `forkAtMessage` (`claude-agent-sdk.ts:866-880`): `forkSession(sessionId, { upToMessageId, title, dir })`, the new
/// session's id. Never retried (§3): a fork that ran once must not run twice.
pub(crate) fn fork_session(session_id: &str, up_to_message_id: &str, title: Option<&str>, dir: &str) -> Result<String, String> {
    let answer = request("session.fork", json!({"sessionId": session_id, "upToMessageId": up_to_message_id, "title": title, "dir": dir}))?;
    answer["sessionId"].as_str().map(str::to_owned).ok_or_else(|| "the SDK host answered no session id".into())
}

/// TS `sdkRenameSession(id, title, { dir: projectPath })` (`chat-session-admin.ts:20`, `collab-env.ts:112`).
pub(crate) fn rename_session(session_id: &str, title: &str, dir: &str) -> Result<(), String> {
    request("session.rename", json!({"sessionId": session_id, "title": title, "dir": dir})).map(|_| ())
}

const SDK_SESSION_PAGE: u64 = 200;
const SDK_SESSION_MAX_PAGES: u64 = 100;

/// TS `listAllSdkSessions(dir)`: every session the SDK can parse in `dir`, paged until exhausted.
pub(crate) fn list_all_sessions(dir: &str) -> Result<Vec<Value>, String> {
    let mut all = Vec::new();
    for page in 0..SDK_SESSION_MAX_PAGES {
        let batch = list_sessions(Some(dir), SDK_SESSION_PAGE, page * SDK_SESSION_PAGE)?;
        let short = (batch.len() as u64) < SDK_SESSION_PAGE;
        all.extend(batch);
        if short {
            break;
        }
    }
    Ok(all)
}

/// The title TS gives an SDK session after the DB's: `customTitle ?? summary ?? decodeMessageBlocks(
/// stripSharedContext(firstPrompt ?? "")).content`, `None` where TS falls on to `"Chat"`.
pub(crate) fn info_title(info: &Value) -> Option<String> {
    if let Some(t) = info["customTitle"].as_str() {
        return Some(t.to_owned());
    }
    if let Some(t) = info["summary"].as_str() {
        return Some(t.to_owned());
    }
    let first = info["firstPrompt"].as_str().unwrap_or("");
    let decoded = super::rollout::strip_message_blocks(&super::sessions::session_title_without_context(first));
    (!decoded.is_empty()).then_some(decoded)
}

/// `new Date(lastModified).toISOString()`.
pub(crate) fn info_time(info: &Value) -> String {
    let ms = info["lastModified"].as_f64().unwrap_or(0.0) as i64;
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(ms)
        .unwrap_or_default()
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// TS `findMissingSessions`' title for a transcript the SDK did not list: the first `"content":"` value in the first
/// 512 bytes, unescaped as TS does, shared context stripped, newlines flattened, 120 characters at most, else `"Chat"`.
pub(crate) fn missing_session_title(path: &Path) -> String {
    use std::io::Read;
    let mut head = [0u8; 512];
    let read = std::fs::File::open(path).and_then(|mut f| f.read(&mut head)).unwrap_or(0);
    let head = String::from_utf8_lossy(&head[..read]);
    let Some(idx) = head.find("\"content\":\"") else { return "Chat".into() };
    let units: Vec<u16> = head[idx + 11..].encode_utf16().collect();
    let (mut end, mut steps) = (0usize, 0usize);
    while end < units.len() && steps < 200 {
        if units[end] == u16::from(b'\\') {
            end += 2;
            steps += 2;
            continue;
        }
        if units[end] == u16::from(b'"') {
            break;
        }
        end += 1;
        steps += 1;
    }
    let raw = String::from_utf16_lossy(&units[..end.min(units.len())]).replace("\\n", "\n").replace("\\\"", "\"");
    let raw = super::sessions::session_title_without_context(raw.trim_matches(super::sessions::is_ecmascript_whitespace))
        .replace('\n', " ");
    let len = raw.encode_utf16().count();
    if len == 0 {
        "Chat".into()
    } else if len > 120 {
        let cut: Vec<u16> = raw.encode_utf16().take(120).collect();
        format!("{}…", String::from_utf16_lossy(&cut))
    } else {
        raw
    }
}

/// A transcript's modification time as TS's `findMissingSessions` dates it.
pub(crate) fn file_time(path: &Path) -> String {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .map(chrono::DateTime::<chrono::Utc>::from)
        .unwrap_or_else(|_| chrono::Utc::now())
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// TS `UUID_RE`: `/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/` (lower case only).
pub(crate) fn is_lower_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => *c == b'-',
            _ => c.is_ascii_digit() || (b'a'..=b'f').contains(c),
        })
}

/// `pathToClaudeCodeExecutable`, and `executable: "node"` for a `.js` CLI on Windows (`needsNodeInterpreter`).
fn cli_options(cli: &std::ffi::OsStr) -> serde_json::Map<String, Value> {
    let cli = cli.to_string_lossy();
    let mut o = serde_json::Map::new();
    if cfg!(windows) && [".js", ".cjs", ".mjs"].iter().any(|e| cli.to_ascii_lowercase().ends_with(e)) {
        o.insert("executable".into(), Value::from("node"));
    }
    o.insert("pathToClaudeCodeExecutable".into(), Value::from(cli.into_owned()));
    o
}

/// TS `openMcpControlQuery(cwd)` (`claude-agent-sdk.ts:3142`): the user and project settings, `buildQueryEnv(cwd,
/// null)` (no account: MCP sign-ins live in the CLI's own credential store), empty permissions, and the chat's MCP
/// servers when there are any. No hooks, no `canUseTool`, no prompt.
pub(crate) fn mcp_control_options(server: &crate::Server, ai: &Value, cli: &std::ffi::OsStr, cwd: &str, servers: &Value) -> Value {
    let env = super::claude_env::query_env(super::claude_env::EnvInputs {
        server,
        project: "",
        assistant: false,
        token: None,
        ai,
        config_dir: None,
        session_id: None,
        chat_token: None,
    });
    let mut o = cli_options(cli);
    o.insert("cwd".into(), Value::from(cwd));
    o.insert("settingSources".into(), serde_json::json!(["user", "project"]));
    o.insert("env".into(), serde_json::json!(env));
    o.insert("settings".into(), serde_json::json!({"permissions": {"allow": [], "deny": []}}));
    if servers.as_object().is_some_and(|m| !m.is_empty()) {
        o.insert("mcpServers".into(), servers.clone());
    }
    Value::Object(o)
}

/// TS `fetchFromSdk` (`slash-discovery/sdk-commands.ts:65`): user and project settings, one turn at most, and no
/// `env`, so the CLI gets the server's own environment through the spawn wrapper (`chatSessionCliEnv`).
pub(crate) fn supported_commands_options(cli: &std::ffi::OsStr, cwd: &Path) -> Value {
    let env = crate::chat_session_processes::cli_env_map(std::env::vars().collect(), None);
    let mut o = cli_options(cli);
    o.insert("cwd".into(), Value::from(cwd.to_string_lossy().into_owned()));
    o.insert("settingSources".into(), serde_json::json!(["user", "project"]));
    o.insert("maxTurns".into(), Value::from(1));
    o.insert("env".into(), serde_json::json!(env));
    Value::Object(o)
}

/// A prompt-less query on the host, carried as a CLI `Connection` (`open_host`): no hooks, no `canUseTool`, and a
/// no-overlap key of its own, since it runs no session.
pub(crate) async fn open_prompt_less(options: Value) -> std::io::Result<crate::claude::Connection> {
    let host = host().map_err(std::io::Error::other)?;
    let session = format!("prompt-less:{}", uuid::Uuid::new_v4());
    crate::claude::Connection::open_host(crate::claude_host::Open { host, session, options, hooks_init: None, prompt: None }).await
}

/// The server, for what builds a one-shot's env (`buildQueryEnv` needs its instance env and settings) from callers
/// that are handed no `Server` (an extension's `ai:complete`, a script's `ctx.ai`). Set once at server start.
static SERVER: OnceLock<crate::Server> = OnceLock::new();

pub(crate) fn install_server(server: crate::Server) {
    let _ = SERVER.set(server);
}

/// The server a one-shot through the host builds its options with: `None` with the switch off, or in a process that
/// is no server (a CLI command), where one-shots keep spawning the CLI.
pub(crate) fn one_shot_server() -> Option<&'static crate::Server> {
    SERVER.get().filter(|_| enabled())
}

/// TS `buildClaudeOneShotOptions` (`claude-complete-once.ts:53-79`) for a Rust one-shot request (`claude::
/// one_shot_completion`'s keys: `model`, `system`, `effort`, `noThinking`, `webSearch`, `jsonSchema`), with
/// `oneShotContext`'s env, `buildQueryEnv(undefined, account)`. The cwd is TS's, `<ppm dir>/one-shot`, whatever the
/// caller's; the abort controller is the caller's timeout, which drops the query.
pub(crate) fn one_shot_options(server: &crate::Server, ai: &Value, cli: &std::ffi::OsStr, login: &crate::accounts::CliLogin, request: &Value) -> Value {
    let web = request["webSearch"] == true;
    let schema = request.get("jsonSchema").filter(|v| !v.is_null());
    let tools: Vec<&str> = if web { vec!["WebSearch"] } else { vec![] };
    let mut o = cli_options(cli);
    o.insert("cwd".into(), Value::from(server.home.join("one-shot").to_string_lossy().into_owned()));
    o.insert("model".into(), request["model"].clone());
    if let Some(system) = request.get("system").filter(|v| v.is_string()) {
        o.insert("systemPrompt".into(), system.clone());
    }
    if let Some(effort) = request["effort"].as_str().filter(|e| !e.is_empty()) {
        o.insert("effort".into(), Value::from(effort));
    }
    if request["noThinking"] == true {
        o.insert("thinking".into(), json!({"type": "disabled"}));
    }
    o.insert("tools".into(), json!(tools));
    o.insert("mcpServers".into(), json!({}));
    o.insert("strictMcpConfig".into(), Value::from(true));
    if web {
        o.insert("allowedTools".into(), json!(tools));
    }
    if let Some(schema) = schema {
        o.insert("outputFormat".into(), json!({"type": "json_schema", "schema": schema}));
    }
    o.insert("settingSources".into(), json!([]));
    o.insert("persistSession".into(), Value::from(false));
    o.insert("maxTurns".into(), Value::from(if web { 12 } else if schema.is_some() { 3 } else { 1 }));
    let env = super::claude_env::query_env(super::claude_env::EnvInputs {
        server,
        project: "",
        assistant: false,
        token: login.token.as_deref(),
        ai,
        config_dir: login.config_dir.as_deref(),
        session_id: None,
        chat_token: None,
    });
    o.insert("env".into(), json!(env));
    Value::Object(o)
}

/// `settings.ai`, as the chat paths read it (`{}` when unset or unreadable).
pub(crate) async fn ai_settings(server: &crate::Server) -> Value {
    crate::api::db(server.clone(), |c| {
        use rusqlite::OptionalExtension;
        let raw: Option<String> = c.query_row("SELECT value FROM settings WHERE key='ai'", [], |r| r.get(0)).optional()?;
        Ok(raw.and_then(|r| serde_json::from_str::<Value>(&r).ok()).unwrap_or_else(|| json!({})))
    })
    .await
    .unwrap_or_else(|_| json!({}))
}

/// TS `claudeCompleteOnce`'s `query({prompt: input.prompt, options})`: the prompt as a string, no hooks, no
/// `canUseTool`, and a no-overlap key of its own, since it runs no session. `prompt: None` opens it on the
/// streaming input instead, for the warm spare (`claude-one-shot-spare.ts`), whose prompt is sent when it is taken.
pub(crate) async fn open_one_shot(server: &crate::Server, cli: &std::ffi::OsStr, login: &crate::accounts::CliLogin, request: &Value, prompt: Option<&str>) -> std::io::Result<crate::claude::Connection> {
    let host = host().map_err(std::io::Error::other)?;
    let ai = ai_settings(server).await;
    let options = one_shot_options(server, &ai, cli, login, request);
    let _ = std::fs::create_dir_all(server.home.join("one-shot"));
    let session = format!("one-shot:{}", uuid::Uuid::new_v4());
    crate::claude::Connection::open_host(crate::claude_host::Open { host, session, options, hooks_init: None, prompt: prompt.map(str::to_owned) }).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier, Mutex};

    #[test]
    fn a_cli_host_lives_in_the_ppm_dir_apart_from_the_server_s_host() {
        let ppm = Path::new("/home/someone/.ppm-rs");
        let cli = cli_home(ppm);
        assert!(cli.starts_with(ppm), "{}", cli.display());
        // Not a fixed name in the shared temporary folder another account could create first.
        assert!(!cli.starts_with(std::env::temp_dir()), "{}", cli.display());
        // The server's host home is the PPM dir itself: its `sdk-host/` and `claude-mcp-config/` are not the CLI's.
        assert_ne!(cli, ppm);
        assert_ne!(cli.join("claude-mcp-config"), ppm.join("claude-mcp-config"));
        assert_ne!(cli.join("sdk-host"), ppm.join("sdk-host"));
    }

    #[test]
    fn racing_first_uses_start_the_host_once() {
        static CELL: OnceLock<usize> = OnceLock::new();
        static LOCK: Mutex<()> = Mutex::new(());
        let made = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new(Barrier::new(16));
        let threads: Vec<_> = (0..16)
            .map(|_| {
                let (made, gate) = (made.clone(), gate.clone());
                std::thread::spawn(move || {
                    gate.wait();
                    let got = start_once(&CELL, &LOCK, || {
                        let n = made.fetch_add(1, Ordering::SeqCst);
                        // Slow, as a real start is, so every other thread arrives while it runs.
                        std::thread::sleep(std::time::Duration::from_millis(100));
                        Ok(n)
                    });
                    *got.unwrap() as *const usize as usize
                })
            })
            .collect();
        let seen: std::collections::HashSet<usize> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        assert_eq!(made.load(Ordering::SeqCst), 1, "the host was started more than once");
        assert_eq!(seen.len(), 1, "every caller got the same host");
    }

    #[test]
    fn a_failed_start_is_tried_again_by_the_next_use() {
        static CELL: OnceLock<u8> = OnceLock::new();
        static LOCK: Mutex<()> = Mutex::new(());
        assert_eq!(start_once(&CELL, &LOCK, || Err("no bun".into())).unwrap_err(), "no bun");
        assert_eq!(*start_once(&CELL, &LOCK, || Ok(7)).unwrap(), 7);
        assert_eq!(*start_once(&CELL, &LOCK, || Ok(9)).unwrap(), 7);
    }

    /// TS `openMcpControlQuery`'s options: exactly these keys, no account in the env, the servers only when there are any.
    #[test]
    fn mcp_control_options_are_ts_open_mcp_control_query_s() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        let ai = serde_json::json!({"providers": {"claude": {}}});
        let none = mcp_control_options(&server, &ai, std::ffi::OsStr::new("/opt/claude"), "/work", &serde_json::json!({}));
        let mut keys: Vec<&str> = none.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["cwd", "env", "pathToClaudeCodeExecutable", "settingSources", "settings"]);
        assert_eq!(none["settingSources"], serde_json::json!(["user", "project"]));
        assert_eq!(none["settings"], serde_json::json!({"permissions": {"allow": [], "deny": []}}));
        assert_eq!(none["env"]["CLAUDE_CODE_ENTRYPOINT"], "ppm");
        for key in ["ANTHROPIC_API_KEY", "CLAUDE_CODE_OAUTH_TOKEN", "ANTHROPIC_BASE_URL", "ANTHROPIC_AUTH_TOKEN"] {
            assert!(none["env"].get(key).is_some(), "buildQueryEnv sets {key}");
        }
        let servers = serde_json::json!({"a": {"type": "http", "url": "http://127.0.0.1:9/mcp"}});
        let some = mcp_control_options(&server, &ai, std::ffi::OsStr::new("/opt/claude"), "/work", &servers);
        assert_eq!(some["mcpServers"], servers);
    }

    /// TS `buildClaudeOneShotOptions`, key for key: a plain call, then one with every option a caller can set.
    #[test]
    fn one_shot_options_are_ts_build_claude_one_shot_options() {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path());
        let ai = serde_json::json!({"providers": {"claude": {}}});
        let cli = std::ffi::OsStr::new("/opt/claude");
        let keys = |o: &Value| {
            let mut k: Vec<String> = o.as_object().unwrap().keys().cloned().collect();
            k.sort_unstable();
            k
        };
        let login = crate::accounts::CliLogin { token: Some("sk-ant-oat01-test".into()), config_dir: None };
        let plain = one_shot_options(&server, &ai, cli, &login, &serde_json::json!({"model": "claude-haiku-4-5", "system": "Be brief.", "prompt": "hi", "timeoutMs": 1000}));
        assert_eq!(
            keys(&plain),
            ["cwd", "env", "maxTurns", "mcpServers", "model", "pathToClaudeCodeExecutable", "persistSession", "settingSources", "strictMcpConfig", "systemPrompt", "tools"]
        );
        assert_eq!(plain["cwd"], server.home.join("one-shot").to_string_lossy().as_ref());
        assert_eq!(plain["model"], "claude-haiku-4-5");
        assert_eq!(plain["systemPrompt"], "Be brief.");
        assert_eq!(plain["tools"], serde_json::json!([]));
        assert_eq!(plain["mcpServers"], serde_json::json!({}));
        assert_eq!(plain["strictMcpConfig"], true);
        assert_eq!(plain["settingSources"], serde_json::json!([]));
        assert_eq!(plain["persistSession"], false);
        assert_eq!(plain["maxTurns"], 1);
        // `buildQueryEnv(undefined, account)`: the account's OAuth token, no API key.
        assert_eq!(plain["env"]["CLAUDE_CODE_OAUTH_TOKEN"], "sk-ant-oat01-test");
        assert_eq!(plain["env"]["ANTHROPIC_API_KEY"], "");
        assert_eq!(plain["env"]["CLAUDE_CODE_ENTRYPOINT"], "ppm");

        let schema = serde_json::json!({"type": "object"});
        let all = one_shot_options(
            &server,
            &ai,
            cli,
            &crate::accounts::CliLogin::default(),
            &serde_json::json!({"model": "m", "system": "s", "effort": "low", "noThinking": true, "jsonSchema": schema}),
        );
        assert_eq!(all["effort"], "low");
        assert_eq!(all["thinking"], serde_json::json!({"type": "disabled"}));
        assert_eq!(all["outputFormat"], serde_json::json!({"type": "json_schema", "schema": schema}));
        assert_eq!(all["maxTurns"], 3, "a schema gets three turns");
        assert!(all.get("allowedTools").is_none());
        let web = one_shot_options(&server, &ai, cli, &crate::accounts::CliLogin::default(), &serde_json::json!({"model": "m", "system": "s", "webSearch": true, "effort": ""}));
        assert_eq!((web["tools"].clone(), web["allowedTools"].clone()), (serde_json::json!(["WebSearch"]), serde_json::json!(["WebSearch"])));
        assert_eq!(web["maxTurns"], 12);
        assert!(web.get("effort").is_none(), "an empty effort is left out, as `input.effort &&`");
        assert!(web.get("thinking").is_none());
    }

    /// TS `fetchFromSdk`'s options: settings sources, one turn, and the server's own environment.
    #[test]
    fn supported_commands_options_are_ts_fetch_from_sdk_s() {
        let o = supported_commands_options(std::ffi::OsStr::new("/opt/claude"), Path::new("/work"));
        let mut keys: Vec<&str> = o.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["cwd", "env", "maxTurns", "pathToClaudeCodeExecutable", "settingSources"]);
        assert_eq!((o["maxTurns"].as_u64(), o["cwd"].as_str()), (Some(1), Some("/work")));
        // `chatSessionCliEnv(undefined, process.env)`: the server's own env through the spawn wrapper, nothing of PPM's.
        let expected = crate::chat_session_processes::cli_env_map(std::env::vars().collect(), None);
        assert_eq!(o["env"], serde_json::json!(expected));
    }
}

/// One line of the SDK host's stderr. A line that starts a message is a record of its own, at WARN for a Node warning
/// and ERROR for an error; an indented one (a stack frame, the rest of an object) goes out as before, so the Logs
/// window keeps it with the message above it.
fn sdk_host_stderr_line(line: &str) {
    let level = sdk_host_line_level(line);
    match level {
        None => crate::plog::emit_continuation("[sdk-host] ", format_args!("{line}")),
        Some(crate::plog::Level::Warn) => log_warn!("sdk-host", "{line}"),
        Some(crate::plog::Level::Error) => log_error!("sdk-host", "{line}"),
        Some(_) => log_info!("sdk-host", "{line}"),
    }
}

fn sdk_host_line_level(line: &str) -> Option<crate::plog::Level> {
    use crate::plog::Level;
    if line.is_empty() || line.starts_with(char::is_whitespace) || line.starts_with('}') {
        return None;
    }
    let head = line.trim_start_matches("(node:").trim_start_matches(|c: char| c.is_ascii_digit() || c == ')' || c == ' ');
    if head.starts_with("Warning") || head.contains("Warning: ") {
        Some(Level::Warn)
    } else if head.starts_with("Error") || head.contains("Error: ") || head.starts_with("Uncaught") || head.starts_with("Unhandled") {
        Some(Level::Error)
    } else {
        Some(Level::Info)
    }
}

#[cfg(test)]
mod stderr_line_tests {
    use super::sdk_host_line_level;
    use crate::plog::Level;

    #[test]
    fn a_message_is_leveled_and_its_stack_stays_with_it() {
        assert_eq!(sdk_host_line_level("Warning: canUseTool will not be called"), Some(Level::Warn));
        assert_eq!(sdk_host_line_level("(node:123) Warning: something"), Some(Level::Warn));
        assert_eq!(sdk_host_line_level("TypeError: boom"), Some(Level::Error));
        assert_eq!(sdk_host_line_level("Claude Agent SDK loaded"), Some(Level::Info));
        assert_eq!(sdk_host_line_level("      at openQuery (/x.js:1:2)"), None);
        assert_eq!(sdk_host_line_level(" code: \"X\""), None);
        assert_eq!(sdk_host_line_level(""), None);
    }
}
