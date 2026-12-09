// End-to-end check of Send now with several queued messages (ppm/65) in a real browser against a scratch ppm-rs server.
// Three chats, three messages queued behind a running turn in each:
//   - Claude (the real CLI, driven by the scripted fake Anthropic API), stopped, then Send now;
//   - Codex (a fake app-server), stopped, then Send now;
//   - Antigravity (a fake ACP agent), Send now while its turn runs.
// Each time the model must get the three messages at once, in order, the queue must empty on the page that pressed the
// button and on a second page (another device), and nothing may be left to run on its own afterwards.
// ppm/49 (1): before those, a plain Codex turn must take the Stop button away on the page that sent it, with no
// reconnect (the server tells open tabs `phase_changed` idle after a Codex `done`, as TS does).
//
//   PPM_RS_BINARY=<ppm-server> PPM_RS_WEB=<dist/web> PLAYWRIGHT_MODULE=<playwright-core>/index.mjs CHROME=<chrome> \
//   CLAUDE_CLI=<claude> PORT=<free odd port> node tests/e2e/send-now-all-e2e.mjs <out dir>
//
// Run it under `env -i` (only what the server needs reaches it) and inside a scope of its own; the scratch home is the out dir.
// Needs Node 22.5+ (`node:sqlite`, a global `WebSocket`).
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { chmodSync, copyFileSync, existsSync, mkdirSync, readFileSync, symlinkSync, writeFileSync } from "node:fs";
import { DatabaseSync } from "node:sqlite";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const out = resolve(process.argv[2] ?? assert.fail("out dir"));
const need = (k) => process.env[k] || assert.fail(k + " is not set");
const port = Number(need("PORT"));
assert.ok(port % 2 === 1 && ![3210, 8080, 8081, 8291, 3291].includes(port), "an odd scratch port");
const repo = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
const { chromium } = await import(need("PLAYWRIGHT_MODULE"));

const home = join(out, "home"), rsHome = join(out, "rust"), app = join(out, "app"), bin = join(out, "bin");
const agyDir = join(out, "agy"), codexDir = join(out, "codex");
for (const d of [home, rsHome, app, bin, agyDir, codexDir]) mkdirSync(d, { recursive: true });
copyFileSync(need("PPM_RS_BINARY"), join(bin, "ppm-server"));
chmodSync(join(bin, "ppm-server"), 0o755);
symlinkSync(need("PPM_RS_WEB"), join(bin, "web"));
// The fakes write every input they get beside themselves (`inputs.jsonl`).
for (const [dir, name] of [[agyDir, "send-now-fake-agy.py"], [codexDir, "send-now-fake-codex.py"]]) {
  copyFileSync(join(repo, "tests/e2e/fixtures", name), join(dir, "fake.py"));
  chmodSync(join(dir, "fake.py"), 0o755);
}
const inputs = (dir) => existsSync(join(dir, "inputs.jsonl"))
  ? readFileSync(join(dir, "inputs.jsonl"), "utf8").trim().split("\n").map((l) => JSON.parse(l)) : [];

const children = [];
const stop = () => { for (const c of children) { try { process.kill(c.pid, "SIGTERM"); } catch { /* gone */ } } };
process.on("exit", stop);

// The scripted fake Anthropic API, in bun (the fixture is TypeScript); a side port answers what each request's last
// user message was.
const fake = spawn("bun", ["-e", `
  const {startBashScriptApi}=await import(${JSON.stringify(join(repo, "tests/e2e/fixtures/bash-script-anthropic-api.ts"))});
  const a=startBashScriptApi();
  const side=Bun.serve({hostname:"127.0.0.1",port:0,fetch:()=>Response.json(a.requests.map((r)=>r.prompt??null))});
  console.log(a.url+" "+side.url.href);`], { stdio: ["ignore", "pipe", "inherit"] });
children.push(fake);
const [apiUrl, sideUrl] = await new Promise((ok, no) => {
  let buf = "";
  fake.stdout.on("data", (d) => { buf += d; if (buf.includes("\n")) ok(buf.trim().split("\n")[0].split(" ")); });
  fake.on("exit", () => no(Error("fake API exited")));
});
// Smart approvals' judge (it judges the running Bash call) quotes the user's latest words; it is PPM, not the chat.
const prompts = async () => (await (await fetch(sideUrl)).json())
  .filter((p) => typeof p === "string" && !p.includes("Decide for this one call."));

