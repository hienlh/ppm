//! Joining VieNeu's chunks (plan 261216 §2.4): the edge-silence measure, trim and fade, and the pause between two
//! chunks, ported from vieneu 3.8.7's `edge_silence`, `trim_and_fade`, `pause_pad_samples` and the `silence_ps` path of
//! `join_audio_chunks`. `tests/fixtures/tts/vieneu_text_golden.json` → `audio` holds the reference's answers.

/// Envelope level under which a 10 ms window counts as silence, the silence kept at each end of a trimmed chunk and
/// its cosine fade (`EDGE_THRESH_DB`, `EDGE_KEEP_S`, `EDGE_FADE_S`).
const EDGE_THRESH_DB: f64 = -45.0;
const EDGE_KEEP_S: f64 = 0.04;
const EDGE_FADE_S: f64 = 0.015;

/// `edge_silence`: samples of silence at the start and at the end, judged on the mean |x| of 10 ms windows. All silent
/// (or shorter than a window) answers `(len, 0)`.
pub(crate) fn edge_silence(wav: &[f32], sr: u32) -> (usize, usize) {
    let win = ((0.01 * f64::from(sr)) as usize).max(1);
    let n_win = wav.len() / win;
    if n_win == 0 {
        return (wav.len(), 0);
    }
    let threshold = 10f64.powf(EDGE_THRESH_DB / 20.0);
    let loud = |w: usize| wav[w * win..(w + 1) * win].iter().map(|x| f64::from(x.abs())).sum::<f64>() / win as f64 > threshold;
    let Some(first) = (0..n_win).find(|&w| loud(w)) else {
        return (wav.len(), 0);
    };
    let last = (0..n_win).rev().find(|&w| loud(w)).unwrap_or(first);
    (first * win, wav.len() - (last + 1) * win)
}

/// `trim_and_fade`: the chunk without the silence the model put at its ends beyond 40 ms each, with a 15 ms cosine fade
/// at both edges so the seam cannot click.
pub(crate) fn trim_and_fade(wav: &[f32], sr: u32) -> Vec<f32> {
    if wav.is_empty() {
        return Vec::new();
    }
    let (lead, tail) = edge_silence(wav, sr);
    let keep = (EDGE_KEEP_S * f64::from(sr)) as usize;
    let a = lead.saturating_sub(keep);
    let b = wav.len() - tail.saturating_sub(keep);
    let mut out = wav[a..b.max(a)].to_vec();
    let n = ((EDGE_FADE_S * f64::from(sr)) as usize).min(out.len() / 2);
    if n > 0 {
        // numpy's `0.5 - 0.5 * cos(linspace(0, pi, n))`, computed in f64 and used as f32.
        let step = if n > 1 { std::f64::consts::PI / (n - 1) as f64 } else { 0.0 };
        let ramp: Vec<f32> =
            (0..n).map(|i| if n > 1 && i == n - 1 { std::f64::consts::PI } else { i as f64 * step }).map(|x| (0.5 - 0.5 * x.cos()) as f32).collect();
        let len = out.len();
        for i in 0..n {
            out[i] *= ramp[i];
            out[len - 1 - i] *= ramp[i];
        }
    }
    out
}

/// `pause_pad_samples`: the zeros to put between `prev` and `next` so that the silence heard (`prev`'s tail, the zeros,
/// `next`'s lead) reaches `pause_s`; none when it already does. An all-silent `prev` counts whole as tail.
pub(crate) fn pause_pad_samples(prev: &[f32], next: &[f32], sr: u32, pause_s: f64) -> usize {
    let (lead_prev, mut tail) = edge_silence(prev, sr);
    if lead_prev == prev.len() {
        tail = prev.len();
    }
    let (lead, _) = edge_silence(next, sr);
    ((pause_s * f64::from(sr)) as usize).saturating_sub(tail + lead)
}

