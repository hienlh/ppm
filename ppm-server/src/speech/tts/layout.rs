//! The sherpa-onnx C API structs the speech process fills in (TS `sherpa-onnx-struct-layout.ts`), for the pinned
//! release v2.0.3 (`sherpa-onnx/c-api/c-api.h` at that tag). They are declared `#[repr(C)]` field for field as the
//! header has them, so the compiler lays them out as the C side does; the tests pin every size and the offsets TS
//! wrote out, because a shared library cannot be asked for a struct's layout and a wrong one does not fail, it writes
//! a neighbouring field. Moving to another sherpa-onnx release means re-reading the header and these structs.
//!
//! Every nested model struct must be present in [`ModelConfig`] even though only `supertonic` is filled: the C side
//! reads them all, and zeros (null pointers) mean "not this model".
use std::os::raw::{c_char, c_float, c_void};

#[repr(C)]
pub(crate) struct VitsModelConfig {
    pub model: *const c_char,
    pub lexicon: *const c_char,
    pub tokens: *const c_char,
    pub data_dir: *const c_char,
    pub noise_scale: c_float,
    pub noise_scale_w: c_float,
    pub length_scale: c_float,
    pub dict_dir: *const c_char,
}

#[repr(C)]
pub(crate) struct MatchaModelConfig {
    pub acoustic_model: *const c_char,
    pub vocoder: *const c_char,
    pub lexicon: *const c_char,
    pub tokens: *const c_char,
    pub data_dir: *const c_char,
    pub noise_scale: c_float,
    pub length_scale: c_float,
    pub dict_dir: *const c_char,
}

#[repr(C)]
pub(crate) struct KokoroModelConfig {
    pub model: *const c_char,
    pub voices: *const c_char,
    pub tokens: *const c_char,
    pub data_dir: *const c_char,
    pub length_scale: c_float,
    pub dict_dir: *const c_char,
    pub lexicon: *const c_char,
    pub lang: *const c_char,
}

#[repr(C)]
pub(crate) struct KittenModelConfig {
    pub model: *const c_char,
    pub voices: *const c_char,
    pub tokens: *const c_char,
    pub data_dir: *const c_char,
    pub length_scale: c_float,
    pub lexicon: *const c_char,
}

#[repr(C)]
pub(crate) struct ZipvoiceModelConfig {
    pub tokens: *const c_char,
    pub encoder: *const c_char,
    pub decoder: *const c_char,
    pub vocoder: *const c_char,
    pub data_dir: *const c_char,
    pub lexicon: *const c_char,
    pub feat_scale: c_float,
    pub t_shift: c_float,
    pub target_rms: c_float,
    pub guidance_scale: c_float,
}

#[repr(C)]
pub(crate) struct PocketModelConfig {
    pub lm_flow: *const c_char,
    pub lm_main: *const c_char,
    pub encoder: *const c_char,
    pub decoder: *const c_char,
    pub text_conditioner: *const c_char,
    pub vocab_json: *const c_char,
    pub token_scores_json: *const c_char,
    pub voice_embedding_cache_capacity: i32,
}

/// `SherpaOnnxOfflineTtsSupertonicModelConfig`: seven paths, in [`SUPERTONIC_FILES`](super::catalog::SUPERTONIC_FILES)
/// order.
#[repr(C)]
pub(crate) struct SupertonicModelConfig {
    pub duration_predictor: *const c_char,
    pub text_encoder: *const c_char,
    pub vector_estimator: *const c_char,
    pub vocoder: *const c_char,
    pub tts_json: *const c_char,
    pub unicode_indexer: *const c_char,
    pub voice_style: *const c_char,
}

#[repr(C)]
pub(crate) struct ModelConfig {
    pub vits: VitsModelConfig,
    pub num_threads: i32,
    pub debug: i32,
    pub provider: *const c_char,
    pub matcha: MatchaModelConfig,
    pub kokoro: KokoroModelConfig,
    pub kitten: KittenModelConfig,
    pub zipvoice: ZipvoiceModelConfig,
    pub pocket: PocketModelConfig,
    pub supertonic: SupertonicModelConfig,
}

/// `SherpaOnnxOfflineTtsConfig`.
#[repr(C)]
pub(crate) struct TtsConfig {
    pub model: ModelConfig,
    pub rule_fsts: *const c_char,
    pub max_num_sentences: i32,
    pub rule_fars: *const c_char,
    pub silence_scale: c_float,
}

/// `SherpaOnnxGenerationConfig`.
#[repr(C)]
pub(crate) struct GenerationConfig {
    pub silence_scale: c_float,
    pub speed: c_float,
    pub sid: i32,
    pub reference_audio: *const c_float,
    pub reference_audio_len: i32,
    pub reference_sample_rate: i32,
    pub reference_text: *const c_char,
    pub num_steps: i32,
    pub extra: *const c_char,
    pub phoneme_codepoints: *const i32,
    pub phoneme_codepoints_lens: *const i32,
    pub phoneme_codepoints_num_sentences: i32,
    pub tokens: *const *const c_char,
    pub tokens_lens: *const i32,
    pub tokens_num_sentences: i32,
}

