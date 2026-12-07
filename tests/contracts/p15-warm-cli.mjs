// Paired contract suite for gap #13, the warm Claude CLI: what a chat's live Claude process
// answers without a turn — `GET …/context-usage` (Claude's /context) and `POST …/side-question`
// (/btw) — and the process kept between turns until a stop ends it, on both servers, against
// `warm-cli-fixture-claude.py`.
import assert from "node:assert/strict";
import { Database } from "bun:sqlite";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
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
  const api = async (path, method = "GET", body, init = {}) => {
    const r = await fetch(`http://127.0.0.1:${s.port}${path}`, {
      method,
      headers: { "Content-Type": "application/json", Authorization: `Bearer ${token}` },
      body: body === undefined ? undefined : JSON.stringify(body),
      ...init,
    });
    const text = await r.text();
    let json = null;
    try { json = JSON.parse(text); } catch {}
    return [r.status, json, text];
  };
  return { ...s, token, api };
});
const [ts, rs] = sides;

async function both(fn) {
  const [a, b] = await Promise.all([fn(ts), fn(rs)]);
  return { ts: a, rs: b };
}

/** Both servers answered the same status and body. */
async function same(label, fn) {
  const got = await both(fn);
  assert.deepEqual([got.rs[0], got.rs[1]], [got.ts[0], got.ts[1]], `${label}: rs ${got.rs[2]} vs ts ${got.ts[2]}`);
  console.log(`PASS ${label} -> ${got.ts[0]}`);
  return got.ts;
}

const lines = (path) => (existsSync(path) ? readFileSync(path, "utf8").split("\n").filter(Boolean).map((l) => JSON.parse(l)) : []);

async function until(label, check, ms = 15000) {
  const end = Date.now() + ms;
  for (;;) {
    const v = check();
    if (v) return v;
    if (Date.now() > end) throw new Error(`timed out waiting for ${label}`);
    await Bun.sleep(25);
  }
}

/** One chat's socket, kept open across turns. */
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
  await opened;
  return {
    send(content, extra = {}) {
      ws.send(JSON.stringify({ type: "message", content, clientMessageId: crypto.randomUUID(), ...extra }));
    },
    async done(n) {
      await until(`${side.name} done #${n}`, () => events.filter((e) => e.type === "done").length >= n, 30000);
      await Bun.sleep(150);
    },
    cancel() {
      ws.send(JSON.stringify({ type: "cancel" }));
    },
    raw(frame) {
      ws.send(JSON.stringify(frame));
    },
    events,
    close: () => ws.close(),
  };
}

const proj = "/scratch/warm-proj";
mkdirSync(proj, { recursive: true });
for (const s of sides) assert.equal((await s.api("/api/projects", "POST", { name: "warm", path: proj }))[0], 201);
const C = "/api/project/warm/chat/sessions/";

const ids = await both(async (s) => {
  const [st, body] = await s.api("/api/project/warm/chat/sessions", "POST", { providerId: "claude", title: "Warm" });
  assert.equal(st, 201, JSON.stringify(body));
  return body.data.id;
});
const chats = await both((s) => openChat(s, "warm", ids[s.name]));
const at = (s, tail) => C + ids[s.name] + tail;

// 1. No process yet: nothing to ask.
await same("context usage before the first turn", (s) => s.api(at(s, "/context-usage")));
await same("side question before the first turn", (s) => s.api(at(s, "/side-question"), "POST", { question: "why" }));

