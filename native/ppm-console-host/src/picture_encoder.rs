//! Captured BGRA pictures to [`VideoUnit`]s: H.264 when the machine's encoder works, JPEG
//! otherwise. Used by the worker and by the developer mode; the H.264 encoder itself is
//! platform code handed in as [`OpenH264`], so the choice and fallback are tested anywhere.
//!
//! An encoder that fails to open or to encode is given up for the rest of the process: one log
//! line, then JPEG, rather than a picture that flickers between codecs.

use crate::media_header::VideoCodec;
use crate::nv12::{bgra_to_nv12, even};
use crate::video_feed::VideoUnit;

/// One output of an H.264 encoder: one complete Annex-B access unit.
pub struct EncodedFrame {
    pub data: Vec<u8>,
    pub key: bool,
}

pub trait H264Backend: Send {
    fn encode(&mut self, nv12: &[u8], force_key: bool) -> Result<Vec<EncodedFrame>, String>;
    fn set_bitrate(&mut self, kbps: u32);
    fn name(&self) -> String;
}

/// Opens an encoder for `(width, height, fps, kbps)`.
pub type OpenH264 = Box<dyn Fn(u32, u32, u32, u32) -> Result<Box<dyn H264Backend>, String> + Send>;

pub const JPEG_QUALITY: u8 = 70;
/// Below this an H.264 encoder may refuse the size; such tiny captures go as JPEG.
const MIN_H264_SIDE: u32 = 64;

struct Open {
    backend: Box<dyn H264Backend>,
    size: (u32, u32),
    fps: u32,
    kbps: u32,
}

pub struct PictureEncoder {
    open_h264: Option<OpenH264>,
    h264: Option<Open>,
    given_up: bool,
    ratio: f64,
    fps: u32,
    key_pending: bool,
}

impl PictureEncoder {
    /// `open_h264: None` means JPEG only.
    pub fn new(open_h264: Option<OpenH264>, ratio: f64, fps: u32) -> Self {
        Self { open_h264, h264: None, given_up: false, ratio, fps, key_pending: true }
    }

    /// From now on JPEG only: the H.264 encoder is closed and never opened again.
    pub fn jpeg_only(&mut self) {
        self.open_h264 = None;
        self.h264 = None;
        self.key_pending = true;
    }

    pub fn request_keyframe(&mut self) {
        self.key_pending = true;
    }

    /// A key frame is owed: the next picture must be encoded even if nothing on screen changed.
    pub fn key_pending(&self) -> bool {
        self.key_pending
    }

    pub fn set_quality(&mut self, ratio: f64, fps: u32) {
        self.ratio = ratio;
        self.fps = fps.max(1);
    }

    pub fn fps(&self) -> u32 {
        self.fps
    }

    /// What is encoding now, for `stats`.
    pub fn name(&self) -> String {
        match &self.h264 {
            Some(o) => o.backend.name(),
            None if self.open_h264.is_some() && !self.given_up => "h264 (starting)".into(),
            None => "jpeg".into(),
        }
    }

    /// Encodes one picture. Returns the units to send and, when the encoder was given up just
    /// now, why (for the log).
    pub fn encode(&mut self, bgra: &[u8], width: u32, height: u32) -> (Vec<VideoUnit>, Option<String>) {
        let mut note = None;
        if !self.given_up && self.open_h264.is_some() && width >= MIN_H264_SIDE && height >= MIN_H264_SIDE {
            match self.encode_h264(bgra, width, height) {
                Ok(units) => return (units, None),
                Err(e) => {
                    self.h264 = None;
                    self.given_up = true;
                    note = Some(format!("H.264 encoder given up, sending JPEG: {e}"));
                }
            }
        }
        self.key_pending = false;
        let mut jpeg = Vec::new();
        let units = match jpeg_encoder::Encoder::new(&mut jpeg, JPEG_QUALITY).encode(bgra, width as u16, height as u16, jpeg_encoder::ColorType::Bgra) {
            Ok(()) => vec![VideoUnit::jpeg(jpeg, width, height)],
            Err(_) => Vec::new(),
        };
        (units, note)
    }

