// Paired contract fixture for /api/jira/* (all 32 routes).
// Uses synthetic loopback Jira REST v3 server and synthetic tokens only.
import assert from "node:assert/strict";
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { Database } from "bun:sqlite";
import { join } from "node:path";
import { call, check, compare, finish, globalEvents, HOMES, PORTS, tokens } from "./basic-lib.mjs";

const TOK_1 = "SYNTH-JIRA-API-TOKEN-01";
const TOK_2 = "SYNTH-JIRA-API-TOKEN-02";
const TOK_3 = "SYNTH-JIRA-API-TOKEN-03";
const SITE_1 = "https://jira.example.invalid";
const SITE_ALT = "https://jira-alt.example.invalid";
const EMAIL_1 = "dev@example.invalid";
const EMAIL_ALT = "alt@example.invalid";

async function waitReady(label, url, timeoutMs = 30_000) {
  const deadline = Date.now() + timeoutMs;
  let lastErr = "not ready";
  while (Date.now() < deadline) {
    try {
      const r = await fetch(url);
      if (r.ok) return;
      lastErr = `HTTP ${r.status}`;
    } catch (e) {
      lastErr = String(e?.message ?? e);
    }
    await Bun.sleep(50);
  }
  throw new Error(`${label} failed to become ready: ${lastErr}`);
}
await Promise.all([
  waitReady("ts server", `http://127.0.0.1:${PORTS.ts}/api/health`),
  waitReady("rs server", `http://127.0.0.1:${PORTS.rs}/api/health`),
]);

const events = await globalEvents();

function normTs(obj) {
  if (Array.isArray(obj)) return obj.map(normTs);
  if (!obj || typeof obj !== "object") return obj;
  const out = {};
  for (const [k, v] of Object.entries(obj)) {
    if ((k === "createdAt" || k === "lastPolledAt" || k === "readAt") && typeof v === "string" && v.length > 0) {
      out[k] = "TS";
    } else if (k === "sessionId" && typeof v === "string" && v.length > 0) {
      out[k] = "UUID";
    } else {
      out[k] = normTs(v);
    }
  }
  return out;
}
const normBody = (r) => ({ ...r, body: normTs(r.body) });

// Setup a project on both servers (same order -> identical integer projectId = 1)
for (const side of ["ts", "rs"]) {
  const dir = `/scratch/jira-proj-${side}`;
  mkdirSync(dir, { recursive: true });
  const r = await call(side, "/api/projects", "POST", { name: "jirademo", path: dir });
  assert.equal(r.status, 201);
}

// 1. GET /api/jira/config/projects (route 1)
const [projTs, projRs] = await compare(
  "list projects with integer ids",
  "/api/jira/config/projects",
  "GET",
  undefined,
  {
    expectStatus: 200,
    normalize: (r) => ({
      ...r,
      body: r.body?.ok ? { ...r.body, data: r.body.data.map((p) => ({ ...p, path: p.path.replace(/-(ts|rs)$/, "-SIDE") })) } : r.body,
    }),
  },
);
const pid = projTs.body.data[0].id;
assert.equal(pid, projRs.body.data[0].id);

// 2. Config CRUD + validation + endpoint-change token clearing + test (routes 2-6)
await compare("list configs starts empty", "/api/jira/config", "GET", undefined, { expectStatus: 200 });
await compare("get config invalid id", "/api/jira/config/notanumber", "GET", undefined, { expectStatus: 400 });
await compare("get config missing", `/api/jira/config/${pid}`, "GET", undefined, { expectStatus: 404 });
await compare("delete config invalid id", "/api/jira/config/abc", "DELETE", undefined, { expectStatus: 400 });
await compare("delete config missing", `/api/jira/config/${pid}`, "DELETE", undefined, { expectStatus: 404 });
await compare("test config invalid id", "/api/jira/config/abc/test", "POST", {}, { expectStatus: 400 });
await compare("test config missing", `/api/jira/config/${pid}/test`, "POST", {}, { expectStatus: 404 });

await compare("put config missing fields", `/api/jira/config/${pid}`, "PUT", { baseUrl: SITE_1 }, { expectStatus: 400 });
await compare("put config non-https", `/api/jira/config/${pid}`, "PUT", { baseUrl: "http://jira.example.invalid", email: EMAIL_1, token: TOK_1 }, { expectStatus: 400 });
await compare("put config invalid url", `/api/jira/config/${pid}`, "PUT", { baseUrl: "https://not a valid url", email: EMAIL_1, token: TOK_1 }, { expectStatus: 400 });
await compare("put config new without token", `/api/jira/config/${pid}`, "PUT", { baseUrl: SITE_1, email: EMAIL_1 }, { expectStatus: 400 });

events.clear();
const [cfgCreateTs, cfgCreateRs] = await compare(
  "put config create",
  `/api/jira/config/${pid}`,
  "PUT",
  { baseUrl: SITE_1, email: EMAIL_1, token: TOK_1 },
  { expectStatus: 200, normalize: normBody },
);
const cid = cfgCreateTs.body.data.id;
assert.equal(cid, cfgCreateRs.body.data.id);
check(
  "put config broadcasts jira:config_changed on both",
  await events.seen("jira:config_changed"),
  events.out,
);

