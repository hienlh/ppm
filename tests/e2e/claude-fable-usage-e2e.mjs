// End-to-end check of the Fable line on Settings → Accounts → Claude, in a real browser against a scratch ppm-rs server.
// Two Claude accounts are stored with a usage reading of the shape the server itself stores after a usage read
// (`claude_usage::fetch_for_token`: `weeklyScoped` from Anthropic's `limits[]`, `limitResets` from `cedar_ember`):
// one whose Fable reset reports what Fable used of the week, one whose reset does not. Their tokens are not OAuth
// tokens, so the server never asks Anthropic about them: nothing leaves the machine.
//
// It checks that each card shows its "Weekly (Fable)" bar with, right under it, either "gives back ~31%" or that it
// cannot tell, and that no card runs past the Settings pane (they used to sit in a sideways scroller that cut the
// second one off mid-word). Pictures go to the out dir, desktop and a 390px phone.
//
//   PPM_RS_BINARY=<ppm-server> PPM_RS_WEB=<web build> PLAYWRIGHT_MODULE=<playwright-core>/index.mjs CHROME=<chrome> \
//   PORT=<free odd port> node tests/e2e/claude-fable-usage-e2e.mjs <out dir>
//
// Run it under `env -i`; the scratch home is the out dir. Needs Node 22.5+ (`node:sqlite`).
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createCipheriv, randomBytes } from "node:crypto";
import { chmodSync, copyFileSync, mkdirSync, symlinkSync, writeFileSync } from "node:fs";
import { DatabaseSync } from "node:sqlite";
import { dirname, join, resolve } from "node:path";
import { closeSheet, openAccount } from "./accounts-table-helpers.mjs";

const out = resolve(process.argv[2] ?? assert.fail("out dir"));
const need = (k) => process.env[k] || assert.fail(k + " is not set");
const port = Number(need("PORT"));
assert.ok(port % 2 === 1 && ![3210, 8080, 8081, 8291, 3291].includes(port), "an odd scratch port");
const { chromium } = await import(need("PLAYWRIGHT_MODULE"));

const home = join(out, "home"), rsHome = join(out, "rust"), bin = join(out, "bin");
for (const d of [home, rsHome, bin]) mkdirSync(d, { recursive: true });
copyFileSync(need("PPM_RS_BINARY"), join(bin, "ppm-server"));
chmodSync(join(bin, "ppm-server"), 0o755);
symlinkSync(need("PPM_RS_WEB"), join(bin, "web"));

// The key the server seals stored credentials with (`schedules::secrets`), written before it starts so the test can
// seal the two accounts' tokens the same way: AES-256-GCM, `iv:tag:ciphertext` in hex.
const key = randomBytes(32);
writeFileSync(join(rsHome, "account.key"), key.toString("hex"), { mode: 0o600 });
const seal = (text) => {
  const iv = randomBytes(12);
  const c = createCipheriv("aes-256-gcm", key, iv);
  const ct = Buffer.concat([c.update(text, "utf8"), c.final()]);
  return `${iv.toString("hex")}:${c.getAuthTag().toString("hex")}:${ct.toString("hex")}`;
};

