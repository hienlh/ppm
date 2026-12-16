/**
 * Which waiting cards the user has already opened, for the blue dot on a row. Kept per browser (a
 * card opened on a phone is still new on the desk screen), and only ever the last few hundred ids.
 * Nothing is sent anywhere: "seen" is this device's memory, never a state the card has.
 */
import { create } from "zustand";
import type { AssistantCard } from "../../../../shared/assistant-cards";

const KEY = "ppm-waiting-seen-v1";
const KEEP = 300;

function load(): string[] {
  try {
    const raw = JSON.parse(globalThis.localStorage?.getItem(KEY) ?? "[]") as unknown;
    return Array.isArray(raw) ? raw.filter((id): id is string => typeof id === "string").slice(-KEEP) : [];
  } catch { return []; }
}

export const useSeenCards = create<{ ids: readonly string[] }>(() => ({ ids: load() }));

export function markCardSeen(id: string): void {
  const { ids } = useSeenCards.getState();
  if (ids.includes(id)) return;
  const next = [...ids, id].slice(-KEEP);
  useSeenCards.setState({ ids: next });
  try { globalThis.localStorage?.setItem(KEY, JSON.stringify(next)); } catch { /* storage may be unavailable */ }
}

/** A card not opened yet, or a reply the manager answered that was not read yet. */
export function isUnreadCard(card: AssistantCard, seen: ReadonlySet<string>): boolean {
  if (card.replyRequests?.some(r => r.unread)) return true;
  return card.status === "open" && !seen.has(card.id);
}
