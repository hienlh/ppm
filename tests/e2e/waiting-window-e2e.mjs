// Windows scratch-server E2E for the Waiting on you inbox (ppm/306, redesigned in ppm/349).
// Desktop and 390px phone, light and dark, every kind of request, select-then-send answers (no Undo), empty list.
// No OS input, no live data, no live APIs: a scratch PPM_RS_HOME and a copy of the server binary.
// Usage: PORT=<odd> PLAYWRIGHT_MODULE=<index.mjs> CHROME=<chrome.exe> PPM_RS_BINARY=<exe> PPM_RS_WEB=<dist/web> node waiting-window-e2e.mjs <out dir>
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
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
// The held rules change the rules card names: the manager row holds this hash as pending, so a decision on it is accepted.
const RULES_HASH = "a1".repeat(32);
// A card file is two files in <home>/card-files: <id>.bin (the bytes) and <id>.json (the record the server reads).
const FILE_TEXT = "# Help-centre answers\n\nFictional sample content for the download check.\n";
const stage = (id, name) => {
  const dir = join(rsHome, "card-files"); mkdirSync(dir, { recursive: true });
  const bytes = Buffer.from(FILE_TEXT), sha256 = createHash("sha256").update(bytes).digest("hex");
  const meta = { id, name, size: bytes.length, kind: "other", mime: "text/markdown", sha256 };
  writeFileSync(join(dir, `${id}.bin`), bytes);
  writeFileSync(join(dir, `${id}.json`), JSON.stringify({ ...meta, projectPath: projects.studio, createdAt: new Date().toISOString() }));
  return meta;
};
const files = [stage("a".repeat(32), "help-centre-answers-full.md"), stage("b".repeat(32), "help-centre-answers-clean.md")];
// id order is the order they are drawn in: urgent, then the decisions oldest first, then the reports.
const KINDS = [
  { n: 1, kind: "urgent", project: "alpha", age: 5, title: "Merge ppm/298 into main?", body: "The branch is ready.\n\n- 3 files changed\n- Merges into `main`", pay: { options: [{ id: "merge", label: "Merge now", description: "Merge and start the release check." }, { id: "wait", label: "Wait for review", description: "Keep the branch open." }], rev: 1, expiresAt: () => Date.now() + 20 * MIN }, tag: "decision" },
  { n: 2, kind: "needs_decision", project: "beta", age: 240, title: "Which provider should we use for ID checks, given that both support the checks we need and only one has clear audit records?", body: "Both providers work:\n\n- **Harbor ID** — simple\n- **Cedar Verify** — configurable", pay: { options: [{ id: "harbor", label: "Harbor ID" }, { id: "cedar", label: "Cedar Verify" }], rev: 1 }, tag: "decision" },
  { n: 4, kind: "approval", project: "alpha", age: 180, title: "Install development build 8eb504d?", body: "", pay: { requestId: "scratch-request-1", deciding: { kind: "command", title: "Install development build", facts: [{ label: "Build", value: "8eb504d" }], text: "ppm install --build 8eb504d", complete: true } }, tag: "approval" },
  { n: 5, kind: "question", project: "studio", age: 120, title: "Which cover direction should we use?", body: "", pay: { questions: [{ id: "cover", header: "Cover", question: "Pick one, or describe what you would change.", options: [{ label: "Direction A" }, { label: "Direction B" }], allowsFreeText: true }] }, tag: "question" },
  { n: 9, kind: "question", project: "studio", age: 110, title: "Which platforms should the first release support?", body: "", pay: { questions: [{ id: "platforms", header: "Platforms", question: "Pick every platform the first release should support.", multiSelect: true, allowsFreeText: true, options: [{ label: "iOS", description: "iPhone and iPad" }, { label: "Android" }, { label: "Web", description: "Works in any browser" }, { label: "Desktop" }] }] }, tag: "question-multi" },
  { n: 10, kind: "question", project: "studio", age: 100, title: "Which launch week works best for the announcement?", body: "", pay: { questions: [{ id: "week", header: "Timing", question: "Pick the week.", options: [{ label: "Week 1", description: "Right after the release check" }, { label: "Week 2" }, { label: "Week 3", description: "After the holiday" }, { label: "Week 4" }], allowsFreeText: true }] }, tag: "question" },
  { n: 3, kind: "needs_decision", project: "alpha", age: 75, title: "Should the preview open in dark mode by default?", body: "Only the default changes.", pay: { does: "Tells the manager to go ahead.", rev: 1 }, tag: "decision" },
  { n: 6, kind: "rules_change", project: "beta", age: 60, title: "Add a rule: keep release notes short", body: "Applies to all future work in beta.", pay: { rulesHash: RULES_HASH, rulesComplete: true, changes: [{ op: "add", line: "Summarise user-visible changes first." }] }, tag: "rules" },
  { n: 7, kind: "done", project: "studio", age: 30, title: "Help-centre answers drafted: 37 of 39 ready", body: "- **20 answers** came straight from the product.\n\nThe full and the clean versions are attached.", pay: { files }, tag: "report-files" },
  { n: 8, kind: "failed", project: "alpha", age: 15, title: "Preview build did not finish", body: "A dependency was unavailable. Nothing was published.", pay: {}, tag: "report" },
];
// A reseed late in a combo uses fresh ids (ID_SHIFT), so a reply or answer still settling on the server for an earlier card of the same id cannot reach the new one.
let ID_SHIFT = 0;
const idOf = (n) => `00000000-0000-4000-8000-${String(n + ID_SHIFT).padStart(12, "0")}`;
function seed(only = KINDS) {
  sql("DELETE FROM assistant_cards");
  for (const k of only) {
    const at = Date.now() - k.age * MIN;
    const pay = Object.fromEntries(Object.entries(k.pay).map(([a, b]) => [a, typeof b === "function" ? b() : b]));
    sql(`INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,created_at,updated_at) VALUES('${idOf(k.n)}','${k.kind}','${esc(projects[k.project])}','${managers[k.project]}','${esc(k.title)}','${esc(k.body)}','${esc(JSON.stringify(pay))}','open',${at},${at})`);
  }
  sql(`UPDATE manager_chats SET rules_approved='- Keep answers short\n', rules_accepted='- Keep answers short\n', rules_proposed='- Keep answers short\n- Summarise user-visible changes first.\n', rules_pending_hash='${RULES_HASH}' WHERE project_key='${esc(projects.beta)}'`);
}
const waitFor = async (what, fn, ms = 45000) => {
  for (const until = Date.now() + ms; Date.now() < until;) { if (await fn()) return; await new Promise((r) => setTimeout(r, 150)); }
  assert.fail("Timed out: " + what);
};
const near = (actual, expected, what) => assert.ok(Math.abs(actual - expected) < 0.6, `${what}: ${actual} != ${expected}`);
const ORDER = [1, 2, 4, 5, 9, 10, 3, 6, 7, 8];
const TOTAL = ORDER.length;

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
  await waitFor("all rows", async () => (await win.locator("[data-waiting-item]").count()) === TOTAL);
  await waitFor("requested theme", async () => pg.locator("html").evaluate((e, t) => e.classList.contains("dark") === (t === "dark"), theme));
  const clearToasts = async () => { await pg.waitForTimeout(1200); for (const close of await pg.locator("[data-sonner-toast] [data-close-button]").all()) await close.click(); await pg.waitForTimeout(300); };
  await clearToasts();
  const shot = (suffix) => (phone ? pg : win).screenshot({ path: join(out, `${name}-${suffix}.png`) });
  const h = (loc) => loc.evaluate((e) => e.getBoundingClientRect().height);
  // WCAG contrast of an element's text against what is really behind it (every translucent layer composited).
  const contrast = (loc) => loc.evaluate((el) => {
    const parse = (c) => {
      let m = c.match(/^rgba?\(([^)]+)\)/);
      if (m) { const p = m[1].split(/[ ,/]+/).filter(Boolean).map(Number); return [p[0], p[1], p[2], p.length > 3 ? p[3] : 1]; }
      m = c.match(/^color\(srgb ([^)]+)\)/);
      if (m) { const p = m[1].split(/[ /]+/).filter(Boolean).map(Number); return [p[0] * 255, p[1] * 255, p[2] * 255, p.length > 3 ? p[3] : 1]; }
      return null;
    };
    const over = (top, bottom) => [0, 1, 2].map((i) => top[i] * top[3] + bottom[i] * (1 - top[3])).concat(1);
    const layers = [];
    for (let e = el; e; e = e.parentElement) {
      const bg = parse(getComputedStyle(e).backgroundColor);
      if (bg && bg[3] > 0) { layers.push(bg); if (bg[3] >= 1) break; }
    }
    const solid = getComputedStyle(document.documentElement).getPropertyValue("--bg-solid").trim().replace("#", "");
    let base = layers.length && layers[layers.length - 1][3] >= 1 ? layers.pop() : [0, 2, 4].map((i) => parseInt(solid.slice(i, i + 2), 16)).concat(1);
    while (layers.length) base = over(layers.pop(), base);
    const fg = parse(getComputedStyle(el).color);
    if (!fg || base.some((v) => Number.isNaN(v))) return null;
    const text = over(fg, base);
    const lum = (c) => { const [r, g, b] = c.slice(0, 3).map((v) => { const s = v / 255; return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4; }); return 0.2126 * r + 0.7152 * g + 0.0722 * b; };
    const [hi, lo] = [lum(text), lum(base)].sort((a, b) => b - a);
    return (hi + 0.05) / (lo + 0.05);
  });
  const audit = async (loc, what) => { const c = await contrast(loc); assert.ok(c !== null && c >= 4.5, `${what}: contrast ${c === null ? "unreadable" : c.toFixed(2)} is under 4.5:1 (${name})`); };

  // ---- list: groups, order, header, filters, row anatomy
  assert.deepEqual(await win.locator("[data-waiting-group] h3").allInnerTexts().then((a) => a.map((t) => t.replace(/\d+$/, "").trim().toLowerCase())), ["urgent", "needs your answer", "to read"]);
  assert.deepEqual(await win.locator("[data-waiting-item]").evaluateAll((els) => els.map((e) => e.getAttribute("data-waiting-item"))), ORDER.map(idOf));
  assert.equal(await win.locator("[data-waiting-summary]").innerText(), `${TOTAL - 2} need an answer · 2 to read`);
  assert.equal(await win.getByRole("tablist", { name: "Kind filters" }).innerText().then((t) => t.replace(/\s+/g, "")), `All${TOTAL}Needsanswer${TOTAL - 2}Reports2`);
  for (const tab of await win.getByRole("tab").all()) near(await h(tab), phone ? 26 : 28, "segment height");
  for (const chip of await win.getByRole("navigation", { name: "Project filters" }).getByRole("button").all()) near(await h(chip), phone ? 26 : 28, "project chip height");
  assert.equal(await win.locator("[data-waiting-count], [data-waiting-decisions], [data-waiting-reports]").count(), 0, "the pair of count icons is gone");
  assert.match(await win.locator("[data-waiting-item]").first().locator("[data-waiting-time]").innerText(), /^due (19|20)m$/);
  assert.ok(await win.locator("[data-waiting-item]").first().locator("[data-waiting-time]").evaluate((e) => getComputedStyle(e).fontWeight >= 600), "due time is bold red");
  const longTitle = win.locator(`[data-waiting-item="${idOf(2)}"] > span > span`).first();
  assert.ok((await h(longTitle)) > 24 && (await h(longTitle)) < 45, "a long title wraps to two lines, not one and not cut");
  assert.ok(await win.locator("[data-waiting-item][data-unread]").count() >= TOTAL - 1, "unread dots before anything is opened");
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
    // scroll the request that is open to its bottom first: the next one must still open at its top
    await detail.locator("[data-waiting-scroll]").evaluate((e) => { e.scrollTop = e.scrollHeight; }).catch(() => {});
    await openRow(k.n);
    assert.equal(await detail.locator("[data-waiting-scroll]").evaluate((e) => e.scrollTop), 0, "opens at the top");
    assert.ok(await detail.locator("[data-card-title]").evaluate((t) => { const s = t.closest("[data-waiting-scroll]").getBoundingClientRect(); return t.getBoundingClientRect().top >= s.top - 0.5; }), "the title is not cut off at the top");
    assert.equal(await win.getByRole("button", { name: "Open chat", exact: true }).count(), 1, "exactly one Open chat in the window");
    assert.equal(await win.locator("[data-waiting-bar]").getByRole("button", { name: "Open chat", exact: true }).count(), 1, "and it is the top bar's");
    assert.equal(await detail.getByRole("button", { name: /Open chat/ }).count(), 0, "none under the reply area");
    assert.equal(await detail.locator("[data-card-title]").count(), 1, "title written once");
    assert.equal(await detail.locator("[data-card-title]").evaluate((e) => getComputedStyle(e).fontSize), "18px");
    assert.match(await detail.locator("[data-waiting-from]").innerText(), new RegExp(`^From the ${k.project} manager · `));
    assert.match(await win.locator("[data-waiting-position]").innerText(), new RegExp(`^${ORDER.indexOf(k.n) + 1} of ${TOTAL}$`));
    for (const icon of await win.locator("[data-waiting-bar] button svg").locator("xpath=..").all()) if (await icon.isVisible()) assert.ok((await h(icon)) <= 28, "bar buttons are small");
    near(await h(win.getByRole("button", { name: "Previous request" })), phone ? 22 : 24, "prev height");
    // icon-only on a phone, so the small icon button's 22px; a 28px text button on a desktop
    near(await h(win.locator("[data-waiting-bar]").getByRole("button", { name: "Open chat" })), phone ? 22 : 28, "Open chat height");
    // Dismiss is in the top bar for every kind: a text button on a desktop, an icon with a name on a phone;
    // the server only lets decisions and reports be dismissed, so for the others it is shown but off
    const dismiss = win.locator("[data-waiting-bar]").getByRole("button", { name: "Dismiss", exact: true });
    assert.equal(await dismiss.count(), 1, "Dismiss is shown");
    assert.equal(await dismiss.isVisible(), true);
    near(await h(dismiss), phone ? 22 : 28, "Dismiss height");
    assert.equal(await dismiss.innerText().then((t) => t.trim() !== ""), !phone, "Dismiss has a label on a desktop and is an icon on a phone");
    assert.equal(await dismiss.isDisabled(), ["approval", "question", "rules_change"].includes(k.kind), "Dismiss is on exactly where the server allows it");
    assert.equal(await win.getByRole("button", { name: "Back to the list" }).isVisible(), phone);
    if (k.tag === "decision") {
      const tiles = detail.locator("[data-question-option]");
      assert.ok((await tiles.count()) >= 1);
      for (const t of await tiles.all()) assert.ok((await h(t)) >= 32, "tile is as tall as its words, and no shorter than a text button");
      assert.equal(await detail.locator("[data-decision-reply]").getAttribute("placeholder"), "Or answer in your own words…");
      assert.equal(await detail.locator("[data-decision-attach]").count(), 1);
      assert.equal(await detail.locator("[data-decision-send]").count(), 1);
      near(await h(detail.locator("[data-decision-send]")), phone ? 22 : 24, "send button height");
      assert.equal(await detail.locator("[data-decision-send]").isDisabled(), true, "send waits for words");
    }
    if (k.tag === "approval") for (const label of ["Allow", "Deny"]) near(await h(detail.getByRole("button", { name: new RegExp(`^${label}`) })), phone ? 26 : 28, label);
    if (k.tag.startsWith("question")) {
      // the new pinned reply area, not the chat's old form
      assert.ok(await detail.locator("[data-card-question-form]").count());
      assert.doesNotMatch(await detail.innerText(), /Skip|Submit|AI has a question|press O to type|Enter submit|options ·/);
      const tiles = detail.locator("[data-question-option]");
      assert.equal(await tiles.count(), k.pay.questions[0].options.length);
      for (const t of await tiles.all()) assert.ok((await h(t)) >= 32, "tile is as tall as its words, and no shorter than a text button");
      assert.equal(await detail.locator("[data-decision-reply]").getAttribute("placeholder"), "Or answer in your own words…");
      assert.equal(await detail.locator("[data-decision-attach]").count(), 0, "a question's answer is words: no paperclip");
      assert.equal(await detail.locator("[data-waiting-question-send]").count(), k.tag === "question-multi" ? 1 : 0, "one send only where choices are ticked first");
      if (k.tag === "question-multi") near(await h(detail.locator("[data-waiting-question-send]")), phone ? 26 : 28, "Send answer height");
    }
    if (k.tag === "rules") for (const label of ["Approve change", "Ask for changes", "Revert"]) near(await h(detail.getByRole("button", { name: label, exact: true })), phone ? 26 : 28, label);
    if (k.tag.startsWith("report")) {
      near(await h(detail.getByRole("button", { name: /^Mark as read/ })), phone ? 26 : 28, "Mark as read");
      assert.equal(await detail.locator("textarea").count(), 0, "the reply field appears only after Reply");
    }
    if (k.tag === "report-files") {
      assert.equal(await detail.locator("[data-card-file]").count(), 2);
      assert.equal(await detail.locator("[data-card-file-window]").count(), 0, "the unclear window icon is gone");
      for (const f of await detail.locator("[data-card-file]").all()) {
        near(await h(f.locator("[data-card-file-open]")), phone ? 26 : 28, "Open height");
        near(await h(f.locator("[data-card-file-download]")), phone ? 22 : 28, "Download height (an icon on a phone)");
        assert.equal(await f.locator("[data-card-file-open]").innerText(), "Open");
      }
      // Download hands over the file's exact bytes
      const first = detail.locator("[data-card-file]").first();
      const download = pg.waitForEvent("download", { timeout: 15000 });
      await first.locator("[data-card-file-download]").click();
      const saved = await download;
      assert.equal(saved.suggestedFilename(), "help-centre-answers-full.md");
      const { readFile } = await import("node:fs/promises");
      assert.equal(await readFile(await saved.path(), "utf8"), FILE_TEXT, "Download gives the file's bytes");
    }
    // text contrast (4.5:1): the kind label and every enabled primary button
    await audit(detail.locator("[data-card-kind-label]").first(), `${k.tag} kind label`);
    for (const label of { approval: ["Allow"], rules: ["Approve change"], report: ["Mark as read"], "report-files": ["Mark as read"] }[k.tag] ?? []) {
      const primary = detail.getByRole("button", { name: new RegExp(`^${label}`) });
      await audit(primary, `${label} button`);
      // the key cap inside a filled button reads as well as the button's own label (an outline in the label's colour, on the fill)
      if (!phone) await audit(primary.locator("kbd"), `${label} key chip`);
    }
    // every action has its key cap beside its label on a desktop, none on a phone: approve/allow A, decline/deny/reject D, ask for changes C, read E, reply R
    const CAPS = { approval: ["A", "D"], rules: ["A", "C", "D"], report: ["E", "R"], "report-files": ["E", "R"] }[k.tag];
    if (CAPS) {
      const caps = detail.locator("[data-waiting-act] kbd");
      assert.equal(await caps.count(), CAPS.length, `${k.tag}: one key cap per action`);
      assert.deepEqual(await caps.evaluateAll((els) => els.map((e) => e.textContent)), CAPS);
      for (const cap of await caps.all()) assert.equal(await cap.isVisible(), !phone, `${k.tag}: key caps show on a desktop only`);
    }
    for (const cap of await win.locator("[data-waiting-bar] kbd").all()) assert.equal(await cap.isVisible(), !phone, "bar key caps: desktop only");
    assert.deepEqual(await win.locator("[data-waiting-bar] kbd").evaluateAll((els) => els.map((e) => e.textContent)), ["O", "X"], "Open chat is O, Dismiss is X");
    assert.equal(await win.evaluate((e) => e.scrollWidth <= e.clientWidth + 1, null).catch(() => true), true);
    assert.equal(await pg.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth), true, "no horizontal scroll");
    await shot(k.tag + "-" + k.n);
    if (k.tag === "report-files") {
      // Open is a read-only viewer tab fed by the card-id routes alone: no file door, no /open, only GETs
      const asked = [];
      const record = (r) => asked.push(`${r.method()} ${new URL(r.url()).pathname}`);
      pg.on("request", record);
      await detail.locator("[data-card-file]").first().locator("[data-card-file-open]").click();
      const viewer = pg.locator(`[data-card-file-viewer="${files[0].id}"]`);
      await viewer.waitFor({ timeout: 20000 });
      await waitFor("the viewer shows the file", async () => (await viewer.locator("[data-card-file-viewer-body]").innerText()).includes("Fictional sample content"));
      assert.match(await viewer.locator("h1").first().innerText(), /help-centre-answers-full\.md/);
      assert.equal(await viewer.locator("[data-card-file-viewer-body] h1").first().innerText(), "Help-centre answers", "Markdown is rendered from the route's bytes");
      assert.match(await viewer.innerText(), /read only/);
  
    pg.off("request", record);
      const cardAsked = asked.filter((a) => a.includes("/api/card-files/"));
      assert.ok(cardAsked.length >= 2, "the viewer asked the card-file routes: " + asked.join(", "));
      assert.ok(cardAsked.every((a) => a.startsWith("GET ")), "only reads: " + cardAsked.join(", "));
      assert.ok(!asked.some((a) => a.includes("/api/fs/") || a.endsWith("/open")), "no file door, no /open: " + asked.join(", "));
      assert.equal(await pg.locator("[data-sonner-toast]", { hasText: /no longer kept|could not be opened|denied/i }).count(), 0, "Open shows no error");
      await pg.screenshot({ path: join(out, `${name}-report-files-viewer.png`) }); // the whole page: the viewer tab and the inbox window over it
      // Download from the viewer still hands over the exact bytes
      // (the viewer tab sits behind the floating inbox window, so the link is read and fetched rather than clicked through it)
      const downloadHref = await viewer.locator("[data-card-file-viewer-download]").getAttribute("href");
      const fetched = await pg.evaluate(async (href) => { const r = await fetch(href); return { status: r.status, disposition: r.headers.get("content-disposition"), text: await r.text() }; }, downloadHref);
      assert.equal(fetched.status, 200);
      assert.match(fetched.disposition ?? "", /^attachment/, "the viewer's Download is answered as an attachment");
      assert.equal(fetched.text, FILE_TEXT, "the viewer's Download gives the file's bytes");
      // the file door still refuses a path under the PPM folder, and an unknown id (or a path as an id) is refused by the card route
      const door = await call("GET", "/api/fs/read?path=" + encodeURIComponent(join(rsHome, "card-files", files[0].id + ".bin")));
      assert.ok(door[0] >= 400, "/api/fs/read of a card-file path stays refused: " + door[0]);
      for (const bad of ["c".repeat(32), "..%2Fppm-rs.db", "%2e%2e%2f%2e%2e%2fppm-rs.db", "A".repeat(32)]) {
        const refused = await call("GET", `/api/card-files/${bad}/info`);
        assert.ok(refused[0] >= 400, `an unregistered or malformed id is refused (${bad}): ${refused[0]}`);
      }
      await pg.waitForTimeout(300);
      await pg.goto(base + "/waiting");
      await win.waitFor({ timeout: 45000 });
      await waitFor("all rows again", async () => (await win.locator("[data-waiting-item]").count()) === TOTAL);
      await clearToasts();
    }
  }

  // ---- rules: Ask for changes opens the reply field and focuses it
  await openRow(6);
  await detail.getByRole("button", { name: /^Ask for changes/ }).click();
  await waitFor("reply field focused", async () => pg.evaluate(() => document.activeElement?.tagName === "TEXTAREA"));
  await shot("rules-ask-for-changes");

  // ---- report: Reply shows the field; Mark as read says so, with nothing to undo
  await openRow(8);
  await detail.getByRole("button", { name: /^Reply/ }).click();
  await detail.locator("textarea").waitFor();
  await shot("report-reply");
  await detail.getByRole("button", { name: "Cancel", exact: true }).click();
  await detail.getByRole("button", { name: /^Mark as read/ }).click();
  await waitFor("marked as read toast", async () => (await pg.locator("[data-waiting-toast]").innerText().catch(() => "")).includes("Marked as read"));
  assert.equal(await win.locator("[data-waiting-item]").count(), TOTAL - 1);
  await shot("toast-read");
  assert.equal(await pg.locator("[data-waiting-toast]").getByRole("button", { name: "Undo" }).count(), 0, "marking a report read offers no Undo");
  await pg.waitForTimeout(1500); // let the window's own refresh for the dismissal land before the card is brought back behind its back
  assert.equal((await call("POST", `/api/assistant/cards/${idOf(8)}/restore`))[0], 200, "the report is brought back for the steps below");
  await waitFor("the report is back", async () => (await win.locator("[data-waiting-item]").count()) === TOTAL);
  await pg.waitForTimeout(1200);
  // ---- dismiss a report from the bar: the same
  await openRow(7);
  await win.locator("[data-waiting-bar]").getByRole("button", { name: "Dismiss" }).click();
  await waitFor("report dismissed toast", async () => (await pg.locator("[data-waiting-toast]").innerText().catch(() => "")).includes("Marked as read"));
  assert.equal(await pg.locator("[data-waiting-toast]").getByRole("button", { name: "Undo" }).count(), 0, "dismissing a report offers no Undo");
  await pg.waitForTimeout(1500); // let the window's own refresh for the dismissal land before the card is brought back behind its back
  assert.equal((await call("POST", `/api/assistant/cards/${idOf(7)}/restore`))[0], 200);
  await waitFor("the report is back", async () => (await win.locator("[data-waiting-item]").count()) === TOTAL);
  await pg.waitForTimeout(1200);
  // ---- answer: a tile (or its digit) only selects; Send (or Enter) sends at once; the request leaves and the next one opens, with no Undo
  await openRow(1);
  const choose = (await detail.locator("[data-question-option]").count()) === 2;
  assert.ok(choose);
  const early = []; pg.on("request", (r) => { if (r.url().includes("/choose")) early.push(r.url()); });
  if (phone) await detail.locator('[data-question-option="0"]').click(); else await pg.keyboard.press("1");
  await waitFor("the choice is selected", async () => (await win.locator("[data-key-selected]").count()) === 1);
  await pg.waitForTimeout(600);
  assert.equal(early.length, 0, "a press or a digit only selects");
  assert.equal(await win.locator("[data-waiting-item]").count(), TOTAL, "the request is still there: " + (await win.locator("[data-waiting-item]").evaluateAll((els) => els.map((e) => e.getAttribute("data-waiting-item").slice(-3)))).join(","));
  const sendSelected = detail.locator("[data-waiting-act='send-selected']");
  near(await h(sendSelected), phone ? 26 : 28, "Send is a text button");
  await audit(sendSelected, "Send selected");
  await shot("answer-selected");
  const sent = pg.waitForResponse((r) => r.url().includes("/choose") && r.request().method() === "POST", { timeout: 15000 });
  if (phone) await sendSelected.click(); else await pg.keyboard.press("Enter");
  assert.equal((await sent).status(), 200, "Send (or Enter) sends it");
  await waitFor("answered toast", async () => (await pg.locator("[data-waiting-toast]").innerText().catch(() => "")).includes("Answered “Merge now”"));
  await waitFor("answered request gone", async () => (await win.locator(`[data-waiting-item="${idOf(1)}"]`).count()) === 0);
  assert.equal(await win.locator("[data-waiting-item]").count(), TOTAL - 1, "the answered request left the list");
  assert.equal(await win.locator("[data-waiting-detail]").getAttribute("data-waiting-detail"), idOf(2), "the next request is open");
  assert.equal(await pg.locator("[data-waiting-toast]").getByRole("button", { name: "Undo" }).count(), 0, "nothing to undo");
  assert.doesNotMatch(await pg.locator("[data-waiting-toast]").innerText(), /sending in/);
  await shot("answered-toast");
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
  await waitFor("everything back", async () => (await win.locator("[data-waiting-item]").count()) === TOTAL - 1);

  // ---- sort: Priority (groups) by default; Newest/Oldest first are one flat list with no group headings, remembered on this device,
  //      and the keys walk the order drawn
  {
    const order = () => win.locator("[data-waiting-item]").evaluateAll((els) => els.map((e) => e.getAttribute("data-waiting-item")));
    const sortBox = win.locator("[data-waiting-sort]");
    const PRIORITY = [2, 4, 5, 9, 10, 3, 6, 7, 8].map(idOf);
    const NEWEST = [8, 7, 6, 3, 10, 9, 5, 4, 2].map(idOf);
    assert.equal(await sortBox.inputValue(), "priority", "Priority is the default");
    assert.deepEqual(await sortBox.locator("option").allInnerTexts(), ["Priority", "Newest first", "Oldest first"]);
    near(await h(sortBox), phone ? 26 : 28, "sort control height");
    await audit(sortBox, "sort control text");
    assert.deepEqual(await order(), PRIORITY);
    assert.equal(await win.locator("[data-waiting-group]").count(), 2, "Priority keeps its groups");
    await sortBox.selectOption("newest");
    assert.deepEqual(await order(), NEWEST, "Newest first");
    assert.equal(await win.locator("[data-waiting-group]").count(), 1, "a time sort is one flat list");
    assert.equal(await win.locator("[data-waiting-list] h3").count(), 0, "with no group heading");
    for (const row of await win.locator("[data-waiting-item]").all()) assert.ok(await row.locator("svg").count() > 0, "each row keeps its kind tile");
    await shot("sort-newest");
    await sortBox.selectOption("oldest");
    assert.deepEqual(await order(), [...NEWEST].reverse(), "Oldest first");
    await shot("sort-oldest");
    if (!phone) {
      await openRow(2);
      await pg.keyboard.press("k");
      assert.equal(await win.locator("[data-waiting-detail]").getAttribute("data-waiting-detail"), idOf(2), "k at the top of the list stays put");
      await pg.keyboard.press("j");
      assert.equal(await win.locator("[data-waiting-detail]").getAttribute("data-waiting-detail"), idOf(4), "j goes to the next one in the order drawn (oldest first)");
    }
    // remembered per device: a reload keeps the choice
    await pg.goto(base + "/waiting");
    await win.waitFor({ timeout: 45000 });
    await waitFor("rows after reload", async () => (await win.locator("[data-waiting-item]").count()) === TOTAL - 1);
    assert.equal(await sortBox.inputValue(), "oldest", "the choice survives a reload");
    assert.deepEqual(await order(), [...NEWEST].reverse());
    await sortBox.selectOption("priority");
    assert.deepEqual(await order(), PRIORITY, "back to Priority");
    assert.equal(await win.locator("[data-waiting-group]").count(), 2);
    await clearToasts();
  }

  // ---- dismiss a decision: said, and no Undo is offered because the server cannot restore it
  await openRow(3);
  await win.locator("[data-waiting-bar]").getByRole("button", { name: "Dismiss" }).click();
  await waitFor("decision dismissed toast", async () => (await pg.locator("[data-waiting-toast]").innerText().catch(() => "")).includes("Dismissed"));
  assert.equal(await pg.locator("[data-waiting-toast]").getByRole("button", { name: "Undo" }).count(), 0, "no false Undo for a decision");
  assert.equal(await win.locator(`[data-waiting-item="${idOf(3)}"]`).count(), 0);

  // ---- a question's single choice selects first too: Send sends it, and nothing is held
  const answers = []; pg.on("request", (r) => { if (r.url().includes("/answer") && r.method() === "POST") answers.push(r.postDataJSON()); });
  await openRow(10);
  await detail.locator('[data-question-option="0"]').click();
  await pg.waitForTimeout(600);
  assert.equal(answers.length, 0, "a press on a choice sends nothing");
  assert.equal(await win.locator(`[data-waiting-item="${idOf(10)}"]`).count(), 1, "and the question stays");
  await shot("question-selected");
  await detail.locator("[data-waiting-act='send-selected']").click();
  await waitFor("the answer is sent", async () => answers.length === 1);
  assert.deepEqual(answers[0].answersById, { week: ["Week 1"] });
  assert.equal(await pg.locator("[data-waiting-toast]").getByRole("button", { name: "Undo" }).count(), 0, "nothing to undo");
  // ---- multi-select: ticks show as checks with a count; Send answer sends every ticked option once, by question id
  await openRow(9);
  const send = detail.locator("[data-waiting-question-send]");
  assert.equal(await send.isDisabled(), true, "nothing to send yet");
  assert.equal(await detail.locator("[data-waiting-question-count]").innerText(), "0 selected");
  if (!phone) {
    // the chord does nothing while nothing is ticked (the toast of the answer just sent has to be gone first: it lasts five seconds)
    await waitFor("the earlier toast is gone", async () => (await pg.locator("[data-waiting-toast]").count()) === 0, 9000);
    await pg.keyboard.press("Control+Enter");
    await pg.waitForTimeout(300);
    assert.equal(answers.length, 1, "Ctrl+Enter with nothing ticked sends nothing more");
    assert.equal(await pg.locator("[data-waiting-toast]").count(), 0, "and says nothing");
  }
  await detail.locator('[data-question-option="0"]').click();
  await detail.locator('[data-question-option="2"]').click();
  await detail.locator('[data-question-option="3"]').click();
  await detail.locator('[data-question-option="3"]').click();
  assert.deepEqual(await detail.locator("[data-question-option]").evaluateAll((els) => els.map((e) => e.getAttribute("aria-pressed"))), ["true", "false", "true", "false"], "tiles toggle");
  assert.deepEqual(await detail.locator("[data-tile-check]").evaluateAll((els) => els.map((e) => e.getAttribute("data-tile-check"))), ["on", "off", "on", "off"], "ticked tiles show a check");
  assert.equal(await detail.locator("[data-waiting-question-count]").innerText(), "2 selected");
  assert.equal(answers.length, 1, "ticking sends nothing more");
  assert.equal(await send.isDisabled(), false);
  await shot("question-multi-ticked");
  await audit(send, "Send answer button");
  // the chord is on the button's cap and in the list's hint line on a desktop, and neither shows on a phone
  const sendCap = send.locator("kbd");
  assert.match(await sendCap.textContent(), /^(Ctrl|⌘)\+↵$/, "Send answer carries its chord");
  assert.equal(await sendCap.isVisible(), !phone, "the Send answer cap shows on a desktop only");
  if (!phone) {
    await audit(sendCap, "Send answer key cap");
    assert.match(await win.locator("[data-waiting-hint]").innerText(), /(Ctrl|⌘)\s*↵\s*send answers/i, "the hint line names the chord");
    await pg.keyboard.press("Control+Enter");
  } else await send.click();
  await waitFor("answer sent", async () => answers.length === 2);
  assert.deepEqual(answers[1].answersById, { platforms: ["iOS", "Web"] });
  assert.equal(await pg.locator("[data-waiting-toast]").getByRole("button", { name: "Undo" }).count(), 0, "nothing to undo");

  // ---- keyboard focus is visible on every kind of control (a ring from the ring token)
  await openRow(2);
  const ring = () => pg.evaluate(() => { const s = getComputedStyle(document.activeElement); return { label: document.activeElement.getAttribute("aria-label") || document.activeElement.textContent.trim().slice(0, 24), ring: (s.outlineStyle !== "none" && parseFloat(s.outlineWidth) >= 2) || (s.boxShadow !== "none" && /rgb|color\(/.test(s.boxShadow)) }; });
  await win.getByRole("button", { name: "Next request" }).focus();
  const seen = [];
  for (let i = 0; i < 4; i++) { await pg.keyboard.press("Tab"); seen.push(await ring()); }
  for (const r of seen) assert.equal(r.ring, true, `focus ring on "${r.label}" (${name})`);
  assert.ok(seen.some((r) => r.label === "Open chat"), "Tab reaches Open chat");
  await shot("keyboard-focus");

  const toastText = async () => (await pg.locator("[data-waiting-toast]").innerText().catch(() => ""));
  // ---- action keys press the same buttons a pointer does (A approve, D decline, C changes, X dismiss), never while typing
  await openRow(4);
  // the seeded approval mirrors a real request (a request id and its session), so the server accepts the answer
  let sentKey = pg.waitForResponse((r) => r.url().endsWith("/answer") && r.request().method() === "POST", { timeout: 15000 });
  await pg.keyboard.press("a"); // A only selects Allow; Enter sends it
  await pg.keyboard.press("Enter");
  const allowed = await sentKey;
  assert.equal(allowed.request().postDataJSON().decision, "allow", "A allows the approval");
  assert.equal(allowed.status(), 200, "the server accepts the approval's answer: " + await allowed.text());
  assert.equal((await allowed.json()).ok, true);
  await openRow(6);
  await pg.keyboard.press("c");
  assert.equal(await pg.evaluate(() => document.activeElement?.tagName), "TEXTAREA", "C opens the reply field");
  await pg.keyboard.type("a d x c");
  assert.equal(await detail.locator("[data-card-reply-bar] textarea").inputValue(), "a d x c", "letters type into a field");
  await pg.keyboard.press("Escape");
  await openRow(7);
  await pg.keyboard.press("x");
  await waitFor("X dismissed the report", async () => (await toastText()).includes("Marked as read"));
  await shot("action-keys-done");

  // ---- every reply field: Enter sends, Shift+Enter is a new line, an empty Enter does nothing, Esc leaves the field and keeps the draft,
  //      the keys work again afterwards, and a key hint shows beside the field on a desktop (never on a phone)
  const replyRequests = []; pg.on("request", (r) => { if (r.url().includes("/reply") && r.method() === "POST") replyRequests.push(r.postDataJSON()); });
  const FIELD_KINDS = [
    // First: the rules card is not touched yet. Once a reply has started a manager turn on its project (beta), that manager may propose its rules again, which replaces this card.
    { name: "rules ask for changes", n: 6, open: async () => { await detail.getByRole("button", { name: /^Ask for changes/ }).click(); }, field: "[data-card-reply-bar] textarea", sent: async (before) => { await waitFor("rules reply sent", async () => replyRequests.length === before + 1); assert.equal(replyRequests.at(-1).text.trim(), "hello world"); } },
    { name: "decision", n: 2, open: async () => {}, field: "[data-decision-reply]", sent: async (before) => { await waitFor("decision reply sent", async () => replyRequests.length === before + 1); assert.equal(replyRequests.at(-1).text.trim(), "hello world"); } },
    { name: "question", n: 5, open: async () => {}, field: "[data-decision-reply]", sent: async () => { await waitFor("question answer sent", async () => answers.some((a) => a.answersById?.cover?.[0] === "hello world")); } },
    { name: "report reply", n: 8, open: async () => { await detail.getByRole("button", { name: /^Reply/ }).click(); }, field: "[data-decision-reply]", sent: async (before) => { await waitFor("report reply sent", async () => replyRequests.length === before + 1); assert.equal(replyRequests.at(-1).text.trim(), "hello world"); } },
  ];
  for (const f of FIELD_KINDS) {
    console.log("field kind", f.name, "rows:", (await win.locator("[data-waiting-item]").evaluateAll((els) => els.map((e) => e.getAttribute("data-waiting-item").slice(-3)))).join(","), "requests so far:", replyRequests.length, "answers:", answers.length, "| card 6:", sql(`SELECT status || ' ' || coalesce(answer_json,'') FROM assistant_cards WHERE id='${idOf(6)}'`), "| other cards:", sql(`SELECT group_concat(kind || ':' || status || ':' || title, ' / ') FROM assistant_cards WHERE id NOT LIKE '00000000-%'`));
    await openRow(f.n);
    await f.open();
    const field = detail.locator(f.field);
    await field.waitFor();
    await field.click();
    await field.fill(""); // an earlier step may have left a draft in the decision's field
    const hint = detail.locator("[data-waiting-field-hint]");
    assert.equal(await hint.count(), 1, `${f.name}: the hint is there`);
    assert.equal(await hint.isVisible(), !phone, `${f.name}: the key hint shows on a desktop only`);
    if (!phone) assert.equal(await hint.textContent().then((s) => s.replace(/\s+/g, " ").trim()), "Enter send · Shift+Enter new line · Esc back");
    const before = replyRequests.length, toastBefore = await toastText();
    await pg.keyboard.press("Enter");
    assert.equal(await field.inputValue(), "", `${f.name}: an empty Enter adds nothing`);
    assert.equal(replyRequests.length, before, `${f.name}: an empty Enter sends nothing`);
    await pg.keyboard.type("hello world");
    await pg.keyboard.press("Shift+Enter");
    assert.equal(await field.inputValue(), "hello world\n", `${f.name}: Shift+Enter is a new line`);
    assert.equal(replyRequests.length, before, `${f.name}: Shift+Enter sends nothing`);
    assert.equal(await toastText(), toastBefore, `${f.name}: nor says anything`);
    await pg.keyboard.press("Escape");
    assert.equal(await pg.evaluate(() => document.activeElement?.hasAttribute("data-waiting-window")), true, `${f.name}: Esc gives the focus back to the inbox`);
    assert.equal(await field.inputValue(), "hello world\n", `${f.name}: the draft is kept`);
    assert.equal(await hint.isVisible(), false, `${f.name}: the hint goes with the focus`);
    await pg.keyboard.press("r");
    assert.equal(await pg.evaluate(() => document.activeElement?.tagName), "TEXTAREA", `${f.name}: R is back in the field`);
    if (f.name === "decision") {
      // the decision's draft lives in a store, so it survives moving away and back (the others reset with their card)
      await pg.keyboard.press("Escape");
      const position = await win.locator("[data-waiting-position]").innerText();
      await pg.keyboard.press("ArrowDown");
      assert.notEqual(await win.locator("[data-waiting-position]").innerText(), position, "the list keys work after Esc");
      await pg.keyboard.press("ArrowUp");
      assert.equal(await win.locator("[data-waiting-position]").innerText(), position);
      await pg.keyboard.press("r");
      assert.equal(await field.inputValue(), "hello world\n", "the draft is still there after moving away and back");
    }
    await pg.keyboard.press("Enter");
    await f.sent(before);
  }
  await shot("reply-keys-done");

  // ---- D rejects and A approves a rules change the server really holds: both are accepted (HTTP 200) and close the card.
  //      Each starts from a fresh seed, because answering a request uses it up.
  for (const [letter, action] of [["d", "revert"], ["a", "approve"]]) {
    ID_SHIFT += 100; seed();
    await pg.goto(base + "/waiting");
    await win.waitFor({ timeout: 45000 });
    // only the rules card matters here (an earlier reply on another card can still be settling on the server)
    await waitFor("the rules card after the reseed", async () => (await win.locator(`[data-waiting-item="${idOf(6)}"]`).count()) === 1);
    await openRow(6);
    const decided = pg.waitForResponse((r) => r.url().includes("/rules/decision") && r.request().method() === "POST", { timeout: 15000 });
    await pg.keyboard.press(letter);
    await pg.keyboard.press("Enter");
    const response = await decided;
    assert.equal(response.request().postDataJSON().action, action, `${letter.toUpperCase()} then Enter sends ${action}`);
    assert.equal(response.status(), 200, `the server accepts the rules decision (it holds that change, by its hash): ` + await response.text());
    await waitFor("the decided rules card leaves the list", async () => (await win.locator(`[data-waiting-item="${idOf(6)}"]`).count()) === 0);
  }

  // ---- the rules-matrix harness's own way in (tests/e2e/fixtures/rules-matrix-web.mjs webDecide): the card by its data attributes and the button by its
  //      EXACT accessible name ("Approve change" / "Revert"), the POST whose URL contains /decision, and the card leaving the page. The key cap beside the
  //      label must not become part of the name, on a desktop or a phone.
  for (const [button, action] of [["Revert", "revert"], ["Approve change", "approve"]]) {
    ID_SHIFT += 100; seed();
    await pg.goto(base + "/waiting");
    await win.waitFor({ timeout: 45000 });
    await waitFor("the rules card after the reseed", async () => (await win.locator(`[data-waiting-item="${idOf(6)}"]`).count()) === 1);
    await openRow(6);
    const target = pg.locator('[data-assistant-card="rules_change"][data-card-status="open"]:visible').first();
    await target.waitFor({ timeout: 10000 });
    const names = await target.getByRole("button").evaluateAll((els) => els.map((e) => e.getAttribute("aria-label") ?? [...e.childNodes].filter((n) => n.nodeType === 3 || (n.nodeType === 1 && n.getAttribute("aria-hidden") !== "true" && getComputedStyle(n).display !== "none")).map((n) => n.textContent).join("").trim()));
    assert.ok(names.includes(button), `${name}: a button named exactly "${button}" (names: ${JSON.stringify(names)})`);
    assert.equal(await target.getByRole("button", { name: button, exact: true }).count(), 1, `${name}: the harness locator for "${button}" finds one button`);
    const decided = pg.waitForResponse((r) => r.request().method() === "POST" && r.url().includes("/decision"), { timeout: 10000 });
    await target.getByRole("button", { name: button, exact: true }).click();
    const response = await decided;
    assert.equal(response.request().postDataJSON().action, action, `${button} sends ${action}`);
    assert.equal(response.status(), 200, `${button}: the server accepts the rules decision: ` + await response.text());
    await waitFor("the open rules card leaves the page", async () => !(await target.isVisible().catch(() => false)));
    // (this scratch server has no extension host, so it raises its own "Extension … failed to activate" error toast now and then: not about the decision)
    assert.equal(await pg.locator('[data-sonner-toast][data-type="error"]:visible, [role="alert"]:visible').filter({ hasNotText: /Extension/ }).count(), 0, "no error toast or alert after the decision");
  }

  // ---- select, then Enter: a digit or A / D never sends. It selects (drawn on the tile or the button, with the hint line), another key moves the selection,
  //      Esc drops it, Enter sends at once with nothing to undo. A press with the mouse or a touch only selects as well: Send sends it.
  {
    ID_SHIFT += 100; seed();
    await pg.goto(base + "/waiting");
    await win.waitFor({ timeout: 45000 });
    await waitFor("the cards after the reseed", async () => (await win.locator(`[data-waiting-item="${idOf(10)}"], [data-waiting-item="${idOf(4)}"], [data-waiting-item="${idOf(6)}"]`).count()) === 3);
    await clearToasts();
    const sentPaths = []; const record = (r) => { if (r.method() === "POST") { const p = new URL(r.url()).pathname; if (/\/(answer|choose|decision)$/.test(p)) sentPaths.push(p); } };
    pg.on("request", record);
    const marked = () => win.locator("[data-key-selected]").evaluateAll((els) => els.map((e) => e.getAttribute("data-question-option") ?? e.getAttribute("data-waiting-act")));
    // the selection is drawn a frame after the key: poll briefly instead of reading it at once
    const expectMarked = async (want, what) => { await waitFor(`${what} (want ${JSON.stringify(want)})`, async () => JSON.stringify(await marked()) === JSON.stringify(want), 3000); };
    const hint = win.locator("[data-key-hint]");
    const HINT = "Enter to send · Esc to cancel";

    // choices: the single-answer question "Which launch week works best…" (options Week 1 … Week 4)
    await openRow(10);
    await pg.keyboard.press("2");
    await expectMarked(["1"], "2 selects the second choice");
    assert.equal(await hint.textContent().then((s) => s.replace(/\s+/g, " ").trim()), HINT, "the hint line appears");
    assert.ok(await detail.locator('[data-question-option="1"]').evaluate((e) => getComputedStyle(e).boxShadow !== "none"), "the selected tile is ringed");
    await audit(hint, "key hint line");
    await pg.waitForTimeout(600);
    assert.equal(sentPaths.length, 0, "a digit sends nothing");
    assert.equal(await pg.locator("[data-waiting-toast]").count(), 0, "and says nothing");
    await shot("select-then-enter-selected");
    await pg.keyboard.press("3");
    await expectMarked(["2"], "another number moves the selection");
    await pg.keyboard.press("Escape");
    await expectMarked([], "Esc drops the selection");
    await waitFor("the hint goes with the selection", async () => (await hint.count()) === 0, 3000);
    assert.equal(sentPaths.length, 0);
    await pg.keyboard.press("2");
    const answered = pg.waitForResponse((r) => r.request().method() === "POST" && r.url().endsWith("/answer"), { timeout: 20000 });
    await pg.keyboard.press("Enter");
    assert.equal(await pg.locator("[data-waiting-toast]").getByRole("button", { name: "Undo" }).count(), 0, "no Undo is offered");
    assert.doesNotMatch(await pg.locator("[data-waiting-toast]").innerText().catch(() => ""), /sending in/);    const answer = await answered;
    // (the seeded question card has no live request behind it, so the server may refuse it: what matters here is that the POST goes out after Enter, with the chosen answer)
    assert.deepEqual(answer.request().postDataJSON().answersById, { week: ["Week 2"] });

    // the approval: A selects Allow, D moves to Deny, Esc drops it, A then Enter sends Allow
    await openRow(4);
    await pg.keyboard.press("a");
    await expectMarked(["approve"], "selection"); assert.equal(await hint.textContent().then((s) => s.replace(/\s+/g, " ").trim()), HINT);
    await pg.keyboard.press("d");
    await expectMarked(["decline"], "D moves the selection to Deny");
    await pg.keyboard.press("Escape");
    await expectMarked([], "selection");
    const before = sentPaths.length; await pg.waitForTimeout(400);
    assert.equal(sentPaths.length, before, "A and D sent nothing");
    await pg.keyboard.press("a");
    const allowedNow = pg.waitForResponse((r) => r.request().method() === "POST" && r.url().endsWith("/answer"), { timeout: 15000 });
    await pg.keyboard.press("Enter");
    const allow = await allowedNow;
    assert.equal(allow.request().postDataJSON().decision, "allow"); assert.equal(allow.status(), 200);

    // the rules change: A selects Approve change, then Enter decides it (the harness's button name, the POST /decision, the card leaving)
    await openRow(6);
    await pg.keyboard.press("a");
    await expectMarked(["approve"], "selection");
    assert.equal(await win.locator("[data-key-selected]").first().innerText().then((t) => t.replace(/\s+/g, " ").trim().replace(/ A$/, "")), "Approve change");
    const decidedNow = pg.waitForResponse((r) => r.request().method() === "POST" && r.url().endsWith("/decision"), { timeout: 15000 });
    await pg.keyboard.press("Enter");
    const decision = await decidedNow;
    assert.equal(decision.request().postDataJSON().action, "approve"); assert.equal(decision.status(), 200);
    await waitFor("the rules card leaves", async () => (await win.locator(`[data-waiting-item="${idOf(6)}"]`).count()) === 0);
    // a press with the mouse or a touch only selects too; Send (which takes the focus) sends it. Last in this section: it starts a manager turn on beta, which can re-propose the rules card above.
    await openRow(2);
    await detail.locator('[data-question-option="1"]').click();
    await expectMarked(["1"], "a press selects");
    const beforePress = sentPaths.length; await pg.waitForTimeout(500);
    assert.equal(sentPaths.length, beforePress, "a press sends nothing");
    const sendPressed = detail.locator("[data-waiting-act='send-selected']");
    await sendPressed.waitFor();
    assert.equal(await pg.evaluate(() => document.activeElement?.getAttribute("data-waiting-act")), "send-selected", "Send has the focus, so Enter sends too");
    const chosenNow = pg.waitForResponse((r) => r.request().method() === "POST" && r.url().endsWith("/choose"), { timeout: 15000 });
    await sendPressed.click();
    assert.equal((await chosenNow).request().postDataJSON().optionId, "cedar");

    pg.off("request", record);
  }


  // ppm/350: text reply -> result -> manager withdrawal leaves Waiting without migration.
  sql("DELETE FROM assistant_cards");
  const now = Date.now();
  const stuckId = "842e9c38-0000-4000-8000-000000000350";
  const textAnswer = JSON.stringify({by:"user",channel:"ppm",note:"You replied in PPM"});
  sql(`INSERT INTO assistant_cards(id,kind,project_key,session_id,title,payload_json,status,created_at,updated_at,answer_json,outbound)
    VALUES('${stuckId}','needs_decision','${esc(projects.alpha)}','${esc(managers.alpha)}','Withdraw after text result',
    '${esc(JSON.stringify({options:[{id:"a",label:"First"},{id:"b",label:"Second"}]}))}','open',${now},${now},'${esc(textAnswer)}','sent');
    INSERT INTO assistant_card_replies(id,card_id,session_id,origin_json,reply,state,created_at,updated_at,due_at)
    VALUES('stuck-reply','${stuckId}','${esc(managers.alpha)}','{"channel":"ppm"}','One more question','pending',${now},${now},${now});`);
  await pg.goto(base + "/waiting"); await win.waitFor();
  await win.locator(`[data-waiting-item="${stuckId}"]`).waitFor();
  sql(`UPDATE assistant_card_replies SET state='result',result='Manager finished',unread=1 WHERE id='stuck-reply'`);
  const withdrawnAnswer=JSON.stringify({by:"manager",channel:"chat",at:now,note:"Withdrawn: Finished",withdrawn:{reason:"Finished",sessionId:managers.alpha}});
  sql(`UPDATE assistant_cards SET status='dismissed',answer_json='${esc(withdrawnAnswer)}' WHERE id='${stuckId}'`);
  await pg.goto(base + "/waiting"); await win.waitFor(); await win.locator("[data-waiting-empty]").waitFor();
  assert.equal(await win.locator(`[data-waiting-item="${stuckId}"]`).count(),0);
  assert.ok(!(await win.innerText()).includes("already answered elsewhere"));
  assert.equal((await call("GET","/api/assistant/waiting"))[1].data.total,0);
  assert.equal(await pg.locator("[data-waiting-chip][data-waiting-count]:not([data-waiting-count=\"0\"])").count(),0,"no nonzero Waiting badge remains");
  await pg.goto(base + "/waiting?card=" + stuckId);
  await win.locator(`[data-waiting-detail="${stuckId}"]`).waitFor();
  await win.locator("[data-finished-card]").waitFor();
  assert.ok((await win.innerText()).includes("Withdraw after text result"));
  assert.equal((await call("POST",`/api/assistant/cards/${stuckId}/dismiss`,{rev:99}))[0],409);
  assert.equal((await call("POST",`/api/assistant/cards/${stuckId}/dismiss`,{rev:0}))[0],200);
  assert.equal(sql("SELECT state FROM assistant_card_replies WHERE id='stuck-reply'"),"closed");
  assert.equal(sql(`SELECT json_extract(answer_json,'$.withdrawn.reason') FROM assistant_cards WHERE id='${stuckId}'`),"Finished");

  // A finished report stays out of Waiting but its direct link still accepts a follow-up.
  const closedReportId = "00000000-0000-4000-8000-000000000359";
  sql(`INSERT INTO assistant_cards(id,kind,project_key,session_id,title,payload_json,status,created_at,updated_at)
    VALUES('${closedReportId}','done','${esc(projects.alpha)}','${esc(managers.alpha)}','Finished report follow-up','{}','answered',${now},${now});`);
  await pg.goto(base + "/waiting?card=" + closedReportId);
  const closedDetail = win.locator(`[data-waiting-detail="${closedReportId}"]`);
  await closedDetail.waitFor(); await win.locator("[data-finished-card]").waitFor();
  const replyButton = closedDetail.getByRole("button", {name:/^Reply/});
  assert.ok(await replyButton.isEnabled()); await replyButton.click();
  await closedDetail.locator("[data-decision-reply]").fill("One more question on this finished report");
  const forcedReply = pg.waitForResponse(r => r.request().method() === "POST" && r.url().endsWith(`/cards/${closedReportId}/reply`));
  await closedDetail.getByRole("button", {name:"Send reply",exact:true}).click();
  const forcedResponse = await forcedReply;
  assert.equal(forcedResponse.request().postDataJSON().force,true);
  assert.equal(forcedResponse.status(),200);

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
console.log("PASS waiting-window: desktop + phone, dark + light, every kind (decision, approval, question, rules, report, report with files), answer by select-then-send, dismiss, mark read (no Undo anywhere), keys, filters, empty");
} finally {
  if (browser) await browser.close();
  try { server.kill(); } catch { /* gone */ }
}
