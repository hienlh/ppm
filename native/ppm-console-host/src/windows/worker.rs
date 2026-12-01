//! The worker: a SYSTEM process inside the console session. One thread follows the input
//! desktop, works out the surface, captures and sends frames while a signed-in viewer watches a
//! served surface, and injects input. A second thread only reads commands from the service.
//!
//! When the service's pipe closes, the worker exits.

use super::capture::{capture_gdi, virtual_screen, Duplication, Frame};
use super::desktop::DesktopFollower;
use super::input;
use super::pipes::{open_client, Direction};
use super::session::{session_locked, user_signed_in};
use crate::protocol::{Button, CaptureMethod, InputEvent};
use crate::surface::{classify, Observation, SurfaceKind};
use crate::wire::{self, WorkerCommand, WorkerReport, KIND_COMMAND, KIND_FRAME, KIND_REPORT};
use std::fs::File;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;

#[link(name = "user32")]
#[allow(non_snake_case)]
extern "system" {
    fn SetProcessDpiAwarenessContext(value: isize) -> i32;
}

const OBSERVE_EVERY: Duration = Duration::from_millis(250);
const JPEG_QUALITY: u8 = 70;

struct State {
    up: File,
    follower: DesktopFollower,
    session: u32,
    streaming: bool,
    method: CaptureMethod,
    dup: Option<Duplication>,
    surface: SurfaceKind,
    detail: Option<String>,
    last_frame: Vec<u8>,
    last_rect: (i32, i32, u32, u32),
    last_capture_report: Option<WorkerReport>,
    next_frame: Instant,
    dropped_input: u64,
    /// What this worker has pressed and not yet released, so it can let go of exactly that.
    pressed_keys: Vec<String>,
    pressed_buttons: (bool, bool),
    reported_once: bool,
}

pub fn run(up_name: &str, down_name: &str) -> i32 {
    unsafe {
        SetProcessDpiAwarenessContext(-4);
    }
    let up = match open_client(up_name, Direction::Inbound) {
        Ok(f) => f,
        Err(_) => return 3,
    };
    let mut down = match open_client(down_name, Direction::Outbound) {
        Ok(f) => f,
        Err(_) => return 3,
    };
    let (tx, rx) = mpsc::channel::<WorkerCommand>();
    std::thread::spawn(move || {
        while let Ok((kind, payload)) = wire::read_message(&mut down) {
            if kind != KIND_COMMAND {
                continue;
            }
            match serde_json::from_slice::<WorkerCommand>(&payload) {
                Ok(cmd) => {
                    if tx.send(cmd).is_err() {
                        break;
                    }
                }
                Err(_) => continue,
            }
        }
    });

    let mut session = 0u32;
    unsafe {
        let _ = ProcessIdToSessionId(std::process::id(), &mut session);
    }
    let mut st = State {
        up,
        follower: DesktopFollower::new(),
        session,
        streaming: false,
        method: CaptureMethod::Gdi,
        dup: None,
        surface: SurfaceKind::Unknown,
        detail: None,
        last_frame: Vec::new(),
        last_rect: (0, 0, 0, 0),
        last_capture_report: None,
        next_frame: Instant::now(),
        dropped_input: 0,
        pressed_keys: Vec::new(),
        pressed_buttons: (false, false),
        reported_once: false,
    };
    st.log(&format!("worker started in session {session}"));
    let mut next_observe = Instant::now();
    loop {
        let wait = next_observe.min(st.next_frame).saturating_duration_since(Instant::now()).min(OBSERVE_EVERY);
        match rx.recv_timeout(wait) {
            Ok(cmd) => st.handle(cmd),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return 0,
        }
        while let Ok(cmd) = rx.try_recv() {
            st.handle(cmd);
        }
        if Instant::now() >= next_observe {
            st.observe();
            next_observe = Instant::now() + OBSERVE_EVERY;
        }
        if st.streaming && st.surface.is_served() && Instant::now() >= st.next_frame {
            st.capture_and_send();
            st.next_frame = Instant::now() + Duration::from_millis(1000 / st.surface.max_fps() as u64);
        }
    }
}

impl State {
    fn send_report(&mut self, report: &WorkerReport) {
        let _ = wire::write_json(&mut self.up, KIND_REPORT, report);
    }

    fn log(&mut self, line: &str) {
        self.send_report(&WorkerReport::Log { line: line.to_string() });
    }

