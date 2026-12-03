//! The worker: a SYSTEM process inside the console session. One thread follows the input
//! desktop, works out the surface, captures and sends frames while a signed-in viewer watches a
//! served surface, and injects input. A second thread only reads commands from the service.
//!
//! When the service's pipe closes, the worker exits.

use super::capture::{capture_gdi, list_displays, virtual_screen, Duplication, Frame};
use super::audio_capture::AudioCapture;
use super::cursor::CursorReader;
use super::privacy::{block_local_input, Curtain};
use crate::displays::{pick, DisplayInfo};
use super::desktop::DesktopFollower;
use super::input;
use super::pipes::{open_client, Direction};
use super::session::{session_locked, user_signed_in};
use crate::protocol::{Button, CaptureMethod, InputEvent};
use crate::input_approval::{allowed, Approval, Seen};
use crate::picture_encoder::PictureEncoder;
use crate::quality::{ratio_and_fps, Choice, DEFAULT_TIER};
use crate::surface::{classify, Observation, SurfaceKind, LOCK_CURTAIN_IMAGE};
use crate::wire::{self, WorkerCommand, WorkerReport, KIND_AUDIO, KIND_COMMAND, KIND_FRAME, KIND_REPORT};
use std::fs::File;
use std::sync::{Arc, Mutex};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;

#[link(name = "user32")]
#[allow(non_snake_case)]
extern "system" {
    fn SetProcessDpiAwarenessContext(value: isize) -> i32;
}

const OBSERVE_EVERY: Duration = Duration::from_millis(250);
/// Monitors are looked at again this often (plugging one in or out, a resolution change).
const DISPLAYS_EVERY: Duration = Duration::from_secs(2);
/// Privacy mode with nobody watching for this long is turned off by the worker itself: whatever
/// went wrong in the service, the machine is never left black and blocked with no session.
const PRIVACY_UNWATCHED: Duration = Duration::from_secs(10);

struct State {
    /// Shared with the sound thread, which writes its packets between the main loop's messages.
    up: Arc<Mutex<File>>,
    follower: DesktopFollower,
    session: u32,
    streaming: bool,
    method: CaptureMethod,
    dup: Option<Duplication>,
    surface: SurfaceKind,
    /// Which appearance of the surface (consent.exe for one UAC prompt, the admin process in front).
    instance: u64,
    /// Counts surface changes; the instance of surfaces with no owning process of their own.
    appearances: u64,
    detail: Option<String>,
    last_frame: Vec<u8>,
    last_rect: (i32, i32, u32, u32),
    last_capture_report: Option<WorkerReport>,
    encoder: PictureEncoder,
    reported_encoder: String,
    displays: Vec<DisplayInfo>,
    /// The display the viewer chose; `None` (or one no longer there) means the primary.
    wanted_display: Option<String>,
    next_displays: Instant,
    next_frame: Instant,
    dropped_input: u64,
    /// What this worker has pressed and not yet released, so it can let go of exactly that.
    pressed_keys: Vec<String>,
    pressed_buttons: (bool, bool),
    reported_once: bool,
    reported_displays: bool,
    /// Draw the pointer into the pictures: neither capture method includes it by itself.
    cursor_on: bool,
    cursor: CursorReader,
    /// Privacy mode: the black window and the virtual-screen rectangle it covers.
    curtain: Option<(Curtain, (i32, i32, i32, i32))>,
    /// The machine's sound while a session asks for it.
    audio: Option<AudioCapture>,
    /// Since when no viewer has been watching (`Stream(false)`), for the privacy-mode safety net.
    unwatched_since: Option<Instant>,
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
        up: Arc::new(Mutex::new(up)),
        follower: DesktopFollower::new(),
        session,
        streaming: false,
        method: CaptureMethod::Gdi,
        dup: None,
        surface: SurfaceKind::Unknown,
        instance: 0,
        appearances: 0,
        detail: None,
        last_frame: Vec::new(),
        last_rect: (0, 0, 0, 0),
        last_capture_report: None,
        encoder: {
            let (ratio, fps) = ratio_and_fps(Choice::Tier(DEFAULT_TIER));
            PictureEncoder::new(Some(super::h264_mft::opener()), ratio, fps)
        },
        reported_encoder: String::new(),
        displays: Vec::new(),
        wanted_display: None,
        next_displays: Instant::now(),
        next_frame: Instant::now(),
        dropped_input: 0,
        pressed_keys: Vec::new(),
        pressed_buttons: (false, false),
        reported_once: false,
        reported_displays: false,
        cursor_on: true,
        cursor: CursorReader::default(),
        curtain: None,
        audio: None,
        unwatched_since: Some(Instant::now()),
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
            let fps = st.surface.max_fps().min(st.encoder.fps()).max(1);
            st.next_frame = Instant::now() + Duration::from_millis(1000 / fps as u64);
        }
    }
}

