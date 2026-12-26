// The cards of the session tools that replace the `ppm` commands a chat's shell can no longer run (ext_list, ext_run,
// ext_install, git_worktree, design_create, session_stop, session_delete), end to end in a real browser against a
// scratch ppm-rs server. The chat is a real Claude CLI driven by the scripted fake Anthropic API: a `VAULTTOOL:` line in
// a message it reads is one call to that ppm-sessions tool, through PPM's real endpoint.
//   1. desktop (1440): each tool's line reads from its input and answer (done), an undeclared extension command fails
//      (error), adding a worktree and creating a design each ask on one card of their own and run once allowed,
//      session_stop opens the chat it stopped, session_delete deletes a chat this chat opened;
//   2. a worktree remove waits on its card (running), the user allows it, and the line says it was removed;
//   3. a tag waits on its card and the user stops the turn: the line ends stopped and no tag is made;
//   4. phone (390): the lines fit the width, an install's card shows its buttons stacked, Deny leaves nothing installed.
//
//   PPM_RS_BINARY=<ppm-server> PPM_RS_WEB=<dist/web> PLAYWRIGHT_MODULE=<playwright-core>/index.mjs CHROME=<chrome> \
//   CLAUDE_CLI=<claude> PORT=<free odd port> node tests/e2e/ppm-tool-cards-e2e.mjs <out dir>
//
// Run it under `env -i` (only what the server needs reaches it); the scratch home is the out dir. Needs Node 22.5+.
import assert from "node:assert/strict";
import { spawn, execFileSync } from "node:child_process";
import { chmodSync, copyFileSync, existsSync, mkdirSync, realpathSync, symlinkSync, writeFileSync } from "node:fs";
import { DatabaseSync } from "node:sqlite";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const outArg = resolve(process.argv[2] ?? assert.fail("out dir"));
mkdirSync(outArg, { recursive: true });
// The real folder (macOS's /var is /private/var): git names worktrees that way, and the remove route compares as written.
const out = realpathSync(outArg);
const need = (k) => process.env[k] || assert.fail(k + " is not set");
const port = Number(need("PORT"));
assert.ok(port % 2 === 1 && ![3210, 8080, 8081, 8291, 3291].includes(port), "an odd scratch port");
const repo = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
const { chromium } = await import(need("PLAYWRIGHT_MODULE"));

const home = join(out, "home"), rsHome = join(out, "rust"), bin = join(out, "bin"), alpha = join(out, "alpha");
for (const d of [home, rsHome, bin, alpha]) mkdirSync(d, { recursive: true });
const git = (...args) => execFileSync("git", ["-c", "user.email=e2e@example.invalid", "-c", "user.name=e2e", "-c", "commit.gpgsign=false", ...args], { cwd: alpha, stdio: "pipe" }).toString().trim();
writeFileSync(join(alpha, "README.md"), "# Alpha\n");
git("init", "-q", "-b", "main");
git("add", ".");
git("commit", "-q", "-m", "init");
copyFileSync(need("PPM_RS_BINARY"), join(bin, "ppm-server"));
chmodSync(join(bin, "ppm-server"), 0o755);
symlinkSync(need("PPM_RS_WEB"), join(bin, "web"));

const children = [];
const stop = () => { for (const c of children) { try { process.kill(c.pid, "SIGTERM"); } catch { /* gone */ } } };
process.on("exit", stop);

const fake = spawn("bun", ["-e", `
  const {startBashScriptApi}=await import(${JSON.stringify(join(repo, "tests/e2e/fixtures/bash-script-anthropic-api.ts"))});
  const a=startBashScriptApi();
  const side=Bun.serve({hostname:"127.0.0.1",port:0,fetch:()=>Response.json(a.requests.map((r)=>({results:r.results,call:r.answeredWith??null})))});
  console.log(a.url+" "+side.url.href);`], { stdio: ["ignore", "pipe", "inherit"] });
