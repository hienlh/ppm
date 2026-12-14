// "Open chat" on a manager's card, `open_for_user`, and Read on a card's file (ppm/247, ppm/249) end to end, in a real
// browser against a scratch ppm-rs server. The manager is a real Claude CLI driven by the scripted fake Anthropic API:
// a `VAULTTOOL:` line in a message it reads is one call to that ppm-sessions tool.
//   1. desktop: the manager's decision card names the chat it is about, with a 28px "Open chat" that opens it;
//   2. Read on the card's file answers the file itself, relative to its project (`POST /api/card-files/<id>/open`);
//   3. the user replies to the card from this tab, and the manager's `open_for_user` opens the chat here;
//   4. a chat of another project is refused;
//   5. phone (390px): the row fits with a 26px button, Open chat opens the chat, and after a reply from the phone the
//      manager opens a file there, and nothing opens on the desktop tab;
//   6. typing to the manager from the desktop tab (no card) makes the desktop the device again.
//
//   PPM_RS_BINARY=<ppm-server> PPM_RS_WEB=<dist/web> PLAYWRIGHT_MODULE=<playwright-core>/index.mjs CHROME=<chrome> \
//   CLAUDE_CLI=<claude> PORT=<free odd port> node tests/e2e/card-open-chat-e2e.mjs <out dir>
//
// Run it under `env -i` (only what the server needs reaches it); the scratch home is the out dir. Needs Node 22.5+.
import assert from "node:assert/strict";
import { spawn, execFileSync } from "node:child_process";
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

const home = join(out, "home"), rsHome = join(out, "rust"), bin = join(out, "bin");
const alpha = join(out, "alpha"), beta = join(out, "beta");
for (const d of [home, rsHome, bin, join(alpha, "src"), beta]) mkdirSync(d, { recursive: true });
writeFileSync(join(alpha, "README.md"), "# Alpha\n");
writeFileSync(join(alpha, "src", "app.ts"), "export const answer = 42;\n");
writeFileSync(join(beta, "README.md"), "# Beta\n");
for (const dir of [alpha, beta]) {
  const git = (...args) => execFileSync("git", ["-c", "user.email=e2e@example.invalid", "-c", "user.name=e2e", ...args], { cwd: dir, stdio: "pipe" });
  git("init", "-q");
  git("add", ".");
  git("commit", "-q", "-m", "init");
}
copyFileSync(need("PPM_RS_BINARY"), join(bin, "ppm-server"));
chmodSync(join(bin, "ppm-server"), 0o755);
symlinkSync(need("PPM_RS_WEB"), join(bin, "web"));

const children = [];
const stop = () => { for (const c of children) { try { process.kill(c.pid, "SIGTERM"); } catch { /* gone */ } } };
process.on("exit", stop);

