// Selecting text in PPM's own web browser works like Chrome (ppm/146): a mouse drag, a double
// click (word), a triple click (line) and Shift+click all select, in a text field and on the page,
// and what is selected is what Copy returns.
//
// Chrome only extends a drag selection when the `mouseMoved` it is sent names the held button, and
// only extends with Shift when the mouse event carries the Shift modifier. A viewer's pointer
// messages say neither ("none" for every move, no modifiers), so the host must supply both.
//
// A scratch ppm-rs with a real Chrome, a page server, and a client that speaks /ws/web-browser
// the way the viewer does (use-web-browser-input.ts).
//
//   PPM_RS_BINARY=<ppm-server> PORT=<free odd port> node tests/e2e/web-browser-select-e2e.mjs <out dir>
//
// Run it in a unit of its own so Chrome goes with it (see web-browser-input-flood-e2e.mjs).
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
const home = join(out, "home"), rsHome = join(out, "rust");
for (const d of [home, rsHome]) mkdirSync(d, { recursive: true });
const env = { PATH: process.env.PATH, HOME: home, PPM_RS_HOME: rsHome, PPM_RS_PORT: String(port), TMPDIR: process.env.TMPDIR ?? "/tmp" };

const tok = spawnSync(binary, ["token"], { env: { ...env, PPM_RS_DEV_DOORS: "1" }, encoding: "utf8" });
assert.equal(tok.status, 0, tok.stderr);
const token = tok.stdout.trim().split("\n").at(-1).trim();
assert.match(token, /^[0-9a-f]{32,}$/);

const PARA = "The quick brown fox jumps over the lazy dog";
const FIELD = "Sdfasdf hello world";
const page = `<!doctype html><meta charset=utf-8><style>body{margin:0;font:28px/1.4 system-ui}
input{position:absolute;left:20px;top:20px;width:500px;font:28px system-ui}
p{position:absolute;left:20px;top:140px;margin:0;white-space:nowrap}</style>
<input id=i value="${FIELD}"><p id=p>${PARA}</p>
<script>
const r = (id) => { const b = document.getElementById(id).getBoundingClientRect(); return { l: b.left, t: b.top, w: b.width, h: b.height }; };
fetch('/rects', { method: 'POST', body: JSON.stringify({ i: r('i'), p: r('p') }) });
</script>`;
let rects = null;
const pages = createServer((req, res) => {
  if (req.url === "/rects") { let b = ""; req.on("data", (d) => (b += d)); req.on("end", () => { rects = JSON.parse(b); res.end("ok"); }); return; }
  res.setHeader("content-type", "text/html; charset=utf-8");
  res.end(page);
});
await new Promise((r) => pages.listen(0, "127.0.0.1", r));
const pagesBase = `http://127.0.0.1:${pages.address().port}`;

