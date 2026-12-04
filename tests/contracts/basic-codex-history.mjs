// Paired fixture: Codex chat history read back from rollouts as codex writes them — tool calls from
// `response_item` records and from `item_completed` items with their results, spawned agents with their
// own transcripts, rollbacks, compactions with `replacement_history` (the compact card, and one
// pre-compact segment per "load more"), a fork whose copied prefix takes its root's timestamps, and a
// rollout past 50 MiB. Both sides must answer GET /messages and GET /pre-compact-messages the same.
//
// Every rollout sits in ~/.codex/sessions, the folder both servers search (the home folder's, not
// CODEX_HOME's), once per side: the same thread id in two files, each naming its own side's project,
// so each server takes its own and passes over the other's.
import { mkdirSync, openSync, writeSync, closeSync, statSync, existsSync, readdirSync } from "node:fs";
import { Database } from "bun:sqlite";
import { compare, compareSides, comparePaths, check, finish, maskPaths, masks, HOMES } from "/contracts/basic-lib.mjs";

const roots = { ts: "/scratch/codex-history/ts/proj", rs: "/scratch/codex-history/rs/proj" };
for (const p of Object.values(roots)) mkdirSync(p, { recursive: true });
maskPaths("/scratch/codex-history/ts/", "/scratch/codex-history/rs/");
// The rollout file of each side differs only by the time in its name.
const stamp = { ts: "T08-00-00-", rs: "T08-00-01-" };
maskPaths(stamp.ts, stamp.rs);
const statusOnly = ({ status, type }) => ({ status, type });
await compareSides("add project", "/api/projects", "POST", { ts: { path: roots.ts, name: "proj" }, rs: { path: roots.rs, name: "proj" } }, { normalize: statusOnly });

const MiB = 1024 * 1024;
const dir = "/scratch/home/.codex/sessions/2026/11/02/";
mkdirSync(dir, { recursive: true });
const fileOf = (side, id) => dir + "rollout-2026-11-02" + stamp[side] + id + ".jsonl";

const tsDb = new Database(HOMES.ts + "/ppm.db");
const rsDb = new Database(HOMES.rs + "/ppm-rs.db");
const register = (id) => tsDb.query("INSERT INTO session_metadata(session_id, project_name, project_path, provider_id) VALUES(?, 'proj', ?, 'codex')").run(id, roots.ts);

/** One rollout on both sides, a record at a time; `cwd` is each side's project unless `parent` names the spawning thread. */
function rollout(id, { parent, started = "2026-11-02T08:00:00.000Z" } = {}) {
  const fds = Object.fromEntries(["ts", "rs"].map((side) => [side, openSync(fileOf(side, id), "w")]));
  let clock = Date.parse(started);
  let bytes = 0;
  const r = {
    at: () => new Date((clock += 1000)).toISOString(),
    put(record) {
      for (const side of ["ts", "rs"]) {
        const line = JSON.stringify(record).split("@CWD").join(roots[side]) + "\n";
        writeSync(fds[side], line);
        if (side === "ts") bytes += Buffer.byteLength(line);
      }
    },
    raw(text) { for (const fd of Object.values(fds)) writeSync(fd, text); },
    ev: (payload, timestamp = r.at()) => r.put({ timestamp, type: "event_msg", payload }),
    item: (item) => r.ev({ type: "item_completed", thread_id: id, turn_id: "x", item }),
    resp: (payload) => r.put({ timestamp: r.at(), type: "response_item", payload }),
    compacted: (message, history) => r.put({ timestamp: r.at(), type: "compacted", payload: { message, ...(history ? { replacement_history: history } : {}) } }),
    turn(n, fn) {
      const turnId = id.slice(0, 4) + "-turn-" + n;
      r.ev({ type: "task_started", turn_id: turnId });
      fn();
      r.ev({ type: "task_complete", turn_id: turnId });
    },
    size: () => bytes,
    close() { for (const fd of Object.values(fds)) closeSync(fd); },
  };
  r.put({ timestamp: r.at(), type: "session_meta", payload: { id, cwd: "@CWD", timestamp: started, cli_version: "0.163.0", ...(parent ? { parent_thread_id: parent, source: { subagent: "spawn" } } : {}) } });
  return r;
}

