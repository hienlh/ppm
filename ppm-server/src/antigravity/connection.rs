#[cfg(not(windows))]
use crate::platform::terminate_pid;
use crate::platform::{pid_is_alive, ProcessId};
use regex::Regex;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    process::Command,
    sync::{oneshot, Mutex as AsyncMutex, Notify},
};

pub const DEFAULT_DAEMON_IDLE_TTL_MS: u64 = 120_000;
const MAX_LS_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct AntigravityPaths {
    pub home: PathBuf,
    pub brain_dirs: Vec<PathBuf>,
    pub ls_log_path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageServerConnection {
    pub address: String,
    pub csrf_token: String,
}

pub fn resolve_paths(custom_home: Option<&Path>, ppm_home: Option<&Path>) -> AntigravityPaths {
    let home = custom_home
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .or_else(crate::platform::user_home_dir)
        .unwrap_or_default();
    let gemini_dir = home.join(".gemini");
    let mut candidates = Vec::new();
    if custom_home.is_none() {
        if let Some(app_data) = std::env::var_os("ANTIGRAVITY_APP_DATA_DIR").filter(|v| !v.is_empty()) {
            candidates.push(PathBuf::from(app_data).join("brain"));
        }
    }
    candidates.push(gemini_dir.join("antigravity").join("brain"));
    candidates.push(gemini_dir.join("antigravity-ide").join("brain"));
    candidates.push(gemini_dir.join("antigravity-cli").join("brain"));
    if custom_home.is_none() {
        if let Some(ppm) = ppm_home {
            let accounts_dir = ppm.join("antigravity-accounts");
            if let Ok(entries) = std::fs::read_dir(&accounts_dir) {
                for entry in entries.flatten() {
                    let acct_gemini = entry.path().join(".gemini");
                    candidates.push(acct_gemini.join("antigravity").join("brain"));
                    candidates.push(acct_gemini.join("antigravity-cli").join("brain"));
                }
            }
        }
    }
    let mut seen = HashSet::new();
    let mut brain_dirs = Vec::new();
    for dir in candidates {
        let resolved = if dir.is_absolute() {
            dir
        } else {
            std::env::current_dir().map(|cwd| cwd.join(&dir)).unwrap_or(dir)
        };
        if seen.insert(resolved.clone()) {
            brain_dirs.push(resolved);
        }
    }
    AntigravityPaths {
        ls_log_path: home.join(".config").join("Antigravity").join("logs").join("language_server.log"),
        home,
        brain_dirs,
    }
}

const AGY_ENV_ALLOWLIST_UNIX: &[&str] = &[
    "HOME",
    "USER",
    "LOGNAME",
    "PATH",
    "LANG",
    "LC_ALL",
    "XDG_RUNTIME_DIR",
    "DBUS_SESSION_BUS_ADDRESS",
    "SHELL",
];

const AGY_ENV_ALLOWLIST_WINDOWS: &[&str] = &[
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "SystemRoot",
    "COMSPEC",
    "PATHEXT",
    "TEMP",
    "TMP",
];

fn find_agy_executable_for(
    custom_home: Option<&Path>,
    env_exe: Option<&std::ffi::OsStr>,
    default_home: Option<&Path>,
    path_env: Option<&std::ffi::OsStr>,
    win32: bool,
    pathext: Option<&str>,
) -> Option<PathBuf> {
    let probe = |p: &Path| -> Option<PathBuf> {
        if win32 {
            crate::storage::platform_win::find_file_with_pathext(p, pathext, false)
        } else {
            p.is_file().then(|| p.to_path_buf())
        }
    };
    let home = custom_home
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .or_else(|| default_home.map(Path::to_path_buf))
        .unwrap_or_default();
    if let Some(exe) = env_exe.filter(|v| !v.is_empty()) {
        if let Some(found) = probe(Path::new(exe)) {
            return Some(found);
        }
    }
    if !home.as_os_str().is_empty() {
        if let Some(found) = probe(&home.join(".local").join("bin").join("agy")) {
            return Some(found);
        }
    }
    if let Some(dir) = default_home.filter(|p| !p.as_os_str().is_empty()) {
        if let Some(found) = probe(&dir.join(".local").join("bin").join("agy")) {
            return Some(found);
        }
    }
    if win32 {
        if let Some(path_var) = path_env {
            for dir in std::env::split_paths(path_var) {
                if let Some(found) = probe(&dir.join("agy")) {
                    return Some(found);
                }
            }
        }
        return None;
    }
    [PathBuf::from("/usr/local/bin/agy"), PathBuf::from("/usr/bin/agy")]
        .into_iter()
        .find(|p| p.is_file())
}

pub fn find_agy_executable(custom_home: Option<&Path>) -> Option<PathBuf> {
    let env_exe = std::env::var_os("ANTIGRAVITY_AGY_EXE");
    let default_home = crate::platform::user_home_dir();
    let path_env = std::env::var_os("PATH");
    let pathext = std::env::var("PATHEXT").ok();
    find_agy_executable_for(
        custom_home,
        env_exe.as_deref(),
        default_home.as_deref(),
        path_env.as_deref(),
        cfg!(windows),
        pathext.as_deref(),
    )
}

pub fn is_available(ppm_home: Option<&Path>) -> bool {
    if find_agy_executable(None).is_some() {
        return true;
    }
    resolve_paths(None, ppm_home)
        .brain_dirs
        .iter()
        .any(|d| d.exists())
}

fn build_agy_env_for<F>(
    win32: bool,
    mut lookup: F,
    home: Option<&Path>,
    account_home: bool,
) -> Vec<(String, std::ffi::OsString)>
where
    F: FnMut(&str) -> Option<std::ffi::OsString>,
{
    let mut pairs = Vec::new();
    for &key in AGY_ENV_ALLOWLIST_UNIX {
        if let Some(v) = lookup(key).filter(|v| !v.is_empty()) {
            pairs.push((key.to_owned(), v));
        }
    }
    if win32 {
        for &key in AGY_ENV_ALLOWLIST_WINDOWS {
            if let Some(v) = lookup(key).filter(|v| !v.is_empty()) {
                pairs.push((key.to_owned(), v));
            }
        }
    }
    if let Some(h) = home.filter(|p| !p.as_os_str().is_empty()) {
        pairs.retain(|(k, _)| k != "HOME" && !(win32 && k == "USERPROFILE"));
        pairs.push(("HOME".to_owned(), h.as_os_str().to_owned()));
        if win32 {
            pairs.push(("USERPROFILE".to_owned(), h.as_os_str().to_owned()));
        }
        if account_home {
            pairs.push(("WSL_DISTRO_NAME".to_owned(), "ppm".into()));
            // Current agy uses the OS keyring unless explicitly forced to files.
            // Keep managed accounts isolated for login, quota refresh and chat.
            pairs.push(("AGY_CLI_FORCE_FILE_TOKEN_STORAGE".to_owned(), "1".into()));
        }
    }
    pairs.push(("PPM_AI_CHAT".to_owned(), "1".into()));
    pairs
}

pub fn apply_agy_env(cmd: &mut Command, home: Option<&Path>, account_home: bool) {
    cmd.env_clear().kill_on_drop(true);
    for (k, v) in build_agy_env_for(cfg!(windows), |key| std::env::var_os(key), home, account_home) {
        cmd.env(k, v);
    }
}

pub fn agy_command(home: Option<&Path>, account_home: bool) -> Option<Command> {
    let exe = find_agy_executable(home)?;
    let mut cmd = Command::new(exe);
    apply_agy_env(&mut cmd, home, account_home);
    Some(cmd)
}

pub(super) fn has_oauth_token(home: &Path) -> bool {
    [
        ".gemini/antigravity-cli/antigravity-oauth-token",
        ".gemini/jetski-standalone-oauth-token",
    ]
    .iter()
    .any(|relative| home.join(relative).is_file())
}

pub fn parse_http_port_from_ls_log(log_content: &str) -> Option<u16> {
    static RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"listening on random port at (\d+) for HTTP\b").unwrap());
    RE.captures_iter(log_content)
        .last()
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().parse::<u16>().ok())
        .filter(|&port| port > 0)
}

