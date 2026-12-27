// Scratch-server E2E for "Answered, waiting for the manager" in Waiting on you: a card answered in words is out of the list and
// its counts, and waits in a folded section with what the user typed, when, and how the wait stands, until a card answers it;
// a row opens the card to read. Desktop and a 390px phone, with screenshots.
// Usage: PORT=<odd> PLAYWRIGHT_MODULE=<index.mjs> CHROME=<chrome.exe> PPM_RS_BINARY=<exe> PPM_RS_WEB=<dist/web> node waiting-awaiting-section-e2e.mjs <out dir>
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
const idOf = (n) => `00000000-0000-4000-8000-${String(n + 700).padStart(12, "0")}`;
const OPTIONS = [{ id: "a", label: "Yes" }, { id: "b", label: "No" }];
const LONG_BODY = "A paragraph long enough to make the request scroll. ".repeat(80);
const waitFor = async (what, fn, ms = 30000) => {
  for (const until = Date.now() + ms; Date.now() < until;) { if (await fn()) return; await new Promise((r) => setTimeout(r, 150)); }
  assert.fail("Timed out: " + what);
};
function seed() {
  sql("DELETE FROM assistant_card_replies"); sql("DELETE FROM assistant_cards");
  const at = (age) => Date.now() - age * MIN;
  const answered = (age) => esc(JSON.stringify({ by: "user", channel: "ppm", at: at(age), note: "You replied in PPM" }));
  sql(`INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,created_at,updated_at) VALUES('${idOf(1)}','needs_decision','${esc(project)}','${manager}','Still waiting on you','Body','${esc(JSON.stringify({ options: OPTIONS, rev: 1 }))}','open',${at(60)},${at(60)})`);
  for (const [n, title, age, words, state] of [[2, "Release notes for 0.27", 30, "Ủa đợt này ko có new feature gì à?", "pending"], [3, "Deploy the pilot box?", 50, "Which machine, the Mac or the NAS?", "blocked"]]) {
    sql(`INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,answer_json,created_at,updated_at) VALUES('${idOf(n)}','needs_decision','${esc(project)}','${manager}','${esc(title)}','Body of ${n}','${esc(JSON.stringify({ options: OPTIONS, rev: 1 }))}','answered','${answered(age - 5)}',${at(age)},${at(age - 5)})`);
    // Due tomorrow: nothing reminds or files an answer while the test runs.
    sql(`INSERT INTO assistant_card_replies(id,card_id,session_id,origin_json,reply,state,created_at,updated_at,due_at) VALUES('r${n}','${idOf(n)}','${manager}','{"channel":"ppm"}','${esc(words)}','${state}',${at(age - 5)},${at(age - 5)},${Date.now() + 24 * 60 * MIN})`);
  }
}

