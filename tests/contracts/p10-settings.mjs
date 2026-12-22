// Paired contract fixture for P10 Settings (all 52 /api/settings/* routes + /api/info device_name +
// /api/accounts/settings malformed-body & numeric parsing + Assistant settings catalog reconciliation).
import assert from "node:assert/strict";
import { Database } from "bun:sqlite";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { call, check, compare, finish, HOMES, maskPaths, PORTS, tokens } from "./basic-lib.mjs";

// Ensure isolated scratch homes
assert(HOMES.ts?.startsWith("/scratch/") && HOMES.rs?.startsWith("/scratch/"), "must run inside bwrap /scratch");

const projDirs = { ts: "/scratch/settings-demo-ts", rs: "/scratch/settings-demo-rs" };
maskPaths(projDirs.ts, projDirs.rs);
maskPaths(HOMES.ts, HOMES.rs);

if (!process.env.RESTARTED) {
// Register a project "demo" on both sides (needed for voice.learned.demo, voice.learning.demo, design?project=demo)
for (const side of ["ts", "rs"]) {
  const dir = projDirs[side];
  mkdirSync(dir, { recursive: true });
  const r = await call(side, "/api/projects", "POST", { name: "demo", path: dir });
  assert.equal(r.status, 201, `${side} create demo project: ${JSON.stringify(r)}`);
}

// ---- 1. Auth gate across settings routes ----
for (const [method, path] of [
  ["GET", "/api/settings/storage"],
  ["GET", "/api/settings/ai"],
  ["GET", "/api/settings/design"],
  ["GET", "/api/settings/ui-prefs"],
  ["PUT", "/api/settings/device-name"],
  ["GET", "/api/settings/proxy"],
  ["GET", "/api/settings/theme"],
  ["GET", "/api/settings/themes"],
  ["GET", "/api/settings/keybindings"],
  ["GET", "/api/settings/files"],
  ["GET", "/api/settings/query-audit"],
  ["GET", "/api/settings/telegram"],
  ["GET", "/api/settings/clawbot"],
  ["GET", "/api/settings/mcp"],
  ["GET", "/api/settings/approval-rules"],
  ["PUT", "/api/settings/config-key"],
  ["PUT", "/api/settings/session-trace"],
]) {
  await compare(`unauth ${method} ${path} -> 401`, path, method, method === "GET" ? undefined : {}, { login: false, expectStatus: 401 });
}

// ---- 2. PUT /api/settings/device-name + GET /api/info round-trip ----
// The reference is the TS build the suite pins (0.27.0-beta.2 for 76b70b9d1); the Rust build reports its own version constant,
// so the version is the one field of /api/info that is not compared.
const normInfo = (r) => {
  const b = structuredClone(r.body);
  if (b?.data && typeof b.data.version === "string") b.data.version = "<version>";
  return { ...r, body: b };
};
await compare("GET /api/info initial device_name is null", "/api/info", "GET", undefined, { login: false, expectStatus: 200, normalize: normInfo });
await compare("PUT /api/settings/device-name non-string -> 400", "/api/settings/device-name", "PUT", { device_name: 123 }, { expectStatus: 400 });
await compare("PUT /api/settings/device-name >100 chars -> 400", "/api/settings/device-name", "PUT", { device_name: "a".repeat(101) }, { expectStatus: 400 });
await compare("PUT /api/settings/device-name trims and saves", "/api/settings/device-name", "PUT", { device_name: "  Workstation 9950X  " }, { expectStatus: 200 });
await compare("GET /api/info reflects saved device_name", "/api/info", "GET", undefined, { login: false, expectStatus: 200, normalize: normInfo });
await compare("PUT /api/settings/device-name empty clears", "/api/settings/device-name", "PUT", { device_name: "   " }, { expectStatus: 200 });
await compare("GET /api/info returns null after clearing device_name", "/api/info", "GET", undefined, { login: false, expectStatus: 200, normalize: normInfo });

// ---- 3. GET/PUT /api/settings/ui-prefs validators, recentOpen merge & feature-intro settle ----
await compare("GET /api/settings/ui-prefs initially empty", "/api/settings/ui-prefs", "GET", undefined, { expectStatus: 200 });
await compare(
  "PUT /api/settings/ui-prefs valid prefs + ignored unknown key",
  "/api/settings/ui-prefs",
  "PUT",
  {
    wordWrap: true,
    gutterChanges: true,
    sidebarWidth: 320,
    gitStatusViewMode: "tree",
    chatHistoryViewMode: "flat",
    editorTabStyle: "pill",
    explorerSkin: "macos",
    projectSortMode: "priority",
    mcpSignInDismissed: ["srv-a"],
    sidebarTabOrder: ["files", "git"],
    dbExplorer: {
      opened: [1],
      expandedConns: [1],
      collapsedFolders: ["Prod"],
      emptyFolders: ["Staging"],
      openGroups: ["table", "view"],
      expandedObjects: ["1/main|public.users"],
    },
    dbLookupDescriptions: { "1/main|public.users": "email" },
    unlinkedSessions: { "s-1": { "s-2": 1700000000000 } },
    recentOpen: { alpha: 1000, beta: 2000 },
    unknownKeyIgnored: "drop-me",
  },
  { expectStatus: 200 },
);
await compare(
  "PUT /api/settings/ui-prefs recentOpen keeps newer timestamp per project",
  "/api/settings/ui-prefs",
  "PUT",
  { recentOpen: { alpha: 500, beta: 3000, gamma: 1500 } },
  { expectStatus: 200 },
);
for (const [label, patch] of [
  ["wordWrap non-boolean", { wordWrap: "yes" }],
  ["sidebarWidth too narrow", { sidebarWidth: 150 }],
  ["sidebarWidth too wide", { sidebarWidth: 700 }],
  ["gitStatusViewMode invalid", { gitStatusViewMode: "grid" }],
  ["editorTabStyle invalid", { editorTabStyle: "square" }],
  ["explorerSkin invalid", { explorerSkin: "linux" }],
  ["projectSortMode invalid", { projectSortMode: "size" }],
  ["dbExplorer bad kind", { dbExplorer: { opened: [], expandedConns: [], collapsedFolders: [], emptyFolders: [], openGroups: ["bogus"], expandedObjects: [] } }],
  ["dbExplorer non-positive id", { dbExplorer: { opened: [0], expandedConns: [], collapsedFolders: [], emptyFolders: [], openGroups: ["table"], expandedObjects: [] } }],
  ["dbLookupDescriptions empty key", { dbLookupDescriptions: { "": "name" } }],
  ["unlinkedSessions non-number ts", { unlinkedSessions: { "s-1": { "s-2": "bad" } } }],
  ["recentOpen non-number", { recentOpen: { alpha: "now" } }],
]) {
  await compare(`PUT /api/settings/ui-prefs invalid ${label} -> 400`, "/api/settings/ui-prefs", "PUT", patch, { expectStatus: 400 });
}
{
  const [a, b] = await Promise.all([
    call("ts", "/api/settings/ui-prefs", "PUT", { raw: "{bad", type: "application/json" }),
    call("rs", "/api/settings/ui-prefs", "PUT", { raw: "{bad", type: "application/json" }),
  ]);
  check("PUT /api/settings/ui-prefs malformed JSON -> 400 on both", a.status === 400 && b.status === 400 && a.body?.ok === false && b.body?.ok === false, { ts: a, rs: b });
}
await compare("GET /api/settings/ui-prefs persisted cleanly", "/api/settings/ui-prefs", "GET", undefined, { expectStatus: 200 });

// ---- 4. GET /api/settings/storage & PUT /api/settings/session-trace (oldestTs + cleanup) ----
const normStorage = (r) => {
  const b = structuredClone(r.body);
  if (b?.data?.appDb) {
    b.data.appDb.path = b.data.appDb.path.replace(/ppm(-rs)?\.db$/, "APP.db");
    b.data.appDb.sizeBytes = b.data.appDb.sizeBytes > 0 ? "POS" : 0;
  }
  if (b?.data?.backups) {
    b.data.backups.dbStem = b.data.backups.dbStem === "ppm" || b.data.backups.dbStem === "ppm-rs" ? "STEM" : b.data.backups.dbStem;
    if (b.data.backups.newest) {
      b.data.backups.newest.name = b.data.backups.newest.name.replace(/^ppm(-rs)?-/, "STEM-");
      b.data.backups.newest.mtimeMs = typeof b.data.backups.newest.mtimeMs === "number" && b.data.backups.newest.mtimeMs > 0 ? "MTIME" : b.data.backups.newest.mtimeMs;
    }
  }
  if (b?.data?.sessionTrace) {
    b.data.sessionTrace.sizeBytes = b.data.sessionTrace.sizeBytes > 0 ? "POS" : 0;
  }
  return { ...r, body: b };
};
const normStoragePre = (r) => {
  const out = normStorage(r);
  if (out.body?.data?.sessionTrace) {
    out.body.data.sessionTrace.sizeBytes = "NUM";
  }
  return out;
};
const normTraceOnly = (r) => {
  const b = structuredClone(r.body);
  if (b?.data) {
    b.data.sizeBytes = b.data.sizeBytes > 0 ? "POS" : 0;
    if (typeof b.data.oldestTs === "number") {
      b.data.oldestTs = Math.abs(b.data.oldestTs - recentTs) < 5000 ? "RECENT_TS" : b.data.oldestTs;
    }
  }
  return { ...r, body: b };
};

await compare("GET /api/settings/storage before trace ingest", "/api/settings/storage", "GET", undefined, {
  expectStatus: 200,
  normalize: normStoragePre,
});
check(
  "Rust GET /api/settings/storage did not eagerly create session-trace.db",
  !existsSync(join(HOMES.rs, "session-trace.db")),
  { rsExists: existsSync(join(HOMES.rs, "session-trace.db")) },
);

// Seed synthetic backups on both sides using each server's own dbStem ("ppm" vs "ppm-rs")
for (const [side, stem] of [["ts", "ppm"], ["rs", "ppm-rs"]]) {
  const bdir = join(HOMES[side], "backups");
  mkdirSync(bdir, { recursive: true });
  writeFileSync(join(bdir, `${stem}-20261201T100000Z-hourly.db`), "a".repeat(120));
  await Bun.sleep(15);
  writeFileSync(join(bdir, `${stem}-20261201T110000Z-manual.db`), "b".repeat(240));
  writeFileSync(join(bdir, "otherdb-20261201T120000Z-start.db"), "c".repeat(300));
  writeFileSync(join(bdir, `${stem}-20261201T120000Z-manual.db.partial`), "ignored");
}
await compare("GET /api/settings/storage counts own backups, newest, and others", "/api/settings/storage", "GET", undefined, {
  expectStatus: 200,
  normalize: normStoragePre,
});

// Seed trace events (one old 10d ago, one recent 1h ago) via POST /api/trace + direct old row
const nowMs = Date.now();
const recentTs = nowMs - 60 * 60 * 1000;
const oldTs = nowMs - 10 * 24 * 60 * 60 * 1000;
await compare(
  "POST /api/trace creates session-trace.db with recent event",
  "/api/trace",
  "POST",
  {
    deviceId: "11111111-aaaa-4bbb-8ccc-000000000001",
    sentAt: nowMs,
    entries: [{ ts: recentTs, type: "console_log", payload: { msg: "fresh" } }],
  },
  { expectStatus: 200 },
);
for (const side of ["ts", "rs"]) {
  const tdb = new Database(join(HOMES[side], "session-trace.db"));
  tdb.run(
    "INSERT INTO session_events(trace_id,seq,turn_id,ts,source,origin,provider_id,ref_id,type,payload_json) VALUES('old-trace',1,NULL,?,'browser','web',NULL,NULL,'console_log','{}')",
    [oldTs],
  );
  tdb.close();
}
await compare("GET /api/settings/storage reports real oldestTs and nonzero trace sizeBytes", "/api/settings/storage", "GET", undefined, {
  expectStatus: 200,
  normalize: normStorage,
});
await compare("PUT /api/settings/session-trace invalid retention_days -> 400", "/api/settings/session-trace", "PUT", { retention_days: 0 }, { expectStatus: 400 });
await compare("PUT /api/settings/session-trace invalid max_size_mb -> 400", "/api/settings/session-trace", "PUT", { max_size_mb: 10 }, { expectStatus: 400 });
await compare("PUT /api/settings/session-trace non-object -> 400", "/api/settings/session-trace", "PUT", [1, 2], { expectStatus: 400 });
await compare(
  "PUT /api/settings/session-trace lowering retention_days=2 prunes 10d row and updates oldestTs",
  "/api/settings/session-trace",
  "PUT",
  { retention_days: 2, max_size_mb: 100 },
  { expectStatus: 200, normalize: normTraceOnly },
);
{
  const [stTs, stRs] = await Promise.all([call("ts", "/api/settings/storage"), call("rs", "/api/settings/storage")]);
  check(
    "session-trace oldestTs advanced to fresh event on both servers after retention prune",
    Math.abs((stTs.body?.data?.sessionTrace?.oldestTs ?? 0) - recentTs) < 5000
      && Math.abs((stRs.body?.data?.sessionTrace?.oldestTs ?? 0) - recentTs) < 5000,
    { ts: stTs.body?.data?.sessionTrace, rs: stRs.body?.data?.sessionTrace, expected: recentTs },
  );
}

// ---- 5. GET/PUT /api/settings/ai + ai.ppm_tools.* + /api/settings/ai/providers/* ----
await compare("GET /api/settings/ai initial", "/api/settings/ai", "GET", undefined, { expectStatus: 200 });
await compare(
  "PUT /api/settings/ai ppm_tools valid toggle + feature-intro sibling write",
  "/api/settings/ai",
  "PUT",
  {
    ppm_tools: { open_file: true, memory_search: true, db_query: false },
    leftover_processes_idle_minutes: 30,
    idle_cli_release_minutes: 120,
    memory_warn_free_gb: 4.5,
    memory_block_free_gb: 2,
    session_collab: { askBeforeCreate: false, maxDepth: 99 },
  },
  { expectStatus: 200 },
);
await compare("PUT /api/settings/ai invalid ppm_tools name -> 400", "/api/settings/ai", "PUT", { ppm_tools: { not_a_real_tool: true } }, { expectStatus: 400 });
await compare("PUT /api/settings/ai invalid ppm_tools non-bool -> 400", "/api/settings/ai", "PUT", { ppm_tools: { db_query: "yes" } }, { expectStatus: 400 });
await compare("PUT /api/settings/ai invalid memory_warn_free_gb -> 400", "/api/settings/ai", "PUT", { memory_warn_free_gb: 1.3 }, { expectStatus: 400 });
await compare("PUT /api/settings/ai invalid leftover_processes_idle_minutes -> 400", "/api/settings/ai", "PUT", { leftover_processes_idle_minutes: 9999 }, { expectStatus: 400 });
await compare(
  "PUT /api/settings/ai masks api_key and strips api_key_env",
  "/api/settings/ai",
  "PUT",
  { providers: { claude: { api_key: "sk-ant-synthetic-9999" } } },
  { expectStatus: 200 },
);
await compare("GET /api/settings/ai shows masked api_key", "/api/settings/ai", "GET", undefined, { expectStatus: 200 });
await compare(
  "PUT /api/settings/ai preserves masked api_key when •••• sent back",
  "/api/settings/ai",
  "PUT",
  { providers: { claude: { api_key: "••••9999" } } },
  { expectStatus: 200 },
);
const normProbe = (r) => {
  const b = structuredClone(r.body);
  const items = Array.isArray(b?.data) ? b.data : b?.data ? [b.data] : [];
  for (const it of items) {
    if (it.lastProbeAt) it.lastProbeAt = "TS";
    if (it.nextProbeAt) it.nextProbeAt = "TS";
    if (typeof it.reason === "string" && it.reason.length > 0) it.reason = "REASON";
  }
  return { ...r, body: b };
};
await compare("GET /api/settings/ai/providers/status", "/api/settings/ai/providers/status", "GET", undefined, { expectStatus: 200, normalize: normProbe });
await compare("POST /api/settings/ai/providers/codex/probe", "/api/settings/ai/providers/codex/probe", "POST", {}, { expectStatus: 200, normalize: normProbe });
await compare("POST /api/settings/ai/providers/unknown/probe -> 400", "/api/settings/ai/providers/unknown/probe", "POST", {}, { expectStatus: 400 });
// ppm-rs lists the Claude models by family (ppm/242), TS in its table's order: the same rows either way.
const byModel = (r) => (Array.isArray(r.body?.data) ? { ...r, body: { ...r.body, data: [...r.body.data].sort((a, b) => String(a.value).localeCompare(String(b.value))) } } : r);
await compare("GET /api/settings/ai/providers/claude/models", "/api/settings/ai/providers/claude/models", "GET", undefined, { expectStatus: 200, normalize: byModel });
await compare("GET /api/settings/ai/providers/unknown/models -> 404", "/api/settings/ai/providers/unknown/models", "GET", undefined, { expectStatus: 404 });
await compare("GET /api/settings/ai/providers/claude/effort-status", "/api/settings/ai/providers/claude/effort-status", "GET", undefined, { expectStatus: 200 });
await compare("GET /api/settings/ai/providers/antigravity/account", "/api/settings/ai/providers/antigravity/account", "GET", undefined, { expectStatus: 200 });

// ---- 6. GET/PUT /api/settings/design & POST /api/settings/design/skill ----
await compare("GET /api/settings/design?project=demo", "/api/settings/design?project=demo", "GET", undefined, { expectStatus: 200 });
await compare("PUT /api/settings/design normalizes CRLF", "/api/settings/design", "PUT", { instructions: "  Use clean grid.\r\nKeep high contrast.  " }, { expectStatus: 200 });
await compare("PUT /api/settings/design rejects NUL -> 400", "/api/settings/design", "PUT", { instructions: "bad\u0000text" }, { expectStatus: 400 });
await compare("PUT /api/settings/design rejects >8KB -> 400", "/api/settings/design", "PUT", { instructions: "x".repeat(8193) }, { expectStatus: 400 });
await compare("POST /api/settings/design/skill reaches fake npm registry and enforces SHA-256 gate", "/api/settings/design/skill", "POST", {}, { expectStatus: 500 });

// ---- 7. PUT /api/accounts/settings malformed-body & numeric parsing ----
await compare("PUT /api/accounts/settings malformed JSON -> 500", "/api/accounts/settings", "PUT", { raw: "{bad", type: "application/json" }, { expectStatus: 500 });
await compare("PUT /api/accounts/settings valid JSON without Content-Type -> 200", "/api/accounts/settings", "PUT", { raw: '{"strategy":"fill-first"}' }, { expectStatus: 200 });
await compare("PUT /api/accounts/settings null JSON -> 500", "/api/accounts/settings", "PUT", { raw: "null", type: "application/json" }, { expectStatus: 500 });
await compare("PUT /api/accounts/settings array JSON -> 200 unchanged", "/api/accounts/settings", "PUT", { raw: "[]", type: "application/json" }, { expectStatus: 200 });
await compare("PUT /api/accounts/settings maxRetry=1.0 stores integer 1", "/api/accounts/settings", "PUT", { raw: '{"maxRetry":1.0}', type: "application/json" }, { expectStatus: 200 });
await compare("PUT /api/accounts/settings maxRetry=-0.0 stores integer 0", "/api/accounts/settings", "PUT", { raw: '{"maxRetry":-0.0}', type: "application/json" }, { expectStatus: 200 });
await compare("PUT /api/accounts/settings maxRetry=1.5 -> 400", "/api/accounts/settings", "PUT", { maxRetry: 1.5 }, { expectStatus: 400 });
await compare("PUT /api/accounts/settings maxRetry=-1 -> 400", "/api/accounts/settings", "PUT", { maxRetry: -1 }, { expectStatus: 400 });
await compare("PUT /api/accounts/settings maxRetry='2' -> 400", "/api/accounts/settings", "PUT", { maxRetry: "2" }, { expectStatus: 400 });
await compare("PUT /api/accounts/settings maxRetry=null -> 400", "/api/accounts/settings", "PUT", { maxRetry: null }, { expectStatus: 400 });
await compare("PUT /api/accounts/settings strategy+cooldown valid", "/api/accounts/settings", "PUT", { strategy: "lowest-usage", maxRetry: 3, cooldownEnabled: true }, { expectStatus: 200 });
await compare("GET /api/accounts/settings round-trip", "/api/accounts/settings", "GET", undefined, { expectStatus: 200 });

// ---- 8. Remaining routes of the 52-route inventory ----
await compare("GET /api/settings/theme", "/api/settings/theme", "GET", undefined, { expectStatus: 200 });
await compare("PUT /api/settings/theme valid", "/api/settings/theme", "PUT", { style: "slate", mode: "dark" }, { expectStatus: 200 });
await compare("GET /api/settings/themes", "/api/settings/themes", "GET", undefined, { expectStatus: 200 });
const [impTs, impRs] = await compare(
  "POST /api/settings/themes import valid theme",
  "/api/settings/themes",
  "POST",
  {
    source: "json",
    value: JSON.stringify({
      name: "Synthetic",
      type: "dark",
      colors: { "editor.background": "#111214", "editor.foreground": "#f1f2f4" },
    }),
  },
  {
    expectStatus: 200,
    normalize: (r) => {
      const b = structuredClone(r.body);
      if (Array.isArray(b?.data?.themes)) {
        b.data.themes = b.data.themes.map((t) => ({ ...t, id: "ID", importedAt: "TS" }));
      }
      return { ...r, body: b };
    },
  },
);
const impIdTs = impTs.body?.data?.themes?.[0]?.id;
const impIdRs = impRs.body?.data?.themes?.[0]?.id;
if (impIdTs && impIdRs) {
  const [pTs, pRs] = await Promise.all([
    call("ts", `/api/settings/themes/${impIdTs}`, "PATCH", { name: "Synthetic Renamed" }),
    call("rs", `/api/settings/themes/${impIdRs}`, "PATCH", { name: "Synthetic Renamed" }),
  ]);
  check("PATCH /api/settings/themes/:id renames custom theme", pTs.status === 200 && pRs.status === 200 && pTs.body.data.name === "Synthetic Renamed" && pRs.body.data.name === "Synthetic Renamed", { ts: pTs, rs: pRs });
  const [dTs, dRs] = await Promise.all([
    call("ts", `/api/settings/themes/${impIdTs}`, "DELETE"),
    call("rs", `/api/settings/themes/${impIdRs}`, "DELETE"),
  ]);
  check("DELETE /api/settings/themes/:id removes custom theme", dTs.status === 200 && dRs.status === 200, { ts: dTs, rs: dRs });
}
await compare("GET /api/settings/keybindings", "/api/settings/keybindings", "GET", undefined, { expectStatus: 200 });
await compare("PUT /api/settings/keybindings valid", "/api/settings/keybindings", "PUT", { "editor.save": "Mod-s" }, { expectStatus: 200 });
await compare("GET /api/settings/proxy", "/api/settings/proxy", "GET", undefined, { expectStatus: 200 });
await compare("PUT /api/settings/proxy toggle", "/api/settings/proxy", "PUT", { enabled: true }, { expectStatus: 200 });
await compare("PUT /api/settings/auth/password wrong current password -> 403", "/api/settings/auth/password", "PUT", { currentPassword: "wrong", newPassword: "short" }, { expectStatus: 403 });
await compare("PUT /api/settings/config-key log_level valid", "/api/settings/config-key", "PUT", { key: "log_level", value: "debug" }, { expectStatus: 200 });
await compare("PUT /api/settings/config-key secret refused -> 403", "/api/settings/config-key", "PUT", { key: "auth.token", value: "x" }, { expectStatus: 403 });
await compare("GET /api/settings/files", "/api/settings/files", "GET", undefined, { expectStatus: 200 });
await compare("PATCH /api/settings/files valid", "/api/settings/files", "PATCH", { filesExclude: ["dist/**"] }, { expectStatus: 200 });
await compare("GET /api/settings/query-audit", "/api/settings/query-audit", "GET", undefined, { expectStatus: 200 });
await compare("PUT /api/settings/query-audit valid", "/api/settings/query-audit", "PUT", { retention_days: 14, max_size_mb: 100 }, { expectStatus: 200 });
await compare("DELETE /api/settings/query-audit/logs", "/api/settings/query-audit/logs", "DELETE", undefined, { expectStatus: 200 });
await compare("GET /api/settings/telegram", "/api/settings/telegram", "GET", undefined, { expectStatus: 200 });
await compare("PUT /api/settings/telegram clear", "/api/settings/telegram", "PUT", { bot_token: "", chat_id: "" }, { expectStatus: 200 });
await compare("POST /api/settings/telegram/test without config -> 400", "/api/settings/telegram/test", "POST", {}, { expectStatus: 400 });
await compare("GET /api/settings/clawbot", "/api/settings/clawbot", "GET", undefined, { expectStatus: 200 });
await compare("PUT /api/settings/clawbot debounce_ms", "/api/settings/clawbot", "PUT", { debounce_ms: 1500 }, { expectStatus: 200 });
await compare("GET /api/settings/clawbot/paired", "/api/settings/clawbot/paired", "GET", undefined, { expectStatus: 200 });
await compare("DELETE /api/settings/clawbot/paired/999999", "/api/settings/clawbot/paired/999999", "DELETE", undefined, { expectStatus: 200 });
await compare("GET /api/settings/clawbot/telegram", "/api/settings/clawbot/telegram", "GET", undefined, { expectStatus: 200 });
await compare("PUT /api/settings/clawbot/telegram invalid token -> 400", "/api/settings/clawbot/telegram", "PUT", { bot_token: "bad" }, { expectStatus: 400 });
await compare("POST /api/settings/clawbot/telegram/connect without bot -> 400", "/api/settings/clawbot/telegram/connect", "POST", {}, { expectStatus: 400 });
await compare("DELETE /api/settings/clawbot/telegram/connect", "/api/settings/clawbot/telegram/connect", "DELETE", undefined, { expectStatus: 200 });
await compare("GET /api/settings/approval-rules", "/api/settings/approval-rules", "GET", undefined, { expectStatus: 200 });
await compare("DELETE /api/settings/approval-rules missing body -> 400", "/api/settings/approval-rules", "DELETE", {}, { expectStatus: 400 });
const normMcpRow = (r) => JSON.parse(JSON.stringify(r, (k, v) => (k === "createdAt" || k === "updatedAt" ? "TS" : v)));
await compare("GET /api/settings/mcp", "/api/settings/mcp", "GET", undefined, { expectStatus: 200, normalize: normMcpRow });
await compare("POST /api/settings/mcp add server", "/api/settings/mcp", "POST", { name: "demo-mcp", config: { type: "stdio", command: "echo", args: ["ok"] } }, { expectStatus: 201, normalize: normMcpRow });
await compare("GET /api/settings/mcp/demo-mcp", "/api/settings/mcp/demo-mcp", "GET", undefined, { expectStatus: 200, normalize: normMcpRow });
await compare("PUT /api/settings/mcp/demo-mcp update", "/api/settings/mcp/demo-mcp", "PUT", { type: "stdio", command: "echo", args: ["v2"] }, { expectStatus: 200, normalize: normMcpRow });
await compare("GET /api/settings/mcp/import/preview", "/api/settings/mcp/import/preview", "GET", undefined, { expectStatus: 200 });
await compare("POST /api/settings/mcp/import without ~/.claude.json -> 404", "/api/settings/mcp/import", "POST", {}, { expectStatus: 404 });
await compare("DELETE /api/settings/mcp/demo-mcp", "/api/settings/mcp/demo-mcp", "DELETE", undefined, { expectStatus: 200 });

// ---- 9. Assistant Settings MCP catalog reconciliation (voice.cleanup_enabled, voice.learned/learning, ai.ppm_tools.*, accounts.strategy, design.instructions) ----
// Seed voice learned/candidates/blocked for project "demo" identically in both DBs
const voiceSeed = JSON.stringify({
  enabled: true,
  review_before_send: true,
  transcript_fix: { composer: "hints", telegram: "hints" },
  self_learning: true,
  learn_auto_vocabulary: false,
  learn_from_cleanup: true,
  learn_from_chat: true,
  weekly_summary: true,
  vietnamese_fixes: true,
  words: ["PPM"],
  projects: {
    demo: {
      words: [],
      learned: [
        { word: "Hono", from: "hồ nô", at: "2099-01-01T00:00:00.000Z", source: "edit" },
        { word: "Axum", from: "ác xum", at: "2099-01-01T00:00:00.000Z", source: "edit" },
      ],
      candidates: [
        { from: "clot", to: "Claude", hits: 1, at: "2099-01-01T00:00:00.000Z" },
        { from: "clod", to: "Claude", hits: 1, at: "2099-01-01T00:00:00.000Z" },
      ],
      blocked: [
        { word: "Rust", from: "rớt", at: "2099-01-01T00:00:00.000Z" },
      ],
    },
  },
});
for (const [side, file, tbl] of [["ts", "ppm.db", "config"], ["rs", "ppm-rs.db", "settings"]]) {
  const db = new Database(join(HOMES[side], file));
  db.run(`INSERT INTO ${tbl}(key,value) VALUES('voice_message',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value`, [voiceSeed]);
  db.close();
}

// Clear synthetic claude api_key before restart + MCP turns
await compare("PUT /api/settings/ai clear synthetic api_key", "/api/settings/ai", "PUT", { providers: { claude: { api_key: "" } } }, { expectStatus: 200 });

// Turn on assistant settings_tools + full mode on both sides
await compare(
  "PUT /api/assistant/settings enable settings_tools + full mode",
  "/api/assistant/settings",
  "PUT",
  { settings_tools: true, permission_mode: "full" },
  { expectStatus: 200 },
);

finish("p10-settings-http");
} else {
// ---- 9 (post-restart): Assistant Settings MCP catalog reconciliation ----

function toolText(output) {
  let value = output;
  if (typeof value === "string" && value.startsWith('[{"type":"text"')) {
    try { value = JSON.parse(value); } catch {}
  }
  return Array.isArray(value) ? value.map((b) => b?.text ?? "").join("") : typeof value === "string" ? value : JSON.stringify(value);
}

const normMcp = (v) => JSON.parse(
  JSON.stringify(v)
    .replace(/"(at|undoneAt)":\d+/g, '"$1":"T"')
    .replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g, "UUID"),
);

