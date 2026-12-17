// Scratch-server E2E for the responsive "Waiting on you" window (ppm/365): it lays itself out by the width of its OWN box.
// Container widths 360, 480, 720, 1024 and 1440 (set on the window's box while the viewport stays 1440 wide, which is what
// proves the container rules, not the viewport), light and dark: no sideways scroll, no clipped or overlapping buttons, the
// single column / collapsed sidebar / two columns for each, and a floating window dragged across the breakpoints.
// Usage: PORT=<odd> PLAYWRIGHT_MODULE=<index.mjs> CHROME=<chrome.exe> PPM_RS_BINARY=<exe> PPM_RS_WEB=<dist/web> node waiting-responsive-e2e.mjs <out dir>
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
const sql = (q) => {
  const c = new DatabaseSync(join(rsHome, "ppm-rs.db"));
  try { c.exec("PRAGMA busy_timeout=5000"); return /^SELECT/i.test(q) ? Object.values(c.prepare(q).get())[0] : c.exec(q); } finally { c.close(); }
};
const token = sql("SELECT token FROM auth");
const call = async (method, path, body) => {
  const r = await fetch(base + path, { method, headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" }, body: body ? JSON.stringify(body) : undefined });
  return [r.status, await r.json().catch(() => null)];
};
assert.equal((await call("POST", "/api/projects", { path: project, name: "alpha" }))[0], 201);
const [, created] = await call("POST", "/api/project/alpha/chat/sessions", { providerId: "claude", title: "alpha manager" });
const manager = created.data.id;
assert.ok((await call("PUT", "/api/assistant/managers/alpha", { sessionId: manager }))[0] < 300);
for (const intro of (await call("GET", "/api/feature-intros"))[1]?.data?.pending ?? []) await call("POST", "/api/feature-intros/" + encodeURIComponent(intro.id) + "/answer", { answer: "off" });

const esc = (s) => s.replaceAll("'", "''");
const MIN = 60_000;
const idOf = (n) => `00000000-0000-4000-8000-${String(n + 500).padStart(12, "0")}`;
const TWO = [{ id: "merge", label: "Merge now", description: "Merge and start the release check." }, { id: "hold", label: "Hold" }];
const FOUR = ["Try the stock USB first", "Make a USB that skips the CPU check, then install", "Use Ubuntu on the HP", "Advise me by what I use it for"].map((label, i) => ({ id: "o" + i, label }));
const LONG = "Which provider should we use for ID checks, given that both support everything we need and only one keeps clear audit records for twelve months?";
const CARDS = [
  { n: 1, kind: "urgent", age: 5, title: "Merge ppm/298 into main?", body: "The branch is ready.\n\n- 3 files changed\n- Merges into `main`", pay: { options: TWO, rev: 1 } },
  { n: 2, kind: "needs_decision", age: 240, title: LONG, body: "Both providers work:\n\n- **Harbor ID**: simple\n- **Cedar Verify**: configurable\n\n" + "A long paragraph that has to wrap cleanly in a narrow window. ".repeat(12), pay: { options: FOUR, rev: 1 } },
  { n: 3, kind: "needs_decision", age: 120, title: "Open the Chrome window so you can sign in?", body: "Signing in needs you once.", pay: { options: TWO, rev: 1 } },
  { n: 4, kind: "done", age: 30, title: "Help-centre answers drafted: 37 of 39 ready", body: "- **20 answers** came straight from the product.", pay: {} },
  { n: 5, kind: "failed", age: 15, title: "Preview build did not finish", body: "A dependency was unavailable.", pay: {} },
];
function seed() {
  sql("DELETE FROM assistant_card_replies"); sql("DELETE FROM assistant_cards");
  for (const k of CARDS) {
    const at = Date.now() - k.age * MIN;
    sql(`INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,created_at,updated_at) VALUES('${idOf(k.n)}','${k.kind}','${esc(project)}','${manager}','${esc(k.title)}','${esc(k.body)}','${esc(JSON.stringify(k.pay))}','open',${at},${at})`);
  }
  const at = Date.now() - 50 * MIN;
  sql(`INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,created_at,updated_at,answer_json) VALUES('${idOf(9)}','needs_decision','${esc(project)}','${manager}','Merge ppm/339 again?','','{}','answered',${at},${at},'${esc(JSON.stringify({ by: "user", channel: "ppm", at: Date.now() - 10 * MIN, note: "You replied in PPM", words: true }))}')`);
}
const waitFor = async (what, fn, ms = 30000) => {
  for (const until = Date.now() + ms; Date.now() < until;) { if (await fn()) return; await new Promise((r) => setTimeout(r, 150)); }
  assert.fail("Timed out: " + what);
};
const near = (a, b, what, tol = 0.6) => assert.ok(Math.abs(a - b) <= tol, `${what}: ${a} != ${b}`);
const WIDTHS = [[360, "narrow"], [480, "narrow"], [720, "medium"], [1024, "wide"], [1440, "wide"]];
const layoutOf = (w) => (w < 640 ? "narrow" : w < 960 ? "medium" : "wide");

browser = await chromium.launch({ executablePath: need("CHROME"), headless: true });
const errors = [];
for (const theme of ["light", "dark"]) {
  await call("PUT", "/api/settings/theme", { style: "aurora", mode: theme });
  seed();
  // The viewport stays desktop-wide for every container width below: only the window's own box changes.
  const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 }, serviceWorkers: "block" });
  await ctx.addInitScript(({ t, theme }) => {
    localStorage.setItem("ppm-auth-token", t);
    localStorage.setItem("ppm-settings", JSON.stringify({ themeStyle: "aurora", themeMode: theme }));
    localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", completed: [], skipped: [] }));
  }, { t: token, theme });
  const pg = await ctx.newPage();
  pg.on("pageerror", (e) => errors.push(`${theme}: ${e}`));
  await pg.goto(base + "/waiting");
  const win = pg.locator("[data-waiting-window]:visible");
  await win.waitFor({ timeout: 45000 });
  await waitFor("five rows", async () => (await win.locator("[data-waiting-item]").count()) >= 5);
  for (const c of await pg.locator("[data-sonner-toast] [data-close-button]").all()) await c.click();

  // Sets the window's own box to `width` px (and puts it top-left) without touching the viewport.
  const constrain = (width) => win.evaluate((el, w) => {
    el.style.width = `${w}px`; el.style.maxWidth = `${w}px`; el.style.flex = "none";
    el.parentElement && (el.parentElement.style.overflow = "visible");
  }, width);
  const rect = (loc) => loc.evaluate((e) => { const r = e.getBoundingClientRect(); return { x: r.x, y: r.y, w: r.width, h: r.height, r: r.right, b: r.bottom }; });
  const shot = (w, name) => win.screenshot({ path: join(out, `w${w}-${theme}-${name}.png`) });
  // No sideways scroll, and no button of the window drawn outside it or over another (the filter chips scroll on purpose).
  const noOverflow = async (w, what) => {
    const box = await rect(win);
    assert.ok(await win.evaluate((el) => el.scrollWidth <= el.clientWidth + 1), `${w}px ${what}: the window scrolls sideways`);
    assert.ok(await pg.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth + 1), `${w}px ${what}: the page scrolls sideways`);
    const buttons = await win.locator("button:visible").evaluateAll((els) => els
      .filter((e) => !e.closest("nav[aria-label='Project filters'], [data-waiting-list]"))
      .map((e) => { const r = e.getBoundingClientRect(); return { name: (e.getAttribute("aria-label") || e.textContent || "").trim().slice(0, 40), x: r.x, y: r.y, r: r.right, b: r.bottom, w: r.width, h: r.height }; }));
    for (const b of buttons) {
      if (!b.w || !b.h) continue;
      assert.ok(b.x >= box.x - 0.5 && b.r <= box.r + 0.5, `${w}px ${what}: "${b.name}" is clipped (${b.x.toFixed(0)}–${b.r.toFixed(0)} in ${box.x.toFixed(0)}–${box.r.toFixed(0)})`);
    }
    const row = await win.locator("[data-timeline-actions] button:visible").evaluateAll((els) => els.map((e) => { const r = e.getBoundingClientRect(); return { name: (e.textContent || "").trim().slice(0, 30), x: r.x, y: r.y, r: r.right, b: r.bottom }; }));
    for (let i = 0; i < row.length; i++) for (let j = i + 1; j < row.length; j++) {
      const a = row[i], c = row[j];
      const overlap = a.x < c.r - 0.5 && c.x < a.r - 0.5 && a.y < c.b - 0.5 && c.y < a.b - 0.5;
      assert.ok(!overlap, `${w}px ${what}: "${a.name}" overlaps "${c.name}"`);
    }
  };
  const bar = (loc) => loc.evaluate((e) => e.getBoundingClientRect().height);

  for (const [w, layout] of WIDTHS) {
    await constrain(w);
    await waitFor(`${w}px layout`, async () => (await win.getAttribute("data-waiting-layout")) === layout);
    near((await rect(win)).w, w, "the window's own width", 1);
    const open = async (n) => {
      if (layout === "narrow" && await win.getByRole("button", { name: "Back to the list" }).isVisible().catch(() => false)) await win.getByRole("button", { name: "Back to the list" }).click();
      if (layout === "medium") { if (!(await win.locator("[data-waiting-pane]").count())) await win.locator("[data-waiting-rail-toggle]").click(); }
      await win.locator(`[data-waiting-item="${idOf(n)}"]`).first().click();
      await waitFor("detail " + n, async () => (await win.locator("[data-waiting-detail]").getAttribute("data-waiting-detail")) === idOf(n));
    };
    // what each layout draws
    if (layout === "narrow") {
      if (await win.getByRole("button", { name: "Back to the list" }).isVisible().catch(() => false)) await win.getByRole("button", { name: "Back to the list" }).click();
      assert.equal(await win.locator("[data-waiting-rail]").count(), 0);
      assert.ok(await win.locator("[data-waiting-pane]").isVisible(), `${w}px: the list is a screen of its own`);
      assert.equal(await win.locator("main").isVisible(), false, `${w}px: and the request is another`);
      await noOverflow(w, "list"); await shot(w, "list");
    } else if (layout === "medium") {
      assert.ok(await win.locator("[data-waiting-rail]").isVisible(), `${w}px: a collapsed sidebar`);
      near((await rect(win.locator("[data-waiting-rail]"))).w, 56, "rail width", 1);
      assert.equal(await win.locator("[data-waiting-pane]").count(), 0);
      await win.locator("[data-waiting-rail-toggle]").click();
      assert.ok(await win.locator("[data-waiting-pane]").isVisible(), `${w}px: the rail opens the full list`);
      await noOverflow(w, "list over the request"); await shot(w, "list");
      await win.locator("[data-waiting-rail-backdrop]").click({ position: { x: w - 20, y: 300 } });
    } else {
      assert.equal(await win.locator("[data-waiting-rail]").count(), 0);
      near((await rect(win.locator("[data-waiting-pane]"))).w, 340, "the list column", 1);
      await noOverflow(w, "list and request"); await shot(w, "list");
    }

    // a request with two answers
    await open(3);
    await waitFor("answers", async () => (await win.locator("[data-question-option]:visible").count()) === 2);
    for (const b of await win.locator("[data-timeline-actions] button:visible").all()) {
      const h = await bar(b);
      assert.ok(h >= 24 && h <= 30, `${w}px: an action button is ${h}px tall, the standard is 28 (26 on a phone)`);
    }
    await noOverflow(w, "request with two answers"); await shot(w, "detail");
    // keys caps only where there is room for them
    assert.equal(await win.locator("[data-timeline-actions] kbd").first().isVisible(), layout !== "narrow", `${w}px: key caps`);

    // a long title, a long body and four answers behind one button
    await open(2);
    const title = win.locator("[data-card-title]").first();
    assert.ok(await title.evaluate((e) => e.scrollWidth <= e.clientWidth + 1), `${w}px: a long title wraps, it is not cut or pushed out`);
    await win.locator("[data-timeline-answer-button]").click();
    assert.equal(await win.locator("[role='menuitem']:visible").count(), 4);
    const menu = await rect(win.locator("[role='menu']")), box = await rect(win);
    assert.ok(menu.x >= box.x - 0.5 && menu.r <= box.r + 0.5 && menu.y >= box.y - 0.5 && menu.b <= box.b + 0.5, `${w}px: the choices menu stays inside the window`);
    if (layout === "narrow") near(menu.b, box.b, "the sheet sits on the window's bottom edge", 1);
    await shot(w, "menu");
    await pg.keyboard.press("Escape");
    await noOverflow(w, "request with four answers");

    // narrow: answering opens the next request's detail, never the list and never a card that jumped in
    if (layout === "narrow" && theme === "light" && w === 480) {
      await open(3);
      await win.locator("[data-question-option='0']").click();
      await waitFor("3 leaves, its neighbour opens", async () => (await win.locator("[data-waiting-detail]").getAttribute("data-waiting-detail")) === idOf(4));
      assert.equal(await win.locator("[data-waiting-pane]").isVisible(), false, "answering goes to the next request, not back to the list");
      await shot(w, "answered-next");
      seed(); await pg.reload(); await win.waitFor(); await constrain(w);
    }
  }

  // The floating window dragged across the breakpoints: the layout follows its own width.
  await constrain(1440);
  await win.evaluate((el) => { el.style.removeProperty("width"); el.style.removeProperty("max-width"); el.style.removeProperty("flex"); });
  const handle = pg.locator("[data-window-kind]:has([data-waiting-window]) [data-resize-handle='e']").first();
  if (await handle.count()) {
    const seen = new Set();
    for (let i = 0; i < 12; i++) {
      const w = (await rect(win)).w;
      seen.add(await win.getAttribute("data-waiting-layout"));
      assert.equal(await win.getAttribute("data-waiting-layout"), layoutOf(w), `dragged window at ${Math.round(w)}px`);
      const box = await handle.boundingBox();
      if (!box) break;
      await pg.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
      await pg.mouse.down();
      await pg.mouse.move(box.x - 120, box.y + box.height / 2, { steps: 6 });
      await pg.mouse.up();
      await pg.waitForTimeout(150);
    }
    assert.ok(seen.size >= 2, "the window crossed at least one breakpoint while dragged: " + [...seen].join(","));
    await shot("drag", "final");
  }
  await ctx.close();
}
assert.deepEqual(errors, [], "no page errors");
console.log("OK waiting-responsive-e2e");
} finally {
  await browser?.close().catch(() => {});
  try { process.kill(server.pid, "SIGTERM"); } catch { /* gone */ }
}
