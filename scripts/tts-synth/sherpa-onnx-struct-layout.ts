/**
 * Byte layout of the sherpa-onnx C API structs the TTS host fills in by hand, for the pinned
 * release (v2.0.3, `include/sherpa-onnx/c-api/c-api.h`). There is no way to ask a shared library
 * for a struct's layout, so the offsets are written out — and a wrong one does not fail, it writes
 * a neighbouring field. They hold on every platform PPM ships for (Windows x64/arm64, macOS,
 * Linux x64/arm64): pointers are 8 bytes, `int32_t` and `float` are 4, and each struct is
 * aligned to 8 because it holds pointers. Moving to another sherpa-onnx release means re-reading
 * the header and this table (`sherpa-onnx-struct-layout.test.ts` pins the sizes).
 *
 * Every nested model struct must be present in `SherpaOnnxOfflineTtsModelConfig` even though only
 * `supertonic` is filled: the C side reads them all, and zeros mean "not this model".
 */

/** `SherpaOnnxOfflineTtsSupertonicModelConfig`: seven paths. */
export const SUPERTONIC_FIELDS = [
  "duration_predictor", "text_encoder", "vector_estimator", "vocoder", "tts_json", "unicode_indexer", "voice_style",
] as const;
export type SupertonicField = (typeof SUPERTONIC_FIELDS)[number];

/** Sizes of the nested model structs, in declaration order (see the header). */
export const STRUCT_SIZES = {
  vits: 56, // 4 ptr, 3 float (+4 pad), 1 ptr
  matcha: 56, // 5 ptr, 2 float, 1 ptr
  kokoro: 64, // 4 ptr, 1 float (+4 pad), 3 ptr
  kitten: 48, // 4 ptr, 1 float (+4 pad), 1 ptr
  zipvoice: 64, // 6 ptr, 4 float
  pocket: 64, // 7 ptr, 1 int32 (+4 pad)
  supertonic: 56, // 7 ptr
  modelConfig: 424,
  ttsConfig: 456,
  generationConfig: 104,
} as const;

/** `SherpaOnnxOfflineTtsModelConfig` (and its first members inside `SherpaOnnxOfflineTtsConfig`). */
export const MODEL_CONFIG = {
  vits: 0,
  numThreads: 56,
  debug: 60,
  provider: 64,
  matcha: 72,
  kokoro: 128,
  kitten: 192,
  zipvoice: 240,
  pocket: 304,
  supertonic: 368,
} as const;

/** `SherpaOnnxOfflineTtsConfig`: the model config, then four fields after it. */
export const TTS_CONFIG = {
  model: 0,
  ruleFsts: 424,
  maxNumSentences: 432,
  ruleFars: 440,
  silenceScale: 448,
} as const;

/** `SherpaOnnxGenerationConfig`. */
export const GENERATION_CONFIG = {
  silenceScale: 0,
  speed: 4,
  sid: 8,
  referenceAudio: 16,
  referenceAudioLen: 24,
  referenceSampleRate: 28,
  referenceText: 32,
  numSteps: 40,
  extra: 48,
  phonemeCodepoints: 56,
  phonemeCodepointsLens: 64,
  phonemeCodepointsNumSentences: 72,
  tokens: 80,
  tokensLens: 88,
  tokensNumSentences: 96,
} as const;

/** `SherpaOnnxGeneratedAudio`. */
export const GENERATED_AUDIO = { samples: 0, n: 8, sampleRate: 12 } as const;

/** Offset of a Supertonic path inside the whole `SherpaOnnxOfflineTtsConfig`. */
export function supertonicFieldOffset(field: SupertonicField): number {
  return TTS_CONFIG.model + MODEL_CONFIG.supertonic + SUPERTONIC_FIELDS.indexOf(field) * 8;
}

/** A C string is written as a pointer; the caller turns each string into one and keeps it alive. */
export type PointerOf = (s: string) => number | bigint;

export interface SupertonicTtsConfig {
  paths: Record<SupertonicField, string>;
  numThreads: number;
  provider: string;
  /** Pause between sentences (the CLI's default is 0.2). */
  silenceScale: number;
  /**
   * Sentences the model reads in one pass. 1 (the CLI's default) unless set: reading a whole
   * answer in one pass garbled it (Whisper got back a third of it wrong, against 7% for one).
   */
  maxNumSentences?: number;
}

function writePointer(view: DataView, offset: number, p: number | bigint): void {
  view.setBigUint64(offset, typeof p === "bigint" ? p : BigInt(p), true);
}

/** Fills a zeroed `SherpaOnnxOfflineTtsConfig` for a Supertonic model. */
export function writeSupertonicTtsConfig(view: DataView, cfg: SupertonicTtsConfig, pointerOf: PointerOf): void {
  if (view.byteLength < STRUCT_SIZES.ttsConfig) throw new Error("config buffer too small");
  view.setInt32(MODEL_CONFIG.numThreads, cfg.numThreads, true);
  view.setInt32(MODEL_CONFIG.debug, 0, true);
  writePointer(view, MODEL_CONFIG.provider, pointerOf(cfg.provider));
  for (const field of SUPERTONIC_FIELDS) writePointer(view, supertonicFieldOffset(field), pointerOf(cfg.paths[field]));
  view.setInt32(TTS_CONFIG.maxNumSentences, cfg.maxNumSentences ?? 1, true);
  view.setFloat32(TTS_CONFIG.silenceScale, cfg.silenceScale, true);
}

export interface GenerationOptions {
  sid: number;
  speed: number;
  numSteps: number;
  /** Model-specific JSON; Supertonic reads the language from it. */
  extra: string;
  silenceScale: number;
}

/** Fills a zeroed `SherpaOnnxGenerationConfig`. */
export function writeGenerationConfig(view: DataView, opts: GenerationOptions, pointerOf: PointerOf): void {
  if (view.byteLength < STRUCT_SIZES.generationConfig) throw new Error("generation buffer too small");
  view.setFloat32(GENERATION_CONFIG.silenceScale, opts.silenceScale, true);
  view.setFloat32(GENERATION_CONFIG.speed, opts.speed, true);
  view.setInt32(GENERATION_CONFIG.sid, opts.sid, true);
  view.setInt32(GENERATION_CONFIG.numSteps, opts.numSteps, true);
  writePointer(view, GENERATION_CONFIG.extra, pointerOf(opts.extra));
}
