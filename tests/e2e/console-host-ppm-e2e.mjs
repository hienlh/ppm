import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { join } from "node:path";
import { createHtmlPreviewHarness } from "./fixtures/html-preview-harness.mjs";

// PPM's side of the Console Host in a real Chromium, against a stand-in service in the fixture
// process (tests/e2e/fixtures/console-host-ppm-server.ts: isolated PPM_HOME and home, random
// ports, PPM authentication on with a throwaway token):
//   - Settings → Remote Desktop, at 1440 and 390: not installed, then running; Switch off asks
//     first and reaches the service once; the pane's own buttons are at the rule-3 heights.
//   - The desktop Remote Desktop window picks its way in: the old viewer while the service is
//     absent, the service's framed page once it says ready (and is told the box size), and a
//     plain explanation when the service is on but neither of its paths can be used from here.
//   - /ws/console-host-relay through the real server: refused without the token, bytes echoed
//     unchanged by the stand-in service, a text frame refused, no service closes with 4404.
//   - Every opening is counted, the old path as a fallback.
//   - Nothing of PPM's is painted over the service's frame, wherever the window sits (top right,
//     top left, under a newer window) and in the phone sheet: every probed point lands on the
//     frame, no ancestor is faded, filtered or transformed beyond a move, and the stand-in page's
//     own visibility observer reports it visible. The BETA ribbon stays on screen on desktop (it
//     sits over the nav rail) and is hidden in the phone sheet, which it would otherwise cover.
//   - Toasts are never hidden wholesale: a real toast moves to a corner clear of a window low on
//     the left, and with the window maximized (no clear corner) it is hidden on its own and said
//     on PPM's strip. A tooltip over the frame is hidden; lifting the page's mark makes the
//     observer report the frame covered, so the check can fail.
// Run in the capped image (tests/e2e/docker/Dockerfile), e.g.
//   docker run --rm --cpus=4 --memory=6g --ulimit core=0 -v <repo>:/app:ro -v ppm-e2e-nm:/app/node_modules \
//     -v <out>:/out -w /app -e PPM_HTML_PREVIEW_ARTIFACTS=/out ppm-e2e-chromium:latest \
//     sh -c 'bun install --frozen-lockfile && node tests/e2e/console-host-ppm-e2e.mjs'
// The phone's Remote Desktop screen is not in this script: it opens the shared viewer's own
// screen, which is wrapped by the same box when the viewer package is merged.

const TOKEN = randomBytes(24).toString("hex");
process.env.PPM_CH_TEST_TOKEN = TOKEN;
const VIEWPORTS = [
  { width: 1440, height: 900, mobile: false },
  { width: 390, height: 844, mobile: true },
];

const harness = await createHtmlPreviewHarness({ serverScript: "tests/e2e/fixtures/console-host-ppm-server.ts" });
const apiPort = new URL(harness.api).port;
console.log(`scratch servers: api pid ${harness.pids().api}, web pid ${harness.pids().web}`);
const results = [], diagnostics = [];
const auth = { Authorization: `Bearer ${TOKEN}` };
const setMode = async (mode) => {
  const r = await fetch(`${harness.api}/__ch-test/mode`, { method: "POST", body: JSON.stringify({ mode }) });
  assert.ok(r.ok, `mode ${mode}: ${r.status}`);
  return r.json();
};
const counts = async () => (await fetch(`${harness.api}/__ch-test/counts`)).json();
const overview = async () => (await (await fetch(`${harness.api}/api/console-host/status`, { headers: auth })).json()).data;

async function newPage({ width, height, mobile }) {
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
  const page = await context.newPage();
  page.on("pageerror", (e) => diagnostics.push(`${width}px pageerror ${e.message}`));
  await page.goto(harness.web);
  await page.waitForFunction(async () => !!(await import("/stores/panel-store.ts")).usePanelStore);
  const later = page.getByRole("complementary", { name: "PPM guided tour" }).getByRole("button", { name: "Maybe later" });
  try { await later.click({ timeout: 3000 }); } catch { /* not shown */ }
  return { context, page };
}