browser = await chromium.launch({ executablePath: need("CHROME"), headless: true });
const errors = [];
for (const [device, width, height] of [["desktop", 1440, 900], ["phone", 390, 844]]) {
  seed();
  const ctx = await browser.newContext({ viewport: { width, height }, serviceWorkers: "block" });
  await ctx.addInitScript(({ t }) => {
    localStorage.setItem("ppm-auth-token", t);
    localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", completed: [], skipped: [] }));
  }, { t: token });
  const pg = await ctx.newPage();
  pg.on("pageerror", (e) => errors.push(`${device}: ${e}`));
  await pg.goto(base + "/waiting");
  const win = pg.locator("[data-waiting-window]:visible");
  await win.waitFor({ timeout: 45000 });
  const shot = (name) => pg.screenshot({ path: join(out, `${device}-${name}.png`) });
  await waitFor("one waiting row", async () => (await win.locator("[data-waiting-item]").count()) === 1);
  if (width < 768 && await win.getByRole("button", { name: "Back to the list" }).isVisible().catch(() => false)) await win.getByRole("button", { name: "Back to the list" }).click();
  const section = win.locator("[data-waiting-awaiting]");
  await section.waitFor();
  const head = await section.locator("[data-waiting-awaiting-toggle]").textContent();
  assert.ok(head.includes("Answered, waiting for the manager") && head.includes("2"), `folded, with its count: ${head}`);
  assert.equal(await section.locator("[data-awaiting-card]").count(), 0, "folded until opened");
  assert.equal(await win.locator("[data-waiting-item]").count(), 1, "the answered cards are not in the waiting list");
  await shot("awaiting-folded");
  await section.locator("[data-waiting-awaiting-toggle]").click();
  await waitFor("two rows", async () => (await section.locator("[data-awaiting-card]").count()) === 2);
  assert.deepEqual(await section.locator("[data-awaiting-card]").evaluateAll((els) => els.map((e) => e.getAttribute("data-awaiting-card"))), [idOf(3), idOf(2)], "the oldest reply first");
  const row = section.locator(`[data-awaiting-card="${idOf(2)}"]`);
  assert.ok((await row.innerText()).includes("Ủa đợt này ko có new feature gì à?"), "what the user typed");
  assert.match(await row.locator("[data-awaiting-state]").innerText(), /\d\d:\d\d · Waiting for the manager/);
  assert.equal(await section.locator(`[data-awaiting-card="${idOf(3)}"] [data-awaiting-state]`).getAttribute("data-awaiting-state"), "blocked");
  assert.ok(await win.evaluate((el) => el.scrollWidth <= el.clientWidth + 1), "no sideways scroll");
  for (const box of await section.locator("[data-awaiting-card]").evaluateAll((els) => els.map((e) => e.getBoundingClientRect().height))) assert.ok(box < 80, "rows stay compact");
  await shot("awaiting-open");
  await row.click();
  await waitFor("the card opens", async () => (await win.locator("[data-waiting-detail]").getAttribute("data-waiting-detail").catch(() => null)) === idOf(2));
  assert.ok((await win.locator("[data-finished-card]").innerText()).includes("the manager's answer comes as a new card"), "it says what comes next");
  assert.ok((await win.locator("[data-waiting-detail]").innerText()).includes("Ủa đợt này ko có new feature gì à?"), "the reply on the card");
  await shot("awaiting-card");
  // The answered card's bottom row (its actions and reply field) is shown whole, inside the detail and the screen: the line
  // above the card must not push it down out of sight.
  const fit = await win.locator("[data-waiting-detail]").evaluate((detail) => {
    const pane = detail.getBoundingClientRect();
    const row = detail.querySelector("[data-card-actions]")?.getBoundingClientRect();
    return row ? { paneBottom: pane.bottom, rowTop: row.top, rowBottom: row.bottom, screen: window.innerHeight } : null;
  });
  assert.ok(fit, "the card has its bottom row");
  console.log(`${device}: detail ends at ${fit.paneBottom}px, the bottom row runs ${fit.rowTop}-${fit.rowBottom}px, screen ${fit.screen}px`);
  assert.ok(fit.rowBottom <= fit.paneBottom + 0.5 && fit.rowBottom <= fit.screen + 0.5 && fit.rowTop < fit.rowBottom, `the bottom row is shown whole: ${JSON.stringify(fit)}`);
  // A card answers the reply: the row leaves the section.
  sql(`INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,created_at,updated_at) VALUES('${idOf(4)}','done','${esc(project)}','${manager}','Two new features this round','Body','${esc(JSON.stringify({ replyTo: { cardId: idOf(2), replyId: "r2", title: "Release notes for 0.27" } }))}','open',${Date.now()},${Date.now()})`);
  await pg.reload();
  await win.waitFor({ timeout: 45000 });
  if (width < 768 && await win.getByRole("button", { name: "Back to the list" }).isVisible().catch(() => false)) await win.getByRole("button", { name: "Back to the list" }).click();
  await waitFor("one left in the section", async () => (await win.locator("[data-waiting-awaiting-toggle]").textContent().catch(() => "")).includes("1"));
  assert.equal(await win.locator(`[data-awaiting-card="${idOf(2)}"]`).count(), 0, "answered by a card: gone from the section");
  await ctx.close();
}
assert.deepEqual(errors, [], "page errors");
console.log("PASS waiting-awaiting-section: desktop + phone, answered cards wait in a folded section, not counted, a row opens the card, an answer card takes it out");
} finally {
  await browser?.close().catch(() => {});
  try { process.kill(server.pid, "SIGTERM"); } catch { /* gone */ }
}