// 2. Mid-turn: the live CLI answers while its turn runs, and nothing reaches the chat.
for (const s of sides) chats[s.name].send("HOLD:one");
await until("both turns held", () => existsSync("/scratch/warm-holding-one") && lines("/scratch/warm-holding-one").length >= 2);
const full = await same("context usage mid-turn (full)", (s) => s.api(at(s, "/context-usage")));
assert.equal(full[1].data.usage.maxTokens, 200000, JSON.stringify(full[1]));
assert.deepEqual(full[1].data.usage.rows.map((r) => r.id), ["messages", "system_prompt", "autocompact", "free_space"]);
await same("context usage mid-turn (summary)", (s) => s.api(at(s, "/context-usage?detail=summary")));
await same("context usage mid-turn, first detail wins", (s) => s.api(at(s, "/context-usage?detail=summary&detail=full")));
await same("context usage mid-turn, unknown detail is full", (s) => s.api(at(s, "/context-usage?detail=nope")));
const asked = lines("/scratch/warm-questions.jsonl").length;
const answered = await same("side question mid-turn", (s) => s.api(at(s, "/side-question"), "POST", { question: "  why so slow?  " }));
assert.deepEqual(answered[1], { ok: true, data: { response: "btw:why so slow?" } });
await same("side question answered with nothing", (s) => s.api(at(s, "/side-question"), "POST", { question: "NULL" }));
await same("side question the CLI refuses", (s) => s.api(at(s, "/side-question"), "POST", { question: "ERR" }));
const q = lines("/scratch/warm-questions.jsonl").slice(asked);
assert.deepEqual(q.map((r) => r.question).sort(), ["ERR", "ERR", "NULL", "NULL", "why so slow?", "why so slow?"]);
console.log("PASS both servers sent the trimmed question to the live CLI");

// A caller that gives up: the CLI is told to cancel the question.
const cancelsBefore = lines("/scratch/warm-cancels.jsonl").length;
await both((s) => s.api(at(s, "/side-question"), "POST", { question: "HANG" }, { signal: AbortSignal.timeout(700) }).catch((e) => e.name));
await Bun.sleep(500);
const cancels = lines("/scratch/warm-cancels.jsonl").slice(cancelsBefore);
assert.deepEqual(cancels.map((c) => (c.session === ids.ts ? "ts" : c.session === ids.rs ? "rs" : "?")).sort(), ["rs", "ts"], JSON.stringify(cancels));
console.log("PASS an abandoned side question is cancelled at the CLI on both servers");

writeFileSync("/scratch/warm-release-one", "");
await both((s) => chats[s.name].done(1));

// 3. Between turns the process stays: it still answers, and the next message goes into it.
await same("context usage between turns", (s) => s.api(at(s, "/context-usage?detail=summary")));
const idle = await same("side question between turns", (s) => s.api(at(s, "/side-question"), "POST", { question: "idle?" }));
assert.deepEqual(idle[1], { ok: true, data: { response: "btw:idle?" } });
for (const s of sides) chats[s.name].send("two");
await both((s) => chats[s.name].done(2));
const pids = (s) => lines(`/scratch/warm-capture-${ids[s.name]}.jsonl`).map((r) => r.pid);
for (const s of sides) {
  const p = pids(s);
  assert.equal(p.length, 2, `${s.name}: ${JSON.stringify(p)}`);
  assert.equal(p[1], p[0], `${s.name}: the second turn ran in a new process`);
}
console.log("PASS both servers ran the second turn in the first turn's process");

// 4. A stop between turns ends the process: the next turn starts a new one and says why.
for (const s of sides) chats[s.name].cancel();
await Bun.sleep(700);
await same("side question after a stop between turns", (s) => s.api(at(s, "/side-question"), "POST", { question: "gone?" }));
for (const s of sides) chats[s.name].send("three");
await both((s) => chats[s.name].done(3));
for (const s of sides) {
  const p = pids(s);
  assert.equal(p.length, 3, `${s.name}: ${JSON.stringify(p)}`);
  assert.notEqual(p[2], p[1], `${s.name}: the turn after a stop reused the stopped process`);
}
const cold = await both(async (s) => chats[s.name].events.filter((e) => e.type === "done").map((e) => e.usage?.coldReason ?? null));
assert.deepEqual(cold.rs, cold.ts, `cold reasons: rs ${JSON.stringify(cold.rs)} vs ts ${JSON.stringify(cold.ts)}`);
assert.deepEqual(cold.ts, [null, null, "ws_cancel"]);
console.log("PASS a stop between turns starts the next turn cold with reason ws_cancel on both servers");

