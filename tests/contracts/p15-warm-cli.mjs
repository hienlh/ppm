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

// 5d. A chat's own model and effort picks (ppm/31 G11, TS `session_metadata.model`/`effort`): `set_model`, `set_effort`
// and a message's picks are kept for the chat, shown in every later greeting and answer, and run every turn.
const pk = await newChat("Model picks");
const pkFirst = await both(async (s) => {
  const g = states(pk.chats[s.name])[0];
  return { hasEffort: "effort" in g, model: g.model ?? null };
});
assert.deepEqual(pkFirst.rs, pkFirst.ts, `first greeting picks: rs ${JSON.stringify(pkFirst.rs)} vs ts ${JSON.stringify(pkFirst.ts)}`);
async function ask(chat, frame, type) {
  const n = chat.events.length;
  chat.raw(frame);
  await until(`${type} answer`, () => chat.events.slice(n).find((e) => e.type === type));
  return chat.events.slice(n).find((e) => e.type === type);
}
const pickAnswers = await both(async (s) => {
  const chat = pk.chats[s.name];
  const out = [];
  out.push((await ask(chat, { type: "set_model" }, "error")).message);
  out.push((await ask(chat, { type: "set_model", model: "" }, "error")).message);
  out.push((await ask(chat, { type: "set_effort", effort: "extra" }, "error")).message);
  const m = await ask(chat, { type: "set_model", model: "claude-sonnet-5-5" }, "session_state");
  out.push([m.model, Object.keys(m).sort().join(",")]);
  const e = await ask(chat, { type: "set_effort", effort: "max" }, "session_state");
  out.push([e.model, e.effort, Object.keys(e).sort().join(",")]);
  return out;
});
assert.deepEqual(pickAnswers.rs, pickAnswers.ts, `pick answers: rs ${JSON.stringify(pickAnswers.rs)} vs ts ${JSON.stringify(pickAnswers.ts)}`);
assert.deepEqual(pickAnswers.ts.slice(0, 3), ["model is required", "model is required", "effort must be one of: low, medium, high, xhigh, max"]);
assert.deepEqual(pickAnswers.ts[4].slice(0, 2), ["claude-sonnet-5-5", "max"]);
console.log("PASS set_model and set_effort are checked, kept and answered alike on both servers");
async function greetingPicks(ids) {
  return both(async (s) => {
    const chat = await openChat(s, "warm", ids[s.name]);
    chat.close();
    const g = states(chat)[0];
    return [g.model ?? null, g.effort ?? null];
  });
}
assert.deepEqual(await greetingPicks(pk.ids), { ts: ["claude-sonnet-5-5", "max"], rs: ["claude-sonnet-5-5", "max"] }, "a reconnect's greeting shows the picks");
for (const s of sides) pk.chats[s.name].send("picked turn");
await both((s) => pk.chats[s.name].done(1));
const pickedRun = await both(async (s) => { const r = lastSpawn(pk.ids[s.name]); return [r?.model, r?.effort]; });
// deviation (docs/deviations.md, "1M context on by default"): with no `context_1m` saved, Rust starts Sonnet 5.5 with
// the 1M window (`[1m]`), TS (`config.context_1m ?? false`) bare. Each side's own value; the picks are the same.
assert.deepEqual(pickedRun, { ts: ["claude-sonnet-5-5", "max"], rs: ["claude-sonnet-5-5[1m]", "max"] }, `CLI picks: ${JSON.stringify(pickedRun)}`);
// The same picks run the next turn too, on the CLI kept from the first.
for (const s of sides) pk.chats[s.name].send("picked again");
await both((s) => pk.chats[s.name].done(2));
const pkCold = await both(async (s) => pk.chats[s.name].events.filter((e) => e.type === "done").map((e) => e.usage?.coldReason ?? null));
assert.deepEqual(pkCold.rs, pkCold.ts, `cold reasons: rs ${JSON.stringify(pkCold.rs)} vs ts ${JSON.stringify(pkCold.ts)}`);
console.log(`PASS the chat's model and effort reach the CLI every turn on both servers (${JSON.stringify(pkCold.ts)})`);
// A message's own model runs its turn and is kept, its effort only when TS accepts it ("extra" is neither run nor kept).
const pm = await newChat("Message picks");
for (const s of sides) pm.chats[s.name].send("message model", { model: "claude-haiku-5-5", effort: "extra" });
await both((s) => pm.chats[s.name].done(1));
const msgRun = await both(async (s) => { const r = lastSpawn(pm.ids[s.name]); return [r?.model, r?.effort]; });
assert.deepEqual(msgRun.rs, msgRun.ts, `CLI picks from a message: rs ${JSON.stringify(msgRun.rs)} vs ts ${JSON.stringify(msgRun.ts)}`);
assert.equal(msgRun.ts[0], "claude-haiku-5-5");
for (const s of sides) pm.chats[s.name].close();
const pmGreeting = await greetingPicks(pm.ids);
assert.deepEqual(pmGreeting.rs, pmGreeting.ts, `a message's picks kept: rs ${JSON.stringify(pmGreeting.rs)} vs ts ${JSON.stringify(pmGreeting.ts)}`);
assert.equal(pmGreeting.ts[0], "claude-haiku-5-5");
console.log(`PASS a message's model runs its turn and is kept on both servers (${JSON.stringify(msgRun.ts)})`);
// A draft chat's message picks are kept before the chat has a row (TS upserts for any id).
const pkDraft = { ts: crypto.randomUUID(), rs: crypto.randomUUID() };
await both(async (s) => {
  const chat = await openChat(s, "warm", pkDraft[s.name]);
  await ask(chat, { type: "set_effort", effort: "low" }, "session_state");
  chat.close();
});
await greetingPicks(pkDraft);
const draftPicks = await greetingPicks(pkDraft);
assert.deepEqual(draftPicks.rs[1], "low", `draft chat's effort: ${JSON.stringify(draftPicks)}`);
assert.deepEqual(draftPicks.rs, draftPicks.ts, `draft greeting: ${JSON.stringify(draftPicks)}`);
console.log("PASS a draft chat's pick is kept on both servers");

// `ready` and `resync` are answered with `session_state`, and mid-turn with the turn so far (`sendTurnEvents`); a socket
// joining a chat mid-turn gets the same replay after its greeting.
const readyKeys = await both(async (s) => {
  const st = await ask(pk.chats[s.name], { type: "ready" }, "session_state");
  return [st.phase, st.model, st.effort, st.thinking, "turnStop" in st];
});
assert.deepEqual(readyKeys.rs, readyKeys.ts, `ready answer: rs ${JSON.stringify(readyKeys.rs)} vs ts ${JSON.stringify(readyKeys.ts)}`);
const replayCmid = { ts: crypto.randomUUID(), rs: crypto.randomUUID() };
for (const s of sides) pk.chats[s.name].send("REPLAY:mid", { clientMessageId: replayCmid[s.name] });
await until("both replay turns held", () => existsSync("/scratch/warm-holding-mid") && lines("/scratch/warm-holding-mid").length >= 2);
await until("both tool results streamed", () => sides.every((s) => pk.chats[s.name].events.some((e) => e.type === "tool_result")));
const shape = (f) => ({
  userMessage: f.userMessage,
  clientMessageId: f.clientMessageId,
  truncated: f.truncated ?? false,
  last: f.events.at(-1)?.streamSeq === f.streamSeq,
  events: f.events.map((e) => ({ type: e.type, content: e.content, toolUseId: e.toolUseId, result: e.result?.output, isError: e.result?.isError })),
});
const replays = await both(async (s) => {
  const chat = pk.chats[s.name];
  const resynced = await ask(chat, { type: "resync" }, "turn_events");
  const joined = await openChat(s, "warm", pk.ids[s.name]);
  await until(`${s.name} joined replay`, () => joined.events.find((e) => e.type === "turn_events"));
  const order = joined.events.map((e) => e.type).slice(0, 2);
  const frame = joined.events.find((e) => e.type === "turn_events");
  return { joined: joined, resync: shape(resynced), join: shape(frame), order, cmid: replayCmid[s.name] };
});
for (const side of ["ts", "rs"]) {
  const r = replays[side];
  assert.equal(r.resync.clientMessageId, r.cmid, `${side} replay names the turn's message`);
  r.resync.clientMessageId = r.join.clientMessageId = "cmid";
}
assert.deepEqual(replays.rs.resync, replays.ts.resync, `resync replay: rs ${JSON.stringify(replays.rs.resync)} vs ts ${JSON.stringify(replays.ts.resync)}`);
assert.deepEqual(replays.rs.join, replays.ts.join, `join replay: rs ${JSON.stringify(replays.rs.join)} vs ts ${JSON.stringify(replays.ts.join)}`);
assert.deepEqual(replays.ts.order, ["session_state", "turn_events"]);
assert.deepEqual(replays.rs.order, replays.ts.order);
assert.equal(replays.ts.resync.userMessage, "REPLAY:mid");
assert(replays.ts.resync.events.some((e) => e.type === "tool_use" && e.result === "hi"), JSON.stringify(replays.ts.resync));
console.log("PASS ready/resync and a mid-turn join replay the turn so far alike on both servers");
writeFileSync("/scratch/warm-release-mid", "");
await both((s) => pk.chats[s.name].done(3));
await until("joined sockets see the done", () => sides.every((s) => replays[s.name].joined.events.some((e) => e.type === "done")));
// The live frames after the replay carry on from it: no tool call is shown twice.
const after = await both(async (s) => replays[s.name].joined.events.filter((e) => e.type === "tool_use" || e.type === "tool_result").length);
assert.deepEqual(after.rs, after.ts, `live tool frames after the replay: ${JSON.stringify(after)}`);
for (const s of sides) { pk.chats[s.name].close(); replays[s.name].joined.close(); }
console.log("PASS the live frames after a replay carry on from it on both servers");

