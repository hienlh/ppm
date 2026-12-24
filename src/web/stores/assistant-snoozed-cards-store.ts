/**
 * The cards the user snoozed, the soonest back first: the "Snoozed" section of Waiting on you. Fetched once by the first
 * reader (`GET /cards/open?snoozed=1`), kept current by `assistant:card` (a snooze adds a card, Show now, its time coming
 * or any change of status takes it out) and refetched after a `/ws/global` reconnect. Nothing polls.
 */
import { useEffect } from "react";
import { create } from "zustand";
import { ASSISTANT_CARD_EVENT, cardFromEvent, fetchSnoozedCards } from "@/lib/assistant-cards-api";
import type { AssistantCard } from "../../shared/assistant-cards";

interface SnoozedState {
  /** Null until the first answer. */
  cards: AssistantCard[] | null;
  /** The user's zone, as the server reads the times in. */
  zone?: string;
}

export const useSnoozedCardsStore = create<SnoozedState>(() => ({ cards: null }));

/** An open card with a snooze set. */
export function isSnoozedCard(card: AssistantCard): boolean {
  return card.status === "open" && typeof card.snoozedUntil === "number";
}

const bySoonest = (a: AssistantCard, b: AssistantCard) => (a.snoozedUntil ?? 0) - (b.snoozedUntil ?? 0) || a.id.localeCompare(b.id);

/** `cards` after `card` changed: kept (soonest back first) while snoozed, dropped once not. */
export function applySnoozedCard(cards: readonly AssistantCard[], card: AssistantCard): AssistantCard[] {
  const rest = cards.filter(c => c.id !== card.id);
  return isSnoozedCard(card) ? [...rest, card].sort(bySoonest) : rest;
}

/** A card an action or an event brought, taken in or dropped. */
export function applySnoozedCardResult(card: AssistantCard): void {
  useSnoozedCardsStore.setState(s => (s.cards ? { cards: applySnoozedCard(s.cards, card) } : s));
}

let started = false;
let changes = 0;

async function refresh(): Promise<void> {
  const asked = changes;
  try {
    const { cards, zone } = await fetchSnoozedCards();
    if (asked !== changes) { void refresh(); return; }
    if (Array.isArray(cards)) useSnoozedCardsStore.setState({ cards: cards.filter(isSnoozedCard).sort(bySoonest), ...(zone ? { zone } : {}) });
  } catch {
    // A server without snoozes: the section stays empty.
    useSnoozedCardsStore.setState(s => (s.cards ? s : { cards: [] }));
  }
}

function ensureSnoozedCards(): void {
  if (started || typeof window === "undefined") return;
  started = true;
  window.addEventListener(ASSISTANT_CARD_EVENT, event => {
    const card = cardFromEvent((event as CustomEvent).detail);
    if (!card) return;
    changes += 1;
    applySnoozedCardResult(card);
  });
  void refresh();
}

/** After a `/ws/global` reconnect, or when the window opens again. */
export function resyncSnoozedCards(): void {
  if (started) void refresh();
}

/** The snoozed cards, following them from the first mount; each window that opens reads them again. */
export function useSnoozedCards(): { cards: AssistantCard[] | null; zone?: string } {
  useEffect(() => { if (started) void refresh(); else ensureSnoozedCards(); }, []);
  const cards = useSnoozedCardsStore(s => s.cards);
  const zone = useSnoozedCardsStore(s => s.zone);
  return { cards, zone };
}
