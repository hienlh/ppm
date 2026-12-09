// The web browser's picture as H.264 video (ppm/90 D), end to end on a real Chrome and ffmpeg.
//
// A scratch ppm-rs, a little page server, and a client that speaks /ws/web-browser, asks for video
// and acks each access unit at once (what the browser's VideoRenderer does once a picture is drawn).
//   1. Video starts: video.state on, a video.config with an avc1 codec, a key unit first.
//   2. Scrolling at 60 Hz on a 2x viewer keeps >= 28 units/s at 2560x1600, and costs fewer bits than
//      the same scroll as JPEG (measured in the same run).
//   4. (with PPM_PLAYWRIGHT_MODULE) A real Chrome decodes those units through the app's own
//      VideoRenderer: every unit drawn and acked, at 2560x1600.
//   3. A page at rest is sharp: the last decoded picture, once scrolling stopped, matches the JPEG
//      picture of the same spot (PSNR >= MIN_PSNR dB). A pipeline that held a picture back would
//      show an earlier scroll position here and fail.
//   5. A slow link (SLOW_MBIT down, SLOW_RTT_MS round trip, through a throttling proxy): scrolling
//      as video keeps pictures coming (>= SLOW_MIN_FPS) with at most 3 encoder restarts and no
//      gap over 2 s, or video gives up for "too slow"; the same scroll as JPEG is measured beside it.
//
//   PPM_RS_BINARY=<ppm-server> PORT=<free odd port> node tests/e2e/web-browser-video-e2e.mjs <out dir>
//
// Run it in a unit of its own so Chrome and ffmpeg go with it:
//   systemd-run --user --slice=app.slice --unit=<name> -p MemoryMax=4G --collect --wait -E PATH=$PATH -E PPM_RS_BINARY=… -E PORT=… node …
// Needs Node 22+ (global WebSocket), Chrome or Chromium and ffmpeg with an H.264 encoder on PATH.
import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { createServer as createTcpServer, connect as tcpConnect } from "node:net";
import { join, resolve } from "node:path";

const out = resolve(process.argv[2] ?? assert.fail("out dir"));
const need = (k) => process.env[k] || assert.fail(k + " is not set");
const port = Number(need("PORT"));
assert.ok(port % 2 === 1 && ![3210, 8080, 8081, 8291, 3291].includes(port), "an odd scratch port");
const binary = need("PPM_RS_BINARY");
const MIN_FPS = Number(process.env.MIN_FPS ?? 28);
const MIN_PSNR = Number(process.env.MIN_PSNR ?? 30);
const SLOW_MBIT = Number(process.env.SLOW_MBIT ?? 5);
const SLOW_RTT_MS = Number(process.env.SLOW_RTT_MS ?? 80);
const SLOW_MIN_FPS = Number(process.env.SLOW_MIN_FPS ?? 5);
const home = join(out, "home"), rsHome = join(out, "rust");
for (const d of [home, rsHome]) mkdirSync(d, { recursive: true });
const env = { PATH: process.env.PATH, HOME: home, PPM_RS_HOME: rsHome, PPM_RS_PORT: String(port), TMPDIR: process.env.TMPDIR ?? "/tmp" };

const tok = spawnSync(binary, ["token"], { env: { ...env, PPM_RS_DEV_DOORS: "1" }, encoding: "utf8" });
assert.equal(tok.status, 0, tok.stderr);
const token = tok.stdout.trim().split("\n").at(-1).trim();

