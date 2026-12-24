/**
 * Account and usage (ppm/180): the popover View usage opens, after Claude Code's own — the account and its plan, a row per
 * limit with its reset and a bar that turns orange when high, the provider's usage page, and what has been using the
 * limits up on this machine (Day/Week, shares that overlap, turns with no account set apart).
 */
process.env.TZ = "UTC";
import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { click, installDom, installGlobal, mount, uninstallDom, type Mounted } from "./helpers/react-dom";

installDom();
// Radix's dialog watches its content (as in rewind-code-button.test.tsx).
installGlobal("MutationObserver", (window as unknown as { MutationObserver: unknown }).MutationObserver);
const { act } = await import("react");
const view_ = await import("../../src/web/lib/account-usage-view");
const contrib = await import("../../src/web/lib/usage-contributing");
const { AccountUsagePanel, AccountUsageDialog } = await import("../../src/web/components/chat/account-usage-panel");
const { usagePctClass } = await import("../../src/web/components/chat/usage-meters");
const { ChatMoreMenu } = await import("../../src/web/components/chat/chat-more-menu");

afterAll(uninstallDom);
let view: Mounted | null = null;
afterEach(async () => { await view?.unmount(); view = null; });

const NOW = Date.parse("2026-12-16T04:06:00Z");
const bucket = (utilization: number, resetsAt: string) => ({ utilization, resetsAt, resetsInMinutes: null, resetsInHours: null, windowHours: 5 });

describe("limitRows", () => {
  it("lists 5-hour, weekly and every per-model limit in Claude Code's order", () => {
    const rows = view_.limitRows({
      session: bucket(0.1, "2026-12-16T05:59:00Z"),
      weekly: bucket(0.94, "2026-12-16T11:59:00Z"),
      weeklyScoped: [{ ...bucket(0, "2026-12-16T12:00:00Z"), label: "Fable" }],
    }, NOW);
    expect(rows.map((r) => [r.title, r.pct])).toEqual([["5-hour limit", 10], ["Weekly limit", 94], ["Fable limit", 0]]);
    expect(rows[0]!.resetsAt).toBe("2026-12-16T05:59:00Z");
  });
  it("reads a plain figure when there is no bucket, and leaves out a window nobody reported", () => {
    expect(view_.limitRows({ sevenDay: 0.5 }, NOW).map((r) => [r.key, r.pct, r.resetsAt])).toEqual([["week", 50, null]]);
    expect(view_.limitRows({}, NOW)).toEqual([]);
  });
});

describe("resetLine", () => {
  it("says the time alone on the same day, the date on another, both with the countdown", () => {
    expect(view_.resetLine("2026-12-16T05:59:00Z", NOW)).toBe("Resets at 5:59 AM · in 1h 53m");
    expect(view_.resetLine("2026-12-17T11:59:00Z", NOW)).toBe("Resets Thu, Dec 17 at 11:59 AM · in 1d 7h");
    expect(view_.resetLine(null, NOW)).toBeNull();
    expect(view_.resetLine("2026-12-16T04:00:00Z", NOW)).toBe("Resets now");
  });
});

describe("the plan line", () => {
  it("names a team plan with its organization, a personal one without", () => {
    expect(view_.claudePlanLine({ organization: { organization_type: "claude_team", name: "Nxsys" } })).toBe("Claude Team · Nxsys");
    expect(view_.claudePlanLine({ account: { has_claude_max: true }, organization: { organization_type: "claude_max", name: "someone's Organization" } })).toBe("Claude Max");
    expect(view_.claudePlanLine({ account: { has_claude_pro: true } })).toBe("Claude Pro");
    expect(view_.claudePlanLine(null)).toBeNull();
  });
  it("links each provider's own usage page", () => {
    expect(view_.manageUsageLink("claude")?.href).toBe("https://claude.ai/settings/usage");
    expect(view_.manageUsageLink("codex")?.label).toBe("Manage usage on chatgpt.com");
    expect(view_.manageUsageLink("antigravity")).toBeNull();
  });
});