await compare("get config created", `/api/jira/config/${pid}`, "GET", undefined, { expectStatus: 200, normalize: normBody });
await compare("list configs includes created", "/api/jira/config", "GET", undefined, { expectStatus: 200, normalize: normBody });
await compare("test connection succeeds", `/api/jira/config/${pid}/test`, "POST", {}, { expectStatus: 200 });

// Update same host/email without token -> keeps token
await compare(
  "put config same endpoint keeps token",
  `/api/jira/config/${pid}`,
  "PUT",
  { baseUrl: `${SITE_1}/`, email: EMAIL_1.toUpperCase() },
  { expectStatus: 200, normalize: normBody },
);
await compare("test connection still works after keep", `/api/jira/config/${pid}/test`, "POST", {}, { expectStatus: 200 });

// Change host without new token -> clears token and returns tokenCleared: true!
await compare(
  "put config changed host clears token",
  `/api/jira/config/${pid}`,
  "PUT",
  { baseUrl: SITE_ALT, email: EMAIL_1 },
  { expectStatus: 200, normalize: normBody },
);
await compare("test connection refused when token cleared", `/api/jira/config/${pid}/test`, "POST", {}, { expectStatus: 400 });
await compare("metadata refused when token cleared", `/api/jira/metadata/${cid}/projects`, "GET", undefined, { expectStatus: 404 });

// Restore valid endpoint + new token
await compare(
  "put config restore with new token",
  `/api/jira/config/${pid}`,
  "PUT",
  { baseUrl: SITE_1, email: EMAIL_1, token: TOK_2 },
  { expectStatus: 200, normalize: normBody },
);
await compare("test connection succeeds with new token", `/api/jira/config/${pid}/test`, "POST", {}, { expectStatus: 200 });

// 3. Watchers CRUD + test-jql + pull + pull-all (routes 7-14)
await compare("list watchers missing configId", "/api/jira/watchers", "GET", undefined, { expectStatus: 400 });
await compare("list watchers empty", `/api/jira/watchers?configId=${cid}`, "GET", undefined, { expectStatus: 200 });
await compare("get watcher missing", "/api/jira/watchers/9999", "GET", undefined, { expectStatus: 404 });
await compare("create watcher missing fields", "/api/jira/watchers", "POST", { configId: cid, name: "X" }, { expectStatus: 400 });
await compare("create watcher bad mode", "/api/jira/watchers", "POST", { configId: cid, name: "X", jql: "project = PROJ", mode: "bogus" }, { expectStatus: 400 });

events.clear();
const [w1Ts, w1Rs] = await compare(
  "create watcher (clamps interval below 30s)",
  "/api/jira/watchers",
  "POST",
  { configId: cid, name: "Bug Watcher", jql: "project = PROJ", intervalMs: 5000, mode: "debug", promptTemplate: "Fix {issue_key}: {summary}" },
  { expectStatus: 201, normalize: normBody },
);
const wid = w1Ts.body.data.id;
assert.equal(wid, w1Rs.body.data.id);
assert.equal(w1Rs.body.data.intervalMs, 30_000);
check(
  "create watcher broadcasts jira:watchers_changed on both",
  await events.seen("jira:watchers_changed"),
  events.out,
);

await compare("list watchers returns created", `/api/jira/watchers?configId=${cid}`, "GET", undefined, { expectStatus: 200, normalize: normBody });
await compare("get watcher by id", `/api/jira/watchers/${wid}`, "GET", undefined, { expectStatus: 200, normalize: normBody });
await compare("update watcher bad mode", `/api/jira/watchers/${wid}`, "PUT", { mode: "nope" }, { expectStatus: 400 });
await compare("update watcher missing", "/api/jira/watchers/9999", "PUT", { name: "x" }, { expectStatus: 404 });
await compare(
  "update watcher fields & clamp high interval",
  `/api/jira/watchers/${wid}`,
  "PUT",
  { name: "Bug Watcher 2", intervalMs: 9_999_999, mode: "notify", enabled: true },
  { expectStatus: 200, normalize: normBody },
);

// test-jql
await compare("test-jql missing fields", "/api/jira/watchers/test-jql", "POST", { configId: cid }, { expectStatus: 400 });
await compare("test-jql missing config", "/api/jira/watchers/test-jql", "POST", { configId: 9999, jql: "project = PROJ" }, { expectStatus: 404 });
await compare("test-jql valid", "/api/jira/watchers/test-jql", "POST", { configId: cid, jql: "project = PROJ" }, { expectStatus: 200 });
await compare("test-jql upstream 400 -> 502", "/api/jira/watchers/test-jql", "POST", { configId: cid, jql: "FORCE_ERR" }, { expectStatus: 502 });

// pull & pull-all (with notification delay=0 so watcher mode=notify & debug done land immediately in feed)
await compare("set notification delay 0 for jira producers", "/api/notifications/settings", "PUT", { delay_seconds: 0 }, { expectStatus: 200 });
await compare("pull watcher inserts 2 issues", `/api/jira/watchers/${wid}/pull`, "POST", {}, { expectStatus: 200 });
for (const side of ["ts", "rs"]) {
  let okNotify = false;
  for (let i = 0; i < 40; i++) {
    const f = await call(side, "/api/notifications/feed?limit=20", "GET");
    const titles = (f.body?.data?.rows ?? []).map((r) => r.title);
    if (titles.includes("Jira: PROJ-101") && titles.includes("Jira: PROJ-102")) { okNotify = true; break; }
    await Bun.sleep(50);
  }
  assert.ok(okNotify, `${side}: expected notify watcher to record Jira: PROJ-101 and PROJ-102 in notification feed`);
}
await compare("pull watcher again deduplicates (0 new)", `/api/jira/watchers/${wid}/pull`, "POST", {}, { expectStatus: 200 });
await compare("pull-all polls enabled watchers", "/api/jira/watchers/pull-all", "POST", {}, { expectStatus: 200 });

