import type { AssistantCard } from "../../shared/assistant-cards";

/**
 * Why an open decision shows no OK or choice buttons in PPM, as the card says it. PPM shows a card whole however long it
 * is, so length never takes the buttons away here (only a Telegram message has that limit, and Telegram says to open the
 * card in PPM). What does: a value in the decision hidden as a secret, or no manager chat to take the press.
 */
export function noPressReason(card: AssistantCard, answer: "Answer with Reply" | "Answer in words"): string {
  const what = card.payload.draft ? "the draft cannot be approved" : card.payload.options?.length ? "its choices cannot be pressed" : "it cannot be approved";
  if (card.okWithheld === "hidden") return `A part of this card was hidden as a secret, so ${what} with a button. ${answer}, or open the manager chat.`;
  if (!card.sessionId) return `This card has no manager chat to take a press, so ${what} here. ${answer}.`;
  return `This card takes no press here. ${answer}, or open the manager chat.`;
}
