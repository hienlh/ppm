//! The developer mode's screen: pictures from a generator (a test pattern, or the developer's own
//! desktop), a surface a test script sets, and input that is **reported, never injected**. The
//! developer mode runs on a working PC; a viewer under test must not click on its owner's desktop.
//!
//! Pictures go through the same encoder choice as the real worker (H.264 when the machine's
//! encoder works, JPEG otherwise), so a viewer is tested against real H.264.

use crate::cursor_overlay::{CursorPixels, CursorShape};
use crate::input_approval::Approval;
use crate::picture_encoder::{OpenH264, PictureEncoder};
use crate::protocol::InputEvent;
use crate::quality::{ratio_and_fps, Choice, DEFAULT_TIER};
use crate::session_loop::{Screen, ScreenView};
use crate::surface::SurfaceKind;
use crate::video_feed::{Pending, VideoFeed};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Makes one picture: `(bgra, width, height)`.
pub type FrameSource = Box<dyn Fn(u64, SurfaceKind) -> Option<(Vec<u8>, u32, u32)> + Send + Sync>;
pub type Report = Box<dyn Fn(&str) + Send + Sync>;

struct State {
    surface: SurfaceKind,
    surface_version: u64,
    feed: VideoFeed,
    pictures: u64,
    size: (u32, u32),
    last_frame: Option<Instant>,
    streaming: bool,
    encoder: PictureEncoder,
    cursor_on: bool,
    /// The developer mode's clipboard lives in memory: the owner's real clipboard is never touched.
    clipboard: Option<String>,
    clipboard_reply: Option<Option<String>>,
    /// Privacy mode is only reported: the developer's own screen is never blacked out.
    privacy: (bool, u64),
}

pub struct DevScreen {
    state: Mutex<State>,
    source: FrameSource,
    report: Report,
    codecs: Vec<&'static str>,
    pointer: CursorShape,
}

impl DevScreen {
    /// `open_h264: None` sends JPEG only.
    pub fn new(surface: SurfaceKind, source: FrameSource, report: Report, open_h264: Option<OpenH264>) -> Self {
        let codecs = if open_h264.is_some() { vec!["h264", "jpeg"] } else { vec!["jpeg"] };
        let (ratio, fps) = ratio_and_fps(Choice::Tier(DEFAULT_TIER));
        let state = State { surface, surface_version: 1, feed: VideoFeed::default(), pictures: 0, size: (0, 0), last_frame: None, streaming: false, encoder: PictureEncoder::new(open_h264, ratio, fps), cursor_on: true, clipboard: None, clipboard_reply: None, privacy: (false, 0) };
        Self { state: Mutex::new(state), source, report, codecs, pointer: test_pointer() }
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
        st.encoder.request_keyframe();
    }
}

/// A 640x360 BGRA test pattern: a band per surface kind and a block that moves with each frame,
/// so a viewer under test can tell frames and surfaces apart.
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
    let mut bgra = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let [r, g, b] = if y < 48 { band } else if (block_x..block_x + 64).contains(&x) && (150..214).contains(&y) { [240, 240, 240] } else { [(x / 3) as u8, (y / 2) as u8, 90] };
            bgra.extend_from_slice(&[b, g, r, 255]);
        }
    }
    Some((bgra, w, h))
}

/// A plain arrow, white with a black edge, 11x17 with its tip on the pointer: lets a viewer under
/// test see `cursor{on}` take effect on the test pattern.
pub fn test_pointer() -> CursorShape {
    let (w, h) = (11u32, 17u32);
    let mut bgra = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        // The arrow widens one pixel per row down to row 10; below it, a three-pixel tail.
        let width = if y <= 10 { y + 1 } else { 3 };
        for x in 0..width {
            let edge = x == 0 || x + 1 == width || y == h - 1 || (y == 10 && x >= 2);
            let o = ((y * w + x) * 4) as usize;
            let v = if edge { 0 } else { 255 };
            bgra[o..o + 4].copy_from_slice(&[v, v, v, 255]);
        }
    }
    CursorShape { width: w, height: h, hot_x: 0, hot_y: 0, pixels: CursorPixels::Alpha(bgra) }
}