const scrollPage = `<!doctype html><meta charset=utf-8><style>body{font:16px/1.5 system-ui;margin:0 auto;max-width:900px;padding:20px}.b{height:180px;margin:12px 0}</style><body><script>
for(let i=0;i<300;i++){const h=document.createElement('h3');h.textContent='Section '+i;const p=document.createElement('p');p.textContent='Lorem ipsum dolor sit amet, Thăng thử trình duyệt PPM '+i+'. Sed do eiusmod tempor incididunt ut labore et dolore magna aliqua.';const b=document.createElement('div');b.className='b';b.style.background='linear-gradient('+(i*13)+'deg,hsl('+(i*37%360)+',70%,55%),hsl('+((i*37+120)%360)+',70%,40%))';document.body.append(h,p,b)}</script>`;
let rendererJs = "", decodeUnits = [], decodeCodec = "";
const pages = createServer((req, res) => {
  if (req.url === "/renderer.js") { res.setHeader("content-type", "text/javascript"); return res.end(rendererJs); }
  if (req.url === "/units") {
    res.setHeader("content-type", "application/json");
    return res.end(JSON.stringify({ codec: decodeCodec, units: decodeUnits.map((u) => ({ key: u.kind === 3, b64: u.payload.toString("base64") })) }));
  }
  if (req.url === "/decode") { res.setHeader("content-type", "text/html"); return res.end("<!doctype html><canvas id=c></canvas>"); }
  res.setHeader("content-type", "text/html; charset=utf-8");
  res.end(scrollPage);
});
await new Promise((r) => pages.listen(0, "127.0.0.1", r));
const pageUrl = `http://127.0.0.1:${pages.address().port}/scroll`;

const server = spawn(binary, [], { env, stdio: ["ignore", "ignore", "pipe"] });
let serverErr = "";
server.stderr.on("data", (d) => { serverErr = (serverErr + d).slice(-4000); });
const base = `http://127.0.0.1:${port}`;
const H = { Authorization: `Bearer ${token}`, "Content-Type": "application/json" };
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
let failed = null;
try {
  for (let i = 0; ; i++) {
    try { if ((await fetch(base + "/api/web-browser/capabilities", { headers: H })).ok) break; } catch {}
    assert.ok(i < 100 && server.exitCode === null, "the server did not start: " + serverErr);
    await sleep(200);
  }
  const put = await fetch(base + "/api/web-browser/settings", { method: "PUT", headers: H, body: JSON.stringify({ enabled: true, allowLocalhost: true }) });
  assert.equal(put.status, 200, await put.text());
  const start = await (await fetch(base + "/api/web-browser/start", { method: "POST", headers: H, body: "{}" })).json();
  assert.equal(start.data?.state, "running", JSON.stringify(start));

  const v = await viewer(true);
  // 1. Video starts.
  const state = await v.waitText((m) => m.type === "video.state", 10_000);
  assert.equal(state.on, true, "video.state: " + JSON.stringify(state));
  const config = await v.waitText((m) => m.type === "video.config", 10_000);
  assert.match(config.codec, /^avc1\.[0-9a-f]{6}$/);
  assert.deepEqual([config.width, config.height], [2560, 1600]);
  await v.waitUnits(1, 10_000);
  assert.equal(v.units[0].kind, 3, "the first unit is a key unit");
  console.log(JSON.stringify({ case: "video starts", encoder: state.encoder, codec: config.codec }));

  // 2. Scrolling.
  const scroll = await v.scroll(8000);
  console.log(JSON.stringify({ case: "scroll 60 Hz as video, dpr 2", ...scroll }));
  assert.ok(scroll.fps >= MIN_FPS, `video scroll: ${scroll.fps} units/s, below ${MIN_FPS}`);

  decodeCodec = config.codec;
  decodeUnits = v.units.slice();
  await decodeInChrome();

  // 3. At rest: the last decoded picture against the JPEG of the same spot.
  await sleep(1500);
  const h264 = join(out, "stream.h264");
  writeFileSync(h264, Buffer.concat(v.units.map((u) => u.payload)));
  const last = join(out, "video-last.png");
  const dec = spawnSync("ffmpeg", ["-hide_banner", "-loglevel", "error", "-y", "-f", "h264", "-i", h264, "-update", "1", last], { encoding: "utf8" });
  assert.equal(dec.status, 0, dec.stderr);
  v.close();
  await sleep(500);

  const j = await viewer(false);
  await j.waitPictures(1, 10_000);
  await sleep(1500);
  const jpegScroll = await j.scroll(8000);
  console.log(JSON.stringify({ case: "scroll 60 Hz as JPEG, dpr 2", ...jpegScroll }));
  assert.ok(scroll.mbitPerSec < jpegScroll.mbitPerSec, `video ${scroll.mbitPerSec} Mbit/s is not below JPEG ${jpegScroll.mbitPerSec}`);
  j.close();
  await sleep(500);

  // Same spot: a fresh video viewer and a fresh JPEG viewer on the page as it rests now.
  const v2 = await viewer(true);
  await v2.waitUnits(1, 10_000);
  await sleep(1500);
  writeFileSync(h264, Buffer.concat(v2.units.map((u) => u.payload)));
  assert.equal(spawnSync("ffmpeg", ["-hide_banner", "-loglevel", "error", "-y", "-f", "h264", "-i", h264, "-update", "1", last]).status, 0);
  v2.close();
  await sleep(500);
  const j2 = await viewer(false);
  await j2.waitPictures(1, 10_000);
  await sleep(1500);
  const ref = join(out, "jpeg-last.jpg");
  writeFileSync(ref, j2.pictures.at(-1).payload);
  j2.close();
  const psnr = psnrDb(last, ref);
  console.log(JSON.stringify({ case: "still page, video vs JPEG", psnrDb: psnr, jpegSize: j2.pictures.at(-1).size }));
  assert.ok(psnr >= MIN_PSNR, `still picture PSNR ${psnr} dB, below ${MIN_PSNR}`);

  // 5. A slow link.
  const proxy = await slowLink(SLOW_MBIT, SLOW_RTT_MS);
  const link = SLOW_MBIT + " Mbit/s, " + SLOW_RTT_MS + " ms";
  const sv = await viewer(true, proxy.port);
  await sv.waitUnits(1, 15_000);
  await sleep(1500);
  const configs0 = sv.count((m) => m.type === "video.config");
  const slow = await sv.scroll(10_000);
  await sleep(3000);
  const restarts = sv.count((m) => m.type === "video.config") - configs0;
  const off = sv.texts.find((m) => m.type === "video.state" && !m.on);
  console.log(JSON.stringify({ case: "scroll as video, " + link, ...slow, restarts, off: off?.reason ?? null }));
  sv.close();
  await sleep(500);
  const sj = await viewer(false, proxy.port);
  await sj.waitPictures(1, 15_000);
  await sleep(1500);
  const slowJpeg = await sj.scroll(10_000);
  console.log(JSON.stringify({ case: "scroll as JPEG, " + link, ...slowJpeg }));
  sj.close();
  proxy.close();
  if (off) {
    assert.match(off.reason, /too slow/, "video stopped for another reason");
  } else {
    assert.ok(restarts <= 3, restarts + " encoder restarts on a slow link");
    assert.ok(slow.fps >= SLOW_MIN_FPS, "slow-link video: " + slow.fps + " units/s, below " + SLOW_MIN_FPS);
    assert.ok(slow.maxGapMs <= 2000, "slow-link video: a " + slow.maxGapMs + " ms gap");
  }

  await fetch(base + "/api/web-browser/stop", { method: "POST", headers: H, body: "{}" });
  console.log("PASS web-browser-video");
} catch (e) {
  failed = e;
} finally {
  server.kill("SIGTERM");
  pages.close();
}
if (failed) { console.error(failed); process.exit(1); }
process.exit(0);

