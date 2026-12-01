//! Operations store, single-use WS nonces, emulator launch/stop, AVD manager (create/wipe/delete),
//! and APK upload/install/discovery (`android-operations.ts`, `android-nonce.ts`,
//! `emulator-launcher.ts`, `avd-manager.ts`, `android-apk.ts`).
use super::{
    h2_grpc::{get_emulator_status, request_shutdown, EmulatorChannel},
    registry::{
        claim_ownership, find_running_emulator_by_avd, find_running_emulators, list_devices,
        release_ownership, RunningEmulator,
    },
    sdk::{avd_home_env, avd_id_for, list_avds, pid_is_alive, AvdSummary, SystemImage},
};
use axum::body::Body;
use futures_util::StreamExt;
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
    sync::Notify,
};

const RETAIN_FINISHED_MS: i64 = 5 * 60_000;
const MAX_OPERATIONS: usize = 200;
const NONCE_TTL: Duration = Duration::from_secs(30);
const MAX_NONCES: usize = 32;
const LOG_RING_LINES: usize = 200;
const DEFAULT_BOOT_DEADLINE: Duration = Duration::from_secs(5 * 60);
const BOOT_POLL_INTERVAL: Duration = Duration::from_secs(1);

pub const MAX_APK_BYTES: u64 = 2 * 1024 * 1024 * 1024;
pub const MAX_STAGING_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const STAGING_MAX_AGE: Duration = Duration::from_secs(60 * 60);
const INSTALL_DEADLINE: Duration = Duration::from_secs(10 * 60);
const MAX_WALK_DEPTH: usize = 8;
const MAX_APKS_LISTED: usize = 200;

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

// -----------------------------------------------------------------------------
// Operations store
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Operation {
    pub id: String,
    pub kind: String,
    pub state: &'static str, // pending | running | succeeded | failed | cancelled
    pub detail: String,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub result: Option<Value>,
    pub error: Option<String>,
}

type Canceller = Box<dyn FnOnce() + Send>;

#[derive(Default)]
pub struct OperationStore {
    inner: Mutex<OpsInner>,
}

#[derive(Default)]
struct OpsInner {
    ops: HashMap<String, Operation>,
    cancellers: HashMap<String, Canceller>,
}

impl OpsInner {
    fn sweep(&mut self) {
        let now = now_ms();
        self.ops
            .retain(|_, op| op.ended_at.is_none_or(|e| now - e <= RETAIN_FINISHED_MS));
        while self.ops.len() > MAX_OPERATIONS {
            let oldest = self
                .ops
                .values()
                .min_by_key(|o| o.started_at)
                .map(|o| o.id.clone());
            if let Some(id) = oldest {
                self.ops.remove(&id);
                self.cancellers.remove(&id);
            } else {
                break;
            }
        }
    }
}

impl OperationStore {
    pub fn create(&self, kind: &str, detail: &str) -> Operation {
        let mut g = self.inner.lock().unwrap();
        g.sweep();
        let op = Operation {
            id: uuid::Uuid::new_v4().to_string(),
            kind: kind.to_string(),
            state: "pending",
            detail: detail.to_string(),
            started_at: now_ms(),
            ended_at: None,
            result: None,
            error: None,
        };
        g.ops.insert(op.id.clone(), op.clone());
        op
    }

    pub fn get(&self, id: &str) -> Option<Operation> {
        let mut g = self.inner.lock().unwrap();
        g.sweep();
        g.ops.get(id).cloned()
    }

    pub fn update(&self, id: &str, state: Option<&'static str>, detail: Option<String>) {
        let mut g = self.inner.lock().unwrap();
        if let Some(op) = g.ops.get_mut(id) {
            if let Some(st) = state {
                op.state = st;
            }
            if let Some(d) = detail {
                op.detail = d;
            }
        }
    }

    pub fn finish(&self, id: &str, result: Value) {
        let mut g = self.inner.lock().unwrap();
        g.cancellers.remove(id);
        if let Some(op) = g.ops.get_mut(id) {
            if op.state == "cancelled" {
                return;
            }
            op.state = "succeeded";
            op.result = Some(result);
            op.ended_at = Some(now_ms());
        }
    }

    pub fn fail(&self, id: &str, error: String) {
        let mut g = self.inner.lock().unwrap();
        g.cancellers.remove(id);
        if let Some(op) = g.ops.get_mut(id) {
            if op.state == "cancelled" {
                return;
            }
            op.state = "failed";
            op.error = Some(error);
            op.ended_at = Some(now_ms());
        }
    }