fn is_pid_alive(pid: i32) -> bool {
    ProcessId::from_raw(pid).is_some_and(pid_is_alive)
}

pub fn discover_daemon_connection(home: &Path) -> Option<LanguageServerConnection> {
    let dirs = [
        home.join(".gemini").join("antigravity").join("daemon"),
        home.join(".gemini").join("antigravity-ide").join("daemon"),
    ];
    for daemon_dir in dirs {
        let Ok(entries) = std::fs::read_dir(&daemon_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if !((name.starts_with("ls_") || name.starts_with("hub_")) && name.ends_with(".json")) {
                continue;
            }
            let Ok(raw) = std::fs::read_to_string(entry.path()) else {
                continue;
            };
            let Ok(info) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            if let Some(pid) = info.get("pid").and_then(Value::as_i64).filter(|&p| p != 0) {
                if i32::try_from(pid).map_or(true, |p| !is_pid_alive(p)) {
                    continue;
                }
            }
            let port = info
                .get("httpPort")
                .and_then(Value::as_u64)
                .and_then(|p| u16::try_from(p).ok())
                .filter(|&p| p > 0);
            let csrf = info.get("csrfToken").and_then(Value::as_str);
            if let (Some(http_port), Some(csrf_token)) = (port, csrf) {
                return Some(LanguageServerConnection {
                    address: format!("127.0.0.1:{http_port}"),
                    csrf_token: csrf_token.to_owned(),
                });
            }
        }
    }
    None
}

