#!/usr/bin/env bun
// Regression tests for tests/contracts/cutover-compare.mjs and cutover-compare.sh:
// 1. Identical 500s / 401s / invalid 200s NEVER pass as equal across required rows.
// 2. Legitimately empty arrays / valid empty bundles PASS.
// 3. Secret scrubbing & fixed-category error classification NEVER leak JSON passwords,
//    multiline PEM blocks, or arbitrary importer/server stderr on actual CLI output.
// 4. Paginated /chat/sessions comparison exhausts >5000 rows, catches divergence on the
//    final page, and fails closed as DIFF (incomplete) on truncation or no progress.
import assert from "node:assert/strict";
import { Database } from "bun:sqlite";
import { chmodSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import {
  buildExtractors,
  classifyStderr,
  compareChatSessions,
  compareOrgRules,
  compareRequired,
  fetchAllSessions,
  formatErrorCategory,
  hashOrgRuleRow,
  makeMaskers,
  readPreBootSnapshot,
  scrubString,
  sha16,
} from "./cutover-compare.mjs";

const HERE = dirname(fileURLToPath(import.meta.url));
const COMPARE_MJS = join(HERE, "cutover-compare.mjs");
const COMPARE_SH = join(HERE, "cutover-compare.sh");

let bunTest = null;
try {
  ({ test: bunTest } = await import("bun:test"));
} catch {
  // Running directly via `bun tests/contracts/cutover-compare.test.mjs`.
}

const pending = [];
function register(name, fn) {
  if (bunTest) {
    try {
      bunTest(name, fn);
      return;
    } catch {
      bunTest = null;
    }
  }
  pending.push([name, fn]);
}

const ex = buildExtractors(makeMaskers(["/tmp/ts-home", "/tmp/rs-home", "/home/u/.ppm"]));

const http500 = { status: 500, ok: false, json: { ok: false, error: "Internal Server Error" } };
const http401 = { status: 401, ok: false, json: { ok: false, error: "Unauthorized" } };
const invalid200Envelope = { status: 200, ok: true, json: { ok: false, error: "unexpected" } };
const invalid200NonJson = { status: 200, ok: true, json: null };
const invalid200Shape = { status: 200, ok: true, json: { ok: true, data: "not-a-valid-shape" } };
const invalid200Null = { status: 200, ok: true, json: { ok: true, data: null } };

const okObj = (data = {}) => ({ status: 200, ok: true, json: { ok: true, data } });

const requiredExtractors = [
  ["projects", (r) => ex.projects(r), okObj([])],
  ["accounts-claude", (r) => ex.claudeAccounts(r, r), null],
  ["accounts-codex", (r) => ex.codexAccounts(r), okObj({ strategy: "round-robin", accounts: [] })],
  ["accounts-antigravity", (r) => ex.antigravityAccounts(r), okObj({ strategy: "round-robin", accounts: [] })],
  ["schedules", (r) => ex.schedules(r), okObj({ schedules: [] })],
  ["tasks", (r) => ex.tasks(r, r), null],
  ["journal-days", (r) => ex.journalDays(r), okObj({ days: [] })],
  ["journal-day", (r) => ex.journalDay(r), okObj({ summary: null, pages: [] })],
  ["org", (r) => ex.org(r), okObj({ enabled: false, projects: [] })],
  ["managers", (r) => ex.managers(r), okObj({ managers: [] })],
  ["assistant-cards", (r) => ex.assistantCardsBundle(r, r, r, r, r), null],
  ["assistant-notes", (r) => ex.assistantNotes(r), okObj({ used: 0, cap: 4000, notes: [] })],
  [
    "notifications",
    (r) =>
      ex.notificationsBundle({
        nSet: r,
        nPush: r,
        nNtfy: r,
        nFcm: r,
        nTg: r,
        sTg: r,
        sClaw: r,
        sClawPaired: r,
      }),
    null,
  ],
  ["db-connections", (r) => ex.dbConnections(r), okObj([])],
  ["mcp-servers", (r) => ex.mcpServers(r), okObj([])],
  ["vault", (r) => ex.vault(r, r), null],
];

register("identical 500s, 401s, and invalid 200s never pass across required rows", () => {
  for (const [name, fn] of requiredExtractors) {
    for (const [label, badResp] of [
      ["identical-500", http500],
      ["identical-401", http401],
      ["invalid-200-envelope", invalid200Envelope],
      ["invalid-200-non-json", invalid200NonJson],
      ["invalid-200-shape", invalid200Shape],
      ["invalid-200-null", invalid200Null],
    ]) {
      const cmp = compareRequired(fn(badResp), fn(badResp), () => "x", () => "ok");
      assert.equal(
        cmp.pass,
        false,
        `expected ${name} to FAIL on ${label}, got PASS (${JSON.stringify(cmp)})`,
      );
    }
  }
});

register("legitimately empty arrays and empty bundles pass", () => {
  for (const [name, fn, emptyResp] of requiredExtractors) {
    if (!emptyResp) continue;
    const cmp = compareRequired(fn(emptyResp), fn(emptyResp), () => "0", () => "ok");
    assert.equal(cmp.pass, true, `expected ${name} to PASS on valid empty response, got ${JSON.stringify(cmp)}`);
  }

  const c = ex.claudeAccounts(
    okObj([]),
    okObj({ strategy: "round-robin", maxRetry: 0, cooldownEnabled: false, activeCount: 0 }),
  );
  assert.equal(compareRequired(c, c, (v) => v.accounts.length, () => "ok").pass, true);

  const t = ex.tasks(okObj({ projects: [] }), okObj({ projects: [], tasks: [] }));
  assert.equal(compareRequired(t, t, (v) => v.tasks.length, () => "ok").pass, true);

  const cards = ex.assistantCardsBundle(
    okObj({ cards: [] }),
    okObj({ cards: [] }),
    okObj({ total: 0, byProject: {} }),
    okObj({ main: null }),
    okObj({ enabled: true }),
  );
  assert.equal(compareRequired(cards, cards, (v) => v.cards.length, () => "ok").pass, true);

  const notif = ex.notificationsBundle({
    nSet: okObj({ delay_seconds: 0, telegram: false, ntfy: false, events: {} }),
    nPush: okObj({ configured: false, subscriptions: [] }),
    nNtfy: okObj({ enabled: false, configured: false }),
    nFcm: okObj({ configured: false }),
    nTg: okObj({ configured: false, chats: [] }),
    sTg: okObj({ configured: false, enabled: false }),
    sClaw: okObj({ enabled: false, configured: false }),
    sClawPaired: okObj({ chats: [] }),
  });
  assert.equal(compareRequired(notif, notif, (v) => v.clawbotPairedCount, () => "ok").pass, true);

  const v = ex.vault(okObj({ tiers: { public: { enabled: true, unlocked: true, count: 0 } } }), okObj({ items: [] }));
  assert.equal(compareRequired(v, v, (x) => x.items.length, () => "ok").pass, true);

  const bare = ex.schedules(okObj([]));
  const wrapped = ex.schedules(okObj({ schedules: [] }));
  assert.equal(compareRequired(bare, wrapped, (x) => x.length, () => "ok").pass, true);
});

register("scrubString redacts JSON passwords, multiline PEM blocks, truncated PEMs, and tokens", () => {
  assert.equal(scrubString("Authorization: Bearer abcdef1234567890"), "Authorization: Bearer [REDACTED]");
  assert.equal(scrubString("postgres://alice:s3cr3t@db.local:5432/prod"), "postgres://[REDACTED]@db.local:5432/prod");
  assert.equal(scrubString("bot 123456789:AAHxyz1234567890abcdefghijk"), "bot [REDACTED_BOT_TOKEN]");
  assert.equal(scrubString("password=supersecret token=xyz123"), "password=[REDACTED] token=[REDACTED]");

  const jsonSecret = scrubString('{"password":"SYNTHETIC_CANARY","refresh_token":"REF_CANARY_999"}');
  assert.equal(jsonSecret.includes("SYNTHETIC_CANARY"), false, `leaked JSON password: ${jsonSecret}`);
  assert.equal(jsonSecret.includes("REF_CANARY_999"), false, `leaked JSON token: ${jsonSecret}`);

  const pem = [
    "before",
    "-----BEGIN RSA PRIVATE KEY-----",
    "MIIEpAIBAAKCAQEA_CANARY_PEM_LINE_1",
    "CANARY_PEM_LINE_2_SECRET_MATERIAL",
    "-----END RSA PRIVATE KEY-----",
    "after",
  ].join("\n");
  const scrubbedPem = scrubString(pem);
  assert.equal(scrubbedPem, "before\n[REDACTED_KEY]\nafter");
  assert.equal(scrubbedPem.includes("CANARY_PEM_LINE"), false);

  const truncatedPem = "-----BEGIN PRIVATE KEY-----\nTRUNCATED_PEM_CANARY_BODY\nMORE_SECRET";
  assert.equal(scrubString(truncatedPem), "[REDACTED_KEY]");
});

register("CLI classify-error and scrub phases emit only fixed categories and never leak canary secrets", () => {
  const canaryStderr = [
    '{"password":"SYNTHETIC_CANARY"}',
    'error reading account.key with {"api_key":"API_CANARY_456"}',
    "-----BEGIN RSA PRIVATE KEY-----",
    "MIIEpAIBAAKCAQEA_PEM_BODY_CANARY_LINE_1",
    "PEM_BODY_CANARY_LINE_2_NEVER_LOG",
    "-----END RSA PRIVATE KEY-----",
    "UNLABELLED_ARBITRARY_SECRET_987654",
  ].join("\n");

  const forbidden = [
    "SYNTHETIC_CANARY",
    "API_CANARY_456",
    "PEM_BODY_CANARY_LINE_1",
    "PEM_BODY_CANARY_LINE_2",
    "BEGIN RSA PRIVATE KEY",
    "UNLABELLED_ARBITRARY_SECRET_987654",
  ];

  // Unit check of classifier
  assert.equal(classifyStderr(canaryStderr).category, "key_or_decrypt_error");
  const formatted = formatErrorCategory("import-snapshot", 23, canaryStderr);
  assert.match(formatted, /^ERROR: import-snapshot failed \(category=key_or_decrypt_error, exit=23\): /);

  // Actual CLI subprocess checks for both --phase classify-error and --phase scrub
  for (const cliArgs of [
    ["--phase", "classify-error", "--kind", "import-snapshot", "--exit-code", "23"],
    ["--phase", "scrub", "--kind", "import-snapshot", "--exit-code", "23"],
  ]) {
    const proc = Bun.spawnSync(["bun", COMPARE_MJS, ...cliArgs], {
      stdin: Buffer.from(canaryStderr, "utf8"),
      stdout: "pipe",
      stderr: "pipe",
    });
    assert.equal(proc.exitCode, 0);
    const combined = proc.stdout.toString("utf8") + "\n" + proc.stderr.toString("utf8");
    assert.match(combined, /category=key_or_decrypt_error, exit=23/);
    for (const needle of forbidden) {
      assert.equal(combined.includes(needle), false, `CLI output leaked ${needle}: ${combined}`);
    }
  }
});

register("cutover-compare.sh never relays canary password or multiline PEM from failing import-snapshot stderr", () => {
  const cacheRoot = process.env.XDG_CACHE_HOME || join(homedir(), ".cache");
  mkdirSync(cacheRoot, { recursive: true });
  const fx = mkdtempSync(join(cacheRoot, "ppm-compare-sentinel-"));
  try {
    const srcHome = join(fx, "src-home");
    const stageDir = join(fx, "stage");
    const fakeRepo = join(fx, "fake-ppm");
    mkdirSync(srcHome, { recursive: true });
    mkdirSync(join(stageDir, "dist", "web"), { recursive: true });
    mkdirSync(join(fakeRepo, ".git"), { recursive: true });
    mkdirSync(join(fakeRepo, "node_modules"), { recursive: true });

    writeFileSync(join(stageDir, "dist", "web", "index.html"), "<!doctype html><div id=root></div>");

    const db = new Database(join(srcHome, "ppm.db"));
    db.exec("CREATE TABLE config(key TEXT PRIMARY KEY, value TEXT); CREATE TABLE projects(id INTEGER PRIMARY KEY, name TEXT, path TEXT);");
    db.exec(`INSERT INTO config VALUES('auth', '{"enabled":true,"token":"tok-fixture-1"}');`);
    db.exec(`INSERT INTO projects VALUES(1, 'demo', '/tmp/demo');`);
    db.close();

    // Fake ppm-server binary that writes synthetic password + multiline PEM + SQLite error to stderr and exits 17.
    const fakeBin = join(stageDir, "ppm-server");
    writeFileSync(
      fakeBin,
      `#!/bin/sh
cat >&2 <<'ERR'
{"password":"SYNTHETIC_CANARY"}
-----BEGIN RSA PRIVATE KEY-----
MIIEpAIBAAKCAQEA_SH_PEM_CANARY_1
SH_PEM_CANARY_2_SENSITIVE
-----END RSA PRIVATE KEY-----
SQLITE_BUSY: database is locked
ARBITRARY_IMPORTER_STDERR_CANARY
ERR
exit 17
`,
    );
    chmodSync(fakeBin, 0o700);

    const proc = Bun.spawnSync(
      [
        "sh",
        COMPARE_SH,
        "--inside-scope",
        "--release-dir",
        stageDir,
        "--source-home",
        srcHome,
        "--ppm-repo",
        fakeRepo,
        "--ts-port",
        "8587",
        "--rs-port",
        "8589",
      ],
      {
        env: { ...process.env, PPM_COMPARE_WORKDIR: fx },
        stdout: "pipe",
        stderr: "pipe",
      },
    );

    assert.equal(proc.exitCode, 1, `expected cutover-compare.sh to fail on failing importer`);
    const combined = proc.stdout.toString("utf8") + "\n" + proc.stderr.toString("utf8");
    assert.match(combined, /ERROR: import-snapshot failed \(category=sqlite_error, exit=17\):/);
    for (const needle of [
      "SYNTHETIC_CANARY",
      "SH_PEM_CANARY_1",
      "SH_PEM_CANARY_2",
      "BEGIN RSA PRIVATE KEY",
      "ARBITRARY_IMPORTER_STDERR_CANARY",
    ]) {
      assert.equal(combined.includes(needle), false, `cutover-compare.sh leaked ${needle}: ${combined}`);
    }
  } finally {
    rmSync(fx, { recursive: true, force: true });
  }
});

register("pagination exhausts >5000 rows and detects divergence on the final page as DIFF", async () => {
  const TOTAL = 5200; // 26 pages of 200 — past the old 25-page (5000-row) cap.
  const makePage = (side, limit, offset) => {
    const sessions = [];
    const end = Math.min(offset + limit, TOTAL);
    for (let i = offset; i < end; i++) {
      const id = `sess-${String(i).padStart(5, "0")}`;
      // First 5000 rows match identically; final page (row 5001) diverges on RS.
      const title = side === "rs" && i === 5001 ? "DIVERGED_ON_PAGE_26" : `Title ${i}`;
      sessions.push({ id, title, isPinned: i === 0, providerId: "claude" });
    }
    return okObj({ sessions, hasMore: end < TOTAL });
  };

  let pagesFetchedTs = 0;
  let pagesFetchedRs = 0;
  const cmp = await compareChatSessions({
    targets: ["bigproj"],
    fetchPage: async (side, _name, limit, offset) => {
      if (side === "ts") pagesFetchedTs++;
      else pagesFetchedRs++;
      return makePage(side, limit, offset);
    },
  });

  assert.equal(pagesFetchedTs, 26);
  assert.equal(pagesFetchedRs, 26);
  assert.equal(cmp.tsTotal, TOTAL);
  assert.equal(cmp.rsTotal, TOTAL);
  assert.equal(cmp.sessionsRow.pass, false, "divergence on page 26 (row 5001) must be DIFF");
  assert.equal(cmp.titlesPinsRow.pass, false, "title divergence on page 26 must fail chat-titles-pins");
  assert.match(cmp.sessionsRow.details, /title=1/);

  // Control: all 5200 rows matching across 26 pages MUST pass.
  const cmpMatch = await compareChatSessions({
    targets: ["bigproj"],
    fetchPage: async (_side, _name, limit, offset) => makePage("ts", limit, offset),
  });
  assert.equal(cmpMatch.sessionsRow.pass, true);
  assert.equal(cmpMatch.titlesPinsRow.pass, true);
  assert.equal(cmpMatch.tsTotal, TOTAL);
  assert.equal(cmpMatch.rsTotal, TOTAL);
});

register("pagination fails closed as DIFF (incomplete) on truncation, empty page with hasMore, or no progress", async () => {
  // 1. Truncation when maxPages is reached while hasMore is still true (even if both sides match on the prefix).
  const truncCmp = await compareChatSessions({
    targets: ["huge"],
    maxPages: 3,
    fetchPage: async (_side, _name, limit, offset) => {
      const sessions = Array.from({ length: limit }, (_, idx) => ({
        id: `s-${offset + idx}`,
        title: "same",
        isPinned: false,
        providerId: "claude",
      }));
      return okObj({ sessions, hasMore: true });
    },
  });
  assert.equal(truncCmp.sessionsRow.pass, false, "truncated pagination must be DIFF");
  assert.equal(truncCmp.titlesPinsRow.pass, false);
  assert.equal(truncCmp.hadErrors, true);
  assert.match(truncCmp.sessionsRow.details, /incomplete pagination \(truncated/);

  // 2. Empty page while hasMore is true (even if identical on both sides).
  const emptyHasMore = await compareChatSessions({
    targets: ["broken-empty"],
    fetchPage: async (_side, _name, limit, offset) => {
      if (offset === 0) {
        return okObj({
          sessions: [{ id: "s-0", title: "ok", isPinned: false, providerId: "claude" }],
          hasMore: true,
        });
      }
      return okObj({ sessions: [], hasMore: true });
    },
  });
  assert.equal(emptyHasMore.sessionsRow.pass, false, "empty page with hasMore=true must be DIFF");
  assert.equal(emptyHasMore.hadErrors, true);
  assert.match(emptyHasMore.sessionsRow.details, /incomplete pagination \(empty page/);

  // 3. No progress (duplicate IDs repeated while hasMore is true).
  const noProgress = await compareChatSessions({
    targets: ["broken-loop"],
    fetchPage: async () =>
      okObj({
        sessions: [{ id: "s-stuck", title: "stuck", isPinned: false, providerId: "claude" }],
        hasMore: true,
      }),
  });
  assert.equal(noProgress.sessionsRow.pass, false, "repeated page with hasMore=true must be DIFF");
  assert.equal(noProgress.hadErrors, true);
  assert.match(noProgress.sessionsRow.details, /incomplete pagination \(no progress/);

  // 4. Legitimate TS exact-multiple-of-limit end: page 1 has 200 items + hasMore=true,
  //    page 2 has 0 items + hasMore=false -> PASS.
  const exactEnd = await fetchAllSessions(async (limit, offset) => {
    if (offset === 0) {
      return okObj({
        sessions: Array.from({ length: limit }, (_, i) => ({
          id: `s-${i}`,
          title: `T${i}`,
          isPinned: false,
          providerId: "claude",
        })),
        hasMore: true,
      });
    }
    return okObj({ sessions: [], hasMore: false });
  });
  assert.equal(exactEnd.error, undefined);
  assert.equal(exactEnd.items.length, 200);
});

register("pagination requires exact {sessions:[], hasMore:boolean} envelope and rejects missing/null hasMore as DIFF", async () => {
  const oneRow = [{ id: "first", title: "First", isPinned: false, providerId: "claude" }];

  // Missing hasMore on full identical 1-row pages (limit=1) -> DIFF on both chat rows.
  const missingFlag = await compareChatSessions({
    targets: ["demo"],
    limit: 1,
    fetchPage: async () => okObj({ sessions: oneRow }),
  });
  assert.equal(missingFlag.sessionsRow.pass, false, "missing hasMore must be DIFF");
  assert.equal(missingFlag.titlesPinsRow.pass, false, "missing hasMore must fail chat-titles-pins");
  assert.equal(missingFlag.hadErrors, true);
  assert.match(missingFlag.sessionsRow.details, /expected \{sessions:\[\], hasMore:boolean\}/);

  // Null hasMore on full identical 1-row pages (limit=1) -> DIFF on both chat rows.
  const nullFlag = await compareChatSessions({
    targets: ["demo"],
    limit: 1,
    fetchPage: async () => okObj({ sessions: oneRow, hasMore: null }),
  });
  assert.equal(nullFlag.sessionsRow.pass, false, "null hasMore must be DIFF");
  assert.equal(nullFlag.titlesPinsRow.pass, false, "null hasMore must fail chat-titles-pins");
  assert.equal(nullFlag.hadErrors, true);
  assert.match(nullFlag.sessionsRow.details, /expected \{sessions:\[\], hasMore:boolean\}/);

  // Bare array without hasMore envelope -> DIFF.
  const bareArr = await compareChatSessions({
    targets: ["demo"],
    limit: 1,
    fetchPage: async () => okObj(oneRow),
  });
  assert.equal(bareArr.sessionsRow.pass, false, "bare array without hasMore must be DIFF");
  assert.equal(bareArr.hadErrors, true);

  // Valid non-empty last page with explicit hasMore: false -> PASS.
  const validFalse = await compareChatSessions({
    targets: ["demo"],
    limit: 1,
    fetchPage: async () => okObj({ sessions: oneRow, hasMore: false }),
  });
  assert.equal(validFalse.sessionsRow.pass, true);
  assert.equal(validFalse.titlesPinsRow.pass, true);
  assert.equal(validFalse.tsTotal, 1);
  assert.equal(validFalse.rsTotal, 1);

  // Valid empty last page with explicit hasMore: false -> PASS.
  const validEmpty = await compareChatSessions({
    targets: ["demo"],
    limit: 1,
    fetchPage: async () => okObj({ sessions: [], hasMore: false }),
  });
  assert.equal(validEmpty.sessionsRow.pass, true);
  assert.equal(validEmpty.titlesPinsRow.pass, true);
  assert.equal(validEmpty.tsTotal, 0);
  assert.equal(validEmpty.rsTotal, 0);
});

register("actual CLI --phase compare reports DIFF when first 5000 sessions match and page 26 diverges", async () => {
  const TOTAL = 5020; // 25 full pages (5000) + 1 final page (20)
  const cacheRoot = process.env.XDG_CACHE_HOME || join(homedir(), ".cache");
  mkdirSync(cacheRoot, { recursive: true });
  const fx = mkdtempSync(join(cacheRoot, "ppm-compare-http-"));

  const tsHome = join(fx, "ts-home");
  const rsHome = join(fx, "rs-home");
  mkdirSync(tsHome, { recursive: true });
  mkdirSync(rsHome, { recursive: true });

  const token = "fixture-http-token-123456";
  const tsDb = new Database(join(tsHome, "ppm.db"));
  tsDb.exec("CREATE TABLE config(key TEXT PRIMARY KEY, value TEXT);");
  tsDb.exec(`INSERT INTO config VALUES('auth', '{"enabled":true,"token":"${token}"}');`);
  tsDb.close();

  const rsDb = new Database(join(rsHome, "ppm-rs.db"));
  rsDb.exec("CREATE TABLE auth(token TEXT NOT NULL);");
  rsDb.exec(`INSERT INTO auth VALUES('${token}');`);
  rsDb.close();

  const preBootPath = join(fx, "pre-boot.json");
  const emptySide = { schedulesEnabled: [], assistantWatches: [], jiraWatchersEnabled: [], outwardFlags: {} };
  writeFileSync(
    preBootPath,
    JSON.stringify({
      authToken: { match: true, tsPresent: true, rsPresent: true, tsLen: token.length, rsLen: token.length },
      ts: emptySide,
      rs: emptySide,
    }),
  );
  const importReportPath = join(fx, "import-report.json");
  writeFileSync(importReportPath, JSON.stringify({ counts: { projects: 1 }, skipped: {}, warnings: [] }));

  const makeHandler = (side) => (req) => {
    const url = new URL(req.url);
    const jsonOk = (data) =>
      new Response(JSON.stringify({ ok: true, data }), {
        status: 200,
        headers: { "Content-Type": "application/json" },
      });
    if (url.pathname === "/api/projects") {
      return jsonOk([{ name: "bigproj", path: "/work/bigproj", color: null, tags: [] }]);
    }
    if (url.pathname === "/api/project/bigproj/chat/sessions") {
      const limit = Number(url.searchParams.get("limit") ?? 200);
      const offset = Number(url.searchParams.get("offset") ?? 0);
      const end = Math.min(offset + limit, TOTAL);
      const sessions = [];
      for (let i = offset; i < end; i++) {
        const id = `s-${String(i).padStart(5, "0")}`;
        const title = side === "rs" && i === 5019 ? "LAST_ROW_DIVERGED" : `Row ${i}`;
        sessions.push({ id, title, isPinned: false, providerId: "claude" });
      }
      return jsonOk({ sessions, hasMore: end < TOTAL });
    }
    if (url.pathname === "/api/project/__assistant__/chat/sessions") {
      return jsonOk({ sessions: [], hasMore: false });
    }
    if (url.pathname === "/api/accounts") return jsonOk([]);
    if (url.pathname === "/api/accounts/settings") {
      return jsonOk({ strategy: "round-robin", maxRetry: 0, cooldownEnabled: false, activeCount: 0 });
    }
    if (url.pathname === "/api/codex-accounts") return jsonOk({ strategy: "round-robin", accounts: [] });
    if (url.pathname === "/api/antigravity-accounts") return jsonOk({ strategy: "round-robin", accounts: [] });
    if (url.pathname === "/api/schedules") return jsonOk({ schedules: [] });
    if (url.pathname === "/api/tasks/projects") return jsonOk({ projects: [] });
    if (url.pathname === "/api/tasks") return jsonOk({ projects: [], tasks: [] });
    if (url.pathname === "/api/journal/settings") return jsonOk({});
    if (url.pathname === "/api/journal/days") return jsonOk({ days: [] });
    if (url.pathname === "/api/org") return jsonOk({ enabled: false, projects: [] });
    if (url.pathname === "/api/assistant/managers") return jsonOk({ managers: [] });
    if (url.pathname === "/api/assistant/cards") return jsonOk({ cards: [] });
    if (url.pathname === "/api/assistant/cards/open") return jsonOk({ cards: [] });
    if (url.pathname === "/api/assistant/waiting") return jsonOk({ total: 0, byProject: {} });
    if (url.pathname === "/api/assistant/main-session") return jsonOk({ main: null });
    if (url.pathname === "/api/assistant/settings") return jsonOk({ enabled: true });
    if (url.pathname === "/api/assistant/notes") return jsonOk({ used: 0, cap: 4000, notes: [] });
    if (url.pathname === "/api/notifications/settings") {
      return jsonOk({ delay_seconds: 0, telegram: false, ntfy: false, events: {} });
    }
    if (url.pathname === "/api/notifications/push") return jsonOk({ configured: false, subscriptions: [] });
    if (url.pathname === "/api/notifications/ntfy") return jsonOk({ enabled: false, configured: false });
    if (url.pathname === "/api/notifications/fcm") return jsonOk({ configured: false });
    if (url.pathname === "/api/notifications/telegram") return jsonOk({ configured: false, chats: [] });
    if (url.pathname === "/api/settings/telegram") return jsonOk({ configured: false, enabled: false });
    if (url.pathname === "/api/settings/clawbot") return jsonOk({ enabled: false, configured: false });
    if (url.pathname === "/api/settings/clawbot/paired") return jsonOk({ chats: [] });
    if (url.pathname === "/api/db/connections") return jsonOk([]);
    if (url.pathname === "/api/settings/mcp") return jsonOk([]);
    if (url.pathname === "/api/vault/status") return jsonOk({ tiers: {} });
    if (url.pathname === "/api/vault/items") return jsonOk({ items: [] });
    return new Response("not found", { status: 404 });
  };

  const tsSrv = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch: makeHandler("ts") });
  const rsSrv = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch: makeHandler("rs") });

  try {
    const proc = Bun.spawn(
      [
        "bun",
        COMPARE_MJS,
        "--phase",
        "compare",
        "--ts-port",
        String(tsSrv.port),
        "--rs-port",
        String(rsSrv.port),
        "--ts-home",
        tsHome,
        "--rs-home",
        rsHome,
        "--source-home",
        tsHome,
        "--pre-boot",
        preBootPath,
        "--import-report",
        importReportPath,
      ],
      { stdout: "pipe", stderr: "pipe" },
    );

    const [out, errText, exitCode] = await Promise.all([
      new Response(proc.stdout).text(),
      new Response(proc.stderr).text(),
      proc.exited,
    ]);
    assert.equal(exitCode, 1, `expected CLI compare to exit 1 on page-26 divergence:\n${out}\n${errText}`);
    assert.match(out, /chat-sessions\s+DIFF\s+5020\/2p\s+5020\/2p/);
    assert.match(out, /chat-titles-pins\s+DIFF/);
    assert.equal((out + errText).includes(token), false, "auth token must never appear in CLI output");
  } finally {
    tsSrv.stop(true);
    rsSrv.stop(true);
    rmSync(fx, { recursive: true, force: true });
  }
});

