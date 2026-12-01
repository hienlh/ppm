// Paired fixture: a Claude chat's turns, one turn, the Markdown export and the turn window, on transcripts written by hand.
import { mkdirSync, writeFileSync, appendFileSync } from "node:fs";
import { compare, compareSides, call, check, finish, maskPaths, HOMES } from "/contracts/basic-lib.mjs";

const roots = { ts: "/scratch/basic-turns/ts/proj", rs: "/scratch/basic-turns/rs/proj" };
for (const p of Object.values(roots)) mkdirSync(p, { recursive: true });
maskPaths("/scratch/basic-turns/ts/", "/scratch/basic-turns/rs/");
maskPaths("-scratch-basic-turns-ts-", "-scratch-basic-turns-rs-");
maskPaths(HOMES.ts + "/", HOMES.rs + "/");
const statusOnly = ({ status, type }) => ({ status, type });
const c = "/api/project/proj/chat";
const slugOf = (side) => roots[side].replace(/[^a-zA-Z0-9]/g, "-");
const fileOf = (side, id) => "/scratch/home/.claude/projects/" + slugOf(side) + "/" + id + ".jsonl";
await compareSides("add project", "/api/projects", "POST", { ts: { path: roots.ts, name: "proj" }, rs: { path: roots.rs, name: "proj" } }, { normalize: statusOnly });

let clock = Date.parse("2026-11-01T10:00:00.000Z");
const stamp = () => new Date((clock += 1000)).toISOString();
let counter = 0;
const uuid = () => "00000000-0000-4000-8000-" + String(++counter).padStart(12, "0");

/** Lines of a transcript; the same uuids and times on both sides, only the session id and folder differ. */
function transcript(id, cwd, plan) {
  const lines = [];
  const base = (type, extra) => ({ parentUuid: null, isSidechain: false, userType: "external", cwd, sessionId: id, version: "2.1.0", gitBranch: "main", type, uuid: extra.uuid ?? uuid(), timestamp: stamp(), ...extra });
  for (const step of plan) lines.push(JSON.stringify(base(step.type, step)));
  return lines.join("\n") + "\n";
}
const user = (content, extra = {}) => ({ type: "user", message: { role: "user", content }, ...extra });
const result = (id, text, isError = false) => ({ type: "user", message: { role: "user", content: [{ type: "tool_result", tool_use_id: id, content: text, ...(isError ? { is_error: true } : {}) }] } });
const reply = (msgId, block) => ({ type: "assistant", message: { id: msgId, type: "message", role: "assistant", model: "claude-opus-5-5", content: [block], stop_reason: null, usage: { input_tokens: 1, output_tokens: 1 } } });

const plan = [
  user("first question", { promptId: "11111111-aaaa-4aaa-8aaa-111111111111" }),
  reply("msg_a1", { type: "thinking", thinking: "hm", signature: "s" }),
  reply("msg_a1", { type: "text", text: "Looking." }),
  reply("msg_a1", { type: "tool_use", id: "toolu_1", name: "Bash", input: { command: "ls -la `pwd`" } }),
  result("toolu_1", "files"),
  reply("msg_a2", { type: "tool_use", id: "toolu_2", name: "Read", input: { file_path: "/tmp/a.txt" } }),
  reply("msg_a2", { type: "tool_use", id: "toolu_3", name: "Grep", input: { pattern: "x", path: ["a", "b"] } }),
  result("toolu_2", "contents"),
  result("toolu_3", "boom", true),
  reply("msg_a3", { type: "text", text: "All done." }),
  user("second question", {}),
  reply("msg_b1", { type: "text", text: "Answer two." }),
  user("meta record", { isMeta: true }),
  user("[Request interrupted by user]"),
  user("<task-notification>x</task-notification>", { origin: { kind: "task-notification" } }),
  user("Continue from where you left off."),
  user("<command-name>/context</command-name><command-message>context</command-message><command-args>one two</command-args>", { promptId: "22222222-bbbb-4bbb-8bbb-222222222222" }),
  user("<local-command-stdout>printed</local-command-stdout>"),
  reply("msg_c1", { type: "text", text: "Command answer." }),
  user("compaction summary body", { isCompactSummary: true }),
  user("```bash\nls\n```", { promptId: "33333333-cccc-4ccc-8ccc-333333333333" }),
  reply("msg_d1", { type: "text", text: "after the terminal block" }),
  user("[Attached file: /tmp/a.png]\nlook at this", { promptId: "11111111-aaaa-4aaa-8aaa-111111111111" }),
  reply("msg_e1", { type: "text", text: "A reused prompt id." }),
  user("<ppm-shared-context>\nshared\n</ppm-shared-context>\n\nreal text after context", { promptId: "44444444-dddd-4ddd-8ddd-444444444444" }),
  reply("msg_f1", { type: "text", text: "Reply with `ticks` and\nnewlines" }),
  user("a prompt with a very long first line " + "x".repeat(300), { promptId: "55555555-eeee-4eee-8eee-555555555555" }),
  reply("msg_g1", { type: "text", text: "" }),
  reply("msg_g2", { type: "tool_use", id: "toolu_9", name: "Write", input: {} }),
];

