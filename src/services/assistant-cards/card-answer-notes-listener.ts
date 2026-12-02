/**
 * The answers that never go through the word-forwarding path, noted for the main Assistant
 * session's "Cards the user answered" entry like an OK or a choice is (`card-answer-notes.ts`):
 * - Allow or Deny pressed on a card asking to run a tool, in PPM (`answerCard`) or on Telegram
 *   (the relay's buttons, which end the card through `approval_resolved`);
 * - a card the user dismissed themselves.
 *
 * Read from the card store's own change events, so every surface is covered by one rule and each
 * answer is noted once: a card leaves `open` exactly once. An answer given in the chat itself is
 * not a press on a card and is left out, and so is anything PPM or a card's author did.
 *
 * Only what the card already said is kept: its title (the tool's name, or PPM's own one-line
 * summary for its own tools) and the chat it came from. The command, file, URL or arguments in the
 * card's facts and text are never noted: they can hold secrets.
 */
import type { AssistantCard } from "../../shared/assistant-cards.ts";
import type { AssistantCards, CardChange } from "./assistant-cards.service.ts";
import { noteCardAnswered, type CardAnswerNote } from "./card-answer-notes.ts";

/** The note an Assistant card's change makes, or null when the change is not the user's own press. */
export function noteFromCardChange(card: AssistantCard, change: CardChange): CardAnswerNote | null {
  if (change !== "changed") return null;
  const a = card.answer;
  if (!a || a.by !== "user") return null;
  const base = {
    kind: "card" as const, cardId: card.id, at: a.at, projectName: card.projectName ?? "project",
    to: card.payload.chat ? "chat" as const : "manager" as const,
  };
  if (card.kind === "approval" && a.approved !== undefined && (card.status === "answered" || card.status === "resolved")) {
    // A press on the card, in PPM or on Telegram; an answer typed in the chat (`chat`) is no card press.
    if (a.channel !== "ppm" && a.channel !== "telegram") return null;
    return { ...base, channel: a.channel, answer: { type: "decision", approved: a.approved } };
  }
  if (card.status === "dismissed" && !a.withdrawn) {
    return { ...base, channel: a.channel === "telegram" ? "telegram" : "ppm", answer: { type: "dismissed" } };
  }
  return null;
}

/** Notes these answers for the main Assistant session as they happen; returns the stop. */
export function startCardAnswerNotes(cards: Pick<AssistantCards, "onChange">, mainSession: () => string | null): () => void {
  return cards.onChange((card, change) => {
    const note = noteFromCardChange(card, change);
    if (!note) return;
    const main = mainSession();
    if (main) noteCardAnswered(main, note);
  });
}
