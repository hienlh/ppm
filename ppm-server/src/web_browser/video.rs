//! The web browser's picture as H.264 (ppm/90 D): Chrome's screencast JPEGs go through one ffmpeg
//! per streamed viewer, encoded with the encoder Remote Desktop chose, and come back as access
//! units the viewer decodes with WebCodecs.
//!
//! A screencast is variable-rate: a still page sends nothing at all, so a pipeline that holds one
//! frame back shows the picture before last until the page moves again. Measured on ffmpeg 9.1
//! (`/tmp/wb90-kit/ff-lag.mjs`, black/noise JPEGs, output size naming the frame):
//! - `jpeg_pipe`/`image2pipe` input holds one frame (a JPEG ends only where the next begins);
//!   `mpjpeg` with a `Content-Length` per part and the next boundary written right after each part
//!   holds none, with x264 and VAAPI alike;
//! - raw `-f h264` out is not held by ffmpeg, but an Annex-B reader only knows an access unit ended
//!   when the next one starts; FLV puts each packet in a tag with its length, written at once.
//! - ffmpeg's stream probing swallows the very first picture, so it is written twice.

use std::{
    collections::VecDeque,
    process::Stdio,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::Notify,
};

use crate::media_h264::{self, avc1_codec_string, NAL_TYPE_IDR, NAL_TYPE_SPS};

const BOUNDARY: &str = "--ffmpeg\r\n";
/// Pictures waiting for ffmpeg's stdin. More than this and the newest is dropped: ffmpeg is slower
/// than Chrome, and a backlog would only add delay (Chrome is still acked, so it sends the next).
const MAX_WAITING_PICTURES: usize = 2;
/// Without one access unit this long after the first picture went in, the encoder is broken.
const FIRST_UNIT_TIMEOUT: Duration = Duration::from_secs(4);
/// A tag larger than this is no picture of ours: the stream is corrupt.
const MAX_TAG_BYTES: usize = 32 * 1024 * 1024;
const START_CODE: [u8; 4] = [0, 0, 0, 1];

/// What the encoder hands back, in order.
#[derive(Debug, PartialEq)]
pub enum VideoOut {
    /// The stream's `avc1.*` codec string, read from its SPS; comes before the first unit.
    Config { codec: String },
    /// One picture as Annex-B; a key unit carries SPS and PPS in front.
    Unit { bytes: Vec<u8>, is_key: bool },
    /// The encoder stopped or never produced a picture; nothing follows.
    Ended { reason: String },
}

/// Encoders that run on the CPU, with no hardware behind them.
const SOFTWARE_ENCODERS: &[&str] = &["libx264"];
/// The frame rate a software encoder gets in Auto.
pub const SOFTWARE_AUTO_FPS: i64 = 30;

/// What the video stream runs at.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VideoPlan {
    /// Device pixels per CSS pixel of the encoded picture (and of Chrome's).
    pub dpr: f64,
    /// A frame-rate ceiling below the settings' own, if any.
    pub fps_cap: Option<i64>,
}

/// The stream for `encoder` on a viewer of `viewer_dpr`. A software encoder at 2560x1600 and
/// 60 fps takes several cores, so in Auto it gets 1x and `SOFTWARE_AUTO_FPS`. A quality preset
/// (`auto_fps` false) keeps the viewer's own density: its rate is 30 fps or less already.
pub fn video_plan(encoder: &str, auto_fps: bool, viewer_dpr: f64) -> VideoPlan {
    if auto_fps && SOFTWARE_ENCODERS.contains(&encoder) {
        VideoPlan { dpr: 1.0, fps_cap: Some(SOFTWARE_AUTO_FPS) }
    } else {
        VideoPlan { dpr: viewer_dpr, fps_cap: None }
    }
}

/// The encoded picture size for a viewport: CSS px times the viewer's dpr up to Chrome's own scale,
/// even in both directions (4:2:0), at least 16 px.
pub fn picture_size(css_width: i64, css_height: i64, dpr: f64) -> (u32, u32) {
    let scale = dpr.clamp(1.0, super::cdp::MAX_PICTURE_DPR);
    let even = |css: i64| -> u32 {
        let px = (css.max(1) as f64 * scale).round() as u32;
        (px & !1).max(16)
    };
    (even(css_width), even(css_height))
}

