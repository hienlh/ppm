//! VieNeu against the Python reference (plan 261216 §3.1–3.4), on every file the real install path puts in a scratch
//! home from the catalog. For each of the six p177 sentences and both variants:
//!
//! - text → chunk → phonemes → ids through the installed dictionary and tokenizer, exactly;
//! - the speaker anchor and the prompt embeddings, every value, within 1e-4;
//! - with the reference's own frames fed back (teacher-forced, so one early difference cannot hide the rest of the run):
//!   the backbone's hidden state before every frame, every value; every one of the 16 code choices per frame, which may
//!   differ only as a near-tie and only rarely; and the end of speech, at exactly the reference's last frame;
//! - free-running greedy: the length only;
//! - the codec's PCM for the reference's own frames, every sample, within 1e-3.
//!
//! The limits are in [`FP32`] and [`INT8`]. fp32 is judged against both references, ONNX Runtime 1.28.0
//! (`vieneu_golden_ort128.json`, the release nearest the 1.28.2 sherpa-onnx ships) and 1.32 (`vieneu_golden.json`);
//! int8 against 1.28.0, its distance from 1.32 only reported. Any NaN fails a comparison.
//!
//! Free-running frames are not compared one by one: the Python reference fails that against itself. Under 1.28.0 and
//! 1.32 its fp32 greedy runs part at frame 1, 23 and 35 of three sentences (1/45, 24/65, 35/70 identical), every time at
//! a choice whose two best logits are within 0.07 of each other (the top logit is ~6).
//!
//! `PPM_RS_TTS_SPIKE_HOME=<scratch dir> PPM_RS_TTS_GOLDEN_ARRAYS=<arrays dir> cargo test -p ppm-server vieneu::parity --
//! --ignored --nocapture`; the arrays come from `tests/fixtures/tts/gen_vieneu_golden.py` and are checked by SHA-256.
use super::super::catalog::{self, ModelSpec};
use super::super::choice::tests::VI_EN_FIELDS;
use super::super::install::{self, InstallOptions, JobSlot};
use super::codec::Codec;
use super::model::{build_rows, embed_rows, History, Lm, Voice};
use super::sampling::{sample, Rng, Sampling};
use super::text::Frontend;
use super::{npy, runtime, PhoneTokenizer};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Instant;

static PARITY: ModelSpec = ModelSpec {
    id: "vieneu-parity",
    components: &[catalog::SHERPA_LIB, catalog::VIENEU_COMMON_ID, catalog::VIENEU_FP32_ID, catalog::VIENEU_INT8_ID, catalog::MOSS_CODEC_ID, catalog::SEA_G2P_DICT_ID],
    ..VI_EN_FIELDS
};

/// The reference's thread count: int8's sums depend on how the work is split.
const THREADS: usize = 4;
const EMBED: f32 = 1e-4;
/// What one variant is held to, from the measurement on 2026-12-16: the Python reference under ONNX Runtime 1.28.0, fed
/// the frames it produced under 1.32 (`tests/fixtures/tts/vieneu_forced_baseline.py`), is the yardstick for how far two
/// correct implementations drift apart.
struct Limits {
    /// Every value of the hidden state before every frame.
    hidden: f32,
    /// A code choice may differ only where the two best logits (after the penalty) are closer than this. The top logit
    /// is ~6; the reference against itself across runtimes reaches 0.065 (fp32) and 0.371 (int8).
    near_tie: f32,
    /// Teacher-forced choices that may differ over the six sentences: the reference against itself 9/6144 (fp32),
    /// 720/6352 (int8).
    miss_permille: usize,
    /// Free-running length: within `length` frames or `length_percent` of the reference, whichever is larger.
    length: i64,
    length_percent: i64,
}

const FP32: Limits = Limits { hidden: 1e-3, near_tie: 0.1, miss_permille: 5, length: 2, length_percent: 0 };
/// int8's kernels differ between runtime releases: the reference's own hidden state moves by up to 1.0e-2 between 1.28.0
/// and 1.32.
const INT8: Limits = Limits { hidden: 2e-2, near_tie: 0.6, miss_permille: 150, length: 0, length_percent: 10 };
const PCM: f32 = 1e-3;