const children = [];
process.on("exit", () => { for (const c of children) { try { process.kill(c.pid, "SIGTERM"); } catch { /* gone */ } } });
const env = {
  HOME: home, PPM_RS_HOME: rsHome, PPM_RS_PORT: String(port), SHELL: "/bin/bash", LANG: "C.UTF-8",
  PATH: [dirname(process.execPath), "/usr/bin", "/bin"].join(":"),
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
for (const intro of (await call("GET", "/api/feature-intros"))[1]?.data?.pending ?? []) {
  await call("POST", "/api/feature-intros/" + encodeURIComponent(intro.id) + "/answer", { answer: "off" });
}

const HOUR = 3_600_000;
const at = (ms) => new Date(Date.now() + ms).toISOString().replace(/\.\d+Z$/, "Z");
const bucket = (utilization, ms, hours) => ({ utilization, resetsAt: at(ms), resetsInMinutes: hours === 5 ? Math.ceil(ms / 60_000) : null, resetsInHours: hours === 5 ? null : Math.round(ms / HOUR * 100) / 100, windowHours: hours });
const grant = (id, percentUsed) => ({
  id, label: "Fable reset (December 2026)", kind: "fable", resetsLeft: 1, resetsTotal: 1, clears: ["seven_day_overage_included"], givesBackWeekly: true,
  paused: false, usableNow: false, useRequiresLimit: true, blocking: [], percentUsed, endsAt: at(20 * 24 * HOUR),
});
const reading = (fablePct, percentUsed, grantId) => ({
  lastFetchedAt: new Date().toISOString().replace(/\.\d+Z$/, "Z"),
  session: bucket(0.18, 2 * HOUR, 5),
  weekly: bucket(0.61, 66 * HOUR, 168),
  weeklyScoped: [{ label: "Fable", ...bucket(fablePct, 66 * HOUR, 168), resetsInMinutes: null }],
  limitResets: { grants: [grant(grantId, percentUsed)], atLimit: false, exhausted: [] },
});
{
  const db = new DatabaseSync(dbPath);
  // The server is already writing to this file (its usage sweep); without a wait the first insert can fail "database is locked".
  db.exec("PRAGMA busy_timeout = 10000");
  const add = (id, label, usage) => {
    db.prepare("INSERT INTO managed_accounts(provider,id,metadata,credentials) VALUES('claude',?,?,?)").run(
      id, JSON.stringify({ id, label, email: null, status: "active", cooldownUntil: null, priority: 0, totalRequests: 0, lastUsedAt: null, createdAt: Math.floor(Date.now() / 1000), reauthRequired: false }),
      seal(JSON.stringify({ accessToken: "fixture-not-an-oauth-token", refreshToken: "" })),
    );
    db.prepare("INSERT INTO managed_usage(account_id,usage) VALUES(?,?)").run(id, JSON.stringify(usage));
  };
  add("8d2f0a3e-0000-4000-8000-000000000001", "Work (Max)", reading(0.42, { seven_day_overage_included: 31 }, "0f8fad5b-d9cb-469f-a165-70867728950e"));
  add("8d2f0a3e-0000-4000-8000-000000000002", "Personal", reading(0.07, { five_hour: 18 }, "7c9e6679-7425-40de-944b-e07fc1f90ae7"));
  db.close();
}

const browser = await chromium.launch({ executablePath: need("CHROME"), headless: true });
const shoot = async (name, viewport) => {
  const ctx = await browser.newContext({ viewport, deviceScaleFactor: 2 });
  await ctx.addInitScript((t) => {
    try {
      localStorage.setItem("ppm-auth-token", t);
      localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", familiarity: null, goal: null, currentStep: null, completed: [], skipped: [], projectName: null, sessionId: null }));
    } catch { /* opaque origin */ }
  }, token);
  const page = await ctx.newPage();
  page.on("pageerror", (e) => console.log("[page error]", e.message));
  await page.goto(base + "/?openSettings=accounts");
  // Accounts are table rows (a two-line list on a phone); one opens at a time, and the Fable line is in its details
  // beside the account's Fable weekly bar.
  const rows = page.locator('[data-testid="account-row"], [data-testid="account-phone-row"]');
  await rows.first().waitFor({ timeout: 20_000 });
  const ids = await rows.evaluateAll((els) => els.map((e) => e.getAttribute("data-account-id")));
  assert.equal(ids.length, 2, "two accounts");
  const texts = [];
  let lastDetail;
  for (const id of ids) {
    const detail = await openAccount(page, id);
    const line = detail.locator('[data-testid="fable-reset-gives-back"]');
    await line.waitFor({ timeout: 10_000 });
    texts.push(await line.innerText());
    assert.equal(await detail.locator('[data-testid="account-limit"][data-window="fable"]').count(), 1, `${id}: the Fable weekly bar it speaks of`);
    // The details end inside what holds them: the Accounts pane on a desktop, the screen in a phone's bottom sheet.
    const fits = await detail.evaluate((el) => {
      const p = el.closest('[data-testid="accounts-pane"]');
      const a = el.getBoundingClientRect(), b = p ? p.getBoundingClientRect() : { left: 0, right: window.innerWidth };
      return a.left >= b.left - 1 && a.right <= b.right + 1;
    });
    assert.ok(fits, `${id}: details fit the pane`);
    lastDetail = detail;
    if (viewport.width <= 600) await closeSheet(page);
  }
  assert.deepEqual(texts.sort(), [
    "A Fable reset gives back ~31% of your weekly limit.",
    "Can't tell how much a Fable reset gives back: the usage read has no number for it.",
  ]);
  if (viewport.width <= 600) lastDetail = await openAccount(page, ids[ids.length - 1]);
  const lines = lastDetail.locator('[data-testid="fable-reset-gives-back"]');
  // A scratch server runs outside an install, so the bundled Git Graph extension's files are not beside it and it
  // toasts that it could not start. Not what this picture is about: close the toast with its own button.
  const toast = page.locator("[data-sonner-toast]", { hasText: "failed to activate" });
  await toast.first().waitFor({ timeout: 5_000 }).catch(() => {});
  for (const t of await toast.all()) await t.locator("[data-close-button], button[aria-label='Close toast']").first().click({ timeout: 2_000 }).catch(() => {});
  await toast.first().waitFor({ state: "detached", timeout: 3_000 }).catch(() => {});
  await lines.first().scrollIntoViewIfNeeded();
  await page.screenshot({ path: join(out, name), fullPage: false });
  console.log("shot", name);
  await ctx.close();
};
await shoot("fable-usage-desktop.png", { width: 1440, height: 900 });
await shoot("fable-usage-phone-390.png", { width: 390, height: 844 });
await browser.close();
console.log("claude-fable-usage-e2e: ok");
process.exit(0);
