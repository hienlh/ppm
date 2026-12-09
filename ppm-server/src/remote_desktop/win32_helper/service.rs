//! PPM's side of the Windows helper (`helper-service.ts` + `helper-install-plan.ts`): is it installed
//! (and for this user), install/uninstall it through one administrator prompt, and run one of its fixed
//! tasks.
//!
//! PPM never runs elevated. Installing stages the scripts in PPM's folder, then asks Windows for
//! elevation with a bootstrap that verifies them by hash. Running an action is `schtasks /run` of a
//! task whose command line is fixed (nothing is passed) and the answer comes back through
//! `state\last-run.json`, which only SYSTEM and administrators write.

use super::paths::{
    helper_paths, powershell_exe, schtasks_exe, task_name, whoami_exe, HelperPaths, HELPER_ACTIONS, HELPER_VERSION,
    MIN_USABLE_HELPER_VERSION, PPM_HELPER_ACTIONS,
};
use super::ps_text::{encode_powershell, is_ascii, parse_json, parse_whoami_user_csv};
use super::scripts::{
    self, build_bootstrap, build_elevation_launcher, build_install_script, build_uninstall_script, StagedPayload,
    EXIT_ELEVATION_REFUSED, EXIT_INSTALL_FAILED, EXIT_OK, EXIT_PAYLOAD_CHANGED, VDD_ZIP_SHA256, VDD_ZIP_URL,
};
use super::system::{HelperSystem, RealHelperSystem};
use crate::assistant::system_tools::parse_iso_date_ms;
use futures_util::future::{BoxFuture, FutureExt, Shared};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

const STATUS_TTL_MS: i64 = 5000;
const RUN_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a request waits for the helper. The slowest run measured on a real host was 27 s.
pub(crate) const ANSWER_WAIT_MS: i64 = 60_000;
/// After that, how long PPM keeps watching for a late answer in the background (under the task's own
/// 2-minute execution limit, plus its start).
pub(crate) const LATE_ANSWER_MS: i64 = 3 * 60_000;
/// What the page is told when the wait runs out.
pub(crate) const PENDING_MESSAGE: &str = "The PC has not answered yet, so it is not known whether this happened. \
PPM keeps checking; the list shows the PC's real state.";
const ELEVATION_TIMEOUT: Duration = Duration::from_secs(10 * 60);
pub(crate) const NOT_SET_UP: &str = "The headless helper is not set up for this Windows user.";

/// The answer of one helper run. `pending`: the task was started but has not answered yet, which is
/// never reported as a failure.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct HelperRunResult {
    pub ok: bool,
    pub message: String,
    pub pending: bool,
}