    fn handle(&mut self, cmd: WorkerCommand) {
        match cmd {
            WorkerCommand::Stream(on) => {
                self.streaming = on;
                self.last_frame.clear();
                self.release_pressed();
                if self.dropped_input > 0 {
                    let n = self.dropped_input;
                    self.log(&format!("dropped {n} input events while nothing was served"));
                    self.dropped_input = 0;
                }
            }
            WorkerCommand::Capture(method) => {
                self.method = method;
                self.dup = None;
                self.last_frame.clear();
            }
            WorkerCommand::Input(ev) => self.inject(ev),
            WorkerCommand::GuardedInput(ev) => {
                if self.target_above_user(&ev) {
                    self.send_report(&WorkerReport::Refused {});
                } else {
                    self.inject(ev);
                }
            }
        }
    }

    /// Whether a guarded input would land above the signed-in user: the window at a click's target
    /// point, the window under the pointer for the wheel, the foreground window for keys and text.
    /// Letting go is never refused.
    fn target_above_user(&mut self, ev: &InputEvent) -> bool {
        // Letting go first and always: a refused key-up or button-up would leave it held down.
        if matches!(ev, InputEvent::Key { down: false, .. } | InputEvent::Pointer { down: Some(false), .. } | InputEvent::ReleaseAll) {
            return false;
        }
        if self.follower.refresh() {
            self.on_desktop_switch();
            self.classify_now();
        }
        let on_default = self.follower.name().map(|d| d.eq_ignore_ascii_case("Default")).unwrap_or(false);
        if !on_default {
            // A secure desktop is never a guarded target: the service only sends guarded input
            // where it believed the normal desktop was showing.
            return true;
        }
        let owner = match ev {
            InputEvent::Pointer { x, y, .. } => {
                let (px, py) = self.to_pixel(*x, *y);
                self.follower.owner_at(px, py)
            }
            InputEvent::Wheel { .. } => self.follower.owner_under_cursor(),
            InputEvent::Key { .. } | InputEvent::Text { .. } => self.follower.foreground_owner(),
            InputEvent::ReleaseAll => return false,
        };
        owner.map(|o| o.may_be_elevated()).unwrap_or(false)
    }

    fn inject(&mut self, ev: InputEvent) {
        // A desktop switch since the last look means the surface may no longer be served (UAC just
        // closed, the session just unlocked): classify again before anything is injected.
        if self.follower.refresh() {
            self.on_desktop_switch();
            self.classify_now();
        }
        if !self.streaming || !self.surface.is_served() {
            self.dropped_input += 1;
            return;
        }
        let records = match ev {
            InputEvent::Pointer { x, y, button, down } => {
                let (vx, vy) = self.to_virtual(x, y);
                let btn = button.zip(down).map(|(b, d)| (b == Button::Left, d));
                if let Some((left, d)) = btn {
                    if left {
                        self.pressed_buttons.0 = d;
                    } else {
                        self.pressed_buttons.1 = d;
                    }
                }
                input::pointer_records(vx, vy, btn)
            }
            InputEvent::Wheel { dy } => input::wheel_records(dy),
            InputEvent::Key { code, down } => match input::key_records(&code, down) {
                Some(r) => {
                    self.pressed_keys.retain(|k| k != &code);
                    if down {
                        self.pressed_keys.push(code);
                    }
                    r
                }
                None => return,
            },
            InputEvent::Text { text } => input::text_records(&text),
            InputEvent::ReleaseAll => {
                self.release_pressed();
                return;
            }
        };
        input::send(&records);
    }

    /// Key-up and button-up for exactly what this worker pressed. Sends nothing when nothing is
    /// held, so no event ever reaches a desktop the spike is not serving without a reason.
    fn release_pressed(&mut self) {
        let mut records = Vec::new();
        for code in std::mem::take(&mut self.pressed_keys) {
            if let Some(r) = input::key_records(&code, false) {
                records.extend_from_slice(&r);
            }
        }
        let (left, right) = std::mem::take(&mut self.pressed_buttons);
        records.extend_from_slice(&input::button_up_records(left, right));
        if !records.is_empty() {
            input::send(&records);
        }
    }

    /// Fractions of the last frame to a screen pixel.
    fn to_pixel(&self, x: f64, y: f64) -> (i32, i32) {
        let (left, top, w, h) = self.last_rect;
        (left + (x * (w.max(1) as f64 - 1.0)).round() as i32, top + (y * (h.max(1) as f64 - 1.0)).round() as i32)
    }