// A nested agent's children past the replay's share (TS `emitNestedChild`, 2,000) go out with no number, so a tab that
// resyncs is never told it already holds them.
const flood = await newChat("Nested flood");
for (const s of sides) flood.chats[s.name].send("NESTFLOOD");
await both((s) => flood.chats[s.name].done(1));
const floodSeqs = await both(async (s) => {
  const ev = flood.chats[s.name].events;
  const kids = ev.filter((e) => e.parentToolUseId === "toolu_flood");
  const numbered = kids.filter((e) => typeof e.streamSeq === "number");
  return { kids: kids.length, numbered: numbered.length, lastNumbered: numbered.at(-1)?.content ?? null, done: ev.find((e) => e.type === "done")?.streamSeq };
});
assert.deepEqual(floodSeqs.rs, floodSeqs.ts, `nested children numbered: rs ${JSON.stringify(floodSeqs.rs)} vs ts ${JSON.stringify(floodSeqs.ts)}`);
assert(floodSeqs.ts.numbered < floodSeqs.ts.kids, `TS leaves some children unnumbered: ${JSON.stringify(floodSeqs.ts)}`);
for (const s of sides) flood.chats[s.name].close();
console.log(`PASS a nested agent's children past the replay's share go out unnumbered on both servers (${JSON.stringify(floodSeqs.ts)})`);

// ppm/36 G12(f): `set_model`, `set_effort` and `set_thinking` between turns end the chat's live CLI at once (TS
// `abortQuery(…, "set_model")`), so nothing answers from it before the next turn, which starts a new one and says why.
const sw = await newChat("Switch between turns");
const swPids = (s) => lines(`/scratch/warm-capture-${sw.ids[s.name]}.jsonl`).map((r) => r.pid);
const swFrames = [
  { type: "set_model", model: "claude-haiku-5-5" },
  { type: "set_effort", effort: "low" },
  { type: "set_thinking", enabled: false },
];
for (const s of sides) sw.chats[s.name].send("before the switch");
await both((s) => sw.chats[s.name].done(1));
for (const [i, frame] of swFrames.entries()) {
  await both((s) => ask(sw.chats[s.name], frame, "session_state"));
  await Bun.sleep(700);
  await same(`side question after ${frame.type} between turns`, (s) => s.api(C + sw.ids[s.name] + "/side-question", "POST", { question: "still there?" }));
  for (const s of sides) sw.chats[s.name].send(`after ${frame.type}`);
  await both((s) => sw.chats[s.name].done(i + 2));
}
const swRuns = await both(async (s) => {
  const p = swPids(s);
  return { turns: p.length, fresh: p.slice(1).map((pid, i) => pid !== p[i]) };
});
assert.deepEqual(swRuns.rs, swRuns.ts, `processes per turn: rs ${JSON.stringify(swRuns.rs)} vs ts ${JSON.stringify(swRuns.ts)}`);
const swCold = await both(async (s) => sw.chats[s.name].events.filter((e) => e.type === "done").map((e) => e.usage?.coldReason ?? null));
assert.deepEqual(swCold.rs, swCold.ts, `cold reasons: rs ${JSON.stringify(swCold.rs)} vs ts ${JSON.stringify(swCold.ts)}`);
for (const s of sides) sw.chats[s.name].close();
console.log(`PASS a pick changed between turns ends the live CLI at once on both servers (${JSON.stringify(swCold.ts)})`);

// ppm/36 G12(b): at each turn's init the CLI is asked what effort it really sends (TS `refreshEffortStatus`): the
// answer goes out as `effort_status` when it changed, every later greeting and answer carries it (with `observed`), and
// `set_model` drops it until the next turn asks again.
const eo = await newChat("Effort observed");
await both(async (s) => {
  await ask(eo.chats[s.name], { type: "set_model", model: "claude-sonnet-5-5" }, "session_state");
  await ask(eo.chats[s.name], { type: "set_effort", effort: "max" }, "session_state");
});
for (const s of sides) eo.chats[s.name].send("observed one");
await both((s) => eo.chats[s.name].done(1));
await Bun.sleep(300);
for (const s of sides) eo.chats[s.name].send("observed two");
await both((s) => eo.chats[s.name].done(2));
await Bun.sleep(300);
const observed = await both(async (s) => {
  const frames = eo.chats[s.name].events.filter((e) => e.type === "effort_status").map((e) => e.status);
  const greeting = await openChat(s, "warm", eo.ids[s.name]);
  greeting.close();
  const ready = await ask(eo.chats[s.name], { type: "ready" }, "session_state");
  const switched = await ask(eo.chats[s.name], { type: "set_model", model: "claude-opus-5-5" }, "session_state");
  return { frames, greeting: states(greeting)[0].effortStatus, ready: ready.effortStatus, switched: switched.effortStatus };
});
assert.deepEqual(observed.rs, observed.ts, `effort status: rs ${JSON.stringify(observed.rs)} vs ts ${JSON.stringify(observed.ts)}`);
assert.equal(observed.ts.frames.length, 1, `TS tells a changed status once: ${JSON.stringify(observed.ts.frames)}`);
assert.deepEqual(observed.ts.greeting?.observed, { requested: "max", applied: "medium", model: "claude-sonnet-5-5" });
assert.equal(observed.ts.switched?.observed, undefined, "set_model drops the CLI's answer");
for (const s of sides) eo.chats[s.name].close();
console.log(`PASS the CLI's reported effort is told and kept alike on both servers (${JSON.stringify(observed.ts.greeting)})`);

