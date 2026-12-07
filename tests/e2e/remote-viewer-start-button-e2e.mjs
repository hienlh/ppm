// No viewer control may sit on the host's own screen (ppm/189): a click or tap at the Windows Start
// button's place (the bottom-left corner of the picture) must reach the machine, never a button of
// the viewer drawn over it. Reported with a small window, where the settings and quality buttons
// floated over the Start button.
//
// Against two stand-ins, in real Chromium, nothing on this machine captured or pressed:
//   - the console host viewer (`fixtures/console-host-viewer-mock`): desktop at 1440x900, a squat
//     1280x560 window and a small 800x360 one (narrower than 768px the viewer is the phone screen), then the phone viewer portrait 390x844 and
//     landscape 844x390, in touch mode so a tap lands where the finger is;
//   - PPM's own viewer (`fixtures/remote-desktop-legacy`): desktop 1280x560 and 800x360.
// At each: the element under the Start point is the picture itself, a press there reaches the
// host at that point (x about 0.015, y about 0.98 of the picture), every control sits outside the
// picture, and a screenshot goes to $PPM_E2E_SHOTS (default plans/reports/ppm-189-shots).
//
//   docker run ... ppm-e2e-chromium:bun-1.4.4 sh -c 'node tests/e2e/remote-viewer-start-button-e2e.mjs'
import { spawn, execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

const REPO = process.cwd();
const SHOTS = resolve(process.env.PPM_E2E_SHOTS || join(REPO, "plans/reports/ppm-189-shots"));
const CH_PORT = 5480;
const CH = `http://localhost:${CH_PORT}`;
const LEGACY_PORT = 5491;
const LEGACY = `http://127.0.0.1:${LEGACY_PORT}`;
const DIRECT_CODE = "7K3M-9QXR-2ABP";
// Where the Start button is on a Windows screen: the bottom-left corner of the picture.
const START = { x: 0.015, y: 0.98 };
mkdirSync(SHOTS, { recursive: true });
const { chromium } = await import(pathToFileURL(process.env.PPM_PLAYWRIGHT_MODULE).href);

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function until(fn, ms = 10_000, step = 100) {
  const end = Date.now() + ms;
  for (;;) {
    try { const v = await fn(); if (v) return v; } catch { /* retry */ }
    if (Date.now() > end) return null;
    await sleep(step);
  }
}
let failures = 0;
function check(name, pass, detail = "") {
  if (!pass) failures++;
  console.log(`  [${pass ? "PASS" : "FAIL"}] ${name}${detail ? ` — ${detail}` : ""}`);
}
const shot = async (page, name) => { await page.screenshot({ path: join(SHOTS, `${name}.png`) }); console.log(`    screenshot ${name}.png`); };

// ---- builds and stand-ins --------------------------------------------------------------------
const work = mkdtempSync(join(tmpdir(), "ppm-start-button-"));
const pics = join(work, "pics");
mkdirSync(pics);
execFileSync("ffmpeg", ["-loglevel", "error", "-f", "lavfi", "-i", "testsrc2=size=960x540:rate=10", "-frames:v", "6", "-q:v", "5", join(pics, "frame-%02d.jpg")]);
execFileSync("ffmpeg", ["-loglevel", "error", "-f", "lavfi", "-i", "testsrc2=size=960x540:rate=10", "-frames:v", "40",
  "-c:v", "libx264", "-profile:v", "baseline", "-pix_fmt", "yuv420p", "-g", "10", "-bf", "0", "-x264-params", "aud=1", "-f", "h264", join(pics, "stream.h264")]);
const legacyStream = join(work, "legacy.h264");
execFileSync("ffmpeg", ["-loglevel", "error", "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=30", "-frames:v", "60",
  "-c:v", "libx264", "-profile:v", "baseline", "-pix_fmt", "yuv420p", "-g", "10", "-bf", "0", "-f", "h264", legacyStream]);
const uiDir = join(work, "ui");
const relayDir = join(work, "relay");
const legacyPage = join(work, "legacy-page");
execFileSync("bun", ["run", "build:console-host-ui"], { stdio: "inherit", env: { ...process.env, PPM_CONSOLE_HOST_UI_OUT: uiDir } });
execFileSync("bun", ["x", "vite", "build", "--config", "tests/e2e/fixtures/console-host-viewer-mock/relay-page/vite.relay-page.config.ts"],
  { stdio: "inherit", env: { ...process.env, PPM_RELAY_PAGE_OUT: relayDir } });
execFileSync("bun", ["x", "vite", "build", "--config", "tests/e2e/fixtures/remote-desktop-legacy/page/vite.legacy-page.config.ts"],
  { stdio: "inherit", env: { ...process.env, PPM_LEGACY_PAGE_OUT: legacyPage } });

function start(cmd, env, ready) {
  const p = spawn("bun", cmd, { env: { ...process.env, ...env }, stdio: ["ignore", "pipe", "inherit"] });
  return new Promise((ok, fail) => {
    p.stdout.on("data", (d) => { process.stdout.write(d); if (String(d).includes(ready)) ok(p); });
    p.on("exit", (c) => fail(new Error(`${cmd[0]} exited ${c}`)));
  });
}
const chServer = await start(["tests/e2e/fixtures/console-host-viewer-mock/mock-server.ts"],
  { PORT: String(CH_PORT), PARENT_PORT: "5481", TUNNEL_PORT: "5482", CONSOLE_HOST_UI_DIR: uiDir, RELAY_PAGE_DIR: relayDir, PICTURES_DIR: pics }, "mock console host on");
const legacyServer = await start(["tests/e2e/fixtures/remote-desktop-legacy/server.ts"],
  { PORT: String(LEGACY_PORT), PAGE_DIR: legacyPage, H264_FILE: legacyStream }, "mock on");
console.log(`stand-ins: console host pid ${chServer.pid}, legacy pid ${legacyServer.pid}`);

const browser = await chromium.launch({
  ...(process.env.PPM_PLAYWRIGHT_EXECUTABLE ? { executablePath: process.env.PPM_PLAYWRIGHT_EXECUTABLE } : { channel: process.env.PPM_PLAYWRIGHT_CHANNEL || "chrome" }),
  headless: true,
  args: ["--no-sandbox"],
});

async function authenticatorFor(context, page) {
  const s = await context.newCDPSession(page);
  await s.send("WebAuthn.enable");
  await s.send("WebAuthn.addVirtualAuthenticator", {
    options: { protocol: "ctap2", transport: "internal", hasResidentKey: true, hasUserVerification: true, isUserVerified: true, automaticPresenceSimulation: true },
  });
}
const chEvents = async () => (await fetch(`${CH}/mock/events?path=direct`)).json();
const legacyState = async () => (await fetch(`${LEGACY}/mock/state`)).json();

/** The Start point in page pixels: the picture's own rectangle (the canvas, less any letterbox
 *  bars `object-contain` adds on the phone), then START inside it. */
function startPoint(page) {
  return page.evaluate((s) => {
    const c = document.querySelector('[data-testid="remote-desktop-canvas"]');
    const r = c.getBoundingClientRect();
    const k = Math.min(r.width / c.width, r.height / c.height);
    const w = c.width * k, h = c.height * k;
    const left = r.left + (r.width - w) / 2, top = r.top + (r.height - h) / 2;
    return { x: left + s.x * w, y: top + s.y * h, picture: { left, top, right: left + w, bottom: top + h } };
  }, START);
}

/** What is under the point (must be the picture), and every control that overlaps the picture. */
function coverage(page, p) {
  return page.evaluate(({ x, y, picture }) => {
    const hit = document.elementFromPoint(x, y);
    const controls = [...document.querySelectorAll("button, [role=button], input:not([type=hidden]):not([aria-hidden=true])")]
      .filter((el) => { const b = el.getBoundingClientRect(); return b.width > 1 && b.height > 1 && getComputedStyle(el).visibility !== "hidden"; })
      .filter((el) => { const b = el.getBoundingClientRect(); return b.left < picture.right && b.right > picture.left && b.top < picture.bottom && b.bottom > picture.top; })
      .map((el) => el.getAttribute("data-testid") || el.getAttribute("aria-label") || el.textContent?.trim().slice(0, 20) || el.tagName);
    return { hit: hit?.getAttribute("data-testid") ?? hit?.tagName ?? null, controls };
  }, p);
}

const near = (a, b) => Math.abs(a - b) < 0.012;

try {
  // ---- console host viewer, desktop ------------------------------------------------------------
  console.log("\n=== console host viewer, desktop");
  {
    const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
    const page = await context.newPage();
    await authenticatorFor(context, page);
    await page.goto(`${CH}/`);
    await until(() => page.locator('[data-testid="console-host-gate"][data-gate-state="needs-enroll"]').count());
    await page.locator('[data-testid="console-host-enroll-code"]').fill(DIRECT_CODE);
    await page.locator('[data-testid="console-host-enroll-submit"]').click();
    check("console host: the session opens", !!(await until(() => page.locator('[data-testid="console-host-viewer"] canvas').count(), 15_000)));
    await page.locator('[data-testid="console-host-control-toggle"]').click();
    await until(async () => (await page.locator('[data-testid="console-host-control-toggle"]').getAttribute("aria-pressed")) === "true");
    for (const [w, h] of [[1440, 900], [1280, 560], [800, 360]]) {
      await page.setViewportSize({ width: w, height: h });
      await sleep(400);
      check(`console host ${w}x${h}: the desktop screen with its control strip`, (await page.locator('[data-testid="remote-desktop-controls-bar"]').count()) === 1);
      const p = await startPoint(page);
      const c = await coverage(page, p);
      check(`console host ${w}x${h}: the Start button's place is the picture, nothing of the viewer on it`, c.hit === "remote-desktop-canvas", `under the point: ${c.hit}`);
      check(`console host ${w}x${h}: no control of the viewer lies over the picture`, c.controls.length === 0, c.controls.join(", "));
      const before = (await chEvents()).length;
      await page.mouse.click(p.x, p.y);
      const press = await until(async () => (await chEvents()).slice(before).find((e) => e.kind === "input" && e.detail?.k === "pointer" && e.detail?.down === true), 5000);
      check(`console host ${w}x${h}: a click there reaches the machine at the Start button`,
        !!press && near(press.detail.x, START.x) && near(press.detail.y, START.y), press ? `x ${press.detail.x.toFixed(3)} y ${press.detail.y.toFixed(3)}` : "nothing arrived");
      await shot(page, `console-host-desktop-${w}x${h}`);
    }
    await context.close();
  }

  // ---- console host viewer, phone --------------------------------------------------------------
  console.log("\n=== console host viewer, phone");
  {
    const context = await browser.newContext({ viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true, deviceScaleFactor: 2 });
    const page = await context.newPage();
    await authenticatorFor(context, page);
    await page.goto(`${CH}/`);
    await until(() => page.locator('[data-testid="console-host-gate"][data-gate-state="needs-enroll"]').count());
    await page.locator('[data-testid="console-host-enroll-code"]').fill(DIRECT_CODE);
    await page.locator('[data-testid="console-host-enroll-submit"]').click();
    check("phone: the phone viewer opens", !!(await until(() => page.locator('[data-testid="remote-desktop-mobile-view"]').count(), 15_000)));
    await page.locator('[data-testid="console-host-control-toggle"]').tap();
    await until(async () => (await page.locator('[data-testid="console-host-control-toggle"]').getAttribute("aria-pressed")) === "true");
    // Touch mode: a tap clicks under the finger (mouse mode clicks at its own cursor).
    const mode = page.locator('[data-testid="remote-desktop-mode-toggle"]');
    if ((await mode.innerText()).includes("Mouse")) await mode.tap();
    check("phone: touch mode is on", (await mode.innerText()).includes("Touch"));
    for (const [w, h, label] of [[390, 844, "portrait"], [844, 390, "landscape"]]) {
      await page.setViewportSize({ width: w, height: h });
      await sleep(500);
      const p = await startPoint(page);
      const c = await coverage(page, p);
      check(`phone ${label}: the Start button's place is the picture, nothing of the viewer on it`, c.hit === "remote-desktop-canvas", `under the point: ${c.hit}`);
      check(`phone ${label}: no control of the viewer lies over the picture`, c.controls.length === 0, c.controls.join(", "));
      const before = (await chEvents()).length;
      await page.touchscreen.tap(p.x, p.y);
      const press = await until(async () => (await chEvents()).slice(before).find((e) => e.kind === "input" && e.detail?.k === "pointer" && e.detail?.down === true), 5000);
      check(`phone ${label}: a tap there reaches the machine at the Start button`,
        !!press && near(press.detail.x, START.x) && near(press.detail.y, START.y), press ? `x ${press.detail.x.toFixed(3)} y ${press.detail.y.toFixed(3)}` : "nothing arrived");
      await shot(page, `console-host-phone-${label}-${w}x${h}`);
    }
    await context.close();
  }

  // ---- PPM's own viewer, desktop ----------------------------------------------------------------
  console.log("\n=== PPM's own viewer, desktop");
  {
    const context = await browser.newContext({ viewport: { width: 1280, height: 560 } });
    await context.addInitScript(() => { localStorage.setItem("ppm-auth-token", "e2e-token"); });
    const page = await context.newPage();
    await page.goto(`${LEGACY}/`);
    check("PPM viewer: the picture is drawn", !!(await until(() => page.evaluate(() => document.querySelector("canvas")?.width > 0), 15_000)));
    for (const [w, h] of [[1280, 560], [800, 360]]) {
      await page.setViewportSize({ width: w, height: h });
      await sleep(400);
      check(`PPM viewer ${w}x${h}: the desktop screen with its control strip`, (await page.locator('[data-testid="remote-desktop-controls-bar"]').count()) === 1);
      const p = await startPoint(page);
      const c = await coverage(page, p);
      check(`PPM viewer ${w}x${h}: the Start button's place is the picture, nothing of the viewer on it`, c.hit === "remote-desktop-canvas", `under the point: ${c.hit}`);
      check(`PPM viewer ${w}x${h}: no control of the viewer lies over the picture`, c.controls.length === 0, c.controls.join(", "));
      const before = (await legacyState()).pointers.length;
      await page.mouse.click(p.x, p.y);
      const press = await until(async () => (await legacyState()).pointers.slice(before)[0], 5000);
      check(`PPM viewer ${w}x${h}: a click there reaches the machine at the Start button`,
        !!press && near(press.xFrac, START.x) && near(press.yFrac, START.y), press ? `x ${press.xFrac.toFixed(3)} y ${press.yFrac.toFixed(3)}` : "nothing arrived");
      await shot(page, `ppm-viewer-desktop-${w}x${h}`);
    }
    await context.close();
  }
} finally {
  await browser.close().catch(() => {});
  chServer.kill();
  legacyServer.kill();
  console.log(`stopped stand-ins: pids ${chServer.pid}, ${legacyServer.pid}`);
}
console.log(failures ? `\n${failures} check(s) FAILED` : "\nall checks passed");
process.exit(failures ? 1 : 0);
