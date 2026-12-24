/**
 * Settings → Accounts usage caps: the cap a borrowed account may be spent to. The server decides (`usage_caps.rs`);
 * these check that the card says what the server reported, that the dialog sends whole numbers 1–100 and nothing else,
 * that a capped account cannot be picked in the chat's Switch account view, and that the chat's stop bar names the
 * refusal and links to Accounts.
 */
import { afterAll, describe, expect, it } from "bun:test";
import { installDom, mount, uninstallDom } from "./helpers/react-dom";

installDom();
const { act } = await import("react");
const caps = await import("../../src/shared/account-usage-caps");
const { CapReachedChip, AccountUsageCapsRow } = await import("../../src/web/components/settings/accounts/account-usage-caps");
const { AccountUsageCapsDialog } = await import("../../src/web/components/settings/accounts/account-usage-caps-dialog");
const { AccountUsageBar } = await import("../../src/web/components/settings/accounts/account-bucket-row");
const { claudeSwitchAccount, codexSwitchAccount } = await import("../../src/web/lib/chat-account-switch");
const { describeTurnStop, isAccountsCappedStop } = await import("../../src/shared/turn-stop");
const { TurnStopBar } = await import("../../src/web/components/chat/turn-stop-bar");

afterAll(uninstallDom);

const block = (over: Partial<import("../../src/shared/account-usage-caps").CapBlock> = {}) => ({
  window: "weekly" as const, cap: 95, used: 96, projected: 96, rate: null, ageMinutes: 2, early: false,
  resetsAt: "2026-12-14T07:00:00Z", message: "Lan: weekly cap 95% (96% used, back Mon 07:00)", ...over,
});

describe("cap helpers", () => {
  it("reads a cap as 100 unless it is a whole number from 1 to 100", () => {
    expect(caps.capOf({ weekly: 95 }, "weekly")).toBe(95);
    expect(caps.capOf({ weekly: 0 }, "weekly")).toBe(100);
    expect(caps.capOf({ weekly: 95.5 }, "weekly")).toBe(100);
    expect(caps.capOf(undefined, "session")).toBe(100);
    expect(caps.hasAnyCap({ fable: 90 }, ["session", "weekly"])).toBe(false);
  });

  it("accepts only whole numbers 1–100 in the dialog", () => {
    for (const ok of ["1", "95", "100", " 80 "]) expect(caps.capInputError(ok)).toBe("");
    for (const bad of ["0", "101", "95.5", "", "abc", "-5"]) expect(caps.capInputError(bad)).not.toBe("");
  });

  it("names only the windows that are capped", () => {
    expect(caps.capSummary({ session: 95, weekly: 90 }, ["session", "weekly"])).toBe("5-hour 95% · Weekly 90%");
    expect(caps.capSummary({ fable: 80 }, ["session", "weekly"])).toBeNull();
  });

  it("explains an early hold with the reading's age and rate", () => {
    const text = caps.capHeldBackText(block({ early: true, used: 91, rate: 0.6, ageMinutes: 4, resetsAt: null }));
    expect(text).toBe("Held back from new turns early. 91% read 4 min ago, rising about 0.6%/min.");
    expect(caps.capChipText(block({ early: true }))).toBe("Near cap · 95%");
    expect(caps.capChipText(block())).toBe("Cap reached · 95%");
  });
});

