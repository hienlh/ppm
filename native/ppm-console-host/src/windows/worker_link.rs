//! Service side of the worker: keeps exactly one worker running in whichever session Windows has
//! on the console, connects to it over two SYSTEM-only pipes, and feeds what it reports into the
//! [`Hub`]. Follows session changes; never causes them.

use super::hub::Hub;
use super::log;
use super::pipes::{create_server, open_client, wait_for_client, Direction, SDDL_SYSTEM_ONLY};
use super::session::{console_session, spawn_worker, Worker};
use crate::lifecycle::{StopReason, StopSignal};
use crate::protocol::ServerMsg;
use crate::video_feed::VideoUnit;
use crate::wire::{self, WorkerReport, KIND_AUDIO, KIND_FRAME, KIND_REPORT};
use std::fs::File;
use std::os::windows::io::AsRawHandle;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Pipes::GetNamedPipeClientProcessId;

/// A worker that keeps dying is not restarted forever within one run.
const MAX_SPAWNS_PER_RUN: u32 = 40;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

fn nonce() -> String {
    let mut bytes = [0u8; 16];
    let _ = getrandom::getrandom(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn client_pid(pipe: &File) -> Option<u32> {
    let mut pid = 0u32;
    unsafe { GetNamedPipeClientProcessId(HANDLE(pipe.as_raw_handle()), &mut pid).ok()? };
    Some(pid)
}

/// Start a worker in `session` and connect to it. The pipes are created before the worker starts
/// (first instance, SYSTEM only), and each must be opened by that worker's own process id.
fn start(session: u32, exe: &PathBuf) -> Result<(Worker, File, File), String> {
    let base = format!(r"\\.\pipe\ppm-console-host-worker-{}", nonce());
    let (up_name, down_name) = (format!("{base}-up"), format!("{base}-down"));
    let up = create_server(&up_name, SDDL_SYSTEM_ONLY, Direction::Inbound, true, 1).map_err(|e| format!("up pipe: {e}"))?;
    let down = create_server(&down_name, SDDL_SYSTEM_ONLY, Direction::Outbound, true, 1).map_err(|e| format!("down pipe: {e}"))?;
    let worker = spawn_worker(session, exe, &[up_name.clone(), down_name.clone()])?;

    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let ok = wait_for_client(&up).and_then(|_| wait_for_client(&down));
        let _ = tx.send(ok.map(|_| (up, down)));
    });
    match rx.recv_timeout(CONNECT_TIMEOUT) {
        Ok(Ok((up, down))) => {
            let (a, b) = (client_pid(&up), client_pid(&down));
            if a != Some(worker.pid) || b != Some(worker.pid) {
                worker.terminate();
                return Err(format!("pipe client is not the worker (worker {}, clients {a:?}/{b:?})", worker.pid));
            }
            Ok((worker, up, down))
        }
        Ok(Err(e)) => {
            worker.terminate();
            Err(format!("worker pipe: {e}"))
        }
        Err(_) => {
            worker.terminate();
            // Complete our own pending connects so the waiting thread ends.
            let _ = open_client(&up_name, Direction::Inbound);
            let _ = open_client(&down_name, Direction::Outbound);
            Err("worker did not connect within 10 s".into())
        }
    }
}

fn read_reports(mut up: File, hub: Hub, generation: u64) {
    while let Ok((kind, payload)) = wire::read_message(&mut up) {
        match kind {
            KIND_FRAME => match VideoUnit::from_wire(payload) {
                Ok(unit) => hub.push_video(generation, unit),
                Err(e) => log::line(&format!("worker sent an unreadable picture: {e}")),
            },
            KIND_AUDIO => hub.push_audio(generation, payload),
            KIND_REPORT => match serde_json::from_slice::<WorkerReport>(&payload) {
                Ok(WorkerReport::Surface { kind, desktop, detail, instance }) => {
                    log::line(&format!(
                        "surface {} desktop={} detail={}",
                        kind.as_str(),
                        desktop.as_deref().unwrap_or("?"),
                        detail.as_deref().unwrap_or("-")
                    ));
                    hub.set_surface(generation, kind, desktop, instance);
                }
                Ok(WorkerReport::Capture { method, width, height, error }) => {
                    log::line(&format!("capture {method:?} {width}x{height} error={}", error.as_deref().unwrap_or("-")));
                    hub.set_capture(generation, ServerMsg::Capture { method, width, height, error });
                }
                Ok(WorkerReport::Log { line }) => log::line(&format!("worker: {line}")),
                Ok(WorkerReport::Refused { target, image }) => hub.note_refused(generation, target, image),
                Ok(WorkerReport::Displays { displays, selected }) => {
                    log::line(&format!("displays: {} (capturing {})", displays.iter().map(|d| format!("{} {}x{}", d.id, d.width, d.height)).collect::<Vec<_>>().join(", "), selected.as_deref().unwrap_or("the whole screen")));
                    hub.set_displays(generation, displays, selected);
                }
                Ok(WorkerReport::Clipboard { text }) => hub.set_clipboard_reply(generation, text),
                Ok(WorkerReport::Privacy { on }) => {
                    log::line(&format!("privacy mode is {}", if on { "on" } else { "off" }));
                    hub.set_privacy(generation, on);
                }
                Ok(WorkerReport::Encoder { name }) => {
                    log::line(&format!("encoder: {name}"));
                    hub.set_encoder(generation, name);
                }
                Err(e) => log::line(&format!("worker sent an unreadable report: {e}")),
            },
            _ => {}
        }
    }
}

/// Run until stopped. Ends the worker (exactly the process it started) on the way out.
pub fn supervise(exe: PathBuf, hub: Hub, signal: StopSignal) {
    let mut current: Option<Worker> = None;
    let mut spawns = 0u32;
    while !signal.is_stopped() {
        let session = console_session();
        if let Some(w) = &current {
            if Some(w.session) != session || !w.is_running() {
                log::line(&format!("worker {} (session {}) replaced; console session now {session:?}", w.pid, w.session));
                w.terminate();
                current = None;
                hub.detach_worker();
            }
        }
        if current.is_none() {
            if let Some(session) = session {
                if spawns >= MAX_SPAWNS_PER_RUN {
                    signal.request(StopReason::Fatal("worker keeps failing".into()));
                    break;
                }
                spawns += 1;
                match start(session, &exe) {
                    Ok((worker, up, down)) => {
                        log::line(&format!("worker {} started in console session {session}", worker.pid));
                        let generation = hub.attach_worker(down);
                        let hub2 = hub.clone();
                        std::thread::spawn(move || read_reports(up, hub2, generation));
                        current = Some(worker);
                    }
                    Err(e) => {
                        log::line(&format!("worker start failed: {e}"));
                        signal.wait(Duration::from_secs(2));
                        continue;
                    }
                }
            }
        }
        signal.wait(Duration::from_millis(500));
    }
    if let Some(w) = current {
        // A console a reclaim unlocked is locked while the worker can still do it.
        super::reclaim_lock::lock_before_stop(&hub, &log::line);
        w.terminate();
        log::line(&format!("worker {} ended", w.pid));
    }
    hub.detach_worker();
}
