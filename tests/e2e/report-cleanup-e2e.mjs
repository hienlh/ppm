// Report cleanup (ppm/299) end to end in a real browser, against a scratch ppm-rs server:
//   1. reports the user never dismissed expire after 3 days: they leave the waiting counts (and come back at 0 = never);
//   2. "Dismiss old reports" on Waiting on you states the count from a dry run, dismisses only done/failed reports
//      (an old decision stays), and the toast's Undo brings the batch back — on a desktop (1440) and a phone (390);
//   3. Settings → PPM Assistant → Digest & quiet hours sets the expiry, and the server takes it.
// Buttons are measured against design-guidelines rule 3 (text 28/26 px, icon 24/22 px).
//
//   PPM_RS_BINARY=<ppm-server(.exe)> PPM_RS_WEB=<dist/web> PLAYWRIGHT_MODULE=<playwright-core>/index.mjs \
//   [CHROME=<chrome> | PLAYWRIGHT_CHANNEL=chrome] PORT=<free odd port> node tests/e2e/report-cleanup-e2e.mjs <out dir>
//
// The scratch home is the out dir (HOME and PPM_RS_HOME both inside it). Needs Node 22.5+ (node:sqlite).
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { copyFileSync, cpSync, mkdirSync, writeFileSync } from "node:fs";
import { randomUUID } from "node:crypto";
import { DatabaseSync } from "node:sqlite";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

const out = resolve(process.argv[2] ?? assert.fail("out dir"));
const need = (k) => process.env[k] || assert.fail(k + " is not set");
const port = Number(need("PORT"));
assert.ok(port % 2 === 1 && ![3210, 8080, 8081, 8291, 3291].includes(port), "an odd scratch port");
const shots = join(out, "shots");
const home = join(out, "home"), rsHome = join(out, "rust"), bin = join(out, "bin"), alpha = join(out, "alpha");
for (const d of [home, rsHome, bin, alpha, shots]) mkdirSync(d, { recursive: true });
writeFileSync(join(alpha, "README.md"), "# Alpha\n");
const exe = process.platform === "win32" ? "ppm-server.exe" : "ppm-server";
copyFileSync(need("PPM_RS_BINARY"), join(bin, exe));
cpSync(need("PPM_RS_WEB"), join(bin, "web"), { recursive: true });

const env = {
  ...(process.platform === "win32" ? { SystemRoot: process.env.SystemRoot, USERPROFILE: home, APPDATA: join(home, "AppData"), LOCALAPPDATA: join(home, "Local"), TEMP: join(out, "tmp"), TMP: join(out, "tmp") } : {}),
  HOME: home, PPM_RS_HOME: rsHome, PPM_RS_PORT: String(port), PATH: process.env.PATH, RUST_BACKTRACE: "1",
};
mkdirSync(join(out, "tmp"), { recursive: true });
const server = spawn(join(bin, exe), [], { cwd: out, env, stdio: ["ignore", "inherit", "inherit"] });
console.log("server pid", server.pid);
writeFileSync(join(out, "server.pid"), String(server.pid));
const stop = () => { try { process.kill(server.pid); } catch { /* gone */ } };
process.on("exit", stop);