register("actual CLI --phase compare never leaks JSON password or multiline PEM even in a DIFF row", async () => {
  const cacheRoot = process.env.XDG_CACHE_HOME || join(homedir(), ".cache");
  mkdirSync(cacheRoot, { recursive: true });
  const fx = mkdtempSync(join(cacheRoot, "ppm-compare-diffleak-"));
  const tsHome = join(fx, "ts-home");
  const rsHome = join(fx, "rs-home");
  mkdirSync(tsHome, { recursive: true });
  mkdirSync(rsHome, { recursive: true });

  const token = "fixture-diffleak-token-777";
  const tsDb = new Database(join(tsHome, "ppm.db"));
  tsDb.exec("CREATE TABLE config(key TEXT PRIMARY KEY, value TEXT);");
  tsDb.exec(`INSERT INTO config VALUES('auth', '{"enabled":true,"token":"${token}"}');`);
  tsDb.close();

  const rsDb = new Database(join(rsHome, "ppm-rs.db"));
  rsDb.exec("CREATE TABLE auth(token TEXT NOT NULL);");
  rsDb.exec(`INSERT INTO auth VALUES('${token}');`);
  rsDb.close();

  const preBootPath = join(fx, "pre-boot.json");
  const emptySide = { schedulesEnabled: [], assistantWatches: [], jiraWatchersEnabled: [], outwardFlags: {} };
  writeFileSync(
    preBootPath,
    JSON.stringify({
      authToken: { match: true, tsPresent: true, rsPresent: true, tsLen: token.length, rsLen: token.length },
      ts: emptySide,
      rs: emptySide,
    }),
  );
  const importReportPath = join(fx, "import-report.json");
  writeFileSync(importReportPath, JSON.stringify({ counts: {}, skipped: {}, warnings: [] }));

  const pemCanary =
    "-----BEGIN RSA PRIVATE KEY-----\nMIIE_DIFF_PEM_CANARY_1\nMIIE_DIFF_PEM_CANARY_2\n-----END RSA PRIVATE KEY-----";
  const makeHandler = (side) => (req) => {
    const url = new URL(req.url);
    const jsonOk = (data) =>
      new Response(JSON.stringify({ ok: true, data }), {
        status: 200,
        headers: { "Content-Type": "application/json" },
      });
    if (url.pathname === "/api/projects") return jsonOk([]);
    if (url.pathname === "/api/project/__assistant__/chat/sessions") return jsonOk({ sessions: [], hasMore: false });
    if (url.pathname === "/api/db/connections") {
      return jsonOk([
        {
          id: 1,
          name: "pg-main",
          type: "postgres",
          server:
            side === "ts"
              ? `{"password":"SYNTHETIC_CANARY"} ${pemCanary}`
              : `{"password":"OTHER_SYNTHETIC_CANARY"}`,
        },
      ]);
    }
    return new Response(JSON.stringify({ ok: false, error: "not mocked" }), { status: 404 });
  };

  const tsSrv = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch: makeHandler("ts") });
  const rsSrv = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch: makeHandler("rs") });
  try {
    const proc = Bun.spawn(
      [
        "bun",
        COMPARE_MJS,
        "--phase",
        "compare",
        "--ts-port",
        String(tsSrv.port),
        "--rs-port",
        String(rsSrv.port),
        "--ts-home",
        tsHome,
        "--rs-home",
        rsHome,
        "--source-home",
        tsHome,
        "--pre-boot",
        preBootPath,
        "--import-report",
        importReportPath,
      ],
      { stdout: "pipe", stderr: "pipe" },
    );
    const [out, errText, exitCode] = await Promise.all([
      new Response(proc.stdout).text(),
      new Response(proc.stderr).text(),
      proc.exited,
    ]);
    assert.equal(exitCode, 1);
    const combined = out + "\n" + errText;
    for (const needle of [
      "SYNTHETIC_CANARY",
      "OTHER_SYNTHETIC_CANARY",
      "MIIE_DIFF_PEM_CANARY_1",
      "MIIE_DIFF_PEM_CANARY_2",
      "BEGIN RSA PRIVATE KEY",
      token,
    ]) {
      assert.equal(combined.includes(needle), false, `compare CLI leaked ${needle}:\n${combined}`);
    }
  } finally {
    tsSrv.stop(true);
    rsSrv.stop(true);
    rmSync(fx, { recursive: true, force: true });
  }
});

