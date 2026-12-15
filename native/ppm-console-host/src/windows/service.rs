//! The service process (session 0, LocalSystem). Refuses to start once expired; otherwise runs
//! the control pipe, the worker supervisor and the network listener until the first of: the
//! 15-minute deadline, `off` on the pipe, `sc stop`, a lockout, or a fatal error.
//!
//! Start type, recovery and every other piece of service configuration are the installer's: the
//! service never changes its own configuration.

use super::hub::Hub;
use super::log;
use super::net::{self, NetConfig};
use super::admin_pipe;
use super::pipes::{self, SDDL_CONTROL};
use super::reclaim_lock;
use super::relay_pipe;
use super::tunnel_files::TunnelFiles;
use super::tunnel_listener;
use super::worker_link;
use crate::config::{Codec, InstallPaths, Mode, SpikeConfig, CONTROL_PIPE, SERVICE_NAME};
use crate::control_api;
use crate::control_api::StageKind;
use crate::signed_package::{release_keys, verify, Folder};
use crate::staging::{CoreStaging, UiStaging, CORE_PACKAGE};
use crate::ui_package::{UiPackage, UiSlot};
use crate::credential_store::{load_or_create_static_key, CredentialStore};
use crate::expiry::{run_deadline, unix_now, unix_now_ms};
use crate::gatekeeper::{Gatekeeper, StateFiles};
use crate::handshake_server::{ServiceIdentity, TunnelDoor};
use crate::lifecycle::{run_until_stopped, StopReason, StopSignal};
use crate::path_lockout::Lockouts;
use crate::protocol::CaptureMethod;
use std::ffi::OsString;
use std::sync::{Arc, RwLock};
use std::time::Duration;
use windows_service::service::{ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus, ServiceType};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::{define_windows_service, service_dispatcher};

define_windows_service!(ffi_service_main, service_main);

/// Called by `main` for `ppm-console-host.exe service` (the SCM's command line).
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
    let reason = run(&signal, false);
    let code = if matches!(reason, StopReason::Fatal(_)) { 1 } else { 0 };
    let _ = handle.set_service_status(status(ServiceState::StopPending, ServiceControlAccept::empty(), 0));
    let _ = handle.set_service_status(status(ServiceState::Stopped, ServiceControlAccept::empty(), code));
}

/// `ppm-console-host.exe launched`: the run under the launcher (`core\<version>\` layout). The exit
/// code tells the launcher what happened: 0 clean, `EXIT_UPDATE` a staged core is waiting, 1 failed.
pub fn run_launched() -> i32 {
    match run(&StopSignal::new(), true) {
        StopReason::Fatal(_) => 1,
        StopReason::Update => crate::launcher_state::EXIT_UPDATE,
        _ => 0,
    }
}

