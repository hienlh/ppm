import { describe, expect, test } from "bun:test";
import { textChunks, toConsoleMessages } from "../../../../src/web/remote-viewer/console-host/console-input-mapper";
import { annexBNalUnits, codecFromAccessUnit } from "../../../../src/web/remote-viewer/console-host/h264-codec-from-access-unit";
import { isValidViewerMessage } from "../../../../src/web/remote-viewer/transport/service-protocol";

/** Everything the mapper emits must be a message the service accepts. */
function mapped(msg: Record<string, unknown>) {
  const out = toConsoleMessages(msg);
  for (const m of out) expect([JSON.stringify(m), isValidViewerMessage(m)]).toEqual([JSON.stringify(m), true]);
  return out;
}

describe("viewer input → console host input", () => {
  test("a pointer move carries no button", () => {
    expect(mapped({ type: "pointer", xFrac: 0.25, yFrac: 0.5, button: null, down: null }))
      .toEqual([{ t: "input", e: { k: "pointer", x: 0.25, y: 0.5 } }]);
  });

  test("a press keeps its button, middle included, and fractions are clamped to the frame", () => {
    expect(mapped({ type: "pointer", xFrac: 1.2, yFrac: -0.1, button: "middle", down: true }))
      .toEqual([{ t: "input", e: { k: "pointer", x: 1, y: 0, button: "middle", down: true } }]);
  });

  test("wheel is clamped to the service's range", () => {
    expect(mapped({ type: "wheel", dy: -1e9 })).toEqual([{ t: "input", e: { k: "wheel", dy: -12000 } }]);
  });

  test("keys pass by code; a code the service refuses is dropped, not sent", () => {
    expect(mapped({ type: "key", code: "KeyA", down: false })).toEqual([{ t: "input", e: { k: "key", code: "KeyA", down: false } }]);
    expect(mapped({ type: "key", code: "Key A", down: true })).toEqual([]);
  });

  test("release-all uses the protocol's kebab-case tag", () => {
    expect(mapped({ type: "releaseAll" })).toEqual([{ t: "input", e: { k: "release-all" } }]);
  });

  test("Vietnamese text survives; long text is split by character, never inside one", () => {
    expect(mapped({ type: "text", text: "xin chào\r\nbạn" })).toEqual([{ t: "input", e: { k: "text", text: "xin chào\nbạn" } }]);
    const long = "ở".repeat(300);
    const chunks = textChunks(long);
    expect(chunks.map((c) => [...c].length)).toEqual([256, 44]);
    expect(chunks.join("")).toBe(long);
  });

  test("control characters are stripped, and text that is only control characters sends nothing", () => {
    expect(mapped({ type: "text", text: "a\u0003b" })).toEqual([{ t: "input", e: { k: "text", text: "ab" } }]);
    expect(mapped({ type: "text", text: "\u0003" })).toEqual([]);
  });

  test("messages that are not input are not forwarded", () => {
    expect(mapped({ type: "ping" })).toEqual([]);
    expect(mapped({ type: "cursor", show: true })).toEqual([]);
  });
});

describe("codec string from a key frame", () => {
  test("found from the SPS inside an Annex-B access unit", () => {
    const au = new Uint8Array([0, 0, 0, 1, 0x67, 0x64, 0x00, 0x28, 0xac, 0, 0, 1, 0x68, 0xee, 0, 0, 1, 0x65, 0x88]);
    expect(annexBNalUnits(au).map((n) => n[0]! & 0x1f)).toEqual([7, 8, 5]);
    expect(codecFromAccessUnit(au)).toBe("avc1.640028");
  });

  test("a delta frame has none", () => {
    expect(codecFromAccessUnit(new Uint8Array([0, 0, 0, 1, 0x41, 0x9a]))).toBeNull();
  });
});