register("compareOrgRules: a stored agent_org that TS drops on start passes only when Rust stays off too and the stored managers and layers crossed identically", () => {
  const layer = (approved, held = undefined) =>
    ex.orgLayer(okObj({ detail: { layer: { lines: 1, approved, accepted: approved, held } } }));
  const shaOf = (l) => ({
    approvedSha: l.value.approvedSha,
    acceptedSha: l.value.acceptedSha,
    proposedSha: l.value.proposedSha,
    pendingHash: l.value.pendingHash,
  });
  const gl = layer("global rule");
  const p1 = layer("project p1 rule");
  const p1Held = layer("project p1 rule", { hash: "h1", proposed: "project p1 rule\nmore", added: 1, removed: 0 });
  const orgOf = (over = {}) => ({
    enabled: true,
    globalLayer: shaOf(gl),
    managers: [
      { projectName: "p1", sessionId: "m1" },
      { projectName: "p2", sessionId: "m2" },
    ],
    projectLayers: { p1: shaOf(p1) },
    ...over,
  });
  const tsOff = ex.org(okObj({ enabled: false, projects: [] }));
  const rsOff = tsOff;
  const rsOn = ex.org(okObj({ enabled: true, projects: [] }));
  const http409 = { status: 409, ok: false, json: { ok: false, error: "The agent org chart is turned off" } };
  const run = (over = {}) =>
    compareOrgRules({
      preBootTsOrg: orgOf(),
      preBootRsOrg: orgOf({ enabled: false }),
      aOrg: tsOff,
      bOrg: rsOff,
      tsRules: {},
      rsRules: {},
      tsRuleHttpStatuses: [409],
      rsRuleHttpStatuses: [409],
      ...over,
    });

  const ok = run();
  assert.equal(ok.pass, true, "expected PASS, got " + JSON.stringify(ok));

  // The importer must not turn the chart on: Rust answering on, or storing it on, is a failure.
  assert.equal(run({ bOrg: rsOn }).pass, false, "rust on");
  assert.equal(run({ preBootRsOrg: orgOf({ enabled: true }) }).pass, false, "imported home has agent_org on");
  // Both sides' rule routes must refuse (409); a 200 or 500 from Rust fails.
  assert.equal(run({ rsRuleHttpStatuses: [200] }).pass, false, "rust rule route open");
  assert.equal(run({ rsRuleHttpStatuses: [500] }).pass, false, "rust rule route error");
  assert.equal(run({ rsRuleHttpStatuses: [] }).pass, false, "rust rule route not probed");
  assert.match(run({ rsRuleHttpStatuses: [200] }).details, /expected only 409/);

  // A layer that moved, went missing or appeared on one side fails, named.
  const lost = run({ preBootRsOrg: orgOf({ enabled: false, projectLayers: {} }) });
  assert.equal(lost.pass, false);
  assert.match(lost.details, /projectLayer:p1 missing from the imported home/);
  const moved = run({ preBootRsOrg: orgOf({ enabled: false, projectLayers: { p1: shaOf(layer("changed")) } }) });
  assert.equal(moved.pass, false);
  assert.match(moved.details, /projectLayer:p1\.approvedSha/);
  const extra = run({ preBootRsOrg: orgOf({ enabled: false, projectLayers: { p1: shaOf(p1), p9: shaOf(p1) } }) });
  assert.equal(extra.pass, false);
  assert.match(extra.details, /projectLayer:p9 exists only in the imported home/);
  const noGlobal = run({ preBootRsOrg: orgOf({ enabled: false, globalLayer: undefined }) });
  assert.equal(noGlobal.pass, false, "global layer missing");

  // Same count of managers, swapped assignment.
  assert.equal(
    run({
      preBootRsOrg: orgOf({
        enabled: false,
        managers: [
          { projectName: "p1", sessionId: "m2" },
          { projectName: "p2", sessionId: "m1" },
        ],
      }),
    }).pass,
    false,
    "swapped managers",
  );
  // SQLite orders "Zoo" before "alpha"; the sides need not list them the same way.
  const mixed = [
    { projectName: "Zoo", sessionId: "m-zoo" },
    { projectName: "alpha", sessionId: "m-alpha" },
  ];
  assert.equal(
    run({
      preBootTsOrg: orgOf({ managers: mixed }),
      preBootRsOrg: orgOf({ enabled: false, managers: [...mixed].reverse() }),
    }).pass,
    true,
  );

  // A pending proposal: intact passes; a changed proposal or a lost hold fails.
  const heldTs = orgOf({ projectLayers: { p1: shaOf(p1Held) } });
  assert.equal(run({ preBootTsOrg: heldTs, preBootRsOrg: { ...heldTs, enabled: false } }).pass, true, "intact held");
  assert.notEqual(shaOf(p1Held).proposedSha, null);
  assert.equal(shaOf(p1Held).pendingHash, "h1");
  const changedHeld = layer("project p1 rule", { hash: "h1", proposed: "something else", added: 1, removed: 0 });
  const changed = run({
    preBootTsOrg: heldTs,
    preBootRsOrg: { ...heldTs, enabled: false, projectLayers: { p1: shaOf(changedHeld) } },
  });
  assert.equal(changed.pass, false, "changed held.proposed must not escape");
  assert.match(changed.details, /projectLayer:p1\.proposedSha/);
  const lostHeld = run({
    preBootTsOrg: heldTs,
    preBootRsOrg: { ...heldTs, enabled: false, projectLayers: { p1: shaOf(p1) } },
  });
  assert.equal(lostHeld.pass, false, "a held change that did not cross");
  assert.match(lostHeld.details, /pendingHash/);

  // Not the dropped case: TS 500, or the backup never had it on, goes through the ordinary comparison.
  assert.equal(
    run({ tsRules: { globalLayer: ex.orgLayer(http500) }, tsRuleHttpStatuses: [500, 409] }).pass,
    false,
    "ts 500",
  );
  assert.equal(run({ preBootTsOrg: orgOf({ enabled: false }), bOrg: rsOn }).pass, false, "stored off, rust on");
});

