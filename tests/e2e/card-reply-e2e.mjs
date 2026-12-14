// Answering a manager's decision card from PPM, the three ways the card offers, against a scratch ppm-rs server with a
// real Claude CLI driven by the scripted fake Anthropic API (a `VAULTTOOL:` line in a message the manager reads is one
// call to that ppm-sessions tool):
//   1. OK on a card with no options, while the manager is idle;
//   2. a choice on a card with options;
//   3. the user's own words (Vietnamese) while the manager is in the middle of a turn — the case that answered 502;
//   4. the same words while the manager is idle.
// The manager's row keeps its key the way TS wrote it on Windows (lower case), as on HIEN-PC.
// Every answer must come back as JSON 200 within a few seconds, reach the manager chat, and leave the card answered.
//
//   PPM_RS_BINARY=<ppm-server> CLAUDE_CLI=<claude> PORT=<free odd port> node tests/e2e/card-reply-e2e.mjs <out dir>
//
// Run it under `env -i` (only what the server needs reaches it); the scratch home is the out dir. Needs Node 22.5+.
import assert from "node:assert/strict";
import { spawn, execFileSync } from "node:child_process";
import { chmodSync, copyFileSync, mkdirSync, writeFileSync } from "node:fs";
import { DatabaseSync } from "node:sqlite";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const out = resolve(process.argv[2] ?? assert.fail("out dir"));
const need = (k) => process.env[k] || assert.fail(k + " is not set");
const port = Number(need("PORT"));
assert.ok(port % 2 === 1 && ![3210, 8080, 8081, 8291, 3291].includes(port), "an odd scratch port");
const repo = resolve(dirname(fileURLToPath(import.meta.url)), "../..");

// The folder is not named after the project: a name guessed from the folder must not stand in for the project's own.
const home = join(out, "home"), rsHome = join(out, "rust"), bin = join(out, "bin"), alpha = join(out, "Alpha-Repo");
for (const d of [home, rsHome, bin, alpha]) mkdirSync(d, { recursive: true });
writeFileSync(join(alpha, "README.md"), "# Alpha\n");
const git = (...args) => execFileSync("git", ["-c", "user.email=e2e@example.invalid", "-c", "user.name=e2e", ...args], { cwd: alpha, stdio: "pipe" });
git("init", "-q");
git("add", ".");
git("commit", "-q", "-m", "init");
copyFileSync(need("PPM_RS_BINARY"), join(bin, "ppm-server"));
chmodSync(join(bin, "ppm-server"), 0o755);

const children = [];
const stop = () => { for (const c of children) { try { process.kill(c.pid, "SIGTERM"); } catch { /* gone */ } } };
process.on("exit", stop);

const fake = spawn("bun", ["-e", `
  const {startBashScriptApi}=await import(${JSON.stringify(join(repo, "tests/e2e/fixtures/bash-script-anthropic-api.ts"))});
  const a=startBashScriptApi();
  const side=Bun.serve({hostname:"127.0.0.1",port:0,fetch:()=>Response.json(a.requests.map((r)=>({prompt:r.prompt??null,newText:r.newText??"",results:r.results,call:r.answeredWith??null})))});
  console.log(a.url+" "+side.url.href);`], { stdio: ["ignore", "pipe", "inherit"], env: { ...process.env, BASH_SCRIPT_API_DUMP: join(out, "api-bodies") } });
mkdirSync(join(out, "api-bodies"), { recursive: true });
children.push(fake);
const [apiUrl, sideUrl] = await new Promise((ok, no) => {
  let buf = "";
  fake.stdout.on("data", (d) => { buf += d; if (buf.includes("\n")) ok(buf.trim().split("\n")[0].split(" ")); });
  fake.on("exit", () => no(Error("fake API exited")));
});
const requests = async () => (await fetch(sideUrl)).json();
const resultOf = async (tool, since) => {
  const all = await requests();
  const at = all.findIndex((r, i) => i >= since && r.call?.name === "mcp__ppm-sessions__" + tool);
  return at < 0 ? null : all.slice(at + 1).flatMap((r) => r.results).at(-1) ?? null;
};

