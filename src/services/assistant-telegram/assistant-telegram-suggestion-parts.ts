/**
 * The parts of the Telegram next-message suggestion that need no state: the button's label, the
 * line a press leaves in the chat, taking one button off a message, and whether a pressed
 * suggestion may still be sent. The button's life is `assistant-telegram-suggestion-button.ts`.
 */
import { chatControl } from "../chat-control/chat-control.ts";
import { escapeTelegramHtml } from "../notification-format.ts";
import { resolveMigratedSession } from "../db.service.ts";
import { redactForTelegram } from "../telegram/telegram-html-format.ts";
import type { InlineKeyboardButton, InlineKeyboardMarkup } from "../telegram/telegram-types.ts";
import type { NextMessageSuggestionService } from "../next-message-suggestions/next-message-suggestions.service.ts";
import type { SendTask } from "./assistant-telegram-send-queue.ts";
import type { SuggestionPress } from "./assistant-telegram-actions.ts";

/** The longest button label; Telegram shows about this much on a phone before cutting it itself. */
export const SUGGESTION_LABEL_MAX = 60;
export const SUGGESTION_OUT_OF_DATE = "This suggestion is out of date.";
export const SUGGESTION_SENT = "Sent.";

/** Whether the whole suggestion fits on its button, so what is pressed is what is sent. */
export function suggestionFitsLabel(text: string): boolean {
  return [...redactForTelegram(text).replace(/\s+/g, " ").trim()].length <= SUGGESTION_LABEL_MAX;
}

/** The suggestion as a one-line button label of at most {@link SUGGESTION_LABEL_MAX} characters. */
export function suggestionLabel(text: string): string {
  const chars = [...redactForTelegram(text).replace(/\s+/g, " ").trim()];
  return chars.length <= SUGGESTION_LABEL_MAX ? chars.join("") : `${chars.slice(0, SUGGESTION_LABEL_MAX - 1).join("").trimEnd()}…`;
}

/** The line that shows on Telegram what a press sent, as a typed message would show itself. */
export function suggestionEchoHtml(text: string): string {
  return `↳ ${escapeTelegramHtml(redactForTelegram(text))}`;
}

/** `rows` without any row holding the button `data` stands for; null when nothing is left. */
export function withoutButton(rows: readonly InlineKeyboardButton[][] | undefined, data: string | undefined): InlineKeyboardMarkup | null {
  const kept = (rows ?? []).filter((row) => !row.some((b) => data !== undefined && b.callback_data === data));
  return kept.length ? { inline_keyboard: kept } : null;
}

/** A task setting a message's buttons; keyed per message, so a removal queued behind an attach replaces it. */
export function markupTask(chatId: string, messageId: number, markup: InlineKeyboardMarkup | null, label: string, final: boolean): SendTask {
  return {
    key: `suggestion:${chatId}:${messageId}`, final, label,
    run: async (client) => {
      // "Not modified" counts as done (the client says so): a removal racing the press's own is fine.
      const res = await client.editMessageReplyMarkup(chatId, messageId, markup);
      return res.ok ? { kind: "done" } : { kind: "failed", why: `${res.errorCode} ${res.description}` };
    },
  };
}

/**
 * Whether a pressed suggestion may no longer be sent: the chat is running, the chat talks to
 * another session now, a newer turn opened, or the suggestion is no longer the one shown
 * (withdrawn, replaced, or PPM restarted).
 */
export function suggestionStale(
  action: SuggestionPress,
  facts: { boundSessionId: string | null; service: Pick<NextMessageSuggestionService, "current"> | null },
): boolean {
  if (!facts.service || !facts.boundSessionId) return true;
  let same = facts.boundSessionId === action.sessionId;
  if (!same) {
    try { same = resolveMigratedSession(facts.boundSessionId) === resolveMigratedSession(action.sessionId); } catch { same = false; }
  }
  if (!same) return true;
  const live = chatControl()?.liveState(action.sessionId) ?? null;
  if (live?.running) return true;
  if (action.turnId && live?.turnId && live.turnId !== action.turnId) return true;
  return facts.service.current(action.sessionId)?.id !== action.suggestionId;
}
