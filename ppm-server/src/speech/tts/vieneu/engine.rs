//! The `vieneu` engine of `__tts_synth__` (plan 261216 §2.4): one Haiku piece read aloud in one process.
//!
//! The text is cut into chunks of at most 256 characters as vieneu 3.8.7's `normalize_to_chunks_v3_with_gaps` cuts it.
//! In a streaming request the first chunk is read frame by frame and decoded on the reference's `_target()` schedule
//! (4 frames, then 6, 8 or 25 as the sound already sent runs ahead of real time), so its first words play within half
//! a second; every later chunk, and every chunk of a request that does not stream, is made whole and goes through the
//! babble guard first. Between two chunks the zeros `pause_pad_samples` asks for are put in front of the next chunk's
//! first piece, as the reference's `infer_stream` does, and nothing is trimmed (`join_audio_chunks` keeps each chunk's
//! audio as it is).
//!
//! The WAV is exactly the pieces sent, in order: [`Sent`] is the one place both are written.
use super::super::pauses::{pcm16, wav16};
use super::super::synth::{monostate, ChunkLine, Request, Response, VieneuFiles};
use super::audio::pause_pad_samples;
use super::babble;
use super::codec::{self, Codec};
use super::model::{build_rows, embed_rows, Lm, Voice};
use super::sampling::{Rng, Sampling};
use super::text::{max_expected_frames, Frontend};
use super::{runtime, PhoneTokenizer};
use base64::Engine as _;
use std::time::Instant;

pub(crate) const SAMPLE_RATE: u32 = 48_000;
/// The most frames one chunk may take (`max_new_frames`), before the cap its phonemes set.
const MAX_FRAMES: usize = 300;
/// The streamed chunk's largest decode (`chunk_frames`).
const STREAM_CHUNK_FRAMES: usize = codec::WINDOW;

/// `_target()`: how many frames to gather before the next decode. `lead_s` is how far the sound already sent runs ahead
/// of the time since it started (`None` before the first piece).
pub(crate) fn stream_target(lead_s: Option<f64>, cap: usize) -> usize {
    let cap = cap.max(1);
    match lead_s {
        None => cap.min(4),
        Some(l) if l < 0.20 => cap.min(4),
        Some(l) if l < 0.55 => cap.min(6),
        Some(l) if l < 1.10 => cap.min(8),
        Some(_) => cap,
    }
}

/// Everything sent so far: the pieces printed, and the same samples kept for the WAV.
pub(crate) struct Sent<'p> {
    samples: Vec<f32>,
    /// The last piece of model audio, which the next chunk's pause is measured against.
    last: Option<Vec<f32>>,
    /// The pause owed before the next piece: set when a chunk after the first starts.
    pause_s: Option<f64>,
    print: Option<&'p mut dyn FnMut(&str) -> Result<(), String>>,
    started: Instant,
    first_ms: Option<u64>,
    /// When the first piece went out and how many model samples have, for [`stream_target`].
    first_at: Option<Instant>,
    model_samples: usize,
}

impl<'p> Sent<'p> {
    pub(crate) fn new(print: Option<&'p mut dyn FnMut(&str) -> Result<(), String>>) -> Self {
        Sent { samples: Vec::new(), last: None, pause_s: None, print, started: Instant::now(), first_ms: None, first_at: None, model_samples: 0 }
    }

    /// A chunk after the first starts: its first piece is held to `pause_s` of silence after the last one.
    pub(crate) fn next_chunk(&mut self, pause_s: f64) {
        self.pause_s = Some(pause_s);
    }

    /// One piece of model audio, sent (and kept) with the pause it is owed in front of it.
    pub(crate) fn piece(&mut self, pcm: Vec<f32>) -> Result<(), String> {
        if pcm.is_empty() {
            return Ok(());
        }
        let mut line = Vec::with_capacity(pcm.len());
        if let (Some(pause_s), Some(last)) = (self.pause_s.take(), &self.last) {
            line.resize(pause_pad_samples(last, &pcm, SAMPLE_RATE, pause_s), 0.0);
        }
        line.extend_from_slice(&pcm);
        let at_ms = self.started.elapsed().as_millis() as u64;
        self.first_ms.get_or_insert(at_ms);
        self.first_at.get_or_insert_with(Instant::now);
        self.model_samples += pcm.len();
        self.last = Some(pcm);
        if let Some(print) = self.print.as_mut() {
            let chunk = ChunkLine { chunk: base64::engine::general_purpose::STANDARD.encode(pcm16(&line)), sr: SAMPLE_RATE, at_ms };
            print(&serde_json::to_string(&chunk).expect("a chunk line serializes"))?;
        }
        self.samples.extend_from_slice(&line);
        Ok(())
    }

