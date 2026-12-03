// Paired fixture: the Task* list, one compaction segment and the context meter, on transcripts written by hand.
import { mkdirSync, writeFileSync, symlinkSync } from "node:fs";
import { compare, compareSides, comparePaths, call, check, finish, maskPaths, HOMES } from "/contracts/basic-lib.mjs";

const roots = { ts: "/scratch/basic-reads/ts/proj", rs: "/scratch/basic-reads/rs/proj" };
for (const p of Object.values(roots)) mkdirSync(p, { recursive: true });
maskPaths("/scratch/basic-reads/ts/", "/scratch/basic-reads/rs/");
maskPaths("-scratch-basic-reads-ts-", "-scratch-basic-reads-rs-");
maskPaths(HOMES.ts + "/", HOMES.rs + "/");
const statusOnly = ({ status, type }) => ({ status, type });
const c = "/api/project/proj/chat";
const slugOf = (side) => roots[side].replace(/[^a-zA-Z0-9]/g, "-");
const projectsDir = "/scratch/home/.claude/projects/";
const fileOf = (side, id) => projectsDir + slugOf(side) + "/" + id + ".jsonl";
await compareSides("add project", "/api/projects", "POST", { ts: { path: roots.ts, name: "proj" }, rs: { path: roots.rs, name: "proj" } }, { normalize: statusOnly });

let clock = Date.parse("2026-11-01T10:00:00.000Z");
const stamp = () => new Date((clock += 1000)).toISOString();
let counter = 0;
const uuid = () => "00000000-0000-4000-8000-" + String(++counter).padStart(12, "0");

function transcript(id, cwd, plan) {
  const lines = [];
  const base = (type, extra) => ({ parentUuid: null, isSidechain: false, userType: "external", cwd, sessionId: id, version: "2.1.0", gitBranch: "main", type, uuid: extra.uuid ?? uuid(), timestamp: stamp(), ...extra });
  for (const step of plan) lines.push(JSON.stringify(base(step.type, step)));
  return lines.join("\n") + "\n";
}
const user = (content, extra = {}) => ({ type: "user", message: { role: "user", content }, ...extra });
const results = (blocks, extra = {}) => ({ type: "user", message: { role: "user", content: blocks }, ...extra });
const result = (id, text, extra = {}) => results([{ type: "tool_result", tool_use_id: id, content: text }], extra);
const reply = (msgId, block, extra = {}) => ({ type: "assistant", message: { id: msgId, type: "message", role: "assistant", model: "claude-opus-5-5", content: Array.isArray(block) ? block : [block], stop_reason: null, usage: { input_tokens: 1, output_tokens: 1 } }, ...extra });
const call_ = (msgId, id, name, input, extra = {}) => reply(msgId, { type: "tool_use", id, name, input }, extra);

// ---- the Task* list

