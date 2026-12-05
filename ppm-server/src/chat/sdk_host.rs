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
}

static SETUP: OnceLock<Setup> = OnceLock::new();

/// Records the switch for this process. The first call wins.
pub(crate) fn init(on: bool, home: PathBuf) {
    let _ = SETUP.set(Setup { on, home });
}

/// For a CLI command: the switch from its database when it has one, else the environment's. `ppm_dir` is the
/// command's PPM directory.
pub(crate) fn init_cli(db: Option<&rusqlite::Connection>, ppm_dir: &Path) {
    let on = match db {
        Some(db) => switch_in(db),
        None => env_override().unwrap_or(false),
    };
    init(on, cli_home(ppm_dir));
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
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("sdk-host")
        .enable_all()
        .build()
        .map_err(|e| format!("the SDK host's runtime did not start: {e}"))?;
    let script = crate::app_files::root()
        .map_err(|e| e.to_string())?
        .join(crate::app_files::script("scripts/sdk-host/main.ts"));
    let mut config = Config::new(script, setup.home.clone());
    config.log = std::sync::Arc::new(|line: &str| eprintln!("[sdk-host] {line}"));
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
                eprintln!("[sdk-host] {e}");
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
}
