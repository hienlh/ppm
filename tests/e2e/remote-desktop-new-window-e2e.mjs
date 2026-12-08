import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { join } from "node:path";
import { createHtmlPreviewHarness } from "./fixtures/html-preview-harness.mjs";

// Remote Desktop's "Open in new window" (ppm/190) in a real Chromium, against PPM's own server and
// the stand-in Console Host service of `fixtures/console-host-ppm-server.ts` (isolated PPM_HOME,
// random ports, authentication on with a throwaway token):
//   - Tailscale path (the service's framed page), desktop 1440: the button sits in PPM's strip at
//     the rule-3 icon height; a click opens a separate window (`?remoteDesktopWindow=1`) that shows
//     the box filling it, without the app around it; the first window drops its frame and says the
//     session is in another window; another PPM tab opening Remote Desktop meanwhile says the same
//     instead of connecting; "Bring it back here" closes the separate window and reconnects here;
//     closing the separate window is noticed by both PPM tabs.
//   - A blocked pop-up keeps the session where it is and says how to allow it.
//   - Relay path (PPM's own viewer through /ws/console-host-relay, page on `ppm.localhost`, which
//     is a secure context on a name a passkey can keep), with a stand-in that holds each
//     connection open: the first window's relay socket is closed before the new window opens
//     one, so the server never sees two at once, and it is not opened again when the first window
//     is shown.
//   - Phone 390: the same button (rule-3 phone height) in the Remote Desktop sheet.
// Screenshots of every step go to $PPM_HTML_PREVIEW_ARTIFACTS.
//   docker run --rm --cpus=4 --memory=6g --ulimit core=0 -v <repo>:/app -v ppm-e2e-nm:/app/node_modules -w /app \
//     -e PPM_HTML_PREVIEW_ARTIFACTS=plans/reports/ppm-190-shots ppm-e2e-chromium:bun-1.4.4 \
//     sh -c 'node tests/e2e/remote-desktop-new-window-e2e.mjs'

const TOKEN = randomBytes(24).toString("hex");
process.env.PPM_CH_TEST_TOKEN = TOKEN;

const harness = await createHtmlPreviewHarness({ serverScript: "tests/e2e/fixtures/console-host-ppm-server.ts" });
const apiPort = new URL(harness.api).port;
const webPort = new URL(harness.web).port;
console.log(`scratch servers: api pid ${harness.pids().api}, web pid ${harness.pids().web}`);
const results = [], diagnostics = [];
const pass = (name) => { results.push(name); console.log(`  [PASS] ${name}`); };
const setMode = async (mode) => {
  const r = await fetch(`${harness.api}/__ch-test/mode`, { method: "POST", body: JSON.stringify({ mode }) });
  assert.ok(r.ok, `mode ${mode}: ${r.status}`);
};
const counts = async () => (await fetch(`${harness.api}/__ch-test/counts`)).json();
const resetRelayMax = () => fetch(`${harness.api}/__ch-test/reset-relay-max`, { method: "POST" });
const shot = (page, name) => page.screenshot({ path: join(harness.artifacts, `${name}.png`) });

async function newContext({ width, height, mobile }) {
  const context = await harness.browser.newContext({ viewport: { width, height }, isMobile: mobile, hasTouch: mobile, ignoreHTTPSErrors: true });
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
  return context;
}

async function openPpm(context, origin) {
  const page = await context.newPage();
  page.on("pageerror", (e) => diagnostics.push(`pageerror ${e.message}`));
  await page.goto(origin);
  await page.waitForFunction(async () => !!(await import("/stores/panel-store.ts")).usePanelStore);
  const later = page.getByRole("complementary", { name: "PPM guided tour" }).getByRole("button", { name: "Maybe later" });
  try { await later.click({ timeout: 3000 }); } catch { /* not shown */ }
  return page;
}

const openWindow = (page) => page.evaluate(async () => {
  const store = (await import("/components/floating-window/window-store.ts")).useWindowStore;
  for (const w of Object.values(store.getState().windows)) store.getState().close(w.id);
  await new Promise((r) => setTimeout(r, 100));
  const { bounds } = store.getState();
  store.getState().open("remote-desktop", undefined, { x: Math.max(0, bounds.w - 900), y: 0, w: 900, h: 600 });
});

const until = async (fn, ms = 10_000) => {
  const end = Date.now() + ms;
  for (;;) {
    const v = await fn().catch(() => null);
    if (v) return v;
    if (Date.now() > end) return null;
    await new Promise((r) => setTimeout(r, 100));
  }
};

const height = async (locator) => Math.round((await locator.boundingBox()).height);