/// The whole run. `launched`: started by the launcher from `core\<version>\` rather than registered
/// with the SCM directly. Returns why it ended.
pub fn run(signal: &StopSignal, launched: bool) -> StopReason {
    let exe = std::env::current_exe().unwrap_or_default();
    let paths = InstallPaths::installed();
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
    // Passkeys, the static key and the launcher's state live here: a folder anyone but SYSTEM and
    // Administrators made or may change is not trusted with them, and every door stays closed.
    if let Err(e) = super::folder_trust::check_data_dir(&paths.dir) {
        return stop(signal, StopReason::Fatal(format!("the data folder cannot be trusted: {e}")));
    }
    let gate = match build_gatekeeper(&paths, cfg.relay) {
        Ok(g) => Arc::new(g),
        Err(e) => return stop(signal, StopReason::Fatal(e)),
    };
    // The tunnel door, if an administrator set one up. Files that fail their checks keep it closed.
    let tunnel_files = Arc::new(TunnelFiles::installed(&paths));
    match tunnel_files.load() {
        Ok(Some(s)) => {
            log::line(&format!("tunnel door: {} with {}", s.hostname, if s.full { "full rights" } else { "the signed-in user's rights" }));
            let origin = s.origin();
            gate.load_tunnel(Some(TunnelDoor { rp_id: s.hostname, origin, full: s.full, ppm_origins: s.ppm_origins }));
        }
        Ok(None) => {}
        Err(e) => log::line(&format!("tunnel door closed: {e}")),
    }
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
    // The viewer page, next to the program (only administrators can change that folder): a signed
    // package staged with `stage-ui` if there is one that still checks out, else the installer's
    // `ui\`. Checked now and served from memory; without one the direct port serves no page.
    // Launched: the exe is <program folder>\core\<version>\ppm-console-host.exe.
    let program_dir = if launched { exe.parent().and_then(|d| d.parent()).and_then(|d| d.parent()) } else { exe.parent() }.map(std::path::Path::to_path_buf).unwrap_or_default();
    let staging = Arc::new(UiStaging { program_dir: program_dir.clone(), versions_file: paths.state_file("versions.json") });
    let core_staging = launched.then(|| Arc::new(CoreStaging { program_dir: program_dir.clone(), versions_file: paths.state_file("versions.json"), launcher_file: paths.state_file("launcher.json") }));
    let ui = Arc::new(RwLock::new(load_ui(&staging, &program_dir.join("ui")).map(Arc::new)));
    let s = signal.clone();
    let answer = control_answers(gate.clone(), cfg.clone(), deadline, ui.clone());
    let stage = stage_handler(staging, core_staging, ui.clone(), signal.clone());
    std::thread::spawn(move || pipes::serve_control(control, CONTROL_PIPE, SDDL_CONTROL, s, answer, stage, log::line));

    let method = if cfg.capture == "dxgi" { CaptureMethod::Dxgi } else { CaptureMethod::Gdi };
    let jpeg_only = cfg.codec == Codec::Jpeg;
    if jpeg_only {
        log::line("codec: JPEG only (config.json)");
    }
    let hub = Hub::new(method, jpeg_only);
    let (h, s, e) = (hub.clone(), signal.clone(), exe.clone());
    let supervisor = std::thread::spawn(move || worker_link::supervise(e, h, s));
    // The last run ended with a console a reclaim unlocked and no lock seen since (a crash or an
    // update in between): lock it now, without waiting for anyone to leave.
    if let Some(session) = reclaim_lock::init(paths.state_file("reclaim-lock-owed"), &log::line) {
        log::line("the last run left the console a reclaim unlocked: locking it");
        let s = signal.clone();
        reclaim_lock::start_lock_watch(session, gate.clone(), Arc::new(hub.clone()), Arc::new(unix_now_ms), Arc::new(move || s.is_stopped()), Arc::new(|l: &str| log::line(l)), Duration::ZERO);
    }

    if cfg.relay {
        let (g, h, s) = (gate.clone(), hub.clone(), signal.clone());
        std::thread::spawn(move || {
            relay_pipe::serve(relay_pipe::RelayPipeConfig::installed(), g, Arc::new(h), Arc::new(unix_now_ms), Arc::new(move || s.is_stopped()), Arc::new(|l: &str| log::line(l)))
        });
    } else {
        log::line("the relay through PPM is off in config.json");
    }
    let g = gate.clone();
    let t = tunnel_files.clone();
    std::thread::spawn(move || admin_pipe::serve(admin_pipe::ADMIN_PIPE, admin_pipe::SDDL_ADMIN, g, Some(t), Arc::new(|l: &str| log::line(l))));
    let (h, s, g) = (hub.clone(), signal.clone(), gate.clone());
    let port = cfg.port;
    let ui = ui.clone();
    let (tg, tui, th, ts, tf) = (gate.clone(), ui.clone(), hub.clone(), signal.clone(), tunnel_files.clone());
    let cloudflared = program_dir.join("cloudflared").join("cloudflared.exe");
    std::thread::spawn(move || net::serve(NetConfig { port, gate: g, ui }, h, s));
    std::thread::spawn(move || tunnel_listener::serve(tunnel_listener::TunnelDoorConfig { files: tf, cloudflared, gate: tg, ui: tui }, th, ts));
    let (g, s) = (gate.clone(), signal.clone());
    std::thread::spawn(move || {
        // A dropped session waits a minute for its resume; after that it is forgotten.
        while !s.wait(Duration::from_secs(10)) {
            g.sweep(unix_now_ms());
        }
    });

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

fn load_ui(staging: &UiStaging, installed_dir: &std::path::Path) -> Option<UiPackage> {
    match release_keys().and_then(|keys| staging.load_current(&keys, control_api::PROTOCOL_VERSION)) {
        Ok(Some(p)) => {
            log::line(&format!("viewer page {} (staged, signature checked)", p.version));
            return Some(p);
        }
        Ok(None) => {}
        Err(e) => log::line(&format!("staged viewer page not used: {e}")),
    }
    match UiPackage::load(installed_dir, control_api::PROTOCOL_VERSION) {
        Ok(p) => {
            log::line(&format!("viewer page {} from {}", p.version, installed_dir.display()));
            Some(p)
        }
        Err(e) => {
            log::line(&format!("no viewer page ({}): {e}", installed_dir.display()));
            None
        }
    }
}

/// `stage-ui` / `stage-core` from the control pipe. The folder is read and checked as the user
/// who asked (impersonated, so it can only name files that user can read anyway); the checked
/// bytes are then installed as the service.
fn stage_handler(staging: Arc<UiStaging>, core_staging: Option<Arc<CoreStaging>>, ui: UiSlot, signal: StopSignal) -> pipes::ControlStage {
    Arc::new(move |pipe: &std::fs::File, kind: StageKind, dir: &str| {
        let fail = |e: String| {
            log::line(&format!("stage refused: {e}"));
            serde_json::json!({"ok": false, "error": e}).to_string()
        };
        let keys = match release_keys() {
            Ok(k) => k,
            Err(e) => return fail(e),
        };
        if kind == StageKind::Core {
            let Some(core) = &core_staging else {
                return fail("stage-core needs the launcher, which this install does not have yet".into());
            };
            let installed = core.installed_version(env!("CARGO_PKG_VERSION"));
            let checked = pipes::as_pipe_client(pipe, || verify(&Folder(std::path::PathBuf::from(dir)), &keys, CORE_PACKAGE, installed.as_deref(), control_api::PROTOCOL_VERSION));
            return match checked {
                Ok(Ok(v)) => match core.install(v) {
                    Ok(version) => {
                        // The launcher starts it once this run has ended, and goes back by itself if it
                        // does not come up.
                        log::line(&format!("core {version} staged; handing over to it"));
                        signal.request(StopReason::Update);
                        serde_json::json!({"ok": true, "kind": "core", "version": version}).to_string()
                    }
                    Err(e) => fail(e),
                },
                Ok(Err(e)) | Err(e) => fail(e),
            };
        }
        let serving = ui.read().unwrap_or_else(|e| e.into_inner()).as_ref().map(|p| p.version.clone());
        let installed = staging.installed_version(serving.as_deref());
        let checked = pipes::as_pipe_client(pipe, || verify(&Folder(std::path::PathBuf::from(dir)), &keys, crate::ui_package::PACKAGE_NAME, installed.as_deref(), control_api::PROTOCOL_VERSION));
        let verified = match checked {
            Ok(Ok(v)) => v,
            Ok(Err(e)) | Err(e) => return fail(e),
        };
        match staging.install(verified) {
            Ok(p) => {
                let version = p.version.clone();
                *ui.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(p));
                log::line(&format!("viewer page {version} staged and now served"));
                serde_json::json!({"ok": true, "kind": "ui", "version": version}).to_string()
            }
            Err(e) => fail(e),
        }
    })
}