const env = {
  HOME: home, PPM_RS_HOME: rsHome, PPM_RS_PORT: String(port), SHELL: "/bin/bash", LANG: "C.UTF-8",
  PATH: [dirname(process.execPath), "/usr/bin", "/bin"].join(":"),
  PPM_RS_CLAUDE_CLI: need("CLAUDE_CLI"),
  PPM_RS_CODEX_CLI: join(codexDir, "fake.py"),
  ANTIGRAVITY_AGY_EXE: join(agyDir, "fake.py"),
  ANTHROPIC_BASE_URL: apiUrl, ANTHROPIC_API_KEY: "fixture-only-key", CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: "1",
};
const server = spawn(join(bin, "ppm-server"), [], { cwd: out, env, stdio: ["ignore", "inherit", "inherit"] });
children.push(server);
const base = "http://127.0.0.1:" + port;
for (let i = 0; ; i++) {
  if (await fetch(base + "/api/health").then((r) => r.ok, () => false)) break;
  if (i > 300) assert.fail("server did not start");
  await new Promise((r) => setTimeout(r, 100));
}
const token = new DatabaseSync(join(rsHome, "ppm-rs.db"), { readOnly: true }).prepare("SELECT token FROM auth").get().token;
const call = async (method, path, body) => {
  const r = await fetch(base + path, { method, headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" }, body: body ? JSON.stringify(body) : undefined });
  return [r.status, await r.json().catch(() => null)];
};
assert.equal((await call("POST", "/api/projects", { path: app, name: "app" }))[0], 201);
for (const intro of (await call("GET", "/api/feature-intros"))[1]?.data?.pending ?? []) {
  await call("POST", "/api/feature-intros/" + encodeURIComponent(intro.id) + "/answer", { answer: "off" });
}
const session = async (providerId) => {
  const [status, body] = await call("POST", "/api/project/app/chat/sessions", { providerId, title: "Send now " + providerId });
  assert.equal(status, 201, JSON.stringify(body));
  return body.data.id;
};

const browser = await chromium.launch({ executablePath: need("CHROME"), headless: true });
const auth = (ctx) => ctx.addInitScript((t) => {
  try {
    localStorage.setItem("ppm-auth-token", t);
    localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", familiarity: null, goal: null, currentStep: null, completed: [], skipped: [], projectName: null, sessionId: null }));
  } catch { /* opaque origin */ }
}, token);
const answerFirstRun = async (pg) => {
  const no = pg.getByRole("button", { name: "Not yet" });
  for (let i = 0; i < 20; i++) {
    if (await no.isVisible().catch(() => false)) {
      await no.click();
      // Then "No problem … Close" (its corner ✕ is also named Close, so pick the one whose text says it).
      const close = pg.locator("button", { hasText: /^Close$/ });
      for (let j = 0; j < 20; j++) {
        if (await close.isVisible().catch(() => false)) { await close.click(); break; }
        await pg.waitForTimeout(100);
      }
      return;
    }
    await pg.waitForTimeout(100);
  }
};
const pages = [];
const open = async (url) => {
  const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 } });
  await auth(ctx);
  const pg = await ctx.newPage();
  pages.push(pg);
  pg.on("pageerror", (e) => console.log("[page error]", e.message));
  await pg.goto(url);
  await pg.locator('textarea[aria-label="Message"]:visible').waitFor({ timeout: 30000 });
  await answerFirstRun(pg);
  return pg;
};
const composer = (pg) => pg.locator('textarea[aria-label="Message"]:visible');
const typeAndSend = async (pg, text) => { await composer(pg).click(); await composer(pg).fill(text); await composer(pg).press("Enter"); };
const stack = (pg) => pg.locator('[data-testid="queued-messages"]');
const waitFor = async (what, fn, ms = 30000) => {
  for (const until = Date.now() + ms; Date.now() < until;) {
    if (await fn()) return;
    await new Promise((r) => setTimeout(r, 200));
  }
  assert.fail("timed out: " + what);
};
const running = (pg) => pg.locator('[aria-label="Stop response"]').isVisible().catch(() => false);
// What a fresh tab is told: the chat's phase on the server.
const serverPhase = (provider, id) => new Promise((ok, no) => {
  const ws = new WebSocket(`ws://127.0.0.1:${port}/ws/project/app/chat/${id}?providerId=${provider}&token=${encodeURIComponent(token)}`);
  ws.onmessage = (e) => { const f = JSON.parse(String(e.data)); if (f.type === "session_state") { ok(f.phase); ws.close(); } };
  ws.onerror = () => no(Error("socket"));
});
const inOrder = (text) => {
  const at = ["queued one", "queued two", "queued three"].map((s) => text.indexOf(s));
  return at.every((i) => i >= 0) && at[0] < at[1] && at[1] < at[2];
};

