/**
 * What a chat another chat handed work to is told, as PPM's own shared-context entry (re-sent when
 * it changes, after a compaction and after an error, like the manager's): how to stop a turn
 * without leaving anyone waiting. The chat that handed the work over does not read its replies,
 * so a turn that ends asking to be told when to go on may reach no one, and a long background
 * `wait` is cut off by the Claude CLI and may never be answered.
 *
 * 08/12/2026, chat trading 2a0c9d21: ended its turn with "Tell me when to continue" and no card.
 * 09/12/2026, chat 97762c36: a background `wait` killed at the CLI's 2-hour mark, then nineteen
 * hours of silence. The entry names only the tools the chat has (Settings → Tools).
 */
import { ppmToolOn } from "../../shared/ppm-tools.ts";
import { MEMORY_WAIT_TOOL } from "../../shared/memory-wait-tool.ts";
import { SEND_TO_SESSION_TOOL } from "../../shared/session-collab.ts";
import { SESSION_SCHEDULE_CREATE_TOOL } from "../../shared/session-schedule-tools.ts";
import { worksForAnotherChat } from "../ppm-tasks/child-check/child-chat-target.ts";

/** The Claude CLI kills a background command after this long. */
export const CLI_BACKGROUND_LIMIT_MIN = 120;
/** The longest a chat should let one background wait or poll run, well inside that limit. */
export const BACKGROUND_WAIT_MAX_MIN = 90;

export const DELEGATED_CHAT_HEADING = "Working for another chat (PPM):";

export interface DelegatedChatTools {
  sendToSession: boolean; memoryWait: boolean; schedule: boolean;
  /** The chat runs on the Claude CLI, whose 2-hour kill of background commands it is told about. */
  claudeCli: boolean;
}

export function delegatedChatEntry(tools: DelegatedChatTools): string {
  const ways = [
    "show a question card (ask the user)",
    ...(tools.sendToSession ? ["message the chat that gave you the work with `send_to_session`"] : []),
    ...(tools.memoryWait ? ["call `memory_wait`"] : []),
  ];
  return [
    DELEGATED_CHAT_HEADING,
    "Another chat handed you this work, and it does not read your replies: when your turn ends, nothing starts you again unless you arranged it or the user writes to you.",
    `- Never end a turn waiting to be told to go on ("tell me when…", "let me know when…", "should I continue?") unless in that same turn you ${ways.join(", or ")}. A question left only in your reply reaches no one.`,
    `- Need a decision: ask with a question card${tools.sendToSession ? ", or ask the chat that gave you the work through `send_to_session`" : ""}.`
      + `${tools.memoryWait ? " Need free memory: call `memory_wait`, then end your turn; PPM wakes you." : ""}`
      + `${tools.schedule ? " Need to come back later: create a session schedule for this chat." : ""}`,
    ...(tools.claudeCli
      ? [`- A background command (\`wait\`, \`sleep\`, a polling loop) is killed by the CLI after ${CLI_BACKGROUND_LIMIT_MIN / 60} hours: keep each one to at most ${BACKGROUND_WAIT_MAX_MIN} minutes${tools.memoryWait || tools.schedule ? ", and wait longer with the tools above instead" : ""}. When one ends, answer its notification.`]
      : []),
  ].join("\n");
}

/** The entry for this chat's turn, or undefined when no other chat handed it work. */
export function delegatedChatEntryFor(
  sessionId: string, providerId: string, ai: Parameters<typeof ppmToolOn>[0], sessionTools: boolean,
): string | undefined {
  if (!worksForAnotherChat(sessionId)) return undefined;
  return delegatedChatEntry({
    sendToSession: sessionTools && ppmToolOn(ai, SEND_TO_SESSION_TOOL),
    memoryWait: sessionTools && ppmToolOn(ai, MEMORY_WAIT_TOOL),
    schedule: sessionTools && ppmToolOn(ai, SESSION_SCHEDULE_CREATE_TOOL),
    claudeCli: providerId === "claude",
  });
}
