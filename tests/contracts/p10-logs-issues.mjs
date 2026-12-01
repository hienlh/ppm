// Paired fixture: the Logs window's Issues tab and the pieces of a bug report. Both servers get the same logs (errors and warnings
// from the last day, in ppm.log, cloudflared.log and browser rows) and the same logs-issues.json, then the same dismissals, the same
// runs of the AI sorter (which has no account here, so a run that has something to send fails the same way on both), the same draft
// requests, the same Environment block and the same GitHub questions asked with no network.
import { Database } from "bun:sqlite";
import { chmodSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { HOMES, call, check, compare, finish, globalEvents, maskPaths } from "/contracts/basic-lib.mjs";

maskPaths(HOMES.ts, HOMES.rs);
const NOW = Date.now();
const BASE = NOW - 3 * 3_600_000;
const iso = (ms) => new Date(ms).toISOString();
const line = (min, lv, tag, msg) => `[${iso(BASE + min * 60_000)}] [${lv}] ${tag ? `[${tag}] ` : ""}${msg}`;
const SID = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
const SID2 = "11111111-2222-4333-8444-555555555555";

const live = [
  line(-1800, "ERROR", "chat", "thirty hours ago, outside the window"),
  line(0, "INFO", "supervisor", "Server started (PID 7)"),
  line(1, "WARN", "sdk", "retry 1 of 3 for account a1 after 429"),
  line(2, "WARN", "sdk", "retry 2 of 3 for account a2 after 529"),
  line(3, "WARN", "sdk", "retry 3 of 3 for account a3 after 1.5s"),
  line(4, "ERROR", "terminal", "spawn failed for /usr/bin/zsh (code 127)"),
  "    at spawn (terminal.ts:1)",
  line(5, "ERROR", "terminal", "spawn failed for /usr/bin/bash (code 126)"),
  line(6, "ERROR", "git", "fatal: not a git repository (or any parent up to mount point /home)"),
  line(7, "ERROR", "git", "fatal: not a git repository (or any parent up to mount point /mnt)"),
  line(8, "FATAL", "tunnel", "connector gone"),
  line(9, "WARN", "mcp", `session=${SID} server "alpha" went away at https://x.example/y?z=1`),
  line(10, "WARN", "mcp", `session=${SID2} server "beta" went away at https://q.example/`),
  line(11, "ERROR", "chat", "tool failed: toolu_01ABCdef for 53952680-0b07-4a1c-8d3e-111111111111"),
  "  caused by: ECONNRESET",
  "  while doing a thing",
  "",
  "  one more detail",
  "  and another",
  "  a sixth line that is not shown to the AI",
  line(12, "ERROR", "chat", "tool failed: toolu_02XYZ for 22222222-0b07-4a1c-8d3e-111111111111"),
  "TypeError: boom",
  "Warning: deprecated",
  line(13, "INFO", "chat", "an info line is never a problem"),
  line(14, "DEBUG", "chat", "nor is a debug line"),
  line(15, "ERROR", "weird-new-scope", "scope the table does not know password: hunter2"),
].join("\n") + "\n";
const cloudflared = [
  `${iso(BASE + 60_000).slice(0, 19)}Z ERR Unable to reach the origin`,
  `${iso(BASE + 120_000).slice(0, 19)}Z WRN Retrying connection token=secret123 in 1s`,
  `${iso(BASE + 180_000).slice(0, 19)}Z INF fine`,
].join("\n") + "\n";

// ---- what is stored from before: three issues in view, one dismissed, one with nothing in the window, one too old to keep
const fp = {
  terminal: "shell|terminal|error|spawn failed for <path> (code <n>)",
  sdk: "ai|sdk|warn|retry <n> of <n> for account <n> after <n>",
  mcp: "ai|mcp|warn|session=<id> server \"…\" went away at <url>",
  gone: "server|nothing|warn|x",
  git1: "files|git|error|fatal: not a git repository (or any parent up to mount point /home)",
  git2: "files|git|error|fatal: not a git repository (or any parent up to mount point /mnt)",
  tunnel: "tunnel|tunnel|error|connector gone",
  chat: "ai|chat|error|tool failed: <id> for <id>",
  weird: "server|weird-new-scope|error|scope the table does not know password: <n>",
  stderrErr: "server|stderr|error|TypeError: boom",
  stderrWarn: "server|stderr|warn|Warning: deprecated",
  cfErr: "tunnel|cloudflared|error|Unable to reach the origin",
  cfWarn: "tunnel|cloudflared|warn|Retrying connection token=[REDACTED] in <n>",
};
const browserFps = [
  "browser|Chrome·Mac|error|bad",
  "browser|Chrome·Mac|error|A part of the app failed to load: Loading chunk <n> failed",
  "browser|Chrome·Mac|warn|<n> console lines were not kept (too many in a minute)",
];
const stored = (id, cls, title, fps, extra = {}) => ({ id, cls, title, area: "Area", why: "Because.", ...extra, fingerprints: fps, createdAt: NOW - 86_400_000, lastSeen: NOW - 3_600_000 * 4 });
const state = () => ({
  version: 1,
  auto: false,
  issues: [
    stored("i0000001", "bug", "Terminals fail to start", [fp.terminal]),
    stored("i0000002", "setup", "The AI account keeps retrying", [fp.sdk], { fix: "Check the account." }),
    stored("i0000003", "expected", "Nothing here any more", [fp.gone]),
    stored("i0000004", "upstream", "An MCP server went away", [fp.mcp], { fix: "Restart it." }),
    { ...stored("i0000005", "bug", "Far too old", ["server|old|warn|x"]), lastSeen: NOW - 20 * 86_400_000 },
  ],
  dismissed: { [fp.mcp]: NOW - 3_600_000, "server|ancient|warn|x": NOW - 40 * 86_400_000 },
  // Every pattern no issue covers has been looked at already, so a plain run has nothing to send.
  skipped: {
    ...Object.fromEntries([fp.git1, fp.git2, fp.tunnel, fp.chat, fp.weird, fp.stderrErr, fp.stderrWarn, fp.cfErr, fp.cfWarn, ...browserFps].map((f) => [f, NOW - 3_600_000])),
    "server|old|warn|y": NOW - 20 * 86_400_000,
  },
  analyzedAt: NOW - 7_200_000,
  attemptedAt: NOW - 7_200_000,
  lastRun: { lines: 9, patterns: 4, tokens: 1234 },
  error: "an earlier failure",
});

for (const side of ["ts", "rs"]) {
  const home = HOMES[side];
  for (const name of ["ppm.log", "ppm.log.1", "ppm.log.2", "ppm.log.3", "cloudflared.log", "logs-issues.json"]) rmSync(`${home}/${name}`, { force: true });
  writeFileSync(`${home}/ppm.log`, live);
  // The reference logs every request it answers into ppm.log; read-only keeps its own lines out of what is compared.
  chmodSync(`${home}/ppm.log`, 0o444);
  writeFileSync(`${home}/cloudflared.log`, cloudflared);
  writeFileSync(`${home}/logs-issues.json`, JSON.stringify(state()));
}

// ---- browser rows
const MAC = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/154.0.0.0 Safari/537.36";
const sentAt = Date.now();
const row = (type, back, payload) => ({ ts: sentAt - back, type, payload });
const entries = [
  row("console_error", 3000, { args: ["bad"] }),
  row("chunk_error", 2000, { message: "Loading chunk 7 failed" }),
  row("console_dropped", 1000, { count: 12 }),
  row("console_log", 500, { args: ["fine"] }),
];
for (const side of ["ts", "rs"]) {
  const r = await call(side, "/api/trace", "POST", { deviceId: "dddddddd-aaaa-4bbb-8ccc-000000000001", sentAt, entries }, { headers: { "User-Agent": MAC } });
  check("browser rows accepted on " + side, r.status === 200 && r.body.data.accepted === entries.length, r);
}

const scrub = (v, key = "") => {
  if (Array.isArray(v)) return v.map((x) => scrub(x, key));
  if (v && typeof v === "object") return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, scrub(x, k)]));
  if (typeof v === "number" && ["ts", "last"].includes(key) && Math.abs(v - Date.now()) < 3_600_000) return "now";
  if (typeof v === "number" && ["windowFrom", "analyzedAt", "attemptedAt", "createdAt"].includes(key)) return "<t>";
  if (key === "error" && typeof v === "string" && v !== "an earlier failure") return "<error>";
  return v;
};
const view = (x) => { x.body = scrub(x.body); return x; };
const issuesOf = async (side) => (await call(side, "/api/logs/issues")).body.data;
const settle = async () => {
  for (let i = 0; i < 400; i++) {
    const [a, b] = [await issuesOf("ts"), await issuesOf("rs")];
    if (!a.running && !b.running) return;
    await Bun.sleep(100);
  }
  throw new Error("a run never finished");
};
const stateFile = (side) => scrub(JSON.parse(readFileSync(`${HOMES[side]}/logs-issues.json`, "utf8")));
const sameState = (label) => { const [a, b] = [stateFile("ts"), stateFile("rs")]; check(label, JSON.stringify(a) === JSON.stringify(b), { ts: a, rs: b }); };

