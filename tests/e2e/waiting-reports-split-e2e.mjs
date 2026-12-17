// Waiting counts in a real browser against an isolated Rust server (ppm/305).
// Checks shared project/total splits, expiry, desktop + 390px sizing, long-press and live dismissal.
// PPM_RS_BINARY=<exe> PPM_RS_WEB=<web build> PLAYWRIGHT_MODULE=<playwright-core/index.mjs>
// CHROME=<chrome> CLAUDE_CLI=<claude> PORT=<odd scratch port> node this-file.mjs <fresh out dir>
// CLAUDE_CLI enables the footer; its API points at a closed port, so no model is contacted.
// Without it the fixture checks the no-provider waiting list instead.
// Requires Node with node:sqlite. All DB access is inside the fresh scratch output folder.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { chmodSync, copyFileSync, mkdirSync, symlinkSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { pathToFileURL } from "node:url";

const out = resolve(process.argv[2] ?? assert.fail("out dir"));
const need = (k) => process.env[k] || assert.fail(k + " is not set");
const port = Number(need("PORT"));
assert.ok(port % 2 === 1 && ![3210, 8080, 8081, 8291, 3291].includes(port), "an odd scratch port");
const modulePath = need("PLAYWRIGHT_MODULE");
const { chromium } = await import(modulePath.startsWith("file:") ? modulePath : pathToFileURL(modulePath).href);

const home = join(out, "home"), rsHome = join(out, "rust"), bin = join(out, "bin"), alpha = join(out, "alpha");
for (const d of [home, rsHome, bin, alpha]) mkdirSync(d, { recursive: true });
writeFileSync(join(alpha, "README.md"), "# Alpha\n");
const executable = join(bin, process.platform === "win32" ? "ppm-server.exe" : "ppm-server");
copyFileSync(need("PPM_RS_BINARY"), executable);
chmodSync(executable, 0o755);
symlinkSync(need("PPM_RS_WEB"), join(bin, "web"), process.platform === "win32" ? "junction" : "dir");

