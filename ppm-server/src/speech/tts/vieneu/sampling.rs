//! Choosing each code from its logits (plan 261216 §2.3), as `OnnxV3LiteEngine._sample` does in vieneu 3.8.7: the
//! repetition penalty on the codes seen in the window, then temperature → top-k → sort → softmax → top-p → one draw.
//! Temperature 0 is the penalised argmax.
//!
//! The draw uses a fixed generator (xoshiro256**, seeded through SplitMix64), not a crate's: the same seed must give
//! the same random numbers on every build, which no general-purpose RNG crate promises across versions. That is not the
//! same speech on every build of ONNX Runtime: logits that differ in their last digits between two releases can turn a
//! near-tie the other way (the parity test measures how often).

/// The sampling settings of one utterance (`infer`'s `temperature`, `top_k`, `top_p`, `repetition_penalty`,
/// `repetition_window`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Sampling {
    pub temperature: f32,
    /// 0 (or anything not below the vocabulary) keeps every code.
    pub top_k: usize,
    /// 0 or 1 and above keep every candidate.
    pub top_p: f32,
    pub penalty: f32,
    /// Frames of history the penalty looks at (`DEFAULT_REP_WINDOW`).
    pub window: usize,
}

impl Sampling {
    /// What VieNeu reads with.
    pub(crate) const DEFAULT: Sampling = Sampling { temperature: 0.8, top_k: 25, top_p: 0.95, penalty: 1.2, window: 64 };

    /// Greedy with the production penalty: what the golden fixture is made with.
    pub(crate) const GREEDY: Sampling = Sampling { temperature: 0.0, ..Sampling::DEFAULT };

    /// `validate_sampling`: a NaN or negative temperature, a non-finite top-p or a penalty outside 0.001..1000 would turn
    /// the logits into NaN or infinity.
    pub(crate) fn validate(&self) -> Result<(), String> {
        if !(self.temperature.is_finite() && self.temperature >= 0.0) {
            return Err(format!("temperature must be a finite number >= 0, got {}", self.temperature));
        }
        if !self.top_p.is_finite() {
            return Err(format!("top_p must be a finite number, got {}", self.top_p));
        }
        if !(self.penalty.is_finite() && (1e-3..=1e3).contains(&self.penalty)) {
            return Err(format!("repetition_penalty must be between 0.001 and 1000, got {}", self.penalty));
        }
        Ok(())
    }

    /// Whether the penalty does anything (`not math.isclose(rep_pen, 1.0)`).
    pub(crate) fn penalises(&self) -> bool {
        (f64::from(self.penalty) - 1.0).abs() > 1e-9 * f64::from(self.penalty).abs().max(1.0)
    }
}

/// xoshiro256** (Blackman & Vigna), seeded through SplitMix64.
#[derive(Clone, Debug)]
pub(crate) struct Rng([u64; 4]);

impl Rng {
    pub(crate) fn seeded(seed: u64) -> Rng {
        let mut x = seed;
        let mut next = || {
            x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = x;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        };
        Rng([next(), next(), next(), next()])
    }

    /// A generator seeded from the system's randomness, for an utterance that asked for no seed.
    pub(crate) fn from_entropy() -> Rng {
        use ring::rand::SecureRandom;
        let mut bytes = [0u8; 8];
        // The system generator failing leaves a fixed seed: the speech is still random enough to read.
        let _ = ring::rand::SystemRandom::new().fill(&mut bytes);
        Rng::seeded(u64::from_le_bytes(bytes))
    }

    fn next_u64(&mut self) -> u64 {
        let s = &mut self.0;
        let out = s[1].wrapping_mul(5).rotate_left(7).wrapping_mul(9);
        let t = s[1] << 17;
        s[2] ^= s[0];
        s[3] ^= s[1];
        s[1] ^= s[2];
        s[0] ^= s[3];
        s[2] ^= t;
        s[3] = s[3].rotate_left(45);
        out
    }

    /// Uniform in `[0, 1)` with 53 bits.
    pub(crate) fn uniform(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 * (1.0 / (1u64 << 53) as f64)
    }
}

