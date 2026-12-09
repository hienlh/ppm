// The web browser's stream must keep its pace while the viewer floods it with input (ppm/90).
// A trackpad or a 120 Hz screen sends wheels and mouse moves faster than Chrome takes them (it
// answers each after about one vsync). When the socket's reader awaited every message, the
// viewer's frame.acks queued behind them: a 120 Hz scroll fell to 2 fps with seconds of lag, and
// the pacer, starved of acks, shrank the picture to 960x600.
//
// A scratch ppm-rs with a real Chrome, a little page server, and a client that speaks
// /ws/web-browser and acks each picture at once. Each case must keep >= 28 fps and every picture at
// the viewport's full size (1280x800).
//
//   PPM_RS_BINARY=<ppm-server> PORT=<free odd port> node tests/e2e/web-browser-input-flood-e2e.mjs <out dir>
//
// Run it in a unit of its own so Chrome goes with it:
//   systemd-run --user --slice=app.slice --unit=<name> -p MemoryMax=4G --collect --wait -E PATH=$PATH -E PPM_RS_BINARY=… -E PORT=… node …
// Needs Node 22+ (global WebSocket) and Chrome or Chromium on PATH.
import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { mkdirSync } from "node:fs";
import { createServer } from "node:http";
import { join, resolve } from "node:path";

const out = resolve(process.argv[2] ?? assert.fail("out dir"));
const need = (k) => process.env[k] || assert.fail(k + " is not set");
const port = Number(need("PORT"));
assert.ok(port % 2 === 1 && ![3210, 8080, 8081, 8291, 3291].includes(port), "an odd scratch port");
const binary = need("PPM_RS_BINARY");
const MIN_FPS = Number(process.env.MIN_FPS ?? 28);
const home = join(out, "home"), rsHome = join(out, "rust");
for (const d of [home, rsHome]) mkdirSync(d, { recursive: true });
const env = { PATH: process.env.PATH, HOME: home, PPM_RS_HOME: rsHome, PPM_RS_PORT: String(port), TMPDIR: process.env.TMPDIR ?? "/tmp" };

const tok = spawnSync(binary, ["token"], { env: { ...env, PPM_RS_DEV_DOORS: "1" }, encoding: "utf8" });
assert.equal(tok.status, 0, tok.stderr);
const token = tok.stdout.trim().split("\n").at(-1).trim();
assert.match(token, /^[0-9a-f]{32,}$/);