impl HelperRunResult {
    fn new(ok: bool, message: impl Into<String>) -> Self {
        Self { ok, message: message.into(), pending: false }
    }
    pub(crate) fn to_json(&self) -> Value {
        if self.pending {
            json!({ "ok": self.ok, "pending": true, "message": self.message })
        } else {
            json!({ "ok": self.ok, "message": self.message })
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct HelperJob {
    pub kind: &'static str,
    pub state: &'static str,
    pub message: Option<String>,
}

impl HelperJob {
    fn to_json(&self) -> Value {
        json!({ "kind": self.kind, "state": self.state, "message": self.message })
    }
}

/// What the checklist rows read from the status (`SessionRowHelper` in TS). Read on Windows only.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, Default)]
pub(crate) struct HelperView {
    pub usable: bool,
    pub installed: bool,
    pub outdated: bool,
    pub too_old: bool,
    pub other_user: bool,
    pub virtual_display: bool,
}

type LateAnswer = Shared<BoxFuture<'static, Option<HelperRunResult>>>;

pub(crate) struct HelperService {
    sys: Arc<dyn HelperSystem>,
    home: OnceLock<PathBuf>,
    cached_sid: Mutex<Option<String>>,
    cached_status: Mutex<Option<(i64, Value)>>,
    job: Arc<Mutex<Option<HelperJob>>>,
    /// One run at a time: a second request waits for the first's answer.
    running: tokio::sync::Mutex<()>,
    late_watches: Mutex<HashMap<String, LateAnswer>>,
    #[cfg_attr(not(windows), allow(dead_code))]
    monitors: super::monitor_count::MonitorCount,
}

impl Default for HelperService {
    fn default() -> Self {
        Self::new(Arc::new(RealHelperSystem))
    }
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

fn sha256_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

impl HelperService {
    pub(crate) fn new(sys: Arc<dyn HelperSystem>) -> Self {
        Self {
            sys,
            home: OnceLock::new(),
            cached_sid: Mutex::default(),
            cached_status: Mutex::default(),
            job: Arc::default(),
            running: tokio::sync::Mutex::new(()),
            late_watches: Mutex::default(),
            monitors: Default::default(),
        }
    }

    /// The PPM folder the staging directory and the display marker live in; set once by the server.
    pub(crate) fn bind_home(&self, home: &std::path::Path) {
        let _ = self.home.set(home.to_path_buf());
    }

    pub(crate) fn sys(&self) -> &Arc<dyn HelperSystem> {
        &self.sys
    }

    pub(crate) fn is_windows(&self) -> bool {
        self.sys.platform() == "win32"
    }

    pub(crate) fn paths(&self) -> HelperPaths {
        helper_paths(self.home.get().map_or(std::path::Path::new(""), PathBuf::as_path))
    }

    async fn current_user_sid(&self) -> Option<String> {
        if let Some(sid) = self.cached_sid.lock().unwrap().clone() {
            return Some(sid);
        }
        let r = self.sys.run(vec![whoami_exe(), "/user".into(), "/fo".into(), "csv".into(), "/nh".into()], RUN_TIMEOUT).await;
        let sid = if r.code == Some(0) { parse_whoami_user_csv(&r.stdout) } else { None };
        *self.cached_sid.lock().unwrap() = sid.clone();
        sid
    }

    async fn task_exists(&self, action: &str) -> bool {
        self.sys.run(vec![schtasks_exe(), "/query".into(), "/tn".into(), task_name(action)], RUN_TIMEOUT).await.code == Some(0)
    }

    fn job_json(&self) -> Value {
        self.job.lock().unwrap().as_ref().map_or(Value::Null, HelperJob::to_json)
    }

    /// `state\rescue.json`, written by the SYSTEM helper only. Cheap: one small file read.
    pub(crate) fn rescue_state(&self) -> Value {
        if !self.is_windows() {
            return Value::Null;
        }
        let raw = parse_json(self.sys.read_text(&self.paths().state_file("rescue.json")).as_deref());
        let Some(raw) = raw else { return Value::Null };
        let (action, armed, deadline) = (raw.get("action"), raw.get("armedMs"), raw.get("deadlineMs"));
        match (action, armed, deadline) {
            (Some(Value::String(a)), Some(armed @ Value::Number(_)), Some(deadline @ Value::Number(_))) => {
                json!({ "action": a, "armedMs": armed, "deadlineMs": deadline })
            }
            _ => Value::Null,
        }
    }

    /// Whether the safety net actually did something worth telling (`rescue-notice.ts`).
    pub(crate) fn rescue_notice(&self) -> Value {
        if !self.is_windows() {
            return Value::Null;
        }
        let last = parse_json(self.sys.read_text(&self.paths().last_run).as_deref());
        super::rescue_notice::rescue_notice_from(last.as_ref(), self.sys.now())
    }

    pub(crate) async fn status(&self, force: bool) -> Value {
        if !self.is_windows() {
            return json!({
                "supported": false, "usable": false, "installed": false, "version": Value::Null, "outdated": false,
                "tooOld": false, "otherUser": false, "virtualDisplay": false, "lastRun": Value::Null, "rescue": Value::Null,
                "job": self.job_json(),
            });
        }
        if !force {
            if let Some((at, status)) = self.cached_status.lock().unwrap().clone() {
                if self.sys.now() - at < STATUS_TTL_MS {
                    let mut s = status;
                    s["job"] = self.job_json();
                    return s;
                }
            }
        }
        let paths = self.paths();
        let record = parse_json(self.sys.read_text(&paths.install_record).as_deref()).unwrap_or(Value::Null);
        let installed = truthy(&record) && self.sys.exists(&paths.helper_script);
        let sid = self.current_user_sid().await;
        let other_user = installed && (sid.is_none() || record.get("userSid").and_then(Value::as_str) != sid.as_deref());
        let version = if installed { record.get("version").filter(|v| v.is_number()).cloned() } else { None };
        let below = |floor: u32| version.as_ref().and_then(Value::as_f64).map_or(true, |v| v < f64::from(floor));
        let outdated = installed && below(HELPER_VERSION);
        let too_old = installed && below(MIN_USABLE_HELPER_VERSION);
        let mut tasks_present = false;
        if installed && !other_user && !too_old {
            // Only the tasks PPM starts: `Rescue` is not even readable by this user, by design.
            let mine = HELPER_ACTIONS.iter().filter(|a| PPM_HELPER_ACTIONS.contains(a));
            let checks = futures_util::future::join_all(mine.map(|a| self.task_exists(a))).await;
            tasks_present = checks.into_iter().all(|ok| ok);
        }
        let actions = record.get("actions");
        let virtual_display = installed
            && match actions {
                Some(Value::Array(list)) => list.iter().any(|a| a.as_str() == Some("DisplayOn")),
                Some(Value::String(s)) => s.contains("DisplayOn"),
                _ => false,
            };
        let status = json!({
            "supported": true,
            "usable": installed && !other_user && !too_old && tasks_present,
            "installed": installed,
            "version": version.unwrap_or(Value::Null),
            "outdated": outdated,
            "tooOld": too_old,
            "otherUser": other_user,
            "virtualDisplay": virtual_display,
            "lastRun": parse_json(self.sys.read_text(&paths.last_run).as_deref()).unwrap_or(Value::Null),
            "rescue": self.rescue_state(),
            "job": self.job_json(),
        });
        *self.cached_status.lock().unwrap() = Some((self.sys.now(), status.clone()));
        status
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) async fn view(&self) -> HelperView {
        let s = self.status(false).await;
        let b = |k: &str| s[k].as_bool() == Some(true);
        HelperView {
            usable: b("usable"),
            installed: b("installed"),
            outdated: b("outdated"),
            too_old: b("tooOld"),
            other_user: b("otherUser"),
            virtual_display: b("virtualDisplay"),
        }
    }

    fn stage(&self, name: &str, variable: &str, text: &str) -> Result<StagedPayload, String> {
        if !is_ascii(text) {
            return Err(format!("{name} must be ASCII"));
        }
        let path = self.paths().staging_dir.join(name).to_string_lossy().into_owned();
        self.sys.write_text(&path, text)?;
        Ok(StagedPayload { variable: variable.into(), path, sha256: sha256_hex(text) })
    }

    fn explain_exit(&self, code: Option<i32>) -> HelperRunResult {
        match code {
            Some(EXIT_OK) => HelperRunResult::new(true, "Done."),
            Some(EXIT_ELEVATION_REFUSED) => HelperRunResult::new(
                false,
                "The administrator prompt was declined, or there was nobody signed in at the PC to see it. \
                 Set this up while you are at the PC or connected with RDP/TeamViewer.",
            ),
            Some(EXIT_PAYLOAD_CHANGED) => {
                HelperRunResult::new(false, "The staged files changed before the administrator step read them, so nothing was installed.")
            }
            Some(EXIT_INSTALL_FAILED) => {
                let result = parse_json(self.sys.read_text(&self.paths().state_file("install-result.json")).as_deref());
                let message = result
                    .as_ref()
                    .and_then(|r| r.get("message"))
                    .filter(|m| !m.is_null())
                    .map_or_else(|| "no details were written.".to_string(), |m| m.as_str().map_or_else(|| m.to_string(), str::to_string));
                HelperRunResult::new(false, format!("The administrator step failed: {message}"))
            }
            Some(other) => HelperRunResult::new(false, format!("The administrator step ended with code {other}.")),
            None => HelperRunResult::new(false, "The administrator step ended with code none (timed out)."),
        }
    }

    /// The pinned driver, downloaded into staging (`helper-install-plan.ts` `prepare`). The admin side
    /// checks the bytes it reads against the pinned hash, not one computed from the file.
    async fn prepare(&self, kind: &str) -> Result<Vec<StagedPayload>, String> {
        if kind != "install" {
            return Ok(Vec::new());
        }
        let dest = self.paths().staging_dir.join(scripts::vdd_zip_name()).to_string_lossy().into_owned();
        self.sys
            .download(VDD_ZIP_URL, &dest, VDD_ZIP_SHA256)
            .await
            .map_err(|e| format!("Could not download the virtual display driver: {e}"))?;
        Ok(vec![StagedPayload { variable: "VddZipBytes".into(), path: dest, sha256: VDD_ZIP_SHA256.into() }])
    }

    async fn elevate(&self, kind: &str) -> Result<HelperRunResult, String> {
        let Some(sid) = self.current_user_sid().await else {
            return Ok(HelperRunResult::new(false, "Could not read this Windows user's SID (whoami)."));
        };
        let prepared = match self.prepare(kind).await {
            Ok(p) => p,
            Err(message) => return Ok(HelperRunResult::new(false, message)),
        };
        let mut payloads = Vec::new();
        let script = if kind == "install" {
            let helper = scripts::build_helper_script(&sid, &super::plan::helper_actions())?;
            payloads.push(self.stage("helper.ps1", "HelperBytes", &helper)?);
            payloads.extend(prepared);
            let text = build_install_script(&sid, &HELPER_ACTIONS, &scripts::vdd_install_steps())?;
            self.stage("install.ps1", "ScriptBytes", &text)?
        } else {
            payloads.extend(prepared);
            let text = build_uninstall_script(&HELPER_ACTIONS, &scripts::vdd_uninstall_steps());
            self.stage("uninstall.ps1", "ScriptBytes", &text)?
        };
        let launcher = build_elevation_launcher(&powershell_exe(), &encode_powershell(&build_bootstrap(&payloads, &script)?))?;
        let cmd = vec![powershell_exe(), "-NoProfile".into(), "-NonInteractive".into(), "-EncodedCommand".into(), encode_powershell(&launcher)];
        let r = self.sys.run(cmd, ELEVATION_TIMEOUT).await;
        Ok(self.explain_exit(r.code))
    }

    /// Starts an install or uninstall in the background; the caller polls the status.
    pub(crate) fn start_job(self: &Arc<Self>, kind: &str) -> Result<Value, String> {
        if !self.is_windows() {
            return Err("The headless helper is only for Windows hosts.".into());
        }
        let kind: &'static str = if kind == "install" { "install" } else { "uninstall" };
        {
            let mut job = self.job.lock().unwrap();
            if let Some(current) = job.as_ref().filter(|j| j.state == "running") {
                return Ok(current.to_json());
            }
            *job = Some(HelperJob { kind, state: "running", message: None });
        }
        log_info!("remote-desktop", "headless helper {kind} requested");
        let me = self.clone();
        tokio::spawn(async move {
            let r = me.elevate(kind).await.unwrap_or_else(|e| HelperRunResult::new(false, e));
            let state = if r.ok { "done" } else { "error" };
            if let Some(job) = me.job.lock().unwrap().as_mut() {
                job.state = state;
                job.message = Some(r.message.clone());
            }
            *me.cached_status.lock().unwrap() = None;
            log_info!("remote-desktop", "headless helper {kind} {state}: {}", r.message);
        });
        Ok(self.job_json())
    }

    /// The helper's answer to the run of `action` started at `started`, once it lands, or None when
    /// `wait_ms` passes first.
    async fn await_answer(sys: Arc<dyn HelperSystem>, last_run: String, action: String, started: i64, wait_ms: i64) -> Option<HelperRunResult> {
        let deadline = sys.now() + wait_ms;
        while sys.now() < deadline {
            sys.sleep(500).await;
            let Some(last) = parse_json(sys.read_text(&last_run).as_deref()) else { continue };
            let at = last.get("at").and_then(Value::as_str).and_then(parse_iso_date_ms);
            // The helper stamps its answer in UTC; allow for a clock a little behind PPM's.
            if last.get("action").and_then(Value::as_str) == Some(action.as_str()) && at.is_some_and(|at| at >= started - 2000) {
                let ok = last.get("ok").is_some_and(truthy);
                let message = last.get("message").and_then(Value::as_str).unwrap_or("").to_string();
                let start_delay = last.get("startedAt").and_then(Value::as_str).and_then(parse_iso_date_ms).map(|s| s - started);
                let timing = start_delay.map_or(String::new(), |d| {
                    format!(" (started {d} ms after the request, ran {} ms, lock wait {} ms)", last["ms"], last["lockMs"])
                });
                log_info!("remote-desktop", "headless helper {action}: ok={ok} {message}{timing}");
                return Some(HelperRunResult::new(ok, message));
            }
        }
        None
    }

    async fn run_once(self: &Arc<Self>, action: &str) -> HelperRunResult {
        let status = self.status(true).await;
        if status["usable"].as_bool() != Some(true) {
            return HelperRunResult::new(false, NOT_SET_UP);
        }
        let started = self.sys.now();
        let r = self.sys.run(vec![schtasks_exe(), "/run".into(), "/tn".into(), task_name(action)], RUN_TIMEOUT).await;
        if r.code != Some(0) {
            let detail = if r.stderr.is_empty() { &r.stdout } else { &r.stderr };
            return HelperRunResult::new(false, format!("Could not start the helper task: {}", detail.trim()));
        }
        let last_run = self.paths().last_run;
        let answer = Self::await_answer(self.sys.clone(), last_run.clone(), action.into(), started, ANSWER_WAIT_MS).await;
        if let Some(answer) = answer {
            *self.cached_status.lock().unwrap() = None;
            return answer;
        }
        // Not a failure: the task is running and may still do what it was asked. Keep watching.
        log_warn!("remote-desktop", "headless helper {action}: no answer within {} s; still watching", ANSWER_WAIT_MS / 1000);
        let me = self.clone();
        let (sys, name) = (self.sys.clone(), action.to_string());
        let late: LateAnswer = async move {
            let late = Self::await_answer(sys, last_run, name.clone(), started, LATE_ANSWER_MS).await;
            match &late {
                Some(_) => *me.cached_status.lock().unwrap() = None,
                None => log_warn!("remote-desktop", "headless helper {name}: never answered"),
            }
            late
        }
        .boxed()
        .shared();
        self.late_watches.lock().unwrap().insert(action.to_string(), late.clone());
        tokio::spawn(late);
        HelperRunResult { ok: false, message: PENDING_MESSAGE.into(), pending: true }
    }

    /// The late answer of the last `action` that came back pending; None at once when nothing is
    /// being watched.
    pub(crate) fn late_answer(&self, action: &str) -> BoxFuture<'static, Option<HelperRunResult>> {
        match self.late_watches.lock().unwrap().get(action).cloned() {
            Some(late) => late.boxed(),
            None => async { None }.boxed(),
        }
    }

    /// Runs one fixed task, one at a time. Never `Rescue`: that one is started by its own timer only.
    ///
    /// The run is its own task: a request dropped mid-wait (a reload, a lost connection) must not
    /// drop the run with it, or a task the helper still finishes is never watched (TS keeps running
    /// the promise whatever happens to the fetch).
    pub(crate) async fn run_action(self: &Arc<Self>, action: &str) -> HelperRunResult {
        debug_assert!(PPM_HELPER_ACTIONS.contains(&action));
        let (me, action) = (self.clone(), action.to_string());
        let run = tokio::spawn(async move {
            let _turn = me.running.lock().await;
            me.run_once(&action).await
        });
        run.await.unwrap_or_else(|e| std::panic::resume_unwind(e.into_panic()))
    }

    /// Monitors of the PC's own, by the helper's definition (`hardware-monitor-count.ts`); None when
    /// it cannot be read.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) async fn hardware_monitor_count(&self) -> Option<u32> {
        self.monitors.get(self.sys.as_ref()).await
    }
}
