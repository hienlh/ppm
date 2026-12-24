// Scratch-server E2E: a turn the Claude CLI opens by itself, to answer a background shell's end, keeps the answer above it.
// A turn answers "noted" while a real background shell runs; when the shell ends, the CLI answers its end in a turn of its
// own with no user message in front of it. Two shapes, each at 1440 and at 390px:
//   text: the turn streams its words at once;
//   rich: the turn opens with thinking, then reads a file (a tool card), then streams its words.
// Checked while watching and again after a reload: "noted" is still there, the CLI's answer is there once, the tool card
// is drawn once, and the server showed the chat working (`thinking`) before the turn's first block.
// Fake CLI: fixtures/cli-own-turn-fake-claude.py.
// Usage: PORT=<odd> PLAYWRIGHT_MODULE=<index.mjs> CHROME=<chrome> PPM_RS_BINARY=<exe> PPM_RS_WEB=<dist/web> BUN_DIR=<folder of bun> node cli-own-turn-keeps-answer-e2e.mjs <out dir>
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
const here = dirname(fileURLToPath(import.meta.url));

const home = join(out, "home"), rsHome = join(out, "rust"), bin = join(out, "bin"), cli = join(out, "cli"), alphaDir = join(out, "alpha");
for (const d of [home, rsHome, bin, cli, alphaDir]) mkdirSync(d, { recursive: true });
writeFileSync(join(cli, "fake-claude.py"), readFileSync(join(here, "fixtures", "cli-own-turn-fake-claude.py")));
chmodSync(join(cli, "fake-claude.py"), 0o755);
const executable = join(bin, "ppm-server");
copyFileSync(need("PPM_RS_BINARY"), executable);
chmodSync(executable, 0o755);
symlinkSync(need("PPM_RS_WEB"), join(bin, "web"), "dir");
symlinkSync(resolve(here, "../../scripts"), join(out, "scripts"), "dir");
const env = { HOME: home, PPM_RS_HOME: rsHome, PPM_RS_PORT: String(port), PPM_RS_CLAUDE_CLI: join(cli, "fake-claude.py"),
  RUST_MIN_STACK: process.env.RUST_MIN_STACK ?? "16777216", SHELL: "/bin/bash", LANG: "C.UTF-8",
  PATH: [need("BUN_DIR"), "/usr/bin", "/bin", "/usr/local/bin", "/opt/homebrew/bin"].join(":") };