// 4. Results CRUD, stats, unread-count, soft-delete resurrection, manual tracking (routes 15-21)
const [resListTs, resListRs] = await compare("list results", `/api/jira/results?watcherId=${wid}&limit=10&offset=0`, "GET", undefined, { expectStatus: 200, normalize: normBody });
assert.equal(resListTs.body.data.length, 2);
const rid1 = resListTs.body.data.find((r) => r.issueKey === "PROJ-101").id;
const rid2 = resListTs.body.data.find((r) => r.issueKey === "PROJ-102").id;
assert.equal(rid1, resListRs.body.data.find((r) => r.issueKey === "PROJ-101").id);

await compare("get result by id", `/api/jira/results/${rid1}`, "GET", undefined, { expectStatus: 200, normalize: normBody });
await compare("get result missing", "/api/jira/results/99999", "GET", undefined, { expectStatus: 404 });
await compare("results stats", "/api/jira/results/stats", "GET", undefined, { expectStatus: 200 });
await compare("results unread-count (pending not unread)", "/api/jira/results/unread-count", "GET", undefined, { expectStatus: 200 });

// Soft delete & resurrection on next pull!
await compare("soft delete result", `/api/jira/results/${rid2}`, "DELETE", undefined, { expectStatus: 200 });
await compare("soft delete missing", "/api/jira/results/99999", "DELETE", undefined, { expectStatus: 404 });
await compare("list results hides soft-deleted", `/api/jira/results?watcherId=${wid}`, "GET", undefined, { expectStatus: 200, normalize: normBody });
await compare("pull resurrects soft-deleted result", `/api/jira/watchers/${wid}/pull`, "POST", {}, { expectStatus: 200 });

// Manual tracking
await compare("manual result missing fields", "/api/jira/results/manual", "POST", { configId: cid }, { expectStatus: 400 });
await compare("manual result invalid issueKey", "/api/jira/results/manual", "POST", { configId: cid, issueKey: "badkey" }, { expectStatus: 400 });
await compare("manual result missing config", "/api/jira/results/manual", "POST", { configId: 9999, issueKey: "PROJ-200" }, { expectStatus: 404 });
await compare("manual result upstream 404 -> 502", "/api/jira/results/manual", "POST", { configId: cid, issueKey: "PROJ-404" }, { expectStatus: 502 });
await compare("manual result creates row", "/api/jira/results/manual", "POST", { configId: cid, issueKey: "PROJ-200" }, { expectStatus: 201 });

// 5. Debug, cancel, resume, mark read (routes 22-24 + read + unread-count)
await compare("debug missing result", "/api/jira/results/99999/debug", "POST", {}, { expectStatus: 404 });
await compare("resume missing result", "/api/jira/results/99999/resume", "POST", {}, { expectStatus: 404 });
await compare("resume pending result refused", `/api/jira/results/${rid1}/resume`, "POST", {}, { expectStatus: 400 });
await compare("cancel non-active result refused", `/api/jira/results/${rid1}/cancel`, "POST", {}, { expectStatus: 404 });

// Enroll a synthetic managed Claude account in each disposable home before running debug sessions.
const claudeAcctIds = {};
for (const side of ["ts", "rs"]) {
  const r = await call(side, "/api/accounts", "POST", {
    apiKey: "fixture-jira-claude",
    label: "JiraClaude",
  });
  assert.equal(r.status, 200, `${side} add managed claude account failed: ${JSON.stringify(r)}`);
  claudeAcctIds[side] = r.body.data.id;
}
// Wait until Codex provider is registered on TS (bootstrap probe runs async at startup).
for (let i = 0; i < 60; i++) {
  const r = await call("ts", "/api/settings/ai", "GET");
  if (r.body?.data?.providers?.codex) break;
  await Bun.sleep(50);
}

