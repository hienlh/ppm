// A viewer on ppm-rs's /ws/console-host-relay for the VM test: `bun relay-client.ts <port> <mode>`, token from
// token.txt. Prints one JSON line: how the socket closed, and for echo what came back.
import { randomBytes } from "node:crypto";
import { readFileSync } from "node:fs";
const [port, mode] = process.argv.slice(2);
const token = readFileSync("C:\\Users\\ppm\\p89g2\\token.txt", "utf8").trim();
const url = `ws://127.0.0.1:${port}/ws/console-host-relay?token=${encodeURIComponent(token)}`;
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
type V = { ws: WebSocket; got: Uint8Array[]; close: { code: number; reason: string } | null; closed: Promise<unknown>; opened: Promise<boolean> };
function open(): V {
  const ws = new WebSocket(url);
  ws.binaryType = "arraybuffer";
  const v = { ws, got: [] as Uint8Array[], close: null } as unknown as V;
  v.closed = new Promise((r) => (ws.onclose = (e) => { v.close = { code: e.code, reason: e.reason }; r(v.close); }));
  v.opened = new Promise((r) => { ws.onopen = () => r(true); ws.onerror = () => r(false); });
  ws.onmessage = (e) => v.got.push(new Uint8Array(e.data as ArrayBuffer));
  return v;
}
const closed = (v: V, ms = 10_000) => Promise.race([v.closed, sleep(ms).then(() => ({ code: "still open" }))]);
async function until(c: () => boolean, ms = 10_000) { const t = Date.now(); while (!c() && Date.now() - t < ms) await sleep(10); }
const t0 = Date.now();
if (mode === "open") {
  const v = open();
  await v.opened;
  console.log(JSON.stringify({ mode, close: await closed(v), ms: Date.now() - t0 }));
} else if (mode === "echo") {
  const v = open();
  await v.opened;
  const frames = [Buffer.from("017b2274223a2268656c6c6f227d", "hex"), Buffer.from([0x10]), randomBytes(1024 * 1024), randomBytes(3)];
  for (const f of frames) v.ws.send(f);
  await until(() => v.got.length === frames.length);
  const same = frames.every((f, i) => v.got[i] && Buffer.from(v.got[i]).equals(f));
  v.ws.close();
  console.log(JSON.stringify({ mode, sent: frames.length, got: v.got.length, same, close: await closed(v), ms: Date.now() - t0 }));
} else if (mode === "replace") {
  const a = open();
  await a.opened;
  await sleep(500);
  const b = open();
  await b.opened;
  const first = await closed(a, 5_000);
  b.ws.send(new Uint8Array([9]));
  await until(() => b.got.length === 1, 5_000);
  const secondEcho = b.got[0] ? Array.from(b.got[0]) : null;
  b.ws.close();
  console.log(JSON.stringify({ mode, first, secondEcho, second: await closed(b), ms: Date.now() - t0 }));
} else if (mode === "frame") {
  const v = open();
  await v.opened;
  v.ws.send(new Uint8Array([1, 2, 3]));
  console.log(JSON.stringify({ mode, close: await closed(v), ms: Date.now() - t0 }));
}
process.exit(0);
