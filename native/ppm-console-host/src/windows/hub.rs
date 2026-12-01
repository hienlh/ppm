//! What the service knows about the worker right now, shared between the thread that reads the
//! worker's pipe and the thread serving the viewer. Encoded pictures wait in a short ordered queue
//! (an H.264 delta frame needs every frame before it); the session decides what to skip.

use crate::protocol::{CaptureMethod, ServerMsg};
use crate::audio_feed::AudioFeed;
use crate::surface::SurfaceKind;
use crate::displays::DisplayInfo;
use crate::video_feed::{Pending, VideoFeed, VideoUnit};
use crate::wire::{self, WorkerCommand, KIND_COMMAND};
use std::fs::File;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

#[derive(Clone)]
pub struct Snapshot {
    pub surface: SurfaceKind,
    pub desktop: Option<String>,
    pub surface_version: u64,
    pub capture: Option<ServerMsg>,
    pub capture_version: u64,
    /// Number of the newest picture in the queue.
    pub video_seq: u64,
    pub encoder: String,
    /// The console's monitors (ordered as PPM's viewer orders them) and the one captured.
    pub displays: Vec<DisplayInfo>,
    pub display_selected: Option<String>,
    /// Which appearance of the surface (see `input_approval`).
    pub surface_instance: u64,
    /// Bound inputs the worker refused so far, and the elevated process the last one aimed at.
    pub refused: u64,
    pub refused_target: u64,
    pub refused_image: String,
}

struct Inner {
    snap: Snapshot,
    feed: VideoFeed,
    down: Option<File>,
    streaming: bool,
    method: CaptureMethod,
    /// The session's encoder settings, handed again to a worker that replaces the last one.
    quality: Option<(f64, u32)>,
    /// `codec: "jpeg"` in config.json: every worker is told before it captures anything.
    jpeg_only: bool,
    /// The display the viewer chose, handed again to a worker that replaces the last one.
    wanted_display: Option<String>,
    /// Whether the pictures carry the pointer, handed again to a worker that replaces the last one.
    cursor: bool,
    /// The worker's answer to the last clipboard read, until the session takes it.
    clipboard_reply: Option<Option<String>>,
    /// Whether the worker has privacy mode up, and a count of its answers so each one reaches the session.
    privacy: (bool, u64),
    /// Whether a session wants the machine's sound, handed again to a worker that replaces the last one.
    audio_on: bool,
    audio: AudioFeed,
    /// Which worker the hub listens to. Reports from a replaced worker carry an older number and
    /// are ignored, so its last surface or frame can never stand in for the new worker's.
    generation: u64,
}

#[derive(Clone)]
pub struct Hub {
    inner: Arc<(Mutex<Inner>, Condvar)>,
}

