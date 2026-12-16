import { useCallback, useRef } from "react";
import { currentPick, type DecisionAnswer } from "@/lib/decision-set/decision-set-model";
import { pickAnswer, setConfirm, useDecisionSetStore } from "@/stores/decision-set-store";
import type { AssistantCard } from "../../../../../shared/assistant-cards";
import { holdAnswer } from "../../waiting/waiting-held-answers";
import { WaitingDecisionView } from "../../waiting/waiting-decision-view";
import { useDecisionSet } from "./use-decision-set";

/**
 * The inbox keeps the same draft/version/confirmation checks as the decision set. A tile or the send
 * arrow answers; a choice that can be undone waits five seconds so the toast's Undo is real
 * (`waiting-held-answers.ts`), one that cannot goes out at once and asks to confirm first. Dismiss and
 * Open chat are the window's strip, not this card's.
 */
export function WaitingDecisionCard({ card }: { card: AssistantCard }) {
  const scope = useCallback((candidate: AssistantCard) => candidate.id === card.id, [card.id]);
  const set = useDecisionSet(scope);
  const picks = useDecisionSetStore(s => s.picks);
  const notices = useDecisionSetStore(s => s.notices);
  const confirms = useDecisionSetStore(s => s.confirms);
  const forces = useDecisionSetStore(s => s.forces);
  const sending = useDecisionSetStore(s => s.sending);
  const replyRef = useRef<HTMLTextAreaElement>(null);
  const pick = currentPick(card, picks);
  const choose = (answer: DecisionAnswer, irreversible: boolean) => {
    pickAnswer(card, answer);
    if (irreversible) void set.sendOne(card, answer);
    else holdAnswer(card, answer);
  };
  return <WaitingDecisionView
    card={card} answer={pick?.answer} replyRef={replyRef} busy={!!sending[card.id]}
    notice={notices[card.id]} confirm={pick ? confirms[card.id] : undefined}
    onChoose={choose}
    onReplyChange={next => pickAnswer(card, next)}
    onSendReply={answer => holdAnswer(card, answer)}
    onSendNow={answer => void set.sendOne(card, answer)}
    onConfirm={() => { if (pick) void set.sendOne(card, pick.answer, forces[card.id] ? "force" : true); }}
    onCancelConfirm={() => setConfirm(card.id, null)}
  />;
}