/// The first index of the largest value (`argmax`).
pub(crate) fn argmax(v: &[f32]) -> usize {
    let mut best = 0;
    for (i, &x) in v.iter().enumerate() {
        if x > v[best] {
            best = i;
        }
    }
    best
}

/// One code from `logits` (`_sample`). A logit of a code in `seen` is divided by the penalty when positive and
/// multiplied when negative.
pub(crate) fn sample(logits: &mut [f32], seen: impl Iterator<Item = usize>, s: &Sampling, rng: &mut Rng) -> usize {
    if s.penalises() {
        for i in seen {
            let x = logits[i];
            logits[i] = if x < 0.0 { x * s.penalty } else { x / s.penalty };
        }
    }
    if s.temperature <= 0.0 {
        return argmax(logits);
    }
    for x in logits.iter_mut() {
        *x /= s.temperature;
    }
    // The k best candidates, best first (ties by the lower code).
    let mut cand: Vec<usize> = (0..logits.len()).collect();
    let by_logit = |a: &usize, b: &usize| logits[*b].total_cmp(&logits[*a]).then(a.cmp(b));
    if s.top_k > 0 && s.top_k < logits.len() {
        cand.select_nth_unstable_by(s.top_k - 1, by_logit);
        cand.truncate(s.top_k);
    }
    cand.sort_unstable_by(by_logit);
    // Softmax over the candidates, in f32 like numpy on a float32 array.
    let max = logits[cand[0]];
    let mut p: Vec<f32> = cand.iter().map(|&c| (logits[c] - max).exp()).collect();
    let sum: f32 = p.iter().sum();
    p.iter_mut().for_each(|x| *x /= sum);
    if s.top_p > 0.0 && s.top_p < 1.0 {
        // Nucleus: a candidate stays while the mass before it is under top_p, so the best one always stays.
        let mut before = 0.0f32;
        for x in p.iter_mut() {
            let keep = before < s.top_p;
            before += *x;
            if !keep {
                *x = 0.0;
            }
        }
        let kept: f32 = p.iter().sum();
        p.iter_mut().for_each(|x| *x /= kept);
    }
    // `np.random.choice(n, p=p)`: the first index whose normalised cumulative sum exceeds the draw.
    let mut cdf = Vec::with_capacity(p.len());
    let mut acc = 0.0f64;
    for &x in &p {
        acc += f64::from(x);
        cdf.push(acc);
    }
    let u = rng.uniform() * acc;
    cand[cdf.iter().position(|&c| c > u).unwrap_or(cand.len() - 1)]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draws(logits: &[f32], s: &Sampling, seed: u64, n: usize) -> Vec<usize> {
        let mut rng = Rng::seeded(seed);
        (0..n).map(|_| sample(&mut logits.to_vec(), std::iter::empty(), s, &mut rng)).collect()
    }

    fn counts(picks: &[usize], len: usize) -> Vec<usize> {
        let mut c = vec![0; len];
        picks.iter().for_each(|&i| c[i] += 1);
        c
    }

    #[test]
    fn the_same_seed_gives_the_same_codes_and_another_seed_others() {
        let logits: Vec<f32> = (0..64).map(|i| ((i * 37 % 64) as f32) / 16.0).collect();
        let a = draws(&logits, &Sampling::DEFAULT, 7, 200);
        assert_eq!(a, draws(&logits, &Sampling::DEFAULT, 7, 200));
        assert_ne!(a, draws(&logits, &Sampling::DEFAULT, 8, 200));
        // The generator itself is fixed: these numbers may never change, or a seeded utterance changes.
        let mut r = Rng::seeded(0);
        assert_eq!([r.next_u64(), r.next_u64()], [0x99ec_5f36_cb75_f2b4, 0xbf6e_1f78_4956_452a]);
        assert!((0..10_000).map(|_| Rng::seeded(3).uniform()).all(|u| (0.0..1.0).contains(&u)));
    }

    #[test]
    fn temperature_zero_is_the_penalised_argmax() {
        let s = Sampling::GREEDY;
        let mut rng = Rng::seeded(1);
        let mut logits = vec![1.0, 1.1, -0.5, 0.9];
        assert_eq!(sample(&mut logits, [1usize, 2].into_iter(), &s, &mut rng), 0, "1.1 / 1.2 drops under 1.0");
        assert!((logits[2] + 0.6).abs() < 1e-6, "a negative logit is multiplied");
        assert_eq!(sample(&mut [2.0, 2.0, 1.0], std::iter::empty(), &s, &mut rng), 0, "a tie goes to the lowest code");
        let flat = Sampling { penalty: 1.0, ..s };
        assert_eq!(sample(&mut [1.0, 1.1], [1usize].into_iter(), &flat, &mut rng), 1, "no penalty at 1.0");
        assert!(!flat.penalises() && s.penalises());
    }

    #[test]
    fn top_k_keeps_only_the_k_best_codes() {
        let logits = [0.0, 3.0, 1.0, 2.9, 2.8, -1.0];
        let s = Sampling { temperature: 1.0, top_k: 3, top_p: 1.0, penalty: 1.0, window: 64 };
        let c = counts(&draws(&logits, &s, 11, 6000), 6);
        assert_eq!([c[0], c[2], c[5]], [0, 0, 0], "{c:?}");
        assert!(c[1] > c[3] && c[3] > c[4] && c[4] > 1000, "{c:?}");
        // Every code is a candidate when top-k is off or not below the vocabulary.
        for k in [0, 6, 99] {
            let c = counts(&draws(&logits, &Sampling { top_k: k, ..s }, 11, 6000), 6);
            assert!(c.iter().all(|&n| n > 0), "top_k {k}: {c:?}");
        }
    }

    #[test]
    fn top_p_keeps_the_candidates_before_the_mass_reaches_it_in_their_proportions() {
        // softmax at temperature 1 = [0.5, 0.3, 0.15, 0.05].
        let logits = [0.5f32.ln(), 0.3f32.ln(), 0.15f32.ln(), 0.05f32.ln()];
        let s = Sampling { temperature: 1.0, top_k: 0, top_p: 0.7, penalty: 1.0, window: 64 };
        let c = counts(&draws(&logits, &s, 5, 20_000), 4);
        assert_eq!([c[2], c[3]], [0, 0], "the mass before 0.15 is 0.8: {c:?}");
        let share = c[0] as f64 / 20_000.0;
        assert!((share - 0.625).abs() < 0.02, "0.5 / 0.8 expected, got {share}");
        // A tiny top-p still keeps the best one.
        let c = counts(&draws(&logits, &Sampling { top_p: 1e-6, ..s }, 5, 500), 4);
        assert_eq!(c, vec![500, 0, 0, 0]);
    }

    #[test]
    fn temperature_sharpens_or_flattens_the_choice() {
        let logits = [1.0, 0.0];
        let s = Sampling { temperature: 1.0, top_k: 0, top_p: 1.0, penalty: 1.0, window: 64 };
        let at = |t: f32| counts(&draws(&logits, &Sampling { temperature: t, ..s }, 9, 20_000), 2)[0] as f64 / 20_000.0;
        let e = std::f64::consts::E;
        assert!((at(1.0) - e / (e + 1.0)).abs() < 0.02);
        assert!(at(0.25) > 0.97 && at(4.0) < 0.6);
    }

    #[test]
    fn settings_that_would_make_nan_are_refused() {
        assert!(Sampling::DEFAULT.validate().is_ok() && Sampling::GREEDY.validate().is_ok());
        for bad in [
            Sampling { temperature: f32::NAN, ..Sampling::DEFAULT },
            Sampling { temperature: -0.1, ..Sampling::DEFAULT },
            Sampling { top_p: f32::INFINITY, ..Sampling::DEFAULT },
            Sampling { penalty: 0.0, ..Sampling::DEFAULT },
            Sampling { penalty: 2000.0, ..Sampling::DEFAULT },
        ] {
            assert!(bad.validate().is_err(), "{bad:?}");
        }
    }
}
