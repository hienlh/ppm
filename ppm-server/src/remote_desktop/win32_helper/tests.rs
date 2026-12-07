//! Ports of the TS helper tests: the generated scripts against TS's own output
//! (`tests/contracts/win-helper-traces/scripts.golden.json`), the service against a pretend Windows
//! (`remote-desktop-headless-helper.test.ts`, `-helper-slow-task.test.ts`), the display lease
//! (`win32-virtual-display.test.ts`), the rescue notice and the monitor count.

use super::lease::{LeaseDeps, VirtualDisplayLease, GRACE_MS, IDLE_MS, RETRY_MS};
use super::paths::*;
use super::ps_text::*;
use super::scripts::*;
use super::service::{HelperRunResult, HelperService, LATE_ANSWER_MS, NOT_SET_UP, PENDING_MESSAGE, ANSWER_WAIT_MS};
use super::system::fake::{bootstrap_of, FakeWindows, FAKE_SID};
use super::system::HelperSystem;
use futures_util::future::BoxFuture;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

fn golden() -> Value {
    serde_json::from_str(include_str!("../../../../tests/contracts/win-helper-traces/scripts.golden.json")).unwrap()
}

const STAGE: &str = "C:\\Users\\pc\\.ppm\\remote-desktop-helper";

#[test]
fn every_generated_script_is_byte_identical_to_ts() {
    let g = golden();
    let s = &g["scripts"];
    let helper = build_helper_script(FAKE_SID, &super::plan::helper_actions()).unwrap();
    let install = build_install_script(FAKE_SID, &HELPER_ACTIONS, &vdd_install_steps()).unwrap();
    let uninstall = build_uninstall_script(&HELPER_ACTIONS, &vdd_uninstall_steps());
    let payloads = vec![
        StagedPayload { variable: "HelperBytes".into(), path: format!("{STAGE}\\helper.ps1"), sha256: "a".repeat(64) },
        StagedPayload { variable: "VddZipBytes".into(), path: format!("{STAGE}\\{}", vdd_zip_name()), sha256: VDD_ZIP_SHA256.into() },
    ];
    let script = StagedPayload { variable: "ScriptBytes".into(), path: format!("{STAGE}\\install.ps1"), sha256: "b".repeat(64) };
    let bootstrap = build_bootstrap(&payloads, &script).unwrap();
    let launcher = build_elevation_launcher(&powershell_exe(), &encode_powershell(&bootstrap)).unwrap();
    let cases = [
        ("helper", helper),
        ("install", install),
        ("uninstall", uninstall),
        ("bootstrap", bootstrap),
        ("launcher", launcher),
        ("monitorQuery", hardware_monitor_query()),
        ("vddInstall", vdd_install_steps()),
        ("vddUninstall", vdd_uninstall_steps()),
        ("findDevices", find_devices()),
    ];
    for (name, ours) in cases {
        let want = s[name].as_str().unwrap();
        if ours != want {
            let at = ours.bytes().zip(want.bytes()).position(|(a, b)| a != b).unwrap_or(ours.len().min(want.len()));
            panic!("{name} differs from TS at byte {at}: ours {:?} / ts {:?}", &ours[at.saturating_sub(40)..(at + 40).min(ours.len())], &want[at.saturating_sub(40)..(at + 40).min(want.len())]);
        }
        assert!(is_ascii(&ours) && !ours.contains('`'), "{name} must be ASCII with no backtick");
    }
}

#[test]
fn constants_and_messages_match_ts() {
    let g = golden();
    let c = &g["constants"];
    assert_eq!(c["helperVersion"], HELPER_VERSION);
    assert_eq!(c["minUsable"], MIN_USABLE_HELPER_VERSION);
    assert_eq!(c["actions"], json!(HELPER_ACTIONS));
    assert_eq!(c["ppmActions"], json!(PPM_HELPER_ACTIONS));
    assert_eq!(c["rescueMinutes"], RESCUE_MINUTES);
    assert_eq!(c["rateWindow"], RATE_WINDOW_MINUTES);
    assert_eq!(c["rateLimits"], json!({ "reattach": rate_limit("reattach"), "display": rate_limit("display") }));
    assert_eq!(c["taskFolder"], task_folder());
    assert_eq!(c["taskNames"], json!(HELPER_ACTIONS.iter().map(|a| task_name(a)).collect::<Vec<_>>()));
    assert_eq!(c["powershell"], powershell_exe());
    assert_eq!(c["schtasks"], schtasks_exe());
    assert_eq!(c["whoami"], whoami_exe());
    let p = helper_paths(std::path::Path::new("/h"));
    for (k, v) in [("installDir", &p.install_dir), ("helperScript", &p.helper_script), ("stateDir", &p.state_dir), ("installRecord", &p.install_record), ("lastRun", &p.last_run), ("log", &p.log)] {
        assert_eq!(c[k], *v, "{k}");
    }
    assert_eq!(c["exits"], json!([EXIT_OK, EXIT_PAYLOAD_CHANGED, EXIT_INSTALL_FAILED, EXIT_ELEVATION_REFUSED]));
    assert_eq!(c["systemSddl"], SYSTEM_ONLY_SDDL);
    assert_eq!(c["userSddl"], user_task_sddl(FAKE_SID).unwrap());
    assert_eq!(c["vdd"], json!({ "version": VDD_VERSION, "url": VDD_ZIP_URL, "sha": VDD_ZIP_SHA256, "name": vdd_zip_name() }));
    assert_eq!(c["pending"], PENDING_MESSAGE);
    assert_eq!(c["answerWaitMs"], ANSWER_WAIT_MS);
    assert_eq!(c["lateMs"], LATE_ANSWER_MS);
    assert_eq!(c["keptOn"], KEPT_ON_MESSAGE);
    assert_eq!(c["notRemoved"], NOT_REMOVED_MESSAGE);
    assert_eq!(c["noticeMaxAge"], super::rescue_notice::RESCUE_NOTICE_MAX_AGE_MS);
    assert_eq!(c["lease"], json!({ "idle": IDLE_MS, "grace": GRACE_MS, "retry": RETRY_MS }));
    assert_eq!(c["modeFlags"], super::display_mode::MODE_CHANGE_FLAGS);
}

