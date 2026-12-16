/**
 * The usage-limit banner over the composer (ppm/152): from 75% of any window, the reset time,
 * View usage, a Switch when another account has room, and × until that window resets.
 */
import { afterAll, afterEach, beforeEach, describe, expect, it, spyOn } from "bun:test";
import { installDom, uninstallDom, mount, click, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(() => uninstallDom());

const lib = await import("../../src/web/lib/usage-limit-banner");
const { UsageLimitBanner } = await import("../../src/web/components/chat/usage-limit-banner");
const { api } = await import("../../src/web/lib/api-client");

const NOW = Date.parse("2026-12-15T03:00:00Z");
const WEEK_RESET = "2026-12-16T05:00:00Z";
const FIVE_RESET = "2026-12-15T06:00:00Z";
const keyOf = (k: "five_hour" | "week") => lib.dismissKey("claude", "acc1", k);

describe("chatLimitWindows", () => {
  it("reads both windows of the chat's account", () => {
    const w = lib.chatLimitWindows({
      usageInfo: { fiveHour: 0.4, sevenDay: 0.76, fiveHourResetsAt: FIVE_RESET, sevenDayResetsAt: WEEK_RESET, activeAccountId: "acc1" },
      providerId: "claude", model: null, pickedAccountId: null, now: NOW,
    });
    expect(w).toEqual([
      { key: "five_hour", pct: 40, resetsAt: FIVE_RESET },
      { key: "week", pct: 76, resetsAt: WEEK_RESET },
    ]);
  });
  it("says nothing while the chat moves to an account whose figures have not arrived", () => {
    expect(lib.chatLimitWindows({
      usageInfo: { sevenDay: 0.9, activeAccountId: "acc1" }, providerId: "claude", model: null, pickedAccountId: "acc2",
    })).toEqual([]);
  });
});

describe("bannerWindow", () => {
  const five = { key: "five_hour" as const, pct: 80, resetsAt: FIVE_RESET };
  const week = { key: "week" as const, pct: 76, resetsAt: WEEK_RESET };
  it("is quiet below 75%", () => {
    expect(lib.bannerWindow([{ ...week, pct: 74 }], {}, keyOf)).toBeNull();
  });
  it("warns about the fullest window, the weekly one on a tie", () => {
    expect(lib.bannerWindow([five, week], {}, keyOf)).toEqual(five);
    expect(lib.bannerWindow([{ ...five, pct: 76 }, week], {}, keyOf)).toEqual(week);
  });
  it("stays hidden for the period it was dismissed in, and comes back with the next", () => {
    const dismissed = { [keyOf("week")]: WEEK_RESET };
    expect(lib.bannerWindow([week], dismissed, keyOf)).toBeNull();
    expect(lib.bannerWindow([{ ...week, resetsAt: "2026-12-23T05:00:00Z" }], dismissed, keyOf)).not.toBeNull();
  });
});

describe("bannerText", () => {
  it("names the window and when it resets", () => {
    const t = lib.bannerText({ key: "week", pct: 76, resetsAt: WEEK_RESET }, NOW);
    expect(t.used).toBe("You've used 76% of your weekly limit");
    expect(t.resets).toMatch(/^resets /);
  });
  it("says hit at 100%", () => {
    expect(lib.bannerText({ key: "five_hour", pct: 100, resetsAt: null }, NOW)).toEqual({ used: "You've hit your 5-hour limit", resets: null });
  });
});

describe("accountWithRoom", () => {
  const acc = (id: string, five: number | null, week: number | null, extra: object = {}) => ({
    id, label: id, plan: null, fiveHourPct: five, weekPct: week, fiveHourResetsAt: null, weekResetsAt: null,
    refusal: null, signedOut: false, ...extra,
  });
  it("picks another account below the threshold on both windows, most room first", () => {
    const list = [acc("acc1", 20, 80), acc("busy", 10, 90), acc("half", 50, 40), acc("free", 5, 10)];
    expect(lib.accountWithRoom(list, "acc1")?.id).toBe("free");
  });
  it("skips signed-out and refused accounts, and those with no figures", () => {
    const list = [acc("acc1", 20, 80), acc("out", 0, 0, { signedOut: true }), acc("no", 0, 0, { refusal: "x" }), acc("blank", null, null)];
    expect(lib.accountWithRoom(list, "acc1")).toBeNull();
  });
});

describe("<UsageLimitBanner>", () => {
  let view: Mounted | null = null;
  let spy: { mockRestore(): void } | null = null;
  beforeEach(() => {
    localStorage.clear();
    spy = spyOn(api, "get").mockImplementation((async () => []) as never);
  });
  afterEach(async () => {
    await view?.unmount();
    view = null;
    spy?.mockRestore();
  });

  const usage = { fiveHour: 0.2, sevenDay: 0.76, sevenDayResetsAt: WEEK_RESET, activeAccountId: "acc1" };

  it("shows the weekly notice with View usage, and × hides it until the reset", async () => {
    let opened = 0;
    view = await mount(<UsageLimitBanner usageInfo={usage} providerId="claude" model={null} pickedAccountId={null} onViewUsage={() => { opened += 1; }} />);
    const banner = document.querySelector("[data-usage-banner]");
    expect(banner?.textContent).toContain("You've used 76% of your weekly limit");
    const view_ = [...document.querySelectorAll("button")].find((b) => b.textContent === "View usage");
    await click(view_!);
    expect(opened).toBe(1);
    await click(document.querySelector("button[aria-label='Hide until this limit resets']"));
    expect(document.querySelector("[data-usage-banner]")).toBeNull();
    expect(lib.readDismissed()[lib.dismissKey("claude", "acc1", "week")]).toBe(WEEK_RESET);
  });

  it("offers to move the chat to an account that still has room", async () => {
    spy?.mockRestore();
    spy = spyOn(api, "get").mockImplementation((async (path: string) => {
      if (path === "/api/codex-accounts") {
        return { accounts: [{ id: "acc1", label: "Main", type: "chatgpt" }, { id: "acc2", label: "Spare", type: "chatgpt" }] };
      }
      if (path === "/api/codex-accounts/usage") return { acc1: { fiveHour: 0.2, sevenDay: 0.9 }, acc2: { fiveHour: 0.05, sevenDay: 0.1 } };
      return [];
    }) as never);
    const picks: string[] = [];
    view = await mount(<UsageLimitBanner
      usageInfo={{ ...usage, sevenDay: 0.9 }} providerId="codex" model={null} pickedAccountId={null}
      onViewUsage={() => {}} onSwitchAccount={async (id) => { picks.push(id); return null; }}
    />);
    await new Promise((r) => setTimeout(r, 0));
    await view.rerender?.(<UsageLimitBanner
      usageInfo={{ ...usage, sevenDay: 0.9 }} providerId="codex" model={null} pickedAccountId={null}
      onViewUsage={() => {}} onSwitchAccount={async (id) => { picks.push(id); return null; }}
    />);
    const sw = [...document.querySelectorAll("button")].find((b) => b.textContent?.includes("Switch to Spare"));
    expect(sw).toBeDefined();
    await click(sw!);
    expect(picks).toEqual(["acc2"]);
  });

  it("wraps the buttons under the text when the banner is narrow, × staying top right (ppm/185)", async () => {
    spy?.mockRestore();
    spy = spyOn(api, "get").mockImplementation((async (path: string) => {
      if (path === "/api/codex-accounts") {
        return { accounts: [{ id: "acc1", label: "Main", type: "chatgpt" }, { id: "acc2", label: "Thawng Hoof 2 (Nxsys)", type: "chatgpt" }] };
      }
      if (path === "/api/codex-accounts/usage") return { acc1: { fiveHour: 0.2, sevenDay: 0.99 }, acc2: { fiveHour: 0.05, sevenDay: 0.1 } };
      return [];
    }) as never);
    const banner = () => <UsageLimitBanner
      usageInfo={{ ...usage, sevenDay: 0.99 }} providerId="codex" model={null} pickedAccountId={null}
      onViewUsage={() => {}} onSwitchAccount={async () => null}
    />;
    view = await mount(banner());
    await new Promise((r) => setTimeout(r, 0));
    await view.rerender?.(banner());
    const root = document.querySelector("[data-usage-banner]")!;
    // The row does not center children vertically across a wrapped second line.
    expect(root.className).toContain("items-start");
    // Text and buttons sit in one wrapping box; the text keeps a basis of its own instead of being squeezed.
    const body = root.querySelector("[data-usage-banner-body]")!;
    expect(body.parentElement).toBe(root as HTMLElement);
    expect(body.className.split(" ")).toEqual(expect.arrayContaining(["flex-wrap", "min-w-0", "flex-1"]));
    const text = body.querySelector("p")!;
    expect(text.className.split(" ")).toEqual(expect.arrayContaining(["flex-1", "basis-[18rem]", "min-w-0"]));
    expect(text.textContent).toContain("You've used 99% of your weekly limit");
    const actions = body.querySelector("[data-usage-banner-actions]")!;
    expect(actions.className.split(" ")).toEqual(expect.arrayContaining(["min-w-0", "max-w-full"]));
    // A long account name shrinks with an ellipsis rather than pushing.
    const sw = [...actions.querySelectorAll("button")].find((b) => b.textContent?.includes("Switch to Thawng Hoof 2 (Nxsys)"))!;
    expect(sw.className.split(" ")).toEqual(expect.arrayContaining(["min-w-0", "shrink"]));
    expect(sw.className.split(" ")).not.toContain("shrink-0");
    const label = [...sw.querySelectorAll("span")].find((s) => s.textContent?.startsWith("Switch to"))!;
    expect(label.className.split(" ")).toEqual(expect.arrayContaining(["truncate", "min-w-0"]));
    // × is outside the wrapping box, the last thing in the row, so it never drops to the buttons' line.
    const close = root.querySelector("button[aria-label='Hide until this limit resets']")!;
    expect(body.contains(close)).toBe(false);
    expect(root.lastElementChild?.contains(close)).toBe(true);
  });

  it("offers no switch when the chat cannot change account", async () => {
    view = await mount(<UsageLimitBanner usageInfo={usage} providerId="claude" model={null} pickedAccountId={null} onViewUsage={() => {}} />);
    expect([...document.querySelectorAll("button")].some((b) => b.textContent?.includes("Switch"))).toBe(false);
  });

  it("draws nothing under the threshold", async () => {
    view = await mount(<UsageLimitBanner usageInfo={{ ...usage, sevenDay: 0.5 }} providerId="claude" model={null} pickedAccountId={null} onViewUsage={() => {}} />);
    expect(document.querySelector("[data-usage-banner]")).toBeNull();
  });
});