async function decodeInChrome() {
  const mod = process.env.PPM_PLAYWRIGHT_MODULE;
  if (!mod) { console.log(JSON.stringify({ case: "Chrome decodes the units", skipped: "PPM_PLAYWRIGHT_MODULE not set" })); return; }
  const built = spawnSync("bun", ["build", new URL("../../src/web/lib/web-browser/video-renderer.ts", import.meta.url).pathname, "--format", "esm", "--target", "browser"], { encoding: "utf8", maxBuffer: 1 << 24 });
  assert.equal(built.status, 0, built.stderr);
  rendererJs = built.stdout;
  const { chromium } = await import(mod);
  const browser = await chromium.launch({ executablePath: process.env.PPM_PLAYWRIGHT_EXECUTABLE ?? "/usr/bin/google-chrome-stable", headless: true });
  try {
    const page = await browser.newPage();
    await page.goto("http://127.0.0.1:" + pages.address().port + "/decode");
    const r = await page.evaluate(async () => {
      const { VideoRenderer, videoDecodingAvailable } = await import("/renderer.js");
      const { codec, units } = await (await fetch("/units")).json();
      const acks = [], events = [];
      const canvas = document.getElementById("c");
      const r = new VideoRenderer({ ack: (s) => acks.push(s), wantKey: () => events.push("wantKey"), unsupported: (w) => events.push("unsupported " + w) });
      r.attach(canvas);
      r.configure(codec);
      units.forEach((u, i) => r.push({ kind: u.key ? 3 : 4, seq: i + 1, cssWidth: 1280, cssHeight: 800, isKey: u.key,
        payload: Uint8Array.from(atob(u.b64), (c) => c.charCodeAt(0)) }));
      const end = performance.now() + 15000;
      while (acks.length < units.length && performance.now() < end) await new Promise((res) => setTimeout(res, 50));
      return { available: videoDecodingAvailable(), units: units.length, acks: acks.length, inOrder: acks.every((a, i) => a === i + 1), drawn: r.drawn, size: canvas.width + "x" + canvas.height, events };
    });
    console.log(JSON.stringify({ case: "Chrome decodes the units", ...r }));
    assert.ok(r.available, "no WebCodecs on 127.0.0.1");
    assert.deepEqual(r.events, []);
    assert.equal(r.acks, r.units, "every unit acked");
    assert.ok(r.inOrder, "acked in order");
    assert.equal(r.drawn, r.units, "every unit drawn");
    assert.equal(r.size, "2560x1600");
  } finally {
    await browser.close();
  }
}