const env = {
  HOME: home, PPM_RS_HOME: rsHome, PPM_RS_PORT: String(port), SHELL: "/bin/bash", LANG: "C.UTF-8",
  PATH: [dirname(process.execPath), "/usr/bin", "/bin"].join(":"),
  PPM_RS_CLAUDE_CLI: need("CLAUDE_CLI"),
  ANTHROPIC_BASE_URL: apiUrl, ANTHROPIC_API_KEY: "fixture-only-key", CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: "1",
  RUST_BACKTRACE: "1",
};
const server = spawn(join(bin, "ppm-server"), [], { cwd: out, env, stdio: ["ignore", "inherit", "inherit"] });
children.push(server);
let serverExit = null;
server.on("exit", (code, signal) => { serverExit = { code, signal }; });
const base = "http://127.0.0.1:" + port;
for (let i = 0; ; i++) {
  if (await fetch(base + "/api/health").then((r) => r.ok, () => false)) break;
  if (i > 300) assert.fail("server did not start");
  await new Promise((r) => setTimeout(r, 100));
}
const token = new DatabaseSync(join(rsHome, "ppm-rs.db"), { readOnly: true }).prepare("SELECT token FROM auth").get().token;
const call = async (method, path, body) => {
  const r = await fetch(base + path, { method, headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" }, body: body ? JSON.stringify(body) : undefined });
  const text = await r.text();
  let json = null;
  try { json = JSON.parse(text); } catch { /* not JSON */ }
  return [r.status, json, text];
};
assert.equal((await call("POST", "/api/projects", { path: alpha, name: "alpha" }))[0], 201);
for (const intro of (await call("GET", "/api/feature-intros"))[1]?.data?.pending ?? []) {
  await call("POST", "/api/feature-intros/" + encodeURIComponent(intro.id) + "/answer", { answer: "off" });
}
const [, created] = await call("POST", "/api/project/alpha/chat/sessions", { providerId: "claude", title: "Alpha lead" });
const manager = created.data.id;
assert.ok((await call("PUT", "/api/assistant/managers/alpha", { sessionId: manager }))[0] < 300, "manager assigned");
// The manager as a PPM imported from TS on Windows keeps it: TS's `projectKey` lowers the case of a Windows path, so the
// row's key is the project's path in lower case while `projects` keeps its own case. That is what answered 502 on
// HIEN-PC (the card's project was not found, and the delivery refused the user's words).
{
  const db = new DatabaseSync(join(rsHome, "ppm-rs.db"));
  const changed = db.prepare("UPDATE manager_chats SET project_key=lower(project_key) WHERE session_id=?").run(manager).changes;
  db.close();
  assert.equal(changed, 1, "the manager's key is now lower case");
  assert.notEqual(alpha.toLowerCase(), alpha, "the scratch path has upper case in it, or the case would not differ");
}

const waitFor = async (what, fn, ms = 60000) => {
  for (const until = Date.now() + ms; Date.now() < until;) {
    const v = await fn();
    if (v) return v;
    await new Promise((r) => setTimeout(r, 250));
  }
  assert.fail("timed out: " + what);
};
/** A message to the manager over its socket (no tab), in bypass mode so a scripted command runs without a card. */
const managerTurn = (script) => new Promise((ok, no) => {
  const ws = new WebSocket(`ws://127.0.0.1:${port}/ws/project/alpha/chat/${manager}?providerId=claude&token=${encodeURIComponent(token)}`);
  const timer = setTimeout(() => { ws.close(); no(Error("the manager chat did not take the message")); }, 30000);
  let sent = false;
  ws.onmessage = (e) => {
    const f = JSON.parse(String(e.data));
    if (!sent && f.type === "session_state") {
      sent = true;
      ws.send(JSON.stringify({ type: "message", clientMessageId: "e2e-" + Date.now(), content: script, permissionMode: "bypassPermissions" }));
    } else if (sent && (f.type === "message_accepted" || f.type === "turn_started")) {
      clearTimeout(timer); ws.close(); ok();
    }
  };
  ws.onerror = () => { clearTimeout(timer); no(Error("socket")); };
});
const phase = () => new Promise((ok, no) => {
  const ws = new WebSocket(`ws://127.0.0.1:${port}/ws/project/alpha/chat/${manager}?providerId=claude&token=${encodeURIComponent(token)}&viewer=0`);
  ws.onmessage = (e) => { const f = JSON.parse(String(e.data)); if (f.type === "session_state") { ok(f.phase); ws.close(); } };
  ws.onerror = () => no(Error("socket"));
});
const tool = (name, input) => `VAULTTOOL: ${JSON.stringify({ name, input })}`;
const cardOf = (title) => waitFor("card " + title, async () => ((await call("GET", "/api/assistant/cards"))[1]?.data?.cards ?? []).find((c) => c.title === title));
async function file(title, extra = {}) {
  const since = (await requests()).length;
  // Every button says what it does (ppm/280): the OK through the card's own `does`, each choice through its own.
  const does = extra.options ? {} : { does: "Tells the manager to go ahead now." };
  await managerTurn(tool("report_to_assistant", { kind: "needs_decision", title, body: "Decide this, please.", ...does, ...extra }));
  const r = await waitFor("report " + title, () => resultOf("report_to_assistant", since));
  assert.equal(r.isError, false, r.text);
  await waitFor("manager idle after filing", async () => (await phase()) === "idle");
  return cardOf(title);
}
/** Posts an answer and checks it came back quickly as JSON 200 with the card answered. */
async function answer(what, path, body) {
  const t0 = Date.now();
  const [status, json, text] = await call("POST", path, body);
  const ms = Date.now() - t0;
  console.log(`${what}: HTTP ${status} in ${ms} ms ${json ? "" : "(not JSON) " + text.slice(0, 200)}`);
  assert.equal(serverExit, null, "the server is still running");
  assert.ok(json, `${what}: the answer is JSON, not a dropped connection`);
  assert.equal(status, 200, `${what}: ${text.slice(0, 300)}`);
  assert.ok(ms < 15000, `${what}: answered in ${ms} ms`);
  assert.equal(json.data.card.status, "answered", `${what}: the card is answered`);
  return json;
}
const words = "Ok và nhớ chắc chắn là rs phải có đủ tính năng mới nhất trên main ts rồi nha";
/** The round under card `id` that keeps the user's `reply` (ppm/211), or undefined. */
const roundOf = async (id, reply) =>
  ((await call("GET", "/api/assistant/cards"))[1]?.data?.cards ?? []).find((c) => c.id === id)?.followUps?.find((r) => r.reply === reply);
/** The reply is on the card as soon as it is sent, then the manager's answer fills that same round. */
async function roundAnswered(id, reply, answer) {
  const shown = await waitFor("the reply shown on the card", () => roundOf(id, reply), 15000);
  assert.ok(["waiting", undefined].includes(shown.state), `a round just sent: ${JSON.stringify(shown)}`);
  const done = await waitFor("its answer in the same round", async () => {
    const r = await roundOf(id, reply);
    return r && !r.state && r.text ? r : null;
  }, 150000);
  assert.equal(done.text, answer, JSON.stringify(done));
  assert.ok(typeof done.id === "string" && done.id.length > 0, "the round names the reply it answers");
}
const reached = (text) => waitFor("the manager read: " + text.slice(0, 30), async () => (await requests()).some((r) => (r.prompt ?? "").includes(text) || r.newText.includes(text)), 150000);

try {
  // 1. OK on a card with no options, the manager idle.
  const plain = await file("Ship beta.2 tonight?");
  await answer("OK", `/api/assistant/cards/${plain.id}/ok`, { draftSha256: null, deviceId: "dev-e2e", clientId: "tab-e2e-0001" });
  console.log("PASS 1 OK on a card with no options");

  // 2. A choice.
  const choice = await file("Which channel?", { options: [{ id: "beta", label: "beta", does: "Ships to the beta channel tonight." }, { id: "stable", label: "stable", does: "Ships to everyone tonight." }] });
  await answer("choose", `/api/assistant/cards/${choice.id}/choose`, { optionId: "beta", deviceId: "dev-e2e", clientId: "tab-e2e-0001" });
  console.log("PASS 2 a choice");

  // 3. The user's words while the manager is in the middle of a turn.
  const busy = await file("Plan for tonight?");
  await managerTurn("RUN: sleep 25; echo done\nECHO: long turn over");
  await waitFor("manager running", async () => (await phase()) !== "idle", 20000);
  await answer("reply while busy", `/api/assistant/cards/${busy.id}/reply`, { text: words, deviceId: "dev-e2e", clientId: "tab-e2e-0001" });
  await reached(words);
  await roundAnswered(busy.id, words, "long turn over");
  console.log("PASS 3 the user's own words while the manager works, kept on the card with its answer");

  // 4. The same words while it is idle.
  await waitFor("manager idle again", async () => (await phase()) === "idle", 90000);
  const idle = await file("One more question?");
  const again = words + " (lần 2)";
  await answer("reply while idle", `/api/assistant/cards/${idle.id}/reply`, { text: again, deviceId: "dev-e2e", clientId: "tab-e2e-0001" });
  await reached(again);
  await roundAnswered(idle.id, again, "DONE");
  console.log("PASS 4 the user's own words while the manager is idle, kept on the card with its answer");
} catch (e) {
  await requests().then((r) => writeFileSync(join(out, "api-requests.json"), JSON.stringify(r, null, 1))).catch(() => {});
  throw e;
} finally {
  stop();
}
console.log("PASS card-reply e2e");
process.exit(0);
