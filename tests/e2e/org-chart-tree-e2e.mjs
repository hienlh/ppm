// End-to-end check of the agent chart's vertical tree and its agent/chat split (ppm/279), against a scratch ppm-rs
// server: five projects with a manager chat each under the PPM Assistant, ppm with two agents made from chats its
// manager opened (no superior given: they must report to that manager), Nxsys with no agent and 286 chats of which
// four are in use. Five managers side by side are crowded, so the chart opens vertical by itself; the Nxsys row says
// "0 agents · 4 chats"; unfolding it shows "Agents · 0" before "Chats · 4 in use", the 282 older chats folded behind
// "Show all", and "Keep as agent" opens the Add agent form for that chat. Pictures (desktop vertical, desktop
// horizontal, 390px phone) go to the out dir.
//
//   PPM_RS_BINARY=<ppm-server> PPM_RS_WEB=<web build> PLAYWRIGHT_MODULE=<playwright-core>/index.mjs CHROME=<chrome> \
//   PORT=<free odd port> node tests/e2e/org-chart-tree-e2e.mjs <out dir>
//
// Seeds with the `sqlite3` CLI (Node 20 has no `node:sqlite`). The server runs behind a dead proxy, so nothing
// reaches a provider.
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { chmodSync, copyFileSync, mkdirSync, realpathSync, symlinkSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { openOrgChartFromRail } from "./fixtures/open-org-chart-from-rail.mjs";

mkdirSync(resolve(process.argv[2] ?? assert.fail("out dir")), { recursive: true });
// The real path: the server refuses a data folder reached through a symlink (macOS's /tmp is one).
const out = realpathSync(resolve(process.argv[2]));
const need = (k) => process.env[k] || assert.fail(k + " is not set");
const port = Number(need("PORT"));
assert.ok(port % 2 === 1 && ![3210, 8080, 8081, 8291, 3291].includes(port), "an odd scratch port");
const { chromium } = await import(need("PLAYWRIGHT_MODULE"));

const home = join(out, "home"), rsHome = join(out, "rust"), bin = join(out, "bin"), work = join(out, "projects");
for (const d of [home, rsHome, bin, work]) mkdirSync(d, { recursive: true });
copyFileSync(need("PPM_RS_BINARY"), join(bin, "ppm-server"));
chmodSync(join(bin, "ppm-server"), 0o755);
symlinkSync(need("PPM_RS_WEB"), join(bin, "web"));

const db = join(rsHome, "ppm-rs.db");
const sql = (statement) => execFileSync("sqlite3", ["-cmd", ".timeout 5000", db, statement], { encoding: "utf8" }).trim();
const q = (s) => `'${String(s).replaceAll("'", "''")}'`;

const children = [];
const stop = () => { for (const c of children) { try { process.kill(c.pid, "SIGTERM"); } catch { /* gone */ } } };
process.on("exit", stop);
const env = {
  HOME: home, PPM_RS_HOME: rsHome, PPM_RS_PORT: String(port), SHELL: "/bin/bash", LANG: "C.UTF-8",
  PATH: [dirname(process.execPath), "/usr/bin", "/bin"].join(":"),
  HTTPS_PROXY: "http://127.0.0.1:9", HTTP_PROXY: "http://127.0.0.1:9", NO_PROXY: "127.0.0.1,localhost",
};
const server = spawn(join(bin, "ppm-server"), [], { cwd: out, env, stdio: ["ignore", "inherit", "inherit"] });
children.push(server);
console.log("scratch server pid", server.pid);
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
assert.equal((await call("PUT", "/api/org/settings", { enabled: true }))[0], 200);

// Five projects, each with a manager chat.
const managers = {};
for (const name of ["ppm", "Nxsys", "Personal", "trading", "affiliate"]) {
  mkdirSync(join(work, name), { recursive: true });
  assert.equal((await call("POST", "/api/projects", { name, path: join(work, name) }))[0], 201, "project " + name);
  const [status, made] = await call("POST", `/api/project/${encodeURIComponent(name)}/chat/sessions`, { title: `QL ${name}`, providerId: "claude" });
  assert.equal(status, 201, "manager chat of " + name);
  managers[name] = made.data.id;
  assert.equal((await call("PUT", `/api/assistant/managers/${encodeURIComponent(name)}`, { sessionId: managers[name] }))[0], 200);
  sql(`INSERT OR REPLACE INTO session_titles(session_id,title) VALUES(${q(managers[name])},${q("QL " + name)})`);
}

// Chats a manager opened: `recent` were created now (in use), the rest a month ago and more.
const now = Date.now();
let n = 0;
const openChats = (project, titles, recent) => {
  const rows = titles.map((title, i) => {
    const id = `00000000-0000-4000-8000-${String(++n).padStart(12, "0")}`;
    const created = new Date(i < recent ? now - i * 60_000 : now - (40 + i) * 86_400_000).toISOString();
    return { id, title, created };
  });
  // Oldest spawn first, as `create_session` would have recorded them.
  const statements = [...rows].reverse().flatMap((r) => [
    `INSERT INTO chat_sessions(id,project,title,created) VALUES(${q(r.id)},${q(project)},${q(r.title)},${q(r.created)})`,
    `INSERT OR REPLACE INTO session_titles(session_id,title) VALUES(${q(r.id)},${q(r.title)})`,
    `INSERT INTO chat_spawns(child,parent) VALUES(${q(r.id)},${q(managers[project])})`,
  ]);
  sql("BEGIN;" + statements.join(";") + ";COMMIT;");
  return rows;
};
const nxsys = openChats("Nxsys", [
  "QL Slack", "QL Mail", "NX-5123 fix P11 totals", "Review PR #1890",
  ...Array.from({ length: 282 }, (_, i) => `Old task ${i + 1}`),
], 4);
const ppmChats = openChats("ppm", ["Rust tester", "Release", "Fix tunnel log", "Old idea"], 3);
openChats("Personal", ["Trip plan", "Taxes"], 0);
openChats("trading", ["Backtest"], 0);

// Two of ppm's chats made agents through the real route, with no superior given: they report to the manager that opened them.
for (const [i, title] of [[0, "Rust tester"], [1, "Release"]]) {
  const [status] = await call("POST", "/api/org/members", { project: "ppm", sessionId: ppmChats[i].id, title, ...(i === 1 ? { rules: "- Publish only from a clean worktree" } : {}) });
  assert.equal(status, 201, "agent " + title);
  assert.equal(sql(`SELECT superior_session_id FROM org_members WHERE session_id=${q(ppmChats[i].id)}`), managers.ppm, "Report to defaults to the manager that opened it");
}

const [, chart] = await call("GET", "/api/org");
const nx = chart.data.projects.find((p) => p.name === "Nxsys");
assert.equal(nx.childCounts[managers.Nxsys], 286);
assert.equal(nx.activeChildCounts[managers.Nxsys], 4);
assert.deepEqual(nx.children.slice(0, 4).map((c) => c.chatTitle), ["QL Slack", "QL Mail", "NX-5123 fix P11 totals", "Review PR #1890"], "in use first, newest first");
assert.ok(!nx.children.some((c) => c.chatTitle === "Old task 282"), "the oldest are the ones left out");

const browser = await chromium.launch({ executablePath: need("CHROME"), headless: true });
try {
  const shoot = async (label, viewport, isPhone) => {
    const context = await browser.newContext({ viewport, deviceScaleFactor: isPhone ? 2 : 1, isMobile: isPhone, hasTouch: isPhone });
    await context.addInitScript((t) => { localStorage.setItem("ppm-auth-token", t); }, token);
    const page = await context.newPage();
    await page.goto(base + "/");
    if (isPhone) {
      await page.locator('button[aria-label^="Open menu"]').click();
      await page.locator('[data-drawer-tile="org-chart"]').click();
    } else {
      await openOrgChartFromRail(page);
    }
    const chartRoot = page.locator("[data-org-chart]");
    await chartRoot.waitFor();
    // Crowded (five managers side by side): vertical by itself.
    await page.locator("[data-org-outline]").waitFor();
    assert.equal(await page.locator(`[data-org-counts="${managers.Nxsys}"]`).getAttribute("title"), "0 agents · 4 chats");
    await page.locator(`[data-org-toggle-row="${managers.Nxsys}"]`).click();
    const kids = page.locator(`[data-org-children="${managers.Nxsys}"]`);
    assert.deepEqual(await kids.locator("[data-org-section]").allTextContents(), ["Agents · 0", "Chats · 4 in use"]);
    assert.equal(await kids.locator('[data-org-kind="chat"]').count(), 4);
    assert.match(await kids.locator(`[data-org-older="${managers.Nxsys}"]`).textContent(), /\+282 older chats/);
    await page.screenshot({ path: join(out, `org-tree-${label}-vertical.png`) });
    // Keep as agent opens the Add agent form for that chat.
    await kids.locator(`[data-org-row="${nxsys[0].id}"] [data-org-action="keep-as-agent"]`).click();
    await page.locator('[data-org-field="title"]').waitFor();
    assert.equal(await page.locator('[data-org-field="title"]').inputValue(), "QL Slack");
    await page.screenshot({ path: join(out, `org-tree-${label}-keep-as-agent.png`) });
    await page.keyboard.press("Escape");
    if (!isPhone) {
      await page.locator('[data-org-layout-option="horizontal"]').click();
      await page.locator("[data-org-canvas]").waitFor();
      assert.match(await page.locator(`[data-org-chats-pill="${managers.Nxsys}"]`).textContent(), /4 chats in use/);
      await page.screenshot({ path: join(out, `org-tree-${label}-horizontal.png`) });
    }
    await context.close();
  };
  await shoot("desktop", { width: 1280, height: 860 }, false);
  await shoot("phone", { width: 390, height: 844 }, true);
} finally {
  await browser.close();
  stop();
}
console.log("org chart tree e2e: ok");
