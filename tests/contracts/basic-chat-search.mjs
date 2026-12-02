// Paired fixture: a project's chat search, over chats made through the API and given conversations written by hand.
import { mkdirSync, utimesSync, writeFileSync } from "node:fs";
import { compare, compareSides, call, check, finish, maskPaths, HOMES, turn } from "/contracts/basic-lib.mjs";

const roots = { ts: "/scratch/basic-search/ts/proj", rs: "/scratch/basic-search/rs/proj" };
const others = { ts: "/scratch/basic-search/ts/other", rs: "/scratch/basic-search/rs/other" };
for (const p of [...Object.values(roots), ...Object.values(others)]) mkdirSync(p, { recursive: true });
maskPaths("/scratch/basic-search/ts/", "/scratch/basic-search/rs/");
maskPaths("-scratch-basic-search-ts-", "-scratch-basic-search-rs-");
maskPaths(HOMES.ts + "/", HOMES.rs + "/");
const statusOnly = ({ status, type }) => ({ status, type });
const slugOf = (side, root = roots) => root[side].replace(/[^a-zA-Z0-9]/g, "-");
const file = (side, id, root = roots) => "/scratch/home/.claude/projects/" + slugOf(side, root) + "/" + id + ".jsonl";
await compareSides("add project", "/api/projects", "POST", { ts: { path: roots.ts, name: "proj" }, rs: { path: roots.rs, name: "proj" } }, { normalize: statusOnly });
await compareSides("add the other project", "/api/projects", "POST", { ts: { path: others.ts, name: "other" }, rs: { path: others.rs, name: "other" } }, { normalize: statusOnly });

const make = async (project, title) => {
  const ids = {};
  for (const side of ["ts", "rs"]) ids[side] = (await call(side, "/api/project/" + project + "/chat/sessions", "POST", { providerId: "claude", title })).body.data.id;
  return ids;
};

/** A conversation as the CLI writes it: one record per block, each parented on the one before. */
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
const reply = (msgId, block) => ({ type: "assistant", message: { id: msgId, type: "message", role: "assistant", model: "claude-opus-5-5", content: [block], stop_reason: null, usage: { input_tokens: 1, output_tokens: 1 } } });
const result = (id, text) => ({ type: "user", message: { role: "user", content: [{ type: "tool_result", tool_use_id: id, content: text }] } });

const plain = await make("proj", "Plain chat");
const tooled = await make("proj", "Tools chat");
const named = await make("proj", "Findme in the title");
const accents = await make("proj", "Accents");
const pinned = await make("proj", "Pinned zebra chat");
const tagged = await make("proj", "Tagged chat");
const empty = await make("proj", "Never run zebra");
const elsewhere = await make("other", "Other project chat");
for (const side of ["ts", "rs"]) await turn(side, "proj", plain[side], "alpha bravo charlie unique-word zebra");
for (const side of ["ts", "rs"]) await turn(side, "other", elsewhere[side], "alpha in another project");

