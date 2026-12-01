//! What the service knows about the worker right now, shared between the thread that reads the
//! worker's pipe and the thread serving the viewer. Only the latest frame is kept: a slow viewer
//! skips frames instead of queueing them.

use crate::protocol::{CaptureMethod, ServerMsg};
use crate::surface::SurfaceKind;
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
    pub frame: Option<Arc<Vec<u8>>>,
    pub frame_seq: u64,
    /// Which appearance of the surface (see `input_approval`).
    pub surface_instance: u64,
    /// Bound inputs the worker refused so far, and the elevated process the last one aimed at.
    pub refused: u64,
    pub refused_target: u64,
    pub refused_image: String,
}

struct Inner {
    snap: Snapshot,
    down: Option<File>,
    streaming: bool,
    method: CaptureMethod,
    /// Which worker the hub listens to. Reports from a replaced worker carry an older number and
    /// are ignored, so its last surface or frame can never stand in for the new worker's.
    generation: u64,
}

#[derive(Clone)]
pub struct Hub {
    inner: Arc<(Mutex<Inner>, Condvar)>,
}

impl Hub {
    pub fn new(method: CaptureMethod) -> Self {
        let snap = Snapshot {
            surface: SurfaceKind::Unknown,
            desktop: None,
            surface_version: 0,
            capture: None,
            capture_version: 0,
            frame: None,
            frame_seq: 0,
            surface_instance: 0,
            refused: 0,
            refused_target: 0,
            refused_image: String::new(),
        };
        let inner = Inner { snap, down: None, streaming: false, method, generation: 0 };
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

    /// Wait up to `timeout` for anything to change after `seen` (surface, capture or frame versions).
    pub fn wait_change(&self, seen: (u64, u64, u64), timeout: Duration) -> Snapshot {
        let guard = self.lock();
        let (guard, _) = self
            .inner
            .1
            .wait_timeout_while(guard, timeout, |i| {
                (i.snap.surface_version, i.snap.capture_version, i.snap.frame_seq) == seen
            })
            .unwrap_or_else(|e| e.into_inner());
        guard.snap.clone()
    }

    /// A worker connected: remember its command pipe, tell it the current viewer state, and return
    /// the generation its reports must carry.
    pub fn attach_worker(&self, mut down: File) -> u64 {
        let mut inner = self.lock();
        let _ = wire::write_json(&mut down, KIND_COMMAND, &WorkerCommand::Capture(inner.method));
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
        inner.snap.frame = None;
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
        if let Some(down) = inner.down.as_mut() {
            if wire::write_json(down, KIND_COMMAND, cmd).is_err() {
                inner.down = None;
            }
        }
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
            inner.snap.frame = None;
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

    pub fn set_frame(&self, generation: u64, jpeg: Vec<u8>) {
        let mut inner = self.lock();
        if inner.generation != generation || !inner.snap.surface.is_served() {
            return;
        }
        inner.snap.frame = Some(Arc::new(jpeg));
        inner.snap.frame_seq += 1;
        drop(inner);
        self.changed();
    }
}
