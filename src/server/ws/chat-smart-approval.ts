import { isAssistantProject } from "../../shared/assistant-project.ts";
import { getSessionDesignSlug } from "../../services/db.service.ts";
import { claudeSmartCall } from "../../services/smart-approval/smart-call.ts";
import { smartFacts } from "../../services/smart-approval/smart-classifier.ts";
import { smartContextFor } from "../../services/smart-approval/smart-approval-context.ts";
import { decideSmart, type SmartDecision } from "../../services/smart-approval/smart-approval-decision.ts";
import { createLogger } from "../../services/logger.ts";

const log = createLogger("smart-approval");

/**
 * Smart approvals for one provider approval request, before any card: what the fixed rules and the
 * chat's mode say (`decideSmart`). Null when Smart does not apply to the chat and the card flow
 * stays as it was: the PPM Assistant's chats and a chat an extension bound (their own policies
 * decide), a Design chat (its design policy decides), and questions, which are always the user's.
 */

/** Tools that are a question or a plan to approve, never a call Smart could run for the user. */
const ALWAYS_THE_USERS = new Set(["AskUserQuestion", "ExitPlanMode"]);

export interface SmartChat {
  projectPath?: string;
  projectName?: string;
  /** The mode the chat's running subprocess started in, else the one it will next run in. */
  liveMode?: string;
  permissionMode?: string;
}

export function smartDecisionFor(
  sessionId: string, chat: SmartChat, tool: string, input: unknown, opts: { boundByExtension: boolean },
): SmartDecision | null {
  if (ALWAYS_THE_USERS.has(tool) || opts.boundByExtension) return null;
  if (!chat.projectPath || isAssistantProject(chat.projectName)) return null;
  try {
    if (getSessionDesignSlug(sessionId)) return null;
    const facts = smartFacts(claudeSmartCall(tool, input), smartContextFor(chat.projectPath));
    return decideSmart(facts, chat.liveMode ?? chat.permissionMode);
  } catch (e) {
    // Any failure asks: the card flow below is the safe answer.
    log.warn(`session=${sessionId} Smart approvals could not judge ${tool.slice(0, 60)}: ${(e as Error).message}`);
    return null;
  }
}
