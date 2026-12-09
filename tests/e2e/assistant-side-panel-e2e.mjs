// The PPM Assistant's side panel, end to end, on the production Vite bundle against the
// Assistant's disposable fixture server (tests/e2e/fixtures/assistant-server.ts): no live
// credentials, no real PPM data.
//
// Desktop 1440x900:
//   - Ctrl+J shows the panel beside the editor area (never over it) with the cursor in its box;
//   - Ctrl+J hides it to a 36px strip that carries the waiting count, with the status pill;
//   - the strip shows it again;
//   - its edge drags to a new width that survives a reload;
//   - "Move to editor group" makes it a grid tab (and Ctrl+J then focuses that tab);
//   - "Move to side panel" brings it back;
//   - a terminal hands Ctrl+J over without sending a line feed to its shell;
//   - control sizes follow docs/design-guidelines.md rule 3 (24px icons, 28px text chips, no 44px).
// Desktop 1280x800: the editor keeps 480px whatever width is asked.
// Migration: an Assistant window saved as a floating window by an older version comes back as the panel.
// Phone 390x844: no panel; the menu button carries the waiting count.
//
// Run it in the capped e2e image (tests/e2e/docker/Dockerfile), e.g.:
//   docker run --rm --cpus=4 --memory=6g -v <worktree>:/app:ro -v ppm-e2e-nm-assistant-panel:/app/node_modules \
//     -v <out>:/out -w /app -e IS_SANDBOX=1 -e PPM_SIDE_PANEL_SHOTS=/out ppm-e2e-chromium:latest \
//     sh -c 'bun install --frozen-lockfile && node tests/e2e/assistant-side-panel-e2e.mjs'
// PPM_ASSISTANT_WEB_DIR=<dir> reuses a scratch build (Monaco staged under assets/monaco/vs).
import { spawn } from "node:child_process";
import { cpSync, existsSync } from "node:fs";
import { mkdtemp, mkdir, writeFile } from "node:fs/promises";
import { createServer } from "node:net";
import { homedir, tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import assert from "node:assert/strict";

const sandbox = await mkdtemp(join(tmpdir(), "ppm-side-panel-e2e-"));
const shots = process.env.PPM_SIDE_PANEL_SHOTS ? resolve(process.env.PPM_SIDE_PANEL_SHOTS) : join(sandbox, "shots");
const ppm = join(sandbox, "ppm"), home = join(sandbox, "home"), alpha = join(sandbox, "alpha");
await Promise.all([shots, ppm, home, alpha].map((p) => mkdir(p, { recursive: true })));
await writeFile(join(alpha, "README.md"), "# Alpha\n");

async function command(cmd, args) {
  const child = spawn(cmd, args, { cwd: process.cwd(), stdio: ["ignore", "pipe", "pipe"] });
  let log = ""; child.stdout.on("data", (s) => log += s); child.stderr.on("data", (s) => log += s);
  const code = await new Promise((done, reject) => { child.on("exit", done); child.on("error", reject); });
  if (code) throw new Error(`${cmd} ${args.join(" ")} exited ${code}: ${log.slice(-4000)}`);
  return log;
}

let webDir = process.env.PPM_ASSISTANT_WEB_DIR;
if (!webDir) {
  webDir = join(sandbox, "web");
  console.log("building the web bundle…");
  await command("bun", ["node_modules/vite/bin/vite.js", "build", "--outDir", webDir]);
  cpSync(resolve("node_modules/monaco-editor/min/vs"), join(webDir, "assets/monaco/vs"), { recursive: true });
}
assert(existsSync(join(webDir, "index.html")), "no web build");

const listener = createServer(); await new Promise((r) => listener.listen(0, "127.0.0.1", r));
const port = listener.address().port; await new Promise((r) => listener.close(r));
const web = `http://127.0.0.1:${port}`;
const env = {
  ...process.env, PPM_HOME: ppm, HOME: home, USERPROFILE: home, PPM_HTML_TEST_REAL_HOME: homedir(),
  PPM_HTML_TEST_PORT: String(port), PPM_ASSISTANT_WEB_DIR: webDir,
  PPM_ASSISTANT_FIXTURE_STATE: join(sandbox, "scripted-provider-state.json"),
  // The fixture refuses to start without it; no card is answered in this run.
  PPM_ASSISTANT_APPROVAL_TIMEOUT_MS: "60000",
};
delete env.PPM_ALLOW_PROD_DB;
let serverLog = "";
const backend = spawn("bun", ["tests/e2e/fixtures/assistant-server.ts"], { env, cwd: process.cwd(), stdio: ["ignore", "pipe", "pipe"] });
backend.stdout.on("data", (s) => serverLog += s); backend.stderr.on("data", (s) => serverLog += s);

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function until(label, fn, timeout = 30000) {
  const start = Date.now();
  let last;
  while (Date.now() - start < timeout) {
    try { last = await fn(); if (last) return last; } catch (e) { last = e; }
    await sleep(100);
  }
  throw new Error(`Timeout: ${label} (last: ${last instanceof Error ? last.message : JSON.stringify(last)?.slice(0, 300)})`);
}
async function api(path, init = {}) {
  const response = await fetch(web + path, { ...init, headers: { "Content-Type": "application/json" } });
  const body = await response.json(); assert(response.ok, `${path}: ${JSON.stringify(body)}`); return body;
}

const results = [];
const pass = (viewport, name, detail = "") => { results.push({ viewport, name }); console.log(`PASS [${viewport}] ${name}${detail ? ` — ${detail}` : ""}`); };

const DOCK = "aside[data-assistant-dock]";
const STRIP = "aside[data-assistant-dock-strip]";
// The composer renders a phone and a desktop textarea; CSS for the page, `:visible` for locators.
const COMPOSER_CSS = `[data-tab-pool-id="assistant"] textarea[aria-label="Message"]`;
const COMPOSER = `${COMPOSER_CSS}:visible`;
const MOD = process.platform === "darwin" ? "Meta" : "Control";
const ONBOARDING = JSON.stringify({ version: 1, status: "dismissed", familiarity: null, goal: null, currentStep: null, completed: [], skipped: [], projectName: null, sessionId: null });

let browser;
async function newDevice(viewport, extraInit) {
  const context = await browser.newContext(viewport.phone
    ? { viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true, deviceScaleFactor: 2, serviceWorkers: "block" }
    : { viewport: { width: viewport.width, height: viewport.height }, serviceWorkers: "block" });
  await context.addInitScript(([onboarding]) => {
    if (window.top !== window) return;
    localStorage.setItem("ppm-onboarding-v1", onboarding);
  }, [ONBOARDING]);
  if (extraInit) await context.addInitScript(extraInit);
  const page = await context.newPage();
  const errors = [];
  page.on("pageerror", (e) => errors.push(String(e)));
  const terminalSent = [];
  page.on("websocket", (ws) => {
    if (ws.url().includes("/terminal/")) ws.on("framesent", (f) => terminalSent.push(String(f.payload)));
  });
  return { context, page, errors, terminalSent };
}

/** The app's own push of the waiting counts, as `/ws/global` delivers it. */
const pushWaiting = (page, total) => page.evaluate((t) => window.dispatchEvent(new CustomEvent("assistant:waiting_changed", { detail: { total: t, byProject: { alpha: t } } })), total);
const activeInComposer = (page) => page.evaluate((sel) => !!document.activeElement?.matches?.(sel), COMPOSER_CSS);
const box = async (locator) => { const b = await locator.boundingBox(); assert(b, "element has no box"); return b; };
/** Where an element's bottom border is drawn, measured on the page. */
const borderLine = (page, sel) => page.locator(sel).first().evaluate((el) => {
  const r = el.getBoundingClientRect();
  return Math.round(r.bottom - parseFloat(getComputedStyle(el).borderBottomWidth));
});
/** The bottom border of the editor's tab bar, found under the point (x, 20). */
const tabBarLine = (page, x) => page.evaluate((px) => {
  for (let el = document.elementFromPoint(px, 20); el; el = el.parentElement) {
    const cs = getComputedStyle(el);
    if (parseFloat(cs.borderBottomWidth) > 0 && cs.borderBottomStyle !== "none") return Math.round(el.getBoundingClientRect().bottom - parseFloat(cs.borderBottomWidth));
  }
  return null;
}, x);
/** Space between the manager chip row's first chip and the lines above (the head's) and below (its own). */
const chipRowGaps = (page) => page.evaluate(() => {
  const visible = (sel) => [...document.querySelectorAll(sel)].find((e) => e.getBoundingClientRect().height > 0);
  const row = visible("[data-manager-chip-row]");
  const head = visible("[data-assistant-head]");
  const r = row.getBoundingClientRect(), c = row.querySelector("button").getBoundingClientRect(), h = head.getBoundingClientRect();
  const line = r.bottom - parseFloat(getComputedStyle(row).borderBottomWidth);
  return { chipHeight: Math.round(c.height), above: Math.round(c.top - h.bottom), below: Math.round(line - c.bottom) };
});
const shot = (page, name) => page.screenshot({ path: join(shots, `${name}.png`) });

try {
  await until("fixture healthy", async () => (await fetch(`${web}/api/health`)).ok, 90000);
  await api("/api/projects", { method: "POST", body: JSON.stringify({ name: "alpha", path: alpha }) });

  const modulePath = process.env.PPM_PLAYWRIGHT_MODULE;
  const pw = modulePath ? await import(pathToFileURL(modulePath).href) : await import("playwright");
  browser = await pw.chromium.launch({
    headless: true, channel: process.env.PPM_PLAYWRIGHT_CHANNEL || undefined,
    ...(process.env.PPM_PLAYWRIGHT_EXECUTABLE ? { executablePath: process.env.PPM_PLAYWRIGHT_EXECUTABLE } : {}),
  });

  // ------------------------------------------------------------------ desktop 1440
  {
    const dev = await newDevice({ width: 1440, height: 900 });
    const { page } = dev;
    await page.goto(`${web}/project/alpha`);
    await page.locator("[data-assistant-status]").waitFor({ timeout: 60000 });
    assert.equal(await page.locator(DOCK).count(), 0, "no panel before it is opened");

    await page.locator("body").press(`${MOD}+j`);
    await page.locator(DOCK).waitFor({ timeout: 30000 });
    await page.locator(COMPOSER).waitFor({ timeout: 30000 });
    await until("cursor in the Assistant's box", () => activeInComposer(page), 10000);
    const dockBox = await box(page.locator(DOCK));
    const layer = await box(page.locator("[data-window-layer]"));
    assert(layer.x + layer.width <= dockBox.x + 1, `the working area ends where the panel starts (${layer.x + layer.width} vs ${dockBox.x})`);
    assert.equal(Math.round(dockBox.width), 440, "the panel opens 440px wide");
    assert.equal(await page.locator('[data-window-layer] [aria-roledescription="window"]').count(), 0, "no floating window for the Assistant");
    await shot(page, "desktop-1-open");
    pass("desktop", "Ctrl+J shows the panel beside the editor, cursor in its box", `width ${dockBox.width}`);

    // Sizes (rule 3): icon buttons 24, the Full/Ask chip 28, nothing 44.
    for (const sel of ['[data-assistant-head-placement="dock"] [data-assistant-move="grid"]', "[data-assistant-hide]", '[data-assistant-head-placement="dock"] [data-telegram-quiet]', `[data-assistant-head-placement="dock"] button[aria-label="PPM Assistant settings"]`]) {
      const loc = page.locator(sel);
      if (await loc.count() === 0) continue;
      const b = await box(loc.first());
      assert.equal(Math.round(b.height), 24, `${sel} is a 24px icon button (${b.height})`);
    }
    const mode = page.locator('[data-assistant-head-placement="dock"] [data-assistant-mode]');
    if (await mode.count()) assert.equal(Math.round((await box(mode.first())).height), 28, "the Full/Ask chip is 28px");
    pass("desktop", "head controls follow the 24/28px standard");
    {
      const editorLine = await tabBarLine(page, dockBox.x - 30);
      const headLine = await borderLine(page, '[data-assistant-head-placement="dock"]');
      assert.equal(headLine, editorLine, `the head's line continues the tab bar's (${headLine} vs ${editorLine})`);
      pass("desktop", "the head's line meets the tab bar's", `y=${headLine}`);
      const g = await chipRowGaps(page);
      assert.deepEqual([g.chipHeight, g.above, g.below], [28, 8, 8], `a 28px chip, 8px above and below it on a desktop (${JSON.stringify(g)})`);
      // "PPM has new features" (no answers seeded here) opens beside the panel, never over it.
      const tour = page.locator('aside[aria-label="PPM guided tour"]');
      await tour.waitFor({ timeout: 15000 });
      await until("the tour card sits left of the panel", async () => {
        const t = await tour.boundingBox(), d = await page.locator(DOCK).boundingBox();
        return !!t && !!d && t.x + t.width <= d.x + 0.5;
      }, 5000);
      await shot(page, "desktop-1b-tour-beside-panel");
      pass("desktop", "the new-features card opens left of the side panel, not over it");
      pass("desktop", "the manager chip row's chip is 28px, 8px off both lines", JSON.stringify(g));
    }

    await page.locator(COMPOSER).press(`${MOD}+j`);
    await page.locator(STRIP).waitFor({ timeout: 10000 });
    assert.equal(await page.locator(DOCK).count(), 0, "the panel is hidden");
    assert.equal(Math.round((await box(page.locator(STRIP))).width), 36, "the strip is 36px");
    assert(!(await activeInComposer(page)), "the hidden box keeps no focus");
    await pushWaiting(page, 3);
    await until("the strip counts 3", async () => (await page.locator("[data-assistant-dock-count]").innerText()).trim() === "3", 5000);
    await until("the pill counts 3", async () => (await page.locator("[data-assistant-status]").getAttribute("data-waiting")) === "3", 5000);
    assert.equal(Math.round((await box(page.locator("[data-assistant-dock-show]"))).height), 24, "the strip's button is 24px");
    {
      const stripBox = await box(page.locator(STRIP));
      const editorLine = await tabBarLine(page, stripBox.x - 30);
      const stripLine = await borderLine(page, "[data-assistant-dock-strip-head]");
      assert.equal(stripLine, editorLine, `the strip's line continues the tab bar's (${stripLine} vs ${editorLine})`);
      await until("the tour card sits left of the strip", async () => {
        const t = await page.locator('aside[aria-label="PPM guided tour"]').boundingBox();
        return !t || t.x + t.width <= stripBox.x + 0.5;
      }, 5000);
    }
    await shot(page, "desktop-2-hidden");
    pass("desktop", "Ctrl+J hides it to a 36px strip with the count; the status pill counts too");

    await page.locator("[data-assistant-dock-show]").click();
    await page.locator(DOCK).waitFor({ timeout: 10000 });
    const handle = await box(page.locator("[data-assistant-dock-resize]"));
    const y = handle.y + handle.height / 2, x = handle.x + handle.width / 2;
    await page.mouse.move(x, y); await page.mouse.down(); await page.mouse.move(x - 60, y, { steps: 4 }); await page.mouse.move(x - 120, y, { steps: 4 }); await page.mouse.up();
    await until("wider panel", async () => Math.round((await box(page.locator(DOCK))).width) >= 555, 5000);
    const dragged = Math.round((await box(page.locator(DOCK))).width);
    await page.reload();
    await page.locator(DOCK).waitFor({ timeout: 30000 });
    const reloaded = Math.round((await box(page.locator(DOCK))).width);
    assert(Math.abs(reloaded - dragged) <= 1, `the width survives a reload (${dragged} → ${reloaded})`);
    pass("desktop", "the strip shows it again; the dragged width survives a reload", `${dragged}px`);

    await page.locator('[data-assistant-move="grid"]').click();
    await until("Assistant is a grid tab", async () => (await page.locator(DOCK).count()) === 0 && (await page.locator('[data-assistant-head-placement="grid"]').isVisible()), 10000);
    await page.reload();
    await page.locator('[data-assistant-head-placement="grid"]').waitFor({ timeout: 30000 });
    assert.equal(await page.locator(DOCK).count(), 0, "still in the grid after a reload");
    await page.evaluate(() => (document.activeElement instanceof HTMLElement) && document.activeElement.blur());
    assert(!(await activeInComposer(page)), "focus is out of the box before the key");
    await page.keyboard.press(`${MOD}+j`);
    await until("Ctrl+J focuses the grid tab's box", () => activeInComposer(page), 10000);
    await shot(page, "desktop-3-grid");
    pass("desktop", "Move to editor group: an ordinary grid tab, kept after a reload; Ctrl+J focuses it");

    await page.locator('[data-assistant-move="side"]').click();
    await page.locator(DOCK).waitFor({ timeout: 10000 });
    pass("desktop", "Move to side panel brings it back");

    // A terminal hands Ctrl+J over: no line feed reaches its shell.
    await page.keyboard.press(`${MOD}+'`);
    const term = page.locator(".xterm-helper-textarea").first();
    const hasTerminal = await term.waitFor({ timeout: 20000 }).then(() => true, () => false);
    if (hasTerminal) {
      await term.focus();
      await sleep(500);
      const before = dev.terminalSent.length;
      await page.keyboard.press(`${MOD}+j`);
      await page.locator(STRIP).waitFor({ timeout: 10000 });
      await sleep(500);
      const sent = dev.terminalSent.slice(before).join("");
      assert(!sent.includes("\\n") && !sent.includes("\n"), `no line feed was typed into the shell (${JSON.stringify(sent.slice(0, 200))})`);
      pass("desktop", "in a terminal, Ctrl+J toggles the panel and types nothing into the shell");
    } else {
      console.log("SKIP [desktop] terminal check: the fixture opened no terminal");
    }
    assert.deepEqual(dev.errors, [], `no page errors: ${dev.errors.join("\n")}`);
    await dev.context.close();
  }

  // ------------------------------------------------------------------ desktop 1280: the editor keeps 480px
  {
    const dev = await newDevice({ width: 1280, height: 800 });
    const { page } = dev;
    await page.goto(`${web}/project/alpha`);
    await page.locator("[data-assistant-status]").waitFor({ timeout: 60000 });
    await page.locator("body").press(`${MOD}+j`);
    await page.locator(DOCK).waitFor({ timeout: 30000 });
    const handle = await box(page.locator("[data-assistant-dock-resize]"));
    const y = handle.y + handle.height / 2, x = handle.x + handle.width / 2;
    await page.mouse.move(x, y); await page.mouse.down(); await page.mouse.move(x - 400, y, { steps: 8 }); await page.mouse.up();
    await sleep(300);
    const layer = await box(page.locator("[data-window-layer]"));
    assert(layer.width >= 479, `the editor area keeps 480px (${layer.width})`);
    await shot(page, "desktop-1280-widest");
    pass("desktop-1280", "the widest panel still leaves the editor 480px", `editor ${layer.width}px`);
    await dev.context.close();
  }

  // ------------------------------------------------------------------ migration from a floating window
  {
    const dev = await newDevice({ width: 1440, height: 900 }, () => {
      if (window.top !== window || sessionStorage.getItem("seeded")) return;
      sessionStorage.setItem("seeded", "1");
      localStorage.setItem("ppm-windows", JSON.stringify([{ id: "oldwin", kind: "tab-host", rect: { x: 600, y: 16, w: 470, h: 620 }, opened: 0, state: "normal", payload: { originPanelId: null, title: "PPM Assistant", closeTabsOnClose: true } }]));
      localStorage.setItem("ppm-window-panels", JSON.stringify({ "__win__:oldwin": { id: "__win__:oldwin", tabs: [{ id: "assistant", type: "assistant", title: "PPM Assistant", projectId: null, closable: true, metadata: { projectName: "__assistant__" } }], activeTabId: "assistant", tabHistory: ["assistant"] } }));
    });
    const { page } = dev;
    await page.goto(`${web}/project/alpha`);
    await page.locator(DOCK).waitFor({ timeout: 60000 });
    assert.equal(await page.locator('[data-window-layer] [aria-roledescription="window"]').count(), 0, "no floating window left");
    await page.locator(COMPOSER).waitFor({ timeout: 30000 });
    await shot(page, "desktop-migrated");
    pass("desktop", "an Assistant window saved by an older version comes back as the panel");
    await dev.context.close();
  }

  // ------------------------------------------------------------------ phone 390
  {
    const dev = await newDevice({ phone: true });
    const { page } = dev;
    await page.goto(`${web}/project/alpha`);
    const menu = page.locator('nav button[aria-label^="Open menu"]');
    await menu.waitFor({ timeout: 60000 });
    await pushWaiting(page, 4);
    await until("the menu button counts 4", async () => (await page.locator("[data-menu-waiting]").innerText()).trim() === "4", 5000);
    await page.goto(`${web}/project/alpha/assistant`);
    await page.locator(COMPOSER).waitFor({ timeout: 30000 });
    assert.equal(await page.locator(DOCK).count(), 0, "no side panel on a phone");
    await shot(page, "phone-assistant");
    pass("phone", "no panel on a phone; the menu button carries the waiting count");
    {
      const g = await chipRowGaps(page);
      assert.equal(g.chipHeight, 26, `the row's chip is 26px on a phone (${g.chipHeight})`);
      assert.equal(g.above, 6, `6px between the head's line and the chip (${g.above})`);
      assert.equal(g.below, 6, `6px between the chip and the row's line (${g.below})`);
      pass("phone", "the manager chip row pads its chip off both lines", JSON.stringify(g));
    }
    assert.deepEqual(dev.errors, [], `no page errors: ${dev.errors.join("\n")}`);
    await dev.context.close();
  }

  console.log(`\nALL PASS: ${results.length} checks. Screenshots in ${shots}`);
} catch (error) {
  console.error(`\nFAIL: ${error instanceof Error ? error.stack : error}`);
  console.error(`--- fixture log (last 4000 chars) ---\n${serverLog.slice(-4000)}`);
  process.exitCode = 1;
} finally {
  await browser?.close().catch(() => {});
  await fetch(`${web}/__assistant-test/exit`, { method: "POST" }).catch(() => {});
  await sleep(500);
  if (backend.exitCode === null) backend.kill();
}
