// Paired fixture: the agent-transcript protocol on `/ws/global` (`src/shared/agent-transcript-protocol.ts`), the stream an Agent
// card's or teammate's window reads and the running-agents feed behind the Activity chip. Both servers read the same Claude
// transcripts under $HOME/.claude/projects; every frame a subscription gets must be the same on both.
import { appendFileSync, mkdirSync, renameSync, utimesSync, writeFileSync } from "node:fs";
import { PORTS, call, check, finish, globalEvents, tokens } from "/contracts/basic-lib.mjs";

const PROJECT = "/scratch/agents-proj";
const OTHER = "/scratch/agents-other";
const ROOT = process.env.HOME + "/.claude/projects";
const slug = (p) => p.replace(/[/\\:.]/g, "-");
const SESSION = "sessaaaa0001";
const TEAM = "teamaaaa0001";
const CARD = "toolu_card01";
const sdir = ROOT + "/" + slug(PROJECT) + "/" + SESSION + "/subagents";
const tdir = ROOT + "/" + slug(PROJECT) + "/" + TEAM + "/subagents";
for (const d of [PROJECT, OTHER, sdir, tdir]) mkdirSync(d, { recursive: true });
writeFileSync(ROOT + "/" + slug(PROJECT) + "/" + SESSION + ".jsonl", "");
writeFileSync(ROOT + "/" + slug(PROJECT) + "/" + TEAM + ".jsonl", "");
for (const side of ["ts", "rs"]) {
  for (const [name, path] of [["agents", PROJECT], ["agents-other", OTHER]]) {
    const r = await call(side, "/api/projects", "POST", { path, name });
    check(`project ${name} registered on ${side}`, r.status === 201, r);
  }
}

const iso = (n) => new Date(Date.UTC(2026, 11, 7, 1, 0, n)).toISOString();
const say = (n, text) => JSON.stringify({ type: "assistant", timestamp: iso(n), message: { role: "assistant", content: [{ type: "text", text }] } }) + "\n";
const tool = (n, id, name, input) => JSON.stringify({ type: "assistant", timestamp: iso(n), message: { role: "assistant", content: [{ type: "tool_use", id, name, input }] } }) + "\n";
const result = (n, id, content) => JSON.stringify({ type: "user", timestamp: iso(n), message: { role: "user", content: [{ type: "tool_result", tool_use_id: id, content }] } }) + "\n";
const prompt = (n, text) => JSON.stringify({ type: "user", timestamp: iso(n), message: { role: "user", content: text } }) + "\n";
const old = (path) => utimesSync(path, Date.now() / 1000 - 600, Date.now() / 1000 - 600);
/** A whole-second mtime, so both servers report the same `lastWriteAt`. */
const fresh = (path) => { const s = Math.floor(Date.now() / 1000); utimesSync(path, s, s); };

const a1 = sdir + "/agent-a1.jsonl";
writeFileSync(sdir + "/agent-a1.meta.json", JSON.stringify({ agentType: "general-purpose", toolUseId: CARD, description: "Write the parser" }));
writeFileSync(a1, prompt(0, "Spawn prompt") + say(1, "Reading the parser") + tool(2, "tu_1", "Bash", { command: "ls -la\nsecond line" })
  + result(3, "tu_1", "x".repeat(25_000)) + say(4, "Done reading"));
old(a1);
// A teammate with no card in its team session, and enough steps for three pages.
const m1 = tdir + "/agent-m1.jsonl";
writeFileSync(tdir + "/agent-m1.meta.json", JSON.stringify({ name: "writer", agentType: "writer" }));
writeFileSync(m1, Array.from({ length: 1200 }, (_, i) => say(i % 50, "step " + i)).join(""));
old(m1);

const ev = await globalEvents();
const mine = (side, subId) => ev.out[side].filter((e) => e.subId === subId);
/** Deep key-sorted JSON: the servers may order object keys differently. */
const canon = (v) => JSON.stringify(v, (_, x) => (x && typeof x === "object" && !Array.isArray(x) ? Object.fromEntries(Object.entries(x).sort(([a], [b]) => (a < b ? -1 : 1))) : x));
const until = async (pred, ms = 8000) => { for (let t = 0; t < ms; t += 50) { if (pred()) return true; await Bun.sleep(50); } return pred(); };
const sub = (subId, extra) => ({ type: "agent-transcript:subscribe", subId, projectName: "agents", providerId: "claude", sessionId: SESSION, source: { kind: "card", cardId: CARD }, ...extra });
/** Wait until both sides hold `n` frames for `subId`, then compare them all. */
async function same(label, subId, n) {
  await until(() => mine("ts", subId).length >= n && mine("rs", subId).length >= n);
  const ts = mine("ts", subId), rs = mine("rs", subId);
  check(label, ts.length === n && rs.length === n && canon(ts) === canon(rs), { ts, rs });
  return ts;
}
const lastCursor = (subId) => mine("ts", subId).at(-1)?.cursor;

