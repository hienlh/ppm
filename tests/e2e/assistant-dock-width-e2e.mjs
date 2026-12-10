// The PPM Assistant's side panel opens a third as wide as the row it shares with the editor area
// (the window less the activity bar and an open sidebar), so the editor split in two and the
// panel are three equal columns. Checked at 1366, 1920 and 2560 with the sidebar open and closed,
// by measuring the real editor area and panel. While never dragged it follows the window and the
// sidebar; a drag is kept across a reload, a sidebar toggle and a resize, and a window resized
// smaller clamps it for the draw while growing it back restores it.
//
// Same disposable fixture as the other Assistant e2es (tests/e2e/fixtures/assistant-server.ts with
// a scripted provider): an isolated PPM_HOME, no real model, no real PPM data.
//
//   PPM_ASSISTANT_WEB_DIR=<web build> PPM_DOCK_SHOTS=<dir> node tests/e2e/assistant-dock-width-e2e.mjs
//
// Playwright comes from PPM_PLAYWRIGHT_MODULE (and PPM_PLAYWRIGHT_CHANNEL / _EXECUTABLE).
import { execFileSync } from "node:child_process";
import { existsSync } from "node:fs";
import { mkdtemp, mkdir, writeFile } from "node:fs/promises";
import { createServer } from "node:net";
import { tmpdir, homedir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import assert from "node:assert/strict";
import { fixtureApi, startChild, until } from "./assistant-telegram/harness.mjs";

const sandbox = await mkdtemp(join(tmpdir(), "ppm-dock-width-e2e-"));
const shotsDir = resolve(process.env.PPM_DOCK_SHOTS ?? join(sandbox, "shots"));
const logs = join(sandbox, "logs"), ppm = join(sandbox, "ppm"), home = join(sandbox, "home"), alpha = join(sandbox, "alpha");
await Promise.all([shotsDir, logs, ppm, home, alpha].map((p) => mkdir(p, { recursive: true })));
const webDir = resolve(process.env.PPM_ASSISTANT_WEB_DIR ?? "dist/web");
assert(existsSync(join(webDir, "index.html")), `no web build at ${webDir}`);

await writeFile(join(alpha, "README.md"), "# Alpha\n");
const git = (...args) => execFileSync("git", ["-c", "user.email=e2e@example.invalid", "-c", "user.name=e2e", ...args], { cwd: alpha, stdio: "pipe" });
git("init", "-q");
git("add", ".");
git("commit", "-q", "-m", "init");

const freePort = () => new Promise((res, rej) => {
  const s = createServer();
  s.once("error", rej);
  s.listen(0, "127.0.0.1", () => { const { port } = s.address(); s.close(() => res(port)); });
});

const onboardingDone = () => {
  if (window.top !== window) return;
  localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", familiarity: null, goal: null, currentStep: null, completed: [], skipped: [], projectName: null, sessionId: null }));
};

let passed = 0;
const ok = (name) => { passed++; console.log(`ok ${passed} - ${name}`); };
const near = (actual, expected, label, tolerance = 1) => assert.ok(Math.abs(actual - expected) <= tolerance, `${label}: ${actual} (expected ${expected} ±${tolerance})`);

let backend = null, browser = null, failure = null;
try {
  const port = await freePort();
  const web = `http://127.0.0.1:${port}`;
  const env = {
    ...process.env, PPM_HOME: ppm, HOME: home, USERPROFILE: home, PPM_HTML_TEST_REAL_HOME: homedir(),
    PPM_HTML_TEST_PORT: String(port), PPM_ASSISTANT_WEB_DIR: webDir,
    PPM_ASSISTANT_FIXTURE_STATE: join(sandbox, "scripted-provider-state.json"),
    PPM_ASSISTANT_APPROVAL_TIMEOUT_MS: "60000",
  };
  delete env.PPM_ALLOW_PROD_DB;
  delete env.PPM_ASSISTANT_FIXTURE_RESUME;
  delete env.PPM_ASSISTANT_MANAGER_LOOP;
  const b = startChild("bun", ["tests/e2e/fixtures/assistant-server.ts"], { env, log: join(logs, "fixture.log"), ready: /Assistant fixture ready/ });
  backend = b.child;
  await b.ready;
  console.log(`fixture server pid=${backend.pid} port=${port} PPM_HOME=${ppm}`);
  const fx = fixtureApi(web);
  await fx.post("/api/projects", { name: "alpha", path: alpha });
  await fx.post("/api/project/__assistant__/chat/sessions", { providerId: "claude", title: "Assistant" });
  // An install with a chat is asked about new features over the Assistant; answer it first, so the
  // shots show the panel rather than the question.
  const pending = (await fx.api("/api/feature-intros")).data.pending.map((intro) => intro.id);
  if (pending.length) await fx.post("/api/feature-intros/answers", { answers: Object.fromEntries(pending.map((id) => [id, "off"])) });

  const modulePath = process.env.PPM_PLAYWRIGHT_MODULE;
  const pw = modulePath ? await import(pathToFileURL(modulePath).href) : await import("playwright");
  browser = await pw.chromium.launch({
    headless: true, args: ["--disable-dev-shm-usage"],
    ...(process.env.PPM_PLAYWRIGHT_EXECUTABLE ? { executablePath: process.env.PPM_PLAYWRIGHT_EXECUTABLE } : {}),
    ...(process.env.PPM_PLAYWRIGHT_CHANNEL ? { channel: process.env.PPM_PLAYWRIGHT_CHANNEL } : {}),
  });
  const pageErrors = [];

  const settle = (page) => page.waitForTimeout(400);

  /** A fresh browser profile at `width`: no saved windows, so the panel has never been dragged. */
  const openAt = async (width) => {
    const ctx = await browser.newContext({ viewport: { width, height: 900 }, serviceWorkers: "block" });
    await ctx.addInitScript(onboardingDone);
    const page = await ctx.newPage();
    page.on("pageerror", (e) => pageErrors.push(`${width}: ${e}\n${e.stack ?? ""}`));
    await page.goto(`${web}/project/alpha/assistant`);
    await page.locator("[data-assistant-dock]").waitFor({ timeout: 30000 });
    await settle(page);
    return { ctx, page };
  };

  /** The real widths: the editor area (the panel's left neighbour), the panel, and their row. */
  const measure = (page) => page.locator("[data-assistant-dock]").evaluate((aside) => {
    const editor = aside.previousElementSibling.getBoundingClientRect().width;
    const panel = aside.getBoundingClientRect().width;
    return { editor, panel, row: editor + panel };
  });

  const sidebarOpen = async (page) => !(await page.locator('button[title^="Expand sidebar"]').isVisible());
  /** Opens or closes the left sidebar with its shortcut (Mod+B), from outside any text field. */
  const setSidebar = async (page, open) => {
    if ((await sidebarOpen(page)) === open) return;
    await page.evaluate(() => (document.activeElement instanceof HTMLElement ? document.activeElement.blur() : undefined));
    await page.keyboard.press("Control+b");
    await until(`sidebar ${open ? "open" : "closed"}`, async () => (await sidebarOpen(page)) === open, 5000);
    await settle(page);
  };

  /** The panel is a third of the row, and each half of the editor is within 2px of it. */
  const assertThreeColumns = async (page, label) => {
    const m = await measure(page);
    near(m.panel, Math.round(m.row / 3), `${label}: panel is a third of the row (${m.row})`);
    near(m.editor / 2, m.panel, `${label}: half the editor (${m.editor / 2}) against the panel (${m.panel})`, 2);
    return m;
  };

  const savedWidth = (page) => page.evaluate(() => {
    const saved = JSON.parse(localStorage.getItem("ppm-windows") ?? "[]");
    return saved.find((w) => w.payload?.assistantDock)?.payload?.dockWidth ?? null;
  });

  // ---- Never dragged: three equal columns, sidebar open and closed ----
  for (const width of [1366, 1920, 2560]) {
    const { ctx, page } = await openAt(width);
    await setSidebar(page, true);
    const open = await assertThreeColumns(page, `${width} sidebar open`);
    if (width !== 1366) await page.screenshot({ path: join(shotsDir, `ppm-243-v2-${width}-sidebar-open.png`) });
    await setSidebar(page, false);
    const closed = await assertThreeColumns(page, `${width} sidebar closed`);
    assert.ok(closed.row > open.row && closed.panel > open.panel, `${width}: closing the sidebar widens the row and the panel`);
    assert.equal(await savedWidth(page), null, `${width}: no width saved without a drag`);
    ok(`${width}: panel ${open.panel}px beside editor ${open.editor}px with the sidebar open, ${closed.panel}px beside ${closed.editor}px closed; nothing saved`);
    // The sidebar state is a synced preference: leave it open for the next profile.
    await setSidebar(page, true);
    await ctx.close();
  }

  // ---- Follows the window while never dragged ----
  const { ctx, page } = await openAt(2560);
  await setSidebar(page, true);
  for (const width of [1920, 1366, 2560]) {
    await page.setViewportSize({ width, height: 900 });
    await settle(page);
    await assertThreeColumns(page, `resized to ${width}`);
  }
  ok("a panel never dragged stays a third of the row as the window resizes 2560 → 1920 → 1366 → 2560");

  // ---- A drag is kept, beyond the old 720 cap on a wide window ----
  const handle = page.locator("[data-assistant-dock-resize]");
  const box = await handle.boundingBox();
  const startPanel = (await measure(page)).panel;
  const y = box.y + box.height / 2, x = box.x + box.width / 2;
  await page.mouse.move(x, y);
  await page.mouse.down();
  await page.mouse.move(x - 100, y, { steps: 5 });
  await page.mouse.move(x - (1000 - startPanel), y, { steps: 5 });
  await page.mouse.up();
  await settle(page);
  near((await measure(page)).panel, 1000, "2560: dragged to 1000");
  assert.equal(await savedWidth(page), 1000, "the drag saved 1000");
  ok(`2560: a drag from ${startPanel}px to 1000px (past the old 720 cap) is saved`);

  await page.reload();
  await page.locator("[data-assistant-dock]").waitFor({ timeout: 30000 });
  await settle(page);
  near((await measure(page)).panel, 1000, "reload keeps the drag");
  ok("a reload keeps the dragged width");

  await setSidebar(page, false);
  near((await measure(page)).panel, 1000, "sidebar closed keeps the drag");
  await setSidebar(page, true);
  near((await measure(page)).panel, 1000, "sidebar open again keeps the drag");
  ok("toggling the sidebar leaves a dragged width alone");

  // ---- Resize clamps the draw, never the saved width ----
  await page.setViewportSize({ width: 1366, height: 900 });
  await settle(page);
  const narrow = await measure(page);
  near(narrow.panel, Math.min(720, narrow.row - 480), "1366: clamped to the cap or the editor's minimum");
  assert.equal(await savedWidth(page), 1000, "the saved width is untouched by the clamp");
  await page.setViewportSize({ width: 2560, height: 900 });
  await settle(page);
  near((await measure(page)).panel, 1000, "back to 2560");
  ok(`shrinking to 1366 draws ${narrow.panel}px (editor ${narrow.editor}px) and growing back restores the dragged 1000px`);

  // ---- Too narrow for a third: the minimum ----
  await page.setViewportSize({ width: 900, height: 900 });
  await settle(page);
  near((await measure(page)).panel, 320, "900: the minimum");
  ok("900: the panel never goes under 320px");
  await ctx.close();

  assert.deepEqual(pageErrors, [], `page errors:\n${pageErrors.join("\n")}`);
  ok("no page errors");
} catch (error) {
  failure = error;
} finally {
  await browser?.close().catch(() => {});
  if (backend && backend.exitCode === null) {
    console.log(`stopping fixture server pid=${backend.pid}`);
    backend.kill();
  }
}
if (failure) {
  console.error(`FAIL after ${passed} checks: ${failure.stack ?? failure}`);
  console.error(`logs: ${logs}`);
  process.exit(1);
}
console.log(`PASS ${passed} checks; shots in ${shotsDir}`);