#[test]
fn pure_helpers_match_ts() {
    let g = golden();
    let p = &g["pure"];
    for q in p["quotes"].as_array().unwrap() {
        assert_eq!(ps_quote(q[0].as_str().unwrap()), q[1].as_str().unwrap());
    }
    assert_eq!(encode_powershell("Write-Output 'h\u{e9}'"), p["encoded"].as_str().unwrap());
    for s in p["sids"].as_array().unwrap() {
        assert_eq!(is_user_sid(s[0].as_str().unwrap()), s[1].as_bool().unwrap(), "{s}");
    }
    for w in p["whoami"].as_array().unwrap() {
        assert_eq!(json!(parse_whoami_user_csv(w[0].as_str().unwrap())), w[1], "{w}");
    }
    let now = chrono::DateTime::parse_from_rfc3339("2026-11-26T12:00:00Z").unwrap().timestamp_millis();
    let ran = "Safety net ran: ";
    let runs = [
        json!({ "action": "Rescue", "ok": true, "message": format!("{ran}DisplayOn was not confirmed in time. Turned the virtual display on for the session at this PC."), "at": "2026-11-26T11:00:00Z" }),
        json!({ "action": "Rescue", "ok": true, "message": format!("{ran}Reattach was not confirmed in time. No virtual display driver to turn on."), "at": "2026-11-26T11:00:00Z" }),
        json!({ "action": "Rescue", "ok": true, "message": format!("{ran}Reattach was not confirmed in time. The session at this PC has a screen."), "at": "2026-11-26T11:00:00Z" }),
        json!({ "action": "Rescue", "ok": true, "message": "Not due yet.", "at": "2026-11-26T11:00:00Z" }),
        json!({ "action": "Confirm", "ok": true, "message": format!("{ran}Turned the virtual display on"), "at": "2026-11-26T11:00:00Z" }),
        json!({ "action": "Rescue", "ok": false, "message": format!("{ran}Turned the virtual display on"), "at": "2026-11-26T11:00:00Z" }),
        json!({ "action": "Rescue", "ok": true, "message": format!("{ran}Turned the virtual display on"), "at": "2026-11-25T11:00:00Z" }),
        json!({ "action": "Rescue", "ok": true, "message": format!("{ran}Turned the virtual display on"), "at": "2026-11-25T12:00:00.000Z" }),
        json!({ "action": "Rescue", "ok": true, "message": format!("{ran}Turned the virtual display on"), "at": "not a date" }),
        json!({ "action": "Rescue", "ok": true, "message": 5, "at": "2026-11-26T11:00:00Z" }),
        Value::Null,
    ];
    let notices: Vec<Value> = runs.iter().map(|r| super::rescue_notice::rescue_notice_from(Some(r), now)).collect();
    assert_eq!(json!(notices), p["notices"]);
    use super::display_mode::{choose_virtual_display_mode, DisplayMode};
    let m = |w, h, r| DisplayMode { width: w, height: h, refresh: r };
    let sets = [
        vec![m(800, 600, 30), m(1366, 768, 60), m(1920, 1080, 30), m(1920, 1080, 60), m(1920, 1080, 144), m(3840, 2160, 60)],
        vec![m(800, 600, 60), m(1366, 768, 30), m(1366, 768, 60), m(2560, 1440, 60)],
        vec![m(1920, 1200, 60), m(1600, 900, 60), m(1440, 1000, 75)],
        vec![m(2560, 1440, 60)],
        vec![],
    ];
    let chosen: Vec<Value> = sets
        .iter()
        .map(|s| choose_virtual_display_mode(s).map_or(Value::Null, |d| json!({ "width": d.width, "height": d.height, "refresh": d.refresh })))
        .collect();
    assert_eq!(json!(chosen), p["modes"]);
}