// ---- login
for (const [method, path] of [
  ["GET", "/api/logs/issues"], ["GET", "/api/logs/issues/summary"], ["POST", "/api/logs/issues/analyze"], ["POST", "/api/logs/issues/auto"],
  ["POST", "/api/logs/issues/undismiss-all"], ["POST", "/api/logs/issues/i0000001/dismiss"], ["POST", "/api/logs/issues/i0000001/undismiss"],
  ["POST", "/api/logs/report/draft"], ["GET", "/api/logs/environment"], ["GET", "/api/logs/github/labels"], ["GET", "/api/logs/github/duplicates?q=x"],
]) await compare("needs login", path, method, method === "POST" ? {} : undefined, { login: false });

// ---- reading the issues
const events = await globalEvents();
const [first] = await compare("the issues, from what is stored and what the logs hold", "/api/logs/issues", "GET", undefined, { normalize: view });
await compare("the summary counts likely bugs that are not dismissed", "/api/logs/issues/summary", "GET", undefined, { normalize: view });
{
  const d = first.body.data;
  check("the seeded logs produced what the checks below rely on", d.issues.length === 3 && d.issues[0].id === "i0000001" && d.issues[0].count === 2 && d.issues[1].count === 3
    && d.issues[2].dismissed === true && d.unsorted > 10 && d.running === false && d.auto === false, { n: d.issues.length, counts: d.issues.map((i) => i.count), unsorted: d.unsorted });
}