// Stamp distinct modification times in fixture write order so back-to-back writes on fast tmpfs
// do not tie on mtime and fall through to per-side random UUID order under limit=1.
const baseSec = Math.floor(Date.now() / 1000) - 600;
for (const side of ["ts", "rs"]) {
  let tick = 0;
  const stamp = (ids) => { const t = baseSec + (++tick) * 10; utimesSync(file(side, ids[side]), t, t); };
  stamp(plain);
  const write = (ids, steps) => { writeFileSync(file(side, ids[side]), conversation(ids[side], roots[side], steps)); stamp(ids); };
  write(tooled, [
    user("please search the repository for the needle", { promptId: "11111111-aaaa-4aaa-8aaa-111111111111" }),
    reply("msg_t1", { type: "text", text: "Looking with grep now." }),
    reply("msg_t1", { type: "tool_use", id: "toolu_1", name: "Bash", input: { command: "grep -rn needle src/ --include=*.ts" } }),
    result("toolu_1", "src/haystack.ts:12: const needle = 1;\nsrc/other.ts:3: needle again"),
    reply("msg_t2", { type: "text", text: "Found two files with the word." }),
    user("and then what happened to the compaction", { promptId: "22222222-bbbb-4bbb-8bbb-222222222222" }),
    reply("msg_t3", { type: "thinking", thinking: "secretthought should never be indexed" }),
    reply("msg_t3", { type: "text", text: "Nothing, all quiet." }),
  ]);
  write(accents, [
    user("Việt Nam café résumé naïve", { promptId: "33333333-cccc-4ccc-8ccc-333333333333" }),
    reply("msg_a1", { type: "text", text: "Xin chào, tôi là Claude. Hà Nội đẹp." }),
  ]);
  write(pinned, [user("zebra stripes and zebra crossings, zebra zebra", { promptId: "44444444-dddd-4ddd-8ddd-444444444444" }), reply("msg_p1", { type: "text", text: "Zebras are striped." })]);
  write(tagged, [user("a zebra in the tagged chat", { promptId: "55555555-eeee-4eee-8eee-555555555555" }), reply("msg_g1", { type: "text", text: "Yes, a zebra." })]);
  write(named, [user("nothing special here", { promptId: "66666666-ffff-4fff-8fff-666666666666" }), reply("msg_n1", { type: "text", text: "findme appears in the answer too" })]);
}
// pinned and tagged chats
for (const side of ["ts", "rs"]) await call(side, "/api/project/proj/chat/sessions/" + pinned[side] + "/pin", "PUT");
const tag = {};
for (const side of ["ts", "rs"]) {
  tag[side] = (await call(side, "/api/project/proj/tags", "POST", { name: "Important", color: "#ff0000" })).body.data?.id;
  await call(side, "/api/project/proj/chat/sessions/" + tagged[side] + "/tag", "PATCH", { tagId: tag[side] });
}

/** Ids and times differ by side; the results keep their order, ids become their place in it. */
const ids = [plain, tooled, named, accents, pinned, tagged, empty, elsewhere];
const shape = (side) => (view) => {
  let text = JSON.stringify(view);
  ids.forEach((set, i) => { text = text.split(set[side]).join("CHAT" + i); });
  return JSON.parse(text);
};
const c = "/api/project/proj/chat/search";
const search = async (label, query, opts = {}) => {
  const [a, b] = [await call("ts", c + query, "GET", undefined, opts), await call("rs", c + query, "GET", undefined, opts)];
  const view = (side, r) => shape(side)({ status: r.status, type: r.type, body: r.body });
  const [va, vb] = [view("ts", a), view("rs", b)];
  const same = JSON.stringify(vb) === JSON.stringify(va);
  check("GET " + c.replace("/api/project/proj", "") + query + " " + label + " -> " + a.status, same || JSON.stringify(vb) === JSON.stringify(va), { ts: va, rs: vb });
  return [a, b];
};
const compareFull = async (label, query) => {
  const [a, b] = [await call("ts", c + query), await call("rs", c + query)];
  const [va, vb] = [shape("ts")({ status: a.status, body: a.body }), shape("rs")({ status: b.status, body: b.body })];
  // Times are the chats' own file times, which differ by side; everything else must be equal.
  // Chats run through the CLI get a fresh message uuid per side; the hand-written ones keep theirs.
  const strip = (v) => { for (const r of v.body?.data?.results ?? []) { r.ts = typeof r.ts; if (r.sessionId === "CHAT0" || r.sessionId === "CHAT7") r.messageId = r.messageId ? "M" : ""; } return v; };
  const canon = (v) => (Array.isArray(v) ? v.map(canon) : v && typeof v === "object" ? Object.fromEntries(Object.keys(v).sort().map((k) => [k, canon(v[k])])) : v);
  const [sa, sb] = [canon(strip(va)), canon(strip(vb))];
  if (JSON.stringify(sa) === JSON.stringify(sb)) check("GET " + c.replace("/api/project/proj", "") + query + " " + label + " -> " + a.status, true);
  else check("GET " + c.replace("/api/project/proj", "") + query + " " + label + " -> " + a.status, false, { ts: sa, rs: sb });
  return [a, b];
};

