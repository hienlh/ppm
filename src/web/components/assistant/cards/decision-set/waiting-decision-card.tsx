import { useCallback, useRef, useState } from "react";
import { ArrowLeft } from "@/lib/icons";
import { TEXT_BUTTON } from "@/lib/control-size";
import { dismissAssistantCard } from "@/lib/assistant-cards-api";
import { currentPick, answerIsReady } from "@/lib/decision-set/decision-set-model";
import { forgetCard, pickAnswer, setConfirm, useDecisionSetStore } from "@/stores/decision-set-store";
import type { AssistantCard } from "../../../../../shared/assistant-cards";
import { openCardManagerChat } from "../use-card-action";
import { DecisionSetCard } from "./decision-set-card";
import { useDecisionSet } from "./use-decision-set";

/** The inbox keeps the same draft/version/confirmation checks as the decision set. */
export function WaitingDecisionCard({ card, onCard, onBack }: {
  card: AssistantCard; onCard: (card: AssistantCard) => void; onBack: () => void;
}) {
  const scope = useCallback((candidate: AssistantCard) => candidate.id === card.id, [card.id]);
  const set = useDecisionSet(scope);
  const picks = useDecisionSetStore(s => s.picks);
  const notices = useDecisionSetStore(s => s.notices);
  const confirms = useDecisionSetStore(s => s.confirms);
  const sending = useDecisionSetStore(s => s.sending);
  const [focusedRow, setFocusedRow] = useState(0);
  const [dismissing, setDismissing] = useState(false);
  const [dismissError, setDismissError] = useState<string>();
  const replyRef = useRef<HTMLTextAreaElement>(null);
  const pick = currentPick(card, picks);
  const busy = !!sending[card.id] || dismissing;
  const dismiss = async () => {
    setDismissing(true); setDismissError(undefined);
    try { const result = await dismissAssistantCard(card.id); onCard(result.card); forgetCard(card.id); }
    catch (error) { setDismissError(error instanceof Error ? error.message : "Could not dismiss this card"); }
    finally { setDismissing(false); }
  };
  return <DecisionSetCard card={card} answer={pick?.answer} onAnswer={next => pickAnswer(card, next)} focusedRow={focusedRow} setFocusedRow={setFocusedRow} replyRef={replyRef}
    onReplyKeyDown={() => { /* Enter edits; sending remains explicit. */ }} onOpenChat={() => openCardManagerChat(card)} onDismiss={() => void dismiss()} busy={busy}
    notice={dismissError ?? notices[card.id]} confirm={pick ? confirms[card.id] : undefined}
    onConfirm={() => { if (pick) void set.sendOne(card, pick.answer, true); }} onCancelConfirm={() => setConfirm(card.id, null)}
    onSendNow={next => void set.sendOne(card, next)} pinned
    footer={<div className="flex items-center gap-2">
      <button className={`${TEXT_BUTTON} inline-flex items-center text-text-secondary md:hidden`} onClick={onBack}><ArrowLeft className="size-3.5" />Back</button>
      <button className={`${TEXT_BUTTON} text-text-secondary`} disabled={busy} onClick={() => void dismiss()}>Dismiss</button>
      <span className="flex-1" />
      <button className={`${TEXT_BUTTON} bg-accent text-white disabled:opacity-50`} disabled={busy || !pick || !answerIsReady(card, pick.answer)} onClick={() => { if (pick) void set.sendOne(card, pick.answer); }}>Send answer</button>
    </div>}
  />;
}
