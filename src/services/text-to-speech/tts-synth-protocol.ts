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
  /**
   * Also print each piece as soon as it is read ({@link TtsSynthChunkLine}, one line each), so the
   * first sentence can play while the rest is still being made. The WAV holds the same pieces.
   */
  stream?: boolean;
  /** Longest piece Supertonic reads in one pass (its `max_len`); shorter means sooner first audio. */
  maxChunkChars?: number;
  /**
   * Where ONNX Runtime runs the model: `cpu` (the default), or `cuda` with a CUDA build of ONNX
   * Runtime in `libDir`. sherpa-onnx falls back to the CPU by itself when CUDA cannot start.
   */
  provider?: "cpu" | "cuda";
}

/**
 * One piece of speech, printed by a streaming run before its final line: 16-bit little-endian
 * mono PCM in base64, at `sr` Hz, with its silences already trimmed (`speech-pauses.ts`).
 */
export interface TtsSynthChunkLine {
  chunk: string;
  sr: number;
  /** Milliseconds since the speech process started reading the text. */
  atMs: number;
}

export type TtsSynthResponse =
  | { ok: true; durationSec: number; sampleRate: number; loadMs: number; synthMs: number; firstChunkMs?: number }
  | { ok: false; error: string };

/** Piece length for a streamed reply: about one sentence, so the first is ready in well under a second. */
export const STREAM_MAX_CHUNK_CHARS = 120;
/** Silence kept at each edge of a piece: two edges make the pause between sentences. */
export const CHUNK_EDGE_SEC = 0.15;

/** Float samples to 16-bit little-endian PCM (clipped to [-1, 1]). */
export function pcm16(samples: Float32Array): Uint8Array {
  const out = new Uint8Array(samples.length * 2);
  const v = new DataView(out.buffer);
  for (let i = 0; i < samples.length; i++) {
    const s = Math.max(-1, Math.min(1, samples[i]!));
    v.setInt16(i * 2, s < 0 ? s * 0x8000 : s * 0x7fff, true);
  }
  return out;
}