// Pages: a long text page to scroll, and a canvas redrawn every frame to move the mouse over.
const scrollPage = `<!doctype html><meta charset=utf-8><style>body{font:16px/1.5 system-ui;margin:0 auto;max-width:900px;padding:20px}.b{height:180px;margin:12px 0}</style><body><script>
for(let i=0;i<300;i++){const h=document.createElement('h3');h.textContent='Section '+i;const p=document.createElement('p');p.textContent='Lorem ipsum dolor sit amet, Thăng thử trình duyệt PPM '+i+'. Sed do eiusmod tempor incididunt ut labore et dolore magna aliqua.';const b=document.createElement('div');b.className='b';b.style.background='linear-gradient('+(i*13)+'deg,hsl('+(i*37%360)+',70%,55%),hsl('+((i*37+120)%360)+',70%,40%))';document.body.append(h,p,b)}</script>`;
const animPage = `<!doctype html><meta charset=utf-8><style>body{margin:0;background:#111}canvas{display:block}</style><canvas id=c></canvas><script>
const c=document.getElementById('c'),x=c.getContext('2d');c.width=innerWidth;c.height=innerHeight;let n=0;
function f(t){n++;x.fillStyle='#111';x.fillRect(0,0,c.width,c.height);for(let i=0;i<40;i++){x.fillStyle='hsl('+((i*9+t/10)%360)+',70%,55%)';x.beginPath();x.arc(c.width/2+Math.cos(t/700+i)*c.width*0.35,c.height/2+Math.sin(t/900+i*1.3)*c.height*0.35,30,0,7);x.fill()}x.fillStyle='#fff';x.font='28px system-ui';x.fillText('frame '+n,20,50);requestAnimationFrame(f)}requestAnimationFrame(f);</script>`;
const pages = createServer((req, res) => {
  res.setHeader("content-type", "text/html; charset=utf-8");
  res.end(req.url === "/anim" ? animPage : scrollPage);
});
await new Promise((r) => pages.listen(0, "127.0.0.1", r));
const pagesBase = `http://127.0.0.1:${pages.address().port}`;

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

  const results = [];
  for (const [name, path, kind, everyMs] of [
    ["scroll, wheel 60 Hz", "/scroll", "wheel", 16],
    ["scroll, wheel 120 Hz", "/scroll", "wheel", 8],
    ["mouse 120 Hz over an animation", "/anim", "move", 8],
    ["scroll and mouse at once, 120 Hz each", "/scroll", "both", 8],
  ]) {
    const r = await runCase(pagesBase + path, kind, everyMs);
    results.push({ name, ...r });
    console.log(JSON.stringify({ name, ...r }));
  }
  for (const r of results) {
    assert.ok(r.fps >= MIN_FPS, `${r.name}: ${r.fps} fps, below ${MIN_FPS}`);
    assert.deepEqual(r.sizes, ["1280x800"], `${r.name}: pictures not all at full size: ${r.sizes}`);
  }
  await fetch(base + "/api/web-browser/stop", { method: "POST", headers: H, body: "{}" });
  console.log("PASS web-browser-input-flood");
} catch (e) {
  failed = e;
} finally {
  server.kill("SIGTERM");
  pages.close();
}
if (failed) { console.error(failed); process.exit(1); }
process.exit(0);

async function runCase(url, kind, everyMs) {
  const sess = await (await fetch(base + "/api/web-browser/session", { method: "POST", headers: H, body: "{}" })).json();
  const ws = new WebSocket(`ws://127.0.0.1:${port}/ws/web-browser?token=${token}`);
  ws.binaryType = "arraybuffer";
  const frames = [];
  ws.addEventListener("message", (ev) => {
    if (typeof ev.data === "string") return;
    const b = new Uint8Array(ev.data);
    if (b[0] !== 1) return;
    const seq = new DataView(ev.data).getUint32(1, true);
    frames.push({ t: performance.now(), size: jpegSize(b.subarray(12)) });
    ws.send(JSON.stringify({ type: "frame.ack", seq }));
  });
  await new Promise((r, j) => { ws.addEventListener("open", r); ws.addEventListener("error", j); });
  const send = (o) => ws.send(JSON.stringify(o));
  send({ type: "auth", nonce: sess.data.nonce });
  await sleep(500);
  send({ type: "viewport", cssWidth: 1280, cssHeight: 800, dpr: 1, mobile: false });
  send({ type: "visibility", visible: true });
  send({ type: "takeover" });
  send({ type: "navigate", url });
  await sleep(3000);
  const from = frames.length, t0 = performance.now(), end = t0 + 8000;
  for (let i = 0; performance.now() < end; i++) {
    if (kind !== "move") send({ type: "wheel", xFrac: 0.5, yFrac: 0.5, dx: 0, dy: (Math.floor(i / 60) % 2 ? -1 : 1) * 40 });
    if (kind !== "wheel") send({ type: "pointer", xFrac: 0.3 + 0.4 * Math.abs(Math.sin(i / 50)), yFrac: 0.5, button: "none", down: null });
    await sleep(everyMs);
  }
  const secs = (performance.now() - t0) / 1000;
  const run = frames.slice(from);
  const gaps = run.slice(1).map((f, i) => f.t - run[i].t).sort((a, b) => a - b);
  ws.close();
  await sleep(300);
  return {
    fps: +(run.length / secs).toFixed(1),
    gapP95Ms: Math.round(gaps[Math.floor(gaps.length * 0.95)] ?? 0),
    gapMaxMs: Math.round(gaps.at(-1) ?? 0),
    sizes: [...new Set(run.map((f) => f.size))],
  };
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
