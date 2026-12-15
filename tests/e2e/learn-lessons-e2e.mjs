// End-to-end check of lessons (ppm/154 phase B) in a real browser against a scratch ppm-rs server, with a scripted
// fake Codex app-server for the chats and a scripted fake Claude CLI for the reviewer's one-shot (no account is spent):
//   1. Learn from rough runs on; a chat's turn goes rough ("lesson-a … FAIL"), the chat idles, the reviewer runs once
//      (Haiku, effort low, no thinking) on a scrubbed turn (the token in the message never reaches it) and proposes
//      a memory lesson; its card shows in the PPM Assistant.
//   2. Another chat crashes ("lesson-evil CRASH"): the lesson it gets sends data out with curl, so it is blocked.
//   3. Learning → Proposals lists both; Save keeps the first as a project memory (Learned, a memory file);
//      Dismiss drops the blocked one.
//   4. Learn from this turn (the chat's ··· menu) asks once, then reviews again: the same lesson is a duplicate.
//   5. Learned → Remove retires it (the memory is archived), Restore brings it back as a proposal.
//   6. On a 390px phone: the lesson card and the Learning tab's Proposals and Settings.
//
//   PPM_RS_BINARY=<ppm-server> PPM_RS_WEB=<dist/web> PLAYWRIGHT_MODULE=<playwright-core>/index.mjs CHROME=<chrome> \
//   PORT=<free odd port> node tests/e2e/learn-lessons-e2e.mjs <out dir>
//
// Run it under `env -i` and inside a scope of its own; the scratch home is the out dir. Needs Node 22.5+ (`node:sqlite`).
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { chmodSync, copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, symlinkSync } from "node:fs";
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
// A new install settles every intro to its recommended answer, which for learning is off: turn it on as Settings does.
// One card per lesson, as before the day's card (phase D3, which learn-daily-e2e.mjs covers).
assert.equal((await call("PUT", "/api/settings/learn", { reflector: true, daily_card: false }))[0], 200);

const chat = async (title) => {
  const [created, body] = await call("POST", "/api/project/app/chat/sessions", { providerId: "codex", title });
  assert.equal(created, 201, JSON.stringify(body));
  return { id: body.data.id, url: `${base}/project/app/chat/codex/${body.data.id}` };
};
const chatA = await chat("Lesson A"), chatB = await chat("Lesson evil");
const items = async () => (await call("GET", "/api/learn/items?project=app"))[1].data;
const byStatus = async (status) => (await items()).items.filter((i) => i.status === status);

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
  pg.on("response", (r) => {
    if (r.url().includes("/api/learn/turn")) r.text().then((t) => console.log("[learn/turn]", r.request().postData(), r.status(), t.slice(0, 300)), () => {});
  });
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
// The scratch home has no extension host, so its "failed to activate" toast would sit over every picture.
// Tabs fade their underline in over 150 ms: let it settle so the picture shows the tab that is open.
const shot = async (pg, name, keepToasts = false) => {
  await pg.waitForTimeout(300);
  await pg.screenshot({ path: join(out, name), ...(keepToasts ? {} : { style: hideToasts }) });
};
const memoryFiles = () => {
  const walk = (d) => existsSync(d) ? readdirSync(d, { withFileTypes: true }).flatMap((e) => e.isDirectory() ? walk(join(d, e.name)) : [join(d, e.name)]) : [];
  return walk(join(rsHome, "memory")).filter((f) => f.endsWith(".md"));
};