// ---- dismissing
events.clear();
await compare("dismiss", "/api/logs/issues/i0000001/dismiss", "POST", {}, { normalize: view });
await compare("dismissed now", "/api/logs/issues", "GET", undefined, { normalize: view });
await compare("the summary follows", "/api/logs/issues/summary", "GET", undefined, { normalize: view });
await compare("dismiss again", "/api/logs/issues/i0000001/dismiss", "POST", {}, { normalize: view });
await compare("bring it back", "/api/logs/issues/i0000001/undismiss", "POST", {}, { normalize: view });
await compare("dismiss one nobody has", "/api/logs/issues/nope/dismiss", "POST", {}, { normalize: view });
await compare("bring back one nobody has", "/api/logs/issues/nope/undismiss", "POST", {}, { normalize: view });
await compare("dismiss one whose logs are gone from the window", "/api/logs/issues/i0000003/dismiss", "POST", {}, { normalize: view });
await compare("dismiss one that was too old to keep", "/api/logs/issues/i0000005/dismiss", "POST", {}, { normalize: view });
await compare("undismiss all", "/api/logs/issues/undismiss-all", "POST", {}, { normalize: view });
await compare("nothing is dismissed", "/api/logs/issues", "GET", undefined, { normalize: view });
sameState("the stored file after dismissals (old entries pruned, key order kept)");
await Bun.sleep(300);
{
  const n = (side) => events.out[side].filter((e) => e.type === "logs:issues-changed").length;
  check("each change that happened was announced the same number of times", n("ts") === n("rs") && n("rs") === 5, [n("ts"), n("rs")]);
}

// ---- Auto
await compare("auto without a body", "/api/logs/issues/auto", "POST", undefined);
await compare("auto with garbage", "/api/logs/issues/auto", "POST", { raw: "not json", type: "application/json" });
await compare("auto with a word", "/api/logs/issues/auto", "POST", { on: "yes" });
await compare("auto with null", "/api/logs/issues/auto", "POST", { on: null });
await compare("auto off", "/api/logs/issues/auto", "POST", { on: false });
sameState("the stored file after Auto off");