fn discover_csrf_token_from_proc(expected_home: &Path) -> Option<String> {
    let expected = format!("HOME={}", expected_home.to_string_lossy());
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return None;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid_str) = name.to_str() else { continue };
        if !pid_str.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(cmdline_bytes) = std::fs::read(entry.path().join("cmdline")) else {
            continue;
        };
        let cmdline = String::from_utf8_lossy(&cmdline_bytes);
        if !cmdline.contains("language_server") {
            continue;
        }
        let args: Vec<&str> = cmdline.split('\0').collect();
        let mut token = None;
        for i in 0..args.len() {
            let arg = args[i];
            if (arg == "-csrf_token" || arg == "--csrf_token")
                && args.get(i + 1).is_some_and(|v| !v.is_empty())
            {
                token = Some(args[i + 1].to_owned());
                break;
            }
            if let Some(val) = arg
                .strip_prefix("--csrf_token=")
                .or_else(|| arg.strip_prefix("-csrf_token="))
                .filter(|v| !v.is_empty())
            {
                token = Some(val.to_owned());
                break;
            }
        }
        let Some(token) = token else { continue };
        let Ok(env_bytes) = std::fs::read(entry.path().join("environ")) else {
            continue;
        };
        let environ = String::from_utf8_lossy(&env_bytes);
        if environ.split('\0').any(|kv| kv == expected) {
            return Some(token);
        }
    }
    None
}

pub fn discover_language_server_connection(
    custom_home: Option<&Path>,
) -> Option<LanguageServerConnection> {
    let custom = custom_home.filter(|p| !p.as_os_str().is_empty());
    let env_addr = if custom.is_none() {
        std::env::var("ANTIGRAVITY_LS_ADDRESS")
            .ok()
            .filter(|v| !v.is_empty())
    } else {
        None
    };
    let env_csrf = if custom.is_none() {
        std::env::var("ANTIGRAVITY_CSRF_TOKEN")
            .ok()
            .filter(|v| !v.is_empty())
    } else {
        None
    };
    if let (Some(address), Some(csrf_token)) = (&env_addr, &env_csrf) {
        return Some(LanguageServerConnection {
            address: address.clone(),
            csrf_token: csrf_token.clone(),
        });
    }

    let paths = resolve_paths(custom, None);
    if let Some(conn) = discover_daemon_connection(&paths.home) {
        return Some(conn);
    }

    if custom.is_some() && !paths.ls_log_path.exists() {
        return None;
    }

    let mut address = env_addr;
    if address.is_none() && paths.ls_log_path.exists() {
        if let Ok(content) = std::fs::read_to_string(&paths.ls_log_path) {
            if let Some(port) = parse_http_port_from_ls_log(&content) {
                address = Some(format!("localhost:{port}"));
            }
        }
    }
    let csrf_token = env_csrf.or_else(|| discover_csrf_token_from_proc(&paths.home));
    match (address, csrf_token) {
        (Some(address), Some(csrf_token)) => Some(LanguageServerConnection {
            address,
            csrf_token,
        }),
        _ => None,
    }
}