function psnrDb(a, b) {
  const r = spawnSync("ffmpeg", ["-hide_banner", "-i", a, "-i", b, "-lavfi", "[0:v]format=yuv420p[x];[1:v]format=yuv420p,scale=2560:1600[y];[x][y]psnr", "-f", "null", "-"], { encoding: "utf8" });
  const m = /average:([\d.]+|inf)/.exec(r.stderr);
  assert.ok(m, "no PSNR: " + r.stderr.slice(-500));
  return m[1] === "inf" ? 99 : Number(m[1]);
}

async function viewer(video, viaPort = port) {
  const sess = await (await fetch(base + "/api/web-browser/session", { method: "POST", headers: H, body: "{}" })).json();
  const ws = new WebSocket(`ws://127.0.0.1:${viaPort}/ws/web-browser?token=${token}`);
  ws.binaryType = "arraybuffer";
  const texts = [], units = [], pictures = [];
  ws.addEventListener("message", (ev) => {
    if (typeof ev.data === "string") { texts.push(JSON.parse(ev.data)); return; }
    const b = new Uint8Array(ev.data);
    const kind = b[0];
    if (kind === 2) return;
    const seq = new DataView(ev.data).getUint32(1, true);
    const item = { t: performance.now(), kind, bytes: b.byteLength, payload: Buffer.from(b.subarray(12)) };
    if (kind === 1) pictures.push({ ...item, size: jpegSize(b.subarray(12)) });
    else units.push(item);
    ws.send(JSON.stringify({ type: "frame.ack", seq }));
  });
  await new Promise((r, j) => { ws.addEventListener("open", r); ws.addEventListener("error", j); });
  const send = (o) => ws.send(JSON.stringify(o));
  send({ type: "auth", nonce: sess.data.nonce });
  await sleep(500);
  send({ type: "viewport", cssWidth: 1280, cssHeight: 800, dpr: 2, mobile: false });
  send({ type: "visibility", visible: true });
  send({ type: "takeover" });
  if (video) send({ type: "video", h264: true });
  if (!viewer.navigated) { send({ type: "navigate", url: pageUrl }); viewer.navigated = true; await sleep(2500); }
  const waitFor = async (pred, ms, what) => {
    const end = performance.now() + ms;
    while (!pred()) { assert.ok(performance.now() < end, "timed out waiting for " + what); await sleep(50); }
  };
  return {
    units, pictures, texts,
    count: (pred) => texts.filter(pred).length,
    waitText: async (pred, ms) => { await waitFor(() => texts.some(pred), ms, "a message"); return texts.find(pred); },
    waitUnits: (n, ms) => waitFor(() => units.length >= n, ms, n + " units"),
    waitPictures: (n, ms) => waitFor(() => pictures.length >= n, ms, n + " pictures"),
    async scroll(ms) {
      const list = video ? units : pictures;
      const from = list.length, t0 = performance.now(), cpu0 = treeCpuSeconds(server.pid);
      for (let i = 0; performance.now() < t0 + ms; i++) {
        send({ type: "wheel", xFrac: 0.5, yFrac: 0.5, dx: 0, dy: (Math.floor(i / 60) % 2 ? -1 : 1) * 40 });
        await sleep(16);
      }
      const secs = (performance.now() - t0) / 1000;
      const cpuPct = Math.round(((treeCpuSeconds(server.pid) - cpu0) / secs) * 100);
      const run = list.slice(from);
      const bytes = run.reduce((n, f) => n + f.bytes, 0);
      let maxGapMs = 0;
      for (let i = 1; i < run.length; i++) maxGapMs = Math.max(maxGapMs, run[i].t - run[i - 1].t);
      return {
        maxGapMs: Math.round(maxGapMs),
        fps: +(run.length / secs).toFixed(1),
        mbitPerSec: +((bytes * 8) / secs / 1e6).toFixed(1),
        kbPerFrame: +(bytes / Math.max(1, run.length) / 1024).toFixed(1),
        cpuPct,
        ...(video ? {} : { sizes: [...new Set(run.map((f) => f.size))] }),
      };
    },
    close: () => ws.close(),
  };
}