try {
  // ---- Tailscale path, desktop ----------------------------------------------------------------
  console.log("=== Tailscale path, desktop 1440");
  {
    await setMode("on-direct");
    const context = await newContext({ width: 1440, height: 900, mobile: false });
    try {
      const page = await openPpm(context, harness.web);
      await openWindow(page);
      await page.locator('[data-testid="console-host-container"][data-path="direct"]').waitFor({ timeout: 15000 });
      await page.frameLocator('[data-testid="console-host-frame"]').getByText(/^box \d+ x \d+$/).waitFor({ timeout: 10000 });
      const button = page.locator('[data-testid="console-host-open-new-window"]');
      assert.equal(await button.getAttribute("aria-label"), "Open in new window");
      assert.equal(await height(button), 24, "icon button height on desktop (rule 3)");
      await shot(page, "desktop-1440-tailscale-before");
      pass("Tailscale: the button is in PPM's strip, 24px on desktop");

      // A blocked pop-up: nothing moves, and the strip says how to allow it.
      await page.evaluate(() => { window.__realOpen = window.open; window.open = () => null; });
      await button.click();
      await page.getByTestId("console-host-bar-note").getByText(/blocked the new window/).waitFor({ timeout: 3000 });
      assert.equal(await page.locator('[data-testid="console-host-frame"]').count(), 1, "the session stays when the pop-up is blocked");
      await shot(page, "desktop-1440-popup-blocked");
      await page.evaluate(() => { window.open = window.__realOpen; });
      pass("a blocked pop-up keeps the session here and says to allow pop-ups");

      const [popup] = await Promise.all([context.waitForEvent("page"), button.click()]);
      popup.on("pageerror", (e) => diagnostics.push(`popup pageerror ${e.message}`));
      await popup.waitForLoadState();
      assert.match(popup.url(), /[?&]remoteDesktopWindow=1/);
      await popup.locator('[data-testid="remote-desktop-window-app"] [data-testid="console-host-container"][data-path="direct"]').waitFor({ timeout: 15000 });
      await popup.frameLocator('[data-testid="console-host-frame"]').getByText(/^box \d+ x \d+$/).waitFor({ timeout: 10000 });
      assert.equal(await popup.locator('[data-testid="console-host-open-new-window"]').count(), 0, "no second new-window button in the new window");
      assert.equal(await popup.locator('[data-window-kind]').count(), 0, "the new window is only the box, no app windows");
      await page.locator('[data-testid="console-host-container"][data-path="elsewhere"][data-elsewhere="open"]').waitFor({ timeout: 5000 });
      assert.equal(await page.locator('[data-testid="console-host-frame"]').count(), 0, "the first window's frame (its session) is gone");
      await shot(page, "desktop-1440-tailscale-first-window");
      await shot(popup, "desktop-1440-tailscale-new-window");
      pass("Tailscale: the session moves to the new window; the first says it is in another window");

      // Another PPM tab opening Remote Desktop while the separate window holds it does not connect.
      const other = await openPpm(context, harness.web);
      await openWindow(other);
      await other.locator('[data-testid="console-host-container"][data-path="elsewhere"][data-elsewhere="open"]').waitFor({ timeout: 10000 });
      assert.equal(await other.locator('[data-testid="console-host-frame"]').count(), 0);
      await shot(other, "desktop-1440-tailscale-another-tab");
      pass("another PPM tab opening Remote Desktop meanwhile says it is in another window, no frame");

      // Bring it back: the separate window closes, the first window connects again.
      const closed = popup.waitForEvent("close", { timeout: 5000 });
      await page.getByTestId("console-host-bring-back").click();
      await closed;
      await page.locator('[data-testid="console-host-container"][data-path="direct"]').waitFor({ timeout: 10000 });
      await page.frameLocator('[data-testid="console-host-frame"]').getByText(/^box \d+ x \d+$/).waitFor({ timeout: 10000 });
      await other.locator('[data-testid="console-host-container"][data-elsewhere="closed"]').waitFor({ timeout: 5000 });
      assert.equal(await other.locator('[data-testid="console-host-frame"]').count(), 0, "the other tab still does not connect by itself");
      pass("Bring it back here: the new window closes and the session returns to the first window only");

      // Closing the separate window by hand is noticed.
      const [again] = await Promise.all([context.waitForEvent("page"), button.click()]);
      await again.locator('[data-testid="console-host-container"][data-path="direct"]').waitFor({ timeout: 15000 });
      await page.locator('[data-testid="console-host-container"][data-elsewhere="open"]').waitFor({ timeout: 5000 });
      await again.close({ runBeforeUnload: false });
      await page.locator('[data-testid="console-host-container"][data-elsewhere="closed"]').waitFor({ timeout: 5000 });
      assert.equal(await page.getByTestId("console-host-bring-back").textContent(), "Open here");
      await shot(page, "desktop-1440-tailscale-window-closed");
      pass("closing the new window is noticed: the first window offers to open it here");

      // Two separate windows opened by hand (a restored session, a bookmark): the newer wins,
      // the older steps aside instead of both taking the session from each other.
      const older = await context.newPage();
      await older.goto(new URL("/?remoteDesktopWindow=1", harness.web).href);
      await older.locator('[data-testid="console-host-container"][data-path="direct"]').waitFor({ timeout: 15000 });
      const newer = await context.newPage();
      await newer.goto(new URL("/?remoteDesktopWindow=1", harness.web).href);
      await newer.locator('[data-testid="console-host-container"][data-path="direct"]').waitFor({ timeout: 15000 });
      await older.locator('[data-testid="console-host-container"][data-elsewhere="open"]').waitFor({ timeout: 5000 });
      assert.equal(await older.locator('[data-testid="console-host-frame"]').count(), 0, "the older separate window dropped its frame");
      await page.locator('[data-testid="console-host-container"][data-elsewhere="open"]').waitFor({ timeout: 5000 });
      await shot(older, "desktop-1440-older-separate-window");
      pass("a newer separate window takes over; the older one steps aside, and PPM's window follows");
    } finally {
      await context.close();
    }
  }

  // ---- Relay path, desktop --------------------------------------------------------------------
  console.log("=== Relay path, desktop 1440");
  {
    await setMode("on-no-direct");
    await fetch(`${harness.api}/__ch-test/relay-silent`, { method: "POST", body: JSON.stringify({ silent: true }) });
    const context = await newContext({ width: 1440, height: 900, mobile: false });
    try {
      const origin = `http://ppm.localhost:${webPort}`;
      const page = await openPpm(context, origin);
      assert.equal(await page.evaluate(() => window.isSecureContext), true, "ppm.localhost is a secure context");
      const before = await counts();
      await openWindow(page);
      await page.locator('[data-testid="console-host-open-new-window"]').waitFor({ timeout: 15000 });
      assert.ok(await until(async () => (await counts()).relaySocketsOpen === 1), "the relay viewer is connected and stays so");
      await page.waitForTimeout(1500);
      assert.equal((await counts()).relaySocketsOpen, 1, "the first window's connection is held open");
      await shot(page, "desktop-1440-relay-before");
      await resetRelayMax();
      const opened = (await counts()).relaySocketsOpened;

      const [popup] = await Promise.all([context.waitForEvent("page"), page.locator('[data-testid="console-host-open-new-window"]').click()]);
      popup.on("pageerror", (e) => diagnostics.push(`relay popup pageerror ${e.message}`));
      await popup.locator('[data-testid="remote-desktop-window-app"] [data-testid="console-host-bar"]').getByText("Through PPM").waitFor({ timeout: 15000 });
      assert.equal(await popup.locator('[data-testid="console-host-open-new-window"]').count(), 0, "no second new-window button in the new window");
      await page.locator('[data-testid="console-host-container"][data-path="elsewhere"]').waitFor({ timeout: 5000 });
      assert.ok(await until(async () => (await counts()).relaySocketsOpened > opened), "the new window opened its own relay connection");
      // The first window, shown again, must not reconnect and take the session back.
      await page.bringToFront();
      await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
      await page.waitForTimeout(2500);
      const after = await counts();
      assert.equal(after.relaySocketsMax, 1, `never two relay connections at once (max ${after.relaySocketsMax})`);
      assert.equal(after.relaySocketsOpen, 1, "only the new window's connection is open");
      assert.equal(after.relaySocketsOpened, opened + 1, "the first window did not reconnect");
      await shot(page, "desktop-1440-relay-first-window");
      await shot(popup, "desktop-1440-relay-new-window");
      pass("relay: the first window's connection closes before the new window's opens; never two, no reconnect");
    } finally {
      await context.close();
    }
  }

  // ---- Phone --------------------------------------------------------------------------------
  console.log("=== Tailscale path, phone 390");
  {
    await setMode("on-direct");
    const context = await newContext({ width: 390, height: 844, mobile: true });
    try {
      const page = await openPpm(context, harness.web);
      await page.evaluate(async () => {
        const s = (await import("/components/remote-desktop/use-remote-desktop-mobile-open-state.ts")).useRemoteDesktopMobileOpenState;
        s.getState().open();
      });
      const sheet = page.locator('[data-testid="remote-desktop-mobile-sheet"]');
      await sheet.locator('[data-testid="console-host-container"][data-path="direct"]').waitFor({ timeout: 15000 });
      const button = sheet.locator('[data-testid="console-host-open-new-window"]');
      assert.equal(await height(button), 22, "icon button height on a phone (rule 3)");
      await shot(page, "phone-390-before");
      const [popup] = await Promise.all([context.waitForEvent("page"), button.tap()]);
      await popup.locator('[data-testid="console-host-container"][data-path="direct"]').waitFor({ timeout: 15000 });
      await sheet.locator('[data-testid="console-host-container"][data-elsewhere="open"]').waitFor({ timeout: 5000 });
      assert.equal(await sheet.locator('[data-testid="console-host-frame"]').count(), 0);
      await shot(page, "phone-390-first-window");
      await shot(popup, "phone-390-new-window");
      pass("phone: the button is 22px in the sheet; the session moves and the sheet says so");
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
}