// ppm/36 G12(d): a message carrying its own model, effort and thinking while the chat's CLI is alive goes into that CLI
// (TS pushes into the live stream): the turn runs in the same process, and the picks are kept for later turns.
const mp = await newChat("Message picks on a live CLI");
const mpPids = (s) => lines(`/scratch/warm-capture-${mp.ids[s.name]}.jsonl`).map((r) => r.pid);
for (const s of sides) mp.chats[s.name].send("live one");
await both((s) => mp.chats[s.name].done(1));
for (const s of sides) mp.chats[s.name].send("live two", { model: "claude-haiku-5-5", effort: "low", thinking: false });
await both((s) => mp.chats[s.name].done(2));
const mpRuns = await both(async (s) => {
  const p = mpPids(s);
  const spawns = lines("/scratch/warm-spawns.jsonl").filter((r) => r.session === mp.ids[s.name]).map((r) => [r.model ?? null, r.effort ?? null, r.thinking ?? null]);
  const cold = mp.chats[s.name].events.filter((e) => e.type === "done").map((e) => e.usage?.coldReason ?? null);
  return { turns: p.length, same: p[1] === p[0], spawns, cold };
});
assert.deepEqual(mpRuns.rs, mpRuns.ts, `a message's picks on a live CLI: rs ${JSON.stringify(mpRuns.rs)} vs ts ${JSON.stringify(mpRuns.ts)}`);
assert.equal(mpRuns.ts.same, true, `TS runs the turn in the live CLI: ${JSON.stringify(mpRuns.ts)}`);
for (const s of sides) mp.chats[s.name].close();
const mpGreeting = await greetingPicks(mp.ids);
assert.deepEqual(mpGreeting.rs, mpGreeting.ts, `picks kept: rs ${JSON.stringify(mpGreeting.rs)} vs ts ${JSON.stringify(mpGreeting.ts)}`);
assert.deepEqual(mpGreeting.ts, ["claude-haiku-5-5", "low"]);
console.log(`PASS a message's own picks go into the live CLI and are kept on both servers (${JSON.stringify(mpRuns.ts)})`);

// ppm/36 G12 review: a pick changed while background work keeps the chat's CLI alive. TS needs only an idle chat to tear
// that CLI down (`abortQuery`) and the work with it, so the next message, carrying the new model as the web always
// does, runs in a new CLI on it. Rust kept reading the background work and pushed that message into the old CLI.
const bg = await newChat("Pick beside background work");
const bgPids = (s) => lines(`/scratch/warm-capture-${bg.ids[s.name]}.jsonl`).map((r) => r.pid);
for (const s of sides) bg.chats[s.name].send("BGTASK");
await both((s) => bg.chats[s.name].done(1));
await Bun.sleep(300);
await both((s) => ask(bg.chats[s.name], { type: "set_model", model: "claude-haiku-5-5" }, "session_state"));
for (const s of sides) bg.chats[s.name].send("after the switch", { model: "claude-haiku-5-5" });
await both((s) => bg.chats[s.name].done(2));
const bgRuns = await both(async (s) => {
  const p = bgPids(s);
  const spawns = lines("/scratch/warm-spawns.jsonl").filter((r) => r.session === bg.ids[s.name]).map((r) => r.model ?? null);
  const cold = bg.chats[s.name].events.filter((e) => e.type === "done").map((e) => e.usage?.coldReason ?? null);
  return { turns: p.length, same: p[1] === p[0], spawns, cold };
});
assert.deepEqual(bgRuns.rs, bgRuns.ts, `a pick beside background work: rs ${JSON.stringify(bgRuns.rs)} vs ts ${JSON.stringify(bgRuns.ts)}`);
assert.equal(bgRuns.ts.same, false, `TS runs the next turn in a new CLI: ${JSON.stringify(bgRuns.ts)}`);
for (const s of sides) bg.chats[s.name].close();
console.log(`PASS a pick changed beside background work is not lost to the kept CLI on both servers (${JSON.stringify(bgRuns.ts)})`);

// The same pick landing while the CLI runs a follow-up turn of its own (its background task ended after the turn, and
// that turn has written nothing yet, so the chat still reads idle): the next message must not run on the old picks.
const fu = await newChat("Pick during a follow-up turn");
const fuName = (s) => `fu-${s.name}`;
const fuPids = (s) => lines(`/scratch/warm-capture-${fu.ids[s.name]}.jsonl`).map((r) => r.pid);
for (const s of sides) fu.chats[s.name].send(`BGFOLLOW:${fuName(s)}`);
await both((s) => fu.chats[s.name].done(1));
for (const s of sides) writeFileSync(`/scratch/warm-bgdone-${fuName(s)}`, "");
await until("both follow-up turns held", () => sides.every((s) => existsSync(`/scratch/warm-holding-${fuName(s)}`)));
await Bun.sleep(300);
await both((s) => ask(fu.chats[s.name], { type: "set_model", model: "claude-haiku-5-5" }, "session_state"));
for (const s of sides) writeFileSync(`/scratch/warm-release-${fuName(s)}`, "");
await Bun.sleep(800);
const fuDone = await both(async (s) => fu.chats[s.name].events.filter((e) => e.type === "done").length);
for (const s of sides) fu.chats[s.name].send("after the follow-up", { model: "claude-haiku-5-5" });
await both((s) => fu.chats[s.name].done(fuDone[s.name] + 1));
const fuRuns = await both(async (s) => {
  const p = fuPids(s);
  const spawns = lines("/scratch/warm-spawns.jsonl").filter((r) => r.session === fu.ids[s.name]).map((r) => r.model ?? null);
  const cold = fu.chats[s.name].events.filter((e) => e.type === "done").map((e) => e.usage?.coldReason ?? null);
  return { turns: p.length, same: p[p.length - 1] === p[0], spawns, cold };
});
assert.deepEqual(fuRuns.rs, fuRuns.ts, `a pick during a follow-up turn: rs ${JSON.stringify(fuRuns.rs)} vs ts ${JSON.stringify(fuRuns.ts)}`);
for (const s of sides) fu.chats[s.name].close();
console.log(`PASS a pick changed during the CLI's own follow-up turn is kept alike on both servers (${JSON.stringify(fuRuns.ts)})`);

// ppm/36 G12(e): a socket opening a chat whose entry a server-side turn created (here a headless turn the CLI has
// said nothing about yet) gets the greeting of an existing entry, as TS treats any entry it already holds.
const srv = await both(async (s) => {
  const [st, body] = await s.api("/api/project/warm/chat/sessions", "POST", { providerId: "claude", title: "Server turn" });
  assert.equal(st, 201, JSON.stringify(body));
  return body.data.id;
});
const srvSent = await both(async (s) => (await s.api(C + srv[s.name] + "/messages", "POST", { content: "PREINIT:srv" }))[0]);
assert.deepEqual(srvSent, { ts: 202, rs: 202 }, `headless turns: ${JSON.stringify(srvSent)}`);
await until("both server turns held", () => existsSync("/scratch/warm-holding-srv") && lines("/scratch/warm-holding-srv").length >= 2);
const srvChats = await both((s) => openChat(s, "warm", srv[s.name]));
const srvGreeting = await both(async (s) => {
  const g = states(srvChats[s.name])[0];
  // `aiApproved` and `suggestion` are left out: this suite's TS (b22b8718) predates them (next-message suggestions are
  // ported from main, `p89-p`). `runOutcome` is ppm-rs only (ppm/154's run scorecard, `docs/deviations.md`): TS has no
  // scorecard, so its greeting never carries the key. `nextStep` is ppm-rs only too (ppm/155's next-step box): it is sent
  // even when null, because the browser keeps its box while a greeting leaves the key out.
  const unrelated = new Set(["serverTime", "aiApproved", "suggestion", "runOutcome", "nextStep"]);
  return { keys: Object.keys(g).filter((k) => !unrelated.has(k)).sort(), mcpNeedsAuth: g.mcpNeedsAuth ?? null, thinking: g.thinking ?? null };
});
writeFileSync("/scratch/warm-release-srv", "");
await both((s) => srvChats[s.name].done(1));
for (const s of sides) srvChats[s.name].close();
assert.deepEqual(srvGreeting.rs, srvGreeting.ts, `greeting of a server-created entry: rs ${JSON.stringify(srvGreeting.rs)} vs ts ${JSON.stringify(srvGreeting.ts)}`);
assert(srvGreeting.ts.keys.includes("effort") && srvGreeting.ts.keys.includes("thinking"), JSON.stringify(srvGreeting.ts));
console.log(`PASS a server-created entry greets its first socket as an existing one on both servers (${JSON.stringify(srvGreeting.ts)})`);

