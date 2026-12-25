/**
 * The PPM Assistant's cards that still wait on the user: the very cards the red counts are made
 * of (`GET /cards/open` is built from the same server function as `GET /waiting`), so a count on
 * screen always has cards behind it the user can find. The Assistant draws each one whole in its
 * stream, with a "Waiting on you" dock above the composer that jumps to them, and a manager chat
 * shows its own above the composer.
 *
 * Fetched once by the first reader, kept current by `assistant:card` (a card that stops waiting
 * leaves, a new one joins), checked against every `assistant:waiting_changed` (counts that do not
 * describe the list refetch it) and refetched after a `/ws/global` reconnect. Nothing polls.
 */
import { toast } from "sonner";
import { useEffect } from "react";
import { create } from "zustand";
import {
  ASSISTANT_CARD_EVENT, ASSISTANT_WAITING_EVENT, cardFromEvent, fetchOpenAssistantCards,
} from "@/lib/assistant-cards-api";
import { REPORT_CARD_KINDS, SHOWN_WAITING_CARD_KINDS, type AssistantCard } from "../../shared/assistant-cards";
import { announceWithdrawal } from "@/lib/card-withdrawal-toast";
import { sortByPriority, type PrioritisedCard } from "@/lib/waiting-card-priority-order";

/** A press on a red count: show that project's (or every) waiting card. `nonce` makes each press new. */
export interface WaitingFocus {
  projectName: string | null;
  /** One card exactly (a follow-up's "Show"), rather than the project's first. */
  cardId?: string;
  nonce: number;
}

/** The last card that stopped waiting, as it was after it did (answered, dismissed…); `nonce` makes each new. */
export interface DepartedCard { card: AssistantCard; nonce: number }

interface OpenCardsState {
  error?: string | null;
  /** Null until the first answer. */
  cards: AssistantCard[] | null;
  focus: WaitingFocus | null;
  /** What the inbox says in its toast ("Answered…", "Dismissed"); only a card that was in the list counts. */
  departed: DepartedCard | null;
}

export const useOpenCardsStore = create<OpenCardsState>(() => ({ cards: null, focus: null, departed: null }));
let departures = 0;

/** Whether a card is one the waiting counts include: a decision, or a report not seen yet. */
export const hasReplyRequest = (card: AssistantCard): boolean => !!card.replyRequests?.some(r => r.state !== "closed");
export function isWaitingCard(card: AssistantCard): boolean {
  // A snoozed card is still open (its chat keeps waiting) but out of the list and the counts until it comes back.
  return card.status === "open" && SHOWN_WAITING_CARD_KINDS.includes(card.kind) && typeof card.snoozedUntil !== "number";
}

/** A done or failed report rather than a decision. */
export function isReportCard(card: AssistantCard): boolean {
  return REPORT_CARD_KINDS.includes(card.kind);
}

/** How many of the waiting cards are decisions and how many are reports. */
export function waitingSplit(cards: readonly AssistantCard[]): { decisions: number; reports: number; replies?: number } {
  const waiting = cards.filter(isWaitingCard);
  const reports = waiting.filter(isReportCard).length;
  return { decisions: waiting.length - reports, reports };
}

const byAge = (a: AssistantCard, b: AssistantCard) => a.createdAt - b.createdAt;

/** `cards` after `card` changed: kept (oldest first) while it waits, dropped once it does not. */
export function applyOpenCard(cards: readonly AssistantCard[], card: AssistantCard): AssistantCard[] {
  const rest = cards.filter((c) => c.id !== card.id);
  return isWaitingCard(card) ? [...rest, keepPriority(cards, card)].sort(byAge) : rest;
}

/** Only the open list carries `priority`: a card as an event or an action sends it keeps the one already read. */
function keepPriority(cards: readonly PrioritisedCard[], card: PrioritisedCard): PrioritisedCard {
  const held = cards.find((c) => c.id === card.id);
  const sameTask = held?.payload.aboutTask?.taskId === card.payload.aboutTask?.taskId;
  return !card.priority && held?.priority && sameTask ? { ...card, priority: held.priority } : card;
}

/** Whether the held card `id` is about a task whose priority nothing here knows, so only the list can tell it. */
export function lacksPriority(cards: readonly PrioritisedCard[], id: string): boolean {
  const task = cards.find((c) => c.id === id)?.payload.aboutTask?.taskId;
  return task !== undefined && !cards.some((c) => c.priority && c.payload.aboutTask?.taskId === task);
}

/**
 * The order the user steps through them, the same as the inbox's "Priority": a card back from a snooze first (the latest
 * back first), then urgent, the decisions and the reports, each by its task's priority.
 */