const answer = (over: Partial<import("../../src/web/lib/usage-contributing").UsageContributing> = {}) => ({
  range: "day" as const, turns: 40, unknownAccountTurns: 0, contextThresholdTokens: 150_000,
  causes: [{ key: "idle", share: 0.21 }, { key: "context", share: 0.5 }],
  mcp: [{ server: "slack-relia-mcp", share: 0.09 }, { server: "ppm-tabs", share: 0.004 }],
  ...over,
});

describe("the contributing rows", () => {
  it("puts the larger cause first with the command that helps, and drops shares under 1%", () => {
    const data = answer();
    expect(contrib.causeRows(data).map((r) => [r.pct, r.title, r.hint])).toEqual([
      [50, "See what fills your context", "run /context"],
      [21, "Compact before you step away", "run /compact"],
    ]);
    expect(contrib.causeRows(data)[0]!.detail).toBe("Turns run with 150k+ tokens in context");
    expect(contrib.mcpRows(data)).toEqual([{ server: "slack-relia-mcp", pct: 9 }]);
  });
});

function serve(answers: (url: string) => unknown) {
  const urls: string[] = [];
  installGlobal("fetch", (input: RequestInfo | URL) => {
    const url = String(input);
    urls.push(url);
    return Promise.resolve(new Response(JSON.stringify({ ok: true, data: answers(url) }), { headers: { "Content-Type": "application/json" } }));
  });
  return urls;
}

const settle = () => act(async () => { await new Promise((r) => setTimeout(r, 20)); });

describe("AccountUsagePanel", () => {
  const rows = view_.limitRows({ session: bucket(0.1, "2026-12-16T05:59:00Z"), weekly: bucket(0.94, "2026-12-16T11:59:00Z") });

  it("shows the account, its plan, each limit with its bar, and the usage link", async () => {
    serve(() => answer());
    view = await mount(<AccountUsagePanel account="Account email" plan="Claude Team · Nxsys" rows={rows} manage={view_.manageUsageLink("claude")} contributing={null} onClose={() => {}} />);
    const c = view.container;
    expect(c.querySelector("[data-account-usage-account]")!.textContent).toBe("Account email");
    expect(c.querySelector("[data-account-usage-plan]")!.textContent).toBe("Claude Team · Nxsys");
    expect(c.querySelector("[data-limit-row=five_hour]")!.textContent).toContain("10%");
    // The footer ring's colours: 94% is red in both places, 10% quiet.
    expect(c.querySelector("[data-limit-row=week] [data-limit-pct]")!.className).toContain(usagePctClass(94));
    expect(usagePctClass(94)).toBe("text-error");
    expect(c.querySelector("[data-limit-row=week] .bg-error")).not.toBeNull();
    expect(c.querySelector("[data-limit-row=five_hour] .bg-success")).not.toBeNull();
    expect(c.querySelector("[data-limit-row=five_hour] [data-limit-pct]")!.className).toContain("text-text-2");
    const link = c.querySelector("a")!;
    expect(link.getAttribute("href")).toBe("https://claude.ai/settings/usage");
    expect(link.getAttribute("rel")).toContain("noopener");
    // Codex has nothing PPM can explain: no contributing section.
    expect(c.querySelector("[data-usage-contributing]")).toBeNull();
  });

  it("reads the day's contributions for the account shown, and the week's on Week", async () => {
    const urls = serve((url) => (url.includes("range=week") ? answer({ range: "week", causes: [{ key: "context", share: 0.3 }], mcp: [] }) : answer({ unknownAccountTurns: 3 })));
    view = await mount(<AccountUsagePanel account="a" plan={null} rows={rows} manage={null} contributing={{ accountId: "acct 1" }} onClose={() => {}} />);
    await settle();
    const c = view.container;
    expect(urls[0]).toContain("/api/usage/contributing?range=day&account=acct%201");
    expect(c.querySelector("[data-contributing-cause=context]")!.textContent).toContain("50%");
    expect(c.querySelector("[data-contributing-cause=context]")!.getAttribute("title")).toBe("Turns run with 150k+ tokens in context");
    expect(c.querySelector("[data-contributing-cause=idle]")!.textContent).toContain("run /compact");
    expect(c.querySelector("[data-contributing-mcp=slack-relia-mcp]")!.textContent).toContain("9%");
    expect(c.querySelector("[data-contributing-mcp=ppm-tabs]")).toBeNull();
    expect(c.querySelector("[data-contributing-unknown]")!.textContent).toBe("3 turns with unknown account not counted");
    expect(c.textContent).toContain("Last 24h · shares overlap");

    const week = [...c.querySelectorAll("[role=tab]")].find((b) => b.textContent === "week")!;
    await click(week);
    await settle();
    expect(urls.at(-1)).toContain("range=week");
    expect(week.getAttribute("aria-selected")).toBe("true");
    expect(c.querySelector("[data-contributing-cause=context]")!.textContent).toContain("30%");
    expect(c.querySelector("[data-contributing-cause=idle]")).toBeNull();
    expect(c.querySelector("[data-contributing-unknown]")).toBeNull();
    expect(c.textContent).toContain("Last 7 days · shares overlap");
  });

  it("says when nothing stands out", async () => {
    serve(() => answer({ turns: 0, causes: [], mcp: [] }));
    view = await mount(<AccountUsagePanel account={null} plan={null} rows={[]} manage={null} contributing={{ accountId: null }} onClose={() => {}} />);
    await settle();
    expect(view.container.querySelector("[data-contributing-empty]")!.textContent).toBe("Nothing stands out: no turns in this range.");
    expect(view.container.textContent).toContain("Default account");
    expect(view.container.textContent).toContain("No usage reading for this account yet.");
  });

  it("closes from its × button", async () => {
    serve(() => answer());
    let closed = 0;
    view = await mount(<AccountUsagePanel account="a" plan={null} rows={rows} manage={null} onClose={() => { closed++; }} />);
    await click(view.container.querySelector("[aria-label=Close]"));
    expect(closed).toBe(1);
  });
});

