/**
 * An answer given in the "Waiting on you" inbox waits a few seconds before it is sent, so the
 * "Answered …" toast can offer a real Undo: a decision reaches the manager chat the moment it is
 * sent and cannot be called back. Until it goes out the card is hidden from the list (the inbox has
 * already moved on to the next one). It is sent the same way as ever (`sendDecision`, the same
 * checks for a card that changed or went stale); only the moment moves.
 *
 * A choice that cannot be undone is not held: it is sent at once, because PPM asks to confirm it
 * first and that question belongs on the screen the user is looking at. Leaving the inbox or the
 * page sends whatever is still held, so an answer is never lost to a closed window.
 */
import { create } from "zustand";
import { sendDecision } from "@/lib/decision-set/decision-set-send";
import { decisionTiles, sameAnswer, type DecisionAnswer } from "@/lib/decision-set/decision-set-model";
import { setConfirm, setSending } from "@/stores/decision-set-store";
import type { AssistantCard } from "../../../../shared/assistant-cards";
import { decisionSendApi } from "../cards/decision-set/decision-send-api";
import { landOutcome } from "../cards/decision-set/use-decision-set";

export const UNDO_WINDOW_MS = 5000;

interface Held { card: AssistantCard; answer: DecisionAnswer; timer: ReturnType<typeof setTimeout> }
export interface HeldNotice { card: AssistantCard; text: string; nonce: number }

const held = new Map<string, Held>();
let nonce = 0;

/** `ids`: the cards held now (hidden from the list); `last`: the answer the toast speaks of. */
export const useHeldAnswers = create<{ ids: readonly string[]; last: HeldNotice | null }>(() => ({ ids: [], last: null }));
const publish = () => useHeldAnswers.setState({ ids: [...held.keys()] });

/** Sends one answer the way the decision set does; what the server says lands on the card's own state. */
export async function sendAnswerNow(card: AssistantCard, answer: DecisionAnswer): Promise<void> {
  if (!card.id) return;
  setSending(card, true);
  setConfirm(card.id, null);
  landOutcome(card, answer, await sendDecision(card, answer, decisionSendApi, { confirmAge: false }));
}

function release(id: string): Held | undefined {
  const h = held.get(id);
  if (!h) return undefined;
  clearTimeout(h.timer);
  held.delete(id);
  return h;
}

/** What the toast says: the choice as the card showed it, or that the user's own words were sent. */
export function heldAnswerText(card: AssistantCard, answer: DecisionAnswer): string {
  if (answer.kind === "reply") return "Reply sent";
  const tile = decisionTiles(card).find(t => sameAnswer(t.answer, answer));
  return `Answered “${tile?.label ?? "OK"}”`;
}

/** Keeps `answer` for `ms`, then sends it; the toast says `heldAnswerText`. */
export function holdAnswer(card: AssistantCard, answer: DecisionAnswer, ms = UNDO_WINDOW_MS): void {
  release(card.id);
  const entry: Held = { card, answer, timer: setTimeout(() => { held.delete(card.id); publish(); void sendAnswerNow(card, answer); }, ms) };
  held.set(card.id, entry);
  nonce += 1;
  useHeldAnswers.setState({ ids: [...held.keys()], last: { card, text: heldAnswerText(card, answer), nonce } });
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
    if (entry) void sendAnswerNow(entry.card, entry.answer);
  }
  publish();
}

if (typeof window !== "undefined") window.addEventListener("pagehide", flushHeldAnswers);
