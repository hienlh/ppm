#!/usr/bin/env bun
// Paired contract test: `/ws/console-host-relay` against a stand-in Console Host relay pipe (ppm/89 G3; TS 62d8b6e2b
// `server/ws/console-host-relay.ts`, `length-prefixed-frames.ts`).
// Both servers are pointed at one stand-in relay pipe (a Unix socket) through PPM_CONSOLE_HOST_TEST_PIPES, which TS
// honours only in a test run from source (NODE_ENV=test) and ppm-rs only in a contract-tests build. Each scenario runs
// on TS, then on ppm-rs, against a fresh stand-in; what the viewer saw (frames, close code and reason) and what the
// service saw (records, the pipe's end) must match.
//   - the upgrade: no token, a wrong one, the right one; authentication off (403); no service on this host (404);
//   - bytes both ways, the protocol's relay vectors on the pipe, frames split across reads, frames sent before the
//     pipe opened, a frame at the 4 MiB limit;
//   - what ends a relay: no service, a text or empty message, a frame over the limit either way, an empty record, the
//     service closing, the viewer closing, a newer viewer, a service that stops reading;
//   - a service faster than the viewer.

import { Database } from "bun:sqlite";
import { spawn } from "node:child_process";
import { existsSync, mkdirSync, rmSync } from "node:fs";
import net from "node:net";

const TS_PORT = Number(process.env.PPM_TS_PORT || 8561);
const RS_PORT = Number(process.env.PPM_RS_PORT || 8563);
const PPM = { ts: process.env.PPM_HOME || "/scratch/reference", rs: process.env.PPM_RS_HOME || "/scratch/rust" };
const PREFIX = "/scratch/console-host";
const RELAY = PREFIX + "-relay";
const MAX = 4 * 1024 * 1024;
const port = (side) => (side === "ts" ? TS_PORT : RS_PORT);

let passed = 0;
let failed = 0;
function check(name, ok, detail = "") {
  if (ok) {
    passed++;
    console.log("PASS " + name);
  } else {
    failed++;
    console.error("FAIL " + name + (detail ? ": " + detail : ""));
  }
}
const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);
const sleep = (ms) => Bun.sleep(ms);
async function until(cond, ms = 5_000) {
  const t = Date.now();
  while (!cond()) {
    if (Date.now() - t > ms) return false;
    await sleep(5);
  }
  return true;
}

// ---- bytes

function record(payload) {
  const out = new Uint8Array(4 + payload.byteLength);
  new DataView(out.buffer).setUint32(0, payload.byteLength, false);
  out.set(payload, 4);
  return out;
}
function noise(n, seed) {
  const out = new Uint8Array(n);
  let x = (seed * 2654435761) >>> 0 || 1;
  for (let i = 0; i < n; i++) {
    x ^= x << 13; x >>>= 0;
    x ^= x >>> 17;
    x ^= x << 5; x >>>= 0;
    out[i] = x & 0xff;
  }
  return out;
}
const hex = (b) => Buffer.from(b).toString("hex");
const unhex = (s) => new Uint8Array(Buffer.from(s, "hex"));
/** A short, comparable account of a list of frames. */
const digest = (frames) => frames.map((f) => (f.byteLength <= 16 ? hex(f) : `${f.byteLength}:${Bun.hash(f).toString(16)}`));

const VECTORS = [
  {
    frame: "017b2274223a2268656c6c6f222c2276223a312c2270617468223a2272656c6179222c22636c69656e74457068223a224141227d",
    record: "00000034017b2274223a2268656c6c6f222c2276223a312c2270617468223a2272656c6179222c22636c69656e74457068223a224141227d",
  },
  { frame: "10", record: "0000000110" },
];

// ---- the stand-in service

