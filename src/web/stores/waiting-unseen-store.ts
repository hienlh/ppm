/**
 * Whether a card has arrived that the user has not looked at yet: the dot on the Assistant's
 * Waiting chip. "Looked at" means the Waiting window (or the chip that opens it) was opened after
 * the card arrived, so it is one timestamp per browser, not a flag per card (`waiting-seen-cards`
 * is the per-card blue dot inside the inbox). Kept in localStorage, which may be unavailable.
 *
 * A card counts as arrived when its `createdAt` is later than the stored time. The server stamps
 * `createdAt` and this device stamps the time, so opening takes the later of this clock and the
 * newest open card: a server clock ahead of the browser's cannot leave the dot on after an open.
 */
import { useEffect } from "react";
import { create } from "zustand";
import type { AssistantCard } from "../../shared/assistant-cards";
import { isWaitingCard, useOpenCards, useOpenCardsStore } from "@/stores/assistant-open-cards-store";

const KEY = "ppm-waiting-seen-at-v1";

function readStored(): number | null {
  try {
    const raw = globalThis.localStorage?.getItem(KEY);
    const value = raw === null || raw === undefined ? NaN : Number(raw);
    return Number.isFinite(value) && value > 0 ? value : null;
  } catch { return null; }
}

function store(value: number): void {
  try { globalThis.localStorage?.setItem(KEY, String(value)); } catch { /* storage may be unavailable */ }
}

/** First visit: everything already waiting is old news, so the dot starts clear. */
function initialSeenAt(): number {
  const stored = readStored();
  if (stored !== null) return stored;
  const now = Date.now();
  store(now);
  return now;
}

export const useWaitingSeenAt = create<{ seenAt: number }>(() => ({ seenAt: initialSeenAt() }));

/** Whether any card that still waits arrived after `seenAt`. */
export function hasUnseenWaitingCards(cards: readonly AssistantCard[] | null | undefined, seenAt: number): boolean {
  return !!cards?.some(card => isWaitingCard(card) && card.createdAt > seenAt);
}

/** The Waiting window was opened: every card up to now is seen. */
export function markWaitingSeen(now = Date.now()): void {
  const newest = (useOpenCardsStore.getState().cards ?? []).reduce((latest, card) => Math.max(latest, card.createdAt), 0);
  const seenAt = Math.max(now, newest, useWaitingSeenAt.getState().seenAt);
  useWaitingSeenAt.setState({ seenAt });
  store(seenAt);
}

let listening = false;
/** Another tab of this browser opened the window: its answer clears the dot here too. */
function followOtherTabs(): void {
  if (listening || typeof window === "undefined") return;
  listening = true;
  window.addEventListener("storage", (event) => {
    if (event.key !== KEY) return;
    const next = readStored();
    if (next !== null && next > useWaitingSeenAt.getState().seenAt) useWaitingSeenAt.setState({ seenAt: next });
  });
}

/** The chip's dot, following the open cards from the first mount. */
export function useHasUnseenWaiting(): boolean {
  const cards = useOpenCards();
  const seenAt = useWaitingSeenAt(s => s.seenAt);
  useEffect(followOtherTabs, []);
  return hasUnseenWaitingCards(cards, seenAt);
}
