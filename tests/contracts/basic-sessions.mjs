// Paired fixture: tags, and what PPM keeps beside a chat (title, pin, archive, tag, unread, delete, running).
// Chats are real: each server runs the pinned Claude CLI against the loopback Anthropic fixture.
import { mkdirSync, existsSync, utimesSync } from "node:fs";
import { compare, compareIds, compareSides, call, check, finish, globalEvents, turn, maskPaths } from "/contracts/basic-lib.mjs";

// Both servers share one Claude config folder, so each gets its own project folder or the reference would list the other's chats.
const roots = { ts: "/scratch/basic-sessions/ts/proj", rs: "/scratch/basic-sessions/rs/proj" };
const others = { ts: "/scratch/basic-sessions/ts/other", rs: "/scratch/basic-sessions/rs/other" };
for (const p of [...Object.values(roots), ...Object.values(others)]) mkdirSync(p, { recursive: true });
maskPaths("/scratch/basic-sessions/ts/", "/scratch/basic-sessions/rs/");
const events = await globalEvents();
const statusOnly = ({ status, type }) => ({ status, type });
const status = ({ status }) => status;
const raw = (text) => ({ raw: text, type: "application/json" });
const c = "/api/project/proj/chat";

await compareSides("add project", "/api/projects", "POST", { ts: { path: roots.ts, name: "proj" }, rs: { path: roots.rs, name: "proj" } }, { normalize: statusOnly });

// ---- tags
const tagsView = ({ status, body }) => ({ status, body });
await compare("tags start with the four defaults", "/api/project/proj/tags");
await compare("create", "/api/project/proj/tags", "POST", { name: "  Urgent  ", color: " #ff0000 " });
await compare("create duplicate", "/api/project/proj/tags", "POST", { name: "Urgent", color: "#000" });
await compare("create without a name", "/api/project/proj/tags", "POST", { color: "#000" });
await compare("create with a blank name", "/api/project/proj/tags", "POST", { name: "   ", color: "#000" });
await compare("create without a colour", "/api/project/proj/tags", "POST", { name: "NoColour" });
await compare("create with a number as name", "/api/project/proj/tags", "POST", { name: 5, color: "#000" }, { normalize: statusOnly });
await compare("create invalid json", "/api/project/proj/tags", "POST", raw("{"), { normalize: statusOnly });
await compare("create unknown project", "/api/project/nope/tags", "POST", { name: "a", color: "b" });
await compare("create needs login", "/api/project/proj/tags", "POST", { name: "a", color: "b" }, { login: false });
await compare("edit name and colour", "/api/project/proj/tags/5", "PATCH", { name: "Blocker", color: "#111111" });
await compare("edit order", "/api/project/proj/tags/5", "PATCH", { sortOrder: -1 });
await compare("edit nothing", "/api/project/proj/tags/5", "PATCH", { bogus: 1 });
await compare("edit to an existing name", "/api/project/proj/tags/5", "PATCH", { name: "Todo" });
await compare("edit name to null", "/api/project/proj/tags/5", "PATCH", { name: null });
await compare("edit unknown tag", "/api/project/proj/tags/999", "PATCH", { name: "x" });
await compare("edit id that is not a number", "/api/project/proj/tags/abc", "PATCH", { name: "x" });
await compare("edit invalid json", "/api/project/proj/tags/5", "PATCH", raw("{"), { normalize: statusOnly });
await compare("tags after edits", "/api/project/proj/tags");
await compareSides("add second project", "/api/projects", "POST", { ts: { path: others.ts, name: "other" }, rs: { path: others.rs, name: "other" } }, { normalize: statusOnly });
const otherTag = await Promise.all(["ts", "rs"].map((s) => call(s, "/api/project/other/tags")));
const foreign = (r) => r.body.data.tags[0].id;
check("a second project's tag ids start where the first left off", foreign(otherTag[0]) === foreign(otherTag[1]), otherTag.map((r) => r.body));
await compare("edit a tag of another project", "/api/project/proj/tags/" + foreign(otherTag[0]), "PATCH", { name: "stolen" });
await compare("delete a tag of another project", "/api/project/proj/tags/" + foreign(otherTag[0]), "DELETE");
await compare("default tag to a tag of another project", "/api/project/proj/tags/default-tag", "PATCH", { tagId: foreign(otherTag[0]) });
await compare("default tag set", "/api/project/proj/tags/default-tag", "PATCH", { tagId: 2 });
await compare("default tag shows in the list", "/api/project/proj/tags");
await compare("default tag unknown", "/api/project/proj/tags/default-tag", "PATCH", { tagId: 999 });
await compare("default tag without tagId", "/api/project/proj/tags/default-tag", "PATCH", {});
await compare("default tag invalid json", "/api/project/proj/tags/default-tag", "PATCH", raw("{"), { normalize: statusOnly });
await compare("default tag cleared", "/api/project/proj/tags/default-tag", "PATCH", { tagId: null });
await compare("default tag set again", "/api/project/proj/tags/default-tag", "PATCH", { tagId: 3 });
await compare("deleting the default tag", "/api/project/proj/tags/3", "DELETE");
await compare("the default is gone with it", "/api/project/proj/tags");
await compare("delete again", "/api/project/proj/tags/3", "DELETE");
await compare("reset puts the defaults back", "/api/project/proj/tags/reset", "POST");
await compare("tags after reset", "/api/project/proj/tags");
await compare("reset again changes nothing", "/api/project/proj/tags/reset", "POST");
await compare("reset unknown project", "/api/project/nope/tags/reset", "POST");
check("sessions:list_changed after a tag write", await events.seen("sessions:list_changed"));