const tasksPlan = [
  user("plan the work", { promptId: "11111111-aaaa-4aaa-8aaa-111111111111" }),
  call_("msg_t1", "toolu_t1", "TaskCreate", { subject: "Write code" }),
  result("toolu_t1", "Task #1 created successfully: Write code"),
  call_("msg_t2", "toolu_t2", "TaskCreate", { subject: "Test it" }),
  result("toolu_t2", "Task #2 created successfully: Test it"),
  call_("msg_t3", "toolu_t3", "TaskCreate", { subject: 5 }),
  result("toolu_t3", "Task #10 created"),
  call_("msg_t4", "toolu_t4", "TaskCreate", { subject: "No id comes back" }),
  result("toolu_t4", "created"),
  call_("msg_t5", "toolu_t5", "TaskCreate", {}),
  result("toolu_t5", "Task #4 created"),
  call_("msg_u1", "toolu_u1", "TaskUpdate", { taskId: "1", status: "in_progress" }),
  result("toolu_u1", "Updated"),
  call_("msg_u2", "toolu_u2", "TaskUpdate", { taskId: 2, status: "completed" }),
  call_("msg_u3", "toolu_u3", "TaskUpdate", { taskId: "4", status: "deleted" }),
  call_("msg_u4", "toolu_u4", "TaskUpdate", { taskId: "7" }),
  call_("msg_u5", "toolu_u5", "TaskCreate", { subject: "Late" }),
  result("toolu_u5", "Task #7 created"),
  call_("msg_u6", "toolu_u6", "TaskStop", { taskId: "10" }),
  call_("msg_u7", "toolu_u7", "TaskUpdate", { taskId: "", status: "completed" }),
  call_("msg_u8", "toolu_u8", "TaskUpdate", { taskId: "abc", status: "pending" }),
  call_("msg_u9", "toolu_u9", "TaskUpdate", { taskId: null, status: "pending" }),
  call_("msg_u10", "toolu_u10", "TaskUpdate", { taskId: "2", status: "deleted" }),
  call_("msg_u11", "toolu_u11", "TaskUpdate", { taskId: "2", status: "in_progress" }),
  call_("msg_u12", "toolu_u12", "TaskUpdate", { taskId: "3", status: null }),
  call_("msg_u13", "toolu_u13", "TaskUpdate", "not an object"),
  call_("msg_ag", "toolu_agent", "Agent", { description: "helper" }),
  call_("msg_c1", "toolu_c1", "TaskCreate", { subject: "Inside the subagent" }, { parent_tool_use_id: "toolu_agent" }),
  result("toolu_c1", "Task #99 created", { parent_tool_use_id: "toolu_agent" }),
  reply("msg_done", { type: "text", text: "done" }),
];
const onlyOpen = [user("nothing but a question", { promptId: "22222222-bbbb-4bbb-8bbb-222222222222" }), reply("msg_n1", { type: "text", text: "no tasks" })];

// ---- compactions, and every shape the parser reads

const B = (n) => `b${n}b${n}b${n}b${n}-0000-4000-8000-00000000000${n}`;
const S = (n) => `5${n}5${n}5${n}5${n}-0000-4000-8000-00000000000${n}`;
const boundary = (n, meta) => ({ type: "system", subtype: "compact_boundary", uuid: B(n), content: "Conversation compacted", compactMetadata: meta });
const summary = (n) => user("This session is being continued. Summary " + n, { uuid: S(n), parentUuid: B(n), isCompactSummary: true });
const png = "iVBORw0KGgo=";
const compactPlan = [
  user("alpha", { promptId: "aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa" }),
  reply("msg_a1", { type: "text", text: "first answer" }),
  boundary(1, { trigger: "auto", preTokens: 150000, postTokens: 12000, durationMs: 5000 }),
  summary(1),
  user("beta <ppm-shared-context>\nnot at the start\n</ppm-shared-context>", { promptId: "bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb" }),
  reply("msg_b1", [{ type: "thinking", thinking: "pondering", signature: "s" }, { type: "text", text: "visible <teammate-message from=\"x\">hidden</teammate-message>\n\n\n\ntail" }]),
  call_("msg_b2", "toolu_ag", "Agent", { description: "go" }),
  reply("msg_sub1", [{ type: "text", text: "inside the agent" }], { parent_tool_use_id: "toolu_ag" }),
  call_("msg_sub2", "toolu_sub", "Bash", { command: "ls", zeta: 1, alpha: 2 }, { parent_tool_use_id: "toolu_ag" }),
  result("toolu_sub", "sub output", { parent_tool_use_id: "toolu_ag" }),
  result("toolu_ag", [{ type: "text", text: "agent says hi" }]),
  call_("msg_b3", "toolu_arr", "Read", { file_path: "/tmp/x.png" }),
  results([{ type: "tool_result", tool_use_id: "toolu_arr", content: [{ type: "text", text: "caption" }, { type: "image", source: { type: "base64", media_type: "image/png", data: png } }, { type: "image", source: {} }] }]),
  call_("msg_b4", "toolu_obj", "Mcp", {}),
  results([{ type: "tool_result", tool_use_id: "toolu_obj", content: { zeta: 1, alpha: { y: 2, x: [3, { b: 1, a: 2 }] } } }]),
  call_("msg_b5", "toolu_num", "Mcp", {}),
  results([{ type: "tool_result", tool_use_id: "toolu_num", content: 5 }, { type: "tool_result", tool_use_id: "toolu_bool", output: true }, { type: "tool_result", tool_use_id: "toolu_none", is_error: true }, { type: "tool_result", tool_use_id: "toolu_null", content: null, output: "from output" }]),
  call_("msg_b6", "toolu_late", "Bash", { command: "pwd" }),
  result("toolu_unknown", "result for a call nobody made"),
  reply("msg_noop", { type: "text", text: "No response requested." }),
  reply("msg_synth", { type: "text", text: "API Error: 401 something" }, { message: { id: "msg_s", role: "assistant", model: "<synthetic>", content: [{ type: "text", text: "API Error: 401 something" }] } }),
  user("an api error echo", { isApiErrorMessage: true }),
  user("with an error field", { error: "boom" }),
  user("<teammate-message>user side</teammate-message>"),
  user("meta text", { isMeta: true }),
  { type: "assistant", message: "not an object" },
  { type: "assistant" },
  { type: "progress", uuid: "ffffffff-0000-4000-8000-000000000001" },
  boundary(2, { trigger: "manual", preTokens: 90000 }),
  summary(2),
  user("gamma", { promptId: "cccccccc-3333-4333-8333-cccccccccccc" }),
  reply("msg_c1", { type: "text", text: "third answer" }),
  boundary(3, { trigger: "auto", postTokens: 5 }),
  summary(3),
  user("delta", { promptId: "dddddddd-4444-4444-8444-dddddddddddd" }),
  reply("msg_d1", { type: "text", text: "fourth answer" }),
];

