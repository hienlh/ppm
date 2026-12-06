import { describe, expect, it } from "bun:test";
import { nextStartTime, pcm16ToFloat } from "../../../src/web/lib/voice-reply-stream-player";

describe("playing a reply as it is read", () => {
  it("starts each piece exactly where the last one ends, so pieces join with no gap", () => {
    // First piece: a moment from now. Second, arriving while the first still plays: at its end.
    const first = nextStartTime(10, null);
    expect(first).toBeCloseTo(10.06, 5);
    const firstEnd = first + 2.5;
    expect(nextStartTime(11.2, firstEnd)).toBe(firstEnd);
  });

  it("starts a late piece a moment after it lands, never in the past", () => {
    expect(nextStartTime(20, 18.4)).toBeCloseTo(20.06, 5);
  });

  it("reads 16-bit little-endian PCM", () => {
    const bytes = new Uint8Array([0x00, 0x80, 0xff, 0x7f, 0x00, 0x00, 0x01]);
    const out = pcm16ToFloat(bytes);
    expect(out.length).toBe(3);
    expect(out[0]).toBe(-1);
    expect(out[1]).toBeCloseTo(32767 / 32768, 6);
    expect(out[2]).toBe(0);
  });
});
