/**
 * The sherpa-onnx C API over `bun:ffi`, just enough to run one Supertonic model: create it once,
 * generate speech for many texts, free each result.
 *
 * Why not the `sherpa-onnx-offline-tts` CLI: on Windows it reads its arguments in the ANSI code
 * page, so "Dạ anh" reaches the model as "D? anh" (measured; the text is never UTF-8 there). The C
 * API takes UTF-8 `char*`, and keeping the model loaded also saves ~0.6 s per reply.
 *
 * Only the speech process (`tts-synth-process.ts`) loads this: a reply takes 4-9 s of CPU, which
 * must never run on the server's thread. Struct layouts live in `sherpa-onnx-struct-layout.ts`.
 */
import { join } from "node:path";
import {
  GENERATED_AUDIO, STRUCT_SIZES, writeGenerationConfig, writeSupertonicTtsConfig,
  type GenerationOptions, type SupertonicTtsConfig,
} from "./sherpa-onnx-struct-layout.ts";

type Ffi = typeof import("bun:ffi");

/** The C API library's file name on this platform. */
export function sherpaLibraryName(platform: NodeJS.Platform = process.platform): string {
  if (platform === "win32") return "sherpa-onnx-c-api.dll";
  if (platform === "darwin") return "libsherpa-onnx-c-api.dylib";
  return "libsherpa-onnx-c-api.so";
}

export interface GeneratedSpeech {
  /** Mono float samples in [-1, 1], copied out of the library's buffer. */
  samples: Float32Array;
  sampleRate: number;
}

export interface SherpaTts {
  numSpeakers: number;
  sampleRate: number;
  /**
   * Reads `text`. With `onPiece`, each piece the model makes (Supertonic reads up to `max_len`
   * characters at a time) is handed over as soon as it exists, during the call.
   */
  generate(text: string, opts: GenerationOptions, onPiece?: (samples: Float32Array) => boolean): GeneratedSpeech;
  destroy(): void;
}

const SYMBOLS = {
  SherpaOnnxCreateOfflineTts: { args: ["ptr"], returns: "ptr" },
  SherpaOnnxDestroyOfflineTts: { args: ["ptr"], returns: "void" },
  SherpaOnnxOfflineTtsSampleRate: { args: ["ptr"], returns: "i32" },
  SherpaOnnxOfflineTtsNumSpeakers: { args: ["ptr"], returns: "i32" },
  SherpaOnnxOfflineTtsGenerateWithConfig: { args: ["ptr", "ptr", "ptr", "ptr", "ptr"], returns: "ptr" },
  SherpaOnnxDestroyOfflineTtsGeneratedAudio: { args: ["ptr"], returns: "void" },
} as const;

/** UTF-8, NUL-terminated, kept alive by the caller for as long as the library may read it. */
function cString(s: string): Buffer {
  return Buffer.from(`${s}\0`, "utf8");
}

/**
 * Loads the library from `libDir` and creates a Supertonic TTS. Throws when the library cannot be
 * loaded or the model cannot be created (a wrong path, a struct the library read differently).
 */