async function runMcpTurn(side, line, onCard = () => true) {
  const created = await call(side, "/api/project/__assistant__/chat/sessions", "POST", {
    assistant: true,
    providerId: "claude",
    title: "P10 settings MCP",
  });
  assert.equal(created.status, 201, `${side} create assistant session failed: ${JSON.stringify(created)}`);
  const id = created.body.data.id;
  const ws = new WebSocket(`ws://127.0.0.1:${PORTS[side]}/ws/project/__assistant__/chat/${id}?providerId=claude&token=${encodeURIComponent(tokens[side])}`);
  const out = { cards: [], results: [], errors: [], done: null };
  const debug = { seen: [], text: "" };
  let sent = false;
  try {
    await new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        const logFile = side === "ts" ? "/scratch/reference.log" : "/scratch/rust.log";
        const tail = existsSync(logFile) ? readFileSync(logFile, "utf8").split("\n").slice(-25).join("\n") : "";
        reject(new Error(`${side} MCP turn timed out: ${line}; debug=${JSON.stringify(debug)}; log:\n${tail}`));
      }, 30_000);
      ws.onmessage = async (e) => {
        const f = JSON.parse(e.data);
        debug.seen.push(f.type);
        if (f.type === "text" || f.type === "text_delta") debug.text += f.text ?? f.delta ?? f.content ?? "";
        if (f.type === "error") out.errors.push(f.message ?? f.error ?? f);
        if (f.type === "session_state" && !sent) {
          sent = true;
          ws.send(JSON.stringify({
            type: "message",
            content: `ASSISTANT: ${line}`,
            permissionMode: "bypassPermissions",
            clientMessageId: crypto.randomUUID(),
          }));
        }
        if (f.type === "approval_request") {
          out.cards.push({ tool: f.tool, input: f.input, summary: f.summary });
          const approved = await onCard(f);
          ws.send(JSON.stringify({ type: "approval_response", requestId: f.requestId, approved }));
        }
        if (f.type === "tool_result") out.results.push(toolText(f.output));
        if (f.type === "done") {
          out.done = f.resultSubtype ?? null;
          clearTimeout(timer);
          resolve();
        }
      };
      ws.onerror = (err) => { clearTimeout(timer); reject(err); };
    });
  } finally {
    ws.close();
  }
  const normalized = normMcp(out);
  Object.defineProperty(normalized, "_debug", { value: debug, enumerable: false });
  return normalized;
}