struct ManagedDaemon {
    touch: Arc<Notify>,
    stop: Option<oneshot::Sender<()>>,
    done: Option<tokio::sync::watch::Receiver<bool>>,
    pid: Option<u32>,
    #[cfg(windows)]
    tree: Arc<Mutex<crate::win_proc_tree::CliProcessTree>>,
}

static MANAGED_DAEMONS: LazyLock<Mutex<HashMap<PathBuf, ManagedDaemon>>> =
    LazyLock::new(Default::default);
static START_LOCKS: LazyLock<Mutex<HashMap<PathBuf, Arc<AsyncMutex<()>>>>> =
    LazyLock::new(Default::default);

fn start_lock(home: &Path) -> Arc<AsyncMutex<()>> {
    START_LOCKS
        .lock()
        .unwrap()
        .entry(home.to_path_buf())
        .or_insert_with(|| Arc::new(AsyncMutex::new(())))
        .clone()
}

pub fn touch_managed_daemon(custom_home: &Path) {
    if let Some(entry) = MANAGED_DAEMONS.lock().unwrap().get(custom_home) {
        entry.touch.notify_one();
    }
}

pub fn stop_managed_language_server(custom_home: &Path) {
    if let Some(mut entry) = MANAGED_DAEMONS.lock().unwrap().remove(custom_home) {
        #[cfg(windows)]
        entry.tree.lock().unwrap().terminate();
        #[cfg(not(windows))]
        if let Some(pid) = entry.pid.and_then(ProcessId::from_u32) {
            let _ = terminate_pid(pid);
        }
        if let Some(stop) = entry.stop.take() {
            let _ = stop.send(());
        }
    }
}

pub async fn stop_managed_language_server_wait(custom_home: &Path) {
    let done = {
        let mut map = MANAGED_DAEMONS.lock().unwrap();
        if let Some(mut entry) = map.remove(custom_home) {
            #[cfg(windows)]
            entry.tree.lock().unwrap().terminate();
            #[cfg(not(windows))]
            if let Some(pid) = entry.pid.and_then(ProcessId::from_u32) {
                let _ = terminate_pid(pid);
            }
            if let Some(stop) = entry.stop.take() {
                let _ = stop.send(());
            }
            entry.done.take()
        } else {
            None
        }
    };
    if let Some(mut rx) = done {
        let _ = tokio::time::timeout(Duration::from_secs(2), rx.wait_for(|&v| v)).await;
    }
}