/// Flags that keep an encoder from holding pictures back, beside its rate settings.
fn low_latency_args(encoder: &str) -> Vec<String> {
    let a: &[&str] = match encoder {
        "libx264" => &["-tune", "zerolatency"],
        "h264_vaapi" | "h264_qsv" => &["-async_depth", "1"],
        "h264_nvenc" => &["-zerolatency", "1", "-delay", "0"],
        // AMF's default usage ("transcoding") may hold pictures back.
        "h264_amf" => &["-usage", "ultralowlatency"],
        // videotoolbox: `encoder_args` already passes `-realtime 1`.
        _ => &[],
    };
    a.iter().map(|s| s.to_string()).collect()
}

/// ffmpeg's command line: multipart JPEG in, `encoder` at `width`x`height`, FLV out.
pub fn ffmpeg_args(encoder: &str, width: u32, height: u32) -> Vec<String> {
    let mut args: Vec<String> = ["-hide_banner", "-loglevel", "error", "-nostdin"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    args.extend(media_h264::encoder_device_args(encoder));
    for a in [
        "-probesize",
        "32",
        "-analyzeduration",
        "0",
        "-fflags",
        "nobuffer",
        "-f",
        "mpjpeg",
        "-use_wallclock_as_timestamps",
        "1",
        "-i",
        "pipe:0",
    ] {
        args.push(a.into());
    }
    // A JPEG is full-range; H.264 for a browser is limited-range, or colours wash out.
    let scale = format!("scale={width}:{height}:out_range=tv");
    let filter = if encoder == "h264_vaapi" {
        format!("{scale},{}", media_h264::VAAPI_UPLOAD_FILTER)
    } else {
        format!("{scale},format=yuv420p")
    };
    args.extend(["-vf".into(), filter, "-fps_mode".into(), "passthrough".into()]);
    args.extend(media_h264::encoder_args(encoder));
    args.extend(low_latency_args(encoder));
    for a in ["-bf", "0", "-g", "120", "-f", "flv", "-flush_packets", "1", "pipe:1"] {
        args.push(a.into());
    }
    args
}

/// One picture as a part of the multipart stream ffmpeg reads, followed by the next part's
/// boundary so ffmpeg's demuxer hands the picture on without waiting for the next one.
pub fn mpjpeg_part(jpeg: &[u8], first: bool) -> Vec<u8> {
    let head = format!(
        "{}Content-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n",
        if first { BOUNDARY } else { "" },
        jpeg.len()
    );
    let mut out = Vec::with_capacity(head.len() + jpeg.len() + 2 + BOUNDARY.len());
    out.extend_from_slice(head.as_bytes());
    out.extend_from_slice(jpeg);
    out.extend_from_slice(b"\r\n");
    out.extend_from_slice(BOUNDARY.as_bytes());
    out
}

/// Reads ffmpeg's FLV: the AVC sequence header gives SPS and PPS, every video tag one picture.
#[derive(Default)]
pub struct FlvDemuxer {
    buf: Vec<u8>,
    header_done: bool,
    length_size: usize,
    sps: Option<Vec<u8>>,
    pps: Vec<Vec<u8>>,
}

impl FlvDemuxer {
    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<VideoOut>, String> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        let mut pos = 0usize;
        if !self.header_done {
            if self.buf.len() < 13 {
                return Ok(out);
            }
            if &self.buf[..3] != b"FLV" {
                return Err("not an FLV stream".into());
            }
            let header_len = u32::from_be_bytes([self.buf[5], self.buf[6], self.buf[7], self.buf[8]]) as usize;
            if self.buf.len() < header_len + 4 {
                return Ok(out);
            }
            pos = header_len + 4;
            self.header_done = true;
        }
        loop {
            let rest = &self.buf[pos..];
            if rest.len() < 11 {
                break;
            }
            let size = u32::from_be_bytes([0, rest[1], rest[2], rest[3]]) as usize;
            if size > MAX_TAG_BYTES {
                return Err(format!("FLV tag of {size} bytes"));
            }
            if rest.len() < 11 + size + 4 {
                break;
            }
            if rest[0] == 9 {
                let data = rest[11..11 + size].to_vec();
                if let Some(item) = self.video_tag(&data)? {
                    out.push(item);
                }
            }
            pos += 11 + size + 4;
        }
        self.buf.drain(..pos);
        Ok(out)
    }

    fn video_tag(&mut self, data: &[u8]) -> Result<Option<VideoOut>, String> {
        if data.len() < 5 {
            return Ok(None);
        }
        if data[0] & 0x0f != 7 {
            return Err(format!("FLV video codec {} is not AVC", data[0] & 0x0f));
        }
        let body = &data[5..];
        match data[1] {
            0 => self.sequence_header(body).map(Some),
            1 => Ok(self.picture(body, data[0] >> 4 == 1)),
            _ => Ok(None),
        }
    }

    /// AVCDecoderConfigurationRecord: version, profile, compat, level, length size, SPS, PPS.
    fn sequence_header(&mut self, rec: &[u8]) -> Result<VideoOut, String> {
        let bad = || "short AVC sequence header".to_string();
        if rec.len() < 7 {
            return Err(bad());
        }
        self.length_size = (rec[4] & 3) as usize + 1;
        let mut p = 5usize;
        let read_sets = |count: usize, p: &mut usize| -> Result<Vec<Vec<u8>>, String> {
            let mut sets = Vec::new();
            for _ in 0..count {
                let len = u16::from_be_bytes([*rec.get(*p).ok_or_else(bad)?, *rec.get(*p + 1).ok_or_else(bad)?]) as usize;
                let set = rec.get(*p + 2..*p + 2 + len).ok_or_else(bad)?;
                sets.push(set.to_vec());
                *p += 2 + len;
            }
            Ok(sets)
        };
        let sps_count = (rec[p] & 0x1f) as usize;
        p += 1;
        let sps = read_sets(sps_count, &mut p)?;
        let pps_count = *rec.get(p).ok_or_else(bad)? as usize;
        p += 1;
        let pps = read_sets(pps_count, &mut p)?;
        let first = sps.into_iter().next().ok_or("AVC sequence header without SPS")?;
        let codec = avc1_codec_string(&first).ok_or("short SPS")?;
        self.sps = Some(first);
        self.pps = pps;
        Ok(VideoOut::Config { codec })
    }

    /// Length-prefixed NAL units to Annex-B; a key picture gets SPS and PPS in front when the
    /// encoder kept them in the header only (WebCodecs is given no `description`).
    fn picture(&self, body: &[u8], key_flag: bool) -> Option<VideoOut> {
        if self.length_size == 0 {
            return None;
        }
        let mut nals: Vec<&[u8]> = Vec::new();
        let mut p = 0usize;
        while p + self.length_size <= body.len() {
            let mut len = 0usize;
            for b in &body[p..p + self.length_size] {
                len = (len << 8) | *b as usize;
            }
            p += self.length_size;
            let Some(nal) = body.get(p..p + len) else { break };
            if !nal.is_empty() {
                nals.push(nal);
            }
            p += len;
        }
        if nals.is_empty() {
            return None;
        }
        let is_key = key_flag || nals.iter().any(|n| media_h264::nal_type(n) == NAL_TYPE_IDR);
        let mut bytes = Vec::with_capacity(body.len() + 64);
        if is_key && !nals.iter().any(|n| media_h264::nal_type(n) == NAL_TYPE_SPS) {
            for set in self.sps.iter().chain(self.pps.iter()) {
                bytes.extend_from_slice(&START_CODE);
                bytes.extend_from_slice(set);
            }
        }
        for n in nals {
            bytes.extend_from_slice(&START_CODE);
            bytes.extend_from_slice(n);
        }
        Some(VideoOut::Unit { bytes, is_key })
    }
}

