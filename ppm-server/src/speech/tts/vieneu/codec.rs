//! The MOSS audio codec's streaming decoder (`moss_audio_tokenizer_decode_step.onnx`), driven as the reference's
//! `_stream_decode` drives it: the state its `codec_browser_onnx_meta.json` describes (`cached_positions` start at -1),
//! threaded from call to call. The whole-utterance decoder is never used: it holds 9.4 GB for 30 s of speech.
use ort::session::{Session, SessionInputValue};
use ort::value::{DynValue, Tensor};
use serde_json::Value;
use std::path::Path;

/// Frames per call when a whole utterance is decoded (`_DECODE_WINDOW`).
pub(crate) const WINDOW: usize = 25;

/// One piece of state: the input it is fed as, the output it comes back as, and its initial shape and fill.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Slot {
    pub input: String,
    pub output: String,
    pub shape: Vec<i64>,
    pub init: Init,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Init {
    ZeroI32,
    ZeroF32,
    MinusOneI32,
}

/// The state's slots, from `streaming_decode` in the codec's meta file.
pub(crate) fn slots(meta: &str) -> Result<Vec<Slot>, String> {
    let m: Value = serde_json::from_str(meta).map_err(|e| format!("codec meta: {e}"))?;
    let sd = &m["streaming_decode"];
    let shape = |v: &Value| -> Result<Vec<i64>, String> { v.as_array().ok_or("codec meta: a shape is missing")?.iter().map(|d| d.as_i64().ok_or_else(|| "codec meta: bad dimension".to_string())).collect() };
    let name = |v: &Value, key: &str| v[key].as_str().map(str::to_owned).ok_or_else(|| format!("codec meta: no {key}"));
    let mut out = Vec::new();
    for t in sd["transformer_offsets"].as_array().ok_or("codec meta has no transformer_offsets")? {
        out.push(Slot { input: name(t, "input_name")?, output: name(t, "output_name")?, shape: shape(&t["shape"])?, init: Init::ZeroI32 });
    }
    for a in sd["attention_caches"].as_array().ok_or("codec meta has no attention_caches")? {
        out.push(Slot { input: name(a, "offset_input_name")?, output: name(a, "offset_output_name")?, shape: shape(&a["offset_shape"])?, init: Init::ZeroI32 });
        for kv in ["keys", "values"] {
            out.push(Slot { input: name(a, &format!("cached_{kv}_input_name"))?, output: name(a, &format!("cached_{kv}_output_name"))?, shape: shape(&a["cache_shape"])?, init: Init::ZeroF32 });
        }
        out.push(Slot { input: name(a, "cached_positions_input_name")?, output: name(a, "cached_positions_output_name")?, shape: shape(&a["positions_shape"])?, init: Init::MinusOneI32 });
    }
    Ok(out)
}

fn initial(slot: &Slot) -> Result<DynValue, String> {
    let n = slot.shape.iter().product::<i64>().max(0) as usize;
    let shape = slot.shape.clone();
    let v = match slot.init {
        Init::ZeroI32 => Tensor::from_array((shape, vec![0i32; n])).map(|t| t.into_dyn()),
        Init::MinusOneI32 => Tensor::from_array((shape, vec![-1i32; n])).map(|t| t.into_dyn()),
        Init::ZeroF32 => Tensor::from_array((shape, vec![0f32; n])).map(|t| t.into_dyn()),
    };
    v.map_err(|e| e.to_string())
}

pub(crate) struct Codec {
    session: Session,
    slots: Vec<Slot>,
    n_vq: usize,
}

/// One utterance's decoder state.
pub(crate) struct Stream {
    state: Vec<DynValue>,
}

impl Codec {
    pub(crate) fn load(env: &ort::environment::Environment, dir: &Path, threads: usize, n_vq: usize) -> Result<Codec, String> {
        let meta = std::fs::read_to_string(dir.join("codec_browser_onnx_meta.json")).map_err(|e| format!("codec meta: {e}"))?;
        Ok(Codec { session: super::runtime::session(env, &dir.join("moss_audio_tokenizer_decode_step.onnx"), threads)?, slots: slots(&meta)?, n_vq })
    }

    pub(crate) fn stream(&self) -> Result<Stream, String> {
        Ok(Stream { state: self.slots.iter().map(initial).collect::<Result<_, _>>()? })
    }

