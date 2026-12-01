//! The developer mode's screen: pictures from a generator (a test pattern, or the developer's own
//! desktop), a surface a test script sets, and input that is **reported, never injected**. The
//! developer mode runs on a working PC; a viewer under test must not click on its owner's desktop.

use crate::input_approval::Approval;
use crate::protocol::InputEvent;
use crate::session_loop::{Screen, ScreenView};
use crate::surface::SurfaceKind;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Makes one picture: `(jpeg, width, height)`.
pub type FrameSource = Box<dyn Fn(u64, SurfaceKind) -> Option<(Vec<u8>, u32, u32)> + Send + Sync>;
pub type Report = Box<dyn Fn(&str) + Send + Sync>;

const FRAME_EVERY: Duration = Duration::from_millis(200);

struct State {
    surface: SurfaceKind,
    surface_version: u64,
    frame: Option<Arc<Vec<u8>>>,
    frame_seq: u64,
    size: (u32, u32),
    last_frame: Option<Instant>,
    streaming: bool,
}

pub struct DevScreen {
    state: Mutex<State>,
    source: FrameSource,
    report: Report,
}

impl DevScreen {
    pub fn new(surface: SurfaceKind, source: FrameSource, report: Report) -> Self {
        let state = State { surface, surface_version: 1, frame: None, frame_seq: 0, size: (0, 0), last_frame: None, streaming: false };
        Self { state: Mutex::new(state), source, report }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// What a test script asks for: the console now shows `surface`.
    pub fn set_surface(&self, surface: SurfaceKind) {
        let mut st = self.lock();
        st.surface = surface;
        st.surface_version += 1;
        st.last_frame = None;
    }
}

/// A 640x360 test pattern: a band per surface kind and a block that moves with each frame, so a
/// viewer under test can tell frames and surfaces apart.
pub fn test_pattern(seq: u64, surface: SurfaceKind) -> Option<(Vec<u8>, u32, u32)> {
    let (w, h) = (640u32, 360u32);
    let band = match surface {
        SurfaceKind::None => [40, 120, 60],
        SurfaceKind::Login => [40, 60, 140],
        SurfaceKind::Lock => [90, 40, 140],
        SurfaceKind::Uac => [170, 130, 20],
        SurfaceKind::Elevated => [160, 40, 40],
        SurfaceKind::Secure => [60, 60, 60],
        SurfaceKind::Unknown => [0, 0, 0],
    };
    let block_x = (seq * 16 % (w as u64 - 64)) as u32;
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h {
        for x in 0..w {
            let px = if y < 48 { band } else if (block_x..block_x + 64).contains(&x) && (150..214).contains(&y) { [240, 240, 240] } else { [(x / 3) as u8, (y / 2) as u8, 90] };
            rgb.extend_from_slice(&px);
        }
    }
    let mut out = Vec::new();
    jpeg_encoder::Encoder::new(&mut out, 70).encode(&rgb, w as u16, h as u16, jpeg_encoder::ColorType::Rgb).ok()?;
    Some((out, w, h))
}

impl Screen for DevScreen {
    fn view(&self) -> ScreenView {
        let mut st = self.lock();
        let due = st.streaming && st.last_frame.is_none_or(|t| t.elapsed() >= FRAME_EVERY);
        if due {
            st.last_frame = Some(Instant::now());
            if let Some((jpeg, w, h)) = (self.source)(st.frame_seq + 1, st.surface) {
                st.frame = Some(Arc::new(jpeg));
                st.frame_seq += 1;
                st.size = (w, h);
            }
        }
        let desktop = if matches!(st.surface, SurfaceKind::None | SurfaceKind::Elevated) { "Default" } else { "Winlogon" };
        ScreenView { surface: st.surface, desktop: Some(desktop.into()), surface_version: st.surface_version, frame: st.frame.clone(), frame_seq: st.frame_seq, width: st.size.0, height: st.size.1, instance: st.surface_version, refused: 0, refused_target: 0, refused_image: String::new() }
    }

    fn input(&self, ev: InputEvent, approval: Option<Approval>) {
        let guarded = approval.is_some_and(|a| !a.confirmed);
        let kind = match &ev {
            InputEvent::Pointer { button: Some(_), .. } => "button",
            InputEvent::Pointer { .. } => "move",
            InputEvent::Wheel { .. } => "wheel",
            InputEvent::Key { .. } => "key",
            InputEvent::Text { .. } => "text",
            InputEvent::ReleaseAll => "release-all",
        };
        // The protocol's name for the surface (`desktop`, not the internal `none`).
        let surface = serde_json::to_value(self.lock().surface.to_wire()).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
        (self.report)(&format!(r#"{{"event":"input","kind":"{kind}","surface":"{surface}","guarded":{guarded}}}"#));
    }

    fn sas(&self) -> Result<(), String> {
        (self.report)(r#"{"event":"sas"}"#);
        Ok(())
    }

    fn streaming(&self, on: bool) {
        self.lock().streaming = on;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_test_pattern_is_a_jpeg_of_the_stated_size() {
        let (jpeg, w, h) = test_pattern(3, SurfaceKind::Uac).unwrap();
        assert_eq!((w, h), (640, 360));
        assert_eq!(&jpeg[..2], &[0xFF, 0xD8]);
    }

    #[test]
    fn input_is_reported_and_surfaces_switch_on_request() {
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let s2 = seen.clone();
        let screen = DevScreen::new(SurfaceKind::Lock, Box::new(test_pattern), Box::new(move |l| s2.lock().unwrap().push(l.to_string())));
        screen.streaming(true);
        assert_eq!(screen.view().frame_seq, 1);
        screen.input(InputEvent::Key { code: "KeyA".into(), down: true }, None);
        screen.set_surface(SurfaceKind::Uac);
        let v = screen.view();
        assert_eq!((v.surface, v.surface_version), (SurfaceKind::Uac, 2));
        assert_eq!(seen.lock().unwrap()[0], r#"{"event":"input","kind":"key","surface":"lock","guarded":false}"#);
    }
}
