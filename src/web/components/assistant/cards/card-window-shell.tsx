import type { ReactNode } from "react";
import type { AssistantCard } from "../../../../shared/assistant-cards";
import { useCardWindow } from "./card-window-context";
import { CardFollowUpThread } from "./card-followup-thread";
import { CardReplacesLine, CardTaskClosedLine } from "./card-withdrawal-parts";

export function CardWindowShell({ card, children, actions, secondary, error }: {
  card: AssistantCard; children?: ReactNode; actions?: ReactNode; secondary?: ReactNode; error?: string | null;
}) {
  const context = useCardWindow();
  return <article className="flex h-full min-h-0 flex-col bg-bg" data-assistant-card={card.kind} data-card-status={card.status}>
    <div className="min-h-0 flex-1 overflow-y-auto px-5 py-6 md:px-12 md:py-8">
      <div className="mx-auto max-w-[680px] space-y-5 [&_[data-card-title]]:text-2xl [&_[data-card-title]]:font-semibold">
        <p className="text-[11px] text-text-secondary">{card.projectName ?? "PPM"} · {new Date(card.createdAt).toLocaleString()}</p>
        {card.provenance && <p className="text-[11px] text-text-secondary" data-card-provenance="">{card.provenance}</p>}
        {children}
        <CardReplacesLine card={card} /><CardTaskClosedLine card={card} />
        <CardFollowUpThread card={card} />
        {card.answer?.note && <p className="text-xs text-error" role="status">{card.answer.note}</p>}
      </div>
    </div>
    <div className="shrink-0 border-t border-border-soft bg-bg px-5 pb-5 pt-3 md:px-12" data-card-actions="" data-sticky="">
      <div className="mx-auto max-w-[680px] space-y-3">
        {error && <p className="text-xs text-error" role="alert">{error}</p>}
        {actions && <div className="flex flex-wrap items-center gap-2">{actions}</div>}
        {secondary && <div className="flex flex-wrap items-center gap-2">{secondary}</div>}
        {context?.reply}
      </div>
    </div>
  </article>;
}
