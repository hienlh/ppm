/**
 * Whom a chat reports to once its own choice and the project's manager are taken into account.
 * Pure, so the chart's view and the rules merge (`org-rules/`, which walks the chain of superiors)
 * read one answer. Never walk `superior_session_id` raw: the manager's row may still name whoever
 * it reported to before it became manager.
 */
import type { OrgReportsTo } from "../../shared/org.ts";

export interface ReportsToContext {
  /** The project's manager chat, canonical, or null. */
  manager: string | null;
  /** The main Assistant session, or null when none is set. */
  assistantId: string | null;
  /** Whether the canonical id is an active (not archived) agent of the member's project. */
  isActiveMember(sessionId: string): boolean;
  isAssistantSession(sessionId: string): boolean;
  resolve(sessionId: string): string;
}

/** `sessionId` and `superiorSessionId` are the member's own canonical id and stored choice. */
export function resolveReportsTo(sessionId: string, superiorSessionId: string | null, ctx: ReportsToContext): OrgReportsTo {
  const chosen = superiorSessionId ? ctx.resolve(superiorSessionId) : null;
  // The manager reports only to the Assistant, whatever its row kept from before it was manager.
  if (sessionId === ctx.manager) {
    return { kind: "assistant", sessionId: chosen && ctx.isAssistantSession(chosen) ? chosen : ctx.assistantId };
  }
  if (chosen && chosen !== sessionId) {
    if (ctx.isActiveMember(chosen)) return { kind: "member", sessionId: chosen };
    if (chosen === ctx.manager) return { kind: "manager", sessionId: chosen };
    if (ctx.isAssistantSession(chosen)) return { kind: "assistant", sessionId: chosen };
  }
  if (ctx.manager && ctx.manager !== sessionId) return { kind: "manager", sessionId: ctx.manager };
  return { kind: "assistant", sessionId: ctx.assistantId };
}
