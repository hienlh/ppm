//! Shortens the long silences Supertonic leaves in its own output (TS `speech-pauses.ts`), and the sample encodings the
//! speech process writes. Measured on a four-sentence Vietnamese answer, 10.4 s of the 25.4 s it made was silence: 1.1-2.7
//! s after almost every comma and full stop, which is what made a reply sound halting. `silence_scale` does not change
//! them, so they are trimmed here, after generation.
//!
//! Works on 10 ms frames: a run of frames whose RMS stays under `threshold` and lasts longer than `max_pause_sec` is cut
//! down to `keep_sec`, taken from the middle of the run so both edges of the speech around it keep their natural fade.
//! Silence at the very start and end is cut to `edge_sec`.

#[derive(Clone, Copy, Debug)]
pub(crate) struct PauseOptions {
    /// RMS below which a frame counts as silent (0.018 ≈ -35 dBFS).
    pub threshold: f32,
    /// A silence longer than this is shortened.
    pub max_pause_sec: f32,
    /// What a shortened silence keeps.
    pub keep_sec: f32,
    /// What is kept of the silence before the first sound and after the last.
    pub edge_sec: f32,
}

/// Chosen by ear and by measurement on the same answer: cutting at 0.5 s took its silence from 10.4 s to 3.3 s with every
/// word still there; cutting harder (0.25 s) ran clauses into each other.
pub(crate) const DEFAULT_PAUSES: PauseOptions = PauseOptions { threshold: 0.018, max_pause_sec: 0.5, keep_sec: 0.4, edge_sec: 0.1 };

/// JS `Math.round` for the non-negative values used here.
fn round(x: f32) -> usize {
    (x + 0.5).floor().max(0.0) as usize
}

pub(crate) fn tighten_pauses(samples: &[f32], sample_rate: u32, o: PauseOptions) -> Vec<f32> {
    let frame = round(sample_rate as f32 / 100.0).max(1);
    let frames = samples.len().div_ceil(frame);
    if frames == 0 {
        return samples.to_vec();
    }
    let silent: Vec<bool> = (0..frames)
        .map(|f| {
            let (start, end) = (f * frame, ((f + 1) * frame).min(samples.len()));
            let sum: f64 = samples[start..end].iter().map(|s| (*s as f64) * (*s as f64)).sum();
            ((sum / (end - start).max(1) as f64).sqrt() as f32) < o.threshold
        })
        .collect();
    let keep_frames = round(o.keep_sec * 100.0);
    let max_frames = round(o.max_pause_sec * 100.0);
    let edge_frames = round(o.edge_sec * 100.0);

    // Frame ranges to keep, in order.
    let mut keep: Vec<(usize, usize)> = Vec::new();
    let mut f = 0;
    while f < frames {
        let mut g = f;
        while g < frames && silent[g] == silent[f] {
            g += 1;
        }
        let len = g - f;
        if !silent[f] {
            keep.push((f, g));
        } else if f == 0 {
            keep.push((g - len.min(edge_frames), g));
        } else if g == frames {
            keep.push((f, f + len.min(edge_frames)));
        } else if len > max_frames {
            // Never more than the run itself, or the window would reach into the speech either side.
            let k = keep_frames.min(len);
            let start = f + (len - k) / 2;
            keep.push((start, start + k));
        } else {
            keep.push((f, g));
        }
        f = g;
    }

    let total: usize = keep.iter().map(|&(a, b)| (b * frame).min(samples.len()) - a * frame).sum();
    if total >= samples.len() {
        return samples.to_vec();
    }
    let mut out = Vec::with_capacity(total);
    for (a, b) in keep {
        out.extend_from_slice(&samples[a * frame..(b * frame).min(samples.len())]);
    }
    out
}

/// Float samples to 16-bit little-endian PCM, clipped to [-1, 1] (TS `pcm16`).
pub(crate) fn pcm16(samples: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len() * 2);
    for s in samples {
        let s = s.clamp(-1.0, 1.0);
        // JS `DataView.setInt16` truncates toward zero.
        let v = if s < 0.0 { s * 32768.0 } else { s * 32767.0 } as i16;
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

/// A 16-bit PCM mono WAV of `samples` (TS `encodeWav16`).
pub(crate) fn wav16(samples: &[f32], sample_rate: u32) -> Vec<u8> {
    let data = pcm16(samples);
    let mut out = Vec::with_capacity(44 + data.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&data);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: u32 = 1000; // 10 samples a frame

    fn tone(sec: f32) -> Vec<f32> {
        vec![0.5; (sec * SR as f32) as usize]
    }
    fn hush(sec: f32) -> Vec<f32> {
        vec![0.0; (sec * SR as f32) as usize]
    }

    #[test]
    fn a_long_pause_is_cut_to_what_it_keeps_and_a_short_one_is_left() {
        let samples = [hush(1.0), tone(0.5), hush(2.0), tone(0.5), hush(0.3), tone(0.5), hush(1.0)].concat();
        let out = tighten_pauses(&samples, SR, DEFAULT_PAUSES);
        // 0.1 edge + 0.5 + 0.4 kept of 2.0 + 0.5 + 0.3 untouched + 0.5 + 0.1 edge.
        assert_eq!(out.len(), (2.4 * SR as f32) as usize);
        assert_eq!(&out[..100], &hush(0.1)[..]);
        assert_eq!(out[100], 0.5);
    }

    #[test]
    fn speech_with_nothing_to_cut_comes_back_whole() {
        let samples = [tone(0.5), hush(0.3), tone(0.5)].concat();
        assert_eq!(tighten_pauses(&samples, SR, DEFAULT_PAUSES), samples);
        assert!(tighten_pauses(&[], SR, DEFAULT_PAUSES).is_empty());
    }

    #[test]
    fn a_chunk_keeps_its_own_edge_silence() {
        let samples = [hush(1.0), tone(0.2), hush(1.0)].concat();
        let edge = PauseOptions { edge_sec: 0.15, ..DEFAULT_PAUSES };
        assert_eq!(tighten_pauses(&samples, SR, edge).len(), (0.5 * SR as f32) as usize);
    }

    #[test]
    fn samples_encode_as_clipped_16_bit_and_a_wav_header() {
        assert_eq!(pcm16(&[0.0, 1.0, -1.0, 2.0, -0.5]), [0, 0, 0xff, 0x7f, 0, 0x80, 0xff, 0x7f, 0, 0xc0]);
        let wav = wav16(&[0.0, 1.0], 44_100);
        assert_eq!(wav.len(), 48);
        assert_eq!(&wav[..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(wav[4..8].try_into().unwrap()), 40);
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 44_100);
        assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()), 4);
    }
}
