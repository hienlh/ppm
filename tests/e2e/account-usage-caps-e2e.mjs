// End-to-end check of per-account usage caps in Settings → Accounts, against a scratch ppm-rs server: a borrowed
// Claude account whose weekly use (96%) is over the 95% cap it is given through the real PATCH route shows "Cap reached"
// with the cap drawn on its bar, the other account does not, a cap outside 1–100 is refused, the per-day caps and an Antigravity account's per-model-group caps go through the same route and dialog, and the caps dialog opens
// as a dialog on a desktop and a bottom sheet on a 390px phone. Pictures go to the out dir.
//
//   PPM_RS_BINARY=<ppm-server> PPM_RS_WEB=<web build> PLAYWRIGHT_MODULE=<playwright-core>/index.mjs CHROME=<chrome> \
//   PORT=<free odd port> node tests/e2e/account-usage-caps-e2e.mjs <out dir>
//
// Seeds with the `sqlite3` CLI (Node 20 has no `node:sqlite`) and seals the fixture tokens the way
// `schedules/secrets.rs` does, with an `account.key` written before the server starts. The tokens are fakes and the
// server runs behind a dead proxy, so nothing reaches Anthropic.
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { createCipheriv, randomBytes } from "node:crypto";
import { chmodSync, copyFileSync, mkdirSync, realpathSync, symlinkSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { accountRow, openAccount } from "./accounts-table-helpers.mjs";

// The real path: the server refuses a data folder reached through a symlink (macOS's /tmp is one).
mkdirSync(resolve(process.argv[2] ?? assert.fail("out dir")), { recursive: true });
const out = realpathSync(resolve(process.argv[2]));
const need = (k) => process.env[k] || assert.fail(k + " is not set");
const port = Number(need("PORT"));
assert.ok(port % 2 === 1 && ![3210, 8080, 8081, 8291, 3291].includes(port), "an odd scratch port");
const { chromium } = await import(need("PLAYWRIGHT_MODULE"));

const home = join(out, "home"), rsHome = join(out, "rust"), bin = join(out, "bin");
for (const d of [home, rsHome, bin]) mkdirSync(d, { recursive: true });
copyFileSync(need("PPM_RS_BINARY"), join(bin, "ppm-server"));
chmodSync(join(bin, "ppm-server"), 0o755);
symlinkSync(need("PPM_RS_WEB"), join(bin, "web"));

const key = randomBytes(32);
writeFileSync(join(rsHome, "account.key"), key.toString("hex"), { mode: 0o600 });
const seal = (text) => {
  const iv = randomBytes(12);
  const c = createCipheriv("aes-256-gcm", key, iv);
  const ct = Buffer.concat([c.update(text, "utf8"), c.final()]);
  return `${iv.toString("hex")}:${c.getAuthTag().toString("hex")}:${ct.toString("hex")}`;
};
const db = join(rsHome, "ppm-rs.db");
const sql = (statement) => execFileSync("sqlite3", ["-cmd", ".timeout 5000", db, statement], { encoding: "utf8" }).trim();
const q = (s) => `'${String(s).replaceAll("'", "''")}'`;

const children = [];
process.on("exit", () => { for (const c of children) { try { process.kill(c.pid, "SIGTERM"); } catch { /* gone */ } } });
// A stand-in `agy` so the Antigravity provider is available, which is what puts its tab in Settings → Accounts.
writeFileSync(join(bin, "agy"), "#!/bin/sh\nexit 1\n");
chmodSync(join(bin, "agy"), 0o755);
const env = {
  ANTIGRAVITY_AGY_EXE: join(bin, "agy"), HOME: home, PPM_RS_HOME: rsHome, PPM_RS_PORT: String(port), SHELL: "/bin/bash", LANG: "C.UTF-8",
  PATH: [dirname(process.execPath), "/usr/bin", "/bin"].join(":"),
  HTTPS_PROXY: "http://127.0.0.1:9", HTTP_PROXY: "http://127.0.0.1:9", NO_PROXY: "127.0.0.1,localhost",
};
const server = spawn(join(bin, "ppm-server"), [], { cwd: out, env, stdio: ["ignore", "inherit", "inherit"] });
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

// Two Claude accounts: Lan is lent by a colleague and sits at 96% of its week; Minh is the user's own.
const now = Date.now();
const iso = (ms) => new Date(ms).toISOString();
const account = (id, label, createdAt) => ({
  id, label, email: null, expiresAt: null, status: "active", cooldownUntil: null, priority: 0, totalRequests: 0, lastUsedAt: null,
  profileData: null, createdAt, grantedAt: null, refreshExpiresAt: null, reauthRequired: false,
});
const usage = (session, weekly, fable, at) => ({
  lastFetchedAt: iso(at),
  session: { utilization: session, resetsAt: iso(now + 2 * 3_600_000), resetsInMinutes: 120, windowHours: 5 },
  weekly: { utilization: weekly, resetsAt: iso(now + 3 * 86_400_000), resetsInHours: 72, windowHours: 168 },
  weeklyScoped: [{ label: "Fable", utilization: fable, resetsAt: iso(now + 3 * 86_400_000), resetsInMinutes: null, resetsInHours: 72, windowHours: 168 }],
});
for (const [id, label, n] of [["lan", "Lan (borrowed)", 1], ["minh", "Minh", 2]]) {
  sql(`INSERT INTO managed_accounts(provider,id,metadata,credentials) VALUES('claude',${q(id)},${q(JSON.stringify(account(id, label, n)))},${q(seal(JSON.stringify({ accessToken: `sk-ant-oat01-fixture-${id}`, refreshToken: "" })))})`);
}
sql(`INSERT INTO managed_usage(account_id,usage) VALUES('lan',${q(JSON.stringify(usage(0.58, 0.93, 0.31, now - 7 * 60_000)))})`);
sql(`INSERT INTO managed_usage(account_id,usage) VALUES('lan',${q(JSON.stringify(usage(0.62, 0.96, 0.31, now - 2 * 60_000)))})`);
sql(`INSERT INTO managed_usage(account_id,usage) VALUES('minh',${q(JSON.stringify(usage(0.18, 0.40, 0.05, now - 2 * 60_000)))})`);

// The caps go in through the real route, as the dialog sends them.
let [status, body] = await call("PATCH", "/api/accounts/lan", { usageCaps: { session: 95, weekly: 95 } });
assert.equal(status, 200, JSON.stringify(body));
assert.deepEqual(body.data.usageCaps, { session: 95, weekly: 95 });
assert.equal(body.data.capState.blocked?.window, "weekly", JSON.stringify(body.data.capState));
assert.equal(body.data.capState.blocked?.early, false);
[status] = await call("PATCH", "/api/accounts/lan", { usageCaps: { weekly: 101 } });
assert.equal(status, 400, "a cap over 100 is refused");
[status] = await call("PATCH", "/api/accounts/lan", { usageCaps: { session: 0 } });
assert.equal(status, 400, "a cap of 0 is refused");
const listed = (await call("GET", "/api/accounts"))[1].data;
assert.equal(listed.find((a) => a.id === "minh").capState.blocked, null, "Minh has no cap and is not held back");
console.log("[api] caps saved, validated, and Lan is held back at its weekly cap");

// The per-day caps: 100 is "off" for the weekly one and a stored cap for the 5-hour one (1–1000), and null removes either.
[status, body] = await call("PATCH", "/api/accounts/minh", { usageCaps: { dailyWeek: 20, daily5h: 100 } });
assert.equal(status, 200, JSON.stringify(body));
assert.deepEqual(body.data.usageCaps, { dailyWeek: 20, daily5h: 100 });
assert.ok("dailyUsed" in body.data.capState, "the card has the day's figures");
[status] = await call("PATCH", "/api/accounts/minh", { usageCaps: { dailyWeek: 101 } });
assert.equal(status, 400, "dailyWeek tops out at 100");
[status] = await call("PATCH", "/api/accounts/minh", { usageCaps: { daily5h: 1001 } });
assert.equal(status, 400, "daily5h tops out at 1000");
[status, body] = await call("PATCH", "/api/accounts/minh", { usageCaps: { dailyWeek: 100, daily5h: null } });
assert.equal(status, 200, JSON.stringify(body));
assert.equal(body.data.usageCaps, undefined, "both daily caps are off again");
console.log("[api] daily caps saved, validated and removed");

// An Antigravity account takes caps per model group; it is saved with the account.
sql(`INSERT INTO antigravity_accounts(id,label,home,status) VALUES('ag1','Gem (borrowed)','/nonexistent/ag1','active')`);
[status, body] = await call("PATCH", "/api/antigravity-accounts/ag1", { usageCaps: { groups: { claudeGpt: { weekly: 50, daily5h: 200 } } } });
assert.equal(status, 200, JSON.stringify(body));
assert.deepEqual(body.data.usageCaps, { groups: { claudeGpt: { weekly: 50, daily5h: 200 } } });
[status] = await call("PATCH", "/api/antigravity-accounts/ag1", { usageCaps: { groups: { cursor: { weekly: 50 } } } });
assert.equal(status, 400, "an unknown model group is refused");
[status] = await call("PATCH", "/api/antigravity-accounts/ag1", { usageCaps: { groups: { gemini: { fable: 50 } } } });
assert.equal(status, 400, "agy has no Fable window");
// The machine's own sign-in (`default`) takes caps like any other account. A scratch home has none until something
// detects it, so seed it; its caps are written the way the page writes them.
sql(`INSERT INTO antigravity_accounts(id,label,home,status) VALUES('default','Google','','active')`);
[status, body] = await call("PATCH", "/api/antigravity-accounts/default", { usageCaps: { groups: { gemini: { weekly: 80, dailyWeek: 25 } } } });
assert.equal(status, 200, JSON.stringify(body));
assert.deepEqual(body.data.usageCaps, { groups: { gemini: { weekly: 80, dailyWeek: 25 } } });
console.log("[api] Antigravity group caps saved and validated");

const browser = await chromium.launch({ executablePath: need("CHROME"), headless: true });
for (const [device, viewport] of [["desktop", { width: 1440, height: 900 }], ["phone-390", { width: 390, height: 844 }]]) {
  const ctx = await browser.newContext({ viewport, deviceScaleFactor: 2 });
  await ctx.addInitScript((t) => {
    try {
      localStorage.setItem("ppm-auth-token", t);
      localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", familiarity: null, goal: null, currentStep: null, completed: [], skipped: [], projectName: null, sessionId: null }));
    } catch { /* opaque origin */ }
  }, token);
  const page = await ctx.newPage();
  page.on("pageerror", (e) => console.log("[page error]", e.message));
  await page.goto(`${base}/?openSettings=accounts`);
  // Accounts are table rows (a two-line list on a phone); the caps block is in the opened row (a sheet on a phone).
  let lan;
  try {
    if (device === "desktop") await accountRow(page, "lan").locator('[data-testid="cap-reached-chip"]').waitFor({ timeout: 20_000 });
    lan = await openAccount(page, "lan");
  } catch (e) {
    await page.screenshot({ path: join(out, `fail-${device}.png`) }).catch(() => {});
    throw e;
  }
  if (device === "desktop") assert.equal(await accountRow(page, "lan").locator('[data-testid="cap-reached-chip"]').innerText(), "Cap reached · 95%");
  assert.match(await lan.locator('[data-testid="cap-held-back"]').innerText(), /^Held back from new turns\. Weekly resets/);
  assert.equal(await lan.locator('[data-testid="account-detail-limits"] [data-testid="usage-cap-tick"]').count(), 2, "a tick on the 5-hour and the weekly bar");
  assert.match(await lan.locator('[data-testid="account-usage-caps"]').innerText(), /Usage caps 5-hour 95% · Weekly 95%/);
  if (device === "desktop") {
    assert.equal(await accountRow(page, "minh").locator('[data-testid="cap-reached-chip"]').count(), 0);
    const minh = await openAccount(page, "minh");
    assert.match(await minh.locator('[data-testid="account-usage-caps"]').innerText(), /No usage caps/);
    lan = await openAccount(page, "lan");
  }

  // Button heights follow design-guidelines §3: 28px on a desktop, 26px on a phone.
  const edit = lan.locator('[data-testid="account-usage-caps"]').getByRole("button", { name: "Edit" });
  const h = (await edit.boundingBox())?.height;
  assert.equal(Math.round(h ?? 0), device === "desktop" ? 28 : 26, `${device} Edit button height`);

  await lan.scrollIntoViewIfNeeded();
  await page.waitForTimeout(300);
  await lan.screenshot({ path: join(out, `accounts-card-reached-cap-${device}.png`) });
  await page.screenshot({ path: join(out, `accounts-pane-${device}.png`) });

  await edit.click();
  const dialog = page.locator('[data-testid="account-usage-caps-dialog"]');
  await dialog.waitFor({ timeout: 10_000 });
  assert.equal(await dialog.locator("#cap-weekly").inputValue(), "95");
  await page.waitForTimeout(400);
  await page.screenshot({ path: join(out, `accounts-caps-dialog-${device}.png`) });
  // Lower the weekly cap to 90 through the dialog: the server keeps it.
  await dialog.getByRole("button", { name: "90%" }).nth(1).click();
  await dialog.getByRole("button", { name: "Save" }).click();
  await dialog.waitFor({ state: "detached", timeout: 10_000 });
  const saved = (await call("GET", "/api/accounts"))[1].data.find((a) => a.id === "lan");
  assert.deepEqual(saved.usageCaps, { session: 95, weekly: 90 }, `${device} dialog saved`);
  await call("PATCH", "/api/accounts/lan", { usageCaps: { weekly: 95 } });
  await ctx.close();
  console.log(`[ok] ${device}`);
}
{
  const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: 2 });
  await ctx.addInitScript((t) => {
    try {
      localStorage.setItem("ppm-auth-token", t);
      localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", familiarity: null, goal: null, currentStep: null, completed: [], skipped: [], projectName: null, sessionId: null }));
    } catch { /* opaque origin */ }
  }, token);
  const page = await ctx.newPage();
  page.on("pageerror", (e) => console.log("[page error]", e.message));
  await page.goto(base + "/?openSettings=accounts");
  await page.getByTestId("accounts-tab-antigravity").click();
  const ag = await openAccount(page, "ag1");
  const gpt = ag.locator('[data-testid="agy-caps-claudeGpt"]');
  assert.match(await gpt.innerText(), /Usage caps Weekly 50% · 5-hour per day 200%/);
  assert.match(await ag.locator('[data-testid="agy-caps-gemini"]').innerText(), /No usage caps/);
  await ag.scrollIntoViewIfNeeded();
  await ag.screenshot({ path: join(out, "accounts-card-antigravity-caps-desktop.png") });
  // Edit the Gemini group's caps through the dialog: only that group changes.
  await ag.locator('[data-testid="agy-caps-gemini"]').getByRole("button", { name: "Set caps" }).click();
  const dialog = page.locator('[data-testid="account-usage-caps-dialog"]');
  await dialog.waitFor({ timeout: 10_000 });
  await dialog.getByRole("button", { name: "80%" }).nth(1).click();
  await dialog.getByRole("button", { name: "Save" }).click();
  await dialog.waitFor({ state: "detached", timeout: 10_000 });
  const saved = (await call("GET", "/api/antigravity-accounts"))[1].data.accounts.find((a) => a.id === "ag1");
  assert.deepEqual(saved.usageCaps, { groups: { claudeGpt: { weekly: 50, daily5h: 200 }, gemini: { weekly: 80 } } });
  // The machine's own sign-in shows the same caps controls, and what the API stored for it.
  const own = await openAccount(page, "default");
  assert.match(await own.locator('[data-testid="agy-caps-gemini"]').innerText(), /Usage caps Weekly 80% · Weekly per day 25%/);
  assert.match(await own.locator('[data-testid="agy-caps-claudeGpt"]').innerText(), /No usage caps/);
  await ctx.close();
  console.log("[ok] antigravity group caps");
}
await browser.close();
console.log("account usage caps e2e: all checks passed");
process.exit(0);
