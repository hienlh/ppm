/**
 * An answer given in the "Waiting on you" inbox waits a few seconds before it is sent, so the
 * "Answered …" toast can offer a real Undo: a decision or a question's answer reaches the chat the
 * moment it is sent and cannot be called back. Until it goes out the card is hidden from the list (the
 * inbox has already moved on to the next one). It is sent the same way as ever (`sendDecision`, or the
 * card's answer route, with the same checks for a card that changed or went stale); only the moment moves.
 *
 * A choice that cannot be undone is not held: it is sent at once, because PPM asks to confirm it
 * first and that question belongs on the screen the user is looking at. An approval, a rules change
 * and a dismissal are not held either: their buttons say what they do and they go out at once, with
 * no Undo. Leaving the inbox or the page sends whatever is still held, so an answer is never lost
 * to a closed window.
 */
import { create } from "zustand";
import { toast } from "sonner";
import { sendDecision } from "@/lib/decision-set/decision-set-send";
import { decisionTiles, sameAnswer, type DecisionAnswer } from "@/lib/decision-set/decision-set-model";
import { setConfirm, setSending } from "@/stores/decision-set-store";
import { answerAssistantCard, cardRefusal } from "@/lib/assistant-cards-api";
import { applyAssistantCard } from "@/stores/assistant-cards-store";
import { applyOpenCardResult } from "@/stores/assistant-open-cards-store";
import type { AssistantCard } from "../../../../shared/assistant-cards";
import type { AnswersById } from "../../../../shared/approval-questions";
import { decisionSendApi } from "../cards/decision-set/decision-send-api";
import { landOutcome } from "../cards/decision-set/use-decision-set";

export const UNDO_WINDOW_MS = 5000;

/** Sends the held answer; true when the server took it. */
type Send = () => Promise<boolean>;
interface Held { card: AssistantCard; text: string; send: Send; timer: ReturnType<typeof setTimeout> }
export interface HeldNotice { card: AssistantCard; text: string; nonce: number }

const held = new Map<string, Held>();
let nonce = 0;

/** `ids`: the cards held now (hidden from the list); `last`: what the toast says was given; `sent`: what just went out. */
export const useHeldAnswers = create<{ ids: readonly string[]; last: HeldNotice | null; sent: HeldNotice | null }>(() => ({ ids: [], last: null, sent: null }));
const publish = () => useHeldAnswers.setState({ ids: [...held.keys()] });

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

function release(id: string): Held | undefined {
  const h = held.get(id);
  if (!h) return undefined;
  clearTimeout(h.timer);
  held.delete(id);
  return h;
}

async function goOut(entry: Held): Promise<void> {
  if (await entry.send()) {
    nonce += 1;
    useHeldAnswers.setState({ sent: { card: entry.card, text: entry.text.replace(/^Answered/, "Sent"), nonce } });
  }
}

/** What the toast says: the choice as the card showed it, or that the user's own words were sent. */
export function heldAnswerText(card: AssistantCard, answer: DecisionAnswer): string {
  if (answer.kind === "reply") return "Reply sent";
  const tile = decisionTiles(card).find(t => sameAnswer(t.answer, answer));
  return `Answered “${tile?.label ?? "OK"}”`;
}

/** Keeps `send` for `ms`, then runs it; the toast says `text`. */
export function holdSend(card: AssistantCard, text: string, send: Send, ms = UNDO_WINDOW_MS): void {
  release(card.id);
  const entry: Held = { card, text, send, timer: setTimeout(() => { held.delete(card.id); publish(); void goOut(entry); }, ms) };
  held.set(card.id, entry);
  nonce += 1;
  useHeldAnswers.setState({ ids: [...held.keys()], last: { card, text, nonce } });
}

export const holdAnswer = (card: AssistantCard, answer: DecisionAnswer, ms = UNDO_WINDOW_MS): void =>
  holdSend(card, heldAnswerText(card, answer), () => sendAnswerNow(card, answer), ms);

/** A question's answers, held like a decision's. */
export function holdQuestionAnswer(card: AssistantCard, answersById: AnswersById, ms = UNDO_WINDOW_MS): void {
  const said = Object.values(answersById).flat().join(", ");
  holdSend(card, `Answered “${said.length > 60 ? `${said.slice(0, 57)}…` : said}”`, () => sendQuestionAnswer(card, answersById), ms);
}

/** Takes an answer back before it was sent; the card it belonged to, or null when it already went. */
export function undoHeldAnswer(id: string): AssistantCard | null {
  const entry = release(id);
  if (!entry) return null;
  publish();
  return entry.card;
}

/** Sends everything held now (the inbox closed, or the page is going away). */
export function flushHeldAnswers(): void {
  for (const id of [...held.keys()]) {
    const entry = release(id);
    if (entry) void goOut(entry);
  }
  publish();
}

if (typeof window !== "undefined") window.addEventListener("pagehide", flushHeldAnswers);