export function orderWaitingCards(cards: readonly AssistantCard[]): AssistantCard[] {
  return sortByPriority(cards);
}

/** Whether counts announced by the server describe the list held here. */
export function countsMatch(cards: readonly AssistantCard[], counts: { total: number; byProject: Record<string, number> }): boolean {
  if (cards.length !== counts.total) return false;
  const mine: Record<string, number> = {};
  for (const c of cards) {
    const project = c.projectName ?? "";
    mine[project] = (mine[project] ?? 0) + 1;
  }
  const keys = new Set([...Object.keys(mine), ...Object.keys(counts.byProject)]);
  for (const k of keys) if ((mine[k] ?? 0) !== (counts.byProject[k] ?? 0)) return false;
  return true;
}

let started = false;
/** Counts every card event, so a fetch that started before one cannot overwrite it. */
let changes = 0;
let nonce = 0;

async function refresh(): Promise<void> {
  const asked = changes;
  try {
    const { cards } = await fetchOpenAssistantCards();
    // A card changed while the answer was on its way, so it may already be stale: ask again
    // rather than drop it, or a list still empty would stay empty for the page's life.
    if (asked !== changes) { void refresh(); return; }
    if (!Array.isArray(cards)) return;
    useOpenCardsStore.setState({ cards: cards.filter(isWaitingCard).sort(byAge), error: null });
  } catch {
    // A server without the Assistant, or a transient failure: the list stays as it was.
    useOpenCardsStore.setState({ error: "Could not load waiting cards" });
  }
}

/** Starts following the waiting cards; a no-op after the first call. */
export function ensureOpenCards(): void {
  if (started || typeof window === "undefined") return;
  started = true;
  window.addEventListener(ASSISTANT_CARD_EVENT, (event) => {
    const card = cardFromEvent((event as CustomEvent).detail);
    if (!card) return;
    changes += 1;
    const previous = (useOpenCardsStore.getState().cards ?? []).find(c => c.id === card.id);
    const fresh = card.replyRequests?.find(r => r.unread && (r.state === "result" || r.userNotified) && !previous?.replyRequests?.some(old => old.id === r.id && old.revision === r.revision && old.userNotified === r.userNotified));
    if (fresh) toast.info(fresh.state === "result" ? "The manager returned a result" : "Still waiting for the manager", { id: `reply-${fresh.id}-${fresh.revision}`, description: card.title, action: { label: "Show", onClick: () => focusWaitingCards(card.projectName, card.id) } });
    // A card this tab showed as waiting that its author just withdrew: said once, with Undo.
    const wasWaiting = (useOpenCardsStore.getState().cards ?? []).some((c) => c.id === card.id);
    applyOpenCardResult(card);
    if (lacksPriority(useOpenCardsStore.getState().cards ?? [], card.id)) void refresh();
    if (wasWaiting) announceWithdrawal(card);
  });
  window.addEventListener(ASSISTANT_WAITING_EVENT, (event) => {
    const detail = (event as CustomEvent).detail as { total?: unknown; byProject?: unknown } | null;
    const { cards } = useOpenCardsStore.getState();
    if (!cards || !detail || typeof detail.total !== "number") return;
    const byProject = detail.byProject && typeof detail.byProject === "object" ? detail.byProject as Record<string, number> : {};
    if (!countsMatch(cards, { total: detail.total, byProject })) void refresh();
  });
  void refresh();
}

/** After a `/ws/global` reconnect: a card announced while the socket was down never arrived. */
export function resyncOpenCards(): void {
  if (started) void refresh();
}

/**
 * Scrolls the Assistant's stream to one project's first waiting card (every project's with null),
 * from a press on a red count, or to one card exactly, from a follow-up's "Show".
 */
export function focusWaitingCards(projectName: string | null, cardId?: string): void {
  nonce += 1;
  useOpenCardsStore.setState({ focus: { projectName, ...(cardId ? { cardId } : {}), nonce } });
}

/** A card an action or an event brought: taken in at once, or dropped once it stopped waiting. */
export function applyOpenCardResult(card: AssistantCard): void {
  useOpenCardsStore.setState((s) => {
    if (!s.cards) return s;
    const cards = applyOpenCard(s.cards, card);
    const left = s.cards.some((c) => c.id === card.id) && !isWaitingCard(card);
    return left ? { cards, departed: { card, nonce: ++departures } } : { cards };
  });
}

/** The waiting cards, following them from the first mount where `enabled`. */
export function useOpenCards(enabled = true): AssistantCard[] | null {
  useEffect(() => { if (enabled) ensureOpenCards(); }, [enabled]);
  return useOpenCardsStore((s) => s.cards);
}
