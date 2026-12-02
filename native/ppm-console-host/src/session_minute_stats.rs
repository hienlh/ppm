//! One log line a minute for each session saying how the picture and the input went, so a slow
//! session can be told apart from a busy machine afterwards (the viewer sees the same figures once a
//! second, but nothing kept them). Nothing in the line names the viewer, the device or the account.

use crate::video_pacer::Stats;

/// A line is written this often while the session lasts.
pub const EVERY_MS: u64 = 60_000;
/// When the session ends, what is left of the minute is written only if it covers at least this.
const LAST_LINE_MIN_MS: u64 = 5_000;

pub struct MinuteStats {
    start: u64,
    seconds: u32,
    fps_sum: f64,
    fps_min: Option<f32>,
    kbps_sum: u64,
    queue_max: u32,
    frames_dropped: u32,
    input_sent: u32,
    input_dropped: u32,
    size: (u32, u32),
    encoder: String,
}

impl MinuteStats {
    pub fn new(now: u64) -> Self {
        Self { start: now, seconds: 0, fps_sum: 0.0, fps_min: None, kbps_sum: 0, queue_max: 0, frames_dropped: 0, input_sent: 0, input_dropped: 0, size: (0, 0), encoder: String::new() }
    }

    /// One second's figures, as sent to the viewer.
    pub fn second(&mut self, s: &Stats, encoder: &str) {
        self.seconds += 1;
        self.fps_sum += s.fps as f64;
        self.fps_min = Some(self.fps_min.map_or(s.fps, |m| m.min(s.fps)));
        self.kbps_sum += s.kbps as u64;
        self.queue_max = self.queue_max.max(s.queue_ms);
        self.frames_dropped += s.dropped;
        if s.width != 0 {
            self.size = (s.width, s.height);
        }
        if self.encoder != encoder {
            self.encoder = encoder.to_string();
        }
    }

    /// An input event was handed to the console.
    pub fn input_sent(&mut self) {
        self.input_sent += 1;
    }

    /// An input event was refused (not allowed on this surface or path, or over the rate limit).
    pub fn input_dropped(&mut self) {
        self.input_dropped += 1;
    }

    /// The line to write once a minute has passed since the last one; the next minute starts.
    pub fn due(&mut self, now: u64) -> Option<String> {
        (now.saturating_sub(self.start) >= EVERY_MS).then(|| self.take(now))
    }

    /// The line for what is left when the session ends, unless it is only a few seconds.
    pub fn last(&mut self, now: u64) -> Option<String> {
        (now.saturating_sub(self.start) >= LAST_LINE_MIN_MS).then(|| self.take(now))
    }

    fn take(&mut self, now: u64) -> String {
        let span_s = now.saturating_sub(self.start) / 1000;
        let fps = match self.fps_min {
            Some(min) => format!("fps min {min:.1} avg {:.1}", self.fps_sum / self.seconds as f64),
            None => "fps -".to_string(),
        };
        let kbps = if self.seconds > 0 { self.kbps_sum / self.seconds as u64 } else { 0 };
        let encoder = if self.encoder.is_empty() { "-" } else { self.encoder.as_str() };
        let line = format!(
            "stats {span_s} s: {fps}, {kbps} kbps, queue max {} ms, {} frames dropped, input {} sent {} dropped, {encoder} {}x{}",
            self.queue_max, self.frames_dropped, self.input_sent, self.input_dropped, self.size.0, self.size.1
        );
        let (encoder, size) = (std::mem::take(&mut self.encoder), self.size);
        *self = Self { encoder, size, ..Self::new(now) };
        line
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(fps: f32, queue_ms: u32, dropped: u32) -> Stats {
        Stats { fps, kbps: 2000, width: 1920, height: 1080, queue_ms, dropped }
    }

    #[test]
    fn a_line_a_minute_with_the_worst_and_average_figures() {
        let mut m = MinuteStats::new(1_000);
        m.second(&st(30.0, 40, 0), "h264 hardware");
        m.second(&st(10.0, 900, 2), "h264 hardware");
        m.input_sent();
        m.input_sent();
        m.input_dropped();
        assert_eq!(m.due(60_999), None, "not a minute yet");
        let line = m.due(61_000).unwrap();
        assert_eq!(line, "stats 60 s: fps min 10.0 avg 20.0, 2000 kbps, queue max 900 ms, 2 frames dropped, input 2 sent 1 dropped, h264 hardware 1920x1080");
        // The next minute starts empty, keeping the encoder and size it last saw.
        assert_eq!(m.due(61_500), None);
        assert_eq!(m.due(121_000).unwrap(), "stats 60 s: fps -, 0 kbps, queue max 0 ms, 0 frames dropped, input 0 sent 0 dropped, h264 hardware 1920x1080");
    }

    #[test]
    fn the_last_line_only_covers_a_few_seconds_or_more() {
        let mut m = MinuteStats::new(0);
        assert_eq!(m.last(4_999), None);
        m.second(&st(25.0, 10, 0), "jpeg");
        assert!(m.last(12_000).unwrap().starts_with("stats 12 s: fps min 25.0 avg 25.0"));
    }

    /// Only figures and the encoder's name: no device, address or account can end up in it.
    #[test]
    fn the_line_holds_nothing_about_who_is_watching() {
        let mut m = MinuteStats::new(0);
        m.second(&st(30.0, 0, 0), "h264 hardware");
        let line = m.due(EVERY_MS).unwrap();
        assert!(!line.contains('@') && !line.contains(".ts.net") && !line.contains("100."), "{line}");
    }
}
