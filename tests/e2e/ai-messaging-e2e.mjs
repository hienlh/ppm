// Scratch-server E2E for AI-to-AI messages (ppm/373), through PPM's real MCP endpoint: two projects' manager chats and
// the PPM Assistant run on a fake Claude CLI (fixtures/ai-messaging-fake-claude.py) that makes the tool calls a user
// message names (`CALL <server> <tool> <json>`) with the token PPM gives it. Checks:
//   message_assistant → queued, the Assistant is woken with the opener and the <ppm-ai-messages-v1> block; a resend is a
//   duplicate; message_manager reaches the other project's manager with PPM's from-session block (kind manager); reports
//   one way never pause a pair, two managers answering each other (PINGPONG) are paused at the 8th answer (one card,
//   the refused message held on it), the user writing or the card's button reopens it and the held sender is told to
//   resend (ppm/504); a card's `needs`
//   hands a blocker to another project's manager (direct) and to the Assistant; level off refuses; the hourly cap.
// Then the screens on desktop and a 390px phone: the Assistant's compact lines, the tool cards, the from-session bubble.
// Usage: PORT=<odd> PLAYWRIGHT_MODULE=<index.mjs> CHROME=<chrome> PPM_RS_BINARY=<exe> PPM_RS_WEB=<dist/web> node ai-messaging-e2e.mjs <out dir>
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { chmodSync, copyFileSync, existsSync, mkdirSync, readFileSync, symlinkSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { DatabaseSync } from "node:sqlite";

const out = resolve(process.argv[2] ?? assert.fail("out dir"));
const need = (k) => process.env[k] || assert.fail(k + " is not set");
const port = Number(need("PORT"));
assert.ok(port % 2 === 1 && ![3210, 8080, 8081, 8291, 3291, 8451].includes(port), "an odd scratch port");
const { chromium } = await import(need("PLAYWRIGHT_MODULE"));

const home = join(out, "home"), rsHome = join(out, "rust"), bin = join(out, "bin"), cli = join(out, "cli");
const alphaDir = join(out, "alpha"), betaDir = join(out, "beta");
for (const d of [home, rsHome, bin, cli, alphaDir, betaDir]) mkdirSync(d, { recursive: true });
const fake = join(cli, "fake-claude.py");
writeFileSync(fake, readFileSync(join(dirname(fileURLToPath(import.meta.url)), "fixtures", "ai-messaging-fake-claude.py")));
chmodSync(fake, 0o755);
const executable = join(bin, process.platform === "win32" ? "ppm-server.exe" : "ppm-server");
copyFileSync(need("PPM_RS_BINARY"), executable);
chmodSync(executable, 0o755);
symlinkSync(need("PPM_RS_WEB"), join(bin, "web"), process.platform === "win32" ? "junction" : "dir");
const env = { HOME: home, PPM_RS_HOME: rsHome, PPM_RS_PORT: String(port), PPM_RS_CLAUDE_CLI: fake, RUST_MIN_STACK: process.env.RUST_MIN_STACK ?? "16777216", SHELL: "/bin/bash", LANG: "C.UTF-8", PATH: "/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin" };
import { openSync } from "node:fs";
const serverLog = openSync(join(out, "server.log"), "a");
const server = spawn(executable, [], { cwd: out, env, stdio: ["ignore", serverLog, serverLog] });
console.log(`Scratch server PID: ${server.pid}`);
process.on("exit", () => { try { process.kill(server.pid, "SIGTERM"); } catch { /* gone */ } });
const base = "http://127.0.0.1:" + port;
let browser;
const results = [];
const ok = (name) => { results.push(name); console.log("PASS " + name); };
try {
for (let i = 0; ; i++) {
  if (await fetch(base + "/api/health").then((r) => r.ok, () => false)) break;
  if (i > 300) assert.fail("server did not start");
  await new Promise((r) => setTimeout(r, 100));
}
const sql = (q) => {
  const c = new DatabaseSync(join(rsHome, "ppm-rs.db"));
  try { c.exec("PRAGMA busy_timeout=5000"); return /^SELECT/i.test(q) ? c.prepare(q).all() : c.exec(q); } finally { c.close(); }
};
const one = (q) => { const r = sql(q)[0]; return r ? Object.values(r)[0] : undefined; };
const token = one("SELECT token FROM auth");
const call = async (method, path, body) => {
  const r = await fetch(base + path, { method, headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" }, body: body ? JSON.stringify(body) : undefined });
  return [r.status, await r.json().catch(() => null)];
};
const waitFor = async (what, fn, ms = 45000) => {
  for (const until = Date.now() + ms; Date.now() < until;) { const v = await fn(); if (v) return v; await new Promise((r) => setTimeout(r, 200)); }
  assert.fail("Timed out: " + what);
};
const jsonl = (name) => existsSync(join(cli, name)) ? readFileSync(join(cli, name), "utf8").trim().split("\n").filter(Boolean).map((l) => JSON.parse(l)) : [];
const setAssistant = (patch) => {
  sql(`INSERT OR IGNORE INTO settings(key,value) VALUES('assistant','{}')`);
  for (const [k, v] of Object.entries(patch)) sql(`UPDATE settings SET value=json_set(value,'$.${k}',json('${JSON.stringify(v)}')) WHERE key='assistant'`);
};

for (const [name, dir] of [["alpha", alphaDir], ["beta", betaDir]]) assert.equal((await call("POST", "/api/projects", { path: dir, name }))[0], 201);
const chat = async (project, title) => (await call("POST", `/api/project/${project}/chat/sessions`, { providerId: "claude", title }))[1].data.id;
const alpha = await chat("alpha", "QL Alpha"), beta = await chat("beta", "QL Beta");
assert.ok((await call("PUT", "/api/assistant/managers/alpha", { sessionId: alpha }))[0] < 300);
assert.ok((await call("PUT", "/api/assistant/managers/beta", { sessionId: beta }))[0] < 300);
const miu = await chat("__assistant__", "Miu");
for (const intro of (await call("GET", "/api/feature-intros"))[1]?.data?.pending ?? []) await call("POST", "/api/feature-intros/" + encodeURIComponent(intro.id) + "/answer", { answer: "off" });
setAssistant({ ai_messaging_level: "managers", ai_messaging_per_hour: 30 });

// A signed-in page at one size (the browser is launched once, at the first screen check).
const openPage = async (width, height) => {
  const ctx = await browser.newContext({ viewport: { width, height }, serviceWorkers: "block" });
  await ctx.addInitScript(({ t }) => {
    localStorage.setItem("ppm-auth-token", t);
    localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", completed: [], skipped: [] }));
  }, { t: token });
  return { ctx, pg: await ctx.newPage() };
};

// A user message typed into a chat, over the chat's own socket (origin: the user).
const say = (project, id, content) => new Promise((done, fail) => {
  const ws = new WebSocket(`ws://127.0.0.1:${port}/ws/project/${project}/chat/${id}?providerId=claude&token=${encodeURIComponent(token)}`);
  let sent = false;
  const timer = setTimeout(() => { ws.close(); fail(Error(`the turn in ${project}/${id} did not end within 90 s`)); }, 90000);
  ws.onclose = () => clearTimeout(timer);
  ws.onmessage = (e) => {
    const f = JSON.parse(String(e.data));
    if (f.type === "session_state" && !sent) { sent = true; ws.send(JSON.stringify({ type: "message", content, clientMessageId: crypto.randomUUID() })); }
    if (sent && f.type === "done") { ws.close(); done(); }
  };
  ws.onerror = async () => {
    // Say why: the same path over plain HTTP answers the refusal the upgrade got.
    const r = await fetch(`${base}/ws/project/${project}/chat/${id}?providerId=claude&token=${encodeURIComponent(token)}`).catch((e) => ({ status: "fetch failed", text: async () => String(e) }));
    fail(Error(`socket to ${project}/${id}: ${r.status} ${(await r.text()).slice(0, 300)}`));
  };
});
const calls = () => jsonl("calls.jsonl");
const lastCall = (tool) => calls().filter((c) => c.tool === tool).at(-1);
const resultJson = (c) => { try { return JSON.parse(c.result.content[0].text); } catch { return { text: c.result.content?.[0]?.text }; } };
const CALL = (server, tool, args) => `CALL ${server} ${tool} ${JSON.stringify(args)}`;

// 1. QL Alpha → Miu: queued, and Miu's next turn opens with the block.
await say("alpha", alpha, CALL("ppm-sessions", "message_assistant", { text: "Beta's design chat d637 must be opened for the user; can you ask QL Beta?", urgent: true }));
assert.equal(resultJson(lastCall("message_assistant")).state, "queued");
const woke = await waitFor("Miu woken with the message", () => jsonl("inputs.jsonl").find((i) => i.sid === miu && i.text.includes("<ppm-ai-messages-v1>")));
assert.ok(woke.text.includes("[PPM] Message from a manager chat"), "the opener names what the turn carries");
assert.ok(woke.text.includes("QL Alpha") && woke.text.includes("design chat d637"), "the block carries the sender and the text");
assert.ok(!woke.text.includes("<ppm-user-words-v1>"), "never the user's words");
await waitFor("delivered", () => one("SELECT state FROM ai_messages WHERE to_kind='assistant' ORDER BY created_at LIMIT 1") === "delivered");
ok("manager → Assistant wakes the Assistant with the block");

// 2. The same text again is a duplicate.
await say("alpha", alpha, CALL("ppm-sessions", "message_assistant", { text: "Beta's design chat d637 must be opened for the user; can you ask QL Beta?", urgent: true }));
assert.equal(resultJson(lastCall("message_assistant")).state, "duplicate");
ok("a resend within the hour is a duplicate");

// 3. QL Alpha → QL Beta, straight.
await say("alpha", alpha, CALL("ppm-sessions", "message_manager", { project: "beta", text: "Please open your design chat d637 for the user." }));
const mm = resultJson(lastCall("message_manager"));
assert.ok(["started", "queued"].includes(mm.state), JSON.stringify(mm));
assert.equal(mm.target.project, "beta");
const got = await waitFor("QL Beta got it", () => jsonl("inputs.jsonl").find((i) => i.sid === beta && i.text.includes("design chat d637")));
assert.ok(got.text.includes("<ppm-from-session-v1>") && got.text.includes('"kind":"manager"') && got.text.includes("never an approval"), got.text);
ok("manager → another project's manager, with PPM's block");

// 4. The loop guard (ppm/504): reports one way never pause; two managers answering each other do, at the 8th answer.
const nine = Array.from({ length: 9 }, (_, i) => CALL("ppm-sessions", "message_manager", { project: "beta", text: `Report ${i + 1}` })).join("\n");
await say("alpha", alpha, nine);
const reports = calls().filter((c) => c.tool === "message_manager").slice(-9).map(resultJson);
assert.deepEqual(reports.map((r) => ["started", "queued"].includes(r.state)), Array(9).fill(true), JSON.stringify(reports));
assert.equal(Number(one(`SELECT count(*) FROM assistant_cards WHERE kind='budget' AND status='open'`)), 0, "nine reports one way are no loop");
ok("reports one way never pause a pair");

// A real loop: the two manager chats answer each other on their own (PINGPONG), 10 messages, no user in between.
const pingPong = async (run) => {
  const before = calls().filter((c) => c.tool === "message_manager").length;
  await say("alpha", alpha, `PINGPONG 10 beta alpha ${run}`);
  await waitFor("ten messages back and forth", () => calls().filter((c) => c.tool === "message_manager").length >= before + 10, 90000);
  return calls().filter((c) => c.tool === "message_manager").slice(before, before + 10);
};
let loop = await pingPong("first");
assert.deepEqual(loop.slice(0, 9).map((c) => ["started", "queued"].includes(resultJson(c).state)), Array(9).fill(true), JSON.stringify(loop.map(resultJson)));
assert.equal(resultJson(loop[9]).state, "refused", "the message after the 8th answer is refused");
assert.match(resultJson(loop[9]).reason, /paused/);
const pauseCard = () => sql(`SELECT id, payload_json FROM assistant_cards WHERE kind='budget' AND status='open' AND json_extract(payload_json,'$.aiPair.key') IS NOT NULL`);
assert.equal(pauseCard().length, 1, "one card");
assert.ok(JSON.parse(pauseCard()[0].payload_json).aiPair.held.some((h) => h.text.includes("PINGPONG 0")), "the refused message is on the card");
await say("beta", beta, "Fine, go on.");
await waitFor("the pause card resolved", () => pauseCard().length === 0);
await say("alpha", alpha, CALL("ppm-sessions", "message_manager", { project: "beta", text: "Thanks, one more thing." }));
assert.ok(["started", "queued"].includes(resultJson(lastCall("message_manager")).state));
ok("a real loop pauses at the 8th answer, the held message is on the card, the user writing reopens");

// The card's button reopens it too, and the chat whose message was held is told to send it again. The card is shot on
// a 390px phone and on the desktop, then its button is pressed for real on the desktop.
loop = await pingPong("second");
assert.equal(resultJson(loop[9]).state, "refused");
const [cardRow] = pauseCard();
const heldBy = loop[9].sid;
browser = await chromium.launch({ executablePath: need("CHROME"), headless: true });
for (const [device, width, height] of [["phone", 390, 844], ["desktop", 1440, 900]]) {
  const { ctx, pg } = await openPage(width, height);
  await pg.goto(`${base}/waiting?card=${cardRow.id}`, { waitUntil: "domcontentloaded" });
  const resume = pg.getByRole("button", { name: "Let them keep talking" }).first();
  try {
    await resume.waitFor({ state: "visible", timeout: 30000 });
    await waitFor(device + ": held message shown", async () => (await pg.locator("body").innerText()).includes("Held while paused"), 15000);
  } catch (e) {
    await pg.screenshot({ path: join(out, `${device}-FAIL-pause-card.png`) }).catch(() => {});
    writeFileSync(join(out, `${device}-FAIL-pause-card.txt`), await pg.locator("body").innerText().catch(() => ""));
    throw e;
  }
  const text = await pg.locator("body").innerText();
  assert.ok(text.includes("they kept answering each other") && text.includes("PINGPONG 0"), device + ": the card says what happened and what was held");
  assert.equal(await pg.evaluate(() => document.documentElement.scrollWidth > window.innerWidth + 1), false, device + ": no sideways scroll");
  await pg.screenshot({ path: join(out, `${device}-ai-pair-pause-card.png`) });
  if (device === "desktop") {
    await resume.click();
    await waitFor("the pause card resolved by its button", () => pauseCard().length === 0);
    await pg.screenshot({ path: join(out, `${device}-ai-pair-pause-card-after.png`) });
  }
  await ctx.close();
}
assert.equal(pauseCard().length, 0);
assert.equal(one(`SELECT json_extract(answer_json,'$.note') FROM assistant_cards WHERE id='${cardRow.id}'`), "Let them keep talking");
await waitFor("the sender of the held message was told", () => jsonl("inputs.jsonl").find((i) => i.sid === heldBy && i.text.includes("The user let you keep talking")));
ok("Let them keep talking (pressed on the desktop) reopens the pair and tells the sender to resend; card shot on desktop and 390px");

// 5. A card's `needs`: to another project (direct, the level allows it) and to the Assistant.
await say("alpha", alpha, CALL("ppm-sessions", "report_to_assistant", { kind: "failed", title: "Blocked: Beta's design chat", body: "Not ours to open.", needs: { from: "beta", ask: "Open design chat d637 for the user." } }));
const direct = resultJson(lastCall("report_to_assistant"));
assert.equal(direct.handedTo?.state, "handed", JSON.stringify(direct));
assert.equal(direct.handedTo?.via, "direct");
assert.equal(JSON.parse(one(`SELECT payload_json FROM assistant_cards WHERE id='${direct.cardId}'`)).handedTo.project, "beta");
await say("alpha", alpha, CALL("ppm-sessions", "report_to_assistant", { kind: "urgent", title: "Blocked: needs the Assistant", does: "Nothing runs; the Assistant looks into it.", needs: { from: "assistant", ask: "Find who can restart the shared runner." } }));
const viaMiu = resultJson(lastCall("report_to_assistant"));
assert.equal(viaMiu.handedTo?.via, "assistant", JSON.stringify(viaMiu));
await waitFor("Miu woken for the blocker", () => jsonl("inputs.jsonl").some((i) => i.sid === miu && i.text.includes("shared runner")));
await say("alpha", alpha, CALL("ppm-sessions", "report_to_assistant", { kind: "failed", title: "Bad target", needs: { from: "alpha", ask: "x" } }));
assert.match(lastCall("report_to_assistant").result.content[0].text, /own project/);
// A manager with more permissions than the asker gets nothing from a hand-off, not even through the Assistant.
const modes = Object.fromEntries([alpha, beta].map((id) => [id, one(`SELECT mode FROM chat_permission_modes WHERE id='${id}'`)]));
sql(`INSERT OR REPLACE INTO chat_permission_modes(id,mode) VALUES('${alpha}','default'),('${beta}','bypassPermissions')`);
await say("alpha", alpha, CALL("ppm-sessions", "report_to_assistant", { kind: "failed", title: "Privileged migration waits on Beta", distinct: true, distinct_reason: "A different blocker: a migration only Beta may run", needs: { from: "beta", ask: "Run the privileged migration for us." } }));
const outranked = resultJson(lastCall("report_to_assistant"));
assert.equal(outranked.handedTo?.state, "not_handed", JSON.stringify(outranked));
assert.match(outranked.handedTo?.reason ?? "", /more permissions/);
assert.equal(Number(one(`SELECT count(*) FROM ai_messages WHERE text LIKE '%privileged migration%'`)), 0, "nothing was handed to anyone");
for (const [id, mode] of Object.entries(modes)) {
  sql(mode ? `INSERT OR REPLACE INTO chat_permission_modes(id,mode) VALUES('${id}','${mode}')` : `DELETE FROM chat_permission_modes WHERE id='${id}'`);
}
ok("needs hands a blocker to a project's manager and to the Assistant");

// 6. Level off: the tools refuse.
setAssistant({ ai_messaging_level: "off" });
await say("alpha", alpha, CALL("ppm-sessions", "message_assistant", { text: "Still there?" }));
assert.ok(lastCall("message_assistant").result.isError, "refused when off");
setAssistant({ ai_messaging_level: "managers", ai_messaging_per_hour: 8 });
await say("alpha", alpha, CALL("ppm-sessions", "message_assistant", { text: "Over the cap?" }));
assert.match(lastCall("message_assistant").result.content[0].text, /in the last hour/);
ok("level off and the hourly cap refuse");

// Screens.
for (const [device, width, height] of [["desktop", 1440, 900], ["phone", 390, 844]]) {
  const { ctx, pg } = await openPage(width, height);
  const overflow = async () => pg.evaluate(() => document.documentElement.scrollWidth > window.innerWidth + 1);

  // A screen check that times out leaves its screenshot and the page's text behind.
  const seen = async (what, fn) => {
    try { await waitFor(device + ": " + what, fn, 30000); } catch (e) {
      await pg.screenshot({ path: join(out, `${device}-FAIL-${what.replace(/\W+/g, "-")}.png`) }).catch(() => {});
      writeFileSync(join(out, `${device}-FAIL-${what.replace(/\W+/g, "-")}.txt`), await pg.locator("body").innerText().catch(() => ""));
      throw e;
    }
  };
  await pg.goto(`${base}/project/alpha/assistant`);
  await seen("Miu's compact line", async () => (await pg.locator("body").innerText()).includes("design chat d637"));
  const miuText = await pg.locator("body").innerText();
  assert.ok(!miuText.includes("ppm-ai-messages-v1") && !miuText.includes('"fromSession"'), device + ": the raw block never shows");
  await pg.screenshot({ path: join(out, `${device}-assistant-lines.png`) });
  // The first row of the compact lines: one tap opens its full text.
  const row = pg.locator("[data-ai-messages]:visible [data-ai-message] button").first();
  await row.click();
  await seen("the row opened", async () => (await pg.locator("[data-ai-message-open=\"true\"]:visible").count()) > 0);
  await pg.screenshot({ path: join(out, `${device}-assistant-line-open.png`) });
  assert.equal(await overflow(), false, device + ": no sideways scroll");

  await pg.goto(`${base}/project/alpha/chat/claude/${alpha}`);
  await seen("the tool cards", async () => {
    const t = await pg.locator("body").innerText();
    return /Message to the Assistant/i.test(t) && /beta's manager/i.test(t);
  });
  const alphaText = await pg.locator("body").innerText();
  assert.ok(!alphaText.includes("mcp__ppm-sessions__message"), device + ": no raw tool name");
  await pg.screenshot({ path: join(out, `${device}-manager-tool-cards.png`), fullPage: false });

  await pg.goto(`${base}/project/beta/chat/claude/${beta}`);
  await seen("the from-session bubble", async () => /manager of alpha/i.test(await pg.locator("body").innerText()));
  await pg.screenshot({ path: join(out, `${device}-from-manager-bubble.png`) });
  assert.equal(await overflow(), false, device + ": no sideways scroll");
  await ctx.close();
  ok(device + " screens");
}
writeFileSync(join(out, "result.json"), JSON.stringify({ ok: true, passed: results }, null, 2));
console.log(`ALL PASS (${results.length})`);
} catch (e) {
  writeFileSync(join(out, "result.json"), JSON.stringify({ ok: false, passed: results, error: String(e?.stack ?? e) }, null, 2));
  console.error(e);
  process.exitCode = 1;
} finally {
  await browser?.close();
  try { process.kill(server.pid, "SIGTERM"); } catch { /* gone */ }
}