// 5. A new-chat composer prewarms a CLI; the next chat created in the project takes its id, and its first message runs
// in that process when nothing differs. A first message with another model starts cold instead.
const spawned = (id) => lines("/scratch/warm-spawns.jsonl").find((r) => r.session === id);
async function prewarmed(label, extra) {
  const before = lines("/scratch/warm-spawns.jsonl").length;
  await same(`prewarm (${label})`, (s) => s.api("/api/project/warm/chat/prewarm", "POST", { providerId: "claude", permissionMode: "bypassPermissions", ...extra }));
  await until(`${label}: both spares spawned`, () => lines("/scratch/warm-spawns.jsonl").slice(before).filter((r) => r.flag === "--session-id").length >= 2, 20000);
  const made = await both(async (s) => {
    const [st, body] = await s.api("/api/project/warm/chat/sessions", "POST", { providerId: "claude", title: label });
    assert.equal(st, 201, JSON.stringify(body));
    return body.data.id;
  });
  for (const s of sides) {
    const spare = spawned(made[s.name]);
    assert(spare, `${s.name}: the new chat ${made[s.name]} did not get the prewarmed CLI's id; spawned since the prewarm: ${JSON.stringify(lines("/scratch/warm-spawns.jsonl").slice(before))}`);
    assert.equal(spare.flag, "--session-id", `${s.name}: a spare starts the conversation, it does not resume one`);
  }
  return made;
}
const warmIds = await prewarmed("warm start", { model: "claude-fixture-a" });
console.log("PASS both servers handed the prewarmed CLI's id to the next chat created in the project");
const warmChats = await both((s) => openChat(s, "warm", warmIds[s.name]));
for (const s of sides) warmChats[s.name].send("first", { permissionMode: "bypassPermissions", model: "claude-fixture-a" });
await both((s) => warmChats[s.name].done(1));
for (const s of sides) {
  const ran = lines(`/scratch/warm-capture-${warmIds[s.name]}.jsonl`);
  assert.equal(ran.length, 1, `${s.name}: ${JSON.stringify(ran)}`);
  assert.equal(ran[0].pid, spawned(warmIds[s.name]).pid, `${s.name}: the first message did not run in the prewarmed process`);
}
console.log("PASS both servers ran a new chat's first message in its prewarmed CLI");

const coldIds = await prewarmed("other model", { model: "claude-fixture-a" });
const coldChats = await both((s) => openChat(s, "warm", coldIds[s.name]));
for (const s of sides) coldChats[s.name].send("first", { permissionMode: "bypassPermissions", model: "claude-fixture-b" });
await both((s) => coldChats[s.name].done(1));
for (const s of sides) {
  const ran = lines(`/scratch/warm-capture-${coldIds[s.name]}.jsonl`);
  assert.equal(ran.length, 1, `${s.name}: ${JSON.stringify(ran)}`);
  assert.notEqual(ran[0].pid, spawned(coldIds[s.name]).pid, `${s.name}: a first message with another model ran in the spare`);
  const all = lines("/scratch/warm-spawns.jsonl").filter((r) => r.session === coldIds[s.name]);
  assert.equal(all.at(-1).model, "claude-fixture-b", `${s.name}: ${JSON.stringify(all)}`);
}
console.log("PASS a first message with another model starts cold on both servers");
for (const s of sides) { warmChats[s.name].close(); coldChats[s.name].close(); }

