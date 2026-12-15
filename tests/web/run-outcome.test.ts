/** The scorecard's words (ppm/154 phase A): what a chat's line and the Learning window say. */
import { expect, it } from "bun:test";
import { describeRunOutcome, describeTotals, runOutcomeReasons, showsRunLine, stopCoversRun, type RunOutcome } from "../../src/shared/run-outcome";

const row = (over: Partial<RunOutcome> = {}): RunOutcome => ({
  id: 1, sessionId: "s", project: "p", providerId: "claude", turnId: "t", origin: "ws", startedAt: 0, endedAt: 1,
  grade: "rough", endKind: "done", subtype: "success", toolErrors: 0, errors: 0, approvalsDenied: 0, hardLimits: 0,
  corrected: false, costUsd: null, tokensIn: null, tokensOut: null, ...over,
});

it("names a rough run by its reasons, most telling first", () => {
  expect(describeRunOutcome(row({ toolErrors: 2, corrected: true }))).toBe("Rough run · you corrected it · 2 tool errors");
  expect(describeRunOutcome(row({ approvalsDenied: 1, errors: 1 }))).toBe("Rough run · 1 approval denied · 1 error");
});

it("names how a failed run ended", () => {
  expect(runOutcomeReasons(row({ grade: "failed", subtype: "error_max_turns" }))).toEqual(["hit the turn limit"]);
  expect(runOutcomeReasons(row({ grade: "failed", endKind: "run_failed", subtype: null }))).toEqual(["the provider stopped mid-turn"]);
  expect(runOutcomeReasons(row({ grade: "failed", subtype: "error_during_execution" }))).toEqual(["ended in an error"]);
});

it("says what a spec check found", () => {
  expect(runOutcomeReasons(row({ spec: { slug: "x", task: "1", verdict: "green:broken" } }))).toEqual(["green check: tests did not load"]);
  expect(runOutcomeReasons(row({ spec: { slug: "x", task: "1", verdict: "red:fail" } }))).toEqual([]);
});

it("shows a line only for a rough or failed run", () => {
  expect(showsRunLine(row({ grade: "rough" }))).toBe(true);
  expect(showsRunLine(row({ grade: "failed" }))).toBe(true);
  expect(showsRunLine(row({ grade: "clean" }))).toBe(false);
  expect(showsRunLine(row({ grade: "cancelled" }))).toBe(false);
  expect(showsRunLine(null)).toBe(false);
});

it("sums a period without counting stopped runs in the shares", () => {
  const totals = { runs: 11, clean: 8, rough: 1, failed: 1, cancelled: 1, corrections: 2, approvalsDenied: 0, toolErrors: 3, costUsd: 1 };
  expect(describeTotals({ totals, costPerClosedTask: 0.414 })).toEqual([
    "Clean 80%", "Rough 10%", "Failed 10%", "Corrections 2", "Avg cost per closed task $0.41 (API-equivalent on a subscription)",
  ]);
  const none = { ...totals, runs: 0, clean: 0, rough: 0, failed: 0, cancelled: 0, corrections: 0 };
  expect(describeTotals({ totals: none, costPerClosedTask: null })).toEqual(["Clean –", "Rough –", "Failed –", "Corrections 0"]);
});

it("lets the stop bar speak for the run it belongs to, and not for a later one", () => {
  const run = row({ grade: "failed", startedAt: 1000, endedAt: 2000 });
  expect(stopCoversRun({ at: 1990 }, run)).toBe(true);
  expect(stopCoversRun({ at: 900 }, run)).toBe(false);
  expect(stopCoversRun(null, run)).toBe(false);
  expect(stopCoversRun({ at: 1990 }, null)).toBe(false);
});