    pub fn register_canceller<F: FnOnce() + Send + 'static>(&self, id: &str, f: F) {
        let mut g = self.inner.lock().unwrap();
        if g.ops.contains_key(id) {
            g.cancellers.insert(id.to_string(), Box::new(f));
        }
    }

    pub fn cancel(&self, id: &str) -> bool {
        let canceller = {
            let mut g = self.inner.lock().unwrap();
            let can = g.ops.get(id).is_some_and(|op| op.ended_at.is_none());
            if !can {
                return false;
            }
            let Some(cb) = g.cancellers.remove(id) else {
                return false;
            };
            if let Some(op) = g.ops.get_mut(id) {
                op.state = "cancelled";
                op.detail = "cancelled".into();
                op.ended_at = Some(now_ms());
            }
            cb
        };
        canceller();
        true
    }
}

// -----------------------------------------------------------------------------
// Single-use WS nonce store
// -----------------------------------------------------------------------------

struct NonceEntry {
    device_id: String,
    expires_at: Instant,
}

#[derive(Default)]
pub struct AndroidNonceStore {
    map: Mutex<HashMap<String, NonceEntry>>,
}

impl AndroidNonceStore {
    fn sweep(map: &mut HashMap<String, NonceEntry>) {
        let now = Instant::now();
        map.retain(|_, v| v.expires_at > now);
        while map.len() > MAX_NONCES {
            let oldest = map
                .iter()
                .min_by_key(|(_, v)| v.expires_at)
                .map(|(k, _)| k.clone());
            if let Some(k) = oldest {
                map.remove(&k);
            } else {
                break;
            }
        }
    }

    pub fn mint(&self, device_id: &str) -> String {
        let mut g = self.map.lock().unwrap();
        Self::sweep(&mut g);
        let value = uuid::Uuid::new_v4().simple().to_string();
        g.insert(
            value.clone(),
            NonceEntry {
                device_id: device_id.to_string(),
                expires_at: Instant::now() + NONCE_TTL,
            },
        );
        value
    }

    pub fn consume(&self, value: &str) -> Option<String> {
        let mut g = self.map.lock().unwrap();
        Self::sweep(&mut g);
        let entry = g.remove(value)?;
        (entry.expires_at > Instant::now()).then_some(entry.device_id)
    }

    pub fn revoke_all(&self) {
        self.map.lock().unwrap().clear();
    }
}

// -----------------------------------------------------------------------------
// Emulator launcher & logs
// -----------------------------------------------------------------------------

#[derive(Default)]
pub struct LauncherState {
    starting: Mutex<HashMap<String, Operation>>,
    logs: Mutex<HashMap<String, VecDeque<String>>>,
}

impl LauncherState {
    pub fn emulator_log(&self, avd_name: &str) -> Vec<String> {
        self.logs
            .lock()
            .unwrap()
            .get(avd_name)
            .map(|d| d.iter().cloned().collect())
            .unwrap_or_default()
    }

    fn append_log(&self, avd_name: &str, line: String) {
        if line.trim().is_empty() {
            return;
        }
        let mut g = self.logs.lock().unwrap();
        let ring = g.entry(avd_name.to_string()).or_default();
        ring.push_back(line);
        while ring.len() > LOG_RING_LINES {
            ring.pop_front();
        }
    }

    fn clear_log(&self, avd_name: &str) {
        self.logs.lock().unwrap().remove(avd_name);
    }
}

pub struct StartEmulatorOptions {
    pub home: PathBuf,
    pub avd_name: String,
    pub avd_home: PathBuf,
    pub emulator_path: PathBuf,
    pub window_mode: String,
    pub gpu_mode: Option<String>,
    pub boot_mode: String,
    pub max_concurrent: usize,
}

pub fn build_emulator_args(opts: &StartEmulatorOptions) -> Vec<String> {
    let mut args = vec!["-avd".into(), opts.avd_name.clone()];
    match opts.window_mode.as_str() {
        "qt-hide-window" => args.push("-qt-hide-window".into()),
        "window" => {}
        _ => args.push("-no-window".into()),
    }
    args.push("-no-boot-anim".into());
    if opts.boot_mode == "cold" {
        args.push("-no-snapshot-load".into());
    }
    if let Some(ref gpu) = opts.gpu_mode {
        if !gpu.is_empty() {
            args.push("-gpu".into());
            args.push(gpu.clone());
        }
    }
    // Deliberately no `-grpc <port>`: pinning a port disables JWT/token auth.
    args
}