const ids = { tasks: "aaaaaaaa-0000-4000-8000-aaaaaaaaaaaa", open: "bbbbbbbb-0000-4000-8000-bbbbbbbbbbbb", compact: "cccccccc-0000-4000-8000-cccccccccccc", blank: "dddddddd-0000-4000-8000-dddddddddddd" };
for (const side of ["ts", "rs"]) {
  clock = Date.parse("2026-11-01T10:00:00.000Z");
  counter = 0;
  mkdirSync(projectsDir + slugOf(side), { recursive: true });
  writeFileSync(fileOf(side, ids.tasks), transcript(ids.tasks, roots[side], tasksPlan));
  writeFileSync(fileOf(side, ids.open), transcript(ids.open, roots[side], onlyOpen));
  writeFileSync(fileOf(side, ids.compact), transcript(ids.compact, roots[side], compactPlan) + "not json\n\n  \n" + '{"type":"user","uuid":"partial');
  writeFileSync(fileOf(side, ids.blank), "");
}
const same = (label, path, opts = {}) => compare(label, path, "GET", undefined, opts);
const S_ = (id) => c + "/sessions/" + id;

// tasks
await same("tasks of a chat that made some", S_(ids.tasks) + "/tasks");
await same("tasks of a chat that made none", S_(ids.open) + "/tasks");
await same("tasks of an empty transcript", S_(ids.blank) + "/tasks");
await same("tasks of a transcript with many shapes", S_(ids.compact) + "/tasks");
await same("tasks of an unknown chat", S_("eeeeeeee-0000-4000-8000-eeeeeeeeeeee") + "/tasks");
await same("tasks of an id that is no id", S_("x") + "/tasks");
await same("tasks of an id with a dot", S_("a.b") + "/tasks");
await compare("tasks in an unknown project", "/api/project/nope/chat/sessions/" + ids.tasks + "/tasks", "GET");
await compare("tasks need the login", S_(ids.tasks) + "/tasks", "GET", undefined, { login: false });

