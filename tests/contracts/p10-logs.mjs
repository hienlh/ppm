// Paired fixture: the Logs window's reader (`GET /api/logs`, `/around`, `/recent`) over identical files seeded in both servers'
// folders: ppm.log and its rotated copies (one of them a byte copy of a newer file), cloudflared.log, and browser console rows that
// come in through POST /api/trace. Both servers must answer every filter, page, search and id the same way.
import { chmodSync, writeFileSync, rmSync } from "node:fs";
import { HOMES, call, check, compare, finish, maskPaths } from "/contracts/basic-lib.mjs";

maskPaths(HOMES.ts, HOMES.rs);
const SID = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
const SID2 = "11111111-2222-4333-8444-555555555555";
const iso = (ms) => new Date(ms).toISOString();
const T0 = Date.parse("2025-06-01T10:00:00.000Z");
const line = (sec, lv, tag, msg) => `[${iso(T0 + sec * 1000)}] [${lv}] ${tag ? `[${tag}] ` : ""}${msg}`;

// ---- the files
const live = [
  line(0, "INFO", "supervisor", "Server started (PID 111)"),
  line(1, "INFO", "chat", `session=${SID} turn started`),
  line(2.5, "WARN", "sdk", "retry 1 of 3 for account a1 after 429"),
  line(3, "ERROR", "terminal", "spawn failed for /usr/bin/zsh"),
  "    at spawn (terminal.ts:10:5)",
  "    at run (terminal.ts:42:1)",
  line(4, "DEBUG", "file-watcher", "watching /home/x/project"),
  "TypeError: x is not a function",
  "[Bun.serve]: request timed out after 10 seconds",
  "Warning: something odd happened",
  "    at warn (warn.ts:1)",
  line(5, "FATAL", "tunnel", "connector gone"),
  line(6, "INFO", "", "an untagged line"),
  line(7, "INFO", "weird-new-scope", "scope the table does not know"),
  line(8, "INFO", "chat", `session=${SID} second message with token=abc123 and Bearer xyz`),
  `[${iso(T0 + 21_600_000)}] [INFO] [chat] stamped six hours ahead`,
  line(10, "INFO", "chat", "back in step"),
  "[2025-06-01T10:00:11.123456789Z] [INFO] [jira] nine fractional digits",
  line(12, "WARN", "mcp", `session=${SID2} server went away`),
  line(12, "INFO", "supervisor", "Server started (PID 222)"),
  line(13, "ERROR", "chat", "héllo wörld ünïcode 😀 failed"),
  line(14, "INFO", "chat", "x".repeat(4100)),
  line(15, "ERROR", "scheduler", "multi-line"),
  ...Array.from({ length: 305 }, (_, i) => `  detail ${i}`),
  line(16, "INFO", "chat", "windows line ending"),
].join("\n").replace("windows line ending", "windows line ending\r") + "\n" + "[2025-06-01T10:00:17.000Z] [INFO] [chat] last line without a newline";
// `line 17` above has no trailing newline on purpose: a line still being written is picked up next time, not shown.
const older = [
  `[${iso(T0 - 7_200_000)}] [INFO] [supervisor] Server started (PID 90)`,
  `[${iso(T0 - 7_199_000)}] [WARN] [accounts] token refresh failed`,
  `[${iso(T0 - 7_198_000)}] [ERROR] [git] fatal: not a repository`,
].join("\n") + "\n";
const oldest = [
  `[${iso(T0 - 86_400_000)}] [INFO] [supervisor] Server started (PID 5)`,
  `[${iso(T0 - 86_399_000)}] [ERROR] [lsp] server crashed`,
].join("\n") + "\n";
const cloudflared = [
  `${iso(T0 + 1000).slice(0, 19)}Z INF Starting tunnel tunnelID=abc`,
  `${iso(T0 + 2000).slice(0, 19)}Z WRN Retrying connection token=secret123 in 1s`,
  `${iso(T0 + 3000).slice(0, 19)}Z ERR Unable to reach the origin`,
  "    continuation of the error Bearer qrs",
  `${iso(T0 + 4000).slice(0, 19)}Z DBG debug detail`,
].join("\n") + "\n";

