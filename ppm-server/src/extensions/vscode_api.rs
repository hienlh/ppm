//! The vscode-compat verbs an extension's worker asks the main side for, as TS registers them in
//! `src/services/extension-rpc-handlers.ts` (commands, window prompts and tabs, `workspace.fs`,
//! `findFiles`, `process:spawn`), plus `usage:get` (`extension-api/extension-usage-handlers.ts`).
//!
//! Every one of them can wait (a person, a process, the disk), so the host runs each as a job of its
//! own: a rebuilt host drops its jobs, which ends a dialog's wait, dismisses it, and kills a spawned
//! process, as TS's call registry does for the worker generation that asked.
use super::catalog;
use crate::Server;
use serde_json::{json, Map, Value};
use std::{
    collections::HashMap,
    io,
    path::{Component, Path, PathBuf},
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tokio::sync::{broadcast, oneshot};

/// The verbs this module answers; the host sends every other one where it went before.
pub(super) const METHODS: &[&str] = &[
    "commands:execute",
    "commands:list",
    "window:showMessage",
    "window:showQuickPick",
    "window:showInputBox",
    "window:showComposer",
    "window:openTab",
    "window:switchProject",
    "workspace:fs:readFile",
    "workspace:fs:writeFile",
    "workspace:fs:stat",
    "workspace:fs:readDirectory",
    "workspace:findFiles",
    "process:spawn",
    "usage:get",
];

/// TS `BROWSER_PROMPT_TIMEOUT_MS`: how long a toast with buttons waits for a click.
const PROMPT_TIMEOUT: Duration = Duration::from_secs(30);
/// TS `EXTENSION_DIALOG_TIMEOUT_MS`: a quick pick, input box or composer waits as long as the worker does.
const DIALOG_TIMEOUT: Duration = Duration::from_secs(600);
/// TS `MAX_SPAWN_TIMEOUT_MS` / `DEFAULT_SPAWN_TIMEOUT_MS`.
pub(super) const MAX_SPAWN_TIMEOUT_MS: f64 = 15.0 * 60_000.0;
const DEFAULT_SPAWN_TIMEOUT_MS: f64 = 30_000.0;
/// `gh` runs under the host user's own GitHub login: the same trust as `git` with its credentials.
pub(super) const ALLOWED_SPAWN_COMMANDS: [&str; 6] = ["git", "gh", "node", "bun", "npx", "sqlite3"];
pub(super) const BLOCKED_ENV_KEYS: [&str; 5] = ["PATH", "HOME", "LD_PRELOAD", "DYLD_INSERT_LIBRARIES", "LD_LIBRARY_PATH"];

/// What the browsers and the host share for the prompts an extension raises: the answers still awaited
/// (TS `pendingRequests`), how many extension sockets are open (TS `getExtClientCount`), and the zone the
/// last browser reported (TS `client-timezone.ts`, memory only).
#[derive(Clone, Default)]
pub struct Bridge(Arc<BridgeState>);
#[derive(Default)]
struct BridgeState {
    pending: Mutex<HashMap<String, oneshot::Sender<Option<Value>>>>,
    clients: AtomicUsize,
    counter: AtomicU64,
    time_zone: Mutex<Option<Value>>,
    refusals: Mutex<HashMap<&'static str, (Instant, u64)>>,
}

/// An open extension socket, counted until it is dropped.
pub struct Client(Bridge);
impl Drop for Client {
    fn drop(&mut self) {
        self.0 .0.clients.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Removes an unanswered request when its wait ends however it ends.
struct Waiting<'a> {
    bridge: &'a Bridge,
    id: String,
}
impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.bridge.0.pending.lock().unwrap().remove(&self.id);
    }
}

/// Sends a dialog's dismiss however its wait ends: an answer, the timeout, or a rebuilt host dropping the job.
struct Dismiss {
    emit: broadcast::Sender<Value>,
    message: Value,
}
impl Drop for Dismiss {
    fn drop(&mut self) {
        let _ = self.emit.send(self.message.take());
    }
}

