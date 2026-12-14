// A manager rules change an AI proposed is named `b:` + a SHA-256; Approve and Revert on its card used to answer
// "hash is required" (ppm/298). Against a scratch ppm-server, in a real browser, desktop 1440 and phone 390:
//   1. the card "Rules change waiting" shows the change; Approve change puts it in force and the card is answered;
//   2. a new proposal of the same change; Revert keeps the rules in force and the card is answered;
//   3. no red error line on the card either time.
// The org chart is on (only then does PPM name a change `b:`), and a held change lives in both stores PPM reads.
//
//   PPM_RS_BINARY=<ppm-server(.exe)> PPM_RS_WEB=<dist/web> PPM_PLAYWRIGHT_MODULE=<playwright-core>/index.mjs \
//   [PPM_PLAYWRIGHT_CHANNEL=chrome | CHROME=<chrome>] PORT=<free port, not 8080/8081> node tests/e2e/rules-change-hash-e2e.mjs <out dir>
//
// The scratch home (PPM_RS_HOME and HOME) is inside the out dir; every PPM_* variable of the caller is dropped.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { copyFileSync, cpSync, existsSync, mkdirSync, openSync, readFileSync } from "node:fs";
import { basename, join, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";

const out = resolve(process.argv[2] ?? assert.fail("out dir"));
const need = (k) => process.env[k] || assert.fail(k + " is not set");
const port = Number(need("PORT"));
assert.ok(port > 1024 && ![3210, 8080, 8081].includes(port), "a scratch port");
const home = join(out, "home"), rsHome = join(out, "rust"), bin = join(out, "bin"), project = join(out, "bots-company");
for (const d of [home, rsHome, bin, project]) mkdirSync(d, { recursive: true });
const exe = join(bin, basename(need("PPM_RS_BINARY")));
copyFileSync(need("PPM_RS_BINARY"), exe);
if (!existsSync(join(bin, "web"))) cpSync(need("PPM_RS_WEB"), join(bin, "web"), { recursive: true });

const env = { ...process.env };
for (const k of Object.keys(env)) if (/^PPM_/i.test(k)) delete env[k];
Object.assign(env, { HOME: home, PPM_RS_HOME: rsHome, RUST_BACKTRACE: "1" });
const log = openSync(join(out, "server.log"), "a");
const server = spawn(exe, ["__serve__", String(port), "127.0.0.1"], { cwd: out, env, stdio: ["ignore", log, log], windowsHide: true });
console.log(`server pid ${server.pid} on ${port}`);
let exited = null;
server.on("exit", (code) => { exited = code; });
const stop = () => { try { process.kill(server.pid); } catch { /* gone */ } };
process.on("exit", stop);

const base = `http://127.0.0.1:${port}`;
for (let i = 0; ; i++) {
  if (await fetch(base + "/api/health").then((r) => r.ok, () => false)) break;
  if (exited !== null || i > 300) assert.fail(`server did not start (exit ${exited}); see ${join(out, "server.log")}`);
  await new Promise((r) => setTimeout(r, 100));
}
const db = new DatabaseSync(join(rsHome, "ppm-rs.db"));
db.exec("PRAGMA busy_timeout=5000");
const token = db.prepare("SELECT token FROM auth").get().token;

const IN_FORCE = "- Answer in Vietnamese\n";
const PROPOSED = "- Answer in Vietnamese\n- Open a child chat for every fix\n";
const key = project;
const hash = "b:" + createHash("sha256").update(`project/${key}\0${IN_FORCE}\0${PROPOSED}`).digest("hex");
const cardId = "c0ffee00-0000-4000-8000-000000000298";

/** The manager of bots-company holds the AI's proposal, and its card waits in "Waiting on you". */
function seed() {
  db.exec("DELETE FROM assistant_cards");
  db.prepare("INSERT OR IGNORE INTO projects(path,name,sort_order) VALUES(?,'bots-company',0)").run(key);
  db.prepare("INSERT OR IGNORE INTO chat_sessions(id,project,title,created) VALUES('mgr-298','bots-company','QL bots-company','2026-12-14T00:00:00Z')").run();
  db.prepare("INSERT OR REPLACE INTO settings(key,value) VALUES('agent_org','{\"enabled\":true}')").run();
  db.prepare(`INSERT OR REPLACE INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at,
    rules_approved,rules_accepted,rules_proposed,rules_pending_hash) VALUES(?1,?1,'mgr-298','claude','user',1,?2,?2,?3,?4)`).run(key, IN_FORCE, PROPOSED, hash);
  db.prepare(`INSERT OR REPLACE INTO org_rules(scope_kind,scope_id,approved,accepted,proposed,pending_hash,approved_at,updated_at)
    VALUES('project',?1,?2,?2,?3,?4,1,1)`).run(key, IN_FORCE, PROPOSED, hash);
  const payload = { rulesHash: hash, rulesReason: "approval_required", projectName: "bots-company", rulesComplete: true,
    changes: [{ op: "add", line: "- Open a child chat for every fix" }] };
  db.prepare(`INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,created_at,updated_at)
    VALUES(?1,'rules_change',?2,'mgr-298','The project''s manager chat proposed a change to its rules','',?3,'open',?4,?4)`)
    .run(cardId, key, JSON.stringify(payload), Date.now());
}
const rules = () => ({ ...db.prepare("SELECT accepted,proposed,pending_hash FROM org_rules WHERE scope_kind='project' AND scope_id=?").get(key) });
const cardStatus = () => db.prepare("SELECT status FROM assistant_cards WHERE id=?").get(cardId)?.status;
const waitFor = async (what, fn, ms = 20000) => {
  for (const until = Date.now() + ms; Date.now() < until;) {
    const v = fn();
    if (v) return v;
    await new Promise((r) => setTimeout(r, 200));
  }
  assert.fail("timed out: " + what);
};

const { chromium } = await import(need("PPM_PLAYWRIGHT_MODULE"));
const launch = process.env.CHROME ? { executablePath: process.env.CHROME } : { channel: process.env.PPM_PLAYWRIGHT_CHANNEL || "chrome" };
const browser = await chromium.launch({ ...launch, headless: true });
let checks = 0;
try {
  for (const [name, viewport, mobile] of [["desktop", { width: 1440, height: 1000 }, false], ["phone", { width: 390, height: 844 }, true]]) {
    const ctx = await browser.newContext({ serviceWorkers: "block", viewport, isMobile: mobile, hasTouch: mobile, deviceScaleFactor: mobile ? 3 : 1 });
    await ctx.addInitScript((t) => {
      try {
        if (window.top !== window) return;
        localStorage.setItem("ppm-auth-token", t);
        localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", familiarity: null, goal: null, currentStep: null, completed: [], skipped: [], projectName: null, sessionId: null }));
      } catch { /* opaque origin */ }
    }, token);
    const pg = await ctx.newPage();
    for (const [action, button, accepted] of [["approve", "Approve change", PROPOSED], ["revert", "Revert", IN_FORCE]]) {
      seed();
      await pg.goto(`${base}/project/bots-company/assistant`);
      const card = pg.locator(`[data-assistant-card="rules_change"][data-card-status="open"]:visible`).first();
      // A phone folds "Waiting on you" into a bar above the composer: open it as the user would.
      const folded = pg.getByText(/waiting/i).first();
      if (mobile && !(await card.isVisible().catch(() => false)) && await folded.waitFor({ timeout: 15000 }).then(() => true, () => false)) await folded.tap();
      await card.waitFor({ timeout: 45000 }).catch(async (e) => {
        await pg.screenshot({ path: join(out, `rules-hash-${name}-${action}-missing.png`) });
        throw e;
      });
      await card.scrollIntoViewIfNeeded();
      assert.match(await card.textContent(), /Open a child chat for every fix/);
      await pg.screenshot({ path: join(out, `rules-hash-${name}-${action}-before.png`) });
      const press = card.getByRole("button", { name: button });
      await press.waitFor({ timeout: 15000 });
      if (mobile) await press.tap(); else await press.click();
      await waitFor(`${name} ${action}: card answered`, () => cardStatus() === "answered");
      assert.deepEqual(rules(), { accepted, proposed: null, pending_hash: null }, `${name} ${action}: the rules`);
      // The red line the bug left on the card must not be there.
      assert.equal(await pg.getByText("hash is required").count(), 0, `${name} ${action}: no "hash is required"`);
      await pg.waitForTimeout(600);
      await pg.screenshot({ path: join(out, `rules-hash-${name}-${action}-after.png`) });
      if (action === "approve") {
        assert.ok(readFileSync(join(project, ".ppm", "manager.md"), "utf8").includes("Open a child chat for every fix"), ".ppm/manager.md written");
      }
      checks += 3;
      console.log(`ok ${name}: ${button} -> card answered, rules ${action === "approve" ? "in force" : "kept"}`);
    }
    await ctx.close();
  }
} finally {
  await browser.close();
  db.close();
  stop();
  console.log(`stopped server pid ${server.pid}`);
}
console.log(`PASS ${checks} checks; screenshots in ${out}`);
