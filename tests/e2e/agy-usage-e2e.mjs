// End-to-end check of Antigravity's quota (ppm/66, ppm/101) in a real browser against a scratch ppm-rs server. A fake Antigravity
// language server answers `RetrieveUserQuotaSummary` with the reading the Antigravity app showed on 2026-12-08
// (tests/fixtures/antigravity/agy-usage-2026-12-08.json): Gemini weekly 99% left (refills in 6 days 11 hours), Gemini
// 5-hour 97% left (40 minutes), Claude and GPT 100% and 100%. Its refill times are moved to "now + the same distance",
// so the pictures read like the app's. Nothing reaches Google; no agy runs (a stand-in prints the same fixture).
//
// It checks that the server's own poller stores the reading, that Settings → Accounts → Antigravity and the chat footer
// say what is USED for both groups and both windows, as Claude's and Codex's panels do (ppm/101; ppm/66 said what was
// left), and that the footer ring of a chat on a Claude model shows the Claude and GPT group. Pictures go to the out
// dir, desktop and a 390px phone.
//
//   PPM_RS_BINARY=<ppm-server> PPM_RS_WEB=<dist/web> PLAYWRIGHT_MODULE=<playwright-core>/index.mjs CHROME=<chrome> \
//   PORT=<free odd port> node tests/e2e/agy-usage-e2e.mjs <out dir>
//
// Run it under `env -i`; the scratch home is the out dir. Needs Node 22.5+ (`node:sqlite`).
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { chmodSync, copyFileSync, mkdirSync, readFileSync, symlinkSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { DatabaseSync } from "node:sqlite";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { openAccount } from "./accounts-table-helpers.mjs";

const out = resolve(process.argv[2] ?? assert.fail("out dir"));
const need = (k) => process.env[k] || assert.fail(k + " is not set");
const port = Number(need("PORT"));
assert.ok(port % 2 === 1 && ![3210, 8080, 8081, 8291, 3291].includes(port), "an odd scratch port");
const repo = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
const { chromium } = await import(need("PLAYWRIGHT_MODULE"));

const home = join(out, "home"), rsHome = join(out, "rust"), app = join(out, "app"), bin = join(out, "bin");
for (const d of [home, rsHome, app, bin]) mkdirSync(d, { recursive: true });
copyFileSync(need("PPM_RS_BINARY"), join(bin, "ppm-server"));
chmodSync(join(bin, "ppm-server"), 0o755);
symlinkSync(need("PPM_RS_WEB"), join(bin, "web"));

// The recorded agy reply, with each used window's refill time kept at the same distance from now.
const fixturePath = join(repo, "tests/fixtures/antigravity/agy-usage-2026-12-08.json");
const recorded = JSON.parse(readFileSync(fixturePath, "utf8"));
const MIN = 60_000;
const refill = { "gemini-weekly": (6 * 24 + 11) * 60 * MIN + 20 * MIN, "gemini-5h": 40 * MIN + 30_000 };
const groups = () => recorded.command.data.groups.map((g) => ({
  displayName: g.name,
  buckets: g.buckets.map((b) => ({
    bucketId: b.id, window: b.window, remainingFraction: b.remaining_fraction,
    resetTime: refill[b.id] ? new Date(Date.now() + refill[b.id]).toISOString().replace(/\.\d+Z$/, "Z") : b.reset_time,
  })),
}));
// A stand-in agy for `is_available` and the /usage fallback: prints the recorded reply.
writeFileSync(join(bin, "agy"), `#!/bin/sh\ncat ${JSON.stringify(fixturePath)}\n`);
chmodSync(join(bin, "agy"), 0o755);

const ls = createServer((req, res) => {
  const method = (req.url ?? "").split("/").pop();
  const body = method === "RetrieveUserQuotaSummary" ? { response: { groups: groups() } }
    : method === "GetUserStatus" ? { userStatus: { name: "Fixture User", email: "fixture@example.invalid", userTier: { id: "pro", name: "Pro" } } }
    : {};
  const text = JSON.stringify(body);
  res.writeHead(200, { "Content-Type": "application/json", "Content-Length": Buffer.byteLength(text), Connection: "close" });
  res.end(text);
});
await new Promise((r) => ls.listen(0, "127.0.0.1", r));

const children = [];
const stop = () => { for (const c of children) { try { process.kill(c.pid, "SIGTERM"); } catch { /* gone */ } } ls.close(); };
process.on("exit", stop);

const env = {
  HOME: home, PPM_RS_HOME: rsHome, PPM_RS_PORT: String(port), SHELL: "/bin/bash", LANG: "C.UTF-8",
  PATH: [dirname(process.execPath), "/usr/bin", "/bin"].join(":"),
  ANTIGRAVITY_AGY_EXE: join(bin, "agy"),
  ANTIGRAVITY_LS_ADDRESS: "127.0.0.1:" + ls.address().port, ANTIGRAVITY_CSRF_TOKEN: "fixture-csrf",
};
const server = spawn(join(bin, "ppm-server"), [], { cwd: out, env, stdio: ["ignore", "inherit", "inherit"] });
children.push(server);
const base = "http://127.0.0.1:" + port;
for (let i = 0; ; i++) {
  if (await fetch(base + "/api/health").then((r) => r.ok, () => false)) break;
  if (i > 300) assert.fail("server did not start");
  await new Promise((r) => setTimeout(r, 100));
}
const dbPath = join(rsHome, "ppm-rs.db");
const token = new DatabaseSync(dbPath, { readOnly: true }).prepare("SELECT token FROM auth").get().token;
const call = async (method, path, body) => {
  const r = await fetch(base + path, { method, headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" }, body: body ? JSON.stringify(body) : undefined });
  return [r.status, await r.json().catch(() => null)];
};

// The poller reads at start: a reading is stored before anyone asks.
for (let i = 0; ; i++) {
  const n = new DatabaseSync(dbPath, { readOnly: true })
    .prepare("SELECT count(*) AS n FROM sqlite_master WHERE name='claude_limit_snapshots'").get().n
    ? new DatabaseSync(dbPath, { readOnly: true }).prepare("SELECT count(*) AS n FROM claude_limit_snapshots WHERE provider='antigravity'").get().n
    : 0;
  if (n > 0) break;
  if (i > 200) assert.fail("the poller stored no Antigravity reading");
  await new Promise((r) => setTimeout(r, 100));
}
console.log("poller stored a reading");

assert.equal((await call("POST", "/api/projects", { path: app, name: "app" }))[0], 201);
for (const intro of (await call("GET", "/api/feature-intros"))[1]?.data?.pending ?? []) {
  await call("POST", "/api/feature-intros/" + encodeURIComponent(intro.id) + "/answer", { answer: "off" });
}
const session = async (title) => (await call("POST", "/api/project/app/chat/sessions", { providerId: "antigravity", title }))[1].data.id;
const gemini = await session("On Gemini"), claude = await session("On Claude Opus");
{
  const db = new DatabaseSync(dbPath);
  db.prepare("INSERT INTO chat_model_picks(id, model) VALUES (?, ?)").run(gemini, "gemini-4-neon-high");
  db.prepare("INSERT INTO chat_model_picks(id, model) VALUES (?, ?)").run(claude, "claude-opus-5-5-high");
  db.close();
}

const browser = await chromium.launch({ executablePath: need("CHROME"), headless: true });
const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 } });
await ctx.addInitScript((t) => {
  try {
    localStorage.setItem("ppm-auth-token", t);
    localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", familiarity: null, goal: null, currentStep: null, completed: [], skipped: [], projectName: null, sessionId: null }));
  } catch { /* opaque origin */ }
}, token);
const page = await ctx.newPage();
page.on("pageerror", (e) => console.log("[page error]", e.message));
const answerFirstRun = async () => {
  const no = page.getByRole("button", { name: "Not yet" });
  for (let i = 0; i < 20; i++) {
    if (await no.isVisible().catch(() => false)) {
      await no.click();
      // Then a "No problem" note to close.
      const close = page.locator('button:visible', { hasText: /^Close$/ });
      for (let j = 0; j < 50 && !(await close.count()); j++) await page.waitForTimeout(100);
      if (await close.count()) await close.first().click();
      await page.locator(".fixed.inset-0.bg-black\\/40").waitFor({ state: "detached", timeout: 5_000 }).catch(() => {});
      return;
    }
    await page.waitForTimeout(100);
  }
};

