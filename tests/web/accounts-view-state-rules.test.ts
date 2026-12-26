/**
 * The state rule follows how the router picks accounts (`choose` in claude_accounts.rs): only the 5-hour (at 95%)
 * and weekly (at 100%) windows hold a whole account; per-model limits stop their model only.
 */
import { describe, expect, test } from "bun:test";
import { claudeRows } from "../../src/web/lib/accounts-view/claude-account-rows";
import { antigravityRows } from "../../src/web/lib/accounts-view/antigravity-account-rows";
import { summarizeAccounts } from "../../src/web/lib/accounts-view/accounts-summary";
import { priorityForMove } from "../../src/web/lib/accounts-view/account-rank";
import { NOW, bucket, info, usage } from "./accounts-view-fixtures";

const one = (i: Parameters<typeof info>[1], u: Parameters<typeof usage>[1], over: Parameters<typeof usage>[2] = {}) =>
  claudeRows([info("x", i)], [usage("x", u, over)], null, NOW)[0];

describe("claude", () => {
  test("a full Fable weekly does not hold the account; a full weekly does", () => {
    const fableFull = one({}, { session: bucket(10, "2026-12-26 02:00", 5), weekly: bucket(40, "2026-12-30 16:00"), weeklyScoped: [{ ...bucket(100, "2026-12-30 16:00"), label: "Fable" }] });
    expect(fableFull.state).toBe("ready");
    expect(fableFull.holdUntil).toBeUndefined();
    expect(one({}, { weekly: bucket(100, "2026-12-30 16:00") }).state).toBe("held");
  });

  test("the 5-hour window holds at 95%, as the router does", () => {
    expect(one({}, { session: bucket(96, "2026-12-26 02:00", 5), weekly: bucket(40, "2026-12-30 16:00") }).state).toBe("held");
    expect(one({}, { session: bucket(94, "2026-12-26 02:00", 5), weekly: bucket(40, "2026-12-30 16:00") }).state).toBe("near");
  });

  test("an API key is ready, never 'needs you', and offers no export or refresh", () => {
    const r = one({ expiresAt: null }, {}, { isOAuth: false, usage: {} });
    expect(r.state).toBe("ready");
    expect(summarizeAccounts([r], NOW).needsYou).toEqual([]);
    expect([r.capabilities.export, r.capabilities.refreshOne]).toEqual([false, false]);
  });

  test("an account parked after a limit is held until then, and its switch is locked", () => {
    const until = Math.floor(NOW / 1000) + 3600;
    const r = one({ status: "cooldown", cooldownUntil: until }, { weekly: bucket(40, "2026-12-30 16:00") });
    expect(r.state).toBe("held");
    expect(r.holdUntil).toBe(new Date(until * 1000).toISOString());
    expect(r.switchLocked).toBeTruthy();
  });

  test("one failed read with a fresh reading stays ready and says why; an old one is unknown", () => {
    const fresh = one({}, { weekly: bucket(40, "2026-12-30 16:00") }, { usageError: { message: "429", at: "2026-12-25T16:09:00Z" } });
    expect(fresh.state).toBe("ready");
    expect(fresh.usageError).toBe("Last usage read failed: 429");
    const old = one({}, { lastFetchedAt: "2026-12-25T14:00:00Z", weekly: bucket(40, "2026-12-30 16:00") }, { usageError: { message: "429", at: "2026-12-25T16:09:00Z" } });
    expect(old.state).toBe("unknown");
  });

  test("a window whose refill time passed starts over at 0%", () => {
    const r = one({}, { session: bucket(90, "2026-12-25 22:00", 5), weekly: bucket(30, "2026-12-30 16:00") });
    expect(r.windows[0].usedPct).toBe(0);
    expect(r.state).toBe("ready");
  });
});

describe("antigravity", () => {
  const acct = { id: "g", label: "Google", status: "active" as const };
  const read = (gemWeek: number, otherWeek: number) => ({
    lastFetchedAt: "2026-12-25T16:09:00Z",
    session: bucket(10, "2026-12-26 02:00", 5),
    weekly: bucket(gemWeek, "2026-12-27 18:00"),
    weeklyScoped: [{ ...bucket(otherWeek, "2026-12-27 19:00"), label: "Claude and GPT models · Weekly", group: "Claude and GPT models" }],
  });

  test("one model group full still serves the other; both full holds the account", () => {
    expect(antigravityRows([acct], { g: read(100, 20) }, null, NOW)[0].state).toBe("near");
    const both = antigravityRows([acct], { g: read(100, 100) }, null, NOW)[0];
    expect(both.state).toBe("held");
    expect(both.holdUntil).toBeTruthy();
  });

  test("a cap holding only the Gemini group does not hold the account", () => {
    const capState = { groups: { gemini: { blocked: { window: "weekly" as const, cap: 80, used: 85, projected: 85, rate: null, ageMinutes: 1, early: false, resetsAt: null, message: "Gemini weekly cap reached" }, fableBlocked: null } } };
    expect(antigravityRows([{ ...acct, capState }], { g: read(50, 20) }, null, NOW)[0].state).toBe("ready");
  });

  test("the local ~/.gemini sign-in cannot be removed or signed in again here", () => {
    const [r] = antigravityRows([{ ...acct, id: "default" }], { default: read(10, 10) }, null, NOW);
    expect([r.capabilities.remove, r.capabilities.signIn]).toEqual([false, false]);
    expect(r.plan).toBe("~/.gemini");
  });
});

test("moving up past the top of the server's range shares the leader's rank", () => {
  expect(priorityForMove([{ id: "a", priority: 100 }, { id: "b", priority: 0 }], "b", "up", { min: -100, max: 100 })).toBe(100);
});
