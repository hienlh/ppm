/**
 * What the server sends the speech process (`<bin> __tts_synth__`, see `tts-synth-process.ts`)
 * on its stdin, and the one line it answers on stdout. Kept free of `bun:ffi` and of any server
 * import, so both sides and the tests can load it.
 */

export const TTS_SYNTH_SENTINEL = "__tts_synth__";

/** The seven files of a Supertonic model as sherpa-onnx packages it (`tts-models` release). */
export const SUPERTONIC_MODEL_FILES = {
  duration_predictor: "duration_predictor.int8.onnx",
  text_encoder: "text_encoder.int8.onnx",
  vector_estimator: "vector_estimator.int8.onnx",
  vocoder: "vocoder.int8.onnx",
  tts_json: "tts.json",
  unicode_indexer: "unicode_indexer.bin",
  voice_style: "voice.bin",
} as const;

export interface TtsSynthRequest {
  /** Folder holding the sherpa-onnx C API library and onnxruntime. */
  libDir: string;
  /** Folder holding {@link SUPERTONIC_MODEL_FILES}. */
  modelDir: string;
  text: string;
  /** A Supertonic language code (`supertonic-langs.ts`). */
  lang: string;
  sid: number;
  speed: number;
  steps: number;
  numThreads: number;
  /** Where the WAV is written. */
  outPath: string;
}

export type TtsSynthResponse =
  | { ok: true; durationSec: number; sampleRate: number; loadMs: number; synthMs: number }
  | { ok: false; error: string };
