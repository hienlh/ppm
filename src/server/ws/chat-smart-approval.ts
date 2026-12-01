import { isAssistantProject } from "../../shared/assistant-project.ts";
import { getSessionDesignSlug } from "../../services/db.service.ts";
import { claudeSmartCall } from "../../services/smart-approval/smart-call.ts";
import { smartFacts } from "../../services/smart-approval/smart-classifier.ts";
import { smartContextFor } from "../../services/smart-approval/smart-approval-context.ts";
import { hardLimitsInBypass } from "../../services/smart-approval/hard-limits-in-bypass.ts";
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
/** Codex cuts each field of a card's input at 8 KB and marks the cut: the rest was never checked. */
const CUT_MARK = "… [truncated ";

/** Why PPM cannot check this request whole, or null when it can. */
function uncheckable(tool: string, input: unknown): string | null {
  // An MCP approval whose server or tool Codex named only in its wording, and PPM could not read.
  if (tool === "MCP tool" || (tool.startsWith("mcp__") && !/^mcp__.+?__.+$/.test(tool))) return "PPM could not tell which tool this is";
  try {
    if (JSON.stringify(input ?? null).includes(CUT_MARK)) return "it is too long for PPM to check in full";
  } catch {
    return "PPM could not read what it would do";
  }
  return null;
}

export interface SmartChat {
  providerId?: string;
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
    const mode = chat.liveMode ?? chat.permissionMode;
    // Bypass with the always-ask limits off (the default) is Bypass as before Smart: nothing of
    // Smart applies, and anything a provider still asks about goes to the card flow as it did then.
    if (mode === "bypassPermissions" && !hardLimitsInBypass()) return null;
    // A Design chat keeps its own policy, except in Bypass, where only the hard limits ask.
    if (getSessionDesignSlug(sessionId) && mode !== "bypassPermissions") return null;
    const unchecked = chat.providerId === "codex" ? uncheckable(tool, input) : null;
    if (unchecked) return { action: "ask", hardLimits: [], reason: unchecked };
    const facts = smartFacts(claudeSmartCall(tool, input), smartContextFor(chat.projectPath));
    // Codex brings every untrusted command and MCP call to PPM in Bypass; Claude only hard limits.
    return decideSmart(facts, mode, { bypassAsksForEverything: chat.providerId === "codex" });
  } catch (e) {
    // Any failure asks: the card flow below is the safe answer.
    log.warn(`session=${sessionId} Smart approvals could not judge ${tool.slice(0, 60)}: ${(e as Error).message}`);
    return null;
  }
}
