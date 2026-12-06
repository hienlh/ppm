import { describe, expect, it } from "bun:test";
import { _inflightSize, onceForAnswer } from "../../../../src/services/voice-reply/voice-reply-inflight.ts";

describe("onceForAnswer", () => {
  it("makes one reply when Listen is pressed while Auto-listen is still making the same answer's", async () => {
    let made = 0;
    let release!: () => void;
    const gate = new Promise<void>((r) => { release = r; });
    const make = async () => { made++; await gate; return { path: "a.ogg" }; };
    const auto = onceForAnswer("s1", "text:abc", make);
    const pressed = onceForAnswer("s1", "text:abc", make);
    const otherAnswer = onceForAnswer("s1", "text:def", async () => ({ path: "b.ogg" }));
    release();
    expect(await auto).toEqual({ path: "a.ogg" });
    expect(await pressed).toBe(await auto);
    expect(await otherAnswer).toEqual({ path: "b.ogg" });
    expect(made).toBe(1);
    expect(_inflightSize()).toBe(0);
  });

  it("lets the next attempt run once a failed one is over", async () => {
    await expect(onceForAnswer("s2", "text:x", async () => { throw new Error("speech failed"); })).rejects.toThrow("speech failed");
    expect(await onceForAnswer("s2", "text:x", async () => "ok")).toBe("ok");
  });
});