impl Bridge {
    pub fn connect(&self) -> Client {
        self.0.clients.fetch_add(1, Ordering::SeqCst);
        Client(self.clone())
    }
    pub fn clients(&self) -> usize {
        self.0.clients.load(Ordering::SeqCst)
    }
    /// A browser's answer (`quickpick:resolve`, `inputbox:resolve`, `composer:resolve`, `notification:action`).
    /// `None` is a field the browser left out, which TS reads as `undefined`.
    pub fn resolve(&self, id: &str, value: Option<Value>) {
        if let Some(waiter) = self.0.pending.lock().unwrap().remove(id) {
            let _ = waiter.send(value);
        }
    }
    /// TS `nextRequestId`: `req_<n>_<ms>`.
    fn next_request_id(&self) -> String {
        let n = self.0.counter.fetch_add(1, Ordering::SeqCst) + 1;
        format!("req_{n}_{}", jiff::Timestamp::now().as_millisecond())
    }
    /// TS `recordClientTimeZone`: kept only when both fields are valid; the report to pass on otherwise `None`.
    pub fn record_time_zone(&self, zone: &Value, device: &Value) -> Option<Value> {
        let zone = zone.as_str().filter(|z| valid_time_zone(z))?;
        let device = device.as_str().filter(|d| valid_device_id(d))?;
        let report = json!({"timeZone":zone,"deviceId":device});
        *self.0.time_zone.lock().unwrap() = Some(report.clone());
        Some(report)
    }
    /// TS `lastClientTimeZone`: what a rebuilt host is told when its worker says it is ready.
    pub fn time_zone(&self) -> Option<Value> {
        self.0.time_zone.lock().unwrap().clone()
    }
    /// TS `requestFromBrowser`: broadcast `message`, then wait for the first answer to `id`.
    async fn request(&self, emit: &broadcast::Sender<Value>, message: Value, id: String, timeout: Duration) -> Option<Value> {
        let (tx, rx) = oneshot::channel();
        self.0.pending.lock().unwrap().insert(id.clone(), tx);
        let _waiting = Waiting { bridge: self, id };
        let _ = emit.send(message);
        tokio::time::timeout(timeout, rx).await.ok().and_then(Result::ok).flatten()
    }
    /// TS `askBrowserDialog`: a dialog in every tab, the first answer wins, and `dismiss` goes out at the end.
    async fn dialog(&self, emit: &broadcast::Sender<Value>, show: Value, id: String, dismiss: Value) -> Option<Value> {
        let _dismiss = Dismiss { emit: emit.clone(), message: dismiss };
        self.request(emit, show, id, DIALOG_TIMEOUT).await
    }
    /// TS `logRefusal`: one WARN a minute per kind of refusal, the rest counted into the next one.
    fn refusal(&self, kind: &'static str, message: &str) {
        let mut seen = self.0.refusals.lock().unwrap();
        match seen.get_mut(kind) {
            Some((at, suppressed)) if at.elapsed() < Duration::from_secs(60) => *suppressed += 1,
            last => {
                let suppressed = last.map(|(_, n)| *n).unwrap_or(0);
                if suppressed > 0 {
                    plog!(Warn, "ext", "[WARN] [ext] ", "{message} (+{suppressed} more refused since the last one logged)");
                } else {
                    plog!(Warn, "ext", "[WARN] [ext] ", "{message}");
                }
                seen.insert(kind, (Instant::now(), 0));
            }
        }
    }
}