const serverLog = openSync(join(out, "server.log"), "a");
const server = spawn(executable, [], { cwd: out, env, stdio: ["ignore", serverLog, serverLog], detached: true });
console.log(`Scratch server PID: ${server.pid} (its own process group, fake CLI included)`);
const stopServer = () => { try { process.kill(-server.pid, "SIGTERM"); } catch { /* gone */ } };
process.on("exit", stopServer);
const base = "http://127.0.0.1:" + port;
let browser;
const sockets = [];
const results = [];
const facts = [];
const ok = (name) => { results.push(name); console.log("PASS " + name); };
const waitFor = async (what, fn, ms = 30000) => {
  for (const until = Date.now() + ms; Date.now() < until;) { const v = await fn(); if (v) return v; await new Promise((r) => setTimeout(r, 200)); }
  assert.fail("Timed out: " + what);
};
const jsonl = (name) => existsSync(join(cli, name)) ? readFileSync(join(cli, name), "utf8").trim().split("\n").filter(Boolean).map((l) => JSON.parse(l)) : [];
try {
  for (let i = 0; ; i++) {
    if (await fetch(base + "/api/health").then((r) => r.ok, () => false)) break;
    if (i > 300) assert.fail("server did not start");
    await new Promise((r) => setTimeout(r, 100));
  }
  const db = new DatabaseSync(join(rsHome, "ppm-rs.db"), { readOnly: true });
  const token = db.prepare("SELECT token FROM auth").get().token;
  db.close();
  const call = async (method, path, body) => {
    const r = await fetch(base + path, { method, headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" }, body: body ? JSON.stringify(body) : undefined });
    return [r.status, await r.json().catch(() => null)];
  };
  assert.equal((await call("POST", "/api/projects", { path: alphaDir, name: "alpha" }))[0], 201);
  for (const intro of (await call("GET", "/api/feature-intros"))[1]?.data?.pending ?? []) await call("POST", "/api/feature-intros/" + encodeURIComponent(intro.id) + "/answer", { answer: "off" });
  const chat = async (title) => (await call("POST", "/api/project/alpha/chat/sessions", { providerId: "claude", title }))[1].data.id;
  const open = (id) => new Promise((done, fail) => {
    const ws = new WebSocket(`ws://127.0.0.1:${port}/ws/project/alpha/chat/${id}?providerId=claude&token=${encodeURIComponent(token)}`);
    const tab = { ws, frames: [], send: (o) => ws.send(JSON.stringify(o)) };
    sockets.push(ws);
    ws.onmessage = (e) => { const f = JSON.parse(String(e.data)); tab.frames.push(f); if (f.type === "session_state") done(tab); };
    ws.onerror = () => fail(Error("socket to " + id));
  });

  browser = await chromium.launch({ executablePath: need("CHROME"), headless: true });
  const page = async (url, width, height) => {
    const ctx = await browser.newContext({ viewport: { width, height }, serviceWorkers: "block", deviceScaleFactor: 2 });
    await ctx.addInitScript((t) => {
      localStorage.setItem("ppm-auth-token", t);
      localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", completed: [], skipped: [] }));
    }, token);
    const pg = await ctx.newPage();
    const errors = [];
    pg.on("pageerror", (e) => errors.push(String(e)));
    await pg.goto(url);
    await pg.locator('textarea[aria-label="Message"]:visible').waitFor({ timeout: 30000 });
    return { ctx, pg, errors };
  };
  /** What the chat shows, counted from its visible text. */
  const screen = (pg) => pg.evaluate(() => {
    const t = document.body.innerText;
    return {
      noted: (t.match(/\bnoted\b/g) ?? []).length,
      answer: (t.match(/Background task \S+ finished\./g) ?? []).length,
      toolCard: (t.match(/bg-shell-output\.log/g) ?? []).length,
    };
  });
  const overflow = (pg) => pg.evaluate(() => document.documentElement.scrollWidth > window.innerWidth + 1);

  for (const shape of ["text", "rich"]) {
    for (const [device, width, height] of [["desktop", 1440, 900], ["phone-390", 390, 844]]) {
      const name = `${shape}-${device}`;
      const id = await chat(`Own turn ${name}`);
      const tab = await open(id);
      const dones = () => tab.frames.filter((f) => f.type === "done").length;
      tab.send({ type: "message", content: `BG 4\nHOLD 1\nOWN ${shape}`, clientMessageId: crypto.randomUUID() });
      const a = await page(`${base}/project/alpha/chat/claude/${id}`, width, height);
      await waitFor(name + ": the held turn answered", () => dones() >= 1);
      await waitFor(name + ": noted on screen", async () => (await screen(a.pg)).noted > 0);
      await waitFor(name + ": the CLI answered the shell's end in a turn of its own", () => jsonl("followups.jsonl").some((f) => f.sid === id) && dones() >= 2, 45000);
      await waitFor(name + ": its answer on screen", async () => (await screen(a.pg)).answer > 0, 15000);
      await new Promise((r) => setTimeout(r, 1500));

      // The server side: the chat works before the CLI's own turn shows its first block.
      const firstDone = tab.frames.findIndex((f) => f.type === "done");
      const idle = tab.frames.findIndex((f, i) => i > firstDone && f.type === "phase_changed" && f.phase === "idle");
      const first = tab.frames.slice(idle + 1).find((f) => ["phase_changed", "thinking", "tool_use", "text"].includes(f.type) && !f.parentToolUseId);
      assert.deepEqual([first?.type, first?.phase], ["phase_changed", "thinking"], name + ": the chat works from the turn's start: " + JSON.stringify(first));

      const live = await screen(a.pg);
      await a.pg.screenshot({ path: join(out, `${name}-before-reload.png`) });
      await a.pg.reload();
      await a.pg.locator('textarea[aria-label="Message"]:visible').waitFor({ timeout: 30000 });
      await waitFor(name + ": the chat read back", async () => (await screen(a.pg)).answer > 0, 15000);
      await new Promise((r) => setTimeout(r, 1500));
      const reloaded = await screen(a.pg);
      await a.pg.screenshot({ path: join(out, `${name}-after-reload.png`) });
      facts.push({ name, live, reloaded, overflow: await overflow(a.pg), errors: a.errors });
      console.log(`${name}: live ${JSON.stringify(live)} reloaded ${JSON.stringify(reloaded)}`);

      for (const [when, s] of [["live", live], ["after reload", reloaded]]) {
        assert.equal(s.noted, 1, `${name} ${when}: the held turn's answer is on screen once`);
        assert.equal(s.answer, 1, `${name} ${when}: the CLI's answer is on screen once`);
        if (shape === "rich") assert.equal(s.toolCard, 1, `${name} ${when}: the tool card is drawn once`);
      }
      assert.equal(await overflow(a.pg), false, name + ": no sideways scroll");
      assert.deepEqual(a.errors, [], name + ": no page errors");
      await a.ctx.close();
      ok(`${name}: the CLI's own turn keeps the answer above it, live and after a reload`);
    }
  }
  writeFileSync(join(out, "result.json"), JSON.stringify({ ok: true, passed: results, facts }, null, 2));
  console.log(`ALL PASS (${results.length})`);
} catch (e) {
  writeFileSync(join(out, "result.json"), JSON.stringify({ ok: false, passed: results, facts, error: String(e?.stack ?? e) }, null, 2));
  console.error(e);
  process.exitCode = 1;
} finally {
  for (const ws of sockets) { try { ws.close(); } catch { /* closed */ } }
  await browser?.close();
  stopServer();
}