// Run debug on rid1 -> wait until status == "done" on both servers!
events.clear();
await compare("debug starts session on rid1", `/api/jira/results/${rid1}/debug`, "POST", { prompt: "Inspect PROJ-101" }, { expectStatus: 200 });
async function waitStatus(side, id, target) {
  let last = null;
  for (let i = 0; i < 80; i++) {
    const r = await call(side, `/api/jira/results/${id}`, "GET");
    last = r.body?.data;
    if (last?.status === target) return last;
    await Bun.sleep(100);
  }
  const logTail = readFileSync(side === "ts" ? "/scratch/reference.log" : "/scratch/rust.log", "utf8").slice(-2000);
  throw new Error(`${side}: result ${id} did not reach ${target} (last=${JSON.stringify(last)})\n---LOG---\n${logTail}`);
}
function simplMsgs(r) {
  return (r.body?.data?.messages ?? []).map((m) => ({
    role: m.role,
    content: String(m.content ?? "").trim(),
  }));
}
const [doneTs, doneRs] = await Promise.all([waitStatus("ts", rid1, "done"), waitStatus("rs", rid1, "done")]);
check(
  "debug session completes via managed Claude account TS==Rust",
  doneTs.status === "done"
    && doneRs.status === "done"
    && !!doneTs.sessionId
    && !!doneRs.sessionId
    && doneTs.aiSummary === "claude-debug:managed-claude"
    && doneRs.aiSummary === "claude-debug:managed-claude",
  { ts: normTs(doneTs), rs: normTs(doneRs) },
);
const debugFeed = {};
for (const [side, doneRow] of [["ts", doneTs], ["rs", doneRs]]) {
  let matched = null;
  for (let i = 0; i < 40; i++) {
    const f = await call(side, "/api/notifications/feed?limit=20", "GET");
    matched = (f.body?.data?.rows ?? []).find(
      (r) => r.title === "Jira: PROJ-101" && r.project === "jirademo" && r.sessionId === doneRow.sessionId,
    );
    if (matched) break;
    await Bun.sleep(50);
  }
  debugFeed[side] = matched ? { kind: matched.kind, title: matched.title, body: matched.body, project: matched.project } : null;
}
check(
  "jira debug completion broadcasts jira notification feed row TS==Rust",
  JSON.stringify(debugFeed.rs) === JSON.stringify(debugFeed.ts) && debugFeed.rs?.title === "Jira: PROJ-101",
  debugFeed,
);
const [hist1Ts, hist1Rs] = await Promise.all([
  call("ts", `/api/project/jirademo/chat/sessions/${doneTs.sessionId}/messages`, "GET"),
  call("rs", `/api/project/jirademo/chat/sessions/${doneRs.sessionId}/messages`, "GET"),
]);
check(
  "opened Claude debug session history matches TS==Rust",
  hist1Ts.status === 200
    && hist1Rs.status === 200
    && JSON.stringify(simplMsgs(hist1Ts)) === JSON.stringify(simplMsgs(hist1Rs))
    && simplMsgs(hist1Rs).some((m) => m.role === "user" && m.content.includes("Inspect PROJ-101"))
    && simplMsgs(hist1Rs).some((m) => m.role === "assistant" && m.content === "claude-debug:managed-claude"),
  { ts: simplMsgs(hist1Ts), rs: simplMsgs(hist1Rs) },
);
await compare("debug already done refused", `/api/jira/results/${rid1}/debug`, "POST", {}, { expectStatus: 400 });
await compare("unread-count is now 1", "/api/jira/results/unread-count", "GET", undefined, { expectStatus: 200 });
await compare("mark result read", `/api/jira/results/${rid1}/read`, "PATCH", {}, { expectStatus: 200 });
await compare("mark result read again -> 404", `/api/jira/results/${rid1}/read`, "PATCH", {}, { expectStatus: 404 });
await compare("unread-count back to 0", "/api/jira/results/unread-count", "GET", undefined, { expectStatus: 200 });

// Enroll a synthetic managed Codex account in each disposable home.
for (const side of ["ts", "rs"]) {
  const r = await call(side, "/api/codex-accounts/api-key", "POST", {
    apiKey: "fixture-jira-codex",
    label: "JiraCodex",
  });
  assert.equal(r.status, 201, `${side} add managed codex account failed: ${JSON.stringify(r)}`);
}

// Cancel a running Claude debug session on rid2 -> switch default_provider to "codex" -> resume!
// Resume MUST stay on Claude (existing session's provider), NOT switch to the new default "codex".
await compare("debug slow session on rid2", `/api/jira/results/${rid2}/debug`, "POST", { prompt: "slow-cancel test" }, { expectStatus: 200 });
for (const side of ["ts", "rs"]) {
  for (let i = 0; i < 40; i++) {
    const r = await call(side, `/api/jira/results/${rid2}`, "GET");
    if (r.body?.data?.status === "running" && r.body?.data?.sessionId) break;
    await Bun.sleep(25);
  }
}
await compare("cancel active debug session", `/api/jira/results/${rid2}/cancel`, "POST", {}, { expectStatus: 200 });
const [failTs, failRs] = await Promise.all([waitStatus("ts", rid2, "failed"), waitStatus("rs", rid2, "failed")]);
for (const side of ["ts", "rs"]) {
  for (let i = 0; i < 60; i++) {
    const r = await call(side, `/api/jira/results/${rid2}/cancel`, "POST", {});
    if (r.status === 404) break;
    await Bun.sleep(50);
  }
}
check(
  "cancelled debug session marked failed with Cancelled by user",
  failTs.aiSummary === "Cancelled by user" && failRs.aiSummary === "Cancelled by user" && !!failTs.sessionId && !!failRs.sessionId,
  { ts: failTs.aiSummary, rs: failRs.aiSummary },
);

