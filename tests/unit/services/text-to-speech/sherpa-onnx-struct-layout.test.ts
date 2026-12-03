import { describe, expect, it } from "bun:test";
import {
  GENERATION_CONFIG, MODEL_CONFIG, STRUCT_SIZES, SUPERTONIC_FIELDS, TTS_CONFIG,
  supertonicFieldOffset, writeGenerationConfig, writeSupertonicTtsConfig,
} from "../../../../src/services/text-to-speech/sherpa-onnx-struct-layout.ts";
import { encodeWav16, sherpaLibraryName } from "../../../../src/services/text-to-speech/sherpa-onnx-ffi.ts";

// The layout is read off sherpa-onnx v2.0.3's c-api.h by hand; these pin the arithmetic so an edit
// cannot shift one member without the sums below noticing.
describe("sherpa-onnx v2.0.3 struct layout", () => {
  it("places each nested model struct right after the previous one", () => {
    expect(MODEL_CONFIG.numThreads).toBe(MODEL_CONFIG.vits + STRUCT_SIZES.vits);
    expect(MODEL_CONFIG.provider).toBe(MODEL_CONFIG.debug + 4);
    expect(MODEL_CONFIG.matcha).toBe(MODEL_CONFIG.provider + 8);
    expect(MODEL_CONFIG.kokoro).toBe(MODEL_CONFIG.matcha + STRUCT_SIZES.matcha);
    expect(MODEL_CONFIG.kitten).toBe(MODEL_CONFIG.kokoro + STRUCT_SIZES.kokoro);
    expect(MODEL_CONFIG.zipvoice).toBe(MODEL_CONFIG.kitten + STRUCT_SIZES.kitten);
    expect(MODEL_CONFIG.pocket).toBe(MODEL_CONFIG.zipvoice + STRUCT_SIZES.zipvoice);
    expect(MODEL_CONFIG.supertonic).toBe(MODEL_CONFIG.pocket + STRUCT_SIZES.pocket);
    expect(STRUCT_SIZES.modelConfig).toBe(MODEL_CONFIG.supertonic + STRUCT_SIZES.supertonic);
    expect(STRUCT_SIZES.supertonic).toBe(SUPERTONIC_FIELDS.length * 8);
  });

  it("puts the TTS config's own fields after the model config, 8-aligned", () => {
    expect(TTS_CONFIG.ruleFsts).toBe(STRUCT_SIZES.modelConfig);
    expect(TTS_CONFIG.ruleFars % 8).toBe(0);
    expect(STRUCT_SIZES.ttsConfig % 8).toBe(0);
    expect(STRUCT_SIZES.ttsConfig).toBeGreaterThan(TTS_CONFIG.silenceScale);
  });

  it("keeps every pointer of the generation config 8-aligned", () => {
    for (const off of [GENERATION_CONFIG.referenceAudio, GENERATION_CONFIG.referenceText, GENERATION_CONFIG.extra,
      GENERATION_CONFIG.phonemeCodepoints, GENERATION_CONFIG.phonemeCodepointsLens, GENERATION_CONFIG.tokens,
      GENERATION_CONFIG.tokensLens]) expect(off % 8).toBe(0);
    expect(STRUCT_SIZES.generationConfig).toBe(GENERATION_CONFIG.tokensNumSentences + 8);
  });

  it("writes the Supertonic paths, threads, provider and silence where the library reads them", () => {
    const buf = new Uint8Array(STRUCT_SIZES.ttsConfig);
    const seen: string[] = [];
    const pointerOf = (s: string) => { seen.push(s); return 1000 + seen.length; };
    const paths = Object.fromEntries(SUPERTONIC_FIELDS.map((f) => [f, `/m/${f}`])) as Record<(typeof SUPERTONIC_FIELDS)[number], string>;
    writeSupertonicTtsConfig(new DataView(buf.buffer), { paths, numThreads: 4, provider: "cpu", silenceScale: 0.2 }, pointerOf);
    const v = new DataView(buf.buffer);
    expect(v.getInt32(MODEL_CONFIG.numThreads, true)).toBe(4);
    expect(seen[Number(v.getBigUint64(MODEL_CONFIG.provider, true)) - 1001]).toBe("cpu");
    for (const f of SUPERTONIC_FIELDS) {
      expect(seen[Number(v.getBigUint64(supertonicFieldOffset(f), true)) - 1001]).toBe(`/m/${f}`);
    }
    expect(v.getInt32(TTS_CONFIG.maxNumSentences, true)).toBe(1);
    expect(v.getFloat32(TTS_CONFIG.silenceScale, true)).toBeCloseTo(0.2);
    // Every other model stays zero: that is how the library knows it is not Kokoro or VITS.
    expect(buf.subarray(MODEL_CONFIG.matcha, MODEL_CONFIG.supertonic).every((b) => b === 0)).toBe(true);
  });

  it("writes the generation options", () => {
    const buf = new Uint8Array(STRUCT_SIZES.generationConfig);
    writeGenerationConfig(new DataView(buf.buffer), { sid: 3, speed: 1.1, numSteps: 8, extra: "{}", silenceScale: 0.2 }, () => 77);
    const v = new DataView(buf.buffer);
    expect(v.getInt32(GENERATION_CONFIG.sid, true)).toBe(3);
    expect(v.getFloat32(GENERATION_CONFIG.speed, true)).toBeCloseTo(1.1);
    expect(v.getInt32(GENERATION_CONFIG.numSteps, true)).toBe(8);
    expect(v.getBigUint64(GENERATION_CONFIG.extra, true)).toBe(77n);
    expect(v.getBigUint64(GENERATION_CONFIG.referenceAudio, true)).toBe(0n);
  });

  it("refuses a buffer too small to hold the struct", () => {
    expect(() => writeGenerationConfig(new DataView(new ArrayBuffer(8)), { sid: 0, speed: 1, numSteps: 5, extra: "", silenceScale: 0 }, () => 1)).toThrow();
  });
});

describe("helpers", () => {
  it("names the library per platform", () => {
    expect(sherpaLibraryName("win32")).toBe("sherpa-onnx-c-api.dll");
    expect(sherpaLibraryName("darwin")).toBe("libsherpa-onnx-c-api.dylib");
    expect(sherpaLibraryName("linux")).toBe("libsherpa-onnx-c-api.so");
  });

  it("writes a 16-bit mono WAV and clips out-of-range samples", () => {
    const wav = encodeWav16(new Float32Array([0, 1, -1, 2]), 44100);
    const v = new DataView(wav.buffer);
    expect(String.fromCharCode(...wav.subarray(0, 4))).toBe("RIFF");
    expect(v.getUint32(24, true)).toBe(44100);
    expect(v.getUint32(40, true)).toBe(8);
    expect(v.getInt16(46, true)).toBe(0x7fff);
    expect(v.getInt16(48, true)).toBe(-0x8000);
    expect(v.getInt16(50, true)).toBe(0x7fff);
  });
});