register("assistantCardsBundle normalizes boot-swept timestamps only for pre-boot open request cards swept to gone", () => {
  const floor = 1_796_287_000_000;
  const bootSweep = { openRequestCardIds: new Set(["card-q-1"]), bootFloorMs: floor };
  const baseCard = {
    id: "card-q-1",
    kind: "question",
    projectName: "ppm",
    sessionId: "s1",
    title: "Q",
    body: "B",
    payload: { requestId: "r1" },
    outbound: "sent",
    okOffered: false,
    createdAt: floor - 5000,
  };
  const makeBundle = (card, openList = []) =>
    ex.assistantCardsBundle(
      okObj({ cards: [card] }),
      okObj({ cards: openList }),
      okObj({ total: openList.length, byProject: {} }),
      okObj({ main: null }),
      okObj({ enabled: true }),
      bootSweep,
    );

  // Both sides swept card-q-1 to gone with slightly different boot timestamps -> PASS
  const tsSwept = makeBundle({
    ...baseCard,
    status: "gone",
    updatedAt: floor + 100,
    answer: { by: "ppm", channel: "ppm", at: floor + 100, note: "No longer waiting" },
  });
  const rsSwept = makeBundle({
    ...baseCard,
    status: "gone",
    updatedAt: floor + 350,
    answer: { by: "ppm", channel: "ppm", at: floor + 350, note: "No longer waiting" },
  });
  assert.equal(compareRequired(tsSwept, rsSwept, (v) => `${v.cards.length}c/${v.open.length}o`, () => "ok").pass, true);

  // RS forgot to sweep (still open, null answer) -> FAIL
  const rsUnswept = makeBundle(
    { ...baseCard, status: "open", updatedAt: floor - 5000, answer: null },
    [{ ...baseCard, status: "open", updatedAt: floor - 5000, answer: null }],
  );
  assert.equal(compareRequired(tsSwept, rsUnswept, (v) => `${v.cards.length}c/${v.open.length}o`, () => "ok").pass, false);

  // Non-pre-boot card with differing answer timestamps -> still FAIL
  const otherTs = makeBundle({
    ...baseCard,
    id: "card-other",
    status: "gone",
    updatedAt: floor + 100,
    answer: { by: "ppm", channel: "ppm", at: floor + 100, note: "No longer waiting" },
  });
  const otherRs = makeBundle({
    ...baseCard,
    id: "card-other",
    status: "gone",
    updatedAt: floor + 350,
    answer: { by: "ppm", channel: "ppm", at: floor + 350, note: "No longer waiting" },
  });
  assert.equal(compareRequired(otherTs, otherRs, (v) => `${v.cards.length}c/${v.open.length}o`, () => "ok").pass, false);
});

