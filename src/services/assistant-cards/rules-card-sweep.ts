import type { AssistantCard } from "../../shared/assistant-cards.ts";

/**
 * Closes every open rules-change card whose layer no longer holds its change: approved, reverted,
 * replaced by a newer change, overwritten by the user's own edit, or dropped with the manager.
 *
 * The cards are otherwise closed by the event that names their hash, and a path that changes a
 * layer without saying which change it dropped left a card whose buttons could only answer "no
 * longer waiting", in PPM and on Telegram, with nothing able to remove it. So the stored layer is
 * the authority: this runs at start and after every rules event. Closing goes through the card
 * store's transition, which tells every surface (the Assistant, Telegram and its pinned list).
 */

export const STALE_RULES_CARD_NOTE = "No longer waiting: the change was decided, replaced or edited";

export interface RulesCardSweepDeps {
  /** The rules-change cards still open. */
  openRulesCards(): AssistantCard[];
  /** The hash its layer holds now; null when none, undefined when the layer cannot be looked up. */
  heldHash(card: AssistantCard): string | null | undefined;
  close(cardId: string, note: string): void;
}

/** Answers how many cards it closed. A layer that cannot be read is left alone, never closed by guess. */
export function sweepStaleRulesCards(deps: RulesCardSweepDeps): number {
  let closed = 0;
  for (const card of deps.openRulesCards()) {
    const hash = card.payload.rulesHash;
    if (!hash) continue;
    let held: string | null | undefined;
    try {
      held = deps.heldHash(card);
    } catch {
      continue;
    }
    if (held === undefined || held === hash) continue;
    deps.close(card.id, STALE_RULES_CARD_NOTE);
    closed++;
  }
  return closed;
}
