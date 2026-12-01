// Paired fixture: the session trace over HTTP (`POST /api/trace`, `GET /api/trace/sessions/:id`) and the file behind it,
// session-trace.db. Every request goes in lockstep to the pinned TypeScript server and to ppm-rs; the answers, and the
// rows each leaves in its own database (times made relative, since each server stamps its own clock), must be equal.
import { Database } from "bun:sqlite";
import { HOMES, call, check, compare, finish } from "/contracts/basic-lib.mjs";

const raw = (text) => ({ raw: text, type: "application/json" });
const DEV = "11111111-aaaa-4bbb-8ccc-000000000001";
const DEV2 = "22222222-aaaa-4bbb-8ccc-000000000002";
const sentAt = Date.now();
const entry = (type, back, extra = {}) => ({ ts: sentAt - back, type, ...extra });
const batch = (deviceId, entries) => ({ deviceId, sentAt, entries });

const open = (side) => new Database(HOMES[side] + "/session-trace.db");
const dump = (side, sql) => { const db = open(side); try { return db.query(sql).all(); } finally { db.close(); } };
/** Each server shifts a row by its own clock, so stamps differ by a few ms between the two; what is kept is how far apart rows are, in whole seconds. */
const relative = (rows, key = "ts") => { const base = Math.min(...rows.map((r) => r[key])); return rows.map((r) => ({ ...r, [key]: Math.round((r[key] - base) / 1000) })); };
const timeline = (view) => {
  const events = view.body?.data?.events;
  if (Array.isArray(events) && events.length) view.body.data.events = relative(events);
  return view;
};

// ---- the envelope
await compare("needs login", "/api/trace", "POST", batch(DEV, []), { login: false });
await compare("needs login to read", "/api/trace/sessions/x", "GET", undefined, { login: false });
await compare("body is not JSON", "/api/trace", "POST", raw("not json"));
await compare("empty body", "/api/trace", "POST", raw(""));
await compare("body is an array", "/api/trace", "POST", raw("[]"));
await compare("body is null", "/api/trace", "POST", raw("null"));
await compare("no deviceId", "/api/trace", "POST", { sentAt, entries: [] });
await compare("deviceId too short", "/api/trace", "POST", batch("short", []));
await compare("deviceId with a slash", "/api/trace", "POST", batch("abcdefgh/ijkl", []));
await compare("deviceId not a string", "/api/trace", "POST", batch(12345678, []));
await compare("sentAt not a number", "/api/trace", "POST", { deviceId: DEV, sentAt: "1", entries: [] });
await compare("no sentAt", "/api/trace", "POST", { deviceId: DEV, entries: [] });
await compare("entries not an array", "/api/trace", "POST", { deviceId: DEV, sentAt, entries: {} });
await compare("51 entries", "/api/trace", "POST", batch(DEV, Array.from({ length: 51 }, () => entry("console_log", 1, { payload: {} }))));
await compare("body past the cap", "/api/trace", "POST", raw(JSON.stringify(batch(DEV, [entry("console_log", 1, { payload: { pad: "x".repeat(900_000) } })]))));
await compare("an empty batch", "/api/trace", "POST", batch(DEV, []));

