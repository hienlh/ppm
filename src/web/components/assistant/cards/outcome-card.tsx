import { ReportActions } from "./report-actions";
/**
 * Cards that only tell the user something: a manager's done or failed report (or a failure PPM
 * saw itself, which carries no manager's provenance line), and the Assistant pausing its own
 * messages. The morning digest has its own card (`digest-card.tsx`).
 */
import { useCardWindow } from "./card-window-context";
import { CircleCheckIcon, Clock, ExternalLink, Pause, TriangleAlert, X, XCircle } from "@/lib/icons";
import { CardImages } from "./card-images";
import { CardFiles } from "./card-files";
import { dismissAssistantCard } from "@/lib/assistant-cards-api";
import type { AssistantCard } from "../../../../shared/assistant-cards";
import { CardButton, CardShell, CardText, type CardLook } from "./card-shell";
import { openCardManagerChat, useCardAction } from "./use-card-action";
import { CardTaskChanges } from "./card-task-items";
import { isAiPairPause } from "@/lib/card-handed-to";

type Props = { card: AssistantCard; onCard?: (card: AssistantCard) => void };

/** The pill: an Overnight report follows how the night went, not the card's kind ("0 of 1 done" is not Done). */
function outcomeLook(card: AssistantCard): CardLook {
  if (card.kind === "failed") return { label: "Failed", Icon: XCircle, tone: "fail" };
  switch (card.payload.overnight?.outcome) {
    case "waiting": return { label: "Waiting for you", Icon: Clock, tone: "need" };
    case "partly": return { label: "Partly done", Icon: TriangleAlert, tone: "info" };
    case "not_done": return { label: "Not done", Icon: TriangleAlert, tone: "fail" };
    default: return { label: "Done", Icon: CircleCheckIcon, tone: "ok" };
  }
}

export function OutcomeCard({ card, onCard }: Props) {
  const windowCard = useCardWindow();
  const overnight = !!card.payload.overnight;
  return (
    <CardShell
      card={card}
      look={outcomeLook(card)}
      actions={!windowCard && card.sessionId ? (
        <CardButton title="Open manager chat" onClick={() => openCardManagerChat(card)}>
          <ExternalLink className="size-3.5" />Open chat
        </CardButton>
      ) : undefined}
      secondary={<ReportActions card={card} onCard={onCard} />}
    >
      {!windowCard && <h4 className="text-[15px] font-semibold leading-snug text-text-primary" data-card-title="">{card.title}</h4>}
      {/* A report only tells: long text folds even while the card is open. */}
      {/* A task-changes card lists its changes as rows with Undo; the body repeats them as text for Telegram. */}
      {card.body && !card.payload.taskChanges?.length && <CardText text={card.body} fold={!windowCard} projectName={card.projectName} />}
      {!!card.payload.taskChanges?.length && <p className="text-xs text-text-subtle">Made in a turn PPM started, not one you wrote in.</p>}
      <CardImages images={card.payload.images} />
      <CardFiles files={card.payload.files} />
      {card.payload.taskChanges && <CardTaskChanges changes={card.payload.taskChanges} />}
      {!!card.payload.taskChangesMore && <p className="text-xs text-text-subtle">…and {card.payload.taskChangesMore} more: see each task's History in PPM.</p>}
      {overnight
        ? <p className="text-xs text-text-subtle">Written by PPM Overnight.</p>
        : card.payload.detected && <p className="text-xs text-text-subtle">Seen by PPM: the manager chat has not reported on it.</p>}
    </CardShell>
  );
}

export function BudgetCard({ card, onCard }: Props) {
  const { busy, error, run } = useCardAction(onCard);
  return (
    <CardShell
      card={card}
      look={{ label: isAiPairPause(card.payload) ? "AI chats paused" : "Assistant paused messaging", Icon: Pause, tone: "need" }}
      error={error}
      actions={(
        <CardButton variant="ghost" disabled={busy} onClick={() => void run(() => dismissAssistantCard(card.id, card.payload.rev ?? 0))}>
          <X className="size-3.5" />Dismiss
        </CardButton>
      )}
    >
      <p className="text-text-secondary">{card.body || card.title}</p>
    </CardShell>
  );
}
