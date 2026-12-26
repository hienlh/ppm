/**
 * The Daily guard block of an account card (ppm/232): one component for Claude, Codex and Antigravity, drawn from the
 * server's own reading (`usage.dailyGuard`). The browser works nothing out, so the same answer reads the same in any
 * zone, and a card whose answer has no `dailyGuard` shows no block at all.
 */
import { afterAll, describe, expect, it } from "bun:test";
import { readFileSync } from "node:fs";
import { installDom, mount, uninstallDom } from "./helpers/react-dom";

installDom();
const { act } = await import("react");
const { DailyGuardRow } = await import("../../src/web/components/settings/accounts/daily-guard-row");
const { AccountCard } = await import("../../src/web/components/settings/accounts/account-card");
const shared = await import("../../src/shared/daily-guard");

afterAll(uninstallDom);

const guard = (over: Partial<import("../../src/shared/daily-guard").DailyGuardUsage> = {}) => ({
  enabled: true, day: 1, cap: 0.2, used: 0.08, blocked: false, message: "Daily guard reached: 8% used; weekday 1/5 allows 20%.", ...over,
});

describe("DailyGuardRow", () => {
  it("says the weekday and the day's cap while the account is under it", async () => {
    const view = await mount(<DailyGuardRow guard={guard()} onToggle={() => {}} />);
    expect(view.container.textContent).toContain("Daily guard");
    expect(view.container.textContent).toContain("Weekday 1/5, 20% daily cap");
    expect(view.container.textContent).not.toContain("New turns paused");
    await view.unmount();
  });

  it("goes red and says turns are paused only when the switch is on and the cap is reached", async () => {
    const on = await mount(<DailyGuardRow guard={guard({ blocked: true, used: 0.3 })} />);
    expect(on.container.textContent).toContain("30% used / 20% daily cap. New turns paused.");
    expect(on.container.querySelector(".border-error\\/40")).not.toBeNull();
    await on.unmount();
    const off = await mount(<DailyGuardRow guard={guard({ blocked: true, enabled: false, used: 0.3 })} />);
    expect(off.container.textContent).not.toContain("New turns paused");
    expect(off.container.querySelector(".border-error\\/40")).toBeNull();
    await off.unmount();
  });

  it("calls the toggle from the switch, named by what it will do", async () => {
    let clicks = 0;
    const view = await mount(<DailyGuardRow guard={guard({ enabled: false })} onToggle={() => { clicks++; }} />);
    const sw = view.container.querySelector('[aria-label="Enable Daily guard"]') as HTMLElement;
    expect(sw).not.toBeNull();
    await act(async () => sw.click());
    expect(clicks).toBe(1);
    await view.unmount();
    const on = await mount(<DailyGuardRow guard={guard()} onToggle={() => {}} />);
    expect(on.container.querySelector('[aria-label="Disable Daily guard"]')).not.toBeNull();
    await on.unmount();
  });

  it("names both Antigravity groups when the server reads both", async () => {
    const view = await mount(
      <DailyGuardRow guard={guard({ groups: { gemini: { ...guard(), used: 0.4 }, claudeGpt: { ...guard(), used: 0.1 } } })} />,
    );
    expect(view.container.textContent).toContain("Gemini: weekday 1/5, 20% daily cap, 40% used");
    expect(view.container.textContent).toContain("Claude and GPT: weekday 1/5, 20% daily cap, 10% used");
    expect(view.container.querySelector(".border-error\\/40")).toBeNull();
    await view.unmount();
  });

  it("goes red and says which group is paused when only the Claude and GPT group is held", async () => {
    const view = await mount(
      <DailyGuardRow guard={guard({ groups: { gemini: { ...guard(), used: 0.1 }, claudeGpt: { ...guard(), used: 0.7, cap: 0.6, blocked: true } } })} />,
    );
    expect(view.container.textContent).toContain("Claude and GPT: 70% used / 60% daily cap. Paused.");
    expect(view.container.textContent).toContain("Gemini: weekday 1/5, 20% daily cap, 10% used");
    expect(view.container.textContent).not.toContain("New turns paused");
    expect(view.container.querySelector(".border-error\\/40")).not.toBeNull();
    await view.unmount();
  });

  it("goes red for a single held group, and not when the guard is off", async () => {
    const one = await mount(<DailyGuardRow guard={guard({ groups: { claudeGpt: { ...guard(), blocked: true, used: 0.5 } } })} />);
    expect(one.container.textContent).toContain("Claude and GPT: 50% used / 20% daily cap. Paused.");
    expect(one.container.querySelector(".border-error\\/40")).not.toBeNull();
    await one.unmount();
    const off = await mount(<DailyGuardRow guard={guard({ enabled: false, groups: { claudeGpt: { ...guard(), enabled: false, blocked: true, used: 0.5 } } })} />);
    expect(off.container.textContent).not.toContain("Paused");
    expect(off.container.querySelector(".border-error\\/40")).toBeNull();
    await off.unmount();
  });

  it("explains itself the same way for every provider and no longer talks of UTC", () => {
    expect(shared.DAILY_GUARD_HELP).toContain("00:00 by the server's calendar");
    expect(shared.DAILY_GUARD_HELP).not.toContain("UTC");
    expect(shared.DAILY_GUARD_HELP).not.toContain("reset time");
  });
});

describe("the card", () => {
  const entry = { accountId: "a", accountLabel: "Lan", accountStatus: "active", isOAuth: true, usage: {} } as never;

  it("draws the block from the server's reading and from nothing else", async () => {
    const with_ = await mount(<AccountCard entry={entry} isActive={false} dailyGuard={guard()} onDailyGuardToggle={() => {}} />);
    expect(with_.container.textContent).toContain("Weekday 1/5, 20% daily cap");
    await with_.unmount();
    const without = await mount(<AccountCard entry={entry} isActive={false} />);
    expect(without.container.textContent).not.toContain("Daily guard");
    await without.unmount();
  });
});

describe("the three sections", () => {
  const read = (name: string) => readFileSync(new URL(`../../src/web/components/settings/accounts/${name}`, import.meta.url), "utf8");

  it("draw the one row from usage.dailyGuard and keep no copy of the sum", () => {
    for (const file of ["codex-accounts-section.tsx", "antigravity-accounts-section.tsx"]) {
      const text = read(file);
      expect(text).toContain("DailyGuardRow");
      expect(text).toContain(".dailyGuard");
      expect(text).not.toContain("dailyGuardState");
      expect(text).not.toContain("UTC weekdays");
    }
    // The Claude table reads it per row from that row's usage entry (`entryOf(row)?.usage.dailyGuard`).
    expect(read("claude-accounts-section.tsx")).toContain("usage.dailyGuard");
    expect(read("account-card.tsx")).not.toContain("UTC weekdays");
    expect(Object.keys(shared)).not.toContain("dailyGuardState");
  });
});
