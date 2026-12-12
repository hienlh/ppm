// The browser halves of TS f383e6933 (a schedule's chat and each run where it is in that chat) and 660091e6e + 1ce028310
// (a card about a closed task says so and stays), end to end on the production bundle against a scratch ppm-rs server.
// Port of TS `tests/e2e/schedules-detail-e2e.mjs`, seeded the ppm-rs way: chats through the REST API with real-shaped
// Claude transcripts under the scratch HOME, schedules through `POST /api/schedules`, runs and cards written into the
// scratch `ppm-rs.db`. No provider is ever asked anything (the Claude CLI is named only so the Assistant pane renders;
// its API is an unreachable loopback port and nothing is sent).
//
// Checks, on a 1440 desktop and a 390 phone: Open chat opens the chat that owns the schedule (a script's owner, a
// reminder's chat, a prompt schedule's own chat); a Recent runs row opens that run at its own turn, an older run with no
// turn id opens only the chat, a script tick offers nothing; the owner caption; a 6-field cron reads "Every 3 minutes";
// on a phone the details sheet closes before the chat opens; a done card and a decision card about a closed task both
// stay open with "Task … was closed (done).", and only the decision card asks to be dismissed.
//
//   PPM_RS_BINARY=<ppm-server> PPM_RS_WEB=<dist/web> PLAYWRIGHT_MODULE=<playwright-core>/index.mjs CHROME=<chrome> \
//   CLAUDE_CLI=<claude> PORT=<free odd port> node tests/e2e/schedules-run-links-e2e.mjs <out dir>
//
// Run it under `env -i` and inside a scope of its own; the scratch home is the out dir. Needs Node 22.5+ (`node:sqlite`).
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { chmodSync, copyFileSync, mkdirSync, symlinkSync, writeFileSync } from "node:fs";
import { DatabaseSync } from "node:sqlite";
import { dirname, join, resolve } from "node:path";

const out = resolve(process.argv[2] ?? assert.fail("out dir"));
const need = (k) => process.env[k] || assert.fail(k + " is not set");
const port = Number(need("PORT"));
assert.ok(port % 2 === 1 && ![3210, 8080, 8081, 8291, 3291].includes(port), "an odd scratch port");
const { chromium } = await import(need("PLAYWRIGHT_MODULE"));

const home = join(out, "home"), rsHome = join(out, "rust"), alpha = join(out, "alpha"), bin = join(out, "bin"), shots = join(out, "shots");
for (const d of [home, rsHome, alpha, bin, shots]) mkdirSync(d, { recursive: true });
copyFileSync(need("PPM_RS_BINARY"), join(bin, "ppm-server"));
chmodSync(join(bin, "ppm-server"), 0o755);
symlinkSync(need("PPM_RS_WEB"), join(bin, "web"));

