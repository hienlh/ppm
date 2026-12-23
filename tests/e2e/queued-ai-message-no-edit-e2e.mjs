// Scratch-server E2E: only the person's own queued message has an Edit button. A message another chat sent, or PPM's
// own, is refused for editing by the server too, while X still removes it, and X on another chat's message tells that
// chat. A worker chat runs a long turn on the fake Claude CLI (fixtures/ai-messaging-fake-claude.py, `HOLD`); the person
// queues a message over the chat's socket and the project's manager chat sends one with send_to_session through PPM's
// real MCP endpoint. Then, on desktop and a 390px phone, the queue shows both, with Edit on the person's only. An old tab's edit of the AI's message (no `discard`) is refused and the message
// stays; X in the page removes it and the manager is told, once. The same for a message the PPM Assistant sent.
// Usage: PORT=<odd> PLAYWRIGHT_MODULE=<index.mjs> CHROME=<chrome> PPM_RS_BINARY=<exe> PPM_RS_WEB=<dist/web> node queued-ai-message-no-edit-e2e.mjs <out dir>
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { chmodSync, copyFileSync, existsSync, mkdirSync, openSync, readFileSync, symlinkSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { DatabaseSync } from "node:sqlite";

const out = resolve(process.argv[2] ?? assert.fail("out dir"));
const need = (k) => process.env[k] || assert.fail(k + " is not set");
const port = Number(need("PORT"));
assert.ok(port % 2 === 1 && ![3210, 8080, 8081, 8291, 3291, 8451].includes(port), "an odd scratch port");
const { chromium } = await import(need("PLAYWRIGHT_MODULE"));

const home = join(out, "home"), rsHome = join(out, "rust"), bin = join(out, "bin"), cli = join(out, "cli"), alphaDir = join(out, "alpha");
for (const d of [home, rsHome, bin, cli, alphaDir]) mkdirSync(d, { recursive: true });
const fake = join(cli, "fake-claude.py");
writeFileSync(fake, readFileSync(join(dirname(fileURLToPath(import.meta.url)), "fixtures", "ai-messaging-fake-claude.py")));
chmodSync(fake, 0o755);
const executable = join(bin, process.platform === "win32" ? "ppm-server.exe" : "ppm-server");
copyFileSync(need("PPM_RS_BINARY"), executable);
chmodSync(executable, 0o755);
symlinkSync(need("PPM_RS_WEB"), join(bin, "web"), process.platform === "win32" ? "junction" : "dir");
const env = { HOME: home, PPM_RS_HOME: rsHome, PPM_RS_PORT: String(port), PPM_RS_CLAUDE_CLI: fake, RUST_MIN_STACK: process.env.RUST_MIN_STACK ?? "16777216", SHELL: "/bin/bash", LANG: "C.UTF-8", PATH: "/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin" };
const serverLog = openSync(join(out, "server.log"), "a");
const server = spawn(executable, [], { cwd: out, env, stdio: ["ignore", serverLog, serverLog], detached: true });
console.log(`Scratch server PID: ${server.pid} (its own process group, fake CLIs included)`);
const stopServer = () => { try { process.kill(-server.pid, "SIGTERM"); } catch { /* gone */ } };
process.on("exit", stopServer);
const base = "http://127.0.0.1:" + port;
let browser;
const sockets = [];
const results = [];
const ok = (name) => { results.push(name); console.log("PASS " + name); };
try {
  for (let i = 0; ; i++) {
    if (await fetch(base + "/api/health").then((r) => r.ok, () => false)) break;
    if (i > 300) assert.fail("server did not start");
    await new Promise((r) => setTimeout(r, 100));
  }
  const one = (q) => {
    const c = new DatabaseSync(join(rsHome, "ppm-rs.db"));
    try { c.exec("PRAGMA busy_timeout=5000"); const r = c.prepare(q).all()[0]; return r ? Object.values(r)[0] : undefined; } finally { c.close(); }
  };
  const token = one("SELECT token FROM auth");
  // send_to_session is off on a fresh server.
  const putTools = await fetch(base + "/api/settings/ai", { method: "PUT", headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" }, body: JSON.stringify({ ppm_tools: { send_to_session: true } }) });
  assert.equal(putTools.status, 200, "turn on send_to_session");
  const call = async (method, path, body) => {
    const r = await fetch(base + path, { method, headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" }, body: body ? JSON.stringify(body) : undefined });
    return [r.status, await r.json().catch(() => null)];
  };
  const waitFor = async (what, fn, ms = 45000) => {
    for (const until = Date.now() + ms; Date.now() < until;) { const v = await fn(); if (v) return v; await new Promise((r) => setTimeout(r, 200)); }
    assert.fail("Timed out: " + what);
  };

  assert.equal((await call("POST", "/api/projects", { path: alphaDir, name: "alpha" }))[0], 201);
  const chat = async (title) => (await call("POST", "/api/project/alpha/chat/sessions", { providerId: "claude", title }))[1].data.id;
  const worker = await chat("Worker"), manager = await chat("QL Alpha");
  const miu = (await call("POST", "/api/project/__assistant__/chat/sessions", { providerId: "claude", title: "Miu" }))[1].data.id;
  assert.ok((await call("PUT", "/api/assistant/managers/alpha", { sessionId: manager }))[0] < 300);
  for (const intro of (await call("GET", "/api/feature-intros"))[1]?.data?.pending ?? []) await call("POST", "/api/feature-intros/" + encodeURIComponent(intro.id) + "/answer", { answer: "off" });

  // A chat's socket as a person's tab holds it: every frame it gets is kept.
  const open = (id, project = "alpha") => new Promise((done, fail) => {
    const ws = new WebSocket(`ws://127.0.0.1:${port}/ws/project/${project}/chat/${id}?providerId=claude&token=${encodeURIComponent(token)}`);
    const tab = { ws, frames: [], send: (o) => ws.send(JSON.stringify(o)) };
    sockets.push(ws);
    ws.onmessage = (e) => {
      const f = JSON.parse(String(e.data));
      tab.frames.push(f);
      if (f.type === "session_state") done(tab);
    };
    ws.onerror = () => fail(Error("socket to " + id));
  });
  const lastQueue = (tab) => tab.frames.filter((f) => f.type === "queue_state").at(-1)?.queue ?? [];

  // The worker's long turn, then the person's message behind it.
  const tab = await open(worker);
  tab.send({ type: "message", content: "HOLD 240", clientMessageId: crypto.randomUUID() });
  await waitFor("the worker's turn runs", () => tab.frames.some((f) => f.type === "phase_changed" && f.phase !== "idle"));
  tab.send({ type: "message", content: "Also check the phone layout.", clientMessageId: crypto.randomUUID() });
  await waitFor("the person's message is queued", () => lastQueue(tab).some((e) => e.content === "Also check the phone layout."));

  // The manager's turn sends the worker a message with send_to_session.
  const ql = await open(manager);
  const report = "Report from QL: the build is green, go on with the tests.";
  ql.send({ type: "message", content: `CALL ppm-sessions send_to_session ${JSON.stringify({ session_id: worker, message: report })}`, clientMessageId: crypto.randomUUID() });
  const queue = await waitFor("both messages queued", () => { const q = lastQueue(tab); return q.length >= 2 && q.some((e) => String(e.content).includes("the build is green")) && q; });
  const mine = queue.find((e) => e.content === "Also check the phone layout.");
  const ai = queue.find((e) => String(e.content).includes("the build is green"));
  assert.equal(mine.from, "user", JSON.stringify(mine));
  assert.equal(ai.from, "ai", JSON.stringify(ai));
  // PPM's own messages (no Edit either) are covered by the unit tests: a REST or extension message to a chat running a
  // turn is refused (BUSY_QUEUED), so none can be queued here.
  ok("the queue names the person's message and the manager's");
  const inputs = () => existsSync(join(cli, "inputs.jsonl")) ? readFileSync(join(cli, "inputs.jsonl"), "utf8").trim().split("\n").filter(Boolean).map((l) => JSON.parse(l)) : [];
  const notes = (sid) => inputs().filter((i) => i.sid === sid && i.text.includes("[PPM] The user removed your message"));

  browser = await chromium.launch({ executablePath: need("CHROME"), headless: true });
  for (const [device, width, height] of [["desktop", 1440, 900], ["phone-390", 390, 844]]) {
    const ctx = await browser.newContext({ viewport: { width, height }, serviceWorkers: "block", deviceScaleFactor: 2 });
    await ctx.addInitScript(({ t }) => {
      localStorage.setItem("ppm-auth-token", t);
      localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", completed: [], skipped: [] }));
    }, { t: token });
    const pg = await ctx.newPage();
    const errors = [];
    pg.on("pageerror", (e) => errors.push(String(e)));
    await pg.goto(`${base}/project/alpha/chat/claude/${worker}`);
    const stack = pg.locator('[data-testid="queued-messages"]:visible');
    try {
      await waitFor(device + ": the queue shows both", async () => (await stack.locator("li").count()) === 2, 30000);
    } catch (e) {
      await pg.screenshot({ path: join(out, `${device}-FAIL.png`) });
      throw e;
    }
    const row = (text) => stack.locator("li", { hasText: text });
    assert.equal(await row("Also check the phone layout.").locator('[aria-label="Edit queued message"]').count(), 1, device + ": Edit on the person's message");
    assert.equal(await row("the build is green").locator('[aria-label="Edit queued message"]').count(), 0, device + ": no Edit on the AI's message");
    assert.equal(await stack.locator('[aria-label="Remove queued message"]').count(), 2, device + ": X on both");
    const sizes = await stack.locator("li button").evaluateAll((bs) => bs.map((b) => Math.round(b.getBoundingClientRect().height)));
    const sendNowHeight = await stack.getByRole("button", { name: "Send now" }).evaluate((b) => Math.round(b.getBoundingClientRect().height));
    // The design rule's sizes: row icon buttons 28px on desktop and 22px on a phone, Send now 28 / 26px.
    assert.ok(sizes.every((h) => h === (device === "desktop" ? 28 : 22)), device + ": row button heights " + JSON.stringify(sizes));
    assert.equal(sendNowHeight, device === "desktop" ? 28 : 26, device + ": Send now height");
    assert.equal(await pg.evaluate(() => document.documentElement.scrollWidth > window.innerWidth + 1), false, device + ": no sideways scroll");
    await stack.scrollIntoViewIfNeeded();
    await pg.screenshot({ path: join(out, `queue-${device}.png`) });
    await stack.screenshot({ path: join(out, `queue-${device}-stack.png`) });
    assert.deepEqual(errors, [], device + ": no page errors");
    console.log(`${device}: row button heights ${JSON.stringify(sizes)}`);
    await ctx.close();
    ok(device + ": Edit only on the person's message");
  }

  // An old tab's Edit (no `discard`): refused, the message stays.
  tab.send({ type: "queue_take_back", id: ai.id });
  const refused = await waitFor("the edit is answered", () => tab.frames.find((f) => f.type === "queue_taken_back" && f.id === ai.id));
  assert.ok(!("content" in refused) && /cannot be edited/.test(refused.error ?? ""), JSON.stringify(refused));
  await new Promise((r) => setTimeout(r, 500));
  assert.ok(lastQueue(tab).some((e) => e.id === ai.id), "the AI's message is still queued");
  ok("the server refuses an edit of the AI's message");

  // X in the page removes it, and the person's message stays.
  const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 }, serviceWorkers: "block" });
  await ctx.addInitScript(({ t }) => { localStorage.setItem("ppm-auth-token", t); }, { t: token });
  const pg = await ctx.newPage();
  await pg.goto(`${base}/project/alpha/chat/claude/${worker}`);
  const stack = pg.locator('[data-testid="queued-messages"]:visible');
  await waitFor("the queue shows both", async () => (await stack.locator("li").count()) === 2, 30000);
  await stack.locator("li", { hasText: "the build is green" }).locator('[aria-label="Remove queued message"]').click();
  await waitFor("the AI's message is removed", () => !lastQueue(tab).some((e) => e.id === ai.id));
  assert.ok(lastQueue(tab).some((e) => e.id === mine.id), "the person's message stays");
  assert.equal(await pg.locator("textarea").first().inputValue(), "", "X puts nothing in the composer");
  await ctx.close();
  ok("X removes the AI's message");

  // The manager is told, once, by PPM, with the start of its words.
  const told = await waitFor("the manager is told", () => notes(manager)[0]);
  assert.ok(told.text.includes('to "Worker"') && told.text.includes("Report from QL: the build is green"), told.text);
  await new Promise((r) => setTimeout(r, 2000));
  assert.equal(notes(manager).length, 1, "told once");
  ok("X tells the manager its message was removed unread");

  // The same when the PPM Assistant sent it: the manager runs a long turn, Miu writes to it, X removes it.
  ql.send({ type: "message", content: "HOLD 240", clientMessageId: crypto.randomUUID() });
  await waitFor("the manager's turn runs", () => ql.frames.some((f) => f.type === "phase_changed" && f.phase !== "idle"));
  const miuTab = await open(miu, "__assistant__");
  miuTab.send({ type: "message", content: `CALL ppm-sessions send_to_session ${JSON.stringify({ session_id: manager, message: "Miu here: the user asked for a status line." })}`, clientMessageId: crypto.randomUUID() });
  const fromMiu = await waitFor("Miu's message is queued for the manager", () => lastQueue(ql).find((e) => String(e.content).includes("Miu here")), 60000);
  assert.equal(fromMiu.from, "ai", JSON.stringify(fromMiu));
  ql.send({ type: "queue_take_back", id: fromMiu.id, discard: true });
  await waitFor("Miu's message is removed", () => !lastQueue(ql).some((e) => e.id === fromMiu.id));
  const miuTold = await waitFor("Miu is told", () => notes(miu)[0], 60000);
  assert.ok(miuTold.text.includes("Miu here: the user asked for a status line."), miuTold.text);
  ok("X tells the PPM Assistant its message was removed unread");

  writeFileSync(join(out, "result.json"), JSON.stringify({ ok: true, passed: results }, null, 2));
  console.log(`ALL PASS (${results.length})`);
} catch (e) {
  writeFileSync(join(out, "result.json"), JSON.stringify({ ok: false, passed: results, error: String(e?.stack ?? e) }, null, 2));
  console.error(e);
  process.exitCode = 1;
} finally {
  for (const ws of sockets) { try { ws.close(); } catch { /* closed */ } }
  await browser?.close();
  stopServer();
}
