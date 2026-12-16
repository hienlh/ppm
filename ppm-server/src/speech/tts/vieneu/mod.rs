//! VieNeu-TTS v3 Turbo in Rust (ppm/177, plan 261216 §2), read by `__tts_synth__` through [`engine`]. Some helpers
//! (the whole-utterance trim, the text stages on their own) are reached only by the tests that hold them to the
//! reference.
#![allow(dead_code)]

pub(crate) mod audio;
pub(crate) mod babble;
pub(crate) mod codec;
pub(crate) mod engine;
pub(crate) mod model;
pub(crate) mod npy;
pub(crate) mod runtime;
pub(crate) mod sampling;
pub(crate) mod text;

#[cfg(test)]
mod parity;

/// Phonemes to token ids, as the reference's `tokenizer.encode(phonemes, add_special_tokens=False).ids`.
pub(crate) struct PhoneTokenizer(tokenizers::Tokenizer);

impl PhoneTokenizer {
    pub(crate) fn load(path: &std::path::Path) -> Result<PhoneTokenizer, String> {
        tokenizers::Tokenizer::from_file(path).map(PhoneTokenizer).map_err(|e| format!("{}: {e}", path.display()))
    }

    pub(crate) fn ids(&self, phonemes: &str) -> Result<Vec<u32>, String> {
        Ok(self.0.encode(phonemes, false).map_err(|e| e.to_string())?.get_ids().to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn fixtures() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/tts")
    }

    #[test]
    fn phonemes_become_the_ids_the_python_tokenizer_gives() {
        let tok = PhoneTokenizer::load(&fixtures().join("vieneu_tokenizer.json")).unwrap();
        let golden: Value = serde_json::from_str(&std::fs::read_to_string(fixtures().join("vieneu_golden.json")).unwrap()).unwrap();
        let cases = golden["tokenizer"].as_array().unwrap();
        assert!(cases.len() >= 3);
        for case in cases {
            let want: Vec<u32> = case["ids"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap() as u32).collect();
            assert_eq!(tok.ids(case["phonemes"].as_str().unwrap()).unwrap(), want, "{}", case["phonemes"]);
        }
        assert_eq!(tok.ids("").unwrap(), Vec::<u32>::new());
    }
}