pub fn start_emulator(
    launcher: Arc<LauncherState>,
    ops: Arc<OperationStore>,
    opts: StartEmulatorOptions,
) -> Result<Operation, String> {
    {
        let g = launcher.starting.lock().unwrap();
        if let Some(op) = g.get(&opts.avd_name) {
            return Ok(ops.get(&op.id).unwrap_or_else(|| op.clone()));
        }
    }
    if let Some(already) = find_running_emulator_by_avd(&opts.avd_name) {
        let op = ops.create("android.start", "already running");
        ops.finish(
            &op.id,
            json!({
                "avdName": opts.avd_name,
                "pid": already.pid,
                "grpcPort": already.grpc_port,
                "adbSerial": already.adb_serial,
                "generation": 0,
            }),
        );
        return Ok(ops.get(&op.id).unwrap_or(op));
    }

    let op = {
        let mut g = launcher.starting.lock().unwrap();
        if let Some(existing) = g.get(&opts.avd_name) {
            return Ok(ops.get(&existing.id).unwrap_or_else(|| existing.clone()));
        }
        let mut busy: HashSet<String> = find_running_emulators()
            .into_iter()
            .map(|e| e.avd_name)
            .collect();
        for k in g.keys() {
            busy.insert(k.clone());
        }
        if busy.len() >= opts.max_concurrent {
            return Err(format!(
                "already running or starting {} emulator(s); the limit for this host is {}",
                busy.len(),
                opts.max_concurrent
            ));
        }
        let op = ops.create("android.start", "spawning emulator");
        g.insert(opts.avd_name.clone(), op.clone());
        op
    };

    let op_id = op.id.clone();
    let avd_name = opts.avd_name.clone();
    tokio::spawn(async move {
        let res = run_emulator_start(launcher.clone(), ops.clone(), &op_id, &opts).await;
        launcher.starting.lock().unwrap().remove(&avd_name);
        if let Err(err_msg) = res {
            ops.fail(&op_id, err_msg);
        }
    });
    Ok(op)
}

async fn run_emulator_start(
    launcher: Arc<LauncherState>,
    ops: Arc<OperationStore>,
    op_id: &str,
    opts: &StartEmulatorOptions,
) -> Result<(), String> {
    let deadline = Instant::now() + DEFAULT_BOOT_DEADLINE;
    ops.update(op_id, Some("running"), Some("spawning emulator".into()));
    launcher.clear_log(&opts.avd_name);

    if !opts.emulator_path.exists() {
        return Err(format!(
            "emulator binary not found at {}",
            opts.emulator_path.display()
        ));
    }

    let args = build_emulator_args(opts);
    let env_vars = avd_home_env(&opts.avd_home);
    let mut cmd = Command::new(&opts.emulator_path);
    cmd.args(&args)
        .env_clear()
        .envs(env_vars)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(false);

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn emulator: {e}"))?;

    if let Some(stdout) = child.stdout.take() {
        let l = launcher.clone();
        let name = opts.avd_name.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                l.append_log(&name, line);
            }
        });
    }
    if let Some(stderr) = child.stderr.take() {
        let l = launcher.clone();
        let name = opts.avd_name.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                l.append_log(&name, line);
            }
        });
    }

    let child_exited = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let ce = child_exited.clone();
    tokio::spawn(async move {
        let _ = child.wait().await;
        ce.store(true, std::sync::atomic::Ordering::SeqCst);
    });

    let with_tail = |base: String| {
        let tail = launcher.emulator_log(&opts.avd_name);
        let tail: Vec<String> = tail.into_iter().rev().take(6).collect::<Vec<_>>().into_iter().rev().collect();
        if tail.is_empty() {
            base
        } else {
            format!("{base}\n{}", tail.join("\n"))
        }
    };

    ops.update(
        op_id,
        None,
        Some("waiting for the emulator to advertise itself".into()),
    );
    let emu: RunningEmulator = loop {
        if let Some(found) = find_running_emulator_by_avd(&opts.avd_name) {
            break found;
        }
        if child_exited.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(with_tail(format!(
                "emulator for {} exited before advertising gRPC",
                opts.avd_name
            )));
        }
        if Instant::now() >= deadline {
            return Err(with_tail(format!(
                "emulator for {} never advertised a gRPC endpoint",
                opts.avd_name
            )));
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    };

    ops.update(op_id, None, Some("booting".into()));
    let boot_started = Instant::now();
    loop {
        if Instant::now() >= deadline {
            return Err(with_tail(
                "guest did not report boot complete before the deadline".into(),
            ));
        }
        match EmulatorChannel::connect(emu.grpc_port, emu.grpc_token.clone()).await {
            Ok(ch) => {
                let st = get_emulator_status(&ch, Duration::from_secs(5)).await;
                ch.close();
                match st {
                    Ok(s) if s.booted => break,
                    Ok(_) => ops.update(
                        op_id,
                        None,
                        Some(format!("booting ({}s)", boot_started.elapsed().as_secs())),
                    ),
                    Err(_) => ops.update(
                        op_id,
                        None,
                        Some(format!(
                            "waiting for control channel ({}s)",
                            boot_started.elapsed().as_secs()
                        )),
                    ),
                }
            }
            Err(_) => ops.update(
                op_id,
                None,
                Some(format!(
                    "waiting for control channel ({}s)",
                    boot_started.elapsed().as_secs()
                )),
            ),
        }
        tokio::time::sleep(BOOT_POLL_INTERVAL).await;
    }

    let generation = claim_ownership(&opts.home, &opts.avd_name, emu.pid);
    ops.finish(
        op_id,
        json!({
            "avdName": opts.avd_name,
            "pid": emu.pid,
            "grpcPort": emu.grpc_port,
            "adbSerial": emu.adb_serial,
            "generation": generation,
        }),
    );
    Ok(())
}

