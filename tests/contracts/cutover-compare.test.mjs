#!/usr/bin/env bun
// Regression tests for tests/contracts/cutover-compare.mjs:
// ensures identical 500s / 401s / invalid 200s NEVER pass as equal across required rows,
// legitimately empty arrays PASS, and secret scrubbing redacts sensitive strings.
import assert from "node:assert/strict";
import {
  buildExtractors,
  compareRequired,
  makeMaskers,
  scrubString,
} from "./cutover-compare.mjs";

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

// 1. Identical HTTP 500, 401, and invalid HTTP 200s must NEVER pass.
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

// 2. Legitimately empty arrays / valid empty responses MUST pass.
for (const [name, fn, emptyResp] of requiredExtractors) {
  if (!emptyResp) continue;
  const cmp = compareRequired(fn(emptyResp), fn(emptyResp), () => "0", () => "ok");
  assert.equal(cmp.pass, true, `expected ${name} to PASS on valid empty response, got ${JSON.stringify(cmp)}`);
}

// Multi-endpoint bundles with legitimately empty arrays MUST pass.
{
  const c = ex.claudeAccounts(okObj([]), okObj({ strategy: "round-robin", maxRetry: 0, cooldownEnabled: false, activeCount: 0 }));
  assert.equal(compareRequired(c, c, (v) => v.accounts.length, () => "ok").pass, true);
}
{
  const t = ex.tasks(okObj({ projects: [] }), okObj({ projects: [], tasks: [] }));
  assert.equal(compareRequired(t, t, (v) => v.tasks.length, () => "ok").pass, true);
}
{
  const cards = ex.assistantCardsBundle(
    okObj({ cards: [] }),
    okObj({ cards: [] }),
    okObj({ total: 0, byProject: {} }),
    okObj({ main: null }),
    okObj({ enabled: true }),
  );
  assert.equal(compareRequired(cards, cards, (v) => v.cards.length, () => "ok").pass, true);
}
{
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
}
{
  const v = ex.vault(okObj({ tiers: { public: { enabled: true, unlocked: true, count: 0 } } }), okObj({ items: [] }));
  assert.equal(compareRequired(v, v, (x) => x.items.length, () => "ok").pass, true);
}

// 3. Direct bare array vs wrapped object legitimately empty arrays pass on schedules / mcp / vault.
{
  const bare = ex.schedules(okObj([]));
  const wrapped = ex.schedules(okObj({ schedules: [] }));
  assert.equal(compareRequired(bare, wrapped, (v) => v.length, () => "ok").pass, true);
}

// 4. Secret scrubbing checks.
assert.equal(scrubString("Authorization: Bearer abcdef1234567890"), "Authorization: Bearer [REDACTED]");
assert.equal(scrubString("postgres://alice:s3cr3t@db.local:5432/prod"), "postgres://[REDACTED]@db.local:5432/prod");
assert.equal(scrubString("bot 123456789:AAHxyz1234567890abcdefghijk"), "bot [REDACTED_BOT_TOKEN]");
assert.equal(scrubString("password=supersecret token=xyz123"), "password=[REDACTED] token=[REDACTED]");

console.log("PASS cutover-compare.test.mjs (identical-500, invalid-200, empty-arrays, secret-scrub)");