const ids = {
  responses: "c2000000-0000-4000-8000-000000000001",
  items: "c2000000-0000-4000-8000-000000000002",
  child: "c2000000-0000-4000-8000-000000000003",
  grandchild: "c2000000-0000-4000-8000-000000000004",
  compacted: "c2000000-0000-4000-8000-000000000005",
  root: "c2000000-0000-4000-8000-000000000006",
  fork: "c2000000-0000-4000-8000-000000000007",
  big: "c2000000-0000-4000-8000-000000000008",
  other: "c2000000-0000-4000-8000-000000000009",
};

// Tool calls written as `response_item` records (a rollout with no item records at all).
{
  register(ids.responses);
  const r = rollout(ids.responses);
  r.resp({ type: "message", role: "developer", content: [{ type: "input_text", text: "<permissions>" }] });
  r.turn(1, () => {
    r.ev({ type: "user_message", message: "list the files, then patch them" });
    r.resp({ type: "reasoning", summary: [{ type: "summary_text", text: "thinking" }] });
    r.resp({ type: "function_call", name: "shell_command", call_id: "call_1", arguments: JSON.stringify({ command: "ls -la", workdir: "@CWD" }) });
    r.resp({ type: "function_call_output", call_id: "call_1", output: "Exit code: 0\nWall time: 0.1 seconds\nOutput:\na\nb" });
    r.resp({ type: "function_call", name: "shell", call_id: "call_2", arguments: JSON.stringify({ command: "pwsh -NoProfile -Command Get-ChildItem" }) });
    r.resp({ type: "function_call_output", call_id: "call_2", output: { content: "Exit code: 1\nnope", success: false } });
    r.resp({ type: "custom_tool_call", name: "apply_patch", call_id: "call_3", input: "*** Begin Patch\n*** Update File: src/a.ts\n@@\n-old line\n+new line\n context\n*** Add File: src/b.ts\n+export {};\n*** Delete File: src/c.ts\n*** End Patch" });
    r.resp({ type: "custom_tool_call_output", call_id: "call_3", output: "Success. Updated the following files:\nM src/a.ts" });
    r.resp({ type: "custom_tool_call", name: "apply_patch", call_id: "call_4", input: "not a patch" });
    r.resp({ type: "custom_tool_call", name: "js_repl", call_id: "call_5", input: "1 + 1" });
    r.resp({ type: "function_call", name: "view_image", call_id: "call_6", arguments: "not json" });
    r.resp({ type: "function_call", name: "update_plan", call_id: "call_7", arguments: JSON.stringify(["step"]) });
    r.resp({ type: "web_search_call", call_id: "call_8", action: { type: "search", query: "codex" }, status: "completed" });
    r.resp({ type: "local_shell_call", call_id: "call_9", arguments: { command: ["echo", "hi"] } });
    r.resp({ type: "local_shell_call_output", call_id: "call_9", output: "hi\n" + "y".repeat(20000) });
    r.ev({ type: "agent_message", message: "Done. Patched three files." });
  });
  r.turn(2, () => {
    r.ev({ type: "user_message", message: "<ppm-shared-context>\nnotes\n</ppm-shared-context>\n\nand one more" });
    r.resp({ type: "function_call", name: "shell_command", call_id: "call_10", arguments: JSON.stringify({ command: "true" }) });
  });
  r.close();
}

