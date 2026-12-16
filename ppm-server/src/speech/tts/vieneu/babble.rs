//! The babble guard (plan 261216 §2.3), as vieneu 3.8.7 runs it after a chunk is generated whole: a chunk of one to
//! three syllables sometimes misses its stop and makes up a word ("Được." → "Được không?"). The stop cannot be caught
//! inside the loop, so the finished audio's bursts of energy are counted: more bursts than syllables, or a one- or
//! two-syllable chunk that ran to its frame cap, and it is generated again, at most [`MAX_RETRIES`] times, keeping the
//! best take (`count_speech_bursts`, `babble_suspect`, `babble_prefer`, `infer`'s retry loop).
//!
//! Only chunks generated whole get it: a streamed chunk has already been heard.
use super::text::{is_cue_only, syllable_count};

/// Chunks with more syllables run their bursts together and are not checked (`BABBLE_MAX_SYLLABLES`).
const MAX_SYLLABLES: usize = 3;
/// `BABBLE_MAX_RETRIES`.
pub(crate) const MAX_RETRIES: usize = 2;
/// A burst is a 10 ms window over -18 dB of the loudest one; bursts closer than 60 ms are one; shorter than 30 ms none.
const BURST_THRESH_DB: f64 = -18.0;
const BURST_MIN_GAP_MS: usize = 60;
const BURST_MIN_MS: usize = 30;

/// `count_speech_bursts`: bursts of energy in mono audio, about one per syllable.
pub(crate) fn count_speech_bursts(wav: &[f32], sr: u32) -> usize {
    let hop = ((f64::from(sr) * 0.010) as usize).max(1);
    let n = wav.len() / hop;
    if n == 0 {
        return 0;
    }
    let env: Vec<f64> = (0..n).map(|i| (wav[i * hop..(i + 1) * hop].iter().map(|&x| f64::from(x) * f64::from(x)).sum::<f64>() / hop as f64).sqrt()).collect();
    let peak = env.iter().copied().fold(0.0, f64::max);
    if peak <= 1e-6 {
        return 0;
    }
    let on_level = peak * 10f64.powf(BURST_THRESH_DB / 20.0);
    let (min_gap, min_len) = ((BURST_MIN_GAP_MS / 10).max(1), (BURST_MIN_MS / 10).max(1));
    let mut bursts = Vec::new();
    let (mut start, mut last_on) = (None, 0);
    for (i, &e) in env.iter().enumerate() {
        if e > on_level {
            match start {
                None => start = Some(i),
                Some(s) if i - last_on > min_gap => {
                    bursts.push((s, last_on));
                    start = Some(i);
                }
                Some(_) => {}
            }
            last_on = i;
        }
    }
    if let Some(s) = start {
        bursts.push((s, last_on));
    }
    bursts.iter().filter(|(a, b)| b - a + 1 >= min_len).count()
}

/// What `babble_suspect` answers for one take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Verdict {
    pub suspect: bool,
    pub syllables: usize,
    pub bursts: usize,
    pub frames: usize,
}

/// `babble_suspect`: whether a take of `frames` frames (cap `cap`) with these phonemes made words up.
pub(crate) fn verdict(wav: &[f32], sr: u32, phonemes: &str, cap: usize, frames: usize) -> Verdict {
    if is_cue_only(phonemes) {
        return Verdict { suspect: frames + 1 >= cap, syllables: 0, bursts: 0, frames };
    }
    let syllables = syllable_count(phonemes);
    if syllables == 0 || syllables > MAX_SYLLABLES || phonemes.contains("<|emotion_") {
        return Verdict { suspect: false, syllables, bursts: 0, frames: 0 };
    }
    let bursts = count_speech_bursts(wav, sr);
    let hit_cap = syllables <= 2 && frames + 1 >= cap;
    Verdict { suspect: bursts > syllables || hit_cap, syllables, bursts, frames }
}

