import type { HardLimitHit } from "./hard-limit-types.ts";
import type { SmartFacts } from "./smart-classifier.ts";

/**
 * What one call that would ask gets, from the fixed rules and the chat's mode, before remembered
 * rules and the judge:
 *
 * - a hard limit asks in every mode, Bypass included (a remembered waiver may still allow it);
 * - a read-only call runs in every mode;
 * - Bypass runs everything else without ever asking here: its provider asks only for hard limits,
 *   so any other request that reaches the pipeline in Bypass is unexpected and gets a card;
 * - Smart (`acceptEdits`) runs edits inside the project and sends anything else to the judge;
 * - Ask (`default`) and Plan ask for anything else, as they always have.
 */

export type SmartDecision =
  | { action: "allow"; source: "read_only" | "project_edit"; reason: string }
  | { action: "judge"; reason: string }
  | { action: "ask"; hardLimits: HardLimitHit[]; reason: string };

export function decideSmart(facts: SmartFacts, mode: string | undefined): SmartDecision {
  if (facts.hardLimits.length > 0) {
    return { action: "ask", hardLimits: facts.hardLimits, reason: facts.hardLimits.map((h) => h.reason).join("; ") };
  }
  if (facts.readOnly) return { action: "allow", source: "read_only", reason: facts.readOnly };
  if (mode === "acceptEdits" && facts.projectEdit) return { action: "allow", source: "project_edit", reason: facts.projectEdit };
  if (mode === "acceptEdits") return { action: "judge", reason: "neither read-only nor an edit inside the project" };
  return { action: "ask", hardLimits: [], reason: "Ask mode asks for everything that is not read-only" };
}