/// `join_audio_chunks(chunks, sr, silence_ps=...)`: the chunks as they are, with zeros only where a boundary's pause is
/// short of `pauses[i]` (missing pauses are 0).
pub(crate) fn join_with_pauses(chunks: &[Vec<f32>], sr: u32, pauses: &[f64]) -> Vec<f32> {
    let mut out = Vec::with_capacity(chunks.iter().map(Vec::len).sum());
    for (i, chunk) in chunks.iter().enumerate() {
        if i > 0 {
            let pad = pause_pad_samples(&chunks[i - 1], chunk, sr, pauses.get(i - 1).copied().unwrap_or(0.0));
            out.resize(out.len() + pad, 0.0);
        }
        out.extend_from_slice(chunk);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::collections::HashMap;

    /// The reference's test signals, from the same formula: `amp * sin(2π·220·i / sr)` in f64, then f32.
    fn signals(sr: u32) -> HashMap<&'static str, Vec<f32>> {
        let tone = |n: usize, amp: f64| -> Vec<f32> {
            (0..n).map(|i| (amp * (2.0 * std::f64::consts::PI * 220.0 * i as f64 / f64::from(sr)).sin()) as f32).collect()
        };
        let speech = [vec![0.0; 1000], tone(3000, 0.3), tone(1000, 0.001), vec![0.0; 1000]].concat();
        HashMap::from([("speech", speech), ("tone", tone(2400, 0.5)), ("silent", vec![0.0; 800]), ("tiny", tone(50, 0.5)), ("empty", Vec::new())])
    }

    #[test]
    fn edges_trims_pauses_and_joins_match_the_python_reference() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/tts/vieneu_text_golden.json");
        let golden: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let audio = &golden["audio"];
        let sr = audio["sr"].as_u64().unwrap() as u32;
        let sig = signals(sr);
        for (name, want) in audio["edges"].as_object().unwrap() {
            let (lead, tail) = edge_silence(&sig[name.as_str()], sr);
            assert_eq!([lead as u64, tail as u64], [want[0].as_u64().unwrap(), want[1].as_u64().unwrap()], "{name}: edges");
        }
        for (name, want) in audio["trim"].as_object().unwrap() {
            let got = trim_and_fade(&sig[name.as_str()], sr);
            let want: Vec<f32> = want.as_array().unwrap().iter().map(|v| v.as_f64().unwrap() as f32).collect();
            assert_eq!(got.len(), want.len(), "{name}: trimmed length");
            let err = got.iter().zip(&want).map(|(a, b)| (a - b).abs()).fold(0.0f32, |m, d| if d.is_nan() { f32::INFINITY } else { m.max(d) });
            assert!(err <= 1e-6, "{name}: trimmed audio off by {err}");
        }
        for case in audio["pads"].as_array().unwrap() {
            let (prev, next) = (case["prev"].as_str().unwrap(), case["next"].as_str().unwrap());
            let pad = pause_pad_samples(&sig[prev], &sig[next], sr, case["pause"].as_f64().unwrap());
            assert_eq!(pad as u64, case["pad"].as_u64().unwrap(), "{prev} → {next}");
        }
        let join = &audio["join"];
        let chunks: Vec<Vec<f32>> = join["chunks"].as_array().unwrap().iter().map(|n| sig[n.as_str().unwrap()].clone()).collect();
        let pauses: Vec<f64> = join["silence"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
        let joined = join_with_pauses(&chunks, sr, &pauses);
        assert_eq!(joined.len() as u64, join["len"].as_u64().unwrap());
        let pad = pause_pad_samples(&chunks[0], &chunks[1], sr, pauses[0]);
        assert_eq!(&joined[..chunks[0].len()], &chunks[0][..]);
        assert!(joined[chunks[0].len()..chunks[0].len() + pad].iter().all(|&x| x == 0.0));
        assert_eq!(&joined[chunks[0].len() + pad..chunks[0].len() + pad + chunks[1].len()], &chunks[1][..]);
    }

    #[test]
    fn a_missing_pause_joins_straight_and_one_chunk_is_itself() {
        let a = vec![0.5f32; 960];
        assert_eq!(join_with_pauses(std::slice::from_ref(&a), 48_000, &[]), a);
        assert_eq!(join_with_pauses(&[a.clone(), a.clone()], 48_000, &[]).len(), 1920);
        assert!(join_with_pauses(&[], 48_000, &[0.5]).is_empty());
    }
}