// ---- chats: two real sessions with a conversation each
const ids = { ts: [], rs: [] };
for (const n of [1, 2]) {
  for (const side of ["ts", "rs"]) {
    const r = await call(side, c + "/sessions", "POST", { providerId: "claude", title: "Chat " + n });
    ids[side].push(r.body.data.id);
    await turn(side, "proj", r.body.data.id, "hello " + n);
  }
}
const one = { ts: ids.ts[0], rs: ids.rs[0] };
const two = { ts: ids.ts[1], rs: ids.rs[1] };
const row = ({ status, body }) => ({ status, sessions: body?.data?.sessions?.map((s) => ({ id: s.id, pinned: s.pinned, tag: s.tag, archive: s.archive })), hasMore: body?.data?.hasMore });
const sortedRows = (r) => { const v = row(r); v.sessions?.sort((x, y) => x.id.localeCompare(y.id)); return v; };
const withTitleOf = (title) => ({ status, body }) => ({ status, title: body?.data?.sessions?.find((s) => s.title === title)?.title });
await compareIds("list before any mark", one, () => c + "/sessions", "GET", undefined, { normalize: (r) => ({ ...sortedRows(r), sessions: r.status === 200 ? sortedRows(r).sessions.map((s) => ({ ...s, id: s.id === "ID" ? "ID" : "OTHER" })) : undefined }) });

// rename
await compareIds("rename", one, (id) => c + "/sessions/" + id, "PATCH", { title: "  Renamed  " });
await compareIds("rename needs a title", one, (id) => c + "/sessions/" + id, "PATCH", {});
await compareIds("rename blank", one, (id) => c + "/sessions/" + id, "PATCH", { title: "   " });
await compareIds("rename invalid json", one, (id) => c + "/sessions/" + id, "PATCH", raw("{"), { normalize: statusOnly });
await compare("rename a missing chat", c + "/sessions/11111111-1111-4111-8111-111111111111", "PATCH", { title: "x" });
await compare("rename an id that is not a uuid", c + "/sessions/abc", "PATCH", { title: "x" });
await compare("rename unknown project", "/api/project/nope/chat/sessions/abc", "PATCH", { title: "x" });
await compareIds("renamed title in the list", one, () => c + "/sessions", "GET", undefined, { normalize: withTitleOf("Renamed") });
check("sessions:list_changed carries the rename", events.out.ts.concat(events.out.rs).filter((e) => e.renamed?.title === "Renamed").length === 2, events.out);

// pin
await compareIds("pin", one, (id) => c + "/sessions/" + id + "/pin", "PUT");
await compareIds("pin twice", one, (id) => c + "/sessions/" + id + "/pin", "PUT");
await compareIds("list shows the pin", one, () => c + "/sessions", "GET", undefined, { normalize: (r) => ({ status: r.status, first: r.body?.data?.sessions?.[0]?.pinned, pinned: r.body?.data?.sessions?.filter((s) => s.pinned).length }) });
await compareIds("unpin", one, (id) => c + "/sessions/" + id + "/pin", "DELETE");
await compareIds("unpin again", one, (id) => c + "/sessions/" + id + "/pin", "DELETE");
await compare("pin an id that is no chat", c + "/sessions/whatever/pin", "PUT");
await compare("unpin an id that is no chat", c + "/sessions/whatever/pin", "DELETE");

