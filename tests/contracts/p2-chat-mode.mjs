// Paired contract suite for P2, chat permission modes (TS 246b1d2af), against `warm-cli-fixture-claude.py`:
//   - a chat with no mode of its own starts in the provider's default with a new install's defaults (Smart), and in its
//     project's mode for new chats once the project sets one; `/chat/prepare` names that mode beside the providers';
//   - `POST /chat/sessions/:id/permission-mode` (what `ppm chat mode` calls): a lower applies at once, tells the open tab
//     and switches the idle CLI, which runs the next turn in it (`set_permission_mode`, ppm/241); the same mode changes
//     nothing; a raise waits on a `mode` card in that chat; a raise to Bypass allowed on a card records the project's
//     approval, so the next one asks nothing; refusals keep TS's status and words.
import assert from "node:assert/strict";
import { Database } from "bun:sqlite";
import { existsSync, mkdirSync, readFileSync } from "node:fs";
import { join } from "node:path";

const TS_PORT = Number(process.env.PPM_TS_PORT || 8305);
const RS_PORT = Number(process.env.PPM_RS_PORT || 8303);

const sides = [
  { name: "ts", port: TS_PORT, home: process.env.PPM_HOME, dbFile: "ppm.db",
    tokenSql: "SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'" },
  { name: "rs", port: RS_PORT, home: process.env.PPM_RS_HOME, dbFile: "ppm-rs.db", tokenSql: "SELECT token FROM auth" },
].map((s) => {
  assert(s.home?.startsWith("/scratch/"), `run in scratch namespace: ${s.home}`);
  const db = new Database(join(s.home, s.dbFile), { readonly: true });
  const { token } = db.query(s.tokenSql).get();
  db.close();
  const api = async (path, method = "GET", body) => {
    const r = await fetch(`http://127.0.0.1:${s.port}${path}`, {
      method,
      headers: { "Content-Type": "application/json", Authorization: `Bearer ${token}` },
      body: body === undefined ? undefined : typeof body === "string" ? body : JSON.stringify(body),
    });
    const text = await r.text();
    let json = null;
    try { json = JSON.parse(text); } catch {}
    return [r.status, json, text];
  };
  return { ...s, token, api };
});
const [ts, rs] = sides;
let passed = 0;

async function both(fn) {
  const [a, b] = await Promise.all([fn(ts), fn(rs)]);
  return { ts: a, rs: b };
}
function pass(label) {
  passed++;
  console.log(`PASS ${label}`);
}

const lines = (path) => (existsSync(path) ? readFileSync(path, "utf8").split("\n").filter(Boolean).map((l) => JSON.parse(l)) : []);
async function until(label, check, ms = 20000) {
  const end = Date.now() + ms;
  for (;;) {
    const v = await check();
    if (v) return v;
    if (Date.now() > end) throw new Error(`timed out waiting for ${label}`);
    await Bun.sleep(25);
  }
}
/** The turns the fake CLI ran for one chat, oldest first: each with its process's pid and the mode it ran in. */
const turnsOf = (id) => lines("/scratch/warm-capture-" + id + ".jsonl");
/** The modes the chat's CLI was switched to while it ran, oldest first. */
const switchesOf = (pid) => lines("/scratch/warm-controls.jsonl").filter((c) => c.pid === pid && c.subtype === "set_permission_mode").map((c) => c.mode);

async function openChat(side, project, sessionId) {
  const ws = new WebSocket(`ws://127.0.0.1:${side.port}/ws/project/${project}/chat/${sessionId}?providerId=claude&token=${encodeURIComponent(side.token)}`);
  const events = [];
  let ready;
  const opened = new Promise((res, rej) => {
    ready = res;
    setTimeout(() => rej(new Error(`${side.name} session_state timeout`)), 20000);
  });
  ws.onmessage = (e) => {
    const f = JSON.parse(e.data);
    events.push(f);
    if (f.type === "session_state") ready(f);
  };
  const state = await opened;
  return {
    state,
    send(content) {
      ws.send(JSON.stringify({ type: "message", content, clientMessageId: crypto.randomUUID() }));
    },
    async done(n) {
      await until(`${side.name} done #${n}`, () => events.filter((e) => e.type === "done").length >= n, 30000);
      await Bun.sleep(150);
    },
    events,
    close: () => ws.close(),
  };
}

