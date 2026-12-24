// Snooze on Waiting on you cards (ppm/468), desktop 1280 px and phone 390 px, on a scratch server.
//
// The page is this branch's web (Vite dev), its API a scratch Rust PPM (a copy of a built `ppm` binary, scratch
// PPM_RS_HOME, HOME and USERPROFILE, never the live folders). The card list and the snooze routes are answered in the
// browser (`page.route`), so the screens can be checked before this branch's server is built; once it is, run with
// SNOOZE_LIVE_API=1 to send the snooze routes to the server instead.
//
// Usage (PowerShell):
//   $env:PORT=18467; $env:VITE_PORT=5291; $env:PLAYWRIGHT_MODULE="<playwright-core index.mjs>"; $env:CHROME="<chrome.exe>"
//   $env:PPM_RS_BINARY="<ppm.exe>"; node tests/e2e/waiting-card-snooze-e2e.mjs <out dir>
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { copyFileSync, mkdirSync } from "node:fs";
import { basename, join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { DatabaseSync } from "node:sqlite";

const out = resolve(process.argv[2] ?? assert.fail("out dir"));
const need = (k) => process.env[k] || assert.fail(k + " is not set");
const port = Number(need("PORT")), vitePort = Number(need("VITE_PORT"));
assert.ok(port % 2 === 1 && ![3210, 8080, 8081, 8291, 3291, 8451].includes(port), "an odd scratch port");
const { chromium } = await import(pathToFileURL(need("PLAYWRIGHT_MODULE")).href);
const repo = resolve(import.meta.dirname, "..", "..");

const home = join(out, "home"), rsHome = join(out, "rust"), bin = join(out, "bin");
for (const d of [home, rsHome, bin]) mkdirSync(d, { recursive: true });
// A `ppm-server` binary (a lane's cross build) serves on PPM_RS_PORT with no arguments; the `ppm` CLI binary takes `__serve__`.
const serverOnly = basename(need("PPM_RS_BINARY")).startsWith("ppm-server");
const executable = join(bin, basename(need("PPM_RS_BINARY")));
copyFileSync(need("PPM_RS_BINARY"), executable);
const env = { PPM_RS_HOME: rsHome, PPM_HOME: rsHome, PPM_RS_PORT: String(port), HOME: home, USERPROFILE: home, TEMP: home, TMP: home, SystemRoot: process.env.SystemRoot, WINDIR: process.env.WINDIR, PATH: process.env.PATH };
const children = [];
const server = spawn(executable, serverOnly ? [] : ["__serve__", String(port), "127.0.0.1"], { cwd: out, env, windowsHide: true, stdio: "ignore" });
children.push(server);
console.log(`Scratch server PID ${server.pid}`);
const vite = spawn(process.execPath, [join(repo, "node_modules", "vite", "bin", "vite.js"), "--port", String(vitePort), "--strictPort", "--host", "127.0.0.1"],
  { cwd: repo, env: { ...process.env, PPM_DEV_API: `http://127.0.0.1:${port}` }, windowsHide: true, stdio: "ignore" });
children.push(vite);
console.log(`Vite PID ${vite.pid}`);
// Only the processes this script started, by their own PIDs.
const stop = () => { for (const c of children) { try { process.kill(c.pid); } catch { /* gone */ } } };
process.on("exit", stop);

const api = `http://127.0.0.1:${port}`, page_ = `http://127.0.0.1:${vitePort}`;
const waitFor = async (url, what) => {
  for (let i = 0; ; i++) {
    if (await fetch(url).then(r => r.status < 500, () => false)) return;
    if (i > 600) assert.fail(what + " did not start");
    await new Promise(r => setTimeout(r, 200));
  }
};
let browser;
try {
  await waitFor(api + "/api/health", "the scratch server");
  await waitFor(page_ + "/", "Vite");
  const db = new DatabaseSync(join(rsHome, "ppm-rs.db"));
  const token = db.prepare("SELECT token FROM auth").get().token;
  db.close();

  // Thu 24 Dec 2026 15:30 in London is what the menus read; the times come from the (mocked) server in that zone.
  const now = Date.now(), MIN = 60_000, HOUR = 60 * MIN;
  const id = n => `00000000-0000-4000-8000-${String(n).padStart(12, "0")}`;
  const card = (n, kind, title, extra = {}) => ({
    id: id(n), kind, title, body: extra.body ?? "", projectName: extra.project ?? "ppm", projectKey: "/p/ppm", sessionId: "mgr",
    payload: extra.payload ?? {}, status: "open", answer: null, outbound: "sent", createdAt: now - (extra.age ?? 30) * MIN, updatedAt: now,
    provenance: `Written by the ${extra.project ?? "ppm"} manager AI`, ...extra.fields,
  });
  const deploy = card(1, "needs_decision", "Deploy 0.28.0 to the office PC now?", { age: 12, body: "The release candidate passed the rules gate and the Mac lanes. The office PC is idle. Installing restarts PPM there for about a minute.",
    payload: { rev: 1, options: [{ id: "now", label: "Deploy now" }, { id: "tonight", label: "Tonight" }] } });
  const approval = card(2, "approval", "Run `cargo test -p ppm-server` on the Mac", { age: 8, payload: { requestId: "r1", expiresAt: now + 40 * MIN, deciding: { kind: "command", title: "Run tests", facts: [], text: "cargo test -p ppm-server", complete: true } } });
  const question = card(3, "question", "Pick the reviewer for NX-2231", { project: "nxsys", age: 60, payload: { requestId: "q1", questions: [{ id: "who", header: "Reviewer", question: "Who reviews it?", options: [{ label: "Thăng" }, { label: "Vincent" }] }] } });
  const done = card(4, "done", "Release notes drafted", { age: 120, body: "Drafted the 0.28.0 notes in CHANGELOG.md." });
  const failed = card(5, "failed", "Mac lane build failed", { age: 180, body: "cargo test failed in ppm-walk." });
  let open = [deploy, approval, question, done, failed];
  let snoozed = [
    card(6, "budget", "Budget: Codex at 82% this week", { fields: { snoozedUntil: now + 3.5 * HOUR, snoozedAt: now - 20 * MIN, snoozeBy: "user" } }),
    card(7, "done", "Payroll import finished", { project: "nxsys", fields: { snoozedUntil: now + 3 * 24 * HOUR, snoozedAt: now - 2 * HOUR, snoozeBy: "user" } }),
  ];
  const clock = ms => new Date(ms).toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit", hourCycle: "h23" });
  const choicesFor = c => {
    const list = [
      { id: "1h", at: now + HOUR, label: "In 1 hour", detail: clock(now + HOUR) },
      { id: "3h", at: now + 3 * HOUR, label: "In 3 hours", detail: clock(now + 3 * HOUR) },
      { id: "evening", at: now + 3.5 * HOUR, label: "This evening", detail: "19:00" },
      { id: "tomorrow", at: now + 18 * HOUR, label: "Tomorrow morning", detail: "Fri 09:00" },
      { id: "monday", at: now + 90 * HOUR, label: "Monday morning", detail: "Mon 28 Dec 09:00" },
    ];
    const expires = c.payload.expiresAt ?? null;
    const marked = list.map(x => ({ ...x, afterDeadline: expires !== null && x.at > expires }));
    if (expires !== null) marked.unshift({ id: "before_deadline", at: expires - 10 * MIN, label: "10 min before it expires", detail: clock(expires - 10 * MIN), afterDeadline: false });
    return { choices: marked, expiresAt: expires, zone: Intl.DateTimeFormat().resolvedOptions().timeZone };
  };
  const counts = () => {
    const reports = open.filter(c => c.kind === "done" || c.kind === "failed").length;
    return { total: open.length, decisions: open.length - reports, reports, byProject: Object.fromEntries([...new Set(open.map(c => c.projectName))].map(p => [p, open.filter(c => c.projectName === p).length])) };
  };
  const live = process.env.SNOOZE_LIVE_API === "1";
  if (live) {
    // This branch's server: the cards go into its scratch database, and it answers the list, the counts and every snooze.
    const seed = new DatabaseSync(join(rsHome, "ppm-rs.db"));
    seed.exec("PRAGMA busy_timeout=5000");
    const insert = seed.prepare(`INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,outbound,wake,created_at,updated_at,snoozed_until,snoozed_at,snooze_by)
      VALUES(?,?,?,?,?,?,?,'open','sent','none',?,?,?,?,?)`);
    for (const c of [...open, ...snoozed]) {
      insert.run(c.id, c.kind, "/p/" + c.projectName, c.sessionId, c.title, c.body, JSON.stringify({ ...c.payload, projectName: c.projectName }),
        c.createdAt, c.updatedAt, c.snoozedUntil ?? null, c.snoozedAt ?? null, c.snoozeBy ?? null);
    }
    seed.close();
  }
  const routes = async ctx => {
    const json = (route, data) => route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({ ok: true, data }) });
    if (live) return;
    await ctx.route("**/api/assistant/waiting", route => json(route, counts()));
    await ctx.route("**/api/assistant/cards/open**", route => {
      const snoozedList = new URL(route.request().url()).searchParams.get("snoozed") === "1";
      return json(route, snoozedList ? { cards: snoozed } : { cards: open });
    });
    await ctx.route("**/api/assistant/cards/snooze-choices**", route => {
      const cardId = new URL(route.request().url()).searchParams.get("card");
      return json(route, choicesFor([...open, ...snoozed].find(c => c.id === cardId)));
    });
    await ctx.route(/\/api\/assistant\/cards\/[^/]+\/(snooze|unsnooze)$/, route => {
      const [, cardId, action] = /cards\/([^/]+)\/(snooze|unsnooze)$/.exec(route.request().url());
      const body = route.request().postDataJSON?.() ?? {};
      if (action === "snooze") {
        const c = open.find(x => x.id === cardId);
        const at = body.until ?? choicesFor(c).choices.find(x => x.id === body.choice).at;
        const next = { ...c, snoozedUntil: at, snoozedAt: Date.now(), snoozeBy: "user", resurfacedAt: null };
        open = open.filter(x => x.id !== cardId); snoozed = [...snoozed, next].sort((a, b) => a.snoozedUntil - b.snoozedUntil);
        return json(route, { card: next });
      }
      const c = snoozed.find(x => x.id === cardId);
      const next = { ...c, snoozedUntil: null, resurfacedAt: Date.now() };
      snoozed = snoozed.filter(x => x.id !== cardId); open = [next, ...open];
      return json(route, { card: next });
    });
  };

  browser = await chromium.launch({ executablePath: need("CHROME"), headless: true });
  const shots = [];
  const session = async (width, height) => {
    const ctx = await browser.newContext({ viewport: { width, height }, serviceWorkers: "block", deviceScaleFactor: 1 });
    await ctx.addInitScript(t => {
      localStorage.setItem("ppm-auth-token", t);
      localStorage.setItem("ppm-settings", JSON.stringify({ themeStyle: "aurora", themeMode: "light" }));
      localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", completed: [], skipped: [] }));
    }, token);
    await routes(ctx);
    const pg = await ctx.newPage();
    return { ctx, pg };
  };
  const shoot = async (pg, name) => { const path = join(out, name + ".png"); await pg.screenshot({ path }); shots.push(path); console.log("shot", path); };
  // A fresh scratch install offers its first-steps guide over the page: "Maybe later" puts it away.
  const dismissGuide = async pg => {
    const later = pg.getByRole("button", { name: "Maybe later" });
    if (await later.isVisible({ timeout: 4000 }).catch(() => false)) await later.click();
    await later.waitFor({ state: "hidden", timeout: 5000 }).catch(() => {});
  };
  const openCard = async (pg, cardId) => {
    // Vite compiles the app on the first load: slow on a busy disk.
    await pg.goto(page_ + "/waiting?card=" + cardId, { waitUntil: "domcontentloaded", timeout: 240_000 });
    await pg.locator(`[data-waiting-detail="${cardId}"]`).waitFor({ timeout: 240_000 });
    await dismissGuide(pg);
  };

  // ── Desktop ──────────────────────────────────────────────────────────────────────────────────────────────────
  {
    const { ctx, pg } = await session(1280, 800);
    await openCard(pg, deploy.id);
    const snoozeButton = pg.locator("[data-waiting-act='snooze']");
    assert.equal(await snoozeButton.getAttribute("aria-label"), "Snooze");
    const box = await snoozeButton.boundingBox();
    assert.ok(box && Math.round(box.height) === 28, `Snooze is 28px tall on a desktop (${box?.height})`);
    await snoozeButton.click();
    await pg.locator("[data-snooze-choice='1h']").waitFor();
    assert.deepEqual(await pg.locator("[data-snooze-choice]").evaluateAll(els => els.map(e => e.getAttribute("data-snooze-choice"))), ["1h", "3h", "evening", "tomorrow", "monday"]);
    await shoot(pg, "desktop-01-menu");

    // An approval that expires before most of the times.
    await pg.keyboard.press("Escape");
    await openCard(pg, approval.id);
    await pg.locator("[data-waiting-act='snooze']").click();
    await pg.locator("[data-snooze-deadline-warning]").waitFor();
    await shoot(pg, "desktop-02-deadline");
    await pg.locator("[data-snooze-choice='1h']").click();
    await pg.locator("[data-snooze-confirm]").waitFor();
    await shoot(pg, "desktop-03-confirm-past-deadline");
    await pg.keyboard.press("Escape");

    // Snooze the decision: it leaves the list, the toast offers Undo, Snoozed lists it.
    await openCard(pg, deploy.id);
    await pg.locator("[data-waiting-act='snooze']").click();
    await pg.locator("[data-snooze-choice='1h']").click();
    await pg.locator(`[data-waiting-item="${deploy.id}"]`).waitFor({ state: "detached", timeout: 10_000 }).catch(() => {});
    const toggle = pg.locator("[data-waiting-snoozed-toggle]");
    await toggle.waitFor();
    if ((await toggle.getAttribute("aria-expanded")) !== "true") await toggle.click();
    await pg.locator(`[data-snoozed-card="${deploy.id}"]`).waitFor();
    await shoot(pg, "desktop-04-snoozed-section");

    // Show now: back on top, under Reminders.
    await pg.locator(`[data-snoozed-card="${deploy.id}"] button`, { hasText: "Show now" }).click();
    await pg.locator("[data-waiting-group='reminder']").waitFor();
    await shoot(pg, "desktop-05-back-on-top");
    await ctx.close();
  }

  // ── Phone 390 px ─────────────────────────────────────────────────────────────────────────────────────────────
  {
    open = [deploy, approval, question, done, failed];
    snoozed = snoozed.filter(c => c.id !== deploy.id);
    const { ctx, pg } = await session(390, 844);
    await openCard(pg, deploy.id);
    const snoozeButton = pg.locator("[data-waiting-act='snooze']");
    const box = await snoozeButton.boundingBox();
    assert.ok(box && Math.round(box.height) === 22, `Snooze is a 22px icon on a phone (${box?.height})`);
    await snoozeButton.click();
    await pg.locator("[data-snooze-sheet] [data-snooze-choice='1h']").waitFor();
    await shoot(pg, "phone-01-sheet");
    await pg.locator("[data-snooze-pick-date]").click();
    await pg.locator("[data-snooze-picker]").waitFor();
    await shoot(pg, "phone-02-pick-date");
    await pg.locator("[data-snooze-pick-go]").click();
    await pg.locator("[data-snooze-sheet]").waitFor({ state: "detached" });
    // Back to the list: the snoozed card is under Snoozed.
    await pg.goto(page_ + "/waiting", { waitUntil: "domcontentloaded", timeout: 240_000 });
    const toggle = pg.locator("[data-waiting-snoozed-toggle]");
    await toggle.waitFor({ timeout: 120_000 });
    await dismissGuide(pg);
    if ((await toggle.getAttribute("aria-expanded")) !== "true") await toggle.click();
    await pg.locator(`[data-snoozed-card="${deploy.id}"]`).waitFor();
    await shoot(pg, "phone-03-list-snoozed");
    await ctx.close();
  }
  console.log(`OK: ${shots.length} screenshots in ${out}`);
} finally {
  await browser?.close();
  stop();
}