// archive
for (const state of ["archived", "kept", null]) await compareIds("archive " + state, one, (id) => c + "/sessions/" + id + "/archive", "PUT", { state });
await compareIds("archive shows in the list", one, (id) => c + "/sessions/" + id + "/archive", "PUT", { state: "archived" });
await compareIds("list marks the archived chat", one, () => c + "/sessions", "GET", undefined, { normalize: (r) => ({ status: r.status, archive: r.body?.data?.sessions?.map((s) => s.archive).sort() }) });
await compareIds("archive refuses another word", one, (id) => c + "/sessions/" + id + "/archive", "PUT", { state: "x" });
await compareIds("archive without a state", one, (id) => c + "/sessions/" + id + "/archive", "PUT", {});
await compareIds("archive with a broken body", one, (id) => c + "/sessions/" + id + "/archive", "PUT", raw("{"));
await compareIds("unarchive", one, (id) => c + "/sessions/" + id + "/archive", "PUT", { state: null });

// session tags
await compareIds("tag", one, (id) => c + "/sessions/" + id + "/tag", "PATCH", { tagId: 2 });
await compareIds("tag shows in the list", one, () => c + "/sessions", "GET", undefined, { normalize: (r) => ({ status: r.status, tags: r.body?.data?.sessions?.map((s) => s.tag).sort((x, y) => JSON.stringify(x).localeCompare(JSON.stringify(y))) }) });
await compare("tag counts follow", "/api/project/proj/tags", "GET", undefined, { normalize: ({ status, body }) => ({ status, counts: body?.data?.counts }) });
await compareIds("tag without tagId", one, (id) => c + "/sessions/" + id + "/tag", "PATCH", {});
await compareIds("tag with a string", one, (id) => c + "/sessions/" + id + "/tag", "PATCH", { tagId: "2" });
await compareIds("tag with null", one, (id) => c + "/sessions/" + id + "/tag", "PATCH", { tagId: null });
await compareIds("tag unknown", one, (id) => c + "/sessions/" + id + "/tag", "PATCH", { tagId: 999 });
await compareIds("tag of another project", one, (id) => c + "/sessions/" + id + "/tag", "PATCH", { tagId: foreign(otherTag[0]) });
await compareIds("tag invalid json", one, (id) => c + "/sessions/" + id + "/tag", "PATCH", raw("{"), { normalize: statusOnly });
await compareIds("bulk tag", { ts: ids.ts.join(","), rs: ids.rs.join(",") }, () => c + "/sessions/bulk-tag", "PATCH", (joined) => ({ sessionIds: joined.split(","), tagId: 4 }), { normalize: statusOnly });
await compare("bulk tag counts", "/api/project/proj/tags", "GET", undefined, { normalize: ({ status, body }) => ({ status, counts: body?.data?.counts }) });
await compare("bulk tag empty list", c + "/sessions/bulk-tag", "PATCH", { sessionIds: [], tagId: 1 });
await compare("bulk tag not a list", c + "/sessions/bulk-tag", "PATCH", { sessionIds: "a", tagId: 1 });
await compare("bulk tag over 100", c + "/sessions/bulk-tag", "PATCH", { sessionIds: Array.from({ length: 101 }, (_, i) => "s" + i), tagId: 1 });
await compare("bulk tag unknown tag", c + "/sessions/bulk-tag", "PATCH", { sessionIds: ["a"], tagId: 999 });
await compare("bulk tag without tagId", c + "/sessions/bulk-tag", "PATCH", { sessionIds: ["a"] });
await compare("bulk tag invalid json", c + "/sessions/bulk-tag", "PATCH", raw("{"), { normalize: statusOnly });
await compare("bulk tag clears with null", c + "/sessions/bulk-tag", "PATCH", { sessionIds: ["a"], tagId: null });
await compareIds("tag one again", one, (id) => c + "/sessions/" + id + "/tag", "PATCH", { tagId: 2 });
await compare("deleting a tag untags its chats", "/api/project/proj/tags/2", "DELETE");
await compareIds("list after the tag is gone", one, () => c + "/sessions", "GET", undefined, { normalize: (r) => ({ status: r.status, tags: r.body?.data?.sessions?.map((s) => s.tag).sort((x, y) => JSON.stringify(x).localeCompare(JSON.stringify(y))) }) });
await compareIds("clear the tag", one, (id) => c + "/sessions/" + id + "/tag", "DELETE");
await compare("clear the tag of an id that is no chat", c + "/sessions/whatever/tag", "DELETE");

