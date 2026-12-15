/**
 * A Claude model with a weekly cap of its own ("Fable" on claude.ai's Usage page) is its own row on the
 * account card and its own series in the usage history, named as the API names it. The names here are
 * invented ("Haiku Max") on purpose: nothing may know the models in advance.
 */
import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { click, installDom, installGlobal, mount, uninstallDom, type Mounted } from "./helpers/react-dom";

installDom();
const { act } = await import("react");
const { ScopedBucketRows } = await import("../../src/web/components/settings/accounts/account-usage-extras");
const { UsagePatternChart } = await import("../../src/web/components/settings/accounts/account-usage-pattern-chart");
const { scopedLabels, snapshotValue, scopedMode } = await import("../../src/web/lib/usage-history-modes");
const { TooltipProvider } = await import("../../src/web/components/ui/tooltip");

afterAll(uninstallDom);
let view: Mounted | null = null;
afterEach(async () => { await view?.unmount(); view = null; });

const HOUR = 3_600_000;
const bucket = (label: string, utilization: number) => ({
  label, utilization, resetsAt: new Date(Date.now() + 40 * HOUR).toISOString(), resetsInMinutes: null, resetsInHours: 40, windowHours: 168,
});
const row = (id: number, scoped: Array<{ label: string; utilization: number }> | null, five = 0.1, weekly = 0.2) => ({
  id, account_id: "a", five_hour_util: five, weekly_util: weekly, weekly_opus_util: null, weekly_sonnet_util: null,
  recorded_at: "2026-12-14T10:00:00Z",
  extra_json: scoped ? JSON.stringify({ scoped: scoped.map((s) => ({ ...s, resetsAt: "2026-12-16T05:00:00Z" })) }) : null,
});

describe("the account card", () => {
  it("shows one row per scoped limit, named from the API, with its share used", async () => {
    view = await mount(
      <TooltipProvider><ScopedBucketRows buckets={[bucket("Fable", 0), bucket("Haiku Max", 0.425)]} /></TooltipProvider>,
    );
    const bars = [...view.container.querySelectorAll("[data-testid=account-usage-bar]")];
    expect(bars.map((b) => b.textContent)).toEqual([
      expect.stringContaining("Weekly (Fable)"),
      expect.stringContaining("Weekly (Haiku Max)"),
    ]);
    expect(bars[0]!.textContent).toContain("0%");
    expect(bars[1]!.textContent).toContain("43%"); // 42.5 rounds like every other bar
  });

  it("shows nothing when the account has no scoped limit", async () => {
    view = await mount(<TooltipProvider><ScopedBucketRows buckets={[]} /></TooltipProvider>);
    expect(view.container.querySelectorAll("[data-testid=account-usage-bar]").length).toBe(0);
    await view.unmount();
    view = await mount(<TooltipProvider><ScopedBucketRows buckets={undefined} /></TooltipProvider>);
    expect(view.container.textContent).toBe("");
  });
});

describe("the usage history", () => {
  it("reads each model's series from extra_json and leaves older rows and bad JSON out", () => {
    const rows = [
      row(1, null),
      row(2, [{ label: "Fable", utilization: 0.1 }]),
      row(3, [{ label: "Fable", utilization: 0.3 }, { label: "Haiku Max", utilization: 0.6 }]),
      { ...row(4, null), extra_json: "{not json" },
    ];
    expect(scopedLabels(rows)).toEqual(["Fable", "Haiku Max"]);
    expect(rows.map((r) => snapshotValue(r, scopedMode("Fable")))).toEqual([null, 0.1, 0.3, null]);
    expect(rows.map((r) => snapshotValue(r, scopedMode("Haiku Max")))).toEqual([null, null, 0.6, null]);
    // The two fixed windows still read their own columns.
    expect(snapshotValue(rows[0]!, "5h")).toBe(0.1);
    expect(snapshotValue(rows[0]!, "weekly")).toBe(0.2);
    expect(scopedLabels([row(1, null)])).toEqual([]);
  });

  it("offers a button per model and plots that model's series when pressed", async () => {
    const rows = [row(1, [{ label: "Fable", utilization: 0.5 }]), row(2, [{ label: "Fable", utilization: 0.7 }]), row(3, null)];
    installGlobal("fetch", () =>
      Promise.resolve(new Response(JSON.stringify({ ok: true, data: rows }), { headers: { "Content-Type": "application/json" } })));
    view = await mount(<UsagePatternChart accountId="a" />);
    await act(async () => { await new Promise((r) => setTimeout(r, 20)); });
    const buttons = [...view.container.querySelectorAll("button")];
    expect(buttons.map((b) => b.textContent)).toEqual(["5h", "Wk", "Fable"]);
    expect(view.container.textContent).toContain("Avg 5-hour limit usage over 1d (3 samples)");
    await click(buttons[2]!);
    // The row with no Fable reading is not a sample of it.
    expect(view.container.textContent).toContain("Avg Fable weekly limit usage over 1d (2 samples)");
  });

  it("wraps the buttons on a narrow row, and falls back to the weekly window when the picked model leaves the history", async () => {
    const withFable = [row(1, [{ label: "Fable", utilization: 0.5 }]), row(2, null)];
    const without = [row(3, null), row(4, null)];
    let answer = withFable;
    installGlobal("fetch", () =>
      Promise.resolve(new Response(JSON.stringify({ ok: true, data: answer }), { headers: { "Content-Type": "application/json" } })));
    view = await mount(<UsagePatternChart accountId="a" />);
    await act(async () => { await new Promise((r) => setTimeout(r, 20)); });
    const buttons = () => [...view!.container.querySelectorAll("button")];
    expect(buttons()[0]!.parentElement!.classList.contains("flex-wrap")).toBe(true);
    await click(buttons().find((b) => b.textContent === "Fable")!);
    expect(view.container.textContent).toContain("Avg Fable weekly limit usage");
    // Another account's history has no Fable: nothing to plot for it, so the weekly window is read, with its button lit.
    answer = without;
    await view.rerender(<UsagePatternChart accountId="b" />);
    await act(async () => { await new Promise((r) => setTimeout(r, 20)); });
    expect(buttons().map((b) => b.textContent)).toEqual(["5h", "Wk"]);
    expect(view.container.textContent).toContain("Avg weekly limit usage over 1d (2 samples)");
    expect(buttons().map((b) => b.className.includes("bg-primary/15"))).toEqual([false, true]);
  });

  it("reads each row's extra_json once, however often the mode changes", () => {
    let reads = 0;
    const r = row(1, [{ label: "Fable", utilization: 0.5 }]);
    const counted = { ...r, get extra_json() { reads++; return r.extra_json; } };
    for (let i = 0; i < 5; i++) { snapshotValue(counted, scopedMode("Fable")); scopedLabels([counted]); }
    expect(reads).toBe(1);
  });

  it("offers no model button when the history has none", async () => {
    installGlobal("fetch", () =>
      Promise.resolve(new Response(JSON.stringify({ ok: true, data: [row(1, null)] }), { headers: { "Content-Type": "application/json" } })));
    view = await mount(<UsagePatternChart accountId="a" />);
    await act(async () => { await new Promise((r) => setTimeout(r, 20)); });
    expect([...view.container.querySelectorAll("button")].map((b) => b.textContent)).toEqual(["5h", "Wk"]);
  });
});
