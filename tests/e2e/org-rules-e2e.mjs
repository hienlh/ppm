// The Rules screen of the agent org chart, in a real browser against a real PPM server on an
// isolated install (tests/e2e/fixtures/org-rules-server.ts: org chart on, one project with a manager,
// a department, one agent, two chats the agent started, rules in every layer, one line an AI added
// and one change an AI held). Run at 1440x900 (a floating window, layer rail beside the page) and
// at 390x844 (a tab, filter chips, bottom sheets with the buttons in the thumb zone).
//
// What each size checks: the screen reads the same layers in the same order as the server's merge,
// numbers lines across layers, badges the line an AI added, decides the held change (Approve on the
// desktop, Keep rules on the phone) and the database follows, saves an edit that applies at once and
// reaches the old manager columns too, shows History, and draws its buttons at the standard heights
// (28/26px chips, no sideways scroll). Screenshots go to PPM_ORG_RULES_ARTIFACTS.
//
// The page reaches the screen the way the org chart's button will: `openOrgRules({ sessionId })`.
// Needs Bun, Node, Playwright (PPM_PLAYWRIGHT_MODULE / _EXECUTABLE / _CHANNEL pick it) and a free
// port pair; it starts one API server and one Vite dev server and stops both. Heavy: see CLAUDE.md
// on running browsers.
//
//   PPM_ORG_RULES_ARTIFACTS=<dir> node tests/e2e/org-rules-e2e.mjs
import assert from "node:assert/strict";
import { mkdir, writeFile } from "node:fs/promises";
import { join, resolve } from "node:path";
import { createHtmlPreviewHarness } from "./fixtures/html-preview-harness.mjs";

const shots = resolve(process.env.PPM_ORG_RULES_ARTIFACTS || "plans/visuals");
await mkdir(shots, { recursive: true });
const harness = await createHtmlPreviewHarness({ serverScript: "tests/e2e/fixtures/org-rules-server.ts" });
const results = [];
const diagnostics = [];
const pids = harness.pids();
console.log(`started: api pid ${pids.api}, vite pid ${pids.web}`);

const get = async (base, path) => (await fetch(`${base}${path}`, { headers: { Connection: "close" } })).json();
const state = () => get(harness.api, "/__org-rules-test/state");
const merged = async (session) => (await get(harness.api, `/api/org/rules/merged?session=${encodeURIComponent(session)}`)).data.view;

async function check(name, fn) {
  try {
    await fn();
    results.push({ name, passed: true });
    console.log(`PASS ${name}`);
  } catch (error) {
    results.push({ name, passed: false, error: String(error?.stack ?? error) });
    console.log(`FAIL ${name}\n${error?.stack ?? error}`);
    process.exitCode = 1;
  }
}

async function openPage(size, ids) {
  const phone = size.width < 768;
  const context = await harness.browser.newContext({ viewport: size, isMobile: phone, hasTouch: phone, deviceScaleFactor: phone ? 2 : 1 });
  await context.addInitScript(({ api }) => {
    if (window.top !== window) return;
    localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ state: { status: "dismissed" }, version: 1 }));
    const NativeSocket = window.WebSocket;
    window.WebSocket = class extends NativeSocket {
      constructor(input, protocols) {
        const url = new URL(String(input), location.href);
        if (url.hostname === "127.0.0.1" && url.port === "8081") url.port = new URL(api).port;
        super(url.href, protocols);
      }
    };
  }, { api: harness.api });
  const page = await context.newPage();
  page.on("console", (m) => { if (m.type() === "error") diagnostics.push(`[${size.width}] ${m.text()}`); });
  page.on("pageerror", (e) => diagnostics.push(`[${size.width}] pageerror ${e.message}`));
  await page.goto(harness.web);
  await page.waitForFunction(async () => !!(await import("/stores/panel-store.ts")).usePanelStore, null, { timeout: 60000 });
  await page.evaluate(async (project) => {
    const projects = (await import("/stores/project-store.ts")).useProjectStore.getState();
    await projects.fetchProjects();
    const found = (await import("/stores/project-store.ts")).useProjectStore.getState().projects.find((p) => p.name === project);
    projects.setActiveProject(found);
    (await import("/stores/tab-store.ts")).useTabStore.getState().switchProject(found.name);
  }, ids.project);
  return page;
}

