/**
 * The PPM Assistant's cards as the stream shows them: newest pages first, filtered on the server
 * by the project the user picked (`GET /cards?project=`), kept current by `assistant:card`
 * (re-dispatched as a window event by `useGlobalEvents`) and refetched after a `/ws/global`
 * reconnect. Older pages load only when asked ("Load earlier", or the chat's own history reaching
 * further back), never in a chain by themselves.
 *
 * The filter is this device's own choice, kept in localStorage; it is read lazily because the
 * store module also loads under `bun:test`, where touching storage at import time throws.
 */
import { create } from "zustand";
import { ASSISTANT_CARD_EVENT, cardFromEvent, fetchAssistantCards } from "@/lib/assistant-cards-api";
import type { AssistantCard } from "../../shared/assistant-cards";

const PAGE = 30;
/** The server's largest page: a resync reads what was loaded in as few requests as it can. */
const MAX_PAGE = 100;
const FILTER_KEY = "ppm-assistant-filter";

interface CardsState {
  /** Null until the first page answered. */
  cards: AssistantCard[] | null;
  /** Project name, or null for every project. */
  filter: string | null;
  nextBefore: number | null;
  loadingEarlier: boolean;
  error: string | null;
}

export const useAssistantCardsStore = create<CardsState>(() => ({
  cards: null, filter: readFilter(), nextBefore: null, loadingEarlier: false, error: null,
}));

function readFilter(): string | null {
  try { return typeof localStorage === "undefined" ? null : localStorage.getItem(FILTER_KEY) || null; } catch { return null; }
}

/** `cards` with `card` added or replaced, newest first. */
export function upsertCard(cards: readonly AssistantCard[], card: AssistantCard): AssistantCard[] {
  const rest = cards.filter((c) => c.id !== card.id);
  return [...rest, card].sort((a, b) => b.createdAt - a.createdAt);
}

/** Whether a card belongs in the list the filter shows. */
const matches = (card: AssistantCard, filter: string | null) => !filter || card.projectName === filter;

let started = false;
/** Bumped by every reload, so an answer for an older filter is dropped. */
let generation = 0;
/**
 * The reload in flight, 0 when none. An older page loaded meanwhile would share its generation and
 * then be dropped by its swap, one request for nothing: "Load earlier" waits for it instead.
 */
let reloading = 0;

/**
 * Reads the newest page again, or with `since` every card back to that time, and swaps the list in
 * one go. A resync after a reconnect reads back as far as the stream had loaded: replacing hundreds
 * of loaded cards with the newest page emptied the stream above the reader, and the chain that
 * follows the history back (`needsEarlierCards`) then put it back a page at a time, each page
 * drawn above the reader before the view caught up — the Assistant jumping on every reconnect.
 */
async function reload(since: number | null = null): Promise<void> {
  const mine = ++generation;
  reloading = mine;
  const { filter } = useAssistantCardsStore.getState();
  const project = filter ? { project: filter } : {};
  try {
    let page = await fetchAssistantCards({ limit: since === null ? PAGE : MAX_PAGE, ...project });
    const cards = [...page.cards];
    while (since !== null && page.nextBefore !== null && (cards.length === 0 || cards[cards.length - 1]!.createdAt > since)) {
      if (mine !== generation) return;
      page = await fetchAssistantCards({ before: page.nextBefore, limit: MAX_PAGE, ...project });
      cards.push(...page.cards);
    }
    if (mine !== generation) return;
    // No older card than the stream had: one more would be drawn above the reader.
    const kept = since === null ? cards : cards.filter((c) => c.createdAt >= since);
    const nextBefore = kept.length < cards.length ? since : page.nextBefore;
    useAssistantCardsStore.setState({ cards: kept, nextBefore, error: null });
  } catch (e) {
    if (mine !== generation) return;
    useAssistantCardsStore.setState((s) => ({ cards: s.cards ?? [], error: (e as Error).message || "Could not load the cards" }));
  } finally {
    if (reloading === mine) reloading = 0;
  }
}

/** Starts following the cards; a no-op after the first call. */
export function ensureAssistantCards(): void {
  if (started || typeof window === "undefined") return;
  started = true;
  window.addEventListener(ASSISTANT_CARD_EVENT, (event) => {
    const card = cardFromEvent((event as CustomEvent).detail);
    if (card) applyAssistantCard(card);
  });
  void reload();
}

/** A card an action or an event brought, shown at once when the filter lets it in. */
export function applyAssistantCard(card: AssistantCard): void {
  useAssistantCardsStore.setState((s) => {
    if (!matches(card, s.filter)) return s;
    return { cards: upsertCard(s.cards ?? [], card) };
  });
}

/** Shows one project's cards, or every project's with null; remembered on this device. */
export function setAssistantCardFilter(filter: string | null): void {
  if (useAssistantCardsStore.getState().filter === filter) return;
  try { if (filter) localStorage.setItem(FILTER_KEY, filter); else localStorage.removeItem(FILTER_KEY); } catch { /* private mode */ }
  useAssistantCardsStore.setState({ filter, cards: null, nextBefore: null });
  if (started) void reload();
}

/** Fetches the next older page of the current filter, once per call. */
export async function loadEarlierAssistantCards(): Promise<void> {
  const { nextBefore, loadingEarlier, filter } = useAssistantCardsStore.getState();
  if (nextBefore === null || loadingEarlier || reloading) return;
  const mine = generation;
  useAssistantCardsStore.setState({ loadingEarlier: true });
  try {
    const page = await fetchAssistantCards({ before: nextBefore, limit: PAGE, ...(filter ? { project: filter } : {}) });
    if (mine !== generation) return;
    useAssistantCardsStore.setState((s) => {
      let cards = s.cards ?? [];
      for (const card of page.cards) cards = upsertCard(cards, card);
      return { cards, nextBefore: page.nextBefore, error: null };
    });
  } catch (e) {
    if (mine === generation) useAssistantCardsStore.setState({ error: (e as Error).message || "Could not load the cards" });
  } finally {
    useAssistantCardsStore.setState({ loadingEarlier: false });
  }
}

/**
 * After a `/ws/global` reconnect: a card announced or changed while the socket was down never
 * arrived. Every card the stream had loaded is read again, so the list keeps its length.
 */
export function resyncAssistantCards(): void {
  if (!started) return;
  const cards = useAssistantCardsStore.getState().cards;
  void reload(cards?.length ? cards[cards.length - 1]!.createdAt : null);
}