impl Hub {
    pub fn new(method: CaptureMethod, jpeg_only: bool) -> Self {
        let snap = Snapshot {
            surface: SurfaceKind::Unknown,
            desktop: None,
            surface_version: 0,
            capture: None,
            capture_version: 0,
            video_seq: 0,
            encoder: "none".into(),
            displays: Vec::new(),
            display_selected: None,
            surface_instance: 0,
            refused: 0,
            refused_target: 0,
            refused_image: String::new(),
        };
        let inner = Inner { snap, feed: VideoFeed::default(), down: None, streaming: false, method, quality: None, jpeg_only, wanted_display: None, cursor: true, clipboard_reply: None, privacy: (false, 0), audio_on: false, audio: AudioFeed::default(), generation: 0 };
        Self { inner: Arc::new((Mutex::new(inner), Condvar::new())) }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn changed(&self) {
        self.inner.1.notify_all();
    }

    pub fn snapshot(&self) -> Snapshot {
        self.lock().snap.clone()
    }

    /// Wait up to `timeout` for anything to change after `seen` (surface, capture or picture numbers).
    pub fn wait_change(&self, seen: (u64, u64, u64), timeout: Duration) -> Snapshot {
        let guard = self.lock();
        let (guard, _) = self
            .inner
            .1
            .wait_timeout_while(guard, timeout, |i| {
                (i.snap.surface_version, i.snap.capture_version, i.snap.video_seq) == seen
            })
            .unwrap_or_else(|e| e.into_inner());
        guard.snap.clone()
    }

    /// A worker connected: remember its command pipe, tell it the current viewer state, and return
    /// the generation its reports must carry.
    pub fn attach_worker(&self, mut down: File) -> u64 {
        let mut inner = self.lock();
        let _ = wire::write_json(&mut down, KIND_COMMAND, &WorkerCommand::Capture(inner.method));
        if inner.jpeg_only {
            let _ = wire::write_json(&mut down, KIND_COMMAND, &WorkerCommand::JpegOnly);
        }
        if let Some(id) = inner.wanted_display.clone() {
            let _ = wire::write_json(&mut down, KIND_COMMAND, &WorkerCommand::Display(id));
        }
        if let Some((ratio, fps)) = inner.quality {
            let _ = wire::write_json(&mut down, KIND_COMMAND, &WorkerCommand::Quality { ratio, fps });
        }
        let _ = wire::write_json(&mut down, KIND_COMMAND, &WorkerCommand::Cursor(inner.cursor));
        if inner.audio_on {
            let _ = wire::write_json(&mut down, KIND_COMMAND, &WorkerCommand::Audio(true));
        }
        let _ = wire::write_json(&mut down, KIND_COMMAND, &WorkerCommand::Stream(inner.streaming));
        inner.down = Some(down);
        inner.generation += 1;
        inner.generation
    }

    /// The worker went away: forget it, and say the surface is unknown until the next one reports.
    pub fn detach_worker(&self) {
        let mut inner = self.lock();
        inner.down = None;
        inner.generation += 1;
        inner.snap.surface = SurfaceKind::Unknown;
        inner.snap.desktop = None;
        inner.snap.surface_version += 1;
        inner.feed.clear();
        // Privacy mode dies with the worker process (its window and BlockInput go with it).
        if inner.privacy.0 {
            inner.privacy = (false, inner.privacy.1 + 1);
        }
        drop(inner);
        self.changed();
    }

    pub fn send(&self, cmd: &WorkerCommand) {
        let mut inner = self.lock();
        if let WorkerCommand::Capture(m) = cmd {
            inner.method = *m;
        }
        if let WorkerCommand::Stream(on) = cmd {
            inner.streaming = *on;
        }
        if let WorkerCommand::Quality { ratio, fps } = cmd {
            inner.quality = Some((*ratio, *fps));
        }
        if let WorkerCommand::Display(id) = cmd {
            inner.wanted_display = Some(id.clone());
        }
        if let WorkerCommand::Cursor(on) = cmd {
            inner.cursor = *on;
        }
        if let WorkerCommand::Audio(on) = cmd {
            inner.audio_on = *on;
            inner.audio.clear();
        }
        if let Some(down) = inner.down.as_mut() {
            if wire::write_json(down, KIND_COMMAND, cmd).is_err() {
                inner.down = None;
            }
        }
    }

    pub fn jpeg_only(&self) -> bool {
        self.lock().jpeg_only
    }

    pub fn method(&self) -> CaptureMethod {
        self.lock().method
    }

    pub fn set_surface(&self, generation: u64, kind: SurfaceKind, desktop: Option<String>, instance: u64) {
        let mut inner = self.lock();
        if inner.generation != generation {
            return;
        }
        inner.snap.surface = kind;
        inner.snap.desktop = desktop;
        inner.snap.surface_instance = instance;
        inner.snap.surface_version += 1;
        if !kind.is_served() {
            inner.feed.clear();
        }
        drop(inner);
        self.changed();
    }

    pub fn set_capture(&self, generation: u64, msg: ServerMsg) {
        let mut inner = self.lock();
        if inner.generation != generation {
            return;
        }
        inner.snap.capture = Some(msg);
        inner.snap.capture_version += 1;
        drop(inner);
        self.changed();
    }

    pub fn note_refused(&self, generation: u64, target: u64, image: String) {
        let mut inner = self.lock();
        if inner.generation == generation {
            inner.snap.refused += 1;
            // Every refusal overwrites, a click with no target included: an old target must never
            // be what a later confirmation is for.
            inner.snap.refused_target = target;
            inner.snap.refused_image = image;
        }
    }

    pub fn push_video(&self, generation: u64, unit: VideoUnit) {
        let mut inner = self.lock();
        if inner.generation != generation || !inner.snap.surface.is_served() {
            return;
        }
        inner.snap.video_seq = inner.feed.push(unit);
        drop(inner);
        self.changed();
    }

    pub fn video_since(&self, seen: u64) -> Pending {
        self.lock().feed.since(seen)
    }

    pub fn set_displays(&self, generation: u64, displays: Vec<DisplayInfo>, selected: Option<String>) {
        let mut inner = self.lock();
        if inner.generation == generation {
            inner.snap.displays = displays;
            inner.snap.display_selected = selected;
        }
    }

    pub fn set_clipboard_reply(&self, generation: u64, text: Option<String>) {
        let mut inner = self.lock();
        if inner.generation == generation {
            inner.clipboard_reply = Some(text);
        }
    }

    pub fn set_privacy(&self, generation: u64, on: bool) {
        let mut inner = self.lock();
        if inner.generation == generation {
            inner.privacy = (on, inner.privacy.1 + 1);
        }
    }

    pub fn privacy_state(&self) -> (bool, u64) {
        self.lock().privacy
    }

    pub fn push_audio(&self, generation: u64, packet: Vec<u8>) {
        let mut inner = self.lock();
        if inner.generation == generation && inner.audio_on {
            inner.audio.push(packet);
        }
    }

    pub fn audio_last(&self) -> u64 {
        self.lock().audio.last()
    }

    pub fn audio_since(&self, seen: u64) -> Vec<(u64, Vec<u8>)> {
        self.lock().audio.since(seen)
    }

    pub fn take_clipboard_reply(&self) -> Option<Option<String>> {
        self.lock().clipboard_reply.take()
    }

    pub fn set_encoder(&self, generation: u64, name: String) {
        let mut inner = self.lock();
        if inner.generation == generation {
            inner.snap.encoder = name;
        }
    }
}