/// The control pipe's answers, from the live gatekeeper and this run's configuration.
fn control_answers(gate: Arc<Gatekeeper>, cfg: SpikeConfig, deadline: Option<u64>, ui: UiSlot) -> pipes::ControlAnswer {
    Arc::new(move |line: &str| {
        if let Some(reply) = gate.owner_control(line, unix_now_ms()) {
            return control_api::Answer::Reply(reply);
        }
        control_api::answer(line, || {
            let o = gate.overview(unix_now_ms());
            control_api::Facts {
                core_version: env!("CARGO_PKG_VERSION").into(),
                ui_version: ui.read().unwrap_or_else(|e| e.into_inner()).as_ref().map(|p| p.version.clone()),
                real: cfg.mode == Mode::Real,
                expires_at_ms: (cfg.mode == Mode::Test).then_some(cfg.expires_at * 1000),
                run_ends_at_ms: deadline.map(|d| d * 1000),
                direct_listening: o.direct_origin.is_some(),
                direct_url: o.direct_origin,
                relay_enabled: cfg.relay,
                relay_pipe: relay_pipe::RELAY_PIPE.into(),
                session: o.session,
                locked_direct: o.locked_direct,
                locked_relay: o.locked_relay,
                tunnel: o.tunnel,
                locked_tunnel: o.locked_tunnel,
                passkeys: o.passkeys,
            }
        })
    })
}

/// Passkeys, lockouts and the static key from the state folder (SYSTEM and Administrators only).
fn build_gatekeeper(paths: &InstallPaths, relay: bool) -> Result<Gatekeeper, String> {
    let files = StateFiles { credentials: paths.state_file("credentials.json"), lockouts: paths.lockout_file() };
    let mut credentials = CredentialStore::load(&files.credentials)?;
    // A passkey enrolled on http:// or localhost can only have come from the developer mode run
    // against this folder; the installed service never trusts one.
    let before = credentials.credentials.len();
    credentials.credentials.retain(|c| c.origin.starts_with("https://") && c.rp_id != "localhost");
    if credentials.credentials.len() != before {
        log::line(&format!("ignoring {} developer-mode passkeys in the state folder", before - credentials.credentials.len()));
    }
    let lockouts = Lockouts::load(&files.lockouts);
    let static_key = load_or_create_static_key(&paths.state_file("service-static.key"), |b| getrandom::getrandom(b).expect("system randomness"))?;
    let machine_name = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "this PC".into());
    // The direct name is filled in once Tailscale answers (net::serve); until then only the relay
    // can open a session.
    let identity = ServiceIdentity { static_key, direct_rp_id: String::new(), direct_origin: String::new(), machine_name, core_version: env!("CARGO_PKG_VERSION").into(), relay_enabled: relay, allow_localhost_relay: false, tunnel: None };
    let random = Box::new(|b: &mut [u8]| getrandom::getrandom(b).expect("system randomness"));
    Ok(Gatekeeper::new(identity, credentials, lockouts, Some(files), random))
}

fn stop(signal: &StopSignal, reason: StopReason) -> StopReason {
    if let StopReason::Fatal(e) = &reason {
        log::line(&format!("cannot run: {e}"));
    }
    signal.request(reason.clone());
    reason
}