/// `babble_prefer`: whether take `new` should replace `old`: not suspect over suspect, then fewer bursts, then fewer
/// frames.
pub(crate) fn prefer(new: &Verdict, old: &Verdict) -> bool {
    if new.suspect != old.suspect {
        return !new.suspect;
    }
    new.bursts < old.bursts || (new.bursts == old.bursts && new.frames < old.frames)
}

/// One kept take: its frames, its audio, and when the guard ran, the verdict and how many times it generated again.
pub(crate) struct Take {
    pub frames: Vec<Vec<usize>>,
    pub wav: Vec<f32>,
    pub guard: Option<(Verdict, usize)>,
}

/// `infer`'s retry loop: `generate` makes one take (frames and their audio); while the best take is suspect and
/// retries are left, another is made and kept if [`prefer`] says so. An empty take is never judged.
pub(crate) fn guarded(
    phonemes: &str,
    sr: u32,
    cap: usize,
    retries: usize,
    mut generate: impl FnMut() -> Result<(Vec<Vec<usize>>, Vec<f32>), String>,
) -> Result<Take, String> {
    let (frames, wav) = generate()?;
    if frames.is_empty() || retries == 0 {
        return Ok(Take { frames, wav, guard: None });
    }
    let mut best = verdict(&wav, sr, phonemes, cap, frames.len());
    let mut take = Take { frames, wav, guard: None };
    let mut tries = 0;
    while best.suspect && tries < retries {
        let (frames, wav) = generate()?;
        tries += 1;
        if frames.is_empty() {
            continue;
        }
        let v = verdict(&wav, sr, phonemes, cap, frames.len());
        if prefer(&v, &best) {
            take = Take { frames, wav, guard: None };
            best = v;
        }
    }
    take.guard = Some((best, tries));
    Ok(take)
}

