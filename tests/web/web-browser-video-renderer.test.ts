/**
 * The web browser's H.264 renderer (ppm/90 D): every unit is acked exactly once — when drawn, or
 * at once when it cannot be decoded — deltas wait for a key unit, and a failed decoder is rebuilt
 * and asks for a key unit.
 */
import { beforeAll, expect, it } from "bun:test";
import { VideoRenderer, type DecoderFactory } from "../../src/web/lib/web-browser/video-renderer";
import { decodeBinaryFrame, type VideoFrame as Unit } from "../../src/shared/web-browser-binary-frames";

beforeAll(() => {
  (globalThis as Record<string, unknown>).EncodedVideoChunk ??= class {
    constructor(readonly init: { type: string; timestamp: number; data: Uint8Array }) {}
    get type() { return this.init.type; }
    get timestamp() { return this.init.timestamp; }
  };
});

interface FakeDecoder {
  state: "unconfigured" | "configured" | "closed";
  chunks: { type: string; timestamp: number }[];
  drawnUpTo: number;
  init: VideoDecoderInit;
  configured?: VideoDecoderConfig;
}

function harness(opts: { configureThrows?: boolean } = {}) {
  const acks: number[] = [];
  const events: string[] = [];
  const decoders: FakeDecoder[] = [];
  const factory: DecoderFactory = (init) => {
    const d: FakeDecoder = { state: "unconfigured", chunks: [], drawnUpTo: 0, init };
    decoders.push(d);
    return {
      get state() { return d.state; },
      configure(c: VideoDecoderConfig) {
        if (opts.configureThrows) throw new Error("not supported");
        d.configured = c;
        d.state = "configured";
      },
      decode(chunk: EncodedVideoChunk) {
        const c = chunk as unknown as { type: string; timestamp: number };
        d.chunks.push({ type: c.type, timestamp: c.timestamp });
      },
      close() { d.state = "closed"; },
    } as unknown as ReturnType<DecoderFactory>;
  };
  const r = new VideoRenderer({
    ack: (seq) => acks.push(seq),
    wantKey: () => events.push("wantKey"),
    unsupported: (why) => events.push("unsupported " + why),
  }, factory);
  /** The decoder outputs the picture of its next undrawn chunk, or of the one `skip` chunks after it. */
  const out = (d: FakeDecoder, skip = 0) => {
    d.drawnUpTo += skip;
    const timestamp = d.chunks[d.drawnUpTo++].timestamp;
    d.init.output({ timestamp, displayWidth: 2560, displayHeight: 1600, close() {} } as unknown as VideoFrame);
  };
  return { r, acks, events, decoders, out };
}
const unit = (seq: number, isKey: boolean): Unit =>
  ({ kind: isKey ? 3 : 4, seq, cssWidth: 1280, cssHeight: 800, isKey, payload: new Uint8Array([0, 0, 0, 1, 0x65]) });

it("acks a unit when its picture is drawn, in order", () => {
  const h = harness();
  h.r.configure("avc1.64002a");
  expect(h.decoders[0].configured).toEqual({ codec: "avc1.64002a", optimizeForLatency: true });
  h.r.push(unit(1, true));
  h.r.push(unit(2, false));
  expect(h.acks).toEqual([]);
  h.out(h.decoders[0]);
  expect(h.acks).toEqual([1]);
  h.out(h.decoders[0]);
  expect(h.acks).toEqual([1, 2]);
  expect(h.decoders[0].chunks.map((c) => c.type)).toEqual(["key", "delta"]);
});

it("a unit that gives no picture is acked with the next picture, so acks never fall behind", () => {
  const h = harness();
  h.r.configure("avc1.64002a");
  h.r.push(unit(1, true));
  h.r.push(unit(2, false));
  h.r.push(unit(3, false));
  h.out(h.decoders[0]);
  h.out(h.decoders[0], 1); // unit 2 gave no picture
  expect(h.acks).toEqual([1, 2, 3]);
});

it("closing (back to JPEG) acks the units still being decoded", () => {
  const h = harness();
  h.r.configure("avc1.64002a");
  h.r.push(unit(1, true));
  h.r.push(unit(2, false));
  h.r.close();
  expect(h.acks).toEqual([1, 2]);
  h.r.push(unit(3, false));
  expect(h.acks).toEqual([1, 2, 3]);
});

it("skips and acks deltas until the first key unit, and anything before configure", () => {
  const h = harness();
  h.r.push(unit(1, true));
  h.r.configure("avc1.64002a");
  h.r.push(unit(2, false));
  h.r.push(unit(3, true));
  expect(h.acks).toEqual([1, 2]);
  expect(h.decoders[0].chunks.map((c) => c.type)).toEqual(["key"]);
});

it("a decoder error acks what was pending, rebuilds, waits for a key and asks for one", () => {
  const h = harness();
  h.r.configure("avc1.64002a");
  h.r.push(unit(1, true));
  h.r.push(unit(2, false));
  h.decoders[0].init.error(new DOMException("decode failed"));
  expect(h.acks).toEqual([1, 2]);
  expect(h.events).toEqual(["wantKey"]);
  expect(h.decoders[0].state).toBe("closed");
  expect(h.decoders[1].state).toBe("configured");
  h.r.push(unit(3, false));
  expect(h.acks).toEqual([1, 2, 3]);
  h.r.push(unit(4, true));
  expect(h.decoders[1].chunks.map((c) => c.type)).toEqual(["key"]);
  // A late error from the decoder already replaced changes nothing.
  h.decoders[0].init.error(new DOMException("late"));
  expect(h.events).toEqual(["wantKey"]);
});

it("a codec the browser cannot configure means back to JPEG", () => {
  const h = harness({ configureThrows: true });
  h.r.configure("avc1.640034");
  expect(h.events).toEqual(["unsupported avc1.640034: not supported"]);
  h.r.push(unit(1, true));
  expect(h.acks).toEqual([1]);
});

it("binary frames of kind 3 and 4 decode as key and delta units", () => {
  const bytes = new Uint8Array(12 + 3);
  const v = new DataView(bytes.buffer);
  v.setUint8(0, 3); v.setUint32(1, 77, true); v.setUint16(5, 1280, true); v.setUint16(7, 800, true);
  bytes.set([1, 2, 3], 12);
  expect(decodeBinaryFrame(bytes)).toEqual({ kind: 3, seq: 77, cssWidth: 1280, cssHeight: 800, isKey: true, payload: new Uint8Array([1, 2, 3]) });
  v.setUint8(0, 4);
  expect((decodeBinaryFrame(bytes) as Unit).isKey).toBe(false);
});