/// `SherpaOnnxGeneratedAudio`: owned by the library, freed with `SherpaOnnxDestroyOfflineTtsGeneratedAudio`.
#[repr(C)]
pub(crate) struct GeneratedAudio {
    pub samples: *const c_float,
    pub n: i32,
    pub sample_rate: i32,
}

/// `SherpaOnnxGeneratedAudioProgressCallbackWithArg`: `(samples, n, progress, arg)` → 1 to go on, 0 to stop.
pub(crate) type ProgressCallback = unsafe extern "C" fn(*const c_float, i32, c_float, *mut c_void) -> i32;

/// All-zero value of a struct made only of pointers, integers and floats: null pointers and zeros, which the C side
/// reads as "not set".
pub(crate) fn zeroed<T>() -> T {
    // SAFETY: only called for the `#[repr(C)]` structs above, whose every field is a raw pointer, an integer or a
    // float (or a struct of those), for which all-zero bytes are a valid value.
    unsafe { std::mem::zeroed() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    /// TS `STRUCT_SIZES`, written from the same header; a difference means one of the two read it wrong.
    #[test]
    fn struct_sizes_are_the_ones_ts_wrote_down_for_v2_0_3() {
        assert_eq!(size_of::<VitsModelConfig>(), 56);
        assert_eq!(size_of::<MatchaModelConfig>(), 56);
        assert_eq!(size_of::<KokoroModelConfig>(), 64);
        assert_eq!(size_of::<KittenModelConfig>(), 48);
        assert_eq!(size_of::<ZipvoiceModelConfig>(), 64);
        assert_eq!(size_of::<PocketModelConfig>(), 64);
        assert_eq!(size_of::<SupertonicModelConfig>(), 56);
        assert_eq!(size_of::<ModelConfig>(), 424);
        assert_eq!(size_of::<TtsConfig>(), 456);
        assert_eq!(size_of::<GenerationConfig>(), 104);
        assert_eq!(size_of::<GeneratedAudio>(), 16);
    }

    #[test]
    fn field_offsets_are_the_ones_ts_writes_to() {
        // `MODEL_CONFIG`.
        assert_eq!(offset_of!(ModelConfig, vits), 0);
        assert_eq!(offset_of!(ModelConfig, num_threads), 56);
        assert_eq!(offset_of!(ModelConfig, debug), 60);
        assert_eq!(offset_of!(ModelConfig, provider), 64);
        assert_eq!(offset_of!(ModelConfig, matcha), 72);
        assert_eq!(offset_of!(ModelConfig, kokoro), 128);
        assert_eq!(offset_of!(ModelConfig, kitten), 192);
        assert_eq!(offset_of!(ModelConfig, zipvoice), 240);
        assert_eq!(offset_of!(ModelConfig, pocket), 304);
        assert_eq!(offset_of!(ModelConfig, supertonic), 368);
        // `TTS_CONFIG`.
        assert_eq!(offset_of!(TtsConfig, model), 0);
        assert_eq!(offset_of!(TtsConfig, rule_fsts), 424);
        assert_eq!(offset_of!(TtsConfig, max_num_sentences), 432);
        assert_eq!(offset_of!(TtsConfig, rule_fars), 440);
        assert_eq!(offset_of!(TtsConfig, silence_scale), 448);
        // `GENERATION_CONFIG`.
        assert_eq!(offset_of!(GenerationConfig, silence_scale), 0);
        assert_eq!(offset_of!(GenerationConfig, speed), 4);
        assert_eq!(offset_of!(GenerationConfig, sid), 8);
        assert_eq!(offset_of!(GenerationConfig, reference_audio), 16);
        assert_eq!(offset_of!(GenerationConfig, reference_audio_len), 24);
        assert_eq!(offset_of!(GenerationConfig, reference_sample_rate), 28);
        assert_eq!(offset_of!(GenerationConfig, reference_text), 32);
        assert_eq!(offset_of!(GenerationConfig, num_steps), 40);
        assert_eq!(offset_of!(GenerationConfig, extra), 48);
        assert_eq!(offset_of!(GenerationConfig, phoneme_codepoints), 56);
        assert_eq!(offset_of!(GenerationConfig, phoneme_codepoints_lens), 64);
        assert_eq!(offset_of!(GenerationConfig, phoneme_codepoints_num_sentences), 72);
        assert_eq!(offset_of!(GenerationConfig, tokens), 80);
        assert_eq!(offset_of!(GenerationConfig, tokens_lens), 88);
        assert_eq!(offset_of!(GenerationConfig, tokens_num_sentences), 96);
        // `GENERATED_AUDIO`.
        assert_eq!(offset_of!(GeneratedAudio, samples), 0);
        assert_eq!(offset_of!(GeneratedAudio, n), 8);
        assert_eq!(offset_of!(GeneratedAudio, sample_rate), 12);
        // The Supertonic paths TS writes at `368 + 8 * i` inside the model config.
        assert_eq!(offset_of!(ModelConfig, supertonic) + offset_of!(SupertonicModelConfig, duration_predictor), 368);
        assert_eq!(offset_of!(ModelConfig, supertonic) + offset_of!(SupertonicModelConfig, voice_style), 368 + 6 * 8);
    }
}