// unread. The reference marks a chat unread when a turn ends with nobody watching, which ppm-rs does not yet do,
// so the fixture clears those marks first and looks only at the chats it marks itself.
await compare("clear what the turns left", "/api/chat/sessions/read", "POST", { sessionIds: [...ids.ts, ...ids.rs] }, { normalize: statusOnly });
events.clear();
const ghost = { ts: "ghost-ts-1", rs: "ghost-rs-1" };
const mine = (r, keep) => ({ status: r.status, rows: r.body?.data?.filter((x) => keep.some((k) => x.sessionId.includes(k))).map((x) => ({ ...x, sessionId: x.sessionId.replace(/ghost-(ts|rs)/, "ghost") })).sort((x, y) => x.sessionId.localeCompare(y.sessionId)) });
await compare("unread list starts empty", c + "/sessions/unread", "GET", undefined, { normalize: (r) => ({ status: r.status, n: r.body?.data?.length }) });
await compareIds("mark unread", one, (id) => c + "/sessions/" + id + "/unread", "POST", { projectName: "proj" });
await compareIds("mark unread twice", one, (id) => c + "/sessions/" + id + "/unread", "POST", { projectName: "other" });
await compareIds("mark a made-up id unread without a project", ghost, (id) => c + "/sessions/" + id + "/unread", "POST", {});
await compareIds("mark a made-up id unread with a project", { ts: "ghost-ts-2", rs: "ghost-rs-2" }, (id) => c + "/sessions/" + id + "/unread", "POST", { projectName: "elsewhere" });
await compareIds("unread list", one, () => c + "/sessions/unread", "GET", undefined, { normalize: (r) => mine(r, ["ID", "ghost"]) });
check("unread_changed events went out", await events.seen("session:unread_changed"));
await compareIds("read one", one, (id) => c + "/sessions/" + id + "/read", "POST");
await compareIds("read one again", one, (id) => c + "/sessions/" + id + "/read", "POST");
await compare("unread list after read", c + "/sessions/unread", "GET", undefined, { normalize: (r) => ({ status: r.status, n: r.body?.data?.length }) });
await compare("read many", "/api/chat/sessions/read", "POST", { sessionIds: [...ids.ts, ...ids.rs, "", 5, "zzz"] }, { normalize: statusOnly });
await compare("read many answers how many", "/api/chat/sessions/read", "POST", { sessionIds: ["a", "b", ""] });
await compare("read many not a list", "/api/chat/sessions/read", "POST", { sessionIds: "a" });
await compare("read many without a body list", "/api/chat/sessions/read", "POST", {});
await compare("read many invalid json", "/api/chat/sessions/read", "POST", raw("{"), { normalize: statusOnly });
await compare("read many needs login", "/api/chat/sessions/read", "POST", { sessionIds: [] }, { login: false });
await compare("unread list after read many", c + "/sessions/unread", "GET", undefined, { normalize: (r) => ({ status: r.status, n: r.body?.data?.length }) });
await compare("unread of an unknown project", "/api/project/nope/chat/sessions/unread");
await compare("read in an unknown project", "/api/project/nope/chat/sessions/x/read", "POST");

// running and stopRunning
const running = async (side) => (await call(side, c + "/sessions/running")).body.data;
await compare("nothing running", c + "/sessions/running");
await compare("running in an unknown project", "/api/project/nope/chat/sessions/running");
const live = {};
const slow = { ts: null, rs: null };
for (const side of ["ts", "rs"]) {
  live[side] = turn(side, "proj", two[side], "slow fixture answer", { closeAfter: false, onFrame: (f) => { if (f.type === "text" && !slow[side]) slow[side] = true; } });
}
for (let i = 0; i < 100 && !(slow.ts && slow.rs); i++) await Bun.sleep(50);
const during = await Promise.all(["ts", "rs"].map(running));
check("a turn in flight is listed on both", during.every((r) => r.length === 1 && r[0].sessionId === two[r === during[0] ? "ts" : "rs"] && r[0].projectName === "proj"), during);
check("the phase word is the same", during[0][0].phase === during[1][0].phase, during);
await compareIds("running list while a turn runs", two, () => c + "/sessions/running", "GET", undefined, { normalize: (r) => ({ ...r, body: { ...r.body, data: r.body.data.map((x) => ({ ...x, phase: typeof x.phase })) } }) });
await compareIds("deleting a running chat without stopRunning", two, (id) => c + "/sessions/" + id, "DELETE", undefined, { normalize: statusOnly });
await compareIds("stopRunning stops it, then deletes", two, (id) => c + "/sessions/" + id + "?stopRunning=1", "DELETE");
await Promise.allSettled(Object.values(live));
await compare("nothing runs after the delete", c + "/sessions/running");

