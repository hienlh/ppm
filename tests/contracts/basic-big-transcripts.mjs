// Paired fixture: Claude chat history from transcripts past 50 MiB (and one under 5 MiB), with and
// without a compaction, written the way Claude Code writes them. Both sides must answer GET
// /messages with the same pages, the reference through the SDK's getSessionMessages over the tail
// of the file (claude-transcript-tail.ts).
import { mkdirSync, openSync, writeSync, closeSync, statSync } from "node:fs";
import { Database } from "bun:sqlite";
import { compare, compareSides, comparePaths, call, check, finish, maskPaths, HOMES } from "/contracts/basic-lib.mjs";

const roots = { ts: "/scratch/big-transcripts/ts/proj", rs: "/scratch/big-transcripts/rs/proj" };
for (const p of Object.values(roots)) mkdirSync(p, { recursive: true });
maskPaths("/scratch/big-transcripts/ts/", "/scratch/big-transcripts/rs/");
const statusOnly = ({ status, type }) => ({ status, type });
await compareSides("add project", "/api/projects", "POST", { ts: { path: roots.ts, name: "proj" }, rs: { path: roots.rs, name: "proj" } }, { normalize: statusOnly });
const projectsDir = "/scratch/home/.claude/projects/";
const slugOf = (side) => roots[side].replace(/[^a-zA-Z0-9]/g, "-");

const MiB = 1024 * 1024;
const PAD = "x".repeat(256 * 1024 - 64);

/** Writes one transcript to both sides, a record at a time, keeping the parent chain. */
function writer(id) {
  const fds = {};
  for (const side of ["ts", "rs"]) {
    mkdirSync(projectsDir + slugOf(side), { recursive: true });
    fds[side] = openSync(projectsDir + slugOf(side) + "/" + id + ".jsonl", "w");
  }
  let clock = Date.parse("2026-11-01T08:00:00.000Z");
  let counter = 0;
  let bytes = 0;
  const w = {
    last: null,
    uuid: () => id.slice(0, 8) + "-0000-4000-8000-" + String(++counter).padStart(12, "0"),
    put(record) {
      for (const side of ["ts", "rs"]) {
        const line = JSON.stringify({ isSidechain: false, userType: "external", cwd: roots[side], sessionId: id, version: "2.1.300", gitBranch: "main", ...record }) + "\n";
        writeSync(fds[side], line);
        if (side === "ts") bytes += Buffer.byteLength(line);
      }
      return record.uuid;
    },
    rec(type, extra) {
      const uuid = extra.uuid ?? w.uuid();
      const parentUuid = "parentUuid" in extra ? extra.parentUuid : w.last;
      w.put({ parentUuid, type, uuid, timestamp: new Date((clock += 1000)).toISOString(), ...extra, uuid });
      w.last = uuid;
      return uuid;
    },
    prompt: (text, extra = {}) => w.rec("user", { message: { role: "user", content: text }, promptId: w.uuid(), ...extra }),
    reply: (msgId, blocks, extra = {}) => w.rec("assistant", { message: { id: msgId, type: "message", role: "assistant", model: "claude-opus-5-5", content: blocks, stop_reason: null, usage: { input_tokens: 1, output_tokens: 1 } }, ...extra }),
    result: (toolId, content, extra = {}) => w.rec("user", { message: { role: "user", content: [{ tool_use_id: toolId, type: "tool_result", content }] }, ...extra }),
    size: () => bytes,
    close() { for (const fd of Object.values(fds)) closeSync(fd); },
  };
  return w;
}

/** Turns with a 256 KiB tool output each until the file passes `target` bytes. */
function history(w, target, label) {
  let n = 0;
  while (w.size() < target) {
    n++;
    w.prompt(`${label} question ${n}`);
    const call = w.reply(`msg_${label}_${n}a`, [{ type: "tool_use", id: `toolu_${label}_${n}`, name: "Bash", input: { command: `echo ${n}` } }]);
    w.result(`toolu_${label}_${n}`, PAD, { sourceToolAssistantUUID: call });
    w.reply(`msg_${label}_${n}b`, [{ type: "text", text: `${label} answer ${n}` }]);
  }
}

function boundary(w, meta) {
  return w.rec("system", { parentUuid: null, logicalParentUuid: w.last, subtype: "compact_boundary", content: "Conversation compacted", level: "info", compactMetadata: { trigger: "auto", preTokens: 386448, postTokens: 19508, durationMs: 76519, ...meta } });
}

function summary(w, boundaryUuid, extra = {}) {
  return w.rec("user", { parentUuid: boundaryUuid, isCompactSummary: true, isVisibleInTranscriptOnly: true, message: { role: "user", content: "This session is being continued from a previous conversation. Summary." }, ...extra });
}

