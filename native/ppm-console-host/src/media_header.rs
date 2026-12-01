//! Fixed binary headers at the front of a sealed `video` or `audio` frame's plaintext. Binary rather
//! than JSON because there are 30-60 of them a second and the viewer reads them with a `DataView`.
//! All integers are big-endian.

pub const VIDEO_HEADER_LEN: usize = 24;
pub const AUDIO_HEADER_LEN: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum VideoCodec {
    Jpeg = 1,
    /// One complete Annex-B access unit: every slice of the picture, never a partial one.
    H264 = 2,
}

/// Can be decoded on its own. For H.264 the access unit carries SPS and PPS before the IDR slices.
pub const VIDEO_FLAG_KEY: u8 = 0x01;
/// First frame after the captured desktop or display changed: the viewer resets its decoder.
pub const VIDEO_FLAG_RESET: u8 = 0x02;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoHeader {
    pub codec: VideoCodec,
    pub flags: u8,
    /// Index into the `displays` list of the latest `session`/`displays` message.
    pub display: u16,
    /// Increases by one per video frame sent; what `ack` refers to.
    pub seq: u32,
    /// Capture time in microseconds on the service's monotonic clock.
    pub ts_us: u64,
    pub width: u16,
    pub height: u16,
}

impl VideoHeader {
    pub fn encode(&self) -> [u8; VIDEO_HEADER_LEN] {
        let mut b = [0u8; VIDEO_HEADER_LEN];
        b[0] = self.codec as u8;
        b[1] = self.flags;
        b[2..4].copy_from_slice(&self.display.to_be_bytes());
        b[4..8].copy_from_slice(&self.seq.to_be_bytes());
        b[8..16].copy_from_slice(&self.ts_us.to_be_bytes());
        b[16..18].copy_from_slice(&self.width.to_be_bytes());
        b[18..20].copy_from_slice(&self.height.to_be_bytes());
        b
    }

    pub fn decode(b: &[u8]) -> Result<Self, String> {
        if b.len() < VIDEO_HEADER_LEN {
            return Err("video frame shorter than its header".into());
        }
        let codec = match b[0] {
            1 => VideoCodec::Jpeg,
            2 => VideoCodec::H264,
            other => return Err(format!("unknown video codec {other}")),
        };
        if b[20..24] != [0, 0, 0, 0] {
            return Err("reserved video header bytes must be zero".into());
        }
        Ok(Self {
            codec,
            flags: b[1],
            display: u16::from_be_bytes([b[2], b[3]]),
            seq: u32::from_be_bytes([b[4], b[5], b[6], b[7]]),
            ts_us: u64::from_be_bytes(b[8..16].try_into().expect("8 bytes")),
            width: u16::from_be_bytes([b[16], b[17]]),
            height: u16::from_be_bytes([b[18], b[19]]),
        })
    }
}

/// Opus at 48 kHz, one packet (normally 20 ms) per frame, no container.
pub const AUDIO_CODEC_OPUS: u8 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioHeader {
    pub codec: u8,
    pub channels: u8,
    pub seq: u32,
    pub ts_us: u64,
}

impl AudioHeader {
    pub fn encode(&self) -> [u8; AUDIO_HEADER_LEN] {
        let mut b = [0u8; AUDIO_HEADER_LEN];
        b[0] = self.codec;
        b[1] = self.channels;
        b[4..8].copy_from_slice(&self.seq.to_be_bytes());
        b[8..16].copy_from_slice(&self.ts_us.to_be_bytes());
        b
    }

    pub fn decode(b: &[u8]) -> Result<Self, String> {
        if b.len() < AUDIO_HEADER_LEN {
            return Err("audio frame shorter than its header".into());
        }
        if b[0] != AUDIO_CODEC_OPUS {
            return Err(format!("unknown audio codec {}", b[0]));
        }
        if b[2..4] != [0, 0] {
            return Err("reserved audio header bytes must be zero".into());
        }
        Ok(Self {
            codec: b[0],
            channels: b[1],
            seq: u32::from_be_bytes([b[4], b[5], b[6], b[7]]),
            ts_us: u64::from_be_bytes(b[8..16].try_into().expect("8 bytes")),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_and_audio_headers_round_trip() {
        let v = VideoHeader { codec: VideoCodec::H264, flags: VIDEO_FLAG_KEY, display: 1, seq: 42, ts_us: 9, width: 1920, height: 1080 };
        assert_eq!(VideoHeader::decode(&v.encode()).unwrap(), v);
        let a = AudioHeader { codec: AUDIO_CODEC_OPUS, channels: 2, seq: 7, ts_us: 20_000 };
        assert_eq!(AudioHeader::decode(&a.encode()).unwrap(), a);
    }

    #[test]
    fn unknown_codecs_and_dirty_reserved_bytes_are_refused() {
        let mut v = VideoHeader { codec: VideoCodec::Jpeg, flags: 0, display: 0, seq: 0, ts_us: 0, width: 1, height: 1 }.encode();
        v[23] = 1;
        assert!(VideoHeader::decode(&v).is_err());
        v[23] = 0;
        v[0] = 9;
        assert!(VideoHeader::decode(&v).is_err());
        assert!(AudioHeader::decode(&[2u8; AUDIO_HEADER_LEN]).is_err());
    }
}