#[test]
fn builders_refuse_what_they_must_not_build_around() {
    assert!(build_helper_script("S-1-5-18", &[]).is_err());
    assert!(build_install_script("S-1-5-18", &HELPER_ACTIONS, "").is_err());
    let ok = StagedPayload { variable: "ScriptBytes".into(), path: "C:\\s".into(), sha256: "b".repeat(64) };
    assert!(build_bootstrap(&[StagedPayload { variable: "1x".into(), ..ok.clone() }], &ok).is_err());
    assert!(build_bootstrap(&[StagedPayload { sha256: "B".repeat(64), ..ok.clone() }], &ok).is_err());
    assert!(build_elevation_launcher("C:\\ps.exe", "abc def").is_err());
    // A full-size installer still fits Windows' 32,767-character command line.
    let script = StagedPayload { variable: "ScriptBytes".into(), path: format!("{STAGE}\\install.ps1"), sha256: "b".repeat(64) };
    let boot = build_bootstrap(&[script.clone()], &script).unwrap();
    let launcher = build_elevation_launcher(&powershell_exe(), &encode_powershell(&boot)).unwrap();
    assert!(encode_powershell(&launcher).len() + powershell_exe().len() + 64 < 32_767);
}

// --- The service against a pretend Windows -----------------------------------------------------------

fn service() -> (Arc<FakeWindows>, Arc<HelperService>) {
    let win = FakeWindows::new();
    let svc = Arc::new(HelperService::new(Arc::new(win.clone())));
    svc.bind_home(std::path::Path::new("/ppm-home"));
    (win, svc)
}

/// What a successful elevated install leaves on the pretend disk.
fn mark_installed(win: &FakeWindows, svc: &HelperService, sid: &str, version: Option<u32>) {
    let p = svc.paths();
    win.set_file(&p.helper_script, "# helper");
    let mut record = json!({ "userSid": sid, "actions": ["Reattach", "DisplayOn", "DisplayOff"] });
    if let Some(v) = version {
        record["version"] = json!(v);
    }
    win.set_file(&p.install_record, &record.to_string());
    for a in HELPER_ACTIONS {
        win.add_task(&task_name(a));
    }
}

/// The helper's answer, stamped "now" on the pretend clock, for whichever task was started.
fn answer(win: &FakeWindows, last_run: String, ok: bool, message: &'static str) {
    win.on_task_run(move |w, task| {
        let action = task.rsplit('\\').next().unwrap().to_string();
        w.set_file(&last_run, &json!({ "action": action, "ok": ok, "message": message, "at": w.iso_now() }).to_string());
    });
}