/// TS `isValidTimeZone`: a zone `Intl` knows, at most 64 characters.
fn valid_time_zone(zone: &str) -> bool {
    !zone.is_empty() && zone.len() <= 64 && jiff::tz::TimeZone::get(zone).is_ok()
}
/// TS `DEVICE_ID`: `^[A-Za-z0-9-]{8,64}$`, the shape `src/web/lib/device-id.ts` mints.
fn valid_device_id(id: &str) -> bool {
    (8..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// What one verb answers: `Ok(None)` is TS's `undefined`, which the worker reads with no `result` at all.
pub(super) type Answer = Result<Option<Value>, String>;

pub(super) async fn request(server: &Server, emit: &broadcast::Sender<Value>, method: &str, params: &Value) -> Answer {
    let p = |i: usize| params.get(i).unwrap_or(&Value::Null);
    let bridge = &server.ext_bridge;
    match method {
        "commands:execute" => {
            // TS answers from the contribution registry and runs nothing: it only says the command exists.
            let command = p(0).as_str().unwrap_or("");
            if contributed_commands(server).await?.iter().any(|c| c == command) {
                Ok(Some(json!({"executed":true,"command":command})))
            } else {
                Err(format!("Command not found: {command}"))
            }
        }
        "commands:list" => Ok(Some(json!(contributed_commands(server).await?))),
        "window:showMessage" => {
            let level = p(0).as_str().unwrap_or("info");
            let message = p(1).as_str().unwrap_or("");
            // An error or warning toast is something the user was told went wrong; an info one is chatter.
            match level {
                "error" => plog!(Error, "ext", "[ERROR] [ext] ", "notification: {message}"),
                "warn" => plog!(Warn, "ext", "[WARN] [ext] ", "notification: {message}"),
                _ => {}
            }
            let items = p(2).as_array().cloned().unwrap_or_default();
            let id = bridge.next_request_id();
            if items.is_empty() {
                let _ = emit.send(json!({"type":"notification","id":id,"level":level,"message":message}));
                return Ok(None);
            }
            let ask = json!({"type":"notification","id":id,"level":level,"message":message,"actions":items});
            Ok(bridge.request(emit, ask, id, PROMPT_TIMEOUT).await.filter(|v| !v.is_null()))
        }
        "window:showQuickPick" => {
            let id = bridge.next_request_id();
            let show = json!({"type":"quickpick:show","requestId":id,"items":p(0),"options":dialog_options(p(1))});
            Ok(bridge.dialog(emit, show, id.clone(), json!({"type":"quickpick:dismiss","requestId":id})).await)
        }
        "window:showInputBox" => {
            let id = bridge.next_request_id();
            let show = json!({"type":"inputbox:show","requestId":id,"options":dialog_options(p(0))});
            Ok(bridge.dialog(emit, show, id.clone(), json!({"type":"inputbox:dismiss","requestId":id})).await)
        }
        "window:showComposer" => {
            // No browser tab to answer: fail fast rather than hold the worker for the 600 s it waits.
            if bridge.clients() == 0 {
                return Ok(None);
            }
            let id = bridge.next_request_id();
            let options = if p(0).is_null() { json!({}) } else { p(0).clone() };
            let show = json!({"type":"composer:show","requestId":id,"options":options});
            let result = bridge.dialog(emit, show, id.clone(), json!({"type":"composer:dismiss","requestId":id})).await;
            Ok(result.filter(|v| !v.is_null()))
        }
        "window:openTab" => {
            let mut tab = json!({"type":"tab:open","tabType":p(0),"title":p(1),"projectId":p(2),"closable":true});
            // The worker's frame is JSON, where an absent `metadata` arrives as null; TS sends none then.
            if !p(3).is_null() {
                tab["metadata"] = p(3).clone();
            }
            if let Some(placement) = tab_placement(p(4)) {
                tab["placement"] = placement;
            }
            let _ = emit.send(tab);
            Ok(Some(json!({"ok":true})))
        }
        "window:switchProject" => {
            let _ = emit.send(json!({"type":"project:switch","projectName":p(0)}));
            Ok(Some(json!({"ok":true})))
        }
        "workspace:fs:readFile" | "workspace:fs:writeFile" | "workspace:fs:stat" | "workspace:fs:readDirectory" => {
            let path = safe_path(server, p(0)).await?;
            let method = method.to_owned();
            let content = p(1).clone();
            tokio::task::spawn_blocking(move || fs_verb(&method, &path, &content))
                .await
                .map_err(|e| e.to_string())?
                .map(Some)
        }
        "workspace:findFiles" => {
            let pattern = p(0).as_str().ok_or("Expected a glob pattern")?.to_owned();
            let max = p(1).as_f64().unwrap_or(f64::NAN);
            let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
            tokio::task::spawn_blocking(move || find_files(&cwd, &pattern, max))
                .await
                .map_err(|e| e.to_string())?
                .map(|files| Some(json!(files)))
        }
        "process:spawn" => spawn(server, p(0), p(1), p(2), p(3)).await.map(Some),
        "usage:get" => Ok(Some(usage(server).await)),
        _ => Err(format!("Unsupported extension host request: {method}")),
    }
}

/// TS `contributionRegistry.getCommands()`: every command an enabled extension contributes, in catalog order.
async fn contributed_commands(server: &Server) -> Result<Vec<String>, String> {
    let entries = catalog::entries(server).await.map_err(|e| e.1)?;
    Ok(entries
        .iter()
        .filter(|e| e.enabled)
        .flat_map(|e| e.manifest["contributes"]["commands"].as_array().cloned().unwrap_or_default())
        .filter_map(|c| c["command"].as_str().map(str::to_owned))
        .collect())
}

/// TS `normalizeDialogOptions`: extensions write VS Code's `placeHolder`, the web dialogs read `placeholder`.
fn dialog_options(options: &Value) -> Value {
    let mut o = options.as_object().cloned().unwrap_or_default();
    if let Some(hint) = o.remove("placeHolder") {
        if !o.contains_key("placeholder") && !hint.is_null() {
            o.insert("placeholder".into(), hint);
        }
    }
    Value::Object(o)
}

/// TS `parseTabPlacement`: only a literal `preferWindow: true` counts; a panel id only when short and printable.
fn tab_placement(raw: &Value) -> Option<Value> {
    if raw["preferWindow"] != true {
        return None;
    }
    let mut placement = Map::new();
    placement.insert("preferWindow".into(), json!(true));
    if let Some(panel) = raw["besidePanelId"].as_str().filter(|p| !p.is_empty() && p.len() <= 256 && p.bytes().all(|b| b.is_ascii_graphic())) {
        placement.insert("besidePanelId".into(), json!(panel));
    }
    Some(Value::Object(placement))
}

/// Node's `path.resolve(p)` against `cwd`: absolute, with `.` and `..` folded lexically (links are not followed).
fn resolve_lexical(cwd: &Path, raw: &str) -> PathBuf {
    let joined = cwd.join(raw);
    let mut out = PathBuf::new();
    for part in joined.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// TS `assertSafePath`'s test: `path.relative(root, target)` neither climbs (`..`, which also refuses a first
/// name such as `..x`, as TS does) nor leaves for another root.
fn within(root: &Path, target: &Path) -> bool {
    let same = |a: &std::ffi::OsStr, b: &std::ffi::OsStr| {
        if cfg!(windows) {
            a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())
        } else {
            a == b
        }
    };
    let mut rest = target.components();
    for part in root.components() {
        match rest.next() {
            Some(t) if same(part.as_os_str(), t.as_os_str()) => {}
            _ => return false,
        }
    }
    rest.next().is_none_or(|first| !first.as_os_str().to_string_lossy().starts_with(".."))
}

/// The roots `safe_path` allows: the server's working folder (TS parity), `<home>/extensions`, and every
/// registered project.
fn allowed_roots(cwd: &Path, home: &Path, projects: &[String]) -> Vec<PathBuf> {
    let mut roots = vec![cwd.to_path_buf(), resolve_lexical(cwd, &home.join("extensions").to_string_lossy())];
    roots.extend(projects.iter().map(|p| resolve_lexical(cwd, p)));
    roots
}

fn check_safe_path(cwd: &Path, home: &Path, projects: &[String], shown: &str) -> Result<PathBuf, String> {
    let resolved = resolve_lexical(cwd, shown);
    let roots = allowed_roots(cwd, home, projects);
    if roots.iter().any(|root| within(root, &resolved)) {
        Ok(resolved)
    } else {
        Err(format!("Path outside allowed scope: {shown}"))
    }
}

/// TS `assertSafePath`: the process's working folder, the extensions folder and every registered project.
pub(super) async fn safe_path(server: &Server, raw: &Value) -> Result<PathBuf, String> {
    let shown = raw.as_str().ok_or("The \"paths[0]\" argument must be of type string")?.to_owned();
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let projects = crate::api::db(server.clone(), |db| {
        let mut stmt = db.prepare("SELECT path FROM projects")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    })
    .await
    .map_err(|e| e.1)?;
    match check_safe_path(&cwd, &server.home, &projects, &shown) {
        Ok(resolved) => Ok(resolved),
        Err(err) => {
            server.ext_bridge.refusal("fs", &format!("fs access denied path={shown}"));
            Err(err)
        }
    }
}

/// Node's wording for a failed fs call (`ENOENT: no such file or directory, open '/x'`), which is what the
/// worker's caller sees in TS.
fn node_error(e: &io::Error, syscall: &str, path: Option<&Path>) -> String {
    let named = match e.kind() {
        io::ErrorKind::NotFound => Some(("ENOENT", "no such file or directory")),
        io::ErrorKind::PermissionDenied => Some(("EACCES", "permission denied")),
        io::ErrorKind::IsADirectory => Some(("EISDIR", "illegal operation on a directory")),
        io::ErrorKind::NotADirectory => Some(("ENOTDIR", "not a directory")),
        io::ErrorKind::AlreadyExists => Some(("EEXIST", "file already exists")),
        io::ErrorKind::ReadOnlyFilesystem => Some(("EROFS", "read-only file system")),
        io::ErrorKind::StorageFull => Some(("ENOSPC", "no space left on device")),
        _ => None,
    };
    match (named, path) {
        (Some((code, text)), Some(p)) => format!("{code}: {text}, {syscall} '{}'", p.display()),
        (Some((code, text)), None) => format!("{code}: {text}, {syscall}"),
        (None, _) => e.to_string(),
    }
}

fn fs_verb(method: &str, path: &Path, content: &Value) -> Result<Value, String> {
    use base64::Engine;
    match method {
        "workspace:fs:readFile" => {
            use std::io::Read;
            let mut file = std::fs::File::open(path).map_err(|e| node_error(&e, "open", Some(path)))?;
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes).map_err(|e| node_error(&e, "read", None))?;
            Ok(json!(base64::engine::general_purpose::STANDARD.encode(bytes)))
        }
        "workspace:fs:writeFile" => {
            let bytes = node_base64(content.as_str().unwrap_or(""));
            std::fs::write(path, bytes).map_err(|e| node_error(&e, "open", Some(path)))?;
            Ok(json!({"ok":true}))
        }
        "workspace:fs:stat" => {
            let syscall = if cfg!(target_os = "linux") { "statx" } else { "stat" };
            let meta = std::fs::metadata(path).map_err(|e| node_error(&e, syscall, Some(path)))?;
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_nanos() as f64 / 1e6)
                .unwrap_or(0.0);
            Ok(json!({"type": if meta.is_dir() { 2 } else { 1 }, "size": meta.len(), "mtime": mtime}))
        }
        _ => {
            let entries = std::fs::read_dir(path).map_err(|e| node_error(&e, "scandir", Some(path)))?;
            let mut out = Vec::new();
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let kind = match std::fs::metadata(entry.path()) {
                    Ok(m) if m.is_dir() => 2,
                    Ok(_) => 1,
                    Err(_) => 0,
                };
                out.push(json!([name, kind]));
            }
            Ok(json!(out))
        }
    }
}

