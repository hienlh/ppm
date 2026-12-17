// Scratch-server E2E for multi-select decision cards (ppm/368): the tiles tick and send nothing, "Send (N)" counts them and is on only
// while the count fits the card's limits, a set holding a choice that cannot be undone asks once before it goes, the answer is stored with
// every option that was sent, and the server refuses a single choice or a count outside the limits. Desktop and a 390px phone.
// Usage: PORT=<odd> PLAYWRIGHT_MODULE=<index.mjs> CHROME=<chrome.exe> PPM_RS_BINARY=<exe> PPM_RS_WEB=<dist/web> node multi-select-card-e2e.mjs <out dir>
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
const idOf = (n) => `00000000-0000-4000-8000-${String(n + 900).padStart(12, "0")}`;
const waitFor = async (what, fn, ms = 30000) => {
  for (const until = Date.now() + ms; Date.now() < until;) { if (await fn()) return; await new Promise((r) => setTimeout(r, 150)); }
  assert.fail("Timed out: " + what);
};
const OPTIONS = [
  { id: "a", label: "Fix the parser", description: "Fixes the parser now." },
  { id: "b", label: "Fix the cache", description: "Fixes the cache now." },
  { id: "c", label: "Drop the old table", description: "Deletes the old table for good.", irreversible: true },
];
const SAFE = OPTIONS.slice(0, 2);
function seed() {
  sql("DELETE FROM assistant_card_replies"); sql("DELETE FROM assistant_cards");
  const cards = [
    [1, "Which fixes ship tonight", { options: OPTIONS, multiple: true, min: 1, max: 2, rev: 1 }],
    [2, "Which reviewers join Thursday", { options: SAFE, multiple: true, min: 1, max: 2, rev: 1 }],
  ];
  for (const [n, title, payload] of cards) {
    const at = Date.now() - n * 60_000;
    sql(`INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,created_at,updated_at) VALUES('${idOf(n)}','needs_decision','${esc(project)}','${manager}','${esc(title)}','${esc("Body of " + title)}','${esc(JSON.stringify(payload))}','open',${at},${at})`);
  }
}
const answer = (n) => JSON.parse(sql(`SELECT answer_json FROM assistant_cards WHERE id='${idOf(n)}'`) ?? "null");
const status = (n) => sql(`SELECT status FROM assistant_cards WHERE id='${idOf(n)}'`);

