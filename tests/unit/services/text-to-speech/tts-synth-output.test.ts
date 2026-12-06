import { describe, expect, it } from "bun:test";
import { readSynthOutput } from "../../../../src/services/text-to-speech/tts-synth-runner.ts";

/** A stdout that delivers `text` in the given byte slices, as a pipe does. */
function stdout(text: string, cuts: number[]): ReadableStream<Uint8Array> {
  const bytes = new TextEncoder().encode(text);
  const parts: Uint8Array[] = [];
  let at = 0;
  for (const c of [...cuts, bytes.length]) { parts.push(bytes.slice(at, c)); at = c; }
  return new ReadableStream({ start(ctrl) { for (const p of parts) ctrl.enqueue(p); ctrl.close(); } });
}

describe("readSynthOutput", () => {
  it("hands each piece over as its line arrives, even split across reads, and returns the result line", async () => {
    const a = Buffer.from(new Uint8Array([1, 0, 2, 0])).toString("base64");
    const b = Buffer.from(new Uint8Array([3, 0])).toString("base64");
    const text = `${JSON.stringify({ chunk: a, sr: 44100, atMs: 400 })}\n${JSON.stringify({ chunk: b, sr: 44100, atMs: 900 })}\n{"ok":true,"durationSec":1}\n`;
    const pieces: Array<[number[], number]> = [];
    const last = await readSynthOutput(stdout(text, [7, 40, 61]), (pcm, sr) => pieces.push([[...pcm], sr]));
    expect(pieces).toEqual([[[1, 0, 2, 0], 44100], [[3, 0], 44100]]);
    expect(JSON.parse(last)).toEqual({ ok: true, durationSec: 1 });
  });

  it("keeps a run that prints no pieces working as before", async () => {
    expect(await readSynthOutput(stdout('{"ok":false,"error":"x"}', [5]))).toBe('{"ok":false,"error":"x"}');
  });
});