// ppm/69 G12(h) and (i): the phases a turn goes through before the CLI's first frame, and what the greeting of an
// existing entry (and `ready`) adds. TS goes `initializing` -> `connecting` -> `thinking` at the first system frame
// (here the fixture's `init`) -> `streaming` -> `idle`; and a chat the server holds greets with `queue`, `turnBindings`
// (each turn it started, named by the client id of the message that opened it) and `promptCache` (its cache window,
// and when the last turn ended once one has).
const g12 = await newChat("Greeting facts");
for (const s of sides) g12.chats[s.name].send("hello", { clientMessageId: `g12-${s.name}` });
await both((s) => g12.chats[s.name].done(1));
await Bun.sleep(300);
const g12Phases = await both(async (s) => {
  const out = [];
  for (const e of g12.chats[s.name].events) {
    if (e.type !== "phase_changed") continue;
    if (out.at(-1) !== e.phase) out.push(e.phase);
    if (e.phase === "idle") break;
  }
  return out;
});
// Only up to `thinking` is compared: the fixture answers in one assistant frame with no text_delta, which TS reads as its
// first text (`streaming`) and ppm-rs, which streams from text_delta alone, does not (gaps.md G12 h, kept difference).
assert.deepEqual(g12Phases.rs.slice(0, 3), g12Phases.ts.slice(0, 3), `the phases before the first frame: rs ${JSON.stringify(g12Phases.rs)} vs ts ${JSON.stringify(g12Phases.ts)}`);
assert.equal(g12Phases.rs.at(-1), "idle", JSON.stringify(g12Phases.rs));
assert.deepEqual(g12Phases.ts.slice(0, 3), ["initializing", "connecting", "thinking"], JSON.stringify(g12Phases.ts));
const g12Facts = (g, sentId) => ({
  phase: g.phase,
  queue: g.queue,
  // Whether the key is there, not its content: TS records a turn at the CLI's prompt hook, which the fixture CLI never runs (gaps.md G12 i, kept difference).
  turnBindings: Array.isArray(g.turnBindings),
  promptCache: g.promptCache === null ? null : { keys: Object.keys(g.promptCache).sort(), ttlMs: g.promptCache.ttlMs },
});
const g12Greeting = await both(async (s) => {
  const chat = await openChat(s, "warm", g12.ids[s.name]);
  chat.raw({ type: "ready" });
  await until(`${s.name} ready answer`, () => states(chat).length >= 2);
  chat.close();
  const [greeting, ready] = states(chat);
  return { greeting: g12Facts(greeting, `g12-${s.name}`), ready: g12Facts(ready, `g12-${s.name}`) };
});
assert.deepEqual(g12Greeting.rs, g12Greeting.ts, `greeting facts: rs ${JSON.stringify(g12Greeting.rs)} vs ts ${JSON.stringify(g12Greeting.ts)}`);
assert.deepEqual(g12Greeting.ts.greeting.queue, [], JSON.stringify(g12Greeting.ts));
assert.equal(g12Greeting.rs.greeting.turnBindings, true, JSON.stringify(g12Greeting.rs));
assert.equal(g12Greeting.rs.ready.turnBindings, true, JSON.stringify(g12Greeting.rs));
assert(g12Greeting.ts.ready.promptCache.keys.includes("lastTurnEndedAt"), JSON.stringify(g12Greeting.ts));
for (const s of sides) g12.chats[s.name].close();
console.log(`PASS a turn's phases and an existing entry's queue, turnBindings and promptCache are alike on both servers (${JSON.stringify(g12Phases.ts)})`);

// ppm/36 G12(c): the CLI's live background tasks, the footer's Tasks tab (TS `entry.liveTasks`). Each
// `background_tasks_changed` list goes to the chat's sockets as `background_tasks`, without ambient or id-less entries; a
// socket saying `ready` gets it again; the tab's Stop (`stop_background_task`) asks the live CLI to stop the task, and a
// task no CLI holds is dropped at once; a CLI torn down takes its list with it.
const btFrames = (chat, id) => chat.events.filter((e) => e.type === "background_tasks").map((e) => {
  assert.equal(e.sessionId, id, `background_tasks names its chat: ${JSON.stringify(e)}`);
  const pidless = (v) => v?.replace(/-\d+$/, "-<pid>");
  return e.tasks.map((t) => ({ ...t, taskId: pidless(t.taskId), ...(t.parentTaskId && { parentTaskId: pidless(t.parentTaskId) }) }));
});
async function readyFrames(id, s) {
  const chat = await openChat(s, "warm", id);
  chat.raw({ type: "ready" });
  await until(`${s.name} ready answer`, () => states(chat).length >= 2);
  await Bun.sleep(400);
  chat.close();
  return btFrames(chat, id);
}
const bt = await newChat("Background tasks");
const btName = (s) => `bt-${s.name}`;
const btPid = (s) => lines(`/scratch/warm-capture-${bt.ids[s.name]}.jsonl`)[0].pid;
for (const s of sides) bt.chats[s.name].send(`BGLIST:${btName(s)}`);
await both((s) => bt.chats[s.name].done(1));
await Bun.sleep(300);
const btLive = await both(async (s) => btFrames(bt.chats[s.name], bt.ids[s.name]));
assert.deepEqual(btLive.rs, btLive.ts, `the live list: rs ${JSON.stringify(btLive.rs)} vs ts ${JSON.stringify(btLive.ts)}`);
assert.equal(btLive.ts.length, 1, `TS sends the list once: ${JSON.stringify(btLive.ts)}`);
assert.deepEqual(btLive.ts[0].map((t) => t.taskId), ["bg-<pid>", "ag-<pid>"], JSON.stringify(btLive.ts));
const btReady = await both((s) => readyFrames(bt.ids[s.name], s));
assert.deepEqual(btReady.rs, btReady.ts, `the list a ready socket gets: rs ${JSON.stringify(btReady.rs)} vs ts ${JSON.stringify(btReady.ts)}`);
assert.deepEqual(btReady.ts, btLive.ts, `TS replays the live list: ${JSON.stringify(btReady.ts)}`);
console.log(`PASS the CLI's live background tasks are sent and replayed alike on both servers (${JSON.stringify(btLive.ts)})`);

// Stop from the Tasks tab: the live CLI is asked (no model turn), and its own next list drops the row.
for (const s of sides) bt.chats[s.name].raw({ type: "stop_background_task", taskId: `bg-${btPid(s)}` });
await both((s) => bt.chats[s.name].done(2));
const btStopped = await both(async (s) => ({
  stops: lines("/scratch/warm-stops.jsonl").filter((r) => r.session === bt.ids[s.name]).map((r) => r.task_id === `bg-${btPid(s)}`),
  frames: btFrames(bt.chats[s.name], bt.ids[s.name]).slice(1),
}));
assert.deepEqual(btStopped.rs, btStopped.ts, `a stopped task: rs ${JSON.stringify(btStopped.rs)} vs ts ${JSON.stringify(btStopped.ts)}`);
assert.deepEqual(btStopped.ts, { stops: [true], frames: [[]] }, `TS asks the CLI once and shows its empty list: ${JSON.stringify(btStopped.ts)}`);
const btAfter = await both((s) => readyFrames(bt.ids[s.name], s));
assert.deepEqual(btAfter, { ts: [], rs: [] }, `no list is replayed once it is empty: ${JSON.stringify(btAfter)}`);
// A task the live CLI does not hold (it answers an error): the row is stale and an updated list goes out at once.
for (const s of sides) bt.chats[s.name].raw({ type: "stop_background_task", taskId: "gone-1" });
await until("both stale-row answers", () => sides.every((s) => btFrames(bt.chats[s.name], bt.ids[s.name]).length >= 3));
await Bun.sleep(300);
const btStale = await both(async (s) => ({
  stops: lines("/scratch/warm-stops.jsonl").filter((r) => r.session === bt.ids[s.name]).map((r) => r.task_id.replace(/-\d+$/, "-<pid>")),
  frames: btFrames(bt.chats[s.name], bt.ids[s.name]).slice(2),
}));
assert.deepEqual(btStale.rs, btStale.ts, `a stale row: rs ${JSON.stringify(btStale.rs)} vs ts ${JSON.stringify(btStale.ts)}`);
for (const s of sides) bt.chats[s.name].close();
console.log(`PASS the Tasks tab's Stop asks the live CLI, and a task it does not hold is dropped, alike on both servers (${JSON.stringify(btStale.ts)})`);