const ids = { main: "aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa", empty: "bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb", one: "cccccccc-3333-4333-8333-cccccccccccc", titled: null };
const slice = (n) => plan.slice(0, n);
for (const side of ["ts", "rs"]) {
  clock = Date.parse("2026-11-01T10:00:00.000Z");
  counter = 0;
  mkdirSync("/scratch/home/.claude/projects/" + slugOf(side), { recursive: true });
  writeFileSync(fileOf(side, ids.main), transcript(ids.main, roots[side], plan) + '{"type":"user","uuid":"partial');
  writeFileSync(fileOf(side, ids.empty), "");
  writeFileSync(fileOf(side, ids.one), transcript(ids.one, roots[side], slice(4)));
}

const same = async (label, path, opts = {}) => compare(label, path, "GET", undefined, opts);
const S = (id) => c + "/sessions/" + id;
const idsOf = async () => {
  const list = await call("ts", S(ids.main) + "/turns");
  return list.body.data?.turns?.map((t) => t.turnId) ?? [];
};

// ---- the list
await same("turns", S(ids.main) + "/turns");
const review = {};
for (const side of ["ts", "rs"]) {
  const created = await call(side, c + "/sessions", "POST", { providerId: "claude", title: "Review changes" });
  const id = created.body.data.id;
  let parentUuid = null;
  clock = Date.parse("2026-11-01T10:00:00Z");
  counter = 0;
  const steps = [user("Write the note"), reply("msg_write", { type: "tool_use", id: "call_note", name: "Write", input: { file_path: "/scratch/note.txt", content: "hello" } }), result("call_note", "ok"), user("Check it"), reply("msg_check", { type: "text", text: "Done" })];
  const lines = transcript(id, roots[side], steps).trimEnd().split("\n").map(line => {
    const entry = JSON.parse(line);
    entry.parentUuid = parentUuid;
    parentUuid = entry.uuid;
    return JSON.stringify(entry);
  });
  writeFileSync(fileOf(side, id), lines.join("\n") + "\n");
  review[side] = S(id) + "/file-changes/turns";
  for (const request of [{ calls: ["call_note"] }, { calls: ["call_note"], apply: [] }]) {
    const reverted = await call(side, S(id) + "/file-changes/revert-turn", "POST", request);
    check(side + " transcript without recorded file history has nothing to revert", reverted.status === 200 &&
      Array.isArray(reverted.body.data?.files) && reverted.body.data.files.length === 0 && !reverted.body.data.undoId, reverted);
  }
}
for (const suffix of ["", "?limit=1"]) {
  const [ts, rs] = await Promise.all(["ts", "rs"].map(side => call(side, review[side] + suffix)));
  check("file review reads tool calls " + suffix, ts.status === 200 && rs.status === 200 &&
    ts.body.data.total === 2 && ts.body.data.paths.includes("/scratch/note.txt") &&
    JSON.stringify(ts.body.data.turns) === JSON.stringify(rs.body.data.turns) &&
    JSON.stringify(ts.body.data.paths) === JSON.stringify(rs.body.data.paths) && rs.body.data.total === 2, {ts, rs});
}
await same("turns of an empty transcript", S(ids.empty) + "/turns");
await same("turns of a short one", S(ids.one) + "/turns");
await same("turns with the codex provider", S(ids.main) + "/turns?providerId=codex");
await same("turns with an unknown provider", S(ids.main) + "/turns?providerId=x");
await same("turns with the claude provider", S(ids.main) + "/turns?providerId=claude");
await same("turns of an unknown chat", S("dddddddd-4444-4444-8444-dddddddddddd") + "/turns");
await same("turns of a short id", S("nope") + "/turns");
await same("turns of a non-uuid id", S("not-a-uuid-but-long-enough") + "/turns");
await same("turns of an id with a dot", S("a.b.c.d.e.f.g.h") + "/turns");
await same("turns in an unknown project", "/api/project/nope/chat/sessions/" + ids.main + "/turns");
await same("turns need login", S(ids.main) + "/turns", { login: false });
const turnIds = await idsOf();
check("the reference lists the turns I wrote", turnIds.length === 7, turnIds);
for (const uuidKey of ["00000000-0000-4000-8000-000000000001", "00000000-0000-4000-8000-000000000003", "00000000-0000-4000-8000-000000000011", "00000000-0000-4000-8000-000000000999", "x".repeat(128), "x".repeat(129), ""]) {
  await same("resolve " + uuidKey.slice(0, 40), S(ids.main) + "/turns?resolve=" + uuidKey);
}

