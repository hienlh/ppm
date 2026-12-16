/**
 * A card that waits on the user, at its own place in the Assistant's stream: one compact row naming
 * what it is (kind tile, title, project · kind, when it arrived) and one button that opens the
 * Waiting window on that card. Nothing is answered here, so an answer is never given in two
 * places; once the card stops waiting the stream draws it in its finished form instead
 * (`AnsweredCardFold` / `AssistantCard`), chosen from the card's current status.
 */
import { cn } from "@/lib/utils";
import { TEXT_CONTROL_HEIGHT } from "@/lib/control-size";
import { useAssistantCardsStore } from "@/stores/assistant-cards-store";
import { isReportCard } from "@/stores/assistant-open-cards-store";
import { isUnreadCard, useSeenCards } from "../waiting/waiting-seen-cards";
import { kindLook, KindTile } from "../waiting/waiting-kind-look";
import { openWaitingWindow } from "../waiting/open-waiting-window";
import type { AssistantCard as Card } from "../../../../shared/assistant-cards";
import { cardTime } from "./card-shell";

/** The button's word: what the user will do there. */
export function waitingRowAction(card: Card): string {
  return isReportCard(card) ? "Read" : card.kind === "rules_change" ? "Review" : "Answer";
}

export function WaitingStreamRow({ card }: { card: Card }) {
  const filter = useAssistantCardsStore(s => s.filter);
  const seen = useSeenCards(s => s.ids);
  const look = kindLook(card);
  const unread = isUnreadCard(card, new Set(seen));
  const action = waitingRowAction(card);
  return (
    <div
      className="flex w-full min-w-0 items-center gap-2.5 rounded-xl border border-border bg-surface/60 px-3 py-1.5"
      data-waiting-stream-row={card.id}
      data-unread={unread ? "" : undefined}
    >
      <KindTile look={look} />
      <span className="flex min-w-0 flex-1 flex-col">
        <span className={cn("min-w-0 truncate text-[13px] text-text-primary", unread ? "font-semibold" : "font-medium")} data-waiting-stream-title="">{card.title}</span>
        <span className="flex min-w-0 items-center gap-1.5 whitespace-nowrap text-xs text-text-secondary">
          <span className="min-w-0 truncate">{card.projectName ?? "PPM"}</span>
          <i aria-hidden className="size-[3px] shrink-0 rounded-full bg-current" />
          <span className="shrink-0">{look.label}</span>
          <time className="shrink-0 tabular-nums text-text-subtle">· {cardTime(card.createdAt)}</time>
        </span>
      </span>
      {unread && <span role="img" aria-label="Not opened yet" className="size-[7px] shrink-0 rounded-full bg-primary" data-waiting-stream-unread="" />}
      <button
        type="button"
        onClick={() => openWaitingWindow({ project: filter, card: card.id })}
        className={cn(TEXT_CONTROL_HEIGHT, "inline-flex shrink-0 items-center whitespace-nowrap rounded-full bg-accent-wash px-2.5 text-[11.5px] font-medium text-text can-hover:hover:bg-surface-elevated")}
        aria-label={`${action} in Waiting on you: ${card.title}`}
        data-waiting-stream-open=""
      >
        {action}
      </button>
    </div>
  );
}
