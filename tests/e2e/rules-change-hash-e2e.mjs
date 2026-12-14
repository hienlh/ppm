// Approve and Revert on every kind of "Rules change waiting" card (ppm/298): an AI's proposal to a manager's rules (named
// `b:` + a SHA-256, which answered "hash is required"), and the held edits of the card glossary and of the rules for child
// chats (which a page loaded before their own buttons sent to the org layer route: "Unknown rules layer"). Against a
// scratch ppm-server, in a real browser, desktop 1440 and phone 390, each kind: the card shows the change; Approve puts
// it in force, Revert keeps the rules in force; the card closes; no red error line.
//
//   PPM_RS_BINARY=<ppm-server(.exe)> PPM_RS_WEB=<dist/web> PPM_PLAYWRIGHT_MODULE=<playwright-core>/index.mjs \
//   [PPM_PLAYWRIGHT_CHANNEL=chrome | CHROME=<chrome>] PORT=<free port, not 8080/8081> node tests/e2e/rules-change-hash-e2e.mjs <out dir>
//
// The scratch home (PPM_RS_HOME and HOME) is inside the out dir; every PPM_* variable of the caller is dropped.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { copyFileSync, cpSync, existsSync, mkdirSync, openSync, readFileSync, writeFileSync } from "node:fs";
import { basename, join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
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
const cardId = "c0ffee00-0000-4000-8000-000000000298";
const sha256 = (text) => createHash("sha256").update(text).digest("hex");

/** The project and its manager chat, the org chart on (only then does PPM name an AI's proposal `b:`). */
function seedProject() {
  db.exec("DELETE FROM assistant_cards");
  db.prepare("INSERT OR IGNORE INTO projects(path,name,sort_order) VALUES(?,'bots-company',0)").run(key);
  db.prepare("INSERT OR IGNORE INTO chat_sessions(id,project,title,created) VALUES('mgr-298','bots-company','QL bots-company','2026-12-14T00:00:00Z')").run();
  db.prepare("INSERT OR REPLACE INTO settings(key,value) VALUES('agent_org',?)").run(JSON.stringify({ enabled: true }));
  db.prepare(`INSERT OR IGNORE INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at)
    VALUES(?1,?1,'mgr-298','claude','user',1)`).run(key);
}
function card(title, payload) {
  db.prepare(`INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,created_at,updated_at)
    VALUES(?1,'rules_change',?2,'mgr-298',?3,'',?4,'open',?5,?5)`).run(cardId, key, title, JSON.stringify(payload), Date.now());
}

/** A held edit of a project file: the file holds `edited`, the user approved `approved`. */
function heldKind(scope, file, store, title, approved, edited, shows) {
  return {
    name: scope, shows, closed: "resolved",
    seed() {
      seedProject();
      mkdirSync(join(project, ".ppm"), { recursive: true });
      writeFileSync(join(project, ".ppm", file), edited);
      const hash = sha256(edited);
      db.prepare("INSERT OR REPLACE INTO settings(key,value) VALUES(?,?)").run(store, JSON.stringify({ [key]: { approved, pendingHash: hash } }));
      card(title, { changes: [{ op: "add", line: shows }], rulesComplete: true, rulesHash: hash, rulesScope: { kind: scope, id: key }, projectName: "bots-company" });
    },
    check(action) {
      const all = JSON.parse(db.prepare("SELECT value FROM settings WHERE key=?").get(store).value)[key];
      assert.equal(all.pendingHash ?? null, null, `${scope} ${action}: nothing waits`);
      if (action === "approve") assert.equal(all.approved, edited, `${scope}: the edit is approved`);
      else assert.equal(readFileSync(join(project, ".ppm", file), "utf8").trim(), approved, `${scope}: the approved copy is back in the file`);
    },
  };
}

const KINDS = [
  {
    name: "manager-rules", shows: "Open a child chat for every fix", closed: "answered",
    // An AI's proposal to the manager's rules, named `b:` + SHA-256 of layer, base and text (`propose::proposal_hash`).
    seed() {
      seedProject();
      const hash = "b:" + sha256(`project/${key}\0${IN_FORCE}\0${PROPOSED}`);
      db.prepare("UPDATE manager_chats SET rules_approved=?2,rules_accepted=?2,rules_proposed=?3,rules_pending_hash=?4 WHERE project_key=?1")
        .run(key, IN_FORCE, PROPOSED, hash);
      db.prepare(`INSERT OR REPLACE INTO org_rules(scope_kind,scope_id,approved,accepted,proposed,pending_hash,approved_at,updated_at)
        VALUES('project',?1,?2,?2,?3,?4,1,1)`).run(key, IN_FORCE, PROPOSED, hash);
      card("The project's manager chat proposed a change to its rules", { rulesHash: hash, rulesReason: "approval_required", projectName: "bots-company",
        rulesComplete: true, changes: [{ op: "add", line: "- Open a child chat for every fix" }] });
    },
    check(action) {
      const r = { ...db.prepare("SELECT accepted,proposed,pending_hash FROM org_rules WHERE scope_kind='project' AND scope_id=?").get(key) };
      assert.deepEqual(r, { accepted: action === "approve" ? PROPOSED : IN_FORCE, proposed: null, pending_hash: null }, `manager rules ${action}`);
      if (action === "approve") assert.ok(readFileSync(join(project, ".ppm", "manager.md"), "utf8").includes("Open a child chat for every fix"), ".ppm/manager.md written");
    },
  },
  heldKind("glossary", "glossary.md", "card_glossaries", "The manager changed the card glossary",
    "# Card glossary\n- **Merge** = join a branch", "# Card glossary\n- **Merge** = join a branch\n- **Release** = publish to npm", "- **Release** = publish to npm"),
  heldKind("child_rules", "child.md", "child_rules", "The rules for child chats (.ppm/child.md) changed",
    "- Never open ppm.db", "- Never open ppm.db\n- Build ppm-server on the Mac only", "- Build ppm-server on the Mac only"),
];
const cardStatus = () => db.prepare("SELECT status FROM assistant_cards WHERE id=?").get(cardId)?.status;
const waitFor = async (what, fn, ms = 20000) => {
  for (const until = Date.now() + ms; Date.now() < until;) {
    const v = fn();
    if (v) return v;
    await new Promise((r) => setTimeout(r, 200));
  }
  assert.fail("timed out: " + what);
};

const { chromium } = await import(pathToFileURL(need("PPM_PLAYWRIGHT_MODULE")).href);
const launch = process.env.CHROME ? { executablePath: process.env.CHROME } : { channel: process.env.PPM_PLAYWRIGHT_CHANNEL || "chrome" };
const browser = await chromium.launch({ ...launch, headless: true });
let checks = 0;
try {
  const views = [["desktop", { width: 1440, height: 1000 }, false], ["phone", { width: 390, height: 844 }, true]];
  // RULES_E2E_ONLY=desktop|phone runs one of them.
  for (const [name, viewport, mobile] of views.filter(([n]) => !process.env.RULES_E2E_ONLY || process.env.RULES_E2E_ONLY === n)) {
    const ctx = await browser.newContext({ serviceWorkers: "block", viewport, isMobile: mobile, hasTouch: mobile, deviceScaleFactor: mobile ? 3 : 1 });
    await ctx.addInitScript((t) => {
      try {
        if (window.top !== window) return;
        localStorage.setItem("ppm-auth-token", t);
        localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", familiarity: null, goal: null, currentStep: null, completed: [], skipped: [], projectName: null, sessionId: null }));
      } catch { /* opaque origin */ }
    }, token);
    const pg = await ctx.newPage();
    for (const kind of KINDS) for (const [action, button] of [["approve", "Approve change"], ["revert", "Revert"]]) {
      const shot = `rules-${kind.name}-${name}-${action}`;
      kind.seed();
      await pg.goto(`${base}/project/bots-company/assistant`);
      const cardEl = pg.locator(`[data-assistant-card="rules_change"][data-card-status="open"]:visible`).first();
      // A phone folds "Waiting on you" into a bar above the composer: open it as the user would.
      const folded = pg.getByText(/waiting/i).first();
      await cardEl.waitFor({ timeout: 8000 }).catch(() => {});
      // A fresh install asks about new features in a sheet over the page (on a phone it covers the card): put it off.
      const later = pg.getByRole("button", { name: "Later", exact: true });
      if (await later.isVisible().catch(() => false)) {
        if (mobile) await later.tap(); else await later.click();
        await later.waitFor({ state: "hidden", timeout: 10000 }).catch(() => {});
      }
      if (mobile && !(await cardEl.isVisible().catch(() => false))) {
        await pg.screenshot({ path: join(out, `${shot}-initial.png`) });
        if (await folded.waitFor({ timeout: 15000 }).then(() => true, () => false)) await folded.tap({ timeout: 15000 });
      }
      await cardEl.waitFor({ timeout: 45000 }).catch(async (e) => {
        await pg.screenshot({ path: join(out, `${shot}-missing.png`) });
        throw e;
      });
      await cardEl.scrollIntoViewIfNeeded();
      assert.ok((await cardEl.textContent()).includes(kind.shows), `${shot}: the card shows the change`);
      await pg.screenshot({ path: join(out, `${shot}-before.png`) });
      const press = cardEl.getByRole("button", { name: button });
      await press.waitFor({ timeout: 15000 });
      if (mobile) await press.tap(); else await press.click();
      await waitFor(`${shot}: card closed`, () => cardStatus() === kind.closed).catch(async (e) => {
        await pg.screenshot({ path: join(out, `${shot}-stuck.png`) });
        throw e;
      });
      kind.check(action);
      // Neither red line the bug left on these cards may be there.
      for (const bad of ["hash is required", "Unknown rules layer"]) assert.equal(await pg.getByText(bad).count(), 0, `${shot}: no "${bad}"`);
      await pg.waitForTimeout(600);
      await pg.screenshot({ path: join(out, `${shot}-after.png`) });
      checks += 3;
      console.log(`ok ${name} ${kind.name}: ${button} -> card ${kind.closed}, ${action === "approve" ? "change in force" : "rules kept"}`);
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
