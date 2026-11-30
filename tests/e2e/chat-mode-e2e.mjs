// Chat permission modes, end to end, on the production Vite bundle against the disposable fixture
// of PPM's tool cards (tests/e2e/fixtures/ppm-tool-cards-server.ts: a scripted provider whose
// `real` calls go through PPM's own endpoints with the token the turn was handed).
//
// 1. `POST …/permission-mode` (what `ppm chat mode` calls) lowers a chat at once, with no card.
// 2. Project menu → New chat mode sets the project's mode for new chats; `/chat/prepare` sends it.
// 3. The manager chat calls `session_set_mode` to move a chat to Bypass: the card waits in the
//    manager chat until the user allows it, which allows Bypass for the project; a second chat then
//    moves to Bypass with no card, and the first is lowered again, with no card.
// 4. The same dialog on a 390px phone, from the project sheet's long-press menu: it shows the
//    project's Bypass approval, and Revoke takes it back.
//
//   PPM_PLAYWRIGHT_MODULE=/path/to/playwright-core/index.mjs node tests/e2e/chat-mode-e2e.mjs
//
// PPM_CHAT_MODE_WEB_DIR=<dir> serves that build; PPM_CHAT_MODE_ARTIFACTS=<dir> keeps the screenshots.
import { spawn } from "node:child_process";
import { mkdtemp, mkdir, writeFile } from "node:fs/promises";
import { tmpdir, homedir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { createServer } from "node:net";
import assert from "node:assert/strict";

const sandbox = await mkdtemp(join(tmpdir(), "ppm-chat-mode-e2e-"));
const artifacts = process.env.PPM_CHAT_MODE_ARTIFACTS ? resolve(process.env.PPM_CHAT_MODE_ARTIFACTS) : join(sandbox, "artifacts");
const ppm = join(sandbox, "ppm"), home = join(sandbox, "home"), project = join(sandbox, "demo");
await Promise.all([artifacts, ppm, home, project].map((p) => mkdir(p, { recursive: true })));

async function command(cmd, args, opts = {}) {
  const child = spawn(cmd, args, { cwd: process.cwd(), stdio: ["ignore", "pipe", "pipe"], ...opts });
  let log = ""; child.stdout.on("data", (s) => log += s); child.stderr.on("data", (s) => log += s);
  const code = await new Promise((done, reject) => { child.on("exit", done); child.on("error", reject); });
  if (code) throw new Error(`${cmd} ${args.join(" ")} exited ${code}: ${log}`);
  return log;
}

let webDir = process.env.PPM_CHAT_MODE_WEB_DIR;
if (!webDir) {
  webDir = join(sandbox, "web");
  await writeFile(join(artifacts, "build.log"), await command("bun", ["node_modules/vite/bin/vite.js", "build", "--outDir", webDir]));
}

const listener = createServer(); await new Promise((r) => listener.listen(0, "127.0.0.1", r));
const port = listener.address().port; await new Promise((r) => listener.close(r));
const web = `http://127.0.0.1:${port}`;
const env = {
  ...process.env, PPM_HOME: ppm, HOME: home, USERPROFILE: home, PPM_HTML_TEST_REAL_HOME: homedir(),
  PPM_HTML_TEST_PORT: String(port), PPM_TOOL_CARDS_WEB_DIR: webDir,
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
const onboarding = () => {
  if (window.top !== window) return;
  localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", familiarity: null, goal: null, currentStep: null, completed: [], skipped: [], projectName: null, sessionId: null }));
};
let browser;

try {
  await until("fixture healthy", async () => (await fetch(`${web}/api/health`)).ok, 60000);
  await command("git", ["init", "-q", project]);
  await api("/api/projects", { method: "POST", body: JSON.stringify({ name: NAME, path: project }) });
  const worker = (await api(`/api/project/${NAME}/chat/sessions`, { method: "POST", body: JSON.stringify({ providerId: "claude", title: "Fix the build" }) })).data.id;
  const docs = (await api(`/api/project/${NAME}/chat/sessions`, { method: "POST", body: JSON.stringify({ providerId: "claude", title: "Write the docs" }) })).data.id;
  const manager = (await api(`/api/project/${NAME}/chat/sessions`, { method: "POST", body: JSON.stringify({ providerId: "claude", title: "QL demo" }) })).data.id;
  const assigned = await fetch(`${web}/api/assistant/managers/${NAME}`, { method: "PUT", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ sessionId: manager }) });
  assert.ok(assigned.ok, `set as manager chat: ${assigned.status} ${await assigned.text()}`);
  const chatTab = { id: `chat-${manager}`, type: "chat", title: "QL demo", projectId: NAME, closable: true, metadata: { projectName: NAME, sessionId: manager, providerId: "claude" } };
  await api(`/api/project/${NAME}/workspace`, { method: "PUT", body: JSON.stringify({ layout: { panels: { main: { id: "main", tabs: [chatTab], activeTabId: chatTab.id, tabHistory: [chatTab.id] } }, grid: [["main"]], focusedPanelId: "main" } }) });

  // 1. What `ppm chat mode` calls: a lower mode at once, with no card; the same mode again changes nothing.
  const modeRoute = `/api/project/${NAME}/chat/sessions/${worker}/permission-mode`;
  const lowered = (await api(modeRoute, { method: "POST", body: JSON.stringify({ mode: "plan" }) })).data;
  assert.equal(lowered.changed, true, JSON.stringify(lowered));
  assert.equal(lowered.raised, false);
  assert.equal(lowered.from, "bypassPermissions");
  assert.equal(lowered.to, "plan");
  assert.equal((await api(modeRoute, { method: "POST", body: JSON.stringify({ mode: "plan" }) })).data.changed, false);
  const badMode = await fetch(web + modeRoute, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ mode: "root" }) });
  assert.equal(badMode.status, 400);
  record("the command's route lowers a chat at once and refuses a mode that is not one");

  const modulePath = process.env.PPM_PLAYWRIGHT_MODULE;
  const pw = modulePath ? await import(pathToFileURL(modulePath).href) : await import("playwright");
  browser = await pw.chromium.launch({ headless: true, executablePath: process.env.PPM_PLAYWRIGHT_EXECUTABLE || undefined });

  // 2. Project menu → New chat mode, on a desktop.
  const desktop = await browser.newContext({ viewport: { width: 1440, height: 900 }, serviceWorkers: "block" });
  await desktop.addInitScript(onboarding);
  const page = await desktop.newPage();
  const pageErrors = []; page.on("pageerror", (e) => pageErrors.push(String(e)));
  await page.goto(`${web}/project/${NAME}`);
  const composer = page.locator('textarea[aria-label="Message"]:visible').first();
  await composer.waitFor({ timeout: 30000 });
  await page.locator('button[title="Switch project"]:visible').first().click();
  await page.locator(`text=${project.replace(/\\/g, "\\\\")}`).first().waitFor({ timeout: 10000 }).catch(() => {});
  await page.getByText(NAME, { exact: true }).last().click({ button: "right" });
  await page.getByRole("menuitem", { name: /Permissions/ }).click();
  const dialog = page.locator("[data-project-chat-mode]");
  await dialog.waitFor({ timeout: 10000 });
  // Bypass first, to show its warning; then the mode this project keeps.
  await dialog.getByRole("radio", { name: /^Bypass permissions/ }).click();
  await page.waitForTimeout(300);
  await shot(page, "desktop-1440-project-chat-mode");
  await dialog.getByRole("radio", { name: /^Smart/ }).click();
  await page.getByRole("button", { name: "Save" }).click();
  await until("project default saved", async () => (await api(`/api/projects/${NAME}/settings`)).data?.defaultPermissionMode === "acceptEdits");
  const prepared = (await api(`/api/project/${NAME}/chat/prepare`, { method: "POST", body: JSON.stringify({ skipPick: true }) })).data;
  assert.equal(prepared.settings.project_permission_mode, "acceptEdits", JSON.stringify(prepared.settings));
  const badDefault = await fetch(`${web}/api/projects/${NAME}/settings`, { method: "PATCH", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ defaultPermissionMode: "root" }) });
  assert.equal(badDefault.status, 400);
  const forgedApproval = await fetch(`${web}/api/projects/${NAME}/settings`, { method: "PATCH", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ bypassApproval: { at: new Date().toISOString() } }) });
  assert.equal(forgedApproval.status, 400, "the settings route cannot grant Bypass");
  record("the project menu sets the mode new chats start in, and /chat/prepare sends it");

  // 3. The manager gives the chat more rights (a card), then takes some back (no card).
  await api("/__cards-test/script", { method: "POST", body: JSON.stringify({ ops: [
    { tool: "mcp__ppm-sessions__session_set_mode", real: true,
      input: { session_id: worker, mode: "bypassPermissions", reason: "It has to run the release script, which asks for every command." } },
    { tool: "mcp__ppm-sessions__session_set_mode", real: true, input: { session_id: docs, mode: "bypassPermissions" } },
    { tool: "mcp__ppm-sessions__session_set_mode", real: true, input: { session_id: worker, mode: "acceptEdits" } },
  ] }) });
  // The project switcher's flyout stays open behind the dialog; start from a clean page.
  await page.reload();
  await composer.waitFor({ timeout: 30000 });
  await composer.fill("let the build chat run the release");
  await composer.press("Enter");
  const card = page.locator('[data-collab-approval="mode"]');
  await card.waitFor({ timeout: 30000 });
  assert.match(await card.innerText(), /more rights/);
  assert.match(await card.innerText(), /Plan mode → Bypass permissions/);
  await page.waitForTimeout(300);
  await shot(page, "desktop-1440-approval-card");

  const phone = await browser.newContext({ viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true, deviceScaleFactor: 2, serviceWorkers: "block" });
  await phone.addInitScript(onboarding);
  const mobile = await phone.newPage();
  await mobile.goto(`${web}/project/${NAME}`);
  const mobileCard = mobile.locator('[data-collab-approval="mode"]');
  await mobileCard.waitFor({ timeout: 30000 });
  await mobileCard.scrollIntoViewIfNeeded();
  await mobile.waitForTimeout(300);
  await shot(mobile, "phone-390-approval-card");
  record("giving a chat more rights waits on a card in the manager chat");

  await card.getByRole("button", { name: "Allow once" }).click();
  await page.locator("text=Turn 1:").first().waitFor({ state: "attached", timeout: 20000 });
  const toolCards = page.locator('[data-ppm-tool-card="mcp__ppm-sessions__session_set_mode"]');
  await until("every mode card answered", async () => (await toolCards.count()) === 3 && /you allowed it/.test(await toolCards.first().innerText()));
  const text = async (i) => (await toolCards.nth(i).innerText()).replace(/\s+/g, " ");
  assert.match(await text(0), /Changed chat mode.*Fix the build.*Plan → Bypass.*you allowed it/);
  assert.match(await text(1), /Changed chat mode.*Write the docs.*Smart → Bypass.*Bypass allowed for this project/);
  assert.match(await text(2), /Changed chat mode.*Fix the build.*Bypass → Smart/);
  assert.equal(await page.locator('[data-collab-approval="mode"]').count(), 0, "only the first Bypass asked");
  const real = (await api("/__cards-test/real")).answers;
  await writeFile(join(artifacts, "real-answers.json"), JSON.stringify(real, null, 2));
  assert.equal(real.length, 3);
  assert.ok((await api(`/api/projects/${NAME}/settings`)).data?.bypassApproval?.at, "the allowed card records Bypass for the project");
  assert.ok(real.every((a) => !a.isError), JSON.stringify(real));
  assert.equal((await api(modeRoute, { method: "POST", body: JSON.stringify({ mode: "acceptEdits" }) })).data.changed, false, "the chat now runs in acceptEdits");
  await toolCards.first().scrollIntoViewIfNeeded();
  await page.waitForTimeout(300);
  await shot(page, "desktop-1440-tool-cards");
  await mobile.locator('[data-ppm-tool-card="mcp__ppm-sessions__session_set_mode"]').first().scrollIntoViewIfNeeded();
  await mobile.waitForTimeout(300);
  await shot(mobile, "phone-390-tool-cards");
  const overflow = await mobile.evaluate(() => [...document.querySelectorAll("[data-tool-ref], [data-collab-approval]")]
    .filter((el) => el.getBoundingClientRect().right > window.innerWidth + 1).length);
  assert.equal(overflow, 0, "no card overflows a 390px screen");
  record("Bypass asks once per project; lowering needs no card; every call reads as one line");

  // 4. The same dialog on a phone: the project sheet's long press.
  await mobile.locator('button[title="Switch project"]:visible').first().tap();
  const row = mobile.locator("div.flex.items-center.gap-3", { hasText: NAME }).first();
  await row.waitFor({ timeout: 10000 });
  await row.dispatchEvent("touchstart");
  await mobile.waitForTimeout(600);
  await mobile.getByText("Permissions…").click();
  const sheet = mobile.locator("[data-project-chat-mode]");
  await sheet.waitFor({ timeout: 10000 });
  // The sheet loads the project's settings after it opens.
  await until("the saved mode is ticked", async () => (await sheet.getByRole("radio", { name: /^Smart/ }).getAttribute("aria-checked")) === "true");
  const approval = mobile.locator("[data-project-bypass-approval]");
  await approval.waitFor({ timeout: 10000 });
  await approval.scrollIntoViewIfNeeded();
  await mobile.waitForTimeout(400);
  await shot(mobile, "phone-390-project-chat-mode");
  await approval.getByRole("button", { name: "Revoke" }).click();
  await until("Bypass revoked", async () => !(await api(`/api/projects/${NAME}/settings`)).data?.bypassApproval);
  record("the phone opens the same dialog from the project sheet, shows the project's Bypass approval and revokes it");

  assert.deepEqual(pageErrors, [], `page errors: ${pageErrors.join("\n")}`);
  await writeFile(join(artifacts, "results.json"), JSON.stringify(results, null, 2));
  console.log(`DONE: ${results.length} checks passed; screenshots in ${artifacts}`);
} catch (e) {
  // What every open page showed when the run failed.
  for (const [i, context] of (browser?.contexts() ?? []).entries()) {
    for (const [j, open] of context.pages().entries()) await open.screenshot({ path: join(artifacts, `failure-${i}-${j}.png`) }).catch(() => {});
  }
  await writeFile(join(artifacts, "server.log"), serverLog).catch(() => {});
  console.error(e);
  process.exitCode = 1;
} finally {
  await browser?.close().catch(() => {});
  backend.kill("SIGKILL");
}
