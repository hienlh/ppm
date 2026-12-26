// Scratch-server E2E for "a reply answers its card" (ppm/364): the card leaves Waiting on you, the window never moves by itself,
// the next card in the walking order opens, a card that arrives (the answer card) never takes the screen, and the answer card shows the
// older card and the user's reply under "Previous card". Desktop and a 390px phone.
// A question typed on a card is a reply like any other: the card leaves Waiting on you and carries no "Waiting for result" frame. From the
// newest card of a chain the whole conversation reads back, each older card with what the user typed on it and when; a card that took
// the place of an older one (`supersedes`) leads back to it the same way.
// (the manager's own turn is not run here: the card PPM files for it is seeded as the server writes it.)
// Usage: PORT=<odd> PLAYWRIGHT_MODULE=<index.mjs> CHROME=<chrome.exe> PPM_RS_BINARY=<exe> PPM_RS_WEB=<dist/web> node reply-answer-card-e2e.mjs <out dir>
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
  const cards = [[1, "A first", 50, LONG_BODY], [2, "B second", 40, "Body of B"], [3, "C third", 30, LONG_BODY], [4, "D fourth", 20, "Body of D"]];
  for (const [n, title, age, body] of cards) {
    const at = Date.now() - age * MIN;
    sql(`INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,created_at,updated_at) VALUES('${idOf(n)}','needs_decision','${esc(project)}','${manager}','${esc(title)}','${esc(body)}','${esc(JSON.stringify({ options: OPTIONS, rev: 1 }))}','open',${at},${at})`);
  }
}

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
  await waitFor("four rows", async () => (await win.locator("[data-waiting-item]").count()) === 4);
  const detailId = () => win.locator("[data-waiting-detail]").getAttribute("data-waiting-detail");
  const rowCount = () => win.locator("[data-waiting-item]").count();
  const open = async (n) => {
    if (phone && await win.getByRole("button", { name: "Back to the list" }).isVisible().catch(() => false)) await win.getByRole("button", { name: "Back to the list" }).click();
    await win.locator(`[data-waiting-item="${idOf(n)}"]`).first().click();
    await waitFor("detail " + n, async () => (await detailId()) === idOf(n));
  };
  const shot = (name) => pg.screenshot({ path: join(out, `${device}-${name}.png`) });

  // ---- reading B, the user types a reply: B leaves Waiting on you at once and its neighbour in the walking order (C) opens, not the top (A)
  await open(2);
  const field = win.locator("[data-waiting-detail] [data-decision-reply]");
  await field.click();
  await field.fill("Why this one?");
  await pg.keyboard.press("Enter");
  await waitFor("B leaves the list", async () => (await win.locator(`[data-waiting-item="${idOf(2)}"]`).count()) === 0);
  // (three left; the card PPM files for the reply may already be the fourth, so at most four)
  assert.ok(await rowCount() <= 4, "the replied card is no longer waiting");
  assert.equal(await win.locator("[data-card-reply-requests]").count(), 0, "no 'Waiting for result' frame on any waiting card");
  assert.equal(await detailId(), idOf(3), "the next card in the walking order opens, not the first");
  assert.equal(sql(`SELECT status FROM assistant_cards WHERE id='${idOf(2)}'`), "answered", "the reply answered the card");
  // (the card is answered first and the reply request is written a moment later while the words are handed to the manager)
  let replyId = null;
  await waitFor("the reply is recorded", async () => { try { replyId = sql(`SELECT id FROM assistant_card_replies WHERE card_id='${idOf(2)}'`); } catch { replyId = null; } return !!replyId; }, 15000);
  assert.ok(replyId, "the reply is owed an answer");
  await waitFor("the toast says so", async () => (await pg.locator("[data-waiting-toast]").innerText().catch(() => "")).includes("Reply sent"));
  assert.equal(await pg.locator("[data-waiting-toast]").getByRole("button", { name: "Undo" }).count(), 0, "nothing to undo");
  await shot("reply-sent");

  // ---- the scratch server has no model behind its manager chat, so the turn the reply opened ends with nothing written: PPM files the
  //      answer itself (the guarantee). It arrives while C is being read: C stays, scrolled where it was.
  const scroller = win.locator("[data-waiting-detail] [data-waiting-scroll]").first();
  await pg.waitForTimeout(400); // a request opens at its top a frame after it is chosen; only then is the position the reader's own
  await scroller.evaluate((e) => { e.scrollTop = 300; });
  const before = await scroller.evaluate((e) => e.scrollTop);
  assert.ok(before > 0, "C scrolls");
  const filedQuery = `SELECT id FROM assistant_cards WHERE json_extract(payload_json,'$.filedByPpm')=1 AND json_extract(payload_json,'$.replyTo.replyId')='${replyId}'`;
  let answerId = null;
  await waitFor("PPM files the answer the manager did not write", async () => { try { answerId = sql(filedQuery); } catch { answerId = null; } return !!answerId; }, 120000);
  await waitFor("the answer card is listed", async () => (await win.locator(`[data-waiting-item="${answerId}"]`).count()) === 1);
  assert.equal(sql(`SELECT count(*) FROM assistant_cards WHERE json_extract(payload_json,'$.replyTo.replyId')='${replyId}'`), 1, "exactly one card answers the reply");
  // B was a decision, and the reply was the user's answer to it: what comes back is a report, never the old choices again
  assert.equal(sql(`SELECT kind FROM assistant_cards WHERE id='${answerId}'`), "failed", "the turn wrote nothing, so a short failed report");
  for (const key of ["options", "draft", "does", "irreversible", "answersCard", "rev"]) {
    assert.equal(sql(`SELECT json_extract(payload_json,'$.${key}') IS NULL FROM assistant_cards WHERE id='${answerId}'`), 1, `${key} is not carried over`);
  }
  assert.equal(sql(`SELECT title FROM assistant_cards WHERE id='${answerId}'`), "No answer: B second", "a clean title");
  assert.ok(!sql(`SELECT body FROM assistant_cards WHERE id='${answerId}'`).includes("still yours"), "no line telling the user to decide again");
  assert.equal(sql(`SELECT status FROM assistant_cards WHERE id='${idOf(2)}'`), "answered", "B stays answered");
  assert.ok(await rowCount() >= 4, "the answer card is in the list");
  assert.equal(await detailId(), idOf(3), "the answer card arriving does not take the screen");
  assert.equal(await scroller.evaluate((e) => e.scrollTop), before, "and C keeps its scroll position");
  await shot("answer-card-arrived");

  // ---- open it: "Previous card" is closed; opened it shows the older card and the user's words, read only
  if (phone && await win.getByRole("button", { name: "Back to the list" }).isVisible().catch(() => false)) await win.getByRole("button", { name: "Back to the list" }).click();
  await win.locator(`[data-waiting-item="${answerId}"]`).first().click();
  await waitFor("detail answer card", async () => (await detailId()) === answerId);
  assert.ok((await win.locator("[data-waiting-detail]").innerText()).includes("Filed by PPM for the manager"), "it says who filed it");  const section = win.locator("[data-previous-card]");
  await section.waitFor();
  assert.equal(await section.getAttribute("data-previous-card-open"), null, "closed until pressed");
  await shot("answer-card");
  await section.locator("[data-previous-card-toggle]").click();
  await win.locator(`[data-previous-card-shown="${idOf(2)}"]`).waitFor();
  const text = await section.innerText();
  assert.ok(text.includes("B second") && text.includes("Body of B"), "the older card");
  assert.ok((await section.locator("[data-previous-card-reply]").innerText()).includes("Why this one?"), "the user's words");
  assert.equal(await section.locator("[data-waiting-act], [data-question-option]").count(), 0, "read only");
  const box = await win.evaluate((el) => { const r = el.getBoundingClientRect(); return { x: r.x, r: r.right }; });
  const sb = await section.evaluate((e) => { const r = e.getBoundingClientRect(); return { x: r.x, r: r.right }; });
  assert.ok(sb.x >= box.x - 0.5 && sb.r <= box.r + 0.5, "the section stays inside the window");
  assert.ok(await win.evaluate((el) => el.scrollWidth <= el.clientWidth + 1), "no sideways scroll");
  await shot("previous-card-open");
  assert.ok(await win.locator("[data-waiting-detail]").evaluate((e) => !e.textContent.includes("Undo")), "no Undo anywhere on the request");

  // answering the report twice more: the title never stacks its prefix
  let last = answerId;
  const chain = [idOf(2), answerId];
  for (let round = 2; round <= 3; round++) {
    const [status] = await call("POST", `/api/assistant/cards/${last}/reply`, { text: `and again, round ${round}?`, force: true });
    assert.equal(status, 200, `reply round ${round}`);
    let next = null;
    const q = `SELECT c.id FROM assistant_cards c JOIN assistant_card_replies r ON json_extract(c.payload_json,'$.replyTo.replyId')=r.id WHERE r.card_id='${last}' AND json_extract(c.payload_json,'$.filedByPpm')=1`;
    await waitFor(`PPM files the answer to round ${round}`, async () => { try { next = sql(q); } catch { next = null; } return !!next; }, 120000);
    assert.equal(sql(`SELECT title FROM assistant_cards WHERE id='${next}'`), "No answer: B second", `round ${round}: the prefix is not stacked`);
    assert.equal(sql(`SELECT kind FROM assistant_cards WHERE id='${next}'`), "failed");
    last = next;
    chain.push(next);
  }

  // ---- from the newest card the whole chain reads back: each older card, what the user typed on it, and when
  const said = { [idOf(2)]: "Why this one?", [chain[1]]: "and again, round 2?", [chain[2]]: "and again, round 3?" };
  const openCard = async (id) => {
    if (phone && await win.getByRole("button", { name: "Back to the list" }).isVisible().catch(() => false)) await win.getByRole("button", { name: "Back to the list" }).click();
    await waitFor("listed " + id, async () => (await win.locator(`[data-waiting-item="${id}"]`).count()) === 1);
    await win.locator(`[data-waiting-item="${id}"]`).first().click();
    await waitFor("detail " + id, async () => (await detailId()) === id);
  };
  await openCard(last);
  const back = win.locator("[data-previous-card]");
  await back.locator("[data-previous-card-toggle]").click();
  const walked = [];
  for (;;) {
    const shown = back.locator("[data-previous-card-shown]");
    await shown.waitFor();
    const id = await shown.getAttribute("data-previous-card-shown");
    walked.push(id);
    const reply = await back.locator("[data-previous-card-reply]").innerText();
    assert.ok(reply.includes(said[id]) && /Your reply · \S/.test(reply), `card ${id}: the words typed on it and when (${reply})`);
    const older = back.locator("[data-previous-card-older]");
    if (await older.count() === 0) break;
    await older.click();
    await waitFor("the next older card", async () => (await back.locator("[data-previous-card-shown]").getAttribute("data-previous-card-shown").catch(() => id)) !== id);
  }
  assert.deepEqual(walked, [chain[2], chain[1], idOf(2)], "every older card of the chain, newest first");
  assert.ok(await win.evaluate((el) => el.scrollWidth <= el.clientWidth + 1), "no sideways scroll on the chain");
  await shot("chain-read-back");

  // ---- a card the manager filed in place of one the user had asked a question on leads back to it and to the question
  const asked = Date.now() - 5 * MIN;
  const withdrawnBy = JSON.stringify({ by: "manager", channel: "chat", at: asked + MIN, note: "Withdrawn", withdrawn: { reason: "replaced", supersededBy: { id: idOf(11), title: "Release notes, again" } } });
  sql(`INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,answer_json,created_at,updated_at) VALUES('${idOf(10)}','needs_decision','${esc(project)}','${manager}','Release notes','Ship the notes as they are?','${esc(JSON.stringify({ options: OPTIONS, rev: 1 }))}','dismissed','${esc(withdrawnBy)}',${asked - MIN},${asked + MIN})`);
  sql(`INSERT INTO assistant_card_replies(id,card_id,session_id,origin_json,reply,state,created_at,updated_at,due_at) VALUES('q-real','${idOf(10)}','${manager}','{"channel":"ppm"}','${esc("Ủa đợt này ko có new feature gì à?")}','closed',${asked},${asked},${asked})`);
  sql(`INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,created_at,updated_at) VALUES('${idOf(11)}','needs_decision','${esc(project)}','${manager}','Release notes, again','Two new features this round.','${esc(JSON.stringify({ options: OPTIONS, rev: 1, supersedes: [{ id: idOf(10), title: "Release notes" }] }))}','open',${asked + MIN},${asked + MIN})`);
  await pg.reload();
  await win.waitFor({ timeout: 45000 });
  await openCard(idOf(11));
  const replaced = win.locator("[data-previous-card]");
  assert.ok((await replaced.locator("[data-previous-card-toggle]").innerText()).includes("Release notes"), "it names the card it replaced");
  await replaced.locator("[data-previous-card-toggle]").click();
  await win.locator(`[data-previous-card-shown="${idOf(10)}"]`).waitFor();
  const old = await replaced.innerText();
  assert.ok(old.includes("Ship the notes as they are?"), "the replaced card's words");
  assert.ok((await replaced.locator("[data-previous-card-reply]").innerText()).includes("Ủa đợt này ko có new feature gì à?"), "the question the user typed on it");
  await shot("replaced-card-previous");

  // ---- a card arriving while reading never moves the screen: C open, a new card lands, scrollTop unchanged
  await open(3);
  await pg.waitForTimeout(400); // a request opens at its top a frame after it is chosen; only then is the position the reader's own
  await scroller.evaluate((e) => { e.scrollTop = 300; });
  const mark = await scroller.evaluate((e) => e.scrollTop);
  assert.ok(mark > 0, "C scrolls");
  // an urgent card its manager had withdrawn is restored: announced live, and it sorts to the top of the list
  const withdrawn = JSON.stringify({ by: "manager", channel: "chat", at: Date.now(), note: "Withdrawn", withdrawn: { reason: "x" } });
  sql(`INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,answer_json,created_at,updated_at) VALUES('${idOf(8)}','urgent','${esc(project)}','${manager}','Urgent late','x','${esc(JSON.stringify({ options: OPTIONS, rev: 1 }))}','dismissed','${esc(withdrawn)}',${Date.now()},${Date.now()})`);
  assert.equal((await call("POST", `/api/assistant/cards/${idOf(8)}/restore`))[0], 200);
  await waitFor("the urgent card is listed", async () => (await win.locator(`[data-waiting-item="${idOf(8)}"]`).count()) === 1);
  assert.equal(await detailId(), idOf(3), "an arriving card does not take the screen");
  assert.equal(await scroller.evaluate((e) => e.scrollTop), mark, "and the request keeps its scroll position");
  await ctx.close();
}
assert.deepEqual(errors, [], "page errors");
console.log("PASS reply-answer-card: desktop + phone, a question reply leaves Waiting on you, neighbour opens, answer card with Previous card, the chain reads back, a replacing card leads back, nothing moves by itself");
} finally {
  await browser?.close().catch(() => {});
  try { process.kill(server.pid, "SIGTERM"); } catch { /* gone */ }
}
process.exit(0);