// The scripted fake Anthropic API; a side port answers every request it was sent (prompt, tool results, the call).
const fake = spawn("bun", ["-e", `
  const {startBashScriptApi}=await import(${JSON.stringify(join(repo, "tests/e2e/fixtures/bash-script-anthropic-api.ts"))});
  const a=startBashScriptApi();
  const side=Bun.serve({hostname:"127.0.0.1",port:0,fetch:()=>Response.json(a.requests.map((r)=>({prompt:r.prompt??null,results:r.results,call:r.answeredWith??null})))});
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
  if (callAt < 0) return null;
  const answer = all.slice(callAt + 1).flatMap((r) => r.results).at(-1);
  return answer ?? null;
};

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
for (const [name, path] of [["alpha", alpha], ["beta", beta]]) assert.equal((await call("POST", "/api/projects", { path, name }))[0], 201);
// A new feature, off until asked: answered "on" the way the tour's Turn on does; every other one off.
for (const intro of (await call("GET", "/api/feature-intros"))[1]?.data?.pending ?? []) {
  await call("POST", "/api/feature-intros/" + encodeURIComponent(intro.id) + "/answer", { answer: intro.id === "open-for-user-2026-12" ? "on" : "off" });
}
const session = async (project, title) => {
  const [status, body] = await call("POST", `/api/project/${project}/chat/sessions`, { providerId: "claude", title });
  assert.equal(status, 201, JSON.stringify(body));
  return body.data.id;
};
const WORKER = "Fix the login";
const manager = await session("alpha", "Alpha lead");
const worker = await session("alpha", WORKER);
const foreign = await session("beta", "Beta chat");
{
  const [status, body] = await call("PUT", "/api/assistant/managers/alpha", { sessionId: manager });
  assert.ok(status < 300, "manager assigned: " + JSON.stringify(body));
}

const browser = await chromium.launch({ executablePath: need("CHROME"), headless: true });
const seed = (ctx) => ctx.addInitScript((t) => {
  try {
    if (window.top !== window) return;
    localStorage.setItem("ppm-auth-token", t);
    localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", familiarity: null, goal: null, currentStep: null, completed: [], skipped: [], projectName: null, sessionId: null }));
  } catch { /* opaque origin */ }
}, token);
const pages = [];
const pageErrors = [];
const context = async (opts) => {
  const ctx = await browser.newContext({ serviceWorkers: "block", ...opts });
  await seed(ctx);
  const pg = await ctx.newPage();
  pages.push(pg);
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
const shot = (pg, name) => pg.screenshot({ path: join(out, `ppm-247-${name}.png`) });
const openedTab = (pg, text) => pg.locator("[data-tab-item], [data-window-kind]", { hasText: text });
const cardOf = async (title) => waitFor("card " + title, async () =>
  ((await call("GET", "/api/assistant/cards"))[1]?.data?.cards ?? []).find((c) => c.title === title));

/**
 * A message to the manager's own chat over its socket (no tab: it must not make any tab the user's device): the script
 * it carries is what the manager does next. Resolves once the server has taken it.
 */
async function managerTurn(_pg, script) {
  await new Promise((ok, no) => {
    const ws = new WebSocket(`ws://127.0.0.1:${port}/ws/project/alpha/chat/${manager}?providerId=claude&token=${encodeURIComponent(token)}`);
    const timer = setTimeout(() => { ws.close(); no(Error("the manager chat did not take the message")); }, 30000);
    let sent = false;
    ws.onmessage = (e) => {
      const f = JSON.parse(String(e.data));
      if (!sent && f.type === "session_state") {
        sent = true;
        ws.send(JSON.stringify({ type: "message", clientMessageId: "e2e-" + Date.now(), content: script }));
      } else if (sent && (f.type === "message_accepted" || f.type === "turn_started")) {
        clearTimeout(timer);
        ws.close();
        ok();
      } else if (f.type === "error") {
        clearTimeout(timer);
        ws.close();
        no(Error("the manager chat refused the message: " + JSON.stringify(f)));
      }
    };
    ws.onerror = () => { clearTimeout(timer); no(Error("socket")); };
  });
}
/** The user's own words on a waiting decision (the card's "Other"), sent from this very tab. */
async function replyInSet(pg, title, words, tap = false) {
  await pg.goto(`${base}/project/alpha/assistant`);
  const body = pg.locator("[data-assistant-body]:visible").first();
  const set = body.locator("[data-decision-card]", { hasText: title }).first();
  await set.waitFor({ timeout: 30000 });
  const field = set.getByLabel("Your own answer, sent to the manager chat word for word");
  if (tap) await field.tap(); else await field.click();
  await field.fill(words);
  const send = body.getByRole("button", { name: /^Send this/ }).first();
  if (tap) await send.tap(); else await send.click();
}
const tool = (name, input) => `VAULTTOOL: ${JSON.stringify({ name, input })}`;
const parsed = (r) => { try { return JSON.parse(r.text); } catch { return {}; } };

