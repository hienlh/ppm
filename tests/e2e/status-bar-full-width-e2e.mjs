// Scratch-server E2E for the status bar's width (ppm/352): it runs under the Assistant's side panel
// to the window's right edge, every panel and the floating-window layer end above it, and a phone
// keeps its own bottom nav. Measures real boxes; screenshots go to <out dir>.
// No OS input, no live data: a scratch PPM_RS_HOME and a copy of the server binary.
// Usage: PORT=<odd> PLAYWRIGHT_MODULE=<index.mjs> CHROME=<chrome.exe> PPM_RS_BINARY=<exe> PPM_RS_WEB=<dist/web> node status-bar-full-width-e2e.mjs <out dir>
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { chmodSync, copyFileSync, mkdirSync, symlinkSync } from "node:fs";
import { join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";

const out = resolve(process.argv[2] ?? assert.fail("out dir"));
const need = (k) => process.env[k] || assert.fail(k + " is not set");
const port = Number(need("PORT"));
assert.ok(port % 2 === 1 && ![3210, 8080, 8081, 8291, 3291, 8451].includes(port), "an odd scratch port");
const { chromium } = await import(need("PLAYWRIGHT_MODULE"));

const home = join(out, "home"), rsHome = join(out, "rust"), bin = join(out, "bin"), project = join(out, "alpha");
for (const d of [home, rsHome, bin, project]) mkdirSync(d, { recursive: true });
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
let browser;
try {
  for (let i = 0; ; i++) {
    if (await fetch(base + "/api/health").then((r) => r.ok, () => false)) break;
    if (i > 300) assert.fail("server did not start");
    await new Promise((r) => setTimeout(r, 100));
  }
  const db = new DatabaseSync(join(rsHome, "ppm-rs.db"));
  const token = Object.values(db.prepare("SELECT token FROM auth").get())[0];
  db.close();
  const call = async (method, path, body) => {
    const r = await fetch(base + path, { method, headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" }, body: body ? JSON.stringify(body) : undefined });
    return [r.status, await r.json().catch(() => null)];
  };
  assert.equal((await call("POST", "/api/projects", { path: project, name: "alpha" }))[0], 201);
  for (const intro of (await call("GET", "/api/feature-intros"))[1]?.data?.pending ?? []) await call("POST", "/api/feature-intros/" + encodeURIComponent(intro.id) + "/answer", { answer: "off" });

  browser = await chromium.launch({ executablePath: need("CHROME"), headless: true });
  const errors = [];
  const newPage = async (width, height) => {
    const ctx = await browser.newContext({ viewport: { width, height }, serviceWorkers: "block" });
    await ctx.addInitScript((t) => {
      localStorage.setItem("ppm-auth-token", t);
      localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", completed: [], skipped: [] }));
    }, token);
    const pg = await ctx.newPage();
    pg.on("pageerror", (e) => errors.push(String(e)));
    return pg;
  };
  const rect = (pg, sel) => pg.locator(sel).first().evaluate((e) => { const r = e.getBoundingClientRect(); return { left: r.left, top: r.top, right: r.right, bottom: r.bottom, width: r.width, height: r.height }; });
  const near = (a, b, what, tol = 1) => assert.ok(Math.abs(a - b) <= tol, `${what}: ${a} is not within ${tol}px of ${b}`);
  // Nothing visible may reach into the bar: every top-level panel-like box ends at or above its top.
  const assertAboveBar = async (pg, label) => {
    const bar = await rect(pg, "[data-status-bar]");
    const offenders = await pg.evaluate((barTop) => {
      // The left sidebar is not listed: the bar starts at its edge, so it runs the full height by design.
      // Floating windows are not either: a window dragged down keeps a box past the layer, which clips
      // it, so they are checked by what is on top inside the bar (see the drag step below).
      const sel = "[data-assistant-dock], [data-window-layer]";
      return [...document.querySelectorAll(sel)]
        .filter((e) => e.getClientRects().length && !e.closest("[data-status-bar]"))
        .map((e) => ({ what: e.getAttribute("aria-label") || e.getAttribute("data-window-kind") || e.tagName, bottom: e.getBoundingClientRect().bottom }))
        .filter((x) => x.bottom > barTop + 0.5);
    }, bar.top);
    assert.deepEqual(offenders, [], `${label}: boxes reach under the status bar`);
  };

  // The first-run card and error toasts from the scratch host sit over the corners the shots are about.
  const clean = async (page) => {
    await page.waitForTimeout(800);
    const later = page.getByRole("button", { name: "Maybe later" });
    if (await later.isVisible().catch(() => false)) await later.click();
    for (const close of await page.locator("[data-sonner-toast] [data-close-button]").all()) await close.click().catch(() => {});
    await page.waitForTimeout(400);
  };

  // ---- desktop, 1440x900
  const pg = await newPage(1440, 900);
  await pg.goto(base + "/");
  await pg.locator("[data-status-bar]").waitFor({ timeout: 45000 });
  const viewport = pg.viewportSize();

  const checkBar = async (label) => {
    const bar = await rect(pg, "[data-status-bar]");
    near(bar.right, viewport.width, `${label}: bar reaches the right edge`);
    near(bar.bottom, viewport.height, `${label}: bar sits on the bottom edge`);
    near(bar.height, 26, `${label}: bar height`);
    const sidebar = await rect(pg, "aside:not([data-assistant-dock])");
    near(bar.left, sidebar.right, `${label}: bar starts at the sidebar's edge`, 2);
    await assertAboveBar(pg, label);
    return bar;
  };

  await clean(pg);
  await checkBar("single panel");
  await pg.screenshot({ path: join(out, "desktop-single-panel.png") });

  // The Assistant's side panel (Ctrl+J) is the panel the bar used to stop in front of.
  await pg.keyboard.press("Control+J");
  await pg.locator("[data-assistant-dock]").waitFor({ timeout: 15000 });
  // Its composer is the box that used to run to the window's bottom edge.
  const composer = pg.locator("[data-assistant-dock] textarea:visible").first();
  await composer.waitFor({ timeout: 30000 });
  await clean(pg);
  const bar = await checkBar("with side panel");
  const dock = await rect(pg, "[data-assistant-dock]");
  assert.ok(dock.right > bar.right - 2 && dock.left > bar.left && dock.bottom <= bar.top + 0.5, "the side panel sits above the bar's right part");
  const composerBox = await composer.evaluate((e) => e.getBoundingClientRect().bottom);
  assert.ok(composerBox <= bar.top, `the composer ends above the bar (${composerBox} <= ${bar.top})`);
  await pg.screenshot({ path: join(out, "desktop-split-side-panel.png") });

  // Hidden (Ctrl+J again), the panel leaves nothing (the status bar's Assistant pill is the way back);
  // the bar still runs under the free space.
  await pg.keyboard.press("Control+J");
  await pg.locator("[data-assistant-dock]").waitFor({ state: "detached", timeout: 15000 });
  assert.equal(await pg.locator("[data-assistant-dock-strip]").count(), 0, "no strip is left behind");
  await checkBar("side panel hidden");
  await pg.screenshot({ path: join(out, "desktop-side-panel-hidden.png") });
  await pg.keyboard.press("Control+J");
  await pg.locator("[data-assistant-dock]").waitFor({ timeout: 15000 });

  // A floating window: stays above the bar even stretched to the bottom edge of its layer.
  await pg.goto(base + "/?openSettings=appearance");
  await pg.locator("[data-window-kind='settings']").first().waitFor({ timeout: 30000 });
  const layer = await rect(pg, "[data-window-layer]");
  const barNow = await rect(pg, "[data-status-bar]");
  near(layer.bottom, barNow.top, "the window layer ends exactly where the bar begins", 1);
  const win = pg.locator("[data-window-kind='settings']").first();
  await clean(pg);
  await checkBar("floating window open");
  await pg.screenshot({ path: join(out, "desktop-floating-window.png") });
  // Drag the window by its titlebar down past the bar: the layer clips it, so what is on top at any
  // point inside the bar must still be the bar (and its dock), never the window.
  const w = await win.evaluate((e) => { const r = e.getBoundingClientRect(); return { x: r.left, y: r.top, w: r.width }; });
  await pg.mouse.move(w.x + 120, w.y + 18);
  await pg.mouse.down();
  await pg.mouse.move(w.x + 120, viewport.height - 4, { steps: 12 });
  await pg.mouse.up();
  await pg.waitForTimeout(400);
  const midY = (barNow.top + barNow.bottom) / 2;
  for (const x of [barNow.left + 40, w.x + 120, (barNow.left + barNow.right) / 2, barNow.right - 40]) {
    const insideBar = await pg.evaluate(([px, py]) => !!document.elementFromPoint(px, py)?.closest("[data-status-bar]"), [x, midY]);
    assert.ok(insideBar, `a window dragged to the bottom does not cover the bar at x=${Math.round(x)}`);
  }
  await checkBar("floating window dragged to the bottom");
  await pg.screenshot({ path: join(out, "desktop-floating-window-dragged-down.png") });

  // ---- phone, 390x844: no desktop bar, bottom nav as before
  const phone = await newPage(390, 844);
  await phone.goto(base + "/");
  await phone.waitForTimeout(2500);
  await clean(phone);
  const barVisible = await phone.locator("[data-status-bar]").first().isVisible().catch(() => false);
  assert.equal(barVisible, false, "the desktop status bar stays hidden on a phone");
  await phone.screenshot({ path: join(out, "phone.png") });

  assert.deepEqual(errors, [], "no page errors");
  console.log("status-bar-full-width-e2e: ok");
} finally {
  await browser?.close().catch(() => {});
  try { process.kill(server.pid, "SIGTERM"); } catch { /* gone */ }
}
