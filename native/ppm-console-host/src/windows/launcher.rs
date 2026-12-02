//! The launcher: the program the SCM runs as the service (security design D15). It never changes
//! itself; it starts `<program folder>\core\<version>\ppm-console-host.exe launched` and decides from
//! how each run ends (`launcher_state`) whether to start it again, switch to a staged core, go back
//! to the previous one, or stop. This is the one place outside the worker launch that starts a
//! program, and the only program it starts is an installed core, from the admin-only program folder.

use super::log;
use super::pipes;
use crate::config::{InstallPaths, CONTROL_PIPE, SERVICE_NAME};
use crate::launcher_state::{LauncherState, Next, RunEnd};
use crate::lifecycle::{StopReason, StopSignal};
use crate::signed_package::compare_versions;
use crate::staging::CORE_EXE;
use std::ffi::OsString;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};
use windows_service::service::{ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus, ServiceType};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::{define_windows_service, service_dispatcher};

/// How long a core has to end after `off` before it is ended by force.
const STOP_GRACE: Duration = Duration::from_secs(20);
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

define_windows_service!(ffi_launcher_main, launcher_main);

pub fn dispatch() -> Result<(), String> {
    service_dispatcher::start(SERVICE_NAME, ffi_launcher_main).map_err(|e| format!("service dispatcher: {e}"))
}

fn status(state: ServiceState, accept: ServiceControlAccept, code: u32) -> ServiceStatus {
    ServiceStatus { service_type: ServiceType::OWN_PROCESS, current_state: state, controls_accepted: accept, exit_code: ServiceExitCode::Win32(code), checkpoint: 0, wait_hint: Duration::from_secs(30), process_id: None }
}

fn launcher_main(_args: Vec<OsString>) {
    let signal = StopSignal::new();
    let s = signal.clone();
    let handler = move |control| match control {
        ServiceControl::Stop | ServiceControl::Shutdown | ServiceControl::Preshutdown => {
            s.request(StopReason::ServiceStop);
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    };
    let Ok(handle) = service_control_handler::register(SERVICE_NAME, handler) else { return };
    let _ = handle.set_service_status(status(ServiceState::Running, ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN, 0));
    let paths = InstallPaths::installed();
    log::init(&paths.log_dir());
    let program_dir = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)).unwrap_or_default();
    let code = run_in(&program_dir, &paths.state_file("launcher.json"), &signal, &|| {
        let _ = pipes::send_off(CONTROL_PIPE);
    });
    let _ = handle.set_service_status(status(ServiceState::StopPending, ServiceControlAccept::empty(), 0));
    let _ = handle.set_service_status(status(ServiceState::Stopped, ServiceControlAccept::empty(), code));
}

/// The installed core of `version`; `None` for anything that is not a plain version (the state file
/// is admin-only, but a version still never becomes a path that leaves `core\`).
pub fn core_exe(program_dir: &Path, version: &str) -> Option<PathBuf> {
    compare_versions(version, "0.0.0")?;
    Some(program_dir.join("core").join(version).join(CORE_EXE))
}

fn start_core(exe: &Path) -> std::io::Result<Child> {
    std::process::Command::new(exe).arg("launched").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).creation_flags(CREATE_NO_WINDOW).spawn()
}

/// Waits for the core to end; on a stop request asks it to stop (`stop_core`) and ends it by force
/// after [`STOP_GRACE`].
fn wait_core(child: &mut Child, started: Instant, signal: &StopSignal, stop_core: &dyn Fn()) -> RunEnd {
    loop {
        if let Ok(Some(st)) = child.try_wait() {
            return RunEnd::from_exit(st.code(), started.elapsed().as_secs());
        }
        if signal.wait(Duration::from_millis(250)) {
            stop_core();
            let until = Instant::now() + STOP_GRACE;
            while Instant::now() < until {
                if let Ok(Some(_)) = child.try_wait() {
                    return RunEnd::Clean;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            log::line("launcher: the core did not stop within 20 s; ending it");
            let _ = child.kill();
            let _ = child.wait();
            return RunEnd::Clean;
        }
    }
}

/// The launcher's whole run. Returns the service exit code (0 clean, 1 nothing left to try).
pub fn run_in(program_dir: &Path, state_file: &Path, signal: &StopSignal, stop_core: &dyn Fn()) -> u32 {
    let mut state = match LauncherState::load(state_file) {
        Ok(s) => s,
        Err(e) => {
            log::line(&format!("launcher: cannot run: {e}"));
            return 1;
        }
    };
    let mut next = state.on_service_start();
    let _ = state.save(state_file);
    loop {
        let version = match next {
            Next::Stop => return 0,
            Next::Fail(why) => {
                log::line(&format!("launcher: stopping: {why}"));
                return 1;
            }
            Next::Start(v) => v,
        };
        let end = match core_exe(program_dir, &version) {
            None => {
                log::line(&format!("launcher: {version:?} is not a version"));
                RunEnd::NotStarted
            }
            Some(exe) => {
                log::line(&format!("launcher: starting core {version}"));
                let started = Instant::now();
                match start_core(&exe) {
                    Ok(mut child) => wait_core(&mut child, started, signal, stop_core),
                    Err(e) => {
                        log::line(&format!("launcher: core {version} did not start: {e}"));
                        RunEnd::NotStarted
                    }
                }
            }
        };
        if signal.is_stopped() {
            return 0;
        }
        // The core may have staged a newer core while it ran: decide on the file as it is now.
        if let Ok(fresh) = LauncherState::load(state_file) {
            state = fresh;
        }
        next = state.on_run_end(end);
        let _ = state.save(state_file);
        log::line(&format!("launcher: core {version} ended ({end:?}); next {next:?}"));
        if matches!(end, RunEnd::Failed { .. } | RunEnd::NotStarted) && matches!(next, Next::Start(_)) {
            // A little longer each time, and never past a stop request.
            if signal.wait(Duration::from_secs(2 * state.failures.max(1) as u64)) {
                return 0;
            }
        }
    }
}