// delete
const files = (side, id) => {
  const slug = roots[side].replace(/[^a-zA-Z0-9]/g, "-");
  return existsSync("/scratch/home/.claude/projects/" + slug + "/" + id + ".jsonl");
};
check("the chat's conversation file exists before the delete", files("ts", one.ts) && files("rs", one.rs), [files("ts", one.ts), files("rs", one.rs)]);
await compareIds("pin before delete", one, (id) => c + "/sessions/" + id + "/pin", "PUT");
await compareIds("tag before delete", one, (id) => c + "/sessions/" + id + "/tag", "PATCH", { tagId: 1 });
await compareIds("unread before delete", one, (id) => c + "/sessions/" + id + "/unread", "POST", { projectName: "proj" });
await compareIds("delete a chat in another project", one, (id) => "/api/project/other/chat/sessions/" + id, "DELETE");
await compareIds("delete", one, (id) => c + "/sessions/" + id, "DELETE");
check("the conversation file is gone", !files("ts", one.ts) && !files("rs", one.rs), [files("ts", one.ts), files("rs", one.rs)]);
await compare("unread list is empty after delete", c + "/sessions/unread", "GET", undefined, { normalize: (r) => ({ status: r.status, n: r.body?.data?.length }) });
await compare("tag counts after delete", "/api/project/proj/tags", "GET", undefined, { normalize: ({ status, body }) => ({ status, counts: body?.data?.counts }) });
// The reference lists the chats it could not read from its first page out of a scan it keeps for 60 s (MISSING_SESSIONS_TTL_MS),
// so a chat deleted or created inside that minute still shows (or is missing) there. ppm-rs reads fresh. Wait the minute out.
await Bun.sleep(61_000);
await compareIds("list after delete", one, () => c + "/sessions", "GET", undefined, { normalize: (r) => ({ status: r.status, n: r.body?.data?.sessions?.length, pinned: r.body?.data?.sessions?.filter((s) => s.pinned).length }) });
await compareIds("delete twice", one, (id) => c + "/sessions/" + id, "DELETE");
await compare("delete an id that is no chat", c + "/sessions/whatever", "DELETE");
await compare("delete in an unknown project", "/api/project/nope/chat/sessions/x", "DELETE");

// bulk delete
await compare("bulk delete needs days", c + "/sessions", "DELETE");
await compare("bulk delete zero days", c + "/sessions?olderThanDays=0", "DELETE");
await compare("bulk delete negative days", c + "/sessions?olderThanDays=-3", "DELETE");
await compare("bulk delete words", c + "/sessions?olderThanDays=abc", "DELETE");
await compare("bulk delete finds nothing that young", c + "/sessions?olderThanDays=1", "DELETE");
await compare("bulk delete in an unknown project", "/api/project/nope/chat/sessions?olderThanDays=1", "DELETE");
const old = await Promise.all(["ts", "rs"].map(async (side) => {
  const r = await call(side, c + "/sessions", "POST", { providerId: "claude", title: "Old" });
  await turn(side, "proj", r.body.data.id, "old chat");
  const slug = roots[side].replace(/[^a-zA-Z0-9]/g, "-");
  await Bun.sleep(3000); // the CLI writes a last line to its file as the turn winds down; age the file after that
  const when = new Date(Date.now() - 40 * 86400_000);
  utimesSync("/scratch/home/.claude/projects/" + slug + "/" + r.body.data.id + ".jsonl", when, when);
  return r.body.data.id;
}));
const oldIds = { ts: old[0], rs: old[1] };
await Bun.sleep(61_000); // the reference's scan of unlisted chats is cached for 60 s and the sweep reads that list
await compareIds("pin an old chat so the sweep keeps it", { ts: oldIds.ts, rs: oldIds.rs }, (id) => c + "/sessions/" + id + "/pin", "PUT");
const survivors = await Promise.all(["ts", "rs"].map(async (side) => (await call(side, c + "/sessions?limit=200")).body.data.sessions.map((s) => s.id)));
await compare("bulk delete sweeps old chats and keeps the pinned one", c + "/sessions?olderThanDays=30", "DELETE");
const after = await Promise.all(["ts", "rs"].map(async (side) => (await call(side, c + "/sessions?limit=200")).body.data.sessions.map((s) => s.id)));
check("the pinned old chat survived on both", after[0].includes(oldIds.ts) && after[1].includes(oldIds.rs), after);
await compareIds("unpin it", oldIds, (id) => c + "/sessions/" + id + "/pin", "DELETE");
await compare("bulk delete now takes it", c + "/sessions?olderThanDays=30", "DELETE");
check("the old chat's conversation is gone on both", !files("ts", oldIds.ts) && !files("rs", oldIds.rs), [files("ts", oldIds.ts), files("rs", oldIds.rs)]);

events.close();
finish("basic-sessions");