pub async fn stop_emulator(
    home: &Path,
    avd_name: &str,
    avd_home: &Path,
) -> Result<&'static str, String> {
    let Some(emu) = find_running_emulator_by_avd(avd_name) else {
        release_ownership(home, avd_name);
        return Ok("not-running");
    };
    let entry = list_devices(home, avd_home)
        .into_iter()
        .find(|d| d.name == avd_name);
    if entry
        .as_ref()
        .and_then(|d| d.runtime.as_ref())
        .is_some_and(|r| !r.owned_by_ppm)
    {
        return Ok("not-owned");
    }

    let ch = EmulatorChannel::connect(emu.grpc_port, emu.grpc_token.clone()).await?;
    let shutdown_res = request_shutdown(&ch, Duration::from_secs(10)).await;
    ch.close();
    shutdown_res?;

    if let Some(pid) = i32::try_from(emu.pid)
        .ok()
        .filter(|&p| p > 0)
        .and_then(rustix::process::Pid::from_raw)
    {
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if !pid_is_alive(pid) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
    release_ownership(home, avd_name);
    Ok("stopped")
}

// -----------------------------------------------------------------------------
// AVD manager (profiles, create, wipe, delete)
// -----------------------------------------------------------------------------

pub fn validate_avd_name(name: &str) -> Option<&'static str> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 63 {
        return Some(
            "use 1–63 letters, digits, dots, dashes or underscores, starting with a letter or digit",
        );
    }
    if !bytes[0].is_ascii_alphanumeric() {
        return Some(
            "use 1–63 letters, digits, dots, dashes or underscores, starting with a letter or digit",
        );
    }
    if !bytes
        .iter()
        .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Some(
            "use 1–63 letters, digits, dots, dashes or underscores, starting with a letter or digit",
        );
    }
    None
}

#[derive(Debug, Clone, Serialize)]
pub struct DeviceProfile {
    pub id: String,
    pub name: String,
    pub oem: String,
    pub tag: Option<String>,
    pub kind: &'static str,
}

fn kind_of(id: &str, name: &str) -> &'static str {
    let hay = format!("{id} {name}").to_ascii_lowercase();
    let has_word = |w: &str| {
        hay.split(|c: char| !c.is_ascii_alphanumeric())
            .any(|tok| tok == w)
    };
    if has_word("tv") || hay.contains("television") {
        return "tv";
    }
    if hay.contains("wear") || hay.contains("watch") {
        return "wear";
    }
    if hay.contains("automotive") || has_word("car") {
        return "automotive";
    }
    if hay.contains("desktop") || hay.contains("freeform") || hay.contains("chromebook") {
        return "desktop";
    }
    if hay.contains("tablet")
        || has_word("pad")
        || hay.contains("nexus 7")
        || hay.contains("nexus 9")
        || hay.contains("nexus 10")
        || hay.contains("fold")
    {
        return "tablet";
    }
    if hay.contains("phone")
        || hay.contains("pixel")
        || hay.contains("galaxy")
        || hay.contains("nexus")
        || has_word("xl")
    {
        return "phone";
    }
    "other"
}

pub fn parse_device_profiles(output: &str) -> Vec<DeviceProfile> {
    let mut profiles = Vec::new();
    let mut cur: Option<(String, String, String, Option<String>)> = None;

    let flush = |cur: &mut Option<(String, String, String, Option<String>)>,
                 out: &mut Vec<DeviceProfile>| {
        if let Some((id, name, oem, tag)) = cur.take() {
            if !id.is_empty() {
                let kind = kind_of(&id, &name);
                out.push(DeviceProfile {
                    id,
                    name,
                    oem,
                    tag,
                    kind,
                });
            }
        }
    };

    for raw in output.lines() {
        let line = raw.trim_end();
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("id:") {
            if let Some((_, quoted)) = rest.split_once(" or \"") {
                if let Some(id) = quoted.strip_suffix('"') {
                    flush(&mut cur, &mut profiles);
                    cur = Some((id.to_string(), id.to_string(), String::new(), None));
                    continue;
                }
            }
        }
        if line.starts_with("---") {
            flush(&mut cur, &mut profiles);
            continue;
        }
        let Some((_, name, oem, tag)) = cur.as_mut() else {
            continue;
        };
        if let Some(v) = trimmed.strip_prefix("Name:") {
            *name = v.trim().to_string();
        } else if let Some(v) = trimmed.strip_prefix("OEM") {
            if let Some(val) = v.trim_start().strip_prefix(':') {
                *oem = val.trim().to_string();
            }
        } else if let Some(v) = trimmed.strip_prefix("Tag") {
            if let Some(val) = v.trim_start().strip_prefix(':') {
                *tag = Some(val.trim().to_string());
            }
        }
    }
    flush(&mut cur, &mut profiles);
    profiles
}