/// `Buffer.from(text, "base64")`: either alphabet, anything else skipped, stops at `=`, a lone last
/// character dropped, stray low bits ignored. It never throws.
fn node_base64(text: &str) -> Vec<u8> {
    use base64::engine::{general_purpose::GeneralPurpose, DecodePaddingMode, GeneralPurposeConfig};
    use base64::Engine;
    let mut digits: String = text
        .chars()
        .take_while(|c| *c != '=')
        .filter_map(|c| match c {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '+' | '/' => Some(c),
            '-' => Some('+'),
            '_' => Some('/'),
            _ => None,
        })
        .collect();
    if digits.len() % 4 == 1 {
        digits.pop();
    }
    let config = GeneralPurposeConfig::new()
        .with_decode_allow_trailing_bits(true)
        .with_decode_padding_mode(DecodePaddingMode::RequireNone);
    GeneralPurpose::new(&base64::alphabet::STANDARD, config).decode(digits).unwrap_or_default()
}

/// TS `new Bun.Glob(pattern).scan({ cwd })`: regular files only (no links), nothing hidden, `*` stops at `/`.
/// The check comes after the push, so `maxResults` 0 still answers one path, as TS does.
fn find_files(cwd: &Path, pattern: &str, max: f64) -> Result<Vec<String>, String> {
    let glob = globset::GlobBuilder::new(pattern)
        .literal_separator(true)
        .backslash_escape(true)
        .build()
        .map_err(|e| e.to_string())?
        .compile_matcher();
    let mut results = Vec::new();
    // Without `**` a match lies exactly as deep as the pattern has parts: nothing below that is read.
    let depth = (!pattern.contains("**") && !pattern.contains('{')).then(|| pattern.split('/').count());
    let walk = ignore::WalkBuilder::new(cwd)
        .standard_filters(false)
        .hidden(true)
        .follow_links(false)
        .max_depth(depth)
        .build();
    for entry in walk.flatten() {
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(cwd) else { continue };
        let rel = rel.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
        if glob.is_match(&rel) {
            results.push(rel);
            if results.len() as f64 >= max {
                break;
            }
        }
    }
    Ok(results)
}

