//! The V2 spike (plan 261216 §2.1): VieNeu fp32 and int8 read one sentence on the ONNX Runtime the sherpa-onnx library
//! component ships, every file installed by the real install path from the catalog into a scratch home, and the
//! result checked against the Python reference (`tests/fixtures/tts/vieneu_golden.json`).
//!
//! `PPM_RS_TTS_SPIKE_HOME=<scratch dir> cargo test -p ppm-server vieneu::spike -- --ignored --nocapture`
//! (about 700 MB the first time; a second run finds everything installed and downloads nothing).
use super::super::catalog::{self, ModelSpec};
use super::super::choice::tests::VI_EN_FIELDS;
use super::super::install::{self, InstallOptions, JobSlot};
use super::codec::Codec;
use super::model::{build_rows, embed_rows, History, Lm, Voice};
use super::{runtime, PhoneTokenizer};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Instant;

static SPIKE: ModelSpec = ModelSpec {
    id: "vieneu-spike",
    components: &[catalog::SHERPA_LIB, catalog::VIENEU_COMMON_ID, catalog::VIENEU_FP32_ID, catalog::VIENEU_INT8_ID, catalog::MOSS_CODEC_ID],
    ..VI_EN_FIELDS
};

fn scratch_home() -> PathBuf {
    let home = PathBuf::from(std::env::var_os("PPM_RS_TTS_SPIKE_HOME").expect("set PPM_RS_TTS_SPIKE_HOME to a scratch folder"));
    let real = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    for live in [real.join(".ppm"), real.join(".ppm-rs")] {
        assert!(!home.starts_with(&live), "{} is a live PPM folder, not a scratch one", home.display());
    }
    std::fs::create_dir_all(&home).unwrap();
    home
}