async fn run_sdk_tool(
    path: &Path,
    args: &[String],
    timeout: Duration,
    stdin_text: &str,
    env_vars: Option<Vec<(String, String)>>,
) -> Result<String, String> {
    let mut cmd = Command::new(path);
    cmd.args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(vars) = env_vars {
        cmd.env_clear().envs(vars);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("could not start {}: {e}", path.display()))?;
    if let Some(mut stdin) = child.stdin.take() {
        if !stdin_text.is_empty() {
            let _ = stdin.write_all(stdin_text.as_bytes()).await;
        }
        drop(stdin);
    }
    let out = tokio::time::timeout(timeout, child.wait_with_output())
        .await
        .map_err(|_| format!("{} timed out", path.display()))?
        .map_err(|e| format!("{} failed: {e}", path.display()))?;
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
    .trim()
    .to_string();
    if !out.status.success() {
        return Err(if combined.is_empty() {
            format!("{} exited with code {:?}", path.display(), out.status.code())
        } else {
            combined
        });
    }
    Ok(combined)
}

pub async fn list_device_profiles(
    cache: &Mutex<Option<Vec<DeviceProfile>>>,
    avdmanager_path: &Path,
) -> Vec<DeviceProfile> {
    if let Some(c) = cache.lock().unwrap().clone() {
        return c;
    }
    let Ok(out) = run_sdk_tool(
        avdmanager_path,
        &["list".into(), "device".into()],
        Duration::from_secs(60),
        "",
        None,
    )
    .await
    else {
        return Vec::new();
    };
    let parsed = parse_device_profiles(&out);
    if !parsed.is_empty() {
        *cache.lock().unwrap() = Some(parsed.clone());
    }
    parsed
}

fn clamp_i64(val: Option<f64>, min: i64, max: i64, default: i64) -> i64 {
    match val.filter(|n| n.is_finite()) {
        Some(n) => (n.round() as i64).clamp(min, max),
        None => default,
    }
}

pub fn write_config_keys(config_path: &Path, values: &[(&str, String)]) {
    let Ok(raw) = fs::read_to_string(config_path) else {
        return;
    };
    let mut remaining: HashMap<&str, String> = values.iter().cloned().collect();
    let mut out: Vec<String> = raw
        .lines()
        .map(|line| {
            if let Some((k, _)) = line.split_once('=') {
                let key = k.trim();
                if let Some(val) = remaining.remove(key) {
                    return format!("{key}={val}");
                }
            }
            line.to_string()
        })
        .collect();
    while out.last().is_some_and(|l| l.trim().is_empty()) {
        out.pop();
    }
    for (k, v) in values {
        if let Some(val) = remaining.remove(*k) {
            out.push(format!("{k}={val}"));
        }
        let _ = v;
    }
    let mut text = out.join("\n");
    text.push('\n');
    let _ = fs::write(config_path, text);
}

pub async fn create_avd(
    name: &str,
    system_image: &str,
    device_profile: &str,
    ram_mb: Option<f64>,
    storage_mb: Option<f64>,
    sd_card_mb: Option<f64>,
    avdmanager_path: &Path,
    avd_home: &Path,
    images: &[SystemImage],
) -> Result<Option<AvdSummary>, String> {
    if let Some(prob) = validate_avd_name(name) {
        return Err(prob.into());
    }
    let Some(img) = images.iter().find(|i| i.id == system_image) else {
        return Err("that system image is not installed on this host".into());
    };
    if device_profile.is_empty()
        || !device_profile
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err("that is not a device profile id".into());
    }
    if list_avds(avd_home).iter().any(|a| a.name == name) {
        return Err(format!("an AVD called {name} already exists"));
    }

    let mut args = vec![
        "create".into(),
        "avd".into(),
        "--name".into(),
        name.into(),
        "--package".into(),
        img.id.clone(),
        "--device".into(),
        device_profile.into(),
        "--abi".into(),
        img.abi.clone(),
    ];
    let sd = clamp_i64(sd_card_mb, 0, 32 * 1024, 512);
    if sd > 0 {
        args.push("--sdcard".into());
        args.push(format!("{sd}M"));
    }

    let _ = fs::create_dir_all(avd_home);
    run_sdk_tool(
        avdmanager_path,
        &args,
        Duration::from_secs(180),
        "no\n",
        Some(avd_home_env(avd_home)),
    )
    .await?;

    let dir = avd_home.join(format!("{name}.avd"));
    let cfg = dir.join("config.ini");
    if !cfg.exists() {
        return Err(format!(
            "avdmanager exited cleanly but wrote no config under {}",
            avd_home.display()
        ));
    }
    let ram = clamp_i64(ram_mb, 512, 16 * 1024, 2048);
    let storage = clamp_i64(storage_mb, 1024, 128 * 1024, 6144);
    write_config_keys(
        &cfg,
        &[
            ("hw.keyboard", "yes".into()),
            ("hw.ramSize", format!("{ram}M")),
            ("disk.dataPartition.size", format!("{storage}M")),
            ("hw.screen", "multi-touch".into()),
        ],
    );

    let want_id = avd_id_for(&dir);
    Ok(list_avds(avd_home).into_iter().find(|a| a.avd_id == want_id))
}