// Catch-up: one frame, every step of the card's agent, the spawn prompt skipped, a long tool output capped at 20k characters.
ev.send(sub("c1"));
let [first] = await same("subscribe answers the card's catch-up in one frame", "c1", 1);
check("catch-up holds the card's steps, an idle agent reads as not running", first?.events?.length === 4 && first.running === false && first.available === true && !first.more, first);
check("a tool output over 20k characters is truncated", /truncated 5000 chars/.test(JSON.stringify(first?.events ?? [])), first);

// Live: a new line arrives on the next tick; half a line waits for its end; a broken whole line is passed over.
appendFileSync(a1, say(5, "Writing tests"));
await same("an appended line is pushed", "c1", 2);
const half = say(6, "Half written");
appendFileSync(a1, half.slice(0, 40));
await Bun.sleep(1200);
check("a line still being written is not pushed", mine("ts", "c1").length === 2 && mine("rs", "c1").length === 2, { ts: mine("ts", "c1"), rs: mine("rs", "c1") });
appendFileSync(a1, half.slice(40) + '{"type":"assistant","mess\n' + say(7, "After the broken line"));
const [, , third] = await same("the finished line and the one after a broken line are pushed", "c1", 3);
check("the finished line is read whole, the broken one skipped", third?.events?.map((e) => e.ev.content).join("|") === "Half written|After the broken line", third);

// A nested agent (spawned by the card's agent) joins the card's stream once its transcript appears.
const a2 = sdir + "/agent-a2.jsonl";
writeFileSync(a2, prompt(0, "Nested spawn prompt") + say(8, "Nested worker step"));
writeFileSync(sdir + "/agent-a2.meta.json", JSON.stringify({ agentType: "worker", parentAgentId: "a1" }));
const [, , , nested] = await same("a nested agent's transcript joins the card", "c1", 4);
check("the nested agent's steps carry its own key", nested?.events?.[0]?.k === "a2:0:0", nested);

// A transcript that shrinks is read again from the start, every file of the card with it.
// Written beside it and renamed over it, so no tick sees a half-rewritten file.
writeFileSync(a1 + ".new", prompt(0, "Spawn prompt") + say(9, "Started over"));
renameSync(a1 + ".new", a1);
const [, , , , reset] = await same("a shrunk transcript resets the stream", "c1", 5);
check("the reset frame says so and re-reads both files", reset?.reset === true && reset.events.length === 2, reset);

// Resume: the cursor the last frame handed back gives nothing again; a forged one is clamped, never trusted.
const cursor = lastCursor("c1");
ev.send({ type: "agent-transcript:unsubscribe", subId: "c1" });
ev.send(sub("c2", { cursor }));
const [resumed] = await same("a resume from the last cursor", "c2", 1);
check("a resume repeats nothing", resumed?.events?.length === 0, resumed);
ev.send({ type: "agent-transcript:unsubscribe", subId: "c2" });
ev.send(sub("c3", { cursor: { a1: 99_999_999, a2: -4, "../../etc/passwd": 10, x: 1.5 } }));
await same("a forged cursor is clamped to each file and ignores unknown keys", "c3", 1);
ev.send({ type: "agent-transcript:unsubscribe", subId: "c3" });
appendFileSync(a1, say(10, "Not pushed after unsubscribe"));
await Bun.sleep(1000);
check("an unsubscribed stream gets nothing more", mine("ts", "c1").length === 5 && mine("rs", "c1").length === 5, { ts: mine("ts", "c1"), rs: mine("rs", "c1") });

