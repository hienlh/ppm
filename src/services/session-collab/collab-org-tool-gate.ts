/**
 * Whether the agent org chart's session tools are offered to a chat. They exist only while the
 * chart is on, and only where they can be used: a team chat (a manager or an active agent) writes
 * its own rules and changes the agents under it; the PPM Assistant changes any agent but has no
 * rules layer to propose lines for. An ordinary chat is offered neither, which also keeps their
 * descriptions out of every chat that cannot act on them.
 */
import { isOrgEnabled } from "../org/org-settings.ts";
import { isAssistantSession } from "../assistant/assistant-session.ts";
import { resolveMigratedSession } from "../db.service.ts";
import { isOrgChat, liveOrgRulesEnv } from "../org-rules/org-rules-layers.ts";
import { ORG_MEMBER_UPDATE_TOOL, type OrgSessionTool } from "../../shared/org-tools.ts";

export function orgToolOnFor(tool: OrgSessionTool, sessionId: string): boolean {
  if (!isOrgEnabled()) return false;
  if (isAssistantSession(sessionId)) return tool === ORG_MEMBER_UPDATE_TOOL;
  return isOrgChat(liveOrgRulesEnv, resolveMigratedSession(sessionId));
}