// Tool calls written as `item_completed` items, a spawned agent (which spawns one of its own), and a rollback.
{
  register(ids.items);
  const g = rollout(ids.grandchild, { parent: ids.child });
  g.turn(1, () => {
    g.item({ type: "CommandExecution", id: "g1", command: ["/bin/bash", "-lc", "wc -l"], parsed_cmd: [{ type: "unknown", cmd: "wc -l" }], cwd: "@CWD", aggregated_output: "3\n", exit_code: 0, status: "completed" });
    g.item({ type: "AgentMessage", id: "g2", content: [{ type: "Text", text: "three lines" }] });
  });
  g.close();
  const c = rollout(ids.child, { parent: ids.items });
  c.turn(1, () => {
    c.item({ type: "SubAgentActivity", id: "call_g", kind: "started", agent_thread_id: ids.grandchild, agent_path: "/root/simplify/count" });
    c.item({ type: "SubAgentActivity", id: "subagent-completed-g", kind: "completed", agent_thread_id: ids.grandchild, agent_path: "/root/simplify/count" });
    c.item({ type: "FileChange", id: "c1", changes: { ["@CWD/x.ts"]: { type: "update", unified_diff: "@@ -1 +1 @@\n-a\n+b\n\n\nMoved to: y.ts" } }, status: "completed" });
  });
  c.ev({ type: "task_complete", error: JSON.stringify({ error: { message: "The usage limit was reached." } }) });
  c.close();
  const r = rollout(ids.items);
  r.resp({ type: "function_call", name: "shell_command", call_id: "ignored", arguments: "{}" });
  r.turn(1, () => {
    r.item({ type: "UserMessage", id: "u1", content: [{ type: "text", text: "look at this" }, { type: "local_image", path: "@CWD/shot.png" }, { type: "localImage", path: "@CWD/shot.png" }] });
    r.item({ type: "Reasoning", id: "r1", summary: ["x"] });
    r.item({ type: "CommandExecution", id: "i1", command: ["/bin/bash", "-lc", "cat a && cat b"], parsed_cmd: [{ type: "read", cmd: "cat a" }, { type: "read", cmd: "cat b" }, { type: "read", cmd: "  " }], cwd: "@CWD", aggregated_output: "aaa\nbbb", exit_code: 0, status: "completed" });
    r.item({ type: "CommandExecution", id: "i2", command: "powershell.exe -c rm x", cwd: "@CWD", aggregated_output: "", status: "declined" });
    r.item({ type: "CommandExecution", id: "i3", command: ["false"], cwd: "@CWD", stdout: "", exit_code: 1, status: { type: "failed" } });
    r.item({ type: "FileChange", id: "i4", changes: { ["@CWD/new.ts"]: { type: "add", content: "export const a = 1;\n" }, ["@CWD/old.ts"]: { type: "delete", content: "@@\n-gone\n" } }, status: "completed" });
    r.item({ type: "FileChange", id: "i5", changes: {}, status: "completed" });
    r.item({ type: "ImageView", id: "i6", path: "@CWD/shot.png" });
    r.item({ type: "Extension", id: "i7", kind: "image_generation", savedPath: "@CWD/gen.png", revisedPrompt: "a cat" });
    r.item({ type: "Extension", id: "i8", kind: "image_gen", failure: "policy" });
    r.item({ type: "WebSearch", id: "i9", query: "codex rollout", result: "x".repeat(100) });
    r.item({ type: "SubAgentActivity", id: "call_c", kind: "started", agent_thread_id: ids.child, agent_path: "/root/simplify" });
    r.item({ type: "SubAgentActivity", id: "call_missing", kind: "started", agent_thread_id: ids.other, agent_path: "/root/gone" });
    r.item({ type: "SubAgentActivity", id: "subagent-completed-c", kind: "completed", agent_thread_id: ids.child, agent_path: "/root/simplify" });
    r.item({ type: "subAgentActivity", id: "subagent-completed-m", kind: "failed", agentThreadId: ids.other });
    r.item({ type: "AgentMessage", id: "q1", questions: [{ id: "pick", question: "Which one?", header: "Choice", options: ["a", { label: "b", description: "the second" }, { nope: 1 }] }, { question: "  " }] });
    r.item({ type: "AgentMessage", id: "a1", content: [{ type: "Text", text: "Here is what I found." }] });
  });
  r.turn(2, () => {
    r.item({ type: "UserMessage", id: "u2", content: [{ type: "text", text: "undo that" }] });
    r.item({ type: "AgentMessage", id: "a2", content: [{ type: "Text", text: "undone" }] });
  });
  r.ev({ type: "thread_rolled_back", num_turns: 1 });
  r.turn(3, () => {
    r.item({ type: "UserMessage", id: "u3", content: [{ type: "text", text: "then this" }] });
    r.item({ type: "DeveloperMessage", id: "d3", content: "x" });
    r.item({ type: "AgentMessage", id: "a3", content: [{ type: "Text", text: "ok" }] });
  });
  // A partial last line is not a record yet.
  r.raw('{"timestamp":"2026-11-02T09:00:00.000Z","type":"event_msg","payload":{"type":"agent_message","message":"half');
  r.close();
}

