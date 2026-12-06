// Where PPM itself opens Remote Desktop on a touch device — real Chromium against the real app
// (Vite dev + tests/e2e/fixtures/console-host-ppm-server.ts with the Console Host absent, i.e.
// PPM's own viewer path; isolated PPM_HOME and home, random ports, a throwaway token). The fixture
// keeps Remote Desktop's routes off, so `/capabilities` is answered in the browser as a Linux
// desktop would answer it; the checks stop at the warning gate and never connect.
//
// The bug (ppm/173): a Galaxy Z Fold opened flat is wider than `md`, so the rail's Remote Desktop
// opened a floating window with the desktop (mouse only) viewer. What it proves:
//   - unfolded (1800×2100, touch): the rail opens the full-screen sheet, not a window;
//   - folding with the sheet open keeps the same sheet mounted (the session lives in it);
//   - a Remote Desktop window saved from before is closed when the sheet opens, and a window that
//     comes back while the sheet is open closes itself (the host takes one session);
//   - a desktop with a mouse (1800×2100, no touch) still gets a floating window.
// The viewer's own screens on a live picture are covered by remote-desktop-touch-mode-e2e.mjs.
// Screenshots go to $PPM_HTML_PREVIEW_ARTIFACTS (the ppm-173 shots folder in the Docker run).
//
//   docker run --rm --cpus=4 --memory=6g --ulimit core=0 -v <repo>:/app:ro -v ppm-e2e-nm:/app/node_modules \
//     -v <out>:/out -w /app -e PPM_HTML_PREVIEW_ARTIFACTS=/out ppm-e2e-chromium:bun-1.4.4 \
//     sh -c 'bun install --frozen-lockfile && node tests/e2e/remote-desktop-touch-open-ppm-e2e.mjs'
import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { join } from "node:path";
import { createHtmlPreviewHarness } from "./fixtures/html-preview-harness.mjs";

const TOKEN = randomBytes(24).toString("hex");
process.env.PPM_CH_TEST_TOKEN = TOKEN;

const harness = await createHtmlPreviewHarness({ serverScript: "tests/e2e/fixtures/console-host-ppm-server.ts" });
const apiPort = new URL(harness.api).port;
console.log(`scratch servers: api pid ${harness.pids().api}, web pid ${harness.pids().web}`);
const results = [], diagnostics = [];
const pass = (name) => { results.push(name); console.log(`PASS ${name}`); };
const shot = (page, name) => page.screenshot({ path: join(harness.artifacts, `${name}.png`) });
const CAPABILITIES = {
  displays: [{ id: ":0", label: "Screen", primary: true, x: 0, y: 0, width: 1920, height: 1080 }],
  encoders: ["libx264"], ffmpegAvailable: true, videoAvailable: true, inputAvailable: true,
  authRequired: true, platform: "linux", platformSupported: true, requirements: [],
  videoReady: true, inputReady: true,
  clipboard: { available: true, action: null }, audio: { available: false, reason: "no loopback" },
  privacy: { available: false, reason: "not here", canBlank: false },
  resolutions: { output: null, modes: [], reason: "not here" },
};

async function newPage({ width, height, touch }) {
  const context = await harness.browser.newContext({ viewport: { width, height }, isMobile: touch, hasTouch: touch, ignoreHTTPSErrors: true });
  await context.addInitScript(`(() => {
    if (window.top !== window) return;
    try { localStorage.setItem("ppm-auth-token", ${JSON.stringify(TOKEN)}); } catch {}
    const NativeSocket = window.WebSocket;
    window.WebSocket = class extends NativeSocket {
      constructor(input, protocols) {
        const url = new URL(String(input), location.href);
        if (url.port === "8081") { url.hostname = "127.0.0.1"; url.port = ${JSON.stringify(apiPort)}; }
        super(url.href, protocols);
      }
    };
  })()`);
  // The fixture server keeps Remote Desktop's routes off (the image has no X or Wayland session to
  // capture), and without `platformSupported` PPM hides the entry. This answers `/capabilities`
  // as a Linux desktop with ffmpeg would; nothing here connects, the gates stop at the warning.
  await context.route("**/api/remote-desktop/capabilities", (route) => route.fulfill({
    json: { ok: true, data: CAPABILITIES },
  }));
  const page = await context.newPage();
  page.on("pageerror", (e) => diagnostics.push(`${width}px pageerror ${e.message}`));
  await page.goto(harness.web);
  await page.waitForFunction(async () => !!(await import("/stores/panel-store.ts")).usePanelStore);
  const later = page.getByRole("complementary", { name: "PPM guided tour" }).getByRole("button", { name: "Maybe later" });
  try { await later.click({ timeout: 3000 }); } catch { /* not shown */ }
  await fetch(`${harness.api}/__ch-test/mode`, { method: "POST", body: JSON.stringify({ mode: "absent" }) });
  return { context, page };
}