const proj = "/scratch/modes-proj";
const other = "/scratch/other-proj";
mkdirSync(proj, { recursive: true });
mkdirSync(other, { recursive: true });
for (const s of sides) {
  assert.equal((await s.api("/api/projects", "POST", { name: "modes", path: proj }))[0], 201);
  assert.equal((await s.api("/api/projects", "POST", { name: "other", path: other }))[0], 201);
}
const newChat = (project, title) => both(async (s) => {
  const [st, body] = await s.api(`/api/project/${project}/chat/sessions`, "POST", { providerId: "claude", title });
  assert.equal(st, 201, JSON.stringify(body));
  return body.data.id;
});
const at = (project, ids, tail) => (s) => `/api/project/${project}/chat/sessions/${ids[s.name]}${tail}`;
/** One message with no mode; answers the mode the fake CLI ran that turn in. */
async function turnMode(chats, ids, n) {
  for (const s of sides) chats[s.name].send(`turn ${n}`);
  await Promise.all(sides.map((s) => chats[s.name].done(n)));
  return {
    ts: turnsOf(ids.ts).at(-1)?.mode ?? null,
    rs: turnsOf(ids.rs).at(-1)?.mode ?? null,
  };
}
const prepared = () => both(async (s) => (await s.api("/api/project/modes/chat/prepare", "POST", {}))[1]?.data?.settings ?? null);
/** A route answer with the ids replaced, so both servers compare. */
function shape(side, got, ids) {
  const [status, body] = got;
  return JSON.parse(JSON.stringify({ status, body }).replaceAll(ids[side], "<chat>"));
}
async function same(label, path, method, body, ids) {
  const got = await both((s) => s.api(path(s), method, body));
  assert.deepEqual(shape("rs", got.rs, ids), shape("ts", got.ts, ids), `${label}: rs ${got.rs[2]} vs ts ${got.ts[2]}`);
  pass(`${label} -> ${got.ts[0]}`);
  return got;
}

// 1. A new install: a chat with no mode of its own runs in Claude's default, Smart.
let prep = await prepared();
assert.deepEqual(prep.rs.project_permission_mode, prep.ts.project_permission_mode);
assert.equal(prep.ts.project_permission_mode, undefined);
pass("prepare names no project mode before the project sets one");
const a = await newChat("modes", "Alpha");
const chatsA = await both((s) => openChat(s, "modes", a[s.name]));
assert.deepEqual([chatsA.rs.state.permissionMode ?? null, chatsA.rs.state.defaultPermissionMode],
  [chatsA.ts.state.permissionMode ?? null, chatsA.ts.state.defaultPermissionMode], "greeting modes");
assert.equal(chatsA.ts.state.defaultPermissionMode, "acceptEdits");
pass("greeting: no stored mode, default Smart");
let modes = await turnMode(chatsA, a, 1);
assert.deepEqual(modes.rs, modes.ts, "first turn mode");
assert.equal(modes.ts, "acceptEdits");
pass("a new install's chat with no mode starts in Smart");

// 2. The project's mode for new chats.
await both((s) => s.api("/api/projects/modes/settings", "PATCH", { defaultPermissionMode: "default" }));
prep = await prepared();
assert.deepEqual([prep.rs.project_permission_mode, prep.rs.providers.claude.permission_mode],
  [prep.ts.project_permission_mode, prep.ts.providers.claude.permission_mode]);
assert.equal(prep.ts.project_permission_mode, "default");
pass("prepare names the project's mode beside the providers'");
const b = await newChat("modes", "Beta");
const chatsB = await both((s) => openChat(s, "modes", b[s.name]));
assert.deepEqual(chatsB.rs.state.defaultPermissionMode, chatsB.ts.state.defaultPermissionMode);
assert.equal(chatsB.ts.state.defaultPermissionMode, "default");
pass("greeting: the project's mode is the chat's default");
modes = await turnMode(chatsB, b, 1);
assert.deepEqual(modes.rs, modes.ts, "project default turn mode");
assert.equal(modes.ts, "default");
pass("a chat with no mode starts in its project's mode");

// 3. The route's refusals.
await same("an unknown mode", at("modes", a, "/permission-mode"), "POST", { mode: "turbo" }, a);
await same("no body", at("modes", a, "/permission-mode"), "POST", "not json", a);
await same("a chat of another project", at("other", a, "/permission-mode"), "POST", { mode: "plan" }, a);