// A CLI torn down with tasks still listed (a stop between turns) takes the list with it.
const bd = await newChat("Background tasks torn down");
for (const s of sides) bd.chats[s.name].send(`BGLIST:bd-${s.name}`);
await both((s) => bd.chats[s.name].done(1));
await Bun.sleep(300);
for (const s of sides) bd.chats[s.name].cancel();
await until("both lists emptied", () => sides.every((s) => btFrames(bd.chats[s.name], bd.ids[s.name]).length >= 2), 10000);
await Bun.sleep(300);
const bdFrames = await both(async (s) => btFrames(bd.chats[s.name], bd.ids[s.name]).slice(1));
assert.deepEqual(bdFrames.rs, bdFrames.ts, `a torn-down CLI's list: rs ${JSON.stringify(bdFrames.rs)} vs ts ${JSON.stringify(bdFrames.ts)}`);
assert.deepEqual(bdFrames.ts, [[]], `TS empties the list: ${JSON.stringify(bdFrames.ts)}`);
const bdReady = await both((s) => readyFrames(bd.ids[s.name], s));
assert.deepEqual(bdReady, { ts: [], rs: [] }, `nothing is replayed after the teardown: ${JSON.stringify(bdReady)}`);
for (const s of sides) bd.chats[s.name].close();
console.log("PASS a torn-down CLI's background tasks leave the Tasks tab alike on both servers");

// ppm/36 G12(c2): the shell bar (TS `backgroundShellRegistry`). A background Bash command is registered once its
// `.output` file is found through its process's stdout (TS's spy), with the command, file and tool call; `ready`
// replays the bar; the bar's Stop (`kill_background_shell`) shows `stopping` and asks the live CLI (`stop_task`), the
// CLI's end marks it stopped; the model's own KillShell marks it stopped; a CLI torn down marks every shell stopped.
const regFrames = (chat, id) => chat.events.filter((e) => e.type === "background_registry").map((e) => {
  assert.equal(e.sessionId, id, `background_registry names its chat: ${JSON.stringify(e)}`);
  return e.shells.map((sh) => {
    assert.equal(typeof sh.startedAt, "number", JSON.stringify(sh));
    const { startedAt: _, ...rest } = sh;
    const pidless = (v) => v.replace(/sh-\d+/g, "sh-<pid>").replace(/sh_\d+/g, "sh_<pid>").replace(/-\d+;/g, "-<pid>;")
      .replace(/kill -0 \d+/g, "kill -0 <pid>").replace(id, "<session>");
    return Object.fromEntries(Object.entries(rest).map(([k, v]) => [k, pidless(String(v))]));
  });
});
async function readyShells(id, s) {
  const chat = await openChat(s, "warm", id);
  chat.raw({ type: "ready" });
  await until(`${s.name} ready answer`, () => states(chat).length >= 2);
  await Bun.sleep(400);
  chat.close();
  return regFrames(chat, id);
}
const sh = await newChat("Background shells");
const shPid = (s) => lines(`/scratch/warm-capture-${sh.ids[s.name]}.jsonl`)[0].pid;
for (const s of sides) sh.chats[s.name].send("BGSHELL:s1");
await both((s) => sh.chats[s.name].done(1));
await Bun.sleep(300);
const shLive = await both(async (s) => regFrames(sh.chats[s.name], sh.ids[s.name]).at(-1) ?? null);
assert.deepEqual(shLive.rs, shLive.ts, `the shell bar: rs ${JSON.stringify(shLive.rs)} vs ts ${JSON.stringify(shLive.ts)}`);
assert.deepEqual(shLive.ts, [{ status: "running", shellId: "sh-<pid>", command: "echo bgshell-s1-<pid>; while kill -0 <pid> 2>/dev/null; do sleep 0.1; done",
  outputPath: "/scratch/warm-shells/<session>/tasks/sh-<pid>.output", toolUseId: "toolu_sh_<pid>" }], `TS finds the shell: ${JSON.stringify(shLive.ts)}`);
const shReady = await both((s) => readyShells(sh.ids[s.name], s));
assert.deepEqual(shReady.rs, shReady.ts, `the bar a ready socket gets: rs ${JSON.stringify(shReady.rs)} vs ts ${JSON.stringify(shReady.ts)}`);
assert.deepEqual(shReady.ts, [shLive.ts], `TS replays the bar: ${JSON.stringify(shReady.ts)}`);
console.log(`PASS a background command is found, shown and replayed alike on both servers (${JSON.stringify(shLive.ts)})`);
// ppm/47 G12(j): its output is streamed as `bash_output` after its tool result too, as it runs on in the background.
const bashOut = (chat, toolUseId) => chat.events.filter((e) => e.type === "bash_output" && e.toolUseId === toolUseId)
  .map((e) => ({ content: e.content.replace(/-\d+(-|\n)/g, "-<pid>$1"), lineCount: e.lineCount }));
const shOut = await both(async (s) => bashOut(sh.chats[s.name], `toolu_sh_${shPid(s)}`));
assert.deepEqual(shOut.rs, shOut.ts, `a background command's output: rs ${JSON.stringify(shOut.rs)} vs ts ${JSON.stringify(shOut.ts)}`);
assert.deepEqual(shOut.ts, [{ content: "bgshell-s1-<pid>\n", lineCount: 1 }], `TS streams it: ${JSON.stringify(shOut.ts)}`);
console.log(`PASS a background command's output is streamed alike on both servers (${JSON.stringify(shOut.ts)})`);

const shBefore = await both(async (s) => regFrames(sh.chats[s.name], sh.ids[s.name]).length);
for (const s of sides) sh.chats[s.name].raw({ type: "kill_background_shell", shellId: `sh-${shPid(s)}` });
await both((s) => sh.chats[s.name].done(2));
// A second Stop on a shell no longer running does nothing.
for (const s of sides) sh.chats[s.name].raw({ type: "kill_background_shell", shellId: `sh-${shPid(s)}` });
await Bun.sleep(500);
const shStopped = await both(async (s) => ({
  stops: lines("/scratch/warm-stops.jsonl").filter((r) => r.session === sh.ids[s.name]).map((r) => r.task_id === `sh-${shPid(s)}`),
  statuses: regFrames(sh.chats[s.name], sh.ids[s.name]).slice(shBefore[s.name]).map((f) => f.map((x) => x.status)),
}));
assert.deepEqual(shStopped.rs, shStopped.ts, `the bar's Stop: rs ${JSON.stringify(shStopped.rs)} vs ts ${JSON.stringify(shStopped.ts)}`);
assert.deepEqual(shStopped.ts.statuses.slice(0, 1), [["stopping"]], `TS shows stopping first: ${JSON.stringify(shStopped.ts)}`);
assert.deepEqual(shStopped.ts.statuses.at(-1), ["stopped"], JSON.stringify(shStopped.ts));
const shAfter = await both((s) => readyShells(sh.ids[s.name], s));
assert.deepEqual(shAfter.rs, shAfter.ts, `the bar after a stop: rs ${JSON.stringify(shAfter.rs)} vs ts ${JSON.stringify(shAfter.ts)}`);
for (const s of sides) sh.chats[s.name].close();
console.log(`PASS the shell bar's Stop asks the live CLI and the shell ends alike on both servers (${JSON.stringify(shStopped.ts)})`);

// The model stops a shell itself (KillShell, in a turn the CLI starts on its own).
const ks = await newChat("Background shell killed by the model");
for (const s of sides) ks.chats[s.name].send("BGSHELL:kill1");
await both((s) => ks.chats[s.name].done(2));
await Bun.sleep(300);
// Whether the task's start is announced before or after the file is found is a race on both servers: only the states
// the bar went through are compared.
const ksFrames = await both(async (s) => regFrames(ks.chats[s.name], ks.ids[s.name]).map((f) => f.map((x) => x.status).join())
  .filter((f, i, all) => f && f !== all[i - 1]));