const openRules = (page, input) => page.evaluate(async (i) => (await import("/components/org-rules/open-org-rules.ts")).openOrgRules(i), input);
const screen = (page) => page.locator("[data-testid=org-rules]");
const heightOf = async (locator) => Math.round((await locator.boundingBox()).height);
const lineNumbers = (page) => page.locator("[data-testid=org-rules-line] > span:nth-child(2)").allTextContents();

/** The layers and lines the server's merge says, for the chat the screen was opened on. */
async function expectedFor(session) {
  const view = await merged(session);
  return { kinds: view.layers.map((l) => l.scope.kind), lines: view.lines, text: view.text, added: view.layers.reduce((n, l) => n + l.added.length, 0) };
}

async function common(page, ids, label) {
  const expected = await expectedFor(ids.agent);
  await check(`${label}: the screen lists the layers in the server's merge order and says how many lines the chat reads`, async () => {
    await screen(page).waitFor({ timeout: 30000 });
    await page.locator("[data-testid=org-rules-section]").first().waitFor({ timeout: 15000 });
    assert.deepEqual(await page.locator("[data-testid=org-rules-section]").evaluateAll((els) => els.map((e) => e.getAttribute("data-layer"))), expected.kinds);
    assert.equal(await page.locator("[data-testid=org-rules-title]").textContent(), "Rules for QL Review PR");
    assert.match(await page.locator("[data-testid=org-rules-summary]").textContent(), new RegExp(`^${expected.lines} lines`));
    const numbers = await lineNumbers(page);
    assert.deepEqual(numbers, Array.from({ length: expected.lines }, (_, i) => String(i + 1)));
  });
  await check(`${label}: exactly the line an AI added carries the badge`, async () => {
    const added = page.locator("[data-testid=org-rules-line][data-added]");
    assert.equal(expected.added, 1);
    assert.equal(await added.count(), expected.added);
    assert.match(await added.textContent(), /Never deploy on Fridays\./);
    assert.match(await added.textContent(), /AI added · not approved/);
  });
  await check(`${label}: no sideways scroll and the page is inside the viewport`, async () => {
    const overflow = await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth);
    assert.ok(overflow <= 0, `page overflows by ${overflow}px`);
    const box = await screen(page).boundingBox();
    assert.ok(box.x >= -1 && box.x + box.width <= page.viewportSize().width + 1, `screen sits at ${JSON.stringify(box)}`);
  });
  return expected;
}

