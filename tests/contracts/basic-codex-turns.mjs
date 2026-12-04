// Paired fixture: a Codex chat's turns — GET /turns, /turns/:turnId, /turn-window and /export.md with providerId=codex.
// Generated rollouts, one id on both sides, each side's copy where only that side looks: the reference in the Codex home (it knows
// the chat's project from its session_metadata row), ppm-rs in a registered Codex account's sessions folder. Covered: tool calls as
// response items and as item_completed records, a manual compaction with replacement_history (a turn with no prompt, folded into the
// one before), a rollback, a turn left open, an unknown and a rolled-back turn, a session with no rollout.
import { mkdirSync, writeFileSync } from "node:fs";
import { Database } from "bun:sqlite";
import { compare, compareSides, check, finish, maskPaths, HOMES } from "/contracts/basic-lib.mjs";

const roots = { ts: "/scratch/codex-turns/ts/proj", rs: "/scratch/codex-turns/rs/proj" };
for (const p of Object.values(roots)) mkdirSync(p, { recursive: true });
maskPaths("/scratch/codex-turns/ts/", "/scratch/codex-turns/rs/");
const statusOnly = ({ status, type }) => ({ status, type });
await compareSides("add project", "/api/projects", "POST", { ts: { path: roots.ts, name: "proj" }, rs: { path: roots.rs, name: "proj" } }, { normalize: statusOnly });

const accountHome = HOMES.rs + "/codex-accounts/turns";
const rsDb = new Database(HOMES.rs + "/ppm-rs.db");
rsDb.query("INSERT INTO managed_accounts(provider, id, metadata, credentials) VALUES('codex', 'turns', ?, '{}')").run(JSON.stringify({ id: "turns", home: accountHome }));
rsDb.close();

const ids = {
  resp: "c2000000-0000-4000-8000-000000000001",
  items: "c2000000-0000-4000-8000-000000000002",
  missing: "c2000000-0000-4000-8000-000000000003",
};
const tsDb = new Database(HOMES.ts + "/ppm.db");
for (const id of Object.values(ids)) {
  tsDb.query("INSERT INTO session_metadata(session_id, project_name, project_path, provider_id) VALUES(?, 'proj', ?, 'codex')").run(id, roots.ts);
}
tsDb.close();

/** Writes one rollout to both sides from records built per side (only `session_meta.cwd` differs). */
function rollout(id, build) {
  for (const side of ["ts", "rs"]) {
    let clock = Date.parse("2026-11-01T08:00:00.000Z");
    const at = () => new Date((clock += 1000)).toISOString();
    const out = [{ timestamp: at(), type: "session_meta", payload: { id, cwd: roots[side], timestamp: "2026-11-01T08:00:00.000Z", cli_version: "0.160.0" } }];
    const ev = (payload) => out.push({ timestamp: at(), type: "event_msg", payload });
    const resp = (payload) => out.push({ timestamp: at(), type: "response_item", payload });
    const raw = (type, payload) => out.push({ timestamp: at(), type, payload });
    build({ ev, resp, raw, started: (t) => ev({ type: "task_started", turn_id: t }), done: (t) => ev({ type: "task_complete", turn_id: t }), said: (m) => ev({ type: "user_message", message: m }), answered: (m) => ev({ type: "agent_message", message: m }) });
    const text = out.map((r) => JSON.stringify(r)).join("\n") + "\n";
    const dirs = side === "ts" ? ["/scratch/codex/sessions/2026/11/01/", "/scratch/home/.codex/sessions/2026/11/01/"] : [accountHome + "/sessions/2026/11/01/"];
    for (const dir of dirs) {
      mkdirSync(dir, { recursive: true });
      writeFileSync(dir + "rollout-2026-11-01T08-00-00-" + id + ".jsonl", text);
    }
  }
}