// Three compactions, two carrying `replacement_history`: the view starts over at the newest, headed by its card.
{
  register(ids.compacted);
  const r = rollout(ids.compacted);
  r.turn(1, () => { r.ev({ type: "user_message", message: "first stretch" }); r.ev({ type: "agent_message", message: "first answer" }); });
  r.compacted("Summary one");
  r.turn(2, () => {
    r.ev({ type: "user_message", message: "second stretch" });
    r.resp({ type: "function_call", name: "shell_command", call_id: "s2", arguments: JSON.stringify({ command: "make" }) });
    r.resp({ type: "function_call_output", call_id: "s2", output: "Exit code: 2" });
  });
  r.compacted("Summary two", [
    { type: "message", role: "user", content: [{ type: "input_text", text: "<ppm-shared-context>\nx\n</ppm-shared-context>\n\nsecond stretch" }] },
    { type: "message", role: "developer", content: [{ type: "input_text", text: "rules" }] },
    { type: "message", role: "assistant", content: [{ type: "output_text", text: "carried answer" }] },
    { type: "compaction_summary", encrypted_content: "zzz" },
    { type: "message", role: "user", content: "plain string content" },
  ]);
  r.turn(3, () => { r.ev({ type: "user_message", message: "third stretch" }); r.ev({ type: "agent_message", message: "third answer" }); });
  r.compacted("", [{ type: "message", role: "user", content: [{ type: "input_text", text: "third stretch" }] }]);
  r.turn(4, () => { r.ev({ type: "user_message", message: "newest" }); r.ev({ type: "agent_message", message: "newest answer" }); });
  r.close();
}

// A fork: codex copies the root's records with the fork moment's timestamps, then the two diverge.
{
  register(ids.root);
  register(ids.fork);
  const root = rollout(ids.root, { started: "2026-11-01T07:00:00.000Z" });
  const fork = rollout(ids.fork, { started: "2026-11-02T12:00:00.000Z" });
  for (const n of [1, 2]) {
    for (const r of [root, fork]) r.turn(n, () => { r.ev({ type: "user_message", message: `shared question ${n}` }); r.ev({ type: "agent_message", message: `shared answer ${n}` }); });
  }
  root.turn(3, () => { root.ev({ type: "user_message", message: "root goes on" }); root.ev({ type: "agent_message", message: "root answer" }); });
  fork.turn(3, () => { fork.ev({ type: "user_message", message: "fork goes elsewhere" }); fork.ev({ type: "agent_message", message: "shared answer 2" }); });
  root.close();
  fork.close();
  tsDb.query("INSERT INTO session_branches(child_id, parent_id, fork_msg_id, root_id, fork_ordinal, kind) VALUES(?, ?, 'rollout-3', ?, 3, 'fork')").run(ids.fork, ids.root, ids.root);
  rsDb.query("INSERT INTO chat_branches(child, parent, fork_msg_id, fork_ordinal, root_id, kind) VALUES(?, ?, 'rollout-3', 3, ?, 'fork')").run(ids.fork, ids.root, ids.root);
}

// A chat whose recorded rename is empty, with its own rollout: read under its own id (rows written with the renames below).
const emptyRename = "c2000000-0000-4000-8000-0000000000ee";
{
  register(emptyRename);
  const r = rollout(emptyRename);
  r.turn(1, () => { r.ev({ type: "user_message", message: "empty rename question" }); r.ev({ type: "agent_message", message: "empty rename answer" }); });
  r.close();
}

