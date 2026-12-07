// The Schedules window's details pane, end to end, on the production Vite bundle against a
// disposable server (tests/e2e/fixtures/schedules-detail-server.ts) seeded with one project, three
// chats written as real-shaped Claude transcripts and one schedule of each kind. Checks, on a 1440
// desktop and a 390 phone: Open chat opens the chat that owns the schedule (a script's owner, a
// reminder's chat, a prompt schedule's own chat); a Recent runs row opens that run at its own turn
// in the chat, an older run with no turn id opens only the chat, and a script tick offers nothing;
// the "Owned by chat" caption says what owning does; and a 6-field cron reads "Every 3 minutes".
//
// Run it in the capped e2e image (Chromium, Node 20, playwright-core):
//
//   docker run --rm --cpus=4 --memory=3g --ulimit core=0 -e NODE_OPTIONS=--max-old-space-size=1536 \
//     -e IS_SANDBOX=1 -v <repo>:/app:ro -v ppm-e2e-nm:/app/node_modules -v <out>:/out -v <web>:/web -w /app \
//     -e PPM_SCHED_DETAIL_ARTIFACTS=/out -e PPM_SCHED_DETAIL_WEB_DIR=/web ppm-e2e-chromium:latest \
//     sh -c 'bun install --frozen-lockfile && node tests/e2e/schedules-detail-e2e.mjs'
//
// PPM_SCHED_DETAIL_WEB_DIR keeps the bundle (built on the first run); PPM_SCHED_DETAIL_ARTIFACTS
// keeps the screenshots and the server log.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { existsSync } from "node:fs";
import { mkdtemp, mkdir, writeFile } from "node:fs/promises";
import { createServer } from "node:net";
import { homedir, tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

const sandbox = await mkdtemp(join(tmpdir(), "ppm-sched-detail-e2e-"));
const artifacts = process.env.PPM_SCHED_DETAIL_ARTIFACTS ? resolve(process.env.PPM_SCHED_DETAIL_ARTIFACTS) : join(sandbox, "artifacts");
const ppm = join(sandbox, "ppm"), home = join(sandbox, "home"), projects = join(sandbox, "projects");
await Promise.all([artifacts, ppm, home, projects].map((p) => mkdir(p, { recursive: true })));

async function command(cmd, args) {
  const child = spawn(cmd, args, { cwd: process.cwd(), stdio: ["ignore", "pipe", "pipe"] });
  let log = ""; child.stdout.on("data", (s) => log += s); child.stderr.on("data", (s) => log += s);
  const code = await new Promise((done, reject) => { child.on("exit", done); child.on("error", reject); });
  if (code) throw new Error(`${cmd} ${args.join(" ")} exited ${code}: ${log}`);
  return log;
}

const webDir = process.env.PPM_SCHED_DETAIL_WEB_DIR ? resolve(process.env.PPM_SCHED_DETAIL_WEB_DIR) : join(sandbox, "web");
if (!existsSync(join(webDir, "index.html"))) {
  await writeFile(join(artifacts, "vite.log"), await command("bun", ["node_modules/vite/bin/vite.js", "build", "--outDir", webDir, "--emptyOutDir"]));
}

const listener = createServer(); await new Promise((r) => listener.listen(0, "127.0.0.1", r));
const port = listener.address().port; await new Promise((r) => listener.close(r));
const web = `http://127.0.0.1:${port}`;
let serverLog = "";
const server = spawn("bun", ["tests/e2e/fixtures/schedules-detail-server.ts"], {
  cwd: process.cwd(), stdio: ["ignore", "pipe", "pipe"],
  env: { ...process.env, PPM_HOME: ppm, HOME: home, USERPROFILE: home, PPM_HTML_TEST_REAL_HOME: homedir(), PPM_HTML_TEST_PORT: String(port),
    PPM_SCHED_DETAIL_WEB_DIR: webDir, PPM_SCHED_DETAIL_PROJECTS: projects, TZ: process.env.TZ ?? "Asia/Saigon", PPM_ALLOW_PROD_DB: "" },
});
server.stdout.on("data", (s) => serverLog += s); server.stderr.on("data", (s) => serverLog += s);
console.log(`fixture server pid ${server.pid}`);

const results = [];
async function check(name, fn) {
  const started = Date.now();
  try { await fn(); results.push({ name, ok: true, ms: Date.now() - started }); console.log(`PASS ${name}`); }
  catch (e) { results.push({ name, ok: false, error: String(e?.stack ?? e) }); console.log(`FAIL ${name}\n${e?.stack ?? e}`); }
}
async function until(label, fn, ms = 20000) {
  const end = Date.now() + ms;
  for (;;) { try { if (await fn()) return; } catch { /* retry */ } if (Date.now() > end) throw new Error(`timed out: ${label}`); await new Promise((r) => setTimeout(r, 200)); }
}
const getJson = async (path) => (await fetch(`${web}${path}`, { headers: { Connection: "close" } })).json();
const pageInit = () => {
  if (window.top !== window) return;
  localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", familiarity: null, goal: null, currentStep: null, completed: [], skipped: [], projectName: null, sessionId: null }));
};

/**
 * Where the row starting turn `turnId` sits in the chat that shows it: inside its scroll box's
 * visible height or not. Null while no such row is drawn.
 */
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

const height = async (locator) => Math.round((await locator.boundingBox()).height);

/** A screenshot of the chat behind the Schedules window, with the window hidden for that moment. */
async function chatShot(page, path) {
  const hide = (v) => page.evaluate((visibility) => {
    const win = document.querySelector('[data-window-kind="schedules"]');
    if (win) win.style.visibility = visibility;
  }, v);
  await hide("hidden");
  await page.screenshot({ path });
  await hide("");
}
const OWNER_CAPTION = /Lists this schedule in that chat's footer, nothing more\. Where it runs, its permissions and its notifications\s+stay as they are, and deleting that chat does not delete it\./;

let browser;
try {
  await until("fixture healthy", async () => (await fetch(`${web}/api/health`, { headers: { Connection: "close" } })).ok, 90000);
  const seeded = await getJson("/__sched-detail/seeded");
  const { ids, runs, chats } = seeded;
  const deployTurn = (n) => chats.deploy.turnIds[n - 1];
  const pwPath = process.env.PPM_PLAYWRIGHT_MODULE;
  const pw = pwPath ? await import(pathToFileURL(pwPath).href) : await import("playwright-core");
  browser = await pw.chromium.launch({ headless: true, ...(process.env.PPM_PLAYWRIGHT_EXECUTABLE ? { executablePath: process.env.PPM_PLAYWRIGHT_EXECUTABLE } : {}) });

  await check("runs keep their turn ids from the server", async () => {
    const listed = (await getJson(`/api/schedules/${ids.deployCheck}/runs`)).data;
    const byId = Object.fromEntries(listed.map((r) => [r.id, r]));
    assert.equal(byId[runs.newest].turn_id, deployTurn(30));
    assert.equal(byId[runs.middle].turn_id, deployTurn(12));
    assert.equal(byId[runs.older].turn_id ?? null, null);
  });

  // ---------------- desktop 1440 ----------------
  const desktop = await browser.newContext({ serviceWorkers: "block", viewport: { width: 1440, height: 900 } });
  await desktop.addInitScript(pageInit);
  const page = await desktop.newPage();
  const errors = []; page.on("pageerror", (e) => errors.push(String(e)));
  await page.goto(`${web}/project/alpha`);
  const railButton = page.locator('[data-rail-util="schedules"]');
  const app = page.locator('[data-schedules-app="window"]');
  const openWindow = async () => { await railButton.click(); await app.waitFor({ timeout: 15000 }); };
  const detailOf = (id) => app.locator(`aside [data-schedule-detail="${id}"]`);
  // A second click on the selected row closes its details, so click only when they are not shown.
  const select = async (id) => {
    if (!(await detailOf(id).isVisible())) await app.locator(`[data-schedule-row="${id}"]`).click();
    await detailOf(id).waitFor();
    return detailOf(id);
  };

  await check("1440: a 6-field cron reads in words, and the owner caption says what owning does", async () => {
    await railButton.waitFor({ timeout: 30000 });
    await openWindow();
    await until("rows", async () => (await app.locator("[data-schedule-row]").count()) === 3);
    const detail = await select(ids.mailWatch);
    const when = await detail.locator("dl").innerText();
    assert.match(when, /0 \*\/3 \* \* \* \*/, "the cron itself is still shown");
    assert.match(when, /In words\s+Every 3 minutes/);
    assert.match(await detail.locator("[data-owner-caption]").innerText(), OWNER_CAPTION);
    await page.screenshot({ path: join(artifacts, "01-desktop-1440-mail-watch.png") });
  });

  await check("1440: a script's runs are ticks with no chat, and none of them offers to open one", async () => {
    const detail = detailOf(ids.mailWatch);
    await until("three runs", async () => (await detail.locator("[data-run]").count()) === 3);
    assert.equal(await detail.locator("[data-open-run]").count(), 0);
  });

  await check("1440: Open chat on a script opens the chat that owns it", async () => {
    const button = detailOf(ids.mailWatch).locator(`[data-open-schedule-chat="${chats.owner.id}"]`);
    assert.equal(await button.getAttribute("title"), "Open the chat that owns it");
    assert.equal(await height(button), 28, "a 28px text button");
    await button.click();
    await until("owner chat shown", async () => page.url().includes(`/chat/claude/${chats.owner.id}`) && (await turnPlace(page, chats.owner.turnIds[0])) !== null, 30000);
    await chatShot(page, join(artifacts, "02-desktop-1440-owner-chat-opened.png"));
  });

  await check("1440: a Recent runs row opens that run at its own turn in the chat (turn 12)", async () => {
    await openWindow();
    const detail = await select(ids.deployCheck);
    const middle = detail.locator(`[data-open-run="${runs.middle}"]`);
    await middle.waitFor();
    assert.equal(await middle.getAttribute("data-run-turn"), deployTurn(12));
    assert.equal(await middle.getAttribute("title"), "Open this run in its chat");
    assert.equal(await height(middle), 24, "a 24px icon button");
    await page.screenshot({ path: join(artifacts, "03-desktop-1440-deploy-runs.png") });
    await middle.click();
    await until("deploy chat shown", async () => page.url().includes(`/chat/claude/${chats.deploy.id}`), 30000);
    await until("turn 12 on screen", async () => (await turnPlace(page, deployTurn(12)))?.inView, 30000);
    const place = await turnPlace(page, deployTurn(12));
    assert(place.canScroll, "the chat is long enough that landing on turn 12 means something");
    await chatShot(page, join(artifacts, "04-desktop-1440-run-turn-12.png"));
  });

  await check("1440: the newer run lands on its own turn (turn 30), not on turn 12", async () => {
    await openWindow();
    const detail = await select(ids.deployCheck);
    await detail.locator(`[data-open-run="${runs.newest}"]`).click();
    await until("turn 30 on screen", async () => (await turnPlace(page, deployTurn(30)))?.inView, 30000);
    const twelve = await turnPlace(page, deployTurn(12));
    assert(!twelve?.inView, `turn 12 is off screen now (${JSON.stringify(twelve)})`);
    await chatShot(page, join(artifacts, "05-desktop-1440-run-turn-30.png"));
  });

  await check("1440: an older run with no turn id opens its chat and says it cannot say where", async () => {
    await openWindow();
    const detail = await select(ids.deployCheck);
    const older = detail.locator(`[data-open-run="${runs.older}"]`);
    assert.equal(await older.getAttribute("data-run-turn"), "");
    assert.match(await older.getAttribute("title"), /where in it was not recorded/);
    await older.click();
    await until("deploy chat shown", async () => page.url().includes(`/chat/claude/${chats.deploy.id}`), 30000);
  });

  await check("1440: Open chat on a reminder and on an unowned prompt schedule", async () => {
    await openWindow();
    const reminder = await select(ids.deployCheck);
    const toReminder = reminder.locator(`[data-open-schedule-chat="${chats.deploy.id}"]`);
    assert.equal(await toReminder.getAttribute("title"), "Open the chat it sends into");
    assert.equal(await reminder.locator("[data-owner-caption]").count(), 0, "a reminder has no Owned by card");
    const prompt = await select(ids.nightly);
    const toRuns = prompt.locator(`[data-open-schedule-chat="${chats.digest.id}"]`);
    assert.equal(await toRuns.getAttribute("title"), "Open the chat its runs go into");
    await toRuns.click();
    await until("digest chat shown", async () => page.url().includes(`/chat/claude/${chats.digest.id}`), 30000);
  });
  assert.deepEqual(errors.filter((e) => !/serviceWorker/.test(e)), [], "no page errors on the desktop");
  await desktop.close();

  // ---------------- phone 390 ----------------
  const phone = await browser.newContext({ serviceWorkers: "block", viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true, deviceScaleFactor: 2 });
  await phone.addInitScript(pageInit);
  const p = await phone.newPage();
  const phoneErrors = []; p.on("pageerror", (e) => phoneErrors.push(String(e)));
  await p.goto(`${web}/project/alpha`);
  const openSchedulesTab = async () => {
    await p.getByRole("button", { name: "Open menu" }).first().click();
    const tile = p.locator('[data-drawer-tile="schedules"]');
    await tile.waitFor({ timeout: 15000 });
    await tile.click();
    await p.locator('[data-schedules-app="phone"]').waitFor({ timeout: 15000 });
    await until("cards", async () => (await p.locator("[data-schedule-card]").count()) === 3);
  };
  const openSheet = async (id) => {
    const card = p.locator(`[data-schedule-card="${id}"]`);
    await card.scrollIntoViewIfNeeded();
    await card.locator("button").first().click();
    const detail = p.locator(`[data-schedule-detail="${id}"]`).last();
    await detail.waitFor();
    return detail;
  };

  await check("390: the details sheet reads the cron in words and explains Owned by", async () => {
    await openSchedulesTab();
    const detail = await openSheet(ids.mailWatch);
    assert.match(await detail.locator("dl").innerText(), /In words\s+Every 3 minutes/);
    assert.match(await detail.locator("[data-owner-caption]").innerText(), OWNER_CAPTION);
    assert(await p.evaluate(() => document.scrollingElement.scrollWidth <= window.innerWidth + 1), "no sideways scroll");
    await p.screenshot({ path: join(artifacts, "06-phone-390-mail-watch.png") });
  });

  await check("390: Open chat opens the owning chat as a tab", async () => {
    const detail = p.locator(`[data-schedule-detail="${ids.mailWatch}"]`).last();
    const button = detail.locator(`[data-open-schedule-chat="${chats.owner.id}"]`);
    assert.equal(await height(button), 26, "a 26px text button on a phone");
    await button.click();
    await until("owner chat shown", async () => p.url().includes(`/chat/claude/${chats.owner.id}`) && (await turnPlace(p, chats.owner.turnIds[0])) !== null, 30000);
    assert.equal(await p.locator(`[data-schedule-detail="${ids.mailWatch}"]`).count(), 0, "the sheet does not stay over the chat");
    await p.screenshot({ path: join(artifacts, "07-phone-390-owner-chat.png") });
  });

  await check("390: a Recent runs row opens that run at its turn", async () => {
    await openSchedulesTab();
    const detail = await openSheet(ids.deployCheck);
    const middle = detail.locator(`[data-open-run="${runs.middle}"]`);
    await middle.scrollIntoViewIfNeeded();
    assert.equal(await height(middle), 22, "a 22px icon button on a phone");
    await p.screenshot({ path: join(artifacts, "08-phone-390-deploy-runs.png") });
    await middle.click();
    await until("deploy chat shown", async () => p.url().includes(`/chat/claude/${chats.deploy.id}`), 30000);
    await until("turn 12 on screen", async () => (await turnPlace(p, deployTurn(12)))?.inView, 30000);
    await p.screenshot({ path: join(artifacts, "09-phone-390-run-turn-12.png") });
  });
  assert.deepEqual(phoneErrors.filter((e) => !/serviceWorker/.test(e)), [], "no page errors on the phone");
  await phone.close();
} finally {
  await browser?.close().catch(() => {});
  server.kill("SIGTERM");
  await new Promise((r) => setTimeout(r, 500));
  if (server.exitCode === null) server.kill("SIGKILL");
  console.log(`fixture server pid ${server.pid} stopped`);
  await writeFile(join(artifacts, "server.log"), serverLog);
  await writeFile(join(artifacts, "results.json"), JSON.stringify(results, null, 2));
}
const failed = results.filter((r) => !r.ok);
console.log(`\n${results.length - failed.length} passed, ${failed.length} failed`);
process.exit(failed.length ? 1 : 0);
