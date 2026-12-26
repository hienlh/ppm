// End-to-end check of a Claude account added with a 1-year `claude setup-token` token in Settings → Accounts, against
// a scratch ppm-rs server. Such a token may not read Anthropic's usage endpoint, so its reading comes from a message's
// rate-limit headers (`source: "rateLimitHeaders"`): 5-hour and weekly only, no Fable. The card must say so, show a
// failed read instead of empty bars, and flag a usage cap it has no figure for as "Cap not checked" rather than treat
// the account as under it. Pictures (desktop and a 390px phone) go to the out dir.
//
//   PPM_RS_BINARY=<ppm-server> PPM_RS_WEB=<web build> PLAYWRIGHT_MODULE=<playwright-core>/index.mjs CHROME=<chrome> \
//   PORT=<free odd port> node tests/e2e/account-setup-token-usage-e2e.mjs <out dir>
//
// Seeds with the `sqlite3` CLI (Node 20 has no `node:sqlite`) and seals the fixture tokens the way
// `schedules/secrets.rs` does. The tokens are fakes and the server runs behind a dead proxy, so every usage read it
// makes fails without reaching Anthropic: that failure is what the "could not be read" lines show.
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { createCipheriv, randomBytes } from "node:crypto";
import { chmodSync, copyFileSync, mkdirSync, realpathSync, symlinkSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { accountRow, openAccount } from "./accounts-table-helpers.mjs";

mkdirSync(resolve(process.argv[2] ?? assert.fail("out dir")), { recursive: true });
const out = realpathSync(resolve(process.argv[2]));
const need = (k) => process.env[k] || assert.fail(k + " is not set");
const port = Number(need("PORT"));
assert.ok(port % 2 === 1 && ![3210, 3214, 8080, 8081, 8291, 3291].includes(port), "an odd scratch port");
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
const env = {
  HOME: home, PPM_RS_HOME: rsHome, PPM_RS_PORT: String(port), SHELL: "/bin/bash", LANG: "C.UTF-8",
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

const now = Date.now();
const iso = (ms) => new Date(ms).toISOString();
const account = (id, label, createdAt) => ({
  id, label, email: null, expiresAt: null, status: "active", cooldownUntil: null, priority: 0, totalRequests: 0, lastUsedAt: null,
  profileData: null, createdAt, grantedAt: null, refreshExpiresAt: null, reauthRequired: false,
});
// Tam: a 1-year token read from a message's headers (5-hour and weekly, no Fable), with a weekly and a Fable cap.
// Kim: a 1-year token never read yet, with a weekly cap.
for (const [id, label, n] of [["tam", "Tam (1-year token)", 1], ["kim", "Kim (1-year token)", 2]]) {
  sql(`INSERT INTO managed_accounts(provider,id,metadata,credentials) VALUES('claude',${q(id)},${q(JSON.stringify(account(id, label, n)))},${q(seal(JSON.stringify({ accessToken: `sk-ant-oat01-fixture-${id}`, refreshToken: "" })))})`);
}
const fromHeaders = {
  lastFetchedAt: iso(now - 2 * 60_000), source: "rateLimitHeaders",
  session: { utilization: 0.42, resetsAt: iso(now + 2 * 3_600_000), resetsInMinutes: 120, resetsInHours: null, windowHours: 5 },
  weekly: { utilization: 0.18, resetsAt: iso(now + 3 * 86_400_000), resetsInMinutes: null, resetsInHours: 72, windowHours: 168 },
};
sql(`INSERT INTO managed_usage(account_id,usage) VALUES('tam',${q(JSON.stringify(fromHeaders))})`);
sql(`UPDATE managed_accounts SET metadata=json_set(metadata,'$.usageCaps',json('{"weekly":95,"fable":90}')) WHERE id='tam'`);
let [status, body] = await call("PATCH", "/api/accounts/kim", { usageCaps: { weekly: 95 } });
assert.equal(status, 200, JSON.stringify(body));

const listed = (await call("GET", "/api/accounts"))[1].data;
const tam = listed.find((a) => a.id === "tam"), kim = listed.find((a) => a.id === "kim");
assert.equal(tam.capState.blocked, null, "an unchecked cap does not hold the account back");
assert.deepEqual(tam.capState.unchecked.map((u) => u.window), ["fable"], JSON.stringify(tam.capState));
assert.equal(tam.capState.unchecked[0].reason, "its last usage reading has no Fable weekly figure");
assert.deepEqual(kim.capState.unchecked.map((u) => [u.window, u.reason]), [["weekly", "no usage has been read yet"]]);
// A Settings refresh reads every account now; behind the dead proxy every read fails, and the failure is kept.
const usages = (await call("GET", "/api/accounts/usage?refresh=1"))[1].data;
for (const id of ["tam", "kim"]) {
  const row = usages.find((u) => u.accountId === id);
  assert.ok(row.usageError?.message, `${id}: the failed read is reported: ${JSON.stringify(row)}`);
}
assert.equal(usages.find((u) => u.accountId === "tam").usage.source, "rateLimitHeaders", "the last good reading is kept");
console.log("[api] unchecked caps and failed reads are reported");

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
  // Accounts are table rows (a two-line list on a phone): the chips are on the row, the rest in the opened row / sheet.
  let tamCard, kimCard;
  try {
    if (device === "desktop") {
      assert.equal(await accountRow(page, "tam").locator('[data-testid="cap-unchecked-chip"]').innerText({ timeout: 20_000 }), "Cap not checked");
      assert.equal(await accountRow(page, "tam").locator('[data-testid="cap-reached-chip"]').count(), 0);
      kimCard = await openAccount(page, "kim");
      assert.match(await kimCard.locator('[data-testid="usage-read-error"]').innerText(), /^Last usage read failed: /);
      assert.match(await kimCard.locator('[data-testid="cap-unchecked"]').innerText(), /^Weekly cap 95% not checked: no usage has been read yet\./);
      assert.equal(await kimCard.getByText("No usage data yet").count(), 0, "the reason replaces the empty-state line");
      await kimCard.scrollIntoViewIfNeeded();
      await page.waitForTimeout(200);
      await kimCard.screenshot({ path: join(out, `setup-token-card-unread-${device}.png`) });
    }
    tamCard = await openAccount(page, "tam");
    await tamCard.locator('[data-testid="usage-from-headers"]').waitFor({ timeout: 20_000 });
  } catch (e) {
    await page.screenshot({ path: join(out, `fail-${device}.png`) }).catch(() => {});
    throw e;
  }
  assert.match(await tamCard.locator('[data-testid="usage-from-headers"]').innerText(), /^1-year token: only 5-hour and weekly usage can be read/);
  assert.match(await tamCard.locator('[data-testid="cap-unchecked"]').innerText(), /^Fable weekly cap 90% not checked: its last usage reading has no Fable weekly figure\. PPM may spend past it\.$/);
  assert.match(await tamCard.locator('[data-testid="usage-read-error"]').innerText(), /^Last usage read failed: /);
  // Free resets cannot be read from headers, so none is claimed; the Fable cap set earlier stays listed and editable.
  assert.equal(await tamCard.locator('[data-testid="resets-section"]').count(), 0, "no resets section on a header reading");
  assert.match(await tamCard.locator('[data-testid="account-usage-caps"]').innerText(), /Usage caps Weekly 95% · Fable weekly 90%/);

  // Button heights follow design-guidelines §3: 28px on a desktop, 26px on a phone.
  const h = (await tamCard.locator('[data-testid="account-usage-caps"]').getByRole("button", { name: "Edit" }).boundingBox())?.height;
  assert.equal(Math.round(h ?? 0), device === "desktop" ? 28 : 26, `${device} Edit button height`);

  await tamCard.scrollIntoViewIfNeeded();
  await page.waitForTimeout(300);
  await tamCard.screenshot({ path: join(out, `setup-token-card-${device}.png`) });
  await page.screenshot({ path: join(out, `setup-token-accounts-pane-${device}.png`) });
  await ctx.close();
  console.log(`[ok] ${device}`);
}
await browser.close();
console.log("setup-token usage e2e: all checks passed");
process.exit(0);
