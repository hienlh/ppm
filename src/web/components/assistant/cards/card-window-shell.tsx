import { ArrowLeft, ExternalLink } from "@/lib/icons";
import { TEXT_BUTTON } from "@/lib/control-size";
import { openCardManagerChat } from "./use-card-action";
import type { CardLook } from "./card-shell";
import { cardTime } from "./card-shell";
import type { ReactNode } from "react";
import type { AssistantCard } from "../../../../shared/assistant-cards";
import { useCardWindow } from "./card-window-context";
import { CardFollowUpThread } from "./card-followup-thread";
import { CardReplacesLine, CardTaskClosedLine } from "./card-withdrawal-parts";

export function CardWindowShell({ card, look, children, actions, secondary, error }: {
  card: AssistantCard; look: CardLook; children?: ReactNode; actions?: ReactNode; secondary?: ReactNode; error?: string | null;
}) {
  const context = useCardWindow();
  return <article className="flex h-full min-h-0 flex-col bg-bg" data-assistant-card={card.kind} data-card-status={card.status}>
    <div className="min-h-0 flex-1 overflow-y-auto p-3 md:p-4">
      <div className="space-y-2.5">
        <div className="flex items-center gap-2 text-[11px] text-text-secondary"><span className="inline-flex items-center gap-1 rounded-full bg-panel-2 px-2 py-0.5"><look.Icon className="size-3.5" />{look.label}</span><span>{card.projectName ?? "PPM"}</span><time className="ml-auto">{cardTime(card.createdAt)}</time><button className={`${TEXT_BUTTON} inline-flex items-center gap-1 max-md:h-[22px]`} disabled={!card.sessionId} onClick={() => openCardManagerChat(card)} title="Open manager chat"><ExternalLink className="size-3.5" /><span className="max-md:hidden">Open chat</span></button></div>
        {card.provenance && <p className="text-[11px] text-text-secondary" data-card-provenance="">{card.provenance}</p>}
        {children}
        <CardReplacesLine card={card} /><CardTaskClosedLine card={card} />
        <CardFollowUpThread card={card} />
        {card.answer?.note && <p className="text-xs text-error" role="status">{card.answer.note}</p>}
      </div>
    </div>
    <div className="shrink-0 border-t border-border-soft bg-bg p-3 md:px-4" data-card-actions="" data-sticky="">
      <div className="space-y-2">
        {error && <p className="text-xs text-error" role="alert">{error}</p>}
        {actions && <div className="flex flex-wrap items-center gap-2">{actions}</div>}
        {secondary && <div className="flex flex-wrap items-center gap-2">{secondary}</div>}
        {context?.reply}
        {context?.onBack && <button className={`${TEXT_BUTTON} inline-flex items-center gap-1 text-text-secondary md:hidden`} onClick={context.onBack}><ArrowLeft className="size-3.5" />Back</button>}
      </div>
    </div>
  </article>;
}
