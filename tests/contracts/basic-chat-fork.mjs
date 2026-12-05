// Paired fixture: forking a chat, whole or up to one message, over hand-written conversations with known record ids.
import { mkdirSync, writeFileSync, readFileSync, existsSync } from "node:fs";
import { call, check, finish, maskPaths, HOMES } from "/contracts/basic-lib.mjs";

const roots = { ts: "/scratch/basic-fork/ts/proj", rs: "/scratch/basic-fork/rs/proj" };
for (const p of Object.values(roots)) mkdirSync(p, { recursive: true });
maskPaths("/scratch/basic-fork/ts/", "/scratch/basic-fork/rs/");
maskPaths("-scratch-basic-fork-ts-", "-scratch-basic-fork-rs-");
maskPaths(HOMES.ts + "/", HOMES.rs + "/");
for (const side of ["ts", "rs"]) await call(side, "/api/projects", "POST", { path: roots[side], name: "proj" });
const slugOf = (side) => roots[side].replace(/[^a-zA-Z0-9]/g, "-");
const file = (side, id) => "/scratch/home/.claude/projects/" + slugOf(side) + "/" + id + ".jsonl";
const base = "/api/project/proj/chat/sessions/";

const make = async (title) => {
  const ids = {};
  for (const side of ["ts", "rs"]) ids[side] = (await call(side, "/api/project/proj/chat/sessions", "POST", { providerId: "claude", title })).body.data.id;
  return ids;
};
function conversation(id, cwd, steps) {
  let clock = Date.parse("2026-11-01T10:00:00.000Z");
  let parent = null;
  let n = 0;
  return steps.map((step) => {
    const uuid = "00000000-0000-4000-8000-" + String(++n).padStart(12, "0");
    const record = { parentUuid: parent, isSidechain: false, userType: "external", cwd, sessionId: id, version: "2.1.0", gitBranch: "main", uuid, timestamp: new Date((clock += 1000)).toISOString(), ...step };
    parent = uuid;
    return JSON.stringify(record);
  }).join("\n") + "\n";
}
const user = (content, extra = {}) => ({ type: "user", message: { role: "user", content }, ...extra });
const reply = (msgId, text) => ({ type: "assistant", message: { id: msgId, type: "message", role: "assistant", model: "claude-opus-5-5", content: [{ type: "text", text }], stop_reason: null, usage: { input_tokens: 1, output_tokens: 1 } } });
const U = (n) => "00000000-0000-4000-8000-" + String(n).padStart(12, "0");

const src = await make("Source chat");
const never = await make("Never run");
const renamed = await make("Before rename");
const compacted = await make("Compacted chat");
for (const side of ["ts", "rs"]) {
  mkdirSync("/scratch/home/.claude/projects/" + slugOf(side), { recursive: true });
  writeFileSync(file(side, src[side]), conversation(src[side], roots[side], [
    user("first question", { promptId: "11111111-aaaa-4aaa-8aaa-111111111111" }),
    reply("msg_1", "first answer"),
    user("second question", { promptId: "22222222-bbbb-4bbb-8bbb-222222222222" }),
    reply("msg_2", "second answer"),
  ]));
  await call(side, base + renamed[side], "PATCH", { title: "A name I chose" });
  // Two turns, a compaction that preserves nothing (the boundary starts a new chain), its summary, two more turns.
  writeFileSync(file(side, compacted[side]), conversation(compacted[side], roots[side], [
    user("old question one"),
    reply("msg_c1", "old answer one"),
    user("old question two"),
    reply("msg_c2", "old answer two"),
    { type: "system", subtype: "compact_boundary", content: "Conversation compacted", level: "info", parentUuid: null, logicalParentUuid: U(4), compactMetadata: { trigger: "auto", preTokens: 1000, postTokens: 10 } },
    user("This session is being continued from a previous conversation.", { isCompactSummary: true }),
    user("new question one"),
    reply("msg_c3", "new answer one"),
    user("new question two"),
    reply("msg_c4", "new answer two"),
  ]));
}