assert.deepEqual(ksFrames.rs, ksFrames.ts, `KillShell: rs ${JSON.stringify(ksFrames.rs)} vs ts ${JSON.stringify(ksFrames.ts)}`);
assert.deepEqual(ksFrames.ts, ["running", "stopped"], JSON.stringify(ksFrames.ts));
for (const s of sides) ks.chats[s.name].close();
console.log(`PASS a shell the model stops with KillShell ends alike on both servers (${JSON.stringify(ksFrames.ts)})`);

// A CLI torn down with a shell still running (a stop between turns) marks it stopped.
const sd = await newChat("Background shell torn down");
for (const s of sides) sd.chats[s.name].send("BGSHELL:s2");
await both((s) => sd.chats[s.name].done(1));
await Bun.sleep(300);
for (const s of sides) sd.chats[s.name].cancel();
await until("both shells stopped", () => sides.every((s) => regFrames(sd.chats[s.name], sd.ids[s.name]).at(-1)?.[0]?.status === "stopped"), 10000);
await Bun.sleep(300);
const sdLast = await both(async (s) => regFrames(sd.chats[s.name], sd.ids[s.name]).at(-1));
assert.deepEqual(sdLast.rs, sdLast.ts, `a torn-down CLI's shells: rs ${JSON.stringify(sdLast.rs)} vs ts ${JSON.stringify(sdLast.ts)}`);
const sdReady = await both((s) => readyShells(sd.ids[s.name], s));
assert.deepEqual(sdReady.rs, sdReady.ts, `the bar after the teardown: rs ${JSON.stringify(sdReady.rs)} vs ts ${JSON.stringify(sdReady.ts)}`);
for (const s of sides) sd.chats[s.name].close();
console.log("PASS a torn-down CLI's shells are marked stopped alike on both servers");

// ppm/47 G12(j): a foreground command's output, streamed from its `.output` file while the card waits: complete lines
// only (a line written in two parts goes out once, whole), the count running on, and nothing after the tool result.
const fo = await newChat("Foreground command output");
for (const s of sides) fo.chats[s.name].send("FGOUT:f1");
await both((s) => fo.chats[s.name].done(1));
await Bun.sleep(300);
const foPid = (s) => lines(`/scratch/warm-capture-${fo.ids[s.name]}.jsonl`)[0].pid;
const foOut = await both(async (s) => {
  const events = fo.chats[s.name].events;
  const result = events.findIndex((e) => e.type === "tool_result" && e.toolUseId === `toolu_fg_${foPid(s)}`);
  return {
    frames: bashOut(fo.chats[s.name], `toolu_fg_${foPid(s)}`),
    afterResult: events.slice(result + 1).filter((e) => e.type === "bash_output").length,
  };
});
assert.deepEqual(foOut.rs, foOut.ts, `a foreground command's output: rs ${JSON.stringify(foOut.rs)} vs ts ${JSON.stringify(foOut.ts)}`);
assert.deepEqual(foOut.ts, { frames: [{ content: "fgout-f1-<pid>-1\n", lineCount: 1 }, { content: "two\n", lineCount: 2 },
  { content: "partial\n", lineCount: 3 }], afterResult: 0 }, `TS streams it: ${JSON.stringify(foOut.ts)}`);
for (const s of sides) fo.chats[s.name].close();
console.log(`PASS a foreground command's output is streamed line by line until its result alike on both servers (${JSON.stringify(foOut.ts.frames)})`);

// ppm/47 G12(k): the bar's Stop when the live CLI cannot stop the shell (`stop_task` fails): the model is asked to call
// KillShell, in a turn of its own that no device shows as a message, once however often Stop is pressed.
const kr = await newChat("Background shell the CLI cannot stop");
const krPid = (s) => lines(`/scratch/warm-capture-${kr.ids[s.name]}.jsonl`)[0].pid;
for (const s of sides) kr.chats[s.name].send("BGSHELL:refuse1");
await both((s) => kr.chats[s.name].done(1));
await Bun.sleep(300);
const krBefore = await both(async (s) => regFrames(kr.chats[s.name], kr.ids[s.name]).length);
for (const s of sides) kr.chats[s.name].raw({ type: "kill_background_shell", shellId: `sh-${krPid(s)}` });
await Bun.sleep(100);
for (const s of sides) kr.chats[s.name].raw({ type: "kill_background_shell", shellId: `sh-${krPid(s)}` });
await both((s) => kr.chats[s.name].done(2));
for (const s of sides) kr.chats[s.name].raw({ type: "kill_background_shell", shellId: `sh-${krPid(s)}` });
await Bun.sleep(700);
const krSeen = await both(async (s) => {
  const events = kr.chats[s.name].events;
  return {
    stops: lines("/scratch/warm-stops.jsonl").filter((r) => r.session === kr.ids[s.name]).map((r) => r.task_id === `sh-${krPid(s)}`),
    turns: lines(`/scratch/warm-capture-${kr.ids[s.name]}.jsonl`).map((r) => r.content.split("\n").at(-1).replace(/sh-\d+/g, "sh-<pid>")),
    statuses: regFrames(kr.chats[s.name], kr.ids[s.name]).slice(krBefore[s.name]).map((f) => f.map((x) => x.status).join())
      .filter((f, i, all) => f !== all[i - 1]),
    shown: events.filter((e) => (e.type === "user_message" && String(e.content).includes("KillShell"))
      || (e.type === "queue_state" && JSON.stringify(e.queue).includes("KillShell"))).length,
    killShell: events.filter((e) => e.type === "tool_use" && e.tool === "KillShell").length,
    dones: events.filter((e) => e.type === "done").length,
  };
});
assert.deepEqual(krSeen.rs, krSeen.ts, `KillShell when stop_task fails: rs ${JSON.stringify(krSeen.rs)} vs ts ${JSON.stringify(krSeen.ts)}`);
assert.deepEqual(krSeen.ts, { stops: [true], turns: ["BGSHELL:refuse1",
  'Call the KillShell tool with task_id "sh-<pid>" to stop that background command, then reply with just "Stopped.".'],
  statuses: ["stopping", "stopped"], shown: 0, killShell: 1, dones: 2 }, `TS asks the model once: ${JSON.stringify(krSeen.ts)}`);
for (const s of sides) kr.chats[s.name].close();
console.log(`PASS a shell the live CLI cannot stop is stopped by the model's KillShell alike on both servers (${JSON.stringify(krSeen.ts)})`);

// ppm/48: the queue's edit and delete (`queue_take_back`). A message queued behind the running turn comes back to the
// asking socket alone (`queue_taken_back` with its text, which its composer takes), and leaves every device's queue
// (`queue_state`); one the live CLI was given is asked back (`cancel_async_message`), and one it started reading, or an
// id the queue does not hold, is refused. After a Stop every entry is PPM's again and comes back without the CLI.
const qt = await newChat("Queue take-back");
for (const s of sides) qt.chats[s.name].send("HOLD:qt1");
await until("both take-back turns held", () => existsSync("/scratch/warm-holding-qt1") && lines("/scratch/warm-holding-qt1").length >= 2);
const qtOther = await both((s) => openChat(s, "warm", qt.ids[s.name]));
const queueOf = (chat) => chat.events.filter((e) => e.type === "queue_state").at(-1)?.queue ?? [];
const qtIds = { ts: [], rs: [] };
const qtNamed = (s, v) => (qtIds[s.name].includes(v) ? `<id${qtIds[s.name].indexOf(v)}>` : v);
const qtTaken = (s, chat) => chat.events.filter((e) => e.type === "queue_taken_back").map((e) => ({ ...e, id: qtNamed(s, e.id) }));
const qtQueue = (s, chat) => queueOf(chat).map((e) => ({ id: qtNamed(s, e.id), content: e.content }));
const qtCancels = (s) => lines("/scratch/warm-async-cancels.jsonl").filter((r) => r.session === qt.ids[s.name])
  .map((r) => ({ id: qtNamed(s, r.uuid), cancelled: r.cancelled }));