// Tool calls as response items, a manual compaction, a rollback, an open last turn.
rollout(ids.resp, ({ ev, resp, raw, started, done, said, answered }) => {
  started("turn-0001");
  said("list the files");
  resp({ type: "function_call", name: "shell_command", call_id: "c1", arguments: JSON.stringify({ command: "ls -la", workdir: "/w" }) });
  resp({ type: "function_call_output", call_id: "c1", output: "Exit code: 0\na\nb" });
  resp({ type: "function_call", name: "shell_command", call_id: "c2", arguments: JSON.stringify({ command: "cat missing" }) });
  resp({ type: "function_call_output", call_id: "c2", output: "Exit code: 1\nno such file" });
  answered("two files, `a` and `b`");
  done("turn-0001");
  started("turn-0002");
  said("add a file");
  resp({ type: "custom_tool_call", name: "apply_patch", call_id: "c3", input: "*** Begin Patch\n*** Add File: c.txt\n+hi\n*** End Patch" });
  resp({ type: "custom_tool_call_output", call_id: "c3", output: "Success" });
  answered("added c.txt");
  done("turn-0002");
  // A manual /compact: a turn with no prompt, which belongs to the turn before it.
  started("turn-0003");
  raw("compacted", { message: "Summary so far", replacement_history: [
    { type: "message", role: "user", content: [{ type: "input_text", text: "list the files" }] },
    { type: "message", role: "assistant", content: [{ type: "output_text", text: "two files" }] },
  ] });
  ev({ type: "context_compacted" });
  done("turn-0003");
  started("turn-0004");
  said("what changed");
  answered("only c.txt");
  done("turn-0004");
  // Only shared context: no prompt of its own, so it too belongs to the turn before it.
  started("turn-004b");
  said("<ppm-shared-context>\nnot shown\n</ppm-shared-context>");
  answered("noted");
  done("turn-004b");
  started("turn-0005");
  said("undo that");
  answered("undone");
  done("turn-0005");
  ev({ type: "thread_rolled_back", num_turns: 1 });
  started("turn-0006");
  said("start over");
  resp({ type: "function_call", name: "shell_command", call_id: "c4", arguments: JSON.stringify({ command: "git status" }) });
  answered("working");
});

// Tool calls as item_completed records (which win over response items), steering, an error.
rollout(ids.items, ({ ev, resp, started, done, said, answered }) => {
  started("turn-00a1");
  said("run the tests");
  resp({ type: "function_call", name: "x", call_id: "ignored", arguments: "{}" });
  ev({ type: "item_completed", item: { type: "CommandExecution", id: "i1", command: ["bash", "-lc", "bun test"], parsed_cmd: [{ cmd: "bun test" }], cwd: "/w", aggregated_output: "1 fail", exit_code: 1, status: "completed" } });
  ev({ type: "item_completed", item: { type: "FileChange", id: "i2", changes: { "/w/a.ts": { type: "update", unified_diff: "@@\n-old\n+new" } }, status: "completed" } });
  said("also lint");
  ev({ type: "item_completed", item: { type: "AgentMessage", id: "m1", content: [{ type: "text", text: "one test fails; fixed a.ts" }] } });
  done("turn-00a1");
  started("turn-00a2");
  said("why");
  ev({ type: "error", message: "stream disconnected" });
  ev({ type: "item_completed", item: { type: "AgentMessage", id: "m2", content: [{ type: "text", text: "a typo" }] } });
  done("turn-00a2");
});

const base = (id) => "/api/project/proj/chat/sessions/" + id;
const q = "providerId=codex";
// The export names the moment it was made; everything else must match byte for byte.
const exported = (view) => (typeof view.body === "string" ? { ...view, body: view.body.replace(/exported \d{4}-\d\d-\d\dT[\d:.]+Z/, "exported @T") } : view);

for (const [label, id] of [["response items", ids.resp], ["item records", ids.items]]) {
  const [list] = await compare(label + ": the list", base(id) + "/turns?" + q);
  check(label + ": the reference lists turns", list.status === 200 && (list.body?.data?.turns?.length ?? 0) >= 2, list.body);
  const turns = list.body?.data?.turns ?? [];
  for (const t of turns) {
    await compare(label + ": turn " + t.turnId, base(id) + "/turns/" + t.turnId + "?" + q);
    await compare(label + ": window around " + t.turnId, base(id) + "/turn-window?" + q + "&turn=" + t.turnId);
    await compare(label + ": window after " + t.turnId, base(id) + "/turn-window?" + q + "&afterTurn=" + t.turnId + "&count=10");
    await compare(label + ": window before " + t.turnId, base(id) + "/turn-window?" + q + "&beforeTurn=" + t.turnId + "&count=10");
  }
  await compare(label + ": a narrow window", base(id) + "/turn-window?" + q + "&turn=" + turns[0]?.turnId + "&before=0&after=0");
  await compare(label + ": the export", base(id) + "/export.md?" + q, "GET", undefined, { normalize: exported, headers: ["content-disposition"] });
  await compare(label + ": an unknown turn", base(id) + "/turns/turn-9999?" + q);
  await compare(label + ": a window on an unknown turn", base(id) + "/turn-window?" + q + "&turn=turn-9999");
  await compare(label + ": resolve an unknown key", base(id) + "/turns?" + q + "&resolve=nothing-like-it");
}