// A teammate's transcript, paged: at most 500 steps a frame, `more` on all but the last.
ev.send(sub("m1", { source: { kind: "member", teamName: TEAM, memberName: "writer" } }));
const pages = await same("a teammate's 1200 steps arrive in three pages", "m1", 3);
check("pages of 500, 500 and 200 with `more` until the last", pages.map((p) => p.events.length + (p.more ? "+" : "")).join(",") === "500+,500+,200", pages.map((p) => p.events.length));
ev.send({ type: "agent-transcript:unsubscribe", subId: "m1" });

// Refusals: never a path from the client, never another project's session.
const refusals = [
  ["e1", "a session of another project", { projectName: "agents-other" }, "not_found"],
  ["e2", "an unknown project", { projectName: "nope" }, "not_found"],
  ["e3", "a malformed session id", { sessionId: "../../x" }, "bad_request"],
  ["e4", "a session with no transcript", { sessionId: "sessmissing01" }, "not_found"],
  ["e5", "a malformed card id", { source: { kind: "card", cardId: "a/b" } }, "bad_request"],
  ["e6", "a card the session never spawned", { source: { kind: "card", cardId: "toolu_none" } }, "not_found"],
  ["e7", "a source that is a path", { source: { kind: "path", path: "/etc/passwd" } }, "bad_request"],
  ["e8", "an unknown provider", { providerId: "gemini" }, "bad_request"],
  ["e9", "a malformed member name", { source: { kind: "member", teamName: TEAM, memberName: "a b" } }, "bad_request"],
  ["e10", "a malformed team name", { source: { kind: "member", teamName: "x", memberName: "writer" } }, "bad_request"],
  ["e11", "a member the team does not have", { source: { kind: "member", teamName: TEAM, memberName: "ghost" } }, "not_found"],
  ["e12", "a team of another project", { projectName: "agents-other", source: { kind: "member", teamName: TEAM, memberName: "writer" } }, "not_found"],
];
for (const [subId, label, extra, code] of refusals) {
  ev.send(sub(subId, extra));
  const [f] = await same(`refused: ${label}`, subId, 1);
  check(`refused with ${code}: ${label}`, f?.type === "agent-transcript:error" && f.code === code, f);
}
ev.send(sub("", {}));
ev.send({ type: "agent-activity:subscribe", subId: "", projectName: "agents", providerId: "claude", sessionId: SESSION });
await Bun.sleep(500);
check("a subscribe with no subId gets no answer", !ev.out.ts.some((e) => e.subId === "") && !ev.out.rs.some((e) => e.subId === ""), ev.out);

// Running agents: the card whose agent wrote in the last 90 s, and a teammate with no card.
appendFileSync(a1, tool(11, "tu_2", "Edit", { file_path: "/x.ts" }));
fresh(a1); fresh(a2);
appendFileSync(m1, say(12, "Writing the summary\nand more"));
fresh(m1);
const act = (subId, sessionId) => ({ type: "agent-activity:subscribe", subId, projectName: "agents", providerId: "claude", sessionId });
const sorted = (f) => f && { ...f, running: [...f.running].sort((a, b) => canon(a) < canon(b) ? -1 : 1) };
ev.send(act("a1", SESSION));
ev.send(act("a2", TEAM));
for (const id of ["a1", "a2"]) await until(() => mine("ts", id).length >= 1 && mine("rs", id).length >= 1);
for (const id of ["a1", "a2"]) check(`running agents for ${id}`, canon(sorted(mine("ts", id)[0])) === canon(sorted(mine("rs", id)[0])), { ts: mine("ts", id)[0], rs: mine("rs", id)[0] });
check("the card is running with its latest step", mine("ts", "a1")[0]?.running?.some((r) => r.cardId === CARD), mine("ts", "a1"));
check("the teammate is running with its latest prose", mine("ts", "a2")[0]?.running?.[0]?.lastStep === "Writing the summary", mine("ts", "a2"));
await until(() => mine("ts", "a1").length >= 2 && mine("rs", "a1").length >= 2, 5000);
check("the running list is pushed again every 3 s", mine("ts", "a1").length >= 2 && mine("rs", "a1").length >= 2, { ts: mine("ts", "a1").length, rs: mine("rs", "a1").length });
ev.send({ type: "agent-activity:unsubscribe", subId: "a1" });
ev.send({ type: "agent-activity:unsubscribe", subId: "a2" });
ev.send(act("a3", "sessmissing01"));
await same("activity for a session with no transcript is refused", "a3", 1);

