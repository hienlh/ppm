// The one Assistant entry in a real browser against an isolated Rust server (ppm/379).
// Desktop 1280x800: the status bar's "Assistant · 7 ●" pill. Phone 390x844 and 360x780: a narrow cell at
// the right end of the bottom nav (the glyph with the total and the dot stacked under it). Checks the sizes, that glyph / name / total / dot never overlap, the 99+ cap, the
// dot rule, the breakdown (hover on a desktop, a sheet on a phone), that its header and rows open the
// Waiting window on the right filter, that the old entries (rail button, hidden-panel strip, Menu badge,
// drawer tile) are gone, and that Ctrl+J and the pill still show and hide the Assistant. With SHOTS it
// saves light and dark screenshots of 0, 3 and 120 items with the breakdown open.
//
// PPM_RS_BINARY=<exe> PPM_RS_WEB=<web build> PLAYWRIGHT_MODULE=<playwright-core/index.mjs> CHROME=<chrome>
// PORT=<odd scratch port> [SHOTS=<dir>] [BEFORE=1: only record the phone layout, for shots of an older build]
// node this-file.mjs <fresh out dir>
// Requires Node with node:sqlite. Everything the server writes goes into the fresh out folder.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { chmodSync, copyFileSync, mkdirSync, symlinkSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { pathToFileURL } from "node:url";

const out = resolve(process.argv[2] ?? assert.fail("out dir"));
const need = (k) => process.env[k] || assert.fail(k + " is not set");
const port = Number(need("PORT"));
assert.ok(port % 2 === 1 && ![3210, 8080, 8081, 8291, 3291].includes(port), "an odd scratch port");
const shots = process.env.SHOTS ? resolve(process.env.SHOTS) : null;
if (shots) mkdirSync(shots, { recursive: true });
const modulePath = need("PLAYWRIGHT_MODULE");
const { chromium } = await import(modulePath.startsWith("file:") ? modulePath : pathToFileURL(modulePath).href);

