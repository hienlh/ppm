// Scratch-server E2E (ppm/444): a chat waiting on one of PPM's own cards (a database change) is not robbed of that card
// by an AI's message or by the user's answer to ANOTHER card. Both wait behind it and are read once the user answers it.
// The chats run on the fake Claude CLI of ai-messaging-e2e (`CALL <server> <tool> <json>` lines make real MCP calls
// with PPM's own token). Real case behind it: QL Nxsys, 23/12/2026, a db_execute card withdrawn two seconds after the
// user pressed OK on an unrelated card, and two more withdrawn by "a message from Session".
//   1. The manager chat W files a decision card, then calls db_execute: the database card shows and holds W's call.
//   2. Another chat S sends W a message: it queues, S is told it waits behind a ppm:db_execute card; the card stays.
//   3. The user presses OK on W's decision card: the OK is forwarded into W and queues; the card still stays.
//   4. W has read neither while the card waits. The user allows the change: it runs, the card ends as the user's answer,
//      and W then reads S's message and the OK.
// No browser: everything is checked over the API, the chat socket and the fake CLI's own logs.
// Usage: PORT=<odd> PPM_RS_BINARY=<ppm-server> node tests/e2e/ppm-card-waits-behind-ai-message-e2e.mjs <out dir>
// Needs Node 22.5+ (node:sqlite, global WebSocket). The scratch home is the out dir; nothing touches a live PPM.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { chmodSync, copyFileSync, existsSync, mkdirSync, openSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { DatabaseSync } from "node:sqlite";

const out = resolve(process.argv[2] ?? assert.fail("out dir"));
const need = (k) => process.env[k] || assert.fail(k + " is not set");
const port = Number(need("PORT"));
assert.ok(port % 2 === 1 && ![3210, 8080, 8081, 8291, 3291, 8451].includes(port), "an odd scratch port");

const home = join(out, "home"), rsHome = join(out, "rust"), bin = join(out, "bin"), cli = join(out, "cli"), alphaDir = join(out, "alpha");
for (const d of [home, rsHome, bin, cli, alphaDir]) mkdirSync(d, { recursive: true });
// The fixture gives up on a tool call after 60 s; a card held on purpose here may wait longer on a loaded machine.
const fixture = readFileSync(join(dirname(fileURLToPath(import.meta.url)), "fixtures", "ai-messaging-fake-claude.py"), "utf8");
assert.ok(fixture.includes("timeout=60"), "the fixture's call timeout is where this test expects it");
const fake = join(cli, "fake-claude.py");
writeFileSync(fake, fixture.replace("timeout=60", "timeout=600"));
chmodSync(fake, 0o755);
const executable = join(bin, "ppm-server");
copyFileSync(need("PPM_RS_BINARY"), executable);
chmodSync(executable, 0o755);
const scratchDb = join(alphaDir, "scratch.db");
{
  const db = new DatabaseSync(scratchDb);
  db.exec("CREATE TABLE items(id INTEGER PRIMARY KEY, label TEXT); INSERT INTO items VALUES(1,'seed')");
  db.close();
}

const env = { HOME: home, PPM_RS_HOME: rsHome, PPM_RS_PORT: String(port), PPM_RS_CLAUDE_CLI: fake, RUST_MIN_STACK: process.env.RUST_MIN_STACK ?? "16777216", SHELL: "/bin/bash", LANG: "C.UTF-8", PATH: "/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin" };
const serverLog = openSync(join(out, "server.log"), "a");
const server = spawn(executable, [], { cwd: out, env, stdio: ["ignore", serverLog, serverLog] });
console.log(`Scratch server PID: ${server.pid}`);
process.on("exit", () => { try { process.kill(server.pid, "SIGTERM"); } catch { /* gone */ } });
const base = "http://127.0.0.1:" + port;
const results = [];
const ok = (name) => { results.push(name); console.log("PASS " + name); };
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const waitFor = async (what, fn, ms = 45000) => {
  for (const until = Date.now() + ms; Date.now() < until;) { const v = await fn(); if (v) return v; await sleep(200); }
  assert.fail("Timed out: " + what);
};