browser = await chromium.launch({ executablePath: need("CHROME"), headless: true });
const errors = [];
for (const [device, width, height] of [["desktop", 1440, 900], ["phone", 390, 844]]) {
  const phone = width < 768;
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
  await waitFor("two rows", async () => (await win.locator("[data-waiting-item]").count()) === 2);
  const detail = win.locator("[data-waiting-detail]");
  const detailId = () => detail.getAttribute("data-waiting-detail");
  const open = async (n) => {
    if (phone && await win.getByRole("button", { name: "Back to the list" }).isVisible().catch(() => false)) await win.getByRole("button", { name: "Back to the list" }).click();
    await win.locator(`[data-waiting-item="${idOf(n)}"]`).first().click();
    await waitFor("detail " + n, async () => (await detailId()) === idOf(n));
  };
  const tiles = () => detail.locator("[data-question-option]");
  const send = () => detail.locator("[data-waiting-act='send-answers']");
  const shot = (name) => pg.screenshot({ path: join(out, `${device}-${name}.png`) });

  // ---- the set with a choice that cannot be undone: tiles tick, nothing is sent, the limits switch the button
  await open(1);
  assert.equal(await tiles().count(), 3, "three tiles");
  assert.equal((await detail.locator("[data-multi-hint]").innerText()).trim().toLowerCase(), "choose up to 2");
  assert.ok((await send().innerText()).includes("Send (0)"));
  assert.equal(await send().isDisabled(), true, "nothing ticked: Send is off");
  await tiles().nth(0).click();
  await tiles().nth(1).click();
  assert.ok((await send().innerText()).includes("Send (2)"));
  assert.equal(await send().isDisabled(), false);
  await tiles().nth(2).click();
  assert.ok((await send().innerText()).includes("Send (3)"));
  assert.equal(await send().isDisabled(), true, "three is over the card's max of two");
  await shot("over-max");
  await tiles().nth(1).click();
  assert.ok((await send().innerText()).includes("Send (2)"));
  assert.deepEqual(await tiles().evaluateAll((els) => els.map((e) => e.getAttribute("aria-pressed"))), ["true", "false", "true"]);
  assert.equal(status(1), "open", "ticking decides nothing");
  assert.equal(answer(1), null);
  await shot("ticked");
  // the server refuses what the screen would not send: one option on a multi-select card, and a count past the max
  assert.equal((await call("POST", `/api/assistant/cards/${idOf(1)}/choose`, { optionId: "a", rev: 1 }))[0], 400, "a single choice on a multi-select card");
  const over = await call("POST", `/api/assistant/cards/${idOf(1)}/choose`, { optionIds: ["a", "b", "c"], rev: 1, confirmed: true });
  assert.equal(over[0], 400);
  assert.equal(over[1]?.error ?? over[1]?.data?.error, "choice_count", JSON.stringify(over[1]));
  assert.equal(status(1), "open");
  // Send asks once because "Drop the old table" cannot be undone
  await send().click();
  const confirm = detail.locator("[data-decision-confirm]");
  await confirm.waitFor();
  assert.ok((await confirm.innerText()).includes("This cannot be undone."), "the question says so");
  assert.equal(status(1), "open", "not sent before Yes");
  await shot("asks-once");
  // the second step has keys: Y confirms, N or Esc cancels, Enter never does (held or not), and a key in the first moments is ignored
  assert.deepEqual(await confirm.locator("kbd").allInnerTexts(), ["Y", "N"], "the caps are the keys");
  assert.equal(await confirm.evaluate((el) => document.activeElement === el), true, "focus is on the step, not on a button");
  await pg.keyboard.press("y"); // within the first 300 ms
  await pg.waitForTimeout(150);
  assert.equal(status(1), "open", "an early Y is ignored");
  await pg.waitForTimeout(400);
  await pg.keyboard.down("Enter");
  for (let i = 0; i < 5; i++) await pg.keyboard.down("Enter"); // auto-repeat of a held key
  await pg.keyboard.up("Enter");
  await pg.keyboard.press("Enter");
  await pg.waitForTimeout(300);
  assert.equal(status(1), "open", "Enter, held or doubled, does not confirm");
  assert.equal(await confirm.count(), 1, "the step is still there");
  await pg.keyboard.press("Escape");
  await waitFor("Esc cancels", async () => (await confirm.count()) === 0);
  assert.equal(status(1), "open", "cancelled: nothing sent");
  assert.equal(answer(1), null);
  assert.equal(await send().evaluate((el) => document.activeElement === el), true, "focus goes back to where it was (Send)");
  await send().click();
  await confirm.waitFor();
  await pg.waitForTimeout(400);
  await pg.keyboard.press("n");
  await waitFor("N cancels", async () => (await confirm.count()) === 0);
  assert.equal(status(1), "open", "N: nothing sent");
  await send().click();
  await confirm.waitFor();
  await pg.waitForTimeout(400);
  await pg.keyboard.press("y");
  await waitFor("answered", async () => status(1) === "answered");
  const a = answer(1);
  assert.deepEqual(a.choices.map((c) => c.id), ["a", "c"], "every option that was sent, in the card's order");
  assert.equal(a.choice.id, "a,c");
  assert.equal(a.choice.label, "Fix the parser, Drop the old table");
  await waitFor("the card leaves the list", async () => (await win.locator(`[data-waiting-item="${idOf(1)}"]`).count()) === 0);
  assert.equal(await detailId(), idOf(2), "the next card opens");

  // ---- a plain set goes at once, with no question
  assert.equal(await tiles().count(), 2);
  await tiles().nth(1).click();
  await tiles().nth(0).click();
  assert.ok((await send().innerText()).includes("Send (2)"));
  await send().click();
  await waitFor("second answered", async () => status(2) === "answered");
  assert.deepEqual(answer(2).choices.map((c) => c.id), ["a", "b"], "in the card's order, not the order they were ticked");
  assert.equal(await detail.locator("[data-decision-confirm]").count(), 0, "nothing to confirm");
  await shot("sent");
  await ctx.close();
}
assert.deepEqual(errors, [], "page errors");
console.log("PASS multi-select-card: desktop + phone, tiles tick and send nothing, limits switch Send (N), a risky set asks once, the answer holds every option sent");
} finally {
  await browser?.close().catch(() => {});
  try { process.kill(server.pid, "SIGTERM"); } catch { /* gone */ }
}
process.exit(0);