const env = {
  HOME: home, PPM_RS_HOME: rsHome, PPM_RS_PORT: String(port), SHELL: "/bin/bash", LANG: "C.UTF-8", TZ: "Asia/Saigon",
  PATH: [dirname(process.execPath), "/usr/bin", "/bin"].join(":"),
  PPM_RS_CLAUDE_CLI: need("CLAUDE_CLI"),
  ANTHROPIC_BASE_URL: "http://127.0.0.1:9", ANTHROPIC_API_KEY: "fixture-only-key", CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: "1",
};
const server = spawn(join(bin, "ppm-server"), [], { cwd: out, env, stdio: ["ignore", "inherit", "inherit"] });
process.on("exit", () => { try { process.kill(server.pid, "SIGTERM"); } catch { /* gone */ } });
const base = "http://127.0.0.1:" + port;
for (let i = 0; ; i++) {
  if (await fetch(base + "/api/health").then((r) => r.ok, () => false)) break;
  if (i > 300) assert.fail("server did not start");
  await new Promise((r) => setTimeout(r, 100));
}
const db = new DatabaseSync(join(rsHome, "ppm-rs.db"));
db.exec("PRAGMA busy_timeout = 5000");
const token = db.prepare("SELECT token FROM auth").get().token;
const call = async (method, path, body) => {
  const r = await fetch(base + path, { method, headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" }, body: body ? JSON.stringify(body) : undefined });
  return [r.status, await r.json().catch(() => null)];
};
const ok = async (method, path, body) => {
  const [status, answer] = await call(method, path, body);
  assert.ok(status < 300, `${method} ${path} → ${status} ${JSON.stringify(answer)}`);
  return answer.data;
};

await ok("POST", "/api/projects", { path: alpha, name: "alpha" });
for (const intro of (await ok("GET", "/api/feature-intros")).pending ?? []) {
  await ok("POST", "/api/feature-intros/" + encodeURIComponent(intro.id) + "/answer", { answer: "off" });
}

// ---- seed: three chats with real-shaped Claude transcripts ----
const MIN = 60_000;
const hex12 = (n) => n.toString(16).padStart(12, "0");
function transcript(id, turns, prefix, prompt) {
  const start = Date.now() - (turns + 5) * 10 * MIN;
  const lines = [];
  let parent = null;
  const stamp = (m, s) => ({ userType: "external", entrypoint: "sdk-ts", cwd: alpha, sessionId: id, version: "2.1.280", gitBranch: "main", timestamp: new Date(start + m * MIN + s * 1000).toISOString() });
  const push = (record) => { const uuid = randomUUID(); lines.push(JSON.stringify({ parentUuid: parent, isSidechain: false, ...record, uuid })); parent = uuid; };
  const turnIds = [];
  for (let k = 1; k <= turns; k++) {
    const promptId = `${prefix}-0000-4000-8000-${hex12(k)}`;
    turnIds.push(promptId);
    push({ promptId, type: "user", message: { role: "user", content: prompt(k) }, permissionMode: "bypassPermissions", promptSource: "sdk", turnOrigin: "sdk", ...stamp(k * 10, 0) });
    push({
      message: { model: "claude-opus-5", id: "msg_" + randomUUID().replace(/-/g, "").slice(0, 24), type: "message", role: "assistant",
        content: [{ type: "text", text: `Answer ${k}.\n\n${"Everything checked out and nothing needs doing right now. ".repeat(3)}\n\n- first point\n- second point` }],
        stop_reason: "end_turn", stop_sequence: null, usage: { input_tokens: 10, output_tokens: 40 } },
      requestId: "req_" + randomUUID().slice(0, 12), type: "assistant", ...stamp(k * 10, 30),
    });
  }
  const dir = join(home, ".claude", "projects", alpha.replace(/[/\\:.]/g, "-"));
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, id + ".jsonl"), lines.join("\n") + "\n");
  return turnIds;
}
async function chat(title, turns, prefix, prompt) {
  const id = (await ok("POST", "/api/project/alpha/chat/sessions", { providerId: "claude", title })).id;
  return { id, title, turnIds: transcript(id, turns, prefix, prompt) };
}
const RUN_TURNS = [12, 30];
const owner = await chat("QL Mail: watch Gmail and Outlook", 3, "0a0a0a0a", (k) => `Mail question ${k}`);
const deploy = await chat("Deploy chat", 40, "0d0d0d0d", (k) => (RUN_TURNS.includes(k) ? `Check the deploy (scheduled run at turn ${k})` : `Deploy question ${k}`));
const digest = await chat("Schedule: Nightly digest", 4, "0e0e0e0e", (k) => `Summarise the day (run ${k})`);
const deployTurn = (n) => deploy.turnIds[n - 1];

// ---- seed: one schedule of each kind, through the route; runs written into the database ----
const mailWatch = (await ok("POST", "/api/schedules", {
  name: "mail-watch", cron_expr: "0 */3 * * * *", project_path: alpha, prompt: "", kind: "script", mode: "tick",
  script: "export default async function tick(ctx) { ctx.log('checked'); }", created_by_session_id: owner.id, timezone: "Europe/London", enabled: false,
})).id;
const deployCheck = (await ok("POST", "/api/schedules", {
  kind: "session", name: "Deploy check", cron_expr: "0 9 * * *", target_session_id: deploy.id, prompt: "Check the deploy", timezone: "Asia/Saigon",
})).id;
const nightly = (await ok("POST", "/api/schedules", {
  name: "Nightly digest", cron_expr: "30 22 * * *", project_path: alpha, prompt: "Summarise the day", kind: "prompt", mode: "tick", permission_mode: "acceptEdits",
})).id;
db.prepare("UPDATE schedules SET session_id = ? WHERE id = ?").run(digest.id, nightly);
const sqlStamp = (minutesAgo) => new Date(Date.now() - minutesAgo * MIN).toISOString().replace("T", " ").slice(0, 19);
const run = (schedule, session, minutesAgo, turnId = null, output = null) => Number(db.prepare(
  "INSERT INTO schedule_runs(schedule_id, session_id, status, output_truncated, started_at, ended_at, turn_id) VALUES(?, ?, 'done', ?, ?, ?, ?)",
).run(schedule, session, output, sqlStamp(minutesAgo), sqlStamp(minutesAgo - 1), turnId).lastInsertRowid);
for (const [i, m] of [2, 5, 8].entries()) run(mailWatch, null, m, null, `tick ${i + 1}: 0 new mails`);
const runs = {
  newest: run(deployCheck, deploy.id, 60, deployTurn(30)),
  middle: run(deployCheck, deploy.id, 26 * 60, deployTurn(12)),
  older: run(deployCheck, deploy.id, 50 * 60),
  digest: run(nightly, digest.id, 3 * 60, digest.turnIds[1]),
};