// 5b. A subagent's thinking and text leave the chat's phase alone: TS hands every `parentToolUseId` event to its Agent
// card before the thinking/streaming transitions (`ws/chat.ts`, `emitNestedChild`) (ppm/30).
const subIds = await both(async (s) => {
  const [st, body] = await s.api("/api/project/warm/chat/sessions", "POST", { providerId: "claude", title: "Subphase" });
  assert.equal(st, 201, JSON.stringify(body));
  return body.data.id;
});
const subChats = await both((s) => openChat(s, "warm", subIds[s.name]));
for (const s of sides) subChats[s.name].send("SUBPHASE");
await both((s) => subChats[s.name].done(1));
const subSeq = await both(async (s) => {
  const seq = subChats[s.name].events
    .filter((e) => ["phase_changed", "text", "thinking"].includes(e.type))
    .map((e) => (e.type === "phase_changed" ? `phase:${e.phase}` : `${e.type}:${e.content}${e.parentToolUseId ? "@sub" : ""}`));
  const from = seq.indexOf("text:lead ");
  assert(from >= 0, `${s.name}: ${JSON.stringify(seq)}`);
  // Only the window the subagent streams in: what follows is how each server reconciles the final message with the
  // streamed text, which this fixture does not keep consistent.
  return seq.slice(from, from + 3);
});
assert.deepEqual(subSeq.ts, ["text:lead ", "thinking:sub-think@sub", "text:sub-text@sub"]);
assert.deepEqual(subSeq.rs, subSeq.ts, `rs ${JSON.stringify(subSeq.rs)} vs ts ${JSON.stringify(subSeq.ts)}`);
console.log("PASS a subagent's thinking and text leave the phase alone on both servers");
for (const s of sides) subChats[s.name].close();

// 5c. A chat's own thinking pick (ppm/30 G10, TS `session_metadata.thinking_budget`): the toggle (`set_thinking`) and a
// message's `thinking` are kept for the chat, shown in `session_state.thinking`, and win over the provider's setting on
// the CLI's command line; a kept CLI started with the other pick is not reused.
const states = (chat) => chat.events.filter((e) => e.type === "session_state");
const lastSpawn = (id) => lines("/scratch/warm-spawns.jsonl").filter((r) => r.session === id).at(-1);
async function newChat(title) {
  const ids = await both(async (s) => {
    const [st, body] = await s.api("/api/project/warm/chat/sessions", "POST", { providerId: "claude", title });
    assert.equal(st, 201, JSON.stringify(body));
    return body.data.id;
  });
  return { ids, chats: await both((s) => openChat(s, "warm", ids[s.name])) };
}
async function greetingThinking(ids) {
  return both(async (s) => {
    const chat = await openChat(s, "warm", ids[s.name]);
    chat.close();
    return states(chat)[0].thinking;
  });
}
const th = await newChat("Thinking pick");
// A new entry's greeting carries no `thinking` (the browser assumes on); a later one says what is in force.
const fresh = await both(async (s) => "thinking" in states(th.chats[s.name])[0]);
assert.deepEqual(fresh, { ts: false, rs: false }, `first greeting has thinking: ${JSON.stringify(fresh)}`);
assert.deepEqual(await greetingThinking(th.ids), { ts: true, rs: true }, "a later greeting says thinking is on");
for (const s of sides) th.chats[s.name].raw({ type: "set_thinking", enabled: false });
await until("both set_thinking answers", () => sides.every((s) => states(th.chats[s.name]).length >= 2));
const toggled = await both(async (s) => states(th.chats[s.name])[1].thinking);
assert.deepEqual(toggled, { ts: false, rs: false }, `set_thinking answer: ${JSON.stringify(toggled)}`);
assert.deepEqual(await greetingThinking(th.ids), { ts: false, rs: false }, "the pick is kept for the chat");
console.log("PASS set_thinking is answered and kept in session_state.thinking on both servers");
for (const s of sides) th.chats[s.name].send("thinking off");
await both((s) => th.chats[s.name].done(1));
const offFlags = await both(async (s) => lastSpawn(th.ids[s.name])?.thinking);
assert.deepEqual(offFlags, { ts: "disabled", rs: "disabled" }, `CLI --thinking with the pick off: ${JSON.stringify(offFlags)}`);
for (const s of sides) th.chats[s.name].raw({ type: "set_thinking", enabled: true });
await until("both set_thinking answers (on)", () => sides.every((s) => states(th.chats[s.name]).length >= 3));
for (const s of sides) th.chats[s.name].send("thinking on");
await both((s) => th.chats[s.name].done(2));
const onRuns = await both(async (s) => lines("/scratch/warm-spawns.jsonl").filter((r) => r.session === th.ids[s.name]).map((r) => r.thinking));
assert.deepEqual(onRuns, { ts: ["disabled", "adaptive"], rs: ["disabled", "adaptive"] }, `CLI per turn: ${JSON.stringify(onRuns)}`);
const thCold = await both(async (s) => th.chats[s.name].events.filter((e) => e.type === "done").map((e) => e.usage?.coldReason ?? null));
assert.deepEqual(thCold.rs, thCold.ts, `cold reasons: rs ${JSON.stringify(thCold.rs)} vs ts ${JSON.stringify(thCold.ts)}`);
console.log(`PASS the thinking pick reaches the CLI and a changed pick starts a new one on both servers (${JSON.stringify(thCold.ts)})`);
for (const s of sides) th.chats[s.name].close();

