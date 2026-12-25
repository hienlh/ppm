import type { ReactNode } from "react";
import type { CardLook } from "./card-shell";
import type { AssistantCard } from "../../../../shared/assistant-cards";
import { useCardWindow } from "./card-window-context";
import { CardFollowUpThread } from "./card-followup-thread";
import { PreviousCardSection } from "./previous-card-section";
import { CardHandedToChip } from "./card-handed-to-chip";
import { CardReplacesLine, CardTaskClosedLine } from "./card-withdrawal-parts";
import { CardUserSaidLine } from "./card-user-said-line";
import { CardHeldBehindLine } from "./card-held-behind-line";

/**
 * A card inside the "Waiting on you" window: its body scrolls, its answers stay pinned under it.
 * The window supplies the head (kind, project, time, title, who it is from) and the toast, so this
 * shell draws neither and leaves the card's own Open chat to the window's strip.
 */
export function CardWindowShell({ card, children, actions, secondary, error }: {
  card: AssistantCard; look?: CardLook; children?: ReactNode; actions?: ReactNode; secondary?: ReactNode; error?: string | null;
}) {
  const context = useCardWindow();
  return <article className="@container/set flex h-full min-h-0 flex-col bg-bg" data-assistant-card={card.kind} data-card-status={card.status}>
    <div className="min-h-0 flex-1 overflow-y-auto px-4 pb-5 pt-4 @[40rem]/win:px-6 @[40rem]/win:pt-[18px]" data-waiting-scroll="">
      <div className="space-y-2.5">
        {context?.head}
        <CardHandedToChip card={card} />
        {children}
        <CardReplacesLine card={card} /><CardTaskClosedLine card={card} /><CardUserSaidLine card={card} /><CardHeldBehindLine card={card} />
        <PreviousCardSection card={card} />
        <CardFollowUpThread card={card} />
        {card.answer?.note && <p className="text-xs text-error-ink" role="status">{card.answer.note}</p>}
      </div>
    </div>
    <div className="relative shrink-0 border-t border-border-soft bg-bg px-3 py-3 @[40rem]/win:px-6" data-card-actions="" data-sticky="">
      {context?.toast}
      <div className="max-h-[55dvh] space-y-2 overflow-y-auto">
        {context?.hint}
        {error && <p className="text-xs text-error-ink" role="alert">{error}</p>}
        {actions && <div className="flex flex-wrap items-center gap-2">{actions}</div>}
        {secondary && <div className="flex flex-wrap items-center gap-2">{secondary}</div>}
        {context?.reply}
      </div>
    </div>
  </article>;
}