for (const side of ["ts", "rs"]) {
  const home = HOMES[side];
  for (const name of ["ppm.log", "ppm.log.1", "ppm.log.2", "ppm.log.3", "cloudflared.log"]) rmSync(`${home}/${name}`, { force: true });
  writeFileSync(`${home}/ppm.log`, live);
  // The reference logs every request it answers into ppm.log; read-only keeps its own lines out of what is compared.
  chmodSync(`${home}/ppm.log`, 0o444);
  writeFileSync(`${home}/ppm.log.1`, older);
  writeFileSync(`${home}/ppm.log.2`, older); // a copy of .1 (rotation whose truncate failed): left out of the list
  writeFileSync(`${home}/ppm.log.3`, oldest);
  writeFileSync(`${home}/cloudflared.log`, cloudflared);
}

// ---- browser rows, through the trace route
const DEV = "bbbbbbbb-aaaa-4bbb-8ccc-000000000001";
const DEV2 = "cccccccc-aaaa-4bbb-8ccc-000000000002";
const MAC = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/154.0.0.0 Safari/537.36";
const sentAt = Date.now();
const row = (type, back, extra) => ({ ts: sentAt - back, type, ...extra });
for (const [dev, ua, entries] of [
  [DEV, MAC, [
    row("console_log", 5000, { payload: { args: ["hello", 1, { a: 2 }] } }),
    row("console_warn", 4000, { refId: SID, payload: { args: ["careful\nsecond line"] } }),
    row("console_error", 3000, { payload: { args: ["bad"], message: "ignored" } }),
    row("render_error", 2000, { payload: { name: "TypeError", message: "x is undefined", stack: "TypeError: x is undefined\n    at Foo (a.js:1)\n    at Bar (b.js:2)" } }),
    row("unhandled_rejection", 1500, { payload: { message: "nope" } }),
    row("chunk_error", 1400, { payload: { message: "Loading chunk 7 failed" } }),
    row("entry_never_ran", 1300, { payload: { path: "/", failed: "main.js" } }),
    row("console_dropped", 1200, { payload: { count: 12 } }),
    row("console_debug", 1100, { payload: { args: ["debug line"] } }),
    row("browser_error", 1000, { refId: "not-a-uuid", payload: { message: "plain" } }),
  ]],
  [DEV2, MAC, [row("console_info", 900, { refId: SID2, payload: { args: ["from the second browser"] } })]],
]) {
  for (const side of ["ts", "rs"]) {
    const r = await call(side, "/api/trace", "POST", { deviceId: dev, sentAt, entries }, { headers: { "User-Agent": ua } });
    check("browser rows accepted on " + side, r.status === 200 && r.body.data.accepted === entries.length, r);
  }
}

// Browser rows carry each server's own clock; a time near now compares as "now".
const NOW = Date.now();
const scrub = (v, key = "") => {
  if (Array.isArray(v)) return v.map((x) => scrub(x, key));
  if (v && typeof v === "object") return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, scrub(x, k)]));
  if (typeof v === "number" && ["ts", "last", "fromTs"].includes(key) && Math.abs(v - NOW) < 3_600_000) return "now";
  return v;
};
const view = (x) => { x.body = scrub(x.body); return x; };
const q = (params) => "/api/logs?" + new URLSearchParams({ range: "all", ...params }).toString();

// ---- login, shapes, the default page
await compare("needs login", "/api/logs", "GET", undefined, { login: false });
await compare("needs login (around)", "/api/logs/around?ids=x&n=1", "GET", undefined, { login: false });
await compare("needs login (recent)", "/api/logs/recent", "GET", undefined, { login: false });
await compare("everything kept, default levels", q({}), "GET", undefined, { normalize: view });
await compare("default range is the last hour", "/api/logs?from=" + (NOW - 3_600_000), "GET", undefined, { normalize: view });

