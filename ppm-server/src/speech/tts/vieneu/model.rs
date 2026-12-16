//! VieNeu-TTS v3 Turbo's language model, as `vieneu/_v3_turbo_engine/onnx_runtime_lite.py` (vieneu 3.8.7) runs it:
//! the prompt's embeddings and speaker anchor, `prefill`, then per frame 16 `acoustic_cached` steps and one
//! `decode_step`, each code chosen by [`sample`] (plan 261216 §2.3).
use super::npy;
use super::sampling::{argmax, sample, Rng, Sampling};
use ort::session::{Session, SessionInputValue};
use ort::value::{DynValue, Tensor};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::path::Path;

/// The ids and sizes `config.json` gives.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Config {
    pub n_vq: usize,
    pub hidden: usize,
    pub layers: usize,
    pub local_layers: usize,
    pub local_heads: usize,
    pub audio_pad: i64,
    pub tps: i64,
    pub tpe: i64,
    pub sgs: usize,
    pub eos_speech: usize,
    pub ref_slot: i64,
    pub style: i64,
    pub speaker_embedding: bool,
}

impl Config {
    pub(crate) fn parse(text: &str) -> Result<Config, String> {
        let c: Value = serde_json::from_str(text).map_err(|e| format!("config.json: {e}"))?;
        let int = |key: &str| c[key].as_i64().ok_or_else(|| format!("config.json has no {key}"));
        let size = |key: &str| int(key).and_then(|v| usize::try_from(v).map_err(|_| format!("config.json: bad {key}")));
        Ok(Config {
            n_vq: size("n_vq")?,
            hidden: size("hidden_size")?,
            layers: size("num_hidden_layers")?,
            local_layers: c["local_num_hidden_layers"].as_u64().map_or(1, |v| v as usize),
            local_heads: c["local_num_attention_heads"].as_u64().map_or(8, |v| v as usize),
            audio_pad: int("audio_pad_token_id")?,
            tps: int("text_prompt_start_token_id")?,
            tpe: int("text_prompt_end_token_id")?,
            sgs: size("speech_generation_start_token_id")?,
            eos_speech: size("speech_generation_end_token_id")?,
            ref_slot: int("audio_ref_slot_token_id")?,
            style: c["default_style_token_id"].as_i64().unwrap_or(16),
            speaker_embedding: c["use_speaker_embedding"].as_bool().unwrap_or(false),
        })
    }

    fn local_head_dim(&self) -> usize {
        self.hidden / self.local_heads
    }
}

/// The tied embeddings and the speaker projection (`vieneu_v3_heads.npz`).
pub(crate) struct Heads {
    /// `(text vocab, H)`.
    pub text_emb: Vec<f32>,
    /// `(n_vq, audio vocab, H)`.
    pub audio_emb: Vec<f32>,
    pub audio_vocab: usize,
    pub text_vocab: usize,
    /// `(H, speaker dim)`, `(H)`, `(H)`, `(H)`.
    pub xvec_w: Vec<f32>,
    pub xvec_b: Vec<f32>,
    pub ln_w: Vec<f32>,
    pub ln_b: Vec<f32>,
    pub ln_eps: f32,
    pub speaker_dim: usize,
}

impl Heads {
    pub(crate) fn load(path: &Path, cfg: &Config) -> Result<Heads, String> {
        let mut a = npy::read_npz(path)?;
        let mut take = |name: &str| a.remove(name).ok_or_else(|| format!("{} has no {name}", path.display()));
        let (text, audio, w) = (take("text_emb")?, take("audio_emb")?, take("xvec_w")?);
        let h = cfg.hidden;
        if text.shape.len() != 2 || text.shape[1] != h {
            return Err(format!("text_emb is {:?}, (_, {h}) expected", text.shape));
        }
        if audio.shape.len() != 3 || audio.shape[0] != cfg.n_vq || audio.shape[2] != h {
            return Err(format!("audio_emb is {:?}, ({}, _, {h}) expected", audio.shape, cfg.n_vq));
        }
        if w.shape.len() != 2 || w.shape[0] != h {
            return Err(format!("xvec_w is {:?}, ({h}, _) expected", w.shape));
        }
        let (text_vocab, audio_vocab, speaker_dim) = (text.shape[0], audio.shape[1], w.shape[1]);
        let vector = |a: npy::Array, name: &str| if a.shape == [h] { Ok(a.into_f32()) } else { Err(format!("{name} is {:?}, ({h}) expected", a.shape)) };
        Ok(Heads {
            text_emb: text.into_f32(),
            audio_emb: audio.into_f32(),
            audio_vocab,
            text_vocab,
            xvec_w: w.into_f32(),
            xvec_b: vector(take("xvec_b")?, "xvec_b")?,
            ln_w: vector(take("xvec_ln_w")?, "xvec_ln_w")?,
            ln_b: vector(take("xvec_ln_b")?, "xvec_ln_b")?,
            ln_eps: take("xvec_ln_eps")?.into_f32().first().copied().ok_or("xvec_ln_eps is empty")?,
            speaker_dim,
        })
    }