    fn lead_s(&self) -> Option<f64> {
        self.first_at.map(|t| self.model_samples as f64 / f64::from(SAMPLE_RATE) - t.elapsed().as_secs_f64())
    }

    pub(crate) fn samples(&self) -> &[f32] {
        &self.samples
    }
}

/// The loaded model: graphs, codec, text front end, tokenizer and the voice.
struct Vieneu {
    lm: Lm,
    codec: Codec,
    front: Frontend,
    tok: PhoneTokenizer,
    voice: Voice,
    anchor: Vec<f32>,
}

impl Vieneu {
    fn load(req: &Request, f: &VieneuFiles) -> Result<Vieneu, String> {
        let library = runtime::library_path(&req.lib_dir).ok_or_else(|| format!("no {} in {}", runtime::library_name(), req.lib_dir.display()))?;
        let env = runtime::environment(&library)?;
        let threads = usize::try_from(req.num_threads).ok().filter(|&n| n > 0).unwrap_or_else(runtime::default_threads);
        let lm = Lm::load(env, &f.graphs_dir, threads)?;
        let codec = Codec::load(env, &f.codec_dir, threads, lm.cfg.n_vq)?;
        let front = Frontend::load(&f.dict_path)?;
        let tok = PhoneTokenizer::load(&f.common_dir.join("tokenizer.json"))?;
        let voices = std::fs::read_to_string(f.common_dir.join("voices_v3_turbo.json")).map_err(|e| format!("voices_v3_turbo.json: {e}"))?;
        let voice = Voice::from_presets(&voices, Some(&f.voice), lm.cfg.n_vq)?;
        let anchor = lm.heads.anchor(&voice.speaker)?;
        Ok(Vieneu { lm, codec, front, tok, voice, anchor })
    }

    /// A chunk's prompt embeddings and its frame cap.
    fn prompt(&self, phonemes: &str) -> Result<(Vec<f32>, usize), String> {
        let ids = self.tok.ids(phonemes)?;
        let rows = build_rows(&self.lm.cfg, &ids, &self.voice.ref_codes);
        Ok((embed_rows(&self.lm.cfg, &self.lm.heads, &rows, Some(&self.anchor)), MAX_FRAMES.min(max_expected_frames(phonemes))))
    }

    /// The chunk read frame by frame, each group decoded as soon as the schedule asks for it (`infer_stream`).
    fn stream_chunk(&mut self, phonemes: &str, sampling: &Sampling, rng: &mut Rng, sent: &mut Sent<'_>) -> Result<(), String> {
        let (embeds, cap) = self.prompt(phonemes)?;
        let n_vq = self.lm.cfg.n_vq;
        let Vieneu { lm, codec, anchor, .. } = self;
        let mut state = codec.stream()?;
        let mut buffer: Vec<usize> = Vec::new();
        lm.generate(embeds, Some(anchor.clone()), cap, sampling, rng, |codes| {
            buffer.extend_from_slice(codes);
            if buffer.len() / n_vq >= stream_target(sent.lead_s(), STREAM_CHUNK_FRAMES) {
                let pcm = codec.decode(&mut state, &buffer)?;
                buffer.clear();
                sent.piece(pcm)?;
            }
            Ok(())
        })?;
        // The frame that ended the speech, and any left short of a group.
        if !buffer.is_empty() {
            let pcm = codec.decode(&mut state, &buffer)?;
            sent.piece(pcm)?;
        }
        Ok(())
    }

    /// The chunk made whole, generated again while the babble guard suspects it (`infer`).
    fn whole_chunk(&mut self, phonemes: &str, sampling: &Sampling, rng: &mut Rng) -> Result<Vec<f32>, String> {
        let (embeds, cap) = self.prompt(phonemes)?;
        let Vieneu { lm, codec, anchor, .. } = self;
        let take = babble::guarded(phonemes, SAMPLE_RATE, cap, babble::MAX_RETRIES, || {
            let frames = lm.generate(embeds.clone(), Some(anchor.clone()), cap, sampling, rng, |_| Ok(()))?;
            let wav = codec.decode_all(&frames.concat())?;
            Ok((frames, wav))
        })?;
        if let Some((verdict, tries)) = take.guard.filter(|(_, tries)| *tries > 0) {
            eprintln!("{}", babble::log_line(&verdict, tries, cap));
        }
        Ok(take.wav)
    }
}