// context usage
await same("context usage of a chat with no live process", S_(ids.tasks) + "/context-usage");
await same("context usage, summary", S_(ids.tasks) + "/context-usage?detail=summary");
await same("context usage of an unknown chat", S_("eeeeeeee-0000-4000-8000-eeeeeeeeeeee") + "/context-usage?detail=full");
await compare("context usage in an unknown project", "/api/project/nope/chat/sessions/" + ids.tasks + "/context-usage", "GET");

// one compaction segment
const pre = (side, params) => c + "/pre-compact-messages?" + new URLSearchParams({ ...params, jsonlPath: params.jsonlPath ?? fileOf(side, ids.compact) }).toString();
const both = (label, params) => comparePaths(label, { ts: pre("ts", params), rs: pre("rs", params) });
await both("no before: the newest segment", {});
await both("before the first summary", { before: S(1) });
await both("before the second summary", { before: S(2) });
await both("before the third summary", { before: S(3) });
await both("before an ordinary record", { before: "00000000-0000-4000-8000-000000000003" });
await both("before a record nobody has", { before: "99999999-9999-4999-8999-999999999999" });
await both("an empty before", { before: "" });
await both("before a boundary", { before: B(2) });
await both("before the first record", { before: "00000000-0000-4000-8000-000000000001" });
await both("an empty transcript", { jsonlPath: fileOf("ts", ids.blank) });
await comparePaths("an empty transcript, each its own", { ts: pre("ts", { jsonlPath: fileOf("ts", ids.blank) }), rs: pre("rs", { jsonlPath: fileOf("rs", ids.blank) }) });

// the path rules
const raw = (path) => comparePaths("path " + JSON.stringify(path), { ts: c + "/pre-compact-messages?jsonlPath=" + path, rs: c + "/pre-compact-messages?jsonlPath=" + path });
await raw("");
await comparePaths("no jsonlPath at all", { ts: c + "/pre-compact-messages", rs: c + "/pre-compact-messages" });
await comparePaths("only before", { ts: c + "/pre-compact-messages?before=" + S(1), rs: c + "/pre-compact-messages?before=" + S(1) });
await raw("/etc/passwd");
await raw("/etc/hostname.jsonl");
await raw("notes.txt");
await raw("relative.jsonl");
await raw("%2E%2E%2F%2E%2E%2Fescape.jsonl");
await raw("a%00b.jsonl");
await raw("%2Fscratch%2Fhome%2F.claude%2Fprojects%2F..%2F..%2Fescape.jsonl");
mkdirSync("/scratch/basic-reads/outside", { recursive: true });
writeFileSync("/scratch/basic-reads/outside/other.jsonl", '{"type":"user","uuid":"u1","message":{"role":"user","content":"hi"}}\n');
await raw("%2Fscratch%2Fbasic-reads%2Foutside%2Fother.jsonl");
mkdirSync(projectsDir + "linked", { recursive: true });
try { symlinkSync("/scratch/basic-reads/outside/other.jsonl", projectsDir + "linked/out.jsonl"); } catch {}
await raw(encodeURIComponent(projectsDir + "linked/out.jsonl"));
mkdirSync(projectsDir + "adir.jsonl", { recursive: true });
await raw(encodeURIComponent(projectsDir + "adir.jsonl"));
// a named file that is not there falls back to the project's own folder, when its name is a chat id
await raw(encodeURIComponent(projectsDir + "nowhere/" + ids.compact + ".jsonl"));
await raw(encodeURIComponent(projectsDir + "nowhere/" + "not-an-id" + ".jsonl"));
await raw(encodeURIComponent(projectsDir + "nowhere/short.jsonl"));
await comparePaths("a file of the other project's folder", { ts: pre("ts", { jsonlPath: fileOf("rs", ids.compact), before: S(2) }), rs: pre("rs", { jsonlPath: fileOf("rs", ids.compact), before: S(2) }) });
await compare("pre-compact in an unknown project", "/api/project/nope/chat/pre-compact-messages?jsonlPath=" + encodeURIComponent(fileOf("ts", ids.compact)), "GET");
await compare("pre-compact needs the login", c + "/pre-compact-messages?jsonlPath=x.jsonl", "GET", undefined, { login: false });

