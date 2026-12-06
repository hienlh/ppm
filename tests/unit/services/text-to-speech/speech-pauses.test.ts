import { describe, expect, it } from "bun:test";
import { tightenPauses } from "../../../../src/services/text-to-speech/speech-pauses.ts";

const RATE = 1000; // 10 samples per 10 ms frame keeps the arithmetic readable

/** Builds audio from [kind, seconds] runs: "s" is speech (a loud tone), "q" is silence. */
function audio(runs: Array<["s" | "q", number]>): Float32Array {
  const parts = runs.map(([kind, sec]) => {
    const a = new Float32Array(Math.round(sec * RATE));
    if (kind === "s") for (let i = 0; i < a.length; i++) a[i] = i % 2 ? 0.5 : -0.5;
    return a;
  });
  const out = new Float32Array(parts.reduce((n, p) => n + p.length, 0));
  let at = 0;
  for (const p of parts) { out.set(p, at); at += p.length; }
  return out;
}

const seconds = (a: Float32Array) => a.length / RATE;
const speech = (a: Float32Array) => a.reduce((n, v) => n + (v !== 0 ? 1 : 0), 0) / RATE;

describe("tightenPauses", () => {
  it("cuts the long silences the model leaves after a comma or full stop, keeping every sound", () => {
    // What a reply looked like: 1.2 s and 2.7 s gaps between clauses.
    const a = audio([["s", 0.8], ["q", 1.2], ["s", 2], ["q", 2.7], ["s", 1.5]]);
    const out = tightenPauses(a, RATE);
    expect(speech(out)).toBeCloseTo(speech(a), 5);
    expect(seconds(out)).toBeCloseTo(0.8 + 0.4 + 2 + 0.4 + 1.5, 2);
  });

  it("leaves a natural pause alone", () => {
    const a = audio([["s", 1], ["q", 0.3], ["s", 1]]);
    expect(tightenPauses(a, RATE)).toBe(a);
  });

  it("trims silence before the first word and after the last to a short edge", () => {
    const a = audio([["q", 1.5], ["s", 1], ["q", 2]]);
    const out = tightenPauses(a, RATE);
    expect(seconds(out)).toBeCloseTo(0.1 + 1 + 0.1, 2);
  });

  it("returns silence and empty audio as they are", () => {
    expect(tightenPauses(new Float32Array(0), RATE).length).toBe(0);
    const quiet = audio([["q", 0.05]]);
    expect(seconds(tightenPauses(quiet, RATE))).toBeLessThanOrEqual(0.1);
  });
});
