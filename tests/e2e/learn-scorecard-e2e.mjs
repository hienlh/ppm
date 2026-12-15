// End-to-end check of the run scorecard (ppm/154 phase A) in a real browser against a scratch ppm-rs server, with a
// scripted fake Codex app-server (no account is spent):
//   1. "hello" ends clean: no line under the chat.
//   2. "No, that's wrong. FAIL" corrects turn 1 (rough) and fails on its own (Codex error): graded "Rough run · 1
//      error", but the stop bar already names the error, so no line repeats it (`stopCoversRun`).
//   3. A reload keeps it so: the stop bar and no line.
//   4. "CRASH" kills the app-server mid-turn: "Failed run · the provider stopped mid-turn".
//   5. Runs opens the Learning window on the project: 3 runs, Rough 67%, Failed 33%, Corrections 1, three rows.
//   6. The switch turns grading off (and a turn then stores nothing), and back on.
//   7. On a 390px phone the line shows, and Runs opens the Learning tab.
//
//   PPM_RS_BINARY=<ppm-server> PPM_RS_WEB=<dist/web> PLAYWRIGHT_MODULE=<playwright-core>/index.mjs CHROME=<chrome> \
//   PORT=<free odd port> node tests/e2e/learn-scorecard-e2e.mjs <out dir>
//
// Run it under `env -i` and inside a scope of its own; the scratch home is the out dir. Needs Node 22.5+ (`node:sqlite`).
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { chmodSync, copyFileSync, existsSync, mkdirSync, readFileSync, symlinkSync } from "node:fs";
import { DatabaseSync } from "node:sqlite";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const out = resolve(process.argv[2] ?? assert.fail("out dir"));
const need = (k) => process.env[k] || assert.fail(k + " is not set");
const port = Number(need("PORT"));
assert.ok(port % 2 === 1 && ![3210, 8080, 8081, 8291, 3291].includes(port), "an odd scratch port");
const repo = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
const { chromium } = await import(need("PLAYWRIGHT_MODULE"));

const home = join(out, "home"), rsHome = join(out, "rust"), app = join(out, "app"), bin = join(out, "bin"), codexDir = join(out, "codex");
for (const d of [home, rsHome, app, bin, codexDir]) mkdirSync(d, { recursive: true });
copyFileSync(need("PPM_RS_BINARY"), join(bin, "ppm-server"));
chmodSync(join(bin, "ppm-server"), 0o755);
symlinkSync(need("PPM_RS_WEB"), join(bin, "web"));
copyFileSync(join(repo, "tests/e2e/fixtures/learn-fake-codex.py"), join(codexDir, "fake.py"));
chmodSync(join(codexDir, "fake.py"), 0o755);
const inputs = () => existsSync(join(codexDir, "inputs.jsonl"))
  ? readFileSync(join(codexDir, "inputs.jsonl"), "utf8").trim().split("\n").map((l) => JSON.parse(l)) : [];