// A chat renamed to a thread whose own row has no thread id yet, asked for with no provider named: the recorded provider reads it.
const unnamed = { from: "c2000000-0000-4000-8000-0000000000f0", to: "c2000000-0000-4000-8000-0000000000f1" };
{
  register(unnamed.to);
  const r = rollout(unnamed.to);
  r.turn(1, () => { r.ev({ type: "user_message", message: "unnamed provider question" }); r.ev({ type: "agent_message", message: "unnamed provider answer" }); });
  r.close();
}

// Past 50 MiB: tool calls with large outputs, a compaction with `replacement_history` half way.
{
  register(ids.big);
  const r = rollout(ids.big);
  const PAD = "o".repeat(256 * 1024);
  let n = 0;
  const stretch = (target) => {
    while (r.size() < target) {
      n++;
      r.turn(n, () => {
        r.ev({ type: "user_message", message: `big question ${n}` });
        r.resp({ type: "function_call", name: "shell_command", call_id: `b${n}`, arguments: JSON.stringify({ command: `cat big-${n}` }) });
        r.resp({ type: "function_call_output", call_id: `b${n}`, output: `Exit code: ${n % 7 === 0 ? 1 : 0}\n` + PAD });
        r.ev({ type: "agent_message", message: `big answer ${n}` });
      });
    }
  };
  stretch(26 * MiB);
  r.compacted("Big summary", [{ type: "message", role: "user", content: [{ type: "input_text", text: "big question 1" }] }]);
  stretch(53 * MiB);
  r.close();
}
tsDb.close();
rsDb.close();

const sizes = Object.fromEntries(["ts", "rs"].map((side) => [side, statSync(fileOf(side, ids.big)).size]));
check("the big rollout is past 50 MiB on both sides", sizes.ts > 50 * MiB && sizes.rs > 50 * MiB, sizes);

/** The compact card is stamped with the moment it is read. */
const undated = (view) => {
  const strip = (m) => (typeof m?.id === "string" && m.id.startsWith("codex-compact-") ? { ...m, timestamp: "@NOW" } : m);
  const data = view.body?.data;
  if (Array.isArray(data)) return { ...view, body: { ...view.body, data: data.map(strip) } };
  if (Array.isArray(data?.messages)) return { ...view, body: { ...view.body, data: { ...data, messages: data.messages.map(strip) } } };
  return view;
};
const base = (id) => "/api/project/proj/chat/sessions/" + id + "/messages?providerId=codex";
/** Every object's keys, in order, without values: the comparison ignores key order, the answer's bytes do not. */
const shape = (v) => (Array.isArray(v) ? v.map(shape) : v && typeof v === "object" ? Object.entries(v).map(([k, x]) => [k, shape(x)]) : 0);
const sameShape = (label, [ts, rs]) =>
  check(`${label}: keys in the reference's order`, JSON.stringify(shape(ts.body)) === JSON.stringify(shape(rs.body)), { ts: Object.keys(ts.body?.data ?? {}), rs: Object.keys(rs.body?.data ?? {}) });
for (const [name, id] of Object.entries(ids)) {
  if (name === "child" || name === "grandchild" || name === "other") continue;
  const whole = await compare(`${name}: the whole history`, base(id), "GET", undefined, { normalize: undated });
  sameShape(`${name}: the whole history`, whole);
  const [ts] = whole;
  const total = ts.body?.data?.total ?? 0;
  check(`${name}: the reference answers messages`, ts.status === 200 && total > 0, { status: ts.status, total });
  sameShape(`${name}: the newest page`, await compare(`${name}: the newest page`, base(id) + "&limit=2", "GET", undefined, { normalize: undated }));
  sameShape(`${name}: an older page`, await compare(`${name}: an older page`, base(id) + "&limit=2&before=" + Math.max(0, total - 2), "GET", undefined, { normalize: undated }));
}
// A chat asked for by the id it had before Codex named its thread: the thread's history, and the id it goes by now.
{
  const old = "c2000000-0000-4000-8000-0000000000aa";
  const ts = new Database(HOMES.ts + "/ppm.db");
  ts.query("INSERT INTO session_metadata(session_id, project_name, project_path, provider_id, migrated_to) VALUES(?, 'proj', ?, 'codex', ?)").run(old, roots.ts, ids.items);
  ts.close();
  const rs = new Database(HOMES.rs + "/ppm-rs.db");
  rs.query("INSERT INTO chat_sessions(id, project, title, created) VALUES(?, 'proj', 'old', '2026-11-02T08:00:00.000Z')").run(old);
  rs.query("INSERT INTO codex_sessions(id, thread_id) VALUES(?, ?)").run(old, ids.items);
  rs.close();
  const migrated = await compare("an older id: the thread's history", base(old), "GET", undefined, { normalize: undated });
  sameShape("an older id", migrated);
  check("an older id: the answer names the id the chat goes by", migrated[0].body?.data?.canonicalSessionId === ids.items, migrated[0].body?.data?.canonicalSessionId);
  sameShape("an older id: a page", await compare("an older id: a page", base(old) + "&limit=2", "GET", undefined, { normalize: undated }));
}
await compare("a thread with no rollout answers nothing", base(ids.other));