check("the reference parsed the rich segment", (await call("ts", pre("ts", { before: S(2) }))).body.data?.length > 5, null);

// ---- subagent transcript merging (<session>/subagents/*.jsonl) ----
const subId = "abababab-0000-4000-8000-abababababab";
const subTurnPromptId = "77777777-7777-4777-8777-777777777777";
const subPlanChained = (id, cwd) => {
  const steps = [
    user("run nested subagent", { promptId: subTurnPromptId }),
    reply("msg_sub_cards", [
      { type: "tool_use", id: "toolu_sub_card", name: "Agent", input: { description: "reviewer" } },
      { type: "tool_use", id: "toolu_empty_card", name: "Task", input: { description: "empty" } },
    ]),
    results([
      { type: "tool_result", tool_use_id: "toolu_sub_card", content: "Async agent launched successfully. agentId: r1" },
      { type: "tool_result", tool_use_id: "toolu_empty_card", content: "done" },
    ]),
    user("<task-notification><tool-use-id>toolu_sub_card</tool-use-id><status>completed</status></task-notification>"),
    reply("msg_sub_fin", { type: "text", text: "all finished" }),
  ];
  const lines = [];
  let prev = null;
  for (const step of steps) {
    const u = step.uuid ?? uuid();
    lines.push(JSON.stringify({
      parentUuid: prev,
      isSidechain: false,
      userType: "external",
      cwd,
      sessionId: id,
      version: "2.1.0",
      gitBranch: "main",
      type: step.type,
      uuid: u,
      timestamp: stamp(),
      ...step,
    }));
    prev = u;
  }
  return lines.join("\n") + "\n";
};
const writeSubagentsFixture = (side) => {
  clock = Date.parse("2026-11-02T10:00:00.000Z");
  counter = 900;
  const mainFile = fileOf(side, subId);
  writeFileSync(mainFile, subPlanChained(subId, roots[side]));
  const subDir = projectsDir + slugOf(side) + "/" + subId + "/subagents";
  mkdirSync(subDir, { recursive: true });
  writeFileSync(subDir + "/agent-r1.meta.json", JSON.stringify({ agentType: "reviewer", toolUseId: "toolu_sub_card", spawnDepth: 1 }));
  writeFileSync(
    subDir + "/agent-r1.jsonl",
    [
      { type: "user", uuid: "u-r1-0", timestamp: "2026-11-02T10:01:00.000Z", message: { role: "user", content: "spawn prompt r1" } },
      { type: "assistant", uuid: "a-r1-1", timestamp: "2026-11-02T10:01:01.000Z", message: { content: [{ type: "tool_use", id: "toolu_skill", name: "Skill", input: { skill: "review" } }] } },
      { type: "user", uuid: "u-r1-1", timestamp: "2026-11-02T10:01:10.000Z", message: { role: "user", content: [{ type: "tool_result", tool_use_id: "toolu_skill", content: "review ok" }] } },
      { type: "assistant", uuid: "a-r1-2", timestamp: "2026-11-02T10:01:11.000Z", message: { content: [{ type: "text", text: "reviewer done" }] } },
    ].map((r) => JSON.stringify(r)).join("\n") + "\n",
  );
  writeFileSync(subDir + "/agent-n2.meta.json", JSON.stringify({ agentType: "general-purpose", parentAgentId: "r1", spawnDepth: 2 }));
  writeFileSync(
    subDir + "/agent-n2.jsonl",
    [
      { type: "user", uuid: "u-n2-0", timestamp: "2026-11-02T10:01:03.000Z", message: { role: "user", content: "spawn prompt n2" } },
      { type: "assistant", uuid: "a-n2-1", timestamp: "2026-11-02T10:01:04.000Z", message: { content: [{ type: "tool_use", id: "toolu_grep", name: "Grep", input: { pattern: "needle" } }] } },
      { type: "user", uuid: "u-n2-1", timestamp: "2026-11-02T10:01:05.000Z", message: { role: "user", content: [{ type: "tool_result", tool_use_id: "toolu_grep", content: "found needle" }] } },
    ].map((r) => JSON.stringify(r)).join("\n") + "\n",
  );
  writeFileSync(subDir + "/agent-empty.meta.json", JSON.stringify({ toolUseId: "toolu_empty_card" }));
  writeFileSync(subDir + "/agent-empty.jsonl", "");
};
writeSubagentsFixture("ts");
writeSubagentsFixture("rs");