    fn text_row(&self, id: usize, h: usize) -> &[f32] {
        &self.text_emb[id * h..(id + 1) * h]
    }

    fn audio_row(&self, ch: usize, code: usize, h: usize) -> &[f32] {
        let at = (ch * self.audio_vocab + code) * h;
        &self.audio_emb[at..at + h]
    }

    /// The speaker anchor: `LayerNorm(xvec_w · speaker + b)` (`_speaker_anchor`).
    pub(crate) fn anchor(&self, speaker: &[f32]) -> Result<Vec<f32>, String> {
        if speaker.len() != self.speaker_dim {
            return Err(format!("a speaker embedding of {} values, {} expected", speaker.len(), self.speaker_dim));
        }
        if speaker.iter().all(|&x| x == 0.0) {
            return Err("the speaker embedding is all zero".into());
        }
        let h = self.xvec_b.len();
        let v: Vec<f64> = (0..h)
            .map(|i| {
                let row = &self.xvec_w[i * self.speaker_dim..(i + 1) * self.speaker_dim];
                row.iter().zip(speaker).map(|(&w, &s)| f64::from(w) * f64::from(s)).sum::<f64>() + f64::from(self.xvec_b[i])
            })
            .collect();
        let mean = v.iter().sum::<f64>() / h as f64;
        let var = v.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / h as f64;
        let scale = 1.0 / (var + f64::from(self.ln_eps)).sqrt();
        Ok(v.iter().enumerate().map(|(i, x)| ((x - mean) * scale * f64::from(self.ln_w[i]) + f64::from(self.ln_b[i])) as f32).collect())
    }
}

/// A preset voice: its speaker embedding and reference codes (`voices_v3_turbo.json`).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Voice {
    pub name: String,
    pub speaker: Vec<f32>,
    /// `(frames, n_vq)`, flat.
    pub ref_codes: Vec<i64>,
}

/// The code the reference encoder padded a stored voice's last frame with (`ENCODER_PAD_CODE`).
const ENCODER_PAD_CODE: i64 = 455;

impl Voice {
    /// `name`, or the file's `default_voice` when `None`. The last frame is dropped when the encoder padded it
    /// (`strip_encoder_pad_frame`).
    pub(crate) fn from_presets(json: &str, name: Option<&str>, n_vq: usize) -> Result<Voice, String> {
        let v: Value = serde_json::from_str(json).map_err(|e| format!("voices: {e}"))?;
        let name = name.or_else(|| v["default_voice"].as_str()).ok_or("the voices file names no default voice")?;
        let p = &v["presets"][name];
        let speaker: Vec<f32> = p["speaker_emb"].as_array().ok_or_else(|| format!("no voice {name}"))?.iter().filter_map(|x| x.as_f64()).map(|x| x as f32).collect();
        let frames = p["codes"].as_array().ok_or_else(|| format!("voice {name} has no codes"))?;
        let mut codes = Vec::with_capacity(frames.len() * n_vq);
        for f in frames {
            let f = f.as_array().filter(|f| f.len() == n_vq).ok_or_else(|| format!("voice {name}: a frame of codes is not {n_vq} wide"))?;
            codes.extend(f.iter().map(|c| c.as_i64().unwrap_or(-1)));
        }
        if codes.iter().any(|&c| c < 0) {
            return Err(format!("voice {name}: a code is not a number"));
        }
        if frames.len() > 1 && codes[codes.len() - n_vq] == ENCODER_PAD_CODE {
            codes.truncate(codes.len() - n_vq);
        }
        Ok(Voice { name: name.to_owned(), speaker, ref_codes: codes })
    }
}