/** Every connection the relay opened: its raw bytes, decoded frames, whether it ended. */
let conns = [];
let standIn = null;
function decodeAll(buf) {
  const frames = [];
  let off = 0;
  while (buf.length - off >= 4) {
    const len = buf.readUInt32BE(off);
    if (buf.length - off - 4 < len) break;
    frames.push(new Uint8Array(buf.subarray(off + 4, off + 4 + len)));
    off += 4 + len;
  }
  return frames;
}
function startStandIn() {
  rmSync(RELAY, { force: true });
  conns = [];
  standIn = net.createServer((c) => {
    const conn = { sock: c, chunks: [], ended: false };
    conn.raw = () => Buffer.concat(conn.chunks);
    conn.frames = () => decodeAll(conn.raw());
    conns.push(conn);
    c.on("data", (d) => conn.chunks.push(d));
    c.on("close", () => (conn.ended = true));
    c.on("error", () => {});
  });
  return new Promise((r) => standIn.listen(RELAY, r));
}
function stopStandIn() {
  return new Promise((r) => {
    if (!standIn) return r();
    for (const c of conns) c.sock.destroy();
    standIn.close(() => r());
  }).then(() => {
    standIn = null;
    rmSync(RELAY, { force: true });
  });
}

// ---- the two servers

function readToken(side) {
  const db = new Database(PPM[side] + (side === "ts" ? "/ppm.db" : "/ppm-rs.db"), { readonly: true });
  try {
    if (side === "rs") return db.query("SELECT token FROM auth LIMIT 1").get()?.token;
    const row = db.query("SELECT value FROM config WHERE key = 'auth'").get();
    return row ? JSON.parse(row.value).token : "";
  } finally {
    db.close();
  }
}
/** Switches PPM authentication off in a stopped server's database. */
function authOff(side) {
  const db = new Database(PPM[side] + (side === "ts" ? "/ppm.db" : "/ppm-rs.db"));
  try {
    if (side === "rs") {
      db.run("INSERT INTO settings(key,value) VALUES('auth','{\"enabled\":false}') ON CONFLICT(key) DO UPDATE SET value=excluded.value");
    } else {
      const row = db.query("SELECT value FROM config WHERE key = 'auth'").get();
      const auth = { ...JSON.parse(row.value), enabled: false };
      db.run("UPDATE config SET value = ? WHERE key = 'auth'", [JSON.stringify(auth)]);
    }
  } finally {
    db.close();
  }
}

async function waitHealth(p, label) {
  for (let i = 0; i < 150; i++) {
    try {
      if ((await fetch("http://127.0.0.1:" + p + "/api/health")).ok) return;
    } catch {}
    await sleep(100);
  }
  throw new Error(label + " failed to become healthy on port " + p);
}
function startServer(side, testPipes) {
  mkdirSync(PPM[side], { recursive: true });
  const cmd = side === "ts" ? ["/tools/bun", "src/server/index.ts", "__serve__", String(TS_PORT), "127.0.0.1"] : ["/tools/ppm-server"];
  const env = { ...process.env };
  delete env.PPM_CONSOLE_HOST_TEST_PIPES;
  if (testPipes) env.PPM_CONSOLE_HOST_TEST_PIPES = PREFIX;
  Object.assign(env, side === "ts" ? { PPM_HOME: PPM.ts, NODE_ENV: "test" } : { PPM_RS_HOME: PPM.rs, PPM_RS_PORT: String(RS_PORT) });
  const proc = spawn(cmd[0], cmd.slice(1), { cwd: "/oracle", env, stdio: ["ignore", "pipe", "pipe"] });
  let logs = "";
  proc.stdout.on("data", (d) => (logs += d.toString()));
  proc.stderr.on("data", (d) => (logs += d.toString()));
  return { proc, getLogs: () => logs };
}
async function stopServer(s) {
  if (!s) return;
  try {
    s.proc.kill("SIGTERM");
  } catch {}
  for (let i = 0; i < 60; i++) {
    if (s.proc.exitCode !== null || s.proc.signalCode !== null) return;
    await sleep(50);
  }
  try {
    s.proc.kill("SIGKILL");
  } catch {}
  await sleep(200);
}

