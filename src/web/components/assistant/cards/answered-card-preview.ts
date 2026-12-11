/**
 * What a folded answered card shows of the conversation under it, so it can be read without
 * opening: one line of the user's reply and the first lines of the manager's answer, both as plain
 * text. Pure, so it is tested without drawing the card.
 */
import { followUpRounds, type AssistantCard } from "../../../../shared/assistant-cards";
import { CARD_ANSWER_PREVIEW_CHARS, CARD_REPLY_PREVIEW_CHARS, markdownPreview } from "../../../../shared/plain-text-preview";

export interface AnsweredCardPreview {
  /** The start of the user's latest reply, as one line of plain text; empty when none was kept. */
  reply: string;
  /** The start of the manager's answer, or the card it answered with; empty when there is neither. */
  answer: string;
  /** The latest reply has no answer yet: the row says the manager is still to answer. */
  waiting?: true;
}

/**
 * The preview of a card's latest round of reply and answer; null when there is none, or it has
 * nothing to show. A reply still waiting is previewed at once, marked as waiting.
 */
export function answeredCardPreview(card: Pick<AssistantCard, "followUp" | "followUps">): AnsweredCardPreview | null {
  const f = followUpRounds(card).at(-1);
  if (!f) return null;
  // The card keeps the reply whole (or nearly): the fold shows its first line. The latest round is
  // previewed; the card, opened, shows every round.
  const reply = markdownPreview(f.reply ?? "", CARD_REPLY_PREVIEW_CHARS);
  if (f.state === "waiting") return reply ? { reply, answer: "", waiting: true } : null;
  let answer: string;
  if (f.state) {
    // Stopped, or no answer came back: the card, opened, says which; folded, only the reply shows.
    answer = "";
  } else if (f.newCards?.length) {
    // The new card is the answer: its title says what the manager asked or decided.
    const [first, ...rest] = f.newCards;
    answer = `New card: “${first!.title}”${rest.length ? ` and ${rest.length} more` : ""}`;
  } else {
    answer = markdownPreview(f.text, CARD_ANSWER_PREVIEW_CHARS);
    // The kept answer was cut already (the rest is in the manager chat): say so when this did not.
    if (answer && f.truncated && !answer.endsWith("…")) answer = `${answer.replace(/[\s.,;:!?·-]+$/u, "")}…`;
  }
  return reply || answer ? { reply, answer } : null;
}