// ---- a run with nothing to send, then one that has patterns and no account
await compare("analyze with a body that is not JSON", "/api/logs/issues/analyze", "POST", { raw: "x", type: "application/json" });
await settle();
const afterFirstRun = await Promise.all(["ts", "rs"].map(issuesOf));
check("a run with nothing to send ended cleanly and cleared the earlier failure", afterFirstRun.every((d) => d.running === false && d.error === null && typeof d.analyzedAt === "number"), afterFirstRun.map((d) => d.error));
await compare("the issues after a run", "/api/logs/issues", "GET", undefined, { normalize: view });
sameState("the stored file after a run");
await compare("a full run", "/api/logs/issues/analyze", "POST", { full: true });
await settle();
await compare("the issues after a full run", "/api/logs/issues", "GET", undefined, { normalize: view });
sameState("the stored file after a full run");
{
  const d = await Promise.all(["ts", "rs"].map(issuesOf));
  check("a full run with patterns to send ended in an error on both", d.every((x) => typeof x.error === "string" && x.error !== "an earlier failure"), d.map((x) => x.error));
}

// ---- the draft of a report
const draft = (label, body) => compare("draft: " + label, "/api/logs/report/draft", "POST", body, { normalize: (x) => { if (x.status === 502 && x.body?.error !== "There are no lines in the report") x.body.error = "<ai error>"; return x; } });
await draft("no body", undefined);
await draft("not JSON", { raw: "nope", type: "application/json" });
await draft("null", { raw: "null", type: "application/json" });
await draft("an array", []);
await draft("an empty object", {});
await draft("snippets only", { snippets: [] });
await draft("environment only", { environment: [] });
await draft("a snippet with no label", { snippets: [{ lines: ["a"] }], environment: [] });
await draft("a snippet with a numeric label", { snippets: [{ label: 5, lines: ["a"] }], environment: [] });
await draft("a snippet with no lines", { snippets: [{ label: "a" }], environment: [] });
await draft("a snippet with a non-string line", { snippets: [{ label: "a", lines: ["a", 2] }], environment: [] });
await draft("a null snippet", { snippets: [null], environment: [] });
await draft("too many lines", { snippets: [{ label: "a", lines: Array.from({ length: 2001 }, () => "x") }], environment: [] });
await draft("too many characters", { snippets: [{ label: "a", lines: Array.from({ length: 5 }, () => "x".repeat(90_000)) }], environment: [] });
await draft("the limit on lines is checked after each snippet is valid", { snippets: [{ label: "a", lines: Array.from({ length: 2001 }, () => "x") }, { label: 3, lines: [] }], environment: [] });
await draft("no snippets at all", { snippets: [], environment: [["PPM", "v1"]] });
await draft("environment rows that are not pairs are dropped", { snippets: [], environment: [["a"], [1, 2], "x", ["k", "v", "w"], ["ok", "fine"]], note: "n" });
await draft("a valid request with nobody to ask", { snippets: [{ label: "Chosen lines", lines: ["[2025-01-01T00:00:00.000Z] [ERROR] [chat] boom token=abc"] }], environment: [["PPM", "v1"]], note: "I clicked it" });
await draft("a snippet with no lines still asks", { snippets: [{ label: "Empty", lines: [] }], environment: [] });

// ---- the Environment block, with the tunnel set several ways
const setTunnel = (value) => {
  for (const [side, file, table] of [["ts", "ppm.db", "config"], ["rs", "ppm-rs.db", "settings"]]) {
    const db = new Database(`${HOMES[side]}/${file}`);
    if (value === undefined) db.query(`DELETE FROM ${table} WHERE key='tunnel'`).run();
    else db.query(`INSERT INTO ${table}(key,value) VALUES('tunnel',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value`).run(JSON.stringify(value));
    db.close();
  }
};
// The Host row ends with the runtime ("Bun 1.x" there); everything before that must match.
const environment = (x) => { for (const r of x.body?.data ?? []) if (r[0] === "Host") r[1] = r[1].replace(/, [^,]+$/, ", <runtime>"); return x; };
for (const [label, value] of [
  ["no tunnel setting", undefined],
  ["the tunnel off", { enabled: false }],
  ["a named tunnel with everything it needs", { mode: "named", namedTunnelToken: "t", namedTunnelHostname: "h", zoneID: "z", accountID: "a" }],
  ["a named tunnel missing a field", { mode: "named", namedTunnelToken: "t", namedTunnelHostname: "h", zoneID: "z" }],
  ["the tunnel dismissed but on", { dismissed: true }],
]) {
  setTunnel(value);
  await compare("environment with " + label, "/api/logs/environment", "GET", undefined, { normalize: environment });
}
{
  const [a, b] = await Promise.all(["ts", "rs"].map((s) => call(s, "/api/logs/environment")));
  check("the block holds the four rows a report shows", [a, b].every((r) => r.body.data.map((x) => x[0]).join() === "PPM,Host,Claude Agent SDK,Tunnel"), [a.body, b.body]);
}