async fn install_everything(home: &Path) {
    let fake = home.join("probe-ok.sh");
    crate::test_fake_script::write_fake_script(&fake, "#!/bin/sh\ncat > /dev/null\necho '{\"ok\":true,\"durationSec\":0.4,\"sampleRate\":48000,\"loadMs\":1,\"synthMs\":1}'\n");
    let slot: JobSlot = Default::default();
    let started = Instant::now();
    // The probe stands in for `__tts_synth__`, which has no `vieneu` engine until V5.
    install::start_model_for_test(home, &slot, &SPIKE, InstallOptions { synth_command: Some(vec![fake.into_os_string()]), ..Default::default() }).expect("the install starts");
    loop {
        let job = slot.lock().unwrap().clone();
        if let Some(job) = job.filter(|j| j.done) {
            assert_eq!(job.error, None, "the install failed");
            break;
        }
        assert!(started.elapsed().as_secs() < 3600, "the install took over an hour");
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    eprintln!("spike: install {:.1} s", started.elapsed().as_secs_f64());
    for id in SPIKE.components {
        assert!(catalog::component_complete(id, &catalog::component_dir(home, id)), "{id} is installed");
    }
}

fn floats(v: &Value) -> Vec<f32> {
    v.as_array().unwrap().iter().map(|x| x.as_f64().unwrap() as f32).collect()
}

fn max_err(a: &[f32], b: &[f32]) -> f32 {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).map(|(x, y)| (x - y).abs()).fold(0.0, f32::max)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads VieNeu (~700 MB) into PPM_RS_TTS_SPIKE_HOME"]
async fn vieneu_fp32_and_int8_read_a_sentence_on_sherpas_onnx_runtime() {
    let home = scratch_home();
    install_everything(&home).await;
    let golden: Value = serde_json::from_str(&std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/tts/vieneu_golden.json")).unwrap()).unwrap();
    let library = runtime::library_path(&catalog::lib_dir(&home)).expect("the sherpa-onnx library ships ONNX Runtime");
    let t = Instant::now();
    let env = runtime::environment(&library).unwrap();
    eprintln!("spike: ONNX Runtime from {} in {} ms", library.display(), t.elapsed().as_millis());

    let common = catalog::component_dir(&home, catalog::VIENEU_COMMON_ID);
    let tok = PhoneTokenizer::load(&common.join("tokenizer.json")).unwrap();
    let phonemes = golden["phonemes"].as_str().unwrap();
    let ids = tok.ids(phonemes).unwrap();
    let want_ids: Vec<u32> = golden["tokenizer"][0]["ids"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap() as u32).collect();
    assert_eq!(golden["tokenizer"][0]["phonemes"].as_str(), Some(phonemes));
    assert_eq!(ids, want_ids, "the installed tokenizer gives the reference's ids");
    let voices = std::fs::read_to_string(common.join("voices_v3_turbo.json")).unwrap();
    let threads = 8.min(runtime::default_threads().max(1) * 2);
    let moss = catalog::component_dir(&home, catalog::MOSS_CODEC_ID);

    for (component, sub) in [(catalog::VIENEU_FP32_ID, "onnx_update"), (catalog::VIENEU_INT8_ID, "onnx_int8")] {
        let want = &golden["variants"][sub];
        let t = Instant::now();
        let mut lm = Lm::load(env, &catalog::component_dir(&home, component), threads).unwrap();
        let mut codec = Codec::load(env, &moss, threads, lm.cfg.n_vq).unwrap();
        let load_ms = t.elapsed().as_millis();
        let voice = Voice::from_presets(&voices, None, lm.cfg.n_vq).unwrap();
        assert_eq!(Some(voice.name.as_str()), golden["voice"].as_str());
        assert_eq!(voice.ref_codes.len() / lm.cfg.n_vq, golden["ref_frames"].as_u64().unwrap() as usize);

        let anchor = lm.heads.anchor(&voice.speaker).unwrap();
        assert!(max_err(&anchor[..8], &floats(&want["anchor_head"])) < 1e-4, "{sub}: anchor");
        let rows = build_rows(&lm.cfg, &ids, &voice.ref_codes);
        let w = lm.cfg.n_vq + 1;
        assert_eq!([rows.len() / w, w], [want["rows"][0].as_u64().unwrap() as usize, want["rows"][1].as_u64().unwrap() as usize], "{sub}: rows");
        let embeds = embed_rows(&lm.cfg, &lm.heads, &rows, Some(&anchor));
        let h = lm.cfg.hidden;
        let embed_err = max_err(&embeds[..8], &floats(&want["embed_row0_head"])).max(max_err(&embeds[embeds.len() - h..embeds.len() - h + 8], &floats(&want["embed_last_head"])));
        assert!(embed_err < 1e-4, "{sub}: prompt embeddings off by {embed_err}");

        let t = Instant::now();
        let mut g = lm.start(embeds, Some(anchor)).unwrap();
        let prefill_ms = t.elapsed().as_millis();
        let hidden_err = max_err(&lm.hidden(&g)[..8], &floats(&want["prefill_h_head"]));
        // §3.3 holds fp32 to 1e-3. int8's quantized kernels differ between the reference's ONNX Runtime and sherpa's,
        // so int8 is held to its own criteria below (length, finite audio) and its hidden error is only logged.
        if sub == "onnx_update" {
            assert!(hidden_err < 1e-3, "{sub}: prefill hidden off by {hidden_err}");
        }
        assert!(lm.hidden(&g).iter().all(|x| x.is_finite()), "{sub}: the prefill hidden state is not finite");

        let cap = 300.min(golden["max_expected_frames"].as_u64().unwrap() as usize);
        let mut history = History::new(lm.cfg.n_vq, 64);
        let mut frames: Vec<Vec<usize>> = Vec::new();
        let t = Instant::now();
        for _ in 0..cap {
            let (codes, eos) = lm.acoustic_frame(&g, &mut history, 1.2).unwrap();
            frames.push(codes.clone());
            if eos {
                break;
            }
            lm.advance(&mut g, &codes).unwrap();
        }
        let gen_ms = t.elapsed().as_millis();
        let want_frames: Vec<Vec<usize>> = want["frames"].as_array().unwrap().iter().map(|f| f.as_array().unwrap().iter().map(|c| c.as_u64().unwrap() as usize).collect()).collect();
        let same = frames.iter().zip(&want_frames).filter(|(a, b)| a == b).count();
        let first_diff = frames.iter().zip(&want_frames).position(|(a, b)| a != b);

        let flat: Vec<usize> = frames.concat();
        let t = Instant::now();
        let pcm = codec.decode_all(&flat).unwrap();
        let codec_ms = t.elapsed().as_millis();
        assert!(!pcm.is_empty() && pcm.iter().all(|x| x.is_finite()), "{sub}: the audio is empty or not finite");
        let rms = (pcm.iter().map(|&x| f64::from(x).powi(2)).sum::<f64>() / pcm.len() as f64).sqrt();
        let wav = home.join(format!("spike-{sub}.wav"));
        std::fs::write(&wav, super::super::pauses::wav16(&pcm, 48_000)).unwrap();

        // The codec alone, on the reference's own frames.
        let golden_pcm = codec.decode_all(&want_frames.concat()).unwrap();
        let every: Vec<f32> = golden_pcm.iter().step_by(480).copied().collect();
        let codec_err = max_err(&every, &floats(&want["wav_every_480"]));
        assert_eq!(golden_pcm.len() as u64, want["wav_len"].as_u64().unwrap(), "{sub}: codec length on the reference's frames");

        let audio_s = pcm.len() as f64 / 48_000.0;
        let compute_s = (prefill_ms + gen_ms + codec_ms) as f64 / 1000.0;
        eprintln!(
            "spike: {sub} load {load_ms} ms, prefill {prefill_ms} ms, {} frames in {gen_ms} ms ({:.1} ms/frame), codec {codec_ms} ms, \
             {audio_s:.2} s of audio (rms {rms:.4}), RTF {:.2}; reference {} frames, {same} identical, first difference at {first_diff:?}; \
             embeds err {embed_err:.2e}, prefill err {hidden_err:.2e}, codec err on reference frames {codec_err:.2e}; wrote {}",
            frames.len(),
            gen_ms as f64 / frames.len() as f64,
            compute_s / audio_s,
            want_frames.len(),
            wav.display()
        );
        assert!(codec_err <= 1e-3, "{sub}: the codec is off by {codec_err} on the reference's frames");
        let (n, m) = (frames.len() as i64, want_frames.len() as i64);
        if sub == "onnx_update" {
            assert_eq!(&frames[..20.min(frames.len())], &want_frames[..20.min(want_frames.len())], "fp32: the first 20 frames match");
            assert!(same * 10 >= want_frames.len() * 9, "fp32: {same}/{m} frames match, 90% needed");
            assert!((n - m).abs() <= 2, "fp32: {n} frames against the reference's {m}");
        } else {
            assert!((n - m).abs() * 10 <= m, "int8: {n} frames against the reference's {m}");
        }
    }
}
