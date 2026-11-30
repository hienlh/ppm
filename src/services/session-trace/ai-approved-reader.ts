import { getTraceDb } from "./session-trace-db.ts";
import { resolveTraceId } from "./session-trace-store.ts";
import type { AiApprovedMark } from "../../shared/remembered-approvals.ts";

/**
 * The "AI-approved" marks of a session, read back from the trace: the calls Smart's judge let run,
 * by the tool call each belongs to, with the judge's reason. Nothing else keeps them — the provider's
 * transcript has no record of how a call was approved — so a reload or another device gets them from
 * here, in the greeting every chat socket receives.
 */

/** A long session keeps its newest marks; an older one simply shows no mark. */
export const MAX_AI_APPROVED_MARKS = 500;

const SQL = `
  SELECT json_extract(payload_json, '$.toolUseId') AS toolUseId,
         json_extract(payload_json, '$.tool') AS tool,
         json_extract(payload_json, '$.reason') AS reason,
         json_extract(payload_json, '$.requestId') AS requestId
  FROM session_events
  WHERE trace_id = ? AND type = 'ai_approved'
  ORDER BY seq DESC
  LIMIT ${MAX_AI_APPROVED_MARKS}`;

export function readAiApprovedMarks(sessionId: string): AiApprovedMark[] {
  const rows = getTraceDb().query(SQL).all(resolveTraceId(sessionId)) as Array<Record<string, unknown>>;
  const marks: AiApprovedMark[] = [];
  for (const row of rows.reverse()) {
    if (typeof row.toolUseId !== "string" || !row.toolUseId || typeof row.tool !== "string") continue;
    marks.push({
      toolUseId: row.toolUseId,
      tool: row.tool,
      reason: typeof row.reason === "string" ? row.reason : "",
      requestId: typeof row.requestId === "string" ? row.requestId : row.toolUseId,
    });
  }
  return marks;
}
