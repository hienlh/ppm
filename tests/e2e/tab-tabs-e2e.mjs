// End-to-end check of `list_tabs` / `close_tabs` (ppm/64) in a real browser against a scratch ppm-rs server, with the real
// Claude CLI driven by the scripted fake Anthropic API (`TABTOOL: [[name,input],…]`); nothing reaches Anthropic.
//
// The browser shows: a saved file, a file whose save fails (its folder is read-only, so its editor stays unsaved), a chat
// holding an unsent draft, a terminal running `sleep`, and the chat that asks. The AI lists the tabs, then closes all of
// them plus an id that does not exist. Only the saved file may close; every other tab answers why it stayed, the unknown id
// is not found, and a reload finds the same tabs. The cards are photographed on a desktop and on a 390 px phone.
//
//   PPM_RS_BINARY=<ppm-server> PPM_RS_WEB=<dist/web> PLAYWRIGHT_MODULE=<playwright-core>/index.mjs CHROME=<chrome> \
//   CLAUDE_CLI=<claude> PORT=<free odd port> node tests/e2e/tab-tabs-e2e.mjs <out dir>
//
// Run it under `env -i` (only what the server needs reaches it) and inside a scope of its own; the scratch home is the out dir.
// Needs Node 22.5+ (`node:sqlite`, a global `WebSocket`): it does not run in the `ppm-e2e-chromium` image, which has Node 20.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { chmodSync, copyFileSync, mkdirSync, symlinkSync, writeFileSync } from "node:fs";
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
for (const d of [home, rsHome, join(app, "ro"), bin]) mkdirSync(d, { recursive: true });
writeFileSync(join(app, "saved.txt"), "saved\n");
writeFileSync(join(app, "ro", "locked.txt"), "locked\n");
chmodSync(join(app, "ro", "locked.txt"), 0o444);
chmodSync(join(app, "ro"), 0o555);
writeFileSync(join(home, ".bash_profile"), "PS1='$ '\nPROMPT_COMMAND=\nunset HISTFILE\n");
// The server serves the `web/` beside its binary.
copyFileSync(need("PPM_RS_BINARY"), join(bin, "ppm-server"));
chmodSync(join(bin, "ppm-server"), 0o755);
symlinkSync(need("PPM_RS_WEB"), join(bin, "web"));

const children = [];
const stop = () => { for (const c of children) { try { process.kill(c.pid, "SIGTERM"); } catch { /* gone */ } } };
process.on("exit", stop);

// The scripted fake Anthropic API, in bun (the fixture is TypeScript).
const fake = spawn("bun", ["-e", `const {startBashScriptApi}=await import(${JSON.stringify(join(repo, "tests/e2e/fixtures/bash-script-anthropic-api.ts"))});const a=startBashScriptApi();console.log(a.url);`], { stdio: ["ignore", "pipe", "inherit"] });
children.push(fake);
const apiUrl = await new Promise((ok, no) => {
  let buf = "";
  fake.stdout.on("data", (d) => { buf += d; if (buf.includes("\n")) ok(buf.trim().split("\n")[0]); });
  fake.on("exit", () => no(Error("fake API exited")));
});

