//! The Opus encoder for the machine's sound: 48 kHz, 20 ms frames, one packet per frame, sent as
//! the audio frame's payload with no container (security design D14). Built from the pinned
//! libopus in `vendor/opus` (encoder only, by `build.rs`); it only ever sees samples the service
//! captured itself.

use std::ffi::c_void;

pub const SAMPLE_RATE: u32 = 48_000;
/// 20 ms at 48 kHz.
pub const FRAME_SAMPLES: usize = 960;
/// The largest packet Opus produces for one frame.
const MAX_PACKET: usize = 1275;

/// Lowest delay: CELT only, no look-ahead for speech analysis. A viewer hears the machine about
/// as soon as it sees it.
const OPUS_APPLICATION_RESTRICTED_LOWDELAY: i32 = 2051;
const OPUS_SET_BITRATE_REQUEST: i32 = 4002;
const OPUS_OK: i32 = 0;

extern "C" {
    fn opus_encoder_create(fs: i32, channels: i32, application: i32, error: *mut i32) -> *mut c_void;
    fn opus_encoder_destroy(st: *mut c_void);
    fn opus_encode_float(st: *mut c_void, pcm: *const f32, frame_size: i32, data: *mut u8, max_data_bytes: i32) -> i32;
    fn opus_encoder_ctl(st: *mut c_void, request: i32, ...) -> i32;
}

pub struct OpusEncoder {
    st: *mut c_void,
    channels: usize,
}

// The encoder state is only ever used through `&mut self`, by one thread at a time.
unsafe impl Send for OpusEncoder {}

impl OpusEncoder {
    /// `channels`: 1 or 2. `bitrate`: bits per second.
    pub fn new(channels: usize, bitrate: i32) -> Result<OpusEncoder, String> {
        if !(1..=2).contains(&channels) {
            return Err(format!("{channels} channels; Opus here takes 1 or 2"));
        }
        let mut err = 0i32;
        let st = unsafe { opus_encoder_create(SAMPLE_RATE as i32, channels as i32, OPUS_APPLICATION_RESTRICTED_LOWDELAY, &mut err) };
        if st.is_null() || err != OPUS_OK {
            return Err(format!("opus_encoder_create failed ({err})"));
        }
        let enc = OpusEncoder { st, channels };
        if unsafe { opus_encoder_ctl(enc.st, OPUS_SET_BITRATE_REQUEST, bitrate) } != OPUS_OK {
            return Err(format!("the Opus encoder refused a bitrate of {bitrate}"));
        }
        Ok(enc)
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// One 20 ms frame of interleaved samples in -1.0..1.0 (`FRAME_SAMPLES * channels` of them)
    /// into one Opus packet.
    pub fn encode(&mut self, pcm: &[f32]) -> Result<Vec<u8>, String> {
        if pcm.len() != FRAME_SAMPLES * self.channels {
            return Err(format!("{} samples, not one 20 ms frame of {}", pcm.len(), FRAME_SAMPLES * self.channels));
        }
        let mut out = vec![0u8; MAX_PACKET];
        let n = unsafe { opus_encode_float(self.st, pcm.as_ptr(), FRAME_SAMPLES as i32, out.as_mut_ptr(), MAX_PACKET as i32) };
        if n < 0 {
            return Err(format!("opus_encode_float failed ({n})"));
        }
        out.truncate(n as usize);
        Ok(out)
    }
}

impl Drop for OpusEncoder {
    fn drop(&mut self) {
        unsafe { opus_encoder_destroy(self.st) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One stereo frame of a 440 Hz tone, the left channel louder than the right.
    fn tone(frame: usize) -> Vec<f32> {
        (0..FRAME_SAMPLES)
            .flat_map(|i| {
                let t = (frame * FRAME_SAMPLES + i) as f32 / SAMPLE_RATE as f32;
                let s = (t * 440.0 * std::f32::consts::TAU).sin();
                [0.5 * s, 0.2 * s]
            })
            .collect()
    }

    /// The table of contents byte (RFC 6716, 3.1): which mode and frame size, stereo or not, and
    /// how many frames the packet holds.
    fn toc(packet: &[u8]) -> (u8, bool, u8) {
        (packet[0] >> 3, packet[0] & 0x04 != 0, packet[0] & 0x03)
    }

    #[test]
    fn pcm_in_gives_one_celt_fullband_20ms_stereo_packet_per_frame() {
        let mut enc = OpusEncoder::new(2, 96_000).unwrap();
        let mut sizes = Vec::new();
        for f in 0..50 {
            let p = enc.encode(&tone(f)).unwrap();
            let (config, stereo, code) = toc(&p);
            // Configs 28-31 are CELT fullband; 31 is its 20 ms frame. Code 0: one frame.
            assert_eq!((config, stereo, code), (31, true, 0), "frame {f}: toc {:#04x}", p[0]);
            assert!(p.len() > 1 && p.len() <= MAX_PACKET);
            sizes.push(p.len());
        }
        // 96 kbit/s over 20 ms is 240 bytes a packet; allow the encoder its swings.
        let avg = sizes.iter().sum::<usize>() / sizes.len();
        assert!((150..=330).contains(&avg), "average packet {avg} bytes");
    }

    #[test]
    fn silence_costs_far_less_than_sound() {
        let mut enc = OpusEncoder::new(2, 96_000).unwrap();
        let quiet: usize = (0..20).map(|_| enc.encode(&vec![0.0; FRAME_SAMPLES * 2]).unwrap().len()).sum();
        let mut enc = OpusEncoder::new(2, 96_000).unwrap();
        let loud: usize = (0..20).map(|f| enc.encode(&tone(f)).unwrap().len()).sum();
        assert!(quiet * 3 < loud, "silence {quiet} bytes against tone {loud} bytes");
    }

    #[test]
    fn a_wrong_frame_size_or_channel_count_is_refused() {
        assert!(OpusEncoder::new(3, 64_000).is_err());
        let mut enc = OpusEncoder::new(1, 64_000).unwrap();
        assert!(enc.encode(&[0.0; 480]).is_err());
        let (_, stereo, _) = toc(&enc.encode(&[0.0; FRAME_SAMPLES]).unwrap());
        assert!(!stereo, "mono");
    }
}
