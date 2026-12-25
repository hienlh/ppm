// Scratch-server E2E for the Assistant's live state (ppm/404 P2), on the real binary with a fake Claude CLI
// (fixtures/fake-claude-cli.mjs) that records what each turn receives and makes the tool calls a message names.
// Checks, on a scratch PPM (its own PPM_HOME, PPM_RS_HOME, HOME and USERPROFILE; never the live database):
//   1. watched_machines is set through the settings route (and a bad value is refused);
//   2. an Assistant turn carries "Live state" just before the Now line: memory with its reading against the guard's
//      floors, the drives, the watched machine found by its MagicDNS name, and a name Tailscale does not know;
//   3. machines_status, called through PPM's real MCP endpoint, answers the same readings;
//   4. with a `tailscale` that fails first on PATH (a second server start on the same scratch home), the machines line
//      says unknown, and memory and disks still show;
//   5. the machines_status card on desktop and on a 390px phone, by Playwright against the scratch server.
// Usage (HIEN-PC, PowerShell): $env:PORT=<odd>; $env:WATCH="<tailscale machine>"; $env:PPM_RS_BINARY="<ppm-server.exe>";
//   $env:PPM_RS_WEB="<dist web>"; $env:PLAYWRIGHT_MODULE="<playwright-core index.mjs>"; $env:FAKE_CLAUDE_EXE="<compiled fake>";
//   node live-state-e2e.mjs <out dir>
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync, openSync, readFileSync, symlinkSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { DatabaseSync } from "node:sqlite";

const out = resolve(process.argv[2] ?? assert.fail("out dir"));
const need = (k) => process.env[k] || assert.fail(k + " is not set");
const port = Number(need("PORT"));
assert.ok(port % 2 === 1 && ![3210, 8080, 8081, 8082, 8291, 3291, 8451].includes(port), "an odd scratch port");
const watch = need("WATCH");
// A Windows path is imported as a file:// URL.
const { chromium } = await import(pathToFileURL(need("PLAYWRIGHT_MODULE")).href);

const home = join(out, "home"), rsHome = join(out, "rust"), ppmHome = join(out, "ppm"), bin = join(out, "bin"), cli = join(out, "cli"), failing = join(out, "failing-tailscale"), alphaDir = join(out, "alpha");
for (const d of [home, rsHome, ppmHome, bin, cli, failing, alphaDir, join(home, "AppData", "Roaming"), join(home, "AppData", "Local")]) mkdirSync(d, { recursive: true });
// PPM starts the Claude CLI directly, so on Windows the fake must be an .exe: `bun build --compile
// fixtures/fake-claude-cli.mjs --outfile fake-claude.exe`, passed as FAKE_CLAUDE_EXE. Elsewhere the script itself runs.
const fake = process.env.FAKE_CLAUDE_EXE ? join(cli, "fake-claude.exe") : join(cli, "fake-claude-cli.mjs");
if (process.env.FAKE_CLAUDE_EXE) copyFileSync(process.env.FAKE_CLAUDE_EXE, fake);
else writeFileSync(fake, readFileSync(join(dirname(fileURLToPath(import.meta.url)), "fixtures", "fake-claude-cli.mjs")));
// A `tailscale` that always fails, put first on PATH for the second server start.
writeFileSync(join(failing, "tailscale.cmd"), "@echo off\r\necho tailscale: not running (e2e) 1>&2\r\nexit /b 1\r\n");
const executable = join(bin, process.platform === "win32" ? "ppm-server.exe" : "ppm-server");
copyFileSync(need("PPM_RS_BINARY"), executable);
if (!existsSync(join(bin, "web"))) symlinkSync(need("PPM_RS_WEB"), join(bin, "web"), process.platform === "win32" ? "junction" : "dir");

// The scratch environment: the inherited one without any Claude, Codex, Anthropic or PPM variable, every home moved.
const baseEnv = Object.fromEntries(Object.entries(process.env).filter(([k]) => !/^(ANTHROPIC|CLAUDE|CODEX|OPENAI|PPM_)/i.test(k)));
Object.assign(baseEnv, {
  HOME: home, USERPROFILE: home, APPDATA: join(home, "AppData", "Roaming"), LOCALAPPDATA: join(home, "AppData", "Local"),
  PPM_HOME: ppmHome, PPM_RS_HOME: rsHome, PPM_RS_PORT: String(port), PPM_RS_CLAUDE_CLI: fake, RUST_MIN_STACK: "16777216",
});
const pathKey = Object.keys(baseEnv).find((k) => k.toUpperCase() === "PATH") ?? "PATH";