// Switch default_provider to "codex" before resuming the Claude session on rid2.
for (const side of ["ts", "rs"]) {
  const r = await call(side, "/api/settings/ai", "PUT", {
    default_provider: "codex",
    providers: { codex: { type: "cli", cli_command: "codex" } },
  });
  assert.equal(r.status, 200, `${side} set default_provider=codex failed: ${JSON.stringify(r)}`);
}
await compare("resume failed Claude debug session while default is codex", `/api/jira/results/${rid2}/resume`, "POST", { prompt: "Finish PROJ-102" }, { expectStatus: 200 });
const [resumedTs, resumedRs] = await Promise.all([waitStatus("ts", rid2, "done"), waitStatus("rs", rid2, "done")]);
check(
  "resumed Claude debug session stays on Claude with managed account TS==Rust",
  resumedTs.status === "done"
    && resumedRs.status === "done"
    && resumedTs.sessionId === failTs.sessionId
    && resumedRs.sessionId === failRs.sessionId
    && resumedTs.aiSummary === resumedRs.aiSummary
    && /^claude-(debug|resume):managed-claude$/.test(resumedRs.aiSummary),
  { ts: normTs(resumedTs), rs: normTs(resumedRs) },
);

// Pull 3 additional results (PROJ-201, PROJ-202, PROJ-203) to test:
// - all-managed-accounts-unavailable (Claude)
// - configured provider selection for new chat (Codex + managed Codex account + history)
// - correct provider on resume for Codex when default_provider switches back to Claude
const [w2Ts, w2Rs] = await compare(
  "create extra watcher for provider/account scenarios",
  "/api/jira/watchers",
  "POST",
  { configId: cid, name: "Extra Debug", jql: "project = EXTRA_RESULTS", mode: "notify", intervalMs: 60000 },
  { expectStatus: 201, normalize: normBody },
);
const wid2 = w2Ts.body.data.id;
assert.equal(wid2, w2Rs.body.data.id);
await compare("pull extra watcher results", `/api/jira/watchers/${wid2}/pull`, "POST", {}, { expectStatus: 200 });
const [extraTs, extraRs] = await compare("list extra watcher results", `/api/jira/results?watcherId=${wid2}`, "GET", undefined, { expectStatus: 200, normalize: normBody });
const byKey = (list, key) => list.find((x) => x.issueKey === key).id;
const rid3 = byKey(extraTs.body.data, "PROJ-201");
const rid4 = byKey(extraTs.body.data, "PROJ-202");
const rid5 = byKey(extraTs.body.data, "PROJ-203");
const rid6 = byKey(extraTs.body.data, "PROJ-204");
const rid7 = byKey(extraTs.body.data, "PROJ-205");
assert.equal(rid3, byKey(extraRs.body.data, "PROJ-201"));
assert.equal(rid4, byKey(extraRs.body.data, "PROJ-202"));
assert.equal(rid5, byKey(extraRs.body.data, "PROJ-203"));
assert.equal(rid6, byKey(extraRs.body.data, "PROJ-204"));
assert.equal(rid7, byKey(extraRs.body.data, "PROJ-205"));

// 5a. Configured default_provider = "codex" creates a new Codex chat using the managed Codex account!
await compare("debug rid4 on configured codex provider", `/api/jira/results/${rid4}/debug`, "POST", { prompt: "Inspect PROJ-202 via Codex" }, { expectStatus: 200 });
const [codexDoneTs, codexDoneRs] = await Promise.all([waitStatus("ts", rid4, "done"), waitStatus("rs", rid4, "done")]);
check(
  "new debug session uses configured codex provider + managed Codex account TS==Rust",
  codexDoneTs.status === "done"
    && codexDoneRs.status === "done"
    && !!codexDoneTs.sessionId
    && !!codexDoneRs.sessionId
    && codexDoneTs.aiSummary === "codex-debug:managed-codex"
    && codexDoneRs.aiSummary === "codex-debug:managed-codex",
  { ts: normTs(codexDoneTs), rs: normTs(codexDoneRs) },
);
const [codexHistTs, codexHistRs] = await Promise.all([
  call("ts", `/api/project/jirademo/chat/sessions/${codexDoneTs.sessionId}/messages?providerId=codex`, "GET"),
  call("rs", `/api/project/jirademo/chat/sessions/${codexDoneRs.sessionId}/messages?providerId=codex`, "GET"),
]);
check(
  "opened Codex debug session history matches TS==Rust",
  codexHistTs.status === 200
    && codexHistRs.status === 200
    && JSON.stringify(simplMsgs(codexHistTs)) === JSON.stringify(simplMsgs(codexHistRs))
    && simplMsgs(codexHistRs).some((m) => m.role === "user" && m.content.includes("Inspect PROJ-202 via Codex"))
    && simplMsgs(codexHistRs).some((m) => m.role === "assistant" && m.content === "codex-debug:managed-codex"),
  { ts: simplMsgs(codexHistTs), rs: simplMsgs(codexHistRs) },
);