describe("account card", () => {
  it("refreshes one account and explains unknown usage and duplicate identity", async () => {
    const { AccountCard } = await import("../../src/web/components/settings/accounts/account-card");
    let clicks=0;
    const view=await mount(<AccountCard entry={{accountId:"new",accountLabel:"Alex Nxsys",accountStatus:"active",isOAuth:true,usage:{}} as never}
      accountInfo={{email:"alex@example.test",sameAccountAs:[{id:"old",label:"Alex"}],usageCooldownSeconds:120} as never}
      isActive={false} onRefreshUsage={() => {clicks++;}} />);
    expect(view.container.textContent).toContain("Usage unknown - fallback under lowest-usage rotation");
    expect(view.container.textContent).toContain("Same Claude account as Alex");
    expect(view.container.textContent).toContain("alex@example.test");
    expect(view.container.textContent).toContain("Retry in 2 min");
    const refresh=Array.from(view.container.querySelectorAll("button")).find(b=>b.textContent?.includes("Refresh usage"))!;
    await act(async()=>refresh.click());
    expect(clicks).toBe(1);
    await view.unmount();
  });

  it("explains usage rate limits and offers the elapsed-reset retry", async () => {
    const { AccountCard } = await import("../../src/web/components/settings/accounts/account-card");
    const view = await mount(<AccountCard entry={{accountId:"early",accountLabel:"Alex",accountStatus:"active",isOAuth:true,usage:{}} as never}
      accountInfo={{usageCooldownSeconds:3600,usageCooldownSource:"usage_endpoint",usageEarlyRetryAvailable:true} as never} isActive={false} />);
    expect(view.container.textContent).toContain("Usage reads are rate-limited; this does not mean chat quota is exhausted.");
    expect(view.container.textContent).toContain("Reset time passed: Refresh can try once now.");
    expect(view.container.textContent).not.toContain("Retry in 60 min");
    await view.unmount();
  });
  it("does not dismiss a message-probe 429 as unrelated to quota", async () => {
    const { AccountCard } = await import("../../src/web/components/settings/accounts/account-card");
    const view = await mount(<AccountCard entry={{accountId:"probe",accountLabel:"Alex",accountStatus:"active",isOAuth:true,usage:{}} as never}
      accountInfo={{usageCooldownSeconds:3600,usageCooldownSource:"message_probe"} as never} isActive={false} />);
    expect(view.container.textContent).toContain("this may be the account’s real usage limit");
    expect(view.container.textContent).not.toContain("this does not mean chat quota is exhausted");
    await view.unmount();
  });

  it("shows the chip, the held-back line and the caps row", async () => {
    const state = { blocked: block(), fableBlocked: null };
    const { container, unmount } = await mount(
      <div>
        <CapReachedChip state={state} />
        <AccountUsageCapsRow caps={{ session: 95, weekly: 95 }} state={state} windows={["session", "weekly"]} onEdit={() => {}} />
      </div>,
    );
    expect(container.querySelector('[data-testid="cap-reached-chip"]')?.textContent).toBe("Cap reached · 95%");
    expect(container.querySelector('[data-testid="cap-held-back"]')?.textContent).toStartWith("Held back from new turns.");
    expect(container.textContent).toContain("Usage caps 5-hour 95% · Weekly 95%");
    expect(container.textContent).toContain("Edit");
    await unmount();
  });

  it("says a Fable-only hold as such, and offers to set caps when none is set", async () => {
    const state = { blocked: null, fableBlocked: block({ window: "fable", cap: 90 }) };
    const { container, unmount } = await mount(
      <div>
        <CapReachedChip state={state} />
        <AccountUsageCapsRow caps={{}} state={state} windows={["session", "weekly", "fable"]} onEdit={() => {}} />
      </div>,
    );
    expect(container.querySelector('[data-testid="cap-reached-chip"]')?.textContent).toBe("Fable Cap reached · 90%");
    expect(container.querySelector('[data-testid="cap-held-back"]')?.textContent).toStartWith("Held back from Fable turns.");
    expect(container.textContent).toContain("No usage caps");
    expect(container.textContent).toContain("Set caps");
    await unmount();
  });

  it("warns about a cap with no figure to check it against, and does not call it reached", async () => {
    const unchecked = [{ window: "fable" as const, cap: 90, reason: "its last usage reading has no Fable weekly figure",
      message: "Lan: Fable weekly cap 90% is not checked: its last usage reading has no Fable weekly figure, so PPM may spend past it." }];
    const state = { blocked: null, fableBlocked: null, unchecked };
    expect(caps.capUncheckedLines(state)).toEqual([
      "Fable weekly cap 90% not checked: its last usage reading has no Fable weekly figure. PPM may spend past it.",
    ]);
    expect(caps.capUncheckedLines({ blocked: null, fableBlocked: null })).toEqual([]);
    // A Fable cap stays editable once the reading has no Fable bar.
    expect(caps.claudeCapWindows({}, { fable: 90 })).toEqual(["session", "weekly", "fable", "dailyWeek", "daily5h"]);
    expect(caps.claudeCapWindows({ weeklyScoped: [{ label: "Fable" }] }, {})).toEqual(["session", "weekly", "fable", "dailyWeek", "daily5h"]);
    expect(caps.claudeCapWindows({}, {})).toEqual(["session", "weekly", "dailyWeek", "daily5h"]);
    const { container, unmount } = await mount(
      <div>
        <CapReachedChip state={state} />
        <AccountUsageCapsRow caps={{ fable: 90 }} state={state} windows={["session", "weekly"]} />
      </div>,
    );
    expect(container.querySelector('[data-testid="cap-unchecked-chip"]')?.textContent).toBe("Cap not checked");
    expect(container.querySelector('[data-testid="cap-reached-chip"]')).toBeNull();
    expect(container.querySelector('[data-testid="cap-unchecked"]')?.textContent).toContain("Fable weekly cap 90% not checked");
    await unmount();
  });

  it("says when usage came from a message's headers, and why a read failed", async () => {
    const { AccountCard } = await import("../../src/web/components/settings/accounts/account-card");
    const read = { accountId: "t1", accountLabel: "Setup token", accountStatus: "active", isOAuth: true,
      usage: { lastFetchedAt: "2026-12-14T00:00:00.000Z", source: "rateLimitHeaders", session: { utilization: 0.42, resetsAt: "", resetsInMinutes: 0, resetsInHours: null, windowHours: 5 } } };
    const one = await mount(<AccountCard entry={read as never} isActive={false} />);
    expect(one.container.querySelector('[data-testid="usage-from-headers"]')?.textContent).toContain("1-year token");
    expect(one.container.querySelector('[data-testid="usage-read-error"]')).toBeNull();
    await one.unmount();
    const failed = { accountId: "t2", accountLabel: "Broken", accountStatus: "active", isOAuth: true, usage: {},
      usageError: { message: "Usage via message returned 401 with no rate-limit headers", at: "2026-12-14T00:00:00Z" } };
    const two = await mount(<AccountCard entry={failed as never} isActive={false} />);
    expect(two.container.querySelector('[data-testid="usage-read-error"]')?.textContent)
      .toBe("Usage could not be read: Usage via message returned 401 with no rate-limit headers");
    expect(two.container.textContent).not.toContain("No usage data yet");
    await two.unmount();
  });

  it("draws a tick on the bar at the cap, and none at 100", async () => {
    const { container, unmount } = await mount(
      <div>
        <AccountUsageBar label="Weekly" pct={96} cap={95} />
        <AccountUsageBar label="5-Hour" pct={40} cap={100} />
      </div>,
    );
    const ticks = container.querySelectorAll('[data-testid="usage-cap-tick"]');
    expect(ticks.length).toBe(1);
    expect((ticks[0] as HTMLElement).style.left).toBe("95%");
    expect(container.textContent).toContain("· cap 95%");
    await unmount();
  });
});