const home = join(out, "home"), rsHome = join(out, "rust"), bin = join(out, "bin"), alpha = join(out, "alpha");
for (const d of [home, rsHome, bin, alpha]) mkdirSync(d, { recursive: true });
writeFileSync(join(alpha, "README.md"), "# Alpha\n");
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
const db = join(rsHome, "ppm-rs.db");
const sql = (q) => {
  const connection = new DatabaseSync(db);
  try {
    connection.exec("PRAGMA busy_timeout=5000");
    return /^SELECT/i.test(q) ? Object.values(connection.prepare(q).get())[0] : connection.exec(q);
  } finally { connection.close(); }
};
const token = sql("SELECT token FROM auth");
const call = async (method, path, body) => {
  const r = await fetch(base + path, { method, headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" }, body: body ? JSON.stringify(body) : undefined });
  return [r.status, await r.json().catch(() => null)];
};
assert.equal((await call("POST", "/api/projects", { path: alpha, name: "alpha" }))[0], 201);
for (const intro of (await call("GET", "/api/feature-intros"))[1]?.data?.pending ?? []) {
  await call("POST", "/api/feature-intros/" + encodeURIComponent(intro.id) + "/answer", { answer: "off" });
}

// The three states of the design: 0 items; 3 items (2 decisions, 1 report, nothing urgent); 120 items
// (40 decisions of which 4 urgent, 18 waiting for a result, 62 reports). The server's own waiting summary
// has no reply count yet, so the 120 state adds the 18 replies to its answer in the browser.
const STATES = {
  s0: { dec: 0, urg: 0, rpt: 0, replies: 0, total: 0, level: "none" },
  s3: { dec: 2, urg: 0, rpt: 1, replies: 0, total: 3, level: "amber" },
  s120: { dec: 40, urg: 4, rpt: 62, replies: 18, total: 120, level: "red" },
};
const esc = (s) => s.replaceAll("'", "''");
function seed(s) {
  sql("DELETE FROM assistant_cards");
  const now = Date.now();
  const rows = [];
  for (let i = 0; i < s.dec; i++) rows.push([i < s.urg ? "urgent" : "needs_decision", `Decision ${i + 1}: ship the change?`]);
  for (let i = 0; i < s.rpt; i++) rows.push([i % 5 === 4 ? "failed" : "done", `Report ${i + 1}: work finished`]);
  rows.forEach(([kind, title], i) => {
    const id = `00000000-0000-4000-8000-${String(i + 1).padStart(12, "0")}`;
    sql(`INSERT INTO assistant_cards(id,kind,project_key,title,body,payload_json,status,created_at,updated_at)
         VALUES('${id}','${kind}','${esc(alpha)}','${esc(title)}','Seeded for the e2e.','{}','open',${now - (i + 1) * 1000},${now - (i + 1) * 1000})`);
  });
}

browser = await chromium.launch({ executablePath: need("CHROME"), headless: true });
const pageErrors = [];
const BEFORE = !!process.env.BEFORE;
const PHONE_WIDTHS = [390, 360];
const newPage = async (device, scheme, state, width = 390) => {
  const viewport = device === "phone" ? { width, height: width === 360 ? 780 : 844 } : { width: 1280, height: 800 };
  const ctx = await browser.newContext({ serviceWorkers: "block", viewport, colorScheme: scheme, ...(device === "phone" ? { isMobile: true, hasTouch: true } : {}) });
  await ctx.addInitScript((t) => {
    try {
      if (window.top !== window) return;
      localStorage.setItem("ppm-auth-token", t);
      // Seen long ago, so every seeded card counts as new since the user last looked.
      localStorage.setItem("ppm-waiting-seen-at-v1", "1");
      localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", familiarity: null, goal: null, currentStep: null, completed: [], skipped: [], projectName: null, sessionId: null }));
    } catch { /* opaque origin */ }
  }, token);
  const pg = await ctx.newPage();
  pg.on("pageerror", (e) => pageErrors.push(String(e)));
  if (state.replies) {
    await pg.route("**/api/assistant/waiting", async (route) => {
      const res = await route.fetch();
      const body = await res.json();
      body.data = { ...body.data, replies: state.replies, total: body.data.total + state.replies };
      await route.fulfill({ response: res, json: body });
    });
  }
  return pg;
};
const waitFor = async (what, fn, ms = 45000) => {
  for (const until = Date.now() + ms; Date.now() < until;) {
    const v = await fn();
    if (v) return v;
    await new Promise((r) => setTimeout(r, 250));
  }
  assert.fail("timed out: " + what);
};
const rect = (loc) => loc.first().evaluate((e) => { const r = e.getBoundingClientRect(); return { left: r.left, top: r.top, right: r.right, bottom: r.bottom, width: r.width, height: r.height }; });
const cssHeight = (loc) => loc.first().evaluate((e) => parseFloat(getComputedStyle(e).height));
/** The sonner toasts and the first-run card of a scratch host cover the corners the shots are about. */
const clean = async (pg) => {
  await pg.waitForTimeout(600);
  const later = pg.getByRole("button", { name: "Maybe later" });
  if (await later.isVisible().catch(() => false)) await later.click();
  for (const close of await pg.locator("[data-sonner-toast] [data-close-button]").all()) await close.click().catch(() => {});
};
/** Glyph, name, total and dot are siblings in one row: no box starts before the previous one ends. */
async function assertRowIsClean(pill, label) {
  const boxes = await pill.evaluate((el) => Array.from(el.children).map((c) => { const r = c.getBoundingClientRect(); return { tag: c.tagName.toLowerCase(), left: r.left, right: r.right, top: r.top, bottom: r.bottom }; }));
  const box = await rect(pill);
  for (let i = 1; i < boxes.length; i++) assert.ok(boxes[i].left >= boxes[i - 1].right - 0.5, `${label}: ${boxes[i].tag} overlaps the one before it`);
  for (const b of boxes) assert.ok(b.left >= box.left - 0.5 && b.right <= box.right + 0.5 && b.top >= box.top - 0.5 && b.bottom <= box.bottom + 0.5, `${label}: ${b.tag} sticks out of the pill`);
  return box;
}

/** What the Waiting window shows once opened on a filter: the cards of that kind and no others. */
async function waitingRowsOf(pg) {
  await pg.locator("[data-waiting-item]").first().waitFor({ timeout: 20000 });
  return pg.locator("[data-waiting-item]:visible").count();
}

const results = [];
async function runDesktop(scheme, name, state) {
  seed(state);
  const pg = await newPage("desktop", scheme, state);
  await pg.goto(`${base}/project/alpha`);
  await pg.locator("[data-status-bar]").waitFor({ timeout: 45000 });
  await clean(pg);
  const pill = pg.locator("[data-assistant-status]");
  await pill.waitFor({ timeout: 30000 });
  await waitFor(`${name}: counts arrive`, async () => Number(await pill.getAttribute("data-waiting")) === state.total);
  // The theme is the one asked for.
  const dark = await pg.evaluate(() => matchMedia("(prefers-color-scheme: dark)").matches);
  assert.equal(dark, scheme === "dark");

  // One entry: the status bar's pill is the only control named after the Assistant; no rail button.
  const entries = await pg.locator('button[aria-label^="PPM Assistant"]:visible').evaluateAll((els) => els.map((e) => `${e.getAttribute("aria-label")} @ ${e.closest("[data-status-bar]") ? "status bar" : (e.closest("aside")?.getAttribute("aria-label") ?? e.parentElement?.className)}`));
  assert.equal(entries.length, 1, `${name}: exactly one Assistant entry, found ${JSON.stringify(entries)}`);
  assert.equal(await pg.locator('[data-status-bar] [data-assistant-status]').count(), 1);
  // Sizes: 22px, inside the 26px bar, never wider than the design's widest case.
  assert.equal(await cssHeight(pill), 22, `${name}: pill height`);
  const bar = await rect(pg.locator("[data-status-bar]"));
  const box = await assertRowIsClean(pill, `${name} desktop`);
  assert.ok(box.top >= bar.top && box.bottom <= bar.bottom, `${name}: pill sits inside the status bar`);
  assert.ok(box.width <= 135, `${name}: pill is ${box.width}px wide`);
  // The text and the dot.
  const text = (await pill.innerText()).replace(/\s+/g, " ").trim();
  if (state.total === 0) {
    assert.equal(text, "Assistant");
    assert.equal(await pill.locator("[data-assistant-entry-dot]").count(), 0);
  } else {
    assert.equal(text, `Assistant · ${state.total > 99 ? "99+" : state.total}`);
    assert.equal(await pill.locator("[data-assistant-entry-dot]").getAttribute("data-assistant-entry-dot"), state.level);
  }
  assert.equal(await pill.getAttribute("data-level"), state.level);

  // The breakdown on hover.
  await pill.hover();
  const pop = pg.locator("[data-assistant-entry-popover]");
  await pop.waitFor({ timeout: 10000 });
  const popBox = await rect(pop);
  assert.equal(Math.round(popBox.width), 268);
  assert.ok(popBox.bottom <= box.top, `${name}: popover opens above the pill`);
  assert.ok(popBox.right <= 1280 && popBox.left >= 0, `${name}: popover is on screen`);
  for (const h of await pop.locator("[data-assistant-entry-row]").evaluateAll((els) => els.map((e) => parseFloat(getComputedStyle(e).height)))) assert.equal(h, 30);
  assert.equal(await pop.locator("[data-assistant-entry-open-total]").innerText(), state.total ? `${state.total} open` : "All clear");
  assert.equal(await pop.locator("[data-assistant-entry-row='decisions']").getAttribute("data-count"), String(state.dec));
  assert.equal(await pop.locator("[data-assistant-entry-row='replies']").getAttribute("data-count"), String(state.replies));
  assert.equal(await pop.locator("[data-assistant-entry-row='reports']").getAttribute("data-count"), String(state.rpt));
  assert.equal(await pop.locator("[data-assistant-entry-new]").count(), state.total ? 1 : 0, `${name}: the "new since" line`);
  assert.equal(await pop.locator("[data-assistant-entry-urgent]").count(), state.urg ? 1 : 0);
  assert.equal(await pop.getByRole("button", { name: /mark all|mark .*seen|dismiss all|clear all/i }).count(), 0, "nothing clears or marks seen here");
  assert.equal(await cssHeight(pop.locator("[data-assistant-entry-open-assistant]")), 28);
  if (!BEFORE) {
    assert.equal(await cssHeight(pop.locator("[data-assistant-entry-open-waiting]")), 28);
    assert.equal(await pop.locator("[data-assistant-entry-open-waiting]").innerText(), "Open Waiting on you");
    const buttonBoxes = [await rect(pop.locator("[data-assistant-entry-open-assistant]")), await rect(pop.locator("[data-assistant-entry-open-waiting]"))];
    assert.ok(buttonBoxes[0].bottom <= buttonBoxes[1].top, `${name}: the two buttons do not overlap`);
    assert.ok(buttonBoxes.every((b) => b.left >= popBox.left && b.right <= popBox.right), `${name}: both buttons sit inside the popover`);
  }
  if (shots) await pg.screenshot({ path: join(shots, `${scheme}-desktop-${name}-popover.png`) });
  await pg.mouse.move(2, 2);
  await pop.waitFor({ state: "detached", timeout: 10000 });
  if (shots) await pg.screenshot({ path: join(shots, `${scheme}-desktop-${name}.png`) });
  results.push(`${scheme} desktop ${name}: ${text} / ${state.level} / ${Math.round(box.width)}px`);
  return pg;
}

async function runPhone(scheme, name, state, width) {
  seed(state);
  const pg = await newPage("phone", scheme, state, width);
  // An open tab, so the nav row has its current-tab button (the cell takes room from its title).
  await pg.goto(`${base}/project/alpha/assistant`);
  const pill = pg.locator("[data-assistant-entry-mobile]");
  await pill.waitFor({ timeout: 45000 });
  await clean(pg);
  await waitFor(`${name}: counts arrive`, async () => Number(await pill.getAttribute("data-waiting")) === state.total);
  assert.equal(await pg.locator("[data-status-bar]:visible").count(), 0, "no status bar on a phone");
  const nav = await rect(pg.locator("nav.fixed"));
  const box = await rect(pill);
  const title = await rect(pg.locator("nav.fixed button.flex-1 span.truncate"));
  const label = `${name} phone ${width}`;
  if (!BEFORE) {
    assert.equal(await cssHeight(pill), 48, `${label}: cell height`);
    assert.equal(Math.round(box.width), 36, `${label}: cell width`);
    assert.ok(Math.abs(box.right - width) <= 1, `${label}: cell is at the right end`);
    assert.ok(box.top >= nav.top - 0.5 && box.bottom <= nav.bottom + 0.5, `${label}: cell sits inside the nav`);
    // The glyph, the total and the dot are stacked, never on top of each other, never outside the cell.
    const kids = await pill.evaluate((el) => Array.from(el.children).map((c) => { const r = c.getBoundingClientRect(); return { top: r.top, bottom: r.bottom, left: r.left, right: r.right }; }));
    for (let i = 1; i < kids.length; i++) assert.ok(kids[i].top >= kids[i - 1].bottom - 0.5, `${label}: the total sits under the glyph`);
    for (const k of kids) assert.ok(k.left >= box.left - 0.5 && k.right <= box.right + 0.5 && k.top >= box.top - 0.5 && k.bottom <= box.bottom + 0.5, `${label}: nothing sticks out of the cell`);
    const inner = await pill.locator("[data-assistant-entry-stack] > *").evaluateAll((els) => els.map((c) => { const r = c.getBoundingClientRect(); return { left: r.left, right: r.right }; }));
    for (let i = 1; i < inner.length; i++) assert.ok(inner[i].left >= inner[i - 1].right - 0.5, `${label}: the dot does not cover the total`);
    // The current tab keeps room for its title next to the cell.
    assert.ok(title.width >= 38, `${label}: the tab title keeps ${title.width}px`);
    assert.equal((await pill.innerText()).trim(), state.total ? (state.total > 99 ? "99+" : String(state.total)) : "");
    assert.equal(await pill.getAttribute("data-level"), state.level);
  }
  // The Menu button has no badge and no count in its name.
  assert.equal(await pg.locator('button[aria-label="Open menu"]').count(), 1);
  assert.equal(await pg.locator("[data-menu-waiting]").count(), 0);

  await pill.tap();
  const sheet = pg.locator("[data-assistant-entry-sheet]");
  await sheet.waitFor({ timeout: 10000 });
  for (const h of await sheet.locator("[data-assistant-entry-row]").evaluateAll((els) => els.map((e) => parseFloat(getComputedStyle(e).height)))) assert.equal(h, 36);
  assert.equal(await sheet.locator("[data-assistant-entry-open-total]").innerText(), state.total ? `${state.total} open` : "All clear");
  assert.equal(await sheet.locator("[data-assistant-entry-row='decisions']").getAttribute("data-count"), String(state.dec));
  assert.equal(await sheet.locator("[data-assistant-entry-row='replies']").getAttribute("data-count"), String(state.replies));
  assert.equal(await sheet.locator("[data-assistant-entry-row='reports']").getAttribute("data-count"), String(state.rpt));
  assert.equal(await sheet.getByRole("button", { name: /mark all|mark .*seen|dismiss all|clear all/i }).count(), 0);
  assert.equal(await cssHeight(sheet.locator("[data-assistant-entry-open-assistant]")), 26);
  if (!BEFORE) {
    assert.equal(await cssHeight(sheet.locator("[data-assistant-entry-open-waiting]")), 26);
    const bb = [await rect(sheet.locator("[data-assistant-entry-open-assistant]")), await rect(sheet.locator("[data-assistant-entry-open-waiting]"))];
    assert.ok(bb[0].right <= bb[1].left && bb.every((b) => b.left >= 0 && b.right <= width), `${label}: the two sheet buttons sit side by side on screen`);
    // Neither label is cut off.
    for (const sel of ["open-assistant", "open-waiting"]) assert.ok(await sheet.locator(`[data-assistant-entry-${sel}]`).evaluate((e) => e.scrollWidth <= e.clientWidth), `${label}: ${sel} label fits`);
  }
  await pg.waitForTimeout(400);
  if (shots) await pg.screenshot({ path: join(shots, `${scheme}-phone${width}-${name}-sheet.png`) });
  await pg.mouse.click(Math.round(width / 2), 60);
  await sheet.waitFor({ state: "detached", timeout: 10000 });
  if (shots) await pg.screenshot({ path: join(shots, `${scheme}-phone${width}-${name}.png`) });
  results.push(`${scheme} phone ${width} ${name}: ${((await pill.innerText()).trim().replace(/\s+/g, " ")) || "(glyph)"} / ${state.level} / ${Math.round(box.width)}x${Math.round(box.height)}px, tab title keeps ${Math.round(title.width)}px`);
  return pg;
}

for (const scheme of ["light", "dark"]) {
  for (const [name, state] of Object.entries(STATES)) {
    await (await runDesktop(scheme, name, state)).context().close();
    for (const width of PHONE_WIDTHS) await (await runPhone(scheme, name, state, width)).context().close();
  }
}

// ---- behaviour, on the 120-item state
const S = STATES.s120;
seed(S);
{
  const pg = await newPage("desktop", "light", S);
  await pg.goto(`${base}/project/alpha`);
  const pill = pg.locator("[data-assistant-status]");
  await waitFor("counts", async () => (await pill.count()) && Number(await pill.getAttribute("data-waiting")) === S.total);
  await clean(pg);
  // The rail has no Assistant button, and nothing in the page keeps the old split counts.
  assert.equal(await pg.locator("[data-waiting-split]:visible").evaluateAll((els) => els.filter((e) => e.closest("[data-rail-util], aside")).length), 0);
  // Ctrl+J shows the side panel, the pill's click hides it again, Ctrl+J once more shows it; hidden leaves no strip.
  await pg.keyboard.press("Control+J");
  await pg.locator("[data-assistant-dock]").waitFor({ timeout: 15000 });
  await pill.click();
  await pg.locator("[data-assistant-dock]").waitFor({ state: "detached", timeout: 15000 });
  assert.equal(await pg.locator("[data-assistant-dock-strip]").count(), 0, "no strip is left when the panel is hidden");
  await pill.click();
  await pg.locator("[data-assistant-dock]").waitFor({ timeout: 15000 });
  // The breakdown's button opens (shows) the Assistant too.
  await pill.click();
  await pg.locator("[data-assistant-dock]").waitFor({ state: "detached", timeout: 15000 });
  await pg.mouse.move(2, 2);
  await pill.hover();
  await pg.locator("[data-assistant-entry-open-assistant]").click();
  await pg.locator("[data-assistant-dock]").waitFor({ timeout: 15000 });

  // Each row opens the Waiting window on its own filter; the header opens it on every kind.
  const seen = [];
  for (const [kind, expected] of [["decisions", S.dec], ["reports", S.rpt], ["button", S.dec + S.rpt], [null, S.dec + S.rpt]]) {
    await pill.hover();
    const pop = pg.locator("[data-assistant-entry-popover]");
    await pop.waitFor({ timeout: 10000 });
    const target = kind === "button" ? pop.locator("[data-assistant-entry-open-waiting]")
      : kind ? pop.locator(`[data-assistant-entry-row='${kind}']`) : pop.locator("[data-assistant-entry-header]");
    await target.click();
    await pop.waitFor({ state: "detached", timeout: 10000 });
    const rows = await waitingRowsOf(pg);
    assert.ok(rows > 0, `${kind ?? "header"}: the Waiting window lists cards`);
    // The list is virtual-free but may be paged: it never lists more than the filter holds.
    assert.ok(rows <= expected, `${kind ?? "header"}: ${rows} rows for ${expected} cards`);
    // The button, pressed while the window shows only reports, widens it to every kind.
    if (kind === "button") assert.ok(rows > S.rpt, `the Waiting button lists every kind (${rows} rows)`);
    if (kind === "decisions") assert.equal(await pg.locator("[data-waiting-item]:visible", { hasText: /Report \d+/ }).count(), 0, "decisions filter lists no report");
    if (kind === "reports") assert.equal(await pg.locator("[data-waiting-item]:visible", { hasText: /Decision \d+/ }).count(), 0, "reports filter lists no decision");
    seen.push(`${kind ?? "all"}=${rows}`);
    await pg.mouse.move(2, 2);
  }
  // Opening the Waiting window is "looked at": the new-since line is gone afterwards.
  await pill.hover();
  await pg.locator("[data-assistant-entry-popover]").waitFor({ timeout: 10000 });
  assert.equal(await pg.locator("[data-assistant-entry-new]").count(), 0, "seen once the Waiting window was opened");
  results.push(`waiting window rows by entry: ${seen.join(", ")}`);
  await pg.context().close();
}
{
  // Phone: the drawer has no Assistant tile; a sheet row opens the Waiting window.
  const pg = await newPage("phone", "light", S);
  await pg.goto(`${base}/project/alpha`);
  const pill = pg.locator("[data-assistant-entry-mobile]");
  await waitFor("counts", async () => (await pill.count()) && Number(await pill.getAttribute("data-waiting")) === S.total);
  await clean(pg);
  await pg.locator('button[aria-label="Open menu"]').tap();
  const drawer = pg.locator("[data-drawer-tile]").first();
  await pg.getByText("Schedules", { exact: true }).first().waitFor({ timeout: 15000 });
  assert.equal(await pg.getByText("Assistant", { exact: true }).locator("visible=true").count(), 0, "no Assistant tile in the drawer");
  void drawer;
  await pg.mouse.click(380, 400);
  await pg.waitForTimeout(500);
  await pill.tap();
  await pg.locator("[data-assistant-entry-sheet] [data-assistant-entry-row='reports']").tap();
  const rows = await waitingRowsOf(pg);
  assert.ok(rows > 0 && rows <= S.rpt);
  results.push(`phone waiting rows from the sheet's reports row: ${rows}`);
  await pg.context().close();
}

assert.deepEqual(pageErrors, []);
console.log(results.join("\n"));
console.log("ok");
} finally {
  await browser?.close();
  server.kill();
  console.log(`Stopped scratch server PID: ${server.pid}`);
}