/// `babble_log_line`, for the synth's log.
pub(crate) fn log_line(v: &Verdict, tries: usize, cap: usize) -> String {
    let what = if v.syllables > 0 { format!("chunk of {} syllables: {} bursts", v.syllables, v.bursts) } else { "cue on its own".to_owned() };
    format!("babble guard: {what}, {}/{cap} frames after {tries} retries{}", v.frames, if v.suspect { ", still suspect" } else { "" })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    /// `n` bursts of a 220 Hz tone, each `on` ms long and `off` ms apart, at 8 kHz.
    fn bursts(n: usize, on: usize, off: usize) -> Vec<f32> {
        let sr = 8000.0;
        let mut out = vec![0.0f32; 800];
        for _ in 0..n {
            out.extend((0..on * 8).map(|i| (0.4 * (2.0 * std::f64::consts::PI * 220.0 * i as f64 / sr).sin()) as f32));
            out.extend(std::iter::repeat_n(0.0, off * 8));
        }
        out
    }

    #[test]
    fn bursts_and_verdicts_match_the_python_reference() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/tts/vieneu_text_golden.json");
        let golden: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let cases = golden["babble"].as_array().unwrap();
        assert!(cases.len() >= 8);
        for case in cases {
            let wav = bursts(case["n"].as_u64().unwrap() as usize, case["on"].as_u64().unwrap() as usize, case["off"].as_u64().unwrap() as usize);
            assert_eq!(count_speech_bursts(&wav, 8000) as u64, case["bursts"].as_u64().unwrap(), "{case}");
            let ph = case["phonemes"].as_str().unwrap();
            let (cap, frames) = (case["cap"].as_u64().unwrap() as usize, case["frames"].as_u64().unwrap() as usize);
            let v = verdict(&wav, 8000, ph, cap, frames);
            let want = &case["verdict"];
            assert_eq!(
                (v.suspect, v.syllables as u64, v.bursts as u64, v.frames as u64),
                (want[0].as_bool().unwrap(), want[1].as_u64().unwrap(), want[2].as_u64().unwrap(), want[3].as_u64().unwrap()),
                "{case}"
            );
        }
        assert_eq!(count_speech_bursts(&[], 8000), 0);
        assert_eq!(count_speech_bursts(&[0.0; 4000], 8000), 0, "silence has no burst");
    }

    #[test]
    fn a_take_is_replaced_only_by_a_better_one() {
        let v = |suspect, bursts, frames| Verdict { suspect, syllables: 1, bursts, frames };
        assert!(prefer(&v(false, 3, 13), &v(true, 1, 6)), "clean beats suspect");
        assert!(!prefer(&v(true, 1, 6), &v(false, 3, 13)));
        assert!(prefer(&v(true, 1, 9), &v(true, 2, 6)), "fewer bursts");
        assert!(prefer(&v(true, 2, 6), &v(true, 2, 9)), "then fewer frames");
        assert!(!prefer(&v(true, 2, 9), &v(true, 2, 9)), "a tie keeps the first");
    }

    /// Takes handed out in order; each is (frames, bursts of audio).
    fn takes(list: &[(usize, usize)]) -> impl FnMut() -> Result<(Vec<Vec<usize>>, Vec<f32>), String> + '_ {
        let mut i = 0;
        move || {
            let (frames, n) = list[i];
            i += 1;
            Ok((vec![vec![0; 16]; frames], if n == 0 { Vec::new() } else { bursts(n, 120, 200) }))
        }
    }

    #[test]
    fn a_suspect_short_chunk_is_generated_again_at_most_twice_keeping_the_best_take() {
        let one = "ɗˌyə6c."; // "được": one syllable
        assert_eq!(syllable_count(one), 1);
        // Two bursts for one syllable, then a clean take: the clean one is kept after one retry.
        let t = guarded(one, 8000, 13, MAX_RETRIES, takes(&[(8, 2), (7, 1)])).unwrap();
        assert_eq!((t.frames.len(), t.guard.map(|(v, n)| (v.suspect, n))), (7, Some((false, 1))));
        // Always suspect: two retries and no more; the take with fewest bursts is kept.
        let t = guarded(one, 8000, 13, MAX_RETRIES, takes(&[(8, 3), (9, 2), (10, 3), (11, 1)])).unwrap();
        assert_eq!((t.frames.len(), t.guard.map(|(v, n)| (v.bursts, n))), (9, Some((2, 2))));
        // Ran to its cap: suspect even with one burst.
        let t = guarded(one, 8000, 13, MAX_RETRIES, takes(&[(12, 1), (6, 1)])).unwrap();
        assert_eq!(t.frames.len(), 6);
        // A clean take is not generated again, and an empty retry is skipped.
        assert_eq!(guarded(one, 8000, 13, MAX_RETRIES, takes(&[(7, 1)])).unwrap().guard.map(|(_, n)| n), Some(0));
        let t = guarded(one, 8000, 13, MAX_RETRIES, takes(&[(8, 2), (0, 0), (0, 0)])).unwrap();
        assert_eq!((t.frames.len(), t.guard.map(|(v, n)| (v.suspect, n))), (8, Some((true, 2))));
        // Longer chunks, no retries, and an empty first take are not judged.
        let four = "mˈo6t hˈaːj bˈaː bˈoɜn.";
        assert_eq!(guarded(four, 8000, 40, MAX_RETRIES, takes(&[(30, 9)])).unwrap().guard.map(|(v, n)| (v.suspect, n)), Some((false, 0)));
        assert!(guarded(one, 8000, 13, 0, takes(&[(8, 3)])).unwrap().guard.is_none());
        assert!(guarded(one, 8000, 13, MAX_RETRIES, takes(&[(0, 0)])).unwrap().guard.is_none());
        assert!(log_line(&Verdict { suspect: true, syllables: 1, bursts: 2, frames: 9 }, 2, 13).contains("still suspect"));
    }
}
