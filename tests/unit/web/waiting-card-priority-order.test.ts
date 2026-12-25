import { describe, expect, it } from "bun:test";
import {
  rankWaitingCards, sortByPriority, WAITING_TIER, type CardPriority, type PrioritisedCard,
} from "../../../src/web/lib/waiting-card-priority-order";

const card = (
  id: string,
  createdAt: number,
  extra: { kind?: PrioritisedCard["kind"]; task?: string; priority?: CardPriority } = {},
): PrioritisedCard => ({
  id,
  kind: extra.kind ?? "needs_decision",
  status: "open",
  createdAt,
  payload: extra.task ? { aboutTask: { taskId: extra.task, ref: `ppm/${extra.task}` } } : {},
  ...(extra.priority ? { priority: extra.priority } : {}),
} as PrioritisedCard);

const p = (urgency: CardPriority["urgency"], importance: CardPriority["importance"]): CardPriority => ({ urgency, importance });
const ids = (cards: readonly PrioritisedCard[]) => sortByPriority(cards).map((c) => c.id);

describe("waiting cards by priority", () => {
  it("keeps a card back from a snooze on top, the latest back first, whatever its task", () => {
    const now = Date.now();
    const back = (id: string, at: number, extra: Parameters<typeof card>[2] = {}) => ({ ...card(id, 1, extra), resurfacedAt: at } as PrioritisedCard);
    const ranked = rankWaitingCards([
      card("urgent", 5, { kind: "urgent", task: "u", priority: p("now", "must") }),
      back("old-back", now - 60_000, { task: "x", priority: p("later", "nice") }),
      back("new-back", now, { kind: "done" }),
      card("decide", 2, { task: "x", priority: p("later", "nice") }),
    ]);
    expect(ranked.map((r) => r.card.id)).toEqual(["new-back", "old-back", "urgent", "decide"]);
    expect(ranked.map((r) => r.tier)).toEqual([WAITING_TIER.reminder, WAITING_TIER.reminder, WAITING_TIER.urgent, WAITING_TIER.answer]);
  });

  it("puts an urgent card before a decision about a more pressing task", () => {
    expect(ids([
      card("decide", 1, { task: "a", priority: p("now", "must") }),
      card("urgent", 9, { kind: "urgent", task: "b", priority: p("later", "nice") }),
    ])).toEqual(["urgent", "decide"]);
  });

  it("ranks urgency before importance, and both before age", () => {
    expect(ids([
      card("later-nice", 1, { task: "a", priority: p("later", "nice") }),
      card("now-nice", 2, { task: "b", priority: p("now", "nice") }),
      card("now-must", 3, { task: "c", priority: p("now", "must") }),
      card("week-must", 4, { task: "d", priority: p("week", "must") }),
    ])).toEqual(["now-must", "now-nice", "week-must", "later-nice"]);
  });

  it("ranks a card with no task as today and should", () => {
    expect(ids([
      card("today-nice", 1, { task: "a", priority: p("today", "nice") }),
      card("none", 2),
      card("today-must", 3, { task: "b", priority: p("today", "must") }),
      card("week-must", 0, { task: "c", priority: p("week", "must") }),
    ])).toEqual(["today-must", "none", "today-nice", "week-must"]);
  });

  it("orders equals oldest first, then by id", () => {
    expect(ids([card("c", 5), card("b", 2), card("a", 5)])).toEqual(["b", "a", "c"]);
  });

  it("keeps a task's older decision ahead of its newer urgent one, both listed as urgent", () => {
    const ranked = rankWaitingCards([
      card("other", 1, { task: "b", priority: p("now", "must") }),
      card("second", 8, { kind: "urgent", task: "a", priority: p("week", "should") }),
      card("first", 2, { task: "a", priority: p("week", "should") }),
    ]);
    expect(ranked.map((r) => r.card.id)).toEqual(["first", "second", "other"]);
    expect(ranked.map((r) => r.tier)).toEqual([WAITING_TIER.urgent, WAITING_TIER.urgent, WAITING_TIER.answer]);
  });

  it("does not lift a task's decision that is newer than its urgent one", () => {
    expect(ids([
      card("after", 8, { task: "a" }),
      card("urgent", 2, { kind: "urgent", task: "a" }),
      card("other", 5),
    ])).toEqual(["urgent", "other", "after"]);
  });

  it("gives a card still without a priority the one its task's other card has", () => {
    expect(ids([
      card("fresh", 9, { task: "a" }),
      card("known", 3, { task: "a", priority: p("now", "must") }),
      card("none", 1),
    ])).toEqual(["known", "fresh", "none"]);
  });

  it("keeps reports after decisions whatever their task, ranked among themselves", () => {
    expect(ids([
      card("report-old", 1, { kind: "done" }),
      card("report-now", 2, { kind: "failed", task: "a", priority: p("now", "must") }),
      card("decide", 3, { task: "b", priority: p("later", "nice") }),
    ])).toEqual(["decide", "report-now", "report-old"]);
  });
});