/// A scratch home that is neither live PPM folder, compared after resolving links on both sides.
fn scratch_home() -> PathBuf {
    let home = PathBuf::from(std::env::var_os("PPM_RS_TTS_SPIKE_HOME").expect("set PPM_RS_TTS_SPIKE_HOME to a scratch folder"));
    std::fs::create_dir_all(&home).unwrap();
    let home = home.canonicalize().unwrap();
    let real = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    for live in [real.join(".ppm"), real.join(".ppm-rs")] {
        let live = live.canonicalize().unwrap_or(live);
        assert!(!home.starts_with(&live), "{} is a live PPM folder, not a scratch one", home.display());
    }
    home
}

#[cfg(unix)]
async fn install_everything(home: &Path) {
    let fake = home.join("probe-ok.sh");
    crate::test_fakes::write_fake(&fake, "#!/bin/sh\ncat > /dev/null\necho '{\"ok\":true,\"durationSec\":0.4,\"sampleRate\":48000,\"loadMs\":1,\"synthMs\":1}'\n");
    let slot: JobSlot = Default::default();
    let started = Instant::now();
    // The probe stands in for `__tts_synth__`, which has no `vieneu` engine until V5.
    install::start_model_for_test(home, &slot, &PARITY, InstallOptions { synth_command: Some(vec![fake.into_os_string()]), ..Default::default() }).expect("the install starts");
    loop {
        let job = slot.lock().unwrap().clone();
        if let Some(job) = job.filter(|j| j.done) {
            assert_eq!(job.error, None, "the install failed");
            break;
        }
        assert!(started.elapsed().as_secs() < 3600, "the install took over an hour");
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    eprintln!("parity: install {:.1} s", started.elapsed().as_secs_f64());
    for id in PARITY.components {
        assert!(catalog::component_complete(id, &catalog::component_dir(home, id)), "{id} is installed");
    }
}

/// The largest difference, infinite when the lengths differ or either side holds a NaN.
fn max_err(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() {
        return f32::INFINITY;
    }
    a.iter().zip(b).map(|(x, y)| if x.is_nan() || y.is_nan() { f32::INFINITY } else { (x - y).abs() }).fold(0.0, f32::max)
}

fn floats(v: &Value) -> Vec<f32> {
    v.as_array().unwrap().iter().map(|x| x.as_f64().unwrap() as f32).collect()
}

fn frames(v: &Value) -> Vec<Vec<usize>> {
    v.as_array().unwrap().iter().map(|f| f.as_array().unwrap().iter().map(|c| c.as_u64().unwrap() as usize).collect()).collect()
}

/// One of the generator's arrays, after checking it is the file the JSON names.
fn array(dir: &Path, entry: &Value) -> (Vec<usize>, Vec<f32>) {
    let path = dir.join(entry["file"].as_str().unwrap());
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let sha: String = ring::digest::digest(&ring::digest::SHA256, &bytes).as_ref().iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(sha, entry["sha256"].as_str().unwrap(), "{} is not the array the fixture names", path.display());
    let a = npy::parse(&bytes).unwrap();
    let shape = a.shape.clone();
    let want: Vec<usize> = entry["shape"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap() as usize).collect();
    assert_eq!(shape, want, "{}", path.display());
    (shape, a.into_f32())
}

fn golden(name: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/tts").join(name)).unwrap()).unwrap()
}

/// Every code choice with a reference's frames fed back, and the hidden state before each frame when `hidden` holds
/// the reference's.
struct Forced {
    hidden_err: f32,
    choices: usize,
    /// (frame, channel, ours, theirs, our margin of ours over theirs after the penalty): a margin near 0 is a near-tie.
    misses: Vec<(usize, usize, usize, usize, f32)>,
    eos_wrong: Vec<usize>,
    /// Channels whose logits held a NaN or an infinity.
    nonfinite: usize,
}

impl Forced {
    fn worst(&self) -> f32 {
        self.misses.iter().map(|m| if m.4.is_nan() { f32::INFINITY } else { m.4 }).fold(0.0, f32::max)
    }

    fn line(&self) -> String {
        format!(
            "{}/{} choices differ, largest margin {:.2e}, EOS wrong at {:?}, {} non-finite {:?}",
            self.misses.len(),
            self.choices,
            self.worst(),
            self.eos_wrong,
            self.nonfinite,
            &self.misses[..self.misses.len().min(6)]
        )
    }
}

fn forced(lm: &mut Lm, embeds: &[f32], anchor: &[f32], ref_frames: &[Vec<usize>], hidden: Option<&[f32]>) -> Forced {
    let h = lm.cfg.hidden;
    let mut g = lm.start(embeds.to_vec(), Some(anchor.to_vec())).unwrap();
    let mut history = History::new(lm.cfg.n_vq, Sampling::GREEDY.window);
    let mut out = Forced { hidden_err: 0.0, choices: ref_frames.len() * lm.cfg.n_vq, misses: Vec::new(), eos_wrong: Vec::new(), nonfinite: 0 };
    // Greedy never draws; the generator is only there because production's sampler takes one.
    let mut rng = Rng::seeded(0);
    for (t, want) in ref_frames.iter().enumerate() {
        if let Some(hidden) = hidden {
            out.hidden_err = out.hidden_err.max(max_err(lm.hidden(&g), &hidden[t * h..(t + 1) * h]));
        }
        let (misses, nonfinite) = (&mut out.misses, &mut out.nonfinite);
        let (_, eos) = lm
            .acoustic_with(&g, |ch, logits| {
                if logits.iter().any(|x| !x.is_finite()) {
                    *nonfinite += 1;
                }
                // Production's own sampler: it leaves the penalised logits behind, which the margin is read from.
                let ours = sample(logits, history.seen(ch), &Sampling::GREEDY, &mut rng);
                if ours != want[ch] {
                    misses.push((t, ch, ours, want[ch], logits[ours] - logits[want[ch]]));
                }
                history.add(ch, want[ch]);
                want[ch]
            })
            .unwrap();
        if eos != (t + 1 == ref_frames.len()) {
            out.eos_wrong.push(t);
        }
        if t + 1 < ref_frames.len() {
            lm.advance(&mut g, want).unwrap();
        }
    }
    out
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads VieNeu (~760 MB) into PPM_RS_TTS_SPIKE_HOME and needs PPM_RS_TTS_GOLDEN_ARRAYS"]
async fn vieneu_matches_the_python_reference_on_six_sentences() {
    let home = scratch_home();
    let arrays = PathBuf::from(std::env::var_os("PPM_RS_TTS_GOLDEN_ARRAYS").expect("set PPM_RS_TTS_GOLDEN_ARRAYS"));
    install_everything(&home).await;
    let (g132, g128) = (golden("vieneu_golden.json"), golden("vieneu_golden_ort128.json"));
    assert_eq!(g128["sentences"], g132["sentences"], "both references read the same sentences");
    let library = runtime::library_path(&catalog::lib_dir(&home)).expect("the sherpa-onnx library ships ONNX Runtime");
    let env = runtime::environment(&library).unwrap();

    // Text: the installed dictionary and tokenizer give the reference's chunk, phonemes and ids.
    let t = Instant::now();
    let fe = Frontend::load(&catalog::component_dir(&home, catalog::SEA_G2P_DICT_ID).join("sea_g2p.bin")).unwrap();
    let common = catalog::component_dir(&home, catalog::VIENEU_COMMON_ID);
    let tok = PhoneTokenizer::load(&common.join("tokenizer.json")).unwrap();
    let sentences = g132["sentences"].as_array().unwrap();
    assert_eq!(sentences.len(), 6);
    let mut ids = Vec::new();
    for s in sentences {
        let (chunks, _) = fe.chunks(s["text"].as_str().unwrap());
        assert_eq!(chunks, [s["chunk"].as_str().unwrap()], "{}", s["text"]);
        let phonemes = fe.phonemize(&chunks[0]);
        assert_eq!(phonemes, s["phonemes"].as_str().unwrap(), "{}", s["text"]);
        assert_eq!(super::text::max_expected_frames(&phonemes) as u64, s["max_frames"].as_u64().unwrap());
        let got = tok.ids(&phonemes).unwrap();
        let want: Vec<u32> = s["ids"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap() as u32).collect();
        assert_eq!(got, want, "{}", s["text"]);
        ids.push(got);
    }
    eprintln!("parity: text for 6 sentences in {} ms", t.elapsed().as_millis());

    let voices = std::fs::read_to_string(common.join("voices_v3_turbo.json")).unwrap();
    let moss = catalog::component_dir(&home, catalog::MOSS_CODEC_ID);
    let mut failures: Vec<String> = Vec::new();
    // fp32 is judged against both runtimes; int8 against the matched one, its distance from 1.32 only reported.
    let both: [(&Value, bool); 2] = [(&g128, true), (&g132, true)];
    let matched: [(&Value, bool); 2] = [(&g128, true), (&g132, false)];
    for (component, sub, lim, refs) in [(catalog::VIENEU_FP32_ID, "onnx_update", &FP32, both), (catalog::VIENEU_INT8_ID, "onnx_int8", &INT8, matched)] {
        let t = Instant::now();
        let mut lm = Lm::load(env, &catalog::component_dir(&home, component), THREADS).unwrap();
        let mut codec = Codec::load(env, &moss, THREADS, lm.cfg.n_vq).unwrap();
        eprintln!("parity: {sub} loaded in {} ms", t.elapsed().as_millis());
        let voice = Voice::from_presets(&voices, None, lm.cfg.n_vq).unwrap();
        assert_eq!(Some(voice.name.as_str()), g132["voice"].as_str());
        let anchor = lm.heads.anchor(&voice.speaker).unwrap();
        // (misses, choices, frames identical, frames) over the six sentences, per reference.
        let mut totals = [(0usize, 0usize, 0usize, 0usize); 2];
        for (i, s_ids) in ids.iter().enumerate() {
            let rows = build_rows(&lm.cfg, s_ids, &voice.ref_codes);
            let embeds = embed_rows(&lm.cfg, &lm.heads, &rows, Some(&anchor));
            let cap = 300.min(sentences[i]["max_frames"].as_u64().unwrap() as usize);
            let t = Instant::now();
            let got = lm.generate(embeds.clone(), Some(anchor.clone()), cap, &Sampling::GREEDY, &mut Rng::seeded(0), |_| Ok(())).unwrap();
            let gen_ms = t.elapsed().as_millis();
            let ours = codec.decode_all(&got.concat()).unwrap();
            assert!(!ours.is_empty() && ours.iter().all(|x| x.is_finite()), "{sub} s{i}: our audio is empty or not finite");
            std::fs::write(home.join(format!("parity-{sub}-s{i}.wav")), super::super::pauses::wav16(&ours, 48_000)).unwrap();
            for (r, (golden, judged)) in refs.iter().enumerate() {
                let ort = golden["generator"]["onnxruntime"].as_str().unwrap();
                let mut fail = |msg: String| {
                    if *judged {
                        failures.push(format!("{sub} s{i} vs ORT {ort}: {msg}"));
                    }
                };
                let want = &golden["variants"][sub]["sentences"][i];
                let anchor_err = max_err(&anchor, &floats(&golden["variants"][sub]["anchor"]));
                let w = lm.cfg.n_vq + 1;
                assert_eq!([rows.len() / w, w], [want["rows"][0].as_u64().unwrap() as usize, want["rows"][1].as_u64().unwrap() as usize], "{sub} s{i}: rows");
                let embed_err = max_err(&embeds, &array(&arrays, &want["embeds"]).1).max(anchor_err);
                if embed_err > EMBED {
                    fail(format!("anchor or prompt embeddings off by {embed_err}"));
                }

                // Teacher-forced: the reference's frames fed back, every hidden row and every code choice compared.
                let ref_frames = frames(&want["frames"]);
                let (shape, hidden) = array(&arrays, &want["hidden"]);
                assert_eq!(shape, [ref_frames.len(), lm.cfg.hidden]);
                let tf = forced(&mut lm, &embeds, &anchor, &ref_frames, Some(&hidden));
                if tf.hidden_err > lim.hidden {
                    fail(format!("hidden state off by {} (limit {})", tf.hidden_err, lim.hidden));
                }
                if tf.nonfinite > 0 {
                    fail(format!("{} channels had a NaN or infinite logit", tf.nonfinite));
                }
                if !tf.eos_wrong.is_empty() {
                    fail(format!("the end of speech is decided differently at frames {:?}", tf.eos_wrong));
                }
                if tf.worst() > lim.near_tie {
                    fail(format!("a code choice differs by a margin of {} (near-tie limit {}): {:?}", tf.worst(), lim.near_tie, tf.misses));
                }

                // Free-running greedy: only the length is held; one near-tie early changes every frame after it.
                let same = got.iter().zip(&ref_frames).filter(|(a, b)| a == b).count();
                let (n, m) = (got.len() as i64, ref_frames.len() as i64);
                if (n - m).abs() > lim.length.max(m * lim.length_percent / 100) {
                    fail(format!("{n} frames against the reference's {m}"));
                }

                // The codec on the reference's own frames, every sample.
                let pcm = codec.decode_all(&ref_frames.concat()).unwrap();
                let pcm_err = max_err(&pcm, &array(&arrays, &want["pcm"]).1);
                if pcm_err > PCM {
                    fail(format!("PCM off by {pcm_err} ({} samples)", pcm.len()));
                }
                let tot = &mut totals[r];
                *tot = (tot.0 + tf.misses.len(), tot.1 + tf.choices, tot.2 + same, tot.3 + ref_frames.len());
                eprintln!(
                    "parity: {sub} s{i} vs ORT {ort}{}: embeds {embed_err:.1e}, hidden {:.2e} over {m} rows, {}; free-running {n} frames vs {m}, {same} identical, {gen_ms} ms; PCM {pcm_err:.1e}",
                    if *judged { "" } else { " (reported only)" },
                    tf.hidden_err,
                    tf.line()
                );
            }
        }
        for (r, (golden, judged)) in refs.iter().enumerate() {
            let ort = golden["generator"]["onnxruntime"].as_str().unwrap();
            let (misses, choices, same, n) = totals[r];
            eprintln!("parity: {sub} vs ORT {ort}: {misses}/{choices} teacher-forced choices differ; free-running {same}/{n} frames identical");
            if *judged && misses * 1000 > choices * lim.miss_permille {
                failures.push(format!("{sub} vs ORT {ort}: {misses}/{choices} code choices differ, over {} per mille", lim.miss_permille));
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn a_nan_or_a_length_difference_is_never_within_tolerance() {
    assert_eq!(max_err(&[1.0, 2.0], &[1.0, 2.5]), 0.5);
    assert_eq!(max_err(&[1.0, f32::NAN], &[1.0, 2.0]), f32::INFINITY);
    assert_eq!(max_err(&[1.0], &[f32::NAN]), f32::INFINITY);
    assert_eq!(max_err(&[1.0], &[1.0, 2.0]), f32::INFINITY);
    assert_eq!(max_err(&[], &[]), 0.0);
}

#[test]
fn a_nan_margin_is_never_a_near_tie() {
    let f = Forced { hidden_err: 0.0, choices: 16, misses: vec![(0, 0, 1, 2, 0.01), (0, 1, 3, 4, f32::NAN)], eos_wrong: Vec::new(), nonfinite: 1 };
    assert_eq!(f.worst(), f32::INFINITY);
}
