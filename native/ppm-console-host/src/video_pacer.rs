//! Which pictures one session sends, and when it asks the encoder for a key frame.
//!
//! - The stream starts on a key frame, and so does the picture after a desktop change (the one that
//!   carries the reset flag): a delta frame on a fresh decoder decodes nothing.
//! - Behind by more than one key frame, the session jumps to the newest one.
//! - Congestion is read from `ack`: the age of the oldest picture the viewer has not drawn. A short
//!   spike (a GC pause, one retransmission) drains by itself, so frames are dropped only after the
//!   viewer has been behind for a while; dropping a delta frame breaks every frame after it until
//!   the next key frame, which is why a spike must not cost a frozen picture. Once dropping, the
//!   session sends nothing until the viewer catches up, then restarts from a fresh key frame.
//! - A viewer that never acks is never treated as congested.

use crate::video_feed::{Numbered, Pending, VideoUnit};
use std::collections::VecDeque;
use std::sync::Arc;

/// The viewer is behind once its oldest undrawn picture is this old.
pub const BEHIND_MS: u64 = 1_000;
/// Behind for this long, frames start being dropped.
pub const SUSTAIN_MS: u64 = 1_000;
/// Dropping stops once the oldest undrawn picture is younger than this.
pub const CAUGHT_UP_MS: u64 = 300;
const STATS_EVERY_MS: u64 = 1_000;
/// Sent pictures remembered for acks.
const REMEMBERED: usize = 512;

pub struct ToSend {
    pub unit: Arc<VideoUnit>,
    pub seq: u32,
    pub reset: bool,
}

#[derive(Default)]
pub struct Plan {
    pub send: Vec<ToSend>,
    pub ask_keyframe: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stats {
    pub fps: f32,
    pub kbps: u32,
    pub width: u32,
    pub height: u32,
    pub queue_ms: u32,
    pub dropped: u32,
}

pub struct VideoPacer {
    seen: u64,
    next_seq: u32,
    need_key: bool,
    reset_pending: bool,
    /// (seq, sent at) of pictures not yet acked.
    in_flight: VecDeque<(u32, u64)>,
    acked_once: bool,
    behind_since: Option<u64>,
    dropping: bool,
    // Since the last stats.
    window_start: u64,
    frames: u32,
    bytes: u64,
    dropped: u32,
    last_size: (u32, u32),
}

impl VideoPacer {
    /// `seen`: the feed's newest picture when the session starts. Older ones belong to nobody.
    pub fn new(seen: u64, now: u64) -> Self {
        Self {
            seen,
            next_seq: 0,
            need_key: true,
            reset_pending: false,
            in_flight: VecDeque::new(),
            acked_once: false,
            behind_since: None,
            dropping: false,
            window_start: now,
            frames: 0,
            bytes: 0,
            dropped: 0,
            last_size: (0, 0),
        }
    }

    /// Number of the newest picture already handled.
    pub fn seen(&self) -> u64 {
        self.seen
    }

    /// The desktop changed: the next picture sent is a key frame and tells the viewer to reset.
    pub fn surface_changed(&mut self) {
        self.need_key = true;
        self.reset_pending = true;
    }

    /// The viewer asked for a key frame (its decoder failed): send nothing more until one comes.
    pub fn keyframe_requested(&mut self) {
        self.need_key = true;
    }

    pub fn ack(&mut self, seq: u32) {
        // Everything up to and including `seq` was drawn (sequence numbers wrap).
        while let Some(&(s, _)) = self.in_flight.front() {
            if (seq.wrapping_sub(s) as i32) >= 0 {
                self.in_flight.pop_front();
            } else {
                break;
            }
        }
        self.acked_once = true;
    }

    fn oldest_undrawn_ms(&self, now: u64) -> u64 {
        self.in_flight.front().map(|&(_, t)| now.saturating_sub(t)).unwrap_or(0)
    }

