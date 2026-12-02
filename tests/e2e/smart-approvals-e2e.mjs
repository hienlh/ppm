// Smart approvals end to end, on the production Vite bundle against the tool-cards fixture
// (tests/e2e/fixtures/ppm-tool-cards-server.ts), whose scripted provider asks for approval the way a
// real permission hook does and whose judge answers from PPM_SMART_JUDGE_ANSWER.
//
// 1. The upgrade question, unanswered on an install in use: Turn on moves an Ask chat to Smart.
// 2. The mode picker names Smart.
// 3. Project menu → Permissions: strictness and production words.
// 4. Bypass: a release runs with no card by default; Settings → Approvals → "Always-ask limits also
//    in Bypass" turned on, it asks, with the "Always asks" banner.
// 5. Smart: an in-between call the judge allows runs, marked "AI-approved" with its reason.
// Desktop 1440 and phone 390 for each.
//
//   PPM_PLAYWRIGHT_MODULE=/path/to/playwright-core/index.mjs node tests/e2e/smart-approvals-e2e.mjs
//
// PPM_SMART_WEB_DIR=<dir> serves that build; PPM_SMART_ARTIFACTS=<dir> keeps the screenshots.
import { spawn } from "node:child_process";
import { mkdtemp, mkdir, writeFile } from "node:fs/promises";
import { tmpdir, homedir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { createServer } from "node:net";
import assert from "node:assert/strict";

const sandbox = await mkdtemp(join(tmpdir(), "ppm-smart-e2e-"));
const artifacts = process.env.PPM_SMART_ARTIFACTS ? resolve(process.env.PPM_SMART_ARTIFACTS) : join(sandbox, "artifacts");
const ppm = join(sandbox, "ppm"), home = join(sandbox, "home"), project = join(sandbox, "demo");
await Promise.all([artifacts, ppm, home, project].map((p) => mkdir(p, { recursive: true })));

async function command(cmd, args, opts = {}) {
  const child = spawn(cmd, args, { cwd: process.cwd(), stdio: ["ignore", "pipe", "pipe"], ...opts });
  let log = ""; child.stdout.on("data", (s) => log += s); child.stderr.on("data", (s) => log += s);
  const code = await new Promise((done, reject) => { child.on("exit", done); child.on("error", reject); });
  if (code) throw new Error(`${cmd} ${args.join(" ")} exited ${code}: ${log}`);
  return log;
}

let webDir = process.env.PPM_SMART_WEB_DIR;
if (!webDir) {
  webDir = join(sandbox, "web");
  await writeFile(join(artifacts, "build.log"), await command("bun", ["node_modules/vite/bin/vite.js", "build", "--outDir", webDir]));
}

const listener = createServer(); await new Promise((r) => listener.listen(0, "127.0.0.1", r));
const port = listener.address().port; await new Promise((r) => listener.close(r));
const web = `http://127.0.0.1:${port}`;
const JUDGE = '{"verdict":"allow","hard_limit":null,"reason":"Runs the project\'s own lint script: routine work."}';
const env = {
  ...process.env, PPM_HOME: ppm, HOME: home, USERPROFILE: home, PPM_HTML_TEST_REAL_HOME: homedir(),
  PPM_HTML_TEST_PORT: String(port), PPM_TOOL_CARDS_WEB_DIR: webDir,
  PPM_FEATURE_INTROS_LEAVE: "smart-approvals-2026-11", PPM_SMART_JUDGE_ANSWER: JUDGE,
};
delete env.PPM_ALLOW_PROD_DB;
const backend = spawn("bun", ["tests/e2e/fixtures/ppm-tool-cards-server.ts"], { env, cwd: process.cwd(), stdio: ["ignore", "pipe", "pipe"] });
let serverLog = ""; backend.stdout.on("data", (s) => serverLog += s); backend.stderr.on("data", (s) => serverLog += s);
console.log(`fixture pid ${backend.pid} on port ${port}`);

async function until(label, fn, timeout = 30000) {
  const start = Date.now();
  let last;
  while (Date.now() - start < timeout) {
    try { last = await fn(); if (last) return last; } catch (e) { last = e; }
    await new Promise((r) => setTimeout(r, 100));
  }
  throw new Error(`Timeout: ${label} (last: ${last instanceof Error ? last.message : JSON.stringify(last)})`);
}
async function api(path, init = {}) {
  const response = await fetch(web + path, { ...init, headers: { "Content-Type": "application/json" } });
  const body = await response.json(); assert(response.ok, `${path}: ${JSON.stringify(body)}`); return body;
}

const NAME = "demo";
const results = [];
const record = (name) => { results.push({ name, passed: true }); console.log(`PASS ${name}`); };
const shot = async (page, name) => { await page.screenshot({ path: join(artifacts, `${name}.png`) }); };
const dismissTour = () => {
  if (window.top !== window) return;
  localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", familiarity: null, goal: null, currentStep: null, completed: [], skipped: [], projectName: null, sessionId: null }));
};
const openChat = async (sessionId, title) => {
  const tab = { id: `chat-${sessionId}`, type: "chat", title, projectId: NAME, closable: true, metadata: { projectName: NAME, sessionId, providerId: "claude" } };
  await api(`/api/project/${NAME}/workspace`, { method: "PUT", body: JSON.stringify({ layout: { panels: { main: { id: "main", tabs: [tab], activeTabId: tab.id, tabHistory: [tab.id] } }, grid: [["main"]], focusedPanelId: "main" } }) });
};
let browser;

try {
  await until("fixture healthy", async () => (await fetch(`${web}/api/health`)).ok, 60000);
  await command("git", ["init", "-q", project]);
  await api("/api/projects", { method: "POST", body: JSON.stringify({ name: NAME, path: project }) });
  const newChat = async (title) => (await api(`/api/project/${NAME}/chat/sessions`, { method: "POST", body: JSON.stringify({ providerId: "claude", title }) })).data.id;
  const askChat = await newChat("Old Ask chat");
  const modeRoute = (id) => `/api/project/${NAME}/chat/sessions/${id}/permission-mode`;
  await api(modeRoute(askChat), { method: "POST", body: JSON.stringify({ mode: "default" }) });
  await openChat(askChat, "Old Ask chat");

  const modulePath = process.env.PPM_PLAYWRIGHT_MODULE;
  const pw = modulePath ? await import(pathToFileURL(modulePath).href) : await import("playwright");
  browser = await pw.chromium.launch({ headless: true, executablePath: process.env.PPM_PLAYWRIGHT_EXECUTABLE || undefined });
  const desktop = await browser.newContext({ viewport: { width: 1440, height: 900 }, serviceWorkers: "block" });
  const phone = await browser.newContext({ viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true, deviceScaleFactor: 2, serviceWorkers: "block" });

  // 1. The upgrade question (no tour dismissal: the "new features" step is the tour's).
  const page = await desktop.newPage();
  const pageErrors = []; page.on("pageerror", (e) => pageErrors.push(String(e)));
  await page.goto(`${web}/project/${NAME}`);
  const step = page.getByRole("dialog").filter({ hasText: "Smart mode" });
  await step.waitFor({ timeout: 30000 });
  await page.waitForTimeout(400);
  await shot(page, "desktop-1440-upgrade-question");
  const mobile = await phone.newPage();
  await mobile.goto(`${web}/project/${NAME}`);
  await mobile.getByRole("dialog").filter({ hasText: "Smart mode" }).waitFor({ timeout: 30000 });
  await mobile.waitForTimeout(400);
  await shot(mobile, "phone-390-upgrade-question");
  // Smart is recommended off, so its switch starts off on the one "new features" screen.
  await step.locator('[data-feature-intro-row="smart-approvals-2026-11"] [role="switch"]').click();
  await step.getByRole("button", { name: "Save choices", exact: true }).click();
  // The upgrade moves the chats before it changes the default, so once the default is Smart the
  // chat is too; asking the route before that would raise the chat and wait on a card.
  await until("Smart is the default for new chats", async () => {
    const body = await api("/api/settings/ai");
    return (body.data ?? body).providers?.claude?.permission_mode === "acceptEdits";
  });
  const moved = await api(modeRoute(askChat), { method: "POST", body: JSON.stringify({ mode: "acceptEdits" }) });
  assert.equal(moved.data.changed, false, "the Ask chat was already moved to Smart");
  record("the upgrade question moves an Ask chat to Smart and makes Smart the default");

  // 2. The mode picker names Smart.
  await desktop.addInitScript(dismissTour);
  await phone.addInitScript(dismissTour);
  await page.reload();
  const chip = page.locator('[title^="Permission mode"]:visible').first();
  await chip.waitFor({ timeout: 30000 });
  assert.equal(await chip.getAttribute("title"), "Permission mode: Smart");
  await chip.click();
  await page.getByText("Smart", { exact: true }).last().waitFor();
  await page.waitForTimeout(300);
  await shot(page, "desktop-1440-mode-picker");
  await page.keyboard.press("Escape");
  await mobile.reload();
  const mobileChip = mobile.locator('[title^="Permission mode"]:visible').first();
  await mobileChip.waitFor({ timeout: 30000 });
  await mobileChip.tap();
  await mobile.waitForTimeout(400);
  await shot(mobile, "phone-390-mode-picker");
  await mobile.keyboard.press("Escape").catch(() => {});
  record("the mode picker names Smart");

  // 3. Project menu → Permissions: strictness and production words.
  await page.locator('button[title="Switch project"]:visible').first().click();
  await page.getByText(NAME, { exact: true }).last().click({ button: "right" });
  await page.getByRole("menuitem", { name: /Permissions/ }).click();
  const dialog = page.locator("[data-project-chat-mode]");
  await dialog.waitFor({ timeout: 10000 });
  await page.getByRole("radio", { name: /^Bypass permissions/ }).click();
  await page.getByRole("radio", { name: "Strict" }).click();
  await page.getByLabel("Production words").fill("prod, live");
  await page.getByLabel("Production hosts").fill("db.acme.io");
  await page.waitForTimeout(300);
  await shot(page, "desktop-1440-project-permissions");
  await page.getByRole("button", { name: "Save" }).click();
  await until("permissions saved", async () => {
    const s = (await api(`/api/projects/${NAME}/settings`)).data;
    return s?.defaultPermissionMode === "bypassPermissions" && s?.approvalStrictness === "strict" && s?.productionHosts?.[0] === "db.acme.io";
  });
  await mobile.reload();
  await mobile.locator('button[title="Switch project"]:visible').first().tap();
  const row = mobile.locator("div.flex.items-center.gap-3", { hasText: NAME }).first();
  await row.waitFor({ timeout: 10000 });
  await row.dispatchEvent("touchstart");
  await mobile.waitForTimeout(600);
  await mobile.getByText("Permissions…").click();
  const sheet = mobile.locator("[data-project-approval-fields]");
  await sheet.waitFor({ timeout: 10000 });
  await sheet.scrollIntoViewIfNeeded();
  await mobile.waitForTimeout(400);
  await shot(mobile, "phone-390-project-permissions");
  record("Permissions saves strictness and production words and hosts");

  // 4a. Bypass by default: no card at all, as before Smart. The new chat has no mode of its own: the
  // project's Bypass.
  const quietChat = await newChat("Quiet release chat");
  await openChat(quietChat, "Quiet release chat");
  await api("/__cards-test/script", { method: "POST", body: JSON.stringify({ ops: [
    { tool: "Bash", approval: true, input: { command: "npm publish --access public" }, output: "published" },
  ] }) });
  await page.goto(`${web}/project/${NAME}`);
  const composer = page.locator('textarea[aria-label="Message"]:visible').first();
  await composer.waitFor({ timeout: 30000 });
  assert.equal((await api("/api/approval-rules")).data.hardLimitsInBypass, false, "off by default");
  const answersBefore = (await api("/__cards-test/approvals")).answers.length;
  await composer.fill("publish the package");
  await composer.press("Enter");
  await page.getByText(/Turn \d+: done\./).first().waitFor({ timeout: 30000 });
  assert.equal(await page.locator("[data-approval-request]").count(), 0, "no card in Bypass while the switch is off");
  assert.equal((await api("/__cards-test/approvals")).answers.length, answersBefore, "nothing was asked");
  record("in Bypass a release runs with no card while the always-ask switch is off");

  // 4b. Settings → Approvals: the switch, off then on (desktop 1440 and phone 390).
  await page.goto(`${web}/project/${NAME}?openSettings=approvals`);
  const bypassRow = page.locator('[data-testid="hard-limits-in-bypass"]:visible').first();
  await bypassRow.waitFor({ timeout: 30000 });
  await page.waitForTimeout(300);
  await shot(page, "desktop-1440-approvals-bypass-switch-off");
  await bypassRow.getByRole("switch").click();
  await until("switch on", async () => (await api("/api/approval-rules")).data.hardLimitsInBypass === true);
  await bypassRow.getByText(/^On: in Bypass/).waitFor({ timeout: 10000 });
  await page.waitForTimeout(300);
  await shot(page, "desktop-1440-approvals-bypass-switch-on");
  // Close the Settings window (it would otherwise come back over the chat after the next load).
  const titleBar = page.getByLabel("Settings title bar");
  await titleBar.focus();
  await titleBar.press("Escape");
  await bypassRow.waitFor({ state: "detached", timeout: 10000 });
  record("Settings → Approvals turns the always-ask limits on for Bypass");

  // 4c. With the switch on, a release in Bypass asks, with the "Always asks" banner.
  const releaseChat = await newChat("Release chat");
  await openChat(releaseChat, "Release chat");
  await api("/__cards-test/script", { method: "POST", body: JSON.stringify({ ops: [
    { tool: "Bash", approval: true, input: { command: "npm publish --access public" }, output: "published" },
  ] }) });
  await page.goto(`${web}/project/${NAME}`);
  await composer.waitFor({ timeout: 30000 });
  await composer.fill("publish the package");
  await composer.press("Enter");
  const banner = page.locator("[data-hard-limits]");
  await banner.waitFor({ timeout: 30000 });
  assert.match(await banner.innerText(), /Always asks: Production/);
  await page.waitForTimeout(300);
  await shot(page, "desktop-1440-bypass-hard-limit-card");
  // The phone keeps tabs of its own: open the release chat from its chat list.
  await mobile.goto(`${web}/project/${NAME}`);
  await mobile.getByText("Release chat", { exact: true }).locator("visible=true").first().click({ timeout: 30000 });
  await mobile.locator("[data-hard-limits]").waitFor({ timeout: 30000 });
  await mobile.locator("[data-hard-limits]").scrollIntoViewIfNeeded();
  await mobile.waitForTimeout(300);
  await shot(mobile, "phone-390-bypass-hard-limit-card");
  await page.locator("[data-approval-request]").getByRole("button", { name: "Deny" }).click();
  await until("release denied", async () => (await api("/__cards-test/approvals")).answers.some((a) => !a.approved));
  record("with the switch on, a release in Bypass asks, with the Always asks banner");

  // The switch on a phone: Settings opens as a tab of its own there.
  await mobile.goto(`${web}/project/${NAME}?openSettings=approvals`);
  const mobileRow = mobile.locator('[data-testid="hard-limits-in-bypass"]:visible').first();
  await mobileRow.waitFor({ timeout: 30000 });
  await mobileRow.scrollIntoViewIfNeeded();
  await mobileRow.getByText(/^On: in Bypass/).waitFor({ timeout: 10000 });
  await mobile.waitForTimeout(300);
  await shot(mobile, "phone-390-approvals-bypass-switch-on");
  record("the phone shows the switch in Settings → Approvals");

  // 5. Smart: the judge allows a lint run; the card is marked AI-approved.
  const lintChat = await newChat("Lint chat");
  await api(modeRoute(lintChat), { method: "POST", body: JSON.stringify({ mode: "acceptEdits" }) });
  await openChat(lintChat, "Lint chat");
  await api("/__cards-test/script", { method: "POST", body: JSON.stringify({ ops: [
    { tool: "Bash", approval: true, input: { command: "make lint" }, output: "lint: 0 problems" },
  ] }) });
  await page.goto(`${web}/project/${NAME}`);
  await composer.waitFor({ timeout: 30000 });
  await composer.fill("lint the project");
  await composer.press("Enter");
  const mark = page.locator("[data-ai-approved]").first();
  await mark.waitFor({ timeout: 30000 });
  assert.equal(await page.locator("[data-approval-request]").count(), 0, "no card for what the judge allowed");
  await page.getByText(/Turn \d+: done\./).first().waitFor({ timeout: 30000 });
  // After a reload the chat is rebuilt from history, which knows nothing of approvals: the mark and
  // its reason come back from the session trace, through the greeting.
  await page.reload();
  const kept = page.locator("[data-ai-approved]").first();
  await kept.waitFor({ timeout: 30000 });
  await kept.getByRole("button", { name: /AI-approved/ }).click();
  await page.getByText("routine work").first().waitFor();
  await kept.scrollIntoViewIfNeeded();
  await page.waitForTimeout(300);
  await shot(page, "desktop-1440-ai-approved-mark-after-reload");
  // Another device that never saw the turn: a phone that first opens PPM now, on the lint chat.
  await openChat(lintChat, "Lint chat");
  const laterPhone = await browser.newContext({ viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true, deviceScaleFactor: 2, serviceWorkers: "block" });
  await laterPhone.addInitScript(dismissTour);
  const later = await laterPhone.newPage();
  await later.goto(`${web}/project/${NAME}`);
  const mobile2 = later;
  const mobileMark = mobile2.locator("[data-ai-approved]").first();
  await mobileMark.waitFor({ timeout: 30000 });
  await mobileMark.getByRole("button", { name: /AI-approved/ }).tap();
  await mobileMark.scrollIntoViewIfNeeded();
  await mobile2.waitForTimeout(300);
  await mobile2.getByText("routine work").first().waitFor();
  await shot(mobile2, "phone-390-ai-approved-mark-after-reload");
  const overflow = await mobile2.evaluate(() => [...document.querySelectorAll("[data-tool-ref], [data-ai-approved], [data-approval-request]")]
    .filter((el) => el.getBoundingClientRect().right > window.innerWidth + 1).length);
  assert.equal(overflow, 0, "nothing overflows a 390px screen");
  record("in Smart the judge's allow runs the call, and its AI-approved mark survives a reload and shows on another device");

  assert.deepEqual(pageErrors, [], `page errors: ${pageErrors.join("\n")}`);
  await writeFile(join(artifacts, "results.json"), JSON.stringify(results, null, 2));
  console.log(`DONE: ${results.length} checks passed; screenshots in ${artifacts}`);
} catch (e) {
  await writeFile(join(artifacts, "server.log"), serverLog).catch(() => {});
  // What every open page showed when the run failed.
  for (const [i, context] of (browser?.contexts() ?? []).entries()) {
    for (const [j, open] of context.pages().entries()) await open.screenshot({ path: join(artifacts, `failure-${i}-${j}.png`) }).catch(() => {});
  }
  console.error(e);
  process.exitCode = 1;
} finally {
  await browser?.close().catch(() => {});
  backend.kill("SIGKILL");
}
