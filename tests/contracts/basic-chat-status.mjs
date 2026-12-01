// Paired fixture: every chat's status and the chats running now, over real turns on both servers.
import { mkdirSync } from "node:fs";
import { compare, compareSides, call, check, finish, turn } from "/contracts/basic-lib.mjs";

const roots = { ts: "/scratch/basic-status/ts/proj", rs: "/scratch/basic-status/rs/proj" };
const others = { ts: "/scratch/basic-status/ts/other", rs: "/scratch/basic-status/rs/other" };
for (const p of [...Object.values(roots), ...Object.values(others)]) mkdirSync(p, { recursive: true });
const statusOnly = ({ status, type }) => ({ status, type });
await compareSides("add project", "/api/projects", "POST", { ts: { path: roots.ts, name: "proj" }, rs: { path: roots.rs, name: "proj" } }, { normalize: statusOnly });
await compareSides("add the other project", "/api/projects", "POST", { ts: { path: others.ts, name: "other" }, rs: { path: others.rs, name: "other" } }, { normalize: statusOnly });

/** Ids and times differ by side and by run: ids become their place in the list, times become a mark that keeps their order. */
const shape = (view) => {
  const data = view.body?.data;
  if (!data?.sessions) return view;
  const mark = (t) => (typeof t === "string" ? "T" : t);
  data.generatedAt = mark(data.generatedAt);
  data.sessions.forEach((s, i) => {
    s.sessionId = "S" + i;
    s.updatedAt = mark(s.updatedAt);
    s.lastAnswerAt = mark(s.lastAnswerAt);
    s.lastUserMessageAt = mark(s.lastUserMessageAt);
    if (s.lastTurn) s.lastTurn.at = mark(s.lastTurn.at);
    if (s.pending) s.pending.since = mark(s.pending.since);
    delete s.unreadType; // the Rust server does not mark a finished turn unread (docs/deviations.md)
  });
  return view;
};
const status = (label, query = "") => compare(label, "/api/chat/sessions/status" + query, "GET", undefined, { normalize: shape });
const running = (label) => compare(label, "/api/chat/sessions/running", "GET", undefined, { normalize: (v) => { for (const r of v.body?.data ?? []) r.sessionId = "S"; return v; } });
const make = async (project, title) => {
  const ids = {};
  for (const side of ["ts", "rs"]) ids[side] = (await call(side, "/api/project/" + project + "/chat/sessions", "POST", { providerId: "claude", title })).body.data.id;
  return ids;
};

await status("nothing has run yet");
await running("nothing is running");
const never = await make("proj", "Never run");
await status("a chat that never ran is not listed");

const done = await make("proj", "Done chat");
for (const side of ["ts", "rs"]) await turn(side, "proj", done[side], "hello");
await Bun.sleep(1500);
await status("after one finished turn");
await status("for the project", "?project=proj");
await status("for another project", "?project=other");
await status("for a project that is not there", "?project=nope");
await status("an empty project means every project", "?project=");

const elsewhere = await make("other", "Other project chat");
for (const side of ["ts", "rs"]) await turn(side, "other", elsewhere[side], "hi there");
await Bun.sleep(1500);
await status("two projects");
await status("narrowed to one", "?project=other");

// a second message: the person replied after the answer, with the answer still the last thing
const second = {};
const live = { ts: null, rs: null };
const sockets = {};
const slow = await make("proj", "Slow chat");
for (const side of ["ts", "rs"]) {
  live[side] = turn(side, "proj", slow[side], "slow please", { closeAfter: false, onFrame: (f, ws) => { if (f.type === "text") sockets[side] = ws; } });
  live[side].catch(() => {});
}
for (let i = 0; i < 60 && !(sockets.ts && sockets.rs); i++) await Bun.sleep(100);
check("both chats are streaming", !!(sockets.ts && sockets.rs), Object.keys(sockets));
await Bun.sleep(300);
await status("while a turn runs");
await running("while a turn runs");
await compare("running is the same list twice", "/api/chat/sessions/running", "GET", undefined, { normalize: (v) => { for (const r of v.body?.data ?? []) r.sessionId = "S"; return v; } });
for (const side of ["ts", "rs"]) sockets[side].send(JSON.stringify({ type: "cancel" }));
await Bun.sleep(2500);
await status("after the turn was cancelled");
await running("after the cancel");
for (const side of ["ts", "rs"]) sockets[side]?.close();

// the window and its checks
await status("one hour", "?sinceHours=1");
await status("the longest window", "?sinceHours=2160");
for (const q of ["0", "", "1.5", "2161", "-1", "abc", "NaN", "Infinity", "1e2", "0x10", "%201", "1%20", "+5", "1e400", "5&sinceHours=0", "0&sinceHours=5", "5.0", "1_0", "%EF%BC%91"]) {
  await status("sinceHours=" + q, "?sinceHours=" + q);
}
await status("both parameters", "?sinceHours=24&project=proj");
await compare("status needs the login", "/api/chat/sessions/status", "GET", undefined, { login: false });
await compare("running needs the login", "/api/chat/sessions/running", "GET", undefined, { login: false });
finish("basic-chat-status");
