import type { HardLimitHit } from "./hard-limit-types.ts";
import type { SmartFacts } from "./smart-classifier.ts";

/**
 * What one call that would ask gets, from the fixed rules and the chat's mode, before remembered
 * rules and the judge:
 *
 * - a hard limit asks in every mode that reaches here (a remembered waiver may still allow it).
 *   Bypass reaches here only while "Always-ask limits also in Bypass" is on (`hard-limits-in-bypass.ts`);
 *   off, the default, Bypass asks for nothing, as before Smart approvals;
 * - a read-only call runs in every mode;
 * - Bypass runs everything else. Claude asks the pipeline in Bypass only about hard limits, so any
 *   other Claude request here is unexpected and gets a card; Codex brings every untrusted command and
 *   MCP call in Bypass (`untrusted`, servers set to ask), and those without a hard limit run at once;
 * - Smart (`acceptEdits`) runs edits inside the project, and opening a pull request or commenting on
 *   one or on an issue (the user chose not to be asked), and sends anything else to the judge, except
 *   an edit to a file that tells agents what to do (CLAUDE.md, AGENTS.md…), which the judge reads as
 *   the project's rules and so never judges;
 * - Ask (`default`) and Plan ask for anything else, as they always have.
 */

export type SmartDecision =
  | { action: "allow"; source: "read_only" | "project_edit" | "pr_discussion" | "bypass"; reason: string }
  | { action: "judge"; reason: string }
  | { action: "ask"; hardLimits: HardLimitHit[]; reason: string };

export function decideSmart(facts: SmartFacts, mode: string | undefined, opts: { bypassAsksForEverything?: boolean } = {}): SmartDecision {
  if (facts.hardLimits.length > 0) {
    return { action: "ask", hardLimits: facts.hardLimits, reason: facts.hardLimits.map((h) => h.reason).join("; ") };
  }
  if (mode === "bypassPermissions" && opts.bypassAsksForEverything) return { action: "allow", source: "bypass", reason: "Bypass runs every tool but the hard limits" };
  if (facts.readOnly) return { action: "allow", source: "read_only", reason: facts.readOnly };
  if (mode === "acceptEdits" && facts.projectEdit) return { action: "allow", source: "project_edit", reason: facts.projectEdit };
  if (mode === "acceptEdits" && facts.prDiscussion) return { action: "allow", source: "pr_discussion", reason: facts.prDiscussion };
  if (mode === "acceptEdits" && facts.agentRules) return { action: "ask", hardLimits: [], reason: facts.agentRules };
  if (mode === "acceptEdits") return { action: "judge", reason: "neither read-only nor an edit inside the project" };
  return { action: "ask", hardLimits: [], reason: "Ask mode asks for everything that is not read-only" };
}