const WIPE_FILES: &[&str] = &[
    "userdata-qemu.img",
    "userdata-qemu.img.qcow2",
    "cache.img",
    "cache.img.qcow2",
    "sdcard.img",
    "sdcard.img.qcow2",
    "encryptionkey.img.qcow2",
    "version_num.cache",
    "bootcompleted.ini",
    "read-snapshot.txt",
    "hardware-qemu.ini",
    "emu-launch-params.txt",
    "multiinstance.lock",
];
const WIPE_DIRS: &[&str] = &["snapshots", "tmpAdbCmds"];

fn recursive_bytes(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0u64;
    for e in entries.flatten() {
        let p = e.path();
        if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            total = total.saturating_add(recursive_bytes(&p));
        } else if let Ok(m) = fs::metadata(&p) {
            total = total.saturating_add(m.len());
        }
    }
    total
}

pub fn wipe_avd_data(avd_dir: &Path) -> Result<(Vec<String>, u64, String), String> {
    if !avd_dir.join("config.ini").exists() {
        return Err("that is not an AVD directory".into());
    }
    let mut removed = Vec::new();
    let mut freed = 0u64;
    for name in WIPE_FILES {
        let p = avd_dir.join(name);
        if !p.exists() {
            continue;
        }
        let sz = fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
        if fs::remove_file(&p).is_ok() {
            freed = freed.saturating_add(sz);
            removed.push((*name).to_string());
        }
    }
    for name in WIPE_DIRS {
        let p = avd_dir.join(name);
        if !p.exists() {
            continue;
        }
        let sz = recursive_bytes(&p);
        if fs::remove_dir_all(&p).is_ok() {
            freed = freed.saturating_add(sz);
            removed.push(format!("{name}/"));
        }
    }
    let msg = if removed.is_empty() {
        "there was nothing to wipe".into()
    } else {
        format!("wiped {} item(s)", removed.len())
    };
    Ok((removed, freed, msg))
}

pub async fn delete_avd(avdmanager_path: &Path, name: &str, avd_home: &Path) -> Result<(), String> {
    run_sdk_tool(
        avdmanager_path,
        &["delete".into(), "avd".into(), "--name".into(), name.into()],
        Duration::from_secs(60),
        "",
        Some(avd_home_env(avd_home)),
    )
    .await
    .map(|_| ())
}

// -----------------------------------------------------------------------------
// APK staging, installation, and project APK discovery
// -----------------------------------------------------------------------------

pub fn apk_staging_dir(home: &Path) -> PathBuf {
    home.join("android").join("apk-staging")
}

pub fn sweep_apk_staging(home: &Path) {
    let dir = apk_staging_dir(home);
    let Ok(entries) = fs::read_dir(&dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if let Ok(m) = fs::metadata(&p) {
            if let Ok(modified) = m.modified() {
                if modified.elapsed().unwrap_or_default() >= STAGING_MAX_AGE {
                    let _ = fs::remove_file(&p);
                }
            }
        }
    }
}

fn staging_bytes(home: &Path) -> u64 {
    let dir = apk_staging_dir(home);
    let Ok(entries) = fs::read_dir(&dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter_map(|e| fs::metadata(e.path()).ok())
        .map(|m| m.len())
        .sum()
}

struct StagedFileGuard(Option<PathBuf>);

impl Drop for StagedFileGuard {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = fs::remove_file(p);
        }
    }
}

pub async fn stage_apk_upload(home: &Path, body: Body) -> Result<(PathBuf, u64), String> {
    stage_apk_upload_with_limit(home, body, MAX_APK_BYTES).await
}

