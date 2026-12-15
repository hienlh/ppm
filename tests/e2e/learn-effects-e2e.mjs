// End-to-end check of effect lines, retire cards and consolidation (ppm/154 phase C) in a real browser against a
// scratch ppm-rs server. No provider is called: the scorecard rows and the lessons in force are seeded into the
// scratch database, and the effects job is SQL only.
//   1. A project rules lesson whose runs went worse after it (rough 10% → 40%, corrections 1 → 6: of the 21 runs since, the
//      first 20 count), and a memory never
//      read in 41 runs. Learning → Learned → Measure now: each gets its effect line, and two retire cards go out.
//   2. In the PPM Assistant: the rules lesson's card → Remove takes the line out of the project's rules; the memory's
//      card → Keep leaves it in force.
//   3. 30 learned memories (the cap): Save on a new lesson asks which one to retire, shows their effect lines, and
//      saves only once one is ticked; the ticked one is retired.
//   4. On a 390px phone: a retire card and the Learned tab with its effect lines.
//
//   PPM_RS_BINARY=<ppm-server> PPM_RS_WEB=<dist/web> PLAYWRIGHT_MODULE=<playwright-core>/index.mjs CHROME=<chrome> \
//   PORT=<free odd port> node tests/e2e/learn-effects-e2e.mjs <out dir>
//
// Run it under `env -i` and inside a scope of its own; the scratch home is the out dir. Needs Node 22.5+ (`node:sqlite`).
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { chmodSync, copyFileSync, mkdirSync, symlinkSync } from "node:fs";
import { DatabaseSync } from "node:sqlite";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { openLearningFromRail, RAIL_READY } from "./fixtures/learn-open-learning.mjs";

const out = resolve(process.argv[2] ?? assert.fail("out dir"));
const need = (k) => process.env[k] || assert.fail(k + " is not set");
const port = Number(need("PORT"));
assert.ok(port % 2 === 1 && ![3210, 8080, 8081, 8291, 3291].includes(port), "an odd scratch port");
const { chromium } = await import(need("PLAYWRIGHT_MODULE"));

const repo = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
const home = join(out, "home"), rsHome = join(out, "rust"), app = join(out, "app"), bin = join(out, "bin"), claudeDir = join(out, "claude");
for (const d of [home, rsHome, app, bin, claudeDir]) mkdirSync(d, { recursive: true });
copyFileSync(need("PPM_RS_BINARY"), join(bin, "ppm-server"));
chmodSync(join(bin, "ppm-server"), 0o755);
symlinkSync(need("PPM_RS_WEB"), join(bin, "web"));
// The Assistant shows its cards only once a provider could run it; this fake is never called here.
copyFileSync(join(repo, "tests/e2e/fixtures/learn-fake-claude.py"), join(claudeDir, "fake.py"));
chmodSync(join(claudeDir, "fake.py"), 0o755);