    pub fn plan(&mut self, pending: Pending, now: u64) -> Plan {
        let mut plan = Plan::default();
        let mut units: Vec<Numbered> = pending.units;
        if let Some((n, _)) = units.last() {
            self.seen = *n;
        }
        if pending.gap && !self.need_key {
            self.need_key = true;
            plan.ask_keyframe = true;
        }
        // Congestion, judged only for viewers that ack.
        let age = self.oldest_undrawn_ms(now);
        if self.acked_once {
            if self.dropping {
                if age < CAUGHT_UP_MS {
                    self.dropping = false;
                    self.need_key = true;
                    plan.ask_keyframe = true;
                }
            } else if age >= BEHIND_MS {
                let since = *self.behind_since.get_or_insert(now);
                if now.saturating_sub(since) >= SUSTAIN_MS {
                    self.dropping = true;
                    self.behind_since = None;
                }
            } else {
                self.behind_since = None;
            }
        }
        if self.dropping {
            self.dropped += units.len() as u32;
            return plan;
        }
        // Start from the newest key frame waiting, if there is more than one picture to send.
        if let Some(k) = units.iter().rposition(|(_, u)| u.key) {
            if k > 0 && (self.need_key || units.len() > 1) {
                self.dropped += k as u32;
                units.drain(..k);
            }
        }
        for (_, unit) in units {
            if self.need_key && !unit.key {
                self.dropped += 1;
                continue;
            }
            self.need_key = false;
            let seq = self.next_seq;
            self.next_seq = self.next_seq.wrapping_add(1);
            plan.send.push(ToSend { unit, seq, reset: std::mem::take(&mut self.reset_pending) });
        }
        plan
    }

    /// A picture actually went out.
    pub fn sent(&mut self, seq: u32, unit: &VideoUnit, now: u64) {
        self.in_flight.push_back((seq, now));
        while self.in_flight.len() > REMEMBERED {
            self.in_flight.pop_front();
        }
        self.frames += 1;
        self.bytes += unit.data.len() as u64;
        self.last_size = (unit.width, unit.height);
    }