/// TS `spawnTimeoutMs`: the default when none or nonsense is given, never above the maximum.
pub(super) fn spawn_timeout_ms(requested: &Value) -> f64 {
    match requested.as_f64() {
        Some(ms) if ms.is_finite() && ms > 0.0 => ms.min(MAX_SPAWN_TIMEOUT_MS),
        _ => DEFAULT_SPAWN_TIMEOUT_MS,
    }
}

/// TS `process:spawn`: an allowlisted binary in an allowed folder, the server's environment with the
/// extension's additions (never `PATH`, `HOME` or a loader variable), stdout and stderr read whole.
async fn spawn(server: &Server, cmd: &Value, args: &Value, cwd: &Value, options: &Value) -> Result<Value, String> {
    let cmd = cmd.as_str().ok_or("process:spawn: the command must be a string")?;
    let base = cmd.rsplit('/').next().filter(|b| !b.is_empty()).unwrap_or(cmd);
    if !ALLOWED_SPAWN_COMMANDS.contains(&base) {
        server.ext_bridge.refusal("spawn", &format!("spawn denied cmd={base}"));
        return Err(format!(
            "process:spawn: command \"{cmd}\" not allowed. Allowed: {}",
            ALLOWED_SPAWN_COMMANDS.join(", ")
        ));
    }
    let safe_cwd = safe_path(server, cwd).await?;
    let mut command = tokio::process::Command::new(cmd);
    command
        .args(args.as_array().into_iter().flatten().map(|a| match a {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        }))
        .current_dir(&safe_cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        // A host rebuilt mid-call drops this job: nobody would read the output.
        .kill_on_drop(true);
    // An extension's process is the user's: a chat's marks the server inherited are not handed on (`SHELL_MARKS`).
    for mark in crate::chat_cli_token::SHELL_MARKS {
        command.env_remove(mark);
    }
    for (key, value) in options["env"].as_object().into_iter().flatten() {
        if BLOCKED_ENV_KEYS.contains(&key.as_str()) {
            continue;
        }
        match value {
            Value::String(s) => command.env(key, s),
            Value::Null => continue,
            other => command.env(key, other.to_string()),
        };
    }
    let timeout = spawn_timeout_ms(&options["timeout"]);
    let mut child = command.spawn().map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound && cmd.contains('/') {
            // Bun spawns a path as given, and posix_spawn names it.
            format!("process:spawn failed: ENOENT: no such file or directory, posix_spawn '{cmd}'")
        } else if e.kind() == io::ErrorKind::NotFound {
            format!("process:spawn failed: Executable not found in $PATH: \"{cmd}\"")
        } else {
            format!("process:spawn failed: {e}")
        }
    })?;
    let pid = child.id();
    let mut out = child.stdout.take().ok_or("process:spawn failed: no stdout")?;
    let mut err = child.stderr.take().ok_or("process:spawn failed: no stderr")?;
    let run = async {
        use tokio::io::AsyncReadExt;
        let (mut o, mut e) = (Vec::new(), Vec::new());
        let _ = tokio::join!(out.read_to_end(&mut o), err.read_to_end(&mut e));
        let status = child.wait().await;
        (o, e, status)
    };
    // The binary's name only, never its arguments. A kill here otherwise reads as an ordinary non-zero exit.
    let timer = async {
        tokio::time::sleep(Duration::from_millis(timeout as u64)).await;
        plog!(Warn, "ext", "[WARN] [ext] ", "spawn timed out after {timeout}ms cmd={base}");
        terminate(pid);
        std::future::pending::<()>().await
    };
    let (stdout, stderr, status) = tokio::select! {
        done = run => done,
        _ = timer => unreachable!(),
    };
    let status = status.map_err(|e| format!("process:spawn failed: {e}"))?;
    Ok(json!({
        "stdout": String::from_utf8_lossy(&stdout),
        "stderr": String::from_utf8_lossy(&stderr),
        "exitCode": exit_code(&status),
    }))
}

/// Bun's `proc.kill()`: SIGTERM.
fn terminate(pid: Option<u32>) {
    #[cfg(unix)]
    if let Some(pid) = pid.and_then(|p| rustix::process::Pid::from_raw(p as i32)) {
        let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
    }
    #[cfg(not(unix))]
    if let Some(pid) = pid {
        let mut taskkill = std::process::Command::new("taskkill");
        taskkill.args(["/PID", &pid.to_string(), "/F"]);
        let _ = crate::hidden_spawn::hide(&mut taskkill).output();
    }
}

/// Bun's `exited`: the exit code, or 128 + the signal that ended the process.
fn exit_code(status: &std::process::ExitStatus) -> i32 {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        status.code().or_else(|| status.signal().map(|s| 128 + s)).unwrap_or(-1)
    }
    #[cfg(not(unix))]
    {
        status.code().unwrap_or(-1)
    }
}