// the first search finds only titles and starts indexing; its answer for content is a race, so it is not compared
await call("ts", c + "?q=warm"); await call("rs", c + "?q=warm");
for (let i = 0; i < 60; i++) {
  const [a, b] = [await call("ts", c + "?q="), await call("rs", c + "?q=")];
  if (a.body.data?.indexing?.indexed >= 6 && b.body.data?.indexing?.indexed >= 6) break;
  await Bun.sleep(250);
}
await Bun.sleep(500);

await compareFull("nothing asked", "");
await compareFull("an empty q", "?q=");
await compareFull("a blank q", "?q=%20%20");
await compareFull("one word in a prompt", "?q=alpha");
await compareFull("a prefix", "?q=alp");
await compareFull("upper case", "?q=ALPHA");
await compareFull("two words", "?q=alpha%20bravo");
await compareFull("two words, one missing", "?q=alpha%20nothere");
await compareFull("a word in the title only", "?q=findme");
await compareFull("a word in the title and an answer", "?q=Findme%20in");
await compareFull("a word that is in several chats", "?q=zebra");
await compareFull("a prefix of the same", "?q=zeb");
await compareFull("a word in a tool command", "?q=grep");
await compareFull("a word in a tool result", "?q=haystack");
await compareFull("a word only in thinking", "?q=secretthought");
await compareFull("a tool name", "?q=Bash");
await compareFull("an accented word typed plain", "?q=cafe");
await compareFull("an accented word typed with its accent", "?q=caf%C3%A9");
await compareFull("a Vietnamese word", "?q=Vi%E1%BB%87t");
await compareFull("a Vietnamese word, no marks", "?q=viet");
await compareFull("a phrase with marks", "?q=H%C3%A0%20N%E1%BB%99i");
await compareFull("a hyphenated word", "?q=unique-word");
await compareFull("a quote", "?q=%22alpha");
await compareFull("only punctuation", "?q=%21%21%21");
await compareFull("a star", "?q=alp*");
await compareFull("an FTS operator", "?q=alpha%20OR%20zebra");
await compareFull("a NEAR group", "?q=NEAR(alpha%20bravo)");
await compareFull("a column filter", "?q=text%3Aalpha");
await compareFull("a minus", "?q=-alpha");
await compareFull("a very long word", "?q=" + "x".repeat(500));
await compareFull("limit 1", "?q=zebra&limit=1");
await compareFull("limit 2", "?q=zebra&limit=2");
await compareFull("limit 0 is the default", "?q=zebra&limit=0");
await compareFull("limit -1", "?q=zebra&limit=-1");
await compareFull("limit text", "?q=zebra&limit=abc");
await compareFull("limit with a suffix", "?q=zebra&limit=2abc");
await compareFull("limit 1000 is capped", "?q=zebra&limit=1000");
await compareFull("limit 1.9", "?q=zebra&limit=1.9");
await compareFull("another project", "");
const [a1, b1] = await Promise.all([call("ts", "/api/project/other/chat/search?q=alpha"), call("rs", "/api/project/other/chat/search?q=alpha")]);
check("the other project finds its own chat", a1.body.data?.results?.length === b1.body.data?.results?.length, { ts: a1.body, rs: b1.body });
await compare("an unknown project", "/api/project/nope/chat/search?q=alpha", "GET");
await compare("search needs the login", c + "?q=alpha", "GET", undefined, { login: false });
check("the reference found content hits", (await call("ts", c + "?q=haystack")).body.data?.results?.length === 1, null);
finish("basic-chat-search");