async function qtQueueOne(content, extra) {
  for (const s of sides) qt.chats[s.name].send(content, extra);
  await until(`both queued ${content}`, () => sides.every((s) => queueOf(qt.chats[s.name]).some((e) => e.content === content)));
  for (const s of sides) qtIds[s.name].push(queueOf(qt.chats[s.name]).find((e) => e.content === content).id);
}
// `cancels` is what the CLI was asked to give back: both servers push every queued message into the CLI at once.
async function qtTakeBack(label, id, viaCli = true) {
  const before = await both(async (s) => qtTaken(s, qt.chats[s.name]).length);
  for (const s of sides) qt.chats[s.name].raw({ type: "queue_take_back", id: id(s) });
  await until(`both answered ${label}`, () => sides.every((s) => qtTaken(s, qt.chats[s.name]).length > before[s.name]));
  await Bun.sleep(300);
  const got = await both(async (s) => ({
    asker: qtTaken(s, qt.chats[s.name]).slice(before[s.name]),
    other: qtTaken(s, qtOther[s.name]),
    queue: qtQueue(s, qtOther[s.name]),
    cancels: viaCli ? qtCancels(s) : undefined,
  }));
  assert.deepEqual(got.rs, got.ts, `${label}: rs ${JSON.stringify(got.rs)} vs ts ${JSON.stringify(got.ts)}`);
  console.log(`PASS ${label} alike on both servers (${JSON.stringify(got.ts)})`);
  return got.ts;
}
// A message queued as the composer queues it: the CLI was given it at once (ppm/49, gaps.md G17 a) and gives it back,
// whole, out of the queue.
await qtQueueOne("edit me", { queued: true });
const qtA = await qtTakeBack("a queued message taken back", (s) => qtIds[s.name][0]);
assert.deepEqual(qtA.asker, [{ type: "queue_taken_back", id: "<id0>", content: "edit me", imageCount: 0 }]);
assert.deepEqual([qtA.other, qtA.queue], [[], []], JSON.stringify(qtA));
assert.deepEqual(qtA.cancels, [{ id: "<id0>", cancelled: true }], JSON.stringify(qtA));
// One the CLI was handed to read next: the CLI gives it back.
await qtQueueOne("edit next", { priority: "next" });
const qtB = await qtTakeBack("a message the CLI holds taken back", (s) => qtIds[s.name][1]);
assert.deepEqual(qtB.asker, [{ type: "queue_taken_back", id: "<id1>", content: "edit next", imageCount: 0 }]);
assert.deepEqual(qtB.cancels.at(-1), { id: "<id1>", cancelled: true }, JSON.stringify(qtB));
// One the CLI has started reading stays, and the asker is told so.
await qtQueueOne("STARTED:c", { priority: "next" });
const qtC = await qtTakeBack("a message the CLI started reading", (s) => qtIds[s.name][2]);
assert.deepEqual(qtC.asker, [{ type: "queue_taken_back", id: "<id2>", error: "The AI has already started reading it" }]);
assert.deepEqual(qtC.queue, [{ id: "<id2>", content: "STARTED:c" }], JSON.stringify(qtC));
assert.deepEqual(qtC.cancels.at(-1), { id: "<id2>", cancelled: false }, JSON.stringify(qtC));
// An id the queue does not hold.
const qtD = await qtTakeBack("an unknown queue id", () => "eeeeeeee-0000-4000-8000-eeeeeeeeeeee");
assert.deepEqual(qtD.asker, [{ type: "queue_taken_back", id: "eeeeeeee-0000-4000-8000-eeeeeeeeeeee", error: "The AI has already started reading it" }]);
// A Stop keeps the entry, paused; it then comes back with no turn running, and nothing runs it. The stopped turn ends
// with `done` and then idle on both servers (ppm/49, gaps.md G17 b).
const qtStopAt = await both(async (s) => qt.chats[s.name].events.length);
for (const s of sides) qt.chats[s.name].cancel();
await until("both take-back turns stopped", () => sides.every((s) => qt.chats[s.name].events.slice(qtStopAt[s.name])
  .some((e) => e.type === "phase_changed" && e.phase === "idle")), 10000);
await Bun.sleep(500);
const qtStop = await both(async (s) => qt.chats[s.name].events.slice(qtStopAt[s.name])
  .filter((e) => e.type === "done" || (e.type === "phase_changed" && e.phase === "idle"))
  .map((e) => (e.type === "done" ? { type: "done", resultSubtype: e.resultSubtype ?? null } : "idle")));
assert.deepEqual(qtStop.rs, qtStop.ts, `a mid-turn Stop's end: rs ${JSON.stringify(qtStop.rs)} vs ts ${JSON.stringify(qtStop.ts)}`);
assert.deepEqual(qtStop.ts, [{ type: "done", resultSubtype: null }, "idle"], JSON.stringify(qtStop.ts));
console.log(`PASS a mid-turn Stop ends with done then idle on both servers (${JSON.stringify(qtStop.ts)})`);
const qtE = await qtTakeBack("a paused message taken back after a Stop", (s) => qtIds[s.name][2]);
assert.deepEqual(qtE.asker, [{ type: "queue_taken_back", id: "<id2>", content: "STARTED:c", imageCount: 0 }]);
assert.deepEqual([qtE.other, qtE.queue], [[], []], JSON.stringify(qtE));
writeFileSync("/scratch/warm-release-qt1", "");
await Bun.sleep(500);
const qtRan = await both(async (s) => lines(`/scratch/warm-capture-${qt.ids[s.name]}.jsonl`).map((r) => r.content.split("\n").at(-1)));
assert.deepEqual(qtRan.rs, qtRan.ts, `turns run: rs ${JSON.stringify(qtRan.rs)} vs ts ${JSON.stringify(qtRan.ts)}`);
assert.deepEqual(qtRan.ts, ["HOLD:qt1"], `no message taken back ever ran: ${JSON.stringify(qtRan.ts)}`);
for (const s of sides) { qt.chats[s.name].close(); qtOther[s.name].close(); }
console.log("PASS no message taken back reaches the CLI as a turn on either server");

// 7. A chat that runs in a git worktree of its own (ppm/46, G12 c3): the first message asks for one (`worktree`), the CLI is
// started with `--worktree <name>` once, the chat is told where it works (`session_worktree`, again on `ready`), the
// record is kept (`session_worktrees`) and the chat list carries it. Each server gets a repository and a name of its own,
// so the two sides never meet: both append the exclude line by reading the file first, and sharing one repository let the
// two first messages race to two lines. Frames and rows are compared with the name, folder and id masked.
const wtProj = (s) => "/scratch/warm-wt-proj-" + s.name;
for (const s of sides) {
  mkdirSync(wtProj(s), { recursive: true });
  for (const args of [["init", "-q"], ["-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-q", "--allow-empty", "-m", "init"]]) {
    const r = Bun.spawnSync(["git", "-C", wtProj(s), ...args]);
    assert.equal(r.exitCode, 0, r.stderr.toString());
  }
  assert.equal((await s.api("/api/projects", "POST", { name: "warmwt", path: wtProj(s) }))[0], 201);
}
const wtName = (s) => "chat-wt-" + s.name;
const wtPath = (s) => wtProj(s) + "/.claude/worktrees/" + wtName(s);
const wtMasked = {};
const mask = (s, v) => JSON.parse(JSON.stringify(v).replaceAll(wtProj(s), "<proj>").replaceAll(wtName(s), "<name>").replaceAll(wtMasked[s.name] ?? "-", "<id>"));
const wtNew = async (label) => {
  const made = await both(async (s) => {
    const [st, body] = await s.api("/api/project/warmwt/chat/sessions", "POST", { providerId: "claude", title: label });
    assert.equal(st, 201, JSON.stringify(body));
    return body.data.id;
  });
  const opened = await both((s) => openChat(s, "warmwt", made[s.name]));
  return { made, opened };
};
const wtFrames = (chat) => chat.events.filter((e) => e.type === "session_worktree");
const wtSpawns = (id) => lines("/scratch/warm-spawns.jsonl").filter((r) => r.session === id);
const WT_FRAME = { type: "session_worktree", sessionId: "<id>", worktree: { name: "<name>", path: "<proj>/.claude/worktrees/<name>", branch: "worktree-<name>" } };

