import { describe, expect, test } from "bun:test";
import {
  SealedChannel, deriveDirectionKeys, ecdhShared, generateEphemeralKeyPair, sessionKeysFor,
} from "../../../../src/web/remote-viewer/transport/sealed-channel";
import { FrameKind, SEALED_FRAME } from "../../../../src/web/remote-viewer/transport/sealed-channel-format";

/** Both ends of one channel, keyed the way the two peers would key it. */
async function pair(th = new Uint8Array(32).fill(7)) {
  const viewer = await generateEphemeralKeyPair();
  const service = await generateEphemeralKeyPair();
  const vKeys = await deriveDirectionKeys(await ecdhShared(viewer.privateKey, service.publicRaw), th);
  const sKeys = await deriveDirectionKeys(await ecdhShared(service.privateKey, viewer.publicRaw), th);
  return {
    v: new SealedChannel(await sessionKeysFor(vKeys, "viewer")),
    s: new SealedChannel(await sessionKeysFor(sKeys, "service")),
  };
}

const text = (s: string) => new TextEncoder().encode(s);

describe("sealed channel", () => {
  test("both peers derive the same keys and open each other's frames", async () => {
    const { v, s } = await pair();
    expect(new TextDecoder().decode((await s.open(await v.seal(FrameKind.control, text("ping")))).payload)).toBe("ping");
    expect([...(await v.open(await s.seal(FrameKind.video, new Uint8Array([9])))).payload]).toEqual([9]);
  });

  test("a different transcript hash gives keys that do not open (a swapped key is caught)", async () => {
    const viewer = await generateEphemeralKeyPair();
    const service = await generateEphemeralKeyPair();
    const v = new SealedChannel(await sessionKeysFor(await deriveDirectionKeys(await ecdhShared(viewer.privateKey, service.publicRaw), new Uint8Array(32).fill(1)), "viewer"));
    const s = new SealedChannel(await sessionKeysFor(await deriveDirectionKeys(await ecdhShared(service.privateKey, viewer.publicRaw), new Uint8Array(32).fill(2)), "service"));
    await expect(s.open(await v.seal(FrameKind.control, text("x")))).rejects.toThrow("did not authenticate");
  });

  test("a side never opens its own frames: each direction has its own key", async () => {
    const { v } = await pair();
    await expect(v.open(await v.seal(FrameKind.control, text("x")))).rejects.toThrow();
  });

  test("a dropped frame closes the channel: counters rise by exactly one", async () => {
    const { v, s } = await pair();
    await v.seal(FrameKind.control, text("lost"));
    await expect(s.open(await v.seal(FrameKind.control, text("next")))).rejects.toThrow("counter skipped");
    expect(s.isClosed).toBe(true);
  });

  test("a replay closes the channel", async () => {
    const { v, s } = await pair();
    const frame = await v.seal(FrameKind.control, text("once"));
    await s.open(frame);
    await expect(s.open(frame)).rejects.toThrow("counter repeated");
  });

  test("plain or unknown kinds are never sealed or opened", async () => {
    const { v, s } = await pair();
    await expect(v.seal(FrameKind.plain, text("x"))).rejects.toThrow();
    const frame = await v.seal(FrameKind.control, text("x"));
    frame[0] = 0x7f;
    await expect(s.open(frame)).rejects.toThrow("unknown frame kind");
  });

  test("short and oversized frames are refused", async () => {
    const { s } = await pair();
    await expect(s.open(new Uint8Array(4))).rejects.toThrow("too short");
    const { s: s2 } = await pair();
    await expect(s2.open(new Uint8Array(4 * 1024 * 1024 + 1))).rejects.toThrow("too large");
    expect(SEALED_FRAME.headerBytes).toBe(9);
  });
});
