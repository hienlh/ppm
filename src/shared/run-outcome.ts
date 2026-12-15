/**
 * The run scorecard's shape and words (ppm/154 phase A). The server grades every finished turn
 * (`ppm-server/src/learn/scorecard.rs`); a chat shows one quiet line under its last turn when that
 * turn was not clean, and the Learning window lists the rough and failed ones.
 */

export type RunGrade = "clean" | "rough" | "failed" | "cancelled";

export interface RunOutcome {
  id: number;
  sessionId: string;
  project: string;
  providerId: string;
  turnId: string | null;
  origin: string;
  startedAt: number;
  endedAt: number;
  grade: RunGrade;
  /** `done`, `run_failed`, `no_done` or `consumer_closed`. */
  endKind: string;
  subtype: string | null;
  toolErrors: number;
  errors: number;
  approvalsDenied: number;
  hardLimits: number;
  corrected: boolean;
  costUsd: number | null;
  tokensIn: number | null;
  tokensOut: number | null;
  spec?: { slug: string; task: string | null; verdict: string | null };
  /** Only in the Learning list: the chat's title. */
  title?: string | null;
}

export interface RunTotals {
  runs: number;
  clean: number;
  rough: number;
  failed: number;
  cancelled: number;
  corrections: number;
  approvalsDenied: number;
  toolErrors: number;
  costUsd: number;
}

export interface RunSummary {
  since: number;
  days: number;
  enabled: boolean;
  totals: RunTotals;
  costPerClosedTask: number | null;
  runs: RunOutcome[];
  projects: string[];
}

const GRADE_LABEL: Record<RunGrade, string> = {
  clean: "Clean run",
  rough: "Rough run",
  failed: "Failed run",
  cancelled: "Stopped",
};

const plural = (n: number, one: string, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;

/** Why a run ended the way it did, most telling first. */
export function runOutcomeReasons(o: RunOutcome): string[] {
  const out: string[] = [];
  if (o.subtype === "error_max_turns") out.push("hit the turn limit");
  else if (o.endKind === "run_failed" || o.endKind === "no_done") out.push("the provider stopped mid-turn");
  else if (o.subtype?.startsWith("error")) out.push("ended in an error");
  if (o.corrected) out.push("you corrected it");
  if (o.approvalsDenied > 0) out.push(`${plural(o.approvalsDenied, "approval")} denied`);
  if (o.toolErrors > 0) out.push(plural(o.toolErrors, "tool error"));
  if (o.errors > 0) out.push(plural(o.errors, "error"));
  if (o.spec?.verdict && /:(broken|empty|timeout)$/.test(o.spec.verdict)) {
    const [kind, what] = o.spec.verdict.split(":");
    out.push(`${kind} check: tests ${what === "broken" ? "did not load" : what === "empty" ? "found none" : "timed out"}`);
  }
  return out;
}

/** "Rough run · 2 tool errors · you corrected it" */
export function describeRunOutcome(o: RunOutcome): string {
  return [GRADE_LABEL[o.grade], ...runOutcomeReasons(o)].join(" · ");
}

/** Whether a chat shows a line for this outcome: only a turn that was not clean, and not one the person stopped. */
export function showsRunLine(o: RunOutcome | null | undefined): o is RunOutcome {
  return !!o && (o.grade === "rough" || o.grade === "failed");
}

/**
 * Whether the chat's stop bar already says why this run ended: a stop recorded at or after the run started is that
 * run's own, and the bar names the error with a way out, so the quieter line would only repeat it. A stop older than
 * the run is a leftover from an earlier turn and hides nothing.
 */
export function stopCoversRun(stop: { at: number } | null | undefined, o: RunOutcome | null | undefined): boolean {
  return !!stop && !!o && stop.at >= o.startedAt;
}

const pct = (n: number, of: number) => (of > 0 ? `${Math.round((n / of) * 100)}%` : "–");

/** "Clean 82% · Rough 14% · Failed 4% · Corrections 9 · Avg cost per closed task $0.41 (API-equivalent on a subscription)".
 * The cost is what the provider reports at API prices; a subscription is not billed it. */
export function describeTotals(s: Pick<RunSummary, "totals" | "costPerClosedTask">): string[] {
  const t = s.totals;
  const graded = t.runs - t.cancelled;
  const parts = [
    `Clean ${pct(t.clean, graded)}`,
    `Rough ${pct(t.rough, graded)}`,
    `Failed ${pct(t.failed, graded)}`,
    `Corrections ${t.corrections}`,
  ];
  if (s.costPerClosedTask != null) parts.push(`Avg cost per closed task $${s.costPerClosedTask.toFixed(2)} (API-equivalent on a subscription)`);
  return parts;
}
