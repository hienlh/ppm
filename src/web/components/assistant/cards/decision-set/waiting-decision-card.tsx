import { useCallback, useRef } from "react";
import { currentPick, toggleOption, type DecisionAnswer } from "@/lib/decision-set/decision-set-model";
import { pickAnswer, setConfirm, useDecisionSetStore } from "@/stores/decision-set-store";
import type { AssistantCard } from "../../../../../shared/assistant-cards";
import { sendAnswerNow } from "../../waiting/waiting-answer-send";
import { setKeySelection } from "../../waiting/waiting-key-selection";
import { WaitingDecisionView } from "../../waiting/waiting-decision-view";
import { useDecisionSet } from "./use-decision-set";

/**
 * The inbox keeps the same draft/version/confirmation checks as the decision set. A tile (or its number key)
 * only selects; Enter or the Send button sends, and what is sent goes out at once (`waiting-answer-send.ts`);
 * one that cannot be undone asks to confirm first. Words sent with the send arrow go out at once too. Dismiss and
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
  // A press on a tile only selects it (the same selection a number key makes); nothing is sent yet.
  const select = (index: number) => setKeySelection({ kind: "choice", index });
  // A multi-select card's tile ticks or unticks its option in the pick (nothing is sent); an empty pick is no pick.
  const toggle = (optionId: string) => pickAnswer(card, toggleOption(card, pick?.answer, optionId) ?? null);
  const send = (answer: DecisionAnswer, irreversible: boolean) => {
    pickAnswer(card, answer);
    if (irreversible) void set.sendOne(card, answer);
    else void sendAnswerNow(card, answer);
  };
  return <WaitingDecisionView
    card={card} answer={pick?.answer} replyRef={replyRef} busy={!!sending[card.id]}
    notice={notices[card.id]} confirm={pick ? confirms[card.id] : undefined}
    onSelect={select}
    onToggle={toggle}
    onSendSelected={send}
    onReplyChange={next => pickAnswer(card, next)}
    onSendReply={answer => void sendAnswerNow(card, answer)}
    onSendNow={answer => void set.sendOne(card, answer)}
    onConfirm={() => { if (pick) void set.sendOne(card, pick.answer, forces[card.id] ? "force" : true); }}
    onCancelConfirm={() => setConfirm(card.id, null)}
  />;
}