/// One ffmpeg encoding one viewer's pictures. Dropping it stops ffmpeg.
pub struct VideoEncoder {
    waiting: Arc<Mutex<VecDeque<Vec<u8>>>>,
    wake: Arc<Notify>,
    stopped: Arc<AtomicBool>,
    stop: Arc<Notify>,
}

impl VideoEncoder {
    /// Starts ffmpeg; `out` is called from the encoder's own tasks, in order, until `Ended` (which
    /// is not sent after `stop`).
    pub fn start(
        ffmpeg: &str,
        encoder: &str,
        width: u32,
        height: u32,
        out: Arc<dyn Fn(VideoOut) + Send + Sync>,
    ) -> Result<Self, String> {
        let mut child = Command::new(ffmpeg)
            .args(ffmpeg_args(encoder, width, height))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("could not start ffmpeg: {e}"))?;
        let mut stdin = child.stdin.take().ok_or("ffmpeg has no stdin")?;
        let mut stdout = child.stdout.take().ok_or("ffmpeg has no stdout")?;
        let mut stderr = child.stderr.take().ok_or("ffmpeg has no stderr")?;

        let me = Self {
            waiting: Arc::new(Mutex::new(VecDeque::new())),
            wake: Arc::new(Notify::new()),
            stopped: Arc::new(AtomicBool::new(false)),
            stop: Arc::new(Notify::new()),
        };
        let ended = Arc::new(AtomicBool::new(false));
        let end = {
            let out = out.clone();
            let ended = ended.clone();
            let stopped = me.stopped.clone();
            let stop = me.stop.clone();
            Arc::new(move |reason: String| {
                if !ended.swap(true, Ordering::SeqCst) && !stopped.load(Ordering::SeqCst) {
                    out(VideoOut::Ended { reason });
                }
                stop.notify_one();
            })
        };
        let (first_in_tx, first_in_rx) = tokio::sync::oneshot::channel::<()>();
        let (first_out_tx, first_out_rx) = tokio::sync::oneshot::channel::<()>();