register("compareChatSessions reports every per-project mismatch even when aggregate totals and provider counts match", async () => {
  const data = {
    ts: {
      "proj-a": [{ id: "s-a", title: "A", providerId: "claude" }],
      "proj-b": [],
      "proj-c": [{ id: "s-c", title: "Title TS", providerId: "claude" }],
      "proj-d": [{ id: "s-d", title: "D", providerId: "codex", pinned: true }],
      "proj-ok": [{ id: "s-ok", title: "OK", providerId: "antigravity" }],
    },
    rs: {
      "proj-a": [],
      "proj-b": [{ id: "s-b", title: "B", providerId: "claude" }],
      "proj-c": [{ id: "s-c", title: "Title RS", providerId: "claude" }],
      "proj-d": [{ id: "s-d", title: "D", providerId: "codex", pinned: false }],
      "proj-ok": [{ id: "s-ok", title: "OK", providerId: "antigravity" }],
    },
  };
  const res = await compareChatSessions({
    targets: ["proj-a", "proj-b", "proj-c", "proj-d", "proj-ok"],
    fetchPage: async (side, name) => okObj({ sessions: data[side][name], hasMore: false }),
  });
  // Aggregate totals (4 == 4) and aggregate provider totals (claude:2,codex:1,antigravity:1) match,
  // yet 4 projects differ and ALL 4 must be reported in sessionsRow.details without truncation.
  assert.equal(res.tsTotal, res.rsTotal);
  assert.equal(res.sessionsRow.pass, false);
  assert.equal(res.diffs.length, 4);
  assert.match(res.sessionsRow.details, /mismatched=4\/5p/);
  assert.match(res.sessionsRow.details, /proj-a\(ts=1 rs=0 miss=1\[claude:1\] extra=0 title=0 pin=0\)/);
  assert.match(res.sessionsRow.details, /proj-b\(ts=0 rs=1 miss=0 extra=1\[claude:1\] title=0 pin=0\)/);
  assert.match(res.sessionsRow.details, /proj-c\(ts=1 rs=1 miss=0 extra=0 title=1 pin=0\)/);
  assert.match(res.sessionsRow.details, /proj-d\(ts=1 rs=1 miss=0 extra=0 title=0 pin=1\)/);
  assert.equal(res.sessionsRow.details.includes("proj-ok"), false);
});