// ---- GitHub, with no network
await compare("labels fall back to GitHub's defaults", "/api/logs/github/labels");
await compare("labels again (not cached when they could not be read)", "/api/logs/github/labels");
await compare("duplicates of nothing", "/api/logs/github/duplicates");
await compare("duplicates of symbols only", "/api/logs/github/duplicates?q=" + encodeURIComponent("!!! ??? a b"));
await compare("duplicates with a real question", "/api/logs/github/duplicates?q=" + encodeURIComponent("tunnel keeps dropping repo:evil/x"), "GET", undefined, { normalize: (x) => { if (x.status === 502) x.body.error = "<network error>"; return x; } });

// ---- paired success for report/draft and issues/analyze through the configured account router
const fakeApi = process.env.ANTHROPIC_BASE_URL;
check("fake Anthropic API URL configured", typeof fakeApi === "string" && fakeApi.startsWith("http://127.0.0.1:"), fakeApi);
const fakeReqs = async () => (await (await fetch(`${fakeApi}/_requests`)).json()).requests;
const resetFake = async () => { await fetch(`${fakeApi}/_reset`, { method: "POST" }); };

const ids = { ts: {}, rs: {} };
for (const side of ["ts", "rs"]) {
  for (const name of ["alice", "bob"]) {
    const r = await call(side, "/api/accounts", "POST", { apiKey: `fixture-${name}`, label: name });
    check(`enrolled ${name} on ${side}`, r.status === 200 && typeof r.body.data?.id === "string", r);
    ids[side][name] = r.body.data.id;
  }
}
await compare("configure round-robin strategy for logs AI", "/api/accounts/settings", "PUT", { strategy: "round-robin", maxRetry: 0, cooldownEnabled: false });

const draftBody = {
  snippets: [{ label: "Chosen lines", lines: ["[2025-01-01T00:00:00.000Z] [ERROR] [chat] boom token=abc"] }],
  environment: [["PPM", "v1"]],
  note: "I clicked it",
};
const draftReplies = {};
const draftTokens = {};
for (const side of ["ts", "rs"]) {
  await resetFake();
  draftReplies[side] = await call(side, "/api/logs/report/draft", "POST", draftBody);
  draftTokens[side] = (await fakeReqs()).filter((r) => r.status === 200).map((r) => `${r.token}:${r.kind}`);
}
check("report/draft succeeds and matches TS with managed account router",
  draftReplies.ts.status === 200 && draftReplies.rs.status === 200 && JSON.stringify(draftReplies.ts.body) === JSON.stringify(draftReplies.rs.body),
  { ts: draftReplies.ts, rs: draftReplies.rs });
check("report/draft routed to first managed account (fixture-alice) on both",
  JSON.stringify(draftTokens.ts) === JSON.stringify(["fixture-alice:draft"]) && JSON.stringify(draftTokens.rs) === JSON.stringify(["fixture-alice:draft"]),
  draftTokens);

const analyzeTokens = {};
for (const side of ["ts", "rs"]) {
  await resetFake();
  const started = await call(side, "/api/logs/issues/analyze", "POST", { full: true });
  check(`issues/analyze started on ${side}`, started.status === 200 && started.body.data?.started === true, started);
  for (let i = 0; i < 400; i++) {
    const d = await issuesOf(side);
    if (!d.running) break;
    await Bun.sleep(100);
  }
  analyzeTokens[side] = (await fakeReqs()).filter((r) => r.status === 200).map((r) => `${r.token}:${r.kind}`);
}
check("issues/analyze rotated to second managed account (fixture-bob) on both",
  JSON.stringify(analyzeTokens.ts) === JSON.stringify(["fixture-bob:issues"]) && JSON.stringify(analyzeTokens.rs) === JSON.stringify(["fixture-bob:issues"]),
  analyzeTokens);