        // Pictures in. The first is written twice: ffmpeg's probing swallows one.
        let waiting = me.waiting.clone();
        let wake = me.wake.clone();
        let stopped = me.stopped.clone();
        let end_w = end.clone();
        tokio::spawn(async move {
            let mut first_in_tx = Some(first_in_tx);
            loop {
                let next = waiting.lock().unwrap().pop_front();
                let Some(jpeg) = next else {
                    if stopped.load(Ordering::SeqCst) {
                        return;
                    }
                    wake.notified().await;
                    continue;
                };
                let first = first_in_tx.is_some();
                let mut bytes = mpjpeg_part(&jpeg, first);
                if first {
                    bytes.extend_from_slice(&mpjpeg_part(&jpeg, false));
                }
                if let Err(e) = async {
                    stdin.write_all(&bytes).await?;
                    stdin.flush().await
                }
                .await
                {
                    end_w(format!("ffmpeg stopped reading: {e}"));
                    return;
                }
                if let Some(tx) = first_in_tx.take() {
                    let _ = tx.send(());
                }
            }
        });

        // Access units out.
        let out_r = out.clone();
        let end_r = end.clone();
        let stopped_r = me.stopped.clone();
        tokio::spawn(async move {
            let mut demux = FlvDemuxer::default();
            let mut first_out_tx = Some(first_out_tx);
            let mut buf = vec![0u8; 256 * 1024];
            loop {
                let n = match stdout.read(&mut buf).await {
                    Ok(0) | Err(_) => return,
                    Ok(n) => n,
                };
                if stopped_r.load(Ordering::SeqCst) {
                    return;
                }
                match demux.push(&buf[..n]) {
                    Ok(items) => {
                        for item in items {
                            if matches!(item, VideoOut::Unit { .. }) {
                                if let Some(tx) = first_out_tx.take() {
                                    let _ = tx.send(());
                                }
                            }
                            out_r(item);
                        }
                    }
                    Err(e) => {
                        end_r(format!("unreadable encoder output: {e}"));
                        return;
                    }
                }
            }
        });

        // A broken encoder: no picture out after the first one went in.
        let end_t = end.clone();
        tokio::spawn(async move {
            if first_in_rx.await.is_err() {
                return;
            }
            if tokio::time::timeout(FIRST_UNIT_TIMEOUT, first_out_rx).await.is_err() {
                end_t("the encoder produced no picture".into());
            }
        });

