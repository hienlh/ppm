// Windows scratch-server E2E for the Waiting on you inbox (ppm/306, redesigned in ppm/349).
// Desktop and 390px phone, light and dark, every kind of request, answer + Undo, empty list.
// No OS input, no live data, no live APIs: a scratch PPM_RS_HOME and a copy of the server binary.
// Usage: PORT=<odd> PLAYWRIGHT_MODULE=<index.mjs> CHROME=<chrome.exe> PPM_RS_BINARY=<exe> PPM_RS_WEB=<dist/web> node waiting-window-e2e.mjs <out dir>
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { chmodSync, copyFileSync, mkdirSync, symlinkSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";

const out = resolve(process.argv[2] ?? assert.fail("out dir"));
const need = (k) => process.env[k] || assert.fail(k + " is not set");
const port = Number(need("PORT"));
assert.ok(port % 2 === 1 && ![3210, 8080, 8081, 8291, 3291, 8451].includes(port), "an odd scratch port");
const { chromium } = await import(need("PLAYWRIGHT_MODULE"));

const home = join(out, "home"), rsHome = join(out, "rust"), bin = join(out, "bin");
const projects = { alpha: join(out, "alpha"), beta: join(out, "beta"), studio: join(out, "studio") };
for (const d of [home, rsHome, bin, ...Object.values(projects)]) mkdirSync(d, { recursive: true });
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
const managers = {};
for (const [name, path] of Object.entries(projects)) {
  assert.equal((await call("POST", "/api/projects", { path, name }))[0], 201);
  const [, created] = await call("POST", `/api/project/${name}/chat/sessions`, { providerId: "claude", title: name + " manager" });
  managers[name] = created.data.id;
  assert.ok((await call("PUT", `/api/assistant/managers/${name}`, { sessionId: managers[name] }))[0] < 300);
}
for (const intro of (await call("GET", "/api/feature-intros"))[1]?.data?.pending ?? []) await call("POST", "/api/feature-intros/" + encodeURIComponent(intro.id) + "/answer", { answer: "off" });

const esc = (s) => s.replaceAll("'", "''");
const MIN = 60_000;
const files = [{ id: "a".repeat(32), name: "help-centre-answers-full.md", size: 53248, kind: "other", mime: "text/markdown", sha256: "a".repeat(64) },
  { id: "b".repeat(32), name: "help-centre-answers-clean.md", size: 12288, kind: "other", mime: "text/markdown", sha256: "b".repeat(64) }];
// id order is the order they are drawn in: urgent, then the decisions oldest first, then the reports.
const KINDS = [
  { n: 1, kind: "urgent", project: "alpha", age: 5, title: "Merge ppm/298 into main?", body: "The branch is ready.\n\n- 3 files changed\n- Merges into `main`", pay: { options: [{ id: "merge", label: "Merge now", description: "Merge and start the release check." }, { id: "wait", label: "Wait for review", description: "Keep the branch open." }], rev: 1, expiresAt: () => Date.now() + 20 * MIN }, tag: "decision" },
  { n: 2, kind: "needs_decision", project: "beta", age: 240, title: "Which provider should we use for ID checks, given that both support the checks we need and only one has clear audit records?", body: "Both providers work:\n\n- **Harbor ID** — simple\n- **Cedar Verify** — configurable", pay: { options: [{ id: "harbor", label: "Harbor ID" }, { id: "cedar", label: "Cedar Verify" }], rev: 1 }, tag: "decision" },
  { n: 4, kind: "approval", project: "alpha", age: 180, title: "Install development build 8eb504d?", body: "", pay: { deciding: { kind: "command", title: "Install development build", facts: [{ label: "Build", value: "8eb504d" }], text: "ppm install --build 8eb504d", complete: true } }, tag: "approval" },
  { n: 5, kind: "question", project: "studio", age: 120, title: "Which cover direction should we use?", body: "", pay: { questions: [{ id: "cover", header: "Cover", question: "Pick one, or describe what you would change.", options: [{ label: "Direction A" }, { label: "Direction B" }], allowsFreeText: true }] }, tag: "question" },
  { n: 3, kind: "needs_decision", project: "alpha", age: 75, title: "Should the preview open in dark mode by default?", body: "Only the default changes.", pay: { does: "Tells the manager to go ahead.", rev: 1 }, tag: "decision" },
  { n: 6, kind: "rules_change", project: "beta", age: 60, title: "Add a rule: keep release notes short", body: "Applies to all future work in beta.", pay: { rulesHash: "scratch", rulesComplete: true, changes: [{ op: "add", line: "Summarise user-visible changes first." }] }, tag: "rules" },
  { n: 7, kind: "done", project: "studio", age: 30, title: "Help-centre answers drafted: 37 of 39 ready", body: "- **20 answers** came straight from the product.\n\nThe full and the clean versions are attached.", pay: { files }, tag: "report-files" },
  { n: 8, kind: "failed", project: "alpha", age: 15, title: "Preview build did not finish", body: "A dependency was unavailable. Nothing was published.", pay: {}, tag: "report" },
];
const idOf = (n) => `00000000-0000-4000-8000-${String(n).padStart(12, "0")}`;
function seed(only = KINDS) {
  sql("DELETE FROM assistant_cards");
  for (const k of only) {
    const at = Date.now() - k.age * MIN;
    const pay = Object.fromEntries(Object.entries(k.pay).map(([a, b]) => [a, typeof b === "function" ? b() : b]));
    sql(`INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,created_at,updated_at) VALUES('${idOf(k.n)}','${k.kind}','${esc(projects[k.project])}','${managers[k.project]}','${esc(k.title)}','${esc(k.body)}','${esc(JSON.stringify(pay))}','open',${at},${at})`);
  }
}
const waitFor = async (what, fn, ms = 45000) => {
  for (const until = Date.now() + ms; Date.now() < until;) { if (await fn()) return; await new Promise((r) => setTimeout(r, 150)); }
  assert.fail("Timed out: " + what);
};
const near = (actual, expected, what) => assert.ok(Math.abs(actual - expected) < 0.6, `${what}: ${actual} != ${expected}`);
const ORDER = [1, 2, 4, 5, 3, 6, 7, 8];

browser = await chromium.launch({ executablePath: need("CHROME"), headless: true });
const errors = [];
for (const theme of ["dark", "light"]) for (const [device, width, height] of [["desktop", 1440, 900], ["phone", 390, 844]]) {
  const name = device + "-" + theme, phone = width < 768;
  await call("PUT", "/api/settings/theme", { style: "aurora", mode: theme });
  seed();
  const ctx = await browser.newContext({ viewport: { width, height }, serviceWorkers: "block" });
  await ctx.addInitScript(({ t, theme }) => {
    localStorage.setItem("ppm-auth-token", t);
    localStorage.setItem("ppm-settings", JSON.stringify({ themeStyle: "aurora", themeMode: theme }));
    localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", completed: [], skipped: [] }));
  }, { t: token, theme });
  const pg = await ctx.newPage();
  pg.on("pageerror", (e) => errors.push(`${name}: ${e}`));
  await pg.goto(base + "/waiting");
  const win = pg.locator("[data-waiting-window]:visible");
  await win.waitFor({ timeout: 45000 });
  await waitFor("eight rows", async () => (await win.locator("[data-waiting-item]").count()) === 8);
  await waitFor("requested theme", async () => pg.locator("html").evaluate((e, t) => e.classList.contains("dark") === (t === "dark"), theme));
  const clearToasts = async () => { await pg.waitForTimeout(1200); for (const close of await pg.locator("[data-sonner-toast] [data-close-button]").all()) await close.click(); await pg.waitForTimeout(300); };
  await clearToasts();
  const shot = (suffix) => (phone ? pg : win).screenshot({ path: join(out, `${name}-${suffix}.png`) });
  const h = (loc) => loc.evaluate((e) => e.getBoundingClientRect().height);

  // ---- list: groups, order, header, filters, row anatomy
  assert.deepEqual(await win.locator("[data-waiting-group] h3").allInnerTexts().then((a) => a.map((t) => t.replace(/\d+$/, "").trim().toLowerCase())), ["urgent", "needs your answer", "to read"]);
  assert.deepEqual(await win.locator("[data-waiting-item]").evaluateAll((els) => els.map((e) => e.getAttribute("data-waiting-item"))), ORDER.map(idOf));
  assert.equal(await win.locator("[data-waiting-summary]").innerText(), "6 need an answer · 2 to read");
  assert.equal(await win.getByRole("tablist", { name: "Kind filters" }).innerText().then((t) => t.replace(/\s+/g, "")), "All8Needsanswer6Reports2");
  for (const tab of await win.getByRole("tab").all()) near(await h(tab), phone ? 26 : 28, "segment height");
  for (const chip of await win.getByRole("navigation", { name: "Project filters" }).getByRole("button").all()) near(await h(chip), phone ? 26 : 28, "project chip height");
  assert.equal(await win.locator("[data-waiting-count], [data-waiting-decisions], [data-waiting-reports]").count(), 0, "the pair of count icons is gone");
  assert.match(await win.locator("[data-waiting-item]").first().locator("[data-waiting-time]").innerText(), /^due (19|20)m$/);
  assert.ok(await win.locator("[data-waiting-item]").first().locator("[data-waiting-time]").evaluate((e) => getComputedStyle(e).fontWeight >= 600), "due time is bold red");
  const longTitle = win.locator(`[data-waiting-item="${idOf(2)}"] > span > span`).first();
  assert.ok((await h(longTitle)) > 24 && (await h(longTitle)) < 45, "a long title wraps to two lines, not one and not cut");
  assert.ok(await win.locator("[data-waiting-item][data-unread]").count() >= 7, "unread dots before anything is opened");
  assert.equal(await win.locator("[data-waiting-hint]").evaluate((e) => getComputedStyle(e).display === "none"), phone, "keyboard hints only on a desktop");
  await shot("list");
  if (!phone) assert.equal(await win.locator("[data-waiting-item][aria-current='true']").getAttribute("data-waiting-item"), idOf(1), "first request is open on a desktop");
  const openRow = async (n) => {
    if (phone && await win.getByRole("button", { name: "Back to the list" }).isVisible().catch(() => false)) await win.getByRole("button", { name: "Back to the list" }).click();
    await win.locator(`[data-waiting-item="${idOf(n)}"]`).click();
    await waitFor("detail " + n, async () => (await win.locator("[data-waiting-detail]").getAttribute("data-waiting-detail")) === idOf(n));
  };
  const detail = win.locator("[data-waiting-detail]");

  // ---- one detail per kind
  for (const k of KINDS) {
    await openRow(k.n);
    assert.equal(await detail.locator("[data-card-title]").count(), 1, "title written once");
    assert.equal(await detail.locator("[data-card-title]").evaluate((e) => getComputedStyle(e).fontSize), "18px");
    assert.match(await detail.locator("[data-waiting-from]").innerText(), new RegExp(`^From the ${k.project} manager · `));
    assert.match(await win.locator("[data-waiting-position]").innerText(), new RegExp(`^${ORDER.indexOf(k.n) + 1} of 8$`));
    for (const icon of await win.locator("[data-waiting-bar] button svg").locator("xpath=..").all()) if (await icon.isVisible()) assert.ok((await h(icon)) <= 28, "bar buttons are small");
    near(await h(win.getByRole("button", { name: "Previous request" })), phone ? 22 : 24, "prev height");
    near(await h(win.locator("[data-waiting-bar]").getByRole("button", { name: "Open chat" })), phone ? 26 : 28, "Open chat height");
    if (k.kind !== "approval" && k.kind !== "question" && k.kind !== "rules_change") {
      near(await h(win.locator("[data-waiting-bar]").getByRole("button", { name: "Dismiss" })), phone ? 26 : 28, "Dismiss height");
      assert.equal(await win.locator("[data-waiting-bar]").getByRole("button", { name: "Dismiss" }).innerText().then((t) => t.trim() !== ""), !phone, "Dismiss has a label on a desktop and is an icon on a phone");
    } else assert.equal(await win.locator("[data-waiting-bar]").getByRole("button", { name: "Dismiss" }).count(), 0, "not dismissable");
    assert.equal(await win.getByRole("button", { name: "Back to the list" }).isVisible(), phone);
    if (k.tag === "decision") {
      const tiles = detail.locator("[data-question-option]");
      assert.ok((await tiles.count()) >= 1);
      for (const t of await tiles.all()) assert.ok((await h(t)) >= (phone ? 52 : 48) - 0.5, "tile is large");
      assert.equal(await detail.locator("[data-decision-reply]").getAttribute("placeholder"), "Or answer in your own words…");
      assert.equal(await detail.locator("[data-decision-attach]").count(), 1);
      assert.equal(await detail.locator("[data-decision-send]").count(), 1);
      near(await h(detail.locator("[data-decision-send]")), phone ? 22 : 24, "send button height");
      assert.equal(await detail.locator("[data-decision-send]").isDisabled(), true, "send waits for words");
    }
    if (k.tag === "approval") for (const label of ["Allow", "Deny"]) near(await h(detail.getByRole("button", { name: label, exact: true })), phone ? 26 : 28, label);
    if (k.tag === "question") assert.ok(await detail.locator("[data-card-question-form]").count());
    if (k.tag === "rules") for (const label of ["Approve rule", "Ask for changes", "Revert"]) near(await h(detail.getByRole("button", { name: label, exact: true })), phone ? 26 : 28, label);
    if (k.tag.startsWith("report")) {
      near(await h(detail.getByRole("button", { name: /^Mark as read/ })), phone ? 26 : 28, "Mark as read");
      assert.equal(await detail.locator("textarea").count(), 0, "the reply field appears only after Reply");
    }
    if (k.tag === "report-files") {
      assert.equal(await detail.locator("[data-card-file]").count(), 2);
      assert.equal(await detail.locator("[data-card-file-window]").count(), 0, "the unclear window icon is gone");
      for (const f of await detail.locator("[data-card-file]").all()) {
        near(await h(f.locator("[data-card-file-open]")), phone ? 26 : 28, "Open height");
        near(await h(f.locator("[data-card-file-download]")), phone ? 26 : 28, "Download height");
        assert.equal(await f.locator("[data-card-file-open]").innerText(), "Open");
      }
    }
    assert.equal(await win.evaluate((e) => e.scrollWidth <= e.clientWidth + 1, null).catch(() => true), true);
    assert.equal(await pg.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth), true, "no horizontal scroll");
    await shot(k.tag + "-" + k.n);
  }

  // ---- rules: Ask for changes opens the reply field and focuses it
  await openRow(6);
  await detail.getByRole("button", { name: "Ask for changes", exact: true }).click();
  await waitFor("reply field focused", async () => pg.evaluate(() => document.activeElement?.tagName === "TEXTAREA"));
  await shot("rules-ask-for-changes");

  // ---- report: Reply shows the field; Mark as read says so and offers a real Undo
  await openRow(8);
  await detail.getByRole("button", { name: /^Reply/ }).click();
  await detail.locator("textarea").waitFor();
  await shot("report-reply");
  await detail.getByRole("button", { name: "Cancel", exact: true }).click();
  await detail.getByRole("button", { name: /^Mark as read/ }).click();
  await waitFor("marked as read toast", async () => (await pg.locator("[data-waiting-toast]").innerText().catch(() => "")).includes("Marked as read"));
  assert.equal(await win.locator("[data-waiting-item]").count(), 7);
  await shot("toast-read");
  await pg.locator("[data-waiting-toast]").getByRole("button", { name: "Undo" }).click();
  await waitFor("Undo restores the report", async () => (await win.locator("[data-waiting-item]").count()) === 8);

  // ---- dismiss a report from the bar: the same, with Undo
  await openRow(7);
  await win.locator("[data-waiting-bar]").getByRole("button", { name: "Dismiss" }).click();
  await waitFor("report dismissed toast", async () => (await pg.locator("[data-waiting-toast]").innerText().catch(() => "")).includes("Marked as read"));
  await pg.locator("[data-waiting-toast]").getByRole("button", { name: "Undo" }).click();
  await waitFor("Undo restores the report", async () => (await win.locator("[data-waiting-item]").count()) === 8);

  // ---- answer: tile → moves to the next request, toast with Undo, nothing sent yet; Undo takes it back; then let it go out
  await openRow(1);
  const choose = (await detail.locator("[data-question-option]").count()) === 2;
  assert.ok(choose);
  const early = []; pg.on("request", (r) => { if (r.url().includes("/choose")) early.push(r.url()); });
  if (phone) await detail.locator('[data-question-option="0"]').click(); else await pg.keyboard.press("1");
  await waitFor("answered toast", async () => (await pg.locator("[data-waiting-toast]").innerText().catch(() => "")).includes("Answered “Merge now”"));
  assert.equal(await win.locator("[data-waiting-item]").count(), 7, "the answered request leaves the list at once");
  assert.equal(await win.locator("[data-waiting-detail]").getAttribute("data-waiting-detail"), idOf(2), "the next request is open");
  assert.equal(early.length, 0, "nothing is sent during the undo window");
  await shot("answered-toast");
  await pg.locator("[data-waiting-toast]").getByRole("button", { name: "Undo" }).click();
  await waitFor("Undo reopens the request", async () => (await win.locator("[data-waiting-detail]").getAttribute("data-waiting-detail")) === idOf(1));
  assert.equal(await win.locator("[data-waiting-item]").count(), 8);
  await pg.waitForTimeout(5600);
  assert.equal(early.length, 0, "an undone answer is never sent");
  const sent = pg.waitForResponse((r) => r.url().includes("/choose") && r.request().method() === "POST", { timeout: 15000 });
  await detail.locator('[data-question-option="0"]').click();
  assert.equal((await sent).status(), 200, "the answer goes out after the undo window");
  await waitFor("answered request gone", async () => (await win.locator(`[data-waiting-item="${idOf(1)}"]`).count()) === 0);

  // ---- keyboard on a desktop: ↓ ↑ move, E reads, nothing fires while typing
  if (!phone) {
    await openRow(2);
    await pg.keyboard.press("ArrowDown");
    assert.equal(await win.locator("[data-waiting-detail]").getAttribute("data-waiting-detail"), idOf(4));
    await pg.keyboard.press("k");
    assert.equal(await win.locator("[data-waiting-detail]").getAttribute("data-waiting-detail"), idOf(2));
    await detail.locator("[data-decision-reply]").click();
    await pg.keyboard.type("1 e r");
    assert.equal(await detail.locator("[data-decision-reply]").inputValue(), "1 e r", "keys type into a field");
    assert.equal(await win.locator("[data-waiting-detail]").getAttribute("data-waiting-detail"), idOf(2));
  }

  // ---- filters: project chip, Reports segment, nothing matching, reset
  if (phone && await win.getByRole("button", { name: "Back to the list" }).isVisible()) await win.getByRole("button", { name: "Back to the list" }).click();
  await win.getByRole("navigation", { name: "Project filters" }).getByRole("button", { name: /^beta/ }).click();
  assert.deepEqual(await win.locator("[data-waiting-item]").evaluateAll((els) => els.map((e) => e.getAttribute("data-waiting-item"))), [idOf(2), idOf(6)]);
  await win.getByRole("tab", { name: /^Reports/ }).click();
  assert.equal(await win.locator("[data-waiting-item]").count(), 0);
  await shot("filtered-empty");
  await win.getByRole("button", { name: "Show everything" }).first().click();
  await waitFor("everything back", async () => (await win.locator("[data-waiting-item]").count()) === 7);

  // ---- dismiss a decision: said, and no Undo is offered because the server cannot restore it
  await openRow(3);
  await win.locator("[data-waiting-bar]").getByRole("button", { name: "Dismiss" }).click();
  await waitFor("decision dismissed toast", async () => (await pg.locator("[data-waiting-toast]").innerText().catch(() => "")).includes("Dismissed"));
  assert.equal(await pg.locator("[data-waiting-toast]").getByRole("button", { name: "Undo" }).count(), 0, "no false Undo for a decision");
  assert.equal(await win.locator(`[data-waiting-item="${idOf(3)}"]`).count(), 0);

  // ---- empty
  sql("DELETE FROM assistant_cards");
  await pg.goto(base + "/waiting");
  await win.waitFor({ timeout: 45000 });
  await win.locator("[data-waiting-empty]").waitFor();
  assert.match(await win.locator("[data-waiting-empty]").innerText(), /You're all caught up/);
  assert.equal(await win.locator("[data-waiting-summary]").innerText(), "All caught up");
  await clearToasts();
  await shot("empty");
  await ctx.close();
}
assert.deepEqual(errors, []);
console.log("PASS waiting-window: desktop + phone, dark + light, every kind (decision, approval, question, rules, report, report with files), answer + Undo, dismiss + Undo, mark read + Undo, keys, filters, empty");
} finally {
  if (browser) await browser.close();
  try { server.kill(); } catch { /* gone */ }
}