/**
 * A TCP proxy to the server that carries server-to-viewer bytes at `mbit` Mbit/s and delays each
 * direction by half of `rttMs`. It stops reading from the server while it holds more than 64 KB,
 * so the server's socket fills as it would on a real slow link.
 */
function slowLink(mbit, rttMs) {
  const bytesPerMs = (mbit * 1e6) / 8 / 1000;
  const half = rttMs / 2;
  const srv = createTcpServer((client) => {
    const up = tcpConnect(port, "127.0.0.1");
    client.on("data", (d) => setTimeout(() => up.write(d), half));
    let held = 0, busyUntil = 0;
    up.on("data", (d) => {
      held += d.length;
      if (held > 65536) up.pause();
      const now = performance.now();
      busyUntil = Math.max(busyUntil, now) + d.length / bytesPerMs;
      setTimeout(() => {
        held -= d.length;
        if (held <= 65536) up.resume();
        if (!client.destroyed) client.write(d);
      }, busyUntil - now + half);
    });
    const end = () => { client.destroy(); up.destroy(); };
    client.on("close", end); up.on("close", end);
    client.on("error", end); up.on("error", end);
  });
  return new Promise((r) => srv.listen(0, "127.0.0.1", () => r({ port: srv.address().port, close: () => srv.close() })));
}

/** CPU seconds used so far by `root` and everything under it (server, Chrome, ffmpeg). Linux only. */
function treeCpuSeconds(root) {
  const stats = [];
  for (const d of readdirSync("/proc")) {
    if (!/^\d+$/.test(d)) continue;
    try {
      const s = readFileSync("/proc/" + d + "/stat", "utf8");
      const f = s.slice(s.lastIndexOf(")") + 2).split(" ");
      stats.push({ pid: Number(d), ppid: Number(f[1]), ticks: Number(f[11]) + Number(f[12]) });
    } catch { /* gone */ }
  }
  const inTree = new Set([root]);
  for (let grew = true; grew; ) {
    grew = false;
    for (const p of stats) if (!inTree.has(p.pid) && inTree.has(p.ppid)) { inTree.add(p.pid); grew = true; }
  }
  return stats.filter((p) => inTree.has(p.pid)).reduce((n, p) => n + p.ticks, 0) / 100;
}

function jpegSize(j) {
  for (let i = 2; i < j.length - 9; ) {
    if (j[i] !== 0xff) { i++; continue; }
    const m = j[i + 1];
    if (m >= 0xc0 && m <= 0xc2) return `${(j[i + 7] << 8) | j[i + 8]}x${(j[i + 5] << 8) | j[i + 6]}`;
    i += 2 + ((j[i + 2] << 8) | j[i + 3]);
  }
  return "?";
}