// Settings → Accounts → Antigravity.
await page.goto(base + "/?openSettings=accounts");
await answerFirstRun();
await page.getByTestId("accounts-tab-antigravity").click();
// Accounts are table rows (a two-line list on a phone); every window is listed in the opened row / bottom sheet, with
// its exact refill moment and the time left.
const firstAccount = async () => {
  const first = page.locator('[data-testid="account-row"], [data-testid="account-phone-row"]').first();
  await first.waitFor({ timeout: 15_000 });
  return openAccount(page, await first.getAttribute("data-account-id"));
};
let card = await firstAccount();
const rows = async (scope) => Object.fromEntries(await scope.locator("[data-testid=account-limit]").evaluateAll((els) =>
  els.map((e) => [e.querySelector("span")?.textContent?.replace(/\s+/g, "") ?? "", e.textContent.replace(/\s+/g, "")])));
const settingsRows = await rows(card);
console.log("settings rows:", settingsRows);
const MOMENT = "(Mon|Tue|Wed|Thu|Fri|Sat|Sun)\\d{1,2}[A-Z][a-z]{2}\\d{2}:\\d{2}";
assert.equal(Object.keys(settingsRows).length, 4);
assert.match(settingsRows["Gemini·Weekly"], new RegExp(`^Gemini·Weekly1%Resets${MOMENT}·in6d11h$`));
assert.match(settingsRows["Gemini·5-hour"], new RegExp(`^Gemini·5-hour3%Resets${MOMENT}·in(39|4\\d)m$`));
assert.equal(settingsRows["ClaudeandGPTmodels·Weekly"], "ClaudeandGPTmodels·Weekly0%Startsonfirstturn");
assert.equal(settingsRows["ClaudeandGPTmodels·5-hour"], "ClaudeandGPTmodels·5-hour0%Startsonfirstturn");
await card.screenshot({ path: join(out, "settings-antigravity.png") });
await page.screenshot({ path: join(out, "settings-antigravity-page.png") });