// ---- Codex: a card is a spawned thread, accepted only once its parent chain reaches the session ----
const CX = (n) => "c5500000-0000-4000-8000-00000000000" + n;
const cxDir = process.env.HOME + "/.codex/sessions/2026/12/07/";
mkdirSync(cxDir, { recursive: true });
const cxFile = (id) => cxDir + "rollout-2026-12-07T01-00-00-" + id + ".jsonl";
const rec = (n, type, payload) => JSON.stringify({ timestamp: iso(n), type, payload }) + "\n";
const cxMeta = (id, parent) => rec(0, "session_meta", { id, cwd: PROJECT, timestamp: iso(0), cli_version: "0.163.0", ...(parent ? { parent_thread_id: parent, source: { subagent: "spawn" } } : {}) });
const cxItem = (n, id, item) => rec(n, "event_msg", { type: "item_completed", thread_id: id, turn_id: "t", item });
const cxSpawn = (n, id, child) => cxItem(n, id, { type: "SubAgentActivity", id: "call_" + child.slice(-2), kind: "started", agent_thread_id: child, agent_path: "/root/worker" });
const cxSay = (n, text) => rec(n, "event_msg", { type: "agent_message", message: text });
writeFileSync(cxFile(CX(1)), cxMeta(CX(1)) + rec(1, "event_msg", { type: "user_message", message: "split the work" }) + cxSpawn(2, CX(1), CX(2)));
writeFileSync(cxFile(CX(2)), cxMeta(CX(2), CX(1)) + cxSay(3, "Child working")
  + cxItem(4, CX(2), { type: "CommandExecution", id: "x1", command: ["/bin/bash", "-lc", "ls"], cwd: PROJECT, aggregated_output: "a\nb", exit_code: 0, status: "completed" })
  + cxSpawn(5, CX(2), CX(3)));
writeFileSync(cxFile(CX(3)), cxMeta(CX(3), CX(2)) + cxSay(6, "Grandchild step"));
// A thread of the same project that the session never spawned.
writeFileSync(cxFile(CX(4)), cxMeta(CX(4)) + cxSay(7, "Unrelated"));
for (const n of [1, 2, 3, 4]) old(cxFile(CX(n)));
const cxSub = (subId, extra) => ({ type: "agent-transcript:subscribe", subId, projectName: "agents", providerId: "codex", sessionId: CX(1), source: { kind: "card", cardId: "subagent-" + CX(2) }, ...extra });
ev.send(cxSub("x1"));
const [cx1] = await same("a Codex card streams its thread and the threads that thread spawned", "x1", 1);
check("the spawned grandchild's steps are keyed by its thread id", cx1?.events?.some((e) => e.k.startsWith(CX(3) + ":")) && cx1?.events?.some((e) => e.k.startsWith(CX(2) + ":")), cx1);
appendFileSync(cxFile(CX(3)), cxSay(8, "Grandchild again"));
await same("a line appended to a spawned thread is pushed", "x1", 2);
appendFileSync(cxFile(CX(2)), rec(9, "compacted", { message: "summary" }) + cxSay(10, "After the compaction"));
const [, , cxReset] = await same("a Codex compaction re-reads the card from the start", "x1", 3);
check("the compaction frame is a reset", cxReset?.reset === true, cxReset);
const cxCursor = lastCursor("x1");
ev.send({ type: "agent-transcript:unsubscribe", subId: "x1" });
check("the Codex cursor names the spawned thread", cxCursor && CX(3) in cxCursor, cxCursor);
ev.send(cxSub("x2", { cursor: cxCursor }));
const [cxResumed] = await same("a Codex resume from the cursor, spawned thread included", "x2", 1);
check("a Codex resume repeats nothing", cxResumed?.events?.length === 0, cxResumed);
ev.send({ type: "agent-transcript:unsubscribe", subId: "x2" });
ev.send(cxSub("x3", { cursor: { [CX(4)]: 0 } }));
const [cxForged] = await same("a Codex cursor naming a thread the session never spawned", "x3", 1);
check("an unrelated thread named in a cursor is not read", !cxForged?.events?.some((e) => e.k.startsWith(CX(4) + ":")), cxForged);
ev.send({ type: "agent-transcript:unsubscribe", subId: "x3" });
const cxRefusals = [
  ["xe1", "a thread the session never spawned", { source: { kind: "card", cardId: "subagent-" + CX(4) } }, "forbidden"],
  ["xe2", "a thread with no rollout", { source: { kind: "card", cardId: "subagent-" + CX(9) } }, "not_found"],
  ["xe3", "a Codex card id that is not a thread", { source: { kind: "card", cardId: CARD } }, "bad_request"],
  ["xe4", "a Codex session of another project", { projectName: "agents-other" }, "not_found"],
];
for (const [subId, label, extra, code] of cxRefusals) {
  ev.send(cxSub(subId, extra));
  const [f] = await same("refused: " + label, subId, 1);
  check("refused with " + code + ": " + label, f?.type === "agent-transcript:error" && f.code === code, f);
}
for (const n of [1, 2, 3]) fresh(cxFile(CX(n)));
ev.send({ type: "agent-activity:subscribe", subId: "xa", projectName: "agents", providerId: "codex", sessionId: CX(1) });
await until(() => mine("ts", "xa").length >= 1 && mine("rs", "xa").length >= 1);
check("Codex running threads", canon(sorted(mine("ts", "xa")[0])) === canon(sorted(mine("rs", "xa")[0])), { ts: mine("ts", "xa")[0], rs: mine("rs", "xa")[0] });
check("both spawned threads read as running", mine("ts", "xa")[0]?.running?.length === 2, mine("ts", "xa"));
ev.send({ type: "agent-activity:unsubscribe", subId: "xa" });