describe("AccountUsageDialog", () => {
  const rows = view_.limitRows({ weekly: bucket(0.94, "2026-12-16T11:59:00Z") });
  const pressEscape = () => act(async () => {
    document.activeElement?.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
  });

  it("is a dialog of its own over the page on a desktop, closed by Esc", async () => {
    serve(() => answer());
    let closed = 0;
    view = await mount(<AccountUsageDialog open account="a" plan={null} rows={rows} manage={null} onClose={() => { closed++; }} />);
    // Portalled to the body, not inside the footer.
    const dialog = document.body.querySelector("[role=dialog][data-account-usage-dialog]")!;
    expect(dialog).not.toBeNull();
    expect(view.container.contains(dialog)).toBe(false);
    expect(dialog.textContent).toContain("Account and usage");
    expect(dialog.querySelector("[data-limit-row=week]")).not.toBeNull();
    await pressEscape();
    expect(closed).toBe(1);
    await view.rerender(<AccountUsageDialog open={false} account="a" plan={null} rows={rows} manage={null} onClose={() => {}} />);
    await settle();
    expect(document.body.querySelector("[data-account-usage-dialog]")).toBeNull();
  });

  it("is a bottom sheet below 768px", async () => {
    const width = window.innerWidth;
    Object.defineProperty(window, "innerWidth", { configurable: true, value: 390 });
    try {
      serve(() => answer());
      view = await mount(<AccountUsageDialog open account="a" plan={null} rows={rows} manage={null} onClose={() => {}} />);
      const sheet = document.body.querySelector("[role=dialog][data-account-usage-dialog]")!;
      expect(sheet.getAttribute("aria-label")).toBe("Account and usage");
      expect(sheet.querySelector("[data-account-usage]")!.className).toContain("overflow-y-auto");
    } finally {
      Object.defineProperty(window, "innerWidth", { configurable: true, value: width });
    }
  });
});