// The chat footer: the ring of a Gemini chat, then of a chat on Claude Opus.
const ring = page.locator("[data-usage-ring]:visible");
async function footer(sessionId, name) {
  await page.goto(`${base}/project/app/chat/antigravity/${sessionId}`);
  await answerFirstRun();
  await ring.waitFor({ timeout: 20_000 });
  const text = (await ring.textContent()).replace(/\s+/g, "");
  const title = await ring.getAttribute("title");
  await page.locator("[data-footer-cluster]:visible").screenshot({ path: join(out, name + "-ring.png") });
  await ring.click();
  await page.getByText("Antigravity Usage").waitFor();
  await page.waitForTimeout(500);
  await page.screenshot({ path: join(out, name + "-panel.png") });
  await page.keyboard.press("Escape");
  return { text, title };
}
const onGemini = await footer(gemini, "footer-gemini");
console.log("gemini chat ring:", onGemini);
assert.equal(onGemini.text, "5h3%Wk1%");
assert.match(onGemini.title, /Gemini models · 5h 3% \(resets in (39|4\d)m\) · Week 1% \(resets in 6d 11h\)/);
const onClaude = await footer(claude, "footer-claude");
console.log("claude chat ring:", onClaude);
assert.equal(onClaude.text, "5h0%Wk0%");
assert.match(onClaude.title, /Claude and GPT models · 5h 0% · Week 0%/);

// The same on a 390px phone: Settings → Accounts, then the Gemini chat's footer panel.
await page.setViewportSize({ width: 390, height: 844 });
await page.goto(base + "/?openSettings=accounts");
await answerFirstRun();
await page.getByTestId("accounts-tab-antigravity").click();
card = await firstAccount();
assert.deepEqual(await rows(card), settingsRows);
await page.waitForTimeout(500);
await page.screenshot({ path: join(out, "phone-settings-antigravity.png") });
await page.goto(`${base}/project/app/chat/antigravity/${gemini}`);
await answerFirstRun();
await ring.waitFor({ timeout: 20_000 });
assert.equal((await ring.textContent()).replace(/\s+/g, ""), "5h3%Wk1%");
await ring.click();
await page.getByText("Antigravity Usage").waitFor();
await page.waitForTimeout(500);
await page.screenshot({ path: join(out, "phone-footer-gemini-panel.png") });

await browser.close();
console.log("agy usage e2e: OK");
stop();
process.exit(0);
