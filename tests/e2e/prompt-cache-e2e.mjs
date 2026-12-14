// End-to-end check of the prompt-cache clock against a scratch ppm-rs server: a Claude chat whose last turn
// (`turn_usage`, written two hours ago with a 1-hour cache window and 152k tokens of context) is reopened by a tab, the
// server answers its `ready` with `promptCache`, and the chat shows the "cache has likely expired" notice above the
// composer and the cold clock in the composer bar, on a desktop and on a 390px phone. A second chat whose last turn
// ended ten minutes ago shows neither. Pictures go to the out dir.
//
//   PPM_RS_BINARY=<ppm-server> PPM_RS_WEB=<web build> PLAYWRIGHT_MODULE=<playwright-core>/index.mjs CHROME=<chrome> \
//   PORT=<free odd port> node tests/e2e/prompt-cache-e2e.mjs <out dir>
//
// Seeds with the `sqlite3` CLI (Node 20 has no `node:sqlite`). The server runs behind a dead proxy and no message is
// sent, so nothing reaches Anthropic.
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { chmodSync, copyFileSync, mkdirSync, realpathSync, symlinkSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";

// The real path: the server refuses a data folder reached through a symlink (macOS's /tmp is one).
mkdirSync(resolve(process.argv[2] ?? assert.fail("out dir")), { recursive: true });
const out = realpathSync(resolve(process.argv[2]));
const need = (k) => process.env[k] || assert.fail(k + " is not set");
const port = Number(need("PORT"));
assert.ok(port % 2 === 1 && ![3210, 8080, 8081, 8291, 3291].includes(port), "an odd scratch port");
const { chromium } = await import(need("PLAYWRIGHT_MODULE"));

const home = join(out, "home"), rsHome = join(out, "rust"), bin = join(out, "bin"), proj = join(out, "demo");
for (const d of [home, rsHome, bin, proj]) mkdirSync(d, { recursive: true });
copyFileSync(need("PPM_RS_BINARY"), join(bin, "ppm-server"));
chmodSync(join(bin, "ppm-server"), 0o755);
symlinkSync(need("PPM_RS_WEB"), join(bin, "web"));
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
const [added, body] = await call("POST", "/api/projects", { path: proj, name: "demo" });
assert.ok(added < 300, `add project: ${added} ${JSON.stringify(body)}`);

// Two Claude chats with one exchange each in their transcript, as the CLI writes it.
const transcripts = join(home, ".claude", "projects", proj.replace(/[^a-zA-Z0-9]/g, "-"));
mkdirSync(transcripts, { recursive: true });
const chat = (title, ageMinutes) => {
  const id = randomUUID();
  const at = (s) => new Date(Date.now() - ageMinutes * 60_000 - s * 1000).toISOString();
  const head = { isSidechain: false, userType: "external", cwd: proj, sessionId: id, version: "2.1.0", gitBranch: "main" };
  const u = randomUUID(), a = randomUUID();
  writeFileSync(join(transcripts, id + ".jsonl"), [
    { ...head, parentUuid: null, type: "user", uuid: u, timestamp: at(30), message: { role: "user", content: "Refactor the billing module into smaller files." } },
    { ...head, parentUuid: u, type: "assistant", uuid: a, timestamp: at(0), message: { id: "msg_" + id.slice(0, 8), type: "message", role: "assistant", model: "claude-opus-5-5",
      content: [{ type: "text", text: "Done: billing is now split into invoices, payments and refunds." }], stop_reason: "end_turn", usage: { input_tokens: 5, output_tokens: 20 } } },
  ].map((l) => JSON.stringify(l)).join("\n") + "\n");
  sql(`INSERT INTO chat_sessions(id,project,title,created) VALUES(${q(id)},'demo',${q(title)},strftime('%Y-%m-%dT%H:%M:%fZ','now','-${ageMinutes + 1} minutes'))`);
  // The last turn as ppm-rs now records it: the five columns the clock reads back included.
  sql(`INSERT INTO turn_usage(session_id,model,input_tokens,output_tokens,cache_read_tokens,cache_write_tokens,context_window,cost_usd,cold_start,account_id,account_label,context_tokens,cache_ttl_ms,compacted_at,recorded_at)
       VALUES(${q(id)},'claude-opus-5-5',5,20,150000,2000,1000000,0.2,0,NULL,NULL,152005,3600000,NULL,datetime('now','-${ageMinutes} minutes'))`);
  return id;
};
const idle = chat("Billing refactor (idle 2h)", 120);
const fresh = chat("Billing refactor (10 min ago)", 10);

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
  const states = [];
  page.on("websocket", (ws) => ws.on("framereceived", (f) => {
    try { const m = JSON.parse(String(f.payload)); if (m.type === "session_state" && "promptCache" in m) states.push(m); } catch { /* binary */ }
  }));

  await page.goto(`${base}/project/demo/chat/claude/${idle}`);
  const notice = page.getByText(/The\s+prompt cache has likely expired/);
  try {
    await notice.waitFor({ timeout: 20_000 });
  } catch (e) {
    await page.screenshot({ path: join(out, `fail-${device}.png`) }).catch(() => {});
    console.log("[states]", JSON.stringify(states));
    throw e;
  }
  const greeted = states.find((s) => s.sessionId === idle);
  assert.ok(greeted, "a session_state with promptCache for the idle chat");
  assert.equal(greeted.promptCache.ttlMs, 3_600_000);
  assert.equal(greeted.promptCache.contextTokens, 152005);
  assert.equal(greeted.promptCache.billedPrefixTokens, 152005);
  assert.ok(Math.abs(Date.now() - 120 * 60_000 - greeted.promptCache.lastTurnEndedAt) < 120_000, "read back as UTC: " + greeted.promptCache.lastTurnEndedAt);
  const text = await notice.innerText();
  assert.match(text, /^Idle 2h( \d+m)?\. The prompt cache has likely expired, so your next message re-sends about 152k tokens at full price\.$/, text);
  const chip = page.locator('[data-prompt-cache="cold"]').filter({ visible: true });
  assert.equal(await chip.count(), 1, "the cold clock in the composer bar");
  await page.waitForTimeout(400);
  await page.screenshot({ path: join(out, `prompt-cache-cold-${device}.png`) });

  // A chat whose cache still lives says nothing.
  await page.goto(`${base}/project/demo/chat/claude/${fresh}`);
  await page.getByText("Done: billing is now split").first().waitFor({ timeout: 20_000 });
  for (let i = 0; i < 50 && !states.some((s) => s.sessionId === fresh); i++) await page.waitForTimeout(100);
  assert.equal(states.find((s) => s.sessionId === fresh)?.promptCache?.contextTokens, 152005);
  await page.waitForTimeout(500);
  assert.equal(await page.getByText(/prompt cache has likely expired/).count(), 0, "no notice while the cache lives");
  assert.equal(await page.locator('[data-prompt-cache="cold"]').count(), 0, "no cold clock while the cache lives");
  await page.screenshot({ path: join(out, `prompt-cache-warm-${device}.png`) });
  await ctx.close();
  console.log(`[ok] ${device}`);
}
await browser.close();
console.log("prompt cache e2e: all checks passed");
process.exit(0);