/** What a fork answered, with ids and times made comparable. */
const mask = (side, ids) => (v) => {
  let text = JSON.stringify(v).split(roots[side]).join("ROOT");
  for (const [name, set] of Object.entries(ids)) text = text.split(set[side]).join(name);
  return JSON.parse(text);
};
const view = (side, r, ids) => {
  const v = mask(side, ids)({ status: r.status, type: r.type, body: r.body });
  const d = v.body?.data;
  if (d) {
    if (d.id) d.id = "NEW";
    d.createdAt = typeof d.createdAt;
  }
  return v;
};
const lines = (side, id) => (existsSync(file(side, id)) ? readFileSync(file(side, id), "utf8").trim().split("\n").map((l) => JSON.parse(l)) : null);
/** A forked file with its fresh ids replaced by their order. */
const shape = (side, records, ids) => {
  if (!records) return null;
  const order = new Map(records.map((r, i) => [r.uuid, "R" + i]));
  return mask(side, ids)(records.map((r) => ({ ...r, uuid: order.get(r.uuid), parentUuid: r.parentUuid ? order.get(r.parentUuid) : null, ...(r.logicalParentUuid ? { logicalParentUuid: order.get(r.logicalParentUuid) ?? r.logicalParentUuid } : {}), sessionId: "NEW", timestamp: typeof r.timestamp })));
};
const canon = (v) => (Array.isArray(v) ? v.map(canon) : v && typeof v === "object" ? Object.fromEntries(Object.keys(v).sort().map((k) => [k, canon(v[k])])) : v);
const same = (label, a, b) => {
  const [x, y] = [canon(a), canon(b)];
  if (JSON.stringify(x) === JSON.stringify(y)) return check(label, true);
  // show only what differs: the first element of a list that is not equal, or the whole value
  if (Array.isArray(x) && Array.isArray(y)) {
    const i = x.findIndex((e, k) => JSON.stringify(e) !== JSON.stringify(y[k]));
    const k = i === -1 ? Math.min(x.length, y.length) : i;
    return check(label, false, { ts: { length: x.length, at: k, item: x[k] }, rs: { length: y.length, at: k, item: y[k] } });
  }
  return check(label, false, { ts: x, rs: y });
};
/** Every chat a fork made, in creation order on each side, so the two sides' ids can be given the same names. */
const created = { ts: [], rs: [] };
const fork = async (label, source, query = "", body, opts = {}) => {
  const ids = { SRC: source, NEVER: never, RENAMED: renamed, COMPACTED: compacted };
  const rs = {};
  for (const side of ["ts", "rs"]) {
    rs[side] = await call(side, base + source[side] + "/fork" + query, "POST", body, opts);
    if (rs[side].status === 201 && rs[side].body?.data?.id) created[side].push(rs[side].body.data.id);
  }
  const [a, b] = [view("ts", rs.ts, ids), view("rs", rs.rs, ids)];
  same("POST fork " + label + " -> " + rs.ts.status, a, b);
  const files = {};
  for (const side of ["ts", "rs"]) {
    const id = rs[side].body?.data?.id;
    files[side] = id ? shape(side, lines(side, id), ids) : null;
  }
  if ((files.ts || files.rs) && !(opts.hostOnly && process.env.PPM_RS_CLAUDE_SDK_HOST !== "1")) same("  the forked conversation file of " + label, files.ts, files.rs);
  return rs;
};

const whole = await fork("of a chat that has run, from the first message", src);
await fork("of a chat that never ran", never);
await fork("of a renamed chat", renamed);
await fork("with an empty body object", src, "", {});
await fork("with a null messageId", src, "", { messageId: null });
await fork("with an empty messageId", src, "", { messageId: "" });
await fork("after the first answer", src, "", { messageId: U(2) });
await fork("after the last answer", src, "", { messageId: U(4) });
await fork("at the first message", src, "", { messageId: U(1) });
await fork("at an assistant message id", src, "", { messageId: "msg_2" });
await fork("at a message that is not there", src, "", { messageId: "no-such-uuid" });
await fork("at a message of a chat with no conversation", never, "", { messageId: U(1) });
const edit1 = await fork("in edit mode", src, "?mode=edit", { messageId: U(2) });
await fork("in edit mode of a renamed chat", renamed, "?mode=edit", {});
await fork("with an unknown provider", src, "?providerId=nope", {});
// A Codex fork is not compared: the reference answers "Provider not found" where no Codex is installed, this server always has one.
await fork("with a body that is not JSON", src, "", "{not json");
await fork("with a body that is a string", src, "", "just text");
// across a compaction: whole, after the first answer past it, at its summary, and before it. A fork that copies the
// boundary is compared file for file only with the SDK host on: the old Rust copy keeps the boundary's
// `logicalParentUuid` on the source's record id, where the SDK gives the copy's (docs/deviations.md).
const hostOnly = { hostOnly: true };
await fork("of a compacted chat", compacted);
await fork("of a compacted chat after the first answer past the compaction", compacted, "", { messageId: U(8) }, hostOnly);
await fork("of a compacted chat at the compaction summary", compacted, "", { messageId: U(6) }, hostOnly);
await fork("of a compacted chat at an answer before the compaction", compacted, "", { messageId: U(2) });