fn lock(up: &Mutex<File>) -> std::sync::MutexGuard<'_, File> {
    up.lock().unwrap_or_else(|e| e.into_inner())
}

/// Marks an instance taken from the appearance counter, so it can never equal a process id.
const APPEARANCE_TAG: u64 = 1 << 40;

impl State {
    fn send_report(&mut self, report: &WorkerReport) {
        let _ = wire::write_json(&mut *lock(&self.up), KIND_REPORT, report);
    }

    fn log(&mut self, line: &str) {
        self.send_report(&WorkerReport::Log { line: line.to_string() });
    }

    fn handle(&mut self, cmd: WorkerCommand) {
        match cmd {
            WorkerCommand::Stream(on) => {
                self.streaming = on;
                self.unwatched_since = if on { None } else { Some(Instant::now()) };
                self.last_frame.clear();
                // A viewer that just started watching needs a picture it can decode on its own.
                self.encoder.request_keyframe();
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
                self.encoder.request_keyframe();
            }
            WorkerCommand::Keyframe => self.encoder.request_keyframe(),
            WorkerCommand::Display(id) => {
                self.wanted_display = Some(id);
                self.on_display_change();
                self.report_displays();
            }
            WorkerCommand::JpegOnly => self.encoder.jpeg_only(),
            WorkerCommand::Quality { ratio, fps } => self.encoder.set_quality(ratio, fps),
            WorkerCommand::Input(ev) => self.inject(ev),
            WorkerCommand::BoundInput { ev, approval } => self.inject_bound(ev, approval),
            WorkerCommand::Cursor(on) if on != self.cursor_on => {
                self.cursor_on = on;
                // A still screen hands out no new picture by itself (desktop duplication waits for a
                // change): start the capture over so the viewer sees the pointer come or go at once.
                self.dup = None;
                self.last_frame.clear();
            }
            WorkerCommand::Cursor(_) => {}
            WorkerCommand::ClipboardSet { text } => {
                if !self.on_working_desktop() {
                    return self.log("clipboard paste dropped: not on the normal desktop");
                }
                // Only the length is logged, never the text.
                match super::clipboard::set_text(&text) {
                    Ok(()) => self.log(&format!("clipboard: {} characters pasted in", text.chars().count())),
                    Err(e) => self.log(&format!("clipboard paste failed: {e}")),
                }
            }
            WorkerCommand::Audio(true) if self.audio.is_none() => {
                let (packets, logs) = (self.up.clone(), self.up.clone());
                self.audio = Some(AudioCapture::start(
                    Box::new(move |p| {
                        let _ = wire::write_message(&mut *lock(&packets), KIND_AUDIO, &p);
                    }),
                    Box::new(move |line| {
                        let _ = wire::write_json(&mut *lock(&logs), KIND_REPORT, &WorkerReport::Log { line: line.to_string() });
                    }),
                ));
                self.log("sound capture started");
            }
            WorkerCommand::Audio(true) => {}
            WorkerCommand::Audio(false) => {
                if self.audio.take().is_some() {
                    self.log("sound capture stopped");
                }
            }
            WorkerCommand::Privacy(on) => {
                if on {
                    self.privacy_on();
                } else {
                    self.privacy_off();
                }
                let up = self.curtain.is_some();
                self.send_report(&WorkerReport::Privacy { on: up });
            }
            WorkerCommand::ClipboardGet => {
                let text = if !self.on_working_desktop() {
                    self.log("clipboard read refused: not on the normal desktop");
                    None
                } else {
                    match super::clipboard::get_text() {
                        Ok(t) => t,
                        Err(e) => {
                            self.log(&format!("clipboard read failed: {e}"));
                            None
                        }
                    }
                };
                self.send_report(&WorkerReport::Clipboard { text });
            }
            WorkerCommand::Lock => {
                if !self.on_working_desktop() {
                    return self.log("lock dropped: not on the normal desktop");
                }
                match super::desktop::lock_workstation() {
                    Ok(()) => self.log("console locked"),
                    Err(e) => self.log(&format!("lock failed: {e}")),
                }
            }        }
    }

