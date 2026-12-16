/**
 * Account and usage (ppm/180): the popover View usage opens, after Claude Code's own — the account and its plan, a row per
 * limit with its reset and a bar that turns orange when high, the provider's usage page, and what has been using the
 * limits up on this machine (Day/Week, shares that overlap, turns with no account set apart).
 */
process.env.TZ = "UTC";
import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { click, installDom, installGlobal, mount, uninstallDom, type Mounted } from "./helpers/react-dom";

installDom();
const { act } = await import("react");
const view_ = await import("../../src/web/lib/account-usage-view");
const contrib = await import("../../src/web/lib/usage-contributing");
const { AccountUsagePanel } = await import("../../src/web/components/chat/account-usage-panel");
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

describe("limitTone and the plan line", () => {
  it("is the accent below 70%, orange from 70% and full only at 100%", () => {
    expect([0, 69, 70, 94, 99, 100].map(view_.limitTone)).toEqual(["normal", "normal", "high", "high", "high", "full"]);
  });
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
    expect(c.querySelector("[data-limit-row=five_hour] [data-limit-bar]")!.getAttribute("data-limit-bar")).toBe("normal");
    expect(c.querySelector("[data-limit-row=week] [data-limit-bar]")!.getAttribute("data-limit-bar")).toBe("high");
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
