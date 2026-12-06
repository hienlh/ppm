import { describe, expect, it } from "bun:test";
import { followReplyStream, replyStream, startReplyStream, type StreamEvent } from "../../../../src/services/voice-reply/voice-reply-stream.ts";

const pcm = (n: number) => new Uint8Array([n, 0]);
const entry = { path: "/u/uploads/aa-voice-reply.ogg", durationSec: 2, lang: "vi", sid: 0, createdAt: "" };

describe("reply streams", () => {
  it("has one stream per answer: a second start follows the first instead of reading it again", async () => {
    let makes = 0;
    let release!: () => void;
    const gate = new Promise<void>((r) => { release = r; });
    const make = async (onChunk: (p: Uint8Array, sr: number) => void) => {
      makes++;
      onChunk(pcm(1), 44100);
      await gate;
      onChunk(pcm(2), 44100);
      return { entry, keys: ["text:abc"] };
    };
    const first = startReplyStream("s1", "text:abc", make);
    const pressed = startReplyStream("s1", "text:abc", make);
    expect(first.isNew).toBe(true);
    expect(pressed.isNew).toBe(false);
    expect(pressed.stream.id).toBe(first.stream.id);
    release();
    expect(await first.stream.result).toEqual({ entry, keys: ["text:abc"] });
    expect(makes).toBe(1);
  });

  it("gives a late follower every piece read so far, then the rest, then the stored reply", async () => {
    let release!: () => void;
    const gate = new Promise<void>((r) => { release = r; });
    const { stream } = startReplyStream("s2", "text:def", async (onChunk) => {
      onChunk(pcm(1), 44100);
      onChunk(pcm(2), 44100);
      await gate;
      onChunk(pcm(3), 44100);
      return { entry, keys: ["text:def"] };
    });
    const seen: StreamEvent[] = [];
    followReplyStream(stream.id, (e) => seen.push(e));
    expect(seen.map((e) => e.type)).toEqual(["chunk", "chunk"]);
    release();
    await stream.result;
    expect(seen.map((e) => (e.type === "chunk" ? e.pcm[0] : e.type))).toEqual([1, 2, 3, "done"]);
    // Finished, it is still there for a follower catching up, which gets it all at once.
    const late: StreamEvent[] = [];
    followReplyStream(stream.id, (e) => late.push(e));
    expect(late.map((e) => e.type)).toEqual(["chunk", "chunk", "chunk", "done"]);
    // And the next press on that answer starts a new reading only if nothing is stored (the route checks).
    expect(startReplyStream("s2", "text:def", async () => null).isNew).toBe(true);
  });

  it("ends with the reason when the reply cannot be made, and never throws", async () => {
    const { stream } = startReplyStream("s3", "text:x", async () => { throw new Error("speech process died"); });
    const outcome = await stream.result;
    expect(outcome).toMatchObject({ failed: 503 });
    const seen: StreamEvent[] = [];
    followReplyStream(stream.id, (e) => seen.push(e));
    expect(seen).toEqual([{ type: "error", status: 503, message: expect.stringContaining("speech process died") }]);
  });

  it("answers an unknown stream with a 404 line", () => {
    const seen: StreamEvent[] = [];
    followReplyStream("00000000-0000-0000-0000-000000000000", (e) => seen.push(e));
    expect(seen[0]).toMatchObject({ type: "error", status: 404 });
    expect(replyStream("nope")).toBeUndefined();
  });
});
