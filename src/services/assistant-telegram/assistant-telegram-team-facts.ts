/**
 * What `/team` needs that the org view does not carry: how much of a member's detail may reach the
 * phone, and how many rule lines apply to it.
 */
import { projectKey } from "../project-name-for-path.ts";
import { countMergedRuleLines } from "../org-rules/org-rules-entry.ts";
import { projectTelegramDetail } from "../assistant-managers/manager-chats-db.ts";
import type { CardDetail } from "./assistant-telegram-card-kinds.ts";

/**
 * How many rule lines apply to this chat: the lines of its merged rules, as the chat is sent them.
 * 0 for a chat no layer reaches, and while the agent org chart is off.
 */
export function orgRuleLineCount(sessionId: string): number {
  return countMergedRuleLines(sessionId);
}

/**
 * A project's detail level on Telegram, read by its path as the project key is made from it. A
 * project PPM has no setting for shows titles only, as the Assistant's cards do: the safe side for
 * work whose details must not reach a phone.
 */
export function teamDetail(projectPath: string): CardDetail {
  try {
    return projectTelegramDetail(projectKey(projectPath)) ?? "title";
  } catch {
    return "title";
  }
}
