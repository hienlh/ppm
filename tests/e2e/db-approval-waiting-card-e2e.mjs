// Scratch-server E2E (ppm/548): a chat's `db_execute` change, asked while NO screen shows that chat, waits as a card in
// Waiting on you instead of being refused. The card shows the environment, chat, connection, database, reason, the exact
// SQL (highlighted) and expected rows; it is answered right there with PPM's password, which the server checks; a chat
// screen opened meanwhile shows the same request, never a second one; and one answer settles it for both.
// The chat runs on the fake Claude CLI of ai-messaging-e2e (`CALL <server> <tool> <json>` lines make real MCP calls with
// PPM's own token; `HOLD <s>` gives the test time to close the chat's socket before the call is made).
//   A. desktop, light: wrong password refused, right password runs the change; a chat screen opened meanwhile has the one card
//   B. desktop, dark:  Decline refuses the change
//   C. phone 390px, light: approve; D. phone 390px, dark: decline. No sideways scroll on a phone.
// Usage: PORT=<odd> PLAYWRIGHT_MODULE=<index.mjs> CHROME=<chrome> PPM_RS_BINARY=<ppm-server> PPM_RS_WEB=<dist/web> \
//        node tests/e2e/db-approval-waiting-card-e2e.mjs <out dir>
// Needs Node 22.5+ (node:sqlite, global WebSocket) and python3 for the fake CLI. The scratch home is the out dir.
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
const fixture = readFileSync(join(dirname(fileURLToPath(import.meta.url)), "fixtures", "ai-messaging-fake-claude.py"), "utf8");
assert.ok(fixture.includes("timeout=60"), "the fixture's call timeout is where this test expects it");
const fake = join(cli, "fake-claude.py");
writeFileSync(fake, fixture.replace("timeout=60", "timeout=600"));
chmodSync(fake, 0o755);
const executable = join(bin, "ppm-server");
copyFileSync(need("PPM_RS_BINARY"), executable);
chmodSync(executable, 0o755);
symlinkSync(need("PPM_RS_WEB"), join(bin, "web"), "dir");
const scratchDb = join(alphaDir, "payroll.db");
const readRows = () => { const c = new DatabaseSync(scratchDb, { readOnly: true }); try { return c.prepare("SELECT run_id, status FROM payroll_runs ORDER BY run_id").all().map((r) => `${r.run_id}:${r.status}`).join(","); } finally { c.close(); } };
const resetRows = () => { const c = new DatabaseSync(scratchDb); try { c.exec("DELETE FROM payroll_runs; INSERT INTO payroll_runs VALUES(1,'draft'),(2,'draft'),(3,'draft')"); } finally { c.close(); } };
{
  const c = new DatabaseSync(scratchDb);
  c.exec("CREATE TABLE payroll_runs(run_id INTEGER PRIMARY KEY, status TEXT)");
  c.close();
  resetRows();
}