const [items] = await compare("items: the history again", base(ids.items));
const agent = (items.body?.data?.messages ?? []).flatMap((m) => m.events ?? []).find((e) => e.toolUseId === "subagent-" + ids.child && e.type === "tool_use");
check("items: the spawned agent's transcript hangs under its card", agent?.transcriptAvailable === true && (agent.children ?? []).some((e) => e.tool === "Agent"), agent);
const [responses] = await compare("responses: the history again", base(ids.responses));
check("responses: every call is on the assistant turn that follows it", (responses.body?.data?.messages ?? []).some((m) => (m.events ?? []).filter((e) => e.type === "tool_use").length >= 9), responses.body?.data?.messages?.map((m) => m.events?.length));
const [compacted] = await compare("compacted: the history again", base(ids.compacted), "GET", undefined, { normalize: undated });
const first = compacted.body?.data?.messages?.[0];
check("compacted: the newest boundary's card heads the view", first?.id === `codex-compact-${ids.compacted}#3` && first?.role === "assistant", first);
const [fork] = await compare("fork: the history again", base(ids.fork));
const forkTimes = (fork.body?.data?.messages ?? []).map((m) => m.timestamp);
check("fork: the shared prefix carries the root's times and the rest its own", forkTimes.slice(0, 4).every((t) => t?.startsWith("2026-11-01")) && forkTimes.slice(4).every((t) => t?.startsWith("2026-11-02")), forkTimes);