async function scenario({ provider, start, sendNowAfterStop, delivered, shotName }) {
  const id = await session(provider);
  const url = `${base}/project/app/chat/${provider}/${id}`;
  const pg = await open(url);
  const other = await open(url);
  await typeAndSend(pg, start);
  await waitFor(provider + " turn running", () => running(pg));
  for (const n of ["one", "two", "three"]) {
    await typeAndSend(pg, "queued " + n);
    await waitFor("queued " + n + " listed", async () => (await stack(pg).locator("li").count()) >= ["one", "two", "three"].indexOf(n) + 1);
  }
  await waitFor("the other device lists three", async () => (await stack(other).locator("li").count()) === 3);
  if (sendNowAfterStop) {
    await pg.locator('[aria-label="Stop response"]').click();
    await waitFor(provider + " stopped", async () => !(await running(pg)));
    await pg.waitForTimeout(1000);
    assert.equal(await stack(pg).locator("li").count(), 3, "a Stop keeps the queue");
  }
  await pg.screenshot({ path: join(out, shotName + "-before.png") });
  await stack(pg).getByRole("button", { name: "Send now" }).click();
  await waitFor(provider + ": the model got the three queued messages at once", delivered);
  await waitFor("the queue is empty on both pages", async () => (await stack(pg).count()) === 0 && (await stack(other).count()) === 0);
  await waitFor(provider + " idle on the server", async () => (await serverPhase(provider, id)) === "idle");
  await waitFor(provider + " idle", async () => !(await running(pg)));
  // Nothing is left to start another turn on its own.
  await pg.waitForTimeout(2000);
  const body = await pg.locator("body").innerText();
  assert.ok(inOrder(body), provider + ": the conversation shows the three messages in order");
  await pg.screenshot({ path: join(out, shotName + "-after.png") });
  await other.screenshot({ path: join(out, shotName + "-other-device.png") });
  await pg.context().close();
  await other.context().close();
  console.log("PASS", provider, sendNowAfterStop ? "Send now after Stop" : "Send now mid-turn");
}

// ppm/49 (1): a Codex turn that ends by itself takes Stop away on the open page, told live: the socket that carried the
// turn's `done` carries `phase_changed` idle right after it (a new Codex thread renames the chat, and the page then
// opens a socket on the new id, so "no socket opened" would not prove anything; the idle must not come from a greeting).
async function codexTurnEndsOnOpenPage() {
  const id = await session("codex");
  const pg = await open(`${base}/project/app/chat/codex/${id}`);
  const frames = new Map();
  pg.on("websocket", (ws) => {
    if (!ws.url().includes("/chat/")) return;
    const seen = [];
    frames.set(ws, seen);
    ws.on("framereceived", ({ payload }) => {
      try { const f = JSON.parse(String(payload)); if (f.type === "done" || f.type === "phase_changed" || f.type === "session_state") seen.push(f.type === "phase_changed" ? "phase:" + f.phase : f.type); } catch {}
    });
  });
  const before = inputs(codexDir).length;
  await typeAndSend(pg, "WAIT codex plain turn");
  await waitFor("codex turn running", () => running(pg), 10000);
  await waitFor("the fake Codex ran the turn", async () => inputs(codexDir).length > before);
  await waitFor("codex Stop gone on the open page", async () => !(await running(pg)), 10000);
  const live = [...frames.values()].filter((seen) => seen.includes("done"));
  assert.ok(live.length > 0 && live.every((seen) => seen[seen.indexOf("done") + 1] === "phase:idle"),
    "idle follows done on the socket that carried the turn: " + JSON.stringify([...frames.values()]));
  assert.equal(await serverPhase("codex", id), "idle");
  await pg.screenshot({ path: join(out, "codex-turn-end.png") });
  await pg.context().close();
  console.log("PASS codex: Stop goes away after a turn, told live (done then idle on the same socket)");
}

try {
  await codexTurnEndsOnOpenPage();
  await scenario({
    provider: "claude", start: "RUN: timeout 60 tail -f /dev/null; echo waited\nECHO: first turn", sendNowAfterStop: true, shotName: "claude",
    delivered: async () => {
      const all = await prompts();
      const hits = all.filter((p) => /queued (one|two|three)/.test(p));
      return hits.length > 0 && inOrder(hits[0]) && !hits.some((p) => p !== hits[0] && /queued/.test(p) && !inOrder(p));
    },
  });
  // The Claude CLI was given the three in one request, and no later request carried one of them alone.
  const claudeHits = (await prompts()).filter((p) => /queued (one|two|three)/.test(p));
  assert.ok(claudeHits.every(inOrder), "every request that carried a queued message carried all three: " + JSON.stringify(claudeHits));

  await scenario({
    provider: "codex", start: "HOLD codex", sendNowAfterStop: true, shotName: "codex",
    delivered: async () => inputs(codexDir).length >= 3 && inOrder(inputs(codexDir)[2].text),
  });
  assert.equal(inputs(codexDir).length, 3, "Codex: one turn after the stopped one: " + JSON.stringify(inputs(codexDir)));

  await scenario({
    provider: "antigravity", start: "HOLD agy", sendNowAfterStop: false, shotName: "antigravity",
    delivered: async () => inputs(agyDir).length >= 2 && inOrder(inputs(agyDir)[1].text),
  });
  assert.equal(inputs(agyDir).length, 2, "Antigravity: one prompt after the running one: " + JSON.stringify(inputs(agyDir)));
} catch (e) {
  for (const [i, pg] of pages.entries()) await pg.screenshot({ path: join(out, "failure-" + i + ".png") }).catch(() => {});
  await fetch(sideUrl).then((r) => r.text()).then((t) => writeFileSync(join(out, "api-prompts.json"), t)).catch(() => {});
  throw e;
} finally {
  await browser.close();
  stop();
}
console.log("PASS send-now-all e2e");
process.exit(0);