/** The status line a real upgrade request gets. */
function handshake(side, query) {
  return new Promise((resolve) => {
    const c = net.connect(port(side), "127.0.0.1");
    let seen = "";
    c.on("connect", () =>
      c.write(
        `GET /ws/console-host-relay${query} HTTP/1.1\r\nHost: 127.0.0.1:${port(side)}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n` +
          "Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n",
      ),
    );
    c.on("data", (d) => {
      seen += d.toString("latin1");
      const nl = seen.indexOf("\r\n");
      if (nl >= 0) {
        c.destroy();
        resolve(seen.slice(0, nl));
      }
    });
    c.on("error", (e) => resolve("ERROR " + e.message));
    setTimeout(() => {
      c.destroy();
      resolve("TIMEOUT " + seen.slice(0, 40));
    }, 5_000);
  });
}

/** A viewer on the relay: the frames it got and how its socket closed. */
function viewer(side) {
  const ws = new WebSocket(`ws://127.0.0.1:${port(side)}/ws/console-host-relay?token=${encodeURIComponent(readToken(side))}`);
  ws.binaryType = "arraybuffer";
  const v = { ws, got: [], close: null };
  ws.onmessage = (e) => v.got.push(typeof e.data === "string" ? new TextEncoder().encode("TEXT:" + e.data) : new Uint8Array(e.data));
  v.closed = new Promise((r) => {
    ws.onclose = (e) => {
      v.close = { code: e.code, reason: e.reason };
      r(v.close);
    };
  });
  v.opened = new Promise((r) => {
    ws.onopen = () => r(true);
    ws.onerror = () => r(false);
  });
  return v;
}
const closedWithin = (v, ms = 8_000) => Promise.race([v.closed, sleep(ms).then(() => ({ code: "still open" }))]);

/** One scenario on each server in turn; `run` returns a plain account of what happened, compared TS == RS. */
async function both(label, run, expect) {
  const out = {};
  for (const side of ["ts", "rs"]) {
    await startStandIn();
    try {
      out[side] = await run(side);
    } catch (e) {
      out[side] = { thrown: String(e) };
    }
    await stopStandIn();
  }
  check(label + ": TS == RS", same(out.ts, out.rs), "ts=" + JSON.stringify(out.ts) + " rs=" + JSON.stringify(out.rs));
  if (expect) check(label + ": as expected", same(out.rs, expect), "rs=" + JSON.stringify(out.rs) + " want=" + JSON.stringify(expect));
  return out;
}