const shot = (page, name) => page.screenshot({ path: join(harness.artifacts, `${name}.png`) });

// What Chromium needs to call a cross-origin frame visible: nothing of the embedding page painted
// over any part of it, and no ancestor with opacity below 1, a filter, or a transform other than a move.
const frameState = (page) => page.evaluate(() => {
  const frame = document.querySelector('[data-testid="console-host-frame"]');
  const r = frame.getBoundingClientRect();
  const points = [[r.left + 2, r.top + 2], [r.right - 3, r.top + 2], [r.left + 2, r.bottom - 3], [r.right - 3, r.bottom - 3], [r.left + r.width / 2, r.top + r.height / 2]];
  const covered = [];
  for (const [x, y] of points) {
    const hit = document.elementFromPoint(x, y);
    if (hit !== frame) covered.push(`${Math.round(x)},${Math.round(y)}: ${hit?.tagName} ${String(hit?.className).slice(0, 60)}`);
  }
  const ancestors = [];
  for (let el = frame; el; el = el.parentElement) {
    const cs = getComputedStyle(el);
    const name = `${el.tagName}${el.dataset.testid ? `[${el.dataset.testid}]` : ""}`;
    if (cs.opacity !== "1") ancestors.push(`${name} opacity ${cs.opacity}`);
    if (cs.filter !== "none") ancestors.push(`${name} filter ${cs.filter}`);
    if (cs.transform !== "none") {
      const m = new DOMMatrixReadOnly(cs.transform);
      if (!(m.is2D && m.a === 1 && m.b === 0 && m.c === 0 && m.d === 1)) ancestors.push(`${name} transform ${cs.transform}`);
    }
  }
  return {
    covered, ancestors,
    marked: document.documentElement.hasAttribute("data-console-host-frame"),
    ribbon: [...document.querySelectorAll("[data-ppm-floating-chrome]")].map((e) => ({ text: e.textContent.trim(), display: getComputedStyle(e).display })),
  };
});
const frameSays = (page, text) => page.frameLocator('[data-testid="console-host-frame"]').locator("#visible", { hasText: new RegExp(`^${text}$`) }).waitFor({ timeout: 5000 });
async function assertFrameClear(page, where, { phone }) {
  const s = await frameState(page);
  assert.deepEqual(s.covered, [], `${where}: points over the frame`);
  assert.deepEqual(s.ancestors, [], `${where}: ancestors of the frame`);
  assert.equal(s.marked, true, `${where}: page marked while the frame is shown`);
  const ribbon = s.ribbon.find((r) => r.text === "BETA");
  assert.ok(ribbon, `${where}: the BETA ribbon is in the page`);
  if (phone) assert.ok(s.ribbon.every((r) => r.display === "none"), `${where}: ribbon and badge hidden over the sheet ${JSON.stringify(s.ribbon)}`);
  else assert.notEqual(ribbon.display, "none", `${where}: the BETA ribbon stays on screen on desktop`);
  await frameSays(page, "visible yes");
}
// A toast through the app's own sonner: the module URL Vite gave PPM's code, so it is the same
// instance the app's <Toaster> renders.
const appToast = (page, title, description) => page.evaluate(async ({ title, description }) => {
  const src = await (await fetch("/components/console-host/console-host-file-actions.ts")).text();
  const url = src.match(/from\s*["']([^"']*\/sonner(?:\.js)?(?:\?[^"']*)?)["']/)[1];
  (await import(url)).toast.success(title, { description, duration: 20000 });
}, { title, description });
const toastState = (page, title) => page.evaluate((title) => {
  const t = [...document.querySelectorAll("[data-sonner-toast]")].find((e) => e.textContent.includes(title));
  if (!t) return null;
  const f = document.querySelector('[data-testid="console-host-frame"]').getBoundingClientRect();
  const r = t.getBoundingClientRect();
  const toaster = t.closest("[data-sonner-toaster]");
  return {
    visibility: getComputedStyle(t).visibility,
    marked: t.hasAttribute("data-over-console-host"),
    overFrame: r.left < f.right && f.left < r.right && r.top < f.bottom && f.top < r.bottom,
    position: `${toaster?.getAttribute("data-y-position")}-${toaster?.getAttribute("data-x-position")}`,
  };
}, title);
const dismissToasts = (page) => page.evaluate(async () => {
  const src = await (await fetch("/components/console-host/console-host-file-actions.ts")).text();
  const url = src.match(/from\s*["']([^"']*\/sonner(?:\.js)?(?:\?[^"']*)?)["']/)[1];
  (await import(url)).toast.dismiss();
});
const ribbonShown = async (page) => (await frameStateless(page)).every((r) => r.display !== "none");
const frameStateless = (page) => page.evaluate(() => [...document.querySelectorAll("[data-ppm-floating-chrome]")]
  .filter((e) => e.textContent.trim() === "BETA").map((e) => ({ display: getComputedStyle(e).display, marked: document.documentElement.hasAttribute("data-console-host-frame") })));

