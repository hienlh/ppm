/**
 * The header line of `usage_breakdown`: what was asked (the grouping and the window) and, once it answered, the top group and
 * its share, e.g. "by chat · 48 h · top chat: Work status summary, 15.9%". Read from the call's arguments and its JSON
 * answer (`groups[0]`, written by `ppm-server/src/usage_breakdown/group.rs`); an answer that cannot be read leaves the
 * line from the arguments.
 */
import { USAGE_BREAKDOWN_TOOL, USAGE_GROUPS } from "../../shared/usage-breakdown-tool";
import { isObj, joinParts, jsonAnswer, labelFor, oneLine, posInt, str, type PpmToolContext, type PpmToolSummary } from "./ppm-tool-summary-types";

function grouping(value: unknown): string {
  const g = str(value);
  return g && (USAGE_GROUPS as readonly string[]).includes(g) ? g : "project";
}

function topGroup(ctx: PpmToolContext, by: string): string | undefined {
  const answer = ctx.ok ? jsonAnswer(ctx.text) : null;
  const groups = Array.isArray(answer?.groups) ? answer.groups : [];
  const first = groups[0];
  if (!isObj(first)) return undefined;
  const label = str(first.label);
  const share = typeof first.share_pct === "number" && Number.isFinite(first.share_pct) ? first.share_pct : undefined;
  if (!label) return undefined;
  return `top ${by}: ${oneLine(label, 40)}${share === undefined ? "" : `, ${share}%`}`;
}

const two = (n: number): string => String(n).padStart(2, "0");

/** "stale, measured at 08:07" when the answer came from an older scan while a fresh one ran (`scan.stale`, `scan.measured_at`). */
function staleNote(ctx: PpmToolContext): string | undefined {
  const answer = ctx.ok ? jsonAnswer(ctx.text) : null;
  const scan = isObj(answer?.scan) ? answer.scan : null;
  if (!scan || scan.stale !== true) return undefined;
  const at = typeof scan.measured_at === "string" ? new Date(scan.measured_at) : null;
  return at && !Number.isNaN(at.getTime()) ? `stale, measured at ${two(at.getHours())}:${two(at.getMinutes())}` : "stale";
}

export function usageToolSummary(ctx: PpmToolContext): PpmToolSummary | null {
  if (ctx.tool !== USAGE_BREAKDOWN_TOOL) return null;
  const by = grouping(ctx.args.group_by);
  const hours = posInt(ctx.args.hours);
  return {
    label: labelFor(ctx, "Check token use", "Checked token use"),
    detail: joinParts(`by ${by}`, hours === undefined ? undefined : `${hours} h`, topGroup(ctx, by), staleNote(ctx)),
  };
}