try {
  const page = await context({ viewport: { width: 1440, height: 900 } });

  // 1. The manager files a decision about the worker chat, with a file of the project.
  const DECISION = "Merge the login fix?";
  let since = (await requests()).length;
  await managerTurn(page, tool("report_to_assistant", { kind: "needs_decision", title: DECISION, body: "The fix is ready for review.", does: "Merges the login fix into main now.", chat: worker, files: ["src/app.ts"] }));
  const reported = await waitFor("report filed", () => resultOf("report_to_assistant", since));
  assert.equal(reported.isError, false, reported.text);
  const card = await cardOf(DECISION);
  assert.equal(card.openChat?.sessionId, worker, "the card names the worker chat: " + JSON.stringify(card.openChat));
  assert.equal(card.openChat?.title, WORKER);
  assert.equal(card.openChat?.via, "chat");
  await page.goto(`${base}/project/alpha/assistant`);
  const row = page.locator(`[data-card-working-chat="${worker}"]:visible`).first();
  await row.waitFor({ timeout: 30000 });
  const box = await row.locator("[data-card-open-working-chat]").boundingBox();
  assert.ok(box && box.height <= 28.5, `the button is a 28px text button (got ${box?.height})`);
  await shot(page, "01-desktop-card-open-chat");
  await row.locator("[data-card-open-working-chat]").click();
  await openedTab(page, WORKER).first().waitFor({ timeout: 15000 });
  await shot(page, "02-desktop-chat-opened");
  console.log("PASS 1 desktop: the card names the chat it is about, and Open chat opens it");

  // 2. Read on the card's file: the file itself, in its project.
  const fileId = card.payload?.files?.[0]?.id;
  assert.ok(fileId, "the card carries its file: " + JSON.stringify(card.payload?.files));
  const [openStatus, opened] = await call("POST", `/api/card-files/${fileId}/open`);
  assert.equal(openStatus, 200, JSON.stringify(opened));
  assert.deepEqual(opened.data, { filePath: "src/app.ts", projectName: "alpha" });
  const [, info] = await call("GET", `/api/card-files/${fileId}/info`);
  assert.ok(!JSON.stringify(info).includes("sourcePath"), "/info never names where the file came from");
  assert.equal((await call("POST", `/api/card-files/${"f".repeat(32)}/open`))[0], 404);
  console.log("PASS 2 Read on a card's file opens the file in its project; /info carries no path");

  // 3. The user replies from this tab; the manager opens the chat for them, here.
  since = (await requests()).length;
  await replyInSet(page, DECISION, `mở chat đang phụ trách cái này đi\n${tool("open_for_user", { chat: worker })}`);
  const openedChat = await waitFor("open_for_user answered", () => resultOf("open_for_user", since));
  assert.equal(parsed(openedChat).status, "opened", openedChat.text);
  await openedTab(page, WORKER).first().waitFor({ timeout: 15000 });
  await page.getByText(`The alpha manager opened “${WORKER}”.`).first().waitFor({ timeout: 15000 });
  await shot(page, "03-desktop-open-for-user");
  console.log("PASS 3 desktop: after a reply from this tab, the manager's open_for_user opens the chat here");

  // 4. Another project's chat is refused.
  since = (await requests()).length;
  await managerTurn(page, tool("open_for_user", { chat: foreign }));
  const refused = await waitFor("refusal", () => resultOf("open_for_user", since));
  assert.equal(refused.isError, true, refused.text);
  assert.match(refused.text, /not a chat of alpha/);
  console.log("PASS 4 a chat of another project is refused");

  // 5. Phone: the same row fits, Open chat opens the chat, and a reply from the phone makes it the device.
  const phone = await context({ viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true });
  const DOCS = "Ship the README change?";
  since = (await requests()).length;
  await managerTurn(page, tool("report_to_assistant", { kind: "needs_decision", title: DOCS, body: "Small docs fix.", does: "Merges the docs fix now.", chat: worker }));
  await waitFor("second report filed", () => resultOf("report_to_assistant", since));
  await phone.goto(`${base}/project/alpha/assistant`);
  const phoneCard = phone.locator("[data-assistant-body]:visible").first().locator("[data-decision-card]", { hasText: DOCS }).first();
  await phoneCard.waitFor({ timeout: 30000 });
  const phoneRow = phoneCard.locator(`[data-card-working-chat="${worker}"]`);
  await phoneRow.scrollIntoViewIfNeeded();
  const phoneBox = await phoneRow.locator("[data-card-open-working-chat]").boundingBox();
  assert.ok(phoneBox && phoneBox.height <= 26.5, `26px on a phone (got ${phoneBox?.height})`);
  const rowBox = await phoneRow.boundingBox();
  assert.ok(rowBox && rowBox.x >= 0 && rowBox.x + rowBox.width <= 390, "the row fits the phone's width");
  await shot(phone, "04-phone-card-open-chat");
  await phoneRow.locator("[data-card-open-working-chat]").tap();
  await openedTab(phone, WORKER).first().waitFor({ state: "attached", timeout: 15000 });
  await shot(phone, "05-phone-chat-opened");
  since = (await requests()).length;
  await replyInSet(phone, DOCS, `mở file app.ts cho anh xem\n${tool("open_for_user", { file: "src/app.ts" })}`, true);
  const openedFile = await waitFor("open_for_user (file) answered", () => resultOf("open_for_user", since));
  assert.equal(parsed(openedFile).status, "opened", openedFile.text);
  await phone.getByText("The alpha manager opened src/app.ts.").first().waitFor({ timeout: 15000 });
  await openedTab(phone, "app.ts").first().waitFor({ state: "attached", timeout: 15000 });
  await phone.locator(".view-lines", { hasText: "answer" }).first().waitFor({ timeout: 30000 });
  await shot(phone, "06-phone-open-file");
  assert.equal(await openedTab(page, "app.ts").count(), 0, "the file opened on the phone only");
  console.log("PASS 5 phone 390px: the row fits, Open chat opens it, and open_for_user opens a file on the phone");

  // 6. Typing to the manager from the desktop tab makes the desktop the device again (no card answered).
  await page.goto(`${base}/project/alpha/chat/claude/${manager}`);
  const composer = page.locator('textarea[aria-label="Message"]:visible').first();
  await composer.waitFor({ timeout: 30000 });
  since = (await requests()).length;
  await composer.fill(`open the readme for me\n${tool("open_for_user", { file: "README.md" })}`);
  await composer.press("Enter");
  const typed = await waitFor("open_for_user after typing answered", () => resultOf("open_for_user", since));
  assert.equal(parsed(typed).status, "opened", typed.text);
  await page.getByText("The alpha manager opened README.md.").first().waitFor({ timeout: 15000 });
  assert.equal(await openedTab(phone, "README.md").count(), 0, "the file opened on the desktop only");
  await shot(page, "07-desktop-typed-open-for-user");
  console.log("PASS 6 typing to the manager from a tab makes that tab the device open_for_user opens on");

  const unexpected = pageErrors.filter((e) => !/serviceWorker/.test(e));
  assert.deepEqual(unexpected, [], "page errors");
} catch (e) {
  for (const [i, pg] of pages.entries()) await pg.screenshot({ path: join(out, "failure-" + i + ".png") }).catch(() => {});
  await requests().then((r) => writeFileSync(join(out, "api-requests.json"), JSON.stringify(r, null, 1))).catch(() => {});
  throw e;
} finally {
  await browser.close();
  stop();
}
console.log("PASS card-open-chat e2e");
process.exit(0);
