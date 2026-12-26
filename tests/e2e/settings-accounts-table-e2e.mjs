// End-to-end check of Settings → Accounts as a compact table (ppm/502, option A), against a scratch ppm-rs server:
// the four-cell summary, one row per account in the order chats try them, exact reset times, a row opening in place,
// the ⋯ menu, the running-chats chip, Move up and the on/off switch through the real routes, the 1024 and 900 px
// Settings windows (columns folding into chips), the 390 px phone list with its bottom sheet, the Antigravity tab,
// and the accounts line on the AI Provider page. Pictures go to the out dir.
//
//   PPM_RS_BINARY=<ppm-server> PPM_RS_WEB=<web build> PLAYWRIGHT_MODULE=<playwright-core>/index.mjs CHROME=<chrome> \
//   PORT=<free odd port> node tests/e2e/settings-accounts-table-e2e.mjs <out dir>
//
// Seeds with the `sqlite3` CLI and seals the fixture tokens as `account-usage-caps-e2e.mjs` does. The tokens are fakes
// and the server runs behind a dead proxy, so nothing reaches Anthropic. Which chats run is the live chat list, which a
// scratch server has none of, so the page's GET /api/accounts/running-chats is answered by the test (the route itself
// is covered by `accounts::running_chats` tests).
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { createCipheriv, randomBytes } from "node:crypto";
import { chmodSync, copyFileSync, mkdirSync, realpathSync, symlinkSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";

mkdirSync(resolve(process.argv[2] ?? assert.fail("out dir")), { recursive: true });
const out = realpathSync(resolve(process.argv[2]));
const need = (k) => process.env[k] || assert.fail(k + " is not set");
const port = Number(need("PORT"));
assert.ok(port % 2 === 1 && ![3210, 8080, 8081, 8291, 3291].includes(port), "an odd scratch port");
const { chromium } = await import(need("PLAYWRIGHT_MODULE"));

const home = join(out, "home"), rsHome = join(out, "rust"), bin = join(out, "bin"), shots = join(out, "shots");
for (const d of [home, rsHome, bin, shots]) mkdirSync(d, { recursive: true });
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

// The design's seven Claude accounts (designs/settings-accounts-va-ai-provider/acct-kit.js), times relative to now.
const now = Date.now();
const iso = (ms) => new Date(ms).toISOString();
const H = 3_600_000, D = 86_400_000;
const account = (id, label, priority, extra = {}) => ({
  id, label, email: `${id}@example.com`, expiresAt: Math.floor((now + 30 * D) / 1000), status: "active", cooldownUntil: null, priority,
  totalRequests: 0, lastUsedAt: null, profileData: null, createdAt: 10 - priority, grantedAt: null, refreshExpiresAt: null, reauthRequired: false, ...extra,
});
const win = (u, resetMs, hours) => ({ utilization: u, resetsAt: resetMs ? iso(now + resetMs) : "", resetsInMinutes: null, resetsInHours: null, windowHours: hours });
const grant = (kind, left, endsMs, usableNow = false) => ({
  id: `${kind}-g`, label: kind, kind, resetsLeft: left, resetsTotal: left, endsAt: iso(now + endsMs), clears: [], givesBackWeekly: false,
  paused: false, usableNow, useRequiresLimit: true, blocking: [], percentUsed: {},
});
const usage = (s, w, f, resets = []) => ({
  lastFetchedAt: iso(now - 60_000),
  session: win(s, s ? 3 * H : 0, 5), weekly: win(w, 4 * D, 168),
  weeklyScoped: [{ label: "Fable", ...win(f, 4 * D, 168) }],
  ...(resets.length ? { limitResets: { grants: resets, atLimit: w >= 1, exhausted: w >= 1 ? ["seven_day"] : [] } } : {}),
});
const seeds = [
  ["work", "Work Max", 6, {}, usage(0.12, 0.34, 0.08, [grant("fable", 1, 11 * D)])],
  ["studio", "Studio", 5, {}, usage(0.86, 0.72, 0, [grant("full", 1, 6 * D)])],
  ["lab", "Lab", 4, {}, usage(0, 0.03, 0)],
  ["night", "Night shift", 3, {}, { ...usage(0.4, 1, 0.61, [grant("weekly", 2, 10 * D, true)]), weekly: win(1, 10 * H, 168) }],
  ["oldpro", "Old Pro", 2, { reauthRequired: true }, null],
  ["teamb", "Team B", 1, {}, null],
  ["spare", "Spare", 0, { status: "disabled" }, usage(0, 0.18, 0)],
];
for (const [id, label, priority, extra, u] of seeds) {
  sql(`INSERT INTO managed_accounts(provider,id,metadata,credentials) VALUES('claude',${q(id)},${q(JSON.stringify(account(id, label, priority, extra)))},${q(seal(JSON.stringify({ accessToken: `sk-ant-oat01-fixture-${id}`, refreshToken: `rt-fixture-${id}` })))})`);
  if (u) sql(`INSERT INTO managed_usage(account_id,usage) VALUES(${q(id)},${q(JSON.stringify(u))})`);
}
sql(`INSERT INTO antigravity_accounts(id,label,home,status) VALUES('ag1','Gem','/nonexistent/ag1','active')`);
sql(`INSERT INTO antigravity_accounts(id,label,home,status) VALUES('default','Google','','active')`);
const listed = (await call("GET", "/api/accounts"))[1].data;
assert.equal(listed.length, 7, "seven Claude accounts");
console.log("[seed] 7 Claude accounts, 2 Antigravity accounts");

const runningChats = { items: ["QL PPM", "ppm/495 · settings design", "Nightly build check"].map((title, i) => ({ provider: "claude", accountId: "work", sessionId: `chat-${i}`, project: "ppm", title })) };
const DATE_TIME = /^(Mon|Tue|Wed|Thu|Fri|Sat|Sun) \d{1,2} [A-Z][a-z]{2} \d{2}:\d{2}$/;

const browser = await chromium.launch({ executablePath: need("CHROME"), headless: true });
async function open(viewport, path) {
  const ctx = await browser.newContext({ viewport, deviceScaleFactor: 2 });
  await ctx.addInitScript((t) => {
    try {
      localStorage.setItem("ppm-auth-token", t);
      localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", familiarity: null, goal: null, currentStep: null, completed: [], skipped: [], projectName: null, sessionId: null }));
    } catch { /* opaque origin */ }
  }, token);
  const page = await ctx.newPage();
  page.on("pageerror", (e) => console.log("[page error]", e.message));
  await page.route("**/api/accounts/running-chats", (route) => route.fulfill({ json: { ok: true, data: runningChats } }));
  await page.goto(base + path, { waitUntil: "load" });
  return { ctx, page };
}
const shot = (page, name) => page.screenshot({ path: join(shots, name + ".png") });
// Whatever fails, the page as it stood is kept.
let failPage = null;
process.on("uncaughtException", async (e) => {
  console.error(e);
  if (failPage) await failPage.screenshot({ path: join(shots, "fail.png") }).catch(() => {});
  process.exit(1);
});
const noSideScroll = async (page) => page.locator('[data-testid="accounts-table"]').evaluate((el) => el.scrollWidth <= el.clientWidth + 1);

// ── Desktop: the Settings window maximized, then the window narrowed to 1024 and 900 px ──
{
  const { ctx, page } = await open({ width: 1440, height: 900 }, "/?openSettings=accounts");
  failPage = page;
  const table = page.locator('[data-testid="accounts-table"][data-provider="claude"]');
  await table.locator('[data-testid="account-row"]').first().waitFor({ timeout: 20_000 });
  // Maximize the Settings window (Alt+Enter on its title bar), so its width follows the viewport.
  const bar = page.getByRole("toolbar", { name: "Settings title bar" });
  await bar.focus();
  await page.keyboard.press("Alt+Enter");
  await page.waitForTimeout(600);
  const tableWidth = async () => Math.round(await table.evaluate((el) => el.clientWidth));
  console.log("[1440] table width", await tableWidth());
  assert.equal(await table.getAttribute("data-tier"), "wide", "1440: every column");
  assert.equal(await page.getByTestId("accounts-summary-usable").innerText().then((t) => t.split("\n")[0].trim().startsWith("3 of 7")), true, "summary: 3 of 7 usable");
  assert.match(await page.getByTestId("accounts-summary-needs").innerText(), /^2/, "summary: 2 need you");
  const states = await table.locator('[data-testid="account-row"]').evaluateAll((rows) => rows.map((r) => `${r.getAttribute("data-account-id")}:${r.getAttribute("data-state")}`));
  assert.deepEqual(states, ["work:ready", "studio:near", "lab:ready", "night:held", "oldpro:relogin", "teamb:unknown", "spare:off"], "rows by priority, each in its state");
  assert.deepEqual(await table.locator('[data-testid="account-rank"]').allInnerTexts(), ["1", "2", "3", "4", "5", "6", "7"]);
  const workWeek = (await table.locator('[data-account-id="work"] [data-testid="account-window-week"]').innerText()).split("\n").pop().trim();
  assert.match(workWeek, DATE_TIME, "an exact reset date-time in the cell");
  assert.match(await table.locator('[data-account-id="night"]').innerText(), /Held until/);
  assert.ok(await noSideScroll(page), "1440: no sideways scroll");

  const chip = table.locator('[data-account-id="work"] [data-testid="account-chats-chip"]');
  assert.equal((await chip.innerText()).trim(), "3");
  assert.equal(Math.round((await chip.boundingBox()).height), 28, "chats chip 28px on a desktop");
  await shot(page, "accounts-1440");

  await chip.click();
  assert.equal(await page.getByTestId("account-running-chat").count(), 3, "the chip lists the running chats");
  await shot(page, "accounts-1440-chats-menu");
  await page.keyboard.press("Escape");

  await page.getByTestId("accounts-more").click();
  for (const k of ["export", "import", "token-test", "read-all"]) assert.equal(await page.getByTestId("accounts-more-" + k).count(), 1, "⋯ has " + k);
  await shot(page, "accounts-1440-more-menu");
  await page.keyboard.press("Escape");

  await table.locator('[data-account-id="night"] [data-testid="account-open"]').click();
  const detail = page.locator('[data-testid="account-detail"][data-account-id="night"]');
  await detail.waitFor({ timeout: 5_000 });
  assert.match(await detail.getByTestId("account-hold").innerText(), /On hold until/);
  assert.match(await detail.innerText(), /Refresh usage/);
  await shot(page, "accounts-1440-night-open");

  // Move Lab up through the real route: it joins Studio's rank (no whole number left between 5 and 6).
  await table.locator('[data-account-id="lab"] [data-testid="account-open"]').click();
  await page.locator('[data-testid="account-detail"][data-account-id="lab"] [data-testid="account-move-up"]').click();
  await page.waitForTimeout(800);
  assert.equal((await call("GET", "/api/accounts"))[1].data.find((a) => a.id === "lab").priority, 5, "Move up saved priority 5");
  await call("PATCH", "/api/accounts/lab", { priority: 4 });

  // The switch goes through the real route and does not open the row.
  await table.locator('[data-account-id="spare"] [data-testid="account-switch"]').click();
  await page.waitForTimeout(800);
  assert.equal((await call("GET", "/api/accounts"))[1].data.find((a) => a.id === "spare").status, "active", "Spare switched on");
  await call("PATCH", "/api/accounts/spare", { status: "disabled" });
  console.log("[ok] 1440");

  // The design's 1024 and 900 px are the Settings *window's* widths: the app's own sidebar sits beside the maximized
  // window, so the viewport is set to whatever makes the window that wide.
  await page.keyboard.press("Escape"); // close the row opened above
  const header = table.locator('div[aria-hidden="true"]').first();
  const settingsWindow = page.locator('[data-window-kind="settings"]');
  const windowWidth = async () => Math.round(await settingsWindow.evaluate((el) => el.getBoundingClientRect().width));
  for (const [w, tier] of [[1024, "mid"], [900, "narrow"]]) {
    for (let i = 0, vw = w + (1440 - (await windowWidth())); i < 3; i++) {
      await page.setViewportSize({ width: vw, height: 800 });
      await page.waitForTimeout(500);
      const got = await windowWidth();
      if (got === w) break;
      vw += w - got;
    }
    console.log(`[${w}] window width`, await windowWidth(), "table width", await tableWidth());
    assert.ok(Math.abs((await windowWidth()) - w) <= 2, `the Settings window is ${w} px wide`);
    assert.equal(await table.getAttribute("data-tier"), tier, `${w}: ${tier} columns`);
    assert.doesNotMatch(await header.innerText(), /Fable/i, `${w}: Fable moves into the opened row`);
    assert.doesNotMatch(await header.innerText(), /Chats/i, `${w}: no Chats column`);
    assert.equal(await table.locator('[data-account-id="work"] [data-testid="account-chats-chip"]').count(), 1, `${w}: chats under the name`);
    // Every name stays readable: none squeezed to nothing by the chips beside it.
    for (const width of await table.locator('[data-testid="account-name"]').evaluateAll((els) => els.map((e) => e.getBoundingClientRect().width))) {
      assert.ok(width >= 40, `${w}: a name is ${width}px wide`);
    }
    if (tier === "narrow") {
      assert.ok(await table.locator('[data-account-id="night"] [data-testid="account-resets-chip"]').count() === 1, "900: free resets as a chip");
      assert.equal(await page.getByTestId("accounts-summary").getAttribute("data-compact"), "1", "900: summary 2 × 2");
    }
    assert.ok(await noSideScroll(page), `${w}: no sideways scroll`);
    await shot(page, `accounts-${w}`);
    console.log(`[ok] ${w}`);
  }

  // Antigravity tab: the same table; the machine's own sign-in cannot be removed here.
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.getByTestId("accounts-tab-antigravity").click();
  const ag = page.locator('[data-testid="accounts-table"][data-provider="antigravity"]');
  await ag.locator('[data-account-id="ag1"]').first().waitFor({ timeout: 20_000 });
  await ag.locator('[data-account-id="default"] [data-testid="account-open"]').click();
  assert.equal(await page.locator('[data-testid="account-detail"][data-account-id="default"] [data-testid="account-remove"]').count(), 0, "~/.gemini has no Remove");
  await shot(page, "accounts-1440-antigravity");
  console.log("[ok] antigravity tab");
  await ctx.close();
}

// ── Phone 390 px: two-line rows, details in a bottom sheet, Add account at the bottom ──
{
  const { ctx, page } = await open({ width: 390, height: 844 }, "/?openSettings=accounts");
  failPage = page;
  const list = page.getByTestId("accounts-phone-list");
  try { await list.waitFor({ timeout: 20_000 }); } catch (e) { await shot(page, "fail-phone"); throw e; }
  await page.waitForTimeout(500);
  assert.equal(await page.getByTestId("account-phone-row").count(), 7);
  assert.equal(Math.round((await page.locator('[data-testid="account-phone-row"][data-account-id="work"] [data-testid="account-chats-chip"]').boundingBox()).height), 26, "chats chip 26px on a phone");
  const add = await page.getByTestId("accounts-add").boundingBox();
  assert.ok(add.y > 844 * 0.6, `Add account in the bottom third (y=${add.y})`);
  await shot(page, "accounts-390");
  await page.locator('[data-testid="account-phone-row"][data-account-id="night"]').click();
  const sheet = page.getByTestId("account-sheet");
  await sheet.waitFor({ timeout: 5_000 });
  assert.match(await sheet.innerText(), /On hold until/);
  await page.waitForTimeout(400);
  await shot(page, "accounts-390-sheet");
  console.log("[ok] 390");
  await ctx.close();
}

// ── AI Provider page: the accounts line says what the summary says and opens the Accounts tab ──
{
  const { ctx, page } = await open({ width: 1440, height: 900 }, "/?openSettings=ai-provider");
  failPage = page;
  const line = page.getByTestId("accounts-status-callout");
  await line.waitFor({ timeout: 20_000 });
  await page.waitForTimeout(800);
  assert.match(await line.innerText(), /Claude accounts: 3 of 7 usable\./);
  await shot(page, "ai-provider-1440");
  await page.getByTestId("accounts-status-open").click();
  await page.getByTestId("accounts-pane").waitFor({ timeout: 10_000 });
  assert.equal(await page.getByTestId("accounts-pane").getAttribute("data-provider"), "claude");
  console.log("[ok] AI Provider line");
  await ctx.close();
}

await browser.close();
console.log("settings accounts table e2e: all checks passed");
process.exit(0);