children.push(fake);
const [apiUrl, sideUrl] = await new Promise((ok, no) => {
  let buf = "";
  fake.stdout.on("data", (d) => { buf += d; if (buf.includes("\n")) ok(buf.trim().split("\n")[0].split(" ")); });
  fake.on("exit", () => no(Error("fake API exited")));
});
const requests = async () => (await fetch(sideUrl)).json();
/** The result the CLI sent back for the first `tool` call made after `since` requests, once there is one. */
const resultOf = async (tool, since) => {
  const all = await requests();
  const callAt = all.findIndex((r, i) => i >= since && r.call?.name === "mcp__ppm-sessions__" + tool);
  return callAt < 0 ? null : all.slice(callAt + 1).flatMap((r) => r.results).at(-1) ?? null;
};

const env = {
  HOME: home, PPM_RS_HOME: rsHome, PPM_RS_PORT: String(port), SHELL: "/bin/bash", LANG: "C.UTF-8",
  // A debug ppm-server overflows the default 2 MiB worker stack on a chat turn.
  RUST_MIN_STACK: process.env.RUST_MIN_STACK ?? "16777216",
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
// The scratch server's own database, read only, for its token: never a real PPM home.
const token = new DatabaseSync(join(rsHome, "ppm-rs.db"), { readOnly: true }).prepare("SELECT token FROM auth").get().token;
const call = async (method, path, body) => {
  const r = await fetch(base + path, { method, headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" }, body: body ? JSON.stringify(body) : undefined });
  return [r.status, await r.json().catch(() => null)];
};
assert.equal((await call("POST", "/api/projects", { path: alpha, name: "alpha" }))[0], 201);
// The session tools, so the chat can open the helper it later stops and deletes; opening it asks nothing.
for (const intro of (await call("GET", "/api/feature-intros"))[1]?.data?.pending ?? []) {
  await call("POST", "/api/feature-intros/" + encodeURIComponent(intro.id) + "/answer", { answer: intro.id === "session-tools-2026-11" ? "on" : "off" });
}
// The helper chat that session_stop and session_delete act on is opened with create_session, which a fresh install
// leaves off.
assert.ok((await call("PUT", "/api/settings/ai", { ppm_tools: { create_session: true }, session_collab: { askBeforeCreate: false } }))[0] < 300);
const [created, made] = await call("POST", "/api/project/alpha/chat/sessions", { providerId: "claude", title: "Lead" });
assert.equal(created, 201, JSON.stringify(made));
const lead = made.data.id;

const browser = await chromium.launch({ executablePath: need("CHROME"), headless: true });
const pageErrors = [];
const context = async (opts) => {
  const ctx = await browser.newContext({ serviceWorkers: "block", ...opts });
  await ctx.addInitScript((t) => {
    try {
      if (window.top !== window) return;
      localStorage.setItem("ppm-auth-token", t);
      localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", familiarity: null, goal: null, currentStep: null, completed: [], skipped: [], projectName: null, sessionId: null }));
    } catch { /* opaque origin */ }
  }, token);
  const pg = await ctx.newPage();
  pg.on("pageerror", (e) => pageErrors.push(String(e)));
  return pg;
};
const waitFor = async (what, fn, ms = 45000) => {
  for (const until = Date.now() + ms; Date.now() < until;) {
    const v = await fn();
    if (v) return v;
    await new Promise((r) => setTimeout(r, 250));
  }
  assert.fail("timed out: " + what);
};
const shot = (pg, name) => pg.screenshot({ path: join(out, `ppm-tool-cards-${name}.png`) });
/** One message into the chat over its socket; `cancel` sends the Stop button's frame instead. */
const send = (frame) => new Promise((ok, no) => {
  const ws = new WebSocket(`ws://127.0.0.1:${port}/ws/project/alpha/chat/${lead}?providerId=claude&token=${encodeURIComponent(token)}`);
  const timer = setTimeout(() => { ws.close(); no(Error("the chat did not take " + JSON.stringify(frame))); }, 30000);
  let sent = false;
  ws.onmessage = (e) => {
    const f = JSON.parse(String(e.data));
    if (!sent && f.type === "session_state") {
      sent = true;
      ws.send(JSON.stringify(frame));
      if (frame.type === "cancel") { clearTimeout(timer); setTimeout(() => { ws.close(); ok(); }, 500); }
    } else if (sent && (f.type === "message_accepted" || f.type === "turn_started")) {
      clearTimeout(timer); ws.close(); ok();
    } else if (f.type === "error") {
      clearTimeout(timer); ws.close(); no(Error("refused: " + JSON.stringify(f)));
    }
  };
  ws.onerror = () => { clearTimeout(timer); no(Error("socket")); };
});
// Ask mode: in Bypass the gated actions run without a card, as the `ppm` commands they replace did.
const turn = (...lines) => send({ type: "message", clientMessageId: "e2e-" + Date.now(), permissionMode: "default", content: lines.join("\n") });
const tool = (name, input) => `VAULTTOOL: ${JSON.stringify({ name, input })}`;
const parsed = (r) => { try { return JSON.parse(r.text); } catch { return {}; } };
/** The one-line card of the newest call of `name`, once it reaches one of `states`. */
const lineOf = async (pg, name, states) => {
  const row = pg.locator(`[data-ppm-tool-card="mcp__ppm-sessions__${name}"]`).last();
  await waitFor(`${name} ${states}`, async () => states.includes(await row.getAttribute("data-tool-status").catch(() => null)));
  const text = (await row.innerText()).replace(/\s+/g, " ");
  assert.ok(!text.includes("undefined") && !text.includes("mcp__ppm-sessions__"), `${name}: ${text}`);
  return [row, text];
};
// The label and the detail are separate parts of the line: each is checked on its own, and a miss names the line.
const hasParts = (text, ...parts) => assert.ok(parts.every((p) => text.includes(p)), `expected ${JSON.stringify(parts)} in: ${text}`);
const results = [];
const pass = (name, detail = {}) => { results.push({ name, ...detail }); console.log("PASS " + name); };

try {
  const page = await context({ viewport: { width: 1440, height: 900 } });
  await page.goto(`${base}/project/alpha/chat/claude/${lead}`);

  // 1. Direct calls, one failing, and the helper chat this chat opens.
  let since = (await requests()).length;
  await turn(
    tool("ext_list", {}), tool("ext_run", { command: "nobody.declares.this" }), tool("git_worktree", { action: "list" }),
    tool("create_session", { title: "Helper", task: "Say hi." }),
  );
  const opened = await waitFor("create_session answered", () => resultOf("create_session", since));
  const helper = parsed(opened).sessionId;
  assert.ok(helper, "the helper chat was opened: " + opened.text);
  assert.ok((await lineOf(page, "ext_list", ["done"]))[1].includes("Listed extensions"));
  assert.ok((await lineOf(page, "ext_run", ["error"]))[1].includes("Run extension command"));
  assert.ok((await lineOf(page, "git_worktree", ["done"]))[1].includes("Listed worktrees"));
  pass("direct tools read their answers");

  // 1b. Adding a worktree and creating a design change something: outside Bypass each asks on its own card, one card
  //     per call, and runs once allowed.
  await turn(tool("git_worktree", { action: "add", path: "../alpha-wt", new_branch: "wt" }), tool("design_create", { title: "Landing page" }));
  for (const [what, heading] of [
    ["the add card", /The AI wants to change the repository[\s\S]*Add the worktree/],
    ["the design card", /The AI wants to create a design[\s\S]*Landing page/],
  ]) {
    const asked = page.locator('[data-collab-approval="tool_action"]').first();
    await waitFor(what, async () => heading.test(await asked.innerText().catch(() => "")));
    // One card per call: the tool's own, and no other card waiting beside it.
    await waitFor(`${what} alone`, async () => (await page.locator('[data-collab-approval]').count()) === 1);
    await asked.getByRole("button", { name: "Allow once" }).click();
  }
  hasParts((await lineOf(page, "git_worktree", ["done"]))[1], "Added worktree", "alpha-wt · wt");
  assert.ok(existsSync(join(alpha, "..", "alpha-wt", "README.md")), "the worktree was added once allowed");
  assert.ok((await lineOf(page, "design_create", ["done"]))[1].includes("Created design"));
  pass("adding a worktree and creating a design ask once each");

  since = (await requests()).length;
  await turn(tool("session_stop", { session_id: helper }), tool("session_delete", { session_id: helper }));
  const deleted = await waitFor("session_delete answered", () => resultOf("session_delete", since));
  assert.equal(parsed(deleted).outcome, "deleted", deleted.text);
  const [stopRow, stopText] = await lineOf(page, "session_stop", ["done"]);
  assert.ok(/Stopped chat|Chat was not running/.test(stopText), stopText);
  const open = stopRow.locator(`[data-ppm-tool-open-chat="${helper}"]`);
  const box = await open.boundingBox();
  assert.ok(box && box.height <= 28.5, `the open button is no taller than a text button (got ${box?.height})`);
  assert.ok((await lineOf(page, "session_delete", ["done"]))[1].includes("Deleted chat"));
  // There is no GET of one chat (that path falls to the app shell): the helper must be gone from the project's list.
  const [listed, list] = await call("GET", "/api/project/alpha/chat/sessions");
  assert.equal(listed, 200);
  assert.ok(!JSON.stringify(list).includes(helper), "the helper is gone from the chat list");
  // The browser knew the helper only from its creation announcement; the delete announcement takes it out of the sidebar.
  await waitFor("the deleted helper leaves the sidebar", async () => (await page.getByText(/\d+ sub-chats?/).count()) === 0);
  await shot(page, "desktop-direct");
  pass("stop and delete reach the chat this chat opened");

  // 2. A remove waits on its card; the user allows it.
  await turn(tool("git_worktree", { action: "remove", path: "../alpha-wt" }));
  const card = page.locator('[data-collab-approval="tool_action"]').first();
  await card.waitFor({ timeout: 30000 });
  assert.match(await card.innerText(), /The AI wants to change the repository[\s\S]*Remove the worktree/);
  await lineOf(page, "git_worktree", ["running"]);
  await shot(page, "desktop-card-running");
  await card.getByRole("button", { name: "Allow once" }).click();
  hasParts((await lineOf(page, "git_worktree", ["done"]))[1], "Removed worktree", "alpha-wt");
  assert.ok(!existsSync(join(alpha, "..", "alpha-wt")), "removed once allowed");
  pass("a card-gated remove runs after Allow");

  // 3. A tag waits on its card and the turn is stopped: nothing is tagged.
  await turn(tool("git_worktree", { action: "tag", name: "v1" }));
  await page.locator('[data-collab-approval="tool_action"]').first().waitFor({ timeout: 30000 });
  await send({ type: "cancel" });
  await lineOf(page, "git_worktree", ["stopped", "no-result", "error"]);
  assert.equal(git("tag", "-l"), "", "no tag without a yes");
  await shot(page, "desktop-stopped");
  pass("a stopped turn leaves the card's action undone");

  // 4. Phone: the lines fit, the install card stacks its buttons and Deny installs nothing.
  const phone = await context({ viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true });
  await phone.goto(`${base}/project/alpha/chat/claude/${lead}`);
  await lineOf(phone, "design_create", ["done"]);
  const overflow = await phone.evaluate(() => document.documentElement.scrollWidth - window.innerWidth);
  assert.ok(overflow <= 1, `nothing runs off a 390px screen (${overflow}px)`);
  await turn(tool("ext_install", { name: "ppm-ext-hello" }));
  const install = phone.locator('[data-collab-approval="tool_action"]').first();
  await install.waitFor({ timeout: 30000 });
  assert.match(await install.innerText(), /install an extension[\s\S]*ppm-ext-hello/i);
  const [allow, deny] = [install.getByRole("button", { name: "Allow once" }), install.getByRole("button", { name: "Deny" })];
  const [a, d] = [await allow.boundingBox(), await deny.boundingBox()];
  assert.ok(a && d && a.y > d.y, "Allow sits nearest the thumb, below Deny");
  assert.ok(a.height <= 28.5, `phone buttons keep the chip row's height (got ${a.height})`);
  await shot(phone, "phone-card");
  await deny.tap();
  hasParts((await lineOf(phone, "ext_install", ["error"]))[1], "Install extension", "ppm-ext-hello");
  assert.ok(!existsSync(join(rsHome, "extensions", "node_modules", "ppm-ext-hello")), "nothing installed");
  await shot(phone, "phone-lines");
  pass("phone: lines fit, Deny installs nothing");

  assert.deepEqual(pageErrors, [], "no page errors");
  writeFileSync(join(out, "ppm-tool-cards-e2e.json"), JSON.stringify({ ok: true, results }, null, 2));
  console.log("ALL PASS");
} finally {
  await browser.close();
  stop();
}