const scrubAnalyzed = (v, key = "", parent = "") => {
  if (Array.isArray(v)) return v.map((x) => scrubAnalyzed(x, key, parent));
  if (v && typeof v === "object") return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, scrubAnalyzed(x, k, key)]));
  if (key === "id" && typeof v === "string" && /^i[0-9a-f]{8}$/.test(v)) return "<id>";
  if (key === "tokens" && typeof v === "number" && v > 0) return "<tokens>";
  if (parent === "skipped" && typeof v === "number" && Math.abs(v - Date.now()) < 60_000) return "<t>";
  return scrub(v, key);
};
const viewAnalyzed = (x) => { x.body = scrubAnalyzed(x.body); return x; };
const [sortedTs, sortedRs] = await compare("issues after managed-account analyze", "/api/logs/issues", "GET", undefined, { normalize: viewAnalyzed });
check("analyze created the two sorted issues with no error on both",
  sortedTs.body.data.error === null && sortedRs.body.data.error === null && sortedRs.body.data.issues.length === 2 && sortedRs.body.data.issues[0].title === "Fixture sorted primary issue",
  { tsErr: sortedTs.body.data.error, rsErr: sortedRs.body.data.error, titles: sortedRs.body.data.issues.map((i) => i.title) });
await compare("summary after managed-account analyze", "/api/logs/issues/summary", "GET", undefined, { normalize: viewAnalyzed });
{
  const a = scrubAnalyzed(JSON.parse(readFileSync(`${HOMES.ts}/logs-issues.json`, "utf8")));
  const b = scrubAnalyzed(JSON.parse(readFileSync(`${HOMES.rs}/logs-issues.json`, "utf8")));
  check("stored logs-issues.json matches after managed-account analyze", JSON.stringify(a) === JSON.stringify(b), { ts: a, rs: b });
}

// Disabling alice forces the router onto bob; disabling both returns the no-account error.
for (const side of ["ts", "rs"]) {
  const p = await call(side, `/api/accounts/${ids[side].alice}`, "PATCH", { status: "disabled" });
  check(`disabled alice on ${side}`, p.status === 200, p);
}
const afterDisableTokens = {};
for (const side of ["ts", "rs"]) {
  await resetFake();
  const r = await call(side, "/api/logs/report/draft", "POST", draftBody);
  check(`report/draft after disabling alice succeeds on ${side}`, r.status === 200, r);
  afterDisableTokens[side] = (await fakeReqs()).filter((req) => req.status === 200).map((req) => `${req.token}:${req.kind}`);
}
check("disabled alice skipped in favor of fixture-bob on both",
  JSON.stringify(afterDisableTokens.ts) === JSON.stringify(["fixture-bob:draft"]) && JSON.stringify(afterDisableTokens.rs) === JSON.stringify(["fixture-bob:draft"]),
  afterDisableTokens);

for (const side of ["ts", "rs"]) {
  const p = await call(side, `/api/accounts/${ids[side].bob}`, "PATCH", { status: "disabled" });
  check(`disabled bob on ${side}`, p.status === 200, p);
}
await compare("report/draft fails identically when all managed accounts are disabled", "/api/logs/report/draft", "POST", draftBody);

const reqCounts = {};
for (const side of ["ts", "rs"]) {
  const list = (await call(side, "/api/accounts")).body.data;
  reqCounts[side] = list.map((a) => ({ label: a.label, totalRequests: a.totalRequests, hasLastUsed: typeof a.lastUsedAt === "number" }));
}
check("account usage counters match across TS and Rust", JSON.stringify(reqCounts.ts) === JSON.stringify(reqCounts.rs), reqCounts);

// ---- wrong methods match TS Hono fallback (404 on non-GET, app shell on GET)
for (const method of ["POST", "PUT", "PATCH", "DELETE"]) {
  await compare(`wrong method ${method} /api/logs/issues/summary`, "/api/logs/issues/summary", method, {});
}
await compare("wrong method POST /api/logs returns 404", "/api/logs", "POST", {});
await compare("wrong method GET /api/logs/issues/analyze falls through to app shell", "/api/logs/issues/analyze", "GET");

events.close();

finish("p10-logs-issues");