await comparePaths("subagent merge in pre-compact-messages", {
  ts: pre("ts", { jsonlPath: fileOf("ts", subId) }),
  rs: pre("rs", { jsonlPath: fileOf("rs", subId) }),
});
await same("subagent merge in turn-window", S_(subId) + "/turn-window?turn=" + subTurnPromptId);
await same("subagent tasks stay scoped to parent", S_(subId) + "/tasks");

// GET /turn-window & GET /messages: verify Agent/Task cards carry identical transcriptAvailable, bgStatus, and interleaved children
const extractSubagentCards = (resp) => {
  const msgs = resp.body?.data?.messages ?? [];
  const cards = [];
  for (const m of msgs) {
    for (const ev of m.events ?? []) {
      if (ev.type === "tool_use" && (ev.tool === "Agent" || ev.tool === "Task")) {
        cards.push({
          tool: ev.tool,
          toolUseId: ev.toolUseId,
          transcriptAvailable: ev.transcriptAvailable ?? null,
          bgStatus: ev.bgStatus ?? null,
          children: ev.children ?? null,
        });
      }
    }
  }
  return cards;
};
const rsWindowResp = await call("rs", S_(subId) + "/turn-window?turn=" + subTurnPromptId);
const rsWindowCards = extractSubagentCards(rsWindowResp);
check(
  "turn-window returns 200 with merged subagent children",
  rsWindowResp.status === 200 &&
    rsWindowCards.length === 2 &&
    rsWindowCards[0].transcriptAvailable === true &&
    rsWindowCards[0].children?.length === 5 &&
    rsWindowCards[1].transcriptAvailable === true &&
    rsWindowCards[1].children === null,
  { status: rsWindowResp.status, cards: rsWindowCards },
);
const tsMsgCards = extractSubagentCards(await call("ts", S_(subId) + "/messages"));
const rsMsgCards = extractSubagentCards(await call("rs", S_(subId) + "/messages"));
check("subagent cards in GET /messages TS==Rust", JSON.stringify(tsMsgCards) === JSON.stringify(rsMsgCards), { ts: tsMsgCards, rs: rsMsgCards });
check(
  "subagent cards have interleaved depth-1/depth-2 children, transcriptAvailable, and bgStatus",
  rsMsgCards.length === 2 &&
    rsMsgCards[0].transcriptAvailable === true &&
    rsMsgCards[0].bgStatus === "completed" &&
    rsMsgCards[0].children?.map((e) => (e.type === "tool_use" ? `use:${e.tool}` : e.type === "tool_result" ? `res:${e.toolUseId}` : e.type)).join(",") ===
      "use:Skill,use:Grep,res:toolu_grep,res:toolu_skill,text" &&
    rsMsgCards[1].transcriptAvailable === true &&
    rsMsgCards[1].children === null,
  { ts: tsMsgCards, rs: rsMsgCards },
);

finish("basic-chat-reads");