/// The prompt's rows, `(T, n_vq + 1)` flat: `[style, tps] + phones + [tpe]` with every audio column padded, then one
/// `ref_slot` row per reference frame (`_build_rows`).
pub(crate) fn build_rows(cfg: &Config, phone_ids: &[u32], ref_codes: &[i64]) -> Vec<i64> {
    let w = cfg.n_vq + 1;
    let text: Vec<i64> = [cfg.style, cfg.tps].into_iter().chain(phone_ids.iter().map(|&i| i64::from(i))).chain([cfg.tpe]).collect();
    let mut rows = Vec::with_capacity((text.len() + ref_codes.len() / cfg.n_vq) * w);
    for t in text {
        rows.push(t);
        rows.extend(std::iter::repeat_n(cfg.audio_pad, cfg.n_vq));
    }
    for frame in ref_codes.chunks_exact(cfg.n_vq) {
        rows.push(cfg.ref_slot);
        rows.extend_from_slice(frame);
    }
    rows
}

/// `(T, H)` flat: each row's text embedding plus the embedding of every audio code that is not padding, plus the
/// anchor (`_embed_rows`).
pub(crate) fn embed_rows(cfg: &Config, heads: &Heads, rows: &[i64], anchor: Option<&[f32]>) -> Vec<f32> {
    let (w, h) = (cfg.n_vq + 1, cfg.hidden);
    let mut out = Vec::with_capacity(rows.len() / w * h);
    for row in rows.chunks_exact(w) {
        let mut e = heads.text_row(row[0] as usize, h).to_vec();
        for (ch, &code) in row[1..].iter().enumerate() {
            if code != cfg.audio_pad {
                for (x, a) in e.iter_mut().zip(heads.audio_row(ch, code as usize, h)) {
                    *x += a;
                }
            }
        }
        if let Some(anchor) = anchor {
            for (x, a) in e.iter_mut().zip(anchor) {
                *x += a;
            }
        }
        out.extend(e);
    }
    out
}

/// What each channel generated in the last `window` frames (`RepetitionHistory`): the codes the penalty applies to. A
/// window of 0 keeps every code for good, as the reference's `window <= 0` does.
pub(crate) struct History {
    window: usize,
    channels: Vec<(VecDeque<usize>, HashMap<usize, usize>)>,
}

impl History {
    pub(crate) fn new(n_vq: usize, window: usize) -> History {
        History { window, channels: (0..n_vq).map(|_| (VecDeque::new(), HashMap::new())).collect() }
    }

    pub(crate) fn add(&mut self, ch: usize, code: usize) {
        let (order, seen) = &mut self.channels[ch];
        *seen.entry(code).or_default() += 1;
        if self.window == 0 {
            return;
        }
        order.push_back(code);
        if order.len() > self.window {
            let old = order.pop_front().expect("longer than the window");
            match seen.get_mut(&old) {
                Some(n) if *n > 1 => *n -= 1,
                _ => {
                    seen.remove(&old);
                }
            }
        }
    }

    pub(crate) fn seen(&self, ch: usize) -> impl Iterator<Item = usize> + '_ {
        self.channels[ch].1.keys().copied()
    }
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

fn f32_tensor(shape: Vec<i64>, data: Vec<f32>) -> Result<DynValue, String> {
    Ok(Tensor::from_array((shape, data)).map_err(|e| e.to_string())?.into_dyn())
}

fn i64_tensor(shape: Vec<i64>, data: Vec<i64>) -> Result<DynValue, String> {
    Ok(Tensor::from_array((shape, data)).map_err(|e| e.to_string())?.into_dyn())
}