pub async fn stage_apk_upload_with_limit(
    home: &Path,
    body: Body,
    limit: u64,
) -> Result<(PathBuf, u64), String> {
    sweep_apk_staging(home);
    let existing = staging_bytes(home);
    if existing >= MAX_STAGING_BYTES {
        return Err(
            "another upload is still using the staging space — wait for it to finish".into(),
        );
    }
    let dir = apk_staging_dir(home);
    fs::create_dir_all(&dir).map_err(|e| format!("failed to prepare APK staging dir: {e}"))?;
    let path = dir.join(format!("{}.apk", uuid::Uuid::new_v4()));
    let mut guard = StagedFileGuard(Some(path.clone()));

    let mut file = tokio::fs::File::create(&path)
        .await
        .map_err(|e| format!("failed to stage APK: {e}"))?;
    let mut written = 0u64;
    let mut head: Vec<u8> = Vec::with_capacity(4);
    let mut stream = body.into_data_stream();

    while let Some(chunk_res) = stream.next().await {
        let chunk = match chunk_res {
            Ok(c) => c,
            Err(e) => {
                drop(file);
                return Err(format!("upload aborted: {e}"));
            }
        };
        if chunk.is_empty() {
            continue;
        }
        if head.len() < 4 {
            let need = (4 - head.len()).min(chunk.len());
            head.extend_from_slice(&chunk[..need]);
            if head.len() >= 2 && !(head[0] == 0x50 && head[1] == 0x4b) {
                drop(file);
                return Err("that file is not an APK (no zip header)".into());
            }
        }
        written = written.saturating_add(chunk.len() as u64);
        if written > limit {
            drop(file);
            return Err(format!(
                "the upload is past the {} GB limit",
                limit / 1024 / 1024 / 1024
            ));
        }
        if existing.saturating_add(written) > MAX_STAGING_BYTES {
            drop(file);
            return Err("there is not enough staging space for this upload right now".into());
        }
        if let Err(e) = file.write_all(&chunk).await {
            drop(file);
            return Err(format!("failed writing APK: {e}"));
        }
    }
    if let Err(e) = file.flush().await {
        drop(file);
        return Err(format!("failed flushing APK: {e}"));
    }
    drop(file);
    if written == 0 {
        return Err("the upload was empty".into());
    }
    let staged = guard.0.take().unwrap_or(path);
    Ok((staged, written))
}

const ADB_FAILURES: &[(&str, &str)] = &[
    (
        "INSTALL_FAILED_NO_MATCHING_ABIS",
        "the APK has no native code for this emulator's ABI — use an x86_64 build, or an AVD whose ABI matches the APK",
    ),
    (
        "INSTALL_FAILED_OLDER_SDK",
        "the APK needs a newer Android than this AVD runs — start an AVD with a higher API level",
    ),
    (
        "INSTALL_FAILED_UPDATE_INCOMPATIBLE",
        "a package with this name is already installed and was signed with a different key — uninstall it first",
    ),
    (
        "INSTALL_FAILED_VERSION_DOWNGRADE",
        "the installed version is newer than this APK — turn on 'allow downgrade' to replace it",
    ),
    (
        "INSTALL_FAILED_INSUFFICIENT_STORAGE",
        "the emulator has no room left — wipe its data or give the AVD a larger disk",
    ),
    (
        "INSTALL_FAILED_INVALID_APK",
        "adb could not read this file as an APK — check it is not a partial download or an AAB",
    ),
    (
        "INSTALL_PARSE_FAILED_NO_CERTIFICATES",
        "the APK is not signed — sign it, or use a debug build",
    ),
    (
        "INSTALL_FAILED_TEST_ONLY",
        "this is a test-only build — rebuild it without `testOnly`, or install it with adb's own `-t`",
    ),
    (
        "device offline",
        "the emulator stopped responding to adb — wait for it to finish booting, or restart it",
    ),
];

pub fn explain_install_output(output: &str, exit_code: i32) -> (bool, String, Option<String>) {
    let text = output.trim();
    for (code, msg) in ADB_FAILURES {
        if text.contains(code) {
            return (false, (*msg).to_string(), Some((*code).to_string()));
        }
    }
    if let Some(pos) = text.find("Failure") {
        let rest = &text[pos..];
        if let (Some(open), Some(close)) = (rest.find('['), rest.find(']')) {
            if close > open + 1 {
                let code = rest[open + 1..close].trim().to_string();
                if code.starts_with(|c: char| c.is_ascii_uppercase()) {
                    return (
                        false,
                        format!("adb refused the install: {code}"),
                        Some(code),
                    );
                }
            }
        }
    }
    if text.lines().any(|l| l.trim() == "Success") || exit_code == 0 {
        return (true, "installed".into(), None);
    }
    (
        false,
        if text.is_empty() {
            format!("adb exited with code {exit_code}")
        } else {
            text.to_string()
        },
        None,
    )
}

