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
        const moreBox = await page.locator('[data-testid="console-host-more"]').boundingBox();
        assert.ok(closeBox.x > moreBox.x, "the X is the rightmost control");
        assert.equal(Math.round((await page.locator('[data-testid="console-host-more"]').boundingBox()).height), 22, "… height on a phone");
        await shot(page, "phone-service-page-390");
        await close.click();
        await page.locator('[data-testid="remote-desktop-mobile-sheet"]').waitFor({ state: "detached", timeout: 5000 });
        pass("phone: the service's page fills the sheet; PPM's strip closes it; icon buttons 22px");

        await setMode("on-no-direct");
        await openSheet();
        await page.locator('[data-testid="remote-desktop-mobile-sheet"] [data-testid="console-host-container"][data-path="blocked"]').waitFor({ timeout: 10000 });
        await shot(page, "phone-blocked-390");
        assert.equal(await page.locator('[data-testid="console-host-more"]').count(), 0, "no … menu before a session can open");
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
    const openWindow = () => page.evaluate(async () => {
      const store = (await import("/components/floating-window/window-store.ts")).useWindowStore;
      for (const w of Object.values(store.getState().windows)) if (w.kind === "remote-desktop") store.getState().close(w.id);
      await new Promise((r) => setTimeout(r, 100));
      store.getState().open("remote-desktop");
    });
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
      // A look-alike from the PPM page itself (not the frame) writes nothing.
      await page.evaluate(() => window.postMessage({ type: "ppm-file-drop", files: [new File(["x"], "forged.txt")] }, "*"));
      await page.waitForTimeout(500);
      assert.equal((await (await fetch(`${harness.api}/__ch-test/downloads`)).json()).length, 1, "a forged drop writes nothing");
      pass("a file dropped in the service's page lands in Downloads (Vietnamese name kept); a look-alike from elsewhere is ignored");

      await inFrame.evaluate(() => parent.postMessage({ type: "ppm-file-pull" }, "*"));
      const copied = page.locator('[data-testid="console-host-copied-files"]');
      await copied.waitFor({ timeout: 5000 });
      await copied.getByText(/Only Windows machines are supported|Nothing copied/).waitFor({ timeout: 10000 });
      await shot(page, "window-copied-files-1440");
      await page.keyboard.press("Escape");
      pass("fetch copied files opens PPM's list (this Linux run has no clipboard file list)");

      const more = page.locator('[data-testid="console-host-more"]');
      assert.equal(Math.round((await more.boundingBox()).height), 24, "… button height");
      await more.click();
      await page.locator('[data-testid="console-host-restart"]').click();
      const notes = page.locator('[data-testid="console-host-restart-notes"]');
      await notes.waitFor({ timeout: 5000 });
      assert.ok((await notes.textContent()).includes("stays off until someone signs in"));
      await shot(page, "window-restart-confirm-1440");
      await page.getByRole("button", { name: "Cancel" }).click();
      pass("… → Restart asks first and says PPM stays off until someone signs in");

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
