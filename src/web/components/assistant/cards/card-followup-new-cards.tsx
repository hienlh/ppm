/**
 * Under a card the user replied to, when the manager answered with a new card: only the new card
 * is named, with "Show" to scroll the stream to it (drawn whole at its own place) while it waits. The turn's text is not
 * shown — it repeated what the card says, and the two read as the same answer twice.
 */
import { ArrowRight } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { TEXT_CONTROL_HEIGHT } from "@/lib/control-size";
import { focusWaitingCards, useOpenCards } from "@/stores/assistant-open-cards-store";
import type { AssistantCard } from "../../../../shared/assistant-cards";
import { cardTime } from "./card-shell";

export const NEW_CARD_FOLLOWUP_NOTE = "The manager answered your reply with a new card";

/**
 * The new cards of one round of reply and answer; drawn inside that round's box
 * (`card-followup-thread.tsx`), which also holds the user's reply above it.
 */
export function FollowUpNewCards({ card, newCards, at }: {
  card: AssistantCard;
  newCards: Array<{ id: string; title: string }>;
  at: number;
}) {
  // Read, never loaded from here: the stream and its "Waiting on you" dock keep the list.
  const open = useOpenCards(false);
  const waiting = new Set((open ?? []).map((c) => c.id));
  return (
    <div data-card-followup-new-cards="">
      <p className="pb-1 text-[11px] font-medium text-text-subtle">
        {NEW_CARD_FOLLOWUP_NOTE} · {cardTime(at)}
      </p>
      <ul className="space-y-0.5">
        {newCards.map((c) => (
          <li key={c.id} className="flex min-w-0 items-center gap-1.5" data-card-followup-new-card={c.id}>
            <ArrowRight className="size-3.5 shrink-0 text-text-subtle" />
            <span className="min-w-0 truncate font-medium text-text-primary">{c.title}</span>
            {waiting.has(c.id) && (
              <button
                type="button"
                onClick={() => focusWaitingCards(card.projectName, c.id)}
                // A text button: 28px, 26px on a phone (docs/design-guidelines.md rule 3; no 44px minimum).
                className={cn("ml-auto inline-flex shrink-0 items-center px-1 text-xs font-medium text-primary", TEXT_CONTROL_HEIGHT)}
                aria-label={`Go to "${c.title}", waiting on you`}
              >
                Show
              </button>
            )}
          </li>
        ))}
      </ul>
    </div>
  );
}