const env = {
  HOME: home, PPM_RS_HOME: rsHome, PPM_RS_PORT: String(port), SHELL: "/bin/bash", LANG: "C.UTF-8",
  PATH: [dirname(process.execPath), "/usr/bin", "/bin"].join(":"),
  PPM_RS_CODEX_CLI: join(codexDir, "fake.py"),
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
const [created, body] = await call("POST", "/api/project/app/chat/sessions", { providerId: "codex", title: "Scorecard" });
assert.equal(created, 201, JSON.stringify(body));
const chatUrl = `${base}/project/app/chat/codex/${body.data.id}`;
const runs = async () => (await call("GET", "/api/learn/runs?project=app&days=7"))[1].data;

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
const open = async (url, phone) => {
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
  await pg.locator('textarea[aria-label="Message"]:visible').waitFor({ timeout: 30000 });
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
const line = (pg) => pg.locator('[data-testid="run-outcome-line"]:visible');
const send = async (pg, text) => {
  const before = inputs().length;
  await composer(pg).click();
  await composer(pg).fill(text);
  await composer(pg).press("Enter");
  await waitFor("the fake Codex got " + JSON.stringify(text), async () => inputs().length > before);
  await waitFor("the turn ended", async () => !(await running(pg)));
};
const graded = (n) => waitFor(n + " runs graded", async () => (await runs()).totals.runs >= n);

// The scratch home has no extension host, so its "failed to activate" toast would sit over every picture.
const shot = (pg, name) => pg.screenshot({ path: join(out, name), style: "[data-sonner-toaster]{display:none !important}" });
const pages = [];
try {
  const pg = await open(chatUrl, false);
  pages.push(pg);

  await send(pg, "hello");
  await graded(1);
  assert.equal((await runs()).runs.length, 0, "a clean turn lists nothing");
  await pg.waitForTimeout(500);
  assert.equal(await line(pg).count(), 0, "no line under a clean turn");
  console.log("PASS a clean turn: graded, no line");

  await send(pg, "No, that's wrong. FAIL");
  await graded(2);
  const listed = (await runs()).runs;
  assert.ok(listed.some((r) => r.grade === "rough" && r.errors === 1), JSON.stringify(listed));
  await waitFor("turn 1 marked corrected", async () => (await runs()).totals.corrections === 1);
  // The stop bar names the error with a way out; the quieter run line would only repeat it.
  const stopBar = (pg) => pg.locator('[data-testid="turn-stop-bar"]:visible');
  await waitFor("the stop bar", async () => /fixture: the model refused/.test(await stopBar(pg).innerText().catch(() => "")));
  await pg.waitForTimeout(500);
  assert.equal(await line(pg).count(), 0, "no rough line beside the stop bar");
  await shot(pg, "desktop-rough-stop-bar.png");
  console.log("PASS a correction and a Codex error: graded rough, the stop bar and no line");

  await pg.reload();
  await composer(pg).waitFor({ timeout: 30000 });
  await waitFor("the stop bar after a reload", async () => (await stopBar(pg).count()) === 1);
  await pg.waitForTimeout(500);
  assert.equal(await line(pg).count(), 0, "still no line after a reload");
  console.log("PASS a reload keeps the stop bar and no line");

  await send(pg, "CRASH");
  await graded(3);
  await waitFor("the failed line", async () => /Failed run · the provider stopped mid-turn/.test(await line(pg).innerText().catch(() => "")));
  await shot(pg, "desktop-failed-line.png");
  console.log("PASS a crash mid-turn: the failed line");

  await line(pg).getByRole("button", { name: "Runs" }).click();
  const learning = pg.locator('[data-learning-app="window"]');
  await learning.waitFor({ timeout: 15000 });
  await waitFor("three rows", async () => (await learning.locator('[data-testid="learning-run"]').count()) === 3);
  assert.equal(await learning.locator('[data-testid="learning-project"]').inputValue(), "app");
  const totals = await learning.locator('[data-testid="learning-totals"]').innerText();
  for (const part of ["3 runs", "Clean 0%", "Rough 67%", "Failed 33%", "Corrections 1"]) assert.ok(totals.includes(part), totals);
  await shot(pg, "desktop-learning-window.png");
  console.log("PASS Runs opens Learning on the project: totals and rows");

  const sw = learning.locator('[data-testid="learning-scorecard-switch"]');
  await sw.click();
  await waitFor("grading off", async () => (await call("GET", "/api/settings/learn"))[1].data.scorecard === false);
  await learning.getByText("Grading is off").waitFor({ timeout: 10000 });
  await shot(pg, "desktop-learning-off.png");
  await send(pg, "hello while off");
  await pg.waitForTimeout(1500);
  assert.equal((await runs()).totals.runs, 3, "nothing is stored while grading is off");
  await sw.click();
  await waitFor("grading on", async () => (await call("GET", "/api/settings/learn"))[1].data.scorecard === true);
  console.log("PASS the switch turns grading off and on");
  await pg.context().close();

  const phone = await open(chatUrl, true);
  pages.push(phone);
  // The last turn ("hello while off") was not graded, so the line still names the crash.
  await waitFor("the line on a phone", async () => (await line(phone).count()) === 1);
  await shot(phone, "phone-failed-line.png");
  await line(phone).getByRole("button", { name: "Runs" }).click();
  const tab = phone.locator('[data-learning-app="phone"]');
  await tab.waitFor({ timeout: 15000 });
  await waitFor("three rows on a phone", async () => (await tab.locator('[data-testid="learning-run"]').count()) === 3);
  await shot(phone, "phone-learning-tab.png");
  console.log("PASS a phone: the line, and Runs opens the Learning tab");
} catch (e) {
  for (const [i, pg] of pages.entries()) await pg.screenshot({ path: join(out, "failure-" + i + ".png") }).catch(() => {});
  throw e;
} finally {
  await browser.close();
}
console.log("PASS learn-scorecard e2e");
process.exit(0);
