import { describe, expect, test } from "bun:test";
import { codexRows } from "../../src/web/lib/accounts-view/codex-account-rows";
import { antigravityRows } from "../../src/web/lib/accounts-view/antigravity-account-rows";
import type { CodexAccount } from "../../src/web/components/settings/accounts/use-codex-accounts";
import { NOW, bucket, local } from "./accounts-view-fixtures";

const codex = (id: string, over: Partial<CodexAccount> = {}): CodexAccount => ({ id, label: id, type: "chatgpt", planType: "business", status: "active", ...over });

describe("codex rows", () => {
  test("weekly-only plan shows only the weekly window; an unread account keeps both as no reading", () => {
    const rows = codexRows([codex("kim", { planType: "plus" }), codex("new")], {
      kim: { sevenDay: 0.31, weekly: bucket(31, "2026-12-29 10:00"), lastFetchedAt: "2026-12-25T16:09:40Z" },
    }, null, NOW);
    expect(rows[0].windows.map((w) => [w.key, w.usedPct])).toEqual([["week", 31]]);
    expect(rows[0].state).toBe("ready");
    expect(rows[1].windows.map((w) => [w.key, w.usedPct])).toEqual([["5h", null], ["week", null]]);
    expect(rows[1].state).toBe("unknown");
  });

  test("a full 5-hour window holds the account until it refills, and its credit is listed", () => {
    const [r] = codexRows([codex("sam")], {
      sam: { fiveHour: 1, sevenDay: 0.94, session: bucket(100, "2026-12-26 01:20", 5), weekly: bucket(94, "2026-12-31 08:00"),
        resetCredits: { available: 1, nextExpiresAt: local("2027-01-06 12:00"), title: "Full reset", nextCreditId: "c1" } },
    }, null, NOW);
    expect(r.state).toBe("held");
    expect(r.holdUntil).toBe(local("2026-12-26 01:20"));
    expect(r.freeResets).toEqual([{ kind: "Full reset", left: 1, endsAt: local("2027-01-06 12:00"), usableNow: true, grantId: "c1" }]);
  });

  test("signed out, switched off, API key, and no rename or priority", () => {
    const rows = codexRows([codex("a", { signedOut: true }), codex("b", { status: "disabled" }), codex("c", { type: "apikey" })], {}, "c", NOW);
    // An API key has no windows to read: that is normal for it, not something the user must fix.
    expect(rows.map((r) => r.state)).toEqual(["relogin", "off", "ready"]);
    expect(rows[2].plan).toBe("API key");
    expect(rows[2].capabilities.signIn).toBe(false);
    expect(rows[2].isNext).toBe(true);
    expect(rows[0].capabilities.rename || rows[0].capabilities.priority).toBe(false);
    expect(rows[0].rank).toBeUndefined();
  });

  test("a credit hold past its end no longer holds", () => {
    const past = Math.floor(NOW / 1000) - 60;
    const [r] = codexRows([codex("h", { creditHold: { incidentId: "i", reason: "usage", until: past, at: past - 100 } })], {
      h: { sevenDay: 0.2, weekly: bucket(20, "2026-12-29 10:00"), lastFetchedAt: "2026-12-25T16:09:40Z" },
    }, null, NOW);
    expect(r.state).toBe("ready");
  });
});

describe("antigravity rows", () => {
  const acct = { id: "g", label: "Google", status: "active" as const };

  test("Gemini windows lead, other model groups follow", () => {
    const [r] = antigravityRows([acct], {
      g: { lastFetchedAt: "2026-12-25T16:09:00Z", session: bucket(22, "2026-12-26 02:00", 5), weekly: bucket(47, "2026-12-27 18:00"),
        weeklyScoped: [{ ...bucket(10, "2026-12-27 18:00"), label: "Claude and GPT models · Weekly", group: "Claude and GPT models" }] },
    }, "g", NOW);
    expect(r.windows.map((w) => [w.label, w.usedPct])).toEqual([["Gemini · 5-hour", 22], ["Gemini · Weekly", 47], ["Claude and GPT models · Weekly", 10]]);
    expect(r.state).toBe("ready");
    expect(r.isNext).toBe(true);
  });

  test("a refused Google sign-in reads as sign in again; an old reading as unknown", () => {
    const rows = antigravityRows([{ ...acct, authFailed: true }, { ...acct, id: "old" }], {
      old: { lastFetchedAt: "2026-12-25T15:00:00Z", weekly: bucket(30, "2026-12-27 18:00") },
    }, null, NOW);
    expect(rows.map((r) => r.state)).toEqual(["relogin", "unknown"]);
    expect(rows[1].usageError).toBeTruthy();
  });
});
