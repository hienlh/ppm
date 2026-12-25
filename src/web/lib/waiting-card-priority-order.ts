/**
 * The order of "Waiting on you", for the inbox and every other place that steps through the waiting cards.
 *
 * A card back from a snooze the user set comes first, the latest back first: the user asked to see it now. Then by kind
 * (urgent decisions, other decisions, reports, then answered cards waiting for a result), then by the task the card is
 * about (urgency, then importance), then oldest first. One exception to the kind: a task's later card never goes ahead
 * of an earlier decision of the same task, so when the later one is urgent the earlier one comes up with it, just in
 * front.
 */
import { REPORT_CARD_KINDS, reminderSince, type AssistantCard } from "../../shared/assistant-cards";

export interface CardPriority {
  urgency: "now" | "today" | "week" | "later";
  importance: "must" | "should" | "nice";
}

/** A card as `GET /cards/open` sends it: `priority` is there when its task is. */
export type PrioritisedCard = AssistantCard & { priority?: CardPriority };

export const WAITING_TIER = { reminder: 0, urgent: 1, answer: 2, read: 3, result: 4 } as const;
export type WaitingTier = (typeof WAITING_TIER)[keyof typeof WAITING_TIER];

const URGENCY_RANK: Record<CardPriority["urgency"], number> = { now: 0, today: 1, week: 2, later: 3 };
const IMPORTANCE_RANK: Record<CardPriority["importance"], number> = { must: 0, should: 1, nice: 2 };
/** What a card with no task counts as. */
const NO_TASK: CardPriority = { urgency: "today", importance: "should" };

/** The tier a card's own kind and state put it in. */
export function ownTier(card: AssistantCard): WaitingTier {
  // A card already answered that is only waiting for the manager's result is not waiting on the user.
  if (card.status !== "open" && card.replyRequests?.some((r) => r.state !== "closed")) return WAITING_TIER.result;
  // Back from a snooze the user set: on top, whatever its kind.
  if (reminderSince(card) !== null) return WAITING_TIER.reminder;
  if (REPORT_CARD_KINDS.includes(card.kind)) return WAITING_TIER.read;
  return card.kind === "urgent" ? WAITING_TIER.urgent : WAITING_TIER.answer;
}

const taskOf = (card: AssistantCard): string | undefined => card.payload.aboutTask?.taskId;
const byAge = (a: AssistantCard, b: AssistantCard) => a.createdAt - b.createdAt || a.id.localeCompare(b.id);

/** `cards` in priority order, each with the tier it is listed under. */
export function rankWaitingCards<T extends PrioritisedCard>(cards: readonly T[]): Array<{ card: T; tier: WaitingTier }> {
  // One priority per task: a card just announced over the socket has none yet, and must not fall behind or jump ahead
  // of its own task's other cards because of that.
  const priorities = new Map<string, CardPriority>();
  for (const card of cards) {
    const task = taskOf(card);
    if (task && card.priority) priorities.set(task, card.priority);
  }
  // Newest first, so each decision sees the best tier among itself and the later decisions of its task.
  const best = new Map<string, WaitingTier>();
  const ranked = [...cards].sort(byAge).reverse().map((card) => {
    const task = taskOf(card);
    let tier = ownTier(card);
    // Only between urgent and other decisions: a reminder is where the user put it.
    if (task && (tier === WAITING_TIER.urgent || tier === WAITING_TIER.answer)) {
      tier = Math.min(tier, best.get(task) ?? tier) as WaitingTier;
      best.set(task, tier);
    }
    return { card, tier, priority: (task ? priorities.get(task) : undefined) ?? card.priority ?? NO_TASK };
  });
  ranked.sort((a, b) => {
    if (a.tier !== b.tier) return a.tier - b.tier;
    // Nothing is left for the user to decide on a card waiting for its result: age alone.
    if (a.tier === WAITING_TIER.result) return byAge(a.card, b.card);
    if (a.tier === WAITING_TIER.reminder) return (reminderSince(b.card) ?? 0) - (reminderSince(a.card) ?? 0) || byAge(a.card, b.card);
    return URGENCY_RANK[a.priority.urgency] - URGENCY_RANK[b.priority.urgency]
      || IMPORTANCE_RANK[a.priority.importance] - IMPORTANCE_RANK[b.priority.importance]
      || byAge(a.card, b.card);
  });
  return ranked.map(({ card, tier }) => ({ card, tier }));
}

export const sortByPriority = <T extends PrioritisedCard>(cards: readonly T[]): T[] => rankWaitingCards(cards).map((r) => r.card);