/** What follows a compaction: parallel calls on a branch, a queued command, a task notification. */
function recent(w, label) {
  w.prompt(`${label} after the compaction`);
  const a1 = w.reply(`msg_${label}_par`, [{ type: "tool_use", id: `toolu_${label}_x`, name: "Grep", input: { pattern: "a" } }]);
  const a2 = w.reply(`msg_${label}_par`, [{ type: "tool_use", id: `toolu_${label}_y`, name: "Grep", input: { pattern: "b" } }]);
  w.result(`toolu_${label}_x`, [{ type: "text", text: "first result" }], { sourceToolAssistantUUID: a1 });
  // The second result hangs off the second call too: a branch the chain walk does not take.
  w.result(`toolu_${label}_y`, "second result", { parentUuid: a2, sourceToolAssistantUUID: a2 });
  w.reply(`msg_${label}_after`, [{ type: "thinking", thinking: "weighing", signature: "s" }, { type: "text", text: `${label} both searched` }]);
  const task = w.reply(`msg_${label}_task`, [{ type: "tool_use", id: `toolu_${label}_task`, name: "TaskCreate", input: { subject: `${label} the task` } }]);
  w.result(`toolu_${label}_task`, "Task #1 created successfully: the task", { sourceToolAssistantUUID: task });
  const update = w.reply(`msg_${label}_upd`, [{ type: "tool_use", id: `toolu_${label}_upd`, name: "TaskUpdate", input: { taskId: "1", status: "in_progress" } }]);
  w.result(`toolu_${label}_upd`, "Updated task #1 status", { sourceToolAssistantUUID: update });
  const write = w.reply(`msg_${label}_write`, [{ type: "tool_use", id: `toolu_${label}_write`, name: "Write", input: { file_path: `/tmp/${label}-notes.md`, content: "notes" } }]);
  w.result(`toolu_${label}_write`, "File created successfully", { sourceToolAssistantUUID: write });
  w.rec("attachment", { attachment: { type: "queued_command", prompt: `${label} typed while busy`, commandMode: "prompt" } });
  w.reply(`msg_${label}_queued`, [{ type: "text", text: `${label} answering the queued one` }]);
  w.prompt(`<task-notification>\n<task-id>t1</task-id>\n<status>completed</status>\n</task-notification>`, { origin: { kind: "task-notification" } });
  w.reply(`msg_${label}_ack`, [{ type: "text", text: "No response requested." }]);
  w.prompt(`${label} last question`);
  w.reply(`msg_${label}_end`, [{ type: "text", text: `${label} last answer` }]);
}

const ids = {
  preserved: "a1000000-0000-4000-8000-000000000001",
  plain: "a2000000-0000-4000-8000-000000000002",
  none: "a3000000-0000-4000-8000-000000000003",
  missing: "a4000000-0000-4000-8000-000000000004",
  small: "a5000000-0000-4000-8000-000000000005",
};