impl Screen for DevScreen {
    fn view(&self) -> ScreenView {
        let mut st = self.lock();
        let every = Duration::from_millis(1000 / st.encoder.fps().max(1) as u64);
        let due = st.streaming && st.last_frame.is_none_or(|t| t.elapsed() >= every);
        if due {
            st.last_frame = Some(Instant::now());
            if let Some((mut bgra, w, h)) = (self.source)(st.pictures + 1, st.surface) {
                if st.cursor_on {
                    // The pointer drifts across the pattern so a moving pointer can be seen too.
                    let x = ((st.pictures * 7) % w.max(1) as u64) as i32;
                    self.pointer.draw(&mut bgra, w, h, x, (h / 2) as i32);
                }
                st.pictures += 1;
                st.size = (w, h);
                let (units, note) = st.encoder.encode(&bgra, w, h);
                for u in units {
                    st.feed.push(u);
                }
                if let Some(note) = note {
                    (self.report)(&format!(r#"{{"event":"log","line":{}}}"#, serde_json::to_string(&note).unwrap_or_default()));
                }
            }
        }
        let desktop = if matches!(st.surface, SurfaceKind::None | SurfaceKind::Elevated) { "Default" } else { "Winlogon" };
        ScreenView {
            surface: st.surface,
            desktop: Some(desktop.into()),
            surface_version: st.surface_version,
            video_seq: st.feed.last(),
            encoder: st.encoder.name(),
            displays: Vec::new(),
            display: 0,
            width: st.size.0,
            height: st.size.1,
            instance: st.surface_version,
            refused: 0,
            refused_target: 0,
            refused_image: String::new(),
            privacy: st.privacy.0,
            privacy_version: st.privacy.1,
        }
    }

    fn video_since(&self, seen: u64) -> Pending {
        self.lock().feed.since(seen)
    }

    fn keyframe(&self) {
        self.lock().encoder.request_keyframe();
    }

    fn quality(&self, ratio: f64, fps: u32) {
        self.lock().encoder.set_quality(ratio, fps);
    }

    fn codecs(&self) -> Vec<&'static str> {
        self.codecs.clone()
    }

    /// The test pattern is one picture: there is no display to switch to.
    fn select_display(&self, _id: &str) -> bool {
        false
    }

    fn draws_cursor(&self) -> bool {
        true
    }

    fn cursor(&self, on: bool) {
        self.lock().cursor_on = on;
    }

    /// The test pattern makes no sound.
    fn has_audio(&self) -> bool {
        false
    }

    fn audio(&self, _on: bool) {}

    fn audio_last(&self) -> u64 {
        0
    }

    fn audio_since(&self, _seen: u64) -> Vec<(u64, Vec<u8>)> {
        Vec::new()
    }

    fn privacy(&self, on: bool) {
        let mut st = self.lock();
        st.privacy = (on, st.privacy.1 + 1);
        drop(st);
        (self.report)(&format!(r#"{{"event":"privacy","on":{on}}}"#));
    }

    fn clipboard_set(&self, text: &str) {
        self.lock().clipboard = Some(text.to_string());
        (self.report)(&format!(r#"{{"event":"clipboard","dir":"in","chars":{}}}"#, text.chars().count()));
    }

    fn clipboard_pull(&self) {
        let mut st = self.lock();
        st.clipboard_reply = Some(st.clipboard.clone());
    }

    fn clipboard_reply(&self) -> Option<Option<String>> {
        self.lock().clipboard_reply.take()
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

    /// Developer mode never locks the PC: the request is reported, like every input.
    fn can_lock_console(&self) -> bool {
        true
    }

    fn lock_console(&self) {
        (self.report)(r#"{"event":"lock"}"#);
    }

    fn streaming(&self, on: bool) {
        let mut st = self.lock();
        st.streaming = on;
        if on {
            st.encoder.request_keyframe();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media_header::VideoCodec;
    use std::sync::Arc;

    #[test]
    fn the_test_pattern_is_bgra_of_the_stated_size() {
        let (bgra, w, h) = test_pattern(3, SurfaceKind::Uac).unwrap();
        assert_eq!((w, h), (640, 360));
        assert_eq!(bgra.len(), 640 * 360 * 4);
    }

    #[test]
    fn input_is_reported_surfaces_switch_and_jpeg_only_sends_jpeg() {
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let s2 = seen.clone();
        let screen = DevScreen::new(SurfaceKind::Lock, Box::new(test_pattern), Box::new(move |l| s2.lock().unwrap().push(l.to_string())), None);
        assert_eq!(screen.codecs(), vec!["jpeg"]);
        screen.streaming(true);
        assert_eq!(screen.view().video_seq, 1);
        let p = screen.video_since(0);
        assert_eq!((p.units[0].1.codec, p.units[0].1.key), (VideoCodec::Jpeg, true));
        assert_eq!(&p.units[0].1.data[..2], &[0xFF, 0xD8]);
        screen.input(InputEvent::Key { code: "KeyA".into(), down: true }, None);
        screen.set_surface(SurfaceKind::Uac);
        let v = screen.view();
        assert_eq!((v.surface, v.surface_version), (SurfaceKind::Uac, 2));
        assert_eq!(seen.lock().unwrap()[0], r#"{"event":"input","kind":"key","surface":"lock","guarded":false}"#);
    }
}