// Versions of one edited message: every edit is a sibling under the original at the same user ordinal, whichever version
// was edited, and the history of any of them answers the same `versionMap`. Explicit forks sit in the tree too.
{
  const child = { ts: edit1.ts.body.data.id, rs: edit1.rs.body.data.id };
  const second = {};
  for (const side of ["ts", "rs"]) {
    const records = lines(side, child[side]);
    const r = await call(side, base + child[side] + "/fork?mode=edit", "POST", { messageId: records[1].uuid });
    check("a second edit, of the first edit, is made (" + side + ")", r.status === 201, r.body);
    second[side] = r.body.data.id;
    created[side].push(second[side]);
  }
  const names = (side) => new Map([[src[side], "SRC"], [never[side], "NEVER"], [renamed[side], "RENAMED"], ...created[side].map((id, i) => [id, "F" + i])]);
  const masked = (side, v) => {
    let text = JSON.stringify(v ?? null);
    for (const [id, name] of names(side)) text = text.split(id).join(name);
    return JSON.parse(text);
  };
  for (const [label, ids] of [["the source", src], ["the first edit", child], ["the second edit", second], ["a chat with no versions", never]]) {
    const got = {};
    for (const side of ["ts", "rs"]) got[side] = masked(side, (await call(side, base + ids[side] + "/messages")).body?.data?.versionMap);
    same("versionMap read from " + label, got.ts, got.rs);
  }
  // the list shows one row for the source's edits (the most recently active) and every explicit fork; compared by id only
  // because the two lists name and time their rows differently (docs/deviations.md)
  const listed = {};
  for (const side of ["ts", "rs"]) {
    const known = names(side);
    listed[side] = ((await call(side, "/api/project/proj/chat/sessions?limit=200")).body?.data?.sessions ?? []).map((s) => known.get(s.id)).filter(Boolean).sort();
  }
  same("the chats of the fork tree the list shows", listed.ts, listed.rs);
}

// the answer to a fork of an unknown chat, and of an unknown project
{
  const [a, b] = [await call("ts", base + "00000000-0000-4000-8000-0000000000ff/fork", "POST", {}), await call("rs", base + "00000000-0000-4000-8000-0000000000ff/fork", "POST", {})];
  const strip = (side) => (r) => JSON.parse(JSON.stringify({ status: r.status, data: r.body?.data ? { ...r.body.data, id: "NEW", createdAt: typeof r.body.data.createdAt } : r.body }).split(roots[side]).join("ROOT"));
  same("POST fork of an id nobody knows -> " + a.status, strip("ts")(a), strip("rs")(b));
  const [c, d] = [await call("ts", "/api/project/nope/chat/sessions/x/fork", "POST", {}), await call("rs", "/api/project/nope/chat/sessions/x/fork", "POST", {})];
  same("POST fork in an unknown project -> " + c.status, { s: c.status, b: c.body }, { s: d.status, b: d.body });
  const [e, f] = [await call("ts", base + src.ts + "/fork", "POST", {}, { login: false }), await call("rs", base + src.rs + "/fork", "POST", {}, { login: false })];
  same("POST fork needs the login -> " + e.status, { s: e.status, b: e.body }, { s: f.status, b: f.body });
}

// the fork is a chat of its own: listed, titled like its source, and carrying its own title when the source had one
// The chat list is not compared after a fork: the reference lists only chats with a conversation on disk, under the name
// the conversation gives them, which is a difference of the list route itself (docs/deviations.md).
for (const side of ["ts", "rs"]) {
  const id = whole[side].body.data.id;
  check("the whole fork exists as a chat (" + side + ")", (await call(side, base + id + "/pin", "PUT")).status === 200, null);
}
finish("basic-chat-fork");