    /// Decodes `frames` (`(K, n_vq)` flat) after whatever `stream` already decoded: the channel mean of `audio`, cut
    /// to `audio_lengths`.
    pub(crate) fn decode(&mut self, stream: &mut Stream, frames: &[usize]) -> Result<Vec<f32>, String> {
        let k = frames.len() / self.n_vq;
        let codes: Vec<i32> = frames.iter().map(|&c| c as i32).collect();
        let mut inputs: Vec<(String, SessionInputValue<'_>)> = vec![
            ("audio_codes".into(), Tensor::from_array((vec![1i64, k as i64, self.n_vq as i64], codes)).map_err(|e| e.to_string())?.into_dyn().into()),
            ("audio_code_lengths".into(), Tensor::from_array((vec![1i64], vec![k as i32])).map_err(|e| e.to_string())?.into_dyn().into()),
        ];
        for (slot, value) in self.slots.iter().zip(&stream.state) {
            inputs.push((slot.input.clone(), value.into()));
        }
        let outputs = self.session.run(inputs).map_err(|e| e.to_string())?;
        let mut by_name: std::collections::HashMap<String, DynValue> = outputs.into_iter().map(|(n, v)| (n.to_owned(), v)).collect();
        let pcm = {
            let audio = by_name.get("audio").ok_or("the codec gave no audio")?;
            let (shape, data) = audio.try_extract_tensor::<f32>().map_err(|e| e.to_string())?;
            let lengths = by_name.get("audio_lengths").ok_or("the codec gave no audio_lengths")?;
            let len = match lengths.try_extract_tensor::<i32>() {
                Ok((_, l)) => i64::from(*l.first().ok_or("empty audio_lengths")?),
                Err(_) => *lengths.try_extract_tensor::<i64>().map_err(|e| e.to_string())?.1.first().ok_or("empty audio_lengths")?,
            };
            if shape.len() != 3 || shape[0] != 1 {
                return Err(format!("the codec's audio is {shape:?}, (1, channels, samples) expected"));
            }
            let (channels, samples) = (shape[1] as usize, shape[2] as usize);
            let keep = (len.max(0) as usize).min(samples);
            (0..keep).map(|i| (0..channels).map(|c| data[c * samples + i]).sum::<f32>() / channels as f32).collect()
        };
        for (slot, value) in self.slots.iter().zip(stream.state.iter_mut()) {
            *value = by_name.remove(&slot.output).ok_or_else(|| format!("the codec gave no {}", slot.output))?;
        }
        Ok(pcm)
    }

    /// A whole utterance, `WINDOW` frames per call (`_decode_codes`).
    pub(crate) fn decode_all(&mut self, frames: &[usize]) -> Result<Vec<f32>, String> {
        let mut stream = self.stream()?;
        let mut pcm = Vec::new();
        for window in frames.chunks(WINDOW * self.n_vq) {
            pcm.extend(self.decode(&mut stream, window)?);
        }
        Ok(pcm)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_state_comes_from_the_meta_file_with_positions_starting_at_minus_one() {
        let meta = r#"{"streaming_decode":{
            "transformer_offsets":[{"input_name":"transformer_offset_0","output_name":"transformer_offset_out_0","shape":[1]}],
            "attention_caches":[{"offset_input_name":"attn_offset_0","offset_output_name":"attn_offset_out_0",
              "cached_keys_input_name":"k0","cached_keys_output_name":"k0o","cached_values_input_name":"v0","cached_values_output_name":"v0o",
              "cached_positions_input_name":"p0","cached_positions_output_name":"p0o",
              "offset_shape":[1],"cache_shape":[1,4,500,64],"positions_shape":[1,500]}]}}"#;
        let s = slots(meta).unwrap();
        let names: Vec<(&str, &str, Init)> = s.iter().map(|s| (s.input.as_str(), s.output.as_str(), s.init)).collect();
        assert_eq!(
            names,
            vec![
                ("transformer_offset_0", "transformer_offset_out_0", Init::ZeroI32),
                ("attn_offset_0", "attn_offset_out_0", Init::ZeroI32),
                ("k0", "k0o", Init::ZeroF32),
                ("v0", "v0o", Init::ZeroF32),
                ("p0", "p0o", Init::MinusOneI32),
            ]
        );
        assert_eq!(s[2].shape, vec![1, 4, 500, 64]);
        assert!(slots(r#"{"streaming_decode":{}}"#).unwrap_err().contains("transformer_offsets"));
    }
}
