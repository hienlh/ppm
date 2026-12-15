// End-to-end check of phase D of lessons (ppm/154) in a real browser against a scratch ppm-rs server, with the scripted
// fake Codex app-server for the chats and the scripted fake Claude CLI for the reviewer (no account is spent):
//   1. Daily card: a rough turn's lesson waits on one "Lessons today" card (no card of its own) and on a line under
//      its chat; Save all keeps it as a project memory, in the ledger as the person's.
//   2. Skill patch: a turn that read the project's deploy skill gets a lesson fixing one sentence of it; Review each
//      raises its card, Save changes SKILL.md in place; Learning → Changes shows the before and after, and Undo puts
//      the sentence back.
//   3. Auto-save (turned on in Settings): a sure lesson after the person corrected the chat is kept with no card, shown
//      on the day's card and under the chat as "PPM learned: …" with Undo; Undo takes it out again.
//   4. On a 390px phone: the daily card, the line under a chat and Learning → Changes.
//
//   PPM_RS_BINARY=<ppm-server> PPM_RS_WEB=<dist/web> PLAYWRIGHT_MODULE=<playwright-core>/index.mjs CHROME=<chrome> \
//   PORT=<free odd port> node tests/e2e/learn-daily-e2e.mjs <out dir>
//
// Run it under `env -i` and inside a scope of its own; the scratch home is the out dir. Needs Node 22.5+ (`node:sqlite`).
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { chmodSync, copyFileSync, existsSync, mkdirSync, readFileSync, symlinkSync, writeFileSync } from "node:fs";
import { DatabaseSync } from "node:sqlite";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { openLearningFromRail } from "./fixtures/learn-open-learning.mjs";

const out = resolve(process.argv[2] ?? assert.fail("out dir"));
const need = (k) => process.env[k] || assert.fail(k + " is not set");
const port = Number(need("PORT"));
assert.ok(port % 2 === 1 && ![3210, 8080, 8081, 8291, 3291].includes(port), "an odd scratch port");
const repo = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
const { chromium } = await import(need("PLAYWRIGHT_MODULE"));

const home = join(out, "home"), rsHome = join(out, "rust"), app = join(out, "app"), bin = join(out, "bin");
const codexDir = join(out, "codex"), claudeDir = join(out, "claude");
for (const d of [home, rsHome, app, bin, codexDir, claudeDir]) mkdirSync(d, { recursive: true });
copyFileSync(need("PPM_RS_BINARY"), join(bin, "ppm-server"));
chmodSync(join(bin, "ppm-server"), 0o755);
symlinkSync(need("PPM_RS_WEB"), join(bin, "web"));
copyFileSync(join(repo, "tests/e2e/fixtures/learn-fake-codex.py"), join(codexDir, "fake.py"));
chmodSync(join(codexDir, "fake.py"), 0o755);
copyFileSync(join(repo, "tests/e2e/fixtures/learn-fake-claude.py"), join(claudeDir, "fake.py"));
chmodSync(join(claudeDir, "fake.py"), 0o755);
const skillMd = join(app, ".claude/skills/deploy/SKILL.md");
mkdirSync(dirname(skillMd), { recursive: true });
const SKILL = "---\nname: deploy\ndescription: Ship the app\n---\n# Deploy\nRun make ship.\nThen check the release page.\n";
writeFileSync(skillMd, SKILL);
const jsonl = (f) => existsSync(f) ? readFileSync(f, "utf8").trim().split("\n").filter(Boolean).map((l) => JSON.parse(l)) : [];
const inputs = () => jsonl(join(codexDir, "inputs.jsonl"));
const reviews = () => jsonl(join(claudeDir, "calls.jsonl"));

