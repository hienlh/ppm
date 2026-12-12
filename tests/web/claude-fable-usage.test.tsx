/**
 * Settings → Accounts → Claude: the Fable line beside an account's free resets. It shows Fable's own weekly use and
 * reset time, and how much of the weekly limit a Fable reset gives back (the grant's
 * `percentUsed.seven_day_overage_included`), or says it cannot tell when the usage read has no such number.
 */
import { afterAll, describe, expect, it } from "bun:test";
import { installDom, mount, uninstallDom } from "./helpers/react-dom";

installDom();
const { fableResetLine, fableUsage } = await import("../../src/web/components/settings/accounts/claude-fable-usage");
const { ClaudeFableUsageLine } = await import("../../src/web/components/settings/accounts/claude-fable-usage-line");

afterAll(uninstallDom);

const bucket = { label: "Fable", utilization: 0.42, resetsAt: "2026-12-14T07:00:00Z", resetsInMinutes: null, resetsInHours: 40, windowHours: 168 };
const grant = (resetsLeft: number, percentUsed: Record<string, number>) => ({
  id: `g${resetsLeft}`, label: "Fable reset", kind: "fable" as const, resetsLeft, resetsTotal: 2, clears: ["seven_day_overage_included"],
  givesBackWeekly: true, paused: false, usableNow: true, useRequiresLimit: false, blocking: [], percentUsed,
});
const resets = (...grants: ReturnType<typeof grant>[]) => ({ grants, atLimit: false, exhausted: [] });

describe("fableUsage", () => {
  it("reads Fable's own limit and what its resets give back", () => {
    const f = fableUsage({ weeklyScoped: [bucket], limitResets: resets(grant(2, { seven_day_overage_included: 31.4, five_hour: 80 }), grant(1, {})) });
    expect(f).toEqual({ percentUsed: 42, resetsAt: "2026-12-14T07:00:00Z", resetsLeft: 3, givesBack: 31 });
    expect(fableResetLine(f!)).toBe("A Fable reset gives back ~31% of your weekly limit.");
  });

  it("says it cannot tell when no grant carries the number", () => {
    const f = fableUsage({ weeklyScoped: [bucket], limitResets: resets(grant(1, { five_hour: 80 })) })!;
    expect(f.givesBack).toBeNull();
    expect(fableResetLine(f)).toBe("Can't tell how much a Fable reset gives back: the usage read has no number for it.");
  });

  it("has no reset line without Fable resets, and nothing at all without Fable", () => {
    expect(fableResetLine(fableUsage({ weeklyScoped: [bucket] })!)).toBeNull();
    expect(fableUsage({ weeklyScoped: [{ ...bucket, label: "Opus" }] })).toBeNull();
    expect(fableUsage({ limitResets: resets(grant(0, { seven_day_overage_included: 9 })) })).toBeNull();
  });
});

describe("ClaudeFableUsageLine", () => {
  it("shows the percentage, the reset and the give-back", async () => {
    const { container, unmount } = await mount(<ClaudeFableUsageLine usage={{ weeklyScoped: [bucket], limitResets: resets(grant(1, { seven_day_overage_included: 31 })) }} />);
    const text = container.querySelector('[data-testid="fable-usage"]')?.textContent ?? "";
    expect(text).toContain("42% used");
    expect(text).toContain("resets");
    expect(container.querySelector('[data-testid="fable-reset-gives-back"]')?.textContent).toBe("A Fable reset gives back ~31% of your weekly limit.");
    await unmount();
  });

  it("renders nothing for an account with no Fable", async () => {
    const { container, unmount } = await mount(<ClaudeFableUsageLine usage={{}} />);
    expect(container.querySelector('[data-testid="fable-usage"]')).toBeNull();
    await unmount();
  });
});