async function compareMcp(label, line, onCard = () => true, adjust = (r) => r) {
  const ts = adjust(await runMcpTurn("ts", line, onCard), "ts");
  const rs = adjust(await runMcpTurn("rs", line, onCard), "rs");
  const okMcp = ts.results.length > 0 && rs.results.length > 0 && ts.errors.length === 0 && rs.errors.length === 0
    && JSON.stringify(ts) === JSON.stringify(rs);
  check(
    label,
    okMcp,
    okMcp ? { ts, rs } : { ts: { ...ts, debug: ts._debug }, rs: { ...rs, debug: rs._debug } },
  );
  return [ts, rs];
}

// settings_get on entire "voice" and "tools" areas matches TS==Rust byte-for-byte
await compareMcp("MCP settings_get area=voice TS==Rust", `get ${JSON.stringify({ area: "voice" })}`);
// Tools only ppm-rs has (docs/deviations.md: list_tabs and close_tabs, ppm/64; ppm_logs_search, ppm/85; usage_breakdown; find_references, ppm/245) are left out of the
// area the two sides compare; Rust is checked to list every one of them.
const RUST_ONLY_TOOL_KEYS = ["list_tabs", "close_tabs", "ppm_logs_search", "usage_breakdown", "find_references"].map((t) => "ai.ppm_tools." + t);
await compareMcp("MCP settings_get area=tools TS==Rust", `get ${JSON.stringify({ area: "tools" })}`, undefined, (r, side) => {
  const results = r.results.map((text) => {
    let answer;
    try { answer = JSON.parse(text); } catch { return text; }
    if (!Array.isArray(answer.settings)) return text;
    if (side === "rs") {
      const keys = answer.settings.map((x) => x.key);
      check("ppm-rs lists its own tab tools in area=tools", RUST_ONLY_TOOL_KEYS.every((k) => keys.includes(k)), keys);
    }
    return JSON.stringify({ ...answer, settings: answer.settings.filter((x) => !RUST_ONLY_TOOL_KEYS.includes(x.key)) }, null, 1);
  });
  const out = { ...r, results };
  Object.defineProperty(out, "_debug", { value: r._debug, enumerable: false });
  return out;
});

