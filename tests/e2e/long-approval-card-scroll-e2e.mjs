// Long approval cards stay answerable (ppm/213, 09/12/2026): a script schedule card with a long script
// filled the chat and pushed Allow/Deny below the window, reachable only by zooming the page out.
// On the production Vite bundle, at 1440×900 and on a 390×844 phone, against the real fixture servers:
//   S1  a 150-line script proposed by an AI: the deferred card above the composer;
//   S2  the same script when the AI asks to turn the schedule back on: the card in the transcript;
//   D1  a 150-statement `db_execute` change: the card in the transcript.
// For each it measures, in the browser: the answer button is inside the viewport and is what a tap
// at its centre lands on; the long block scrolls inside its own cap; "Show all" lifts the cap and the
// block then holds the whole text, readable to its last line above the sticky answer row; and the
// transcript keeps room of its own. S1 is allowed and D1 declined by real clicks.
//
// PPM_LONG_CARD_SHOTS_ONLY=1 takes the same screenshots and measurements without asserting, for a
// "before" run on a build without the fix (where clicks that cannot land are dispatched instead).
//
// Run it in the capped e2e image (see tests/e2e/docker/):
//   docker run --rm --cpus=4 --memory=3g --ulimit core=0 -v <repo>:/app:ro -v ppm-e2e-nm:/app/node_modules \
//     -v <out>:/out -v <web>:/web -w /app -e IS_SANDBOX=1 -e PPM_LONG_CARD_ARTIFACTS=/out -e PPM_LONG_CARD_WEB_DIR=/web \
//     ppm-e2e-chromium:latest sh -c 'bun install --frozen-lockfile && node tests/e2e/long-approval-card-scroll-e2e.mjs'
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { cpSync, existsSync } from "node:fs";
import { mkdtemp, mkdir, writeFile } from "node:fs/promises";
import { tmpdir, homedir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { createServer } from "node:net";
import { randomBytes } from "node:crypto";
import { createKit, pageInit } from "./fixtures/session-turn-refs-helpers.mjs";
import { schedKit } from "./fixtures/session-schedules-steps.mjs";

const SHOTS_ONLY = process.env.PPM_LONG_CARD_SHOTS_ONLY === "1";
const sandbox = await mkdtemp(join(tmpdir(), "ppm-long-card-e2e-"));
const artifacts = process.env.PPM_LONG_CARD_ARTIFACTS ? resolve(process.env.PPM_LONG_CARD_ARTIFACTS) : join(sandbox, "artifacts");
await mkdir(artifacts, { recursive: true });

async function command(cmd, args) {
  const child = spawn(cmd, args, { cwd: process.cwd(), stdio: ["ignore", "pipe", "pipe"] });
  let log = ""; child.stdout.on("data", (s) => log += s); child.stderr.on("data", (s) => log += s);
  const code = await new Promise((done, reject) => { child.on("exit", done); child.on("error", reject); });
  if (code) throw new Error(`${cmd} ${args.join(" ")} exited ${code}: ${log}`);
  return log;
}
const webDir = process.env.PPM_LONG_CARD_WEB_DIR ? resolve(process.env.PPM_LONG_CARD_WEB_DIR) : join(sandbox, "web");
if (!existsSync(join(webDir, "index.html"))) {
  await writeFile(join(artifacts, "vite.log"), await command("bun", ["node_modules/vite/bin/vite.js", "build", "--outDir", webDir, "--emptyOutDir"]));
}
// The db-tools fixture insists on Monaco being staged, as a release build has it.
if (!existsSync(join(webDir, "assets/monaco/vs/loader.js"))) cpSync(resolve("node_modules/monaco-editor/min/vs"), join(webDir, "assets/monaco/vs"), { recursive: true });

async function freePort() {
  const l = createServer(); await new Promise((r) => l.listen(0, "127.0.0.1", r));
  const port = l.address().port; await new Promise((r) => l.close(r));
  return port;
}

const SCRIPT = [
  "// Watches a queue and wakes the review chat only when something new arrived.",
  ...Array.from({ length: 147 }, (_, i) => `ctx.log("check step ${String(i + 1).padStart(3, "0")}: compare the queue snapshot with the last state");`),
  "export default async function main(ctx) { ctx.log(\"LAST LINE OF THE SCRIPT\"); }",
].join("\n");
const SCRIPT_LAST = "LAST LINE OF THE SCRIPT";
const DESCRIPTION = "Runs the queue check without any AI. ".repeat(24).trim();
const SQL = Array.from({ length: 150 }, (_, i) => `UPDATE items SET name = 'renamed-${String(i + 1).padStart(3, "0")}' WHERE id = ${(i % 3) + 1};`).join("\n");
const SQL_LAST = "renamed-150";

const VIEWPORTS = [
  { tag: "desktop-1440", options: { viewport: { width: 1440, height: 900 } } },
  { tag: "phone-390", options: { viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true } },
];

const passed = [];
const measurements = [];
const failures = [];
const ok = (name) => { passed.push(name); console.log(`PASS ${name}`); };
const check = (cond, message) => { if (!SHOTS_ONLY) assert(cond, message); else if (!cond) console.log(`(before) ${message}`); };

/**
 * Measures one card in the page: whether `button` can be pressed where it is, whether the long block
 * (`pre` holding `firstLine`) scrolls inside, and what room the transcript keeps.
 */
async function measure(page, card, buttonName, firstLine) {
  const button = card.getByRole("button", { name: buttonName, exact: true }).first();
  const reach = await button.evaluate((el) => {
    const r = el.getBoundingClientRect();
    const hit = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
    return {
      top: Math.round(r.top), bottom: Math.round(r.bottom), height: Math.round(r.height), viewportHeight: innerHeight,
      inView: r.top >= 0 && r.bottom <= innerHeight && r.left >= 0 && r.right <= innerWidth,
      pressable: !!hit && (hit === el || el.contains(hit)),
    };
  });
  const block = card.locator("pre").filter({ hasText: firstLine }).first();
  const inner = await block.evaluate((el) => {
    const before = el.scrollTop;
    el.scrollTop = el.scrollHeight;
    const scrolled = el.scrollTop > before;
    el.scrollTop = 0;
    return { clientHeight: el.clientHeight, scrollHeight: el.scrollHeight, scrollsInside: scrolled };
  });
  const list = await page.locator("[data-chat-list]:visible").first().evaluate((el) => Math.round(el.getBoundingClientRect().height)).catch(() => null);
  return { button: reach, block: inner, transcriptHeight: list };
}

/** Lifts the block's cap and reads it whole, then scrolls its scroller to the end. */
async function expandAndRead(card, firstLine, full, lastLine) {
  const block = card.locator("pre").filter({ hasText: firstLine }).first();
  const toggle = block.locator("xpath=following-sibling::button[1]");
  if (!(await toggle.count())) return { expanded: false };
  await toggle.click();
  // The reader pressed Show all to read from the top: the first line must still be in front of
  // them, not scrolled away by a transcript that follows its bottom.
  await block.page().waitForTimeout(800);
  const firstLineVisible = await block.evaluate((el, first) => {
    const node = [...el.querySelectorAll("*"), el].flatMap((n) => [...n.childNodes]).find((n) => n.nodeType === 3 && n.textContent.includes(first));
    if (!node) return false;
    const range = document.createRange();
    range.setStart(node, node.textContent.indexOf(first));
    range.setEnd(node, node.textContent.indexOf(first) + first.length);
    const r = range.getBoundingClientRect();
    return r.top >= 0 && r.bottom <= innerHeight;
  }, firstLine);
  const read = await block.evaluate((el, [text, last]) => {
    const style = getComputedStyle(el);
    let scroller = el.parentElement;
    while (scroller && !(/(auto|scroll)/.test(getComputedStyle(scroller).overflowY) && scroller.scrollHeight > scroller.clientHeight)) scroller = scroller.parentElement;
    // Down to where the block's last line sits just above the card's sticky answer row.
    const row = el.closest("[data-collab-approval], [data-db-execute-approval], [data-approval-request]")?.querySelector("[data-approval-actions]");
    if (scroller) scroller.scrollTop += el.getBoundingClientRect().bottom - (row?.getBoundingClientRect().top ?? innerHeight) + 8;
    const r = el.getBoundingClientRect();
    const rowTop = row?.getBoundingClientRect().top ?? innerHeight;
    const range = document.createRange();
    const node = [...el.querySelectorAll("*"), el].flatMap((n) => [...n.childNodes]).find((n) => n.nodeType === 3 && n.textContent.includes(last));
    let lastLineVisible = false;
    if (node) {
      range.setStart(node, node.textContent.indexOf(last));
      range.setEnd(node, node.textContent.indexOf(last) + last.length);
      const lr = range.getBoundingClientRect();
      lastLineVisible = lr.top >= 0 && lr.bottom <= Math.min(innerHeight, rowTop) + 1;
    }
    return {
      expanded: el.getAttribute("data-capped-block") === "open", maxHeight: style.maxHeight,
      whole: el.innerText.replace(/\r/g, "").trim() === text.trim(), scrollsInside: el.scrollHeight > el.clientHeight + 1,
      lastLineVisible, blockBottom: Math.round(r.bottom), rowTop: Math.round(rowTop),
    };
  }, [full, lastLine]);
  return { ...read, firstLineVisible };
}

async function press(button) {
  if (SHOTS_ONLY) await button.dispatchEvent("click"); else await button.click({ timeout: 5000 });
}

/** One card at one viewport: shoot, measure, expand, shoot, and assert what the fix promises. */
async function examine({ label, page, cardLocator, buttonName, firstLine, full, lastLine }) {
  const card = cardLocator(page);
  await card.waitFor({ timeout: 30000 });
  await page.waitForTimeout(400);
  await page.screenshot({ path: join(artifacts, `${label}.png`) });
  const m = await measure(page, card, buttonName, firstLine);
  const expanded = await expandAndRead(card, firstLine, full, lastLine);
  const afterExpand = expanded.expanded ? (await measure(page, card, buttonName, firstLine)).button : null;
  if (expanded.expanded) await page.screenshot({ path: join(artifacts, `${label}-expanded.png`) });
  measurements.push({ label, ...m, expanded, buttonAfterExpand: afterExpand });
  console.log(`${label}: ${JSON.stringify({ ...m, expanded, buttonAfterExpand: afterExpand })}`);
  check(m.button.inView && m.button.pressable, `${label}: "${buttonName}" is on screen and pressable (${JSON.stringify(m.button)})`);
  check(m.block.scrollsInside && m.block.clientHeight < m.button.viewportHeight / 2, `${label}: the long block scrolls inside its cap (${JSON.stringify(m.block)})`);
  check(m.transcriptHeight === null || m.transcriptHeight >= 80, `${label}: the transcript keeps room (${m.transcriptHeight}px)`);
  check(expanded.expanded && expanded.maxHeight === "none" && expanded.whole, `${label}: Show all lifts the cap and shows the whole text (${JSON.stringify(expanded)})`);
  check(expanded.firstLineVisible, `${label}: right after Show all the first line is still in view (${JSON.stringify(expanded)})`);
  check(expanded.lastLineVisible, `${label}: the last line reads above the answer row once scrolled to (${JSON.stringify(expanded)})`);
  check(afterExpand?.inView && afterExpand?.pressable, `${label}: "${buttonName}" stays pressable with the whole text open (${JSON.stringify(afterExpand)})`);
  if (!SHOTS_ONLY) ok(`${label}: answerable, scrolls inside, expands to the whole text`);
}

function startServer(script, env) {
  const child = spawn("bun", [script], { env, cwd: process.cwd(), stdio: ["ignore", "pipe", "pipe"] });
  child.log = ""; child.stdout.on("data", (s) => child.log += s); child.stderr.on("data", (s) => child.log += s);
  console.log(`${script} started, pid ${child.pid}`);
  return child;
}
async function stopServer(child, name) {
  if (!child) return;
  if (child.exitCode === null) {
    const exited = new Promise((r) => child.once("exit", r));
    child.kill("SIGTERM");
    await Promise.race([exited, new Promise((r) => setTimeout(r, 10000))]);
    if (child.exitCode === null) child.kill("SIGKILL");
  }
  console.log(`${name} pid ${child.pid} stopped`);
  await writeFile(join(artifacts, `${name}.log`), child.log);
}

const modulePath = process.env.PPM_PLAYWRIGHT_MODULE;
const pw = modulePath ? await import(pathToFileURL(modulePath).href) : await import("playwright");
const executablePath = process.env.PPM_PLAYWRIGHT_EXECUTABLE;
const browser = await pw.chromium.launch({ headless: true, ...(executablePath ? { executablePath } : {}) });
const started = Date.now();
let current = null;
let schedServer = null, dbServer = null;

// ─────────────────────────────── S1, S2: a script schedule ───────────────────────────────
try {
  const base = join(sandbox, "sched");
  const ppm = join(base, "ppm"), home = join(base, "home"), projects = join(base, "projects");
  await Promise.all([ppm, home, projects].map((p) => mkdir(p, { recursive: true })));
  const port = await freePort();
  const web = `http://127.0.0.1:${port}`;
  const env = {
    ...process.env, PPM_HOME: ppm, HOME: home, USERPROFILE: home, PPM_HTML_TEST_REAL_HOME: homedir(), PPM_HTML_TEST_PORT: String(port),
    PPM_SCHED_WEB_DIR: webDir, PPM_SCHED_PROJECTS: projects, TZ: process.env.TZ ?? "Asia/Saigon",
  };
  delete env.PPM_ALLOW_PROD_DB;
  schedServer = startServer("tests/e2e/fixtures/session-schedules-server.ts", env);
  const kit = createKit({ web, artifacts, currentPage: () => current });
  const sk = schedKit(kit, web);
  await kit.until("schedule fixture healthy", async () => (await fetch(`${web}/api/health`, { headers: { Connection: "close" } })).ok, 90000, 300);
  const { alpha } = await sk.route("/project");
  await kit.post("/api/projects", { name: "alpha", path: alpha });
  const A = await sk.newSession("QL Slack");

  await sk.plan(A.id, { steps: [
    { call: "session_schedule_propose_script", args: {
      name: "slack-watch 24/7", description: DESCRIPTION, cron: "0 0 */6 * * *", timezone: "Asia/Ho_Chi_Minh",
      script: SCRIPT, timeoutMinutes: 5, permissionMode: "default",
    } },
    { say: "Proposed; carrying on." },
  ] });
  const contexts = [];
  for (const v of VIEWPORTS) {
    const context = await browser.newContext({ ...v.options, serviceWorkers: "block" });
    await context.addInitScript(pageInit);
    contexts.push({ ...v, context, page: await context.newPage() });
  }
  current = contexts[0].page;
  await sk.open(current, A);
  await sk.send(current, "Set up the Slack watch as a script schedule.");
  const deferred = (page) => page.locator("[data-deferred-approvals]:visible").first();
  for (const { tag, page } of contexts) {
    current = page;
    if (page !== contexts[0].page) await sk.open(page, A);
    await examine({ label: `S1-script-deferred-${tag}`, page, cardLocator: deferred, buttonName: "Allow once", firstLine: "Watches a queue", full: SCRIPT, lastLine: SCRIPT_LAST });
  }
  current = contexts[0].page;
  await press(deferred(current).getByRole("button", { name: "Allow once", exact: true }).first());
  const created = await kit.until("the schedule was created", async () => (await kit.api("/api/schedules")).data.find((s) => s.name === "slack-watch 24/7"), 30000, 300);
  ok(`S1 allowed by a real click: schedule #${created.id} exists`);

  await sk.idle(A.id);
  await sk.plan(A.id, { steps: [{ call: "session_schedule_set_enabled", args: { id: created.id, enabled: false } }, { say: "Paused." }] });
  await sk.send(current, "Pause the watch.");
  await kit.until("paused", async () => (await sk.stored(created.id)).enabled === 0, 30000, 200);
  await sk.idle(A.id);
  await sk.plan(A.id, { steps: [{ call: "session_schedule_set_enabled", args: { id: created.id, enabled: true } }] });
  await sk.send(current, "Turn the watch back on.");
  const slotCard = (page) => page.locator('[data-collab-approval="schedule"]:visible').filter({ hasText: "turn on a schedule" }).first();
  for (const { tag, page } of contexts) {
    current = page;
    if (page !== contexts[0].page) await sk.open(page, A);
    await examine({ label: `S2-script-in-transcript-${tag}`, page, cardLocator: slotCard, buttonName: "Deny", firstLine: "Watches a queue", full: SCRIPT, lastLine: SCRIPT_LAST });
  }
  current = contexts[0].page;
  await press(slotCard(current).getByRole("button", { name: "Deny", exact: true }).first());
  await kit.until("still paused after Deny", async () => (await sk.stored(created.id)).enabled === 0 && !(await slotCard(current).count()), 30000, 300);
  ok("S2 denied by a real click; the schedule stays paused");
  for (const c of contexts) await c.context.close();
  if (kit.failures?.length) failures.push(...kit.failures);
} catch (error) {
  failures.push({ scenario: "script schedule", error: String(error?.stack ?? error) });
  console.error(`FAIL script schedule: ${error?.stack ?? error}`);
  try { await current?.screenshot({ path: join(artifacts, "FAIL-script-schedule.png") }); } catch { /* page gone */ }
} finally {
  await stopServer(schedServer, "sched-server");
}

// ─────────────────────────────── D1: a long database change ───────────────────────────────
try {
  const base = join(sandbox, "db");
  const ppm = join(base, "ppm"), home = join(base, "home"), project = join(base, "project");
  await Promise.all([ppm, home, project].map((p) => mkdir(p, { recursive: true })));
  const port = await freePort();
  const web = `http://127.0.0.1:${port}`;
  const password = randomBytes(12).toString("hex");
  const env = {
    ...process.env, PPM_HOME: ppm, HOME: home, USERPROFILE: home, PPM_HTML_TEST_REAL_HOME: homedir(), PPM_HTML_TEST_PORT: String(port),
    PPM_DB_TOOLS_WEB_DIR: webDir, PPM_DB_TOOLS_E2E_TOKEN: password,
  };
  delete env.PPM_ALLOW_PROD_DB;
  delete env.NOTIFY_SOCKET;
  dbServer = startServer("tests/e2e/fixtures/db-tools-server.ts", env);
  const kit = createKit({ web, artifacts, currentPage: () => current });
  const api = async (path, init = {}) => {
    const res = await fetch(web + path, { ...init, headers: { "Content-Type": "application/json", Authorization: `Bearer ${password}`, Connection: "close" } });
    const body = await res.json(); assert(res.ok, `${path}: ${JSON.stringify(body)}`); return body;
  };
  await kit.until("db fixture healthy", async () => (await fetch(`${web}/api/health`, { headers: { Connection: "close" } })).ok, 90000, 300);
  const { path: dbPath } = await api("/__db-test/seed", { method: "POST" });
  await api("/api/db/connections", { method: "POST", body: JSON.stringify({ type: "sqlite", name: "Prod", connectionConfig: { type: "sqlite", path: dbPath }, groupName: "Live" }) });
  await api("/api/projects", { method: "POST", body: JSON.stringify({ name: "dbtools", path: project }) });
  const sessionId = (await api("/api/project/dbtools/chat/sessions", { method: "POST", body: JSON.stringify({ providerId: "claude", title: "DB change" }) })).data.id;
  const tab = { id: `chat-${sessionId}`, type: "chat", title: "DB change", projectId: "dbtools", closable: true, metadata: { projectName: "dbtools", sessionId, providerId: "claude" } };
  await api("/api/project/dbtools/workspace", { method: "PUT", body: JSON.stringify({ layout: { panels: { main: { id: "main", tabs: [tab], activeTabId: tab.id, tabHistory: [tab.id] } }, grid: [["main"]], focusedPanelId: "main" } }) });
  const signedIn = ([token]) => {
    if (window.top !== window) return;
    localStorage.setItem("ppm-auth-token", token);
    localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", familiarity: null, goal: null, currentStep: null, completed: [], skipped: [], projectName: null, sessionId: null }));
  };
  const composer = 'textarea[placeholder="Ask anything..."]:visible';
  const pages = [];
  for (const v of VIEWPORTS) {
    const context = await browser.newContext({ ...v.options, serviceWorkers: "block" });
    await context.addInitScript(signedIn, [password]);
    const page = await context.newPage();
    pages.push({ ...v, context, page });
  }
  current = pages[0].page;
  await current.goto(`${web}/project/dbtools`);
  await current.locator(composer).first().waitFor({ timeout: 30000 });
  const before = (await api("/__db-test/calls")).calls.length;
  await api("/__db-test/script", { method: "POST", body: JSON.stringify({ ops: [{ tool: "db_execute", args: { connection: "Prod", sql: SQL, reason: "Rename every item in one pass" } }] }) });
  await current.locator(composer).first().fill("rename everything");
  await current.locator(composer).first().press("Enter");
  // A border-2 box naming the change: the card, on builds with or without its data attribute.
  const dbCard = (page) => page.locator("div.border-2").filter({ hasText: "Approve a database change" }).last();
  for (const { tag, page } of pages) {
    current = page;
    // The turn is still running there, so the composer reads "Follow-up or Stop…": wait for the card itself.
    if (page !== pages[0].page) await page.goto(`${web}/project/dbtools`);
    await examine({ label: `D1-sql-in-transcript-${tag}`, page, cardLocator: dbCard, buttonName: "Decline", firstLine: "renamed-001", full: SQL, lastLine: SQL_LAST });
  }
  current = pages[0].page;
  await press(dbCard(current).getByRole("button", { name: "Decline", exact: true }).first());
  const call = await kit.until("db_execute answered", async () => (await api("/__db-test/calls")).calls.slice(before).find((c) => c.text !== undefined), 60000, 300);
  check(/declin|did not run|not run/i.test(call.text), `D1: the declined change reports it did not run (${call.text.slice(0, 200)})`);
  if (!SHOTS_ONLY) ok("D1 declined by a real click; the change did not run");
  for (const p of pages) await p.context.close();
  if (kit.failures?.length) failures.push(...kit.failures);
} catch (error) {
  failures.push({ scenario: "database change", error: String(error?.stack ?? error) });
  console.error(`FAIL database change: ${error?.stack ?? error}`);
  try { await current?.screenshot({ path: join(artifacts, "FAIL-database-change.png") }); } catch { /* page gone */ }
} finally {
  await stopServer(dbServer, "db-server");
  await browser.close();
  await writeFile(join(artifacts, "results.json"), JSON.stringify({ shotsOnly: SHOTS_ONLY, passed, failures, measurements }, null, 2));
  console.log(`${passed.length} checks passed, ${failures.length} failure(s) in ${Math.round((Date.now() - started) / 1000)} s; artifacts in ${artifacts}`);
  if (failures.length) process.exitCode = 1;
}
