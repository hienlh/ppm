/**
 * The header line of `ppm_logs_search`: the PPM Assistant's read of PPM's logs, which ppm-rs also serves to
 * every chat on the tab server. Read from the call's arguments (what was searched) and its JSON answer
 * (how many lines came back, `returned`). An answer that cannot be read leaves the line from the arguments.
 */
import { PPM_LOGS_SEARCH_TOOL } from "../../shared/assistant-system-tool-names";
import { joinParts, jsonAnswer, labelFor, oneLine, plural, str, type PpmToolContext, type PpmToolSummary } from "./ppm-tool-summary-types";

function searched(ctx: PpmToolContext): string | undefined {
  const pattern = str(ctx.args.pattern);
  const source = str(ctx.args.source);
  const level = str(ctx.args.level);
  return joinParts(
    pattern ? `“${oneLine(pattern, 40)}”` : undefined,
    source && source !== "all" ? oneLine(source, 12) : undefined,
    level ? `${oneLine(level, 8)} and above` : undefined,
  );
}

export function logsToolSummary(ctx: PpmToolContext): PpmToolSummary | null {
  if (ctx.tool !== PPM_LOGS_SEARCH_TOOL) return null;
  const label = labelFor(ctx, "Search logs", "Searched logs");
  const answer = ctx.ok ? jsonAnswer(ctx.text) : null;
  const returned = typeof answer?.returned === "number" && Number.isInteger(answer.returned) && answer.returned >= 0 ? answer.returned : undefined;
  return { label, detail: joinParts(searched(ctx), returned === undefined ? undefined : plural(returned, "line")) };
}