// 5b. Codex session cancelled before completion, default_provider switched back to "claude", then resumed -> MUST resume on Codex!
writeFileSync("/scratch/codex-pause-start", "1");
try {
  await compare("debug rid5 on codex (paused before thread migration)", `/api/jira/results/${rid5}/debug`, "POST", { prompt: "Pause PROJ-203" }, { expectStatus: 200 });
  for (const side of ["ts", "rs"]) {
    for (let i = 0; i < 60; i++) {
      const r = await call(side, `/api/jira/results/${rid5}`, "GET");
      if (r.body?.data?.status === "running" && r.body?.data?.sessionId) break;
      await Bun.sleep(25);
    }
  }
  for (let i = 0; i < 80; i++) {
    if (existsSync("/scratch/codex-start-paused")) {
      const lines = readFileSync("/scratch/codex-start-paused", "utf8").trim().split("\n").filter(Boolean);
      if (lines.length >= 2) break;
    }
    await Bun.sleep(25);
  }
  await compare("cancel paused codex debug session", `/api/jira/results/${rid5}/cancel`, "POST", {}, { expectStatus: 200 });
  // Release paused thread/start with an abort error so the cancelled turn settles immediately without migrating draftId.
  writeFileSync("/scratch/codex-abort-start", "1");
} finally {
  if (existsSync("/scratch/codex-pause-start")) rmSync("/scratch/codex-pause-start", { force: true });
  if (existsSync("/scratch/codex-start-paused")) rmSync("/scratch/codex-start-paused", { force: true });
}
await Promise.all([waitStatus("ts", rid5, "failed"), waitStatus("rs", rid5, "failed")]);
for (const side of ["ts", "rs"]) {
  for (let i = 0; i < 60; i++) {
    const r = await call(side, `/api/jira/results/${rid5}/cancel`, "POST", {});
    if (r.status === 404) break;
    await Bun.sleep(50);
  }
}
if (existsSync("/scratch/codex-abort-start")) rmSync("/scratch/codex-abort-start", { force: true });
for (const side of ["ts", "rs"]) {
  const r = await call(side, "/api/settings/ai", "PUT", { default_provider: "claude" });
  assert.equal(r.status, 200);
}
await compare("resume failed Codex debug session while default is claude", `/api/jira/results/${rid5}/resume`, "POST", { prompt: "Finish PROJ-203 on Codex" }, { expectStatus: 200 });
const [codexResTs, codexResRs] = await Promise.all([waitStatus("ts", rid5, "done"), waitStatus("rs", rid5, "done")]);
check(
  "resumed Codex debug session stays on Codex with managed account TS==Rust",
  codexResTs.status === "done"
    && codexResRs.status === "done"
    && codexResTs.aiSummary === "codex-debug:managed-codex"
    && codexResRs.aiSummary === "codex-debug:managed-codex",
  { ts: normTs(codexResTs), rs: normTs(codexResRs) },
);

// 5c. Configured non-Claude/Codex provider ("cursor") for a new debug chat, persisted provider & history,
// and resume on Cursor after switching default_provider back to "claude"!
for (const side of ["ts", "rs"]) {
  const r = await call(side, "/api/settings/ai", "PUT", {
    default_provider: "cursor",
    providers: { cursor: { type: "cli", cli_command: "cursor-agent", permission_mode: "bypassPermissions" } },
  });
  assert.equal(r.status, 200, `${side} set default_provider=cursor failed: ${JSON.stringify(r)}`);
}
await compare("debug rid6 on configured cursor provider", `/api/jira/results/${rid6}/debug`, "POST", { prompt: "Inspect PROJ-204 via Cursor" }, { expectStatus: 200 });
const [curDoneTs, curDoneRs] = await Promise.all([waitStatus("ts", rid6, "done"), waitStatus("rs", rid6, "done")]);
check(
  "new debug session uses configured cursor provider TS==Rust",
  curDoneTs.status === "done"
    && curDoneRs.status === "done"
    && !!curDoneTs.sessionId
    && !!curDoneRs.sessionId
    && curDoneTs.aiSummary === "cursor-debug:resume=false:force=true:Inspect PROJ-204 via Cursor"
    && curDoneRs.aiSummary === "cursor-debug:resume=false:force=true:Inspect PROJ-204 via Cursor",
  { ts: normTs(curDoneTs), rs: normTs(curDoneRs) },
);
const [curListTs, curListRs] = await Promise.all([
  call("ts", "/api/project/jirademo/chat/sessions?providerId=cursor", "GET"),
  call("rs", "/api/project/jirademo/chat/sessions?providerId=cursor", "GET"),
]);
check(
  "cursor debug session persisted under providerId=cursor TS==Rust",
  curListTs.status === 200
    && curListRs.status === 200
    && (curListTs.body?.data?.sessions ?? []).some((s) => s.id === curDoneTs.sessionId && s.providerId === "cursor")
    && (curListRs.body?.data?.sessions ?? []).some((s) => s.id === curDoneRs.sessionId && s.providerId === "cursor"),
  { ts: curListTs.body?.data?.sessions, rs: curListRs.body?.data?.sessions },
);
const [curHistTs, curHistRs] = await Promise.all([
  call("ts", `/api/project/jirademo/chat/sessions/${curDoneTs.sessionId}/messages?providerId=cursor`, "GET"),
  call("rs", `/api/project/jirademo/chat/sessions/${curDoneRs.sessionId}/messages?providerId=cursor`, "GET"),
]);
check(
  "opened Cursor debug session history matches TS==Rust",
  curHistTs.status === 200
    && curHistRs.status === 200
    && JSON.stringify(simplMsgs(curHistTs)) === JSON.stringify(simplMsgs(curHistRs))
    && simplMsgs(curHistRs).some((m) => m.role === "user" && m.content.includes("Inspect PROJ-204 via Cursor"))
    && simplMsgs(curHistRs).some((m) => m.role === "assistant" && m.content === "cursor-debug:resume=false:force=true:Inspect PROJ-204 via Cursor"),
  { ts: simplMsgs(curHistTs), rs: simplMsgs(curHistRs) },
);