try {
  for (const vp of VIEWPORTS) {
    const { width, mobile } = vp;
    const pass = (name) => { results.push(`${width}px ${name}`); console.log(`PASS ${width}px ${name}`); };
    await setMode("absent");
    const { context, page } = await newPage(vp);
    try {
      const openSettings = () => page.evaluate(async () => (await import("/components/settings/open-settings.ts")).openSettings("remote-desktop"));
      const section = page.locator('[data-testid="console-host-settings"]:visible');

      await openSettings();
      await section.waitFor({ timeout: 20000 });
      await page.locator('[data-testid="console-host-service-state"]:visible').getByText("Not installed or switched off").waitFor({ timeout: 10000 });
      assert.equal(await section.getByRole("button").count(), 0, "no buttons while the service is absent");
      assert.ok((await section.textContent()).includes(".\\install.ps1"));
      await shot(page, `settings-not-installed-${width}`);
      pass("Settings: not installed, administrator commands only");

      await setMode("on-direct");
      await page.reload();
      await page.waitForFunction(async () => !!(await import("/components/settings/open-settings.ts")).openSettings);
      await openSettings();
      await page.locator('[data-testid="console-host-service-state"]:visible').getByText("Running").waitFor({ timeout: 20000 });
      const text = await section.textContent();
      assert.ok(text.includes("core 1.0.0-test · viewer 1.0.0-test"), text);
      assert.ok(text.includes("Test, stops working"), text);
      assert.ok(text.includes("Allowed"), text);
      await shot(page, `settings-running-${width}`);
      pass("Settings: running, versions, test mode, relay allowed");

      // Our own buttons, against docs/design-guidelines.md rule 3.
      const want = mobile ? 26 : 28;
      const switchOff = section.getByRole("button", { name: "Switch off" });
      assert.equal(Math.round((await switchOff.boundingBox()).height), want, "Switch off height");
      assert.equal(Math.round((await section.getByRole("button", { name: "Restart machine" }).boundingBox()).height), want, "Restart machine height");
      const offBefore = (await counts()).off;
      await switchOff.click();
      assert.equal((await counts()).off, offBefore, "nothing sent before the confirmation");
      await section.getByText("Switch it off now?").waitFor();
      for (const name of ["Switch off", "Cancel"]) {
        assert.equal(Math.round((await section.getByRole("button", { name }).boundingBox()).height), want, `${name} height`);
      }
      await shot(page, `settings-switch-off-confirm-${width}`);
      await section.getByRole("button", { name: "Switch off" }).click();
      for (let i = 0; i < 40 && (await counts()).off < offBefore + 1; i++) await page.waitForTimeout(100);
      await page.waitForTimeout(300);
      assert.equal((await counts()).off, offBefore + 1, "off reached the service once");
      pass(`Switch off asks first, then reaches the service once; buttons ${want}px`);

      if (mobile) {
        // The phone's Remote Desktop sheet sits in the same box as the desktop window.
        const openSheet = () => page.evaluate(async () => {
          const s = (await import("/components/remote-desktop/use-remote-desktop-mobile-open-state.ts")).useRemoteDesktopMobileOpenState;
          s.getState().close();
          await new Promise((r) => setTimeout(r, 100));
          s.getState().open();
        });
        // A fresh page, so the Switch off toast above does not cover PPM's strip in the pictures.
        await page.reload();
        await page.waitForFunction(async () => !!(await import("/stores/panel-store.ts")).usePanelStore);
        await setMode("absent");
        await openSheet();
        await page.locator('[data-testid="remote-desktop-mobile-sheet"] [data-testid="remote-desktop-warning-gate"]').waitFor({ timeout: 15000 });
        await shot(page, "phone-old-path-390");
        pass("phone: service absent, the old viewer opens in the sheet");

        await setMode("on-direct");
        await openSheet();
        await page.locator('[data-testid="remote-desktop-mobile-sheet"] [data-testid="console-host-container"][data-path="direct"]').waitFor({ timeout: 10000 });
        await page.frameLocator('[data-testid="console-host-frame"]').getByText(/^box \d+ x \d+$/).waitFor({ timeout: 10000 });
        const close = page.locator('[data-testid="console-host-close"]');
        assert.equal(Math.round((await close.boundingBox()).height), 22, "close button height on a phone");
        // The app's BETA ribbon owns the top-right 40px square on a phone (app.tsx); the X stays right of everything else, clear of it.
        const closeBox = await close.boundingBox();
        assert.ok(closeBox.x + closeBox.width <= width - 40, `close button clear of the BETA ribbon (right edge ${Math.round(closeBox.x + closeBox.width)})`);
        for (const id of ["console-host-copied", "console-host-restart"]) {
          const b = await page.locator(`[data-testid="${id}"]`).boundingBox();
          assert.ok(closeBox.x > b.x, `the X is right of ${id}`);
          assert.equal(Math.round(b.height), 22, `${id} height on a phone`);
        }
        await page.waitForTimeout(600); // the sheet's slide-in has finished
        await assertFrameClear(page, "phone sheet", { phone: true });
        await shot(page, "phone-service-page-390");
        // The sheet fills the screen, so a toast has no clear corner: hidden on its own, said on the strip.
        await appToast(page, "Chat finished in ppm", "the reply is ready");
        await page.locator('[data-testid="console-host-bar-note"]', { hasText: "Chat finished in ppm" }).waitFor({ timeout: 5000 });
        const phoneToast = await toastState(page, "Chat finished in ppm");
        assert.ok(phoneToast && phoneToast.marked && phoneToast.visibility === "hidden", `phone toast hidden on its own ${JSON.stringify(phoneToast)}`);
        await assertFrameClear(page, "phone sheet with a toast", { phone: true });
        await shot(page, "phone-toast-on-strip-390");
        await dismissToasts(page);
        await close.click();
        await page.locator('[data-testid="remote-desktop-mobile-sheet"]').waitFor({ state: "detached", timeout: 5000 });
        const back = await frameStateless(page);
        assert.ok(back.length === 1 && back[0].display !== "none" && !back[0].marked, `the ribbon is back once the frame is gone ${JSON.stringify(back)}`);
        pass("phone: the service's page fills the sheet, nothing of PPM's over it (BETA ribbon hidden while shown, back after; a toast hidden and said on the strip); PPM's strip closes it; icon buttons 22px");

        await setMode("on-no-direct");
        await openSheet();
        await page.locator('[data-testid="remote-desktop-mobile-sheet"] [data-testid="console-host-container"][data-path="blocked"]').waitFor({ timeout: 10000 });
        await shot(page, "phone-blocked-390");
        assert.equal(await page.locator('[data-testid="console-host-restart"]').count(), 0, "no restart button before a session can open");
        assert.ok(await ribbonShown(page), "no frame, so the ribbon stays");
        await page.locator('[data-testid="console-host-close"]').click();
        await page.locator('[data-testid="remote-desktop-mobile-sheet"]').waitFor({ state: "detached", timeout: 5000 });
        pass("phone: service on but no way in from this page, explained in the sheet, which still closes");
      }
    } finally {
      await context.close();
    }
  }

  // ---- The desktop Remote Desktop window ----------------------------------------------------
  {
    const pass = (name) => { results.push(`1440px ${name}`); console.log(`PASS 1440px ${name}`); };
    const { context, page } = await newPage(VIEWPORTS[0]);
    // `corner`: "top-right" / "top-left" / "bottom-left" places the window there; otherwise the store's own cascade.
    const openWindow = (corner) => page.evaluate(async (corner) => {
      const store = (await import("/components/floating-window/window-store.ts")).useWindowStore;
      for (const w of Object.values(store.getState().windows)) store.getState().close(w.id);
      await new Promise((r) => setTimeout(r, 100));
      const { bounds } = store.getState();
      const w = 760, h = 520;
      const rect = corner === "top-right" ? { x: bounds.w - w, y: 0, w, h }
        : corner === "top-left" ? { x: 0, y: 0, w, h }
        : corner === "bottom-left" ? { x: 0, y: bounds.h - h, w, h } : undefined;
      store.getState().open("remote-desktop", undefined, rect);
      return { bounds, rect };
    }, corner);
    try {
      await setMode("absent");
      await openWindow();
      await page.locator('[data-testid="remote-desktop-warning-gate"]').waitFor({ timeout: 20000 });
      assert.equal(await page.locator('[data-testid="console-host-frame"]').count(), 0);
      await shot(page, "window-old-path-1440");
      pass("service absent: the old viewer opens");

      await setMode("on-direct");
      await openWindow();
      const box = page.locator('[data-testid="console-host-container"][data-path="direct"]');
      await box.waitFor({ timeout: 10000 });
      const frame = page.frameLocator('[data-testid="console-host-frame"]');
      await frame.getByText(/^box \d+ x \d+$/).waitFor({ timeout: 10000 });
      const told = await frame.locator("#fit").textContent();
      const rect = await box.boundingBox();
      assert.equal(told, `box ${Math.round(rect.width)} x ${Math.round(rect.height)}`, "the frame is told the box size");
      assert.equal(await page.locator('[data-testid="remote-desktop-warning-gate"]').count(), 0);
      await shot(page, "window-service-page-1440");
      pass(`service on and reachable: its page is shown in the box and told its size (${told})`);

      // ---- Nothing of PPM's over the frame, wherever the window is ---------------------------
      const win = page.locator('[data-window-kind="remote-desktop"]');
      for (const corner of ["top-right", "top-left"]) {
        const { bounds } = await openWindow(corner);
        await page.frameLocator('[data-testid="console-host-frame"]').getByText(/^box \d+ x \d+$/).waitFor({ timeout: 10000 });
        await page.waitForTimeout(400); // the window's move transition has finished
        const at = await win.boundingBox();
        const layer = await page.evaluate(() => document.querySelector('[data-window-kind="remote-desktop"]').offsetParent.getBoundingClientRect().toJSON());
        if (corner === "top-right") assert.ok(Math.abs(at.x + at.width - (layer.x + bounds.w)) <= 1 && Math.abs(at.y - layer.y) <= 1, `window at the top right ${JSON.stringify(at)}`);
        else assert.ok(Math.abs(at.x - layer.x) <= 1 && Math.abs(at.y - layer.y) <= 1, `window at the top left ${JSON.stringify(at)}`);
        await assertFrameClear(page, `window ${corner}`, { phone: false });
        await shot(page, `window-service-page-${corner}-1440`);
        pass(`window ${corner} (${Math.round(at.x)},${Math.round(at.y)}): every probed point lands on the frame, no ancestor faded/filtered/scaled, BETA ribbon on screen, the frame reports itself visible`);
      }

      // A newer window over the same place stays behind Remote Desktop while its frame is shown.
      await page.evaluate(async () => {
        const store = (await import("/components/floating-window/window-store.ts")).useWindowStore;
        const rd = Object.values(store.getState().windows).find((w) => w.kind === "remote-desktop");
        store.getState().open("settings", undefined, { ...rd.rect, x: rd.rect.x + 40, y: rd.rect.y + 40 });
      });
      await page.locator('[data-window-kind="settings"]').waitFor({ timeout: 10000 });
      await page.waitForTimeout(300);
      await assertFrameClear(page, "under a newer window", { phone: false });
      await shot(page, "window-over-newer-window-1440");
      pass("a newer window opened over it stays behind Remote Desktop while the frame is shown");

      // ---- Toasts move clear of the frame; only one with nowhere to go is hidden -------------
      await openWindow("bottom-left");
      await page.frameLocator('[data-testid="console-host-frame"]').getByText(/^box \d+ x \d+$/).waitFor({ timeout: 10000 });
      await page.waitForTimeout(400);
      await appToast(page, "Chat finished in ppm", "the reply is ready");
      let t = null;
      for (let i = 0; i < 40 && !(t && t.visibility === "visible" && !t.overFrame); i++) { await page.waitForTimeout(100); t = await toastState(page, "Chat finished in ppm"); }
      assert.ok(t && t.visibility === "visible" && !t.marked && !t.overFrame && t.position !== "bottom-left", `toast moved clear and shown ${JSON.stringify(t)}`);
      await assertFrameClear(page, "window low on the left, toast shown", { phone: false });
      await page.waitForTimeout(700); // the toast's slide-in has finished, for the picture
      await shot(page, "window-toast-moved-1440");
      pass(`a toast moves to ${t.position} clear of a window low on the left, and is shown; the frame stays visible`);

      await dismissToasts(page);
      await page.evaluate(async () => {
        const store = (await import("/components/floating-window/window-store.ts")).useWindowStore;
        const rd = Object.values(store.getState().windows).find((w) => w.kind === "remote-desktop");
        store.getState().setState(rd.id, "maximized");
      });
      await page.waitForTimeout(500);
      await appToast(page, "Upload failed", "disk full");
      await page.locator('[data-testid="console-host-bar-note"]', { hasText: "Upload failed: disk full" }).waitFor({ timeout: 5000 });
      t = await toastState(page, "Upload failed");
      assert.ok(t && t.marked && t.visibility === "hidden", `with no clear corner the toast is hidden on its own ${JSON.stringify(t)}`);
      await assertFrameClear(page, "maximized, toast hidden", { phone: false });
      await shot(page, "window-maximized-toast-on-strip-1440");
      pass("maximized (no clear corner): the toast is hidden on its own and said on PPM's strip; the frame stays visible");

      // A tooltip that lands on the frame is hidden; lift the page's mark and the frame is covered.
      await page.evaluate(() => {
        const f = document.querySelector('[data-testid="console-host-frame"]').getBoundingClientRect();
        const wrap = document.createElement("div");
        wrap.setAttribute("data-radix-popper-content-wrapper", "");
        wrap.className = "e2e-overlay-probe";
        Object.assign(wrap.style, { position: "fixed", left: `${f.left + 40}px`, top: `${f.top + 40}px`, zIndex: "60" });
        wrap.innerHTML = '<div data-slot="tooltip-content" style="background:#f00;color:#fff;padding:8px 12px">a tooltip over the frame</div>';
        document.body.appendChild(wrap);
      });
      await page.waitForFunction(() => document.querySelector(".e2e-overlay-probe")?.hasAttribute("data-over-console-host"));
      assert.equal(await page.evaluate(() => getComputedStyle(document.querySelector(".e2e-overlay-probe")).visibility), "hidden");
      await frameSays(page, "visible yes");
      await page.evaluate(() => document.documentElement.removeAttribute("data-console-host-frame"));
      await frameSays(page, "visible no");
      assert.ok((await frameState(page)).covered.length > 0, "without the mark the tooltip covers the frame");
      await shot(page, "window-control-covered-1440");
      await page.evaluate(() => {
        document.documentElement.setAttribute("data-console-host-frame", "");
        for (const d of document.querySelectorAll(".e2e-overlay-probe")) d.remove();
      });
      await frameSays(page, "visible yes");
      await dismissToasts(page);
      pass("a tooltip over the frame is hidden; control: lift the page's mark and the frame reports itself covered");

      await page.evaluate(async () => {
        const store = (await import("/components/floating-window/window-store.ts")).useWindowStore;
        for (const w of Object.values(store.getState().windows)) store.getState().close(w.id);
      });
      await page.locator('[data-testid="console-host-frame"]').waitFor({ state: "detached", timeout: 5000 });
      assert.ok(await ribbonShown(page), "the ribbon is still there once the frame is gone");
      assert.equal(await page.evaluate(() => document.documentElement.hasAttribute("data-console-host-frame")), false, "mark lifted once the window closes");
      pass("closing the window lifts the page's mark");

      await setMode("on-no-direct");
      await openWindow();
      await page.locator('[data-testid="console-host-container"][data-path="blocked"]').waitFor({ timeout: 10000 });
      const why = await page.locator('[data-testid="console-host-blocked"]').textContent();
      assert.ok(why.includes("changes every time PPM starts"), why);
      assert.equal(await page.locator('[data-testid="remote-desktop-warning-gate"]').count(), 0, "never the old viewer while the service is on");
      const retry = page.getByRole("button", { name: "Try again" });
      assert.equal(Math.round((await retry.boundingBox()).height), 28, "Try again height");
      await shot(page, "window-blocked-1440");
      pass("service on, no Tailscale, address not stable: explained, never the old viewer");

      // ---- The relay socket, from the page, through the real server ---------------------------
      await setMode("on-direct");
      const relay = await page.evaluate(async ({ port, token }) => {
        const open = (q) => new Promise((resolve) => {
          const ws = new WebSocket(`ws://127.0.0.1:${port}/ws/console-host-relay${q}`);
          ws.binaryType = "arraybuffer";
          const got = [];
          ws.onmessage = (e) => got.push(new Uint8Array(e.data));
          ws.onopen = () => resolve({ ws, got, opened: true, closed: new Promise((r) => { ws.onclose = (e) => r(e.code); }) });
          ws.onerror = () => resolve({ opened: false });
        });
        const noToken = await open("");
        const ok = await open(`?token=${token}`);
        const big = crypto.getRandomValues(new Uint8Array(60000));
        const frames = [new Uint8Array([0x01, 0x7b, 0x7d]), new Uint8Array([0x10]), new Uint8Array(4 * 60000)];
        for (let i = 0; i < 4; i++) frames[2].set(big, i * 60000);
        for (const f of frames) ok.ws.send(f);
        for (let i = 0; i < 100 && ok.got.length < frames.length; i++) await new Promise((r) => setTimeout(r, 50));
        const same = ok.got.length === frames.length && frames.every((f, i) => f.length === ok.got[i].length && f.every((b, j) => b === ok.got[i][j]));
        ok.ws.send("not a frame");
        const textClose = await ok.closed;
        return { noTokenOpened: noToken.opened, same, echoed: ok.got.map((g) => g.length), textClose };
      }, { port: apiPort, token: TOKEN });
      assert.equal(relay.noTokenOpened, false, "no token, no relay");
      assert.equal(relay.same, true, `echo ${JSON.stringify(relay.echoed)}`);
      assert.equal(relay.textClose, 1003, "a text frame ends the relay");
      pass(`relay: refused without the token; ${relay.echoed.join(" + ")} bytes echoed unchanged; text frame closes 1003`);

      await setMode("absent");
      const gone = await page.evaluate(async ({ port, token }) => new Promise((resolve) => {
        const ws = new WebSocket(`ws://127.0.0.1:${port}/ws/console-host-relay?token=${token}`);
        ws.onclose = (e) => resolve(e.code);
      }), { port: apiPort, token: TOKEN });
      assert.equal(gone, 4404, "no service: 4404");
      const c = await counts();
      pass(`relay: no service closes 4404 (stand-in saw ${c.relayConnections} relay connection(s), ${c.relayRecords} record(s))`);

      // ---- Files and restart, PPM's side, while the service's page is framed ------------------
      await setMode("on-direct");
      await openWindow();
      await page.locator('[data-testid="console-host-container"][data-path="direct"]').waitFor({ timeout: 10000 });
      const bar = page.locator('[data-testid="console-host-bar"]');
      assert.equal(await bar.textContent().then((t) => t.includes("Over Tailscale")), true, "the bar names the path");
      const frameHandle = await page.locator('[data-testid="console-host-frame"]').elementHandle();
      const inFrame = await frameHandle.contentFrame();
      await inFrame.evaluate(() => parent.postMessage({ type: "ppm-file-drop", files: [new File(["sent through PPM"], "báo cáo.txt")] }, "*"));
      let landed = [];
      for (let i = 0; i < 50 && landed.length === 0; i++) { landed = await (await fetch(`${harness.api}/__ch-test/downloads`)).json(); if (!landed.length) await page.waitForTimeout(100); }
      assert.deepEqual(landed, [{ name: "báo cáo.txt", text: "sent through PPM" }]);
      await page.locator('[data-testid="console-host-bar-note"]', { hasText: "Saved in Downloads" }).waitFor({ timeout: 5000 });
      assert.equal(await page.locator("[data-sonner-toast]").count(), 0, "no toast while the frame is shown");
      // A look-alike from the PPM page itself (not the frame) writes nothing.
      await page.evaluate(() => window.postMessage({ type: "ppm-file-drop", files: [new File(["x"], "forged.txt")] }, "*"));
      await page.waitForTimeout(500);
      assert.equal((await (await fetch(`${harness.api}/__ch-test/downloads`)).json()).length, 1, "a forged drop writes nothing");
      await shot(page, "window-file-note-1440");
      pass("a file dropped in the service's page lands in Downloads (Vietnamese name kept), said on PPM's strip; a look-alike from elsewhere is ignored");

      await inFrame.evaluate(() => parent.postMessage({ type: "ppm-file-pull" }, "*"));
      const copied = page.locator('[data-testid="console-host-copied-files"]');
      await copied.waitFor({ timeout: 5000 });
      await copied.getByText(/Only Windows machines are supported|Nothing copied/).waitFor({ timeout: 10000 });
      await shot(page, "window-copied-files-1440");
      await page.keyboard.press("Escape");
      pass("fetch copied files opens PPM's list (this Linux run has no clipboard file list)");

      const restartButton = page.locator('[data-testid="console-host-restart"]');
      assert.equal(Math.round((await restartButton.boundingBox()).height), 24, "restart button height");
      assert.equal(Math.round((await page.locator('[data-testid="console-host-copied"]').boundingBox()).height), 24, "copied files button height");
      await restartButton.click();
      const notes = page.locator('[data-testid="console-host-restart-notes"]');
      await notes.waitFor({ timeout: 5000 });
      assert.ok((await notes.textContent()).includes("stays off until someone signs in"));
      await shot(page, "window-restart-confirm-1440");
      await page.getByRole("button", { name: "Cancel" }).click();
      pass("Restart asks first and says PPM stays off until someone signs in");

      const restartAs = (headers) => fetch(`${harness.api}/api/console-host/restart-machine`, {
        method: "POST", headers: { ...auth, "Content-Type": "application/json", ...headers }, body: JSON.stringify({ confirm: true }),
      }).then((r) => r.status);
      assert.equal(await restartAs({ "X-PPM-AI-Chat": "1", Origin: harness.api }), 403, "from an AI chat");
      assert.equal(await restartAs({}), 403, "with no page Origin");
      pass("restart is refused from an AI chat and from a script with no page Origin");

      const o = await overview();
      assert.ok(o.paths.counts.legacy >= 1 && o.paths.counts.direct >= 1 && o.paths.counts.blocked >= 1, JSON.stringify(o.paths));
      assert.ok(o.paths.fallbacks >= 1, JSON.stringify(o.paths));
      pass(`openings counted: ${JSON.stringify(o.paths.counts)}, old path needed ${o.paths.fallbacks}`);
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