    /// A relay input: release only what this worker pressed, without moving the pointer; anything
    /// else only if the console, classified again right now, still matches its approval.
    fn inject_bound(&mut self, ev: InputEvent, approval: Approval) {
        match ev {
            InputEvent::ReleaseAll => return self.release_pressed(),
            InputEvent::Key { ref code, down: false } => {
                if self.pressed_keys.contains(code) {
                    self.inject(ev);
                }
                return;
            }
            InputEvent::Pointer { button: Some(b), down: Some(false), .. } => {
                let left = b == Button::Left;
                let held = if left { self.pressed_buttons.0 } else { self.pressed_buttons.1 };
                if held {
                    if left { self.pressed_buttons.0 = false } else { self.pressed_buttons.1 = false }
                    input::send(&input::button_up_records(left, !left));
                }
                return;
            }
            _ => {}
        }
        // A bare pointer move clicks nothing: it is checked against the classification already
        // held (fresh after any desktop switch) and the window it lands on, and a refused one is
        // dropped without a word. Clicks, keys and the wheel get a full classification each.
        let is_move = matches!(ev, InputEvent::Pointer { button: None, .. });
        if self.follower.refresh() {
            self.on_desktop_switch();
            self.classify_now();
        } else if !is_move {
            self.classify_now();
        }
        let on_default = self.follower.name().map(|d| d.eq_ignore_ascii_case("Default")).unwrap_or(false);
        let target = if on_default {
            match &ev {
                InputEvent::Pointer { x, y, .. } => {
                    let (px, py) = self.to_pixel(*x, *y);
                    self.follower.owner_at(px, py)
                }
                InputEvent::Wheel { .. } => self.follower.owner_under_cursor(),
                _ => self.follower.foreground_owner(),
            }
            .filter(|o| o.may_be_elevated())
        } else {
            None
        };
        let seen = Seen { kind: self.surface, instance: self.instance, elevated_target: target.as_ref().map(|o| o.pid as u64) };
        if allowed(&approval, &seen) {
            self.inject(ev);
        } else if !is_move {
            // Only a click names its target: that is what a confirmation on the desktop is for.
            let click = matches!(ev, InputEvent::Pointer { button: Some(_), down: Some(true), .. });
            let (t, image) = match (click, target) {
                (true, Some(o)) => (o.pid as u64, o.image),
                _ => (0, String::new()),
            };
            self.send_report(&WorkerReport::Refused { target: t, image });
        }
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

    fn privacy_on(&mut self) {
        if self.curtain.is_some() {
            return;
        }
        if !self.on_working_desktop() {
            return self.log("privacy mode refused: not on the normal desktop");
        }
        let rect = virtual_screen();
        match Curtain::raise(rect) {
            Ok(curtain) => match block_local_input(true) {
                Ok(()) => {
                    self.curtain = Some((curtain, rect));
                    self.log("privacy mode on");
                }
                // Black at the machine with its mouse still live would be half a privacy mode.
                Err(e) => self.log(&format!("privacy mode refused: {e}")),
            },
            Err(e) => self.log(&format!("privacy mode refused: {e}")),
        }
    }

    fn privacy_off(&mut self) {
        if self.curtain.take().is_some() {
            if let Err(e) = block_local_input(false) {
                self.log(&format!("unblocking local input: {e}"));
            }
            self.log("privacy mode off");
        }
    }

    /// The console shows the normal desktop right now: the clipboard is never touched at sign-in,
    /// lock, UAC or the secure desktop (security design D13). Classified afresh, like a click, so the
    /// moment just after Win+L (up to one observation old) cannot read the clipboard.
    fn on_working_desktop(&mut self) -> bool {
        if self.follower.refresh() {
            self.on_desktop_switch();
        }
        self.classify_now();
        matches!(self.surface, SurfaceKind::None | SurfaceKind::Elevated)
    }

    fn on_desktop_switch(&mut self) {
        // Leaving the normal desktop (Ctrl+Alt+Del at the machine, lock, UAC) ends privacy mode:
        // Ctrl+Alt+Del lifts BlockInput, so the person at the machine may already be using it behind
        // the black window, and the viewer must not go on being told the machine is held.
        let on_default = self.follower.name().map(|d| d.eq_ignore_ascii_case("Default")).unwrap_or(false);
        if self.curtain.is_some() && !on_default {
            self.privacy_off();
            self.log("privacy mode ended: the console left the normal desktop");
            self.send_report(&WorkerReport::Privacy { on: false });
        }
        self.dup = None;
        self.last_frame.clear();
        self.encoder.request_keyframe();
        self.release_pressed();
    }

    fn observe(&mut self) {
        if self.curtain.is_some() && self.unwatched_since.is_some_and(|t| t.elapsed() >= PRIVACY_UNWATCHED) {
            self.privacy_off();
            self.log("privacy mode turned off: nobody has been watching");
            self.send_report(&WorkerReport::Privacy { on: false });
        }
        if self.follower.refresh() {
            self.on_desktop_switch();
        }
        self.classify_now();
        if Instant::now() >= self.next_displays {
            self.next_displays = Instant::now() + DISPLAYS_EVERY;
            self.refresh_displays();
        }
    }

    /// The display being captured: (id, rectangle), or `None` when no monitor is known (the whole
    /// virtual screen is captured then).
    fn selected(&self) -> Option<(String, (i32, i32, u32, u32))> {
        pick(&self.displays, self.wanted_display.as_deref()).map(|(_, d)| (d.id.clone(), (d.x, d.y, d.width, d.height)))
    }

    /// A different display (or the same one moved or resized): start the capture over, on a key frame.
    fn on_display_change(&mut self) {
        self.dup = None;
        self.last_frame.clear();
        self.encoder.request_keyframe();
    }

    fn report_displays(&mut self) {
        let selected = self.selected().map(|(id, _)| id);
        let report = WorkerReport::Displays { displays: self.displays.clone(), selected };
        self.send_report(&report);
    }

    fn refresh_displays(&mut self) {
        let list = list_displays();
        if list == self.displays && self.reported_displays {
            return;
        }
        let before = self.selected();
        self.displays = list;
        if self.selected() != before {
            self.on_display_change();
        }
        self.reported_displays = true;
        self.report_displays();
        // A monitor came or went: the curtain must cover the new virtual screen.
        if let Some((_, rect)) = &self.curtain {
            let now = virtual_screen();
            if *rect != now {
                self.curtain = None;
                match Curtain::raise(now) {
                    Ok(c) => self.curtain = Some((c, now)),
                    Err(e) => {
                        // The old curtain is already gone; let go of the machine's input too.
                        let _ = block_local_input(false);
                        self.log(&format!("privacy mode ended: {e}"));
                        self.send_report(&WorkerReport::Privacy { on: false });
                    }
                }
            }
        }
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
        let front_pid = front.as_ref().map(|w| w.pid as u64);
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
            let front = front.as_ref().map(|w| format!("{}:{:#x}", w.image, w.integrity.unwrap_or(0)));
            Some(format!("elevated=[{}] front={}", elevated.join(","), front.unwrap_or_else(|| "-".into())))
        } else if !secure.is_empty() {
            Some(secure.join(","))
        } else {
            None
        };
        // One appearance of a surface: the process that owns it. A second UAC prompt, or another
        // admin window in front, is a new instance and needs a confirmation of its own.
        let pid_of = |image: &str| windows.iter().find(|w| w.image == image).map(|w| w.pid as u64).unwrap_or(0);
        let instance = match kind {
            SurfaceKind::Uac => pid_of("consent.exe"),
            SurfaceKind::Login => pid_of("logonui.exe"),
            SurfaceKind::Lock if on_default => match front_pid.filter(|_| front.as_ref().is_some_and(|w| w.image == LOCK_CURTAIN_IMAGE)) {
                Some(pid) => pid,
                None => APPEARANCE_TAG | (self.appearances + u64::from(kind != self.surface)),
            },
            SurfaceKind::Lock => pid_of("logonui.exe"),
            SurfaceKind::Elevated => front.as_ref().filter(|w| w.is_elevated()).or(under.as_ref().filter(|w| w.is_elevated())).map(|w| w.pid as u64).unwrap_or(0),
            // No process owns these: each time the console arrives here is a new appearance.
            SurfaceKind::Secure => APPEARANCE_TAG | (self.appearances + u64::from(kind != self.surface)),
            _ => 0,
        };
        if kind != self.surface {
            self.appearances += 1;
        }
        if kind != self.surface || instance != self.instance || detail != self.detail || !self.reported_once {
            if kind != self.surface {
                self.release_pressed();
                self.last_frame.clear();
                self.encoder.request_keyframe();
            }
            self.reported_once = true;
            self.surface = kind;
            self.instance = instance;
            self.detail = detail.clone();
            self.send_report(&WorkerReport::Surface { kind, desktop, detail, instance });
        }
    }