// A chat renamed more than once (`resolveMigratedSession`): every rename followed, at most eight, stopping before an id already
// seen. The history and its versions are those of the id it resolves to (here a fork, whose version map is not empty), and the
// answer names that id.
{
  const hop = (n) => "c2000000-0000-4000-8000-0000000001" + String(n).padStart(2, "0");
  const ts = new Database(HOMES.ts + "/ppm.db");
  const rs = new Database(HOMES.rs + "/ppm-rs.db");
  const rename = (from, to) => {
    ts.query("INSERT INTO session_metadata(session_id, project_name, project_path, provider_id, migrated_to) VALUES(?, 'proj', ?, 'codex', ?) ON CONFLICT(session_id) DO UPDATE SET migrated_to = excluded.migrated_to").run(from, roots.ts, to);
    rs.query("INSERT OR IGNORE INTO chat_sessions(id, project, title, created) VALUES(?, 'proj', 'renamed', '2026-11-02T08:00:00.000Z')").run(from);
    rs.query("INSERT INTO codex_sessions(id, thread_id) VALUES(?, ?)").run(from, to);
  };
  const resolvesTo = async (label, id, target) => {
    const pair = await compare(label, base(id), "GET", undefined, { normalize: undated });
    sameShape(label, pair);
    const data = pair[0].body?.data;
    check(label + ": the answer names " + target.slice(-3), data?.canonicalSessionId === target, data?.canonicalSessionId);
    check(label + ": the history and the versions of " + target.slice(-3), (data?.messages?.length ?? 0) > 0 && Object.keys(data?.versionMap ?? {}).length > 0, { total: data?.total, versionMap: data?.versionMap });
    return pair;
  };
  // Two renames: A → B → the fork.
  rename(hop(0), hop(1));
  rename(hop(1), ids.fork);
  await resolvesTo("renamed twice, asked for by the first id", hop(0), ids.fork);
  await resolvesTo("renamed twice, asked for by the second id", hop(1), ids.fork);
  sameShape("renamed twice: a page", await compare("renamed twice: a page", base(hop(0)) + "&limit=2", "GET", undefined, { normalize: undated }));
  // Eight renames reach the fork, which was renamed once more: the ninth is not followed.
  for (let n = 2; n < 7; n++) rename(hop(n), hop(n + 1));
  rename(hop(7), hop(0));
  rename(ids.fork, hop(8));
  await resolvesTo("renamed nine times: the eighth id", hop(2), ids.fork);
  // A loop of renames stops before the id it started from.
  rename(hop(9), ids.root);
  rename(ids.root, hop(9));
  await resolvesTo("a loop of renames", hop(9), ids.root);
  await compare("a loop of renames, asked for by the other id", base(ids.root), "GET", undefined, { normalize: undated });
  // An empty rename is no rename: the chat is read under its own id.
  rename(emptyRename, "");
  const empty = await compare("an empty rename", base(emptyRename), "GET", undefined, { normalize: undated });
  sameShape("an empty rename", empty);
  check("an empty rename: its own history, under its own id", empty.every((side) => (side.body?.data?.messages ?? []).some((m) => m.content === "empty rename answer") && side.body?.data?.canonicalSessionId === undefined), empty.map((side) => side.body?.data?.total));
  // No provider named: rows (from → to) and (to, no thread id) both name the chat, and either makes it Codex.
  rename(unnamed.from, unnamed.to);
  rs.query("INSERT INTO chat_sessions(id, project, title, created) VALUES(?, 'proj', 'unnamed', '2026-11-02T08:00:00.000Z')").run(unnamed.to);
  rs.query("INSERT INTO codex_sessions(id, thread_id) VALUES(?, NULL)").run(unnamed.to);
  for (const [label, id] of [["no provider named, asked for by the old id", unnamed.from], ["no provider named, asked for by the thread", unnamed.to]]) {
    const pair = await compare(label, "/api/project/proj/chat/sessions/" + id + "/messages", "GET", undefined, { normalize: undated });
    sameShape(label, pair);
    check(label + ": Codex reads the thread's history", pair.every((side) => (side.body?.data?.messages ?? []).some((m) => m.content === "unnamed provider answer")), pair.map((side) => side.body?.data?.total));
  }
  ts.close();
  rs.close();
}

// Scrolling to the top: one segment per request, each headed by the boundary before it.
const preCompact = (id, before) => Object.fromEntries(["ts", "rs"].map((side) => [side,
  "/api/project/proj/chat/pre-compact-messages?jsonlPath=" + encodeURIComponent(fileOf(side, id)) + (before ? "&before=" + encodeURIComponent(before) : "")]));
const segments = [];
for (const [id, count] of [[ids.compacted, 3], [ids.big, 1], [ids.responses, 0]]) {
  for (const before of [undefined, `codex-compact-${id}`, ...Array.from({ length: count + 1 }, (_, i) => `codex-compact-${id}#${i + 1}`), `codex-compact-${id}#0`]) {
    const pair = await comparePaths(`pre-compact ${id.slice(-1)} before ${before ?? "nothing"}`, preCompact(id, before), "GET", undefined, { normalize: undated });
    sameShape(`pre-compact ${id.slice(-1)} before ${before ?? "nothing"}`, pair);
    const [ts] = pair;
    segments.push({ id: id.slice(-1), before, status: ts.status, count: ts.body?.data?.length });
  }
}
check("every compacted segment answers messages", segments.filter((s) => s.id !== "1").every((s) => s.status === 200 && s.count > 0), segments);
// The jail: outside the Codex sessions folders, a folder, a missing file, another project's rollout.
const same = (label, path) => comparePaths(label, { ts: path, rs: path });
await same("pre-compact refuses a file outside the Codex sessions", "/api/project/proj/chat/pre-compact-messages?jsonlPath=" + encodeURIComponent(roots.ts + "/../x.jsonl"));
await same("pre-compact: a missing rollout", "/api/project/proj/chat/pre-compact-messages?jsonlPath=" + encodeURIComponent(dir + "rollout-none-" + ids.other + ".jsonl"));
await same("pre-compact: not a rollout", "/api/project/proj/chat/pre-compact-messages?jsonlPath=" + encodeURIComponent(dir + "x.txt"));
await comparePaths("pre-compact: another project's rollout answers nothing", { ts: preCompact(ids.compacted).rs, rs: preCompact(ids.compacted).ts });

