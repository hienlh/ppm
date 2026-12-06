// Remote Desktop on a foldable — browser end-to-end in real Chromium, against the TypeScript
// console host mock (tests/e2e/fixtures/console-host-viewer-mock/) on its relay path, which decodes
// H.264 with WebCodecs through the same shared viewer PPM uses.
//
// The bug (ppm/173): a Galaxy Z Fold opened flat is tablet-wide, the viewer chose its screen by
// width, showed the desktop screen (mouse only) and the phone could not control the machine.
//
// What it proves:
//   folded       — 412×915 with touch: the touch screen, a picture, the Touch/Mouse and Keyboard buttons;
//   unfolded     — resized to 1800×2100 mid-session: still the touch screen, same session, picture kept;
//   button sizes — the touch toolbar at rule 3: 26/22px folded (phone), 28/24px unfolded (md and up);
//   remembered   — the Touch/Mouse choice survives a reload;
//   by hand      — More → Use desktop controls swaps to the desktop screen on the same session and the
//                  new canvas is painted (a 2D context cached from the old canvas would leave it black);
//                  the settings menu's Use touch controls swaps back; the choice survives a reload;
//   mouse device — 1800×2100 without touch: the desktop screen, and no touch switch offered.
// Screenshots go to $PPM_TOUCH_MODE_SHOTS (default plans/reports/ppm-173-shots).
//
// Docker (the capped image; the checkout is mounted read-only):
//   docker run --rm --name ppm-rd-touch-mode-e2e --cpus=4 --memory=6g --ulimit core=0 \
//     -v <repo>:/app:ro -v ppm-e2e-nm:/app/node_modules -v <shots>:/out -w /app \
//     -e PPM_TOUCH_MODE_SHOTS=/out ppm-e2e-chromium:bun-1.4.4 \
//     sh -c 'bun install --frozen-lockfile && node tests/e2e/remote-desktop-touch-mode-e2e.mjs'
import { spawn, execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

const REPO = process.cwd();
const SHOTS = resolve(process.env.PPM_TOUCH_MODE_SHOTS || join(REPO, "plans/reports/ppm-173-shots"));
const PORT = 5490;
const ORIGIN = `http://localhost:${PORT}`;
const RELAY_CODE = "4D8R-1ZXW-9HTN";
const { chromium } = await import(pathToFileURL(process.env.PPM_PLAYWRIGHT_MODULE).href);

mkdirSync(SHOTS, { recursive: true });
const work = mkdtempSync(join(tmpdir(), "rd-touch-mode-e2e-"));
let failures = 0;
let passes = 0;
const log = (...a) => console.log(...a);
function check(name, pass, detail = "") {
  if (pass) passes++; else failures++;
  log(`  [${pass ? "PASS" : "FAIL"}] ${name}${detail ? ` — ${detail}` : ""}`);
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function until(fn, ms = 10_000, step = 100) {
  const end = Date.now() + ms;
  for (;;) {
    try { const v = await fn(); if (v) return v; } catch { /* retry */ }
    if (Date.now() > end) return null;
    await sleep(step);
  }
}
/** Sessions the machine opened on the relay: a new one means the viewer reconnected. */
const sessions = async () => (await (await fetch(`${ORIGIN}/mock/events?path=relay`)).json())
  .filter((e) => e.kind === "auth" || e.kind === "enrolled" || e.kind === "resumed").length;

// ---- fixtures and builds -----------------------------------------------------------------------
log("=== preparing pictures and pages");
const pics = join(work, "pics");
mkdirSync(pics);
execFileSync("ffmpeg", ["-loglevel", "error", "-f", "lavfi", "-i", "testsrc2=size=960x540:rate=10", "-frames:v", "6", "-q:v", "5", join(pics, "frame-%02d.jpg")]);
execFileSync("ffmpeg", ["-loglevel", "error", "-f", "lavfi", "-i", "testsrc2=size=960x540:rate=10", "-frames:v", "40",
  "-c:v", "libx264", "-profile:v", "baseline", "-pix_fmt", "yuv420p", "-g", "10", "-bf", "0", "-x264-params", "aud=1", "-f", "h264", join(pics, "stream.h264")]);
const uiDir = join(work, "ui");
const relayDir = join(work, "relay");
execFileSync("bun", ["run", "build:console-host-ui"], { stdio: "inherit", env: { ...process.env, PPM_CONSOLE_HOST_UI_OUT: uiDir } });
execFileSync("bun", ["x", "vite", "build", "--config", "tests/e2e/fixtures/console-host-viewer-mock/relay-page/vite.relay-page.config.ts"],
  { stdio: "inherit", env: { ...process.env, PPM_RELAY_PAGE_OUT: relayDir } });

const server = spawn("bun", ["tests/e2e/fixtures/console-host-viewer-mock/mock-server.ts"], {
  env: { ...process.env, PORT: String(PORT), PARENT_PORT: String(PORT + 1), TUNNEL_PORT: String(PORT + 2), CONSOLE_HOST_UI_DIR: uiDir, RELAY_PAGE_DIR: relayDir, PICTURES_DIR: pics },
  stdio: ["ignore", "pipe", "inherit"],
});
await new Promise((ok, fail) => {
  server.stdout.on("data", (d) => { process.stdout.write(d); if (String(d).includes("mock console host on")) ok(); });
  server.on("exit", (c) => fail(new Error(`mock server exited ${c}`)));
});
log(`mock server pid ${server.pid}`);

const browser = await chromium.launch({
  executablePath: process.env.PPM_PLAYWRIGHT_EXECUTABLE,
  headless: true,
  args: ["--no-sandbox", "--autoplay-policy=no-user-gesture-required"],
});

async function authenticatorFor(context, target) {
  const s = await context.newCDPSession(target);
  await s.send("WebAuthn.enable");
  await s.send("WebAuthn.addVirtualAuthenticator", {
    options: { protocol: "ctap2", transport: "internal", hasResidentKey: true, hasUserVerification: true, isUserVerified: true, automaticPresenceSimulation: true },
  });
  return s;
}

/** Distinct colours on a sample of the canvas on the page: a picture has many, a black one 1. */
async function canvasColours(page) {
  return page.evaluate(() => {
    const c = document.querySelector('[data-testid="remote-desktop-canvas"]');
    if (!c || !c.width) return 0;
    const probe = document.createElement("canvas");
    probe.width = 64; probe.height = 36;
    const ctx = probe.getContext("2d");
    ctx.drawImage(c, 0, 0, 64, 36);
    const d = ctx.getImageData(0, 0, 64, 36).data;
    const seen = new Set();
    for (let i = 0; i < d.length; i += 4) seen.add(`${d[i] >> 4},${d[i + 1] >> 4},${d[i + 2] >> 4}`);
    return seen.size;
  });
}
async function picture(page, label) {
  const colours = await until(async () => { const n = await canvasColours(page); return n > 20 ? n : 0; }, 15_000);
  check(`${label}: the picture is drawn`, !!colours, `${colours ?? 0} colours sampled`);
}
const screenOf = async (page) => {
  if (await page.locator('[data-testid="remote-desktop-mobile-view"]').count()) return "touch";
  if (await page.locator('[data-testid="remote-desktop-window"]').count()) return "desktop";
  return "none";
};
const waitScreen = (page, screen, ms = 5000) => until(async () => (await screenOf(page)) === screen, ms);
const modeLabel = (page) => page.locator('[data-testid="remote-desktop-mobile-toolbar"] button').first().getAttribute("aria-label");
/** Drawn heights of the touch toolbar's buttons: the mode chip (text) and Close (icon). */
const toolbarHeights = (page) => page.evaluate(() => {
  const h = (sel) => Math.round(document.querySelector(sel)?.getBoundingClientRect().height ?? 0);
  return {
    text: h('[data-testid="remote-desktop-mode-toggle"]'),
    icon: h('[data-testid="remote-desktop-mobile-toolbar"] button[aria-label="Close"]'),
    rightClick: h('[data-testid="remote-desktop-right-click-button"]'),
  };
});
async function shot(page, name) {
  await page.screenshot({ path: join(SHOTS, `${name}.png`) });
  log(`    screenshot ${name}.png`);
}
async function openSession(page) {
  await page.goto(`${ORIGIN}/relay/`);
  const gate = await until(async () => {
    if (await page.locator('[data-testid="console-host-viewer"]').count()) return "session";
    if (await page.locator('[data-testid="console-host-gate"][data-gate-state="ready-to-scan"]').count()) return "scan";
    if (await page.locator('[data-testid="console-host-gate"][data-gate-state="needs-enroll"]').count()) return "enroll";
    return null;
  }, 15_000);
  if (gate === "scan") {
    // A device that enrolled before (a reload): the passkey opens the session.
    await page.locator('[data-testid="console-host-scan"]').click();
  } else if (gate === "enroll") {
    // A device the machine has seen before offers its passkey beside the code form.
    const scanEnrolled = page.locator('[data-testid="console-host-scan-enrolled"]');
    if (await scanEnrolled.count()) await scanEnrolled.click();
    else {
      await page.locator('[data-testid="console-host-enroll-code"]').fill(RELAY_CODE);
      await page.locator('[data-testid="console-host-enroll-submit"]').click();
    }
  }
  return until(() => page.locator('[data-testid="console-host-viewer"]').count(), 15_000);
}

try {
  // ---- a foldable: folded, then opened flat ---------------------------------------------------
  log("\n=== foldable (touch): folded 412x915, unfolded 1800x2100");
  {
    const context = await browser.newContext({ viewport: { width: 412, height: 915 }, isMobile: true, hasTouch: true, deviceScaleFactor: 2.6 });
    const page = await context.newPage();
    await authenticatorFor(context, page);
    check("folded: the session opens", !!(await openSession(page)));
    check("folded: the touch screen is shown", !!(await waitScreen(page, "touch")));
    await picture(page, "folded");
    check("folded: Touch/Mouse and Keyboard buttons are there",
      (await page.getByRole("button", { name: "Mouse" }).count()) === 1 && (await page.getByRole("button", { name: "Keyboard" }).count()) === 1);
    const foldedSizes = await toolbarHeights(page);
    check("folded: toolbar buttons are 26px with text and 22px for an icon (rule 3, phone)",
      foldedSizes.text === 26 && foldedSizes.rightClick === 26 && foldedSizes.icon === 22, JSON.stringify(foldedSizes));
    await shot(page, "folded-412x915-touch-screen");
    const opened = await sessions();

    await page.setViewportSize({ width: 1800, height: 2100 });
    check("unfolded mid-session: still the touch screen (it was the desktop screen before the fix)", !!(await waitScreen(page, "touch")), await screenOf(page));
    await picture(page, "unfolded");
    await sleep(500);
    check("unfolded: the same session, no reconnect", (await sessions()) === opened, `${await sessions()} vs ${opened}`);
    const unfoldedSizes = await toolbarHeights(page);
    check("unfolded: toolbar buttons are 28px with text and 24px for an icon (rule 3, md and up)",
      unfoldedSizes.text === 28 && unfoldedSizes.rightClick === 28 && unfoldedSizes.icon === 24, JSON.stringify(unfoldedSizes));
    check("no invisible press area on the toolbar buttons", await page.evaluate(() =>
      [...document.querySelectorAll('[data-testid="remote-desktop-mobile-toolbar"] button')]
        .every((b) => getComputedStyle(b, "::after").content === "none" || getComputedStyle(b, "::after").content === "normal")));
    await shot(page, "unfolded-1800x2100-touch-screen");

    // Touch/Mouse is remembered on this device.
    await page.getByRole("button", { name: "Mouse" }).tap();
    check("the mode toggles to Touch", !!(await until(async () => (await modeLabel(page)) === "Touch")));
    await page.reload();
    await openSession(page);
    await waitScreen(page, "touch");
    check("after a reload the mode is still Touch", !!(await until(async () => (await modeLabel(page)) === "Touch")), await modeLabel(page));
    await page.getByRole("button", { name: "Touch" }).tap();
    await until(async () => (await modeLabel(page)) === "Mouse");

    // By hand: the desktop screen on the same session, with its own canvas painted.
    const before = await sessions();
    await page.getByRole("button", { name: "More" }).tap();
    const toDesktop = page.locator('[data-testid="remote-desktop-mobile-action-desktop-controls"]');
    check("More offers Use desktop controls on the unfolded screen", !!(await until(() => toDesktop.count())));
    await toDesktop.tap();
    check("Use desktop controls shows the desktop screen", !!(await waitScreen(page, "desktop")));
    await picture(page, "desktop screen after the swap (new canvas)");
    await sleep(500);
    check("the swap keeps the session", (await sessions()) === before, `${await sessions()} vs ${before}`);
    await shot(page, "unfolded-1800x2100-desktop-by-hand");

    await page.locator('[data-testid="remote-desktop-settings-trigger"]').click();
    const toTouch = page.locator('[data-testid="remote-desktop-action-touch-controls"]');
    check("the settings menu offers Use touch controls on a touch device", !!(await until(() => toTouch.count())));
    await page.reload();
    await openSession(page);
    check("the desktop choice survives a reload", !!(await waitScreen(page, "desktop")), await screenOf(page));
    const beforeBack = await sessions();
    await page.locator('[data-testid="remote-desktop-settings-trigger"]').click();
    await until(() => toTouch.count());
    await toTouch.dispatchEvent("click");
    check("Use touch controls goes back to the touch screen", !!(await waitScreen(page, "touch")));
    await picture(page, "touch screen after swapping back");
    await sleep(500);
    check("swapping back keeps the session", (await sessions()) === beforeBack);

    await page.setViewportSize({ width: 412, height: 915 });
    check("folded again: the touch screen", !!(await waitScreen(page, "touch")));
    await page.getByRole("button", { name: "More" }).tap();
    await until(() => page.locator('[data-testid="remote-desktop-mobile-settings"]').count());
    check("folded: no desktop switch, the desktop screen would not fit", (await toDesktop.count()) === 0);
    await shot(page, "folded-412x915-more-panel");
    await context.close();
  }

  // ---- a desktop with a mouse ------------------------------------------------------------------
  log("\n=== desktop (mouse) 1800x2100");
  {
    const context = await browser.newContext({ viewport: { width: 1800, height: 2100 } });
    const page = await context.newPage();
    await authenticatorFor(context, page);
    check("mouse: the session opens", !!(await openSession(page)));
    check("mouse: the desktop screen is shown", !!(await waitScreen(page, "desktop")));
    await picture(page, "mouse desktop");
    await page.locator('[data-testid="remote-desktop-settings-trigger"]').click();
    await until(() => page.getByRole("menu").count());
    check("mouse: no touch switch offered without a touch screen",
      (await page.locator('[data-testid="remote-desktop-action-touch-controls"]').count()) === 0);
    await page.keyboard.press("Escape");
    await shot(page, "desktop-mouse-1800x2100");
    await context.close();
  }
} catch (e) {
  failures++;
  log(`\n[FAIL] unexpected: ${e.stack ?? e}`);
} finally {
  await browser.close().catch(() => {});
  server.kill();
  log(`stopped mock server pid ${server.pid}`);
}

log(`\n${passes} passed, ${failures} failed`);
process.exit(failures ? 1 : 0);