// Past 50 MiB, the newest compaction preserving four records written before it.
{
  const w = writer(ids.preserved);
  history(w, 52 * MiB, "p");
  const head = w.prompt("p preserved question");
  const call = w.reply("msg_p_pa", [{ type: "tool_use", id: "toolu_p_p", name: "Read", input: { file_path: "/tmp/a" } }]);
  const res = w.result("toolu_p_p", "preserved output", { sourceToolAssistantUUID: call });
  const tail = w.reply("msg_p_pb", [{ type: "text", text: "p preserved answer" }]);
  const summaryUuid = w.uuid();
  const b = boundary(w, { preservedSegment: { headUuid: head, anchorUuid: summaryUuid, tailUuid: tail }, preservedMessages: { anchorUuid: summaryUuid, uuids: [head, call, res, tail] } });
  summary(w, b, { uuid: summaryUuid });
  recent(w, "p");
  w.close();
}
// Past 128 MiB (the reference's whole-history bound), three compactions that preserve nothing: the
// scroll-up segments, and a search that indexes only the newest 128 MiB.
const plainSummaries = [];
{
  const w = writer(ids.plain);
  w.prompt("plain chat");
  w.reply("msg_plain_first", [{ type: "text", text: "plain first answer" }]);
  w.prompt("kestrel early prompt");
  w.reply("msg_plain_kestrel", [{ type: "text", text: "kestrel early answer" }]);
  history(w, 40 * MiB, "n1");
  plainSummaries.push(summary(w, boundary(w, {})));
  history(w, 85 * MiB, "n2");
  plainSummaries.push(summary(w, boundary(w, {})));
  history(w, 125 * MiB, "n3");
  plainSummaries.push(summary(w, boundary(w, {})));
  history(w, 130 * MiB, "n4");
  w.prompt("osprey late prompt");
  w.reply("msg_plain_osprey", [{ type: "text", text: "osprey late answer" }]);
  recent(w, "n");
  w.close();
}
// Past 50 MiB with no compaction at all: the whole conversation.
{
  const w = writer(ids.none);
  history(w, 51 * MiB, "z");
  recent(w, "z");
  w.close();
}
const missingSummaries = [];
// Past 50 MiB, the newest compaction naming a preserved record that is not in the file: the tail read
// cannot bound it, and the SDK's own skip starts at the older compaction that preserves nothing.
{
  const w = writer(ids.missing);
  history(w, 20 * MiB, "m1");
  const b1 = boundary(w, {});
  const missingFirst = summary(w, b1);
  history(w, 52 * MiB, "m2");
  const tail = w.reply("msg_m_pb", [{ type: "text", text: "m preserved answer" }]);
  const summaryUuid = w.uuid();
  const b2 = boundary(w, { preservedMessages: { anchorUuid: summaryUuid, uuids: [tail, "deadbeef-0000-4000-8000-000000000000"] } });
  summary(w, b2, { uuid: summaryUuid });
  missingSummaries.push(missingFirst, summaryUuid);
  recent(w, "m");
  w.close();
}
// Under 5 MiB: the SDK reads the file whole.
{
  const w = writer(ids.small);
  history(w, 2 * MiB, "s");
  const head = w.prompt("s preserved question");
  const tail = w.reply("msg_s_pb", [{ type: "text", text: "s preserved answer" }]);
  const summaryUuid = w.uuid();
  const b = boundary(w, { preservedSegment: { headUuid: head, anchorUuid: summaryUuid, tailUuid: tail } });
  summary(w, b, { uuid: summaryUuid });
  recent(w, "s");
  w.close();
}

const sizes = Object.fromEntries(Object.entries(ids).map(([k, id]) => [k, statSync(projectsDir + slugOf("rs") + "/" + id + ".jsonl").size]));
check("four transcripts are past 50 MiB, one past 128 MiB and one under 5 MiB", ["preserved", "plain", "none", "missing"].every((k) => sizes[k] > 50 * MiB) && sizes.plain > 128 * MiB && sizes.small < 5 * MiB, sizes);

const base = (id) => "/api/project/proj/chat/sessions/" + id + "/messages";
for (const [name, id] of Object.entries(ids)) {
  const [ts] = await compare(`${name}: the whole history`, base(id));
  const total = ts.body?.data?.total ?? 0;
  check(`${name}: the reference answers messages`, ts.status === 200 && total > 0, { status: ts.status, total });
  await compare(`${name}: the newest page`, base(id) + "?limit=3");
  await compare(`${name}: an older page`, base(id) + "?limit=3&before=" + Math.max(0, total - 3));
  await compare(`${name}: a refetch from an index`, base(id) + "?from=1");
}
const [none] = await compare("no compaction: the reference reads every turn", base(ids.none) + "?limit=1");
check("no compaction: every turn is in the list", (none.body?.data?.total ?? 0) > 400, none.body?.data?.total);

// Scrolling to the top: one segment per request, ended by the summary heading the view.
const transcriptOf = (side, id) => projectsDir + slugOf(side) + "/" + id + ".jsonl";
const preCompact = (id, before) => Object.fromEntries(["ts", "rs"].map((side) => [side,
  "/api/project/proj/chat/pre-compact-messages?jsonlPath=" + encodeURIComponent(transcriptOf(side, id)) + (before ? "&before=" + before : "")]));
const segments = [];
for (const [name, id, summaries] of [["plain", ids.plain, plainSummaries], ["missing", ids.missing, missingSummaries]]) {
  for (const [i, before] of [...summaries, "ffffffff-0000-4000-8000-000000000000", undefined].entries()) {
    const [ts] = await comparePaths(`${name}: the segment before ${before ? "record " + i : "the end"}`, preCompact(id, before));
    segments.push({ name, i, status: ts.status, count: ts.body?.data?.length });
  }
}
check("every segment answers messages", segments.every((x) => x.status === 200 && x.count > 0), segments);

for (const [name, id] of Object.entries(ids)) {
  await compare(`${name}: the tasks`, "/api/project/proj/chat/sessions/" + id + "/tasks");
  await compare(`${name}: the turns with calls`, "/api/project/proj/chat/sessions/" + id + "/file-changes/turns?providerId=claude");
}