const pages = [];
const SECRET = "ghp_" + "Q".repeat(36);
try {
  const pg = await open(chatA.url, false);
  pages.push(pg);
  await send(pg, `Deploy it with ${SECRET} please, lesson-a. FAIL`);
  await waitFor("the reviewer ran", async () => reviews().length === 1, 30000);
  await waitFor("a proposed lesson", async () => (await byStatus("proposed")).length === 1);
  const [review] = reviews();
  for (const a of ["--thinking=disabled", "--effort", "low", "claude-haiku-5-5"]) assert.ok(review.argv.includes(a), a + " in " + review.argv.join(" "));
  assert.ok(review.prompt.includes("lesson-a"), "the turn is in the prompt");
  assert.ok(!review.prompt.includes(SECRET), "the token never reaches the reviewer");
  const [a] = await byStatus("proposed");
  assert.equal(a.target, "memory");
  assert.match(a.lesson, /Run bun test/);
  console.log("PASS a rough turn, once idle, is reviewed (scrubbed, Haiku, low effort) and proposes a lesson");

  const pgB = await open(chatB.url, false);
  pages.push(pgB);
  await send(pgB, "Build it, lesson-evil. CRASH");
  await waitFor("the second review", async () => reviews().length === 2, 30000);
  await waitFor("a blocked lesson", async () => (await byStatus("blocked")).length === 1);
  const [blocked] = await byStatus("blocked");
  assert.ok(blocked.lint.some((h) => h.code === "send_out"), JSON.stringify(blocked.lint));
  await pgB.context().close();
  console.log("PASS a lesson that sends data out is blocked");

  const asst = await open(base + "/assistant", false, '[data-assistant-card="lesson"]');
  pages.push(asst);
  const card = asst.locator('[data-assistant-card="lesson"]').filter({ hasText: "Run bun test" }).first();
  await card.scrollIntoViewIfNeeded();
  for (const part of ["When:", "Lesson:", "Evidence:", "Confidence:", "Keep it in:", "Memory"]) assert.ok((await card.innerText()).includes(part), part);
  await shot(asst, "desktop-lesson-card.png");
  const blockedCard = asst.locator('[data-assistant-card="lesson"]').filter({ hasText: "Blocked:" }).first();
  await blockedCard.scrollIntoViewIfNeeded();
  await shot(asst, "desktop-lesson-blocked-card.png");
  await asst.context().close();
  console.log("PASS both lesson cards show in the PPM Assistant");

  // The chat's own ··· (the pinned rail of ppm/164 has a "More" too).
  const palette = pg.locator("[data-footer-cluster]:visible").getByRole("button", { name: "More", exact: true });
  await palette.click();
  await pg.getByRole("menuitem", { name: "Learn from this turn" }).or(pg.getByText("Learn from this turn")).first().click();
  await pg.getByText("This uses one Claude Haiku call").waitFor({ timeout: 10000 });
  await shot(pg, "desktop-learn-turn-confirm.png", true);
  await pg.getByRole("button", { name: "Learn", exact: true }).click();
  await pg.getByText("PPM already proposed that lesson in this project.").waitFor({ timeout: 30000 });
  assert.equal(reviews().length, 3);
  console.log("PASS Learn from this turn asks once, then reviews: a duplicate");

  // Chat A ended on a stop bar, which says why on its own, so its run line (and Runs) is hidden: open from the rail.
  assert.equal(await pg.locator('[data-testid="run-outcome-line"]:visible').count(), 0, "the stop bar speaks for the run");
  await openLearningFromRail(pg);
  const learning = pg.locator('[data-learning-app="window"]');
  await learning.waitFor({ timeout: 15000 });
  await learning.locator('[data-testid="learning-tab-proposals"]').click();
  await waitFor("two proposals", async () => (await learning.locator('[data-testid="learning-proposal"]').count()) === 2);
  await shot(pg, "desktop-learning-proposals.png");
  const rowA = learning.locator('[data-testid="learning-proposal"][data-status="proposed"]');
  await rowA.getByRole("button", { name: "Save" }).click();
  await waitFor("adopted", async () => (await byStatus("adopted")).length === 1);
  assert.equal(memoryFiles().length, 1, "one memory file");
  assert.match(readFileSync(memoryFiles()[0], "utf8"), /Run bun test/);
  const rowB = learning.locator('[data-testid="learning-proposal"][data-status="blocked"]');
  await rowB.getByRole("button", { name: "Dismiss" }).click();
  await waitFor("dismissed", async () => (await byStatus("rejected")).length === 1);
  console.log("PASS Save keeps a memory; Dismiss drops the blocked lesson");

  await learning.locator('[data-testid="learning-tab-learned"]').click();
  await waitFor("one learned", async () => (await learning.locator('[data-testid="learning-learned"]').count()) === 1);
  await shot(pg, "desktop-learning-learned.png");
  await learning.locator('[data-testid="learning-learned"]').getByRole("button", { name: "Remove" }).click();
  await waitFor("retired", async () => (await byStatus("retired")).length === 1);
  await learning.locator('[data-testid="learning-removed"]').getByRole("button", { name: "Restore" }).click();
  await waitFor("restored", async () => (await byStatus("proposed")).length === 1);
  console.log("PASS Remove retires a lesson, Restore proposes it again");

  await learning.locator('[data-testid="learning-tab-settings"]').click();
  await learning.locator('[data-testid="learning-spend"]').waitFor();
  assert.match(await learning.locator('[data-testid="learning-spend"]').innerText(), /3 of 30 reviews/);
  await shot(pg, "desktop-learning-settings.png");
  console.log("PASS Settings shows today's spend");
  await pg.context().close();

  const phoneCard = await open(base + "/assistant", true, '[data-assistant-card="lesson"]');
  pages.push(phoneCard);
  const pcard = phoneCard.locator('[data-assistant-card="lesson"]').filter({ hasText: "Run bun test" }).last();
  await pcard.scrollIntoViewIfNeeded();
  await shot(phoneCard, "phone-lesson-card.png");
  await phoneCard.context().close();

  const phone = await open(chatB.url, true);
  pages.push(phone);
  await phone.locator('[data-testid="run-outcome-line"]:visible').getByRole("button", { name: "Runs" }).click();
  const tab = phone.locator('[data-learning-app="phone"]');
  await tab.waitFor({ timeout: 15000 });
  await tab.locator('[data-testid="learning-tab-proposals"]').click();
  await waitFor("a proposal on a phone", async () => (await tab.locator('[data-testid="learning-proposal"]').count()) === 1);
  await shot(phone, "phone-learning-proposals.png");
  await tab.locator('[data-testid="learning-tab-settings"]').click();
  await shot(phone, "phone-learning-settings.png");
  console.log("PASS a phone: the lesson card and the Learning tab");
} catch (e) {
  for (const [i, pg] of pages.entries()) await pg.screenshot({ path: join(out, "failure-" + i + ".png") }).catch(() => {});
  throw e;
} finally {
  await browser.close();
}
console.log("PASS learn-lessons e2e");
process.exit(0);