// ---- one turn
for (const turnId of [...turnIds, "u:00000000-0000-4000-8000-000000000011", "not-a-turn", "short", "u:short", "11111111-aaaa-4aaa-8aaa-111111111119", "x".repeat(65), "has space  x"]) {
  await same("turn " + turnId.slice(0, 40), S(ids.main) + "/turns/" + encodeURIComponent(turnId));
}
await same("turn in a chat of no turns", S(ids.empty) + "/turns/" + turnIds[0]);
await same("turn of another provider", S(ids.main) + "/turns/" + turnIds[0] + "?providerId=codex");
await same("turn needs login", S(ids.main) + "/turns/" + turnIds[0], { login: false });

// ---- the export
const exported = ({ status, type, body, headers }) => ({ status, type, body: typeof body === "string" ? body.replace(/exported \S+Z/, "exported TIME") : body, disposition: headers?.["content-disposition"] });
await same("export", S(ids.main) + "/export.md", { normalize: (v) => exported({ ...v, headers: v.headers }), headers: ["content-disposition"] });
await same("export of a short chat", S(ids.one) + "/export.md", { headers: ["content-disposition", "content-type"], normalize: (v) => ({ ...v, body: typeof v.body === "string" ? v.body.replace(/exported \S+Z/, "exported TIME") : v.body }) });
await same("export of an empty transcript", S(ids.empty) + "/export.md", { headers: ["content-disposition"], normalize: (v) => ({ ...v, body: typeof v.body === "string" ? v.body.replace(/exported \S+Z/, "exported TIME") : v.body }) });
await same("export of an unknown chat", S("dddddddd-4444-4444-8444-dddddddddddd") + "/export.md");
await same("export of a short id", S("nope") + "/export.md");
await same("export with codex", S(ids.main) + "/export.md?providerId=codex");
await same("export needs login", S(ids.main) + "/export.md", { login: false });

// ---- the window
const W = (q) => S(ids.main) + "/turn-window" + q;
const first = turnIds[0], mid = turnIds[3], last = turnIds[turnIds.length - 1];
for (const q of [
  "", "?turn=" + first, "?turn=" + mid, "?turn=" + last, "?turn=" + mid + "&before=0&after=0", "?turn=" + mid + "&before=1&after=1", "?turn=" + mid + "&before=99&after=99",
  "?turn=" + mid + "&before=-3&after=-3", "?turn=" + mid + "&before=x", "?turn=" + mid + "&after=x", "?turn=" + mid + "&before=&after=", "?turn=" + mid + "&before=1.7&after=2.2",
  "?turn=" + mid + "&before=%201%20", "?turn=" + mid + "&before=0x2", "?turn=" + mid + "&before=Infinity", "?turn=" + mid + "&before=1e1",
  "?afterTurn=" + first, "?afterTurn=" + mid + "&count=1", "?afterTurn=" + mid + "&count=0", "?afterTurn=" + last, "?afterTurn=" + first + "&count=99", "?afterTurn=" + first + "&count=x",
  "?beforeTurn=" + last, "?beforeTurn=" + mid + "&count=1", "?beforeTurn=" + first, "?beforeTurn=" + last + "&count=99", "?beforeTurn=" + last + "&count=-5",
  "?turn=" + first + "&afterTurn=" + mid, "?turn=" + first + "&beforeTurn=" + mid, "?afterTurn=" + first + "&beforeTurn=" + mid, "?turn=", "?turn=nope", "?afterTurn=nope", "?beforeTurn=short",
  "?turn=11111111-aaaa-4aaa-8aaa-111111111119", "?turn=" + mid + "&providerId=codex", "?turn=" + mid + "&providerId=x", "?turn=u:00000000-0000-4000-8000-000000000011",
]) await same("window " + q.replace(/[0-9a-f-]{36}/g, "T"), W(q));
await same("window of an empty transcript", S(ids.empty) + "/turn-window?turn=" + first);
await same("window of an unknown chat", S("dddddddd-4444-4444-8444-dddddddddddd") + "/turn-window?turn=" + first);
await same("window of a short id", S("nope") + "/turn-window?turn=" + first);
await same("window needs login", W("?turn=" + mid), { login: false });
await same("window in an unknown project", "/api/project/nope/chat/sessions/" + ids.main + "/turn-window?turn=" + first);

// ---- a turn still being written is the newest one
for (const side of ["ts", "rs"]) (clock = Date.parse("2026-11-02T10:00:00.000Z"), counter = 500, appendFileSync(fileOf(side, ids.one), transcript(ids.one, roots[side], [user("a late question", { promptId: "66666666-ffff-4fff-8fff-666666666666" }), reply("msg_late", { type: "text", text: "late answer" })])));
await same("turns after an append", S(ids.one) + "/turns");
finish("basic-turns");