const env = { HOME: home, PPM_RS_HOME: rsHome, PPM_RS_PORT: String(port), PPM_RS_CLAUDE_CLI: fake, RUST_MIN_STACK: process.env.RUST_MIN_STACK ?? "16777216", SHELL: "/bin/bash", LANG: "C.UTF-8", PATH: "/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin" };
const serverLog = openSync(join(out, "server.log"), "a");
const server = spawn(executable, [], { cwd: out, env, stdio: ["ignore", serverLog, serverLog] });
console.log(`Scratch server PID: ${server.pid}`);
process.on("exit", () => { try { process.kill(server.pid, "SIGTERM"); } catch { /* gone */ } });
const base = "http://127.0.0.1:" + port;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const waitFor = async (what, fn, ms = 45000) => {
  for (const until = Date.now() + ms; Date.now() < until;) { const v = await fn(); if (v) return v; await sleep(200); }
  assert.fail("Timed out: " + what);
};
let browser;
const errors = [];
try {
  await waitFor("the server starts", () => fetch(base + "/api/health").then((r) => r.ok, () => false), 30000);
  const token = (() => { const c = new DatabaseSync(join(rsHome, "ppm-rs.db"), { readOnly: true }); try { return c.prepare("SELECT token FROM auth").get().token; } finally { c.close(); } })();
  const call = async (method, path, body) => {
    const r = await fetch(base + path, { method, headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" }, body: body ? JSON.stringify(body) : undefined });
    return [r.status, await r.json().catch(() => null)];
  };
  const jsonl = (name) => existsSync(join(cli, name)) ? readFileSync(join(cli, name), "utf8").trim().split("\n").filter(Boolean).map((l) => JSON.parse(l)) : [];
  const dbCalls = () => jsonl("calls.jsonl").filter((c) => c.tool === "db_execute");
  assert.equal((await call("POST", "/api/projects", { path: alphaDir, name: "alpha" }))[0], 201);
  for (const intro of (await call("GET", "/api/feature-intros"))[1]?.data?.pending ?? []) await call("POST", "/api/feature-intros/" + encodeURIComponent(intro.id) + "/answer", { answer: "off" });
  const [connStatus] = await call("POST", "/api/db/connections", { name: "payroll_main", type: "sqlite", connectionConfig: { path: scratchDb }, groupName: "Prod", color: "#e5484d", aiAccess: true, readonly: false });
  assert.ok(connStatus < 300, "the scratch connection is saved: " + connStatus);
  const chat = (await call("POST", "/api/project/alpha/chat/sessions", { providerId: "claude", title: "Fix payroll run" }))[1].data.id;

  const SQL = "UPDATE payroll_runs\n  SET status = 'paid'\nWHERE run_id IN (1, 2); -- <b>two</b> rows";
  const REASON = "Mark the two reviewed runs as paid";
  // Asks for the change from the chat with NO socket open on it: the socket that starts the turn is closed before the call.
  const askWithNoScreen = async () => {
    const before = dbCalls().length;
    const ws = new WebSocket(`ws://127.0.0.1:${port}/ws/project/alpha/chat/${chat}?providerId=claude&token=${encodeURIComponent(token)}`);
    const frames = [];
    ws.onmessage = (e) => frames.push(JSON.parse(String(e.data)));
    await waitFor("the chat socket greets", () => frames.some((f) => f.type === "session_state"));
    const content = `HOLD 6\nCALL ppm-db db_execute ${JSON.stringify({ connection: "payroll_main", sql: SQL, reason: REASON, expected_rows: 2 })}`;
    ws.send(JSON.stringify({ type: "message", content, clientMessageId: crypto.randomUUID(), permissionMode: "bypassPermissions" }));
    await sleep(1500);
    ws.close();
    const card = await waitFor("the change waits as a card in Waiting on you", async () => {
      const cards = (await call("GET", "/api/assistant/cards/open"))[1];
      return (cards?.data?.cards ?? cards?.cards ?? []).find((c) => c.payload?.answerInPpm === "db_execute" && c.status === "open");
    }, 60000);
    assert.equal(dbCalls().length, before, "the call is held for the user, not refused");
    const requestId = card.payload.requestId;
    assert.ok(requestId, "the card names its request");
    assert.ok(!JSON.stringify(card).includes("payroll_runs"), "the SQL is not kept in the card store");
    const [live, body] = await call("GET", `/api/db/ai-approvals/${requestId}`);
    assert.equal(live, 200);
    assert.equal(body.data.input.sql, SQL, "the server holds the exact SQL");
    return { card, requestId, before };
  };
  const ended = async (before) => (await waitFor("the call returns", () => dbCalls().length > before ? dbCalls()[before] : null, 60000)).result;

  browser = await chromium.launch({ executablePath: need("CHROME"), headless: true });
  const shoot = async (pg, name) => pg.screenshot({ path: join(out, name + ".png") });
  const openWaiting = async (ctx, device) => {
    const pg = await ctx.newPage();
    pg.on("pageerror", (e) => errors.push(`${device}: ${e}`));
    await pg.goto(base + "/waiting");
    const win = pg.locator("[data-waiting-window]:visible");
    await win.waitFor({ timeout: 45000 });
    await waitFor("the waiting row", async () => (await win.locator("[data-waiting-item]").count()) === 1);
    if (await win.locator("[data-waiting-detail]").count() === 0 || !(await win.locator("[data-waiting-detail]").isVisible().catch(() => false))) await win.locator("[data-waiting-item]").first().click();
    const detail = win.locator("[data-waiting-detail]");
    await detail.waitFor({ timeout: 20000 });
    await detail.locator("[data-sql-code]").waitFor({ timeout: 20000 });
    return { pg, win, detail };
  };
  const checkCard = async (pg, detail, device) => {
    const text = await detail.innerText();
    for (const part of ["Fix payroll run", "alpha", "payroll_main", REASON, "exactly 2 rows"]) assert.ok(text.includes(part), `${device}: the card shows "${part}"`);
    assert.equal((await detail.locator("[data-db-environment]").textContent()).trim(), "PROD", `${device}: the environment`);
    assert.equal(await detail.locator("[data-sql-code]").evaluate((el) => el.textContent), SQL, `${device}: the SQL on screen is the SQL that runs`);
    const colours = await detail.locator("[data-sql-code] span").evaluateAll((els) => new Set(els.map((e) => e.style.color).filter(Boolean)).size);
    assert.ok(colours > 1, `${device}: the SQL is highlighted (${colours} colours)`);
    assert.equal(await detail.locator("[data-sql-code] b").count(), 0, `${device}: markup in the SQL is text`);
    assert.ok(await pg.evaluate(() => document.documentElement.scrollWidth <= document.documentElement.clientWidth + 1), `${device}: no sideways scroll`);
  };
  const newCtx = (width, height, colorScheme) => browser.newContext({ viewport: { width, height }, colorScheme, serviceWorkers: "block" }).then(async (ctx) => {
    await ctx.addInitScript(({ t }) => {
      localStorage.setItem("ppm-auth-token", t);
      localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", completed: [], skipped: [] }));
    }, { t: token });
    return ctx;
  });
  const gone = async (win) => waitFor("the card leaves Waiting on you", async () => (await win.locator("[data-waiting-item]").count()) === 0);

  const runs = [
    { name: "A-desktop-light", w: 1440, h: 900, scheme: "light", answer: "approve" },
    { name: "B-desktop-dark", w: 1440, h: 900, scheme: "dark", answer: "decline" },
    { name: "C-phone-light", w: 390, h: 844, scheme: "light", answer: "approve" },
    { name: "D-phone-dark", w: 390, h: 844, scheme: "dark", answer: "decline" },
  ];
  for (const run of runs) {
    resetRows();
    const { requestId, before } = await askWithNoScreen();
    const ctx = await newCtx(run.w, run.h, run.scheme);
    const { pg, win, detail } = await openWaiting(ctx, run.name);
    await checkCard(pg, detail, run.name);
    await shoot(pg, `${run.name}-waiting-card`);

    {
      // A chat screen opens meanwhile: the same request, once, in the chat; answering on either settles both.
      // Its own browser context: this one has the Waiting window floating over the page.
      const chatCtx = await newCtx(run.w, run.h, run.scheme);
      const chatPage = await chatCtx.newPage();
      chatPage.on("pageerror", (e) => errors.push(`${run.name} chat: ${e}`));
      await chatPage.goto(`${base}/project/alpha/chat/claude/${chat}`);
      const inChat = chatPage.locator("[data-db-execute-approval]");
      await inChat.first().waitFor({ timeout: 45000 });
      assert.equal(await inChat.count(), 1, "the chat shows the one request, not a second");
      assert.equal(await inChat.locator("[data-sql-code]").evaluate((el) => el.textContent), SQL, "the chat's SQL is the same exact text");
      assert.equal((await inChat.locator("[data-db-environment]").textContent()).trim(), "PROD", "the chat's card says the environment too");
      assert.ok(await inChat.locator("[data-sql-code] span").evaluateAll((els) => new Set(els.map((e) => e.style.color).filter(Boolean)).size > 1), "the chat's SQL is highlighted");
      assert.ok(await chatPage.evaluate(() => document.documentElement.scrollWidth <= document.documentElement.clientWidth + 1), `${run.name}: no sideways scroll in the chat`);
      await inChat.first().scrollIntoViewIfNeeded();
      await inChat.first().screenshot({ path: join(out, `${run.name}-chat-card.png`) });
      assert.equal(await win.locator("[data-waiting-item]").count(), 1, "still one card in Waiting on you");
      await chatCtx.close();
    }

    if (run.answer === "approve") {
      const password = detail.locator("[data-db-approval-password]");
      const run1 = detail.locator('[data-waiting-act="approve"]');
      assert.ok(await run1.isDisabled(), "Run once waits for the password");
      await password.fill("not the password");
      await run1.click();
      await detail.getByRole("alert").waitFor({ timeout: 15000 });
      assert.match(await detail.getByRole("alert").innerText(), /wrong/i, "a wrong password is said in words");
      assert.equal(dbCalls().length, before, "a wrong password runs nothing");
      assert.equal(readRows(), "1:draft,2:draft,3:draft");
      await shoot(pg, `${run.name}-wrong-password`);
      await password.fill(token);
      await run1.click();
      await gone(win);
      const result = await ended(before);
      assert.ok(!result.isError, "the call ran: " + JSON.stringify(result).slice(0, 300));
      assert.equal(readRows(), "1:paid,2:paid,3:draft", "the change ran, exactly as shown");
    } else {
      await detail.locator('[data-waiting-act="decline"]').click();
      await gone(win);
      const result = await ended(before);
      assert.ok(result.isError && /declined/.test(JSON.stringify(result)), "the call was refused: " + JSON.stringify(result).slice(0, 300));
      assert.equal(readRows(), "1:draft,2:draft,3:draft", "a decline changes nothing");
    }
    // The card's record says where it was answered.
    {
      const page = (await call("GET", "/api/assistant/cards?limit=50"))[1];
      const cards = page?.data?.cards ?? page?.cards ?? [];
      const mine = cards.find((c) => c.payload?.requestId === requestId);
      assert.ok(mine, `${run.name}: the card is in the card list`);
      assert.equal(mine.answer?.note, "Answered in Waiting on you", `${run.name}: where it was answered`);
      assert.equal(mine.answer?.approved, run.answer === "approve", `${run.name}: what was answered`);
    }
    // One request, one answer: a second press finds nothing waiting.
    const [again] = await call("POST", `/api/db/ai-approvals/${requestId}`, { approved: true, password: token });
    assert.equal(again, 404, "the request takes no second answer");
    console.log(`PASS ${run.name}: ${run.answer}`);
    await ctx.close();
  }
  assert.deepEqual(errors, [], "page errors");
  console.log("ALL PASS");
} finally {
  await browser?.close().catch(() => {});
  try { process.kill(server.pid, "SIGTERM"); } catch { /* gone */ }
}