    fn grab(&mut self) -> Result<Option<Frame>, String> {
        let selected = self.selected();
        match self.method {
            CaptureMethod::Gdi => capture_gdi(selected.map(|(_, rect)| rect)).map(Some),
            CaptureMethod::Dxgi => {
                if self.dup.is_none() {
                    self.dup = Some(Duplication::open(selected.as_ref().map(|(id, _)| id.as_str()))?);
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
        let Ok(Some(mut frame)) = frame else { return };
        // Drawn before the comparison below, so a pointer that moved over a still screen is sent.
        if self.cursor_on {
            if let Some((x, y, shape)) = self.cursor.current() {
                shape.draw(&mut frame.bgra, frame.width, frame.height, x - frame.left, y - frame.top);
            }
        }
        // An unchanged screen sends nothing (the viewer keeps its last picture), unless a key frame
        // is owed: a viewer that just joined or reset its decoder needs one even on a still screen.
        if frame.bgra == self.last_frame && !self.encoder.key_pending() {
            return;
        }
        let (units, note) = self.encoder.encode(&frame.bgra, frame.width, frame.height);
        if let Some(note) = note {
            self.log(&note);
        }
        let name = self.encoder.name();
        if name != self.reported_encoder {
            self.reported_encoder = name.clone();
            self.send_report(&WorkerReport::Encoder { name });
        }
        self.last_rect = (frame.left, frame.top, frame.width, frame.height);
        self.last_frame = frame.bgra;
        for unit in units {
            let _ = wire::write_message(&mut *lock(&self.up), KIND_FRAME, &unit.to_wire());
        }
    }
}