async fn wait_for_job(svc: &HelperService) -> Value {
    for _ in 0..200 {
        let job = svc.status(false).await["job"].clone();
        if job["state"] != "running" {
            return job;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    panic!("job never finished");
}

fn powershell_calls(win: &FakeWindows) -> Vec<Vec<String>> {
    win.calls().into_iter().filter(|c| c[0].to_lowercase().ends_with("powershell.exe")).collect()
}

#[tokio::test]
async fn install_stages_the_scripts_elevates_once_and_pins_them_by_hash() {
    let (win, svc) = service();
    assert_eq!(svc.start_job("install").unwrap()["state"], "running");
    let job = wait_for_job(&svc).await;
    assert_eq!(job, json!({ "kind": "install", "state": "done", "message": "Done." }));
    let staged = svc.paths().staging_dir.join("helper.ps1").to_string_lossy().into_owned();
    let helper = win.file(&staged).expect("helper staged");
    assert!(helper.contains(&format!("$UserSid = '{FAKE_SID}'")));
    let launcher = win.last_launcher.lock().unwrap().clone().unwrap();
    let boot = bootstrap_of(&launcher);
    let hash: String = <sha2::Sha256 as sha2::Digest>::digest(helper.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    assert!(boot.contains(&format!("'{hash}'")));
    assert!(launcher.contains("-Verb RunAs"));
    let launches = powershell_calls(&win);
    assert_eq!(launches.len(), 1);
    assert!(launches[0][0].ends_with("System32\\WindowsPowerShell\\v1.0\\powershell.exe"));
    // The pinned driver, checked by the admin side against the pinned hash.
    let download = win.calls().into_iter().find(|c| c[0] == "download").unwrap();
    assert_eq!((download[1].as_str(), download[3].as_str()), (VDD_ZIP_URL, VDD_ZIP_SHA256));
    assert!(boot.contains(&format!("$VddZipBytes = Read-Verified '{}' '{VDD_ZIP_SHA256}'", download[2])));
    // The staged installer is TS's installer for this user.
    let install = win.file(&svc.paths().staging_dir.join("install.ps1").to_string_lossy()).unwrap();
    assert_eq!(install, build_install_script(FAKE_SID, &HELPER_ACTIONS, &vdd_install_steps()).unwrap());
}

#[tokio::test]
async fn install_explains_every_way_the_admin_step_ends() {
    let cases: [(Option<i32>, &str); 5] = [
        (Some(1223), "The administrator prompt was declined, or there was nobody signed in at the PC to see it. Set this up while you are at the PC or connected with RDP/TeamViewer."),
        (Some(10), "The staged files changed before the administrator step read them, so nothing was installed."),
        (Some(20), "The administrator step failed: icacls failed (line 3: x)"),
        (Some(7), "The administrator step ended with code 7."),
        (None, "The administrator step ended with code none (timed out)."),
    ];
    for (code, message) in cases {
        let (win, svc) = service();
        *win.elevation_exit.lock().unwrap() = code;
        win.set_file(&svc.paths().state_file("install-result.json"), "\u{feff}{\"ok\":false,\"message\":\"icacls failed (line 3: x)\"}");
        svc.start_job("uninstall").unwrap();
        let job = wait_for_job(&svc).await;
        assert_eq!(job, json!({ "kind": "uninstall", "state": "error", "message": message }));
    }
}

#[tokio::test]
async fn no_elevation_when_the_driver_cannot_be_downloaded() {
    let (win, svc) = service();
    *win.download_error.lock().unwrap() = Some("sha256 mismatch".into());
    svc.start_job("install").unwrap();
    let job = wait_for_job(&svc).await;
    assert_eq!(job["state"], "error");
    assert_eq!(job["message"], "Could not download the virtual display driver: sha256 mismatch");
    assert!(powershell_calls(&win).is_empty());
}

#[tokio::test]
async fn install_is_windows_only_and_one_at_a_time() {
    let svc = Arc::new(HelperService::new(Arc::new(super::system::RealHelperSystem)));
    if !cfg!(windows) {
        assert_eq!(svc.start_job("install").unwrap_err(), "The headless helper is only for Windows hosts.");
        let s = svc.status(true).await;
        assert_eq!(s["supported"], false);
        assert_eq!(s["rescue"], Value::Null);
        assert_eq!(svc.rescue_state(), Value::Null);
        assert_eq!(svc.rescue_notice(), Value::Null);
    }
    let (win, svc) = service();
    *win.elevation_exit.lock().unwrap() = Some(0);
    let first = svc.start_job("install").unwrap();
    let second = svc.start_job("uninstall").unwrap();
    assert_eq!(first, second, "a running job is answered, not replaced");
}

#[tokio::test]
async fn status_is_usable_only_for_this_user_a_current_version_and_every_ppm_task() {
    let (win, svc) = service();
    let s = svc.status(true).await;
    assert_eq!((s["supported"].clone(), s["installed"].clone(), s["usable"].clone()), (json!(true), json!(false), json!(false)));
    mark_installed(&win, &svc, FAKE_SID, Some(HELPER_VERSION));
    let s = svc.status(false).await;
    assert_eq!(s["installed"], false, "cached for 5 s");
    let s = svc.status(true).await;
    assert_eq!((s["installed"].clone(), s["usable"].clone(), s["virtualDisplay"].clone()), (json!(true), json!(true), json!(true)));
    let keys: Vec<&String> = s.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["supported", "usable", "installed", "version", "outdated", "tooOld", "otherUser", "virtualDisplay", "lastRun", "rescue", "job"]);
    // Only the tasks PPM starts are queried: `Rescue` is not readable by the PPM user.
    let queried: Vec<String> = win.calls().into_iter().filter(|c| c.get(1).map(String::as_str) == Some("/query")).map(|c| c[3].clone()).collect();
    assert!(queried.contains(&task_name("Confirm")) && !queried.contains(&task_name("Rescue")));
    win.tasks.lock().unwrap().remove(&task_name("DisplayOff"));
    assert_eq!(svc.status(true).await["usable"], false, "a missing task makes it damaged");
}

#[tokio::test]
async fn status_versions_and_other_users() {
    let (win, svc) = service();
    mark_installed(&win, &svc, "S-1-5-21-9-9-9-500", Some(HELPER_VERSION));
    let s = svc.status(true).await;
    assert_eq!((s["otherUser"].clone(), s["usable"].clone()), (json!(true), json!(false)));

    let (win, svc) = service();
    mark_installed(&win, &svc, FAKE_SID, Some(MIN_USABLE_HELPER_VERSION));
    let s = svc.status(true).await;
    assert_eq!((s["version"].clone(), s["outdated"].clone(), s["tooOld"].clone(), s["usable"].clone()), (json!(2), json!(true), json!(false), json!(true)));

    let (win, svc) = service();
    mark_installed(&win, &svc, FAKE_SID, Some(MIN_USABLE_HELPER_VERSION - 1));
    let s = svc.status(true).await;
    assert_eq!((s["outdated"].clone(), s["tooOld"].clone(), s["usable"].clone()), (json!(true), json!(true), json!(false)));
    assert!(!win.calls().iter().any(|c| c.get(1).map(String::as_str) == Some("/query")));

    let (win, svc) = service();
    mark_installed(&win, &svc, FAKE_SID, None);
    let s = svc.status(true).await;
    assert_eq!((s["version"].clone(), s["tooOld"].clone(), s["usable"].clone()), (Value::Null, json!(true), json!(false)));
}

fn runs(win: &FakeWindows) -> Vec<Vec<String>> {
    win.calls().into_iter().filter(|c| c.get(1).map(String::as_str) == Some("/run")).collect()
}

#[tokio::test]
async fn reattach_runs_exactly_the_fixed_task_and_returns_the_helpers_answer() {
    let (win, svc) = service();
    mark_installed(&win, &svc, FAKE_SID, Some(HELPER_VERSION));
    answer(&win, svc.paths().last_run, true, "Session 2 is back on the PC screen.");
    let r = svc.run_action("Reattach").await;
    assert_eq!(r.to_json(), json!({ "ok": true, "message": "Session 2 is back on the PC screen." }));
    let r = runs(&win);
    assert_eq!(r.len(), 1);
    assert_eq!(r[0][1..], ["/run", "/tn", "\\PPM-RemoteDesktop\\Reattach"]);
    assert!(r[0][0].ends_with("System32\\schtasks.exe"));

    answer(&win, svc.paths().last_run, false, "No Windows session of the PPM user was found.");
    assert_eq!(svc.run_action("Reattach").await.to_json(), json!({ "ok": false, "message": "No Windows session of the PPM user was found." }));
    answer(&win, svc.paths().last_run, true, "Confirmed. The safety net for Reattach is off.");
    assert_eq!(svc.run_action("Confirm").await.message, "Confirmed. The safety net for Reattach is off.");
    assert_eq!(runs(&win).last().unwrap()[3], "\\PPM-RemoteDesktop\\Confirm");
}

#[tokio::test]
async fn not_set_up_runs_nothing() {
    let (win, svc) = service();
    assert_eq!(svc.run_action("Reattach").await.to_json(), json!({ "ok": false, "message": NOT_SET_UP }));
    mark_installed(&win, &svc, FAKE_SID, Some(HELPER_VERSION));
    win.tasks.lock().unwrap().remove(&task_name("Reattach"));
    // The status is re-read before every run, so a task removed since is "not set up", like TS.
    assert_eq!(svc.run_action("Reattach").await.message, NOT_SET_UP);
    assert!(runs(&win).is_empty());
}

#[tokio::test]
async fn an_old_answer_is_ignored_and_the_wait_ends_pending_not_failed() {
    let (win, svc) = service();
    mark_installed(&win, &svc, FAKE_SID, Some(HELPER_VERSION));
    win.set_file(&svc.paths().last_run, &json!({ "action": "Reattach", "ok": true, "message": "old", "at": "2020-01-01T00:00:00Z" }).to_string());
    let r = svc.run_action("Reattach").await;
    assert_eq!(r.to_json(), json!({ "ok": false, "pending": true, "message": PENDING_MESSAGE }));
    let keys: Vec<String> = r.to_json().as_object().unwrap().keys().cloned().collect();
    assert_eq!(keys, ["ok", "pending", "message"]);
}

/// The lease over the service itself, with timers the test fires.
struct ServiceLeaseDeps {
    svc: Arc<HelperService>,
    marker: Mutex<Option<bool>>,
    timers: Mutex<Vec<(u64, u64, Option<Box<dyn FnOnce() + Send>>)>>,
    runs: Mutex<Vec<&'static str>>,
    scripted: Mutex<Vec<HelperRunResult>>,
    /// When set, the next `run` waits for the test to send its answer.
    held: Mutex<Option<tokio::sync::oneshot::Receiver<HelperRunResult>>>,
}

impl ServiceLeaseDeps {
    fn scripted() -> Arc<Self> {
        let (_, svc) = service();
        Arc::new(Self { svc, marker: Mutex::default(), timers: Mutex::default(), runs: Mutex::default(), scripted: Mutex::default(), held: Mutex::default() })
    }
    fn over(svc: Arc<HelperService>) -> Arc<Self> {
        Arc::new(Self { svc, marker: Mutex::default(), timers: Mutex::default(), runs: Mutex::default(), scripted: Mutex::new(vec![]), held: Mutex::default() })
    }
    fn pending_timers(&self) -> Vec<u64> {
        self.timers.lock().unwrap().iter().filter(|t| t.2.is_some()).map(|t| t.1).collect()
    }
    /// Fires the one pending timer of `ms`, then lets the spawned turn-off run.
    async fn fire(&self, ms: u64) {
        let f = {
            let mut t = self.timers.lock().unwrap();
            let slot = t.iter_mut().find(|t| t.1 == ms && t.2.is_some()).expect("a pending timer of that length");
            slot.2.take().unwrap()
        };
        f();
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
    }
    fn script(&self, ok: bool, message: &str) {
        self.scripted.lock().unwrap().push(HelperRunResult { ok, message: message.into(), pending: false });
    }
}

impl LeaseDeps for ServiceLeaseDeps {
    fn run(&self, action: &'static str) -> BoxFuture<'static, HelperRunResult> {
        self.runs.lock().unwrap().push(action);
        if let Some(held) = self.held.lock().unwrap().take() {
            return Box::pin(async move { held.await.expect("the test answers a held run") });
        }
        let scripted = { let mut s = self.scripted.lock().unwrap(); if s.is_empty() { None } else { Some(s.remove(0)) } };
        let svc = self.svc.clone();
        Box::pin(async move {
            match scripted {
                Some(r) => r,
                None => svc.run_action(action).await,
            }
        })
    }
    fn late_answer(&self, action: &'static str) -> BoxFuture<'static, Option<HelperRunResult>> {
        self.svc.late_answer(action)
    }
    fn set_mode(&self) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }
    fn read_marker(&self) -> bool {
        *self.marker.lock().unwrap() == Some(true)
    }
    fn write_marker(&self, on: bool) {
        *self.marker.lock().unwrap() = Some(on);
    }
    fn set_timer(&self, id: u64, fire: Box<dyn FnOnce() + Send>, ms: u64) {
        self.timers.lock().unwrap().push((id, ms, Some(fire)));
    }
    fn clear_timer(&self, id: u64) {
        for t in self.timers.lock().unwrap().iter_mut().filter(|t| t.0 == id) {
            t.2 = None;
        }
    }
}

#[tokio::test]
async fn a_display_on_answered_after_the_wait_is_still_picked_up_and_recorded_as_ppms() {
    let (win, svc) = service();
    mark_installed(&win, &svc, FAKE_SID, Some(HELPER_VERSION));
    let started = Arc::new(Mutex::new(None::<i64>));
    let s2 = started.clone();
    win.on_task_run(move |w, _| *s2.lock().unwrap() = Some(w.now()));
    let deps = ServiceLeaseDeps::over(svc.clone());
    let lease = VirtualDisplayLease::new(deps.clone());
    let r = lease.turn_on().await;
    assert!(r.pending && !r.ok);
    // The helper answers 70 s (on the pretend clock) after the task started: past the request's wait.
    let last_run = svc.paths().last_run;
    let at = *started.lock().unwrap();
    *win.clock.lock().unwrap() = at.unwrap() + 70_000;
    win.set_file(&last_run, &json!({ "action": "DisplayOn", "ok": true, "message": "The virtual display is on.", "at": win.iso_now() }).to_string());
    let late = svc.late_answer("DisplayOn").await;
    assert_eq!(late, Some(HelperRunResult { ok: true, message: "The virtual display is on.".into(), pending: false }));
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    assert!(deps.read_marker(), "the lease adopts a late DisplayOn as PPM's");
    assert_eq!(deps.pending_timers(), [IDLE_MS]);
}

#[tokio::test]
async fn display_on_through_the_lease_runs_its_own_task_and_remembers_ppm_did_it() {
    let (win, svc) = service();
    mark_installed(&win, &svc, FAKE_SID, Some(HELPER_VERSION));
    answer(&win, svc.paths().last_run, true, "The virtual display is on.");
    let deps = ServiceLeaseDeps::over(svc.clone());
    let lease = VirtualDisplayLease::new(deps.clone());
    assert!(lease.turn_on().await.ok);
    assert_eq!(runs(&win).iter().map(|c| c[3].clone()).collect::<Vec<_>>(), ["\\PPM-RemoteDesktop\\DisplayOn"]);
    assert!(deps.read_marker());
}

#[tokio::test]
async fn the_real_lease_marker_is_a_file_in_staging() {
    let (win, svc) = service();
    let deps = super::lease::RealLeaseDeps::new(svc.clone());
    assert!(!deps.read_marker());
    deps.write_marker(true);
    let path = svc.paths().staging_dir.join("virtual-display-on.json").to_string_lossy().into_owned();
    let text = win.file(&path).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap()["on"], true);
    assert!(deps.read_marker());
    deps.write_marker(false);
    assert!(!deps.read_marker());
}

// --- The lease's own rules (`win32-virtual-display.test.ts`) -----------------------------------------

/// A request dropped while the helper is still answering (reload, closed tab, lost connection):
/// hyper drops the handler's future, and the display the SYSTEM task still turns on must be
/// recorded and turned off like any other.
#[tokio::test]
async fn a_display_on_whose_request_is_dropped_mid_wait_is_still_recorded_and_turned_off() {
    let deps = ServiceLeaseDeps::scripted();
    let (answer, held) = tokio::sync::oneshot::channel();
    *deps.held.lock().unwrap() = Some(held);
    let lease = VirtualDisplayLease::new(deps.clone());
    let request = tokio::spawn({
        let lease = lease.clone();
        async move { lease.turn_on().await }
    });
    for _ in 0..5 {
        tokio::task::yield_now().await;
    }
    assert_eq!(*deps.runs.lock().unwrap(), ["DisplayOn"], "the helper is being asked");
    request.abort();
    assert!(request.await.unwrap_err().is_cancelled());
    let _ = answer.send(HelperRunResult { ok: true, message: "The virtual display is on.".into(), pending: false });
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    assert!(deps.read_marker(), "the display the helper turned on is recorded as PPM's");
    assert_eq!(deps.pending_timers(), [IDLE_MS]);
    deps.script(true, "The virtual display is off.");
    deps.fire(IDLE_MS).await;
    assert_eq!(*deps.runs.lock().unwrap(), ["DisplayOn", "DisplayOff"]);
    assert!(!deps.read_marker());
}

/// The same for the checklist's Reattach and the Confirm button: the run outlives the request, so a
/// task still running when the wait ends is watched for its answer.
#[tokio::test]
async fn a_helper_run_whose_request_is_dropped_mid_wait_keeps_watching_for_the_answer() {
    let (win, svc) = service();
    mark_installed(&win, &svc, FAKE_SID, Some(HELPER_VERSION));
    let started = Arc::new(Mutex::new(None::<i64>));
    let s2 = started.clone();
    win.on_task_run(move |w, _| *s2.lock().unwrap() = Some(w.now()));
    let request = tokio::spawn({
        let svc = svc.clone();
        async move { svc.run_action("Reattach").await }
    });
    for _ in 0..5 {
        tokio::task::yield_now().await;
    }
    assert_eq!(runs(&win).len(), 1, "the task was started");
    request.abort();
    assert!(request.await.unwrap_err().is_cancelled());
    // The answer wait runs out on the pretend clock and the late watch takes over; a run dropped
    // with the request moves the clock no further.
    let past_wait = started.lock().unwrap().unwrap() + ANSWER_WAIT_MS + 1000;
    for _ in 0..1000 {
        if win.now() >= past_wait {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert!(win.now() >= past_wait, "the run kept waiting for the helper after the request was dropped");
    win.set_file(&svc.paths().last_run, &json!({ "action": "Reattach", "ok": true, "message": "Reattached.", "at": win.iso_now() }).to_string());
    assert_eq!(svc.late_answer("Reattach").await, Some(HelperRunResult { ok: true, message: "Reattached.".into(), pending: false }));
}

#[tokio::test]
async fn a_real_timer_forgets_itself_once_it_has_fired() {
    let (_, svc) = service();
    let deps = super::lease::RealLeaseDeps::new(svc);
    let (fired, rx) = tokio::sync::oneshot::channel::<()>();
    deps.set_timer(7, Box::new(move || { let _ = fired.send(()); }), 5);
    deps.set_timer(8, Box::new(|| {}), 60_000);
    assert_eq!(deps.live_timers(), 2);
    rx.await.unwrap();
    assert_eq!(deps.live_timers(), 1, "only the timer still waiting is kept");
    deps.clear_timer(8);
    assert_eq!(deps.live_timers(), 0);
}

#[tokio::test]
async fn turned_on_with_no_session_following_goes_off_after_the_idle_wait() {
    let deps = ServiceLeaseDeps::scripted();
    let lease = VirtualDisplayLease::new(deps.clone());
    deps.script(true, "The virtual display is on.");
    lease.turn_on().await;
    assert_eq!(deps.pending_timers(), [IDLE_MS]);
    deps.script(true, "The virtual display is off.");
    deps.fire(IDLE_MS).await;
    assert_eq!(*deps.runs.lock().unwrap(), ["DisplayOn", "DisplayOff"]);
    assert!(!deps.read_marker());
}

#[tokio::test]
async fn stays_on_while_any_session_runs_and_goes_off_a_grace_period_after_the_last() {
    let deps = ServiceLeaseDeps::scripted();
    let lease = VirtualDisplayLease::new(deps.clone());
    deps.script(true, "on");
    lease.turn_on().await;
    lease.acquire();
    lease.acquire();
    assert!(deps.pending_timers().is_empty(), "a session cancels the idle clock");
    lease.release();
    assert!(deps.pending_timers().is_empty(), "one session still runs");
    lease.release();
    assert_eq!(deps.pending_timers(), [GRACE_MS]);
    // A session starting during the grace period keeps it on.
    lease.acquire();
    assert!(deps.pending_timers().is_empty());
    lease.release();
    deps.script(true, "off");
    deps.fire(GRACE_MS).await;
    assert_eq!(*deps.runs.lock().unwrap(), ["DisplayOn", "DisplayOff"]);
}

#[tokio::test]
async fn never_turns_off_a_display_ppm_did_not_turn_on() {
    let deps = ServiceLeaseDeps::scripted();
    let lease = VirtualDisplayLease::new(deps.clone());
    lease.acquire();
    lease.release();
    assert!(deps.pending_timers().is_empty());
    lease.sweep_on_startup().await;
    assert!(deps.runs.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_display_on_that_fails_records_nothing() {
    let deps = ServiceLeaseDeps::scripted();
    let lease = VirtualDisplayLease::new(deps.clone());
    deps.script(false, "The virtual display driver is not installed.");
    assert!(!lease.turn_on().await.ok);
    assert!(!deps.read_marker());
    assert!(deps.pending_timers().is_empty());
}

#[tokio::test]
async fn keeps_the_marker_when_the_helper_keeps_it_on_and_asks_again_later() {
    let deps = ServiceLeaseDeps::scripted();
    let lease = VirtualDisplayLease::new(deps.clone());
    deps.script(true, "on");
    lease.turn_on().await;
    deps.script(false, KEPT_ON_MESSAGE);
    deps.fire(IDLE_MS).await;
    assert!(deps.read_marker());
    assert_eq!(deps.pending_timers(), [RETRY_MS]);
    // A session starting while a retry is pending cancels it.
    lease.acquire();
    assert!(deps.pending_timers().is_empty());
}

#[tokio::test]
async fn turns_off_at_startup_a_display_a_previous_run_left_on() {
    let deps = ServiceLeaseDeps::scripted();
    deps.write_marker(true);
    let lease = VirtualDisplayLease::new(deps.clone());
    deps.script(true, "off");
    lease.sweep_on_startup().await;
    assert_eq!(*deps.runs.lock().unwrap(), ["DisplayOff"]);
    assert!(!deps.read_marker());
}

// --- The safety net, read from the state files -------------------------------------------------------

#[tokio::test]
async fn rescue_state_and_notice_are_file_reads_only() {
    let (win, svc) = service();
    assert_eq!((svc.rescue_state(), svc.rescue_notice()), (Value::Null, Value::Null));
    let rescue = format!("{}\\rescue.json", svc.paths().state_dir);
    win.set_file(&rescue, &json!({ "action": "Reattach", "armedMs": 1000, "deadlineMs": 301_000 }).to_string());
    assert_eq!(svc.rescue_state(), json!({ "action": "Reattach", "armedMs": 1000, "deadlineMs": 301_000 }));
    win.set_file(&rescue, &json!({ "action": "Reattach", "deadlineMs": "soon" }).to_string());
    assert_eq!(svc.rescue_state(), Value::Null);
    let at = win.iso_now();
    let msg = "Safety net ran: Reattach was not confirmed in time. Turned the virtual display on for the session at this PC.";
    win.set_file(&svc.paths().last_run, &json!({ "action": "Rescue", "ok": true, "at": at, "message": msg }).to_string());
    assert_eq!(svc.rescue_notice(), json!({ "at": at, "outcome": "display-on" }));
    win.set_file(&svc.paths().last_run, &json!({ "action": "DisplayOff", "ok": true, "at": at, "message": "The virtual display is off." }).to_string());
    assert_eq!(svc.rescue_notice(), Value::Null);
    assert!(win.calls().is_empty(), "polled every few seconds: never a process");
}

#[tokio::test]
async fn the_monitor_count_runs_the_helpers_own_definition_caches_and_answers_none_on_failure() {
    let (win, svc) = service();
    *win.powershell_answer.lock().unwrap() = super::system::CommandResult { code: Some(0), stdout: "WARNING: x\r\n2\r\n".into(), stderr: String::new() };
    assert_eq!(svc.hardware_monitor_count().await, Some(2));
    let calls = powershell_calls(&win);
    assert_eq!(calls.len(), 1);
    assert_eq!(super::system::fake::decode(calls[0].last().unwrap()), hardware_monitor_query());
    assert_eq!(svc.hardware_monitor_count().await, Some(2));
    assert_eq!(powershell_calls(&win).len(), 1, "cached");
    use super::monitor_count::parse_count;
    assert_eq!(parse_count(Some(1), "2"), None);
    assert_eq!(parse_count(Some(0), "no"), None);
    assert_eq!(parse_count(Some(0), "-1"), None);
    assert_eq!(parse_count(Some(0), " 0\n"), Some(0));
    assert_eq!(parse_count(Some(0), "3abc"), Some(3));
}

#[test]
fn win_join_collapses_separators_like_path_win32() {
    assert_eq!(win_join(&["C:\\Windows\\", "System32", "x.exe"]), "C:\\Windows\\System32\\x.exe");
    assert_eq!(win_join(&["C:/Program Files", "PPM"]), "C:\\Program Files\\PPM");
}

#[test]
fn parse_json_tolerates_a_bom_and_half_written_files() {
    assert_eq!(parse_json(Some("\u{feff}{\"a\":1}")), Some(json!({ "a": 1 })));
    assert_eq!(parse_json(Some("{\"a\":")), None);
    assert_eq!(parse_json(None), None);
    assert_eq!(parse_json(Some("")), None);
}

#[allow(dead_code)]
fn _system_is_object_safe(_: &dyn HelperSystem) {}

// --- The checklist's host actions reach the helper (`runHostAction`) ---------------------------------

#[tokio::test]
async fn the_checklist_buttons_run_the_helper_and_the_lease() {
    use super::super::host::{run_host_action, WIN_DISPLAY_ID, WIN_SESSION_ID};
    let (win, svc) = service();
    mark_installed(&win, &svc, FAKE_SID, Some(HELPER_VERSION));
    answer(&win, svc.paths().last_run, true, "Done by the helper.");
    let deps = ServiceLeaseDeps::over(svc.clone());
    let lease = VirtualDisplayLease::new(deps.clone());
    let r = run_host_action(WIN_SESSION_ID, "reattach", &svc, &lease).await;
    assert_eq!(r, Some(json!({ "ok": true, "message": "Done by the helper." })));
    let r = run_host_action(WIN_DISPLAY_ID, "display-on", &svc, &lease).await;
    assert_eq!(r, Some(json!({ "ok": true, "message": "Done by the helper." })));
    assert_eq!(runs(&win).iter().map(|c| c[3].clone()).collect::<Vec<_>>(), ["\\PPM-RemoteDesktop\\Reattach", "\\PPM-RemoteDesktop\\DisplayOn"]);
    assert!(deps.read_marker(), "display-on goes through the lease, which records PPM turned it on");
    // The other pairings are not helper actions.
    assert_eq!(run_host_action(WIN_SESSION_ID, "display-on", &svc, &lease).await, None);
}
