// Scratch-server E2E for PPM's own player on an ordinary video (one the browser plays itself): the paged gear menu (speed,
// orientation, picture in picture, download; keyboard shortcuts only with a keyboard; a bottom sheet on a phone), the fullscreen button, and on a 390px touch phone
// the tap zones: a double tap on the left or right third seeks 10 s, in the middle plays or pauses, a single tap shows or
// hides the control bar. Touches go through the browser (CDP), never through the operating system. Desktop and phone,
// with screenshots.
// Usage: PORT=<odd> PLAYWRIGHT_MODULE=<index.mjs URL> CHROME=<chrome.exe> PPM_RS_BINARY=<exe> PPM_RS_WEB=<dist/web>
//        [FFMPEG=<ffmpeg>] node video-player-touch-e2e.mjs <out dir>
import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { chmodSync, copyFileSync, mkdirSync, symlinkSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";

const out = resolve(process.argv[2] ?? assert.fail("out dir"));
const need = (k) => process.env[k] || assert.fail(k + " is not set");
const port = Number(need("PORT"));
assert.ok(port % 2 === 1 && ![3210, 3214, 8080, 8081, 8291, 3291, 8451].includes(port), "an odd scratch port");
const { chromium } = await import(need("PLAYWRIGHT_MODULE"));

const home = join(out, "home"), rsHome = join(out, "rust"), bin = join(out, "bin"), project = join(out, "alpha");
for (const d of [home, rsHome, bin, project]) mkdirSync(d, { recursive: true });

// A 40 s H.264 clip the browser plays itself, so the file takes the "original" path, not the transcode one.
const clip = join(project, "clip.mp4");
const ff = spawnSync(process.env.FFMPEG || "ffmpeg", ["-y", "-loglevel", "error", "-f", "lavfi", "-i", "testsrc=duration=40:size=640x360:rate=25",
  "-c:v", "libx264", "-pix_fmt", "yuv420p", "-movflags", "+faststart", clip], { stdio: "inherit" });
assert.equal(ff.status, 0, "ffmpeg made the test clip");

const executable = join(bin, process.platform === "win32" ? "ppm-server.exe" : "ppm-server");
copyFileSync(need("PPM_RS_BINARY"), executable);
chmodSync(executable, 0o755);
symlinkSync(need("PPM_RS_WEB"), join(bin, "web"), process.platform === "win32" ? "junction" : "dir");
const env = { HOME: home, PPM_RS_HOME: rsHome, PPM_RS_PORT: String(port), SHELL: "/bin/bash", LANG: "C.UTF-8", PATH: "/usr/bin:/bin" };
if (process.platform === "win32") Object.assign(env, { SystemRoot: process.env.SystemRoot, WINDIR: process.env.WINDIR, PATH: process.env.PATH, TEMP: home, TMP: home, USERPROFILE: home });
const server = spawn(executable, [], { cwd: out, env, windowsHide: true, stdio: ["ignore", "ignore", "ignore"] });
console.log(`Scratch server PID: ${server.pid}`);
process.on("exit", () => { try { process.kill(server.pid, "SIGTERM"); } catch { /* gone */ } });
const base = "http://127.0.0.1:" + port;
const results = [];
const check = (name, ok, detail = "") => { results.push({ name, ok: !!ok, detail }); console.log(`${ok ? "PASS" : "FAIL"} ${name}${detail ? " — " + detail : ""}`); };
let browser;
try {
  for (let i = 0; ; i++) {
    if (await fetch(base + "/api/health").then((r) => r.ok, () => false)) break;
    if (i > 300) assert.fail("server did not start");
    await new Promise((r) => setTimeout(r, 100));
  }
  const c = new DatabaseSync(join(rsHome, "ppm-rs.db"));
  c.exec("PRAGMA busy_timeout=5000");
  const token = Object.values(c.prepare("SELECT token FROM auth").get())[0];
  c.close();
  const call = async (method, path, body) => {
    const r = await fetch(base + path, { method, headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" }, body: body ? JSON.stringify(body) : undefined });
    return [r.status, await r.json().catch(() => null)];
  };
  assert.equal((await call("POST", "/api/projects", { path: project, name: "alpha" }))[0], 201);
  for (const intro of (await call("GET", "/api/feature-intros"))[1]?.data?.pending ?? []) await call("POST", "/api/feature-intros/" + encodeURIComponent(intro.id) + "/answer", { answer: "off" });

  browser = await chromium.launch({ executablePath: need("CHROME"), headless: true });
  const url = base + "/project/alpha/editor/clip.mp4";
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
  const waitFor = async (page, what, fn, ms = 20000) => {
    for (const until = Date.now() + ms; Date.now() < until;) { if (await page.evaluate(fn).catch(() => false)) return true; await sleep(150); }
    check(what, false, "timed out"); return false;
  };
  // Feature intros and the tour show in one floating panel that would take the clicks: close it with its own buttons.
  const clearTour = async (page) => {
    for (let i = 0; i < 6; i++) {
      const tour = page.locator('aside[aria-label="PPM guided tour"]');
      if (!(await tour.isVisible().catch(() => false))) return;
      const text = (await tour.innerText().catch(() => "")).replace(/\s+/g, " ").slice(0, 160);
      const btn = tour.getByRole("button", { name: /not now|skip|close|got it|no thanks|maybe later|dismiss|turn off|^off$|done|later|hide/i }).first();
      if (!(await btn.isVisible().catch(() => false))) { console.log("tour panel without a close button:", text); return; }
      console.log("closing tour panel:", text);
      await btn.click();
      await sleep(400);
    }
  };
  const open = async (context) => {
    await context.addInitScript(([t]) => {
      localStorage.setItem("ppm-auth-token", t);
      localStorage.setItem("ppm-video-quality", "original");
      // The guided tour would sit over the player and take the clicks.
      localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", familiarity: null, goal: null, currentStep: null, completed: [], skipped: [], projectName: null }));
    }, [token]);
    const page = await context.newPage();
    await page.goto(url, { waitUntil: "load" });
    await sleep(2500);
    await clearTour(page);
    await waitFor(page, "player mounted", () => !!document.querySelector('[data-testid="video-player"] video'));
    await waitFor(page, "metadata loaded", () => (document.querySelector('[data-testid="video-player"] video')?.duration ?? 0) > 30);
    return page;
  };
  const videoState = (page) => page.evaluate(() => {
    const v = document.querySelector('[data-testid="video-player"] video');
    return { t: v.currentTime, paused: v.paused, controls: document.querySelector('[data-testid="video-player"]').dataset.controls };
  });

  // The bar's icon buttons are the design rule's small icon button: 24px tall on a desktop, 22px on a phone.
  const buttonHeights = (page) => page.evaluate(() => ["Play", "Mute", "Fullscreen", "Playback settings"].map((l) => {
    const b = document.querySelector(`[data-testid="video-controls"] button[aria-label="${l}"]`);
    return b ? Math.round(b.getBoundingClientRect().height * 10) / 10 : null;
  }));
  // ---- Desktop, mouse ----
  const desk = await browser.newContext({ viewport: { width: 1440, height: 900 } });
  let page = await open(desk);
  check("desktop: ordinary video plays in PPM's player", await page.evaluate(() =>
    !!document.querySelector('[data-video-preview="original"] [data-testid="video-player"]') && !document.querySelector("video[controls]") && !document.querySelector('[data-testid="native-video"]')));
  const dh = await buttonHeights(page);
  check("desktop: bar icon buttons are 24px tall", dh.every((h) => h === 24), JSON.stringify(dh));
  await clearTour(page);
  await page.getByRole("button", { name: "Playback settings" }).click();
  const menu = page.locator('[role="menu"][aria-label="Playback settings"]');
  await menu.waitFor({ timeout: 5000 });
  const menuText = await menu.innerText();
  check("desktop: gear menu has Playback speed, Orientation, Picture in picture, Download and Keyboard shortcuts",
    ["Playback speed", "Orientation", "Picture in picture", "Download", "Keyboard shortcuts"].every((w) => menuText.includes(w)), menuText.replace(/\s+/g, " ").slice(0, 160));
  await page.screenshot({ path: join(out, "desktop-gear-menu.png") });
  await menu.getByRole("menuitem", { name: /Playback speed/ }).click();
  await menu.getByRole("menuitemradio", { name: /1\.5/ }).click();
  check("desktop: speed 1.5x applies", await page.evaluate(() => document.querySelector('[data-testid="video-player"] video').playbackRate === 1.5));
  await page.keyboard.press("Escape");
  await clearTour(page);
  await page.getByRole("button", { name: "Fullscreen", exact: true }).click();
  const fs = await waitFor(page, "desktop: fullscreen button enters full screen", () => document.fullscreenElement?.getAttribute("data-testid") === "video-player", 5000);
  if (fs) check("desktop: fullscreen button enters full screen", true);
  await page.screenshot({ path: join(out, "desktop-fullscreen.png") });
  await page.getByRole("button", { name: "Exit fullscreen" }).click().catch(() => page.keyboard.press("Escape"));
  const fsOff = await waitFor(page, "desktop: Exit fullscreen leaves full screen", () => document.fullscreenElement === null, 5000);
  if (fsOff) check("desktop: Exit fullscreen leaves full screen", true);
  await desk.close();

  // ---- Phone, touch, 390 px ----
  const phone = await browser.newContext({ viewport: { width: 390, height: 844 }, deviceScaleFactor: 3, isMobile: true, hasTouch: true });
  page = await open(phone);
  const ph = await buttonHeights(page);
  check("phone: bar icon buttons are 22px tall", ph.every((h) => h === 22), JSON.stringify(ph));
  const box = await page.locator('[data-testid="video-player"] video').boundingBox();
  const stage = await page.locator('[data-testid="video-player"] > div').first().boundingBox();
  const y = box.y + box.height / 2;
  const at = (f) => stage.x + stage.width * f;
  const doubleTap = async (x) => { await page.touchscreen.tap(x, y); await sleep(60); await page.touchscreen.tap(x, y); await sleep(450); };

  await page.evaluate(() => { document.querySelector('[data-testid="video-player"] video').currentTime = 20; });
  await sleep(400);
  await doubleTap(at(5 / 6));
  let s = await videoState(page);
  check("phone: double tap on the right third seeks +10 s", Math.abs(s.t - 30) < 1.5, `t=${s.t.toFixed(2)}`);
  await page.touchscreen.tap(at(5 / 6), y); await sleep(60); await page.touchscreen.tap(at(5 / 6), y);
  await sleep(120);
  await page.screenshot({ path: join(out, "phone-double-tap-right.png") });
  await sleep(500);
  await page.evaluate(() => { document.querySelector('[data-testid="video-player"] video').currentTime = 20; });
  await sleep(400);
  await doubleTap(at(1 / 6));
  s = await videoState(page);
  check("phone: double tap on the left third seeks −10 s", Math.abs(s.t - 10) < 1.5, `t=${s.t.toFixed(2)}`);

  const before = (await videoState(page)).paused;
  await doubleTap(at(1 / 2));
  const mid = (await videoState(page)).paused;
  check("phone: double tap in the middle plays or pauses", mid !== before, `paused ${before} → ${mid}`);
  await doubleTap(at(1 / 2));
  const back = (await videoState(page)).paused;
  check("phone: a second middle double tap flips it back", back === before, `paused ${mid} → ${back}`);

  // The bar stays while paused; while playing, one tap hides it and the next shows it again.
  if ((await videoState(page)).paused) await doubleTap(at(1 / 2));
  const c0 = await videoState(page);
  await page.touchscreen.tap(at(1 / 2), y); await sleep(700);
  const c1 = await videoState(page);
  await page.screenshot({ path: join(out, "phone-bar-hidden.png") });
  await page.touchscreen.tap(at(1 / 2), y); await sleep(700);
  const c2 = await videoState(page);
  check("phone: while playing, one tap hides the control bar and the next shows it", !c0.paused && c0.controls === "shown" && c1.controls === "hidden" && c2.controls === "shown",
    `playing=${!c0.paused} ${c0.controls} → ${c1.controls} → ${c2.controls}`);
  if (!(await videoState(page)).paused) await page.evaluate(() => document.querySelector('[data-testid="video-player"] video').pause());
  await sleep(300);
  await page.screenshot({ path: join(out, "phone-controls.png") });

  await clearTour(page);
  await page.getByRole("button", { name: "Playback settings" }).tap();
  const pmenu = page.locator('[role="menu"][aria-label="Playback settings"]');
  await pmenu.waitFor({ timeout: 5000 });
  const ptext = await pmenu.innerText();
  check("phone: gear sheet has Playback speed and Download, no keyboard shortcuts", ptext.includes("Playback speed") && ptext.includes("Download") && !ptext.includes("Keyboard"), ptext.replace(/\s+/g, " ").slice(0, 160));
  await page.screenshot({ path: join(out, "phone-gear-menu.png") });
  await page.keyboard.press("Escape");
  await sleep(300);
  if (await pmenu.isVisible().catch(() => false)) await page.getByRole("button", { name: "Playback settings" }).tap();
  await sleep(300);
  await page.getByRole("button", { name: "Fullscreen", exact: true }).tap();
  const pfs = await waitFor(page, "phone: fullscreen button enters full screen", () => document.fullscreenElement !== null, 5000);
  if (pfs) check("phone: fullscreen button enters full screen", true);
  await page.screenshot({ path: join(out, "phone-fullscreen.png") });
  await phone.close();
} finally {
  await browser?.close().catch(() => {});
  writeFileSync(join(out, "results.json"), JSON.stringify(results, null, 2));
  const failed = results.filter((r) => !r.ok).length;
  console.log(`${results.length - failed}/${results.length} passed`);
  try { process.kill(server.pid, "SIGTERM"); } catch { /* gone */ }
  process.exitCode = failed ? 1 : 0;
}
