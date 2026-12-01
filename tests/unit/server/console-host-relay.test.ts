/**
 * The relay between a browser and the Console Host service, driven end to end: a real Bun
 * WebSocket server running the relay's handlers, and a stand-in service listening on a real
 * local pipe (a named pipe on Windows, a Unix socket elsewhere).
 */
import { afterEach, describe, expect, test } from "bun:test";
import net from "node:net";
import { readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { randomBytes } from "node:crypto";
import {
  createConsoleHostRelay,
  relayUpgradeRefusal,
  type ConsoleHostRelayOptions,
} from "../../../src/server/ws/console-host-relay.ts";
import { encodeLengthPrefixedFrame, LengthPrefixedFrameDecoder } from "../../../src/services/console-host/length-prefixed-frames.ts";
import { RELAY_CLOSE } from "../../../src/shared/console-host.ts";

let seq = 0;
function pipePath(): string {
  const id = `${process.pid}-${Date.now()}-${seq++}`;
  return process.platform === "win32" ? String.raw`\\.\pipe\ppm-test-console-host-relay-` + id : join(tmpdir(), `ppm-chr-${id}.sock`);
}

interface FakeService {
  path: string;
  /** Frames the service received, decoded from the pipe. */
  frames: Uint8Array[];
  conns: net.Socket[];
  onFrame?: (f: Uint8Array, c: net.Socket) => void;
  close: () => void;
}

async function fakeService(maxFrame = 8 * 1024 * 1024): Promise<FakeService> {
  const path = pipePath();
  const svc: FakeService = { path, frames: [], conns: [], close: () => server.close() };
  const server = net.createServer((c) => {
    svc.conns.push(c);
    const dec = new LengthPrefixedFrameDecoder(maxFrame);
    c.on("data", (d) => {
      for (const f of dec.push(d)) { svc.frames.push(f); svc.onFrame?.(f, c); }
    });
    c.on("error", () => {});
  });
  await new Promise<void>((r) => server.listen(path, r));
  cleanups.push(() => { for (const c of svc.conns) c.destroy(); server.close(); });
  return svc;
}

function relayServer(opts: Partial<ConsoleHostRelayOptions> & { pipePath: () => string }) {
  const relay = createConsoleHostRelay({ connectTimeoutMs: 2_000, maxFrameBytes: 4 * 1024 * 1024, maxBufferedBytes: 8 * 1024 * 1024, ...opts });
  const server = Bun.serve({
    port: 0,
    hostname: "127.0.0.1",
    fetch(req, srv) {
      return srv.upgrade(req, { data: { type: "console-host-relay" } }) ? undefined : new Response("no", { status: 400 });
    },
    websocket: {
      open: (ws: any) => relay.open(ws),
      message: (ws: any, m: any) => relay.message(ws, m),
      drain: (ws: any) => relay.drain(ws),
      close: (ws: any) => relay.close(ws),
    },
  });
  cleanups.push(() => server.stop(true));
  return { relay, url: `ws://127.0.0.1:${server.port}/` };
}

interface Viewer {
  ws: WebSocket;
  got: Uint8Array[];
  closed: Promise<{ code: number; reason: string }>;
}

function viewer(url: string): Promise<Viewer> {
  const ws = new WebSocket(url);
  ws.binaryType = "arraybuffer";
  const got: Uint8Array[] = [];
  ws.onmessage = (e) => got.push(new Uint8Array(e.data as ArrayBuffer));
  const closed = new Promise<{ code: number; reason: string }>((r) => { ws.onclose = (e) => r({ code: e.code, reason: e.reason }); });
  cleanups.push(() => ws.close());
  return new Promise((res, rej) => { ws.onopen = () => res({ ws, got, closed }); ws.onerror = () => rej(new Error("ws error")); });
}

async function until(cond: () => boolean, ms = 3_000): Promise<void> {
  const t = Date.now();
  while (!cond()) {
    if (Date.now() - t > ms) throw new Error("timed out");
    await Bun.sleep(5);
  }
}

const cleanups: Array<() => void> = [];
afterEach(() => { while (cleanups.length) { try { cleanups.pop()!(); } catch { /* ignore */ } } });

describe("console host relay", () => {
  test("bytes from the viewer reach the service unchanged, one frame per message", async () => {
    const svc = await fakeService();
    const { url } = relayServer({ pipePath: () => svc.path });
    const v = await viewer(url);
    const sent = [new Uint8Array([0, 1, 2, 255]), randomBytes(70_000), new Uint8Array(0), randomBytes(3 * 1024 * 1024)];
    for (const s of sent) v.ws.send(s);
    v.ws.send("{\"t\":\"hello\"}");
    await until(() => svc.frames.length === sent.length + 1);
    for (let i = 0; i < sent.length; i++) expect(Buffer.from(svc.frames[i]!).equals(Buffer.from(sent[i]!))).toBe(true);
    expect(new TextDecoder().decode(svc.frames[sent.length])).toBe("{\"t\":\"hello\"}");
  });

  test("frames from the service reach the viewer unchanged, however the pipe splits them", async () => {
    const svc = await fakeService();
    const { url } = relayServer({ pipePath: () => svc.path });
    const v = await viewer(url);
    await until(() => svc.conns.length === 1);
    const out = [randomBytes(10), randomBytes(200_000), new Uint8Array(0), randomBytes(5)];
    const stream = Buffer.concat(out.map((f) => Buffer.from(encodeLengthPrefixedFrame(f))));
    // Odd-sized writes so prefixes and payloads straddle reads.
    for (let off = 0; off < stream.length; off += 7_777) svc.conns[0]!.write(stream.subarray(off, off + 7_777));
    await until(() => v.got.length === out.length);
    for (let i = 0; i < out.length; i++) expect(Buffer.from(v.got[i]!).equals(Buffer.from(out[i]!))).toBe(true);
  });

  test("what the viewer sends before the pipe opens is delivered first, in order", async () => {
    const svc = await fakeService();
    const { url } = relayServer({ pipePath: () => svc.path });
    const ws = new WebSocket(url);
    ws.binaryType = "arraybuffer";
    cleanups.push(() => ws.close());
    await new Promise<void>((r) => { ws.onopen = () => { ws.send(new Uint8Array([1])); ws.send(new Uint8Array([2])); r(); }; });
    await until(() => svc.frames.length === 2);
    expect(svc.frames.map((f) => f[0])).toEqual([1, 2]);
  });

  test("a frame from the viewer over the limit closes the relay and the pipe", async () => {
    const svc = await fakeService();
    const { url } = relayServer({ pipePath: () => svc.path, maxFrameBytes: 1024 });
    const v = await viewer(url);
    await until(() => svc.conns.length === 1);
    const pipeEnded = new Promise<void>((r) => svc.conns[0]!.on("close", () => r()));
    v.ws.send(new Uint8Array(1025));
    expect((await v.closed).code).toBe(RELAY_CLOSE.tooLarge);
    await pipeEnded;
    expect(svc.frames.length).toBe(0);
  });

  test("a length prefix from the service over the limit closes the relay", async () => {
    const svc = await fakeService();
    const { url } = relayServer({ pipePath: () => svc.path, maxFrameBytes: 1024 });
    const v = await viewer(url);
    await until(() => svc.conns.length === 1);
    const head = new Uint8Array(4);
    new DataView(head.buffer).setUint32(0, 1025, false);
    svc.conns[0]!.write(head);
    expect((await v.closed).code).toBe(RELAY_CLOSE.tooLarge);
    expect(v.got.length).toBe(0);
  });

  test("no service listening closes with 'service unavailable'", async () => {
    const { url } = relayServer({ pipePath: () => pipePath() });
    const v = await viewer(url);
    expect((await v.closed).code).toBe(RELAY_CLOSE.serviceUnavailable);
  });

  test("the service closing the pipe closes the viewer's socket", async () => {
    const svc = await fakeService();
    const { url } = relayServer({ pipePath: () => svc.path });
    const v = await viewer(url);
    await until(() => svc.conns.length === 1);
    svc.conns[0]!.end();
    expect((await v.closed).code).toBe(RELAY_CLOSE.serviceClosed);
  });

  test("the viewer closing its socket closes the pipe", async () => {
    const svc = await fakeService();
    const { url, relay } = relayServer({ pipePath: () => svc.path });
    const v = await viewer(url);
    await until(() => svc.conns.length === 1);
    const pipeClosed = new Promise<void>((r) => svc.conns[0]!.on("close", () => r()));
    v.ws.close();
    await pipeClosed;
    await until(() => !relay.hasActive());
  });

  test("a second viewer takes the relay over; the first is told it was replaced", async () => {
    const svc = await fakeService();
    const { url } = relayServer({ pipePath: () => svc.path });
    const first = await viewer(url);
    await until(() => svc.conns.length === 1);
    const firstPipe = new Promise<void>((r) => svc.conns[0]!.on("close", () => r()));
    const second = await viewer(url);
    expect((await first.closed).code).toBe(RELAY_CLOSE.replaced);
    await firstPipe;
    await until(() => svc.conns.length === 2);
    second.ws.send(new Uint8Array([9]));
    await until(() => svc.frames.length === 1);
    expect(svc.frames[0]![0]).toBe(9);
  });

  test("a service that sends faster than the viewer reads is paused, not buffered without end", async () => {
    const svc = await fakeService();
    const { url } = relayServer({ pipePath: () => svc.path, maxBufferedBytes: 256 * 1024 });
    const v = await viewer(url);
    await until(() => svc.conns.length === 1);
    const frame = Buffer.from(encodeLengthPrefixedFrame(randomBytes(64 * 1024)));
    for (let i = 0; i < 200; i++) svc.conns[0]!.write(frame);
    await until(() => v.got.length === 200, 10_000);
    expect(v.got.every((g) => g.byteLength === 64 * 1024)).toBe(true);
  });
});

describe("relay upgrade check", () => {
  const url = (q: string) => new URL(`ws://h/ws/console-host-relay${q}`);
  const auth = { enabled: true, token: "t0k" };
  test("no token or a wrong token is 401", () => {
    expect(relayUpgradeRefusal(url(""), auth, true)?.status).toBe(401);
    expect(relayUpgradeRefusal(url("?token=nope"), auth, true)?.status).toBe(401);
  });
  test("PPM authentication off is refused rather than open", () => {
    expect(relayUpgradeRefusal(url("?token=t0k"), { enabled: false, token: "" }, true)?.status).toBe(403);
  });
  test("an empty configured token never matches", () => {
    expect(relayUpgradeRefusal(url("?token="), { enabled: true, token: "" }, true)?.status).toBe(401);
  });
  test("no service on this platform is 404", () => {
    expect(relayUpgradeRefusal(url("?token=t0k"), auth, false)?.status).toBe(404);
  });
  test("the right token upgrades", () => {
    expect(relayUpgradeRefusal(url("?token=t0k"), auth, true)).toBeNull();
  });
});

describe("relay stays blind", () => {
  const files = [
    "src/server/ws/console-host-relay.ts",
    "src/services/console-host/length-prefixed-frames.ts",
  ];
  test.each(files)("%s never parses what it carries", (f) => {
    const src = readFileSync(join(import.meta.dir, "../../..", f), "utf8");
    expect(src).not.toMatch(/JSON\.parse/);
    // Text is only ever encoded (viewer → pipe), never decoded back into a string to look at.
    expect(src).not.toMatch(/TextDecoder|\.toString\(\s*["'`](utf-?8|hex|base64)/);
  });
});