// ---- filters
for (const src of ["ai", "shell", "server", "ext", "files", "auto", "tunnel", "browser", "nope"]) await compare("source " + src, q({ src }), "GET", undefined, { normalize: view });
for (const lv of ["error", "warn,error", "debug", "info", "", "fatal", "ERROR"]) await compare("levels " + JSON.stringify(lv), q({ lv }), "GET", undefined, { normalize: view });
await compare("a tag switched off", q({ off: "ai:chat,server:supervisor" }), "GET", undefined, { normalize: view });
await compare("off without a colon is ignored", q({ off: "chat,x" }), "GET", undefined, { normalize: view });
await compare("one chat", q({ chat: SID }), "GET", undefined, { normalize: view });
await compare("a chat nobody named", q({ chat: "00000000-0000-4000-8000-000000000000" }), "GET", undefined, { normalize: view });
for (const lv of ["debug,info,warn,error"]) {
  await compare("every level, limit 5", q({ lv, limit: "5" }), "GET", undefined, { normalize: view });
}

// ---- search
await compare("search text", q({ q: "retry" }), "GET", undefined, { normalize: view });
await compare("search is case-insensitive by default", q({ q: "RETRY" }), "GET", undefined, { normalize: view });
await compare("search with case", q({ q: "RETRY", cs: "1" }), "GET", undefined, { normalize: view });
await compare("search looks through continuation lines", q({ q: "terminal.ts:42" }), "GET", undefined, { normalize: view });
await compare("search finds the tag", q({ q: "supervisor" }), "GET", undefined, { normalize: view });
await compare("search treats a dot as a dot", q({ q: "a.b" }), "GET", undefined, { normalize: view });
await compare("regex search", q({ q: "retry \\d of \\d", re: "1" }), "GET", undefined, { normalize: view });
const [laTs, laRs] = await compare("regex lookahead search", q({ q: "spawn(?= failed)", re: "1" }), "GET", undefined, { normalize: view });
check("regex lookahead matched the spawn-failed entry on both", laTs.body.data.entries.length === 1 && laRs.body.data.entries.length === 1 && laRs.body.data.entries[0].msg.includes("spawn failed"), { ts: laTs.body.data.entries.length, rs: laRs.body.data.entries.length });
await compare("regex negative lookahead search", q({ q: "spawn(?! failed)", re: "1" }), "GET", undefined, { normalize: view });
await compare("a regex that does not compile", q({ q: "(", re: "1" }), "GET", undefined, { normalize: view });
await compare("a regex search for nothing", q({ q: "zzzz-no-such", re: "1" }), "GET", undefined, { normalize: view });
await compare("a long search is cut at 500 characters", q({ q: "retry" + "x".repeat(600) }), "GET", undefined, { normalize: view });