    /// Fractions of the last frame to fractions of the virtual desktop.
    fn to_virtual(&self, x: f64, y: f64) -> (f64, f64) {
        let (left, top, w, h) = self.last_rect;
        let (vl, vt, vw, vh) = virtual_screen();
        if w == 0 || h == 0 || vw <= 1 || vh <= 1 {
            return (x, y);
        }
        let px = left as f64 + x * (w as f64 - 1.0);
        let py = top as f64 + y * (h as f64 - 1.0);
        ((px - vl as f64) / (vw as f64 - 1.0), (py - vt as f64) / (vh as f64 - 1.0))
    }

    fn on_desktop_switch(&mut self) {
        self.dup = None;
        self.last_frame.clear();
        self.release_pressed();
    }

    fn observe(&mut self) {
        if self.follower.refresh() {
            self.on_desktop_switch();
        }
        self.classify_now();
    }

    /// Classify what the attached desktop shows and report it when it changed (and once at start,
    /// so a fresh worker never leaves an older worker's surface standing).
    fn classify_now(&mut self) {
        let desktop = self.follower.name().map(str::to_string);
        let windows = self.follower.visible_windows();
        let on_default = desktop.as_deref().map(|d| d.eq_ignore_ascii_case("Default")).unwrap_or(false);
        let elevated: Vec<String> = if on_default {
            windows.iter().filter(|w| w.is_elevated()).map(|w| w.image.clone()).collect()
        } else {
            Vec::new()
        };
        let secure: Vec<String> = if on_default { Vec::new() } else { windows.iter().map(|w| w.image.clone()).collect() };
        let front = if on_default { self.follower.foreground_owner() } else { None };
        let under = if on_default { self.follower.owner_under_cursor() } else { None };
        // Elevated means an admin window is in front or under the pointer; one merely open behind
        // others does not count (guarded input still refuses a click aimed at it).
        let elevated_here = front.as_ref().is_some_and(|w| w.is_elevated()) || under.as_ref().is_some_and(|w| w.is_elevated());
        let kind = classify(&Observation {
            desktop: desktop.clone(),
            secure_window_processes: secure.clone(),
            user_signed_in: user_signed_in(self.session),
            elevated_window: elevated_here,
            foreground_image: front.as_ref().map(|w| w.image.clone()),
            session_locked: session_locked(self.session),
        });
        // For the log: which elevated windows are open, and which window is in front (covered
        // versus foreground elevated windows matter to the relay's limits).
        let detail = if on_default && (!elevated.is_empty() || kind == SurfaceKind::Lock) {
            let front = front.map(|w| format!("{}:{:#x}", w.image, w.integrity.unwrap_or(0)));
            Some(format!("elevated=[{}] front={}", elevated.join(","), front.unwrap_or_else(|| "-".into())))
        } else if !secure.is_empty() {
            Some(secure.join(","))
        } else {
            None
        };
        if kind != self.surface || detail != self.detail || !self.reported_once {
            if kind != self.surface {
                self.release_pressed();
                self.last_frame.clear();
            }
            self.reported_once = true;
            self.surface = kind;
            self.detail = detail.clone();
            self.send_report(&WorkerReport::Surface { kind, desktop, detail });
        }
    }

    fn grab(&mut self) -> Result<Option<Frame>, String> {
        match self.method {
            CaptureMethod::Gdi => capture_gdi().map(Some),
            CaptureMethod::Dxgi => {
                if self.dup.is_none() {
                    self.dup = Some(Duplication::open()?);
                }
                let result = self.dup.as_mut().map(|d| d.next(50)).unwrap_or(Ok(None));
                if result.is_err() {
                    self.dup = None;
                }
                result
            }
        }
    }

    fn capture_and_send(&mut self) {
        let frame = self.grab();
        let report = match &frame {
            Ok(Some(f)) => WorkerReport::Capture { method: self.method, width: f.width, height: f.height, error: None },
            Ok(None) => return,
            Err(e) => WorkerReport::Capture { method: self.method, width: 0, height: 0, error: Some(e.clone()) },
        };
        if self.last_capture_report.as_ref() != Some(&report) {
            self.send_report(&report);
            self.last_capture_report = Some(report);
        }
        let Ok(Some(frame)) = frame else { return };
        if frame.bgra == self.last_frame {
            return;
        }
        let mut jpeg = Vec::new();
        let encoded = jpeg_encoder::Encoder::new(&mut jpeg, JPEG_QUALITY).encode(
            &frame.bgra,
            frame.width as u16,
            frame.height as u16,
            jpeg_encoder::ColorType::Bgra,
        );
        if encoded.is_err() {
            return;
        }
        self.last_rect = (frame.left, frame.top, frame.width, frame.height);
        self.last_frame = frame.bgra;
        let _ = wire::write_message(&mut self.up, KIND_FRAME, &jpeg);
    }
}