        // ffmpeg's exit, or our stop.
        let stop = me.stop.clone();
        let stopped_x = me.stopped.clone();
        let end_x = end.clone();
        tokio::spawn(async move {
            let tail = Arc::new(Mutex::new(String::new()));
            let tail_w = tail.clone();
            let err_task = tokio::spawn(async move {
                let mut b = [0u8; 2048];
                while let Ok(n) = stderr.read(&mut b).await {
                    if n == 0 {
                        break;
                    }
                    let mut t = tail_w.lock().unwrap();
                    t.push_str(&String::from_utf8_lossy(&b[..n]));
                    if t.len() > 2048 {
                        let mut cut = t.len() - 2048;
                        while !t.is_char_boundary(cut) {
                            cut += 1;
                        }
                        t.drain(..cut);
                    }
                }
            });
            let status = tokio::select! {
                _ = stop.notified() => {
                    let _ = child.kill().await;
                    None
                }
                s = child.wait() => s.ok(),
            };
            if stopped_x.load(Ordering::SeqCst) {
                err_task.abort();
                return;
            }
            let _ = tokio::time::timeout(Duration::from_millis(200), err_task).await;
            let tail = tail.lock().unwrap().trim().to_string();
            end_x(if !tail.is_empty() {
                tail
            } else {
                format!("ffmpeg exited ({})", status.and_then(|s| s.code()).unwrap_or(-1))
            });
        });

        Ok(me)
    }

    /// Hands one JPEG to the encoder; false when it was dropped because the encoder is behind.
    pub fn push(&self, jpeg: Vec<u8>) -> bool {
        if self.stopped.load(Ordering::SeqCst) {
            return false;
        }
        let accepted = {
            let mut w = self.waiting.lock().unwrap();
            if w.len() >= MAX_WAITING_PICTURES {
                false
            } else {
                w.push_back(jpeg);
                true
            }
        };
        if accepted {
            self.wake.notify_one();
        }
        accepted
    }

    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        self.waiting.lock().unwrap().clear();
        self.wake.notify_one();
        self.stop.notify_one();
    }
}