const env = {
  HOME: home, PPM_RS_HOME: rsHome, PPM_RS_PORT: String(port), SHELL: "/bin/bash", LANG: "C.UTF-8",
  PATH: [dirname(process.execPath), "/usr/bin", "/bin"].join(":"),
  PPM_RS_CLAUDE_CLI: need("CLAUDE_CLI"),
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
// Every new-feature question answered first, or its step covers what the test clicks; the tools are switched on after.
for (const intro of (await call("GET", "/api/feature-intros"))[1]?.data?.pending ?? []) {
  await call("POST", "/api/feature-intros/" + encodeURIComponent(intro.id) + "/answer", { answer: "off" });
}
assert.equal((await call("PUT", "/api/settings/ai", { ppm_tools: { open_file: true, run_in_terminal: true, read_terminal: true, list_tabs: true, close_tabs: true } }))[0], 200);
const session = async (title) => (await call("POST", "/api/project/app/chat/sessions", { providerId: "claude", title }))[1].data.id;
const asker = await session("Asker"), drafty = await session("Drafty");

// What the asking chat streams, read on a socket that is no device (`viewer=0`): the server never asks it for tabs.
const results = [];
let turnsDone = 0;
const listener = new WebSocket(`ws://127.0.0.1:${port}/ws/project/app/chat/${asker}?providerId=claude&viewer=0&token=${encodeURIComponent(token)}`);
listener.onmessage = (e) => {
  const f = JSON.parse(e.data);
  if (f.type === "tool_result") {
    const o = f.output;
    const text = typeof o === "string" ? (() => { try { return JSON.parse(o).map((b) => b.text ?? "").join(""); } catch { return o; } })() : Array.isArray(o) ? o.map((b) => b.text ?? "").join("") : String(o);
    results.push({ text, isError: f.isError === true });
  }
  if (f.type === "done") turnsDone++;
};
await new Promise((r) => { listener.onopen = r; });

const browser = await chromium.launch({ executablePath: need("CHROME"), headless: true });
// Signed in, with the first-run tour already dismissed.
const auth = (ctx) => ctx.addInitScript((t) => {
  try {
    localStorage.setItem("ppm-auth-token", t);
    localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", familiarity: null, goal: null, currentStep: null, completed: [], skipped: [], projectName: null, sessionId: null }));
  } catch { /* opaque origin */ }
}, token);
const desk = await browser.newContext({ viewport: { width: 1440, height: 900 } });
await auth(desk);
const page = await desk.newPage();
page.on("pageerror", (e) => console.log("[page error]", e.message));
// The first-run "domain on Cloudflare?" question covers the page until it is answered.
const answerFirstRun = async (pg) => {
  const no = pg.getByRole("button", { name: "Not yet" });
  for (let i = 0; i < 20; i++) {
    if (await no.isVisible().catch(() => false)) { await no.click(); return; }
    await pg.waitForTimeout(100);
  }
};
const composer = () => page.locator('textarea[aria-label="Message"]:visible');
const shot = (name) => page.screenshot({ path: join(out, name) });

async function turn(message) {
  const before = turnsDone;
  await composer().click();
  await composer().fill(message);
  await composer().press("Enter");
  for (let i = 0; turnsDone === before; i++) {
    if (i > 600) { await shot("timeout.png"); assert.fail("turn did not finish: " + message); }
    await page.waitForTimeout(100);
  }
}

process.on("uncaughtException", async (e) => { console.error(e); await shot("failure.png").catch(() => {}); stop(); process.exit(1); });

// A chat with a draft that was never sent.
await page.goto(`${base}/project/app/chat/claude/${drafty}`);
await composer().waitFor({ timeout: 30000 });
await answerFirstRun(page);
await composer().fill("half-written draft, not sent");
await page.waitForTimeout(2500);

// The asking chat opens two files and a terminal with `sleep` typed.
await page.goto(`${base}/project/app/chat/claude/${asker}`);
await composer().waitFor({ timeout: 30000 });
await turn('TABTOOL: [["open_file",{"path":"saved.txt"}],["open_file",{"path":"ro/locked.txt"}],["run_in_terminal",{"command":"sleep 600"}]]');
assert.equal(results.length, 3, "three tools answered: " + JSON.stringify(results));

// The locked file is edited; its save fails, so its editor stays unsaved.
const ids = async () => page.$$eval("[data-tab-id]", (els) => els.map((e) => e.getAttribute("data-tab-id")));
const tabIdLike = async (re) => (await ids()).find((id) => re.test(id)) ?? assert.fail("no tab like " + re + " in " + (await ids()));
const lockedTab = await tabIdLike(/locked\.txt/);
await page.locator(`[data-tab-id="${lockedTab}"]`).first().click();
await page.locator(".monaco-editor .view-lines:visible").first().click();
await page.keyboard.type("unsaved edit ");
await page.waitForTimeout(2500);

// The terminal (it opened in the dock, beside the chat) runs the typed command.
await page.locator(".xterm:visible").first().click();
await page.keyboard.press("Enter");
await page.waitForTimeout(1500);

// Back to the chat that asks: list, then close everything and an id that does not exist.
const chatTabs = (await ids()).filter((id) => id.startsWith("chat"));
for (const id of chatTabs) {
  await page.locator(`[data-tab-id="${id}"]`).first().click();
  if (page.url().includes(asker)) break;
}
assert.ok(page.url().includes(asker), "the asking chat is shown: " + page.url());
await turn('TABTOOL: [["list_tabs",{}]]');
const listed = JSON.parse(results.at(-1).text);
writeFileSync(join(out, "list_tabs.json"), JSON.stringify(listed, null, 2));
assert.equal(listed.devices.length, 1, "one device");
const tabs = listed.devices[0].tabs;
const byKind = {
  saved: tabs.find((t) => t.path === "saved.txt"),
  locked: tabs.find((t) => t.path === "ro/locked.txt"),
  drafty: tabs.find((t) => t.sessionId === drafty),
  asker: tabs.find((t) => t.sessionId === asker),
  terminal: tabs.find((t) => t.type === "terminal"),
};
for (const [k, v] of Object.entries(byKind)) assert.ok(v, k + " is listed: " + JSON.stringify(tabs));
assert.equal(byKind.asker.thisChat, true);
assert.equal(byKind.asker.active, true);

const stripBefore = await ids();
const everyId = tabs.map((t) => t.id).concat("no-such-tab");
await turn(`TABTOOL: [["close_tabs",{"tabIds":${JSON.stringify(everyId)}}]]`);
const closed = JSON.parse(results.at(-1).text);
writeFileSync(join(out, "close_tabs.json"), JSON.stringify(closed, null, 2));
const outcome = (id) => closed.results.find((r) => r.tabId === id) ?? assert.fail("no result for " + id);
const expectOutcome = (id, want, reason) => {
  const r = outcome(id);
  assert.equal(r.outcome, want, id + ": " + JSON.stringify(r));
  if (reason) assert.equal(r.reason, reason, id);
};
expectOutcome(byKind.saved.id, "closed");
expectOutcome(byKind.locked.id, "skipped", "Its editor has changes that are not saved yet.");
expectOutcome(byKind.drafty.id, "skipped", "It has a draft message that was not sent.");
expectOutcome(byKind.asker.id, "skipped", "It is the chat that asked; only the user closes it.");
expectOutcome(byKind.terminal.id, "skipped", "A command is running in this terminal.");
expectOutcome("no-such-tab", "not_found");

const kept = tabs.map((t) => t.id).filter((id) => outcome(id).outcome !== "closed");
// The tab strip shows the grid's tabs (the dock draws its own); the device's own list covers both.
const keptStrip = kept.filter((id) => stripBefore.includes(id));
assert.deepEqual((await ids()).sort(), [...keptStrip].sort(), "the tab strip after the close");
await page.locator("[data-ppm-tool-summary]").last().scrollIntoViewIfNeeded();
await shot("desktop-cards.png");

// A reload finds the same tabs: the close was saved like a close by hand.
await page.reload();
await composer().waitFor({ timeout: 30000 });
await page.waitForTimeout(1500);
assert.deepEqual((await ids()).sort(), [...keptStrip].sort(), "the tab strip after a reload");
await turn('TABTOOL: [["list_tabs",{}]]');
const relisted = JSON.parse(results.at(-1).text);
writeFileSync(join(out, "list_tabs-after-reload.json"), JSON.stringify(relisted, null, 2));
assert.deepEqual(relisted.devices.flatMap((d) => d.tabs.map((t) => t.id)).sort(), [...kept].sort(), "every kept tab, dock included, after a reload");
await page.locator("[data-ppm-tool-summary]").last().scrollIntoViewIfNeeded();
await shot("desktop-after-reload.png");

// The same cards on a phone.
const phone = await browser.newContext({ viewport: { width: 390, height: 844 }, deviceScaleFactor: 2, isMobile: true, hasTouch: true });
await auth(phone);
const mobile = await phone.newPage();
await mobile.goto(`${base}/project/app/chat/claude/${asker}`);
await mobile.locator('textarea[aria-label="Message"]:visible').waitFor({ timeout: 30000 });
await answerFirstRun(mobile);
await mobile.waitForTimeout(1500);
await mobile.locator("[data-ppm-tool-summary]").last().scrollIntoViewIfNeeded();
await mobile.screenshot({ path: join(out, "phone-cards.png") });
const phoneLines = await mobile.$$eval("[data-ppm-tool-summary]", (els) => els.map((e) => e.textContent));
const deskLines = await page.$$eval("[data-ppm-tool-summary]", (els) => els.map((e) => e.textContent));

console.log(JSON.stringify({
  list: listed.summary,
  close: closed.summary,
  results: closed.results.map((r) => [tabs.find((t) => t.id === r.tabId)?.type ?? r.tabId, r.outcome, r.reason ?? ""]),
  kept,
  afterReload: relisted.summary,
  desktopCardLines: deskLines.slice(-2),
  phoneCardLines: phoneLines.slice(-2),
}, null, 2));
await browser.close();
listener.close();
stop();
console.log("PASS tab-tabs e2e");
process.exit(0);
