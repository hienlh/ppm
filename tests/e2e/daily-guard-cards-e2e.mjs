// Pictures of the Daily guard on the three account cards (ppm/232), against a scratch ppm-rs server: Codex (a fixture
// `codex` answers a weekly-only plan), Claude (usage seeded in the database) and Antigravity (its usage answer is
// handed to the page by a route, because a real agy is the only thing that reads it). The same binary serves the
// "before" web build and the "after" one, so the two sets differ only in the page.
//
//   PPM_RS_BINARY=<ppm-server> PPM_RS_WEB=<web build> PLAYWRIGHT_MODULE=<playwright-core>/index.mjs CHROME=<chrome> \
//   PORT=<free odd port> node tests/e2e/daily-guard-cards-e2e.mjs <out dir> <before|after>
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { createCipheriv, randomBytes } from "node:crypto";
import { chmodSync, copyFileSync, mkdirSync, readFileSync, realpathSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { closeSheet, openAccount } from "./accounts-table-helpers.mjs";

mkdirSync(resolve(process.argv[2] ?? assert.fail("out dir")), { recursive: true });
const out = realpathSync(resolve(process.argv[2]));
const tag = process.argv[3] === "before" ? "before" : "after";
const need = (k) => process.env[k] || assert.fail(k + " is not set");
const port = Number(need("PORT"));
assert.ok(port % 2 === 1 && ![3210, 8080, 8081, 8291, 3291].includes(port), "an odd scratch port");
const { chromium } = await import(need("PLAYWRIGHT_MODULE"));

const work = join(out, "run-" + tag);
rmSync(work, { recursive: true, force: true });
const home = join(work, "home"), rsHome = join(work, "rust"), bin = join(work, "bin");
for (const d of [home, rsHome, bin]) mkdirSync(d, { recursive: true });
copyFileSync(need("PPM_RS_BINARY"), join(bin, "ppm-server"));
chmodSync(join(bin, "ppm-server"), 0o755);
symlinkSync(need("PPM_RS_WEB"), join(bin, "web"));
// The fixture insists on living under the contract suite's /scratch namespace; here its home is the scratch folder.
writeFileSync(join(bin, "codex"), readFileSync(join(dirname(new URL(import.meta.url).pathname), "../contracts/account-fixture-codex.py"), "utf8")
  .replace('assert str(home).startswith("/scratch/")', "pass").replace("/scratch/home", home));
chmodSync(join(bin, "codex"), 0o755);
writeFileSync(join(bin, "agy"), "#!/bin/sh\nexit 1\n");
chmodSync(join(bin, "agy"), 0o755);

const key = randomBytes(32);
writeFileSync(join(rsHome, "account.key"), key.toString("hex"), { mode: 0o600 });
const seal = (text) => {
  const iv = randomBytes(12);
  const c = createCipheriv("aes-256-gcm", key, iv);
  const ct = Buffer.concat([c.update(text, "utf8"), c.final()]);
  return iv.toString("hex") + ":" + c.getAuthTag().toString("hex") + ":" + ct.toString("hex");
};
const db = join(rsHome, "ppm-rs.db");
const sql = (statement) => execFileSync("sqlite3", ["-cmd", ".timeout 5000", db, statement], { encoding: "utf8" }).trim();
const q = (s) => "'" + String(s).replaceAll("'", "''") + "'";

const children = [];
process.on("exit", () => { for (const c of children) { try { process.kill(c.pid, "SIGTERM"); } catch { /* gone */ } } });
const env = {
  ANTIGRAVITY_AGY_EXE: join(bin, "agy"), HOME: home, PPM_RS_HOME: rsHome, PPM_RS_PORT: String(port), SHELL: "/bin/bash", LANG: "C.UTF-8",
  PATH: [bin, dirname(process.execPath), "/usr/bin", "/bin"].join(":"),
  HTTPS_PROXY: "http://127.0.0.1:9", HTTP_PROXY: "http://127.0.0.1:9", NO_PROXY: "127.0.0.1,localhost",
};
const server = spawn(join(bin, "ppm-server"), [], { cwd: work, env, stdio: ["ignore", "inherit", "inherit"] });
children.push(server);
const base = "http://127.0.0.1:" + port;
for (let i = 0; ; i++) {
  if (await fetch(base + "/api/health").then((r) => r.ok, () => false)) break;
  if (i > 300) assert.fail("server did not start");
  await new Promise((r) => setTimeout(r, 100));
}
const token = sql("SELECT token FROM auth");
const call = async (method, path, body) => {
  const r = await fetch(base + path, { method, headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" }, body: body ? JSON.stringify(body) : undefined });
  return [r.status, await r.json().catch(() => null)];
};
for (const intro of (await call("GET", "/api/feature-intros"))[1]?.data?.pending ?? []) {
  await call("POST", "/api/feature-intros/" + encodeURIComponent(intro.id) + "/answer", { answer: "off" });
}

// Codex: one weekly-only plan over its day's cap with the guard on, one at 0% with it off.
const codex = {};
for (const [label, apiKey, on] of [["Held by the guard", "fixture-guard", true], ["Guard off", "fixture-free", false]]) {
  const [status, made] = await call("POST", "/api/codex-accounts/api-key", { apiKey, label });
  assert.equal(status, 201, JSON.stringify(made));
  codex[label] = made.data.id;
  assert.equal((await call("PATCH", "/api/codex-accounts/" + made.data.id, { dailyGuardEnabled: on }))[0], 200);
}

// Claude: Lan sits at 90% of a week that began four days ago, with the guard on; Minh is at 10% with it off.
const now = Date.now();
const iso = (ms) => new Date(ms).toISOString();
const claude = (id, label, n) => ({
  id, label, email: null, expiresAt: null, status: "active", cooldownUntil: null, priority: 0, totalRequests: 0, lastUsedAt: null,
  profileData: null, createdAt: n, grantedAt: null, refreshExpiresAt: null, reauthRequired: false,
});
const usage = (session, weekly, at) => ({
  lastFetchedAt: iso(at),
  session: { utilization: session, resetsAt: iso(now + 2 * 3_600_000), resetsInMinutes: 120, windowHours: 5 },
  weekly: { utilization: weekly, resetsAt: iso(now + 3 * 86_400_000), resetsInHours: 72, windowHours: 168 },
});
for (const [id, label, n, s, w] of [["lan", "Lan", 1, 0.4, 0.9], ["minh", "Minh", 2, 0.1, 0.1]]) {
  sql("INSERT INTO managed_accounts(provider,id,metadata,credentials) VALUES('claude'," + q(id) + "," + q(JSON.stringify(claude(id, label, n))) + "," + q(seal(JSON.stringify({ accessToken: "sk-ant-oat01-fixture-" + id, refreshToken: "" }))) + ")");
  sql("INSERT INTO managed_usage(account_id,usage) VALUES(" + q(id) + "," + q(JSON.stringify(usage(s, w, now - 2 * 60_000))) + ")");
}
assert.equal((await call("PATCH", "/api/accounts/lan", { dailyGuardEnabled: true }))[0], 200);

// Antigravity: Ann has a weekly window in both model groups, Claude and GPT over its cap; Bo reports no weekly window.
sql("INSERT INTO antigravity_accounts(id,label,home,status) VALUES('ann','Ann','/nonexistent/ann','active')");
sql("INSERT INTO antigravity_accounts(id,label,home,status) VALUES('bo','Bo','/nonexistent/bo','active')");
assert.equal((await call("PATCH", "/api/antigravity-accounts/ann", { dailyGuardEnabled: true }))[0], 200);
const resets = iso(now + 3 * 86_400_000);
const agyGroup = (used, cap, blocked) => ({ enabled: true, day: 3, cap, used, blocked, message: "Daily guard reached." });
const agyUsage = {
  ann: {
    session: { utilization: 0.2, resetsAt: iso(now + 3_600_000), windowHours: 5 },
    weekly: { utilization: 0.3, resetsAt: resets, windowHours: 168 },
    weeklyScoped: [{ label: "Claude and GPT models · Weekly", group: "Claude and GPT models", windowHours: 168, utilization: 0.7, resetsAt: resets }],
    dailyGuard: { enabled: true, day: 3, cap: 0.6, used: 0.3, blocked: false, message: "Daily guard reached.", groups: { gemini: agyGroup(0.3, 0.6, false), claudeGpt: agyGroup(0.7, 0.6, true) } },
    activeAccountId: "ann", activeAccountLabel: "Ann",
  },
  bo: { session: { utilization: 0.1, resetsAt: iso(now + 3_600_000), windowHours: 5 }, activeAccountId: "bo", activeAccountLabel: "Bo" },
};
if (tag === "before") delete agyUsage.ann.dailyGuard;

const browser = await chromium.launch({ executablePath: need("CHROME"), headless: true });
for (const [device, viewport] of [["desktop", { width: 1280, height: 800 }], ["phone", { width: 390, height: 844 }]]) {
  const ctx = await browser.newContext({ viewport, deviceScaleFactor: 2 });
  await ctx.addInitScript((t) => {
    try {
      localStorage.setItem("ppm-auth-token", t);
      localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", familiarity: null, goal: null, currentStep: null, completed: [], skipped: [], projectName: null, sessionId: null }));
    } catch { /* opaque origin */ }
  }, token);
  const page = await ctx.newPage();
  page.on("pageerror", (e) => console.log("[page error]", e.message));
  await page.route("**/api/antigravity-accounts/usage", async (route) => {
    const real = await route.fetch();
    const body = await real.json().catch(() => ({ ok: true, data: {} }));
    await route.fulfill({ response: real, json: { ...body, ok: true, data: { ...(body.data ?? {}), ...agyUsage } } });
  });
  await page.goto(base + "/?openSettings=accounts");
  for (const provider of ["claude", "codex", "antigravity"]) {
    await page.getByTestId("accounts-tab-" + provider).dispatchEvent("click");
    // Accounts are table rows (a two-line list on a phone); the Daily guard block is in the opened row / bottom sheet.
    const rows = page.locator('[data-testid="account-row"], [data-testid="account-phone-row"]');
    await rows.first().waitFor({ timeout: 20_000 }).catch(() => {});
    await page.waitForTimeout(1500);
    const ids = await rows.evaluateAll((els) => els.map((e) => e.getAttribute("data-account-id")));
    let blocks = 0;
    for (const [i, id] of ids.entries()) {
      const detail = await openAccount(page, id);
      blocks += await detail.getByText("Daily guard", { exact: true }).count();
      await detail.scrollIntoViewIfNeeded();
      await detail.screenshot({ path: join(out, tag + "-" + provider + "-" + device + "-" + (i + 1) + ".png") });
      await closeSheet(page);
    }
    console.log("[" + tag + " " + device + " " + provider + "] accounts: " + ids.length + ", Daily guard blocks: " + blocks);
  }
  await ctx.close();
}
await browser.close();
console.log("daily guard cards e2e (" + tag + "): pictures in " + out);
process.exit(0);
