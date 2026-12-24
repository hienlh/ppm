/**
 * The header line of `next_step` (ppm/155): the AI filled the next-step box under its answer. The line is the question
 * and its replies when there is one (the recommendation first), else the recap — what the box said, kept in the history
 * after the box itself is gone. Read from the arguments: the answer only says that it is held until the turn ends. One
 * refused for want of an answer, in a chat saved before ppm/315, was the AI's to fix, so it is a quiet line (ppm/280).
 */
import { NEXT_STEP_NO_ANSWER, NEXT_STEP_TOOL } from "../../shared/next-step";
import { joinParts, labelFor, oneLine, str, type PpmToolContext, type PpmToolSummary } from "./ppm-tool-summary-types";

export function nextStepToolSummary(ctx: PpmToolContext): PpmToolSummary | null {
  if (ctx.tool !== NEXT_STEP_TOOL) return null;
  const label = labelFor(ctx, "Next step", "Next step");
  if (ctx.text.startsWith(NEXT_STEP_NO_ANSWER)) return { label, detail: "not shown, the answer comes first", quiet: true };
  const ask = str(ctx.args.ask);
  const replies = Array.isArray(ctx.args.replies) ? ctx.args.replies.filter((r): r is string => typeof r === "string" && r.trim() !== "") : [];
  const recap = str(ctx.args.recap);
  const detail = ask
    ? joinParts(oneLine(ask, 60), replies.length ? replies.map((r) => oneLine(r, 24)).join(" · ") : undefined)
    : recap ? oneLine(recap, 90) : undefined;
  return { label, detail };
}
