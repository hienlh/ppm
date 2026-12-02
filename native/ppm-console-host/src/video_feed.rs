//! Encoded pictures on their way from the worker to the viewer. An H.264 delta frame only decodes
//! on top of every frame before it, so pictures are kept **in order** (a short queue), not just the
//! latest one; the session decides what to send and what to skip (`video_pacer`).

use crate::media_header::VideoCodec;
use std::collections::VecDeque;
use std::sync::Arc;

/// One encoded picture: a JPEG, or one complete H.264 Annex-B access unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoUnit {
    pub codec: VideoCodec,
    /// Decodes on its own: every JPEG, an H.264 IDR with SPS/PPS.
    pub key: bool,
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// Bytes before the picture when a unit crosses the worker pipe.
const UNIT_HEADER: usize = 6;

impl VideoUnit {
    pub fn jpeg(data: Vec<u8>, width: u32, height: u32) -> Self {
        Self { codec: VideoCodec::Jpeg, key: true, width, height, data }
    }

    /// `codec u8 · key u8 · width u16 LE · height u16 LE`, then the picture.
    pub fn to_wire(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(UNIT_HEADER + self.data.len());
        out.push(self.codec as u8);
        out.push(u8::from(self.key));
        out.extend_from_slice(&(self.width.min(u16::MAX as u32) as u16).to_le_bytes());
        out.extend_from_slice(&(self.height.min(u16::MAX as u32) as u16).to_le_bytes());
        out.extend_from_slice(&self.data);
        out
    }

    pub fn from_wire(mut b: Vec<u8>) -> Result<Self, String> {
        if b.len() <= UNIT_HEADER {
            return Err("video unit too short".into());
        }
        let codec = match b[0] {
            1 => VideoCodec::Jpeg,
            2 => VideoCodec::H264,
            other => return Err(format!("unknown video codec {other}")),
        };
        let key = match b[1] {
            0 => false,
            1 => true,
            other => return Err(format!("bad key flag {other}")),
        };
        let width = u16::from_le_bytes([b[2], b[3]]) as u32;
        let height = u16::from_le_bytes([b[4], b[5]]) as u32;
        let data = b.split_off(UNIT_HEADER);
        Ok(Self { codec, key, width, height, data })
    }
}

/// At most this many pictures (or bytes) wait; a session that falls further behind starts again
/// from the next key frame.
pub const MAX_UNITS: usize = 120;
pub const MAX_BYTES: usize = 32 * 1024 * 1024;

pub type Numbered = (u64, Arc<VideoUnit>);

/// What a session has not seen yet.
pub struct Pending {
    pub units: Vec<Numbered>,
    /// Pictures after the session's last one were already thrown away: what follows cannot be
    /// decoded until the next key frame.
    pub gap: bool,
}

#[derive(Default)]
pub struct VideoFeed {
    units: VecDeque<Numbered>,
    bytes: usize,
    last: u64,
}

impl VideoFeed {
    pub fn push(&mut self, unit: VideoUnit) -> u64 {
        self.last += 1;
        self.bytes += unit.data.len();
        self.units.push_back((self.last, Arc::new(unit)));
        while self.units.len() > MAX_UNITS || (self.bytes > MAX_BYTES && self.units.len() > 1) {
            if let Some((_, u)) = self.units.pop_front() {
                self.bytes -= u.data.len();
            }
        }
        self.last
    }

    /// Forget what is queued (the worker went away); numbering carries on.
    pub fn clear(&mut self) {
        self.units.clear();
        self.bytes = 0;
    }

    pub fn last(&self) -> u64 {
        self.last
    }

    pub fn since(&self, seen: u64) -> Pending {
        let units: Vec<Numbered> = self.units.iter().filter(|(n, _)| *n > seen).cloned().collect();
        let first_kept = self.units.front().map(|(n, _)| *n).unwrap_or(self.last + 1);
        let gap = seen < self.last && first_kept > seen + 1;
        Pending { units, gap }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h264(key: bool, n: usize) -> VideoUnit {
        VideoUnit { codec: VideoCodec::H264, key, width: 1920, height: 1080, data: vec![0; n] }
    }

    #[test]
    fn units_cross_the_pipe_unchanged_and_bad_ones_are_refused() {
        let u = h264(true, 5);
        assert_eq!(VideoUnit::from_wire(u.to_wire()).unwrap(), u);
        assert!(VideoUnit::from_wire(vec![2, 1, 0, 0, 0, 0]).is_err(), "no picture");
        assert!(VideoUnit::from_wire(vec![9, 1, 0, 0, 0, 0, 1]).is_err(), "unknown codec");
        assert!(VideoUnit::from_wire(vec![2, 7, 0, 0, 0, 0, 1]).is_err(), "bad key flag");
    }

    #[test]
    fn the_feed_keeps_order_and_reports_a_gap_after_overflow() {
        let mut f = VideoFeed::default();
        f.push(h264(true, 1));
        f.push(h264(false, 1));
        let p = f.since(0);
        assert_eq!(p.units.iter().map(|(n, _)| *n).collect::<Vec<_>>(), vec![1, 2]);
        assert!(!p.gap);
        assert!(f.since(2).units.is_empty() && !f.since(2).gap);
        for _ in 0..MAX_UNITS + 5 {
            f.push(h264(false, 1));
        }
        assert!(f.since(2).gap, "pictures 3.. were partly thrown away");
        assert!(!f.since(f.last() - 1).gap);
        f.clear();
        assert!(f.since(f.last()).units.is_empty());
        assert!(f.since(f.last() - 3).gap, "cleared pictures are a gap too");
    }

    #[test]
    fn the_byte_cap_holds_but_one_unit_always_stays() {
        let mut f = VideoFeed::default();
        f.push(h264(true, MAX_BYTES / 2));
        f.push(h264(false, MAX_BYTES / 2 + 10));
        assert_eq!(f.since(0).units.len(), 1);
        f.push(h264(true, MAX_BYTES + 1));
        assert_eq!(f.since(0).units.len(), 1, "a single oversized picture is still kept");
    }
}