// ---- seed: two open cards about a closed task ----
const now = Date.now();
const card = (id, kind, title, body) => db.prepare(
  "INSERT INTO assistant_cards(id, kind, project_key, title, body, payload_json, status, outbound, created_at, updated_at) VALUES(?, ?, ?, ?, ?, ?, 'open', 'skipped', ?, ?)",
).run(id, kind, alpha, title, body, JSON.stringify({ aboutTask: { taskId: "t-7", ref: "alpha/7" }, taskClosed: { closedAs: "done", at: now } }), now, now);
card("card-done", "done", "Deploy report filed", "The deploy went out at 14:02; every check passed.");
card("card-ask", "needs_decision", "Merge the hotfix into release?", "The hotfix is green on CI. Merge it into release/0.27?");

// ---- the browser ----
const results = [];
async function check(name, fn) {
  try { await fn(); results.push({ name, ok: true }); console.log("PASS " + name); }
  catch (e) { results.push({ name, ok: false }); console.log("FAIL " + name + "\n" + (e?.stack ?? e)); }
}
async function until(label, fn, ms = 20000) {
  const end = Date.now() + ms;
  for (;;) { try { if (await fn()) return; } catch { /* retry */ } if (Date.now() > end) throw new Error("timed out: " + label); await new Promise((r) => setTimeout(r, 200)); }
}
const auth = (ctx) => ctx.addInitScript((t) => {
  if (window.top !== window) return;
  localStorage.setItem("ppm-auth-token", t);
  localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", familiarity: null, goal: null, currentStep: null, completed: [], skipped: [], projectName: null, sessionId: null }));
}, token);
/** Where the row starting turn `turnId` sits in its scroll box: in view or not; null while no such row is drawn. */
const turnPlace = (page, turnId) => page.evaluate((id) => {
  const rows = [...document.querySelectorAll(`[data-turn-start="${CSS.escape(id)}"]`)].filter((r) => r.getClientRects().length && r.offsetParent);
  const row = rows.find((r) => r.closest("[data-history-window]")) ?? rows[0];
  if (!row) return null;
  let box = row.parentElement;
  while (box && !(getComputedStyle(box).overflowY === "auto" && box.clientHeight > 0)) box = box.parentElement;
  if (!box) return null;
  const top = row.getBoundingClientRect().top - box.getBoundingClientRect().top;
  return { top: Math.round(top), height: box.clientHeight, inView: top >= -2 && top < box.clientHeight - 20, canScroll: box.scrollHeight > box.clientHeight + 1 };
}, turnId);
async function chatShot(page, path) {
  const hide = (v) => page.evaluate((visibility) => { const w = document.querySelector('[data-window-kind="schedules"]'); if (w) w.style.visibility = visibility; }, v);
  await hide("hidden");
  await page.screenshot({ path });
  await hide("");
}
const OWNER_CAPTION = /Lists this schedule in that chat's footer, nothing more\. Where it runs, its permissions and its notifications\s+stay as they are, and deleting that chat does not delete it\./;