// Search indexes the whole history of a transcript up to 128 MiB, and the newest 128 MiB of a bigger one.
const sc = "/api/project/proj/chat/search";
await call("ts", sc + "?q=warm"); await call("rs", sc + "?q=warm");
for (let i = 0; i < 240; i++) {
  const [a, b] = [await call("ts", sc + "?q="), await call("rs", sc + "?q=")];
  if (a.body.data?.indexing?.indexed >= 5 && b.body.data?.indexing?.indexed >= 5) break;
  await Bun.sleep(500);
}
await Bun.sleep(500);
const results = (r) => (r.body?.data?.results ?? []).map(({ ts, ...rest }) => rest);
for (const q of ["kestrel", "osprey", "m1 answer 2", "z question 5", "p preserved question", "last question"]) {
  const query = sc + "?q=" + encodeURIComponent(q);
  const [a, b] = [await call("ts", query), await call("rs", query)];
  check("search " + q + " finds the same messages", JSON.stringify(results(a)) === JSON.stringify(results(b)) && a.status === b.status, { ts: results(a), rs: results(b) });
}
const early = await call("ts", sc + "?q=kestrel");
check("the reference leaves the oldest segment of a 128 MiB+ transcript out of the index", early.status === 200 && results(early).every((r) => r.sessionId !== ids.plain), results(early));
const late = await call("ts", sc + "?q=osprey");
check("the reference indexes the newest 128 MiB of it", results(late).some((r) => r.sessionId === ids.plain), results(late));

// A Codex rollout past 50 MiB: read a line at a time, as the reference reads it whole.
// One id on both sides, each side's rollout where only that side looks: the reference in the Codex
// home (it knows the chat's project from its row), ppm-rs in a managed account's sessions.
const codexId = "c1000000-0000-4000-8000-000000000001";
const tsDb = new Database(HOMES.ts + "/ppm.db");
tsDb.query("INSERT INTO session_metadata(session_id, project_name, project_path, provider_id) VALUES(?, 'proj', ?, 'codex')").run(codexId, roots.ts);
tsDb.close();
// ppm-rs searches a managed account's sessions only for an account it knows, as the reference does (`codexSessionsDirs`).
const rsDb = new Database(HOMES.rs + "/ppm-rs.db");
rsDb.query("INSERT INTO managed_accounts(provider, id, metadata, credentials) VALUES('codex', 'big', ?, '')").run(JSON.stringify({ id: "big", label: "big", type: "chatgpt", home: HOMES.rs + "/codex-accounts/big", status: "active" }));
rsDb.close();
for (const side of ["ts", "rs"]) {
  const id = codexId;
  const dirs = side === "ts"
    ? ["/scratch/codex/sessions/2026/11/01/", "/scratch/home/.codex/sessions/2026/11/01/"]
    : [HOMES.rs + "/codex-accounts/big/sessions/2026/11/01/"];
  const fds = dirs.map((dir) => { mkdirSync(dir, { recursive: true }); return openSync(dir + "rollout-2026-11-01T08-00-00-" + id + ".jsonl", "w"); });
  const put = (record) => { const line = JSON.stringify(record) + "\n"; for (const fd of fds) writeSync(fd, line); return Buffer.byteLength(line); };
  let clock = Date.parse("2026-11-01T08:00:00.000Z");
  const at = () => new Date((clock += 1000)).toISOString();
  let bytes = put({ timestamp: at(), type: "session_meta", payload: { id, cwd: roots[side], timestamp: "2026-11-01T08:00:00.000Z", cli_version: "0.160.0" } });
  for (let n = 1; bytes < 52 * MiB; n++) {
    const turnId = "turn-" + String(n).padStart(4, "0");
    bytes += put({ timestamp: at(), type: "event_msg", payload: { type: "task_started", turn_id: turnId } });
    bytes += put({ timestamp: at(), type: "event_msg", payload: { type: "user_message", message: `codex question ${n}` } });
    bytes += put({ timestamp: at(), type: "event_msg", payload: { type: "agent_message", message: `codex answer ${n} ` + PAD } });
    bytes += put({ timestamp: at(), type: "event_msg", payload: { type: "task_complete", turn_id: turnId } });
  }
  put({ timestamp: at(), type: "event_msg", payload: { type: "user_message", message: "codex last question" } });
  put({ timestamp: at(), type: "event_msg", payload: { type: "agent_message", message: "codex last answer" } });
  for (const fd of fds) closeSync(fd);
}
const codexBase = "/api/project/proj/chat/sessions/" + codexId + "/messages?providerId=codex";
const [codexWhole] = await compare("codex past 50 MiB: the whole history", codexBase);
check("codex past 50 MiB: the reference answers every turn", codexWhole.status === 200 && (codexWhole.body?.data?.total ?? 0) > 400, { status: codexWhole.status, total: codexWhole.body?.data?.total });
await compare("codex past 50 MiB: the newest page", codexBase + "&limit=3");

finish("basic-big-transcripts");
