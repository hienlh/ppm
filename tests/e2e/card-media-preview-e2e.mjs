// Scratch-server E2E for audio and video on a report card (Waiting on you), desktop 1440 and phone 390.
// A real server (a copy of the binary), a real Chrome, a scratch PPM_RS_HOME: nothing of the live instance is touched.
//   1. two .wav files and an .mp4 are seeded as card files on a waiting decision card (real media
//      made with ffmpeg); the card shows a player per clip, a video element, and keeps Download;
//   2. each clip's length is read (0:01, 0:02); the seek bar moves the position;
//   3. one clip plays at a time: starting the second pauses the first; starting the video pauses audio;
//   4. a clip that ends hands over to the next one on the card;
//   5. a ".wav" that is really HTML says "Cannot play"; Download still answers an attachment with the exact bytes;
//   6. control heights follow rule 3 (Download 28 / 26, player buttons 24 / 22), nothing scrolls sideways.
//
//   PORT=<odd port> PLAYWRIGHT_MODULE=<playwright-core>/index.mjs CHROME=<chrome.exe> CLAUDE_CLI=<claude> FFMPEG=<ffmpeg> \
//   PPM_RS_BINARY=<ppm.exe|ppm-server> PPM_RS_WEB=<dist/web> node tests/e2e/card-media-preview-e2e.mjs <fresh out dir>
//
// Needs Node 22.5+ (`node:sqlite`). Screenshots go to <out dir>.
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { chmodSync, copyFileSync, mkdirSync, readFileSync, symlinkSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { pathToFileURL } from "node:url";

const out = resolve(process.argv[2] ?? assert.fail("out dir"));
const need = (k) => process.env[k] || assert.fail(k + " is not set");
const port = Number(need("PORT"));
assert.ok(port % 2 === 1 && ![3210, 8080, 8081, 8291, 3291, 8451].includes(port), "an odd scratch port");
const modulePath = need("PLAYWRIGHT_MODULE");
const { chromium } = await import(modulePath.startsWith("file:") ? modulePath : pathToFileURL(modulePath).href);

const home = join(out, "home"), rsHome = join(out, "rust"), bin = join(out, "bin"), alpha = join(out, "alpha"), media = join(out, "media");
for (const d of [home, rsHome, bin, alpha, media, join(rsHome, "card-files")]) mkdirSync(d, { recursive: true });
const executable = join(bin, process.platform === "win32" ? "ppm-server.exe" : "ppm-server");
copyFileSync(need("PPM_RS_BINARY"), executable);
chmodSync(executable, 0o755);
symlinkSync(need("PPM_RS_WEB"), join(bin, "web"), process.platform === "win32" ? "junction" : "dir");

// Real media: 1 s and 2 s sine tones, and a 2 s H.264 clip with silent audio.
const ffmpeg = (...args) => execFileSync(need("FFMPEG"), ["-y", "-loglevel", "error", ...args], { stdio: "ignore" });
ffmpeg("-f", "lavfi", "-i", "sine=frequency=440:sample_rate=8000:duration=1", "-ac", "1", join(media, "trial-1.wav"));
ffmpeg("-f", "lavfi", "-i", "sine=frequency=660:sample_rate=8000:duration=2", "-ac", "1", join(media, "trial-2.wav"));
ffmpeg("-f", "lavfi", "-i", "color=c=teal:s=320x180:d=2:r=15", "-f", "lavfi", "-i", "anullsrc=r=8000:cl=mono", "-t", "2", "-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac", "-shortest", join(media, "demo.mp4"));

const seeds = [
  { id: "a1".repeat(16), name: "trial-1.wav", kind: "other", mime: "application/octet-stream", bytes: readFileSync(join(media, "trial-1.wav")) },
  { id: "b2".repeat(16), name: "trial-2.wav", kind: "other", mime: "application/octet-stream", bytes: readFileSync(join(media, "trial-2.wav")) },
  { id: "c3".repeat(16), name: "demo.mp4", kind: "video", mime: "video/mp4", bytes: readFileSync(join(media, "demo.mp4")) },
  { id: "d4".repeat(16), name: "fake.wav", kind: "other", mime: "application/octet-stream", bytes: Buffer.from("<!doctype html><html><body>not audio</body></html>") },
];
const files = seeds.map((f) => {
  const sha256 = createHash("sha256").update(f.bytes).digest("hex");
  writeFileSync(join(rsHome, "card-files", f.id + ".bin"), f.bytes);
  writeFileSync(join(rsHome, "card-files", f.id + ".json"), JSON.stringify({ id: f.id, name: f.name, size: f.bytes.length, kind: f.kind, mime: f.mime, sha256, projectPath: alpha, createdAt: new Date().toISOString() }));
  return { id: f.id, name: f.name, size: f.bytes.length, kind: f.kind, mime: f.mime, sha256 };
});

const env = { HOME: home, PPM_HOME: rsHome, PPM_RS_HOME: rsHome, PPM_RS_PORT: String(port), SHELL: "/bin/bash", LANG: "C.UTF-8", PATH: "/usr/bin:/bin" };
if (process.platform === "win32") Object.assign(env, { SystemRoot: process.env.SystemRoot, WINDIR: process.env.WINDIR, PATH: process.env.PATH, TEMP: home, TMP: home, USERPROFILE: home });
Object.assign(env, { PPM_RS_CLAUDE_CLI: need("CLAUDE_CLI"), ANTHROPIC_BASE_URL: "http://127.0.0.1:9", ANTHROPIC_API_KEY: "fixture-only-key", CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: "1" });
const server = spawn(executable, process.platform === "win32" ? ["__serve__", String(port), "127.0.0.1"] : [], { cwd: out, env, windowsHide: true, stdio: ["ignore", "ignore", "ignore"] });
console.log(`Scratch server PID: ${server.pid}`);
process.on("exit", () => { try { process.kill(server.pid, "SIGTERM"); } catch { /* gone */ } });
const base = "http://127.0.0.1:" + port;
let browser;
try {
  for (let i = 0; ; i++) {
    if (await fetch(base + "/api/health").then((r) => r.ok, () => false)) break;
    if (i > 300) assert.fail("server did not start");
    await new Promise((r) => setTimeout(r, 100));
  }
  const sql = (q) => {
    const c = new DatabaseSync(join(rsHome, "ppm-rs.db"));
    try { c.exec("PRAGMA busy_timeout=5000"); return /^SELECT/i.test(q) ? Object.values(c.prepare(q).get())[0] : c.exec(q); } finally { c.close(); }
  };
  const token = sql("SELECT token FROM auth");
  const call = async (method, path, body) => {
    const r = await fetch(base + path, { method, headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" }, body: body ? JSON.stringify(body) : undefined });
    return [r.status, await r.json().catch(() => null)];
  };
  assert.equal((await call("POST", "/api/projects", { path: alpha, name: "alpha" }))[0], 201);
  const [, created] = await call("POST", "/api/project/alpha/chat/sessions", { providerId: "claude", title: "alpha manager" });
  const manager = created.data.id;
  assert.ok((await call("PUT", "/api/assistant/managers/alpha", { sessionId: manager }))[0] < 300);
  for (const intro of (await call("GET", "/api/feature-intros"))[1]?.data?.pending ?? []) await call("POST", "/api/feature-intros/" + encodeURIComponent(intro.id) + "/answer", { answer: "off" });

  // The bytes route serves what was stored, with Range for seeking, and audio as a download.
  const mp4 = files[2];
  const ranged = await fetch(`${base}/api/card-files/${mp4.id}?token=${encodeURIComponent(token)}`, { headers: { Range: "bytes=0-99" } });
  assert.equal(ranged.status, 206, "the video route answers Range");
  assert.equal(ranged.headers.get("content-type"), "video/mp4");
  const wavDownload = await fetch(`${base}/api/card-files/${files[0].id}?download=1&token=${encodeURIComponent(token)}`);
  assert.match(wavDownload.headers.get("content-disposition") ?? "", /attachment/i, "audio is answered as an attachment");
  assert.deepEqual(Buffer.from(await wavDownload.arrayBuffer()), seeds[0].bytes, "Download returns the exact bytes");
  console.log("PASS bytes route: video answers Range as video/mp4; audio download is the exact bytes");

  const esc = (s) => s.replaceAll("'", "''");
  const CARD = "00000000-0000-4000-8000-000000000001";
  const payload = { options: [{ id: "use", label: "Use the first voice" }, { id: "redo", label: "Record again" }], rev: 1, files };
  sql(`INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,created_at,updated_at) VALUES('${CARD}','needs_decision','${esc(alpha)}','${manager}','Which trial voice sounds better?','','${esc(JSON.stringify(payload))}','open',${Date.now()},${Date.now()})`);

  const waitFor = async (what, fn, ms = 30000) => {
    for (const until = Date.now() + ms; Date.now() < until;) { const v = await fn(); if (v) return v; await new Promise((r) => setTimeout(r, 100)); }
    assert.fail("Timed out: " + what);
  };
  const near = (actual, expected, what, tol = 0.6) => assert.ok(Math.abs(actual - expected) < tol, `${what}: ${actual} != ${expected}`);

  browser = await chromium.launch({ executablePath: need("CHROME"), headless: true });
  const errors = [];
  for (const [device, width, height] of [["desktop", 1440, 900], ["phone", 390, 844]]) {
    const phone = width < 768;
    const ctx = await browser.newContext({ viewport: { width, height }, serviceWorkers: "block" });
    await ctx.addInitScript((t) => {
      try {
        if (window.top !== window) return;
        localStorage.setItem("ppm-auth-token", t);
        localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", completed: [], skipped: [] }));
      } catch { /* opaque origin */ }
    }, token);
    const pg = await ctx.newPage();
    pg.on("pageerror", (e) => errors.push(`${device}: ${e}`));
    const shot = (suffix) => pg.screenshot({ path: join(out, `${device}-${suffix}.png`) });
    await pg.goto(`${base}/project/alpha/assistant`);
    const row = pg.locator(`[data-waiting-stream-row="${CARD}"]`);
    await row.waitFor({ timeout: 45000 });
    await row.locator("button").click();
    const win = pg.locator("[data-waiting-window]:visible");
    await win.waitFor({ timeout: 20000 });
    await waitFor("the window shows the card", async () => (await win.locator("[data-waiting-detail]").getAttribute("data-waiting-detail").catch(() => null)) === CARD);

    // ---- 1. a player per clip, a video, Download on every row
    const player = (id) => win.locator(`[data-card-audio="${id}"]`);
    const A = files[0].id, B = files[1].id;
    await player(A).waitFor({ timeout: 20000 });
    assert.equal(await win.locator("[data-card-audio]").count(), 3, "every .wav gets a player row; fake.wav is checked below");
    assert.equal(await win.locator("[data-card-file-download]").count(), 4, "every file keeps Download");
    assert.equal(await win.locator(`[data-card-file="audio"] [data-card-file-open]`).count(), 0, "audio has no Open (nothing in the editor plays it)");
    const video = win.locator(`video[data-card-video="${mp4.id}"]`);
    await video.waitFor({ timeout: 20000 });

    // ---- 2. lengths, then the seek bar
    const timeOf = (id) => player(id).locator("[data-card-audio-time]").innerText();
    await waitFor("the first clip shows its length", async () => (await timeOf(A)) === "0:00 / 0:01");
    await waitFor("the second clip shows its length", async () => (await timeOf(B)) === "0:00 / 0:02");
    await waitFor("the video has read its header", () => video.evaluate((v) => v.readyState >= 1 && v.videoWidth === 320 && Math.abs(v.duration - 2) < 0.2));
    const audioEl = (id) => player(id).locator("audio");
    const state = (id) => audioEl(id).evaluate((a) => ({ paused: a.paused, t: a.currentTime }));
    await player(B).locator("[data-card-audio-seek]").evaluate((el) => {
      // React tracks the value it last rendered: set it through the native setter, as a drag would.
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set.call(el, "1.2");
      el.dispatchEvent(new Event("input", { bubbles: true }));
    });
    near((await state(B)).t, 1.2, "seek moved the second clip", 0.15);
    assert.equal(await timeOf(B), "0:01 / 0:02", "the position label follows the seek");
    await audioEl(B).evaluate((a) => { a.currentTime = 0; });

    // ---- 3. one at a time: B plays, then A pauses B, then the video pauses A
    await player(B).locator("[data-card-audio-toggle]").click();
    await waitFor("the second clip plays", async () => !(await state(B)).paused);
    await shot("1-second-clip-playing");
    await player(A).locator("[data-card-audio-toggle]").click();
    await waitFor("the first clip plays and the second stops", async () => !(await state(A)).paused && (await state(B)).paused);
    await video.evaluate((v) => v.play());
    await waitFor("the video plays and the first clip stops", async () => (await state(A)).paused && (await video.evaluate((v) => !v.paused)));
    await shot("2-video-playing");
    await video.evaluate((v) => v.pause());

    // ---- 4. when A ends, B starts by itself
    await audioEl(A).evaluate((a) => { a.currentTime = 0; });
    await audioEl(B).evaluate((a) => { a.pause(); a.currentTime = 0; });
    await player(A).locator("[data-card-audio-toggle]").click();
    await waitFor("the first clip ends and the second begins", async () => !(await state(B)).paused && (await state(A)).paused, 8000);
    assert.equal(await player(A).locator("[data-card-audio-toggle]").getAttribute("aria-label"), "Play trial-1.wav", "the finished clip is ready to play again");
    await audioEl(B).evaluate((a) => a.pause());

    // ---- 5. a .wav that is not audio
    const fake = win.locator(`[data-card-audio="${files[3].id}"]`);
    await fake.waitFor({ timeout: 10000 });
    await waitFor("fake.wav is refused", async () => (await fake.locator("[data-card-audio-time]").innerText()) === "Cannot play");
    assert.equal(await fake.locator("audio").count(), 0, "no audio element for a file that is not audio");

    // ---- 6. heights, overflow
    const heightOf = (loc) => loc.evaluate((e) => e.getBoundingClientRect().height);
    near(await heightOf(win.locator("[data-card-file-download]").first()), phone ? 22 : 28, "Download button height");
    near(await heightOf(player(A).locator("[data-card-audio-toggle]")), phone ? 22 : 24, "player button height");
    assert.ok(await win.evaluate((e) => e.scrollWidth <= e.clientWidth + 1), "the Waiting window does not scroll sideways");
    assert.ok(await pg.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth + 1), "the page does not scroll sideways");
    await player(A).scrollIntoViewIfNeeded();
    await shot("3-card-with-players");
    await ctx.close();
    console.log(`PASS ${device}`);
  }
  assert.deepEqual(errors, [], "no page errors");
  console.log("PASS card-media-preview: audio players, inline video, one-at-a-time, hand-over, refused fake, heights; desktop + phone");
} finally {
  if (browser) await browser.close();
  try { server.kill(); } catch { /* gone */ }
}
