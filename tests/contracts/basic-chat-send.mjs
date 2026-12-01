// Paired fixture: a prompt run in a chat with no browser attached (POST …/messages), over real turns on both servers.
import { mkdirSync } from "node:fs";
import { call, check, finish } from "/contracts/basic-lib.mjs";

const roots = { ts: "/scratch/basic-send/ts/proj", rs: "/scratch/basic-send/rs/proj" };
const others = { ts: "/scratch/basic-send/ts/other", rs: "/scratch/basic-send/rs/other" };
for (const p of [...Object.values(roots), ...Object.values(others)]) mkdirSync(p, { recursive: true });
for (const side of ["ts", "rs"]) {
  await call(side, "/api/projects", "POST", { path: roots[side], name: "proj" });
  await call(side, "/api/projects", "POST", { path: others[side], name: "other" });
}
const make = async (project, title) => {
  const ids = {};
  for (const side of ["ts", "rs"]) ids[side] = (await call(side, "/api/project/" + project + "/chat/sessions", "POST", { providerId: "claude", title })).body.data.id;
  return ids;
};
const canon = (v) => (Array.isArray(v) ? v.map(canon) : v && typeof v === "object" ? Object.fromEntries(Object.keys(v).sort().map((k) => [k, canon(v[k])])) : v);
const same = (label, a, b) => check(label, JSON.stringify(canon(a)) === JSON.stringify(canon(b)), { ts: canon(a), rs: canon(b) });
const named = {};
const view = (side, r) => {
  let text = JSON.stringify({ status: r.status, type: r.type, body: r.body });
  for (const [label, ids] of Object.entries(named)) text = text.split(ids[side]).join(label);
  return JSON.parse(text);
};
const post = async (label, ids, body, { project = "proj", raw = false, login = true, warm = false } = {}) => {
  const r = {};
  for (const side of ["ts", "rs"]) {
    const id = typeof ids === "string" ? ids : ids[side];
    r[side] = await call(side, "/api/project/" + project + "/chat/sessions/" + id + "/messages", "POST", body, { login, raw });
  }
  const [a, b] = [view("ts", r.ts), view("rs", r.rs)];
  // Whether a message "joined a live session" depends on the reference keeping a Claude process warm between turns,
  // which this server does not (docs/deviations.md): `queued` is compared only as a boolean there.
  if (warm) for (const v of [a, b]) if (v.body?.data) v.body.data.queued = typeof v.body.data.queued;
  same("POST messages " + label + " -> " + r.ts.status, a, b);
  return r;
};
const idle = async (label) => {
  for (let i = 0; i < 120; i++) {
    const [a, b] = [await call("ts", "/api/chat/sessions/running"), await call("rs", "/api/chat/sessions/running")];
    if (!a.body.data?.length && !b.body.data?.length) return;
    await Bun.sleep(250);
  }
  check("everything finished: " + label, false, null);
};
/** What a chat says, without ids and times. */
const said = async (label, ids) => {
  const [a, b] = [await call("ts", "/api/project/proj/chat/sessions/" + ids.ts + "/messages"), await call("rs", "/api/project/proj/chat/sessions/" + ids.rs + "/messages")];
  const rows = (r) => (r.body.data?.messages ?? r.body.data ?? []).map((m) => ({ role: m.role, content: typeof m.content === "string" ? m.content : JSON.stringify(m.content) }));
  same("the conversation " + label, rows(a), rows(b));
};

const chat = await make("proj", "Headless chat");
const never = await make("proj", "Second chat");
const elsewhere = await make("other", "Other project chat");
named.CHAT = chat; named.NEVER = never; named.ELSEWHERE = elsewhere;

// what the body must be
await post("with no body", chat, undefined);
await post("with a body that is not JSON", chat, { raw: "{nope", type: "application/json" });
await post("with text that is not JSON", chat, { raw: "plain", type: "text/plain" });
await post("with null", chat, null);
await post("with a string", chat, "hi");
await post("with a list", chat, []);
await post("with an empty object", chat, {});
await post("with a number as content", chat, { content: 5 });
await post("with blank content", chat, { content: "   " });
await post("with empty content and an empty image list", chat, { content: "", images: [] });
await post("with content too large", chat, { content: "x".repeat(1_000_001) });
for (const t of [0, 999, 1000.5, "5000", 86_400_001, -1, null, true]) await post("with timeoutMs " + JSON.stringify(t), chat, { content: "hi", timeoutMs: t });
for (const m of ["root", "", 5, null, "Plan"]) await post("with permissionMode " + JSON.stringify(m), chat, { content: "hi", permissionMode: m });
await post("with images that are not a list", chat, { content: "hi", images: "x" });
await post("with six images", chat, { content: "hi", images: Array.from({ length: 6 }, () => ({ data: "AAAA", mediaType: "image/png" })) });
await post("with an image missing its data", chat, { content: "hi", images: [{ mediaType: "image/png" }] });
await post("with an image of an unknown type", chat, { content: "hi", images: [{ data: "AAAA", mediaType: "image/bmp" }] });
await post("with an image too large", chat, { content: "hi", images: [{ data: "A".repeat(7_000_001), mediaType: "image/png" }] });
await post("with a reply that is not an object", chat, { content: "hi", replyTo: "x" });
await post("with a reply naming another chat", chat, { content: "hi", replyTo: { version: 1, sessionId: "other", providerId: "claude", messageId: "m1", role: "user", timestamp: "2026-11-01T10:00:00.000Z", quote: "q", truncated: false } });

// which chat
await post("to a chat nobody knows", "00000000-0000-4000-8000-0000000000ff", { content: "hi" });
await post("to a chat of another project", elsewhere, { content: "hi" });
await post("to a chat in a project nobody knows", chat, { content: "hi" }, { project: "nope" });
await post("without the login", chat, { content: "hi" }, { login: false });
await post("with a validation fault and an unknown chat", "00000000-0000-4000-8000-0000000000ff", {});

// a turn that runs
await post("a plain prompt", chat, { content: "hello there" });
await idle("the first turn");
await said("after the first turn", chat);
await post("a second prompt", chat, { content: "and another one", permissionMode: "default" }, { warm: true });
await idle("the second turn");
await said("after the second turn", chat);

// while a turn runs: the next message waits behind it, a third is refused
await post("a slow prompt", never, { content: "slow please", timeoutMs: 60000 });
await Bun.sleep(600);
await post("a prompt behind a running turn", never, { content: "second" });
await post("a third prompt behind it", never, { content: "third" });
for (const side of ["ts", "rs"]) await call(side, "/api/project/proj/chat/sessions/" + never[side] + "/cancel", "POST");
await idle("after the cancel");
await Bun.sleep(500);
await said("after a cancel", never);
finish("basic-chat-send");
