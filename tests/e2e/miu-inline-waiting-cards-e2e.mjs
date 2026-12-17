// A card that waits shows in the Assistant ("Miu") stream as a compact row, the Waiting chip carries
// an unseen dot, the row's button opens Waiting on you on that card, and answering there turns the
// row finished and clears the dot. Desktop 1440 and phone 390, dark and light, isolated Rust server.
// PPM_RS_BINARY=<exe> PPM_RS_WEB=<web build> PLAYWRIGHT_MODULE=<playwright-core/index.mjs>
// CHROME=<chrome> CLAUDE_CLI=<claude> PORT=<odd scratch port> node this-file.mjs <fresh out dir>
// CLAUDE_CLI enables the chat footer (the chip); its API points at a closed port, so no model is contacted.
// Requires Node with node:sqlite. All DB access is inside the fresh scratch output folder.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { chmodSync, copyFileSync, mkdirSync, symlinkSync } from "node:fs";
import { join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { pathToFileURL } from "node:url";

const out = resolve(process.argv[2] ?? assert.fail("out dir"));
const need = (k) => process.env[k] || assert.fail(k + " is not set");
const port = Number(need("PORT"));
assert.ok(port % 2 === 1 && ![3210, 8080, 8081, 8291, 3291, 8451].includes(port), "an odd scratch port");
const modulePath = need("PLAYWRIGHT_MODULE");
const { chromium } = await import(modulePath.startsWith("file:") ? modulePath : pathToFileURL(modulePath).href);

const home = join(out, "home"), rsHome = join(out, "rust"), bin = join(out, "bin"), alpha = join(out, "alpha");
for (const d of [home, rsHome, bin, alpha]) mkdirSync(d, { recursive: true });
const executable = join(bin, process.platform === "win32" ? "ppm-server.exe" : "ppm-server");
copyFileSync(need("PPM_RS_BINARY"), executable);
chmodSync(executable, 0o755);
symlinkSync(need("PPM_RS_WEB"), join(bin, "web"), process.platform === "win32" ? "junction" : "dir");
const env = { HOME: home, PPM_RS_HOME: rsHome, PPM_RS_PORT: String(port), SHELL: "/bin/bash", LANG: "C.UTF-8", PATH: "/usr/bin:/bin" };
if (process.platform === "win32") Object.assign(env, { SystemRoot: process.env.SystemRoot, WINDIR: process.env.WINDIR, PATH: process.env.PATH, TEMP: home, TMP: home, USERPROFILE: home });
Object.assign(env, { PPM_RS_CLAUDE_CLI: need("CLAUDE_CLI"), ANTHROPIC_BASE_URL: "http://127.0.0.1:9", ANTHROPIC_API_KEY: "fixture-only-key", CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: "1" });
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
assert.equal((await call("POST", "/api/projects", { path: alpha, name: "alpha" }))[0], 201);
const [, created] = await call("POST", "/api/project/alpha/chat/sessions", { providerId: "claude", title: "alpha manager" });
const manager = created.data.id;
assert.ok((await call("PUT", "/api/assistant/managers/alpha", { sessionId: manager }))[0] < 300);
for (const intro of (await call("GET", "/api/feature-intros"))[1]?.data?.pending ?? []) await call("POST", "/api/feature-intros/" + encodeURIComponent(intro.id) + "/answer", { answer: "off" });

const esc = (s) => s.replaceAll("'", "''");
const MIN = 60_000;
const idOf = (n) => `00000000-0000-4000-8000-${String(n).padStart(12, "0")}`;
const OLD = idOf(1), DUMMY = idOf(2), FRESH = idOf(3), FRESH_REPORT = idOf(4);
const insert = (id, kind, title, at, pay = {}) =>
  sql(`INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,created_at,updated_at) VALUES('${id}','${kind}','${esc(alpha)}','${manager}','${esc(title)}','','${esc(JSON.stringify(pay))}','open',${at},${at})`);
const options = { options: [{ id: "merge", label: "Merge now" }, { id: "wait", label: "Wait for review" }], rev: 1 };
function seed() {
  sql("DELETE FROM assistant_cards");
  insert(OLD, "needs_decision", "Should the preview open in dark mode?", Date.now() - 30 * MIN, options);
  insert(DUMMY, "done", "Docs updated", Date.now() - 20 * MIN);
}
const waitFor = async (what, fn, ms = 45000) => {
  for (const until = Date.now() + ms; Date.now() < until;) { const v = await fn(); if (v) return v; await new Promise((r) => setTimeout(r, 150)); }
  assert.fail("Timed out: " + what);
};
const near = (actual, expected, what) => assert.ok(Math.abs(actual - expected) < 0.6, `${what}: ${actual} != ${expected}`);

browser = await chromium.launch({ executablePath: need("CHROME"), headless: true });
const errors = [];
for (const theme of ["dark", "light"]) for (const [device, width, height] of [["desktop", 1440, 900], ["phone", 390, 844]]) {
  const name = `${device}-${theme}`, phone = width < 768;
  await call("PUT", "/api/settings/theme", { style: "aurora", mode: theme });
  seed();
  const ctx = await browser.newContext({ viewport: { width, height }, serviceWorkers: "block" });
  await ctx.addInitScript(({ t, theme }) => {
    try {
      if (window.top !== window) return;
      localStorage.setItem("ppm-auth-token", t);
      localStorage.setItem("ppm-settings", JSON.stringify({ themeStyle: "aurora", themeMode: theme }));
      localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", completed: [], skipped: [] }));
    } catch { /* opaque origin */ }
  }, { t: token, theme });
  const pg = await ctx.newPage();
  pg.on("pageerror", (e) => errors.push(`${name}: ${e}`));
  await pg.goto(`${base}/project/alpha/assistant`);
  const chip = pg.locator("[data-waiting-chip]:visible").first();
  const row = (id) => pg.locator(`[data-waiting-stream-row="${id}"]`);
  const finished = (id) => pg.locator(`[data-answered-card="${id}"]`);
  const dot = pg.locator("[data-waiting-unseen-dot]");
  const shot = (suffix) => pg.screenshot({ path: join(out, `${name}-${suffix}.png`) });
  await chip.waitFor({ timeout: 45000 });
  await waitFor("the old waiting card is a row in the stream", async () => (await row(OLD).count()) === 1);

  // ---- a card that was already waiting before the first visit does not raise the dot
  assert.equal(await dot.count(), 0, "no dot for a card that was waiting before the page opened");
  assert.equal(await chip.getAttribute("data-waiting-count"), "2");
  await shot("1-before-new-card");

  // ---- a card arrives while the page is open: a row appears in the stream and the chip shows the dot
  await new Promise((r) => setTimeout(r, 1100));
  insert(FRESH, "needs_decision", "Which provider should we use for ID checks?", Date.now(), options);
  // The server announces counts when a card changes; this one is the dismissal of the report.
  assert.equal((await call("POST", `/api/assistant/cards/${DUMMY}/dismiss`, {}))[0], 200);
  await waitFor("a row for the new card", async () => (await row(FRESH).count()) === 1);
  await waitFor("the unseen dot", async () => (await dot.count()) === 1);
  assert.ok(await chip.evaluate((e) => e.hasAttribute("data-waiting-unseen")), "the chip is marked unseen");
  assert.match(await chip.getAttribute("aria-label"), /new since you last looked/);
  assert.equal(await dot.evaluate((e) => e.parentElement.tagName), "SPAN", "the dot sits on the bell, inside the chip");
  const chipBox = await chip.boundingBox(), dotBox = await dot.boundingBox();
  assert.ok(dotBox.x >= chipBox.x && dotBox.y >= chipBox.y - 0.5 && dotBox.x + dotBox.width <= chipBox.x + chipBox.width + 0.5, "the dot is not cut off by the chip's edge");
  assert.equal(await row(OLD).count(), 1, "the earlier card is still drawn once");
  assert.equal(await finished(DUMMY).count(), 0, "a dismissed report is no row");

  // ---- the row: what it names, one button, no answering inline, the shared button heights
  const fresh = row(FRESH);
  const text = await fresh.innerText();
  for (const part of ["Which provider should we use for ID checks?", "alpha", "Decision"]) assert.ok(text.includes(part), `row says ${part}`);
  assert.equal(await fresh.locator("button").count(), 1, "one button");
  assert.equal(await fresh.locator("textarea, input").count(), 0, "nothing is answered in the stream");
  assert.equal(await fresh.getByRole("button", { name: /^Answer in Waiting on you/ }).count(), 1);
  near(await fresh.locator("button").evaluate((e) => e.getBoundingClientRect().height), phone ? 26 : 28, "row button height");
  assert.ok(await fresh.evaluate((e) => e.scrollWidth <= e.clientWidth + 1), "the row does not overflow");
  await fresh.scrollIntoViewIfNeeded();
  await shot("2-new-card-row-and-dot");

  // ---- the button opens Waiting on you on that card, and opening clears the dot
  await fresh.locator("button").click();
  const win = pg.locator("[data-waiting-window]:visible");
  await win.waitFor({ timeout: 20000 });
  await waitFor("the window shows the new card", async () => (await win.locator("[data-waiting-detail]").getAttribute("data-waiting-detail").catch(() => null)) === FRESH);
  assert.equal(await dot.count(), 0, "opening Waiting on you clears the dot");
  await shot("3-waiting-window-on-card");

  // ---- answering there turns the row finished (and it never goes back to waiting)
  const toast = () => pg.locator("[data-waiting-toast]").innerText().catch(() => "");
  const detail = win.locator("[data-waiting-detail]");
  await detail.locator('[data-question-option="0"]').click();
  await waitFor("answered toast", async () => (await toast()).includes("Answered “Merge now”"));
  await waitFor("the row turns finished once the answer is sent", async () => (await row(FRESH).count()) === 0 && (await finished(FRESH).count()) === 1, 30000);
  assert.equal(await row(OLD).count(), 1, "the other waiting card is still a row");
  assert.equal(await dot.count(), 0, "answering leaves the dot clear");
  assert.match(await finished(FRESH).innerText(), /Merge now|Answered|Chose/);
  // Close the window so the stream is on screen (a phone shows the window as a tab).
  if (phone) await pg.goto(`${base}/project/alpha/assistant`); else await pg.keyboard.press("Escape");
  await finished(FRESH).first().waitFor({ timeout: 20000 });
  await finished(FRESH).first().scrollIntoViewIfNeeded();
  await shot("4-answered-row-finished");

  // ---- changed somewhere else: a report that arrives and is dismissed elsewhere turns finished too
  await new Promise((r) => setTimeout(r, 1100));
  insert(FRESH_REPORT, "failed", "Preview build did not finish", Date.now());
  assert.equal((await call("POST", `/api/assistant/cards/${OLD}/dismiss`, {}))[0], 200, "dismissed from outside the page");
  await waitFor("the outside dismissal turns the old row finished", async () => (await row(OLD).count()) === 0 && (await finished(OLD).count()) === 1);
  await waitFor("the new report is a row and raises the dot", async () => (await row(FRESH_REPORT).count()) === 1 && (await dot.count()) === 1);
  assert.equal(await row(FRESH_REPORT).getByRole("button", { name: /^Read in Waiting on you/ }).count(), 1, "a report's button says Read");
  await shot("5-outside-change");
  await ctx.close();
}
assert.deepEqual(errors, [], "no page errors");
console.log("PASS miu-inline-waiting-cards: desktop + phone, dark + light: row appears, dot raises and clears, button opens the card, answers and outside changes finish the row");
} finally {
  if (browser) await browser.close();
  // The scratch server is a child process: left running it keeps this script alive after the last check.
  try { server.kill(); } catch { /* gone */ }
}
