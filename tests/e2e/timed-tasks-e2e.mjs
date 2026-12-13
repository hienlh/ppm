// End-to-end check of timed tasks (ppm/270) against a scratch ppm-rs server:
// - a task written with a due time and milestones through the real POST /api/tasks gets one task-bound schedule per
//   future time, aimed at the manager chat;
// - deleting one of those schedules makes the task warn (`wakeWarnings`) that nothing wakes a chat before that time,
//   and its milestone no longer says it wakes the chat;
// - Settings → Tools lists the pair-limit window and the per-pair / per-project limits from
//   GET /api/sessions-collab/pair-limits;
// - pictures of the task (desktop and a 390px phone) and of the Settings pane go to the out dir.
//
//   PPM_RS_BINARY=<ppm-server> PPM_RS_WEB=<web build> PLAYWRIGHT_MODULE=<playwright-core>/index.mjs CHROME=<chrome> \
//   PORT=<free odd port> node tests/e2e/timed-tasks-e2e.mjs <out dir>
//
// Seeds the project and chats with the `sqlite3` CLI (Node 20 has no `node:sqlite`); the server runs behind a dead
// proxy and its HOME and PPM_RS_HOME are inside the out dir, so nothing reaches the live PPM or any provider.
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { chmodSync, copyFileSync, mkdirSync, realpathSync, symlinkSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { randomUUID } from "node:crypto";

mkdirSync(resolve(process.argv[2] ?? assert.fail("out dir")), { recursive: true });
const out = realpathSync(resolve(process.argv[2]));
const need = (k) => process.env[k] || assert.fail(k + " is not set");
const port = Number(need("PORT"));
assert.ok(port % 2 === 1 && ![3210, 8080, 8081, 8291, 3291].includes(port), "an odd scratch port");
const { chromium } = await import(need("PLAYWRIGHT_MODULE"));

const home = join(out, "home"), rsHome = join(out, "rust"), bin = join(out, "bin"), proj = join(out, "nxsys");
for (const d of [home, rsHome, bin, proj]) mkdirSync(d, { recursive: true });
assert.notEqual(rsHome, join(process.env.HOME ?? "", ".ppm-rs"), "never the live data folder");
copyFileSync(need("PPM_RS_BINARY"), join(bin, "ppm-server"));
chmodSync(join(bin, "ppm-server"), 0o755);
symlinkSync(need("PPM_RS_WEB"), join(bin, "web"));
const db = join(rsHome, "ppm-rs.db");
const sql = (statement) => execFileSync("sqlite3", ["-cmd", ".timeout 5000", db, statement], { encoding: "utf8" }).trim();
const q = (s) => `'${String(s).replaceAll("'", "''")}'`;

const children = [];
process.on("exit", () => { for (const c of children) { try { process.kill(c.pid, "SIGTERM"); } catch { /* gone */ } } });
const env = {
  HOME: home, PPM_RS_HOME: rsHome, PPM_RS_PORT: String(port), SHELL: "/bin/bash", LANG: "C.UTF-8", TZ: "Europe/London",
  PATH: [dirname(process.execPath), "/usr/bin", "/bin"].join(":"),
  HTTPS_PROXY: "http://127.0.0.1:9", HTTP_PROXY: "http://127.0.0.1:9", NO_PROXY: "127.0.0.1,localhost",
};
const server = spawn(join(bin, "ppm-server"), [], { cwd: out, env, stdio: ["ignore", "inherit", "inherit"] });
children.push(server);
const base = "http://127.0.0.1:" + port;
for (let i = 0; ; i++) {
  if (await fetch(base + "/api/health").then((r) => r.ok, () => false)) break;
  if (i > 300) assert.fail("server did not start");
  await new Promise((r) => setTimeout(r, 100));
}
const token = sql("SELECT token FROM auth");
const call = async (method, path, body) => {
  const r = await fetch(base + path, { method, headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" }, body: body ? JSON.stringify(body) : undefined });
  return [r.status, await r.json().catch(() => null)];
};
for (const intro of (await call("GET", "/api/feature-intros"))[1]?.data?.pending ?? []) {
  await call("POST", "/api/feature-intros/" + encodeURIComponent(intro.id) + "/answer", { answer: "off" });
}

// A project with PPM Tasks on, a manager chat and the chat doing the DR work.
const mgr = randomUUID(), dr = randomUUID();
sql(`INSERT INTO projects(name,path,sort_order) VALUES('nxsys',${q(proj)},0)`);
sql(`INSERT INTO task_projects(project_key,project_path,enabled,enabled_by) VALUES(${q(proj)},${q(proj)},1,'user')`);
for (const [id, title] of [[mgr, "QL Nxsys"], [dr, "DR window"]]) {
  sql(`INSERT INTO chat_sessions(id,project,title,created) VALUES(${q(id)},'nxsys',${q(title)},'2026-12-01T00:00:00Z')`);
}
sql(`INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at) VALUES(${q(proj)},${q(proj)},${q(mgr)},'claude','user',0)`);

// Wall-clock times in London, some hours from now.
const zone = "Europe/London";
const local = (ms) => {
  const p = Object.fromEntries(new Intl.DateTimeFormat("en-GB", { timeZone: zone, year: "numeric", month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit", hourCycle: "h23" }).formatToParts(new Date(ms)).map((x) => [x.type, x.value]));
  return `${p.year}-${p.month}-${p.day}T${p.hour}:${p.minute}`;
};
const hour = 3_600_000, now = Date.now();
let [status, body] = await call("POST", "/api/tasks", {
  project: "nxsys", title: "DR window 1: F0b then F2 fence", urgency: "today", importance: "must",
  dueAt: { at: local(now + 26 * hour), timezone: zone },
  milestones: [
    { label: "Go/no-go", at: local(now + 3 * hour), timezone: zone },
    { label: "F0b", at: local(now + 5 * hour), timezone: zone },
    { label: "F2 fence", at: local(now + 5 * hour + 5 * 60_000), timezone: zone },
  ],
});
assert.equal(status, 200, JSON.stringify(body));
const task = body.data.task;
assert.equal(task.milestones.length, 3);
assert.equal(task.dueAt.timezone, zone);
assert.equal(task.dueDate, task.dueAt.at.slice(0, 10), "a due time sets the due date");
[status, body] = await call("POST", "/api/tasks", { project: "nxsys", title: "Bad time", milestones: [{ label: "x", at: "tomorrow", timezone: zone }] });
assert.equal(status, 400, "a time that is not YYYY-MM-DDTHH:MM is refused");

// The reconciler makes one schedule per future time, bound to the task and aimed at the manager chat.
let detail;
for (let i = 0; ; i++) {
  detail = (await call("GET", "/api/tasks/" + task.id))[1].data;
  if (detail.task.milestones.every((m) => m.scheduleId !== null) && detail.task.dueAt.scheduleId !== null) break;
  if (i > 100) assert.fail("milestones were not scheduled: " + JSON.stringify(detail.task.milestones));
  await new Promise((r) => setTimeout(r, 100));
}
assert.deepEqual(detail.wakeWarnings, [], "every time has its wake-up");
const schedules = (await call("GET", "/api/schedules"))[1].data.filter((s) => s.task_id === task.id || s.task?.id === task.id);
assert.equal(schedules.length, 4, JSON.stringify(schedules.map((s) => s.name)));
assert.ok(schedules.every((s) => s.target_session_id === mgr), "aimed at the manager chat");
console.log("[api] 4 task-bound schedules made for the due time and 3 milestones");

// The user deletes the F0b wake-up: the task now warns, and the milestone says it wakes nothing.
const f0b = detail.task.milestones.find((m) => m.label === "F0b");
[status] = await call("DELETE", "/api/schedules/" + f0b.scheduleId);
assert.ok(status === 200 || status === 204, "schedule deleted: " + status);
for (let i = 0; ; i++) {
  detail = (await call("GET", "/api/tasks/" + task.id))[1].data;
  if (detail.task.milestones.find((m) => m.label === "F0b").scheduleId === null) break;
  if (i > 100) assert.fail("the deleted schedule is still named");
  await new Promise((r) => setTimeout(r, 100));
}
assert.equal(detail.wakeWarnings.length, 1, JSON.stringify(detail.wakeWarnings));
assert.match(detail.wakeWarnings[0].message, /Nothing wakes a chat before "F0b"/);
console.log("[api] deleting F0b's wake-up makes the task warn:", detail.wakeWarnings[0].message);

// Pair limits: the window, one project's number and one pair's.
[status, body] = await call("PUT", "/api/settings/ai", { session_collab: { pairLimitWindowMinutes: 90, projectPairLimits: { nxsys: 30 }, pairLimits: { [`${dr}|${mgr}`]: 0 } } });
assert.equal(status, 200, JSON.stringify(body));
const [a, b] = [mgr, dr].sort();
sql(`INSERT INTO collab_budget(first,second,used,extra,window_start) VALUES(${q(a)},${q(b)},7,0,${Date.now()})`);
const limits = (await call("GET", "/api/sessions-collab/pair-limits"))[1].data;
assert.equal(limits.windowMinutes, 90);
assert.equal(limits.projects.find((p) => p.name === "nxsys").limit, 30);
const pair = limits.pairs.find((p) => p.key === `${a}|${b}`);
assert.equal(pair.limit, 0, "0 = no limit for this pair");
assert.equal(pair.used, 7);
[status] = await call("PUT", "/api/settings/ai", { session_collab: { pairLimitWindowMinutes: "soon" } });
assert.equal(status, 400, "a window that is not a number is refused");
console.log("[api] pair limits listed: window 90 min, nxsys 30, the DR pair unlimited with 7 sent");

const browser = await chromium.launch({ executablePath: need("CHROME"), headless: true });
for (const [device, viewport] of [["desktop", { width: 1440, height: 900 }], ["phone-390", { width: 390, height: 844 }]]) {
  const ctx = await browser.newContext({ viewport, deviceScaleFactor: 2, timezoneId: zone });
  await ctx.addInitScript((t) => {
    try {
      localStorage.setItem("ppm-auth-token", t);
      localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", familiarity: null, goal: null, currentStep: null, completed: [], skipped: [], projectName: null, sessionId: null }));
    } catch { /* opaque origin */ }
  }, token);
  const page = await ctx.newPage();
  page.on("pageerror", (e) => console.log("[page error]", e.message));
  await page.goto(`${base}/project/nxsys?openTask=${task.id}`);
  const card = page.locator('[data-task-card="milestones"]').first();
  try {
    await card.waitFor({ timeout: 20_000 });
    await page.getByText(/Nothing wakes a chat before "F0b"/).first().waitFor({ timeout: 10_000 });
  } catch (e) {
    await page.screenshot({ path: join(out, `fail-task-${device}.png`) }).catch(() => {});
    throw e;
  }
  assert.match(await card.innerText(), /F0b[\s\S]*no wake-up/);
  assert.match(await card.innerText(), /Go\/no-go[\s\S]*wakes the chat at that time/);
  // The milestones' wake-ups are listed in their card, not again as reminders: only the due time's stays there.
  await page.locator("[data-task-reminder]").first().waitFor({ timeout: 10_000 });
  assert.equal(await page.locator("[data-task-reminder]").count(), 1, "only the due time's reminder");
  await page.waitForTimeout(400);
  await page.screenshot({ path: join(out, `task-milestones-${device}.png`) });
  await card.scrollIntoViewIfNeeded();
  await card.screenshot({ path: join(out, `task-milestones-card-${device}.png`) });

  await page.goto(`${base}/?openSettings=tools`);
  const limitsList = page.getByText("Limits for one project or pair").first();
  try {
    await limitsList.waitFor({ timeout: 20_000 });
  } catch (e) {
    await page.screenshot({ path: join(out, `fail-settings-${device}.png`) }).catch(() => {});
    throw e;
  }
  await page.getByText("Count window").first().scrollIntoViewIfNeeded();
  await page.waitForTimeout(400);
  await page.screenshot({ path: join(out, `settings-session-collab-${device}.png`) });
  await limitsList.scrollIntoViewIfNeeded();
  await page.waitForTimeout(300);
  await page.screenshot({ path: join(out, `settings-pair-limits-${device}.png`) });
  const limitsBlock = page.locator('section[aria-label="Pairs"]').last().locator("xpath=..");
  assert.match(await limitsBlock.innerText(), /(DR window ↔ QL Nxsys|QL Nxsys ↔ DR window)[\s\S]*7 used in this window/);
  await limitsBlock.screenshot({ path: join(out, `settings-pair-limits-block-${device}.png`) });
  await ctx.close();
  console.log(`[ok] ${device}`);
}
await browser.close();
console.log("timed tasks e2e: all checks passed");
process.exit(0);