const env = {
  HOME: home, PPM_RS_HOME: rsHome, PPM_RS_PORT: String(port), SHELL: "/bin/bash", LANG: "C.UTF-8",
  PATH: [dirname(process.execPath), "/usr/bin", "/bin"].join(":"),
  PPM_RS_CODEX_CLI: join(codexDir, "fake.py"),
  PPM_RS_CLAUDE_CLI: join(claudeDir, "fake.py"),
  PPM_RS_LEARN_IDLE_MS: "1500",
};
const server = spawn(join(bin, "ppm-server"), [], { cwd: out, env, stdio: ["ignore", "inherit", "inherit"] });
process.on("exit", () => { try { process.kill(server.pid, "SIGTERM"); } catch { /* gone */ } });
const base = "http://127.0.0.1:" + port;
for (let i = 0; ; i++) {
  if (await fetch(base + "/api/health").then((r) => r.ok, () => false)) break;
  if (i > 300) assert.fail("server did not start");
  await new Promise((r) => setTimeout(r, 100));
}
const token = new DatabaseSync(join(rsHome, "ppm-rs.db"), { readOnly: true }).prepare("SELECT token FROM auth").get().token;
const call = async (method, path, body) => {
  const r = await fetch(base + path, { method, headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" }, body: body ? JSON.stringify(body) : undefined });
  return [r.status, await r.json().catch(() => null)];
};
assert.equal((await call("POST", "/api/projects", { path: app, name: "app" }))[0], 201);
for (const intro of (await call("GET", "/api/feature-intros"))[1]?.data?.pending ?? []) {
  await call("POST", "/api/feature-intros/" + encodeURIComponent(intro.id) + "/answer", { answer: "off" });
}
// The settings a person would pick: the reviewer on, one card a day, auto-save off until step 3.
assert.equal((await call("PUT", "/api/settings/learn", { reflector: true, daily_card: true, auto_save: false }))[0], 200);

const chat = async (title) => {
  const [created, body] = await call("POST", "/api/project/app/chat/sessions", { providerId: "codex", title });
  assert.equal(created, 201, JSON.stringify(body));
  return { id: body.data.id, url: base + "/project/app/chat/codex/" + body.data.id };
};
const items = async () => (await call("GET", "/api/learn/items?project=app"))[1].data.items;
const byStatus = async (status) => (await items()).filter((i) => i.status === status);
const ledger = async () => (await call("GET", "/api/learn/ledger?project=app"))[1].data.entries;

const browser = await chromium.launch({ executablePath: need("CHROME"), headless: true });
const answerFirstRun = async (pg) => {
  const no = pg.getByRole("button", { name: "Not yet" });
  for (let i = 0; i < 20; i++) {
    if (await no.isVisible().catch(() => false)) {
      await no.click();
      const close = pg.locator("button", { hasText: /^Close$/ });
      for (let j = 0; j < 20; j++) {
        if (await close.isVisible().catch(() => false)) { await close.click(); break; }
        await pg.waitForTimeout(100);
      }
      return;
    }
    await pg.waitForTimeout(100);
  }
};
const open = async (url, phone, ready = 'textarea[aria-label="Message"]:visible') => {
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
  await answerFirstRun(pg);
  return pg;
};
const waitFor = async (what, fn, ms = 30000) => {
  for (const until = Date.now() + ms; Date.now() < until;) {
    if (await fn()) return;
    await new Promise((r) => setTimeout(r, 200));
  }
  assert.fail("timed out: " + what);
};
const composer = (pg) => pg.locator('textarea[aria-label="Message"]:visible');
const running = (pg) => pg.locator('[aria-label="Stop response"]').isVisible().catch(() => false);
const send = async (pg, text) => {
  const before = inputs().length;
  await composer(pg).click();
  await composer(pg).fill(text);
  await composer(pg).press("Enter");
  await waitFor("the fake Codex got " + JSON.stringify(text), async () => inputs().length > before);
  await waitFor("the turn ended", async () => !(await running(pg)));
};
const hideToasts = "[data-sonner-toaster]{display:none !important}";
const shot = async (pg, name) => {
  await pg.waitForTimeout(300);
  await pg.screenshot({ path: join(out, name), style: hideToasts });
};
const dailyCard = (pg) => pg.locator('[data-assistant-card="lesson"]').filter({ hasText: "Lessons today" });
const db = new DatabaseSync(join(rsHome, "ppm-rs.db"), { readOnly: true });
const openCards = async () => db.prepare("SELECT payload_json FROM assistant_cards WHERE status='open' AND kind='lesson'").all()
  .map((r) => ({ payload: JSON.parse(r.payload_json || "{}") }));

const pages = [];
try {
  // 1. The daily card and the line under the chat; Save all.
  const chatA = await chat("Lesson A");
  const pg = await open(chatA.url, false);
  pages.push(pg);
  await send(pg, "Is it done? lesson-a. FAIL");
  await waitFor("the reviewer ran", async () => reviews().length === 1);
  await waitFor("a proposed lesson", async () => (await byStatus("proposed")).length === 1);
  const line = pg.locator('[data-testid="lessons-line"]:visible');
  await line.waitFor({ timeout: 15000 });
  assert.equal(await line.getAttribute("data-kind"), "suggested");
  assert.match(await line.innerText(), /PPM suggested 1 lesson/);
  await shot(pg, "desktop-lessons-line-suggested.png");
  const asst = await open(base + "/assistant", false, '[data-assistant-card="lesson"]');
  pages.push(asst);
  assert.equal(await asst.locator('[data-assistant-card="lesson"]').count(), 1, "one card for the day, none of its own");
  const card = dailyCard(asst).first();
  await card.scrollIntoViewIfNeeded();
  assert.match(await card.innerText(), /Run bun test/);
  await shot(asst, "desktop-daily-card.png");
  await card.getByRole("button", { name: "Save all" }).click();
  await waitFor("adopted by Save all", async () => (await byStatus("adopted")).length === 1);
  const saved = (await ledger()).find((e) => e.action === "saved");
  assert.ok(saved && saved.by !== "auto" && saved.place === "memory", JSON.stringify(saved));
  await waitFor("the card closed", async () => !(await openCards()).some((c) => c.payload?.daily));
  console.log("PASS a reviewer's lesson waits on the day's card and under its chat; Save all keeps it");

  // 2. A skill patch through Review each, then Undo from Learning → Changes.
  const chatS = await chat("Ship");
  const pgS = await open(chatS.url, false);
  pages.push(pgS);
  await send(pgS, "Ship it, use-skill lesson-skill. FAIL");
  await waitFor("the skill review", async () => reviews().length === 2);
  const skillPrompt = reviews()[1].prompt;
  assert.ok(skillPrompt.includes('<skill name="deploy" description="Ship the app">'), "the skill the turn read is shown to the reviewer");
  await waitFor("a skill lesson", async () => (await byStatus("proposed")).some((i) => i.target === "skill"));
  const skillItem = (await byStatus("proposed")).find((i) => i.target === "skill");
  assert.equal(skillItem.patchOld, "Run make ship.");
  await asst.reload();
  // The morning's card closed once everything on it was decided; this lesson opens the day's next one.
  const card2 = dailyCard(asst).filter({ hasText: /to skill: deploy/i }).first();
  await card2.waitFor({ timeout: 15000 });
  await card2.getByRole("button", { name: "Review each" }).click();
  const skillCard = asst.locator('[data-assistant-card="lesson"]').filter({ hasText: "In the skill, replaces" }).first();
  await skillCard.waitFor({ timeout: 15000 });
  await skillCard.scrollIntoViewIfNeeded();
  await shot(asst, "desktop-skill-patch-card.png");
  await skillCard.getByRole("button", { name: "Save", exact: true }).click();
  await waitFor("the skill patched", async () => readFileSync(skillMd, "utf8").includes("Run make ship from the repository root."));
  assert.ok(!readFileSync(skillMd, "utf8").includes("Run make ship.\n"), "the old sentence is gone");
  assert.ok(readFileSync(skillMd, "utf8").includes("Then check the release page."), "the rest of the skill is kept");
  await openLearningFromRail(pgS);
  const learning = pgS.locator('[data-learning-app="window"]');
  await learning.waitFor({ timeout: 15000 });
  await learning.locator('[data-testid="learning-tab-changes"]').click();
  const patchRow = learning.locator('[data-testid="learning-change"]').filter({ hasText: "Skill: deploy" }).first();
  await patchRow.waitFor({ timeout: 15000 });
  const patchText = await patchRow.innerText();
  assert.ok(patchText.includes("Run make ship.") && patchText.includes("Run make ship from the repository root."), patchText);
  await shot(pgS, "desktop-learning-changes.png");
  await patchRow.getByRole("button", { name: "Undo" }).click();
  await waitFor("the sentence back", async () => readFileSync(skillMd, "utf8") === SKILL);
  console.log("PASS a lesson fixes a sentence of a skill the turn read; Changes shows it and Undo puts it back");

  // 3. Auto-save, after the person corrected the chat.
  assert.equal((await call("PUT", "/api/settings/learn", { auto_save: true }))[0], 200);
  const chatB = await chat("Build");
  const pgB = await open(chatB.url, false);
  pages.push(pgB);
  await send(pgB, "Build it, lesson-b.");
  await send(pgB, "No, that is wrong: lesson-b needs the lock.");
  await waitFor("the third review", async () => reviews().length === 3);
  await waitFor("auto-saved", async () => (await ledger()).some((e) => e.by === "auto" && e.action === "saved"));
  const auto = (await items()).find((i) => /build lock/.test(i.lesson));
  assert.equal(auto.status, "adopted");
  assert.ok(!(await openCards()).some((c) => c.payload?.learnItem === auto.id), "no card of its own");
  const lineB = pgB.locator('[data-testid="lessons-line"]:visible');
  await waitFor("the learned line", async () => (await lineB.getAttribute("data-kind").catch(() => null)) === "learned");
  assert.match(await lineB.innerText(), /PPM learned: Take the build lock/);
  await shot(pgB, "desktop-lessons-line-learned.png");
  await asst.reload();
  const card3 = dailyCard(asst).filter({ hasText: "PPM saved on its own today" }).first();
  await card3.waitFor({ timeout: 15000 });
  assert.match(await card3.innerText(), /PPM saved on its own today/);
  await card3.scrollIntoViewIfNeeded();
  await shot(asst, "desktop-daily-card-auto-saved.png");
  await lineB.getByRole("button", { name: "Undo" }).click();
  await waitFor("undone", async () => (await items()).find((i) => i.id === auto.id).status === "retired");
  console.log("PASS auto-save keeps a sure lesson after a correction, with no card, and Undo takes it out");

  // 4. A 390px phone.
  for (const p of pages.splice(0)) await p.context().close();
  const phoneAsst = await open(base + "/assistant", true, '[data-assistant-card="lesson"]');
  pages.push(phoneAsst);
  const pcard = dailyCard(phoneAsst).filter({ hasText: "PPM saved on its own today" }).last();
  await pcard.scrollIntoViewIfNeeded();
  await shot(phoneAsst, "phone-daily-card.png");
  const phone = await open(chatA.url, true);
  pages.push(phone);
  await shot(phone, "phone-chat.png");
  const phoneB = await open(chatB.url, true);
  pages.push(phoneB);
  await shot(phoneB, "phone-chat-after-undo.png");
  console.log("PASS a phone: the daily card and the chats");
} catch (e) {
  for (const [i, p] of pages.entries()) await p.screenshot({ path: join(out, "failure-" + i + ".png") }).catch(() => {});
  throw e;
} finally {
  await browser.close();
}
console.log("PASS learn-daily e2e");
process.exit(0);
