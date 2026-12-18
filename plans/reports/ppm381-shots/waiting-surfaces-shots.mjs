// ppm/381: screenshots of the Waiting on you window (slate theme, light + dark, desktop 1280 + phone 390) for a before/after comparison.
// Same scratch-server setup as tests/e2e/waiting-window-e2e.mjs (scratch PPM_RS_HOME + HOME, a copy of the server binary). Usage: see that file; PPM_RS_WEB picks the web build, argv[2] is the out dir.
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
browser = await chromium.launch({ executablePath: need("CHROME"), headless: true });
for (const theme of ["light", "dark"]) for (const [device, width, height] of [["desktop", 1280, 800], ["phone", 390, 844]]) {
  const name = `${device}-${theme}`, phone = width < 768;
  await call("PUT", "/api/settings/theme", { style: "slate", mode: theme });
  seed();
  const ctx = await browser.newContext({ viewport: { width, height }, serviceWorkers: "block" });
  await ctx.addInitScript(({ t, theme }) => {
    localStorage.setItem("ppm-auth-token", t);
    localStorage.setItem("ppm-settings", JSON.stringify({ themeStyle: "slate", themeMode: theme }));
    localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", completed: [], skipped: [] }));
  }, { t: token, theme });
  const pg = await ctx.newPage();
  await pg.goto(base + "/waiting");
  const win = pg.locator("[data-waiting-window]:visible");
  await win.waitFor({ timeout: 45000 });
  await waitFor("rows", async () => (await win.locator("[data-waiting-item]").count()) === KINDS.length);
  await waitFor("theme", async () => pg.locator("html").evaluate((e, t) => e.classList.contains("dark") === (t === "dark"), theme));
  await pg.waitForTimeout(1500);
  for (const close of await pg.locator("[data-sonner-toast] [data-close-button]").all()) await close.click();
  const shot = (s) => pg.screenshot({ path: join(out, `${name}-${s}.png`) });
  await shot("list");
  // the decision with two options (card 2): open it and pick the first answer, so the answer area, a picked tile and the send button show
  await win.locator(`[data-waiting-item="${idOf(2)}"]`).click();
  await waitFor("detail 2", async () => (await win.locator("[data-waiting-detail]").getAttribute("data-waiting-detail")) === idOf(2));
  await pg.waitForTimeout(500);
  await shot("decision");
  await win.locator('[data-waiting-detail] [data-question-option="0"]').click();
  await pg.waitForTimeout(500);
  await shot("decision-selected");
  console.log("shots", name);
  await ctx.close();
}
} finally {
  if (browser) await browser.close();
  try { server.kill(); } catch { /* gone */ }
}