// ---- Antigravity: a card is a subagent conversation, found through the ids each transcript says it spawned ----
const AG = (n) => "a5500000-0000-4000-8000-00000000000" + n;
const agFile = (id) => process.env.HOME + "/.gemini/antigravity/brain/" + id + "/.system_generated/logs/transcript.jsonl";
const step = (i, type, extra) => JSON.stringify({ step_index: i, created_at: iso(i), type, ...extra }) + "\n";
const agInput = (project) => step(0, "USER_INPUT", { content: "Command Working Directory: " + project + "\n<USER_REQUEST>\nsplit it\n</USER_REQUEST>" });
const agSpawn = (i, child) => step(i, "PLANNER_RESPONSE", { tool_calls: [{ name: "invoke_subagent", id: "sub-" + child.slice(-2), args: { Role: "worker", Prompt: "go" } }] })
  + step(i + 1, "GENERIC", { source: "MODEL", content: "Launched subagent conversationId: " + child });
const agChildHead = agInput(PROJECT) + step(1, "PLANNER_RESPONSE", { thinking: " weighing it ", content: "Child working", tool_calls: [{ name: "run_command", id: "rc1", args: { CommandLine: "ls" } }] });
const agWrite = (id, text) => { mkdirSync(agFile(id).replace(/\/[^/]+$/, ""), { recursive: true }); writeFileSync(agFile(id), text); old(agFile(id)); };
agWrite(AG(1), agInput(PROJECT) + agSpawn(1, AG(2)));
agWrite(AG(2), agChildHead + step(2, "GENERIC", { source: "MODEL", content: "a\nb" }) + agSpawn(3, AG(3)));
agWrite(AG(3), step(0, "PLANNER_RESPONSE", { content: "Grandchild step" }));
agWrite(AG(4), agInput(PROJECT) + step(1, "PLANNER_RESPONSE", { content: "Unrelated" }));
const agSub = (subId, extra) => ({ type: "agent-transcript:subscribe", subId, projectName: "agents", providerId: "antigravity", sessionId: AG(1), source: { kind: "card", cardId: "subagent-" + AG(2) }, ...extra });
ev.send(agSub("g1"));
const [ag1] = await same("an Antigravity card streams its conversation and the one it spawned", "g1", 1);
check("the spawned conversation's steps are keyed by its id", ag1?.events?.some((e) => e.k.startsWith(AG(3) + ":")), ag1);
check("the spawn's tool_use and result share the subagent id", ag1?.events?.filter((e) => e.ev.toolUseId === "subagent-" + AG(3)).length === 2, ag1);
appendFileSync(agFile(AG(3)), step(1, "PLANNER_RESPONSE", { content: "Grandchild again" }));
await same("a step appended to a spawned conversation is pushed", "g1", 2);
ev.send({ type: "agent-transcript:unsubscribe", subId: "g1" });
// Resumed just before the run_command result: the parser reads back far enough to pair it with its call.
ev.send(agSub("g2", { cursor: { [AG(2)]: Buffer.byteLength(agChildHead) } }));
const [agWarm] = await same("an Antigravity resume mid-transcript", "g2", 1);
check("a result read after a resume keeps its call's id", agWarm?.events?.some((e) => e.ev.type === "tool_result" && e.ev.toolUseId === "rc1"), agWarm);
ev.send({ type: "agent-transcript:unsubscribe", subId: "g2" });
const agRefusals = [
  ["ge1", "a conversation the session never spawned", { source: { kind: "card", cardId: "subagent-" + AG(4) } }, "forbidden"],
  ["ge2", "a conversation with no transcript", { source: { kind: "card", cardId: "subagent-" + AG(9) } }, "not_found"],
  ["ge3", "an Antigravity session of another project", { projectName: "agents-other" }, "not_found"],
  ["ge4", "an Antigravity session with no transcript", { sessionId: AG(8) }, "not_found"],
];
for (const [subId, label, extra, code] of agRefusals) {
  ev.send(agSub(subId, extra));
  const [f] = await same("refused: " + label, subId, 1);
  check("refused with " + code + ": " + label, f?.type === "agent-transcript:error" && f.code === code, f);
}
ev.send({ type: "agent-activity:subscribe", subId: "ga", projectName: "agents", providerId: "antigravity", sessionId: AG(1) });
const [agAct] = await same("Antigravity running agents", "ga", 1);
check("Antigravity reports no running agents", Array.isArray(agAct?.running) && agAct.running.length === 0, agAct);
ev.send({ type: "agent-activity:unsubscribe", subId: "ga" });
ev.close();