const base = "http://127.0.0.1:" + port;
for (let i = 0; ; i++) {
  if (await fetch(base + "/api/health").then((r) => r.ok, () => false)) break;
  if (i > 600) assert.fail("server did not start");
  await new Promise((r) => setTimeout(r, 100));
}
// The server writes at start (migrations, its own rows): wait our turn rather than fail on its lock.
const db = new DatabaseSync(join(rsHome, "ppm-rs.db"), { timeout: 15000 });
db.exec("PRAGMA busy_timeout=15000");
const token = db.prepare("SELECT token FROM auth").get().token;
const call = async (method, path, body) => {
  const r = await fetch(base + path, { method, headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" }, body: body ? JSON.stringify(body) : undefined });
  const json = await r.json().catch(() => null);
  return [r.status, json];
};

// ── Seed: three old alpha reports, one old beta report, one fresh report, one old decision ─────────────────────────
db.prepare("INSERT INTO projects(name,path,sort_order) VALUES(?,?,0)").run("alpha", alpha);
const DAY = 86_400_000;
const now = Date.now();
const card = (kind, project, ageDays, title) => {
  const id = randomUUID();
  db.prepare("INSERT INTO assistant_cards(id,kind,project_key,title,body,payload_json,status,outbound,wake,created_at,updated_at) VALUES(?,?,?,?,?,?,'open','sent','none',?,?)")
    .run(id, kind, project === "alpha" ? alpha : null, title, "Report body.", JSON.stringify({ projectName: project }), now - ageDays * DAY, now - ageDays * DAY);
  return id;
};
const old = [card("done", "alpha", 10, "Deploy finished"), card("done", "alpha", 9, "Tests green"), card("failed", "alpha", 8, "Build failed"), card("failed", "beta", 12, "Sync failed")];
const fresh = card("done", "alpha", 0, "Fresh report");
const decision = card("needs_decision", "alpha", 10, "Pick a release date");
const status = (id) => db.prepare("SELECT status FROM assistant_cards WHERE id=?").get(id).status;
const results = [];
const check = (name, ok, detail = "") => { results.push({ name, ok, detail }); console.log(`${ok ? "PASS" : "FAIL"} ${name}${detail ? " — " + detail : ""}`); assert.ok(ok, name + " " + detail); };

// 1. Expiry: the 8–12 day old reports are out of the counts already; the decision and the fresh report count.
let [, w] = await call("GET", "/api/assistant/waiting");
check("expired reports leave the counts (default 3 days)", w.data.total === 2 && w.data.reports === 1, JSON.stringify(w.data));
let [, openAll] = await call("GET", "/api/assistant/cards/open?expired=1");
check("expired reports are still listed with ?expired=1", openAll.data.cards.length === 6);

// ── The browser ──────────────────────────────────────────────────────────────────────────────────────────────────
const { chromium } = await import(pathToFileURL(need("PLAYWRIGHT_MODULE")).href);
const browser = await chromium.launch({ headless: true, ...(process.env.CHROME ? { executablePath: process.env.CHROME } : { channel: process.env.PLAYWRIGHT_CHANNEL || "chrome" }) });
const seed = (ctx) => ctx.addInitScript((t) => {
  try {
    if (window.top !== window) return;
    localStorage.setItem("ppm-auth-token", t);
    localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", familiarity: null, goal: null, currentStep: null, completed: [], skipped: [], projectName: null, sessionId: null }));
  } catch { /* opaque origin */ }
}, token);
const height = async (loc) => Math.round((await loc.boundingBox()).height);
const why = async (loc) => JSON.stringify({ box: (await loc.boundingBox()).height, css: await loc.evaluate((e) => getComputedStyle(e).height), parent: await loc.evaluate((e) => `${e.parentElement?.tagName}.${e.parentElement?.className}`.slice(0, 160)) });

try {
  for (const [name, viewport, mobile] of [["desktop", { width: 1440, height: 1000 }, false], ["phone", { width: 390, height: 844 }, true]]) {
    const ctx = await browser.newContext({ serviceWorkers: "block", viewport, isMobile: mobile, hasTouch: mobile, deviceScaleFactor: mobile ? 3 : 1 });
    await seed(ctx);
    const pg = await ctx.newPage();
    const press = (loc) => (mobile ? loc.tap() : loc.click());
    await pg.goto(`${base}/project/alpha/assistant`);
    const opener = pg.locator("[data-dismiss-old-open]:visible").first();
    await opener.waitFor({ timeout: 45000 }).catch(async (e) => { await pg.screenshot({ path: join(shots, `${name}-missing.png`) }); throw e; });
    await pg.screenshot({ path: join(shots, `${name}-1-waiting.png`) });
    check(`${name}: icon button is ${mobile ? 22 : 24}px`, await height(opener) === (mobile ? 22 : 24), await why(opener));

    await press(opener);
    const days = pg.locator("[data-dismiss-days]:visible").first();
    await days.waitFor();
    await days.fill("7");
    const count = pg.locator("[data-dismiss-count]:visible").first();
    await pg.waitForFunction(() => document.querySelector("[data-dismiss-count]")?.getAttribute("data-dismiss-count") === "4", null, { timeout: 15000 });
    check(`${name}: the count is stated before acting`, /^4 reports older than 7 days across all projects will be dismissed\./.test(await count.innerText()), await count.innerText());
    const confirm = pg.locator("[data-dismiss-confirm]:visible").first();
    check(`${name}: confirm button is ${mobile ? 26 : 28}px`, await height(confirm) === (mobile ? 26 : 28), String(await height(confirm)));
    await pg.screenshot({ path: join(shots, `${name}-2-confirm.png`) });
    for (const id of old) check(`${name}: nothing changed before Confirm (${id.slice(0, 8)})`, status(id) === "open");

    await press(confirm);
    const toast = pg.getByText("Dismissed 4 reports").first();
    await toast.waitFor({ timeout: 15000 });
    await pg.screenshot({ path: join(shots, `${name}-3-dismissed.png`) });
    check(`${name}: the four old reports are dismissed`, old.every((id) => status(id) === "dismissed"));
    check(`${name}: the old decision stays`, status(decision) === "open");
    check(`${name}: the fresh report stays`, status(fresh) === "open");

    await press(pg.getByRole("button", { name: "Undo" }).first());
    await pg.getByText("Brought back 4 reports").first().waitFor({ timeout: 15000 });
    check(`${name}: Undo brings the batch back`, old.every((id) => status(id) === "open"));
    await ctx.close();
  }

  // 3. The setting, from the pane (phone and desktop screenshots), then the counts follow it.
  for (const [name, viewport, mobile] of [["desktop", { width: 1440, height: 1000 }, false], ["phone", { width: 390, height: 844 }, true]]) {
    const ctx = await browser.newContext({ serviceWorkers: "block", viewport, isMobile: mobile, hasTouch: mobile, deviceScaleFactor: mobile ? 3 : 1 });
    await seed(ctx);
    const pg = await ctx.newPage();
    await pg.goto(`${base}/?openSettings=assistant`);
    const tab = pg.locator('[data-testid="assistant-settings-tab-digest"]:visible').first();
    await tab.waitFor({ timeout: 45000 }).catch(async (e) => { await pg.screenshot({ path: join(shots, `${name}-settings-missing.png`) }); throw e; });
    await (mobile ? tab.tap() : tab.click());
    const field = pg.locator("[data-report-expiry-days]:visible").first();
    await field.waitFor({ timeout: 15000 });
    await field.scrollIntoViewIfNeeded();
    check(`${name}: the expiry field is ${mobile ? 26 : 28}px tall`, await height(field) === (mobile ? 26 : 28), String(await height(field)));
    const value = name === "desktop" ? "0" : "30";
    await field.fill(value);
    await field.press("Enter");
    await pg.waitForFunction(async ({ b, t, v }) => {
      const r = await fetch(b + "/api/assistant/settings", { headers: { Authorization: "Bearer " + t } });
      return (await r.json()).data.settings.report_expiry_days === v;
    }, { b: base, t: token, v: Number(value) }, { timeout: 15000, polling: 500 });
    await pg.screenshot({ path: join(shots, `${name}-4-setting.png`) });
    [, w] = await call("GET", "/api/assistant/waiting");
    // 0 = never: every open report counts again. 30 days: the 8–12 day old reports count too.
    check(`${name}: expiry ${value} → the old reports count again`, w.data.total === 6 && w.data.reports === 5, JSON.stringify(w.data));
    await ctx.close();
  }
  // Back to 3 through the route: they leave the counts once more.
  await call("PUT", "/api/assistant/settings", { report_expiry_days: 3 });
  [, w] = await call("GET", "/api/assistant/waiting");
  check("expiry 3 again → out of the counts", w.data.total === 2, JSON.stringify(w.data));
} finally {
  await browser.close();
  writeFileSync(join(out, "results.json"), JSON.stringify(results, null, 2));
  stop();
}
console.log(`ALL ${results.length} CHECKS PASSED`);