    /// About once a second: what the last window looked like.
    pub fn stats(&mut self, now: u64) -> Option<Stats> {
        let span = now.saturating_sub(self.window_start);
        if span < STATS_EVERY_MS {
            return None;
        }
        let s = Stats {
            fps: (self.frames as f64 * 1000.0 / span as f64) as f32,
            kbps: (self.bytes * 8 / span) as u32,
            width: self.last_size.0,
            height: self.last_size.1,
            queue_ms: self.oldest_undrawn_ms(now).min(u32::MAX as u64) as u32,
            dropped: self.dropped,
        };
        self.window_start = now;
        self.frames = 0;
        self.bytes = 0;
        self.dropped = 0;
        Some(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media_header::VideoCodec;
    use crate::video_feed::VideoFeed;

    fn unit(key: bool) -> VideoUnit {
        VideoUnit { codec: VideoCodec::H264, key, width: 640, height: 360, data: vec![0; 100] }
    }

    /// Feeds `pictures` (true = key) and plans once; returns the keys of what was sent.
    fn run(p: &mut VideoPacer, feed: &mut VideoFeed, pictures: &[bool], now: u64) -> (Vec<bool>, bool) {
        for &k in pictures {
            feed.push(unit(k));
        }
        let seen = p.seen;
        let plan = p.plan(feed.since(seen), now);
        for s in &plan.send {
            p.sent(s.seq, &s.unit, now);
        }
        (plan.send.iter().map(|s| s.unit.key).collect(), plan.ask_keyframe)
    }

    #[test]
    fn the_stream_starts_on_a_key_frame_and_old_pictures_are_not_sent() {
        let mut feed = VideoFeed::default();
        feed.push(unit(true));
        let mut p = VideoPacer::new(feed.last(), 0);
        assert_eq!(run(&mut p, &mut feed, &[false, false], 10).0, Vec::<bool>::new(), "deltas without their key frame");
        assert_eq!(run(&mut p, &mut feed, &[true, false], 20).0, vec![true, false]);
        assert_eq!(run(&mut p, &mut feed, &[false], 30).0, vec![false]);
    }

    #[test]
    fn a_desktop_change_resets_on_a_key_frame() {
        let mut feed = VideoFeed::default();
        let mut p = VideoPacer::new(0, 0);
        run(&mut p, &mut feed, &[true, false], 0);
        p.surface_changed();
        feed.push(unit(false));
        feed.push(unit(true));
        let plan = p.plan(feed.since(p.seen), 10);
        assert_eq!(plan.send.len(), 1);
        assert!(plan.send[0].unit.key && plan.send[0].reset, "the reset rides on the key frame");
    }

    #[test]
    fn behind_by_several_pictures_jumps_to_the_newest_key_frame() {
        let mut feed = VideoFeed::default();
        let mut p = VideoPacer::new(0, 0);
        run(&mut p, &mut feed, &[true], 0);
        assert_eq!(run(&mut p, &mut feed, &[false, false, true, false], 10).0, vec![true, false]);
        // Several JPEGs waiting: only the newest goes.
        let jpegs = (0..3).map(|_| VideoUnit::jpeg(vec![1], 4, 4)).collect::<Vec<_>>();
        for j in jpegs {
            feed.push(j);
        }
        let plan = p.plan(feed.since(p.seen), 20);
        assert_eq!(plan.send.len(), 1);
    }

    #[test]
    fn a_gap_in_the_feed_waits_for_a_key_frame_and_asks_for_one() {
        let mut feed = VideoFeed::default();
        let mut p = VideoPacer::new(0, 0);
        run(&mut p, &mut feed, &[true], 0);
        for _ in 0..crate::video_feed::MAX_UNITS + 3 {
            feed.push(unit(false));
        }
        let plan = p.plan(feed.since(p.seen), 10);
        assert!(plan.send.is_empty() && plan.ask_keyframe);
        assert_eq!(run(&mut p, &mut feed, &[true], 20).0, vec![true]);
    }

    #[test]
    fn a_short_spike_drops_nothing_but_lasting_congestion_does_until_the_viewer_catches_up() {
        let mut feed = VideoFeed::default();
        let mut p = VideoPacer::new(0, 0);
        run(&mut p, &mut feed, &[true], 0);
        p.ack(0);
        // The viewer stops acking: 1.5 s behind, but for less than SUSTAIN_MS.
        for t in (100..=1_500).step_by(100) {
            assert_eq!(run(&mut p, &mut feed, &[false], t).0.len(), 1, "a spike is not dropped (t={t})");
        }
        // Still behind well past BEHIND_MS + SUSTAIN_MS: dropping.
        let mut t = 1_600;
        while run(&mut p, &mut feed, &[false], t).0.len() == 1 {
            t += 100;
            assert!(t < 3_000, "lasting congestion must drop frames");
        }
        assert!(t >= 100 + BEHIND_MS + SUSTAIN_MS - 100);
        assert_eq!(run(&mut p, &mut feed, &[true, false], t + 100).0, Vec::<bool>::new(), "nothing while dropping, key frames included");
        // The viewer catches up: one key frame is asked for, then the stream restarts on it.
        p.ack(u32::MAX / 2);
        let (sent, ask) = run(&mut p, &mut feed, &[false], t + 200);
        assert!(sent.is_empty() && ask);
        assert_eq!(run(&mut p, &mut feed, &[true, false], t + 300).0, vec![true, false]);
        let s = p.stats(t + 300).unwrap();
        assert!(s.dropped > 0 && s.fps > 0.0 && s.width == 640);
    }

    #[test]
    fn a_viewer_that_never_acks_is_never_congested() {
        let mut feed = VideoFeed::default();
        let mut p = VideoPacer::new(0, 0);
        for t in 0..50 {
            assert_eq!(run(&mut p, &mut feed, &[t % 15 == 0], t * 200).0.len(), 1);
        }
    }

    #[test]
    fn acks_wrap_and_stats_come_once_a_second() {
        let mut p = VideoPacer::new(0, 0);
        p.next_seq = u32::MAX - 1;
        let u = unit(true);
        for t in 0..4 {
            let s = p.next_seq;
            p.next_seq = p.next_seq.wrapping_add(1);
            p.sent(s, &u, t);
        }
        p.ack(0);
        assert_eq!(p.in_flight.len(), 1, "MAX-1, MAX and 0 drawn; 1 still out");
        assert!(p.stats(500).is_none());
        let s = p.stats(1_000).unwrap();
        assert_eq!((s.fps, s.kbps), (4.0, 3));
        assert!(p.stats(1_500).is_none());
    }
}