/// TS `usage:get` (`buildUsageSummary` over `getAllAccountUsages` + `getAllCodexUsages`): every account's
/// windows under a neutral alias, never its label, email or tokens.
/// Enrolled accounts only: the CLI-owned default has no enrollment.
async fn usage(server: &Server) -> Value {
    let (claude, codex) = crate::api::db(server.clone(), |db| {
        let claude = crate::accounts::store::all(db, "claude")?
            .into_iter()
            .map(|a| {
                let id = a["id"].as_str().unwrap_or("").to_owned();
                let usage = crate::accounts::claude_usage::latest(db, &id)?;
                Ok(json!({"provider":"claude","accountId":id,"status":a["status"],"usage":usage}))
            })
            .collect::<Result<Vec<_>, crate::api::Failure>>()?;
        Ok((claude, crate::accounts::store::all(db, "codex")?))
    })
    .await
    .unwrap_or_default();
    let usages = futures_util::future::join_all(codex.iter().map(|a| crate::accounts::codex_accounts::usage_of(server, a))).await;
    let mut accounts = claude;
    for (a, usage) in codex.iter().zip(usages) {
        let usage = if usage.is_object() { usage } else { json!({}) };
        accounts.push(json!({"provider":"codex","accountId":a["id"],"status":a["status"],"usage":usage}));
    }
    usage_summary(jiff::Timestamp::now().as_millisecond(), &accounts)
}