impl Drop for VideoEncoder {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tag(kind: u8, data: &[u8]) -> Vec<u8> {
        let mut t = vec![kind];
        t.extend_from_slice(&(data.len() as u32).to_be_bytes()[1..]);
        t.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0]);
        t.extend_from_slice(data);
        t.extend_from_slice(&((11 + data.len()) as u32).to_be_bytes());
        t
    }
    fn flv_header() -> Vec<u8> {
        let mut h = b"FLV\x01\x01".to_vec();
        h.extend_from_slice(&9u32.to_be_bytes());
        h.extend_from_slice(&0u32.to_be_bytes());
        h
    }
    const SPS: [u8; 5] = [0x67, 0x64, 0x00, 0x2a, 0xac];
    const PPS: [u8; 3] = [0x68, 0xee, 0x3c];
    fn seq_header() -> Vec<u8> {
        let mut d = vec![0x17, 0, 0, 0, 0, 1, 0x64, 0x00, 0x2a, 0xff, 0xe1];
        d.extend_from_slice(&(SPS.len() as u16).to_be_bytes());
        d.extend_from_slice(&SPS);
        d.push(1);
        d.extend_from_slice(&(PPS.len() as u16).to_be_bytes());
        d.extend_from_slice(&PPS);
        d
    }
    fn picture(key: bool, nals: &[&[u8]]) -> Vec<u8> {
        let mut d = vec![if key { 0x17 } else { 0x27 }, 1, 0, 0, 0];
        for n in nals {
            d.extend_from_slice(&(n.len() as u32).to_be_bytes());
            d.extend_from_slice(n);
        }
        d
    }

    #[test]
    fn flv_gives_the_codec_then_annex_b_pictures_with_sets_on_the_key() {
        let mut stream = flv_header();
        stream.extend(tag(18, b"onMetaData"));
        stream.extend(tag(9, &seq_header()));
        stream.extend(tag(9, &picture(true, &[&[0x65, 0x88, 0x01]])));
        stream.extend(tag(9, &picture(false, &[&[0x41, 0x9a, 0x02]])));
        let mut d = FlvDemuxer::default();
        let out = d.push(&stream).unwrap();
        assert_eq!(out.len(), 3);
        assert_eq!(out[0], VideoOut::Config { codec: "avc1.64002a".into() });
        let VideoOut::Unit { bytes, is_key: true } = &out[1] else { panic!("{:?}", out[1]) };
        assert_eq!(
            bytes.as_slice(),
            [&START_CODE[..], &SPS, &START_CODE, &PPS, &START_CODE, &[0x65, 0x88, 0x01]].concat().as_slice()
        );
        let VideoOut::Unit { bytes, is_key: false } = &out[2] else { panic!("{:?}", out[2]) };
        assert_eq!(bytes.as_slice(), [&START_CODE[..], &[0x41, 0x9a, 0x02]].concat().as_slice());
    }

    #[test]
    fn flv_split_anywhere_gives_the_same_pictures_and_holds_none_back() {
        let mut stream = flv_header();
        stream.extend(tag(9, &seq_header()));
        let mut ends = Vec::new();
        for i in 0..5u8 {
            stream.extend(tag(9, &picture(i == 0, &[&[if i == 0 { 0x65 } else { 0x41 }, i, i]])));
            ends.push(stream.len());
        }
        for step in [1usize, 2, 7, 13, 64] {
            let mut d = FlvDemuxer::default();
            let mut units = 0;
            let mut p = 0;
            while p < stream.len() {
                let q = (p + step).min(stream.len());
                units += d.push(&stream[p..q]).unwrap().iter().filter(|o| matches!(o, VideoOut::Unit { .. })).count();
                // A picture is out the moment its tag is complete, not when the next one starts.
                assert_eq!(units, ends.iter().filter(|&&e| e <= q).count(), "step {step} at {q}");
                p = q;
            }
            assert_eq!(units, 5);
        }
    }

    #[test]
    fn a_key_picture_that_carries_its_own_sets_gets_no_second_copy() {
        let mut stream = flv_header();
        stream.extend(tag(9, &seq_header()));
        stream.extend(tag(9, &picture(true, &[&SPS, &PPS, &[0x65, 0x01]])));
        let out = FlvDemuxer::default().push(&stream).unwrap();
        let VideoOut::Unit { bytes, .. } = &out[1] else { panic!() };
        assert_eq!(
            bytes.as_slice(),
            [&START_CODE[..], &SPS, &START_CODE, &PPS, &START_CODE, &[0x65, 0x01]].concat().as_slice()
        );
    }

    #[test]
    fn not_flv_or_not_avc_is_an_error() {
        assert!(FlvDemuxer::default().push(b"NOPE0000000000000").is_err());
        let mut stream = flv_header();
        stream.extend(tag(9, &[0x1c, 1, 0, 0, 0, 1]));
        assert!(FlvDemuxer::default().push(&stream).is_err());
    }

    #[test]
    fn a_multipart_picture_ends_with_the_next_boundary() {
        let part = mpjpeg_part(b"JPEG", true);
        assert_eq!(part, b"--ffmpeg\r\nContent-Type: image/jpeg\r\nContent-Length: 4\r\n\r\nJPEG\r\n--ffmpeg\r\n");
        let next = mpjpeg_part(b"JP", false);
        assert_eq!(next, b"Content-Type: image/jpeg\r\nContent-Length: 2\r\n\r\nJP\r\n--ffmpeg\r\n");
    }

    #[test]
    fn picture_size_is_even_and_capped_at_chromes_scale() {
        assert_eq!(picture_size(1280, 800, 1.0), (1280, 800));
        assert_eq!(picture_size(1280, 800, 2.0), (2560, 1600));
        assert_eq!(picture_size(1280, 800, 3.0), (2560, 1600));
        assert_eq!(picture_size(641, 401, 1.5), (962, 602));
        assert_eq!(picture_size(1001, 601, 1.0), (1000, 600));
    }

    #[test]
    fn args_read_multipart_jpeg_and_write_flv_without_holding_pictures() {
        let a = ffmpeg_args("libx264", 2560, 1600).join(" ");
        assert!(a.contains("-f mpjpeg -use_wallclock_as_timestamps 1 -i pipe:0"), "{a}");
        assert!(a.contains("-vf scale=2560:1600:out_range=tv,format=yuv420p"), "{a}");
        assert!(a.contains("-tune zerolatency"), "{a}");
        assert!(a.ends_with("-bf 0 -g 120 -f flv -flush_packets 1 pipe:1"), "{a}");
        let v = ffmpeg_args("h264_vaapi", 1280, 800).join(" ");
        assert!(v.contains("scale=1280:800:out_range=tv,format=nv12,hwupload"), "{v}");
        assert!(v.contains("-async_depth 1"), "{v}");
        let n = ffmpeg_args("h264_nvenc", 1280, 800).join(" ");
        assert!(n.contains("-zerolatency 1 -delay 0"), "{n}");
        let amf = ffmpeg_args("h264_amf", 1280, 800).join(" ");
        assert!(amf.contains("-usage ultralowlatency"), "{amf}");
        let vt = ffmpeg_args("h264_videotoolbox", 1280, 800).join(" ");
        assert_eq!(vt.matches("-realtime").count(), 1, "{vt}");
    }

    use tokio::sync::mpsc;

    #[test]
    fn a_software_encoder_in_auto_runs_at_1x_and_30_fps() {
        assert_eq!(video_plan("libx264", true, 2.0), VideoPlan { dpr: 1.0, fps_cap: Some(30) });
        assert_eq!(picture_size(1280, 800, video_plan("libx264", true, 2.0).dpr), (1280, 800));
        // A preset is the user's own choice: full density, the preset's rate.
        assert_eq!(video_plan("libx264", false, 2.0), VideoPlan { dpr: 2.0, fps_cap: None });
        // Hardware encoders keep the viewer's density and the Auto rate.
        for hw in ["h264_vaapi", "h264_nvenc", "h264_qsv", "h264_amf", "h264_videotoolbox"] {
            assert_eq!(video_plan(hw, true, 2.0), VideoPlan { dpr: 2.0, fps_cap: None }, "{hw}");
        }
        assert_eq!(video_plan("h264_vaapi", true, 1.0).dpr, 1.0);
    }

    async fn next(rx: &mut mpsc::UnboundedReceiver<VideoOut>) -> Option<VideoOut> {
        tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.ok().flatten()
    }

    /// The real ffmpeg, when this host has one with libx264: each picture comes out before the next
    /// one goes in.
    #[tokio::test]
    async fn a_real_encoder_answers_each_picture_before_the_next() {
        let Some(ffmpeg) = media_h264::find_ffmpeg_binary("ffmpeg") else {
            eprintln!("no ffmpeg: skipped");
            return;
        };
        let make = |colour: &str| {
            std::process::Command::new(&ffmpeg)
                .args(["-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i"])
                .arg(format!("color=c={colour}:s=320x200"))
                .args(["-frames:v", "1", "-f", "mjpeg", "pipe:1"])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| o.stdout)
        };
        let (Some(red), Some(blue)) = (make("red"), make("blue")) else {
            eprintln!("ffmpeg cannot make a JPEG: skipped");
            return;
        };
        let (tx, mut rx) = mpsc::unbounded_channel::<VideoOut>();
        let enc = match VideoEncoder::start(&ffmpeg, "libx264", 320, 200, Arc::new(move |o| { let _ = tx.send(o); })) {
            Ok(e) => e,
            Err(e) => {
                eprintln!("{e}: skipped");
                return;
            }
        };
        assert!(enc.push(red.clone()));
        match next(&mut rx).await {
            Some(VideoOut::Config { codec }) => assert!(codec.starts_with("avc1."), "{codec}"),
            Some(VideoOut::Ended { reason }) if reason.contains("libx264") || reason.contains("Unknown encoder") => {
                eprintln!("no libx264: skipped");
                return;
            }
            other => panic!("config expected, got {other:?}"),
        }
        assert!(matches!(next(&mut rx).await, Some(VideoOut::Unit { is_key: true, .. })));
        for jpeg in [blue, red] {
            assert!(enc.push(jpeg));
            assert!(matches!(next(&mut rx).await, Some(VideoOut::Unit { .. })), "a picture per picture");
        }
        enc.stop();
    }
}
