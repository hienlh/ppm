/**
 * The chat's "AI-approved" marks by tool call id, from the greeting (read back from the session
 * trace) and from live `auto_approved` events. A tool card looks itself up here, so the mark stays
 * after a history reload and shows on a device that was not watching when the judge ran.
 */
import { createContext } from "react";
import type { AiApprovedMark, AutoApprovedEvent } from "../../../shared/remembered-approvals";

export const AiApprovedMarksContext = createContext<ReadonlyMap<string, AutoApprovedEvent>>(new Map());

/** The greeting's marks as the events the mark component draws. */
export function marksFromGreeting(raw: unknown): Map<string, AutoApprovedEvent> {
  const marks = new Map<string, AutoApprovedEvent>();
  if (!Array.isArray(raw)) return marks;
  for (const m of raw as Partial<AiApprovedMark>[]) {
    if (!m || typeof m.toolUseId !== "string" || !m.toolUseId || typeof m.tool !== "string") continue;
    const reason = typeof m.reason === "string" ? m.reason : "";
    marks.set(m.toolUseId, {
      type: "auto_approved", source: "judge", tool: m.tool, toolUseId: m.toolUseId,
      requestId: typeof m.requestId === "string" ? m.requestId : m.toolUseId, label: reason, reason,
    });
  }
  return marks;
}