// ---- ranges and paging
await compare("since the restart", q({ range: "restart" }), "GET", undefined, { normalize: view });
await compare("from a time", q({ range: "today", from: String(T0 + 5000) }), "GET", undefined, { normalize: view });
await compare("from a negative time", q({ range: "today", from: "-5" }), "GET", undefined, { normalize: view });
await compare("an unknown range is an hour", q({ range: "yesterday", from: String(T0) }), "GET", undefined, { normalize: view });
for (const limit of ["3", "1", "0", "-4", "abc", "1.7", "9999", "Infinity"]) await compare("limit " + limit, q({ limit }), "GET", undefined, { normalize: view });
const [firstTs, firstRs] = await compare("a page of 4", q({ limit: "4", lv: "debug,info,warn,error" }), "GET", undefined, { normalize: view });
check("the page names its oldest record", firstRs.body.data.entries.length === 4 && firstRs.body.data.hasMore === true, firstRs.body.data.entries.length);
for (const side of ["ts", "rs"]) {
  const page = (side === "ts" ? firstTs : firstRs).body.data;
  const r = await call(side, q({ limit: "4", lv: "debug,info,warn,error", before: page.entries[0].id }));
  const again = await call(side, q({ limit: "4", lv: "debug,info,warn,error", before: page.entries[0].id }));
  check("paging back works on " + side, r.status === 200 && r.body.data.entries.length === 4 && JSON.stringify(r.body) === JSON.stringify(again.body), r.body.data?.entries?.length);
}
// The same page, asked of both with their own ids: ids carry the file's first stamp and an offset, so they are the same on both.
const first = firstRs.body.data.entries[0].id;
await compare("paging before a record", q({ limit: "4", lv: "debug,info,warn,error", before: first }), "GET", undefined, { normalize: view });
await compare("before an id nobody has", q({ limit: "4", before: "pzzzz.1" }), "GET", undefined, { normalize: view });
await compare("reach back to a record", q({ limit: "2", lv: "debug,info,warn,error", reach: "p" + first.slice(1) }), "GET", undefined, { normalize: view });
const oldestId = (await call("rs", q({ lv: "debug,info,warn,error", limit: "5000" }))).body.data.entries[0].id;
await compare("reach to the very first record", q({ limit: "2", lv: "debug,info,warn,error", reach: oldestId }), "GET", undefined, { normalize: view });
await compare("reach to a record that is gone", q({ limit: "2", reach: "p1.1" }), "GET", undefined, { normalize: view });

// ---- around
const all = (await call("rs", q({ lv: "debug,info,warn,error", limit: "5000" }))).body.data.entries;
const pick = (pred) => all.find(pred)?.id;
const idOf = (msgPart) => pick((e) => e.msg.includes(msgPart));
await compare("lines around one record", "/api/logs/around?n=2&ids=" + idOf("spawn failed"), "GET", undefined, { normalize: view });
await compare("lines around two records", "/api/logs/around?n=1&ids=" + [idOf("spawn failed"), idOf("back in step")].join(","), "GET", undefined, { normalize: view });
await compare("around, one source", "/api/logs/around?n=2&src=ai&ids=" + idOf("back in step"), "GET", undefined, { normalize: view });
await compare("around a browser row", "/api/logs/around?n=2&ids=" + pick((e) => e.src === "browser"), "GET", undefined, { normalize: view });
await compare("around with no n", "/api/logs/around?ids=" + idOf("spawn failed"), "GET", undefined, { normalize: view });
await compare("around with n over 50", "/api/logs/around?n=99&ids=" + idOf("spawn failed"), "GET", undefined, { normalize: view });
await compare("around with a fractional n", "/api/logs/around?n=2.5&ids=" + idOf("spawn failed"), "GET", undefined, { normalize: view });
await compare("around an id nobody has", "/api/logs/around?n=2&ids=p1.1", "GET", undefined, { normalize: view });
await compare("around nothing", "/api/logs/around?n=2", "GET", undefined, { normalize: view });

// ---- the old bug report's tail
await compare("the recent tail", "/api/logs/recent", "GET", undefined, { normalize: view });

// The comparisons above would pass on two empty lists, so say what the seeded logs really produced.
for (const side of ["ts", "rs"]) {
  const d = (await call(side, q({ lv: "debug,info,warn,error", limit: "5000" }))).body.data;
  const tags = new Set(d.entries.map((e) => e.tag));
  const cut = d.entries.find((e) => e.msg.startsWith("xxxx"));
  const long = d.entries.find((e) => e.tag === "scheduler");
  check("the seeded logs produced every kind of record on " + side,
    d.entries.length === 41 && ["stderr", "cloudflared", "Chrome·Mac", "Chrome·Mac 2", "weird-new-scope", "lsp"].every((t) => tags.has(t))
      && cut?.msg.length === 4001 && long?.more?.length === 301 && d.restarts.length === 4 && d.stats.browser.total === 11 && d.files.rotatedFiles === 2 && !d.entries.some((e) => e.msg.includes("without a newline")),
    { n: d.entries.length, restarts: d.restarts, rotated: d.files.rotatedFiles, cut: cut?.msg.length, more: long?.more?.length });
}
finish("p10-logs");
