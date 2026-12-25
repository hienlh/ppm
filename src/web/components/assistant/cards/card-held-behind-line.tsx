/**
 * "2 more cards about this matter wait behind this one" on an open decision card: the cards PPM holds in its series
 * queue until this one is answered (`heldBehind`, from the waiting list). Without it the user could not tell more of
 * the matter is coming.
 */
import type { AssistantCard } from "../../../../shared/assistant-cards";

export function heldBehindText(n: number): string {
  return n === 1 ? "1 more card about this matter waits behind this one." : `${n} more cards about this matter wait behind this one.`;
}

export function CardHeldBehindLine({ card }: { card: AssistantCard }) {
  const n = card.heldBehind ?? 0;
  if (card.status !== "open" || n < 1) return null;
  return <p className="text-xs text-text-subtle" data-card-held-behind="">{heldBehindText(n)}</p>;
}