/// JavaScript's `Date.parse` for what PPM stores (RFC 3339), `None` for `""` or anything else.
fn parse_ms(raw: &Value) -> Option<i64> {
    let text = raw.as_str().filter(|t| !t.is_empty())?;
    text.parse::<jiff::Timestamp>().ok().map(|t| t.as_millisecond())
}
/// `Date.prototype.toISOString`.
fn iso(ms: i64) -> String {
    jiff::Timestamp::from_millisecond(ms)
        .map(|t| t.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
        .unwrap_or_default()
}
/// A number as JavaScript writes it: `50`, not `50.0`; `NaN` as `null`.
fn js_number(n: f64) -> Value {
    if !n.is_finite() {
        Value::Null
    } else if n.fract() == 0.0 && n.abs() < 9e15 {
        json!(n as i64)
    } else {
        json!(n)
    }
}
fn window(bucket: &Value, now: i64) -> Option<Value> {
    if !bucket.is_object() {
        return None;
    }
    let utilization = bucket["utilization"].as_f64().unwrap_or(f64::NAN);
    let reset = parse_ms(&bucket["resetsAt"]).filter(|r| *r > now);
    Some(json!({
        "usedPct": js_number((utilization * 1000.0 + 0.5).floor() / 10.0),
        "resetsAt": reset.map(iso),
        "resetsInMs": reset.map(|r| r - now),
    }))
}
pub(super) fn usage_summary(now: i64, accounts: &[Value]) -> Value {
    let (mut claude, mut codex) = (0, 0);
    let rows: Vec<Value> = accounts
        .iter()
        .map(|a| {
            let u = &a["usage"];
            let alias = if a["provider"] == "codex" { // provider-lint: allow(account usage exists for Claude and Codex only)
                codex += 1;
                format!("Codex {codex}")
            } else {
                claude += 1;
                format!("Claude {claude}")
            };
            let mut row = json!({"provider":a["provider"],"accountId":a["accountId"],"alias":alias,"status":a["status"]});
            if let Some(w) = window(&u["session"], now) {
                row["fiveHour"] = w;
            }
            if let Some(w) = window(&u["weekly"], now) {
                row["weekly"] = w;
            }
            let mut by_model = Vec::new();
            for (key, label) in [("weeklyOpus", "Opus"), ("weeklySonnet", "Sonnet")] {
                if let Some(mut w) = window(&u[key], now) {
                    w["label"] = json!(label);
                    by_model.push(w);
                }
            }
            for scoped in u["weeklyScoped"].as_array().into_iter().flatten() {
                if let Some(mut w) = window(scoped, now) {
                    w["label"] = scoped["label"].clone();
                    by_model.push(w);
                }
            }
            if !by_model.is_empty() {
                row["weeklyByModel"] = json!(by_model);
            }
            let fetched = parse_ms(&u["lastFetchedAt"]);
            row["fetchedAt"] = json!(fetched.map(iso));
            row["ageMs"] = json!(fetched.map(|f| now - f));
            row
        })
        .collect();
    json!({"now": iso(now), "accounts": rows})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn within_matches_node_relative() {
        let root = Path::new("/p/proj");
        assert!(within(root, Path::new("/p/proj")));
        assert!(within(root, Path::new("/p/proj/a/b")));
        assert!(!within(root, Path::new("/p/projx")));
        assert!(!within(root, Path::new("/p")));
        assert!(!within(root, Path::new("/etc/passwd")));
        // TS's `rel.startsWith("..")` also refuses a first name that begins with two dots.
        assert!(!within(root, Path::new("/p/proj/..hidden")));
        assert!(within(root, Path::new("/p/proj/a/..b")));
    }

    #[test]
    fn resolve_folds_dots_like_path_resolve() {
        let cwd = Path::new("/srv/app");
        assert_eq!(resolve_lexical(cwd, "/p/proj/../other"), PathBuf::from("/p/other"));
        assert_eq!(resolve_lexical(cwd, "x/./y"), PathBuf::from("/srv/app/x/y"));
        assert_eq!(resolve_lexical(cwd, "/../.."), PathBuf::from("/"));
    }

    #[test]
    fn spawn_timeout_defaults_and_caps() {
        assert_eq!(spawn_timeout_ms(&Value::Null), 30_000.0);
        assert_eq!(spawn_timeout_ms(&json!(-5)), 30_000.0);
        assert_eq!(spawn_timeout_ms(&json!(5_000)), 5_000.0);
        assert_eq!(spawn_timeout_ms(&json!(10_000_000)), MAX_SPAWN_TIMEOUT_MS);
    }

    #[test]
    fn dialog_options_bridge_placeholder() {
        assert_eq!(dialog_options(&json!({"placeHolder":"pick"})), json!({"placeholder":"pick"}));
        assert_eq!(dialog_options(&json!({"placeHolder":"a","placeholder":"b"})), json!({"placeholder":"b"}));
        assert_eq!(dialog_options(&Value::Null), json!({}));
    }

    #[test]
    fn tab_placement_matches_parse_tab_placement() {
        assert_eq!(tab_placement(&json!({"preferWindow":"yes"})), None);
        assert_eq!(tab_placement(&json!({"preferWindow":true})), Some(json!({"preferWindow":true})));
        assert_eq!(
            tab_placement(&json!({"preferWindow":true,"besidePanelId":"ext-wv-1"})),
            Some(json!({"preferWindow":true,"besidePanelId":"ext-wv-1"}))
        );
        assert_eq!(tab_placement(&json!({"preferWindow":true,"besidePanelId":"a b"})), Some(json!({"preferWindow":true})));
    }

    #[test]
    fn time_zone_and_device_checks() {
        let bridge = Bridge::default();
        assert!(bridge.record_time_zone(&json!("Asia/Ho_Chi_Minh"), &json!("abc")).is_none());
        assert!(bridge.record_time_zone(&json!("Not/AZone"), &json!("device-1234")).is_none());
        assert_eq!(
            bridge.record_time_zone(&json!("Asia/Ho_Chi_Minh"), &json!("device-1234")),
            Some(json!({"timeZone":"Asia/Ho_Chi_Minh","deviceId":"device-1234"}))
        );
        assert_eq!(bridge.time_zone().unwrap()["timeZone"], "Asia/Ho_Chi_Minh");
    }

    #[test]
    fn find_files_skips_hidden_and_links_like_bun_glob() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for f in ["x.ts", ".dot.ts", "a/y.ts", "a/b/z.ts", ".hid/h.ts", "a/.h2", "a/w.js"] {
            let p = root.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, "").unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("x.ts"), root.join("link.ts")).unwrap();
        let mut all = find_files(root, "**/*", 100.0).unwrap();
        all.sort();
        assert_eq!(all, ["a/b/z.ts", "a/w.js", "a/y.ts", "x.ts"]);
        assert_eq!(find_files(root, "*.ts", 100.0).unwrap(), ["x.ts"]);
        assert!(find_files(root, ".hid/*", 100.0).unwrap().is_empty());
        assert_eq!(find_files(root, "**/*.ts", 1.0).unwrap().len(), 1);
        assert_eq!(find_files(root, "**/*.ts", 0.0).unwrap().len(), 1);
    }

    #[test]
    fn base64_decodes_like_buffer_from() {
        assert_eq!(node_base64("aGk="), b"hi");
        assert_eq!(node_base64("aGk"), b"hi");
        assert_eq!(node_base64("a G\nk="), b"hi");
        assert_eq!(node_base64("_-8"), [0xff, 0xef]);
        assert_eq!(node_base64("aGl="), b"hi");
        assert_eq!(node_base64("aGk=aGk="), b"hi");
        assert_eq!(node_base64("a"), b"");
        assert_eq!(node_base64(""), b"");
    }

    #[test]
    fn fs_verbs_speak_node() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f.txt");
        assert_eq!(fs_verb("workspace:fs:writeFile", &file, &json!("aGk=")).unwrap(), json!({"ok":true}));
        assert_eq!(std::fs::read(&file).unwrap(), b"hi");
        assert_eq!(fs_verb("workspace:fs:readFile", &file, &Value::Null).unwrap(), json!("aGk="));
        let stat = fs_verb("workspace:fs:stat", &file, &Value::Null).unwrap();
        assert_eq!((stat["type"].clone(), stat["size"].clone()), (json!(1), json!(2)));
        assert!(stat["mtime"].as_f64().unwrap() > 1e12);
        assert_eq!(fs_verb("workspace:fs:stat", dir.path(), &Value::Null).unwrap()["type"], 2);
        assert_eq!(fs_verb("workspace:fs:readDirectory", dir.path(), &Value::Null).unwrap(), json!([["f.txt", 1]]));
        let missing = dir.path().join("nope");
        assert_eq!(
            fs_verb("workspace:fs:readFile", &missing, &Value::Null).unwrap_err(),
            format!("ENOENT: no such file or directory, open '{}'", missing.display())
        );
        assert_eq!(
            fs_verb("workspace:fs:readFile", dir.path(), &Value::Null).unwrap_err(),
            "EISDIR: illegal operation on a directory, read"
        );
        assert_eq!(
            fs_verb("workspace:fs:readDirectory", &file, &Value::Null).unwrap_err(),
            format!("ENOTDIR: not a directory, scandir '{}'", file.display())
        );
    }

    #[test]
    fn usage_summary_matches_build_usage_summary() {
        let now = 1_765_000_000_000;
        let later = iso(now + 3_600_000);
        let accounts = [
            json!({"provider":"claude","accountId":"c1","status":"active","usage":{
                "session":{"utilization":0.4537,"resetsAt":later},
                "weekly":{"utilization":0.5,"resetsAt":"2000-01-01T00:00:00Z"},
                "weeklyOpus":{"utilization":0.1,"resetsAt":""},
                "lastFetchedAt":iso(now - 1000)}}),
            json!({"provider":"codex","accountId":"x1","status":"active","usage":{}}),
            json!({"provider":"claude","accountId":"c2","status":"disabled","usage":{}}),
        ];
        let out = usage_summary(now, &accounts);
        assert_eq!(out["now"], iso(now));
        let rows = out["accounts"].as_array().unwrap();
        assert_eq!(rows[0]["alias"], "Claude 1");
        assert_eq!(rows[1]["alias"], "Codex 1");
        assert_eq!(rows[2]["alias"], "Claude 2");
        assert_eq!(rows[0]["fiveHour"], json!({"usedPct":45.4,"resetsAt":later,"resetsInMs":3_600_000}));
        assert_eq!(rows[0]["weekly"], json!({"usedPct":50,"resetsAt":null,"resetsInMs":null}));
        assert_eq!(rows[0]["weeklyByModel"], json!([{"usedPct":10,"resetsAt":null,"resetsInMs":null,"label":"Opus"}]));
        assert_eq!((rows[0]["ageMs"].clone(), rows[1]["fetchedAt"].clone()), (json!(1000), Value::Null));
        assert!(rows[1].get("fiveHour").is_none());
    }

    #[tokio::test]
    async fn a_dialog_answer_reaches_its_waiter_and_dismisses() {
        let bridge = Bridge::default();
        let (emit, mut seen) = broadcast::channel(8);
        let asker = {
            let bridge = bridge.clone();
            tokio::spawn(async move { bridge.dialog(&emit, json!({"type":"quickpick:show","requestId":"r1"}), "r1".into(), json!({"type":"quickpick:dismiss","requestId":"r1"})).await })
        };
        assert_eq!(seen.recv().await.unwrap()["type"], "quickpick:show");
        bridge.resolve("r1", Some(json!(["b"])));
        assert_eq!(asker.await.unwrap(), Some(json!(["b"])));
        assert_eq!(seen.recv().await.unwrap()["type"], "quickpick:dismiss");
        assert!(bridge.0.pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_dropped_dialog_still_dismisses() {
        let bridge = Bridge::default();
        let (emit, mut seen) = broadcast::channel(8);
        let asker = {
            let bridge = bridge.clone();
            tokio::spawn(async move { bridge.dialog(&emit, json!({"type":"inputbox:show"}), "r2".into(), json!({"type":"inputbox:dismiss","requestId":"r2"})).await })
        };
        assert_eq!(seen.recv().await.unwrap()["type"], "inputbox:show");
        asker.abort();
        let _ = asker.await;
        assert_eq!(seen.recv().await.unwrap()["type"], "inputbox:dismiss");
        assert!(bridge.0.pending.lock().unwrap().is_empty());
    }

    #[test]
    fn extension_roots_exclude_release_and_data_dir_when_cwd_is_work_dir() {
        let home = Path::new("/home/u/.ppm-rs");
        let release_current = Path::new("/home/u/.local/share/ppm-rs-release/current");
        let release_sha = Path::new("/home/u/.local/share/ppm-rs-release/30c20b9b");
        let projects = vec!["/home/u/Projects/demo".to_owned()];

        for work_dir in [Path::new("/home/u/.local/state/ppm-rs/work"), Path::new("/home/u/.ppm-rs/work")] {
            let roots = allowed_roots(work_dir, home, &projects);
            assert!(roots.contains(&work_dir.to_path_buf()), "cwd stays an allowed root (TS parity)");
            assert!(roots.contains(&home.join("extensions")));
            assert!(roots.contains(&PathBuf::from("/home/u/Projects/demo")));
            assert!(!roots.iter().any(|r| within(r, release_current) || within(r, release_sha)));
            assert!(!roots.iter().any(|r| within(r, home)));

            for blocked in [
                "/home/u/.local/share/ppm-rs-release/current/dist/web/index.html",
                "/home/u/.local/share/ppm-rs-release/30c20b9b/web/index.html",
                "/home/u/.local/share/ppm-rs-release/30c20b9b/ppm",
                "/home/u/.ppm-rs/ppm-rs.db",
                "../ppm-rs.db",
            ] {
                assert!(
                    check_safe_path(work_dir, home, &projects, blocked)
                        .unwrap_err()
                        .starts_with("Path outside allowed scope:"),
                    "{blocked} must be refused when cwd={}",
                    work_dir.display()
                );
            }

            assert_eq!(
                check_safe_path(work_dir, home, &projects, "scratch.txt").unwrap(),
                work_dir.join("scratch.txt")
            );
            assert_eq!(
                check_safe_path(work_dir, home, &projects, "/home/u/.ppm-rs/extensions/ext/index.js").unwrap(),
                PathBuf::from("/home/u/.ppm-rs/extensions/ext/index.js")
            );
            assert_eq!(
                check_safe_path(work_dir, home, &projects, "/home/u/Projects/demo/README.md").unwrap(),
                PathBuf::from("/home/u/Projects/demo/README.md")
            );
        }
    }
}