let server;
const base = "http://127.0.0.1:" + port;
const start = async (extraPathFirst) => {
  const env = { ...baseEnv };
  if (extraPathFirst) env[pathKey] = extraPathFirst + (process.platform === "win32" ? ";" : ":") + env[pathKey];
  const log = openSync(join(out, "server.log"), "a");
  server = spawn(executable, [], { cwd: out, env, stdio: ["ignore", log, log], windowsHide: true });
  console.log(`Scratch server PID: ${server.pid}`);
  for (let i = 0; ; i++) {
    if (await fetch(base + "/api/health").then((r) => r.ok, () => false)) return;
    if (i > 600) assert.fail("server did not start (see server.log)");
    await new Promise((r) => setTimeout(r, 100));
  }
};
const stop = async () => {
  if (!server) return;
  const s = server;
  server = undefined;
  try { s.kill(); } catch { /* gone */ }
  await new Promise((r) => (s.exitCode !== null ? r() : s.once("exit", r)));
};
process.on("exit", () => { try { server?.kill(); } catch { /* gone */ } });

let browser;
const results = [];
const ok = (name) => { results.push(name); console.log("PASS " + name); };
const jsonl = (name) => existsSync(join(cli, name)) ? readFileSync(join(cli, name), "utf8").trim().split("\n").filter(Boolean).map((l) => JSON.parse(l)) : [];
try {
  await start();
  const sql = (q) => {
    const c = new DatabaseSync(join(rsHome, "ppm-rs.db"));
    try { c.exec("PRAGMA busy_timeout=5000"); return c.prepare(q).all(); } finally { c.close(); }
  };
  const token = Object.values(sql("SELECT token FROM auth")[0])[0];
  const call = async (method, path, body) => {
    const r = await fetch(base + path, { method, headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" }, body: body ? JSON.stringify(body) : undefined });
    return [r.status, await r.json().catch(() => null)];
  };
  const waitFor = async (what, fn, ms = 45000) => {
    for (const until = Date.now() + ms; Date.now() < until;) { const v = await fn(); if (v) return v; await new Promise((r) => setTimeout(r, 300)); }
    assert.fail("Timed out: " + what);
  };

  assert.equal((await call("POST", "/api/projects", { path: alphaDir, name: "alpha" }))[0], 201);
  for (const intro of (await call("GET", "/api/feature-intros"))[1]?.data?.pending ?? []) await call("POST", "/api/feature-intros/" + encodeURIComponent(intro.id) + "/answer", { answer: "off" });
  const miu = (await call("POST", "/api/project/__assistant__/chat/sessions", { providerId: "claude", title: "Miu" }))[1].data.id;

  // 1. The setting, through the route the Assistant's settings tools also use.
  const [bad] = await call("PUT", "/api/assistant/settings", { watched_machines: "not a list" });
  assert.ok(bad >= 400, "a bad watched_machines is refused: " + bad);
  const [good, saved] = await call("PUT", "/api/assistant/settings", { watched_machines: [watch, "no-such-box-e2e"] });
  assert.ok(good < 300, "saved: " + good + " " + JSON.stringify(saved));
  ok("watched_machines is validated and saved by the settings route");

  const say = (id, content) => new Promise((done, fail) => {
    const ws = new WebSocket(`ws://127.0.0.1:${port}/ws/project/__assistant__/chat/${id}?providerId=claude&token=${encodeURIComponent(token)}`);
    let sent = false;
    const timer = setTimeout(() => { ws.close(); fail(Error("the turn did not end within 90 s")); }, 90000);
    ws.onclose = () => clearTimeout(timer);
    ws.onmessage = (e) => {
      const f = JSON.parse(String(e.data));
      // Every frame of the turn, so a turn that ends without reaching the CLI says why.
      writeFileSync(join(out, "ws-frames.jsonl"), JSON.stringify(f).slice(0, 2000) + "\n", { flag: "a" });
      if (f.type === "session_state" && !sent) { sent = true; ws.send(JSON.stringify({ type: "message", content, clientMessageId: crypto.randomUUID() })); }
      if (sent && f.type === "done") { ws.close(); done(); }
    };
    ws.onerror = () => fail(Error("the chat socket failed"));
  });
  const lastInput = () => jsonl("inputs.jsonl").filter((i) => i.sid === miu).at(-1)?.text ?? "";
  // The refresher reads once a minute: ask until a turn carries the machines line (at most ~2 minutes).
  const turnUntil = async (what, test) => {
    for (let n = 1; n <= 9; n++) {
      await say(miu, `máy còn RAM ko e? (${n})`);
      if (test(lastInput())) return lastInput();
      await new Promise((r) => setTimeout(r, 15000));
    }
    writeFileSync(join(out, "last-input.txt"), lastInput());
    assert.fail("no turn carried " + what + " (last input in last-input.txt)");
  };

  // 2. The block on an Assistant turn.
  const input = await turnUntil("the watched machines", (t) => t.includes("no-such-box-e2e"));
  writeFileSync(join(out, "turn-input-live-state.txt"), input);
  const live = input.indexOf("Live state (read by PPM");
  const now = input.lastIndexOf("\n\nNow: ");
  assert.ok(live >= 0 && now > live && !input.slice(live, now).includes("\n\n"), "Live state just before the Now line");
  const block = input.slice(live, now);
  assert.match(block, /memory at \d\d:\d\d: [\d.]+ GB free commit of [\d.]+ GB/, "free commit with its time");
  assert.match(block, /(the warn floor is [\d.]+ GB, so the machine is NOT short of memory|below the warn floor of [\d.]+ GB, above the block floor of [\d.]+ GB: heavy jobs still run, so the machine is NOT short of memory|under the block floor of [\d.]+ GB: the machine IS short of memory)/, "the reading against the guard's floors");
  assert.ok(!block.includes("memory is low"), "the warn band is never called low");
  assert.match(block, /disks at \d\d:\d\d: .*C: [\d.]+ GB free of [\d.]+ GB/, "the drives");
  assert.match(block, new RegExp(`\\(${watch}\\) at \\d\\d:\\d\\d: (online|OFFLINE)`), "the watched machine found by its MagicDNS name");
  assert.ok(block.includes("- no-such-box-e2e: not found among the Tailscale machines"), "a name Tailscale does not know");
  ok("an Assistant turn carries the live state, just before the clock");

  // 3. The tool, through PPM's real MCP endpoint.
  await say(miu, 'CALL ppm-assistant machines_status {}');
  const c = jsonl("calls.jsonl").filter((x) => x.tool === "machines_status").at(-1);
  assert.ok(c && !c.result.isError, "machines_status answered: " + JSON.stringify(c?.result).slice(0, 300));
  const status = JSON.parse(c.result.content[0].text);
  writeFileSync(join(out, "machines-status.json"), JSON.stringify(status, null, 2));
  assert.match(status.memory.hint, /floor/);
  assert.ok(status.disks.drives.length >= 1 && status.disks.drives.some((d) => d.name === "C:"));
  assert.equal(status.watchedMachines.machines.length, 2);
  assert.equal(status.watchedMachines.machines[1].state, "not found");
  ok("machines_status answers the same readings through MCP");

  // 4. The card, on desktop and on a 390px phone (Playwright, headless, against the scratch server only), before the
  // restart below, while the turn that called the tool is the chat's latest.
  browser = await chromium.launch({ channel: process.env.PLAYWRIGHT_CHANNEL || "chrome", headless: true });
  for (const [device, width, height] of [["desktop", 1440, 900], ["phone", 390, 844]]) {
    const ctx = await browser.newContext({ viewport: { width, height }, serviceWorkers: "block" });
    await ctx.addInitScript(({ t }) => {
      localStorage.setItem("ppm-auth-token", t);
      localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", completed: [], skipped: [] }));
    }, { t: token });
    const pg = await ctx.newPage();
    await pg.goto(`${base}/project/__assistant__/chat/claude/${miu}`);
    try {
      await waitFor(device + ": the machine status card", async () => /Machine status/.test(await pg.locator("body").innerText()), 30000);
    } catch (e) {
      await pg.screenshot({ path: join(out, `${device}-FAIL-card.png`) }).catch(() => {});
      writeFileSync(join(out, `${device}-FAIL-card.txt`), await pg.locator("body").innerText().catch(() => ""));
      throw e;
    }
    const text = await pg.locator("body").innerText();
    assert.ok(!text.includes("mcp__ppm-assistant__machines_status"), device + ": no raw tool name");
    assert.match(text, /free (commit|RAM)/, device + ": the card's line reads the answer");
    await pg.getByText("Machine status").first().scrollIntoViewIfNeeded();
    await pg.screenshot({ path: join(out, `${device}-machine-status-card.png`) });
    assert.equal(await pg.evaluate(() => document.documentElement.scrollWidth > window.innerWidth + 1), false, device + ": no sideways scroll");
    ok(device + " card");

    // The watched machines field in Settings → PPM Assistant → Digest & quiet hours: shows the saved list, is the
    // height design-guidelines §3 gives a text control (28px desktop, 26px phone), and saves an edit.
    await pg.goto(`${base}/?openSettings=assistant`);
    await waitFor(device + ": the digest tab", async () => (await pg.locator('[data-testid="assistant-settings-tab-digest"]').count()) > 0, 30000);
    await pg.locator('[data-testid="assistant-settings-tab-digest"]').first().click();
    const field = pg.locator("[data-watched-machines]:visible").first();
    await waitFor(device + ": the watched machines field", async () => (await field.count()) > 0 && (await field.inputValue()) === `${watch}, no-such-box-e2e`, 30000);
    const box = await field.boundingBox();
    assert.equal(Math.round(box.height), device === "phone" ? 26 : 28, device + ": text control height");
    if (device === "desktop") {
      // What the page sent to the settings route and what it answered, kept for a failed save.
      pg.on("response", async (r) => {
        if (!r.url().includes("/api/assistant/settings") || r.request().method() !== "PUT") return;
        const body = await r.text().catch(() => "");
        writeFileSync(join(out, "settings-puts.jsonl"), JSON.stringify({ status: r.status(), sent: (r.request().postData() ?? "").slice(0, 600), answer: body.slice(0, 600) }) + "\n", { flag: "a" });
      });
      const saved = async (what, n) => {
        try {
          // The route answers { ok, data: { settings } }.
          await waitFor(what, async () => ((await call("GET", "/api/assistant/settings"))[1]?.data?.settings?.watched_machines ?? []).length === n, 30000);
        } catch (e) {
          await pg.screenshot({ path: join(out, `${device}-FAIL-field-save.png`) }).catch(() => {});
          writeFileSync(join(out, `${device}-FAIL-field-save.txt`), await pg.locator("body").innerText().catch(() => ""));
          throw e;
        }
      };
      await field.fill(`${watch}, no-such-box-e2e, extra-box-e2e`);
      await field.press("Enter");
      await saved("the field's edit saved", 3);
      await field.fill(`${watch}, no-such-box-e2e`);
      await field.press("Enter");
      await saved("the field's second edit saved", 2);
    }
    await field.scrollIntoViewIfNeeded();
    await pg.screenshot({ path: join(out, `${device}-watched-machines-field.png`) });
    assert.equal(await pg.evaluate(() => document.documentElement.scrollWidth > window.innerWidth + 1), false, device + ": no sideways scroll in Settings");
    await ctx.close();
    ok(device + " watched machines field");
  }

  // 5. Tailscale failing: the machines line says unknown; memory and disks still show.
  await stop();
  await start(failing);
  const failed = await turnUntil("the failed Tailscale read", (t) => t.includes("Watched machines: unknown (could not read Tailscale:"));
  writeFileSync(join(out, "turn-input-tailscale-failed.txt"), failed);
  assert.match(failed, /memory at \d\d:\d\d:/);
  assert.match(failed, /disks at \d\d:\d\d:/);
  assert.ok(!/no-such-box-e2e: not found/.test(failed.slice(failed.indexOf("Live state"))), "no guess when the reader failed");
  ok("a failed Tailscale read says unknown, never a guess");

  writeFileSync(join(out, "result.json"), JSON.stringify({ ok: true, passed: results }, null, 2));
  console.log(`ALL PASS (${results.length})`);
} catch (e) {
  writeFileSync(join(out, "result.json"), JSON.stringify({ ok: false, passed: results, error: String(e?.stack ?? e) }, null, 2));
  console.error(e);
  process.exitCode = 1;
} finally {
  await browser?.close();
  await stop();
}