const browser = await chromium.launch({ headless: true, executablePath: need("CHROME") });
try {
  await check("runs keep their turn ids from the server", async () => {
    const byId = Object.fromEntries((await ok("GET", `/api/schedules/${deployCheck}/runs`)).map((r) => [r.id, r]));
    assert.equal(byId[runs.newest].turn_id, deployTurn(30));
    assert.equal(byId[runs.middle].turn_id, deployTurn(12));
    assert.equal(byId[runs.older].turn_id ?? null, null);
  });
  await check("the overview names the owner's provider and that it is no Assistant chat", async () => {
    const s = (await ok("GET", "/api/schedules")).find((x) => x.id === mailWatch);
    assert.equal(s.owner_provider_id, "claude");
    assert.equal(s.owner_is_assistant, false);
  });

  // ---------------- desktop 1440 ----------------
  const desktop = await browser.newContext({ serviceWorkers: "block", viewport: { width: 1440, height: 900 } });
  await auth(desktop);
  const page = await desktop.newPage();
  const errors = []; page.on("pageerror", (e) => errors.push(String(e)));
  await page.goto(base + "/project/alpha");
  const railButton = page.locator('[data-rail-util="schedules"]');
  const app = page.locator('[data-schedules-app="window"]');
  const openWindow = async () => { await railButton.click(); await app.waitFor({ timeout: 15000 }); };
  const detailOf = (id) => app.locator(`aside [data-schedule-detail="${id}"]`);
  const select = async (id) => {
    if (!(await detailOf(id).isVisible())) await app.locator(`[data-schedule-row="${id}"]`).click();
    await detailOf(id).waitFor();
    return detailOf(id);
  };

  await check("1440: a 6-field cron reads in words, and the owner caption says what owning does", async () => {
    await railButton.waitFor({ timeout: 30000 });
    await openWindow();
    await until("rows", async () => (await app.locator("[data-schedule-row]").count()) === 3);
    const detail = await select(mailWatch);
    const when = await detail.locator("dl").innerText();
    assert.match(when, /0 \*\/3 \* \* \* \*/);
    assert.match(when, /In words\s+Every 3 minutes/);
    assert.match(await detail.locator("[data-owner-caption]").innerText(), OWNER_CAPTION);
    await page.screenshot({ path: join(shots, "01-desktop-mail-watch.png") });
  });
  await check("1440: a script's runs are ticks with no chat, and none offers to open one", async () => {
    const detail = detailOf(mailWatch);
    await until("three runs", async () => (await detail.locator("[data-run]").count()) === 3);
    assert.equal(await detail.locator("[data-open-run]").count(), 0);
  });
  await check("1440: Open chat on a script opens the chat that owns it", async () => {
    const button = detailOf(mailWatch).locator(`[data-open-schedule-chat="${owner.id}"]`);
    assert.equal(await button.getAttribute("title"), "Open the chat that owns it");
    await button.click();
    await until("owner chat shown", async () => page.url().includes(`/chat/claude/${owner.id}`) && (await turnPlace(page, owner.turnIds[0])) !== null, 30000);
    await chatShot(page, join(shots, "02-desktop-owner-chat-opened.png"));
  });
  await check("1440: a Recent runs row opens that run at its own turn (turn 12)", async () => {
    await openWindow();
    const detail = await select(deployCheck);
    const middle = detail.locator(`[data-open-run="${runs.middle}"]`);
    await middle.waitFor();
    assert.equal(await middle.getAttribute("data-run-turn"), deployTurn(12));
    assert.equal(await middle.getAttribute("title"), "Open this run in its chat");
    await page.screenshot({ path: join(shots, "03-desktop-deploy-runs.png") });
    await middle.click();
    await until("deploy chat shown", async () => page.url().includes(`/chat/claude/${deploy.id}`), 30000);
    await until("turn 12 on screen", async () => (await turnPlace(page, deployTurn(12)))?.inView, 30000);
    assert((await turnPlace(page, deployTurn(12))).canScroll, "the chat is long enough that landing on turn 12 means something");
    await chatShot(page, join(shots, "04-desktop-run-turn-12.png"));
  });
  await check("1440: the newer run lands on its own turn (turn 30), not on turn 12", async () => {
    await openWindow();
    const detail = await select(deployCheck);
    await detail.locator(`[data-open-run="${runs.newest}"]`).click();
    await until("turn 30 on screen", async () => (await turnPlace(page, deployTurn(30)))?.inView, 30000);
    const twelve = await turnPlace(page, deployTurn(12));
    assert(!twelve?.inView, `turn 12 is off screen now (${JSON.stringify(twelve)})`);
    await chatShot(page, join(shots, "05-desktop-run-turn-30.png"));
  });
  await check("1440: an older run with no turn id opens its chat and says it cannot say where", async () => {
    await openWindow();
    const detail = await select(deployCheck);
    const older = detail.locator(`[data-open-run="${runs.older}"]`);
    assert.equal(await older.getAttribute("data-run-turn"), "");
    assert.match(await older.getAttribute("title"), /where in it was not recorded/);
    await older.click();
    await until("deploy chat shown", async () => page.url().includes(`/chat/claude/${deploy.id}`), 30000);
  });
  await check("1440: Open chat on a reminder and on an unowned prompt schedule", async () => {
    await openWindow();
    const reminder = await select(deployCheck);
    assert.equal(await reminder.locator(`[data-open-schedule-chat="${deploy.id}"]`).getAttribute("title"), "Open the chat it sends into");
    assert.equal(await reminder.locator("[data-owner-caption]").count(), 0, "a reminder has no Owned by card");
    const prompt = await select(nightly);
    const toRuns = prompt.locator(`[data-open-schedule-chat="${digest.id}"]`);
    assert.equal(await toRuns.getAttribute("title"), "Open the chat its runs go into");
    await toRuns.click();
    await until("digest chat shown", async () => page.url().includes(`/chat/claude/${digest.id}`), 30000);
  });
  assert.deepEqual(errors.filter((e) => !/serviceWorker/.test(e)), [], "no page errors on the desktop");
  await desktop.close();

  // A context of its own, so the Schedules window the steps above left open is not restored over the cards.
  const cardsDesk = await browser.newContext({ serviceWorkers: "block", viewport: { width: 1440, height: 900 } });
  await auth(cardsDesk);
  const cp = await cardsDesk.newPage();
  await check("1440: a done card and a decision card about a closed task stay, and say so", async () => {
    await cp.goto(base + "/assistant");
    const lines = cp.locator("[data-card-task-closed]");
    await until("two closed lines", async () => (await lines.count()) === 2, 30000);
    const texts = await lines.allInnerTexts();
    assert.ok(texts.includes("Task alpha/7 was closed (done)."), JSON.stringify(texts));
    assert.ok(texts.some((t) => t === "Task alpha/7 was closed (done). If this no longer needs you, dismiss it."), JSON.stringify(texts));
    await cp.screenshot({ path: join(shots, "06-desktop-cards-task-closed.png") });
  });
  await cardsDesk.close();

  // ---------------- phone 390 ----------------
  const phone = await browser.newContext({ serviceWorkers: "block", viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true, deviceScaleFactor: 2 });
  await auth(phone);
  const p = await phone.newPage();
  const phoneErrors = []; p.on("pageerror", (e) => phoneErrors.push(String(e)));
  await check("390: the details sheet closes before a run's chat opens at its turn", async () => {
    await p.goto(base + "/project/alpha");
    await p.getByRole("button", { name: "Open menu" }).first().click();
    const tile = p.locator('[data-drawer-tile="schedules"]');
    await tile.waitFor({ timeout: 15000 });
    await tile.click();
    await p.locator('[data-schedules-app="phone"]').waitFor({ timeout: 15000 });
    await until("cards", async () => (await p.locator("[data-schedule-card]").count()) === 3);
    const cardEl = p.locator(`[data-schedule-card="${deployCheck}"]`);
    await cardEl.scrollIntoViewIfNeeded();
    await cardEl.locator("button").first().click();
    const sheet = p.locator(`[data-schedule-detail="${deployCheck}"]`).last();
    await sheet.waitFor();
    await p.screenshot({ path: join(shots, "07-phone-deploy-detail.png") });
    await sheet.locator(`[data-open-run="${runs.middle}"]`).click();
    await until("deploy chat shown", async () => p.url().includes(`/chat/claude/${deploy.id}`), 30000);
    await until("sheet gone", async () => (await p.locator(`[data-schedule-detail="${deployCheck}"]`).count()) === 0);
    await until("turn 12 on screen", async () => (await turnPlace(p, deployTurn(12)))?.inView, 30000);
    await p.screenshot({ path: join(shots, "08-phone-run-turn-12.png") });
  });
  await check("390: the cards say their task was closed", async () => {
    await p.goto(base + "/assistant");
    await until("two closed lines", async () => (await p.locator("[data-card-task-closed]").count()) === 2, 30000);
    await p.screenshot({ path: join(shots, "09-phone-cards-task-closed.png") });
  });
  assert.deepEqual(phoneErrors.filter((e) => !/serviceWorker/.test(e)), [], "no page errors on the phone");
} finally {
  await browser.close();
}
const failed = results.filter((r) => !r.ok).length;
console.log(`RESULT ${results.length - failed}/${failed}`);
process.exit(failed ? 1 : 0);