pub async fn ensure_language_server_connection(
    custom_home: Option<&Path>,
    idle_ttl_ms: u64,
) -> Option<LanguageServerConnection> {
    let custom = custom_home.filter(|p| !p.as_os_str().is_empty());
    if let Some(existing) = discover_language_server_connection(custom) {
        if let Some(home) = custom {
            touch_managed_daemon(home);
        }
        return Some(existing);
    }

    let home = custom?;
    if !has_oauth_token(home) {
        return None;
    }

    let lock = start_lock(home);
    let _guard = lock.lock().await;

    if let Some(existing) = discover_language_server_connection(Some(home)) {
        touch_managed_daemon(home);
        return Some(existing);
    }

    let ls_bin = std::env::var("ANTIGRAVITY_LS_BIN")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "/opt/Antigravity/resources/bin/language_server".into());
    if !Path::new(&ls_bin).is_file() {
        return None;
    }

    let daemon_dir = home.join(".gemini/antigravity/daemon");
    let _ = std::fs::create_dir_all(&daemon_dir);
    let csrf = uuid::Uuid::new_v4().to_string();

    let mut cmd = Command::new(&ls_bin);
    apply_agy_env(&mut cmd, Some(home), true);
    cmd.args([
        "--standalone",
        "--persistent_mode",
        "--exit_on_stdin_close",
        "--override_ide_name",
        "antigravity",
        "--subclient_type",
        "hub",
        "--override_ide_version",
        "2.29.0",
        "--override_user_agent_name",
        "antigravity",
        "--https_server_port",
        "0",
        "--csrf_token",
        &csrf,
        "--app_data_dir",
        "antigravity",
        "--api_server_url",
        "https://generativelanguage.googleapis.com",
        "--cloud_code_endpoint",
        "https://daily-cloudcode-pa.googleapis.com",
    ])
    .stdin(Stdio::piped())
    .stdout(Stdio::null())
    .stderr(Stdio::null());

    let mut child = cmd.spawn().ok()?;
    let pid = child.id();
    #[cfg(windows)]
    let cli_tree = Arc::new(Mutex::new(crate::win_proc_tree::CliProcessTree::attach(pid)));
    let stdin = child.stdin.take();

    let touch = Arc::new(Notify::new());
    let (stop_tx, mut stop_rx) = oneshot::channel::<()>();
    let (done_tx, done_rx) = tokio::sync::watch::channel(false);
    let exited = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let exited_bg = exited.clone();
    let touch_bg = touch.clone();
    let home_bg = home.to_path_buf();
    let ttl = Duration::from_millis(idle_ttl_ms.max(6_000));
    #[cfg(windows)]
    let tree_bg = cli_tree.clone();

    MANAGED_DAEMONS.lock().unwrap().insert(
        home.to_path_buf(),
        ManagedDaemon {
            touch,
            stop: Some(stop_tx),
            done: Some(done_rx),
            pid,
            #[cfg(windows)]
            tree: cli_tree,
        },
    );

    tokio::spawn(async move {
        let _keep_stdin = stdin;
        let deadline = tokio::time::sleep(ttl);
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                _ = &mut stop_rx => {
                    #[cfg(windows)]
                    {
                        tree_bg.lock().unwrap().terminate();
                    }
                    #[cfg(not(windows))]
                    if let Some(p) = child.id().and_then(ProcessId::from_u32) {
                        let _ = terminate_pid(p);
                    }
                    let _ = child.start_kill();
                    let _ = child.wait().await;
                    break;
                }
                _ = child.wait() => {
                    #[cfg(windows)]
                    {
                        let mut guard = tree_bg.lock().unwrap();
                        let leftovers = guard.snapshot_leftovers();
                        guard.finish_and_reap("agy-ls", leftovers);
                    }
                    exited_bg.store(true, std::sync::atomic::Ordering::Relaxed);
                    break;
                }
                _ = touch_bg.notified() => {
                    deadline.as_mut().reset(tokio::time::Instant::now() + ttl);
                }
                _ = &mut deadline => {
                    #[cfg(windows)]
                    {
                        tree_bg.lock().unwrap().terminate();
                    }
                    #[cfg(not(windows))]
                    if let Some(p) = child.id().and_then(ProcessId::from_u32) {
                        let _ = terminate_pid(p);
                    }
                    let _ = child.start_kill();
                    let _ = child.wait().await;
                    break;
                }
            }
        }
        let mut map = MANAGED_DAEMONS.lock().unwrap();
        if map.get(&home_bg).is_some_and(|e| e.pid == pid) {
            map.remove(&home_bg);
        }
        let _ = done_tx.send(true);
    });

    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    while !exited.load(std::sync::atomic::Ordering::Relaxed)
        && tokio::time::Instant::now() < deadline
    {
        if let Some(conn) = discover_daemon_connection(home) {
            touch_managed_daemon(home);
            return Some(conn);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    stop_managed_language_server(home);
    None
}

fn decode_chunked(mut input: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let Some(pos) = input.windows(2).position(|w| w == b"\r\n") else {
            return Err("malformed chunked response".into());
        };
        let size_line = std::str::from_utf8(&input[..pos])
            .map_err(|_| "invalid chunk size".to_string())?;
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_hex, 16)
            .map_err(|_| "invalid chunk size hex".to_string())?;
        input = &input[pos + 2..];
        if size == 0 {
            break;
        }
        if input.len() < size + 2 {
            return Err("truncated chunk".into());
        }
        out.extend_from_slice(&input[..size]);
        input = &input[size + 2..];
    }
    Ok(out)
}