/// Reads `req` with VieNeu: the WAV at `req.out_path`, and in a streaming request each piece printed as it is made.
pub(crate) fn run(req: &Request, files: &VieneuFiles, print: &mut dyn FnMut(&str) -> Result<(), String>) -> Response {
    let t0 = Instant::now();
    let mut model = match Vieneu::load(req, files) {
        Ok(m) => m,
        Err(e) => return Response::failed(e),
    };
    let t1 = Instant::now();
    let (chunks, gaps) = model.front.chunks(&req.text);
    let sampling = Sampling::DEFAULT;
    let mut rng = files.seed.map_or_else(Rng::from_entropy, Rng::seeded);
    let mut sent = Sent::new(req.stream.then_some(print));
    for (i, chunk) in chunks.iter().enumerate() {
        if i > 0 {
            sent.next_chunk(gaps.get(i - 1).map_or(0.0, |g| g.silence_s()));
        }
        let phonemes = model.front.phonemize(chunk);
        let read = if req.stream && i == 0 {
            model.stream_chunk(&phonemes, &sampling, &mut rng, &mut sent)
        } else {
            model.whole_chunk(&phonemes, &sampling, &mut rng).and_then(|wav| sent.piece(wav))
        };
        if let Err(e) = read {
            return Response::failed(e);
        }
    }
    let t2 = Instant::now();
    if sent.samples().is_empty() {
        return Response::failed("the model produced no audio");
    }
    if let Err(e) = std::fs::write(&req.out_path, wav16(sent.samples(), SAMPLE_RATE)) {
        return Response::failed(format!("could not write {}: {e}", req.out_path.display()));
    }
    Response::Done {
        ok: monostate::True,
        duration_sec: sent.samples().len() as f64 / f64::from(SAMPLE_RATE),
        sample_rate: SAMPLE_RATE,
        load_ms: (t1 - t0).as_millis() as u64,
        synth_ms: (t2 - t1).as_millis() as u64,
        first_chunk_ms: sent.first_ms,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::audio::join_with_pauses;

    #[test]
    fn the_stream_gathers_four_frames_until_the_sound_sent_runs_ahead() {
        assert_eq!(stream_target(None, 25), 4);
        assert_eq!(stream_target(Some(-1.0), 25), 4);
        assert_eq!(stream_target(Some(0.19), 25), 4);
        assert_eq!(stream_target(Some(0.20), 25), 6);
        assert_eq!(stream_target(Some(0.55), 25), 8);
        assert_eq!(stream_target(Some(1.10), 25), 25);
        assert_eq!(stream_target(Some(5.0), 3), 3);
        assert_eq!(stream_target(None, 0), 1);
    }

    fn tone(n: usize, amp: f32) -> Vec<f32> {
        (0..n).map(|i| amp * (i as f32 * 0.05).sin()).collect()
    }

    #[test]
    fn the_wav_is_the_pieces_sent_and_whole_chunks_join_as_the_reference_joins_them() {
        let sr = SAMPLE_RATE as usize;
        // Three chunks with their own edge silences, sent as whole chunks.
        let a = [vec![0.0; sr / 100], tone(sr / 2, 0.3), vec![0.0; sr / 50]].concat();
        let b = [vec![0.0; sr / 20], tone(sr / 4, 0.3)].concat();
        let c = [tone(sr / 3, 0.2), vec![0.0; sr / 10]].concat();
        let pauses = [0.5, 0.3];
        let mut lines: Vec<Vec<u8>> = Vec::new();
        let mut print = |line: &str| -> Result<(), String> {
            let l: ChunkLine = serde_json::from_str(line).unwrap();
            assert_eq!(l.sr, SAMPLE_RATE);
            lines.push(base64::engine::general_purpose::STANDARD.decode(l.chunk).unwrap());
            Ok(())
        };
        let mut sent = Sent::new(Some(&mut print as &mut dyn FnMut(&str) -> Result<(), String>));
        sent.piece(a.clone()).unwrap();
        sent.next_chunk(pauses[0]);
        sent.piece(b.clone()).unwrap();
        sent.piece(Vec::new()).unwrap();
        sent.next_chunk(pauses[1]);
        sent.piece(c.clone()).unwrap();
        let wav = sent.samples().to_vec();
        drop(sent);
        assert_eq!(lines.len(), 3, "an empty piece sends nothing");
        assert_eq!(lines.concat(), pcm16(&wav), "the WAV holds exactly what was streamed");
        assert_eq!(wav, join_with_pauses(&[a.clone(), b.clone(), c.clone()], SAMPLE_RATE, &pauses));
        // b's lead (50 ms) and a's tail (20 ms) leave 430 ms of zeros to make 0.5 s.
        assert_eq!(wav.len(), a.len() + pause_pad_samples(&a, &b, SAMPLE_RATE, 0.5) + b.len() + pause_pad_samples(&b, &c, SAMPLE_RATE, 0.3) + c.len());
        assert!(pause_pad_samples(&a, &b, SAMPLE_RATE, 0.5) > 0);
    }

    #[test]
    fn a_pause_is_owed_only_after_a_piece_was_sent() {
        let mut sent = Sent::new(None);
        sent.next_chunk(0.7);
        sent.piece(tone(100, 0.3)).unwrap();
        assert_eq!(sent.samples().len(), 100, "nothing before the first piece");
    }

    #[test]
    fn a_request_whose_library_is_missing_fails_without_reading() {
        let dir = tempfile::tempdir().unwrap();
        let files = VieneuFiles {
            common_dir: dir.path().into(),
            graphs_dir: dir.path().into(),
            codec_dir: dir.path().into(),
            dict_path: dir.path().join("sea_g2p.bin"),
            voice: "Hải Đăng".into(),
            seed: Some(1),
        };
        let req = Request {
            lib_dir: dir.path().into(),
            model_dir: dir.path().into(),
            model_files: None,
            text: "Dạ anh.".into(),
            lang: "vi".into(),
            sid: 4,
            speed: 1.0,
            steps: 2,
            num_threads: 1,
            out_path: dir.path().join("o.wav"),
            stream: true,
            max_chunk_chars: None,
            engine: super::super::super::synth::Engine::Vieneu,
            vieneu: Some(files.clone()),
        };
        let res = run(&req, &files, &mut |_| panic!("nothing is printed"));
        assert!(res.error().unwrap().starts_with("no "), "{res:?}");
        assert!(!dir.path().join("o.wav").exists());
    }

    /// The installed VieNeu from the parity test's scratch home (`PPM_RS_TTS_SPIKE_HOME`).
    fn installed_home() -> std::path::PathBuf {
        let home = std::path::PathBuf::from(std::env::var_os("PPM_RS_TTS_SPIKE_HOME").expect("set PPM_RS_TTS_SPIKE_HOME (the parity test installs there)"));
        home.canonicalize().unwrap()
    }

    /// Two paragraphs, long enough for four chunks: the first streamed, the rest whole, pauses of both kinds between.
    const TEXT: &str = "Em đã merge branch fix/p175 và deploy lên staging, test pass 660/0. Lỗi nằm ở hàm parseConfig, em sửa xong rồi chạy lại cargo test thì pass hết. Anh mở Settings, vào mục Voice Input rồi bật Auto-listen là được.\nServer bị OOM vì memory leak trong WebSocket handler, em đã restart service lúc 09:30. Pull request #42 đã được approve và CI xanh, em sẽ rebase lên main rồi push.";

    #[test]
    #[ignore = "needs VieNeu installed in PPM_RS_TTS_SPIKE_HOME (run vieneu::parity first)"]
    fn on_the_installed_model_the_stream_is_the_wav_and_the_schedule_decodes_as_the_whole() {
        use crate::speech::tts::catalog::{self, VIENEU_TURBO, VIENEU_TURBO_INT8, VIENEU_VOICES};
        use crate::speech::tts::synth::{self, Reading};
        let home = installed_home();
        let common = catalog::component_dir(&home, catalog::VIENEU_COMMON_ID);
        let voices: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(common.join("voices_v3_turbo.json")).unwrap()).unwrap();
        let names: Vec<&str> = voices["presets"].as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(names, VIENEU_VOICES.iter().map(|v| v.name).collect::<Vec<_>>(), "the catalog's voices are the file's, in its order");
        assert_eq!(voices["default_voice"].as_str(), Some(VIENEU_VOICES[VIENEU_TURBO.default_voice as usize].name));
        assert!(VIENEU_VOICES.iter().enumerate().all(|(i, v)| v.sid as usize == i));

        let front = Frontend::load(&catalog::component_dir(&home, catalog::SEA_G2P_DICT_ID).join("sea_g2p.bin")).unwrap();
        let (chunks, gaps) = front.chunks(TEXT);
        assert!(chunks.len() >= 3, "{chunks:?}");
        assert!(gaps.contains(&super::super::text::Gap::Para), "{gaps:?}");
        for model in [&VIENEU_TURBO, &VIENEU_TURBO_INT8] {
            let out = home.join(format!("engine-{}.wav", model.id));
            let mut req = synth::Request::for_model(
                model,
                &|id| catalog::component_dir(&home, id),
                Reading { text: TEXT, lang: "vi", sid: 4, speed: 1.0, steps: 2, out_path: out.clone(), stream: true },
            );
            req.vieneu.as_mut().unwrap().seed = Some(177);
            assert_eq!(req.vieneu.as_ref().unwrap().voice, "Hải Đăng");
            let mut lines: Vec<(Vec<u8>, u64)> = Vec::new();
            let res = synth::run(&req, &mut |line| {
                let l: ChunkLine = serde_json::from_str(line).map_err(|e| e.to_string())?;
                assert_eq!(l.sr, SAMPLE_RATE);
                lines.push((base64::engine::general_purpose::STANDARD.decode(l.chunk).unwrap(), l.at_ms));
                Ok(())
            });
            let synth::Response::Done { duration_sec, sample_rate, load_ms, synth_ms, first_chunk_ms, .. } = res else { panic!("{}: {res:?}", model.id) };
            assert_eq!(sample_rate, SAMPLE_RATE);
            let wav = std::fs::read(&out).unwrap();
            let streamed: Vec<u8> = lines.iter().flat_map(|(pcm, _)| pcm.iter().copied()).collect();
            assert_eq!(&wav[44..], &streamed[..], "{}: the WAV is every streamed byte, in order", model.id);
            // The first chunk comes in several decodes; each later chunk is one piece.
            assert!(lines.len() > chunks.len(), "{}: {} lines for {} chunks", model.id, lines.len(), chunks.len());
            eprintln!(
                "engine {}: {} chunks, {} lines, {duration_sec:.2} s of speech, load {load_ms} ms, synth {synth_ms} ms (RTF {:.2}), first piece at {first_chunk_ms:?} ms; piece times {:?}",
                model.id,
                chunks.len(),
                lines.len(),
                synth_ms as f64 / 1000.0 / duration_sec,
                lines.iter().map(|(_, at)| *at).collect::<Vec<_>>()
            );
        }

        // The schedule's uneven groups decode to the same samples as the 25-frame windows (`decode_step` keeps state).
        let golden: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/tts/vieneu_golden_ort128.json")).unwrap()).unwrap();
        let frames: Vec<usize> = golden["variants"]["onnx_update"]["sentences"][0]["frames"].as_array().unwrap().iter().flat_map(|f| f.as_array().unwrap().iter().map(|c| c.as_u64().unwrap() as usize)).collect();
        let library = runtime::library_path(&catalog::component_dir(&home, catalog::SHERPA_LIB)).unwrap();
        let env = runtime::environment(&library).unwrap();
        let mut codec = Codec::load(env, &catalog::component_dir(&home, catalog::MOSS_CODEC_ID), 4, 16).unwrap();
        let whole = codec.decode_all(&frames).unwrap();
        let mut state = codec.stream().unwrap();
        let (mut grouped, mut at) = (Vec::new(), 0);
        for k in [4, 4, 6, 8, 25, 25, 1].iter().cycle() {
            if at >= frames.len() {
                break;
            }
            let end = (at + k * 16).min(frames.len());
            grouped.extend(codec.decode(&mut state, &frames[at..end]).unwrap());
            at = end;
        }
        assert_eq!(grouped.len(), whole.len());
        let err = grouped.iter().zip(&whole).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        eprintln!("engine: schedule vs 25-frame windows over {} frames: max difference {err:.2e}", frames.len() / 16);
        assert!(err <= 1e-4, "{err}");
    }
}