pub async fn run_adb_install(
    adb_path: PathBuf,
    serial: String,
    apk_path: PathBuf,
    reinstall: bool,
    allow_downgrade: bool,
    cancel_notify: Arc<Notify>,
    ops: Arc<OperationStore>,
    op_id: String,
) -> Result<(String, Option<String>), String> {
    if !apk_path.exists() {
        return Err("that file no longer exists".into());
    }
    let size = fs::metadata(&apk_path).map(|m| m.len()).unwrap_or(0);
    if size == 0 {
        return Err("that file is empty".into());
    }
    if size > MAX_APK_BYTES {
        return Err(format!(
            "that file is {} MB, past the {} GB limit",
            size / 1024 / 1024,
            MAX_APK_BYTES / 1024 / 1024 / 1024
        ));
    }

    let mut args = vec!["-s".into(), serial, "install".into()];
    if reinstall {
        args.push("-r".into());
    }
    if allow_downgrade {
        args.push("-d".into());
    }
    args.push(apk_path.to_string_lossy().into_owned());

    let mut child = Command::new(&adb_path)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not run adb: {e}"))?;

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let collected = Arc::new(Mutex::new(String::new()));

    let c1 = collected.clone();
    let o1 = ops.clone();
    let id1 = op_id.clone();
    let t1 = tokio::spawn(async move {
        if let Some(s) = stdout {
            let mut lines = BufReader::new(s).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let t = line.trim().to_string();
                if !t.is_empty() {
                    o1.update(&id1, None, Some(t.clone()));
                }
                let mut g = c1.lock().unwrap();
                g.push_str(&line);
                g.push('\n');
            }
        }
    });
    let c2 = collected.clone();
    let o2 = ops.clone();
    let id2 = op_id.clone();
    let t2 = tokio::spawn(async move {
        if let Some(s) = stderr {
            let mut lines = BufReader::new(s).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let t = line.trim().to_string();
                if !t.is_empty() {
                    o2.update(&id2, None, Some(t.clone()));
                }
                let mut g = c2.lock().unwrap();
                g.push_str(&line);
                g.push('\n');
            }
        }
    });

    let status = tokio::select! {
        _ = cancel_notify.notified() => {
            let _ = child.kill().await;
            t1.abort();
            t2.abort();
            return Err("cancelled".into());
        }
        res = tokio::time::timeout(INSTALL_DEADLINE, child.wait()) => {
            match res {
                Ok(Ok(st)) => st,
                Ok(Err(e)) => {
                    t1.abort();
                    t2.abort();
                    return Err(format!("adb wait failed: {e}"));
                }
                Err(_) => {
                    let _ = child.kill().await;
                    t1.abort();
                    t2.abort();
                    return Err("adb did not finish within 10 minutes — the emulator may be wedged".into());
                }
            }
        }
    };
    let _ = tokio::time::timeout(Duration::from_millis(500), async {
        let _ = t1.await;
        let _ = t2.await;
    })
    .await;

    let out = collected.lock().unwrap().clone();
    let (ok, msg, code) = explain_install_output(&out, status.code().unwrap_or(1));
    if ok {
        Ok((msg, code))
    } else {
        Err(msg)
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectApk {
    pub path: String,
    pub bytes: u64,
    pub modified_at: f64,
}

const PRUNED_DIRS: &[&str] = &[
    "node_modules",
    ".git",
    ".gradle",
    ".idea",
    "vendor",
    "target",
    "Pods",
    ".venv",
    "venv",
    "__pycache__",
    ".next",
    ".cache",
    "dist",
];

pub fn find_project_apks(root: &Path) -> Vec<ProjectApk> {
    let mut found = Vec::new();
    fn walk(root: &Path, dir: &Path, depth: usize, found: &mut Vec<ProjectApk>) {
        if depth > MAX_WALK_DEPTH || found.len() >= MAX_APKS_LISTED {
            return;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            if found.len() >= MAX_APKS_LISTED {
                return;
            }
            let fname = entry.file_name();
            let Some(name) = fname.to_str() else {
                continue;
            };
            let full = dir.join(name);
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_dir() {
                if PRUNED_DIRS.contains(&name) || name.starts_with('.') {
                    continue;
                }
                walk(root, &full, depth + 1, found);
            } else if ft.is_file() && name.to_ascii_lowercase().ends_with(".apk") {
                if let Ok(meta) = fs::metadata(&full) {
                    let rel = full
                        .strip_prefix(root)
                        .unwrap_or(&full)
                        .to_string_lossy()
                        .replace('\\', "/");
                    let mtime_ms = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_secs_f64() * 1000.0)
                        .unwrap_or(0.0);
                    found.push(ProjectApk {
                        path: rel,
                        bytes: meta.len(),
                        modified_at: mtime_ms,
                    });
                }
            }
        }
    }
    walk(root, root, 0, &mut found);
    found.sort_by(|a, b| {
        b.modified_at
            .partial_cmp(&a.modified_at)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    found
}