pub async fn call_ls_rpc(
    conn: &LanguageServerConnection,
    method: &str,
    timeout_ms: u64,
) -> Result<Option<Value>, String> {
    if conn.address.contains(['\r', '\n', '\0'])
        || conn.csrf_token.contains(['\r', '\n', '\0'])
        || method.contains(['\r', '\n', '\0', ' '])
    {
        return Err("invalid language server connection header".into());
    }
    let fut = async {
        let mut stream = TcpStream::connect(&conn.address)
            .await
            .map_err(|e| format!("ls connect failed: {e}"))?;
        let req = format!(
            "POST /exa.language_server_pb.LanguageServerService/{method} HTTP/1.1\r\n\
             Host: {}\r\n\
             Content-Type: application/json\r\n\
             x-codeium-csrf-token: {}\r\n\
             Content-Length: 2\r\n\
             Connection: close\r\n\
             \r\n\
             {{}}",
            conn.address, conn.csrf_token
        );
        stream
            .write_all(req.as_bytes())
            .await
            .map_err(|e| format!("ls write failed: {e}"))?;
        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let n = stream
                .read(&mut buf)
                .await
                .map_err(|e| format!("ls read failed: {e}"))?;
            if n == 0 {
                break;
            }
            if raw.len() + n > MAX_LS_RESPONSE_BYTES {
                return Err("ls response exceeded limit".into());
            }
            raw.extend_from_slice(&buf[..n]);
        }
        let Some(split) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
            return Err("malformed HTTP response from language server".into());
        };
        let header_str = String::from_utf8_lossy(&raw[..split]);
        let mut lines = header_str.lines();
        let status_line = lines.next().unwrap_or("");
        let status: u16 = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| "invalid HTTP status line".to_string())?;
        if !(200..300).contains(&status) {
            return Ok(None);
        }
        let chunked = lines.any(|l| {
            l.split_once(':').is_some_and(|(k, v)| {
                k.trim().eq_ignore_ascii_case("transfer-encoding")
                    && v.to_ascii_lowercase().contains("chunked")
            })
        });
        let body_slice = &raw[split + 4..];
        let body = if chunked {
            decode_chunked(body_slice)?
        } else {
            body_slice.to_vec()
        };
        let parsed: Value = serde_json::from_slice(&body)
            .map_err(|e| format!("invalid JSON from language server: {e}"))?;
        Ok(Some(parsed))
    };

    tokio::time::timeout(Duration::from_millis(timeout_ms), fut)
        .await
        .map_err(|_| format!("language server RPC {method} timed out"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_last_http_port_from_ls_log() {
        let log = "listening on random port at 40111 for HTTP\n\
                   listening on random port at 40222 for HTTPS\n\
                   listening on random port at 40333 for HTTP\n";
        assert_eq!(parse_http_port_from_ls_log(log), Some(40333));
        assert_eq!(parse_http_port_from_ls_log("nothing here"), None);
    }

    #[test]
    fn find_agy_executable_resolves_pathext_and_path_on_windows() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let local_bin = home.join(".local").join("bin");
        let path_bin = tmp.path().join("pathbin");
        std::fs::create_dir_all(&local_bin).unwrap();
        std::fs::create_dir_all(&path_bin).unwrap();

        let path_cmd = path_bin.join("agy.cmd");
        std::fs::write(&path_cmd, b"@echo off\r\n").unwrap();
        let joined = std::env::join_paths([&path_bin]).unwrap();

        // Finds agy.cmd on PATH when win32=true.
        assert_eq!(
            find_agy_executable_for(None, None, Some(&home), Some(&joined), true, Some(".COM;.EXE;.BAT;.CMD")),
            Some(path_cmd.clone())
        );

        // Prefers <home>/.local/bin/agy.exe over PATH.
        let local_exe = local_bin.join("agy.exe");
        std::fs::write(&local_exe, b"mz").unwrap();
        assert_eq!(
            find_agy_executable_for(None, None, Some(&home), Some(&joined), true, None),
            Some(local_exe.clone())
        );

        // Explicit ANTIGRAVITY_AGY_EXE without extension resolves via PATHEXT on win32.
        let env_base = path_bin.join("agy");
        assert_eq!(
            find_agy_executable_for(
                None,
                Some(env_base.as_os_str()),
                Some(&home),
                None,
                true,
                Some(".COM;.EXE;.BAT;.CMD")
            ),
            Some(path_cmd)
        );

        // Unix does not match .exe under <home>/.local/bin or PATH.
        assert_ne!(
            find_agy_executable_for(None, None, Some(&home), Some(&joined), false, Some(".EXE")),
            Some(local_exe)
        );
    }

    #[test]
    fn agy_env_keeps_windows_vars_and_overrides_userprofile_for_custom_home() {
        let fake_env: HashMap<&str, &str> = HashMap::from([
            ("HOME", "/unix/home"),
            ("PATH", "C:\\Windows\\System32"),
            ("USERPROFILE", "C:\\Users\\alice"),
            ("APPDATA", "C:\\Users\\alice\\AppData\\Roaming"),
            ("LOCALAPPDATA", "C:\\Users\\alice\\AppData\\Local"),
            ("SystemRoot", "C:\\Windows"),
            ("COMSPEC", "C:\\Windows\\System32\\cmd.exe"),
            ("PATHEXT", ".COM;.EXE;.BAT;.CMD"),
            ("TEMP", "C:\\Users\\alice\\AppData\\Local\\Temp"),
            ("TMP", "C:\\Users\\alice\\AppData\\Local\\Temp"),
            ("PPM_AUTH_TOKEN", "secret-token"),
            ("PPM_CHAT_TOKEN", "inherited-chat-token"),
        ]);
        let lookup = |k: &str| fake_env.get(k).map(|v| std::ffi::OsString::from(*v));

        let win_default: HashMap<String, String> = build_agy_env_for(true, lookup, None, false)
            .into_iter()
            .map(|(k, v)| (k, v.to_string_lossy().into_owned()))
            .collect();
        for key in [
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
            "SystemRoot",
            "COMSPEC",
            "PATHEXT",
            "TEMP",
            "TMP",
            "PATH",
        ] {
            assert_eq!(win_default.get(key).map(String::as_str), fake_env.get(key).copied(), "missing {key}");
        }
        assert_eq!(win_default.get("PPM_AI_CHAT").map(String::as_str), Some("1"));
        assert!(!win_default.contains_key("PPM_AUTH_TOKEN"));
        // The chat's own token is added by the chat (`extra_env`), never taken from the server's environment.
        assert!(!win_default.contains_key("PPM_CHAT_TOKEN"));

        // Isolated account home overrides both HOME and USERPROFILE on Windows.
        let iso = Path::new("C:\\Users\\alice\\.ppm\\antigravity-accounts\\acct1");
        let win_iso: HashMap<String, String> = build_agy_env_for(true, lookup, Some(iso), true)
            .into_iter()
            .map(|(k, v)| (k, v.to_string_lossy().into_owned()))
            .collect();
        assert_eq!(win_iso.get("HOME").map(String::as_str), Some(iso.to_str().unwrap()));
        assert_eq!(win_iso.get("USERPROFILE").map(String::as_str), Some(iso.to_str().unwrap()));
        assert_eq!(win_iso.get("WSL_DISTRO_NAME").map(String::as_str), Some("ppm"));
        assert_eq!(win_iso.get("AGY_CLI_FORCE_FILE_TOKEN_STORAGE").map(String::as_str), Some("1"));
        assert!(!win_default.contains_key("AGY_CLI_FORCE_FILE_TOKEN_STORAGE"));

        // Unix allowlist does not pull Windows-only variables.
        let unix_env: HashMap<String, String> = build_agy_env_for(false, lookup, None, false)
            .into_iter()
            .map(|(k, v)| (k, v.to_string_lossy().into_owned()))
            .collect();
        assert!(!unix_env.contains_key("USERPROFILE"));
        assert!(!unix_env.contains_key("APPDATA"));
        assert!(!unix_env.contains_key("COMSPEC"));
        assert_eq!(unix_env.get("HOME").map(String::as_str), Some("/unix/home"));
    }
}