const sheet = (page) => page.locator('[data-testid="remote-desktop-mobile-sheet"]');
const rdWindows = (page) => page.evaluate(async () => {
  const store = (await import("/components/floating-window/window-store.ts")).useWindowStore;
  return Object.values(store.getState().windows).filter((w) => w.kind === "remote-desktop").length;
});
const openRdWindowFromStore = (page) => page.evaluate(async () => {
  const store = (await import("/components/floating-window/window-store.ts")).useWindowStore;
  store.getState().open("remote-desktop");
});
const closeSheet = (page) => page.evaluate(async () => {
  (await import("/components/remote-desktop/use-remote-desktop-mobile-open-state.ts")).useRemoteDesktopMobileOpenState.getState().close();
});
// The rail's entry, not the open window's chip on the window strip (same label, `data-chip`).
const railButton = (page) => page.locator('button[aria-label="Remote Desktop"]:not([data-chip])');
async function waitFor(fn, ms = 5000) {
  const end = Date.now() + ms;
  for (;;) { if (await fn()) return true; if (Date.now() > end) return false; await new Promise((r) => setTimeout(r, 100)); }
}

try {
  // ---- a foldable opened flat ------------------------------------------------------------------
  {
    const { context, page } = await newPage({ width: 1800, height: 2100, touch: true });
    try {
      await railButton(page).waitFor({ timeout: 20000 });
      await railButton(page).click();
      await sheet(page).locator('[data-testid="remote-desktop-warning-gate"]').waitFor({ timeout: 15000 });
      assert.equal(await rdWindows(page), 0, "no floating window on a touch device");
      await shot(page, "ppm-unfolded-1800x2100-opens-sheet");
      pass("unfolded touch device: the rail opens the full-screen sheet, not a floating window");

      await sheet(page).evaluate((el) => { el.dataset.e2eMark = "same"; });
      await page.setViewportSize({ width: 412, height: 915 });
      await page.waitForTimeout(400);
      assert.equal(await page.locator('[data-testid="remote-desktop-mobile-sheet"][data-e2e-mark="same"]').count(), 1, "the same sheet after the fold");
      await shot(page, "ppm-folded-412x915-same-sheet");
      await page.setViewportSize({ width: 1800, height: 2100 });
      await page.waitForTimeout(400);
      assert.equal(await page.locator('[data-testid="remote-desktop-mobile-sheet"][data-e2e-mark="same"]').count(), 1, "the same sheet after unfolding again");
      pass("folding and unfolding keep the same sheet mounted");

      // A window that comes back (restored, or opened by anything else) while the sheet is open.
      await openRdWindowFromStore(page);
      assert.ok(await waitFor(async () => (await rdWindows(page)) === 0), "the window closes itself while the sheet is open");
      pass("a Remote Desktop window appearing while the sheet is open closes itself without connecting");

      // A window saved from before the fix: the rail still takes a touch device to the sheet.
      await closeSheet(page);
      await sheet(page).waitFor({ state: "detached", timeout: 5000 });
      await openRdWindowFromStore(page);
      assert.ok(await waitFor(async () => (await rdWindows(page)) === 1), "a saved window is there");
      await railButton(page).click();
      await sheet(page).waitFor({ timeout: 10000 });
      assert.ok(await waitFor(async () => (await rdWindows(page)) === 0), "the saved window is closed");
      pass("a saved Remote Desktop window is closed and the sheet opens instead");
    } finally {
      await context.close();
    }
  }

  // ---- a desktop with a mouse -----------------------------------------------------------------
  {
    const { context, page } = await newPage({ width: 1800, height: 2100, touch: false });
    try {
      await railButton(page).waitFor({ timeout: 20000 });
      await railButton(page).click();
      assert.ok(await waitFor(async () => (await rdWindows(page)) === 1, 10000), "a floating window opens");
      await page.locator('[data-window-kind="remote-desktop"] [data-testid="remote-desktop-warning-gate"]').waitFor({ timeout: 15000 });
      assert.equal(await sheet(page).count(), 0, "no sheet with a mouse");
      await shot(page, "ppm-desktop-mouse-1800x2100-opens-window");
      pass("desktop with a mouse: the rail still opens a floating window");
    } finally {
      await context.close();
    }
  }
} catch (error) {
  console.error("FAIL", error);
  process.exitCode = 1;
} finally {
  if (diagnostics.length) console.log(`diagnostics:\n  ${diagnostics.join("\n  ")}`);
  console.log(`${results.length} checks passed; screenshots in ${harness.artifacts}`);
  await harness.browser.close();
  await harness.cleanup();
  console.log(`stopped scratch servers: api pid ${harness.pids().api}, web pid ${harness.pids().web}`);
}