// ---- what is kept of a batch, and what is dropped
const mixed = [
  entry("console_error", 5000, { refId: "sess-A", payload: { message: "boom", stack: "at x" } }),
  entry("console_warn", 4000, { refId: "sess-A", payload: { message: "Bearer abc.def-123 sent", nested: { password: "hunter2 more", list: ["token=zzz", 3, null] } } }),
  entry("browser_error", 3000, { refId: null, payload: { url: "postgres://user:secret@host/db" } }),
  entry("render_error", 2000, { payload: { type: "mine", a: 1 } }),
  entry("nope", 1000, { payload: {} }),
  entry("console_log", 1000, { refId: "bad id!", payload: {} }),
  entry("console_log", 1000, { refId: 7, payload: {} }),
  entry("console_log", 1000, { payload: [] }),
  entry("console_log", 1000, { payload: "text" }),
  entry("console_log", 1000, {}),
  { type: "console_log", payload: {} },
  { ts: "x", type: "console_log", payload: {} },
  "string",
  null,
  entry("console_debug", 500, { refId: "sess-A2", payload: { n: 1 } }),
  entry("chunk_error", 400, { refId: "a:b.c_d-e", payload: { deep: { a: { b: { c: { d: { e: { f: { g: { h: { i: "Bearer deep-token" } } } } } } } } } } }),
  entry("entry_never_ran", 300, { payload: {} }),
  entry("console_dropped", 200, { payload: { count: 12 } }),
  entry("unhandled_rejection", 100, { payload: { reason: "api_key: sk-123 leaked" } }),
  entry("console_info", 50, { payload: { fact: "ANTHROPIC_API_KEY=abc and --token tok and 123456789:AAHdqTcvCH1vGWJxfSeofSAs0K5PALDsaw0" } }),
  entry("console_log", 10, { payload: { big: "y".repeat(16_400) } }),
  entry("console_log", 5, { payload: { fine: "y".repeat(16_000) } }),
];
await compare("a mixed batch", "/api/trace", "POST", batch(DEV, mixed));
await compare("a second batch from the same device", "/api/trace", "POST", batch(DEV, [entry("console_error", 10, { refId: "sess-A", payload: { message: "again" } })]));
await compare("a clock in the future is held at now", "/api/trace", "POST", batch(DEV2, [{ ts: sentAt + 3_600_000, type: "console_log", refId: "sess-B", payload: { m: "future" } }]));
await compare("a clock a year behind is held at 30 days", "/api/trace", "POST", batch(DEV2, [{ ts: sentAt - 365 * 86_400_000, type: "console_log", refId: "sess-B", payload: { m: "old" } }]));

// ---- the rows each server left
const rows = (side) => dump(side, "SELECT trace_id, seq, turn_id, ts, source, origin, provider_id, ref_id, type, payload_json FROM session_events ORDER BY trace_id, seq");
const sameRows = (label, a, b) => check(label, JSON.stringify(a) === JSON.stringify(b), { ts: a, rs: b });
// The two held-at-now/30-day rows sit at the edges of the window, so they are compared as "within a few ms of it".
const edge = (r, now) => ({ ...r, ts: Math.abs(now - r.ts) < 5_000 ? "now" : Math.abs(now - 30 * 86_400_000 - r.ts) < 5_000 ? "30d" : r.ts });
const forDevice = (all, id) => all.filter((r) => r.trace_id === "browser:" + id);
const [tsRows, rsRows] = [rows("ts"), rows("rs")];
sameRows("the first device's rows are the same (times relative)", relative(forDevice(tsRows, DEV)), relative(forDevice(rsRows, DEV)));
sameRows("the second device's rows are held at the window's edges", forDevice(tsRows, DEV2).map((r) => edge(r, Date.now())), forDevice(rsRows, DEV2).map((r) => edge(r, Date.now())));
check("seq runs 1.. per trace on both", [tsRows, rsRows].every((all) => forDevice(all, DEV).map((r) => r.seq).join() === forDevice(all, DEV).map((_, i) => i + 1).join()), [tsRows.length, rsRows.length]);
const stored = forDevice(rsRows, DEV).map((r) => r.payload_json).join("\n");
check("secrets are gone from what was stored", !/abc\.def-123|zzz|secret@|sk-123|tok and|AAHdqTcv/.test(stored), stored);
sameRows("the user_version of the file", dump("ts", "PRAGMA user_version"), dump("rs", "PRAGMA user_version"));
sameRows("the tables of the file", dump("ts", "SELECT name FROM sqlite_master WHERE type='table' ORDER BY name"), dump("rs", "SELECT name FROM sqlite_master WHERE type='table' ORDER BY name"));
const devices = (side) => dump(side, "SELECT device_id, user_agent FROM trace_devices ORDER BY device_id");
sameRows("the devices that were named by their user agent", devices("ts"), devices("rs"));
check("both devices were recorded", devices("rs").length === 2, devices("rs"));