// A native turn id resolves to the visible turn that owns it; the manual compaction's to the turn before it.
for (const key of ["turn-0001", "turn-0003", "turn-004b", "turn-0005", "turn-0006"]) {
  const [r] = await compare("resolve " + key, base(ids.resp) + "/turns?" + q + "&resolve=" + key);
  if (key === "turn-0003") check("the reference folds the compaction's turn into the one before it", r.body?.data?.resolved?.turnId === "turn-0002", r.body?.data?.resolved);
}
const [win] = await compare("a window over every turn", base(ids.resp) + "/turn-window?" + q + "&turn=turn-0001&after=10");
const winIds = (win.body?.data?.messages ?? []).map((m) => m.id);
check("the reference prefixes every window message id with its turn", winIds.length > 4 && winIds.every((id) => /^turn-00\w\w:/.test(id)), winIds);
check("the window holds a compaction marker and tool events", (win.body?.data?.messages ?? []).some((m) => m.content === "(context compacted here)") && (win.body?.data?.messages ?? []).some((m) => m.events?.some((e) => e.type === "tool_result")), win.body?.data?.messages);
await compare("resolve a key past 128 characters", base(ids.resp) + "/turns?" + q + "&resolve=" + "k".repeat(129));
const [gone] = await compare("a rolled-back turn", base(ids.resp) + "/turns/turn-0005?" + q);
check("the reference answers 410 for a rolled-back turn", gone.status === 410, gone.body);
await compare("a window on a rolled-back turn", base(ids.resp) + "/turn-window?" + q + "&turn=turn-0005");
await compare("an invalid turn id", base(ids.resp) + "/turns/" + encodeURIComponent("bad id!") + "?" + q);
await compare("a window with two anchors", base(ids.resp) + "/turn-window?" + q + "&turn=turn-0001&afterTurn=turn-0002");

// A session the index cannot find, and one asked in another project's words.
await compare("a session with no rollout: the list", base(ids.missing) + "/turns?" + q);
await compare("a session with no rollout: one turn", base(ids.missing) + "/turns/turn-0001?" + q);
await compare("a session with no rollout: the window", base(ids.missing) + "/turn-window?" + q + "&turn=turn-0001");
await compare("a session with no rollout: the export", base(ids.missing) + "/export.md?" + q);
await compare("an invalid session id", "/api/project/proj/chat/sessions/x/turns?" + q);
await compare("an unknown project", "/api/project/nope/chat/sessions/" + ids.resp + "/turns?" + q);

// The same chat asked as a Claude chat has no transcript.
await compare("the codex chat asked as claude", base(ids.resp) + "/turns");

// A title stored for the chat names it in one turn and in the export.
for (const [home, file] of [[HOMES.ts, "ppm.db"], [HOMES.rs, "ppm-rs.db"]]) {
  const db = new Database(home + "/" + file);
  db.query("INSERT OR REPLACE INTO session_titles(session_id, title) VALUES(?, 'Tests and lint')").run(ids.items);
  db.close();
}
await compare("one turn with a stored title", base(ids.items) + "/turns/turn-00a2?" + q);
await compare("the export with a stored title", base(ids.items) + "/export.md?" + q, "GET", undefined, { normalize: exported, headers: ["content-disposition"] });

// The download's name from a stored title: the ASCII fallback replaces each UTF-16 unit, the slug keeps letters and numbers
// (`\p{L}\p{N}`, not combining marks), and the cut is at 60 UTF-16 units — one that splits a surrogate pair is a URIError, a 500.
const titles = [
  ["a letter outside the BMP", "\u{20000}"],
  ["past 60 units", "a".repeat(70)],
  ["a pair ending at unit 60", "a".repeat(58) + "\u{20000}b"],
  ["a pair split by the cut", "a".repeat(59) + "\u{20000}"],
  ["a combining vowel sign", "\u0915\u093F \u0916"],
  ["no letter at all", "\u{1F389} !!"],
  ["dashes around the cut", "x".repeat(59) + " -- y"],
];
for (const [label, title] of titles) {
  for (const [home, file] of [[HOMES.ts, "ppm.db"], [HOMES.rs, "ppm-rs.db"]]) {
    const db = new Database(home + "/" + file);
    db.query("INSERT OR REPLACE INTO session_titles(session_id, title) VALUES(?, ?)").run(ids.items, title);
    db.close();
  }
  const [r] = await compare("export named from " + label, base(ids.items) + "/export.md?" + q, "GET", undefined, { normalize: exported, headers: ["content-disposition"] });
  if (label === "a letter outside the BMP") check("the reference writes one _ per UTF-16 unit", (r.headers["content-disposition"] ?? "").includes('filename="__.md"'), r.headers["content-disposition"]);
  if (label === "a pair split by the cut") check("the reference answers 500 for a name cut inside a pair", r.status === 500, r.body);
}

finish("basic-codex-turns");
