//! Turning whatever the machine's speakers play into what the Opus encoder takes: stereo, 48 kHz,
//! 20 ms frames of interleaved `f32`. The loopback capture hands out the mix format of the output
//! device, which can be 44.1 kHz, or 5.1 or 7.1 channels, in chunks of any length.

use crate::opus_encoder::{FRAME_SAMPLES, SAMPLE_RATE};

/// Weights for folding one input channel into (left, right), by position in the usual Windows
/// order: front left, front right, centre, LFE, back left, back right, side left, side right.
/// Centre goes to both sides at -3 dB, back and side channels to their side at -3 dB, LFE nowhere.
fn channel_weights(index: usize) -> (f32, f32) {
    const HALF_POWER: f32 = std::f32::consts::FRAC_1_SQRT_2;
    match index {
        0 => (1.0, 0.0),
        1 => (0.0, 1.0),
        2 => (HALF_POWER, HALF_POWER),
        3 => (0.0, 0.0),
        i if i % 2 == 0 => (HALF_POWER, 0.0),
        _ => (0.0, HALF_POWER),
    }
}

pub struct Framer {
    in_rate: u32,
    channels: usize,
    /// Per input channel (left weight, right weight), normalised so each side sums to one.
    weights: Vec<(f32, f32)>,
    /// Input frames, already stereo, not yet resampled past.
    history: Vec<[f32; 2]>,
    /// Where the next output sample falls, in input frames from the start of `history`.
    pos: f64,
    /// Stereo 48 kHz samples waiting to fill a 20 ms frame.
    out: Vec<f32>,
}

impl Framer {
    pub fn new(in_rate: u32, channels: usize) -> Result<Framer, String> {
        if in_rate < 8_000 || in_rate > 384_000 || channels == 0 || channels > 8 {
            return Err(format!("{channels} channels at {in_rate} Hz"));
        }
        let weights = if channels == 1 {
            vec![(1.0, 1.0)]
        } else {
            let raw: Vec<(f32, f32)> = (0..channels).map(channel_weights).collect();
            let (sl, sr) = raw.iter().fold((0.0, 0.0), |(a, b), (l, r)| (a + l, b + r));
            raw.iter().map(|(l, r)| (l / sl, r / sr)).collect()
        };
        Ok(Framer { in_rate, channels, weights, history: Vec::new(), pos: 0.0, out: Vec::new() })
    }

    /// Takes interleaved samples in the device's format and returns every 20 ms stereo frame they
    /// complete; what is left over waits for the next call. A trailing partial input frame is
    /// dropped (capture hands out whole frames).
    pub fn push(&mut self, interleaved: &[f32]) -> Vec<Vec<f32>> {
        for frame in interleaved.chunks_exact(self.channels) {
            let (mut l, mut r) = (0.0f32, 0.0f32);
            for (s, (wl, wr)) in frame.iter().zip(&self.weights) {
                l += s * wl;
                r += s * wr;
            }
            self.history.push([l.clamp(-1.0, 1.0), r.clamp(-1.0, 1.0)]);
        }
        if self.in_rate == SAMPLE_RATE {
            for f in self.history.drain(..) {
                self.out.extend_from_slice(&f);
            }
        } else {
            // Linear interpolation: plenty for listening along to a desktop, and no state beyond
            // one input frame of look-behind.
            let step = self.in_rate as f64 / SAMPLE_RATE as f64;
            while self.pos + 1.0 < self.history.len() as f64 {
                let i = self.pos.floor() as usize;
                let frac = (self.pos - i as f64) as f32;
                let (a, b) = (self.history[i], self.history[i + 1]);
                self.out.push(a[0] + (b[0] - a[0]) * frac);
                self.out.push(a[1] + (b[1] - a[1]) * frac);
                self.pos += step;
            }
            let used = (self.pos.floor() as usize).min(self.history.len());
            self.history.drain(..used);
            self.pos -= used as f64;
        }
        let mut frames = Vec::new();
        while self.out.len() >= FRAME_SAMPLES * 2 {
            frames.push(self.out.drain(..FRAME_SAMPLES * 2).collect());
        }
        frames
    }
}

/// 16-bit integer samples as `f32` in -1.0..1.0.
pub fn from_i16(samples: &[i16]) -> Vec<f32> {
    samples.iter().map(|&s| s as f32 / 32768.0).collect()
}

/// 32-bit integer samples (including 24-bit audio left-aligned in 32 bits) as `f32`.
pub fn from_i32(samples: &[i32]) -> Vec<f32> {
    samples.iter().map(|&s| s as f32 / 2_147_483_648.0).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stereo_48k_passes_through_in_exact_20ms_frames() {
        let mut f = Framer::new(48_000, 2).unwrap();
        let input: Vec<f32> = (0..1500 * 2).map(|i| (i % 7) as f32 / 10.0).collect();
        let frames = f.push(&input);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0], input[..1920]);
        // The rest (540 frames) waits; 420 more complete a second frame.
        let more = f.push(&input[..420 * 2]);
        assert_eq!(more.len(), 1);
        assert_eq!(more[0][..1080], input[1920..3000]);
    }

    #[test]
    fn mono_goes_to_both_sides_and_surround_folds_down_evenly() {
        let mut f = Framer::new(48_000, 1).unwrap();
        let frames = f.push(&vec![0.25; FRAME_SAMPLES]);
        assert!(frames[0].chunks_exact(2).all(|p| p == [0.25, 0.25]));
        // 5.1 with sound in the centre only: the same on both sides, quieter than full scale.
        let mut f = Framer::new(48_000, 6).unwrap();
        let six: Vec<f32> = (0..FRAME_SAMPLES).flat_map(|_| [0.0, 0.0, 0.8, 0.9, 0.0, 0.0]).collect();
        let frames = f.push(&six);
        let p = [frames[0][0], frames[0][1]];
        assert!((p[0] - p[1]).abs() < 1e-6 && p[0] > 0.1 && p[0] < 0.8, "{p:?}");
        // Front left only stays on the left.
        let mut f = Framer::new(48_000, 6).unwrap();
        let left: Vec<f32> = (0..FRAME_SAMPLES).flat_map(|_| [0.5, 0.0, 0.0, 0.0, 0.0, 0.0]).collect();
        let frames = f.push(&left);
        assert!(frames[0][0] > 0.1 && frames[0][1] == 0.0);
    }

    #[test]
    fn a_44100_hz_device_is_resampled_to_48000() {
        let mut f = Framer::new(44_100, 2).unwrap();
        // One second at 44.1 kHz, pushed in uneven chunks as capture hands them out.
        let tone: Vec<f32> = (0..44_100).flat_map(|i| { let s = (i as f32 * 440.0 * std::f32::consts::TAU / 44_100.0).sin() * 0.5; [s, s] }).collect();
        let mut frames = Vec::new();
        for chunk in tone.chunks(441 * 2 + 6) {
            frames.extend(f.push(chunk));
        }
        // 48,000 samples a second is 50 frames; the last fraction of a frame may still wait.
        assert!((49..=50).contains(&frames.len()), "{} frames", frames.len());
        let peak = frames.iter().flatten().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(peak > 0.45 && peak <= 0.5, "peak {peak}");
    }

    #[test]
    fn integer_samples_convert_to_full_scale_floats() {
        assert_eq!(from_i16(&[0, -32768, 16384]), vec![0.0, -1.0, 0.5]);
        assert_eq!(from_i32(&[i32::MIN, 0]), vec![-1.0, 0.0]);
        assert!(Framer::new(48_000, 0).is_err() && Framer::new(1_000, 2).is_err());
    }
}