export async function openSupertonic(libDir: string, cfg: SupertonicTtsConfig): Promise<SherpaTts> {
  const ffi: Ffi = await import("bun:ffi");
  const lib = ffi.dlopen(join(libDir, sherpaLibraryName()), SYMBOLS as never).symbols as unknown as {
    SherpaOnnxCreateOfflineTts(cfg: unknown): number | null;
    SherpaOnnxDestroyOfflineTts(tts: unknown): void;
    SherpaOnnxOfflineTtsSampleRate(tts: unknown): number;
    SherpaOnnxOfflineTtsNumSpeakers(tts: unknown): number;
    SherpaOnnxOfflineTtsGenerateWithConfig(tts: unknown, text: unknown, cfg: unknown, cb: unknown, arg: unknown): number | null;
    SherpaOnnxDestroyOfflineTtsGeneratedAudio(audio: unknown): void;
  };

  // The strings the config points at; the library copies them during create, but they are kept
  // for the TTS's life anyway, which costs a few hundred bytes.
  const keep: Buffer[] = [];
  const pointerOf = (s: string) => {
    const b = cString(s);
    keep.push(b);
    return ffi.ptr(b);
  };
  const config = new Uint8Array(STRUCT_SIZES.ttsConfig);
  writeSupertonicTtsConfig(new DataView(config.buffer), cfg, pointerOf);
  const tts = lib.SherpaOnnxCreateOfflineTts(ffi.ptr(config));
  if (!tts) throw new Error("sherpa-onnx could not create the Supertonic model (see its log for the reason)");

  let destroyed = false;
  return {
    numSpeakers: lib.SherpaOnnxOfflineTtsNumSpeakers(tts),
    sampleRate: lib.SherpaOnnxOfflineTtsSampleRate(tts),
    generate(text, opts, onPiece) {
      if (destroyed) throw new Error("the TTS was destroyed");
      // `SherpaOnnxGeneratedAudioProgressCallbackWithArg`: (const float *samples, int32_t n, float p,
      // void *arg) → 1 to go on, 0 to stop. Called on this thread, during the call, once per piece;
      // the samples are valid only inside it, so they are copied. Nothing may throw through the
      // native frame: `onPiece` answers false to stop instead, and the caller rethrows.
      const cb = onPiece
        ? new ffi.JSCallback((samplesPtr: number, n: number) => {
          try {
            if (!samplesPtr || n <= 0) return 1;
            return onPiece(new Float32Array(ffi.toArrayBuffer(samplesPtr as never, 0, n * 4).slice(0))) ? 1 : 0;
          } catch {
            return 0;
          }
        }, { args: ["ptr", "i32", "f32", "ptr"], returns: "i32" })
        : null;
      const strings: Buffer[] = [];
      const genPointerOf = (s: string) => {
        const b = cString(s);
        strings.push(b);
        return ffi.ptr(b);
      };
      const gen = new Uint8Array(STRUCT_SIZES.generationConfig);
      writeGenerationConfig(new DataView(gen.buffer), opts, genPointerOf);
      const textBuf = cString(text);
      let audio: number | null;
      try {
        audio = lib.SherpaOnnxOfflineTtsGenerateWithConfig(tts, ffi.ptr(textBuf), ffi.ptr(gen), cb ? cb.ptr : null, null);
      } finally {
        cb?.close();
      }
      if (!audio) throw new Error("sherpa-onnx generated no audio for this text");
      try {
        const header = new DataView(ffi.toArrayBuffer(audio as never, 0, 16));
        const samplesPtr = Number(header.getBigUint64(GENERATED_AUDIO.samples, true));
        const n = header.getInt32(GENERATED_AUDIO.n, true);
        const sampleRate = header.getInt32(GENERATED_AUDIO.sampleRate, true);
        if (!samplesPtr || n <= 0) return { samples: new Float32Array(0), sampleRate };
        // Copied: the library frees its buffer below.
        const samples = new Float32Array(ffi.toArrayBuffer(samplesPtr as never, 0, n * 4).slice(0));
        return { samples, sampleRate };
      } finally {
        lib.SherpaOnnxDestroyOfflineTtsGeneratedAudio(audio);
        // Referenced after the call so nothing collects them while the library runs.
        void strings.length; void textBuf.length;
      }
    },
    destroy() {
      if (destroyed) return;
      destroyed = true;
      lib.SherpaOnnxDestroyOfflineTts(tts);
      keep.length = 0;
    },
  };
}

/** 16-bit PCM mono WAV of `samples` (clipped to [-1, 1]). */
export function encodeWav16(samples: Float32Array, sampleRate: number): Uint8Array {
  const dataBytes = samples.length * 2;
  const out = new Uint8Array(44 + dataBytes);
  const v = new DataView(out.buffer);
  const ascii = (at: number, s: string) => { for (let i = 0; i < s.length; i++) out[at + i] = s.charCodeAt(i); };
  ascii(0, "RIFF");
  v.setUint32(4, 36 + dataBytes, true);
  ascii(8, "WAVE");
  ascii(12, "fmt ");
  v.setUint32(16, 16, true);
  v.setUint16(20, 1, true); // PCM
  v.setUint16(22, 1, true); // mono
  v.setUint32(24, sampleRate, true);
  v.setUint32(28, sampleRate * 2, true);
  v.setUint16(32, 2, true);
  v.setUint16(34, 16, true);
  ascii(36, "data");
  v.setUint32(40, dataBytes, true);
  for (let i = 0; i < samples.length; i++) {
    const s = Math.max(-1, Math.min(1, samples[i]!));
    v.setInt16(44 + i * 2, s < 0 ? s * 0x8000 : s * 0x7fff, true);
  }
  return out;
}