try {
  const ids = (await get(harness.api, "/__org-rules-test/ids"));

  // ---------------------------------------------------------------- desktop 1440x900
  const desk = await openPage({ width: 1440, height: 900 }, ids);
  await openRules(desk, { sessionId: ids.agent });
  const expectedDesk = await common(desk, ids, "desktop");
  await check("desktop: it opens in a floating window with the layer rail beside the page", async () => {
    const box = await screen(desk).boundingBox();
    assert.ok(box.width >= 700 && box.width < 1440, `window content is ${box.width}px wide`);
    assert.equal(await desk.locator("[data-testid=org-rules-rail]").isVisible(), true);
    assert.equal(await desk.locator("[data-testid=org-rules-layer-card]").count(), expectedDesk.kinds.length);
    assert.equal(await desk.locator("[data-testid=org-rules-held]").count(), 1);
  });
  await check("desktop: buttons take the standard height: 28px chips, no 44px minimum", async () => {
    assert.equal(await heightOf(desk.locator("[data-testid=org-rules-approve]")), 28);
    assert.equal(await heightOf(desk.locator("[data-testid=org-rules-keep]")), 28);
    assert.equal(await heightOf(desk.locator("[data-testid=org-rules-copy]")), 28);
    assert.equal(await heightOf(desk.locator("[data-testid=org-rules-page-merged]")), 28);
    assert.equal(await heightOf(desk.locator("[data-testid=org-rules-page-history]")), 28);
    assert.equal(await heightOf(desk.locator("[data-testid=org-rules-section] header button").first()), 28);
  });
  await desk.screenshot({ path: join(shots, "org-rules-desktop-1440-merged.png") });

  await check("desktop: Approve puts the held text in force in that layer, the card goes, and history says the user approved it", async () => {
    const before = await state();
    const row = before.rules.find((r) => r.kind === "reports");
    assert.ok(row.pendingHash && row.proposed);
    await desk.locator("[data-testid=org-rules-approve]").click();
    await desk.locator("[data-testid=org-rules-held]").waitFor({ state: "detached", timeout: 15000 });
    const after = (await state()).rules.find((r) => r.kind === "reports");
    assert.equal(after.approved, row.proposed);
    assert.equal(after.proposed, null);
    assert.ok(!(await desk.locator("[data-testid=org-rules-section][data-layer=reports]").textContent()).includes("outside the team"));
    assert.ok((await state()).history.some((h) => h.kind === "reports" && h.change === "approved" && h.actor === "user"));
  });

  await check("desktop: editing the project layer saves at once and reaches both the org layer and the old manager columns", async () => {
    const beforeEdit = await expectedFor(ids.agent);
    await desk.locator("[data-testid=org-rules-section][data-layer=project] header button").click();
    const area = desk.locator("[data-testid=org-rules-textarea]");
    await area.waitFor({ timeout: 15000 });
    // The rules in force whole, with the line an AI added in place.
    assert.match(await area.inputValue(), /Never deploy on Fridays\./);
    await desk.screenshot({ path: join(shots, "org-rules-desktop-1440-editor.png") });
    await area.fill(`${await area.inputValue()}\n- Ask before touching the release workflow.`);
    assert.match(await desk.locator("[data-testid=org-rules-diff]").textContent(), /\+ - Ask before touching the release workflow\./);
    await desk.locator("[data-testid=org-rules-save]").click();
    await desk.locator("[data-testid=org-rules-editor]").waitFor({ state: "detached", timeout: 15000 });
    const s = await state();
    const project = s.rules.find((r) => r.kind === "project");
    assert.match(project.approved, /Ask before touching the release workflow\./);
    assert.match(project.approved, /Never deploy on Fridays\./, "saving approves the line the AI added");
    assert.equal(s.managerColumns.approved, project.approved, "the old manager columns follow in the same step");
    assert.equal(s.managerColumns.accepted, project.accepted);
    const fresh = await expectedFor(ids.agent);
    assert.equal(fresh.lines, beforeEdit.lines + 1);
    assert.match(await desk.locator("[data-testid=org-rules-summary]").textContent(), new RegExp(`^${fresh.lines} lines`));
    assert.equal(await desk.locator("[data-testid=org-rules-line][data-added]").count(), 0, "the AI-added badge is gone once it is approved");
  });

  await check("desktop: a layer over its limit cannot be saved, and the reason is shown", async () => {
    await desk.locator("[data-testid=org-rules-section][data-layer=self] header button").click();
    const area = desk.locator("[data-testid=org-rules-textarea]");
    await area.waitFor({ timeout: 15000 });
    await area.fill("- a rule line\n".repeat(400));
    assert.match(await desk.locator("[data-testid=org-rules-size]").textContent(), /too long/);
    assert.equal(await desk.locator("[data-testid=org-rules-save]").isDisabled(), true);
    await desk.getByRole("button", { name: "Cancel" }).click();
  });

  await check("desktop: History lists each layer's changes with who made them", async () => {
    await desk.locator("[data-testid=org-rules-page-history]").click();
    await desk.locator("[data-testid=org-rules-history] li").first().waitFor({ timeout: 15000 });
    const first = await desk.locator("[data-testid=org-rules-history] li").first().textContent();
    assert.match(first, /Edited by you/);
    await desk.screenshot({ path: join(shots, "org-rules-desktop-1440-history.png") });
  });
  await desk.context().close();

  // ---------------------------------------------------------------- phone 390x844
  // The desktop run decided the held change and approved the AI's line: the install starts over.
  assert.ok((await (await fetch(`${harness.api}/__org-rules-test/reset`, { method: "POST", headers: { Connection: "close" } })).json()).ok);
  const phone = await openPage({ width: 390, height: 844 }, ids);
  await openRules(phone, { sessionId: ids.agent });
  await common(phone, ids, "phone");
  await check("phone: the rail is replaced by filter chips, the held strip is not a card", async () => {
    assert.equal(await phone.locator("[data-testid=org-rules-rail]").isVisible(), false);
    assert.equal(await phone.locator("[data-testid=org-rules-chips]").isVisible(), true);
    assert.equal(await phone.locator("[data-testid=org-rules-held]").count(), 0);
  });
  await phone.screenshot({ path: join(shots, "org-rules-phone-390-merged.png") });
  await check("phone: a chip filters the page to one layer", async () => {
    await phone.locator("[data-testid=org-rules-chips] button", { hasText: "Global" }).click();
    assert.deepEqual(await phone.locator("[data-testid=org-rules-section]").evaluateAll((els) => els.map((e) => e.getAttribute("data-layer"))), ["global"]);
    await phone.locator("[data-testid=org-rules-chips] button", { hasText: "All" }).click();
  });
  await check("phone: the held change opens in a sheet, its buttons sit in the bottom third, and Keep rules leaves the rules as they were", async () => {
    const before = (await state()).rules.find((r) => r.kind === "reports");
    assert.ok(before.pendingHash);
    await phone.locator("[data-testid=org-rules-held-strip]").click();
    const sheet = phone.locator("[data-testid=org-rules-held-sheet]");
    await sheet.waitFor({ timeout: 15000 });
    const keep = await phone.locator("[data-testid=org-rules-keep]").boundingBox();
    assert.ok(keep.y > 844 * (2 / 3), `Keep rules is at y=${keep.y}`);
    assert.equal(Math.round(keep.height), 26);
    assert.match(await sheet.textContent(), /outside the team/);
    await phone.screenshot({ path: join(shots, "org-rules-phone-390-held-change.png") });
    await phone.locator("[data-testid=org-rules-keep]").click();
    await sheet.waitFor({ state: "detached", timeout: 15000 });
    const after = (await state()).rules.find((r) => r.kind === "reports");
    assert.equal(after.pendingHash, null);
    assert.equal(after.approved, before.approved);
    assert.ok((await state()).history.some((h) => h.kind === "reports" && h.change === "declined" && h.actor === "user"));
  });
  await check("phone: buttons are 26px tall and the edit sheet's Save sits in the bottom third", async () => {
    assert.equal(await heightOf(phone.locator("[data-testid=org-rules-copy]")), 26);
    assert.equal(await heightOf(phone.locator("[data-testid=org-rules-page-merged]")), 26);
    await phone.locator("[data-testid=org-rules-section][data-layer=self] header button").click();
    await phone.locator("[data-testid=org-rules-edit-sheet] [data-testid=org-rules-textarea]").waitFor({ timeout: 15000 });
    const save = await phone.locator("[data-testid=org-rules-save]").boundingBox();
    assert.ok(save.y > 844 * (2 / 3), `Save is at y=${save.y}`);
    assert.equal(Math.round(save.height), 26);
    await phone.screenshot({ path: join(shots, "org-rules-phone-390-editor.png") });
    const area = phone.locator("[data-testid=org-rules-textarea]");
    await area.fill(`${await area.inputValue()}\n- Mention the PR number in every summary.`);
    await phone.locator("[data-testid=org-rules-save]").click();
    await phone.locator("[data-testid=org-rules-edit-sheet] [data-testid=org-rules-textarea]").waitFor({ state: "detached", timeout: 15000 });
    const self = (await state()).rules.find((r) => r.kind === "self");
    assert.match(self.approved, /Mention the PR number in every summary\./);
  });
  await phone.context().close();
} catch (error) {
  results.push({ name: "setup", passed: false, error: String(error?.stack ?? error) });
  console.log(`FAIL ${error?.stack ?? error}`);
  process.exitCode = 1;
} finally {
  await writeFile(join(shots, "org-rules-e2e-results.json"), JSON.stringify({ results, diagnostics }, null, 2));
  const failed = results.filter((r) => !r.passed);
  console.log(`${results.length - failed.length} passed, ${failed.length} failed; console errors seen: ${diagnostics.length}`);
  for (const line of diagnostics.slice(0, 10)) console.log(`  console: ${line}`);
  await harness.browser.close();
  await harness.cleanup();
}