const running = {};
try {
  running.ts = startServer("ts", true);
  running.rs = startServer("rs", true);
  await Promise.all([waitHealth(TS_PORT, "TS"), waitHealth(RS_PORT, "RS")]);

  for (const [label, query] of [
    ["no token", ""],
    ["a wrong token", "?token=nope"],
    ["an empty token", "?token="],
  ]) {
    const ts = await handshake("ts", query);
    const rs = await handshake("rs", query);
    check("upgrade, " + label + ": TS == RS", ts === rs, `ts=${ts} rs=${rs}`);
    check("upgrade, " + label + ": refused", rs === "HTTP/1.1 401 Unauthorized", rs);
  }
  {
    const ts = await handshake("ts", "?token=" + encodeURIComponent(readToken("ts")));
    const rs = await handshake("rs", "?token=" + encodeURIComponent(readToken("rs")));
    check("upgrade, the right token: TS == RS", ts === rs, `ts=${ts} rs=${rs}`);
    check("upgrade, the right token: switches protocols", rs === "HTTP/1.1 101 Switching Protocols", rs);
  }

  await both("no service listening", async (side) => {
    await stopStandIn();
    const v = viewer(side);
    return { close: await closedWithin(v), got: v.got.length };
  }, { close: { code: 4404, reason: "the service is not listening" }, got: 0 });

  const out = [new Uint8Array([0, 1, 2, 255]), noise(70_000, 1), new Uint8Array([0x10]), noise(3 * 1024 * 1024, 2), noise(MAX, 3)];
  const back = [noise(10, 4), noise(200_000, 5), new Uint8Array([0x11]), noise(5, 6), noise(MAX, 7)];
  await both("bytes both ways, frames split across reads, one at the limit", async (side) => {
    const v = viewer(side);
    await v.opened;
    for (const f of out) v.ws.send(f);
    await until(() => conns.length === 1 && conns[0].frames().length === out.length, 15_000);
    const stream = Buffer.concat(back.map((f) => Buffer.from(record(f))));
    for (let off = 0; off < stream.length; off += 7_777) conns[0].sock.write(stream.subarray(off, off + 7_777));
    await until(() => v.got.length === back.length, 15_000);
    v.ws.close();
    await closedWithin(v);
    await until(() => conns[0].ended);
    return { toService: digest(conns[0].frames()), toViewer: digest(v.got), close: v.close?.code, pipeEnded: conns[0].ended };
  }, { toService: digest(out), toViewer: digest(back), close: 1000, pipeEnded: true });

  await both("records on the pipe are the protocol's vectors, and back", async (side) => {
    const v = viewer(side);
    await v.opened;
    await until(() => conns.length === 1);
    for (const r of VECTORS) v.ws.send(unhex(r.frame));
    const want = VECTORS.map((r) => r.record).join("");
    await until(() => hex(conns[0].raw()).length >= want.length);
    conns[0].sock.write(unhex(want));
    await until(() => v.got.length === VECTORS.length);
    const result = { pipe: hex(conns[0].raw()), toViewer: v.got.map(hex) };
    v.ws.close();
    return result;
  }, { pipe: VECTORS.map((r) => r.record).join(""), toViewer: VECTORS.map((r) => r.frame) });

  await both("frames sent before the pipe opened go first, in order", async (side) => {
    const v = viewer(side);
    await v.opened;
    v.ws.send(new Uint8Array([1]));
    v.ws.send(new Uint8Array([2]));
    await until(() => conns.length === 1 && conns[0].frames().length === 2);
    v.ws.send(new Uint8Array([3]));
    await until(() => conns[0].frames().length === 3);
    v.ws.close();
    return digest(conns[0].frames());
  }, ["01", "02", "03"]);

  for (const [label, send, want] of [
    ["a text message", (ws) => ws.send('{"t":"hello"}'), { code: 1003, reason: "text message from the viewer" }],
    ["an empty message", (ws) => ws.send(new Uint8Array(0)), { code: 1003, reason: "empty message from the viewer" }],
    ["a frame over the limit", (ws) => ws.send(new Uint8Array(MAX + 1)), { code: 1009, reason: "frame from the viewer is over the limit" }],
  ]) {
    await both(label + " from the viewer ends the relay and the pipe", async (side) => {
      const v = viewer(side);
      await v.opened;
      await until(() => conns.length === 1);
      send(v.ws);
      const close = await closedWithin(v);
      await until(() => conns[0].ended);
      return { close, toService: conns[0].raw().length, pipeEnded: conns[0].ended };
    }, { close: want, toService: 0, pipeEnded: true });
  }

  for (const [label, bytes, want] of [
    ["an empty record", new Uint8Array(4), { code: 1003, reason: "empty record from the service" }],
    ["a length prefix over the limit", (() => { const h = new Uint8Array(4); new DataView(h.buffer).setUint32(0, MAX + 1, false); return h; })(), { code: 1009, reason: "frame from the service is over the limit" }],
    ["a good frame, then a prefix over the limit, in one write", (() => { const h = new Uint8Array(4); new DataView(h.buffer).setUint32(0, MAX + 1, false); return Buffer.concat([record(new Uint8Array([7])), h]); })(), { code: 1009, reason: "frame from the service is over the limit" }],
  ]) {
    await both(label + " from the service ends the relay", async (side) => {
      const v = viewer(side);
      await v.opened;
      await until(() => conns.length === 1);
      conns[0].sock.write(bytes);
      return { close: await closedWithin(v), toViewer: v.got.length };
    }, { close: want, toViewer: 0 });
  }

  await both("the service closing the pipe closes the viewer", async (side) => {
    const v = viewer(side);
    await v.opened;
    await until(() => conns.length === 1);
    conns[0].sock.end();
    return await closedWithin(v);
  }, { code: 4410, reason: "the service closed the pipe" });

  await both("a newer viewer takes the relay over", async (side) => {
    const first = viewer(side);
    await first.opened;
    await until(() => conns.length === 1);
    const second = viewer(side);
    await second.opened;
    const firstClose = await closedWithin(first);
    await until(() => conns[0].ended && conns.length === 2);
    second.ws.send(new Uint8Array([9]));
    await until(() => conns[1].frames().length === 1);
    const result = { firstClose, firstPipeEnded: conns[0].ended, secondGotThrough: digest(conns[1].frames()), secondOpen: second.close === null };
    second.ws.close();
    return result;
  }, { firstClose: { code: 4000, reason: "another viewer opened the relay" }, firstPipeEnded: true, secondGotThrough: ["09"], secondOpen: true });

  await both("a service faster than the viewer reads is held back, nothing lost", async (side) => {
    const v = viewer(side);
    await v.opened;
    await until(() => conns.length === 1);
    const r = Buffer.from(record(noise(64 * 1024, 8)));
    for (let i = 0; i < 200; i++) conns[0].sock.write(r);
    await until(() => v.got.length === 200, 20_000);
    v.ws.close();
    return { frames: v.got.length, sizes: [...new Set(v.got.map((g) => g.byteLength))] };
  }, { frames: 200, sizes: [64 * 1024] });

  await both("a service that stops reading is given up on", async (side) => {
    // A listener that accepts and never reads: Bun's `pause()` on an accepted socket still reads.
    await stopStandIn();
    const deaf = spawn("/usr/bin/python3", ["-c", [
      "import socket, sys, time",
      "s = socket.socket(socket.AF_UNIX); s.bind(sys.argv[1]); s.listen(1)",
      "c, _ = s.accept(); print('accepted', flush=True); time.sleep(60)",
    ].join("\n"), RELAY], { stdio: ["ignore", "pipe", "ignore"] });
    let accepted = false;
    deaf.stdout.on("data", () => (accepted = true));
    try {
      await until(() => existsSync(RELAY));
      const v = viewer(side);
      await v.opened;
      await until(() => accepted);
      const f = noise(64 * 1024, 9);
      for (let i = 0; i < 300 && v.close === null; i++) {
        v.ws.send(f);
        if (i % 16 === 15) await sleep(10);
      }
      return await closedWithin(v, 15_000);
    } finally {
      deaf.kill("SIGKILL");
      rmSync(RELAY, { force: true });
    }
  }, { code: 1009, reason: "the service is not reading" });

  // Authentication off: refused, never open.
  await Promise.all([stopServer(running.ts), stopServer(running.rs)]);
  authOff("ts");
  authOff("rs");
  running.ts = startServer("ts", true);
  running.rs = startServer("rs", true);
  await Promise.all([waitHealth(TS_PORT, "TS"), waitHealth(RS_PORT, "RS")]);
  for (const [label, query] of [["no token", ""], ["the old token", "?token=" + encodeURIComponent(readToken("rs"))]]) {
    const ts = await handshake("ts", label === "no token" ? "" : "?token=" + encodeURIComponent(readToken("ts")));
    const rs = await handshake("rs", query);
    check("authentication off, " + label + ": TS == RS", ts === rs, `ts=${ts} rs=${rs}`);
    check("authentication off, " + label + ": refused", rs === "HTTP/1.1 403 Forbidden", rs);
  }

  // No service on this host (no test pipes, not Windows): not found, whatever the token.
  await Promise.all([stopServer(running.ts), stopServer(running.rs)]);
  running.ts = startServer("ts", false);
  running.rs = startServer("rs", false);
  await Promise.all([waitHealth(TS_PORT, "TS"), waitHealth(RS_PORT, "RS")]);
  {
    const ts = await handshake("ts", "");
    const rs = await handshake("rs", "");
    check("no service on this host: TS == RS", ts === rs, `ts=${ts} rs=${rs}`);
    check("no service on this host: not found", rs === "HTTP/1.1 404 Not Found", rs);
  }
} catch (err) {
  failed++;
  console.error("UNCAUGHT:", err);
  if (running.ts) console.error("TS LOGS:\n", running.ts.getLogs().slice(-3000));
  if (running.rs) console.error("RS LOGS:\n", running.rs.getLogs().slice(-3000));
} finally {
  await stopStandIn();
  await Promise.all([stopServer(running.ts), stopServer(running.rs)]);
}

console.log("SUMMARY passed=" + passed + " failed=" + failed);
process.exit(failed === 0 ? 0 : 1);