describe("a reading from before a reset (ppm/184)", () => {
  const past = view_.limitRows({ session: bucket(0.8, "2026-12-15T19:30:00Z"), weekly: bucket(0.16, "2099-12-22T11:00:00Z") });

  it("names the rows whose reset has passed, and how long until the next one", () => {
    expect(view_.passedResets(past, NOW)).toEqual(["five_hour@2026-12-15T19:30:00Z"]);
    expect(view_.msUntilNextReset(past, NOW)).toBeGreaterThan(1e9);
    expect(view_.msUntilNextReset(view_.limitRows({ sevenDay: 0.5 }), NOW)).toBeNull();
  });

  it("reads the limits again once when the 5-hour reset has passed, not on every render", async () => {
    serve(() => answer());
    let refreshed = 0;
    const draw = (rows: typeof past) => <AccountUsagePanel account="a" plan={null} rows={rows} manage={null} onRefresh={() => { refreshed++; }} onClose={() => {}} />;
    view = await mount(draw(past));
    expect(refreshed).toBe(1);
    // The same stale reading again (a copy of it, as every render builds one): not asked for again.
    await view.rerender(draw(past.map((r) => ({ ...r }))));
    expect(refreshed).toBe(1);
    // A new reading naming a new reset time that is ahead: nothing to ask.
    await view.rerender(draw(view_.limitRows({ session: bucket(0.3, "2099-12-16T11:20:00Z") })));
    expect(refreshed).toBe(1);
  });

  it("asks when a reset arrives while the panel is open", async () => {
    serve(() => answer());
    let refreshed = 0;
    const soon = view_.limitRows({ session: bucket(0.8, new Date(Date.now() + 40).toISOString()) });
    view = await mount(<AccountUsagePanel account="a" plan={null} rows={soon} manage={null} onRefresh={() => { refreshed++; }} onClose={() => {}} />);
    expect(refreshed).toBe(0);
    await act(async () => { await new Promise((r) => setTimeout(r, 1200)); });
    expect(refreshed).toBe(1);
  });

  it("waits for every reset in turn, each asked for once, though the answer never changes", async () => {
    serve(() => answer());
    let refreshed = 0;
    // The 5-hour reset is already behind; the weekly one comes 1.3 s from now. The rows never change, as when the server
    // keeps answering the old reading.
    const rows = view_.limitRows({
      session: bucket(0.8, "2026-12-15T19:30:00Z"),
      weekly: bucket(0.16, new Date(Date.now() + 1300).toISOString()),
    });
    view = await mount(<AccountUsagePanel account="a" plan={null} rows={rows} manage={null} onRefresh={() => { refreshed++; }} onClose={() => {}} />);
    expect(refreshed).toBe(1);
    await view.rerender(<AccountUsagePanel account="a" plan={null} rows={rows.map((r) => ({ ...r }))} manage={null} onRefresh={() => { refreshed++; }} onClose={() => {}} />);
    expect(refreshed).toBe(1);
    await act(async () => { await new Promise((r) => setTimeout(r, 2500)); });
    expect(refreshed).toBe(2);
    await act(async () => { await new Promise((r) => setTimeout(r, 1500)); });
    expect(refreshed).toBe(2);
  });

  it("stops waiting when the panel closes", async () => {
    serve(() => answer());
    let refreshed = 0;
    const soon = view_.limitRows({ session: bucket(0.8, new Date(Date.now() + 40).toISOString()) });
    view = await mount(<AccountUsagePanel account="a" plan={null} rows={soon} manage={null} onRefresh={() => { refreshed++; }} onClose={() => {}} />);
    await view.unmount();
    view = null;
    await act(async () => { await new Promise((r) => setTimeout(r, 1300)); });
    expect(refreshed).toBe(0);
  });

  it("shows what each contributing row counted under its title", async () => {
    serve(() => answer());
    view = await mount(<AccountUsagePanel account="a" plan={null} rows={[]} manage={null} contributing={{ accountId: "x" }} onClose={() => {}} />);
    await settle();
    const context = view.container.querySelector("[data-contributing-cause=context]")!;
    expect(context.querySelector("[data-contributing-detail]")!.textContent).toBe("Turns run with 150k+ tokens in context");
    expect(view.container.querySelector("[data-contributing-cause=idle] [data-contributing-detail]")!.textContent)
      .toBe("Turns that wrote the whole context again after the chat sat idle past its cache window");
  });
});

describe("the ··· menu", () => {
  it("offers View usage beside the account line when it can open Account and usage", async () => {
    let opened = 0;
    view = await mount(<ChatMoreMenu who="Account · Claude Max" onViewUsage={() => { opened++; }} onOpenAISettings={() => {}} />);
    await click(view.container.querySelector("[data-view-usage]"));
    expect(opened).toBe(1);
    await view.rerender(<ChatMoreMenu who="Account · Claude Max" onOpenAISettings={() => {}} />);
    expect(view.container.querySelector("[data-view-usage]")).toBeNull();
  });
});