    fn encode_h264(&mut self, bgra: &[u8], width: u32, height: u32) -> Result<Vec<VideoUnit>, String> {
        let size = (even(width), even(height));
        let kbps = crate::quality::kbps_for(self.ratio, size.0, size.1);
        let reopen = self.h264.as_ref().is_none_or(|o| o.size != size || o.fps != self.fps);
        if reopen {
            self.h264 = None;
            let open = self.open_h264.as_ref().expect("checked by the caller");
            let backend = open(size.0, size.1, self.fps, kbps)?;
            self.h264 = Some(Open { backend, size, fps: self.fps, kbps });
            // A new encoder's first picture is a key frame anyway; asking keeps it explicit.
            self.key_pending = true;
        }
        let o = self.h264.as_mut().expect("opened above");
        if o.kbps != kbps {
            o.backend.set_bitrate(kbps);
            o.kbps = kbps;
        }
        let force = std::mem::take(&mut self.key_pending);
        let frames = o.backend.encode(&bgra_to_nv12(bgra, width, height), force)?;
        Ok(frames.into_iter().map(|f| VideoUnit { codec: VideoCodec::H264, key: f.key, width: size.0, height: size.1, data: f.data }).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct Log {
        opened: Vec<(u32, u32, u32, u32)>,
        forced: Vec<bool>,
        bitrates: Vec<u32>,
    }

    struct Fake {
        log: Arc<Mutex<Log>>,
        fail_after: Option<usize>,
        calls: usize,
    }

    impl H264Backend for Fake {
        fn encode(&mut self, _nv12: &[u8], force_key: bool) -> Result<Vec<EncodedFrame>, String> {
            self.calls += 1;
            if self.fail_after.is_some_and(|n| self.calls > n) {
                return Err("device lost".into());
            }
            self.log.lock().unwrap().forced.push(force_key);
            Ok(vec![EncodedFrame { data: vec![0, 0, 0, 1, if force_key { 0x65 } else { 0x41 }], key: force_key }])
        }
        fn set_bitrate(&mut self, kbps: u32) {
            self.log.lock().unwrap().bitrates.push(kbps);
        }
        fn name(&self) -> String {
            "fake".into()
        }
    }

    fn opener(log: Arc<Mutex<Log>>, open_ok: bool, fail_after: Option<usize>) -> OpenH264 {
        Box::new(move |w, h, fps, kbps| {
            log.lock().unwrap().opened.push((w, h, fps, kbps));
            if open_ok {
                Ok(Box::new(Fake { log: log.clone(), fail_after, calls: 0 }) as Box<dyn H264Backend>)
            } else {
                Err("no encoder".into())
            }
        })
    }

    fn picture(w: u32, h: u32) -> Vec<u8> {
        vec![128; (w * h * 4) as usize]
    }

    #[test]
    fn h264_starts_on_a_key_frame_and_keyframes_are_forced_on_request() {
        let log = Arc::new(Mutex::new(Log::default()));
        let mut e = PictureEncoder::new(Some(opener(log.clone(), true, None)), 1.0, 30);
        let (u, note) = e.encode(&picture(641, 361), 641, 361);
        assert!(note.is_none());
        assert_eq!((u[0].codec, u[0].key, u[0].width, u[0].height), (VideoCodec::H264, true, 640, 360), "odd sizes are cut to even");
        assert!(!e.encode(&picture(641, 361), 641, 361).0[0].key);
        e.request_keyframe();
        assert!(e.key_pending());
        assert!(e.encode(&picture(641, 361), 641, 361).0[0].key);
        assert_eq!(log.lock().unwrap().forced, vec![true, false, true]);
        assert_eq!(e.name(), "fake");
    }

    #[test]
    fn a_new_size_or_frame_rate_reopens_and_a_new_ratio_only_retunes() {
        let log = Arc::new(Mutex::new(Log::default()));
        let mut e = PictureEncoder::new(Some(opener(log.clone(), true, None)), 1.0, 30);
        e.encode(&picture(1920, 1080), 1920, 1080);
        e.set_quality(1.5, 30);
        e.encode(&picture(1920, 1080), 1920, 1080);
        e.set_quality(1.5, 60);
        e.encode(&picture(1920, 1080), 1920, 1080);
        e.encode(&picture(1280, 720), 1280, 720);
        let l = log.lock().unwrap();
        assert_eq!(l.opened, vec![(1920, 1080, 30, 2073), (1920, 1080, 60, 3110), (1280, 720, 60, crate::quality::kbps_for(1.5, 1280, 720))]);
        assert_eq!(l.bitrates, vec![3110]);
    }

    #[test]
    fn an_encoder_that_will_not_open_or_breaks_later_falls_back_to_jpeg_for_good() {
        let log = Arc::new(Mutex::new(Log::default()));
        let mut e = PictureEncoder::new(Some(opener(log.clone(), false, None)), 1.0, 30);
        let (u, note) = e.encode(&picture(640, 360), 640, 360);
        assert_eq!(u[0].codec, VideoCodec::Jpeg);
        assert!(note.unwrap().contains("no encoder"));
        let (u, note) = e.encode(&picture(640, 360), 640, 360);
        assert!(u[0].codec == VideoCodec::Jpeg && note.is_none(), "given up once, said once");
        assert_eq!(log.lock().unwrap().opened.len(), 1, "never retried");
        assert_eq!(e.name(), "jpeg");

        let mut e = PictureEncoder::new(Some(opener(log, true, Some(2))), 1.0, 30);
        assert_eq!(e.encode(&picture(640, 360), 640, 360).0[0].codec, VideoCodec::H264);
        assert_eq!(e.encode(&picture(640, 360), 640, 360).0[0].codec, VideoCodec::H264);
        let (u, note) = e.encode(&picture(640, 360), 640, 360);
        assert!(u[0].codec == VideoCodec::Jpeg && u[0].key && note.unwrap().contains("device lost"));
    }

    #[test]
    fn switching_to_jpeg_only_closes_h264_for_good_and_starts_on_a_key_picture() {
        let log = Arc::new(Mutex::new(Log::default()));
        let mut e = PictureEncoder::new(Some(opener(log.clone(), true, None)), 1.0, 30);
        assert_eq!(e.encode(&picture(640, 360), 640, 360).0[0].codec, VideoCodec::H264);
        e.jpeg_only();
        assert!(e.key_pending());
        let (u, note) = e.encode(&picture(640, 360), 640, 360);
        assert!(u[0].codec == VideoCodec::Jpeg && note.is_none());
        assert_eq!(e.name(), "jpeg");
        assert_eq!(log.lock().unwrap().opened.len(), 1, "never opened again");
    }

    #[test]
    fn jpeg_only_and_tiny_captures_send_jpeg() {
        let mut e = PictureEncoder::new(None, 1.0, 30);
        assert_eq!(e.encode(&picture(640, 360), 640, 360).0[0].codec, VideoCodec::Jpeg);
        let log = Arc::new(Mutex::new(Log::default()));
        let mut e = PictureEncoder::new(Some(opener(log.clone(), true, None)), 1.0, 30);
        assert_eq!(e.encode(&picture(32, 32), 32, 32).0[0].codec, VideoCodec::Jpeg);
        assert!(log.lock().unwrap().opened.is_empty());
    }
}