// 4. A lower applies at once: stored, told to the open tab, and taken by the idle CLI, so the next turn cannot run in the
// wider mode the CLI was started in.
const pidBefore = { ts: turnsOf(a.ts).at(-1).pid, rs: turnsOf(a.rs).at(-1).pid };
const lowered = await same("lower Smart -> Plan", at("modes", a, "/permission-mode"), "POST", { mode: "plan", reason: "read only for now" }, a);
assert.deepEqual([lowered.ts[1].data.changed, lowered.ts[1].data.restart], [true, "none"]);
assert.deepEqual([switchesOf(pidBefore.rs), switchesOf(pidBefore.ts)], [["plan"], ["plan"]], "the idle CLI was switched before the answer");
for (const s of sides) {
  // The socket frame may land just after the HTTP answer.
  const told = await until(`${s.name} permission_mode_changed`, () => {
    const seen = chatsA[s.name].events.filter((e) => e.type === "permission_mode_changed");
    return seen.length ? seen : null;
  }, 3000).catch(() => []);
  assert.deepEqual(told.map((e) => [e.mode, e.sessionId === a[s.name]]), [["plan", true]], `${s.name} permission_mode_changed`);
}
pass("the open tab is told the new mode");
modes = await turnMode(chatsA, a, 2);
assert.deepEqual(modes.rs, modes.ts);
assert.equal(modes.ts, "plan");
assert.deepEqual([turnsOf(a.rs).at(-1).pid, turnsOf(a.ts).at(-1).pid], [pidBefore.rs, pidBefore.ts], "the switched CLI ran it");
pass("the next message runs in the new mode, in the same CLI");
await same("the same mode again", at("modes", a, "/permission-mode"), "POST", { mode: "PLAN " }, a);

// 5. A raise waits on a `mode` card in that chat; allowed, it applies.
async function raiseWithCard(label, ids, chats, mode, answer) {
  const asked = both((s) => s.api(at("modes", ids, "/permission-mode")(s), "POST", { mode, reason: "  needs to edit files  " }));
  const cards = await both((s) => until(`${s.name} ${label} card`, () => chats[s.name].events.findLast((e) => e.type === "approval_request" && e.input?.kind === "mode" && !e.__seen)));
  for (const s of sides) cards[s.name].__seen = true;
  const card = (s) => JSON.parse(JSON.stringify({ tool: cards[s.name].tool, input: cards[s.name].input }).replaceAll(ids[s.name], "<chat>"));
  assert.deepEqual(card(rs), card(ts), `${label} card`);
  pass(`${label}: the card`);
  await both((s) => s.api(`/api/sessions-collab/approvals/${encodeURIComponent(cards[s.name].requestId)}`, "POST", { answer }));
  const got = await asked;
  assert.deepEqual(shape("rs", got.rs, ids), shape("ts", got.ts, ids), `${label}: rs ${got.rs[2]} vs ts ${got.ts[2]}`);
  pass(`${label} -> ${got.ts[0]}`);
  return { card: card(ts), got: got.ts };
}
const denied = await raiseWithCard("raise Plan -> Smart, denied", a, chatsA, "acceptEdits", "deny");
assert.equal(denied.got[0], 403);
const allowed = await raiseWithCard("raise Plan -> Smart, allowed", a, chatsA, "acceptEdits", "allow_once");
assert.equal(allowed.got[1].data.allowedBy, "card");

// 6. Bypass: the first raise there asks and records the project's approval; the next asks nothing.
const bypass = await raiseWithCard("raise Smart -> Bypass, allowed", a, chatsA, "bypassPermissions", "allow_once");
assert.equal(bypass.got[1].data.to, "bypassPermissions");
assert(bypass.card.input.summary.warning, "the Bypass card warns");
const settings = await both(async (s) => (await s.api("/api/projects/modes/settings"))[1]?.data ?? {});
assert.deepEqual([typeof settings.rs.bypassApproval?.at], [typeof settings.ts.bypassApproval?.at]);
assert.equal(typeof settings.ts.bypassApproval?.at, "string");
pass("allowing Bypass records the project's approval");
const noCard = await same("raise Ask -> Bypass in a project that allowed it", at("modes", b, "/permission-mode"), "POST", { mode: "bypass" }, b);
assert.equal(noCard.ts[1].data.allowedBy, "project");
for (const s of sides) {
  assert.equal(chatsB[s.name].events.filter((e) => e.type === "approval_request").length, 0, `${s.name}: no card for B`);
}
pass("no card for a Bypass the project already allowed");

// 7. Out of Bypass: the turn after the lower runs in the lower mode. (Rust may start a new CLI for it.)
modes = await turnMode(chatsA, a, 3);
assert.deepEqual([modes.rs, modes.ts], ["bypassPermissions", "bypassPermissions"]);
await same("lower Bypass -> Plan", at("modes", a, "/permission-mode"), "POST", { mode: "plan" }, a);
modes = await turnMode(chatsA, a, 4);
assert.deepEqual([modes.rs, modes.ts], ["plan", "plan"]);
pass("the turn after Bypass -> Plan runs in Plan");

for (const s of sides) {
  chatsA[s.name].close();
  chatsB[s.name].close();
}
console.log(`SUMMARY passed=${passed}`);
process.exit(0);