// 7a. A new chat asks for a worktree on its first message.
const wt1 = await wtNew("worktree");
for (const s of sides) wtMasked[s.name] = wt1.made[s.name];
for (const s of sides) wt1.opened[s.name].send("first", { worktree: wtName(s) });
await both((s) => wt1.opened[s.name].done(1));
for (const s of sides) {
  const spawn = wtSpawns(wt1.made[s.name]);
  assert.equal(spawn.length, 1, s.name + ": " + JSON.stringify(spawn));
  assert.equal(spawn[0].worktree, wtName(s), s.name + ": the first spawn did not carry --worktree");
  assert.equal(spawn[0].cwd, wtPath(s), s.name + ": " + JSON.stringify(spawn[0]));
}
console.log("PASS both servers started the new chat's CLI with --worktree <name>");
const frames1 = await both(async (s) => wtFrames(wt1.opened[s.name]).map((f) => mask(s, f)));
assert.deepEqual(frames1.rs, frames1.ts, "session_worktree frames: rs " + JSON.stringify(frames1.rs) + " vs ts " + JSON.stringify(frames1.ts));
assert.deepEqual(frames1.ts[0], WT_FRAME);
console.log("PASS both servers told the chat which worktree it runs in");

// 7b. The next turn goes into the same process, and a later message's `worktree` changes nothing.
for (const s of sides) wt1.opened[s.name].send("second", { worktree: "chat-wt-late-" + s.name });
await both((s) => wt1.opened[s.name].done(2));
for (const s of sides) {
  const id = wt1.made[s.name];
  const p = lines("/scratch/warm-capture-" + id + ".jsonl").map((r) => r.pid);
  assert.equal(p.length, 2, s.name + ": " + JSON.stringify(p));
  assert.equal(p[1], p[0], s.name + ": the worktree flag made the kept CLI a stranger to the second turn");
  assert.equal(wtSpawns(id).length, 1, s.name + ": a second CLI was started");
}
console.log("PASS both servers kept the worktree chat's process for its next turn");
const frames2 = await both(async (s) => wtFrames(wt1.opened[s.name]).map((f) => mask(s, f)));
assert.deepEqual(frames2.rs, frames2.ts, "session_worktree frames after turn 2: rs " + JSON.stringify(frames2.rs) + " vs ts " + JSON.stringify(frames2.ts));
assert(frames2.ts.every((f) => f.worktree.name === "<name>"), JSON.stringify(frames2.ts));

// 7c. A socket that joins later is told on `ready`.
const wtLate = await both((s) => openChat(s, "warmwt", wt1.made[s.name]));
for (const s of sides) wtLate[s.name].raw({ type: "ready" });
await until("both greeted the late socket's ready", () => sides.every((s) => wtFrames(wtLate[s.name]).length >= 1));
const lateFrames = await both(async (s) => wtFrames(wtLate[s.name]).map((f) => mask(s, f)));
assert.deepEqual(lateFrames.rs, lateFrames.ts, "ready replay: rs " + JSON.stringify(lateFrames.rs) + " vs ts " + JSON.stringify(lateFrames.ts));
assert.deepEqual(lateFrames.ts, [WT_FRAME]);
for (const s of sides) wtLate[s.name].close();
console.log("PASS both servers replayed the worktree on ready");

// 7d. The chat list carries it (null for a chat with none), and the record is kept once.
const wtPlain = await wtNew("no worktree");
for (const s of sides) wtPlain.opened[s.name].send("plain");
await both((s) => wtPlain.opened[s.name].done(1));
const listed = await both(async (s) => {
  const [st, body] = await s.api("/api/project/warmwt/chat/sessions");
  assert.equal(st, 200, JSON.stringify(body));
  const row = (id) => body.data.sessions.find((r) => r.id === id);
  return { worktree: mask(s, row(wt1.made[s.name]).worktree), plain: row(wtPlain.made[s.name]).worktree };
});
assert.deepEqual(listed.rs, listed.ts, "chat list: rs " + JSON.stringify(listed.rs) + " vs ts " + JSON.stringify(listed.ts));
assert.deepEqual(listed.ts, { worktree: WT_FRAME.worktree, plain: null });
const wtRows = await both(async (s) => {
  const db = new Database(join(s.home, s.dbFile), { readonly: true });
  try {
    return db.query("SELECT session_id, project_path, path, branch FROM session_worktrees ORDER BY session_id").all().map((r) => mask(s, r));
  } finally { db.close(); }
});
assert.deepEqual(wtRows.rs, wtRows.ts, "session_worktrees: rs " + JSON.stringify(wtRows.rs) + " vs ts " + JSON.stringify(wtRows.ts));
assert.deepEqual(wtRows.ts, [{ session_id: "<id>", project_path: "<proj>", path: "<proj>/.claude/worktrees/<name>", branch: "worktree-<name>" }]);
console.log("PASS both servers listed the worktree and kept one row for it");

// 7e. The chat's history is read from the worktree's folder.
const wtHistory = await both(async (s) => {
  const [st, body] = await s.api("/api/project/warmwt/chat/sessions/" + wt1.made[s.name] + "/messages?providerId=claude");
  assert.equal(st, 200, JSON.stringify(body));
  return body.data.messages.map((m) => [m.role, typeof m.content === "string" ? m.content : JSON.stringify(m.content).slice(0, 60)]);
});
assert.deepEqual(wtHistory.rs, wtHistory.ts, "history: rs " + JSON.stringify(wtHistory.rs) + " vs ts " + JSON.stringify(wtHistory.ts));
assert(wtHistory.ts.length >= 4, "the worktree chat's two turns are read back: " + JSON.stringify(wtHistory.ts));
console.log("PASS both servers read the worktree chat's history");

// 7f. The project keeps its worktrees out of Source Control: one line in the repository's own exclude file, however many chats.
const excludeCount = (s) => readFileSync(wtProj(s) + "/.git/info/exclude", "utf8").split("\n").filter((l) => l === "/.claude/worktrees/").length;
await until("the exclude line", () => sides.every((s) => excludeCount(s) >= 1));
for (const s of sides) assert.equal(excludeCount(s), 1, s.name);
console.log("PASS the project's worktrees are excluded from git once");

// 7g. A name PPM does not make is ignored: no flag, no worktree.
const wtBad = await wtNew("bad name");
for (const s of sides) wtBad.opened[s.name].send("x", { worktree: "../evil" });
await both((s) => wtBad.opened[s.name].done(1));
for (const s of sides) {
  const spawn = wtSpawns(wtBad.made[s.name]);
  assert.equal(spawn.length, 1, s.name + ": " + JSON.stringify(spawn));
  assert.equal(spawn[0].worktree, null, s.name + ": a refused name reached the CLI");
  assert.deepEqual(wtFrames(wtBad.opened[s.name]), [], s.name + ": a refused name was reported as a worktree");
}
console.log("PASS both servers ignored a worktree name PPM does not make");
for (const s of sides) for (const c of [wt1.opened[s.name], wtPlain.opened[s.name], wtBad.opened[s.name]]) c.close();

// 6. Routes outside a live chat.
await same("context usage of an unknown chat", (s) => s.api(C + "eeeeeeee-0000-4000-8000-eeeeeeeeeeee/context-usage"));
await same("side question for an unknown chat", (s) => s.api(C + "eeeeeeee-0000-4000-8000-eeeeeeeeeeee/side-question", "POST", { question: "why" }));

for (const s of sides) chats[s.name].close();
console.log("p15-warm-cli: all checks passed");
