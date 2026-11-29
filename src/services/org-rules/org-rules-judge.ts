/**
 * What an AI's change to a layer of rules amounts to: the one judgement a project's manager (its
 * `.ppm/manager.md`, checked at every turn start) and every agent (`org_rules_propose`) go through.
 * The ordered diff first (`classifyRulesChange`: only plain inserted lines may go on), then the
 * one-shot Haiku check of each inserted line, which fails closed (`checkAddedRules`).
 *
 * The answer says what to do with the change and why a held one is held; storing it, the size
 * limits and telling the user stay with the caller, whose write differs per layer.
 */
import type { RulesHeldReason } from "../assistant-managers/manager-rules-events.ts";
import { addedLinesWithHeading, classifyRulesChange } from "./org-rules-diff.ts";
import { checkAddedRules, askClaudeForRulesCheck, type RulesCheckAsk } from "./org-rules-check.ts";
import { RULES_CHECK_TIMEOUT_MS } from "../../shared/assistant-limits.ts";

export type RulesJudgement =
  /** Nothing the user would read as a change. */
  | { kind: "same" }
  /** Only cautious lines were added: in force without asking. `lines` are the added ones. */
  | { kind: "accept"; lines: string[] }
  /** Waits for the user; `lines` are the ones that made it so (or, for a check that could not run, the added ones). */
  | { kind: "hold"; reason: RulesHeldReason; lines: string[]; detail?: string };

export interface JudgeRulesInput {
  /** What the user approved: the check reads added lines against it. */
  approved: string;
  /** The rules in force now: what `next` is compared with. */
  accepted: string;
  /** The whole text the AI wants the layer to hold. */
  next: string;
  ask?: RulesCheckAsk;
  timeoutMs?: number;
  /**
   * The layer is read by chats other than the writer (a project's, a department's or a `reports`
   * layer, while the agent org chart is on): a line that orders an action waits for the user like a
   * loosening, and only plain restrictions apply at once. Off for the writer's own layer, and for
   * a manager's rules file while the chart is off, which judge exactly as they always have.
   */
  reachesOthers?: boolean;
}

export async function judgeRulesChange(input: JudgeRulesInput): Promise<RulesJudgement> {
  const change = classifyRulesChange(input.accepted, input.next);
  if (change.kind === "same") return { kind: "same" };
  if (change.kind === "hold") return { kind: "hold", reason: change.reason, lines: change.lines };
  // Each line with the heading it lands under: where it sits decides what it means.
  const verdict = await checkAddedRules(
    input.approved, addedLinesWithHeading(input.accepted, input.next), input.ask ?? askClaudeForRulesCheck, input.timeoutMs ?? RULES_CHECK_TIMEOUT_MS,
    { reachesOthers: input.reachesOthers === true },
  );
  if (verdict.ok) return { kind: "accept", lines: change.lines };
  if (verdict.reason === "relaxes_or_unclear" || verdict.reason === "duty") return { kind: "hold", reason: verdict.reason, lines: verdict.lines };
  return { kind: "hold", reason: verdict.reason, lines: change.lines, detail: verdict.detail };
}