describe("caps dialog", () => {
  // The phone's bottom sheet: the desktop dialog is Radix, which needs a MutationObserver this DOM does not have; the
  // e2e opens that one in a real browser.
  it("sends whole numbers for the windows shown and refuses anything else", async () => {
    Object.defineProperty(window, "innerWidth", { value: 390, configurable: true });
    const sent: unknown[] = [];
    const { unmount } = await mount(
      <AccountUsageCapsDialog accountName="Lan" caps={{ weekly: 90 }} windows={["session", "weekly"]}
        onSave={async (c) => { sent.push(c); }} onCancel={() => {}} />,
    );
    const form = document.querySelector('[data-testid="account-usage-caps-dialog"]') as HTMLFormElement;
    expect(form).not.toBeNull();
    const buttons = () => Array.from(form.querySelectorAll("button"));
    const save = () => buttons().find((b) => b.textContent?.includes("Save"))!;
    // The session field: press the 95% preset in its row.
    const firstRowPreset = buttons().find((b) => b.textContent === "95%")!;
    await act(async () => { firstRowPreset.click(); });
    await act(async () => { save().click(); });
    expect(sent).toEqual([{ session: 95, weekly: 90 }]);

    const weekly = form.querySelector("#cap-weekly") as HTMLInputElement;
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
      setter.call(weekly, "101");
      weekly.dispatchEvent(new Event("input", { bubbles: true }));
    });
    expect(save().disabled).toBe(true);
    expect(form.textContent).toContain("Enter a whole number from 1 to 100");
    await unmount();
    Object.defineProperty(window, "innerWidth", { value: 1024, configurable: true });
  });
});

