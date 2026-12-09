/**
 * Antigravity's quota reads the way Claude's and Codex's do: the share USED, the bar filling up,
 * green below 70%, yellow from 70%, red from 90%, with when it refills. (It used to say "99% left"
 * with a bar that shrank, beside two panels that fill.) And the chat footer's ring follows the
 * quota group of the model the chat runs on: a chat on Claude Opus reads "Claude and GPT models",
 * not Gemini's.
 */
import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { installDom, mount, uninstallDom, type Mounted } from "./helpers/react-dom";

installDom();
const React = await import("react");
const { AntigravityBucketRows } = await import("../../src/web/components/settings/accounts/antigravity-bucket-rows");
const { antigravityRingBuckets } = await import("../../src/web/lib/antigravity-usage-view");
const { UsageWindow } = await import("../../src/web/components/chat/usage-meters");
const { TooltipProvider } = await import("../../src/web/components/ui/tooltip");

afterAll(uninstallDom);
let view: Mounted | null = null;
afterEach(async () => { await view?.unmount(); view = null; });

const MIN = 60_000;
const at = (ms: number) => new Date(Date.now() + ms).toISOString();
const bucket = (utilization: number, resetsAt: string, windowHours: number) =>
  ({ utilization, resetsAt, resetsInMinutes: null, resetsInHours: null, windowHours });

/** The reading the app showed on 2026-12-08: Gemini 99% / 97% left, Claude and GPT 100% / 100%. */
function usage() {
  return {
    session: bucket(1 - 0.970488429069519, at(40 * MIN), 5),
    weekly: bucket(1 - 0.9910677075386047, at((6 * 24 + 11) * 60 * MIN + 30_000), 168),
    weeklyScoped: [
      { ...bucket(0, "1970-01-01T00:00:00Z", 168), label: "Claude and GPT models · Weekly", group: "Claude and GPT models" },
      { ...bucket(0, "1970-01-01T00:00:00Z", 5), label: "Claude and GPT models · 5-Hour", group: "Claude and GPT models" },
    ],
  };
}

function rows(container: HTMLElement): string[] {
  return [...container.querySelectorAll("[data-testid=account-usage-bar]")].map((el) =>
    (el.textContent ?? "").replace(/\s+/g, " ").trim());
}

describe("Antigravity rows read what is used", () => {
  it("shows both groups, each week and five hours, as the app does", async () => {
    view = await mount(<TooltipProvider><AntigravityBucketRows usage={usage()} /></TooltipProvider>);
    const r = rows(view.container);
    expect(r).toHaveLength(4);
    expect(r[0]).toContain("Gemini · Weekly");
    expect(r[0]).toMatch(/[^\d]1%$/);
    expect(r[0]).toContain("6d 11h");
    expect(r[1]).toContain("Gemini · 5-Hour");
    expect(r[1]).toMatch(/[^\d]3%$/);
    expect(r[1]).toContain("40m");
    expect(r[2]).toContain("Claude and GPT models · Weekly");
    expect(r[2]).toMatch(/[^\d]0%$/);
    expect(r[3]).toContain("Claude and GPT models · 5-Hour");
    expect(r[3]).toMatch(/[^\d]0%$/);
    for (const row of r) expect(row).not.toContain("left");
    // A window nobody has used has not started: no refill time, as in the app.
    expect(r[2]).not.toContain("↻");
  });

  it("fills the bar with what is used", async () => {
    view = await mount(<TooltipProvider><AntigravityBucketRows usage={usage()} /></TooltipProvider>);
    const fill = view.container.querySelector<HTMLElement>("[data-testid=account-usage-bar] [style]");
    expect(fill?.style.width).toBe("1%");
  });

  it("colours like Claude and Codex: green, yellow from 70%, red from 90%", async () => {
    const u = usage();
    u.session = bucket(0.69, at(40 * MIN), 5);
    u.weekly = bucket(0.7, at(40 * MIN), 168);
    u.weeklyScoped[0] = { ...u.weeklyScoped[0], utilization: 0.9, resetsAt: at(40 * MIN) };
    u.weeklyScoped[1] = { ...u.weeklyScoped[1], utilization: 1, resetsAt: at(40 * MIN) };
    view = await mount(<TooltipProvider><AntigravityBucketRows usage={u} /></TooltipProvider>);
    const fills = [...view.container.querySelectorAll<HTMLElement>("[data-testid=account-usage-bar] [style]")];
    // Weekly first, then 5-Hour, per group.
    expect(fills.map((f) => f.className.match(/bg-(success|warning|error)/)?.[0])).toEqual([
      "bg-warning", "bg-success", "bg-error", "bg-error",
    ]);
    expect(fills.map((f) => f.style.width)).toEqual(["70%", "69%", "90%", "100%"]);
    // The figure beside each bar: a fixed width, and the same colour as the bar.
    const figures = [...view.container.querySelectorAll<HTMLElement>("[data-testid=account-usage-bar] span.tabular-nums")];
    expect(figures.map((f) => f.textContent)).toEqual(["70%", "69%", "90%", "100%"]);
    for (const f of figures) expect(f.classList.contains("w-10")).toBe(true);
    expect(figures.map((f) => [...f.classList].find((c) => /^text-(success|warning|error)$/.test(c)))).toEqual([
      "text-warning", "text-success", "text-error", "text-error",
    ]);
  });
});

describe("the footer ring follows the chat's model", () => {
  it("a Gemini model, or none yet, reads the Gemini group", () => {
    for (const model of ["gemini-4-neon-high", "gemini-pro-orchestrator", null, undefined]) {
      const r = antigravityRingBuckets(usage(), model);
      expect(r.group).toBe("Gemini models");
      expect(r.weekly?.utilization).toBeCloseTo(1 - 0.9910677075386047, 6);
      expect(r.session?.utilization).toBeCloseTo(1 - 0.970488429069519, 6);
    }
  });

  it("a Claude or GPT model reads the Claude and GPT group", () => {
    const u = usage();
    // Once used, a window carries a real refill time (unused, agy sends 1970).
    u.weeklyScoped[0] = { ...u.weeklyScoped[0], utilization: 0.4, resetsAt: at(3 * 24 * 60 * MIN) };
    u.weeklyScoped[1] = { ...u.weeklyScoped[1], utilization: 0.1, resetsAt: at(2 * 60 * MIN) };
    for (const model of ["claude-opus-5-5-high", "claude-sonnet-5-5-low", "gpt-5"]) {
      const r = antigravityRingBuckets(u, model);
      expect(r.weekly?.utilization).toBe(0.4);
      expect(r.session?.utilization).toBe(0.1);
      expect(r.group).toBe("Claude and GPT models");
    }
  });

  it("the ring says what is used", async () => {
    view = await mount(<UsageWindow label="5h" pct={3} />);
    expect(view.container.textContent).toBe("5h3%");
  });
});