register("pre-boot org layer hashes are what /api/org/rules/layer shows (approved trimmed, a missing layer empty), so a byte-identical import is not reported as moved", () => {
  const db = new Database(":memory:");
  db.exec(`
    CREATE TABLE config(key TEXT PRIMARY KEY, value TEXT NOT NULL);
    CREATE TABLE projects(name TEXT PRIMARY KEY, path TEXT NOT NULL);
    CREATE TABLE org_rules(scope_kind TEXT, scope_id TEXT, approved TEXT, accepted TEXT, proposed TEXT, pending_hash TEXT, approved_at INTEGER, updated_at INTEGER);
  `);
  db.query("INSERT INTO config VALUES('agent_org', ?)").run(JSON.stringify({ enabled: true }));
  db.query("INSERT INTO projects VALUES('p1', '/work/p1')").run();
  const stored = "# Manager rules\n\nKeep plans in files.\n";
  db.query("INSERT INTO org_rules VALUES('project', '/work/p1', ?, ?, NULL, NULL, 1, 2)").run(stored, stored);
  const org = readPreBootSnapshot(db, "ts").org;
  // What the layer route sends for that row: approved trimmed, accepted as stored.
  const shown = ex.orgLayer(okObj({ detail: { layer: { lines: 2, pendingHash: null, approved: stored.trim(), accepted: stored } } })).value;
  assert.equal(org.projectLayers.p1.approvedSha, shown.approvedSha);
  assert.equal(org.projectLayers.p1.acceptedSha, shown.acceptedSha);
  assert.notEqual(org.projectLayers.p1.approvedSha, sha16(stored), "the raw row is not what the route shows");
  // A global layer nobody wrote reads as empty text, as `layerInput` makes it, not as absent.
  const none = ex.orgLayer(okObj({ detail: { layer: { lines: 0, pendingHash: null, approved: "", accepted: "" } } })).value;
  assert.equal(org.globalLayer.approvedSha, none.approvedSha);
  assert.equal(org.globalLayer.acceptedSha, none.acceptedSha);
  assert.equal(org.globalLayer.proposedSha, null);
  // A held change is shown (`layerView`) only as `held: { hash, proposed }`, and only when both are set.
  assert.deepEqual(hashOrgRuleRow({ approved: "a", accepted: "a", proposed: "b", pending_hash: "h" }), {
    approvedSha: sha16("a"), acceptedSha: sha16("a"), proposedSha: sha16("b"), pendingHash: "h",
  });
  for (const row of [
    { approved: "a", proposed: "b", pending_hash: null },
    { approved: "a", proposed: "b", pending_hash: "" },
    { approved: "a", proposed: null, pending_hash: "h" },
  ]) {
    const h = hashOrgRuleRow(row);
    assert.equal(h.proposedSha, null);
    assert.equal(h.pendingHash, null);
  }
  // The route's side of the same: intact, changed and missing held payloads.
  const viaRoute = (held) => ex.orgLayer(okObj({ detail: { layer: { lines: 1, approved: "a", accepted: "a", held } } })).value;
  const intact = viaRoute({ hash: "h", proposed: "b", added: 1, removed: 0 });
  assert.equal(intact.pendingHash, "h");
  assert.equal(intact.proposedSha, sha16("b"));
  assert.equal(intact.proposedSha, hashOrgRuleRow({ approved: "a", accepted: "a", proposed: "b", pending_hash: "h" }).proposedSha);
  assert.notEqual(viaRoute({ hash: "h", proposed: "c" }).proposedSha, intact.proposedSha, "a changed held.proposed is seen");
  for (const missing of [undefined, null, {}]) {
    const v = viaRoute(missing);
    assert.equal(v.pendingHash, null);
    assert.equal(v.proposedSha, null);
  }
  // Top-level pendingHash/proposed are not what a layer carries; they must not stand in for `held`.
  const stray = ex.orgLayer(okObj({ detail: { layer: { lines: 1, approved: "a", accepted: "a", pendingHash: "x", proposed: "y" } } })).value;
  assert.equal(stray.pendingHash, null);
  assert.equal(stray.proposedSha, null);
  // Accepted falls back to approved when only that is stored.
  assert.equal(hashOrgRuleRow({ approved: " x\n", accepted: null }).acceptedSha, sha16(" x\n"));
  // And the pre-boot read of a held row is the intact route payload.
  db.query("UPDATE org_rules SET proposed = 'next', pending_hash = 'hh' WHERE scope_id = '/work/p1'").run();
  const heldOrg = readPreBootSnapshot(db, "ts").org;
  assert.equal(heldOrg.projectLayers.p1.pendingHash, "hh");
  assert.equal(heldOrg.projectLayers.p1.proposedSha, sha16("next"));
  db.close();
});