// Copies of real rollouts, when the runner is given them (PPM_CODEX_REAL_ROLLOUTS): read-only, in a project of their own.
const realDir = "/scratch/home/.codex/sessions/2026/real/";
const realFiles = existsSync(realDir) ? readdirSync(realDir).filter((f) => /^rollout-.*\.jsonl$/.test(f)) : [];
if (realFiles.length) {
  // A real chat may quote this suite and its per-side folders (a chat that read this file does), and both sides read the one
  // shared project and folder here: masking each side's own folder would make the same text differ.
  masks.ts.length = 0;
  masks.rs.length = 0;
  const realRoot = "/scratch/codex-history/real";
  mkdirSync(realRoot, { recursive: true });
  await compareSides("add the real rollouts' project", "/api/projects", "POST", { ts: { path: realRoot, name: "real" }, rs: { path: realRoot, name: "real" } }, { normalize: statusOnly });
  const db = new Database(HOMES.ts + "/ppm.db");
  for (const f of realFiles) {
    const id = f.match(/([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})\.jsonl$/)[1];
    db.query("INSERT INTO session_metadata(session_id, project_name, project_path, provider_id) VALUES(?, 'real', ?, 'codex')").run(id, realRoot);
  }
  db.close();
  for (const f of realFiles) {
    const id = f.match(/([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})\.jsonl$/)[1];
    const url = "/api/project/real/chat/sessions/" + id + "/messages?providerId=codex";
    const whole = await compare(`real ${id.slice(0, 8)} (${(statSync(realDir + f).size / MiB).toFixed(0)} MiB): the whole history`, url, "GET", undefined, { normalize: undated });
    sameShape(`real ${id.slice(0, 8)}: the whole history`, whole);
    const [ts] = whole;
    const total = ts.body?.data?.total ?? 0;
    check(`real ${id.slice(0, 8)}: the reference answers messages`, ts.status === 200 && total > 0, { status: ts.status, total });
    sameShape(`real ${id.slice(0, 8)}: the newest page`, await compare(`real ${id.slice(0, 8)}: the newest page`, url + "&limit=20", "GET", undefined, { normalize: undated }));
    sameShape(`real ${id.slice(0, 8)}: an older page`, await compare(`real ${id.slice(0, 8)}: an older page`, url + "&limit=2&before=" + Math.max(0, total - 2), "GET", undefined, { normalize: undated }));
    const card = ts.body?.data?.messages?.[0]?.id ?? "";
    const boundaries = Number(card.match(/#(\d+)$/)?.[1] ?? 0);
    const path = "/api/project/real/chat/pre-compact-messages?jsonlPath=" + encodeURIComponent(realDir + f);
    for (let i = boundaries; i >= 1; i--) {
      const segPair = await compare(`real ${id.slice(0, 8)}: the segment before boundary ${i}`, path + "&before=" + encodeURIComponent(`codex-compact-${id}#${i}`), "GET", undefined, { normalize: undated });
      sameShape(`real ${id.slice(0, 8)}: the segment before boundary ${i}`, segPair);
      const [seg] = segPair;
      check(`real ${id.slice(0, 8)}: segment ${i} answers`, seg.status === 200, { status: seg.status, count: seg.body?.data?.length });
    }
  }
} else {
  console.log("SKIP real rollouts: PPM_CODEX_REAL_ROLLOUTS not given");
}

finish("basic-codex-history");