/// Runs `session` and hands back its outputs in order.
fn run(session: &mut Session, inputs: Vec<(String, SessionInputValue<'_>)>) -> Result<Vec<DynValue>, String> {
    let outputs = session.run(inputs).map_err(|e| e.to_string())?;
    Ok(outputs.into_iter().map(|(_, v)| v).collect())
}

pub(crate) fn floats(v: &DynValue) -> Result<(Vec<i64>, &[f32]), String> {
    let (shape, data) = v.try_extract_tensor::<f32>().map_err(|e| e.to_string())?;
    Ok((shape.to_vec(), data))
}

/// The three graphs of one variant (fp32 or int8) with the numpy-side tables.
pub(crate) struct Lm {
    pub cfg: Config,
    pub heads: Heads,
    prefill: Session,
    decode: Session,
    acoustic: Session,
}

/// One utterance's generation state: the backbone's last hidden state and its KV cache.
pub(crate) struct Generation {
    h: Vec<f32>,
    past: Vec<DynValue>,
    prompt_len: usize,
    frame: usize,
    anchor: Option<Vec<f32>>,
}

impl Lm {
    pub(crate) fn load(env: &ort::environment::Environment, dir: &Path, threads: usize) -> Result<Lm, String> {
        let cfg = Config::parse(&std::fs::read_to_string(dir.join("config.json")).map_err(|e| format!("config.json: {e}"))?)?;
        let heads = Heads::load(&dir.join("vieneu_v3_heads.npz"), &cfg)?;
        let session = |name: &str| super::runtime::session(env, &dir.join(name), threads);
        Ok(Lm { prefill: session("vieneu_prefill.onnx")?, decode: session("vieneu_decode_step.onnx")?, acoustic: session("vieneu_acoustic_cached.onnx")?, cfg, heads })
    }

    /// Runs `prefill` over the prompt (`(T, H)` flat embeddings).
    pub(crate) fn start(&mut self, embeds: Vec<f32>, anchor: Option<Vec<f32>>) -> Result<Generation, String> {
        let (h, t) = (self.cfg.hidden, embeds.len() / self.cfg.hidden);
        let mut out = run(&mut self.prefill, vec![("inputs_embeds".into(), f32_tensor(vec![1, t as i64, h as i64], embeds)?.into())])?;
        let past = out.split_off(1);
        if past.len() != 2 * self.cfg.layers {
            return Err(format!("prefill gave {} caches, {} expected", past.len(), 2 * self.cfg.layers));
        }
        let (_, hidden) = floats(&out[0])?;
        Ok(Generation { h: hidden[hidden.len() - h..].to_vec(), past, prompt_len: t, frame: 0, anchor })
    }

    /// The hidden state after the prompt (or the last frame), for comparing against the reference.
    pub(crate) fn hidden<'g>(&self, g: &'g Generation) -> &'g [f32] {
        &g.h
    }

    /// One frame's 16 codes and whether the model ended the speech there (`_acoustic_frame`). With no history the
    /// penalty has nothing to act on, as in the reference when the penalty is 1.
    pub(crate) fn acoustic_frame(&mut self, g: &Generation, mut history: Option<&mut History>, sampling: &Sampling, rng: &mut Rng) -> Result<(Vec<usize>, bool), String> {
        self.acoustic_with(g, |ch, logits| match history.as_deref_mut() {
            Some(history) => {
                let code = sample(logits, history.seen(ch), sampling, rng);
                history.add(ch, code);
                code
            }
            None => sample(logits, std::iter::empty(), sampling, rng),
        })
    }

    /// The acoustic pass with `choose` picking each channel's code from its raw logits; the code it returns is the one
    /// fed to the next channel. The parity test feeds the reference's codes back here to compare every choice.
    pub(crate) fn acoustic_with(&mut self, g: &Generation, mut choose: impl FnMut(usize, &mut Vec<f32>) -> usize) -> Result<(Vec<usize>, bool), String> {
        let (cfg, h) = (&self.cfg, self.cfg.hidden);
        let mut tok = g.h.clone();
        tok.extend_from_slice(self.heads.text_row(cfg.sgs, h));
        let (heads, hd) = (cfg.local_heads as i64, cfg.local_head_dim() as i64);
        let mut inputs: Vec<(String, SessionInputValue<'_>)> = vec![("token_emb".into(), f32_tensor(vec![1, 2, h as i64], tok)?.into()), ("position_ids".into(), i64_tensor(vec![1, 2], vec![0, 1])?.into())];
        for i in 0..cfg.local_layers {
            inputs.push((format!("past_k_{i}"), f32_tensor(vec![1, heads, 0, hd], Vec::new())?.into()));
            inputs.push((format!("past_v_{i}"), f32_tensor(vec![1, heads, 0, hd], Vec::new())?.into()));
        }
        let mut out = run(&mut self.acoustic, inputs)?;
        let (_, hidden) = floats(&out[0])?;
        let slot0 = hidden[..h].to_vec();
        let mut vec = hidden[h..2 * h].to_vec();
        let mut past = out.split_off(1);
        let mut codes = Vec::with_capacity(cfg.n_vq);
        for ch in 0..cfg.n_vq {
            if ch > 0 {
                let emb = self.heads.audio_row(ch - 1, codes[ch - 1], h).to_vec();
                let mut inputs: Vec<(String, SessionInputValue<'_>)> = vec![("token_emb".into(), f32_tensor(vec![1, 1, h as i64], emb)?.into()), ("position_ids".into(), i64_tensor(vec![1, 1], vec![ch as i64 + 1])?.into())];
                let (ks, vs) = past.split_at(cfg.local_layers);
                for i in 0..cfg.local_layers {
                    inputs.push((format!("past_k_{i}"), (&ks[i]).into()));
                    inputs.push((format!("past_v_{i}"), (&vs[i]).into()));
                }
                let mut out = run(&mut self.acoustic, inputs)?;
                vec = floats(&out[0])?.1[..h].to_vec();
                past = out.split_off(1);
            }
            let mut logits: Vec<f32> = (0..self.heads.audio_vocab).map(|c| dot(&vec, self.heads.audio_row(ch, c, h))).collect();
            codes.push(choose(ch, &mut logits));
        }
        let text_logits: Vec<f32> = (0..self.heads.text_vocab).map(|t| dot(&slot0, self.heads.text_row(t, h))).collect();
        Ok((codes, argmax(&text_logits) == cfg.eos_speech))
    }

    /// Feeds a frame's codes back to the backbone (`decode_step` at `prompt + frame`).
    pub(crate) fn advance(&mut self, g: &mut Generation, codes: &[usize]) -> Result<(), String> {
        let cfg = &self.cfg;
        let mut slot = vec![cfg.sgs as i64];
        slot.extend(codes.iter().map(|&c| c as i64));
        let emb = embed_rows(cfg, &self.heads, &slot, g.anchor.as_deref());
        let position = (g.prompt_len + g.frame) as i64;
        let mut inputs: Vec<(String, SessionInputValue<'_>)> = vec![("inputs_embeds".into(), f32_tensor(vec![1, 1, cfg.hidden as i64], emb)?.into()), ("position_ids".into(), i64_tensor(vec![1, 1], vec![position])?.into())];
        let (ks, vs) = g.past.split_at(cfg.layers);
        for i in 0..cfg.layers {
            inputs.push((format!("past_k_{i}"), (&ks[i]).into()));
            inputs.push((format!("past_v_{i}"), (&vs[i]).into()));
        }
        let mut out = run(&mut self.decode, inputs)?;
        g.past = out.split_off(1);
        g.h = floats(&out[0])?.1[..cfg.hidden].to_vec();
        g.frame += 1;
        Ok(())
    }

    /// `infer`'s `_gen_once`: prefill over the prompt, then frames until the model ends the speech or `max_frames` are
    /// made, each handed to `each` as it comes (the stream reads them there). The frame that ends the speech is kept.
    pub(crate) fn generate(
        &mut self,
        embeds: Vec<f32>,
        anchor: Option<Vec<f32>>,
        max_frames: usize,
        sampling: &Sampling,
        rng: &mut Rng,
        mut each: impl FnMut(&[usize]) -> Result<(), String>,
    ) -> Result<Vec<Vec<usize>>, String> {
        sampling.validate()?;
        let mut g = self.start(embeds, anchor)?;
        let mut history = sampling.penalises().then(|| History::new(self.cfg.n_vq, sampling.window));
        let mut frames = Vec::new();
        for _ in 0..max_frames {
            let (codes, eos) = self.acoustic_frame(&g, history.as_mut(), sampling, rng)?;
            each(&codes)?;
            frames.push(codes);
            if eos {
                break;
            }
            self.advance(&mut g, frames.last().expect("just pushed"))?;
        }
        Ok(frames)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> Config {
        Config { n_vq: 2, hidden: 3, layers: 1, local_layers: 1, local_heads: 1, audio_pad: 4, tps: 3, tpe: 4, sgs: 5, eos_speech: 6, ref_slot: 7, style: 16, speaker_embedding: true }
    }

    #[test]
    fn the_config_is_read_from_vieneus_own_keys() {
        let c = Config::parse(include_str!("../../../../../tests/fixtures/tts/vieneu_config_fp32.json")).unwrap();
        assert_eq!((c.n_vq, c.hidden, c.layers, c.local_layers, c.local_heads, c.local_head_dim()), (16, 768, 12, 1, 8, 96));
        assert_eq!((c.audio_pad, c.tps, c.tpe, c.sgs, c.eos_speech, c.ref_slot, c.style), (1024, 3, 4, 5, 6, 7, 16));
        assert!(c.speaker_embedding);
        assert!(Config::parse("{}").unwrap_err().contains("n_vq"));
    }

    #[test]
    fn rows_put_the_phones_between_the_prompt_marks_and_the_reference_after() {
        let rows = build_rows(&cfg(), &[40, 41], &[1, 2, 3, 0]);
        assert_eq!(rows, vec![16, 4, 4, 3, 4, 4, 40, 4, 4, 41, 4, 4, 4, 4, 4, 7, 1, 2, 7, 3, 0]);
    }

    fn heads() -> Heads {
        Heads {
            // text rows 0..8 (row i = [i, i, i]); audio: 2 channels x 5 codes.
            text_emb: (0..8).flat_map(|i| [i as f32; 3]).collect(),
            audio_emb: (0..10).flat_map(|i| [(i * 10) as f32, 0.0, 1.0]).collect(),
            audio_vocab: 5,
            text_vocab: 8,
            xvec_w: vec![1.0, 0.0, 0.0, 1.0, 1.0, 1.0],
            xvec_b: vec![0.0, 0.0, 0.0],
            ln_w: vec![1.0; 3],
            ln_b: vec![0.0; 3],
            ln_eps: 0.0,
            speaker_dim: 2,
        }
    }

    #[test]
    fn padding_adds_nothing_and_every_real_code_and_the_anchor_add_their_rows() {
        let (c, h) = (cfg(), heads());
        let e = embed_rows(&c, &h, &[2, 4, 4, 7, 1, 3], Some(&[0.5, 0.5, 0.5]));
        assert_eq!(e, vec![2.5, 2.5, 2.5, 7.0 + 10.0 + 80.0 + 0.5, 7.5, 9.5]);
    }

    #[test]
    fn the_anchor_is_the_projection_layer_normed() {
        let a = heads().anchor(&[1.0, 2.0]).unwrap();
        // projection [1, 2, 3]: mean 2, variance 2/3.
        let s = (2.0f64 / 3.0).sqrt();
        for (x, want) in a.iter().zip([-1.0 / s, 0.0, 1.0 / s]) {
            assert!((f64::from(*x) - want).abs() < 1e-6, "{a:?}");
        }
        assert!(heads().anchor(&[0.0, 0.0]).unwrap_err().contains("all zero"));
        assert!(heads().anchor(&[1.0]).unwrap_err().contains("1 values, 2 expected"));
    }

    #[test]
    fn the_penalty_window_keeps_the_last_frames_only() {
        let mut hist = History::new(1, 2);
        for code in [1, 1, 2] {
            hist.add(0, code);
        }
        let mut seen: Vec<usize> = hist.seen(0).collect();
        seen.sort();
        assert_eq!(seen, vec![1, 2], "the window holds the last 2 frames");
        hist.add(0, 3);
        let mut seen: Vec<usize> = hist.seen(0).collect();
        seen.sort();
        assert_eq!(seen, vec![2, 3], "code 1 left the window");
        let mut hist = History::new(1, 64);
        (0..64).for_each(|c| hist.add(0, c));
        hist.add(0, 64);
        assert_eq!(hist.seen(0).count(), 64, "64 frames of a channel, no more");
        assert!(!hist.seen(0).any(|c| c == 0));
        let mut hist = History::new(1, 0);
        (0..100).for_each(|c| hist.add(0, c % 70));
        assert_eq!(hist.seen(0).count(), 70, "a window of 0 never forgets");
    }

    #[test]
    fn a_preset_voice_drops_the_encoders_pad_frame() {
        let json = r#"{"default_voice":"A","presets":{"A":{"speaker_emb":[0.5,1.0],"codes":[[1,2],[455,9]]},"B":{"speaker_emb":[1.0],"codes":[[455,1]]}}}"#;
        let a = Voice::from_presets(json, None, 2).unwrap();
        assert_eq!((a.name.as_str(), a.speaker.as_slice(), a.ref_codes.as_slice()), ("A", &[0.5f32, 1.0][..], &[1i64, 2][..]));
        assert_eq!(Voice::from_presets(json, Some("B"), 2).unwrap().ref_codes, vec![455, 1], "a single frame is kept");
        assert!(Voice::from_presets(json, Some("C"), 2).unwrap_err().contains("no voice C"));
        assert!(Voice::from_presets(json, None, 3).unwrap_err().contains("not 3 wide"));
    }
}