// settings_get on all reconciled catalog keys (voice.cleanup_enabled, voice.learned/learning, ai.ppm_tools.*, accounts.strategy, design.instructions)
await compareMcp(
  "MCP settings_get reconciled catalog keys TS==Rust",
  `get ${JSON.stringify({
    keys: [
      "voice.cleanup_enabled",
      "voice.learned.demo",
      "voice.learning.demo",
      "ai.ppm_tools.open_file",
      "ai.ppm_tools.db_query",
      "ai.ppm_tools.vault_list",
      "ai.ppm_tools.memory_search",
      "ai.ppm_tools.memory_read",
      "accounts.strategy",
      "design.instructions",
    ],
  })}`,
);

// settings_set voice.cleanup_enabled=true expands to both composer + telegram surfaces without a card in Full mode
const [expTs] = await compareMcp(
  "MCP settings_set voice.cleanup_enabled=true expands to both surfaces TS==Rust",
  `set ${JSON.stringify({ changes: [{ key: "voice.cleanup_enabled", value: true }] })}`,
);
await compare(
  "GET /api/speech/voice-settings reflects expanded haiku on both surfaces",
  "/api/speech/voice-settings?project=demo",
  "GET",
  undefined,
  { expectStatus: 200 },
);

// settings_set conflict: voice.cleanup_enabled + voice.transcript_fix.composer together refused
await compareMcp(
  "MCP settings_set voice.cleanup_enabled + voice.transcript_fix.composer conflict refused TS==Rust",
  `set ${JSON.stringify({
    changes: [
      { key: "voice.transcript_fix.composer", value: "hints" },
      { key: "voice.cleanup_enabled", value: false },
    ],
  })}`,
);

