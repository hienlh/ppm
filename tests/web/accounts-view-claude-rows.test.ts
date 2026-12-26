import { describe, expect, test } from "bun:test";
import { claudeNeedsSignIn, claudePlan, claudeRows } from "../../src/web/lib/accounts-view/claude-account-rows";
import { summarizeAccounts } from "../../src/web/lib/accounts-view/accounts-summary";
import { formatDay, formatResetDateTime } from "../../src/web/lib/accounts-view/reset-date-time";
import { CLAUDE_ACCOUNTS, CLAUDE_USAGE, NOW, ZONE, info, local, usage, bucket } from "./accounts-view-fixtures";

const rows = () => claudeRows(CLAUDE_ACCOUNTS, CLAUDE_USAGE, "work", NOW);
const byId = (id: string) => rows().find((r) => r.id === id)!;

describe("claude rows from the design's seven accounts", () => {
  test("each account gets the state the design draws", () => {
    expect(rows().map((r) => [r.id, r.state])).toEqual([
      ["work", "ready"], ["studio", "near"], ["lab", "ready"], ["night", "held"], ["oldpro", "relogin"], ["teamb", "unknown"], ["spare", "off"],
    ]);
  });

  test("windows read 5-hour, weekly, Fable with exact reset moments", () => {
    const w = byId("studio").windows;
    expect(w.map((x) => [x.key, x.usedPct])).toEqual([["5h", 86], ["week", 72], ["fable", 0]]);
    expect(formatResetDateTime(w[0].resetsAt, ZONE)).toBe("Sat 26 Dec 00:15");
    expect(byId("lab").windows[0].resetsAt).toBeNull();
  });

  test("a held account names when it is back, and its free resets come with it", () => {
    const n = byId("night");
    expect(formatResetDateTime(n.holdUntil, ZONE)).toBe("Sat 26 Dec 09:00");
    expect(n.freeResets).toEqual([{ kind: "Weekly reset", left: 2, endsAt: local("2027-01-04 23:59"), usableNow: true, grantId: "weekly-2" }]);
  });

  test("next turn, sign-in warning and capabilities", () => {
    expect(byId("work").isNext).toBe(true);
    expect(byId("studio").isNext).toBe(false);
    expect(byId("lab").signInWarn).toBe(true);
    expect(byId("work").signInWarn).toBe(false);
    expect(byId("oldpro").capabilities.export).toBe(false);
    expect(byId("work").capabilities.rename).toBe(true);
  });

  test("equal priorities share rank 1; a higher priority leads alone", () => {
    expect(rows().every((r) => r.rank === 1)).toBe(true);
    const ranked = claudeRows([info("a", { priority: 5 }), info("b"), info("c", { priority: -3 })], [], null, NOW);
    expect(ranked.map((r) => r.rank)).toEqual([1, 2, 3]);
  });
});

describe("summary line", () => {
  test("matches the design's four cells", () => {
    const s = summarizeAccounts(rows(), NOW);
    expect(s.usable).toEqual({ n: 3, of: 7, near: 1 });
    expect(s.nextReset && [formatResetDateTime(s.nextReset.at, ZONE), s.nextReset.account, s.nextReset.window]).toEqual(["Sat 26 Dec 00:15", "Studio", "5-hour"]);
    expect(s.freeResets && [s.freeResets.count, s.freeResets.accounts, formatDay(s.freeResets.firstEndsAt, ZONE)]).toEqual([4, 3, "Thu 31 Dec"]);
    expect(s.needsYou.map((n) => [n.name, n.reason])).toEqual([["Old Pro", "sign-in"], ["Team B", "usage"]]);
  });

  test("no accounts: nothing usable, no next reset, nothing needed", () => {
    expect(summarizeAccounts([], NOW)).toEqual({ usable: { n: 0, of: 0, near: 0 }, nextReset: null, freeResets: null, needsYou: [] });
  });

  test("a reset already passed is never the next one", () => {
    const r = claudeRows([info("x")], [usage("x", { session: bucket(50, "2026-12-25 20:00", 5) })], null, NOW);
    expect(summarizeAccounts(r, NOW).nextReset).toBeNull();
  });
});

describe("edges", () => {
  test("usage never read reads as unknown, not ready", () => {
    expect(claudeRows([info("x")], [], null, NOW)[0].state).toBe("unknown");
  });

  test("expired token: refused only without a refresh token", () => {
    const past = Math.floor(NOW / 1000) - 60;
    expect(claudeNeedsSignIn(info("x", { expiresAt: past, hasRefreshToken: true }), NOW)).toBe(false);
    expect(claudeNeedsSignIn(info("x", { expiresAt: past, hasRefreshToken: false }), NOW)).toBe(true);
  });

  test("plan names", () => {
    expect(claudePlan(info("x", { expiresAt: null }))).toBe("API key");
    expect(claudePlan(info("x", { profileData: { organization: { rate_limit_tier: "default_claude_max_20x" } } }))).toBe("Max 20x");
    expect(claudePlan(info("x", { profileData: { account: { has_claude_pro: true } } }))).toBe("Pro");
  });

  test("a cap set below 100 rides on its window", () => {
    const r = claudeRows([info("x", { usageCaps: { weekly: 90 } })], [usage("x", { weekly: bucket(50, "2026-12-30 16:00") })], null, NOW)[0];
    expect(r.windows[0]).toMatchObject({ key: "week", capPct: 90 });
  });
});