// Caps: 8 subscriptions a socket, 64 a server; a closed socket gives its share back.
const sockets = async (n) => {
  const out = [];
  for (let i = 0; i < n; i++) {
    out.push(await Promise.all(["ts", "rs"].map((side) => new Promise((resolve, reject) => {
      const ws = new WebSocket("ws://127.0.0.1:" + PORTS[side] + "/ws/global?token=" + tokens[side]);
      ws.got = [];
      ws.onmessage = (m) => { try { const e = JSON.parse(m.data); if (e.subId) ws.got.push(e); } catch {} };
      ws.onopen = () => resolve(ws);
      ws.onerror = reject;
    }))));
  }
  return out;
};
const fill = (pairs, prefix) => pairs.forEach(([t, r], i) => { for (let j = 0; j < 9; j++) { const m = JSON.stringify(sub(`${prefix}${i}-${j}`)); t.send(m); r.send(m); } });
const codes = (pairs, side) => pairs.flatMap((p) => p[side === "ts" ? 0 : 1].got.map((e) => e.type === "agent-transcript:error" ? e.code : "ok"));
let pairs = await sockets(8);
fill(pairs, "s");
await until(() => pairs.every(([t, r]) => t.got.length >= 9 && r.got.length >= 9));
const tally = (list) => list.reduce((m, c) => ({ ...m, [c]: (m[c] ?? 0) + 1 }), {});
check("8 sockets of 9 subscribes: 8 each, the 9th refused with limit", canon(tally(codes(pairs, "ts"))) === canon({ ok: 64, limit: 8 }) && canon(tally(codes(pairs, "rs"))) === canon(tally(codes(pairs, "ts"))), { ts: tally(codes(pairs, "ts")), rs: tally(codes(pairs, "rs")) });
const [extra] = await sockets(1);
extra.forEach((w) => w.send(JSON.stringify(sub("over"))));
await until(() => extra.every((w) => w.got.length >= 1));
check("the 65th subscription on the server is refused with limit", extra.every((w) => w.got[0]?.code === "limit"), { ts: extra[0].got, rs: extra[1].got });
pairs.forEach((p) => p.forEach((w) => w.close()));
await Bun.sleep(800);
pairs = await sockets(8);
fill(pairs, "again");
await until(() => pairs.every(([t, r]) => t.got.length >= 9 && r.got.length >= 9));
check("after those sockets close, 64 subscribe again", canon(tally(codes(pairs, "ts"))) === canon({ ok: 64, limit: 8 }) && canon(tally(codes(pairs, "rs"))) === canon({ ok: 64, limit: 8 }), { ts: tally(codes(pairs, "ts")), rs: tally(codes(pairs, "rs")) });
pairs.forEach((p) => p.forEach((w) => w.close()));
extra.forEach((w) => w.close());

finish("p8-agent-transcript");
process.exit(0);