const env = { HOME: home, PPM_RS_HOME: rsHome, PPM_RS_PORT: String(port), SHELL: "/bin/bash", LANG: "C.UTF-8", PATH: "/usr/bin:/bin" };
if (process.platform === "win32") Object.assign(env, { SystemRoot: process.env.SystemRoot, WINDIR: process.env.WINDIR, PATH: process.env.PATH, TEMP: home, TMP: home, USERPROFILE: home });
const cli = process.env.CLAUDE_CLI;
if (cli) Object.assign(env, { PPM_RS_CLAUDE_CLI: cli, ANTHROPIC_BASE_URL: "http://127.0.0.1:9", ANTHROPIC_API_KEY: "fixture-only-key", CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: "1" });
const server = spawn(executable, [], { cwd: out, env, windowsHide: true, stdio: ["ignore", "ignore", "ignore"] });
console.log(`Scratch server PID: ${server.pid}`);
process.on("exit", () => { try { process.kill(server.pid, "SIGTERM"); } catch { /* gone */ } });
const base = "http://127.0.0.1:" + port;
let browser;
try {
for (let i = 0; ; i++) {
  if (await fetch(base + "/api/health").then((r) => r.ok, () => false)) break;
  if (i > 300) assert.fail("server did not start");
  await new Promise((r) => setTimeout(r, 100));
}
const db = join(rsHome, "ppm-rs.db");
const sql = (q) => {
  const connection = new DatabaseSync(db);
  try {
    connection.exec("PRAGMA busy_timeout=5000");
    return /^SELECT/i.test(q) ? Object.values(connection.prepare(q).get())[0] : connection.exec(q);
  } finally { connection.close(); }
};
const token = sql("SELECT token FROM auth");
const call = async (method, path, body) => {
  const r = await fetch(base + path, { method, headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" }, body: body ? JSON.stringify(body) : undefined });
  return [r.status, await r.json().catch(() => null)];
};
assert.equal((await call("POST", "/api/projects", { path: alpha, name: "alpha" }))[0], 201);
const beta = join(out, "beta");
mkdirSync(beta, { recursive: true });
assert.equal((await call("POST", "/api/projects", { path: beta, name: "beta" }))[0], 201);
for (const intro of (await call("GET", "/api/feature-intros"))[1]?.data?.pending ?? []) {
  await call("POST", "/api/feature-intros/" + encodeURIComponent(intro.id) + "/answer", { answer: "off" });
}

// Three decisions and four reports the user has not dismissed, plus a dismissed report that must not count.
const cards = [
  ["needs_decision", "open", "Merge the login fix?"],
  ["needs_decision", "open", "Which icon set?"],
  ["urgent", "open", "The deploy failed twice"],
  ["done", "open", "Docs updated"],
  ["done", "open", "Release notes drafted"],
  ["failed", "open", "Benchmark could not run"],
  ["done", "open", "Flaky test fixed"],
  ["done", "dismissed", "Old report"],
];
const now = Date.now();
const esc = (s) => s.replaceAll("'", "''");
cards.forEach(([kind, status, title], i) => {
  const id = `00000000-0000-4000-8000-${String(i + 1).padStart(12, "0")}`;
  sql(`INSERT INTO assistant_cards(id,kind,project_key,title,body,payload_json,status,created_at,updated_at)
       VALUES('${id}','${kind}','${esc(i === 6 ? beta : alpha)}','${esc(title)}','Seeded for the e2e.','{}','${status}',${now - (10 - i) * 60000},${now - (10 - i) * 60000})`);
});
sql(`INSERT INTO assistant_cards(id,kind,project_key,title,body,payload_json,status,created_at,updated_at)
  VALUES('00000000-0000-4000-8000-000000000099','done','${esc(beta)}','Expired report','','{}','open',${now - 10 * 86400000},${now - 10 * 86400000})`);

const [, waiting] = await call("GET", "/api/assistant/waiting");
assert.deepEqual(waiting.data, { total: 7, byProject: { alpha: 6, beta: 1 }, decisions: 3, reports: 4,
  byProjectSplit: { alpha: { decisions: 3, reports: 3 }, beta: { decisions: 0, reports: 1 } } });
const [, open] = await call("GET", "/api/assistant/cards/open");
assert.equal(open.data.cards.length, 7);

browser = await chromium.launch({ executablePath: need("CHROME"), headless: true });
const pageErrors = [];
const page = async (opts) => {
  const ctx = await browser.newContext({ serviceWorkers: "block", ...opts });
  await ctx.addInitScript((t) => {
    try {
      if (window.top !== window) return;
      localStorage.setItem("ppm-auth-token", t);
      localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", familiarity: null, goal: null, currentStep: null, completed: [], skipped: [], projectName: null, sessionId: null }));
    } catch { /* opaque origin */ }
  }, token);
  const pg = await ctx.newPage();
  pg.on("pageerror", (e) => pageErrors.push(String(e)));
  return pg;
};
const waitFor = async (what, fn, ms = 45000) => {
  for (const until = Date.now() + ms; Date.now() < until;) {
    const v = await fn();
    if (v) return v;
    await new Promise((r) => setTimeout(r, 250));
  }
  assert.fail("timed out: " + what);
};

/** The chip (the Assistant's chat footer) or, with no AI provider, the waiting list's heading. */
async function check(pg, name, height) {
  await pg.goto(`${base}/project/alpha/assistant`);
  const chip = pg.locator("[data-waiting-dock]:visible").first();
  const list = pg.locator("[data-waiting-list]:visible h3").first();
  const which = await waitFor(name + " chip or list", async () =>
    ((await chip.count()) && "chip") || (!cli && (await list.count()) && "list"));
  if (which === "chip") {
    assert.equal(await chip.locator("[data-waiting-decisions]").innerText(), "3");
    assert.equal(await chip.locator("[data-waiting-reports]").innerText(), "4");
    // The computed height: the box is a little short while the chip fades in (a scale). design-guidelines rule 3:
    // 28px desktop and 26px on a phone.
    const { css, chat } = await chip.evaluate((el) => ({
      css: parseFloat(getComputedStyle(el).height),
      chat: (el.closest("[class*='@container']") ?? el.parentElement).getBoundingClientRect().width,
    }));
    assert.equal(css, height, `${name} chip height (chat ${chat}px)`);
    assert.equal(await chip.locator('[aria-label="Next waiting card"]').evaluate((el) => parseFloat(getComputedStyle(el).height)), height === 28 ? 24 : 22);
  } else {
    assert.equal(await list.locator("[data-waiting-decisions]").innerText(), "3");
    assert.equal(await list.locator("[data-waiting-reports]").innerText(), "4");
  }
  const parts = await pg.locator("[data-manager-chip-row]:visible [data-waiting-split]").evaluateAll((els) => els.map((el) => ({
    decisions: Number(el.querySelector("[data-waiting-decisions]").textContent),
    reports: Number(el.querySelector("[data-waiting-reports]").textContent),
  })));
  assert.equal(parts.reduce((n, p) => n + p.decisions, 0), 3);
  assert.equal(parts.reduce((n, p) => n + p.reports, 0), 4);
  const heights = await pg.locator("[data-manager-chip-row]:visible [data-manager-chip]")
    .evaluateAll((els) => els.map((el) => parseFloat(getComputedStyle(el).height)));
  assert.ok(heights.every((h) => h === height), `${name} project chip heights`);
  const explanation = pg.locator("[data-manager-chip-row]:visible [data-waiting-split]").first();
  assert.match(await explanation.getAttribute("title"), /Needs decision:.*Unread reports:.*not expired/);
  const colors = await explanation.evaluate((el) => ["decisions", "reports"].map((part) => getComputedStyle(el.querySelector(`[data-waiting-${part}]`)).color));
  assert.notEqual(colors[0], colors[1], "decisions and reports have distinct colours");
  // The standalone scratch binary has no bundled extension app. Close only its known fixture
  // notice, which otherwise covers the phone's project chips; all page errors still fail below.
  const fixtureNotice = pg.locator("[data-sonner-toast]").filter({ hasText: 'Extension "@ppm/ext-git-graph" failed to activate' });
  if (await fixtureNotice.count()) {
    await fixtureNotice.locator("[data-close-button]").click();
    await fixtureNotice.waitFor({ state: "hidden" });
  }
  await pg.screenshot({ path: join(out, `ppm-305-waiting-${name}.png`) });
  if (name === "phone") {
    await explanation.dispatchEvent("touchstart");
    await pg.waitForTimeout(650);
    assert.ok(await pg.getByText(/Unread reports:.*not expired/).count(), "long-press explanation is visible");
    await explanation.dispatchEvent("touchend");
    await pg.screenshot({ path: join(out, "ppm-305-waiting-phone-explanation.png") });
  }
  return which;
}

const desktop = await page({ viewport: { width: 1440, height: 900 } });
const shown = await check(desktop, "desktop", 28);
// The status bar's Assistant pill is one total and one dot (red: an urgent card waits); hovering it
// shows the same split the chip does.
const pill = desktop.locator("[data-assistant-status]").first();
assert.equal(await pill.locator("[data-assistant-entry-total]").innerText(), "7");
assert.equal(await pill.locator("[data-assistant-entry-dot]").getAttribute("data-assistant-entry-dot"), "red");
await pill.hover();
const popover = desktop.locator("[data-assistant-entry-popover]");
await popover.waitFor({ timeout: 10000 });
assert.equal(await popover.locator("[data-assistant-entry-row='decisions']").getAttribute("data-count"), "3");
assert.equal(await popover.locator("[data-assistant-entry-row='reports']").getAttribute("data-count"), "4");
await desktop.mouse.move(2, 2);
const phone = await page({ viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true });
await check(phone, "phone", 26);

// Dismissing a report takes it off the count on the open page, without a reload.
assert.equal((await call("POST", "/api/assistant/cards/00000000-0000-4000-8000-000000000004/dismiss", {}))[0], 200);
await waitFor("count after dismiss", async () => {
  const sel = shown === "chip" ? "[data-waiting-dock]:visible [data-waiting-split]" : "[data-waiting-list]:visible h3";
  return await desktop.locator(sel).first().locator("[data-waiting-reports]").innerText() === "3";
});
await waitFor("project counts after dismiss", async () => {
  const reports = await desktop.locator("[data-manager-chip-row]:visible [data-waiting-reports]")
    .evaluateAll((els) => els.reduce((n, el) => n + Number(el.textContent), 0));
  return reports === 3;
});
await desktop.screenshot({ path: join(out, "ppm-305-waiting-desktop-after-dismiss.png") });
assert.deepEqual(pageErrors, []);
console.log(`ok (${shown})`);
} finally {
  await browser?.close();
  server.kill();
  console.log(`Stopped scratch server PID: ${server.pid}`);
}