try {
  await waitFor("the server starts", () => fetch(base + "/api/health").then((r) => r.ok, () => false), 30000);
  const token = (() => { const c = new DatabaseSync(join(rsHome, "ppm-rs.db"), { readOnly: true }); try { return c.prepare("SELECT token FROM auth").get().token; } finally { c.close(); } })();
  const call = async (method, path, body) => {
    const r = await fetch(base + path, { method, headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" }, body: body ? JSON.stringify(body) : undefined });
    return [r.status, await r.json().catch(() => null)];
  };
  const jsonl = (name) => existsSync(join(cli, name)) ? readFileSync(join(cli, name), "utf8").trim().split("\n").filter(Boolean).map((l) => JSON.parse(l)) : [];
  const inputsOf = (sid) => jsonl("inputs.jsonl").filter((i) => i.sid === sid).map((i) => i.text);
  const lastCall = (tool) => jsonl("calls.jsonl").filter((c) => c.tool === tool).at(-1);
  const resultJson = (c) => { try { return JSON.parse(c.result.content[0].text); } catch { return { text: c.result.content?.[0]?.text }; } };
  const CALL = (srv, tool, args) => `CALL ${srv} ${tool} ${JSON.stringify(args)}`;

  assert.equal((await call("POST", "/api/projects", { path: alphaDir, name: "alpha" }))[0], 201);
  for (const intro of (await call("GET", "/api/feature-intros"))[1]?.data?.pending ?? []) await call("POST", "/api/feature-intros/" + encodeURIComponent(intro.id) + "/answer", { answer: "off" });
  // Answering the intros "off" also turned off the session tools they introduce: S needs send_to_session and session_status.
  {
    const c = new DatabaseSync(join(rsHome, "ppm-rs.db"));
    try {
      c.exec("PRAGMA busy_timeout=5000");
      c.exec("INSERT OR IGNORE INTO settings(key,value) VALUES('ai','{}')");
      c.exec("UPDATE settings SET value=json_set(value,'$.ppm_tools.send_to_session',json('true'),'$.ppm_tools.session_status',json('true')) WHERE key='ai'");
    } finally { c.close(); }
  }
  const [connStatus] = await call("POST", "/api/db/connections", { name: "scratch", type: "sqlite", connectionConfig: { path: scratchDb }, aiAccess: true, readonly: false });
  assert.ok(connStatus < 300, "the scratch connection is saved: " + connStatus);
  const chat = async (title) => (await call("POST", "/api/project/alpha/chat/sessions", { providerId: "claude", title }))[1].data.id;
  const w = await chat("QL Alpha"), s = await chat("Worker S");
  assert.ok((await call("PUT", "/api/assistant/managers/alpha", { sessionId: w }))[0] < 300, "W is the manager chat");

  // W's socket stays open the whole time: a database card is shown only to a chat a PPM window has open.
  const frames = [];
  const ws = new WebSocket(`ws://127.0.0.1:${port}/ws/project/alpha/chat/${w}?providerId=claude&token=${encodeURIComponent(token)}`);
  ws.onmessage = (e) => frames.push(JSON.parse(String(e.data)));
  await waitFor("W's socket greets", () => frames.some((f) => f.type === "session_state"));
  const turnsDone = () => frames.filter((f) => f.type === "done").length;
  const sendW = (content) => ws.send(JSON.stringify({ type: "message", content, clientMessageId: crypto.randomUUID(), permissionMode: "bypassPermissions" }));
  // S's turns run on their own socket, closed when the turn is done.
  const sayS = (content) => new Promise((done, fail) => {
    const sock = new WebSocket(`ws://127.0.0.1:${port}/ws/project/alpha/chat/${s}?providerId=claude&token=${encodeURIComponent(token)}`);
    let sent = false;
    const timer = setTimeout(() => { sock.close(); fail(Error("S's turn did not end within 90 s")); }, 90000);
    sock.onmessage = (e) => {
      const f = JSON.parse(String(e.data));
      if (f.type === "session_state" && !sent) { sent = true; sock.send(JSON.stringify({ type: "message", content, clientMessageId: crypto.randomUUID(), permissionMode: "bypassPermissions" })); }
      if (sent && f.type === "done") { clearTimeout(timer); sock.close(); done(); }
    };
    sock.onerror = () => { clearTimeout(timer); fail(Error("S's socket failed")); };
  });

  // 1. W files a decision card, then asks for a database change.
  const before = turnsDone();
  sendW(CALL("ppm-sessions", "report_to_assistant", { kind: "needs_decision", title: "Ship the payroll fix tonight?", body: "Decide, please.", does: "Tells the manager to go ahead now." }));
  await waitFor("W's filing turn ends", () => turnsDone() > before);
  const filed = resultJson(lastCall("report_to_assistant"));
  assert.ok(filed.cardId, "the decision card is filed: " + JSON.stringify(filed));
  sendW(CALL("ppm-db", "db_execute", { connection: "scratch", sql: "UPDATE items SET label='done' WHERE id=1", reason: "Mark the seed row done", expected_rows: 1 }));
  const card = await waitFor("the database card shows", () => frames.find((f) => f.type === "approval_request" && f.tool === "ppm:db_execute"));
  const request = card.requestId;
  // Asking with no answer in the body is refused as a bad request while the card waits, and 404 once it is gone.
  const stillWaiting = async () => (await call("POST", "/api/db/ai-approvals/" + request, {}))[0] === 400;
  assert.ok(await stillWaiting(), "the card waits");
  const readBefore = inputsOf(w).length;
  ok("1. the database card holds W's call");

  // 2. Another chat's message: queued behind the card, the sender told why; the card stays.
  await sayS([
    CALL("ppm-sessions", "send_to_session", { session_id: w, message: "Status of the payroll fix?" }),
    CALL("ppm-sessions", "session_status", { session_ids: [w] }),
  ].join(String.fromCharCode(10)));
  const sent = resultJson(lastCall("send_to_session"));
  assert.equal(sent.delivered, "queued", JSON.stringify(sent));
  assert.ok(String(sent.waitingBehindCard ?? "").includes("ppm:db_execute"), "the sender hears which card: " + JSON.stringify(sent));
  assert.ok(!JSON.stringify(sent).includes("UPDATE items"), "never the card's content");
  await sleep(2000);
  assert.ok(await stillWaiting(), "an AI's message never withdraws the card");
  assert.ok(!frames.some((f) => f.type === "approval_resolved" && f.requestId === request), "no end announced for the card");
  // session_status shows the card W stands on and that one message from S waits behind it (never the text).
  const view = resultJson(lastCall("session_status"));
  const waitingCard = view.sessions?.[0]?.waitingCard;
  assert.ok(waitingCard && waitingCard.title === "A database change" && waitingCard.messagesWaiting === 1 && waitingCard.from?.length === 1
    // A chat created over the API has no stored title, so PPM names it "Session <first 8 of its id>".
    && [`Session ${s.slice(0, 8)}`, "Worker S"].includes(waitingCard.from[0]), "session_status: " + JSON.stringify(view).slice(0, 600));
  assert.ok(!JSON.stringify(view).includes("Status of the payroll fix?"), "status never shows a message's text");
  ok("2. another chat's message waits behind the card and the sender is told");

  // 3. The user presses OK on W's decision card (a different card): the OK is forwarded into W and queues.
  const [okStatus, okBody] = await call("POST", `/api/assistant/cards/${filed.cardId}/ok`, { draftSha256: null, deviceId: "dev-e2e", clientId: "tab-e2e-0444" });
  assert.equal(okStatus, 200, JSON.stringify(okBody));
  await sleep(2000);
  assert.ok(await stillWaiting(), "the user's answer to another card never withdraws this one");
  assert.equal(inputsOf(w).length, readBefore, "W read nothing while its card waited");
  ok("3. an OK on another card waits behind the database card");

  // 4. The user allows the change: it runs; W then reads both messages.
  const [allow] = await call("POST", "/api/db/ai-approvals/" + request, { approved: true, password: token });
  assert.equal(allow, 200, "the user's Allow is taken");
  await waitFor("the change ran", () => { const c = new DatabaseSync(scratchDb, { readOnly: true }); try { return c.prepare("SELECT label FROM items WHERE id=1").get().label === "done"; } finally { c.close(); } });
  const executed = await waitFor("W's call returns", () => lastCall("db_execute"));
  assert.ok(!executed.result.isError && !/Interrupted|withdrawn/.test(JSON.stringify(executed.result)), "the call was answered, not withdrawn: " + JSON.stringify(executed.result).slice(0, 300));
  const fromS = "Status of the payroll fix?", theOk = "It is the user's OK on that card.";
  const count = (text, part) => text.split(part).length - 1;
  const read = await waitFor("W reads both queued messages", () => {
    const after = inputsOf(w).slice(readBefore).join("\n");
    return count(after, fromS) >= 1 && count(after, theOk) >= 1 ? after : null;
  }, 60000);
  // A moment more, so a second delivery of either would show.
  await sleep(3000);
  const all = inputsOf(w).slice(readBefore).join("\n");
  assert.equal(count(all, fromS), 1, "S's message is read exactly once");
  assert.equal(count(all, theOk), 1, "the user's OK is read exactly once");
  assert.ok(all.indexOf(fromS) < all.indexOf(theOk), "in the order they were sent: S's message, then the OK");
  assert.ok(read.includes("ppm-from-session-v1"), "S's message came with its from-session block");
  ok("4. after the user's Allow the change runs and W reads S's message, then the OK, each once");
  console.log(`ALL PASS (${results.length})`);
} finally {
  try { process.kill(server.pid, "SIGTERM"); } catch { /* gone */ }
}