const server = spawn(binary, [], { env, stdio: ["ignore", "ignore", "pipe"] });
let serverErr = "";
server.stderr.on("data", (d) => { serverErr = (serverErr + d).slice(-4000); });
const base = `http://127.0.0.1:${port}`;
const H = { Authorization: `Bearer ${token}`, "Content-Type": "application/json" };
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const W = 1280, HH = 800;
const results = [];
let failed = null;
try {
  for (let i = 0; ; i++) {
    try { if ((await fetch(base + "/api/web-browser/capabilities", { headers: H })).ok) break; } catch {}
    assert.ok(i < 100 && server.exitCode === null, "the server did not start: " + serverErr);
    await sleep(200);
  }
  const put = await fetch(base + "/api/web-browser/settings", { method: "PUT", headers: H, body: JSON.stringify({ enabled: true, allowLocalhost: true }) });
  assert.equal(put.status, 200, await put.text());
  const startRes = await fetch(base + "/api/web-browser/start", { method: "POST", headers: H, body: "{}" });
  const startText = await startRes.text();
  const start = (() => { try { return JSON.parse(startText); } catch { assert.fail("start answered " + startRes.status + ": " + startText.slice(0, 200)); } })();
  assert.equal(start.data?.state, "running", JSON.stringify(start));

  const sessRes = await fetch(base + "/api/web-browser/session", { method: "POST", headers: H, body: "{}" });
  const sessText = await sessRes.text();
  const sess = (() => { try { return JSON.parse(sessText); } catch { assert.fail("session answered " + sessRes.status + ": " + sessText.slice(0, 200)); } })();
  const ws = new WebSocket(`ws://127.0.0.1:${port}/ws/web-browser?token=${token}`);
  ws.binaryType = "arraybuffer";
  let copied = null;
  ws.addEventListener("message", (ev) => {
    if (typeof ev.data === "string") {
      const m = JSON.parse(ev.data);
      if (m.type === "clipboard.copy") copied = m.text;
      return;
    }
    const b = new Uint8Array(ev.data);
    if (b[0] === 1) ws.send(JSON.stringify({ type: "frame.ack", seq: new DataView(ev.data).getUint32(1, true) }));
  });
  await new Promise((r, j) => { ws.addEventListener("open", r); ws.addEventListener("error", j); });
  const send = (o) => ws.send(JSON.stringify(o));
  send({ type: "auth", nonce: sess.data.nonce });
  await sleep(500);
  send({ type: "viewport", cssWidth: W, cssHeight: HH, dpr: 1, mobile: false });
  send({ type: "visibility", visible: true });
  send({ type: "takeover" });
  send({ type: "navigate", url: pagesBase + "/" });
  for (let i = 0; !rects && i < 100; i++) await sleep(100);
  assert.ok(rects, "the page did not load");
  await sleep(300);

  // What the viewer sends (use-web-browser-input.ts): moves as button "none", presses with e.detail.
  const at = (x, y) => ({ xFrac: x / W, yFrac: y / HH });
  const move = (x, y) => send({ type: "pointer", ...at(x, y), button: "none", down: null });
  const down = (x, y, n = 1) => send({ type: "pointer", ...at(x, y), button: "left", down: true, clickCount: n });
  const up = (x, y, n = 1) => send({ type: "pointer", ...at(x, y), button: "left", down: false, clickCount: n });
  const shift = (d) => send({ type: "key", down: d, key: "Shift", code: "ShiftLeft", location: 1, modifiers: { shift: d }, repeat: false });
  const click = async (x, y, n = 1) => { move(x, y); down(x, y, n); up(x, y, n); await sleep(40); };
  const drag = async (x0, x1, y) => {
    move(x0, y); await sleep(30);
    down(x0, y);
    for (let x = x0; x <= x1; x += 12) { move(x, y); await sleep(16); }
    move(x1, y); up(x1, y); await sleep(60);
  };
  const selection = async () => {
    copied = null;
    send({ type: "clipboard.copyRequest" });
    for (let i = 0; copied === null && i < 50; i++) await sleep(50);
    assert.notEqual(copied, null, "no clipboard.copy answer");
    return copied.trim();
  };
  const clear = async () => { await click(900, 500); await sleep(60); };
  const mid = (r) => r.t + r.h / 2;
  const check = async (name, run, ok) => {
    await clear();
    await run();
    const got = await selection();
    const pass = ok(got);
    results.push({ name, pass, got });
    console.log(JSON.stringify({ name, pass, got }));
  };

  await check("drag in the text field", () => drag(rects.i.l + 4, rects.i.l + 200, mid(rects.i)), (s) => s.length >= 5 && FIELD.startsWith(s.slice(0, 5)));
  await check("drag on the page", () => drag(rects.p.l + 2, rects.p.l + 260, mid(rects.p)), (s) => s.length >= 8 && PARA.includes(s));
  await check("double-click a word in the field", () => click(rects.i.l + 80, mid(rects.i)).then(() => click(rects.i.l + 80, mid(rects.i), 2)), (s) => s === "Sdfasdf");
  await check("double-click a word on the page", () => click(rects.p.l + 90, mid(rects.p)).then(() => click(rects.p.l + 90, mid(rects.p), 2)), (s) => s === "quick");
  await check("triple-click a line on the page", async () => { const x = rects.p.l + 90, y = mid(rects.p); await click(x, y); await click(x, y, 2); await click(x, y, 3); }, (s) => s === PARA);
  await check("shift+click extends on the page", async () => {
    await click(rects.p.l + 2, mid(rects.p));
    shift(true); await sleep(30);
    await click(rects.p.l + 260, mid(rects.p));
    shift(false); await sleep(30);
  }, (s) => s.length >= 8 && PARA.includes(s));
  await check("shift+click extends in the field", async () => {
    await click(rects.i.l + 4, mid(rects.i));
    shift(true); await sleep(30);
    await click(rects.i.l + 200, mid(rects.i));
    shift(false); await sleep(30);
  }, (s) => s.length >= 5 && FIELD.includes(s));
  await fetch(base + "/api/web-browser/stop", { method: "POST", headers: H, body: "{}" });
  const bad = results.filter((r) => !r.pass);
  assert.equal(bad.length, 0, "failed: " + bad.map((r) => r.name).join("; "));
  console.log("PASS web-browser-select");
} catch (e) {
  failed = e;
} finally {
  server.kill("SIGTERM");
  pages.close();
}
if (failed) { console.error(failed.stack ?? failed); process.exit(1); }
process.exit(0);
