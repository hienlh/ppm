// The agent org chart, end to end, on the production Vite bundle against a disposable server
// (tests/e2e/fixtures/org-chart-server.ts) seeded with a demo team: project alpha with a manager
// chat, two departments, three agents, the chats they started and one working task; project beta
// with one agent. Desktop (1440x900): the rail button, the tree with its department zones (one
// Review zone when the junior reports to the Review lead) and its chats folded into one pill per
// node until tapped, zoom and fit, the detail panel, Add agent (new chat with a first message) and Add
// subordinate, departments, change superior / department / profile, archive and restore, remove
// role, Turn into agent from a chat node, drag to re-parent (valid, invalid), and the manager chat's
// menu giving the manager a title and an icon. Phone (390x844): the drawer tile, one level at a
// time with the chats folded, the floating Add agent button, the details sheet and Add agent as a
// sheet, the manager's Turn into agent from a long press, no sideways scroll, and every text button
// 28px (26px on a phone) and every icon button 24px (22px).
//
// Run it (Chromium through the system Chrome channel; run with node, never bun):
//
//   PPM_PLAYWRIGHT_MODULE=<playwright>/package/index.mjs PPM_PLAYWRIGHT_CHANNEL=chrome \
//   PPM_ORG_WEB_DIR=<scratch web build> PPM_ORG_ARTIFACTS=<screenshot dir> node tests/e2e/org-chart-e2e.mjs
//
// PPM_ORG_WEB_DIR keeps the bundle (built on the first run); PPM_ORG_ARTIFACTS keeps screenshots and
// the server log; PPM_ORG_ANSWERS (default <artifacts>/answers) keeps the shots of the answered
// questions (folded chats, floating Add agent, the manager's menu). The server runs on a free port with a scratch PPM_HOME; it never touches ~/.ppm.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { existsSync } from "node:fs";
import { mkdtemp, mkdir, writeFile } from "node:fs/promises";
import { createServer } from "node:net";
import { homedir, tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

const sandbox = await mkdtemp(join(tmpdir(), "ppm-org-e2e-"));
const artifacts = process.env.PPM_ORG_ARTIFACTS ? resolve(process.env.PPM_ORG_ARTIFACTS) : join(sandbox, "artifacts");
const ppm = join(sandbox, "ppm"), home = join(sandbox, "home"), projects = join(sandbox, "projects");
const answers = process.env.PPM_ORG_ANSWERS ? resolve(process.env.PPM_ORG_ANSWERS) : join(artifacts, "answers");
await Promise.all([artifacts, answers, ppm, home, projects].map((p) => mkdir(p, { recursive: true })));

async function command(cmd, args) {
  const child = spawn(cmd, args, { cwd: process.cwd(), stdio: ["ignore", "pipe", "pipe"] });
  let log = ""; child.stdout.on("data", (s) => log += s); child.stderr.on("data", (s) => log += s);
  const code = await new Promise((done, reject) => { child.on("exit", done); child.on("error", reject); });
  if (code) throw new Error(`${cmd} ${args.join(" ")} exited ${code}: ${log}`);
  return log;
}

const webDir = process.env.PPM_ORG_WEB_DIR ? resolve(process.env.PPM_ORG_WEB_DIR) : join(sandbox, "web");
if (!existsSync(join(webDir, "index.html"))) {
  await writeFile(join(artifacts, "vite.log"), await command("bun", ["node_modules/vite/bin/vite.js", "build", "--outDir", webDir, "--emptyOutDir"]));
}

const listener = createServer(); await new Promise((r) => listener.listen(0, "127.0.0.1", r));
const port = listener.address().port; await new Promise((r) => listener.close(r));
const web = `http://127.0.0.1:${port}`;
let serverLog = "";
const server = spawn("bun", ["tests/e2e/fixtures/org-chart-server.ts"], {
  cwd: process.cwd(), stdio: ["ignore", "pipe", "pipe"],
  env: { ...process.env, PPM_HOME: ppm, HOME: home, USERPROFILE: home, PPM_HTML_TEST_REAL_HOME: homedir(), PPM_HTML_TEST_PORT: String(port),
    PPM_ORG_WEB_DIR: webDir, PPM_ORG_PROJECTS: projects, TZ: process.env.TZ ?? "Asia/Saigon", PPM_ALLOW_PROD_DB: "" },
});
server.stdout.on("data", (s) => serverLog += s); server.stderr.on("data", (s) => serverLog += s);
console.log(`fixture server pid ${server.pid} on port ${port}`);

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
const org = async () => (await getJson("/api/org")).data;
const memberOf = async (id) => (await org()).projects.flatMap((p) => p.members).find((m) => m.sessionId === id);
const pageInit = () => {
  if (window.top !== window) return;
  localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", familiarity: null, goal: null, currentStep: null, completed: [], skipped: [], projectName: null, sessionId: null }));
};

/** Visible buttons under `root` with their heights; an icon button has no text. Rows and nodes are tap areas, not controls. */
async function buttonHeights(page, root) {
  return page.locator(root).first().evaluate((el) => [...el.querySelectorAll("button")]
    .filter((b) => b.offsetParent !== null && !b.hasAttribute("data-org-node") && !b.hasAttribute("data-tap-area") && !b.hasAttribute("data-slot") && !b.hasAttribute("data-org-row-open") && !b.hasAttribute("data-org-icon")
      && !b.hasAttribute("data-org-provider") && b.getBoundingClientRect().height > 0 && !b.closest("[data-org-row], [role=radiogroup]"))
    .map((b) => ({ label: (b.getAttribute("aria-label") ?? b.textContent ?? "").trim().slice(0, 30), h: Math.round(b.getBoundingClientRect().height), icon: !(b.textContent ?? "").trim() })));
}
function assertHeights(list, { text, icon }, where) {
  assert(list.length > 0, `${where}: some buttons measured`);
  for (const b of list) {
    const want = b.icon ? icon : text;
    assert.equal(b.h, want, `${where}: "${b.label}" is ${b.h}px, want ${want}px`);
  }
}

let browser;
try {
  await until("fixture healthy", async () => (await fetch(`${web}/api/health`, { headers: { Connection: "close" } })).ok, 90000);
  const seeded = await getJson("/__org-test/seeded");
  const pwPath = process.env.PPM_PLAYWRIGHT_MODULE;
  const pw = pwPath ? await import(pathToFileURL(pwPath).href) : await import("playwright-core");
  browser = await pw.chromium.launch({
    headless: true,
    ...(process.env.PPM_PLAYWRIGHT_CHANNEL ? { channel: process.env.PPM_PLAYWRIGHT_CHANNEL } : {}),
    ...(process.env.PPM_PLAYWRIGHT_EXECUTABLE ? { executablePath: process.env.PPM_PLAYWRIGHT_EXECUTABLE } : {}),
  });

  // ---------------- desktop 1440 ----------------
  const desktop = await browser.newContext({ serviceWorkers: "block", viewport: { width: 1440, height: 900 } });
  await desktop.addInitScript(pageInit);
  const page = await desktop.newPage();
  const errors = []; page.on("pageerror", (e) => errors.push(String(e)));
  await page.goto(`${web}/project/alpha`);
  const rail = page.locator('[data-rail-util="org-chart"]');
  const app = page.locator('[data-org-chart="window"]');
  const node = (id) => app.locator(`[data-org-node="${id}"]`);
  const sheet = (name) => page.locator(`[data-org-sheet="${name}"]`);
  /** Whether the child node is drawn somewhere below the parent node: inside a list item that starts with the parent's card. */
  const isBelow = (childId, parentId) => node(childId).evaluate((el, parent) => {
    const own = el.closest("li");
    const above = own?.parentElement?.closest(`li:has(> div > [data-org-node="${parent}"])`);
    return !!above && above !== own;
  }, parentId);
  const shot = (name) => page.screenshot({ path: join(artifacts, name) });
  const answerShot = (name) => page.screenshot({ path: join(answers, name) });
  const pill = (id) => app.locator(`[data-org-chats-pill="${id}"]`);

  await check("the rail button opens the chart as a window", async () => {
    await rail.waitFor({ timeout: 30000 });
    assert.equal(Math.round((await rail.boundingBox()).height), 32, "rail utility size");
    await rail.click();
    await app.waitFor({ timeout: 15000 });
    // The Assistant, the manager and five agents; the three chats are folded away.
    await until("nodes", async () => (await app.locator("[data-org-node]").count()) === 6);
  });

  await check("child chats are folded: the chart shows agents, and a node's pill opens its chats", async () => {
    for (const id of [seeded.manager, seeded.reviewer, seeded.releaser, seeded.junior, seeded.mail]) {
      assert.equal(await node(id).count(), 1, `node ${id}`);
    }
    assert.equal(await app.locator('[data-org-kind="chat"]').count(), 0, "no chat drawn until asked");
    assert.equal(await app.locator('[data-org-toggle="chats"]').count(), 0, "no global Chats toggle");
    assert.equal(await app.locator("[data-org-chats-pill]").count(), 2, "one pill per node that started chats");
    assert.match(await pill(seeded.reviewer).innerText(), /2 chats/);
    assert.equal(await pill(seeded.reviewer).evaluate((el) => el.offsetHeight), 28, "the pill is a 28px text control");
    await answerShot("desktop-1440-chats-folded.png");
    await pill(seeded.reviewer).click();
    await until("reviewer's chats", async () => (await node(seeded.chat91).count()) === 1 && (await node(seeded.chat93).count()) === 1);
    assert.equal(await node(seeded.chatRelease).count(), 0, "only the tapped node unfolds");
    assert.match(await pill(seeded.reviewer).innerText(), /Hide chats/);
    await answerShot("desktop-1440-chats-one-node-open.png");
    await pill(seeded.reviewer).click();
    await until("folded again", async () => (await node(seeded.chat91).count()) === 0);
    // Open both for the rest of the desktop run, which acts on chat nodes.
    await pill(seeded.reviewer).click();
    await pill(seeded.releaser).click();
    await until("all chats", async () => (await app.locator('[data-org-kind="chat"]').count()) === 3);
  });

  await check("the tree shows the Assistant, managers, agents in department zones and chats", async () => {
    for (const id of [seeded.manager, seeded.reviewer, seeded.releaser, seeded.junior, seeded.mail, seeded.chat91, seeded.chat93, seeded.chatRelease]) {
      assert.equal(await node(id).count(), 1, `node ${id}`);
    }
    assert.equal(await app.locator('[data-org-kind="assistant"]').count(), 1);
    assert.equal(await app.locator('[data-org-kind="manager"]').count(), 1);
    // The junior reports to the Review lead and is in Review too: one Review zone, its name once.
    assert.equal(await app.locator("[data-org-dept]").count(), 2, "department zones");
    assert.equal(await app.locator(`[data-org-dept="${seeded.departments.review}"]`).count(), 1, "one Review zone");
    assert.equal(await app.locator(".org-dept-label", { hasText: "Review" }).count(), 1, "the name Review once");
    assert.equal(await app.locator(`[data-org-dept="${seeded.departments.review}"] [data-org-node="${seeded.junior}"]`).count(), 1, "the junior sits inside the Review zone");
    assert.equal(await app.locator(`[data-org-dept="${seeded.departments.review}"]`).first().locator("[data-org-node]").first().getAttribute("data-org-node"), seeded.reviewer);
    assert.match(await node(seeded.reviewer).innerText(), /QL Review PR/);
    assert.match(await node(seeded.reviewer).innerText(), /Reviews pull requests/);
    assert.match(await node(seeded.reviewer).innerText(), /1/, "schedules count");
    assert.match(await node(seeded.reviewer).innerText(), /\w+\/\d+/, "current task ref");
    assert.match(await app.locator("[data-org-summary]").innerText(), /5 members/);
    // Child chats hang under their org chat: the junior's superior is the reviewer, the chats too.
    assert.equal(await app.locator('[data-org-kind="chat"]').count(), 3);
    await shot("01-desktop-1440-tree.png");
  });

  await check("zoom buttons, ctrl+wheel and fit change the scale", async () => {
    const canvas = app.locator("[data-org-canvas]");
    const scale = async () => Number(await canvas.getAttribute("data-org-scale"));
    await app.getByRole("button", { name: "Fit to screen" }).click();
    const fitted = await scale();
    await app.getByRole("button", { name: "Zoom out" }).click();
    assert(await scale() < fitted, "zoom out shrinks");
    await app.getByRole("button", { name: "Fit to screen" }).click();
    await until("fit restores", async () => Math.abs((await scale()) - fitted) < 0.005);
    await app.getByRole("button", { name: "Zoom in" }).click();
    const bigger = await scale();
    assert(bigger > fitted, "zoom in grows");
    const box = await canvas.boundingBox();
    await page.mouse.move(box.x + 300, box.y + 200);
    await page.keyboard.down("Control");
    await page.mouse.wheel(0, 400);
    await page.keyboard.up("Control");
    await until("ctrl+wheel zoomed out", async () => (await scale()) < bigger);
    await app.getByRole("button", { name: "Fit to screen" }).click();
    assert.match(await app.locator("[data-org-zoom]").innerText(), /^\d+%$/);
  });

  await check("panning by dragging the background moves the tree", async () => {
    const canvas = app.locator("[data-org-canvas]");
    const before = await node(seeded.manager).boundingBox();
    const box = await canvas.boundingBox();
    await page.mouse.move(box.x + 20, box.y + box.height - 40);
    await page.mouse.down();
    await page.mouse.move(box.x + 120, box.y + box.height - 20, { steps: 5 });
    await page.mouse.up();
    const after = await node(seeded.manager).boundingBox();
    assert(Math.abs(after.x - before.x - 100) < 3, `moved sideways ${after.x - before.x}`);
    await app.getByRole("button", { name: "Fit to screen" }).click();
  });

  await check("a node opens its detail beside the chart", async () => {
    await node(seeded.reviewer).click();
    const panel = app.locator("[data-org-panel]");
    await panel.waitFor();
    const text = await panel.innerText();
    for (const want of [/QL Review PR/, /Reviews pull requests/, /Reports to\s+QL Alpha/, /Department\s+Review/, /Review PR #91 of Thang/, /1 schedule/, /Created by\s+You/, /chats it started/i]) {
      assert.match(text, want);
    }
    assert.equal(await panel.locator('[data-org-action="merged-rules"]').isDisabled(), false, "merged rules opens the rules screen");
    await shot("02-desktop-1440-detail.png");
  });

  await check("every button follows the standard heights (28px text, 24px icon)", async () => {
    assertHeights(await buttonHeights(page, '[data-org-chart="window"] [data-org-toolbar]'), { text: 28, icon: 24 }, "toolbar");
    assertHeights(await buttonHeights(page, "[data-org-panel]"), { text: 28, icon: 24 }, "detail panel");
    assertHeights(await buttonHeights(page, "[data-org-controls]"), { text: 28, icon: 24 }, "zoom controls");
  });

  await check("Add agent creates a chat with its first message and the node appears", async () => {
    await app.locator('[data-org-action="add-agent"]').click();
    const form = sheet("add-agent");
    await form.waitFor();
    await form.locator('[data-org-field="title"]').fill("QL Docs");
    await form.locator('[data-org-icon="file-text"]').click();
    await form.locator('[data-org-field="superior"]').selectOption({ label: "QL Review PR" });
    await form.locator('[data-org-field="department"]').selectOption({ label: "Release" });
    await form.locator('[data-org-field="first-message"]').fill("Tidy the docs folder");
    await form.locator('[data-org-provider="claude"]').waitFor();
    await shot("03-desktop-1440-add-agent.png");
    assertHeights(await buttonHeights(page, '[data-org-sheet="add-agent"]'), { text: 28, icon: 24 }, "add agent form");
    await form.locator('[data-org-submit="add-agent"]').click();
    await form.waitFor({ state: "detached" });
    await until("created", async () => (await getJson("/__org-test/created")).length === 1);
    const [made] = await getJson("/__org-test/created");
    assert.equal(made.message, "Tidy the docs folder");
    await until("node", async () => (await node(made.sessionId).count()) === 1);
    const m = await memberOf(made.sessionId);
    assert.deepEqual([m.title, m.icon, m.superiorSessionId, m.departmentId, m.createdByKind], ["QL Docs", "file-text", seeded.reviewer, seeded.departments.release, "user"]);
    assert.equal(await isBelow(made.sessionId, seeded.reviewer), true, "drawn under its superior");
    seeded.docs = made.sessionId;
  });

  await check("Add agent will not send a title over 60 characters, and Cancel creates nothing", async () => {
    await app.locator('[data-org-action="add-agent"]').click();
    const form = sheet("add-agent");
    await form.waitFor();
    await form.locator('[data-org-field="title"]').fill("x".repeat(61));
    assert.equal(await form.locator('[data-org-submit="add-agent"]').isDisabled(), true, "a title over 60 characters cannot be sent");
    await form.locator('[data-org-field="title"]').fill("QL Fine");
    await page.keyboard.press("Escape");
    await form.waitFor({ state: "detached" });
    assert.equal((await getJson("/__org-test/created")).length, 1, "nothing was created by the cancelled forms");
  });

  await check("Add subordinate opens the same form with the superior chosen", async () => {
    await node(seeded.docs).click();
    await app.locator('[data-org-panel] [data-org-action="add-subordinate"]').click();
    const form = sheet("add-agent");
    await form.waitFor();
    assert.equal(await form.locator('[data-org-field="superior"]').inputValue(), seeded.docs);
    assert.equal(await form.locator('[data-org-field="project"]').isDisabled(), true, "the project follows the superior");
    await form.locator('[data-org-field="title"]').fill("QL Docs helper");
    await form.locator('[data-org-submit="add-agent"]').click();
    await form.waitFor({ state: "detached" });
    await until("second created", async () => (await getJson("/__org-test/created")).length === 2);
    const helper = (await getJson("/__org-test/created"))[1];
    assert.equal((await memberOf(helper.sessionId)).superiorSessionId, seeded.docs);
    await until("helper node", async () => (await node(helper.sessionId).count()) === 1);
    seeded.helper = helper.sessionId;
  });

  await check("a chat the user already has can become an agent from the chart", async () => {
    await node(seeded.chat93).click();
    await app.locator('[data-org-panel] [data-org-action="turn-into-agent"]').click();
    const form = sheet("add-agent");
    await form.waitFor();
    assert.equal(await form.locator('[data-org-source="existing"]').getAttribute("aria-pressed"), "true");
    assert.equal(await form.locator('[data-org-field="superior"]').inputValue(), seeded.reviewer, "its starter is the superior");
    assert.equal(await form.locator('[data-org-field="title"]').inputValue(), "Review PR 93");
    await form.locator('[data-org-field="title"]').fill("QL PR 93");
    await form.locator('[data-org-submit="add-agent"]').click();
    await form.waitFor({ state: "detached" });
    await until("member row", async () => (await memberOf(seeded.chat93))?.title === "QL PR 93");
    await until("node is an agent now", async () => (await node(seeded.chat93).getAttribute("data-org-kind")) === "agent");
  });

  await check("departments are created, renamed, given a head and deleted", async () => {
    await app.locator('[data-org-action="departments"]').click();
    const form = sheet("departments");
    await form.waitFor();
    await form.locator('[data-org-field="new-department"]').fill("Ops");
    await form.locator('[data-org-submit="add-department"]').click();
    await until("Ops listed", async () => (await form.locator('[data-org-field="department-name"]').count()) === 3);
    const row = form.locator("[data-org-department-row]").last();
    await row.locator('[data-org-field="department-name"]').fill("Operations");
    await row.locator('[data-org-field="department-head"]').selectOption({ label: "QL Release" });
    await shot("04-desktop-1440-departments.png");
    await row.locator("[data-org-department-save]").click();
    await until("renamed", async () => (await org()).projects.find((p) => p.name === "alpha").departments.some((d) => d.name === "Operations" && d.headSessionId === seeded.releaser));
    await form.locator("[data-org-department-row]").last().locator("[data-org-department-delete]").click();
    await form.locator("[data-org-confirm-delete]").click();
    await until("deleted", async () => (await org()).projects.find((p) => p.name === "alpha").departments.length === 2);
    await page.keyboard.press("Escape");
    await form.waitFor({ state: "detached" });
  });

  await check("change superior, department and title and icon; refused changes name the reason", async () => {
    await node(seeded.junior).click();
    const panel = app.locator("[data-org-panel]");
    await panel.getByRole("button", { name: "Change superior" }).click();
    const form = sheet("superior");
    await form.waitFor();
    const options = await form.locator('[data-org-field="superior"] option').allInnerTexts();
    assert(!options.some((o) => /Junior/.test(o)), "never itself");
    await form.locator('[data-org-field="superior"]').selectOption({ label: "QL Release" });
    await form.getByRole("button", { name: "Change superior" }).click();
    await form.waitFor({ state: "detached" });
    await until("superior", async () => (await memberOf(seeded.junior)).superiorSessionId === seeded.releaser);

    await panel.getByRole("button", { name: "Change department" }).click();
    const dept = sheet("department");
    await dept.locator('[data-org-field="department"]').selectOption({ label: "Release" });
    await dept.getByRole("button", { name: "Change department" }).click();
    await dept.waitFor({ state: "detached" });
    await until("department", async () => (await memberOf(seeded.junior)).departmentId === seeded.departments.release);

    await panel.locator('[data-org-action="edit-profile"]').click();
    const profile = sheet("profile");
    await profile.locator('[data-org-field="title"]').fill("Reviews tiny pull requests");
    await profile.locator('[data-org-icon="bug"]').click();
    await profile.getByRole("button", { name: "Save" }).click();
    await profile.waitFor({ state: "detached" });
    await until("profile", async () => { const m = await memberOf(seeded.junior); return m.title === "Reviews tiny pull requests" && m.icon === "bug"; });
    await until("node follows", async () => /tiny pull requests/.test(await node(seeded.junior).innerText()));
    await shot("05-desktop-1440-after-edits.png");
  });

  await check("archive hides an agent, Archived shows it, Restore brings it back", async () => {
    await node(seeded.helper).click();
    await app.locator('[data-org-panel] [data-org-action="archive"]').click();
    await until("archived", async () => (await memberOf(seeded.helper)).archivedAt !== null);
    await until("node gone", async () => (await node(seeded.helper).count()) === 0);
    await app.locator('[data-org-toggle="archived"]').click();
    await node(seeded.helper).waitFor();
    assert.equal(await node(seeded.helper).locator("[data-org-dot]").getAttribute("data-org-dot"), "archived");
    await node(seeded.helper).click();
    await app.locator('[data-org-panel] [data-org-action="restore"]').click();
    await until("restored", async () => (await memberOf(seeded.helper)).archivedAt === null);
    await app.locator('[data-org-toggle="archived"]').click();
    await node(seeded.helper).waitFor();
  });

  await check("Remove role asks first and leaves the chat alone", async () => {
    await node(seeded.helper).click();
    await app.locator('[data-org-panel] [data-org-action="remove-role"]').click();
    const form = sheet("remove");
    await form.waitFor();
    assert.match(await form.innerText(), /chat itself/);
    await form.getByRole("button", { name: "Cancel" }).click();
    assert(await memberOf(seeded.helper), "still an agent after Cancel");
    await app.locator('[data-org-panel] [data-org-action="remove-role"]').click();
    await form.getByRole("button", { name: "Remove role" }).click();
    await until("role removed", async () => !(await memberOf(seeded.helper)));
    await until("node gone", async () => (await node(seeded.helper).count()) === 0);
  });

  await check("agent chats carry the Agent mark in the session list; a plain chat offers Turn into agent", async () => {
    // QL Docs was created by the form and announced to the list; the mark follows the chart.
    await page.locator(`[data-org-agent-badge="${seeded.docs}"]`).first().waitFor({ timeout: 15000 });
    assert.match(await page.locator(`[data-org-agent-badge="${seeded.docs}"]`).first().innerText(), /Agent/);
    await shot("07-desktop-1440-agent-mark-in-list.png");
    await page.getByText("QL Docs", { exact: true }).first().click({ button: "right" });
    await page.getByRole("menuitem", { name: "Delete" }).waitFor();
    assert.equal(await page.getByRole("menuitem", { name: "Turn into agent" }).count(), 0, "an agent is not offered the role again");
    await page.keyboard.press("Escape");
    // A chat with no role: announce it, then its menu offers the role and opens the form with the chat chosen.
    await fetch(`${web}/__org-test/announce?id=${seeded.plainA}&project=alpha&title=${encodeURIComponent("Investigate flaky login test")}`, { headers: { Connection: "close" } });
    const row = page.getByText("Investigate flaky login test", { exact: true }).first();
    await row.waitFor({ timeout: 15000 });
    assert.equal(await page.locator(`[data-org-agent-badge="${seeded.plainA}"]`).count(), 0, "no mark on a plain chat");
    await row.click({ button: "right" });
    await page.getByRole("menuitem", { name: "Turn into agent" }).click();
    const form = sheet("add-agent");
    await form.waitFor();
    assert.equal(await form.locator('[data-org-source="existing"]').getAttribute("aria-pressed"), "true");
    assert.equal(await form.locator('[data-org-field="title"]').inputValue(), "Investigate flaky login test");
    await form.locator('[data-org-field="title"]').fill("QL Login tests");
    await form.locator('[data-org-submit="add-agent"]').click();
    await form.waitFor({ state: "detached" });
    await until("plain chat is an agent", async () => (await memberOf(seeded.plainA))?.title === "QL Login tests");
    await page.locator(`[data-org-agent-badge="${seeded.plainA}"]`).first().waitFor({ timeout: 15000 });
    await until("node on the chart", async () => (await node(seeded.plainA).getAttribute("data-org-kind")) === "agent");
  });

  await check("dragging an agent onto another changes its superior; invalid drops change nothing", async () => {
    await app.locator("[data-org-panel]").waitFor({ state: "detached" }).catch(() => {});
    await app.getByRole("button", { name: "Fit to screen" }).click();
    await node(seeded.releaser).dragTo(node(seeded.reviewer));
    await until("re-parented", async () => (await memberOf(seeded.releaser)).superiorSessionId === seeded.reviewer);
    await until("redrawn under the reviewer", async () => isBelow(seeded.releaser, seeded.reviewer));
    await shot("06-desktop-1440-after-drag.png");
    // The reviewer onto one of its own reports would loop; onto a chat is no superior at all.
    await node(seeded.reviewer).dragTo(node(seeded.releaser));
    await node(seeded.releaser).dragTo(node(seeded.chat91));
    await page.waitForTimeout(600);
    assert.equal((await memberOf(seeded.reviewer)).superiorSessionId, null, "no loop");
    assert.equal((await memberOf(seeded.releaser)).superiorSessionId, seeded.reviewer, "unchanged by a drop on a chat");
  });

  await check("the server itself refuses a superior that would be the agent itself", async () => {
    const res = await fetch(`${web}/api/org/members/${seeded.releaser}`, { method: "PATCH", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ superiorSessionId: seeded.releaser }) });
    assert.equal(res.status, 400);
    assert.match((await res.json()).error, /itself/);
    assert.equal((await memberOf(seeded.releaser)).superiorSessionId, seeded.reviewer);
  });

  await check("the manager chat's menu offers Turn into agent, for a title and an icon only", async () => {
    await fetch(`${web}/__org-test/announce?id=${seeded.manager}&project=alpha&title=${encodeURIComponent("QL Alpha")}`, { headers: { Connection: "close" } });
    const row = page.getByText("QL Alpha", { exact: true }).first();
    await row.waitFor({ timeout: 15000 });
    await row.click({ button: "right" });
    const item = page.getByRole("menuitem", { name: "Turn into agent" });
    await item.waitFor();
    await answerShot("desktop-1440-manager-menu.png");
    await item.click();
    const form = sheet("add-agent");
    await form.waitFor();
    assert.match(await form.innerText(), /Title and icon for the manager/);
    await form.locator("[data-org-manager-note]").waitFor();
    for (const field of ["superior", "department", "chat"]) assert.equal(await form.locator(`[data-org-field="${field}"]`).count(), 0, `no ${field} field`);
    assert.equal(await form.locator("[data-org-source]").count(), 0, "no new/existing choice");
    await form.locator('[data-org-field="title"]').fill("Runs the alpha team");
    await answerShot("desktop-1440-manager-title-form.png");
    await form.locator('[data-org-submit="add-agent"]').click();
    await form.waitFor({ state: "detached" });
    await until("manager titled", async () => (await memberOf(seeded.manager))?.title === "Runs the alpha team");
    const m = await memberOf(seeded.manager);
    assert.equal(m.superiorSessionId, null, "the manager stays under the Assistant");
    assert.equal(m.departmentId, null);
    assert.equal(await node(seeded.manager).getAttribute("data-org-kind"), "manager", "still the manager");
    // Titled once, the menu no longer offers it.
    await row.click({ button: "right" });
    await page.getByRole("menuitem", { name: "Delete" }).waitFor();
    assert.equal(await page.getByRole("menuitem", { name: "Turn into agent" }).count(), 0);
    await page.keyboard.press("Escape");
  });
  assert.deepEqual(errors.filter((e) => !/serviceWorker/.test(e)), [], "no page errors on the desktop");
  await desktop.close();

  // ---------------- phone 390 ----------------
  const phone = await browser.newContext({ serviceWorkers: "block", viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true, deviceScaleFactor: 2 });
  await phone.addInitScript(pageInit);
  const p = await phone.newPage();
  const phoneErrors = []; p.on("pageerror", (e) => phoneErrors.push(String(e)));
  await p.goto(`${web}/project/alpha`);
  const pshot = (name) => p.screenshot({ path: join(artifacts, name) });
  const panswer = (name) => p.screenshot({ path: join(answers, name) });
  /** A long press where a finger would make one: the adaptive context menu opens its sheet after 400 ms. */
  async function longPress(locator) {
    const box = await locator.boundingBox();
    const cdp = await p.context().newCDPSession(p);
    const at = { x: box.x + box.width / 2, y: box.y + box.height / 2 };
    await cdp.send("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [at] });
    await p.waitForTimeout(700);
    await cdp.send("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
    await cdp.detach();
  }
  const noSideScroll = () => p.evaluate(() => document.scrollingElement.scrollWidth <= window.innerWidth + 1 && !!document.querySelector("[data-org-chart]") && [...document.querySelectorAll("[data-org-chart] *")].every((el) => el.getBoundingClientRect().right <= window.innerWidth + 1 || getComputedStyle(el).position === "fixed" || !el.offsetParent));

  await check("390: the drawer tile opens the chart as a tab, at the Assistant level", async () => {
    await p.getByRole("button", { name: "Open menu" }).first().click();
    const tile = p.locator('[data-drawer-tile="org-chart"]');
    await tile.waitFor({ timeout: 15000 });
    await until("drawer settled", async () => { const a = (await tile.boundingBox()).x; await p.waitForTimeout(150); return a === (await tile.boundingBox()).x; });
    await pshot("07-phone-390-drawer.png");
    await tile.click();
    await p.locator('[data-org-chart="phone"]').waitFor({ timeout: 15000 });
    await p.locator("[data-org-phone]").waitFor();
    assert.equal(await p.locator(`[data-org-row="${seeded.manager}"]`).count(), 1);
    assert.equal(await p.locator(`[data-org-row="${seeded.mail}"]`).count(), 1);
    assert.equal(await p.locator("[data-org-canvas]").count(), 0, "no desktop canvas");
    assert(await noSideScroll(), "no sideways scroll");
    await pshot("08-phone-390-levels-root.png");
  });

  await check("390: tapping a row goes down a level and the breadcrumb climbs back", async () => {
    await p.locator(`[data-org-row="${seeded.manager}"] [data-org-row-open]`).click();
    await p.locator(`[data-org-focus="${seeded.manager}"]`).waitFor();
    assert.match(await p.locator('nav[aria-label="Level"]').innerText(), /PPM Assistant/);
    assert.equal(await p.locator('[data-org-group]').count() >= 1, true, "department groups");
    assert.equal(await p.locator(`[data-org-row="${seeded.reviewer}"]`).count(), 1);
    await pshot("09-phone-390-levels-manager.png");
    await p.locator(`[data-org-row="${seeded.reviewer}"] [data-org-row-open]`).click();
    await p.locator(`[data-org-focus="${seeded.reviewer}"]`).waitFor();
    // The chats are folded on the phone too: one button, the rows only once it is tapped.
    assert.equal(await p.locator('[data-org-chats-toggle]').count(), 0, "no Agents / With chats toggle");
    const chats = p.locator(`[data-org-chats-pill="${seeded.reviewer}"]`);
    await chats.waitFor();
    assert.equal(await p.locator(`[data-org-row="${seeded.chat91}"]`).count(), 0, "no chat row until tapped");
    assert.match(await chats.innerText(), /\d+ chats?/);
    assert.equal(Math.round((await chats.boundingBox()).height), 26, "a 26px text button on a phone");
    await panswer("phone-390-chats-folded.png");
    await chats.click();
    await p.locator(`[data-org-row="${seeded.chat91}"]`).waitFor();
    await panswer("phone-390-chats-open.png");
    assert(await noSideScroll(), "no sideways scroll");
    await pshot("10-phone-390-levels-agent.png");
    await p.locator('[data-org-up]').click();
    await p.locator(`[data-org-focus="${seeded.manager}"]`).waitFor();
    await p.locator('nav[aria-label="Level"] button', { hasText: "PPM Assistant" }).click();
    await p.locator(`[data-org-focus="assistant"]`).waitFor();
  });

  await check("390: a floating Add agent button sits at the bottom, in the thumb zone", async () => {
    const fab = p.locator('[data-org-action="add-agent-floating"]');
    await fab.waitFor();
    const box = await fab.boundingBox();
    const chart = await p.locator('[data-org-chart="phone"]').boundingBox();
    assert(box.y + box.height >= chart.y + chart.height - 24, `at the bottom of the chart (${Math.round(box.y + box.height)} of ${Math.round(chart.y + chart.height)})`);
    assert(box.y > 844 * 0.75, `in the thumb zone (${Math.round(box.y)})`);
    assert(box.x + box.width > 390 - 40, "on the right, under the thumb");
    assert.equal(Math.round(box.height), 26, "a 26px text button on a phone");
    assert.equal(await fab.evaluate((el) => getComputedStyle(el, "::after").content), "none", "no invisible press area");
    await panswer("phone-390-floating-add-agent.png");
    await fab.click();
    const form = p.locator('[data-org-sheet="add-agent"]');
    await form.waitFor();
    await panswer("phone-390-floating-add-agent-form.png");
    await p.mouse.click(195, 30);
    await form.waitFor({ state: "detached" });
  });

  await check("390: the details sheet and Add agent sheet open from the thumb zone", async () => {
    await p.locator(`[data-org-row="${seeded.manager}"] [data-org-row-open]`).click();
    await p.locator(`[data-org-row="${seeded.reviewer}"] [data-org-row-details]`).click();
    const detail = p.locator(`[data-org-detail="${seeded.reviewer}"]`);
    await detail.waitFor();
    assert.match(await detail.innerText(), /Reviews pull requests/);
    await pshot("11-phone-390-detail-sheet.png");
    const heights = await detail.locator("button:not([data-tap-area])").evaluateAll((bs) => bs.filter((b) => b.offsetParent).map((b) => Math.round(b.getBoundingClientRect().height)));
    assert(heights.length > 0 && heights.every((h) => h === 26 || h === 22), `detail buttons ${heights}`);
    await p.mouse.click(195, 30);
    await detail.waitFor({ state: "detached" });
    await p.locator(`[data-org-focus="${seeded.manager}"] [data-org-action="add-subordinate"]`).click();
    const form = p.locator('[data-org-sheet="add-agent"]');
    await form.waitFor();
    assert.equal(await form.locator('[data-org-field="superior"]').inputValue(), seeded.manager);
    await form.locator('[data-org-field="title"]').fill("QL Phone agent");
    await pshot("12-phone-390-add-agent.png");
    const formHeights = await form.locator("button").evaluateAll((bs) => bs.filter((b) => b.offsetParent && !b.hasAttribute("data-org-icon") && !b.hasAttribute("data-org-provider")).map((b) => Math.round(b.getBoundingClientRect().height)));
    assert(formHeights.every((h) => h === 26 || h === 22), `form buttons ${formHeights}`);
    await form.locator('[data-org-submit="add-agent"]').click();
    await form.waitFor({ state: "detached" });
    await until("created from the phone", async () => (await org()).projects.flatMap((x) => x.members).some((m) => m.title === "QL Phone agent" && m.superiorSessionId === seeded.manager));
    await until("row appears", async () => (await p.locator('[data-org-row]').count()) >= 3);
  });

  await check("390: a long press on the manager chat offers Turn into agent, for a title and an icon", async () => {
    // A fresh project without a titled manager: beta has no manager, so title alpha's again by removing it first.
    const res = await fetch(`${web}/api/org/members/${seeded.manager}`, { method: "DELETE", headers: { Connection: "close" } });
    assert(res.ok || res.status === 404, `manager title removed (${res.status})`);
    await until("manager untitled", async () => !(await memberOf(seeded.manager)));
    await p.getByRole("button", { name: "Open menu" }).first().click();
    await p.locator('[data-tabid="history"]').first().click();
    await fetch(`${web}/__org-test/announce?id=${seeded.manager}&project=alpha&title=${encodeURIComponent("QL Alpha")}`, { headers: { Connection: "close" } });
    const row = p.locator('[data-onboarding="history"]').getByText("QL Alpha", { exact: true }).first();
    await row.waitFor({ timeout: 15000 });
    await longPress(row);
    const item = p.getByRole("menuitem", { name: "Turn into agent" }).or(p.getByRole("button", { name: "Turn into agent" }));
    await item.first().waitFor({ timeout: 10000 });
    await panswer("phone-390-manager-menu.png");
    await item.first().click();
    const form = p.locator('[data-org-sheet="add-agent"]');
    await form.waitFor({ timeout: 15000 });
    await form.locator("[data-org-manager-note]").waitFor();
    assert.equal(await form.locator('[data-org-field="superior"]').count(), 0, "no superior field");
    await form.locator('[data-org-field="title"]').fill("Runs the alpha team");
    await panswer("phone-390-manager-title-form.png");
    await form.locator('[data-org-submit="add-agent"]').click();
    await form.waitFor({ state: "detached" });
    await until("manager titled from the phone", async () => (await memberOf(seeded.manager))?.title === "Runs the alpha team");
  });

  await check("390: toolbar and level buttons follow the standard heights (26px text, 22px icon)", async () => {
    assertHeights(await buttonHeights(p, '[data-org-chart="phone"] [data-org-toolbar]'), { text: 26, icon: 22 }, "phone toolbar");
    assertHeights(await buttonHeights(p, "[data-org-focus]"), { text: 26, icon: 22 }, "focus card");
    assert(await noSideScroll(), "no sideways scroll");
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