// ---- seeded agent rows and a renamed session
const seed = (side) => {
  const db = open(side);
  const add = db.query("INSERT INTO session_events (trace_id, seq, turn_id, ts, source, origin, provider_id, ref_id, type, payload_json) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)");
  const base = Date.now() - 600_000;
  add.run("sess-A", 1, "turn-1", base, "server", "ws", "claude", null, "user_message", JSON.stringify({ text: "hello" }));
  add.run("sess-A", 2, "turn-1", base + 10, "agent", "ws", "claude", null, "assistant_text", JSON.stringify({ text: "hi" }));
  add.run("sess-A", 3, "turn-1", base + 20, "server", "ws", "claude", null, "turn_end", "not json at all");
  add.run("sess-C", 1, null, base + 5, "server", "cli", null, "sess-A", "note", JSON.stringify({ n: 1 }));
  db.query("INSERT OR IGNORE INTO trace_aliases (alias_id, trace_id, ts) VALUES (?, ?, ?)").run("sess-A2", "sess-A", base);
  db.close();
};
seed("ts");
seed("rs");
// Seeded timestamps are fixed offsets, so they compare exactly; the browser rows move with each server's clock.
const seededView = (view) => {
  const events = view.body?.data?.events;
  if (Array.isArray(events)) for (const e of events) if (e.source !== "browser") e.ts = "seeded"; else e.ts = "browser";
  return view;
};
await compare("a session's own rows, with the browser rows filed against it", "/api/trace/sessions/sess-A", "GET", undefined, { normalize: seededView });
await compare("the same session under its later id", "/api/trace/sessions/sess-A2", "GET", undefined, { normalize: seededView });
await compare("the order of rows within the timeline (relative times)", "/api/trace/sessions/sess-A", "GET", undefined, { normalize: timeline });
await compare("a session with only a row filed against another", "/api/trace/sessions/sess-C", "GET", undefined, { normalize: seededView });
await compare("a session nobody traced", "/api/trace/sessions/nobody", "GET");
await compare("a session id with spaces", "/api/trace/sessions/a%20b", "GET");
await compare("a browser device's own trace id", "/api/trace/sessions/browser:" + DEV, "GET", undefined, { normalize: timeline });
for (const limit of ["2", "1", "0", "-5", "abc", "1.7", "1e1", "0x2", "99999999", "Infinity", ""]) {
  await compare("limit=" + JSON.stringify(limit), "/api/trace/sessions/sess-A?limit=" + encodeURIComponent(limit), "GET", undefined, { normalize: seededView });
}
await compare("the newest rows win when the limit is short", "/api/trace/sessions/browser:" + DEV + "?limit=3", "GET", undefined, { normalize: timeline });

// ---- the rate limit: 60 requests a minute and 1,000 entries a minute, per device
const RATE = "33333333-aaaa-4bbb-8ccc-000000000003";
let lastTs = null;
let lastRs = null;
for (let i = 0; i < 60; i++) {
  lastTs = await call("ts", "/api/trace", "POST", batch(RATE, [entry("console_log", 1, { payload: { i } })]));
  lastRs = await call("rs", "/api/trace", "POST", batch(RATE, [entry("console_log", 1, { payload: { i } })]));
}
check("60 requests in a minute are all accepted", lastTs.status === 200 && lastRs.status === 200, [lastTs.status, lastRs.status]);
const [overTs, overRs] = [await call("ts", "/api/trace", "POST", batch(RATE, [entry("console_log", 1, { payload: {} })])), await call("rs", "/api/trace", "POST", batch(RATE, [entry("console_log", 1, { payload: {} })]))];
check("the 61st is refused with 429 and the same body", overTs.status === 429 && overRs.status === 429 && JSON.stringify(overTs.body) === JSON.stringify(overRs.body), [overTs, overRs]);
const wait = (r) => Number(r.headers["retry-after"]);
check("both say to retry in about a minute", [overTs, overRs].every((r) => wait(r) >= 58 && wait(r) <= 60), [overTs.headers["retry-after"], overRs.headers["retry-after"]]);
const MANY = "44444444-aaaa-4bbb-8ccc-000000000004";
const fifty = () => batch(MANY, Array.from({ length: 50 }, (_, i) => entry("console_log", 1, { payload: { i } })));
let manyTs = [];
let manyRs = [];
for (let i = 0; i < 21; i++) { manyTs.push((await call("ts", "/api/trace", "POST", fifty())).status); manyRs.push((await call("rs", "/api/trace", "POST", fifty())).status); }
check("a thousand entries a minute: the 21st batch of 50 is refused on both", JSON.stringify(manyTs) === JSON.stringify(manyRs) && manyRs.at(-1) === 429 && manyRs.slice(0, 20).every((s) => s === 200), [manyTs, manyRs]);
const other = await Promise.all([call("ts", "/api/trace", "POST", batch(DEV2, [])), call("rs", "/api/trace", "POST", batch(DEV2, []))]);
check("another device is not held up by it", other.every((r) => r.status === 200), other.map((r) => r.status));

finish("p10-trace");