// voice.learning.demo sibling refusal (removing only 1 of 2 candidates teaching Claude)
await compareMcp(
  "MCP settings_set voice.learning.demo sibling refusal TS==Rust",
  `set ${JSON.stringify({ changes: [{ key: "voice.learning.demo", value: ["clod → Claude"] }] })}`,
);

// voice.learned.demo non-restorable addition refusal
await compareMcp(
  "MCP settings_set voice.learned.demo non-restorable addition refusal TS==Rust",
  `set ${JSON.stringify({ changes: [{ key: "voice.learned.demo", value: ["hồ nô → Hono", "ác xum → Axum", "foo → Bar"] }] })}`,
);

// voice.learned.demo valid removal + blocked restore, then undo!
const [vlTs] = await compareMcp(
  "MCP settings_set voice.learned.demo remove Axum + restore Rust TS==Rust",
  `set ${JSON.stringify({ changes: [{ key: "voice.learned.demo", value: ["hồ nô → Hono", "rớt → Rust"] }] })}`,
);
if (vlTs.results[0]) {
  const vlChangeId = JSON.parse(vlTs.results[0]).changes[0].changeId;
  await compareMcp(
    "MCP settings_undo voice.learned.demo restores original list TS==Rust",
    `undo ${vlChangeId}`,
  );
}

// ai.ppm_tools.db_query requires a card even in Full mode, applies on approve, and can be undone
const [ptTs] = await compareMcp(
  "MCP settings_set ai.ppm_tools.db_query=true shows card in Full mode and writes TS==Rust",
  `set ${JSON.stringify({ changes: [{ key: "ai.ppm_tools.db_query", value: true }] })}`,
  () => true,
);
check("ai.ppm_tools.db_query showed 1 approval card even in Full mode", ptTs.cards.length === 1, ptTs);

// accounts.strategy requires a card in Full mode and round-trips through GET /api/accounts/settings
await compareMcp(
  "MCP settings_set accounts.strategy=fill-first shows card and writes TS==Rust",
  `set ${JSON.stringify({ changes: [{ key: "accounts.strategy", value: "fill-first" }] })}`,
  () => true,
);
await compare("GET /api/accounts/settings reflects MCP accounts.strategy write", "/api/accounts/settings", "GET", undefined, { expectStatus: 200 });

finish("p10-settings-mcp");
}