const flag = await newChat("Thinking flag");
for (const s of sides) flag.chats[s.name].send("flagged", { thinking: false });
await both((s) => flag.chats[s.name].done(1));
const flagFlags = await both(async (s) => lastSpawn(flag.ids[s.name])?.thinking);
assert.deepEqual(flagFlags, { ts: "disabled", rs: "disabled" }, `CLI --thinking from a message's pick: ${JSON.stringify(flagFlags)}`);
assert.deepEqual(await greetingThinking(flag.ids), { ts: false, rs: false }, "a message's pick is kept for the chat");
console.log("PASS a message's thinking pick is kept and reaches the CLI on both servers");
for (const s of sides) flag.chats[s.name].close();
// ppm/31: deleting a chat drops its pick with it (TS `deleteSessionMetadata`), so the same id starts from the provider's.
const deleted = await both(async (s) => {
  const [st, body] = await s.api(C + flag.ids[s.name], "DELETE");
  return [st, body?.data?.deleted === flag.ids[s.name]];
});
assert.deepEqual(deleted, { ts: [200, true], rs: [200, true] }, `delete the flagged chat: ${JSON.stringify(deleted)}`);
await greetingThinking(flag.ids);
assert.deepEqual(await greetingThinking(flag.ids), { ts: true, rs: true }, "a deleted chat's pick is gone");
console.log("PASS deleting a chat drops its thinking pick on both servers");

// ppm/31: `set_thinking` reads `enabled` as JavaScript truthiness, and keeps the pick for a chat that has no row yet
// (TS `setSessionThinking` upserts for any id): a draft chat's socket, before its first message.
const draft = { ts: crypto.randomUUID(), rs: crypto.randomUUID() };
const truthy = await both(async (s) => {
  const chat = await openChat(s, "warm", draft[s.name]);
  const answers = [];
  for (const enabled of [0, 1, "", "yes", null]) {
    const n = states(chat).length;
    chat.raw({ type: "set_thinking", enabled });
    await until(`${s.name} set_thinking ${JSON.stringify(enabled)}`, () => states(chat).length > n);
    answers.push(states(chat).at(-1).thinking);
  }
  chat.raw({ type: "set_thinking", enabled: 0 });
  await until(`${s.name} last set_thinking`, () => states(chat).length > 6);
  chat.close();
  return answers;
});
assert.deepEqual(truthy, { ts: [false, true, false, true, false], rs: [false, true, false, true, false] }, `set_thinking truthiness: ${JSON.stringify(truthy)}`);
await greetingThinking(draft);
assert.deepEqual(await greetingThinking(draft), { ts: false, rs: false }, "a draft chat's pick is kept");
console.log("PASS set_thinking reads enabled as truthiness and keeps a draft chat's pick on both servers");

// 6. Routes outside a live chat.
await same("context usage of an unknown chat", (s) => s.api(C + "eeeeeeee-0000-4000-8000-eeeeeeeeeeee/context-usage"));
await same("side question for an unknown chat", (s) => s.api(C + "eeeeeeee-0000-4000-8000-eeeeeeeeeeee/side-question", "POST", { question: "why" }));

for (const s of sides) chats[s.name].close();
console.log("p15-warm-cli: all checks passed");
