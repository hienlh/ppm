/**
 * Sending an answer given in the "Waiting on you" inbox. A choice only selects until Enter or Send is pressed, so the
 * user has already looked at what goes out: it is sent at once, with no countdown and no Undo, and the card leaves the
 * list when the server takes it (the inbox then opens the next one in the order the user was walking).
 *
 * It is sent the way the decision set sends: the same checks for a card that changed or went stale, and a choice that
 * cannot be undone still asks to confirm first, on the screen the user is looking at.
 */
import { toast } from "sonner";
import { sendDecision } from "@/lib/decision-set/decision-set-send";
import type { DecisionAnswer } from "@/lib/decision-set/decision-set-model";
import { setConfirm, setSending } from "@/stores/decision-set-store";
import { answerAssistantCard, cardRefusal } from "@/lib/assistant-cards-api";
import { applyAssistantCard } from "@/stores/assistant-cards-store";
import { applyOpenCardResult } from "@/stores/assistant-open-cards-store";
import type { AssistantCard } from "../../../../shared/assistant-cards";
import type { AnswersById } from "../../../../shared/approval-questions";
import { decisionSendApi } from "../cards/decision-set/decision-send-api";
import { landOutcome } from "../cards/decision-set/use-decision-set";

/** Sends one decision answer the way the decision set does; what the server says lands on the card's own state. */
export async function sendAnswerNow(card: AssistantCard, answer: DecisionAnswer): Promise<boolean> {
  if (!card.id) return false;
  setSending(card, true);
  setConfirm(card.id, null);
  return landOutcome(card, answer, await sendDecision(card, answer, decisionSendApi, { confirmAge: false }))?.tone === "sent";
}

/** Sends a question's answers by question id, as the card's own form does; a refusal says so and keeps the card. */
export async function sendQuestionAnswer(card: AssistantCard, answersById: AnswersById): Promise<boolean> {
  const take = (c: AssistantCard) => { applyAssistantCard(c); applyOpenCardResult(c); };
  try { take((await answerAssistantCard(card.id, { answersById })).card); return true; }
  catch (e) {
    const refusal = cardRefusal(e);
    if (refusal.card) take(refusal.card);
    toast.error("Could not send the answer", { description: refusal.error });
    return false;
  }
}