const env = {
  HOME: home, PPM_RS_HOME: rsHome, PPM_RS_PORT: String(port), SHELL: "/bin/bash", LANG: "C.UTF-8",
  PATH: [dirname(process.execPath), "/usr/bin", "/bin"].join(":"),
  PPM_RS_CLAUDE_CLI: join(claudeDir, "fake.py"),
};
const server = spawn(join(bin, "ppm-server"), [], { cwd: out, env, stdio: ["ignore", "inherit", "inherit"] });
process.on("exit", () => { try { process.kill(server.pid, "SIGTERM"); } catch { /* gone */ } });
const base = "http://127.0.0.1:" + port;
for (let i = 0; ; i++) {
  if (await fetch(base + "/api/health").then((r) => r.ok, () => false)) break;
  if (i > 300) assert.fail("server did not start");
  await new Promise((r) => setTimeout(r, 100));
}
const dbFile = join(rsHome, "ppm-rs.db");
const token = new DatabaseSync(dbFile, { readOnly: true }).prepare("SELECT token FROM auth").get().token;
const call = async (method, path, body) => {
  const r = await fetch(base + path, { method, headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" }, body: body ? JSON.stringify(body) : undefined });
  return [r.status, await r.json().catch(() => null)];
};
assert.equal((await call("POST", "/api/projects", { path: app, name: "app" }))[0], 201);
for (const intro of (await call("GET", "/api/feature-intros"))[1]?.data?.pending ?? []) {
  await call("POST", "/api/feature-intros/" + encodeURIComponent(intro.id) + "/answer", { answer: "off" });
}
// Effects follow Learn from rough runs; the project rules layer needs the agent org chart.
assert.equal((await call("PUT", "/api/settings/learn", { reflector: true }))[0], 200);
assert.equal((await call("PUT", "/api/org/settings", { enabled: true }))[0], 200);
const items = async () => (await call("GET", "/api/learn/items?project=app"))[1].data.items;
const item = async (id) => (await items()).find((i) => i.id === id);

// ---- seeding (the scratch database only) ----
const DAY = 24 * 60 * 60 * 1000, now = Date.now();
const db = new DatabaseSync(dbFile);
db.exec("PRAGMA busy_timeout=5000");
const RULE = "Run the whole suite before saying a fix works.";
const adopt = (id, target, lesson, decided, adoptedRef = null) => db.prepare(
  `INSERT INTO learn_items(id,project,scope_kind,scope_id,target,cue,cue_hash,lesson,evidence,confidence,status,source_session,created_at,decided_at,adopted_ref)
   VALUES(?,'app','project','app',?,?,?,?,'t-1','high','adopted','chat-seed',?,?,?)`,
).run(id, target, "cue " + id, "h-" + id, lesson, decided, decided, adoptedRef);
const runs = (from, n, bad, corrected, inForce = null) => {
  const st = db.prepare(
    `INSERT INTO run_outcomes(session_id,project,provider_id,turn_id,origin,started_at,ended_at,grade,end_kind,corrected,in_force_json)
     VALUES('chat-seed','app','claude','t','ws',?,?,?,'done',?,?)`,
  );
  for (let i = 0; i < n; i++) st.run(from + i * 60000, from + i * 60000, i < bad ? "rough" : "clean", i < corrected ? 1 : 0, inForce);
};
adopt("li-rules", "project_rules", RULE, now - 10 * DAY);
adopt("li-memory", "memory", "Read docs/learning.md before changing a lint rule.", now - 20 * DAY, "m-0000beef");
db.prepare("INSERT INTO org_rules(scope_kind,scope_id,approved,accepted,updated_at) VALUES('project',?,?,?,?)")
  .run(app, `- Be brief\n- ${RULE}\n`, `- Be brief\n- ${RULE}\n`, now);
runs(now - 12 * DAY, 20, 2, 1);
runs(now - 9 * DAY, 20, 8, 6, JSON.stringify({ items: ["li-rules", "li-memory"], inPlay: ["li-rules"] }));
runs(now - 5 * DAY, 1, 0, 0, JSON.stringify({ items: ["li-rules", "li-memory"], inPlay: ["li-rules"] }));

const browser = await chromium.launch({ executablePath: need("CHROME"), headless: true });
const open = async (url, phone, ready) => {
  const ctx = await browser.newContext(phone
    ? { viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true, deviceScaleFactor: 2 }
    : { viewport: { width: 1440, height: 900 } });
  await ctx.addInitScript((t) => {
    try {
      localStorage.setItem("ppm-auth-token", t);
      localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", familiarity: null, goal: null, currentStep: null, completed: [], skipped: [], projectName: null, sessionId: null }));
    } catch { /* opaque origin */ }
  }, token);
  const pg = await ctx.newPage();
  pg.on("pageerror", (e) => console.log("[page error]", e.message));
  await pg.goto(url);
  await pg.locator(ready).first().waitFor({ timeout: 30000 });
  return pg;
};
const waitFor = async (what, fn, ms = 30000) => {
  for (const until = Date.now() + ms; Date.now() < until;) {
    if (await fn()) return;
    await new Promise((r) => setTimeout(r, 200));
  }
  assert.fail("timed out: " + what);
};
const shot = async (pg, name) => {
  await pg.waitForTimeout(300);
  await pg.screenshot({ path: join(out, name), style: "[data-sonner-toaster]{display:none !important}" });
};
const openLearned = async (pg, phone) => {
  const learning = pg.locator(phone ? '[data-learning-app="phone"]' : '[data-learning-app="window"]');
  await learning.waitFor({ timeout: 15000 });
  await learning.locator('[data-testid="learning-tab-learned"]').click();
  return learning;
};

const pages = [];
try {
  // 1. Measure now: effect lines and two retire cards.
  const pg = await open(base + "/project/app", false, RAIL_READY);
  pages.push(pg);
  await openLearningFromRail(pg);
  const learning = await openLearned(pg, false);
  await waitFor("two lessons in force", async () => (await learning.locator('[data-testid="learning-learned"]').count()) === 2);
  assert.match(await learning.locator('[data-testid="learning-learned"]').first().innerText(), /Not measured yet/);
  await learning.locator('[data-testid="learning-measure"]').click();
  await waitFor("effect lines", async () => (await learning.locator('[data-effect-line][data-verdict="hurt"]').count()) === 1);
  const lines = await learning.locator("[data-effect-line]").allInnerTexts();
  const hurt = lines.find((l) => l.includes("probably hurt"));
  assert.match(hurt ?? "", /^Since \w{3} \d+ · 21 runs · rough 10% → 40% · corrections 1 → 6 · probably hurt$/, lines.join(" | "));
  assert.ok(lines.includes("41 runs · never used"), lines.join(" | "));
  assert.equal((await item("li-rules")).effect.verdict, "hurt");
  await shot(pg, "desktop-learned-effect-lines.png");
  console.log("PASS Measure now: each lesson in force gets its effect line");

  // 2. The retire cards.
  const asst = await open(base + "/assistant", false, '[data-assistant-card="lesson"]');
  pages.push(asst);
  const rulesCard = asst.locator('[data-assistant-card="lesson"]').filter({ hasText: "This lesson may not be helping" }).first();
  const memCard = asst.locator('[data-assistant-card="lesson"]').filter({ hasText: "This lesson is never used" }).first();
  await rulesCard.scrollIntoViewIfNeeded();
  assert.match(await rulesCard.innerText(), /21 runs · rough 10% → 40% · corrections 1 → 6 · probably hurt/);
  for (const b of ["Remove", "Keep", "Lock"]) assert.ok(await rulesCard.getByRole("button", { name: b }).isVisible(), b);
  await shot(asst, "desktop-retire-card.png");
  await rulesCard.getByRole("button", { name: "Remove" }).click();
  await waitFor("the rules lesson retired", async () => (await item("li-rules")).status === "retired");
  // The lesson is marked retired first and its line taken out right after: wait for the line, not the status.
  const accepted = () => new DatabaseSync(dbFile, { readOnly: true }).prepare("SELECT accepted FROM org_rules WHERE scope_kind='project' AND scope_id=?").get(app).accepted;
  await waitFor("the line taken out", async () => accepted() === "- Be brief\n", 10000).catch(() => {});
  assert.equal(accepted(), "- Be brief\n", "Remove took the line out and kept the person's own");
  await memCard.scrollIntoViewIfNeeded();
  await memCard.getByRole("button", { name: "Keep" }).click();
  await waitFor("the memory card answered", async () => !(await memCard.getByRole("button", { name: "Keep" }).isVisible().catch(() => false)));
  assert.equal((await item("li-memory")).status, "adopted", "Keep changes nothing");
  const again = (await call("POST", "/api/learn/effects/run"))[1].data;
  assert.equal(again.retireCards, 0, "a lesson asked about is not asked about again within 30 days");
  await asst.context().close();
  console.log("PASS retire cards: Remove takes the rules line out, Keep leaves the memory, no repeat");

  // 3. Consolidation: 30 learned memories, then Save on a new one.
  for (let i = 0; i < 29; i++) adopt("li-old-" + i, "memory", `Old lesson ${i}.`, now - (60 + i) * DAY, "m-0000" + String(1000 + i));
  db.prepare(
    `INSERT INTO learn_items(id,project,scope_kind,scope_id,target,cue,cue_hash,lesson,evidence,confidence,status,source_session,created_at)
     VALUES('li-new','app','project','app','memory','saying a change works','h-new','Run bun test on the files you changed first.','t-9','high','proposed','chat-seed',?)`,
  ).run(now);
  await call("POST", "/api/learn/effects/run");
  await learning.locator('[data-testid="learning-tab-proposals"]').click();
  const row = learning.locator('[data-testid="learning-proposal"]').filter({ hasText: "Run bun test" });
  await row.waitFor();
  const picker = row.locator('[data-testid="lesson-room-picker"]');
  await picker.waitFor({ timeout: 15000 });
  assert.match(await picker.innerText(), /PPM already keeps 30 learned memories here/);
  assert.ok(await row.getByRole("button", { name: "Save" }).isDisabled(), "Save waits for a pick");
  await shot(pg, "desktop-consolidation-picker.png");
  await picker.getByRole("radio", { name: "Old lesson 28." }).check();
  await row.getByRole("button", { name: "Save" }).click();
  await waitFor("saved with one retired", async () => (await item("li-new")).status === "adopted");
  const old = await item("li-old-28");
  assert.equal(old.status, "retired");
  assert.equal(old.retireReason, "consolidated");
  assert.equal((await items()).filter((i) => i.status === "adopted" && i.target === "memory").length, 30, "still at the cap");
  await pg.context().close();
  console.log("PASS a full place: Save asks which lesson to retire and retires it");

  // 4. A phone.
  db.prepare("UPDATE assistant_cards SET status='open', answer_json=NULL WHERE kind='lesson' AND json_extract(payload_json,'$.learnItem')='li-memory'").run();
  const phoneCard = await open(base + "/assistant", true, '[data-assistant-card="lesson"]');
  pages.push(phoneCard);
  const pcard = phoneCard.locator('[data-assistant-card="lesson"]').filter({ hasText: "This lesson is never used" }).last();
  await pcard.scrollIntoViewIfNeeded();
  await shot(phoneCard, "phone-retire-card.png");
  await phoneCard.context().close();
  // The menu's label carries what waits on the person ("Open menu · 1 waiting on you").
  const phone = await open(base + "/project/app", true, '[aria-label^="Open menu"]');
  pages.push(phone);
  await phone.locator('[aria-label^="Open menu"]').first().click();
  await phone.locator('[data-drawer-tile="learning"]').click();
  const ptab = await openLearned(phone, true);
  await waitFor("effect lines on a phone", async () => (await ptab.locator("[data-effect-line]").count()) > 0);
  await shot(phone, "phone-learned-effect-lines.png");
  console.log("PASS a phone: the retire card and the Learned tab's effect lines");
} catch (e) {
  for (const [i, pg] of pages.entries()) await pg.screenshot({ path: join(out, "failure-" + i + ".png") }).catch(() => {});
  throw e;
} finally {
  await browser.close();
}
console.log("PASS learn-effects e2e");
process.exit(0);