// Cancel a paused Cursor debug session on rid7, switch default_provider back to "claude", then resume -> MUST stay on Cursor!
writeFileSync("/scratch/cursor-pause-init", "1");
try {
  await compare("debug rid7 on cursor (paused before init)", `/api/jira/results/${rid7}/debug`, "POST", { prompt: "Pause PROJ-205" }, { expectStatus: 200 });
  for (const side of ["ts", "rs"]) {
    for (let i = 0; i < 60; i++) {
      const r = await call(side, `/api/jira/results/${rid7}`, "GET");
      if (r.body?.data?.status === "running" && r.body?.data?.sessionId) break;
      await Bun.sleep(25);
    }
  }
  for (let i = 0; i < 80; i++) {
    if (existsSync("/scratch/cursor-init-paused")) {
      const lines = readFileSync("/scratch/cursor-init-paused", "utf8").trim().split("\n").filter(Boolean);
      if (lines.length >= 2) break;
    }
    await Bun.sleep(25);
  }
  await compare("cancel paused cursor debug session", `/api/jira/results/${rid7}/cancel`, "POST", {}, { expectStatus: 200 });
  writeFileSync("/scratch/cursor-abort-init", "1");
} finally {
  if (existsSync("/scratch/cursor-pause-init")) rmSync("/scratch/cursor-pause-init", { force: true });
  if (existsSync("/scratch/cursor-init-paused")) rmSync("/scratch/cursor-init-paused", { force: true });
}
await Promise.all([waitStatus("ts", rid7, "failed"), waitStatus("rs", rid7, "failed")]);
for (const side of ["ts", "rs"]) {
  for (let i = 0; i < 60; i++) {
    const r = await call(side, `/api/jira/results/${rid7}/cancel`, "POST", {});
    if (r.status === 404) break;
    await Bun.sleep(50);
  }
}
if (existsSync("/scratch/cursor-abort-init")) rmSync("/scratch/cursor-abort-init", { force: true });
for (const side of ["ts", "rs"]) {
  const r = await call(side, "/api/settings/ai", "PUT", { default_provider: "claude" });
  assert.equal(r.status, 200);
}
await compare("resume failed Cursor debug session while default is claude", `/api/jira/results/${rid7}/resume`, "POST", { prompt: "Finish PROJ-205 on Cursor" }, { expectStatus: 200 });
const [curResTs, curResRs] = await Promise.all([waitStatus("ts", rid7, "done"), waitStatus("rs", rid7, "done")]);
check(
  "resumed Cursor debug session stays on Cursor after default switches to claude TS==Rust",
  curResTs.status === "done"
    && curResRs.status === "done"
    && /^cursor-debug:resume=(true|false):force=true:Finish PROJ-205 on Cursor$/.test(curResTs.aiSummary)
    && /^cursor-debug:resume=(true|false):force=true:Finish PROJ-205 on Cursor$/.test(curResRs.aiSummary),
  { ts: normTs(curResTs), rs: normTs(curResRs) },
);
const [curList2Ts, curList2Rs] = await Promise.all([
  call("ts", "/api/project/jirademo/chat/sessions?providerId=cursor", "GET"),
  call("rs", "/api/project/jirademo/chat/sessions?providerId=cursor", "GET"),
]);
check(
  "resumed Cursor debug session persisted under providerId=cursor TS==Rust",
  curList2Ts.status === 200
    && curList2Rs.status === 200
    && (curList2Ts.body?.data?.sessions ?? []).some((s) => s.id === curResTs.sessionId && s.providerId === "cursor")
    && (curList2Rs.body?.data?.sessions ?? []).some((s) => s.id === curResRs.sessionId && s.providerId === "cursor"),
  { ts: curList2Ts.body?.data?.sessions, rs: curList2Rs.body?.data?.sessions },
);

// 5d. All managed Claude accounts disabled -> neither side runs ambient Claude; both settle identically with no transcript!
for (const side of ["ts", "rs"]) {
  const r = await call(side, `/api/accounts/${claudeAcctIds[side]}`, "PATCH", { status: "disabled" });
  assert.equal(r.status, 200, `${side} disable claude account failed: ${JSON.stringify(r)}`);
}
await compare("debug rid3 when all managed Claude accounts disabled", `/api/jira/results/${rid3}/debug`, "POST", { prompt: "Inspect PROJ-201 unavailable" }, { expectStatus: 200 });
const [unavailTs, unavailRs] = await Promise.all([waitStatus("ts", rid3, "done"), waitStatus("rs", rid3, "done")]);
const [unavailHistTs, unavailHistRs] = await Promise.all([
  call("ts", `/api/project/jirademo/chat/sessions/${unavailTs.sessionId}/messages`, "GET"),
  call("rs", `/api/project/jirademo/chat/sessions/${unavailRs.sessionId}/messages`, "GET"),
]);
check(
  "all-managed-accounts-unavailable matches TS==Rust without spawning ambient Claude",
  unavailTs.status === "done"
    && unavailRs.status === "done"
    && unavailTs.aiSummary === "Debug session completed (no text output)"
    && unavailRs.aiSummary === "Debug session completed (no text output)"
    && simplMsgs(unavailHistTs).length === 0
    && simplMsgs(unavailHistRs).length === 0,
  { ts: normTs(unavailTs), rs: normTs(unavailRs), histTs: simplMsgs(unavailHistTs), histRs: simplMsgs(unavailHistRs) },
);
await compare("delete extra watcher", `/api/jira/watchers/${wid2}`, "DELETE", undefined, { expectStatus: 200 });