register("pre-boot project layers: a manager project with no approved text reads the template (the user's own, newline ensured), from org_rules, TS manager_project_settings or Rust manager_chats", () => {
  const DEFAULT = readFileSync(new URL("../../ppm-server/src/assistant/manager-template.md", import.meta.url), "utf8");
  const make = (side, assistant) => {
    const db = new Database(":memory:");
    db.exec("CREATE TABLE " + (side === "ts" ? "config" : "settings") + "(key TEXT PRIMARY KEY, value TEXT NOT NULL)");
    db.exec("CREATE TABLE projects(name TEXT PRIMARY KEY, path TEXT NOT NULL)");
    db.exec(
      "CREATE TABLE org_rules(scope_kind TEXT, scope_id TEXT, approved TEXT, accepted TEXT, proposed TEXT, pending_hash TEXT, approved_at INTEGER, updated_at INTEGER)",
    );
    const mgrCols = side === "rs" ? ", rules_approved TEXT, rules_accepted TEXT, rules_proposed TEXT, rules_pending_hash TEXT" : "";
    db.exec("CREATE TABLE manager_chats(project_key TEXT PRIMARY KEY, session_id TEXT" + mgrCols + ")");
    if (side === "ts") {
      db.exec(
        "CREATE TABLE manager_project_settings(project_key TEXT PRIMARY KEY, rules_approved TEXT, rules_accepted TEXT, rules_proposed TEXT, rules_pending_hash TEXT)",
      );
    }
    const kv = side === "ts" ? "config" : "settings";
    db.query("INSERT INTO " + kv + " VALUES('agent_org', ?)").run(JSON.stringify({ enabled: true }));
    if (assistant) db.query("INSERT INTO " + kv + " VALUES('assistant', ?)").run(JSON.stringify(assistant));
    for (const n of ["bare", "mgr", "stored", "plain"]) db.query("INSERT INTO projects VALUES(?, ?)").run(n, "/w/" + n);
    db.query("INSERT INTO manager_chats(project_key, session_id) VALUES('/w/mgr', 's-mgr')").run();
    db.query("INSERT INTO manager_chats(project_key, session_id) VALUES('/w/stored', 's-stored')").run();
    return db;
  };
  for (const side of ["ts", "rs"]) {
    const db = make(side, null);
    // `stored`: a manager whose old columns hold an approved text and a different accepted one.
    if (side === "ts") {
      db.query("INSERT INTO manager_project_settings VALUES('/w/stored', 'mine\n', 'older\n', NULL, NULL)").run();
    } else {
      db.query("UPDATE manager_chats SET rules_approved='mine\n', rules_accepted='older\n' WHERE project_key='/w/stored'").run();
    }
    // `plain`: no manager, only a project row.
    db.query("INSERT INTO org_rules VALUES('project', '/w/plain', 'p\n', NULL, NULL, NULL, 1, 1)").run();
    const layers = readPreBootSnapshot(db, side).org.projectLayers;
    assert.equal("bare" in layers, false, side + ": no row, no manager: nothing to compare");
    assert.equal(layers.mgr.approvedSha, sha16(DEFAULT.trim()), side + ": template, trimmed");
    assert.equal(layers.mgr.acceptedSha, sha16(DEFAULT), side + ": template, as is");
    assert.equal(layers.stored.approvedSha, sha16("mine"), side + ": old columns win over the template");
    assert.equal(layers.stored.acceptedSha, sha16("older\n"));
    assert.equal(layers.plain.approvedSha, sha16("p"));
    db.close();

    // The user's own template, newline ensured, replaces the built-in one.
    const own = make(side, { manager_template: "Be brief." });
    const ownLayers = readPreBootSnapshot(own, side).org.projectLayers;
    assert.equal(ownLayers.mgr.acceptedSha, sha16("Be brief.\n"), side + ": own template gets its newline");
    assert.equal(ownLayers.mgr.approvedSha, sha16("Be brief."));
    own.close();
    const blank = make(side, { manager_template: "  \n" });
    assert.equal(readPreBootSnapshot(blank, side).org.projectLayers.mgr.acceptedSha, sha16(DEFAULT), side + ": a blank one is the built-in");
    blank.close();
  }
});

if (!bunTest) {
  for (const [name, fn] of pending) {
    await fn();
  }
  console.log(`PASS cutover-compare.test.mjs (${pending.length} test groups)`);
}
