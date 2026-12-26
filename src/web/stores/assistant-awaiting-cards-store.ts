/**
 * The cards the user answered in words whose answer the manager still owes, the oldest reply first: the "Answered,
 * waiting for the manager" section of Waiting on you. A typed reply takes its card out of the waiting list at once; this
 * keeps it in sight until the answer comes. Fetched once by the first reader (`GET /cards/open?awaiting=1`), kept current
 * by `assistant:card` and refetched after a `/ws/global` reconnect. Nothing polls. These cards are not counted anywhere.
 */
import { useEffect } from "react";
import { create } from "zustand";
import { ASSISTANT_CARD_EVENT, cardFromEvent, fetchAwaitingCards } from "@/lib/assistant-cards-api";
import type { AssistantCard } from "../../shared/assistant-cards";

interface AwaitingState {
  /** Null until the first answer. */
  cards: AssistantCard[] | null;
}

export const useAwaitingCardsStore = create<AwaitingState>(() => ({ cards: null }));

/** The replies on `card` the manager has not answered yet (waiting, or blocked). */
export function owedReplies(card: AssistantCard) {
  return (card.replyRequests ?? []).filter(r => r.state === "pending" || r.state === "blocked");
}

/** A card answered in words that still waits for the manager. Whether a card already answers it is the server's to say. */
export function isAwaitingCard(card: AssistantCard): boolean {
  return card.status !== "open" && !card.answer?.withdrawn && owedReplies(card).length > 0;
}

const oldestReply = (card: AssistantCard) => Math.min(...owedReplies(card).map(r => r.createdAt));
const byOldest = (a: AssistantCard, b: AssistantCard) => oldestReply(a) - oldestReply(b) || a.id.localeCompare(b.id);

/** `cards` after `card` changed: taken in (its replies as they are now) while something is owed on it, dropped once not. */
export function applyAwaitingCard(cards: readonly AssistantCard[], card: AssistantCard): AssistantCard[] {
  const rest = cards.filter(c => c.id !== card.id);
  return isAwaitingCard(card) ? [...rest, card].sort(byOldest) : rest;
}

/** A card an action or an event brought: kept current, or dropped once nothing is owed on it. */
export function applyAwaitingCardResult(card: AssistantCard): void {
  useAwaitingCardsStore.setState(s => (s.cards ? { cards: applyAwaitingCard(s.cards, card) } : s));
}

let started = false;
let changes = 0;

async function refresh(): Promise<void> {
  const asked = changes;
  try {
    const { cards } = await fetchAwaitingCards();
    if (asked !== changes) { void refresh(); return; }
    if (Array.isArray(cards)) useAwaitingCardsStore.setState({ cards: cards.filter(isAwaitingCard).sort(byOldest) });
  } catch {
    // A server without this list: the section stays empty.
    useAwaitingCardsStore.setState(s => (s.cards ? s : { cards: [] }));
  }
}

function ensureAwaitingCards(): void {
  if (started || typeof window === "undefined") return;
  started = true;
  window.addEventListener(ASSISTANT_CARD_EVENT, event => {
    const card = cardFromEvent((event as CustomEvent).detail);
    if (!card) return;
    changes += 1;
    applyAwaitingCardResult(card);
    // A card that answers a reply (the manager's, or the one PPM files) ends the wait on the card it replies to; a card
    // answered just now in words may have started one. Both are the server's to list.
    const answers = card.payload.replyTo?.cardId;
    const listed = useAwaitingCardsStore.getState().cards ?? [];
    if ((answers && listed.some(c => c.id === answers)) || isAwaitingCard(card)) void refresh();
    // A reply answers its card before PPM records what the manager owes for it: read the list again a moment later.
    else if (card.status === "answered" && !card.answer?.ok && !card.answer?.choice) { void refresh(); setTimeout(() => void refresh(), 2000); }
  });
  void refresh();
}

/** After a `/ws/global` reconnect, or when the window opens again. */
export function resyncAwaitingCards(): void {
  if (started) void refresh();
}

/** The awaited cards, following them from the first mount; each window that opens reads them again. */
export function useAwaitingCards(): AssistantCard[] | null {
  useEffect(() => { if (started) void refresh(); else ensureAwaitingCards(); }, []);
  return useAwaitingCardsStore(s => s.cards);
}
