//! The service process (session 0, LocalSystem). Refuses to start once expired; otherwise runs
//! the control pipe, the worker supervisor and the network listener until the first of: the
//! 15-minute deadline, `off` on the pipe, `sc stop`, a lockout, or a fatal error.
//!
//! Start type, recovery and every other piece of service configuration are the installer's: the
//! service never changes its own configuration.

use super::hub::Hub;
use super::log;
use super::net::{self, NetConfig};
use super::pipes::{self, SDDL_CONTROL};
use super::viewer::ViewerContext;
use super::worker_link;
use crate::auth::AuthGate;
use crate::config::{InstallPaths, SpikeConfig, CONTROL_PIPE, SERVICE_NAME};
use crate::expiry::{run_deadline, unix_now};
use crate::lifecycle::{run_until_stopped, StopReason, StopSignal};
use crate::path_lockout::Lockouts;
use crate::protocol::CaptureMethod;
use std::ffi::OsString;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows_service::service::{ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus, ServiceType};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::{define_windows_service, service_dispatcher};

define_windows_service!(ffi_service_main, service_main);

/// Called by `main` for `ppm-console-host-spike.exe service` (the SCM's command line).
pub fn dispatch() -> Result<(), String> {
    service_dispatcher::start(SERVICE_NAME, ffi_service_main).map_err(|e| format!("service dispatcher: {e}"))
}

fn status(state: ServiceState, accept: ServiceControlAccept, code: u32) -> ServiceStatus {
    ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: state,
        controls_accepted: accept,
        exit_code: ServiceExitCode::Win32(code),
        checkpoint: 0,
        wait_hint: Duration::from_secs(10),
        process_id: None,
    }
}

fn service_main(_args: Vec<OsString>) {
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
    let reason = run(&signal);
    let code = if matches!(reason, StopReason::Fatal(_)) { 1 } else { 0 };
    let _ = handle.set_service_status(status(ServiceState::StopPending, ServiceControlAccept::empty(), 0));
    let _ = handle.set_service_status(status(ServiceState::Stopped, ServiceControlAccept::empty(), code));
}

/// The whole run. Returns why it ended.
pub fn run(signal: &StopSignal) -> StopReason {
    let exe = std::env::current_exe().unwrap_or_default();
    let paths = InstallPaths::from_exe(&exe);
    log::init(&paths.log_dir());
    let cfg = match SpikeConfig::load(&paths.config()) {
        Ok(c) => c,
        Err(e) => return stop(signal, StopReason::Fatal(e)),
    };
    let deadline = match run_deadline(unix_now(), &cfg) {
        Ok(d) => d,
        Err(refusal) => {
            log::line(&format!("refusing to start: {refusal}"));
            return stop(signal, StopReason::Fatal(refusal.to_string()));
        }
    };
    let auth = match AuthGate::new(&cfg.code_sha256) {
        Ok(a) => a,
        Err(e) => return stop(signal, StopReason::Fatal(e)),
    };
    match deadline {
        Some(d) => log::line(&format!(
            "started v{} (test install); this run ends at {d} (in {} s); install expires at {}",
            env!("CARGO_PKG_VERSION"),
            d.saturating_sub(unix_now()),
            cfg.expires_at
        )),
        None => log::line(&format!("started v{} (real install: no expiry, no run limit)", env!("CARGO_PKG_VERSION"))),
    }

    // No kill switch, no run: the control pipe must exist before anything else starts.
    let control = match pipes::bind_control(CONTROL_PIPE, SDDL_CONTROL) {
        Ok(p) => p,
        Err(e) => return stop(signal, StopReason::Fatal(format!("control pipe: {e}"))),
    };
    let s = signal.clone();
    std::thread::spawn(move || pipes::serve_control(control, CONTROL_PIPE, SDDL_CONTROL, s, log::line));

    let method = if cfg.capture == "dxgi" { CaptureMethod::Dxgi } else { CaptureMethod::Gdi };
    let hub = Hub::new(method);
    let (h, s, e) = (hub.clone(), signal.clone(), exe.clone());
    let supervisor = std::thread::spawn(move || worker_link::supervise(e, h, s));

    // 0 tells the viewer page there is no end; a real install has neither limit.
    let expires_at = if deadline.is_some() { cfg.expires_at } else { 0 };
    let lockout_file = paths.lockout_file();
    let lockouts = Lockouts::load(&lockout_file);
    let ctx = Arc::new(ViewerContext {
        auth,
        lockouts: Mutex::new(lockouts),
        lockout_file,
        run_ends_at: deadline.unwrap_or(0),
        expires_at,
    });
    let (h, s) = (hub.clone(), signal.clone());
    let port = cfg.port;
    std::thread::spawn(move || net::serve(NetConfig { port, ctx }, h, s));

    // Measured on the monotonic clock: a wall-clock step cannot lengthen the run.
    let run_for = deadline.map(|d| Duration::from_secs(d.saturating_sub(unix_now())));
    let reason = run_until_stopped(signal, run_for);
    log::line(&format!("stopping: {reason:?}"));
    let _ = supervisor.join();
    // Give the viewer thread a moment to send its goodbye before the process ends.
    std::thread::sleep(Duration::from_millis(300));
    log::line("stopped");
    reason
}

fn stop(signal: &StopSignal, reason: StopReason) -> StopReason {
    if let StopReason::Fatal(e) = &reason {
        log::line(&format!("cannot run: {e}"));
    }
    signal.request(reason.clone());
    reason
}