describe("daily caps", () => {
  it("treats 100 as off for dailyWeek but as a real cap for daily5h, which may reach 1000", () => {
    expect(caps.isCapSet({ dailyWeek: 100 }, "dailyWeek")).toBe(false);
    expect(caps.isCapSet({ dailyWeek: 20 }, "dailyWeek")).toBe(true);
    expect(caps.isCapSet({ daily5h: 100 }, "daily5h")).toBe(true);
    expect(caps.isCapSet({ daily5h: 250 }, "daily5h")).toBe(true);
    expect(caps.isCapSet({}, "daily5h")).toBe(false);
    expect(caps.isCapSet({ daily5h: 1001 }, "daily5h")).toBe(false);
    expect(caps.hasAnyCap({ daily5h: 100 })).toBe(true);
    expect(caps.capInputError("250", "daily5h")).toBe("");
    expect(caps.capInputError("", "daily5h")).toBe("");
    expect(caps.capInputError("1001", "daily5h")).toBe("Enter a whole number from 1 to 1000");
    expect(caps.capInputError("250", "dailyWeek")).toBe("Enter a whole number from 1 to 100");
    expect(caps.capInputError("", "dailyWeek")).not.toBe("");
    expect(caps.capPatchValue("", "daily5h")).toBeNull();
    expect(caps.capPatchValue(" 150 ", "daily5h")).toBe(150);
    expect(caps.capSummary({ dailyWeek: 20, daily5h: 100 }, ["session", "dailyWeek", "daily5h"])).toBe("Weekly per day 20% · 5-hour per day 100%");
  });

  it("says what today has spent against each daily cap", () => {
    expect(caps.capTodayText({ blocked: null, fableBlocked: null, dailyUsed: { dailyWeek: 12.5, daily5h: 140 } })).toBe("Today: 12.5% of weekly · 140% of 5-hour");
    expect(caps.capTodayText({ blocked: null, fableBlocked: null, dailyUsed: { dailyWeek: null, daily5h: null } })).toBeNull();
    expect(caps.capTodayText({ blocked: null, fableBlocked: null })).toBeNull();
  });

  it("sends null for an empty daily5h field and the typed numbers for the rest", async () => {
    Object.defineProperty(window, "innerWidth", { value: 390, configurable: true });
    const sent: unknown[] = [];
    const { unmount } = await mount(
      <AccountUsageCapsDialog accountName="Lan" caps={{ dailyWeek: 20 }} windows={["weekly", "dailyWeek", "daily5h"]}
        onSave={async (c) => { sent.push(c); }} onCancel={() => {}} />,
    );
    const form = document.querySelector('[data-testid="account-usage-caps-dialog"]') as HTMLFormElement;
    expect((form.querySelector("#cap-daily5h") as HTMLInputElement).value).toBe("");
    expect((form.querySelector("#cap-dailyWeek") as HTMLInputElement).value).toBe("20");
    const save = () => Array.from(form.querySelectorAll("button")).find((b) => b.textContent?.includes("Save"))!;
    await act(async () => { save().click(); });
    expect(sent).toEqual([{ weekly: 100, dailyWeek: 20, daily5h: null }]);
    await unmount();
    // The dialog stays "saving" until its parent closes it, so a second save needs a fresh one.
    const again = await mount(
      <AccountUsageCapsDialog accountName="Lan" caps={{ daily5h: 100 }} windows={["daily5h"]}
        onSave={async (c) => { sent.push(c); }} onCancel={() => {}} />,
    );
    const form2 = document.querySelector('[data-testid="account-usage-caps-dialog"]') as HTMLFormElement;
    expect((form2.querySelector("#cap-daily5h") as HTMLInputElement).value).toBe("100");
    const five = form2.querySelector("#cap-daily5h") as HTMLInputElement;
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
      setter.call(five, "250");
      five.dispatchEvent(new Event("input", { bubbles: true }));
    });
    const save2 = Array.from(form2.querySelectorAll("button")).find((b) => b.textContent?.includes("Save"))!;
    await act(async () => { save2.click(); });
    expect(sent[1]).toEqual({ daily5h: 250 });
    await again.unmount();
    Object.defineProperty(window, "innerWidth", { value: 1024, configurable: true });
  });
});

describe("chat", () => {
  it("refuses a switch onto a capped account", () => {
    const entry = { accountId: "a1", accountLabel: "Lan", accountStatus: "active", isOAuth: true, usage: { weekly: { utilization: 0.96 } } };
    const info = { id: "a1", status: "active", hasRefreshToken: true, capState: { blocked: block(), fableBlocked: null } };
    expect(claudeSwitchAccount(entry as never, info as never).refusal).toBe("At its 95% weekly cap");
    const codex = codexSwitchAccount({ id: "c1", label: "Plus", type: "chatgpt", capState: { blocked: block({ window: "session", cap: 80 }), fableBlocked: null } }, {}, null);
    expect(codex.refusal).toBe("At its 80% 5-hour cap");
    expect(claudeSwitchAccount(entry as never, { ...info, capState: { blocked: null, fableBlocked: null } } as never).refusal).toBeNull();
  });

  it("names the capped accounts in the stop bar and links to Accounts", async () => {
    const stop = {
      message: "Every Claude account is at its usage cap.\nLan: weekly cap 95% (96% used, back Mon 07:00). Raise a cap in Settings → Accounts, or wait.",
      subtype: "error_accounts_capped", at: 1,
    };
    expect(isAccountsCappedStop(stop)).toBe(true);
    expect(describeTurnStop(stop).title).toBe("Every Claude account is at its usage cap");
    let opened = 0;
    const { container, unmount } = await mount(<TurnStopBar stop={stop} onContinue={() => {}} onOpenAccounts={() => { opened++; }} />);
    const bar = container.querySelector('[data-testid="turn-stop-bar"]')!;
    expect(bar.getAttribute("data-stop-kind")).toBe("accounts-capped");
    expect(bar.textContent).toContain("Lan: weekly cap 95%");
    const accounts = Array.from(bar.querySelectorAll("button")).find((b) => b.textContent?.includes("Accounts"))!;
    await act(async () => { accounts.click(); });
    expect(opened).toBe(1);
    await unmount();
  });
});
