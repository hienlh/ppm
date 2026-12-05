/**
 * Why a message sent to a chat waits: the chat stands on a card the user has not answered (a
 * provider's own approval or question, which PPM never answers for the user). Said back to the
 * sender — the PPM Assistant, another chat — so it can tell the user which card holds the chat and
 * where it can be answered, instead of sending again or reporting the chat as silent.
 *
 * Only the tool's name is given, never the request's content: the sender is another AI.
 */
import type { LiveApprovalCard } from "./chat-control.ts";
import { formatApprovalCard } from "../assistant-telegram/assistant-telegram-card-format.ts";

export function waitingCardReason(card: LiveApprovalCard, shownAt?: number): string {
  const what = card.isQuestion ? "a question" : `an approval for ${card.tool}`;
  const since = shownAt ? ` since ${new Date(shownAt).toISOString()}` : "";
  // The same rule Telegram applies before it offers Allow: the whole request, fitting, nothing hidden.
  const allowable = card.isQuestion || formatApprovalCard(card, "").allow;
  const where = allowable
    ? "The user can answer it in PPM or from Telegram, where it was sent with a link."
    : "It can be allowed only in PPM (Telegram can only deny it, and links to the chat).";
  return `The chat waits on the user's answer to ${what}${since}, so your message is read once the user answers it. `
    + `${where} Do not send the message again: tell the user which card holds the chat.`;
}