// 6. Search, Ticket proxy & Metadata (routes 25-32)
await compare("search missing q", `/api/jira/search/${cid}`, "GET", undefined, { expectStatus: 400 });
await compare("search missing config", "/api/jira/search/9999?q=login", "GET", undefined, { expectStatus: 404 });
await compare("search text", `/api/jira/search/${cid}?q=login`, "GET", undefined, { expectStatus: 200 });

await compare("get ticket invalid key", `/api/jira/ticket/${cid}/bad`, "GET", undefined, { expectStatus: 400 });
await compare("get ticket missing config", "/api/jira/ticket/9999/PROJ-101", "GET", undefined, { expectStatus: 404 });
await compare("get ticket upstream 404 -> 502", `/api/jira/ticket/${cid}/PROJ-404`, "GET", undefined, { expectStatus: 502 });
await compare("get ticket ok", `/api/jira/ticket/${cid}/PROJ-101`, "GET", undefined, { expectStatus: 200 });

await compare("put ticket invalid key", `/api/jira/ticket/${cid}/bad`, "PUT", { fields: { summary: "x" } }, { expectStatus: 400 });
await compare("put ticket ok", `/api/jira/ticket/${cid}/PROJ-101`, "PUT", { fields: { summary: "Updated" } }, { expectStatus: 200 });

await compare("get transitions invalid key", `/api/jira/ticket/${cid}/bad/transitions`, "GET", undefined, { expectStatus: 400 });
await compare("get transitions ok", `/api/jira/ticket/${cid}/PROJ-101/transitions`, "GET", undefined, { expectStatus: 200 });

await compare("post transition invalid key", `/api/jira/ticket/${cid}/bad/transition`, "POST", { transitionId: "21" }, { expectStatus: 400 });
await compare("post transition missing id", `/api/jira/ticket/${cid}/PROJ-101/transition`, "POST", {}, { expectStatus: 400 });
await compare("post transition upstream 400 -> 502", `/api/jira/ticket/${cid}/PROJ-101/transition`, "POST", { transitionId: "999" }, { expectStatus: 502 });
await compare("post transition ok", `/api/jira/ticket/${cid}/PROJ-101/transition`, "POST", { transitionId: "21" }, { expectStatus: 200 });

await compare("metadata projects missing config", "/api/jira/metadata/9999/projects", "GET", undefined, { expectStatus: 404 });
await compare("metadata projects ok", `/api/jira/metadata/${cid}/projects`, "GET", undefined, { expectStatus: 200 });
await compare("metadata assignees ok (filters atlassian only)", `/api/jira/metadata/${cid}/assignees`, "GET", undefined, { expectStatus: 200 });
await compare("metadata issuetype ok", `/api/jira/metadata/${cid}/issuetype`, "GET", undefined, { expectStatus: 200 });
await compare("metadata priority ok", `/api/jira/metadata/${cid}/priority`, "GET", undefined, { expectStatus: 200 });
await compare("metadata status ok", `/api/jira/metadata/${cid}/status`, "GET", undefined, { expectStatus: 200 });
await compare("metadata invalid field -> 400", `/api/jira/metadata/${cid}/invalid`, "GET", undefined, { expectStatus: 400 });

// 7. Token encryption & redaction checks
for (const [side, file] of [["ts", "ppm.db"], ["rs", "ppm-rs.db"]]) {
  const db = new Database(join(HOMES[side], file), { readonly: true });
  const rows = db.query("SELECT api_token_encrypted FROM jira_config").all();
  db.close();
  check(
    `${side} jira_config stores encrypted token (no plaintext)`,
    rows.length === 1 && rows[0].api_token_encrypted.length > 0 && ![TOK_1, TOK_2, TOK_3].some((t) => rows[0].api_token_encrypted.includes(t)),
    side,
  );
  const logText = readFileSync(side === "ts" ? "/scratch/reference.log" : "/scratch/rust.log", "utf8");
  check(`${side} log contains no Jira API token`, ![TOK_1, TOK_2, TOK_3].some((t) => logText.includes(t)), side);
}

// 8. Delete watcher & delete config + cascade
await compare("delete watcher", `/api/jira/watchers/${wid}`, "DELETE", undefined, { expectStatus: 200 });
await compare("delete watcher again -> 404", `/api/jira/watchers/${wid}`, "DELETE", undefined, { expectStatus: 404 });
await compare("delete config", `/api/jira/config/${pid}`, "DELETE", undefined, { expectStatus: 200 });
await compare("delete config again -> 404", `/api/jira/config/${pid}`, "DELETE", undefined, { expectStatus: 404 });

// 9. Re-create config + watcher, then delete project -> cascades Jira config & watchers!
await compare(
  "recreate config for project-delete cascade check",
  `/api/jira/config/${pid}`,
  "PUT",
  { baseUrl: SITE_1, email: EMAIL_ALT, token: TOK_3 },
  { expectStatus: 200, normalize: normBody },
);
await compare("delete project cascades jira config", "/api/projects/jirademo", "DELETE", undefined, { expectStatus: 200 });
await compare("jira configs empty after project delete", "/api/jira/config", "GET", undefined, { expectStatus: 200 });

events.close();
finish("p10-jira");
